//! The staged planner: one request, run to completion or cancellation on the worker thread.
//!
//! Each round asks the policy for every facet still owed, answers what the cache holds, then
//! runs the earliest stage that has work: cheap file analyzers, one decode shared by every
//! stream analyzer, expensive file analyzers. A failed provider is marked and the policy is
//! asked again in the next round. Each round resolves a facet or fails a provider, so the loop
//! ends.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::thread;

use sb_core::{
    AdapterEvent, Analyzer, AnalyzerFactory, AudioProps, AudioSpec, BlockSink, CancelToken,
    Candidate, DecodeError, FacetKind, FacetValue, FileAnalyzer, Provenance, ProviderInfo,
    SelectionPolicy,
};

use crate::cache::{FacetKey, FacetStore, FileStamp};
use crate::engine::{Reporter, Request};
use crate::registry::{ProviderIdx, Registry, Role};

/// A facet the request still owes, and the providers that already failed for it.
struct Owed {
    kind: FacetKind,
    failed: Vec<ProviderIdx>,
    last_error: Option<String>,
}

/// The policy's current choice for one owed facet.
#[derive(Copy, Clone)]
struct Pick {
    kind: FacetKind,
    provider: ProviderIdx,
}

/// One round's picks, by stage, in run order.
#[derive(Default)]
struct Plan<'r> {
    cheap: Vec<(Pick, &'r dyn FileAnalyzer)>,
    decode: Vec<(Pick, &'r dyn AnalyzerFactory)>,
    expensive: Vec<(Pick, &'r dyn FileAnalyzer)>,
}

/// One provider run, for the facets it was picked for.
struct Attempt {
    provider: ProviderIdx,
    kinds: Vec<FacetKind>,
    result: Result<Vec<FacetValue>, String>,
}

impl Attempt {
    fn value(&self, kind: FacetKind) -> Option<&FacetValue> {
        self.result.as_ref().ok()?.iter().find(|v| v.kind() == kind)
    }
}

/// What every stage runner shares; read-only so the decode can run on a second thread.
struct Ctx<'a> {
    path: &'a Path,
    registry: &'a Registry,
    policy: &'a dyn SelectionPolicy,
    cancel: &'a CancelToken,
    reporter: &'a Reporter,
}

pub(crate) fn run(
    request: &Request,
    registry: &Registry,
    policy: &dyn SelectionPolicy,
    store: &mut dyn FacetStore,
    cancel: &CancelToken,
    reporter: &Reporter,
) {
    let ctx = Ctx {
        path: &request.path,
        registry,
        policy,
        cancel,
        reporter,
    };
    let stamp = FileStamp::read(&request.path);
    let mut owed: Vec<Owed> = request
        .kinds
        .iter()
        .map(|&kind| Owed {
            kind,
            failed: Vec::new(),
            last_error: None,
        })
        .collect();
    let mut known: Vec<FacetValue> = Vec::new();
    while !owed.is_empty() && !cancel.is_cancelled() {
        let picks = ctx.pick(&mut owed, &known);
        let mut answered = false;
        for pick in &picks {
            let info = &registry.provider(pick.provider).info;
            let key = FacetKey::new(info, pick.kind);
            if let Some(value) = stamp.as_ref().and_then(|s| store.get(s, &key)) {
                ctx.ready(info, value.clone());
                known.push(value);
                owed.retain(|o| o.kind != pick.kind);
                answered = true;
            }
        }
        if answered {
            continue;
        }
        // Settled even when cancelled: finished providers' results are valid cache entries.
        let attempts = ctx.execute(ctx.plan(&picks));
        for attempt in attempts {
            settle(
                registry,
                store,
                stamp.as_ref(),
                &mut owed,
                &mut known,
                attempt,
            );
        }
    }
}

/// Caches what a provider produced and updates what is still owed.
fn settle(
    registry: &Registry,
    store: &mut dyn FacetStore,
    stamp: Option<&FileStamp>,
    owed: &mut Vec<Owed>,
    known: &mut Vec<FacetValue>,
    attempt: Attempt,
) {
    let info = &registry.provider(attempt.provider).info;
    for kind in &attempt.kinds {
        if attempt.value(*kind).is_some() {
            owed.retain(|o| o.kind != *kind);
        } else if let Some(o) = owed.iter_mut().find(|o| o.kind == *kind) {
            let error = match &attempt.result {
                Err(message) => message.clone(),
                Ok(_) => format!("produced no {kind:?} facet"),
            };
            log::warn!("{} failed for {:?}: {error}", info.id, kind);
            o.failed.push(attempt.provider);
            o.last_error = Some(format!("{}: {error}", info.id));
        }
    }
    let Ok(values) = attempt.result else { return };
    for value in values
        .into_iter()
        .filter(|v| info.produces.contains(&v.kind()))
    {
        if let Some(stamp) = stamp {
            store.put(stamp, FacetKey::new(info, value.kind()), value.clone());
        }
        known.push(value);
    }
}

impl Ctx<'_> {
    /// Asks the policy for every owed facet. Facets with nothing left to try are reported as
    /// failed (every candidate failed) or dropped (the policy skipped them) and leave `owed`.
    fn pick(&self, owed: &mut Vec<Owed>, known: &[FacetValue]) -> Vec<Pick> {
        let mut picks = Vec::new();
        owed.retain(|o| {
            let list = self.registry.list(o.kind);
            let candidates: Vec<Candidate> = list
                .iter()
                .map(|&idx| Candidate {
                    info: &self.registry.provider(idx).info,
                    failed: o.failed.contains(&idx),
                })
                .collect();
            let chosen = self.policy.select(o.kind, &candidates, known);
            let provider = chosen.iter().find_map(|id| {
                list.iter().copied().find(|&idx| {
                    self.registry.provider(idx).info.id == *id && !o.failed.contains(&idx)
                })
            });
            if let Some(provider) = provider {
                picks.push(Pick {
                    kind: o.kind,
                    provider,
                });
                return true;
            }
            if candidates.iter().all(|c| c.failed) {
                self.reporter.emit(AdapterEvent::FacetFailed {
                    path: self.path.to_path_buf(),
                    kind: o.kind,
                    message: o
                        .last_error
                        .clone()
                        .unwrap_or_else(|| format!("no provider configured for {:?}", o.kind)),
                });
            } else {
                if chosen.is_empty() {
                    log::debug!("policy skipped {:?} for {}", o.kind, self.path.display());
                } else {
                    log::warn!(
                        "policy chose no usable provider for {:?}: {chosen:?}",
                        o.kind
                    );
                }
                self.reporter.skip(o.kind);
            }
            false
        });
        picks
    }

    fn plan(&self, picks: &[Pick]) -> Plan<'_> {
        let mut plan = Plan::default();
        for &pick in picks {
            let provider = self.registry.provider(pick.provider);
            match &provider.role {
                Role::Stream(factory) => plan.decode.push((pick, factory.as_ref())),
                Role::File(analyzer) if provider.info.cost == sb_core::Cost::Expensive => {
                    plan.expensive.push((pick, analyzer.as_ref()));
                }
                Role::File(analyzer) => plan.cheap.push((pick, analyzer.as_ref())),
            }
        }
        plan
    }

    /// Runs the earliest stage with work. The decode starts alongside the cheap stage when the
    /// policy ignores `known`, since stage-1 results cannot change its picks.
    fn execute(&self, plan: Plan) -> Vec<Attempt> {
        if plan.cheap.is_empty() {
            return if plan.decode.is_empty() {
                self.run_files(&plan.expensive)
            } else {
                self.run_decode(&plan.decode)
            };
        }
        if self.policy.uses_known() || plan.decode.is_empty() {
            return self.run_files(&plan.cheap);
        }
        thread::scope(|scope| {
            let decode = scope.spawn(|| self.run_decode(&plan.decode));
            let mut attempts = self.run_files(&plan.cheap);
            attempts.extend(decode.join().unwrap_or_else(|p| panic::resume_unwind(p)));
            attempts
        })
    }

    /// Runs each picked file analyzer once, for every facet it was picked for.
    fn run_files(&self, picks: &[(Pick, &dyn FileAnalyzer)]) -> Vec<Attempt> {
        let mut groups: Vec<(ProviderIdx, &dyn FileAnalyzer, Vec<FacetKind>)> = Vec::new();
        for &(pick, analyzer) in picks {
            match groups.iter_mut().find(|g| g.0 == pick.provider) {
                Some(group) => group.2.push(pick.kind),
                None => groups.push((pick.provider, analyzer, vec![pick.kind])),
            }
        }
        let mut attempts = Vec::new();
        for (provider, analyzer, kinds) in groups {
            if self.cancel.is_cancelled() {
                break;
            }
            let result = guarded(|| analyzer.analyze(self.path, self.cancel)).and_then(|r| r);
            let attempt = Attempt {
                provider,
                kinds,
                result,
            };
            self.announce(&attempt);
            attempts.push(attempt);
        }
        attempts
    }

    /// One decode for every picked stream analyzer: the first decoder that accepts the file,
    /// then the next on failure, each attempt with fresh analyzers.
    fn run_decode(&self, picks: &[(Pick, &dyn AnalyzerFactory)]) -> Vec<Attempt> {
        let mut last_error = String::from("no decoder accepts the file");
        for entry in self.registry.decoders() {
            if !entry.decoder.can_decode(self.path) {
                continue;
            }
            if self.cancel.is_cancelled() {
                return Vec::new();
            }
            let (specs, mut fan_out) = FanOut::new(picks);
            let decoded = guarded(|| {
                entry
                    .decoder
                    .decode(self.path, &specs, None, &mut fan_out, self.cancel)
            })
            .unwrap_or_else(|message| Err(DecodeError::Failed(message)));
            match decoded {
                Ok(_) => {
                    let attempts = fan_out.finish(picks);
                    attempts.iter().for_each(|a| self.announce(a));
                    return attempts;
                }
                Err(_) if self.cancel.is_cancelled() => return Vec::new(),
                Err(error) => {
                    log::warn!(
                        "decoder {} failed on {}: {error}",
                        entry.info.id,
                        self.path.display()
                    );
                    last_error = format!("{}: {error}", entry.info.id);
                }
            }
        }
        picks
            .iter()
            .map(|(pick, _)| Attempt {
                provider: pick.provider,
                kinds: vec![pick.kind],
                result: Err(last_error.clone()),
            })
            .collect()
    }

    /// Reports each facet the attempt was picked for, as soon as it is known.
    fn announce(&self, attempt: &Attempt) {
        let info = &self.registry.provider(attempt.provider).info;
        for &kind in &attempt.kinds {
            if let Some(value) = attempt.value(kind) {
                self.ready(info, value.clone());
            }
        }
    }

    fn ready(&self, info: &ProviderInfo, value: FacetValue) {
        self.reporter.emit(AdapterEvent::FacetReady {
            path: self.path.to_path_buf(),
            value,
            provenance: Provenance {
                provider: info.id.clone(),
                version: info.version.clone(),
                confidence: None,
            },
        });
    }
}

/// Routes each decoded stream to the analyzers that asked for its spec.
struct FanOut {
    /// Parallel to the picks; each analyzer with the index of its spec.
    analyzers: Vec<(Box<dyn Analyzer>, usize)>,
}

impl FanOut {
    /// The distinct specs to decode, and the sink feeding fresh analyzers from them.
    fn new(picks: &[(Pick, &dyn AnalyzerFactory)]) -> (Vec<AudioSpec>, Self) {
        let mut specs: Vec<AudioSpec> = Vec::new();
        let analyzers = picks
            .iter()
            .map(|(_, factory)| {
                let analyzer = factory.create();
                let spec = analyzer.input();
                let index = specs.iter().position(|s| *s == spec).unwrap_or_else(|| {
                    specs.push(spec);
                    specs.len() - 1
                });
                (analyzer, index)
            })
            .collect();
        (specs, Self { analyzers })
    }

    fn finish(self, picks: &[(Pick, &dyn AnalyzerFactory)]) -> Vec<Attempt> {
        self.analyzers
            .into_iter()
            .zip(picks)
            .map(|((mut analyzer, _), (pick, _))| Attempt {
                provider: pick.provider,
                kinds: vec![pick.kind],
                result: guarded(|| analyzer.finish())
                    .and_then(|r| r)
                    .map(|value| vec![value]),
            })
            .collect()
    }
}

impl BlockSink for FanOut {
    fn begin(&mut self, props: &AudioProps) {
        for (analyzer, _) in &mut self.analyzers {
            analyzer.begin(props);
        }
    }

    fn block(&mut self, spec: usize, data: &[f32]) {
        for (analyzer, _) in self.analyzers.iter_mut().filter(|(_, s)| *s == spec) {
            analyzer.process(data);
        }
    }
}

/// Providers are plugins; a panic in one fails that provider instead of the worker.
fn guarded<T>(call: impl FnOnce() -> T) -> Result<T, String> {
    panic::catch_unwind(AssertUnwindSafe(call))
        .map_err(|payload| format!("panicked: {}", panic_message(payload.as_ref())))
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic")
}

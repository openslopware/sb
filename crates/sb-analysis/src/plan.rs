//! The staged planner: one request, run to completion or cancellation on the worker thread.
//!
//! Each round asks the policy for every facet still owed, answers what the cache holds, then
//! runs the earliest stage that has work: cheap file analyzers, one decode shared by the
//! cheapest tier of picked stream analyzers, expensive file analyzers. A facet is settled once the policy picks no
//! provider that has not run for it yet. Each round settles a facet or runs a provider that had
//! not run for its facet, so the loop ends. A changing file restarts the request at most three
//! times before its remaining unsuccessful facets fail.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::thread;

use crate::engine::{Reporter, Request};
use crate::registry::{ProviderIdx, Registry, Role};
use sb_core::{
    AdapterEvent, Analyzer, AnalyzerFactory, AudioProps, AudioSpec, BlockSink, CancelToken,
    Candidate, DecodeError, Facet, FacetFile, FacetKey, FacetKind, FacetStore, FacetValue,
    FileAnalyzer, Provenance, ProviderInfo, SelectionPolicy,
};

/// A facet the request still owes, and how each provider that ran for it fared, in run order.
/// A provider appears at most once; `Err` holds its error prefixed with its id.
struct Owed {
    kind: FacetKind,
    ran: Vec<(ProviderIdx, Result<(), String>)>,
}

impl Owed {
    fn has_run(&self, provider: ProviderIdx) -> bool {
        self.ran.iter().any(|(p, _)| *p == provider)
    }

    fn failed(&self, provider: ProviderIdx) -> bool {
        self.ran.iter().any(|(p, r)| *p == provider && r.is_err())
    }

    fn produced(&self) -> bool {
        self.ran.iter().any(|(_, r)| r.is_ok())
    }

    fn last_error(&self) -> Option<&str> {
        self.ran
            .iter()
            .rev()
            .find_map(|(_, r)| r.as_ref().err().map(String::as_str))
    }
}

fn record(owed: &mut [Owed], kind: FacetKind, provider: ProviderIdx, outcome: Result<(), String>) {
    if let Some(o) = owed.iter_mut().find(|o| o.kind == kind) {
        o.ran.push((provider, outcome));
    }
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
    result: Result<Vec<Facet>, String>,
}

impl Attempt {
    fn facet(&self, kind: FacetKind) -> Option<&Facet> {
        self.result
            .as_ref()
            .ok()?
            .iter()
            .find(|f| f.value.kind() == kind)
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

const MAX_FILE_CHANGE_RESTARTS: usize = 3;

/// Restarts against a new stamp, or fails the remaining unsuccessful facets after the restart
/// budget is exhausted. A facet reported by an earlier attempt is never terminally failed.
fn restart_after_change(
    request: &Request,
    restarts: &mut usize,
    produced: &[FacetKind],
    owed: &[Owed],
    reporter: &Reporter,
    context: &str,
) -> bool {
    if *restarts < MAX_FILE_CHANGE_RESTARTS {
        *restarts += 1;
        log::warn!(
            "file changed during {context}: {}; restarting against the new stamp ({}/{MAX_FILE_CHANGE_RESTARTS})",
            request.path.display(),
            *restarts
        );
        return true;
    }
    log::warn!(
        "file kept changing during {context}: {}; giving up after {MAX_FILE_CHANGE_RESTARTS} restarts",
        request.path.display()
    );
    for facet in owed
        .iter()
        .filter(|o| !o.produced() && !produced.contains(&o.kind))
    {
        reporter.emit(AdapterEvent::FacetFailed {
            path: request.path.clone(),
            kind: facet.kind,
            message: "file keeps changing".into(),
        });
    }
    false
}

pub(crate) fn run(
    request: &Request,
    root: Option<&Path>,
    registry: &Registry,
    policy: &dyn SelectionPolicy,
    store: &dyn FacetStore,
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
    let mut restarts = 0;
    let mut produced = Vec::new();
    'request: loop {
        if cancel.is_cancelled() {
            return;
        }
        let stamp = FacetFile::read(&request.path, root);
        let mut owed: Vec<Owed> = request
            .kinds
            .iter()
            .map(|&kind| Owed {
                kind,
                ran: Vec::new(),
            })
            .collect();
        let mut known: Vec<FacetValue> = Vec::new();
        while !owed.is_empty() && !cancel.is_cancelled() {
            if FacetFile::read(&request.path, root) != stamp {
                if !restart_after_change(
                    request,
                    &mut restarts,
                    &produced,
                    &owed,
                    reporter,
                    "analysis",
                ) {
                    return;
                }
                continue 'request;
            }
            let picks = ctx.pick(&mut owed, &known, &produced);
            let mut waiting = Vec::with_capacity(picks.len());
            let mut cache_answer = false;
            for pick in picks {
                if FacetFile::read(&request.path, root) != stamp {
                    if !restart_after_change(
                        request,
                        &mut restarts,
                        &produced,
                        &owed,
                        reporter,
                        "cache lookup",
                    ) {
                        return;
                    }
                    continue 'request;
                }
                let info = &registry.provider(pick.provider).info;
                let key = FacetKey::new(info, pick.kind);
                let facet = match stamp.as_ref() {
                    Some(stamp) => match store.get(stamp, &key) {
                        Ok(facet) => facet,
                        Err(error) => {
                            log::warn!(
                                "facet cache read failed for {}: {error}",
                                ctx.path.display()
                            );
                            None
                        }
                    },
                    None => None,
                };
                let Some(facet) = facet else {
                    waiting.push(pick);
                    continue;
                };
                if FacetFile::read(&request.path, root) != stamp {
                    if !restart_after_change(
                        request,
                        &mut restarts,
                        &produced,
                        &owed,
                        reporter,
                        "cached facet emission",
                    ) {
                        return;
                    }
                    continue 'request;
                }
                known.push(facet.value.clone());
                ctx.ready(info, facet);
                if !produced.contains(&pick.kind) {
                    produced.push(pick.kind);
                }
                record(&mut owed, pick.kind, pick.provider, Ok(()));
                cache_answer = true;
            }
            // A cache answer changes `known`, so the policy picks again before anything runs.
            if cache_answer {
                continue;
            }
            let attempts = ctx.execute(ctx.plan(&waiting));
            for attempt in attempts {
                if FacetFile::read(&request.path, root) != stamp {
                    if !restart_after_change(
                        request,
                        &mut restarts,
                        &produced,
                        &owed,
                        reporter,
                        "analysis",
                    ) {
                        return;
                    }
                    continue 'request;
                }
                ctx.announce(&attempt);
                for &kind in &attempt.kinds {
                    if attempt.facet(kind).is_some() && !produced.contains(&kind) {
                        produced.push(kind);
                    }
                }
                absorb(
                    ctx.path,
                    registry,
                    store,
                    stamp.as_ref(),
                    &mut owed,
                    &mut known,
                    attempt,
                );
            }
        }
        return;
    }
}

fn provider_failure_log(path: &Path, provider: &str, kind: FacetKind, message: &str) -> String {
    format!(
        "{provider} failed for {kind:?} on {}: {message}",
        path.display()
    )
}

/// Records how a provider run fared for each facet it was picked for, and caches what it
/// produced.
fn absorb(
    path: &Path,
    registry: &Registry,
    store: &dyn FacetStore,
    stamp: Option<&FacetFile>,
    owed: &mut [Owed],
    known: &mut Vec<FacetValue>,
    attempt: Attempt,
) {
    let info = &registry.provider(attempt.provider).info;
    for &kind in &attempt.kinds {
        let outcome = match (&attempt.result, attempt.facet(kind)) {
            (Ok(_), Some(_)) => Ok(()),
            (Ok(_), None) => {
                log::debug!("{} found no {kind:?}", info.id);
                Err(format!("{}: produced no {kind:?} facet", info.id))
            }
            (Err(message), _) => {
                log::warn!("{}", provider_failure_log(path, &info.id, kind, message));
                Err(format!("{}: {message}", info.id))
            }
        };
        record(owed, kind, attempt.provider, outcome);
    }
    let Ok(facets) = attempt.result else { return };
    for facet in facets
        .into_iter()
        .filter(|f| info.produces.contains(&f.value.kind()))
    {
        known.push(facet.value.clone());
        if let Some(stamp) = stamp
            && let Err(error) = store.put(stamp, FacetKey::new(info, facet.value.kind()), facet)
        {
            log::warn!("facet cache write failed for {}: {error}", info.id);
        }
    }
}

impl Ctx<'_> {
    /// Asks the policy for every owed facet and picks each chosen provider that has not run for
    /// it yet. Facets with no such provider are settled and leave `owed`.
    fn pick(
        &self,
        owed: &mut Vec<Owed>,
        known: &[FacetValue],
        produced: &[FacetKind],
    ) -> Vec<Pick> {
        let mut picks = Vec::new();
        owed.retain(|o| {
            let list = self.registry.list(o.kind);
            let candidates: Vec<Candidate> = list
                .iter()
                .map(|&idx| Candidate {
                    info: &self.registry.provider(idx).info,
                    failed: o.failed(idx),
                })
                .collect();
            let chosen = self.policy.select(o.kind, &candidates, known);
            let mut fresh: Vec<ProviderIdx> = Vec::new();
            for id in &chosen {
                let found = list
                    .iter()
                    .copied()
                    .find(|&idx| self.registry.provider(idx).info.id == *id);
                if let Some(idx) = found.filter(|&idx| !o.has_run(idx) && !fresh.contains(&idx)) {
                    fresh.push(idx);
                }
            }
            if fresh.is_empty() {
                self.settle(o, &candidates, &chosen, produced);
                return false;
            }
            picks.extend(fresh.into_iter().map(|provider| Pick {
                kind: o.kind,
                provider,
            }));
            true
        });
        picks
    }

    /// Reports `FacetFailed` for a settled facet that no attempt produced.
    fn settle(
        &self,
        o: &Owed,
        candidates: &[Candidate],
        chosen: &[String],
        produced: &[FacetKind],
    ) {
        if o.produced() || produced.contains(&o.kind) {
            return;
        }
        let message = if candidates.iter().all(|c| c.failed) {
            o.last_error().map_or_else(
                || format!("no provider configured for {:?}", o.kind),
                Into::into,
            )
        } else if chosen.is_empty() {
            format!("selection policy skipped {:?}", o.kind)
        } else {
            log::warn!(
                "policy chose no usable provider for {:?}: {chosen:?}",
                o.kind
            );
            format!("selection policy chose no usable provider for {:?}", o.kind)
        };
        self.reporter.emit(AdapterEvent::FacetFailed {
            path: self.path.to_path_buf(),
            kind: o.kind,
            message,
        });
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
        // One decode per cost tier, cheapest first (ADR-0013): a slower analyzer must not hold up
        // the facets of a cheaper one. The rest stay owed and are picked again next round.
        let cost = |(pick, _): &(Pick, _)| self.registry.provider(pick.provider).info.cost;
        if let Some(cheapest) = plan.decode.iter().map(cost).min() {
            plan.decode.retain(|entry| cost(entry) == cheapest);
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
            attempts.push(attempt);
        }
        attempts
    }

    /// One decode for the given stream analyzers: the first decoder that accepts the file,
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
                    return fan_out.finish(picks);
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
            if let Some(facet) = attempt.facet(kind) {
                self.ready(info, facet.clone());
            }
        }
    }

    fn ready(&self, info: &ProviderInfo, facet: Facet) {
        self.reporter.emit(AdapterEvent::FacetReady {
            path: self.path.to_path_buf(),
            value: facet.value,
            provenance: Provenance {
                provider: info.id.clone(),
                version: info.version.clone(),
                confidence: facet.confidence,
            },
            priority: self.reporter.priority,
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
                    .map(|facet| vec![facet]),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_failure_log_includes_the_file_path() {
        assert_eq!(
            provider_failure_log(
                Path::new("/lib/one shots/kick.wav"),
                "tempo",
                FacetKind::Tempo,
                "no onsets to detect a tempo from: the audio is silent or steady"
            ),
            "tempo failed for Tempo on /lib/one shots/kick.wav: no onsets to detect a tempo from: the audio is silent or steady"
        );
    }
}

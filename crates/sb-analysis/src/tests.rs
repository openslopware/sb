//! Engine behaviour through the `Analysis` port and the events it emits, with sb-core fakes.

use std::fs::{self, File};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use sb_core::fakes::{DecodeScript, FakeAnalyzerFactory, FakeDecoder, FakeFileAnalyzer};
use sb_core::signals::{Signal, sine};
use sb_core::{
    AdapterEvent, Analysis, AudioProps, AudioSpec, Basis, BlockSink, CancelToken, Candidate,
    Channels, Cost, DecodeError, Decoder, EventQueue, Facet, FacetFile, FacetKey, FacetKind,
    FacetStore, FacetValue, FileAnalyzer, IndexStoreError, PeakBucket, Peaks, Priority,
    ProviderInfo, Region, SelectionPolicy, Tempo, event_channel,
};

use crate::cache::LruFacetStore;
use crate::{AllListed, ByKind, Engine, FirstListed, Registry, RegistryError};

use FacetKind::{Peaks as PEAKS, Properties as PROPS, Tempo as TEMPO};

const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(150);

fn signal() -> Signal {
    sine(440.0, 0.5, 48_000, 2, 4_800)
}

fn info(id: &str, produces: &[FacetKind], cost: Cost) -> ProviderInfo {
    ProviderInfo {
        id: id.into(),
        version: "1".into(),
        produces: produces.to_vec(),
        cost,
    }
}

fn properties() -> Facet {
    FacetValue::Properties(signal().props()).into()
}

fn peaks_value() -> FacetValue {
    FacetValue::Peaks(Arc::new(Peaks {
        buckets: vec![PeakBucket {
            min: -0.5,
            max: 0.5,
            ..PeakBucket::default()
        }],
        frames: 4_800,
    }))
}

fn peaks() -> Facet {
    peaks_value().into()
}

fn probe(id: &str, result: Result<Vec<Facet>, String>) -> FakeFileAnalyzer {
    FakeFileAnalyzer::new(info(id, &[PROPS], Cost::Cheap), result)
}

fn peaks_analyzer(id: &str, result: Result<Facet, String>) -> FakeAnalyzerFactory {
    FakeAnalyzerFactory::new(id, PEAKS, AudioSpec::MONO, result)
}

fn decoder_for(paths: &[&Path]) -> FakeDecoder {
    let decoder = FakeDecoder::new("dec");
    for path in paths {
        decoder.insert(*path, DecodeScript::Audio(signal()));
    }
    decoder
}

/// An event reduced to what the tests assert: the file, the facet, and the provider that
/// produced it or the failure message.
#[derive(Clone, Debug, PartialEq)]
enum Seen {
    Ready(PathBuf, FacetKind, String),
    Failed(PathBuf, FacetKind, String),
}

fn ready(path: &Path, kind: FacetKind, provider: &str) -> Seen {
    Seen::Ready(path.into(), kind, provider.into())
}

fn seen(event: AdapterEvent) -> Seen {
    match event {
        AdapterEvent::FacetReady {
            path,
            value,
            provenance,
            ..
        } => Seen::Ready(path, value.kind(), provenance.provider),
        AdapterEvent::FacetFailed {
            path,
            kind,
            message,
        } => Seen::Failed(path, kind, message),
        other => panic!("unexpected event {other:?}"),
    }
}

struct Rig {
    engine: Engine,
    queue: EventQueue,
}

fn rig(registry: Registry, policy: Arc<dyn SelectionPolicy>) -> Rig {
    let (sink, queue, _wake) = event_channel();
    Rig {
        engine: Engine::new(sink, registry, policy),
        queue,
    }
}

impl Rig {
    fn request(&self, path: &Path, kinds: &[FacetKind]) {
        self.engine.request(path, kinds, Priority::Interactive);
    }

    /// The next `n` events; fails the test if they do not arrive within `WAIT`.
    fn take(&self, n: usize) -> Vec<Seen> {
        (0..n)
            .map(|i| match self.queue.recv_timeout(WAIT) {
                Some(event) => seen(event),
                None => panic!("only {i} of {n} events arrived"),
            })
            .collect()
    }

    /// Whatever else arrives before the engine goes quiet.
    fn rest(&self) -> Vec<Seen> {
        std::iter::from_fn(|| self.queue.recv_timeout(QUIET))
            .map(seen)
            .collect()
    }
}

fn sorted(mut seen: Vec<Seen>) -> Vec<Seen> {
    seen.sort_by_key(|s| format!("{s:?}"));
    seen
}

fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn paths(calls: &[sb_core::fakes::DecodeCall]) -> Vec<PathBuf> {
    calls.iter().map(|c| c.path.clone()).collect()
}

#[test]
fn one_decode_feeds_every_stream_analyzer_its_own_spec() {
    let a = Path::new("/a.wav");
    let decoder = decoder_for(&[a]);
    let half_rate = AudioSpec {
        rate: Some(24_000),
        channels: Channels::Native,
    };
    let peaks_stream = peaks_analyzer("peaks", Ok(peaks()));
    let props_stream = FakeAnalyzerFactory::new("props-stream", PROPS, half_rate, Ok(properties()));
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .analyzer(Arc::new(peaks_stream.clone()))
        .analyzer(Arc::new(props_stream.clone()))
        .providers(PEAKS, ["peaks"])
        .providers(PROPS, ["props-stream"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PEAKS, PROPS]);

    assert_eq!(
        sorted(rig.take(2)),
        sorted(vec![
            ready(a, PEAKS, "peaks"),
            ready(a, PROPS, "props-stream")
        ])
    );
    assert_eq!(rig.rest(), []);
    let calls = decoder.calls();
    assert_eq!(calls.len(), 1, "one decode for both analyzers");
    assert_eq!(calls[0].specs, [AudioSpec::MONO, half_rate]);
    assert_eq!(
        peaks_stream.frames_seen(),
        [4_800],
        "mono at the source rate"
    );
    assert_eq!(
        props_stream.frames_seen(),
        [2_400],
        "native at half the rate"
    );
}

#[test]
fn a_cheap_stream_analyzer_reports_from_its_own_decode_before_a_slower_one() {
    let a = Path::new("/a.wav");
    let decoder = decoder_for(&[a]);
    let half_rate = AudioSpec {
        rate: Some(24_000),
        channels: Channels::Mono,
    };
    let tempo = FacetValue::Tempo(Tempo {
        bpm: 120.0,
        basis: Basis::Signal,
        map: None,
    });
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .analyzer(Arc::new(
            FakeAnalyzerFactory::new("tempo", TEMPO, half_rate, Ok(tempo.into()))
                .with_cost(Cost::Moderate),
        ))
        .analyzer(Arc::new(
            peaks_analyzer("peaks", Ok(peaks())).with_cost(Cost::Cheap),
        ))
        .providers(TEMPO, ["tempo"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[TEMPO, PEAKS]);

    assert_eq!(
        rig.take(2),
        [ready(a, PEAKS, "peaks"), ready(a, TEMPO, "tempo")],
        "the cheap facet first, though requested second"
    );
    assert_eq!(rig.rest(), []);
    let specs: Vec<_> = decoder.calls().into_iter().map(|c| c.specs).collect();
    assert_eq!(
        specs,
        [vec![AudioSpec::MONO], vec![half_rate]],
        "one decode per tier"
    );
}

/// FirstListed plus a record of what `known` held at each `select`.
#[derive(Default)]
struct KnownRecorder {
    seen: Mutex<Vec<(FacetKind, Vec<FacetKind>)>>,
}

impl SelectionPolicy for KnownRecorder {
    fn uses_known(&self) -> bool {
        true
    }

    fn select(
        &self,
        kind: FacetKind,
        candidates: &[Candidate],
        known: &[FacetValue],
    ) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .push((kind, known.iter().map(FacetValue::kind).collect()));
        FirstListed.select(kind, candidates, known)
    }
}

#[test]
fn a_policy_using_known_sees_stage_one_facets_before_the_decode() {
    let a = Path::new("/a.wav");
    let decoder = decoder_for(&[a]);
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .file_analyzer(Arc::new(probe("probe", Ok(vec![properties()]))))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PROPS, ["probe"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let policy = Arc::new(KnownRecorder::default());
    let rig = rig(registry, policy.clone());

    rig.request(a, &[PEAKS, PROPS]);

    assert_eq!(
        rig.take(2),
        [ready(a, PROPS, "probe"), ready(a, PEAKS, "peaks")],
        "stage 1 reports before the decode"
    );
    assert!(
        policy.seen.lock().unwrap().contains(&(PEAKS, vec![PROPS])),
        "the decode stage was planned with the stage-1 facet known"
    );
}

#[test]
fn expensive_file_analyzers_run_after_the_decode() {
    let a = Path::new("/a.wav");
    let registry = Registry::builder()
        .decoder(Arc::new(decoder_for(&[a])))
        .file_analyzer(Arc::new(FakeFileAnalyzer::new(
            info("tool", &[PROPS], Cost::Expensive),
            Ok(vec![properties()]),
        )))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PROPS, ["tool"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PROPS, PEAKS]);

    assert_eq!(
        rig.take(2),
        [ready(a, PEAKS, "peaks"), ready(a, PROPS, "tool")]
    );
}

/// A cheap probe that only succeeds if the decode starts while it runs.
struct NeedsConcurrentDecode {
    decoder: FakeDecoder,
}

impl FileAnalyzer for NeedsConcurrentDecode {
    fn info(&self) -> ProviderInfo {
        info("probe", &[PROPS], Cost::Cheap)
    }

    fn analyze(&self, _path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.decoder.calls().is_empty() {
            if Instant::now() > deadline {
                return Err("the decode waited for stage 1".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(vec![properties()])
    }
}

#[test]
fn a_policy_ignoring_known_starts_the_decode_alongside_stage_one() {
    let a = Path::new("/a.wav");
    let decoder = decoder_for(&[a]);
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .file_analyzer(Arc::new(NeedsConcurrentDecode { decoder }))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PROPS, ["probe"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PROPS, PEAKS]);

    assert_eq!(
        sorted(rig.take(2)),
        sorted(vec![ready(a, PROPS, "probe"), ready(a, PEAKS, "peaks")])
    );
}

#[test]
fn falls_back_to_the_next_decoder_that_accepts_the_file() {
    let a = Path::new("/a.wav");
    let refuses = FakeDecoder::new("refuses");
    let broken = FakeDecoder::new("broken");
    broken.insert(a, DecodeScript::Fail(DecodeError::Failed("corrupt".into())));
    let works = FakeDecoder::new("works");
    works.insert(a, DecodeScript::Audio(signal()));
    let peaks_stream = peaks_analyzer("peaks", Ok(peaks()));
    let registry = Registry::builder()
        .decoder(Arc::new(refuses.clone()))
        .decoder(Arc::new(broken.clone()))
        .decoder(Arc::new(works.clone()))
        .analyzer(Arc::new(peaks_stream.clone()))
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PEAKS]);

    assert_eq!(rig.take(1), [ready(a, PEAKS, "peaks")]);
    assert_eq!(rig.rest(), []);
    assert_eq!(refuses.calls().len(), 0, "can_decode false: never called");
    assert_eq!(broken.calls().len(), 1);
    assert_eq!(works.calls().len(), 1);
    assert_eq!(
        peaks_stream.frames_seen(),
        [4_800],
        "only the analyzer fed by the successful decode finished"
    );
}

#[test]
fn falls_back_to_the_next_provider_in_the_list() {
    let a = Path::new("/a.wav");
    let registry = Registry::builder()
        .decoder(Arc::new(decoder_for(&[a])))
        .file_analyzer(Arc::new(probe("probe-a", Err("no tags".into()))))
        .file_analyzer(Arc::new(probe("probe-b", Ok(vec![properties()]))))
        .analyzer(Arc::new(peaks_analyzer("peaks-a", Err("too short".into()))))
        .analyzer(Arc::new(peaks_analyzer("peaks-b", Ok(peaks()))))
        .providers(PROPS, ["probe-a", "probe-b"])
        .providers(PEAKS, ["peaks-a", "peaks-b"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PROPS, PEAKS]);

    assert_eq!(
        sorted(rig.take(2)),
        sorted(vec![ready(a, PROPS, "probe-b"), ready(a, PEAKS, "peaks-b")])
    );
    assert_eq!(rig.rest(), [], "no FacetFailed while a fallback succeeds");
}

#[test]
fn facet_failed_only_once_every_candidate_failed() {
    let a = Path::new("/a.wav");
    let registry = Registry::builder()
        .decoder(Arc::new(decoder_for(&[a])))
        .analyzer(Arc::new(peaks_analyzer("peaks-a", Err("too short".into()))))
        .analyzer(Arc::new(peaks_analyzer(
            "peaks-b",
            Err("out of memory".into()),
        )))
        .providers(PEAKS, ["peaks-a", "peaks-b"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PEAKS]);

    let events = rig.take(1);
    let [Seen::Failed(path, PEAKS, message)] = events.as_slice() else {
        panic!("expected one FacetFailed, got {events:?}");
    };
    assert_eq!(path, a);
    assert!(message.contains("out of memory"), "last error: {message}");
    assert_eq!(rig.rest(), [], "exactly one FacetFailed");
}

struct SkipEverything;

impl SelectionPolicy for SkipEverything {
    fn uses_known(&self) -> bool {
        false
    }

    fn select(&self, _: FacetKind, _: &[Candidate], _: &[FacetValue]) -> Vec<String> {
        Vec::new()
    }
}

#[test]
fn a_facet_the_policy_skips_is_reported_failed() {
    let a = Path::new("/a.wav");
    let decoder = decoder_for(&[a]);
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .file_analyzer(Arc::new(probe("probe", Ok(vec![properties()]))))
        .providers(PEAKS, ["peaks"])
        .providers(PROPS, ["probe"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(SkipEverything));

    rig.request(a, &[PEAKS, PROPS]);

    let events = sorted(rig.take(2));
    let [Seen::Failed(_, PEAKS, _), Seen::Failed(_, PROPS, _)] = events.as_slice() else {
        panic!("expected FacetFailed for both kinds, got {events:?}");
    };
    assert_eq!(rig.rest(), [], "one answer per kind");
    assert!(decoder.calls().is_empty(), "no provider ran");
}

#[test]
fn a_failing_decode_fails_the_stream_facets() {
    let a = Path::new("/a.wav");
    let decoder = FakeDecoder::new("dec");
    decoder.insert(
        a,
        DecodeScript::Fail(DecodeError::Failed("truncated".into())),
    );
    let registry = Registry::builder()
        .decoder(Arc::new(decoder))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PEAKS]);

    let events = rig.take(1);
    let [Seen::Failed(_, PEAKS, message)] = events.as_slice() else {
        panic!("expected one FacetFailed, got {events:?}");
    };
    assert!(message.contains("truncated"), "{message}");
}

#[test]
fn a_kind_without_providers_fails() {
    let a = Path::new("/a.wav");
    let rig = rig(Registry::builder().build().unwrap(), Arc::new(FirstListed));

    rig.request(a, &[PEAKS]);

    assert!(matches!(
        rig.take(1).as_slice(),
        [Seen::Failed(_, PEAKS, _)]
    ));
}

#[test]
fn a_file_analyzer_picked_for_two_facets_runs_once() {
    let a = Path::new("/a.wav");
    let both = FakeFileAnalyzer::new(
        info("both", &[PROPS, PEAKS], Cost::Cheap),
        Ok(vec![properties(), peaks()]),
    );
    let registry = Registry::builder()
        .file_analyzer(Arc::new(both.clone()))
        .providers(PROPS, ["both"])
        .providers(PEAKS, ["both"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PROPS, PEAKS]);

    assert_eq!(
        rig.take(2),
        [ready(a, PROPS, "both"), ready(a, PEAKS, "both")]
    );
    assert_eq!(both.calls().len(), 1);
}

struct Panics;

impl FileAnalyzer for Panics {
    fn info(&self) -> ProviderInfo {
        info("panics", &[PROPS], Cost::Cheap)
    }

    fn analyze(&self, _path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
        panic!("probe bug");
    }
}

#[test]
fn a_panicking_provider_counts_as_failed() {
    let a = Path::new("/a.wav");
    let registry = Registry::builder()
        .file_analyzer(Arc::new(Panics))
        .file_analyzer(Arc::new(probe("probe", Ok(vec![properties()]))))
        .providers(PROPS, ["panics", "probe"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PROPS]);

    assert_eq!(rig.take(1), [ready(a, PROPS, "probe")]);
}

#[test]
fn a_newer_request_supersedes_and_cancels_the_running_one() {
    let a = Path::new("/a.wav");
    let b = Path::new("/b.wav");
    let decoder = decoder_for(&[b]);
    decoder.insert(a, DecodeScript::HangUntilCancelled);
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .file_analyzer(Arc::new(probe("probe", Ok(vec![properties()]))))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PROPS, ["probe"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(a, &[PROPS, PEAKS]);
    eventually("A's decode to start", || !decoder.calls().is_empty());
    let before = rig.queue.drain().map(seen).collect::<Vec<_>>();
    assert!(
        before.iter().all(|s| *s == ready(a, PROPS, "probe")),
        "{before:?}"
    );
    rig.request(b, &[PROPS, PEAKS]);

    assert_eq!(
        sorted(rig.take(2)),
        sorted(vec![ready(b, PROPS, "probe"), ready(b, PEAKS, "peaks")]),
        "B runs only once A's hanging decode returned, so A's decode was cancelled"
    );
    assert_eq!(rig.rest(), [], "nothing more for A");
    assert_eq!(paths(&decoder.calls()), [a, b]);
}

/// Waits for `open` (or the cancel token) before decoding. Records the paths it started on.
#[derive(Clone)]
struct GatedDecoder {
    inner: FakeDecoder,
    open: Arc<AtomicBool>,
    started: Arc<Mutex<Vec<PathBuf>>>,
}

impl GatedDecoder {
    fn new(inner: FakeDecoder) -> Self {
        Self {
            inner,
            open: Arc::default(),
            started: Arc::default(),
        }
    }

    fn started(&self) -> Vec<PathBuf> {
        self.started.lock().unwrap().clone()
    }

    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
}

impl Decoder for GatedDecoder {
    fn info(&self) -> ProviderInfo {
        self.inner.info()
    }

    fn can_decode(&self, path: &Path) -> bool {
        self.inner.can_decode(path)
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        self.started.lock().unwrap().push(path.into());
        while !self.open.load(Ordering::SeqCst) {
            if cancel.is_cancelled() {
                return Err(DecodeError::Cancelled);
            }
            thread::sleep(Duration::from_millis(1));
        }
        self.inner.decode(path, specs, range, sink, cancel)
    }
}

fn gated_rig(files: &[&Path]) -> (Rig, GatedDecoder) {
    let decoder = GatedDecoder::new(decoder_for(files));
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    (rig(registry, Arc::new(FirstListed)), decoder)
}

#[test]
fn a_request_identical_to_the_running_one_keeps_it() {
    let a = Path::new("/a.wav");
    let (rig, decoder) = gated_rig(&[a]);

    rig.request(a, &[PEAKS]);
    eventually("A's decode to start", || !decoder.started().is_empty());
    rig.request(a, &[PEAKS, PEAKS]);
    decoder.open();

    assert_eq!(rig.take(1), [ready(a, PEAKS, "peaks")]);
    assert_eq!(rig.rest(), []);
    assert_eq!(decoder.started(), [a], "not restarted");
}

#[test]
fn returning_to_a_superseded_file_runs_it_again_and_drops_the_one_between() {
    let a = Path::new("/a.wav");
    let b = Path::new("/b.wav");
    let (rig, decoder) = gated_rig(&[a, b]);

    rig.request(a, &[PEAKS]);
    eventually("A's decode to start", || !decoder.started().is_empty());
    rig.request(b, &[PEAKS]);
    rig.request(a, &[PEAKS]);
    decoder.open();

    assert_eq!(rig.take(1), [ready(a, PEAKS, "peaks")]);
    assert_eq!(
        rig.rest(),
        [],
        "the cancelled first run of A reports nothing"
    );
    assert_eq!(decoder.started(), [a, a], "B never ran");
}

#[test]
fn background_requests_wait_behind_interactive_ones() {
    let a = Path::new("/a.wav");
    let b = Path::new("/b.wav");
    let c = Path::new("/c.wav");
    let (rig, decoder) = gated_rig(&[a, b, c]);

    rig.request(a, &[PEAKS]);
    eventually("A's decode to start", || !decoder.started().is_empty());
    rig.engine.request(b, &[PEAKS], Priority::Background);
    rig.request(c, &[PEAKS]);
    decoder.open();

    assert_eq!(
        rig.take(2),
        [ready(c, PEAKS, "peaks"), ready(b, PEAKS, "peaks")]
    );
    assert_eq!(decoder.started(), [a, c, b]);
}

#[test]
fn background_idle_ignores_interactive_requests() {
    let a = Path::new("/a.wav");
    let (rig, decoder) = gated_rig(&[a]);
    assert!(rig.engine.background_idle());
    assert_eq!(rig.engine.background_pending(), 0);

    rig.request(a, &[PEAKS]);
    eventually("A's interactive decode to start", || {
        !decoder.started().is_empty()
    });
    assert!(
        rig.engine.background_idle(),
        "audition work must not hold the background index status open"
    );
    assert_eq!(rig.engine.background_pending(), 0);

    decoder.open();
    assert_eq!(rig.take(1), [ready(a, PEAKS, "peaks")]);
    eventually("interactive cleanup", || rig.engine.background_idle());
}

#[test]
fn background_idle_tracks_running_and_queued_requests() {
    let a = Path::new("/a.wav");
    let b = Path::new("/b.wav");
    let (rig, decoder) = gated_rig(&[a, b]);
    assert!(rig.engine.background_idle());
    assert_eq!(rig.engine.background_pending(), 0);

    rig.engine.request(a, &[PEAKS], Priority::Background);
    eventually("A's background decode to start", || {
        !decoder.started().is_empty()
    });
    assert!(!rig.engine.background_idle());
    assert_eq!(rig.engine.background_pending(), 1);
    rig.engine.request(b, &[PEAKS], Priority::Background);
    assert!(!rig.engine.background_idle(), "B is still queued");
    assert_eq!(rig.engine.background_pending(), 2);

    decoder.open();
    assert_eq!(
        rig.take(2),
        [ready(a, PEAKS, "peaks"), ready(b, PEAKS, "peaks")]
    );
    eventually("background queue to drain", || rig.engine.background_idle());
    assert_eq!(rig.engine.background_pending(), 0);
}

#[test]
fn an_interactive_request_preempts_running_background_work() {
    let a = Path::new("/a.wav");
    let b = Path::new("/b.wav");
    let (rig, decoder) = gated_rig(&[a, b]);

    rig.engine.request(b, &[PEAKS], Priority::Background);
    eventually("B's decode to start", || !decoder.started().is_empty());
    assert_eq!(rig.engine.background_pending(), 1);
    rig.request(a, &[PEAKS]);
    assert_eq!(
        rig.engine.background_pending(),
        1,
        "the cancelled attempt and its requeue are not double-counted"
    );
    eventually("A's decode to start", || decoder.started().len() == 2);
    assert_eq!(
        rig.engine.background_pending(),
        1,
        "the preempted background request is requeued, not settled"
    );
    decoder.open();

    assert_eq!(
        rig.take(2),
        [ready(a, PEAKS, "peaks"), ready(b, PEAKS, "peaks")],
        "B resumes after A"
    );
    assert_eq!(decoder.started(), [b, a, b]);
    eventually("preempted background cleanup", || {
        rig.engine.background_pending() == 0
    });
}

#[test]
fn background_pending_drops_when_analysis_fails() {
    let a = Path::new("/a.wav");
    let decoder = GatedDecoder::new(decoder_for(&[a]));
    decoder
        .inner
        .insert(a, DecodeScript::Fail(DecodeError::Failed("broken".into())));
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.engine.request(a, &[PEAKS], Priority::Background);
    eventually("failing background decode to start", || {
        !decoder.started().is_empty()
    });
    assert_eq!(rig.engine.background_pending(), 1);
    decoder.open();

    let events = rig.take(1);
    assert!(matches!(&events[0], Seen::Failed(_, PEAKS, _)));
    eventually("failed background cleanup", || {
        rig.engine.background_pending() == 0
    });
}

#[test]
fn cancel_background_drops_queued_background_work() {
    let a = Path::new("/a.wav");
    let b = Path::new("/b.wav");
    let (rig, decoder) = gated_rig(&[a, b]);

    rig.request(a, &[PEAKS]);
    eventually("A's decode to start", || !decoder.started().is_empty());
    rig.engine.request(b, &[PEAKS], Priority::Background);
    rig.engine.cancel_background();
    decoder.open();

    assert_eq!(rig.take(1), [ready(a, PEAKS, "peaks")]);
    assert_eq!(rig.rest(), []);
    assert_eq!(decoder.started(), [a]);
}

#[test]
fn cancel_background_suppresses_running_work_after_the_barrier() {
    let a = Path::new("/a.wav");
    let (rig, decoder) = gated_rig(&[a]);

    rig.engine.request(a, &[PEAKS], Priority::Background);
    eventually("background decode to start", || {
        !decoder.started().is_empty()
    });
    rig.engine.cancel_background();
    decoder.open();

    eventually("cancelled background cleanup", || {
        rig.engine.background_idle()
    });
    assert_eq!(rig.rest(), [], "no facet event may follow the barrier");
    assert_eq!(decoder.started(), [a]);
}

/// A real file, since cache keys include size and mtime. Removed on drop.
struct TempFile {
    dir: PathBuf,
    path: PathBuf,
}

impl TempFile {
    fn new(test: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sb-analysis-{}-{}-{test}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kick.wav");
        fs::write(&path, b"RIFF").unwrap();
        Self { dir, path }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct CacheRig {
    rig: Rig,
    probe: FakeFileAnalyzer,
    decoder: FakeDecoder,
}

fn cache_rig(path: &Path) -> CacheRig {
    let probe = probe("probe", Ok(vec![properties()]));
    let decoder = decoder_for(&[path]);
    let registry = Registry::builder()
        .decoder(Arc::new(decoder.clone()))
        .file_analyzer(Arc::new(probe.clone()))
        .analyzer(Arc::new(peaks_analyzer("peaks", Ok(peaks()))))
        .providers(PROPS, ["probe"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    CacheRig {
        rig: rig(registry, Arc::new(FirstListed)),
        probe,
        decoder,
    }
}

impl CacheRig {
    /// Requests both facets and returns how many times (probe, decoder) have run in total.
    fn analyse(&self, path: &Path) -> (usize, usize) {
        self.rig.request(path, &[PROPS, PEAKS]);
        assert_eq!(
            sorted(self.rig.take(2)),
            sorted(vec![
                ready(path, PROPS, "probe"),
                ready(path, PEAKS, "peaks")
            ])
        );
        (self.probe.calls().len(), self.decoder.calls().len())
    }
}

#[test]
fn a_cache_hit_runs_no_provider() {
    let file = TempFile::new("hit");
    let rig = cache_rig(&file.path);

    assert_eq!(rig.analyse(&file.path), (1, 1));
    assert_eq!(
        rig.analyse(&file.path),
        (1, 1),
        "second request served from the cache"
    );
}

#[test]
fn a_new_mtime_misses_the_cache() {
    let file = TempFile::new("mtime");
    let rig = cache_rig(&file.path);

    assert_eq!(rig.analyse(&file.path), (1, 1));
    File::options()
        .write(true)
        .open(&file.path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000))
        .unwrap();
    assert_eq!(rig.analyse(&file.path), (2, 2));
}

#[test]
fn a_new_size_misses_the_cache() {
    let file = TempFile::new("size");
    let rig = cache_rig(&file.path);
    let modified = fs::metadata(&file.path).unwrap().modified().unwrap();

    assert_eq!(rig.analyse(&file.path), (1, 1));
    let rewritten = File::create(&file.path).unwrap();
    rewritten.set_len(64).unwrap();
    rewritten.set_modified(modified).unwrap();
    assert_eq!(rig.analyse(&file.path), (2, 2));
}

/// One store outliving several engines, as a persistent index would across restarts.
#[derive(Clone)]
struct SharedStore(Arc<Mutex<LruFacetStore>>);

impl FacetStore for SharedStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        self.0.lock().unwrap().get(file, key)
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        self.0.lock().unwrap().put(file, key, facet)
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        self.0.lock().unwrap().clear()
    }

    fn retain(&self, present: &std::collections::HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        self.0.lock().unwrap().retain(present)
    }
}

#[test]
fn provenance_carries_the_provider_confidence_fresh_and_cached() {
    let file = TempFile::new("confidence");
    let tempo = FacetValue::Tempo(Tempo {
        bpm: 128.0,
        basis: Basis::Name,
        map: None,
    });
    let name_parser = FakeFileAnalyzer::new(
        info("name", &[TEMPO], Cost::Cheap),
        Ok(vec![Facet {
            value: tempo.clone(),
            confidence: Some(0.25),
        }]),
    );
    let stream = peaks_analyzer(
        "peaks",
        Ok(Facet {
            value: peaks_value(),
            confidence: Some(0.5),
        }),
    );
    let registry = Registry::builder()
        .decoder(Arc::new(decoder_for(&[&file.path])))
        .file_analyzer(Arc::new(name_parser.clone()))
        .analyzer(Arc::new(stream.clone()))
        .providers(TEMPO, ["name"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));
    let confidences = || {
        rig.request(&file.path, &[TEMPO, PEAKS]);
        let mut got: Vec<(FacetKind, Option<f32>)> = (0..2)
            .map(|_| match rig.queue.recv_timeout(WAIT) {
                Some(AdapterEvent::FacetReady {
                    value, provenance, ..
                }) => (value.kind(), provenance.confidence),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        got.sort_by_key(|(kind, _)| format!("{kind:?}"));
        got
    };
    let expected = vec![(PEAKS, Some(0.5)), (TEMPO, Some(0.25))];

    assert_eq!(confidences(), expected, "fresh");
    assert_eq!(confidences(), expected, "from the cache");
    assert_eq!(
        (name_parser.calls().len(), stream.frames_seen().len()),
        (1, 1),
        "second request served from the cache"
    );
}

#[test]
fn a_provider_version_bump_misses_the_cache() {
    let file = TempFile::new("version");
    let store = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let probe_calls = |version: &str| {
        let probe = FakeFileAnalyzer::new(
            ProviderInfo {
                version: version.into(),
                ..info("probe", &[PROPS], Cost::Cheap)
            },
            Ok(vec![properties()]),
        );
        let registry = Registry::builder()
            .file_analyzer(Arc::new(probe.clone()))
            .providers(PROPS, ["probe"])
            .build()
            .unwrap();
        let (sink, queue, _wake) = event_channel();
        let engine = Engine::with_store(
            sink,
            registry,
            Arc::new(FirstListed),
            Arc::new(store.clone()),
        );
        engine.request(&file.path, &[PROPS], Priority::Interactive);
        let event = queue.recv_timeout(WAIT).map(seen);
        assert_eq!(event, Some(ready(&file.path, PROPS, "probe")));
        probe.calls().len()
    };

    assert_eq!(probe_calls("1"), 1, "cold store");
    assert_eq!(probe_calls("1"), 0, "same version: served from the store");
    assert_eq!(probe_calls("2"), 1, "bumped version: runs again");
}

#[test]
fn a_low_confidence_tempo_store_hit_avoids_reanalysis() {
    let file = TempFile::new("low-confidence");
    let store = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let analyse = || {
        let tempo = FakeFileAnalyzer::new(
            info("tempo", &[TEMPO], Cost::Moderate),
            Ok(vec![bpm(93.0, Basis::Signal, Some(0.03))]),
        );
        let registry = Registry::builder()
            .file_analyzer(Arc::new(tempo.clone()))
            .providers(TEMPO, ["tempo"])
            .build()
            .unwrap();
        let (sink, queue, _wake) = event_channel();
        let engine = Engine::with_tempo_store(
            sink,
            registry,
            Arc::new(FirstListed),
            &file.dir,
            Arc::new(store.clone()),
        );
        engine.request(&file.path, &[TEMPO], Priority::Interactive);
        let event = queue.recv_timeout(WAIT).expect("tempo result");
        assert_eq!(reading(event), (TEMPO, "tempo".into(), Some(0.03)));
        tempo.calls().len()
    };

    assert_eq!(analyse(), 1, "cold store analyses the file");
    assert_eq!(
        analyse(),
        0,
        "a new engine serves the unchanged low-confidence facet from the store"
    );
}

#[test]
fn a_tempo_store_hit_survives_root_relocation() {
    let file = TempFile::new("relocation");
    let original = file.dir.join("original");
    fs::create_dir(&original).unwrap();
    let original_file = original.join("beat.wav");
    fs::write(&original_file, b"audio").unwrap();
    let store = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let analyse = |root: &Path, path: &Path| {
        let name_parser = FakeFileAnalyzer::new(
            info("name", &[TEMPO], Cost::Cheap),
            Ok(vec![
                FacetValue::Tempo(Tempo {
                    bpm: 120.0,
                    basis: Basis::Name,
                    map: None,
                })
                .into(),
            ]),
        );
        let registry = Registry::builder()
            .file_analyzer(Arc::new(name_parser.clone()))
            .providers(TEMPO, ["name"])
            .build()
            .unwrap();
        let (sink, queue, _wake) = event_channel();
        let engine = Engine::with_tempo_store(
            sink,
            registry,
            Arc::new(FirstListed),
            root,
            Arc::new(store.clone()),
        );
        engine.request(path, &[TEMPO], Priority::Interactive);
        assert_eq!(
            queue.recv_timeout(WAIT).map(seen),
            Some(ready(path, TEMPO, "name"))
        );
        name_parser.calls().len()
    };

    assert_eq!(analyse(&original, &original_file), 1, "cold store");
    let relocated = file.dir.join("relocated");
    fs::rename(&original, &relocated).unwrap();
    assert_eq!(
        analyse(&relocated, &relocated.join("beat.wav")),
        0,
        "the same root-relative path and stamp hit after relocation"
    );
}

#[test]
fn a_file_changed_during_analysis_restarts_without_emitting_or_caching_stale_results() {
    struct ChangeOnce {
        calls: AtomicUsize,
        changed: AtomicBool,
    }

    impl FileAnalyzer for ChangeOnce {
        fn info(&self) -> ProviderInfo {
            info("change", &[TEMPO], Cost::Cheap)
        }

        fn analyze(&self, path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let first = !self.changed.swap(true, Ordering::SeqCst);
            if first {
                fs::write(path, b"changed").unwrap();
            }
            Ok(vec![
                FacetValue::Tempo(Tempo {
                    bpm: if first { 110.0 } else { 120.0 },
                    basis: Basis::Signal,
                    map: None,
                })
                .into(),
            ])
        }
    }

    let file = TempFile::new("changed-during-analysis");
    let old_stamp = FacetFile::read(&file.path, Some(&file.dir)).unwrap();
    let analyzer = Arc::new(ChangeOnce {
        calls: AtomicUsize::new(0),
        changed: AtomicBool::new(false),
    });
    let registry = Registry::builder()
        .file_analyzer(analyzer.clone())
        .providers(TEMPO, ["change"])
        .build()
        .unwrap();
    let store = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let (sink, queue, _wake) = event_channel();
    let engine = Engine::with_tempo_store(
        sink,
        registry,
        Arc::new(FirstListed),
        &file.dir,
        Arc::new(store.clone()),
    );
    let key = FacetKey::new(&analyzer.info(), TEMPO);

    engine.request(&file.path, &[TEMPO], Priority::Interactive);
    match queue.recv_timeout(WAIT) {
        Some(AdapterEvent::FacetReady {
            value: FacetValue::Tempo(tempo),
            provenance,
            ..
        }) => {
            assert_eq!(tempo.bpm, 120.0, "the stale 110 BPM result was emitted");
            assert_eq!(provenance.provider, "change");
        }
        other => panic!("expected the restarted result, got {other:?}"),
    }
    let new_stamp = FacetFile::read(&file.path, Some(&file.dir)).unwrap();
    assert_ne!(old_stamp, new_stamp);
    assert!(store.get(&old_stamp, &key).unwrap().is_none());
    eventually("the restarted facet to reach the store", || {
        store.get(&new_stamp, &key).unwrap().is_some()
    });
    assert_eq!(analyzer.calls.load(Ordering::SeqCst), 2);

    engine.request(&file.path, &[TEMPO], Priority::Interactive);
    assert_eq!(
        queue.recv_timeout(WAIT).map(seen),
        Some(ready(&file.path, TEMPO, "change"))
    );
    assert_eq!(
        analyzer.calls.load(Ordering::SeqCst),
        2,
        "the successful retry is cached"
    );
}

#[test]
fn a_continuously_changing_file_exhausts_restarts_and_releases_the_worker() {
    struct ChangeAlways {
        changing: PathBuf,
        calls: AtomicUsize,
    }

    impl FileAnalyzer for ChangeAlways {
        fn info(&self) -> ProviderInfo {
            info("change", &[TEMPO], Cost::Cheap)
        }

        fn analyze(&self, path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if path == self.changing {
                fs::write(path, vec![b'x'; call + 4]).unwrap();
            }
            Ok(vec![bpm(120.0, Basis::Signal, None)])
        }
    }

    let file = TempFile::new("always-changing");
    let stable = file.dir.join("stable.wav");
    fs::write(&stable, b"stable").unwrap();
    let analyzer = Arc::new(ChangeAlways {
        changing: file.path.clone(),
        calls: AtomicUsize::new(0),
    });
    let registry = Registry::builder()
        .file_analyzer(analyzer.clone())
        .providers(TEMPO, ["change"])
        .build()
        .unwrap();
    let store = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let (sink, queue, _wake) = event_channel();
    let engine = Engine::with_tempo_store(
        sink,
        registry,
        Arc::new(FirstListed),
        &file.dir,
        Arc::new(store),
    );

    engine.request(&file.path, &[TEMPO], Priority::Interactive);
    match queue.recv_timeout(WAIT) {
        Some(AdapterEvent::FacetFailed {
            path,
            kind: TEMPO,
            message,
        }) => {
            assert_eq!(path, file.path);
            assert!(message.contains("file keeps changing"), "{message}");
        }
        other => panic!("expected the restart-budget failure, got {other:?}"),
    }
    assert_eq!(
        analyzer.calls.load(Ordering::SeqCst),
        4,
        "the initial attempt plus three restarts"
    );

    engine.request(&stable, &[TEMPO], Priority::Background);
    assert_eq!(
        queue.recv_timeout(WAIT).map(seen),
        Some(ready(&stable, TEMPO, "change")),
        "the single worker accepts later background work"
    );
    assert_eq!(analyzer.calls.load(Ordering::SeqCst), 5);
    assert!(queue.recv_timeout(QUIET).is_none());
}

#[test]
fn restart_exhaustion_does_not_fail_a_kind_already_reported() {
    struct ChangeOnTempoGet {
        inner: SharedStore,
        path: PathBuf,
        writes: AtomicUsize,
    }

    impl FacetStore for ChangeOnTempoGet {
        fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
            if key.kind == TEMPO {
                let write = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
                fs::write(&self.path, vec![b'x'; write + 4]).unwrap();
            }
            self.inner.get(file, key)
        }

        fn put(
            &self,
            file: &FacetFile,
            key: FacetKey,
            facet: Facet,
        ) -> Result<(), IndexStoreError> {
            self.inner.put(file, key, facet)
        }

        fn clear(&self) -> Result<(), IndexStoreError> {
            self.inner.clear()
        }

        fn retain(
            &self,
            present: &std::collections::HashSet<PathBuf>,
        ) -> Result<(), IndexStoreError> {
            self.inner.retain(present)
        }
    }

    let file = TempFile::new("reported-before-restart-cap");
    let inner = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let props_info = info("props", &[PROPS], Cost::Cheap);
    inner
        .put(
            &FacetFile::read(&file.path, None).unwrap(),
            FacetKey::new(&props_info, PROPS),
            properties(),
        )
        .unwrap();
    let store = Arc::new(ChangeOnTempoGet {
        inner,
        path: file.path.clone(),
        writes: AtomicUsize::new(0),
    });
    let props = FakeFileAnalyzer::new(props_info, Err("no properties".into()));
    let tempo = FakeFileAnalyzer::new(
        info("tempo", &[TEMPO], Cost::Cheap),
        Ok(vec![bpm(120.0, Basis::Signal, None)]),
    );
    let registry = Registry::builder()
        .file_analyzer(Arc::new(props.clone()))
        .file_analyzer(Arc::new(tempo.clone()))
        .providers(PROPS, ["props"])
        .providers(TEMPO, ["tempo"])
        .build()
        .unwrap();
    let (sink, queue, _wake) = event_channel();
    let engine = Engine::with_store(sink, registry, Arc::new(FirstListed), store.clone());

    engine.request(&file.path, &[PROPS, TEMPO], Priority::Interactive);
    assert_eq!(
        queue.recv_timeout(WAIT).map(seen),
        Some(ready(&file.path, PROPS, "props")),
        "the initial stamp serves Properties from the cache"
    );
    match queue.recv_timeout(WAIT) {
        Some(AdapterEvent::FacetFailed {
            path,
            kind: TEMPO,
            message,
        }) => {
            assert_eq!(path, file.path);
            assert!(message.contains("file keeps changing"), "{message}");
        }
        other => panic!("expected only the unresolved Tempo failure, got {other:?}"),
    }
    assert!(
        queue.recv_timeout(QUIET).is_none(),
        "Properties was already reported and must not also fail terminally"
    );
    assert_eq!(store.writes.load(Ordering::SeqCst), 4);
    assert_eq!(props.calls().len(), 3, "three restarted provider attempts");
    assert_eq!(tempo.calls().len(), 3);
}

#[test]
fn a_clean_failure_after_restart_does_not_contradict_an_earlier_ready() {
    struct FailAfterRestart {
        calls: AtomicUsize,
    }

    impl FileAnalyzer for FailAfterRestart {
        fn info(&self) -> ProviderInfo {
            info("props", &[PROPS], Cost::Cheap)
        }

        fn analyze(&self, _path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(vec![properties()])
            } else {
                Err("the replacement file is corrupt".into())
            }
        }
    }

    struct ChangeOncePeaks {
        calls: AtomicUsize,
    }

    impl FileAnalyzer for ChangeOncePeaks {
        fn info(&self) -> ProviderInfo {
            info("peaks", &[PEAKS], Cost::Expensive)
        }

        fn analyze(&self, path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::write(path, b"changed").unwrap();
            }
            Ok(vec![peaks()])
        }
    }

    let file = TempFile::new("clean-failure-after-restart");
    let props = Arc::new(FailAfterRestart {
        calls: AtomicUsize::new(0),
    });
    let peaks = Arc::new(ChangeOncePeaks {
        calls: AtomicUsize::new(0),
    });
    let registry = Registry::builder()
        .file_analyzer(props.clone())
        .file_analyzer(peaks.clone())
        .providers(PROPS, ["props"])
        .providers(PEAKS, ["peaks"])
        .build()
        .unwrap();
    let rig = rig(registry, Arc::new(FirstListed));

    rig.request(&file.path, &[PROPS, PEAKS]);

    assert_eq!(
        rig.take(2),
        [
            ready(&file.path, PROPS, "props"),
            ready(&file.path, PEAKS, "peaks")
        ],
        "the clean post-restart Properties failure is not emitted"
    );
    assert_eq!(rig.rest(), []);
    assert_eq!(props.calls.load(Ordering::SeqCst), 2);
    assert_eq!(peaks.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_file_changed_during_a_cache_get_is_not_emitted() {
    struct ChangeOnGet {
        inner: SharedStore,
        path: PathBuf,
        changed: AtomicBool,
    }

    impl FacetStore for ChangeOnGet {
        fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
            if !self.changed.swap(true, Ordering::SeqCst) {
                fs::write(&self.path, b"changed").unwrap();
            }
            self.inner.get(file, key)
        }

        fn put(
            &self,
            file: &FacetFile,
            key: FacetKey,
            facet: Facet,
        ) -> Result<(), IndexStoreError> {
            self.inner.put(file, key, facet)
        }

        fn clear(&self) -> Result<(), IndexStoreError> {
            self.inner.clear()
        }

        fn retain(
            &self,
            present: &std::collections::HashSet<PathBuf>,
        ) -> Result<(), IndexStoreError> {
            self.inner.retain(present)
        }
    }

    let file = TempFile::new("changed-during-cache-get");
    let old_stamp = FacetFile::read(&file.path, Some(&file.dir)).unwrap();
    let analyzer = FakeFileAnalyzer::new(
        info("change", &[TEMPO], Cost::Cheap),
        Ok(vec![
            FacetValue::Tempo(Tempo {
                bpm: 120.0,
                basis: Basis::Signal,
                map: None,
            })
            .into(),
        ]),
    );
    let key = FacetKey::new(&analyzer.info(), TEMPO);
    let inner = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    inner
        .put(
            &old_stamp,
            key.clone(),
            FacetValue::Tempo(Tempo {
                bpm: 110.0,
                basis: Basis::Signal,
                map: None,
            })
            .into(),
        )
        .unwrap();
    let store = Arc::new(ChangeOnGet {
        inner: inner.clone(),
        path: file.path.clone(),
        changed: AtomicBool::new(false),
    });
    let registry = Registry::builder()
        .file_analyzer(Arc::new(analyzer.clone()))
        .providers(TEMPO, ["change"])
        .build()
        .unwrap();
    let (sink, queue, _wake) = event_channel();
    let engine = Engine::with_tempo_store(sink, registry, Arc::new(FirstListed), &file.dir, store);

    engine.request(&file.path, &[TEMPO], Priority::Interactive);
    match queue.recv_timeout(WAIT) {
        Some(AdapterEvent::FacetReady {
            value: FacetValue::Tempo(tempo),
            ..
        }) => assert_eq!(tempo.bpm, 120.0, "the stale cached 110 BPM was emitted"),
        other => panic!("expected the fresh provider result, got {other:?}"),
    }
    assert_eq!(analyzer.calls().len(), 1);
    let new_stamp = FacetFile::read(&file.path, Some(&file.dir)).unwrap();
    assert!(inner.get(&old_stamp, &key).unwrap().is_some());
    eventually("the fresh facet to reach the store", || {
        inner.get(&new_stamp, &key).unwrap().is_some()
    });
}

#[test]
fn a_misconfigured_registry_is_rejected() {
    let build = |lists: &[(FacetKind, &str)]| {
        lists
            .iter()
            .fold(
                Registry::builder()
                    .decoder(Arc::new(FakeDecoder::new("dec")))
                    .file_analyzer(Arc::new(probe("probe", Ok(vec![])))),
                |builder, &(kind, id)| builder.providers(kind, [id]),
            )
            .build()
            .err()
    };

    assert_eq!(build(&[(PROPS, "probe")]), None, "valid");
    assert_eq!(
        build(&[(PROPS, "missing")]),
        Some(RegistryError::UnknownProvider {
            kind: PROPS,
            id: "missing".into()
        })
    );
    assert_eq!(
        build(&[(PEAKS, "probe")]),
        Some(RegistryError::DoesNotProduce {
            kind: PEAKS,
            id: "probe".into()
        })
    );
    assert_eq!(
        build(&[(PEAKS, "dec")]),
        Some(RegistryError::DoesNotProduce {
            kind: PEAKS,
            id: "dec".into()
        })
    );
    assert_eq!(
        build(&[(PROPS, "probe"), (PROPS, "probe")]),
        Some(RegistryError::DuplicateList(PROPS))
    );
    let duplicate = Registry::builder()
        .file_analyzer(Arc::new(probe("probe", Ok(vec![]))))
        .analyzer(Arc::new(FakeAnalyzerFactory::new(
            "probe",
            PEAKS,
            AudioSpec::MONO,
            Ok(peaks()),
        )))
        .build()
        .err();
    assert_eq!(duplicate, Some(RegistryError::DuplicateId("probe".into())));
}

#[test]
fn first_listed_picks_the_first_candidate_not_failed() {
    let a = info("a", &[PEAKS], Cost::Cheap);
    let b = info("b", &[PEAKS], Cost::Cheap);
    let candidates = |a_failed, b_failed| {
        [
            Candidate {
                info: &a,
                failed: a_failed,
            },
            Candidate {
                info: &b,
                failed: b_failed,
            },
        ]
    };

    assert_eq!(
        FirstListed.select(PEAKS, &candidates(false, false), &[]),
        ["a"]
    );
    assert_eq!(
        FirstListed.select(PEAKS, &candidates(true, false), &[]),
        ["b"]
    );
    assert!(
        FirstListed
            .select(PEAKS, &candidates(true, true), &[])
            .is_empty()
    );
    assert!(!FirstListed.uses_known());
}

#[test]
fn a_request_identical_to_a_finished_one_runs_again() {
    let a = Path::new("/a.wav");
    let (rig, decoder) = gated_rig(&[a]);
    decoder.open();

    rig.request(a, &[PEAKS]);
    assert_eq!(rig.take(1), [ready(a, PEAKS, "peaks")]);
    rig.request(a, &[PEAKS]);

    assert_eq!(
        rig.take(1),
        [ready(a, PEAKS, "peaks")],
        "reported again, even if the first job had not ended yet"
    );
    assert_eq!(rig.rest(), []);
}

fn bpm(bpm: f32, basis: Basis, confidence: Option<f32>) -> Facet {
    Facet {
        value: FacetValue::Tempo(Tempo {
            bpm,
            basis,
            map: None,
        }),
        confidence,
    }
}

fn name_parser(result: Result<Vec<Facet>, String>) -> FakeFileAnalyzer {
    FakeFileAnalyzer::new(info("name", &[TEMPO], Cost::Cheap), result)
}

fn detector(result: Result<Facet, String>) -> FakeAnalyzerFactory {
    FakeAnalyzerFactory::new("detector", TEMPO, AudioSpec::MONO, result)
}

fn named() -> Result<Vec<Facet>, String> {
    Ok(vec![bpm(128.0, Basis::Name, None)])
}

fn detected() -> Result<Facet, String> {
    Ok(bpm(127.9, Basis::Signal, Some(0.8)))
}

/// A tempo request against the name parser and the detector, both listed for Tempo.
struct TempoRig {
    rig: Rig,
    name: FakeFileAnalyzer,
    detector: FakeAnalyzerFactory,
}

fn tempo_rig(
    path: &Path,
    name: Result<Vec<Facet>, String>,
    detects: Result<Facet, String>,
    policy: Arc<dyn SelectionPolicy>,
) -> TempoRig {
    let name = name_parser(name);
    let detector = detector(detects);
    let registry = Registry::builder()
        .decoder(Arc::new(decoder_for(&[path])))
        .file_analyzer(Arc::new(name.clone()))
        .analyzer(Arc::new(detector.clone()))
        .providers(TEMPO, ["name", "detector"])
        .build()
        .unwrap();
    TempoRig {
        rig: rig(registry, policy),
        name,
        detector,
    }
}

/// A `FacetReady` reduced to its kind, provider and confidence.
fn reading(event: AdapterEvent) -> (FacetKind, String, Option<f32>) {
    match event {
        AdapterEvent::FacetReady {
            value, provenance, ..
        } => (value.kind(), provenance.provider, provenance.confidence),
        other => panic!("expected FacetReady, got {other:?}"),
    }
}

impl Rig {
    /// The next `n` events as readings, sorted by provider.
    fn readings(&self, n: usize) -> Vec<(FacetKind, String, Option<f32>)> {
        let mut got: Vec<_> = (0..n)
            .map(|i| match self.queue.recv_timeout(WAIT) {
                Some(event) => reading(event),
                None => panic!("only {i} of {n} events arrived"),
            })
            .collect();
        got.sort_by(|a, b| a.1.cmp(&b.1));
        got
    }
}

fn both_readings() -> Vec<(FacetKind, String, Option<f32>)> {
    vec![
        (TEMPO, "detector".into(), Some(0.8)),
        (TEMPO, "name".into(), None),
    ]
}

#[test]
fn facet_ready_carries_the_request_priority() {
    for priority in [Priority::Interactive, Priority::Background] {
        let path = Path::new("/a.wav");
        let rig = tempo_rig(path, named(), detected(), Arc::new(AllListed));
        rig.rig.engine.request(path, &[TEMPO], priority);
        for _ in 0..2 {
            match rig.rig.queue.recv_timeout(WAIT) {
                Some(AdapterEvent::FacetReady {
                    priority: actual, ..
                }) => assert_eq!(actual, priority),
                other => panic!("expected FacetReady, got {other:?}"),
            }
        }
    }
}

#[test]
fn all_listed_reports_every_provider_with_its_confidence() {
    let a = Path::new("/a.wav");
    let tempo = tempo_rig(a, named(), detected(), Arc::new(AllListed));

    tempo.rig.request(a, &[TEMPO]);

    assert_eq!(tempo.rig.readings(2), both_readings());
    assert_eq!(
        tempo.rig.rest(),
        [],
        "no FacetFailed once a provider succeeded"
    );
}

#[test]
fn all_listed_reports_the_provider_that_succeeded_when_the_other_fails() {
    let a = Path::new("/a.wav");
    let cases = [
        (Err("unreadable name".to_string()), detected(), "detector"),
        (named(), Err("too short".to_string()), "name"),
    ];
    for (name, detects, survivor) in cases {
        let tempo = tempo_rig(a, name, detects, Arc::new(AllListed));

        tempo.rig.request(a, &[TEMPO]);

        assert_eq!(tempo.rig.take(1), [ready(a, TEMPO, survivor)]);
        assert_eq!(tempo.rig.rest(), [], "no FacetFailed for {survivor}");
    }
}

#[test]
fn all_listed_fails_the_facet_once_when_every_provider_fails() {
    let a = Path::new("/a.wav");
    let tempo = tempo_rig(
        a,
        Err("unreadable name".into()),
        Err("too short".into()),
        Arc::new(AllListed),
    );

    tempo.rig.request(a, &[TEMPO]);

    let events = tempo.rig.take(1);
    let [Seen::Failed(_, TEMPO, message)] = events.as_slice() else {
        panic!("expected one FacetFailed, got {events:?}");
    };
    assert!(
        message.contains("too short"),
        "the decode stage ran last: {message}"
    );
    assert_eq!(tempo.rig.rest(), [], "exactly one FacetFailed");
}

#[test]
fn a_provider_finding_nothing_does_not_fail_the_facet_another_produced() {
    let a = Path::new("/a.wav");
    let tempo = tempo_rig(a, Ok(vec![]), detected(), Arc::new(AllListed));

    tempo.rig.request(a, &[TEMPO]);

    assert_eq!(tempo.rig.take(1), [ready(a, TEMPO, "detector")]);
    assert_eq!(tempo.rig.rest(), []);
}

#[test]
fn all_listed_answers_every_provider_from_the_cache() {
    let file = TempFile::new("all-listed");
    let tempo = tempo_rig(&file.path, named(), detected(), Arc::new(AllListed));

    tempo.rig.request(&file.path, &[TEMPO]);
    assert_eq!(tempo.rig.readings(2), both_readings(), "fresh");
    tempo.rig.request(&file.path, &[TEMPO]);
    assert_eq!(tempo.rig.readings(2), both_readings(), "from the cache");

    assert_eq!(tempo.rig.rest(), []);
    assert_eq!(
        (tempo.name.calls().len(), tempo.detector.frames_seen().len()),
        (1, 1),
        "neither provider ran for the second request"
    );
}

#[test]
fn all_listed_runs_only_the_provider_missing_from_the_cache() {
    let file = TempFile::new("half-cached");
    let store = SharedStore(Arc::new(Mutex::new(LruFacetStore::new(
        NonZeroUsize::new(4).unwrap(),
    ))));
    let engine_with = |providers: &[&str], name: &FakeFileAnalyzer, det: &FakeAnalyzerFactory| {
        let registry = Registry::builder()
            .decoder(Arc::new(decoder_for(&[&file.path])))
            .file_analyzer(Arc::new(name.clone()))
            .analyzer(Arc::new(det.clone()))
            .providers(TEMPO, providers.iter().copied())
            .build()
            .unwrap();
        let (sink, queue, _wake) = event_channel();
        let engine =
            Engine::with_store(sink, registry, Arc::new(AllListed), Arc::new(store.clone()));
        Rig { engine, queue }
    };
    let name = name_parser(named());
    let det = detector(detected());

    let first = engine_with(&["name"], &name, &det);
    first.request(&file.path, &[TEMPO]);
    assert_eq!(first.take(1), [ready(&file.path, TEMPO, "name")]);
    let second = engine_with(&["name", "detector"], &name, &det);
    second.request(&file.path, &[TEMPO]);

    assert_eq!(second.readings(2), both_readings());
    assert_eq!(
        (name.calls().len(), det.frames_seen().len()),
        (1, 1),
        "the name came from the cache, the detector ran"
    );
}

/// Two Peaks providers that both succeed, and the two tempo providers.
fn mixed_rig(
    a: &Path,
    policy: Arc<dyn SelectionPolicy>,
) -> (Rig, FakeAnalyzerFactory, FakeAnalyzerFactory) {
    let second_peaks = peaks_analyzer("peaks-b", Ok(peaks()));
    let det = detector(detected());
    let registry = Registry::builder()
        .decoder(Arc::new(decoder_for(&[a])))
        .file_analyzer(Arc::new(name_parser(named())))
        .analyzer(Arc::new(peaks_analyzer("peaks-a", Ok(peaks()))))
        .analyzer(Arc::new(second_peaks.clone()))
        .analyzer(Arc::new(det.clone()))
        .providers(PEAKS, ["peaks-a", "peaks-b"])
        .providers(TEMPO, ["name", "detector"])
        .build()
        .unwrap();
    (rig(registry, policy), second_peaks, det)
}

#[test]
fn by_kind_applies_each_kind_its_own_policy_in_one_request() {
    let a = Path::new("/a.wav");
    let policy = ByKind::new(FirstListed).with(TEMPO, AllListed);
    let (rig, second_peaks, _) = mixed_rig(a, Arc::new(policy));

    rig.request(a, &[PEAKS, TEMPO]);

    assert_eq!(
        sorted(rig.take(3)),
        sorted(vec![
            ready(a, PEAKS, "peaks-a"),
            ready(a, TEMPO, "name"),
            ready(a, TEMPO, "detector"),
        ])
    );
    assert_eq!(rig.rest(), []);
    assert!(
        second_peaks.frames_seen().is_empty(),
        "first listed Peaks only"
    );
}

#[test]
fn first_listed_stops_at_the_first_provider_that_succeeds() {
    let a = Path::new("/a.wav");
    let (rig, second_peaks, det) = mixed_rig(a, Arc::new(FirstListed));

    rig.request(a, &[PEAKS, TEMPO]);

    assert_eq!(
        sorted(rig.take(2)),
        sorted(vec![ready(a, PEAKS, "peaks-a"), ready(a, TEMPO, "name")])
    );
    assert_eq!(rig.rest(), []);
    assert!(second_peaks.frames_seen().is_empty());
    assert!(det.frames_seen().is_empty(), "the name answered Tempo");
}

#[test]
fn all_listed_picks_every_candidate_not_failed_in_list_order() {
    let a = info("a", &[TEMPO], Cost::Cheap);
    let b = info("b", &[TEMPO], Cost::Cheap);
    let c = info("c", &[TEMPO], Cost::Cheap);
    let candidates = [
        Candidate {
            info: &a,
            failed: false,
        },
        Candidate {
            info: &b,
            failed: true,
        },
        Candidate {
            info: &c,
            failed: false,
        },
    ];

    assert_eq!(AllListed.select(TEMPO, &candidates, &[]), ["a", "c"]);
    assert!(!AllListed.uses_known());
}

#[test]
fn by_kind_uses_known_when_any_member_does() {
    assert!(!ByKind::new(FirstListed).with(TEMPO, AllListed).uses_known());
    assert!(
        ByKind::new(FirstListed)
            .with(TEMPO, KnownRecorder::default())
            .uses_known()
    );
    assert!(
        ByKind::new(KnownRecorder::default())
            .with(TEMPO, AllListed)
            .uses_known()
    );
}

#[test]
fn all_listed_runs_the_decode_stage_after_an_earlier_stage_produced_the_facet() {
    let a = Path::new("/a.wav");
    let policy = ByKind::new(KnownRecorder::default()).with(TEMPO, AllListed);
    let tempo = tempo_rig(a, named(), detected(), Arc::new(policy));

    tempo.rig.request(a, &[TEMPO]);

    assert_eq!(
        tempo.rig.take(2),
        [ready(a, TEMPO, "name"), ready(a, TEMPO, "detector")],
        "a policy using known runs the stages in order"
    );
    assert_eq!(tempo.rig.rest(), []);
}

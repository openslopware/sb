# ADR-0006: Generic analysis engine with pluggable analyzers instead of sb-waveform

- Status: accepted; amended by ADR-0007 (decoding and property extraction moved behind
  `Decoder`/`FileAnalyzer` traits; GStreamer lives in `sb-decode-gst`; `source` replaced by
  `Provenance`)
- Superseded by: ADR-0028 (index location and keying only; XDG is retained as the fallback)
- Date: 2026-12-20
- View: adr_0006 (`architecture/images/adr/adr_0006.png`)
- Narrows: ADR-0003 (playback and analysis stay separate pipelines; the analysis side is
  defined here)

## Context

The MVP needs only waveform peaks. Already planned beyond it: BPM detection, musical key
detection, probably classification (one-shot vs loop, instrument), and filtering or sorting the
library by those values. These differ from peaks in three ways:

1. **Several results per file**, all derived from the same decoded audio.
2. **Two usage modes**: *interactive* (the file under the cursor, latency matters,
   latest request wins) and *batch* (index a whole library at idle priority so that BPM and key
   are available for filtering before a file was ever selected).
3. **Results must persist**: re-analysing 50k samples on every start is not acceptable,
   so results need a store keyed by file identity and analyzer version.

## Options considered

### A: one adapter and port per analysis

Keep `sb-waveform`; add `sb-bpm`, `sb-key`, … each with its own port, event and GStreamer
pipeline.

- Simple, and each crate is independent.
- Every file is decoded once per analysis. Scheduling, cancellation, caching and persistence are
  reimplemented in every crate. A batch indexer would have to orchestrate N ports. Each new
  analysis changes the core port set and the app.

### B: generic analysis engine with an analyzer SPI (chosen)

`sb-analysis` replaces `sb-waveform`. It exposes one `Analysis` port that delivers typed
**facets**. Analyzers are plugins over decoded sample blocks.

```rust
// sb-core: port + facet model
pub enum FacetKind { Peaks, Properties, Tempo, Key, Class }        // grows with analyzers
pub enum FacetValue {
    Peaks(Arc<Peaks>),
    Properties(AudioProps),                       // rate, channels, bit depth, duration, codec
    Tempo { bpm: f32, confidence: f32, source: Source },     // Source: Analyzed | FileName | Tag
    Key   { tonic: PitchClass, mode: Mode, confidence: f32, source: Source },
    Class(ClassLabel),
}
pub enum Priority { Interactive, Background }
pub trait Analysis {
    fn request(&self, path: &Path, kinds: &[FacetKind], priority: Priority);
    fn cancel_background(&self);
}
// AdapterEvent::FacetReady { path, value } / FacetFailed { path, kind, message }

// sb-core: analyzer SPI (no GStreamer, pure DSP)
pub struct AudioSpec { pub rate: Option<u32>, pub channels: Channels }  // None = native rate
pub trait Analyzer: Send {
    fn kind(&self) -> FacetKind;
    fn version(&self) -> u32;                     // bumps invalidate cached facets
    fn input(&self) -> AudioSpec;
    fn begin(&mut self, props: &AudioProps);
    fn process(&mut self, block: &[f32]);         // interleaved per AudioSpec
    fn finish(&mut self) -> Result<FacetValue, String>;
}
pub trait AnalyzerFactory: Send + Sync { fn create(&self) -> Box<dyn Analyzer>; }
```

- **Engine** (in `sb-analysis`, GStreamer): for one file and a set of requested kinds, it checks
  the cache, then builds a single `uridecodebin ! tee` with one
  `audioconvert ! audioresample ! capsfilter ! appsink` branch per distinct `AudioSpec`, and
  feeds each analyzer the blocks from its branch. One decode serves every analyzer. GStreamer
  does all format conversion, so analyzers get exactly the format they asked for.
- **Lanes**: Interactive (current selection; latest wins; preempts background work) and
  Background (library indexing at idle priority, post-MVP).
- **Extractors** (inside `sb-analysis`): cheap non-DSP facets from GStreamer Discoverer
  (properties, embedded tags) and file-name parsing (`128bpm`, `Amin`, `F#m`), returned with
  `source` set so the UI can tell detected values from claimed ones.
- **Facet cache** behind an internal trait: an in-memory LRU in the MVP; post-MVP a SQLite metadata
  index (`$XDG_CACHE_HOME/samplebrowser/index.sqlite`) keyed by
  `(path, size, mtime, analyzer kind, version)`. That index is what later enables filtering and
  sorting by BPM or key.
- **Analyzers live in their own crates** (`sb-analyzer-peaks`, later `-tempo`, `-key`, `-class`),
  depending only on `sb-core`. They are pure functions of sample blocks, testable on synthetic
  signals without GStreamer, and each is a self-contained task for a parallel agent. The
  composition root registers the factories with the engine.

## Decision

**B.** `sb-analysis` replaces `sb-waveform`. MVP slice: the engine with the Interactive lane, the
`Properties` facet from the Discoverer extractor, the `Peaks` facet from
`sb-analyzer-peaks`, and an in-memory facet cache. The Background lane, the SQLite index,
tag and file-name extractors, and the tempo, key and class analyzers are post-MVP (`#planned` in
the model) and need no contract changes beyond new `FacetKind`/`FacetValue` variants.

## Consequences

- Adding an analysis = one analyzer crate, one enum variant in `sb-core`, and a UI rendering of
  that facet. No new ports, events or scheduling code.
- MVP cost over `sb-waveform`: the tee/branch-per-spec pipeline and the `Analyzer` SPI, roughly
  a day. The work splits into an engine part (GStreamer) and a peaks-analyzer part (pure Rust),
  which also run in parallel.
- `FacetKind`/`FacetValue` as closed enums mean a new facet touches `sb-core`. This is
  deliberate: frontends must know how to render each facet anyway, and closed enums keep
  the core exhaustive-matched. A dynamic `HashMap<String, Value>` was rejected for losing that.
- Analyzers that need the whole signal (key detection over full chroma) still stream: they
  accumulate internally, and `finish` does the heavy part.
- Third-party DSP libraries (aubio, libkeyfinder, ML runtimes) are confined to their analyzer
  crate.
- `ViewModel.now_playing` carries one typed optional field per facet (`properties`, `peaks`;
  later `tempo`, `key`, `class`), so frontends render exactly what they know about.

## Alternatives considered

- **A: one adapter per analysis** (`sb-waveform`, `sb-bpm`, `sb-key`, …) — repeated decode, scheduling and caching per crate; no single
  place for batch indexing or persistence.
- **Analysis inside the playback pipeline (tee off playbin)** — already rejected in ADR-0003:
  it only analyses at playback speed and breaks on seek or skip.

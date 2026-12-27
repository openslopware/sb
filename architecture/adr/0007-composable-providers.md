> **SUPERSEDED by ADR-0045** (partial): the GStreamer provider roles (`sb-decode-gst`,
> `GstProbe`), the crate table rows for `sb-decode-gst` and `sb-decode-symphonia`, and the
> rejected "Drop GStreamer entirely" alternative — now taken — are retracted. The provider
> roles, engine design, selection policy and dependency rule stand.

# ADR-0007: Composable decoders and analyzers; GStreamer as one provider among others

- Status: accepted; "Playback is out of scope" amended by ADR-0009 (`sb-audio` no longer uses
  `playbin3`; playback still stays outside the provider roles); crate table and dependency rule
  amended by ADR-0038 (shared `sb-decode` support crate; `sb-decode-symphonia` folds in as a
  backend); GStreamer provider roles and crate rows superseded by ADR-0045
- Date: 2026-12-20
- View: adr_0007 (`architecture/images/adr/adr_0007.png`)
- Amends: ADR-0006 (engine internals: decoding and property extraction move behind traits)

## Context

BPM and key detection libraries exist, but not as GStreamer plugins. Several useful tools exist
only as command-line programs (keyfinder-cli, aubio, sox, ffmpeg, essentia extractors). Some
are GPL/AGPL-licensed, so linking them in would change the licence of the whole binary.
GStreamer stays valuable (format coverage, conversion, Discoverer, playback), but it should
be one implementation, not the frame everything has to fit into.

The guiding idea is the Unix one: small single-purpose parts with one interchange format, combined
by composition rather than built into a framework.

## Decision

**Three provider roles** in `sb-core`, all GStreamer-free:

```rust
pub struct ProviderInfo { pub id: String, pub version: String,       // version goes into cache keys
                          pub produces: Vec<FacetKind>, pub cost: Cost } // Cost: Cheap | Moderate | Expensive
pub struct CancelToken(Arc<AtomicBool>);

// Source: file → raw PCM. The interchange format is interleaved f32 per AudioSpec.
pub trait BlockSink {
    fn begin(&mut self, props: &AudioProps);
    fn block(&mut self, spec: usize, data: &[f32]);   // spec = index into the requested specs
}
pub trait Decoder: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn can_decode(&self, path: &Path) -> bool;        // extension / magic sniff, cheap
    fn decode(&self, path: &Path, specs: &[AudioSpec], sink: &mut dyn BlockSink,
              cancel: &CancelToken) -> Result<AudioProps, DecodeError>;
}

// Filter: PCM → facet (unchanged from ADR-0006; in-process DSP).
pub trait Analyzer: Send { /* kind, version, input, begin, process, finish */ }
pub trait AnalyzerFactory: Send + Sync { fn info(&self) -> ProviderInfo; fn create(&self) -> Box<dyn Analyzer>; }

// Whole-file tool: path → facets. Probes, name parsers, CLI tools that take a path.
pub trait FileAnalyzer: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn analyze(&self, path: &Path, cancel: &CancelToken) -> Result<Vec<FacetValue>, String>;
}
```

Facets carry provenance instead of the ADR-0006 `source` enum:
`Provenance { provider: String, version: String, confidence: Option<f32> }`.

**The engine (`sb-analysis`) becomes pure Rust.** It holds a `Registry` of decoders, analyzer
factories and file analyzers, plus a per-`FacetKind` **ordered provider list**. Which providers
actually run is decided by a pluggable **selection policy**, consulted between stages:

```rust
pub struct Candidate<'a> { pub info: &'a ProviderInfo, pub failed: bool }
pub trait SelectionPolicy: Send + Sync {
    /// Called before each stage with everything known about the file so far.
    /// Returns the providers to run next for `kind`; empty = skip the facet.
    fn select(&self, kind: FacetKind, candidates: &[Candidate], known: &[FacetValue]) -> Vec<String>;
}
```

For each request the engine:
1. answers from the cache (key: path + size + mtime + provider id + provider version);
2. **stage 1:** runs the selected file analyzers (cheap: probe, name parser);
3. **stage 2:** asks the policy again, now with the stage-1 facets in `known`, then groups the
   selected stream analyzers into **one** `decode` call with all their `AudioSpec`s, using the
   first decoder whose `can_decode` is true and falling back to the next on failure;
4. **stage 3:** file analyzers marked `Expensive` (CLI tools), selected the same way;
5. if a provider fails, it is marked `failed` and the policy is asked again for that facet.

**MVP policy: `FirstListed`.** It picks the first not-yet-failed provider in the list and ignores
`known`. The resulting behaviour is "first listed wins, the next one only on failure". Later
policies plug in without engine changes and can use what earlier stages yielded. Examples: skip
tempo when `Properties.duration` < 1 s (a one-shot); skip key detection when the name parser
already produced a confident key; prefer the tool that scored best on this library.
The registry is built in code by the composition root in the MVP (no `config.toml` wiring yet). Its shape (ids, chains) is
declarative on purpose, so a later `[analysis]` section in `config.toml` can drive it.

**Crates**

| Crate | Role | MVP |
|---|---|---|
| `sb-analysis` | engine: scheduling, lanes, staged planner, `FirstListed` policy, cache, fan-out; no GStreamer | yes |
| `sb-decode-gst` | `GstDecoder` (uridecodebin, tee + appsink per spec) and `GstProbe: FileAnalyzer` (Discoverer → `Properties`) | yes |
| `sb-analyzer-peaks` | `Analyzer` | yes |
| `sb-proc` | support library: runs a CLI tool as a `FileAnalyzer`, `Analyzer` (PCM on stdin) or `Decoder` (PCM on stdout) | post-MVP |
| `sb-tool-*` | thin per-tool crates: argv template + output parser on top of `sb-proc` (e.g. `sb-tool-keyfinder`) | post-MVP |
| `sb-extract-filename` | `FileAnalyzer`: BPM and key from names | post-MVP |
| `sb-decode-symphonia` | pure-Rust `Decoder`, an optional fallback | no (planned) |

**`sb-proc` protocol mapping** (the bridge to CLI tools):
- argv only, never a shell; the path goes after `--`; `{path}` and `{rate}`/`{channels}` placeholders.
- Input: none (path tool), or raw f32le PCM at a declared `AudioSpec` on stdin, fed from a
  writer thread.
- Output: stdout parsed by a per-tool function (regex, key=value or JSON) into
  `Vec<FacetValue>`; stderr goes to the log.
- Lifecycle: a timeout per call; cancellation kills the process group; a bounded concurrency pool
  (default: cores / 2); tool presence and version are probed once at startup (`--version`).
  A missing tool disables the provider with a warning and the preference chain skips it.

**Dependency rule, amended:** adapter crates depend on `sb-core` and optionally on designated
*support crates* (`sb-proc`), which themselves depend only on `sb-core`. Only the binary depends
on more.

**Playback is out of scope:** `sb-audio` keeps `playbin3` behind the `Player` port. Routing
playback through `Decoder` would trade GStreamer's seeking, latency and output handling for no
present gain.

## Consequences

- BPM and key libraries plug in as Rust `Analyzer`s, or as CLI tools through `sb-proc`.
  GPL/AGPL tools run as separate processes and are never linked, so the licence of the binary is
  unaffected.
- The engine's scheduling, cancellation, caching, fallback chains and fan-out are tested with fake
  decoders and analyzers, without GStreamer. `sb-proc` is tested with tiny shell-script stand-in
  tools.
- GStreamer still does what it is good at: one decode with conversion to several formats, and
  Discoverer. Other decoders have to do their own resampling (e.g. rubato) or decode once per spec.
- Raw f32 PCM plus facets as JSON lines make the sb world pipe-friendly in both directions. A later
  `samplebrowser analyze FILES --facets tempo,key` subcommand that emits JSON lines is
  cheap to add.
- MVP cost compared to ADR-0006 as written: one more crate (`sb-decode-gst` split out of
  `sb-analysis`), the `Decoder`/`FileAnalyzer` traits and the preference chain. Roughly half a
  day. The engine work becomes two parallel tasks.
- The staged loop costs a little latency: properties arrive before the decode starts instead of in
  parallel with it. Discoverer is fast (spec target < 30 ms), and the planner may start stage 2
  without waiting when the policy declares it ignores `known` (as `FirstListed` does).
- More moving parts to wire: the composition root owns the registry, and misconfiguration (a
  chain naming a missing provider) has to fail loudly at startup.

## Alternatives considered

- **Keep GStreamer inside the engine (ADR-0006 as written)** — non-GStreamer decoders impossible,
  and engine logic only testable through GStreamer integration tests.
- **Wrap every external library as a GStreamer element** — writing GStreamer plugins for each
  tool means a lot of boilerplate, and it still doesn't solve the CLI and licence cases.
- **Drop GStreamer entirely** — loses format coverage (no Opus in symphonia), Discoverer, and
  easy time-stretch/pitch for later features; also see ADR-0003.

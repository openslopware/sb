# ADR-0012: Tempo from the signal and from the file name, both kept

- Status: accepted; loop-snap tolerance amended in implementation to a quarter beat instead of
  2 % (a relative tolerance snapped 30 s of 174 BPM clicks to 176; see
  `crates/sb-analyzer-tempo/HANDOFF.md`)
- Date: 2026-12-20
- View: adr_0012 (`architecture/images/adr/adr_0012.png`)
- Extends: ADR-0006, ADR-0007 (first facet with several providers and a confidence)

## Context

BPM is the first post-MVP facet. Sample libraries state tempo two ways: the audio itself, and a
claim in the file or folder name (`Loops 128BPM/`, `bass_124bpm_Am.wav`). Names are often right
but sometimes wrong (resampled or renamed files). The user wants the detected value to be the
primary one and the name's claim kept and shown next to it.

The algorithm should be the one Mixxx uses (Queen Mary: complex spectral difference onsets, then
a comb filterbank and Viterbi decoding of the beat period). Its reference implementation, qm-dsp,
is GPL-2.0-or-later; this workspace is MIT OR Apache-2.0, and ADR-0007 keeps GPL code out of the
binary. The algorithm is published, so it can be implemented from the papers.

Three contract gaps block this today: there is no tempo facet; `Analyzer::finish` and
`FileAnalyzer::analyze` cannot report a confidence (the engine always sends `None`), and the cache
drops provenance; the engine runs only the first provider the policy picks and stops owing a facet
after its first success, so two tempo values for one file cannot both arrive.

Scope: the file under the cursor (Interactive lane). The background indexer, the persistent index
and sort/filter by BPM stay post-MVP.

## Decision

**Contract (`sb-core`)**

```rust
pub enum FacetKind { Peaks, Properties, Tempo }
pub enum FacetValue { Peaks(Arc<Peaks>), Properties(AudioProps), Tempo(Tempo) }

pub struct Tempo { pub bpm: f32, pub basis: Basis }
/// Where a value comes from: measured from the audio, or claimed by metadata. Reused by Key.
pub enum Basis { Signal, Name }

/// What providers return: a value and, for estimates, a confidence in 0.0..=1.0.
pub struct Facet { pub value: FacetValue, pub confidence: Option<f32> }
// Analyzer::finish  -> Result<Facet, String>
// FileAnalyzer::analyze -> Result<Vec<Facet>, String>
```

`Basis` is a fact about the value, not about the provider, so the app and frontends can tell
detected from claimed without knowing provider ids. The engine copies `Facet.confidence` into
`Provenance.confidence`.

**Several providers per facet (`sb-analysis`)**

- The engine runs every provider the policy returns for a facet, each in its own stage, and emits
  one `FacetReady` per success. `FacetFailed` comes only when none of them succeeded. A provider
  that fails is not retried by later picks.
- The `Analysis` port contract changes from "one `FacetReady` per requested kind" to "one
  `FacetReady` per provider that produced the kind".
- `FirstListed` keeps returning one id, so Peaks and Properties behave as before. A new
  `AllListed` policy returns every non-failed provider; the composition root uses it for Tempo
  through a per-kind policy table.
- The cache stores `(value, confidence)` per provider, and a cache hit answers each picked provider
  separately.

**Providers**

- `sb-extract-filename` (`FileAnalyzer`, `Cheap`): parses an explicit marker (`128bpm`,
  `128 BPM`, `bpm128`, decimals allowed) in the file stem, else in the parent directory name.
  Bare numbers are ignored: sample numbers and dates make them unreliable. Values outside
  40–300 BPM are rejected. `basis: Name`, `confidence: None`.
- `sb-analyzer-tempo` (`Analyzer`), MIT OR Apache-2.0, input mono at 44.1 kHz so its frame
  constants are fixed:
  1. onset detection function: complex spectral difference (Bello et al. 2004; Duxbury et al.
     2003), Hann window 1024, hop 512, FFT via `rustfft`;
  2. beat period: windowed autocorrelation of the adaptively thresholded detection function,
     shift-invariant comb filterbank weighted by a Rayleigh tempo prior, Viterbi decoding of the
     period across windows (Davies & Plumbley 2007; Stark, Davies & Plumbley 2009);
  3. BPM from the decoded periods; confidence from the comb filterbank peak salience and the
     period's stability across windows;
  4. loop refinement: if the file's length is within 2 % of a whole number of beats that is a
     multiple of 4, BPM snaps to that count, which is exact for a cut loop;
  5. files too short for two beats at the slowest tempo fail with a message (one-shots).
  `basis: Signal`. Provider version `1`; any change to the algorithm or its constants bumps it.
- **Clean room:** implementers work from the papers only and do not read qm-dsp, Mixxx, BTrack or
  any other GPL implementation. `sb-analyzer-tempo/HANDOFF.md` lists the papers used.

**App and frontend**

- `sb-app` requests `Tempo` along with `Properties` and `Peaks` for the selection.
- `NowPlaying` gains `tempo: Vec<TempoReading>` (`TempoReading { tempo: Tempo, confidence:
  Option<f32> }`), at most one per basis, `Signal` first.
- `sb-egui` shows the detected BPM on the properties line and the name's claim next to it when it
  exists, e.g. `127.9 BPM · name 128`. With no detection, the name's value appears alone, labelled
  as from the name.

## Consequences

- BPM appears for every selected file a few hundred ms after the waveform; the name's claim
  appears first because it runs before the decode.
- Pure Rust, no new system dependency; one new external crate (`rustfft`).
- Results may differ slightly from Mixxx's because the implementation is independent. Synthetic
  click tracks give exact tests; real-loop accuracy is checked by ear.
- The `Facet` return type changes every provider: `sb-analyzer-peaks`, `GstProbe`, fakes and the
  conformance kit. Mechanical.
- The many-providers path is generic, so key detection (signal vs name) reuses it unchanged.
- The loop snap can nudge a non-loop whose length happens to fit. The 2 % tolerance and the
  multiple-of-4 rule keep the nudge below audible tempo error.
- Sort and filter by BPM still need the background lane and the metadata index.

## Alternatives considered

- **Port qm-dsp to Rust:** about 1,100 lines of C++, cheap to port, but the port is a derivative
  work under GPL-2.0-or-later and would make the binary GPL.
- **Link qm-dsp, or the port, behind a cargo feature:** keeps the default binary permissive but
  breaks ADR-0007's "never linked" rule.
- **Run a GPL tool out of process through `sb-proc`:** licence-clean, but needs `sb-proc`, PCM over
  stdin and a second binary, for no gain over a clean-room analyzer.
- **Own onset + plain autocorrelation:** simpler, but more half- and double-tempo errors than the
  comb filterbank with a tempo prior.
- **Name wins, detection only as fallback (`FirstListed`):** cheaper, but trusts names that are
  sometimes wrong, and the user wants both values.
- **Confidence inside `Tempo`:** duplicates `Provenance.confidence`, which ADR-0007 already set
  aside for this.
- **Tell detected from claimed by provider id:** couples the app to registry ids.

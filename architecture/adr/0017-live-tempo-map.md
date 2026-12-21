# ADR-0017: Live tempo comes from a tempo map, looked up at the playhead

- Status: accepted; amended: a file whose overall reading falls below the confidence floor
  still reports its map when 8 consecutive windows (about 16 s) read the same tempo within 2 %
  at confidence 0.1 or more, so mixed-tempo files, which score about a third of a steady file's
  confidence, keep their map. Such a facet carries its sub-floor confidence; frontends then show
  only the tempo under the playhead (`now 90`). Drones and vocals on the corpus hold a tempo for
  at most 7 windows, so none gains a reading, and files shorter than about 16 s never qualify.
- Date: 2026-12-21
- View: adr_0017 (`architecture/images/adr/adr_0017.png`)
- Extends: ADR-0012 (tempo facet), ADR-0008 (source-frame timeline)

## Context

ADR-0012 gives each file one BPM. Longer tracks drift or change tempo, and some files mix
sections at different tempos, so one number can be wrong for the part being heard. The user
wants a second, live value for the audio around the current playback position.

`sb-analyzer-tempo` already estimates tempo per window: windows of 512 onset frames (about
5.9 s), one every 128 onset frames (about 1.5 s), each decoded to a beat period by Viterbi. It
then keeps only the most frequent period and discards the per-window path. That path is a tempo
map at no extra decode cost.

The path as decoded is not fit for a map, though. The transition penalty (a Gaussian of width
period/16) is built for one steady tempo: a jump from 120 to 90 BPM costs about 13 log-units per
window, so the decoder holds the old tempo for several windows or smooths the change away.

## Decision

**Contract (`sb-core`)**

```rust
pub struct Tempo { pub bpm: f32, pub basis: Basis, pub map: Option<Arc<TempoMap>> }

/// Tempo over time, in source frames. Spans are contiguous, sorted, and cover the whole file.
pub struct TempoMap { pub spans: Vec<TempoSpan> }
pub struct TempoSpan { pub start: u64, pub bpm: f32, pub confidence: f32 }
impl TempoMap { pub fn at(&self, frame: u64) -> Option<&TempoSpan> }
```

`Tempo` loses `Copy`. `Basis::Name` readings carry `map: None`.

**Analyzer (`sb-analyzer-tempo`, provider version `2`)**

- The window length and hop stay as they are; no new constants for the window.
- The map gets its own Viterbi decode over the per-window likelihoods already computed. Its
  transition is the existing Gaussian with a constant floor, so a tempo switch costs a fixed
  amount however far it jumps. The floor is tuned on synthetic click tracks with a tempo change
  and on the corpus.
- The global BPM keeps today's decode, loop snap and confidence, so its results do not change.
- Each window's reading is centred on the window; span boundaries lie halfway between
  neighbouring centres, the first span starts at frame 0 and the last runs to the end. Frames
  convert from the analyzer's 44.1 kHz onset grid to source frames using the rate from `begin`.
- A span's confidence is the comb salience of its decoded period in that window. Loop snap does
  not apply to spans.
- Files that fail the global estimate (too short, silent, below the confidence floor) report no
  map, as today.

**App and frontend**

- `sb-app` is unchanged: the map travels inside `TempoReading.tempo`.
- `sb-egui` looks up the span under the smoothed playhead each frame (`TempoMap::at`, binary
  search). When the span's confidence is at least the global floor (0.1) and its BPM differs from
  the global BPM by more than 2 %, the properties line appends it:
  `127.9 BPM · now 140.2 · name 128`. Otherwise nothing is added, so steady loops look as before.

## Consequences

- A live value for drifting and mixed-tempo files with no extra decode and no work on the audio
  or UI thread beyond a binary search. It works paused and while scrubbing, since it follows the
  drawn playhead, and it is deterministic and cached like any facet.
- Resolution is the analysis window: a tempo change shows up within about 3 s of where it
  happens and is spread over about one window. The first and last ~3 s read the edge windows.
- The window is fixed by the analyzer constants. Making it a setting would make it part of the
  cache key and re-run the analysis; deferred until the fixed window proves wrong.
- A section can read at half or double the global tempo. It is shown as measured, not folded
  into the global octave, because a real half-time section looks the same.
- `Tempo` no longer being `Copy` touches every construction (about 17 sites, mechanical).
- Provider version `2` invalidates cached tempo values (the cache is in memory only).
- A tempo curve in the zoom minimap can reuse the map later without a contract change.

## Alternatives considered

- **Live analysis of the player's decoded audio around the playhead** (ADR-0015 `Pcm`), re-run
  every ~0.5 s: the window could change at runtime, but it duplicates the analysis outside the
  engine and its port, costs CPU per update (much more in debug builds), is noisier on short
  windows, and needs a new lookup path for paused or scrubbed positions.
- **Reuse the global decode's path as the map:** no new decode, but its steady-tempo transition
  hides or delays the tempo changes the feature exists to show.
- **A separate `TempoMap` facet from a second analyzer:** keeps `Tempo` `Copy`, but repeats the
  onset and comb filterbank work, which dominates the analyzer's cost.
- **Window length as a config setting now:** adds a cache-key dimension and a setting before
  there is evidence the ~6 s window is wrong.
- **Always show the live value:** clutters steady loops, where it would repeat the global BPM.
- **Tempo curve in the minimap:** useful, but not needed for a first version; the map allows it
  later.

# ADR-0034: Beat markers come from beat grids inside the tempo map, drawn with level of detail

- Status: accepted (amended 2027-01-02 — top-ruler consumption rule, see amendment below); amended 2026-12-26 (per-section level of detail, thinning by powers of four,
  and grid mode extrapolating into unconfident spans, plus an offbeat half-beat
  shift — see Amendments); amended 2027-01-01 (grid mode redefined: the
  extrapolation amendment is superseded and removed, grid mode now draws the
  fitted global grid of ADR-0054 as a bottom ruler — see Amendments)
- Date: 2026-12-24
- View: adr_0034 (`architecture/images/adr/adr_0034.png`)
- Extends: ADR-0012 (tempo facet), ADR-0017 (tempo map), ADR-0033 (confidence caching)

## Context

Tempo detection gives BPM over time (ADR-0017) but never where beats fall: `TempoSpan` carries
`start`, `bpm` and `confidence` and no phase, so the player can neither draw beat markers nor snap
to beats. A spike (removed after measuring; numbers below) extracted per-window beat phases from
the detection function the analyzer already keeps, with no re-decode and no new streaming state:

- Synthetic click tracks (61–174 BPM, shifted first beat, noise, syncopated off-beats): grid beats
  land within 10 ms worst case of the true clicks, mean under 3.5 ms, no systematic bias. The
  resolution floor is about half a detection sample (11.6 ms).
- The 76-file corpus (no phase truth exists): grids capture a mean +0.29 onset-energy alignment
  above a random phase on the 39 usable files, against +0.04 on files whose phase score contrast
  is below 3 (drones, noise) — the contrast separates meaningful grids from garbage.
- Two failure modes showed up. Independent per-window argmax flips between near-equal on-beat and
  off-beat phases (half-beat grid jumps on 12 of 39 usable files; off-beat onsets rival on-beat
  ones in much real music). And pure noise can raise tempo confidence or phase confidence alone,
  so gating on either one leaks markers onto noise.

Snapping itself (a toggle, applied to hold/freeze first, scrubbing and loop selection later) is
deliberately not part of this decision; it needs its own ADR once markers are seen in use.

## Decision

**Contract (`sb-core`)**

```rust
pub struct TempoSpan { pub start: u64, pub bpm: f32, pub confidence: f32,
                       pub beat: Option<BeatPhase> }
pub struct BeatPhase { pub offset: f32, pub confidence: f32 }
pub struct Beat { pub frame: u64, pub index: u32 }
impl TempoSpan { pub fn period_frames(&self, rate: u32) -> f64 }
impl TempoMap { pub fn beats(&self, range: Range<u64>, rate: u32, min_confidence: f32) -> Vec<Beat> }
```

`offset` is source frames from the span's `start` to the first grid beat at or after it; the grid
is `start + offset + k * period_frames`. `Beat.index` counts within the span's grid, 0 at the span
start. `beats` yields only spans whose tempo and beat confidences both reach `min_confidence`.
Grids are per span, not per file: per-window period refinement is coarse (c075's true period is
40.05 samples against a refined 40.00), and the per-span phase absorbs the drift in steps of at
most one sample.

**Analyzer (`sb-analyzer-tempo`, provider version `5`)** — a beat stage after the tempo map:

- Per window, the phase in `[0, period)` whose grid sums the most thresholded onset energy:
  32 coarse candidates, a fine search at 1/64 sample, parabolic refinement.
- Windows are decoded in order with a continuity pass: a window keeps the previous window's phase
  (wrapped into its own period) when that scores within 10 % of its own best, so grids stay
  continuous across span boundaries instead of flipping between rival phases. A genuine section
  change still re-anchors the grid — the grid follows the music. On the spike's worst flip file
  (c067) the maximum boundary jump fell from 218 ms to 4 ms at no accuracy cost.
- Phase confidence maps the score contrast (best over coarse mean) above a floor of 2 onto
  `0..=1`; the emitted `BeatPhase.confidence` folds span salience times phase confidence, so
  noise raising either alone stays below the consumers' 0.1 floor (ADR-0033's shape: emit
  everything with a confidence, let consumers gate).

**Persistence (`sb-index`)** — tempo map blob records grow from 16 to 25 bytes (a beat tag, offset
and confidence per span). The provider version bump to `5` makes old rows unreachable because the
version is part of the facet key; no schema migration.

**Frontend (`sb-egui`)** — `paint_beats` draws a ruler of ticks along the top of the detail wave
(in waveform and spectrogram modes alike) from the Signal reading's map: a tick at every grid beat
when beats are at least 6 px apart, at every fourth beat when only those fit, and nothing when
even those would crowd. Spans below `MIN_CONFIDENCE` (0.1, the floor every tempo consumer uses)
contribute no markers. The spacing is read from the tempo under the view's centre. The minimap
draws no markers this iteration.

## Consequences

- Markers appear for every file with a confident signal tempo map, paused or playing, at any zoom;
  the level of detail keeps them legible from whole-file overview to deep zoom.
- Provider version `5` invalidates cached tempo facets; the background indexer re-analyzes through
  the existing generation mechanism.
- Known limits: edge windows place the first or last beat up to about one detection sample off,
  occasionally just outside the file; grids re-anchor at genuine section changes; half/double
  tempo readings (ADR-0012's known gap) put markers at the wrong density; "bars" are every fourth
  grid beat from the span start — a density reduction, not a downbeat claim.
- Snapping (toggle, hold/freeze first) and minimap markers are open follow-ups.

## Alternatives considered

- **Explicit beat lists instead of grids** — a 5-minute track at 120 BPM is 600 beats (about 5 KB
  per file in the blob) against a few bytes of phase per span; grids also make nearest-beat
  arithmetic trivial for the later snapping ADR.
- **Independent per-window phase argmax** — the spike showed half-beat flips on real music; the
  continuity pass removed them at no measured accuracy cost.
- **Live phase extraction in the player** — the same rejection as ADR-0017's for live tempo:
  duplicates analysis outside the engine, noisier on short windows, and needs a paused/scrubbed
  lookup path.
- **Span-scoped phase scoring** (fit each span's own beats instead of its window's) — fits edge
  spans exactly but is determined by only one to four beats at slow tempos; window scoring was
  spike-validated, and the edge wobble it leaves is documented above instead.
- **Snapping in the same ADR** — deferred: the toggle and hold/freeze anchoring deserve their own
  decision once markers are seen in use.

## Amendment (2026-12-26): per-section level of detail, thinning by powers of four

Two changes to the frontend rule after seeing the markers in use:

- **Each span is thinned by its own tempo**, not by one global stride read from the span under
  the view's centre. The global stride made the whole ruler flip style when the centre crossed
  into a faster or slower section — short dense ticks becoming long sparse ones while only
  progressing the track, zoom unchanged — and let one section's crowding hide or over-densify
  another's markers. Now a view spanning a tempo change shows each section at its own level of
  detail, and a section's markers stay the same as the playhead moves through other sections.
- **"Nothing when even those would crowd" became a hard zoom cliff**: bar ticks crossing the
  6 px floor took every marker with them, and zooming back in brought them all back at once.
  The stride now thins by powers of four — every beat, every bar, every 4 bars, 16 bars and so
  on — each level keeping ticks at least 6 px apart, so wide zooms get a sparser ruler instead
  of no ruler.

The 6 px floor and the confidence gate (`TempoSpan::beat_grid`, shared by `TempoMap::beats` and
the frontend) are unchanged.

> **SUPERSEDED (2027-01-01)** — grid-mode extrapolation was removed (it did not work
> well in practice); grid mode now draws the fitted global grid of ADR-0054 as a
> bottom ruler. See the 2027-01-01 amendment below. The level-of-detail and
> offbeat amendments still stand.

## Amendment (2026-12-26): grid mode extrapolates into unconfident spans

Grid mode (setting `grid_mode`, a bound key, status-bar pill) fills spans below the confidence floor
with markers: each such span inherits the grid of the nearest confident span, extended into it,
so beats keep falling on a real measured grid instead of stopping at the confidence boundary.
It applies only when the track's overall tempo confidence reaches the floor; confident spans
keep their own grids and their own per-section thinning either way. The extrapolation derives
from the stored tempo map, so it needs no re-analysis, no facet version bump and no cache
invalidation. Extrapolated beats carry indices re-based from the first beat in range.

## Amendment (2026-12-26): offbeat toggle shifts every grid by half a beat

For tracks whose detected grid lands on the offbeat (ska, dub), an `offbeat` setting (a bound key,
status-bar pill) shifts every grid by half a beat. The shift is applied where beats are
generated (`TempoMap::for_each_beat`), per span period, so confident and grid-mode-extrapolated
grids shift together and any future consumer (the deferred snapping ADR) inherits it. Beat
indices became absolute `i64` grid indices — negative when a shifted or backward-extended grid
reaches before its origin — so thinning phases stay stable while the view scrolls. The measured
facets are untouched: no re-analysis, no cache invalidation.

## Amendment (2027-01-01): grid mode draws the fitted global grid; extrapolation removed

Grid mode (setting `grid_mode`, a bound key, status-bar pill) no longer extrapolates
per-span grids into unconfident spans — that amendment above is superseded and the
code path removed (`TempoMap::for_each_beat` lost its `extrapolate` parameter and
`nearest_grid_span`). Instead, when the track's fitted global grid of ADR-0054 passed
its whole-track coverage gate, grid mode draws that grid as a second ruler along the
bottom edge of the waveform: ticks rising from the bottom, thinned by the fitted tempo
with the same powers-of-four stride as the top ruler, shifted by the offbeat toggle
like every other grid. The top ruler keeps the current behavior — confident spans'
own grids with per-section thinning. When no fitted grid exists (the gate rejected
the track), the bottom stays empty: there is no fallback, since extrapolation was
excluded. The fitted grid reaches the frontend through `NowPlaying.fitted_grid`,
filled by sb-app from its per-track fit cache. Crate span: sb-core, sb-app, sb-egui.

## Amendment 2027-01-02 — top-ruler consumption rule (ADR-0056, PRs #29/#33)

The top ruler's grid source changed with ADR-0056 (accepted 2027-01-02):
when the ADR-0054 fit gate passes, the top ruler draws the FIT-DERIVED grid
(the global consensus) instead of the per-span primary, with per-span primary
ticks deviating from the fit by more than TAU (0.05 beats) drawn as dimmed
hollow markers; when no fit exists it falls back to the per-span primary
(best-scoring candidate). User chose this via mockup iteration (mockup B +
optional C overlay, 2027-01-02); implemented in PR #33. The bottom ruler
(grid mode) and the sync reference are unchanged. Bodies unchanged.

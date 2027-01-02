# ADR-0054: Fitted phase signal — a steady per-track beat reference

- Status: accepted (implemented 2027-01-01 as an on-demand global fit in sb-core
  + sb-app, gated on whole-track coverage; the piecewise per-section fit and
  analyzer-facet storage are deferred — see decisions 1 and 6; validated by
  listening test on the Gridlok album before acceptance); amended 2027-01-01
  (decision 6: displayed markers now draw the fitted grid as the waveform's
  bottom ruler in grid mode, per ADR-0034's 2027-01-01 amendment — see the
  amendment section below); amended 2027-01-02 (retry mechanisms: metrical-level
  and intro/outro-trim retries, corpus-validated on all 16,107 library tracks;
  beat-level reference derivation for level rescues; option A extrapolation —
  see the amendment section below); amended 2027-01-02 (issue-1 fit-side fixes
  per the user's scope decision, analyzer-side work deferred: spread gate
  recalibrated to the analyzer's detection-grid noise floor with beats ceiling
  and floor, and the piecewise verdict gated on the chained reference's global
  statistics — see the amendment section below)
- Date: 2027-01-01
- View: adr_0054 (`architecture/images/adr/adr_0054.png`)
- Builds on: ADR-0017 and ADR-0034 (tempo readings and beat grids), ADR-0053
  (player sync — consumes whatever phase reference the map provides)
- Supersedes: nothing; amends ADR-0053 decision 4's reference *source* (the
  chained per-span map remains the fallback)

## Context

ADR-0053's sync phase chains each tempo-map span's grid onto the previous one so
the phase is continuous across span boundaries. Continuity is not accuracy: each
span's grid offset is an independent noisy estimate, so the chained reference
wanders. On a real track ("Gridlok - Symptoms of the Chaos Mind - 01 Rok
Again.flac") the map has 181 spans (~2 beats each) and all 180 boundaries are
phase-discontinuous, with raw jumps up to ±0.48 beats (±328 ms at 87 BPM); span
bpms range 86–174 including double-time readings. While following, this shows up
as sudden 150 ms corrections and lock loss — the control loop is chasing
reference error, not playback error.

A review of Stark, Davies & Plumbley, "Real-time beat-synchronous analysis of
musical audio" (DAFx-09) supplies four directly relevant results:

1. **Metrical-level switching is the classic beat-tracking error.** Their tempo
   inductor restricts the search to one tempo octave (80–160 BPM) specifically
   to avoid it. Our maps exhibit exactly this failure (86–174 BPM across spans
   of one track).
2. **Tempo is a slowly-varying process.** Their inductor constrains consecutive
   tempo estimates with a Viterbi-like transition penalty instead of estimating
   each window independently — the opposite of our per-span independent grids.
3. **Off-beat tracking at the correct tempo is an allowed metrical level** in
   their evaluation: a consistent half-beat offset is a legitimate tracking
   outcome, not an error to be corrected away.
4. **Their approximations are forced by the real-time constraint.** Ellis'
   original dynamic-programming tracker backtraces over the whole signal
   offline. Samplebrowser analyzes whole files offline, so a fit can use future
   information — global optimization over the entire track, strictly more
   accurate than any causal tracker.

A spike (Python, then a Rust port validated against the real index facets of a
12-track album) confirmed the direction, and a listening test with the fitted
reference selectable confirmed the consensus grid matches the perceived beat
("much better" vs. the chained reference on the same follow setup).

## Decision

1. **A fitted phase signal is the preferred sync reference, gated on
   whole-track coverage.** `TempoMap::fit_phase_signal` (sb-core) fits one
   global steady grid per track to the map's span-grid votes: one vote per
   confident span (its grid origin, weighted by tempo × grid confidence), a
   coarse-to-fine tempo search around the median span tempo with a log-gaussian
   preference, and a mode-seeking origin (maximum weighted coverage within a
   0.05-beat tolerance, refined to the inliers' circular mean — outlier spans
   cannot drag it). The fit gate accepts only when **all** of:
   - aggregate weighted coverage ≥ 0.6 (`FIT_MIN_COVERAGE`),
   - median inlier spread ≤ 0.02 beats (`FIT_MAX_SPREAD_BEATS`),
   - **whole-track distribution**: the vote range divided into 4 equal time
     segments, each with votes and ≥ 0.5 weighted inlier share
     (`FIT_QUARTERS`, `FIT_MIN_QUARTER_COVERAGE`) — a consensus that covers only
     one section is rejected, per the user's acceptance condition.
   Tracks that fail the gate keep the chained per-span map (ADR-0053) — no
   regression path. **Deferred:** the piecewise per-section fit (steady grid per
   section, chained across section boundaries) for sectional tracks whose
   consensus re-locks between sections (observed half-beat re-locks); the
   distribution gate rejects those tracks in v1 rather than misrepresenting
   them.
2. **One tempo octave.** The fit searches a narrow band around the median span
   tempo (±3% coarse, then ±0.05% fine) with a log-gaussian preference,
   collapsing double-time/half-time candidates instead of letting them compete
   per span. Spike finding: the fitted BPM matched the facet BPM on every track
   (86.97–87.01 vs 87.00) — the fit's value is the phase origin and the gating,
   not tempo discovery.
3. **Monotonic phase by construction.** The fitted reference is a single
   `origin + k · period` grid — monotonic, continuous, no boundary jumps. Tempo
   is stable across sections on the spike album; what changes between sections
   is the phase *origin*, which is why sectional tracks fail the distribution
   gate instead of being chained.
4. **Offline, global fit.** The fit optimizes over the whole track using all
   vote evidence, future frames included (the non-causal advantage).
5. **Off-beat is a legitimate solution.** A fit whose phase origin sits half a
   beat from the notated downbeat is accepted as-is; the offbeat setting remains
   a phase shift applied on top of the reference (ADR-0053's `phase_shift`), not
   a correction the fit must remove.
6. **Sync consumes the fitted signal by default when the gate passes.** sb-app
   computes the fit on demand from the current track's Signal tempo map (no new
   analyzer facet in v1 — the spike validated that span-grid votes suffice;
   fitting to onset evidence during analysis and storing the result as a facet
   is deferred), caches it per track path (bounded at 32 entries), and recomputes
   on load and tempo facets so either arrival order lands it. `sync::grid_at`
   answers from the fitted grid when cached, else chains the per-span map;
   align seeks, loop snapping and the re-snap check run on whichever reference
   answered. Both instances compute the same deterministic fit from the same
   map, so their phases remain comparable — instances running different
   versions mid-rollout compute incomparable phases and will fight. Displayed
   beat markers are unchanged (ADR-0034 territory).

**Spike method (run 2027-01-01):** one vote per confident tempo-map span;
coarse-to-fine period search; mode-seeking origin rather than the circular mean
(the mean is dragged between modes by outliers); score = coverage minus a
log-gaussian tempo preference. **Evidence limitation, accepted for v1:** the fit
runs on the analyzer's own span-grid votes, not raw onset evidence; the
listening test validated the consensus against perception on the test album.

## Consequences

- The sync reference stops wandering on tracks that pass the gate; the
  ADR-0053 control loop corrects playback error instead of reference error, and
  loop snapping / quantized start align to a stable grid. On the spike album
  4 of 12 tracks pass (the steady ones); sectional tracks keep the chained
  reference until the deferred piecewise fit lands.
- No analyzer, index or schema changes in v1: the fit is computed on demand in
  sb-core from the existing tempo map, cached in sb-app. Crate span:
  sb-core + sb-app (coordinator sign-off given).
- The per-span map is not deleted: it remains the fallback and the display
  source.
- Fit cost is paid on track load (measured and logged at debug level); the
  per-path cache bounds repeat cost while preview scrolling.

## Alternatives considered

- **Tune the control law against the chained map.** Rejected: the jumps are
  reference errors, not control errors; no gain scheduling fixes a wandering
  reference.
- **Causal / real-time fitting.** Rejected: analysis is offline; a global fit is
  strictly more accurate and simpler to reason about.
- **Correcting half-beat offsets away in the fit.** Rejected: off-beat tracking
  at the correct tempo is a legitimate metrical level (paper insight 3); the
  offbeat setting already covers the display/sync shift.
- **Piecewise per-section fit in v1.** Deferred, not rejected: the spike showed
  sectional tracks re-lock phase between sections, but the user's acceptance
  condition was whole-track coverage; the distribution gate rejects sectional
  tracks safely until the piecewise variant is designed.
- **Ableton Link as the phase reference.** Already set aside in ADR-0053; this
  ADR changes the local reference, not the transport.

## Amendment (2027-01-01): the fitted grid also drives the waveform's bottom ruler

Decision 6's "displayed beat markers are unchanged" is amended: in grid mode the
waveform now draws the fitted global grid as a ruler along the bottom edge (ticks
rising from the bottom, thinned by the fitted tempo, offbeat shift applied), while
the top ruler keeps the confident spans' own grids. The old grid-mode extrapolation
into unconfident spans was removed at the same time (ADR-0034's 2027-01-01
amendment). When the gate rejected the track, the bottom stays empty. The fitted
grid reaches the frontend as `NowPlaying.fitted_grid`, filled by sb-app from its
per-track fit cache.

## Amendment (2027-01-02): retry mechanisms — metrical levels and intro/outro trims

Corpus-validated on all 16,107 library tracks (offline scan against the real
index facets, per-track sample rates), then implemented in
`TempoMap::fit_phase_signal` with the user's confirmed semantics. On gate
failure the fit retries, in order:

1. **Metrical levels** (`FIT_LEVEL_RATIOS` = 2, ½, 1.5, ⅔, 4/3, ¾, 3, 4, then
   subdivision ratios 5, 6, 8, 12 appended 2027-01-02; first pass wins): the
   search center scaled by the ratio, fitting at that metrical level — for
   tracks whose spans are rated at a different metrical level than the pulse
   their grid origins explain (double/half time, 4:3 metric modulations, and
   beat-subdivision snapping such as 1/6-beat grids). Beat-level ratios corpus:
   3,486 of 9,417 rejections rescued (acceptance 41.5% → 63.2%), dominated by
   M=2 (2,890 — the analyzer locks half-time on a large share of the library),
   then M=3 (320), M=4 (259, the tatum family); near-perfect quality (median
   coverage 0.99, 95% ≥ 0.8). Subdivision ratios add 67 more rescues among the
   still-rejected (M=5: 32, M=6: 20, M=8: 11, M=12: 4; median coverage 0.89;
   27 further tracks switch from trim to level rescue since levels are tried
   first) — e.g. "Supersolid State", whose per-span phase estimates snap to
   1/6-beat subdivisions (jump sizes are exact multiples of 1/6 beat; M=6 fits
   with coverage 1.000, reference derived at 93.96 BPM). Final library
   acceptance with all mechanisms: 68.8% (11,077 of 16,107). Caveat: at
   subdivision rescues the beat-level phase is ambiguous (votes spread across
   subdivision phases; the mode picks the majority one) — listening validation
   pending.
2. **Intro/outro trims** (`FIT_TRIMS` = 5, 10, 15, 20, 25% per end; first pass
   wins, cap 25%): the first and last fraction of the vote range excluded — for
   tracks whose ends carry weak or misidentified beat reference (user
   hypothesis, confirmed). Corpus: 2,370 rescues (acceptance → 56.2%), quality
   strong at every trim depth (median coverage ~0.92).

Combined, either mechanism rescues 4,251 of the 9,417 original rejections →
**67.9% library acceptance**; 5,166 tracks resist both. A combined trim×level
scan was not run (future work if the remaining rejections matter).

**Reference level (user-confirmed recommendation):** the fit runs at whatever
level explains the votes (the tatum for 4:3 tracks), but the returned grid's
primary fields are the **reference at the track's beat level**: direct and trim
fits keep their own grid; level rescues derive the beat-level grid — period
from the median span tempo, origin mode-sought from the votes folded at that
period (the majority section's phase) — so the sync reference and the bottom
ruler stay at musical density and both instances derive it deterministically.
`FittedGrid` gains `fit_ratio`/`fit_trim`/`fit_bpm` diagnostics; the gate
statistics (`coverage`, `spread_beats`, `min_quarter_coverage`) are those of the
fit that produced the grid (fit level for ratio rescues).

**Option A extrapolation (user-confirmed):** the grid applies to the whole
track, including trimmed intro/outro regions and sections at other metrical
levels — the reference is a deterministic function of the map, so instances
stay comparable; musical correctness outside the trusted region is accepted as
a known limitation (the alternative, restricting the reference to the trusted
range, was considered and set aside by the user).

**Performance:** the mode-seeking origin scan was rewritten as sorted-phase
window queries (same semantics, ~8× faster) because retries multiply the fit
cost; worst case is ~14 fit attempts per track, measured ~53 ms in debug builds
on a 256-span track, cached per track path (cap 32) in sb-app. Direct accepts
are bit-identical to the pre-amendment behavior; the corpus re-scan diffs
verdicts against the pre-amendment scans to prove equivalence.

## Amendment (2027-01-02, later same day): piecewise fit — steady grid per section, chained across boundaries

Spike-validated on the corpus, then implemented (user confirmed the
recommendation). When every global retry (direct, metrical levels, trims) fails,
`fit_piecewise` segments the votes and fits each segment:

- **Segmentation**: recursive binary splits at the max-residual vote
  (`FIT_PIECE_MAX_DEPTH` = 4, split budget 24, ≥ 12 votes to split, ≥ 6 per
  side). A segment that passes the local gate (coverage ≥ 0.6, spread ≤ 0.02 —
  the quarter check is meaningless inside small segments) stays whole; failing
  segments split. Failing leaves retry the metrical ratios (budget 24).
- **Per-segment grids**: steady within the segment (constant tempo + phase);
  ratio-rescued segments derive their reference at the segment's beat level,
  as global level rescues do.
- **Chaining (user-confirmed recommendation)**: tempo is free per section;
  phase is chained continuous and monotonic across boundaries (`GridSegment`
  carries `chain`), so followers never see correction jumps at boundaries.
- **Verdict**: the piecewise reference is returned only when there are ≥ 2
  segments and every segment passes — a single passing segment would bypass
  the whole-track distribution gate, and partial fits keep the chained
  per-span fallback. Option A extrapolation applies outside the first/last
  segment.
- **Data model**: `FittedGrid.segments: Option<Vec<GridSegment>>` — `None`
  keeps the single-grid behavior bit-identical; `Some` makes `phase_at`,
  `frame_at_phase` and `for_each_beat` segment-aware (the ruler thins per
  segment tempo; beat indices are the chained global index). The scalar fields
  describe the dominant (most votes) segment for display. `FittedGrid` drops
  `Copy` for `Clone` accordingly.
- **Spike results** (5,024 still-rejected tracks + 300 accept sanity sample):
  1,815 of 3,455 processable rejects fully rescued (52.5%), 1,592 partial,
  48 fail; 1,569 rejects have < 6 confident votes (nothing to fit — analyzer
  coverage question). 300/300 accept-sample tracks stay 1 segment (no
  over-fragmentation). Mean 4.9 segments per reject track, mean 18 ms per
  track. Combined with the implemented mechanisms: 80.0% of the library fully
  rescued, plus partials. Scatterbrain: 4/5 segments pass in the spike.
- **Open**: boundary semantics for real implementation review (tempo free per
  section, phase chained — implemented as recommended), listening validation of
  piecewise-rescued tracks, and whether partial fits should ever be returned.

## Amendment (2027-01-02, later same day): issue-1 fit-side fixes — spread-gate calibration and the piecewise verdict gate

Implements the issue-1 fit-side investigation under the user's scope decision
(analyzer-side fixes deferred). Two rule changes in `TempoMap::fit_phase_signal`
(sb-core), both corpus-validated on all 16,107 library tracks with before/after
scans:

1. **Spread gate recalibrated to the analyzer's precision.** The pre-fix bound
   (median inlier deviation ≤ 0.02 beats) sat below the analyzer's own noise
   floor at normal tempos — 13.95 ms at 86 BPM = 1.2 detection samples, against
   a ~1-detection-sample phase step and ~10 ms measured accuracy floor — and
   corpus measurement showed it sat near the median of real consensus attempts,
   rejecting about half of them on the analyzer's own quantization noise. The
   bound is now `spread_bound_beats(fit_bpm)` = min(0.03, max(0.02, 17.4 ms
   converted to beats at the fit tempo)): the analyzer's noise floor (1.5
   detection samples ≈ 17.4 ms; one detection sample is 512 samples at the
   analyzer's fixed 44.1 kHz mono rate ≈ 11.61 ms) in the middle regime, never
   looser than 0.03 beats (`FIT_MAX_SPREAD_BEATS`) at fast fit levels — a
   millisecond-only bound grows without limit in beats there and would let high
   metrical levels launder cluster-merge folds (a beat-level offset D appears
   at level M as D·M mod 1) — and never tighter than the pre-fix 0.02 beats
   (`FIT_MIN_SPREAD_BEATS`) at very slow fit levels (below ~69 BPM, mostly
   half-time rescues), so no previously accepted track regresses. Corpus:
   0 previously accepted global fits lost; 98.5% of real coverage-passing
   attempts admitted (was ~50%); 450 tracks flip to global fits, all with
   steady-tempo profiles (weighted MAD of log2 span BPM p50 0.0001, vs 0.012
   for tracks that stay rejected); known-steady tracks validated — Full Circle
   (M=4) and Supersolid State (M=6) unchanged, Scatterbrain now fits globally
   at M=2 (coverage 0.890, spread 10.3 ms, min-quarter 0.677) instead of a
   4-segment piecewise rescue. 1,886 accepted tracks change retry path, all
   toward earlier/simpler attempts (988 move from M=2 rescues to direct fits).

2. **The piecewise verdict is gated on its own global statistics.** Previously
   `fit_piecewise` returned a reference whenever ≥ 2 segments passed locally;
   `piecewise_stats` (coverage, spread, min-quarter of the chained grid over
   all votes, each vote measured against its own segment grid) was diagnostic
   only — 726 of the 1,130 corpus piecewise fits failed at least one global
   threshold (714 min-quarter, 160 coverage, 59 spread) while still being
   returned as the track's sync reference. The verdict now requires the
   chained reference to pass the same global gate as a global fit: coverage
   ≥ `FIT_MIN_COVERAGE`, median inlier deviation within `FIT_MAX_SPREAD_MS`
   (each vote converted at its own segment's period) and `FIT_MAX_SPREAD_BEATS`,
   and every time quarter ≥ `FIT_MIN_QUARTER_COVERAGE`. Corpus: 679 of the
   1,130 previous piecewise fits now reject (min-quarter-dominated); 236
   piecewise fits pass the gate; 215 move to global fits via fix 1; 219
   previously rejected tracks gain gated piecewise fits (the recalibrated leaf
   gate lets their segments pass locally). Net library acceptance 12,211 →
   11,986 of 16,107 — fewer, but every returned reference now meets the
   whole-track standard.

**Known limitation (flagged, not fixed here):** with exact (scatter-free)
votes, few-vote maps can fold onto one phase at some metrical level (D·M mod 1
≈ 0) and pass with fit-level statistics, returning the majority-phase
beat-level grid; real analyzer votes carry ~1-detection-sample scatter that
suppresses most such folds (the inlier window in milliseconds shrinks below
the scatter above ~258 BPM fit tempo), and the after-scan shows no
population-level degradation (beat-level coverage of returned grids: p50 0.918
after vs 0.891 before). An inner-window spread variant (median over a ±τ/2
window) was evaluated and rejected: it catches only empty-window bimodal
folds, not tight ones. Listening validation of newly accepted tracks remains
pending, as does the analyzer-side work deferred by the user.

## Amendment 2027-01-02 (late) — two-pass vote collection (ADR-0057, PR #31)

Decision 1's "one vote per confident span" now has a rescue pass: when the
confident pass fails its gate, the same retry chain re-runs admitting sub-0.1
votes at down-weighted weight (ADR-0057, accepted 2027-01-02, PR #31). The gate
constants and the confident pass are unchanged; corpus validation showed all
11,986 previously-FIT tracks bit-identical and 603 tracks gaining fits (user
judgment: precision good enough, edge cases flagged for listening). Listening
round 1 (14 of 27 checklist tracks) was reviewed 2027-01-02; its findings —
gate stats not predicting musical correctness, level-rescue and trim-rescue
semantics — are tracked in ADR-0058 (proposed). The analyzer-side work remains
deferred by the user.

## Amendment 2027-01-02 (latest) — ADR-0056 accepted; analyzer-side work landed

ADR-0056 (per-span candidate grids + global consensus) is accepted and
implemented (PR #29, breaking: provider VERSION 6, `TempoSpan.candidates`,
carry removed, one vote per candidate), with follow-ups PR #34 (O7 gate
semantics: bounded per-span weights, span-level winning-mode coverage,
piecewise-path protection) and PR #33 (consumption rule: fit-derived top
ruler when the gate passes, mockup B + C overlay). Both regressions measured
in PR #29 are fixed by PR #34; full 16k corpus validation and the re-index
remain post-merge user actions. Bodies unchanged.

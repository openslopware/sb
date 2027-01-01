# ADR-0054: Fitted phase signal — a steady per-track beat reference

- Status: proposed (spike run 2027-01-01 on the Gridlok album's real tempo
  facets; findings amended into decisions 1 and 3 — piecewise per-section fits
  where a single global fit does not cover the track)
- Date: 2027-01-01
- Builds on: ADR-0017 and ADR-0034 (tempo readings and beat grids), ADR-0053
  (player sync — consumes whatever phase reference the map provides)
- Supersedes: nothing; amends ADR-0053 decision 4's reference *source* only if
  accepted (the chained per-span map remains the fallback)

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

## Decision

1. **A fitted phase signal becomes the preferred sync reference.** Alongside the
   per-span tempo map, the analyzer produces a *fitted phase signal* per track: a
   monotonic beat-phase function `phase(frame)` — constant tempo, or slowly
   varying tempo with bounded drift — fitted globally to the track's beat
   evidence. The fit is accepted only when the deviation of the beat evidence
   from the fitted grid stays within a bounded range (the *fit gate*); tracks
   that fail the gate keep the per-span map and current behavior. **Spike
   finding:** the fit is *piecewise* — a steady grid per section, chained across
   section boundaries under decision 3's constraint. On the spike's 12-track
   album the consensus grid is tight wherever it exists (inlier spread 1.5–15 ms)
   but a single global grid covers only 37–52% of the beat evidence on sectional
   tracks, whose consensus phase re-locks between sections (observed half-beat
   re-locks at section boundaries); steady tracks reach 74–97% global coverage.
   The gate therefore applies per segment (coverage and spread), not only per
   track.
2. **One tempo octave.** The fit searches a single tempo octave around the
   track's estimated BPM (with a tempo preference curve, as in the paper),
   collapsing double-time/half-time candidates instead of letting them compete
   per span.
3. **Slowly-varying, continuous tempo.** Consecutive fit segments are constrained
   to be consistent (transition penalty), not independent estimates; the phase
   function is monotonic by construction. **Spike finding:** tempo itself is
   stable — the fitted BPM matched the facet BPM on every spike track
   (86.97–87.01 vs 87.00) and held across sections; what changes between
   sections is the phase *origin* (re-locks up to half a beat). The fit's value
   is the phase origin and the inlier gating, not tempo discovery.
4. **Offline, global fit.** The fit optimizes over the whole track using all beat
   evidence, future frames included (the non-causal advantage).
5. **Off-beat is a legitimate solution.** A fit whose phase origin sits half a
   beat from the notated downbeat is accepted as-is; the offbeat setting remains
   a phase shift applied on top of the reference (ADR-0053's `phase_shift`), not
   a correction the fit must remove.
6. **Sync consumes the fitted signal when present.** ADR-0053's `SyncGrid` reads
   the fitted signal when the facet exists and falls back to the chained per-span
   map otherwise; both instances compute the same deterministic function from the
   same facet, so their phases remain comparable. Displayed beat markers are
   unchanged in v1 (ADR-0034 territory).

The exact fitting algorithm, evidence source and gate thresholds are validated by
a spike before acceptance and recorded in the status line here; this ADR decides
the direction (a fitted, gated, globally-optimized reference replaces the chained
map as the preferred source), not the final constants. **Spike method (run,
2027-01-01):** one vote per confident tempo-map span (its grid origin, weighted
by confidence); coarse-to-fine period search around the facet BPM; origin chosen
as the *mode* of the phase distribution (maximum weighted coverage within a
0.05-beat tolerance) rather than the circular mean, so outlier spans cannot drag
the reference; score = coverage minus a log-gaussian tempo preference around the
facet BPM. **Evidence limitation:** the spike fitted to the analyzer's own
span-grid votes; the production fit should use onset evidence directly during
analysis. The spike validates that a tight consensus grid exists in the
estimates; whether the consensus matches the *perceived* beat is verified on
playback, not by the spike.

## Consequences

- The sync reference stops wandering; the ADR-0053 control loop corrects playback
  error instead of reference error, and loop snapping / quantized start align to
  a stable grid.
- Tracks whose beat evidence cannot be explained by a steady signal (live drums,
  rubato) fail the gate and keep today's behavior — no regression path.
- New facet data means analyzer and index work (facet storage, schema) in
  addition to sb-core/sb-app; the crate span is stated at implementation.
- The per-span map is not deleted: it remains the fallback and the display
  source.

## Alternatives considered

- **Tune the control law against the chained map.** Rejected: the jumps are
  reference errors, not control errors; no gain scheduling fixes a wandering
  reference.
- **Causal / real-time fitting.** Rejected: analysis is offline; a global fit is
  strictly more accurate and simpler to reason about.
- **Correcting half-beat offsets away in the fit.** Rejected: off-beat tracking
  at the correct tempo is a legitimate metrical level (paper insight 3); the
  offbeat setting already covers the display/sync shift.
- **Ableton Link as the phase reference.** Already set aside in ADR-0053; this
  ADR changes the local reference, not the transport.

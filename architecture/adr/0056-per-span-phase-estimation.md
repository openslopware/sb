# ADR-0056: Per-span phase estimation emits candidate grids instead of one carried argmax

- Status: accepted (implemented 2027-01-02 as PR #29, a breaking change;
  follow-ups PR #33 consumption rule and PR #34 gate semantics merged same day;
  user approved the merges — see the amendment section below)
- Date: 2027-01-02
- Builds on: ADR-0012 (tempo facet), ADR-0017 (tempo map), ADR-0034 (beat grids
  from the detection function), ADR-0054 (fitted phase signal — the global
  consensus that would choose among candidates; its 2027-01-02 amendment
  deferred the analyzer-side work to this ADR), ADR-0053 (player sync —
  consumes the phase reference)
- Supersedes: nothing

## Context

The tempo analyzer (sb-analyzer-tempo) streams mono 44.1 kHz PCM into a
complex-domain onset detection function that emits one value per 512 input
samples (onset.rs:19; the analysis frame is 1024 samples, onset.rs:17): 86.13
detection values per second, one detection sample = 11.61 ms. ADR-0034 measured
grid beats within 10 ms worst case on synthetic click tracks — a resolution
floor of about half a detection sample.

Spans are fixed-time windows, not beat-aligned. The detection function is cut
into WINDOW=512-value windows (5.95 s, period.rs:17) every WINDOW_HOP=128
values (1.486 s, period.rs:19) — a fixed lattice with 75% overlap (windows(),
period.rs:62-66) — and tempo_map emits one Reading per window whose span starts
at that fixed 128-value cadence after the first (lib.rs:251-284, span start at
lib.rs:274-278). At 93.96 BPM the beat period is ≈55.0 detection samples, so a
span covers 2.33 beats and the lattice advances 18/55 ≈ 0.327 beats per span;
gcd(18,55)=1, so the lattice cycles through every beat alignment over 55 spans.

Each span's phase is a window-local argmax. beat::extract (beat.rs:37-76)
scores a candidate phase by the summed thresholded onset energy at the grid
points inside the window — grid points at absolute positions phase + k·period
compared against the window's absolute bounds (phase_score, beat.rs:80-100,
esp. :86-98) — and keeps the best (best_phase, beat.rs:103). No snapping code
exists; subdivision snapping is emergent: when onset energy lives at the tatum
(1/6 beat), the score landscape has ~6 near-equal local maxima per beat, and
the fixed non-beat-aligned lattice cycles which one wins window-to-window.

Finding 1b (issue-1 analyzer-side investigation, track m09339 "Supersolid
State"): 132 spans, all rated 93.96 BPM; the 16 reported phase jumps are exact
multiples of 1/6 beat (+1/6, +3/6, −2/6); an M=6 metrical-level fit reaches
coverage 1.000 with 1.5 ms spread — every vote lies on ONE steady 1/6-beat
grid. User listening: the beat is steady through all 16 jump points. The
analyzer is wrong; the music is steady. ADR-0054's metrical-level retry already
rescues this track's sync reference fit-side; the per-span grids themselves
(the waveform's top ruler, the chained fallback) still jump.

The continuity carry is the other half of the mechanism. extract keeps the
previous window's phase when it scores within HYSTERESIS=0.10 (beat.rs:15) of
the window's own best — but wrapped via previous.rem_euclid(period) into each
window's OWN refined period (beat.rs:50-60, wrap at :52). The carry's purpose
is right (ADR-0034: independent per-window argmax flipped between near-equal
on-beat and off-beat phases on 12 of 39 usable files); its mechanism was tuned
for half-beat rivals, not 1/6-beat rivals.

Finding 1c (track m06267 "Scatterbrain"): global inlier spread 17 ms against
the pre-PR-#20 13.95 ms gate, while per-~32 s segments spread only 3-13 ms.
Mechanism, verified in the code: each span refines its period independently
from its own 5.95 s window (lib.rs:266 → period.rs:146) — ~4 autocorrelation
multiples per window resolve the period to only ~¼ sample, and adjacent windows
share 75% of their data, so the refines are correlated but not equal: pure
noise amplification. The grid anchor is absolute — phase ∈ [0, period) at track
start, extended k ≈ 452 beats to the vote's position (beat.rs:86-98 and :69-71)
— so a vote at phase + k·period has sensitivity d(vote)/d(period) = k. The
window's own argmax compensates its own period error (it re-fits the phase
against its own period inside the window), but the continuity carry does not:
wrapping the previous phase into the new period injects ~k·Δε whenever the
refined period changes between adjacent spans (Δε ≈ 0.002-0.005 samples → 1-2
samples ≈ 12-23 ms at k ≈ 452). The 10% hysteresis is far too loose at the
1-sample scale, so the injected error persists: regional phase structure,
carry-holds punctuated by re-anchors. After PR #20 (merged; the spread gate
recalibrated to the analyzer's noise floor) this track fits globally at M=2 —
the fit side compensated again; the votes still carry the regional error.

The pattern: twice the fit side has compensated for analyzer-side phase noise
(ADR-0054's metrical-level retries; PR #20's gate recalibration, both on
master). The analyzer keeps emitting a single over-confident per-span phase
where the evidence is multimodal (1b) or refinement-noisy with a
non-compensating carry (1c). This ADR proposes the analyzer-side fix. Not in
scope here: fit-side gates (fixed in PR #20) and vote confidence floors
(separate ADR-0057).

## Decision

Proposed, not yet decided. Implementation is gated on user review of this ADR
(user decision 2027-01-02: ADRs first, implementation after review); a spike
validates the direction before acceptance, per the ADR-0054 proposal pattern.

**Recommended direction: per-span phase estimation emits the top-N candidate
grids per span instead of a single carried argmax, and continuity comes from
the global fit's consensus instead of the local greedy carry.**

- beat::extract returns, per span, the local maxima of the phase-score
  landscape within a score band of the window's best (the band subsumes
  today's HYSTERESIS), each with its score — not one phase chosen by
  argmax-plus-carry. The greedy carry is dropped as a decider (the previous
  grid may still be emitted as one candidate among the set).
- Consumers: the ADR-0054 fit takes the candidates as votes (weighted by score
  × confidence) and its existing metrical-level search chooses the level and
  the consistent mode globally; the chained per-span fallback (ADR-0053) and
  the top-ruler display (ADR-0034) consume a defined rule over the candidate
  set (design question for the spike — e.g. best-scoring candidate, or the
  fit-derived grid when the gate passes).

Reasons:

1. Finding 1b is the symptom of forcing a single estimate out of a genuinely
   multimodal landscape. With onset energy at the tatum, no window-local
   argmax can identify the beat phase; the fixed lattice then chooses
   arbitrarily per window. Emitting the candidates makes the ambiguity
   explicit and lets the global fit — which already searches metrical levels
   and already fits this exact track at M=6 with coverage 1.000 — choose
   deterministically at track scale instead of the lattice choosing
   arbitrarily at window scale.
2. Finding 1c's injector is the carry. The window's own argmax already
   compensates its own period error, so own-argmax votes are locally accurate;
   the carry is the component that fails to compensate and injects ~k·Δε.
   Dropping the greedy carry removes the injection, and the global consensus
   replaces the carry's anti-flip role (ADR-0034's half-beat jumps) at track
   scale — the direction ADR-0054 already established ("continuity is not
   accuracy"; the global fit is preferred over the chained per-span map).
3. It aligns the analyzer with fit machinery that already exists instead of
   adding a third compensating layer on top of the retries and the
   recalibrated gate.

Candidate directions, ranked (full reasoning in Alternatives considered):
(1) multi-modal top-N with global consensus — recommended; (2) absolute-time
continuity carry + hysteresis re-tune for subdivision rivals, combined with
period refined once per Viterbi state run — the minimal-blast-radius repair,
fallback if the spike shows it suffices; (3) period refined once per Viterbi
state run alone; (4) window-relative grid anchor; (5) beat-aligned analysis
windows; (6) longer context than one window for phase scoring.

## Consequences

- Any analyzer change requires an analyzer provider version bump (the VERSION
  constant, currently "5", lib.rs:38) and a full library re-index: every
  stored tempo facet is recomputed.
- Anticipated crate span at implementation: sb-analyzer-tempo (candidate
  emission) + sb-core (the TempoSpan/BeatPhase vote model and the ADR-0054 fit
  consuming candidates) + sb-app/frontend consumption of the candidate set —
  coordinator sign-off required per the crate-ownership rule. This PR is docs
  only (crate span: none).
- Interaction with ADR-0054 and PR #20 (both on master): the metrical-level
  retries and the recalibrated spread gate keep working unchanged on the new
  votes; if vote noise drops, some retries may become unnecessary and the
  gate's noise-floor calibration may be revisited — but no fit-side change is
  proposed here.
- Regression risk to close in the spike: the chained fallback and the
  top-ruler display currently consume one grid per span; their consumption
  rule over a candidate set must be defined, or gate-failing tracks regress to
  argmax flipping.
- The LikeC4 mirror (view file, model.c4) lands at acceptance, per the
  ADR-0054/0055 precedent; this proposal is the .md file only.
- Not in scope: fit-side gates (fixed in PR #20); vote confidence floors
  (separate ADR-0057).

## Exploration scope (spike before acceptance)

- Emit top-N candidates from beat::extract on the two finding tracks (m09339,
  m06267) and measure: the global fit's chosen level and grid steadiness;
  residual per-span flip rate; vote count and fit cost (ADR-0054 measured
  ~53 ms worst case per track with retries; N votes per span multiply the
  input).
- Implement the ranked-2 alternative (absolute-time carry + hysteresis
  re-tune + period once per state run) on the same tracks and compare residual
  error and flip rate against the recommended direction; recommend acceptance
  of whichever the measurements support.
- Define the fallback/display consumption rule for candidate sets.
- Listening validation on the finding tracks — user ears are the acceptance
  instrument for finding 1b.

## Alternatives considered

- **Absolute-time continuity carry + hysteresis re-tune for subdivision
  rivals** (ranked 2, with the state-run refinement below): carry the previous
  grid forward in absolute time — advance it by the elapsed spans at the
  previous period, then wrap into the new period — instead of the bare
  previous.rem_euclid(period) (beat.rs:52), and re-tune HYSTERESIS (beat.rs:15)
  for 1/6-beat rivals. Repairs finding 1c's injector exactly and is local to
  beat.rs, but only mitigates 1b: when subdivision rivals differ by more than
  the band the argmax still flips, and a wider band holds stale grids through
  genuine section changes (the re-anchor behavior ADR-0034 documents as
  correct). Fallback if the spike shows the combination suffices.
- **Period refined once per Viterbi state run** (viterbi.rs decode):
  per-window refinement over 75%-overlapping windows is noise amplification
  (~4 autocorrelation multiples per window → ~¼-sample noise, period.rs:146);
  refining once per decoded state run over the run's whole extent removes Δε
  between adjacent spans (killing the k·Δε injection within runs) and improves
  resolution (more multiples). A strong complement to the carry repair; alone
  it does nothing for 1b and leaves the carry's wrap math wrong at genuine
  tempo changes.
- **Window-relative grid anchor**: define the phase relative to the window
  start instead of absolute track time, capping the period-error sensitivity at
  the ~9 beats inside a window instead of k ≈ 452. The same repair as the
  absolute-time carry, stated at the anchor instead of the carry; changes
  Grid.offset semantics and every consumer's frame math.
- **Beat-aligned analysis windows**: cut the windows on the decoded beat grid
  so each holds a whole number of beats and the lattice advances by whole
  beats — the same subdivision then wins every window, removing 1b's cycling
  at the root. Set aside for now: circular dependency (the windows feed the
  Viterbi decode that knows the beat), requiring a two-pass restructure of
  lib.rs estimate(); revisit if candidate emission proves insufficient.
- **Longer context than one window for phase scoring**: score phases over
  several windows so accent patterns average out and one mode wins
  consistently. Mitigates 1b but blurs genuine section changes inside the
  context, and cannot resolve the tatum-level ambiguity by itself: a
  beat-level grid explains only 1/6 of tatum onset energy, so which
  subdivision is "the beat" is not decidable from energy alone at any context
  length.

## Amendment 2027-01-02 — accepted and implemented (PR #29 + follow-ups #33/#34)

Implemented as one atomic breaking change (PR #29, head d75437d after a
semantic rebase onto the merged two-pass vote floor of PR #31): `TempoSpan`
gains `candidates: Vec<BeatPhase>` (top-N = 6, score band 0.10 relative,
refined deduplicated local maxima; `beat` stays the primary = candidates[0]);
the greedy continuity carry is removed entirely; the ADR-0054 fit votes with
one `FitVote` per candidate so the existing machinery chooses level and mode
globally; sb-index stores a format-tagged variable-length tempo-map blob (no
schema bump — rows are provider-version-keyed and the format byte rejects old
blobs loudly); analyzer provider VERSION "5" → "6". Crate span at
implementation: sb-analyzer-tempo, sb-core, sb-index, sb-app, sb-egui,
samplebrowser (mechanical in the last three) — wider than the anticipated span
in Consequences, flagged in the PR.

Exploration-scope outcomes vs this ADR's spike list:
- Top-N emission measured on the finding tracks: Supersolid State (m09339)
  fits at M=6 with coverage 0.996 with explicit candidates; 8 unit tests pin
  both listening-validated mechanisms (tatum rotating accents; half-beat
  rivals). The ranked-2 alternative (absolute-time carry + hysteresis re-tune
  + state-run refinement) was NOT implemented for comparison — the user gave
  the implementation go directly (2027-01-02); recorded here as not done.
- Fallback/display consumption rule: DEFINED and implemented — user chose
  mockup B (+ optional C overlay) after ASCII mockup iteration: the top ruler
  draws the fit-derived grid when the gate passes (per-span primaries hidden,
  deviating primaries > TAU drawn as dimmed hollow markers), falls back to the
  best-scoring candidate when no fit exists; sync reference unchanged (fit
  when the gate passes); chained fallback keeps the best-scoring candidate.
  Implemented in PR #33. The top/bottom ruler duplication call (both drawn)
  was flagged in PR #33 for user review.
- Listening validation on the finding tracks: round 1 (14 of 27 checklist
  tracks) ran pre-v6 and motivated this ADR plus ADR-0058; v6 listening
  validation remains pending post-re-index (Dance And Play / ASURA / Sounds
  grid shapes under the new gates are the flagged ears-check).

Follow-ups landed same day: PR #34 (O7 gate semantics — bounded per-span
weights, span-level winning-mode coverage, piecewise-path protection,
span-aware vote cap) fixed both measured regressions (Dance And Play m00169
reject→FIT trim 0.20 cov 0.8026; ASURA m00443 reject→FIT direct cov 0.7213,
flagged likely false positive → ADR-0058 direction D) and improved Sounds
m00080 6→2 segments; 11/11 validation tracks FIT after vs 9/11 before, no
previously-FIT track regressed. PR #33 implemented the consumption rule above.

Open after this acceptance: FIT_MIN_COVERAGE 0.6 was calibrated vote-level
(PR #20) and span-level coverage runs systematically higher on multi-candidate
maps — corpus recalibration open; the piecewise short-circuit floor
(FIT_PIECE_BEST_SHARE_FLOOR = 0.5) measured inert on the 11-track set
(keep/retune/drop open); full 16,107-track corpus validation only possible
post-re-index; ADR-0058 implementation thread (trim full-range distribution,
unchained piecewise_stats origin defect, phase-concentration low-pulse gate
for the ASURA-class false positive PR #34 readmits); the full re-index
itself (user decision: after the follow-ups — they have now landed).

LikeC4 mirror: the proposal added no model.c4 elements (verified: no ADR-0056
metadata in model.c4), so there is nothing to flip at acceptance; noted here
per the mirror rule.

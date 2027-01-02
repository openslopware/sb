# ADR-0058: Fit rescue semantics — gate statistics must describe the returned grid

- Status: proposed
- Date: 2027-01-02
- Builds on: ADR-0054 (fitted phase signal — the fit whose retry mechanisms this
  ADR examines; its 2027-01-02 amendments introduced the metrical-level and
  intro/outro-trim retries, the beat-level reference derivation, the piecewise
  fit, and the issue-1 gate calibration), ADR-0056 (per-span phase estimation —
  proposed; the root cause of mechanism C below), ADR-0057 (confident-vote
  coverage — proposed; interacts with mechanism D), ADR-0053 (player sync —
  consumes whatever reference the map provides), ADR-0034 (beat grids)
- Supersedes: nothing; would amend ADR-0054 by status-note amendment only if
  accepted (bodies unchanged)

## Context

The fitted phase signal (ADR-0054) gates a track's sync reference and bottom
ruler on statistics of the fit that produced it, then returns a grid that is
not always the grid that was measured. On gate failure the fit retries, in
order: metrical levels (`FIT_LEVEL_RATIOS`, sb-core `analysis.rs:584-597`,
the search center scaled by the ratio), intro/outro trims (`FIT_TRIMS`,
`analysis.rs:601` = 5, 10, 15, 20, 25% per end), and finally a piecewise fit
(`fit_piecewise`, `analysis.rs:1059`). Listening round 1 (2027-01-02, post-PR-#20
rescan sample) showed the gate statistics do not predict musical correctness:
Full Circle was judged OFF at coverage 0.999 / min-quarter 0.996, Opus 4 was
judged ON at min-quarter 0.505, and ASURA "Back to Earth" — an ambient track
with no beats at all, verdict N/A — was accepted at coverage 0.662. This ADR
names the four fit-side mechanisms behind that gap (A-D), verified against the
code and re-measured on the stored tempo maps of the evidence tracks
(sb-core @ 0efd82c, maps from the 16,107-track corpus scan), and proposes
direction rankings for each. Implementation and corpus validation are gated on
user review of this ADR (user decision 2027-01-02: ADRs first).

The unifying defect behind A-C: **the gate statistics describe the fit that
produced the grid, not the returned grid the user sees** (stated as intended
behavior in `fit_phase_signal`'s doc comment, `analysis.rs:1145-1146`, and in
ADR-0054's 2027-01-02 amendment). Direct fits are unaffected — their measured
grid is the returned grid (control: Opus 4 flac m00944, direct fit, gate
coverage 1.000, votes vs returned grid 1.000). Every rescue path diverges:

| Track (map id) | Path | Gate stats (as returned) | Votes vs the returned grid | Round-1 verdict |
|---|---|---|---|---|
| Full Circle (m09336) | level ratio=4 (fit 346.00, returned 86.49 BPM) | cov 0.999, minq 0.996, spread 0.006 | inlier share **0.43**; bucket mean phases wander 0.58→0.82→0.85→0.97→0.00→0.29→0.86→0.13→0.67→0.99, per-bucket inlier 0.05-0.99 | OFF (beginning) |
| mature raver (m00240) | level ratio=3 (fit 317.19, returned 105.47) | cov 0.911, minq 0.793 | share **0.20**; inlier ~0 in 6 of 10 time buckets, phases scattered | OFF |
| 4mat Montreux (m00341) | level ratio=2 (fit 249.99, returned 125.04) | cov 1.000, minq 1.000 | share **0.63**; first five buckets inlier 0.000 at mean phase ~0.42-0.44 (offbeat), second half 0.92-1.00 | ON |
| 16 VOLT Imitation (m00026) | trim 0.25 | cov 0.919, minq 0.680, spread 0.027 (bound 0.03) | share **0.46**; outer ~25% at both ends inlier 0.000 (mean phase 0.12-0.29), middle 89-207s inlier 1.000 | OFF |
| Hikari (m01126) | trim 0.20 | cov 0.869, minq 0.709 | share **0.67**; earliest bucket inlier 0.000 at mean phase exactly 0.500 (offbeat intro) | ON |
| Dance And Play (m00169) | piecewise, 5 segments | cov 0.678, minq 0.507 | share **0.56**; chains seg2 −0.4596 (42.4s) → seg3 +0.0069 (90.2s); bucket mean phases alternate 0.97/0.55/0.04/0.01/0.003/0.54/1.00/0.99/0.46/0.95 while all 205 spans rate one tempo (median 122.47 BPM) | MIXED (ON < 1:30, then grid offset by 1/2 beat) |
| ASURA Back to Earth (m00443) | piecewise, 6 segments | cov 0.662, minq 0.603 | share **0.095**; 85 of 159 spans vote, mean vote weight 0.106 (pulsed tracks measure 0.23-0.45); chains +0.22/−0.86/−1.58/+1.36/+0.30; span bpms bimodal (~80 at 1.0× median, ~50 at 0.63-0.88×) | N/A (ambient, no beats) |
| Opus 4 (m00963) | trim 0.15 | cov 0.821, minq 0.505 | share **0.75**; mean vote weight 0.026 | ON |

Two derived findings shape the directions below:

1. **The votes' inlier share against the returned grid orders the round-1
   verdicts; the gate statistics do not.** In this sample: 0.75 / 0.67 / 0.63
   ON, 0.56 MIXED, 0.46 / 0.43 / 0.20 OFF, 0.095 N/A — while gate coverage
   ranks a 0.999 OFF above a 0.821 ON and passes a 0.662 N/A. n=8, indicative
   not proof; and for level rescues the share is structurally depressed (votes
   at the other tatum phases of an M-fold are legitimately off the beat-level
   grid), so any threshold must be metrical-level-aware (direction A).
2. **Mean vote weight does not separate false positives from true positives**:
   ASURA (N/A) measures 0.106, Opus 4 (ON) measures 0.026. A raw
   minimum-weight gate would reject the ON track and keep the N/A one;
   mechanism D must gate on phase concentration against the returned grid, not
   on weight alone.

### Mechanism A — level rescues: stats at the fit level, grid at the beat level

On a metrical-level rescue the fit runs at `bpm_beat * ratio`
(`analysis.rs:1181`) and passes the gate with its own statistics, but the
returned `FittedGrid` takes `period_frames`/`origin_frame`/`bpm` from
`beat_level_reference` (`analysis.rs:1182`, defined at `:848-853`: period from
the median span tempo, origin mode-sought from the votes folded at that
period — the majority fold cluster) while `coverage`/`spread_beats`/
`min_quarter_coverage` are copied from the raw fit at the rescued level
(`analysis.rs:1187-1189`). The stats therefore describe a grid at a different
metrical level than the one returned. Evidence: Full Circle (ratio=4) — votes
scatter across ~4 tatum-phase clusters relative to the returned 86.49 BPM
grid, per-bucket inlier share 0.05-0.99, verdict OFF at gate cov 0.999;
mature raver (ratio=3) — share 0.20, verdict OFF; Montreux (ratio=2) — gate
cov/minq 1.000/1.000 while the entire first half sits at inlier 0.000, mean
phase ~0.43, verdict ON. Even ON tracks have off-grid regions under level
rescues; the stats describe the fit level, not the returned grid.

### Mechanism B — trim rescues: fit and gate see only the trimmed subset

The trim retry filters votes to the middle band
(`analysis.rs:1210-1214`), fits and gates on that subset alone
(`fit_at(&sub, …, true)` at `:1219` — the quarter check runs over the
subset's own range, `fit_at` at `:757`, gate at `:830-832`), and returns
`FittedGrid::from_raw(raw, 1.0, trim)` (`:1220`). `FittedGrid` stores no
applicability range (struct at `:360-386`) and `phase_at` (`:411-421`)
answers for any frame, so the grid applies to the whole track (ADR-0054's
user-confirmed option A extrapolation) while the stats describe only the
trimmed region. Evidence: Imitation (trim 0.25) — zero inliers in the outer
~25% at both ends against the returned grid, inlier 1.000 only in the fitted
middle, spread 0.027 near the 0.03 ceiling (`FIT_MAX_SPREAD_BEATS`,
`analysis.rs:301`), verdict OFF; Hikari (trim 0.2) — earliest bucket mean
phase exactly 0.500 (early votes on the offbeat relative to the returned
grid), verdict ON despite it.

### Mechanism C — piecewise chaining: the chain absorbs half-beat jumps, and the verdict gate cannot see it

`fit_piecewise` recomputes `chain` at every segment boundary with no
constraint on its magnitude (`analysis.rs:1070-1086`, update at `:1077`).
`phase_at` itself is continuous across boundaries by construction — the chain
exactly compensates the origin change — so the returned reference never jumps;
what jumps is the chain value and therefore the votes' phase relative to the
returned grid: in a segment whose chain sits near ±0.5, the returned grid is
continuous but half a beat off that segment's votes. Adjacent chains can
differ by ~half a beat (Dance And Play: seg2 −0.4596 → seg3 +0.0069; ASURA:
+0.22/−0.86/−1.58/+1.36/+0.30). Worse, the verdict gate is blind to this:
`piecewise_stats` measures each vote against its segment's **unchained**
origin (`analysis.rs:1005` — no chain term), so the global verdict gate
(`:1099-1104`) scores the per-segment local fits, not the returned chained
grid (ASURA: gate cov 0.662 vs 0.095 of vote weight actually on the returned
grid). Root cause upstream: per-span phase instability (ADR-0056, proposed) —
all 205 Dance And Play spans rate one tempo while bucket mean phases alternate
between ~0 and ~0.5 throughout the track; the piecewise fit chases the
instability with 5 segments instead of rejecting it (verdict MIXED: ON < 1:30,
then the grid sits half a beat off).

### Mechanism D — low-pulse false positives pass the gates

Vote collection admits one vote per span whose tempo and grid confidences both
reach the 0.1 floor (`TempoSpan::beat_grid`, `analysis.rs:1284-1293`; floor
`hold::MIN_CONFIDENCE = 0.1`, sb-app `hold.rs:8`, passed at the call site,
sb-app `app.rs:1697`), weighted by `span.confidence * beat.confidence`
(`analysis.rs:1160`). Nothing measures whether the votes carry a pulse at all.
ASURA "Back to Earth" (verdict N/A, no beats): only 85 of 159 spans pass the
floor, mean vote weight 0.106 against 0.23-0.45 on pulsed tracks, phase
histogram flat, span bpms bimodal, piecewise chains wild — yet coverage
0.662 / min-quarter 0.603 barely pass and a 6-segment reference is returned.
Per derived finding 2, mean weight alone does not separate this class from
true positives (Opus 4 ON at 0.026), so the gate must use phase concentration
against the returned grid.

## Decision

Proposed, not yet decided — ranked directions with a recommended option each,
validated by a spike before acceptance (the ADR-0054/0055/0057 proposal
pattern). All four are fit-side sb-core changes; no analyzer re-index is
needed (the fit runs on demand from the stored tempo map).

**1. Mechanism A — gate level rescues on statistics measured at the returned
beat level, metrical-level-aware.** Recommended: keep the beat-level reference
derivation (user-confirmed in ADR-0054) but recompute the gate statistics
against the returned grid, accounting for the M-fold cluster structure: the
derived origin's fold cluster must dominate overall and in every time quarter
(e.g. cluster share ≥ max(0.5, 1/M + margin), same cluster per quarter — no
phase wandering), with the fit-level stats kept as diagnostics alongside
`fit_ratio`/`fit_bpm`. Reasons: largest affected population (level rescues are
the dominant rescue path — 3,486 beat-level plus subdivision rescues of the
4,251 global rescues in ADR-0054's corpus), most extreme misrepresentation
(gate 0.999 vs 0.43 on the returned grid), fully fit-side, and reverses no
user-confirmed decision. A naive "recompute coverage at the returned level
with the existing 0.6 threshold" is noted as considered-and-likely-too-strict:
votes at the other tatum phases are legitimately off the beat-level grid, so
the threshold must be cluster-aware (spike must measure per-cluster shares per
quarter on the corpus before any number is chosen).

**2. Mechanism D — a low-pulse gate on phase concentration against the
returned grid, designed together with ADR-0057.** Recommended: reject fits
whose votes show no concentration against the returned grid (flat phase
histogram / returned-grid inlier share near the uniform baseline), calibrated
on the corpus against known pulse-less material (drones, spoken word,
ambient); do not use a raw minimum mean vote weight (derived finding 2:
ASURA 0.106 N/A vs Opus 4 0.026 ON). Reasons: removes an entire class where
any reference is worse than none (a beatless track gets a bottom ruler and
sync reference); smallest code change; evidence clean. Ranked below A only
because the threshold needs corpus calibration and it must be designed with
ADR-0057 (proposed): admitting down-weighted sub-floor votes must not trip the
concentration gate, and the gate must not reject the scarce-vote true
positives ADR-0057 wants to rescue — the two proposals share one spike.

**3. Mechanism B — trim rescues: full-range distribution check on the returned
grid.** Recommended: keep option A extrapolation (the grid still applies to
the whole track) but extend the distribution check to the whole vote range —
the trimmed-out regions must not be zero-inlier against the returned grid
(e.g. every time quarter of the full range keeps a minimum inlier share, as
the global gate already requires of the fitted range). Alternative: bound the
grid's applicability region to the fitted range (store the range in
`FittedGrid`; `phase_at`/`for_each_beat` answer only inside it) — this
reverses the user-confirmed option A extrapolation and needs explicit user
sign-off, which is why B ranks below A and D. Evidence: Imitation OFF with
zero-inlier outer quarters; Hikari ON with an offbeat intro (mean phase
exactly 0.500) — the spike must measure how many currently accepted trim
rescues a full-range check would reject, and listening-validate the boundary
cases.

**4. Mechanism C — piecewise: the verdict gate must measure the returned
chained grid, and chain jumps near ±0.5 beats are ambiguous.** Two fit-side
parts: (i) `piecewise_stats` must include the chain term (measure votes
against the returned chained grid, `analysis.rs:1005` today ignores it) — this
is an instance of the same principle as A and B and can ride with direction 1;
(ii) segment origin selection should prefer continuity with the previous
chain and treat a chain jump near ±0.5 beats as ambiguous (reject the
piecewise verdict or flag it) instead of silently absorbing it. Root cause is
per-span phase instability (ADR-0056, proposed), so part (ii) treats the
symptom and should be sequenced after ADR-0056's direction is decided; part
(i) is independent. Ranked last: smallest affected population (piecewise fits
are the residual rescue path) and root-caused elsewhere. Evidence: Dance And
Play MIXED with a ~0.47 chain delta at the 90.2s boundary; ASURA's wild
chains passing a chain-blind gate at 0.662 against a 0.095 returned-grid
share.

## Consequences

- If accepted: all changes are in sb-core's fit (`analysis.rs`); the fit is
  computed on demand from the stored tempo map, so no analyzer change, no
  provider version bump, no re-index. Crate span: sb-core only (sb-app/sb-egui
  consume `FittedGrid` unchanged unless direction B's bounded-applicability
  alternative is chosen, which would add an applicability range to the
  struct).
- Changing what the gate statistics mean changes documented behavior: the
  `fit_phase_signal` doc comment (`analysis.rs:1145-1146`) and ADR-0054's
  2027-01-02 amendment ("the gate statistics are those of the fit that
  produced the grid") must be amended in the implementation PR (docs describe
  current behavior). Consumers of the stats today: the gate itself (sb-core),
  the sb-app debug log (sb-app `app.rs:1700-1710`), and test fixtures
  (sb-egui `tests.rs:1506-1509`); the frontend draws the grid geometry only
  (sb-egui `frontend.rs:2269-2274`) and displays no coverage/min-quarter
  numbers, so no UI change is required for directions A, C(i), D.
- Corpus re-validation is mandatory before acceptance: before/after scans on
  all 16,107 tracks with the existing scan tooling (stored maps + result
  files from the PR #20 scans), no previously accepted direct fit may change,
  and every newly rejected or newly accepted track on the rescue paths must be
  listening-validated — listening validation stays in the loop (it is what
  surfaced A-D; the gate statistics alone did not predict it).
- Interactions: C(ii) sequences after ADR-0056 (proposed); D shares a spike
  with ADR-0057 (proposed) — the two must not work against each other (sub-floor
  votes vs concentration gate); A and B change what `coverage`/
  `min_quarter_coverage`/`spread_beats` mean on rescue paths, so any consumer
  that starts displaying them later inherits the new semantics.
- If rejected or deferred: the status quo is documented behavior (stats
  describe the fit level), and the round-1 mismatches (OFF at cov 0.999, N/A
  accepted at 0.662) remain possible on rescue paths.

## Exploration scope (spike before acceptance)

- Corpus measurement of returned-grid statistics on every accepted rescue
  path: per-track returned-grid inlier share, per-cluster fold shares (level
  rescues), per-quarter cluster identity, full-range quarter inlier shares
  (trim rescues), chained-grid stats (piecewise) — partitioned by mechanism
  and by round-1 listening verdict where available.
- Whether returned-grid, metrical-level-aware thresholds separate the round-1
  verdicts on a larger listening sample (the n=8 ordering in the Context table
  is indicative, not proof).
- The D gate calibrated against known pulse-less material and against ADR-0057's
  down-weighted sub-floor vote proposal (joint spike).
- How many currently accepted tracks each direction rejects, and listening
  validation of the boundary cases (e.g. Hikari's offbeat intro, Montreux's
  off-grid first half).

## Alternatives considered

- **Status quo: keep fit-level statistics, document them as such.** Rejected as
  sufficient: the stats gate what the user gets, and the round-1 sample shows
  they do not predict musical correctness on any rescue path; documenting the
  gap does not close it. Remains the fallback if the spike shows no
  returned-grid threshold separates the verdicts.
- **Rejecting all rescues (direct fits only).** Rejected: drops library
  acceptance from 74.4% (11,986 of 16,107 after the PR #20 fixes) back to the
  ~41.5% direct-fit rate — the rescues exist because the analyzer's per-span
  readings sit at other metrical levels and the tracks' ends carry weak
  reference; most rescued tracks listen fine.
- **A raw minimum mean vote weight (or weight-sum) gate for D.** Refined by
  evidence, not adopted as stated: ASURA (N/A) measures 0.106 mean weight
  against Opus 4 (ON) at 0.026 — weight alone keeps the false positive and
  rejects the true one. Phase concentration against the returned grid is the
  discriminator the sample supports.
- **Naive returned-level coverage gate for A (existing 0.6 threshold applied
  to the beat-level fold).** Considered and likely too strict: votes at the
  other tatum phases of an M-fold are legitimately off the beat-level grid, so
  the threshold must be cluster-aware; the spike measures the cluster
  structure before any number is chosen.
- **Bounding grid applicability to the fitted range (B alternative).** Deferred
  to explicit user decision: it reverses ADR-0054's user-confirmed option A
  extrapolation (deterministic whole-track reference keeps instances
  comparable); the full-range distribution check is recommended instead.
- **Analyzer-side fixes for C's root cause in this ADR.** Out of scope per the
  user's scope decision: per-span phase estimation is tracked in ADR-0056
  (proposed); this ADR proposes only the fit-side mitigations.

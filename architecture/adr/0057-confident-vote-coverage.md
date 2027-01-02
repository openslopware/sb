# ADR-0057: Confident-vote coverage — giving scarce-vote tracks a fitted reference

- Status: accepted (implemented 2027-01-02 as the two-pass vote collection in
  PR #31; user reviewed the PR and approved the merge — overall precision judged
  good enough, edge cases still problematic; see the amendment section below)
- Date: 2027-01-02
- Builds on: ADR-0054 (fitted phase signal — the fit whose vote collection this
  ADR examines; its 2027-01-02 amendments fixed the fit-side gates and left the
  analyzer-side coverage question open), ADR-0033 (low-confidence tempo estimates
  are cacheable; consumers keep the 0.1 confidence floor), ADR-0034 (beat grids
  and the contrast-to-confidence mapping), ADR-0017 (tempo readings)
- Supersedes: nothing; would amend ADR-0054 by status-note amendment only if
  accepted (bodies unchanged)

## Context

The fitted phase signal (ADR-0054) builds its consensus from **confident votes**:
one vote per span whose tempo confidence *and* beat-grid confidence both reach
the consumer floor of 0.1 (`TempoSpan::beat_grid`, sb-core `analysis.rs:1284`,
gate at `:1286-1287`; the floor is `hold::MIN_CONFIDENCE = 0.1`, sb-app
`hold.rs:8`, passed at the `fit_phase_signal` call site, sb-app `app.rs:1697`).
The confidences being gated are products of analyzer measurements:

- `span.confidence` is the window salience — the max comb output near the
  period, clamped to 0..1 (sb-analyzer-tempo `lib.rs:280`, `window_salience`
  at `:355`).
- `beat.confidence = span.confidence × grid.confidence` (`lib.rs:153`), so the
  product gate is binding: beat confidence can never exceed span confidence.
- `grid.confidence = (contrast − 2)/contrast` when contrast > 2, else hard zero
  (`beat.rs:23` `CONTRAST_FLOOR = 2.0`, mapping at `:62-66`); contrast is the
  chosen phase's score over the mean score of 32 coarse phases (`beat.rs:17`,
  `best_phase` at `:103`).

Corpus measurement on the full 16,107-track library (the analyzer-side open
item of the ADR-0054 issue-1 investigation, recovered exactly from the
subdivision-retry scan: 5,024 still-rejected after retries − 3,455 processable
piecewise rejects): **1,569 tracks — 9.7% of the library, 40.3% of all final
fit rejections — have fewer than 6 confident votes and get no fitted reference
at all.** All 1,569 remain rejected in the final implemented scan; no existing
mechanism rescues any of them. On `None`, sb-app keeps the chained per-span map
and the bottom ruler stays empty (sb-app `app.rs:1697`, fit cached as `None` at
`:1713-1716`).

Who they are (corpus profile): pulse-weak long-form material — orchestral/game/
film score (Skyrim OST 41 of 53 tracks, LOTR 20+15, Mafia II 17, Apocalypse Now
20; the OST keyword is 2.6× overrepresented), classical (Handel 51 of 99),
spoken word/comedy (Paul Panzer 65, Dieder Nuhr 27, Funny van Dannen 21),
ambient/psybient (drones measure phase-score contrast 1.6–2.2, below the
contrast floor, so grid confidence hard-zeroes — `beat.rs:20-23`; ADR-0034) —
plus short cues, loops and ringtones. 37 whole-album runs of ≥ 5 consecutive
track ids (largest 42 tracks) show genre-level collapse. Not live recordings
(1.34% ≈ the 1.27% library baseline), not remixes (underrepresented), not
sample-rate related.

Why the votes are scarce — verified mechanism, not quietness. The pipeline is
scale-invariant end to end: the onset residue gate is relative to frame level
(`onset.rs:149`, `RESIDUE` at `:24`), the adaptive threshold is relative to a
16-value (186 ms) local mean (`period.rs:23-25`, `adaptive_threshold` at `:43`),
and the comb is normalized by per-window variance (`period.rs:104`,
`/:114`). There is no absolute onset-strength threshold anywhere, so quiet
material is not rejected for being quiet; the votes are lost to low
*salience* and low *contrast*, and to span geometry on short files:

- One span per analysis window; windows step by `WINDOW_HOP` = 128 detection
  values (`period.rs:17-19`, `windows` at `:62-66`; one detection value is
  512 samples at the fixed 44.1 kHz mono rate ≈ 11.61 ms, `onset.rs:19`).
  Spans ≈ 0.67·T − 3 for a track of T seconds. A track shorter than ≈ 13.4 s
  cannot emit 6 spans ever; under ≈ 22.3 s it cannot emit 12, so the piecewise
  fit can never split (`FIT_PIECE_MIN_SPLIT_VOTES = 12`, sb-core
  `analysis.rs:866`). The analyzer's only length gate is `MIN_ONSETS`
  (172 values ≈ 2.0 s, `lib.rs:51`, `:191-197`); no minimum span or vote count
  exists anywhere in the analyzer.
- The exact rejection path: `fit_phase_signal` (sb-core `analysis.rs:1149`)
  collects votes (`:1155-1162`) → direct `fit_at` gate (coverage ≥ 0.6
  `FIT_MIN_COVERAGE` `:278`, spread bound, min-quarter ≥ 0.5
  `FIT_MIN_QUARTER_COVERAGE` `:321`; gate at `:830-832`; an empty quarter
  scores 0 at `:821-828`, so fewer than 4 votes guarantees reject) → 12
  metrical-level retries (`FIT_LEVEL_RATIOS`, `:584`) → 5 trim retries
  (`FIT_TRIMS`, `:601`) → `fit_piecewise` (`:1059`) needs ≥ 2 leaves each
  passing with ≥ 6 votes (`FIT_PIECE_MIN_LEAF_VOTES = 6`, `:867`, leaf fail at
  `:910`, split guard at `:947`, verdict at `:1066-1067`). There is no explicit
  ≥ 6-votes constant for the global fit; the effective minimum emerges from the
  leaf minimum, the 2-leaf requirement, and the quarter check.

Two structural facts shape the fix space. First, the metrical-level angle must
be checked before any threshold is touched: the analyzer's candidate range is
60.1–234.9 BPM (`period.rs:9-11`), but the fit already retries 12 metrical
levels including 0.5 and 2.0 (`analysis.rs:584-597`), so a pulse outside the
analyzer range can still be fit *if votes exist at a related level* — the open
question is whether these tracks have any votes at any level and any floor.
Second, sub-0.1 span and grid data is already stored: ADR-0033 made
low-confidence estimates cacheable with their full tempo map, and the analyzer
attaches a beat grid to every reading regardless of confidence
(`lib.rs:235`, `tempo_map` at `:248`). The 0.1 floor is applied only at vote
collection — a consumer-side filter, not an analyzer measurement.

Not in scope: per-span phase-estimation artifacts (tracked separately as
ADR-0056) and the fit-side gates (calibrated in PR #20, ADR-0054 amendment
2027-01-02).

## Decision

Proposed, not yet decided — direction with a recommended option, validated by a
spike before acceptance (the ADR-0054/0055 proposal pattern).

**Step 1 — diagnose before touching thresholds (no behavior change).** On the
1,569 tracks, measure vote availability at every confidence floor and every
metrical level: how many have sub-0.1 votes at all, how many have votes only at
non-1.0 metrical ratios, how many have hard-zero grid confidence (contrast at or
below the floor), and how many simply have too few spans. This partitions the
population by which mechanism can possibly rescue it, and prevents fixing the
wrong gate.

**Step 2 — recommended option: a consumer-side vote floor for the fit, with
down-weighted sub-floor votes.** Let `fit_phase_signal` collect votes below the
0.1 marker floor — a call-site change to vote collection (sb-core
`analysis.rs:1155-1162` / the `min_confidence` argument at the sb-app
`app.rs:1697` call site), not an analyzer change — with sub-floor votes
admitted at down-weighted weight. Markers, hold loops, and sync keep the
ADR-0033 0.1 floor unchanged; only the fit's vote collection moves. Reasons:

1. **No re-index.** The fit is computed on demand from the cached tempo map
   (sb-app `app.rs:1670-1716`), and the sub-0.1 span and grid data is already
   stored (ADR-0033). Analyzer-side options all require a provider version bump
   (sb-analyzer-tempo `lib.rs:38` `VERSION`, currently "5") plus a full
   re-index of the library.
2. **Largest reachable population per unit of risk.** The dominant
   sub-population (orchestral, film, classical, spoken word) has abundant spans
   with low-but-nonzero confidence; the binding product gate
   (`beat.confidence = span.confidence × grid.confidence`) is what zeroes their
   votes. Down-weighted sub-floor votes can tip exactly the near-miss verdicts
   these tracks fail — the min-quarter check (an empty quarter scores 0) and
   the piecewise leaf minimum — while the weighted coverage gate
   (≥ 0.6) still requires the confident votes to dominate the consensus.
3. **Contained blast radius.** The 0.1 floor is a parameter, not a constant in
   the analyzer; scoping the lower floor to vote collection leaves every other
   consumer (markers, hold, sync, frontend display) bit-identical.
4. **Reversible and corpus-gated.** The spike validates on all 16,107 tracks
   with before/after scans (the ADR-0054 amendment precedent): no previously
   accepted fit may change or regress, and the false-fit rate on the rescued
   population must be listened to before acceptance.

The recommendation explicitly does **not** claim to reach every sub-population:
tracks whose grid confidence hard-zeroes (drones, contrast ≤ 2) have no vote at
any floor and need the analyzer-side contrast remap (Alternative 1); tracks
with too few spans need short-file geometry (Alternatives 2-3). Those are
follow-up ADR candidates if Step 1 shows the populations are worth the
re-index cost.

## Consequences

If accepted:

- **Consumer-side change: no re-index, but touches the ADR-0033 floor's
  shared surface.** The 0.1 floor is shared by markers, hold loops, and sync;
  the change must be scoped to `fit_phase_signal` vote collection only, with
  the other consumers' call sites unchanged. ADR-0033 may need a status-note
  amendment recording that the fit consumes sub-floor votes at down-weighted
  weight while display and hold consumers keep the floor.
- **Any analyzer-side follow-up (contrast remap, window geometry, sub-window
  estimates) requires a provider version bump** (sb-analyzer-tempo `lib.rs:38`
  `VERSION`) **plus a full re-index** — ADR-0012 provider versioning, ADR-0033
  precedent (version 4 → 5 shipped exactly such a bump). `WINDOW`/`WINDOW_HOP`
  are shared with the realtime estimator (`period.rs:15-19`), so changing them
  moves live tempo reading too; a short-file-specific geometry would diverge
  the offline and realtime paths.
- **Corpus validation is mandatory** before acceptance: before/after scans on
  all 16,107 tracks; no previously accepted fit changes; rescued tracks
  listening-validated (the ADR-0054 acceptance pattern).
- **Open observation, not part of this decision:** vote weights double-count
  salience — `weight = span.confidence × beat.confidence` (sb-core
  `analysis.rs:1160`) with `beat.confidence = salience × grid.confidence`
  (`lib.rs:153`) and `span.confidence = salience` (`lib.rs:159`), so weight =
  salience² × grid.confidence. Whether the square is intended deserves its own
  decision; it interacts with any down-weighting scheme chosen here and should
  be settled in the same spike.
- If accepted, amends ADR-0054 by status-note amendment (bodies unchanged);
  the LikeC4 mirror (view file, `model.c4`) lands at acceptance, per the
  ADR-0054/0055 precedent.

## Exploration scope (spike before acceptance)

- Step 1 partition of the 1,569: votes at any floor × any metrical level ×
  hard-zero grid confidence × span-count geometry.
- Whether down-weighted sub-floor votes rescue near-miss verdicts without
  admitting noise fits (false-fit rate on known pulse-less material:
  drones, spoken word, silence-padded tracks).
- The weight double-count observation (salience²): measure its effect on
  rescued vs rejected verdicts before choosing the down-weighting curve.
- Whether any previously accepted track's fit changes (must be zero).

## Alternatives considered

- **Soften `CONTRAST_FLOOR` or remap contrast → confidence for low-contrast
  material** (analyzer-side, `beat.rs:23`, `:62-66`): the only option that
  reaches the hard-zero drone population, but it changes ADR-0034's accepted
  mapping, requires a provider version bump plus full re-index, and risks
  readmitting the garbage grids the floor exists to exclude (ADR-0034: contrast
  below 3 separates meaningful grids from noise). Deferred as a follow-up ADR
  candidate, not rejected.
- **Shorter window/hop for short files** (analyzer-side, `period.rs:17-19`):
  reaches the short-cue subset only; `WINDOW`/`WINDOW_HOP` are shared with the
  realtime estimator (`live.rs`), so either the live path changes too or the
  offline and realtime geometries diverge. Requires re-index. Deferred.
- **Sub-window phase estimates for short files** (analyzer-side): estimates
  below the current one-detection-sample step (~11.61 ms) against a measured
  ~10 ms accuracy floor (ADR-0054 amendment 2027-01-02) — precision likely
  insufficient to matter. Requires re-index. Deferred.
- **Loosening the fit-side gates** (coverage, min-quarter, leaf minimum):
  rejected — the gates were just calibrated to the analyzer's noise floor in
  PR #20 (ADR-0054 amendment 2027-01-02); the problem is vote scarcity, not
  gate strictness, and loosening reads noise in as reference.
- **Lowering the 0.1 floor for all consumers** (markers, hold, sync too):
  rejected — ADR-0033's floor exists because sub-0.1 values are unreliable for
  display and hold decisions; the fit has its own gates and is the only
  consumer that can safely reason about down-weighted evidence.
- **Accepting the 9.7% as out of scope**: rejected — the bottom ruler and sync
  reference stay empty for a tenth of the library, concentrated in whole
  genres and whole albums (37 runs of ≥ 5 consecutive ids), which users
  experience as the feature being broken for those albums.

## Amendment 2027-01-02 — accepted and implemented (PR #31)

Implemented as a two-pass  (sb-core , sb-app call
site): the confident pass is bit-identical to the pre-amendment behavior; only
when it fails does a rescue pass re-run the same retry chain admitting sub-floor
votes at down-weighted weight (full weight × beat.confidence / 0.1 — linear below
the floor, continuous at it, vanishing at hard zero; hard-zero grids never vote).
Markers, hold and sync keep the 0.1 floor (ADR-0033 unchanged for those
consumers).

Corpus validation (all 16,107 tracks; scanner baseline reproducing the
pre-change scan exactly): **0 previously-FIT tracks changed** (all 11,986
bit-identical, verdict + every parameter); **603 tracks gain fits** (238 from
the low-vote population + 365 near-miss tracks with ≥ 6 confident votes).

User review judgment (2027-01-02): overall precision good enough to merge; the
edge cases remain problematic — 169 of the gains sit below 0.7 coverage and some
are high-ratio rescues (r ≥ 5, fit_bpm up to ~1169), all flagged in PR #31's
listening-candidate list for ear validation.

Still open after this acceptance: the diagnostic spike showed only ~142 of the
1,563 low-vote tracks fit at ANY floor × any metrical level — most named
representatives (Skyrim, Handel, Panzer, Nuhr) reject even at floor 0.0, so the
dominant population needs the analyzer-side contrast remap (provider version
bump + full re-index), not a vote floor; 91 tracks are geometry-limited
(< 6 spans) and unreachable by any vote floor. The salience² vote-weight
double-count remains recorded, not fixed.

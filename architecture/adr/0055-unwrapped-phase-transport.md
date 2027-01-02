# ADR-0055: Unwrapped leader-phase transport for ratio-aware sync follow

- Status: proposed (amended 2027-01-02 — exploration spike complete; kept proposed per
  user decision, see the amendment section below)
- Date: 2027-01-02
- Builds on: ADR-0053 (player sync — decision 2's heartbeat beat maps and
  decision 4's phase math), ADR-0054 (fitted phase signal — the phase reference
  the sync math consumes)
- Supersedes: nothing; would amend ADR-0053 decisions 2 and 4 by status-note
  amendment only if accepted (bodies unchanged)

## Context

Double/half-time follow (PR #18, reading (a): the follower picks k ∈ {½, 1, 2})
requires ratio-aware phase math. The literal error form `wrap(own − k·leader)`
is discontinuous at k = ½ because the heartbeat transports beat phase mod 1
(ADR-0053 decision 2): each leader-beat wrap injects a k-beat jump into the
scaled target, so a perfectly locked half-time follow reads a half-beat error
every other leader beat (verified numerically during the PR #18 review). PR #18
therefore ships a parity-safe form — k ≥ 1 keeps `wrap(own − k·leader)`; k < 1
uses `wrap(own/k − leader)·k`, whose integer coefficients are continuous mod 1.
The user signed off on shipping that form (2027-01-02) and captured unwrapped
transport here as the follow-up to explore.

## Decision

Proposed, not yet decided: explore transporting the leader phase **unwrapped** —
an absolute beat count since a shared epoch, or mod-1 phase plus a wrap
counter — instead of mod 1. Then `k·leader` is continuous for any k, the literal
ratio-aware formula works uniformly, and ratios beyond {½, 1, 2} would need no
coefficient special-casing. Direction only; the spike below validates before
any acceptance (the ADR-0054 proposal pattern).

## Consequences

If accepted:

- **Protocol versioning is mandatory.** A mod-1 peer and an unwrapped peer
  cannot interpret each other's phase messages; mixed-version sessions need
  version negotiation with graceful degradation (fall back to mod-1 transport
  and the parity-safe formula). The heartbeat already carries a protocol-version
  field (ADR-0053 decision 2).
- Would amend ADR-0053 decisions 2 (message fields) and 4 (phase math) by
  status-note amendment, bodies unchanged; the LikeC4 mirror (decision view,
  model links/metadata) lands at acceptance, per the ADR-0054 precedent.
- Costs the spike must measure: message size; epoch alignment between instances
  (beat maps currently need no clock synchronization — an absolute beat count
  reintroduces an epoch question); drift of absolute counts over long sessions;
  loop wraps (position jumps) and their effect on an absolute count.

## Exploration scope (spike before acceptance)

- Where wrapping happens today: message fields, receiver extrapolation from the
  phase sample time.
- Numeric end-to-end check that unwrapped transport removes the k = ½
  discontinuity.
- Protocol version negotiation and mixed-version compat design.
- Whether the parity-safe formula stays as the fallback for mod-1 peers.

## Alternatives considered

- **Ship the parity-safe formula and stop** — accepted for now (user sign-off
  2027-01-02); this ADR exists to explore whether unwrapped transport makes the
  special case unnecessary.
- **Unwrapped timestamps instead of beat maps** — rejected in ADR-0053 (needs
  NTP/PTP-grade clock synchronization). Unwrapped *beat phase* is beat counts,
  not clock time, but the epoch-alignment question must still be answered in
  the spike.

## Amendment 2027-01-02 — spike complete; kept proposed (user decision)

The exploration spike ran (two read-only code investigations plus a numeric check
against the exact merged sync formulas). Findings:

- **Core claim confirmed.** With the leader phase transported unwrapped, the
  literal `wrap(own − k·leader)` is continuous for any k — numeric check on a
  perfectly locked follower: constant error at k ∈ {½, 1, 2}, where mod-1
  transport oscillates by a full half-beat every other leader beat at k = ½.
  Ratios beyond {½, 1, 2} would become phase-safe and the k < 1 special case
  deletable — but only if the own phase is also unwrapped on the same epoch
  (`Grid.phase` / `SyncPeer.phase` / `OwnSyncState.phase` are f32 mod 1 today;
  the type change spans sb-core, sb-app, sb-sync).
- **Compat design solved without a version bump.** The 128-byte heartbeat has
  32 reserved bytes (codec.rs 96..128, never read by decode) and 7 free flag
  bits: a dual-field message — mod-1 phase untouched plus an unwrapped count
  (f64) in the reserved bytes marked by a flags bit — is fully backward
  compatible (old receivers ignore the reserved bytes) and broadcast-compatible.
  Separately, decode should return a failure-reason enum: today a version
  mismatch is silent mutual invisibility (codec.rs:96, sb-sync lib.rs:209-211).
- **Wire width.** f32 phase quantizes with magnitude (ulp ≈ 3.9 ms at ~18 h of
  beats, above LOCK_MS within days) — an unwrapped field must be f64 or a
  wrap counter.
- **Blocker — epoch semantics.** No shared epoch exists today; comparability
  comes from both instances computing the same deterministic function of the
  same tempo map. An absolute count needs a session-negotiated epoch
  (re-epoching on re-follow/leader restart; chained follows compound offsets).
  An epoch disagreement of odd D leader beats is a persistent half-beat error
  at k = ½ that sits outside the ±0.25 capture range — the hold saturates and
  never locks.
- **Blocker — seeks and loop wraps.** A seek destroys an absolute count; a loop
  wrap makes it non-monotonic, and k = ½ with an odd loop length (in leader
  beats) re-injects exactly the half-beat discontinuity this ADR exists to
  remove, once per wrap. Implementation would need re-epoch semantics at every
  position jump (the landing-window machinery in sb-app already detects these
  events).

**Decision (user, 2027-01-02): keep this ADR proposed.** The shipped parity-safe
formula works today for {½, 1, 2}; unwrapped transport's remaining benefits are
formula simplicity and future wider ratios, and it does not fully solve k = ½
(loop wraps re-inject the discontinuity unless re-epoching is solved). Revisit
if ratios beyond {½, 1, 2} are ever wanted; acceptance would additionally need
the epoch and re-epoch designs above.

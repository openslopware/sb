# ADR-0053: Player sync — shared tempo and beat phase between instances

- Status: accepted (wording amended at implementation: v1 uses loopback multicast —
  broadcast does not deliver on the Linux loopback; the heartbeat timestamp is the
  phase sample time, not the send time; decision 4's phase is chained across tempo-map
  spans for continuity; loop handling amended — align seeks are loop-bounded and loop
  regions snap to the chained grid while following; decision 7 amended 2027-01 by user
  product decision: unfollow keeps the current tempo-matched rate instead of reverting
  to the rate held at follow time — the ADR-0047 revert pattern is dropped, and the
  tempo pane's stop-tracking keeps the current rate the same way so the two subsystems
  cannot diverge; see ADR-0047's status line; decisions 4 and 5 amended 2027-01-02 by
  user product decision (reading (a)): the tempo match picks the metrical ratio k in
  {1, 1/2, 2} minimizing |leader_bpm·k − track_grid_bpm| — the leader heard at the
  closest of 1:1, half-time and double-time, not forced 1:1 — and match_rate =
  leader_bpm·k ÷ track_grid_bpm is clamped to the port range after the choice (the
  clamp cannot change it: the minimizing k has the candidate rate closest to 1, so it
  is in range whenever any candidate is, and when none is, every candidate clamps to
  the same bound); the phase hold, jump-align and quantized-start scale the leader
  phase by k, the phase error staying continuous mod 1 at k = 1/2 by scaling the own
  phase up by 1/k (integer coefficients) and rescaling to own beats — a deviation from
  the literal wrap(own − k·leader), which sawtooths at every leader wrap when k = 1/2;
  LOCK_MS and the badge error read real-time milliseconds on the matched beat period
  (leader_bpm·k), a basis decision flagged for user review; the same k-choice governs
  the Tap and Ext followers (ADR-0043/0044/0047 status-line amendments of the same
  date))
- Date: 2027-01-01
- View: adr_0053 (`architecture/images/adr/adr_0053.png`)
- Builds on: ADR-0001 (hexagonal core), ADR-0005 (sync core, asynchronous adapters),
  ADR-0017 and ADR-0034 (tempo readings and beat grids), ADR-0040 (manual playback
  rate — the rate/phase math this builds on), ADR-0041 (bindings live in code),
  ADR-0047 (toggleable view panes — layout vocabulary), ADR-0052 (status-bar pill +
  popup pattern)
- Supersedes in part: ADR-0040 decision 5's sync sketch (master-based
  tempo-match plus manual position nudge) and ADR-0043 decision 4's deferral of
  beat-phase sync — status-note amendments to those ADRs landed with this
  acceptance, bodies unchanged

## Context

Any number of instances of the app — two on one machine today, more across a LAN
later — should be able to play to the same beat grid: matching BPM and beat phase,
with each user choosing which player to follow. The topology is one-to-many and
chained: each follower chooses exactly one leader (the relation is pairwise per
follower), any number of followers may subscribe to the same leader, and chains
(A follows B follows C) are allowed. There is no master; all players are equal, and
a leader's behavior never changes because it is followed. ADR-0040 reserved beat
sync as "tempo-match plus position nudge" and ADR-0043 deferred beat-phase sync as
the next iteration; this ADR lands that design.

The design was iterated with the user through a UX mockup (a temporary working
artifact, never committed, per repo rules); the decisions it led to are recorded
here. Three transport questions were settled by explicit user decision during that
iteration: stops never propagate (the handover case), no player is ever
automatically started or paused by sync, and follow-select never changes transport.
Ableton Link was evaluated and set aside (see Alternatives); it may return later as
a second adapter behind the same port.

## Decision

1. **Port and adapter shape.** A new port in `sb-core`, domain vocabulary only — a
   *sync peer* has an id, a name, a tempo, a beat phase, a transport state and a
   follow relation; the port states guarantees, the adapter maps its backend onto
   them (ADR-0001). The adapter runs on its own thread and reports through
   `EventSink` (ADR-0005); port calls return immediately. The core computes phase
   error and nudges through the existing `Player` port (`set_rate`, `seek`,
   `position`) — no contract change expected; any gap goes through
   `docs/contract-requests.md`. Crate span: `sb-core` (port), `sb-app` (follow state
   machine, control loop, ViewModel), and the adapter crate — coordinator sign-off
   required before implementation and stated in the PR description. A future
   Ableton Link adapter implements the same port.

2. **One heartbeat message; state, not events.** Peers broadcast a single message at
   10 Hz over UDP — a multicast group on the loopback interface in v1 (same machine;
   broadcast does not deliver on the Linux loopback, multicast does), the group joined
   on the LAN interface later; the message format is identical, only the destination is
   configuration. Fields: protocol version, peer id, name, follow target, phase sample
   time (monotonic clock, µs — the time the phase was true, preserved across
   re-broadcasts so the receiver extrapolates from the right anchor), beat phase, BPM, output latency, transport state
   (empty / paused / playing / ended). No connections, no acknowledgements, no
   retransmission: a lost packet self-heals on the next heartbeat; a peer is lost
   after three missed heartbeats. **Beat maps, not timestamps**: the receiver maps
   the sender's (time, phase) pair through its own clock, so no clock
   synchronization is needed on one machine or across a LAN; unsynchronized-clock
   drift appears as slow phase error and is corrected continuously by the same
   control loop.

3. **Follow relation.** One-directional, explicit, session-scoped plain app state
   (never Settings, never persisted — mirrors ADR-0052's output selection). Each
   follower chooses exactly one leader; any number of followers may subscribe to the
   same leader (the heartbeat is broadcast, so one-to-many costs nothing), and
   chains (A follows B follows C) are allowed. The leader's behavior never changes
   because it is followed — no master, structurally; the leader never receives
   commands. Cycles are refused (they would set up dueling phase controllers). The
   follower is a passive consumer.

4. **Phase and tempo math.** Effective BPM = source tempo under the playhead × rate;
   beat phase is rate-independent. Per-span beat grids are estimated independently and
   jump at span boundaries (real maps jump at every one — the analyzer emits a span per
   ~2 beats), so the sync phase **chains each span's grid onto the previous one**
   (`TempoMap::sync_phase`): within a span the phase follows that span's grid and local
   tempo, and the chain offset absorbs each boundary jump so the phase is continuous.
   Both instances compute the same deterministic function from the same map. The
   follower computes the wrapped phase error in beats, converts to time via BPM, and
   corrects with a **temporary rate offset** through `set_rate` (proportional, clamped
   to a few percent around the tempo-match rate) — smooth hold, no audible jumps. Join
   and re-entry alignment use a **quantized jump** (seek to phase alignment at the next
   beat boundary); the gradual-converge alternative is recorded below. The sender emits
   *predicted* phase: `position()` refreshes only at process-callback boundaries
   (~256 ms) and is latency-compensated approximately, so raw samples would
   quantize the control signal; prediction interpolates between boundaries with the
   graph clock rate. Phase hold runs only while the leader's transport state is
   *playing* — a frozen phase (paused, ended, lost) is a position, not a time
   reference, and is never chased. Tempo match persists through leader pauses (the
   BPM reading is well-defined without playback).

5. **Transport rules (settled with the user).** Stops never propagate: a leader
   pause or track end leaves the follower playing at the held tempo with phase hold
   suspended — the handover case, where the leader cues the next track while the
   follower carries the floor. The sync system never starts or stops any player, in
   either direction, in any case: transport is fully local on every instance, and
   follow-select never changes transport. What remains on the transport axis in v1:
   the follower's **own play press**, while following and the leader playing,
   performs a **quantized phase-aligned start** — a silent seek while paused so the
   phase aligns at the next beat boundary, then playback starts there (no audible
   discontinuity); while the leader is not playing, the press starts plainly at the
   pre-set tempo-match rate with phase pending. A leader play transition while the
   follower is already playing re-locks phase per decision 4; while the follower is
   paused it stays paused. A follower's local pause keeps the follow (phase hold
   suspends; the own play press re-enters quantized) — a local stop fights nothing,
   unlike a manual rate change while playing, which breaks the follow with a notice
   (explicit intent wins; a rate change fights the controller). Local
   autoplay/play-next are unaffected — local features, not sync actions.

6. **Identity.** Peer id is random per launch; the name defaults to the hostname and
   is editable; rows always show the short id because hostnames collide between
   instances on one machine. Own broadcasts are filtered out of the peer list.

7. **UI.** A status-bar *sync* pill showing the current state opens a popup above
   the bar listing peers as a flat, cursor-driven list — the ADR-0052
   output-selector pattern; popup state is core-owned ViewModel state, and mouse
   must work alongside keyboard. Peer rows show name, short id, effective BPM,
   transport state, and — while the peer plays — the viewer's own phase error to
   them (ms, signed). A *None (free rate)* row unfollows; confirming the followed
   row toggles off. Unfollow reverts the rate to the held rate (the ADR-0047
   auto-apply revert pattern). Next to the recomputed-BPM pill above the rate fader,
   a phase badge shows the live error: status green while locked (|error| ≤ 10 ms),
   hotkey-peach while aligning/drifting/phase-pending, dimmed when lost or paused.
   Load-bearing states: off, aligning, locked, drifting, leader-not-playing
   (follower continues, tempo only), peer-lost, follower-paused (local),
   unavailable (no tempo reading), cycle-refused (transient notice).

8. **Scope exclusions for v1.** No transport propagation (decision 5); no
   bar/downbeat sync (ADR-0034: no downbeat estimator exists; bars are every fourth
   beat); no security discipline beyond version/format checks (loopback only in v1);
   no follow-request message — handing over the reference role is a two-step
   (unfollow, then re-follow the other way; direct reversal is a refused cycle), and
   a single "hand over" action is a v1.1 candidate. Loop-length quantization to the
   grid is the follow-up ADR-0040 already flagged for when sync starts. Ableton Link
   interop is deferred to a future adapter behind the same port.

## Consequences

- Crate span `sb-core` + `sb-app` + adapter crate: coordinator sign-off before
  implementation; no `Player` contract change expected (`set_rate`/`seek`/`position`
  exist).
- Varispeed consequence (ADR-0040): following a tempo shifts pitch; key-lock remains
  reserved. Rate resets per load, like every rate change.
- Loop wraps jump `position()` and therefore phase. While following, loop regions snap
  to the chained beat grid (loop snapping, the ADR-0040 follow-up, now landed) so wraps
  preserve phase, and jump-align / quantized-start seeks are bounded to the active loop
  region so a pause/resume cannot escape the loop. Whole-file loops are not snapped.
- Timing constants must be measured on the deployment filesystem and against the
  callback boundary period (repo playbook); the control loop's time constant stays
  well above the ~256 ms observation quantization.
- Output-latency differences between instances map 1:1 into phase offset; the
  heartbeat carries output latency so the follower can compensate, and both
  instances' latency is measured during implementation.
- A track without a tempo reading cannot compute effective BPM: sync is unavailable
  for it, with a notice rather than silent failure. A leader with no track loaded
  has no BPM reading either — follow is refused ("no track").
- Testing: the injected `Clock` (ADR-0005) makes the control loop deterministic; the
  fake output engine gives headless conformance runs; two or more real instances on
  one machine are the smoke test (one leader, several followers). `make check` green
  before handoff.
- Status-note amendments to ADR-0040 (decision 5) and ADR-0043 (decision 4) landed
  with this acceptance (bodies unchanged); the LikeC4 mirror moved this ADR's
  elements to `#accepted` and `sb-core` gained the port link/metadata, as ADR-0052
  did.
- Bindings are features here, never keys (ADR-0041): toggle-sync-popup (Global),
  popup cursor/confirm/cancel, name-edit — they land in `crates/sb-app/src/keymap.rs`
  and the README key table at implementation.

## Alternatives considered

- **Ableton Link as a dependency** — rejected for v1: Link and its Rust bindings are
  GPL-3.0, incompatible with this repo's MIT/Apache-2.0; and Link's model is one
  session per network with session-global tempo, no peer identities and no subset
  selection, which contradicts the chosen-follower UX. A GPL daemon wrapped behind
  arm's-length IPC was evaluated (generally considered license-safe; one daemon per
  machine preserves clock independence) but adds a process hop and a failure mode.
  Revisit when ecosystem interop is wanted — decision 1 keeps that option open.
- **OSC as the message format** — rejected: OSC timetags presume synchronized
  clocks (the hard problem this design avoids), and OSC adds nothing unless interop
  with OSC-speaking software is wanted.
- **Exchanging timestamps instead of beat maps** — rejected: requires NTP/PTP-grade
  clock synchronization on the LAN; beat maps need none.
- **Master-based sync (ADR-0040's original sketch)** — rejected by the user: all
  players equal, follow chosen per follower.
- **Automatic transport mirroring (starts and/or stops propagating)** — rejected by
  user decision: stops never propagate (handover), and no player is ever
  auto-started or auto-paused; transport stays local.
- **Gradual converge instead of quantized jump on join/re-entry** — recorded as the
  alternative; jump recommended (instant, musical, one expected discontinuity while
  playing; silent when the seek happens paused).
- **A toggleable sync column in the player region instead of the status-bar pill +
  popup** — rejected for consistency with the ADR-0052 output-selector pattern.

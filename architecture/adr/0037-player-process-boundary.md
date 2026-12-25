# ADR-0037: The library queues paths to players that own their GUI, transport and sound

- Status: proposed
- Date: 2026-12-24
- View: adr_0037 (`architecture/images/adr/adr_0037.png`)
- Workflow view: adr_0037_flow (`architecture/images/adr/adr_0037_flow.png`)
- Extends: ADR-0003, ADR-0005, ADR-0009, ADR-0024

## Context

The player should become a separate process: several players can run at once, the library
queues a file into any player the user chooses, and each player is a self-contained instrument
with its own window. Today the player is already close to a process — own worker thread, own
command channel, whole-file decode into memory, cursor-owned sample-exact output (ADR-0009) —
but it lives inside the library process and the library's GUI renders its transport.

Forces: crash isolation and independent windows per player; multi-player setups; no realtime
constraint on the library↔player boundary (metadata is cache-backed and occasionally computed);
no duplicated analysis code between library and player; the boundary should stay simple enough
that a headless preview player needs almost nothing from it.

## Decision

1. **Players are separate OS processes, N instances.** Each player owns its GUI window,
   transport interactions (scrub, hold, loop, seek), decoding and audio output. "Deck" remains
   informal slang for conversation and UI labels; the architecture vocabulary stays **player**.
2. **The library pushes.** The queue message carries only the path. A player has no queue:
   every push means *play now*. Players report their state (free/busy, plus loaded/ended/error)
   so the library can tell free from busy players before pushing.
3. **Audition uses a dedicated headless preview player** (same binary, preview mode). The
   library keeps the cursor/debounce logic and pushes play-now; the preview player needs no
   metadata at all.
4. **Metadata is pulled by the player on need** — request/response over the same channel,
   correlated by request id. The library answers from its index/facet cache first; the player
   falls back to local computation with the same shared pure-Rust analyzer crates when the
   library is unavailable. Autonomy without duplicated code.
5. **The boundary is low-bandwidth and non-realtime.** No shared memory, no per-frame polling;
   transport interactions never cross it — they are player-internal GUI logic.
6. **Concurrent metadata requests** — two candidates to pick when implementation starts:
   (a) per-path coalescing/serialization (identical requests share in-flight work, conflicting
   ones serialize per path); (b) routing through the batch indexer with budgeted preemption
   (highest-priority reschedule of non-indexed items, aborting the current file after a time
   budget, checkpoint/resume per ADR-0031). Blocking was considered and dropped (global
   head-of-line blocking). A follow-up ADR will record the rationale when one is picked.
   Note: option (b) makes player demand visible in the library's index status UI.

## Consequences

- `sb-app` loses its transport state machine (Current/Transport/Media, seek/hold batching,
  scrub fitting); the `Player` port shrinks to queue + status subscription — the name stays
  `Player` per the vocabulary decision.
- `sb-egui` loses waveform/transport rendering; those move into the player's own GUI. The
  library GUI keeps tree/shelves/search/modals, a player picker, and status.
- Player-owned UI state (zoom, pane layout — the ADR-0036 slices) becomes player-side in the
  target architecture; migrating the existing `state.toml` tables is deferred.
- New IPC layer plus player lifecycle (spawn/connect/disconnect/respawn) in the composition
  root. Analysis stays in the library (index, cache, engine); players consume it on need.
- Migration path: the preview player first (strangler fig) — audition is the most separable
  flow.

## Deferred (explicitly not decided here)

Player discovery/spawn UX; invalidation pushes when a file changes on disk after a pull;
crash lifecycle and respawn semantics; audio device ownership with N players; wire format and
request correlation; the exact state enum; stop-message semantics for the preview player; the
metadata serialization choice (follow-up ADR); migration of the ADR-0036 UI-state slices.

## Relationship to existing ADRs

- **ADR-0003** (independent decoding): extended — decoding stays independent; it moves inside
  the player process.
- **ADR-0005** (synchronous core): extended — the library-side proxy keeps fire-and-forget
  calls; the boundary itself is non-realtime.
- **ADR-0007** (provider roles): unchanged — analysis stays in the library; players consume
  facets on need.
- **ADR-0009** (in-memory deck): survives inside the player process (decode-to-memory + cursor).
- **ADR-0014/0015** (zoom): mechanics survive player-internal; persistence becomes player-side
  (migration deferred).
- **ADR-0016/0036** (session/UI state): library-side state unchanged; player-owned UI state
  moves player-side (deferred).
- **ADR-0022/0025** (hold/loop), **ADR-0023/0024** (scrub/playhead): become player-internal
  interactions.

## Alternatives considered

- **Blocking/synchronized metadata requests** — dropped: global head-of-line blocking across
  players; the boundary is not realtime, but one slow file should not stall every player.
- **Shared-memory position/PCM polls across the boundary** — unnecessary once the player owns
  its GUI; no per-frame traffic crosses the boundary at all.
- **Player pulls work from the library** — rejected: the direction is library pushes.
- **"Deck" as architecture vocabulary** — rejected: player is the correct term; deck stays
  informal slang for conversation and UI labels.

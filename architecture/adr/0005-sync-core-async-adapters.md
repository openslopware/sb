# ADR-0005: Synchronous core on the frontend's thread, asynchronous adapters

- Status: accepted
- Date: 2026-12-20
- View: adr_0005 (`architecture/images/adr/adr_0005.png`)

## Context

The core must never stall on slow work, yet should stay deterministic and easy to test. The
adapters do slow I/O: directory listing, decoding, analysis, copying.

## Decision

`sb-app` is a plain synchronous struct driven by the frontend: `dispatch(Input)`,
`tick() -> bool` (drain adapter events, fire timers, read the playback position) and
`view() -> &ViewModel`. Time comes from the injected `Clock` port, so debounce and seeking are
testable with a fake clock.

**Port calls return immediately**, enqueueing the work, with one deliberate exception: the
shelf and settings stores load and save synchronously. Their files are small, and a short pause
on a shelf action is acceptable.

**Adapters report back through an `EventSink`**, a cloneable handle given to each adapter at
construction. `sink.emit(event)` queues the `AdapterEvent` for the core and wakes the frontend
in one call, so an adapter cannot deliver an event without waking anyone. The frontend installs
its wake-up function once it exists; until then, events queue silently. The channel
implementation behind `EventSink` is internal to `sb-core`. Guarantees:
- events from one adapter arrive in emit order; events from different adapters may interleave;
- `emit` never blocks and never fails. The queue is unbounded, so adapters throttle high-rate
  events themselves (for example, export progress at most 20/s);
- dropping an adapter stops its threads; an `emit` after the core is gone is a no-op.

**Redraw is decoupled.** Nothing outside the frontend decides when or how often to redraw. A
wake-up means only "state may have changed, call `tick()`"; `tick()` says whether the view
changed, and `ViewModel.animating` says the view changes continuously (the playhead while
playing). Each frontend picks its own redraw strategy and rate from that.

## Consequences

- No async runtime and no locks in the core; tests are fully deterministic.
- A slow `dispatch` would stall the frontend, so port implementations must return immediately
  (stores excepted). That is part of the contract tests.
- A TUI drives the same API from its own event loop (`tick` on wake-up or a timer, plus input
  events) and redraws at whatever rate a terminal tolerates.
- Adapters can't cause redraws directly, and frontends can't be starved by a missing wake-up.

## Alternatives considered

- **Core on its own thread, snapshot published through ArcSwap** — extra synchronisation and
  less deterministic tests, with no MVP workload that needs it.
- **tokio async core** — adds a runtime for what are a handful of worker threads.
- **Separate channel sender and waker given to adapters** — easy to send without waking, and it
  exposes the channel library in the contract.
- **Asynchronous shelf/settings stores** — extra states and failure paths for writes that take
  milliseconds.

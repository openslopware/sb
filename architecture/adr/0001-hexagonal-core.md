# ADR-0001: UI-agnostic core with ports and adapters

- Status: accepted
- Date: 2026-12-20
- View: adr_0001 (`architecture/images/adr/adr_0001.png`)

## Context

The UI must not be coupled to the file-browsing model or to playback, so that a TUI can sit next
to the GUI. Backends (GStreamer today) must be replaceable the same way. Several agent sessions
must also be able to build components in parallel without editing each other's code.

## Decision

Split the workspace into a contracts crate (`sb-core`), an application core (`sb-app`), one adapter
crate per port, and frontend crates. `sb-core` holds only types and traits: `Input`, `Action`,
`KeyPress`, `ViewModel`, the ports (`Library`, `Player`, `Analysis`, `ShelfStore`,
`SettingsStore`, `Exporter`, `Clock`), the provider roles of ADR-0007, the `AppHandle` trait and
in-memory fakes. Frontends depend on `sb-core` only and exchange `Input` → `AppHandle` →
`ViewModel`. Adapters depend on `sb-core` only (plus designated support crates, ADR-0007). Only
the `samplebrowser` binary knows every crate.

Keymap resolution, seek arithmetic (including scroll-delta → seconds) and modal logic live in
`sb-app`, so every frontend behaves the same. Frontends translate native events into
`KeyPress` (a key plus modifiers, toolkit-neutral), `Input::Text`, or `Action`s that carry
normalised values (a waveform click as a fraction 0..1, a pixel scroll as a fraction of the
waveform width, a wheel notch as line steps).

**Contracts use domain vocabulary only.** Nothing in `sb-core`, `sb-app` or a frontend names a
backend or toolkit concept: no GStreamer states, element names, caps, "EOS" or bus messages, no
egui or terminal key codes, and no backend-shaped strings in data (for example, codec names are
normalised short names). When behaviour matters, the port states it as a guarantee (for example
"seek is sample-accurate and keeps the play state"), and each adapter maps its backend's
mechanisms onto that guarantee. Backend terms appear only inside the adapter crate that uses
the backend, and in descriptions of that crate.

## Consequences

- Each crate can be built and tested in isolation against fakes, which suits parallel agents.
- Replacing a backend (a different player, decoder or frontend) means writing an adapter against
  the stated guarantees; no other crate changes.
- `sb-core` is a hard dependency of everything; changing it after Phase 0 means coordinating
  across sessions, so contracts are frozen before Phase 1 starts.
- A frontend cannot do anything the `ViewModel` does not expose; new UI features start as core
  changes.
- Port docs must spell out guarantees (accuracy, ordering, cancellation, blocking behaviour)
  that a single backend would otherwise define implicitly.

## Alternatives considered

- **Single crate with modules** — no compile-time enforcement of the boundaries, and parallel
  agents would conflict in `Cargo.toml` and `lib.rs`.
- **UI owns state, calls services directly (MVC-ish)** — couples every frontend to playback and
  filesystem details, so a TUI would duplicate logic.

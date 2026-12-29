# ADR-0041: Input bindings are customization, not architecture

- Status: accepted; amended 2026-12-27 and 2026-12-29 (specific key and gesture mentions
  removed from ADR bodies and model labels; `crates/sb-app/src/keymap.rs` and the sb-egui
  frontend are the source of truth for current bindings)
- Date: 2026-12-26
- View: adr_0041 (`architecture/images/adr/adr_0041.png`)
- Builds on: ADR-0010 (user config file), ADR-0023 (vinyl scrubbing), ADR-0025 (hold loops)

## Context

The hotkeys and pointer gestures are being remapped after daily use — vinyl scrubbing became the
default drag gesture, loop-area panning moved to a modifier binding, and more remapping is expected. Treating
each rebinding as an architectural decision (an ADR plus supersession notes on every ADR that
mentioned the old binding) churns the log with provisional choices and implies a stability the
bindings do not have. The bindings are meant to become user settings eventually, and in every
tool users rebind keys without the architecture changing.

## Decision

- **Key and gesture bindings are implementation detail.** They live in the frontend (`sb-egui`)
  and the app keymap, are covered by tests, and are documented for users in the README key table
  and the in-app help. They will become user settings (ADR-0010 config) later.
- **Bindings get no ADRs, no LikeC4 elements and no supersession notes.** Rebinding them is a code
  change, not an architectural decision; the current remapping and future ones touch code, tests
  and the README only.
- **ADRs record mechanisms and contracts** — what a hold loop is, what vinyl scrubbing is, the
  player ports, the state stores — never which key or gesture triggers them.
- Binding descriptions inside older ADRs (ADR-0022…0026, ADR-0030) were removed on
  2026-12-27, and the remaining specific mentions (ADR-0014, ADR-0016, this ADR's context,
  LikeC4 labels) on 2026-12-29; their mechanism and port decisions still stand.

## Consequences

- The README key table and the in-app help are the user-facing reference for bindings and must be
  updated with every remap; tests pin the current defaults.
- When bindings become user settings, the settings schema, defaults and persistence are a
  contract and get an ADR then; the binding values themselves still do not.
- Reviewing a remap means reading the diff and the README, not the ADR log.

## Alternatives considered

- **An ADR per rebinding, superseding the old binding sections** — rejected: provisional choices
  churn the log and read as architecture when users experience them as preferences.
- **Tracking bindings in the LikeC4 model** — rejected for the same reason; the model mirrors
  mechanisms and contracts, and its gesture labels stay mechanism-level.

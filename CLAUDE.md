# samplebrowser

Keyboard-first audio sample browser in Rust. Spec in `docs/mvp-spec.md`, tasks in `docs/tasks.md`,
decisions in `architecture/adr/`.

## Crate ownership

Each Phase 1 task owns exactly one crate directory under `crates/` (see `docs/tasks.md`). Edit only
your own crate. `sb-core`, the root `Cargo.toml`, `Makefile` and other crates belong to the
coordinator.

## Dependency rule

Only the `samplebrowser` binary depends on more than `sb-core`. Every other crate depends on
`sb-core` and external crates only, never on a sibling. Dev-dependencies are excepted, but use
`sb-core`'s `fakes`, `test-signals` and `conformance` features rather than sibling crates.

New external dependencies go into your own crate's `Cargo.toml` with an exact version
(`foo = "=1.2.3"`, not `workspace = true`), noted in your `HANDOFF.md`; T8 folds them into the workspace.

## Contract requests

If an `sb-core` contract is missing or wrong, do not edit `sb-core`. Append an entry to
`docs/contract-requests.md` (crate, what, why) and work around it locally until the coordinator
ships the change.

## Contract vocabulary

`sb-core`, `sb-app` and frontends use domain vocabulary only. No backend or toolkit terms (GStreamer
elements, states, caps, EOS, bus messages, egui types, terminal key codes) appear outside the adapter
crate that uses that backend. Ports state guarantees; adapters map their backend onto them.

## ADR lifecycle

Check an ADR's status before following it; `architecture/adr/` is the source of truth for why.
Statuses: `proposed`, `accepted`, `deprecated`, `superseded by ADR-NNNN`.

- An ADR whose decisions are now known to be wrong is **tombstoned, never silently rewritten**:
  add a warning blockquote at the very top of the file (above the title) — `> **DEPRECATED**` or
  `> **SUPERSEDED by ADR-NNNN**` — with one line on why and a pointer to the replacing ADR, and
  set the Status line to match. The body stays unchanged for history.
- Partial supersession: the tombstone names the superseded sections and states what still stands.
- Mirror the state in the LikeC4 model (`architecture/model.c4`): a tombstoned ADR's elements and
  relationships get `#deprecated`; the replacing ADR's get `#accepted`.
- A tombstoned ADR is history, not guidance: follow the pointer to the replacing ADR.

## Building and the gate

Use your own target dir when sharing the working tree, to avoid cargo lock contention:
`CARGO_TARGET_DIR=target/<task-id> cargo test -p <crate>`.

`make check` (fmt, clippy with `-D warnings` on all targets and features, all tests) must be green
before handing off. `make fix` applies fmt and clippy fixes.

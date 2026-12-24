# ADR-0036: UI state persists through the shared state store on change, not on exit

- Status: accepted
- Date: 2026-12-24
- View: adr_0036 (`architecture/images/adr/adr_0036.png`)
- Extends: ADR-0035, ADR-0016, ADR-0011
- Supersedes: ADR-0011 (`[layout]` in the config file); supersedes in part: ADR-0016 (UI state
  saved by the composition root on exit)

## Context

ADR-0035 implemented the consolidated `StateStore` port for app-owned state with a central
debounced flush; its decision 6 deferred the frontend-owned slices. UI state today still follows
the old policy: `Layout` (pane heights) and `Waveform` (zoom, mode) are sb-egui payloads passed
into `sb_egui::run` via `Options` and returned at exit; `main.rs` then saves `[layout]` to
`config.toml` and `[waveform]` to `state.toml`, only on clean exit and only if changed. A crash
or SIGKILL loses all of it — the save-on-exit policy ADR-0035 replaced for app state.

`[layout]` is additionally app-written machine state (pane sizes from dragging) living in
`config.toml`, the file the user hand-edits — the same smell ADR-0016 used to justify moving
session state out of the config file.

## Decision

1. **`[layout]` moves from `config.toml` to `state.toml`** as a `StateStore` slice; `StateKey`
   gains `Layout` and `Waveform` variants, mapped by the adapter to the `[layout]` and
   `[waveform]` tables. `[waveform]` keeps its table and shape — only the writer changes.
   **No migration:** existing `[layout]` tables in `config.toml` are ignored and preserved
   untouched; users reset their pane sizes once on upgrade (accepted explicitly).
2. **One adapter is shared as `Arc<dyn StateStore>`** between sb-app (`Ports.state_store`
   becomes `Arc`) and `sb_egui::run`, which gains the handle as a parameter. The frontend loads
   the `Layout` and `Waveform` slices at startup through `StateStoreExt` and saves them on every
   change (pane drags, zoom keys, mode toggle); the adapter debounces the disk writes.
   `AppHandle::close()` flushes all pending slices — frontend ones included — because the
   adapter is shared.
3. **Payload types stay in sb-egui** (`Layout`, `Waveform`, `WaveMode`): the port crosses values
   as `toml::Value`, so payloads remain frontend-owned and opaque, and a TUI frontend defines its
   own payloads under the same keys.
4. **`sb_egui::run` stops carrying UI state in and out**: `Options` loses the `layout` and
   `waveform` fields and `run` no longer returns them; `main.rs` loses
   `load_layout`/`save_layout`/`load_waveform`/`save_waveform`.
5. The SIGINT/SIGTERM/SIGHUP clean-quit path remains the final-flush trigger; a crash or SIGKILL
   now loses at most one debounce window of UI state instead of all of it.

## Consequences

- UI state survives crashes up to the debounce window; pane drags and zoom changes reach disk
  within about a second of quiet.
- `[layout]` leaves the user-edited file; settings keys remain app-written in place per
  ADR-0010/ADR-0035, and old `[layout]` tables in existing config files become ignored dead
  weight (preserved by settings saves).
- Blast radius: sb-core (`StateKey` variants), sb-shelves (two new key-to-table mappings),
  sb-app (`Box` → `Arc` in `Ports`), sb-egui (run signature, slice load/save on change, tests
  against `MemStateStore`), samplebrowser (main.rs simplification, shared `Arc` in compose, e2e
  tests). sb-export untouched.
- ADR-0011 is superseded (layout location); ADR-0016 is superseded in part again (UI-state
  persistence path). Tombstones per the ADR lifecycle convention when this ADR is accepted.

## Alternatives considered

- **Keep `[layout]` in `config.toml` with debounced writes through a settings-store side door** —
  muddies the user-edited-file policy (never quarantine, preserve unknown keys) and splits UI
  state across two files again.
- **Fallback-read migration from `config.toml`** — rejected by the user: no migration, a
  one-time pane-size reset is accepted.
- **Route UI state through sb-app as `Input` events** — moves zoom/layout ownership into the
  core, contradicting ADR-0016 ("the zoom stays in sb-egui; a TUI would keep its own") and
  growing the `Input`/`ViewModel` contract.
- **Keep the `run()` in/out contract and save on exit** — retains the save-on-exit policy
  ADR-0035 replaced.

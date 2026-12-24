# ADR-0035: App state moves behind one consolidated store with opaque slices and a debounced flush

- Status: accepted
- Date: 2026-12-24
- View: adr_0035 (`architecture/images/adr/adr_0035.png`)
- Extends: ADR-0004, ADR-0016
- Supersedes in part: ADR-0016 (the save-only-on-clean-close policy for app-owned state)

## Context

`ShelfSet` (`sb-core/src/shelf.rs`) mixes shelf domain data with application state: `last_used`
— which shelf was most recently added to — is ephemeral UI state persisted in the user's
`shelves.json` next to the shelf contents, while the rest of the shelves-pane state (expanded
shelves, cursor) lives in `state.toml` per-root entries (ADR-0016). The same state domain is
split across two files with two ownership models and two save policies.

Save policy is scattered per owner, with no central flush: shelves save on every mutation
(`App::shelves_changed`), settings on change, the session only on clean close (`App::close`),
and `[waveform]`/`[layout]` only after the frontend returns. A crash or SIGKILL loses
everything not yet saved, and each owner invented its own answer. Frontend-owned state has no
port path during the run at all.

The code coupling mirrors the data mixing: every `ShelfPane` method takes `&ShelfSet`, the
cursor is a raw index into rows re-derived from the set on each call, and `ShelfRowId` exists
only because view rows carry no row identity.

## Decision

1. **Shelf data and app state are separated.** `ShelfSet` and `shelves.json` hold only shelf
   domain data (names, members). The last-used shelf moves to a global top-level `[shelves]`
   table in `state.toml` (`last_used` key), next to `[waveform]`. It stays global, matching the
   global scope of shelves themselves. The `shelves.json` format bumps to version 2: v1 files
   load with `last_used` dropped, v2 files are written without it.
2. **One consolidated `StateStore` port for app-owned state.** `sb-core` gains a `StateStore`
   port with typed keys (a domain-vocabulary enum, e.g. `RootSession(root)`, `ShelvesLastUsed`)
   and opaque slices: components own typed structs (`Serialize` + `DeserializeOwned` +
   `Default`); the port offers `load_slice(key)` and `save_slice(key, &slice)`. It is a push
   model — components hand their slice over on change, and the port never understands payloads.
   Guarantees are stated in domain terms, per the contract vocabulary rule.
3. **The adapter owns the flush policy centrally.** The `StateStore` adapter (in `sb-shelves`
   or its successor crate) implements the port over `state.toml` with the existing `toml_edit`
   in-place merge and atomic writes, and debounces disk writes: changes flush after the state
   has been quiet for a short interval (proposed ~1 s, tunable), and `close()` forces a final
   flush. This supersedes ADR-0016's save-only-on-clean-close for app-owned state; the
   SIGINT/SIGTERM/SIGHUP clean-quit path remains as the final-flush trigger. A crash or SIGKILL
   now loses at most one debounce window, not the whole session.
4. **`sb-app` restructures the shelves-pane state model.** `ShelfPane` owns the expanded set
   and a cursor expressed as stable row identity rather than a raw index into rows derived from
   `&ShelfSet`; `last_used` becomes app state, loaded from the `[shelves]` slice at startup and
   updated on adds. The `ViewModel` contract is unchanged in shape: `ShelfRow::Shelf.last_used`
   is computed from app state instead of from `ShelfSet`.
5. **User files keep their ports.** Settings (`config.toml`, user-edited, never quarantined)
   and the shelves document (`shelves.json`, user data saved on mutation) stay on
   `SettingsStore` and `ShelfStore`; the `StateStore` port covers app-owned state in
   `state.toml` only.
6. **Frontend-owned slices are deferred.** `[waveform]` and `[layout]` keep their save-on-exit
   path; a follow-up ADR moves them behind the `StateStore` port.

## Consequences

- A crash or SIGKILL loses at most one debounce window of app state; the clean-quit signal path
  still guarantees a final flush.
- `state.toml` is written more often; the debounce bounds write amplification, and the in-place
  merge keeps `[waveform]` and other tables intact.
- Typed keys keep the `sb-core` contract compile-checked; the opacity is in the payload, not
  the key.
- The push model fits Rust ownership: the manager never holds references into component state.
- Blast radius: `sb-core` (new `StateStore` port, `ShelfSet` without `last_used`, v2 JSON
  repr), `sb-app` (app state, `ShelfPane` restructure, save calls become slice saves, `close()`
  final flush), `sb-shelves` (adapter impl, `JsonShelfStore` v2), the composition root
  (startup slice loading, wiring), and tests across those crates. `sb-egui` and `sb-export` are
  untouched: the view contract shape and the export inputs do not change.
- ADR-0016 is partially superseded (save policy only); its restore semantics, file layout and
  session shape stand. Per convention the accepted ADR text is not rewritten.

## Alternatives considered

- **String-keyed key-value state manager** — erodes the typed domain contracts; keys become
  untested strings and the port loses its guarantees.
- **Manager-held references (pull model)** — Rust lifetimes force the push model; components
  hand slices over on change.
- **`last_used` per-root inside `[[roots]]`** — behavior change: shelves are global, so
  last-used would unexpectedly change when switching roots.
- **Keep `last_used` in `shelves.json` at version 1** — silent format drift; the version no
  longer describes the format.
- **Save on exit only (status quo)** — rejected: crashes and `kill -9` drop all unsaved state;
  regular debounced flushes are preferred over save-on-exit.
- **Full state manager including frontend slices now** — deferred to a follow-up ADR to bound
  the blast radius of this change.
- **Move settings into the `StateStore` too** — `config.toml` is user-edited with a different
  corruption policy (never quarantine, preserve comments and unknown keys); it stays on
  `SettingsStore`.

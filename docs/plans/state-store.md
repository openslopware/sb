# Plan: consolidated state store (ADR-0035)

Hand-off brief. Read `CLAUDE.md` and `architecture/adr/0035-consolidated-state-store.md` first.
ADR-0035 is **accepted**; ADR-0016's save-only-on-clean-close policy is tombstoned (superseded
in part). This plan implements ADR-0035 decisions 1–5. Decision 6 (frontend slices `[waveform]`,
`[layout]`) is out of scope. `sb-egui` and `sb-export` must remain untouched and compiling.

Three agents work in parallel in the same working tree. **Edit only your own crates. Do not
commit.** Use your own target dir: `CARGO_TARGET_DIR=target/adr0035-<unit> cargo test -p <crate>`.
The workspace may not compile until all units land — the sb-core contract below is pinned, and
the storage unit implements it exactly; if you must deviate, stop and report instead. Note new
dependencies in your crate's `HANDOFF.md`.

## Pinned sb-core contract (new module `src/state.rs`)

```rust
/// Typed keys for app-owned state slices. Domain vocabulary only.
pub enum StateKey {
    /// The per-root session, stored as the root's `[[roots]]` entry.
    RootSession(PathBuf),
    /// Global shelves-pane state, stored as the top-level `[shelves]` table.
    Shelves,
}

/// Object-safe core of the port: values cross the boundary as `toml::Value`, so
/// adapters persist payloads they do not understand.
pub trait StateStore {
    /// `Ok(None)` when the file or the slice is missing.
    fn load_value(&self, key: &StateKey) -> Result<Option<toml::Value>, StoreError>;
    /// Marks the slice dirty; the adapter debounces the disk write.
    fn save_value(&self, key: &StateKey, value: &toml::Value) -> Result<(), StoreError>;
    /// Forces an immediate write of all pending slices; returns any remembered write error.
    fn flush(&self) -> Result<(), StoreError>;
}

/// Typed, payload-opaque access at call sites.
pub trait StateStoreExt: StateStore {
    fn load_slice<T: DeserializeOwned + Default>(&self, key: &StateKey) -> Result<T, StoreError>;
    fn save_slice<T: Serialize>(&self, key: &StateKey, slice: &T) -> Result<(), StoreError>;
}
impl<S: StateStore + ?Sized> StateStoreExt for S {}

/// Payload of the global `[shelves]` table. Serde default on every field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShelvesState {
    pub last_used: Option<ShelfName>,
}
```

- `toml` moves from dev-dependencies to dependencies in `crates/sb-core/Cargo.toml`
  (`toml.workspace = true`; no root `Cargo.toml` change).
- `SessionStore` (ports.rs) is **removed**, replaced by `StateStore`. `Session`, `TreeSession`,
  `ShelvesSession`, `ShelfCursor` in `session.rs` are unchanged.
- `ShelfSet` (shelf.rs) loses `last_used`: the field, `last_used()`, `ShelfError::UnknownLastUsed`,
  and the `add`/`delete` maintenance. `ShelfSetRepr` becomes `{ version, shelves }` with
  `FORMAT_VERSION = 2`; deserialization accepts version 1 (v1 repr with optional `last_used`,
  dropped on load) and version 2. Update the shelf.rs unit tests, including the JSON round-trip
  and invalid-content tests.
- fakes: `MemSessionStore` becomes `MemStateStore` (records saves per key; `flush` records too).
  `demo.rs` keeps the `ShelfRow::Shelf.last_used` view flags (the view contract is unchanged)
  but every `ShelfSet` construction loses `last_used`.
- `input.rs` (`Action::AddToLastShelf`) and `view.rs` are unchanged; only the data source moves.

## Unit 1 — storage stack: `sb-core` + `sb-shelves`

**Owns:** `crates/sb-core/**`, `crates/sb-shelves/**`.

- sb-core: implement `src/state.rs` exactly as pinned above; remove `SessionStore` from
  ports.rs; apply the `ShelfSet` v2 change; re-export the new types from lib.rs; replace
  `MemSessionStore` with `MemStateStore` in fakes; update all affected unit tests.
- sb-shelves: rename `TomlSessionStore` → `TomlStateStore` and implement `StateStore` over
  `state.toml`: `RootSession(root)` maps to the root's `[[roots]]` entry (replace same path,
  MRU front, cap 50); `Shelves` maps to the top-level `[shelves]` table. Keep the inherent
  `load_table`/`save_table` methods for `[waveform]` (the composition root uses them directly).
- Debounced flush: one background thread per store; a dirty map behind a `Mutex` plus a
  condvar; `save_value` marks dirty and returns; the thread writes after the state has been
  quiet for the flush interval (default 1 s, injectable via a `with_flush_interval` constructor
  for tests); `flush()` writes immediately and returns any remembered write error; all file
  writes (including `save_table`) serialize through the same `Mutex`; `Drop` flushes and joins
  the thread. Write errors are logged and remembered, surfaced by `flush()`.
- The write path reuses `file::load_or_quarantine` / `file::save` and the `toml_edit` in-place
  merge, so `[waveform]` and unknown tables survive every flush.
- `JsonShelfStore` needs no logic change (the format lives in sb-core's serde impl); update
  `tests/stores.rs` for the v2 shape (no `last_used`; a v1 file with `last_used` still loads).
- Rewrite `tests/session.rs` as state-store tests: round trip, MRU order, cap at 50, other root
  untouched, `[waveform]` survives a roots save and vice versa, `[shelves]` survives, corrupt
  file quarantined, missing file loads defaults, debounce (save, sleep past the interval, file
  written without `flush()`), `flush()` writes immediately.

## Unit 2 — application core: `sb-app`

**Owns:** `crates/sb-app/**`. Depends on the pinned sb-core contract (unit 1, concurrent).

- `Ports`: `session_store: Box<dyn SessionStore>` → `state_store: Box<dyn StateStore>`.
- `Startup`: add `shelves_state: Result<ShelvesState, StoreError>`; `session` stays as-is
  (the composition root loads both slices and passes them in).
- `App`: add a `shelves_state: ShelvesState` field. Remove every `self.shelves.last_used()`
  read: the `Action::AddToLastShelf` handler, the `derive_view` badge, and `Picker::new`'s
  preselect (pass `last_used` in as a parameter). On `AddOutcome::Added`, set
  `shelves_state.last_used` and `save_slice(StateKey::Shelves, ...)`.
- Session saving: save the `RootSession` slice on every session-relevant change (cursor moves,
  expand/collapse, focus changes) — the adapter debounces the disk write. `close()` saves the
  session and shelves slices, then calls `flush()` and reports any error to the status line.
  Keep the writable rules: save only after `Ok` or `Corrupt` loads, never after other errors.
- `ShelfPane` (shelves.rs) restructure: the cursor becomes `Option<ShelfRowId>` (stable row
  identity) instead of a raw `usize` index. `rows(set)` derivation stays; cursor movement
  resolves identity against the derived rows; `retarget` keeps the cursor on its row by identity
  after set mutations; `session()`/`restore()` adapt. Methods keep taking `&ShelfSet` where they
  derive rows — the debt removed is the cursor-as-index and `last_used`-in-`ShelfSet`.
- Tests: update `tests/common` wiring to `MemStateStore`; `tests/shelves.rs` (last-used now
  lives in the shelves state slice; picker preselect), `tests/session.rs` (slice saves on
  change, `flush()` on close), and any other suite that constructs `ShelfSet` with `last_used`.

## Unit 3 — composition root: `samplebrowser`

**Owns:** `crates/samplebrowser/**`. Depends on the pinned contracts of units 1 and 2.

- `compose`: construct `TomlStateStore` (default interval), load the `RootSession(root)` and
  `Shelves` slices at startup and pass them via `Startup`; wire `Ports.state_store`. Keep the
  `[waveform]` load at startup and save on exit via `load_table`/`save_table`. `Locations`
  and the CLI are unchanged.
- Update `tests/end_to_end.rs` and `tests/common/mod.rs` to the new wiring; last-used
  assertions now read the `[shelves]` table in `state.toml`.

## Integration (coordinator)

After all units report: run `make check` workspace-wide, fix cross-crate drift (the pinned
contract must not have drifted), re-export the LikeC4 views if the model changed (it must not),
and commit only when the user asks.

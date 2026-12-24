# Plan: UI state behind the shared state store (ADR-0036)

Hand-off brief. Read `CLAUDE.md`, `architecture/adr/0036-ui-state-shared-store.md` (accepted)
and `docs/plans/state-store.md` (ADR-0035, implemented) first.

Three agents work in parallel in the same working tree. **Edit only your own crates. Do not
commit.** Use your own target dir: `CARGO_TARGET_DIR=target/adr0036-<unit> cargo test -p <crate>`.
The workspace may not compile until all units land — the contract below is pinned; if you must
deviate, stop and report instead. Note new dependencies in your crate's `HANDOFF.md`.

## Pinned contract

### sb-core (`src/state.rs`)

`StateKey` gains two unit variants — nothing else in sb-core changes:

```rust
pub enum StateKey {
    RootSession(PathBuf),
    Shelves,
    /// The frontend's pane sizes, stored as the top-level [layout] table.
    Layout,
    /// The frontend's zoom and mode, stored as the top-level [waveform] table.
    Waveform,
}
```

### sb-shelves (`TomlStateStore`)

The `StateStore` impl maps the new keys like the existing arms: `StateKey::Layout` ↔ top-level
`[layout]` table, `StateKey::Waveform` ↔ top-level `[waveform]` table. In-place merge,
quarantine and the debounced flush apply unchanged. The inherent `load_table`/`save_table`
methods become unused once unit 3 lands — remove them if nothing references them anymore
(migrate any tests that still use them to the `StateStore` impl first).

### sb-app (`Ports`)

```rust
pub state_store: Arc<dyn StateStore>,   // was Box<dyn StateStore>
```

Update `tests/common` wiring accordingly (`Arc::new(MemStateStore::…)`).

### sb-egui (`run` signature)

```rust
pub struct Options {
    pub native: NativeOptions,
    pub theme: Theme,
    // layout and waveform fields REMOVED
}

pub fn run(
    app: Box<dyn AppHandle>,
    wake: WakeSlot,
    options: Options,
    state: Arc<dyn StateStore>,
) -> Result<()>          // was Result<(Layout, Waveform)>
```

- The frontend loads both slices at startup through `StateStoreExt`:
  `state.load_slice::<Layout>(&StateKey::Layout)` and `state.load_slice::<Waveform>(&StateKey::Waveform)`.
  On `Err` or a missing slice, fall back to `Default` and `log::warn!` (`log` is already a
  dependency). Apply `.clamped()` to the loaded `Layout` as today.
- On every change of the layout cell (pane drags) `save_slice(StateKey::Layout, &layout)`; on
  every change of the waveform cell (zoom keys, mode toggle) `save_slice(StateKey::Waveform, &waveform)`.
  Save on each change — the adapter debounces the disk write, so a continuous drag flushes about
  a second after it stops. Serialization cost per change is negligible.
- Payload types (`Layout`, `Waveform`, `WaveMode`) stay in sb-egui unchanged.
- `AppHandle::close()` is still called by the frontend on window close; sb-app's `close()`
  flushes the shared adapter, which flushes the frontend's pending slices too.
- Tests: update every `Options` construction; use the existing sb-core `fakes` dev-dependency
  (`MemStateStore` in an `Arc`). New tests: zoom change saves the `Waveform` slice; a drag saves
  the `Layout` slice; a missing slice loads `Default`; a load error falls back to `Default`.

### samplebrowser (compose + main)

- `main` constructs the shared store — `let state = Arc::new(TomlStateStore::new(&locations.state));` —
  passes a clone into `compose` (which puts it in `Ports.state_store` and keeps loading the
  `RootSession`/`Shelves` slices at startup as today) and passes it to `sb_egui::run` as the new
  fourth argument.
- `main.rs`: remove the `load_layout`/`save_layout`/`load_waveform`/`save_waveform` imports and
  calls; the post-run save block disappears; map `run`'s `Result` directly. Update the
  `quit_on_signals` doc comment (the clean quit flushes session and UI state).
- `lib.rs`: remove the four pub functions and any helper that becomes unused (check `load_table`).
  `load_theme` stays. **No migration:** old `[layout]` tables in `config.toml` are simply never
  read again.
- `Locations` and the CLI are unchanged.
- Update `docs/config.example.toml` (it documents the app-written `[layout]` table in the config
  file — that is no longer true) and the README if it mentions where layout/zoom are stored.
- e2e/config tests: `[layout]` and `[waveform]` now live in `state.toml`, written through the
  shared store; `config.toml` no longer gains a `[layout]` table.

## Units

### Unit 1 — `uistore`: `crates/sb-core/**` + `crates/sb-shelves/**`

`StateKey` variants, adapter key-to-table mappings, tests: round-trip for both new keys,
`[layout]`/`[waveform]` survive other slices' saves and vice versa, debounce applies to them.

### Unit 2 — `ui`: `crates/sb-egui/**`

`run` signature, `Options`, frontend slice load/save on change, tests. Depends on the pinned
`StateKey` variants (unit 1, concurrent) and the pinned `run` signature (this plan).

### Unit 3 — `wire`: `crates/sb-app/**` + `crates/samplebrowser/**` + `docs/config.example.toml`, README

`Ports` Arc change, compose/main/lib rewiring, docs and e2e/config test updates. Depends on the
pinned `run` signature (unit 2, concurrent) and `TomlStateStore` (unit 1, concurrent).

## Integration (coordinator)

After all units report: `make check` workspace-wide, fix cross-crate drift (the pinned contract
must not have drifted), and commit only when the user asks.

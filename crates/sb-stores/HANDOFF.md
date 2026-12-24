# sb-stores handoff (formerly sb-shelves, T4)

## ADR-0036 update (uistore unit)

- `StateKey` (sb-core) gains `Layout` and `Waveform`; `TomlStateStore` maps them to the
  top-level `[layout]` and `[waveform]` tables exactly like the `Shelves` arm: `load_value`
  reads them from the parsed file, `save_value` marks them dirty, and `write_dirty` replaces
  only those top-level items on flush, so every other table survives. `parse_state` now also
  treats a `layout` or `waveform` key that is not a table as corrupt (quarantine), via a shared
  `owned_table` helper used for `shelves`/`layout`/`waveform`.
- Tests: round-trip for both new keys, `[layout]`/`[waveform]` survive other slices' saves and
  vice versa, debounce applies to them, wrong-shaped `layout`/`waveform` keys quarantine. The
  session tests that used the inherent `load_table`/`save_table` now go through the `StateStore`
  impl (`StateKey::Waveform`).
- **Left in place:** the inherent `TomlStateStore::load_table`/`save_table` methods are still
  referenced by `crates/samplebrowser/src/lib.rs` (`load_waveform`/`save_waveform`), which unit
  3 (wire) is rewiring concurrently. Once unit 3 lands and nothing references them, they can be
  removed (no tests use them anymore). `TomlSettingsStore::save_table` is a different method and
  stays.
- No new dependencies.

## ADR-0035 update (state store unit)

- `TomlSessionStore` is renamed to `TomlStateStore` and implements `sb_core::StateStore` over
  `state.toml`: `StateKey::RootSession(root)` maps to the root's `[[roots]]` entry (replace same
  path, MRU front, cap 50) and `StateKey::Shelves` to the top-level `[shelves]` table. Payloads
  cross the port as opaque `toml::Value`s; the adapter validates only the file shape (a `[[roots]]`
  entry needs a string `path`, `shelves` must be a table), never the payload.
- Debounced flush: one background thread per store; a dirty map (save-ordered `Vec` keyed by
  `StateKey`) behind a `Mutex` plus a condvar. `save_value` marks dirty and notifies; the thread
  writes after the state has been quiet for the flush interval (default 1 s,
  `TomlStateStore::DEFAULT_FLUSH_INTERVAL`, injectable via `with_flush_interval`). `flush()`
  writes immediately and returns any remembered background write error; `Drop` flushes, signals
  shutdown and joins the thread. All file access (writes, `save_table`, loads that may quarantine)
  serializes through the same `Mutex`.
- Semantics worth knowing for consumers:
  - `load_value` reads the file; a slice saved but not yet written is not visible until its write
    lands (call `flush()` first in tests that save-then-load).
  - A failed background write stays dirty and is retried every interval; the error is logged and
    remembered, and the next `flush()` surfaces it. A failed `flush()` write is returned directly.
  - `TomlStateStore` is no longer `Clone`/`Debug` (it owns the background thread).
  - Writes re-read the file and replace only the owned top-level items, so `[waveform]` and
    unknown tables survive every flush; `load_table`/`save_table` are unchanged for `[waveform]`.
- `JsonShelfStore` needed no logic change: `ShelfSet`'s serde form in sb-core is now version 2
  (no `last_used`); v1 files load with `last_used` dropped.
- sb-core note for the coordinator: `toml` moved from dev-dependencies to dependencies there
  (the `StateStore` port crosses `toml::Value`); no new external dependency, no root `Cargo.toml`
  change.

## Done

- `JsonShelfStore` implements `ShelfStore`. It writes `ShelfSet`'s versioned serde form as pretty JSON.
- `TomlSettingsStore` implements `SettingsStore`. Unknown keys are ignored and missing keys are defaulted (by `Settings`' serde).
- Both take an explicit path in `new(path)`. `JsonShelfStore::default_path()` and `TomlSettingsStore::default_path()`
  resolve `$XDG_DATA_HOME/samplebrowser/shelves.json` and `$XDG_CONFIG_HOME/samplebrowser/config.toml` via
  `directories`. They return `None` when no home directory is known. Composition root example:
  `JsonShelfStore::new(JsonShelfStore::default_path().expect(..))`.
- One shared module `src/file.rs` handles both files:
  - `load` treats a missing file as `T::default()`. Other read errors (e.g. permission denied, path is a directory)
    become `StoreError::Io` and the file is left in place. A file that fails to parse (including non-UTF-8 TOML) is
    renamed to `<file>.corrupt-<unix-secs>` and `StoreError::Corrupt { backup, reason }` is returned, so the next
    load starts empty.
  - `save` creates parent dirs, writes a unique temp file in the same dir (`<file>.tmp-<pid>-<n>`, `create_new`),
    fsyncs it, renames it over the target and fsyncs the directory. On failure the temp file is removed and the
    previous file is untouched.

## Deviations

- A second corruption within the same second gets the backup name `<file>.corrupt-<ts>-1`, `-2`, ..., so an earlier
  backup is never overwritten. The spec only names `*.corrupt-<timestamp>`.
- Only parse failures are treated as corruption. An I/O read failure is `StoreError::Io` and is not renamed, since
  renaming cannot fix an unreadable file. The caller still starts empty and warns in both cases.

## Known gaps

- Directory fsync is Unix-only (no-op elsewhere).
- The failed-save tests use a read-only directory and return early when run as root, where permissions do not apply.

## Dependencies

No new dependencies. Uses the pre-declared `sb-core`, `serde_json`, `toml`, `directories`, `log`, and `tempfile` (dev).

## Contract requests

None.

# sb-shelves handoff (T4)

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

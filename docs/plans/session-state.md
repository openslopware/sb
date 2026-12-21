# Plan: restore the session per root (ADR-0016)

Hand-off brief. Read `CLAUDE.md` and `architecture/adr/0016-session-state-file.md` first.

## Behaviour

- Closing the window (`q`, window close button, WM close) saves the session of the current root.
- Starting in a root restores its session: the tree's expanded directories and cursor, the shelves
  pane's expanded shelves and cursor, and the focused pane. A root with no entry starts as today.
- Starting in another root never touches the first root's entry. 50 roots at most, most recent first.
- Restoring does not play anything unless the setting `audition_restored = true`; then the
  restored file under the focused pane's cursor auditions as after a cursor move.
- The waveform zoom is one value for all files and all roots. Moving to another file, autoplay,
  play next and restarts all keep it. `0` shows the whole file and stores "whole".

## Data shapes

`sb-core` (`src/session.rs`, re-exported), serde with `#[serde(default)]` on every struct:

```rust
pub struct Session {
    pub focus: Pane,                       // serde: "tree" | "shelves"
    pub tree: TreeSession,
    pub shelves: ShelvesSession,
}
pub struct TreeSession {
    pub expanded: Vec<PathBuf>,            // absolute, root excluded (always expanded)
    pub cursor: Option<PathBuf>,
}
pub struct ShelvesSession {
    pub expanded: Vec<ShelfName>,
    pub cursor: Option<ShelfCursor>,
}
pub enum ShelfCursor {                     // serde: { shelf = "x" } | { shelf = "x", member = "/p" }
    Shelf(ShelfName),
    Member(ShelfName, PathBuf),
}

pub trait SessionStore {
    /// `Ok(None)` when the file or the root's entry is missing.
    fn load(&self, root: &Path) -> Result<Option<Session>, StoreError>;
    /// Replaces the root's entry, moves it to the front, keeps the 50 most recent.
    fn save(&self, root: &Path, session: &Session) -> Result<(), StoreError>;
}
```

- `AppHandle::close(&mut self)`: called once by the frontend when the window closes.
- `Settings.audition_restored: bool`, default `false`.
- `fakes`: `MemSessionStore` (records saves, like `MemSettingsStore`).

State file (`$XDG_STATE_HOME/samplebrowser/state.toml`, falling back to the data dir):

```toml
[waveform]
zoom_seconds = 1.5          # absent = whole file

[[roots]]
path = "/home/u/samples"
focus = "tree"
[roots.tree]
expanded = ["/home/u/samples/drums"]
cursor = "/home/u/samples/drums/kick.wav"
[roots.shelves]
expanded = ["Keepers"]
cursor = { shelf = "Keepers", member = "/home/u/samples/drums/kick.wav" }
```

`sb-egui`: `pub struct Waveform { pub zoom_seconds: Option<f64> }`, serde default, the
`[waveform]` table. A non-finite or non-positive value parses as `None`.

## Units (each ends with `make check`-level green for its crate, reviewed and committed)

1. **`sb-core` contract.** `Session` and friends, `SessionStore`, `AppHandle::close`,
   `Settings.audition_restored`, `MemSessionStore`, a serde round-trip test of the TOML shape
   above. Every `AppHandle` impl gets `close` (sb-app gets a no-op until unit 3).
2. **`sb-shelves`: `TomlSessionStore`** (parallel with 3 and 4).
   - `new(path)`, `default_path()` (state dir, else data dir), `SessionStore` impl, plus
     `load_table<T>(name)` / `save_table(name, value)` for `[waveform]`.
   - Writes replace only the item they own (`roots`, or the named table) with `toml_edit`, so a
     save of `roots` keeps `[waveform]` and vice versa. Atomic writes via `file.rs`.
   - A file that does not parse is quarantined (`load_or_quarantine`, `StoreError::Corrupt`).
   - Tests: round trip, MRU order, cap at 50, other root untouched, `[waveform]` survives a
     roots save and the reverse, corrupt file quarantined, missing file is `Ok(None)`.
3. **`sb-app`: save and restore** (parallel with 2 and 4).
   - `Ports.session_store`, `Startup.session: Result<Option<Session>, StoreError>`. Same writable
     rule as settings: save after `Ok` or `Corrupt`, never after other errors.
   - `close()` builds the `Session` from `Tree`, `ShelfPane` and `focus` and saves it.
   - Restore in `App::new`: drop saved dirs that are not under the root or fail `file_exists`,
     mark the rest expanded and loading, list them all with the root. `Tree` holds a pending
     cursor target. After each listing, a row for the target takes the cursor and clears it.
     When nothing is loading any more, the cursor goes to the nearest visible ancestor of the
     target. Any user cursor move clears the target first.
   - Shelves: restore expanded shelves that exist and the cursor row (member, else its shelf,
     else row 0) synchronously.
   - `audition_restored`: when the restored cursor lands on a file in the focused pane, arm the
     audition as a cursor move does.
   - Tests in `tests/session.rs`: save on close with the right shape, restore of nested dirs
     arriving in any order, vanished dir and file, cursor move cancels restore, shelves restore,
     focus restore, audition off by default and on with the setting, unwritable store not saved.
4. **`sb-egui`: global zoom and close** (parallel with 2 and 3).
   - `WaveView` keeps the requested zoom in seconds (`None` = whole); `follow_file` goes away.
     The span in frames is `seconds * rate`, clamped per file as today. A short file shows whole
     without forgetting the stored zoom; a zoom key applies to what is shown.
   - `Options.waveform: Waveform`; `run` returns `(Layout, Waveform)`.
   - `eframe::App::on_exit` calls `self.app.close()`.
   - Tests: zoom survives a file change, sample rate change keeps seconds, `0` gives `None`,
     invalid values parse as `None`.
5. **Binary wiring.** `Locations.state` (no CLI flag). `compose` loads the session through `TomlSessionStore` and passes it in;
   `main` loads `[waveform]`, passes it to `run`, saves it when it changed.
   `docs/config.example.toml` documents `audition_restored`; README mentions the state file.
6. **Verify by eye** (user): open dirs, move the cursor, zoom, quit, restart; relaunch in
   another dir, then back.

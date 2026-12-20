# sb-app handoff (T6)

The application core: a synchronous state machine behind `sb_core::AppHandle`. It owns key
resolution, seek arithmetic, the audition debounce, the shelf and export flows, and persistence
calls. It derives the `ViewModel` from its own state. It depends on `sb-core` only, and every
test runs against the `sb-core` fakes and `ManualClock`.

## Modules

| File | Owns |
|---|---|
| `src/app.rs` | `App`, `Ports`, `Startup`, the mode machine, event handling, view derivation |
| `src/keymap.rs` | The binding table `(Context, KeyPress) → Action`, key matching, help rows |
| `src/tree.rs` | The lazily listed tree and its flattened visible rows |
| `src/shelves.rs` | Shelves-pane row identity, picker items and state, `sanitise_shelf_name` |
| `src/seek.rs` | Pure seek arithmetic in frames (spec §5) |

## Data shapes

- **Mode** (what takes keyboard input): `Browse | Picker(Picker) | Confirm(ShelfName) | Help`.
  Pane focus (`Pane::Tree | Pane::Shelves`) is a separate field and survives modals.
- **Tree**: `HashMap<PathBuf, Dir { expanded, listing: Unlisted | Loading | Listed(entries) }>`
  plus the visible `rows`, rebuilt from that map after every change. The cursor is an index,
  remapped by path on rebuild, so it stays on its entry when rows are inserted above it.
  A listing is cached for the session, so re-expanding does not re-list.
- **Shelves pane**: an `expanded` set plus a cursor index. Rows are derived as
  `ShelfRowId::Shelf(name) | Member(name, item)`. The id carries the item, because
  `ShelfRow::Member` does not. After every shelf mutation the cursor returns to the same row id,
  or to the same index when that row is gone (the next member after a removal).
- **Current file**: `Current { path, media: Loading | Ready{frames, rate} | Failed,
  transport: Playing | Paused | Stopped | Ended, position, pending_seek, properties, peaks }`.
  `Ended` shows as `PlayState::Stopped` with the playhead held at the end.
- **Audition**: `Option<Audition { path, due }>`. Landing on a file re-arms it, and landing on
  anything else clears it.
- **ViewModel**: built by one pure function, `derive_view(&self)`, after every `dispatch` and
  `tick`. `tick` returns `new_view != old_view`.

## State machine

```
Browse --s / S without a last-used shelf--> Picker --Enter / Ctrl+N (adds) | Esc--> Browse
Browse --d on a shelf row--> Confirm --y / Enter (deletes) | n | Esc--> Browse
Browse --?--> Help --? | Esc--> Browse
```

A modal context takes all keys. Unbound keys are swallowed. `Input::Text` only feeds the picker
filter. Direct `Input::Action`s for pointer seeks, `SetPageSize` and `Quit` work in every mode.
Every other action goes to the current mode, which ignores actions that do not apply to it.

## Keymap (spec §4, from `Keymap::default`)

| Context | Keys → Action |
|---|---|
| Global | `Space` TogglePlay · `Right`/`Left` small step · `Shift+Right`/`Shift+Left` large step · `0` Restart · `Esc` Cancel (stop) · `L` ToggleLoop · `a` ToggleAutoplay · `Tab` FocusNext · `?` ToggleHelp · `q`, `Ctrl+q` Quit |
| Tree | `Down`/`j`, `Up`/`k` · `PageDown`, `PageUp` · `Home`/`g`, `End`/`G` · `Enter`/`l` Activate · `h`/`Backspace` CollapseOrParent · `s` OpenShelfPicker · `S` AddToLastShelf |
| Shelves | `Down`/`j`, `Up`/`k` · `Enter`/`l` Activate · `h` CollapseOrParent · `d`/`Delete` Delete · `E` ExportShelf |
| Picker | `Up`/`Down` · `Enter` PickerConfirm · `Backspace` Delete (removes the last filter character) · `Ctrl+1…9` PickerQuickPick(n) · `Esc` Cancel |
| Confirm | `y`/`Enter` ConfirmYes · `n` ConfirmNo · `Esc` Cancel |
| Help | `?` ToggleHelp · `Esc` Cancel |

The pane context is tried before Global. Shift is ignored when matching `Char` keys, because the
character already carries it. All other modifiers must match exactly. Help shows the focused
pane's rows, then the Global rows, with the keys of one action joined by `/`.

## How T8 constructs `App`

```rust
let (sink, queue, wake) = sb_core::event_channel();
let settings = settings_store.load();             // Result, passed through as-is
let root = cli_root
    .or_else(|| settings.as_ref().ok()?.last_root.clone().filter(|p| p.is_dir()))
    .unwrap_or_else(home_dir);
let export_root = cli_export_root
    .or_else(|| settings.as_ref().ok()?.export_root.clone())
    .unwrap_or_else(platform_default_export_root);
let app = sb_app::App::new(
    sb_app::Ports {
        library: Box::new(FsLibrary::new(sink.clone())),
        player: Box::new(GstPlayer::new(sink.clone())),
        analysis: Box::new(engine),
        exporter: Box::new(FsExporter::new(sink.clone())),
        shelf_store: Box::new(shelf_store_clone),
        settings_store: Box::new(settings_store),
        clock: Box::new(sb_core::SystemClock),
        file_exists: Box::new(|p| p.exists()),
    },
    sb_app::Startup { root, export_root, settings, shelves: shelf_store.load() },
    queue,
);
sb_egui::run(Box::new(app), wake)
```

- Load each store exactly once and pass the `Result` in. The core turns errors into a warning
  status. A second `load` after a corrupt file would quietly return defaults, because the store
  has already moved the file away.
- `export_root` is not written to the settings, so `--export-root` stays a one-run override.
- When the window closes, the frontend must dispatch `Action::Quit` so the settings are saved on
  quit. They are also saved at startup when the root changed, and on every toggle.
- After a `dispatch` the frontend must `tick` again at least while `view().animating`. Seeks are
  coalesced and reach the player on the next `tick`, and `animating` stays true while a seek is
  pending.

## Tests

74 tests: 4 unit tests (keymap, sanitising) and 70 behaviour tests under `tests/`, driven through
`dispatch`, `tick` and `view` and the fakes' recorded calls:

- `tree.rs`: lazy expand, the loading row, cursor stability, parent jump, paging, and failed
  listings.
- `audition.rs`: the 80 ms debounce (holding Down across 20 files gives one load and one
  analysis request), skipping directories, autoplay off, facet mapping, stale events, and load
  errors.
- `transport.rs`: a seek math table in frames, the 20 ms floor, coalescing, play/pause/stop/
  restart, end of file, and the loop toggle with re-apply after load.
- `shelves.rs`: picker create-inline, last-used preselect, filter, Ctrl+N, duplicate add,
  `S`, the shelves pane, member audition, remove, delete confirmation, save failures, and an
  unreadable store.
- `session.rs`: export jobs and status, corrupt stores at startup, settings saves, help, and
  quit.

## Spec deviations and decisions

- `App::new(ports, Startup { root, export_root, settings, shelves }, queue)` replaces the
  task sketch's positional arguments. The store load results go in as `Result`s, so
  the corrupt-store warning is decided (and tested) here.
- A store that fails to load with an error other than `Corrupt` (for example permission denied)
  is never saved during the session. Each attempted save shows a warning instead. This prevents
  an unreadable shelves file from being overwritten by one new shelf. The spec does not
  separate the two cases.
- Placing the cursor at startup does not audition the first row, so nothing plays on launch.
- After the end of a file, `Space` or `0` replays from frame 0. A seek after the end leaves the
  file paused at the target (the app calls `pause` before `seek`).
- `0` restarts and also resumes when paused or stopped. `Enter` on the loaded file does the same
  without reloading.
- Confirm keys (`y`/`Enter`, `n`) are not in the spec. Picker `Backspace` maps to `Action::Delete`
  in the Picker context, because `Action` has no text-editing variant.
- After the picker filter changes, the selection moves to the exact match, or to the first item.
- Exporting an empty shelf sends no job. The status says so.
- Missing members: the probe runs when a shelf is expanded, once per member, not on every frame.

## Known gaps

- The whole `ViewModel` is derived on every `tick` while playing. Measured: 0.64 ms per tick
  (release build, 10 000 visible rows, two shelves of 200 items). Cache the tree rows if that
  ever matters.
- Directory listings are cached for the session, so files added on disk appear only after a
  restart.
- If neither `Loaded.frames` nor `Properties.frames` is known, seeking and looping are
  unavailable for that file.
- Facet failures go to the status line only; the waveform area has no failed state of its own.

## Contract requests

1. **Move `sanitise_shelf_name` into `sb-core`, next to `ShelfName`.** sb-app builds
   `ExportJob.target_dir` and sb-export names directories by the same rule, so the two must not
   drift. `sb-export` filed the same request. Local workaround: a copy in
   `src/shelves.rs`, with a test table (each `/`, each `\0` and each leading `.` becomes `_`).
2. **A file-existence port for the missing marker** (spec §7). The core has no port to stat a
   path, and calling `Path::exists` directly would break the ports rule and the fakes. Possible
   shapes are `Library::exists(&Path) -> bool` or a `missing` result from a stat request. Local
   workaround: `Ports::file_exists: Box<dyn Fn(&Path) -> bool>`.
3. **Define the `Player` play state after `PlaybackEnded`.** The contract does not say what
   `play()` or `seek()` do once a file has ended. Local workaround: replay is `seek(0)` then
   `play()`, and a seek after the end is preceded by `pause()`.

## New dependencies

None.

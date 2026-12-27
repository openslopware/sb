# sb-app handoff (T6, T11, T14, T16, T17, ADR-0035 unit 2)
> **Status update (ADR-0045, 2026-12-27):** GStreamer was removed from the workspace; the
> player in the wiring snippet below is `AudioPlayer` (renamed from `GstPlayer`).


The application core: a synchronous state machine behind `sb_core::AppHandle`. It owns key
resolution, seek arithmetic, the audition debounce, the shelf and export flows, and persistence
calls. It derives the `ViewModel` from its own state. It depends on `sb-core` only, and every
test runs against the `sb-core` fakes and `ManualClock`.

## T11 index startup and status

- `App::new` calls `scan(root)` once before the urgent root and restored-directory `list` calls.
  An unsupported adapter's `false` return leaves `index_status` empty without affecting browsing.
- The app owns `Option<IndexStatus>` separately from transient `Status`. Events for another root or
  an older generation are ignored; equal/newer generations update only `ViewModel.index_status`.
- Index events do not settle restore, change loading/expansion/cursor state, arm audition or
  analysis, and do not overwrite transient warnings. The test wrapper records shared `Scan`/`List`
  order and supports nonterminal startup scan scripts. Coverage includes restored-list order,
  held restore with audition enabled, user cursor movement winning, stale roots/generations, and
  coexistence with a startup warning.

## T14 whole-library filename search

- `f` opens visible-row search and `/` opens library search in one kind-tagged prompt. Queries are
  issued only on Enter; Escape leaves the previous confirmed term and results intact. `n`/`N`
  follows the most recently confirmed kind.
- Only the current root/generation with `Complete` coverage uses `Library::search`. `Building`,
  `Degraded`, and missing/unsupported index state use visible browser rows, including after a
  rescan invalidates an in-flight query. Results are accepted only for the latest query id and
  current generation, capped at 64 hits, and revealed through urgent ancestor listings.
- The first result auto-reveals only if no user input occurred since confirmation (frontend page
  size reports excepted); explicit `n`/`N` still reveals. Navigation derives the current hit from
  the actual cursor path, so manual movement, cancelled reveals, and vanished hits cannot leave a
  stale hit index that skips or revisits results. Reveal has its own state and never uses restore's
  ancestor fallback, so a vanished hit cannot move the cursor to a nonexistent row or fallback ancestor.
- Backspace owns collapse/parent in Tree and Shelves. `h` is deliberately unbound in sb-app; the
  frontend owns the hold gesture (ADR-0030).

## Modules

| File | Owns |
|---|---|
| `src/app.rs` | `App`, `Ports`, `Startup`, the mode machine, confirmed search/query state, event handling, view derivation |
| `src/keymap.rs` | The binding table `(Context, KeyPress) → Action`, key matching, help rows |
| `src/tree.rs` | The lazily listed tree, flattened visible rows, and cancellable index-hit reveal |
| `src/shelves.rs` | Shelves-pane row identity, picker items and state |
| `src/seek.rs` | Pure seek arithmetic in frames (spec §5) |

## Data shapes

- **Mode** (what takes keyboard input): `Browse | Picker(Picker) | Search { draft, kind } |
  Confirm(ShelfName) | Help`. Pane focus (`Pane::Tree | Pane::Shelves`) is a separate field and
  survives modals. Confirmed search state is independent of the prompt, so canceling a draft does
  not discard the previous term.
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

A modal context takes all keys. Unbound keys are swallowed. `Input::Text` feeds the picker filter
or search draft. Direct `Input::Action`s for pointer seeks, `SetPageSize` and `Quit` work in every mode.
Every other action goes to the current mode, which ignores actions that do not apply to it.

## Keymap (spec §4, from `Keymap::default`)

| Context | Keys → Action |
|---|---|
| Global | `Space` TogglePlay · `Right`/`Left` small step · `Shift+Right`/`Shift+Left` large step · `0` Restart · `Esc` Cancel (stop) · `L` ToggleLoop · `a` ToggleAutoplay · `Tab` FocusNext · `?` ToggleHelp · `q`, `Ctrl+q` Quit |
| Tree | `Down`/`j`, `Up`/`k` · `PageDown`, `PageUp` · `Home`/`g`, `End`/`G` · `Enter`/`l` Activate · `Backspace` CollapseOrParent · `s` OpenShelfPicker · `S` AddToLastShelf · `f` visible search · `/` library search · `n`/`N` next/previous match |
| Shelves | `Down`/`j`, `Up`/`k` · `Enter`/`l` Activate · `Backspace` CollapseOrParent · `d`/`Delete` Delete · `E` ExportShelf |
| Search | `Enter` SearchConfirm · `Backspace` Delete (removes the last draft character) · `Esc` Cancel |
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

The suite is driven through `dispatch`, `tick` and `view` and the fakes' recorded calls:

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
- `library_search.rs`: distinct prompts, Complete versus Building/Degraded sources, urgent
  ancestor reveal and audition, query storms, rescan invalidation/reissue, the 64-hit cap and
  wrapping, vanished-hit navigation without skips, user input before results, manual cursor
  rebasing, focus changes, kind following, and Unicode match ranges. `tree.rs` separately covers
  reveal cancellation and refuses restore-style fallback.

T14 verification: `CARGO_TARGET_DIR=target/t14-app cargo test -p sb-app` passes.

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
  file paused at the target, and `Space` resumes from there.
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
- Cancelling a reveal or finding its hit vanished does not roll back ancestors already expanded by
  that reveal; their urgent listings and session expansion remain. The cursor still never falls
  back to an ancestor for a vanished hit.
- A pending index query has no independent timeout. The current filesystem adapter answers or is
  superseded by a newer query/rescan; another adapter must preserve that behavior. Rapid `n` while
  an ancestor listing is pending re-targets the same next hit relative to the visible cursor rather
  than queuing several jumps.

## Contract requests

1. Resolved in sb-core: `ShelfName::dir_name` builds the export directory name.
2. **A file-existence port for the missing marker** (spec §7). The core has no port to stat a
   path, and calling `Path::exists` directly would break the ports rule and the fakes. Possible
   shapes are `Library::exists(&Path) -> bool` or a `missing` result from a stat request. Local
   workaround: `Ports::file_exists: Box<dyn Fn(&Path) -> bool>`.
3. Resolved in sb-core: `play()` after `PlaybackEnded` restarts from frame 0.
4. Resolved in sb-core: a seek after `PlaybackEnded` keeps the player paused at the target.

## New dependencies

- Dev-dependency `toml = "=1.2.3"` (exact pin): slice values cross the `StateStore` port as
  `toml::Value`, so the tests encode and decode them (`MemStateStore::with`, `stored`, `saves`).
  The library itself needs no new dependency; `StateStoreExt::{load_slice, save_slice}` keeps
  `toml` inside sb-core.

## T16: path-keyed tempo and bounded event draining

- Every `FacetReady` tempo is recorded by path, not only for the current file. Readings remain
  Signal-first with same-basis replacement; `NowPlaying.tempo` keeps its existing current-file-only
  behavior. `TreeRow.tempo` uses the first displayable reading without changing tree order or cursor
  state: a Signal below confidence 0.1 falls back to a Name claim instead of masking it (ADR-0033).
- A strictly newer index generation clears row tempo so an older snapshot is not presented during a
  rebuild. The library's Complete-only enumeration repopulates rows; equal/older generations do not
  clear the cache. In particular, `tempo_running` changing from true to false within one generation
  updates the dedicated status without clearing the rows' BPM readings.
- `tick` processes at most 512 queued adapter events. If more remain, `events_pending` keeps
  `animating` true so the frontend requests another pass instead of starving input/rendering.
- Tests cover Signal-first `NowPlaying` readings, displayable row selection including Name fallback
  in both arrival orders, generation invalidation, same-generation tempo-completion status,
  current-file behavior, and a 600-event burst draining as 512 + 88. The zero-based status payloads `511` and `599` are asserted
  explicitly to avoid an off-by-one misreading.

## T17: direct-child folder tempo

- `FacetReady.priority` separates index-driven Background readings from Interactive auditions. File
  rows keep using both; `folder_tempos` records only Background readings by direct parent path, so
  collapsed folders work without listings and grandchildren never recurse into an ancestor.
- Each folder stores per-file readings plus an ordered BPM distribution, sum, sum of squares, and
  count. Same-basis replacement and Signal/Name priority update the old contribution before inserting
  the new one; min/max/avg/population-stddev lookups do not regroup the library during `derive_view`.
  Variance is `E[x²] - mean²`, clamped at zero. Selection matches file rows, including low-confidence
  Signal exclusion, Name fallback, and invalid-BPM suppression. New generations clear the aggregates;
  the adapter's cancellation emission barrier orders older Background events ahead of the newer status
  or suppresses them. External changes are reflected only by a later index generation; urgent listings
  and Interactive readings do not mutate the current index-only snapshot.
- Folder state is blank for known empty listings, Degraded indexes, and unsupported adapters. Settled
  folders without displayable direct-child readings, including subdirectory-only folders, are also
  blank. Before settle, a listed subdirectory-only folder can still show `FolderTempo::Indexing`:
  urgent listing contents do not prove direct-child absence in the index snapshot. Otherwise a folder
  without a displayable reading shows `Indexing` while status is pending, Building, or Complete with
  `tempo_running`. Its first displayable Background reading exposes a live partial summary immediately,
  later readings update it, and global tempo progress never hides an available summary. Folders therefore
  become ready independently within one generation.
- Tests cover direct/collapsed membership, replacement math including shared BPM keys, population
  standard deviation before and after replacement, confidence, Name fallback and invalid-BPM
  suppression, Interactive exclusion, independent partial readiness during pending/Building/tempo-running
  states, readiness reversing when the last displayable reading hides, listed subdirectory-only folders,
  known-empty folders, generation reset with an already-queued old reading, and pending versus unsupported
  indexes. Existing
  restore/tree assertions now distinguish intended folder-availability changes from browser-state
  changes. A real-composition test also proves a newly auditioned, not-yet-indexed file appears on its
  file row without changing the folder snapshot.

## ADR-0035 unit 2: consolidated state store

- `Ports.session_store` is now `Ports.state_store: Box<dyn StateStore>`; `Startup` gains
  `shelves_state: Result<ShelvesState, StoreError>` (the global `[shelves]` slice) next to the
  unchanged `session: Result<Option<Session>, StoreError>`. The composition root loads both
  slices (`StateKey::RootSession(root)`, `StateKey::Shelves`) and passes the `Result`s in; the
  writable rules are unchanged (save only after `Ok` or `Corrupt`, never after other errors),
  now tracked per slice (`session_writable`, `shelves_state_writable`).
- `App` owns `shelves_state: ShelvesState`. Every former `ShelfSet::last_used()` read moved to
  it: the `Action::AddToLastShelf` handler (a dangling name falls back to the picker), the
  `derive_view` badge, and `Picker::new`'s preselect (now a `last_used: Option<&ShelfName>`
  parameter). On `AddOutcome::Added` the app sets `shelves_state.last_used` and saves the
  `StateKey::Shelves` slice; deleting the last-used shelf clears it and saves the slice.
- Session saving is now push-based: `save_session()` hands the `RootSession(root)` slice to the
  store on every session-relevant change (cursor moves via `move_to`, expand/collapse in
  `activate`/`collapse_or_parent`, focus changes via `FocusNext`/`focus_row`, play-next cursor
  follow, search-reveal expansion, and shelf mutations via `shelves_changed`); the adapter
  debounces the disk write. `close()` saves the session and shelves slices, then calls `flush()`;
  all failures go to the status line.
- `ShelfPane`'s cursor is `Option<ShelfRowId>` (stable row identity) instead of a raw index.
  `rows(set)` derivation is unchanged; movement resolves identity against the derived rows.
  `retarget` keeps the cursor on its row by identity; a vanished member falls back to its shelf
  row and a vanished shelf to the first row (mirroring the tree's nearest-visible-ancestor
  restore). Behavior change vs. the old index clamp: after `d` removes the member under the
  cursor, the cursor lands on the shelf row, not the next member.
- Tests wire `sb_core::fakes::MemStateStore`; `tests/common` gains `session_key`,
  `stored_session`, `session_saves`, `stored_shelves_state`, `shelves_state_saves` helpers and
  `Setup::shelves_state`/`shelves_state_result` builders. New coverage: slice saves on cursor
  move / expand / focus change, no save on session-irrelevant actions, `flush()` on close,
  last-used slice saves on add and clearing on delete, picker preselect from the slice.

## ADR-0036 unit 3 (wire)

- `Ports.state_store` is now `Arc<dyn StateStore>` (was `Box<dyn StateStore>`) so the
  composition root can share one adapter with the frontend; `App::close`'s flush therefore also
  writes the frontend's pending UI slices. No behaviour change inside the core: it still saves
  only the `RootSession` and `Shelves` slices.
- `tests/common` wires `Arc::new(MemStateStore::…)`; `tests/restore.rs`'s
  `closing_leaves_other_roots_untouched` match gained the `Layout`/`Waveform` arms (the core
  never saves them — that is the frontend's job, ADR-0036).
- No new dependencies.

## ADR-0044: the tempo dialog's live sources

- `Ports.live_input: Box<dyn LiveInput>` (sb-core, ADR-0044); the composition root wires the
  real adapter or the unavailable stub. `Mode::TapTempo` carries the active `TempoSource`, the
  tap series, a count-capped wave ring (`LIVE_WAVE_CAP` = 4096 buckets ≈ 30 s at ~100/s), a
  30 s history ring of `(Instant, bpm, confidence)` (`LIVE_HISTORY_WINDOW`, hard cap 4096), the
  current reading, the notice, and the rate held when the dialog opened (the live-apply Esc
  revert).
- The dialog always opens in `Tap`. `ToggleLiveTempo` advances Tap→Live→LiveApply→Live;
  `SelectTempoSource` (the mouse mode selector) switches explicitly. Switch presses never record
  taps; the series survives switches. `Context::TapTempoLive` holds the live-source bindings
  (`t` back to tapping, `l` toggle, Enter, Esc); `contexts()` picks it for live sources.
- Capture lifecycle: `start()` only when crossing from Tap into a live source (Live↔LiveApply
  switches make no port calls); `stop()` when leaving the live sources or closing the dialog.
  Failures arrive as `AdapterEvent::LiveInputError` and become the notice while a live source is
  active; leaving the live sources clears it. Level/tempo events are ignored outside live
  sources (the port allows in-flight events after `stop`).
- Apply semantics: Enter in Tap/Live applies the snapshot rate (confident reading ≥
  `hold::MIN_CONFIDENCE` + usable `hold::bpm_at` track tempo, else closes without applying);
  Enter in LiveApply keeps the tracked rate; Esc in LiveApply reverts to the held rate. In
  LiveApply each confident reading applies `set_rate(matching_rate(bpm, track))` continuously;
  dropouts hold. All rate changes go through the existing `set_rate`.
- `derive_view` fills `Modal::TapTempo.source/live/notice/rate` per source; `live` is `Some`
  in live sources even before the first reading; key labels resolve via the active context.
- Tests: `tests/live_tempo.rs` (20 tests) against `FakeLiveInput` + `ManualClock`; the `H`
  harness gains `live_input`. `hold::MIN_CONFIDENCE` is now `pub(crate)` for the live floor.

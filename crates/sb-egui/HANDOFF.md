# sb-egui handoff (T7, T12, T14, T16, T17, ADR-0036 unit 2)

egui/eframe frontend. It renders `sb_core::ViewModel` and translates keyboard, pointer and
scroll input into `sb_core::Input`. It holds no application logic and computes no positions.

## Entry point

```rust
pub fn run(
    app: Box<dyn AppHandle>,
    wake: WakeSlot,
    options: Options,
    state: Arc<dyn StateStore>,
) -> sb_egui::Result
```

`NativeOptions` and `Result` are re-exports of `eframe`'s, so T8 needs no direct eframe dependency.
`run` installs `wake.set(|| ctx.request_repaint())` from the eframe creation context.

Demo: `cargo run -p sb-egui --example demo` runs the UI on `sb_core::fakes::DemoApp` (the `fakes`
feature comes from the dev-dependency, no `--features` needed), with a `MemStateStore` as the
state store.

## ADR-0036 unit 2 (ui): UI state behind the shared state store

- `Options` lost its `layout` and `waveform` fields; `run` gained the fourth parameter
  `state: Arc<dyn StateStore>` and returns `Result<()>` instead of `Result<(Layout, Waveform)>`.
- `Frontend::new` loads both slices at startup through `StateStoreExt` (`initial_state` in
  lib.rs): `StateKey::Layout` and `StateKey::Waveform`, each `.clamped()`. A missing slice or a
  load error falls back to `Default` with a `log::warn!`.
- `Frontend::show` saves on every change of the cells: a changed pane layout (pane/minimap drags)
  goes to `save_slice(StateKey::Layout, ..)`, a changed zoom or mode (zoom keys, `v`, gestures) to
  `save_slice(StateKey::Waveform, ..)`. Save errors are logged with `log::warn!`. The adapter
  debounces the disk writes; `AppHandle::close()` (called on window close) flushes through the
  shared adapter, so sb-egui never calls `flush()` itself.
- The payload types `Layout`, `Waveform`, `WaveMode` are unchanged; the `Rc<Cell<..>>` cells
  shared with `run`'s old return value became plain fields.
- Tests: the headless `Harness` now builds on `sb_core::fakes::MemStateStore` (in an `Arc`,
  clone-shared with the harness) instead of passing initial cells directly; new tests cover the
  zoom-change and mode-toggle `Waveform` saves, the pane-drag `Layout` save, a missing slice
  loading `Default`, and a load error falling back to `Default`.
- No new dependencies (`log`, `serde` and dev-dependency `toml` were already present).

## Modules

- `input.rs` holds the pure egui event to `Input` mapping (`route`, `wheel_seek`, `fraction_at`).
- `frontend.rs` holds `Frontend` (the `eframe::App`), layout, list virtualisation and scroll-follow.
- `waveform.rs` holds the min/max column reduction and the painter.
- `format.rs` holds display strings (time, stream properties, badge abbreviation).
- `frontend/tests.rs` holds headless UI tests: real egui passes over synthetic `RawInput`, no window, no GPU.

## T12 index status

- The status bar shows one latest index activity rather than cumulative coverage, persistence, and
  counter sections. `Building` renders `indexing · N dirs · N files · N errors`; once filename
  coverage is Complete, running tempo work replaces it with `BPM indexing <completed>/<total>`.
  A newer traversal takes precedence over an older generation's tempo cleanup. A healthy Complete
  index renders no label. Degraded coverage and locked/unavailable persistence remain warnings and
  use the warning colour; other activity uses weak text.
- Flags are allocated first. The index label gets a bounded child rectangle capped at 520 logical
  pixels and no more than the remaining width, so long counts truncate instead of escaping the
  window or displacing flags/transient text. This replaced a `set_max_width` approach that overflowed
  right-to-left layout at 600 px.
- The search prompt suppresses both index and transient summaries. Headless tests cover latest-
  activity replacement, idle warning/healthy states, flag/transient coexistence, search precedence,
  and measured galley shrinkage and bounds at 1200 versus 600 px.

## T14 search prompts and keys

- `f` routes the existing visible-row search prompt; `/` routes the whole-library prompt. The
  status line renders `f{text}_` or `/{text}_ · index|browser`, with the source derived from the
  current index coverage. Either prompt suppresses index and transient summaries. Long drafts
  elide from the front on UTF-8 boundaries, keeping the typed tail, cursor, and source visible.
- `h` is handled by the frontend as the hold-loop key, including `h + Left/Right` and `h + Enter`;
  it is not sent as an app collapse action. Backspace remains a named key and sb-app owns
  collapse/parent in both panes. WAVE_HELP and the app keymap help show the revised bindings.
- Headless tests cover both prompt kinds, text routing, source labels, prompt precedence, long
  Unicode drafts at 600 px, and the `h` hold/help behavior.

## Layout (spec §3)

- Bottom panel: status line, coloured by `Level` (info text, warn, error).
- Bottom panel above it: transport. Name, `m:ss.mmm / m:ss.mmm`, play state glyph, stream
  properties (`44.1 kHz · 24 bit · stereo · WAV`), `loop on/off`, `autoplay on/off`; below it a
  72 px waveform (min/max column per pixel, playhead line, "loading waveform…" while `peaks` is `None`).
- Right panel (resizable, 300 px default): Shelves pane. Shelf rows show expand marker, name,
  `★` for last-used, `(count)`; member rows are indented, missing members show `⚠ name missing`
  in the warn colour.
- Central panel: Tree pane with `root: <path>` header, virtualised rows (`ScrollArea::show_rows`),
  16 px indent per depth, `⏷`/`⏵` expand markers, `… loading` on directories being listed, and
  shelf badges (`⏺name`, abbreviated to 12 chars) right-aligned.
- The focused pane has a selection-coloured border; the cursor row is filled with the selection
  colour in the focused pane and a weak fill in the other.
- Modals (`egui::Modal`, dims and blocks the background): shelf picker (filter line, items,
  selected item highlighted, `1`…`9` quick-pick numbers while the filter is empty, `+ New shelf "x"`),
  confirm (the text only), help (keys / description grid from `view.help`).

## Input mapping

Keyboard events are removed from `RawInput` in `App::raw_input_hook`, before egui sees them, so
egui widgets never react to arrows, Tab, Space or Enter. They are dispatched one event at a time,
re-reading `view().modal` after each, so `s` followed by typed text in the same frame filters the
picker that `s` just opened.

| egui event | Picker closed | Picker open (text mode) |
|---|---|---|
| `Key` in `NAMED_KEYS` (arrows, PageUp/Down, Home/End, Enter, Esc, Tab, Backspace, Delete, Space), pressed or repeat | `Key(KeyPress(key, mods))` | same, except Space (it arrives as text) |
| `Key` letter or digit with Ctrl | `Key(Char(lowercase), ctrl)`, e.g. Ctrl+q, Ctrl+3 | same |
| `Key` letter or digit without Ctrl | consumed, nothing sent (the `Text` event carries it) | same |
| `Key` released | consumed, nothing sent | same |
| `Text(s)` | one `Key(Char(c))` per non-whitespace char, `shift` = `c.is_uppercase()`, `alt` from the modifier state | `Text(s)` |
| `Paste(s)` | consumed | `Text(s)` |
| `Copy`, `Cut` | consumed | consumed |
| waveform press / drag | `SeekToFraction(x / width)` clamped to 0..1, on press and on every new position while held | (modal blocks pointer) |
| `MouseWheel { unit: Point }` over waveform | `SeekByWidthFraction(-(dx + dy) / width)` | |
| `MouseWheel { unit: Line }` over waveform | `SeekLines(-(dx + dy))` | |
| `MouseWheel { unit: Page }` over waveform | `SeekByWidthFraction(-(dx + dy))` (a page is one width) | |
| wheel over tree / shelves | native `ScrollArea` scrolling, no seek | |
| row click | `SelectRow { pane, index }` | |
| row double-click | `Activate` (the first click already sent `SelectRow`) | |
| tree viewport height changes | `SetPageSize(floor(viewport / row pitch))`, only when the value changes | |

Letters come from `Text` because it honours the keyboard layout and Shift (`S`, `G`, `?`).
egui-winit sends no `Text` while Ctrl is held, which is why Ctrl chords come from `Key`.

Scroll sign: egui reports how content moves, so a wheel notch towards the user is `dy < 0`.
Negating the sum makes wheel-down and scroll-right forward, matching `SeekByWidthFraction`'s
"right/down positive". With natural touchpad scrolling that means swiping up or left moves
forward. `invert_scroll` in the core flips it.

## Redraw policy (ADR-0005)

- Wake-up from an adapter: `ctx.request_repaint()`, which runs one pass.
- Every pass: `App::logic` calls `tick()`, then `App::ui` renders `view()`.
- While `view().animating`: `request_repaint()` every pass, so the window redraws at the display
  rate (vsync). Otherwise egui only repaints on input and wake-ups (the idle test asserts a repaint
  delay above 1 s).
- Pointer inputs collected during a pass are dispatched at its end and request one more repaint
  so their effect shows next frame. Keyboard inputs are dispatched before the pass and show in it.
- `should_quit()` sends `ViewportCommand::Close`.

## Verification

`CARGO_TARGET_DIR=target/t14-egui cargo test -p sb-egui --all-features` passes 157 tests. The T12
Clippy command was clean; the final T14 workspace gate runs Clippy again on all targets/features.

Verified headlessly (real egui passes with synthetic input over `DemoApp`): key table and
modifier handling, text vs key routing, text mode, keys removed from egui's input, Ctrl+q,
quit closes the viewport, row click and double-click, waveform press/drag with clamping and
dedupe, wheel point/line over the waveform vs over the tree, page size reporting and resend on
resize, cursor kept in view after moving past the viewport, rendered text for tree, badges,
shelves, missing members, properties, status, flags, picker and help, continuous repaint only
while animating, and every symbol glyph present in the bundled fonts.

Not verified (needs a display; the sandbox has none):

- Nothing was looked at. Colours, spacing, panel proportions, glyph rendering and the waveform
  look are unchecked.
- The demo example compiles but was never run.
- Real winit input: that a Wayland touchpad produces `Point` deltas and a mouse wheel `Line`
  deltas (task T7 asks for this check), the scroll direction feel, key repeat while holding Down,
  and that `Text` arrives for letters on the user's layout.
- `egui::Modal` blocking pointer input behind it.
- That wake-ups from another thread repaint the window promptly.

## Known gaps

- The confirm modal shows only its text; the `ViewModel` does not say which keys confirm or
  cancel (see contract requests). `?` shows them if the core's help rows include them.
- Picker items cannot be clicked (no `Action` selects a picker index); keyboard only.
- Clicking a modal's backdrop does nothing.
- Shelf-pane row clicks map the same way as tree rows; there is no mouse expand/collapse beyond
  double-click `Activate`.
- Window title is fixed to `samplebrowser`; the root path is shown in the tree header instead.
- The library prompt's `index`/`browser` tag derives from current scan coverage. An adapter that
  reports `Complete` but rejects `Library::search` can therefore show `index` on a newly opened
  prompt even after the app has fallen back to visible rows for the current confirmed term. The
  composed filesystem adapter supports both operations, so this does not affect the real app.

## Deviations

- `run` takes a third `options: NativeOptions` argument (tasks.md shows two), so T8 controls window
  size and other eframe options.
- Glyphs differ from the spec mockup: `⏷`/`⏵` instead of `▾`/`▸` and `⏺` instead of `●`. egui 0.38
  bundles no symbol fonts unless `monochrome_emoji_fonts` is on, and even then `▾ ▸ ●` are missing.
  A test pins every glyph the UI draws to the bundled fonts.

## New dependencies

None. `egui` gets the `monochrome_emoji_fonts` feature in this crate's `Cargo.toml` (bundles
NotoEmoji and emoji-icon-font, already in `Cargo.lock` through `epaint_default_fonts`). T8 may
move the feature into `[workspace.dependencies]`. `log` stays declared but is unused.

## Contract requests

- Resolved in sb-core: `Modal::Confirm` carries `yes` and `no` key labels; the dialog shows them.

## T16: browser-row tempo

- Tree rows paint available file BPM in a fixed right-aligned column after shelf badges, so badge
  width cannot move the column. Signal tempo below the existing confidence floor and unknown tempo
  draw nothing; name-derived tempo keeps its `(name)` label. Sorting and selection are app-owned and
  unchanged.
- `format::file_tempo` is deliberately separate from the now-playing formatter: static rows never
  consult a tempo map or acquire a `· now …` suffix. A headless regression uses a conflicting map
  span to prove only file BPM is drawn.
- When filename coverage is Complete and `IndexStatus.tempo_running` is true, the status bar replaces
  filename progress and persistence details with only `BPM indexing <completed>/<total>`; library
  search continues to use that Complete snapshot. When tempo work drains, a healthy Complete index
  leaves no status label.
- Tests cover signal/name/unknown/unconfident rows, badge placement and cross-row BPM alignment, the
  map-suffix regression, and the exact `BPM indexing 7/34` status with stale filename/persistence
  sections absent. The targeted sb-egui suite passes 165 tests.

## T17: folder tempo rows

- Directory rows use `TreeRow.folder_tempo`, independently of the file-only `TreeRow.tempo`.
  `format::folder_tempo` renders exactly `indexing...` or `min-max BPM · avg N · stddev N`, reusing
  the file BPM rounding. The frontend shares the existing fixed right-edge trailing slot, so folder
  summaries and file tempos align and shelf badges remain to their left.
- The canned demo shows a direct-child summary on `kicks`. Format tests pin both strings, and a
  headless rendering test proves indexing/summary text and badge placement. The targeted suite
  passes 167 tests.

## T18: folder statistic pills

- `format::folder_tempo` now returns `FolderPills`: one neutral `indexing...` pill or three summary
  segments (`min-max BPM`, `avg N`, `σ N`). `PillStyle` measures representative content once per
  tree pass; visible rows paint right-to-left with fixed gaps and shared column widths. Text is
  optically centered horizontally, while logical line metrics keep baselines aligned vertically.
  Backgrounds account for tight glyph overhang, so long values expand rather than overflow. Row pitch
  grows for large configured pill fonts. T19 extends the renderer to file BPM and shelf badges.
- Range, average, and stddev use Sky, Green, and Peach text with translucent rounded backgrounds;
  indexing uses Subtext0. Headless tests inspect the emitted `RectShape`s for corner radii, colors,
  text containment, optical centering, shared baselines, cross-row alignment, badge placement,
  sample-boundary and long-value expansion, and large-font row containment. Default-font sigma
  coverage is pinned too.
- `[theme]` adds `pill_font` and `pill_font_size` (built-in monospace and 10 points by default).
  The dedicated egui family falls back to built-in monospace, not either UI family, and its size is
  not scaled by UI `font_size`. Config parsing, system-font resolution/fallback, composition-root
  round-trip, field-specific errors/warnings, and size independence are covered. The targeted suite
  passes 171 tests. T19 covers the remaining file and shelf pills.

## T19: file BPM and shelf tag pills

- `PillStyle` also measures Signal and Name file-tempo samples. File rows paint their existing BPM
  text as a Sky pill, preserving the confidence floor and `(name)` suffix; long values expand by the
  same tight-mesh rules as folder stats. Signal sample widths and right edges stay aligned across
  values and shelf badges.
- `paint_shelf_pills` renders each tree shelf badge as an independent Blue pill instead of one joined
  text string. Reverse painting preserves the original left-to-right visual order, fixed gaps prevent
  overlap, and measured bounds keep every badge left of the tempo pills without moving their column.
  The now-playing header, shelves pane, membership, and input behavior are unchanged.
- Headless tests cover file signal/name geometry, sample boundaries, long file-BPM expansion,
  independent badge geometry and visual ordering, badge/tempo separation, and 32-point containment
  for folder, file, and shelf pills. The targeted suite passes 173 tests.

## ADR-0044 decision 5: the tempo dialog's three tempo sources

- `Modal::TapTempo` renders through `tempo_dialog` (frontend.rs): one dialog, three sources.
  Tap keeps ADR-0043's rendering (heading, tap-count info line, pill from `tapped_bpm`); the
  live sources show the detected BPM, the capture waveform and the BPM-over-time plot, and the
  dialog grows from 420 pt to 540 pt max width (`TEMPO_MODAL_MAX_WIDTH_LIVE`).
- Mode selector row in every source: three clickable segments (Tap, Live, Live-apply), each a
  pill button in the `pill_button` pattern — key pill plus label inside one click target, active
  segment highlighted (Sky fill at `BUTTON_FILL_ON` plus an outline, inactive Subtext0 dim).
  Clicking pushes `Input::Action(Action::SelectTempoSource(source))` into the same `out` queue
  the rate fader and status buttons use, so pointer and keyboard paths send the same action.
  Segment ids are stable (`tempo_source_button_id`) for tests.
- The big BPM pill (`tap_bpm_pill`, now taking a `dim` flag) shows `live.bpm` in the live
  sources: dimmed placeholder until the first reading, tempo-sky when confident, dimmed
  (`gamma_multiply(0.45)`) while `live.confidence` is below `format::MIN_CONFIDENCE` — the same
  floor that hides low-confidence readouts in the tree rows (ADR-0033 presentation semantics).
- Info line per source (track BPM → rate · effective BPM), notice line in `warn_fg_color`
  whenever `notice` is `Some`, and a hints row per source built from the modal's
  tap/live_key/apply/cancel labels: tap `tap · live · apply · cancel`, live
  `tap mode · auto-apply · apply · cancel`, live-apply `tap mode · detect only · keep · revert`.
  Live-apply additionally shows the status line "auto-apply: the rate follows the detected beat".
- `live_capture_wave`: the last ~30 s of `live.wave` as scrolling min/max columns (raw
  `Painter::line_segment` per column, the waveform.rs column pattern copied, not `Picture`/
  `MidCache` — those stay file-typed), with a "listening…" placeholder while empty.
- `live_tempo_plot`: `live.history` as a line over a 30 s window (x from `age`, 0 at the right
  edge; y auto-ranged over the readings plus the track reference, min span 20 BPM), reading dots,
  and a dashed green horizontal reference at `track_bpm` labeled "track N.N BPM"; "no readings
  yet" placeholder while empty. Raw painter primitives, no new dependencies. Both widgets
  register stable ids (`live_wave_id`, `live_plot_id`) so tests can find their rects.
- Tests: new `TempoDialogApp` fixture constructs `Modal::TapTempo` directly with canned live
  data (the sb-app state machine is tested in sb-app). Nine new tests cover the selector labels
  and key pills, click-to-`SelectTempoSource` dispatch, active-segment highlight fills, per-source
  headings/hints/status line, placeholder vs reading, the confidence-floor dim (asserted via the
  text shape's fallback color), the notice, and shape-level waveform/plot assertions (column
  count, dashed reference segments, history path). Harness gotcha found here: an egui `Area`
  (thus every `egui::Modal`) needs ~3 frames to measure and center itself, `read_response` lags
  one frame, and the area's fade-in tints painted colors for its first ~0.2 s of egui time — the
  `settled` helper runs three extra frames before asserting rects or exact colors. Suite: 218
  tests pass (209 at HEAD + 9 new).

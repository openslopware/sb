# Plan: zoom locator (minimap under a zoomed waveform)

Hand-off brief. Read `CLAUDE.md`, `architecture/adr/0014-waveform-zoom.md`,
`architecture/adr/0015-zoom-from-player-pcm.md` first. Frontend only: everything lives in
`crates/sb-egui`, no `sb-core` contract change, no ADR.

Superseded in part: the minimap is shown at every zoom, see the 2026-12-22 amendment of ADR-0020.

## Behaviour

- While the waveform is zoomed in (the followed view shows fewer frames than the file), a
  minimap strip of fixed height (`MINIMAP_HEIGHT = 28.0`) appears directly below the main
  waveform. It shows the whole file's overview waveform, the visible range as a shaded window
  with an outline, and a playhead line.
- At whole-file zoom the minimap is hidden and the main waveform takes its height back. The main
  waveform never shrinks below `WAVEFORM_MIN_HEIGHT`.
- The main waveform shows the visible range's start and end time (`format::time`) in its bottom
  left and bottom right corners, weak text on a background-coloured backing so it stays legible
  over the wave. Only while zoomed.
- Click on the minimap seeks to `x / width` of the whole file (`Action::SeekToFraction`). Drag
  seeks continuously. Because the view follows the playhead, this moves the window too.
- While the pointer is held on the minimap the playhead bypasses smoothing (reset `Playhead`, as
  the main scrub does) and the main view follows directly. Releasing the minimap must not start the
  main view's release glide: `pane.scrub`/`pane.release` belong to the main waveform only.
- While the main waveform is scrubbed, the minimap window shows the held view (`visible`), not
  `following`.
- No new keys.

## Implementation notes

- `transport()` in `frontend.rs` (~line 515): decide `zoomed` from
  `pane.view.visible(position, file, width).frames < total` before allocating. The rect sizes
  must be known before `allocate_exact_size`, so compute zoomed state from the previous position
  if needed; one frame of lag on toggle is acceptable. Simplest: allocate the full height once,
  then split the rect (`split_top_bottom_at_y`) and give each part its own `ui.interact` id
  (`WAVEFORM_ID`, new `MINIMAP_ID`).
- Minimap picture: a second `Picture` in `WaveformPane`, drawn with
  `Sources { overview: np.peaks.as_deref(), pcm: None, mid: None }` and
  `Visible { start: 0.0, frames: total }`, so it always uses the overview. Cache it: redraw only
  when the path, the width, or the `Peaks` pointer changes (frame budget, see
  `waveform-rendering-lessons`: debug builds are slow).
- Painting: reuse `waveform::paint` for the minimap wave and playhead, then draw the window
  (translucent fill plus 1 px stroke, colour from the existing visuals / `theme.rs`). Put the
  window geometry in a pure function (visible range, total, rect → x range, at least 2 px wide so
  a deep zoom stays visible) and unit-test it.
- Time labels: a small helper in `waveform.rs` taking the rect, `Visible`, and rate; `Extent.rate`
  is always known while zoomed.
- Seeking on the minimap reuses `Visible::frame_at` with the whole-file view; dedupe repeated
  fractions while dragging like the main scrub does.

## Tests

- Window geometry: start, middle and end of file; minimum width; clamped to the rect.
- Minimap hidden at whole zoom, shown when zoomed (frontend test, if the harness in
  `frontend/tests.rs` can check this; otherwise test the pure "zoomed" predicate).
- Click on the minimap emits `SeekToFraction` with the whole-file fraction; click on the main
  waveform still maps through the zoomed view.
- Releasing a minimap drag leaves `pane.release` unset.

## Done when

`make check` green, then the user checks by eye with
`cargo run --release -- <sample dir>`: zoom in, the minimap appears with the window tracking the
playhead; click/drag in it seeks; zoom out to whole (`0`), it disappears.

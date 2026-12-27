# ADR-0014: Waveform zoom lives in the frontend; detail comes from range peaks

- Status: accepted; section "Detail comes from range peaks" superseded by ADR-0015;
  scheduling amended in implementation: range requests run on their own
  worker, concurrently with facet requests, so a zoom on a file still being analysed does not
  wait for tempo detection and neither kind delays the other; the zoom-state bullets of section
  "Frontend owns the view" (state per selected file, reset on a new file, frames-per-pixel unit)
  superseded by ADR-0016: one zoom stored as seconds across the width, kept across files,
  autoplay, play-next and restarts; the follow-rule bullet of section "Frontend owns the view"
  superseded by ADR-0042: the cursor stays at the centre unless in loop mode
- Date: 2026-12-21
- View: adr_0014 (`architecture/images/adr/adr_0014.png`)
- Builds on: ADR-0008 (point 6: range requests for zoomed waveforms), ADR-0002 (frontend owns
  presentation)

## Context

The user wants to zoom into the waveform down to single samples. While zoomed, the view follows
the playback cursor and keeps it centred, except near the start and end of the file, where the
view stops and the cursor moves. Zoom by bound wheel, scroll and pinch gestures, and by bound
keys. Selecting another file resets the view.

Two constraints shape it:

1. **The app core holds no UI logic.** The visible range, zoom factor and follow rule are
   presentation, like the pane height in ADR-0011, so they belong to the frontend.
2. **The overview cannot zoom far.** `Peaks` is 4096 buckets for the whole file: about 90 ms per
   bucket on a 6-minute song. Sample level needs data the overview does not have, for whatever
   range is on screen.

## Decision

**Frontend (`sb-egui`) owns the view.**

- State per selected file: frames per pixel (zoom) and the visible frame range. A new file (a
  different `now_playing.path`) resets to the full view.
- Follow rule: the visible range is centred on the playback position and clamped to the file, so
  near either end the view stops and the cursor moves. This holds whether playing, paused or
  seeking. Zoom is anchored on the cursor.
- Gestures over the waveform (current bindings in the sb-egui frontend):
  - zoom: a modified wheel (any unit), a vertical scroll in points, pinch;
  - seek: an unmodified wheel in lines, a horizontal scroll in points.
  The deepest zoom is a few pixels per sample; the shallowest is the full file.
- Zoom keys, handled by the frontend before key routing (current bindings in the frontend).
  They are free in the app keymap today; the frontend appends them to the help overlay.
- Seeks stay whole-file actions. A pointer press becomes `SeekToFraction` of the whole file computed from
  the visible range. A scroll seek scales `SeekByWidthFraction` by visible frames / total frames,
  so one width of scrolling moves by one visible width.

**Detail comes from range peaks (`sb-core`, `sb-analysis`).**

- `Analysis` gains `fn request_range(&self, path: &Path, region: Region, buckets: usize)`. The
  engine decodes only `region` (`Decoder::decode` with `range`, ADR-0008), reduces it to `buckets`
  mono min/max pairs with the same bucket rule as `Peaks`, and emits
  `AdapterEvent::RangePeaksReady { path, region, peaks: Arc<Peaks> }`. With `buckets >= frames`
  every bucket is one frame, so `min == max` is the sample value: sample level needs no other
  type.
- Range requests have their own latest-wins lane: a new one cancels the previous one. They run
  after the selected file's facet request, never in front of it, and are not cached.
- `sb-app` passes the request through (`Action::ShowRange { region, buckets }`) for the current
  file and keeps the latest answer for it in `NowPlaying.range_peaks`. It does not interpret
  ranges.
- The frontend draws from the overview while one overview bucket is no wider than a pixel's worth
  of frames, and requests range peaks only when zoomed past that. It asks for three visible widths
  around the view at one bucket per pixel (one bucket per frame at sample level), draws the
  overview until the answer arrives, and asks again when the view leaves the middle width. Below
  one frame per pixel it draws the samples as a line with sample dots.

## Consequences

- Zoom to sample level on any file. Each re-request decodes about three screen widths of audio:
  a few ms at deep zoom, up to the cost of a whole-file decode just past overview resolution on a
  long song.
- During playback at deep zoom the view moves fast and re-requests often; the lane's latest-wins
  keeps only the newest in flight, and the overview fills any gap.
- `sb-core` gains one port method, one event and one action; the app gains one pass-through
  field. No zoom state or rule enters the core, so a TUI would implement its own view.
- The zoom keys live outside the keymap, so they are not rebindable once the keymap is
  configurable. Acceptable for four keys; revisit with rebinding.
- Region editing (ADR-0008 follow-ups) can reuse the same range peaks.

## Alternatives considered

- **Zoom state in the app core (`ViewModel` visible range, zoom actions):** puts presentation
  into the core. Rejected by the user.
- **Full-resolution samples inside the `Peaks` facet:** one mechanism, instant zoom, but 2 to 4
  bytes per frame per cached file: about 50 to 100 MB for a 10-minute song, times up to 256 cached
  files.
- **A multi-level peaks pyramid in the facet:** sharp down to its finest level cheaply, but stops
  short of sample level, so range requests would be needed anyway.
- **Read samples from the player's in-memory decode (ADR-0009):** no decode, but it couples the
  waveform to playback state and adds a read path into the player port for a display concern.

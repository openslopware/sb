# ADR-0015: Zoomed waveform detail comes from the player's decoded audio

- Status: accepted; amended: the mid-resolution level grows from the decoded audio, at most about
  2 ms of UI time per frame, instead of in one pass once decoding completes (one pass measured
  42 ms in release and 617 ms in debug for 6 minutes of stereo)
- Date: 2026-12-21
- View: adr_0015 (`architecture/images/adr/adr_0015.png`)
- Supersedes: ADR-0014, section "Detail comes from range peaks" (the frontend-owned view stays)
- Amends: ADR-0009 ("the in-memory buffer belongs to the player alone")

## Context

ADR-0014 fetched zoomed detail by decoding the visible range on demand. In use, close zoom during
playback is jittery: the view keeps falling back to the coarse overview and the picture changes
shape when detail arrives. Measured (release build, this machine):

| Range request | Time |
|---|---|
| FLAC song, 3,000 to 3,000,000 frames, any offset | about 215 ms each |
| WAV loop, 3,000 frames | 3 ms |
| Whole-file decode of the same FLAC | about 250 ms |

Every range request builds a pipeline and seeks, which for compressed files costs nearly a full
decode. At close zoom the frontend re-requests after half a screen width of playback, which is
tens of milliseconds, so detail always arrives late.

The player (ADR-0009) already holds the whole file decoded in memory: interleaved `f32` at the
file's native rate (`uridecodebin ! audioconvert ! appsink`, no resampling), so its frames are the
file's frames (ADR-0008). ADR-0014 rejected reading from it to keep the waveform independent of
playback; the measurement shows the independent path cannot keep up.

## Decision

**The player shares its decoded audio, read-only, without copying (`sb-audio`, `sb-core`).**

- `sb-core` gains `Pcm`: a cheap-to-clone, immutable snapshot of decoded audio. It holds the
  rate, the channel count, the frames decoded so far, whether decoding is complete, and the samples
  as a list of shared, frozen chunks (`Arc<[f32]>`). It offers read access by frame range and
  nothing toolkit- or backend-specific.
- `Player` gains `fn pcm(&self) -> Option<Pcm>`: a snapshot of the loaded file's audio so far;
  `None` before the first decoded buffer.
- The player's deck stores samples in append-only chunks (a fixed number of frames each). Full
  chunks are frozen and shared; a snapshot clones the chunk list plus a copy of the partial tail
  chunk. Playback reads through the same chunks, so there is still one copy of the audio.

**The app passes it through (`sb-app`).** Each tick it reads `player.pcm()` for the current file
into `NowPlaying.pcm`, as it already reads the position. It does not interpret it.

**The frontend draws from it (`sb-egui`).** The view (zoom, follow rule, gestures, keys) stays as
ADR-0014 decided.

- Wide zoom draws from the overview `Peaks` facet, as now.
- Once the audio is complete, the frontend builds a mid-resolution level for the file once: mono
  min/max per 256 frames (about 0.5 MB for 6 minutes), kept only for the current file.
- Between the overview's resolution and 256 frames per pixel it draws from that level; below 256
  frames per pixel it reads the samples of the visible range directly (at most 256 frames per
  column). Below one frame per pixel it draws the sample line, as now.
- While the audio is still decoding, the decoded part is drawn in detail and the rest from the
  overview.

**Range requests are removed:** `Analysis::request_range`, `AdapterEvent::RangePeaksReady`,
`RangePeaks`, `Action::ShowRange`, `NowPlaying.range_peaks`, the engine's range worker and the
frontend's request logic.

## Consequences

- Close zoom during playback draws from memory every frame: no requests, no late data, no
  fallback once the file is decoded (about 250 ms after selection for a 6-minute FLAC in release).
- Detail shows exactly the samples being played.
- Memory: no second copy of the audio; the mid-resolution level adds about 0.5 MB per 6 minutes
  for the current file only.
- The zoomed waveform depends on the player having loaded the file. A file the player cannot
  load shows the overview only.
- The deck's storage changes from one growing `Vec` to chunks. Playback, seeking and gapless loops
  read through the chunks; the player conformance kit guards them.
- Removing range requests deletes the range worker and its scheduling, which ADR-0014's amendment
  had to add.
- Region editing (ADR-0008 follow-ups) reads the same `Pcm`.

## Alternatives considered

- **Keep range requests, prefetch by time and keep stale detail:** hides some gaps, but each
  request still costs about 215 ms on compressed files, so fast scrolling at close zoom stays
  behind.
- **A whole-file mono copy cached in the analysis engine:** fast after one decode, but duplicates
  audio the player already holds (about 100 MB for a 10-minute file).
- **A copy of the player's samples per request through the app:** simple, but copies up to the
  whole file per zoom change.
- **A finer `Peaks` facet (multi-level pyramid):** sharp to its finest level, but cached for up to
  256 files and still not sample level.

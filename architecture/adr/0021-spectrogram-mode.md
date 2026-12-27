# ADR-0021: The zoomable waveform has a spectrogram mode

- Status: accepted
- Date: 2026-12-21
- View: adr_0021 (`architecture/images/adr/adr_0021.png`)
- Builds on: ADR-0015 (the frontend reads the player's decoded audio), ADR-0016 (`[waveform]` in
  `state.toml`)

## Context

The zoomable waveform shows amplitude only. To see what plays where (kick against bass, hats,
vocal formants) the user wants a togglable alternative for that view: a spectrogram, time across,
frequency up, colour for loudness. The minimap stays as it is (ADR-0020).

Measured with `rustfft 6.4.1` (already a workspace dependency of the tempo analyzer), 6 minutes
of mono at 44.1 kHz, 2048-sample Hann window, hop 512:

| | Release | Debug |
|---|---|---|
| Whole-file transform, 31,004 columns | 228 ms (7.3 µs per column) | 8.5 s (275 µs per column) |
| One 3000 × 400 picture from the stored columns | 4.2 ms | 25 ms |
| Storage, 1025 bins at one byte | 31 MB | |

The player already holds the file's decoded audio as `Pcm` (ADR-0015); 6 minutes of stereo is
about 127 MB.

## Decision

**The frontend computes and draws it (`sb-egui`); no contract changes.**

- Once the current file's `Pcm` is complete, a background thread computes its spectrogram: the
  channels mixed to mono, 2048-sample Hann window, hop 512 frames, magnitude in dB quantised to one
  byte over a fixed range, folded into 256 bands spaced logarithmically from 20 Hz to the file's
  Nyquist frequency (about 8 MB for 6 minutes). It is kept for the current file only and replaced
  when the file changes, like the mid level. The thread never blocks a UI frame; until it finishes
  the view shows "analysing…" over the background.
- The view (zoom, follow rule, gestures, keys, minimap, playhead) is the one ADR-0014 and
  ADR-0015 decided. Columns are anchored to the file as in the waveform, so scrolling moves the
  picture instead of re-binning it.
- A pixel column covering several transform columns shows the loudest of them per band. Below one
  hop per pixel (about 12 ms at 44.1 kHz) columns are stretched; a spectrogram has no finer time
  detail at this window.
- Colour is a fixed perceptual ramp from black through purple and orange to pale yellow
  (magma-like), not taken from the theme, as the minimap's band colours are fixed (ADR-0020).
- The picture is rebuilt into one texture every frame. Caching file-anchored tiles is deferred
  until jank is seen.

**Toggle.** A bound key switches the zoomable view between waveform and spectrogram (current
bindings in the sb-egui frontend). Like the zoom bindings,
the frontend owns it. The mode is saved as `[waveform] mode = "waveform" | "spectrogram"` in
`state.toml` next to `zoom_seconds` (ADR-0016), so it survives restarts; the default is
`waveform`.

**Debug builds.** `[profile.dev.package.rustfft]` and `[profile.dev.package.sb-egui]` get
`opt-level = 3` in the root `Cargo.toml`, so `make run` stays usable (the unoptimised picture
alone costs 25 ms per frame).

## Consequences

- Release: the spectrogram is ready about 0.25 s after the audio finishes decoding for a 6-minute
  file; drawing costs about 4 ms per frame at 3000 px wide.
- Memory: about 8 MB per 6 minutes, current file only.
- `sb-egui` gains `rustfft` as a dependency.
- Debug builds of `sb-egui` compile slower and step worse in a debugger.
- Close zoom in spectrogram mode looks blocky by design.
- A file the player cannot load shows no spectrogram, as it shows no zoomed detail.
- The tui frontend, if built, decides its own rendering; nothing here is shared.

## Alternatives considered

- **Cached file-anchored tiles from the start:** smooth scrolling at no per-frame cost, about
  twice the work. Deferred until the per-frame picture is seen to jank.
- **A `Spectrogram` facet from the analysis engine:** cached on disk per file, but 8–31 MB per
  file and needs a decode the player already did.
- **Growing the transform under the 2 ms per-frame budget, like the mid level:** about 2 s in
  release but over a minute in debug; a thread costs no frame time.
- **Mel or linear frequency scale:** mel is close to log with more room for mids; linear spends
  the upper half on hiss.
- **Left and right channels in separate halves:** doubles the picture for little gain on mostly
  centred samples.
- **Colours from the theme:** a ramp must stay perceptually ordered, which theme palettes are not
  built for.
- **A shorter hop for the visible stretch at close zoom:** sharper in time but a second
  transform path; revisit if close zoom matters.
- **Frequency-coloured waveform (bass, mid, treble tint):** cheaper, but not an alternative view;
  stays in the backlog.

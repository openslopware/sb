# ADR-0019: The minimap draws RMS loudness, scaled to the file's loudest column

- Status: accepted; superseded by ADR-0020 before release: full-band RMS stays flat on
  bass-heavy masters, so the minimap draws per-band loudness instead.
- Date: 2026-12-21
- View: adr_0019 (`architecture/images/adr/adr_0019.png`)
- Extends: ADR-0006 (`Peaks` facet), ADR-0015 (overview level)

## Context

The minimap under a zoomed waveform draws the `Peaks` overview as min/max columns. On a heavily
compressed master nearly every bucket reaches about ±1, so the strip is a solid bar: breakdowns,
drops and builds cannot be told apart, which defeats the strip's purpose of finding a part of the
song. `PeakBucket` carries only sample extremes, so nothing about loudness reaches the frontend.

## Decision

- `PeakBucket` gains `rms: f32`, the root mean square of the bucket's mono samples, in
  `0.0..=max(|min|, |max|)`. A bucket of silence has `rms == 0.0`.
- Buckets of one level are equally wide (within one frame), so a consumer combining adjacent
  buckets takes the root of the mean of their squares, unweighted. Columns built from PCM in the
  frontend (mid level, raw frames) fill `rms` the same way, so the type means one thing everywhere.
- `sb-analyzer-peaks` accumulates a sum of squares and a frame count per cell; both add when
  cells merge, so the hinted and the pyramid paths stay exact as before. Provider version `2`.
- The minimap draws only the RMS band, symmetric about the centre line, with its height scaled
  so the file's loudest drawn column fills the strip. A silent file draws the centre line only.
- The main waveform, overview and zoomed alike, keeps drawing min/max.

## Consequences

- Sections differing by a few dB of RMS show as clearly different heights on the strip, however
  loud the master: on a brickwalled track the body fills the strip and a breakdown at half the
  RMS shows at half height.
- The strip no longer shows absolute level: a quiet file and a loud one both fill it. The main
  waveform still shows peaks against full scale.
- A track with one short loud hit has the rest scaled down by it. Not observed yet; a percentile
  instead of the maximum would be the remedy.
- Every producer and test fixture of `PeakBucket` (fakes, demo data, tests) gains the field.
- `PeakBucket` grows from 8 to 12 bytes; the overview holds a few thousand buckets per file.

## Alternatives considered

- **RMS against full scale (linear):** simplest, but a compressed master varies between about
  0.15 and 0.35 RMS, a few pixels on a 28 px strip.
- **RMS in dB with a floor near -30 dB:** most contrast in quiet passages, but intros, outros and
  fades take most of the height, and the floor is a tuning constant.
- **Frequency-coloured overview** (low/mid/high energy as colour): separates sections best, but
  needs a filter bank or FFT in the analyzer and a new facet. Kept as a follow-up feature in the
  backlog; done in ADR-0020.
- **RMS computed in the frontend from the player's PCM:** no contract change, but PCM exists only
  while the file plays and is decoded, and the strip should be right as soon as the overview is.

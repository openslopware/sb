# sb-analyzer-peaks (T3b) handoff

## Done

- `PeaksAnalyzerFactory { buckets: NonZeroUsize }` implements `AnalyzerFactory`. Provider id
  `peaks`, version `1`, `Cost::Cheap`, produces `[FacetKind::Peaks]`.
- `PeaksAnalyzer` takes `AudioSpec::MONO` and returns `FacetValue::Peaks`. `frames` is the
  number of frames it counted. The input is never resampled, so counted frames are source frames.
- Bucket mapping. Frame `k` belongs to bucket `floor(k * len / frames)`, with
  `len = min(buckets, frames)`. A file shorter than `buckets` gets one bucket per frame. An empty
  stream gets no buckets and `frames: 0`. No bucket is ever empty.
- Two accumulators run side by side.
  - Hinted. Buckets are laid out from `AudioProps.frames`. The result is used only when the
    counted frames equal the hint, and it is exact.
  - Cells. A power-of-two pyramid of at most `32 * buckets` cells; adjacent pairs merge when it
    fills up. It is used when the hint is missing, zero or wrong. It is exact for files of up to
    `32 * buckets` frames. For longer files, a bucket boundary can shift by less than 1/16 of a
    bucket.
- Results do not depend on block size: all state advances per sample.

## Tests

`tests/peaks.rs` drives the analyzer through the trait with `sb_core::signals`. The tests cover
sine amplitude, silence, impulse bucket placement at boundary frames, exact equality with a
reference built from the bucket definition, files shorter than `buckets`, an empty stream,
wrong or missing hints, long streams without a hint, and block sizes 1, 64 and 4096.

## Known gaps

- Samples outside `-1.0..=1.0` (for example, lossy decoder overshoot) pass through unclamped.
  The interchange contract puts the decoder in charge of range.
- NaN samples are ignored by min/max. A bucket made only of NaNs would come out as
  `{min: inf, max: -inf}`.

## Deviations

None. No new dependencies.

## Contract requests

- `sb-core` `Peaks` doc: "bucket `i` covers frames `[i * frames / n, (i + 1) * frames / n)`" can
  be read as integer (floor) bounds or real-valued bounds. When `n` does not divide `frames`, the
  two readings disagree at boundary frames. This crate uses the real-valued reading, under which
  frame `k` is in bucket `floor(k * n / frames)`. That matches the spec's click-to-seek mapping,
  `round(fraction * N)`. Proposal: state that formula in the doc. The doc should also say that
  `n <= frames`, so no bucket is empty.

# sb-analyzer-tempo (ADR-0012) handoff

## Done

- **Realtime API (ADR-0044 decision 4)**: `pub mod live` exposes `LiveTempo` (`new`,
  `push(&[f32])` mono 44.1 kHz any block size, `reading() -> Option<LiveReading>`) — the batch
  stages reused incrementally on the same lattice: `OnsetDetector` (drained via the new
  `drain_values` so long captures stay bounded), the adaptive threshold finalized per value
  once its ±8 context exists (computed by `adaptive_threshold` itself over the context slice,
  so values are identical to batch), the comb filterbank per completed 512-value window every
  128 values, a sliding Viterbi decode over the last 16 windows, and fractional refine on the
  last 4096 thresholded values up to the completing window's end — the reading is a pure
  function of the window index, so block splits give identical readings. First reading with
  the first scorable window (~6.04 s = 520 detection values), updates every ~1.5 s; confidence
  = salience × stability over the recent windows; `None` while the recent windows hold no
  evidence. Visibility changes: `period::WINDOW`/`WINDOW_HOP`/`THRESHOLD_SPAN` made
  `pub(crate)`; nothing else. Batch behavior unchanged (provider version stays `5`; the batch
  tests pass unmodified).
- `TempoAnalyzerFactory { pub snap_loops: bool }` implements `AnalyzerFactory`. `Default` has
  `snap_loops: true`. Provider id `tempo`, version `5`, `Cost::Moderate`, produces
  `[FacetKind::Tempo]`.
- `TempoAnalyzer` takes `AudioSpec { rate: Some(44_100), channels: Channels::Mono }`. `process`
  streams the PCM into the onset detection function and keeps nothing else: one `f32` per
  512 frames, plus a 1024-sample frame buffer and the last two spectra's magnitudes and phases.
  Every value depends only on the samples, so any block split gives the identical facet.
- `finish` returns `Facet { value: FacetValue::Tempo(Tempo { bpm, basis: Basis::Signal, map }),
  confidence: Some(c) }` with `c` in `0.0..=1.0` for every completed estimate, including `c < 0.1`
  (ADR-0033). These successful facets are cached; frontends still hide unreliable values. Genuine
  failures remain errors and retryable:
  - `too short to detect a tempo: 1.50 s, needs 2.00 s (two beats at 60 BPM)`;
  - `no onsets to detect a tempo from: the audio is silent or steady`;
  - `no tempo: onsets never repeat at a beat period`.
- Loop snap (when `snap_loops`): duration is counted frames / 44100. When it is within a quarter
  beat of `N` beats at the detected tempo, `N` a multiple of 4 and at least 4, the BPM becomes
  `N * 60 / duration`.
- `examples/corpus.rs` runs the analyzer through the trait over a labelled corpus and prints
  per-file results, totals per class and per directory, and analysis time per minute of audio.

## Papers

Implemented from these descriptions only. No implementation's source was read.

- C. Duxbury, J. P. Bello, M. Davies, M. Sandler, "Complex domain onset detection for musical
  signals", DAFx 2003.
- J. P. Bello, C. Duxbury, M. Davies, M. Sandler, "On the use of phase and energy for musical
  onset detection in the complex domain", IEEE Signal Processing Letters 11(6), 2004.
- M. E. P. Davies, M. D. Plumbley, "Context-dependent beat tracking of musical audio", IEEE
  Transactions on Audio, Speech and Language Processing 15(3), 2007.
- A. M. Stark, M. E. P. Davies, M. D. Plumbley, "Real-time beat-synchronous analysis of musical
  audio", DAFx 2009.

## Algorithm and data shapes

1. Detection function (`onset.rs`, Duxbury 2003, Bello 2004). Periodic Hann frames of 1024,
   hop 512. Each bin is predicted from the two frames before it: the magnitude of frame `n-1`,
   the phase advanced by the last phase step. The value is the summed distance between observed
   and predicted bins, over bins whose magnitude did not fall. Shape: `Vec<f32>` at 86.13 Hz.
2. Adaptive threshold (`period.rs`, Davies 2007). Subtract a centred 17-sample moving mean,
   half-wave rectify.
3. Per-window observations (`period.rs`, Davies 2007). Windows of 512 values (5.9 s), hop 128
   (1.5 s). Per window: centre, unbiased autocorrelation, divide by the variance, then a comb
   filterbank over periods 22..=86. Element `p` of period `t` is the largest coefficient within
   `p*t ± (p-1)`, and the output is the mean of the four elements. Shape: one `Vec<f64>` of 65
   values per window, each an autocorrelation coefficient.
4. Viterbi (`viterbi.rs`, Stark 2009). States are the integer periods 22..=86. Observation: the
   comb output times the Rayleigh prior, normalised per window, floored at 1e-6, in logs.
   Transition: `-(Δperiod)² / (2σ²)` with `σ = period / 16`. Shape: one state per window.
5. Refinement. The most frequent decoded period, searched ±1 sample in steps of 1/256 for the
   fractional period whose multiples best line up with the autocorrelation of the whole centred
   stream (lags up to half the stream, at most 2048).
6. Confidence: `salience × stability`, both in `0..=1`. Salience is the comb output at the
   period (±1 sample), averaged over windows: how strongly the onsets repeat at its multiples.
   Stability is the fraction of windows whose own best period, without the decoder, lies within
   one sample of the result.
6a. Duple preference (ADR-0018). When the comb output near two thirds of the refined period is at
   least as high as at the period, two thirds of it becomes the period, refined again: eighths
   that group equally in twos and threes read as the faster, duple tempo instead of whichever
   grouping the prior prefers. Map windows reading the file's triple grouping (3/2 of the chosen
   period, within 2 %) follow; windows never decide this on their own, since a single window's
   comb tips either way by a few percent. The comb favours whole-sample lags, so tests use beats
   of whole detection samples (161.5 and 172.3 BPM).
7. Every completed estimate returns `Ok(Facet)` with its confidence, including below 0.10
   (ADR-0033). Loop snap applies to the overall BPM as above; confidence does not turn a completed
   estimate into an error. The existing engine/persistent store caches the facet, while frontend and
   hold-loop confidence floors keep unreliable values hidden and unused.
8. Tempo map (ADR-0017). The window likelihoods are decoded a second time with the transition
   floored at `SWITCH_COST` (-7), so a jump between tempos costs a constant instead of growing
   with its size; uncapped, a 90 → 140 BPM change reads as a glide through tempos never played.
   Each window's period is refined within the window (lags up to 256), one span per window,
   starting halfway between window centres, converted to source frames with the rate from
   `begin`. Span confidence is the window's comb output at its period. The loop snap does not
   apply to spans. On the corpus, 3 of 627 spans differ from their file's BPM by more than 2 %
   at confidence 0.1 or more.
9. Beat grids (ADR-0034, `beat.rs`). Per window, the phase in `[0, period)` whose grid sums the
   most thresholded onset energy (32 coarse candidates, fine search at 1/64 sample, parabolic
   refinement), decoded in order with a continuity pass: a window keeps the previous phase
   (wrapped into its period) when it scores within `HYSTERESIS` (10 %) of its own best, so grids
   stay continuous across span boundaries; genuine section changes still re-anchor. Phase
   confidence maps the score contrast above `CONTRAST_FLOOR` (2) onto `0..=1`; the emitted
   `BeatPhase.confidence` folds span salience times phase confidence. Spans carry
   `beat: Option<BeatPhase>` (offset in source frames from the span start to its first grid beat);
   `TempoMap::beats` in `sb-core` yields the grid beats in a frame range. Measured on synthetic
   click tracks: within 10 ms worst case of the true clicks, mean under 3.5 ms; on the corpus,
   +0.29 mean onset-energy alignment above random phase on usable files, +0.04 on no-beat
   material. Known limits: edge windows place the first/last beat up to ~1 sample off, occasionally
   just outside the file; half/double tempo readings put markers at the wrong density.

## Constants

| Constant | Value | Justification |
| --- | --- | --- |
| `FRAME`, `HOP` | 1024, 512 | ADR-0012. 23.2 ms frames, 11.6 ms resolution, 50 % overlap. |
| Window | periodic Hann | Sums to a constant at 50 % overlap, so every sample counts equally. |
| `RESIDUE` | 1e-3 | Frames whose deviation is under 0.1 % of their magnitude hold no onset. A steady tone's rounding residue is about 1e-6 and repeats with its phase step. Real attacks are percent-level. |
| `MIN_PERIOD`, `MAX_PERIOD` | 22, 86 | 234.9 to 60.1 BPM: one octave either side of 120 BPM. Covers slow loops and drum and bass. Slower tempos read at double, faster at half. |
| `WINDOW` | 512 (5.9 s) | Holds four comb elements of the longest period (lag 347), leaving at least 165 products per unbiased lag. |
| `WINDOW_HOP` | 128 (1.5 s) | Tracks tempo change at 1.5 s, windows overlap by three quarters. |
| `THRESHOLD_SPAN` | 16 (186 ms) | Shorter than the shortest period, so beats do not raise their own threshold away. |
| `COMB_ELEMENTS` | 4 | The period and three multiples: one 4/4 bar at the beat period. |
| Element span | `2p-1` lags | Timing spread grows with the multiple. |
| `PRIOR_MODE` | 43.07 (120 BPM) | The paper's centre of popular tempos. Measured alternatives below. |
| `TEMPO_DRIFT` | 1/16 | σ is at least 1.4 samples at the shortest period, so neighbouring integer states that straddle a fractional period cost little. An octave or 3/2 jump costs 8σ or more, so the octave is chosen jointly for the stream. |
| `LIKELIHOOD_FLOOR` | 1e-6 | One window without evidence for a period cannot veto it. |
| `REFINE_HORIZON` | 2048 (23.8 s) | 47 multiples at 120 BPM resolve 0.02 samples (0.05 BPM). Longer lags blur under drift and cost linear time. |
| `REFINE_STEP` | 1/256 sample | Finer than the resolution of the at most 93 multiples. |
| `MIN_ONSETS` | 172 (2.0 s) | Two beats at the slowest candidate tempo. |
| `SNAP_TOLERANCE_BEATS`, bar | 0.25 beat, 4 beats | ADR-0012 said 2 %; a relative tolerance let 30 s at 174 BPM (87 beats) snap to 176. Counted in beats, long files only snap when the reading is already on the bar grid. |

## Deviations from the papers

Each change below came from evidence, not from a single file.

- Unnormalised transitions. Normalising each Gaussian row makes short periods cheaper to stay
  in (narrower means taller), about 0.7 nats per window at period 22 against 43. Over 40 windows
  that outweighed the prior, and drones and pads read at about 240 BPM.
- Rectified detection function: only bins whose magnitude did not fall. Releases and decays do
  not start beats. On the corpus the lowest confidence of a correct reading rose from 0.01 to
  0.18 and the median of wrong readings fell from 0.18 to 0.12.
- Residue gate (`RESIDUE`): steady 440 Hz and 1 kHz tones read as confident beats without it.
- Max inside comb elements instead of the mean. The mean divides a peak by the span width, so the
  one-bar element counts a seventh of the one-lag element. Fixed three loops read at 4/3 (agogo,
  tamborim, percussion delay) and lost no beat-driven file.
- Centred, variance-normalised autocorrelation. The thresholded function is non-negative, so its
  mean put a floor under every lag, about a third of the peak on a 70 BPM click track in noise.
  The comb's 70-over-140 contrast fell to 1.31 to 1.51, under the prior's 1.51 preference for 140.
  Centred, it is 1.54 to 1.83. Dividing by the variance turns the comb into a coefficient, which
  is the salience.
- Refinement (step 5) is not in the papers. Integer periods are 2.8 BPM apart at 120 BPM, so the
  ±0.5 BPM requirement needs it.

## Tests

- `tests/tempo.rs`, 20 tests through the trait with `sb_core::signals`: factory version 5 and input
  spec; clean/noisy click tracks, block-size independence, loop snap, map timing/source frames and
  duple handling; genuine too-short, silence and steady-tone errors; clicks outscore white noise;
  beat grids land on the clicks (clean, shifted first beat) and noise grows no confident grid.
  Mixed-tempo noise and pure noise without a steady section complete below confidence 0.1 and return
  a finite BPM plus a nonempty map instead of failing (ADR-0033). The targeted suite passes 20
  integration tests plus the 16 unit tests below.
- Unit tests, 16, over the pure stages: detection-function framing, silence, click placement,
  steady tones; threshold, windows, comb peak at the pulse period, prior mode, fractional
  refinement; Viterbi path choice; beat phase recovery, offset definition, flat-stream confidence
  and the continuity pass (`beat.rs`).
- Measured precision on 30 s click tracks, clean and noisy: at most 0.015 BPM off.

## Corpus results

`CARGO_TARGET_DIR=target/u3a cargo run --release -p sb-analyzer-tempo --example corpus --
target/tempo-corpus/truth.tsv`, 76 files, snapping on for whole files only. This table and the
iteration log below are historical provider v3 results collected with the former low-confidence
error gate; they were not rerun for v4. Under ADR-0033, completed low-confidence readings now return
`Ok(Facet)` and are cached, while the genuine errors listed above remain failures.

| Set | Files | match | double | 3/2 | other | failed |
| --- | --- | --- | --- | --- | --- | --- |
| All | 76 | 29 | 5 | 1 | 9 | 32 |
| Beat-driven (drums, percussion, songs) | 30 | 24 (80 %) | 4 | 0 | 2 | 0 |
| Stems, vocals, drones | 46 | 5 | 1 | 1 | 7 | 32 |

| Directory | match | Rest |
| --- | --- | --- |
| Spacey Koala (two albums, 60 s excerpts) | 11/11 | |
| Chillaholic (excerpt) | 1/1 | |
| SL Brazilian Lounge | 7/9 | vibraslap other, whistle failed |
| SL Chillwave | 6/16 | drums 5/6, hi-hats at 4/3; pads and bass mostly failed |
| SL Bossanova Kit | 0/4 | all read 140 for a named 70 |
| SL Soul Vocals | 4/18 | 9 failed, the rest wrong |
| SL Ambient Drones | 0/17 | 16 failed, 1 wrong |

Notable failures and my read:

- Bossanova kit, 70 named, 140 read, confidence about 0.6. The comb gives 70 and 140 nearly
  equal evidence (0.98 to 1.00 against 0.86 to 1.00). The 120 BPM prior prefers 140 by 1.51. The
  songs show the mirror case: 68 and 136 tie, and the prior must pick 136. A prior at 100 BPM gets
  2 of the 4 bossa files right and halves a 142 BPM song. So this is a genuine half-time reading,
  not a tuning gap.
- c034, Chillwave hi-hats, reads 105.5 for 79 (4/3) at confidence 0.89. A dotted-eighth pattern.
- c029, a 4.6 s vibraslap, reads 224.7. Too few hits for a period.
- c075 reads 129.00 against a named 128, while every other song reads an exact integer. The file
  is 320.000 s, exactly 172 bars at 129, so the name may be wrong.
- Vocals and pads: most fail below the threshold, the rest read wrong. The whistle (c030) and one
  vocal (c062) are correct readings that the threshold fails at 0.07 and 0.06.

Iteration log (all 76 files): baseline 21 match; transition fix 29; rectified 30; max-pooled comb
34; centred comb, coefficient confidence and the 0.10 threshold 29. The last step was needed for
the 70 BPM click track in noise. It kept beat-driven files at 24/30 and turned several
low-confidence stem readings into failures. Tried and dropped: prior mode 110 (gains only drones at
confidence under 0.06, and halves the 174 BPM click track), 100 (two bossa files right, one
142 BPM song halved) and 130 (fewer matches); a whole-bar loop prior when snapping (one corpus
file gained, but it broke a 30 s 70 BPM click track with snapping on); a ±2 sample refinement
range (no change).

## Speed

32 ms per minute of audio in release, single-threaded (three runs: 31.8, 31.9, 32.1). From a
callgrind profile of a 60 s file, about half the instructions are the per-bin complex-domain
arithmetic, 20 % the FFT, and 21 % the autocorrelations in `finish`. Cost is linear in the
stream length.

## Known gaps

- Half and double tempo are a genuine ambiguity: the comb ties a period with its double and the
  120 BPM prior decides. Slow loops with an eighth-note pulse read at double.
- Steady tones below about 90 Hz (two FFT bins) beat against their own negative-frequency image
  inside the frame. The prediction misses periodically by a few percent, so such a tone can read
  as a beat.
- Loops shorter than two bars resolve the period coarsely: c056 (4 beats, 2.18 s) reads 107.7
  for 110 before the snap, which then lands it on 110.
- NaN samples propagate into the result.

## Deviations from the brief

- The snap tolerance is a quarter beat, not the ADR's 2 % (see Constants).
- `cargo fmt --all --check` also reports `crates/sb-core/src/conformance/fixtures.rs`, which
  another agent has modified in the working tree. Only this crate was formatted.

## Dependencies

None new. `rustfft` 6.4.1 and `sb-core` came with the scaffold.

## Contract requests

None.

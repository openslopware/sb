//! Tempo [`Analyzer`] (ADR-0012), implemented from the published algorithms (papers and
//! constants in ADR-0012's appendix).
//!
//! 1. [`onset`]: mono PCM at 44.1 kHz, streamed into a complex-domain onset detection function.
//! 2. [`period`]: the thresholded detection function, cut into overlapping windows, each scored
//!    by a comb filterbank over the candidate beat periods and weighted by a tempo prior.
//! 3. [`viterbi`]: one beat period per window, decoded jointly across windows.
//! 4. The most frequent decoded period, refined to a fraction of a sample and moved to two thirds
//!    of itself when the comb scores that as high (ADR-0018), gives the BPM. A loop
//!    whose length is close to a whole number of 4-beat bars snaps to fill them exactly.
//!
//! 5. The tempo map (ADR-0017): the same windows decoded again with a transition that caps the
//!    cost of a tempo switch, each window's period refined within the window, one span per window.
//!
//! The confidence is the product of two fractions in `0..=1`: how strongly the onsets repeat at
//! the period's multiples (the comb output, an autocorrelation coefficient, averaged over
//! windows), and how many windows pick that period on their own, without the decoder's context.
//! Every completed estimate is returned with its confidence, including low-confidence readings;
//! consumers decide whether to display them, and the analysis cache stores them like any other
//! successful facet.

mod beat;
mod onset;
mod period;
mod viterbi;

pub mod live;

use sb_core::{
    Analyzer, AnalyzerFactory, AudioProps, AudioSpec, Basis, BeatPhase, Channels, Cost, Facet,
    FacetKind, FacetValue, ProviderInfo, Tempo, TempoMap, TempoSpan,
};
use std::sync::Arc;

use onset::{HOP, OnsetDetector};
use period::{MAX_PERIOD, MIN_PERIOD, PERIODS, period_of};

const VERSION: &str = "6";
const RATE: u32 = 44_100;
/// Detection-function samples per second.
const ONSET_RATE: f64 = RATE as f64 / HOP as f64;
/// One standard deviation of the relative period change the decoder expects between windows.
const TEMPO_DRIFT: f64 = 1.0 / 16.0;
/// Floor of a normalised window likelihood, so one window without evidence for a period cannot
/// veto it on its own.
const LIKELIHOOD_FLOOR: f64 = 1e-6;
/// Most a tempo switch of any size costs the map's decoder, in log-probability: a few windows of
/// evidence for a new tempo outweigh it, a single stray window does not.
const SWITCH_COST: f64 = -7.0;
/// Two beats of the longest candidate period, in detection-function samples.
const MIN_ONSETS: usize = 2 * MAX_PERIOD;
const BEATS_PER_BAR: f64 = 4.0;
/// A stream snaps when its length is within this many beats of a whole number of bars. Counted in
/// beats, not as a fraction, so a long file whose reading is a beat or two off a bar line stays
/// unsnapped while a short loop with a slightly coarse reading still snaps.
const SNAP_TOLERANCE_BEATS: f64 = 0.25;
/// Periods read as the same tempo when they differ by at most this share.
const SAME_TEMPO: f64 = 0.02;

/// Creates [`TempoAnalyzer`]s.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TempoAnalyzerFactory {
    /// When the stream's length is within a quarter beat of a whole number of 4-beat bars at the
    /// detected tempo, report the tempo at which those bars fill it exactly. Right for cut loops, wrong
    /// for excerpts.
    pub snap_loops: bool,
}

impl Default for TempoAnalyzerFactory {
    fn default() -> Self {
        Self { snap_loops: true }
    }
}

impl AnalyzerFactory for TempoAnalyzerFactory {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "tempo".into(),
            version: VERSION.into(),
            produces: vec![FacetKind::Tempo],
            cost: Cost::Moderate,
        }
    }

    fn create(&self) -> Box<dyn Analyzer> {
        Box::new(TempoAnalyzer::new(self.snap_loops))
    }
}

/// Keeps only the onset detection function while streaming (about 86 values per second).
pub struct TempoAnalyzer {
    snap_loops: bool,
    frames: u64,
    source_rate: u32,
    onsets: OnsetDetector,
}

impl TempoAnalyzer {
    pub fn new(snap_loops: bool) -> Self {
        Self {
            snap_loops,
            frames: 0,
            source_rate: RATE,
            onsets: OnsetDetector::new(),
        }
    }
}

impl Analyzer for TempoAnalyzer {
    fn kind(&self) -> FacetKind {
        FacetKind::Tempo
    }

    fn input(&self) -> AudioSpec {
        AudioSpec {
            rate: Some(RATE),
            channels: Channels::Mono,
        }
    }

    fn begin(&mut self, props: &AudioProps) {
        self.frames = 0;
        self.source_rate = props.sample_rate;
        self.onsets.reset();
    }

    fn process(&mut self, block: &[f32]) {
        self.frames += block.len() as u64;
        self.onsets.push(block);
    }

    fn finish(&mut self) -> Result<Facet, String> {
        let seconds = self.frames as f64 / f64::from(RATE);
        let estimate = estimate(self.onsets.values(), seconds)?;
        let bpm = if self.snap_loops {
            snap_to_bars(estimate.bpm, seconds)
        } else {
            estimate.bpm
        };
        let source_frames_per_onset = HOP as f64 * f64::from(self.source_rate) / f64::from(RATE);
        let spans = estimate
            .map
            .iter()
            .map(|r| {
                let start = (r.start as f64 * source_frames_per_onset).round() as u64;
                let to_phase = |grid: &beat::Grid| {
                    let first =
                        ((r.start as f64 + grid.offset) * source_frames_per_onset).round() as u64;
                    BeatPhase {
                        offset: (first - start) as f32,
                        // Trust in the grid is trust in the tempo times trust in the phase:
                        // noise can raise either alone, but not both.
                        confidence: (r.salience * grid.confidence) as f32,
                    }
                };
                let candidates: Vec<BeatPhase> = r.candidates.iter().map(to_phase).collect();
                TempoSpan {
                    start,
                    bpm: bpm_of(r.period) as f32,
                    confidence: r.salience as f32,
                    // The primary grid is the best-scoring candidate (ADR-0056).
                    beat: candidates.first().copied(),
                    candidates,
                }
            })
            .collect();
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: bpm as f32,
                basis: Basis::Signal,
                map: Some(Arc::new(TempoMap { spans })),
            }),
            confidence: Some(estimate.confidence as f32),
        })
    }
}

struct Estimate {
    bpm: f64,
    confidence: f64,
    map: Vec<Reading>,
}

/// One window's tempo, from detection-function sample `start` to the next reading's start.
struct Reading {
    start: usize,
    period: f64,
    salience: f64,
    /// The window's candidate beat grids, best-scoring first, attached by [`estimate`] once
    /// all windows are read (ADR-0056).
    candidates: Vec<beat::Grid>,
}

fn estimate(values: &[f32], seconds: f64) -> Result<Estimate, String> {
    if values.len() < MIN_ONSETS {
        return Err(format!(
            "too short to detect a tempo: {seconds:.2} s, needs {:.2} s (two beats at {:.0} BPM)",
            (MIN_ONSETS * HOP) as f64 / f64::from(RATE),
            bpm_of(MAX_PERIOD as f64),
        ));
    }
    let onsets = period::adaptive_threshold(values);
    if onsets.iter().all(|&v| v == 0.0) {
        return Err("no onsets to detect a tempo from: the audio is silent or steady".into());
    }
    let windows = period::windows(onsets.len());
    let combs: Vec<Vec<f64>> = windows
        .iter()
        .map(|window| period::comb_filterbank(&onsets[window.clone()]))
        .collect();
    if combs.iter().flatten().all(|&c| c <= 0.0) {
        return Err("no tempo: onsets never repeat at a beat period".into());
    }
    let prior: Vec<f64> = (0..PERIODS)
        .map(|s| period::tempo_prior(period_of(s) as f64))
        .collect();
    let likelihoods: Vec<Vec<f64>> = combs
        .iter()
        .map(|comb| log_likelihood(comb, &prior))
        .collect();
    let path = viterbi::decode(&likelihoods, &log_transition());
    let decoded = period::refine(&onsets, period_of(most_frequent(&path)));
    // Eighths that group as well in twos as in threes read as the duple tempo (ADR-0018); the
    // prior alone would pick whichever grouping lies nearer 120 BPM.
    let duple = decoded * 2.0 / 3.0;
    let prefers_duple =
        duple >= MIN_PERIOD as f64 && salience(&combs, duple) >= salience(&combs, decoded);
    let period = if prefers_duple {
        period::refine(&onsets, duple.round() as usize)
    } else {
        decoded
    };
    let confidence = salience(&combs, period) * stability(&likelihoods, period);
    let map_path = viterbi::decode(&likelihoods, &map_transition());
    let triple = prefers_duple.then_some(period * 1.5);
    let mut map = tempo_map(&onsets, &windows, &combs, &map_path, triple);
    let spans: Vec<(usize, f64)> = map.iter().map(|r| (r.start, r.period)).collect();
    for (reading, grids) in map.iter_mut().zip(beat::extract(&onsets, &windows, &spans)) {
        reading.candidates = grids;
    }
    Ok(Estimate {
        bpm: bpm_of(period),
        confidence,
        map,
    })
}

fn same_tempo(a: f64, b: f64) -> bool {
    (a - b).abs() <= SAME_TEMPO * a.max(b)
}

/// One reading per window, its span starting halfway between the previous window's centre and
/// its own; the first starts at 0. When the file reads its beats in twos (ADR-0018), `triple` is
/// the period of the same eighths in threes, and a window reading it reads two thirds of it.
fn tempo_map(
    onsets: &[f32],
    windows: &[std::ops::Range<usize>],
    combs: &[Vec<f64>],
    path: &[usize],
    triple: Option<f64>,
) -> Vec<Reading> {
    let centres: Vec<usize> = windows.iter().map(|w| (w.start + w.end) / 2).collect();
    windows
        .iter()
        .zip(combs)
        .zip(path)
        .enumerate()
        .map(|(w, ((window, comb), &state))| {
            let window = &onsets[window.clone()];
            let decoded = period::refine(window, period_of(state));
            let period = match triple {
                Some(triple) if same_tempo(decoded, triple) => {
                    period::refine(window, (decoded * 2.0 / 3.0).round() as usize)
                }
                _ => decoded,
            };
            Reading {
                start: if w == 0 {
                    0
                } else {
                    (centres[w - 1] + centres[w]) / 2
                },
                period,
                salience: window_salience(comb, period),
                candidates: Vec::new(),
            }
        })
        .collect()
}

fn bpm_of(period: f64) -> f64 {
    60.0 * ONSET_RATE / period
}

/// The window's prior-weighted comb output as a log-probability over states; flat (all zero)
/// when the window holds no evidence.
fn log_likelihood(comb: &[f64], prior: &[f64]) -> Vec<f64> {
    let weighted: Vec<f64> = comb.iter().zip(prior).map(|(c, p)| c * p).collect();
    let total: f64 = weighted.iter().sum();
    if total <= 0.0 {
        return vec![0.0; weighted.len()];
    }
    weighted
        .iter()
        .map(|w| (w / total).max(LIKELIHOOD_FLOOR).ln())
        .collect()
}

/// Gaussian penalty on the period change, its width proportional to the period.
///
/// Rows are not normalised: a normalised Gaussian is taller where it is narrower, which would
/// make short periods cheaper to stay in and drag a weak comb towards the fastest tempo.
/// Staying costs nothing at every period, so only the comb and the prior choose the period.
fn log_transition() -> Vec<Vec<f64>> {
    (0..PERIODS)
        .map(|i| {
            let from = period_of(i) as f64;
            let sigma = from * TEMPO_DRIFT;
            (0..PERIODS)
                .map(|j| {
                    let step = period_of(j) as f64 - from;
                    -step * step / (2.0 * sigma * sigma)
                })
                .collect()
        })
        .collect()
}

/// [`log_transition`] with no switch costing more than [`SWITCH_COST`].
fn map_transition() -> Vec<Vec<f64>> {
    log_transition()
        .into_iter()
        .map(|row| row.into_iter().map(|t| t.max(SWITCH_COST)).collect())
        .collect()
}

/// Ties go to the lower state.
fn most_frequent(path: &[usize]) -> usize {
    let mut counts = [0usize; PERIODS];
    for &state in path {
        counts[state] += 1;
    }
    let max = counts.iter().copied().max().unwrap_or(0);
    counts.iter().position(|&c| c == max).unwrap_or(0)
}

fn states_near(period: f64) -> impl Iterator<Item = usize> {
    (0..PERIODS).filter(move |&s| (period_of(s) as f64 - period).abs() <= 1.0)
}

/// Mean over windows of the comb output near `period`: how strongly the onsets repeat at its
/// multiples, as an autocorrelation coefficient clamped to `0..=1`.
fn salience(combs: &[Vec<f64>], period: f64) -> f64 {
    let total: f64 = combs.iter().map(|comb| window_salience(comb, period)).sum();
    total / combs.len() as f64
}

/// One window's comb output near `period`, clamped to `0..=1`.
fn window_salience(comb: &[f64], period: f64) -> f64 {
    states_near(period)
        .map(|s| comb[s])
        .fold(0.0, f64::max)
        .min(1.0)
}

/// Fraction of windows whose own best period, without the decoder's context, is within one
/// sample of `period`.
fn stability(likelihoods: &[Vec<f64>], period: f64) -> f64 {
    let agreeing = likelihoods
        .iter()
        .filter(|l| (period_of(viterbi::argmax(l)) as f64 - period).abs() <= 1.0)
        .count();
    agreeing as f64 / likelihoods.len() as f64
}

/// The tempo at which a whole number of 4-beat bars fills `seconds`, when `bpm` is within
/// [`SNAP_TOLERANCE_BEATS`] of it; otherwise `bpm`.
fn snap_to_bars(bpm: f64, seconds: f64) -> f64 {
    let beats = seconds * bpm / 60.0;
    let whole = (beats / BEATS_PER_BAR).round() * BEATS_PER_BAR;
    if whole >= BEATS_PER_BAR && (beats - whole).abs() <= SNAP_TOLERANCE_BEATS {
        whole * 60.0 / seconds
    } else {
        bpm
    }
}

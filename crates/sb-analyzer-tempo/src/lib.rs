//! Tempo [`Analyzer`] (ADR-0012), implemented from the published algorithms (see `HANDOFF.md`).
//!
//! 1. [`onset`]: mono PCM at 44.1 kHz, streamed into a complex-domain onset detection function.
//! 2. [`period`]: the thresholded detection function, cut into overlapping windows, each scored
//!    by a comb filterbank over the candidate beat periods and weighted by a tempo prior.
//! 3. [`viterbi`]: one beat period per window, decoded jointly across windows.
//! 4. The most frequent decoded period, refined to a fraction of a sample, gives the BPM. A loop
//!    whose length is close to a whole number of 4-beat bars snaps to fill them exactly.
//!
//! The confidence is the product of two fractions in `0..=1`: how strongly the onsets repeat at
//! the period's multiples (the comb output, an autocorrelation coefficient, averaged over
//! windows), and how many windows pick that period on their own, without the decoder's context.

mod onset;
mod period;
mod viterbi;

use sb_core::{
    Analyzer, AnalyzerFactory, AudioProps, AudioSpec, Basis, Channels, Cost, Facet, FacetKind,
    FacetValue, ProviderInfo, Tempo,
};

use onset::{HOP, OnsetDetector};
use period::{MAX_PERIOD, PERIODS, period_of};

const VERSION: &str = "1";
const RATE: u32 = 44_100;
/// Detection-function samples per second.
const ONSET_RATE: f64 = RATE as f64 / HOP as f64;
/// One standard deviation of the relative period change the decoder expects between windows.
const TEMPO_DRIFT: f64 = 1.0 / 16.0;
/// Floor of a normalised window likelihood, so one window without evidence for a period cannot
/// veto it on its own.
const LIKELIHOOD_FLOOR: f64 = 1e-6;
/// Two beats of the longest candidate period, in detection-function samples.
const MIN_ONSETS: usize = 2 * MAX_PERIOD;
const BEATS_PER_BAR: f64 = 4.0;
/// A stream snaps when its length is within this many beats of a whole number of bars. Counted in
/// beats, not as a fraction, so a long file whose reading is a beat or two off a bar line stays
/// unsnapped while a short loop with a slightly coarse reading still snaps.
const SNAP_TOLERANCE_BEATS: f64 = 0.25;
/// Readings below this confidence fail: fewer than half the windows agreeing on a period whose
/// multiples correlate at 0.2 is no beat a listener would tap to, and a failed reading lets the
/// file name's claim stand alone instead of under a wrong detected value.
const MIN_CONFIDENCE: f64 = 0.1;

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
    onsets: OnsetDetector,
}

impl TempoAnalyzer {
    pub fn new(snap_loops: bool) -> Self {
        Self {
            snap_loops,
            frames: 0,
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

    fn begin(&mut self, _props: &AudioProps) {
        self.frames = 0;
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
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: bpm as f32,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(estimate.confidence as f32),
        })
    }
}

struct Estimate {
    bpm: f64,
    confidence: f64,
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
    let combs: Vec<Vec<f64>> = period::windows(onsets.len())
        .into_iter()
        .map(|window| period::comb_filterbank(&onsets[window]))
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
    let period = period::refine(&onsets, period_of(most_frequent(&path)));
    let confidence = salience(&combs, period) * stability(&likelihoods, period);
    if confidence < MIN_CONFIDENCE {
        return Err(format!(
            "no steady beat: tempo confidence {confidence:.2} is below {MIN_CONFIDENCE:.2}"
        ));
    }
    Ok(Estimate {
        bpm: bpm_of(period),
        confidence,
    })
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
    let total: f64 = combs
        .iter()
        .map(|comb| {
            states_near(period)
                .map(|s| comb[s])
                .fold(0.0, f64::max)
                .min(1.0)
        })
        .sum();
    total / combs.len() as f64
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

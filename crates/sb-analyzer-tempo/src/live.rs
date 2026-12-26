//! Realtime tempo estimation (ADR-0044): the batch stages reused as a streaming estimator.
//!
//! `LiveTempo` runs the same stages the batch `TempoAnalyzer` runs — complex-domain onset
//! detection, adaptive threshold and comb filterbank, Viterbi decode and fractional
//! refinement — on the same lattice, incrementally:
//!
//! - detection values arrive one per 512 input samples (86.13 Hz at 44.1 kHz mono), exactly as
//!   in batch, so readings depend only on the samples, never on how they were split into blocks;
//! - a detection value is thresholded once the ±8-value context of the adaptive threshold
//!   exists, and the thresholded value is identical to the batch's;
//! - each completed 512-value window (every 128 values, ~1.5 s) is scored by the same comb
//!   filterbank, and the reading is recomputed on the recent windows: a sliding Viterbi decode
//!   over the last `DECODE_WINDOWS` windows, the batch's duple preference (ADR-0018), and
//!   fractional refinement on the recent thresholded buffer.
//!
//! The first reading arrives with the first scorable window, ~6 s of audio; updates follow
//! every ~1.5 s. The tempo range is the batch's, 60.1–234.9 BPM (periods 22..=86), and the
//! confidence is salience × stability as in batch, emitted at any confidence — presentation
//! filters per ADR-0033. When the recent windows hold no evidence at all (silence, a steady
//! tone), the reading is `None`, like the batch's "no tempo" error.
//!
//! Memory stays bounded on long captures: detection values are drained from the detector and
//! compacted once thresholded, and only the recent windows' comb outputs are kept.

use crate::onset::OnsetDetector;
use crate::period::{self, MIN_PERIOD, PERIODS, THRESHOLD_SPAN, WINDOW, WINDOW_HOP, period_of};
use crate::viterbi;
use crate::{bpm_of, log_likelihood, log_transition, most_frequent, salience, stability};

/// Windows the sliding decode and the confidence run over (~24 s at the 1.5 s hop). Bounded,
/// so a long capture costs the same per update as a short one.
const DECODE_WINDOWS: usize = 16;
/// Thresholded values the fractional refinement sees (~47 s), so its lag horizon reaches the
/// batch's 2048-sample cap.
const REFINE_SPAN: usize = 4096;
/// Detection values kept beyond the thresholded frontier: the ±8 context plus margin.
const KEEP_RAW: usize = 64;

/// A tempo reading of the live input (ADR-0044).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LiveReading {
    /// The detected tempo, 60.1–234.9 BPM.
    pub bpm: f32,
    /// Salience × stability in `0.0..=1.0`, as in batch (ADR-0033: emitted at any confidence).
    pub confidence: f32,
}

/// A streaming tempo estimator over mono 44.1 kHz f32 audio (ADR-0044).
///
/// Feed blocks of any size with [`push`](Self::push); read the current estimate with
/// [`reading`](Self::reading). All state depends only on the samples pushed so far, so the
/// same audio split into different block sizes gives the same readings.
pub struct LiveTempo {
    detector: OnsetDetector,
    /// Detection-function values not yet compacted away; `raw_base` is the absolute index of
    /// `raw[0]`. Only the unthresholded tail is ever read (the ±8 context).
    raw: Vec<f32>,
    raw_base: usize,
    /// Thresholded detection values, all final; `thresh_base` is the absolute index of
    /// `thresh[0]`. Each entry is identical to the batch's adaptive threshold.
    thresh: Vec<f32>,
    thresh_base: usize,
    /// Absolute index of the next analysis window to score.
    windows_done: usize,
    /// Comb outputs of the recent windows, oldest first.
    combs: Vec<Vec<f64>>,
    /// The Rayleigh tempo prior, one weight per state.
    prior: Vec<f64>,
    /// The decoder's transition penalty matrix.
    transition: Vec<Vec<f64>>,
    reading: Option<LiveReading>,
}

impl LiveTempo {
    pub fn new() -> Self {
        Self {
            detector: OnsetDetector::new(),
            raw: Vec::new(),
            raw_base: 0,
            thresh: Vec::new(),
            thresh_base: 0,
            windows_done: 0,
            combs: Vec::new(),
            prior: (0..PERIODS)
                .map(|s| period::tempo_prior(period_of(s) as f64))
                .collect(),
            transition: log_transition(),
            reading: None,
        }
    }

    /// Feeds one block of mono 44.1 kHz f32 samples; any block size, including empty.
    pub fn push(&mut self, block: &[f32]) {
        self.detector.push(block);
        let fresh = self.detector.drain_values();
        self.raw.extend_from_slice(&fresh);
        self.finalize_thresholded();
        self.score_windows();
        self.compact();
    }

    /// The current reading: `None` until the first scorable window (~6 s of audio) and while
    /// the recent windows hold no evidence.
    pub fn reading(&self) -> Option<LiveReading> {
        self.reading
    }

    /// Thresholds every detection value whose ±`THRESHOLD_SPAN`/2 context has arrived. Each
    /// value is computed by the batch's own `adaptive_threshold` over exactly its context
    /// slice, so it matches the batch value for the same stream prefix.
    fn finalize_thresholded(&mut self) {
        let half = THRESHOLD_SPAN / 2;
        loop {
            let m = self.thresh_base + self.thresh.len();
            if m + half >= self.raw_base + self.raw.len() {
                break;
            }
            let lo = m.saturating_sub(half).max(self.raw_base);
            let context = &self.raw[lo - self.raw_base..=m + half - self.raw_base];
            let value = period::adaptive_threshold(context)[m - lo];
            self.thresh.push(value);
        }
    }

    /// Scores every newly completed 512-value window and refreshes the reading. Window `w`
    /// covers thresholded values `w * WINDOW_HOP .. w * WINDOW_HOP + WINDOW`, the batch's
    /// lattice; it completes once all its values are thresholded. The reading is computed
    /// from exactly the state at the window's completion point, so it is a pure function of
    /// the window index — the same audio split into different block sizes gives the same
    /// readings, however much extra audio a block carried past the completion point.
    fn score_windows(&mut self) {
        loop {
            let start = self.windows_done * WINDOW_HOP;
            if self.thresh_base + self.thresh.len() < start + WINDOW {
                break;
            }
            let local = start - self.thresh_base;
            let comb = period::comb_filterbank(&self.thresh[local..local + WINDOW]);
            self.combs.push(comb);
            if self.combs.len() > DECODE_WINDOWS {
                self.combs.remove(0);
            }
            self.windows_done += 1;
            self.update_reading(start + WINDOW);
        }
    }

    /// Recomputes the reading on the recent windows, mirroring the batch's `estimate` minus
    /// the tempo map and the loop snap: sliding decode, most frequent period, fractional
    /// refinement on the thresholded buffer up to `cutoff` (the completing window's end),
    /// the duple preference (ADR-0018), and confidence = salience × stability.
    fn update_reading(&mut self, cutoff: usize) {
        // No evidence anywhere in the recent windows: silent or steady input reads as no
        // tempo, like the batch's error.
        if self.combs.iter().flatten().all(|&c| c <= 0.0) {
            self.reading = None;
            return;
        }
        let likelihoods: Vec<Vec<f64>> = self
            .combs
            .iter()
            .map(|comb| log_likelihood(comb, &self.prior))
            .collect();
        let path = viterbi::decode(&likelihoods, &self.transition);
        let recent = self.recent_thresholded(cutoff);
        let decoded = period::refine(recent, period_of(most_frequent(&path)));
        // Eighths that group as well in twos as in threes read as the duple tempo (ADR-0018);
        // the prior alone would pick whichever grouping lies nearer 120 BPM.
        let duple = decoded * 2.0 / 3.0;
        let prefers_duple = duple >= MIN_PERIOD as f64
            && salience(&self.combs, duple) >= salience(&self.combs, decoded);
        let period = if prefers_duple {
            period::refine(recent, duple.round() as usize)
        } else {
            decoded
        };
        let confidence = salience(&self.combs, period) * stability(&likelihoods, period);
        self.reading = Some(LiveReading {
            bpm: bpm_of(period) as f32,
            confidence: confidence as f32,
        });
    }

    /// The thresholded buffer up to `cutoff` the refinement runs on: its last [`REFINE_SPAN`]
    /// values, all present because compaction never drops values the next window or the
    /// refine span still reads.
    fn recent_thresholded(&self, cutoff: usize) -> &[f32] {
        let lo = cutoff.saturating_sub(REFINE_SPAN).max(self.thresh_base);
        &self.thresh[lo - self.thresh_base..cutoff - self.thresh_base]
    }

    /// Drops values no consumer reads any more, keeping memory bounded on long captures:
    /// detection values behind the thresholded frontier (only the ±8 context of the
    /// unthresholded tail is read), and thresholded values behind both the next window and
    /// the refine span.
    fn compact(&mut self) {
        let frontier = self.thresh_base + self.thresh.len();
        self.drop_raw_before(frontier.saturating_sub(KEEP_RAW));

        let thresh_end = self.thresh_base + self.thresh.len();
        let next_window = self.windows_done * WINDOW_HOP;
        let keep_thresh_from = next_window.min(thresh_end.saturating_sub(REFINE_SPAN));
        self.drop_thresh_before(keep_thresh_from);
    }

    fn drop_raw_before(&mut self, abs: usize) {
        let drop = abs.saturating_sub(self.raw_base).min(self.raw.len());
        if drop > 0 {
            self.raw.drain(..drop);
            self.raw_base += drop;
        }
    }

    fn drop_thresh_before(&mut self, abs: usize) {
        let drop = abs.saturating_sub(self.thresh_base).min(self.thresh.len());
        if drop > 0 {
            self.thresh.drain(..drop);
            self.thresh_base += drop;
        }
    }
}

impl Default for LiveTempo {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A click every beat at `bpm`, as mono f32 samples at 44.1 kHz.
    fn clicks(bpm: f64, seconds: f64) -> Vec<f32> {
        let rate = 44_100.0;
        let frames = (seconds * rate) as usize;
        let mut samples = vec![0.0; frames];
        let mut at = 0.0;
        while at < frames as f64 {
            let i = at.round() as usize;
            if i < frames {
                samples[i] = 0.8;
            }
            at += 60.0 / bpm * rate;
        }
        samples
    }

    #[test]
    fn buffers_stay_bounded_on_a_long_capture() {
        let mut live = LiveTempo::new();
        let block = clicks(120.0, 1.0);
        for _ in 0..90 {
            live.push(&block);
        }
        assert!(live.raw.len() <= KEEP_RAW + 512, "raw: {}", live.raw.len());
        assert!(
            live.thresh.len() <= REFINE_SPAN + WINDOW + WINDOW_HOP,
            "thresh: {}",
            live.thresh.len()
        );
        assert!(
            live.combs.len() <= DECODE_WINDOWS,
            "combs: {}",
            live.combs.len()
        );
        assert!(live.reading().is_some());
    }

    #[test]
    fn no_reading_on_silence() {
        let mut live = LiveTempo::new();
        live.push(&vec![0.0; 44_100 * 30]);
        assert_eq!(live.reading(), None);
    }

    #[test]
    fn thresholded_values_match_the_batch() {
        // The incremental threshold must reproduce the batch's adaptive threshold exactly on
        // the same prefix.
        let samples = clicks(123.4, 10.0);
        let mut live = LiveTempo::new();
        live.push(&samples);
        let mut detector = OnsetDetector::new();
        detector.push(&samples);
        let batch = period::adaptive_threshold(detector.values());
        let final_count = live.thresh_base + live.thresh.len();
        assert_eq!(
            live.thresh.as_slice(),
            &batch[live.thresh_base..final_count],
            "thresholded values diverge from the batch"
        );
    }
}

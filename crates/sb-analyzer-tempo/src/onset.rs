//! Complex-domain onset detection function (Duxbury et al. 2003; Bello et al. 2004).
//!
//! Each bin of frame `n` is predicted from the two frames before it: the magnitude of frame
//! `n - 1` and the phase advanced by the same step as between frames `n - 2` and `n - 1`. The
//! detection value is the summed distance between the observed and the predicted bins, which
//! rises on both energy changes and phase deviations, so soft onsets register too. Only bins
//! whose magnitude does not fall count: releases and decays deviate from the prediction as much
//! as attacks do, but they do not start beats.

use std::f32::consts::TAU;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

/// Analysis frame in samples at 44.1 kHz (23.2 ms).
pub(crate) const FRAME: usize = 1024;
/// Samples between detection values (11.6 ms).
pub(crate) const HOP: usize = 512;
const BINS: usize = FRAME / 2 + 1;
/// A frame whose summed deviation is below this fraction of its summed magnitude holds no
/// onset. A steady tone leaves a rounding residue around 1e-6 of its magnitude that repeats with
/// the tone's phase step and would read as a beat; the softest real attacks are percent-level.
const RESIDUE: f32 = 1e-3;

/// Streams mono PCM into a detection function, one value per [`HOP`] samples.
///
/// The stream is preceded by `FRAME - HOP` samples of silence, so value `n` covers samples
/// `[n * HOP - (FRAME - HOP), n * HOP + HOP)` and a sound at sample 0 registers in value 0.
/// Values depend only on the samples, never on how they were split into blocks.
pub(crate) struct OnsetDetector {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    frame: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    history: Vec<BinHistory>,
    values: Vec<f32>,
}

/// What the prediction for one bin needs from the two previous frames.
#[derive(Copy, Clone)]
struct BinHistory {
    magnitude: f32,
    /// Unit phasor of frame `n - 1`.
    phase: Complex<f32>,
    /// Unit phasor of frame `n - 2`.
    phase_before: Complex<f32>,
}

impl BinHistory {
    const SILENT: BinHistory = BinHistory {
        magnitude: 0.0,
        phase: Complex::new(1.0, 0.0),
        phase_before: Complex::new(1.0, 0.0),
    };
}

impl OnsetDetector {
    pub(crate) fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FRAME);
        let scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
        // Periodic Hann: at 50 % overlap the windows sum to a constant, so every sample counts
        // equally.
        let window = (0..FRAME)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / FRAME as f32).cos())
            .collect();
        let mut frame = Vec::with_capacity(FRAME);
        frame.resize(FRAME - HOP, 0.0);
        Self {
            fft,
            window,
            frame,
            spectrum: vec![Complex::default(); FRAME],
            scratch,
            history: vec![BinHistory::SILENT; BINS],
            values: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, mut samples: &[f32]) {
        while !samples.is_empty() {
            let take = (FRAME - self.frame.len()).min(samples.len());
            self.frame.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.frame.len() == FRAME {
                let value = self.detect();
                self.values.push(value);
                self.frame.copy_within(HOP.., 0);
                self.frame.truncate(FRAME - HOP);
            }
        }
    }

    /// Back to the start of a stream.
    pub(crate) fn reset(&mut self) {
        self.frame.clear();
        self.frame.resize(FRAME - HOP, 0.0);
        self.history.fill(BinHistory::SILENT);
        self.values.clear();
    }

    pub(crate) fn values(&self) -> &[f32] {
        &self.values
    }

    /// Takes the values produced so far, leaving the detector empty. The realtime estimator
    /// ([`crate::live`]) drains them so a long capture does not grow this `Vec` without bound;
    /// the batch analyzer reads [`values`](Self::values) instead and is unaffected.
    pub(crate) fn drain_values(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.values)
    }

    fn detect(&mut self) -> f32 {
        for ((bin, &sample), &w) in self.spectrum.iter_mut().zip(&self.frame).zip(&self.window) {
            *bin = Complex::new(sample * w, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);
        let (deviation, level) = self.spectrum[..BINS]
            .iter()
            .zip(&mut self.history)
            .map(|(&observed, history)| {
                // Unit phasors keep the phase arithmetic free of `atan2`: advancing the phase by
                // the last step is `phase² · conj(phase_before)`.
                let predicted =
                    history.phase * history.phase * history.phase_before.conj() * history.magnitude;
                // `norm()` goes through `hypot`, which dominated the analysis time; these
                // magnitudes are far from overflow.
                let magnitude = observed.norm_sqr().sqrt();
                let rising = magnitude >= history.magnitude;
                *history = BinHistory {
                    magnitude,
                    phase: if magnitude > 0.0 {
                        observed / magnitude
                    } else {
                        Complex::new(1.0, 0.0)
                    },
                    phase_before: history.phase,
                };
                let deviation = if rising {
                    (observed - predicted).norm_sqr().sqrt()
                } else {
                    0.0
                };
                (deviation, magnitude)
            })
            .fold((0.0, 0.0), |(d, l), (bin_d, bin_l)| (d + bin_d, l + bin_l));
        if deviation < RESIDUE * level {
            0.0
        } else {
            deviation
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(samples: &[f32]) -> Vec<f32> {
        let mut detector = OnsetDetector::new();
        detector.push(samples);
        detector.values().to_vec()
    }

    #[test]
    fn one_value_per_complete_hop() {
        assert_eq!(detect(&[0.0; HOP - 1]).len(), 0);
        assert_eq!(detect(&[0.0; 10 * HOP + 7]).len(), 10);
    }

    #[test]
    fn silence_has_no_onsets() {
        assert!(detect(&[0.0; 20 * HOP]).iter().all(|&v| v == 0.0));
    }

    #[test]
    fn a_click_peaks_in_the_values_whose_frames_hold_it() {
        let at = 10 * HOP + 100;
        let mut samples = vec![0.0; 20 * HOP];
        samples[at] = 1.0;
        let values = detect(&samples);
        let peak = values
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        // Value n covers samples [n * HOP - HOP, n * HOP + HOP): values 10 and 11 hold the click.
        assert!(peak == 10 || peak == 11, "peak at {peak}");
        assert!(values[..10].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn a_steady_sine_has_onsets_only_where_it_starts() {
        for freq in [440.0, 1_000.0, 5_000.0] {
            let samples: Vec<f32> = (0..40 * HOP)
                .map(|n| (std::f64::consts::TAU * freq * n as f64 / 44_100.0).sin() as f32)
                .collect();
            let values = detect(&samples);
            assert!(values[0] > 0.0, "{freq} Hz: no onset at the start");
            assert!(
                values[4..].iter().all(|&v| v == 0.0),
                "{freq} Hz: steady values {:?}",
                &values[4..10]
            );
        }
    }
}

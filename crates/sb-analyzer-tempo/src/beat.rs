//! Beat phases (ADR-0034): where each tempo span's beats fall, from the detection function the
//! analyzer already keeps.
//!
//! A window's phase is the offset in `[0, period)` whose beat grid sums the most thresholded
//! onset energy, searched coarsely, then finely, then parabolically. Windows are decoded in order
//! with a continuity pass: a window keeps the previous window's phase (wrapped into its own
//! period) when that scores within [`HYSTERESIS`] of its own best, so grids stay continuous
//! across span boundaries instead of flipping between near-equal phases — off-beat onsets rival
//! on-beat ones in much real music. A genuine section change still re-anchors the grid, which is
//! the grid following the music.

use std::ops::Range;

/// A window keeps the previous window's grid when its own best beats it by less than this share.
const HYSTERESIS: f64 = 0.10;
/// Coarse phase candidates per period.
const COARSE: usize = 32;
/// Fine search step around the coarse best, in detection-function samples.
const FINE: f64 = 1.0 / 64.0;
/// A phase contrast at or below this maps to zero confidence: the score landscape is then flat
/// and the argmax is noise (steady tones and drones score about 1.6 to 2.2, beat-driven
/// material 4 and up).
const CONTRAST_FLOOR: f64 = 2.0;

/// One span's beat grid, in detection-function samples.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct Grid {
    /// From the span's start to its first beat at or after it, in `0..period`.
    pub offset: f64,
    /// How strongly the onsets support the grid, in `0.0..=1.0`.
    pub confidence: f64,
}

/// The grid of each span. `windows` holds the analysis window each span was read from and
/// `spans` each span's start and period, all in detection-function samples; the two lists are
/// equally long, one entry per window.
pub(crate) fn extract(
    onsets: &[f32],
    windows: &[Range<usize>],
    spans: &[(usize, f64)],
) -> Vec<Grid> {
    debug_assert_eq!(windows.len(), spans.len());
    let mut carry: Option<f64> = None;
    windows
        .iter()
        .zip(spans)
        .map(|(window, &(start, period))| {
            let score = phase_score(onsets, window, period);
            let (own_phase, own_score, mean) = best_phase(&score, period);
            let phase = match carry {
                Some(previous) => {
                    let candidate = previous.rem_euclid(period);
                    if score(candidate) >= own_score * (1.0 - HYSTERESIS) {
                        candidate
                    } else {
                        own_phase
                    }
                }
                None => own_phase,
            };
            carry = Some(phase);
            let contrast = if mean > 0.0 { score(phase) / mean } else { 0.0 };
            let confidence = if contrast > CONTRAST_FLOOR {
                (contrast - CONTRAST_FLOOR) / contrast
            } else {
                0.0
            };
            // The first grid beat at or after the span's start.
            let k = ((start as f64 - phase) / period).ceil().max(0.0);
            Grid {
                offset: phase + k * period - start as f64,
                confidence,
            }
        })
        .collect()
}

/// The score of a phase: the summed thresholded onset energy at the grid points inside the
/// window, linearly interpolated between detection-function samples.
fn phase_score<'a>(
    onsets: &'a [f32],
    window: &'a Range<usize>,
    period: f64,
) -> impl Fn(f64) -> f64 + 'a {
    move |phase: f64| {
        let phase = phase.rem_euclid(period);
        let mut total = 0.0;
        let mut k = 0u32;
        loop {
            let at = phase + f64::from(k) * period;
            if at >= window.end as f64 {
                return total;
            }
            if at >= window.start as f64 {
                total += interp(onsets, at);
            }
            k += 1;
        }
    }
}

/// The best phase in `[0, period)` with its score and the coarse mean score.
fn best_phase(score: &impl Fn(f64) -> f64, period: f64) -> (f64, f64, f64) {
    let mut best = (0.0f64, f64::NEG_INFINITY);
    let mut sum = 0.0;
    for i in 0..COARSE {
        let phase = i as f64 * period / COARSE as f64;
        let s = score(phase);
        sum += s;
        if s > best.1 {
            best = (phase, s);
        }
    }
    let mean = sum / COARSE as f64;
    let mut refined = best;
    let mut offset = -period / COARSE as f64;
    while offset <= period / COARSE as f64 {
        let s = score(best.0 + offset);
        if s > refined.1 {
            refined = (best.0 + offset, s);
        }
        offset += FINE;
    }
    let (p0, s0) = refined;
    let denom = score(p0 - FINE) - 2.0 * s0 + score(p0 + FINE);
    let phase = if denom < 0.0 {
        (p0 + 0.5 * (score(p0 - FINE) - score(p0 + FINE)) / denom * FINE).rem_euclid(period)
    } else {
        p0
    };
    (phase, s0, mean)
}

/// Linear interpolation of `values` at fractional index `at`.
fn interp(values: &[f32], at: f64) -> f64 {
    let i = at.floor() as usize;
    let frac = at - i as f64;
    match (values.get(i), values.get(i + 1)) {
        (Some(&a), Some(&b)) => f64::from(a) + f64::from(b - a) * frac,
        (Some(&a), None) => f64::from(a),
        _ => 0.0,
    }
}

// The single-window tests pass a one-element list of analysis windows on purpose;
// `single_range_in_vec_init` reads that as a mistaken range collection.
#[allow(clippy::single_range_in_vec_init)]
#[cfg(test)]
mod tests {
    use super::*;

    /// A pulse every `period` samples at `phase`, like the period tests' click tracks.
    fn pulses(period: f64, phase: f64, len: usize) -> Vec<f32> {
        let mut x = vec![0.0; len];
        let mut k = 0.0;
        while phase + k * period < len as f64 {
            x[(phase + k * period).round() as usize] = 1.0;
            k += 1.0;
        }
        x
    }

    #[test]
    fn a_pulse_train_recovers_its_phase() {
        let onsets = pulses(40.0, 13.0, 512);
        let grids = extract(&onsets, &[0..512], &[(0, 40.0)]);
        assert!((grids[0].offset - 13.0).abs() < 0.25, "{:?}", grids[0]);
        assert!(grids[0].confidence > 0.9, "{:?}", grids[0]);
    }

    #[test]
    fn a_flat_stream_has_no_confident_grid() {
        let onsets = vec![0.0; 512];
        let grids = extract(&onsets, &[0..512], &[(0, 40.0)]);
        assert_eq!(grids[0].confidence, 0.0);
    }

    #[test]
    fn the_offset_is_the_first_beat_at_or_after_the_span_start() {
        let onsets = pulses(40.0, 13.0, 512);
        // A span starting at sample 30: beats at 53, 93, ... so the offset is 23.
        let grids = extract(&onsets, &[0..512], &[(30, 40.0)]);
        assert!((grids[0].offset - 23.0).abs() < 0.25, "{:?}", grids[0]);
    }

    #[test]
    fn continuity_keeps_the_grid_when_phases_rival() {
        // On-beat pulses throughout; in the second window, off-beat pulses a little stronger
        // each but one fewer, so the independent argmax flips to the off-beat phase while the
        // continuity pass holds the first grid (13.0 against 13.2, within the hysteresis).
        let mut onsets = pulses(40.0, 10.0, 1024);
        for (i, v) in onsets.iter_mut().enumerate().skip(512) {
            if (i + 10) % 40 == 0 {
                *v = 1.10;
            }
        }
        let windows = vec![0..512, 512..1024];
        let grids = extract(&onsets, &windows, &[(0, 40.0), (512, 40.0)]);
        assert!((grids[0].offset - 10.0).abs() < 0.25, "{:?}", grids[0]);
        // The second span starts at 512; its first held-grid beat is at 530.
        assert!((grids[1].offset - 18.0).abs() < 0.25, "{:?}", grids[1]);
    }
}

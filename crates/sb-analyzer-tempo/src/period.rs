//! Beat period evidence from the detection function (Davies & Plumbley 2007).
//!
//! Periods and lags are in detection-function samples (one per [`HOP`](crate::onset::HOP)
//! input frames, 11.6 ms at 44.1 kHz).

use std::ops::Range;

/// Shortest candidate beat period: 22 samples is 234.9 BPM.
pub(crate) const MIN_PERIOD: usize = 22;
/// Longest candidate beat period: 86 samples is 60.1 BPM.
pub(crate) const MAX_PERIOD: usize = 86;
pub(crate) const PERIODS: usize = MAX_PERIOD - MIN_PERIOD + 1;

/// Analysis window: 512 samples (5.9 s) hold four comb elements of the longest period.
/// Shared with the realtime estimator ([`crate::live`]), which cuts the same windows
/// incrementally.
pub(crate) const WINDOW: usize = 512;
/// Window step: 128 samples (1.5 s), so consecutive windows share three quarters.
pub(crate) const WINDOW_HOP: usize = 128;
/// Moving-mean span of the adaptive threshold: 16 samples (186 ms), shorter than the
/// shortest period so beats never raise their own threshold away. A value is final once
/// half this span of later values exists ([`crate::live`] finalizes incrementally).
pub(crate) const THRESHOLD_SPAN: usize = 16;
/// Comb elements per period: the period and its next three multiples.
const COMB_ELEMENTS: usize = 4;
/// The comb's widest element ends here, so no autocorrelation lag beyond it is needed.
const COMB_REACH: usize = COMB_ELEMENTS * MAX_PERIOD + COMB_ELEMENTS - 1;
/// Mode of the Rayleigh tempo prior: 43.07 samples is a 0.5 s beat, 120 BPM.
const PRIOR_MODE: f64 = 43.066_406_25;
/// Longest lag the refinement looks at: 2048 samples (23.8 s). Longer lags add precision no
/// display needs and blur under tempo drift; the cap keeps the cost linear in the stream length.
const REFINE_HORIZON: usize = 2048;
/// Fractional refinement step in samples.
const REFINE_STEP: f64 = 1.0 / 256.0;

/// The candidate period of Viterbi state `state`.
pub(crate) fn period_of(state: usize) -> usize {
    MIN_PERIOD + state
}

/// Subtracts a centred moving mean and half-wave rectifies, so only values that stand above
/// their neighbourhood remain.
pub(crate) fn adaptive_threshold(values: &[f32]) -> Vec<f32> {
    let half = THRESHOLD_SPAN / 2;
    let mut prefix = Vec::with_capacity(values.len() + 1);
    prefix.push(0.0f64);
    for &v in values {
        prefix.push(prefix.last().unwrap() + f64::from(v));
    }
    (0..values.len())
        .map(|m| {
            let lo = m.saturating_sub(half);
            let hi = (m + half + 1).min(values.len());
            let mean = (prefix[hi] - prefix[lo]) / (hi - lo) as f64;
            (f64::from(values[m]) - mean).max(0.0) as f32
        })
        .collect()
}

/// Analysis windows over a detection function of `len` samples; one window of the whole stream
/// when it is shorter than [`WINDOW`].
pub(crate) fn windows(len: usize) -> Vec<Range<usize>> {
    let width = len.min(WINDOW);
    (0..=(len - width) / WINDOW_HOP)
        .map(|w| w * WINDOW_HOP..w * WINDOW_HOP + width)
        .collect()
}

/// `x` minus its mean. The thresholded detection function is never negative, and its mean would
/// add a floor to every autocorrelation lag that carries no periodicity: it flattens the comb's
/// contrast between a period and its half, and, shrinking with the lag, tilts the refinement
/// towards short periods.
fn centred(x: &[f32]) -> Vec<f32> {
    let mean = x.iter().map(|&v| f64::from(v)).sum::<f64>() / x.len() as f64;
    x.iter().map(|&v| (f64::from(v) - mean) as f32).collect()
}

/// `acf[l] = sum(x[m] * x[m - l])` for `l` in `0..=max_lag`.
pub(crate) fn autocorrelation(x: &[f32], max_lag: usize) -> Vec<f64> {
    (0..=max_lag.min(x.len().saturating_sub(1)))
        .map(|lag| {
            x[lag..]
                .iter()
                .zip(x)
                .map(|(&a, &b)| f64::from(a * b))
                .sum()
        })
        .collect()
}

/// Comb filterbank output of one window, indexed by Viterbi state: for each period, how
/// strongly the onsets repeat at its multiples, as a mean autocorrelation coefficient in `0..=1`
/// (values slightly above 1 are estimation noise).
///
/// Element `p` of period `t` is the largest autocorrelation coefficient of the [`centred`]
/// window within `p*t - (p-1) ..= p*t + (p-1)`, a span that widens with `p` to absorb timing
/// spread, or 0 when all are negative. The output is the mean over the elements that fit in the
/// window.
///
/// Davies & Plumbley average each span instead. An average divides a single peak by the span
/// width, so the one-bar element of the true period counts a seventh of a one-lag element, and
/// a strong dotted-eighth lag outvotes the bar: syncopated loops then read at 4/3 of their
/// tempo. The maximum gives every multiple the same say.
pub(crate) fn comb_filterbank(window: &[f32]) -> Vec<f64> {
    let mut acf = autocorrelation(&centred(window), COMB_REACH);
    for (lag, value) in acf.iter_mut().enumerate() {
        *value /= (window.len() - lag) as f64;
    }
    let variance = acf[0];
    if variance <= 0.0 {
        return vec![0.0; PERIODS];
    }
    for value in &mut acf {
        *value /= variance;
    }
    (MIN_PERIOD..=MAX_PERIOD)
        .map(|period| {
            let elements: Vec<f64> = (1..=COMB_ELEMENTS)
                .map_while(|p| {
                    let lags = p * period - (p - 1)..=p * period + (p - 1);
                    acf.get(lags)
                        .map(|span| span.iter().copied().fold(0.0, f64::max))
                })
                .collect();
            if elements.is_empty() {
                0.0
            } else {
                elements.iter().sum::<f64>() / elements.len() as f64
            }
        })
        .collect()
}

/// Rayleigh weight of a beat period; it peaks at [`PRIOR_MODE`] and falls off faster towards
/// long periods than towards short ones.
pub(crate) fn tempo_prior(period: f64) -> f64 {
    let beta2 = PRIOR_MODE * PRIOR_MODE;
    period / beta2 * (-period * period / (2.0 * beta2)).exp()
}

/// The fractional period within one sample of `period` whose multiples best line up with the
/// autocorrelation of the whole [`centred`] stream.
///
/// Sums the autocorrelation at every multiple up to half the stream or [`REFINE_HORIZON`], so
/// `k` multiples resolve the period to about `1 / k` of a sample.
pub(crate) fn refine(onsets: &[f32], period: usize) -> f64 {
    let max_lag = (onsets.len() / 2).clamp(period + 1, REFINE_HORIZON);
    let acf = autocorrelation(&centred(onsets), max_lag);
    let multiples = ((acf.len() - 1) / (period + 1)).max(1);
    let score = |t: f64| -> f64 {
        (1..=multiples)
            .map(|k| interpolate(&acf, k as f64 * t))
            .sum()
    };
    let steps = (2.0 / REFINE_STEP) as usize;
    (0..=steps)
        .map(|i| period as f64 - 1.0 + i as f64 * REFINE_STEP)
        .map(|t| (t, score(t)))
        .fold((period as f64, f64::NEG_INFINITY), |best, candidate| {
            if candidate.1 > best.1 {
                candidate
            } else {
                best
            }
        })
        .0
}

fn interpolate(values: &[f64], at: f64) -> f64 {
    let i = at.floor() as usize;
    let frac = at - i as f64;
    match (values.get(i), values.get(i + 1)) {
        (Some(&a), Some(&b)) => a + (b - a) * frac,
        (Some(&a), None) => a,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pulse every `period` samples (fractional periods round each pulse position).
    fn pulses(period: f64, len: usize) -> Vec<f32> {
        let mut x = vec![0.0; len];
        let mut k = 0.0;
        while (k * period).round() < len as f64 {
            x[(k * period).round() as usize] = 1.0;
            k += 1.0;
        }
        x
    }

    #[test]
    fn threshold_keeps_peaks_and_drops_a_constant() {
        let mut x = vec![2.0; 64];
        x[30] = 10.0;
        let t = adaptive_threshold(&x);
        assert!(t[30] > 7.0);
        assert!(t.iter().enumerate().all(|(i, &v)| i == 30 || v == 0.0));
    }

    #[test]
    fn windows_cover_the_stream_in_steps() {
        let spans = |len| -> Vec<(usize, usize)> {
            windows(len).iter().map(|w| (w.start, w.end)).collect()
        };
        assert_eq!(spans(300), [(0, 300)]);
        assert_eq!(spans(512), [(0, 512)]);
        assert_eq!(spans(700), [(0, 512), (128, 640)]);
    }

    #[test]
    fn comb_peaks_at_the_pulse_period() {
        for period in [25, 43, 60, 80] {
            let comb = comb_filterbank(&pulses(period as f64, WINDOW));
            let best = (0..PERIODS)
                .max_by(|&a, &b| comb[a].total_cmp(&comb[b]))
                .unwrap();
            // The comb cannot tell a period from its multiples; the prior decides that later.
            let found = period_of(best);
            assert!(
                found.is_multiple_of(period),
                "period {period}: comb picked {found}"
            );
            // Pair counts round differently at each lag, so multiples can score a little higher.
            let ratio = comb[period - MIN_PERIOD] / comb[best];
            assert!(
                ratio >= 0.95,
                "period {period}: {ratio} of the peak at {found}"
            );
        }
    }

    #[test]
    fn prior_peaks_at_its_mode() {
        let at = |p: f64| tempo_prior(p);
        assert!(at(PRIOR_MODE) > at(PRIOR_MODE - 1.0));
        assert!(at(PRIOR_MODE) > at(PRIOR_MODE + 1.0));
        assert!(at(2.0 * PRIOR_MODE) < at(PRIOR_MODE));
    }

    #[test]
    fn refine_finds_a_fractional_period() {
        for period in [29.69, 40.37, 43.07, 73.83] {
            let x = pulses(period, 2_600);
            let found = refine(&x, period.round() as usize);
            assert!((found - period).abs() < 0.02, "{period}: found {found}");
        }
    }
}

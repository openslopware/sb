//! Tap tempo (ADR-0043): estimating an external beat from tap times, and the rate
//! that matches the loaded track to it. Pure functions; the pane state lives in
//! `app`.

use std::time::{Duration, Instant};

use sb_core::{MAX_RATE, MIN_RATE};

/// Taps closer than this count as one: key repeats arrive faster than any human
/// tap, and `Input::Key` carries no repeat flag to filter them by.
const MIN_TAP_GAP: Duration = Duration::from_millis(100);

/// A gap longer than this starts a new tap series.
const RESET_GAP: Duration = Duration::from_secs(2);

/// Records a tap at `now`: a long gap starts a new series, a too-close tap is
/// ignored as a repeat. Returns whether the tap was recorded — true exactly when
/// the series changed (a push, or a clear+push on a gap reset), false for an
/// ignored repeat.
pub(crate) fn push_tap(taps: &mut Vec<Instant>, now: Instant) -> bool {
    if let Some(&last) = taps.last() {
        let gap = now.saturating_duration_since(last);
        if gap > RESET_GAP {
            taps.clear();
        } else if gap < MIN_TAP_GAP {
            return false;
        }
    }
    taps.push(now);
    true
}

/// The tempo the taps estimate: 60 / the mean inter-tap interval — the span over
/// the intervals, which telescopes — once two taps span one.
pub(crate) fn estimate_bpm(taps: &[Instant]) -> Option<f32> {
    if taps.len() < 2 {
        return None;
    }
    let span = taps.last()?.saturating_duration_since(taps[0]);
    let mean = span.as_secs_f64() / (taps.len() - 1) as f64;
    (mean > 0.0).then_some((60.0 / mean) as f32)
}

/// The rate that makes the track sound at `tapped_bpm`: tapped ÷ track (ADR-0040:
/// effective BPM = source tempo × rate), clamped to the port range.
pub(crate) fn matching_rate(tapped_bpm: f32, track_bpm: f32) -> f32 {
    (tapped_bpm / track_bpm).clamp(MIN_RATE, MAX_RATE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Taps at the given millisecond offsets from one shared base, so intervals
    /// are exact.
    fn taps(offsets_ms: &[u64]) -> Vec<Instant> {
        let base = Instant::now();
        offsets_ms
            .iter()
            .map(|&ms| base + Duration::from_millis(ms))
            .collect()
    }

    #[test]
    fn two_taps_span_one_interval() {
        assert_eq!(estimate_bpm(&taps(&[0, 500])), Some(120.0));
    }

    #[test]
    fn the_estimate_is_the_mean_interval() {
        // 500 ms, 400 ms, 600 ms: mean 500 ms over the 1.5 s span.
        assert_eq!(estimate_bpm(&taps(&[0, 500, 900, 1500])), Some(120.0));
    }

    #[test]
    fn fewer_than_two_taps_estimate_nothing() {
        assert_eq!(estimate_bpm(&[]), None);
        assert_eq!(estimate_bpm(&taps(&[0])), None);
    }

    #[test]
    fn a_long_gap_starts_a_new_series() {
        let base = Instant::now();
        let mut series = taps(&[0, 500]);
        let restart = base + Duration::from_millis(3_000);
        assert!(
            push_tap(&mut series, restart),
            "the gap reset records the tap"
        );
        assert_eq!(series, vec![restart]);
        assert!(
            push_tap(&mut series, base + Duration::from_millis(3_500)),
            "a tap within the gap records"
        );
        assert_eq!(estimate_bpm(&series), Some(120.0));
    }

    #[test]
    fn a_too_close_tap_is_ignored_as_a_repeat() {
        let base = Instant::now();
        let first = base;
        let mut series = vec![first];
        assert!(
            !push_tap(&mut series, base + Duration::from_millis(50)),
            "a repeat is not recorded"
        );
        assert_eq!(series, vec![first]);
        assert!(
            push_tap(&mut series, base + Duration::from_millis(500)),
            "a tap past the repeat gap records"
        );
        assert_eq!(series.len(), 2);
    }

    #[test]
    fn the_matching_rate_is_tapped_over_track_clamped() {
        assert_eq!(matching_rate(128.0, 120.0), 128.0 / 120.0);
        assert_eq!(matching_rate(600.0, 60.0), MAX_RATE);
        assert_eq!(matching_rate(30.0, 120.0), MIN_RATE);
    }
}

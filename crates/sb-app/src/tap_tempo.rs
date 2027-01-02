//! Tap tempo (ADR-0043): estimating an external beat from tap times, and the rate
//! that matches the loaded track to it. Pure functions; the pane state lives in
//! `app`. The metrical-ratio match choice shared by all three tempo followers
//! (sync-peer, Ext, Tap — ADR-0053/0043/0044/0047 amendments 2027-01-02) lives here
//! next to `matching_rate`.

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

/// The metrical ratios a tempo match may lock to (ADR-0053 decision 4 amendment
/// 2027-01-02, shared with the Tap and Ext followers per the ADR-0043/0044/0047
/// amendments of the same date): the plain 1:1 match, half-time and double-time.
/// The order is the tie-break preference (see [`match_ratio`]).
pub(crate) const MATCH_RATIOS: [f32; 3] = [1.0, 0.5, 2.0];

/// The tempo-match choice (ADR-0053 decision 4 amendment 2027-01-02, reading (a) of
/// the settled user decision): the ratio `k` in {1, 1/2, 2} minimizing
/// |source_bpm * k - track_bpm| — the metrical level of the source closest to the
/// track's grid — and the match rate `source_bpm * k / track_bpm` clamped to the port
/// range. At `k = 2` the follower runs double-time against the source, at `k = 1/2`
/// half-time; the source is no longer forced into a 1:1 match that would shift the
/// track an octave. Ties break toward `k = 1` (the plain match), then toward
/// half-time, so a source exactly between two levels keeps the less surprising one.
///
/// The clamp is applied after the k choice and cannot change it: the minimizing k has
/// the candidate rate closest to 1, so it lies inside the port range whenever any
/// candidate does, and when no candidate does, every candidate clamps to the same
/// bound — the outcome is identical to restricting k to feasible rates first.
///
/// Returns `(k, rate)`. Assumes positive finite inputs, as all callers guarantee.
pub(crate) fn match_ratio(source_bpm: f32, track_bpm: f32) -> (f32, f32) {
    let mut best = MATCH_RATIOS[0];
    let mut best_dist = (source_bpm * best - track_bpm).abs();
    for &k in &MATCH_RATIOS[1..] {
        let dist = (source_bpm * k - track_bpm).abs();
        if dist < best_dist {
            best = k;
            best_dist = dist;
        }
    }
    (
        best,
        (source_bpm * best / track_bpm).clamp(MIN_RATE, MAX_RATE),
    )
}

/// The rate that makes the track sound at `source_bpm` (ADR-0043 decision 2,
/// ratio-aware since the 2027-01-02 amendment): the shared metrical-ratio choice of
/// [`match_ratio`] — the source heard at the closest of 1:1, half-time or
/// double-time — clamped to the port range (ADR-0040: effective BPM = source tempo ×
/// rate).
pub(crate) fn matching_rate(source_bpm: f32, track_bpm: f32) -> f32 {
    match_ratio(source_bpm, track_bpm).1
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
    fn the_matching_rate_is_the_closest_metrical_ratio_clamped() {
        // 128 over 120: the plain 1:1 match is closest (8 vs 56 vs 136).
        assert_eq!(matching_rate(128.0, 120.0), 128.0 / 120.0);
        // 600 over 60: half-time is closest (240 vs 540 vs 1140), rate 5 clamps.
        assert_eq!(matching_rate(600.0, 60.0), MAX_RATE);
        // 30 over 120: double-time is closest (60 vs 90 vs 105) — rate 0.5, where
        // the old forced 1:1 match clamped to MIN_RATE.
        assert_eq!(matching_rate(30.0, 120.0), 0.5);
    }

    #[test]
    fn the_match_picks_the_closest_metrical_ratio() {
        // Half-time tap over the track: the track keeps its natural rate.
        assert_eq!(match_ratio(60.0, 120.0), (2.0, 1.0));
        // Double-time tap: likewise.
        assert_eq!(match_ratio(240.0, 120.0), (0.5, 1.0));
        // In between, the plain match wins.
        assert_eq!(match_ratio(90.0, 120.0), (1.0, 0.75));
        assert_eq!(match_ratio(200.0, 120.0), (0.5, 100.0 / 120.0));
        // Ties break toward k = 1: 160 is equidistant from 120 at k = 1 and k = 1/2.
        assert_eq!(match_ratio(160.0, 120.0), (1.0, 160.0 / 120.0));
        // 80 is equidistant at k = 1 and k = 2.
        assert_eq!(match_ratio(80.0, 120.0), (1.0, 80.0 / 120.0));
    }

    #[test]
    fn the_clamp_after_the_choice_cannot_change_it() {
        // When no candidate rate is inside the port range, all clamp to one bound.
        assert_eq!(match_ratio(1000.0, 120.0), (0.5, MAX_RATE));
        assert_eq!(match_ratio(10.0, 120.0), (2.0, MIN_RATE));
        // When any candidate is feasible, the minimizing k is feasible too — swept
        // over two decades of source tempos against a 120 BPM grid.
        for source_bpm in 1..2000 {
            let source = source_bpm as f32;
            let (k, rate) = match_ratio(source, 120.0);
            let any_feasible = MATCH_RATIOS
                .iter()
                .any(|&c| (source * c / 120.0).clamp(MIN_RATE, MAX_RATE) == source * c / 120.0);
            let chosen_feasible = rate == source * k / 120.0;
            assert_eq!(
                chosen_feasible, any_feasible,
                "source {source}: chosen k {k} rate {rate}"
            );
        }
    }
}

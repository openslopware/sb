//! Beat phases (ADR-0034, amended by ADR-0056): where each tempo span's beats fall, from the
//! detection function the analyzer already keeps.
//!
//! A window's phase-score landscape — the summed thresholded onset energy at the grid points of
//! a candidate phase — is multimodal in real music: off-beat onsets rival on-beat ones, and when
//! onset energy lives at the tatum the landscape holds one near-equal maximum per tatum position.
//! No window-local argmax can identify the beat phase there, so instead of one carried argmax
//! each window emits its top-N candidate grids (ADR-0056): the local maxima of the landscape
//! within [`SCORE_BAND`] of the window's best, each refined and scored. The greedy continuity
//! carry is dropped — it wrapped the previous window's phase into the new period and injected
//! the period-refinement error into the votes — and continuity comes from the global fit's
//! consensus (ADR-0054), which votes with every candidate and chooses the metrical level and the
//! consistent mode at track scale. The best-scoring candidate is the span's primary grid, the
//! consumption rule for the top ruler and the chained sync fallback; a genuine section change
//! still re-anchors it, which is the grid following the music.

use std::ops::Range;

/// A rival local maximum is emitted as a candidate when its refined score reaches this share of
/// the window's best. The band subsumes the old continuity carry's hysteresis (also 0.10): the
/// rivals it used to hold are now emitted as candidates instead.
const SCORE_BAND: f64 = 0.10;
/// The most candidate grids one span emits. Six covers the rival set of a tatum-level landscape
/// (one maximum per sixth of a beat) with room for half-beat rivals.
const MAX_CANDIDATES: usize = 6;
/// Coarse phase candidates per period.
const COARSE: usize = 32;
/// Fine search step around a coarse maximum, in detection-function samples.
const FINE: f64 = 1.0 / 64.0;
/// A phase contrast at or below this maps to zero confidence: the score landscape is then flat
/// and the argmax is noise (steady tones and drones score about 1.6 to 2.2, beat-driven
/// material 4 and up).
const CONTRAST_FLOOR: f64 = 2.0;

/// One candidate beat grid, in detection-function samples.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct Grid {
    /// From the span's start to its first beat at or after it, in `0..period`.
    pub offset: f64,
    /// How strongly the onsets support the grid, in `0.0..=1.0`.
    pub confidence: f64,
}

/// The candidate grids of each span, best-scoring first. `windows` holds the analysis window
/// each span was read from and `spans` each span's start and period, all in detection-function
/// samples; the two lists are equally long, one entry per window.
pub(crate) fn extract(
    onsets: &[f32],
    windows: &[Range<usize>],
    spans: &[(usize, f64)],
) -> Vec<Vec<Grid>> {
    debug_assert_eq!(windows.len(), spans.len());
    windows
        .iter()
        .zip(spans)
        .map(|(window, &(start, period))| {
            let score = phase_score(onsets, window, period);
            candidate_phases(&score, period)
                .into_iter()
                .map(|(phase, s, mean)| {
                    let contrast = if mean > 0.0 { s / mean } else { 0.0 };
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

/// The window's candidate phases, best-scoring first, as (phase, score, coarse mean) triples:
/// the local maxima of the coarse score landscape within [`SCORE_BAND`] of the best, each
/// refined, deduplicated, and capped at [`MAX_CANDIDATES`].
fn candidate_phases(score: &impl Fn(f64) -> f64, period: f64) -> Vec<(f64, f64, f64)> {
    let mut coarse = [0.0; COARSE];
    let mut sum = 0.0;
    for (i, c) in coarse.iter_mut().enumerate() {
        *c = score(i as f64 * period / COARSE as f64);
        sum += *c;
    }
    let mean = sum / COARSE as f64;
    // Circular local maxima of the coarse landscape.
    let mut refined: Vec<(f64, f64)> = Vec::new();
    for i in 0..COARSE {
        if coarse[i] >= coarse[(i + COARSE - 1) % COARSE] && coarse[i] >= coarse[(i + 1) % COARSE] {
            refined.push(refine(score, i as f64 * period / COARSE as f64, period));
        }
    }
    let best = refined
        .iter()
        .map(|r| r.1)
        .fold(f64::NEG_INFINITY, f64::max);
    refined.retain(|r| r.1 >= best * (1.0 - SCORE_BAND));
    // Merge refined maxima that converged on the same peak (closer than one coarse step,
    // circularly), keeping the higher score.
    refined.sort_by(|a, b| a.0.total_cmp(&b.0));
    let step = period / COARSE as f64;
    let mut deduped: Vec<(f64, f64)> = Vec::new();
    for r in refined {
        if let Some(last) = deduped.last_mut()
            && r.0 - last.0 < step
        {
            if r.1 > last.1 {
                *last = r;
            }
            continue;
        }
        deduped.push(r);
    }
    if deduped.len() > 1 {
        let wrap = deduped[0].0 + period - deduped[deduped.len() - 1].0;
        if wrap < step {
            if deduped[0].1 >= deduped[deduped.len() - 1].1 {
                deduped.pop();
            } else {
                deduped.remove(0);
            }
        }
    }
    deduped.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.total_cmp(&b.0)));
    deduped.truncate(MAX_CANDIDATES);
    deduped
        .into_iter()
        .map(|(phase, s)| (phase, s, mean))
        .collect()
}

/// Refine a coarse phase to its local best: a fine search within one coarse step, then a
/// parabolic interpolation. Returns the phase and its (pre-parabolic) score.
fn refine(score: &impl Fn(f64) -> f64, coarse: f64, period: f64) -> (f64, f64) {
    let mut refined = (coarse, score(coarse));
    let mut offset = -period / COARSE as f64;
    while offset <= period / COARSE as f64 {
        let s = score(coarse + offset);
        if s > refined.1 {
            refined = (coarse + offset, s);
        }
        offset += FINE;
    }
    let (p0, s0) = refined;
    let denom = score(p0 - FINE) - 2.0 * s0 + score(p0 + FINE);
    let phase = if denom < 0.0 {
        (p0 + 0.5 * (score(p0 - FINE) - score(p0 + FINE)) / denom * FINE).rem_euclid(period)
    } else {
        p0.rem_euclid(period)
    };
    (phase, s0)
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

    /// A click train every `step` samples, each click a small triangle so the coarse phase
    /// landscape samples it cleanly.
    fn clicks(step: usize, len: usize, amp: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut x = vec![0.0f32; len];
        for p in (0..len).step_by(step) {
            let a = amp(p);
            x[p] = x[p].max(a);
            for (d, w) in [(1usize, 0.5f32), (2, 0.25)] {
                if p + d < len {
                    x[p + d] = x[p + d].max(a * w);
                }
                if p >= d {
                    x[p - d] = x[p - d].max(a * w);
                }
            }
        }
        x
    }

    /// The absolute phase (mod `period`) of a grid's first beat: `start + offset` is the first
    /// beat at or after the span start, and beats repeat every `period`.
    fn phase_of(start: usize, grid: &Grid, period: f64) -> f64 {
        (start as f64 + grid.offset).rem_euclid(period)
    }

    #[test]
    fn a_pulse_train_recovers_its_phase() {
        let onsets = pulses(40.0, 13.0, 512);
        let grids = extract(&onsets, &[0..512], &[(0, 40.0)]);
        assert_eq!(grids[0].len(), 1, "{:?}", grids[0]);
        assert!((grids[0][0].offset - 13.0).abs() < 0.25, "{:?}", grids[0]);
        assert!(grids[0][0].confidence > 0.9, "{:?}", grids[0]);
    }

    #[test]
    fn a_flat_stream_has_no_confident_grid() {
        let onsets = vec![0.0; 512];
        let grids = extract(&onsets, &[0..512], &[(0, 40.0)]);
        assert!(
            grids[0].iter().all(|g| g.confidence == 0.0),
            "{:?}",
            grids[0]
        );
    }

    #[test]
    fn the_offset_is_the_first_beat_at_or_after_the_span_start() {
        let onsets = pulses(40.0, 13.0, 512);
        // A span starting at sample 30: beats at 53, 93, ... so the offset is 23.
        let grids = extract(&onsets, &[0..512], &[(30, 40.0)]);
        assert!((grids[0][0].offset - 23.0).abs() < 0.25, "{:?}", grids[0]);
    }

    #[test]
    fn rivals_within_the_band_are_emitted_alongside_the_best() {
        // On-beat pulses throughout; in the second window, off-beat pulses a little stronger
        // each but one fewer, so the window's own best is the off-beat phase while the on-beat
        // phase stays within the band. Both are emitted; the primary is the window's own best
        // (the old continuity carry held the previous grid here — ADR-0056 drops it).
        let mut onsets = pulses(40.0, 10.0, 1024);
        for (i, v) in onsets.iter_mut().enumerate().skip(512) {
            if (i + 10) % 40 == 0 {
                *v = 1.10;
            }
        }
        let windows = vec![0..512, 512..1024];
        let grids = extract(&onsets, &windows, &[(0, 40.0), (512, 40.0)]);
        assert_eq!(grids[0].len(), 1, "{:?}", grids[0]);
        assert!((grids[0][0].offset - 10.0).abs() < 0.25, "{:?}", grids[0]);
        assert_eq!(grids[1].len(), 2, "{:?}", grids[1]);
        // The second span starts at 512; its own best (off-beat) grid's first beat is at 550.
        assert!((grids[1][0].offset - 38.0).abs() < 0.25, "{:?}", grids[1]);
        // The on-beat rival's first beat is at 530.
        assert!((grids[1][1].offset - 18.0).abs() < 0.25, "{:?}", grids[1]);
    }

    #[test]
    fn rivals_outside_the_band_are_not_emitted() {
        // The same rivalry with the off-beat pulses far stronger: the on-beat phase falls
        // outside the band and only the best grid is emitted.
        let mut onsets = pulses(40.0, 10.0, 1024);
        for (i, v) in onsets.iter_mut().enumerate().skip(512) {
            if (i + 10) % 40 == 0 {
                *v = 2.0;
            }
        }
        let windows = vec![0..512, 512..1024];
        let grids = extract(&onsets, &windows, &[(0, 40.0), (512, 40.0)]);
        assert_eq!(grids[1].len(), 1, "{:?}", grids[1]);
        assert!((grids[1][0].offset - 38.0).abs() < 0.25, "{:?}", grids[1]);
    }

    #[test]
    fn the_candidate_set_is_capped() {
        // Eight equally strong rivals (a click every fifth of a period): all within the band,
        // capped at six, best-scoring first with ties broken by phase.
        let onsets = clicks(5, 512, |_| 1.0);
        let grids = extract(&onsets, &[0..512], &[(0, 40.0)]);
        assert_eq!(grids[0].len(), MAX_CANDIDATES, "{:?}", grids[0]);
    }

    #[test]
    fn a_tatum_layer_with_rotating_accents_emits_every_tatum_position() {
        // Finding 1b (ADR-0056): onset energy at the tatum (a sixth of a beat) makes the
        // landscape hold one near-equal maximum per tatum position, and the fixed window
        // lattice lets a different position win each window. Every window must emit all six
        // positions as candidates — the ambiguity explicit — while the primary rotates.
        const PERIOD: f64 = 60.0;
        const TATUM: usize = 10;
        /// A whole number of periods, so every candidate phase scores the same number of
        /// grid points per window.
        const WINDOW: usize = 480;
        const WINDOWS: usize = 6;
        // Within window w, the clicks at tatum position w are accented.
        let onsets = clicks(TATUM, WINDOW * WINDOWS, |p| {
            if (p / TATUM) % 6 == p / WINDOW {
                1.0
            } else {
                0.95
            }
        });
        let windows: Vec<Range<usize>> =
            (0..WINDOWS).map(|w| w * WINDOW..(w + 1) * WINDOW).collect();
        let spans: Vec<(usize, f64)> = (0..WINDOWS).map(|w| (w * WINDOW, PERIOD)).collect();
        let grids = extract(&onsets, &windows, &spans);
        for (w, span_grids) in grids.iter().enumerate() {
            assert_eq!(span_grids.len(), 6, "window {w}: {:?}", span_grids);
            let mut positions: Vec<i64> = span_grids
                .iter()
                .map(|g| (phase_of(spans[w].0, g, PERIOD) / TATUM as f64).round() as i64)
                .collect();
            positions.sort_unstable();
            assert_eq!(
                positions,
                vec![0, 1, 2, 3, 4, 5],
                "window {w}: {:?}",
                span_grids
            );
            // The primary is the window's accented position.
            let primary =
                (phase_of(spans[w].0, &span_grids[0], PERIOD) / TATUM as f64).round() as i64;
            assert_eq!(primary, (w % 6) as i64, "window {w}: {:?}", span_grids);
        }
    }
}

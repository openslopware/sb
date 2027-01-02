//! Hold-to-loop scrubbing (ADR-0025): the loop width from settings and tempo, and the region
//! around the held pointer or from the playhead on.

use sb_core::{Basis, Frame, HoldWidth, LoopUnit, Region, Settings, TempoReading};

/// Detected tempos below this confidence are not used, as the frontend does not show them.
/// Shared with the live tempo source's reading filter (ADR-0044).
pub(crate) const MIN_CONFIDENCE: f32 = 0.1;
/// A loop narrower than this is a buzz, not a sound.
const MIN_WIDTH_MS: f64 = 5.0;

/// Where a hold's loop lies relative to its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Anchor {
    Centre,
    Start,
}

/// The tempo at source frame `at`: the detected map's span there, else the detected file
/// tempo, else the one in the file name.
pub(crate) fn bpm_at(readings: &[TempoReading], at: u64) -> Option<f32> {
    let confident = |c: Option<f32>| c.is_none_or(|c| c >= MIN_CONFIDENCE);
    let usable = |bpm: f32| (bpm.is_finite() && bpm > 0.0).then_some(bpm);
    let signal = readings.iter().find(|r| r.tempo.basis == Basis::Signal);
    let live = signal
        .and_then(|r| r.tempo.map.as_ref()?.at(at).cloned())
        .filter(|s| s.confidence >= MIN_CONFIDENCE)
        .and_then(|s| usable(s.bpm));
    live.or_else(|| {
        signal
            .filter(|r| confident(r.confidence))
            .and_then(|r| usable(r.tempo.bpm))
    })
    .or_else(|| {
        readings
            .iter()
            .find(|r| r.tempo.basis == Basis::Name)
            .and_then(|r| usable(r.tempo.bpm))
    })
}

/// The beat widths `b` steps through after milliseconds: 1/4, 1/2 and 1 beat, then 1, 2 and 4
/// bars of 4/4.
const BEAT_STEPS: [f32; 6] = [0.25, 0.5, 1.0, 4.0, 8.0, 16.0];

/// Milliseconds, then each of [`BEAT_STEPS`], then milliseconds again. A configured beat width
/// between steps moves to the next larger one.
pub(crate) fn cycle(settings: &mut Settings) {
    let next = match settings.scrub_loop_unit {
        LoopUnit::Ms => BEAT_STEPS.first(),
        LoopUnit::Beats => BEAT_STEPS
            .iter()
            .find(|&&b| b > settings.scrub_loop_beats + 1e-4),
    };
    match next {
        Some(&beats) => {
            settings.scrub_loop_unit = LoopUnit::Beats;
            settings.scrub_loop_beats = beats;
        }
        None => settings.scrub_loop_unit = LoopUnit::Ms,
    }
}

/// One step wider or narrower through the widths of [`cycle`], without wrapping around. Returns
/// whether the width changed.
pub(crate) fn step(settings: &mut Settings, wider: bool) -> bool {
    let beats = settings.scrub_loop_beats;
    match (settings.scrub_loop_unit, wider) {
        (LoopUnit::Ms, false) => return false,
        (LoopUnit::Beats, true) if BEAT_STEPS.iter().all(|&b| b <= beats + 1e-4) => return false,
        (_, true) => cycle(settings),
        (LoopUnit::Beats, false) => match BEAT_STEPS.iter().rfind(|&&b| b < beats - 1e-4) {
            Some(&narrower) => settings.scrub_loop_beats = narrower,
            None => settings.scrub_loop_unit = LoopUnit::Ms,
        },
    }
    true
}

/// The configured width as the view shows it, for the tempo at `at`.
pub(crate) fn width(settings: &Settings, readings: &[TempoReading], at: u64) -> HoldWidth {
    match settings.scrub_loop_unit {
        LoopUnit::Ms => HoldWidth::Millis(settings.scrub_loop_ms),
        LoopUnit::Beats => HoldWidth::Beats {
            beats: settings.scrub_loop_beats,
            fallback: bpm_at(readings, at)
                .is_none()
                .then_some(settings.scrub_loop_ms),
        },
    }
}

fn width_ms(settings: &Settings, readings: &[TempoReading], at: u64) -> f64 {
    let ms = match width(settings, readings, at) {
        HoldWidth::Beats {
            beats,
            fallback: None,
        } if beats.is_finite() && beats > 0.0 => {
            let bpm = bpm_at(readings, at).expect("no fallback means a tempo");
            f64::from(beats) * 60_000.0 / f64::from(bpm)
        }
        _ => f64::from(settings.scrub_loop_ms),
    };
    ms.max(MIN_WIDTH_MS)
}

/// The loop around `centre` and its crossfade in frames: centred, shifted to stay inside the
/// file, and the whole file when it is shorter than the width.
pub(crate) fn region(
    settings: &Settings,
    readings: &[TempoReading],
    (at, anchor): (Frame, Anchor),
    frames: u64,
    rate: u32,
) -> Option<(Region, u64)> {
    let to_frames = |ms: f64| (ms * f64::from(rate) / 1000.0).round() as u64;
    let width = to_frames(width_ms(settings, readings, at.0))
        .max(1)
        .min(frames);
    let before = match anchor {
        Anchor::Centre => width / 2,
        Anchor::Start => 0,
    };
    let start =
        at.0.saturating_sub(before)
            .min(frames.saturating_sub(width));
    let region = Region::new(Frame(start), Frame(start + width)).ok()?;
    let crossfade = to_frames(f64::from(settings.scrub_crossfade_ms));
    Some((region, crossfade))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sb_core::{Tempo, TempoMap, TempoSpan};

    use super::*;

    const RATE: u32 = 48_000;

    fn reading(basis: Basis, bpm: f32, confidence: Option<f32>) -> TempoReading {
        TempoReading {
            tempo: Tempo {
                bpm,
                basis,
                map: None,
            },
            confidence,
        }
    }

    fn beats(n: f32) -> Settings {
        Settings {
            scrub_loop_unit: LoopUnit::Beats,
            scrub_loop_beats: n,
            ..Settings::default()
        }
    }

    fn span_of(settings: &Settings, readings: &[TempoReading], centre: u64) -> (u64, u64) {
        anchored(settings, readings, (Frame(centre), Anchor::Centre))
    }

    fn anchored(settings: &Settings, readings: &[TempoReading], at: (Frame, Anchor)) -> (u64, u64) {
        let (r, _) = region(settings, readings, at, 10 * RATE as u64, RATE).unwrap();
        (r.start().0, r.end().0)
    }

    #[test]
    fn a_start_anchored_loop_begins_at_its_frame_and_stays_inside_the_file() {
        let from = |at| anchored(&Settings::default(), &[], (Frame(at), Anchor::Start));
        assert_eq!(from(48_000), (48_000, 48_000 + 3_840));
        assert_eq!(from(0), (0, 3_840));
        let end = 10 * RATE as u64;
        assert_eq!(from(end - 100), (end - 3_840, end));
    }

    #[test]
    fn stepping_stops_at_the_narrowest_and_the_widest() {
        let mut s = Settings::default();
        assert!(!step(&mut s, false), "milliseconds are the narrowest");
        let mut seen = Vec::new();
        while step(&mut s, true) {
            seen.push(s.scrub_loop_beats);
        }
        assert_eq!(seen, BEAT_STEPS);
        for want in [8.0, 4.0, 1.0, 0.5, 0.25] {
            assert!(step(&mut s, false));
            assert_eq!(s.scrub_loop_beats, want);
        }
        assert!(step(&mut s, false));
        assert_eq!(s.scrub_loop_unit, LoopUnit::Ms);

        let mut between = beats(2.0);
        assert!(step(&mut between, false));
        assert_eq!(between.scrub_loop_beats, 1.0);
    }

    #[test]
    fn cycling_steps_from_milliseconds_through_the_beat_widths_and_back() {
        let mut s = Settings::default();
        let mut seen = Vec::new();
        for _ in 0..8 {
            cycle(&mut s);
            seen.push(width(&s, &[], 0));
        }
        let beats = |beats| HoldWidth::Beats {
            beats,
            fallback: Some(80),
        };
        assert_eq!(
            seen,
            [
                beats(0.25),
                beats(0.5),
                beats(1.0),
                beats(4.0),
                beats(8.0),
                beats(16.0),
                HoldWidth::Millis(80),
                beats(0.25)
            ]
        );
    }

    #[test]
    fn a_configured_beat_width_between_steps_cycles_to_the_next_larger_one() {
        let mut s = beats(0.75);
        cycle(&mut s);
        assert_eq!(s.scrub_loop_beats, 1.0);
        let mut s = beats(2.0);
        cycle(&mut s);
        assert_eq!(s.scrub_loop_beats, 4.0);
        let mut s = beats(32.0);
        cycle(&mut s);
        assert_eq!(s.scrub_loop_unit, LoopUnit::Ms);
    }

    #[test]
    fn milliseconds_centre_the_loop_on_the_pointer() {
        assert_eq!(
            span_of(&Settings::default(), &[], 48_000),
            (48_000 - 1_920, 48_000 + 1_920)
        );
    }

    #[test]
    fn the_loop_shifts_to_stay_inside_the_file() {
        assert_eq!(span_of(&Settings::default(), &[], 100), (0, 3_840));
        let end = 10 * RATE as u64;
        assert_eq!(span_of(&Settings::default(), &[], end), (end - 3_840, end));
    }

    #[test]
    fn a_short_file_loops_whole() {
        let (r, _) = region(
            &Settings::default(),
            &[],
            (Frame(10), Anchor::Centre),
            1_000,
            RATE,
        )
        .unwrap();
        assert_eq!((r.start().0, r.end().0), (0, 1_000));
    }

    #[test]
    fn beats_use_the_detected_tempo() {
        let readings = [reading(Basis::Signal, 120.0, Some(0.8))];
        // A quarter beat at 120 BPM is 125 ms.
        let (s, e) = span_of(&beats(0.25), &readings, 96_000);
        assert_eq!(e - s, 6_000);
    }

    #[test]
    fn beats_follow_the_tempo_map_under_the_pointer() {
        let map = TempoMap {
            spans: vec![
                TempoSpan {
                    start: 0,
                    bpm: 120.0,
                    confidence: 0.5,
                    beat: None,
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 240_000,
                    bpm: 60.0,
                    confidence: 0.5,
                    beat: None,
                    candidates: Vec::new(),
                },
            ],
        };
        let mut r = reading(Basis::Signal, 90.0, Some(0.05));
        r.tempo.map = Some(Arc::new(map));
        let (s, e) = span_of(&beats(1.0), &[r], 300_000);
        assert_eq!(e - s, 48_000);
    }

    #[test]
    fn beats_fall_back_to_the_name_then_to_milliseconds() {
        let weak = reading(Basis::Signal, 90.0, Some(0.05));
        let name = reading(Basis::Name, 60.0, None);
        let wide = |readings: &[TempoReading]| {
            let (s, e) = span_of(&beats(1.0), readings, 96_000);
            e - s
        };
        assert_eq!(wide(&[weak.clone(), name]), 48_000, "60 BPM from the name");
        assert_eq!(wide(std::slice::from_ref(&weak)), 3_840, "80 ms");
        assert_eq!(
            width(&beats(0.25), &[weak], 0),
            HoldWidth::Beats {
                beats: 0.25,
                fallback: Some(80)
            }
        );
    }
}

//! The drawn playhead. Audio plays at a steady rate, but some outputs report its position with
//! noise: on PipeWire readings wander up to about 16 ms around the true position, in sudden
//! steps, more so once another stream has played. At close zoom 16 ms can be wider than the view,
//! so the drawn playhead advances at the playback speed and corrects toward the readings slowly,
//! never changing its speed by more than [`MAX_CORRECTION`].
//!
//! Audio starts some tens of milliseconds after a resume, a load or a seek, and the reading stands
//! still until it does; so after each of those the playhead waits for the reading to move.

use std::path::{Path, PathBuf};

/// A reading this far from the prediction is a seek, a loop wrap or a stall, not clock noise:
/// the playhead jumps to it.
pub(crate) const SNAP_SECONDS: f64 = 0.06;
/// How fast the playhead converges on the readings.
const SETTLE_SECONDS: f64 = 2.0;
/// The largest share of the playback speed a correction adds or takes away.
const MAX_CORRECTION: f64 = 0.01;

#[derive(Debug, Default)]
pub(crate) struct Playhead {
    last: Option<Drawn>,
}

#[derive(Debug)]
struct Drawn {
    path: PathBuf,
    frame: f64,
    /// Seconds.
    time: f64,
    /// `frame` is a reading the playhead stays on until the readings move.
    held: bool,
}

/// One frame's inputs: the player's position and what it means.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reading {
    pub frame: f64,
    pub rate: f64,
    /// Source frames per second of output relative to `rate`: the manual playback rate
    /// (ADR-0040) while playing, 0 when nothing plays.
    pub speed: f64,
    pub total: f64,
}

impl Playhead {
    /// The frame last drawn for `path`, if the last drawing was of `path`.
    pub(crate) fn drawn(&self, path: &Path) -> Option<f64> {
        self.last
            .as_ref()
            .filter(|d| d.path == path)
            .map(|d| d.frame)
    }

    /// The frame to draw at `time` (seconds, monotonic).
    pub(crate) fn at(&mut self, path: &Path, reading: Reading, time: f64) -> f64 {
        let read = reading.frame.clamp(0.0, reading.total);
        let last = self.last.as_ref().filter(|d| d.path == path);
        let (frame, held) = match last {
            Some(d) if reading.speed > 0.0 && d.held => (read, read == d.frame),
            Some(d) if reading.speed > 0.0 => {
                let dt = (time - d.time).max(0.0);
                let predicted = d.frame + dt * reading.rate * reading.speed;
                let error = read - predicted;
                if error.abs() > SNAP_SECONDS * reading.rate {
                    (read, true)
                } else {
                    let limit = MAX_CORRECTION * dt * reading.rate * reading.speed;
                    let correction = error * (1.0 - (-dt / SETTLE_SECONDS).exp());
                    let frame = predicted + correction.clamp(-limit, limit);
                    (frame.clamp(0.0, reading.total), false)
                }
            }
            _ => (read, true),
        };
        self.last = Some(Drawn {
            path: path.to_path_buf(),
            frame,
            time,
            held,
        });
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 44_100.0;
    const FRAME: f64 = 1.0 / 60.0;

    fn playing(frame: f64) -> Reading {
        Reading {
            frame,
            rate: RATE,
            speed: 1.0,
            total: 1e9,
        }
    }

    /// Readings as PipeWire reported them after a notification sound: off the true position by
    /// an offset (ms) that steps every 80 frames.
    fn noisy(n: usize) -> f64 {
        const OFFSETS: [f64; 10] = [0.0, 9.0, -8.0, 7.0, -9.0, 15.0, 3.0, -5.0, 16.0, -10.0];
        let t = n as f64 * FRAME;
        (t + OFFSETS[(n / 80) % OFFSETS.len()] / 1000.0) * RATE
    }

    #[test]
    fn noisy_readings_are_drawn_at_a_steady_speed_near_the_true_position() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        let mut prev = head.at(path, playing(0.0), 0.0);
        for n in 1..1200 {
            let t = n as f64 * FRAME;
            let drawn = head.at(path, playing(noisy(n)), t);
            let speed = (drawn - prev) / (FRAME * RATE);
            assert!(
                (speed - 1.0).abs() <= MAX_CORRECTION + 1e-9,
                "frame {n}: speed {speed}"
            );
            assert!((drawn - t * RATE).abs() < 0.016 * RATE, "frame {n}");
            prev = drawn;
        }
    }

    #[test]
    fn a_lasting_offset_is_caught_up_within_seconds() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        head.at(path, playing(0.0), 0.0);
        let late = 0.03 * RATE;
        let mut drawn = 0.0;
        for n in 1..=600 {
            let t = n as f64 * FRAME;
            drawn = head.at(path, playing(t * RATE + late), t);
        }
        assert!((drawn - (10.0 * RATE + late)).abs() < 0.002 * RATE);
    }

    #[test]
    fn the_playhead_advances_at_the_manual_rate() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        let at_double_rate = |frame: f64| Reading {
            speed: 2.0,
            ..playing(frame)
        };
        head.at(path, at_double_rate(0.0), 0.0);
        let mut prev = 0.0;
        for n in 1..600 {
            let t = n as f64 * FRAME;
            let heard = t * RATE * 2.0;
            let drawn = head.at(path, at_double_rate(heard), t);
            let speed = (drawn - prev) / (FRAME * RATE);
            assert!(
                (speed - 2.0).abs() <= 2.0 * MAX_CORRECTION + 1e-9,
                "frame {n}: speed {speed}"
            );
            assert!((drawn - heard).abs() < 0.016 * RATE, "frame {n}");
            prev = drawn;
        }
    }

    #[test]
    fn after_a_resume_the_playhead_waits_for_the_audio_to_start() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        let paused = Reading {
            speed: 0.0,
            ..playing(5_000.0)
        };
        head.at(path, paused, 0.0);
        let start_latency = 3;
        for n in 1..=start_latency {
            let t = n as f64 * FRAME;
            assert_eq!(head.at(path, playing(5_000.0), t), 5_000.0, "frame {n}");
        }
        for n in start_latency + 1..200 {
            let t = n as f64 * FRAME;
            let heard = 5_000.0 + (t - start_latency as f64 * FRAME) * RATE;
            let drawn = head.at(path, playing(heard), t);
            assert!((drawn - heard).abs() < 1.0, "frame {n}: {drawn} vs {heard}");
        }
    }

    #[test]
    fn seeks_and_loop_wraps_jump() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        head.at(path, playing(10_000.0), 0.0);
        assert_eq!(head.at(path, playing(500.0), FRAME), 500.0, "wrap");
        assert_eq!(
            head.at(path, playing(90_000.0), 2.0 * FRAME),
            90_000.0,
            "seek"
        );
    }

    #[test]
    fn paused_another_file_or_the_first_reading_is_drawn_as_read() {
        let (a, b) = (Path::new("/a.flac"), Path::new("/b.flac"));
        let mut head = Playhead::default();
        assert_eq!(head.at(a, playing(1_000.0), 0.0), 1_000.0);
        let paused = Reading {
            speed: 0.0,
            ..playing(1_234.0)
        };
        assert_eq!(head.at(a, paused, 1.0), 1_234.0);
        head.at(a, playing(1_234.0), 1.0);
        assert_eq!(head.at(b, playing(77.0), 1.0 + FRAME), 77.0);
    }

    #[test]
    fn the_playhead_stays_within_the_file() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        let end = Reading {
            total: 1_000.0,
            ..playing(990.0)
        };
        head.at(path, end, 0.0);
        assert_eq!(
            head.at(
                path,
                Reading {
                    frame: 1_000.0,
                    ..end
                },
                1.0
            ),
            1_000.0
        );
    }
}

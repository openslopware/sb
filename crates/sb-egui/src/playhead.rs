//! The drawn playhead. Some audio outputs report the playback position in steps: on PipeWire it
//! stalls for about 9 ms and then catches up, every 1.5 s or so, up to 20 ms off. Drawn as read,
//! that jumps the zoomed waveform by hundreds of pixels. Instead the drawn playhead advances at
//! the playback speed from frame to frame and is pulled gently toward each reading.

use std::path::{Path, PathBuf};

/// A reading this far from the prediction is a seek, a loop wrap or a stall, not clock noise:
/// the playhead jumps to it.
const SNAP_SECONDS: f64 = 0.06;
/// How fast the playhead converges on the readings.
const SETTLE_SECONDS: f64 = 0.25;

#[derive(Debug, Default)]
pub(crate) struct Playhead {
    /// The file, and the frame drawn at `time` seconds.
    last: Option<(PathBuf, f64, f64)>,
}

/// One frame's inputs: the player's position and what it means.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reading {
    pub frame: f64,
    pub rate: f64,
    /// Source frames per second of output relative to `rate`: 1 at normal playback, 0 when
    /// nothing plays.
    pub speed: f64,
    pub total: f64,
}

impl Playhead {
    /// The frame to draw at `time` (seconds, monotonic).
    pub(crate) fn at(&mut self, path: &Path, reading: Reading, time: f64) -> f64 {
        let drawn = match &self.last {
            Some((p, frame, at)) if p == path && reading.speed > 0.0 => {
                let dt = (time - at).max(0.0);
                let predicted = frame + dt * reading.rate * reading.speed;
                let error = reading.frame - predicted;
                if error.abs() > SNAP_SECONDS * reading.rate {
                    reading.frame
                } else {
                    predicted + error * (1.0 - (-dt / SETTLE_SECONDS).exp())
                }
            }
            _ => reading.frame,
        }
        .clamp(0.0, reading.total);
        match &mut self.last {
            Some((p, frame, at)) if p == path => (*frame, *at) = (drawn, time),
            _ => self.last = Some((path.to_path_buf(), drawn, time)),
        }
        drawn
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

    /// Readings as a stepping output clock reports them: on time, except every 90th frame
    /// (1.5 s) stalls 9 ms and the next one catches up.
    fn stepping(n: usize) -> f64 {
        let t = n as f64 * FRAME;
        let lag = if n.is_multiple_of(90) { 0.009 } else { 0.0 };
        (t - lag) * RATE
    }

    #[test]
    fn a_stepping_clock_is_drawn_smoothly_and_close_to_the_true_position() {
        let path = Path::new("/a.flac");
        let mut head = Playhead::default();
        let mut prev = head.at(path, playing(0.0), 0.0);
        for n in 1..600 {
            let t = n as f64 * FRAME;
            let drawn = head.at(path, playing(stepping(n)), t);
            let step = drawn - prev;
            assert!(
                (step - FRAME * RATE).abs() < 0.1 * FRAME * RATE,
                "frame {n}: moved {step:.0} frames"
            );
            assert!((drawn - t * RATE).abs() < 0.002 * RATE, "frame {n}");
            prev = drawn;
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

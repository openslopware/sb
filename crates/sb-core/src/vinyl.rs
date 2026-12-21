//! The motion of a scrubbed record (ADR-0023), one output frame at a time, for `Player`
//! implementations.
//!
//! The read position follows the target with time constant `τ = feel.smoothing`; the speed
//! follows that pull with `τ / 4`, which damps the pair critically, so speed never steps when a
//! new target arrives.
//!
//! The target moves on between updates at the hand's velocity, for up to
//! [`EXTRAPOLATE_SECONDS`], and that velocity feeds the speed directly: a slow, steady drag
//! whose position arrives in uneven whole-pixel steps then plays at a steady speed, and the
//! pull toward the target only corrects small errors.
//!
//! Targets are absolute. A scrub starts with the read position ahead of the first target by the
//! output still queued; that lead is closed over [`LEAD_SECONDS`] rather than at once, so a
//! grab does not jerk backwards.

use crate::ports::ScrubFeel;

/// Time constant over which the read position's lead on the first target is closed.
pub const LEAD_SECONDS: f64 = 0.1;
/// How long the target keeps moving at the hand's velocity without a new update.
pub const EXTRAPOLATE_SECONDS: f64 = 0.1;

/// Source frames played per output frame and where, for one scrub.
#[derive(Clone, Debug, PartialEq)]
pub struct Vinyl {
    pos: f64,
    speed: f64,
    /// What is left of the read position's lead on the first target.
    offset: f64,
    /// Per-frame factor by which `offset` shrinks.
    offset_decay: f64,
    target: f64,
    /// The hand's velocity, in source frames per output frame.
    velocity: f64,
    /// Output frames since the last target.
    since: f64,
    /// `EXTRAPOLATE_SECONDS` in output frames.
    horizon: f64,
    /// Time constant of the position, in output frames.
    tau: f64,
    max_speed: f64,
    spin_up: Option<SpinUp>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SpinUp {
    from: f64,
    done: u64,
    len: u64,
}

impl Vinyl {
    /// A scrub reading from source frame `pos` at `speed`, whose first target is `target`.
    pub fn new(pos: f64, speed: f64, target: u64, feel: ScrubFeel, rate: u32) -> Self {
        Self {
            pos,
            speed,
            offset: pos - target as f64,
            offset_decay: (-1.0 / (LEAD_SECONDS * f64::from(rate.max(1)))).exp(),
            target: target as f64,
            velocity: 0.0,
            since: 0.0,
            horizon: EXTRAPOLATE_SECONDS * f64::from(rate),
            tau: (feel.smoothing.as_secs_f64() * f64::from(rate)).max(1.0),
            max_speed: f64::from(feel.max_speed.max(0.0)),
            spin_up: None,
        }
    }

    /// A new target, with the hand's `velocity` in source frames per second.
    pub fn retarget(&mut self, target: u64, velocity: f32, feel: ScrubFeel, rate: u32) {
        self.target = target as f64;
        self.velocity = f64::from(velocity) / f64::from(rate.max(1));
        self.since = 0.0;
        self.tau = (feel.smoothing.as_secs_f64() * f64::from(rate)).max(1.0);
        self.max_speed = f64::from(feel.max_speed.max(0.0));
    }

    /// Ramps the speed linearly to 1 over `frames` output frames.
    pub fn end(&mut self, frames: u64) {
        self.spin_up = Some(SpinUp {
            from: self.speed,
            done: 0,
            len: frames.max(1),
        });
    }

    /// The source frame to play now, then advances one output frame. `last` is the file's last
    /// frame, where the read position stops, as it does at frame 0.
    pub fn step(&mut self, last: f64) -> f64 {
        let now = self.pos;
        self.offset *= self.offset_decay;
        match &mut self.spin_up {
            Some(s) if s.done < s.len => {
                s.done += 1;
                self.speed = s.from + (1.0 - s.from) * s.done as f64 / s.len as f64;
            }
            Some(_) => self.speed = 1.0,
            None => {
                let moving = self.since < self.horizon;
                let ahead = self.velocity * self.since.min(self.horizon);
                let feed = if moving { self.velocity } else { 0.0 };
                self.since += 1.0;
                let pull = ((self.target + ahead + self.offset - self.pos) / self.tau + feed)
                    .clamp(-self.max_speed, self.max_speed);
                let alpha = 1.0 - (-4.0 / self.tau).exp();
                self.speed += (pull - self.speed) * alpha;
            }
        }
        self.pos += self.speed;
        if self.pos <= 0.0 || self.pos >= last {
            self.pos = self.pos.clamp(0.0, last.max(0.0));
            if self.spin_up.is_none() {
                self.speed = 0.0;
            }
        }
        now
    }

    pub fn position(&self) -> f64 {
        self.pos
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// After the spin-up: the whole frame normal playback continues from.
    pub fn spun_up(&self) -> Option<u64> {
        self.spin_up
            .filter(|s| s.done >= s.len)
            .map(|_| self.pos.round().max(0.0) as u64)
    }
}

/// Catmull-Rom interpolation of `sample(frame)` at fractional `pos`; exact at whole frames.
pub fn interpolate(sample: impl Fn(i64) -> f32, pos: f64) -> f32 {
    let i = pos.floor() as i64;
    let t = (pos - i as f64) as f32;
    let (p0, p1, p2, p3) = (sample(i - 1), sample(i), sample(i + 1), sample(i + 2));
    if t == 0.0 {
        return p1;
    }
    0.5 * (2.0 * p1
        + (p2 - p0) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t
        + (3.0 * (p1 - p2) + p3 - p0) * t * t * t)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const RATE: u32 = 1_000;

    fn feel(max_speed: f32) -> ScrubFeel {
        ScrubFeel {
            smoothing: Duration::from_millis(20),
            max_speed,
        }
    }

    fn run(v: &mut Vinyl, frames: usize) -> Vec<f64> {
        (0..frames).map(|_| v.step(1e9)).collect()
    }

    #[test]
    fn a_still_target_is_reached_without_overshoot() {
        let mut v = Vinyl::new(100.0, 0.0, 100, feel(100.0), RATE);
        v.retarget(150, 0.0, feel(100.0), RATE);
        let path = run(&mut v, 400);
        assert!((v.position() - 150.0).abs() < 0.01, "{}", v.position());
        assert!(path.iter().all(|&p| p <= 150.0 + 1e-6), "no overshoot");
    }

    #[test]
    fn the_lead_on_the_first_target_is_closed_gradually() {
        let rate = 44_100;
        let mut v = Vinyl::new(1_000.0, 0.0, 400, feel(100.0), rate);
        let early = run(&mut v, 441);
        let first_ms: Vec<f64> = early.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(
            first_ms.iter().all(|&s| s > -0.25),
            "no jerk backwards: {:?}",
            &first_ms[..5]
        );
        run(&mut v, 44_100);
        assert!((v.position() - 400.0).abs() < 0.05, "{}", v.position());
    }

    #[test]
    fn speed_is_limited_and_changes_without_steps() {
        let rate = 44_100;
        let mut v = Vinyl::new(0.0, 0.0, 0, feel(2.0), rate);
        v.retarget(1_000_000, 0.0, feel(2.0), rate);
        let path = run(&mut v, 20_000);
        let speeds: Vec<f64> = path.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(speeds.iter().all(|&s| s <= 2.0 + 1e-9), "limited");
        assert!(speeds.last().unwrap() > &1.99, "reaches the limit");
        assert!(
            speeds.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01),
            "no step in speed"
        );
    }

    #[test]
    fn it_plays_backwards_and_stops_at_the_start() {
        let mut v = Vinyl::new(50.0, 1.0, 50, feel(4.0), RATE);
        v.retarget(0, 0.0, feel(4.0), RATE);
        run(&mut v, 50);
        assert!(v.position() < 40.0, "moving back: {}", v.position());
        let mut far = Vinyl::new(5.0, -4.0, 1_000, feel(4.0), RATE);
        far.retarget(0, 0.0, feel(4.0), RATE);
        run(&mut far, 10);
        assert_eq!(far.position(), 0.0);
        assert_eq!(far.speed(), 0.0);
    }

    #[test]
    fn spin_up_ramps_to_normal_speed_then_rounds_to_a_frame() {
        let mut v = Vinyl::new(10.3, -1.0, 10, feel(4.0), RATE);
        v.end(4);
        assert_eq!(v.spun_up(), None);
        run(&mut v, 4);
        assert_eq!(v.speed(), 1.0);
        assert_eq!(v.spun_up(), Some(v.position().round() as u64));
    }

    /// A drag at 300 frames/s in 60 Hz updates: either raw positions in whole-pixel steps of 20
    /// frames, as a slow mouse drag at close zoom gives, or the fitted position and velocity the
    /// app sends.
    fn stepped_drag(fitted: bool) -> Vec<f64> {
        let rate = 44_100;
        let f = ScrubFeel {
            smoothing: Duration::from_millis(20),
            max_speed: 4.0,
        };
        let mut v = Vinyl::new(0.0, 0.0, 0, f, rate);
        let mut path = Vec::new();
        for update in 0..120 {
            let hand = 300.0 * f64::from(update) / 60.0;
            let (target, velocity) = if fitted {
                (hand, 300.0)
            } else {
                ((hand / 20.0).floor() * 20.0, 0.0)
            };
            v.retarget(target as u64, velocity, f, rate);
            path.extend(run(&mut v, 735));
        }
        let speeds: Vec<f64> = path.windows(2).map(|w| (w[1] - w[0]) * 44_100.0).collect();
        speeds[speeds.len() / 2..].to_vec()
    }

    fn spread(speeds: &[f64]) -> f64 {
        let max = speeds.iter().copied().fold(f64::MIN, f64::max);
        let min = speeds.iter().copied().fold(f64::MAX, f64::min);
        max - min
    }

    #[test]
    fn the_hands_velocity_keeps_a_stepped_slow_drag_steady() {
        let stepped = spread(&stepped_drag(false));
        let carried = spread(&stepped_drag(true));
        assert!(
            carried < stepped / 4.0,
            "speed spread {carried:.0} frames/s fitted, {stepped:.0} stepped"
        );
        let mean = stepped_drag(true).iter().sum::<f64>() / stepped_drag(true).len() as f64;
        assert!((mean - 300.0).abs() < 15.0, "mean speed {mean}");
    }

    #[test]
    fn the_target_stops_moving_when_updates_stop() {
        let mut v = Vinyl::new(0.0, 0.0, 0, feel(100.0), RATE);
        v.retarget(0, 1_000.0, feel(100.0), RATE);
        run(&mut v, 2_000);
        let p = v.position();
        run(&mut v, 1_000);
        assert!((v.position() - p).abs() < 0.5, "came to rest near {p}");
        assert!(p < 150.0, "moved for about 0.1 s at 1 frame/ms: {p}");
    }

    #[test]
    fn interpolation_is_exact_at_frames_and_smooth_between() {
        let s = |i: i64| i as f32 * 2.0;
        assert_eq!(interpolate(s, 3.0), 6.0);
        assert!(
            (interpolate(s, 3.5) - 7.0).abs() < 1e-6,
            "linear data stays linear"
        );
    }
}

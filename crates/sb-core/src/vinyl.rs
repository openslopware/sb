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
//!
//! The read position never stays more than `feel.max_lag` from the target (ADR-0024):
//! [`Vinyl::catch_up`] jumps there with a crossfade.

use crate::ports::ScrubFeel;

/// Time constant over which the read position's lead on the first target is closed.
pub const LEAD_SECONDS: f64 = 0.1;
/// How long the target keeps moving at the hand's velocity without a new update.
pub const EXTRAPOLATE_SECONDS: f64 = 0.1;

/// How much of the file can be played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub decoded: u64,
    /// `decoded` is the file's length; until then it still grows.
    pub complete: bool,
}

impl Extent {
    /// The furthest position to read from. Unlimited while decoding: what is not decoded yet is
    /// silent.
    fn last(self) -> f64 {
        if self.complete {
            self.decoded.saturating_sub(1) as f64
        } else {
            f64::INFINITY
        }
    }
}

/// What one output frame plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heard {
    /// The read position, in source frames.
    pub at: f64,
    /// While a jump crossfades: the position left behind, with the gains of it and of `at`.
    outgoing: Option<(f64, f32, f32)>,
}

impl Heard {
    /// One channel's output value, from that channel's `sample(frame)`.
    pub fn mix(&self, sample: impl Fn(i64) -> f32) -> f32 {
        let v = interpolate(&sample, self.at);
        match self.outgoing {
            Some((from, out, inc)) => out * interpolate(&sample, from) + inc * v,
            None => v,
        }
    }
}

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
    /// In source frames.
    max_lag: f64,
    /// Length of a jump's crossfade, in output frames.
    crossfade: u64,
    outgoing: Option<Outgoing>,
    spin_up: Option<SpinUp>,
    /// The target to jump to because the scrub ended too far from it.
    landing: Option<f64>,
}

/// The stream a jump left, fading out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Outgoing {
    pos: f64,
    speed: f64,
    done: u64,
    len: u64,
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
        let mut vinyl = Self {
            pos,
            speed,
            offset: pos - target as f64,
            offset_decay: (-1.0 / (LEAD_SECONDS * f64::from(rate.max(1)))).exp(),
            target: target as f64,
            velocity: 0.0,
            since: 0.0,
            horizon: EXTRAPOLATE_SECONDS * f64::from(rate),
            tau: 1.0,
            max_speed: 0.0,
            max_lag: 0.0,
            crossfade: 0,
            outgoing: None,
            spin_up: None,
            landing: None,
        };
        vinyl.set_feel(feel, rate);
        vinyl
    }

    fn set_feel(&mut self, feel: ScrubFeel, rate: u32) {
        let frames = |d: std::time::Duration| d.as_secs_f64() * f64::from(rate);
        self.tau = frames(feel.smoothing).max(1.0);
        self.max_speed = f64::from(feel.max_speed.max(0.0));
        self.max_lag = frames(feel.max_lag);
        self.crossfade = frames(feel.crossfade).round() as u64;
    }

    /// A new target, with the hand's `velocity` in source frames per second. Grabs the record
    /// again if it was spinning up.
    pub fn retarget(&mut self, target: u64, velocity: f32, feel: ScrubFeel, rate: u32) {
        self.target = target as f64;
        self.velocity = f64::from(velocity) / f64::from(rate.max(1));
        self.since = 0.0;
        self.spin_up = None;
        self.landing = None;
        self.set_feel(feel, rate);
    }

    /// Ramps the speed linearly to 1 over `frames` output frames, from the newest target if the
    /// read position is too far from it.
    pub fn end(&mut self, frames: u64) {
        self.landing = ((self.target - self.pos).abs() > self.max_lag).then_some(self.target);
        self.spin_up = Some(SpinUp {
            from: self.speed,
            done: 0,
            len: frames.max(1),
        });
    }

    /// Jumps to the target when the read position is more than `max_lag` from it (ADR-0024). A
    /// running crossfade finishes first. To be called before every block of output, about every
    /// 10 ms.
    pub fn catch_up(&mut self, extent: Extent) {
        if self.outgoing.is_some() {
            return;
        }
        let last = extent.last();
        let to = if self.spin_up.is_some() {
            let Some(landing) = self.landing.take() else {
                return;
            };
            landing.clamp(0.0, last)
        } else {
            let ahead = self.velocity * self.since.min(self.horizon);
            let goal = (self.target + ahead).clamp(0.0, last);
            if (goal - self.pos).abs() <= self.max_lag {
                return;
            }
            goal
        };
        self.outgoing = (self.crossfade > 0).then_some(Outgoing {
            pos: self.pos,
            speed: self.speed,
            done: 0,
            len: self.crossfade,
        });
        self.pos = to;
        self.offset = 0.0;
        self.speed = self.velocity.clamp(-self.max_speed, self.max_speed);
        if let Some(s) = self.spin_up.as_mut() {
            s.from = self.speed;
        }
    }

    /// What to play now; then advances one output frame. The read position stops at the first
    /// and last frame, and a spin-up waits for audio that is not decoded yet.
    pub fn step(&mut self, extent: Extent) -> Heard {
        let now = Heard {
            at: self.pos,
            outgoing: self.outgoing.map(|o| {
                let (out, inc) = equal_power(o.done, o.len);
                (o.pos, out, inc)
            }),
        };
        if let Some(o) = self.outgoing.as_mut() {
            o.pos += o.speed;
            o.done += 1;
            if o.done >= o.len {
                self.outgoing = None;
            }
        }
        // Interpolation reads two frames ahead.
        if self.spin_up.is_some() && !extent.complete && self.pos + 2.0 >= extent.decoded as f64 {
            return now;
        }
        let last = extent.last();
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
            self.pos = self.pos.clamp(0.0, last);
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
            .filter(|s| s.done >= s.len && self.landing.is_none() && self.outgoing.is_none())
            .map(|_| self.pos.round().max(0.0) as u64)
    }
}

/// Equal-power gains `(outgoing, incoming)` for frame `k` of a `len`-frame crossfade.
pub fn equal_power(k: u64, len: u64) -> (f32, f32) {
    let theta = std::f32::consts::FRAC_PI_2 * (k as f32 + 0.5) / len as f32;
    (theta.cos(), theta.sin())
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
            max_lag: Duration::from_secs(3600),
            crossfade: Duration::from_millis(10),
        }
    }

    const WHOLE: Extent = Extent {
        decoded: 1_000_000_000,
        complete: true,
    };

    /// Limits the lag to 300 frames at `RATE`.
    fn close() -> ScrubFeel {
        ScrubFeel {
            max_lag: Duration::from_millis(300),
            ..feel(4.0)
        }
    }

    /// One output frame, with the lag checked before it.
    fn next(v: &mut Vinyl, extent: Extent) -> Heard {
        v.catch_up(extent);
        v.step(extent)
    }

    fn run(v: &mut Vinyl, frames: usize) -> Vec<f64> {
        (0..frames).map(|_| v.step(WHOLE).at).collect()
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
        let f = feel(4.0);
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
    fn a_target_beyond_the_limit_is_jumped_to_with_a_crossfade() {
        let mut v = Vinyl::new(0.0, 1.0, 0, close(), RATE);
        v.retarget(5_000, 0.0, close(), RATE);
        let first = next(&mut v, WHOLE);
        assert_eq!(first.at, 5_000.0);
        assert!(
            first
                .outgoing
                .is_some_and(|(at, out, _)| at == 0.0 && out > 0.9)
        );
        for _ in 1..10 {
            next(&mut v, WHOLE);
        }
        assert_eq!(next(&mut v, WHOLE).outgoing, None, "faded over 10 ms");
        assert_eq!(v.position(), 5_000.0, "rests on the target");
    }

    #[test]
    fn a_target_within_the_limit_is_reached_without_a_jump() {
        let mut v = Vinyl::new(0.0, 0.0, 0, close(), RATE);
        v.retarget(300, 0.0, close(), RATE);
        let mut last = 0.0;
        for _ in 0..500 {
            let at = next(&mut v, WHOLE).at;
            assert!((at - last).abs() <= 4.0, "{last} to {at}");
            last = at;
        }
        assert!((v.position() - 300.0).abs() < 0.01);
    }

    #[test]
    fn a_hand_that_outruns_the_limit_is_followed_in_jumps() {
        let mut v = Vinyl::new(0.0, 0.0, 0, close(), RATE);
        for ms in 0..1_000u64 {
            // 50x, updated every 16 ms.
            if ms % 16 == 0 {
                v.retarget(ms * 50, 50_000.0, close(), RATE);
            }
            next(&mut v, WHOLE);
            // One crossfade at 50x less the speed limit on top of the limit.
            let lag = ((ms * 50) as f64 - v.position()).abs();
            assert!(lag <= 300.0 + 11.0 * 50.0, "{lag} behind at {ms} ms");
        }
    }

    #[test]
    fn letting_go_far_behind_plays_on_from_the_target() {
        let mut v = Vinyl::new(0.0, 0.0, 0, close(), RATE);
        // The release falls into the crossfade of an earlier jump.
        v.retarget(9_000, 0.0, close(), RATE);
        next(&mut v, WHOLE);
        v.retarget(5_000, 0.0, close(), RATE);
        v.end(1);
        let mut spun_up = None;
        for _ in 0..100 {
            next(&mut v, WHOLE);
            spun_up = spun_up.or(v.spun_up());
        }
        let frame = spun_up.expect("spins up");
        assert!((5_000..5_020).contains(&frame), "{frame}");
    }

    #[test]
    fn letting_go_within_the_limit_plays_on_without_a_jump() {
        let mut v = Vinyl::new(0.0, 0.0, 0, close(), RATE);
        v.retarget(200, 0.0, close(), RATE);
        v.end(10);
        assert_eq!(next(&mut v, WHOLE).at, 0.0);
        assert_eq!(v.outgoing, None);
    }

    #[test]
    fn grabbing_during_the_spin_up_follows_the_hand_again() {
        let mut v = Vinyl::new(100.0, 0.0, 100, close(), RATE);
        v.end(300);
        next(&mut v, WHOLE);
        v.retarget(150, 0.0, close(), RATE);
        for _ in 0..500 {
            next(&mut v, WHOLE);
        }
        assert!((v.position() - 150.0).abs() < 0.01, "{}", v.position());
    }

    #[test]
    fn a_target_not_decoded_yet_is_waited_for() {
        let mut v = Vinyl::new(0.0, 0.0, 0, close(), RATE);
        v.retarget(5_000, 0.0, close(), RATE);
        v.end(10);
        let decoding = Extent {
            decoded: 1_000,
            complete: false,
        };
        for _ in 0..200 {
            next(&mut v, decoding);
        }
        assert_eq!((v.position(), v.spun_up()), (5_000.0, None));
        for _ in 0..10 {
            next(&mut v, WHOLE);
        }
        assert!(v.spun_up().is_some());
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

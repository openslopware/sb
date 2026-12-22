//! The hand on a grabbed waveform (ADR-0023). A slow drag moves the pointer in whole-pixel
//! steps at uneven times; the hand's velocity is measured between those steps, and its position
//! extrapolated from the last one, so the steps do not reach the playback speed.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sb_core::Frame;

/// Steps of the hand the velocity is measured over.
const WINDOW: Duration = Duration::from_millis(150);
/// A gap this many times the usual one between steps means the hand has stopped.
const LATE: f64 = 2.0;

#[derive(Debug, Default)]
pub(crate) struct Hand {
    /// When the hand reached each new position, oldest first.
    steps: VecDeque<(Instant, f64)>,
    sent: Option<(Frame, f32)>,
}

impl Hand {
    /// Records the hand at `at` and returns the target and velocity (source frames per second)
    /// to follow when they differ from what was sent last.
    pub(crate) fn next(&mut self, now: Instant, at: Frame, frames: u64) -> Option<(Frame, f32)> {
        let x = at.0 as f64;
        if self.steps.back().is_none_or(|&(_, last)| last != x) {
            self.steps.push_back((now, x));
        }
        while self.steps.len() > 2
            && self
                .steps
                .front()
                .is_some_and(|&(t, _)| now.duration_since(t) > WINDOW)
        {
            self.steps.pop_front();
        }
        let (frame, velocity) = self.estimate(now);
        let target = (
            Frame(frame.round().clamp(0.0, frames as f64) as u64),
            velocity,
        );
        (self.sent != Some(target)).then(|| {
            self.sent = Some(target);
            target
        })
    }

    /// The hand lets go at `at`: the last target to follow, unless it was the last one sent.
    pub(crate) fn settle(&mut self, at: Frame) -> Option<(Frame, f32)> {
        let target = (at, 0.0);
        (self.sent != Some(target)).then(|| {
            self.sent = Some(target);
            target
        })
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    fn estimate(&self, now: Instant) -> (f64, f32) {
        let (Some(&(first_t, first_x)), Some(&(last_t, last_x))) =
            (self.steps.front(), self.steps.back())
        else {
            return (0.0, 0.0);
        };
        let span = last_t.duration_since(first_t).as_secs_f64();
        if self.steps.len() < 2 || span <= 0.0 {
            return (last_x, 0.0);
        }
        let gap = span / (self.steps.len() - 1) as f64;
        let since = now.duration_since(last_t).as_secs_f64();
        if since > LATE * gap {
            return (last_x, 0.0);
        }
        let velocity = (last_x - first_x) / span;
        let ahead = velocity * since.min(gap);
        (last_x + ahead, velocity as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_micros(16_667);

    #[test]
    fn a_stepped_steady_drag_fits_to_its_true_position_and_velocity() {
        let mut hand = Hand::default();
        let start = Instant::now();
        let mut last = None;
        for tick in 0..60u32 {
            let true_frame = 300.0 * f64::from(tick) / 60.0;
            let stepped = (true_frame / 20.0).floor() * 20.0;
            if let Some(sent) = hand.next(start + TICK * tick, Frame(stepped as u64), 1 << 20) {
                last = Some((tick, sent, true_frame));
            }
        }
        let (_, (frame, velocity), true_frame) = last.unwrap();
        assert!((velocity - 300.0).abs() < 15.0, "velocity {velocity}");
        assert!(
            (frame.0 as f64 - true_frame).abs() < 12.0,
            "fitted {frame:?} vs {true_frame}"
        );
    }

    #[test]
    fn a_still_hand_settles_at_zero_velocity_and_then_sends_nothing() {
        let mut hand = Hand::default();
        let start = Instant::now();
        for tick in 0..10u32 {
            hand.next(start + TICK * tick, Frame(u64::from(tick) * 100), 1 << 20);
        }
        let mut sent = Vec::new();
        for tick in 10..30u32 {
            if let Some(s) = hand.next(start + TICK * tick, Frame(900), 1 << 20) {
                sent.push(s);
            }
        }
        assert_eq!(sent.last(), Some(&(Frame(900), 0.0)), "{sent:?}");
        assert!(hand.next(start + TICK * 31, Frame(900), 1 << 20).is_none());
    }

    #[test]
    fn the_first_position_is_sent_as_is() {
        let mut hand = Hand::default();
        assert_eq!(
            hand.next(Instant::now(), Frame(1234), 1 << 20),
            Some((Frame(1234), 0.0))
        );
    }
}

//! Seek arithmetic (spec §5), in source frames.

use sb_core::{Action, Frame, Settings};

/// The frame a seek action moves to from `from` in a file of `frames` frames at `rate`: rounded
/// to nearest and clamped to `[0, frames]`. `None` for non-seek actions and non-finite input.
pub(crate) fn target(
    action: &Action,
    from: Frame,
    frames: u64,
    rate: u32,
    settings: &Settings,
) -> Option<Frame> {
    let n = frames as f64;
    unclamped(action, from.0 as f64, frames, rate, settings)
        .map(|raw| Frame(raw.round().clamp(0.0, n) as u64))
}

/// The unclamped frame a seek action moves to from `from`, for the scroll grab's hand
/// (ADR-0023): the view follows the hand past the file's ends while the audio target stays
/// clamped. `None` for non-seek actions and non-finite input.
pub(crate) fn unclamped(
    action: &Action,
    from: f64,
    frames: u64,
    rate: u32,
    settings: &Settings,
) -> Option<f64> {
    let n = frames as f64;
    let small = || settings.seek_small.resolve(frames, rate) as f64;
    let relative = |delta: f64| from + delta;
    let raw = match *action {
        Action::SeekStep { forward, large } => {
            let step = if large {
                settings.seek_large.resolve(frames, rate) as f64
            } else {
                small()
            };
            relative(if forward { step } else { -step })
        }
        Action::SeekToFraction(f) => f * n,
        Action::SeekByWidthFraction(w) => {
            let sign = if settings.invert_scroll { -1.0 } else { 1.0 };
            relative(f64::from(w) * n * f64::from(settings.scroll_sensitivity) * sign)
        }
        Action::SeekLines(lines) => relative(f64::from(lines) * small()),
        _ => return None,
    };
    raw.is_finite().then_some(raw)
}

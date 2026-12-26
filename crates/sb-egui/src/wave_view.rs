//! The waveform's view (ADR-0014): which frames it shows. Presentation only; the core never sees
//! this state.

use std::num::{NonZeroU32, NonZeroU64};

use crate::{WaveMode, Waveform};

/// Deepest zoom.
const MAX_PX_PER_FRAME: f64 = 8.0;
/// One `+` or `-` press.
pub(crate) const KEY_STEP: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Zoom {
    /// Shows `1 / factor` as many frames: above 1 zooms in.
    By(f64),
    Whole,
}

/// The length of the shown file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Extent {
    pub frames: NonZeroU64,
    /// `None` until known; the file then shows whole and does not zoom.
    pub rate: Option<NonZeroU32>,
}

/// The zoom, in seconds so that it carries across files. The visible range is not stored: it
/// follows from the zoom and the playback position each frame.
#[derive(Debug, Default)]
pub(crate) struct WaveView {
    /// Seconds across the waveform width; `None` shows the whole file whatever its length.
    seconds: Option<f64>,
    pub mode: WaveMode,
}

impl WaveView {
    pub(crate) fn new(saved: Waveform) -> Self {
        Self {
            seconds: saved.zoom_seconds,
            mode: saved.mode,
        }
    }

    pub(crate) fn saved(&self) -> Waveform {
        Waveform {
            zoom_seconds: self.seconds,
            mode: self.mode,
        }
    }

    /// Applies to the frames shown, so zooming a file shorter than the stored zoom starts from
    /// the whole file.
    pub(crate) fn zoom(&mut self, zoom: Zoom, file: Extent, width: f32) {
        self.seconds = match (zoom, file.rate) {
            (Zoom::Whole, _) => None,
            (Zoom::By(_), None) => self.seconds,
            (Zoom::By(factor), Some(rate)) => {
                let span = self.span(file, width) / factor;
                (span < file.frames.get() as f64)
                    .then(|| clamp_span(span, file.frames, width) / f64::from(rate.get()))
            }
        };
    }

    /// `position` is fractional: the drawn playhead moves between frames at deep zoom.
    pub(crate) fn visible(&self, position: f64, file: Extent, width: f32) -> Visible {
        follow(self.span(file, width), position, file.frames)
    }

    /// The view centred on `position` without clamping to the file: the playhead stays at the
    /// centre and the file pads with blank past its ends, so a track starts at the cursor and
    /// scrolls in from the right. Used unless in loop mode, where the view follows clamped so
    /// a loop can stand still and the cursor move within it.
    pub(crate) fn centred(&self, position: f64, file: Extent, width: f32) -> Visible {
        let span = self.span(file, width);
        Visible {
            start: position - span / 2.0,
            frames: span,
        }
    }

    /// Frames across the width for `file`, which leaves the stored seconds as they are.
    fn span(&self, file: Extent, width: f32) -> f64 {
        let frames = match (self.seconds, file.rate) {
            (Some(seconds), Some(rate)) => seconds * f64::from(rate.get()),
            _ => f64::INFINITY,
        };
        clamp_span(frames, file.frames, width)
    }
}

/// Frames `[start, start + frames)` across the waveform width, fractional at deep zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Visible {
    pub start: f64,
    /// Always positive.
    pub frames: f64,
}

impl Visible {
    pub(crate) fn end(self) -> f64 {
        self.start + self.frames
    }

    /// The view `along` (0 to 1) of the way to `target`, easing out: fast first, settling last.
    pub(crate) fn toward(self, target: Visible, along: f64) -> Visible {
        let eased = 1.0 - (1.0 - along.clamp(0.0, 1.0)).powi(3);
        Visible {
            start: self.start + (target.start - self.start) * eased,
            frames: self.frames + (target.frames - self.frames) * eased,
        }
    }

    /// This view moved just far enough to show `start..end`; of a longer range, its start.
    pub(crate) fn showing(self, start: f64, end: f64) -> Visible {
        let to_end = self.start.max(end - self.frames);
        Visible {
            start: to_end.min(start),
            ..self
        }
    }

    pub(crate) fn x_of(self, frame: f64, left: f32, width: f32) -> f32 {
        left + ((frame - self.start) / self.frames * f64::from(width)) as f32
    }

    /// The frame under `x`, clamped to the visible range.
    pub(crate) fn frame_at(self, x: f32, left: f32, width: f32) -> f64 {
        let along = if width > 0.0 {
            f64::from(((x - left) / width).clamp(0.0, 1.0))
        } else {
            0.0
        };
        self.start + along * self.frames
    }
}

/// The loop-mode follow rule: centred on the playhead, clamped to the file, so near either end
/// the view stops and the playhead moves. Outside loop mode the view is centred without
/// clamping instead ([`WaveView::centred`]) and the playhead never leaves the centre.
fn follow(span: f64, position: f64, total: NonZeroU64) -> Visible {
    let total = total.get() as f64;
    Visible {
        start: (position - span / 2.0).clamp(0.0, total - span),
        frames: span,
    }
}

fn clamp_span(span: f64, total: NonZeroU64, width: f32) -> f64 {
    let total = total.get() as f64;
    let deepest = (f64::from(width.max(1.0)) / MAX_PX_PER_FRAME).min(total);
    span.clamp(deepest, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1000.0;
    const RATE: u32 = 1000;

    fn at(frames: u64, rate: u32) -> Extent {
        Extent {
            frames: NonZeroU64::new(frames).unwrap(),
            rate: NonZeroU32::new(rate),
        }
    }

    fn file(frames: u64) -> Extent {
        at(frames, RATE)
    }

    fn zoomed(seconds: f64) -> WaveView {
        WaveView {
            seconds: Some(seconds),
            ..WaveView::default()
        }
    }

    #[test]
    fn toward_moves_from_one_view_to_the_other_without_overshooting() {
        let from = Visible {
            start: 1_000.0,
            frames: 500.0,
        };
        let to = Visible {
            start: 3_000.0,
            frames: 500.0,
        };
        assert_eq!(from.toward(to, 0.0), from);
        assert_eq!(from.toward(to, 1.0), to);
        assert_eq!(from.toward(to, 7.0), to);
        let starts: Vec<f64> = (0..=10)
            .map(|i| from.toward(to, f64::from(i) / 10.0).start)
            .collect();
        assert!(starts.windows(2).all(|w| w[0] <= w[1]), "{starts:?}");
        assert!(starts[5] > 2_000.0, "eases out: {}", starts[5]);
    }

    #[test]
    fn follow_centres_the_playhead_in_the_middle() {
        let v = zoomed(1.0).visible(50_000.0, file(100_000), WIDTH);
        assert_eq!(
            v,
            Visible {
                start: 49_500.0,
                frames: 1000.0
            }
        );
    }

    #[test]
    fn follow_stops_at_both_ends() {
        let view = zoomed(1.0);
        assert_eq!(view.visible(200.0, file(100_000), WIDTH).start, 0.0);
        assert_eq!(view.visible(99_900.0, file(100_000), WIDTH).start, 99_000.0);
        assert_eq!(
            view.visible(100_000.0, file(100_000), WIDTH).start,
            99_000.0
        );
    }

    #[test]
    fn centred_keeps_the_playhead_at_the_centre_past_the_file_ends() {
        let view = zoomed(1.0);
        let n = file(100_000);
        assert_eq!(
            view.centred(0.0, n, WIDTH),
            Visible {
                start: -500.0,
                frames: 1000.0
            },
            "at the start the view reaches half a span before the file"
        );
        assert_eq!(view.centred(50_000.0, n, WIDTH).start, 49_500.0);
        assert_eq!(
            view.centred(100_000.0, n, WIDTH),
            Visible {
                start: 99_500.0,
                frames: 1000.0
            },
            "at the end it reaches half a span past the file"
        );
    }

    #[test]
    fn centred_scrolls_even_when_the_whole_file_fits() {
        let view = WaveView::default();
        let n = file(100_000);
        assert_eq!(view.centred(0.0, n, WIDTH).start, -50_000.0);
        assert_eq!(view.centred(50_000.0, n, WIDTH).start, 0.0);
        assert_eq!(view.centred(100_000.0, n, WIDTH).start, 50_000.0);
    }

    #[test]
    fn whole_file_span_never_moves() {
        let view = WaveView::default();
        for pos in [0, 30_000, 100_000] {
            assert_eq!(
                view.visible(pos as f64, file(100_000), WIDTH),
                Visible {
                    start: 0.0,
                    frames: 100_000.0
                }
            );
        }
    }

    #[test]
    fn zoom_stays_between_eight_px_per_frame_and_the_whole_file() {
        let n = file(1_000_000);
        let mut view = WaveView::default();
        view.zoom(Zoom::By(1e9), n, WIDTH);
        assert_eq!(view.visible(0.0, n, WIDTH).frames, 125.0);
        view.zoom(Zoom::By(1e-9), n, WIDTH);
        assert_eq!(
            view.saved().zoom_seconds,
            None,
            "zooming out past the file is whole"
        );
        view.zoom(Zoom::By(KEY_STEP), n, WIDTH);
        assert_eq!(view.visible(0.0, n, WIDTH).frames, 500_000.0);
        view.zoom(Zoom::Whole, n, WIDTH);
        assert_eq!(view.visible(0.0, n, WIDTH).frames, 1_000_000.0);
        assert_eq!(view.saved().zoom_seconds, None);
    }

    #[test]
    fn showing_a_range_moves_the_view_no_further_than_needed() {
        let view = Visible {
            start: 100.0,
            frames: 50.0,
        };
        let start = |from, to| view.showing(from, to).start;
        assert_eq!(start(110.0, 120.0), 100.0, "in view already");
        assert_eq!(start(145.0, 160.0), 110.0, "past the right edge");
        assert_eq!(start(90.0, 95.0), 90.0, "past the left edge");
        assert_eq!(start(120.0, 300.0), 120.0, "longer than the view");
    }

    #[test]
    fn a_file_shorter_than_the_deepest_zoom_does_not_zoom() {
        let mut view = WaveView::default();
        view.zoom(Zoom::By(4.0), file(50), WIDTH);
        assert_eq!(view.visible(0.0, file(50), WIDTH).frames, 50.0);
    }

    #[test]
    fn zoom_keeps_a_centred_playhead_in_place() {
        let n = file(1_000_000);
        let mut view = WaveView::default();
        view.zoom(Zoom::By(4.0), n, WIDTH);
        let before = view.visible(400_000.0, n, WIDTH);
        view.zoom(Zoom::By(3.0), n, WIDTH);
        let after = view.visible(400_000.0, n, WIDTH);
        assert_eq!(before.x_of(400_000.0, 0.0, WIDTH), WIDTH / 2.0);
        assert_eq!(after.x_of(400_000.0, 0.0, WIDTH), WIDTH / 2.0);
        assert!(after.frames < before.frames);
    }

    #[test]
    fn the_zoom_carries_to_another_file_as_seconds() {
        let mut view = WaveView::default();
        view.zoom(Zoom::By(4.0), file(100_000), WIDTH);
        assert_eq!(view.saved().zoom_seconds, Some(25.0));
        assert_eq!(view.visible(0.0, file(400_000), WIDTH).frames, 25_000.0);
        assert_eq!(
            view.visible(0.0, at(400_000, 2 * RATE), WIDTH).frames,
            50_000.0,
            "twice the rate shows twice the frames"
        );
    }

    #[test]
    fn a_shorter_file_shows_whole_and_keeps_the_stored_zoom() {
        let view = zoomed(25.0);
        assert_eq!(view.visible(0.0, file(10_000), WIDTH).frames, 10_000.0);
        assert_eq!(view.saved().zoom_seconds, Some(25.0));
        assert_eq!(view.visible(0.0, file(100_000), WIDTH).frames, 25_000.0);
    }

    #[test]
    fn zooming_a_shorter_file_starts_from_what_it_shows() {
        let mut view = zoomed(25.0);
        view.zoom(Zoom::By(2.0), file(10_000), WIDTH);
        assert_eq!(view.saved().zoom_seconds, Some(5.0));
        let mut view = zoomed(25.0);
        view.zoom(Zoom::By(0.5), file(10_000), WIDTH);
        assert_eq!(view.saved().zoom_seconds, None);
    }

    #[test]
    fn an_unknown_rate_shows_the_whole_file_and_keeps_the_zoom() {
        let unknown = Extent {
            frames: NonZeroU64::new(100_000).unwrap(),
            rate: None,
        };
        let mut view = zoomed(25.0);
        view.zoom(Zoom::By(2.0), unknown, WIDTH);
        assert_eq!(view.visible(0.0, unknown, WIDTH).frames, 100_000.0);
        assert_eq!(view.saved().zoom_seconds, Some(25.0));
    }

    #[test]
    fn x_and_frame_map_both_ways() {
        let v = Visible {
            start: 1000.0,
            frames: 500.0,
        };
        assert_eq!(v.x_of(1250.0, 100.0, 1000.0), 600.0);
        assert_eq!(v.frame_at(600.0, 100.0, 1000.0), 1250.0);
        assert_eq!(v.frame_at(0.0, 100.0, 1000.0), 1000.0, "clamped left");
        assert_eq!(v.frame_at(5000.0, 100.0, 1000.0), 1500.0, "clamped right");
        assert_eq!(v.frame_at(600.0, 100.0, 0.0), 1000.0);
    }
}

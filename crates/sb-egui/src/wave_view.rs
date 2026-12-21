//! The waveform's view (ADR-0014): which frames it shows. Presentation only; the core never sees
//! this state.

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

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

/// The zoom of the selected file. The visible range is not stored: it follows from the zoom and
/// the playback position each frame.
#[derive(Debug)]
pub(crate) struct WaveView {
    path: Option<PathBuf>,
    /// Frames across the waveform width; infinite shows the whole file whatever its length.
    span: f64,
}

impl Default for WaveView {
    fn default() -> Self {
        Self {
            path: None,
            span: f64::INFINITY,
        }
    }
}

impl WaveView {
    /// Resets to the whole file when `path` is not the file this view belongs to.
    pub(crate) fn follow_file(&mut self, path: &Path) {
        if self.path.as_deref() != Some(path) {
            *self = Self {
                path: Some(path.to_path_buf()),
                ..Self::default()
            };
        }
    }

    pub(crate) fn zoom(&mut self, zoom: Zoom, total: NonZeroU64, width: f32) {
        self.span = match zoom {
            Zoom::Whole => f64::INFINITY,
            Zoom::By(factor) => {
                let span = clamp_span(self.span, total, width) / factor;
                if span >= total.get() as f64 {
                    f64::INFINITY
                } else {
                    clamp_span(span, total, width)
                }
            }
        };
    }

    /// `position` is fractional: the drawn playhead moves between frames at deep zoom.
    pub(crate) fn visible(&self, position: f64, total: NonZeroU64, width: f32) -> Visible {
        follow(clamp_span(self.span, total, width), position, total)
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

/// The follow rule: centred on the playhead, clamped to the file, so near either end the view
/// stops and the playhead moves.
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

    fn total(n: u64) -> NonZeroU64 {
        NonZeroU64::new(n).unwrap()
    }

    fn zoomed(span: f64) -> WaveView {
        WaveView { path: None, span }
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
        let v = zoomed(1000.0).visible(50_000.0, total(100_000), WIDTH);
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
        let view = zoomed(1000.0);
        assert_eq!(view.visible(200.0, total(100_000), WIDTH).start, 0.0);
        assert_eq!(
            view.visible(99_900.0, total(100_000), WIDTH).start,
            99_000.0
        );
        assert_eq!(
            view.visible(100_000.0, total(100_000), WIDTH).start,
            99_000.0
        );
    }

    #[test]
    fn whole_file_span_never_moves() {
        let view = WaveView::default();
        for pos in [0, 30_000, 100_000] {
            assert_eq!(
                view.visible(pos as f64, total(100_000), WIDTH),
                Visible {
                    start: 0.0,
                    frames: 100_000.0
                }
            );
        }
    }

    #[test]
    fn zoom_stays_between_eight_px_per_frame_and_the_whole_file() {
        let n = total(1_000_000);
        let mut view = WaveView::default();
        view.zoom(Zoom::By(1e9), n, WIDTH);
        assert_eq!(view.visible(0.0, n, WIDTH).frames, 125.0);
        view.zoom(Zoom::By(1e-9), n, WIDTH);
        assert_eq!(
            view.span,
            f64::INFINITY,
            "zooming out past the file is whole"
        );
        view.zoom(Zoom::By(KEY_STEP), n, WIDTH);
        assert_eq!(view.visible(0.0, n, WIDTH).frames, 500_000.0);
        view.zoom(Zoom::Whole, n, WIDTH);
        assert_eq!(view.visible(0.0, n, WIDTH).frames, 1_000_000.0);
    }

    #[test]
    fn a_file_shorter_than_the_deepest_zoom_does_not_zoom() {
        let mut view = WaveView::default();
        view.zoom(Zoom::By(4.0), total(50), WIDTH);
        assert_eq!(view.visible(0.0, total(50), WIDTH).frames, 50.0);
    }

    #[test]
    fn zoom_keeps_a_centred_playhead_in_place() {
        let n = total(1_000_000);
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
    fn another_file_resets_the_zoom() {
        let mut view = WaveView::default();
        view.follow_file(Path::new("/a.wav"));
        view.zoom(Zoom::By(8.0), total(1000), WIDTH);
        view.follow_file(Path::new("/a.wav"));
        assert!(view.span.is_finite(), "same file keeps its zoom");
        view.follow_file(Path::new("/b.wav"));
        assert_eq!(view.span, f64::INFINITY);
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

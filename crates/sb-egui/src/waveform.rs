//! The waveform painter: min/max columns or a sample line, a playhead and a loading placeholder.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, pos2};
use sb_core::PeakBucket;

use crate::wave_view::{Source, Visible, draws_samples};

/// Sample dots are drawn from this spacing up; closer, they merge into a thick line.
const MIN_DOT_SPACING: f32 = 4.0;

/// One min/max pair per pixel column of `visible`, `None` where `source` has no frames. Each
/// column folds every bucket its frames touch, so narrow transients survive downsampling.
pub(crate) fn columns(
    source: Source<'_>,
    visible: Visible,
    columns: usize,
) -> Vec<Option<PeakBucket>> {
    let n = source.buckets.len();
    if n == 0 || columns == 0 {
        return Vec::new();
    }
    let per_column = visible.frames / columns as f64;
    let frames = source.frames as f64;
    let bucket = |frame: f64| frame * n as f64 / frames;
    (0..columns)
        .map(|c| {
            let from = visible.start + c as f64 * per_column - source.start as f64;
            let to = from + per_column;
            if to <= 0.0 || from >= frames {
                return None;
            }
            let first = (bucket(from.max(0.0)).floor() as usize).min(n - 1);
            let end = (bucket(to.min(frames)).ceil() as usize).clamp(first + 1, n);
            source.buckets[first..end]
                .iter()
                .copied()
                .reduce(|a, b| PeakBucket {
                    min: a.min.min(b.min),
                    max: a.max.max(b.max),
                })
        })
        .collect()
}

/// `(frame, sample)` for each frame of a per-frame `source` from one before `visible` to one
/// after it, so the line runs off both edges.
pub(crate) fn samples(source: Source<'_>, visible: Visible) -> Vec<(u64, f32)> {
    let first = (visible.start.floor() as u64)
        .saturating_sub(1)
        .max(source.start);
    let end = (visible.end().ceil() as u64 + 1).min(source.start + source.frames);
    (first..end)
        .map(|frame| {
            let b = source.buckets[(frame - source.start) as usize];
            (frame, (b.min + b.max) / 2.0)
        })
        .collect()
}

pub(crate) struct Colors {
    pub wave: Color32,
    pub playhead: Color32,
    pub background: Color32,
    pub text: Color32,
    pub font: FontId,
}

/// `picture` is `None` while no peaks are known; `playhead` is the x of the playback position.
pub(crate) fn paint(
    painter: &Painter,
    rect: Rect,
    picture: Option<(Source<'_>, Visible)>,
    playhead: Option<f32>,
    colors: &Colors,
) {
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    painter.rect_filled(rect, 2.0, colors.background);
    let mid = rect.center().y;
    let half = rect.height() / 2.0;
    let y = |v: f32| mid - v.clamp(-1.0, 1.0) * half;
    let stroke = Stroke::new(1.0, colors.wave);
    match picture {
        Some((source, visible)) if draws_samples(source, visible, rect.width()) => {
            let points: Vec<Pos2> = samples(source, visible)
                .into_iter()
                .map(|(frame, v)| {
                    pos2(
                        visible.x_of(frame as f64 + 0.5, rect.left(), rect.width()),
                        y(v),
                    )
                })
                .collect();
            let spacing = rect.width() / visible.frames as f32;
            if spacing >= MIN_DOT_SPACING {
                for p in &points {
                    painter.circle_filled(*p, 2.0, colors.wave);
                }
            }
            painter.line(points, stroke);
        }
        Some((source, visible)) => {
            let cols = columns(source, visible, rect.width().max(0.0) as usize);
            for (i, col) in cols.into_iter().enumerate() {
                let Some(col) = col else { continue };
                let x = rect.left() + i as f32 + 0.5;
                let top = y(col.max);
                let bottom = y(col.min).max(top + 1.0);
                painter.line_segment([pos2(x, top), pos2(x, bottom)], stroke);
            }
        }
        None => {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "loading waveform…",
                colors.font.clone(),
                colors.text,
            );
        }
    }
    if let Some(x) = playhead {
        let line = [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())];
        // A background-coloured halo keeps the playhead visible whatever the accent is.
        painter.line_segment(line, Stroke::new(4.0, colors.background));
        painter.line_segment(line, Stroke::new(1.5, colors.playhead));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(min: f32, max: f32) -> PeakBucket {
        PeakBucket { min, max }
    }

    fn whole(buckets: &[PeakBucket]) -> Source<'_> {
        Source {
            buckets,
            start: 0,
            frames: buckets.len() as u64,
        }
    }

    fn all(frames: f64) -> Visible {
        Visible { start: 0.0, frames }
    }

    fn some(buckets: Vec<PeakBucket>) -> Vec<Option<PeakBucket>> {
        buckets.into_iter().map(Some).collect()
    }

    #[test]
    fn downsampling_keeps_extremes() {
        let buckets = [b(-0.1, 0.1), b(-0.9, 0.2), b(-0.2, 0.8), b(0.0, 0.0)];
        assert_eq!(
            columns(whole(&buckets), all(4.0), 2),
            some(vec![b(-0.9, 0.2), b(-0.2, 0.8)])
        );
        assert_eq!(
            columns(whole(&buckets), all(4.0), 1),
            some(vec![b(-0.9, 0.8)])
        );
    }

    #[test]
    fn upsampling_repeats_buckets() {
        let buckets = [b(-0.5, 0.5), b(-0.1, 0.1)];
        assert_eq!(
            columns(whole(&buckets), all(2.0), 4),
            some(vec![b(-0.5, 0.5), b(-0.5, 0.5), b(-0.1, 0.1), b(-0.1, 0.1)])
        );
    }

    #[test]
    fn uneven_ratio_covers_every_bucket() {
        let buckets: Vec<_> = (0..7).map(|i| b(-(i as f32), i as f32)).collect();
        assert_eq!(
            columns(whole(&buckets), all(7.0), 3),
            some(vec![b(-2.0, 2.0), b(-4.0, 4.0), b(-6.0, 6.0)])
        );
    }

    #[test]
    fn a_zoomed_view_slices_the_source_and_leaves_gaps_outside_it() {
        let buckets: Vec<_> = (0..10).map(|i| b(0.0, i as f32)).collect();
        let source = Source {
            buckets: &buckets,
            start: 100,
            frames: 20,
        };
        let view = Visible {
            start: 96.0,
            frames: 8.0,
        };
        let maxima: Vec<_> = columns(source, view, 4)
            .into_iter()
            .map(|c| c.map(|c| c.max))
            .collect();
        assert_eq!(maxima, vec![None, None, Some(0.0), Some(1.0)]);
    }

    #[test]
    fn samples_run_one_frame_past_each_edge_within_the_source() {
        let buckets: Vec<_> = (0..10).map(|i| b(i as f32, i as f32)).collect();
        let source = Source {
            buckets: &buckets,
            start: 100,
            frames: 10,
        };
        let view = Visible {
            start: 102.5,
            frames: 3.0,
        };
        assert_eq!(
            samples(source, view),
            vec![
                (101, 1.0),
                (102, 2.0),
                (103, 3.0),
                (104, 4.0),
                (105, 5.0),
                (106, 6.0)
            ]
        );
        let edge = Visible {
            start: 100.0,
            frames: 10.0,
        };
        assert_eq!(samples(source, edge).len(), 10);
    }

    #[test]
    fn empty_inputs() {
        assert!(columns(whole(&[]), all(1.0), 10).is_empty());
        assert!(columns(whole(&[b(0.0, 0.0)]), all(1.0), 0).is_empty());
    }
}

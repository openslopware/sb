//! The waveform painter: min/max columns, a playhead and a loading placeholder.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, pos2};
use sb_core::PeakBucket;

/// Reduces `buckets` to `columns` min/max pairs, one per pixel column. Each column covers the
/// buckets whose span overlaps it, so narrow transients survive downsampling.
pub(crate) fn columns(buckets: &[PeakBucket], columns: usize) -> Vec<PeakBucket> {
    if buckets.is_empty() || columns == 0 {
        return Vec::new();
    }
    let n = buckets.len();
    (0..columns)
        .map(|c| {
            let start = c * n / columns;
            let end = ((c + 1) * n).div_ceil(columns).max(start + 1).min(n);
            buckets[start..end]
                .iter()
                .fold(None, |acc: Option<PeakBucket>, b| {
                    Some(match acc {
                        None => *b,
                        Some(a) => PeakBucket {
                            min: a.min.min(b.min),
                            max: a.max.max(b.max),
                        },
                    })
                })
                .unwrap_or_default()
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

pub(crate) fn paint(
    painter: &Painter,
    rect: Rect,
    peaks: Option<&[PeakBucket]>,
    progress: Option<f32>,
    colors: &Colors,
) {
    painter.rect_filled(rect, 2.0, colors.background);
    match peaks {
        Some(buckets) => {
            let mid = rect.center().y;
            let half = rect.height() / 2.0;
            let stroke = Stroke::new(1.0, colors.wave);
            for (i, col) in columns(buckets, rect.width().max(0.0) as usize)
                .into_iter()
                .enumerate()
            {
                let x = rect.left() + i as f32 + 0.5;
                let top = mid - col.max.clamp(-1.0, 1.0) * half;
                let bottom = (mid - col.min.clamp(-1.0, 1.0) * half).max(top + 1.0);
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
    if let Some(p) = progress {
        let x = rect.left() + p * rect.width();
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

    #[test]
    fn downsampling_keeps_extremes() {
        let buckets = [b(-0.1, 0.1), b(-0.9, 0.2), b(-0.2, 0.8), b(0.0, 0.0)];
        assert_eq!(columns(&buckets, 2), vec![b(-0.9, 0.2), b(-0.2, 0.8)]);
        assert_eq!(columns(&buckets, 1), vec![b(-0.9, 0.8)]);
    }

    #[test]
    fn upsampling_repeats_buckets() {
        let buckets = [b(-0.5, 0.5), b(-0.1, 0.1)];
        assert_eq!(
            columns(&buckets, 4),
            vec![b(-0.5, 0.5), b(-0.5, 0.5), b(-0.1, 0.1), b(-0.1, 0.1)]
        );
    }

    #[test]
    fn uneven_ratio_covers_every_bucket() {
        let buckets: Vec<_> = (0..7).map(|i| b(-(i as f32), i as f32)).collect();
        assert_eq!(
            columns(&buckets, 3),
            vec![b(-2.0, 2.0), b(-4.0, 4.0), b(-6.0, 6.0)]
        );
    }

    #[test]
    fn empty_inputs() {
        assert!(columns(&[], 10).is_empty());
        assert!(columns(&[b(0.0, 0.0)], 0).is_empty());
    }
}

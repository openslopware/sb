//! The waveform painter: min/max columns or a sample line, a playhead and a loading placeholder;
//! for a zoomed view also the minimap window and the visible range's times.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rangef, Rect, Stroke, StrokeKind, pos2};

use crate::detail::Picture;
use crate::format;
use crate::wave_view::Visible;

/// Sample dots are drawn from this spacing up; closer, they merge into a thick line.
const MIN_DOT_SPACING: f32 = 4.0;
/// The minimap window's narrowest width, so a deep zoom stays visible.
const MIN_WINDOW_WIDTH: f32 = 2.0;

pub(crate) struct Colors {
    pub wave: Color32,
    pub playhead: Color32,
    pub background: Color32,
    pub text: Color32,
    pub font: FontId,
    /// The minimap window's outline; its fill is a translucent shade of it.
    pub window: Color32,
}

/// `picture` is `None` while nothing is known to draw; `playhead` is the x of the playback
/// position.
pub(crate) fn paint(
    painter: &Painter,
    rect: Rect,
    picture: Option<(&Picture, Visible)>,
    playhead: Option<f32>,
    colors: &Colors,
) {
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    painter.rect_filled(rect, 2.0, colors.background);
    let mid = rect.center().y;
    let half = rect.height() / 2.0;
    let y = |v: f32| mid - v.clamp(-1.0, 1.0) * half;
    let stroke = Stroke::new(1.0, colors.wave);
    let Some((picture, visible)) = picture else {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "loading waveform…",
            colors.font.clone(),
            colors.text,
        );
        return paint_playhead(&painter, rect, playhead, colors);
    };
    for (i, col) in picture.columns.iter().enumerate() {
        let Some(col) = col else { continue };
        let x = rect.left() + picture.shift + i as f32 + 0.5;
        let top = y(col.max);
        let bottom = y(col.min).max(top + 1.0);
        painter.line_segment([pos2(x, top), pos2(x, bottom)], stroke);
    }
    if !picture.samples.is_empty() {
        let points: Vec<Pos2> = picture
            .samples
            .iter()
            .map(|&(frame, v)| {
                pos2(
                    visible.x_of(frame as f64 + 0.5, rect.left(), rect.width()),
                    y(v),
                )
            })
            .collect();
        if rect.width() / visible.frames as f32 >= MIN_DOT_SPACING {
            for p in &points {
                painter.circle_filled(*p, 2.0, colors.wave);
            }
        }
        painter.line(points, stroke);
    }
    paint_playhead(&painter, rect, playhead, colors);
}

fn paint_playhead(painter: &Painter, rect: Rect, playhead: Option<f32>, colors: &Colors) {
    if let Some(x) = playhead {
        let line = [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())];
        // A background-coloured halo keeps the playhead visible whatever the accent is.
        painter.line_segment(line, Stroke::new(4.0, colors.background));
        painter.line_segment(line, Stroke::new(1.5, colors.playhead));
    }
}

/// Where `visible` lies across a whole-file strip `[left, left + width]`: at least
/// [`MIN_WINDOW_WIDTH`] wide and inside the strip.
pub(crate) fn window(visible: Visible, total: f64, left: f32, width: f32) -> Rangef {
    let right = left + width;
    let x = |frame: f64| left + (frame / total * f64::from(width)) as f32;
    let (mut min, mut max) = (x(visible.start), x(visible.end()));
    if max - min < MIN_WINDOW_WIDTH {
        let centre = (min + max) / 2.0;
        min = centre - MIN_WINDOW_WIDTH / 2.0;
        max = centre + MIN_WINDOW_WIDTH / 2.0;
    }
    if min < left {
        max += left - min;
        min = left;
    }
    if max > right {
        min -= max - right;
        max = right;
    }
    Rangef::new(min.max(left), max)
}

pub(crate) fn paint_window(painter: &Painter, rect: Rect, x: Rangef, colors: &Colors) {
    let window = Rect::from_x_y_ranges(x, rect.y_range());
    painter.rect_filled(window, 0.0, colors.window.gamma_multiply(0.15));
    painter.rect_stroke(
        window,
        0.0,
        Stroke::new(1.0, colors.window),
        StrokeKind::Inside,
    );
}

/// The times of the first and last visible frame in the bottom corners of `rect`.
pub(crate) fn paint_range(
    painter: &Painter,
    rect: Rect,
    visible: Visible,
    rate: u32,
    colors: &Colors,
) {
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let font = FontId::monospace(colors.font.size * 0.85);
    let inset = rect.shrink(4.0);
    for (frame, corner, anchor) in [
        (visible.start, inset.left_bottom(), Align2::LEFT_BOTTOM),
        (visible.end(), inset.right_bottom(), Align2::RIGHT_BOTTOM),
    ] {
        let text = format::time(frame.round().max(0.0) as u64, rate);
        let galley = painter.layout_no_wrap(text, font.clone(), colors.text);
        let at = anchor.anchor_size(corner, galley.size());
        // The backing keeps the time legible over the wave.
        painter.rect_filled(at.expand(2.0), 2.0, colors.background);
        painter.galley(at.min, galley, colors.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOTAL: f64 = 100_000.0;
    const LEFT: f32 = 10.0;
    const WIDTH: f32 = 1000.0;

    fn of(start: f64, frames: f64) -> Rangef {
        window(Visible { start, frames }, TOTAL, LEFT, WIDTH)
    }

    #[test]
    fn the_window_covers_the_visible_share_of_the_strip() {
        assert_eq!(of(0.0, 25_000.0), Rangef::new(10.0, 260.0), "start");
        assert_eq!(of(50_000.0, 10_000.0), Rangef::new(510.0, 610.0), "middle");
        assert_eq!(of(75_000.0, 25_000.0), Rangef::new(760.0, 1010.0), "end");
    }

    #[test]
    fn a_deep_zoom_keeps_the_window_two_pixels_wide_around_its_place() {
        let x = of(50_000.0, 10.0);
        assert!((x.span() - 2.0).abs() < 1e-3, "{x:?}");
        assert!((x.center() - 510.05).abs() < 1e-3, "{x:?}");
    }

    #[test]
    fn a_narrow_window_at_either_end_stays_inside_the_strip() {
        assert_eq!(of(0.0, 10.0), Rangef::new(10.0, 12.0));
        assert_eq!(of(TOTAL - 10.0, 10.0), Rangef::new(1008.0, 1010.0));
    }

    #[test]
    fn a_window_past_the_file_is_clamped_to_the_strip() {
        assert_eq!(of(-5_000.0, 120_000.0), Rangef::new(10.0, 1010.0));
    }
}

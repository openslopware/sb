//! The waveform painter: min/max columns or a sample line, a playhead and a loading placeholder.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, pos2};

use crate::detail::Picture;
use crate::wave_view::Visible;

/// Sample dots are drawn from this spacing up; closer, they merge into a thick line.
const MIN_DOT_SPACING: f32 = 4.0;

pub(crate) struct Colors {
    pub wave: Color32,
    pub playhead: Color32,
    pub background: Color32,
    pub text: Color32,
    pub font: FontId,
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

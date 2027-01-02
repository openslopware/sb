//! The waveform painter: min/max columns, band envelopes or a sample line, a playhead and a
//! loading placeholder; for a zoomed view also the minimap window and the visible range's times.

use std::ops::Range;

use egui::{Align2, Color32, FontId, Painter, Pos2, Rangef, Rect, Stroke, StrokeKind, pos2};

use sb_core::analysis::FIT_TAU_BEATS;
use sb_core::{FittedGrid, Frame, PeakBucket, Region, TempoMap};

use crate::detail::Picture;
use crate::format;
use crate::spectrogram::SpectroPicture;
use crate::wave_view::Visible;

/// Sample dots are drawn from this spacing up; closer, they merge into a thick line.
const MIN_DOT_SPACING: f32 = 4.0;
/// The minimap window's narrowest width, so a deep zoom stays visible.
const MIN_WINDOW_WIDTH: f32 = 2.0;
/// Beat markers (ADR-0034): a bright green rather than the theme, the same on every flavour, so
/// the ticks read over both the wave and the spectrogram.
pub(crate) const BEAT_COLOR: Color32 = Color32::from_rgb(0x00, 0xe6, 0x50);
/// Low, mid and high band colours, from the Kurzgesagt palette rather than the theme, the same on
/// every flavour (ADR-0020).
const BAND_COLORS: [Color32; 3] = [
    Color32::from_rgb(0xed, 0x61, 0x09),
    Color32::from_rgb(0xb3, 0x24, 0xcc),
    Color32::from_rgb(0x13, 0xab, 0xf7),
];
/// Columns averaged on each side of a column, so the stacks follow sections rather than beats.
const SMOOTH_RADIUS: usize = 2;
/// Columns this far below a band's loudest count as silence and do not set its floor.
const SILENT_DB: f32 = -40.0;
/// The share of a band's sounding columns at or below its floor, drawn at zero height.
const FLOOR_QUANTILE: f32 = 0.05;

pub(crate) struct Colors {
    pub wave: Color32,
    pub playhead: Color32,
    pub background: Color32,
    pub text: Color32,
    pub font: FontId,
    /// The minimap window's outline; its fill is a translucent shade of it.
    pub window: Color32,
    /// Beat markers (ADR-0034).
    pub beat: Color32,
}

/// Low, mid and high heights of one column, each in `0..=1`.
pub(crate) type Stack = [f32; 3];

/// What a column shows.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Columns<'a> {
    /// Sample extremes against full scale.
    Extremes,
    /// One [`Stack`] per picture column, stacked outwards from the centre line, low innermost
    /// and mirrored; each band takes up to a third of the half-height (ADR-0020).
    Bands(&'a [Option<Stack>]),
}

/// `picture` is `None` while nothing is known to draw; `playhead` is the x of the playback
/// position.
pub(crate) fn paint(
    painter: &Painter,
    rect: Rect,
    picture: Option<(&Picture, Visible)>,
    columns: Columns,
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
    match columns {
        Columns::Extremes => {
            for (x, col) in placed(picture, rect) {
                let top = y(col.max);
                let bottom = y(col.min).max(top + 1.0);
                painter.line_segment([pos2(x, top), pos2(x, bottom)], stroke);
            }
        }
        Columns::Bands(stacks) => {
            let third = half / 3.0;
            for (i, stack) in stacks.iter().enumerate() {
                let Some(stack) = stack else { continue };
                let x = rect.left() + picture.shift + i as f32 + 0.5;
                let mut inner = 0.0;
                for (height, color) in stack.iter().zip(BAND_COLORS) {
                    let outer = inner + height * third;
                    if outer > inner {
                        let stroke = Stroke::new(1.0, color);
                        for side in [-1.0, 1.0] {
                            let span = [pos2(x, mid + side * inner), pos2(x, mid + side * outer)];
                            painter.line_segment(span, stroke);
                        }
                    }
                    inner = outer;
                }
            }
        }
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

/// The spectrogram mode (ADR-0021): `picture` is `None` while the transform runs.
pub(crate) fn paint_spectrogram(
    painter: &Painter,
    rect: Rect,
    picture: Option<&SpectroPicture>,
    playhead: Option<f32>,
    colors: &Colors,
) {
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    painter.rect_filled(rect, 2.0, colors.background);
    match picture {
        Some(picture) => picture.paint(&painter, rect),
        None => {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "analysing…",
                colors.font.clone(),
                colors.text,
            );
        }
    }
    paint_playhead(&painter, rect, playhead, colors);
}

/// The x of each known column's centre.
fn placed(picture: &Picture, rect: Rect) -> impl Iterator<Item = (f32, &PeakBucket)> {
    picture
        .columns
        .iter()
        .enumerate()
        .filter_map(move |(i, col)| {
            Some((rect.left() + picture.shift + i as f32 + 0.5, col.as_ref()?))
        })
}

/// The band stack of each column (ADR-0020). Each band is smoothed over [`SMOOTH_RADIUS`]
/// columns per side, then its level in decibels is mapped from its floor (the
/// [`FLOOR_QUANTILE`] of its sounding columns) to its loudest column onto `0..=1`, so a band
/// shows how it moves within the file, not its level against the other bands.
pub(crate) fn stacks(columns: &[Option<PeakBucket>]) -> Vec<Option<Stack>> {
    let bands: [fn(&PeakBucket) -> f32; 3] = [|c| c.low, |c| c.mid, |c| c.high];
    let heights = bands.map(|band| band_heights(&smoothed(columns, band)));
    columns
        .iter()
        .enumerate()
        .map(|(i, c)| c.map(|_| [heights[0][i], heights[1][i], heights[2][i]]))
        .collect()
}

/// RMS over the known columns within [`SMOOTH_RADIUS`]; `None` where the column is unknown.
fn smoothed(columns: &[Option<PeakBucket>], band: fn(&PeakBucket) -> f32) -> Vec<Option<f32>> {
    (0..columns.len())
        .map(|i| {
            columns[i]?;
            let near = &columns
                [i.saturating_sub(SMOOTH_RADIUS)..(i + SMOOTH_RADIUS + 1).min(columns.len())];
            let (sum, n) = near
                .iter()
                .flatten()
                .fold((0.0, 0), |(sum, n), c| (sum + band(c).powi(2), n + 1));
            Some((sum / n as f32).sqrt())
        })
        .collect()
}

fn band_heights(levels: &[Option<f32>]) -> Vec<f32> {
    let loudest = levels.iter().flatten().copied().fold(0.0, f32::max);
    if loudest <= 0.0 {
        return vec![0.0; levels.len()];
    }
    let db = |level: f32| 20.0 * (level / loudest).log10();
    let mut sounding: Vec<f32> = levels
        .iter()
        .flatten()
        .map(|&l| db(l))
        .filter(|&d| d > SILENT_DB)
        .collect();
    sounding.sort_by(f32::total_cmp);
    let floor = sounding[((sounding.len() - 1) as f32 * FLOOR_QUANTILE) as usize];
    let height = |l: f32| {
        // A band that never moves has its floor at its loudest; it then fills its third.
        if floor >= 0.0 {
            return if db(l) > SILENT_DB { 1.0 } else { 0.0 };
        }
        ((db(l) - floor) / -floor).clamp(0.0, 1.0)
    };
    levels.iter().map(|l| l.map_or(0.0, height)).collect()
}

fn paint_playhead(painter: &Painter, rect: Rect, playhead: Option<f32>, colors: &Colors) {
    if let Some(x) = playhead {
        let line = [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())];
        // A background-coloured halo keeps the playhead visible whatever the accent is.
        painter.line_segment(line, Stroke::new(4.0, colors.background));
        painter.line_segment(line, Stroke::new(1.5, colors.playhead));
    }
}

/// Where `visible` lies across a whole-file strip `[left, left + width]`: the part of the file
/// the view shows, at least [`MIN_WINDOW_WIDTH`] wide and inside the strip. A view past an end
/// marks only up to that end; one fully past an end collapses to a mark at it.
pub(crate) fn window(visible: Visible, total: f64, left: f32, width: f32) -> Rangef {
    let right = left + width;
    let x = |frame: f64| left + (frame / total * f64::from(width)) as f32;
    let (a, b) = (
        x(visible.start).clamp(left, right),
        x(visible.end()).clamp(left, right),
    );
    let (mut min, mut max) = (a.min(b), a.max(b));
    if max - min < MIN_WINDOW_WIDTH {
        let half = MIN_WINDOW_WIDTH / 2.0;
        let lo = left + half;
        let hi = (right - half).max(lo);
        let centre = ((min + max) / 2.0).clamp(lo, hi);
        min = centre - half;
        max = centre + half;
    }
    Rangef::new(min, max)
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

/// Shades the visible part of `region`.
pub(crate) fn paint_span(
    painter: &Painter,
    rect: Rect,
    visible: Visible,
    region: Region,
    strength: f32,
    colors: &Colors,
) {
    let x = |f: Frame| {
        visible
            .x_of(f.0 as f64, rect.left(), rect.width())
            .clamp(rect.left(), rect.right())
    };
    let span = Rect::from_x_y_ranges(x(region.start())..=x(region.end()), rect.y_range());
    painter.rect_filled(span, 0.0, colors.window.gamma_multiply(strength));
}

/// Markers are drawn only when at least this far apart on screen, in pixels.
const BEAT_MIN_SPACING: f64 = 6.0;

/// How many grid beats apart to draw at a beat spacing of `px_per_beat`: every beat, every
/// fourth (bars), then every 4 bars, 16 bars and so on — thinning by powers of four, each level
/// keeping ticks at least `BEAT_MIN_SPACING` apart, so markers thin out at wide zooms instead of
/// vanishing at a crowding cliff (ADR-0034, amendment 2026-12-26). 0 when nothing is drawable.
fn beat_stride(px_per_beat: f64) -> u32 {
    if !px_per_beat.is_finite() || px_per_beat <= 0.0 {
        return 0;
    }
    let mut stride = 1u32;
    while stride < u32::MAX / 4 && px_per_beat * f64::from(stride) < BEAT_MIN_SPACING {
        stride *= 4;
    }
    stride
}

/// Beat marker modes (ADR-0034 amendments): while the fit gate passed, `fitted` is the
/// top ruler's grid source, and grid mode also draws it as a ruler along the bottom
/// edge; offbeat shifts every grid by half a beat. The old grid-mode extrapolation
/// into below-floor spans was removed by ADR-0034's 2027-01-01 amendment.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BeatModes {
    /// Also draw the fitted global grid as the bottom ruler (the grid-mode toggle).
    pub grid: bool,
    /// In beats; 0.5 for the offbeat toggle.
    pub phase_shift: f64,
    /// The fitted global grid (ADR-0054) when its gate passed: the top ruler's grid
    /// source while it exists, and the bottom ruler while `grid` is set.
    pub fitted: Option<FittedGrid>,
}

/// One ruler tick: a grid beat to mark, thinned by its grid's own tempo. `deviation`
/// marks the disagreement overlay — a per-span primary that sits more than
/// [`FIT_TAU_BEATS`] off the fitted grid, drawn dimmed while the fit-derived grid is
/// the top ruler.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RulerTick {
    frame: u64,
    stride: u32,
    deviation: bool,
}

/// How much a deviation marker is dimmed against the grid ticks, so analyzer
/// ambiguity stays visible without dominating the fit-derived ruler.
const DEVIATION_DIM: f32 = 0.35;

/// The fitted grid's ticks over `range`, thinned per segment by the segment's own
/// tempo (powers of four, [`beat_stride`]); `px_per_frame` is the view's scale.
fn fitted_ticks(
    fit: &FittedGrid,
    range: Range<u64>,
    phase_shift: f64,
    px_per_frame: f64,
) -> Vec<RulerTick> {
    let mut ticks = Vec::new();
    fit.for_each_beat(range, phase_shift, |period, beat| {
        let stride = beat_stride(period * px_per_frame);
        if stride != 0 && beat.index % i64::from(stride) == 0 {
            ticks.push(RulerTick {
                frame: beat.frame,
                stride,
                deviation: false,
            });
        }
    });
    ticks
}

/// The per-span primary grid's ticks over `range`, each confident span thinned by
/// its own tempo (ADR-0034, amendment 2026-12-26); spans below the confidence floor
/// contribute nothing.
fn primary_ticks(
    map: &TempoMap,
    range: Range<u64>,
    rate: u32,
    phase_shift: f64,
    px_per_frame: f64,
) -> Vec<RulerTick> {
    let mut ticks = Vec::new();
    map.for_each_beat(
        range,
        rate,
        format::MIN_CONFIDENCE,
        phase_shift,
        |span, beat| {
            let stride = beat_stride(span.period_frames(rate) * px_per_frame);
            if stride != 0 && beat.index % i64::from(stride) == 0 {
                ticks.push(RulerTick {
                    frame: beat.frame,
                    stride,
                    deviation: false,
                });
            }
        },
    );
    ticks
}

/// Whether a per-span primary beat at `frame` sits more than [`FIT_TAU_BEATS`] from
/// the nearest fitted grid beat, in beats — the disagreement overlay's threshold.
/// Both grids carry `phase_shift`, as the displayed markers do.
fn primary_deviates(fit: &FittedGrid, frame: u64, phase_shift: f64) -> bool {
    let phase = f64::from(fit.phase_at(frame, phase_shift));
    phase.min(1.0 - phase) > FIT_TAU_BEATS
}

/// The top ruler's ticks (the consumption rule): while the fit gate passes (`fit`
/// given) the ruler draws the fit-derived grid — one steady consensus over the whole
/// track — and the per-span primaries are hidden except as dimmed deviation markers
/// where a primary sits more than [`FIT_TAU_BEATS`] off the fit, so analyzer ambiguity
/// stays visible without dominating. With no fit the per-span primary grid is the
/// fallback. Each grid is thinned by its own tempo.
fn top_ruler_ticks(
    map: &TempoMap,
    fit: Option<&FittedGrid>,
    range: Range<u64>,
    rate: u32,
    phase_shift: f64,
    px_per_frame: f64,
) -> Vec<RulerTick> {
    match fit {
        Some(fit) => {
            let mut ticks = fitted_ticks(fit, range.clone(), phase_shift, px_per_frame);
            ticks.extend(
                primary_ticks(map, range, rate, phase_shift, px_per_frame)
                    .into_iter()
                    .filter(|tick| primary_deviates(fit, tick.frame, phase_shift))
                    .map(|tick| RulerTick {
                        deviation: true,
                        ..tick
                    }),
            );
            ticks
        }
        None => primary_ticks(map, range, rate, phase_shift, px_per_frame),
    }
}

/// Beat markers (ADR-0034) with per-grid level of detail: each grid is thinned by its
/// own tempo — a ruler tick at every grid beat when they fit, then every fourth beat
/// (bars), every 4 bars, 16 bars and so on, by powers of four — so one section's
/// crowding never hides or over-densifies another's markers, and a section's markers
/// stay the same as the playhead moves through other sections. The top ruler's grid
/// source is the consumption rule: the fit-derived grid while the fit gate passed
/// (`modes.fitted`, ADR-0054), with the per-span primaries hidden except as dimmed
/// deviation markers beyond [`FIT_TAU_BEATS`]; the per-span primary grid when no fit
/// exists, where spans below the confidence floor contribute no markers. When
/// `modes.grid` is set and `modes.fitted` is given, the fitted global grid is also
/// drawn as a second ruler along the bottom edge (ADR-0034 amendment 2027-01-01).
/// `modes.phase_shift` moves every grid by that many beats (the offbeat toggle).
pub(crate) fn paint_beats(
    painter: &Painter,
    rect: Rect,
    visible: Visible,
    map: &TempoMap,
    rate: u32,
    modes: BeatModes,
    colors: &Colors,
) {
    let range = (visible.start.max(0.0) as u64)..(visible.end().max(0.0) as u64);
    let px_per_frame = f64::from(rect.width()) / visible.frames;
    for tick in top_ruler_ticks(
        map,
        modes.fitted.as_ref(),
        range,
        rate,
        modes.phase_shift,
        px_per_frame,
    ) {
        let x = visible.x_of(tick.frame as f64, rect.left(), rect.width());
        if !rect.x_range().contains(x) {
            continue;
        }
        // A ruler along the top: short ticks for beats, longer ones for bars and coarser.
        let depth = if tick.stride == 1 { 0.12 } else { 0.3 };
        let color = if tick.deviation {
            colors.beat.gamma_multiply(DEVIATION_DIM)
        } else {
            colors.beat
        };
        painter.line_segment(
            [
                pos2(x, rect.top()),
                pos2(x, rect.top() + rect.height() * depth),
            ],
            Stroke::new(1.0, color),
        );
    }
    if modes.grid
        && let Some(fit) = modes.fitted
    {
        paint_fitted_ruler(painter, rect, visible, &fit, modes.phase_shift, colors);
    }
}

/// The fitted global grid as a ruler along the bottom edge (ADR-0034 amendment
/// 2027-01-01, ADR-0054): one tempo for the whole track, thinned by the same
/// powers-of-four stride as the top ruler, ticks rising from the bottom edge.
/// Drawn only in grid mode and only when the fit gate passed for the track.
fn paint_fitted_ruler(
    painter: &Painter,
    rect: Rect,
    visible: Visible,
    fit: &FittedGrid,
    phase_shift: f64,
    colors: &Colors,
) {
    let range = (visible.start.max(0.0) as u64)..(visible.end().max(0.0) as u64);
    let px_per_frame = f64::from(rect.width()) / visible.frames;
    for tick in fitted_ticks(fit, range, phase_shift, px_per_frame) {
        let x = visible.x_of(tick.frame as f64, rect.left(), rect.width());
        if !rect.x_range().contains(x) {
            continue;
        }
        let depth = if tick.stride == 1 { 0.12 } else { 0.3 };
        painter.line_segment(
            [
                pos2(x, rect.bottom()),
                pos2(x, rect.bottom() - rect.height() * depth),
            ],
            Stroke::new(1.0, colors.beat),
        );
    }
}

/// Shades `region` lightly, with a line at each end in view.
pub(crate) fn paint_loop_points(
    painter: &Painter,
    rect: Rect,
    visible: Visible,
    region: Region,
    colors: &Colors,
) {
    paint_span(painter, rect, visible, region, 0.12, colors);
    for end in [region.start(), region.end()] {
        let x = visible.x_of(end.0 as f64, rect.left(), rect.width());
        if rect.x_range().contains(x) {
            painter.vline(x, rect.y_range(), Stroke::new(1.0, colors.window));
        }
    }
}

/// The times of the first and last visible frame in the bottom corners of `rect`, clamped to
/// the file: a view dragged past its ends pads with blank and labels the file's edges.
pub(crate) fn paint_range(
    painter: &Painter,
    rect: Rect,
    visible: Visible,
    total: f64,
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
        let text = format::time(frame.round().clamp(0.0, total) as u64, rate);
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
    use sb_core::{BeatPhase, TempoSpan};

    const TOTAL: f64 = 100_000.0;
    const LEFT: f32 = 10.0;
    const WIDTH: f32 = 1000.0;

    fn of(start: f64, frames: f64) -> Rangef {
        window(Visible { start, frames }, TOTAL, LEFT, WIDTH)
    }

    fn db(d: f32) -> f32 {
        10f32.powf(d / 20.0)
    }

    #[test]
    fn beat_markers_thin_out_by_powers_of_four_without_vanishing() {
        assert_eq!(beat_stride(10.0), 1, "every beat");
        assert_eq!(beat_stride(6.0), 1, "at the spacing floor");
        assert_eq!(beat_stride(5.9), 4, "bars only");
        assert_eq!(beat_stride(1.5), 4, "bars at their floor");
        assert_eq!(beat_stride(1.4), 16, "every 4 bars");
        assert_eq!(beat_stride(0.76), 16, "whole-file zoom of a 174 BPM map");
        assert_eq!(beat_stride(0.3), 64, "every 16 bars");
        assert_eq!(beat_stride(0.0), 0, "nothing drawable");
        assert_eq!(beat_stride(f64::NAN), 0);
    }

    /// One confident span at 112.5 BPM (a binary-exact 25600-frame beat at 48 kHz)
    /// whose primary grid starts `offset` frames into the span.
    fn span(offset: f32) -> TempoMap {
        TempoMap {
            spans: vec![TempoSpan {
                start: 0,
                bpm: 112.5,
                confidence: 1.0,
                beat: Some(BeatPhase {
                    offset,
                    confidence: 1.0,
                }),
                candidates: Vec::new(),
            }],
        }
    }

    /// A fitted grid of one 25600-frame beat starting at `origin_frame`.
    fn fit(origin_frame: f64) -> FittedGrid {
        FittedGrid {
            period_frames: 25_600.0,
            origin_frame,
            bpm: 112.5,
            coverage: 1.0,
            spread_beats: 0.0,
            min_quarter_coverage: 1.0,
            fit_ratio: 1.0,
            fit_trim: 0.0,
            fit_bpm: 112.5,
            segments: None,
        }
    }

    /// Four beats over the range, at a scale that keeps every beat drawable.
    const RANGE: Range<u64> = 0..102_400;
    const PX_PER_FRAME: f64 = 0.001;

    fn frames(ticks: &[RulerTick], deviation: bool) -> Vec<u64> {
        ticks
            .iter()
            .filter(|t| t.deviation == deviation)
            .map(|t| t.frame)
            .collect()
    }

    #[test]
    fn the_top_ruler_falls_back_to_the_per_span_primary_without_a_fit() {
        let ticks = top_ruler_ticks(&span(0.0), None, RANGE, 48_000, 0.0, PX_PER_FRAME);
        assert_eq!(frames(&ticks, false), [0, 25_600, 51_200, 76_800]);
        assert!(frames(&ticks, true).is_empty());
    }

    #[test]
    fn the_top_ruler_draws_the_fit_grid_while_the_gate_passes() {
        // The primary sits half a beat off the fit: the ruler follows the fit, and
        // the deviating primaries stay visible as dimmed markers.
        let fit = fit(0.0);
        let ticks = top_ruler_ticks(
            &span(12_800.0),
            Some(&fit),
            RANGE,
            48_000,
            0.0,
            PX_PER_FRAME,
        );
        assert_eq!(
            frames(&ticks, false),
            [0, 25_600, 51_200, 76_800],
            "the fit-derived grid is the ruler"
        );
        assert_eq!(
            frames(&ticks, true),
            [12_800, 38_400, 64_000, 89_600],
            "the deviating primaries stay visible"
        );
    }

    #[test]
    fn conforming_primaries_are_hidden_while_the_fit_is_the_ruler() {
        let fit = fit(0.0);
        let ticks = top_ruler_ticks(&span(0.0), Some(&fit), RANGE, 48_000, 0.0, PX_PER_FRAME);
        assert_eq!(ticks.len(), 4, "only the fit grid's ticks");
        assert!(frames(&ticks, true).is_empty());
        // The offbeat shift moves both grids together: a conforming primary stays hidden.
        let ticks = top_ruler_ticks(&span(0.0), Some(&fit), RANGE, 48_000, 0.5, PX_PER_FRAME);
        assert_eq!(frames(&ticks, false), [12_800, 38_400, 64_000, 89_600]);
        assert!(frames(&ticks, true).is_empty());
    }

    #[test]
    fn deviation_markers_start_beyond_the_fit_tolerance() {
        // Offsets binary-exact in f32: 3/64 beat (1200 frames, inside FIT_TAU_BEATS)
        // and 13/256 beat (1300 frames, beyond it) of the 25600-frame beat.
        let fit = fit(0.0);
        assert!(!primary_deviates(&fit, 1_200, 0.0), "inside the tolerance");
        assert!(primary_deviates(&fit, 1_300, 0.0), "beyond the tolerance");
        let ticks = top_ruler_ticks(&span(1_200.0), Some(&fit), RANGE, 48_000, 0.0, PX_PER_FRAME);
        assert!(
            frames(&ticks, true).is_empty(),
            "a primary within TAU stays hidden"
        );
        let ticks = top_ruler_ticks(&span(1_300.0), Some(&fit), RANGE, 48_000, 0.0, PX_PER_FRAME);
        assert_eq!(
            frames(&ticks, true),
            [1_300, 26_900, 52_500, 78_100],
            "a primary beyond TAU is marked"
        );
    }

    #[test]
    fn a_band_spans_from_its_floor_to_its_loudest_and_silence_is_not_its_floor() {
        let mut levels = vec![Some(db(-12.0)); 20];
        levels.extend([Some(1.0), Some(db(-6.0)), Some(db(-60.0)), None]);
        let h = band_heights(&levels);
        assert_eq!(h[0], 0.0, "the floor");
        assert_eq!(h[20], 1.0, "the loudest");
        assert!((h[21] - 0.5).abs() < 1e-4, "halfway in dB: {}", h[21]);
        assert_eq!(h[22], 0.0, "silence");
        assert_eq!(h[23], 0.0, "unknown");
    }

    #[test]
    fn a_steady_band_fills_its_third_and_a_silent_one_stays_empty() {
        assert_eq!(band_heights(&[Some(0.3); 4]), [1.0; 4]);
        assert_eq!(band_heights(&[Some(0.0); 4]), [0.0; 4]);
    }

    #[test]
    fn smoothing_reaches_two_columns_to_each_side() {
        let bucket = |low| PeakBucket {
            low,
            ..PeakBucket::default()
        };
        let mut columns = vec![Some(bucket(0.1)); 7];
        columns[3] = Some(bucket(0.9));
        columns[6] = None;
        let s = smoothed(&columns, |c| c.low);
        assert!((s[0].unwrap() - 0.1).abs() < 1e-6, "out of reach: {s:?}");
        assert!(s[1].unwrap() > 0.2 && s[5].unwrap() > 0.2, "{s:?}");
        assert_eq!(s[6], None);
        let stacks = stacks(&columns);
        assert_eq!(stacks.len(), 7);
        assert!(stacks[6].is_none());
        assert!(stacks.iter().flatten().any(|s| s[0] == 1.0), "{stacks:?}");
        assert_eq!(stacks[0].unwrap()[0], 0.0, "the floor");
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

    #[test]
    fn a_window_past_one_end_marks_only_up_to_that_end() {
        assert_eq!(
            of(-50_000.0, 100_000.0),
            Rangef::new(10.0, 510.0),
            "past the start"
        );
        assert_eq!(
            of(50_000.0, 100_000.0),
            Rangef::new(510.0, 1010.0),
            "past the end"
        );
    }

    #[test]
    fn a_window_fully_past_an_end_collapses_to_a_mark_at_it() {
        assert_eq!(
            of(-250_000.0, 100_000.0),
            Rangef::new(10.0, 12.0),
            "before the start"
        );
        assert_eq!(
            of(150_000.0, 100_000.0),
            Rangef::new(1008.0, 1010.0),
            "past the end"
        );
    }
}

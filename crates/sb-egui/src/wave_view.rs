//! The waveform's view (ADR-0014): which frames it shows, which peaks to draw them from, and when
//! to ask the core for finer ones. Presentation only; the core never sees this state.

use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};

use sb_core::{Frame, PeakBucket, Peaks, RangePeaks, Region};

/// Deepest zoom.
const MAX_PX_PER_FRAME: f64 = 8.0;
/// How much coarser than a pixel requested peaks may be before they are asked for again. Above
/// 1 because the requested region and bucket count are rounded to whole frames and buckets; at
/// exactly 1 a fresh request could fail its own check and be resent every frame.
const RESOLUTION_SLACK: f64 = 1.5;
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
    /// The last detail request sent, answered or not, so that it goes out once.
    requested: Option<RangeRequest>,
}

impl Default for WaveView {
    fn default() -> Self {
        Self {
            path: None,
            span: f64::INFINITY,
            requested: None,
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

    pub(crate) fn visible(&self, position: Frame, total: NonZeroU64, width: f32) -> Visible {
        follow(
            clamp_span(self.span, total, width),
            position.0 as f64,
            total,
        )
    }

    /// The `ShowRange` to send for `visible`, if any; remembered so it is sent once.
    pub(crate) fn request(
        &mut self,
        visible: Visible,
        width: f32,
        total: NonZeroU64,
        overview: Option<&Peaks>,
    ) -> Option<RangeRequest> {
        if !past_overview(visible, width, total, overview)
            || self
                .requested
                .is_some_and(|last| still_fits(last, visible, width, total))
        {
            return None;
        }
        let request = detail_for(visible, width, total);
        self.requested = Some(request);
        Some(request)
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

    fn centre(self) -> f64 {
        self.start + self.frames / 2.0
    }

    pub(crate) fn frames_per_px(self, width: f32) -> f64 {
        self.frames / f64::from(width.max(1.0))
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

    fn within(self, start: f64, end: f64) -> bool {
        start <= self.start && self.end() <= end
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

/// Peaks over `frames` frames from `start`, bucketed like [`Peaks`]: frame `start + k` lies in
/// bucket `floor(k * buckets.len() / frames)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Source<'a> {
    pub buckets: &'a [PeakBucket],
    pub start: u64,
    pub frames: u64,
}

impl<'a> Source<'a> {
    fn whole(peaks: &'a Peaks) -> Self {
        Self {
            buckets: &peaks.buckets,
            start: 0,
            frames: peaks.frames,
        }
    }

    fn range(range: &'a RangePeaks) -> Self {
        Self {
            buckets: &range.peaks.buckets,
            start: range.region.start().0,
            frames: range.peaks.frames,
        }
    }

    fn end(self) -> u64 {
        self.start + self.frames
    }

    fn bucket_frames(self) -> f64 {
        self.frames as f64 / self.buckets.len().max(1) as f64
    }

    /// Bucket `k` is frame `start + k`, its `min == max` the sample.
    pub(crate) fn per_frame(self) -> bool {
        self.buckets.len() as u64 == self.frames
    }
}

/// What to draw `visible` from: the overview while it is at least as fine as a pixel, then range
/// peaks that cover the view, else the overview stretched until they arrive.
pub(crate) fn source<'a>(
    overview: Option<&'a Peaks>,
    range: Option<&'a RangePeaks>,
    visible: Visible,
    width: f32,
) -> Option<Source<'a>> {
    let overview = overview.map(Source::whole);
    let coarse = overview.is_none_or(|o| o.bucket_frames() > visible.frames_per_px(width));
    let range = range
        .map(Source::range)
        .filter(|r| coarse && visible.within(r.start as f64, r.end() as f64));
    range.or(overview)
}

/// Samples as a line once a frame is wider than a pixel and the source has every frame.
pub(crate) fn draws_samples(source: Source<'_>, visible: Visible, width: f32) -> bool {
    visible.frames_per_px(width) < 1.0 && source.per_frame()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RangeRequest {
    pub region: Region,
    pub buckets: NonZeroUsize,
}

fn past_overview(
    visible: Visible,
    width: f32,
    total: NonZeroU64,
    overview: Option<&Peaks>,
) -> bool {
    let zoomed = visible.frames < total.get() as f64;
    zoomed
        && overview
            .map(Source::whole)
            .is_none_or(|o| o.bucket_frames() > visible.frames_per_px(width))
}

/// Three visible widths centred on the view, clamped to the file, at one bucket per pixel or one
/// per frame.
fn detail_for(visible: Visible, width: f32, total: NonZeroU64) -> RangeRequest {
    let total = total.get() as f64;
    let len = (3.0 * visible.frames).ceil().clamp(1.0, total);
    let start = (visible.centre() - len / 2.0)
        .clamp(0.0, total - len)
        .floor();
    let region = Region::new(Frame(start as u64), Frame((start + len) as u64))
        .expect("len >= 1 and start + len <= total");
    let per_px = (3.0 * f64::from(width)).round().max(1.0) as u64;
    let buckets = per_px.min(region.frames());
    RangeRequest {
        region,
        buckets: NonZeroUsize::new(buckets as usize).expect("both terms are at least 1"),
    }
}

/// Whether `last` still serves `visible`: it covers the view, the view's centre is inside its
/// middle third (or the third reaches a file end the region touches), and its buckets are no
/// coarser than a pixel.
fn still_fits(last: RangeRequest, visible: Visible, width: f32, total: NonZeroU64) -> bool {
    let (start, end) = (last.region.start().0, last.region.end().0);
    let third = last.region.frames() as f64 / 3.0;
    let lo = if start == 0 {
        0.0
    } else {
        start as f64 + third
    };
    let hi = if end == total.get() {
        end as f64
    } else {
        end as f64 - third
    };
    let centred = (lo..=hi).contains(&visible.centre());
    let bucket_frames = last.region.frames() as f64 / last.buckets.get() as f64;
    let sharp =
        bucket_frames <= 1.0 || bucket_frames <= visible.frames_per_px(width) * RESOLUTION_SLACK;
    visible.within(start as f64, end as f64) && centred && sharp
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const WIDTH: f32 = 1000.0;

    fn total(n: u64) -> NonZeroU64 {
        NonZeroU64::new(n).unwrap()
    }

    fn zoomed(span: f64) -> WaveView {
        WaveView {
            path: None,
            span,
            requested: None,
        }
    }

    fn peaks(buckets: usize, frames: u64) -> Peaks {
        Peaks {
            buckets: vec![PeakBucket::default(); buckets],
            frames,
        }
    }

    fn region(start: u64, end: u64) -> Region {
        Region::new(Frame(start), Frame(end)).unwrap()
    }

    #[test]
    fn follow_centres_the_playhead_in_the_middle() {
        let v = zoomed(1000.0).visible(Frame(50_000), total(100_000), WIDTH);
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
        assert_eq!(view.visible(Frame(200), total(100_000), WIDTH).start, 0.0);
        assert_eq!(
            view.visible(Frame(99_900), total(100_000), WIDTH).start,
            99_000.0
        );
        assert_eq!(
            view.visible(Frame(100_000), total(100_000), WIDTH).start,
            99_000.0
        );
    }

    #[test]
    fn whole_file_span_never_moves() {
        let view = WaveView::default();
        for pos in [0, 30_000, 100_000] {
            assert_eq!(
                view.visible(Frame(pos), total(100_000), WIDTH),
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
        assert_eq!(view.visible(Frame(0), n, WIDTH).frames, 125.0);
        view.zoom(Zoom::By(1e-9), n, WIDTH);
        assert_eq!(
            view.span,
            f64::INFINITY,
            "zooming out past the file is whole"
        );
        view.zoom(Zoom::By(KEY_STEP), n, WIDTH);
        assert_eq!(view.visible(Frame(0), n, WIDTH).frames, 500_000.0);
        view.zoom(Zoom::Whole, n, WIDTH);
        assert_eq!(view.visible(Frame(0), n, WIDTH).frames, 1_000_000.0);
    }

    #[test]
    fn a_file_shorter_than_the_deepest_zoom_does_not_zoom() {
        let mut view = WaveView::default();
        view.zoom(Zoom::By(4.0), total(50), WIDTH);
        assert_eq!(view.visible(Frame(0), total(50), WIDTH).frames, 50.0);
    }

    #[test]
    fn zoom_keeps_a_centred_playhead_in_place() {
        let n = total(1_000_000);
        let mut view = WaveView::default();
        view.zoom(Zoom::By(4.0), n, WIDTH);
        let before = view.visible(Frame(400_000), n, WIDTH);
        view.zoom(Zoom::By(3.0), n, WIDTH);
        let after = view.visible(Frame(400_000), n, WIDTH);
        assert_eq!(before.x_of(400_000.0, 0.0, WIDTH), WIDTH / 2.0);
        assert_eq!(after.x_of(400_000.0, 0.0, WIDTH), WIDTH / 2.0);
        assert!(after.frames < before.frames);
    }

    #[test]
    fn another_file_resets_the_zoom_and_the_last_request() {
        let mut view = WaveView::default();
        view.follow_file(Path::new("/a.wav"));
        view.zoom(Zoom::By(8.0), total(1000), WIDTH);
        view.requested = Some(detail_for(
            view.visible(Frame(0), total(1000), WIDTH),
            WIDTH,
            total(1000),
        ));
        view.follow_file(Path::new("/a.wav"));
        assert!(view.span.is_finite(), "same file keeps its zoom");
        view.follow_file(Path::new("/b.wav"));
        assert_eq!(view.span, f64::INFINITY);
        assert_eq!(view.requested, None);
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

    #[test]
    fn source_is_the_overview_while_it_is_as_fine_as_a_pixel() {
        let overview = peaks(1000, 100_000);
        let range = RangePeaks {
            region: region(0, 100_000),
            peaks: Arc::new(peaks(3000, 100_000)),
        };
        let at = |frames: f64| {
            source(
                Some(&overview),
                Some(&range),
                Visible { start: 0.0, frames },
                WIDTH,
            )
            .unwrap()
            .buckets
            .len()
        };
        assert_eq!(at(100_000.0), 1000, "100 frames per px, 100 per bucket");
        assert_eq!(at(99_000.0), 3000, "past the overview");
    }

    #[test]
    fn source_falls_back_to_the_overview_until_range_peaks_cover_the_view() {
        let overview = peaks(1000, 100_000);
        let range = RangePeaks {
            region: region(10_000, 13_000),
            peaks: Arc::new(peaks(3000, 3000)),
        };
        let pick = |start: f64| {
            source(
                Some(&overview),
                Some(&range),
                Visible {
                    start,
                    frames: 1000.0,
                },
                WIDTH,
            )
            .unwrap()
        };
        assert_eq!(pick(11_000.0).start, 10_000);
        assert_eq!(pick(12_500.0).start, 0, "view runs past the range");
        assert_eq!(
            source(
                None,
                Some(&range),
                Visible {
                    start: 11_000.0,
                    frames: 1000.0
                },
                WIDTH
            )
            .unwrap()
            .start,
            10_000
        );
        assert_eq!(
            source(
                None,
                None,
                Visible {
                    start: 0.0,
                    frames: 10.0
                },
                WIDTH
            ),
            None
        );
    }

    #[test]
    fn samples_are_drawn_below_one_frame_per_pixel_from_per_frame_peaks() {
        let per_frame = peaks(3000, 3000);
        let coarse = peaks(1000, 3000);
        let narrow = Visible {
            start: 0.0,
            frames: 500.0,
        };
        let wide = Visible {
            start: 0.0,
            frames: 2000.0,
        };
        assert!(draws_samples(Source::whole(&per_frame), narrow, WIDTH));
        assert!(!draws_samples(Source::whole(&per_frame), wide, WIDTH));
        assert!(!draws_samples(Source::whole(&coarse), narrow, WIDTH));
    }

    #[test]
    fn no_request_while_the_overview_is_fine_enough_or_the_whole_file_shows() {
        let overview = peaks(4096, 4_096_000);
        let n = total(4_096_000);
        let mut view = zoomed(1_000_000.0);
        let v = view.visible(Frame(0), n, WIDTH);
        assert_eq!(view.request(v, WIDTH, n, Some(&overview)), None);

        let coarse = peaks(512, 52_920);
        let mut whole = WaveView::default();
        let v = whole.visible(Frame(0), total(52_920), WIDTH);
        assert_eq!(whole.request(v, WIDTH, total(52_920), Some(&coarse)), None);
    }

    #[test]
    fn requests_three_widths_around_the_view_at_one_bucket_per_pixel() {
        let n = total(10_000_000);
        let mut view = zoomed(100_000.0);
        let v = view.visible(Frame(5_000_000), n, WIDTH);
        let req = view.request(v, WIDTH, n, Some(&peaks(4096, 10_000_000)));
        assert_eq!(
            req,
            Some(RangeRequest {
                region: region(4_850_000, 5_150_000),
                buckets: NonZeroUsize::new(3000).unwrap(),
            })
        );
    }

    #[test]
    fn requests_one_bucket_per_frame_at_sample_level_and_clamp_to_the_file() {
        let n = total(10_000_000);
        let mut view = zoomed(200.0);
        let v = view.visible(Frame(10), n, WIDTH);
        let req = view.request(v, WIDTH, n, None).unwrap();
        assert_eq!(req.region, region(0, 600));
        assert_eq!(req.buckets.get(), 600);
        let v = view.visible(Frame(10_000_000), n, WIDTH);
        let req = view.request(v, WIDTH, n, None).unwrap();
        assert_eq!(req.region, region(9_999_400, 10_000_000));
    }

    #[test]
    fn requests_again_only_when_the_view_leaves_the_middle_third() {
        let n = total(10_000_000);
        let mut view = zoomed(1000.0);
        let at = |view: &mut WaveView, pos: u64| {
            let v = view.visible(Frame(pos), n, WIDTH);
            view.request(v, WIDTH, n, None)
        };
        assert!(at(&mut view, 100_000).is_some());
        assert_eq!(at(&mut view, 100_000), None, "same view, no resend");
        assert_eq!(
            at(&mut view, 100_450),
            None,
            "centre still in the middle third"
        );
        let moved = at(&mut view, 100_600).expect("left the middle third");
        assert_eq!(moved.region, region(99_100, 102_100));
    }

    #[test]
    fn requests_again_when_zooming_in_needs_finer_buckets_or_out_needs_more_frames() {
        let n = total(10_000_000);
        let mut view = zoomed(100_000.0);
        let pos = Frame(5_000_000);
        let ask = |view: &mut WaveView| {
            let v = view.visible(pos, n, WIDTH);
            view.request(v, WIDTH, n, None)
        };
        assert!(ask(&mut view).is_some());
        view.zoom(Zoom::By(1.2), n, WIDTH);
        assert_eq!(ask(&mut view), None, "within the resolution slack");
        view.zoom(Zoom::By(KEY_STEP), n, WIDTH);
        assert!(ask(&mut view).is_some(), "finer buckets needed");
        view.zoom(Zoom::By(1.0 / 8.0), n, WIDTH);
        assert!(ask(&mut view).is_some(), "view outgrew the region");
    }

    #[test]
    fn a_fresh_request_satisfies_itself() {
        for width in [3.0, 97.0, 1000.0, 2561.0] {
            for n in [1, 7, 999, 52_920, 10_000_000] {
                let n = total(n);
                for span in [0.1, 1.0, 13.7, 999.0, 123_456.0] {
                    for pos in [0, 1, n.get() / 3, n.get() - 1, n.get()] {
                        let mut view = zoomed(span);
                        let v = view.visible(Frame(pos), n, width);
                        if view.request(v, width, n, None).is_some() {
                            assert_eq!(
                                view.request(v, width, n, None),
                                None,
                                "width {width} total {n} span {span} pos {pos}"
                            );
                        }
                    }
                }
            }
        }
    }
}

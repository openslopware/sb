//! What the waveform draws for a view (ADR-0015): the overview `Peaks`, a mid level built once
//! from the player's decoded audio, or that audio's samples themselves.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sb_core::{Frame, Pcm, PeakBucket, Peaks};

use crate::wave_view::Visible;

/// Frames per bucket of the mid level, and the zoom below which columns read samples directly.
pub(crate) const MID_FRAMES: u64 = 256;

/// Columns built from PCM carry no band data (ADR-0020): only the overview has it.
const EMPTY: PeakBucket = PeakBucket {
    min: f32::INFINITY,
    max: f32::NEG_INFINITY,
    low: 0.0,
    mid: 0.0,
    high: 0.0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Overview,
    /// The mid level, at least [`MID_FRAMES`] frames per column.
    Mid,
    /// Samples folded per column, fewer than [`MID_FRAMES`] frames each.
    Frames,
    /// Samples as a line, below one frame per column.
    Samples,
}

/// Everything the waveform can draw from for the current file.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Sources<'a> {
    pub overview: Option<&'a Peaks>,
    pub pcm: Option<&'a Pcm>,
    /// Present only once `pcm` is complete.
    pub mid: Option<Mid<'a>>,
}

/// The mid level as built so far: `buckets` cover frames `[0, frames)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mid<'a> {
    pub buckets: &'a [PeakBucket],
    pub frames: u64,
}

impl Sources<'_> {
    /// The finest level worth drawing at `frames_per_px`: the overview while it is as fine as a
    /// pixel; the mid level only once built, so while decoding wide views stay on the overview.
    pub(crate) fn level(&self, frames_per_px: f64) -> Level {
        let overview_fine = self
            .overview
            .is_some_and(|o| o.frames as f64 / o.buckets.len().max(1) as f64 <= frames_per_px);
        if overview_fine || self.pcm.is_none() {
            Level::Overview
        } else if frames_per_px >= MID_FRAMES as f64 {
            if self.mid.is_some_and(|m| m.frames > 0) {
                Level::Mid
            } else {
                Level::Overview
            }
        } else if frames_per_px < 1.0 {
            Level::Samples
        } else {
            Level::Frames
        }
    }
}

/// One frame's drawing of the waveform, kept across frames so its buffers are reused.
#[derive(Debug, Default)]
pub(crate) struct Picture {
    /// One min/max per pixel column; `None` where nothing is known or the sample line covers it.
    /// Column `k` always covers the same frames of the file at a given zoom, so scrolling moves
    /// the picture instead of re-binning it, which would alias high frequencies.
    pub columns: Vec<Option<PeakBucket>>,
    /// Where column 0 starts, in pixels from the view's left edge: in `(-1, 0]`.
    pub shift: f32,
    /// `(frame, mono sample)` for the sample line, one frame past each edge of the view.
    pub samples: Vec<(u64, f32)>,
}

impl Picture {
    pub(crate) fn is_empty(&self) -> bool {
        self.samples.is_empty() && self.columns.iter().all(Option::is_none)
    }

    /// Redraws `visible` across `width` columns from the best level in `sources`. A column the
    /// level cannot cover, such as one past the decoded frames, comes from the overview.
    pub(crate) fn draw(&mut self, sources: Sources<'_>, visible: Visible, width: usize) {
        self.columns.clear();
        self.samples.clear();
        self.shift = 0.0;
        if width == 0 {
            return;
        }
        let per_column = visible.frames / width as f64;
        let level = sources.level(per_column);
        let decoded = sources.pcm.map_or(0, Pcm::frames);
        if let (Level::Samples, Some(pcm)) = (level, sources.pcm) {
            read_samples(pcm, visible, &mut self.samples);
        }
        let first = (visible.start / per_column).floor();
        self.shift = (first - visible.start / per_column) as f32;
        let count = ((visible.end() / per_column).ceil() - first).max(0.0) as usize;
        for c in 0..count {
            let from = (first + c as f64) * per_column;
            let to = from + per_column;
            let (a, b) = frame_span(from, to);
            let covered = match (level, sources.mid) {
                (Level::Mid, Some(mid)) => mid.frames,
                _ => decoded,
            };
            let detail = match (level, sources.pcm, sources.mid) {
                _ if b > covered => None,
                (Level::Samples, ..) => {
                    self.columns.push(None);
                    continue;
                }
                (Level::Frames, Some(pcm), _) => Some(frames_column(pcm, a, b)),
                (Level::Mid, _, Some(mid)) => mid_column(mid.buckets, a, b),
                _ => None,
            };
            self.columns
                .push(detail.or_else(|| overview_column(sources.overview?, from, to)));
        }
    }
}

/// Mono min/max of each [`MID_FRAMES`] frames of `pcm`; the last bucket may cover fewer.
/// Appends the mono min/max of frames `[from, to)` to `out`, one bucket per `MID_FRAMES` frames
/// and a shorter one for a remainder. `from` must be a multiple of `MID_FRAMES`.
fn fold_mid(pcm: &Pcm, from: u64, to: u64, out: &mut Vec<PeakBucket>) {
    let ch = usize::from(pcm.channels());
    let scale = 1.0 / ch as f32;
    let mut bucket = EMPTY;
    let mut filled = 0;
    for slice in pcm.slices(Frame(from), Frame(to)) {
        for frame in slice.chunks_exact(ch) {
            include(&mut bucket, mono(frame, scale));
            filled += 1;
            if filled == MID_FRAMES {
                out.push(std::mem::replace(&mut bucket, EMPTY));
                filled = 0;
            }
        }
    }
    if filled > 0 {
        out.push(bucket);
    }
}

#[cfg(test)]
pub(crate) fn mid_level(pcm: &Pcm) -> Vec<PeakBucket> {
    let mut out = Vec::new();
    fold_mid(pcm, 0, pcm.frames(), &mut out);
    out
}

/// Frames folded per step between budget checks.
const MID_STEP: u64 = 256 * MID_FRAMES;

/// The mid level of the current file, grown from the decoded audio a time budget at a time, so
/// no frame stalls on a whole-file pass (about 40 ms in release and 600 ms in debug for 6 minutes
/// of stereo).
#[derive(Debug, Default)]
pub(crate) struct MidCache {
    path: PathBuf,
    buckets: Vec<PeakBucket>,
    frames: u64,
}

impl MidCache {
    /// Folds newly decoded frames for about `budget`, at least one step. Returns whether frames
    /// remain to be folded, so the caller can ask for another frame.
    pub(crate) fn update(&mut self, path: &Path, pcm: Option<&Pcm>, budget: Duration) -> bool {
        let Some(pcm) = pcm else {
            self.reset(path);
            return false;
        };
        // A shorter snapshot of the same path is a new decode of it.
        if self.path != path || pcm.frames() < self.frames {
            self.reset(path);
        }
        let target = if pcm.is_complete() {
            pcm.frames()
        } else {
            pcm.frames() / MID_FRAMES * MID_FRAMES
        };
        let started = Instant::now();
        while self.frames < target {
            let to = target.min(self.frames + MID_STEP);
            fold_mid(pcm, self.frames, to, &mut self.buckets);
            self.frames = to;
            if started.elapsed() >= budget {
                break;
            }
        }
        self.frames < target
    }

    pub(crate) fn level(&self) -> Option<Mid<'_>> {
        (self.frames > 0).then_some(Mid {
            buckets: &self.buckets,
            frames: self.frames,
        })
    }

    fn reset(&mut self, path: &Path) {
        if self.path != path {
            self.path = path.to_path_buf();
        }
        self.buckets.clear();
        self.frames = 0;
    }
}

fn mono(frame: &[f32], scale: f32) -> f32 {
    frame.iter().sum::<f32>() * scale
}

fn include(bucket: &mut PeakBucket, sample: f32) {
    bucket.min = bucket.min.min(sample);
    bucket.max = bucket.max.max(sample);
}

/// Buckets of one level combined: the extremes of all, and per band the root of the mean of
/// squares. `None` for no buckets.
fn combine(buckets: &[PeakBucket]) -> Option<PeakBucket> {
    let mut out = *buckets.first()?;
    let mut squares = [0.0f32; 3];
    for b in buckets {
        out.min = out.min.min(b.min);
        out.max = out.max.max(b.max);
        for (sum, band) in squares.iter_mut().zip([b.low, b.mid, b.high]) {
            *sum += band * band;
        }
    }
    let rms = |sum: f32| (sum / buckets.len() as f32).sqrt();
    (out.low, out.mid, out.high) = (rms(squares[0]), rms(squares[1]), rms(squares[2]));
    Some(out)
}

/// Whole frames `[a, b)` that a column `[from, to)` touches, at least one.
fn frame_span(from: f64, to: f64) -> (u64, u64) {
    let a = from.max(0.0).floor() as u64;
    let b = (to.max(0.0).ceil() as u64).max(a + 1);
    (a, b)
}

/// `b` must not exceed the decoded frames.
fn frames_column(pcm: &Pcm, a: u64, b: u64) -> PeakBucket {
    let ch = usize::from(pcm.channels());
    let scale = 1.0 / ch as f32;
    let mut bucket = EMPTY;
    for slice in pcm.slices(Frame(a), Frame(b)) {
        for frame in slice.chunks_exact(ch) {
            include(&mut bucket, mono(frame, scale));
        }
    }
    bucket
}

fn mid_column(mid: &[PeakBucket], a: u64, b: u64) -> Option<PeakBucket> {
    let first = (a / MID_FRAMES) as usize;
    let end = (b.div_ceil(MID_FRAMES) as usize).min(mid.len());
    combine(mid.get(first..end)?)
}

/// Folds every overview bucket the column touches, so narrow transients survive downsampling.
fn overview_column(peaks: &Peaks, from: f64, to: f64) -> Option<PeakBucket> {
    let n = peaks.buckets.len();
    let frames = peaks.frames as f64;
    if n == 0 || to <= 0.0 || from >= frames {
        return None;
    }
    let bucket = |frame: f64| frame * n as f64 / frames;
    let first = (bucket(from.max(0.0)).floor() as usize).min(n - 1);
    let end = (bucket(to.min(frames)).ceil() as usize).clamp(first + 1, n);
    combine(&peaks.buckets[first..end])
}

/// From one frame before `visible` to one after it, within the decoded frames, so the line runs
/// off both edges.
fn read_samples(pcm: &Pcm, visible: Visible, out: &mut Vec<(u64, f32)>) {
    let ch = usize::from(pcm.channels());
    let scale = 1.0 / ch as f32;
    let first = (visible.start.floor() as u64).saturating_sub(1);
    let end = visible.end().ceil() as u64 + 1;
    let frames = pcm
        .slices(Frame(first), Frame(end))
        .flat_map(|s| s.chunks_exact(ch));
    out.extend(
        (first..)
            .zip(frames)
            .map(|(f, frame)| (f, mono(frame, scale))),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
    use std::sync::Arc;

    fn b(min: f32, max: f32) -> PeakBucket {
        PeakBucket {
            min,
            max,
            ..PeakBucket::default()
        }
    }

    fn all(frames: f64) -> Visible {
        Visible { start: 0.0, frames }
    }

    fn some(buckets: Vec<PeakBucket>) -> Vec<Option<PeakBucket>> {
        buckets.into_iter().map(Some).collect()
    }

    fn overview(buckets: Vec<PeakBucket>, frames: u64) -> Peaks {
        Peaks { buckets, frames }
    }

    fn drawn(sources: Sources<'_>, visible: Visible, width: usize) -> Picture {
        let mut p = Picture::default();
        p.draw(sources, visible, width);
        p
    }

    fn only(peaks: &Peaks) -> Sources<'_> {
        Sources {
            overview: Some(peaks),
            ..Sources::default()
        }
    }

    /// `channels`-channel audio in chunks of `chunk` frames, `sample(frame, channel)`.
    fn pcm(
        frames: u64,
        channels: u16,
        chunk: usize,
        complete: bool,
        sample: impl Fn(u64, u16) -> f32,
    ) -> Pcm {
        let samples: Vec<f32> = (0..frames)
            .flat_map(|f| (0..channels).map(move |c| (f, c)))
            .map(|(f, c)| sample(f, c))
            .collect();
        let chunks: Vec<Arc<[f32]>> = samples
            .chunks(chunk * usize::from(channels))
            .map(Arc::from)
            .collect();
        Pcm::new(
            NonZeroU32::new(44_100).unwrap(),
            NonZeroU16::new(channels).unwrap(),
            NonZeroUsize::new(chunk).unwrap(),
            chunks,
            complete,
        )
    }

    /// Stereo with irregular, exactly representable values on both channels.
    fn stereo(frames: u64, chunk: usize, complete: bool) -> Pcm {
        pcm(frames, 2, chunk, complete, |f, c| {
            if c == 0 {
                ((f * 37) % 101) as f32 / 128.0 - 0.4
            } else {
                -(((f * 13) % 29) as f32) / 32.0
            }
        })
    }

    /// The same mixdown, written out frame by frame.
    fn brute_mid(pcm: &Pcm) -> Vec<PeakBucket> {
        let samples: Vec<f32> = pcm
            .slices(Frame(0), Frame(pcm.frames()))
            .flatten()
            .copied()
            .collect();
        let ch = usize::from(pcm.channels());
        let mono: Vec<f32> = samples
            .chunks_exact(ch)
            .map(|f| f.iter().sum::<f32>() * (1.0 / ch as f32))
            .collect();
        mono.chunks(MID_FRAMES as usize)
            .map(|c| {
                c.iter().fold(EMPTY, |mut acc, &v| {
                    include(&mut acc, v);
                    acc
                })
            })
            .collect()
    }

    #[test]
    fn the_mid_level_folds_each_256_frames_and_keeps_a_short_last_bucket() {
        let ramp = pcm(600, 1, 600, true, |f, _| f as f32 / 1024.0);
        assert_eq!(
            mid_level(&ramp),
            vec![
                b(0.0, 255.0 / 1024.0),
                b(256.0 / 1024.0, 511.0 / 1024.0),
                b(512.0 / 1024.0, 599.0 / 1024.0)
            ]
        );
    }

    #[test]
    fn the_mid_level_is_the_mean_of_the_channels_and_ignores_chunking() {
        let whole = stereo(5000, 5000, true);
        let expected = brute_mid(&whole);
        assert_eq!(expected.len(), 20);
        assert_eq!(mid_level(&whole), expected);
        for chunk in [1, 100, 255, 256, 257, 1000] {
            assert_eq!(mid_level(&stereo(5000, chunk, true)), expected, "{chunk}");
        }
        assert!(mid_level(&pcm(0, 2, 1, true, |_, _| 0.0)).is_empty());
    }

    #[test]
    fn level_follows_the_zoom_and_what_is_available() {
        let peaks = overview(vec![PeakBucket::default(); 100], 100_000);
        let audio = stereo(10, 10, true);
        let mid = [PeakBucket::default()];
        let full = Sources {
            overview: Some(&peaks),
            pcm: Some(&audio),
            mid: Some(Mid {
                buckets: &mid,
                frames: 10,
            }),
        };
        assert_eq!(full.level(1000.0), Level::Overview, "one bucket per px");
        assert_eq!(full.level(999.0), Level::Mid);
        assert_eq!(full.level(256.0), Level::Mid);
        assert_eq!(full.level(255.9), Level::Frames);
        assert_eq!(full.level(1.0), Level::Frames);
        assert_eq!(full.level(0.99), Level::Samples);

        let decoding = Sources { mid: None, ..full };
        assert_eq!(decoding.level(500.0), Level::Overview);
        assert_eq!(decoding.level(100.0), Level::Frames);

        let failed = Sources { pcm: None, ..full };
        assert_eq!(failed.level(0.5), Level::Overview);

        let no_overview = Sources {
            overview: None,
            ..full
        };
        assert_eq!(no_overview.level(1e6), Level::Mid);
    }

    #[test]
    fn frame_columns_agree_with_the_mid_level_they_refine() {
        let audio = stereo(4096, 300, true);
        let mid = mid_level(&audio);
        let sources = Sources {
            overview: None,
            pcm: Some(&audio),
            mid: Some(Mid {
                buckets: &mid,
                frames: 4096,
            }),
        };
        let fine = drawn(sources, all(4096.0), 32);
        let coarse = drawn(sources, all(4096.0), 16);
        let folded: Vec<_> = fine
            .columns
            .chunks(2)
            .map(|p| combine(&[p[0].unwrap(), p[1].unwrap()]).unwrap())
            .collect();
        assert_eq!(coarse.columns, some(mid));
        assert_eq!(coarse.columns, some(folded));
    }

    #[test]
    fn while_decoding_the_decoded_part_is_detail_and_the_rest_overview() {
        let peaks = overview(vec![b(-0.9, 0.9); 4], 4000);
        let audio = pcm(1000, 1, 64, false, |_, _| 0.25);
        let sources = Sources {
            overview: Some(&peaks),
            pcm: Some(&audio),
            mid: None,
        };
        let p = drawn(sources, all(4000.0), 40);
        assert_eq!(p.columns[..10], some(vec![b(0.25, 0.25); 10])[..]);
        assert_eq!(p.columns[10..], some(vec![b(-0.9, 0.9); 30])[..]);
    }

    #[test]
    fn overview_downsampling_takes_the_root_mean_square_of_each_band() {
        let loud = PeakBucket {
            min: -0.9,
            max: 0.9,
            low: 0.4,
            mid: 0.1,
            high: 0.0,
        };
        let quiet = PeakBucket {
            min: -0.5,
            max: 0.2,
            low: 0.3,
            mid: 0.1,
            high: 0.2,
        };
        let peaks = overview(vec![loud, quiet], 2);
        let c = drawn(only(&peaks), all(2.0), 1).columns[0].unwrap();
        assert_eq!((c.min, c.max), (-0.9, 0.9));
        let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
        assert!(close(c.low, 0.125f32.sqrt()), "{c:?}");
        assert!(close(c.mid, 0.1), "{c:?}");
        assert!(close(c.high, 0.02f32.sqrt()), "{c:?}");
    }

    #[test]
    fn without_audio_the_overview_is_stretched() {
        let peaks = overview(vec![b(-0.5, 0.5), b(-0.1, 0.1)], 2);
        assert_eq!(
            drawn(only(&peaks), all(2.0), 4).columns,
            some(vec![b(-0.5, 0.5), b(-0.5, 0.5), b(-0.1, 0.1), b(-0.1, 0.1)])
        );
        assert!(drawn(Sources::default(), all(2.0), 4).is_empty());
    }

    #[test]
    fn overview_downsampling_keeps_extremes() {
        let peaks = overview(
            vec![b(-0.1, 0.1), b(-0.9, 0.2), b(-0.2, 0.8), b(0.0, 0.0)],
            4,
        );
        assert_eq!(
            drawn(only(&peaks), all(4.0), 2).columns,
            some(vec![b(-0.9, 0.2), b(-0.2, 0.8)])
        );
        assert_eq!(
            drawn(only(&peaks), all(4.0), 1).columns,
            some(vec![b(-0.9, 0.8)])
        );
        let uneven = overview((0..7).map(|i| b(-(i as f32), i as f32)).collect(), 7);
        assert_eq!(
            drawn(only(&uneven), all(7.0), 3).columns,
            some(vec![b(-2.0, 2.0), b(-4.0, 4.0), b(-6.0, 6.0)])
        );
    }

    #[test]
    fn overview_columns_past_the_file_are_empty() {
        let peaks = overview((0..10).map(|i| b(0.0, i as f32)).collect(), 10);
        let maxima: Vec<_> = drawn(
            only(&peaks),
            Visible {
                start: 6.0,
                frames: 8.0,
            },
            4,
        )
        .columns
        .into_iter()
        .map(|c| c.map(|c| c.max))
        .collect();
        assert_eq!(maxima, vec![Some(7.0), Some(9.0), None, None]);
        assert!(
            drawn(only(&overview(vec![], 0)), all(1.0), 10).is_empty(),
            "empty overview"
        );
        assert!(drawn(only(&peaks), all(1.0), 0).columns.is_empty());
    }

    #[test]
    fn scrolling_moves_the_columns_without_rebinning_them() {
        let audio = stereo(20_000, 1000, true);
        let sources = Sources {
            overview: None,
            pcm: Some(&audio),
            mid: None,
        };
        let at = |start: f64| {
            drawn(
                sources,
                Visible {
                    start,
                    frames: 1000.0,
                },
                100,
            )
        };
        let base = at(5000.0);
        assert_eq!((base.shift, base.columns.len()), (0.0, 100));
        for (start, shift) in [(5002.5, -0.25), (5007.5, -0.75), (5012.5, -0.25)] {
            let moved = at(start);
            assert_eq!(moved.shift, shift, "{start}");
            assert_eq!(moved.columns.len(), 101, "{start}");
            let skipped = usize::from(start >= 5010.0);
            assert_eq!(
                moved.columns[..100 - skipped],
                base.columns[skipped..],
                "{start}: same frames per column"
            );
        }
    }

    #[test]
    fn samples_run_one_frame_past_each_edge_within_the_decoded_frames() {
        let audio = pcm(108, 2, 3, false, |f, c| f as f32 + f32::from(c));
        let sources = Sources {
            overview: None,
            pcm: Some(&audio),
            mid: None,
        };
        let view = Visible {
            start: 102.5,
            frames: 3.0,
        };
        let p = drawn(sources, view, 10);
        assert_eq!(
            p.samples,
            [101, 102, 103, 104, 105, 106]
                .map(|f| (f, f as f32 + 0.5))
                .to_vec()
        );
        assert!(
            p.columns.iter().all(Option::is_none),
            "the line covers every column"
        );

        let edge = Visible {
            start: 100.0,
            frames: 10.0,
        };
        let p = drawn(sources, edge, 20);
        assert_eq!(p.samples.first().unwrap().0, 99);
        assert_eq!(p.samples.last().unwrap().0, 107, "decoded so far");
    }

    fn grown(cache: &mut MidCache, path: &Path, pcm: &Pcm) -> (Vec<PeakBucket>, u64) {
        assert!(!cache.update(path, Some(pcm), Duration::MAX));
        cache
            .level()
            .map_or((Vec::new(), 0), |m| (m.buckets.to_vec(), m.frames))
    }

    #[test]
    fn the_mid_level_grows_with_the_decoded_audio_in_whole_buckets() {
        let mut cache = MidCache::default();
        let a = Path::new("/a.flac");
        let full = stereo(1000, 100, true);
        let expected = mid_level(&full);

        assert_eq!(grown(&mut cache, a, &stereo(200, 100, false)), (vec![], 0));
        let (buckets, frames) = grown(&mut cache, a, &stereo(600, 100, false));
        assert_eq!((&buckets[..], frames), (&expected[..2], 512));
        assert_eq!(
            grown(&mut cache, a, &full),
            (expected, 1000),
            "short last bucket"
        );
    }

    #[test]
    fn the_mid_level_restarts_for_another_file_a_new_decode_or_no_audio() {
        let mut cache = MidCache::default();
        let (a, b) = (Path::new("/a.flac"), Path::new("/b.flac"));
        let long = stereo(1000, 100, true);
        grown(&mut cache, a, &long);

        let other = pcm(600, 1, 100, false, |_, _| 0.5);
        assert_eq!(
            grown(&mut cache, b, &other),
            (mid_level(&other)[..2].to_vec(), 512)
        );
        let again = pcm(300, 1, 100, false, |_, _| -0.5);
        assert_eq!(grown(&mut cache, b, &again).1, 256, "shorter: a new decode");
        assert!(!cache.update(b, None, Duration::MAX));
        assert_eq!(cache.level(), None);
    }

    #[test]
    fn a_spent_budget_leaves_the_rest_for_later_frames() {
        let mut cache = MidCache::default();
        let a = Path::new("/a.flac");
        let audio = stereo(3 * MID_STEP + 10, 4096, true);
        let mut frames = Vec::new();
        while cache.update(a, Some(&audio), Duration::ZERO) {
            frames.push(cache.level().unwrap().frames);
        }
        assert_eq!(
            frames,
            [MID_STEP, 2 * MID_STEP, 3 * MID_STEP],
            "one step per call"
        );
        assert_eq!(cache.level().unwrap().buckets, mid_level(&audio));
    }

    #[test]
    fn wide_zoom_draws_the_folded_part_from_the_mid_level_and_the_rest_from_the_overview() {
        let peaks = overview(vec![b(-0.9, 0.9); 4], 4096);
        let audio = pcm(4096, 1, 64, false, |_, _| 0.25);
        let mid = mid_level(&audio);
        let sources = Sources {
            overview: Some(&peaks),
            pcm: Some(&audio),
            mid: Some(Mid {
                buckets: &mid[..4],
                frames: 1024,
            }),
        };
        let p = drawn(sources, all(4096.0), 8);
        assert_eq!(p.columns[..2], some(vec![b(0.25, 0.25); 2])[..]);
        assert_eq!(p.columns[2..], some(vec![b(-0.9, 0.9); 6])[..]);
    }
}

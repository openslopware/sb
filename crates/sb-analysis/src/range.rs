//! Range peaks (ADR-0014): one region of a file decoded and reduced to min/max buckets, outside
//! the facet planner, policy and cache.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;

use sb_core::{
    AudioProps, AudioSpec, BlockSink, CancelToken, DecodeError, Frame, PeakBucket, Peaks,
    RangePeaks, Region,
};

use crate::plan::guarded;
use crate::registry::Registry;

/// One `Analysis::request_range`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RangeRequest {
    pub path: PathBuf,
    pub region: Region,
    pub buckets: NonZeroUsize,
}

/// Decodes the region with the first decoder that accepts the file, falling back on failure.
/// `None` when cancelled, when every decoder failed, or when the region lies past the end of the
/// file.
pub(crate) fn run(
    request: &RangeRequest,
    registry: &Registry,
    cancel: &CancelToken,
) -> Option<RangePeaks> {
    let path = request.path.display();
    for entry in registry.decoders() {
        if !entry.decoder.can_decode(&request.path) {
            continue;
        }
        if cancel.is_cancelled() {
            return None;
        }
        let mut sink = RangeSink::Starting(request.region, request.buckets);
        let decoded = guarded(|| {
            entry.decoder.decode(
                &request.path,
                &[AudioSpec::MONO],
                Some(request.region),
                &mut sink,
                cancel,
            )
        })
        .unwrap_or_else(|message| Err(DecodeError::Failed(message)));
        let outcome = match decoded {
            Ok(_) => sink.finish(request.region.start()),
            Err(_) if cancel.is_cancelled() => return None,
            Err(error) => Err(error.to_string()),
        };
        match outcome {
            Ok(Some(range)) => return Some(range),
            Ok(None) => {
                log::debug!("range {:?} lies past the end of {path}", request.region);
                return None;
            }
            Err(error) => log::warn!(
                "decoder {} failed on range {:?} of {path}: {error}",
                entry.info.id,
                request.region
            ),
        }
    }
    log::warn!("no range peaks for {:?} of {path}", request.region);
    None
}

/// Streams into a [`Reducer`] when the decoder announces the file length, else collects.
enum RangeSink {
    Starting(Region, NonZeroUsize),
    Streaming(Reducer),
    Collecting(Vec<f32>, NonZeroUsize),
    PastEnd,
}

impl RangeSink {
    /// The peaks and the region they cover, clamped to the file; `None` for no frames.
    fn finish(self, start: Frame) -> Result<Option<RangePeaks>, String> {
        let peaks = match self {
            RangeSink::Starting(..) | RangeSink::PastEnd => return Ok(None),
            RangeSink::Streaming(reducer) => reducer.finish()?,
            RangeSink::Collecting(samples, buckets) => {
                let Some(mut reducer) = Reducer::new(samples.len() as u64, buckets) else {
                    return Ok(None);
                };
                reducer.push(&samples);
                reducer.finish()?
            }
        };
        let region = Region::new(start, Frame(start.0 + peaks.frames))
            .expect("a reduced region has at least one frame");
        Ok(Some(RangePeaks {
            region,
            peaks: Arc::new(peaks),
        }))
    }
}

impl BlockSink for RangeSink {
    fn begin(&mut self, props: &AudioProps) {
        let RangeSink::Starting(region, buckets) = *self else {
            return;
        };
        *self = match props.frames {
            Some(total) => {
                let frames = region.end().0.min(total).saturating_sub(region.start().0);
                Reducer::new(frames, buckets).map_or(RangeSink::PastEnd, RangeSink::Streaming)
            }
            None => RangeSink::Collecting(Vec::new(), buckets),
        };
    }

    fn block(&mut self, _spec: usize, data: &[f32]) {
        match self {
            RangeSink::Streaming(reducer) => reducer.push(data),
            RangeSink::Collecting(samples, _) => samples.extend_from_slice(data),
            RangeSink::Starting(..) | RangeSink::PastEnd => {}
        }
    }
}

/// Reduces a mono stream of known length to `min(buckets, frames)` buckets by the [`Peaks`] rule:
/// frame `k` lands in bucket `floor(k * len / frames)`.
pub(crate) struct Reducer {
    frames: u64,
    buckets: Vec<PeakBucket>,
    seen: u64,
    bucket: usize,
    /// First frame of `bucket + 1`.
    next_start: u64,
}

impl Reducer {
    /// `None` for zero frames.
    pub fn new(frames: u64, buckets: NonZeroUsize) -> Option<Self> {
        if frames == 0 {
            return None;
        }
        let len = (buckets.get() as u64).min(frames) as usize;
        let empty = PeakBucket {
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
        };
        let mut reducer = Reducer {
            frames,
            buckets: vec![empty; len],
            seen: 0,
            bucket: 0,
            next_start: 0,
        };
        reducer.next_start = reducer.start_of(1);
        Some(reducer)
    }

    /// `ceil(b * frames / len)`: the smallest `k` with `floor(k * len / frames) >= b`.
    fn start_of(&self, bucket: usize) -> u64 {
        let len = self.buckets.len() as u128;
        (bucket as u128 * u128::from(self.frames)).div_ceil(len) as u64
    }

    pub fn push(&mut self, samples: &[f32]) {
        for &sample in samples {
            if self.seen < self.frames {
                while self.seen >= self.next_start {
                    self.bucket += 1;
                    self.next_start = self.start_of(self.bucket + 1);
                }
                let bucket = &mut self.buckets[self.bucket];
                bucket.min = bucket.min.min(sample);
                bucket.max = bucket.max.max(sample);
            }
            self.seen += 1;
        }
    }

    /// Fails unless exactly the announced number of frames arrived, which would leave buckets
    /// empty or drop frames.
    pub fn finish(self) -> Result<Peaks, String> {
        if self.seen != self.frames {
            return Err(format!(
                "delivered {} frames, the file length implies {}",
                self.seen, self.frames
            ));
        }
        Ok(Peaks {
            buckets: self.buckets,
            frames: self.frames,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Straight from the `Peaks` definition.
    fn reference(samples: &[f32], buckets: usize) -> Vec<PeakBucket> {
        let frames = samples.len();
        let len = buckets.min(frames);
        let mut out: Vec<Option<PeakBucket>> = vec![None; len];
        for (k, &s) in samples.iter().enumerate() {
            let b = k * len / frames;
            let bucket = out[b].get_or_insert(PeakBucket { min: s, max: s });
            bucket.min = bucket.min.min(s);
            bucket.max = bucket.max.max(s);
        }
        out.into_iter()
            .map(|b| b.expect("no bucket is empty"))
            .collect()
    }

    fn samples(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|k| ((k * 7919) % 2001) as f32 / 1000.0 - 1.0)
            .collect()
    }

    #[test]
    fn matches_the_bucket_definition_for_any_split_into_blocks() {
        for frames in [1, 2, 3, 7, 100, 1_000, 1_023] {
            for buckets in [1, 2, 3, 10, 99, 1_000, 5_000] {
                let input = samples(frames);
                for block in [1, 5, 64, frames] {
                    let mut reducer =
                        Reducer::new(frames as u64, NonZeroUsize::new(buckets).unwrap()).unwrap();
                    input.chunks(block).for_each(|c| reducer.push(c));
                    let peaks = reducer.finish().unwrap();
                    assert_eq!(peaks.frames, frames as u64);
                    assert_eq!(
                        peaks.buckets,
                        reference(&input, buckets),
                        "{frames} frames, {buckets} buckets, blocks of {block}"
                    );
                }
            }
        }
    }

    #[test]
    fn as_many_buckets_as_frames_gives_the_samples() {
        let input = samples(50);
        let mut reducer = Reducer::new(50, NonZeroUsize::new(80).unwrap()).unwrap();
        reducer.push(&input);
        let peaks = reducer.finish().unwrap();
        let expected: Vec<_> = input
            .iter()
            .map(|&s| PeakBucket { min: s, max: s })
            .collect();
        assert_eq!(peaks.buckets, expected);
    }

    #[test]
    fn a_frame_count_other_than_announced_fails() {
        let mut short = Reducer::new(10, NonZeroUsize::MIN).unwrap();
        short.push(&[0.0; 9]);
        assert!(short.finish().is_err());
        let mut long = Reducer::new(10, NonZeroUsize::MIN).unwrap();
        long.push(&[0.0; 11]);
        assert!(long.finish().is_err());
    }

    #[test]
    fn zero_frames_has_no_reducer() {
        assert!(Reducer::new(0, NonZeroUsize::MIN).is_none());
    }
}

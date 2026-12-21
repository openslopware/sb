//! Decoded audio shared read-only by the player (ADR-0015).

use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
use std::sync::Arc;

use crate::timeline::Frame;

/// An immutable snapshot of one file's decoded audio: interleaved `f32` at the file's own rate,
/// so its frames are the file's frames. Cloning is one reference count; the samples are shared
/// with the player, not copied.
///
/// Samples sit in chunks of `chunk_frames` frames each; only the last chunk may be shorter.
#[derive(Clone)]
pub struct Pcm {
    rate: NonZeroU32,
    channels: NonZeroU16,
    chunk_frames: NonZeroUsize,
    frames: u64,
    complete: bool,
    chunks: Arc<[Arc<[f32]>]>,
}

impl Pcm {
    /// # Panics
    ///
    /// If a chunk other than the last does not hold exactly `chunk_frames` frames, or the last
    /// holds more or a partial frame.
    pub fn new(
        rate: NonZeroU32,
        channels: NonZeroU16,
        chunk_frames: NonZeroUsize,
        chunks: impl Into<Arc<[Arc<[f32]>]>>,
        complete: bool,
    ) -> Self {
        let chunks = chunks.into();
        let full = chunk_frames.get() * usize::from(channels.get());
        if let Some((last, rest)) = chunks.split_last() {
            assert!(
                rest.iter().all(|c| c.len() == full),
                "every chunk but the last holds chunk_frames frames"
            );
            assert!(
                last.len() <= full && last.len() % usize::from(channels.get()) == 0,
                "the last chunk holds whole frames, at most chunk_frames"
            );
        }
        let samples: usize = chunks.iter().map(|c| c.len()).sum();
        Self {
            rate,
            channels,
            chunk_frames,
            frames: (samples / usize::from(channels.get())) as u64,
            complete,
            chunks,
        }
    }

    /// One chunk holding all of `samples` (interleaved), for fakes and tests.
    pub fn from_interleaved(
        rate: NonZeroU32,
        channels: NonZeroU16,
        samples: Vec<f32>,
        complete: bool,
    ) -> Self {
        let frames = samples.len() / usize::from(channels.get());
        let chunk_frames = NonZeroUsize::new(frames).unwrap_or(NonZeroUsize::MIN);
        Self::new(
            rate,
            channels,
            chunk_frames,
            vec![Arc::<[f32]>::from(samples)],
            complete,
        )
    }

    pub fn rate(&self) -> u32 {
        self.rate.get()
    }

    pub fn channels(&self) -> u16 {
        self.channels.get()
    }

    /// Frames decoded so far; the file's length once [`is_complete`](Self::is_complete).
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// The interleaved samples of frames `[from, to)`, clamped to the decoded frames, as
    /// consecutive slices in frame order.
    pub fn slices(&self, from: Frame, to: Frame) -> impl Iterator<Item = &[f32]> {
        let ch = usize::from(self.channels.get());
        let per_chunk = self.chunk_frames.get() as u64;
        let to = to.0.min(self.frames);
        let from = from.0.min(to);
        let (first, last) = (from / per_chunk, to.div_ceil(per_chunk));
        self.chunks[first as usize..last as usize]
            .iter()
            .zip(first..)
            .map(move |(chunk, index)| {
                let base = index * per_chunk;
                let start = from.saturating_sub(base) as usize * ch;
                let end = ((to - base).min(per_chunk) as usize * ch).min(chunk.len());
                &chunk[start..end]
            })
            .filter(|s| !s.is_empty())
    }
}

/// Snapshots are equal when they share the same chunk list and report the same state, which is
/// what an unchanged player hands out tick after tick.
impl PartialEq for Pcm {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.chunks, &other.chunks)
            && self.frames == other.frames
            && self.complete == other.complete
            && self.rate == other.rate
            && self.channels == other.channels
    }
}

impl std::fmt::Debug for Pcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pcm")
            .field("rate", &self.rate)
            .field("channels", &self.channels)
            .field("frames", &self.frames)
            .field("complete", &self.complete)
            .field("chunks", &self.chunks.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nz32(n: u32) -> NonZeroU32 {
        NonZeroU32::new(n).unwrap()
    }

    fn nz16(n: u16) -> NonZeroU16 {
        NonZeroU16::new(n).unwrap()
    }

    /// Stereo, sample value = 10 * frame + channel, in chunks of 4 frames.
    fn ramp(frames: usize) -> Pcm {
        let samples: Vec<f32> = (0..frames)
            .flat_map(|f| [10.0 * f as f32, 10.0 * f as f32 + 1.0])
            .collect();
        let chunks: Vec<Arc<[f32]>> = samples.chunks(8).map(Arc::from).collect();
        Pcm::new(
            nz32(48_000),
            nz16(2),
            NonZeroUsize::new(4).unwrap(),
            chunks,
            true,
        )
    }

    fn read(pcm: &Pcm, from: u64, to: u64) -> Vec<f32> {
        pcm.slices(Frame(from), Frame(to))
            .flatten()
            .copied()
            .collect()
    }

    #[test]
    fn slices_cover_exactly_the_range_across_chunks() {
        let pcm = ramp(10);
        assert_eq!(pcm.frames(), 10);
        for from in 0..=10 {
            for to in from..=12 {
                let expected: Vec<f32> = (from..to.min(10))
                    .flat_map(|f| [10.0 * f as f32, 10.0 * f as f32 + 1.0])
                    .collect();
                assert_eq!(read(&pcm, from, to), expected, "[{from}, {to})");
            }
        }
    }

    #[test]
    fn slices_yield_nothing_for_empty_or_out_of_range_requests() {
        let pcm = ramp(10);
        assert_eq!(pcm.slices(Frame(7), Frame(3)).count(), 0);
        assert_eq!(pcm.slices(Frame(20), Frame(30)).count(), 0);
        assert_eq!(pcm.slices(Frame(4), Frame(8)).count(), 1);
    }

    #[test]
    fn an_empty_snapshot_has_no_frames() {
        let pcm = Pcm::from_interleaved(nz32(44_100), nz16(1), Vec::new(), false);
        assert_eq!(pcm.frames(), 0);
        assert_eq!(pcm.slices(Frame(0), Frame(10)).count(), 0);
    }

    #[test]
    fn clones_are_equal_and_fresh_snapshots_are_not() {
        let pcm = ramp(10);
        assert_eq!(pcm.clone(), pcm);
        assert_ne!(ramp(10), pcm);
    }

    #[test]
    #[should_panic(expected = "every chunk but the last")]
    fn a_short_inner_chunk_is_rejected() {
        let chunks: Vec<Arc<[f32]>> = vec![Arc::from(vec![0.0; 2]), Arc::from(vec![0.0; 8])];
        Pcm::new(
            nz32(48_000),
            nz16(2),
            NonZeroUsize::new(4).unwrap(),
            chunks,
            false,
        );
    }
}

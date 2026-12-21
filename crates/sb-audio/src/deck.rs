//! The state shared by every thread that touches the current file: decoded samples, the feed
//! cursor into them, the loop region and the playhead read model.
//!
//! Writers, all under the one `Mutex<Deck>`:
//! - the decoder's streaming thread appends samples and pumps;
//! - the output's `appsrc` thread pumps on `need-data` and applies flush targets on `seek-data`;
//! - the worker resets the deck per load, sets the loop region, flush targets and format;
//! - the caller writes the playhead (`load`, `seek`, `stop`) so `position()` is right at once.

use std::collections::VecDeque;
use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gstreamer as gst;
use gstreamer_app as gst_app;
use sb_core::{Frame, Pcm, Region};

use crate::time::frames_to_ns;
use crate::worker::Msg;

/// Spans kept for mapping output frames back to source frames. Only the last few hundred
/// milliseconds of output are ever asked about; this bounds memory for tiny loop regions.
const MAX_SPANS: usize = 4_096;

pub(crate) fn lock(deck: &Mutex<Deck>) -> MutexGuard<'_, Deck> {
    deck.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `position()` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Playhead {
    /// Nothing loaded, or the load failed.
    Unloaded,
    /// Known without asking GStreamer: a seek target, the rewind of `load` or `stop`, the end.
    Exact(Frame),
    /// Ask the output pipeline, then map its output frame through the feed's spans.
    Rolling,
}

/// Frames per frozen chunk of decoded audio: 0.37 s at 44.1 kHz, so a snapshot taken while
/// decoding copies at most 128 KiB of stereo tail.
const CHUNK_FRAMES: usize = 16_384;

/// The decoded file, interleaved `f32` at the source rate and channel count, in append-only
/// chunks (ADR-0015). Full chunks are frozen and shared with [`Pcm`] snapshots; only the tail
/// chunk grows.
#[derive(Default)]
pub(crate) struct Decoded {
    pub rate: u32,
    /// 0 until the decoder's first buffer.
    pub channels: u16,
    full: Vec<Arc<[f32]>>,
    tail: Vec<f32>,
    /// The decoder reached the end; `frames()` is the file length.
    complete: bool,
    /// The last snapshot handed out, until the audio changes.
    snapshot: Option<Pcm>,
}

impl Decoded {
    pub fn frames(&self) -> u64 {
        match self.channels {
            0 => 0,
            ch => ((self.full.len() * CHUNK_FRAMES) + self.tail.len() / usize::from(ch)) as u64,
        }
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn finish(&mut self) {
        self.complete = true;
        self.snapshot = None;
    }

    fn extend(&mut self, samples: impl Iterator<Item = f32>) {
        let chunk = CHUNK_FRAMES * usize::from(self.channels);
        let mut added = false;
        for sample in samples {
            if self.tail.capacity() == 0 {
                self.tail.reserve_exact(chunk);
            }
            self.tail.push(sample);
            added = true;
            if self.tail.len() == chunk {
                self.full.push(Arc::from(std::mem::take(&mut self.tail)));
            }
        }
        if added {
            self.snapshot = None;
        }
    }

    /// The interleaved samples of frames `[from, to)`, which must have been decoded.
    fn slices(&self, from: u64, to: u64) -> impl Iterator<Item = &[f32]> {
        let ch = usize::from(self.channels);
        let (from, to) = (from as usize, to as usize);
        let tail_index = self.full.len();
        (from / CHUNK_FRAMES..to.div_ceil(CHUNK_FRAMES)).map(move |index| {
            let chunk: &[f32] = if index == tail_index {
                &self.tail
            } else {
                &self.full[index]
            };
            let base = index * CHUNK_FRAMES;
            let start = from.saturating_sub(base) * ch;
            let end = (to - base).min(CHUNK_FRAMES) * ch;
            &chunk[start..end]
        })
    }

    /// `None` until the first decoded frame, unless decoding completed with none.
    pub fn snapshot(&mut self) -> Option<Pcm> {
        if self.snapshot.is_none() {
            let rate = NonZeroU32::new(self.rate)?;
            let channels = NonZeroU16::new(self.channels)?;
            if self.frames() == 0 && !self.complete {
                return None;
            }
            let mut chunks = self.full.clone();
            if !self.tail.is_empty() {
                chunks.push(Arc::from(self.tail.as_slice()));
            }
            let chunk_frames = NonZeroUsize::new(CHUNK_FRAMES).expect("non-zero");
            self.snapshot = Some(Pcm::new(
                rate,
                channels,
                chunk_frames,
                chunks,
                self.complete,
            ));
        }
        self.snapshot.clone()
    }
}

/// Output frame `out` plays source frame `src`, and onwards contiguously until the next span.
#[derive(Clone, Copy, Debug)]
struct Span {
    out: u64,
    src: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FeedState {
    Running,
    /// Reached the end with no loop region; nothing more is pushed until a loop region or a
    /// flush restarts the feed. `out_end` is the output frame after the last one pushed.
    Tail {
        out_end: u64,
    },
}

/// The cursor that turns decoded samples into the output stream. Output frames count from 0
/// at every flush and only ever increase; source frames jump at loop wraps.
#[derive(Debug)]
pub(crate) struct Feed {
    cursor: u64,
    out: u64,
    spans: VecDeque<Span>,
    pub state: FeedState,
}

impl Feed {
    pub fn at(src: u64) -> Self {
        Self {
            cursor: src,
            out: 0,
            spans: VecDeque::from([Span { out: 0, src }]),
            state: FeedState::Running,
        }
    }

    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    pub fn tail_end(&self) -> Option<u64> {
        match self.state {
            FeedState::Tail { out_end } => Some(out_end),
            FeedState::Running => None,
        }
    }

    fn jump(&mut self, src: u64) {
        self.cursor = src;
        if self.spans.len() == MAX_SPANS {
            self.spans.pop_front();
        }
        self.spans.push_back(Span { out: self.out, src });
    }

    /// The source frame playing at output frame `out` (clamped to what was pushed).
    fn source_frame(&self, out: u64) -> u64 {
        let out = out.min(self.out);
        let span = self
            .spans
            .iter()
            .rev()
            .find(|s| s.out <= out)
            .or(self.spans.front())
            .copied()
            .unwrap_or(Span { out: 0, src: 0 });
        span.src + out.saturating_sub(span.out)
    }
}

enum Step {
    Push(u64),
    Wrap(u64),
    End,
    Wait,
}

pub(crate) struct Deck {
    /// The load this deck describes; stale decoder threads compare against it.
    pub generation: u64,
    pub pcm: Decoded,
    pub loop_region: Option<Region>,
    pub feed: Feed,
    /// Where the next output flush restarts the feed; taken by `appsrc`'s `seek-data`.
    pub flush_target: Option<u64>,
    /// `appsrc` asked for data since the output last started. Pushing before that can lose
    /// buffers to the start-up flush.
    pub live: bool,
    /// Output kept queued in `appsrc` ahead of the sink: the delay before a loop change is heard,
    /// on top of the device buffer.
    lead_bytes: u64,
    block_frames: u64,
    pub playhead: Playhead,
    /// The command sequence number of the caller's last playhead write.
    pub playhead_seq: u64,
    notify: Sender<Msg>,
}

impl Deck {
    pub fn new(notify: Sender<Msg>) -> Self {
        Self {
            generation: 0,
            pcm: Decoded::default(),
            loop_region: None,
            feed: Feed::at(0),
            flush_target: None,
            live: false,
            lead_bytes: 0,
            block_frames: 0,
            playhead: Playhead::Unloaded,
            playhead_seq: 0,
            notify,
        }
    }

    pub fn reset(&mut self, generation: u64) {
        self.generation = generation;
        self.pcm = Decoded::default();
        self.loop_region = None;
        self.feed = Feed::at(0);
        self.flush_target = None;
        self.live = false;
    }

    /// The worker writes the playhead only when the caller has written nothing newer than the
    /// commands the worker has processed.
    pub fn set_playhead_if_current(&mut self, processed_seq: u64, playhead: Playhead) {
        if self.playhead_seq <= processed_seq {
            self.playhead = playhead;
        }
    }

    /// Appends one decoded buffer. The first buffer fixes the format; later format changes
    /// are dropped (a sample file does not change format mid-stream).
    pub fn append(&mut self, rate: u32, channels: u16, samples: impl Iterator<Item = f32>) {
        if self.pcm.channels == 0 {
            self.pcm.rate = rate;
            self.pcm.channels = channels;
            // 20 ms ahead, pushed in 10 ms blocks.
            self.block_frames = u64::from(rate / 100).max(64);
            self.lead_bytes = 2 * self.block_frames * u64::from(channels) * 4;
        } else if (rate, channels) != (self.pcm.rate, self.pcm.channels) {
            log::warn!("format changed mid-stream ({rate} Hz, {channels} ch); dropping the buffer");
            return;
        }
        self.pcm.extend(samples);
    }

    pub fn lead_bytes(&self) -> u64 {
        self.lead_bytes
    }

    /// The length used for clamping: exact once decoded, otherwise the decoder's estimate.
    pub fn length(&self, estimate: Option<u64>) -> Option<u64> {
        if self.pcm.complete {
            Some(self.pcm.frames())
        } else {
            estimate
        }
    }

    pub fn source_frame(&self, out: u64) -> u64 {
        self.feed.source_frame(out)
    }

    /// Called from `seek-data`, while `appsrc` is flushing and its streaming thread is stopped.
    pub fn apply_flush(&mut self) {
        if let Some(target) = self.flush_target.take() {
            self.feed = Feed::at(target);
        }
    }

    /// Tops up `appsrc` to the lead. Pushes in cursor order because every caller holds the
    /// deck lock across the push; a refused push (flushing, stopped) leaves the cursor alone.
    pub fn pump(&mut self, src: &gst_app::AppSrc) {
        if self.pcm.channels == 0 {
            return;
        }
        while self.feed.state == FeedState::Running && src.current_level_bytes() < self.lead_bytes {
            match self.next_step() {
                Step::Push(frames) => {
                    if !self.push(src, frames) {
                        return;
                    }
                }
                Step::Wrap(to) => self.feed.jump(to),
                Step::End => {
                    self.feed.state = FeedState::Tail {
                        out_end: self.feed.out,
                    };
                    let _ = self.notify.send(Msg::Tail);
                }
                Step::Wait => return,
            }
        }
    }

    fn next_step(&self) -> Step {
        let available = self.pcm.frames();
        let end_of_file = self.pcm.complete.then_some(available);
        let cursor = self.feed.cursor;
        let limit = match self.loop_region {
            // A cursor past the region (a seek beyond it) plays to the end of the file first.
            Some(r) if cursor <= r.end().0 => {
                Some(end_of_file.map_or(r.end().0, |n| n.min(r.end().0)))
            }
            _ => end_of_file,
        };
        if let Some(limit) = limit
            && cursor >= limit
        {
            return match self.loop_region {
                Some(r) if end_of_file.is_none_or(|n| r.start().0 < n) => Step::Wrap(r.start().0),
                _ => Step::End,
            };
        }
        let upto = limit.unwrap_or(u64::MAX).min(available);
        if upto <= cursor {
            Step::Wait
        } else {
            Step::Push((upto - cursor).min(self.block_frames))
        }
    }

    fn push(&mut self, src: &gst_app::AppSrc, frames: u64) -> bool {
        let ch = usize::from(self.pcm.channels);
        let mut bytes = Vec::with_capacity(frames as usize * ch * 4);
        let cursor = self.feed.cursor;
        for sample in self.pcm.slices(cursor, cursor + frames).flatten() {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut buffer = gst::Buffer::from_mut_slice(bytes);
        {
            let buffer = buffer.get_mut().expect("a fresh buffer is writable");
            let out = self.feed.out;
            let pts = frames_to_ns(out, self.pcm.rate);
            buffer.set_pts(gst::ClockTime::from_nseconds(pts));
            buffer.set_duration(gst::ClockTime::from_nseconds(
                frames_to_ns(out + frames, self.pcm.rate) - pts,
            ));
            buffer.set_offset(out);
            buffer.set_offset_end(out + frames);
        }
        if src.push_buffer(buffer).is_err() {
            return false;
        }
        self.feed.cursor += frames;
        self.feed.out += frames;
        true
    }
}

//! The state shared by every thread that touches the current file: decoded samples, the feed
//! cursor into them, the loop region, the hold loop, the vinyl scrub and the playhead read
//! model.
//!
//! Writers, all under the one `Mutex<Deck>`:
//! - the decoder's streaming thread appends samples and pumps;
//! - the output engine pumps (PipeWire's process callback, the fake engine's render thread)
//!   and applies flush targets when it reports a flush;
//! - the worker resets the deck per load, sets the loop region, flush targets, format and the
//!   manual rate (ADR-0040);
//! - the caller writes the playhead (`load`, `seek`, `stop`) so `position()` is right at once.

use std::collections::VecDeque;
use std::num::{NonZeroU16, NonZeroU32, NonZeroUsize};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sb_core::vinyl::{Extent, Vinyl, interpolate};
use sb_core::{Frame, Pcm, Region, ScrubFeel};

use crate::output::BlockOutput;
use crate::worker::Msg;

/// Spans kept for mapping output frames back to source frames. Only the last few hundred
/// milliseconds of output are ever asked about; this bounds memory for tiny loop regions.
const MAX_SPANS: usize = 4_096;

/// Tolerance for fractional read positions against whole-frame boundaries
/// (ADR-0040): float error in the fractional carry stays far below this.
const FRAME_EPS: f64 = 1e-6;

/// Equal-power crossfade gains at a fractional `k` of `len` source frames;
/// bit-identical to `vinyl::equal_power` at whole `k` (ADR-0040).
fn gains_at(k: f64, len: u64) -> (f32, f32) {
    let theta = std::f32::consts::FRAC_PI_2 * (k as f32 + 0.5) / len as f32;
    (theta.cos(), theta.sin())
}

pub(crate) fn lock(deck: &Mutex<Deck>) -> MutexGuard<'_, Deck> {
    deck.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `position()` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Playhead {
    /// Nothing loaded, or the load failed.
    Unloaded,
    /// Known without asking the output engine: a seek target, the rewind of `load` or `stop`, the end.
    Exact(Frame),
    /// Ask the output engine, then map its output frame through the feed's spans.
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

    /// Sample `channel` of `frame`; silence where nothing is decoded.
    fn sample(&self, frame: i64, channel: usize) -> f32 {
        let Ok(frame) = usize::try_from(frame) else {
            return 0.0;
        };
        if frame as u64 >= self.frames() {
            return 0.0;
        }
        let ch = usize::from(self.channels);
        let (index, offset) = (frame / CHUNK_FRAMES, frame % CHUNK_FRAMES);
        let chunk: &[f32] = self.full.get(index).map_or(&self.tail, |c| c);
        chunk[offset * ch + channel]
    }

    /// Sample `channel` at a fractional `frame`, Catmull-Rom interpolated (exact
    /// at whole frames); silence outside the decoded frames (ADR-0040).
    fn sample_at(&self, frame: f64, channel: usize) -> f32 {
        interpolate(|f| self.sample(f, channel), frame)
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

/// Output frame `out` plays source frame `src`, and onwards `speed` source frames per output
/// frame until the next span.
#[derive(Clone, Copy, Debug)]
struct Span {
    out: u64,
    src: f64,
    speed: f64,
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
    /// The fractional part of the read position beyond `cursor` (ADR-0040): the
    /// exact position is `cursor + frac`, so region logic stays in whole frames.
    frac: f64,
    /// The speed new spans record (ADR-0040): the manual playback rate.
    speed: f64,
    out: u64,
    spans: VecDeque<Span>,
    pub state: FeedState,
}

impl Feed {
    pub fn at(src: u64, speed: f64) -> Self {
        Self {
            cursor: src,
            frac: 0.0,
            speed,
            out: 0,
            spans: VecDeque::from([Span {
                out: 0,
                src: src as f64,
                speed,
            }]),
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
        self.frac = 0.0;
        self.span(src as f64, self.speed);
    }

    /// Advances the read position by `source_frames`, keeping `cursor` whole.
    fn advance(&mut self, source_frames: f64) {
        let total = self.frac + source_frames;
        let whole = total.floor();
        self.cursor += whole as u64;
        self.frac = total - whole;
    }

    /// The exact read position: `cursor` plus its fractional part.
    fn position(&self) -> f64 {
        self.cursor as f64 + self.frac
    }

    fn span(&mut self, src: f64, speed: f64) {
        if self.spans.len() == MAX_SPANS {
            self.spans.pop_front();
        }
        self.spans.push_back(Span {
            out: self.out,
            src,
            speed,
        });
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
            .unwrap_or(Span {
                out: 0,
                src: 0.0,
                speed: 1.0,
            });
        let src = span.src + out.saturating_sub(span.out) as f64 * span.speed;
        src.round().max(0.0) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Push(u64),
    Wrap(u64),
    /// The cursor is outside the hold region: crossfade into it at this frame.
    Enter(u64),
    End,
    Wait,
}

/// A loop around the held pointer (ADR-0025), with the crossfade already capped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hold {
    start: u64,
    end: u64,
    /// Where the loop is entered from outside it.
    from: u64,
    crossfade: u64,
}

impl Hold {
    fn new(region: Region, from: Frame, crossfade: u64) -> Self {
        let (start, end) = (region.start().0, region.end().0);
        Self {
            start,
            end,
            from: from.0.clamp(start, end),
            crossfade: crossfade.min(region.frames() / 2),
        }
    }

    fn frames(&self) -> u64 {
        self.end - self.start
    }
}

/// Where a moved hold resumes: the same offset into the new region as into the old one.
fn moved_cursor(old: Option<Hold>, new: Hold, cursor: u64) -> u64 {
    match old {
        Some(old) if cursor >= old.start => new.start + (cursor - old.start) % new.frames(),
        _ => new.from,
    }
}

/// The stream the cursor left, faded out while the cursor's stream fades in.
#[derive(Clone, Copy, Debug)]
struct Fade {
    /// Source frame of the outgoing stream at fade frame 0; it continues linearly. Negative is
    /// silence before the file. Fractional under a manual rate (ADR-0040).
    from: f64,
    /// Source frames into the fade; advances at the playback rate per output frame.
    done: f64,
    len: u64,
}

pub(crate) struct Deck {
    /// The load this deck describes; stale decoder threads compare against it.
    pub generation: u64,
    pub pcm: Decoded,
    pub loop_region: Option<Region>,
    /// Overrides `loop_region` while set.
    pub hold: Option<Hold>,
    /// A hold move that waits for the running fade to finish, so fades never cut each other off.
    pending_hold: Option<Hold>,
    fade: Option<Fade>,
    /// The rest of a wrap's crossfade that a release undid: the loop start fading back out.
    unwrap: Option<Fade>,
    /// A vinyl scrub (ADR-0023); overrides everything else while set.
    vinyl: Option<Vinyl>,
    pub feed: Feed,
    /// Where the next output flush restarts the feed; taken when the engine reports the flush.
    pub flush_target: Option<u64>,
    /// The output has started pulling since the last reset; the decoder pumps only once this is
    /// set, because pushing before the start can lose buffers to the start-up flush.
    pub live: bool,
    /// Output kept queued in the engine ahead of the sink: the delay before a loop change is
    /// heard, on top of the device buffer.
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
            hold: None,
            pending_hold: None,
            fade: None,
            unwrap: None,
            vinyl: None,
            feed: Feed::at(0, 1.0),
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
        self.end_hold();
        self.unwrap = None;
        self.vinyl = None;
        self.feed = Feed::at(0, 1.0);
        self.flush_target = None;
        self.live = false;
    }

    pub fn end_hold(&mut self) {
        self.hold = None;
        self.pending_hold = None;
    }

    /// Starts or moves the hold loop. The cursor plays on when it is within `region`; else a start
    /// crossfades into `from`, and a move keeps the offset into the loop. A move waits for a
    /// running fade or wrap crossfade.
    pub fn start_hold(&mut self, region: Region, from: Frame, crossfade: u64) {
        if self.vinyl.take().is_some() {
            // Back to the set rate for the position mapping.
            self.feed.jump(self.feed.cursor);
        }
        let hold = Hold::new(region, from, crossfade);
        if self.hold.is_some() && (self.fade.is_some() || self.is_wrapping()) {
            self.pending_hold = Some(hold);
            return;
        }
        self.pending_hold = None;
        self.place_hold(hold);
    }

    fn place_hold(&mut self, hold: Hold) {
        if !self.plays_within(hold) {
            self.start_hold_now(hold);
            return;
        }
        self.hold = Some(hold);
        if self.flush_target.is_some() {
            return;
        }
        let (_, end, len) = self.wrap(hold);
        let at = self.feed.cursor;
        if at > end - len {
            // The loop's wrap crossfade is already part-way through here; ease into it.
            self.cross_to(at, len);
        }
        self.feed.state = FeedState::Running;
    }

    /// Whether the cursor, or the target of a flush under way, is within `hold`'s region.
    fn plays_within(&self, hold: Hold) -> bool {
        let (start, end, _) = self.wrap(hold);
        (start..end).contains(&self.flush_target.unwrap_or(self.feed.cursor))
    }

    /// Part-way through the hold's wrap crossfade.
    fn is_wrapping(&self) -> bool {
        self.hold.is_some_and(|h| self.undo_wrap(h).is_some())
    }

    fn place_pending_hold(&mut self) {
        if self.fade.is_none()
            && !self.is_wrapping()
            && let Some(hold) = self.pending_hold.take()
        {
            self.place_hold(hold);
        }
    }

    /// Ends the hold; the cursor plays straight on, unless a move still waiting would have taken it
    /// elsewhere. False when nothing was held.
    pub fn release(&mut self) -> bool {
        let Some(hold) = self.hold else {
            return false;
        };
        match self.pending_hold.take() {
            Some(moved) if !self.plays_within(moved) => self.start_hold_now(moved),
            _ => self.unwrap = self.undo_wrap(hold).or(self.unwrap),
        }
        self.hold = None;
        true
    }

    /// The fade back to the cursor's stream from within `hold`'s wrap crossfade. It mirrors the
    /// crossfade, so the gains go on from where they are.
    fn undo_wrap(&self, hold: Hold) -> Option<Fade> {
        let (start, end, len) = self.wrap(hold);
        let cursor = self.feed.cursor;
        if len == 0 || cursor <= end - len || cursor > end {
            return None;
        }
        let left = end - cursor;
        // The loop start's stream is at `start - left` now, `left` frames into the mirrored fade.
        Some(Fade {
            from: start as f64 - 2.0 * left as f64,
            done: left as f64,
            len,
        })
    }

    /// Starts or retargets a vinyl scrub, from the current speed: `rolling` is 1×, else 0.
    pub fn scrub(&mut self, target: Frame, velocity: f32, feel: ScrubFeel, rolling: bool) {
        self.end_hold();
        self.fade = None;
        self.unwrap = None;
        let rate = self.pcm.rate;
        let speed = if rolling { 1.0 } else { 0.0 };
        let pos = self.feed.cursor as f64;
        self.vinyl
            .get_or_insert_with(|| Vinyl::new(pos, speed, target.0, feel, rate))
            .retarget(target.0, velocity, feel, rate);
        self.feed.state = FeedState::Running;
    }

    pub fn scrub_end(&mut self, frames: u64) {
        if let Some(v) = self.vinyl.as_mut() {
            v.end(frames);
        }
    }

    pub fn end_scrub(&mut self) {
        self.vinyl = None;
    }

    pub fn is_scrubbing(&self) -> bool {
        self.vinyl.is_some()
    }

    /// Sets the manual playback rate (ADR-0040), clamped to 0.25..=4.0; pitch
    /// follows speed. Records a position-mapping span at the current output
    /// frame, unless a scrub is running — the vinyl owns the mapping then, and
    /// the rate applies from the scrub's end.
    pub fn set_rate(&mut self, rate: f64) {
        let rate = rate.clamp(0.25, 4.0);
        if rate == self.feed.speed {
            return;
        }
        self.feed.speed = rate;
        if self.vinyl.is_none() {
            let pos = self.feed.position();
            self.feed.span(pos, rate);
        }
    }

    /// The manual playback rate (ADR-0040); 1.0 when unset.
    pub fn rate(&self) -> f64 {
        self.feed.speed
    }

    fn cross_to(&mut self, to: u64, len: u64) {
        self.fade = (len > 0).then_some(Fade {
            from: self.feed.position(),
            done: 0.0,
            len,
        });
        self.unwrap = None;
        self.feed.jump(to);
        // A flush under way would otherwise restart the feed where it was going before.
        if let Some(target) = self.flush_target.as_mut() {
            *target = to;
        }
        self.feed.state = FeedState::Running;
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

    /// Called when the engine reports a flush, while the output is flushing and its pump is stopped.
    pub fn apply_flush(&mut self) {
        if let Some(target) = self.flush_target.take() {
            let speed = self.feed.speed;
            self.feed = Feed::at(target, speed);
            self.fade = None;
            self.unwrap = None;
            if let Some(hold) = self.pending_hold.take() {
                self.hold = Some(hold);
            }
        }
    }

    /// Tops up the output to its target level. Pushes in
    /// cursor order because every caller holds the deck lock across the push; a refused
    /// push (full, flushing, stopped) leaves the cursor alone.
    pub fn pump(&mut self, out: &mut dyn BlockOutput) {
        if self.pcm.channels == 0 {
            return;
        }
        while self.feed.state == FeedState::Running
            && out.level_bytes() < out.target_level_bytes(self.lead_bytes)
        {
            match self.next_step() {
                Step::Push(frames) => {
                    let pushed = if self.vinyl.is_some() {
                        self.push_scrubbed(out, frames)
                    } else if self.hold.is_some() || self.fade.is_some() || self.unwrap.is_some() {
                        self.push_mixed(out, frames)
                    } else {
                        self.push(out, frames)
                    };
                    if !pushed {
                        return;
                    }
                }
                Step::Wrap(to) => {
                    self.feed.jump(to);
                    self.place_pending_hold();
                }
                Step::Enter(to) => {
                    let len = self.hold.map_or(0, |h| h.crossfade);
                    self.cross_to(to, len);
                }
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
        let pos = self.feed.position();
        let rate = self.feed.speed;
        if self.vinyl.is_some() {
            return if available == 0 {
                Step::Wait
            } else {
                Step::Push(self.block_frames)
            };
        }
        if let Some(hold) = self.hold {
            let end = self.hold_end(hold);
            // Outside the region — before its start or past its end (a seek lands
            // here) — crossfade into it; within FRAME_EPS of the end counts as at it.
            if pos < hold.start as f64 || pos > end as f64 + FRAME_EPS {
                return Step::Enter(hold.from.min(end));
            }
            let upto = end.min(available);
            let remaining = upto as f64 - pos;
            if remaining < rate {
                // Less than one output frame of source left before `upto`: at the
                // hold's end (decoded) wrap now rather than read past it; at the
                // decode frontier wait for more audio.
                return if upto == end && hold.start < end && remaining > -FRAME_EPS {
                    Step::Wrap(hold.start)
                } else {
                    Step::Wait
                };
            }
            return Step::Push(((remaining / rate).floor() as u64).min(self.block_frames));
        }
        let limit = match self.loop_region {
            // A cursor past the region (a seek beyond it) plays to the end of the file first.
            Some(r) if pos <= r.end().0 as f64 + FRAME_EPS => {
                Some(end_of_file.map_or(r.end().0, |n| n.min(r.end().0)))
            }
            _ => end_of_file,
        };
        if let Some(limit) = limit
            && pos >= limit as f64 - FRAME_EPS
        {
            return match self.loop_region {
                Some(r) if end_of_file.is_none_or(|n| r.start().0 < n) => Step::Wrap(r.start().0),
                _ => Step::End,
            };
        }
        let upto = limit.unwrap_or(u64::MAX).min(available);
        let remaining = upto as f64 - pos;
        if remaining < rate {
            // Within one output frame of `upto`: at a hard limit (the file end or
            // a loop end already decoded) treat it as reached rather than read
            // past it; at the decode frontier wait for more audio.
            if limit.is_some_and(|l| upto == l) && remaining > -FRAME_EPS {
                return match self.loop_region {
                    Some(r) if end_of_file.is_none_or(|n| r.start().0 < n) => {
                        Step::Wrap(r.start().0)
                    }
                    _ => Step::End,
                };
            }
            return Step::Wait;
        }
        Step::Push(((remaining / rate).floor() as u64).min(self.block_frames))
    }

    /// The hold's end, cut to the file once its length is known.
    fn hold_end(&self, hold: Hold) -> u64 {
        if self.pcm.complete {
            hold.end.min(self.pcm.frames())
        } else {
            hold.end
        }
    }

    /// The hold's start, end and wrap crossfade length, cut to the file.
    fn wrap(&self, hold: Hold) -> (u64, u64, u64) {
        let end = self.hold_end(hold);
        let len = hold.crossfade.min(end.saturating_sub(hold.start) / 2);
        (hold.start, end, len)
    }

    /// Like `push`, with the hold's wrap crossfade and the running fades mixed in.
    /// Positions are fractional (ADR-0040): output frame `i` reads the source at
    /// `position + i * rate`; at rate 1.0 on a whole frame this is bit-identical
    /// to reading whole frames.
    fn push_mixed(&mut self, out: &mut dyn BlockOutput, frames: u64) -> bool {
        let ch = usize::from(self.pcm.channels);
        let rate = self.feed.speed;
        let pos = self.feed.position();
        let wrap = self.hold.map(|h| self.wrap(h));
        let mut samples = Vec::with_capacity(frames as usize * ch);
        for i in 0..frames {
            let src = pos + i as f64 * rate;
            for j in 0..ch {
                let mut v = self.pcm.sample_at(src, j);
                if let Some((start, end, len)) = wrap
                    && len > 0
                    && src >= (end - len) as f64
                {
                    let k = src - (end - len) as f64;
                    let (out_gain, inc) = gains_at(k, len);
                    v = out_gain * v + inc * self.pcm.sample_at(start as f64 - len as f64 + k, j);
                }
                for fade in [self.unwrap, self.fade].into_iter().flatten() {
                    let k = fade.done + i as f64 * rate;
                    if k < fade.len as f64 {
                        let (out_gain, inc) = gains_at(k, fade.len);
                        v = out_gain * self.pcm.sample_at(fade.from + k, j) + inc * v;
                    }
                }
                samples.push(v);
            }
        }
        if !self.push_samples(out, frames, &samples, frames as f64 * rate) {
            return false;
        }
        for fade in [self.unwrap.as_mut(), self.fade.as_mut()]
            .into_iter()
            .flatten()
        {
            fade.done += frames as f64 * rate;
        }
        if self.unwrap.as_ref().is_some_and(|f| f.done >= f.len as f64) {
            self.unwrap = None;
        }
        if self.fade.as_ref().is_some_and(|f| f.done >= f.len as f64) {
            self.fade = None;
            self.place_pending_hold();
        }
        true
    }

    /// Pushes up to `frames` frames read along the vinyl's path. Ends the scrub at the frame its
    /// spin-up completes, so normal playback continues from a whole frame.
    fn push_scrubbed(&mut self, out: &mut dyn BlockOutput, frames: u64) -> bool {
        let ch = usize::from(self.pcm.channels);
        let extent = Extent {
            decoded: self.pcm.frames(),
            complete: self.pcm.complete,
        };
        let Some(mut vinyl) = self.vinyl.take() else {
            return true;
        };
        // Before the block's span is recorded, so that a jump never falls inside one.
        vinyl.catch_up(extent);
        let mut samples = Vec::with_capacity(frames as usize * ch);
        let mut first = None;
        let mut done = None;
        let mut n = 0;
        while n < frames {
            if let Some(frame) = vinyl.spun_up() {
                done = Some(frame);
                break;
            }
            let heard = vinyl.step(extent);
            first.get_or_insert(heard.at);
            for j in 0..ch {
                samples.push(heard.mix(|f| self.pcm.sample(f, j)));
            }
            n += 1;
        }
        if let Some(start) = first {
            let speed = (vinyl.position() - start) / n as f64;
            self.feed.span(start, speed);
            if !self.push_samples(out, n, &samples, 0.0) {
                self.vinyl = Some(vinyl);
                return false;
            }
        }
        match done {
            Some(frame) => self.feed.jump(frame),
            None => {
                self.feed.cursor = vinyl.position().round().max(0.0) as u64;
                self.feed.frac = 0.0;
                self.vinyl = Some(vinyl);
            }
        }
        true
    }

    fn start_hold_now(&mut self, hold: Hold) {
        let to = moved_cursor(self.hold, hold, self.feed.cursor);
        self.hold = Some(hold);
        self.cross_to(to, hold.crossfade);
    }

    /// Pushes `frames` output frames read at the manual rate (ADR-0040): output
    /// frame `i` reads the source at `position + i * rate`, interpolated. At
    /// rate 1.0 on a whole frame this is bit-identical to reading whole frames.
    fn push(&mut self, out: &mut dyn BlockOutput, frames: u64) -> bool {
        let ch = usize::from(self.pcm.channels);
        let rate = self.feed.speed;
        let pos = self.feed.position();
        let mut samples = Vec::with_capacity(frames as usize * ch);
        for i in 0..frames {
            let src = pos + i as f64 * rate;
            for j in 0..ch {
                samples.push(self.pcm.sample_at(src, j));
            }
        }
        self.push_samples(out, frames, &samples, frames as f64 * rate)
    }

    /// Pushes `frames` output frames of interleaved `samples`, advancing the read
    /// position by `advance` source frames and the output timeline by `frames`.
    fn push_samples(
        &mut self,
        out: &mut dyn BlockOutput,
        frames: u64,
        samples: &[f32],
        advance: f64,
    ) -> bool {
        if !out.push_block(self.feed.out, frames, self.pcm.rate, samples) {
            return false;
        }
        self.feed.advance(advance);
        self.feed.out += frames;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::vinyl::equal_power as gains;

    fn hold(start: u64, end: u64) -> Hold {
        let region = Region::new(Frame(start), Frame(end)).expect("valid");
        Hold::new(region, Frame(start + 5), 10)
    }

    #[test]
    fn a_moved_hold_keeps_the_offset_into_the_loop() {
        assert_eq!(moved_cursor(Some(hold(100, 200)), hold(500, 600), 130), 530);
        assert_eq!(moved_cursor(Some(hold(100, 200)), hold(500, 550), 180), 530);
    }

    #[test]
    fn a_first_hold_starts_at_its_from_frame() {
        assert_eq!(moved_cursor(None, hold(500, 600), 130), 505);
    }

    fn held_at(cursor: u64) -> Deck {
        let mut deck = Deck::new(std::sync::mpsc::channel().0);
        deck.hold = Some(hold(100, 200));
        deck.feed.cursor = cursor;
        deck
    }

    #[test]
    fn a_release_plays_on_from_the_cursor() {
        let mut deck = held_at(150);
        assert!(deck.release());
        assert_eq!((deck.feed.cursor, deck.hold), (150, None));
        assert!(deck.fade.is_none() && deck.unwrap.is_none());
        assert!(!deck.release(), "nothing held any more");
    }

    #[test]
    fn a_release_within_the_wrap_crossfade_fades_the_loop_start_out_from_its_level() {
        // Frame 193 is 3 frames into the 10-frame crossfade, where the loop start's stream is
        // at 100 - 10 + 3.
        let mut deck = held_at(193);
        deck.release();
        assert_eq!(deck.feed.cursor, 193);
        let fade = deck.unwrap.expect("fading out");
        assert_eq!(fade.from + fade.done, 93.0);
        let (bleed, _) = gains_at(fade.done, fade.len);
        let (_, before) = gains(2, 10);
        assert!((bleed - before).abs() < 1e-6, "{bleed} vs {before}");
    }

    #[test]
    fn a_release_applies_a_waiting_move_first() {
        let mut deck = held_at(130);
        deck.pending_hold = Some(hold(500, 600));
        deck.release();
        assert_eq!((deck.feed.cursor, deck.hold), (530, None));
    }

    #[test]
    fn a_hold_around_the_cursor_plays_on_and_one_elsewhere_jumps() {
        let region = Region::new(Frame(100), Frame(200)).expect("valid");
        for (cursor, heard) in [(99, 150), (100, 100), (170, 170), (195, 195), (200, 150)] {
            let mut deck = held_at(cursor);
            deck.hold = None;
            deck.start_hold(region, Frame(150), 10);
            assert_eq!(deck.feed.cursor, heard, "from {cursor}");
            let fades = !(100..=190).contains(&cursor);
            assert_eq!(deck.fade.is_some(), fades, "from {cursor}");
        }
    }

    #[test]
    fn a_move_repositions_the_cursor_only_when_the_loop_leaves_it() {
        let region = |start, end| Region::new(Frame(start), Frame(end)).expect("valid");
        let mut deck = held_at(150);
        deck.start_hold(region(120, 220), Frame(170), 10);
        assert_eq!(deck.feed.cursor, 150);
        assert!(deck.fade.is_none());
        deck.start_hold(region(160, 260), Frame(210), 10);
        assert_eq!(deck.feed.cursor, 190, "30 frames into the loop, as before");
    }

    #[test]
    fn a_move_during_the_wrap_crossfade_waits_for_the_wrap() {
        let moved = Region::new(Frame(90), Frame(190)).expect("valid");
        let mut deck = held_at(195);
        deck.start_hold(moved, Frame(140), 10);
        assert_eq!((deck.feed.cursor, deck.hold), (195, Some(hold(100, 200))));
        deck.feed.jump(100);
        deck.place_pending_hold();
        assert_eq!(deck.feed.cursor, 100);
        assert_eq!(deck.hold.map(|h| h.start), Some(90));
    }

    #[test]
    fn a_hold_around_the_target_of_a_flush_keeps_the_target() {
        let mut deck = held_at(9);
        deck.hold = None;
        deck.flush_target = Some(520);
        let region = Region::new(Frame(500), Frame(600)).expect("valid");
        deck.start_hold(region, Frame(550), 10);
        assert_eq!(deck.flush_target, Some(520));
    }

    #[test]
    fn a_hold_redirects_a_flush_under_way() {
        let mut deck = held_at(150);
        deck.hold = None;
        deck.flush_target = Some(9);
        let region = Region::new(Frame(500), Frame(600)).expect("valid");
        deck.start_hold(region, Frame(550), 10);
        deck.release();
        deck.apply_flush();
        assert_eq!(deck.feed.cursor, 550);
    }

    #[test]
    fn the_crossfade_is_capped_at_half_the_loop() {
        assert_eq!(hold(0, 12).crossfade, 6);
    }

    #[test]
    fn crossfade_gains_keep_the_power() {
        for k in 0..8 {
            let (out, inc) = gains(k, 8);
            assert!((out * out + inc * inc - 1.0).abs() < 1e-6);
        }
        assert!(gains(0, 8).0 > 0.99 && gains(7, 8).1 > 0.99);
    }

    #[test]
    fn a_fractional_advance_keeps_the_cursor_whole() {
        let mut feed = Feed::at(10, 1.0);
        feed.advance(0.5);
        feed.advance(0.5);
        assert_eq!((feed.cursor, feed.frac), (11, 0.0));
        feed.advance(2.25);
        assert_eq!((feed.cursor, feed.frac), (13, 0.25));
        assert_eq!(feed.position(), 13.25);
    }

    #[test]
    fn a_rate_change_records_a_span_at_the_current_position() {
        let mut deck = Deck::new(std::sync::mpsc::channel().0);
        deck.feed.advance(100.0);
        deck.feed.out = 100;
        deck.set_rate(2.0);
        assert_eq!(deck.rate(), 2.0);
        // 100 output frames pushed since: the new span maps them at speed 2.
        deck.feed.out = 200;
        assert_eq!(deck.source_frame(100), 100);
        assert_eq!(deck.source_frame(150), 200);
        // Before the change, the initial speed-1 span still maps.
        assert_eq!(deck.source_frame(50), 50);
    }

    #[test]
    fn the_rate_clamps_to_the_supported_range() {
        let mut deck = Deck::new(std::sync::mpsc::channel().0);
        deck.set_rate(10.0);
        assert_eq!(deck.rate(), 4.0);
        deck.set_rate(0.1);
        assert_eq!(deck.rate(), 0.25);
    }

    #[test]
    fn a_sample_at_a_whole_frame_is_the_sample() {
        let mut deck = Deck::new(std::sync::mpsc::channel().0);
        deck.append(44_100, 1, [0.25, 0.5, 0.75].into_iter());
        assert_eq!(deck.pcm.sample_at(1.0, 0), 0.5);
        let mid = deck.pcm.sample_at(1.5, 0);
        assert!(mid > 0.5 && mid < 0.75, "interpolated, got {mid}");
    }

    #[test]
    fn next_step_at_a_rate_pushes_output_frames_within_the_source() {
        let mut deck = Deck::new(std::sync::mpsc::channel().0);
        deck.append(44_100, 1, vec![0.0; 1_000].into_iter());
        deck.pcm.finish();
        deck.set_rate(2.0);
        deck.feed.jump(490);
        deck.loop_region = Some(Region::new(Frame(0), Frame(500)).expect("valid"));
        // 10 source frames left at rate 2: 5 output frames, then the wrap.
        assert_eq!(deck.next_step(), Step::Push(5));
        deck.feed.advance(10.0);
        assert_eq!(deck.next_step(), Step::Wrap(0));
    }
}

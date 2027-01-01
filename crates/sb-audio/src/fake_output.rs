//! The fake output engine (ADR-0039, option A): a headless output on the same seam, for CI
//! and headless test runs. Blocks pushed into it queue up until the render thread plays them
//! (the pump tops the queue up to the deck's lead); a render thread "plays" the queue in real
//! time at the stream rate, appending the rendered frames to a captured buffer and advancing
//! the heard-frames counter with the wall clock, so timing-dependent behaviour (loop changes
//! while playing, pause, seek) is exercised as it would be on real output.
//!
//! Semantics mirror a real output engine: a pause freezes the heard counter and the capture
//! (a paused output clock), a flush restarts the timeline at 0 — the queued audio is dropped,
//! the deck's flush target is applied and the worker is sent `Msg::Flushed` — and the tail
//! playing out is itself the completion (`end_of_stream` returns false, as with PipeWire).
//! The queue is topped up while paused but only rendered while playing.
//!
//! Lock order, everywhere: the deck lock first, then the shared mutex — the pump path holds
//! the deck lock and `push_block` takes the shared mutex, so the shared mutex is a leaf and
//! never waits on the deck lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::deck::{self, Deck};
use crate::output::{BlockOutput, DecoderOutput, OutputEngine};
#[cfg(feature = "pipewire-output")]
use crate::output_devices::OutputRoute;
use crate::worker::Msg;

/// How often the render thread wakes to render due frames and top the queue up.
const TICK: Duration = Duration::from_millis(2);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// State shared between the worker thread (engine operations), the render thread and the
/// test's capture reads.
struct Shared {
    /// Pushed but not yet rendered samples, in output-timeline order.
    queue: VecDeque<f32>,
    /// Everything rendered since the last `take`.
    captured: Vec<f32>,
    rate: u32,
    channels: u16,
    /// The render thread consumes and advances `heard` only while playing; a pause freezes
    /// both, like a paused output clock.
    playing: bool,
    /// Output-timeline frames heard so far, published to `position()` through `heard_pub`.
    heard: u64,
    /// Wall-clock anchor of the heard counter: while playing, heard is `anchor_heard` plus
    /// the frames elapsed since `anchor`.
    anchor: Instant,
    anchor_heard: u64,
    /// Frames moved from the queue into `captured` on this timeline.
    rendered: u64,
    /// Set by `start`, cleared by `stop`: the render thread pumps and `push_block` accepts
    /// only while started.
    started: bool,
}

/// The frames the wall clock has played out on this timeline; frozen while paused.
fn due(s: &Shared) -> u64 {
    if !s.playing || s.rate == 0 {
        return s.heard;
    }
    let elapsed = s.anchor.elapsed().as_secs_f64() * f64::from(s.rate);
    s.anchor_heard.saturating_add(elapsed as u64)
}

/// The worker-side handle. Every operation takes the shared mutex only (except `flush`,
/// which takes the deck lock first); the render thread does the playing.
pub(crate) struct FakeOutput {
    shared: Arc<Mutex<Shared>>,
    heard_pub: Arc<AtomicU64>,
    epoch: AtomicU64,
    deck: Arc<Mutex<Deck>>,
    tx: Sender<Msg>,
    /// The worker-thread pump handle.
    block: FakeBlockOutput,
    quit: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeOutput {
    /// Spawns the render thread. Never fails to "open a device": there is none.
    pub fn new(deck: Arc<Mutex<Deck>>, tx: Sender<Msg>) -> Result<Self, String> {
        let shared = Arc::new(Mutex::new(Shared {
            queue: VecDeque::new(),
            captured: Vec::new(),
            rate: 0,
            channels: 0,
            playing: false,
            heard: 0,
            anchor: Instant::now(),
            anchor_heard: 0,
            rendered: 0,
            started: false,
        }));
        let heard_pub = Arc::new(AtomicU64::new(0));
        let quit = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = shared.clone();
            let heard_pub = heard_pub.clone();
            let quit = quit.clone();
            let deck = deck.clone();
            std::thread::Builder::new()
                .name("sb-audio-fake".into())
                .spawn(move || render_thread(shared, heard_pub, quit, deck))
                .map_err(|e| format!("cannot start the fake output thread: {e}"))?
        };
        Ok(Self {
            block: FakeBlockOutput {
                shared: shared.clone(),
            },
            shared,
            heard_pub,
            epoch: AtomicU64::new(0),
            deck,
            tx,
            quit,
            thread: Some(thread),
        })
    }

    /// The heard frames `position()` reads (output-timeline frames).
    pub fn heard(&self) -> Arc<AtomicU64> {
        self.heard_pub.clone()
    }

    /// The test capture over this engine's rendered samples.
    #[cfg(feature = "test-capture")]
    pub fn capture(&self) -> FakeCapture {
        FakeCapture {
            shared: self.shared.clone(),
        }
    }
}

impl OutputEngine for FakeOutput {
    fn start(&mut self, rate: u32, channels: u16, _lead_bytes: u64, play: bool) -> bool {
        let epoch = self.epoch.load(Ordering::SeqCst);
        {
            let mut s = lock(&self.shared);
            s.queue.clear();
            s.rate = rate;
            s.channels = channels;
            s.heard = 0;
            s.rendered = 0;
            s.anchor = Instant::now();
            s.anchor_heard = 0;
            s.playing = play;
            s.started = true;
            self.heard_pub.store(0, Ordering::Relaxed);
        }
        // The output is running: complete the worker's opening flush, like the PipeWire
        // engine's first process callback does.
        let _ = self.tx.send(Msg::Flushed { epoch });
        true
    }

    fn set_playing(&mut self, play: bool) -> bool {
        let mut s = lock(&self.shared);
        if s.playing == play {
            return true;
        }
        if play {
            s.anchor = Instant::now();
            s.anchor_heard = s.heard;
            s.playing = true;
        } else {
            // Freeze the heard counter where the wall clock has reached.
            s.heard = due(&s);
            s.playing = false;
            self.heard_pub.store(s.heard, Ordering::Relaxed);
        }
        true
    }

    /// Restarts the timeline at 0: the queued audio is dropped, the deck's flush target is
    /// applied and the worker is sent `Msg::Flushed`.
    fn flush(&mut self) -> bool {
        let epoch = self.epoch.load(Ordering::SeqCst);
        {
            // Deck lock first, then the shared mutex: the same order the pump path takes,
            // so the feed jump and the queue reset are atomic against pumps.
            let mut deck = deck::lock(&self.deck);
            deck.apply_flush();
            let mut s = lock(&self.shared);
            s.queue.clear();
            s.heard = 0;
            s.rendered = 0;
            s.anchor = Instant::now();
            s.anchor_heard = 0;
            self.heard_pub.store(0, Ordering::Relaxed);
        }
        let _ = self.tx.send(Msg::Flushed { epoch });
        true
    }

    fn heard_frames(&self, _rate: u32) -> Option<u64> {
        Some(self.heard_pub.load(Ordering::Relaxed))
    }

    fn stop(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut s = lock(&self.shared);
        s.started = false;
        s.playing = false;
        s.queue.clear();
        s.heard = 0;
        s.rendered = 0;
        self.heard_pub.store(0, Ordering::Relaxed);
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    fn block_output(&mut self) -> Option<&mut dyn BlockOutput> {
        Some(&mut self.block)
    }

    /// None: the render thread does every pump; the decoder thread only appends.
    fn decoder_output(&self) -> Option<DecoderOutput> {
        None
    }

    /// False: no completion message will arrive; hearing the tail end is itself the completion.
    fn end_of_stream(&mut self) -> bool {
        false
    }

    /// The fake engine renders into memory, not to a device: no selectable outputs
    /// (ADR-0052).
    #[cfg(feature = "pipewire-output")]
    fn select_output(&mut self, _route: OutputRoute) -> bool {
        true
    }
}

impl Drop for FakeOutput {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The render thread body: every TICK, move the frames the wall clock has reached from the
/// queue into the captured buffer and advance the heard counter, then top the queue up from
/// the deck (the top-up pump). Runs until the engine is dropped.
fn render_thread(
    shared: Arc<Mutex<Shared>>,
    heard_pub: Arc<AtomicU64>,
    quit: Arc<AtomicBool>,
    deck: Arc<Mutex<Deck>>,
) {
    while !quit.load(Ordering::Relaxed) {
        let started = {
            let mut s = lock(&shared);
            if s.started && s.playing {
                s.heard = due(&s);
                // Render what the clock has reached; a starved queue renders less, like a
                // sink that underruns (the clock keeps running either way).
                let ch = usize::from(s.channels).max(1);
                let frames = s
                    .heard
                    .saturating_sub(s.rendered)
                    .min((s.queue.len() / ch) as u64);
                let n = frames as usize * ch;
                let drained: Vec<f32> = s.queue.drain(..n).collect();
                s.captured.extend(drained);
                s.rendered += frames;
                heard_pub.store(s.heard, Ordering::Relaxed);
            }
            s.started
        };
        if started {
            // The top-up pump: top the queue up to the deck's lead. Takes the deck lock
            // first; push_block then takes the shared mutex (the documented lock order).
            let mut deck = deck::lock(&deck);
            deck.live = true;
            let mut out = FakeBlockOutput {
                shared: shared.clone(),
            };
            deck.pump(&mut out);
        }
        std::thread::sleep(TICK);
    }
}

/// The fake engine's block sink: appends pushed blocks to the shared queue.
/// A cloneable handle; the worker-thread pumps and the render thread's top-up pump both go
/// through it.
struct FakeBlockOutput {
    shared: Arc<Mutex<Shared>>,
}

impl BlockOutput for FakeBlockOutput {
    fn level_bytes(&self) -> u64 {
        (lock(&self.shared).queue.len() * 4) as u64
    }

    fn target_level_bytes(&self, deck_lead: u64) -> u64 {
        // Top the queue up to the deck's own lead.
        deck_lead
    }

    fn push_block(&mut self, _out_frame: u64, _frames: u64, _rate: u32, samples: &[f32]) -> bool {
        let mut s = lock(&self.shared);
        if !s.started {
            // Stopped or between loads: refuse, so the deck's cursor does not advance past
            // audio that would be dropped.
            return false;
        }
        s.queue.extend(samples.iter().copied());
        true
    }
}

/// The test capture over a fake engine: everything rendered since the last `take`.
#[cfg(feature = "test-capture")]
pub struct FakeCapture {
    shared: Arc<Mutex<Shared>>,
}

#[cfg(feature = "test-capture")]
impl FakeCapture {
    /// Everything rendered since the previous call.
    pub fn take(&self) -> Vec<f32> {
        std::mem::take(&mut lock(&self.shared).captured)
    }

    /// 0 until the output has first been started on a format.
    pub fn channels(&self) -> u16 {
        lock(&self.shared).channels
    }
}

#[cfg(feature = "test-capture")]
impl sb_core::conformance::CaptureOutput for FakeCapture {
    fn take(&self) -> Vec<f32> {
        FakeCapture::take(self)
    }

    fn channels(&self) -> u16 {
        FakeCapture::channels(self)
    }
}

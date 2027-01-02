//! The PipeWire output engine (ADR-0039, primary since ADR-0045): a rust-native output on a
//! dedicated thread.
//!
//! pipewire-rs types are entirely `!Send`/`!Sync`, so the mainloop, context, core and
//! stream are created inside the output thread and never leave it. Every callback
//! (command timer, state changes, process) is dispatched on that thread's mainloop —
//! RT_PROCESS is deliberately not set, as it would move the process callback to the
//! realtime data thread. The worker reaches the engine through a command channel; the
//! thread publishes the heard output frames through two atomics: the raw counter (read by
//! the worker's tail watch) and the wall-clock-interpolated playhead (read by
//! `position()`, smooth between the negotiated ~256 ms process-callback boundaries) —
//! and the measured playhead-to-speaker latency through a third (read by
//! `Player::output_latency`, ADR-0053) — and posts `Msg::Flushed` and `Msg::OutputError`
//! back. Heard frames integrate
//! `pw_time` ticks scaled by `pw_time.rate`: ticks run at the graph clock rate, which
//! differs from the stream rate whenever the graph resamples (see `frames_per_tick`).
//!
//! All pumping happens in the stream's process callback — the pull model: the server
//! dequeues a buffer and the callback fills it from the deck — so worker-side and
//! decoder-thread pumps are no-ops for this engine. Seeks are feed-cursor moves applied
//! at a process-callback boundary; already-queued old audio plays out, bounded by the
//! negotiated buffering. `stream.flush()` is deliberately not used for seeks (ADR-0039:
//! it does not retract queued audio and produces an audible pop).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::pod::Pod;

use crate::deck::{self, Deck};
use crate::output::{BlockOutput, DecoderOutput, OutputEngine};
use crate::output_devices::{OutputRoute, channel_id};
use crate::worker::Msg;

/// How often the output thread polls its command channel and refreshes the heard frames.
const POLL: Duration = Duration::from_millis(5);

/// The requested node latency quantum; `SB_PIPEWIRE_QUANTUM` overrides it. The negotiated
/// buffering is a multiple of this quantum (ADR-0039 spike findings).
const DEFAULT_QUANTUM: u32 = 256;

/// The requested node latency quantum (`SB_PIPEWIRE_QUANTUM`, else [`DEFAULT_QUANTUM`]).
fn requested_quantum() -> u32 {
    std::env::var("SB_PIPEWIRE_QUANTUM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_QUANTUM)
}

/// Commands from the worker to the output thread. Nothing pipewire touches crosses
/// threads; the worker reaches the engine only through this channel and the `heard`
/// atomic.
enum Command {
    /// Creates a new stream on `rate`/`channels` and connects it. `epoch` tags the
    /// messages this stream posts, so the worker can recognise stale ones.
    Start {
        epoch: u64,
        rate: u32,
        channels: u16,
        lead_bytes: u64,
        play: bool,
    },
    SetPlaying(bool),
    /// Applies the deck's flush target at the next process callback, then posts
    /// `Msg::Flushed`.
    Flush,
    /// Selects the output route (ADR-0052): reopens the stream on the new target,
    /// preserving the deck timeline. Recorded even with no stream, so the next Start
    /// applies it.
    SelectOutput(OutputRoute),
    /// Tears the stream down.
    Stop,
}

/// State shared by the command timer and the stream callbacks, all on the output thread.
struct Shared {
    /// The epoch of the current stream, from its Start command.
    epoch: u64,
    /// Bytes per frame of the current stream's format.
    stride: usize,
    /// Frame rate of the current stream: the wall-clock playhead estimate's rate and the
    /// scale that turns `pw_time` ticks into stream frames (see `frames_per_tick`).
    rate: u32,
    playing: bool,
    /// A Flush command is waiting for the next process-callback boundary.
    flush_pending: bool,
    /// The initial `Msg::Flushed` for the current stream was posted.
    announced: bool,
    /// Heard frames published for `position()`, on the current output timeline (stream-rate
    /// frames). Kept as f64 because a tick delta scales to a fractional frame count whenever
    /// the graph clock rate does not divide the stream rate (44.1 kHz on a 48 kHz graph).
    heard: f64,
    /// Absolute heard (ticks - delay) at the last refresh, in `pw_time` ticks, to integrate
    /// deltas.
    last_abs: i64,
    /// Wall-clock anchor of the playhead estimate: while playing, the published position
    /// is `anchor_heard` plus the frames elapsed since `anchor`.
    anchor: Instant,
    anchor_heard: f64,
    /// The stream reached Streaming, for the startup watchdog.
    streaming: bool,
    /// When the current Start command was applied, for the startup watchdog.
    started_at: Option<Instant>,
    /// Samples of a block split at a buffer boundary, written first into the next buffer.
    pending: Vec<f32>,
    /// The selected output route (ADR-0052); every open_stream applies it.
    route: OutputRoute,
    /// The stream was reopened on a new route: adopt its clock without integrating a
    /// delta across the swap, so heard frames stay monotonic.
    rebase: bool,
    /// The current stream uses a non-default route (ADR-0052): when it fails, fall back
    /// to the default routing with a notice instead of failing the track.
    routed: bool,
    /// A routed stream failed; the poll timer performs the fallback reopen, because
    /// dropping a stream from inside its own callback is unsafe.
    fallback_pending: bool,
}

/// The playhead the UI reads: the heard counter plus the wall-clock time since the last
/// process-callback boundary, frozen while paused. The negotiated buffering can hold ~256 ms
/// between callbacks (ADR-0039 spike), so the raw counter alone would step the playhead in
/// quarter-second jumps; the estimate interpolates with the wall clock between boundaries.
/// Clamped to
/// half a second of run-ahead so a late callback cannot run the estimate away. Like the fake
/// engine's `due`, but the raw counter stays authoritative for the worker's tail watch.
fn due(s: &Shared) -> u64 {
    if !s.playing || s.rate == 0 {
        return s.anchor_heard as u64;
    }
    let elapsed = s.anchor.elapsed().as_secs_f64().min(0.5);
    (s.anchor_heard + elapsed * f64::from(s.rate)) as u64
}

/// Stream frames per `pw_time` tick. Ticks run at the graph clock rate reported in
/// `pw_time.rate`, which equals the stream rate only when the graph does not resample: on a
/// 48 kHz graph (`clock.allowed-rates: [48000]`), a 96 kHz stream ticks at 48000/s, so its
/// heard frames are twice the tick deltas. Measured on the live session with a silent probe
/// stream: `pw_time.rate` read 1/48000 at stream rates 44100, 48000 and 96000 alike. Counting
/// ticks one-to-one published the position at half speed on 96 kHz tracks (and at 48/44.1x on
/// 44.1 kHz tracks), which made the frontend's playhead smoothing sawtooth against the
/// readings and the cursor-centred view wobble the whole waveform.
fn frames_per_tick(stream_rate: u32, tick_rate: spa::utils::Fraction) -> f64 {
    if tick_rate.num == 0 || tick_rate.denom == 0 {
        // No usable tick rate reported: fall back to counting ticks as stream frames.
        return 1.0;
    }
    f64::from(stream_rate) * f64::from(tick_rate.num) / f64::from(tick_rate.denom)
}

/// The measured playhead-to-speaker latency in microseconds (ADR-0053): the stream clock's
/// delay to the device in ticks, converted with the tick rate (`delay * rate.num /
/// rate.denom` seconds). Negative delays and unusable tick rates read as zero.
fn latency_micros(delay_ticks: i64, tick_rate: spa::utils::Fraction) -> u64 {
    if delay_ticks <= 0 || tick_rate.num == 0 || tick_rate.denom == 0 {
        return 0;
    }
    (delay_ticks as f64 * f64::from(tick_rate.num) / f64::from(tick_rate.denom) * 1e6) as u64
}

/// The stream and its listener, dropped listener-first so no callback outlives the
/// stream it is registered on.
type StreamSlot = (
    pw::stream::StreamListener<Rc<RefCell<Shared>>>,
    pw::stream::StreamBox<'static>,
);

/// The three atomics the output thread publishes through, always passed together: the raw
/// heard counter (read by the worker's tail watch), the wall-clock-interpolated playhead
/// (read by `position()`), and the measured playhead-to-speaker latency in microseconds
/// (read by `Player::output_latency`, ADR-0053).
#[derive(Clone)]
struct Published {
    heard: Arc<AtomicU64>,
    /// The smoothed playhead; `heard` stays raw for the tail watch.
    position: Arc<AtomicU64>,
    /// The measured latency to the device, in microseconds.
    latency: Arc<AtomicU64>,
}

/// The worker-side handle. Every operation just posts a command; the output thread does
/// the work.
pub(crate) struct PipeWireOutput {
    tx: Option<Sender<Command>>,
    heard: Arc<AtomicU64>,
    /// The smoothed playhead `position()` reads; `heard` stays raw for the tail watch.
    position: Arc<AtomicU64>,
    /// The measured playhead-to-speaker latency in microseconds (ADR-0053).
    latency: Arc<AtomicU64>,
    epoch: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl PipeWireOutput {
    /// Spawns the output thread and connects to the session daemon. Returns Err when the
    /// daemon is unreachable, so the caller can fall back to another output engine.
    pub fn new(deck: Arc<Mutex<Deck>>, tx: Sender<Msg>) -> Result<Self, String> {
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (init_tx, init_rx) = std::sync::mpsc::channel();
        let heard = Arc::new(AtomicU64::new(0));
        let position = Arc::new(AtomicU64::new(0));
        let latency = Arc::new(AtomicU64::new(0));
        let epoch = Arc::new(AtomicU64::new(0));
        let thread = {
            let published = Published {
                heard: heard.clone(),
                position: position.clone(),
                latency: latency.clone(),
            };
            std::thread::Builder::new()
                .name("sb-audio-pipewire".into())
                .spawn(move || output_thread(cmd_rx, init_tx, deck, tx, published))
                .map_err(|e| format!("cannot start the PipeWire output thread: {e}"))?
        };
        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Some(cmd_tx),
                heard,
                position,
                latency,
                epoch,
                thread: Some(thread),
            }),
            Ok(Err(reason)) => {
                let _ = thread.join();
                Err(reason)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the PipeWire output thread exited during init".to_owned())
            }
        }
    }

    /// The smoothed playhead `position()` reads (output-timeline frames): the heard
    /// counter interpolated with the wall clock between process-callback boundaries.
    pub fn position(&self) -> Arc<AtomicU64> {
        self.position.clone()
    }

    /// The measured playhead-to-speaker latency in microseconds, as published by the
    /// output thread (ADR-0053).
    pub fn latency(&self) -> Arc<AtomicU64> {
        self.latency.clone()
    }

    fn send(&self, command: Command) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(command).is_ok())
    }
}

impl OutputEngine for PipeWireOutput {
    fn start(&mut self, rate: u32, channels: u16, lead_bytes: u64, play: bool) -> bool {
        let epoch = self.epoch.load(Ordering::SeqCst);
        self.heard.store(0, Ordering::Relaxed);
        self.position.store(0, Ordering::Relaxed);
        self.send(Command::Start {
            epoch,
            rate,
            channels,
            lead_bytes,
            play,
        })
    }

    fn set_playing(&mut self, play: bool) -> bool {
        self.send(Command::SetPlaying(play))
    }

    fn flush(&mut self) -> bool {
        self.send(Command::Flush)
    }

    fn heard_frames(&self, _rate: u32) -> Option<u64> {
        Some(self.heard.load(Ordering::Relaxed))
    }

    fn stop(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.send(Command::Stop);
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// None: every pump happens in the process callback on the output thread.
    fn block_output(&mut self) -> Option<&mut dyn BlockOutput> {
        None
    }

    /// None: the decoder thread only appends; the process callback pumps.
    fn decoder_output(&self) -> Option<DecoderOutput> {
        None
    }

    /// False: no completion message will arrive; heard frames reaching the tail end is itself
    /// the completion.
    fn end_of_stream(&mut self) -> bool {
        false
    }

    fn select_output(&mut self, route: OutputRoute) -> bool {
        self.send(Command::SelectOutput(route))
    }
}

impl Drop for PipeWireOutput {
    fn drop(&mut self) {
        let _ = self.send(Command::Stop);
        // Disconnecting the command channel makes the output thread quit its mainloop.
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The output thread body: owns every pipewire object. Sends the init result back, then
/// runs the mainloop until the command channel disconnects.
fn output_thread(
    cmd: Receiver<Command>,
    init: Sender<Result<(), String>>,
    deck: Arc<Mutex<Deck>>,
    tx: Sender<Msg>,
    published: Published,
) {
    pw::init();
    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(mainloop) => mainloop,
        Err(e) => {
            let _ = init.send(Err(format!("cannot create the PipeWire main loop: {e}")));
            return;
        }
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(context) => context,
        Err(e) => {
            let _ = init.send(Err(format!("cannot create the PipeWire context: {e}")));
            return;
        }
    };
    let core = match context.connect_rc(None) {
        Ok(core) => core,
        Err(e) => {
            let _ = init.send(Err(format!("cannot connect to the PipeWire daemon: {e}")));
            return;
        }
    };
    // Streams created per Start borrow the core inside the timer callback; PipeWire
    // objects live until this thread exits, so leaking the core handle is fine.
    let core: &'static pw::core::CoreRc = Box::leak(Box::new(core));
    if init.send(Ok(())).is_err() {
        return;
    }
    log::info!("PipeWire output engine connected to the session daemon");

    let shared = Rc::new(RefCell::new(Shared {
        epoch: 0,
        stride: 0,
        rate: 0,
        playing: false,
        flush_pending: false,
        announced: false,
        heard: 0.0,
        last_abs: 0,
        anchor: Instant::now(),
        anchor_heard: 0.0,
        streaming: false,
        started_at: None,
        pending: Vec::new(),
        route: OutputRoute::default(),
        rebase: false,
        routed: false,
        fallback_pending: false,
    }));
    let slot: Rc<RefCell<Option<StreamSlot>>> = Rc::new(RefCell::new(None));

    let timer = {
        let ml = mainloop.clone();
        let shared = shared.clone();
        let slot = slot.clone();
        let deck = deck.clone();
        let tx = tx.clone();
        let published = published.clone();
        mainloop.loop_().add_timer(move |_expirations| {
            loop {
                match cmd.try_recv() {
                    Ok(command) => {
                        handle_command(command, core, &shared, &slot, &deck, &tx, &published)
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // The worker dropped the engine: tear down and quit.
                        *slot.borrow_mut() = None;
                        ml.quit();
                        break;
                    }
                }
            }
            // Startup watchdog: a rejected param offer can leave the stream stuck in
            // Paused forever (no error, no audio). Fail loudly instead so the opt-out
            // (SB_PIPEWIRE_BUFFERS=0) is discoverable.
            let stalled = {
                let s = shared.borrow();
                s.started_at
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(5) && !s.streaming)
            };
            if stalled && slot.borrow().is_some() {
                if shared.borrow().routed {
                    // ADR-0052: a routed stream that never starts falls back to the
                    // default routing instead of failing the track.
                    let mut s = shared.borrow_mut();
                    s.fallback_pending = true;
                    s.started_at = None;
                } else {
                    *slot.borrow_mut() = None;
                    let epoch = shared.borrow().epoch;
                    shared.borrow_mut().started_at = None;
                    let _ = tx.send(Msg::OutputError {
                        epoch,
                        reason: "stream did not reach Streaming within 5 s; if SB_PIPEWIRE_BUFFERS is set, try SB_PIPEWIRE_BUFFERS=0".into(),
                    });
                }
            }
            // ADR-0052 fallback, performed on the timer, outside any stream callback.
            if shared.borrow().fallback_pending && slot.borrow().is_some() {
                shared.borrow_mut().fallback_pending = false;
                fallback_to_default(
                    core,
                    &shared,
                    &slot,
                    &deck,
                    &tx,
                    &published,
                    "the selected output failed",
                );
            }
            if let Some((_, stream)) = &*slot.borrow() {
                refresh_heard(stream, &shared, &published);
            }
        })
    };
    timer
        .update_timer(Some(POLL), Some(POLL))
        .into_sync_result()
        .expect("arm the poll timer");
    mainloop.run();
}

/// Applies one command from the worker. Runs on the output thread.
fn handle_command(
    command: Command,
    core: &'static pw::core::CoreRc,
    shared: &Rc<RefCell<Shared>>,
    slot: &Rc<RefCell<Option<StreamSlot>>>,
    deck: &Arc<Mutex<Deck>>,
    tx: &Sender<Msg>,
    published: &Published,
) {
    match command {
        Command::Start {
            epoch,
            rate,
            channels,
            lead_bytes,
            play,
        } => {
            *slot.borrow_mut() = None;
            let route = {
                let mut s = shared.borrow_mut();
                s.epoch = epoch;
                s.stride = 4 * usize::from(channels);
                s.rate = rate;
                s.playing = play;
                s.flush_pending = false;
                s.announced = false;
                s.heard = 0.0;
                s.last_abs = 0;
                s.anchor = Instant::now();
                s.anchor_heard = 0.0;
                s.streaming = false;
                s.started_at = Some(Instant::now());
                s.pending.clear();
                s.rebase = false;
                s.routed = s.route.node_name.is_some();
                s.fallback_pending = false;
                s.route.clone()
            };
            published.heard.store(0, Ordering::Relaxed);
            published.position.store(0, Ordering::Relaxed);
            // Until the stream reports its clock, publish the estimate from the buffer
            // configuration: the requested quantum at the stream rate (an estimate, as
            // `Player::output_latency` documents; the measured delay replaces it at the
            // first clock report).
            if rate > 0 {
                published.latency.store(
                    u64::from(requested_quantum()) * 1_000_000 / u64::from(rate),
                    Ordering::Relaxed,
                );
            }
            log::debug!(
                "PipeWire start: {rate} Hz, {channels} ch, lead {lead_bytes} B, play={play}"
            );
            match open_stream(core, rate, channels, shared, deck, tx, published) {
                Ok(stream) => *slot.borrow_mut() = Some(stream),
                Err(reason) => {
                    if route.node_name.is_some() {
                        // ADR-0052: a stale or broken selected route must not fail the
                        // load; play on the default routing and report a notice.
                        log::warn!(
                            "PipeWire output: {reason}; falling back to the default routing"
                        );
                        fallback_to_default(
                            core,
                            shared,
                            slot,
                            deck,
                            tx,
                            published,
                            &format!("cannot open the selected output: {reason}"),
                        );
                    } else {
                        log::warn!("PipeWire output: {reason}");
                        let _ = tx.send(Msg::OutputError { epoch, reason });
                    }
                }
            }
        }
        Command::SetPlaying(play) => shared.borrow_mut().playing = play,
        Command::Flush => shared.borrow_mut().flush_pending = true,
        Command::SelectOutput(route) => {
            let (rate, channels, active) = {
                let s = shared.borrow();
                (s.rate, (s.stride / 4) as u16, slot.borrow().is_some())
            };
            shared.borrow_mut().route = route.clone();
            if !active || rate == 0 {
                // No stream running: recorded, and the next Start applies it.
                return;
            }
            // Reopen on the new route, preserving the deck timeline: the epoch, heard
            // counter, wall-clock anchor, pending block suffix, announced flag and any
            // pending flush all stay; only the stream clock is re-based (see rebase).
            *slot.borrow_mut() = None;
            {
                let mut s = shared.borrow_mut();
                s.routed = route.node_name.is_some();
                s.streaming = false;
                s.started_at = Some(Instant::now());
                s.rebase = true;
            }
            log::debug!("PipeWire output switch: {route:?}");
            match open_stream(core, rate, channels, shared, deck, tx, published) {
                Ok(stream) => *slot.borrow_mut() = Some(stream),
                Err(reason) => {
                    log::warn!("PipeWire output switch failed: {reason}");
                    fallback_to_default(
                        core,
                        shared,
                        slot,
                        deck,
                        tx,
                        published,
                        &format!("cannot switch output: {reason}"),
                    );
                }
            }
        }
        Command::Stop => {
            *slot.borrow_mut() = None;
            let mut s = shared.borrow_mut();
            s.playing = false;
            s.flush_pending = false;
            s.streaming = false;
            s.started_at = None;
            s.pending.clear();
            s.routed = false;
            s.fallback_pending = false;
        }
    }
}

/// Reopens the stream on the default routing after a routed stream failed (ADR-0052):
/// playback continues on the default output and the failure arrives as an
/// `AdapterEvent::OutputError` notice, not a track failure. When even the default
/// routing cannot open, posts `Msg::OutputError` so the worker fails the track. Runs on
/// the output thread, outside any stream callback.
fn fallback_to_default(
    core: &'static pw::core::CoreRc,
    shared: &Rc<RefCell<Shared>>,
    slot: &Rc<RefCell<Option<StreamSlot>>>,
    deck: &Arc<Mutex<Deck>>,
    tx: &Sender<Msg>,
    published: &Published,
    reason: &str,
) {
    *slot.borrow_mut() = None;
    let (rate, channels, epoch) = {
        let mut s = shared.borrow_mut();
        s.route = OutputRoute::default();
        s.routed = false;
        s.streaming = false;
        s.started_at = Some(Instant::now());
        s.rebase = true;
        (s.rate, (s.stride / 4) as u16, s.epoch)
    };
    if rate == 0 {
        return;
    }
    // The shared route was reset to the default above; open_stream reads it from there.
    match open_stream(core, rate, channels, shared, deck, tx, published) {
        Ok(stream) => {
            *slot.borrow_mut() = Some(stream);
            let _ = tx.send(Msg::OutputNotice {
                reason: format!("{reason}; back on the default output"),
            });
        }
        Err(e) => {
            let _ = tx.send(Msg::OutputError { epoch, reason: e });
        }
    }
}

/// Creates the stream on `rate`/`channels`, registers its callbacks and connects it to
/// the selected output route (ADR-0052): the default sink when the route names no node.
/// Everything created here stays on the output thread.
fn open_stream(
    core: &'static pw::core::CoreRc,
    rate: u32,
    channels: u16,
    shared: &Rc<RefCell<Shared>>,
    deck: &Arc<Mutex<Deck>>,
    tx: &Sender<Msg>,
    published: &Published,
) -> Result<StreamSlot, String> {
    // The selected route lives in the shared state; every caller updates it before
    // opening (ADR-0052).
    let route = shared.borrow().route.clone();
    let quantum = requested_quantum();
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_ROLE => "Music",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::AUDIO_CHANNELS => channels.to_string(),
        *pw::keys::NODE_NAME => "samplebrowser",
        *pw::keys::NODE_LATENCY => format!("{quantum}/{rate}"),
    };
    // ADR-0052: route by the sink's node *name* — a numeric id is ignored by the session
    // manager (silent-probe finding, 2027-01-01). The key literal "target.object" is
    // PW_KEY_TARGET_OBJECT; pipewire-rs gates that constant behind a version feature.
    if let Some(node_name) = &route.node_name {
        props.insert("target.object", node_name.as_str());
    }
    if let Some(positions) = &route.positions {
        props.insert("audio.position", format!("[ {} ]", positions.join(", ")));
    }
    let stream = pw::stream::StreamBox::new(core, "samplebrowser", props)
        .map_err(|e| format!("cannot create the stream: {e}"))?;

    let listener = {
        let state_tx = tx.clone();
        let process_deck = deck.clone();
        let process_tx = tx.clone();
        let process_published = published.clone();
        stream
            .add_local_listener_with_user_data(shared.clone())
            .state_changed(move |_, s: &mut Rc<RefCell<Shared>>, old, new| {
                log::debug!("PipeWire stream state: {old:?} -> {new:?}");
                s.borrow_mut().streaming = matches!(new, pw::stream::StreamState::Streaming);
                match &new {
                    pw::stream::StreamState::Error(reason) => {
                        let (epoch, routed) = {
                            let s = s.borrow();
                            (s.epoch, s.routed)
                        };
                        if routed {
                            // ADR-0052: a routed stream that fails falls back to the
                            // default routing; the poll timer reopens outside this
                            // callback (dropping a stream inside its own callback is
                            // unsafe).
                            s.borrow_mut().fallback_pending = true;
                        } else {
                            let _ = state_tx.send(Msg::OutputError {
                                epoch,
                                reason: reason.clone(),
                            });
                        }
                    }
                    pw::stream::StreamState::Streaming => {
                        // The graph runs: announce like the first process callback.
                        announce(s, &state_tx);
                    }
                    _ => {}
                }
            })
            .process(move |stream, s: &mut Rc<RefCell<Shared>>| {
                process(stream, s, &process_deck, &process_tx, &process_published);
            })
            .register()
            .map_err(|e| format!("cannot register the stream listener: {e}"))?
    };

    // Format param: F32 interleaved at the source rate and channel count; the graph
    // converts to the device format, as audioconvert/audioresample did.
    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
    audio_info.set_rate(rate);
    audio_info.set_channels(u32::from(channels));
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    if channels == 1 {
        position[0] = spa_sys::SPA_AUDIO_CHANNEL_FC;
    } else {
        position[0] = spa_sys::SPA_AUDIO_CHANNEL_FL;
        if channels >= 2 {
            position[1] = spa_sys::SPA_AUDIO_CHANNEL_FR;
        }
    }
    // ADR-0052: a selected channel pair overrides the leading channels' positions; a mono
    // stream takes the pair's first channel. Channels beyond the pair keep the defaults.
    if let Some(positions) = &route.positions {
        for (i, name) in positions.iter().enumerate().take(usize::from(channels)) {
            match channel_id(name) {
                Some(id) => position[i] = id,
                None => log::warn!("unknown channel position {name:?}; keeping the default"),
            }
        }
    }
    audio_info.set_position(position);

    let values: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(pw::spa::pod::Object {
            type_: spa_sys::SPA_TYPE_OBJECT_Format,
            id: spa_sys::SPA_PARAM_EnumFormat,
            properties: audio_info.into(),
        }),
    )
    .map_err(|e| format!("cannot serialize the format param: {e:?}"))?
    .0
    .into_inner();

    // The pod is a borrowed view over `values`; connect copies the params. RT_PROCESS is
    // deliberately not set: it would invoke the process callback from the realtime data
    // thread, concurrently with the mainloop timer, and every shared state here is
    // single-threaded (Rc<RefCell<_>>). Without it the process callback runs on the
    // mainloop, serialized with the command timer.
    let mut params: Vec<&Pod> = vec![Pod::from_bytes(&values).expect("a serialized pod")];

    // Offer an explicit buffer configuration: without a Buffers param the daemon
    // negotiates none (pw-dump shows none) and falls back to a default that held ~48
    // quanta (~256 ms) per process callback on the ADR-0039 spike chain, so seeks waited
    // up to a full buffer before taking effect. The offer keeps the callback on a
    // ~10 ms boundary. SB_PIPEWIRE_BUFFERS=<frames per buffer> overrides the size,
    // SB_PIPEWIRE_BUFFERS=0 disables the offer (daemon default).
    let buffers_values: Vec<u8>;
    let frames = std::env::var("SB_PIPEWIRE_BUFFERS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(512);
    if frames > 0 {
        let stride = 4 * u64::from(channels);
        let size = frames * stride;
        buffers_values = pw::spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &pw::spa::pod::Value::Object(pw::spa::pod::Object {
                type_: spa_sys::SPA_TYPE_OBJECT_ParamBuffers,
                id: spa_sys::SPA_PARAM_Buffers,
                properties: vec![
                    pw::spa::pod::Property::new(
                        spa_sys::SPA_PARAM_BUFFERS_buffers,
                        pw::spa::pod::Value::Int(16),
                    ),
                    pw::spa::pod::Property::new(
                        spa_sys::SPA_PARAM_BUFFERS_blocks,
                        pw::spa::pod::Value::Int(1),
                    ),
                    pw::spa::pod::Property::new(
                        spa_sys::SPA_PARAM_BUFFERS_size,
                        pw::spa::pod::Value::Int(size as i32),
                    ),
                    pw::spa::pod::Property::new(
                        spa_sys::SPA_PARAM_BUFFERS_stride,
                        pw::spa::pod::Value::Int(stride as i32),
                    ),
                    pw::spa::pod::Property::new(
                        spa_sys::SPA_PARAM_BUFFERS_align,
                        pw::spa::pod::Value::Int(16),
                    ),
                ],
            }),
        )
        .map_err(|e| format!("cannot serialize the buffers param: {e:?}"))?
        .0
        .into_inner();
        params.push(Pod::from_bytes(&buffers_values).expect("a serialized pod"));
        log::debug!("PipeWire buffers: {frames} frames/buffer x 16 buffers, stride {stride}");
    }

    stream
        .connect(
            spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("cannot connect the stream: {e}"))?;
    Ok((listener, stream))
}

/// Posts the initial `Msg::Flushed` for the current stream, once: the output is running,
/// which completes the worker's opening flush.
fn announce(shared: &Rc<RefCell<Shared>>, tx: &Sender<Msg>) {
    let epoch = {
        let mut s = shared.borrow_mut();
        if s.announced {
            return;
        }
        s.announced = true;
        s.epoch
    };
    let _ = tx.send(Msg::Flushed { epoch });
}

/// The pull-model pump: the server dequeued a buffer and asks for data. Applies a pending
/// flush at this buffer boundary, fills the buffer from the deck, and publishes the heard
/// frames. Runs on the output thread.
fn process(
    stream: &pw::stream::Stream,
    shared: &mut Rc<RefCell<Shared>>,
    deck: &Arc<Mutex<Deck>>,
    tx: &Sender<Msg>,
    published: &Published,
) {
    // A pending flush is applied at this buffer boundary: the feed jumps to its target
    // and the heard timeline restarts. Already-queued old audio plays out, bounded by the
    // negotiated buffering.
    if shared.borrow().flush_pending {
        let abs = stream.time().map_or(0, |t| t.ticks() as i64 - t.delay());
        {
            let mut s = shared.borrow_mut();
            s.flush_pending = false;
            s.pending.clear();
            s.heard = 0.0;
            s.last_abs = abs;
            s.anchor = Instant::now();
            s.anchor_heard = 0.0;
        }
        published.heard.store(0, Ordering::Relaxed);
        published.position.store(0, Ordering::Relaxed);
        deck::lock(deck).apply_flush();
        let epoch = shared.borrow().epoch;
        let _ = tx.send(Msg::Flushed { epoch });
    }

    let Some(mut buffer) = stream.dequeue_buffer() else {
        return; // underrun: no buffer available this cycle
    };
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let Some(slice) = data.data() else {
        return;
    };
    let capacity = slice.len();
    let (playing, stride) = {
        let s = shared.borrow();
        (s.playing, s.stride)
    };
    if capacity == 0 || stride == 0 {
        return;
    }

    // The pending suffix of a block split at the previous buffer boundary goes first, so
    // the block stays sample-continuous across the two buffers.
    let mut written = {
        let mut s = shared.borrow_mut();
        let pending = std::mem::take(&mut s.pending);
        let bytes = (pending.len() * 4).min(capacity) / stride * stride;
        write_samples(&mut slice[..bytes], &pending[..bytes / 4]);
        if bytes < pending.len() * 4 {
            s.pending.extend_from_slice(&pending[bytes / 4..]);
        }
        bytes
    };

    if playing {
        let mut deck = deck::lock(deck);
        deck.live = true;
        let mut s = shared.borrow_mut();
        let mut out = PwBlockOutput {
            data: &mut slice[written..],
            written: 0,
            stride,
            pending: &mut s.pending,
        };
        deck.pump(&mut out);
        written += out.written;
    }

    // Silence-fill the rest: paused, starved or at the tail the buffer plays out silent,
    // which keeps the stream clock regular (it runs on wall time).
    slice[written..].fill(0);
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = stride as i32;
    *chunk.size_mut() = capacity as u32;

    refresh_heard(stream, shared, published);
    announce(shared, tx);
}

/// Integrates the stream clock into the published heard frames and the smoothed playhead.
/// Called from the poll timer and the process callback, both on the output thread. While
/// paused the published frames freeze; the absolute clock keeps tracking so a resume
/// continues seamlessly. The raw counter stays authoritative for the worker's tail watch;
/// the playhead atomic additionally interpolates the wall clock between callback
/// boundaries (see `due`). Tick deltas are scaled into stream frames by `frames_per_tick`:
/// `pw_time` ticks run at the graph clock rate, not the stream rate.
fn refresh_heard(stream: &pw::stream::Stream, shared: &Rc<RefCell<Shared>>, published: &Published) {
    let Ok(t) = stream.time() else {
        return;
    };
    // The measured playhead-to-speaker latency (ADR-0053): the stream clock's delay to
    // the device — the time until the audio at the stream's current position is presented
    // — converted with the tick rate. It excludes the queued buffers, which the heard
    // counter's own compensation already accounts for.
    published
        .latency
        .store(latency_micros(t.delay(), t.rate()), Ordering::Relaxed);
    let abs = t.ticks() as i64 - t.delay();
    let mut s = shared.borrow_mut();
    if s.rebase {
        // The stream was reopened on a new output route (ADR-0052): its clock restarted,
        // so adopt the new absolute time without integrating a delta across the swap.
        // Heard frames stay monotonic and the playhead keeps its anchor.
        s.rebase = false;
        s.last_abs = abs;
        s.anchor = Instant::now();
        s.anchor_heard = s.heard;
    } else if abs != s.last_abs {
        if s.playing {
            let ticks = (abs - s.last_abs).max(0) as f64;
            s.heard += ticks * frames_per_tick(s.rate, t.rate());
        }
        s.last_abs = abs;
        // A new process-callback boundary: re-anchor the wall-clock estimate at the
        // raw counter, which is exact here.
        s.anchor = Instant::now();
        s.anchor_heard = s.heard;
    }
    published.heard.store(s.heard as u64, Ordering::Relaxed);
    published.position.store(due(&s), Ordering::Relaxed);
}

/// Writes interleaved f32 samples as little-endian bytes.
fn write_samples(into: &mut [u8], samples: &[f32]) {
    let (chunks, _) = into.as_chunks_mut::<4>();
    for (chunk, sample) in chunks.iter_mut().zip(samples) {
        *chunk = sample.to_le_bytes();
    }
}

/// The PipeWire engine's block sink: writes pumped blocks into one dequeued buffer.
///
/// A block that does not fit in the remaining space is split at the buffer boundary: the
/// fitting prefix is written, the suffix is kept in `pending` for the next buffer, and
/// the block is accepted so the deck advances past it exactly once. Every buffer is
/// therefore filled completely and playback stays sample-continuous; a block is never
/// partially written and then refused, which would duplicate audio. Refused (false) only
/// when the buffer is already full, which stops the pump.
struct PwBlockOutput<'a> {
    data: &'a mut [u8],
    written: usize,
    stride: usize,
    pending: &'a mut Vec<f32>,
}

impl BlockOutput for PwBlockOutput<'_> {
    fn level_bytes(&self) -> u64 {
        self.written as u64
    }

    fn target_level_bytes(&self, _deck_lead: u64) -> u64 {
        // One pump fills exactly this buffer.
        self.data.len() as u64
    }

    fn push_block(&mut self, _out_frame: u64, _frames: u64, _rate: u32, samples: &[f32]) -> bool {
        let space = self.data.len() - self.written;
        if space == 0 {
            // Buffer full: the deck retries the block on the next callback.
            return false;
        }
        let bytes = samples.len() * 4;
        let n = bytes.min(space) / self.stride * self.stride;
        if n == 0 {
            return false;
        }
        write_samples(
            &mut self.data[self.written..self.written + n],
            &samples[..n / 4],
        );
        self.written += n;
        if n < bytes {
            // Split at the buffer boundary: the suffix goes first into the next buffer,
            // so the block is neither duplicated nor lost.
            self.pending.extend_from_slice(&samples[n / 4..]);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick_rate(num: u32, denom: u32) -> spa::utils::Fraction {
        spa::utils::Fraction { num, denom }
    }

    #[test]
    fn ticks_scale_into_stream_frames_at_the_graph_clock_rate() {
        // A 48 kHz graph (clock.allowed-rates [48000]) resamples every other stream rate.
        assert_eq!(frames_per_tick(48_000, tick_rate(1, 48_000)), 1.0);
        assert_eq!(frames_per_tick(96_000, tick_rate(1, 48_000)), 2.0);
        assert_eq!(frames_per_tick(44_100, tick_rate(1, 48_000)), 0.91875);
        // A graph running at the stream rate needs no scaling.
        assert_eq!(frames_per_tick(96_000, tick_rate(1, 96_000)), 1.0);
    }

    #[test]
    fn an_unusable_tick_rate_falls_back_to_counting_ticks_as_frames() {
        assert_eq!(frames_per_tick(96_000, tick_rate(0, 48_000)), 1.0);
        assert_eq!(frames_per_tick(96_000, tick_rate(1, 0)), 1.0);
    }

    #[test]
    fn the_measured_latency_converts_delay_ticks_with_the_tick_rate() {
        // 256 ticks at 1/48000 is 5.33 ms; at 1/96000 (a 96 kHz graph) half that.
        assert_eq!(latency_micros(256, tick_rate(1, 48_000)), 5333);
        assert_eq!(latency_micros(256, tick_rate(1, 96_000)), 2666);
        assert_eq!(latency_micros(48_000, tick_rate(1, 48_000)), 1_000_000);
    }

    #[test]
    fn an_unusable_delay_reads_as_zero_latency() {
        assert_eq!(latency_micros(0, tick_rate(1, 48_000)), 0);
        assert_eq!(latency_micros(-256, tick_rate(1, 48_000)), 0);
        assert_eq!(latency_micros(256, tick_rate(0, 48_000)), 0);
        assert_eq!(latency_micros(256, tick_rate(1, 0)), 0);
    }
}

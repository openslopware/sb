//! The worker thread: owns the output engine, the decode handles and the lifecycle state
//! machine. Commands and messages arrive on one channel and are handled in order, so a message
//! posted before a state change is always handled before anything that change causes.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sb_core::{AdapterEvent, EventSink, Frame, Region, ScrubFeel};
use sb_decode::Engine;

use crate::deck::{self, Deck, Feed, Playhead};
use crate::decoder::{self, DecoderHandle};
use crate::output::OutputEngine;
#[cfg(feature = "pipewire-output")]
use crate::output_devices::OutputRoute;

/// How often the worker checks whether the tail of the file has been heard.
const TAIL_POLL: Duration = Duration::from_millis(5);
/// A starved sink stops advancing its position short of the end on some backends. Must
/// comfortably exceed the engine's heard-update period: the PipeWire engine only refreshes
/// its heard counter at process-callback boundaries, which the negotiated buffering can
/// hold ~256 ms apart (ADR-0039 spike), so a shorter stall window fires mid-gap and cuts
/// the tail early.
const TAIL_STALL: Duration = Duration::from_millis(600);

pub(crate) enum Msg {
    Load {
        seq: u64,
        generation: u64,
        path: PathBuf,
        play: bool,
    },
    Command {
        seq: u64,
        command: Command,
    },
    /// The decode produced its format (its first `begin`): rate, channels, length estimate.
    DecoderFormat {
        generation: u64,
        rate: u32,
        channels: u16,
        estimate: Option<u64>,
    },
    /// The decode finished: `Ok`, or the error to report as `PlayerError`.
    DecoderDone {
        generation: u64,
        result: Result<(), String>,
    },
    /// A heard-frames engine (PipeWire, fake) applied a flush (or started streaming):
    /// completes the opening or a seek flush.
    #[cfg(any(feature = "pipewire-output", feature = "fake-output"))]
    Flushed {
        epoch: u64,
    },
    /// The PipeWire output failed mid-session (only it posts this; the fake engine
    /// cannot fail mid-session).
    #[cfg(feature = "pipewire-output")]
    OutputError {
        epoch: u64,
        reason: String,
    },
    /// A non-fatal output notice (ADR-0052): a selection failed and the engine fell back
    /// to the default routing. Reported as `AdapterEvent::OutputError` without failing
    /// the track.
    #[cfg(feature = "pipewire-output")]
    OutputNotice {
        reason: String,
    },
    /// Selects the output route (ADR-0052); forwarded to the engine in every phase, so
    /// the next start applies it too. Carries no sequence number: it does not touch the
    /// playhead. Only the PipeWire build constructs it (the fake engine has no
    /// selectable outputs).
    #[cfg(feature = "pipewire-output")]
    SelectOutput(OutputRoute),
    /// The feed reached the end of the file with no loop region.
    Tail,
    Shutdown,
}

/// Transport commands for the loaded file.
pub(crate) enum Command {
    Play,
    Pause,
    Stop,
    Seek(Frame),
    SetLoop(Option<Region>),
    SetRate(f32),
    Hold {
        region: Region,
        from: Frame,
        crossfade: u64,
    },
    Release,
    Scrub {
        target: Frame,
        velocity: f32,
        feel: ScrubFeel,
    },
    ScrubEnd(Duration),
}

/// Emits events only for the newest load. `AudioPlayer::load` advances the generation under the
/// same lock, so once `load` returns no event for a replaced file can be emitted.
pub(crate) struct Gate {
    current: Mutex<u64>,
    sink: EventSink,
}

impl Gate {
    pub fn new(sink: EventSink) -> Self {
        Self {
            current: Mutex::new(0),
            sink,
        }
    }

    pub fn advance(&self) -> u64 {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        *current += 1;
        *current
    }

    fn emit(&self, generation: u64, event: AdapterEvent) {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if *current == generation {
            self.sink.emit(event);
        }
    }

    /// Emits an event that is not scoped to a load generation (ADR-0052 output notices).
    #[cfg(feature = "pipewire-output")]
    pub fn emit_unscoped(&self, event: AdapterEvent) {
        self.sink.emit(event);
    }

    /// The sink, for handles that emit through the same event path (ADR-0052).
    pub fn sink(&self) -> EventSink {
        self.sink.clone()
    }
}

#[derive(Clone)]
struct Track {
    generation: u64,
    path: PathBuf,
}

enum Phase {
    Idle,
    /// Decoding has started; the output waits for the decoder's format.
    Opening(Opening),
    Open(Open),
    /// `PlayerError` was reported; commands are ignored until the next load.
    Failed,
}

struct Opening {
    track: Track,
    decoder: DecoderHandle,
    play: bool,
    seek: Option<Frame>,
}

struct Open {
    track: Track,
    /// Dropped once decoding completes.
    decoder: Option<DecoderHandle>,
    rate: u32,
    estimate: Option<u64>,
    playing: bool,
    /// `Loaded` was emitted (when the output first started).
    announced: bool,
    flush: Flush,
    end: End,
}

/// An output flush (or the initial start) is complete when the engine reports it
/// (`Msg::Flushed`). Seeks arriving meanwhile coalesce into `queued`: the newest wins.
enum Flush {
    Idle,
    InFlight { queued: Option<Frame> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Feeding,
    /// The engine was signalled end-of-stream; completion arrives as an output message once
    /// it has rendered everything.
    Draining,
    /// `PlaybackEnded` was emitted.
    Ended,
}

pub(crate) struct Worker {
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    deck: Arc<Mutex<Deck>>,
    gate: Arc<Gate>,
    output: Box<dyn OutputEngine>,
    /// Decode backends, tried in order (ADR-0038): the pure-Rust symphonia engine first; the
    /// fallback slot stays for a future second backend (ADR-0045 retired the GStreamer one).
    primary: Engine,
    fallback: Option<Engine>,
    phase: Phase,
    /// Sequence number of the last command handled.
    seq: u64,
    /// Last heard output frame and when it last changed, while waiting for the tail.
    tail_watch: Option<(u64, Instant)>,
}

impl Worker {
    pub fn new(
        rx: Receiver<Msg>,
        tx: Sender<Msg>,
        deck: Arc<Mutex<Deck>>,
        gate: Arc<Gate>,
        output: Box<dyn OutputEngine>,
        primary: Engine,
        fallback: Option<Engine>,
    ) -> Self {
        Self {
            rx,
            tx,
            deck,
            gate,
            output,
            primary,
            fallback,
            phase: Phase::Idle,
            seq: 0,
            tail_watch: None,
        }
    }

    pub fn run(mut self) {
        loop {
            let msg = if self.awaiting_tail() {
                match self.rx.recv_timeout(TAIL_POLL) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match self.rx.recv() {
                    Ok(msg) => Some(msg),
                    Err(_) => break,
                }
            };
            match msg {
                Some(Msg::Shutdown) => break,
                Some(Msg::Load {
                    seq,
                    generation,
                    path,
                    play,
                }) => {
                    self.seq = seq;
                    self.load(Track { generation, path }, play);
                }
                Some(Msg::Command { seq, command }) => {
                    self.seq = seq;
                    self.command(command);
                }
                Some(Msg::DecoderFormat {
                    generation,
                    rate,
                    channels,
                    estimate,
                }) => self.decoder_format(generation, rate, channels, estimate),
                Some(Msg::DecoderDone { generation, result }) => {
                    self.decoder_done(generation, result)
                }
                #[cfg(any(feature = "pipewire-output", feature = "fake-output"))]
                Some(Msg::Flushed { epoch }) if epoch == self.output.epoch() => {
                    self.flush_done();
                }
                #[cfg(feature = "pipewire-output")]
                Some(Msg::OutputError { epoch, reason }) if epoch == self.output.epoch() => {
                    if let Some(track) = self.current_track().cloned() {
                        self.fail(&track, &format!("audio output: {reason}"));
                    }
                }
                #[cfg(feature = "pipewire-output")]
                Some(Msg::OutputNotice { reason }) => {
                    self.gate
                        .emit_unscoped(AdapterEvent::OutputError { message: reason });
                }
                #[cfg(feature = "pipewire-output")]
                Some(Msg::SelectOutput(route)) => {
                    self.output.select_output(route);
                }
                Some(_) | None => {}
            }
            self.check_tail();
            self.settle_playhead();
        }
        self.phase = Phase::Idle;
        self.output.stop();
    }

    fn deck(&self) -> std::sync::MutexGuard<'_, Deck> {
        deck::lock(&self.deck)
    }

    fn command(&mut self, command: Command) {
        match &mut self.phase {
            Phase::Idle | Phase::Failed => {
                let seq = self.seq;
                self.deck().set_playhead_if_current(seq, Playhead::Unloaded);
            }
            Phase::Opening(opening) => match command {
                Command::Play => opening.play = true,
                Command::Pause => opening.play = false,
                Command::Stop => {
                    opening.play = false;
                    opening.seek = Some(Frame(0));
                    let mut deck = deck::lock(&self.deck);
                    deck.end_hold();
                    deck.end_scrub();
                }
                Command::Seek(to) => opening.seek = Some(to),
                Command::SetLoop(region) => deck::lock(&self.deck).loop_region = region,
                Command::SetRate(rate) => deck::lock(&self.deck).set_rate(f64::from(rate)),
                Command::Hold {
                    region,
                    from,
                    crossfade,
                } => {
                    opening.play = true;
                    let mut deck = deck::lock(&self.deck);
                    if let Some(to) = opening.seek {
                        let speed = deck.rate();
                        deck.feed = Feed::at(to.0, speed);
                    }
                    deck.start_hold(region, from, crossfade);
                    opening.seek = Some(Frame(deck.feed.cursor()));
                }
                Command::Release => {
                    let mut deck = deck::lock(&self.deck);
                    if deck.release() {
                        opening.play = true;
                        opening.seek = Some(Frame(deck.feed.cursor()));
                    }
                }
                Command::Scrub {
                    target,
                    velocity,
                    feel,
                } => {
                    opening.play = true;
                    deck::lock(&self.deck).scrub(target, velocity, feel, false);
                }
                Command::ScrubEnd(spin_up) => {
                    let mut deck = deck::lock(&self.deck);
                    let frames = frames_of(spin_up, deck.pcm.rate);
                    deck.scrub_end(frames);
                }
            },
            Phase::Open(open) => open.command(command, &mut *self.output, &self.deck),
        }
    }

    fn load(&mut self, track: Track, play: bool) {
        self.output.stop();
        // Dropping the old phase cancels and joins its decode thread before the deck changes hands.
        self.phase = Phase::Idle;
        self.tail_watch = None;
        self.deck().reset(track.generation);
        match decoder::start(
            &track.path,
            track.generation,
            self.deck.clone(),
            self.output.decoder_output(),
            self.tx.clone(),
            &self.primary,
            self.fallback.as_ref(),
        ) {
            Ok(handle) => {
                self.phase = Phase::Opening(Opening {
                    track,
                    decoder: handle,
                    play,
                    seek: None,
                });
            }
            Err(reason) => self.fail(&track, &reason),
        }
    }

    fn current_track(&self) -> Option<&Track> {
        match &self.phase {
            Phase::Opening(o) => Some(&o.track),
            Phase::Open(o) => Some(&o.track),
            Phase::Idle | Phase::Failed => None,
        }
    }

    fn fail(&mut self, track: &Track, reason: &str) {
        log::warn!("{}: {reason}", track.path.display());
        self.output.stop();
        self.phase = Phase::Failed;
        let seq = self.seq;
        self.deck().set_playhead_if_current(seq, Playhead::Unloaded);
        self.gate.emit(
            track.generation,
            AdapterEvent::PlayerError {
                path: track.path.clone(),
                message: reason.to_owned(),
            },
        );
    }

    /// The decode produced its format: start the output on it.
    fn decoder_format(&mut self, generation: u64, rate: u32, channels: u16, estimate: Option<u64>) {
        if self.current_track().map(|t| t.generation) != Some(generation) {
            return;
        }
        if !matches!(self.phase, Phase::Opening(_)) {
            return;
        }
        self.open(rate, channels, estimate);
    }

    /// The decode finished: mark the PCM complete, or report the failure.
    fn decoder_done(&mut self, generation: u64, result: Result<(), String>) {
        if self.current_track().map(|t| t.generation) != Some(generation) {
            return;
        }
        match result {
            Ok(()) => {
                let mut deck = deck::lock(&self.deck);
                deck.pcm.finish();
                if deck.live
                    && let Some(out) = self.output.block_output()
                {
                    deck.pump(out);
                }
                // Dropped after the deck guard: joining the decode thread must not deadlock
                // against a sink waiting for the deck lock.
                drop(deck);
                if let Phase::Open(open) = &mut self.phase {
                    open.decoder = None;
                }
            }
            Err(reason) => {
                if let Some(track) = self.current_track().cloned() {
                    self.fail(&track, &reason);
                }
            }
        }
    }

    /// The decode produced its format and length estimate, so start the output.
    fn open(&mut self, rate: u32, channels: u16, estimate: Option<u64>) {
        let Phase::Opening(opening) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        let lead_bytes = {
            let mut deck = self.deck();
            // An empty file never delivers a block to fix the format.
            deck.append(rate, channels, std::iter::empty());
            let length = deck.length(estimate);
            let start = opening.seek.map_or(0, |f| clamp(f, length).0);
            let speed = deck.rate();
            deck.feed = Feed::at(start, speed);
            deck.lead_bytes()
        };
        if !self.output.start(rate, channels, lead_bytes, opening.play) {
            return self.fail(&opening.track, "the audio output refused the stream");
        }
        self.phase = Phase::Open(Open {
            track: opening.track,
            decoder: Some(opening.decoder),
            rate,
            estimate,
            playing: opening.play,
            announced: false,
            flush: Flush::InFlight { queued: None },
            end: End::Feeding,
        });
    }

    /// An output flush (the initial start or a seek) completed: finish `Flush::InFlight`,
    /// apply a coalesced queued seek, and announce the load once. Called by the engines'
    /// `Msg::Flushed`.
    fn flush_done(&mut self) {
        let Phase::Open(open) = &mut self.phase else {
            return;
        };
        if let Flush::InFlight { queued } = open.flush {
            open.flush = Flush::Idle;
            if let Some(to) = queued {
                open.start_flush(to, &mut *self.output, &self.deck);
            }
        }
        if !open.announced {
            open.announced = true;
            let frames = deck::lock(&self.deck).length(open.estimate);
            self.gate.emit(
                open.track.generation,
                AdapterEvent::Loaded {
                    path: open.track.path.clone(),
                    frames,
                    sample_rate: open.rate,
                },
            );
        }
    }

    fn awaiting_tail(&self) -> bool {
        matches!(&self.phase, Phase::Open(open) if open.end == End::Feeding)
            && self.deck().feed.tail_end().is_some()
    }

    /// Ends the output once everything fed has been heard. The end of the feed is held back until
    /// then so that
    /// a loop region set during the last moments of the file still continues seamlessly.
    fn check_tail(&mut self) {
        if !self.awaiting_tail() {
            self.tail_watch = None;
            return;
        }
        let Phase::Open(open) = &mut self.phase else {
            return;
        };
        let out_end = deck::lock(&self.deck)
            .feed
            .tail_end()
            .expect("awaiting_tail checked it");
        // Mid-flush the sink may still report the old timeline's position.
        if out_end > 0 && matches!(open.flush, Flush::InFlight { .. }) {
            return;
        }
        let heard = self.output.heard_frames(open.rate).unwrap_or(0);
        let now = Instant::now();
        let stalled = open.playing
            && match self.tail_watch {
                Some((last, since)) if last == heard => now - since > TAIL_STALL,
                _ => {
                    self.tail_watch = Some((heard, now));
                    false
                }
            };
        if heard >= out_end || stalled {
            if self.output.end_of_stream() {
                // Completion arrives as an output message from the engine.
                open.end = End::Draining;
            } else {
                // The engine reports heard frames only: the tail playing out is itself the
                // completion.
                playback_ended(&mut *self.output, &self.deck, &self.gate, self.seq, open);
            }
            self.tail_watch = None;
        }
    }

    fn settle_playhead(&mut self) {
        if let Phase::Open(open) = &self.phase
            && open.playing
            && matches!(open.flush, Flush::Idle)
            && open.end == End::Feeding
        {
            let seq = self.seq;
            self.deck().set_playhead_if_current(seq, Playhead::Rolling);
        }
    }
}

fn frames_of(duration: Duration, rate: u32) -> u64 {
    (duration.as_secs_f64() * f64::from(rate)).round() as u64
}

fn clamp(frame: Frame, length: Option<u64>) -> Frame {
    Frame(length.map_or(frame.0, |n| frame.0.min(n)))
}

/// The tail played out: end playback and report it. Used by engines that report heard
/// frames only (PipeWire, fake), where hearing the tail end is itself the completion.
fn playback_ended(
    output: &mut dyn OutputEngine,
    deck: &Mutex<Deck>,
    gate: &Gate,
    seq: u64,
    open: &mut Open,
) {
    open.end = End::Ended;
    open.playing = false;
    output.set_playing(false);
    let mut deck = deck::lock(deck);
    let end = Frame(deck.feed.cursor());
    deck.set_playhead_if_current(seq, Playhead::Exact(end));
    drop(deck);
    gate.emit(
        open.track.generation,
        AdapterEvent::PlaybackEnded {
            path: open.track.path.clone(),
        },
    );
}

impl Open {
    fn command(&mut self, command: Command, output: &mut dyn OutputEngine, deck: &Mutex<Deck>) {
        match command {
            Command::Play => {
                self.playing = true;
                if self.end == End::Ended {
                    self.seek(Frame(0), output, deck);
                }
                output.set_playing(true);
            }
            Command::Pause => {
                self.playing = false;
                output.set_playing(false);
            }
            Command::Stop => {
                self.playing = false;
                output.set_playing(false);
                {
                    let mut d = deck::lock(deck);
                    d.end_hold();
                    d.end_scrub();
                }
                self.seek(Frame(0), output, deck);
            }
            Command::Seek(to) => self.seek(to, output, deck),
            Command::SetLoop(region) => self.set_loop(region, output, deck),
            Command::SetRate(rate) => deck::lock(deck).set_rate(f64::from(rate)),
            Command::Hold {
                region,
                from,
                crossfade,
            } => {
                let cursor = {
                    let mut d = deck::lock(deck);
                    d.start_hold(region, from, crossfade);
                    Frame(d.flush_target.unwrap_or(d.feed.cursor()))
                };
                self.resume_feed(cursor, output, deck);
                self.playing = true;
                output.set_playing(true);
            }
            Command::Release => {
                let mut d = deck::lock(deck);
                if d.release() {
                    if let Some(out) = output.block_output() {
                        d.pump(out);
                    }
                    drop(d);
                    self.playing = true;
                    output.set_playing(true);
                }
            }
            Command::Scrub {
                target,
                velocity,
                feel,
            } => {
                let rolling = self.playing && self.end == End::Feeding;
                let cursor = {
                    let mut d = deck::lock(deck);
                    d.scrub(target, velocity, feel, rolling);
                    Frame(d.feed.cursor())
                };
                self.resume_feed(cursor, output, deck);
                self.playing = true;
                output.set_playing(true);
            }
            Command::ScrubEnd(spin_up) => {
                let mut d = deck::lock(deck);
                let frames = frames_of(spin_up, self.rate);
                d.scrub_end(frames);
            }
        }
    }

    /// Restarts a feed that reached the end of the file because a loop now continues it.
    fn resume_feed(&mut self, restart: Frame, output: &mut dyn OutputEngine, deck: &Mutex<Deck>) {
        let tail = deck::lock(deck).feed.tail_end();
        match (self.end, tail) {
            (End::Feeding, Some(out_end)) => {
                // Resuming continues the output timeline; that is seamless only while the sink
                // still has unplayed audio (or is paused). A sink that already ran dry would
                // treat the continuation as late, so restart instead.
                let heard = output.heard_frames(self.rate).unwrap_or(0);
                if !self.playing || heard < out_end {
                    let mut d = deck::lock(deck);
                    d.feed.state = deck::FeedState::Running;
                    if let Some(out) = output.block_output() {
                        d.pump(out);
                    }
                } else {
                    self.seek(restart, output, deck);
                }
            }
            (End::Draining | End::Ended, _) => self.seek(restart, output, deck),
            (End::Feeding, None) => {
                if let Some(out) = output.block_output() {
                    deck::lock(deck).pump(out);
                }
            }
        }
    }

    fn seek(&mut self, to: Frame, output: &mut dyn OutputEngine, deck: &Mutex<Deck>) {
        let to = clamp(to, deck::lock(deck).length(self.estimate));
        match &mut self.flush {
            Flush::InFlight { queued } => *queued = Some(to),
            Flush::Idle => self.start_flush(to, output, deck),
        }
    }

    fn start_flush(&mut self, to: Frame, output: &mut dyn OutputEngine, deck: &Mutex<Deck>) {
        deck::lock(deck).flush_target = Some(to.0);
        self.end = End::Feeding;
        self.flush = Flush::InFlight { queued: None };
        if !output.flush() {
            log::warn!("{}: the output refused a flush", self.track.path.display());
            self.flush = Flush::Idle;
        }
    }

    fn set_loop(
        &mut self,
        region: Option<Region>,
        output: &mut dyn OutputEngine,
        deck: &Mutex<Deck>,
    ) {
        let mut d = deck::lock(deck);
        d.loop_region = region;
        if d.hold.is_some() || d.is_scrubbing() || self.end == End::Ended {
            return;
        }
        drop(d);
        if let Some(region) = region {
            self.resume_feed(region.start(), output, deck);
        }
    }
}

//! Audio output for the [`Player`] port (ADR-0003, ADR-0008, ADR-0039, ADR-0045).
//!
//! Each `load` decodes the file into memory through `sb-decode` (ADR-0038) on its own thread,
//! and one long-lived output engine is fed from that memory by a cursor the adapter controls.
//! Seeks, loop wraps and loop changes are therefore decisions about which decoded frame is
//! pushed next. They are sample-exact by construction and take effect about 20 ms ahead of the
//! sink, without interrupting playback. ADR-0009 shows why demuxer segment seeks cannot do
//! that.
//!
//! The output engine is selected by `SB_AUDIO_OUTPUT` (ADR-0039, amended by ADR-0045):
//! `pipewire` for the rust-native PipeWire engine, `fake` for the headless in-memory engine
//! (tests and headless runs). Unset or `auto` prefers PipeWire when compiled in. Each engine
//! sits behind its cargo feature (`pipewire-output`, `fake-output`), so a build can compile
//! either one alone; the `OutputEngine` seam keeps further engines pluggable.

mod deck;
mod decoder;
#[cfg(feature = "fake-output")]
mod fake_output;
mod output;
mod output_devices;
#[cfg(feature = "pipewire-input")]
mod pipewire_input;
#[cfg(feature = "pipewire-output")]
mod pipewire_output;
mod worker;

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use sb_core::{AdapterEvent, EventSink, Frame, OutputDevices, Pcm, Player, Region, ScrubFeel};

use deck::{Deck, Playhead};
#[cfg(feature = "fake-output")]
use fake_output::FakeOutput;
use output::{OutputEngine, Publications};
#[cfg(feature = "pipewire-output")]
use output_devices::OutputRoute;
#[cfg(feature = "pipewire-input")]
pub use pipewire_input::PipeWireLiveInput;
#[cfg(feature = "pipewire-output")]
use pipewire_output::PipeWireOutput;
use worker::{Command, Gate, Msg, Worker};

/// An output engine could not be initialised or the output could not be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitError(String);

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "audio player unavailable: {}", self.0)
    }
}

impl std::error::Error for InitError {}

/// The [`Player`] adapter. Every method returns immediately; one worker thread drives the
/// output engine and reports through the [`EventSink`]. Dropping the player stops the
/// worker and releases the audio device.
pub struct AudioPlayer {
    tx: Sender<Msg>,
    deck: Arc<Mutex<Deck>>,
    gate: Arc<Gate>,
    /// The engine's published playhead: heard frames, interpolated with the wall clock
    /// between the engine's updates.
    heard: Arc<AtomicU64>,
    /// The engine's published playhead-to-speaker latency in microseconds (ADR-0053).
    output_latency: Arc<AtomicU64>,
    /// Whether the engine is the PipeWire one, which alone enumerates and routes outputs
    /// (ADR-0052).
    selectable: bool,
    generation: u64,
    seq: u64,
    worker: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    /// Plays through the output engine `SB_AUDIO_OUTPUT` selects: `pipewire` for the
    /// rust-native PipeWire engine, `fake` for the headless fake engine (feature
    /// `fake-output`), `auto` (the default when unset) for PipeWire when compiled in, else
    /// the fake engine.
    pub fn new(events: EventSink) -> Result<Self, InitError> {
        let choice = std::env::var("SB_AUDIO_OUTPUT").unwrap_or_else(|_| "auto".to_owned());
        match choice.as_str() {
            "pipewire" => pipewire_player(events),
            "fake" => fake_player(events),
            "auto" => auto_player(events),
            other => Err(InitError(format!(
                "unknown SB_AUDIO_OUTPUT {other:?}; expected auto, pipewire or fake"
            ))),
        }
    }

    #[cfg(feature = "pipewire-output")]
    fn with_pipewire(events: EventSink) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = PipeWireOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
        let publications = Publications {
            heard: output.position(),
            output_latency: output.latency(),
        };
        Self::spawn(rx, tx, deck, gate, Box::new(output), publications, true)
    }

    #[cfg(feature = "fake-output")]
    fn with_fake(events: EventSink) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = FakeOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
        // The fake engine renders in real time into memory with no device chain: its
        // position() is already the heard frame, so its latency is honestly zero and
        // nothing ever writes the latency atomic.
        let publications = Publications {
            heard: output.heard(),
            output_latency: Arc::new(AtomicU64::new(0)),
        };
        Self::spawn(rx, tx, deck, gate, Box::new(output), publications, false)
    }

    fn spawn(
        rx: Receiver<Msg>,
        tx: Sender<Msg>,
        deck: Arc<Mutex<Deck>>,
        gate: Arc<Gate>,
        output: Box<dyn OutputEngine>,
        publications: Publications,
        selectable: bool,
    ) -> Result<Self, InitError> {
        let worker = Worker::new(
            rx,
            tx.clone(),
            deck.clone(),
            gate.clone(),
            output,
            sb_decode::Engine::symphonia(),
            None,
        );
        let worker = std::thread::Builder::new()
            .name("sb-audio".into())
            .spawn(move || worker.run())
            .map_err(|e| InitError(format!("cannot start the worker thread: {e}")))?;
        Ok(Self {
            tx,
            deck,
            gate,
            heard: publications.heard,
            output_latency: publications.output_latency,
            selectable,
            generation: 0,
            seq: 0,
            worker: Some(worker),
        })
    }

    /// Numbers the next message; `playhead`, when given, is what `position()` reports until
    /// the worker has handled that message.
    fn next_seq(&mut self, playhead: Option<Playhead>) -> u64 {
        self.seq += 1;
        if let Some(playhead) = playhead {
            let mut deck = deck::lock(&self.deck);
            deck.playhead = playhead;
            deck.playhead_seq = self.seq;
        }
        self.seq
    }

    fn send(&mut self, command: Command, playhead: Option<Playhead>) {
        let seq = self.next_seq(playhead);
        let _ = self.tx.send(Msg::Command { seq, command });
    }

    /// The output-device selector handle over this player (ADR-0052): a second handle
    /// sharing the worker's message channel and the event sink, so the app can hold the
    /// player and the selector as two ports.
    pub fn output_devices(&self) -> AudioOutputDevices {
        AudioOutputDevices {
            #[cfg(feature = "pipewire-output")]
            tx: self.tx.clone(),
            sink: self.gate.sink(),
            selectable: self.selectable,
        }
    }
}

/// The [`OutputDevices`] half of the audio adapter (ADR-0052). Enumeration runs on a
/// spawned thread with a short-lived registry roundtrip, so the port's calls return at
/// once; selection posts a message to the worker, which forwards it to the engine in
/// every phase.
pub struct AudioOutputDevices {
    #[cfg(feature = "pipewire-output")]
    tx: Sender<Msg>,
    sink: EventSink,
    /// Whether the player's engine is the PipeWire one, which alone enumerates and
    /// routes outputs.
    selectable: bool,
}

impl OutputDevices for AudioOutputDevices {
    fn refresh(&self) {
        if !self.selectable {
            // The fake engine renders into memory: no selectable outputs (ADR-0052).
            self.sink.emit(AdapterEvent::OutputsListed {
                targets: Vec::new(),
            });
            return;
        }
        self.refresh_pipewire();
    }

    fn select(&mut self, target: Option<&str>) {
        if !self.selectable {
            return;
        }
        self.select_pipewire(target);
    }
}

impl AudioOutputDevices {
    #[cfg(feature = "pipewire-output")]
    fn refresh_pipewire(&self) {
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("sb-audio-outputs".into())
            .spawn(move || match output_devices::enumerate() {
                Ok(targets) => sink.emit(AdapterEvent::OutputsListed { targets }),
                Err(message) => sink.emit(AdapterEvent::OutputError { message }),
            });
        if let Err(e) = spawned {
            self.sink.emit(AdapterEvent::OutputError {
                message: format!("cannot enumerate the outputs: {e}"),
            });
        }
    }

    #[cfg(not(feature = "pipewire-output"))]
    fn refresh_pipewire(&self) {
        // Unreachable: selectable is only true when the PipeWire engine was constructed.
        self.sink.emit(AdapterEvent::OutputsListed {
            targets: Vec::new(),
        });
    }

    #[cfg(feature = "pipewire-output")]
    fn select_pipewire(&mut self, target: Option<&str>) {
        let route = match target {
            None => OutputRoute::default(),
            Some(id) => match output_devices::decode_id(id) {
                Some(route) => route,
                None => {
                    self.sink.emit(AdapterEvent::OutputError {
                        message: "unknown output target".to_owned(),
                    });
                    return;
                }
            },
        };
        let _ = self.tx.send(Msg::SelectOutput(route));
    }

    #[cfg(not(feature = "pipewire-output"))]
    fn select_pipewire(&mut self, _target: Option<&str>) {
        // Unreachable: selectable is only true when the PipeWire engine was constructed.
    }
}

/// The PipeWire output; Err when the session daemon is unreachable, so the caller can fall
/// back to another engine.
#[cfg(feature = "pipewire-output")]
fn pipewire_player(events: EventSink) -> Result<AudioPlayer, InitError> {
    AudioPlayer::with_pipewire(events)
}

#[cfg(not(feature = "pipewire-output"))]
fn pipewire_player(_events: EventSink) -> Result<AudioPlayer, InitError> {
    Err(InitError(
        "the PipeWire output is not compiled in (feature pipewire-output)".to_owned(),
    ))
}

/// The headless fake output engine (feature `fake-output`): renders into memory in real
/// time, for tests and headless runs.
#[cfg(feature = "fake-output")]
fn fake_player(events: EventSink) -> Result<AudioPlayer, InitError> {
    AudioPlayer::with_fake(events)
}

#[cfg(not(feature = "fake-output"))]
fn fake_player(_events: EventSink) -> Result<AudioPlayer, InitError> {
    Err(InitError(
        "the fake output is not compiled in (feature fake-output)".to_owned(),
    ))
}

/// One output-engine constructor, tried in order by the `auto` selection.
type Construct = fn(EventSink) -> Result<AudioPlayer, InitError>;

/// The `auto` selection: PipeWire primary when compiled in, and the fake engine only when
/// no device engine is compiled in at all (headless builds).
fn auto_player(events: EventSink) -> Result<AudioPlayer, InitError> {
    let candidates: &[Construct] = &[
        #[cfg(feature = "pipewire-output")]
        pipewire_player,
        #[cfg(all(not(feature = "pipewire-output"), feature = "fake-output"))]
        fake_player,
    ];
    let mut last_err = None;
    for construct in candidates {
        match construct(events.clone()) {
            Ok(player) => return Ok(player),
            Err(e) => {
                log::warn!("{e}; falling back to the next output engine");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| InitError("no output engine is compiled in".to_owned())))
}

/// What a test player rendered, for the engine `SB_AUDIO_OUTPUT` selected.
#[cfg(all(feature = "test-capture", feature = "fake-output"))]
pub enum Capture {
    /// The fake engine's rendered buffer.
    Fake(fake_output::FakeCapture),
}

#[cfg(all(feature = "test-capture", feature = "fake-output"))]
impl Capture {
    /// Everything rendered since the previous call.
    pub fn take(&self) -> Vec<f32> {
        match self {
            Self::Fake(capture) => capture.take(),
        }
    }

    /// 0 until the output has negotiated a format for the current file.
    pub fn channels(&self) -> u16 {
        match self {
            Self::Fake(capture) => capture.channels(),
        }
    }
}

#[cfg(all(feature = "test-capture", feature = "fake-output"))]
impl sb_core::conformance::CaptureOutput for Capture {
    fn take(&self) -> Vec<f32> {
        Capture::take(self)
    }

    fn channels(&self) -> u16 {
        Capture::channels(self)
    }
}

#[cfg(all(feature = "test-capture", feature = "fake-output"))]
fn fake_capture_player(events: EventSink) -> Result<(AudioPlayer, Capture), InitError> {
    let (tx, rx) = mpsc::channel();
    let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
    let gate = Arc::new(Gate::new(events));
    let output = FakeOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
    let capture = output.capture();
    // The fake engine's latency is honestly zero (see with_fake); nothing writes it.
    let publications = Publications {
        heard: output.heard(),
        output_latency: Arc::new(AtomicU64::new(0)),
    };
    let player = AudioPlayer::spawn(rx, tx, deck, gate, Box::new(output), publications, false)?;
    Ok((player, Capture::Fake(capture)))
}

#[cfg(all(feature = "test-capture", feature = "fake-output"))]
impl AudioPlayer {
    /// A player that renders into the returned [`Capture`] instead of an audio device,
    /// through the engine `SB_AUDIO_OUTPUT` selects: `fake` (the default when unset — the
    /// hermetic headless engine, no audio daemon needed). The PipeWire engine has no
    /// capture; the live-session tests use `SB_PIPEWIRE_TEST=1` with
    /// `SB_AUDIO_OUTPUT=pipewire` instead.
    pub fn with_capture(events: EventSink) -> Result<(Self, Capture), InitError> {
        let choice = std::env::var("SB_AUDIO_OUTPUT").unwrap_or_else(|_| "fake".to_owned());
        match choice.as_str() {
            "fake" | "auto" => fake_capture_player(events),
            "pipewire" => Err(InitError(
                "the PipeWire output has no test capture; use the SB_PIPEWIRE_TEST=1 live tests"
                    .to_owned(),
            )),
            other => Err(InitError(format!(
                "unknown SB_AUDIO_OUTPUT {other:?}; expected fake, auto or pipewire"
            ))),
        }
    }
}

impl Player for AudioPlayer {
    fn load(&mut self, path: &Path, play: bool) {
        self.generation = self.gate.advance();
        let seq = self.next_seq(Some(Playhead::Exact(Frame(0))));
        let _ = self.tx.send(Msg::Load {
            seq,
            generation: self.generation,
            path: path.to_owned(),
            play,
        });
    }

    fn play(&mut self) {
        self.send(Command::Play, None);
    }

    fn pause(&mut self) {
        self.send(Command::Pause, None);
    }

    fn stop(&mut self) {
        self.send(Command::Stop, Some(Playhead::Exact(Frame(0))));
    }

    fn seek(&mut self, to: Frame) {
        let to = {
            let deck = deck::lock(&self.deck);
            let known = (deck.generation == self.generation && deck.pcm.is_complete())
                .then(|| deck.pcm.frames());
            Frame(known.map_or(to.0, |n| to.0.min(n)))
        };
        self.send(Command::Seek(to), Some(Playhead::Exact(to)));
    }

    fn set_loop(&mut self, region: Option<Region>) {
        self.send(Command::SetLoop(region), None);
    }

    fn hold(&mut self, region: Region, from: Frame, crossfade: u64) {
        self.send(
            Command::Hold {
                region,
                from,
                crossfade,
            },
            None,
        );
    }

    fn release(&mut self) {
        self.send(Command::Release, None);
    }

    fn scrub(&mut self, target: Frame, velocity: f32, feel: ScrubFeel) {
        self.send(
            Command::Scrub {
                target,
                velocity,
                feel,
            },
            None,
        );
    }

    fn scrub_end(&mut self, spin_up: Duration) {
        self.send(Command::ScrubEnd(spin_up), None);
    }

    fn set_rate(&mut self, rate: f32) {
        self.send(Command::SetRate(rate), None);
    }

    fn position(&self) -> Option<Frame> {
        let playhead = deck::lock(&self.deck).playhead;
        match playhead {
            Playhead::Unloaded => None,
            Playhead::Exact(frame) => Some(frame),
            Playhead::Rolling => {
                let out = self.heard.load(Ordering::Relaxed);
                Some(Frame(deck::lock(&self.deck).source_frame(out)))
            }
        }
    }

    /// The playhead-to-speaker latency (ADR-0053). The PipeWire engine publishes the
    /// stream clock's measured delay to the device, refreshed with the heard frames;
    /// until the first stream reports its clock it publishes the estimate from the buffer
    /// configuration (the requested quantum at the stream rate). The fake engine renders
    /// in real time into memory with no device chain — its `position()` is already the
    /// heard frame, so its latency is zero.
    fn output_latency(&self) -> Duration {
        Duration::from_micros(self.output_latency.load(Ordering::Relaxed))
    }

    fn pcm(&self) -> Option<Pcm> {
        let mut deck = deck::lock(&self.deck);
        if deck.generation != self.generation || deck.playhead == Playhead::Unloaded {
            return None;
        }
        deck.pcm.snapshot()
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

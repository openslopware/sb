//! Audio output for the [`Player`] port (T2, ADR-0003, ADR-0008, ADR-0039).
//!
//! Each `load` decodes the file into memory through `sb-decode` (ADR-0038) on its own thread,
//! and one long-lived output engine is fed from that memory by a cursor the adapter controls.
//! Seeks, loop wraps and loop changes are therefore decisions about which decoded frame is
//! pushed next. They are sample-exact by construction and take effect about 20 ms ahead of the
//! sink, without interrupting playback. `HANDOFF.md` shows why demuxer segment seeks cannot do
//! that.
//!
//! The output engine is selected by `SB_AUDIO_OUTPUT` (ADR-0039): `pipewire` for the
//! rust-native PipeWire engine, `gst` for the GStreamer pipeline (`autoaudiosink`, or the
//! `gst-launch` description in `SB_AUDIO_SINK`, for example `fakesink sync=true` to run
//! headless). Unset or `auto` prefers PipeWire when compiled in, falling back to GStreamer
//! when the session daemon is unreachable. Each engine sits behind its cargo feature
//! (`pipewire-output`, `gst-output`), so a build can compile either one alone.

mod decoder;
mod deck;
#[cfg(feature = "fake-output")]
mod fake_output;
mod output;
#[cfg(feature = "pipewire-output")]
mod pipewire_output;
#[cfg(feature = "pipewire-input")]
mod pipewire_input;
#[cfg(feature = "gst-output")]
mod pipeline;
#[cfg(feature = "gst-output")]
mod time;
mod worker;

#[cfg(all(feature = "test-capture", feature = "gst-output"))]
mod capture;

use std::fmt;
use std::path::Path;
#[cfg(any(feature = "pipewire-output", feature = "fake-output"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[cfg(feature = "gst-output")]
use gstreamer as gst;
#[cfg(feature = "gst-output")]
use gstreamer::prelude::*;
use sb_core::{EventSink, Frame, Pcm, Player, Region, ScrubFeel};

use deck::{Deck, Playhead};
#[cfg(feature = "fake-output")]
use fake_output::FakeOutput;
use output::OutputEngine;
#[cfg(feature = "pipewire-output")]
use pipewire_output::PipeWireOutput;
#[cfg(feature = "pipewire-input")]
pub use pipewire_input::PipeWireLiveInput;
#[cfg(feature = "gst-output")]
use pipeline::GstOutput;
#[cfg(feature = "gst-output")]
use time::ns_to_frames;
use worker::{Command, Gate, Msg, Worker};

/// The output sink used when `SB_AUDIO_SINK` is unset.
#[cfg(feature = "gst-output")]
pub const DEFAULT_SINK: &str = "autoaudiosink";

/// An output engine could not be initialised or the output pipeline could not be built.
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
pub struct GstPlayer {
    tx: Sender<Msg>,
    deck: Arc<Mutex<Deck>>,
    gate: Arc<Gate>,
    position: PositionSource,
    generation: u64,
    seq: u64,
    worker: Option<JoinHandle<()>>,
}

/// Where `position()` reads the heard output frame from.
enum PositionSource {
    /// The Gst pipeline clock.
    #[cfg(feature = "gst-output")]
    Gst(gst::Pipeline),
    /// An engine's published playhead (PipeWire, fake): heard frames, interpolated with
    /// the wall clock between the engine's updates.
    #[cfg(any(feature = "pipewire-output", feature = "fake-output"))]
    Heard(Arc<AtomicU64>),
}

impl GstPlayer {
    /// Plays through the output engine `SB_AUDIO_OUTPUT` selects: `pipewire` for the
    /// rust-native PipeWire engine (falling back to GStreamer when the daemon is
    /// unreachable), `gst` for the GStreamer pipeline, `fake` for the headless fake engine
    /// (feature `fake-output`), `auto` (the default when unset) for PipeWire when compiled
    /// in, else GStreamer, else the fake engine.
    pub fn new(events: EventSink) -> Result<Self, InitError> {
        let choice = std::env::var("SB_AUDIO_OUTPUT").unwrap_or_else(|_| "auto".to_owned());
        match choice.as_str() {
            "gst" => gst_player(events),
            "pipewire" => pipewire_player(events.clone()).or_else(|e| {
                log::warn!("{e}; falling back to the GStreamer output");
                gst_player(events)
            }),
            "fake" => fake_player(events),
            "auto" => auto_player(events),
            other => Err(InitError(format!(
                "unknown SB_AUDIO_OUTPUT {other:?}; expected auto, gst, pipewire or fake"
            ))),
        }
    }

    #[cfg(feature = "gst-output")]
    fn with_sink(events: EventSink, sink: gst::Element) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = GstOutput::new(sink, deck.clone(), tx.clone()).map_err(InitError)?;
        let position = PositionSource::Gst(output.pipeline.clone());
        Self::spawn(rx, tx, deck, gate, Box::new(output), position)
    }

    #[cfg(feature = "pipewire-output")]
    fn with_pipewire(events: EventSink) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = PipeWireOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
        let position = PositionSource::Heard(output.position());
        Self::spawn(rx, tx, deck, gate, Box::new(output), position)
    }

    #[cfg(feature = "fake-output")]
    fn with_fake(events: EventSink) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = FakeOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
        let position = PositionSource::Heard(output.heard());
        Self::spawn(rx, tx, deck, gate, Box::new(output), position)
    }

    fn spawn(
        rx: Receiver<Msg>,
        tx: Sender<Msg>,
        deck: Arc<Mutex<Deck>>,
        gate: Arc<Gate>,
        output: Box<dyn OutputEngine>,
        position: PositionSource,
    ) -> Result<Self, InitError> {
        let worker = Worker::new(
            rx,
            tx.clone(),
            deck.clone(),
            gate.clone(),
            output,
            sb_decode::Engine::symphonia(),
            fallback_engine(),
        );
        let worker = std::thread::Builder::new()
            .name("sb-audio".into())
            .spawn(move || worker.run())
            .map_err(|e| InitError(format!("cannot start the worker thread: {e}")))?;
        Ok(Self {
            tx,
            deck,
            gate,
            position,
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
}

/// The GStreamer output: `autoaudiosink` or the `SB_AUDIO_SINK` description.
#[cfg(feature = "gst-output")]
fn gst_player(events: EventSink) -> Result<GstPlayer, InitError> {
    init()?;
    let description = std::env::var("SB_AUDIO_SINK").unwrap_or_else(|_| DEFAULT_SINK.to_owned());
    let sink = gst::parse::bin_from_description(&description, true)
        .map_err(|e| InitError(format!("SB_AUDIO_SINK {description:?}: {e}")))?;
    GstPlayer::with_sink(events, sink.upcast())
}

#[cfg(not(feature = "gst-output"))]
fn gst_player(_events: EventSink) -> Result<GstPlayer, InitError> {
    Err(InitError(
        "the GStreamer output is not compiled in (feature gst-output)".to_owned(),
    ))
}

/// The PipeWire output; Err when the session daemon is unreachable, so the caller can fall
/// back to another engine.
#[cfg(feature = "pipewire-output")]
fn pipewire_player(events: EventSink) -> Result<GstPlayer, InitError> {
    GstPlayer::with_pipewire(events)
}

#[cfg(not(feature = "pipewire-output"))]
fn pipewire_player(_events: EventSink) -> Result<GstPlayer, InitError> {
    Err(InitError(
        "the PipeWire output is not compiled in (feature pipewire-output)".to_owned(),
    ))
}

/// The headless fake output engine (feature `fake-output`): renders into memory in real
/// time, for tests and gst-free runs.
#[cfg(feature = "fake-output")]
fn fake_player(events: EventSink) -> Result<GstPlayer, InitError> {
    GstPlayer::with_fake(events)
}

#[cfg(not(feature = "fake-output"))]
fn fake_player(_events: EventSink) -> Result<GstPlayer, InitError> {
    Err(InitError(
        "the fake output is not compiled in (feature fake-output)".to_owned(),
    ))
}

/// One output-engine constructor, tried in order by the `auto` selection.
type Construct = fn(EventSink) -> Result<GstPlayer, InitError>;

/// The `auto` selection: PipeWire primary when compiled in (GStreamer fallback on init
/// failure), GStreamer when that is the only device engine compiled in, and the fake
/// engine only when no device engine is compiled in at all (headless builds).
fn auto_player(events: EventSink) -> Result<GstPlayer, InitError> {
    let candidates: &[Construct] = &[
        #[cfg(feature = "pipewire-output")]
        pipewire_player,
        #[cfg(feature = "gst-output")]
        gst_player,
        #[cfg(all(
            not(feature = "pipewire-output"),
            not(feature = "gst-output"),
            feature = "fake-output"
        ))]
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

/// The decode fallback behind the symphonia primary: the Gst backend when compiled in.
#[cfg(feature = "gst-output")]
fn fallback_engine() -> Option<sb_decode::Engine> {
    Some(sb_decode::Engine::gst())
}

#[cfg(not(feature = "gst-output"))]
fn fallback_engine() -> Option<sb_decode::Engine> {
    None
}

/// What a test player rendered, for the engine `SB_AUDIO_OUTPUT` selected.
#[cfg(all(
    feature = "test-capture",
    any(feature = "gst-output", feature = "fake-output")
))]
pub enum Capture {
    /// The GStreamer engine's appsink capture.
    #[cfg(feature = "gst-output")]
    Gst(capture::GstCapture),
    /// The fake engine's rendered buffer.
    #[cfg(feature = "fake-output")]
    Fake(fake_output::FakeCapture),
}

#[cfg(all(
    feature = "test-capture",
    any(feature = "gst-output", feature = "fake-output")
))]
impl Capture {
    /// Everything rendered since the previous call.
    pub fn take(&self) -> Vec<f32> {
        match self {
            #[cfg(feature = "gst-output")]
            Self::Gst(capture) => capture.take(),
            #[cfg(feature = "fake-output")]
            Self::Fake(capture) => capture.take(),
        }
    }

    /// 0 until the output has negotiated a format for the current file.
    pub fn channels(&self) -> u16 {
        match self {
            #[cfg(feature = "gst-output")]
            Self::Gst(capture) => capture.channels(),
            #[cfg(feature = "fake-output")]
            Self::Fake(capture) => capture.channels(),
        }
    }
}

#[cfg(all(
    feature = "test-capture",
    any(feature = "gst-output", feature = "fake-output")
))]
impl sb_core::conformance::CaptureOutput for Capture {
    fn take(&self) -> Vec<f32> {
        Capture::take(self)
    }

    fn channels(&self) -> u16 {
        Capture::channels(self)
    }
}

#[cfg(all(feature = "test-capture", feature = "gst-output"))]
fn gst_capture_player(events: EventSink) -> Result<(GstPlayer, Capture), InitError> {
    let (player, capture) = GstPlayer::with_gst_capture(events)?;
    Ok((player, Capture::Gst(capture)))
}

#[cfg(all(feature = "test-capture", not(feature = "gst-output")))]
fn gst_capture_player(_events: EventSink) -> Result<(GstPlayer, Capture), InitError> {
    Err(InitError(
        "the GStreamer output is not compiled in (feature gst-output)".to_owned(),
    ))
}

#[cfg(all(feature = "test-capture", feature = "fake-output"))]
fn fake_capture_player(events: EventSink) -> Result<(GstPlayer, Capture), InitError> {
    let (tx, rx) = mpsc::channel();
    let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
    let gate = Arc::new(Gate::new(events));
    let output = FakeOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
    let capture = output.capture();
    let position = PositionSource::Heard(output.heard());
    let player = GstPlayer::spawn(rx, tx, deck, gate, Box::new(output), position)?;
    Ok((player, Capture::Fake(capture)))
}

#[cfg(all(feature = "test-capture", not(feature = "fake-output")))]
fn fake_capture_player(_events: EventSink) -> Result<(GstPlayer, Capture), InitError> {
    Err(InitError(
        "the fake output is not compiled in (feature fake-output)".to_owned(),
    ))
}

#[cfg(all(
    feature = "test-capture",
    any(feature = "gst-output", feature = "fake-output")
))]
impl GstPlayer {
    /// A player that renders into the returned [`Capture`] instead of an audio device,
    /// through the engine `SB_AUDIO_OUTPUT` selects: `fake` (the default when unset — the
    /// hermetic headless engine, no audio daemon and no GStreamer needed) or `gst` for the
    /// GStreamer appsink capture. The PipeWire engine has no capture; the live-session
    /// tests use `SB_PIPEWIRE_TEST=1` with `SB_AUDIO_OUTPUT=pipewire` instead.
    pub fn with_capture(events: EventSink) -> Result<(Self, Capture), InitError> {
        let choice = std::env::var("SB_AUDIO_OUTPUT").unwrap_or_else(|_| "fake".to_owned());
        match choice.as_str() {
            "fake" | "auto" => fake_capture_player(events),
            "gst" => gst_capture_player(events),
            "pipewire" => Err(InitError(
                "the PipeWire output has no test capture; use the SB_PIPEWIRE_TEST=1 live tests"
                    .to_owned(),
            )),
            other => Err(InitError(format!(
                "unknown SB_AUDIO_OUTPUT {other:?}; expected fake or gst"
            ))),
        }
    }
}

#[cfg(feature = "gst-output")]
fn init() -> Result<(), InitError> {
    gst::init().map_err(|e| InitError(format!("GStreamer: {e}")))
}

impl Player for GstPlayer {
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
                let out = match &self.position {
                    #[cfg(feature = "gst-output")]
                    PositionSource::Gst(pipeline) => {
                        let rate = deck::lock(&self.deck).pcm.rate;
                        pipeline
                            .query_position::<gst::ClockTime>()
                            .map_or(0, |t| ns_to_frames(t.nseconds(), rate))
                    }
                    #[cfg(any(feature = "pipewire-output", feature = "fake-output"))]
                    PositionSource::Heard(heard) => heard.load(Ordering::Relaxed),
                };
                Some(Frame(deck::lock(&self.deck).source_frame(out)))
            }
        }
    }

    fn pcm(&self) -> Option<Pcm> {
        let mut deck = deck::lock(&self.deck);
        if deck.generation != self.generation || deck.playhead == Playhead::Unloaded {
            return None;
        }
        deck.pcm.snapshot()
    }
}

impl Drop for GstPlayer {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

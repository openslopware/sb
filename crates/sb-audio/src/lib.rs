//! GStreamer adapter for the [`Player`] port (T2, ADR-0003, ADR-0008).
//!
//! Each `load` decodes the file into memory through `sb-decode` (ADR-0038) on its own thread,
//! and one long-lived output pipeline is fed from that memory by a cursor the adapter controls.
//! Seeks, loop wraps and loop changes are therefore decisions about which decoded frame is
//! pushed next. They are sample-exact by construction and take effect about 20 ms ahead of the
//! sink, without interrupting playback. `HANDOFF.md` shows why demuxer segment seeks cannot do
//! that.
//!
//! The audio sink is `autoaudiosink`, or the `gst-launch` description in `SB_AUDIO_SINK` (for
//! example `fakesink sync=true` to run headless). The output engine is GStreamer unless
//! `SB_AUDIO_OUTPUT=pipewire` selects the rust-native PipeWire engine (ADR-0039), which
//! falls back to GStreamer when the session daemon is unreachable.

mod decoder;
mod deck;
mod output;
mod pipewire_output;
mod pipeline;
mod time;
mod worker;

#[cfg(feature = "test-capture")]
mod capture;

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use sb_core::{EventSink, Frame, Pcm, Player, Region, ScrubFeel};

#[cfg(feature = "test-capture")]
pub use capture::Capture;

use deck::{Deck, Playhead};
use output::OutputEngine;
use pipewire_output::PipeWireOutput;
use pipeline::GstOutput;
use time::ns_to_frames;
use worker::{Command, Gate, Msg, Worker};

/// The output sink used when `SB_AUDIO_SINK` is unset.
pub const DEFAULT_SINK: &str = "autoaudiosink";

/// GStreamer could not be initialised or the output pipeline could not be built.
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
    Gst(gst::Pipeline),
    /// The PipeWire engine's published heard frames.
    PipeWire(Arc<AtomicU64>),
}

impl GstPlayer {
    /// Plays through the PipeWire engine when `SB_AUDIO_OUTPUT=pipewire` (falling back to
    /// GStreamer when the daemon is unreachable), else to `autoaudiosink` or the sink
    /// described by `SB_AUDIO_SINK`.
    pub fn new(events: EventSink) -> Result<Self, InitError> {
        init()?;
        if std::env::var("SB_AUDIO_OUTPUT").as_deref() == Ok("pipewire") {
            match Self::with_pipewire(events.clone()) {
                Ok(player) => return Ok(player),
                Err(e) => log::warn!("{e}; falling back to the GStreamer output"),
            }
        }
        let description =
            std::env::var("SB_AUDIO_SINK").unwrap_or_else(|_| DEFAULT_SINK.to_owned());
        let sink = gst::parse::bin_from_description(&description, true)
            .map_err(|e| InitError(format!("SB_AUDIO_SINK {description:?}: {e}")))?;
        Self::with_sink(events, sink.upcast())
    }

    fn with_sink(events: EventSink, sink: gst::Element) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = GstOutput::new(sink, deck.clone(), tx.clone()).map_err(InitError)?;
        let position = PositionSource::Gst(output.pipeline.clone());
        Self::spawn(rx, tx, deck, gate, Box::new(output), position)
    }

    fn with_pipewire(events: EventSink) -> Result<Self, InitError> {
        let (tx, rx) = mpsc::channel();
        let deck = Arc::new(Mutex::new(Deck::new(tx.clone())));
        let gate = Arc::new(Gate::new(events));
        let output = PipeWireOutput::new(deck.clone(), tx.clone()).map_err(InitError)?;
        let position = PositionSource::PipeWire(output.heard());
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
            sb_decode::Engine::gst(),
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

    fn position(&self) -> Option<Frame> {
        let (playhead, rate) = {
            let deck = deck::lock(&self.deck);
            (deck.playhead, deck.pcm.rate)
        };
        match playhead {
            Playhead::Unloaded => None,
            Playhead::Exact(frame) => Some(frame),
            Playhead::Rolling => {
                let out = match &self.position {
                    PositionSource::Gst(pipeline) => pipeline
                        .query_position::<gst::ClockTime>()
                        .map_or(0, |t| ns_to_frames(t.nseconds(), rate)),
                    PositionSource::PipeWire(heard) => heard.load(Ordering::Relaxed),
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

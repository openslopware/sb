//! The output pipeline: one long-lived `appsrc ! audioconvert ! audioresample ! <sink>` fed from
//! the deck. The decode stage lives in `decoder.rs` (a `sb-decode` call per load, ADR-0038).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
#[cfg(feature = "test-capture")]
use gstreamer_audio as gst_audio;

use crate::deck::{self, Deck};
use crate::time::ns_to_frames;
use crate::worker::Msg;

fn element(factory: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| format!("cannot create {factory}: {e}"))
}

/// Interleaved `f32` samples of one sample, clipped to its segment as audio sinks do.
#[cfg(feature = "test-capture")]
pub(crate) fn clipped_samples(sample: &gst::Sample) -> Option<(gst_audio::AudioInfo, Vec<f32>)> {
    let info = gst_audio::AudioInfo::from_caps(sample.caps()?).ok()?;
    let buffer = sample.buffer_owned()?;
    let buffer = match sample.segment() {
        Some(segment) => gst_audio::audio_buffer_clip(buffer, segment, info.rate(), info.bpf())?,
        None => buffer,
    };
    let map = buffer.map_readable().ok()?;
    let samples = map
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    Some((info, samples))
}

/// `appsrc ! audioconvert ! audioresample ! <sink>`. The output timeline counts from 0 at every
/// start and flush; the deck maps it back to source frames.
pub(crate) struct Output {
    pub pipeline: gst::Pipeline,
    pub src: gst_app::AppSrc,
    /// Bumped once the pipeline is in READY, so every bus message from before is recognisably
    /// stale: READY stops all streaming threads, so nothing older can be posted afterwards.
    epoch: Arc<AtomicU64>,
}

impl Output {
    pub fn new(
        sink: gst::Element,
        deck: Arc<Mutex<Deck>>,
        tx: Sender<Msg>,
    ) -> Result<Self, String> {
        let pipeline = gst::Pipeline::new();
        let src = gst_app::AppSrc::builder()
            .format(gst::Format::Time)
            .stream_type(gst_app::AppStreamType::Seekable)
            .min_percent(50)
            .build();
        let convert = element("audioconvert")?;
        let resample = element("audioresample")?;
        pipeline
            .add_many([src.upcast_ref(), &convert, &resample, &sink])
            .and_then(|()| gst::Element::link_many([src.upcast_ref(), &convert, &resample, &sink]))
            .map_err(|e| format!("cannot build the output: {e}"))?;

        let feed_deck = deck.clone();
        src.set_callbacks(
            gst_app::AppSrcCallbacks::builder()
                .need_data(move |src, _| {
                    let mut deck = deck::lock(&feed_deck);
                    deck.live = true;
                    deck.pump(src);
                })
                .seek_data(move |_, _| {
                    deck::lock(&deck).apply_flush();
                    true
                })
                .build(),
        );

        let epoch = Arc::new(AtomicU64::new(0));
        let tagged = epoch.clone();
        pipeline
            .bus()
            .expect("a pipeline has a bus")
            .set_sync_handler(move |_, message| {
                let _ = tx.send(Msg::Output {
                    epoch: tagged.load(Ordering::SeqCst),
                    message: message.clone(),
                });
                gst::BusSyncReply::Drop
            });
        pipeline
            .set_state(gst::State::Ready)
            .map_err(|_| "the audio output cannot be opened".to_owned())?;
        Ok(Self {
            pipeline,
            src,
            epoch,
        })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Stops output and invalidates every message posted so far.
    pub fn stop(&self) {
        let _ = self.pipeline.set_state(gst::State::Ready);
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub fn start(&self, caps: &gst::Caps, lead_bytes: u64, play: bool) -> bool {
        self.src.set_caps(Some(caps));
        self.src.set_max_bytes(lead_bytes.max(1));
        self.set_playing(play)
    }

    pub fn set_playing(&self, play: bool) -> bool {
        let state = if play {
            gst::State::Playing
        } else {
            gst::State::Paused
        };
        self.pipeline.set_state(state).is_ok()
    }

    /// Restarts the output timeline at 0, dropping everything queued. `appsrc`'s `seek-data`
    /// moves the feed to the deck's flush target while its streaming thread is stopped.
    pub fn flush(&self) -> bool {
        self.pipeline.send_event(gst::event::Seek::new(
            1.0,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            gst::ClockTime::ZERO,
            gst::SeekType::None,
            gst::ClockTime::NONE,
        ))
    }

    /// Output frames heard so far on this timeline; audio sinks compensate for device latency.
    pub fn heard_frames(&self, rate: u32) -> Option<u64> {
        let position = self.pipeline.query_position::<gst::ClockTime>()?;
        Some(ns_to_frames(position.nseconds(), rate))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

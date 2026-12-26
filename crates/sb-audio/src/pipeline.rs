//! The GStreamer output engine: one long-lived `appsrc ! audioconvert ! audioresample !
//! <sink>` fed from the deck. The decode stage lives in `decoder.rs` (a `sb-decode` call
//! per load, ADR-0038).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
#[cfg(feature = "test-capture")]
use gstreamer_audio as gst_audio;

use crate::deck::{self, Deck};
use crate::output::{BlockOutput, DecoderOutput, OutputEngine};
use crate::time::{frames_to_ns, ns_to_frames};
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

/// `appsrc ! audioconvert ! audioresample ! <sink>`. The output timeline counts from 0 at
/// every start and flush; the deck maps it back to source frames.
pub(crate) struct GstOutput {
    pub pipeline: gst::Pipeline,
    pub src: gst_app::AppSrc,
    /// The block sink handed to worker-side pumps (ADR-0039 seam).
    block: AppSrcBlockOutput,
    /// Bumped once the pipeline is in READY, so every bus message from before is recognisably
    /// stale: READY stops all streaming threads, so nothing older can be posted afterwards.
    epoch: Arc<AtomicU64>,
}

impl GstOutput {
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
        let mut block = AppSrcBlockOutput::new(src.clone());
        src.set_callbacks(
            gst_app::AppSrcCallbacks::builder()
                .need_data(move |_, _| {
                    let mut deck = deck::lock(&feed_deck);
                    deck.live = true;
                    deck.pump(&mut block);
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
            block: AppSrcBlockOutput::new(src.clone()),
            src,
            epoch,
        })
    }
}

impl OutputEngine for GstOutput {
    fn start(&mut self, rate: u32, channels: u16, lead_bytes: u64, play: bool) -> bool {
        // The decode delivers F32LE interleaved at the source rate and channel count.
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("layout", "interleaved")
            .field("rate", rate as i32)
            .field("channels", i32::from(channels))
            .build();
        self.src.set_caps(Some(&caps));
        self.src.set_max_bytes(lead_bytes.max(1));
        self.set_playing(play)
    }

    fn set_playing(&mut self, play: bool) -> bool {
        let state = if play {
            gst::State::Playing
        } else {
            gst::State::Paused
        };
        self.pipeline.set_state(state).is_ok()
    }

    /// Restarts the output timeline at 0, dropping everything queued. `appsrc`'s
    /// `seek-data` moves the feed to the deck's flush target while its streaming thread is
    /// stopped.
    fn flush(&mut self) -> bool {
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
    fn heard_frames(&self, rate: u32) -> Option<u64> {
        let position = self.pipeline.query_position::<gst::ClockTime>()?;
        Some(ns_to_frames(position.nseconds(), rate))
    }

    /// Stops output and invalidates every message posted so far.
    fn stop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Ready);
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    fn block_output(&mut self) -> Option<&mut dyn BlockOutput> {
        Some(&mut self.block)
    }

    fn decoder_output(&self) -> Option<DecoderOutput> {
        Some(Arc::new(Mutex::new(AppSrcBlockOutput::new(
            self.src.clone(),
        ))))
    }

    fn end_of_stream(&mut self) -> bool {
        let _ = self.src.end_of_stream();
        true
    }
}

impl Drop for GstOutput {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// The Gst output's block sink: wraps the appsrc (ADR-0039 seam). Owns the gst buffer
/// construction (pts/duration/offset on the output timeline) that used to live in the deck.
pub(crate) struct AppSrcBlockOutput {
    src: gst_app::AppSrc,
}

impl AppSrcBlockOutput {
    pub(crate) fn new(src: gst_app::AppSrc) -> Self {
        Self { src }
    }
}

impl BlockOutput for AppSrcBlockOutput {
    fn level_bytes(&self) -> u64 {
        self.src.current_level_bytes()
    }

    fn target_level_bytes(&self, deck_lead: u64) -> u64 {
        deck_lead
    }

    fn push_block(&mut self, out_frame: u64, frames: u64, rate: u32, samples: &[f32]) -> bool {
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut buffer = gst::Buffer::from_mut_slice(bytes);
        {
            let buffer = buffer.get_mut().expect("a fresh buffer is writable");
            let pts = frames_to_ns(out_frame, rate);
            buffer.set_pts(gst::ClockTime::from_nseconds(pts));
            buffer.set_duration(gst::ClockTime::from_nseconds(
                frames_to_ns(out_frame + frames, rate) - pts,
            ));
            buffer.set_offset(out_frame);
            buffer.set_offset_end(out_frame + frames);
        }
        self.src.push_buffer(buffer).is_ok()
    }
}

//! The two GStreamer pipelines: a short-lived decoder per load that fills the deck, and one
//! long-lived output fed from the deck.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;

use crate::deck::{self, Deck};
use crate::time::ns_to_frames;
use crate::worker::Msg;

fn f32_interleaved() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .build()
}

fn element(factory: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| format!("cannot create {factory}: {e}"))
}

/// Interleaved `f32` samples of one sample, clipped to its segment as audio sinks do.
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

/// `uridecodebin ! audioconvert ! appsink`, decoding as fast as possible into the deck.
/// Dropping it stops its threads.
pub(crate) struct Decoder {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
}

impl Decoder {
    pub fn open(
        path: &Path,
        generation: u64,
        deck: Arc<Mutex<Deck>>,
        src: gst_app::AppSrc,
        tx: Sender<Msg>,
    ) -> Result<Self, String> {
        let uri =
            gst::glib::filename_to_uri(path, None).map_err(|e| format!("not a local path: {e}"))?;
        let pipeline = gst::Pipeline::new();
        let source = gst::ElementFactory::make("uridecodebin")
            .property("uri", uri.as_str())
            .build()
            .map_err(|e| format!("cannot create uridecodebin: {e}"))?;
        let convert = element("audioconvert")?;
        let sink = gst_app::AppSink::builder()
            .caps(&f32_interleaved())
            .sync(false)
            .build();
        pipeline
            .add_many([&source, &convert, sink.upcast_ref()])
            .and_then(|()| convert.link(&sink))
            .map_err(|e| format!("cannot build the decoder: {e}"))?;

        let convert_sink = convert
            .static_pad("sink")
            .expect("audioconvert has a sink pad");
        let link_target = convert_sink.clone();
        source.connect_pad_added(move |_, pad| {
            let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
            let audio = caps
                .structure(0)
                .is_some_and(|s| s.name().starts_with("audio/"));
            if audio && !link_target.is_linked() {
                let _ = pad.link(&link_target);
            }
        });
        // Without an audio pad the appsink never prerolls and the load would hang.
        source.connect_no_more_pads(move |source| {
            if !convert_sink.is_linked() {
                let message =
                    gst::message::Error::builder(gst::StreamError::WrongType, "no audio stream")
                        .src(source)
                        .build();
                let _ = source.post_message(message);
            }
        });

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Flushing)?;
                    let Some((info, samples)) = clipped_samples(&sample) else {
                        return Ok(gst::FlowSuccess::Ok);
                    };
                    let mut deck = deck::lock(&deck);
                    if deck.generation != generation {
                        return Err(gst::FlowError::Flushing);
                    }
                    let channels = u16::try_from(info.channels()).unwrap_or(u16::MAX);
                    deck.append(info.rate(), channels, samples.into_iter());
                    if deck.live {
                        deck.pump(&src);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        // A state change that fails synchronously posts its reason first; keep it for the error.
        let first_error = Arc::new(Mutex::new(None::<String>));
        let seen = first_error.clone();
        pipeline
            .bus()
            .expect("a pipeline has a bus")
            .set_sync_handler(move |_, message| {
                if let gst::MessageView::Error(e) = message.view() {
                    seen.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_or_insert_with(|| e.error().to_string());
                }
                let _ = tx.send(Msg::Decoder {
                    generation,
                    message: message.clone(),
                });
                gst::BusSyncReply::Drop
            });

        let decoder = Self { pipeline, sink };
        if decoder.pipeline.set_state(gst::State::Playing).is_err() {
            let reason = first_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            return Err(reason.unwrap_or_else(|| "cannot start decoding".into()));
        }
        Ok(decoder)
    }

    /// The decoded format, once prerolled.
    pub fn info(&self) -> Option<gst_audio::AudioInfo> {
        let caps = self.sink.static_pad("sink")?.current_caps()?;
        gst_audio::AudioInfo::from_caps(&caps).ok()
    }

    /// The decoder's length estimate in frames. Exact for PCM containers; for lossy formats
    /// it may disagree with the decoded count, which wins once decoding completes.
    pub fn estimated_frames(&self, rate: u32) -> Option<u64> {
        let duration = self.pipeline.query_duration::<gst::ClockTime>()?;
        Some(ns_to_frames(duration.nseconds(), rate))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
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

    pub fn start(&self, info: &gst_audio::AudioInfo, lead_bytes: u64, play: bool) -> bool {
        // The decoder's appsink already fixed F32LE interleaved, so its format is the output's.
        let Ok(caps) = info.to_caps() else {
            return false;
        };
        self.src.set_caps(Some(&caps));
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

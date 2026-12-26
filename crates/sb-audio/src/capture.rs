//! The GStreamer test output: records what the player renders through an appsink (feature
//! `test-capture`, engine `gst-output`).

use std::sync::{Arc, Mutex, PoisonError};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
use sb_core::EventSink;
use sb_core::conformance::CaptureOutput;

use crate::pipeline::clipped_samples;
use crate::{GstPlayer, InitError, init};

/// Everything the player rendered, at the source rate and channel count, in real time.
pub struct GstCapture {
    sink: gst_app::AppSink,
    samples: Arc<Mutex<Vec<f32>>>,
}

impl GstPlayer {
    /// A player that renders into the returned [`GstCapture`] instead of an audio device. The
    /// capture syncs to the clock like a device, so timing-dependent behaviour (loop changes
    /// while playing) is exercised as it would be on real output.
    pub(crate) fn with_gst_capture(events: EventSink) -> Result<(Self, GstCapture), InitError> {
        init()?;
        let sink = gst_app::AppSink::builder()
            .caps(
                &gst::Caps::builder("audio/x-raw")
                    .field("format", "F32LE")
                    .field("layout", "interleaved")
                    .build(),
            )
            .sync(true)
            .build();
        let samples = Arc::new(Mutex::new(Vec::new()));
        let rendered = samples.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Flushing)?;
                    if let Some((_, data)) = clipped_samples(&sample) {
                        rendered
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .extend(data);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let player = Self::with_sink(events, sink.clone().upcast())?;
        Ok((player, GstCapture { sink, samples }))
    }
}

impl GstCapture {
    /// Everything rendered since the previous call.
    pub fn take(&self) -> Vec<f32> {
        std::mem::take(&mut *self.samples.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// 0 until the output has negotiated a format for the current file.
    pub fn channels(&self) -> u16 {
        self.sink
            .static_pad("sink")
            .and_then(|pad| pad.current_caps())
            .and_then(|caps| gst_audio::AudioInfo::from_caps(&caps).ok())
            .map_or(0, |info| u16::try_from(info.channels()).unwrap_or(u16::MAX))
    }
}

impl CaptureOutput for GstCapture {
    fn take(&self) -> Vec<f32> {
        GstCapture::take(self)
    }

    fn channels(&self) -> u16 {
        GstCapture::channels(self)
    }
}

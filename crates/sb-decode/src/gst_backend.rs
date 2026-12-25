//! `uridecodebin ! tee`, then one `queue ! audioconvert ! audioresample ! appsink` branch per
//! distinct output rate. Channel layout (native or mono) is applied in Rust, so specs that differ
//! only in channels share a branch.

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_audio as gst_audio;
use sb_core::{
    AudioProps, AudioSpec, BlockSink, CancelToken, Channels, Codec, Cost, DecodeError, Decoder,
    ProviderInfo, Region,
};

use crate::codec::{bit_depth, codec_of};

/// How often the decode loop wakes to check the cancel token when no data arrives.
const POLL: Duration = Duration::from_millis(10);
/// Buffers in flight between the streaming threads and the calling thread.
const CHANNEL_CAPACITY: usize = 64;

/// The GStreamer [`Decoder`]. Stateless; every `decode` runs its own short-lived pipeline.
///
/// Frames are counted from the first sample GStreamer's decoders output; they remove priming
/// themselves (measured offsets in `HANDOFF.md`). A range decode always runs
/// from frame 0 and drops frames outside the range, so the returned `frames` is an exact count.
#[derive(Clone, Debug, Default)]
pub struct GstDecoder;

impl GstDecoder {
    pub fn new() -> Self {
        Self
    }
}

impl Decoder for GstDecoder {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "gst-decoder".into(),
            version: "1".into(),
            produces: Vec::new(),
            cost: Cost::Moderate,
        }
    }

    fn can_decode(&self, path: &Path) -> bool {
        crate::has_supported_extension(path)
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        crate::init().map_err(DecodeError::Failed)?;
        let uri = crate::file_uri(path).map_err(DecodeError::Failed)?;
        let mut branches = plan(specs);
        let (tx, rx) = sync_channel(CHANNEL_CAPACITY);
        let shared = Arc::new(Shared::default());
        let pipeline = Pipeline::build(&uri, &branches, &shared, tx)?;
        // `run` owns `rx` and drops it before `pipeline` goes to Null: a streaming thread blocked
        // on a full channel would otherwise deadlock the state change.
        run(&pipeline, rx, &shared, &mut branches, range, sink, cancel)
    }
}

/// One tee branch: PCM at one rate, fanned out to the specs that asked for it.
struct Branch {
    /// `None` = the source rate.
    rate: Option<u32>,
    /// `(spec index, channel layout)`.
    consumers: Vec<(usize, Channels)>,
    /// Frames received so far, at this branch's rate.
    position: u64,
    /// The requested range in this branch's frames, `[start, end)`.
    window: (u64, u64),
    /// Resampled branches hold back their latest block so `finish` can fix up the length.
    held: Option<Vec<f32>>,
    eos: bool,
}

/// Groups specs by rate. Branch 0 always runs at the source rate: it counts the source frames.
fn plan(specs: &[AudioSpec]) -> Vec<Branch> {
    let mut branches = vec![Branch::new(None)];
    for (index, spec) in specs.iter().enumerate() {
        let i = match branches.iter().position(|b| b.rate == spec.rate) {
            Some(i) => i,
            None => {
                branches.push(Branch::new(spec.rate));
                branches.len() - 1
            }
        };
        branches[i].consumers.push((index, spec.channels));
    }
    branches
}

impl Branch {
    fn new(rate: Option<u32>) -> Self {
        Self {
            rate,
            consumers: Vec::new(),
            position: 0,
            window: (0, u64::MAX),
            held: None,
            eos: false,
        }
    }

    /// `range` (source frames) in this branch's frames, as `[start, end)`.
    fn window_for(&self, range: Option<Region>, source_rate: u32) -> (u64, u64) {
        match range {
            None => (0, u64::MAX),
            Some(r) => (
                self.scale(r.start().0, source_rate),
                self.scale(r.end().0, source_rate),
            ),
        }
    }

    /// A source frame position in this branch's frames, rounded to nearest.
    fn scale(&self, frame: u64, source_rate: u32) -> u64 {
        match self.rate {
            None => frame,
            Some(rate) => {
                let num = u128::from(frame) * u128::from(rate);
                let den = u128::from(source_rate);
                ((num + den / 2) / den) as u64
            }
        }
    }

    fn push(&mut self, data: Vec<f32>, channels: usize, sink: &mut dyn BlockSink) {
        if self.rate.is_none() {
            self.deliver(&data, channels, sink);
        } else if let Some(previous) = self.held.replace(data) {
            self.deliver(&previous, channels, sink);
        }
    }

    /// Delivers the held block, trimmed or zero-padded so the branch spans exactly the source
    /// frames at its rate: `audioresample` may end a frame short or long.
    fn finish(
        &mut self,
        source_frames: u64,
        source_rate: u32,
        channels: usize,
        sink: &mut dyn BlockSink,
    ) {
        let Some(mut tail) = self.held.take() else {
            return;
        };
        let target = self.scale(source_frames, source_rate);
        let missing = target.saturating_sub(self.position) as usize;
        tail.resize(missing * channels, 0.0);
        self.deliver(&tail, channels, sink);
    }

    /// Hands the part of `data` that falls inside the window to every consumer.
    fn deliver(&mut self, data: &[f32], channels: usize, sink: &mut dyn BlockSink) {
        let window = self.window;
        let frames = (data.len() / channels) as u64;
        let first = self.position;
        self.position += frames;
        let from = window.0.saturating_sub(first).min(frames) as usize;
        let to = window.1.saturating_sub(first).min(frames) as usize;
        if from >= to {
            return;
        }
        let slice = &data[from * channels..to * channels];
        let mut mono = None;
        for &(spec, layout) in &self.consumers {
            match layout {
                Channels::Native => sink.block(spec, slice),
                Channels::Mono if channels == 1 => sink.block(spec, slice),
                Channels::Mono => {
                    let mono = mono.get_or_insert_with(|| downmix(slice, channels));
                    sink.block(spec, mono);
                }
            }
        }
    }
}

fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    let scale = 1.0 / channels as f32;
    interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() * scale)
        .collect()
}

/// The decoded stream's format before conversion.
#[derive(Copy, Clone, Debug)]
struct SourceFormat {
    rate: u32,
    channels: u16,
    depth: u32,
}

/// Written from GStreamer threads, read by the decode loop.
#[derive(Default)]
struct Shared {
    source: Mutex<Option<SourceFormat>>,
    /// Caps seen while autoplugging, outermost first; the input to [`codec_of`].
    chain: Mutex<Vec<gst::Caps>>,
}

impl Shared {
    fn source(&self) -> Option<SourceFormat> {
        *self.source.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn codec(&self) -> Codec {
        let chain = self.chain.lock().unwrap_or_else(PoisonError::into_inner);
        codec_of(chain.iter().map(AsRef::as_ref))
    }
}

enum Event {
    Samples { branch: usize, data: Vec<f32> },
    Eos { branch: usize },
    Failed(DecodeError),
}

/// A pipeline that is set to Null when dropped.
struct Pipeline(gst::Pipeline);

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn element(factory: &str) -> Result<gst::Element, DecodeError> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|e| DecodeError::Failed(format!("GStreamer element {factory}: {e}")))
}

fn link_error(e: impl std::fmt::Display) -> DecodeError {
    DecodeError::Failed(format!("pipeline construction: {e}"))
}

impl Pipeline {
    fn build(
        uri: &str,
        branches: &[Branch],
        shared: &Arc<Shared>,
        tx: SyncSender<Event>,
    ) -> Result<Self, DecodeError> {
        let pipeline = Pipeline(gst::Pipeline::new());
        let source = element("uridecodebin")?;
        source.set_property("uri", uri);
        let tee = element("tee")?;
        pipeline.0.add_many([&source, &tee]).map_err(link_error)?;

        for (index, branch) in branches.iter().enumerate() {
            let queue = element("queue")?;
            let convert = element("audioconvert")?;
            let resample = element("audioresample")?;
            let caps = gst_audio::AudioCapsBuilder::new_interleaved()
                .format(gst_audio::AudioFormat::F32le)
                .rate_if_some(branch.rate.and_then(|r| i32::try_from(r).ok()))
                .build();
            // sync=false: an appsink otherwise paces buffers against the clock, in real time.
            let appsink = gst_app::AppSink::builder().caps(&caps).sync(false).build();
            appsink.set_callbacks(appsink_callbacks(index, tx.clone()));
            let chain = [&queue, &convert, &resample, appsink.upcast_ref()];
            pipeline.0.add_many(chain).map_err(link_error)?;
            gst::Element::link_many(chain).map_err(link_error)?;
            tee.link(&queue).map_err(link_error)?;
        }

        let chain = Arc::clone(shared);
        source.connect("autoplug-continue", false, move |args| {
            if let Ok(caps) = args[2].get::<gst::Caps>() {
                chain
                    .chain
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(caps);
            }
            Some(true.to_value())
        });

        let tee_sink = tee.static_pad("sink").expect("tee has a sink pad");
        let format = Arc::clone(shared);
        let pad_target = tee_sink.downgrade();
        source.connect_pad_added(move |_, pad| {
            let Some(tee_sink) = pad_target.upgrade() else {
                return;
            };
            let Some(caps) = pad.current_caps() else {
                return;
            };
            let Ok(info) = gst_audio::AudioInfo::from_caps(&caps) else {
                return;
            };
            if tee_sink.is_linked() {
                return;
            }
            *format.source.lock().unwrap_or_else(PoisonError::into_inner) = Some(SourceFormat {
                rate: info.rate(),
                channels: u16::try_from(info.channels()).unwrap_or(u16::MAX),
                depth: info.depth(),
            });
            let _ = pad.link(&tee_sink);
        });

        // Without an audio stream nothing ever reaches the sinks and the pipeline would never
        // preroll, so the decode loop would wait forever.
        let no_audio_tx = tx.clone();
        let no_audio_target = tee_sink.downgrade();
        source.connect_no_more_pads(move |_| {
            if no_audio_target.upgrade().is_some_and(|p| !p.is_linked()) {
                let _ = no_audio_tx.send(Event::Failed(DecodeError::Unsupported(
                    "no audio stream".into(),
                )));
            }
        });

        let bus = pipeline.0.bus().expect("a pipeline has a bus");
        let error_tx = tx;
        bus.set_sync_handler(move |_, message| {
            if let gst::MessageView::Error(err) = message.view() {
                let _ = error_tx.send(Event::Failed(decode_error(err)));
            }
            gst::BusSyncReply::Drop
        });

        Ok(pipeline)
    }
}

fn appsink_callbacks(branch: usize, tx: SyncSender<Event>) -> gst_app::AppSinkCallbacks {
    let eos_tx = tx.clone();
    gst_app::AppSinkCallbacks::builder()
        .new_sample(move |appsink| {
            let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
            let Some(data) = f32_samples(&sample) else {
                return Ok(gst::FlowSuccess::Ok);
            };
            tx.send(Event::Samples { branch, data })
                .map_err(|_| gst::FlowError::Flushing)?;
            Ok(gst::FlowSuccess::Ok)
        })
        .eos(move |_| {
            let _ = eos_tx.send(Event::Eos { branch });
        })
        .build()
}

fn f32_samples(sample: &gst::Sample) -> Option<Vec<f32>> {
    let map = sample.buffer()?.map_readable().ok()?;
    Some(
        map.as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect(),
    )
}

fn decode_error(err: &gst::message::Error) -> DecodeError {
    let e = err.error();
    let unsupported = e.matches(gst::StreamError::TypeNotFound)
        || e.matches(gst::StreamError::CodecNotFound)
        || e.matches(gst::StreamError::WrongType);
    let text = match err.debug() {
        Some(debug) => format!("{e} ({debug})"),
        None => e.to_string(),
    };
    if unsupported {
        DecodeError::Unsupported(text)
    } else {
        DecodeError::Failed(text)
    }
}

/// Plays the pipeline and pumps events into `sink` on the calling thread until every branch has
/// reached end of stream, an error arrives, or `cancel` is set.
fn run(
    pipeline: &Pipeline,
    rx: Receiver<Event>,
    shared: &Shared,
    branches: &mut [Branch],
    range: Option<Region>,
    sink: &mut dyn BlockSink,
    cancel: &CancelToken,
) -> Result<AudioProps, DecodeError> {
    if pipeline.0.set_state(gst::State::Playing).is_err() {
        return Err(rx
            .try_iter()
            .find_map(|e| match e {
                Event::Failed(e) => Some(e),
                _ => None,
            })
            .unwrap_or_else(|| DecodeError::Failed("pipeline failed to start".into())));
    }

    let mut begun: Option<AudioProps> = None;
    loop {
        if cancel.is_cancelled() {
            return Err(DecodeError::Cancelled);
        }
        match rx.recv_timeout(POLL) {
            Ok(Event::Samples { branch, data }) => {
                let props = begin(&mut begun, pipeline, shared, branches, range, sink)?;
                let channels = usize::from(props.channels);
                branches[branch].push(data, channels, sink);
            }
            Ok(Event::Eos { branch }) => {
                branches[branch].eos = true;
                if branches.iter().all(|b| b.eos) {
                    let props = begin(&mut begun, pipeline, shared, branches, range, sink)?.clone();
                    let frames = branches[0].position;
                    let channels = usize::from(props.channels);
                    for b in branches.iter_mut() {
                        b.finish(frames, props.sample_rate, channels, sink);
                    }
                    return Ok(AudioProps {
                        frames: Some(frames),
                        ..props
                    });
                }
            }
            Ok(Event::Failed(e)) => return Err(e),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(DecodeError::Failed("pipeline stopped unexpectedly".into()));
            }
        }
    }
}

/// Calls `sink.begin` and sets the branch windows on the first call; returns the props.
fn begin<'a>(
    begun: &'a mut Option<AudioProps>,
    pipeline: &Pipeline,
    shared: &Shared,
    branches: &mut [Branch],
    range: Option<Region>,
    sink: &mut dyn BlockSink,
) -> Result<&'a AudioProps, DecodeError> {
    if begun.is_none() {
        let source = shared
            .source()
            .ok_or_else(|| DecodeError::Failed("no decoded audio format".into()))?;
        let props = props(pipeline, shared, source);
        sink.begin(&props);
        for branch in branches.iter_mut() {
            branch.window = branch.window_for(range, source.rate);
        }
        *begun = Some(props);
    }
    Ok(begun.as_ref().expect("set above"))
}

/// Source properties at `begin` time; `frames` is the container's duration estimate.
fn props(pipeline: &Pipeline, shared: &Shared, source: SourceFormat) -> AudioProps {
    let codec = shared.codec();
    AudioProps {
        sample_rate: source.rate,
        channels: source.channels,
        bit_depth: bit_depth(&codec, source.depth),
        frames: pipeline
            .0
            .query_duration::<gst::ClockTime>()
            .map(|d| crate::frames_from_ns(d.nseconds(), source.rate)),
        codec,
    }
}

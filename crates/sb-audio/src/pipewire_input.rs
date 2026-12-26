//! The PipeWire live input adapter (ADR-0044): the default audio input device as a live
//! beat source for the tempo dialog.
//!
//! Mirroring `pipewire_output.rs`: pipewire-rs types are `!Send`, so the mainloop, context,
//! core and stream are created inside the capture thread and never leave it. The owner
//! reaches the thread through a command channel; a poll timer dispatches commands, and the
//! stream's callbacks (state changes, format negotiation, process) run on the same
//! mainloop — RT_PROCESS is deliberately not set, as in the output engine. Every port call
//! returns at once (ADR-0005): the daemon connect and stream negotiation happen
//! asynchronously on the capture thread, and failures arrive as
//! `AdapterEvent::LiveInputError` with a domain-terms message ("audio server unavailable",
//! "no input device", "input device busy", "permission denied") — whether the input could
//! not be opened or the capture stream failed mid-session. `start` while a stream exists
//! and `stop` while none does are no-ops; after a failure the stream is torn down, so a
//! later `start` retries.
//!
//! No raw audio crosses the port (ADR-0005): the capture thread downmixes each block to
//! mono (channel mean), resamples to the analyzer's 44.1 kHz with rubato — the same
//! conversion sb-decode applies for the batch analyzer SPI — feeds `sb_analyzer_tempo`'s
//! realtime estimator, and emits readings only: `LiveInputLevel` buckets (min/max per
//! captured block, at most ~100 per second) and `LiveInputTempo` readings whenever the
//! estimator's reading changes. The block-processing path ([`BlockProcessor`]) is
//! daemon-free and unit-tested headless; the daemon itself is exercised only by the
//! `SB_PIPEWIRE_TEST=1` gated test.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use sb_analyzer_tempo::live::{LiveReading, LiveTempo};
use sb_core::{AdapterEvent, EventSink, LiveInput};
use spa::pod::Pod;

/// How often the capture thread polls its command channel.
const POLL: Duration = Duration::from_millis(5);
/// How long a start may negotiate (reach Streaming) before the poll timer fails it with
/// the "no input device" notice.
const NEGOTIATE_TIMEOUT: Duration = Duration::from_secs(3);
/// The analyzer's rate; captured audio is resampled to it (ADR-0044).
const ANALYZER_RATE: u32 = 44_100;
/// Mono input frames per rubato `process` call, as in sb-decode's backend.
const RESAMPLE_CHUNK: usize = 1024;

/// Commands from the owner to the capture thread. Nothing pipewire touches crosses
/// threads; the owner reaches the adapter only through this channel.
enum Command {
    /// Opens the input stream and connects it to the default source, asynchronously; a
    /// no-op while a stream exists. Failures arrive as `LiveInputError` events.
    Start,
    /// Tears the stream down; emissions end (a few in-flight events may still arrive).
    Stop,
}

/// State shared by the command timer and the stream callbacks, all on the capture thread.
struct Shared {
    /// Negotiated capture rate; 0 until the format param arrives.
    rate: u32,
    /// Negotiated channel count; 0 until the format param arrives.
    channels: u16,
    /// A start is negotiating; the poll timer fails it after [`NEGOTIATE_TIMEOUT`].
    start_pending: bool,
    /// When the pending start gives up on the stream.
    start_deadline: Option<Instant>,
    /// A stream error was seen and reported; the poll timer tears the stream down (dropping
    /// it inside its own callback is not allowed).
    teardown: bool,
    /// The event sink, for error notices emitted outside the block processor.
    sink: EventSink,
    /// The daemon-free block-processing path.
    processor: BlockProcessor,
}

/// The stream and its listener, dropped listener-first so no callback outlives the
/// stream it is registered on.
type StreamSlot = (
    pw::stream::StreamListener<Rc<RefCell<Shared>>>,
    pw::stream::StreamBox<'static>,
);

/// The [`LiveInput`] adapter. Every method returns at once; results and failures arrive as
/// events through the sink. Dropping the adapter stops the capture thread and releases the
/// device.
pub struct PipeWireLiveInput {
    tx: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl PipeWireLiveInput {
    /// Spawns the capture thread and creates its mainloop and context (no daemon connection
    /// yet — that is deferred to the first `start`, so a missing server surfaces as a
    /// `LiveInputError` event). Returns Err only when the thread itself cannot start.
    pub fn new(sink: EventSink) -> Result<Self, String> {
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (init_tx, init_rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("sb-audio-pipewire-input".into())
            .spawn(move || input_thread(cmd_rx, init_tx, sink))
            .map_err(|_| "audio server unavailable".to_owned())?;
        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Some(cmd_tx),
                thread: Some(thread),
            }),
            Ok(Err(reason)) => {
                let _ = thread.join();
                Err(reason)
            }
            Err(_) => {
                let _ = thread.join();
                Err("audio server unavailable".to_owned())
            }
        }
    }
}

impl LiveInput for PipeWireLiveInput {
    fn start(&mut self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Start);
        }
    }

    fn stop(&mut self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Command::Stop);
        }
    }
}

impl Drop for PipeWireLiveInput {
    fn drop(&mut self) {
        // Disconnecting the command channel makes the capture thread quit its mainloop.
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Maps a stream error to the port's domain terms; these strings surface in the dialog.
fn domain_input_error(reason: &str) -> String {
    if reason.contains("busy") {
        "input device busy".to_owned()
    } else if reason.contains("permission") || reason.contains("denied") {
        "permission denied".to_owned()
    } else {
        "no input device".to_owned()
    }
}

/// The capture thread body: owns every pipewire object. Sends the init result back, then
/// runs the mainloop until the command channel disconnects.
fn input_thread(cmd: Receiver<Command>, init: Sender<Result<(), String>>, sink: EventSink) {
    pw::init();
    let mainloop = match pw::main_loop::MainLoopRc::new(None) {
        Ok(mainloop) => mainloop,
        Err(e) => {
            log::warn!("cannot create the PipeWire main loop: {e}");
            let _ = init.send(Err("audio server unavailable".to_owned()));
            return;
        }
    };
    let context = match pw::context::ContextRc::new(&mainloop, None) {
        Ok(context) => context,
        Err(e) => {
            log::warn!("cannot create the PipeWire context: {e}");
            let _ = init.send(Err("audio server unavailable".to_owned()));
            return;
        }
    };
    if init.send(Ok(())).is_err() {
        return;
    }

    // The daemon connection is deferred to the first Start, so a missing server surfaces as a
    // `LiveInputError` event. The connected core is leaked as `&'static`: streams borrow it,
    // PipeWire objects live until this thread exits, and one leaked handle per adapter is
    // fine (as in the output engine).
    let core: Rc<RefCell<Option<&'static pw::core::CoreRc>>> = Rc::new(RefCell::new(None));
    let shared = Rc::new(RefCell::new(Shared {
        rate: 0,
        channels: 0,
        start_pending: false,
        start_deadline: None,
        teardown: false,
        sink: sink.clone(),
        processor: BlockProcessor::new(sink),
    }));
    let slot: Rc<RefCell<Option<StreamSlot>>> = Rc::new(RefCell::new(None));

    let timer = {
        let ml = mainloop.clone();
        let core = core.clone();
        let shared = shared.clone();
        let slot = slot.clone();
        mainloop.loop_().add_timer(move |_expirations| {
            loop {
                match cmd.try_recv() {
                    Ok(command) => handle_command(command, &context, &core, &shared, &slot),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        // The owner dropped the adapter: tear down and quit.
                        *slot.borrow_mut() = None;
                        ml.quit();
                        break;
                    }
                }
            }
            // A stream error was reported from the state callback: drop the stream here,
            // outside its own callback.
            let teardown = shared.borrow().teardown;
            if teardown {
                *slot.borrow_mut() = None;
                let mut s = shared.borrow_mut();
                s.teardown = false;
                s.start_pending = false;
                s.start_deadline = None;
                s.rate = 0;
                s.channels = 0;
            }
            // A start whose stream neither reached Streaming nor errored in time fails
            // with the domain notice; the half-negotiated stream is torn down, so a later
            // start retries.
            let expired = {
                let s = shared.borrow();
                s.start_pending && s.start_deadline.is_some_and(|d| Instant::now() >= d)
            };
            if expired {
                *slot.borrow_mut() = None;
                let mut s = shared.borrow_mut();
                s.start_pending = false;
                s.start_deadline = None;
                s.rate = 0;
                s.channels = 0;
                s.sink.emit(AdapterEvent::LiveInputError {
                    message: "no input device".to_owned(),
                });
            }
        })
    };
    timer
        .update_timer(Some(POLL), Some(POLL))
        .into_sync_result()
        .expect("arm the poll timer");
    mainloop.run();
}

/// Applies one command from the owner. Runs on the capture thread.
fn handle_command(
    command: Command,
    context: &pw::context::ContextRc,
    core: &Rc<RefCell<Option<&'static pw::core::CoreRc>>>,
    shared: &Rc<RefCell<Shared>>,
    slot: &Rc<RefCell<Option<StreamSlot>>>,
) {
    match command {
        Command::Start => {
            // Start while a stream exists (started or still negotiating) is a no-op.
            if slot.borrow().is_some() {
                return;
            }
            if core.borrow().is_none() {
                match context.connect_rc(None) {
                    Ok(connected) => *core.borrow_mut() = Some(Box::leak(Box::new(connected))),
                    Err(e) => {
                        log::warn!("cannot connect to the PipeWire daemon: {e}");
                        shared.borrow().sink.emit(AdapterEvent::LiveInputError {
                            message: "audio server unavailable".to_owned(),
                        });
                        return;
                    }
                }
            }
            {
                let mut s = shared.borrow_mut();
                s.rate = 0;
                s.channels = 0;
                s.start_pending = true;
                s.start_deadline = Some(Instant::now() + NEGOTIATE_TIMEOUT);
                s.processor.reset(0, 0);
            }
            let opened = {
                let core = core.borrow();
                open_stream(core.as_ref().expect("connected above"), shared)
            };
            match opened {
                Ok(stream) => *slot.borrow_mut() = Some(stream),
                Err(reason) => {
                    log::warn!("live input: {reason}");
                    let mut s = shared.borrow_mut();
                    s.start_pending = false;
                    s.start_deadline = None;
                    s.sink.emit(AdapterEvent::LiveInputError {
                        message: "no input device".to_owned(),
                    });
                }
            }
        }
        Command::Stop => {
            *slot.borrow_mut() = None;
            let mut s = shared.borrow_mut();
            s.rate = 0;
            s.channels = 0;
            s.start_pending = false;
            s.start_deadline = None;
            s.teardown = false;
        }
    }
}

/// Creates the input stream, registers its callbacks and connects it to the default
/// source. Everything created here stays on the capture thread.
fn open_stream(
    core: &'static pw::core::CoreRc,
    shared: &Rc<RefCell<Shared>>,
) -> Result<StreamSlot, String> {
    let stream = pw::stream::StreamBox::new(
        core,
        "samplebrowser-input",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::NODE_NAME => "samplebrowser-input",
        },
    )
    .map_err(|e| format!("cannot create the stream: {e}"))?;

    let listener = stream
        .add_local_listener_with_user_data(shared.clone())
        .state_changed(move |_, s: &mut Rc<RefCell<Shared>>, old, new| {
            log::debug!("live input stream state: {old:?} -> {new:?}");
            let mut shared = s.borrow_mut();
            match &new {
                pw::stream::StreamState::Error(reason) => {
                    // Whether the open failed or the capture failed mid-session, the
                    // notice is the same event; the poll timer tears the stream down.
                    // Report only the first error of a stream.
                    log::warn!("live input stream error: {reason}");
                    if !shared.teardown {
                        shared.start_pending = false;
                        shared.start_deadline = None;
                        shared.teardown = true;
                        let message = domain_input_error(reason);
                        shared.sink.emit(AdapterEvent::LiveInputError { message });
                    }
                }
                pw::stream::StreamState::Streaming => {
                    shared.start_pending = false;
                    shared.start_deadline = None;
                }
                _ => {}
            }
        })
        .param_changed(move |_, s: &mut Rc<RefCell<Shared>>, id, param| {
            // NULL means to clear the format.
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param)
            else {
                return;
            };
            if media_type != spa::param::format::MediaType::Audio
                || media_subtype != spa::param::format::MediaSubtype::Raw
            {
                return;
            }
            let mut format = spa::param::audio::AudioInfoRaw::new();
            if format.parse(param).is_err() {
                return;
            }
            if format.format() != spa::param::audio::AudioFormat::F32LE {
                // Only F32LE was offered; anything else is a negotiation surprise.
                log::warn!(
                    "live input negotiated {:?}, expected F32LE",
                    format.format()
                );
                return;
            }
            let rate = format.rate();
            let channels = format.channels() as u16;
            log::debug!("live input format: {rate} Hz, {channels} ch");
            let mut shared = s.borrow_mut();
            shared.rate = rate;
            shared.channels = channels;
            shared.processor.reset(rate, channels);
        })
        .process(move |stream, s: &mut Rc<RefCell<Shared>>| {
            process(stream, s);
        })
        .register()
        .map_err(|e| format!("cannot register the stream listener: {e}"))?;

    // Format param: F32LE with the rate and channels left open, so the graph negotiates
    // the source's native format and the adapter converts it (ADR-0044: format negotiation
    // is adapter-internal). RT_PROCESS is deliberately not set, as in the output engine:
    // the process callback runs on the mainloop, serialized with the command timer.
    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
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
    let mut params: Vec<&Pod> = vec![Pod::from_bytes(&values).expect("a serialized pod")];

    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("cannot connect the stream: {e}"))?;
    Ok((listener, stream))
}

/// The capture pump: the server dequeued a buffer of captured samples. Converts them and
/// hands them to the block processor. Runs on the capture thread.
fn process(stream: &pw::stream::Stream, shared: &mut Rc<RefCell<Shared>>) {
    let (rate, channels) = {
        let s = shared.borrow();
        (s.rate, s.channels)
    };
    if rate == 0 || channels == 0 {
        return; // the format param has not arrived yet
    }
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let (offset, size) = {
        let chunk = data.chunk();
        (chunk.offset() as usize, chunk.size() as usize)
    };
    let Some(bytes) = data.data() else {
        return;
    };
    if offset + size > bytes.len() {
        return;
    }
    let (words, _) = bytes[offset..offset + size].as_chunks::<4>();
    let samples: Vec<f32> = words.iter().map(|w| f32::from_le_bytes(*w)).collect();
    shared.borrow_mut().processor.process_block(&samples);
}

/// The daemon-free block-processing path: downmix, resample, estimator feed and event
/// emission. Unit-tested headless with synthetic interleaved blocks.
struct BlockProcessor {
    sink: EventSink,
    estimator: LiveTempo,
    resampler: Option<SincFixedIn<f32>>,
    src_rate: u32,
    channels: u16,
    /// Mono frames accumulated towards a full resampler chunk.
    pending: Vec<f32>,
    /// Level bucket accumulator: extrema and frames since the last emission. The extrema
    /// start at the sentinels so the first sample of a bucket sets them.
    level_min: f32,
    level_max: f32,
    level_frames: u64,
    /// The last tempo reading emitted, so a reading is emitted when it changes.
    last_tempo: Option<LiveReading>,
}

impl BlockProcessor {
    fn new(sink: EventSink) -> Self {
        Self {
            sink,
            estimator: LiveTempo::new(),
            resampler: None,
            src_rate: 0,
            channels: 0,
            pending: Vec::new(),
            level_min: f32::INFINITY,
            level_max: f32::NEG_INFINITY,
            level_frames: 0,
            last_tempo: None,
        }
    }

    /// Starts a new capture session at the negotiated format: a fresh estimator and
    /// resampler. `src_rate` 0 (format not yet negotiated) drops input until the format
    /// param arrives.
    fn reset(&mut self, src_rate: u32, channels: u16) {
        self.estimator = LiveTempo::new();
        self.pending.clear();
        self.level_min = f32::INFINITY;
        self.level_max = f32::NEG_INFINITY;
        self.level_frames = 0;
        self.last_tempo = None;
        self.src_rate = src_rate;
        self.channels = channels;
        self.resampler = None;
        if src_rate == 0 || channels == 0 || src_rate == ANALYZER_RATE {
            return;
        }
        // The same conversion sb-decode applies for the batch analyzer SPI.
        let params = SincInterpolationParameters {
            sinc_len: 64,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 128,
            window: WindowFunction::BlackmanHarris2,
        };
        let ratio = f64::from(ANALYZER_RATE) / f64::from(src_rate);
        match SincFixedIn::<f32>::new(ratio, 2.0, params, RESAMPLE_CHUNK, 1) {
            Ok(resampler) => self.resampler = Some(resampler),
            Err(e) => {
                log::warn!("rubato: {e}; live input drops capture at {src_rate} Hz");
                self.src_rate = 0;
            }
        }
    }

    /// Processes one captured block of interleaved f32 samples at the negotiated format.
    fn process_block(&mut self, interleaved: &[f32]) {
        let channels = usize::from(self.channels);
        if self.src_rate == 0 || channels == 0 {
            return;
        }
        let frames = interleaved.len() / channels;
        if frames == 0 {
            return;
        }
        let interleaved = &interleaved[..frames * channels];

        // Level bucket over the captured samples, emitted at most ~100 times per second
        // (one bucket per 10 ms of capture), so the event queue stays bounded.
        for &sample in interleaved {
            self.level_min = self.level_min.min(sample);
            self.level_max = self.level_max.max(sample);
        }
        self.level_frames += frames as u64;
        let bucket = (u64::from(self.src_rate) / 100).max(1);
        if self.level_frames >= bucket {
            self.sink.emit(AdapterEvent::LiveInputLevel {
                min: self.level_min,
                max: self.level_max,
            });
            self.level_min = f32::INFINITY;
            self.level_max = f32::NEG_INFINITY;
            self.level_frames = 0;
        }

        // Downmix to mono (channel mean), as `Channels::Mono` specifies.
        let mono: Vec<f32> = interleaved
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect();
        if self.src_rate == ANALYZER_RATE {
            self.feed(&mono);
            return;
        }
        self.pending.extend_from_slice(&mono);
        while self.pending.len() >= RESAMPLE_CHUNK {
            let chunk: Vec<f32> = self.pending.drain(..RESAMPLE_CHUNK).collect();
            let Some(resampler) = self.resampler.as_mut() else {
                self.pending.clear();
                return;
            };
            match resampler.process(&[&chunk[..]], None) {
                Ok(out) => self.feed(&out[0]),
                Err(e) => {
                    log::warn!("rubato: {e}");
                    self.pending.clear();
                    return;
                }
            }
        }
    }

    /// Feeds mono 44.1 kHz samples to the estimator and emits a tempo reading whenever
    /// the estimator's reading changes.
    fn feed(&mut self, mono: &[f32]) {
        if mono.is_empty() {
            return;
        }
        self.estimator.push(mono);
        if let Some(reading) = self.estimator.reading()
            && Some(reading) != self.last_tempo
        {
            self.sink.emit(AdapterEvent::LiveInputTempo {
                bpm: reading.bpm,
                confidence: reading.confidence,
            });
            self.last_tempo = Some(reading);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::event_channel;
    use sb_core::signals::click_track;

    fn collect(queue: &sb_core::EventQueue) -> Vec<AdapterEvent> {
        queue.drain().collect()
    }

    fn tempos(events: &[AdapterEvent]) -> Vec<f32> {
        events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::LiveInputTempo { bpm, confidence } => {
                    assert!((0.0..=1.0).contains(confidence), "confidence {confidence}");
                    Some(*bpm)
                }
                _ => None,
            })
            .collect()
    }

    fn level_count(events: &[AdapterEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, AdapterEvent::LiveInputLevel { .. }))
            .count()
    }

    #[test]
    fn level_buckets_are_throttled_to_a_hundred_per_second() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(48_000, 2);
        // One second of a constant 0.5 on both channels, in 480-frame blocks.
        let block = vec![0.5f32; 480 * 2];
        for _ in 0..100 {
            processor.process_block(&block);
        }
        let events = collect(&queue);
        assert_eq!(level_count(&events), 100, "events: {}", events.len());
        for e in &events {
            match e {
                AdapterEvent::LiveInputLevel { min, max } => {
                    assert_eq!((*min, *max), (0.5, 0.5));
                }
                _ => panic!("unexpected event: {e:?}"),
            }
        }
    }

    #[test]
    fn level_bucket_carries_the_block_extrema() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(44_100, 1);
        // 441 frames (one 10 ms bucket at 44.1 kHz): a ramp from -1 to 1.
        let ramp: Vec<f32> = (0..441).map(|i| -1.0 + 2.0 * i as f32 / 440.0).collect();
        processor.process_block(&ramp);
        let events = collect(&queue);
        assert_eq!(events.len(), 1);
        match &events[0] {
            AdapterEvent::LiveInputLevel { min, max } => {
                assert!((*min - -1.0).abs() < 1e-6, "min {min}");
                assert!((*max - 1.0).abs() < 1e-6, "max {max}");
            }
            other => panic!("expected a level event, got {other:?}"),
        }
    }

    #[test]
    fn downmix_averages_the_channels() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(44_100, 2);
        // Anti-phase stereo cancels to silence in the mono mean: no onsets, no tempo.
        let mut block = Vec::new();
        for i in 0..44_100 * 8 {
            let s = if i % 2 == 0 { 0.25 } else { -0.25 };
            block.push(s);
            block.push(-s);
        }
        processor.process_block(&block);
        let events = collect(&queue);
        assert!(
            tempos(&events).is_empty(),
            "anti-phase stereo must not read a tempo: {events:?}"
        );
        // The level buckets still see the captured samples themselves.
        assert!(
            events.iter().any(|e| matches!(e, AdapterEvent::LiveInputLevel { min, max } if *min < 0.0 && *max > 0.0)),
            "no level event with the captured extrema: {events:?}"
        );
    }

    #[test]
    fn no_tempo_reading_before_the_first_scorable_window() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(44_100, 1);
        let clicks = click_track(120.0, 44_100, 1, 44_100 * 5);
        processor.process_block(&clicks.samples);
        let events = collect(&queue);
        assert!(
            tempos(&events).is_empty(),
            "5 s of audio must not read a tempo yet: {events:?}"
        );
        assert!(level_count(&events) > 0);
    }

    #[test]
    fn click_track_at_the_native_rate_reads_its_tempo() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(44_100, 1);
        let clicks = click_track(120.0, 44_100, 1, 44_100 * 30);
        for chunk in clicks.samples.chunks(4096) {
            processor.process_block(chunk);
        }
        let events = collect(&queue);
        let found = tempos(&events);
        let last = *found.last().expect("no tempo reading after 30 s");
        assert!((last - 120.0).abs() <= 0.5, "read {last} BPM");
    }

    #[test]
    fn click_track_at_48k_stereo_is_resampled_and_reads_its_tempo() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(48_000, 2);
        // 30 s at 48 kHz, stereo, fed in 480-frame blocks as a device would deliver them.
        let clicks = click_track(120.0, 48_000, 2, 48_000 * 30);
        for chunk in clicks.samples.chunks(480 * 2) {
            processor.process_block(chunk);
        }
        let events = collect(&queue);
        let found = tempos(&events);
        let last = *found.last().expect("no tempo reading after 30 s");
        // A wrong resample ratio would read ~130.6 or ~110.25 BPM.
        assert!((last - 120.0).abs() <= 0.5, "read {last} BPM");
        // Level buckets at 48 kHz: one per 480 frames, 100 per second of capture.
        assert_eq!(level_count(&events), 3000);
    }

    #[test]
    fn a_new_session_reemits_the_reading() {
        let (sink, queue, _wake) = event_channel();
        let mut processor = BlockProcessor::new(sink);
        processor.reset(44_100, 1);
        let clicks = click_track(120.0, 44_100, 1, 44_100 * 10);
        processor.process_block(&clicks.samples);
        let first = collect(&queue);
        assert!(!tempos(&first).is_empty());
        // Restarting the session clears the emitted reading, so the same tempo is
        // emitted again rather than suppressed as a duplicate.
        processor.reset(44_100, 1);
        processor.process_block(&clicks.samples);
        let second = collect(&queue);
        assert!(!tempos(&second).is_empty());
    }
}

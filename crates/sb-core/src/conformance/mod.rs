//! Conformance kit for [`Decoder`] and [`Player`] implementations (feature `conformance`,
//! ADR-0008).
//!
//! Every decoder and player adapter calls these checks from its integration tests:
//!
//! ```ignore
//! sb_core::conformance::check_decoder(&MyDecoder::new()).unwrap_or_else(|e| panic!("{e}"));
//! sb_core::conformance::check_player(&|sink| {
//!     let (player, capture) = MyPlayer::with_capture(sink);
//!     (Box::new(player), Box::new(capture))
//! })
//! .unwrap_or_else(|e| panic!("{e}"));
//! ```
//!
//! Checks return the first failed property as a [`ConformanceError`]. Lossless formats must be
//! exact. Lossy formats are measured, not judged: [`measure_lossy_offsets`] reports where each
//! backend puts the impulse so the adapter can document and assert its own tolerance.
//!
//! Fixtures needing an external encoder (`flac`, `lame`, `ffmpeg` with libvorbis) are skipped
//! with a message on stderr when the tool is missing.

mod fixtures;

pub use fixtures::{
    Content, Fixture, FixtureDir, FixtureError, FixtureSpec, Format, write_fixture,
};

use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::analysis::{AudioProps, AudioSpec, BlockSink, CancelToken, DecodeError, Decoder};
use crate::event::{AdapterEvent, EventQueue, EventSink, event_channel};
use crate::pcm::Pcm;
use crate::ports::{Player, ScrubFeel};
use crate::timeline::{Frame, Region};

/// How long a check waits for any single expected event or amount of output.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The output a player has rendered, for tests. Player adapters expose a constructor behind
/// their own test feature that renders into a `CaptureOutput` instead of an audio device;
/// rendering faster than real time is allowed.
pub trait CaptureOutput: Send {
    /// Interleaved `f32` samples at the source rate and channel count, rendered (passed to the
    /// output, not merely buffered or queued) since the previous call.
    fn take(&self) -> Vec<f32>;
    fn channels(&self) -> u16;
}

/// Builds a player and its capture, reporting through the given sink.
pub type MakePlayer<'a> = &'a dyn Fn(EventSink) -> (Box<dyn Player>, Box<dyn CaptureOutput>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConformanceError {
    /// The scenario or fixture being checked.
    pub check: String,
    /// The guarantee that failed, e.g. `"first rendered frame after a paused seek"`.
    pub property: &'static str,
    pub detail: String,
}

impl fmt::Display for ConformanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "conformance [{}]: {} failed: {}",
            self.check, self.property, self.detail
        )
    }
}

impl std::error::Error for ConformanceError {}

fn fail<T>(
    check: &str,
    property: &'static str,
    detail: impl Into<String>,
) -> Result<T, ConformanceError> {
    Err(ConformanceError {
        check: check.to_owned(),
        property,
        detail: detail.into(),
    })
}

fn ensure(
    ok: bool,
    check: &str,
    property: &'static str,
    detail: impl FnOnce() -> String,
) -> Result<(), ConformanceError> {
    if ok {
        Ok(())
    } else {
        fail(check, property, detail())
    }
}

fn setup_error(e: impl fmt::Display) -> ConformanceError {
    ConformanceError {
        check: "fixtures".into(),
        property: "fixture generation",
        detail: e.to_string(),
    }
}

/// Writes `spec`, or returns `None` (with a note on stderr) when its encoder is missing.
fn optional_fixture(
    dir: &FixtureDir,
    name: &str,
    spec: FixtureSpec,
) -> Result<Option<Fixture>, ConformanceError> {
    match dir.write(name, spec) {
        Ok(f) => Ok(Some(f)),
        Err(FixtureError::EncoderMissing { tool, reason }) => {
            eprintln!(
                "conformance: skipping {:?} fixture, {tool} unavailable: {reason}",
                spec.format
            );
            Ok(None)
        }
        Err(e) => Err(setup_error(e)),
    }
}

/// The lossless fixtures [`check_decoder`] runs on: 16-bit WAV, float WAV, AIFF, and FLAC
/// when `flac` is available. Impulses sit at odd frames to catch off-by-one errors.
pub fn decoder_fixtures(dir: &FixtureDir) -> Result<Vec<Fixture>, ConformanceError> {
    let specs = [
        ("wav16", Format::Wav16, 44_100, 2, 44_100, 30_001),
        ("wavf32", Format::WavF32, 48_000, 1, 48_000, 12_345),
        ("aiff16", Format::Aiff16, 44_100, 2, 22_050, 20_001),
        ("flac16", Format::Flac16, 96_000, 2, 96_000, 33_333),
    ];
    let mut out = Vec::new();
    for (name, format, sample_rate, channels, frames, at) in specs {
        let spec = FixtureSpec {
            format,
            sample_rate,
            channels,
            frames,
            content: Content::Impulse { at },
        };
        out.extend(optional_fixture(dir, name, spec)?);
    }
    Ok(out)
}

/// Collects every block per spec and checks the `BlockSink` call order.
#[derive(Default)]
struct Collect {
    begun: Option<AudioProps>,
    block_before_begin: bool,
    streams: Vec<Vec<f32>>,
    cancel_after_blocks: Option<(usize, CancelToken)>,
    blocks: usize,
}

impl BlockSink for Collect {
    fn begin(&mut self, props: &AudioProps) {
        self.begun = Some(props.clone());
    }

    fn block(&mut self, spec: usize, data: &[f32]) {
        if self.begun.is_none() {
            self.block_before_begin = true;
        }
        if self.streams.len() <= spec {
            self.streams.resize(spec + 1, Vec::new());
        }
        self.streams[spec].extend_from_slice(data);
        self.blocks += 1;
        if let Some((after, token)) = &self.cancel_after_blocks
            && self.blocks >= *after
        {
            token.cancel();
        }
    }
}

/// Frames where any channel exceeds half scale.
fn impulse_frames(samples: &[f32], channels: usize) -> Vec<u64> {
    samples
        .chunks(channels)
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|s| s.abs() > 0.5))
        .map(|(i, _)| i as u64)
        .collect()
}

/// Checks one decoded stream that should hold `expected_frames` frames of the impulse fixture,
/// with the impulse at `at` (or no impulse when `at` is `None`).
fn check_impulse_stream(
    check: &str,
    stream: &[f32],
    channels: usize,
    expected_frames: u64,
    at: Option<u64>,
) -> Result<(), ConformanceError> {
    ensure(
        stream.len().is_multiple_of(channels),
        check,
        "whole frames",
        || {
            format!(
                "{} samples is not a multiple of {channels} channels",
                stream.len()
            )
        },
    )?;
    let frames = (stream.len() / channels) as u64;
    let found = impulse_frames(stream, channels);
    let expected: Vec<u64> = at.into_iter().collect();
    ensure(found == expected, check, "impulse frame", || {
        format!(
            "impulse found at {found:?}, expected {expected:?} (relative to the first delivered frame)"
        )
    })?;
    ensure(
        frames == expected_frames,
        check,
        "delivered frame count",
        || format!("{frames} frames delivered, expected {expected_frames}"),
    )?;
    let noisy = stream
        .chunks(channels)
        .enumerate()
        .find(|(i, frame)| Some(*i as u64) != at && frame.iter().any(|s| s.abs() > 1e-6));
    ensure(
        noisy.is_none(),
        check,
        "silence outside the impulse",
        || format!("non-zero sample at frame {}", noisy.map_or(0, |(i, _)| i)),
    )?;
    if let Some(at) = at {
        let frame = &stream[at as usize * channels..(at as usize + 1) * channels];
        ensure(
            frame.iter().all(|s| *s > 0.5),
            check,
            "impulse on every channel",
            || format!("impulse frame is {frame:?}"),
        )?;
    }
    Ok(())
}

/// Runs [`check_decoder_on`] over freshly written [`decoder_fixtures`].
pub fn check_decoder(decoder: &dyn Decoder) -> Result<(), ConformanceError> {
    let dir = FixtureDir::new().map_err(setup_error)?;
    let fixtures = decoder_fixtures(&dir)?;
    check_decoder_on(decoder, &fixtures)?;
    check_decoder_cancel(decoder, &dir)
}

/// Checks the [`Decoder`] guarantees on the given lossless impulse fixtures:
/// whole-file decode puts the impulse at exactly its frame and delivers every frame; a range
/// decode starts at `range.start` and stops at `range.end`; `Channels::Mono` yields one channel;
/// two specs in one call each get a correct stream; `begin` precedes every block and the
/// returned props describe the source.
pub fn check_decoder_on(
    decoder: &dyn Decoder,
    fixtures: &[Fixture],
) -> Result<(), ConformanceError> {
    for fixture in fixtures {
        let Content::Impulse { at } = fixture.spec.content else {
            continue;
        };
        if !fixture.spec.format.is_lossless() {
            continue;
        }
        let name = fixture
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let n = fixture.spec.frames;
        let ch = usize::from(fixture.spec.channels);

        ensure(
            decoder.can_decode(&fixture.path),
            &name,
            "can_decode",
            || "can_decode returned false for a supported fixture".into(),
        )?;

        let check = format!("{name}: whole decode");
        let (props, sink) = run_decode(decoder, &fixture.path, &[AudioSpec::NATIVE], None, &check)?;
        check_props(&check, fixture, &props, &sink)?;
        check_impulse_stream(&check, stream(&sink, 0), ch, n, Some(at))?;

        let ranges = [(at - 1000, at + 1000), (at, n), (at + 1, n)];
        for (start, end) in ranges {
            let region = Region::new(Frame(start), Frame(end)).expect("valid fixture region");
            let check = format!("{name}: range [{start}, {end})");
            let (_, sink) = run_decode(
                decoder,
                &fixture.path,
                &[AudioSpec::NATIVE],
                Some(region),
                &check,
            )?;
            let expected_at = (at >= start)
                .then(|| at - start)
                .filter(|&a| a < end - start);
            check_impulse_stream(&check, stream(&sink, 0), ch, end - start, expected_at)?;
        }

        let check = format!("{name}: mono + native in one decode");
        let (_, sink) = run_decode(
            decoder,
            &fixture.path,
            &[AudioSpec::MONO, AudioSpec::NATIVE],
            None,
            &check,
        )?;
        check_impulse_stream(
            &format!("{check}, mono stream"),
            stream(&sink, 0),
            1,
            n,
            Some(at),
        )?;
        check_impulse_stream(
            &format!("{check}, native stream"),
            stream(&sink, 1),
            ch,
            n,
            Some(at),
        )?;
    }
    Ok(())
}

fn stream(sink: &Collect, spec: usize) -> &[f32] {
    sink.streams.get(spec).map_or(&[], Vec::as_slice)
}

fn run_decode(
    decoder: &dyn Decoder,
    path: &Path,
    specs: &[AudioSpec],
    range: Option<Region>,
    check: &str,
) -> Result<(AudioProps, Collect), ConformanceError> {
    let mut sink = Collect::default();
    match decoder.decode(path, specs, range, &mut sink, &CancelToken::new()) {
        Ok(props) => {
            ensure(
                !sink.block_before_begin,
                check,
                "begin before blocks",
                || "a block arrived before begin".into(),
            )?;
            Ok((props, sink))
        }
        Err(e) => fail(check, "decode succeeds", e.to_string()),
    }
}

fn check_props(
    check: &str,
    fixture: &Fixture,
    props: &AudioProps,
    sink: &Collect,
) -> Result<(), ConformanceError> {
    let spec = fixture.spec;
    let ok = |p: &AudioProps| {
        p.sample_rate == spec.sample_rate
            && p.channels == spec.channels
            && p.frames == Some(spec.frames)
    };
    ensure(
        ok(props),
        check,
        "returned props describe the source",
        || {
            format!(
                "got {props:?}, expected {} Hz, {} channels, {} frames",
                spec.sample_rate, spec.channels, spec.frames
            )
        },
    )?;
    let begun = sink.begun.as_ref();
    ensure(
        begun.is_some_and(|p| p.sample_rate == spec.sample_rate && p.channels == spec.channels),
        check,
        "begin props describe the source",
        || format!("begin got {begun:?}"),
    )
}

/// A 10 s file, cancelled from inside the sink after the first block, must return
/// `Err(Cancelled)` before delivering the whole file.
fn check_decoder_cancel(decoder: &dyn Decoder, dir: &FixtureDir) -> Result<(), ConformanceError> {
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 44_100,
        channels: 2,
        frames: 441_000,
        content: Content::Impulse { at: 400_000 },
    };
    let fixture = dir.write("cancel", spec).map_err(setup_error)?;
    let check = "cancel.wav: cancel mid-decode";
    let token = CancelToken::new();
    let mut sink = Collect {
        cancel_after_blocks: Some((1, token.clone())),
        ..Collect::default()
    };
    let result = decoder.decode(&fixture.path, &[AudioSpec::NATIVE], None, &mut sink, &token);
    ensure(
        result == Err(DecodeError::Cancelled),
        check,
        "cancelled decode returns Cancelled",
        || format!("returned {result:?}"),
    )?;
    let delivered = stream(&sink, 0).len() / 2;
    ensure(
        (delivered as u64) < spec.frames,
        check,
        "cancel stops delivery",
        || "the whole file was delivered after cancelling".into(),
    )
}

/// Where a decoder put the impulse in one lossy fixture.
#[derive(Clone, Debug, PartialEq)]
pub struct LossyOffset {
    pub format: Format,
    /// Frame of the impulse in the encoder input.
    pub expected: u64,
    /// Frame of the decoded output's largest absolute sample; `Err` if decoding failed.
    pub found: Result<u64, String>,
    pub source_frames: u64,
    /// Frames the decoder delivered.
    pub decoded_frames: u64,
}

impl LossyOffset {
    /// `found - expected`; 0 means the decoder removed priming exactly.
    pub fn offset(&self) -> Option<i64> {
        self.found
            .as_ref()
            .ok()
            .map(|&f| f as i64 - self.expected as i64)
    }
}

/// Decodes MP3 and Ogg Vorbis impulse fixtures (when their encoders exist) and reports the
/// impulse offset per format. Never fails on content; the adapter documents the numbers and
/// asserts its own tolerance.
pub fn measure_lossy_offsets(decoder: &dyn Decoder) -> Result<Vec<LossyOffset>, ConformanceError> {
    let dir = FixtureDir::new().map_err(setup_error)?;
    let mut out = Vec::new();
    for format in [Format::Mp3, Format::OggVorbis] {
        let spec = FixtureSpec {
            format,
            sample_rate: 44_100,
            channels: 2,
            frames: 44_100,
            content: Content::Impulse { at: 22_051 },
        };
        let Some(fixture) = optional_fixture(&dir, "lossy", spec)? else {
            continue;
        };
        let mut sink = Collect::default();
        let result = decoder.decode(
            &fixture.path,
            &[AudioSpec::MONO],
            None,
            &mut sink,
            &CancelToken::new(),
        );
        let mono = stream(&sink, 0);
        let found = result.map_err(|e| e.to_string()).map(|_| {
            mono.iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                .map_or(0, |(i, _)| i as u64)
        });
        out.push(LossyOffset {
            format,
            expected: 22_051,
            found,
            source_frames: spec.frames,
            decoded_frames: mono.len() as u64,
        });
    }
    Ok(out)
}

/// One player plus its capture and event queue, with everything rendered and received so far.
struct Session {
    check: String,
    player: Box<dyn Player>,
    capture: Box<dyn CaptureOutput>,
    queue: EventQueue,
    captured: Vec<f32>,
    events: Vec<AdapterEvent>,
}

impl Session {
    fn new(make: MakePlayer, check: impl Into<String>) -> Self {
        let (sink, queue, _wake) = event_channel();
        let (player, capture) = make(sink);
        Self {
            check: check.into(),
            player,
            capture,
            queue,
            captured: Vec::new(),
            events: Vec::new(),
        }
    }

    fn pump(&mut self) {
        self.captured.extend(self.capture.take());
        if let Some(event) = self.queue.recv_timeout(Duration::from_millis(2)) {
            self.events.push(event);
        }
        self.events.extend(self.queue.drain());
        self.captured.extend(self.capture.take());
    }

    /// Pumps until an event matching `pred` has been received since `from` (an index into
    /// `events`).
    fn wait_event(
        &mut self,
        from: usize,
        property: &'static str,
        pred: impl Fn(&AdapterEvent) -> bool,
    ) -> Result<AdapterEvent, ConformanceError> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(e) = self.events[from..].iter().find(|e| pred(e)) {
                return Ok(e.clone());
            }
            if Instant::now() > deadline {
                return fail(
                    &self.check,
                    property,
                    format!("timed out; events so far: {:?}", self.events),
                );
            }
            self.pump();
        }
    }

    fn wait_frames(
        &mut self,
        frames: usize,
        property: &'static str,
    ) -> Result<(), ConformanceError> {
        let ch = usize::from(self.capture.channels());
        let deadline = Instant::now() + TIMEOUT;
        while self.captured.len() < frames * ch {
            if Instant::now() > deadline {
                return fail(
                    &self.check,
                    property,
                    format!(
                        "timed out after {} of {frames} frames",
                        self.captured.len() / ch
                    ),
                );
            }
            self.pump();
        }
        Ok(())
    }

    fn load_paused(&mut self, fixture: &Fixture) -> Result<(), ConformanceError> {
        let from = self.events.len();
        self.player.load(&fixture.path, false);
        let loaded = self.wait_event(from, "load emits Loaded", |e| {
            matches!(e, AdapterEvent::Loaded { path, .. } | AdapterEvent::PlayerError { path, .. } if path == &fixture.path)
        })?;
        match loaded {
            AdapterEvent::Loaded {
                frames,
                sample_rate,
                ..
            } => ensure(
                sample_rate == fixture.spec.sample_rate
                    && frames.is_none_or(|f| f == fixture.spec.frames),
                &self.check,
                "Loaded reports the source length and rate",
                || {
                    format!(
                        "Loaded {{ frames: {frames:?}, sample_rate: {sample_rate} }}, expected {} frames at {} Hz",
                        fixture.spec.frames, fixture.spec.sample_rate
                    )
                },
            ),
            other => fail(&self.check, "load emits Loaded", format!("got {other:?}")),
        }
    }

    fn check_channels(&self, fixture: &Fixture) -> Result<(), ConformanceError> {
        let got = self.capture.channels();
        ensure(
            got == fixture.spec.channels,
            &self.check,
            "capture at the source channel count",
            || {
                format!(
                    "capture has {got} channels, source has {}",
                    fixture.spec.channels
                )
            },
        )
    }
}

fn player_fixtures(dir: &FixtureDir) -> Result<(Fixture, Fixture), ConformanceError> {
    let impulse = dir
        .write(
            "impulse",
            FixtureSpec {
                format: Format::WavF32,
                sample_rate: 44_100,
                channels: 2,
                frames: 44_100,
                content: Content::Impulse { at: 30_001 },
            },
        )
        .map_err(setup_error)?;
    let noise = dir
        .write(
            "noise",
            FixtureSpec {
                format: Format::WavF32,
                sample_rate: 44_100,
                channels: 2,
                frames: 22_050,
                content: Content::Noise { seed: 7 },
            },
        )
        .map_err(setup_error)?;
    Ok((impulse, noise))
}

/// Checks the [`Player`] guarantees through a capture output, on float WAV fixtures (so
/// rendering must be bit-exact):
///
/// - `load` emits `Loaded` with the source length and rate; capture runs at the source
///   channel count;
/// - after `seek(S)` while paused, `position() == Some(S)`; `play` then renders exactly the
///   source from frame `S` to the end, and `PlaybackEnded` follows;
/// - after `PlaybackEnded`, `seek(S)` renders nothing and emits nothing, with
///   `position() == Some(S)`; `play` then renders exactly the source from `S` to the end;
/// - with `set_loop(Some(r))`, for the whole file and for an inner region, at least three
///   periods render as `source[r.start + i % r.frames()]` bit-exactly, with no `PlaybackEnded`;
/// - `hold(r, c)` while paused plays, and settles into periods that match the crossfaded loop
///   of `Player::hold`; a second `hold` moves it to the new region;
/// - `release(at)` after a hold plays from `at` to the end, bit-exactly once the crossfade is
///   over, and `PlaybackEnded` follows;
/// - `set_loop(r)` during `hold(r, ..)`, then `release()`, goes on looping `r` bit-exactly without
///   the crossfade, with no `PlaybackEnded`;
/// - `scrub` while paused moves through the impulse forwards, no faster than `max_speed`, and
///   back through it in reverse, and comes to rest on a still target; `scrub_end` then plays on
///   to the end, bit-exactly once spun up, and `PlaybackEnded` follows;
/// - `scrub` to a target beyond `max_lag` jumps there, and `scrub_end` right after such a target
///   plays on from it (ADR-0024);
/// - after a `load` replaces a playing file, no event names the replaced file;
/// - `pcm()` becomes complete and then holds exactly the source, at its rate and channel count;
/// - `output_latency()` is safe to call in every player state and cheap enough for the sync
///   heartbeat's cadence (ADR-0053).
///
/// `make` is called once per scenario, with a fresh event channel each time.
pub fn check_player(make: MakePlayer) -> Result<(), ConformanceError> {
    let dir = FixtureDir::new().map_err(setup_error)?;
    let (impulse, noise) = player_fixtures(&dir)?;
    check_seek_and_end(make, &impulse)?;
    check_seek_after_end(make, &impulse)?;
    for region in [
        Region::whole(noise.spec.frames).expect("non-empty fixture"),
        Region::new(Frame(5_001), Frame(9_000)).expect("valid region"),
    ] {
        check_loop(make, &noise, region)?;
    }
    check_hold(make, &noise)?;
    check_hold_around_playhead(make, &noise)?;
    check_release(make, &noise)?;
    check_release_into_loop(make, &noise)?;
    check_scrub(make, &impulse)?;
    check_scrub_jumps(make, &impulse)?;
    check_replacement(make, &noise, &impulse)?;
    check_pcm(make, &noise)?;
    check_output_latency(make, &impulse)
}

/// Checks the [`Player::output_latency`] guarantee (ADR-0053): safe to call in every
/// player state — before `load`, while playing, after `stop` — and cheap enough for the
/// sync control loop, which reads it at its cadence: a call must return at once.
fn check_output_latency(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let mut s = Session::new(make, "output latency");
    const CALLS: u32 = 20;
    let start = Instant::now();
    for _ in 0..CALLS {
        let _ = s.player.output_latency();
    }
    ensure(
        start.elapsed() < Duration::from_millis(200),
        &s.check,
        "output latency is cheap and non-blocking",
        || format!("{CALLS} calls before load took {:?}", start.elapsed()),
    )?;
    s.load_paused(fixture)?;
    s.player.play();
    s.pump();
    let _ = s.player.output_latency();
    s.player.stop();
    s.pump();
    let _ = s.player.output_latency();
    Ok(())
}

const HOLD_CROSSFADE: u64 = 441;

/// One settled period of `Player::hold(region, crossfade)`, interleaved.
fn hold_period(fixture: &Fixture, region: Region, crossfade: u64) -> Vec<f32> {
    let ch = usize::from(fixture.spec.channels);
    let src = &fixture.signal.samples;
    let len = region.frames();
    let c = crossfade.min(len / 2);
    let start = region.start().0;
    let sample = |frame: i64, j: usize| -> f32 {
        usize::try_from(frame).map_or(0.0, |f| src.get(f * ch + j).copied().unwrap_or(0.0))
    };
    let mut out = Vec::with_capacity(len as usize * ch);
    for i in 0..len {
        for j in 0..ch {
            let here = sample((start + i) as i64, j);
            out.push(if i < len - c {
                here
            } else {
                let k = i - (len - c);
                let theta = std::f32::consts::FRAC_PI_2 * (k as f32 + 0.5) / c as f32;
                theta.cos() * here + theta.sin() * sample(start as i64 - c as i64 + k as i64, j)
            });
        }
    }
    out
}

impl Session {
    /// Checks that, from `search_from` frames on, the capture settles into two consecutive
    /// periods of `period` (within float rounding of the gains).
    fn ensure_settled(
        &self,
        channels: u16,
        period: &[f32],
        search_from: usize,
        property: &'static str,
    ) -> Result<(), ConformanceError> {
        let ch = usize::from(channels);
        let len = period.len() / ch;
        let frames = self.captured.len() / ch;
        let close = |a: f32, b: f32| (a - b).abs() <= 1e-5;
        let head = 32.min(len);
        let found = (search_from..frames.saturating_sub(2 * len)).find(|&o| {
            self.captured[o * ch..(o + head) * ch]
                .iter()
                .zip(&period[..head * ch])
                .all(|(a, b)| close(*a, *b))
        });
        let Some(o) = found else {
            return fail(
                &self.check,
                property,
                format!("no period start found after frame {search_from} of {frames}"),
            );
        };
        let mismatch =
            (0..2 * len * ch).find(|&n| !close(self.captured[o * ch + n], period[n % (len * ch)]));
        ensure(mismatch.is_none(), &self.check, property, || {
            let n = mismatch.unwrap_or(0) / ch;
            format!(
                "settled at frame {o}, but frame {n} of the next two periods differs (offset {})",
                n % len
            )
        })
    }
}

/// Frames of `captured` where the source from `frame` on is heard unmixed.
fn find_source<'a>(
    captured: &'a [f32],
    fixture: &'a Fixture,
    frame: u64,
) -> impl DoubleEndedIterator<Item = usize> + 'a {
    let ch = usize::from(fixture.spec.channels);
    let head = &fixture.signal.samples[frame as usize * ch..(frame as usize + 32) * ch];
    (0..(captured.len() / ch).saturating_sub(31))
        .filter(move |&o| captured[o * ch..(o + 32) * ch] == *head)
}

fn check_hold(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let first = Region::new(Frame(5_001), Frame(9_000)).expect("valid region");
    let second = Region::new(Frame(12_001), Frame(14_500)).expect("valid region");
    let from = 7_000;
    let mut s = Session::new(make, "hold while paused, then move the hold");
    s.load_paused(fixture)?;
    s.pump();
    s.captured.clear();
    s.player.hold(first, Frame(from), HOLD_CROSSFADE);
    let len = first.frames() as usize;
    s.wait_frames(6 * len, "hold plays while paused")?;
    s.ensure_settled(
        fixture.spec.channels,
        &hold_period(fixture, first, HOLD_CROSSFADE),
        0,
        "settled hold loop",
    )?;
    let entered = find_source(&s.captured, fixture, from + HOLD_CROSSFADE).next();
    let wrapped = find_source(&s.captured, fixture, first.start().0).next();
    let begun = find_source(&s.captured, fixture, first.start().0 + HOLD_CROSSFADE).next();
    let first_pass = (first.end().0 - from - HOLD_CROSSFADE) as usize;
    ensure(
        entered.is_some() && entered.map(|e| e + first_pass) == wrapped && begun > wrapped,
        &s.check,
        "hold starts at its from frame",
        || format!("from + crossfade heard at {entered:?}, first wrap at {wrapped:?}"),
    )?;
    let moved_at = s.captured.len() / usize::from(fixture.spec.channels);
    s.player.hold(second, second.start(), HOLD_CROSSFADE);
    s.wait_frames(moved_at + 6 * second.frames() as usize, "moved hold plays")?;
    s.player.stop();
    s.ensure_settled(
        fixture.spec.channels,
        &hold_period(fixture, second, HOLD_CROSSFADE),
        moved_at,
        "settled hold loop after a move",
    )
}

fn check_hold_around_playhead(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let region = Region::new(Frame(5_001), Frame(12_000)).expect("valid region");
    // Past the output an adapter may have queued before the hold.
    let probe = 9_000;
    let mut s = Session::new(make, "hold a region around the playhead");
    s.load_paused(fixture)?;
    s.player.seek(Frame(6_000));
    s.pump();
    s.captured.clear();
    s.player.hold(region, Frame(11_000), HOLD_CROSSFADE);
    s.wait_frames(2 * region.frames() as usize, "hold plays while paused")?;
    let wider = Region::new(Frame(4_000), Frame(13_000)).expect("valid region");
    s.player.hold(wider, Frame(8_500), HOLD_CROSSFADE);
    let moved_at = s.captured.len() / usize::from(fixture.spec.channels);
    s.wait_frames(moved_at + 3 * wider.frames() as usize, "moved hold plays")?;
    s.player.stop();
    let heard = find_source(&s.captured, fixture, probe).next();
    let wrapped = find_source(&s.captured, fixture, region.start().0).next();
    ensure(
        heard.is_some() && heard.map(|h| h + (region.end().0 - probe) as usize) == wrapped,
        &s.check,
        "hold around the playhead plays on",
        || format!("frame {probe} heard at {heard:?}, first wrap at {wrapped:?}"),
    )?;
    // The last pass through the first region runs on to the end of the wider one.
    let wider_wrap = find_source(&s.captured, fixture, wider.start().0).next();
    let last_wrap = find_source(&s.captured, fixture, region.start().0)
        .take_while(|&o| wider_wrap.is_none_or(|w| o < w))
        .last();
    ensure(
        last_wrap.is_some()
            && last_wrap.map(|o| o + (wider.end().0 - region.start().0) as usize) == wider_wrap,
        &s.check,
        "moved hold around the playhead plays on",
        || {
            format!(
                "last wrap of the first region at {last_wrap:?}, of the wider at {wider_wrap:?}"
            )
        },
    )
}

/// Frames where the scrubbed impulse is heard; interpolation lowers its peak between frames.
fn scrubbed_impulse(samples: &[f32], channels: usize) -> Vec<usize> {
    samples
        .chunks(channels)
        .enumerate()
        .filter(|(_, frame)| frame.iter().any(|s| s.abs() > 0.25))
        .map(|(i, _)| i)
        .collect()
}

fn check_scrub(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let Content::Impulse { at } = fixture.spec.content else {
        unreachable!("impulse fixture")
    };
    let feel = ScrubFeel {
        smoothing: Duration::from_millis(20),
        max_speed: 1.0,
        max_lag: Duration::from_secs(10),
        crossfade: Duration::from_millis(10),
    };
    let ch = usize::from(fixture.spec.channels);
    let second = fixture.spec.sample_rate as usize;
    let start = 20_000;
    let mut s = Session::new(make, "scrub through an impulse and back, then spin up");
    s.load_paused(fixture)?;
    s.player.seek(Frame(start));
    s.pump();
    s.captured.clear();
    s.player.scrub(Frame(start), 0.0, feel);
    s.player.scrub(Frame(35_000), 0.0, feel);
    s.wait_frames(second, "scrub plays while paused")?;
    let forward = scrubbed_impulse(&s.captured, ch);
    let earliest = (at - start) as usize;
    ensure(!forward.is_empty(), &s.check, "scrub moves forward", || {
        "the impulse was never heard".into()
    })?;
    ensure(
        forward[0] + 64 >= earliest,
        &s.check,
        "scrub speed limit",
        || {
            format!(
                "impulse heard at output frame {}, earlier than {earliest} at 1x",
                forward[0]
            )
        },
    )?;
    let tail = &s.captured[s.captured.len() - second / 10 * ch..];
    let still = tail.windows(2 * ch).all(|w| (w[0] - w[ch]).abs() < 1e-4);
    ensure(still, &s.check, "scrub rests on a still target", || {
        "output still changing after a second".into()
    })?;

    let back_from = s.captured.len() / ch;
    s.player.scrub(Frame(25_000), 0.0, feel);
    s.wait_frames(back_from + second, "reverse scrub plays")?;
    let reverse = scrubbed_impulse(&s.captured[back_from * ch..], ch);
    ensure(
        !reverse.is_empty(),
        &s.check,
        "scrub plays in reverse",
        || "the impulse was not heard on the way back".into(),
    )?;

    let end_from = s.captured.len();
    let from = s.events.len();
    s.player.scrub_end(Duration::from_millis(100));
    s.wait_event(
        from,
        "PlaybackEnded after scrub_end",
        |e| matches!(e, AdapterEvent::PlaybackEnded { path } if path == &fixture.path),
    )?;
    s.pump();
    let found = plays_impulse_exactly(&s.captured[end_from..], fixture, at);
    ensure(found, &s.check, "scrub_end plays on sample-exactly", || {
        "the impulse after the spin-up is not the source's, bit for bit".into()
    })
}

/// Whether `samples` contain the impulse at `at` and the 100 frames either side bit for bit.
fn plays_impulse_exactly(samples: &[f32], fixture: &Fixture, at: u64) -> bool {
    let ch = usize::from(fixture.spec.channels);
    let around = &fixture.signal.samples[(at as usize - 100) * ch..(at as usize + 100) * ch];
    samples.windows(around.len()).step_by(ch).any(|w| {
        w.iter()
            .zip(around)
            .all(|(a, b)| a.to_bits() == b.to_bits())
    })
}

fn check_scrub_jumps(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let Content::Impulse { at } = fixture.spec.content else {
        unreachable!("impulse fixture")
    };
    let feel = ScrubFeel {
        smoothing: Duration::from_millis(20),
        max_speed: 1.0,
        max_lag: Duration::from_millis(100),
        crossfade: Duration::from_millis(10),
    };
    let ch = usize::from(fixture.spec.channels);
    let mut s = Session::new(make, "scrub to a far target, then let go far away");
    s.load_paused(fixture)?;
    s.player.scrub(Frame(0), 0.0, feel);
    s.player.scrub(Frame(at), 0.0, feel);
    // Playing its way there takes `at` frames at 1x.
    let soon = at as usize / 2;
    s.wait_frames(soon, "scrub plays while paused")?;
    let heard = &s.captured[(soon - 1) * ch..soon * ch];
    ensure(
        heard.iter().any(|v| v.abs() > 0.25),
        &s.check,
        "scrub jumps to a far target",
        || format!("output frame {soon} is {heard:?}, not the impulse at the target"),
    )?;

    let end_from = s.captured.len();
    let from = s.events.len();
    s.player.scrub(Frame(at - 10_000), 0.0, feel);
    s.player.scrub_end(Duration::from_millis(50));
    s.wait_event(
        from,
        "PlaybackEnded after scrub_end",
        |e| matches!(e, AdapterEvent::PlaybackEnded { path } if path == &fixture.path),
    )?;
    s.pump();
    ensure(
        plays_impulse_exactly(&s.captured[end_from..], fixture, at),
        &s.check,
        "scrub_end plays on from a far target",
        || "the impulse after the last target was not played".into(),
    )
}

fn check_release(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let region = Region::new(Frame(5_001), Frame(9_000)).expect("valid region");
    let mut s = Session::new(make, "release a hold");
    s.load_paused(fixture)?;
    s.player.hold(region, region.start(), HOLD_CROSSFADE);
    s.wait_frames(3 * region.frames() as usize, "hold plays while paused")?;
    let from = s.events.len();
    s.player.release();
    s.wait_event(
        from,
        "PlaybackEnded after a release",
        |e| matches!(e, AdapterEvent::PlaybackEnded { path } if path == &fixture.path),
    )?;
    s.pump();
    // From the last wrap on, the source plays to its end; only a wrap crossfade the release cut
    // short may differ from it.
    let ch = usize::from(fixture.spec.channels);
    let start = region.start().0;
    let expected = &fixture.signal.samples[start as usize * ch..];
    let last_wrap = find_source(&s.captured, fixture, start).next_back();
    let rendered = last_wrap.map_or(&[][..], |o| &s.captured[o * ch..]);
    let crossfade = region.frames() - HOLD_CROSSFADE..region.frames() + HOLD_CROSSFADE;
    let mismatch = rendered
        .iter()
        .zip(expected)
        .enumerate()
        .filter(|(n, _)| !crossfade.contains(&((n / ch) as u64)))
        .find(|(_, (a, b))| a.to_bits() != b.to_bits());
    ensure(
        rendered.len() == expected.len() && mismatch.is_none(),
        &s.check,
        "release plays straight on",
        || {
            format!(
                "{} frames from the last wrap to the end, expected {}; first mismatch at frame {:?}",
                rendered.len() / ch,
                expected.len() / ch,
                mismatch.map(|(n, _)| n / ch)
            )
        },
    )
}

fn check_release_into_loop(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let region = Region::new(Frame(5_001), Frame(9_000)).expect("valid region");
    let len = region.frames() as usize;
    let mut s = Session::new(make, "release a hold into a loop of its region");
    s.load_paused(fixture)?;
    s.player.hold(region, region.start(), HOLD_CROSSFADE);
    s.wait_frames(2 * len, "hold plays while paused")?;
    let from = s.events.len();
    s.player.set_loop(Some(region));
    s.player.release();
    s.pump();
    s.captured.clear();
    s.wait_frames(6 * len, "loop keeps rendering after the release")?;
    s.player.stop();
    let ch = usize::from(fixture.spec.channels);
    let start = region.start().0 as usize;
    let settled = &s.captured[4 * len * ch..6 * len * ch];
    let matches_from = |phase: usize| {
        settled.chunks(ch).enumerate().all(|(i, frame)| {
            let at = (start + (phase + i) % len) * ch;
            let source = &fixture.signal.samples[at..at + ch];
            frame
                .iter()
                .zip(source)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        })
    };
    ensure(
        (0..len).any(matches_from),
        &s.check,
        "the released region loops gaplessly",
        || "two periods after the release differ from the source region".into(),
    )?;
    let ended = s.events[from..]
        .iter()
        .find(|e| matches!(e, AdapterEvent::PlaybackEnded { .. }));
    ensure(ended.is_none(), &s.check, "no PlaybackEnded", || {
        format!("got {ended:?}")
    })
}

fn check_pcm(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let mut s = Session::new(make, "pcm of a loaded file");
    s.load_paused(fixture)?;
    let deadline = Instant::now() + TIMEOUT;
    let pcm = loop {
        if let Some(pcm) = s.player.pcm().filter(Pcm::is_complete) {
            break pcm;
        }
        if Instant::now() > deadline {
            return fail(
                &s.check,
                "pcm completes",
                format!("timed out; pcm() = {:?}", s.player.pcm()),
            );
        }
        s.pump();
    };
    let spec = &fixture.spec;
    let samples: Vec<f32> = pcm
        .slices(Frame(0), Frame(u64::MAX))
        .flatten()
        .copied()
        .collect();
    let source = &fixture.signal.samples;
    let ch = usize::from(spec.channels);
    let mismatch = samples
        .iter()
        .zip(source)
        .position(|(a, b)| a.to_bits() != b.to_bits());
    ensure(
        pcm.rate() == spec.sample_rate
            && pcm.channels() == spec.channels
            && pcm.frames() == spec.frames
            && samples.len() == source.len()
            && mismatch.is_none(),
        &s.check,
        "pcm holds the decoded file",
        || {
            format!(
                "{pcm:?} with {} samples, first difference at frame {:?}; source has {} frames at {} Hz, {} channels",
                samples.len(),
                mismatch.map(|i| i / ch),
                spec.frames,
                spec.sample_rate,
                spec.channels
            )
        },
    )
}

fn check_seek_and_end(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let start = 20_000;
    let mut s = Session::new(make, "seek while paused, then play to the end");
    s.load_paused(fixture)?;
    s.check_channels(fixture)?;
    s.player.seek(Frame(start));
    let position = s.player.position();
    ensure(
        position == Some(Frame(start)),
        &s.check,
        "position after a paused seek",
        || format!("position() = {position:?}, expected Some(Frame({start}))"),
    )?;
    s.play_to_end(fixture)?;
    s.ensure_rendered_from(fixture, start)
}

/// After `PlaybackEnded`, `seek(S)` keeps the player paused at `S`; `play` then renders exactly
/// the source from `S` to the end.
fn check_seek_after_end(make: MakePlayer, fixture: &Fixture) -> Result<(), ConformanceError> {
    let start = 20_000;
    let mut s = Session::new(make, "seek after the end, then play");
    s.load_paused(fixture)?;
    s.player.seek(Frame(fixture.spec.frames - 1_000));
    s.play_to_end(fixture)?;
    s.captured.clear();
    let from = s.events.len();
    s.player.seek(Frame(start));
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        s.pump();
    }
    let ch = usize::from(fixture.spec.channels);
    ensure(
        s.captured.is_empty() && s.events.len() == from,
        &s.check,
        "paused after a seek following PlaybackEnded",
        || {
            format!(
                "{} frames rendered and events {:?} before play",
                s.captured.len() / ch,
                &s.events[from..]
            )
        },
    )?;
    let position = s.player.position();
    ensure(
        position == Some(Frame(start)),
        &s.check,
        "position after a seek following PlaybackEnded",
        || format!("position() = {position:?}, expected Some(Frame({start}))"),
    )?;
    s.play_to_end(fixture)?;
    s.ensure_rendered_from(fixture, start)
}

impl Session {
    /// Plays until `PlaybackEnded`, keeping only what renders after `play`.
    fn play_to_end(&mut self, fixture: &Fixture) -> Result<(), ConformanceError> {
        self.pump();
        self.captured.clear();
        let from = self.events.len();
        self.player.play();
        self.wait_event(
            from,
            "PlaybackEnded at the end without a loop",
            |e| matches!(e, AdapterEvent::PlaybackEnded { path } if path == &fixture.path),
        )?;
        self.pump();
        Ok(())
    }

    fn ensure_rendered_from(&self, fixture: &Fixture, start: u64) -> Result<(), ConformanceError> {
        let Content::Impulse { at } = fixture.spec.content else {
            unreachable!("impulse fixture")
        };
        let ch = usize::from(fixture.spec.channels);
        let found = impulse_frames(&self.captured, ch);
        ensure(
            found.first() == Some(&(at - start)),
            &self.check,
            "first rendered frame after a paused seek",
            || {
                format!(
                    "impulse rendered at frames {found:?}, expected at {} (so playback began at frame {})",
                    at - start,
                    found
                        .first()
                        .map_or("?".into(), |f| (at as i64 - *f as i64).to_string())
                )
            },
        )?;
        let expected = &fixture.signal.samples[start as usize * ch..];
        let rendered = self.captured.len() / ch;
        ensure(
            rendered == expected.len() / ch,
            &self.check,
            "every frame from the seek target to the end is rendered once",
            || {
                format!(
                    "{rendered} frames rendered, expected {}",
                    expected.len() / ch
                )
            },
        )?;
        let mismatch = self
            .captured
            .iter()
            .zip(expected)
            .position(|(a, b)| a.to_bits() != b.to_bits());
        ensure(
            mismatch.is_none(),
            &self.check,
            "bit-exact rendering",
            || {
                format!(
                    "first differing sample at frame {}",
                    mismatch.unwrap_or(0) / ch
                )
            },
        )
    }
}

fn check_loop(make: MakePlayer, fixture: &Fixture, region: Region) -> Result<(), ConformanceError> {
    let mut s = Session::new(
        make,
        format!("gapless loop of [{}, {})", region.start().0, region.end().0),
    );
    s.load_paused(fixture)?;
    s.player.set_loop(Some(region));
    s.player.seek(region.start());
    s.pump();
    s.captured.clear();
    let from = s.events.len();
    s.player.play();
    let len = region.frames() as usize;
    s.wait_frames(3 * len, "loop keeps rendering")?;
    s.player.stop();
    let ch = usize::from(fixture.spec.channels);
    let src = &fixture.signal.samples;
    let start = region.start().0 as usize;
    let mismatch = (0..3 * len).find(|i| {
        let at = (start + i % len) * ch;
        s.captured[i * ch..(i + 1) * ch]
            .iter()
            .zip(&src[at..at + ch])
            .any(|(a, b)| a.to_bits() != b.to_bits())
    });
    ensure(mismatch.is_none(), &s.check, "gapless loop", || {
        let i = mismatch.unwrap_or(0);
        format!(
            "rendered frame {i} (period {}, offset {}) differs from source frame {}",
            i / len,
            i % len,
            start + i % len
        )
    })?;
    let ended = s.events[from..]
        .iter()
        .find(|e| matches!(e, AdapterEvent::PlaybackEnded { .. }));
    ensure(
        ended.is_none(),
        &s.check,
        "no PlaybackEnded while looping",
        || format!("got {ended:?}"),
    )
}

fn check_replacement(
    make: MakePlayer,
    first: &Fixture,
    second: &Fixture,
) -> Result<(), ConformanceError> {
    let mut s = Session::new(make, "load replaces a playing file");
    s.load_paused(first)?;
    s.player.set_loop(Region::whole(first.spec.frames));
    s.player.play();
    s.wait_frames(1_000, "first file plays")?;
    s.pump();
    let from = s.events.len();
    s.player.load(&second.path, true);
    s.wait_event(
        from,
        "replacement plays to the end",
        |e| matches!(e, AdapterEvent::PlaybackEnded { path } if path == &second.path),
    )?;
    s.pump();
    let stale = s.events[from..]
        .iter()
        .find(|e| event_path(e) == Some(first.path.as_path()));
    ensure(
        stale.is_none(),
        &s.check,
        "no events for a replaced file",
        || format!("got {stale:?} after the replacing load"),
    )?;
    let loads = s.events[from..]
        .iter()
        .filter(|e| matches!(e, AdapterEvent::Loaded { path, .. } if path == &second.path))
        .count();
    ensure(loads == 1, &s.check, "one Loaded per load", || {
        format!("{loads} Loaded events")
    })
}

fn event_path(event: &AdapterEvent) -> Option<&Path> {
    match event {
        AdapterEvent::Loaded { path, .. }
        | AdapterEvent::PlaybackEnded { path }
        | AdapterEvent::PlayerError { path, .. }
        | AdapterEvent::FacetReady { path, .. }
        | AdapterEvent::FacetFailed { path, .. } => Some(path),
        AdapterEvent::DirListed { dir, .. } => Some(dir),
        AdapterEvent::ExportProgress { .. }
        | AdapterEvent::ExportDone { .. }
        | AdapterEvent::IndexStatusChanged { .. }
        | AdapterEvent::IndexSearched { .. }
        | AdapterEvent::LiveInputLevel { .. }
        | AdapterEvent::LiveInputTempo { .. }
        | AdapterEvent::LiveInputError { .. }
        | AdapterEvent::OutputsListed { .. }
        | AdapterEvent::OutputError { .. }
        | AdapterEvent::SyncPeerUpdated { .. }
        | AdapterEvent::SyncPeerLost { .. }
        | AdapterEvent::SyncError { .. }
        | AdapterEvent::QuitRequested => None,
    }
}

#[cfg(test)]
mod tests;

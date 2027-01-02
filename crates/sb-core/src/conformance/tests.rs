use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use super::*;
use crate::analysis::{Codec, ProviderInfo};
use crate::signals::Signal;
use crate::vinyl::{Extent, Vinyl, equal_power as gains};

/// Decodes any format through `ffmpeg` into a float WAV, then serves it like a real decoder.
/// An independent reader for the fixture writers.
struct FfmpegDecoder;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn read_via_ffmpeg(path: &Path) -> Result<Signal, String> {
    let out = path.with_extension("ffmpeg.wav");
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-c:a", "pcm_f32le"])
        .arg(&out)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("ffmpeg exited with {status}"));
    }
    let mut reader = hound::WavReader::open(&out).map_err(|e| e.to_string())?;
    let spec = reader.spec();
    let samples = reader
        .samples::<f32>()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&out);
    Ok(Signal {
        samples,
        sample_rate: spec.sample_rate,
        channels: spec.channels,
    })
}

impl Decoder for FfmpegDecoder {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "ffmpeg-reference".into(),
            version: "1".into(),
            produces: vec![],
            cost: crate::Cost::Moderate,
        }
    }

    fn can_decode(&self, _path: &Path) -> bool {
        true
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        let signal = read_via_ffmpeg(path).map_err(DecodeError::Failed)?;
        let props = AudioProps {
            codec: Codec::Other("reference".into()),
            ..signal.props()
        };
        sink.begin(&props);
        let ch = usize::from(signal.channels);
        let total = signal.frames() as usize;
        let (start, end) = range.map_or((0, total), |r| {
            (r.start().0 as usize, (r.end().0 as usize).min(total))
        });
        for block_start in (start..end).step_by(4096) {
            if cancel.is_cancelled() {
                return Err(DecodeError::Cancelled);
            }
            let block_end = (block_start + 4096).min(end);
            let native = &signal.samples[block_start * ch..block_end * ch];
            for (index, spec) in specs.iter().enumerate() {
                match spec.channels {
                    crate::Channels::Native => sink.block(index, native),
                    crate::Channels::Mono => sink.block(
                        index,
                        &native
                            .chunks(ch)
                            .map(|f| f.iter().sum::<f32>() / ch as f32)
                            .collect::<Vec<_>>(),
                    ),
                }
            }
        }
        Ok(props)
    }
}

#[test]
fn reference_decoder_passes_check_decoder_on_written_files() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    check_decoder(&FfmpegDecoder).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn lossy_offsets_are_measured_not_judged() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let offsets = measure_lossy_offsets(&FfmpegDecoder).expect("fixtures");
    for o in &offsets {
        eprintln!(
            "{:?}: impulse offset {:?}, {} of {} frames",
            o.format,
            o.offset(),
            o.decoded_frames,
            o.source_frames
        );
        assert!(o.found.is_ok(), "{:?} decodes", o.format);
    }
}

#[cfg(feature = "fakes")]
mod with_fakes {
    use super::*;
    use crate::fakes::{DecodeScript, FakeDecoder};

    fn fake_decoder_for(fixtures: &[Fixture]) -> FakeDecoder {
        let decoder = FakeDecoder::new("fake").with_block_frames(700);
        for f in fixtures {
            decoder.insert(&f.path, DecodeScript::Audio(f.signal.clone()));
        }
        decoder
    }

    #[test]
    fn fake_decoder_passes_check_decoder() {
        let dir = FixtureDir::new().unwrap();
        let fixtures = decoder_fixtures(&dir).unwrap();
        check_decoder_on(&fake_decoder_for(&fixtures), &fixtures).unwrap_or_else(|e| panic!("{e}"));
    }

    /// Starts every range one frame late.
    struct LateRange(FakeDecoder);

    impl Decoder for LateRange {
        fn info(&self) -> ProviderInfo {
            self.0.info()
        }
        fn can_decode(&self, path: &Path) -> bool {
            self.0.can_decode(path)
        }
        fn decode(
            &self,
            path: &Path,
            specs: &[AudioSpec],
            range: Option<Region>,
            sink: &mut dyn BlockSink,
            cancel: &CancelToken,
        ) -> Result<AudioProps, DecodeError> {
            let shifted =
                range.map(|r| Region::new(Frame(r.start().0 + 1), Frame(r.end().0 + 1)).unwrap());
            self.0.decode(path, specs, shifted, sink, cancel)
        }
    }

    #[test]
    fn check_decoder_catches_an_off_by_one_range() {
        let dir = FixtureDir::new().unwrap();
        let fixtures = decoder_fixtures(&dir).unwrap();
        let err = check_decoder_on(&LateRange(fake_decoder_for(&fixtures)), &fixtures).unwrap_err();
        assert_eq!(err.property, "impulse frame", "{err}");
        assert!(err.check.contains("range"), "{err}");
    }

    #[test]
    fn check_decoder_catches_an_ignored_cancel() {
        struct NoCancel;
        impl Decoder for NoCancel {
            fn info(&self) -> ProviderInfo {
                FfmpegDecoder.info()
            }
            fn can_decode(&self, _: &Path) -> bool {
                true
            }
            fn decode(
                &self,
                path: &Path,
                specs: &[AudioSpec],
                range: Option<Region>,
                sink: &mut dyn BlockSink,
                _cancel: &CancelToken,
            ) -> Result<AudioProps, DecodeError> {
                let signal = Signal {
                    samples: hound::WavReader::open(path)
                        .unwrap()
                        .samples::<i16>()
                        .map(|s| f32::from(s.unwrap()) / 32768.0)
                        .collect(),
                    sample_rate: 44_100,
                    channels: 2,
                };
                let fake = FakeDecoder::new("x");
                fake.insert(path, DecodeScript::Audio(signal));
                fake.decode(path, specs, range, sink, &CancelToken::new())
            }
        }
        let dir = FixtureDir::new().unwrap();
        let err = check_decoder_cancel(&NoCancel, &dir).unwrap_err();
        assert_eq!(err.property, "cancelled decode returns Cancelled", "{err}");
    }
}

#[derive(Copy, Clone, PartialEq)]
enum Fault {
    None,
    SeekOffByOne,
    LoopDropsFrame,
    StaleEvents,
    ResumeOnSeekAfterEnd,
    PcmLosesLastFrame,
    HoldWithoutCrossfade,
    HoldStartsAtRegionStart,
    HoldAlwaysJumps,
    MoveAlwaysJumps,
    ReleaseJumps,
    ScrubIgnoresSpeedLimit,
    ScrubNeverJumps,
    ScrubAlwaysJumps,
    /// `output_latency` blocks instead of returning at once.
    LatencyBlocks,
}

struct Loaded {
    path: PathBuf,
    samples: Vec<f32>,
    channels: usize,
    rate: u32,
}

struct RefState {
    sink: EventSink,
    file: Option<Loaded>,
    position: u64,
    playing: bool,
    loop_region: Option<Region>,
    /// The held region and its capped crossfade.
    hold: Option<(Region, u64)>,
    /// Outgoing source frame at fade start, frames faded, fade length.
    fade: Option<(u64, u64, u64)>,
    /// As `fade`: the loop start fading back out after a release within a wrap crossfade.
    unwrap: Option<(i64, u64, u64)>,
    vinyl: Option<Vinyl>,
    /// The manual playback rate (ADR-0040); stored clamped, not yet rendered.
    rate: f32,
    fault: Fault,
}

impl RefState {
    fn cross_to(&mut self, to: u64, len: u64) {
        self.fade = (len > 0).then_some((self.position, 0, len));
        self.position = to;
    }
}

/// An in-memory player for float WAVs that renders lazily, 4096 frames per `take`.
#[derive(Clone)]
struct RefPlayer(Arc<Mutex<RefState>>);

impl RefPlayer {
    fn make(fault: Fault) -> impl Fn(EventSink) -> (Box<dyn Player>, Box<dyn CaptureOutput>) {
        move |sink| {
            let p = RefPlayer(Arc::new(Mutex::new(RefState {
                sink,
                file: None,
                position: 0,
                playing: false,
                loop_region: None,
                hold: None,
                fade: None,
                unwrap: None,
                vinyl: None,
                rate: 1.0,
                fault,
            })));
            (Box::new(p.clone()), Box::new(p))
        }
    }
}

impl Player for RefPlayer {
    fn load(&mut self, path: &Path, play: bool) {
        let mut s = self.0.lock().unwrap();
        let mut reader = hound::WavReader::open(path).unwrap();
        let spec = reader.spec();
        let samples: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
        let frames = (samples.len() / usize::from(spec.channels)) as u64;
        let replaced = s.file.replace(Loaded {
            path: path.to_path_buf(),
            samples,
            channels: usize::from(spec.channels),
            rate: spec.sample_rate,
        });
        s.position = 0;
        s.playing = play;
        s.loop_region = None;
        s.hold = None;
        s.fade = None;
        s.unwrap = None;
        s.vinyl = None;
        s.sink.emit(AdapterEvent::Loaded {
            path: path.to_path_buf(),
            frames: Some(frames),
            sample_rate: spec.sample_rate,
        });
        if let Some(old) = replaced.filter(|_| s.fault == Fault::StaleEvents) {
            s.sink.emit(AdapterEvent::PlaybackEnded { path: old.path });
        }
    }

    fn play(&mut self) {
        self.0.lock().unwrap().playing = true;
    }

    fn pause(&mut self) {
        self.0.lock().unwrap().playing = false;
    }

    fn stop(&mut self) {
        let mut s = self.0.lock().unwrap();
        s.playing = false;
        s.position = 0;
    }

    fn seek(&mut self, to: Frame) {
        let mut s = self.0.lock().unwrap();
        let extra = u64::from(s.fault == Fault::SeekOffByOne);
        let at_end = s
            .file
            .as_ref()
            .is_some_and(|f| s.position >= (f.samples.len() / f.channels) as u64);
        if at_end && s.fault == Fault::ResumeOnSeekAfterEnd {
            s.playing = true;
        }
        s.position = to.0 + extra;
    }

    fn set_loop(&mut self, region: Option<Region>) {
        self.0.lock().unwrap().loop_region = region;
    }

    fn hold(&mut self, region: Region, from: Frame, crossfade: u64) {
        let mut s = self.0.lock().unwrap();
        let c = if s.fault == Fault::HoldWithoutCrossfade {
            0
        } else {
            crossfade.min(region.frames() / 2)
        };
        let within = (region.start().0..region.end().0 - c).contains(&s.position);
        let jumps = match s.hold {
            None => s.fault == Fault::HoldAlwaysJumps,
            Some(_) => s.fault == Fault::MoveAlwaysJumps,
        };
        if within && !jumps {
            s.hold = Some((region, c));
            s.playing = true;
            return;
        }
        let to = match s.hold {
            Some((old, _)) if s.position >= old.start().0 => {
                region.start().0 + (s.position - old.start().0) % region.frames()
            }
            _ if s.fault == Fault::HoldStartsAtRegionStart => region.start().0,
            _ => from.0,
        };
        s.hold = Some((region, c));
        s.playing = true;
        s.cross_to(to, c);
    }

    fn release(&mut self) {
        let mut s = self.0.lock().unwrap();
        let Some((region, c)) = s.hold.take() else {
            return;
        };
        if s.fault == Fault::ReleaseJumps {
            s.cross_to(15_000, c);
        }
        let left = region.end().0.saturating_sub(s.position);
        if left < c {
            s.unwrap = Some((region.start().0 as i64 - 2 * left as i64, left, c));
        }
    }

    fn scrub(&mut self, target: Frame, velocity: f32, mut feel: ScrubFeel) {
        let mut s = self.0.lock().unwrap();
        if s.fault == Fault::ScrubIgnoresSpeedLimit {
            feel.max_speed *= 1.3;
        }
        match s.fault {
            Fault::ScrubNeverJumps => feel.max_lag = Duration::MAX,
            Fault::ScrubAlwaysJumps => feel.max_lag = Duration::ZERO,
            _ => {}
        }
        let rate = s.file.as_ref().map_or(44_100, |f| f.rate);
        s.hold = None;
        s.fade = None;
        s.unwrap = None;
        let speed = if s.playing { 1.0 } else { 0.0 };
        let position = s.position as f64;
        s.vinyl
            .get_or_insert_with(|| Vinyl::new(position, speed, target.0, feel, rate))
            .retarget(target.0, velocity, feel, rate);
        s.playing = true;
    }

    fn scrub_end(&mut self, spin_up: Duration) {
        let mut s = self.0.lock().unwrap();
        let rate = s.file.as_ref().map_or(44_100, |f| f.rate);
        if let Some(v) = s.vinyl.as_mut() {
            v.end((spin_up.as_secs_f64() * f64::from(rate)).round() as u64);
        }
    }

    fn set_rate(&mut self, rate: f32) {
        // Conformance-kit rate scenarios are pending (ADR-0040 review checkpoint).
        self.0.lock().unwrap().rate = rate.clamp(0.25, 4.0);
    }

    fn position(&self) -> Option<Frame> {
        let s = self.0.lock().unwrap();
        s.file.as_ref().map(|_| Frame(s.position))
    }

    /// The reference player renders synchronously into the capture: there is no output
    /// chain, so the playhead-to-speaker latency is zero.
    fn output_latency(&self) -> Duration {
        let s = self.0.lock().unwrap();
        if s.fault == Fault::LatencyBlocks {
            std::thread::sleep(Duration::from_millis(50));
        }
        Duration::ZERO
    }

    fn pcm(&self) -> Option<Pcm> {
        let s = self.0.lock().unwrap();
        let file = s.file.as_ref()?;
        let lost = if s.fault == Fault::PcmLosesLastFrame {
            file.channels
        } else {
            0
        };
        let samples = file.samples[..file.samples.len() - lost].to_vec();
        Some(Pcm::from_interleaved(
            NonZeroU32::new(file.rate).unwrap(),
            NonZeroU16::new(file.channels as u16).unwrap(),
            samples,
            true,
        ))
    }
}

impl CaptureOutput for RefPlayer {
    fn take(&self) -> Vec<f32> {
        let mut s = self.0.lock().unwrap();
        let mut out = Vec::new();
        let RefState {
            file: Some(file),
            playing: true,
            ..
        } = &*s
        else {
            return out;
        };
        let (ch, total) = (file.channels, (file.samples.len() / file.channels) as u64);
        let samples = file.samples.clone();
        let path = file.path.clone();
        let sample = |frame: i64, j: usize| -> f32 {
            usize::try_from(frame).map_or(0.0, |f| samples.get(f * ch + j).copied().unwrap_or(0.0))
        };
        let mut ended = false;
        for _ in 0..4096 {
            if let Some(v) = s.vinyl.as_mut() {
                if let Some(frame) = v.spun_up() {
                    s.vinyl = None;
                    s.position = frame;
                } else {
                    let extent = Extent {
                        decoded: total,
                        complete: true,
                    };
                    v.catch_up(extent);
                    let heard = v.step(extent);
                    for j in 0..ch {
                        out.push(heard.mix(|f| sample(f, j)));
                    }
                    s.position = v.position().round().max(0.0) as u64;
                    continue;
                }
            }
            if let Some((r, c)) = s.hold {
                if s.position == r.end().0 {
                    s.position = r.start().0;
                } else if s.position < r.start().0 || s.position > r.end().0 {
                    s.cross_to(r.start().0, c);
                }
            } else if let Some(r) = s.loop_region.filter(|r| s.position == r.end().0) {
                s.position = r.start().0 + u64::from(s.fault == Fault::LoopDropsFrame);
            }
            if s.position >= total {
                ended = true;
                break;
            }
            let position = s.position;
            for j in 0..ch {
                let mut v = sample(position as i64, j);
                if let Some((r, c)) = s.hold
                    && c > 0
                    && position >= r.end().0 - c
                {
                    let k = position - (r.end().0 - c);
                    let (out, inc) = gains(k, c);
                    v = out * v + inc * sample(r.start().0 as i64 - c as i64 + k as i64, j);
                }
                if let Some((from, done, len)) = s.unwrap {
                    let (out, inc) = gains(done, len);
                    v = out * sample(from + done as i64, j) + inc * v;
                }
                if let Some((from, done, len)) = s.fade {
                    let (out, inc) = gains(done, len);
                    v = out * sample((from + done) as i64, j) + inc * v;
                }
                out.push(v);
            }
            if let Some((from, done, len)) = s.unwrap {
                s.unwrap = (done + 1 < len).then_some((from, done + 1, len));
            }
            if let Some((from, done, len)) = s.fade {
                s.fade = (done + 1 < len).then_some((from, done + 1, len));
            }
            s.position += 1;
        }
        if ended {
            s.playing = false;
            s.sink.emit(AdapterEvent::PlaybackEnded { path });
        }
        out
    }

    fn channels(&self) -> u16 {
        self.0
            .lock()
            .unwrap()
            .file
            .as_ref()
            .map_or(0, |f| f.channels as u16)
    }
}

#[test]
fn reference_player_passes_check_player() {
    check_player(&RefPlayer::make(Fault::None)).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn check_player_catches_each_broken_guarantee() {
    for (fault, property) in [
        (Fault::SeekOffByOne, "position after a paused seek"),
        (Fault::LoopDropsFrame, "gapless loop"),
        (Fault::StaleEvents, "no events for a replaced file"),
        (
            Fault::ResumeOnSeekAfterEnd,
            "paused after a seek following PlaybackEnded",
        ),
        (Fault::PcmLosesLastFrame, "pcm holds the decoded file"),
        (Fault::HoldWithoutCrossfade, "settled hold loop"),
        (
            Fault::HoldStartsAtRegionStart,
            "hold starts at its from frame",
        ),
        (Fault::HoldAlwaysJumps, "hold around the playhead plays on"),
        (
            Fault::MoveAlwaysJumps,
            "moved hold around the playhead plays on",
        ),
        (Fault::ReleaseJumps, "release plays straight on"),
        (Fault::ScrubIgnoresSpeedLimit, "scrub speed limit"),
        (Fault::ScrubNeverJumps, "scrub jumps to a far target"),
        (Fault::ScrubAlwaysJumps, "scrub moves forward"),
        (
            Fault::LatencyBlocks,
            "output latency is cheap and non-blocking",
        ),
    ] {
        let err = check_player(&RefPlayer::make(fault)).expect_err(property);
        assert_eq!(err.property, property, "{err}");
    }
}

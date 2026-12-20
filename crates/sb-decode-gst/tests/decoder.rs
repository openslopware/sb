use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sb_core::conformance::{
    self, Content, FixtureDir, FixtureSpec, Format, check_decoder, measure_lossy_offsets,
};
use sb_core::{
    AudioProps, AudioSpec, BlockSink, CancelToken, Channels, Codec, DecodeError, Decoder,
};
use sb_decode_gst::GstDecoder;

#[derive(Default)]
struct Collect {
    begun: Option<AudioProps>,
    streams: Vec<Vec<f32>>,
}

impl BlockSink for Collect {
    fn begin(&mut self, props: &AudioProps) {
        self.begun = Some(props.clone());
    }

    fn block(&mut self, spec: usize, data: &[f32]) {
        if self.streams.len() <= spec {
            self.streams.resize(spec + 1, Vec::new());
        }
        self.streams[spec].extend_from_slice(data);
    }
}

fn decode(path: &Path, specs: &[AudioSpec]) -> (Result<AudioProps, DecodeError>, Collect) {
    let mut sink = Collect::default();
    let result = GstDecoder::new().decode(path, specs, None, &mut sink, &CancelToken::new());
    (result, sink)
}

fn wav(
    dir: &FixtureDir,
    name: &str,
    sample_rate: u32,
    channels: u16,
    frames: u64,
) -> conformance::Fixture {
    dir.write(
        name,
        FixtureSpec {
            format: Format::Wav16,
            sample_rate,
            channels,
            frames,
            content: Content::Noise { seed: 7 },
        },
    )
    .expect("write fixture")
}

#[test]
fn passes_the_conformance_kit() {
    check_decoder(&GstDecoder::new()).unwrap_or_else(|e| panic!("{e}"));
}

/// `(impulse offset, decoded length - source length)` allowed per lossy format, in frames.
/// Measured on GStreamer 1.28: MP3 (lame, with its gapless tag) is exact; Ogg Vorbis (ffmpeg)
/// places the impulse exactly but decodes one frame long.
fn lossy_tolerance(format: Format) -> (i64, i64) {
    match format {
        Format::Mp3 => (0, 0),
        Format::OggVorbis => (0, 1),
        other => panic!("{other:?} is not lossy"),
    }
}

#[test]
fn lossy_formats_stay_within_their_documented_tolerance() {
    let offsets = measure_lossy_offsets(&GstDecoder::new()).unwrap_or_else(|e| panic!("{e}"));
    for o in &offsets {
        eprintln!(
            "{:?}: impulse expected at {}, found {:?}; decoded {} of {} frames",
            o.format, o.expected, o.found, o.decoded_frames, o.source_frames
        );
        let offset = o
            .offset()
            .unwrap_or_else(|| panic!("{:?} failed to decode: {:?}", o.format, o.found));
        let excess = o.decoded_frames as i64 - o.source_frames as i64;
        let (max_offset, max_excess) = lossy_tolerance(o.format);
        assert!(
            offset.abs() <= max_offset,
            "{:?} impulse offset {offset}",
            o.format
        );
        assert!(
            (0..=max_excess).contains(&excess),
            "{:?} length off by {excess}",
            o.format
        );
    }
}

#[test]
fn every_spec_gets_rate_times_seconds_frames_from_one_decode() {
    let dir = FixtureDir::new().unwrap();
    let fixture = wav(&dir, "two-seconds", 44_100, 2, 88_200);
    let specs = [
        AudioSpec::NATIVE,
        AudioSpec::MONO,
        AudioSpec {
            rate: Some(22_050),
            channels: Channels::Mono,
        },
        AudioSpec {
            rate: Some(48_000),
            channels: Channels::Native,
        },
    ];
    let (result, sink) = decode(&fixture.path, &specs);
    let props = result.expect("decode");
    assert_eq!(props.frames, Some(88_200));
    let frames: Vec<usize> = [(0, 2), (1, 1), (2, 1), (3, 2)]
        .iter()
        .map(|&(spec, ch)| sink.streams[spec].len() / ch)
        .collect();
    assert_eq!(frames, [88_200, 88_200, 44_100, 96_000]);
    assert_eq!(
        sink.streams[0], fixture.signal.samples,
        "native stream is the stored signal"
    );
    let mono: Vec<f32> = fixture
        .signal
        .samples
        .chunks(2)
        .map(|f| (f[0] + f[1]) / 2.0)
        .collect();
    assert_eq!(sink.streams[1], mono, "mono is the mean of the channels");
}

#[test]
fn props_describe_the_source() {
    let dir = FixtureDir::new().unwrap();
    let fixture = wav(&dir, "props", 48_000, 1, 4_800);
    let (result, sink) = decode(
        &fixture.path,
        &[AudioSpec {
            rate: Some(8_000),
            channels: Channels::Mono,
        }],
    );
    let expected = AudioProps {
        sample_rate: 48_000,
        channels: 1,
        bit_depth: Some(16),
        frames: Some(4_800),
        codec: Codec::Wav,
    };
    assert_eq!(result.expect("decode"), expected);
    assert_eq!(sink.begun, Some(expected), "begin carries the same props");
}

/// Signals the first block, so the test can cancel while the pipeline is streaming.
struct Started {
    inner: Collect,
    started: Option<mpsc::Sender<()>>,
}

impl BlockSink for Started {
    fn begin(&mut self, props: &AudioProps) {
        self.inner.begin(props);
    }

    fn block(&mut self, spec: usize, data: &[f32]) {
        self.inner.block(spec, data);
        if let Some(tx) = self.started.take() {
            let _ = tx.send(());
        }
    }
}

#[test]
fn cancel_from_another_thread_stops_promptly() {
    let dir = FixtureDir::new().unwrap();
    let frames = 44_100 * 120;
    let fixture = wav(&dir, "long", 44_100, 2, frames);
    let cancel = CancelToken::new();
    let (tx, rx) = mpsc::channel();
    let canceller = {
        let cancel = cancel.clone();
        thread::spawn(move || {
            rx.recv().expect("decode started");
            cancel.cancel();
            Instant::now()
        })
    };
    let mut sink = Started {
        inner: Collect::default(),
        started: Some(tx),
    };
    let result = GstDecoder::new().decode(
        &fixture.path,
        &[AudioSpec::NATIVE],
        None,
        &mut sink,
        &cancel,
    );
    let returned = Instant::now();
    let cancelled_at = canceller.join().unwrap();
    assert_eq!(result, Err(DecodeError::Cancelled));
    let latency = returned.saturating_duration_since(cancelled_at);
    assert!(
        latency < Duration::from_millis(100),
        "returned {latency:?} after cancel"
    );
    let delivered = sink.inner.streams[0].len() as u64 / 2;
    assert!(
        delivered < frames / 2,
        "stopped early, delivered {delivered} of {frames} frames"
    );
}

#[test]
fn broken_files_fail_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let garbage = dir.path().join("garbage.wav");
    std::fs::write(
        &garbage,
        (0..4096u32)
            .map(|i| (i * 7919 % 251) as u8)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let truncated = dir.path().join("truncated.wav");
    let fixture_dir = FixtureDir::new().unwrap();
    let full = std::fs::read(wav(&fixture_dir, "full", 44_100, 2, 1000).path).unwrap();
    std::fs::write(&truncated, &full[..30]).unwrap();
    let text = dir.path().join("notes.flac");
    std::fs::write(&text, "not audio at all\n".repeat(100)).unwrap();
    let missing = dir.path().join("missing.wav");

    for path in [&garbage, &truncated, &text, &missing] {
        let (result, _) = decode(path, &[AudioSpec::NATIVE]);
        match result {
            Err(DecodeError::Unsupported(_) | DecodeError::Failed(_)) => {}
            other => panic!("{}: expected a decode error, got {other:?}", path.display()),
        }
    }
}

#[test]
fn can_decode_by_extension_case_insensitively() {
    let decoder = GstDecoder::new();
    for name in [
        "a.wav", "a.WAVE", "a.aif", "a.AIFF", "a.flac", "a.mp3", "a.ogg", "a.oga", "a.opus",
        "a.M4A",
    ] {
        assert!(decoder.can_decode(Path::new(name)), "{name}");
    }
    for name in ["a.txt", "a", "wav", "a.wav.bak", "a.mid"] {
        assert!(!decoder.can_decode(Path::new(name)), "{name}");
    }
}

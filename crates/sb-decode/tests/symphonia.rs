//! The pure-Rust symphonia backend against the shared decoder conformance checks
//! (ADR-0038 phase 2; the only backend since ADR-0045 retired the GStreamer one).
//! Measured on symphonia 0.5.5 with `enable_gapless: true`.

use std::path::Path;

use sb_core::conformance::{
    self, Content, FixtureDir, FixtureSpec, Format, check_decoder, decoder_fixtures,
    measure_lossy_offsets,
};
use sb_core::{AudioProps, AudioSpec, BlockSink, CancelToken, Channels, Codec, DecodeError};
use sb_decode::Engine;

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
    let result = Engine::symphonia().decode(path, specs, None, &mut sink, &CancelToken::new());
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
    check_decoder(&Engine::symphonia()).unwrap_or_else(|e| panic!("{e}"));
}

/// `(impulse offset, decoded length - source length)` allowed per lossy format, in frames.
/// Measured on symphonia 0.5.5 with `enable_gapless`: MP3 (lame, gapless tag) is exact; Ogg
/// Vorbis (ffmpeg) places the impulse exactly and delivery is capped at the granule-exact
/// length (source +0; the retired GStreamer backend delivered source +1 — both inside the
/// shared +0..=+1 tolerance).
fn lossy_tolerance(format: Format) -> (i64, i64) {
    match format {
        Format::Mp3 => (0, 0),
        Format::OggVorbis => (0, 1),
        other => panic!("{other:?} is not lossy"),
    }
}

#[test]
fn lossy_formats_stay_within_their_documented_tolerance() {
    let offsets = measure_lossy_offsets(&Engine::symphonia()).unwrap_or_else(|e| panic!("{e}"));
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
fn lossless_decodes_are_bit_exact() {
    let dir = FixtureDir::new().unwrap();
    for fixture in decoder_fixtures(&dir).unwrap() {
        let (result, sink) = decode(&fixture.path, &[AudioSpec::NATIVE]);
        result.unwrap_or_else(|e| panic!("{:?}: {e}", fixture.spec.format));
        assert_eq!(
            sink.streams[0], fixture.signal.samples,
            "{:?} decodes bit-exactly to the stored signal",
            fixture.spec.format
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

#[test]
fn broken_files_fail_without_panicking() {
    let dir = FixtureDir::new().unwrap();
    let garbage = dir.path().join("garbage.wav");
    std::fs::write(&garbage, b"this is not audio").unwrap();
    let missing = dir.path().join("missing.wav");
    for path in [&garbage, &missing] {
        let (result, _) = decode(path, &[AudioSpec::NATIVE]);
        match result {
            Err(DecodeError::Unsupported(_) | DecodeError::Failed(_)) => {}
            other => panic!("{path:?}: expected an error, got {other:?}"),
        }
    }
}

/// Opus has no symphonia decoder (ADR-0045 accepted this coverage loss with the GStreamer
/// removal): the decode must fail with `Unsupported` before the first block, and no fallback
/// backend exists to engage.
#[test]
fn opus_is_unsupported_with_no_fallback_backend() {
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let fixtures = FixtureDir::new().unwrap();
    let fixture = wav(&fixtures, "opus-source", 44_100, 2, 44_100);
    let out = dir.path().join("a.opus");
    let encoded = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&fixture.path)
        .args(["-c:a", "libopus"])
        .arg(&out)
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !encoded {
        eprintln!("skipping: ffmpeg cannot encode libopus");
        return;
    }
    let (result, sink) = decode(&out, &[AudioSpec::NATIVE]);
    assert!(
        matches!(result, Err(DecodeError::Unsupported(_))),
        "opus must fail as Unsupported, got {result:?}"
    );
    assert!(
        sink.begun.is_none(),
        "the failure must precede the first block"
    );
}

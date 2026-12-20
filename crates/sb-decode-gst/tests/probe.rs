use std::path::Path;
use std::process::{Command, Stdio};

use sb_core::conformance::{Content, FixtureDir, FixtureSpec, Format};
use sb_core::{AudioProps, CancelToken, Codec, Cost, Facet, FacetKind, FacetValue, FileAnalyzer};
use sb_decode_gst::GstProbe;

fn probe(path: &Path) -> Result<AudioProps, String> {
    let facets = GstProbe::new().analyze(path, &CancelToken::new())?;
    match facets.as_slice() {
        [
            Facet {
                value: FacetValue::Properties(props),
                confidence: None,
            },
        ] => Ok(props.clone()),
        other => panic!("expected one Properties facet, got {other:?}"),
    }
}

fn write_wav(path: &Path, sample_rate: u32, channels: u16, bits: u16, frames: u32) {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: bits,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..frames * u32::from(channels) {
        writer.write_sample((i % 200) as i32 - 100).unwrap();
    }
    writer.finalize().unwrap();
}

#[test]
fn declares_a_cheap_properties_provider() {
    let info = GstProbe::new().info();
    assert_eq!(info.produces, [FacetKind::Properties]);
    assert_eq!(info.cost, Cost::Cheap);
}

#[test]
fn reads_pcm_wav_properties() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("mono16.wav", 44_100, 1, 16, 44_100),
        ("stereo24.wav", 44_100, 2, 24, 22_050),
        ("rate48k.wav", 48_000, 2, 16, 48_000 * 3),
    ];
    for (name, rate, channels, bits, frames) in cases {
        let path = dir.path().join(name);
        write_wav(&path, rate, channels, bits, frames);
        let expected = AudioProps {
            sample_rate: rate,
            channels,
            bit_depth: Some(bits),
            frames: Some(u64::from(frames)),
            codec: Codec::Wav,
        };
        assert_eq!(probe(&path), Ok(expected), "{name}");
    }
}

#[test]
fn maps_encoded_formats_to_codecs() {
    let dir = FixtureDir::new().unwrap();
    let cases = [
        (Format::Aiff16, Codec::Aiff, Some(16)),
        (Format::Flac16, Codec::Flac, Some(16)),
        (Format::Mp3, Codec::Mp3, None),
        (Format::OggVorbis, Codec::Vorbis, None),
    ];
    for (format, codec, bit_depth) in cases {
        let spec = FixtureSpec {
            format,
            sample_rate: 44_100,
            channels: 2,
            frames: 44_100,
            content: Content::Noise { seed: 1 },
        };
        let fixture = match dir.write(&format!("{format:?}"), spec) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("skipping {format:?}: {e}");
                continue;
            }
        };
        let props = probe(&fixture.path).unwrap_or_else(|e| panic!("{format:?}: {e}"));
        assert_eq!(
            (
                props.codec,
                props.bit_depth,
                props.sample_rate,
                props.channels
            ),
            (codec, bit_depth, 44_100, 2),
            "{format:?}"
        );
        if format.is_lossless() {
            assert_eq!(props.frames, Some(44_100), "{format:?} frames");
        }
    }
}

/// Opus and AAC-in-M4A have no conformance fixture; encode them with ffmpeg when it has the codec.
#[test]
fn maps_opus_and_aac_when_ffmpeg_can_encode_them() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    write_wav(&source, 48_000, 2, 16, 48_000);
    for (name, codec_arg, codec) in [
        ("a.opus", "libopus", Codec::Opus),
        ("a.m4a", "aac", Codec::Aac),
    ] {
        let out = dir.path().join(name);
        let encoded = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&source)
            .args(["-c:a", codec_arg])
            .arg(&out)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !encoded {
            eprintln!("skipping {name}: ffmpeg cannot encode {codec_arg}");
            continue;
        }
        let props = probe(&out).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            (props.codec, props.bit_depth, props.channels),
            (codec, None, 2),
            "{name}"
        );
    }
}

#[test]
fn broken_or_missing_files_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let garbage = dir.path().join("garbage.wav");
    std::fs::write(&garbage, "definitely not a wave file\n".repeat(50)).unwrap();
    assert!(probe(&garbage).is_err());
    assert!(probe(&dir.path().join("missing.wav")).is_err());
}

#[test]
fn a_cancelled_token_skips_the_probe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.wav");
    write_wav(&path, 44_100, 1, 16, 100);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(GstProbe::new().analyze(&path, &cancel).is_err());
}

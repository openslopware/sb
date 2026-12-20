//! Generated audio files with known content at known frames.

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::signals::{self, Signal};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Wav16,
    WavF32,
    Aiff16,
    /// 16-bit FLAC, encoded by the `flac` command-line tool.
    Flac16,
    /// Encoded by the `lame` command-line tool (with its gapless info tag).
    Mp3,
    /// Vorbis in Ogg, encoded by `ffmpeg -c:a libvorbis`.
    OggVorbis,
}

impl Format {
    pub fn is_lossless(self) -> bool {
        !matches!(self, Format::Mp3 | Format::OggVorbis)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Wav16 | Format::WavF32 => "wav",
            Format::Aiff16 => "aiff",
            Format::Flac16 => "flac",
            Format::Mp3 => "mp3",
            Format::OggVorbis => "ogg",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// Silence with one full-scale sample at frame `at`, on every channel.
    Impulse { at: u64 },
    /// Deterministic white noise at -6 dBFS (amplitude 0.5), independent per channel.
    Noise { seed: u64 },
    /// [`signals::click_track`] at a whole-number tempo.
    Clicks { bpm: u32 },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FixtureSpec {
    pub format: Format,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub content: Content,
}

/// A written fixture file and the samples a decoder should produce for it.
#[derive(Clone, Debug)]
pub struct Fixture {
    pub path: PathBuf,
    pub spec: FixtureSpec,
    /// The source signal as stored. For integer formats each sample is `i / 32768` of the
    /// stored integer `i`; for `WavF32` it is bit-identical to the file. For lossy formats it is
    /// the encoder's input, not what a decoder returns.
    pub signal: Signal,
}

#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    /// The external encoder for this format is not on `PATH`; callers skip the fixture.
    #[error("{tool} not available: {reason}")]
    EncoderMissing { tool: &'static str, reason: String },
    #[error("{tool} failed: {reason}")]
    EncoderFailed { tool: &'static str, reason: String },
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
}

/// A fresh directory under the system temp dir, removed on drop.
#[derive(Debug)]
pub struct FixtureDir {
    path: PathBuf,
}

impl FixtureDir {
    pub fn new() -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "sb-conformance-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes `spec` as `<name>.<ext>` in this directory.
    pub fn write(&self, name: &str, spec: FixtureSpec) -> Result<Fixture, FixtureError> {
        write_fixture(
            &self
                .path
                .join(format!("{name}.{}", spec.format.extension())),
            spec,
        )
    }
}

impl Drop for FixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Writes a fixture to `path` (which should carry the format's extension). Lossy and FLAC
/// formats go through an intermediate 16-bit WAV next to `path`.
pub fn write_fixture(path: &Path, spec: FixtureSpec) -> Result<Fixture, FixtureError> {
    let source = match spec.content {
        Content::Impulse { at } => {
            signals::impulse(at, spec.sample_rate, spec.channels, spec.frames)
        }
        Content::Noise { seed } => {
            signals::noise(seed, 0.5, spec.sample_rate, spec.channels, spec.frames)
        }
        Content::Clicks { bpm } => {
            signals::click_track(f64::from(bpm), spec.sample_rate, spec.channels, spec.frames)
        }
    };
    let ints: Vec<i16> = source.samples.iter().map(|&s| to_i16(s)).collect();
    let quantised = Signal {
        samples: ints.iter().map(|&i| f32::from(i) / 32768.0).collect(),
        ..source.clone()
    };
    let signal = match spec.format {
        Format::WavF32 => {
            write_wav_f32(path, &source)?;
            source
        }
        Format::Wav16 => {
            write_wav_i16(path, &source, &ints)?;
            quantised
        }
        Format::Aiff16 => {
            write_aiff_i16(path, &source, &ints)?;
            quantised
        }
        Format::Flac16 | Format::Mp3 | Format::OggVorbis => {
            let wav = path.with_extension("src.wav");
            write_wav_i16(&wav, &source, &ints)?;
            let result = encode(spec.format, &wav, path);
            let _ = fs::remove_file(&wav);
            result?;
            quantised
        }
    };
    Ok(Fixture {
        path: path.to_path_buf(),
        spec,
        signal,
    })
}

fn to_i16(sample: f32) -> i16 {
    (sample * 32767.0).round().clamp(-32768.0, 32767.0) as i16
}

fn hound_err(e: hound::Error) -> io::Error {
    io::Error::other(e)
}

fn write_wav_f32(path: &Path, signal: &Signal) -> io::Result<()> {
    let spec = hound::WavSpec {
        channels: signal.channels,
        sample_rate: signal.sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec).map_err(hound_err)?;
    for &s in &signal.samples {
        writer.write_sample(s).map_err(hound_err)?;
    }
    writer.finalize().map_err(hound_err)
}

fn write_wav_i16(path: &Path, signal: &Signal, ints: &[i16]) -> io::Result<()> {
    let spec = hound::WavSpec {
        channels: signal.channels,
        sample_rate: signal.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).map_err(hound_err)?;
    for &s in ints {
        writer.write_sample(s).map_err(hound_err)?;
    }
    writer.finalize().map_err(hound_err)
}

/// AIFF (not AIFF-C), big-endian 16-bit PCM: FORM / COMM / SSND.
fn write_aiff_i16(path: &Path, signal: &Signal, ints: &[i16]) -> io::Result<()> {
    let data_len = u32::try_from(ints.len() * 2).map_err(io::Error::other)?;
    let frames = u32::try_from(signal.frames()).map_err(io::Error::other)?;
    let mut w = BufWriter::new(fs::File::create(path)?);
    w.write_all(b"FORM")?;
    w.write_all(&(4 + (8 + 18) + (8 + 8 + data_len)).to_be_bytes())?;
    w.write_all(b"AIFF")?;
    w.write_all(b"COMM")?;
    w.write_all(&18u32.to_be_bytes())?;
    w.write_all(&(signal.channels as i16).to_be_bytes())?;
    w.write_all(&frames.to_be_bytes())?;
    w.write_all(&16i16.to_be_bytes())?;
    w.write_all(&extended_80(signal.sample_rate))?;
    w.write_all(b"SSND")?;
    w.write_all(&(8 + data_len).to_be_bytes())?;
    w.write_all(&0u32.to_be_bytes())?;
    w.write_all(&0u32.to_be_bytes())?;
    for s in ints {
        w.write_all(&s.to_be_bytes())?;
    }
    w.flush()
}

/// An integer as an IEEE 754 80-bit extended float, the AIFF sample-rate encoding.
fn extended_80(value: u32) -> [u8; 10] {
    let mut out = [0u8; 10];
    if value == 0 {
        return out;
    }
    let shift = value.leading_zeros();
    let exponent = 16383 + 31 - shift as u16;
    let mantissa = u64::from(value) << (32 + shift);
    out[..2].copy_from_slice(&exponent.to_be_bytes());
    out[2..].copy_from_slice(&mantissa.to_be_bytes());
    out
}

fn encode(format: Format, wav: &Path, out: &Path) -> Result<(), FixtureError> {
    let (tool, args): (&'static str, Vec<&std::ffi::OsStr>) = match format {
        Format::Flac16 => (
            "flac",
            vec![
                "--silent".as_ref(),
                "--force".as_ref(),
                "-o".as_ref(),
                out.as_os_str(),
                wav.as_os_str(),
            ],
        ),
        Format::Mp3 => (
            "lame",
            vec![
                "--quiet".as_ref(),
                "-b".as_ref(),
                "192".as_ref(),
                wav.as_os_str(),
                out.as_os_str(),
            ],
        ),
        Format::OggVorbis => (
            "ffmpeg",
            vec![
                "-v".as_ref(),
                "error".as_ref(),
                "-y".as_ref(),
                "-i".as_ref(),
                wav.as_os_str(),
                "-c:a".as_ref(),
                "libvorbis".as_ref(),
                out.as_os_str(),
            ],
        ),
        Format::Wav16 | Format::WavF32 | Format::Aiff16 => unreachable!("written natively"),
    };
    let output = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| FixtureError::EncoderMissing {
            tool,
            reason: e.to_string(),
        })?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        // ffmpeg builds without libvorbis fail here; treat that as a missing encoder.
        if format == Format::OggVorbis && reason.contains("libvorbis") {
            return Err(FixtureError::EncoderMissing { tool, reason });
        }
        return Err(FixtureError::EncoderFailed { tool, reason });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_80_encodes_common_rates() {
        assert_eq!(
            extended_80(44_100),
            [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            extended_80(48_000),
            [0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(extended_80(1), [0x3F, 0xFF, 0x80, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn wav_fixtures_read_back_with_the_recorded_signal() {
        let dir = FixtureDir::new().unwrap();
        for format in [Format::Wav16, Format::WavF32] {
            let fixture = dir
                .write(
                    &format!("{format:?}"),
                    FixtureSpec {
                        format,
                        sample_rate: 22_050,
                        channels: 2,
                        frames: 500,
                        content: Content::Noise { seed: 3 },
                    },
                )
                .unwrap();
            let mut reader = hound::WavReader::open(&fixture.path).unwrap();
            let read: Vec<f32> = match format {
                Format::WavF32 => reader.samples::<f32>().map(Result::unwrap).collect(),
                _ => reader
                    .samples::<i16>()
                    .map(|s| f32::from(s.unwrap()) / 32768.0)
                    .collect(),
            };
            assert_eq!(read, fixture.signal.samples, "{format:?} content");
        }
    }

    #[test]
    fn fixture_dir_is_removed_on_drop() {
        let dir = FixtureDir::new().unwrap();
        let path = dir.path().to_path_buf();
        assert!(path.is_dir());
        drop(dir);
        assert!(!path.exists());
    }
}

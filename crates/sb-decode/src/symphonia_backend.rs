//! The pure-Rust backend: symphonia demux/decode + rubato resampling (ADR-0038 phase 2).
//!
//! Decodes once at the source rate and fans out to every requested `AudioSpec`: channel layout
//! (native or mono mean) is applied in Rust, resampled specs go through rubato. `enable_gapless`
//! is on, so MP3 priming/padding is trimmed by the demuxer and container lengths are
//! gapless-aware. Vorbis still over-delivers its final packet past the last granule, so native
//! delivery is capped at the gapless-aware `n_frames` for Vorbis (the granule is authoritative
//! there; other codecs deliver as decoded, like the Gst backend). Resampled streams hold back
//! one output block and trim or zero-pad it at EOS to exactly
//! `round(source_frames × rate / source_rate)` frames, mirroring the Gst backend's
//! `Branch::finish`. Range decodes run from frame 0 to EOF and drop frames outside the range,
//! the same documented gap as the Gst backend.

use std::fs::File;
use std::path::Path;

use rubato::{Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction};
use sb_core::{
    AudioProps, AudioSpec, BlockSink, CancelToken, Channels, Codec, DecodeError, Region,
};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, CodecType, DecoderOptions};
use symphonia::core::errors::Error as SymphError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::{Backend, has_supported_extension};

/// Input frames per rubato `process` call. The EOS trim bounds rubato's cumulative rounding
/// drift to well under one output block at this size.
const RESAMPLE_CHUNK: usize = 1024;
/// Delivery block cap so cancel is checked between blocks even when one packet holds many frames.
const DELIVER_CHUNK: usize = 2048;

/// The pure-Rust [`Backend`]. Stateless; every `decode` opens its own reader.
#[derive(Clone, Debug, Default)]
pub struct SymphoniaBackend;

impl SymphoniaBackend {
    pub fn new() -> Self {
        Self
    }
}

fn map_codec(id: CodecType, path: &Path) -> Codec {
    use symphonia::core::codecs::*;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match id {
        CODEC_TYPE_FLAC => Codec::Flac,
        CODEC_TYPE_MP3 => Codec::Mp3,
        CODEC_TYPE_VORBIS => Codec::Vorbis,
        CODEC_TYPE_OPUS => Codec::Opus,
        CODEC_TYPE_AAC => Codec::Aac,
        CODEC_TYPE_ALAC => Codec::Alac,
        CODEC_TYPE_MP1 => Codec::Other("mp1".into()),
        CODEC_TYPE_MP2 => Codec::Other("mp2".into()),
        _ if ext == "aif" || ext == "aiff" => Codec::Aiff,
        _ if ext == "wav" => Codec::Wav,
        _ => Codec::Other(format!("{id:?}")),
    }
}

/// One output stream: a spec index plus its delivery state.
struct Stream {
    spec: usize,
    out_channels: usize,
    /// `None` = native rate (direct delivery); `Some(r)` = rubato resampling to `r`.
    rate: Option<u32>,
    src_rate: u32,
    /// Output frames pushed to `deliver` so far (before window slicing).
    position: u64,
    /// Produced-stream cap: Vorbis native streams cap at the gapless-aware `n_frames`.
    cap: Option<u64>,
    /// Delivery window in this stream's frames (ranges are scaled for resampled streams).
    window: (u64, u64),
    /// Pending mixed input samples (interleaved `out_channels`), resampled streams only.
    input: Vec<f32>,
    resampler: Option<SincFixedIn<f32>>,
    /// Held-back output block (interleaved), resampled streams only.
    held: Option<Vec<f32>>,
}

impl Stream {
    fn new(spec: usize, audio: &AudioSpec, src_rate: u32, src_channels: usize, n_frames: Option<u64>, codec: &Codec, range: Option<Region>) -> Self {
        let out_channels = match audio.channels {
            Channels::Mono => 1,
            Channels::Native => src_channels,
        };
        let rate = audio.rate;
        // Vorbis over-delivers its final packet past the last granule; the gapless-aware
        // n_frames is the granule-exact length, so cap native delivery there. Other codecs
        // deliver as decoded (the demuxer's gapless mode already trims MP3).
        let cap = match (rate, codec) {
            (None, Codec::Vorbis) => n_frames,
            _ => None,
        };
        let window = match (rate, range) {
            (None, Some(r)) => (r.start().0, r.end().0),
            (Some(r), Some(region)) => (scale(region.start().0, r, src_rate), scale(region.end().0, r, src_rate)),
            (_, None) => (0, u64::MAX),
        };
        Stream {
            spec,
            out_channels,
            rate,
            src_rate,
            position: 0,
            cap,
            window,
            input: Vec::new(),
            resampler: None,
            held: None,
        }
    }

    /// A source frame position in this stream's frames, rounded to nearest (Gst backend's scale).
    fn scale_to(&self, frame: u64) -> u64 {
        match self.rate {
            None => frame,
            Some(r) => scale(frame, r, self.src_rate),
        }
    }

    fn push(&mut self, samples: &[f32], src_channels: usize, cancel: &CancelToken, sink: &mut dyn BlockSink) -> Result<(), DecodeError> {
        // Channel layout first: mono is the exact channel mean, as the Gst backend computes it.
        let mixed: std::borrow::Cow<'_, [f32]> = if self.out_channels == src_channels {
            std::borrow::Cow::Borrowed(samples)
        } else {
            let scale = 1.0 / src_channels as f32;
            std::borrow::Cow::Owned(
                samples
                    .chunks_exact(src_channels)
                    .map(|frame| frame.iter().sum::<f32>() * scale)
                    .collect(),
            )
        };
        let data = &mixed[..];
        match self.rate {
            None => self.deliver(data, cancel, sink),
            Some(_) => {
                self.input.extend_from_slice(data);
                while self.input.len() / self.out_channels >= RESAMPLE_CHUNK {
                    let chunk: Vec<f32> = self.input.drain(..RESAMPLE_CHUNK * self.out_channels).collect();
                    let out = self.process(&chunk, false)?;
                    self.rotate(out, cancel, sink)?;
                }
                Ok(())
            }
        }
    }

    fn process(&mut self, chunk: &[f32], partial: bool) -> Result<Vec<f32>, DecodeError> {
        let frames = chunk.len() / self.out_channels;
        if self.resampler.is_none() {
            let rate = self.rate.expect("resampled stream");
            let params = SincInterpolationParameters {
                sinc_len: 64,
                f_cutoff: 0.95,
                interpolation: SincInterpolationType::Linear,
                oversampling_factor: 128,
                window: WindowFunction::BlackmanHarris2,
            };
            let ratio = rate as f64 / self.src_rate as f64;
            self.resampler = Some(
                SincFixedIn::<f32>::new(ratio, 2.0, params, RESAMPLE_CHUNK, self.out_channels)
                    .map_err(|e| DecodeError::Failed(format!("rubato: {e}")))?,
            );
        }
        let mut channels: Vec<Vec<f32>> = vec![Vec::with_capacity(frames); self.out_channels];
        for frame in chunk.chunks_exact(self.out_channels) {
            for (c, sample) in frame.iter().enumerate() {
                channels[c].push(*sample);
            }
        }
        let resampler = self.resampler.as_mut().expect("set above");
        let out = if partial {
            resampler.process_partial(Some(&channels), None)
        } else {
            resampler.process(&channels, None)
        }
        .map_err(|e| DecodeError::Failed(format!("rubato: {e}")))?;
        // Re-interleave.
        let out_frames = out.first().map_or(0, Vec::len);
        let mut interleaved = Vec::with_capacity(out_frames * self.out_channels);
        for i in 0..out_frames {
            for c in &out {
                interleaved.push(c[i]);
            }
        }
        Ok(interleaved)
    }

    /// Hold back one output block: deliver the previous held block, hold the new one.
    fn rotate(&mut self, out: Vec<f32>, cancel: &CancelToken, sink: &mut dyn BlockSink) -> Result<(), DecodeError> {
        if let Some(prev) = self.held.replace(out) {
            self.deliver(&prev, cancel, sink)?;
        }
        Ok(())
    }

    /// Cap-slice, window-slice, then hand whole frames to the sink in cancel-checked chunks.
    fn deliver(&mut self, data: &[f32], cancel: &CancelToken, sink: &mut dyn BlockSink) -> Result<(), DecodeError> {
        let ch = self.out_channels;
        let mut frames = data.len() / ch;
        if let Some(cap) = self.cap {
            frames = frames.min(cap.saturating_sub(self.position) as usize);
        }
        let data = &data[..frames * ch];
        let first = self.position;
        self.position += frames as u64;
        let from = self.window.0.saturating_sub(first).min(frames as u64) as usize;
        let to = self.window.1.saturating_sub(first).min(frames as u64) as usize;
        if from >= to {
            return Ok(());
        }
        let slice = &data[from * ch..to * ch];
        let mut off = 0usize;
        while off < slice.len() {
            if cancel.is_cancelled() {
                return Err(DecodeError::Cancelled);
            }
            let end = (off + DELIVER_CHUNK * ch).min(slice.len());
            sink.block(self.spec, &slice[off..end]);
            off = end;
        }
        Ok(())
    }

    /// EOS: flush the resampler remainder, then trim or zero-pad the held tail so the stream
    /// spans exactly `round(source_frames × rate / src_rate)` frames (Gst backend's finish).
    fn finish(&mut self, source_frames: u64, cancel: &CancelToken, sink: &mut dyn BlockSink) -> Result<(), DecodeError> {
        let Some(_) = self.rate else {
            return Ok(());
        };
        let mut tail = self.held.take().unwrap_or_default();
        if !self.input.is_empty() {
            let rest: Vec<f32> = std::mem::take(&mut self.input);
            let out = self.process(&rest, true)?;
            // Deliver the previously held block, then trim the final partial output.
            if !tail.is_empty() {
                self.deliver(&tail, cancel, sink)?;
            }
            tail = out;
        }
        let target = self.scale_to(source_frames);
        let missing = target.saturating_sub(self.position) as usize;
        tail.resize(missing * self.out_channels, 0.0);
        self.deliver(&tail, cancel, sink)
    }
}

/// A source frame position at rate `rate`, rounded to nearest.
fn scale(frame: u64, rate: u32, src_rate: u32) -> u64 {
    let num = u128::from(frame) * u128::from(rate);
    let den = u128::from(src_rate);
    ((num + den / 2) / den) as u64
}

/// The AIFF COMM chunk's `numSampleFrames`, the authoritative frame count (what GStreamer's
/// aiffparse reports). symphonia 0.5.5 instead derives `n_frames` from the raw SSND chunk
/// length, which includes the 8 offset/blockSize bytes, over-reporting by `8 / block_size`
/// frames; the decoded audio itself is exact. Returns `None` when the header cannot be parsed.
fn aiff_comm_frames(path: &Path) -> Option<u64> {
    use std::io::Read;
    let mut f = File::open(path).ok()?;
    let mut header = [0u8; 12];
    f.read_exact(&mut header).ok()?;
    if &header[0..4] != b"FORM" || &header[8..12] != b"AIFF" {
        return None;
    }
    // Walk chunks (id + big-endian length, padded to even) within a bounded header region.
    let mut buf = [0u8; 8];
    for _ in 0..64 {
        f.read_exact(&mut buf).ok()?;
        let len = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as u64;
        if &buf[0..4] == b"COMM" {
            let mut comm = [0u8; 6];
            f.read_exact(&mut comm).ok()?;
            let frames = u32::from_be_bytes([comm[2], comm[3], comm[4], comm[5]]);
            return (frames > 0).then_some(u64::from(frames));
        }
        // Skip this chunk's body plus its even-alignment pad byte.
        let skip = len + (len & 1);
        let mut limited = (&mut f).take(skip);
        std::io::copy(&mut limited, &mut std::io::sink()).ok()?;
    }
    None
}

impl Backend for SymphoniaBackend {
    fn can_decode(&self, path: &Path) -> bool {
        has_supported_extension(path)
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        let file = File::open(path).map_err(|e| DecodeError::Failed(format!("open: {e}")))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        // Gapless on: the demuxer trims MP3 priming/padding and reports gapless-aware lengths.
        let options = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &options, &MetadataOptions::default())
            .map_err(|e| DecodeError::Unsupported(format!("probe: {e}")))?;
        let mut reader = probed.format;

        let track_id = reader
            .default_track()
            .or_else(|| {
                reader
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .map(|t| t.id)
            .ok_or_else(|| DecodeError::Unsupported("no audio stream".into()))?;

        let mut decoder = {
            let t = reader
                .tracks()
                .iter()
                .find(|t| t.id == track_id)
                .expect("track listed");
            symphonia::default::get_codecs()
                .make(&t.codec_params, &DecoderOptions::default())
                .map_err(|e| DecodeError::Unsupported(format!("codec: {e}")))?
        };

        let (src_rate, src_channels, n_frames, bits, codec_id) = {
            let t = reader
                .tracks()
                .iter()
                .find(|t| t.id == track_id)
                .expect("track listed");
            (
                t.codec_params
                    .sample_rate
                    .ok_or_else(|| DecodeError::Unsupported("no sample rate".into()))?,
                t.codec_params.channels.map(|c| c.count()).unwrap_or(2),
                t.codec_params.n_frames,
                t.codec_params.bits_per_sample,
                t.codec_params.codec,
            )
        };

        let codec = map_codec(codec_id, path);
        // AIFF: prefer the COMM chunk's authoritative frame count over symphonia's SSND-derived
        // n_frames (see aiff_comm_frames); fall back to n_frames when unparseable or zero.
        let n_frames = if codec == Codec::Aiff {
            aiff_comm_frames(path).or(n_frames)
        } else {
            n_frames
        };
        let bit_depth = match codec {
            Codec::Wav | Codec::Aiff | Codec::Flac | Codec::Alac => bits.and_then(|b| u16::try_from(b).ok()),
            _ => None,
        };
        let props = AudioProps {
            sample_rate: src_rate,
            channels: src_channels as u16,
            bit_depth,
            frames: n_frames,
            codec: codec.clone(),
        };
        sink.begin(&props);

        let mut streams: Vec<Stream> = specs
            .iter()
            .enumerate()
            .map(|(i, s)| Stream::new(i, s, src_rate, src_channels, n_frames, &codec, range))
            .collect();

        let mut decoded: u64 = 0;
        loop {
            if cancel.is_cancelled() {
                return Err(DecodeError::Cancelled);
            }
            let packet = match reader.next_packet() {
                Ok(p) => p,
                Err(SymphError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(SymphError::ResetRequired) => break,
                Err(e) => return Err(DecodeError::Failed(format!("next_packet: {e}"))),
            };
            if packet.track_id() != track_id {
                continue;
            }
            let decoded_audio = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphError::DecodeError(_)) => continue,
                Err(e) => return Err(DecodeError::Failed(format!("decode: {e}"))),
            };
            let spec = *decoded_audio.spec();
            let frames = decoded_audio.frames();
            let mut buf = SampleBuffer::<f32>::new(decoded_audio.capacity() as u64, spec);
            buf.copy_interleaved_ref(decoded_audio);
            for stream in &mut streams {
                stream.push(buf.samples(), spec.channels.count(), cancel, sink)?;
            }
            decoded += frames as u64;
        }

        // The capped native count is the source length every resampled target scales from.
        let vorbis_cap = (codec == Codec::Vorbis).then_some(n_frames).flatten();
        let source_frames = vorbis_cap.map_or(decoded, |cap| decoded.min(cap));
        for stream in &mut streams {
            stream.finish(source_frames, cancel, sink)?;
        }

        Ok(AudioProps {
            frames: Some(source_frames),
            ..props
        })
    }
}

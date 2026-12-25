//! Spike: symphonia as a decode backend, measured against the sb-core conformance kit.
//!
//! Answers ADR-0038's open questions:
//!   1. format coverage (incl. Ogg Vorbis; Opus expected to be a gap)
//!   2. gapless/priming offsets for MP3 and Ogg Vorbis vs GStreamer's measured 0
//!   3. up-front duration estimates (codec params before any decode)
//!   4. seek granularity for range decodes
//!   5. rubato resample length exactness vs `round(frames * rate / source_rate)`
//!
//! Spike limitations (deliberate): resampled `AudioSpec`s are rejected; range decodes
//! decode from the start and skip (sample-exact but slow) — seek granularity is measured
//! separately by the seek probe. Run with `SPIKE_DEBUG=1` for per-packet diagnostics.

use std::fs::File;
use std::path::Path;
use std::process::Command;

use sb_core::analysis::{
    AudioProps, AudioSpec, BlockSink, CancelToken, Channels, Codec, Cost, DecodeError, Decoder,
    ProviderInfo,
};
use sb_core::conformance::{
    Content, FixtureDir, FixtureSpec, Format, check_decoder, measure_lossy_offsets,
};
use sb_core::timeline::{Frame, Region};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, CodecType, DecoderOptions};
use symphonia::core::errors::Error as SymphError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

fn debug_enabled() -> bool {
    std::env::var("SPIKE_DEBUG").is_ok()
}

struct SymphoniaDecoder;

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

fn deliver(specs: &[AudioSpec], sink: &mut dyn BlockSink, ch: usize, slice: &[f32]) {
    for (i, s) in specs.iter().enumerate() {
        match s.channels {
            Channels::Native => sink.block(i, slice),
            Channels::Mono => {
                let mono: Vec<f32> = slice
                    .chunks(ch)
                    .map(|f| f.iter().sum::<f32>() / ch as f32)
                    .collect();
                sink.block(i, &mono);
            }
        }
    }
}

impl Decoder for SymphoniaDecoder {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "symphonia-spike".into(),
            version: "0.1.0".into(),
            produces: vec![],
            cost: Cost::Moderate,
        }
    }

    fn can_decode(&self, path: &Path) -> bool {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        matches!(
            ext.as_str(),
            "wav" | "aif" | "aiff" | "flac" | "mp3" | "ogg" | "opus" | "m4a" | "aac"
        )
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        if specs.iter().any(|s| s.rate.is_some()) {
            return Err(DecodeError::Unsupported(
                "spike: resampled specs not implemented".into(),
            ));
        }
        let file = File::open(path).map_err(|e| DecodeError::Failed(format!("open: {e}")))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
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

        let (sample_rate, src_channels, n_frames, bits, codec_id) = {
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
        let bit_depth = match codec {
            Codec::Wav | Codec::Aiff | Codec::Flac | Codec::Alac => bits.map(|b| b as u16),
            _ => None,
        };
        let props = AudioProps {
            sample_rate,
            channels: src_channels as u16,
            bit_depth,
            frames: n_frames,
            codec,
        };
        sink.begin(&props);

        // Spike: range decodes decode from the start and skip; seek granularity is
        // measured by the separate seek probe.
        let range = range.map(|r| (r.start().0, r.end().0));
        let mut pos: u64 = 0;
        let mut delivered: u64 = 0;
        let mut packet_no = 0usize;

        loop {
            if cancel.is_cancelled() {
                return Err(DecodeError::Cancelled);
            }
            let packet = match reader.next_packet() {
                Ok(p) => p,
                Err(SymphError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(SymphError::ResetRequired) => break,
                Err(e) => return Err(DecodeError::Failed(format!("next_packet: {e}"))),
            };
            if packet.track_id() != track_id {
                continue;
            }
            packet_no += 1;
            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphError::DecodeError(e)) => {
                    if debug_enabled() {
                        eprintln!("spike: skipping undecodable packet {packet_no}: {e}");
                    }
                    continue;
                }
                Err(e) => return Err(DecodeError::Failed(format!("decode: {e}"))),
            };
            let spec = *decoded.spec();
            let ch = spec.channels.count();
            let frames = decoded.frames();
            if debug_enabled() && packet_no <= 3 {
                eprintln!(
                    "spike: packet {packet_no} ts={} dur={} decoded_frames={frames} ch={ch} rate={}",
                    packet.ts(),
                    packet.dur(),
                    spec.rate
                );
            }
            let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
            buf.copy_interleaved_ref(decoded);
            let samples = buf.samples();

            let (ds, de) = match range {
                Some((s, e)) => (pos.max(s), (pos + frames as u64).min(e)),
                None => (pos, pos + frames as u64),
            };
            if ds < de {
                let from = ((ds - pos) as usize) * ch;
                let to = ((de - pos) as usize) * ch;
                let slice = &samples[from..to];
                // Chunked delivery so cancel is checked between blocks.
                let chunk = 2048usize * ch;
                let mut off = 0usize;
                while off < slice.len() {
                    if cancel.is_cancelled() {
                        return Err(DecodeError::Cancelled);
                    }
                    let end = (off + chunk).min(slice.len());
                    deliver(specs, sink, ch, &slice[off..end]);
                    off = end;
                }
                delivered += de - ds;
            }
            pos += frames as u64;
            if let Some((_, e)) = range
                && pos >= e
            {
                break;
            }
        }

        Ok(AudioProps {
            frames: Some(delivered),
            ..props
        })
    }
}

/// Opens `path` with symphonia directly and reports the codec params available before
/// any decoding (the raw material for up-front duration estimates).
fn probe_estimates(path: &Path) -> String {
    let Ok(file) = File::open(path) else {
        return "open failed".into();
    };
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let Ok(probed) = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) else {
        return "probe failed".into();
    };
    let reader = probed.format;
    let Some(track) = reader.default_track() else {
        return "no default track".into();
    };
    let p = &track.codec_params;
    format!(
        "codec={:?} rate={:?} ch={:?} n_frames={:?} time_base={:?} bits={:?}",
        p.codec,
        p.sample_rate,
        p.channels.map(|c| c.count()),
        p.n_frames,
        p.time_base.map(|tb| (tb.numer, tb.denom)),
        p.bits_per_sample
    )
}

/// Seeks to `frame` with `SeekMode::Accurate` and reports where the demuxer actually
/// landed, plus the first packet and decoded block after the seek.
fn probe_seek(path: &Path, frame: u64) -> String {
    let Ok(file) = File::open(path) else {
        return "open failed".into();
    };
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let Ok(probed) = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) else {
        return "probe failed".into();
    };
    let mut reader = probed.format;
    let Some(track) = reader.default_track() else {
        return "no default track".into();
    };
    let track_id = track.id;
    let rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let Some(tb) = track.codec_params.time_base else {
        return "no time base: cannot seek by timestamp".into();
    };
    let ts = (frame as u128 * tb.denom as u128 / (tb.numer as u128 * rate as u128)) as u64;
    let mut decoder = match symphonia::default::get_codecs().make(
        &track.codec_params,
        &DecoderOptions::default(),
    ) {
        Ok(d) => d,
        Err(e) => return format!("codec: {e}"),
    };
    let seeked = match reader.seek(
        SeekMode::Accurate,
        SeekTo::TimeStamp { ts, track_id },
    ) {
        Ok(s) => s,
        Err(e) => return format!("seek failed: {e}"),
    };
    let landed_frame = seeked.actual_ts as u128 * tb.numer as u128 * rate as u128 / tb.denom as u128;
    let mut out = format!(
        "target frame {frame} (ts {ts}); accurate seek landed at ts {} (frame {landed_frame})",
        seeked.actual_ts
    );
    match reader.next_packet() {
        Ok(pkt) => {
            out += &format!("; first packet ts={} dur={}", pkt.ts(), pkt.dur());
            if pkt.track_id() == track_id {
                match decoder.decode(&pkt) {
                    Ok(d) => out += &format!(", decoded {} frames", d.frames()),
                    Err(e) => out += &format!(", decode err: {e}"),
                }
            }
        }
        Err(e) => out += &format!("; next_packet err: {e}"),
    }
    out
}

/// Frame index of the largest absolute sample in an interleaved stream.
fn impulse_frame(samples: &[f32], ch: usize) -> Option<u64> {
    samples
        .chunks(ch)
        .enumerate()
        .max_by(|a, b| {
            a.1.iter()
                .fold(0f32, |m, s| m.max(s.abs()))
                .total_cmp(&b.1.iter().fold(0f32, |m, s| m.max(s.abs())))
        })
        .map(|(i, _)| i as u64)
}

struct Collect {
    streams: Vec<Vec<f32>>,
}

impl BlockSink for Collect {
    fn begin(&mut self, _props: &AudioProps) {}
    fn block(&mut self, spec: usize, data: &[f32]) {
        if self.streams.len() <= spec {
            self.streams.resize(spec + 1, Vec::new());
        }
        self.streams[spec].extend_from_slice(data);
    }
}

fn run_collect(
    decoder: &SymphoniaDecoder,
    path: &Path,
    specs: &[AudioSpec],
    range: Option<Region>,
) -> Result<(AudioProps, Collect), String> {
    let mut sink = Collect { streams: Vec::new() };
    match decoder.decode(path, specs, range, &mut sink, &CancelToken::new()) {
        Ok(props) => Ok((props, sink)),
        Err(e) => Err(e.to_string()),
    }
}

fn main() {
    let decoder = SymphoniaDecoder;
    println!("=== 1. check_decoder (sb-core conformance kit) ===");
    match check_decoder(&decoder) {
        Ok(()) => println!("PASS"),
        Err(e) => println!("FAIL: {e:?}"),
    }

    println!("\n=== 2. measure_lossy_offsets (GStreamer baseline: MP3 offset 0/44100 frames, Vorbis offset 0/44101) ===");
    match measure_lossy_offsets(&decoder) {
        Ok(offsets) => {
            for o in offsets {
                println!(
                    "{:?}: expected impulse at {}, found {:?}, offset {:?}, decoded {}/{} frames",
                    o.format,
                    o.expected,
                    o.found,
                    o.offset(),
                    o.decoded_frames,
                    o.source_frames
                );
            }
        }
        Err(e) => println!("FAILED: {e:?}"),
    }

    println!("\n=== 3. per-format coverage, estimates, range decodes ===");
    let dir = FixtureDir::new().expect("fixture dir");
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 44_100,
        channels: 2,
        frames: 44_100,
        content: Content::Impulse { at: 22_051 },
    };
    for format in [
        Format::Wav16,
        Format::WavF32,
        Format::Aiff16,
        Format::Flac16,
        Format::Mp3,
        Format::OggVorbis,
    ] {
        let spec = FixtureSpec { format, ..spec };
        let fixture = match dir.write(&format!("cov-{format:?}"), spec) {
            Ok(f) => f,
            Err(e) => {
                println!("{format:?}: fixture unavailable: {e}");
                continue;
            }
        };
        let path = &fixture.path;
        println!("--- {format:?} ({})", path.display());
        println!("  estimates: {}", probe_estimates(path));
        match run_collect(&decoder, path, &[AudioSpec::NATIVE], None) {
            Ok((props, sink)) => {
                let s = &sink.streams[0];
                println!(
                    "  whole decode: ok, delivered {} frames (props.frames {:?}), impulse at {:?}",
                    s.len() / 2,
                    props.frames,
                    impulse_frame(s, 2)
                );
            }
            Err(e) => println!("  whole decode: ERR {e}"),
        }
        for (start, end) in [(22_051u64, 44_100u64), (21_051, 23_051)] {
            let region = Region::new(Frame(start), Frame(end)).unwrap();
            match run_collect(&decoder, path, &[AudioSpec::NATIVE], Some(region)) {
                Ok((_, sink)) => {
                    let s = &sink.streams[0];
                    println!(
                        "  range [{start}, {end}): delivered {} frames (expect {}), impulse at {:?}",
                        s.len() / 2,
                        end - start,
                        impulse_frame(s, 2)
                    );
                }
                Err(e) => println!("  range [{start}, {end}): ERR {e}"),
            }
        }
        println!("  seek probe: {}", probe_seek(path, 22_051));
    }

    println!("\n=== 4. Opus coverage (expected gap) ===");
    let wav = dir
        .write("opus-src", FixtureSpec {
            format: Format::Wav16,
            sample_rate: 44_100,
            channels: 2,
            frames: 44_100,
            content: Content::Impulse { at: 22_051 },
        })
        .expect("wav fixture");
    let opus_path = wav.path.with_extension("opus");
    let encoded = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(&wav.path)
        .args(["-c:a", "libopus", "-b:a", "96k"])
        .arg(&opus_path)
        .status();
    match encoded {
        Ok(s) if s.success() => {
            println!("  estimates: {}", probe_estimates(&opus_path));
            match run_collect(&decoder, &opus_path, &[AudioSpec::NATIVE], None) {
                Ok((_, sink)) => println!(
                    "  opus decode: ok, {} frames, impulse at {:?}",
                    sink.streams[0].len() / 2,
                    impulse_frame(&sink.streams[0], 2)
                ),
                Err(e) => println!("  opus decode: ERR {e}"),
            }
        }
        _ => println!("  ffmpeg libopus unavailable, skipping"),
    }

    println!("\n=== 5. rubato resample length exactness ===");
    for (src_rate, dst_rate, frames) in [(44_100usize, 48_000usize, 44_100usize), (44_100, 22_050, 44_100), (48_000, 44_100, 96_000)] {
        let (got, want) = resample_probe(src_rate, dst_rate, frames, 1024);
        let (got1, _) = resample_probe(src_rate, dst_rate, frames, frames);
        println!(
            "  {src_rate} -> {dst_rate}, {frames} frames: chunked-1024 got {got}, single-chunk got {got1}, round-exact {want}"
        );
    }
}

fn resample_probe(src_rate: usize, dst_rate: usize, frames: usize, chunk: usize) -> (usize, usize) {
    use rubato::{
        Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
    };
    let params = SincInterpolationParameters {
        sinc_len: 64,
        f_cutoff: 0.95,
        interpolation: SincInterpolationType::Linear,
        oversampling_factor: 128,
        window: WindowFunction::BlackmanHarris2,
    };
    let ratio = dst_rate as f64 / src_rate as f64;
    let mut r = SincFixedIn::<f32>::new(ratio, 2.0, params, chunk, 2).expect("resampler");
    let input: Vec<Vec<f32>> = vec![
        (0..frames).map(|i| (i as f32 * 0.01).sin() * 0.5).collect(),
        (0..frames).map(|i| (i as f32 * 0.013).cos() * 0.5).collect(),
    ];
    let mut out_frames = 0usize;
    let mut offset = 0usize;
    while offset < frames {
        let n = (frames - offset).min(chunk);
        let block: Vec<Vec<f32>> = input.iter().map(|c| c[offset..offset + n].to_vec()).collect();
        let out = if n == chunk {
            r.process(&block, None).expect("process")
        } else {
            r.process_partial(Some(&block), None).expect("process_partial")
        };
        out_frames += out[0].len();
        offset += n;
    }
    let want = (frames as u128 * dst_rate as u128 + src_rate as u128 / 2) / src_rate as u128;
    (out_frames, want as usize)
}

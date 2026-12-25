//! Format knowledge shared by the symphonia backend and the symphonia probe, so container
//! quirks are corrected in exactly one place (ADR-0038 phase 2).

use std::fs::File;
use std::path::Path;

use sb_core::Codec;
use symphonia::core::codecs::CodecType;

/// symphonia `CodecType` → the normalised `sb_core` codec, with the container extension
/// disambiguating raw PCM (WAV vs AIFF). Mirrors the Gst backend's caps-chain table.
pub(crate) fn map_codec(id: CodecType, path: &Path) -> Codec {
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

/// The AIFF COMM chunk's `numSampleFrames`, the authoritative frame count (what GStreamer's
/// aiffparse reports). symphonia 0.5.5 instead derives `n_frames` from the raw SSND chunk
/// length, which includes the 8 offset/blockSize bytes, over-reporting by `8 / block_size`
/// frames; the decoded audio itself is exact. Returns `None` when the header cannot be parsed.
pub(crate) fn aiff_comm_frames(path: &Path) -> Option<u64> {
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

/// The frames estimate for props: the gapless-aware container length, with the AIFF COMM
/// correction (symphonia 0.5.5 over-reports AIFF from the SSND length; see aiff_comm_frames).
pub(crate) fn frames_estimate(codec: &Codec, path: &Path, n_frames: Option<u64>) -> Option<u64> {
    match codec {
        Codec::Aiff => aiff_comm_frames(path).or(n_frames),
        _ => n_frames,
    }
}

/// Sample width as stored: known only for lossless codecs, whose decoded depth is the stored
/// one (the same rule the Gst backend applies).
pub(crate) fn sample_bit_depth(codec: &Codec, bits_per_sample: Option<u32>) -> Option<u16> {
    match codec {
        Codec::Wav | Codec::Aiff | Codec::Flac | Codec::Alac => {
            bits_per_sample.and_then(|b| u16::try_from(b).ok())
        }
        _ => None,
    }
}

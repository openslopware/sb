//! GStreamer caps → `sb_core::Codec`, shared by the decoder and the probe.

use gstreamer as gst;
use sb_core::Codec;

/// The one mapping table from a caps structure to a normalised codec.
fn codec_for(s: &gst::StructureRef) -> Option<Codec> {
    let mpeg = || s.get::<i32>("mpegversion").ok();
    Some(match s.name().as_str() {
        "audio/x-wav" => Codec::Wav,
        "audio/x-aiff" => Codec::Aiff,
        "audio/x-flac" => Codec::Flac,
        "audio/x-alac" => Codec::Alac,
        "audio/x-vorbis" => Codec::Vorbis,
        "audio/x-opus" => Codec::Opus,
        "audio/mpeg" => match (mpeg(), s.get::<i32>("layer").ok()) {
            (Some(1), Some(3) | None) => Codec::Mp3,
            (Some(1), Some(layer)) => Codec::Other(format!("mp{layer}")),
            (Some(2 | 4), _) => Codec::Aac,
            _ => return None,
        },
        _ => return None,
    })
}

/// The codec of a stream, given the caps it passed through from container to decoder input
/// (raw caps may be included). The innermost known entry wins, so MP3-in-WAV is `Mp3` and raw PCM
/// in a WAV container is `Wav`. Without a known entry, the innermost non-raw caps name becomes
/// `Codec::Other`.
pub(crate) fn codec_of<'a>(chain: impl IntoIterator<Item = &'a gst::CapsRef>) -> Codec {
    let structures: Vec<&gst::StructureRef> = chain
        .into_iter()
        .filter_map(|caps| caps.structure(0))
        .collect();
    if let Some(codec) = structures.iter().rev().find_map(|s| codec_for(s)) {
        return codec;
    }
    let name = structures
        .iter()
        .rev()
        .map(|s| s.name().as_str())
        .find(|n| *n != "audio/x-raw")
        .unwrap_or("unknown");
    let short = name
        .strip_prefix("audio/x-")
        .or_else(|| name.strip_prefix("audio/"))
        .unwrap_or(name);
    Codec::Other(short.to_ascii_lowercase())
}

/// Sample width as stored: known only for lossless codecs, whose decoded depth is the stored one.
pub(crate) fn bit_depth(codec: &Codec, decoded_depth: u32) -> Option<u16> {
    let lossless = matches!(codec, Codec::Wav | Codec::Aiff | Codec::Flac | Codec::Alac);
    u16::try_from(decoded_depth)
        .ok()
        .filter(|&d| lossless && d > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codec(chain: &[&str]) -> Codec {
        gst::init().unwrap();
        let caps: Vec<gst::Caps> = chain.iter().map(|c| c.parse().unwrap()).collect();
        codec_of(caps.iter().map(|c| c.as_ref()))
    }

    #[test]
    fn maps_container_and_stream_caps() {
        let cases: &[(&[&str], Codec)] = &[
            (&["audio/x-wav", "audio/x-raw"], Codec::Wav),
            (&["audio/x-aiff", "audio/x-raw"], Codec::Aiff),
            (&["audio/x-flac"], Codec::Flac),
            (
                &["application/x-id3", "audio/mpeg, mpegversion=1, layer=3"],
                Codec::Mp3,
            ),
            (
                &["audio/mpeg, mpegversion=1, layer=2"],
                Codec::Other("mp2".into()),
            ),
            (
                &["video/quicktime", "audio/mpeg, mpegversion=4"],
                Codec::Aac,
            ),
            (&["video/quicktime", "audio/x-alac"], Codec::Alac),
            (&["application/ogg", "audio/x-vorbis"], Codec::Vorbis),
            (&["application/ogg", "audio/x-opus"], Codec::Opus),
            (
                &["audio/x-wav", "audio/mpeg, mpegversion=1, layer=3"],
                Codec::Mp3,
            ),
            (&["audio/x-wavpack"], Codec::Other("wavpack".into())),
        ];
        for (chain, expected) in cases {
            assert_eq!(&codec(chain), expected, "{chain:?}");
        }
    }

    #[test]
    fn bit_depth_only_for_lossless() {
        assert_eq!(bit_depth(&Codec::Wav, 24), Some(24));
        assert_eq!(bit_depth(&Codec::Flac, 16), Some(16));
        assert_eq!(bit_depth(&Codec::Mp3, 16), None);
        assert_eq!(bit_depth(&Codec::Wav, 0), None);
    }
}

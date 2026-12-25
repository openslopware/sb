//! The pure-Rust properties probe: symphonia header reading, no decoding (ADR-0038 phase 2).
//! Primary `Properties` provider; `GstProbe` remains the fallback in the registry.

use std::fs::File;
use std::path::Path;

use sb_core::{
    AudioProps, CancelToken, Cost, Facet, FacetKind, FacetValue, FileAnalyzer, ProviderInfo,
};
use symphonia::core::codecs::CODEC_TYPE_NULL;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::symphonia_common::{frames_estimate, map_codec, sample_bit_depth};

/// The [`FileAnalyzer`] producing the `Properties` facet without GStreamer.
///
/// Header-only: symphonia's format probe reads container headers and never decodes, so this is
/// cheap and interruptible between steps (unlike `GstProbe`'s uninterruptible Discoverer call,
/// which needs a timeout). `frames` is the gapless-aware container length — exact for lossless
/// formats, an estimate for lossy ones.
#[derive(Clone, Debug, Default)]
pub struct SymphoniaProbe;

impl SymphoniaProbe {
    pub fn new() -> Self {
        Self
    }
}

impl FileAnalyzer for SymphoniaProbe {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "symphonia-probe".into(),
            version: "1".into(),
            produces: vec![FacetKind::Properties],
            cost: Cost::Cheap,
        }
    }

    fn analyze(&self, path: &Path, cancel: &CancelToken) -> Result<Vec<Facet>, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let options = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &options, &MetadataOptions::default())
            .map_err(|e| format!("{}: probe: {e}", path.display()))?;
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let reader = probed.format;
        let track = reader
            .default_track()
            .or_else(|| {
                reader
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .ok_or_else(|| format!("{}: no audio stream", path.display()))?;
        let p = &track.codec_params;
        let sample_rate = p
            .sample_rate
            .ok_or_else(|| format!("{}: no sample rate", path.display()))?;
        let channels = p.channels.map(|c| c.count()).unwrap_or(2);
        let codec = map_codec(p.codec, path);
        let props = AudioProps {
            sample_rate,
            channels: u16::try_from(channels).unwrap_or(u16::MAX),
            bit_depth: sample_bit_depth(&codec, p.bits_per_sample),
            frames: frames_estimate(&codec, path, p.n_frames),
            codec,
        };
        Ok(vec![FacetValue::Properties(props).into()])
    }
}

//! Properties probe via GStreamer's Discoverer.

use std::path::Path;
use std::time::Duration;

use gstreamer as gst;
use gstreamer_pbutils as gst_pbutils;
use gstreamer_pbutils::prelude::*;
use sb_core::{
    AudioProps, CancelToken, Cost, Facet, FacetKind, FacetValue, FileAnalyzer, ProviderInfo,
};

use crate::codec::{bit_depth, codec_of};

/// The [`FileAnalyzer`] producing the `Properties` facet.
///
/// `frames` comes from the container's duration: exact for PCM and FLAC, an estimate for lossy
/// formats (which may include encoder priming). The Discoverer call itself cannot be interrupted,
/// so `cancel` is checked before and after it and `timeout` bounds it.
#[derive(Clone, Debug)]
pub struct GstProbe {
    timeout: Duration,
}

impl GstProbe {
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(2))
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl Default for GstProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl FileAnalyzer for GstProbe {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: "gst-probe".into(),
            version: "1".into(),
            produces: vec![FacetKind::Properties],
            cost: Cost::Cheap,
        }
    }

    fn analyze(&self, path: &Path, cancel: &CancelToken) -> Result<Vec<Facet>, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        crate::init()?;
        let uri = crate::file_uri(path)?;
        let timeout = gst::ClockTime::from_nseconds(
            u64::try_from(self.timeout.as_nanos()).unwrap_or(u64::MAX),
        );
        let discoverer = gst_pbutils::Discoverer::new(timeout).map_err(|e| e.to_string())?;
        let info = discoverer
            .discover_uri(&uri)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        if info.result() != gst_pbutils::DiscovererResult::Ok {
            return Err(format!("{}: probe {:?}", path.display(), info.result()));
        }
        let audio = info
            .audio_streams()
            .into_iter()
            .next()
            .ok_or_else(|| format!("{}: no audio stream", path.display()))?;

        let mut chain = Vec::new();
        let mut node = Some(audio.clone().upcast::<gst_pbutils::DiscovererStreamInfo>());
        while let Some(stream) = node {
            chain.extend(stream.caps());
            node = stream.previous();
        }
        chain.reverse();
        let codec = codec_of(chain.iter().map(AsRef::as_ref));

        let sample_rate = audio.sample_rate();
        Ok(vec![
            FacetValue::Properties(AudioProps {
                sample_rate,
                channels: u16::try_from(audio.channels()).unwrap_or(u16::MAX),
                bit_depth: bit_depth(&codec, audio.depth()),
                frames: info
                    .duration()
                    .map(|d| crate::frames_from_ns(d.nseconds(), sample_rate)),
                codec,
            })
            .into(),
        ])
    }
}

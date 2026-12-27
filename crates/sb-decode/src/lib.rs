//! Shared decoding behind playback and analysis (ADR-0038): one streaming API,
//! `decode(path, specs, range, sink, cancel) -> AudioProps`, with pluggable backends.
//!
//! [`Engine`] implements the `sb_core` [`Decoder`] port for the analysis engine and exposes the
//! same call directly for `sb-audio`, which decodes with `specs = [AudioSpec::NATIVE]` into its
//! deck. Backends plug in behind [`Backend`]: the pure-Rust symphonia backend is the built-in
//! one; further backends (ADR-0045 retired the GStreamer backend) implement the same trait.
//!
//! The crate keeps no global state.
//!
//! ## Known limitations
//!
//! - Resampled delivery trusts the container length for its EOS target; a container that
//!   under-reports its length (e.g. CBR MP3 without a Xing tag) can truncate a resampled stream
//!   early. Lossless containers are exact and conformance-checked.
//! - Rubato's EOS trim bounds cumulative rounding drift to under one output block at the
//!   1024-frame chunk size; larger drift would leave a resampled stream slightly long
//!   (documented, untested).
//! - Range decodes run from frame 0 to EOF and drop frames outside the range.
//! - AIFF frame estimates read the COMM chunk's `numSampleFrames` directly: symphonia 0.5.5
//!   derives `n_frames` from the raw SSND length, over-reporting by `8 / block_size` frames.
//!   The decoded audio itself is exact.
//! - Opus has no symphonia decoder (and no fallback backend since ADR-0045); AIFF-C, WavPack
//!   and Musepack are not enabled.

mod symphonia_backend;
mod symphonia_common;
mod symphonia_probe;

use std::path::Path;
use std::sync::Arc;

pub use symphonia_backend::SymphoniaBackend;
pub use symphonia_probe::SymphoniaProbe;

use sb_core::{
    AudioProps, AudioSpec, BlockSink, CancelToken, Cost, DecodeError, Decoder, ProviderInfo, Region,
};

pub(crate) fn has_supported_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        sb_core::AUDIO_EXTENSIONS
            .iter()
            .any(|x| x.eq_ignore_ascii_case(e))
    })
}

/// A decode backend: file → one PCM stream per requested [`AudioSpec`], from a single decode.
/// Blocks are pushed to the `BlockSink` on the calling thread; `begin` precedes every block.
pub trait Backend: Send + Sync {
    /// Cheap: extension or magic sniff, no decoding.
    fn can_decode(&self, path: &Path) -> bool;

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError>;
}

/// The shared decoder: one [`Backend`] plus the provider identity the analysis engine caches
/// facets under. Implements the [`Decoder`] port; `sb-audio` calls [`Engine::decode`] directly.
#[derive(Clone)]
pub struct Engine {
    backend: Arc<dyn Backend>,
    info: ProviderInfo,
}

impl Engine {
    pub fn new(backend: Arc<dyn Backend>, info: ProviderInfo) -> Self {
        Self { backend, info }
    }

    /// The pure-Rust symphonia backend (ADR-0038 phase 2, primary since ADR-0045). Provider
    /// identity `symphonia-decoder`: its output can differ from a former GStreamer decode by a
    /// frame on lossy formats, so cache keys must not collide with the retired `gst-decoder`.
    pub fn symphonia() -> Self {
        Self::new(
            Arc::new(SymphoniaBackend::new()),
            ProviderInfo {
                id: "symphonia-decoder".into(),
                version: "1".into(),
                produces: Vec::new(),
                cost: Cost::Moderate,
            },
        )
    }

    /// Decodes `path` into one stream per `spec` from a single decode. A range decode runs
    /// from frame 0 and drops frames outside the range, so the returned `frames` is exact.
    pub fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        self.backend.decode(path, specs, range, sink, cancel)
    }
}

impl Decoder for Engine {
    fn info(&self) -> ProviderInfo {
        self.info.clone()
    }

    fn can_decode(&self, path: &Path) -> bool {
        self.backend.can_decode(path)
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        self.backend.decode(path, specs, range, sink, cancel)
    }
}

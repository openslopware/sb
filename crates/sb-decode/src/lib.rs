//! Shared decoding behind playback and analysis (ADR-0038): one streaming API,
//! `decode(path, specs, range, sink, cancel) -> AudioProps`, with pluggable backends.
//!
//! [`Engine`] implements the `sb_core` [`Decoder`] port for the analysis engine and exposes the
//! same call directly for `sb-audio`, which decodes with `specs = [AudioSpec::NATIVE]` into its
//! deck. Backends plug in behind [`Backend`]: the GStreamer backend ([`GstBackend`]) is the
//! current one; a pure-Rust symphonia backend follows behind the same API.
//!
//! GStreamer is initialised lazily on first use (`gst::init` is idempotent); the crate keeps no
//! other global state.

mod codec;
mod gst_backend;
mod probe;
mod symphonia_backend;

use std::path::Path;
use std::sync::Arc;

pub use gst_backend::GstBackend;
pub use probe::GstProbe;
pub use symphonia_backend::SymphoniaBackend;

use gstreamer as gst;
use sb_core::{
    AudioProps, AudioSpec, BlockSink, CancelToken, Cost, DecodeError, Decoder, ProviderInfo, Region,
};

/// File extensions every backend accepts, lowercase (spec §2).
pub const EXTENSIONS: &[&str] = &[
    "wav", "wave", "aif", "aiff", "flac", "mp3", "ogg", "oga", "opus", "m4a",
];

pub(crate) fn has_supported_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

pub(crate) fn init() -> Result<(), String> {
    gst::init().map_err(|e| format!("GStreamer init failed: {e}"))
}

pub(crate) fn file_uri(path: &Path) -> Result<String, String> {
    let absolute = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    gst::glib::filename_to_uri(&absolute, None)
        .map(String::from)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Nanoseconds to source frames, rounded to nearest.
pub(crate) fn frames_from_ns(ns: u64, rate: u32) -> u64 {
    ((u128::from(ns) * u128::from(rate) + 500_000_000) / 1_000_000_000) as u64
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

    /// The GStreamer backend, keeping the provider identity `sb-decode-gst` used, so facet
    /// cache keys and provider lists keep working.
    pub fn gst() -> Self {
        Self::new(
            Arc::new(GstBackend::new()),
            ProviderInfo {
                id: "gst-decoder".into(),
                version: "1".into(),
                produces: Vec::new(),
                cost: Cost::Moderate,
            },
        )
    }

    /// The pure-Rust symphonia backend (ADR-0038 phase 2). A new provider identity: its output
    /// can differ from the Gst backend by a frame on lossy formats, so cache keys must not
    /// collide with `gst-decoder`.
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

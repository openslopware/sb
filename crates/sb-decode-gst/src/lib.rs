//! GStreamer providers for the analysis engine (ADR-0007): [`GstDecoder`] turns a file into PCM
//! streams, [`GstProbe`] reads its stream properties without decoding.
//!
//! GStreamer is initialised lazily on first use (`gst::init` is idempotent); the crate keeps no
//! other global state.

mod codec;
mod decoder;
mod probe;

use std::path::Path;

pub use decoder::GstDecoder;
pub use probe::GstProbe;

use gstreamer as gst;

/// File extensions both providers accept, lowercase (spec §2).
pub const EXTENSIONS: &[&str] = &[
    "wav", "wave", "aif", "aiff", "flac", "mp3", "ogg", "oga", "opus", "m4a",
];

fn has_supported_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

fn init() -> Result<(), String> {
    gst::init().map_err(|e| format!("GStreamer init failed: {e}"))
}

fn file_uri(path: &Path) -> Result<String, String> {
    let absolute = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    gst::glib::filename_to_uri(&absolute, None)
        .map(String::from)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Nanoseconds to source frames, rounded to nearest.
fn frames_from_ns(ns: u64, rate: u32) -> u64 {
    ((u128::from(ns) * u128::from(rate) + 500_000_000) / 1_000_000_000) as u64
}

//! Facets and the provider roles of the analysis engine (ADR-0006, ADR-0007, ADR-0012).
//!
//! A facet is one typed fact about a file (its waveform peaks, its stream properties, its tempo).
//! Facets come from three provider roles: a [`Decoder`] turns a file into raw PCM, an [`Analyzer`]
//! turns PCM into a facet, and a [`FileAnalyzer`] turns a path straight into facets. A
//! [`SelectionPolicy`] decides which providers run. The interchange format between decoder and
//! analyzers is interleaved `f32` samples in `-1.0..=1.0`, shaped by an [`AudioSpec`].

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::index::{FileStamp, IndexStoreError};
use crate::timeline::Region;

/// Closed on purpose: a new facet needs a core change and a rendering in every frontend.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FacetKind {
    Peaks,
    Properties,
    Tempo,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FacetValue {
    Peaks(Arc<Peaks>),
    Properties(AudioProps),
    Tempo(Tempo),
}

impl FacetValue {
    pub fn kind(&self) -> FacetKind {
        match self {
            FacetValue::Peaks(_) => FacetKind::Peaks,
            FacetValue::Properties(_) => FacetKind::Properties,
            FacetValue::Tempo(_) => FacetKind::Tempo,
        }
    }
}

/// What a provider returns: a value and, for estimates, a confidence in `0.0..=1.0`.
#[derive(Clone, Debug, PartialEq)]
pub struct Facet {
    pub value: FacetValue,
    pub confidence: Option<f32>,
}

impl From<FacetValue> for Facet {
    fn from(value: FacetValue) -> Self {
        Facet {
            value,
            confidence: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tempo {
    pub bpm: f32,
    pub basis: Basis,
    /// The tempo over time; `None` for claims and for providers that measure one value.
    pub map: Option<Arc<TempoMap>>,
}

/// Tempo over time (ADR-0017). Spans are sorted by `start`, contiguous, and the first starts at
/// frame 0, so together they cover the whole file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TempoMap {
    pub spans: Vec<TempoSpan>,
}

/// A span runs from `start` (a source frame) to the next span's start, or to the end of the file.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TempoSpan {
    pub start: u64,
    pub bpm: f32,
    /// In `0.0..=1.0`.
    pub confidence: f32,
    /// The span's beat grid (ADR-0034); `None` for maps without one.
    pub beat: Option<BeatPhase>,
}

/// Where a span's beats fall (ADR-0034): the grid is `start + offset + k * period_frames`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct BeatPhase {
    /// Source frames from the span's `start` to the first grid beat at or after it.
    pub offset: f32,
    /// How much to trust this grid, in `0.0..=1.0`; providers fold their tempo and phase
    /// evidence into it.
    pub confidence: f32,
}

/// One grid beat: its source frame and its index within the span's grid, 0 at the span start.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Beat {
    pub frame: u64,
    pub index: u32,
}

impl TempoMap {
    /// The span holding source frame `frame`; `None` only for an empty map.
    pub fn at(&self, frame: u64) -> Option<&TempoSpan> {
        let after = self.spans.partition_point(|s| s.start <= frame);
        self.spans.get(after.saturating_sub(1))
    }

    /// The grid beats inside `range` (source frames) at the source `rate`, from the spans whose
    /// tempo and beat-grid confidences are both at least `min_confidence`. A span's grid runs to
    /// the next span's start or to `range.end`, whichever comes first.
    pub fn beats(&self, range: Range<u64>, rate: u32, min_confidence: f32) -> Vec<Beat> {
        let mut beats = Vec::new();
        for (i, span) in self.spans.iter().enumerate() {
            let end = self
                .spans
                .get(i + 1)
                .map_or(range.end, |next| next.start.min(range.end));
            let start = span.start.max(range.start);
            if start >= end || span.confidence < min_confidence {
                continue;
            }
            let Some(beat) = span.beat else { continue };
            if beat.confidence < min_confidence || !span.bpm.is_finite() || span.bpm <= 0.0 {
                continue;
            }
            let period = span.period_frames(rate);
            if !period.is_finite() || period <= 0.0 {
                continue;
            }
            let origin = span.start as f64 + f64::from(beat.offset);
            let mut k = ((start as f64 - origin) / period).ceil().max(0.0) as u32;
            loop {
                let frame = origin + f64::from(k) * period;
                if frame >= end as f64 {
                    break;
                }
                if frame >= start as f64 {
                    beats.push(Beat {
                        frame: frame.round() as u64,
                        index: k,
                    });
                }
                k += 1;
            }
        }
        beats
    }
}

impl TempoSpan {
    /// The beat period in source frames at `rate`.
    pub fn period_frames(&self, rate: u32) -> f64 {
        60.0 * f64::from(rate) / f64::from(self.bpm)
    }
}

/// Where a value comes from: measured from the audio or claimed by metadata.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Basis {
    Signal,
    Name,
}

/// Which provider produced a facet. `version` is the provider's version (part of cache keys).
#[derive(Clone, Debug, PartialEq)]
pub struct Provenance {
    pub provider: String,
    pub version: String,
    /// The provider's [`Facet::confidence`]: `None` when it measures rather than estimates.
    pub confidence: Option<f32>,
}

/// A file's cache identity. `path` is root-relative when a root is supplied to [`FacetFile::read`],
/// which keeps persistent facets portable and independent of browse-root aliases.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FacetFile {
    pub path: PathBuf,
    pub stamp: FileStamp,
}

impl FacetFile {
    /// Stats `path` for the cache. Returns `None` when the file is outside `root`, is not a file,
    /// or has no modification time; those requests bypass the cache rather than guessing identity.
    pub fn read(path: &Path, root: Option<&Path>) -> Option<Self> {
        let relative = match root {
            Some(root) => path.strip_prefix(root).ok()?.to_path_buf(),
            None => path.to_path_buf(),
        };
        if relative.as_os_str().is_empty() {
            return None;
        }
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            path: relative,
            stamp: FileStamp {
                size: metadata.len(),
                modified: Some(metadata.modified().ok()?),
            },
        })
    }
}

/// Which provider, at which version, produced a facet of `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FacetKey {
    pub provider: String,
    pub version: String,
    pub kind: FacetKind,
}

impl FacetKey {
    pub fn new(info: &ProviderInfo, kind: FacetKind) -> Self {
        Self {
            provider: info.id.clone(),
            version: info.version.clone(),
            kind,
        }
    }
}

/// Thread-safe facet persistence shared by the analysis worker and the root-bound index store.
/// Implementations may evict or decline kinds they do not support; a miss is always safe. `clear`
/// is a reindex invalidation barrier, not just a best-effort delete: old values must become
/// unreachable even when clearing reports an error. `retain` uses root-relative file paths and is
/// called only after a Complete scan.
pub trait FacetStore: Send + Sync {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError>;
    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError>;
    fn clear(&self) -> Result<(), IndexStoreError>;
    fn retain(&self, present: &HashSet<PathBuf>) -> Result<(), IndexStoreError>;
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Priority {
    /// The file under the cursor. A new Interactive request supersedes earlier ones.
    Interactive,
    /// Library indexing at idle priority. Accepted but not scheduled in the MVP.
    Background,
}

/// A whole-file waveform overview, mono.
///
/// With `len = buckets.len()`, source frame `k` lies in bucket `floor(k * len / frames)`, and
/// `len <= frames`, so no bucket is empty. An empty stream has no buckets.
#[derive(Clone, Debug, PartialEq)]
pub struct Peaks {
    pub buckets: Vec<PeakBucket>,
    /// Source frames the buckets span (at the source rate, even if the analyzer resampled).
    pub frames: u64,
}

/// Sample extremes of one bucket, each in `-1.0..=1.0`, `min <= max`, and the root mean square of
/// its samples in three bands (ADR-0020): `low` below 150 Hz, `mid` from 150 Hz to 2 kHz, `high`
/// above 2 kHz. Producers without band data leave the bands at zero.
///
/// Buckets of one level are equally wide within a frame, so adjacent buckets combine per band to
/// the root of the unweighted mean of squares.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct PeakBucket {
    pub min: f32,
    pub max: f32,
    pub low: f32,
    pub mid: f32,
    pub high: f32,
}

/// Stream properties of a file at its native format.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioProps {
    pub sample_rate: u32,
    pub channels: u16,
    /// `None` for formats without a fixed sample width (lossy codecs).
    pub bit_depth: Option<u16>,
    /// Source frames after priming removal; `None` when unknown before a full decode.
    pub frames: Option<u64>,
    pub codec: Codec,
}

/// Normalised codec names; backends map their own identifiers onto these.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    Wav,
    Aiff,
    Flac,
    Mp3,
    Vorbis,
    Opus,
    Aac,
    Alac,
    /// Anything else, as a short lowercase name chosen by the adapter.
    Other(String),
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Codec::Wav => "WAV",
            Codec::Aiff => "AIFF",
            Codec::Flac => "FLAC",
            Codec::Mp3 => "MP3",
            Codec::Vorbis => "Vorbis",
            Codec::Opus => "Opus",
            Codec::Aac => "AAC",
            Codec::Alac => "ALAC",
            Codec::Other(name) => name,
        };
        f.write_str(name)
    }
}

/// The PCM shape an analyzer wants. Decoders deliver exactly this shape, converting as needed.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct AudioSpec {
    /// `None` = the source rate.
    pub rate: Option<u32>,
    pub channels: Channels,
}

impl AudioSpec {
    pub const NATIVE: AudioSpec = AudioSpec {
        rate: None,
        channels: Channels::Native,
    };
    pub const MONO: AudioSpec = AudioSpec {
        rate: None,
        channels: Channels::Mono,
    };
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Channels {
    /// Downmixed to one channel (mean of all channels).
    Mono,
    /// The source channel count, interleaved.
    Native,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderInfo {
    /// Unique within a registry; selection policies and provider lists refer to it.
    pub id: String,
    /// Bumping it invalidates cached facets from this provider.
    pub version: String,
    /// Facets this provider can produce. Empty for decoders.
    pub produces: Vec<FacetKind>,
    pub cost: Cost,
}

/// Scheduling hint. File analyzers marked `Expensive` run after the decodes; stream analyzers get
/// one decode per cost, cheapest first, so a slower one never delays a cheaper one's facet.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cost {
    Cheap,
    Moderate,
    Expensive,
}

/// Cooperative cancellation shared between the engine and a running provider.
///
/// Providers check it between blocks (or periodically) and return early once it is set; a
/// cancelled decode returns `Err(DecodeError::Cancelled)`.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Idempotent; visible to every clone.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Receives decoded PCM.
pub trait BlockSink {
    /// Called once, before any block, with the source's native properties.
    fn begin(&mut self, props: &AudioProps);
    /// `spec` indexes the `specs` slice passed to [`Decoder::decode`]; `data` is interleaved per
    /// that spec and always holds whole frames. Blocks of one spec arrive in frame order.
    fn block(&mut self, spec: usize, data: &[f32]);
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("unsupported file: {0}")]
    Unsupported(String),
    #[error("decode cancelled")]
    Cancelled,
    #[error("decode failed: {0}")]
    Failed(String),
}

/// Source role: file → raw PCM, one stream per requested [`AudioSpec`], from a single decode.
///
/// Guarantees, checked by `conformance::check_decoder`:
/// - frame numbering per ADR-0008 (priming removed, native rate);
/// - with `range: Some(r)` the first delivered frame of every stream is `r.start` and delivery
///   stops at `r.end` (exclusive, clamped to the file); `None` = the whole file from frame 0;
/// - [`BlockSink::begin`] precedes every block; the returned props describe the source, with
///   `frames` set to the source's total frame count;
/// - `cancel` is honoured promptly with `Err(DecodeError::Cancelled)`;
/// - `decode` blocks the calling thread (the engine runs it on a worker).
pub trait Decoder: Send + Sync {
    fn info(&self) -> ProviderInfo;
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

/// Filter role: PCM → one facet. Pure DSP, no I/O. One instance analyses one file.
pub trait Analyzer: Send {
    fn kind(&self) -> FacetKind;
    fn input(&self) -> AudioSpec;
    /// `props` are the source's native properties (`sample_rate` = source rate), so analyzers
    /// fed resampled audio can report positions in source frames.
    fn begin(&mut self, props: &AudioProps);
    /// Interleaved per [`Analyzer::input`], whole frames, any block size; results must not
    /// depend on how the stream was split into blocks.
    fn process(&mut self, block: &[f32]);
    fn finish(&mut self) -> Result<Facet, String>;
}

pub trait AnalyzerFactory: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn create(&self) -> Box<dyn Analyzer>;
}

/// Whole-file role: path → facets (probes, name parsers, external tools). Blocks the calling
/// thread; honours `cancel`.
pub trait FileAnalyzer: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn analyze(&self, path: &Path, cancel: &CancelToken) -> Result<Vec<Facet>, String>;
}

/// A provider the policy may pick for a facet; `failed` = it already failed for this file.
#[derive(Copy, Clone, Debug)]
pub struct Candidate<'a> {
    pub info: &'a ProviderInfo,
    pub failed: bool,
}

/// Decides which providers run for a facet, given what is already known about the file.
pub trait SelectionPolicy: Send + Sync {
    /// `false` = `select` ignores `known`, so the planner need not wait for earlier stages.
    fn uses_known(&self) -> bool;
    /// Provider ids to run next for `kind`, in order; empty = skip the facet, which the engine
    /// reports as `FacetFailed` like a facet whose candidates all failed.
    /// `candidates` follow the configured provider order for `kind`.
    fn select(
        &self,
        kind: FacetKind,
        candidates: &[Candidate],
        known: &[FacetValue],
    ) -> Vec<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: u64, bpm: f32) -> TempoSpan {
        TempoSpan {
            start,
            bpm,
            confidence: 1.0,
            beat: None,
        }
    }

    fn gridded(start: u64, bpm: f32, offset: f32, confidence: f32) -> TempoSpan {
        TempoSpan {
            beat: Some(BeatPhase { offset, confidence }),
            ..span(start, bpm)
        }
    }

    #[test]
    fn tempo_map_finds_the_span_holding_a_frame() {
        let map = TempoMap {
            spans: vec![span(0, 120.0), span(1_000, 90.0), span(2_000, 140.0)],
        };
        let bpm_at = |frame| map.at(frame).unwrap().bpm;
        assert_eq!(bpm_at(0), 120.0);
        assert_eq!(bpm_at(999), 120.0);
        assert_eq!(bpm_at(1_000), 90.0);
        assert_eq!(bpm_at(1_999), 90.0);
        assert_eq!(bpm_at(u64::MAX), 140.0);
        assert_eq!(TempoMap::default().at(0), None);
    }

    #[test]
    fn beats_follow_each_spans_grid() {
        // 120 BPM at 48 kHz is a 24_000-frame beat; the first span's grid starts 6_000 in.
        let map = TempoMap {
            spans: vec![
                gridded(0, 120.0, 6_000.0, 1.0),
                gridded(100_000, 120.0, 2_000.0, 1.0),
            ],
        };
        let beats = map.beats(0..200_000, 48_000, 0.1);
        let frames: Vec<u64> = beats.iter().map(|b| b.frame).collect();
        assert_eq!(
            frames,
            [
                6_000, 30_000, 54_000, 78_000, 102_000, 126_000, 150_000, 174_000, 198_000
            ]
        );
        assert_eq!(beats[0].index, 0);
        assert_eq!(beats[3].index, 3);
        // The second span's grid restarts its indexing at its own first beat.
        assert_eq!(beats[4].index, 0);
        assert_eq!(beats[4].frame, 102_000);
    }

    #[test]
    fn beats_clip_to_the_requested_range() {
        let map = TempoMap {
            spans: vec![gridded(0, 120.0, 6_000.0, 1.0)],
        };
        let frames: Vec<u64> = map
            .beats(30_000..54_000, 48_000, 0.1)
            .iter()
            .map(|b| b.frame)
            .collect();
        assert_eq!(frames, [30_000]);
    }

    #[test]
    fn beats_skip_spans_below_either_confidence_floor() {
        let mut weak_tempo = gridded(0, 120.0, 0.0, 1.0);
        weak_tempo.confidence = 0.05;
        let mut weak_grid = gridded(100_000, 120.0, 0.0, 1.0);
        weak_grid.beat = Some(BeatPhase {
            offset: 0.0,
            confidence: 0.05,
        });
        let mut no_grid = span(200_000, 120.0);
        no_grid.confidence = 1.0;
        let map = TempoMap {
            spans: vec![
                weak_tempo,
                weak_grid,
                no_grid,
                gridded(300_000, 120.0, 0.0, 1.0),
            ],
        };
        let frames: Vec<u64> = map
            .beats(0..400_000, 48_000, 0.1)
            .iter()
            .map(|b| b.frame)
            .collect();
        assert_eq!(frames, [300_000, 324_000, 348_000, 372_000, 396_000]);
    }
}

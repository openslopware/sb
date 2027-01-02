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
#[derive(Clone, Debug, PartialEq)]
pub struct TempoSpan {
    pub start: u64,
    pub bpm: f32,
    /// In `0.0..=1.0`.
    pub confidence: f32,
    /// The span's primary beat grid (ADR-0034); `None` for maps without one: the
    /// best-scoring candidate grid (ADR-0056). The fallback consumption rule when no
    /// fitted grid exists for the track — the top ruler draws the fit-derived grid
    /// while the fit gate passes (ADR-0054) — and the chained sync fallback.
    pub beat: Option<BeatPhase>,
    /// The span's top-N candidate grids (ADR-0056), best-scoring first. A window's phase-score
    /// landscape is multimodal in real music — beat against offbeat, or rival tatum positions —
    /// and no window-local argmax can identify the beat phase, so the provider emits the rivals
    /// within a score band of the best instead of one carried argmax. The fitted phase signal
    /// (ADR-0054) votes with every candidate, so its global consensus chooses the metrical level
    /// and the consistent mode at track scale. When non-empty, `beat` is `Some(candidates[0])`;
    /// a span may carry `beat` alone, which reads as a single-candidate set.
    pub candidates: Vec<BeatPhase>,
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

/// One grid beat: its source frame and its absolute index in the grid, counted from the grid
/// origin — negative when a shifted or extrapolated grid reaches back before it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Beat {
    pub frame: u64,
    pub index: i64,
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
        self.for_each_beat(range, rate, min_confidence, 0.0, |_, beat| beats.push(beat));
        beats
    }

    /// Calls `f` for each grid beat inside `range` at the source `rate`, with the span whose grid
    /// the beat follows (ADR-0034). Only spans whose tempo and beat-grid confidences both reach
    /// `min_confidence` contribute their own grid; spans below the floor contribute nothing (the
    /// old grid-mode extrapolation into them was removed by ADR-0034's 2027-01-01 amendment — the
    /// fitted global grid of ADR-0054 covers those regions instead). `phase_shift` moves every
    /// grid by that many beats (0.5 for the offbeat toggle), per span period. A span's grid runs
    /// to the next span's start or to `range.end`, whichever comes first. The frontend thins each
    /// grid's markers by that grid's own tempo, so it needs the span with each beat. Indices are
    /// absolute grid indices and can be negative when a grid is shifted backward.
    pub fn for_each_beat(
        &self,
        range: Range<u64>,
        rate: u32,
        min_confidence: f32,
        phase_shift: f64,
        mut f: impl FnMut(&TempoSpan, Beat),
    ) {
        for (i, span) in self.spans.iter().enumerate() {
            let end = self
                .spans
                .get(i + 1)
                .map_or(range.end, |next| next.start.min(range.end));
            let start = span.start.max(range.start);
            if start >= end {
                continue;
            }
            if span.beat_grid(min_confidence, rate).is_some() {
                emit_grid(span, start, end, rate, phase_shift, &mut f);
            }
        }
    }

    /// The regions of the continuous sync phase reference (ADR-0053). Per-span beat grids
    /// are estimated independently and jump at span boundaries — real maps jump at every
    /// boundary — so the sync phase chains each confident span's grid onto the previous
    /// one: within a region the phase is `chain + (frame - origin) / period`, and `chain`
    /// absorbs each boundary jump so the phase stays continuous while each span keeps its
    /// local tempo. Spans below the confidence floor extend the previous region (the grid
    /// mode inheritance), and frames before the first confident span have no reference.
    fn sync_regions(&self, grid: SyncGrid) -> Vec<SyncRegion> {
        let mut regions: Vec<SyncRegion> = Vec::new();
        let mut chain = 0.0f64;
        let mut open: Option<SyncRegion> = None;
        for (index, span) in self.spans.iter().enumerate() {
            let end = self
                .spans
                .get(index + 1)
                .map_or(u64::MAX, |next| next.start);
            match span.beat_grid(grid.min_confidence, grid.rate) {
                Some(beat) => {
                    let period = span.period_frames(grid.rate);
                    let origin =
                        span.start as f64 + f64::from(beat.offset) + grid.phase_shift * period;
                    if let Some(prev) = open.take() {
                        // Chain the new grid onto the previous one at this boundary.
                        let b = span.start as f64;
                        chain += (b - prev.origin) / prev.period - (b - origin) / period;
                        regions.push(SyncRegion {
                            end: span.start,
                            ..prev
                        });
                    }
                    open = Some(SyncRegion {
                        start: span.start,
                        end,
                        origin,
                        period,
                        chain,
                        bpm: span.bpm,
                    });
                }
                None => {
                    if let Some(region) = open.as_mut() {
                        region.end = end;
                    }
                }
            }
        }
        if let Some(region) = open {
            regions.push(region);
        }
        regions
    }

    /// The continuous sync phase at source frame `frame` (ADR-0053), `0.0..1.0`, and the
    /// local tempo there. `phase_shift` moves every grid by that many beats (0.5 for
    /// the offbeat toggle), as `for_each_beat` does for the displayed markers. `None` when no confident grid covers the frame. Both instances
    /// compute the same function from the same map, so their phases are comparable.
    pub fn sync_phase(&self, frame: u64, grid: SyncGrid) -> Option<(f32, f32)> {
        let region = self
            .sync_regions(grid)
            .into_iter()
            .find(|r| frame >= r.start && frame < r.end)?;
        let phase = (region.chain + (frame as f64 - region.origin) / region.period).rem_euclid(1.0);
        Some((phase as f32, region.bpm))
    }

    /// The source frame nearest `near` whose sync phase equals `target` (ADR-0053
    /// jump-align), clamped to `frames` and optionally to `bounds` (the active loop
    /// region, so a resume while looping stays inside the loop). `None` when no
    /// confident grid covers a matching frame.
    pub fn frame_at_sync_phase(
        &self,
        target: f32,
        near: u64,
        grid: SyncGrid,
        frames: u64,
        bounds: Option<Region>,
    ) -> Option<u64> {
        let target = f64::from(target).rem_euclid(1.0);
        let (lo_bound, hi_bound) =
            bounds.map_or((0, frames), |r| (r.start().0, r.end().0.min(frames)));
        let mut best: Option<(u64, u64)> = None;
        for region in self.sync_regions(grid) {
            // phase(f) = (chain + (f - origin) / period) mod 1 == target
            // <=> f = origin + (target - chain + k) * period for integer k in the region.
            let start = region.start.max(lo_bound);
            let end = region.end.min(hi_bound);
            if start >= end {
                continue;
            }
            let base = region.origin + (target - region.chain).rem_euclid(1.0) * region.period;
            let k_near = ((near as f64 - base) / region.period).round() as i64;
            let k_min = ((start as f64 - base) / region.period).ceil() as i64;
            let k_max = ((end as f64 - base) / region.period).floor() as i64;
            let lo = (k_near - 2).max(k_min);
            let hi = (k_near + 2).min(k_max);
            for k in lo..=hi {
                let f = (base + k as f64 * region.period).round() as i64;
                if f < start as i64 || f >= end as i64 {
                    continue;
                }
                let f = f as u64;
                let dist = f.abs_diff(near);
                if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                    best = Some((f, dist));
                }
            }
        }
        best.map(|(frame, _)| frame)
    }
}

/// The grid parameters for the continuous sync phase (ADR-0053): the source sample
/// rate, the confidence floor, and the offbeat phase shift in beats.
#[derive(Copy, Clone, Debug)]
pub struct SyncGrid {
    pub rate: u32,
    pub min_confidence: f32,
    pub phase_shift: f64,
}

/// The inlier tolerance of the fitted phase signal, in beats (ADR-0054 spike): a
/// span-grid vote counts toward the consensus grid when its phase lies within this
/// distance of the fitted origin.
pub const FIT_TAU_BEATS: f64 = 0.05;
/// The smallest consensus coverage (weighted share of votes inside the tolerance)
/// the fit gate accepts (ADR-0054 spike).
pub const FIT_MIN_COVERAGE: f64 = 0.6;
/// One detection sample of the tempo analyzer, in milliseconds: its onset
/// detection function emits one value per 512 samples at its fixed 44.1 kHz mono
/// analysis rate (sb-analyzer-tempo), i.e. ~11.61 ms. This is the quantum of the
/// analyzer's per-span phase estimates — their step is ~1 detection sample by
/// design and their measured accuracy floor is ~10 ms (issue-1 fit-side
/// investigation).
const FIT_DETECTION_SAMPLE_MS: f64 = 512.0 / 44_100.0 * 1000.0;
/// The analyzer's phase precision floor, in milliseconds: 1.5 detection samples
/// (~17.4 ms). The spread gate never tightens below this at normal fit tempos
/// (issue-1 fit-side fix, ADR-0054 amendment 2027-01-02): the pre-fix 0.02-beat
/// bound equaled 13.95 ms at 86 BPM — 1.2 detection samples, BELOW the
/// analyzer's own noise floor — so steady tracks failed the gate on the
/// analyzer's quantization noise (corpus: the old bound sat at the median of
/// real consensus attempts, rejecting ~half of them).
pub const FIT_MAX_SPREAD_MS: f64 = 1.5 * FIT_DETECTION_SAMPLE_MS;
/// The largest median inlier deviation the fit gate accepts, in beats at the fit
/// tempo: 0.03 (recalibrated from the pre-fix 0.02, issue-1 fit-side fix). This
/// is the gate's ceiling at fast fit levels, where a bound expressed only in
/// milliseconds grows without limit in beats and would let high metrical levels
/// launder cluster-merge folds (a beat-level phase offset D appears at metrical
/// level M as D*M mod 1, so exact few-vote maps can fold onto one phase at some
/// level; real votes carry ~1-sample scatter that suppresses most such folds).
pub const FIT_MAX_SPREAD_BEATS: f64 = 0.03;
/// The pre-fix spread bound, kept as the gate's floor at very slow fit tempos
/// (below ~69 BPM, mostly half-time rescues): the millisecond floor above would
/// otherwise TIGHTEN the old gate there (17.4 ms is a small beat fraction at
/// slow tempos) and regress currently accepted tracks. The gate never rejects
/// what the pre-fix gate accepted.
const FIT_MIN_SPREAD_BEATS: f64 = 0.02;
/// The spread gate bound in beats at fit tempo `bpm`: the analyzer's noise floor
/// `FIT_MAX_SPREAD_MS` converted to beats, clamped to never exceed
/// `FIT_MAX_SPREAD_BEATS` (fast levels) and never fall below `FIT_MIN_SPREAD_BEATS`
/// (very slow levels). Three regimes: the pre-fix 0.02 beats below ~69 BPM, the
/// 17.4 ms noise floor from ~69 to ~103 BPM, and the 0.03-beat ceiling above.
fn spread_bound_beats(bpm: f64) -> f64 {
    FIT_MAX_SPREAD_BEATS.min(FIT_MIN_SPREAD_BEATS.max(FIT_MAX_SPREAD_MS * bpm / 60_000.0))
}
/// Into how many equal time segments the vote range is divided for the
/// whole-track distribution check (ADR-0054).
pub const FIT_QUARTERS: usize = 4;
/// The smallest weighted inlier share each segment must reach for the fit gate to
/// accept (ADR-0054): the consensus must span the whole track, not one section.
pub const FIT_MIN_QUARTER_COVERAGE: f64 = 0.5;
/// The tempo preference strength of the fit search, per squared octave of distance
/// from the map's median span tempo (ADR-0054 spike; the DAFx-09 preference curve).
const FIT_TEMPO_PREFERENCE: f64 = 0.05;

/// A steady phase signal fitted to a tempo map's span-grid votes (ADR-0054,
/// amended 2027-01-01 with the retry mechanisms): one global grid —
/// `origin_frame + k * period_frames` — that the confident spans consensus on.
/// The fit is mode-seeking (the origin maximizes weighted coverage within
/// `FIT_TAU_BEATS`, so outlier spans cannot drag it) and gated; `None` when no
/// retry produces a consensus, in which case the chained per-span map remains
/// the reference. The primary fields are the reference grid at the track's beat
/// level (direct and trim fits keep their own grid; metrical-level rescues
/// derive it — see `fit_phase_signal`); per the confirmed option A the grid
/// applies to the whole track.
/// One segment of a piecewise reference grid (ADR-0054 amendment 2027-01-02):
/// a steady grid fitted to the segment's votes, chained so the reference phase
/// stays continuous and monotonic across segment boundaries. The segment
/// applies from `start_frame` up to the next segment's start; the last segment
/// extends indefinitely (option A extrapolation), and frames before the first
/// segment's start extrapolate the first segment backward.
#[derive(Clone, Debug, PartialEq)]
pub struct GridSegment {
    /// First source frame this segment's grid applies to (0.0 for the first).
    pub start_frame: f64,
    /// Source frames per beat within the segment.
    pub period_frames: f64,
    /// A source frame whose unchained phase is 0 within the segment.
    pub origin_frame: f64,
    /// Accumulated phase offset in beats chaining this segment onto the
    /// previous ones (0.0 for the first).
    pub chain: f64,
    /// The segment's reference tempo (beat level).
    pub bpm: f64,
    /// Metrical ratio of the fit that produced this segment (1.0 = direct).
    pub ratio: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FittedGrid {
    /// Source frames per beat of the reference grid.
    pub period_frames: f64,
    /// A source frame whose phase is 0 (before the offbeat shift).
    pub origin_frame: f64,
    /// The reference tempo (beat level).
    pub bpm: f64,
    /// The weighted share of votes inside the inlier tolerance, at the fit level.
    pub coverage: f64,
    /// The median inlier deviation from the grid, in beats, at the fit level.
    pub spread_beats: f64,
    /// The smallest weighted inlier share of any time segment (the whole-track
    /// distribution check, ADR-0054), at the fit level.
    pub min_quarter_coverage: f64,
    /// The metrical ratio of the fit that produced this grid (1.0 for direct
    /// and trim fits; diagnostics, ADR-0054 amendment 2027-01-01).
    pub fit_ratio: f64,
    /// The trim fraction per end of the vote range (0.0 when untrimmed;
    /// diagnostics, ADR-0054 amendment 2027-01-01).
    pub fit_trim: f64,
    /// The tempo of the fit level (diagnostics, ADR-0054 amendment 2027-01-01).
    pub fit_bpm: f64,
    /// Piecewise reference segments (ADR-0054 amendment 2027-01-02): `None`
    /// for a single global grid (direct, level, or trim fits); `Some` for a
    /// piecewise fit — time-ordered, phase-chained segments. The scalar fields
    /// then describe the dominant (most votes) segment, for display.
    pub segments: Option<Vec<GridSegment>>,
}

impl FittedGrid {
    /// The reference grid of a direct or trim-rescued fit (the fit level is the
    /// beat level), with diagnostics.
    fn from_raw(raw: RawFit, fit_ratio: f64, fit_trim: f64) -> Self {
        FittedGrid {
            period_frames: raw.period_frames,
            origin_frame: raw.origin_frame,
            bpm: raw.bpm,
            coverage: raw.coverage,
            spread_beats: raw.spread_beats,
            min_quarter_coverage: raw.min_quarter_coverage,
            fit_ratio,
            fit_trim,
            fit_bpm: raw.bpm,
            segments: None,
        }
    }
}

impl FittedGrid {
    /// The fitted phase at source frame `frame`, `0.0..1.0`, shifted by `phase_shift`
    /// beats (0.5 for the offbeat toggle), as the chained reference is.
    pub fn phase_at(&self, frame: u64, phase_shift: f64) -> f32 {
        if let Some(segs) = &self.segments {
            let seg = segs
                .iter()
                .rev()
                .find(|s| frame as f64 >= s.start_frame)
                .unwrap_or(&segs[0]);
            return (seg.chain + (frame as f64 - seg.origin_frame) / seg.period_frames + phase_shift)
                .rem_euclid(1.0) as f32;
        }
        ((frame as f64 - self.origin_frame) / self.period_frames + phase_shift).rem_euclid(1.0)
            as f32
    }

    /// The source frame nearest `near` whose fitted phase equals `target` (ADR-0053
    /// jump-align on the fitted reference), clamped to `frames` and optionally to
    /// `bounds`. `None` when no matching frame lies inside the bounds.
    pub fn frame_at_phase(
        &self,
        target: f32,
        near: u64,
        phase_shift: f64,
        frames: u64,
        bounds: Option<Region>,
    ) -> Option<u64> {
        let target = (f64::from(target) - phase_shift).rem_euclid(1.0);
        let (lo_bound, hi_bound) =
            bounds.map_or((0, frames), |r| (r.start().0, r.end().0.min(frames)));
        if lo_bound >= hi_bound {
            return None;
        }
        if let Some(segs) = &self.segments {
            // chained phase(f) == target <=> f = origin + (target - chain + k) * period
            let mut best: Option<(u64, u64)> = None;
            for (i, seg) in segs.iter().enumerate() {
                let seg_start = seg.start_frame.max(lo_bound as f64);
                let seg_end = segs
                    .get(i + 1)
                    .map_or(hi_bound as f64, |n| n.start_frame.min(hi_bound as f64));
                if seg_start >= seg_end {
                    continue;
                }
                let base =
                    seg.origin_frame + (target - seg.chain).rem_euclid(1.0) * seg.period_frames;
                let k_near = ((near as f64 - base) / seg.period_frames).round() as i64;
                let k_min = ((seg_start - base) / seg.period_frames).ceil() as i64;
                let k_max = ((seg_end - base) / seg.period_frames).floor() as i64;
                let lo = (k_near - 2).max(k_min);
                let hi = (k_near + 2).min(k_max);
                for k in lo..=hi {
                    let f = (base + k as f64 * seg.period_frames).round() as i64;
                    if f < seg_start as i64 || f >= seg_end as i64 {
                        continue;
                    }
                    let f = f as u64;
                    let dist = f.abs_diff(near);
                    if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                        best = Some((f, dist));
                    }
                }
            }
            return best.map(|(frame, _)| frame);
        }
        // phase(f) == target <=> f = origin + (target + k) * period for integer k.
        let base = self.origin_frame + target * self.period_frames;
        let k_near = ((near as f64 - base) / self.period_frames).round() as i64;
        let k_min = ((lo_bound as f64 - base) / self.period_frames).ceil() as i64;
        let k_max = ((hi_bound as f64 - base) / self.period_frames).floor() as i64;
        let lo = (k_near - 2).max(k_min);
        let hi = (k_near + 2).min(k_max);
        let mut best: Option<(u64, u64)> = None;
        for k in lo..=hi {
            let f = (base + k as f64 * self.period_frames).round() as i64;
            if f < lo_bound as i64 || f >= hi_bound as i64 {
                continue;
            }
            let f = f as u64;
            let dist = f.abs_diff(near);
            if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                best = Some((f, dist));
            }
        }
        best.map(|(frame, _)| frame)
    }

    /// Calls `f` for each fitted grid beat inside `range` (ADR-0034 amendment
    /// 2027-01-01: the bottom ruler of the waveform in grid mode), passing the
    /// segment's period so the caller can thin per segment. Beats sit at
    /// `origin_frame + phase_shift * period + k * period`; indices are the absolute
    /// grid indices `k` and can be negative when the shift reaches back before the
    /// origin. For piecewise references the index is the chained (global) beat
    /// index, monotonic across segments. One fitted grid covers the whole track.
    pub fn for_each_beat(&self, range: Range<u64>, phase_shift: f64, mut f: impl FnMut(f64, Beat)) {
        if let Some(segs) = &self.segments {
            // Each segment's own grid beats: f = origin + (k + shift) * period.
            // The index is the chained phase at the beat (rounded), monotonic
            // across segments for stable thinning.
            for (i, seg) in segs.iter().enumerate() {
                let seg_end = segs.get(i + 1).map_or(f64::INFINITY, |n| n.start_frame);
                let start = (range.start as f64).max(seg.start_frame);
                let end = (range.end as f64).min(seg_end);
                if start >= end {
                    continue;
                }
                let origin = seg.origin_frame + phase_shift * seg.period_frames;
                let k_min = ((start - origin) / seg.period_frames).floor() as i64 - 1;
                let k_max = ((end - origin) / seg.period_frames).ceil() as i64 + 1;
                for k in k_min..=k_max {
                    let frame = origin + k as f64 * seg.period_frames;
                    if frame >= start && frame < end {
                        let index = (seg.chain + k as f64 + phase_shift).round() as i64;
                        f(
                            seg.period_frames,
                            Beat {
                                frame: frame.round() as u64,
                                index,
                            },
                        );
                    }
                }
            }
            return;
        }
        let origin = self.origin_frame + phase_shift * self.period_frames;
        let k_min = ((range.start as f64 - origin) / self.period_frames).floor() as i64 - 1;
        let k_max = ((range.end as f64 - origin) / self.period_frames).ceil() as i64 + 1;
        for k in k_min..=k_max {
            let frame = origin + k as f64 * self.period_frames;
            if frame >= range.start as f64 && frame < range.end as f64 {
                f(
                    self.period_frames,
                    Beat {
                        frame: frame.round() as u64,
                        index: k,
                    },
                );
            }
        }
    }
}

/// The signed circular distance between two phases, in `(-0.5, 0.5]` beats.
fn phase_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(1.0);
    if d > 0.5 { d - 1.0 } else { d }
}

/// One span-grid vote for the fit (ADR-0054, amended 2027-01-02 with the O7
/// gate semantics): the grid-origin frame, the vote weight, and the span's
/// rated tempo, plus the span-level evidence the span-level gate statistics
/// reason about.
///
/// O7 bounded weights: a span's candidate votes are normalized to sum to the
/// span's bounded total `span_weight` — the raw pass weight of its best voting
/// candidate (`span.confidence * candidate.confidence`, times the ADR-0057
/// sub-floor down-weight when that candidate is sub-floor) — instead of each
/// candidate carrying its full weight, which inflated the gate denominator and
/// split the numerator between near-tied rivals. `weight` is the normalized
/// vote weight (mode-seeking and the tempo search stay vote-level over all
/// candidates); `span_weight` and `rel_conf` drive the span-level gate
/// statistics: a span is an inlier when ANY of its candidates lies within
/// `FIT_TAU_BEATS` of the fitted phase and then contributes
/// `span_weight * rel_conf` of its best-matching candidate, so near-tied rivals
/// count almost fully and weak rivals count less.
#[derive(Copy, Clone, Debug)]
struct FitVote {
    frame: f64,
    weight: f64,
    bpm: f64,
    /// Index of the span this vote belongs to (`TempoMap.spans` order).
    span: usize,
    /// The span's bounded total weight in this pass (the sum of its
    /// candidates' normalized vote weights).
    span_weight: f64,
    /// This candidate's raw pass weight relative to the span's best voting
    /// candidate (1.0 for the best voting candidate itself); the match-strength
    /// factor of the span-level gate. Includes the ADR-0057 sub-floor
    /// down-weight, so a sub-floor candidate's evidence never exceeds its
    /// down-weighted weight.
    rel_conf: f64,
    /// Whether this vote is the span's best voting candidate (its primary
    /// evidence; used by the piecewise best-candidate share).
    best: bool,
}

/// A raw fit result at some search center, before beat-level derivation.
#[derive(Copy, Clone, Debug)]
struct RawFit {
    period_frames: f64,
    origin_frame: f64,
    bpm: f64,
    coverage: f64,
    spread_beats: f64,
    min_quarter_coverage: f64,
}

/// Metrical ratios for the level retry (ADR-0054 amendments 2027-01-01 and
/// 2027-01-02): the search center scaled by the ratio fits at that metrical
/// level — beat-level ratios first (double/half time, 4:3 modulations), then
/// subdivision ratios (5, 6, 8, 12 — for tracks whose per-span phase estimates
/// snap to beat subdivisions, e.g. 1/6-beat grids). Order matters — first pass
/// wins; existing ratios keep their positions so prior rescues are unchanged.
pub const FIT_LEVEL_RATIOS: [f64; 12] = [
    2.0,
    0.5,
    1.5,
    2.0 / 3.0,
    4.0 / 3.0,
    0.75,
    3.0,
    4.0,
    5.0,
    6.0,
    8.0,
    12.0,
];

/// Trim fractions (per end of the vote range) for the intro/outro retry
/// (ADR-0054 amendment 2027-01-01). Order matters — first pass wins.
pub const FIT_TRIMS: [f64; 5] = [0.05, 0.10, 0.15, 0.20, 0.25];

/// The most votes the fit uses (ADR-0054 amendment 2027-01-02, span-aware since
/// the O7 gate semantics): larger maps are deterministically subsampled to bound
/// the fit cost — retries multiply it — by striding over spans (every stride-th
/// span keeps all of its candidates' votes; see `subsample_spans`), spread
/// across the whole range. Both instances compute the same subset, so phases
/// remain comparable.
pub const FIT_VOTE_CAP: usize = 1024;

/// The open inlier window (phi - TAU, phi + TAU), normalized onto the doubled
/// sorted array (both ends shifted by +1 when the window wraps past phase 0;
/// windows past phase 1 need no shift — the doubled array covers them).
fn window_bounds(phi: f64) -> (f64, f64) {
    let mut lo = phi - FIT_TAU_BEATS;
    let mut hi = phi + FIT_TAU_BEATS;
    if lo < 0.0 {
        lo += 1.0;
        hi += 1.0;
    }
    (lo, hi)
}

/// Vote phases folded mod one candidate period, sorted with prefix sums so the
/// mode-seeking origin scan runs as window queries instead of a full pass per
/// grid point (same semantics, much faster; ADR-0054 amendment 2027-01-01).
/// Inlier iterations run in original vote order so float summation order is
/// preserved.
struct SortedPhases {
    /// Phase per original vote index.
    phase: Vec<f64>,
    /// Weight per original vote index.
    weight: Vec<f64>,
    /// Doubled sorted phases (second copy + 1.0) for wraparound windows.
    sorted: Vec<f64>,
    /// Original vote index per doubled entry.
    index: Vec<usize>,
    /// Prefix sums of weights over the doubled array.
    prefix: Vec<f64>,
}

impl SortedPhases {
    fn new(votes: &[FitVote], period: f64) -> Self {
        let n = votes.len();
        let phase: Vec<f64> = votes.iter().map(|v| (v.frame % period) / period).collect();
        let weight: Vec<f64> = votes.iter().map(|v| v.weight).collect();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| phase[a].total_cmp(&phase[b]));
        let mut sorted = Vec::with_capacity(2 * n);
        let mut index = Vec::with_capacity(2 * n);
        let mut prefix = Vec::with_capacity(2 * n + 1);
        prefix.push(0.0);
        for copy in 0..2u32 {
            for &i in &order {
                sorted.push(phase[i] + f64::from(copy));
                index.push(i);
                prefix.push(prefix.last().copied().unwrap() + weight[i]);
            }
        }
        SortedPhases {
            phase,
            weight,
            sorted,
            index,
            prefix,
        }
    }

    /// Index range and weight of votes strictly inside the open window
    /// (lo, hi) on the doubled array.
    fn window(&self, lo: f64, hi: f64) -> (usize, usize, f64) {
        let start = self.sorted.partition_point(|&p| p <= lo);
        let end = self.sorted.partition_point(|&p| p < hi);
        (start, end, self.prefix[end] - self.prefix[start])
    }

    /// Inlier mask (per original vote index) for the open window around `phi`.
    fn inlier_mask(&self, phi: f64) -> Vec<bool> {
        let (lo, hi) = window_bounds(phi);
        let (start, end, _) = self.window(lo, hi);
        let mut mask = vec![false; self.phase.len()];
        for k in start..end {
            mask[self.index[k]] = true;
        }
        mask
    }

    /// The mode-seeking origin scan: the 1/360 phase grid point with the most
    /// weighted coverage within FIT_TAU_BEATS (first strict maximum wins),
    /// refined to the inliers' weighted circular mean. Returns (grid phi,
    /// refined phi, inlier weight at the refined phi). Inlier sums run in
    /// original vote order, matching the direct pass.
    fn mode_origin(&self) -> (f64, f64, f64) {
        let mut best_cov = 0.0f64;
        let mut best_phi = 0.0f64;
        for i in 0..360 {
            let phi = i as f64 / 360.0;
            let (lo, hi) = window_bounds(phi);
            let (_, _, cov) = self.window(lo, hi);
            if cov > best_cov {
                best_cov = cov;
                best_phi = phi;
            }
        }
        let inlier = self.inlier_mask(best_phi);
        let (mut sin, mut cos) = (0.0f64, 0.0f64);
        for i in 0..self.phase.len() {
            if inlier[i] {
                sin += self.weight[i] * (2.0 * std::f64::consts::PI * self.phase[i]).sin();
                cos += self.weight[i] * (2.0 * std::f64::consts::PI * self.phase[i]).cos();
            }
        }
        let phi = if sin != 0.0 || cos != 0.0 {
            (sin.atan2(cos) / (2.0 * std::f64::consts::PI)).rem_euclid(1.0)
        } else {
            best_phi
        };
        let inlier = self.inlier_mask(phi);
        let mut inlier_weight = 0.0f64;
        for i in 0..self.phase.len() {
            if inlier[i] {
                inlier_weight += self.weight[i];
            }
        }
        (best_phi, phi, inlier_weight)
    }
}

/// A median inlier deviation in beats, converted to milliseconds at the given
/// period and sample rate. Used where deviations mix tempi (piecewise segments):
/// each vote's deviation is converted at its own segment's period before the
/// median, so the gate compares like with like.
fn spread_ms(spread_beats: f64, period_frames: f64, rate: u32) -> f64 {
    spread_beats * period_frames / f64::from(rate) * 1000.0
}

/// Per-span gate evidence (O7 gate semantics): one entry per span present in
/// the votes, in first-seen order.
struct SpanEvidence {
    /// The time quarter of the span's first vote (distribution check).
    quarter: usize,
    /// The span's bounded total weight.
    weight: f64,
    /// The smallest deviation of any of the span's candidates from the fitted
    /// phase (the span is an inlier when this lies within `FIT_TAU_BEATS`).
    min_dev: f64,
    /// The period of the min-deviation vote (millisecond spread conversion).
    min_dev_period: f64,
    /// The largest `rel_conf` among the span's inlier candidates (0 when none
    /// is inlier): the match strength — near-tied rivals count almost fully,
    /// weak rivals count less.
    strength: f64,
    /// The deviation of the span's best voting candidate (best-candidate share).
    best_dev: f64,
}

/// Groups votes into per-span evidence (O7). `dev` holds each vote's deviation
/// from the fitted phase; `period_of` maps a vote to the period its deviation
/// is expressed against (for the millisecond spread); `quarter_of` maps a frame
/// to its time quarter.
fn group_spans(
    votes: &[FitVote],
    dev: &[f64],
    period_of: &impl Fn(&FitVote) -> f64,
    quarter_of: &impl Fn(f64) -> usize,
) -> Vec<SpanEvidence> {
    let mut index: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut out: Vec<SpanEvidence> = Vec::new();
    for (v, &d) in votes.iter().zip(dev.iter()) {
        let i = *index.entry(v.span).or_insert_with(|| {
            out.push(SpanEvidence {
                quarter: quarter_of(v.frame),
                weight: v.span_weight,
                min_dev: f64::INFINITY,
                min_dev_period: 0.0,
                strength: 0.0,
                best_dev: f64::INFINITY,
            });
            out.len() - 1
        });
        let e = &mut out[i];
        e.weight = v.span_weight;
        if d < e.min_dev {
            e.min_dev = d;
            e.min_dev_period = period_of(v);
        }
        if d < FIT_TAU_BEATS && v.rel_conf > e.strength {
            e.strength = v.rel_conf;
        }
        if v.best {
            e.best_dev = d;
        }
    }
    out
}

/// The O7 span-level gate statistics over grouped span evidence: (coverage,
/// spread in beats, min-quarter coverage). A span is an inlier when ANY of its
/// candidates lies within `FIT_TAU_BEATS` of the fitted phase and then
/// contributes its bounded weight times its best-matching candidate's relative
/// confidence; coverage is the inlier share of the total bounded span weight.
/// Spread is the median best-candidate deviation of the inlier spans (1.0 when
/// none). The distribution check assigns each span to the quarter of its first
/// vote and applies the same weighted coverage per quarter.
fn span_gate_stats(evidence: &[SpanEvidence]) -> (f64, f64, f64) {
    let total: f64 = evidence.iter().map(|e| e.weight).sum();
    if total <= 0.0 {
        return (0.0, 1.0, 0.0);
    }
    let mut inlier_weight = 0.0f64;
    let mut devs: Vec<f64> = Vec::new();
    let mut quarter_total = [0.0f64; FIT_QUARTERS];
    let mut quarter_inlier = [0.0f64; FIT_QUARTERS];
    for e in evidence {
        quarter_total[e.quarter] += e.weight;
        if e.min_dev < FIT_TAU_BEATS {
            let w = e.weight * e.strength;
            inlier_weight += w;
            quarter_inlier[e.quarter] += w;
            devs.push(e.min_dev);
        }
    }
    devs.sort_by(f64::total_cmp);
    let spread = if devs.is_empty() {
        1.0
    } else {
        devs[devs.len() / 2]
    };
    let coverage = inlier_weight / total;
    let min_quarter = (0..FIT_QUARTERS)
        .map(|q| {
            if quarter_total[q] > 0.0 {
                quarter_inlier[q] / quarter_total[q]
            } else {
                0.0
            }
        })
        .fold(1.0f64, f64::min);
    (coverage, spread, min_quarter)
}

/// The share of the bounded span weight whose BEST voting candidate lies within
/// `FIT_TAU_BEATS` of the fitted phase (O7): how well the grid explains the
/// spans' primary estimates, as opposed to any rival candidate. A segment can
/// pass the span-level gate on rival candidates while its best candidates
/// disagree regionally — the share separates the two.
fn best_candidate_share(evidence: &[SpanEvidence]) -> f64 {
    let total: f64 = evidence.iter().map(|e| e.weight).sum();
    if total <= 0.0 {
        return 0.0;
    }
    let inlier: f64 = evidence
        .iter()
        .filter(|e| e.best_dev < FIT_TAU_BEATS)
        .map(|e| e.weight)
        .sum();
    inlier / total
}

/// The segment's best-candidate share at a passing whole-segment fit (O7): the
/// share of the bounded span weight whose best voting candidate lies within the
/// tolerance of the fitted grid.
fn segment_best_share(votes: &[FitVote], raw: &RawFit) -> f64 {
    let phi = raw.origin_frame / raw.period_frames;
    let dev: Vec<f64> = votes
        .iter()
        .map(|v| phase_distance((v.frame % raw.period_frames) / raw.period_frames, phi).abs())
        .collect();
    let evidence = group_spans(votes, &dev, &|_| raw.period_frames, &|_| 0);
    best_candidate_share(&evidence)
}

/// One fit attempt at `center`: the coarse-to-fine tempo search, mode-seeking
/// origin, and gate over the given votes. With `distribution_check` the
/// whole-track quarter check applies (global fits); piecewise segment fits skip
/// it (meaningless inside small segments). Returns the raw grid and gate
/// statistics, or None when the gate rejects.
fn fit_at(votes: &[FitVote], center: f64, rate: u32, distribution_check: bool) -> Option<RawFit> {
    let total: f64 = votes.iter().map(|v| v.weight).sum();
    // One candidate period: (score, origin phase, bpm). The tempo-search score
    // stays vote-level over all candidates (O7): the weighted share of votes
    // inside the tolerance at the mode-sought origin, with the log-gaussian
    // tempo preference. The gate statistics below are span-level.
    let eval = |period: f64| -> (f64, f64, f64) {
        let sp = SortedPhases::new(votes, period);
        let (_, phi, inlier_weight) = sp.mode_origin();
        let coverage = inlier_weight / total;
        let bpm = 60.0 * f64::from(rate) / period;
        let octaves = (bpm / center).log2();
        let score = coverage - FIT_TEMPO_PREFERENCE * octaves * octaves;
        (score, phi, bpm)
    };

    // Coarse-to-fine multiplicative search around the given center.
    let mut best: Option<(f64, f64, f64)> = None;
    for (step, span) in [(1.0005f64, 0.03f64), (1.00005, 0.0005)] {
        let c = best.map_or(center, |b| b.2);
        let mut b = c * (1.0 - span);
        while b <= c * (1.0 + span) {
            let period = 60.0 * f64::from(rate) / b;
            let r = eval(period);
            if best.is_none_or(|x| r.0 > x.0) {
                best = Some(r);
            }
            b *= step;
        }
    }
    let (_, phi, bpm) = best?;
    let period = 60.0 * f64::from(rate) / bpm;
    // O7 gate statistics, span-level: a span is an inlier when ANY of its
    // candidates lies within the tolerance of the fitted phase, contributing
    // its bounded weight times the best-matching candidate's relative
    // confidence. Mode-seeking and the tempo search above stay vote-level.
    let fmin = votes.iter().map(|v| v.frame).fold(f64::INFINITY, f64::min);
    let fmax = votes
        .iter()
        .map(|v| v.frame)
        .fold(f64::NEG_INFINITY, f64::max);
    let range = fmax - fmin;
    let quarter_of = |frame: f64| -> usize {
        if range > 0.0 {
            (((frame - fmin) / range * FIT_QUARTERS as f64) as usize).min(FIT_QUARTERS - 1)
        } else {
            0
        }
    };
    let dev: Vec<f64> = votes
        .iter()
        .map(|v| phase_distance((v.frame % period) / period, phi).abs())
        .collect();
    let evidence = group_spans(votes, &dev, &|_| period, &quarter_of);
    let (coverage, spread, min_quarter_coverage) = span_gate_stats(&evidence);
    if !distribution_check {
        return (coverage >= FIT_MIN_COVERAGE && spread <= spread_bound_beats(bpm)).then_some(
            RawFit {
                period_frames: period,
                origin_frame: phi * period,
                bpm,
                coverage,
                spread_beats: spread,
                min_quarter_coverage: 1.0,
            },
        );
    }
    // Whole-track distribution check (ADR-0054, span-level since O7): the
    // consensus must span the entire vote range, not one section — every
    // quarter needs spans and a majority of their bounded weight inside the
    // tolerance.
    (coverage >= FIT_MIN_COVERAGE
        && spread <= spread_bound_beats(bpm)
        && min_quarter_coverage >= FIT_MIN_QUARTER_COVERAGE)
        .then_some(RawFit {
            period_frames: period,
            origin_frame: phi * period,
            bpm,
            coverage,
            spread_beats: spread,
            min_quarter_coverage,
        })
}

/// The reference grid at the track's beat level, derived from a metrical-level
/// rescue (ADR-0054 amendment 2027-01-01, user-confirmed): the period comes
/// from the median span tempo, the origin is mode-sought from the votes folded
/// at that period (the majority section's phase). Returns
/// (period_frames, origin_frame, bpm).
fn beat_level_reference(bpm_beat: f64, votes: &[FitVote], rate: u32) -> (f64, f64, f64) {
    let period = 60.0 * f64::from(rate) / bpm_beat;
    let sp = SortedPhases::new(votes, period);
    let (_, phi, _) = sp.mode_origin();
    (period, phi * period, bpm_beat)
}

/// Median rated tempo of the votes (the track's beat-level tempo proxy).
fn median_bpm(votes: &[FitVote]) -> f64 {
    let mut bpms: Vec<f64> = votes.iter().map(|v| v.bpm).collect();
    bpms.sort_by(f64::total_cmp);
    bpms[bpms.len() / 2]
}

/// Piecewise fit constants (ADR-0054 amendment 2027-01-02, spike-validated).
pub const FIT_PIECE_MAX_DEPTH: usize = 4;
pub const FIT_PIECE_SPLIT_BUDGET: usize = 24;
pub const FIT_PIECE_RATIO_BUDGET: usize = 24;
const FIT_PIECE_MIN_SPLIT_VOTES: usize = 12;
const FIT_PIECE_MIN_LEAF_VOTES: usize = 6;
/// The smallest best-candidate share (O7) at which the piecewise segmentation's
/// whole-segment short-circuit still applies. The short-circuit returns a single
/// leaf, which retires the piecewise path (a piecewise verdict needs at least
/// two segments); under span-level gates a regionally multimodal segment can
/// pass on rival candidates while its best candidates disagree, and
/// short-circuiting there self-disables the piecewise rescue. Below this share
/// of the segment's bounded span weight on the fitted grid's best-candidate
/// mode, the segmentation splits instead. Single-candidate maps are unaffected:
/// their best-candidate share equals the span-level coverage, which the passing
/// fit already bounds below by `FIT_MIN_COVERAGE` > this floor.
pub const FIT_PIECE_BEST_SHARE_FLOOR: f64 = 0.5;

/// One leaf of the piecewise segmentation: its reference grid when it passes.
struct PieceLeaf {
    pass: bool,
    ratio: f64,
    period_frames: f64,
    origin_frame: f64,
    bpm: f64,
    fit_bpm: f64,
    n_votes: usize,
    start_frame: f64,
}

fn piece_leaf_from_raw(raw: RawFit, ratio: f64, n_votes: usize, start_frame: f64) -> PieceLeaf {
    PieceLeaf {
        pass: true,
        ratio,
        period_frames: raw.period_frames,
        origin_frame: raw.origin_frame,
        bpm: raw.bpm,
        fit_bpm: raw.bpm,
        n_votes,
        start_frame,
    }
}

/// Fit one segment leaf: direct at the segment's median tempo, then the
/// metrical ratios (deriving the reference at the segment's beat level).
fn piece_leaf(votes: &[FitVote], rate: u32, ratio_budget: &mut usize) -> PieceLeaf {
    let start_frame = votes.first().map_or(0.0, |v| v.frame);
    let n_votes = votes.len();
    let center = median_bpm(votes);
    let fail = || PieceLeaf {
        pass: false,
        ratio: 0.0,
        period_frames: 0.0,
        origin_frame: 0.0,
        bpm: center,
        fit_bpm: center,
        n_votes,
        start_frame,
    };
    if n_votes < FIT_PIECE_MIN_LEAF_VOTES {
        return fail();
    }
    if let Some(raw) = fit_at(votes, center, rate, false) {
        return piece_leaf_from_raw(raw, 1.0, n_votes, start_frame);
    }
    for m in FIT_LEVEL_RATIOS {
        if *ratio_budget == 0 {
            break;
        }
        *ratio_budget -= 1;
        if let Some(raw) = fit_at(votes, center * m, rate, false) {
            let (period, origin, bpm) = beat_level_reference(center, votes, rate);
            return PieceLeaf {
                pass: true,
                ratio: m,
                period_frames: period,
                origin_frame: origin,
                bpm,
                fit_bpm: raw.bpm,
                n_votes,
                start_frame,
            };
        }
    }
    fail()
}

/// Recursive binary segmentation: split a failing segment at its max-residual
/// vote (midpoint fallback), keeping FIT_PIECE_MIN_LEAF_VOTES per side.
fn piecewise_segment(
    votes: &[FitVote],
    rate: u32,
    depth: usize,
    budget: &mut usize,
    ratio_budget: &mut usize,
) -> Vec<PieceLeaf> {
    if votes.len() < FIT_PIECE_MIN_SPLIT_VOTES || depth >= FIT_PIECE_MAX_DEPTH || *budget == 0 {
        return vec![piece_leaf(votes, rate, ratio_budget)];
    }
    *budget -= 1;
    let center = median_bpm(votes);
    if let Some(raw) = fit_at(votes, center, rate, false) {
        // O7 piecewise protection: the whole-segment short-circuit returns a
        // single leaf, which retires the piecewise path (a verdict needs at
        // least two segments). Under span-level gates a regionally multimodal
        // segment can pass on rival candidates while its best candidates
        // disagree regionally; short-circuiting there self-disables the
        // piecewise rescue, so split instead when the segment's best-candidate
        // share is below the floor.
        if segment_best_share(votes, &raw) >= FIT_PIECE_BEST_SHARE_FLOOR {
            return vec![piece_leaf_from_raw(raw, 1.0, votes.len(), votes[0].frame)];
        }
    }
    // Split guidance: mode origin at the center period (one cheap pass).
    let period0 = 60.0 * f64::from(rate) / center;
    let sp = SortedPhases::new(votes, period0);
    let (_, phi, _) = sp.mode_origin();
    let mut worst_i = votes.len() / 2;
    let mut worst_d = -1.0f64;
    for (i, &p) in sp.phase.iter().enumerate() {
        let d = phase_distance(p, phi).abs();
        if d > worst_d {
            worst_d = d;
            worst_i = i;
        }
    }
    let mid = worst_i.clamp(
        FIT_PIECE_MIN_LEAF_VOTES,
        votes.len() - FIT_PIECE_MIN_LEAF_VOTES,
    );
    let mut left = piecewise_segment(&votes[..mid], rate, depth + 1, budget, ratio_budget);
    let mut right = piecewise_segment(&votes[mid..], rate, depth + 1, budget, ratio_budget);
    left.append(&mut right);
    left
}

/// Post-hoc gate statistics of a piecewise reference over all votes:
/// (coverage, spread in beats, spread in milliseconds, min-quarter) of the
/// chained grid. Deviations are measured against each vote's own segment grid
/// (the chained phase of an inlier vote is chain + integer); the millisecond
/// spread converts each vote's deviation at its own segment's period, so the
/// gate compares like with like across segments of different tempi.
fn piecewise_stats(segs: &[GridSegment], votes: &[FitVote], rate: u32) -> (f64, f64, f64, f64) {
    let fmin = votes.iter().map(|v| v.frame).fold(f64::INFINITY, f64::min);
    let fmax = votes
        .iter()
        .map(|v| v.frame)
        .fold(f64::NEG_INFINITY, f64::max);
    let range = fmax - fmin;
    let quarter_of = |frame: f64| -> usize {
        if range > 0.0 {
            (((frame - fmin) / range * FIT_QUARTERS as f64) as usize).min(FIT_QUARTERS - 1)
        } else {
            0
        }
    };
    // Deviation from the vote's own segment grid (the chained phase of an
    // inlier vote is chain + integer, so measure against the segment grid).
    let seg_of = |frame: f64| -> &GridSegment {
        segs.iter()
            .rev()
            .find(|s| frame >= s.start_frame)
            .unwrap_or(&segs[0])
    };
    let dev: Vec<f64> = votes
        .iter()
        .map(|v| {
            let seg = seg_of(v.frame);
            phase_distance((v.frame - seg.origin_frame) / seg.period_frames, 0.0).abs()
        })
        .collect();
    // O7 span-level statistics: a span is an inlier when ANY of its candidates
    // lies within the tolerance of its segment grid.
    let evidence = group_spans(
        votes,
        &dev,
        &|v: &FitVote| seg_of(v.frame).period_frames,
        &quarter_of,
    );
    let (coverage, spread, minq) = span_gate_stats(&evidence);
    // The millisecond spread converts each inlier span's best-candidate
    // deviation at its own segment's period, so the gate compares like with
    // like across segments of different tempi.
    let mut devs_ms: Vec<f64> = evidence
        .iter()
        .filter(|e| e.min_dev < FIT_TAU_BEATS)
        .map(|e| spread_ms(e.min_dev, e.min_dev_period, rate))
        .collect();
    devs_ms.sort_by(f64::total_cmp);
    let ms_spread = if devs_ms.is_empty() {
        f64::INFINITY
    } else {
        devs_ms[devs_ms.len() / 2]
    };
    (coverage, spread, ms_spread, minq)
}

/// Piecewise fit (ADR-0054 amendment 2027-01-02, verdict gate amended
/// 2027-01-02 with the issue-1 fit-side fix): recursive binary segmentation
/// at the max-residual vote, a steady grid per segment (with metrical-ratio
/// retry), chained phase across boundaries. Returns None unless there are at
/// least two segments, every segment passes its local gate, AND the chained
/// reference passes the same global gate as a global fit, measured by
/// `piecewise_stats` over all votes against the returned segment grids:
/// coverage >= `FIT_MIN_COVERAGE`, median inlier deviation within
/// `FIT_MAX_SPREAD_MS` (milliseconds) and `FIT_MAX_SPREAD_BEATS` (beats), and
/// every time quarter >= `FIT_MIN_QUARTER_COVERAGE`.
/// The local per-segment pass alone is not sufficient — it proved each segment
/// internally steady but nothing checked that the chained reference actually
/// explains the whole track (a single passing segment would bypass the
/// whole-track distribution gate, and partial fits keep the chained per-span
/// fallback).
fn fit_piecewise(votes: &[FitVote], rate: u32) -> Option<FittedGrid> {
    let mut votes = votes.to_vec();
    votes.sort_by(|a, b| a.frame.total_cmp(&b.frame));
    let mut budget = FIT_PIECE_SPLIT_BUDGET;
    let mut ratio_budget = FIT_PIECE_RATIO_BUDGET;
    let leaves = piecewise_segment(&votes, rate, 0, &mut budget, &mut ratio_budget);
    if leaves.len() < 2 || leaves.iter().any(|l| !l.pass) {
        return None;
    }
    // Chain the segment grids so the reference phase is continuous.
    let mut segs: Vec<GridSegment> = Vec::with_capacity(leaves.len());
    let mut chain = 0.0f64;
    let mut prev: Option<&PieceLeaf> = None;
    let mut dom_idx = 0usize;
    for (i, leaf) in leaves.iter().enumerate() {
        let start = if i == 0 { 0.0 } else { leaf.start_frame };
        if let Some(p) = prev {
            let prev_phase = chain + (start - p.origin_frame) / p.period_frames;
            chain = prev_phase - (start - leaf.origin_frame) / leaf.period_frames;
        }
        if leaf.n_votes > leaves[dom_idx].n_votes {
            dom_idx = i;
        }
        segs.push(GridSegment {
            start_frame: start,
            period_frames: leaf.period_frames,
            origin_frame: leaf.origin_frame,
            chain,
            bpm: leaf.bpm,
            ratio: leaf.ratio,
        });
        prev = Some(leaf);
    }
    let (coverage, spread, ms_spread, minq) = piecewise_stats(&segs, &votes, rate);
    // The verdict is gated on the chained reference's own global statistics,
    // with the same thresholds as the global gate (issue-1 fit-side fix): the
    // local per-segment passes do not imply the chained reference explains the
    // whole track. Segments mix tempi, so the spread is checked both in
    // milliseconds (each vote converted at its own segment's period) and in
    // beats (the mixed-unit median, as reported in `FittedGrid.spread_beats`).
    if coverage < FIT_MIN_COVERAGE
        || ms_spread > FIT_MAX_SPREAD_MS
        || spread > FIT_MAX_SPREAD_BEATS
        || minq < FIT_MIN_QUARTER_COVERAGE
    {
        return None;
    }
    let dom = &segs[dom_idx];
    Some(FittedGrid {
        period_frames: dom.period_frames,
        origin_frame: dom.origin_frame,
        bpm: dom.bpm,
        coverage,
        spread_beats: spread,
        min_quarter_coverage: minq,
        fit_ratio: dom.ratio,
        fit_trim: 0.0,
        fit_bpm: leaves[dom_idx].fit_bpm,
        segments: Some(segs),
    })
}

impl TempoMap {
    /// Fits a steady phase signal to the map's span-grid votes (ADR-0054,
    /// amended 2027-01-01 with the corpus-validated retry mechanisms,
    /// 2027-01-02 by ADR-0057 with the sub-floor rescue pass, by ADR-0056
    /// with per-candidate votes, and 2027-01-02 with the O7 gate semantics):
    /// one vote per confident candidate grid (its grid origin), a coarse-to-fine
    /// tempo search with a log-gaussian preference, and a mode-seeking origin.
    /// The vote collection runs in two passes (ADR-0057), each per candidate
    /// (ADR-0056): the confident-vote pass first — candidates at or above
    /// `min_confidence`, the ADR-0054 collection generalized per candidate,
    /// so a map whose spans carry only their primary grid fits bit-identically
    /// to before — and, only when that pass fails, a rescue pass that also
    /// admits sub-floor candidates at down-weighted weight (see `fit_votes`).
    /// Markers, hold and sync keep `min_confidence` as their admission gate
    /// on the primary grid; only the fit reasons about down-weighted
    /// evidence. On gate failure the fit retries,
    /// in order: metrical levels (`FIT_LEVEL_RATIOS`, the search center scaled
    /// by the ratio — for tracks whose spans are rated at a different metrical
    /// level than the pulse the votes explain), then the piecewise fit, then
    /// intro/outro trims (`FIT_TRIMS`, the first and last fraction of the vote
    /// range excluded — for tracks whose ends carry weak or misidentified beat
    /// reference). The gate (`FIT_MIN_COVERAGE`, the spread bound
    /// `spread_bound_beats` — the analyzer-noise-floor calibration of
    /// `FIT_MAX_SPREAD_MS` clamped by `FIT_MAX_SPREAD_BEATS`/
    /// `FIT_MIN_SPREAD_BEATS` — and the whole-track distribution check
    /// `FIT_MIN_QUARTER_COVERAGE` over the fitted vote range) is unchanged by
    /// the retries. The returned grid's primary fields are the
    /// reference at the track's beat level: direct and trim fits keep their own
    /// grid; level rescues derive the beat-level grid from the fit (user-
    /// confirmed recommendation) so the reference and the bottom ruler stay at
    /// musical density — and per the confirmed option A the grid applies to the
    /// whole track. The piecewise fit segments the votes and chains per-segment
    /// grids (ADR-0054 amendment 2027-01-02), itself gated on the chained
    /// reference's global statistics with the same thresholds (issue-1 fit-side
    /// fix); since O7 it runs before the trim retries and its whole-segment
    /// short-circuit is disabled on regionally multimodal segments (below
    /// `FIT_PIECE_BEST_SHARE_FLOOR` best-candidate share), which the span-level
    /// gates would otherwise let self-disable the piecewise path.
    /// `fit_ratio`/`fit_trim`/`fit_bpm` record how the grid was found; the gate
    /// statistics are those of the fit that produced it. Both instances compute
    /// the same deterministic fit from the same map, so their phases remain
    /// comparable. Since ADR-0056 a span votes with every candidate grid it
    /// carries, so the consensus chooses the metrical level and the consistent
    /// mode at track scale instead of following one carried per-span argmax; a
    /// span that carries only its primary grid votes exactly as before. The vote
    /// floor applies per candidate (ADR-0056 x ADR-0057): a sub-floor candidate
    /// of an otherwise confident span does not vote in the confident pass — it
    /// is rescue-pass evidence only, at down-weighted weight.
    ///
    /// O7 gate semantics (2027-01-02): a span's candidate votes are bounded —
    /// normalized to sum to its best voting candidate's raw pass weight — and
    /// the GATE statistics are span-level: a span is an inlier when ANY of its
    /// candidates lies within `FIT_TAU_BEATS` of the fitted phase, contributing
    /// its bounded weight times the best-matching candidate's relative
    /// confidence (near-tied rivals count almost fully, weak rivals and
    /// no-match spans count less). Mode-seeking and the tempo search stay
    /// vote-level over all candidates. This repairs the ADR-0056 regressions
    /// where one full-weight vote per candidate inflated the coverage
    /// denominator and split the numerator between near-tied rival modes.
    /// Maps whose spans carry only their primary grid fit bit-identically to
    /// before O7.
    pub fn fit_phase_signal(&self, rate: u32, min_confidence: f32) -> Option<FittedGrid> {
        if rate == 0 {
            return None;
        }
        // ADR-0057: the confident-vote pass first — the ADR-0054 collection
        // generalized per candidate (ADR-0056), so a map without candidates
        // fits bit-identically to before.
        let confident = self.fit_votes(rate, min_confidence, false);
        if let Some(fit) = fit_with_votes(&confident, rate) {
            return Some(fit);
        }
        // Rescue pass (ADR-0057): only when the confident votes fail, the same
        // retry chain runs again on the expanded vote set — confident
        // candidates at full weight plus sub-floor candidates at down-weighted
        // weight (per candidate, ADR-0056), so the weighted gates still let
        // the confident votes dominate the consensus. A map without sub-floor
        // candidates is unaffected (the sets are identical).
        let expanded = self.fit_votes(rate, min_confidence, true);
        if expanded.len() == confident.len() {
            return None;
        }
        fit_with_votes(&expanded, rate)
    }

    /// The fit's vote collection (ADR-0054, amended by ADR-0056 with
    /// per-candidate votes, by ADR-0057 with the sub-floor rescue pass, and by
    /// the O7 gate semantics with bounded per-span weights). Each candidate
    /// grid of each span is one vote evidence and the floor applies per
    /// candidate. With `admit_sub_floor` false, only candidates whose grid
    /// confidence and whose span's tempo confidence both reach
    /// `min_confidence` vote, at full raw weight
    /// (`span.confidence * grid.confidence`) — the ADR-0054 collection
    /// generalized per candidate, which markers, hold and sync keep as their
    /// admission gate on the primary grid. With it true, sub-floor candidates
    /// also vote when their grid confidence is strictly above hard zero, at
    /// down-weighted raw weight: the full weight scaled by
    /// `grid.confidence / min_confidence` — linear in the grid confidence
    /// below the floor, continuous at the floor, vanishing at hard zero.
    /// Hard-zero grids (phase-score contrast at or below the analyzer's
    /// floor, ADR-0034) carry no phase evidence and never vote, at any floor.
    ///
    /// O7 bounding, per pass: the span's voting candidates are normalized to
    /// sum to the raw pass weight of the best (first) voting candidate — the
    /// span's bounded total — instead of each carrying its full raw weight.
    /// The bounded total carries the ADR-0057 down-weighting (a span whose best
    /// voting candidate is sub-floor bounds at that candidate's down-weighted
    /// weight), and each candidate's `rel_conf` is its raw pass weight relative
    /// to the best voting candidate's, so the rescue curve composes
    /// multiplicatively with the match-strength weighting: a sub-floor
    /// candidate's gate contribution never exceeds its down-weighted raw
    /// weight. A single voting candidate keeps its exact raw weight, so maps
    /// without candidate sets vote bit-identically to before.
    ///
    /// Open observation (ADR-0057, recorded, not fixed): the full weight
    /// double-counts salience — a candidate's confidence is
    /// `span.confidence * grid confidence` (sb-analyzer-tempo) and
    /// `span.confidence` is the window salience, so the weight is
    /// salience^2 * grid confidence. The sub-floor curve multiplies by
    /// `grid.confidence / min_confidence`, compounding the square for
    /// sub-floor votes; whether the square is intended deserves its own
    /// decision.
    fn fit_votes(&self, rate: u32, min_confidence: f32, admit_sub_floor: bool) -> Vec<FitVote> {
        let mut votes: Vec<FitVote> = Vec::new();
        for (span_index, span) in self.spans.iter().enumerate() {
            let period = span.period_frames(rate);
            let usable =
                span.bpm.is_finite() && span.bpm > 0.0 && period.is_finite() && period > 0.0;
            if !usable {
                continue;
            }
            // The voting candidates' raw pass weights, in candidate order
            // (frame, raw weight).
            let mut raw: Vec<(f64, f64)> = Vec::new();
            for grid in span.candidate_grids() {
                let frame = span.start as f64 + f64::from(grid.offset);
                // Confident vote (the ADR-0054 gate, applied per candidate
                // since ADR-0056): the span's tempo confidence and this
                // candidate grid's confidence both reach the floor.
                if span.confidence >= min_confidence && grid.confidence >= min_confidence {
                    raw.push((frame, f64::from(span.confidence * grid.confidence)));
                    continue;
                }
                if !admit_sub_floor {
                    continue;
                }
                // Rescue vote (ADR-0057, per candidate): the grid confidence
                // strictly positive (hard-zero grids never vote) and strictly
                // below the floor; NaN confidences fail both comparisons, and
                // a floor at or below zero leaves no sub-floor band (no
                // division by zero).
                if !(grid.confidence > 0.0 && grid.confidence < min_confidence) {
                    continue;
                }
                // NaN tempo confidence fails the comparison, as before.
                if span.confidence <= 0.0 || span.confidence.is_nan() {
                    continue;
                }
                let down_weight = f64::from(grid.confidence) / f64::from(min_confidence);
                raw.push((
                    frame,
                    f64::from(span.confidence * grid.confidence) * down_weight,
                ));
            }
            // O7 bounded weights: the span's candidate votes are normalized to
            // sum to the raw pass weight of its best (first) voting candidate
            // instead of each carrying its full weight, which inflated the gate
            // denominator and split the numerator between near-tied rivals.
            // Candidate confidence is monotonic in the phase score
            // (sb-analyzer-tempo), so the first voting candidate carries the
            // largest raw weight and every rel_conf lies in (0, 1]. A span
            // whose voting candidates carry no positive evidence (hard-zero
            // grids at a zero floor) never votes.
            let Some(&(_, best_raw)) = raw.first() else {
                continue;
            };
            let total_raw: f64 = raw.iter().map(|(_, w)| w).sum();
            if !(best_raw > 0.0 && total_raw > 0.0) {
                continue;
            }
            // A single voting candidate keeps its exact raw weight
            // (best_raw / total_raw == 1.0 exactly), so maps without candidate
            // sets vote bit-identically to before.
            let scale = best_raw / total_raw;
            for (i, (frame, w)) in raw.into_iter().enumerate() {
                votes.push(FitVote {
                    frame,
                    weight: w * scale,
                    bpm: f64::from(span.bpm),
                    span: span_index,
                    span_weight: best_raw,
                    rel_conf: w / best_raw,
                    best: i == 0,
                });
            }
        }
        votes
    }
}

/// The fit's retry chain over a collected vote set (ADR-0054): the vote cap,
/// the direct fit, the metrical-level retries, the intro/outro trims and the
/// piecewise fit, in order. Extracted from `TempoMap::fit_phase_signal` so the
/// ADR-0057 rescue pass re-runs the identical chain on the expanded vote set.
fn fit_with_votes(votes: &[FitVote], rate: u32) -> Option<FittedGrid> {
    if votes.is_empty() {
        return None;
    }
    let votes = subsample_spans(votes);
    let bpm_beat = median_bpm(&votes);

    // 1. Direct fit at the track's own tempo.
    if let Some(raw) = fit_at(&votes, bpm_beat, rate, true) {
        return Some(FittedGrid::from_raw(raw, 1.0, 0.0));
    }
    // 2. Metrical levels.
    for ratio in FIT_LEVEL_RATIOS {
        if let Some(raw) = fit_at(&votes, bpm_beat * ratio, rate, true) {
            let (period, origin, bpm) = beat_level_reference(bpm_beat, &votes, rate);
            return Some(FittedGrid {
                period_frames: period,
                origin_frame: origin,
                bpm,
                coverage: raw.coverage,
                spread_beats: raw.spread_beats,
                min_quarter_coverage: raw.min_quarter_coverage,
                fit_ratio: ratio,
                fit_trim: 0.0,
                fit_bpm: raw.bpm,
                segments: None,
            });
        }
    }
    // 3. Piecewise: steady grid per segment, chained phase across boundaries.
    // O7 piecewise protection: the piecewise attempt runs BEFORE the trim
    // retries — under span-level gates the trims preempted the piecewise path
    // (a global trim fit passes on the surviving middle region while the
    // piecewise segmentation, which can follow regional phase structure, never
    // ran).
    if let Some(grid) = fit_piecewise(&votes, rate) {
        return Some(grid);
    }
    // 4. Intro/outro trims.
    let fmin = votes.iter().map(|v| v.frame).fold(f64::INFINITY, f64::min);
    let fmax = votes
        .iter()
        .map(|v| v.frame)
        .fold(f64::NEG_INFINITY, f64::max);
    let range = fmax - fmin;
    for trim in FIT_TRIMS {
        let lo = fmin + trim * range;
        let hi = fmax - trim * range;
        if hi <= lo {
            break;
        }
        let sub: Vec<FitVote> = votes
            .iter()
            .filter(|v| v.frame >= lo && v.frame <= hi)
            .copied()
            .collect();
        if sub.is_empty() {
            continue;
        }
        let center = median_bpm(&sub);
        if let Some(raw) = fit_at(&sub, center, rate, true) {
            return Some(FittedGrid::from_raw(raw, 1.0, trim));
        }
    }
    None
}

/// The fit's vote cap, span-aware (O7): larger maps are deterministically
/// subsampled by striding over SPANS — every stride-th span keeps all of its
/// candidates' votes — instead of over individual votes, because the span-level
/// gate statistics reason about whole spans (dropping some candidates of a span
/// would corrupt its bounded weight and match strength). The stride starts at
/// the vote-level stride and grows until the kept votes fit `FIT_VOTE_CAP`; the
/// kept votes keep their original order. Maps under the cap, and single-
/// candidate maps (one vote per span, where span-striding is vote-striding),
/// are unaffected.
fn subsample_spans(votes: &[FitVote]) -> Vec<FitVote> {
    if votes.len() <= FIT_VOTE_CAP {
        return votes.to_vec();
    }
    // Group vote indices by span, in first-seen order.
    let mut index: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, v) in votes.iter().enumerate() {
        let g = *index.entry(v.span).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
    }
    let mut stride = votes.len().div_ceil(FIT_VOTE_CAP).max(1);
    loop {
        let mut kept: Vec<usize> = Vec::new();
        for (g, group) in groups.iter().enumerate() {
            if g % stride == 0 {
                kept.extend(group.iter().copied());
            }
        }
        if kept.len() <= FIT_VOTE_CAP || stride >= groups.len() {
            kept.sort_unstable();
            return kept.into_iter().map(|i| votes[i]).collect();
        }
        stride += 1;
    }
}

/// One region of the continuous sync phase reference (ADR-0053): `start..end` source
/// frames governed by `origin`/`period`, with `chain` the accumulated beat offset that
/// keeps the phase continuous across region boundaries.
#[derive(Copy, Clone, Debug)]
struct SyncRegion {
    start: u64,
    end: u64,
    origin: f64,
    period: f64,
    chain: f64,
    bpm: f32,
}

/// Emits the beats of `span`'s grid inside `start..end` at `rate`, shifted by `phase_shift`
/// beats, reporting the span with each beat. Indices are absolute grid indices from the span's
/// grid origin and can be negative when the grid is shifted or extended backward; they stay
/// stable while the view scrolls.
fn emit_grid(
    span: &TempoSpan,
    start: u64,
    end: u64,
    rate: u32,
    phase_shift: f64,
    f: &mut impl FnMut(&TempoSpan, Beat),
) {
    let Some(beat) = span.beat else { return };
    let period = span.period_frames(rate);
    let origin = span.start as f64 + f64::from(beat.offset) + phase_shift * period;
    let mut k = ((start as f64 - origin) / period).ceil() as i64;
    loop {
        let frame = origin + k as f64 * period;
        if frame >= end as f64 {
            break;
        }
        if frame >= start as f64 {
            f(
                span,
                Beat {
                    frame: frame.round() as u64,
                    index: k,
                },
            );
        }
        k += 1;
    }
}

impl TempoSpan {
    /// The beat period in source frames at `rate`.
    pub fn period_frames(&self, rate: u32) -> f64 {
        60.0 * f64::from(rate) / f64::from(self.bpm)
    }

    /// The grids this span votes with in the fitted phase signal (ADR-0056): the candidate set
    /// when the provider emitted one, otherwise the primary grid alone.
    pub fn candidate_grids(&self) -> &[BeatPhase] {
        if self.candidates.is_empty() {
            self.beat.as_slice()
        } else {
            &self.candidates
        }
    }

    /// The span's beat grid when it contributes markers at `min_confidence`: tempo and grid
    /// confidences both reach the floor and the period is usable. This is the filter
    /// `TempoMap::beats` applies, shared with the frontend's marker spacing (ADR-0034). The grid
    /// is the primary one — the best-scoring candidate (ADR-0056).
    pub fn beat_grid(&self, min_confidence: f32, rate: u32) -> Option<BeatPhase> {
        let beat = self.beat?;
        (self.confidence >= min_confidence
            && beat.confidence >= min_confidence
            && self.bpm.is_finite()
            && self.bpm > 0.0
            && {
                let period = self.period_frames(rate);
                period.is_finite() && period > 0.0
            })
        .then_some(beat)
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
            candidates: Vec::new(),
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

    #[test]
    fn offbeat_shift_moves_every_grid_by_half_a_beat() {
        // 120 BPM at 48 kHz is a 24_000-frame beat.
        let map = TempoMap {
            spans: vec![gridded(0, 120.0, 0.0, 1.0)],
        };
        let frames = |shift: f64| {
            let mut out = Vec::new();
            map.for_each_beat(0..100_000, 48_000, 0.1, shift, |_, beat| {
                out.push((beat.frame, beat.index))
            });
            out
        };
        let plain = frames(0.0);
        assert_eq!(
            plain.iter().map(|(f, _)| *f).collect::<Vec<_>>(),
            [0, 24_000, 48_000, 72_000, 96_000]
        );
        let shifted = frames(0.5);
        assert_eq!(
            shifted.iter().map(|(f, _)| *f).collect::<Vec<_>>(),
            [12_000, 36_000, 60_000, 84_000],
            "every beat moves half a period: {shifted:?}"
        );
        assert_eq!(
            shifted.iter().map(|(_, i)| *i).collect::<Vec<_>>(),
            [0, 1, 2, 3],
            "indices stay absolute grid indices"
        );
    }

    #[test]
    fn offbeat_shift_can_push_indices_negative() {
        // A grid whose first beat sits late in the span, shifted half a beat: the beat before
        // the origin lands inside the range with a negative absolute index.
        let late = gridded(0, 120.0, 19_200.0, 1.0); // offset 0.8 of the 24_000-frame period
        let map = TempoMap { spans: vec![late] };
        let mut out = Vec::new();
        map.for_each_beat(0..100_000, 48_000, 0.1, 0.5, |_, beat| {
            out.push((beat.frame, beat.index))
        });
        assert_eq!(
            out,
            [(7_200, -1), (31_200, 0), (55_200, 1), (79_200, 2)],
            "absolute indices go negative: {out:?}"
        );
    }

    #[test]
    fn beat_grid_gates_on_both_confidences_and_a_usable_period() {
        let rate = 48_000;
        assert!(gridded(0, 120.0, 0.0, 1.0).beat_grid(0.1, rate).is_some());
        let mut weak_tempo = gridded(0, 120.0, 0.0, 1.0);
        weak_tempo.confidence = 0.05;
        assert_eq!(weak_tempo.beat_grid(0.1, rate), None);
        let weak_grid = gridded(0, 120.0, 0.0, 0.05);
        assert_eq!(weak_grid.beat_grid(0.1, rate), None);
        assert_eq!(span(0, 120.0).beat_grid(0.1, rate), None, "no grid");
        for bpm in [0.0, -120.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                gridded(0, bpm, 0.0, 1.0).beat_grid(0.1, rate),
                None,
                "bpm {bpm}"
            );
        }
    }
}

#[cfg(test)]
mod sync_phase_tests {
    use super::*;
    fn grid(shift: f64) -> SyncGrid {
        SyncGrid {
            rate: 48_000,
            min_confidence: 0.1,
            phase_shift: shift,
        }
    }

    fn span(start: u64, bpm: f32, offset: f32) -> TempoSpan {
        TempoSpan {
            start,
            bpm,
            confidence: 1.0,
            beat: Some(BeatPhase {
                offset,
                confidence: 1.0,
            }),
            candidates: Vec::new(),
        }
    }

    fn make_map(spans: Vec<TempoSpan>) -> TempoMap {
        TempoMap { spans }
    }

    #[test]
    fn sync_phase_is_continuous_across_a_discontinuous_boundary() {
        // Span 0: origin 0, period 24000 (120 BPM at 48 kHz). Span 1 starts at 24000
        // with origin 36000: the raw per-span phase jumps from ~1.0 to 0.5 there.
        let map = make_map(vec![span(0, 120.0, 0.0), span(24000, 120.0, 12000.0)]);
        let (before, _) = map.sync_phase(23999, grid(0.0)).unwrap();
        let (at, _) = map.sync_phase(24000, grid(0.0)).unwrap();
        let (after, _) = map.sync_phase(24001, grid(0.0)).unwrap();
        assert!(before > 0.99, "before: {before}");
        assert!(at < 0.01 || at > 0.99, "at: {at}");
        assert!(after < 0.01, "after: {after}");
        // The raw per-span formula would jump to 0.5 at the boundary.
        let raw = (24000f64 - 36000.0).rem_euclid(24000.0) / 24000.0;
        assert!((raw - 0.5).abs() < 1e-9);
    }

    #[test]
    fn sync_phase_tracks_the_local_tempo() {
        // Second span at 60 BPM: the phase advances half as fast there.
        let map = make_map(vec![span(0, 120.0, 0.0), span(24000, 60.0, 0.0)]);
        let (p0, b0) = map.sync_phase(12000, grid(0.0)).unwrap();
        let (p1, b1) = map.sync_phase(24000 + 12000, grid(0.0)).unwrap();
        assert_eq!(b0, 120.0);
        assert_eq!(b1, 60.0);
        // 12000 frames into the 60 BPM span (period 48000) is a quarter beat, chained
        // continuously from the boundary phase.
        let (boundary, _) = map.sync_phase(24000, grid(0.0)).unwrap();
        let expected = (boundary + 0.25).rem_euclid(1.0);
        assert!((p1 - expected).abs() < 1e-5, "{p1} vs {expected}");
        assert!((p0 - 0.5).abs() < 1e-5, "{p0}");
    }

    #[test]
    fn sync_phase_extends_confident_grids_across_unconfident_spans() {
        let mut weak = span(24000, 120.0, 0.0);
        weak.confidence = 0.0;
        let map = make_map(vec![span(0, 120.0, 0.0), weak, span(48000, 120.0, 0.0)]);
        // Inside the weak span the first grid still governs, continuously.
        let (p, b) = map.sync_phase(36000, grid(0.0)).unwrap();
        assert_eq!(b, 120.0);
        assert!((p - 0.5).abs() < 1e-5, "{p}");
        // Before the first confident span there is no reference.
        let map = make_map(vec![
            {
                let mut s = span(0, 120.0, 0.0);
                s.confidence = 0.0;
                s
            },
            span(24000, 120.0, 0.0),
        ]);
        assert!(map.sync_phase(100, grid(0.0)).is_none());
        assert!(map.sync_phase(24000, grid(0.0)).is_some());
    }

    #[test]
    fn frame_at_sync_phase_round_trips_and_picks_the_nearest() {
        let map = make_map(vec![span(0, 120.0, 0.0), span(24000, 120.0, 12000.0)]);
        for target in [0.0, 0.25, 0.5, 0.75, 0.9] {
            let f = map
                .frame_at_sync_phase(target, 30000, grid(0.0), 96000, None)
                .unwrap();
            let (phase, _) = map.sync_phase(f, grid(0.0)).unwrap();
            let d = (phase - target + 0.5).rem_euclid(1.0) - 0.5;
            assert!(d.abs() < 0.001, "target {target}: frame {f} phase {phase}");
        }
        // Nearest to `near`, clamped to the file.
        let f = map
            .frame_at_sync_phase(0.25, 100, grid(0.0), 30000, None)
            .unwrap();
        assert!(f <= 30000, "clamped: {f}");
        let (phase, _) = map.sync_phase(f, grid(0.0)).unwrap();
        assert!((phase - 0.25).abs() < 0.001, "{phase}");
        // No grid at all: None.
        let empty = make_map(vec![]);
        assert!(
            empty
                .frame_at_sync_phase(0.5, 0, grid(0.0), 1000, None)
                .is_none()
        );
        assert!(empty.sync_phase(0, grid(0.0)).is_none());
    }
}

#[cfg(test)]
mod sync_bounds_tests {
    use super::*;
    use crate::timeline::Frame;
    fn grid(shift: f64) -> SyncGrid {
        SyncGrid {
            rate: 48_000,
            min_confidence: 0.1,
            phase_shift: shift,
        }
    }

    fn span(start: u64, bpm: f32, offset: f32) -> TempoSpan {
        TempoSpan {
            start,
            bpm,
            confidence: 1.0,
            beat: Some(BeatPhase {
                offset,
                confidence: 1.0,
            }),
            candidates: Vec::new(),
        }
    }

    /// Regression: a resume while looping must not seek outside the loop region — the
    /// old unbounded search escaped the loop and playback ran to the file end.
    #[test]
    fn frame_at_sync_phase_stays_inside_bounds() {
        // One continuous grid: origin 0, period 24000 (120 BPM at 48 kHz).
        let map = TempoMap {
            spans: vec![span(0, 120.0, 0.0)],
        };
        let bounds = Region::new(Frame(24000), Frame(48000)).unwrap();
        // Target phase 0.5 has matches at 12000, 36000, 60000…; near 47000 the nearest
        // in-bounds match is 36000 (60000 lies outside the bounds).
        let f = map
            .frame_at_sync_phase(0.5, 47000, grid(0.0), 96000, Some(bounds))
            .unwrap();
        assert!((24000..48000).contains(&f), "inside bounds: {f}");
        let (phase, _) = map.sync_phase(f, grid(0.0)).unwrap();
        assert!((phase - 0.5).abs() < 0.001, "phase {phase}");
        // A target whose only nearby matches lie outside the bounds yields none inside.
        let narrow = Region::new(Frame(1000), Frame(2000)).unwrap();
        assert!(
            map.frame_at_sync_phase(0.5, 1500, grid(0.0), 96000, Some(narrow))
                .is_none(),
            "no phase-0.5 frame inside a 1000-frame window"
        );
        // Unbounded, the nearest match to 55000 is 60000 (outside the loop); bounded,
        // the search must stay inside and pick 36000.
        let f = map
            .frame_at_sync_phase(0.5, 55000, grid(0.0), 96000, None)
            .unwrap();
        assert_eq!(f, 60000, "unbounded nearest to 55000");
        let f = map
            .frame_at_sync_phase(0.5, 55000, grid(0.0), 96000, Some(bounds))
            .unwrap();
        assert_eq!(f, 36000, "bounded nearest to 55000 stays inside");
    }
}

#[cfg(test)]
mod sync_shift_tests {
    use super::*;
    fn grid(shift: f64) -> SyncGrid {
        SyncGrid {
            rate: 48_000,
            min_confidence: 0.1,
            phase_shift: shift,
        }
    }

    fn span(start: u64, bpm: f32, offset: f32) -> TempoSpan {
        TempoSpan {
            start,
            bpm,
            confidence: 1.0,
            beat: Some(BeatPhase {
                offset,
                confidence: 1.0,
            }),
            candidates: Vec::new(),
        }
    }

    /// The offbeat toggle must shift the sync phase like it shifts the displayed
    /// markers, without breaking continuity or the align round-trip.
    #[test]
    fn sync_phase_respects_the_offbeat_shift() {
        let map = TempoMap {
            spans: vec![span(0, 120.0, 0.0), span(24000, 120.0, 12000.0)],
        };
        let (plain, _) = map.sync_phase(6000, grid(0.0)).unwrap();
        let (shifted, _) = map.sync_phase(6000, grid(0.5)).unwrap();
        let diff = (shifted - plain).rem_euclid(1.0);
        assert!(
            (diff - 0.5).abs() < 1e-5,
            "shift moves phase by half a beat: {plain} -> {shifted}"
        );

        // Continuity across the discontinuous boundary is preserved with the shift.
        let (before, _) = map.sync_phase(23999, grid(0.5)).unwrap();
        let (at, _) = map.sync_phase(24000, grid(0.5)).unwrap();
        let step = (at - before + 0.5).rem_euclid(1.0) - 0.5;
        assert!(step.abs() < 0.001, "shifted boundary step {step}");

        // Align round-trip on the shifted reference.
        let f = map
            .frame_at_sync_phase(0.25, 30000, grid(0.5), 96000, None)
            .unwrap();
        let (phase, _) = map.sync_phase(f, grid(0.5)).unwrap();
        assert!((phase - 0.25).abs() < 0.001, "shifted align phase {phase}");
    }
}

#[cfg(test)]
mod fit_tests {
    use super::*;
    use crate::timeline::Frame;

    /// A span whose grid's first beat lies `offset` frames after its start.
    fn span(start: u64, bpm: f32, offset: f32) -> TempoSpan {
        TempoSpan {
            start,
            bpm,
            confidence: 1.0,
            beat: Some(BeatPhase {
                offset,
                confidence: 1.0,
            }),
            candidates: Vec::new(),
        }
    }

    /// A steady map: every span's grid sits on one global grid of period 24000
    /// (120 BPM at 48 kHz) with origin 6000, so each span's first beat is at
    /// start + 6000.
    fn steady_map() -> TempoMap {
        TempoMap {
            spans: vec![
                span(0, 120.0, 6000.0),
                span(48000, 120.0, 6000.0),
                span(96000, 120.0, 6000.0),
                span(144000, 120.0, 6000.0),
            ],
        }
    }

    #[test]
    fn fit_finds_the_consensus_grid_on_a_steady_map() {
        let fit = steady_map().fit_phase_signal(48_000, 0.1).unwrap();
        assert!(fit.segments.is_none(), "direct fit stays a single grid");
        assert!((fit.bpm - 120.0).abs() < 0.01, "bpm {}", fit.bpm);
        assert!(fit.coverage > 0.99, "coverage {}", fit.coverage);
        assert!(fit.spread_beats < 0.001, "spread {}", fit.spread_beats);
        assert!(
            fit.min_quarter_coverage > 0.99,
            "min quarter {}",
            fit.min_quarter_coverage
        );
        // The fitted phase is 0 at the consensus origin and advances one beat per
        // period.
        let d = (f64::from(fit.phase_at(6000, 0.0)) + 0.5).rem_euclid(1.0) - 0.5;
        assert!(d.abs() < 0.02, "origin phase {d}");
        let half = fit.phase_at(6000 + 12000, 0.0);
        assert!((half - 0.5).abs() < 0.02, "half-beat phase {half}");
    }

    #[test]
    fn fit_gate_rejects_a_split_consensus() {
        // Half the spans sit 0.3 beats off the other half's grid: the direct fit
        // covers only 50% of the votes, and every metrical level that folds the
        // two clusters together (a 0.3-beat offset appears at level M as
        // 0.3*M mod 1) does so loosely — beyond the spread ceiling
        // (`FIT_MAX_SPREAD_BEATS`) — so the gate rejects the fit.
        let map = TempoMap {
            spans: vec![
                span(0, 120.0, 6000.0),
                span(48000, 120.0, 6000.0 + 0.3 * 24000.0),
                span(96000, 120.0, 6000.0),
                span(144000, 120.0, 6000.0 + 0.3 * 24000.0),
            ],
        };
        assert!(map.fit_phase_signal(48_000, 0.1).is_none());
    }

    #[test]
    fn fit_ignores_spans_below_the_confidence_floor() {
        let mut map = steady_map();
        // A wild outlier span below the floor must not drag the consensus.
        map.spans.push(TempoSpan {
            start: 192000,
            bpm: 120.0,
            confidence: 0.05,
            beat: Some(BeatPhase {
                offset: 12000.0,
                confidence: 0.05,
            }),
            candidates: Vec::new(),
        });
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert!(fit.coverage > 0.99, "coverage {}", fit.coverage);
        // A higher floor still admits the steady spans and excludes the outlier.
        let strict = map.fit_phase_signal(48_000, 0.5).unwrap();
        assert!(
            strict.coverage > 0.99,
            "strict coverage {}",
            strict.coverage
        );
    }

    /// Deterministic ~1-detection-sample scatter at 48 kHz (512 * 48000 / 44100 =
    /// 557 frames): real analyzer votes carry this scatter, and it is what
    /// keeps exact few-vote maps from folding degenerately at high metrical
    /// levels (a beat-level offset D appears at level M as D*M mod 1).
    const JITTER: [f32; 8] = [557.0, -557.0, 278.0, -278.0, 400.0, -400.0, 150.0, -150.0];

    fn jitter(i: usize) -> f32 {
        JITTER[i % 8]
    }

    #[test]
    fn fit_trim_retry_rescues_an_outro_disagreement() {
        // Six spans agree on the global grid; the outro spans run at a
        // different tempo (132 BPM) on their own grid, so no metrical ratio
        // merges them and the direct fit fails the distribution check (the
        // final quarter has no agreeing votes). Trimming 5% at each end drops
        // the outro, leaving a passing consensus — the trim retry rescues the
        // track (ADR-0054 amendment). Votes carry the analyzer's ~1-sample
        // scatter (see JITTER).
        let mut spans: Vec<TempoSpan> = (0..6)
            .map(|i| span(i * 24000, 120.0, 6000.0 + jitter(i as usize)))
            .collect();
        let mut frame = 144000u64;
        for i in 6..8 {
            spans.push(span(frame, 132.0, 6000.0 + jitter(i as usize)));
            frame += (60.0 * 48000.0 / 132.0) as u64;
        }
        let map = TempoMap { spans };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert_eq!(fit.fit_ratio, 1.0, "rescued by trim, not a level");
        assert_eq!(fit.fit_trim, 0.05, "first passing trim");
        assert!(
            (fit.period_frames - 24000.0).abs() < 1.0,
            "period {}",
            fit.period_frames
        );
        assert!((fit.bpm - 120.0).abs() < 0.01, "bpm {}", fit.bpm);
    }

    #[test]
    fn fit_gate_rejects_a_middle_disagreement() {
        // Five spans agree on the global grid, three in the MIDDLE sit 0.3 beats
        // off: aggregate coverage 0.625 passes, but a middle quarter has no
        // agreeing votes. No metrical level merges a 0.3-beat offset, and no end
        // trim can remove a middle section — every retry fails.
        let mut spans: Vec<TempoSpan> = (0..8).map(|i| span(i * 24000, 120.0, 6000.0)).collect();
        for (i, sp) in spans.iter_mut().enumerate().skip(3).take(3) {
            *sp = span(i as u64 * 24000, 120.0, 6000.0 + 0.3 * 24000.0);
        }
        let map = TempoMap { spans };
        assert!(map.fit_phase_signal(48_000, 0.1).is_none());
    }

    #[test]
    fn fit_level_retry_rescues_a_half_time_rated_map() {
        // Spans rated 120 BPM whose grid origins sit on a 240 BPM pulse (every
        // 12000 frames): the direct fit at 120 sees alternating phases (coverage
        // 0.5) and fails; the M=2 retry fits the pulse perfectly and the
        // reference is derived back at the track's beat level (120 BPM).
        let map = TempoMap {
            spans: (0..8).map(|i| span(i * 12000, 120.0, 0.0)).collect(),
        };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert_eq!(fit.fit_ratio, 2.0, "rescued at double time");
        assert_eq!(fit.fit_trim, 0.0);
        assert!(
            (fit.fit_bpm - 240.0).abs() < 0.01,
            "fit-level bpm {}",
            fit.fit_bpm
        );
        assert!((fit.bpm - 120.0).abs() < 1e-9, "reference bpm {}", fit.bpm);
        assert!(
            (fit.period_frames - 24000.0).abs() < 1e-6,
            "reference period {}",
            fit.period_frames
        );
        assert!(fit.origin_frame.abs() < 1e-6, "origin {}", fit.origin_frame);
        let half = fit.phase_at(12000, 0.0);
        assert!((half - 0.5).abs() < 1e-6, "half-beat phase {half}");
    }

    #[test]
    fn fit_level_retry_rescues_a_subdivision_snap_map() {
        // Spans rated 120 BPM whose grid origins sit on a 1/6-beat subdivision
        // grid (every 4000 frames = 1/6 of the 24000-frame beat): the direct fit
        // and the coarser ratios see the votes spread across six phases, but the
        // M=6 retry fits the subdivision grid perfectly and the reference is
        // derived back at the beat level (ADR-0054 amendment 2027-01-02).
        let map = TempoMap {
            spans: (0..12).map(|i| span(i * 4000, 120.0, 0.0)).collect(),
        };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert_eq!(fit.fit_ratio, 6.0, "rescued at the 1/6-beat subdivision");
        assert_eq!(fit.fit_trim, 0.0);
        assert!((fit.bpm - 120.0).abs() < 1e-9, "reference bpm {}", fit.bpm);
        assert!(
            (fit.period_frames - 24000.0).abs() < 1e-6,
            "reference period {}",
            fit.period_frames
        );
        assert!(fit.origin_frame.abs() < 1e-6, "origin {}", fit.origin_frame);
        assert!(fit.coverage > 0.99, "fit-level coverage {}", fit.coverage);
    }

    /// A span carrying two rival grids (ADR-0056): the primary (the window's own best) and a
    /// rival, as (offset, confidence) pairs.
    fn rival_span(start: u64, bpm: f32, primary: (f32, f32), rival: (f32, f32)) -> TempoSpan {
        let candidates = vec![
            BeatPhase {
                offset: primary.0,
                confidence: primary.1,
            },
            BeatPhase {
                offset: rival.0,
                confidence: rival.1,
            },
        ];
        TempoSpan {
            start,
            bpm,
            confidence: 1.0,
            beat: candidates.first().copied(),
            candidates,
        }
    }

    #[test]
    fn fit_consensus_chooses_the_dominant_mode_among_flipping_rivals() {
        // The Dance And Play mechanism (ADR-0056): each window's own best flips between the
        // on-beat and the off-beat phase, but the on-beat mode is globally dominant. Voting
        // with one carried argmax per span splits the votes 50/50 and no direct fit passes;
        // voting with both candidates lets the consensus choose the on-beat mode at track
        // scale. 120 BPM at 48 kHz: period 24000, on-beat origin 6000, off-beat 18000.
        let map = TempoMap {
            spans: (0..8)
                .map(|i| {
                    if i % 2 == 0 {
                        // This window's own best is on-beat; the off-beat rival is weak here.
                        rival_span(i * 48000, 120.0, (6000.0, 1.0), (18000.0, 0.2))
                    } else {
                        // This window's own best flipped off-beat; the on-beat rival is strong.
                        rival_span(i * 48000, 120.0, (18000.0, 1.0), (6000.0, 0.95))
                    }
                })
                .collect(),
        };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert_eq!(fit.fit_ratio, 1.0, "a direct fit at the track's own tempo");
        assert!(
            fit.segments.is_none(),
            "one global grid: {:?}",
            fit.segments
        );
        assert!((fit.bpm - 120.0).abs() < 0.01, "bpm {}", fit.bpm);
        // O7 span-level coverage: every span carries a candidate on the on-beat
        // grid, so every span is an inlier — the even spans contribute their
        // full bounded weight (primary on-beat, relative confidence 1.0) and
        // the odd spans contribute their on-beat rival's relative confidence
        // (0.95): (4 + 4*0.95)/8 ~ 0.975. The pre-O7 vote-level gate read the
        // on-beat share of the vote weight instead (~0.66) and nearly failed
        // here; the span-level gate measures that every span is explained.
        let expected = (4.0 + 4.0 * f64::from(0.95f32)) / 8.0;
        assert!(
            (fit.coverage - expected).abs() < 1e-6,
            "coverage {} vs span-level expectation {expected}",
            fit.coverage
        );
        // The consensus origin is the on-beat grid even though half the primaries are
        // off-beat.
        let d = (f64::from(fit.phase_at(6000, 0.0)) + 0.5).rem_euclid(1.0) - 0.5;
        assert!(d.abs() < 0.02, "origin phase {d}");
        let off = fit.phase_at(18000, 0.0);
        assert!((off - 0.5).abs() < 0.02, "off-beat phase {off}");
        // The same map with only the primaries (the old single carried argmax) splits the
        // votes 50/50: no direct fit passes, and the level retry can only fold the two modes
        // together at the half-period level, leaving the beat-level mode an arbitrary
        // tie-break instead of a measured majority.
        let primaries_only = TempoMap {
            spans: map
                .spans
                .iter()
                .map(|s| TempoSpan {
                    candidates: Vec::new(),
                    ..s.clone()
                })
                .collect(),
        };
        let old = primaries_only.fit_phase_signal(48_000, 0.1).unwrap();
        assert_ne!(old.fit_ratio, 1.0, "no direct fit on primaries alone");
    }

    #[test]
    fn fit_level_retry_finds_the_steady_grid_among_tatum_candidates() {
        // Finding 1b (ADR-0056): onset energy at the tatum makes each window's own best land
        // on a different sixth of a beat. With all six positions emitted as candidates, the
        // fit returns one steady beat-level grid. 120 BPM at 48 kHz: beat period 24000,
        // tatum 4000; spans every 48000 (two beats), aligned to the tatum lattice, each
        // carrying all six positions with a rotating primary.
        //
        // O7 semantics: under the span-level gate every span is an inlier at the beat
        // level directly (each carries a candidate on any beat-aligned grid), so the
        // direct fit passes and no metrical-level retry is needed — pre-O7 the
        // vote-level gate failed here (the six tatum clusters split the vote weight)
        // and the M=6 retry found the grid at the subdivision level, derived back at
        // the beat level. The returned grid is steady either way; the metrical-level
        // choice now falls to the mode-seeking scan (first strict maximum), which
        // puts the origin on tatum position 0.
        let map = TempoMap {
            spans: (0..6u64)
                .map(|i| {
                    let mut candidates: Vec<BeatPhase> = (0..6)
                        .map(|j| BeatPhase {
                            offset: (j * 4000) as f32,
                            confidence: 0.9,
                        })
                        .collect();
                    candidates[i as usize].confidence = 1.0;
                    candidates.swap(0, i as usize);
                    TempoSpan {
                        start: i * 48000,
                        bpm: 120.0,
                        confidence: 1.0,
                        beat: candidates.first().copied(),
                        candidates,
                    }
                })
                .collect(),
        };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert_eq!(fit.fit_ratio, 1.0, "a direct fit at the beat level");
        assert!(
            fit.segments.is_none(),
            "one global grid: {:?}",
            fit.segments
        );
        assert!((fit.bpm - 120.0).abs() < 0.01, "reference bpm {}", fit.bpm);
        assert!(
            (fit.period_frames - 24000.0).abs() < 1.0,
            "reference period {}",
            fit.period_frames
        );
        // Span-level coverage: every span is an inlier through its position-0
        // candidate; the span whose primary sits there contributes its full
        // bounded weight (relative confidence 1.0), the other five contribute
        // their position-0 rival's relative confidence (0.9):
        // (1 + 5*0.9)/6 ~ 0.9167.
        let expected = (1.0 + 5.0 * f64::from(0.9f32)) / 6.0;
        assert!(
            (fit.coverage - expected).abs() < 1e-6,
            "coverage {} vs span-level expectation {expected}",
            fit.coverage
        );
        assert!(fit.spread_beats < 0.001, "spread {}", fit.spread_beats);
        // The mode scan's first strict maximum puts the origin on tatum
        // position 0 (modulo the period).
        let phi = fit.origin_frame / fit.period_frames;
        assert!(phase_distance(phi, 0.0).abs() < 0.01, "origin phase {phi}");
    }

    /// Two regions at the same tempo but phases 0.45 beats apart: every global
    /// retry fails (no ratio merges 0.45 within tolerance — at level M the
    /// offset appears as 0.45*M mod 1, never within the inlier window — and
    /// trims cannot isolate a middle boundary), but the piecewise fit segments
    /// at the boundary and chains both grids with continuous phase. (The
    /// offset is 0.45 rather than the original 0.31 because the recalibrated
    /// spread gate admits some high-level folds of smaller offsets; 0.45 stays
    /// outside every level's merge window.)
    #[test]
    fn fit_piecewise_rescues_a_two_region_map() {
        let mut spans: Vec<TempoSpan> = (0..8).map(|i| span(i * 24000, 120.0, 6000.0)).collect();
        // second region: same tempo, phase shifted +0.45 beats
        spans.extend((8..16).map(|i| span(i * 24000, 120.0, 6000.0 + 0.45 * 24000.0)));
        let map = TempoMap { spans };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        let segs = fit.segments.as_ref().expect("piecewise reference");
        assert_eq!(segs.len(), 2, "two regions -> two segments");
        assert_eq!(segs[0].chain, 0.0);
        assert!(
            (segs[1].chain - 0.45).abs() < 0.005,
            "chain {}",
            segs[1].chain
        );
        assert!((fit.bpm - 120.0).abs() < 0.01, "dominant bpm {}", fit.bpm);
        // phase is continuous across the boundary (208800 = first region-B vote)
        let boundary = segs[1].start_frame as u64;
        let before = fit.phase_at(boundary - 1, 0.0);
        let at = fit.phase_at(boundary, 0.0);
        let step = (f64::from(at) - f64::from(before) + 0.5).rem_euclid(1.0) - 0.5;
        assert!(step.abs() < 0.001, "phase step at boundary: {step}");
        // align lookup works inside the second segment
        let target = fit.phase_at(boundary + 24000, 0.0);
        let f = fit
            .frame_at_phase(target, boundary + 24000, 0.0, 400_000, None)
            .unwrap();
        assert!(
            (f as i64 - (boundary as i64 + 24000)).abs() <= 1,
            "align frame {f}"
        );
        // beats are emitted with monotonic chained indices across the boundary
        let mut idx = Vec::new();
        let mut frames_b = Vec::new();
        fit.for_each_beat(0..400_000, 0.0, |_, b| {
            idx.push(b.index);
            if b.frame as f64 >= segs[1].start_frame {
                frames_b.push(b.frame);
            }
        });
        assert!(idx.windows(2).all(|w| w[1] > w[0]), "monotonic indices");
        // region-B beats sit on region B's own grid (origin + k * period)
        let seg_b = &segs[1];
        assert!(!frames_b.is_empty(), "beats in region B");
        for f in &frames_b {
            let k = ((*f as f64 - seg_b.origin_frame) / seg_b.period_frames).round();
            let on_grid = seg_b.origin_frame + k * seg_b.period_frames;
            assert!(
                (*f as f64 - on_grid).abs() <= 1.0,
                "beat {f} off region-B grid (nearest grid frame {on_grid})"
            );
        }
    }

    #[test]
    fn fit_piecewise_verdict_rejects_a_low_global_coverage_result() {
        // Corpus fixture: the confident spans of library track m00011 (rate
        // 44100). Every global retry fails, and the piecewise segmentation
        // returns two locally-passing segments — but the chained reference's
        // own global statistics are poor (min-quarter coverage 0.0: whole time
        // quarters hold no vote near their segment grid). Before the issue-1
        // fit-side fix the verdict was returned ungated (a reference explaining
        // no vote in some quarters); the verdict gate now rejects it.
        let map = TempoMap {
            spans: vec![
                TempoSpan {
                    start: 0,
                    bpm: 78.9003,
                    confidence: 0.6317,
                    beat: Some(BeatPhase {
                        offset: 12036.0,
                        confidence: 0.5423,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 163840,
                    bpm: 79.0984,
                    confidence: 0.4890,
                    beat: Some(BeatPhase {
                        offset: 15873.0,
                        confidence: 0.3981,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 229376,
                    bpm: 79.5072,
                    confidence: 0.3332,
                    beat: Some(BeatPhase {
                        offset: 17406.0,
                        confidence: 0.2519,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 491520,
                    bpm: 76.3725,
                    confidence: 0.2145,
                    beat: Some(BeatPhase {
                        offset: 29183.0,
                        confidence: 0.1065,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 688128,
                    bpm: 78.3026,
                    confidence: 0.1878,
                    beat: Some(BeatPhase {
                        offset: 8194.0,
                        confidence: 0.1136,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 1081344,
                    bpm: 81.3853,
                    confidence: 0.1908,
                    beat: Some(BeatPhase {
                        offset: 22530.0,
                        confidence: 0.1027,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 1540096,
                    bpm: 78.3026,
                    confidence: 0.2086,
                    beat: Some(BeatPhase {
                        offset: 17408.0,
                        confidence: 0.1071,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 1933312,
                    bpm: 78.3026,
                    confidence: 0.1673,
                    beat: Some(BeatPhase {
                        offset: 28660.0,
                        confidence: 0.1144,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 2064384,
                    bpm: 81.3853,
                    confidence: 0.2209,
                    beat: Some(BeatPhase {
                        offset: 13313.0,
                        confidence: 0.1235,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 2195456,
                    bpm: 73.1303,
                    confidence: 0.1378,
                    beat: Some(BeatPhase {
                        offset: 3242.0,
                        confidence: 0.1157,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 2850816,
                    bpm: 77.9060,
                    confidence: 0.1905,
                    beat: Some(BeatPhase {
                        offset: 3074.0,
                        confidence: 0.1157,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 3047424,
                    bpm: 81.1706,
                    confidence: 0.2184,
                    beat: Some(BeatPhase {
                        offset: 6823.0,
                        confidence: 0.1231,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 3178496,
                    bpm: 78.3026,
                    confidence: 0.1790,
                    beat: Some(BeatPhase {
                        offset: 12799.0,
                        confidence: 0.1126,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 3309568,
                    bpm: 74.8981,
                    confidence: 0.1798,
                    beat: Some(BeatPhase {
                        offset: 16893.0,
                        confidence: 0.1132,
                    }),
                    candidates: Vec::new(),
                },
                TempoSpan {
                    start: 3375104,
                    bpm: 75.2603,
                    confidence: 0.2045,
                    beat: Some(BeatPhase {
                        offset: 21678.0,
                        confidence: 0.1295,
                    }),
                    candidates: Vec::new(),
                },
            ],
        };
        assert!(map.fit_phase_signal(44_100, 0.1).is_none());
    }

    #[test]
    fn fit_spread_gate_accepts_votes_at_the_analyzer_noise_floor() {
        // A steady 120 BPM map whose votes carry ~1.5 detection samples of
        // scatter (median deviation ~0.025 beats = ~12.5 ms): above the pre-fix
        // 0.02-beat bound (which rejected it as "unsteady" on the analyzer's own
        // noise) but within the recalibrated bound — the noise floor
        // `FIT_MAX_SPREAD_MS` at this tempo, under the `FIT_MAX_SPREAD_BEATS`
        // ceiling.
        const SCATTER: [f32; 8] = [700.0, -700.0, 500.0, -500.0, 600.0, -600.0, 400.0, -400.0];
        let map = TempoMap {
            spans: (0..16)
                .map(|i| span(i * 24000, 120.0, 6000.0 + SCATTER[(i % 8) as usize]))
                .collect(),
        };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        assert_eq!(fit.fit_ratio, 1.0, "direct fit");
        assert!(
            fit.spread_beats > FIT_MIN_SPREAD_BEATS,
            "scatter {} beats exceeds the pre-fix bound, so the old gate rejected this steady map",
            fit.spread_beats
        );
        assert!(
            fit.spread_beats <= spread_bound_beats(fit.fit_bpm),
            "spread {} within the recalibrated bound {}",
            fit.spread_beats,
            spread_bound_beats(fit.fit_bpm)
        );
        assert!(
            spread_ms(fit.spread_beats, fit.period_frames, 48_000) <= FIT_MAX_SPREAD_MS,
            "spread within the analyzer noise floor"
        );
        assert!(fit.coverage > 0.99, "coverage {}", fit.coverage);
    }

    #[test]
    fn fit_spread_gate_rejects_genuinely_unsteady_votes() {
        // Votes alternate +-0.04 beats around the grid (inside the inlier
        // tolerance, so coverage is perfect) with ~1-sample scatter on top:
        // the median deviation (~19 ms at 120 BPM) exceeds the analyzer noise
        // floor at every metrical level, so no retry produces a consensus.
        let map = TempoMap {
            spans: (0..16)
                .map(|i| {
                    span(
                        i * 24000,
                        120.0,
                        6000.0
                            + if i % 2 == 0 { 0.04 } else { -0.04 } * 24000.0
                            + jitter(i as usize),
                    )
                })
                .collect(),
        };
        assert!(map.fit_phase_signal(48_000, 0.1).is_none());
    }

    #[test]
    fn fit_gate_rejects_a_single_vote() {
        // One vote cannot demonstrate whole-track coverage (zero vote range).
        let map = TempoMap {
            spans: vec![span(0, 120.0, 6000.0)],
        };
        assert!(map.fit_phase_signal(48_000, 0.1).is_none());
    }

    #[test]
    fn fitted_phase_respects_the_offbeat_shift() {
        let fit = steady_map().fit_phase_signal(48_000, 0.1).unwrap();
        let plain = fit.phase_at(12000, 0.0);
        let shifted = fit.phase_at(12000, 0.5);
        let diff = (f64::from(shifted) - f64::from(plain)).rem_euclid(1.0);
        assert!((diff - 0.5).abs() < 0.001, "shift {plain} -> {shifted}");
    }

    #[test]
    fn fitted_for_each_beat_emits_the_global_grid() {
        let fit = steady_map().fit_phase_signal(48_000, 0.1).unwrap();
        let mut out = Vec::new();
        fit.for_each_beat(0..100_000, 0.0, |_, beat| {
            out.push((beat.frame, beat.index))
        });
        // The consensus origin sits at ~6000 with a ~24000-frame period.
        assert_eq!(out.len(), 4, "beats in range: {out:?}");
        assert!(
            (out[0].0 as i64 - 6000).abs() < 2000,
            "first beat near the origin: {out:?}"
        );
        for w in out.windows(2) {
            let step = w[1].0 as i64 - w[0].0 as i64;
            assert!((step - 24000).abs() < 100, "uniform period: {out:?}");
        }
        let indices: Vec<i64> = out.iter().map(|(_, i)| *i).collect();
        assert_eq!(
            indices,
            (indices[0]..indices[0] + 4).collect::<Vec<_>>(),
            "consecutive: {indices:?}"
        );
        // Range clipping: a narrow range yields only the beats inside it.
        let mut narrow = Vec::new();
        fit.for_each_beat(30_000..31_000, 0.0, |_, beat| narrow.push(beat.frame));
        assert!(narrow.len() <= 1, "narrow range: {narrow:?}");
        // The offbeat shift moves every beat by half a period.
        let mut shifted = Vec::new();
        fit.for_each_beat(0..100_000, 0.5, |_, beat| shifted.push(beat.frame));
        let plain: Vec<u64> = out.iter().map(|(f, _)| *f).collect();
        assert_eq!(shifted.len(), plain.len(), "same beat count");
        for (a, b) in plain.iter().zip(shifted.iter()) {
            let d = (*b as i64 - *a as i64).abs();
            assert!((d - 12000).abs() < 2000, "half-beat shift: {a} -> {b}");
        }
    }

    #[test]
    fn fitted_align_round_trips_and_stays_inside_bounds() {
        let fit = steady_map().fit_phase_signal(48_000, 0.1).unwrap();
        let frames = 192000;
        // Phase-0 frames sit at origin + k * period (~6000 + k * 24000).
        let f = fit.frame_at_phase(0.0, 40000, 0.0, frames, None).unwrap();
        let d = (f64::from(fit.phase_at(f, 0.0)) + 0.5).rem_euclid(1.0) - 0.5;
        assert!(d.abs() < 0.02, "round-trip phase {d}");
        assert!(
            (f as i64 - 30000).abs() < 24000 / 2,
            "nearest to 40000: {f}"
        );
        // Bounds containing the nearest match keep it; bounds excluding every
        // match yield None.
        let inside = Region::new(Frame(28000), Frame(36000)).unwrap();
        assert_eq!(
            fit.frame_at_phase(0.0, 40000, 0.0, frames, Some(inside)),
            Some(f)
        );
        let outside = Region::new(Frame(32000), Frame(40000)).unwrap();
        assert_eq!(
            fit.frame_at_phase(0.0, 40000, 0.0, frames, Some(outside)),
            None
        );
    }

    /// A span with explicit tempo and grid confidences (ADR-0057 tests). It
    /// carries no candidate set, so it votes with its primary grid alone
    /// (ADR-0056 `candidate_grids` fallback).
    fn conf_span(
        start: u64,
        bpm: f32,
        offset: f32,
        confidence: f32,
        grid_confidence: f32,
    ) -> TempoSpan {
        TempoSpan {
            start,
            bpm,
            confidence,
            beat: Some(BeatPhase {
                offset,
                confidence: grid_confidence,
            }),
            candidates: Vec::new(),
        }
    }

    #[test]
    fn fit_votes_collects_only_confident_spans_at_full_weight() {
        let rate = 48_000;
        let map = TempoMap {
            spans: vec![
                conf_span(0, 120.0, 6000.0, 1.0, 1.0),
                conf_span(1000, 120.0, 6000.0, 0.5, 0.05),
                conf_span(2000, 120.0, 6000.0, 0.9, 0.05),
                conf_span(3000, 120.0, 6000.0, 0.5, 0.0),
            ],
        };
        let votes = map.fit_votes(rate, 0.1, false);
        assert_eq!(votes.len(), 1, "only the confident span votes");
        assert_eq!(
            votes[0].weight, 1.0,
            "full weight is tempo x grid confidence"
        );
        assert_eq!(votes[0].frame, 6000.0);
    }

    #[test]
    fn fit_votes_admits_sub_floor_spans_at_down_weighted_weight() {
        let rate = 48_000;
        let map = TempoMap {
            spans: vec![
                conf_span(0, 120.0, 6000.0, 1.0, 1.0),
                conf_span(1000, 120.0, 6000.0, 0.5, 0.05),
                conf_span(2000, 120.0, 6000.0, 0.9, 0.09),
                conf_span(3000, 120.0, 6000.0, 0.9, 0.05),
                conf_span(4000, 120.0, 6000.0, 0.5, 0.0),
                conf_span(5000, 120.0, 6000.0, 0.05, 0.5),
                TempoSpan {
                    start: 6000,
                    bpm: 120.0,
                    confidence: 0.5,
                    beat: None,
                    candidates: Vec::new(),
                },
                conf_span(7000, 120.0, 6000.0, 0.5, f32::NAN),
                conf_span(8000, 0.0, 6000.0, 0.5, 0.05),
                conf_span(9000, f32::NAN, 6000.0, 0.5, 0.05),
            ],
        };
        assert_eq!(map.fit_votes(rate, 0.1, false).len(), 1);
        let expanded = map.fit_votes(rate, 0.1, true);
        assert_eq!(
            expanded.len(),
            4,
            "confident span plus three sub-floor spans vote: {expanded:?}"
        );
        let weight_at = |start: u64| {
            expanded
                .iter()
                .find(|v| v.frame == start as f64 + 6000.0)
                .map(|v| v.weight)
        };
        assert_eq!(weight_at(0), Some(1.0));
        // The curve: full weight scaled by grid confidence / floor — linear
        // below the floor, continuous at it, vanishing at hard zero.
        assert!((weight_at(1000).unwrap() - 0.5 * 0.05 * 0.5).abs() < 1e-6);
        assert!((weight_at(2000).unwrap() - 0.9 * 0.09 * 0.9).abs() < 1e-6);
        assert!((weight_at(3000).unwrap() - 0.9 * 0.05 * 0.5).abs() < 1e-6);
        // Excluded: hard-zero grid (4000), grid above the floor with the tempo
        // below it (5000), no grid (6000), NaN grid confidence (7000), and
        // unusable tempi (8000, 9000).
        assert_eq!(weight_at(4000), None);
        assert_eq!(weight_at(5000), None);
        assert_eq!(weight_at(7000), None);
        assert_eq!(weight_at(8000), None);
        // Continuity at the floor: a grid confidence just below it weighs
        // almost the full weight.
        let near_floor = TempoMap {
            spans: vec![conf_span(0, 120.0, 6000.0, 0.5, 0.099)],
        };
        let w = near_floor.fit_votes(rate, 0.1, true)[0].weight;
        assert!(
            (w - 0.5 * 0.099 * 0.99).abs() < 1e-6,
            "near-floor weight {w}"
        );
        // A floor at or below zero leaves no sub-floor band.
        let same = |a: &[FitVote], b: &[FitVote]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| x.frame == y.frame && x.weight == y.weight)
        };
        assert!(same(
            &map.fit_votes(rate, 0.0, true),
            &map.fit_votes(rate, 0.0, false)
        ));
        assert!(same(
            &map.fit_votes(rate, -1.0, true),
            &map.fit_votes(rate, -1.0, false)
        ));
    }

    /// The ADR-0057 rescue map: three confident votes on one global grid
    /// (period 24000 at 48 kHz, origin 6000) leave the second quarter empty,
    /// so the confident pass fails; sub-floor votes on the same grid cover it,
    /// while sub-floor votes half a period off stay outliers at down-weighted
    /// weight.
    fn rescue_map(grid_confidence: f32) -> TempoMap {
        let sub = |start: u64, offset: f32| conf_span(start, 120.0, offset, 0.5, grid_confidence);
        TempoMap {
            spans: vec![
                conf_span(0, 120.0, 6000.0, 1.0, 1.0),
                sub(24000, 18000.0),
                sub(48000, 6000.0),
                sub(72000, 18000.0),
                conf_span(96000, 120.0, 6000.0, 1.0, 1.0),
                sub(120000, 6000.0),
                sub(144000, 6000.0),
                conf_span(192000, 120.0, 6000.0, 1.0, 1.0),
                sub(216000, 18000.0),
                sub(240000, 6000.0),
            ],
        }
    }

    #[test]
    fn fit_rescue_pass_admits_sub_floor_votes_when_confident_votes_fail() {
        let rate = 48_000;
        let map = rescue_map(0.02);
        // The confident pass alone cannot fit: the second quarter is empty.
        let confident = map.fit_votes(rate, 0.1, false);
        assert_eq!(confident.len(), 3);
        assert!(fit_with_votes(&confident, rate).is_none());
        // The rescue pass fits: sub-floor votes cover the empty quarter.
        let fit = map.fit_phase_signal(rate, 0.1).expect("rescued fit");
        assert_eq!(fit.fit_ratio, 1.0, "direct fit on the expanded votes");
        assert!((fit.bpm - 120.0).abs() < 0.01, "bpm {}", fit.bpm);
        assert!(
            (fit.period_frames - 24000.0).abs() < 1.0,
            "period {}",
            fit.period_frames
        );
        // The coverage pins the down-weight curve through the public API:
        // each sub-floor vote weighs 0.5 * 0.02 * (0.02 / 0.1) = 0.002, so
        // coverage is (3 + 4*0.002) / (3 + 7*0.002) ~ 0.99801 — full-weight
        // sub-floor votes would read ~0.99023.
        let expected = (3.0 + 4.0 * 0.002) / (3.0 + 7.0 * 0.002);
        assert!(
            (fit.coverage - expected).abs() < 0.001,
            "coverage {} vs curve expectation {expected}",
            fit.coverage
        );
    }

    #[test]
    fn fit_rescue_pass_can_fit_on_sub_floor_votes_alone() {
        let rate = 48_000;
        // No confident votes at all: every span is sub-floor but on one grid.
        let map = TempoMap {
            spans: (0..8u64)
                .map(|i| conf_span(i * 24000, 120.0, 6000.0, 0.5, 0.05))
                .collect(),
        };
        assert!(map.fit_votes(rate, 0.1, false).is_empty());
        let fit = map
            .fit_phase_signal(rate, 0.1)
            .expect("sub-floor consensus fits");
        assert!((fit.bpm - 120.0).abs() < 0.01, "bpm {}", fit.bpm);
        assert!(fit.coverage > 0.99, "coverage {}", fit.coverage);
    }

    #[test]
    fn fit_confident_pass_wins_so_previously_accepted_fits_are_unchanged() {
        let rate = 48_000;
        let plain = steady_map().fit_phase_signal(rate, 0.1).unwrap();
        let mut with_outlier = steady_map();
        // A wild sub-floor outlier (a quarter period off) must not change the
        // fit: the confident pass already succeeds, so the rescue pass never
        // runs and the outlier is never collected.
        with_outlier
            .spans
            .push(conf_span(192000, 120.0, 12000.0, 0.05, 0.05));
        assert_eq!(
            with_outlier.fit_votes(rate, 0.1, true).len(),
            5,
            "the outlier is sub-floor admissible"
        );
        let fit = with_outlier.fit_phase_signal(rate, 0.1).unwrap();
        assert_eq!(fit, plain, "the accepted fit is bit-identical");
    }

    #[test]
    fn fit_rescue_leaves_marker_grids_at_the_floor() {
        let rate = 48_000;
        let map = rescue_map(0.02);
        assert!(map.fit_phase_signal(rate, 0.1).is_some(), "the fit rescues");
        // Markers still draw only the confident spans' grids (ADR-0033 floor):
        // the sub-floor spans contribute nothing, before and after ADR-0057.
        let mut starts = Vec::new();
        map.for_each_beat(0..300_000, rate, 0.1, 0.0, |span, _| {
            starts.push(span.start)
        });
        starts.sort_unstable();
        starts.dedup();
        assert_eq!(
            starts,
            [0, 96000, 192000],
            "only confident spans emit markers"
        );
    }

    #[test]
    fn fit_hard_zero_grids_never_vote_at_any_floor() {
        let rate = 48_000;
        // A drone-style map: every grid hard-zeroes (phase-score contrast at
        // or below the analyzer's floor, ADR-0034) — no vote exists at any
        // floor, so the rescue pass has nothing to admit.
        let map = TempoMap {
            spans: (0..8u64)
                .map(|i| conf_span(i * 24000, 120.0, 6000.0, 0.5, 0.0))
                .collect(),
        };
        assert!(map.fit_votes(rate, 0.1, true).is_empty());
        assert!(map.fit_phase_signal(rate, 0.1).is_none());
    }

    #[test]
    fn fit_votes_bounds_a_spans_candidates_to_their_best_weight() {
        // O7 bounded weights: a span's candidate votes are normalized to sum to
        // its best voting candidate's raw weight (span.confidence x best
        // candidate confidence) instead of each carrying its full weight —
        // which inflated the gate denominator and split the numerator between
        // near-tied rivals.
        let rate = 48_000;
        let map = TempoMap {
            spans: vec![TempoSpan {
                start: 0,
                bpm: 120.0,
                confidence: 1.0,
                beat: Some(BeatPhase {
                    offset: 0.0,
                    confidence: 1.0,
                }),
                candidates: vec![
                    BeatPhase {
                        offset: 0.0,
                        confidence: 1.0,
                    },
                    BeatPhase {
                        offset: 12000.0,
                        confidence: 0.5,
                    },
                    BeatPhase {
                        offset: 6000.0,
                        confidence: 0.25,
                    },
                ],
            }],
        };
        let votes = map.fit_votes(rate, 0.1, false);
        assert_eq!(votes.len(), 3);
        // The bounded total is the best candidate's raw weight (1.0 x 1.0),
        // not the sum of the raw weights (1.75).
        let total: f64 = votes.iter().map(|v| v.weight).sum();
        assert!(
            (total - 1.0).abs() < 1e-12,
            "bounded total {total} != best raw weight 1.0"
        );
        let scale = 1.0f64 / 1.75;
        for (v, raw) in votes.iter().zip([1.0f64, 0.5, 0.25]) {
            assert!(
                (v.weight - raw * scale).abs() < 1e-12,
                "weight {}",
                v.weight
            );
            assert_eq!(v.span_weight, 1.0, "bounded span weight");
        }
        assert_eq!(votes[0].rel_conf, 1.0, "best candidate relative confidence");
        assert!((votes[1].rel_conf - 0.5).abs() < 1e-12);
        assert!((votes[2].rel_conf - 0.25).abs() < 1e-12);
        assert!(votes[0].best && !votes[1].best && !votes[2].best);
        assert!(votes.iter().all(|v| v.span == 0));
    }

    #[test]
    fn fit_gate_counts_near_tied_rivals_almost_fully_and_weak_rivals_less() {
        // O7 match-strength weighting: a span is an inlier when ANY candidate
        // lies within the tolerance of the fitted phase and contributes its
        // bounded weight times the best-matching candidate's relative
        // confidence — near-tied rivals count almost fully, weak rivals count
        // less, no-match spans count nothing.
        let rate = 48_000;
        let map = TempoMap {
            spans: vec![
                // Best candidate half a beat off the grid; a near-tied rival
                // (0.97) sits on it.
                rival_span(0, 120.0, (12000.0, 1.0), (0.0, 0.97)),
                // Weak rival (0.2) on the grid.
                rival_span(24000, 120.0, (12000.0, 1.0), (0.0, 0.2)),
                // No candidate on the grid (phases 0.5 and 0.25).
                rival_span(48000, 120.0, (12000.0, 1.0), (6000.0, 0.9)),
            ],
        };
        let votes = map.fit_votes(rate, 0.1, false);
        assert_eq!(votes.len(), 6);
        // Gate statistics at the on-grid phase (phi = 0, period 24000).
        let period = 24000.0f64;
        let dev: Vec<f64> = votes
            .iter()
            .map(|v| phase_distance((v.frame % period) / period, 0.0).abs())
            .collect();
        let evidence = group_spans(&votes, &dev, &|_| period, &|_| 0);
        assert_eq!(evidence.len(), 3);
        // Near-tied rival: inlier, strength 0.97 — counts almost fully.
        assert!(evidence[0].min_dev < FIT_TAU_BEATS);
        assert!(
            (evidence[0].strength - f64::from(0.97f32)).abs() < 1e-6,
            "strength {}",
            evidence[0].strength
        );
        // Weak rival: inlier, strength 0.2 — bounded.
        assert!(
            (evidence[1].strength - f64::from(0.2f32)).abs() < 1e-6,
            "strength {}",
            evidence[1].strength
        );
        // No match: not an inlier, contributes nothing.
        assert!(evidence[2].min_dev >= FIT_TAU_BEATS);
        let (coverage, _, _) = span_gate_stats(&evidence);
        let expected = (f64::from(0.97f32) + f64::from(0.2f32)) / 3.0;
        assert!(
            (coverage - expected).abs() < 1e-6,
            "coverage {coverage} vs {expected}"
        );
        // Every best candidate is off the grid: the best-candidate share is 0 —
        // the grid explains these spans only through rivals.
        assert_eq!(best_candidate_share(&evidence), 0.0);
    }

    #[test]
    fn fit_rescue_pass_bounded_total_carries_the_down_weight_curve() {
        // O7 x ADR-0057 composition: the span's bounded total is its best voting
        // candidate's raw PASS weight, so a span whose best candidate is
        // sub-floor bounds at that candidate's down-weighted weight, and each
        // candidate's rel_conf is its raw pass weight relative to the best's —
        // the rescue curve composes multiplicatively with the match-strength
        // weighting (a sub-floor match never contributes more than its
        // down-weighted raw weight).
        let rate = 48_000;
        let map = TempoMap {
            spans: vec![TempoSpan {
                start: 0,
                bpm: 120.0,
                confidence: 0.5,
                beat: Some(BeatPhase {
                    offset: 0.0,
                    confidence: 0.05,
                }),
                candidates: vec![
                    BeatPhase {
                        offset: 0.0,
                        confidence: 0.05,
                    },
                    BeatPhase {
                        offset: 12000.0,
                        confidence: 0.04,
                    },
                ],
            }],
        };
        // Both candidates are sub-floor: the confident pass collects nothing.
        assert!(map.fit_votes(rate, 0.1, false).is_empty());
        let votes = map.fit_votes(rate, 0.1, true);
        assert_eq!(votes.len(), 2);
        // Raw pass weights with the down-weight curve (grid.confidence / floor).
        let raw0 = f64::from(0.5f32 * 0.05f32) * (f64::from(0.05f32) / f64::from(0.1f32));
        let raw1 = f64::from(0.5f32 * 0.04f32) * (f64::from(0.04f32) / f64::from(0.1f32));
        // The bounded total is the best candidate's DOWN-WEIGHTED raw weight.
        assert_eq!(votes[0].span_weight, raw0);
        assert_eq!(votes[1].span_weight, raw0);
        let total: f64 = votes.iter().map(|v| v.weight).sum();
        assert!((total - raw0).abs() < 1e-15, "bounded total {total}");
        // rel_conf carries the down-weight too: 0.64 = (0.04*0.4)/(0.05*0.5),
        // not the bare confidence ratio 0.8.
        assert_eq!(votes[0].rel_conf, 1.0);
        assert!(
            (votes[1].rel_conf - raw1 / raw0).abs() < 1e-12,
            "rel_conf {}",
            votes[1].rel_conf
        );
    }

    #[test]
    fn fit_piecewise_runs_before_the_trim_retries() {
        // O7 piecewise protection: the piecewise attempt runs before the trim
        // retries. Three steady regions — A (7 spans), B (10 spans, +0.3
        // beats), A (7 spans) — fail the direct fit and every metrical level;
        // a 0.25 trim band lands mostly inside the B region and would pass as
        // a global grid, but the piecewise fit (which runs first) segments all
        // three regions and chains them, so the returned reference follows the
        // regional phase structure instead of the trimmed majority.
        let map = TempoMap {
            spans: (0..24)
                .map(|i| {
                    let offset = if (7..17).contains(&i) {
                        13200.0
                    } else {
                        6000.0
                    };
                    span(i * 24000, 120.0, offset)
                })
                .collect(),
        };
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        let segs = fit.segments.as_ref().expect("piecewise reference");
        assert_eq!(segs.len(), 3, "three regions -> three segments");
        assert_eq!(fit.fit_trim, 0.0, "not a trim grid");
        assert!((fit.bpm - 120.0).abs() < 0.01, "bpm {}", fit.bpm);
    }

    #[test]
    fn fit_piecewise_splits_a_segment_that_passes_only_on_rival_candidates() {
        // O7 short-circuit protection: the whole-segment short-circuit returns
        // a single leaf, which retires the piecewise path (a verdict needs at
        // least two segments). A segment whose spans pass the span-level gate
        // only through rival candidates — best candidates flipping half a beat
        // off the grid, near-tied rivals on it (the Dance And Play mechanism) —
        // has a best-candidate share below the floor, so the segmentation
        // splits instead of short-circuiting. Without the protection the
        // piecewise path self-disables here and returns None.
        let rate = 48_000;
        let map = TempoMap {
            spans: (0..12)
                .map(|i| {
                    if i < 5 {
                        // Best (only) candidate on the grid.
                        span(i * 24000, 120.0, 0.0)
                    } else {
                        // Best candidate half a beat off; near-tied rival on it.
                        rival_span(i * 24000, 120.0, (12000.0, 1.0), (0.0, 0.9))
                    }
                })
                .collect(),
        };
        let votes = map.fit_votes(rate, 0.1, false);
        assert_eq!(votes.len(), 5 + 7 * 2);
        // The whole segment passes the span-level gate (every span has a
        // candidate on the grid) with a best-candidate share below the floor.
        let raw = fit_at(&votes, 120.0, rate, false).expect("segment fit passes");
        let share = segment_best_share(&votes, &raw);
        assert!(
            share < FIT_PIECE_BEST_SHARE_FLOOR,
            "best-candidate share {share} below the floor"
        );
        // The segmentation splits instead of short-circuiting, and the
        // piecewise verdict passes.
        let grid = fit_piecewise(&votes, rate).expect("piecewise verdict");
        let segs = grid.segments.as_ref().expect("segments");
        assert!(
            segs.len() >= 2,
            "split into {} segments instead of self-disabling",
            segs.len()
        );
    }

    #[test]
    fn fit_vote_cap_subsamples_whole_spans() {
        // O7 span-aware cap: subsampling strides over spans — every stride-th
        // span keeps ALL of its candidates' votes — because the span-level gate
        // statistics reason about whole spans. Single-candidate maps keep the
        // old vote-stride behavior exactly.
        let rate = 48_000;
        // 300 spans x 6 candidates = 1800 votes > FIT_VOTE_CAP.
        let map = TempoMap {
            spans: (0..300u64)
                .map(|i| TempoSpan {
                    start: i * 24000,
                    bpm: 120.0,
                    confidence: 1.0,
                    beat: Some(BeatPhase {
                        offset: 0.0,
                        confidence: 1.0,
                    }),
                    candidates: (0..6)
                        .map(|j| BeatPhase {
                            offset: (j * 4000) as f32,
                            confidence: 1.0 - 0.1 * j as f32,
                        })
                        .collect(),
                })
                .collect(),
        };
        let votes = map.fit_votes(rate, 0.1, false);
        assert_eq!(votes.len(), 1800);
        let kept = subsample_spans(&votes);
        assert!(kept.len() <= FIT_VOTE_CAP, "kept {}", kept.len());
        // Whole spans only: each kept span contributes all 6 of its votes.
        let mut per_span: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        for v in &kept {
            *per_span.entry(v.span).or_insert(0) += 1;
        }
        assert!(
            per_span.values().all(|&n| n == 6),
            "partial span in the kept set: {per_span:?}"
        );
        // Deterministic: the same subset on every call.
        let again = subsample_spans(&votes);
        assert_eq!(kept.len(), again.len());
        assert!(kept.iter().zip(&again).all(|(a, b)| a.frame == b.frame));
        // Single-candidate maps: span-striding is vote-striding, matching the
        // pre-O7 cap exactly (stride 2 over 2000 votes keeps indices 0,2,...).
        let singles = TempoMap {
            spans: (0..2000u64)
                .map(|i| span(i * 24000, 120.0, 6000.0))
                .collect(),
        };
        let single_votes = singles.fit_votes(rate, 0.1, false);
        assert_eq!(single_votes.len(), 2000);
        let kept_singles = subsample_spans(&single_votes);
        let stride = 2000usize.div_ceil(FIT_VOTE_CAP);
        let expected: Vec<f64> = single_votes
            .iter()
            .step_by(stride)
            .map(|v| v.frame)
            .collect();
        let got: Vec<f64> = kept_singles.iter().map(|v| v.frame).collect();
        assert_eq!(got, expected, "single-candidate cap unchanged");
    }
}

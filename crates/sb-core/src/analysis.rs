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
        self.for_each_beat(range, rate, min_confidence, false, 0.0, |_, beat| {
            beats.push(beat)
        });
        beats
    }

    /// Calls `f` for each grid beat inside `range` at the source `rate`, with the span whose grid
    /// the beat follows (ADR-0034). Spans whose tempo and beat-grid confidences both reach
    /// `min_confidence` contribute their own grid; when `extrapolate` is set (grid mode), a span
    /// below the floor instead inherits the grid of the nearest confident span, extended into
    /// it, and its beats are reported with that source span. `phase_shift` moves every grid by
    /// that many beats (0.5 for the offbeat toggle), per span period. A span's grid runs to the
    /// next span's start or to `range.end`, whichever comes first. The frontend thins each grid's
    /// markers by that grid's own tempo, so it needs the span with each beat. Indices are
    /// absolute grid indices and can be negative when a grid is shifted or extended backward.
    pub fn for_each_beat(
        &self,
        range: Range<u64>,
        rate: u32,
        min_confidence: f32,
        extrapolate: bool,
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
            } else if extrapolate
                && let Some(source) = self.nearest_grid_span(i, min_confidence, rate)
            {
                // Grid mode: the unconfident span inherits the nearest confident span's grid,
                // extended into it, reported with that source span (ADR-0034 amendment).
                emit_grid(source, start, end, rate, phase_shift, &mut f);
            }
        }
    }

    /// The frame where the span at `index` ends: the next span's start, or infinity for the last.
    fn span_end(&self, index: usize) -> f64 {
        self.spans
            .get(index + 1)
            .map_or(f64::INFINITY, |next| next.start as f64)
    }

    /// The confident span nearest to the span at `index`, by range distance; `None` when no span
    /// has a confident grid.
    fn nearest_grid_span(
        &self,
        index: usize,
        min_confidence: f32,
        rate: u32,
    ) -> Option<&TempoSpan> {
        let start = self.spans[index].start as f64;
        let end = self.span_end(index);
        let gap = |i: usize| {
            let s = self.spans[i].start as f64;
            let e = self.span_end(i);
            if e <= start {
                start - e
            } else if s >= end {
                s - end
            } else {
                0.0
            }
        };
        self.spans
            .iter()
            .enumerate()
            .filter(|(_, span)| span.beat_grid(min_confidence, rate).is_some())
            .min_by(|(a, _), (b, _)| gap(*a).total_cmp(&gap(*b)))
            .map(|(_, span)| span)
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
/// The largest median inlier deviation, in beats, the fit gate accepts (ADR-0054
/// spike).
pub const FIT_MAX_SPREAD_BEATS: f64 = 0.02;
/// Into how many equal time segments the vote range is divided for the
/// whole-track distribution check (ADR-0054).
pub const FIT_QUARTERS: usize = 4;
/// The smallest weighted inlier share each segment must reach for the fit gate to
/// accept (ADR-0054): the consensus must span the whole track, not one section.
pub const FIT_MIN_QUARTER_COVERAGE: f64 = 0.5;
/// The tempo preference strength of the fit search, per squared octave of distance
/// from the map's median span tempo (ADR-0054 spike; the DAFx-09 preference curve).
const FIT_TEMPO_PREFERENCE: f64 = 0.05;

/// A steady phase signal fitted to a tempo map's span-grid votes (ADR-0054 spike):
/// one global grid — `origin_frame + k * period_frames` — that the confident spans
/// consensus on. The fit is mode-seeking (the origin maximizes weighted coverage
/// within `FIT_TAU_BEATS`, so outlier spans cannot drag it) and gated: `None` when
/// the consensus is too weak or too loose, in which case the chained per-span map
/// remains the reference.
#[derive(Copy, Clone, Debug)]
pub struct FittedGrid {
    /// Source frames per beat.
    pub period_frames: f64,
    /// A source frame whose phase is 0 (before the offbeat shift).
    pub origin_frame: f64,
    /// The fitted tempo.
    pub bpm: f64,
    /// The weighted share of votes inside the inlier tolerance.
    pub coverage: f64,
    /// The median inlier deviation from the grid, in beats.
    pub spread_beats: f64,
    /// The smallest weighted inlier share of any time segment (the whole-track
    /// distribution check, ADR-0054).
    pub min_quarter_coverage: f64,
}

impl FittedGrid {
    /// The fitted phase at source frame `frame`, `0.0..1.0`, shifted by `phase_shift`
    /// beats (0.5 for the offbeat toggle), as the chained reference is.
    pub fn phase_at(&self, frame: u64, phase_shift: f64) -> f32 {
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
}

/// The signed circular distance between two phases, in `(-0.5, 0.5]` beats.
fn phase_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(1.0);
    if d > 0.5 { d - 1.0 } else { d }
}

impl TempoMap {
    /// Fits a steady phase signal to the map's span-grid votes (ADR-0054): one vote
    /// per confident span (its grid origin, weighted by tempo x grid confidence), a
    /// coarse-to-fine tempo search around the median span tempo with a log-gaussian
    /// preference, and a mode-seeking origin. Returns `None` when no confident span
    /// votes or when the fit gate rejects the consensus: aggregate coverage
    /// (`FIT_MIN_COVERAGE`), inlier spread (`FIT_MAX_SPREAD_BEATS`), and the
    /// whole-track distribution check — every time segment of the vote range needs a
    /// majority of its votes inside the tolerance (`FIT_MIN_QUARTER_COVERAGE`), so a
    /// consensus that only covers one section is rejected. Both instances compute the
    /// same deterministic fit from the same map, so their phases remain comparable.
    pub fn fit_phase_signal(&self, rate: u32, min_confidence: f32) -> Option<FittedGrid> {
        if rate == 0 {
            return None;
        }
        let mut votes: Vec<(f64, f64)> = Vec::new();
        let mut bpms: Vec<f64> = Vec::new();
        for span in &self.spans {
            let Some(beat) = span.beat_grid(min_confidence, rate) else {
                continue;
            };
            votes.push((
                span.start as f64 + f64::from(beat.offset),
                f64::from(span.confidence * beat.confidence),
            ));
            bpms.push(f64::from(span.bpm));
        }
        if votes.is_empty() {
            return None;
        }
        bpms.sort_by(f64::total_cmp);
        let center = bpms[bpms.len() / 2];
        let total: f64 = votes.iter().map(|(_, w)| w).sum();

        // One candidate period: (score, coverage, origin phase, spread, bpm).
        let eval = |period: f64| -> (f64, f64, f64, f64, f64) {
            let phases: Vec<(f64, f64)> = votes
                .iter()
                .map(|(f, w)| ((f % period) / period, *w))
                .collect();
            // Mode-seeking origin: the phase grid point with the most weighted
            // coverage within the tolerance, refined to the inliers' circular mean.
            let mut best_cov = 0.0f64;
            let mut best_phi = 0.0f64;
            for i in 0..360 {
                let phi = i as f64 / 360.0;
                let cov: f64 = phases
                    .iter()
                    .map(|(p, w)| {
                        if phase_distance(*p, phi).abs() < FIT_TAU_BEATS {
                            *w
                        } else {
                            0.0
                        }
                    })
                    .sum();
                if cov > best_cov {
                    best_cov = cov;
                    best_phi = phi;
                }
            }
            // Refine the grid point to the inliers' weighted circular mean.
            let (mut sin, mut cos) = (0.0f64, 0.0f64);
            for (p, w) in &phases {
                if phase_distance(*p, best_phi).abs() < FIT_TAU_BEATS {
                    sin += w * (2.0 * std::f64::consts::PI * p).sin();
                    cos += w * (2.0 * std::f64::consts::PI * p).cos();
                }
            }
            let phi = if sin != 0.0 || cos != 0.0 {
                (sin.atan2(cos) / (2.0 * std::f64::consts::PI)).rem_euclid(1.0)
            } else {
                best_phi
            };
            // Inlier statistics against the refined origin.
            let mut devs: Vec<f64> = Vec::new();
            let mut inlier_weight = 0.0f64;
            for (p, w) in &phases {
                let d = phase_distance(*p, phi);
                if d.abs() < FIT_TAU_BEATS {
                    devs.push(d.abs());
                    inlier_weight += w;
                }
            }
            devs.sort_by(f64::total_cmp);
            let spread = if devs.is_empty() {
                1.0
            } else {
                devs[devs.len() / 2]
            };
            let coverage = inlier_weight / total;
            let bpm = 60.0 * f64::from(rate) / period;
            let octaves = (bpm / center).log2();
            let score = coverage - FIT_TEMPO_PREFERENCE * octaves * octaves;
            (score, coverage, phi, spread, bpm)
        };

        // Coarse-to-fine multiplicative search around the median span tempo.
        let mut best: Option<(f64, f64, f64, f64, f64)> = None;
        for (step, span) in [(1.0005f64, 0.03f64), (1.00005, 0.0005)] {
            let c = best.map_or(center, |b| b.4);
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
        let (_, coverage, phi, spread, bpm) = best?;
        let period = 60.0 * f64::from(rate) / bpm;
        // Whole-track distribution check (ADR-0054): the consensus must span the
        // entire vote range, not one section — every segment needs votes and a
        // majority of them inside the tolerance.
        let fmin = votes.iter().map(|(f, _)| *f).fold(f64::INFINITY, f64::min);
        let fmax = votes
            .iter()
            .map(|(f, _)| *f)
            .fold(f64::NEG_INFINITY, f64::max);
        let range = fmax - fmin;
        let mut quarter_total = [0.0f64; FIT_QUARTERS];
        let mut quarter_inlier = [0.0f64; FIT_QUARTERS];
        if range > 0.0 {
            for (f, w) in &votes {
                let p = (f % period) / period;
                let q = (((f - fmin) / range * FIT_QUARTERS as f64) as usize).min(FIT_QUARTERS - 1);
                quarter_total[q] += w;
                if phase_distance(p, phi).abs() < FIT_TAU_BEATS {
                    quarter_inlier[q] += w;
                }
            }
        }
        let min_quarter_coverage = (0..FIT_QUARTERS)
            .map(|q| {
                if quarter_total[q] > 0.0 {
                    quarter_inlier[q] / quarter_total[q]
                } else {
                    0.0
                }
            })
            .fold(1.0f64, f64::min);
        (coverage >= FIT_MIN_COVERAGE
            && spread <= FIT_MAX_SPREAD_BEATS
            && min_quarter_coverage >= FIT_MIN_QUARTER_COVERAGE)
            .then_some(FittedGrid {
                period_frames: period,
                origin_frame: phi * period,
                bpm,
                coverage,
                spread_beats: spread,
                min_quarter_coverage,
            })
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

    /// The span's beat grid when it contributes markers at `min_confidence`: tempo and grid
    /// confidences both reach the floor and the period is usable. This is the filter
    /// `TempoMap::beats` applies, shared with the frontend's marker spacing (ADR-0034).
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
    fn grid_mode_extends_the_nearest_confident_grid_into_unconfident_spans() {
        // 120 BPM at 48 kHz is a 24_000-frame beat, 60 BPM a 48_000-frame one.
        let mut gap = gridded(100_000, 120.0, 0.0, 0.05);
        gap.confidence = 0.05;
        let map = TempoMap {
            spans: vec![
                gridded(0, 120.0, 0.0, 1.0),
                gap,
                gridded(200_000, 60.0, 0.0, 1.0),
            ],
        };
        let frames = |extrapolate: bool| {
            let mut frames = Vec::new();
            map.for_each_beat(0..300_000, 48_000, 0.1, extrapolate, 0.0, |span, beat| {
                frames.push((span.bpm, beat.frame))
            });
            frames
        };
        let plain: Vec<u64> = frames(false).into_iter().map(|(_, f)| f).collect();
        assert!(
            plain.iter().all(|f| *f < 100_000 || *f >= 200_000),
            "the gap stays empty without grid mode: {plain:?}"
        );
        let extended = frames(true);
        let in_gap: Vec<u64> = extended
            .iter()
            .filter(|(_, f)| (100_000..200_000).contains(f))
            .map(|(_, f)| *f)
            .collect();
        // Both neighbours touch the gap, so the preceding 120 BPM grid wins the tie and is
        // extended into it.
        assert_eq!(
            in_gap,
            [120_000, 144_000, 168_000, 192_000],
            "the gap inherits the preceding grid: {in_gap:?}"
        );
        assert!(
            extended
                .iter()
                .filter(|(_, f)| (100_000..200_000).contains(f))
                .all(|(bpm, _)| *bpm == 120.0),
            "extrapolated beats report the source span's tempo"
        );
        // Confident spans keep their own grids, before and after the gap.
        let outside: Vec<u64> = extended
            .into_iter()
            .filter(|(_, f)| *f < 100_000 || *f >= 200_000)
            .map(|(_, f)| f)
            .collect();
        assert_eq!(outside, plain, "confident spans are unchanged");
    }

    #[test]
    fn grid_mode_extends_a_later_grid_backward_into_an_opening_gap() {
        let mut gap = gridded(0, 120.0, 0.0, 0.05);
        gap.confidence = 0.05;
        let map = TempoMap {
            spans: vec![gap, gridded(100_000, 60.0, 0.0, 1.0)],
        };
        let mut frames = Vec::new();
        map.for_each_beat(0..200_000, 48_000, 0.1, true, 0.0, |_, beat| {
            frames.push(beat.frame)
        });
        // The 60 BPM grid (48_000-frame beats from 100_000) reaches back to 4_000 and 52_000.
        assert_eq!(
            frames,
            [4_000, 52_000, 100_000, 148_000, 196_000],
            "the later grid extends backward: {frames:?}"
        );
    }

    #[test]
    fn grid_mode_without_any_confident_grid_extrapolates_nothing() {
        let mut gap = gridded(0, 120.0, 0.0, 0.05);
        gap.confidence = 0.05;
        let map = TempoMap { spans: vec![gap] };
        let mut frames = Vec::new();
        map.for_each_beat(0..100_000, 48_000, 0.1, true, 0.0, |_, beat| {
            frames.push(beat.frame)
        });
        assert!(frames.is_empty(), "no confident grid to extend: {frames:?}");
    }

    #[test]
    fn offbeat_shift_moves_every_grid_by_half_a_beat() {
        // 120 BPM at 48 kHz is a 24_000-frame beat.
        let map = TempoMap {
            spans: vec![gridded(0, 120.0, 0.0, 1.0)],
        };
        let frames = |shift: f64| {
            let mut out = Vec::new();
            map.for_each_beat(0..100_000, 48_000, 0.1, false, shift, |_, beat| {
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
        map.for_each_beat(0..100_000, 48_000, 0.1, false, 0.5, |_, beat| {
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
        // Half the spans sit 0.3 beats off the other half's grid: no single grid
        // covers 60% of the votes, so the gate rejects the fit.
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

    #[test]
    fn fit_gate_rejects_a_section_only_consensus() {
        // Six spans agree on the global grid, the last two sit 0.3 beats off:
        // aggregate coverage 0.75 passes, but the final quarter of the track has
        // no agreeing votes, so the whole-track distribution check rejects.
        let mut spans: Vec<TempoSpan> = (0..6).map(|i| span(i * 24000, 120.0, 6000.0)).collect();
        spans.push(span(144000, 120.0, 6000.0 + 0.3 * 24000.0));
        spans.push(span(168000, 120.0, 6000.0 + 0.3 * 24000.0));
        let map = TempoMap { spans };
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
}

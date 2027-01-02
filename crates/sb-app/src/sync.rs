//! Player sync between instances (ADR-0053): the session state, the phase math and the
//! control law. The `App` methods that drive the subsystem live in `app.rs`, as with the
//! other subsystems; this module holds the state struct and the pure helpers so the math
//! is unit-testable without the app.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sb_core::{
    Basis, FittedGrid, Frame, MAX_RATE, MIN_RATE, PeerTransport, PhaseState, Region, SyncGrid,
    SyncPeer, TempoMap, TempoReading,
};

use crate::hold;

/// How often the core publishes its own sync state (ADR-0053 heartbeat cadence).
pub(crate) const PUBLISH_EVERY: Duration = Duration::from_millis(100);
/// How often the phase control loop runs.
pub(crate) const CONTROL_EVERY: Duration = Duration::from_millis(50);
/// A phase error within this many milliseconds of real time counts as locked (mockup
/// D6). Real-time basis at any match ratio since the ADR-0053 decision 4 amendment
/// 2027-01-02 — see `phase_error_ms`.
pub(crate) const LOCK_MS: f32 = 10.0;
/// The largest temporary rate offset the phase hold applies around the tempo-match rate.
pub(crate) const MAX_OFFSET: f32 = 0.05;
/// Proportional gain: rate offset per beat of wrapped phase error. At 120 BPM this gives
/// the error a time constant of about a second.
pub(crate) const GAIN: f32 = 0.5;

/// The sync subsystem's session state (ADR-0053). Session-scoped like `OutputState`:
/// never persisted, so the next launch starts unfollowed.
pub(crate) struct SyncState {
    /// Discovered peers by id, latest heartbeat each.
    pub peers: HashMap<String, SyncPeer>,
    /// The followed peer's id, if any.
    pub follow: Option<String>,
    /// Whether the status-bar popup is open.
    pub popup: bool,
    /// The highlighted popup row (the None row is 0, peers follow in name order).
    pub selected: Option<usize>,
    /// A domain notice (cycle refused, peer lost, no tempo reading, sync error).
    pub notice: Option<String>,
    /// This instance's peer id and display name, cached from the port.
    pub own_id: String,
    pub name: String,
    /// The phase-control mode, mirrored into the view's badge state.
    pub mode: PhaseState,
    /// The latest signed phase error in milliseconds, for the badge.
    pub phase_ms: Option<f32>,
    /// Own position sample for phase prediction: (frame, sampled-at). `position()`
    /// refreshes only at output-callback boundaries, so the phase is extrapolated
    /// linearly from the latest sample (ADR-0053 decision 4).
    pub own_pos: Option<(Frame, Instant)>,
    /// Deadlines for the throttled publish and control steps.
    pub next_publish: Option<Instant>,
    pub next_control: Option<Instant>,
    /// The fitted phase signals cached per track path (ADR-0054): (tempo-map
    /// identity, fit) — a `None` fit means no retry produced a grid and the
    /// chained map remains the reference. Recomputed on load and tempo facets
    /// only when the map identity changed; bounded so preview scrolling cannot
    /// grow it without limit.
    pub fit_cache: HashMap<PathBuf, (usize, Option<FittedGrid>)>,
}

/// The most track fits kept in `SyncState::fit_cache` (ADR-0054).
pub(crate) const FIT_CACHE_CAP: usize = 32;

/// The confidence at and above which a fit vote carries its full weight
/// (ADR-0057): the ADR-0033 consumer floor, which markers, hold and sync keep
/// as their admission gate. The fit itself also admits sub-floor votes at
/// down-weighted weight (sb-core `TempoMap::fit_phase_signal`), so for the fit
/// this floor is the full-weight reference rather than an admission gate —
/// named separately so a future change to one consumer's floor does not
/// silently move the other's.
pub(crate) const FIT_FULL_WEIGHT_CONFIDENCE: f32 = hold::MIN_CONFIDENCE;

impl Default for SyncState {
    fn default() -> Self {
        Self {
            peers: HashMap::new(),
            follow: None,
            popup: false,
            selected: None,
            notice: None,
            own_id: String::new(),
            name: String::new(),
            mode: PhaseState::Hidden,
            phase_ms: None,
            own_pos: None,
            next_publish: None,
            next_control: None,
            fit_cache: HashMap::new(),
        }
    }
}

/// The sync phase reference a `Grid` was computed from (ADR-0053, ADR-0054): the
/// chained per-span map, or the fitted steady phase signal when its gate passed.
#[derive(Clone, Debug)]
pub(crate) enum SyncRef {
    Chained(Arc<TempoMap>),
    Fitted(FittedGrid),
}

/// The continuous sync phase at a source frame (ADR-0053, ADR-0054): the phase, the
/// local tempo, and the reference for align lookups. The reference is the fitted
/// steady signal when its gate passed, else the phase chains across tempo-map spans
/// (sb-core `TempoMap::sync_phase`) because per-span grids jump at every boundary.
#[derive(Clone, Debug)]
pub(crate) struct Grid {
    /// Phase within the beat at the sampled frame, `0.0..1.0`.
    pub phase: f32,
    /// Local tempo (BPM) at the sampled frame.
    pub bpm: f32,
    /// The reference the phase was computed from, for align lookups.
    pub reference: SyncRef,
}

impl Grid {
    /// The reference's phase and local tempo at `frame` (ADR-0053), for the loop
    /// re-snap's beat-alignment check.
    pub(crate) fn phase_at(&self, frame: u64, grid: SyncGrid) -> Option<(f32, f32)> {
        match &self.reference {
            SyncRef::Chained(map) => map.sync_phase(frame, grid),
            SyncRef::Fitted(fit) => Some((fit.phase_at(frame, grid.phase_shift), fit.bpm as f32)),
        }
    }

    /// The frame nearest `near` whose reference phase equals `target` (ADR-0053
    /// jump-align), clamped to `frames` and optionally to `bounds`.
    pub(crate) fn frame_at_phase(
        &self,
        target: f32,
        near: u64,
        grid: SyncGrid,
        frames: u64,
        bounds: Option<Region>,
    ) -> Option<u64> {
        match &self.reference {
            SyncRef::Chained(map) => map.frame_at_sync_phase(target, near, grid, frames, bounds),
            SyncRef::Fitted(fit) => {
                fit.frame_at_phase(target, near, grid.phase_shift, frames, bounds)
            }
        }
    }
}

/// The continuous sync phase at source frame `at` (ADR-0053, ADR-0054): the fitted
/// steady signal when `fit` is given, else the confident Signal reading's map chained
/// across spans. `phase_shift` moves every grid by that many beats (0.5 for
/// the offbeat toggle), as the displayed markers do. `None` when no usable grid
/// covers the frame — sync is unavailable for the track then.
pub(crate) fn grid_at(
    readings: &[TempoReading],
    at: u64,
    grid: SyncGrid,
    fit: Option<&FittedGrid>,
) -> Option<Grid> {
    let signal = readings.iter().find(|r| r.tempo.basis == Basis::Signal)?;
    let map = signal.tempo.map.as_ref()?;
    if grid.rate == 0 {
        return None;
    }
    if let Some(fit) = fit {
        return Some(Grid {
            phase: fit.phase_at(at, grid.phase_shift),
            bpm: fit.bpm as f32,
            reference: SyncRef::Fitted(fit.clone()),
        });
    }
    let (phase, bpm) = map.sync_phase(at, grid)?;
    Some(Grid {
        phase,
        bpm,
        reference: SyncRef::Chained(map.clone()),
    })
}

/// The grid at a predicted frame: while playing, the position is extrapolated linearly
/// from the latest sample at the current rate (source frames move at `rate * sample_rate`
/// per second); while paused it is the parked position.
pub(crate) fn predicted_frame(
    sample: Option<(Frame, Instant)>,
    parked: Frame,
    playing: bool,
    rate: f32,
    sample_rate: u32,
    now: Instant,
) -> u64 {
    match sample {
        Some((Frame(at), at_time)) if playing => {
            let dt = now.saturating_duration_since(at_time).as_secs_f32();
            (at as f32 + dt * rate * sample_rate as f32).max(0.0) as u64
        }
        _ => parked.0,
    }
}

/// Wraps a phase difference in beats to `-0.5..0.5`.
pub(crate) fn wrap_beats(d: f32) -> f32 {
    (d + 0.5).rem_euclid(1.0) - 0.5
}

/// The ratio-aware phase error in own beats (ADR-0053 decision 4 amendment
/// 2027-01-02): the own phase against the leader phase at the match ratio `k` from
/// `tap_tempo::match_ratio`. At `k != 1` the plain 1:1 difference sawtooths — the own
/// phase advances `k` times per leader beat — and the proportional hold would fight
/// the tempo match instead of holding it.
///
/// The formula keeps both phase coefficients integers so the signal stays continuous
/// mod 1 under either side's phase wrap (a non-integer coefficient makes the error
/// jump at every wrap of the faster side — at `k = 1/2` the naive
/// `wrap(own - k·leader)` reads a full half-beat error every other leader beat even
/// when perfectly locked, because the leader's mod-1 phase wrap moves `k·leader` by
/// half a beat):
/// - `k >= 1` (1, 2): `wrap(own - k·leader)` — integer `k` is continuous as is.
/// - `k < 1` (1/2): `wrap(own/k - leader)·k` — the own phase scaled up by `1/k`
///   (integer coefficients), rescaled back to own beats. Capture range is ±k/2 own
///   beats (±0.25 at k = 1/2), ample for the drift the hold closes after a
///   jump-align lands on target.
///
/// Positive means own ahead, so the hold slows down. At `k = 1` this is the
/// pre-amendment error. Deviation from the handoff's literal `wrap(own - k·leader)`
/// at `k = 1/2`, flagged for user review in the PR description.
pub(crate) fn phase_error_beats(own_phase: f32, leader_phase: f32, k: f32) -> f32 {
    if k >= 1.0 {
        wrap_beats(own_phase - k * leader_phase)
    } else {
        wrap_beats(own_phase / k - leader_phase) * k
    }
}

/// The phase error in real-time milliseconds (ADR-0053 decision 4 amendment
/// 2027-01-02): `error_beats` are own beats, converted on the matched beat period —
/// the own effective tempo `leader_bpm * k`. LOCK_MS and the phase badge therefore
/// read real time at any ratio (10 ms is a real-time perceptual threshold, not a
/// beat fraction); at `k = 1` this is the pre-amendment formula. Basis decision
/// flagged for user review in the PR description.
pub(crate) fn phase_error_ms(error_beats: f32, leader_bpm: f32, k: f32) -> f32 {
    error_beats * 60_000.0 / (leader_bpm * k)
}

/// The systematic phase offset from the output-latency difference (ADR-0053 decision 2),
/// in own beats on the matched beat period. Each instance's `position()` is true in its
/// own domain, and the domains are offset by the playhead-to-speaker residue each
/// publishes (`Player::output_latency`), so latency differences map 1:1 into phase error.
/// A follower whose own latency exceeds the leader's hears everything later and must run
/// its position-domain phase AHEAD by this offset for both speakers to present the same
/// frame at the same time; the control loop therefore subtracts it from the measured
/// error, and the align targets add it to the k-scaled leader phase. Zero when both
/// instances share the output chain (one machine, same engine).
pub(crate) fn latency_offset_beats(
    own: Duration,
    leader: Duration,
    leader_bpm: f32,
    k: f32,
) -> f32 {
    (own.as_secs_f32() - leader.as_secs_f32()) * leader_bpm * k / 60.0
}

/// The own-grid phase target of a jump-align or quantized start at ratio `k`
/// (ADR-0053 decision 4 amendment 2027-01-02): the leader phase scaled by `k`,
/// wrapped into the own grid's `0..1` phase — the own beat that coincides with the
/// leader's current phase at the matched ratio. At `k = 1/2` two half-time
/// alignments exist (the own beat on either leader beat of the two-beat cycle); the
/// target picks one deterministically, and both read zero error to
/// [`phase_error_beats`], so the hold keeps whichever it lands in.
pub(crate) fn scaled_phase_target(leader_phase: f32, k: f32) -> f32 {
    (k * leader_phase).rem_euclid(1.0)
}

/// The leader's phase extrapolated to `now`, `0.0..1.0`; `None` unless it is playing with
/// a known tempo — a frozen phase is a position, not a time reference (ADR-0053).
pub(crate) fn leader_phase_now(peer: &SyncPeer, now: Instant) -> Option<f32> {
    if peer.transport != PeerTransport::Playing {
        return None;
    }
    let bpm = peer.bpm?;
    if !bpm.is_finite() || bpm <= 0.0 {
        return None;
    }
    let dt = now.saturating_duration_since(peer.at).as_secs_f32();
    Some((peer.phase + dt * bpm / 60.0).rem_euclid(1.0))
}

/// The rate the phase hold applies (ADR-0053): the tempo-match rate plus a proportional
/// offset from the wrapped phase error in own beats (ratio-aware since the decision 4
/// amendment 2027-01-02 — `phase_error_beats`), clamped to the offset bound and the
/// port's rate range. The error is own minus k·leader, so a positive error (own ahead)
/// slows down and lets the leader catch up. The gain needs no ratio scaling: the error
/// is measured in own beats and the rate offset acts on the own tempo directly, so the
/// time constant 60 / (track_bpm · GAIN) is the same at any k.
pub(crate) fn hold_rate(match_rate: f32, error_beats: f32) -> f32 {
    (match_rate - (GAIN * error_beats).clamp(-MAX_OFFSET, MAX_OFFSET)).clamp(MIN_RATE, MAX_RATE)
}

/// Whether following `id` would close a cycle (ADR-0053): walks the follow chain through
/// the discovered peers and reports whether it reaches this instance. A chain longer than
/// the peer count is treated as a cycle.
pub(crate) fn closes_cycle(peers: &HashMap<String, SyncPeer>, own_id: &str, id: &str) -> bool {
    let mut cur = id;
    for _ in 0..=peers.len() {
        if cur == own_id {
            return true;
        }
        match peers.get(cur).and_then(|p| p.follows.as_deref()) {
            Some(next) => cur = next,
            None => return false,
        }
    }
    true
}

/// The display string of a peer's transport state, for popup rows.
pub(crate) fn transport_label(transport: PeerTransport) -> &'static str {
    match transport {
        PeerTransport::Empty => "no track",
        PeerTransport::Paused => "paused",
        PeerTransport::Playing => "playing",
        PeerTransport::Ended => "ended",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sgrid(shift: f64) -> SyncGrid {
        SyncGrid {
            rate: 48_000,
            min_confidence: hold::MIN_CONFIDENCE,
            phase_shift: shift,
        }
    }

    use sb_core::{BeatPhase, Tempo, TempoMap, TempoSpan};
    use std::sync::Arc;

    fn reading(bpm: f32, start: u64, offset: f32) -> TempoReading {
        TempoReading {
            tempo: Tempo {
                basis: Basis::Signal,
                bpm,
                map: Some(Arc::new(TempoMap {
                    spans: vec![TempoSpan {
                        start,
                        bpm,
                        confidence: 1.0,
                        beat: Some(BeatPhase {
                            offset,
                            confidence: 1.0,
                        }),
                        candidates: Vec::new(),
                    }],
                })),
            },
            confidence: Some(1.0),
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

    /// A steady map whose spans all sit on one global grid (period 24000 at 48 kHz,
    /// origin 6000), so the ADR-0054 fit gate accepts it.
    fn steady_readings() -> Vec<TempoReading> {
        vec![TempoReading {
            tempo: Tempo {
                basis: Basis::Signal,
                bpm: 120.0,
                map: Some(Arc::new(TempoMap {
                    spans: vec![
                        span(0, 120.0, 6000.0),
                        span(48000, 120.0, 6000.0),
                        span(96000, 120.0, 6000.0),
                        span(144000, 120.0, 6000.0),
                    ],
                })),
            },
            confidence: Some(1.0),
        }]
    }

    #[test]
    fn grid_at_uses_the_fitted_reference_when_given() {
        let readings = steady_readings();
        let map = readings[0].tempo.map.as_ref().unwrap();
        let fit = map.fit_phase_signal(48_000, 0.1).unwrap();
        let grid = grid_at(&readings, 6000, sgrid(0.0), Some(&fit)).unwrap();
        // The fitted phase is 0 at the consensus origin, whatever the chained map says.
        assert!(
            grid.phase.abs() < 0.02,
            "fitted origin phase {}",
            grid.phase
        );
        assert!((grid.bpm - 120.0).abs() < 0.01, "fitted bpm {}", grid.bpm);
        assert!(matches!(grid.reference, SyncRef::Fitted(_)));
        // Without the fit the chained reference answers instead.
        let chained = grid_at(&readings, 6000, sgrid(0.0), None).unwrap();
        assert!(matches!(chained.reference, SyncRef::Chained(_)));
        // The offbeat shift moves the fitted phase like the chained one.
        let shifted = grid_at(&readings, 6000, sgrid(0.5), Some(&fit)).unwrap();
        let diff = (shifted.phase - grid.phase).rem_euclid(1.0);
        assert!((diff - 0.5).abs() < 0.02, "shift {diff}");
        // Align lookups run on the fitted reference too.
        let f = grid
            .frame_at_phase(0.0, 40000, sgrid(0.0), 192000, None)
            .unwrap();
        let d = (grid.phase_at(f, sgrid(0.0)).unwrap().0 + 0.5).rem_euclid(1.0) - 0.5;
        assert!(d.abs() < 0.02, "fitted align round-trip {d}");
    }

    #[test]
    fn grid_phase_is_rate_independent_and_wraps() {
        // 120 BPM at 48 kHz: 24000 source frames per beat, grid origin at frame 1000.
        let readings = [reading(120.0, 1000, 0.0)];
        let grid = grid_at(&readings, 1000 + 6000, sgrid(0.0), None).unwrap();
        assert_eq!(grid.bpm, 120.0);
        assert_eq!(grid.phase, 0.25, "quarter beat in");
        // Past the beat, the phase wraps.
        let grid = grid_at(&readings, 1000 + 24000 + 12000, sgrid(0.0), None).unwrap();
        assert_eq!(grid.phase, 0.5);
    }

    #[test]
    fn grid_requires_a_confident_signal_grid() {
        assert!(grid_at(&[], 0, sgrid(0.0), None).is_none());
        // No beat grid on the span.
        let no_grid = TempoReading {
            tempo: Tempo {
                basis: Basis::Signal,
                bpm: 120.0,
                map: Some(Arc::new(TempoMap {
                    spans: vec![TempoSpan {
                        start: 0,
                        bpm: 120.0,
                        confidence: 1.0,
                        beat: None,
                        candidates: Vec::new(),
                    }],
                })),
            },
            confidence: Some(1.0),
        };
        assert!(grid_at(&[no_grid], 0, sgrid(0.0), None).is_none());
        // Weak span confidence.
        let weak = TempoReading {
            tempo: Tempo {
                basis: Basis::Signal,
                bpm: 120.0,
                map: Some(Arc::new(TempoMap {
                    spans: vec![TempoSpan {
                        start: 0,
                        bpm: 120.0,
                        confidence: 0.0,
                        beat: Some(BeatPhase {
                            offset: 0.0,
                            confidence: 1.0,
                        }),
                        candidates: Vec::new(),
                    }],
                })),
            },
            confidence: Some(1.0),
        };
        assert!(grid_at(&[weak], 0, sgrid(0.0), None).is_none());
    }

    #[test]
    fn grid_phase_is_continuous_across_span_boundaries() {
        // Regression: per-span grids jump at boundaries (real maps jump at every one).
        // Span 0: origin 0, period 24000. Span 1 starts at 24000 with origin 36000, so
        // the raw per-span phase jumps from ~1.0 to 0.5 at the boundary; the chained
        // phase must stay continuous.
        let readings = [TempoReading {
            tempo: Tempo {
                basis: Basis::Signal,
                bpm: 120.0,
                map: Some(Arc::new(TempoMap {
                    spans: vec![span(0, 120.0, 0.0), span(24000, 120.0, 12000.0)],
                })),
            },
            confidence: Some(1.0),
        }];
        let before = grid_at(&readings, 23999, sgrid(0.0), None).unwrap();
        let at = grid_at(&readings, 24000, sgrid(0.0), None).unwrap();
        let after = grid_at(&readings, 24001, sgrid(0.0), None).unwrap();
        assert!(before.phase > 0.99, "before: {}", before.phase);
        assert!(
            at.phase < 0.01 || at.phase > 0.99,
            "at boundary: {}",
            at.phase
        );
        assert!(after.phase < 0.01, "after: {}", after.phase);
        // The raw per-span formula would have jumped to 0.5 here.
        let raw_after = (24000f32 - 36000.0).rem_euclid(24000.0) / 24000.0;
        assert!(
            (raw_after - 0.5).abs() < 1e-6,
            "raw formula jumps: {raw_after}"
        );
    }

    #[test]
    fn wrap_beats_maps_to_the_nearest_side() {
        assert_eq!(wrap_beats(0.25), 0.25);
        assert_eq!(wrap_beats(0.75), -0.25);
        assert_eq!(wrap_beats(-0.75), 0.25);
        assert!((wrap_beats(1.1) - 0.1).abs() < 1e-6);
    }

    #[test]
    fn the_ratio_aware_error_does_not_sawtooth() {
        // Double-time (k = 2): the own phase advances two own beats per leader beat.
        // Stepping both in step keeps the error at zero, where the 1:1 difference
        // would sawtooth through a whole beat.
        let mut own = 0.0f32;
        let mut leader = 0.0f32;
        for _ in 0..10 {
            own = (own + 0.12) % 1.0;
            leader = (leader + 0.06) % 1.0;
            assert!(
                phase_error_beats(own, leader, 2.0).abs() < 1e-5,
                "own {own} leader {leader}"
            );
        }
        // Half-time (k = 1/2): one own beat per two leader beats. The parity-safe
        // form stays at zero across the leader's phase wraps, where the naive
        // wrap(own - k·leader) would read a half-beat error every other leader beat.
        let mut own = 0.0f32;
        let mut leader = 0.0f32;
        let mut naive_max: f32 = 0.0;
        for _ in 0..10 {
            own = (own + 0.06) % 1.0;
            leader = (leader + 0.12) % 1.0;
            assert!(
                phase_error_beats(own, leader, 0.5).abs() < 1e-5,
                "own {own} leader {leader}"
            );
            naive_max = naive_max.max(wrap_beats(own - 0.5 * leader).abs());
        }
        assert!(
            naive_max > 0.4,
            "the naive form sawtooths at leader wraps: max {naive_max}"
        );
        // The sign stays own-minus-leader: own ahead is positive, at both ratios.
        assert!((phase_error_beats(0.3, 0.1, 2.0) - 0.1).abs() < 1e-6);
        assert!((phase_error_beats(0.1, 0.1, 2.0) + 0.1).abs() < 1e-6);
        // Half-time: own phase 0.25 against leader 0.3 is 0.1 own beats ahead
        // (locked own phase would be 0.15).
        assert!((phase_error_beats(0.25, 0.3, 0.5) - 0.1).abs() < 1e-6);
        assert!((phase_error_beats(0.05, 0.3, 0.5) + 0.1).abs() < 1e-6);
    }

    #[test]
    fn the_error_ms_reads_real_time_on_the_matched_beat_period() {
        // 0.1 own beats at a matched 120 BPM (leader 60 at k = 2, or leader 120 at
        // k = 1) is 50 ms of real time either way.
        assert!((phase_error_ms(0.1, 60.0, 2.0) - 50.0).abs() < 1e-4);
        assert!((phase_error_ms(0.1, 120.0, 1.0) - 50.0).abs() < 1e-4);
        // Half-time: leader 240 at k = 1/2 also matches 120 BPM.
        assert!((phase_error_ms(0.1, 240.0, 0.5) - 50.0).abs() < 1e-4);
        // The old leader-bpm basis would read 100 ms and 25 ms for the same real
        // 50 ms at k = 2 and k = 1/2.
        assert!((0.1f32 * 60_000.0 / 60.0 - 100.0).abs() < 1e-4);
    }

    #[test]
    fn the_latency_offset_maps_the_difference_onto_the_matched_beat_period() {
        // 20 ms at a matched 120 BPM is 0.04 beats, at any ratio.
        assert!(
            (latency_offset_beats(Duration::from_millis(20), Duration::ZERO, 120.0, 1.0) - 0.04)
                .abs()
                < 1e-6
        );
        assert!(
            (latency_offset_beats(Duration::from_millis(20), Duration::ZERO, 60.0, 2.0) - 0.04)
                .abs()
                < 1e-6
        );
        assert!(
            (latency_offset_beats(Duration::from_millis(20), Duration::ZERO, 240.0, 0.5) - 0.04)
                .abs()
                < 1e-6
        );
        // The leader's longer latency reads negative; equal latencies read zero (one
        // machine, same output chain: the compensation is a no-op).
        assert!(
            (latency_offset_beats(Duration::ZERO, Duration::from_millis(20), 120.0, 1.0) + 0.04)
                .abs()
                < 1e-6
        );
        assert_eq!(
            latency_offset_beats(
                Duration::from_millis(20),
                Duration::from_millis(20),
                120.0,
                1.0
            ),
            0.0
        );
    }

    #[test]
    fn the_scaled_target_wraps_into_the_own_phase() {
        assert_eq!(scaled_phase_target(0.5, 2.0), 0.0);
        assert_eq!(scaled_phase_target(0.5, 0.5), 0.25);
        assert!((scaled_phase_target(0.75, 2.0) - 0.5).abs() < 1e-6);
        assert_eq!(scaled_phase_target(0.3, 1.0), 0.3);
    }

    #[test]
    fn leader_phase_extrapolates_only_while_playing() {
        let now = Instant::now();
        let mut peer = SyncPeer {
            id: "p".into(),
            name: "p".into(),
            bpm: Some(120.0),
            phase: 0.0,
            at: now - Duration::from_millis(500),
            transport: PeerTransport::Playing,
            output_latency: Duration::ZERO,
            follows: None,
        };
        // 500 ms at 120 BPM is exactly one beat: back to phase 0.
        let phase = leader_phase_now(&peer, now).unwrap();
        assert!(phase.abs() < 1e-6 || (phase - 1.0).abs() < 1e-6, "{phase}");
        peer.transport = PeerTransport::Paused;
        assert!(leader_phase_now(&peer, now).is_none());
        peer.transport = PeerTransport::Playing;
        peer.bpm = None;
        assert!(leader_phase_now(&peer, now).is_none());
    }

    #[test]
    fn hold_rate_offsets_against_the_error_and_clamps() {
        assert_eq!(hold_rate(1.0, 0.0), 1.0);
        // Own ahead by 0.02 beats: slow down 1% so the leader catches up.
        assert!((hold_rate(1.0, 0.02) - 0.99).abs() < 1e-6);
        // Own behind: speed up.
        assert!((hold_rate(1.0, -0.02) - 1.01).abs() < 1e-6);
        // Beyond the offset bound it clamps.
        assert!((hold_rate(1.0, 1.0) - 0.95).abs() < 1e-6);
        assert!((hold_rate(1.0, -1.0) - 1.05).abs() < 1e-6);
        // And to the port's rate range.
        assert_eq!(hold_rate(MAX_RATE, -1.0), MAX_RATE);
        assert_eq!(hold_rate(MIN_RATE, 1.0), MIN_RATE);
    }

    #[test]
    fn cycle_check_walks_the_follow_chain() {
        let peer = |id: &str, follows: Option<&str>| SyncPeer {
            id: id.into(),
            name: id.into(),
            bpm: Some(120.0),
            phase: 0.0,
            at: Instant::now(),
            transport: PeerTransport::Playing,
            output_latency: Duration::ZERO,
            follows: follows.map(str::to_owned),
        };
        let mut peers = HashMap::new();
        peers.insert("a".into(), peer("a", Some("b")));
        peers.insert("b".into(), peer("b", Some("me")));
        peers.insert("c".into(), peer("c", None));
        // a follows b follows me: following a closes the cycle.
        assert!(closes_cycle(&peers, "me", "a"));
        // Following b directly also closes it (b follows me).
        assert!(closes_cycle(&peers, "me", "b"));
        // c follows nobody: fine.
        assert!(!closes_cycle(&peers, "me", "c"));
        // Following yourself is a cycle.
        assert!(closes_cycle(&peers, "me", "me"));
    }

    #[test]
    fn predicted_frame_extrapolates_only_while_playing() {
        let now = Instant::now();
        let sample = Some((Frame(1000), now - Duration::from_millis(100)));
        // 100 ms at rate 2.0 and 44.1 kHz: 8820 source frames on.
        let f = predicted_frame(sample, Frame(0), true, 2.0, 44_100, now);
        assert!((f as i64 - 9820).abs() <= 1, "{f}");
        // Paused: the parked position, no extrapolation.
        assert_eq!(
            predicted_frame(sample, Frame(77), false, 2.0, 44_100, now),
            77
        );
        // No sample yet: the parked position.
        assert_eq!(predicted_frame(None, Frame(77), true, 2.0, 44_100, now), 77);
    }
}

//! Player sync between instances (ADR-0053): the session state, the phase math and the
//! control law. The `App` methods that drive the subsystem live in `app.rs`, as with the
//! other subsystems; this module holds the state struct and the pure helpers so the math
//! is unit-testable without the app.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use sb_core::{
    Basis, Frame, MAX_RATE, MIN_RATE, PeerTransport, PhaseState, SyncPeer, TempoReading,
};

use crate::hold;

/// How often the core publishes its own sync state (ADR-0053 heartbeat cadence).
pub(crate) const PUBLISH_EVERY: Duration = Duration::from_millis(100);
/// How often the phase control loop runs.
pub(crate) const CONTROL_EVERY: Duration = Duration::from_millis(50);
/// A phase error within this many milliseconds counts as locked (mockup D6).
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
    /// The rate to revert to on unfollow (ADR-0047 revert pattern): the rate held when
    /// the follow started.
    pub held_rate: f32,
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
}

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
            held_rate: 1.0,
            mode: PhaseState::Hidden,
            phase_ms: None,
            own_pos: None,
            next_publish: None,
            next_control: None,
        }
    }
}

/// A usable beat grid at a source frame (ADR-0040's rate-independent formula): the source
/// tempo, the phase within the beat, and the grid geometry the align math needs.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct Grid {
    /// Source tempo (BPM) of the span at the playhead.
    pub bpm: f32,
    /// Phase within the beat at the sampled frame, `0.0..1.0`.
    pub phase: f32,
    /// Source frame of the grid's beat zero.
    pub origin: f32,
    /// Source frames per beat.
    pub period: f32,
}

/// The beat grid at source frame `at` (ADR-0034/0040): the confident Signal reading's map
/// span there, with its grid. `None` when no usable grid exists — sync is unavailable for
/// the track then (a name-only BPM reading has no grid origin to phase against).
pub(crate) fn grid_at(readings: &[TempoReading], at: u64, sample_rate: u32) -> Option<Grid> {
    let signal = readings.iter().find(|r| r.tempo.basis == Basis::Signal)?;
    let span = signal.tempo.map.as_ref()?.at(at)?;
    let beat = span.beat?;
    if span.confidence < hold::MIN_CONFIDENCE
        || beat.confidence < hold::MIN_CONFIDENCE
        || !span.bpm.is_finite()
        || span.bpm <= 0.0
        || sample_rate == 0
    {
        return None;
    }
    let period = 60.0 / span.bpm * sample_rate as f32;
    let origin = span.start as f32 + beat.offset;
    let phase = (at as f32 - origin).rem_euclid(period) / period;
    Some(Grid {
        bpm: span.bpm,
        phase,
        origin,
        period,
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

/// The jump-align seek target (ADR-0053): the nearest frame whose phase equals `target`,
/// clamped to the file's valid matches (never to a frame with the wrong phase). Seeking
/// there puts both players in phase at once; at a matched tempo they then stay in phase,
/// so the next beat boundary arrives together.
pub(crate) fn align_frame(from: Frame, target: f32, grid: &Grid, frames: u64) -> Frame {
    let base = grid.origin + target.rem_euclid(1.0) * grid.period;
    let raw = (from.0 as f32 - base) / grid.period;
    // Clamp the period index to the matches inside the file, so the result always has
    // the target phase instead of clamping to a frame with the wrong one.
    let k_min = ((0.0 - base) / grid.period).ceil();
    let k_max = ((frames as f32 - base) / grid.period).floor();
    let k = raw.round().clamp(k_min, k_max);
    Frame((base + k * grid.period).round().clamp(0.0, frames as f32) as u64)
}

/// The rate the phase hold applies (ADR-0053): the tempo-match rate plus a proportional
/// offset from the wrapped phase error in beats, clamped to the offset bound and the
/// port's rate range. The error is own minus leader, so a positive error (own ahead)
/// slows down and lets the leader catch up.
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
                    }],
                })),
            },
            confidence: Some(1.0),
        }
    }

    #[test]
    fn grid_phase_is_rate_independent_and_wraps() {
        // 120 BPM at 48 kHz: 24000 source frames per beat, grid origin at frame 1000.
        let readings = [reading(120.0, 1000, 0.0)];
        let grid = grid_at(&readings, 1000 + 6000, 48_000).unwrap();
        assert_eq!(grid.bpm, 120.0);
        assert_eq!(grid.phase, 0.25, "quarter beat in");
        assert_eq!(grid.period, 24000.0);
        assert_eq!(grid.origin, 1000.0);
        // Past the beat, the phase wraps.
        let grid = grid_at(&readings, 1000 + 24000 + 12000, 48_000).unwrap();
        assert_eq!(grid.phase, 0.5);
    }

    #[test]
    fn grid_requires_a_confident_signal_grid() {
        assert!(grid_at(&[], 0, 48_000).is_none());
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
                    }],
                })),
            },
            confidence: Some(1.0),
        };
        assert!(grid_at(&[no_grid], 0, 48_000).is_none());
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
                    }],
                })),
            },
            confidence: Some(1.0),
        };
        assert!(grid_at(&[weak], 0, 48_000).is_none());
    }

    #[test]
    fn wrap_beats_maps_to_the_nearest_side() {
        assert_eq!(wrap_beats(0.25), 0.25);
        assert_eq!(wrap_beats(0.75), -0.25);
        assert_eq!(wrap_beats(-0.75), 0.25);
        assert!((wrap_beats(1.1) - 0.1).abs() < 1e-6);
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
    fn align_frame_picks_the_nearest_matching_frame() {
        let grid = Grid {
            bpm: 120.0,
            phase: 0.0,
            origin: 1000.0,
            period: 24000.0,
        };
        // Target phase 0.25: matches sit at 1000 + 0.25 * 24000 + k * 24000 = 7000 + k*24000.
        assert_eq!(align_frame(Frame(1000), 0.25, &grid, 100_000), Frame(7000));
        // Already on a match: no jump.
        assert_eq!(align_frame(Frame(7000), 0.25, &grid, 100_000), Frame(7000));
        // Past it, the nearest match can be behind (half a beat back).
        assert_eq!(align_frame(Frame(8000), 0.25, &grid, 100_000), Frame(7000));
        assert_eq!(
            align_frame(Frame(20_000), 0.25, &grid, 100_000),
            Frame(31_000)
        );
        // Clamped to the file's valid matches, never to a wrong-phase frame.
        assert_eq!(
            align_frame(Frame(99_000), 0.25, &grid, 50_000),
            Frame(31_000)
        );
        // Target 0.9 from frame 0: the nearest valid match is ahead, not clamped to 0.
        assert_eq!(align_frame(Frame(0), 0.9, &grid, 100_000), Frame(22_600));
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

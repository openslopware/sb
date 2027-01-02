//! Player sync (ADR-0053): follow selection, cycle refusal, the phase control loop, the
//! transport rules and the heartbeat publish, driven through the real `App` with the fake
//! ports and the manual clock.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use sb_core::fakes::{PlayerCall, SyncPeersCall};
use sb_core::{
    Action, AdapterEvent, Basis, BeatPhase, Clock, FacetValue, Frame, Key, PeerTransport,
    PhaseState, Priority, Provenance, SyncPeer, Tempo, TempoMap, TempoSpan,
};

const FILES: &[&str] = &["a.wav"];
const FRAMES: u64 = 96_000;
const RATE: u32 = 48_000;
const OWN_ID: &str = "0000000000000001";
const LEADER_ID: &str = "aaaaaaaaaaaaaaaa";

/// A Signal tempo reading with a beat grid: 120 BPM, grid origin at frame 0.
fn emit_grid(h: &mut H, file: &str, bpm: f32) {
    h.sink.emit(AdapterEvent::FacetReady {
        path: path(file),
        value: FacetValue::Tempo(Tempo {
            bpm,
            basis: Basis::Signal,
            map: Some(Arc::new(TempoMap {
                spans: vec![TempoSpan {
                    start: 0,
                    bpm,
                    confidence: 1.0,
                    beat: Some(BeatPhase {
                        offset: 0.0,
                        confidence: 1.0,
                    }),
                    candidates: Vec::new(),
                }],
            })),
        }),
        provenance: Provenance {
            provider: "test".into(),
            version: "1".into(),
            confidence: Some(1.0),
        },
        priority: Priority::Interactive,
    });
    h.tick();
}

/// A loaded, playing file with the 120 BPM grid, parked at `frame`.
fn playing_at(frame: u64) -> H {
    let mut h = setup(FILES).build();
    h.play("a.wav");
    h.sink.emit(AdapterEvent::Loaded {
        path: path("a.wav"),
        frames: Some(FRAMES),
        sample_rate: RATE,
    });
    h.tick();
    emit_grid(&mut h, "a.wav", 120.0);
    h.player.set_position(Some(Frame(frame)));
    h.tick();
    h
}

fn leader(h: &H, bpm: f32, phase: f32, transport: PeerTransport) -> SyncPeer {
    SyncPeer {
        id: LEADER_ID.to_owned(),
        name: "studio".to_owned(),
        bpm: Some(bpm),
        phase,
        at: h.clock.now(),
        transport,
        output_latency: Duration::ZERO,
        follows: None,
    }
}

fn emit_peer(h: &mut H, peer: SyncPeer) {
    h.sink.emit(AdapterEvent::SyncPeerUpdated { peer });
    h.tick();
}

fn follow_calls(h: &H) -> Vec<SyncPeersCall> {
    h.sync
        .calls()
        .into_iter()
        .filter(|c| matches!(c, SyncPeersCall::Follow(_)))
        .collect()
}

fn rate_calls(h: &H) -> Vec<f32> {
    h.player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::SetRate(rate) => Some(rate),
            _ => None,
        })
        .collect()
}

/// The source frames per beat of the loaded file's grid.
fn period(bpm: f32) -> f32 {
    60.0 / bpm * RATE as f32
}

#[test]
fn the_pill_shows_off_and_the_popup_lists_peers() {
    let mut h = playing_at(0);
    assert_eq!(h.view().sync.pill, "sync: off");
    assert_eq!(h.view().sync.phase_state, PhaseState::Hidden);
    assert_eq!(
        h.view().sync.rows.len(),
        1,
        "only the None row before peers"
    );

    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    let mut other = leader(&h, 90.0, 0.5, PeerTransport::Paused);
    other.id = "bbbbbbbbbbbbbbbb".to_owned();
    other.name = "beta".to_owned();
    emit_peer(&mut h, other);

    h.act(Action::ToggleSyncPopup);
    h.tick();
    assert!(h.view().sync.popup);
    let labels: Vec<&str> = h
        .view()
        .sync
        .rows
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(
        labels,
        ["None (free rate)", "beta · bbbbbbbb", "studio · aaaaaaaa"],
        "peers sorted by name after the None row"
    );
    assert_eq!(h.view().sync.self_name, "test-host");
    assert_eq!(h.view().sync.self_id_short, "00000000");
}

#[test]
fn following_a_peer_records_the_choice_and_jump_aligns() {
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.5, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    assert_eq!(
        follow_calls(&h),
        [SyncPeersCall::Follow(Some(LEADER_ID.to_owned()))]
    );
    // Both play: the follow jump-aligns with one seek to the nearest phase match.
    let seeks: Vec<Frame> = h
        .player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Seek(frame) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(seeks.len(), 1, "one jump-align seek");
    // Leader phase 0.5 at 120 BPM: the match is half a beat from the grid origin.
    let expected = Frame((0.5 * period(120.0)).round() as u64);
    assert_eq!(seeks[0], expected);
    assert!(h.view().sync.pill.starts_with("sync: "));
    assert!(
        h.view().sync.rows.iter().any(|r| r.following),
        "the followed row is marked"
    );
}

#[test]
fn the_jump_align_lands_ahead_by_the_output_latency_difference() {
    // Own latency 20 ms against a zero-latency leader at 120 BPM: the hold rests 0.04
    // beats ahead (the own speaker hears everything 20 ms later), so the align seeks
    // there too (ADR-0053 decision 2).
    let mut h = playing_at(0);
    h.player.set_output_latency(Duration::from_millis(20));
    let peer = leader(&h, 120.0, 0.5, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    let seeks: Vec<Frame> = h
        .player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Seek(frame) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(seeks.len(), 1, "one jump-align seek");
    // Leader phase 0.5 plus the 0.04-beat latency offset, on the 24000-frame beat.
    let expected = Frame((0.54 * period(120.0)).round() as u64);
    assert_eq!(seeks[0], expected);
}

#[test]
fn a_cycle_is_refused_with_a_notice() {
    let mut h = playing_at(0);
    let mut peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    peer.follows = Some(OWN_ID.to_owned());
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    assert!(follow_calls(&h).is_empty(), "no follow call on a cycle");
    let notice = h.view().sync.notice.clone().expect("notice");
    assert!(notice.contains("cycle refused"), "{notice}");
    assert_eq!(h.view().sync.pill, "sync: off");
}

#[test]
fn unfollow_keeps_the_tempo_matched_rate() {
    let mut h = playing_at(0);
    // Leader at 150 BPM: the tempo match is a rate of 1.25 on our 120 BPM grid.
    let peer = leader(&h, 150.0, 0.0, PeerTransport::Paused);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();
    h.advance_ms(60);
    h.tick();
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 1.25).abs() < 1e-4),
        "tempo match applied while following: {rates:?}"
    );
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.25).abs() < 1e-4,
        "the follow moved the rate to the tempo-matched value"
    );
    h.player.take_calls();
    h.act(Action::SelectSyncPeer(None));
    assert_eq!(
        follow_calls(&h).last(),
        Some(&SyncPeersCall::Follow(None)),
        "the unfollow is broadcast"
    );
    assert_eq!(
        rate_calls(&h),
        [],
        "unfollow sets no rate: the tempo-matched rate is kept, not reverted"
    );
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.25).abs() < 1e-4,
        "the rate stays at the tempo-matched value after unfollow"
    );
    assert_eq!(h.view().sync.pill, "sync: off");
}

#[test]
fn a_manual_rate_change_breaks_the_follow() {
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.act(Action::SetRate(2.0));
    assert_eq!(
        follow_calls(&h).last(),
        Some(&SyncPeersCall::Follow(None)),
        "the manual rate change breaks the follow"
    );
    assert_eq!(h.view().sync.pill, "sync: off");
}

#[test]
fn a_paused_leader_suspends_the_phase_hold_but_keeps_the_tempo_match() {
    let mut h = playing_at(0);
    // Leader at 150 BPM: the tempo match is a rate of 1.25 on our 120 BPM grid.
    let peer = leader(&h, 150.0, 0.3, PeerTransport::Paused);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();
    h.advance_ms(60);
    h.tick();
    assert_eq!(h.view().sync.phase_state, PhaseState::Pending);
    assert_eq!(
        h.view().sync.phase_ms,
        None,
        "no phase error against a frozen leader"
    );
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 1.25).abs() < 1e-4),
        "tempo match applied without a phase offset: {rates:?}"
    );
    assert!(
        rates.iter().all(|r| (*r - 1.25).abs() < 1e-4),
        "no phase offset while the leader is paused: {rates:?}"
    );
}

#[test]
fn the_phase_hold_offsets_toward_the_leader_and_locks() {
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    // One control step: advance the clock, park the own position, and re-emit the
    // leader's heartbeat with its advanced phase — real heartbeats arrive at 10 Hz and
    // the fake player does not advance its position on its own. 60 ms at 120 BPM is
    // 0.12 beats; the grid period is 24000 frames at 48 kHz.
    let step = |h: &mut H, leader_phase: f32, own_frame: u64| {
        h.advance_ms(60);
        h.player.set_position(Some(Frame(own_frame)));
        let peer = leader(h, 120.0, leader_phase, PeerTransport::Playing);
        emit_peer(h, peer);
    };

    // In phase: own frame 2880 is phase 0.12, matching the leader's advanced phase.
    step(&mut h, 0.12, 2880);
    assert_eq!(h.view().sync.phase_state, PhaseState::Locked);
    assert!(rate_calls(&h).is_empty(), "no offset when in phase");

    // Own behind by 0.1 beat (phase 0.14 vs leader 0.24): speed up, clamped to +5%.
    step(&mut h, 0.24, 3360);
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 1.05).abs() < 1e-4),
        "speed up when behind: {rates:?}"
    );
    assert_eq!(h.view().sync.phase_state, PhaseState::Drifting);

    // Back in phase: own frame 8640 is phase 0.36, matching the leader.
    h.player.take_calls();
    step(&mut h, 0.36, 8640);
    assert_eq!(h.view().sync.phase_state, PhaseState::Locked);
    let ms = h.view().sync.phase_ms.expect("phase error shown");
    assert!(ms.abs() <= 10.0, "locked within the threshold: {ms}");
}

#[test]
fn the_phase_hold_compensates_the_output_latency_difference() {
    // ADR-0053 decision 2: latency differences map 1:1 into phase error. Own latency
    // 20 ms against a zero-latency leader at 120 BPM means the own speaker hears
    // everything 20 ms later, so the hold must run the own position-domain phase 0.04
    // beats AHEAD; with the position phases aligned, the compensated error reads
    // own-behind and the hold speeds up.
    let step = |h: &mut H, leader_phase: f32, own_frame: u64, leader_latency: Duration| {
        h.advance_ms(60);
        h.player.set_position(Some(Frame(own_frame)));
        let mut peer = leader(h, 120.0, leader_phase, PeerTransport::Playing);
        peer.output_latency = leader_latency;
        emit_peer(h, peer);
    };

    let mut h = playing_at(0);
    h.player.set_output_latency(Duration::from_millis(20));
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    // Position phases aligned (own frame 2880 is phase 0.12, matching the leader): the
    // compensated error is -0.04 beats = -20 ms, so the hold speeds up 2%.
    step(&mut h, 0.12, 2880, Duration::ZERO);
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 1.02).abs() < 1e-4),
        "speed up to lead by the latency: {rates:?}"
    );
    assert_eq!(h.view().sync.phase_state, PhaseState::Drifting);
    let ms = h.view().sync.phase_ms.expect("phase error shown");
    assert!(
        (ms + 20.0).abs() < 1.0,
        "the badge reads the compensated error: {ms}"
    );

    // The mirror image: a zero-latency follower against a 20 ms leader slows down.
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();
    step(&mut h, 0.12, 2880, Duration::from_millis(20));
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 0.98).abs() < 1e-4),
        "slow down against the leader's longer latency: {rates:?}"
    );
}

#[test]
fn the_own_play_press_starts_quantized_while_following() {
    let mut h = playing_at(0);
    // Pause, then follow a playing leader at phase 0.5.
    h.act(Action::TogglePlay);
    h.tick();
    let peer = leader(&h, 120.0, 0.5, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    h.act(Action::TogglePlay);
    let calls = h.player.calls();
    let seek_at = calls.iter().position(|c| matches!(c, PlayerCall::Seek(_)));
    let play_at = calls.iter().position(|c| matches!(c, PlayerCall::Play));
    assert!(
        seek_at.zip(play_at).is_some_and(|(s, p)| s < p),
        "the silent seek precedes play: {calls:?}"
    );
}

#[test]
fn a_lost_leader_keeps_the_follow_and_shows_lost() {
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.sink.emit(AdapterEvent::SyncPeerLost {
        id: LEADER_ID.to_owned(),
    });
    h.tick();
    assert_eq!(h.view().sync.phase_state, PhaseState::Lost);
    assert!(
        h.view().sync.pill.starts_with("sync: ?"),
        "{}",
        h.view().sync.pill
    );
    assert!(
        follow_calls(&h)
            .iter()
            .all(|c| *c != SyncPeersCall::Follow(None)),
        "the follow relation is kept"
    );
}

#[test]
fn the_own_heartbeat_is_published_at_the_cadence() {
    let mut h = playing_at(0);
    h.sync.take_calls();
    h.advance_ms(100);
    h.tick();
    let publishes: Vec<_> = h
        .sync
        .take_calls()
        .into_iter()
        .filter(|c| matches!(c, SyncPeersCall::Publish(_)))
        .collect();
    assert_eq!(publishes.len(), 1, "one publish per cadence window");
    let SyncPeersCall::Publish(own) = &publishes[0] else {
        panic!("expected a publish")
    };
    assert_eq!(own.bpm, Some(120.0), "the effective BPM at rate 1.0");
    assert_eq!(own.transport, PeerTransport::Playing);

    // Inside the cadence window nothing new is published.
    h.advance_ms(50);
    h.tick();
    assert!(
        h.sync
            .take_calls()
            .iter()
            .all(|c| !matches!(c, SyncPeersCall::Publish(_))),
        "throttled inside the window"
    );
}

#[test]
fn the_own_heartbeat_publishes_the_measured_output_latency() {
    // ADR-0053 decision 2: the heartbeat carries the player's measured playhead-to-
    // speaker latency, not the zero workaround.
    let mut h = playing_at(0);
    h.player.set_output_latency(Duration::from_millis(20));
    h.sync.take_calls();
    h.advance_ms(100);
    h.tick();
    let publishes: Vec<_> = h
        .sync
        .take_calls()
        .into_iter()
        .filter(|c| matches!(c, SyncPeersCall::Publish(_)))
        .collect();
    let SyncPeersCall::Publish(own) = &publishes[0] else {
        panic!("expected a publish")
    };
    assert_eq!(own.output_latency, Duration::from_millis(20));
}

#[test]
fn the_popup_keyboard_follows_and_closes() {
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::ToggleSyncPopup);
    h.tick();
    h.press(Key::Down);
    h.press(Key::Enter);
    h.tick();
    assert!(
        follow_calls(&h).contains(&SyncPeersCall::Follow(Some(LEADER_ID.to_owned()))),
        "Enter on the highlighted peer follows it"
    );
    assert!(!h.view().sync.popup, "selecting closes the popup");

    h.act(Action::ToggleSyncPopup);
    h.tick();
    h.press(Key::Esc);
    h.tick();
    assert!(!h.view().sync.popup, "Esc closes the popup");
}

#[test]
fn a_mutual_follow_is_broken_once_the_heartbeats_reveal_it() {
    let mut h = playing_at(0);
    // The leader's first heartbeats carry no follow target, so the follow is accepted.
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    assert_eq!(
        follow_calls(&h).last(),
        Some(&SyncPeersCall::Follow(Some(LEADER_ID.to_owned())))
    );

    // The leader's next heartbeat reveals it follows us: the cycle is broken.
    let mut mutual = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    mutual.follows = Some(OWN_ID.to_owned());
    emit_peer(&mut h, mutual);
    assert_eq!(
        follow_calls(&h).last(),
        Some(&SyncPeersCall::Follow(None)),
        "the mutual follow is broken once revealed"
    );
    let notice = h.view().sync.notice.clone().expect("notice");
    assert!(notice.contains("cycle refused"), "{notice}");
    assert_eq!(h.view().sync.pill, "sync: off");
}

#[test]
fn confirming_the_followed_row_toggles_the_follow_off() {
    let mut h = playing_at(0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    // Confirming the already-followed row unfollows instead of re-aligning.
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    assert_eq!(
        follow_calls(&h).last(),
        Some(&SyncPeersCall::Follow(None)),
        "the second confirm toggles off"
    );
    assert!(
        h.player
            .calls()
            .iter()
            .all(|c| !matches!(c, PlayerCall::Seek(_))),
        "no second jump-align seek"
    );
    assert_eq!(h.view().sync.pill, "sync: off");
}

#[test]
fn the_own_phase_prediction_advances_between_position_samples() {
    // Regression: re-stamping the same position() reading every tick froze the
    // prediction between output-callback boundaries and jumped a whole chunk at each
    // one. The prediction must extrapolate from the last CHANGED sample.
    let mut h = playing_at(0);
    h.sync.take_calls();
    // No new position sample: the prediction advances with the clock.
    h.advance_ms(100);
    h.tick();
    let publishes: Vec<_> = h
        .sync
        .take_calls()
        .into_iter()
        .filter_map(|c| match c {
            SyncPeersCall::Publish(own) => Some(own),
            _ => None,
        })
        .collect();
    let own = publishes.last().expect("a publish");
    // 100 ms at rate 1.0 and 48 kHz from frame 0: 4800 frames = phase 0.2 at 120 BPM.
    assert!(
        (own.phase - 0.2).abs() < 0.02,
        "prediction advanced between samples: phase {}",
        own.phase
    );
}

/// A playing setup with custom settings (the shared playing_at uses defaults).
fn playing_with(settings: sb_core::Settings, frame: u64) -> H {
    let mut h = setup(FILES).settings(settings).build();
    h.play("a.wav");
    h.sink.emit(AdapterEvent::Loaded {
        path: path("a.wav"),
        frames: Some(FRAMES),
        sample_rate: RATE,
    });
    h.tick();
    emit_grid(&mut h, "a.wav", 120.0);
    h.player.set_position(Some(Frame(frame)));
    h.tick();
    h
}

/// A held loop kept as loop points via LoopHeld, with a 3-beat hold width.
fn keep_hold_loop(h: &mut H, fraction: f64) {
    h.act(Action::ScrubHold(fraction));
    h.tick();
    h.act(Action::LoopHeld);
    h.tick();
}

#[test]
fn loop_points_snap_to_the_beat_grid_while_following() {
    let settings = sb_core::Settings {
        scrub_loop_unit: sb_core::LoopUnit::Beats,
        scrub_loop_beats: 3.0,
        ..sb_core::Settings::default()
    };
    let mut h = playing_with(settings, 0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));

    // A hold loop at a non-beat-aligned pointer, kept as the file's loop points.
    keep_hold_loop(&mut h, 0.53);
    let region = h
        .view()
        .now_playing
        .as_ref()
        .and_then(|np| np.loop_region)
        .expect("loop region in effect");
    // 120 BPM at 48 kHz: beats every 24000 frames from origin 0.
    assert_eq!(
        region.start().0 % 24000,
        0,
        "start snapped to a beat: {region:?}"
    );
    assert_eq!(
        region.end().0 % 24000,
        0,
        "end snapped to a beat: {region:?}"
    );
    assert!(region.end() > region.start(), "{region:?}");
}

#[test]
fn resume_while_following_and_looping_stays_inside_the_loop() {
    let settings = sb_core::Settings {
        scrub_loop_unit: sb_core::LoopUnit::Beats,
        scrub_loop_beats: 3.0,
        ..sb_core::Settings::default()
    };
    let mut h = playing_with(settings, 0);
    let peer = leader(&h, 120.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    keep_hold_loop(&mut h, 0.53);
    let region = h
        .view()
        .now_playing
        .as_ref()
        .and_then(|np| np.loop_region)
        .expect("loop region in effect");

    // Pause, let the leader advance, then resume: the quantized start seek must land
    // inside the loop region, not escape it.
    h.act(Action::TogglePlay);
    h.tick();
    h.advance_ms(500);
    h.player.take_calls();
    h.act(Action::TogglePlay);
    let seeks: Vec<Frame> = h
        .player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Seek(frame) => Some(frame),
            _ => None,
        })
        .collect();
    let to = *seeks.last().expect("a resume seek");
    assert!(
        to >= region.start() && to < region.end(),
        "resume seek {to:?} inside loop {region:?}"
    );
}

#[test]
fn offbeat_shifts_the_published_phase_by_half_a_beat() {
    let mut h = playing_at(0);
    // Pause so the phase is frozen at frame 0 (phase 0.0 on the unshifted grid).
    h.act(Action::TogglePlay);
    h.tick();
    h.sync.take_calls();
    h.advance_ms(100);
    h.tick();
    let last_publish = |h: &H| {
        h.sync
            .calls()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                SyncPeersCall::Publish(own) => Some(own.phase),
                _ => None,
            })
            .expect("a publish")
    };
    let plain = last_publish(&h);
    assert!(plain.abs() < 0.01, "paused at frame 0: phase {plain}");

    h.act(Action::ToggleOffbeat);
    h.tick();
    h.advance_ms(100);
    h.tick();
    let shifted = last_publish(&h);
    let diff = (shifted - plain).rem_euclid(1.0);
    assert!(
        (diff - 0.5).abs() < 0.01,
        "offbeat shifts the published phase by half a beat: {plain} -> {shifted}"
    );
}

/// The tempo match of a paused leader at `bpm` against the 120 BPM grid: the rate the
/// control loop applies, through the real App.
fn matched_rate(bpm: f32) -> f32 {
    let mut h = playing_at(0);
    let peer = leader(&h, bpm, 0.0, PeerTransport::Paused);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();
    h.advance_ms(60);
    h.tick();
    h.view().now_playing.as_ref().unwrap().rate
}

#[test]
fn the_tempo_match_picks_the_closest_metrical_ratio() {
    // Ratio-aware matching (ADR-0053 decision 4 amendment 2027-01-02): the leader is
    // heard at the closest of 1:1, half-time and double-time, not forced 1:1.
    // Half-time leader: the track keeps its natural rate (old forced match: 0.5).
    assert!((matched_rate(60.0) - 1.0).abs() < 1e-4, "60 over 120");
    // Double-time leader: likewise (old forced match: 2.0).
    assert!((matched_rate(240.0) - 1.0).abs() < 1e-4, "240 over 120");
    // In between, the plain 1:1 match wins.
    assert!((matched_rate(90.0) - 0.75).abs() < 1e-4, "90 over 120");
    assert!((matched_rate(150.0) - 1.25).abs() < 1e-4, "150 over 120");
    // 200 is closer to the grid at half-time (100 vs 120) than 1:1 (200 vs 120).
    assert!(
        (matched_rate(200.0) - 100.0 / 120.0).abs() < 1e-4,
        "200 over 120"
    );
    // Tie at 160 (equidistant at k = 1 and k = 1/2): breaks toward k = 1.
    assert!(
        (matched_rate(160.0) - 160.0 / 120.0).abs() < 1e-4,
        "160 over 120 tie"
    );
}

#[test]
fn the_tempo_match_clamp_interacts_with_the_ratio_choice() {
    // 30 over 120: double-time gives 60, rate 0.5 — feasible, where the old forced
    // 1:1 match clamped to MIN_RATE (0.25).
    assert!((matched_rate(30.0) - 0.5).abs() < 1e-4, "30 over 120");
    // No candidate rate inside the port range: all clamp to the same bound.
    assert!((matched_rate(1000.0) - 4.0).abs() < 1e-4, "1000 over 120");
    assert!((matched_rate(10.0) - 0.25).abs() < 1e-4, "10 over 120");
}

/// Steps the phase control loop once: 60 ms on, the own position parked at `frame`,
/// the leader's heartbeat re-emitted at `leader_phase`.
fn step(h: &mut H, bpm: f32, leader_phase: f32, frame: u64) {
    h.advance_ms(60);
    h.player.set_position(Some(Frame(frame)));
    let peer = leader(h, bpm, leader_phase, PeerTransport::Playing);
    emit_peer(h, peer);
}

#[test]
fn the_phase_hold_tracks_the_k_scaled_leader_phase_double_time() {
    // Leader at 60 BPM against the 120 BPM grid: k = 2, match rate 1.0. The own
    // phase advances two own beats per leader beat; the ratio-aware error stays at
    // zero instead of sawtoothing.
    let mut h = playing_at(0);
    let peer = leader(&h, 60.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    // In step: 60 ms is 0.12 own beats (frame 2880) and 0.06 leader beats.
    for (frame, leader_phase) in [(2880, 0.06), (5760, 0.12), (8640, 0.18)] {
        step(&mut h, 60.0, leader_phase, frame);
        assert_eq!(h.view().sync.phase_state, PhaseState::Locked, "{frame}");
        let ms = h.view().sync.phase_ms.expect("phase error shown");
        assert!(ms.abs() <= 10.0, "in step at {frame}: {ms} ms");
    }
    assert!(
        rate_calls(&h).iter().all(|r| (*r - 1.0).abs() < 1e-4),
        "no offset when in step: {:?}",
        rate_calls(&h)
    );

    // Own behind by 0.1 own beats (phase 0.38 against the locked 0.48): speed up,
    // clamped to +5%, and the error reads real time on the matched 120 BPM period.
    h.player.take_calls();
    step(&mut h, 60.0, 0.24, 9120);
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 1.05).abs() < 1e-4),
        "speed up when behind at k = 2: {rates:?}"
    );
    assert_eq!(h.view().sync.phase_state, PhaseState::Drifting);
    let ms = h.view().sync.phase_ms.expect("phase error shown");
    assert!((ms + 50.0).abs() < 1.0, "0.1 own beats at 120 BPM: {ms} ms");

    // The hold converges: integrate the own position at the applied rate while the
    // leader advances; the error decays to locked within a few time constants.
    let mut frame = 9120u64;
    let mut leader_phase = 0.24f32;
    for _ in 0..200 {
        h.advance_ms(60);
        let rate = h.view().now_playing.as_ref().unwrap().rate;
        frame += (0.06 * rate * 48_000.0) as u64;
        leader_phase = (leader_phase + 0.06) % 1.0;
        h.player.set_position(Some(Frame(frame)));
        let peer = leader(&h, 60.0, leader_phase, PeerTransport::Playing);
        emit_peer(&mut h, peer);
    }
    assert_eq!(
        h.view().sync.phase_state,
        PhaseState::Locked,
        "the hold converged at k = 2"
    );
    let ms = h.view().sync.phase_ms.expect("phase error shown");
    assert!(ms.abs() <= 10.0, "converged: {ms} ms");
}

#[test]
fn the_phase_hold_tracks_the_k_scaled_leader_phase_half_time() {
    // Leader at 240 BPM against the 120 BPM grid: k = 1/2, match rate 1.0. One own
    // beat per two leader beats; the parity-safe error stays at zero across the
    // leader's phase wraps.
    let mut h = playing_at(0);
    let peer = leader(&h, 240.0, 0.0, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    // In step: 60 ms is 0.12 own beats (frame 2880) and 0.24 leader beats.
    for (frame, leader_phase) in [(2880, 0.24), (5760, 0.48), (8640, 0.72), (11520, 0.96)] {
        step(&mut h, 240.0, leader_phase, frame);
        assert_eq!(h.view().sync.phase_state, PhaseState::Locked, "{frame}");
        let ms = h.view().sync.phase_ms.expect("phase error shown");
        assert!(ms.abs() <= 10.0, "in step at {frame}: {ms} ms");
    }
    assert!(
        rate_calls(&h).iter().all(|r| (*r - 1.0).abs() < 1e-4),
        "no offset when in step: {:?}",
        rate_calls(&h)
    );

    // Own behind by 0.1 own beats (phase 0.50 against the locked 0.60, the leader
    // having wrapped to 0.20): speed up.
    h.player.take_calls();
    step(&mut h, 240.0, 0.20, 12000);
    let rates = rate_calls(&h);
    assert!(
        rates.iter().any(|r| (*r - 1.05).abs() < 1e-4),
        "speed up when behind at k = 1/2: {rates:?}"
    );
    assert_eq!(h.view().sync.phase_state, PhaseState::Drifting);
    let ms = h.view().sync.phase_ms.expect("phase error shown");
    assert!((ms + 50.0).abs() < 1.0, "0.1 own beats at 120 BPM: {ms} ms");

    // The hold converges across the leader's phase wraps.
    let mut frame = 12000u64;
    let mut leader_phase = 0.20f32;
    for _ in 0..200 {
        h.advance_ms(60);
        let rate = h.view().now_playing.as_ref().unwrap().rate;
        frame += (0.06 * rate * 48_000.0) as u64;
        leader_phase = (leader_phase + 0.24) % 1.0;
        h.player.set_position(Some(Frame(frame)));
        let peer = leader(&h, 240.0, leader_phase, PeerTransport::Playing);
        emit_peer(&mut h, peer);
    }
    assert_eq!(
        h.view().sync.phase_state,
        PhaseState::Locked,
        "the hold converged at k = 1/2"
    );
    let ms = h.view().sync.phase_ms.expect("phase error shown");
    assert!(ms.abs() <= 10.0, "converged: {ms} ms");
}

#[test]
fn jump_align_lands_on_the_k_scaled_target() {
    // Double-time (leader 60, k = 2): leader phase 0.5 targets own phase 0.0 — the
    // nearest beat boundary, not the old 1:1 half-beat target.
    let mut h = playing_at(6000);
    let peer = leader(&h, 60.0, 0.5, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    let seeks: Vec<Frame> = h
        .player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Seek(frame) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(seeks, [Frame(0)], "k = 2 jump-align target");

    // Half-time (leader 240, k = 1/2): leader phase 0.5 targets own phase 0.25.
    let mut h = playing_at(0);
    let peer = leader(&h, 240.0, 0.5, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    let seeks: Vec<Frame> = h
        .player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Seek(frame) => Some(frame),
            _ => None,
        })
        .collect();
    assert_eq!(seeks, [Frame(6000)], "k = 1/2 jump-align target");
}

#[test]
fn quantized_start_lands_on_the_k_scaled_target() {
    // Paused at frame 6000, following a double-time leader at phase 0.5: the silent
    // seek targets own phase 0.0 (nearest beat boundary), then playback starts.
    let mut h = playing_at(6000);
    h.act(Action::TogglePlay);
    h.tick();
    let peer = leader(&h, 60.0, 0.5, PeerTransport::Playing);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.player.take_calls();

    h.act(Action::TogglePlay);
    let calls = h.player.calls();
    let seek_at = calls.iter().position(|c| matches!(c, PlayerCall::Seek(_)));
    let play_at = calls.iter().position(|c| matches!(c, PlayerCall::Play));
    assert!(
        seek_at.zip(play_at).is_some_and(|(s, p)| s < p),
        "the silent seek precedes play: {calls:?}"
    );
    let seek = calls.iter().find_map(|c| match c {
        PlayerCall::Seek(frame) => Some(*frame),
        _ => None,
    });
    assert_eq!(seek, Some(Frame(0)), "k = 2 quantized-start target");
}

#[test]
fn unfollow_after_a_ratio_match_keeps_the_rate() {
    // The PR #17 keep-rate semantics hold at k != 1 too: unfollowing a half-time
    // leader keeps the matched rate instead of reverting.
    let mut h = playing_at(0);
    let peer = leader(&h, 60.0, 0.0, PeerTransport::Paused);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.advance_ms(60);
    h.tick();
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.0).abs() < 1e-4,
        "the half-time match keeps the natural rate"
    );
    // A 1:1 match at a non-natural rate, then unfollow: the rate stays.
    let mut h = playing_at(0);
    let peer = leader(&h, 90.0, 0.0, PeerTransport::Paused);
    emit_peer(&mut h, peer);
    h.act(Action::SelectSyncPeer(Some(LEADER_ID.to_owned())));
    h.advance_ms(60);
    h.tick();
    assert!((h.view().now_playing.as_ref().unwrap().rate - 0.75).abs() < 1e-4);
    h.player.take_calls();
    h.act(Action::SelectSyncPeer(None));
    assert_eq!(rate_calls(&h), [], "unfollow sets no rate");
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 0.75).abs() < 1e-4,
        "the matched rate is kept after unfollow"
    );
}

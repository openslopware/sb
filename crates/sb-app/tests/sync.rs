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

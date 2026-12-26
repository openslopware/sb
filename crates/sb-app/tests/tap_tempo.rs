mod common;

use common::*;
use sb_core::fakes::PlayerCall;
use sb_core::{Action, AdapterEvent, Basis, FacetValue, Key, Modal, Priority, Provenance, Tempo};

const FILES: &[&str] = &["a.wav", "b.wav"];

fn playing() -> H {
    let mut h = setup(FILES).build();
    h.play("a.wav");
    h
}

/// The tap-tempo modal's data, panicking when another modal or none is shown.
fn tap_modal(h: &H) -> (usize, Option<f32>, Option<f32>, Option<f32>) {
    let Some(Modal::TapTempo {
        taps,
        tapped_bpm,
        track_bpm,
        rate,
        ..
    }) = &h.view().modal
    else {
        panic!("no tap-tempo modal: {:?}", h.view().modal);
    };
    (*taps, *tapped_bpm, *track_bpm, *rate)
}

/// Emits a confident Signal tempo reading for a.wav.
fn track_tempo(h: &mut H, bpm: f32) {
    h.sink.emit(AdapterEvent::FacetReady {
        path: path("a.wav"),
        value: FacetValue::Tempo(Tempo {
            bpm,
            basis: Basis::Signal,
            map: None,
        }),
        provenance: Provenance {
            provider: "test".into(),
            version: "1".into(),
            confidence: Some(0.9),
        },
        priority: Priority::Interactive,
    });
    h.tick();
}

/// Opens the modal and taps at `offsets` milliseconds from now.
fn open_and_tap(h: &mut H, offsets_ms: &[u64]) {
    h.ch('t');
    let mut last = 0;
    for &ms in offsets_ms {
        h.advance_ms(ms - last);
        h.ch('t');
        last = ms;
    }
}

#[test]
fn t_opens_the_modal_without_counting_a_tap() {
    let mut h = playing();
    h.ch('t');
    let (taps, tapped_bpm, ..) = tap_modal(&h);
    assert_eq!(taps, 0, "the opening press only opens");
    assert_eq!(tapped_bpm, None);
}

#[test]
fn taps_estimate_the_tempo_from_their_intervals() {
    let mut h = playing();
    open_and_tap(&mut h, &[0, 500]);
    let (taps, tapped_bpm, ..) = tap_modal(&h);
    assert_eq!(taps, 2);
    assert_eq!(tapped_bpm, Some(120.0));
}

#[test]
fn a_repeat_close_tap_is_ignored() {
    let mut h = playing();
    open_and_tap(&mut h, &[0, 50]);
    let (taps, ..) = tap_modal(&h);
    assert_eq!(taps, 1, "50 ms apart is a key repeat, not a tap");
}

#[test]
fn a_long_gap_restarts_the_series() {
    let mut h = playing();
    open_and_tap(&mut h, &[0, 500]);
    h.advance_ms(3_000);
    h.ch('t');
    let (taps, tapped_bpm, ..) = tap_modal(&h);
    assert_eq!(taps, 1, "the gap started a new series");
    assert_eq!(tapped_bpm, None);
}

#[test]
fn enter_applies_the_matching_rate_and_closes() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    open_and_tap(&mut h, &[0, 500]);
    let (.., track_bpm, rate) = tap_modal(&h);
    assert_eq!(track_bpm, Some(100.0));
    assert_eq!(rate, Some(1.2), "120 tapped over 100 track");
    h.player.take_calls();
    h.press(Key::Enter);
    let calls = h.player.take_calls();
    let [PlayerCall::SetRate(rate)] = calls.as_slice() else {
        panic!("expected one SetRate, got {calls:?}");
    };
    assert!((rate - 1.2).abs() < 1e-6, "rate {rate}");
    assert!(h.view().modal.is_none(), "Enter closes the modal");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        *rate,
        "the fader mirrors the applied rate"
    );
}

#[test]
fn enter_without_an_estimate_closes_without_applying() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    h.ch('t');
    h.ch('t');
    h.player.take_calls();
    h.press(Key::Enter);
    assert_eq!(h.player.take_calls(), [], "one tap estimates nothing");
    assert!(h.view().modal.is_none());
}

#[test]
fn enter_without_a_track_tempo_closes_without_applying() {
    let mut h = playing();
    open_and_tap(&mut h, &[0, 500]);
    let (.., track_bpm, rate) = tap_modal(&h);
    assert_eq!(track_bpm, None);
    assert_eq!(rate, None);
    h.player.take_calls();
    h.press(Key::Enter);
    assert_eq!(h.player.take_calls(), [], "no track tempo, no rate");
    assert!(h.view().modal.is_none());
}

#[test]
fn esc_closes_without_applying() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    open_and_tap(&mut h, &[0, 500]);
    h.player.take_calls();
    h.press(Key::Esc);
    assert_eq!(h.player.take_calls(), []);
    assert!(h.view().modal.is_none());
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
}

#[test]
fn the_applied_rate_clamps_to_the_port_range() {
    let mut h = playing();
    track_tempo(&mut h, 60.0);
    open_and_tap(&mut h, &[0, 100]);
    let (.., rate) = tap_modal(&h);
    assert_eq!(rate, Some(4.0), "600 tapped over 60 track clamps");
    h.player.take_calls();
    h.press(Key::Enter);
    assert_eq!(h.player.take_calls(), [PlayerCall::SetRate(4.0)]);
}

#[test]
fn taps_outside_the_modal_are_not_counted() {
    let mut h = playing();
    h.ch('t');
    h.press(Key::Esc);
    h.ch('t');
    let (taps, ..) = tap_modal(&h);
    assert_eq!(taps, 0, "reopening starts a fresh series");
}

#[test]
fn the_loop_key_and_transport_keys_leave_the_modal_alone() {
    let mut h = playing();
    h.ch('t');
    h.player.take_calls();
    h.press(Key::Space);
    assert_eq!(
        h.player.take_calls(),
        [],
        "the modal context takes all keyboard input"
    );
    assert!(matches!(h.view().modal, Some(Modal::TapTempo { .. })));
    h.act(Action::Cancel);
    assert!(h.view().modal.is_none());
}

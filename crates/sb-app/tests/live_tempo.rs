//! The tempo pane's Ext source and the auto-apply flag (ADR-0044, ADR-0047 amendment; a pane
//! inside the player region since ADR-0047, formerly the tap-tempo modal).

mod common;

use common::*;
use sb_core::fakes::LiveInputCall;
use sb_core::{Action, AdapterEvent, Key, LivePeak, Pane, TempoSource};

const FILES: &[&str] = &["a.wav", "b.wav"];

fn playing() -> H {
    let mut h = setup(FILES).build();
    h.play("a.wav");
    h
}

/// Emits one capture-waveform bucket and processes it.
fn level(h: &mut H, min: f32, max: f32) {
    h.sink.emit(AdapterEvent::LiveInputLevel { min, max });
    h.tick();
}

/// Emits one detected tempo reading and processes it.
fn reading(h: &mut H, bpm: f32, confidence: f32) {
    h.sink
        .emit(AdapterEvent::LiveInputTempo { bpm, confidence });
    h.tick();
}

/// Emits a live-input failure and processes it.
fn live_error(h: &mut H, message: &str) {
    h.sink.emit(AdapterEvent::LiveInputError {
        message: message.into(),
    });
    h.tick();
}

/// Switches the pane to the Ext source (the source-toggle key, pane-focused).
fn to_ext(h: &mut H) {
    focus_tempo(h);
    h.ch('e');
}

#[test]
fn the_pane_starts_in_tap_with_the_flag_off_and_a_hidden_pane_resets_both() {
    let mut h = playing();
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply);
    assert!(pane.live.is_none(), "Tap shows no live section");
    assert_eq!(pane.notice, None);
    assert_eq!(h.live_input.take_calls(), [], "Tap starts no capture");
    // After Ext+auto use, hiding the pane resets flag and source; re-showing starts clean.
    to_ext(&mut h);
    h.ctrl('a');
    assert!(tempo_pane(&h).auto_apply);
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(
        !pane.auto_apply,
        "hiding resets the flag (ADR-0047 amendment)"
    );
    assert!(pane.live.is_none());
}

#[test]
fn e_toggles_tap_and_ext_while_the_pane_holds_focus() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('e');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Ext);
    assert!(!pane.auto_apply, "the flag is independent of the source");
    let live = pane
        .live
        .as_ref()
        .expect("Ext shows the live section, flag on or off");
    assert_eq!(live.bpm, None, "no reading has arrived yet");
    assert_eq!(live.confidence, None);
    assert!(live.wave.is_empty());
    assert!(live.history.is_empty());
    assert_eq!(pane.tap, "t");
    assert_eq!(pane.mode, "e");
    assert_eq!(pane.flag, "Ctrl+a");
    assert_eq!(pane.apply, "Ctrl+Enter");
    assert_eq!(pane.cancel, "Esc");
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "Ext starts the capture, flag on or off"
    );
    h.ch('e');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.live.is_none());
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Stop],
        "leaving Ext stops the capture"
    );
}

#[test]
fn t_in_ext_returns_to_tap() {
    let mut h = playing();
    to_ext(&mut h);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.live.is_none());
    assert_eq!(pane.taps, 0, "the switch press records no tap");
    // From Ext with the flag on too; the flag persists across the switch.
    to_ext(&mut h);
    h.ctrl('a');
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.auto_apply, "the flag persists across source switches");
}

#[test]
fn the_source_selector_action_switches_the_source() {
    let mut h = playing();
    h.act(Action::SelectTempoSource(TempoSource::Ext));
    assert_eq!(tempo_pane(&h).source, TempoSource::Ext);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "the pointer path starts capture like the key path"
    );
    // Selecting the active source again is a no-op.
    h.act(Action::SelectTempoSource(TempoSource::Ext));
    assert_eq!(h.live_input.take_calls(), []);
    h.act(Action::SelectTempoSource(TempoSource::Tap));
    assert_eq!(tempo_pane(&h).source, TempoSource::Tap);
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
    h.act(Action::SelectTempoSource(TempoSource::Ext));
    assert_eq!(tempo_pane(&h).source, TempoSource::Ext);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering from Tap starts a fresh session"
    );
    // While the pane is hidden the selector does nothing (ADR-0047).
    h.act(Action::TogglePane(Pane::Tempo));
    h.act(Action::SelectTempoSource(TempoSource::Ext));
    assert!(h.view().tempo.is_none());
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
}

#[test]
fn source_switches_keep_the_flag_and_the_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.ctrl('a');
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "Ext+auto tracks the reading");
    assert!((rates[0] - 1.2).abs() < 1e-6);
    // Ext+auto → Tap: the flag persists, the rate stays, capture stops.
    h.ch('e');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.auto_apply, "the flag persists across the switch");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "the rate is unchanged by a source switch (ADR-0047 amendment)"
    );
    assert_eq!(set_rates(&mut h), [], "the switch itself sets no rate");
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "entering Ext started the capture, leaving it stops"
    );
    // Tap+auto → Ext: the flag is still on, a fresh capture starts, the rate stays until
    // the next reading.
    h.ch('e');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Ext);
    assert!(pane.auto_apply);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.2);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering Ext starts a fresh capture"
    );
}

#[test]
fn switch_presses_record_no_taps_and_preserve_the_series() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.ch('e');
    assert_eq!(tempo_pane(&h).taps, 2, "switching records no tap");
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert_eq!(pane.taps, 2, "the series survives the switches");
    assert_eq!(pane.tapped_bpm, Some(120.0));
    // The flag key records no tap either.
    h.ctrl('a');
    assert_eq!(tempo_pane(&h).taps, 2);
    h.ctrl('a');
    // A tap action arriving in Ext records nothing.
    h.ch('e');
    h.act(Action::TapTempo);
    assert_eq!(tempo_pane(&h).taps, 2);
    // Back in Tap, the next tap continues the series.
    h.ch('t');
    h.advance_ms(500);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 3);
    assert_eq!(pane.tapped_bpm, Some(120.0));
    // The 2 s gap rule still resets a stale series across switches.
    h.ch('e');
    h.advance_ms(3_000);
    h.ch('t');
    h.ch('t');
    assert_eq!(tempo_pane(&h).taps, 1, "the gap started a new series");
}

#[test]
fn start_and_stop_calls_follow_the_source_transitions() {
    let mut h = playing();
    focus_tempo(&mut h);
    assert_eq!(h.live_input.take_calls(), [], "Tap starts no capture");
    h.ch('e');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "crossing from Tap into Ext starts the capture"
    );
    // The flag toggles make no port calls: the capture runs in Ext either way.
    h.ctrl('a');
    assert_eq!(h.live_input.take_calls(), []);
    h.ctrl('a');
    assert_eq!(h.live_input.take_calls(), []);
    h.ch('e');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Stop],
        "leaving Ext stops the capture"
    );
    h.ch('e');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering from Tap starts a fresh session"
    );
    h.press(Key::Esc);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Stop],
        "Esc in the focused pane stops capture"
    );
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    h.ch('e');
    h.ch('p');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "hiding the pane from Ext stops capture"
    );
}

#[test]
fn a_live_input_error_shows_the_notice() {
    let mut h = playing();
    to_ext(&mut h);
    assert_eq!(tempo_pane(&h).notice, None);
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Start]);
    live_error(&mut h, "no input device");
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.source,
        TempoSource::Ext,
        "the pane stays in the source"
    );
    assert_eq!(pane.notice.as_deref(), Some("no input device"));
    assert!(pane.live.is_some(), "the live section still shows");
    // A mid-session stream failure notifies too, with the flag on as well.
    h.ctrl('a');
    live_error(&mut h, "audio server unavailable");
    let pane = tempo_pane(&h);
    assert!(pane.auto_apply);
    assert_eq!(pane.notice.as_deref(), Some("audio server unavailable"));
    assert_eq!(
        h.live_input.take_calls(),
        [],
        "the flag toggle made no port calls"
    );
    // Back in Tap the notice is cleared; a fresh session starts clean too.
    h.ch('t');
    assert_eq!(tempo_pane(&h).notice, None, "leaving Ext clears the notice");
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
    h.ch('e');
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.notice, None,
        "a fresh capture session clears the notice"
    );
    assert!(pane.live.as_ref().unwrap().wave.is_empty());
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Start]);
}

#[test]
fn live_events_fill_the_wave_and_history_without_tracking_the_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.player.take_calls();
    level(&mut h, -0.5, 0.5);
    level(&mut h, -0.25, 0.25);
    reading(&mut h, 120.0, 0.9);
    let pane = tempo_pane(&h);
    let live = pane.live.as_ref().unwrap();
    assert_eq!(live.bpm, Some(120.0));
    assert_eq!(live.confidence, Some(0.9));
    assert_eq!(
        live.wave.to_vec(),
        vec![
            LivePeak {
                min: -0.5,
                max: 0.5
            },
            LivePeak {
                min: -0.25,
                max: 0.25
            },
        ],
        "oldest first"
    );
    assert_eq!(live.history.len(), 1);
    assert_eq!(live.history[0].bpm, 120.0);
    assert!(live.history[0].age.abs() < 1e-6, "just arrived");
    assert_eq!(
        set_rates(&mut h),
        [],
        "Ext without the flag displays only: readings never move the rate"
    );
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    // Ages advance with the clock; the snapshot stays oldest first.
    h.advance_ms(1_500);
    reading(&mut h, 128.0, 0.8);
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert_eq!(live.history.len(), 2);
    assert_eq!(live.history[0].bpm, 120.0);
    assert!(
        (live.history[0].age - 1.5).abs() < 1e-6,
        "age {}",
        live.history[0].age
    );
    assert_eq!(live.history[1].bpm, 128.0);
    assert!(live.history[1].age.abs() < 1e-6);
    assert_eq!(
        live.bpm,
        Some(128.0),
        "the current reading follows the newest"
    );
}

#[test]
fn the_wave_ring_is_bounded() {
    let mut h = playing();
    to_ext(&mut h);
    // LIVE_WAVE_CAP is 4096 buckets; the queue drains 512 events per tick.
    for i in 0..(4096 + 10) {
        h.sink.emit(AdapterEvent::LiveInputLevel {
            min: -(i as f32),
            max: i as f32,
        });
    }
    for _ in 0..16 {
        h.tick();
    }
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert_eq!(live.wave.len(), 4096);
    assert_eq!(live.wave[0].max, 10.0, "the oldest buckets were dropped");
    assert_eq!(live.wave[4095].max, 4105.0);
}

#[test]
fn the_history_covers_about_thirty_seconds() {
    let mut h = playing();
    to_ext(&mut h);
    reading(&mut h, 120.0, 0.9);
    h.advance_ms(31_000);
    h.tick();
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(
        live.history.is_empty(),
        "a point older than 30 s leaves the plot"
    );
    reading(&mut h, 128.0, 0.9);
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert_eq!(live.history.len(), 1);
    assert_eq!(live.history[0].bpm, 128.0);
}

#[test]
fn live_events_are_ignored_in_tap_mode_and_while_hidden() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    level(&mut h, -0.5, 0.5);
    reading(&mut h, 120.0, 0.9);
    live_error(&mut h, "no input device");
    let pane = tempo_pane(&h);
    assert!(pane.live.is_none());
    assert_eq!(pane.rate, None, "a live reading never feeds the Tap rate");
    assert_eq!(pane.notice, None, "Tap ignores live input errors too");
    to_ext(&mut h);
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(live.wave.is_empty(), "Tap-mode events were not recorded");
    assert!(live.history.is_empty());
    assert_eq!(live.bpm, None);
    // While the pane is hidden, in-flight events are ignored too.
    h.ch('p');
    level(&mut h, -0.5, 0.5);
    reading(&mut h, 140.0, 0.9);
    live_error(&mut h, "late failure");
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert_eq!(pane.notice, None);
    to_ext(&mut h);
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(
        live.wave.is_empty() && live.history.is_empty() && live.bpm.is_none(),
        "hidden-pane events were not recorded"
    );
}

#[test]
fn a_fresh_capture_session_starts_with_empty_rings() {
    let mut h = playing();
    to_ext(&mut h);
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Start]);
    level(&mut h, -0.5, 0.5);
    reading(&mut h, 120.0, 0.9);
    h.ch('t');
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
    h.ch('e');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering from Tap starts a fresh session"
    );
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(
        live.wave.is_empty() && live.history.is_empty() && live.bpm.is_none(),
        "re-entering Ext from Tap starts a fresh capture session"
    );
}

#[test]
fn ctrl_enter_in_ext_applies_the_snapshot_rate_and_keeps_capturing() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    reading(&mut h, 120.0, 0.9);
    let pane = tempo_pane(&h);
    assert_eq!(pane.track_bpm, Some(100.0));
    assert_eq!(pane.rate, Some(1.2), "120 detected over 100 track");
    h.player.take_calls();
    h.ctrl_enter();
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "expected one SetRate, got {rates:?}");
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    let pane = tempo_pane(&h);
    assert!(
        h.view().tempo.is_some(),
        "ctrl+Enter keeps the pane visible"
    );
    assert_eq!(pane.source, TempoSource::Ext, "the source is unchanged");
    assert!(!pane.auto_apply);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        rates[0],
        "the fader mirrors the applied rate"
    );
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "ctrl+Enter keeps the capture running (ADR-0047)"
    );
}

#[test]
fn the_ext_rate_clamps_to_the_port_range() {
    let mut h = playing();
    track_tempo(&mut h, 60.0);
    to_ext(&mut h);
    reading(&mut h, 600.0, 0.9);
    assert_eq!(tempo_pane(&h).rate, Some(4.0), "600 over 60 clamps");
}

#[test]
fn ctrl_enter_in_ext_without_a_confident_reading_applies_nothing_and_keeps_the_pane() {
    // No reading at all.
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), [], "no reading, no rate");
    assert!(h.view().tempo.is_some());
    // A reading below the confidence floor.
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    reading(&mut h, 120.0, 0.05);
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.rate, None,
        "below the floor ctrl+Enter applies nothing"
    );
    assert_eq!(
        pane.live.as_ref().unwrap().bpm,
        Some(120.0),
        "the reading still shows"
    );
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), []);
    assert!(h.view().tempo.is_some());
    // No usable track tempo.
    let mut h = playing();
    to_ext(&mut h);
    reading(&mut h, 120.0, 0.9);
    assert_eq!(tempo_pane(&h).rate, None);
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), []);
    assert!(h.view().tempo.is_some());
}

#[test]
fn ext_auto_follows_each_confident_reading_and_holds_on_dropout() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.ctrl('a');
    assert!(tempo_pane(&h).auto_apply);
    h.player.take_calls();
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    // 150 detected over the 100 track matches at half-time (ratio-aware matching,
    // ADR-0053/0044 amendment 2027-01-02): 75 is closer to 100 than 150 is, so the
    // rate is 0.75, not the old forced 1:1 match of 1.5.
    reading(&mut h, 150.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 0.75).abs() < 1e-6, "rate {}", rates[0]);
    // ctrl+Enter with the flag on keeps the tracked rate even while a rate is computable.
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), [], "ctrl+Enter keeps the tracked rate");
    // A low-confidence reading holds the last rate.
    reading(&mut h, 200.0, 0.05);
    assert_eq!(set_rates(&mut h), [], "low confidence holds the last rate");
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.75);
    assert_eq!(
        tempo_pane(&h).rate,
        Some(0.75),
        "with the flag on the pane shows the tracked rate"
    );
    // A dropout (no reading) holds it too.
    h.advance_ms(5_000);
    h.tick();
    assert_eq!(set_rates(&mut h), []);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.75);
    // ctrl+Enter with the flag on keeps the tracked rate and changes nothing.
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), []);
    assert!(
        h.view().tempo.is_some(),
        "ctrl+Enter keeps the pane visible"
    );
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.75);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "the capture runs on"
    );
}

#[test]
fn flag_off_keeps_the_rate_and_stops_tracking() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.ctrl('a');
    // 150 over the 100 track matches at half-time: rate 0.75 (ratio-aware matching,
    // ADR-0053/0044 amendment 2027-01-02).
    reading(&mut h, 150.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 0.75).abs() < 1e-6);
    // Turning the flag off keeps the current rate (explicit action = keep).
    h.ctrl('a');
    let pane = tempo_pane(&h);
    assert!(!pane.auto_apply);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        0.75,
        "the rate is kept"
    );
    assert_eq!(set_rates(&mut h), [], "the flag toggle itself sets no rate");
    // Tracking has stopped: further readings display but never move the rate.
    reading(&mut h, 120.0, 0.9);
    assert_eq!(set_rates(&mut h), [], "flag off: readings no longer track");
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.75);
    assert_eq!(
        tempo_pane(&h).live.as_ref().unwrap().bpm,
        Some(120.0),
        "the reading still displays"
    );
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "the capture runs on in Ext either way"
    );
}

#[test]
fn flag_on_applies_a_computable_rate_at_once_and_esc_keeps_it() {
    // In Tap with an estimate already computable, turning the flag on applies it at once.
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.player.take_calls();
    h.ctrl('a');
    let rates = set_rates(&mut h);
    assert_eq!(
        rates.len(),
        1,
        "flag on applies the computable rate at once"
    );
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    assert!(tempo_pane(&h).auto_apply);
    // Esc stops tracking but keeps the tracked rate (2027-01 decision: no revert).
    h.press(Key::Esc);
    assert_eq!(
        set_rates(&mut h),
        [],
        "Esc sets no rate: the tracked rate is kept"
    );
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.2).abs() < 1e-6,
        "the rate stays at the tracked value"
    );
    // Re-apply proof: track to 1.2 in Ext+auto, flag off (keep 1.2), flag on again —
    // the computable rate is re-applied at once, and Esc keeps it too.
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.ctrl('a');
    reading(&mut h, 120.0, 0.9);
    assert_eq!(set_rates(&mut h).len(), 1);
    h.ctrl('a');
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "flag off keeps"
    );
    h.ctrl('a');
    assert!(tempo_pane(&h).auto_apply);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "flag on re-applies the computable rate");
    assert!((rates[0] - 1.2).abs() < 1e-6);
    h.press(Key::Esc);
    assert_eq!(
        set_rates(&mut h),
        [],
        "Esc sets no rate: the tracked rate is kept"
    );
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.2).abs() < 1e-6,
        "the rate stays at the tracked value"
    );
}

#[test]
fn esc_with_the_flag_on_keeps_the_tracked_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    h.act(Action::SetRate(0.8));
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.8);
    h.player.take_calls();
    to_ext(&mut h);
    h.ctrl('a');
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6);
    h.press(Key::Esc);
    assert_eq!(
        set_rates(&mut h),
        [],
        "Esc sets no rate: the tracked rate is kept, not reverted to the pre-tracking 0.8"
    );
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply, "Esc resets the flag");
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.2).abs() < 1e-6,
        "the rate stays at the tracked value"
    );
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop]
    );
}

#[test]
fn esc_with_the_flag_off_keeps_the_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    reading(&mut h, 120.0, 0.9);
    h.player.take_calls();
    h.press(Key::Esc);
    assert_eq!(
        set_rates(&mut h),
        [],
        "flag off: nothing was tracked, the rate is untouched"
    );
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop]
    );
}

#[test]
fn hiding_the_pane_with_the_flag_on_keeps_the_tracked_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    h.act(Action::SetRate(0.8));
    h.player.take_calls();
    to_ext(&mut h);
    h.ctrl('a');
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6);
    h.ch('p');
    assert_eq!(
        set_rates(&mut h),
        [],
        "hiding sets no rate: the tracked rate is kept, not reverted to the pre-tracking 0.8"
    );
    assert!(h.view().tempo.is_none());
    assert!(
        (h.view().now_playing.as_ref().unwrap().rate - 1.2).abs() < 1e-6,
        "the rate stays at the tracked value"
    );
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "hiding stops the capture"
    );
    // Re-showing starts back in Tap with the flag off.
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply);
}

#[test]
fn hiding_the_pane_with_the_flag_off_keeps_the_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    to_ext(&mut h);
    h.ctrl('a');
    reading(&mut h, 120.0, 0.9);
    assert_eq!(set_rates(&mut h).len(), 1);
    h.ctrl('a');
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "flag off keeps"
    );
    h.player.take_calls();
    h.ch('p');
    assert_eq!(
        set_rates(&mut h),
        [],
        "flag off at hide time: the rate is untouched"
    );
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.2);
    assert!(h.view().tempo.is_none());
}

#[test]
fn esc_in_tap_clears_the_series_without_applying() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.ch('e');
    h.ch('t');
    h.player.take_calls();
    h.press(Key::Esc);
    assert_eq!(set_rates(&mut h), []);
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.taps, 0, "Esc clears the series");
    assert!(!pane.auto_apply);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "the Ext interlude was stopped when it ended"
    );
}

#[test]
fn ctrl_enter_with_the_flag_on_keeps_the_capture_running() {
    let mut h = playing();
    to_ext(&mut h);
    h.ctrl('a');
    h.ctrl_enter();
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "ctrl+Enter applies globally while visible; the pane and capture stay (ADR-0047 amendment)"
    );
    assert!(h.view().tempo.is_some());
    // Hiding the pane stops it.
    h.ch('p');
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
}

#[test]
fn ext_half_time_and_double_time_readings_keep_the_natural_rate() {
    // Ratio-aware matching (ADR-0053/0044 amendment 2027-01-02): a detected beat an
    // octave away from the track matches at half- or double-time.
    // Half-time detection (60 BPM) over a 120 BPM track: k = 2, rate 1.0 (old: 0.5).
    let mut h = playing();
    track_tempo(&mut h, 120.0);
    to_ext(&mut h);
    reading(&mut h, 60.0, 0.9);
    let pane = tempo_pane(&h);
    assert_eq!(pane.track_bpm, Some(120.0));
    assert_eq!(
        pane.rate,
        Some(1.0),
        "60 detected over 120 track at double-time"
    );
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), [1.0], "the natural rate is applied");

    // Double-time detection (240 BPM): k = 1/2, rate 1.0 (old: 2.0).
    let mut h = playing();
    track_tempo(&mut h, 120.0);
    to_ext(&mut h);
    reading(&mut h, 240.0, 0.9);
    assert_eq!(
        tempo_pane(&h).rate,
        Some(1.0),
        "240 detected over 120 track at half-time"
    );

    // With the auto-apply flag on, the tracking applies the ratio-matched rate.
    let mut h = playing();
    track_tempo(&mut h, 120.0);
    to_ext(&mut h);
    h.ctrl('a');
    h.player.take_calls();
    reading(&mut h, 60.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "Ext+auto tracks the reading");
    assert!(
        (rates[0] - 1.0).abs() < 1e-6,
        "60 detected over 120 track at double-time: {}",
        rates[0]
    );
}

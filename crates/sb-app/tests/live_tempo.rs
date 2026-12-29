//! The tempo pane's live sources (ADR-0044; a pane inside the player region since ADR-0047,
//! formerly the tap-tempo modal).

mod common;

use common::*;
use sb_core::fakes::{LiveInputCall, PlayerCall};
use sb_core::{
    Action, AdapterEvent, Basis, FacetValue, Key, LivePeak, Pane, Priority, Provenance, Tempo,
    TempoPane, TempoSource,
};

const FILES: &[&str] = &["a.wav", "b.wav"];

fn playing() -> H {
    let mut h = setup(FILES).build();
    h.play("a.wav");
    h
}

/// The tempo pane's data, panicking when the pane is hidden.
fn tempo_pane(h: &H) -> TempoPane {
    h.view()
        .tempo
        .clone()
        .unwrap_or_else(|| panic!("no tempo pane: {:?}", h.view().tempo))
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

/// Focuses the tempo pane (ADR-0047: OpenTapTempo shows and focuses it); the live-toggle,
/// apply and cancel keys resolve only while the pane holds focus.
fn focus_tempo(h: &mut H) {
    h.act(Action::OpenTapTempo);
}

/// Taps at `offsets` milliseconds from now.
fn tap_at(h: &mut H, offsets_ms: &[u64]) {
    let mut last = 0;
    for &ms in offsets_ms {
        h.advance_ms(ms - last);
        h.ch('t');
        last = ms;
    }
}

/// The rates of the `SetRate` calls recorded since the last take.
fn set_rates(h: &mut H) -> Vec<f32> {
    h.player
        .take_calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::SetRate(rate) => Some(rate),
            _ => None,
        })
        .collect()
}

#[test]
fn the_pane_starts_in_tap_and_a_hidden_pane_returns_to_tap() {
    let mut h = playing();
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.live.is_none(), "tap mode shows no live section");
    assert_eq!(pane.notice, None);
    assert_eq!(h.live_input.take_calls(), [], "tap mode starts no capture");
    // After live use, hiding the pane resets the source; re-showing starts in tap again.
    focus_tempo(&mut h);
    h.ch('l');
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.live.is_none());
}

#[test]
fn l_cycles_tap_live_live_apply_live() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Live);
    let live = pane
        .live
        .as_ref()
        .expect("a live source shows the live section");
    assert_eq!(live.bpm, None, "no reading has arrived yet");
    assert_eq!(live.confidence, None);
    assert!(live.wave.is_empty());
    assert!(live.history.is_empty());
    assert_eq!(pane.tap, "t");
    assert_eq!(pane.live_key, "l");
    assert_eq!(pane.apply, "Enter");
    assert_eq!(pane.cancel, "Esc");
    h.ch('l');
    assert_eq!(tempo_pane(&h).source, TempoSource::LiveApply);
    h.ch('l');
    assert_eq!(tempo_pane(&h).source, TempoSource::Live);
    h.ch('l');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::LiveApply);
    assert_eq!(pane.tap, "t", "the live context keeps the same key labels");
    assert_eq!(pane.live_key, "l");
}

#[test]
fn t_in_a_live_source_returns_to_tap() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(pane.live.is_none());
    assert_eq!(pane.taps, 0, "the switch press records no tap");
    h.ch('l');
    h.ch('l');
    h.ch('t');
    assert_eq!(
        tempo_pane(&h).source,
        TempoSource::Tap,
        "from live-apply too"
    );
}

#[test]
fn the_mode_selector_action_switches_the_source() {
    let mut h = playing();
    h.act(Action::SelectTempoSource(TempoSource::LiveApply));
    assert_eq!(tempo_pane(&h).source, TempoSource::LiveApply);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "the pointer path starts capture like the key path"
    );
    // Selecting the active source again is a no-op.
    h.act(Action::SelectTempoSource(TempoSource::LiveApply));
    assert_eq!(h.live_input.take_calls(), []);
    // Live ↔ live-apply switches keep the capture running: no port calls.
    h.act(Action::SelectTempoSource(TempoSource::Live));
    assert_eq!(tempo_pane(&h).source, TempoSource::Live);
    assert_eq!(h.live_input.take_calls(), []);
    h.act(Action::SelectTempoSource(TempoSource::Tap));
    assert_eq!(tempo_pane(&h).source, TempoSource::Tap);
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
    h.act(Action::SelectTempoSource(TempoSource::Live));
    assert_eq!(tempo_pane(&h).source, TempoSource::Live);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering from tap starts a fresh session"
    );
    // While the pane is hidden the selector does nothing (ADR-0047).
    h.act(Action::TogglePane(Pane::Tempo));
    h.act(Action::SelectTempoSource(TempoSource::LiveApply));
    assert!(h.view().tempo.is_none());
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
}

#[test]
fn switch_presses_record_no_taps_and_preserve_the_series() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.ch('l');
    assert_eq!(tempo_pane(&h).taps, 2, "switching records no tap");
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert_eq!(pane.taps, 2, "the series survives the switches");
    assert_eq!(pane.tapped_bpm, Some(120.0));
    // A tap action arriving in a live source records nothing either.
    h.ch('l');
    h.act(Action::TapTempo);
    assert_eq!(tempo_pane(&h).taps, 2);
    // Back in tap, the next tap continues the series.
    h.ch('t');
    h.advance_ms(500);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 3);
    assert_eq!(pane.tapped_bpm, Some(120.0));
    // The 2 s gap rule still resets a stale series across switches.
    h.ch('l');
    h.advance_ms(3_000);
    h.ch('t');
    h.ch('t');
    assert_eq!(tempo_pane(&h).taps, 1, "the gap started a new series");
}

#[test]
fn start_and_stop_calls_follow_the_source_transitions() {
    let mut h = playing();
    focus_tempo(&mut h);
    assert_eq!(h.live_input.take_calls(), [], "tap mode starts no capture");
    h.ch('l');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "crossing from tap into live starts the capture"
    );
    h.ch('l');
    assert_eq!(
        h.live_input.take_calls(),
        [],
        "live → live-apply keeps the capture running"
    );
    h.ch('l');
    assert_eq!(
        h.live_input.take_calls(),
        [],
        "live-apply → live keeps the capture running"
    );
    h.ch('t');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Stop],
        "leaving the live sources stops capture"
    );
    h.ch('l');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering from tap starts a fresh session"
    );
    h.press(Key::Esc);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Stop],
        "Esc in the focused pane stops capture"
    );
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    h.ch('l');
    h.ch('p');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "hiding the pane from a live source stops capture"
    );
}

#[test]
fn a_live_input_error_shows_the_notice() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
    assert_eq!(tempo_pane(&h).notice, None);
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Start]);
    live_error(&mut h, "no input device");
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.source,
        TempoSource::Live,
        "the pane stays in the source"
    );
    assert_eq!(pane.notice.as_deref(), Some("no input device"));
    assert!(pane.live.is_some(), "the live section still shows");
    // A mid-session stream failure notifies too, in live-apply as well.
    h.ch('l');
    live_error(&mut h, "audio server unavailable");
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::LiveApply);
    assert_eq!(pane.notice.as_deref(), Some("audio server unavailable"));
    assert_eq!(
        h.live_input.take_calls(),
        [],
        "the live to live-apply switch made no port calls"
    );
    // Back in tap the notice is cleared; a fresh session starts clean too.
    h.ch('t');
    assert_eq!(
        tempo_pane(&h).notice,
        None,
        "leaving the live sources clears the notice"
    );
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
    h.ch('l');
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.notice, None,
        "a fresh capture session clears the notice"
    );
    assert!(pane.live.as_ref().unwrap().wave.is_empty());
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Start]);
}

#[test]
fn live_events_fill_the_wave_and_history() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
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
    focus_tempo(&mut h);
    h.ch('l');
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
    focus_tempo(&mut h);
    h.ch('l');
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
    assert_eq!(pane.rate, None, "a live reading never feeds the tap rate");
    assert_eq!(pane.notice, None, "tap mode ignores live input errors too");
    focus_tempo(&mut h);
    h.ch('l');
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(live.wave.is_empty(), "tap-mode events were not recorded");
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
    focus_tempo(&mut h);
    h.ch('l');
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(
        live.wave.is_empty() && live.history.is_empty() && live.bpm.is_none(),
        "hidden-pane events were not recorded"
    );
}

#[test]
fn a_fresh_capture_session_starts_with_empty_rings() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Start]);
    level(&mut h, -0.5, 0.5);
    reading(&mut h, 120.0, 0.9);
    h.ch('t');
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
    h.ch('l');
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "re-entering from tap starts a fresh session"
    );
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert!(
        live.wave.is_empty() && live.history.is_empty() && live.bpm.is_none(),
        "re-entering a live source from tap starts a fresh capture session"
    );
    // A live ↔ live-apply switch keeps the running capture's rings and makes no port calls.
    level(&mut h, -0.25, 0.25);
    h.ch('l');
    assert_eq!(h.live_input.take_calls(), []);
    let live = tempo_pane(&h).live.as_ref().unwrap().clone();
    assert_eq!(live.wave.len(), 1);
}

#[test]
fn enter_in_live_applies_the_snapshot_rate_and_keeps_capturing() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ch('l');
    reading(&mut h, 120.0, 0.9);
    let pane = tempo_pane(&h);
    assert_eq!(pane.track_bpm, Some(100.0));
    assert_eq!(pane.rate, Some(1.2), "120 detected over 100 track");
    h.player.take_calls();
    h.press(Key::Enter);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "expected one SetRate, got {rates:?}");
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Enter keeps the pane visible");
    assert_eq!(pane.source, TempoSource::Live, "the source is unchanged");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        rates[0],
        "the fader mirrors the applied rate"
    );
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "Enter keeps the capture running (ADR-0047)"
    );
}

#[test]
fn the_live_rate_clamps_to_the_port_range() {
    let mut h = playing();
    track_tempo(&mut h, 60.0);
    focus_tempo(&mut h);
    h.ch('l');
    reading(&mut h, 600.0, 0.9);
    assert_eq!(tempo_pane(&h).rate, Some(4.0), "600 over 60 clamps");
}

#[test]
fn enter_in_live_without_a_confident_reading_applies_nothing_and_keeps_the_pane() {
    // No reading at all.
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ch('l');
    h.player.take_calls();
    h.press(Key::Enter);
    assert_eq!(set_rates(&mut h), [], "no reading, no rate");
    assert!(h.view().tempo.is_some());
    // A reading below the confidence floor.
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ch('l');
    reading(&mut h, 120.0, 0.05);
    let pane = tempo_pane(&h);
    assert_eq!(pane.rate, None, "below the floor Enter applies nothing");
    assert_eq!(
        pane.live.as_ref().unwrap().bpm,
        Some(120.0),
        "the reading still shows"
    );
    h.player.take_calls();
    h.press(Key::Enter);
    assert_eq!(set_rates(&mut h), []);
    assert!(h.view().tempo.is_some());
    // No usable track tempo.
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
    reading(&mut h, 120.0, 0.9);
    assert_eq!(tempo_pane(&h).rate, None);
    h.player.take_calls();
    h.press(Key::Enter);
    assert_eq!(set_rates(&mut h), []);
    assert!(h.view().tempo.is_some());
}

#[test]
fn live_apply_follows_each_confident_reading_and_holds_on_dropout() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ch('l');
    h.ch('l');
    assert_eq!(tempo_pane(&h).source, TempoSource::LiveApply);
    h.player.take_calls();
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    reading(&mut h, 150.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.5).abs() < 1e-6, "rate {}", rates[0]);
    // A low-confidence reading holds the last rate.
    reading(&mut h, 200.0, 0.05);
    assert_eq!(set_rates(&mut h), [], "low confidence holds the last rate");
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.5);
    assert_eq!(
        tempo_pane(&h).rate,
        Some(1.5),
        "live-apply shows the tracked rate"
    );
    // A dropout (no reading) holds it too.
    h.advance_ms(5_000);
    h.tick();
    assert_eq!(set_rates(&mut h), []);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.5);
    // Enter applies nothing in live-apply and changes nothing.
    h.press(Key::Enter);
    assert_eq!(set_rates(&mut h), []);
    assert!(h.view().tempo.is_some(), "Enter keeps the pane visible");
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.5);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "the capture runs on"
    );
}

#[test]
fn esc_in_live_apply_reverts_to_the_held_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    h.act(Action::SetRate(0.8));
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.8);
    h.player.take_calls();
    focus_tempo(&mut h);
    h.ch('l');
    h.ch('l');
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6);
    h.press(Key::Esc);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "expected the revert SetRate, got {rates:?}");
    assert!(
        (rates[0] - 0.8).abs() < 1e-6,
        "Esc reverts to the held rate (ADR-0044)"
    );
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.source, TempoSource::Tap);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.8);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop]
    );
}

#[test]
fn hiding_the_pane_during_live_apply_reverts_the_rate() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    h.act(Action::SetRate(0.8));
    h.player.take_calls();
    focus_tempo(&mut h);
    h.ch('l');
    h.ch('l');
    reading(&mut h, 120.0, 0.9);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6);
    h.ch('p');
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "expected the revert SetRate, got {rates:?}");
    assert!(
        (rates[0] - 0.8).abs() < 1e-6,
        "hiding reverts a live-applied rate to the held rate (ADR-0047)"
    );
    assert!(h.view().tempo.is_none());
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 0.8);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "hiding stops the capture"
    );
    // Re-showing starts back in tap.
    h.ch('t');
    assert_eq!(tempo_pane(&h).source, TempoSource::Tap);
}

#[test]
fn esc_in_live_resets_without_applying() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ch('l');
    reading(&mut h, 120.0, 0.9);
    h.player.take_calls();
    h.press(Key::Esc);
    assert_eq!(
        set_rates(&mut h),
        [],
        "detect-and-display never applies on its own"
    );
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.source, TempoSource::Tap);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop]
    );
}

#[test]
fn esc_in_tap_clears_the_series_without_applying() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.ch('l');
    h.ch('t');
    h.player.take_calls();
    h.press(Key::Esc);
    assert_eq!(set_rates(&mut h), []);
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.taps, 0, "Esc clears the series");
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start, LiveInputCall::Stop],
        "the live interlude was stopped when it ended"
    );
}

#[test]
fn enter_in_live_apply_keeps_the_capture_running() {
    let mut h = playing();
    focus_tempo(&mut h);
    h.ch('l');
    h.ch('l');
    h.press(Key::Enter);
    assert_eq!(
        h.live_input.take_calls(),
        [LiveInputCall::Start],
        "Enter no longer closes the pane, so capture runs on (ADR-0047)"
    );
    assert!(h.view().tempo.is_some());
    // Hiding the pane stops it.
    h.ch('p');
    assert_eq!(h.live_input.take_calls(), [LiveInputCall::Stop]);
}

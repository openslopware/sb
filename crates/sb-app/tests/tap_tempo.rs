//! The tempo pane in the Tap source (ADR-0043; a pane inside the player region since
//! ADR-0047, formerly the tap-tempo modal), with and without the auto-apply flag
//! (ADR-0047 amendment).

mod common;

use common::*;
use sb_core::fakes::PlayerCall;
use sb_core::{Key, Pane, TempoSource};

const FILES: &[&str] = &["a.wav", "b.wav"];

fn playing() -> H {
    let mut h = setup(FILES).build();
    h.play("a.wav");
    h
}

#[test]
fn the_pane_is_visible_by_default_in_the_tap_source() {
    let h = playing();
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply);
    assert_eq!(pane.taps, 0);
    assert_eq!(pane.tapped_bpm, None);
    assert!(pane.live.is_none(), "Tap shows no live section");
    assert_eq!(pane.tap, "t");
    assert_eq!(pane.mode, "e");
    assert_eq!(pane.flag, "Ctrl+a");
    assert_eq!(pane.apply, "Ctrl+Enter");
    assert_eq!(pane.cancel, "Esc");
    assert!(pane.tap_marks.is_empty() && pane.tap_estimates.is_empty());
    assert!(h.view().tree_visible && h.view().shelves_visible);
}

#[test]
fn t_taps_while_the_pane_is_visible_but_unfocused() {
    let mut h = playing();
    assert_eq!(h.view().focus, Pane::Tree);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.taps, 1,
        "the tap key resolves while the pane is visible"
    );
    assert_eq!(
        h.view().focus,
        Pane::Tree,
        "tapping does not move focus (Global's show-and-focus binding is shadowed)"
    );
}

#[test]
fn t_shows_and_focuses_the_pane_while_it_is_hidden() {
    let mut h = playing();
    h.ch('p');
    assert!(h.view().tempo.is_none(), "p hides the tempo pane");
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 0, "the showing press only shows");
    assert_eq!(pane.tapped_bpm, None);
    assert_eq!(h.view().focus, Pane::Tempo, "showing focuses the pane");
}

#[test]
fn taps_estimate_the_tempo_from_their_intervals() {
    let mut h = playing();
    tap_at(&mut h, &[0, 500]);
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 2);
    assert_eq!(pane.tapped_bpm, Some(120.0));
}

#[test]
fn a_repeat_close_tap_is_ignored() {
    let mut h = playing();
    tap_at(&mut h, &[0, 50]);
    assert_eq!(
        tempo_pane(&h).taps,
        1,
        "50 ms apart is a key repeat, not a tap"
    );
}

#[test]
fn a_long_gap_restarts_the_series() {
    let mut h = playing();
    tap_at(&mut h, &[0, 500]);
    h.advance_ms(3_000);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 1, "the gap started a new series");
    assert_eq!(pane.tapped_bpm, None);
}

#[test]
fn ctrl_enter_applies_the_matching_rate_and_keeps_the_pane_visible() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    let pane = tempo_pane(&h);
    assert_eq!(pane.track_bpm, Some(100.0));
    assert_eq!(pane.rate, Some(1.2), "120 tapped over 100 track");
    h.player.take_calls();
    h.ctrl_enter();
    let calls = h.player.take_calls();
    let [PlayerCall::SetRate(rate)] = calls.as_slice() else {
        panic!("expected one SetRate, got {calls:?}");
    };
    assert!((rate - 1.2).abs() < 1e-6, "rate {rate}");
    assert!(h.view().tempo.is_some(), "Enter keeps the pane visible");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        *rate,
        "the fader mirrors the applied rate"
    );
}

#[test]
fn ctrl_enter_without_an_estimate_applies_nothing_and_keeps_the_pane() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ch('t');
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(h.player.take_calls(), [], "one tap estimates nothing");
    assert!(h.view().tempo.is_some());
}

#[test]
fn ctrl_enter_without_a_track_tempo_applies_nothing_and_keeps_the_pane() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    let pane = tempo_pane(&h);
    assert_eq!(pane.track_bpm, None);
    assert_eq!(pane.rate, None);
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(h.player.take_calls(), [], "no track tempo, no rate");
    assert!(h.view().tempo.is_some());
}

#[test]
fn esc_resets_the_series_but_keeps_the_pane_visible() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.player.take_calls();
    h.press(Key::Esc);
    assert_eq!(h.player.take_calls(), []);
    let pane = tempo_pane(&h);
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
    assert_eq!(pane.taps, 0, "Esc clears the tap series");
    assert_eq!(pane.tapped_bpm, None);
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
}

#[test]
fn the_applied_rate_clamps_to_the_port_range() {
    let mut h = playing();
    track_tempo(&mut h, 60.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 100]);
    assert_eq!(
        tempo_pane(&h).rate,
        Some(4.0),
        "600 tapped over 60 track clamps"
    );
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(h.player.take_calls(), [PlayerCall::SetRate(4.0)]);
}

#[test]
fn hiding_the_pane_preserves_the_tap_series() {
    let mut h = playing();
    tap_at(&mut h, &[0, 500]);
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 2, "the series survives hide/show (ADR-0047)");
    assert_eq!(pane.tapped_bpm, Some(120.0));
    assert_eq!(
        pane.source,
        TempoSource::Tap,
        "a hidden pane returns to Tap"
    );
    assert!(!pane.auto_apply, "a hidden pane returns with the flag off");
}

#[test]
fn tap_auto_sets_the_rate_on_each_tap_without_enter() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    h.ctrl('a');
    assert!(tempo_pane(&h).auto_apply);
    h.player.take_calls();
    // The first tap spans no interval: nothing to track yet.
    h.ch('t');
    assert_eq!(set_rates(&mut h), [], "one tap estimates nothing");
    // The second tap yields an estimate: the rate follows at once, no Enter.
    h.advance_ms(500);
    h.ch('t');
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "Tap+auto applies the estimate on the tap");
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.2);
    assert_eq!(
        tempo_pane(&h).rate,
        Some(1.2),
        "with the flag on the pane shows the tracked rate"
    );
    // Tap+auto fills the graph payloads too (the Ext analog asserts live in panes.rs).
    let pane = tempo_pane(&h);
    assert_eq!(pane.tap_marks.len(), 2, "Tap+auto fills the trigger graph");
    assert_eq!(pane.tap_estimates.len(), 1, "Tap+auto fills the BPM plot");
    // A third tap at the same interval changes no estimate: no redundant SetRate.
    h.advance_ms(500);
    h.ch('t');
    assert_eq!(
        set_rates(&mut h),
        [],
        "an unchanged estimate sets nothing anew"
    );
    assert_eq!(tempo_pane(&h).taps, 3);
    // ctrl+Enter with the flag on keeps the tracked rate.
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), [], "ctrl+Enter keeps the tracked rate");
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.2);
    // A new interval moves the tracked rate: taps at 0/500/1000/1250 ms average
    // 416.7 ms → 144 bpm over the 100 bpm track. Ratio-aware matching (ADR-0053/0043
    // amendment 2027-01-02): 144 matches at half-time — 72 is closer to 100 than
    // 144 is — so the rate is 0.72, not the old forced 1:1 match of 1.44.
    h.advance_ms(250);
    h.ch('t');
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!(
        (rates[0] - 0.72).abs() < 1e-6,
        "144 tapped over 100 track at half-time: {}",
        rates[0]
    );
}

#[test]
fn transport_keys_work_while_the_pane_is_visible() {
    // The pane is not modal (ADR-0047): browsing and playback bindings keep working.
    let mut h = playing();
    h.player.take_calls();
    h.press(Key::Space);
    assert!(
        !h.player.take_calls().is_empty(),
        "Space plays on with the pane visible and the tree focused"
    );
    focus_tempo(&mut h);
    h.player.take_calls();
    h.press(Key::Space);
    assert!(
        !h.player.take_calls().is_empty(),
        "Space plays on with the pane focused: its context leaves transport to Global"
    );
    h.ch('L');
    assert!(h.view().looping, "the loop key works with the pane focused");
}

#[test]
fn marks_record_every_recorded_tap() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 50]);
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 1);
    assert_eq!(
        pane.tap_marks.len(),
        1,
        "an ignored key repeat leaves no mark"
    );
    h.advance_ms(500);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 2);
    assert_eq!(
        pane.tap_marks.len(),
        2,
        "every recorded tap marks the trigger graph"
    );
}

#[test]
fn estimates_record_from_the_second_tap_of_a_series() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.tap_estimates,
        vec![(0.0, 120.0)],
        "one point from the second tap of the series"
    );
    h.advance_ms(500);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.tap_estimates,
        vec![(0.5, 120.0), (0.0, 120.0)],
        "oldest first, one point per recorded tap with a computable estimate"
    );
    // The 2 s gap resets the series but not the display history.
    h.advance_ms(3_000);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 1, "the gap started a new series");
    assert_eq!(pane.tap_marks.len(), 4, "marks are display history");
    assert_eq!(pane.tap_estimates.len(), 2, "estimates are display history");
}

#[test]
fn tap_graphs_derive_ages_oldest_first_exactly_when_tap() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.advance_ms(250);
    h.tick();
    let pane = tempo_pane(&h);
    assert_eq!(
        pane.tap_marks,
        vec![0.75, 0.25],
        "trigger ages in seconds, oldest first"
    );
    assert_eq!(pane.tap_estimates, vec![(0.25, 120.0)]);
    // Ext carries no tap graphs, mirroring live's some-iff-Ext contract.
    h.ch('e');
    let pane = tempo_pane(&h);
    assert_eq!(pane.source, TempoSource::Ext);
    assert!(pane.tap_marks.is_empty() && pane.tap_estimates.is_empty());
    assert!(pane.live.is_some());
    // Back in Tap the graphs return, preserved across the switch.
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.tap_marks.len(), 2);
    assert_eq!(pane.tap_estimates.len(), 1);
}

#[test]
fn tap_rings_prune_by_window_with_the_test_clock() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.advance_ms(31_000);
    h.ch('t');
    // The gap reset the series; the push pruned both 31 s old marks, and the stale
    // estimate aged out of the plot.
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 1);
    assert_eq!(
        pane.tap_marks,
        vec![0.0],
        "entries older than 30 s leave the graph"
    );
    assert!(pane.tap_estimates.is_empty());
    // A second tap of the new series points the plot again; the stale point was pruned
    // from the ring on that push.
    h.advance_ms(500);
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.tap_marks, vec![0.5, 0.0]);
    assert_eq!(pane.tap_estimates, vec![(0.0, 120.0)]);
}

#[test]
fn tap_rings_clear_on_cancel_and_survive_hide_and_source_switches() {
    let mut h = playing();
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    // Hide preserves the display history.
    h.ch('p');
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.tap_marks.len(), 2);
    assert_eq!(pane.tap_estimates.len(), 1);
    // Source switches preserve it too (derived only while Tap).
    h.ch('e');
    h.ch('t');
    let pane = tempo_pane(&h);
    assert_eq!(pane.tap_marks.len(), 2);
    assert_eq!(pane.tap_estimates.len(), 1);
    // Cancel clears series and graphs.
    h.press(Key::Esc);
    let pane = tempo_pane(&h);
    assert_eq!(pane.taps, 0);
    assert!(pane.tap_marks.is_empty() && pane.tap_estimates.is_empty());
    assert!(h.view().tempo.is_some(), "Esc keeps the pane visible");
}

#[test]
fn ctrl_enter_applies_while_the_pane_is_visible_and_unfocused() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    // Taps resolve while the pane is visible and the tree holds focus.
    tap_at(&mut h, &[0, 500]);
    assert_eq!(h.view().focus, Pane::Tree);
    h.player.take_calls();
    h.ctrl_enter();
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "ctrl+Enter applies globally while visible");
    assert!((rates[0] - 1.2).abs() < 1e-6, "rate {}", rates[0]);
    assert_eq!(h.view().focus, Pane::Tree, "applying moves no focus");
}

#[test]
fn ctrl_enter_is_shadowed_by_search_text_entry() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 500]);
    h.ch('/');
    assert!(h.view().search.focused);
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(
        set_rates(&mut h),
        [],
        "text entry shadows the global apply key"
    );
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    // Leaving the input, the same key applies.
    h.press(Key::Esc);
    h.ctrl_enter();
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1);
    assert!((rates[0] - 1.2).abs() < 1e-6);
}

#[test]
fn ctrl_enter_does_nothing_while_the_pane_is_hidden() {
    let mut h = playing();
    track_tempo(&mut h, 100.0);
    tap_at(&mut h, &[0, 500]);
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(
        set_rates(&mut h),
        [],
        "the apply key is excluded while the pane is hidden"
    );
}

#[test]
fn enter_with_tempo_focus_plays_the_tree_cursor_file_from_the_start() {
    let mut h = setup(FILES).build();
    h.cursor_to("b.wav");
    focus_tempo(&mut h);
    assert_eq!(h.view().focus, Pane::Tempo);
    h.press(Key::Enter);
    assert_eq!(
        h.loads(),
        [path("b.wav")],
        "Enter with tempo focus activates the tree cursor row (ADR-0047 amendment)"
    );
    assert_eq!(h.view().focus, Pane::Tempo, "focus does not move");
    // Enter again restarts the playing file rather than reloading it.
    h.tick();
    h.player.take_calls();
    h.press(Key::Enter);
    assert!(
        h.loads().is_empty(),
        "the playing file restarts, not reloads"
    );
    assert_eq!(h.view().focus, Pane::Tempo);
}

#[test]
fn enter_with_tempo_focus_toggles_the_tree_cursor_directory() {
    let mut h = setup(&["dir/x.wav", "dir/y.wav", "z.wav"]).build();
    h.cursor_to("dir");
    focus_tempo(&mut h);
    h.press(Key::Enter);
    h.tick();
    assert!(
        h.tree().contains(&"  x.wav".to_string()),
        "Enter with tempo focus expands the tree cursor directory: {:?}",
        h.tree()
    );
    assert!(
        h.library_calls()
            .contains(&common::LibraryCall::List(path("dir"))),
        "the expansion lists the directory"
    );
    assert_eq!(h.view().focus, Pane::Tempo, "focus does not move");
    h.press(Key::Enter);
    h.tick();
    assert_eq!(
        h.tree(),
        vec!["dir/".to_string(), "z.wav".to_string()],
        "Enter again collapses it"
    );
}

#[test]
fn half_time_and_double_time_taps_keep_the_natural_rate() {
    // Ratio-aware matching (ADR-0053/0043 amendment 2027-01-02): a tapped beat an
    // octave away from the track matches at half- or double-time, so the track keeps
    // its natural rate instead of being shifted an octave by a forced 1:1 match.
    // Half-time tap (60 BPM) over a 120 BPM track: k = 2, rate 1.0 (old: 0.5).
    let mut h = playing();
    track_tempo(&mut h, 120.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 1000, 2000]);
    let pane = tempo_pane(&h);
    assert_eq!(pane.tapped_bpm, Some(60.0));
    assert_eq!(
        pane.rate,
        Some(1.0),
        "60 tapped over 120 track at double-time"
    );
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), [1.0], "the natural rate is applied");

    // Double-time tap (240 BPM) over the same track: k = 1/2, rate 1.0 (old: 2.0).
    let mut h = playing();
    track_tempo(&mut h, 120.0);
    focus_tempo(&mut h);
    tap_at(&mut h, &[0, 250, 500]);
    let pane = tempo_pane(&h);
    assert_eq!(pane.tapped_bpm, Some(240.0));
    assert_eq!(
        pane.rate,
        Some(1.0),
        "240 tapped over 120 track at half-time"
    );
    h.player.take_calls();
    h.ctrl_enter();
    assert_eq!(set_rates(&mut h), [1.0], "the natural rate is applied");
}

#[test]
fn tap_auto_applies_the_ratio_matched_rate() {
    // With the auto-apply flag on, a half-time tap series tracks at the natural rate.
    let mut h = playing();
    track_tempo(&mut h, 120.0);
    focus_tempo(&mut h);
    h.ctrl('a');
    h.player.take_calls();
    tap_at(&mut h, &[0, 1000]);
    let rates = set_rates(&mut h);
    assert_eq!(rates.len(), 1, "Tap+auto applies the estimate on the tap");
    assert!(
        (rates[0] - 1.0).abs() < 1e-6,
        "60 tapped over 120 track at double-time: {}",
        rates[0]
    );
}

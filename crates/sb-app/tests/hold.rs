//! Hold-to-loop scrubbing (ADR-0025).

mod common;

use common::*;
use sb_core::fakes::PlayerCall;
use sb_core::{
    Action, AdapterEvent, AppHandle, Basis, FacetValue, Frame, HoldWidth, Input, Key, KeyPress,
    Mods, PlayState, Priority, Provenance, Region, Tempo,
};

/// 80 ms at 44.1 kHz is 3 528 frames, so the loop runs 1 764 frames either side.
fn around(centre: u64) -> Region {
    Region::new(Frame(centre - 1_764), Frame(centre + 1_764)).unwrap()
}

const CROSSFADE: u64 = 882;

fn playing() -> H {
    let mut h = setup(&["a.wav"]).build();
    h.play("a.wav");
    h
}

#[test]
fn holding_loops_around_the_newest_pointer_position_once_per_tick() {
    let mut h = playing();
    h.act(Action::ScrubHold(0.5));
    h.act(Action::ScrubHold(0.6));
    h.tick();
    let region = around(264_600);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region,
            from: Frame(264_600),
            crossfade: CROSSFADE
        }]
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.hold, Some(region));
    assert_eq!(np.state, PlayState::Playing);

    h.act(Action::ScrubHold(0.6));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [],
        "an unmoved pointer sends nothing"
    );
}

#[test]
fn holding_near_the_start_keeps_the_loop_inside_the_file() {
    let mut h = playing();
    h.act(Action::ScrubHold(0.0));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region: Region::new(Frame(0), Frame(3_528)).unwrap(),
            from: Frame(0),
            crossfade: CROSSFADE
        }]
    );
}

#[test]
fn releasing_plays_on_from_the_playhead() {
    let mut h = playing();
    h.act(Action::TogglePlay);
    h.act(Action::ScrubHold(0.5));
    h.tick();
    h.player.take_calls();
    h.player.set_position(Some(Frame(219_000)));
    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), [PlayerCall::Release]);
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.hold, None);
    assert_eq!(np.state, PlayState::Playing);
    assert_eq!(np.position, Frame(219_000));
}

#[test]
fn a_click_between_ticks_plays_from_the_click() {
    let mut h = playing();
    h.act(Action::TogglePlay);
    h.tick();
    h.player.take_calls();
    h.act(Action::ScrubHold(0.5));
    assert!(
        h.view().animating,
        "a pending hold keeps a paused frontend ticking"
    );
    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [
            PlayerCall::Hold {
                region: around(220_500),
                from: Frame(220_500),
                crossfade: CROSSFADE
            },
            PlayerCall::Release
        ]
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );
}

#[test]
fn stop_forgets_the_hold() {
    let mut h = playing();
    h.act(Action::ScrubHold(0.5));
    h.tick();
    h.act(Action::Stop);
    h.tick();
    assert_eq!(h.view().now_playing.as_ref().unwrap().hold, None);
    h.player.take_calls();
    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), [], "letting go stays stopped");
}

#[test]
fn b_cycles_the_width_and_saves_it() {
    let mut h = playing();
    assert_eq!(h.view().hold, HoldWidth::Millis(80));
    let base = h.settings_store.save_count();
    h.ch('b');
    h.tick();
    assert_eq!(h.settings_store.save_count(), base + 1);
    assert_eq!(
        h.view().hold,
        HoldWidth::Beats {
            beats: 0.25,
            fallback: Some(80)
        },
        "no tempo yet, so the loop stays 80 ms wide"
    );
    for _ in 0..6 {
        h.ch('b');
    }
    h.tick();
    assert_eq!(
        h.view().hold,
        HoldWidth::Millis(80),
        "1/2, 1 beat, 1, 2, 4 bars, then ms again"
    );
}

#[test]
fn a_touchpad_scroll_holds_from_the_playhead_until_released() {
    let mut h = playing();
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.player.take_calls();
    // A quarter width of a whole-file view is a quarter of the file: 110 250 frames.
    h.act(Action::ScrubScroll(0.25));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region: around(210_250),
            from: Frame(210_250),
            crossfade: CROSSFADE
        }]
    );
    h.act(Action::ScrubScroll(-0.125));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region: around(155_125),
            from: Frame(155_125),
            crossfade: CROSSFADE
        }],
        "moves from the held frame, not the looping playhead"
    );
    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), [PlayerCall::Release]);
    assert_eq!(h.view().now_playing.as_ref().unwrap().hold, None);
}

#[test]
fn a_release_without_a_hold_does_nothing() {
    let mut h = playing();
    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), []);
}

fn feel() -> sb_core::ScrubFeel {
    sb_core::ScrubFeel {
        smoothing: std::time::Duration::from_millis(20),
        max_speed: 4.0,
        max_lag: std::time::Duration::from_millis(300),
        crossfade: std::time::Duration::from_millis(20),
    }
}

#[test]
fn letting_go_of_a_moving_hand_ends_exactly_where_it_is() {
    let mut h = playing();
    for tick in 0..6u32 {
        h.act(Action::RubberTo(0.1 + 0.05 * f64::from(tick)));
        h.tick();
        h.advance_ms(16);
    }
    h.player.take_calls();
    h.act(Action::RubberTo(0.5));
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls()[0],
        PlayerCall::Scrub {
            target: Frame(220_500),
            velocity: 0.0,
            feel: feel()
        }
    );
}

#[test]
fn the_playhead_stays_where_it_was_let_go_until_the_jump_there_is_heard() {
    let mut h = playing();
    let position = |h: &H| h.view().now_playing.as_ref().unwrap().position;
    h.act(Action::RubberTo(0.5));
    h.act(Action::RubberRelease);
    h.player.set_position(Some(Frame(1_000)));
    h.tick();
    assert_eq!(
        position(&h),
        Frame(220_500),
        "a reading from before the jump"
    );
    h.player.set_position(Some(Frame(220_900)));
    h.tick();
    assert_eq!(position(&h), Frame(220_900));
    h.player.set_position(Some(Frame(1_000)));
    h.tick();
    assert_eq!(position(&h), Frame(1_000), "readings count again");
}

#[test]
fn grabbing_scrubs_to_the_newest_target_once_per_tick() {
    let mut h = playing();
    h.act(Action::RubberTo(0.5));
    h.act(Action::RubberTo(0.25));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Scrub {
            target: Frame(110_250),
            velocity: 0.0,
            feel: feel()
        }]
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.position, Frame(110_250), "the hand, not the player");
    assert_eq!(np.state, PlayState::Playing);

    h.act(Action::RubberTo(0.25));
    h.tick();
    assert_eq!(h.player.take_calls(), [], "an unmoved hand sends nothing");
}

#[test]
fn a_scroll_grab_moves_from_the_playhead_then_from_the_hand() {
    let mut h = playing();
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.player.take_calls();
    h.act(Action::RubberBy(0.25));
    h.act(Action::RubberBy(-0.125));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Scrub {
            target: Frame(155_125),
            velocity: 0.0,
            feel: feel()
        }]
    );
}

#[test]
fn a_scroll_grab_accumulates_the_hand_unclamped_and_exposes_it() {
    let mut h = playing();
    h.act(Action::RubberBy(1.5));
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(
        np.hand,
        Some(1.5 * FRAMES as f64),
        "the hand runs past the end"
    );
    assert_eq!(
        np.position,
        Frame(FRAMES),
        "the audio target stays clamped to the file"
    );

    // Scrolling back accumulates from the hand, not from the clamped target: the overshoot
    // is kept, so the audio re-enters the file only once the hand does.
    h.act(Action::RubberBy(-0.75));
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.hand, Some(0.75 * FRAMES as f64));
    assert_eq!(np.position, Frame(FRAMES * 3 / 4));

    h.act(Action::RubberBy(-0.75));
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.hand, Some(0.0));
    assert_eq!(np.position, Frame(0));

    h.act(Action::RubberRelease);
    assert_eq!(h.view().now_playing.as_ref().unwrap().hand, None);
}

#[test]
fn letting_go_spins_up_even_without_a_tick_in_between() {
    let mut h = playing();
    h.act(Action::RubberTo(0.5));
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls(),
        [
            PlayerCall::Scrub {
                target: Frame(220_500),
                velocity: 0.0,
                feel: feel()
            },
            PlayerCall::ScrubEnd(std::time::Duration::from_millis(300))
        ]
    );
    h.tick();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );
}

#[test]
fn grabbing_ends_a_hold() {
    let mut h = playing();
    h.act(Action::ScrubHold(0.5));
    h.tick();
    h.act(Action::RubberTo(0.5));
    h.tick();
    assert_eq!(h.view().now_playing.as_ref().unwrap().hold, None);
}

#[test]
fn a_release_without_a_grab_does_nothing() {
    let mut h = playing();
    h.act(Action::RubberRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), []);
}

/// A loaded file that is stopped: played once, then stopped, with the player calls cleared.
fn stopped() -> H {
    let mut h = playing();
    h.act(Action::Stop);
    h.tick();
    h.player.take_calls();
    h
}

#[test]
fn grabbing_a_stopped_file_scrubs_audibly_but_stays_stopped() {
    let mut h = stopped();
    h.act(Action::RubberTo(0.5));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Scrub {
            target: Frame(220_500),
            velocity: 0.0,
            feel: feel()
        }],
        "the scrub sound plays"
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(
        np.state,
        PlayState::Stopped,
        "the grab does not restart playback"
    );
    assert_eq!(np.position, Frame(220_500), "the hand, not the player");
}

#[test]
fn letting_go_of_a_stopped_grab_rests_stopped_where_the_hand_is() {
    let mut h = stopped();
    h.act(Action::RubberTo(0.5));
    h.tick();
    h.player.take_calls();
    h.act(Action::RubberTo(0.25));
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Stop, PlayerCall::Seek(Frame(110_250))],
        "the sound ends and the playhead rests where the hand is"
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Stopped);
    assert_eq!(np.position, Frame(110_250));
    assert!(!np.scrubbing, "no spin-up follows a stopped grab");
    h.tick();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(110_250),
        "the player reads back at the rested position"
    );
}

#[test]
fn play_after_a_stopped_grab_starts_from_where_the_hand_rests() {
    let mut h = stopped();
    h.act(Action::RubberTo(0.5));
    h.tick();
    h.act(Action::RubberRelease);
    h.player.take_calls();
    h.act(Action::TogglePlay);
    h.tick();
    assert_eq!(h.player.take_calls(), [PlayerCall::Play]);
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Playing);
    assert_eq!(np.position, Frame(220_500));
}

#[test]
fn play_pressed_during_a_stopped_grab_spins_up_on_release() {
    let mut h = stopped();
    h.act(Action::RubberTo(0.5));
    h.tick();
    h.act(Action::TogglePlay);
    h.tick();
    h.player.take_calls();
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::ScrubEnd(std::time::Duration::from_millis(300))],
        "the hand never moved, so only the spin-up is sent"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );
}

#[test]
fn grabbing_after_the_end_rests_stopped_where_the_hand_is() {
    let mut h = playing();
    h.sink.emit(AdapterEvent::PlaybackEnded {
        path: path("a.wav"),
    });
    h.tick();
    h.player.take_calls();
    h.act(Action::RubberTo(0.5));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Scrub {
            target: Frame(220_500),
            velocity: 0.0,
            feel: feel()
        }]
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Stopped,
        "the end looks stopped, so the grab does not restart playback"
    );
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Stop, PlayerCall::Seek(Frame(220_500))]
    );
    h.act(Action::TogglePlay);
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Play],
        "play continues from where the hand rested, not from the start"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(220_500)
    );
}

/// A loaded file that is paused: played once, then paused, with the player calls cleared.
fn paused() -> H {
    let mut h = playing();
    h.act(Action::TogglePlay);
    h.tick();
    h.player.take_calls();
    h
}

#[test]
fn grabbing_a_paused_file_scrubs_audibly_but_stays_paused() {
    let mut h = paused();
    h.act(Action::RubberTo(0.5));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Scrub {
            target: Frame(220_500),
            velocity: 0.0,
            feel: feel()
        }],
        "the scrub sound plays"
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(
        np.state,
        PlayState::Paused,
        "the grab does not restart playback"
    );
    assert_eq!(np.position, Frame(220_500), "the hand, not the player");
}

#[test]
fn letting_go_of_a_paused_grab_rests_paused_where_the_hand_is() {
    let mut h = paused();
    h.act(Action::RubberTo(0.5));
    h.tick();
    h.player.take_calls();
    h.act(Action::RubberTo(0.25));
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Stop, PlayerCall::Seek(Frame(110_250))],
        "the sound ends and the playhead rests where the hand is"
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Paused);
    assert_eq!(np.position, Frame(110_250));
    assert!(!np.scrubbing, "no spin-up follows a paused grab");
    h.tick();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(110_250),
        "the player reads back at the rested position"
    );
}

#[test]
fn letting_go_of_a_paused_grab_without_a_tick_rests_paused() {
    let mut h = paused();
    h.act(Action::RubberTo(0.5));
    h.act(Action::RubberRelease);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Stop, PlayerCall::Seek(Frame(220_500))]
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Paused
    );
}

#[test]
fn play_after_a_paused_grab_resumes_from_where_the_hand_rests() {
    let mut h = paused();
    h.act(Action::RubberTo(0.5));
    h.tick();
    h.act(Action::RubberRelease);
    h.player.take_calls();
    h.act(Action::TogglePlay);
    h.tick();
    assert_eq!(h.player.take_calls(), [PlayerCall::Play]);
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Playing);
    assert_eq!(np.position, Frame(220_500));
}

#[test]
fn the_position_counts_as_scrubbing_until_the_spin_up_ends() {
    let mut h = playing();
    h.act(Action::RubberTo(0.5));
    h.tick();
    assert!(h.view().now_playing.as_ref().unwrap().scrubbing, "grabbed");
    h.act(Action::RubberRelease);
    h.tick();
    assert!(
        h.view().now_playing.as_ref().unwrap().scrubbing,
        "spinning up"
    );
    h.advance_ms(299);
    h.tick();
    assert!(
        h.view().now_playing.as_ref().unwrap().scrubbing,
        "still spinning up"
    );
    h.advance_ms(1);
    h.tick();
    assert!(!h.view().now_playing.as_ref().unwrap().scrubbing, "spun up");
}

#[test]
fn a_steady_drag_sends_the_hands_velocity_and_a_stop_sends_zero() {
    let mut h = playing();
    for tick in 0..12u64 {
        // 44 100 frames per second, in 16 ms ticks.
        h.act(Action::RubberTo(
            (100_000.0 + 705.6 * tick as f64) / FRAMES as f64,
        ));
        h.tick();
        h.advance_ms(16);
    }
    let velocities: Vec<f32> = h
        .player
        .take_calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Scrub { velocity, .. } => Some(velocity),
            _ => None,
        })
        .collect();
    let last = *velocities.last().unwrap();
    assert!((last - 44_100.0).abs() < 500.0, "{velocities:?}");

    for _ in 0..8 {
        h.tick();
        h.advance_ms(16);
    }
    let stopped: Vec<f32> = h
        .player
        .take_calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::Scrub { velocity, .. } => Some(velocity),
            _ => None,
        })
        .collect();
    assert_eq!(stopped.last(), Some(&0.0), "{stopped:?}");
    h.tick();
    assert_eq!(h.player.take_calls(), [], "then nothing while still");
}

#[test]
fn the_loop_key_loops_from_the_playhead_on_and_plays_on_when_let_go() {
    let mut h = playing();
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.act(Action::TogglePlay);
    h.tick();
    h.player.take_calls();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    let region = Region::new(Frame(100_000), Frame(103_528)).unwrap();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region,
            from: Frame(100_000),
            crossfade: CROSSFADE
        }]
    );
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!((np.hold, np.state), (Some(region), PlayState::Playing));

    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), [PlayerCall::Release]);
    assert_eq!(h.view().now_playing.as_ref().unwrap().hold, None);
}

#[test]
fn the_loop_key_starts_at_a_seek_still_pending() {
    let mut h = playing();
    h.act(Action::SeekToFraction(0.5));
    h.act(Action::HoldFromPlayhead);
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region: Region::new(Frame(220_500), Frame(224_028)).unwrap(),
            from: Frame(220_500),
            crossfade: CROSSFADE
        }]
    );
}

#[test]
fn scrolling_while_the_loop_key_is_down_moves_the_loops_start() {
    let mut h = playing();
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    h.player.take_calls();
    h.act(Action::ScrubScroll(0.25));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region: Region::new(Frame(210_250), Frame(213_778)).unwrap(),
            from: Frame(210_250),
            crossfade: CROSSFADE
        }]
    );
}

#[test]
fn nudging_moves_the_loop_by_a_fraction_of_the_file_and_adds_up() {
    let mut h = playing();
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    h.player.take_calls();
    h.act(Action::NudgeHold(0.1));
    h.act(Action::NudgeHold(-0.05));
    h.tick();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Hold {
            region: Region::new(Frame(122_050), Frame(125_578)).unwrap(),
            from: Frame(122_050),
            crossfade: CROSSFADE
        }]
    );
}

#[test]
fn nudging_back_from_the_end_of_the_file_moves_at_once() {
    let mut h = playing();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    let start = |h: &H| {
        let np = h.view().now_playing.as_ref().unwrap();
        np.hold.unwrap().start().0
    };
    h.act(Action::NudgeHold(2.0));
    h.tick();
    assert_eq!(start(&h), 441_000 - 3_528);
    h.act(Action::NudgeHold(-0.001));
    h.tick();
    assert_eq!(start(&h), 441_000 - 3_528 - 441);
}

#[test]
fn nudging_without_a_hold_does_nothing() {
    let mut h = playing();
    h.act(Action::NudgeHold(0.1));
    h.tick();
    assert_eq!(h.player.take_calls(), []);
}

fn loop_of(h: &H) -> Option<Region> {
    h.view().now_playing.as_ref().unwrap().loop_region
}

/// Plays a.wav and sets loop points at 100 000 for one hold width.
fn looping_a_range() -> (H, Region) {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("a.wav");
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    h.player.take_calls();
    h.act(Action::LoopHeld);
    let region = Region::new(Frame(100_000), Frame(103_528)).unwrap();
    (h, region)
}

#[test]
fn looping_the_held_region_sets_the_loop_before_letting_go() {
    let (mut h, region) = looping_a_range();
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::SetLoop(Some(region)), PlayerCall::Release]
    );
    assert!(h.view().looping);
    assert_eq!(loop_of(&h), Some(region));
    assert_eq!(h.view().now_playing.as_ref().unwrap().hold, None);
    h.act(Action::ScrubRelease);
    h.tick();
    assert_eq!(h.player.take_calls(), [], "letting go of the key is late");
}

#[test]
fn loop_points_are_kept_per_file_until_looping_is_switched_off() {
    let (mut h, region) = looping_a_range();
    h.play("b.wav");
    assert_eq!(loop_of(&h), None, "b.wav loops whole");
    h.cursor_to("a.wav");
    h.act(Action::Activate);
    h.tick();
    assert_eq!(loop_of(&h), Some(region));
    assert!(
        h.player
            .take_calls()
            .contains(&PlayerCall::SetLoop(Some(region)))
    );

    h.ch('L');
    assert_eq!(loop_of(&h), None);
    assert_eq!(h.player.take_calls(), [PlayerCall::SetLoop(None)]);
    h.ch('L');
    assert_eq!(loop_of(&h), None);
    let whole = Region::whole(441_000).unwrap();
    assert_eq!(h.player.take_calls(), [PlayerCall::SetLoop(Some(whole))]);
}

#[test]
fn looping_without_a_hold_does_nothing() {
    let mut h = playing();
    h.act(Action::LoopHeld);
    h.tick();
    assert_eq!(h.player.take_calls(), []);
    assert!(!h.view().looping);
}

#[test]
fn ctrl_up_and_down_resize_the_held_loop_from_its_start() {
    let mut h = playing();
    h.sink.emit(AdapterEvent::FacetReady {
        path: path("a.wav"),
        value: FacetValue::Tempo(Tempo {
            bpm: 60.0,
            basis: Basis::Name,
            map: None,
        }),
        provenance: Provenance {
            provider: "test".into(),
            version: "1".into(),
            confidence: None,
        },
        priority: Priority::Interactive,
    });
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    h.player.take_calls();
    // At 60 BPM a beat is 44 100 frames.
    for (key, frames) in [
        (Key::Up, 11_025),
        (Key::Up, 22_050),
        (Key::Down, 11_025),
        (Key::Down, 3_528),
    ] {
        h.app.dispatch(Input::Key(KeyPress::new(key, Mods::CTRL)));
        h.tick();
        let region = Region::new(Frame(100_000), Frame(100_000 + frames)).unwrap();
        assert_eq!(
            h.player.take_calls(),
            [PlayerCall::Hold {
                region,
                from: Frame(100_000),
                crossfade: CROSSFADE
            }]
        );
        assert_eq!(h.view().now_playing.as_ref().unwrap().hold, Some(region));
    }
}

#[test]
fn ctrl_up_without_a_hold_only_changes_the_width() {
    let mut h = playing();
    h.app
        .dispatch(Input::Key(KeyPress::new(Key::Up, Mods::CTRL)));
    h.tick();
    assert_eq!(h.player.take_calls(), []);
    assert!(matches!(
        h.view().hold,
        HoldWidth::Beats { beats: 0.25, .. }
    ));
}

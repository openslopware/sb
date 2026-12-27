mod common;

use common::*;
use sb_core::fakes::{LoadReply, PlayerCall};
use sb_core::{Action, AdapterEvent, Frame, Key, PlayState, Region, SeekStep, Settings};

const FILES: &[&str] = &["a.wav", "b.wav"];

fn playing(settings: Settings) -> H {
    let mut h = setup(FILES).settings(settings).build();
    h.play("a.wav");
    h
}

fn at(h: &mut H, frame: u64) {
    h.player.set_position(Some(Frame(frame)));
    h.tick();
}

fn seeks(h: &H) -> Vec<PlayerCall> {
    h.player.calls()
}

fn step(s: &str) -> SeekStep {
    s.parse().unwrap()
}

/// Expected frames for a 441 000-frame file at 44.1 kHz, derived from the seek-step defaults:
/// small step 2% =
/// 8 820 frames, large 10% = 44 100, fractions of N rounded to nearest, clamped to [0, N].
#[test]
fn seek_math_in_frames() {
    let cases: Vec<(&str, Settings, u64, Action, u64)> = vec![
        (
            "small forward",
            Settings::default(),
            100_000,
            fwd(false),
            108_820,
        ),
        (
            "small back",
            Settings::default(),
            100_000,
            back(false),
            91_180,
        ),
        (
            "large forward",
            Settings::default(),
            100_000,
            fwd(true),
            144_100,
        ),
        (
            "large back",
            Settings::default(),
            100_000,
            back(true),
            55_900,
        ),
        ("clamp at 0", Settings::default(), 5_000, back(false), 0),
        (
            "clamp at N",
            Settings::default(),
            440_000,
            fwd(false),
            FRAMES,
        ),
        (
            "seconds step",
            Settings {
                seek_small: step("0.25s"),
                ..Default::default()
            },
            100_000,
            fwd(false),
            111_025,
        ),
        (
            "fraction",
            Settings::default(),
            0,
            Action::SeekToFraction(0.5),
            220_500,
        ),
        (
            "fraction rounds",
            Settings::default(),
            0,
            Action::SeekToFraction(0.123),
            54_243,
        ),
        (
            "fraction above 1",
            Settings::default(),
            0,
            Action::SeekToFraction(1.5),
            FRAMES,
        ),
        (
            "fraction below 0",
            Settings::default(),
            9,
            Action::SeekToFraction(-0.2),
            0,
        ),
        (
            "width fraction",
            Settings::default(),
            100_000,
            Action::SeekByWidthFraction(0.25),
            210_250,
        ),
        (
            "width fraction backwards",
            Settings::default(),
            300_000,
            Action::SeekByWidthFraction(-0.25),
            189_750,
        ),
        (
            "one width is the whole file",
            Settings::default(),
            0,
            Action::SeekByWidthFraction(1.0),
            FRAMES,
        ),
        (
            "sensitivity",
            Settings {
                scroll_sensitivity: 2.0,
                ..Default::default()
            },
            100_000,
            Action::SeekByWidthFraction(0.25),
            320_500,
        ),
        (
            "inverted",
            Settings {
                invert_scroll: true,
                ..Default::default()
            },
            300_000,
            Action::SeekByWidthFraction(0.25),
            189_750,
        ),
        (
            "wheel notch",
            Settings::default(),
            100_000,
            Action::SeekLines(1.0),
            108_820,
        ),
        (
            "wheel notches back",
            Settings::default(),
            100_000,
            Action::SeekLines(-2.0),
            82_360,
        ),
        (
            "half notch",
            Settings::default(),
            100_000,
            Action::SeekLines(0.5),
            104_410,
        ),
    ];
    for (what, settings, from, action, expected) in cases {
        let mut h = playing(settings);
        at(&mut h, from);
        h.act(action);
        h.tick();
        assert_eq!(seeks(&h), [PlayerCall::Seek(Frame(expected))], "{what}");
        assert_eq!(
            h.view().now_playing.as_ref().unwrap().position,
            Frame(expected),
            "{what}: playhead"
        );
    }
}

fn fwd(large: bool) -> Action {
    Action::SeekStep {
        forward: true,
        large,
    }
}

fn back(large: bool) -> Action {
    Action::SeekStep {
        forward: false,
        large,
    }
}

#[test]
fn arrow_keys_map_to_small_and_shift_arrows_to_large_steps() {
    let mut h = playing(Settings::default());
    at(&mut h, 100_000);
    h.press(Key::Right);
    h.tick();
    h.shift(Key::Left);
    h.tick();
    assert_eq!(
        seeks(&h),
        [
            PlayerCall::Seek(Frame(108_820)),
            PlayerCall::Seek(Frame(64_720))
        ]
    );
}

#[test]
fn the_step_floor_is_20_ms_on_short_files() {
    let mut h = setup(FILES)
        .load_reply(LoadReply::Loaded {
            frames: Some(10_000),
            sample_rate: RATE,
        })
        .build();
    h.play("a.wav");
    h.press(Key::Right);
    h.tick();
    assert_eq!(
        seeks(&h),
        [PlayerCall::Seek(Frame(882))],
        "2% of 10 000 frames is 200, below 20 ms = 882 frames"
    );
}

#[test]
fn a_burst_of_seeks_is_coalesced_into_one_from_the_accumulated_target() {
    let mut h = playing(Settings::default());
    at(&mut h, 100_000);
    h.press(Key::Right);
    h.press(Key::Right);
    h.press(Key::Right);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(126_460),
        "the playhead shows the target before the seek is issued"
    );
    assert!(
        h.view().animating,
        "a pending seek keeps the frontend ticking"
    );
    h.tick();
    assert_eq!(seeks(&h), [PlayerCall::Seek(Frame(126_460))]);

    h.player.take_calls();
    for _ in 0..3 {
        h.act(Action::SeekByWidthFraction(0.1));
    }
    h.act(Action::SeekToFraction(0.2));
    h.act(Action::SeekLines(1.0));
    h.tick();
    assert_eq!(
        seeks(&h),
        [PlayerCall::Seek(Frame(97_020))],
        "newest absolute seek wins, later relative seeks build on it"
    );
}

#[test]
fn seeks_before_the_length_is_known_are_ignored() {
    let mut h = setup(FILES).load_reply(LoadReply::Silent).build();
    h.play("a.wav");
    h.press(Key::Right);
    h.act(Action::SeekToFraction(0.5));
    h.tick();
    assert!(seeks(&h).is_empty());
}

#[test]
fn seeks_without_a_file_do_nothing() {
    let mut h = setup(FILES).build();
    h.press(Key::Right);
    h.press(Key::Space);
    h.tick();
    assert!(h.player.calls().is_empty());
    assert_eq!(h.view().now_playing, None);
}

#[test]
fn the_playhead_follows_the_player_while_playing() {
    let mut h = playing(Settings::default());
    at(&mut h, 12_345);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(12_345)
    );
    assert!(h.view().animating);
}

#[test]
fn space_pauses_and_resumes() {
    let mut h = playing(Settings::default());
    h.press(Key::Space);
    assert_eq!(h.player.take_calls(), [PlayerCall::Pause]);
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Paused);
    assert!(!h.view().animating);
    h.press(Key::Space);
    assert_eq!(h.player.take_calls(), [PlayerCall::Play]);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );
}

#[test]
fn resuming_from_pause_in_loop_mode_starts_at_the_loop_points() {
    let mut h = setup(FILES).build();
    h.play("a.wav");
    // Lock in loop points at 100 000 for one hold width, as Enter on a hold does.
    h.player.set_position(Some(Frame(100_000)));
    h.tick();
    h.act(Action::HoldFromPlayhead);
    h.tick();
    h.act(Action::LoopHeld);
    let points = Region::new(Frame(100_000), Frame(103_528)).unwrap();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().loop_region,
        Some(points)
    );
    h.player.take_calls();
    // Pause inside the loop.
    at(&mut h, 101_000);
    h.press(Key::Space);
    assert_eq!(h.player.take_calls(), [PlayerCall::Pause]);
    h.press(Key::Space);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Seek(Frame(100_000)), PlayerCall::Play],
        "resume starts at the loop points' beginning"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(100_000)
    );
}

#[test]
fn resuming_from_pause_with_a_whole_file_loop_restarts_the_file() {
    let mut h = playing(Settings {
        looping: true,
        ..Settings::default()
    });
    h.tick();
    h.player.take_calls();
    at(&mut h, 200_000);
    h.press(Key::Space);
    assert_eq!(h.player.take_calls(), [PlayerCall::Pause]);
    h.press(Key::Space);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Seek(Frame(0)), PlayerCall::Play],
        "the whole file is the loop, so resume restarts it"
    );
}

#[test]
fn a_pending_seek_is_applied_before_resuming() {
    let mut h = playing(Settings::default());
    h.press(Key::Space);
    h.player.take_calls();
    h.act(Action::SeekToFraction(0.5));
    h.press(Key::Space);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Seek(Frame(220_500)), PlayerCall::Play]
    );
}

#[test]
fn seeking_keeps_the_play_state() {
    let mut h = playing(Settings::default());
    h.press(Key::Space);
    h.player.take_calls();
    h.press(Key::Right);
    h.tick();
    assert_eq!(h.player.calls(), [PlayerCall::Seek(Frame(8_820))]);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Paused
    );
}

#[test]
fn esc_stops_and_rewinds() {
    let mut h = playing(Settings::default());
    at(&mut h, 50_000);
    h.press(Key::Esc);
    h.tick();
    assert_eq!(h.player.calls(), [PlayerCall::Stop]);
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Stopped);
    assert_eq!(np.position, Frame(0));
    assert!(!h.view().animating);
    h.press(Key::Space);
    assert_eq!(h.player.calls().last(), Some(&PlayerCall::Play));
}

#[test]
fn r_restarts_from_the_beginning() {
    let mut h = playing(Settings::default());
    at(&mut h, 50_000);
    h.ch('r');
    assert_eq!(h.player.take_calls(), [PlayerCall::Seek(Frame(0))]);
    h.press(Key::Space);
    h.player.take_calls();
    h.ch('r');
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Seek(Frame(0)), PlayerCall::Play],
        "restart from pause plays"
    );
}

#[test]
fn at_the_end_playback_stops_with_the_playhead_at_the_end() {
    let mut h = playing(Settings::default());
    h.sink.emit(AdapterEvent::PlaybackEnded {
        path: path("a.wav"),
    });
    h.tick();
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.state, PlayState::Stopped);
    assert_eq!(np.position, Frame(FRAMES));
    assert!(!h.view().animating);
    h.player.set_position(Some(Frame(0)));
    h.tick();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().position,
        Frame(FRAMES),
        "the playhead stays at the end"
    );
    h.press(Key::Space);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Seek(Frame(0)), PlayerCall::Play],
        "play after the end starts over"
    );
}

#[test]
fn seeking_after_the_end_leaves_the_file_paused_at_the_target() {
    let mut h = playing(Settings::default());
    h.sink.emit(AdapterEvent::PlaybackEnded {
        path: path("a.wav"),
    });
    h.tick();
    h.act(Action::SeekToFraction(0.5));
    h.tick();
    assert_eq!(h.player.take_calls(), [PlayerCall::Seek(Frame(220_500))]);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Paused
    );
    h.press(Key::Space);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Play],
        "play resumes from the seek target"
    );
}

#[test]
fn loop_toggle_while_playing_only_sets_the_loop_region() {
    let mut h = playing(Settings::default());
    let whole = Region::new(Frame(0), Frame(FRAMES)).unwrap();
    h.ch('L');
    h.tick();
    assert!(h.view().looping);
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::SetLoop(Some(whole))],
        "no stop, reload or seek"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );
    h.ch('L');
    h.tick();
    assert!(!h.view().looping);
    assert_eq!(h.player.take_calls(), [PlayerCall::SetLoop(None)]);
}

#[test]
fn m_toggles_grid_mode_and_saves_it() {
    let mut h = playing(Settings::default());
    assert!(!h.view().grid_mode);
    let base = h.settings_store.save_count();
    h.ch('m');
    h.tick();
    assert!(h.view().grid_mode);
    assert_eq!(h.settings_store.save_count(), base + 1);
    assert_eq!(h.player.take_calls(), [], "no player call");
    h.ch('m');
    h.tick();
    assert!(!h.view().grid_mode);
}

#[test]
fn o_toggles_offbeat_and_saves_it() {
    let mut h = playing(Settings::default());
    assert!(!h.view().offbeat);
    let base = h.settings_store.save_count();
    h.ch('o');
    h.tick();
    assert!(h.view().offbeat);
    assert_eq!(h.settings_store.save_count(), base + 1);
    assert_eq!(h.player.take_calls(), [], "no player call");
    h.ch('o');
    h.tick();
    assert!(!h.view().offbeat);
}

#[test]
fn the_loop_is_reapplied_after_each_load() {
    let mut h = setup(FILES)
        .settings(Settings {
            looping: true,
            ..Default::default()
        })
        .build();
    h.press(Key::Down);
    h.settle();
    h.player.set_load_reply(LoadReply::Loaded {
        frames: Some(1_000),
        sample_rate: 8_000,
    });
    h.press(Key::Up);
    h.settle();
    assert_eq!(
        h.player.calls(),
        [
            PlayerCall::Load {
                path: path("b.wav"),
                play: true
            },
            PlayerCall::SetLoop(Some(Region::new(Frame(0), Frame(FRAMES)).unwrap())),
            PlayerCall::Load {
                path: path("a.wav"),
                play: true
            },
            PlayerCall::SetLoop(Some(Region::new(Frame(0), Frame(1_000)).unwrap())),
        ]
    );
}

#[test]
fn loop_toggle_before_the_file_is_loaded_takes_effect_on_load() {
    let mut h = setup(FILES).load_reply(LoadReply::Silent).build();
    h.play("a.wav");
    h.ch('L');
    h.tick();
    assert!(h.player.calls().is_empty(), "no length yet, no region");
    h.sink.emit(AdapterEvent::Loaded {
        path: path("a.wav"),
        frames: Some(500),
        sample_rate: RATE,
    });
    h.tick();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::SetLoop(Some(
            Region::new(Frame(0), Frame(500)).unwrap()
        ))]
    );
}

mod common;

use std::sync::Arc;

use common::*;
use sb_core::fakes::{AnalysisRequest, LoadReply, PlayerCall};
use sb_core::{
    AdapterEvent, AudioProps, Codec, FacetKind, FacetValue, Frame, Key, Level, PeakBucket, Peaks,
    PlayState, Priority, Provenance, Settings,
};

fn numbered(n: usize) -> Vec<&'static str> {
    (0..n)
        .map(|i| &*Box::leak(format!("f{i:02}.wav").into_boxed_str()))
        .collect()
}

fn props() -> AudioProps {
    AudioProps {
        sample_rate: RATE,
        channels: 2,
        bit_depth: Some(24),
        frames: Some(FRAMES),
        codec: Codec::Wav,
    }
}

fn peaks() -> Arc<Peaks> {
    Arc::new(Peaks {
        buckets: vec![
            PeakBucket {
                min: -0.5,
                max: 0.5,
                ..PeakBucket::default()
            };
            4
        ],
        frames: FRAMES,
    })
}

fn provenance() -> Provenance {
    Provenance {
        provider: "test".into(),
        version: "1".into(),
        confidence: None,
    }
}

fn select_only() -> Settings {
    Settings {
        autoplay: false,
        ..Settings::default()
    }
}

fn now_playing(h: &H) -> (std::path::PathBuf, PlayState) {
    let np = h.view().now_playing.as_ref().expect("a current file");
    (np.path.clone(), np.state)
}

#[test]
fn holding_down_across_20_files_loads_only_the_last_one() {
    let mut h = setup(&numbered(21)).build();
    for _ in 0..20 {
        h.press(Key::Down);
        h.advance_ms(30);
        h.tick();
    }
    assert!(h.loads().is_empty(), "no load while the key repeats");
    h.settle();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("f20.wav"),
            play: true
        }]
    );
    assert_eq!(
        h.analysis.requests(),
        [AnalysisRequest {
            path: path("f20.wav"),
            kinds: vec![FacetKind::Properties, FacetKind::Peaks, FacetKind::Tempo],
            priority: Priority::Interactive,
        }]
    );
}

#[test]
fn the_debounce_expires_after_80_ms() {
    let mut h = setup(&numbered(2)).build();
    h.press(Key::Down);
    h.advance_ms(79);
    h.tick();
    assert!(h.loads().is_empty(), "79 ms: still waiting");
    h.advance_ms(1);
    h.tick();
    assert_eq!(h.loads(), [path("f01.wav")]);
    h.advance_ms(500);
    h.tick();
    assert_eq!(h.loads().len(), 1, "fires once");
}

#[test]
fn the_debounce_follows_the_setting() {
    let settings = sb_core::Settings {
        audition_debounce_ms: 200,
        ..Default::default()
    };
    let mut h = setup(&numbered(2)).settings(settings).build();
    h.press(Key::Down);
    h.advance_ms(199);
    h.tick();
    assert!(h.loads().is_empty());
    h.advance_ms(1);
    h.tick();
    assert_eq!(h.loads(), [path("f01.wav")]);
}

#[test]
fn directories_are_not_auditioned_and_landing_on_one_cancels_a_pending_audition() {
    let mut h = setup(&["dir/x.wav", "a.wav"]).build();
    h.press(Key::Down);
    h.press(Key::Up);
    h.settle();
    assert!(h.loads().is_empty());
    assert!(h.analysis.requests().is_empty());
}

#[test]
fn with_autoplay_off_the_file_is_loaded_paused_and_still_analysed() {
    let mut h = setup(&numbered(2)).build();
    h.ch('a');
    assert!(!h.view().autoplay);
    h.press(Key::Down);
    h.settle();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("f01.wav"),
            play: false
        }]
    );
    assert_eq!(h.analysis.requests().len(), 1);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Paused
    );
}

#[test]
fn now_playing_shows_the_player_length_and_the_facets_of_the_current_file() {
    let mut h = setup(&numbered(2)).build();
    h.analysis.script(
        FacetKind::Properties,
        Ok(FacetValue::Properties(props()).into()),
    );
    h.analysis
        .script(FacetKind::Peaks, Ok(FacetValue::Peaks(peaks()).into()));
    h.press(Key::Down);
    h.settle();
    let np = h.view().now_playing.clone().expect("now playing");
    assert_eq!(np.path, path("f01.wav"));
    assert_eq!(np.name, "f01.wav");
    assert_eq!(np.state, PlayState::Playing);
    assert_eq!(np.frames, Some(FRAMES));
    assert_eq!(np.sample_rate, Some(RATE));
    assert_eq!(np.properties, Some(props()));
    assert_eq!(np.peaks, Some(peaks()));
    assert!(h.view().animating, "the playhead moves while playing");
}

#[test]
fn facets_and_player_events_for_another_file_are_ignored() {
    let mut h = setup(&numbered(2)).load_reply(LoadReply::Silent).build();
    h.press(Key::Down);
    h.settle();
    let other = path("f00.wav");
    h.sink.emit(AdapterEvent::FacetReady {
        path: other.clone(),
        value: FacetValue::Peaks(peaks()),
        provenance: provenance(),
        priority: Priority::Interactive,
    });
    h.sink.emit(AdapterEvent::Loaded {
        path: other.clone(),
        frames: Some(1),
        sample_rate: 8_000,
    });
    h.sink.emit(AdapterEvent::PlayerError {
        path: other,
        message: "stale".into(),
    });
    h.tick();
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.peaks, None);
    assert_eq!(np.frames, None, "still waiting for the current file");
    assert_eq!(h.view().status, None);
}

#[test]
fn the_waveform_waits_for_peaks_while_the_playhead_already_works() {
    let mut h = setup(&numbered(2)).build();
    h.play("f01.wav");
    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(
        np.peaks, None,
        "no peaks yet: the frontend shows a placeholder"
    );
    h.press(Key::Right);
    h.tick();
    assert_eq!(h.player.calls(), [PlayerCall::Seek(Frame(8_820))]);
}

#[test]
fn a_file_that_fails_to_load_shows_an_error_and_the_cursor_stays() {
    let mut h = setup(&numbered(3)).build();
    h.player
        .set_load_reply_for(path("f01.wav"), LoadReply::Error("not audio".into()));
    h.press(Key::Down);
    h.settle();
    let status = h.view().status.clone().expect("status");
    assert_eq!(status.level, Level::Error);
    assert!(status.text.contains("not audio"), "{}", status.text);
    assert_eq!(h.cursor_name(), "f01.wav");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Stopped
    );
    assert!(!h.view().animating);
    h.press(Key::Down);
    h.settle();
    assert_eq!(
        h.loads().last(),
        Some(&path("f02.wav")),
        "auditioning goes on"
    );
}

#[test]
fn a_failed_facet_is_reported_as_a_warning() {
    let mut h = setup(&numbered(2)).build();
    h.analysis
        .script(FacetKind::Peaks, Err("cannot decode".into()));
    h.press(Key::Down);
    h.settle();
    let status = h.view().status.clone().expect("status");
    assert_eq!(status.level, Level::Warn);
    assert!(status.text.contains("cannot decode"), "{}", status.text);
}

#[test]
fn enter_on_a_file_plays_it_from_the_start_at_once() {
    let mut h = setup(&numbered(2)).build();
    h.ch('a');
    h.press(Key::Enter);
    h.tick();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("f00.wav"),
            play: true
        }],
        "no debounce, and it plays even with autoplay off"
    );
    h.player.take_calls();
    h.player.set_position(Some(Frame(50_000)));
    h.tick();
    h.ch('l');
    h.tick();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Seek(Frame(0))],
        "the loaded file restarts without a reload"
    );
}

#[test]
fn a_new_file_replaces_the_previous_one() {
    let mut h = setup(&numbered(3)).build();
    h.play("f01.wav");
    h.press(Key::Down);
    h.settle();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("f02.wav"),
            play: true
        }]
    );
    assert_eq!(h.view().now_playing.as_ref().unwrap().path, path("f02.wav"));
}

#[test]
fn a_pending_audition_keeps_the_view_animating_until_it_fires() {
    let mut h = setup(&numbered(3)).build();
    assert!(!h.view().animating);
    h.press(Key::Down);
    assert!(
        h.view().animating,
        "the frontend must keep ticking for the debounce to fire"
    );
    h.settle();
    assert_eq!(h.loads(), [path("f01.wav")]);
}

#[test]
fn with_play_on_select_off_a_playing_file_survives_a_cursor_move() {
    let mut h = setup(&numbered(3)).settings(select_only()).build();
    h.play("f00.wav");
    let requests = h.analysis.requests().len();
    h.press(Key::Down);
    h.settle();
    assert!(h.loads().is_empty());
    assert_eq!(
        h.analysis.requests().len(),
        requests,
        "no analysis for the row"
    );
    assert_eq!(now_playing(&h), (path("f00.wav"), PlayState::Playing));
    assert_eq!(h.cursor_name(), "f01.wav");
}

#[test]
fn with_play_on_select_off_a_paused_file_survives_a_cursor_move() {
    let mut h = setup(&numbered(3)).settings(select_only()).build();
    h.play("f00.wav");
    h.press(Key::Space);
    h.press(Key::Down);
    h.settle();
    assert!(h.loads().is_empty());
    assert_eq!(now_playing(&h), (path("f00.wav"), PlayState::Paused));
}

#[test]
fn a_preview_never_blocks_the_next_preview() {
    let mut h = setup(&numbered(3)).settings(select_only()).build();
    h.press(Key::Down);
    h.settle();
    h.press(Key::Down);
    h.settle();
    assert_eq!(
        h.player.calls(),
        [
            PlayerCall::Load {
                path: path("f01.wav"),
                play: false
            },
            PlayerCall::Load {
                path: path("f02.wav"),
                play: false
            }
        ]
    );
}

#[test]
fn a_stopped_or_ended_file_gives_way_to_the_next_preview() {
    let mut h = setup(&numbered(3)).settings(select_only()).build();
    h.play("f00.wav");
    h.press(Key::Esc);
    h.press(Key::Down);
    h.settle();
    assert_eq!(h.loads(), [path("f01.wav")], "after a stop");

    h.play("f01.wav");
    h.sink.emit(AdapterEvent::PlaybackEnded {
        path: path("f01.wav"),
    });
    h.tick();
    h.press(Key::Down);
    h.settle();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("f02.wav"),
            play: false
        }],
        "after the end"
    );
}

#[test]
fn a_preview_once_played_is_held() {
    let mut h = setup(&numbered(3)).settings(select_only()).build();
    h.press(Key::Down);
    h.settle();
    h.player.take_calls();
    h.press(Key::Space);
    h.press(Key::Down);
    h.settle();
    assert!(h.loads().is_empty());
    assert_eq!(now_playing(&h), (path("f01.wav"), PlayState::Playing));
}

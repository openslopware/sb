mod common;

use std::num::{NonZeroU16, NonZeroU32};

use common::*;
use sb_core::fakes::LoadReply;
use sb_core::{AdapterEvent, Pcm};

fn pcm(complete: bool) -> Pcm {
    Pcm::from_interleaved(
        NonZeroU32::new(44_100).unwrap(),
        NonZeroU16::new(2).unwrap(),
        vec![0.5; 2_000],
        complete,
    )
}

#[test]
fn the_players_audio_of_a_loaded_file_is_shown_and_follows_each_tick() {
    let mut h = setup(&["a.wav"]).build();
    let decoding = pcm(false);
    h.player.set_pcm(Some(decoding.clone()));
    h.play("a.wav");
    assert_eq!(h.view().now_playing.as_ref().unwrap().pcm, Some(decoding));

    let done = pcm(true);
    h.player.set_pcm(Some(done.clone()));
    h.tick();

    assert_eq!(h.view().now_playing.as_ref().unwrap().pcm, Some(done));
}

#[test]
fn no_audio_is_shown_before_the_file_is_loaded() {
    let mut h = setup(&["a.wav"]).load_reply(LoadReply::Silent).build();
    h.player.set_pcm(Some(pcm(false)));
    h.play("a.wav");

    assert_eq!(h.view().now_playing.as_ref().unwrap().pcm, None);
}

#[test]
fn no_audio_is_shown_after_a_player_error() {
    let mut h = setup(&["a.wav"]).build();
    h.player.set_pcm(Some(pcm(true)));
    h.play("a.wav");

    h.sink.emit(AdapterEvent::PlayerError {
        path: path("a.wav"),
        message: "broken".into(),
    });
    h.tick();

    assert_eq!(h.view().now_playing.as_ref().unwrap().pcm, None);
}

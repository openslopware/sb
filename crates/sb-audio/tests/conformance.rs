use sb_audio::AudioPlayer;
use sb_core::conformance::{CaptureOutput, check_player};
use sb_core::{EventSink, Player};

/// Forces `SB_AUDIO_OUTPUT` once per process: the variable when set, else `fake` (the
/// hermetic headless engine). See tests/player.rs.
fn force_test_engine() {
    static FORCED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    FORCED.get_or_init(|| {
        if std::env::var("SB_AUDIO_OUTPUT").is_err() {
            // SAFETY: the single writer, before any player thread exists.
            unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "fake") };
        }
    });
}

fn make(sink: EventSink) -> (Box<dyn Player>, Box<dyn CaptureOutput>) {
    force_test_engine();
    let (player, capture) = AudioPlayer::with_capture(sink).expect("player with capture");
    (Box::new(player), Box::new(capture))
}

#[test]
fn passes_the_player_conformance_kit() {
    check_player(&make).unwrap_or_else(|e| panic!("{e}"));
}

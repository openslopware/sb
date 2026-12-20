use sb_audio::GstPlayer;
use sb_core::conformance::{CaptureOutput, check_player};
use sb_core::{EventSink, Player};

fn make(sink: EventSink) -> (Box<dyn Player>, Box<dyn CaptureOutput>) {
    let (player, capture) = GstPlayer::with_capture(sink).expect("player with capture");
    (Box::new(player), Box::new(capture))
}

#[test]
fn passes_the_player_conformance_kit() {
    check_player(&make).unwrap_or_else(|e| panic!("{e}"));
}

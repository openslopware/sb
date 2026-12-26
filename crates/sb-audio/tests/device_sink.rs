//! `GstPlayer::new` honours `SB_AUDIO_SINK`. Its own test binary, because the variable is
//! process-wide. Pins `SB_AUDIO_OUTPUT=gst`: the variable selects the GStreamer engine
//! explicitly, since the unset default prefers PipeWire when compiled in.

use std::time::{Duration, Instant};

use sb_audio::GstPlayer;
use sb_core::conformance::{Content, FixtureDir, FixtureSpec, Format};
use sb_core::{AdapterEvent, Player, event_channel};

#[test]
fn plays_through_the_sink_named_by_sb_audio_sink() {
    // SAFETY: the only test in this binary; no other thread reads the environment.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "gst") };
    // SAFETY: as above.
    unsafe { std::env::set_var("SB_AUDIO_SINK", "no-such-element-xyz") };
    let (sink, _queue, _wake) = event_channel();
    assert!(
        GstPlayer::new(sink).is_err(),
        "an unknown sink is an InitError"
    );
    // SAFETY: as above.
    unsafe { std::env::set_var("SB_AUDIO_SINK", "fakesink sync=true") };
    let dir = FixtureDir::new().unwrap();
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 48_000,
        channels: 2,
        frames: 4_800,
        content: Content::Noise { seed: 3 },
    };
    let f = dir.write("tone", spec).unwrap();
    let (sink, queue, _wake) = event_channel();
    let mut player = GstPlayer::new(sink).expect("player on fakesink");
    let started = Instant::now();
    player.load(&f.path, true);
    let mut events = Vec::new();
    while !events
        .iter()
        .any(|e| matches!(e, AdapterEvent::PlaybackEnded { .. }))
    {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "events: {events:?}"
        );
        events.extend(queue.recv_timeout(Duration::from_millis(10)));
    }
    assert!(
        started.elapsed() >= Duration::from_millis(90),
        "a synced sink plays in real time (100 ms file)"
    );
    assert_eq!(
        events[0],
        AdapterEvent::Loaded {
            path: f.path.clone(),
            frames: Some(4_800),
            sample_rate: 48_000
        }
    );
}

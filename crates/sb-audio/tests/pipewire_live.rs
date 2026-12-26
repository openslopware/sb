//! Live PipeWire session test (ADR-0039): plays through the real session daemon, so it runs
//! only when `SB_PIPEWIRE_TEST=1` is set; without it the test returns immediately. Run with:
//!
//!   SB_PIPEWIRE_TEST=1 cargo test -p sb-audio --all-features --test pipewire_live
//!
//! The test pins `SB_AUDIO_OUTPUT=pipewire` and points `SB_AUDIO_SINK` at a bogus element:
//! if the engine fell back to GStreamer, player creation would fail, so a passing run proves
//! the PipeWire engine played the file. Its own test binary, because the variables are
//! process-wide. Timing is generous: the session chain adds real output latency, and the
//! pause command reaches the engine asynchronously, so the frozen position is captured only
//! after the pause has taken effect.

use std::time::{Duration, Instant};

use sb_audio::GstPlayer;
use sb_core::conformance::{Content, FixtureDir, FixtureSpec, Format};
use sb_core::{AdapterEvent, Player, event_channel};

const TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn plays_through_the_session_daemon() {
    if std::env::var("SB_PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: SB_PIPEWIRE_TEST is not 1 (needs the live session daemon)");
        return;
    }
    // SAFETY: the only test in this binary; set before the player spawns its threads.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "pipewire") };
    // SAFETY: as above. A bogus sink makes any GStreamer fallback fail loudly.
    unsafe { std::env::set_var("SB_AUDIO_SINK", "no-such-element-pw-live") };

    let dir = FixtureDir::new().expect("fixture dir");
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 48_000,
        channels: 2,
        frames: 48_000 * 3,
        content: Content::Noise { seed: 7 },
    };
    let fixture = dir.write("pw-live", spec).expect("fixture");

    let (sink, queue, _wake) = event_channel();
    let mut player = GstPlayer::new(sink).expect("player on the PipeWire engine");
    player.load(&fixture.path, true);

    enum Phase {
        Playing,
        /// Pause sent at this instant; the frozen position is captured once it took effect.
        Pausing(Instant),
        /// Paused at this position since this instant.
        Paused(u64, Instant),
        Resumed,
    }

    let started = Instant::now();
    let mut events: Vec<AdapterEvent> = Vec::new();
    let mut phase = Phase::Playing;
    // Playhead smoothness watch: while playing, the position must keep advancing in small
    // steps. The negotiated buffering alone used to freeze it for ~256 ms at a time
    // (ADR-0039 spike); the engine now interpolates the wall clock between process-callback
    // boundaries, so a long freeze means a regression. The watch starts at the first
    // nonzero position, so stream startup latency is not counted.
    let mut watch: Option<(u64, Instant)> = None;
    loop {
        assert!(started.elapsed() < TIMEOUT, "timed out; events: {events:?}");
        if let Some(e) = queue.recv_timeout(Duration::from_millis(20)) {
            events.push(e);
        }
        events.extend(queue.drain());
        if let Some(e) = events
            .iter()
            .find(|e| matches!(e, AdapterEvent::PlayerError { .. }))
        {
            panic!("player error: {e:?}");
        }
        let position = player.position().map_or(0, |f| f.0);
        if matches!(phase, Phase::Playing | Phase::Resumed) && position > 0 {
            match watch {
                Some((last, at)) if position == last => {
                    assert!(
                        at.elapsed() < Duration::from_millis(200),
                        "playhead frozen for {:?} at {position} frames while playing",
                        at.elapsed()
                    );
                }
                _ => watch = Some((position, Instant::now())),
            }
        } else {
            watch = None;
        }
        phase = match phase {
            Phase::Playing if position >= 24_000 => {
                player.pause();
                Phase::Pausing(Instant::now())
            }
            Phase::Pausing(sent) if sent.elapsed() >= Duration::from_millis(200) => {
                Phase::Paused(position, Instant::now())
            }
            Phase::Paused(frozen, at) => {
                assert_eq!(position, frozen, "position moved while paused");
                if at.elapsed() >= Duration::from_millis(300) {
                    player.play();
                    Phase::Resumed
                } else {
                    Phase::Paused(frozen, at)
                }
            }
            other => other,
        };
        if matches!(phase, Phase::Resumed)
            && events
                .iter()
                .any(|e| matches!(e, AdapterEvent::PlaybackEnded { .. }))
        {
            break;
        }
    }

    let loaded = events
        .iter()
        .find(|e| matches!(e, AdapterEvent::Loaded { .. }))
        .expect("never loaded");
    assert_eq!(
        loaded,
        &AdapterEvent::Loaded {
            path: fixture.path.clone(),
            frames: Some(spec.frames),
            sample_rate: spec.sample_rate,
        }
    );
    assert!(
        !matches!(phase, Phase::Playing | Phase::Pausing(_)),
        "the position never advanced past 24000"
    );
}

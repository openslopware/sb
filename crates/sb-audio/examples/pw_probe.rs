//! Manual PipeWire output probe (ADR-0039): plays a generated file through the PipeWire
//! engine, prints the position as it advances, pauses and resumes, seeks mid-playback and
//! lets the tail finish.
//!
//! Run with the session daemon up:
//!   cargo run -p sb-audio --example pw_probe
//! `RUST_LOG=sb_audio=debug` shows the stream state transitions. The probe sets
//! SB_AUDIO_OUTPUT=pipewire itself and points SB_AUDIO_SINK at a bogus element: if the
//! engine fell back to GStreamer, player creation would fail, so a passing run proves the
//! PipeWire engine played the file. `pw-dump` during playback shows the samplebrowser
//! node.

use std::time::{Duration, Instant};

use sb_audio::GstPlayer;
use sb_core::conformance::{Content, FixtureDir, FixtureSpec, Format};
use sb_core::{AdapterEvent, Frame, Player, event_channel};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("sb_audio=info"))
        .init();
    // SAFETY: single-threaded here, before the player spawns its threads.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "pipewire") };
    // SAFETY: as above. A bogus sink makes any GStreamer fallback fail loudly.
    unsafe { std::env::set_var("SB_AUDIO_SINK", "no-such-element-pw-probe") };

    let dir = FixtureDir::new().expect("fixture dir");
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 48_000,
        channels: 2,
        frames: 48_000 * 4,
        content: Content::Noise { seed: 7 },
    };
    let fixture = dir.write("pw-probe", spec).expect("fixture");
    println!(
        "probe file: {} ({} frames at {} Hz, {} ch)",
        fixture.path.display(),
        spec.frames,
        spec.sample_rate,
        spec.channels
    );

    let (sink, queue, _wake) = event_channel();
    let mut player = GstPlayer::new(sink).expect("player on the PipeWire engine");
    player.load(&fixture.path, true);

    let started = Instant::now();
    let mut events: Vec<AdapterEvent> = Vec::new();
    let mut paused_at: Option<(Instant, u64)> = None;
    let mut resumed = false;
    let mut sought = false;
    let mut dumped = false;
    let mut max_position = 0u64;
    let mut last_print = Instant::now();
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "timed out; events: {events:?}"
        );
        if let Some(e) = queue.recv_timeout(Duration::from_millis(50)) {
            println!("[{:5.2}s] event: {e:?}", started.elapsed().as_secs_f64());
            events.push(e);
        }
        events.extend(queue.drain());
        if last_print.elapsed() >= Duration::from_millis(250) {
            last_print = Instant::now();
            let position = player.position().map_or(0, |f| f.0);
            max_position = max_position.max(position);
            println!(
                "[{:5.2}s] position: {position} frames ({:.2}s)",
                started.elapsed().as_secs_f64(),
                position as f64 / f64::from(spec.sample_rate)
            );
        }
        let elapsed = started.elapsed();
        if !dumped && elapsed >= Duration::from_millis(600) {
            dumped = true;
            match pw_dump_shows_node() {
                Some(found) => {
                    println!("pw-dump shows the samplebrowser node: {found}");
                    assert!(found, "the stream node is not in the PipeWire graph");
                }
                None => println!("pw-dump not available; skipping the node check"),
            }
        }
        if paused_at.is_none() && elapsed >= Duration::from_millis(800) {
            let position = player.position().map_or(0, |f| f.0);
            println!(
                "[{:5.2}s] pausing at frame {position}",
                elapsed.as_secs_f64()
            );
            player.pause();
            paused_at = Some((Instant::now(), position));
        }
        if let Some((at, position)) = paused_at
            && !resumed
            && at.elapsed() >= Duration::from_millis(400)
        {
            let now = player.position().map_or(0, |f| f.0);
            println!(
                "[{:5.2}s] paused for 400 ms: position {now} (was {position})",
                elapsed.as_secs_f64()
            );
            assert_eq!(now, position, "position moved while paused");
            player.play();
            resumed = true;
        }
        if resumed && !sought && elapsed >= Duration::from_millis(1800) {
            sought = true;
            println!("[{:5.2}s] seeking to frame 48000", elapsed.as_secs_f64());
            player.seek(Frame(48_000));
        }
        if events
            .iter()
            .any(|e| matches!(e, AdapterEvent::PlaybackEnded { .. }))
        {
            break;
        }
        if let Some(e) = events
            .iter()
            .find(|e| matches!(e, AdapterEvent::PlayerError { .. }))
        {
            panic!("player error: {e:?}");
        }
    }

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Loaded { .. })),
        "never loaded; events: {events:?}"
    );
    assert!(resumed, "never reached the resume point");
    assert!(sought, "never reached the seek point");
    assert!(
        max_position > 48_000,
        "position never advanced past the start: {max_position}"
    );
    println!(
        "OK: played through PipeWire, pause froze the position, seek completed, tail finished (max position {max_position} frames)"
    );

    // A second load tears the stream down and creates a new one (Stop then Start).
    println!("reloading to exercise stream teardown and recreation");
    let reloaded = Instant::now();
    events.clear();
    player.load(&fixture.path, true);
    loop {
        assert!(
            reloaded.elapsed() < Duration::from_secs(10),
            "reload timed out; events: {events:?}"
        );
        if let Some(e) = queue.recv_timeout(Duration::from_millis(50)) {
            println!("[{:5.2}s] event: {e:?}", reloaded.elapsed().as_secs_f64());
            events.push(e);
        }
        events.extend(queue.drain());
        if events
            .iter()
            .any(|e| matches!(e, AdapterEvent::Loaded { .. }))
            && player.position().is_some_and(|f| f.0 > 0)
        {
            break;
        }
        if let Some(e) = events
            .iter()
            .find(|e| matches!(e, AdapterEvent::PlayerError { .. }))
        {
            panic!("player error on reload: {e:?}");
        }
    }
    println!(
        "OK: reload streamed again (position {:?})",
        player.position()
    );
}

/// Whether `pw-dump` lists the samplebrowser stream node; None when pw-dump is missing.
fn pw_dump_shows_node() -> Option<bool> {
    let output = std::process::Command::new("pw-dump").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    Some(text.contains("samplebrowser"))
}

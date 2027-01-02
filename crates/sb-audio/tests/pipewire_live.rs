//! Live PipeWire session test (ADR-0039): plays through the real session daemon, so it runs
//! only when `SB_PIPEWIRE_TEST=1` is set; without it the test returns immediately. Run with:
//!
//!   SB_PIPEWIRE_TEST=1 cargo test -p sb-audio --all-features --test pipewire_live
//!
//! The tests pin `SB_AUDIO_OUTPUT=pipewire`: an explicit engine choice never falls back to
//! another engine, so a passing run proves the PipeWire engine played the file. Its own test binary, because the variables are
//! process-wide; both tests set the same values before their players spawn. Timing is
//! generous: the session chain adds real output latency, and the pause command reaches the
//! engine asynchronously, so the frozen position is captured only after the pause has taken
//! effect.

use std::time::{Duration, Instant};

use sb_audio::AudioPlayer;
use sb_core::conformance::{Content, FixtureDir, FixtureSpec, Format};
use sb_core::{AdapterEvent, OutputDevices, Player, event_channel};

const TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn plays_through_the_session_daemon() {
    if std::env::var("SB_PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: SB_PIPEWIRE_TEST is not 1 (needs the live session daemon)");
        return;
    }
    // SAFETY: both tests in this binary set the same value before their players spawn.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "pipewire") };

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
    let mut player = AudioPlayer::new(sink).expect("player on the PipeWire engine");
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
            // The stream clock reports a real delay to the device once playing
            // (ADR-0053): the measured latency is non-zero, not the zero workaround.
            assert!(
                player.output_latency() > Duration::ZERO,
                "the measured output latency is zero while playing"
            );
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

/// Regression: a stream whose rate differs from the graph clock rate. `pw_time` ticks run
/// at the graph clock rate (`pw_time.rate`), not the stream rate — on this machine's 48 kHz
/// graph (`clock.allowed-rates: [48000]`) a 96 kHz stream ticks at 48000/s — so the engine
/// must scale tick deltas into stream frames. Counting them one-to-one published the
/// position at half speed on 96 kHz tracks, which made the frontend's playhead smoothing
/// sawtooth and the cursor-centred waveform wobble. The fixture is digital silence (the
/// impulse sits on the last frame): nothing audible reaches the monitors.
#[test]
fn position_tracks_wall_clock_at_a_non_graph_rate() {
    if std::env::var("SB_PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: SB_PIPEWIRE_TEST is not 1 (needs the live session daemon)");
        return;
    }
    // SAFETY: both tests in this binary set the same value before their players spawn.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "pipewire") };

    let dir = FixtureDir::new().expect("fixture dir");
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 96_000,
        channels: 2,
        frames: 96_000 * 4,
        content: Content::Impulse { at: 96_000 * 4 - 1 },
    };
    let fixture = dir.write("pw-live-96k", spec).expect("fixture");

    let (sink, queue, _wake) = event_channel();
    let mut player = AudioPlayer::new(sink).expect("player on the PipeWire engine");
    player.load(&fixture.path, true);

    // Sample (position, wall instant) pairs while playing. Once two samples span at least
    // 500 ms, the position must have advanced at the source rate within 15%: the output
    // latency shifts both samples equally and cancels in the delta. One-to-one tick
    // counting would measure 0.5x here.
    let started = Instant::now();
    let mut first: Option<(u64, Instant)> = None;
    loop {
        assert!(
            started.elapsed() < TIMEOUT,
            "timed out waiting for the rate sample"
        );
        if let Some(e) = queue.recv_timeout(Duration::from_millis(20)) {
            if matches!(e, AdapterEvent::PlayerError { .. }) {
                panic!("player error: {e:?}");
            }
            assert!(
                !matches!(e, AdapterEvent::PlaybackEnded { .. }),
                "playback ended before the rate could be measured"
            );
        }
        let position = player.position().map_or(0, |f| f.0);
        if position == 0 {
            continue;
        }
        let now = Instant::now();
        match first {
            None => first = Some((position, now)),
            Some((p0, t0)) if now.duration_since(t0) >= Duration::from_millis(500) => {
                let wall = now.duration_since(t0).as_secs_f64();
                let advanced = position.saturating_sub(p0) as f64;
                let ratio = advanced / (wall * f64::from(spec.sample_rate));
                assert!(
                    (0.85..=1.15).contains(&ratio),
                    "position advanced at {ratio:.2}x the source rate over {wall:.2}s \
                     ({advanced} frames); pw_time ticks must be scaled by pw_time.rate"
                );
                break;
            }
            Some(_) => {}
        }
    }
}

/// ADR-0052: the output enumeration lists the session's sinks with their channel pairs,
/// and a selection that cannot be honored (a target id no device answers to) falls back
/// to the default routing with an `OutputError` notice instead of failing the load.
#[test]
fn enumeration_lists_the_session_sinks() {
    if std::env::var("SB_PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: SB_PIPEWIRE_TEST is not 1 (needs the live session daemon)");
        return;
    }
    // SAFETY: all tests in this binary set the same value before their players spawn.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "pipewire") };

    let (sink, queue, _wake) = event_channel();
    let mut player = AudioPlayer::new(sink).expect("player on the PipeWire engine");
    let mut outputs = player.output_devices();

    outputs.refresh();
    let started = Instant::now();
    let targets = loop {
        assert!(
            started.elapsed() < TIMEOUT,
            "no OutputsListed event arrived"
        );
        match queue.recv_timeout(Duration::from_millis(50)) {
            Some(AdapterEvent::OutputsListed { targets }) => break targets,
            Some(AdapterEvent::OutputError { message }) => {
                panic!("enumeration failed: {message}")
            }
            Some(_) => {}
            None => {}
        }
    };
    assert!(
        !targets.is_empty(),
        "the session has at least one output sink"
    );
    for target in &targets {
        assert!(!target.id.is_empty(), "every target carries an id");
        assert!(
            !target.device.is_empty(),
            "every target carries a device name"
        );
    }
    eprintln!(
        "enumerated {} targets: {:?}",
        targets.len(),
        targets
            .iter()
            .map(|t| (&t.device, t.channels))
            .collect::<Vec<_>>()
    );

    // A target no device answers to: the session manager ignores the unresolvable
    // target.object and links the stream to the default sink anyway (verified with a
    // silent pw-cat probe, 2027-01-01), so the load must complete with no PlayerError.
    outputs.select(Some("alsa_output.no-such-device"));
    let dir = FixtureDir::new().expect("fixture dir");
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 48_000,
        channels: 2,
        frames: 48_000,
        content: Content::Impulse { at: 48_000 - 1 },
    };
    let fixture = dir.write("pw-live-bad-target", spec).expect("fixture");
    player.load(&fixture.path, true);

    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < TIMEOUT,
            "the load never completed on a broken selected route"
        );
        match queue.recv_timeout(Duration::from_millis(50)) {
            Some(AdapterEvent::PlayerError { .. }) => {
                panic!("a broken selected route must not fail the load")
            }
            Some(AdapterEvent::Loaded { .. }) => break,
            _ => {}
        }
    }
}

/// ADR-0052: switching the output mid-playback keeps the deck timeline continuous — the
/// position never resets and keeps advancing — and switching back to the default routing
/// works too. The fixture is digital silence (the impulse sits on the last frame), so
/// nothing audible reaches any monitor, whichever sink the switch lands on.
#[test]
fn output_switch_keeps_the_timeline_continuous() {
    if std::env::var("SB_PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: SB_PIPEWIRE_TEST is not 1 (needs the live session daemon)");
        return;
    }
    // SAFETY: all tests in this binary set the same value before their players spawn.
    unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "pipewire") };

    let dir = FixtureDir::new().expect("fixture dir");
    let spec = FixtureSpec {
        format: Format::Wav16,
        sample_rate: 48_000,
        channels: 2,
        frames: 48_000 * 6,
        content: Content::Impulse { at: 48_000 * 6 - 1 },
    };
    let fixture = dir.write("pw-live-switch", spec).expect("fixture");

    let (sink, queue, _wake) = event_channel();
    let mut player = AudioPlayer::new(sink).expect("player on the PipeWire engine");
    let mut outputs = player.output_devices();

    outputs.refresh();
    let started = Instant::now();
    let targets = loop {
        assert!(
            started.elapsed() < TIMEOUT,
            "no OutputsListed event arrived"
        );
        if let Some(AdapterEvent::OutputsListed { targets }) =
            queue.recv_timeout(Duration::from_millis(50))
        {
            break targets;
        }
    };
    assert!(
        !targets.is_empty(),
        "the session has at least one output sink"
    );
    // Prefer a channel-pair target (a multi-channel device), else any target.
    let target = targets
        .iter()
        .find(|t| t.channels.is_some())
        .unwrap_or(&targets[0]);
    eprintln!("switching to {} {:?}", target.device, target.channels);

    player.load(&fixture.path, true);
    // Wait until the position advances, then switch.
    let started = Instant::now();
    let before = loop {
        assert!(started.elapsed() < TIMEOUT, "the position never advanced");
        if let Some(e) = queue.recv_timeout(Duration::from_millis(20))
            && matches!(e, AdapterEvent::PlayerError { .. })
        {
            panic!("player error before the switch: {e:?}");
        }
        let position = player.position().map_or(0, |f| f.0);
        if position > 24_000 {
            break position;
        }
    };

    outputs.select(Some(&target.id));
    // The switch must not fail, reset the position, or stop the advance.
    let switched = Instant::now();
    let after = loop {
        assert!(switched.elapsed() < TIMEOUT, "timed out after the switch");
        if let Some(e) = queue.recv_timeout(Duration::from_millis(20)) {
            match e {
                AdapterEvent::PlayerError { .. } => panic!("player error across the switch: {e:?}"),
                AdapterEvent::OutputError { message } => {
                    panic!("the switch was refused: {message}")
                }
                _ => {}
            }
        }
        let position = player.position().map_or(0, |f| f.0);
        if switched.elapsed() >= Duration::from_millis(500) {
            break position;
        }
    };
    assert!(
        after >= before,
        "the position went backwards across the switch: {before} -> {after}"
    );
    assert!(
        after > before + 8_000,
        "the position did not keep advancing across the switch: {before} -> {after}"
    );

    // Back to the default routing: same guarantees.
    outputs.select(None);
    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < TIMEOUT,
            "timed out after switching back"
        );
        if let Some(e) = queue.recv_timeout(Duration::from_millis(20)) {
            match e {
                AdapterEvent::PlayerError { .. } => {
                    panic!("player error switching back: {e:?}")
                }
                AdapterEvent::OutputError { message } => {
                    panic!("switching back was refused: {message}")
                }
                AdapterEvent::PlaybackEnded { .. } => break,
                _ => {}
            }
        }
        if started.elapsed() >= Duration::from_millis(500)
            && player.position().map_or(0, |f| f.0) >= after
        {
            break;
        }
    }
}

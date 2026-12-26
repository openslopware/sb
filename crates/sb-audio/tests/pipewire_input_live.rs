//! Live PipeWire input test (ADR-0044): captures from the real session daemon's default
//! source, so it runs only when `SB_PIPEWIRE_TEST=1` is set; without it the test returns
//! immediately. Run with:
//!
//!   SB_PIPEWIRE_TEST=1 cargo test -p sb-audio --all-features --test pipewire_input_live
//!
//! Its own test binary, because the opt-in variable is process-wide. The machine needs a
//! running session daemon with a default capture source; a failure arrives as a
//! `LiveInputError` event, which the test reports. Timing is generous: stream negotiation
//! and the first process callbacks take real time. A silent source still produces level
//! buckets (min = max = 0), so the test asserts capture runs, not that a tempo is found.
//! The mid-capture error path (the daemon dropping the source mid-session) is not
//! exercised here — it shares the state-error handler with the open-failure path covered
//! by `pipewire_input_error.rs`.

use std::time::{Duration, Instant};

use sb_audio::PipeWireLiveInput;
use sb_core::{AdapterEvent, LiveInput, event_channel};

const TIMEOUT: Duration = Duration::from_secs(20);

#[test]
fn captures_through_the_session_daemon() {
    if std::env::var("SB_PIPEWIRE_TEST").as_deref() != Ok("1") {
        eprintln!("skipping: SB_PIPEWIRE_TEST is not 1 (needs the live session daemon)");
        return;
    }

    let (sink, queue, _wake) = event_channel();
    let mut input = PipeWireLiveInput::new(sink).expect("capture thread starts");
    let started = Instant::now();
    input.start();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "start blocked for {:?}",
        started.elapsed()
    );

    // Capture runs: level buckets arrive at up to ~100 per second, even from a silent
    // source. Tempo readings depend on what the source hears, so they are not asserted.
    let deadline = Instant::now() + TIMEOUT;
    let mut levels = 0usize;
    let mut tempos = 0usize;
    while levels == 0 {
        assert!(
            Instant::now() < deadline,
            "no capture-level events within {TIMEOUT:?}"
        );
        if let Some(event) = queue.recv_timeout(Duration::from_millis(50)) {
            match event {
                AdapterEvent::LiveInputLevel { .. } => levels += 1,
                AdapterEvent::LiveInputTempo { bpm, confidence } => {
                    tempos += 1;
                    assert!((0.0..=1.0).contains(&confidence), "confidence {confidence}");
                    assert!(bpm > 0.0, "bpm {bpm}");
                }
                AdapterEvent::LiveInputError { message } => {
                    panic!("the live input failed: {message}")
                }
                other => panic!("unexpected event from the live input: {other:?}"),
            }
        }
    }
    eprintln!("captured {levels} level buckets, {tempos} tempo readings");

    // Stop returns at once and ends the emissions.
    let stopped = Instant::now();
    input.stop();
    assert!(
        stopped.elapsed() < Duration::from_secs(1),
        "stop took {:?}",
        stopped.elapsed()
    );
}

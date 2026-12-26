//! Live input error-path test (ADR-0044): with `PIPEWIRE_REMOTE` pointed at a nonexistent
//! socket, the daemon is unreachable, so `start` must return at once and the failure must
//! arrive as an `AdapterEvent::LiveInputError` event with the domain-terms message — not as
//! a blocked call or a returned Result. Hermetic: it needs no daemon (it needs the opposite)
//! and runs in the default test run. Its own test binary, because the variable is
//! process-wide.

use std::time::{Duration, Instant};

use sb_audio::PipeWireLiveInput;
use sb_core::{AdapterEvent, LiveInput, event_channel};

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn start_returns_at_once_and_reports_the_failure_as_an_event() {
    // SAFETY: the only test in this binary; set before the adapter spawns its thread.
    unsafe { std::env::set_var("PIPEWIRE_REMOTE", "sb-audio-no-such-daemon") };

    let (sink, queue, _wake) = event_channel();
    let mut input = PipeWireLiveInput::new(sink).expect("capture thread starts");

    let started = Instant::now();
    input.start();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "start blocked for {:?}",
        started.elapsed()
    );

    let deadline = Instant::now() + TIMEOUT;
    loop {
        assert!(
            Instant::now() < deadline,
            "no LiveInputError event within {TIMEOUT:?}"
        );
        match queue.recv_timeout(Duration::from_millis(100)) {
            Some(AdapterEvent::LiveInputError { message }) => {
                assert_eq!(message, "audio server unavailable");
                break;
            }
            Some(other) => panic!("unexpected event while the daemon is unreachable: {other:?}"),
            None => {}
        }
    }

    // Stop while failed is a no-op and returns at once; a later start retries and fails
    // the same way (the adapter does not latch the failure).
    input.stop();
    input.start();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        assert!(
            Instant::now() < deadline,
            "no LiveInputError event for the retried start within {TIMEOUT:?}"
        );
        if let Some(AdapterEvent::LiveInputError { message }) =
            queue.recv_timeout(Duration::from_millis(100))
        {
            assert_eq!(message, "audio server unavailable");
            break;
        }
    }
}

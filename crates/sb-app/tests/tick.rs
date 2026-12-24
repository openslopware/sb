mod common;

use common::*;
use sb_core::AdapterEvent;

/// One `tick` processes at most 512 adapter events; a longer burst drains over several ticks
/// while the view stays animating, so the frontend keeps ticking until the queue is empty.
#[test]
fn a_burst_over_the_tick_bound_drains_over_several_ticks() {
    let mut h = setup(&["a.wav"]).build();
    assert!(!h.view().animating);
    let shelf = name("s");
    for done in 0..600 {
        h.sink.emit(AdapterEvent::ExportProgress {
            shelf: shelf.clone(),
            done,
            total: 600,
        });
    }
    h.tick();
    // 512 events processed; the displayed `done` payload is zero-based.
    assert_eq!(h.status_text(), "exporting \"s\": 511/600");
    assert!(
        h.view().animating,
        "events remain, so the frontend must keep ticking"
    );
    h.tick();
    assert_eq!(h.status_text(), "exporting \"s\": 599/600");
    assert!(!h.view().animating, "the queue has drained");
}

/// A burst within the bound behaves as before: one tick processes all of it, in order.
#[test]
fn a_small_burst_is_processed_in_one_tick() {
    let mut h = setup(&["a.wav"]).build();
    let shelf = name("s");
    for done in 0..100 {
        h.sink.emit(AdapterEvent::ExportProgress {
            shelf: shelf.clone(),
            done,
            total: 100,
        });
    }
    h.tick();
    assert_eq!(h.status_text(), "exporting \"s\": 99/100");
    assert!(!h.view().animating);
}

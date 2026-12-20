mod common;

use std::num::NonZeroUsize;
use std::sync::Arc;

use common::*;
use sb_core::{Action, AdapterEvent, Frame, Key, PeakBucket, Peaks, RangePeaks, Region};

fn region() -> Region {
    Region::new(Frame(1_000), Frame(2_000)).unwrap()
}

fn buckets() -> NonZeroUsize {
    NonZeroUsize::new(500).unwrap()
}

fn range_peaks() -> RangePeaks {
    RangePeaks {
        region: region(),
        peaks: Arc::new(Peaks {
            buckets: vec![
                PeakBucket {
                    min: -0.25,
                    max: 0.25
                };
                500
            ],
            frames: 1_000,
        }),
    }
}

fn show_range(h: &mut H) {
    h.act(Action::ShowRange {
        region: region(),
        buckets: buckets(),
    });
}

#[test]
fn show_range_requests_range_peaks_of_the_current_file() {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("b.wav");

    show_range(&mut h);

    assert_eq!(
        h.analysis.range_requests(),
        [(path("b.wav"), region(), buckets())]
    );
}

#[test]
fn show_range_without_a_current_file_requests_nothing() {
    let mut h = setup(&["a.wav"]).build();

    show_range(&mut h);

    assert_eq!(h.analysis.range_requests(), []);
}

#[test]
fn range_peaks_for_the_current_file_are_shown() {
    let mut h = setup(&["a.wav"]).build();
    h.play("a.wav");
    show_range(&mut h);

    h.sink.emit(AdapterEvent::RangePeaksReady {
        path: path("a.wav"),
        range: range_peaks(),
    });
    h.tick();

    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.range_peaks, Some(range_peaks()));
}

#[test]
fn range_peaks_for_another_file_are_ignored() {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("b.wav");

    h.sink.emit(AdapterEvent::RangePeaksReady {
        path: path("a.wav"),
        range: range_peaks(),
    });
    h.tick();

    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.path, path("b.wav"));
    assert_eq!(np.range_peaks, None);
}

#[test]
fn selecting_another_file_clears_the_range_peaks() {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("a.wav");
    h.sink.emit(AdapterEvent::RangePeaksReady {
        path: path("a.wav"),
        range: range_peaks(),
    });
    h.tick();
    assert!(h.view().now_playing.as_ref().unwrap().range_peaks.is_some());

    h.press(Key::Down);
    h.settle();

    let np = h.view().now_playing.clone().unwrap();
    assert_eq!(np.path, path("b.wav"));
    assert_eq!(np.range_peaks, None);
}

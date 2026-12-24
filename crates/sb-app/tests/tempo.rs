mod common;

use common::*;
use sb_core::{
    AdapterEvent, Basis, Facet, FacetKind, FacetValue, Key, Provenance, ScanCoverage, Tempo,
    TempoReading,
};

fn facet(bpm: f32, basis: Basis, confidence: Option<f32>) -> Facet {
    Facet {
        value: FacetValue::Tempo(Tempo {
            bpm,
            basis,
            map: None,
        }),
        confidence,
    }
}

fn reading(bpm: f32, basis: Basis, confidence: Option<f32>) -> TempoReading {
    TempoReading {
        tempo: Tempo {
            bpm,
            basis,
            map: None,
        },
        confidence,
    }
}

fn emit_tempo(h: &mut H, file: &str, bpm: f32, basis: Basis) {
    h.sink.emit(AdapterEvent::FacetReady {
        path: path(file),
        value: FacetValue::Tempo(Tempo {
            bpm,
            basis,
            map: None,
        }),
        provenance: Provenance {
            provider: "test".into(),
            version: "1".into(),
            confidence: None,
        },
    });
    h.tick();
}

fn tempo(h: &H) -> Vec<TempoReading> {
    h.view()
        .now_playing
        .as_ref()
        .expect("now playing")
        .tempo
        .clone()
}

/// The displayable tempo selected for the tree row of `file`.
fn row_tempo(h: &H, file: &str) -> Option<TempoReading> {
    h.view()
        .tree
        .rows
        .iter()
        .find(|r| r.name == file)
        .and_then(|r| r.tempo.clone())
}

#[test]
fn both_readings_end_up_signal_first_whatever_the_arrival_order() {
    let signal = ("signal", facet(127.9, Basis::Signal, Some(0.8)));
    let name = ("name", facet(128.0, Basis::Name, None));
    for order in [
        [signal.clone(), name.clone()],
        [name.clone(), signal.clone()],
    ] {
        let mut h = setup(&["a.wav"]).build();
        h.analysis.script_providers(FacetKind::Tempo, order);
        h.play("a.wav");
        assert_eq!(
            tempo(&h),
            [
                reading(127.9, Basis::Signal, Some(0.8)),
                reading(128.0, Basis::Name, None)
            ]
        );
        assert_eq!(
            row_tempo(&h, "a.wav"),
            Some(reading(127.9, Basis::Signal, Some(0.8))),
            "a confident Signal keeps priority over Name"
        );
    }
}

#[test]
fn a_hidden_signal_reading_does_not_mask_the_name_row_tempo() {
    let signal = ("signal", facet(93.0, Basis::Signal, Some(0.03)));
    let name = ("name", facet(128.0, Basis::Name, None));
    for order in [
        [signal.clone(), name.clone()],
        [name.clone(), signal.clone()],
    ] {
        let mut h = setup(&["a.wav"]).build();
        h.analysis.script_providers(FacetKind::Tempo, order);
        h.play("a.wav");
        assert_eq!(
            tempo(&h),
            [
                reading(93.0, Basis::Signal, Some(0.03)),
                reading(128.0, Basis::Name, None)
            ],
            "NowPlaying keeps both readings Signal-first"
        );
        assert_eq!(
            row_tempo(&h, "a.wav"),
            Some(reading(128.0, Basis::Name, None)),
            "the hidden Signal reading must not mask the Name claim"
        );
    }
}

#[test]
fn a_second_reading_of_the_same_basis_replaces_the_first() {
    let mut h = setup(&["a.wav"]).build();
    h.play("a.wav");
    emit_tempo(&mut h, "a.wav", 128.0, Basis::Name);
    emit_tempo(&mut h, "a.wav", 120.0, Basis::Signal);
    emit_tempo(&mut h, "a.wav", 121.5, Basis::Signal);
    assert_eq!(
        tempo(&h),
        [
            reading(121.5, Basis::Signal, None),
            reading(128.0, Basis::Name, None)
        ]
    );
}

#[test]
fn a_reading_for_another_file_lands_on_its_tree_row() {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("b.wav");
    emit_tempo(&mut h, "a.wav", 128.0, Basis::Name);
    emit_tempo(&mut h, "a.wav", 127.9, Basis::Signal);
    // NowPlaying still follows the current file alone.
    assert!(tempo(&h).is_empty());
    // The row shows the first (Signal-first) reading, whatever the arrival order.
    assert_eq!(
        row_tempo(&h, "a.wav"),
        Some(reading(127.9, Basis::Signal, None))
    );
    assert_eq!(row_tempo(&h, "b.wav"), None);
}

#[test]
fn a_newer_index_generation_clears_the_row_tempos() {
    let mut h = setup(&["a.wav"]).build();
    emit_tempo(&mut h, "a.wav", 128.0, Basis::Signal);
    assert_eq!(
        row_tempo(&h, "a.wav"),
        Some(reading(128.0, Basis::Signal, None))
    );
    // The startup scan is generation 1; the same generation keeps the readings…
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(1, ScanCoverage::Complete),
    });
    h.tick();
    assert_eq!(
        row_tempo(&h, "a.wav"),
        Some(reading(128.0, Basis::Signal, None))
    );
    // …a newer one clears them, so old-generation values do not survive a rebuild.
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(2, ScanCoverage::Complete),
    });
    h.tick();
    assert_eq!(row_tempo(&h, "a.wav"), None);
}

#[test]
fn tempo_completion_status_keeps_the_row_readings() {
    let mut h = setup(&["a.wav"]).build();
    emit_tempo(&mut h, "a.wav", 128.0, Basis::Signal);
    let mut status = scan_status(1, ScanCoverage::Complete);
    status.tempo_running = true;
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: status.clone(),
    });
    h.tick();
    assert!(h.view().index_status.as_ref().unwrap().tempo_running);
    assert!(row_tempo(&h, "a.wav").is_some());

    status.tempo_running = false;
    h.sink.emit(AdapterEvent::IndexStatusChanged { status });
    h.tick();
    assert!(!h.view().index_status.as_ref().unwrap().tempo_running);
    assert_eq!(
        row_tempo(&h, "a.wav"),
        Some(reading(128.0, Basis::Signal, None)),
        "the final status must not clear values from the same generation"
    );
}

#[test]
fn a_failed_tempo_shows_no_message() {
    let mut h = setup(&["a.wav"]).build();
    h.analysis
        .script(FacetKind::Tempo, Err("no beat found".into()));
    h.play("a.wav");
    assert_eq!(h.view().status, None);
    assert!(tempo(&h).is_empty());
    assert_eq!(
        row_tempo(&h, "a.wav"),
        None,
        "a failure leaves no row value"
    );
}

#[test]
fn changing_the_selection_clears_the_readings() {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("a.wav");
    emit_tempo(&mut h, "a.wav", 128.0, Basis::Signal);
    assert_eq!(tempo(&h).len(), 1);
    h.press(Key::Down);
    h.settle();
    assert_eq!(h.view().now_playing.as_ref().unwrap().path, path("b.wav"));
    assert!(tempo(&h).is_empty());
    // Only NowPlaying follows the selection; the row keeps its reading.
    assert_eq!(
        row_tempo(&h, "a.wav"),
        Some(reading(128.0, Basis::Signal, None))
    );
}

#[test]
fn the_selection_requests_tempo_with_the_other_facets() {
    let mut h = setup(&["a.wav"]).build();
    h.play("a.wav");
    let requests = h.analysis.requests();
    let kinds = &requests.last().expect("a request").kinds;
    assert!(kinds.contains(&FacetKind::Tempo), "{kinds:?}");
    assert!(kinds.contains(&FacetKind::Properties), "{kinds:?}");
    assert!(kinds.contains(&FacetKind::Peaks), "{kinds:?}");
}

mod common;

use common::*;
use sb_core::{
    AdapterEvent, Basis, Facet, FacetKind, FacetValue, Key, Provenance, Tempo, TempoReading,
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
fn a_reading_for_another_file_is_ignored() {
    let mut h = setup(&["a.wav", "b.wav"]).build();
    h.play("b.wav");
    emit_tempo(&mut h, "a.wav", 128.0, Basis::Signal);
    assert!(tempo(&h).is_empty());
}

#[test]
fn a_failed_tempo_shows_no_message() {
    let mut h = setup(&["a.wav"]).build();
    h.analysis
        .script(FacetKind::Tempo, Err("no beat found".into()));
    h.play("a.wav");
    assert_eq!(h.view().status, None);
    assert!(tempo(&h).is_empty());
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

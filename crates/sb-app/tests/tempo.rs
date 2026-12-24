mod common;

use common::*;
use sb_core::{
    AdapterEvent, Basis, Facet, FacetKind, FacetValue, FolderTempo, Key, Priority, Provenance,
    ScanCoverage, Tempo, TempoReading,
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
    emit_tempo_with_priority(h, file, bpm, basis, None, Priority::Background);
}

fn emit_tempo_with_priority(
    h: &mut H,
    file: &str,
    bpm: f32,
    basis: Basis,
    confidence: Option<f32>,
    priority: Priority,
) {
    queue_tempo_with_priority(h, file, bpm, basis, confidence, priority);
    h.tick();
}

fn queue_tempo_with_priority(
    h: &mut H,
    file: &str,
    bpm: f32,
    basis: Basis,
    confidence: Option<f32>,
    priority: Priority,
) {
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
            confidence,
        },
        priority,
    });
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

fn folder_tempo(h: &H, dir: &str) -> Option<FolderTempo> {
    h.view()
        .tree
        .rows
        .iter()
        .find(|row| row.name == dir)
        .and_then(|row| row.folder_tempo.clone())
}

fn summary(min: f32, max: f32, avg: f32, stddev: f32) -> Option<FolderTempo> {
    Some(FolderTempo::Summary {
        min,
        max,
        avg,
        stddev,
    })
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
fn folder_summary_uses_direct_child_readings_even_when_collapsed() {
    let mut h = setup(&[
        "album/a.wav",
        "album/b.wav",
        "album/nested/c.wav",
        "other/d.wav",
    ])
    .build();
    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Name);
    emit_tempo(&mut h, "album/b.wav", 140.0, Basis::Signal);
    emit_tempo(&mut h, "album/nested/c.wav", 200.0, Basis::Signal);
    emit_tempo(&mut h, "other/d.wav", 160.0, Basis::Signal);

    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0)
    );
    assert_eq!(folder_tempo(&h, "other"), summary(160.0, 160.0, 160.0, 0.0));
    assert!(
        !h.view()
            .tree
            .rows
            .iter()
            .find(|row| row.name == "album")
            .unwrap()
            .expanded,
        "the album was never expanded"
    );
}

#[test]
fn folder_summary_tracks_replacements_and_displayable_confidence() {
    let mut h = setup(&["album/a.wav", "album/b.wav", "hidden/a.wav"]).build();
    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Name);
    emit_tempo(&mut h, "album/b.wav", 140.0, Basis::Name);
    emit_tempo_with_priority(
        &mut h,
        "album/a.wav",
        100.0,
        Basis::Signal,
        Some(0.8),
        Priority::Background,
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(100.0, 140.0, 120.0, 20.0)
    );

    emit_tempo_with_priority(
        &mut h,
        "album/a.wav",
        90.0,
        Basis::Signal,
        Some(0.03),
        Priority::Background,
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0),
        "a hidden Signal falls back to the file's Name reading"
    );

    emit_tempo_with_priority(
        &mut h,
        "hidden/a.wav",
        90.0,
        Basis::Signal,
        Some(0.03),
        Priority::Background,
    );
    assert_eq!(folder_tempo(&h, "hidden"), None);
    emit_tempo(&mut h, "hidden/a.wav", 128.0, Basis::Name);
    assert_eq!(
        folder_tempo(&h, "hidden"),
        summary(128.0, 128.0, 128.0, 0.0)
    );
}

#[test]
fn folder_summary_counts_shared_bpm_values_independently() {
    let mut h = setup(&["album/a.wav", "album/b.wav"]).build();
    for file in ["album/a.wav", "album/b.wav"] {
        emit_tempo_with_priority(
            &mut h,
            file,
            120.0,
            Basis::Signal,
            Some(0.8),
            Priority::Background,
        );
    }
    assert_eq!(folder_tempo(&h, "album"), summary(120.0, 120.0, 120.0, 0.0));

    emit_tempo_with_priority(
        &mut h,
        "album/a.wav",
        140.0,
        Basis::Signal,
        Some(0.8),
        Priority::Background,
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0),
        "replacing one of two shared values leaves the other counted"
    );

    emit_tempo_with_priority(
        &mut h,
        "album/b.wav",
        90.0,
        Basis::Signal,
        Some(0.03),
        Priority::Background,
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(140.0, 140.0, 140.0, 0.0),
        "hiding the last 120 BPM reading evicts that key"
    );
}

#[test]
fn folder_summary_computes_population_stddev() {
    let mut h = setup(&["album/a.wav", "album/b.wav", "album/c.wav", "album/d.wav"]).build();
    for (file, bpm) in [
        ("album/a.wav", 100.0),
        ("album/b.wav", 120.0),
        ("album/c.wav", 140.0),
        ("album/d.wav", 160.0),
    ] {
        emit_tempo(&mut h, file, bpm, Basis::Name);
    }

    let assert_summary = |h: &H, min: f32, max: f32, avg: f32, variance: f64| {
        let Some(FolderTempo::Summary {
            min: actual_min,
            max: actual_max,
            avg: actual_avg,
            stddev,
        }) = folder_tempo(h, "album")
        else {
            panic!("expected a folder summary");
        };
        assert_eq!(actual_min, min);
        assert_eq!(actual_max, max);
        assert_eq!(actual_avg, avg);
        assert!(
            (stddev - variance.sqrt() as f32).abs() < 0.0001,
            "stddev {stddev}, expected sqrt({variance})"
        );
    };
    assert_summary(&h, 100.0, 160.0, 130.0, 500.0);

    emit_tempo(&mut h, "album/d.wav", 180.0, Basis::Name);
    assert_summary(&h, 100.0, 180.0, 135.0, 875.0);
}

#[test]
fn invalid_tempos_are_hidden_from_file_and_folder_rows() {
    let mut h = setup(&["album/a.wav"]).build();
    h.cursor_to("album");
    h.press(Key::Enter);
    h.tick();
    emit_tempo(&mut h, "album/a.wav", f32::NAN, Basis::Signal);
    assert_eq!(row_tempo(&h, "a.wav"), None);
    assert_eq!(folder_tempo(&h, "album"), None);

    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Name);
    assert!(row_tempo(&h, "a.wav").is_some());
    assert_eq!(folder_tempo(&h, "album"), summary(120.0, 120.0, 120.0, 0.0));

    emit_tempo(&mut h, "album/a.wav", f32::NAN, Basis::Name);
    assert_eq!(row_tempo(&h, "a.wav"), None);
    assert_eq!(folder_tempo(&h, "album"), None);
}

#[test]
fn interactive_readings_do_not_change_folder_aggregates() {
    let mut h = setup(&["album/a.wav", "album/b.wav", "album/c.wav"]).build();
    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Name);
    emit_tempo(&mut h, "album/b.wav", 140.0, Basis::Name);
    emit_tempo_with_priority(
        &mut h,
        "album/c.wav",
        200.0,
        Basis::Signal,
        None,
        Priority::Interactive,
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0)
    );

    h.cursor_to("album");
    h.press(Key::Enter);
    h.tick();
    assert_eq!(
        row_tempo(&h, "c.wav"),
        Some(reading(200.0, Basis::Signal, None)),
        "Interactive readings still appear on file rows"
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0)
    );
}

#[test]
fn folder_rows_show_partial_stats_after_their_first_reading() {
    let mut h = setup(&["album/a.wav", "album/b.wav", "waiting/a.wav"])
        .empty_dir("empty")
        .hold_listings()
        .scan_script([scan_status(1, ScanCoverage::Building)])
        .build();
    h.release("");
    assert_eq!(folder_tempo(&h, "album"), Some(FolderTempo::Indexing));
    assert_eq!(folder_tempo(&h, "waiting"), Some(FolderTempo::Indexing));
    assert_eq!(folder_tempo(&h, "empty"), Some(FolderTempo::Indexing));

    h.cursor_to("empty");
    h.press(Key::Enter);
    h.release("empty");
    assert_eq!(
        folder_tempo(&h, "empty"),
        None,
        "a known empty listing stays blank while indexing"
    );

    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Signal);
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 120.0, 120.0, 0.0),
        "the first direct-child reading makes this folder ready during Building"
    );
    assert_eq!(
        folder_tempo(&h, "waiting"),
        Some(FolderTempo::Indexing),
        "another folder in the same generation still waits for its first reading"
    );

    emit_tempo(&mut h, "album/b.wav", 140.0, Basis::Signal);
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0),
        "later readings update the live partial aggregate"
    );

    let mut status = scan_status(1, ScanCoverage::Complete);
    status.tempo_running = true;
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: status.clone(),
    });
    h.tick();
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0),
        "global tempo progress no longer hides a folder's available stats"
    );
    assert_eq!(folder_tempo(&h, "waiting"), Some(FolderTempo::Indexing));

    emit_tempo(&mut h, "waiting/a.wav", 100.0, Basis::Signal);
    assert_eq!(
        folder_tempo(&h, "waiting"),
        summary(100.0, 100.0, 100.0, 0.0),
        "folders become ready independently while tempo work is running"
    );

    status.tempo_running = false;
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: status.clone(),
    });
    h.tick();
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(120.0, 140.0, 130.0, 10.0)
    );
    assert_eq!(
        folder_tempo(&h, "waiting"),
        summary(100.0, 100.0, 100.0, 0.0)
    );

    status.coverage = ScanCoverage::Degraded;
    h.sink.emit(AdapterEvent::IndexStatusChanged { status });
    h.tick();
    assert_eq!(
        folder_tempo(&h, "album"),
        None,
        "a terminal degraded index never claims to be indexing"
    );
    assert_eq!(folder_tempo(&h, "waiting"), None);
}

#[test]
fn folder_readiness_tracks_the_last_displayable_reading() {
    let mut h = setup(&["album/a.wav"])
        .scan_script([scan_status(1, ScanCoverage::Building)])
        .build();
    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Signal);
    assert_eq!(folder_tempo(&h, "album"), summary(120.0, 120.0, 120.0, 0.0));

    emit_tempo_with_priority(
        &mut h,
        "album/a.wav",
        120.0,
        Basis::Signal,
        Some(0.0),
        Priority::Background,
    );
    assert_eq!(
        folder_tempo(&h, "album"),
        Some(FolderTempo::Indexing),
        "hiding the last displayable reading makes the folder wait again"
    );

    emit_tempo(&mut h, "album/a.wav", 140.0, Basis::Name);
    assert_eq!(
        folder_tempo(&h, "album"),
        summary(140.0, 140.0, 140.0, 0.0),
        "a visible Name fallback makes the folder ready again"
    );
}

#[test]
fn folder_availability_distinguishes_pending_and_unsupported_indexes() {
    let mut pending = setup(&["album/a.wav"]).scan_script([]).build();
    assert_eq!(folder_tempo(&pending, "album"), Some(FolderTempo::Indexing));
    emit_tempo(&mut pending, "album/a.wav", 120.0, Basis::Signal);
    assert_eq!(
        folder_tempo(&pending, "album"),
        summary(120.0, 120.0, 120.0, 0.0),
        "a reading makes its folder ready even before the first status arrives"
    );

    let unsupported = setup(&["album/a.wav"]).disable_scan().build();
    assert_eq!(folder_tempo(&unsupported, "album"), None);
}

#[test]
fn listed_subdirectory_only_folder_waits_without_recursing_until_settled() {
    let mut h = setup(&["container/nested/a.wav"])
        .empty_dir("empty")
        .hold_listings()
        .scan_script([scan_status(1, ScanCoverage::Building)])
        .build();
    h.release("");
    h.cursor_to("container");
    h.press(Key::Enter);
    h.release("container");
    assert_eq!(
        folder_tempo(&h, "container"),
        Some(FolderTempo::Indexing),
        "urgent listing contents do not change index-generation readiness"
    );

    emit_tempo(&mut h, "container/nested/a.wav", 120.0, Basis::Signal);
    assert_eq!(
        folder_tempo(&h, "container"),
        Some(FolderTempo::Indexing),
        "grandchild readings never recurse into the parent aggregate"
    );

    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(1, ScanCoverage::Complete),
    });
    h.tick();
    assert_eq!(folder_tempo(&h, "empty"), None);
    assert_eq!(
        folder_tempo(&h, "container"),
        None,
        "a settled folder without direct displayable readings is blank"
    );
}

#[test]
fn a_newer_index_generation_clears_folder_aggregates() {
    let mut h = setup(&["album/a.wav"]).build();
    emit_tempo(&mut h, "album/a.wav", 120.0, Basis::Signal);
    assert_eq!(folder_tempo(&h, "album"), summary(120.0, 120.0, 120.0, 0.0));

    // The cancellation barrier permits an older event to be queued already, but its channel order
    // keeps it ahead of the newer status. Draining both must therefore clear it, not revive it.
    queue_tempo_with_priority(
        &mut h,
        "album/a.wav",
        140.0,
        Basis::Signal,
        None,
        Priority::Background,
    );
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(2, ScanCoverage::Building),
    });
    h.tick();
    assert_eq!(folder_tempo(&h, "album"), Some(FolderTempo::Indexing));
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(2, ScanCoverage::Complete),
    });
    h.tick();
    assert_eq!(
        folder_tempo(&h, "album"),
        None,
        "old-generation values must not reappear after the rebuild"
    );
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

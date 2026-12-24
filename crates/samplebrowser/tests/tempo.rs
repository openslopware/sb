//! Tempo through the real wiring: GStreamer decode, the tempo analyzer and the file-name parser,
//! both readings reaching the view model.

mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::*;
use samplebrowser::{Cli, Locations};
use sb_core::conformance::{Content, FixtureSpec, Format, write_fixture};
use sb_core::{
    Basis, Facet, FacetFile, FacetKey, FacetKind, FacetValue, FolderTempo, ScanCoverage,
    TempoReading, ViewModel,
};

fn click_wav(path: &Path, bpm: u32, beats: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    write_fixture(
        path,
        FixtureSpec {
            format: Format::Wav16,
            sample_rate: RATE,
            channels: 2,
            frames: beats * 60 * u64::from(RATE) / u64::from(bpm),
            content: Content::Clicks { bpm },
        },
    )
    .expect("fixture");
}

fn bpm(v: &ViewModel, basis: Basis) -> Option<f32> {
    v.now_playing
        .as_ref()?
        .tempo
        .iter()
        .find(|r| r.tempo.basis == basis)
        .map(|r| r.tempo.bpm)
}

fn row_tempo<'a>(v: &'a ViewModel, name: &str) -> Option<&'a TempoReading> {
    v.tree
        .rows
        .iter()
        .find(|row| row.name == name)?
        .tempo
        .as_ref()
}

fn folder_tempo<'a>(v: &'a ViewModel, name: &str) -> Option<&'a FolderTempo> {
    v.tree
        .rows
        .iter()
        .find(|row| row.name == name)?
        .folder_tempo
        .as_ref()
}

fn stored_facet(
    root: &Path,
    locations: &Locations,
    name: &str,
    provider: &str,
    version: &str,
) -> Option<Facet> {
    let canonical = fs::canonicalize(root).unwrap();
    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    let file = FacetFile::read(&root.join(name), Some(root))?;
    let key = FacetKey {
        provider: provider.into(),
        version: version.into(),
        kind: FacetKind::Tempo,
    };
    selected.store.get(&file, &key).ok().flatten()
}

fn stored_tempo(
    root: &Path,
    locations: &Locations,
    name: &str,
    provider: &str,
    version: &str,
) -> Option<(Basis, f32)> {
    match stored_facet(root, locations, name, provider, version)?.value {
        FacetValue::Tempo(tempo) => Some((tempo.basis, tempo.bpm)),
        _ => None,
    }
}

#[test]
fn a_loop_shows_its_detected_and_its_named_tempo() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    click_wav(&lib.join("beat_120bpm.wav"), 120, 16);
    noise_wav(&lib.join("kick.wav"), 0.5, 1);
    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations(&tmp.path().join("state")),
    );
    d.wait("root listing", |v| v.tree.rows.len() == 2);

    // The cursor starts on the first row, so visiting the second one first makes both moves real.
    d.tree_cursor_to(0, "kick.wav");
    d.wait("kick waveform", |v| {
        v.now_playing
            .as_ref()
            .is_some_and(|np| np.path.ends_with("kick.wav") && np.peaks.is_some())
    });
    d.run_for(Duration::from_millis(500));
    let np = d.view().now_playing.as_ref().unwrap();
    assert!(np.tempo.is_empty(), "one-shot got {:?}", np.tempo);
    assert!(
        d.view().status.is_none(),
        "no tempo is not a fault: {:?}",
        d.view().status
    );

    d.tree_cursor_to(0, "beat_120bpm.wav");
    d.wait("both tempo readings", |v| {
        bpm(v, Basis::Signal).is_some() && bpm(v, Basis::Name).is_some()
    });
    let v = d.view();
    assert_eq!(bpm(v, Basis::Name), Some(120.0));
    let detected = bpm(v, Basis::Signal).unwrap();
    assert!((detected - 120.0).abs() <= 0.5, "detected {detected}");
}

#[test]
fn background_index_shows_signal_and_name_tempo_in_browser_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    noise_wav(&lib.join("a-kick.wav"), 0.5, 1);
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("named_128bpm.wav"), b"").unwrap();
    click_wav(&lib.join("z-beat_120bpm.wav"), 120, 16);
    let locations = locations(&tmp.path().join("state"));
    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    d.ch('a');

    d.wait("background browser tempo", |v| {
        v.index_status
            .as_ref()
            .is_some_and(|status| status.coverage == ScanCoverage::Complete)
            && row_tempo(v, "named_128bpm.wav").is_some_and(|reading| {
                reading.tempo.basis == Basis::Name && reading.tempo.bpm == 128.0
            })
            && row_tempo(v, "z-beat_120bpm.wav").is_some_and(|reading| {
                reading.tempo.basis == Basis::Signal && (reading.tempo.bpm - 120.0).abs() <= 0.5
            })
    });
    assert!(
        d.view()
            .now_playing
            .as_ref()
            .is_none_or(|np| { np.name != "named_128bpm.wav" && np.name != "z-beat_120bpm.wav" }),
        "row tempo must not require auditioning either file: {:?}",
        d.view().now_playing
    );
    assert_eq!(
        row_tempo(d.view(), "named_128bpm.wav").unwrap().tempo.bpm,
        128.0
    );
    let detected = row_tempo(d.view(), "z-beat_120bpm.wav").unwrap().tempo.bpm;
    assert!((detected - 120.0).abs() <= 0.5, "detected {detected}");
    d.wait("background tempo status to drain", |v| {
        v.index_status.as_ref().is_some_and(|status| {
            status.coverage == ScanCoverage::Complete && !status.tempo_running
        })
    });

    drop(d);
    let (basis, persisted) = stored_tempo(&lib, &locations, "z-beat_120bpm.wav", "tempo", "4")
        .expect("signal tempo persisted with the real provider key");
    assert_eq!(basis, Basis::Signal);
    assert!((persisted - 120.0).abs() <= 0.5, "persisted {persisted}");
    assert_eq!(
        stored_tempo(&lib, &locations, "named_128bpm.wav", "filename", "1"),
        Some((Basis::Name, 128.0))
    );

    let relocated = tmp.path().join("relocated");
    fs::rename(&lib, &relocated).unwrap();
    let (basis, relocated_bpm) =
        stored_tempo(&relocated, &locations, "z-beat_120bpm.wav", "tempo", "4")
            .expect("the root-local facet survives relocation");
    assert_eq!(basis, Basis::Signal);
    assert!((relocated_bpm - 120.0).abs() <= 0.5);
    assert_eq!(
        stored_tempo(&relocated, &locations, "named_128bpm.wav", "filename", "1"),
        Some((Basis::Name, 128.0))
    );
}

#[test]
fn folder_summary_uses_the_settled_index_not_interactive_additions() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    let album = lib.join("album");
    click_wav(&album.join("z-beat_120bpm.wav"), 120, 16);
    fs::write(album.join("a-named_140bpm.wav"), b"").unwrap();
    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations(&tmp.path().join("state")),
    );

    d.wait("settled folder summary", |v| {
        v.index_status.as_ref().is_some_and(|status| {
            status.coverage == ScanCoverage::Complete && !status.tempo_running
        }) && matches!(folder_tempo(v, "album"), Some(FolderTempo::Summary { .. }))
    });
    let before = folder_tempo(d.view(), "album").unwrap().clone();
    match &before {
        FolderTempo::Summary {
            min,
            max,
            avg,
            stddev,
        } => {
            assert!((*min - 120.0).abs() <= 0.5, "min {min}");
            assert_eq!(*max, 140.0);
            assert!((*avg - 130.0).abs() <= 0.5, "avg {avg}");
            assert!((*stddev - 10.0).abs() <= 0.5, "stddev {stddev}");
        }
        other => panic!("expected a summary, got {other:?}"),
    }
    assert!(
        !d.view()
            .tree
            .rows
            .iter()
            .find(|row| row.name == "album")
            .unwrap()
            .expanded,
        "the summary must not require expanding the album"
    );

    // This file is absent from the settled index. Auditioning it produces an Interactive reading,
    // which may appear on its file row but must not alter the index-only folder snapshot.
    let added = "c-named_200bpm.wav";
    fs::write(album.join(added), b"").unwrap();
    d.tree_cursor_to(0, "album");
    d.ch('l');
    d.wait("added file row", |v| {
        v.tree.rows.iter().any(|row| row.name == added)
    });
    d.tree_cursor_to(1, added);
    d.wait("Interactive reading for the added file", |v| {
        row_tempo(v, added)
            .is_some_and(|reading| reading.tempo.basis == Basis::Name && reading.tempo.bpm == 200.0)
            && v.now_playing
                .as_ref()
                .is_some_and(|np| np.path.ends_with(added))
    });
    assert_eq!(
        folder_tempo(d.view(), "album"),
        Some(&before),
        "Interactive and not-yet-indexed readings leave the folder snapshot unchanged"
    );
}

#[test]
fn low_confidence_tempo_persists_across_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    let file = "noise_128bpm.wav";
    noise_wav(&lib.join(file), 60.0, 9);
    let locations = locations(&tmp.path().join("state"));
    let mut first_facet: Option<Facet> = None;

    for run in 1..=2 {
        let mut d = Driver::start(
            Cli {
                root: Some(lib.clone()),
                export_root: None,
                config: None,
                reindex: false,
            },
            &locations,
        );
        d.ch('a');
        d.wait("background tempo status to drain", |v| {
            v.index_status.as_ref().is_some_and(|status| {
                status.coverage == ScanCoverage::Complete && !status.tempo_running
            })
        });
        let row = row_tempo(d.view(), file).expect("name tempo remains visible on the row");
        assert_eq!(row.tempo.basis, Basis::Name, "run {run}");
        assert_eq!(row.tempo.bpm, 128.0, "run {run}");
        assert_eq!(row.confidence, None, "run {run}");
        drop(d);

        let facet = stored_facet(&lib, &locations, file, "tempo", "4")
            .expect("low-confidence signal tempo persisted with the real provider key");
        let confidence = facet.confidence.expect("signal tempo confidence");
        assert!(confidence < 0.1, "run {run}: confidence {confidence}");
        match &facet.value {
            FacetValue::Tempo(tempo) => {
                assert_eq!(tempo.basis, Basis::Signal);
                assert!(tempo.bpm.is_finite() && tempo.bpm > 0.0);
                assert!(tempo.map.as_ref().is_some_and(|map| !map.spans.is_empty()));
            }
            other => panic!("expected a tempo facet, got {other:?}"),
        }
        if let Some(first) = &first_facet {
            assert_eq!(&facet, first, "the second run changed the persisted facet");
        } else {
            first_facet = Some(facet);
        }
    }
}

//! Tempo through the real wiring: GStreamer decode, the tempo analyzer and the file-name parser,
//! both readings reaching the view model.

mod common;

use std::path::Path;
use std::time::Duration;

use common::*;
use samplebrowser::Cli;
use sb_core::conformance::{Content, FixtureSpec, Format, write_fixture};
use sb_core::{Basis, ViewModel};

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

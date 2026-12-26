//! Runs the app's analysis wiring over audio files and prints both tempo readings per file.
//!
//! `cargo run --release -p samplebrowser --example tempo_scan -- FILE...`
//! Output, tab-separated: detected BPM, confidence, BPM from the name, path. `-` = no reading.

use std::path::Path;
use std::time::Duration;

use sb_core::{AdapterEvent, Analysis, Basis, FacetKind, FacetValue, Priority, event_channel};

fn main() {
    #[cfg(feature = "gst-output")]
    gstreamer::init().expect("GStreamer initialises");
    let (sink, queue, _wake) = event_channel();
    let engine = samplebrowser::analysis(sink);
    for path in std::env::args().skip(1) {
        let path = Path::new(&path);
        engine.request(path, &[FacetKind::Tempo], Priority::Interactive);
        let (mut signal, mut name) = (None, None);
        // A failed detection after a name reading emits nothing more, so a quiet spell ends it.
        loop {
            let wait = if name.is_some() { 10 } else { 120 };
            match queue.recv_timeout(Duration::from_secs(wait)) {
                Some(AdapterEvent::FacetReady {
                    path: from,
                    value: FacetValue::Tempo(t),
                    provenance,
                    ..
                }) if from == path => match t.basis {
                    Basis::Signal => {
                        signal = Some((t.bpm, provenance.confidence));
                        break;
                    }
                    Basis::Name => name = Some(t.bpm),
                },
                Some(AdapterEvent::FacetFailed { path: from, .. }) if from == path => break,
                None => break,
                Some(_) => {}
            }
        }
        let cell = |v: Option<f32>| v.map_or("-".to_string(), |v| format!("{v:.2}"));
        println!(
            "{}\t{}\t{}\t{}",
            cell(signal.map(|s| s.0)),
            cell(signal.and_then(|s| s.1)),
            cell(name),
            path.display()
        );
    }
}

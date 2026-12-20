//! Spec §11 performance targets, measured through the composed app with real adapters.
//!
//! `cargo test --release -p samplebrowser --test perf -- --ignored --nocapture`

mod common;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use samplebrowser::Cli;
use sb_core::{AppHandle, Key, NowPlaying};

const RUNS: usize = 10;

struct Sample {
    loaded: Duration,
    audio: Duration,
    properties: Duration,
    peaks: Duration,
}

/// Times from the tick that fires the audition (the debounce has expired) to each milestone.
fn audition(d: &mut Driver, name: &str) -> Sample {
    // The previous file keeps rendering until the new load replaces it.
    d.key(Key::Esc);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(d.audible_samples(), 0, "silent before the move");
    d.key(Key::Down);
    let current = |d: &Driver| -> Option<NowPlaying> {
        d.view().now_playing.clone().filter(|np| np.name == name)
    };
    let start = Instant::now();
    while current(d).is_none() {
        assert!(start.elapsed() < TIMEOUT, "{name} never auditioned");
        thread::sleep(Duration::from_micros(200));
        d.app.tick();
    }
    let fired = Instant::now();
    let (mut loaded, mut audio, mut properties, mut peaks) = (None, None, None, None);
    while loaded.is_none() || audio.is_none() || properties.is_none() || peaks.is_none() {
        assert!(fired.elapsed() < TIMEOUT, "{name}: milestones missing");
        thread::sleep(Duration::from_micros(200));
        d.app.tick();
        let np = current(d).expect("still the current file");
        let now = fired.elapsed();
        loaded = loaded.or(np.frames.map(|_| now));
        properties = properties.or(np.properties.map(|_| now));
        peaks = peaks.or(np.peaks.map(|_| now));
        if audio.is_none() && d.audible_samples() > 0 {
            audio = Some(now);
        }
    }
    Sample {
        loaded: loaded.unwrap(),
        audio: audio.unwrap(),
        properties: properties.unwrap(),
        peaks: peaks.unwrap(),
    }
}

fn summary(label: &str, mut values: Vec<Duration>) {
    values.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    println!(
        "{label:<34} median {:>7.1} ms   min {:>7.1} ms   max {:>7.1} ms   (n={})",
        ms(values[values.len() / 2]),
        ms(values[0]),
        ms(values[values.len() - 1]),
        values.len()
    );
}

/// One warm-up file, then `RUNS` distinct files, so the analysis cache never hits.
fn audition_run(lib: &Path, seconds: f64, label: &str) {
    let dir = lib.join(label);
    for i in 0..=RUNS {
        noise_wav(&dir.join(format!("f{i:02}.wav")), seconds, i as u64);
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut d = Driver::start(
        Cli {
            root: Some(dir),
            export_root: None,
            config: None,
        },
        &locations(tmp.path()),
    );
    d.wait("listing", |v| v.tree.rows.len() == RUNS + 1);
    let mut samples = Vec::new();
    for i in 1..=RUNS {
        samples.push(audition(&mut d, &format!("f{i:02}.wav")));
    }
    println!("{label}: {seconds} s 44.1 kHz 16-bit stereo WAV, after the debounce");
    summary(
        "  Loaded (player opened file)",
        samples.iter().map(|s| s.loaded).collect(),
    );
    summary(
        "  first audible sample rendered",
        samples.iter().map(|s| s.audio).collect(),
    );
    summary(
        "  properties facet in view",
        samples.iter().map(|s| s.properties).collect(),
    );
    summary(
        "  peaks facet in view",
        samples.iter().map(|s| s.peaks).collect(),
    );
}

#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn spec_11_targets() {
    let lib = tempfile::tempdir().unwrap();
    audition_run(lib.path(), 1.0, "short");
    audition_run(lib.path(), 10.0, "ten-seconds");

    let big = lib.path().join("big");
    let files = big.join("10k");
    fs::create_dir_all(&files).unwrap();
    for i in 0..10_000 {
        fs::write(files.join(format!("s{i:05}.wav")), b"").unwrap();
    }
    let mut listed = Vec::new();
    let mut ticks = Vec::new();
    for _ in 0..RUNS {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = Driver::start(
            Cli {
                root: Some(big.clone()),
                export_root: None,
                config: None,
            },
            &locations(tmp.path()),
        );
        d.wait("listing", |v| v.tree.rows.len() == 1);
        let start = Instant::now();
        d.key(Key::Enter);
        let mut slowest = start.elapsed();
        while d.view().tree.rows.len() < 10_001 {
            assert!(start.elapsed() < TIMEOUT, "10k listing never arrived");
            thread::sleep(Duration::from_micros(200));
            let t = Instant::now();
            d.app.tick();
            slowest = slowest.max(t.elapsed());
        }
        listed.push(start.elapsed());
        for _ in 0..20 {
            let t = Instant::now();
            d.key(Key::Down);
            slowest = slowest.max(t.elapsed());
        }
        ticks.push(slowest);
    }
    println!("10k-entry directory");
    summary("  Enter to 10 001 rows in view", listed);
    summary("  slowest single dispatch/tick", ticks);
}

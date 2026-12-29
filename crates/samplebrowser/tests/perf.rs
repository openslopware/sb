//! Performance targets, measured through the composed app with real adapters.
//!
//! `cargo test --release -p samplebrowser --test perf -- --ignored --nocapture --test-threads=1`
//! Run the index measurement alone so its process RSS baseline is not contaminated by another test:
//! `cargo test --release -p samplebrowser --test perf index_scan_large_library -- --ignored --nocapture --test-threads=1`.

mod common;

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use samplebrowser::Cli;
use sb_core::{AppHandle, Key, NowPlaying, ScanCoverage};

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

#[cfg(target_os = "linux")]
fn rss_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
}

#[cfg(not(target_os = "linux"))]
fn rss_bytes() -> Option<u64> {
    None
}

fn note_rss(peak: &mut Option<u64>) {
    if let Some(current) = rss_bytes() {
        *peak = Some(peak.map_or(current, |best| best.max(current)));
    }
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
            reindex: false,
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
                reindex: false,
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

#[test]
#[ignore = "measurement; run in release with --ignored --nocapture"]
fn index_scan_large_library() {
    const BULK_FILES: usize = 50_000;

    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("alpha/nested")).unwrap();
    fs::create_dir_all(lib.join("z-bulk")).unwrap();
    fs::write(lib.join("alpha/nested/kick.wav"), b"").unwrap();
    for n in 0..BULK_FILES {
        fs::write(lib.join(format!("z-bulk/s{n:05}.wav")), b"").unwrap();
    }

    let baseline_rss = rss_bytes();
    let mut peak_rss = baseline_rss;
    let started = Instant::now();
    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations(tmp.path()),
    );
    let startup = started.elapsed();
    note_rss(&mut peak_rss);
    let mut slowest = Duration::ZERO;

    let root_started = Instant::now();
    while d.view().tree.rows.len() != 2 || d.view().index_status.is_none() {
        assert!(root_started.elapsed() < TIMEOUT, "root listing missing");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        slowest = slowest.max(tick.elapsed());
        note_rss(&mut peak_rss);
    }
    let root_listing = root_started.elapsed();
    assert_eq!(
        d.view().index_status.as_ref().unwrap().coverage,
        ScanCoverage::Building,
        "the large scan must still be running when the root appears"
    );

    let alpha_started = Instant::now();
    let dispatch = Instant::now();
    d.key(Key::Enter);
    slowest = slowest.max(dispatch.elapsed());
    while d.view().tree.rows.len() != 3 {
        assert!(alpha_started.elapsed() < TIMEOUT, "alpha listing missing");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        slowest = slowest.max(tick.elapsed());
        note_rss(&mut peak_rss);
    }
    let alpha_listing = alpha_started.elapsed();
    let alpha_coverage = d.view().index_status.as_ref().unwrap().coverage;
    assert_eq!(
        alpha_coverage,
        ScanCoverage::Building,
        "the urgent alpha listing waited for the background scan"
    );

    let nested_started = Instant::now();
    let dispatch = Instant::now();
    d.key(Key::Down);
    slowest = slowest.max(dispatch.elapsed());
    let dispatch = Instant::now();
    d.key(Key::Enter);
    slowest = slowest.max(dispatch.elapsed());
    while d.view().tree.rows.len() != 4 {
        assert!(nested_started.elapsed() < TIMEOUT, "nested listing missing");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        slowest = slowest.max(tick.elapsed());
        note_rss(&mut peak_rss);
    }
    let nested_listing = nested_started.elapsed();
    let nested_coverage = d.view().index_status.as_ref().unwrap().coverage;
    assert_eq!(
        nested_coverage,
        ScanCoverage::Building,
        "the urgent nested listing waited for the background scan"
    );

    while d
        .view()
        .index_status
        .as_ref()
        .is_some_and(|status| status.coverage == ScanCoverage::Building)
    {
        assert!(started.elapsed() < TIMEOUT, "index scan did not finish");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        slowest = slowest.max(tick.elapsed());
        note_rss(&mut peak_rss);
    }
    note_rss(&mut peak_rss);
    let terminal_rss = rss_bytes();
    let scan = started.elapsed();
    let status = d.view().index_status.clone().unwrap();
    assert_eq!(status.coverage, ScanCoverage::Complete);
    assert_eq!(
        (status.directories, status.files, status.errors),
        (4, BULK_FILES as u64 + 1, 0)
    );
    assert!(lib.join(".samplebrowser/index.sqlite").is_file());

    // RSS above describes startup through Complete. Measure searches separately so revealing a
    // wide directory does not change the index-only scaling comparison.
    d.ch('a');
    assert!(!d.view().autoplay, "empty fixtures must not be auditioned");
    let mut search_slowest = Duration::ZERO;
    // The input filters the loaded rows live; the index answer keeps hit directories visible,
    // and `n` reveals the hit on demand (ADR-0046).
    let answered = |d: &Driver, term: &str| {
        d.view()
            .status
            .as_ref()
            .is_some_and(|status| status.text.contains(&format!("for \"{term}\"")))
    };
    let visible_started = Instant::now();
    d.ch('/');
    d.text("kick");
    let dispatch = Instant::now();
    d.key(Key::Enter);
    search_slowest = search_slowest.max(dispatch.elapsed());
    while !answered(&d, "kick") {
        assert!(visible_started.elapsed() < TIMEOUT, "index answer missing");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        search_slowest = search_slowest.max(tick.elapsed());
    }
    d.ch('n');
    while d
        .view()
        .tree
        .cursor
        .is_none_or(|cursor| d.view().tree.rows[cursor].name != "kick.wav")
    {
        assert!(
            visible_started.elapsed() < TIMEOUT,
            "visible index hit missing"
        );
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        search_slowest = search_slowest.max(tick.elapsed());
    }
    let visible_hit_search = visible_started.elapsed();

    let wide_started = Instant::now();
    d.ch('/');
    d.key(Key::Esc);
    d.ch('/');
    d.text("s49999");
    let dispatch = Instant::now();
    d.key(Key::Enter);
    search_slowest = search_slowest.max(dispatch.elapsed());
    while !answered(&d, "s49999") {
        assert!(wide_started.elapsed() < TIMEOUT, "index answer missing");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        search_slowest = search_slowest.max(tick.elapsed());
    }
    d.ch('n');
    while d
        .view()
        .tree
        .cursor
        .is_none_or(|cursor| d.view().tree.rows[cursor].name != "s49999.wav")
    {
        assert!(wide_started.elapsed() < TIMEOUT, "wide index hit missing");
        thread::sleep(Duration::from_micros(200));
        let tick = Instant::now();
        d.app.tick();
        search_slowest = search_slowest.max(tick.elapsed());
    }
    let wide_hit_search = wide_started.elapsed();
    // Clearing the term restores every listed row, so the wide listing is fully in view.
    d.ch('/');
    d.key(Key::Esc);
    assert_eq!(d.view().tree.rows.len(), BULK_FILES + 4);

    println!(
        "{}-file library, real compose and filesystem adapters",
        BULK_FILES + 1
    );
    println!("  coverage after alpha/nested opened: {alpha_coverage:?}/{nested_coverage:?}");
    println!("  terminal status: {status:?}");
    if let (Some(baseline), Some(terminal), Some(peak)) = (baseline_rss, terminal_rss, peak_rss) {
        let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        println!(
            "  process-wide RSS (harness + player + index): baseline {:.1} MiB, Complete {:.1} MiB, sampled peak {:.1} MiB, peak delta {:.1} MiB",
            mib(baseline),
            mib(terminal),
            mib(peak),
            mib(peak - baseline)
        );
    } else {
        println!("  process RSS: unavailable on this platform");
    }
    summary("  Driver::start (player + compose)", vec![startup]);
    summary("  root listing and initial status", vec![root_listing]);
    summary("  alpha Enter to 3 rows", vec![alpha_listing]);
    summary("  nested Enter to 4 rows", vec![nested_listing]);
    summary("  startup through Complete", vec![scan]);
    println!(
        "  slowest single dispatch/tick through Complete: {:.3} ms",
        slowest.as_secs_f64() * 1e3
    );
    summary("  / kick to visible indexed hit", vec![visible_hit_search]);
    summary("  / s49999 to revealed wide hit", vec![wide_hit_search]);
    println!(
        "  slowest single search dispatch/tick: {:.3} ms",
        search_slowest.as_secs_f64() * 1e3
    );
}

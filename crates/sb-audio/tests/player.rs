//! `GstPlayer` behaviour through the `Player` port, rendered into a real-time capture.
//!
//! The engine comes from `SB_AUDIO_OUTPUT`: `fake` (the default forced below — hermetic, no
//! audio daemon and no GStreamer needed), `gst` for the GStreamer appsink capture. Tests that
//! cannot run faithfully on an engine stay on another via that variable.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sb_audio::{Capture, GstPlayer};
use sb_core::conformance::{Content, Fixture, FixtureDir, FixtureSpec, Format};
use sb_core::{AdapterEvent, EventQueue, Frame, Player, Region, event_channel};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Forces `SB_AUDIO_OUTPUT` once per process: the variable when set, else `fake`. Every
/// test in this binary goes through here before any player exists, so they all agree on
/// the engine and no test depends on the machine's live daemon.
fn force_test_engine() {
    static FORCED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    FORCED.get_or_init(|| {
        if std::env::var("SB_AUDIO_OUTPUT").is_err() {
            // SAFETY: the single writer, before any player thread exists.
            unsafe { std::env::set_var("SB_AUDIO_OUTPUT", "fake") };
        }
    });
}

struct Rig {
    player: GstPlayer,
    capture: Capture,
    queue: EventQueue,
    events: Vec<AdapterEvent>,
    captured: Vec<f32>,
}

impl Rig {
    fn new() -> Self {
        force_test_engine();
        let (sink, queue, _wake) = event_channel();
        let (player, capture) = GstPlayer::with_capture(sink).expect("player");
        Self {
            player,
            capture,
            queue,
            events: Vec::new(),
            captured: Vec::new(),
        }
    }

    fn pump(&mut self) {
        self.captured.extend(self.capture.take());
        if let Some(e) = self.queue.recv_timeout(Duration::from_millis(1)) {
            self.events.push(e);
        }
        self.events.extend(self.queue.drain());
        self.captured.extend(self.capture.take());
    }

    fn wait_event(&mut self, what: &str, pred: impl Fn(&AdapterEvent) -> bool) -> AdapterEvent {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(e) = self.events.iter().find(|e| pred(e)) {
                return e.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; events: {:?}",
                self.events
            );
            self.pump();
        }
    }

    fn wait_frames(&mut self, frames: usize, channels: usize) {
        let deadline = Instant::now() + TIMEOUT;
        while self.captured.len() < frames * channels {
            assert!(
                Instant::now() < deadline,
                "timed out after {} of {frames} frames",
                self.captured.len() / channels
            );
            self.pump();
        }
    }

    /// Lets in-flight output and events arrive.
    fn settle(&mut self, time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until {
            self.pump();
        }
    }

    fn load_paused(&mut self, path: &Path) {
        self.player.load(path, false);
        self.wait_loaded(path);
        self.pump();
        self.captured.clear();
    }

    fn wait_loaded(&mut self, path: &Path) -> AdapterEvent {
        self.wait_event("Loaded", |e| {
            matches!(e, AdapterEvent::Loaded { path: p, .. } | AdapterEvent::PlayerError { path: p, .. } if p == path)
        })
    }

    fn ended(&self, path: &Path) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e, AdapterEvent::PlaybackEnded { path: p } if p == path))
    }
}

fn fixture(
    dir: &FixtureDir,
    name: &str,
    format: Format,
    rate: u32,
    ch: u16,
    frames: u64,
    content: Content,
) -> Fixture {
    dir.write(
        name,
        FixtureSpec {
            format,
            sample_rate: rate,
            channels: ch,
            frames,
            content,
        },
    )
    .expect("fixture")
}

fn noise(dir: &FixtureDir, name: &str, frames: u64) -> Fixture {
    fixture(
        dir,
        name,
        Format::WavF32,
        44_100,
        2,
        frames,
        Content::Noise { seed: 11 },
    )
}

fn impulse(dir: &FixtureDir) -> Fixture {
    fixture(
        dir,
        "impulse",
        Format::WavF32,
        44_100,
        2,
        44_100,
        Content::Impulse { at: 30_001 },
    )
}

fn frame_eq(captured: &[f32], i: usize, source: &[f32], s: usize, ch: usize) -> bool {
    captured[i * ch..(i + 1) * ch]
        .iter()
        .zip(&source[s * ch..(s + 1) * ch])
        .all(|(a, b)| a.to_bits() == b.to_bits())
}

/// Walks the capture through the source: each rendered frame must be the next source frame,
/// or, where the previous frame ended one of `ends`, one of `starts`. Returns the source frame
/// after the last rendered one.
fn walk(
    captured: &[f32],
    source: &[f32],
    ch: usize,
    first: usize,
    ends: &[usize],
    starts: &[usize],
) -> usize {
    let mut next = first;
    for i in 0..captured.len() / ch {
        if next * ch < source.len() && frame_eq(captured, i, source, next, ch) {
            next += 1;
            continue;
        }
        let jumped = ends
            .contains(&next)
            .then(|| {
                starts
                    .iter()
                    .copied()
                    .find(|&s| frame_eq(captured, i, source, s, ch))
            })
            .flatten();
        match jumped {
            Some(s) => next = s + 1,
            None => panic!("rendered frame {i} breaks continuity after source frame {next}"),
        }
    }
    next
}

fn impulse_at(captured: &[f32], ch: usize) -> Vec<usize> {
    captured
        .chunks(ch)
        .enumerate()
        .filter(|(_, f)| f.iter().any(|s| s.abs() > 0.5))
        .map(|(i, _)| i)
        .collect()
}

/// The output frame of the loudest captured sample on channel 0.
fn peak_at(captured: &[f32], ch: usize) -> usize {
    captured
        .chunks(ch)
        .enumerate()
        .max_by(|a, b| a.1[0].abs().total_cmp(&b.1[0].abs()))
        .map(|(i, _)| i)
        .expect("non-empty capture")
}

/// Loads `path` paused, sets the manual rate and restarts the timeline at frame 0 with a
/// seek, then plays. The seek's flush applies `Feed::at(0, rate)`, so every read lands on
/// the rate's sublattice from frame 0 no matter how much preroll the paused output pushed
/// at the old rate before the commands were handled.
fn play_from_zero_at_rate(rig: &mut Rig, path: &Path, rate: f32) {
    rig.player.load(path, false);
    rig.player.set_rate(rate);
    rig.player.seek(Frame(0));
    rig.wait_loaded(path);
    rig.settle(Duration::from_millis(50));
    rig.pump();
    rig.captured.clear();
    rig.player.play();
}

#[test]
fn loaded_reports_the_source_length_and_rate() {
    let dir = FixtureDir::new().unwrap();
    let cases = [
        (Format::Wav16, 44_100, 2, 22_050),
        (Format::WavF32, 48_000, 1, 48_000),
        (Format::Aiff16, 22_050, 2, 12_345),
        (Format::Flac16, 96_000, 2, 96_001),
    ];
    let mut rig = Rig::new();
    for (i, (format, rate, ch, frames)) in cases.into_iter().enumerate() {
        let f = fixture(
            &dir,
            &format!("f{i}"),
            format,
            rate,
            ch,
            frames,
            Content::Noise { seed: 1 },
        );
        rig.player.load(&f.path, false);
        let loaded = rig.wait_loaded(&f.path);
        assert_eq!(
            loaded,
            AdapterEvent::Loaded {
                path: f.path.clone(),
                frames: Some(frames),
                sample_rate: rate
            },
            "{format:?}"
        );
        assert_eq!(
            rig.player.position(),
            Some(Frame(0)),
            "{format:?} loads paused at 0"
        );
    }
}

#[test]
fn an_empty_file_loads_and_ends_at_once() {
    let dir = FixtureDir::new().unwrap();
    let f = noise(&dir, "empty", 0);
    let mut rig = Rig::new();
    rig.player.load(&f.path, true);
    let loaded = rig.wait_loaded(&f.path);
    assert_eq!(
        loaded,
        AdapterEvent::Loaded {
            path: f.path.clone(),
            frames: Some(0),
            sample_rate: 44_100
        }
    );
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    assert_eq!(rig.player.position(), Some(Frame(0)));
}

#[test]
fn enabling_the_loop_while_playing_continues_without_a_gap() {
    let dir = FixtureDir::new().unwrap();
    let f = noise(&dir, "noise", 11_025);
    let n = 11_025;
    let mut rig = Rig::new();
    rig.player.load(&f.path, true);
    rig.wait_frames(2_000, 2);
    rig.player.set_loop(Region::whole(n));
    rig.wait_frames(3 * n as usize, 2);
    let rendered = rig.captured.len() / 2;
    for i in 0..rendered {
        assert!(
            frame_eq(&rig.captured, i, &f.signal.samples, i % n as usize, 2),
            "frame {i}"
        );
    }
    assert!(!rig.ended(&f.path), "no PlaybackEnded while looping");
}

#[test]
fn enabling_the_loop_in_the_last_moments_of_a_short_file_still_loops_seamlessly() {
    let dir = FixtureDir::new().unwrap();
    let n = 4_000;
    let f = noise(&dir, "short", n);
    let mut rig = Rig::new();
    rig.player.load(&f.path, true);
    // Past n - 20 ms, the whole file has been fed and only the output still holds the tail.
    rig.wait_frames(3_300, 2);
    rig.player.set_loop(Region::whole(n));
    rig.wait_frames(4 * n as usize, 2);
    let rendered = rig.captured.len() / 2;
    for i in 0..rendered {
        assert!(
            frame_eq(&rig.captured, i, &f.signal.samples, i % n as usize, 2),
            "frame {i}"
        );
    }
    assert!(!rig.ended(&f.path), "no PlaybackEnded while looping");
}

#[test]
fn clearing_the_loop_while_looping_plays_on_to_the_end() {
    let dir = FixtureDir::new().unwrap();
    let n = 8_000usize;
    let f = noise(&dir, "noise", n as u64);
    let mut rig = Rig::new();
    rig.load_paused(&f.path);
    rig.player.set_loop(Region::whole(n as u64));
    rig.player.play();
    rig.wait_frames(n + n / 2, 2);
    rig.player.set_loop(None);
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    let rendered = rig.captured.len() / 2;
    assert_eq!(
        rendered % n,
        0,
        "playback stops exactly at the end of a pass"
    );
    for i in 0..rendered {
        assert!(
            frame_eq(&rig.captured, i, &f.signal.samples, i % n, 2),
            "frame {i}"
        );
    }
    assert_eq!(
        rig.player.position(),
        Some(Frame(n as u64)),
        "the playhead stays at the end"
    );
}

#[test]
fn changing_the_region_while_looping_takes_effect_without_a_gap() {
    let dir = FixtureDir::new().unwrap();
    let n = 22_050;
    let f = noise(&dir, "noise", n);
    let first = Region::new(Frame(5_001), Frame(9_000)).unwrap();
    let second = Region::new(Frame(1_000), Frame(3_000)).unwrap();
    let mut rig = Rig::new();
    rig.load_paused(&f.path);
    rig.player.set_loop(Some(first));
    rig.player.seek(first.start());
    rig.pump();
    rig.captured.clear();
    rig.player.play();
    rig.wait_frames(6_000, 2);
    rig.player.set_loop(Some(second));
    // The cursor is past the new region, so playback runs to the end of the file, then loops it.
    rig.wait_frames(6_000 + 13_050 + 2_000 + 3 * 2_000, 2);
    let src = &f.signal.samples;
    let next = walk(
        &rig.captured,
        src,
        2,
        5_001,
        &[9_000, n as usize, 3_000],
        &[5_001, 1_000],
    );
    assert!(
        (1_000..=3_000).contains(&next),
        "ends inside the new region, at {next}"
    );
    let tail = &rig.captured[rig.captured.len() - 4_000 * 2..];
    let origin = origin_in(tail, src, second);
    walk(tail, src, 2, origin, &[3_000], &[1_000]);
}

#[test]
fn a_load_storm_ends_with_only_the_last_file_playing() {
    let dir = FixtureDir::new().unwrap();
    let files: Vec<Fixture> = (0..50)
        .map(|i| noise(&dir, &format!("s{i}"), 2_000 + i))
        .collect();
    let mut rig = Rig::new();
    let started = Instant::now();
    for f in &files {
        rig.player.load(&f.path, true);
    }
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "load returns immediately"
    );
    let last = files.last().unwrap();
    rig.wait_event(
        "the last file to end",
        |e| matches!(e, AdapterEvent::PlaybackEnded { path } if path == &last.path),
    );
    rig.settle(Duration::from_millis(100));
    let first_of_last = rig
        .events
        .iter()
        .position(|e| event_path(e) == Some(&last.path))
        .unwrap();
    let after: Vec<_> = rig.events[first_of_last..].iter().collect();
    assert!(
        after.iter().all(|e| event_path(e) == Some(&last.path)),
        "events for replaced files after the last one started: {after:?}"
    );
    let loaded = after
        .iter()
        .filter(|e| matches!(e, AdapterEvent::Loaded { .. }))
        .count();
    assert_eq!(loaded, 1, "one Loaded for the last file");
    let ended = rig
        .events
        .iter()
        .filter(|e| matches!(e, AdapterEvent::PlaybackEnded { .. }))
        .count();
    assert_eq!(ended, 1, "only the last file plays to its end");
    let n = last.spec.frames as usize * 2;
    assert!(rig.captured.len() >= n);
    let tail = &rig.captured[rig.captured.len() - n..];
    assert!(
        tail.iter()
            .zip(&last.signal.samples)
            .all(|(a, b)| a.to_bits() == b.to_bits()),
        "the output ends with the whole last file"
    );
}

fn event_path(e: &AdapterEvent) -> Option<&PathBuf> {
    match e {
        AdapterEvent::Loaded { path, .. }
        | AdapterEvent::PlaybackEnded { path }
        | AdapterEvent::PlayerError { path, .. } => Some(path),
        _ => None,
    }
}

#[test]
fn unreadable_files_report_player_error_and_the_player_recovers() {
    let dir = FixtureDir::new().unwrap();
    let corrupt = dir.path().join("corrupt.wav");
    std::fs::write(&corrupt, b"RIFF\x24\x00\x00\x00WAVEjunkjunkjunkjunk").unwrap();
    let text = dir.path().join("notes.wav");
    std::fs::write(
        &text,
        "not audio at all, just some text that is long enough to typefind",
    )
    .unwrap();
    let missing = dir.path().join("missing.wav");
    let good = noise(&dir, "good", 4_000);
    let mut rig = Rig::new();
    for bad in [&corrupt, &text, &missing] {
        rig.player.load(bad, true);
        let event = rig.wait_loaded(bad);
        assert!(
            matches!(event, AdapterEvent::PlayerError { .. }),
            "{bad:?}: {event:?}"
        );
        assert_eq!(rig.player.position(), None, "{bad:?}: nothing loaded");
        rig.player.play();
        rig.player.seek(Frame(10));
        rig.player.set_loop(Region::whole(10));
    }
    rig.player.load(&good.path, true);
    rig.wait_event("the good file to end", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
}

#[test]
fn a_burst_of_paused_seeks_lands_exactly_on_the_newest() {
    let dir = FixtureDir::new().unwrap();
    let f = impulse(&dir);
    let mut rig = Rig::new();
    rig.load_paused(&f.path);
    for to in [1_000, 40_000, 5_000, 29_999, 20_000] {
        rig.player.seek(Frame(to));
    }
    assert_eq!(rig.player.position(), Some(Frame(20_000)));
    rig.settle(Duration::from_millis(30));
    assert_eq!(
        rig.player.position(),
        Some(Frame(20_000)),
        "after the seeks settle"
    );
    rig.captured.clear();
    rig.player.play();
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    assert_eq!(impulse_at(&rig.captured, 2), vec![10_001]);
    assert_eq!(rig.captured.len() / 2, 44_100 - 20_000);
}

#[test]
fn a_seek_before_the_file_is_ready_applies_once_it_is() {
    let dir = FixtureDir::new().unwrap();
    let f = impulse(&dir);
    let mut rig = Rig::new();
    rig.player.load(&f.path, false);
    rig.player.seek(Frame(25_000));
    assert_eq!(rig.player.position(), Some(Frame(25_000)));
    rig.wait_loaded(&f.path);
    assert_eq!(rig.player.position(), Some(Frame(25_000)));
    rig.pump();
    rig.captured.clear();
    rig.player.play();
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    assert_eq!(impulse_at(&rig.captured, 2), vec![5_001]);
}

#[test]
fn stop_rewinds_and_play_after_the_end_starts_over() {
    let dir = FixtureDir::new().unwrap();
    let f = impulse(&dir);
    let mut rig = Rig::new();
    rig.player.load(&f.path, true);
    rig.wait_frames(5_000, 2);
    rig.player.stop();
    assert_eq!(rig.player.position(), Some(Frame(0)));
    rig.settle(Duration::from_millis(50));
    assert_eq!(rig.player.position(), Some(Frame(0)), "stopped stays at 0");
    rig.captured.clear();
    rig.player.play();
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    assert_eq!(
        rig.captured.len() / 2,
        44_100,
        "plays the whole file from frame 0"
    );
    assert_eq!(impulse_at(&rig.captured, 2), vec![30_001]);
    assert_eq!(rig.player.position(), Some(Frame(44_100)));

    rig.events.clear();
    rig.captured.clear();
    rig.player.play();
    rig.wait_event("PlaybackEnded again", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    assert_eq!(
        impulse_at(&rig.captured, 2),
        vec![30_001],
        "play after the end restarts"
    );
}

#[test]
fn position_tracks_playback_and_seeking_to_the_end_ends_or_wraps() {
    let dir = FixtureDir::new().unwrap();
    let f = noise(&dir, "noise", 22_050);
    let mut rig = Rig::new();
    rig.player.load(&f.path, true);
    rig.wait_frames(1, 2);
    let mut last = 0;
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline && !rig.ended(&f.path) {
        let p = rig.player.position().expect("loaded").0;
        assert!(p >= last && p <= 22_050, "position {p} after {last}");
        last = p;
        rig.pump();
    }
    assert!(last > 0, "the playhead advanced");

    rig.player.seek(Frame(u64::MAX));
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    assert_eq!(rig.player.position(), Some(Frame(22_050)));

    let region = Region::new(Frame(100), Frame(2_000)).unwrap();
    rig.events.clear();
    rig.player.set_loop(Some(region));
    rig.player.seek(Frame(1_000));
    rig.player.play();
    rig.wait_frames(1, 2);
    rig.captured.clear();
    rig.player.seek(Frame(22_050));
    rig.settle(Duration::from_millis(50));
    rig.captured.clear();
    rig.settle(Duration::from_millis(100));
    let origin = origin_in(&rig.captured, &f.signal.samples, region);
    walk(
        &rig.captured,
        &f.signal.samples,
        2,
        origin,
        &[2_000],
        &[100],
    );
    assert!(
        !rig.ended(&f.path),
        "seeking to the end while looping wraps to the loop start"
    );
}

/// The source frame of the first captured frame, which must lie inside `region`.
fn origin_in(captured: &[f32], source: &[f32], region: Region) -> usize {
    (region.start().0 as usize..region.end().0 as usize)
        .find(|&s| frame_eq(captured, 0, source, s, 2))
        .expect("the output is inside the loop region")
}

#[test]
fn lossy_files_play_and_their_impulse_offset_is_reported() {
    let dir = FixtureDir::new().unwrap();
    for format in [Format::Mp3, Format::OggVorbis] {
        let spec = FixtureSpec {
            format,
            sample_rate: 44_100,
            channels: 2,
            frames: 44_100,
            content: Content::Impulse { at: 22_051 },
        };
        let f = match dir.write(&format!("lossy{format:?}"), spec) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("skipping {format:?}: {e}");
                continue;
            }
        };
        let mut rig = Rig::new();
        rig.player.load(&f.path, true);
        let loaded = rig.wait_loaded(&f.path);
        rig.wait_event("PlaybackEnded", |e| {
            matches!(e, AdapterEvent::PlaybackEnded { .. })
        });
        rig.pump();
        let peak = rig
            .captured
            .chunks(2)
            .enumerate()
            .max_by(|a, b| a.1[0].abs().total_cmp(&b.1[0].abs()))
            .map(|(i, _)| i as i64)
            .unwrap();
        let offset = peak - 22_051;
        eprintln!(
            "{format:?}: {loaded:?}; rendered {} frames; impulse offset {offset}",
            rig.captured.len() / 2
        );
        assert!(
            offset.abs() <= 2,
            "{format:?}: priming not removed, offset {offset}"
        );
    }
}

/// Opus has no symphonia decoder, so this file can only play through the Gst fallback
/// (ADR-0038 phase 2), which the gst-free build does not compile. Opus decodes at 48 kHz
/// regardless of the source rate, so the impulse at 22051/44100 s lands near frame 24001
/// at 48 kHz.
#[cfg(feature = "gst-output")]
#[test]
fn opus_files_play_through_the_gstreamer_fallback() {
    use std::process::{Command, Stdio};
    let dir = FixtureDir::new().unwrap();
    let f = fixture(
        &dir,
        "opus-source",
        Format::Wav16,
        44_100,
        2,
        44_100,
        Content::Impulse { at: 22_051 },
    );
    let opus = f.path.with_extension("opus");
    let encoded = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&f.path)
        .args(["-c:a", "libopus"])
        .arg(&opus)
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !encoded {
        eprintln!("skipping: ffmpeg cannot encode libopus");
        return;
    }
    let mut rig = Rig::new();
    rig.player.load(&opus, true);
    let loaded = rig.wait_loaded(&opus);
    let AdapterEvent::Loaded {
        frames,
        sample_rate,
        ..
    } = loaded
    else {
        panic!("opus must load through the fallback, got {loaded:?}");
    };
    assert_eq!(sample_rate, 48_000, "opus decodes at 48 kHz");
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    let peak = rig
        .captured
        .chunks(2)
        .enumerate()
        .max_by(|a, b| a.1[0].abs().total_cmp(&b.1[0].abs()))
        .map(|(i, _)| i as i64)
        .unwrap();
    let rendered = rig.captured.len() / 2;
    eprintln!("opus: {frames:?}; rendered {rendered} frames; impulse at {peak}");
    assert!(
        (peak - 24_001).abs() <= 64,
        "opus impulse at {peak}, expected near 24001 (priming removed)"
    );
    assert!(
        (rendered as i64 - 48_000).abs() <= 256,
        "opus rendered {rendered} frames, expected near 48000"
    );
}

#[test]
fn double_rate_halves_the_render_and_the_impulse_frame() {
    let dir = FixtureDir::new().unwrap();
    // An even-frame impulse: at exactly 2x from frame 0 the deck's point sampling
    // (ADR-0040) reads every other source frame, so an odd-frame impulse falls between
    // the reads and is not heard at all.
    let f = fixture(
        &dir,
        "impulse-even",
        Format::WavF32,
        44_100,
        2,
        44_100,
        Content::Impulse { at: 30_000 },
    );
    let mut rig = Rig::new();
    play_from_zero_at_rate(&mut rig, &f.path, 2.0);
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    let rendered = rig.captured.len() / 2;
    assert!(
        (rendered as i64 - 22_050).abs() <= 64,
        "rendered {rendered} frames, expected about half of 44100"
    );
    let peak = peak_at(&rig.captured, 2);
    assert!(
        (peak as i64 - 15_000).abs() <= 64,
        "impulse heard at output frame {peak}, expected near 15000"
    );
}

#[test]
fn half_rate_doubles_the_render_and_the_impulse_frame() {
    let dir = FixtureDir::new().unwrap();
    let f = impulse(&dir);
    let mut rig = Rig::new();
    play_from_zero_at_rate(&mut rig, &f.path, 0.5);
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    let rendered = rig.captured.len() / 2;
    assert!(
        (rendered as i64 - 88_200).abs() <= 128,
        "rendered {rendered} frames, expected about double 44100"
    );
    let peak = peak_at(&rig.captured, 2);
    assert!(
        (peak as i64 - 60_002).abs() <= 64,
        "impulse heard at output frame {peak}, expected near 60002"
    );
}

#[test]
fn position_advances_at_the_set_rate() {
    let dir = FixtureDir::new().unwrap();
    let f = impulse(&dir);
    let mut rig = Rig::new();
    play_from_zero_at_rate(&mut rig, &f.path, 2.0);
    rig.wait_frames(4_000, 2);
    let out = (rig.captured.len() / 2) as u64;
    let position = rig.player.position().expect("loaded").0;
    // The heard output frames map back to source frames at 2x; the heard counter runs
    // ahead of the capture by up to the output's queued lead.
    assert!(
        position >= 2 * out - 64 && position <= 2 * out + 4_000,
        "position {position} after {out} rendered output frames at 2x"
    );
}

#[test]
fn returning_to_normal_rate_mid_play_keeps_the_render_continuous() {
    let dir = FixtureDir::new().unwrap();
    let f = impulse(&dir);
    let mut rig = Rig::new();
    play_from_zero_at_rate(&mut rig, &f.path, 2.0);
    rig.wait_frames(2_000, 2);
    rig.player.set_rate(1.0);
    // Frames keep coming across the change.
    rig.wait_frames(8_000, 2);
    rig.wait_event("PlaybackEnded", |e| {
        matches!(e, AdapterEvent::PlaybackEnded { .. })
    });
    rig.pump();
    let rendered = rig.captured.len() / 2;
    // A short 2x head and then 1x: between a pure 2x render (22050) and a pure 1x (44100).
    assert!(
        rendered > 24_000 && rendered < 43_500,
        "rendered {rendered} frames across the rate change"
    );
    // The 1x segment reads every source frame, so the impulse is heard exactly once.
    assert_eq!(
        impulse_at(&rig.captured, 2).len(),
        1,
        "the impulse is heard exactly once at 1x"
    );
}

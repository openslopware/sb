//! Realtime estimator tests (ADR-0044): the public `live` API reads generated click tracks at
//! known tempos, independent of how the audio is split into blocks.

use sb_analyzer_tempo::live::{LiveReading, LiveTempo};
use sb_core::signals::{Signal, click_track, noise};

const RATE: u32 = 44_100;

fn frames(seconds: f64) -> u64 {
    (seconds * f64::from(RATE)).round() as u64
}

/// Feeds the signal to a fresh estimator in blocks of `block` samples and returns the
/// sequence of distinct readings observed after each block (consecutive duplicates removed).
/// Window completions fall at fixed sample counts whatever the block size, and no block
/// here spans two completions, so this sequence is block-size independent.
fn reading_sequence(signal: &Signal, block: usize) -> Vec<Option<LiveReading>> {
    let mut live = LiveTempo::new();
    let mut sequence: Vec<Option<LiveReading>> = Vec::new();
    for chunk in signal.samples.chunks(block.max(1)) {
        live.push(chunk);
        let reading = live.reading();
        if sequence.last() != Some(&reading) {
            sequence.push(reading);
        }
    }
    sequence
}

fn final_reading(signal: &Signal, block: usize) -> Option<LiveReading> {
    let mut live = LiveTempo::new();
    for chunk in signal.samples.chunks(block.max(1)) {
        live.push(chunk);
    }
    live.reading()
}

fn with_noise(signal: &Signal, amplitude: f32) -> Signal {
    let background = noise(17, amplitude, RATE, 1, signal.frames());
    Signal {
        samples: signal
            .samples
            .iter()
            .zip(&background.samples)
            .map(|(s, n)| s + n)
            .collect(),
        ..signal.clone()
    }
}

#[test]
fn click_tracks_read_within_half_a_bpm() {
    for bpm in [70.0, 120.0, 180.0, 123.4] {
        let signal = click_track(bpm, RATE, 1, frames(30.0));
        let reading = final_reading(&signal, 4096)
            .unwrap_or_else(|| panic!("{bpm} BPM: no reading after 30 s"));
        assert!(
            (f64::from(reading.bpm) - bpm).abs() <= 0.5,
            "{bpm} BPM: found {}",
            reading.bpm
        );
        assert!(
            (0.0..=1.0).contains(&reading.confidence) && reading.confidence > 0.5,
            "{bpm} BPM: confidence {}",
            reading.confidence
        );
    }
}

#[test]
fn click_track_in_noise_reads_within_half_a_bpm() {
    // Uniform noise of ±0.25 under clicks peaking at 0.8, as in the batch tests.
    let signal = with_noise(&click_track(120.0, RATE, 1, frames(30.0)), 0.25);
    let reading = final_reading(&signal, 4096).expect("no reading after 30 s");
    assert!(
        (f64::from(reading.bpm) - 120.0).abs() <= 0.5,
        "found {}",
        reading.bpm
    );
    assert!(
        reading.confidence > 0.3,
        "confidence {}",
        reading.confidence
    );
}

#[test]
fn block_size_does_not_change_the_readings() {
    let signal = click_track(123.4, RATE, 1, frames(20.0));
    let sequences: Vec<Vec<Option<LiveReading>>> = [1, 7, 333, 4096, 65_536]
        .iter()
        .map(|&block| reading_sequence(&signal, block))
        .collect();
    for (block, sequence) in [1, 7, 333, 4096, 65_536].iter().zip(&sequences) {
        assert_eq!(
            sequence, &sequences[0],
            "block size {block} gives different readings"
        );
    }
    // ~1.5 s per update after the ~6 s first reading: 20 s holds about ten readings.
    assert!(
        sequences[0].len() >= 5,
        "only {} distinct readings in 20 s",
        sequences[0].len()
    );
    let last = sequences[0].last().copied().flatten().expect("no reading");
    assert!(
        (f64::from(last.bpm) - 123.4).abs() <= 0.5,
        "found {}",
        last.bpm
    );
}

#[test]
fn no_reading_before_the_first_scorable_window() {
    // The first 512-value window completes once 520 detection values exist (512 plus the
    // threshold's 8-value lookahead): 520 * 512 = 266240 samples, 6.04 s at 44.1 kHz.
    const FIRST_WINDOW: u64 = 520 * 512;
    let signal = click_track(120.0, RATE, 1, frames(10.0));
    let mut live = LiveTempo::new();
    let mut fed = 0u64;
    for chunk in signal.samples.chunks(4096) {
        live.push(chunk);
        fed += chunk.len() as u64;
        if fed < FIRST_WINDOW {
            assert_eq!(live.reading(), None, "reading at {fed} samples");
        } else {
            assert!(live.reading().is_some(), "no reading at {fed} samples");
        }
    }

    // Silence never yields a reading, however long.
    let silence = Signal {
        samples: vec![0.0; frames(30.0) as usize],
        sample_rate: RATE,
        channels: 1,
    };
    assert_eq!(final_reading(&silence, 4096), None);
}

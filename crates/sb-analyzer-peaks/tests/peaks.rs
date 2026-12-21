use std::num::NonZeroUsize;

use sb_analyzer_peaks::PeaksAnalyzerFactory;
use sb_core::signals::{Signal, drive, impulse, noise, silence, sine};
use sb_core::{
    AnalyzerFactory, AudioProps, AudioSpec, Facet, FacetKind, FacetValue, PeakBucket, Peaks,
};

const RATE: u32 = 8_000;
const BLOCK_SIZES: [usize; 3] = [1, 64, 4096];

fn factory(buckets: usize) -> PeaksAnalyzerFactory {
    PeaksAnalyzerFactory {
        buckets: NonZeroUsize::new(buckets).unwrap(),
    }
}

fn peaks(buckets: usize, signal: &Signal, hint: Option<u64>, block: usize) -> Peaks {
    let props = AudioProps {
        frames: hint,
        ..signal.props()
    };
    let mut analyzer = factory(buckets).create();
    match drive(analyzer.as_mut(), &props, signal, block) {
        Ok(Facet {
            value: FacetValue::Peaks(p),
            confidence: None,
        }) => (*p).clone(),
        other => panic!("expected peaks, got {other:?}"),
    }
}

/// The extremes of every frame `k` with `floor(k * len / frames) == i`, per bucket `i`.
fn reference(signal: &Signal, buckets: usize) -> Vec<(f32, f32)> {
    let frames = signal.frames();
    let len = buckets.min(frames as usize);
    let mut out = vec![(f32::INFINITY, f32::NEG_INFINITY); len];
    for (k, &s) in signal.samples.iter().enumerate() {
        let b = &mut out[k * len / frames as usize];
        *b = (b.0.min(s), b.1.max(s));
    }
    out
}

fn extremes(p: &Peaks) -> Vec<(f32, f32)> {
    p.buckets.iter().map(|b| (b.min, b.max)).collect()
}

#[test]
fn factory_describes_a_mono_peaks_analyzer() {
    let f = factory(16);
    assert_eq!(f.info().produces, [FacetKind::Peaks]);
    let analyzer = f.create();
    assert_eq!(analyzer.kind(), FacetKind::Peaks);
    assert_eq!(analyzer.input(), AudioSpec::MONO);
}

#[test]
fn sine_reaches_its_amplitude_in_every_bucket() {
    // 100 Hz at 8 kHz is 80 frames per period; every bucket spans whole periods.
    let signal = sine(100.0, 0.5, RATE, 1, 8_000);
    for hint in [Some(8_000), None] {
        let p = peaks(50, &signal, hint, 64);
        assert_eq!(p.frames, 8_000);
        assert_eq!(p.buckets.len(), 50);
        for (i, b) in p.buckets.iter().enumerate() {
            assert!(
                (b.max - 0.5).abs() < 1e-3,
                "hint {hint:?} bucket {i} max {}",
                b.max
            );
            assert!(
                (b.min + 0.5).abs() < 1e-3,
                "hint {hint:?} bucket {i} min {}",
                b.min
            );
        }
    }
}

#[test]
fn silence_gives_zero_buckets() {
    let p = peaks(32, &silence(RATE, 1, 1_000), Some(1_000), 64);
    assert_eq!(p.frames, 1_000);
    assert_eq!(p.buckets, vec![PeakBucket::default(); 32]);
}

#[test]
fn impulse_lands_in_bucket_floor_k_len_over_frames() {
    let cases: [(u64, usize, &[u64]); 2] = [
        (1_000, 7, &[0, 142, 143, 285, 286, 571, 999]),
        (100_000, 7, &[0, 14_285, 14_286, 50_000, 99_999]),
    ];
    for (frames, buckets, positions) in cases {
        for &k in positions {
            let p = peaks(buckets, &impulse(k, RATE, 1, frames), Some(frames), 64);
            let hit = (k * buckets as u64 / frames) as usize;
            for (i, b) in p.buckets.iter().enumerate() {
                let want = if i == hit { 1.0 } else { 0.0 };
                assert_eq!((b.min, b.max), (0.0, want), "k {k} bucket {i}");
            }
        }
    }
}

#[test]
fn noise_matches_the_bucket_definition_exactly() {
    let short = noise(7, 0.8, RATE, 1, 1_000);
    let long = noise(11, 0.8, RATE, 1, 100_000);
    let hinted = peaks(37, &short, Some(1_000), 64);
    assert_eq!(extremes(&hinted), reference(&short, 37));
    assert_eq!(
        peaks(37, &short, None, 64),
        hinted,
        "bands agree without the hint"
    );
    assert_eq!(
        extremes(&peaks(10, &long, Some(100_000), 64)),
        reference(&long, 10)
    );
}

#[test]
fn shorter_than_buckets_gives_one_bucket_per_frame() {
    let signal = noise(3, 0.9, RATE, 1, 5);
    for hint in [Some(5), Some(3), None] {
        let p = peaks(64, &signal, hint, 2);
        assert_eq!(p.frames, 5);
        let per_frame: Vec<_> = signal.samples.iter().map(|&s| (s, s)).collect();
        assert_eq!(extremes(&p), per_frame, "hint {hint:?}");
    }
}

#[test]
fn empty_stream_gives_no_buckets() {
    let signal = silence(RATE, 1, 0);
    for hint in [Some(0), Some(500), None] {
        let p = peaks(16, &signal, hint, 64);
        assert_eq!(
            p,
            Peaks {
                buckets: vec![],
                frames: 0
            },
            "hint {hint:?}"
        );
    }
}

#[test]
fn wrong_frame_hint_falls_back_to_counted_frames() {
    let signal = noise(5, 0.7, RATE, 1, 1_000);
    for hint in [
        None,
        Some(0),
        Some(1),
        Some(999),
        Some(1_001),
        Some(1_000_000_000),
    ] {
        assert_eq!(
            extremes(&peaks(37, &signal, hint, 64)),
            reference(&signal, 37),
            "hint {hint:?}"
        );
    }
}

#[test]
fn long_stream_without_hint_keeps_extremes_and_impulse_bucket() {
    // 4 buckets of 2_500 frames: far more frames than the analyzer keeps cells for.
    let wave = sine(100.0, 0.5, RATE, 1, 10_000);
    for b in peaks(4, &wave, None, 64).buckets {
        assert!(
            (b.max - 0.5).abs() < 1e-3 && (b.min + 0.5).abs() < 1e-3,
            "{b:?}"
        );
    }
    let p = peaks(4, &impulse(3_750, RATE, 1, 10_000), Some(20_000), 64);
    assert_eq!(p.frames, 10_000);
    let maxima: Vec<f32> = p.buckets.iter().map(|b| b.max).collect();
    assert_eq!(maxima, [0.0, 1.0, 0.0, 0.0]);
}

#[test]
fn block_size_does_not_change_the_result() {
    let signal = noise(9, 1.0, RATE, 1, 100_000);
    for hint in [Some(100_000), None, Some(50_000)] {
        let results: Vec<Peaks> = BLOCK_SIZES
            .iter()
            .map(|&block| peaks(37, &signal, hint, block))
            .collect();
        assert!(
            results.windows(2).all(|w| w[0] == w[1]),
            "hint {hint:?}: block sizes {BLOCK_SIZES:?} disagree"
        );
    }
}

/// Band RMS of a 0.5-amplitude sine at `freq`, averaged over the buckets past the filters' settling.
fn band_levels(freq: f64) -> [f32; 3] {
    let rate = 44_100;
    let signal = sine(freq, 0.5, rate, 1, u64::from(rate));
    let p = peaks(20, &signal, Some(u64::from(rate)), 4096);
    let settled = &p.buckets[2..];
    let mean =
        |f: fn(&PeakBucket) -> f32| settled.iter().map(f).sum::<f32>() / settled.len() as f32;
    [mean(|b| b.low), mean(|b| b.mid), mean(|b| b.high)]
}

#[test]
fn each_band_holds_a_sine_inside_it_and_rejects_the_others() {
    let full = 0.5 / 2f32.sqrt();
    for (freq, band) in [(40.0, 0), (600.0, 1), (8_000.0, 2)] {
        let levels = band_levels(freq);
        for (i, level) in levels.into_iter().enumerate() {
            if i == band {
                assert!(
                    (level / full - 1.0).abs() < 0.03,
                    "{freq} Hz band {i}: {level}"
                );
            } else {
                assert!(
                    level / full < 0.05,
                    "{freq} Hz leaks into band {i}: {level}"
                );
            }
        }
    }
}

#[test]
fn a_sine_at_a_crossover_splits_between_the_neighbouring_bands() {
    // Linkwitz-Riley sections are -6 dB at the cutoff: half the amplitude in each band.
    let full = 0.5 / 2f32.sqrt();
    let [low, mid, _] = band_levels(150.0);
    assert!((low / full - 0.5).abs() < 0.05, "low {low}");
    assert!((mid / full - 0.5).abs() < 0.05, "mid {mid}");
    let [_, mid, high] = band_levels(2_000.0);
    assert!((mid / full - 0.5).abs() < 0.05, "mid {mid}");
    assert!((high / full - 0.5).abs() < 0.05, "high {high}");
}

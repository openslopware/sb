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

/// Bucket `i` holds the extremes of every frame `k` with `floor(k * len / frames) == i`.
fn reference(signal: &Signal, buckets: usize) -> Peaks {
    let frames = signal.frames();
    let len = buckets.min(frames as usize);
    let mut out = vec![
        PeakBucket {
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
        };
        len
    ];
    for (k, &s) in signal.samples.iter().enumerate() {
        let b = &mut out[k * len / frames as usize];
        b.min = b.min.min(s);
        b.max = b.max.max(s);
    }
    Peaks {
        buckets: out,
        frames,
    }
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
    assert_eq!(p.buckets, vec![PeakBucket { min: 0.0, max: 0.0 }; 32]);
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
                assert_eq!(
                    *b,
                    PeakBucket {
                        min: 0.0,
                        max: want
                    },
                    "k {k} bucket {i}"
                );
            }
        }
    }
}

#[test]
fn noise_matches_the_bucket_definition_exactly() {
    let short = noise(7, 0.8, RATE, 1, 1_000);
    let long = noise(11, 0.8, RATE, 1, 100_000);
    assert_eq!(peaks(37, &short, Some(1_000), 64), reference(&short, 37));
    assert_eq!(peaks(37, &short, None, 64), reference(&short, 37));
    assert_eq!(peaks(10, &long, Some(100_000), 64), reference(&long, 10));
}

#[test]
fn shorter_than_buckets_gives_one_bucket_per_frame() {
    let signal = noise(3, 0.9, RATE, 1, 5);
    for hint in [Some(5), Some(3), None] {
        let p = peaks(64, &signal, hint, 2);
        assert_eq!(p.frames, 5);
        let per_frame: Vec<_> = signal
            .samples
            .iter()
            .map(|&s| PeakBucket { min: s, max: s })
            .collect();
        assert_eq!(p.buckets, per_frame, "hint {hint:?}");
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
            peaks(37, &signal, hint, 64),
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

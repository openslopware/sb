use sb_analyzer_tempo::TempoAnalyzerFactory;
use sb_core::signals::{Signal, click_track, drive, noise, silence, sine};
use sb_core::{
    AnalyzerFactory, AudioSpec, Basis, Channels, Cost, Facet, FacetKind, FacetValue, Tempo,
};

const RATE: u32 = 44_100;

/// 30 s of clicks at each tempo, and the tempo loop snapping makes of it. 120 and 128 BPM fill
/// 60 and 64 beats exactly. 174 BPM is 87 beats, a whole beat short of 88, so it stays. The
/// others are further than a quarter beat from any multiple of 4 beats and stay too.
const CLICK_TEMPOS: [(f64, f64); 6] = [
    (70.0, 70.0),
    (90.0, 90.0),
    (120.0, 120.0),
    (128.0, 128.0),
    (140.0, 140.0),
    (174.0, 174.0),
];

fn frames(seconds: f64) -> u64 {
    (seconds * f64::from(RATE)).round() as u64
}

/// Detected BPM and confidence, or the analyzer's error.
fn analyse(signal: &Signal, snap_loops: bool, block: usize) -> Result<(f64, f32), String> {
    let mut analyzer = TempoAnalyzerFactory { snap_loops }.create();
    match drive(analyzer.as_mut(), &signal.props(), signal, block)? {
        Facet {
            value:
                FacetValue::Tempo(Tempo {
                    bpm,
                    basis: Basis::Signal,
                    ..
                }),
            confidence: Some(confidence),
        } => {
            assert!(
                (0.0..=1.0).contains(&confidence),
                "confidence {confidence} out of range"
            );
            Ok((f64::from(bpm), confidence))
        }
        other => panic!("expected a signal tempo with a confidence, got {other:?}"),
    }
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

fn assert_tempos(signal_of: impl Fn(f64) -> Signal) {
    for (bpm, snapped) in CLICK_TEMPOS {
        let signal = signal_of(bpm);
        for (snap_loops, want) in [(false, bpm), (true, snapped)] {
            let (found, _) = analyse(&signal, snap_loops, 4096)
                .unwrap_or_else(|e| panic!("{bpm} BPM, snap {snap_loops}: {e}"));
            assert!(
                (found - want).abs() <= 0.5,
                "{bpm} BPM, snap {snap_loops}: found {found}, want {want}"
            );
        }
    }
}

#[test]
fn factory_describes_a_mono_44k_tempo_analyzer() {
    let factory = TempoAnalyzerFactory::default();
    assert!(factory.snap_loops);
    let info = factory.info();
    assert_eq!(info.id, "tempo");
    assert_eq!(info.version, "1");
    assert_eq!(info.cost, Cost::Moderate);
    assert_eq!(info.produces, [FacetKind::Tempo]);
    let analyzer = factory.create();
    assert_eq!(analyzer.kind(), FacetKind::Tempo);
    assert_eq!(
        analyzer.input(),
        AudioSpec {
            rate: Some(RATE),
            channels: Channels::Mono
        }
    );
}

#[test]
fn click_tracks_read_within_half_a_bpm() {
    assert_tempos(|bpm| click_track(bpm, RATE, 1, frames(30.0)));
}

#[test]
fn click_tracks_in_noise_read_within_half_a_bpm() {
    // Uniform noise of ±0.25 under clicks peaking at 0.8.
    assert_tempos(|bpm| with_noise(&click_track(bpm, RATE, 1, frames(30.0)), 0.25));
}

#[test]
fn block_size_does_not_change_the_facet() {
    let signal = with_noise(&click_track(123.4, RATE, 1, frames(12.0)), 0.25);
    let facets: Vec<_> = [1, 333, 4096]
        .iter()
        .map(|&block| analyse(&signal, true, block))
        .collect();
    assert!(facets[0].is_ok(), "{:?}", facets[0]);
    assert!(
        facets.windows(2).all(|w| w[0] == w[1]),
        "block sizes 1, 333 and 4096 disagree: {facets:?}"
    );
}

#[test]
fn a_loop_of_whole_bars_snaps_to_its_exact_tempo() {
    // 16 beats at 125 BPM: 7.68 s.
    let signal = click_track(125.0, RATE, 1, 16 * 60 * u64::from(RATE) / 125);
    assert_eq!(analyse(&signal, true, 4096).unwrap().0, 125.0);
}

#[test]
fn a_stream_off_the_bar_grid_is_not_snapped() {
    // 20.3 s at 123.4 BPM is 41.75 beats, 4.4 % away from 40 and 5 % from 44.
    let signal = click_track(123.4, RATE, 1, frames(20.3));
    let (found, _) = analyse(&signal, true, 4096).unwrap();
    assert!((found - 123.4).abs() <= 0.5, "found {found}");
}

#[test]
fn a_stream_shorter_than_two_slow_beats_fails() {
    let signal = click_track(120.0, RATE, 1, frames(1.5));
    let error = analyse(&signal, true, 4096).unwrap_err();
    assert!(error.contains("too short"), "{error}");
}

#[test]
fn silence_fails() {
    assert!(analyse(&silence(RATE, 1, frames(10.0)), true, 4096).is_err());
}

#[test]
fn a_steady_tone_fails() {
    assert!(analyse(&sine(440.0, 0.5, RATE, 1, frames(10.0)), true, 4096).is_err());
}

#[test]
fn clicks_are_more_confident_than_noise() {
    let (_, clicks) = analyse(&click_track(120.0, RATE, 1, frames(30.0)), false, 4096).unwrap();
    if let Ok((_, hiss)) = analyse(&noise(3, 0.5, RATE, 1, frames(30.0)), false, 4096) {
        assert!(clicks > hiss, "clicks {clicks}, noise {hiss}");
    }
}

use sb_analyzer_tempo::TempoAnalyzerFactory;
use sb_core::signals::{Signal, click_track, drive, noise, silence, sine};
use sb_core::{
    AnalyzerFactory, AudioSpec, Basis, Channels, Cost, Facet, FacetKind, FacetValue, Tempo,
    TempoMap,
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

fn analyse_facet(signal: &Signal, snap_loops: bool, block: usize) -> Result<Facet, String> {
    let mut analyzer = TempoAnalyzerFactory { snap_loops }.create();
    drive(analyzer.as_mut(), &signal.props(), signal, block)
}

/// Detected BPM and confidence, or the analyzer's error.
fn analyse(signal: &Signal, snap_loops: bool, block: usize) -> Result<(f64, f32), String> {
    match analyse_facet(signal, snap_loops, block)? {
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
    assert_eq!(info.version, "5");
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
    let (_, hiss) = analyse(&noise(3, 0.5, RATE, 1, frames(30.0)), false, 4096).unwrap();
    assert!(clicks > hiss, "clicks {clicks}, noise {hiss}");
}

/// The tempo map of `signal` analysed as if its source ran at `source_rate`.
fn tempo_map(signal: &Signal, source_rate: u32) -> TempoMap {
    let mut props = signal.props();
    props.sample_rate = source_rate;
    let mut analyzer = TempoAnalyzerFactory { snap_loops: false }.create();
    match drive(analyzer.as_mut(), &props, signal, 4096) {
        Ok(Facet {
            value: FacetValue::Tempo(Tempo { map: Some(map), .. }),
            ..
        }) => (*map).clone(),
        other => panic!("expected a tempo map, got {other:?}"),
    }
}

/// 30 s of clicks at `first` BPM, then 30 s at `second`.
fn tempo_change(first: f64, second: f64) -> Signal {
    let mut signal = click_track(first, RATE, 1, frames(30.0));
    signal
        .samples
        .extend(click_track(second, RATE, 1, frames(30.0)).samples);
    signal
}

fn bpm_at(map: &TempoMap, seconds: f64, source_rate: u32) -> f32 {
    let frame = (seconds * f64::from(source_rate)).round() as u64;
    map.at(frame).unwrap().bpm
}

#[test]
fn a_steady_tempo_maps_within_two_percent_everywhere() {
    for bpm in [90.0, 128.0, 140.0] {
        let map = tempo_map(&click_track(bpm, RATE, 1, frames(30.0)), RATE);
        assert_eq!(map.spans[0].start, 0);
        assert!(map.spans.windows(2).all(|w| w[0].start < w[1].start));
        for span in &map.spans {
            let off = (f64::from(span.bpm) - bpm).abs() / bpm;
            assert!(off < 0.02, "{bpm} BPM: span {span:?} is {off:.3} off");
            assert!((0.0..=1.0).contains(&span.confidence), "{span:?}");
        }
    }
}

#[test]
fn a_tempo_change_shows_in_the_map_within_four_seconds() {
    for (first, second) in [(90.0, 140.0), (140.0, 90.0), (120.0, 128.0)] {
        let map = tempo_map(&tempo_change(first, second), RATE);
        for (seconds, want) in [(10.0, first), (26.0, first), (34.0, second), (50.0, second)] {
            let found = f64::from(bpm_at(&map, seconds, RATE));
            assert!(
                (found - want).abs() / want < 0.01,
                "{first}->{second} at {seconds} s: found {found}, want {want}"
            );
        }
    }
}

#[test]
fn map_spans_are_in_source_frames() {
    let signal = tempo_change(90.0, 140.0);
    let at_44k = tempo_map(&signal, RATE);
    let at_48k = tempo_map(&signal, 48_000);
    assert_eq!(at_44k.spans.len(), at_48k.spans.len());
    for seconds in [10.0, 26.0, 34.0, 50.0] {
        assert_eq!(
            bpm_at(&at_44k, seconds, RATE),
            bpm_at(&at_48k, seconds, 48_000)
        );
    }
}

#[test]
fn a_tempo_change_jumps_without_passing_through_tempos_never_played() {
    for (first, second) in [(90.0, 140.0), (140.0, 90.0), (120.0, 96.0)] {
        let map = tempo_map(&tempo_change(first, second), RATE);
        let near = |bpm: f32, want: f64| (f64::from(bpm) - want).abs() / want < 0.02;
        let between: Vec<f32> = map
            .spans
            .iter()
            .map(|s| s.bpm)
            .filter(|&bpm| !near(bpm, first) && !near(bpm, second))
            .collect();
        // The one window straddling the change may read in between.
        assert!(between.len() <= 1, "{first}->{second}: {between:?}");
    }
}

#[test]
fn a_mixed_tempo_file_in_noise_keeps_its_map_below_the_confidence_floor() {
    let mixed = with_noise(&tempo_change(90.0, 140.0), 0.5);
    let (_, confidence) = analyse(&mixed, false, 4096).unwrap();
    assert!(confidence < 0.1, "confidence {confidence}");
    let map = tempo_map(&mixed, RATE);
    for (seconds, want) in [(12.0, 90.0), (48.0, 140.0)] {
        let found = f64::from(bpm_at(&map, seconds, RATE));
        assert!(
            (found - want).abs() / want < 0.02,
            "at {seconds} s: {found}"
        );
    }
}

#[test]
fn noise_without_a_steady_section_returns_a_low_confidence_facet() {
    let signal = noise(9, 0.6, RATE, 1, frames(60.0));
    match analyse_facet(&signal, false, 4096).unwrap() {
        Facet {
            value:
                FacetValue::Tempo(Tempo {
                    bpm,
                    map: Some(map),
                    ..
                }),
            confidence: Some(confidence),
        } => {
            assert!(confidence < 0.1, "confidence {confidence}");
            assert!(bpm.is_finite() && bpm > 0.0, "bpm {bpm}");
            assert!(!map.spans.is_empty(), "completed estimate lost its map");
        }
        other => panic!("expected a low-confidence signal tempo and map, got {other:?}"),
    }
}

/// Clicks on the beat and, `offbeat` times as loud, halfway between.
fn eighths(beat: f64, offbeat: f32) -> Signal {
    let mut signal = click_track(beat, RATE, 1, frames(30.0));
    let shift = (30.0 * f64::from(RATE) / beat).round() as usize;
    let off = signal.samples.clone();
    for (i, s) in off.iter().enumerate().take(off.len() - shift) {
        signal.samples[i + shift] += offbeat * s;
    }
    signal
}

/// Beats of 32 and 30 detection samples: their eighths group into whole-sample periods in twos
/// and in threes, so the comb's preference for whole-sample lags favours neither grouping.
#[test]
fn eighths_that_group_in_twos_and_threes_read_at_the_duple_tempo() {
    for beat in [60.0 * 44_100.0 / 16_384.0, 60.0 * 44_100.0 / 15_360.0] {
        for offbeat in [1.0, 0.8] {
            let signal = eighths(beat, offbeat);
            let (found, _) = analyse(&signal, false, 4096).unwrap();
            assert!((found - beat).abs() / beat < 0.01, "{beat}: found {found}");
            for span in &tempo_map(&signal, RATE).spans {
                let off = (f64::from(span.bpm) - beat).abs() / beat;
                assert!(off < 0.02, "{beat}, offbeat {offbeat}: span {span:?}");
            }
        }
    }
}

/// The grid beats of `map` over the whole file, and the true click frames they must match.
fn assert_beats_on_clicks(map: &TempoMap, total: u64, clicks: &[u64]) {
    /// Spike-measured worst case was under 10 ms; allow 15 ms.
    const TOLERANCE: u64 = 660;
    assert!(
        map.spans.iter().all(|s| s.beat.is_some()),
        "a span lost its beat grid"
    );
    for span in &map.spans {
        let beat = span.beat.unwrap();
        assert!(beat.offset >= 0.0, "negative offset {beat:?}");
        assert!(
            f64::from(beat.offset) < span.period_frames(RATE),
            "offset {beat:?} outside the period"
        );
        assert!((0.0..=1.0).contains(&beat.confidence), "{beat:?}");
    }
    let beats = map.beats(0..total, RATE, 0.1);
    // The first and last windows read the file's edges less surely (ADR-0017), and a span's
    // period is refined coarsely, so an edge click's grid beat can fall just outside the file.
    // Interior clicks must all be matched, and the count can differ by at most one.
    assert!(
        beats.len() + 1 >= clicks.len() && beats.len() <= clicks.len() + 1,
        "beat count {} against {} clicks",
        beats.len(),
        clicks.len()
    );
    for &click in &clicks[1..clicks.len().saturating_sub(1)] {
        let nearest = beats
            .iter()
            .map(|b| (b.frame as i64 - click as i64).unsigned_abs())
            .min()
            .unwrap();
        assert!(
            nearest <= TOLERANCE,
            "click {click} unmatched (nearest {nearest} frames)"
        );
    }
}

#[test]
fn click_track_grids_land_on_the_clicks() {
    for bpm in [70.0, 120.0, 174.0] {
        let total = frames(30.0);
        let signal = click_track(bpm, RATE, 1, total);
        let beat = 60.0 * f64::from(RATE) / bpm;
        let clicks: Vec<u64> = (0..)
            .map(|k| (k as f64 * beat).round() as u64)
            .take_while(|&f| f < total)
            .collect();
        assert_beats_on_clicks(&tempo_map(&signal, RATE), total, &clicks);
    }
}

#[test]
fn a_shifted_click_track_recovers_its_first_beat() {
    let bpm = 120.0;
    let beat = 60.0 * f64::from(RATE) / bpm;
    let prefix = (0.37 * beat).round() as u64;
    let total = frames(30.0);
    let track = click_track(bpm, RATE, 1, total - prefix);
    let mut samples = vec![0.0; prefix as usize];
    samples.extend_from_slice(&track.samples);
    let signal = Signal {
        samples,
        sample_rate: RATE,
        channels: 1,
    };
    let clicks: Vec<u64> = (0..)
        .map(|k| prefix + (k as f64 * beat).round() as u64)
        .take_while(|&f| f < total)
        .collect();
    assert_beats_on_clicks(&tempo_map(&signal, RATE), total, &clicks);
}

#[test]
fn noise_has_no_confident_beat_grid() {
    let total = frames(30.0);
    let signal = noise(17, 0.5, RATE, 1, total);
    let map = tempo_map(&signal, RATE);
    assert!(
        map.beats(0..total, RATE, 0.1).is_empty(),
        "noise produced confident beat markers"
    );
}

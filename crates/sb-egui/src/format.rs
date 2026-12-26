//! Display strings derived from the view model.

use sb_core::{AudioProps, Basis, FolderTempo, HoldWidth, NowPlaying, Tempo, TempoReading};

/// `m:ss.mmm` for a frame count at `rate`.
pub(crate) fn time(frames: u64, rate: u32) -> String {
    if rate == 0 {
        return "-:--.---".into();
    }
    let ms = (u128::from(frames) * 1000 + u128::from(rate) / 2) / u128::from(rate);
    format!("{}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

/// `0:00.412 / 0:01.200`, or the position alone while the length is unknown.
pub(crate) fn position(np: &NowPlaying) -> String {
    let Some(rate) = sample_rate(np) else {
        return "-:--.---".into();
    };
    let pos = time(np.position.0, rate);
    match total_frames(np) {
        Some(total) => format!("{pos} / {}", time(total, rate)),
        None => pos,
    }
}

/// `44.1 kHz · 24 bit · stereo · WAV`.
pub(crate) fn properties(p: &AudioProps) -> String {
    let khz = f64::from(p.sample_rate) / 1000.0;
    let rate = if khz.fract() == 0.0 {
        format!("{khz:.0} kHz")
    } else {
        format!("{khz:.1} kHz")
    };
    let channels = match p.channels {
        1 => "mono".to_string(),
        2 => "stereo".to_string(),
        n => format!("{n} ch"),
    };
    let mut parts = vec![rate];
    parts.extend(p.bit_depth.map(|b| format!("{b} bit")));
    parts.push(channels);
    parts.push(p.codec.to_string());
    parts.join(" · ")
}

/// `hold 80 ms`, `hold 1/4 beat`, or `hold 1/4 beat · no tempo, 80 ms` (ADR-0025).
pub(crate) fn hold_width(width: HoldWidth) -> String {
    match width {
        HoldWidth::Millis(ms) => format!("hold {ms} ms"),
        HoldWidth::Beats { beats: n, fallback } => {
            let text = format!("hold {}", beats(n));
            match fallback {
                Some(ms) => format!("{text} · no tempo, {ms} ms"),
                None => text,
            }
        }
    }
}

/// `1/4 beat`, `1 beat`, `2 beats`, `0.75 beats`; whole multiples of 4 beats as bars of 4/4
/// (`1 bar`, `4 bars`).
fn beats(n: f32) -> String {
    let whole = |x: f32| (x - x.round()).abs() < 1e-4 && x.round() >= 1.0;
    if whole(n / 4.0) {
        let bars = (n / 4.0).round();
        format!("{bars} bar{}", if bars == 1.0 { "" } else { "s" })
    } else if n > 0.0 && n < 1.0 && whole(1.0 / n) {
        format!("1/{} beat", (1.0 / n).round())
    } else if (n - 1.0).abs() < 1e-4 {
        "1 beat".into()
    } else if whole(n) {
        format!("{} beats", n.round())
    } else {
        format!("{} beats", (n * 100.0).round() / 100.0)
    }
}

/// A detected tempo, of the file or of a span, below this confidence is not shown.
pub(crate) const MIN_CONFIDENCE: f32 = 0.1;
/// A live tempo within this share of the file's BPM is not shown.
const LIVE_MIN_DIFFERENCE: f32 = 0.02;

/// The properties line with the tempo at source frame `at` appended, or whichever of the two is
/// known.
pub(crate) fn details(np: &NowPlaying, at: u64) -> Option<String> {
    let parts: Vec<String> = np
        .properties
        .as_ref()
        .map(properties)
        .into_iter()
        .chain(tempo(&np.tempo, at))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `127.9 BPM · name 128`, `127.9 BPM`, or `128 BPM (name)`; the detected value gains
/// `· now 140.2` where the tempo at source frame `at` differs from it (ADR-0017). A detected
/// value below [`MIN_CONFIDENCE`] is replaced by the tempo at `at` alone (`now 140.2`), or
/// dropped where that is not confident either.
pub(crate) fn tempo(readings: &[TempoReading], at: u64) -> Option<String> {
    let reading = |basis| readings.iter().find(|r| r.tempo.basis == basis);
    let signal = reading(Basis::Signal).and_then(|r| {
        if r.confidence.is_some_and(|c| c < MIN_CONFIDENCE) {
            return live(&r.tempo, at).map(|now| format!("now {}", bpm(now)));
        }
        Some(
            match live(&r.tempo, at).filter(|&now| differs(now, r.tempo.bpm)) {
                Some(now) => format!("{} BPM · now {}", bpm(r.tempo.bpm), bpm(now)),
                None => format!("{} BPM", bpm(r.tempo.bpm)),
            },
        )
    });
    let name = reading(Basis::Name).map(|r| bpm(r.tempo.bpm));
    match (signal, name) {
        (Some(signal), Some(name)) => Some(format!("{signal} · name {name}")),
        (Some(signal), None) => Some(signal),
        (None, Some(name)) => Some(format!("{name} BPM (name)")),
        (None, None) => None,
    }
}

/// The source tempo being heard at source frame `at`: the confident Signal reading's
/// tempo-map span there (ADR-0017), else its global BPM, else the Name reading's BPM.
/// Multiplied by the playback rate, this is the recomputed BPM the rate fader shows
/// (ADR-0040).
pub(crate) fn source_bpm(readings: &[TempoReading], at: u64) -> Option<f32> {
    let reading = |basis| readings.iter().find(|r| r.tempo.basis == basis);
    match reading(Basis::Signal) {
        Some(r) if !r.confidence.is_some_and(|c| c < MIN_CONFIDENCE) => {
            Some(live(&r.tempo, at).unwrap_or(r.tempo.bpm))
        }
        _ => reading(Basis::Name).map(|r| r.tempo.bpm),
    }
}

/// One file's tempo for a static browser row, without a playhead-dependent map span.
pub(crate) fn file_tempo(reading: &TempoReading) -> Option<String> {
    match reading.tempo.basis {
        Basis::Signal if reading.confidence.is_some_and(|c| c < MIN_CONFIDENCE) => None,
        Basis::Signal => Some(format!("{} BPM", bpm(reading.tempo.bpm))),
        Basis::Name => Some(format!("{} BPM (name)", bpm(reading.tempo.bpm))),
    }
}

pub(crate) const PILL_INDEXING: &str = "indexing...";
pub(crate) const PILL_RANGE_SAMPLE: &str = "000.0-000.0 BPM";
pub(crate) const PILL_AVG_SAMPLE: &str = "avg 000.0";
pub(crate) const PILL_STDDEV_SAMPLE: &str = "σ 000.0";
pub(crate) const PILL_FILE_SAMPLE: &str = "000.0 BPM";
pub(crate) const PILL_FILE_NAME_SAMPLE: &str = "000.0 BPM (name)";

/// Folder statistics split into independently colored pills: range, average and stddev.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FolderPills {
    Indexing,
    Summary([String; 3]),
}

/// A direct-child folder aggregate, or the current index availability.
pub(crate) fn folder_tempo(tempo: &FolderTempo) -> FolderPills {
    match tempo {
        FolderTempo::Indexing => FolderPills::Indexing,
        FolderTempo::Summary {
            min,
            max,
            avg,
            stddev,
        } => FolderPills::Summary([
            format!("{}-{} BPM", bpm(*min), bpm(*max)),
            format!("avg {}", bpm(*avg)),
            format!("σ {}", bpm(*stddev)),
        ]),
    }
}

/// The map's tempo at `at` when it is confident.
fn live(tempo: &Tempo, at: u64) -> Option<f32> {
    let span = tempo.map.as_ref()?.at(at)?;
    (span.confidence >= MIN_CONFIDENCE).then_some(span.bpm)
}

fn differs(now: f32, file: f32) -> bool {
    (now - file).abs() > LIVE_MIN_DIFFERENCE * file
}

/// Rounded to 0.1 with a trailing `.0` dropped.
fn bpm(bpm: f32) -> String {
    let text = format!("{bpm:.1}");
    match text.strip_suffix(".0") {
        Some(whole) => whole.to_string(),
        None => text,
    }
}

/// The file length, preferring the player's figure over the analysed one.
pub(crate) fn total_frames(np: &NowPlaying) -> Option<u64> {
    np.frames
        .or(np.properties.as_ref().and_then(|p| p.frames))
        .or(np.peaks.as_ref().map(|p| p.frames))
}

pub(crate) fn sample_rate(np: &NowPlaying) -> Option<u32> {
    np.sample_rate
        .or(np.properties.as_ref().map(|p| p.sample_rate))
}

/// Shortens a shelf name for a tree-row badge.
pub(crate) fn abbreviate(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_string();
    }
    let mut short: String = name.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_widths_read_as_milliseconds_or_note_fractions() {
        assert_eq!(hold_width(HoldWidth::Millis(80)), "hold 80 ms");
        let b = |beats, fallback| hold_width(HoldWidth::Beats { beats, fallback });
        assert_eq!(b(0.25, None), "hold 1/4 beat");
        assert_eq!(b(1.0, None), "hold 1 beat");
        assert_eq!(b(2.0, None), "hold 2 beats");
        assert_eq!(b(0.75, None), "hold 0.75 beats");
        assert_eq!(b(4.0, None), "hold 1 bar");
        assert_eq!(b(16.0, None), "hold 4 bars");
        assert_eq!(b(6.0, None), "hold 6 beats");
        assert_eq!(b(0.5, Some(80)), "hold 1/2 beat · no tempo, 80 ms");
    }
    use sb_core::{Codec, Frame, PlayState, TempoMap, TempoSpan};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn now_playing(position: u64, frames: Option<u64>, rate: Option<u32>) -> NowPlaying {
        NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Playing,
            position: Frame(position),
            rate: 1.0,
            frames,
            sample_rate: rate,
            properties: None,
            peaks: None,
            tempo: Vec::new(),
            pcm: None,
            hold: None,
            loop_region: None,
            scrubbing: false,
        }
    }

    fn reading(bpm: f32, basis: Basis) -> TempoReading {
        TempoReading {
            tempo: Tempo {
                bpm,
                basis,
                map: None,
            },
            confidence: None,
        }
    }

    #[test]
    fn bpm_rounds_to_a_tenth_and_drops_a_whole_tenth() {
        assert_eq!(bpm(127.94), "127.9");
        assert_eq!(bpm(127.96), "128");
        assert_eq!(bpm(128.0), "128");
        assert_eq!(bpm(90.5), "90.5");
    }

    #[test]
    fn tempo_labels_the_name_reading() {
        let signal = reading(127.91, Basis::Signal);
        let name = reading(128.0, Basis::Name);
        assert_eq!(
            tempo(&[signal.clone(), name.clone()], 0).unwrap(),
            "127.9 BPM · name 128"
        );
        assert_eq!(tempo(&[signal], 0).unwrap(), "127.9 BPM");
        assert_eq!(tempo(&[name], 0).unwrap(), "128 BPM (name)");
        assert_eq!(tempo(&[], 0), None);
    }

    fn mapped(bpm: f32, spans: &[(u64, f32, f32)]) -> TempoReading {
        let mut r = reading(bpm, Basis::Signal);
        r.tempo.map = Some(Arc::new(TempoMap {
            spans: spans
                .iter()
                .map(|&(start, bpm, confidence)| TempoSpan {
                    start,
                    bpm,
                    confidence,
                    beat: None,
                })
                .collect(),
        }));
        r
    }

    #[test]
    fn tempo_shows_the_live_value_only_where_it_differs() {
        let signal = mapped(
            120.0,
            &[(0, 120.4, 0.5), (1_000, 140.2, 0.5), (2_000, 90.0, 0.05)],
        );
        let name = reading(120.0, Basis::Name);
        let at = |frame| tempo(&[signal.clone(), name.clone()], frame).unwrap();
        // Within 2 %.
        assert_eq!(at(500), "120 BPM · name 120");
        assert_eq!(at(1_500), "120 BPM · now 140.2 · name 120");
        // Below the confidence floor.
        assert_eq!(at(2_500), "120 BPM · name 120");
        assert_eq!(tempo(&[signal], 1_000).unwrap(), "120 BPM · now 140.2");
    }

    #[test]
    fn an_unconfident_file_tempo_shows_only_the_live_value() {
        let mut signal = mapped(120.0, &[(0, 120.4, 0.5), (1_000, 90.0, 0.05)]);
        signal.confidence = Some(0.05);
        let name = reading(128.0, Basis::Name);
        let at = |readings: &[TempoReading], frame| tempo(readings, frame);
        assert_eq!(at(&[signal.clone()], 0).unwrap(), "now 120.4");
        assert_eq!(
            at(&[signal.clone(), name.clone()], 0).unwrap(),
            "now 120.4 · name 128"
        );
        assert_eq!(
            at(&[signal.clone(), name.clone()], 1_000).unwrap(),
            "128 BPM (name)"
        );
        assert_eq!(at(&[signal], 1_000), None);
    }

    #[test]
    fn folder_tempo_formats_indexing_and_three_compact_pills() {
        assert_eq!(folder_tempo(&FolderTempo::Indexing), FolderPills::Indexing);
        assert_eq!(
            folder_tempo(&FolderTempo::Summary {
                min: 120.0,
                max: 140.0,
                avg: 130.0,
                stddev: 10.0,
            }),
            FolderPills::Summary(["120-140 BPM".into(), "avg 130".into(), "σ 10".into(),])
        );
    }

    #[test]
    fn details_appends_tempo_to_the_properties() {
        let mut np = now_playing(0, None, None);
        assert_eq!(details(&np, 0), None);
        np.tempo = vec![reading(120.0, Basis::Signal)];
        assert_eq!(details(&np, 0).unwrap(), "120 BPM");
        np.properties = Some(AudioProps {
            sample_rate: 48_000,
            channels: 1,
            bit_depth: None,
            frames: None,
            codec: Codec::Opus,
        });
        assert_eq!(details(&np, 0).unwrap(), "48 kHz · mono · Opus · 120 BPM");
    }

    #[test]
    fn time_rounds_to_milliseconds() {
        assert_eq!(time(0, 44_100), "0:00.000");
        assert_eq!(time(52_920, 44_100), "0:01.200");
        assert_eq!(time(44_100 * 61 + 22, 44_100), "1:01.000");
        assert_eq!(time(44_100 * 61 + 23, 44_100), "1:01.001");
        assert_eq!(time(10, 0), "-:--.---");
    }

    #[test]
    fn position_shows_total_when_known() {
        assert_eq!(
            position(&now_playing(18_169, Some(52_920), Some(44_100))),
            "0:00.412 / 0:01.200"
        );
        assert_eq!(position(&now_playing(0, None, Some(48_000))), "0:00.000");
        assert_eq!(position(&now_playing(0, None, None)), "-:--.---");
    }

    #[test]
    fn properties_line() {
        let props = AudioProps {
            sample_rate: 44_100,
            channels: 2,
            bit_depth: Some(24),
            frames: None,
            codec: Codec::Wav,
        };
        assert_eq!(properties(&props), "44.1 kHz · 24 bit · stereo · WAV");
        let lossy = AudioProps {
            sample_rate: 48_000,
            channels: 1,
            bit_depth: None,
            codec: Codec::Opus,
            ..props
        };
        assert_eq!(properties(&lossy), "48 kHz · mono · Opus");
    }

    #[test]
    fn abbreviate_keeps_short_names() {
        assert_eq!(abbreviate("one shots", 12), "one shots");
        assert_eq!(abbreviate("drum loops extended", 8), "drum lo…");
    }
}

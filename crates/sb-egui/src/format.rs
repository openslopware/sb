//! Display strings derived from the view model.

use sb_core::{AudioProps, Basis, NowPlaying, TempoReading};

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

/// The properties line with the tempo appended, or whichever of the two is known.
pub(crate) fn details(np: &NowPlaying) -> Option<String> {
    let parts: Vec<String> = np
        .properties
        .as_ref()
        .map(properties)
        .into_iter()
        .chain(tempo(&np.tempo))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `127.9 BPM · name 128`, `127.9 BPM`, or `128 BPM (name)`.
pub(crate) fn tempo(readings: &[TempoReading]) -> Option<String> {
    let bpm_of = |basis| {
        readings
            .iter()
            .find(|r| r.tempo.basis == basis)
            .map(|r| bpm(r.tempo.bpm))
    };
    match (bpm_of(Basis::Signal), bpm_of(Basis::Name)) {
        (Some(signal), Some(name)) => Some(format!("{signal} BPM · name {name}")),
        (Some(signal), None) => Some(format!("{signal} BPM")),
        (None, Some(name)) => Some(format!("{name} BPM (name)")),
        (None, None) => None,
    }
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

/// Playhead position as a fraction of the file, `None` while the length is unknown.
pub(crate) fn progress(np: &NowPlaying) -> Option<f32> {
    let total = total_frames(np).filter(|&t| t > 0)?;
    Some((np.position.0 as f64 / total as f64).clamp(0.0, 1.0) as f32)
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
    use sb_core::{Codec, Frame, PlayState, Tempo};
    use std::path::PathBuf;

    fn now_playing(position: u64, frames: Option<u64>, rate: Option<u32>) -> NowPlaying {
        NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Playing,
            position: Frame(position),
            frames,
            sample_rate: rate,
            properties: None,
            peaks: None,
            tempo: Vec::new(),
        }
    }

    fn reading(bpm: f32, basis: Basis) -> TempoReading {
        TempoReading {
            tempo: Tempo { bpm, basis },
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
        assert_eq!(tempo(&[signal, name]).unwrap(), "127.9 BPM · name 128");
        assert_eq!(tempo(&[signal]).unwrap(), "127.9 BPM");
        assert_eq!(tempo(&[name]).unwrap(), "128 BPM (name)");
        assert_eq!(tempo(&[]), None);
    }

    #[test]
    fn details_appends_tempo_to_the_properties() {
        let mut np = now_playing(0, None, None);
        assert_eq!(details(&np), None);
        np.tempo = vec![reading(120.0, Basis::Signal)];
        assert_eq!(details(&np).unwrap(), "120 BPM");
        np.properties = Some(AudioProps {
            sample_rate: 48_000,
            channels: 1,
            bit_depth: None,
            frames: None,
            codec: Codec::Opus,
        });
        assert_eq!(details(&np).unwrap(), "48 kHz · mono · Opus · 120 BPM");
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
    fn progress_needs_a_length() {
        assert_eq!(
            progress(&now_playing(25, Some(100), Some(44_100))),
            Some(0.25)
        );
        assert_eq!(progress(&now_playing(25, None, Some(44_100))), None);
        assert_eq!(progress(&now_playing(200, Some(100), None)), Some(1.0));
    }

    #[test]
    fn abbreviate_keeps_short_names() {
        assert_eq!(abbreviate("one shots", 12), "one shots");
        assert_eq!(abbreviate("drum loops extended", 8), "drum lo…");
    }
}

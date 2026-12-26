//! User settings (spec §8) and the seek-step value type (spec §5).

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Persisted settings. Deserialisation ignores unknown keys and defaults missing ones, so older
/// and newer config files both load. The TOML key for `looping` is `loop`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None` = the platform default (`$XDG_MUSIC_DIR/samplebrowser-export`), resolved by the
    /// composition root, not by the core.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_root: Option<PathBuf>,
    pub seek_small: SeekStep,
    pub seek_large: SeekStep,
    /// Multiplier for touchpad scrolling over the waveform; 1.0 = one waveform width per file.
    pub scroll_sensitivity: f32,
    pub invert_scroll: bool,
    pub autoplay: bool,
    #[serde(rename = "loop")]
    pub looping: bool,
    pub play_next: bool,
    /// Grid mode (ADR-0034 amendment): extrapolate beat grids into spans below the confidence
    /// floor, for tracks whose overall tempo confidence reaches the floor.
    pub grid_mode: bool,
    /// Offbeat (ADR-0034 amendment): shift every beat grid by half a beat, for tracks whose
    /// detected grid lands on the offbeat (ska, dub).
    pub offbeat: bool,
    pub audition_debounce_ms: u64,
    /// Audition the file under the restored cursor on start.
    pub audition_restored: bool,
    /// Hold-to-loop scrubbing (ADR-0025): the unit of the loop width.
    pub scrub_loop_unit: LoopUnit,
    pub scrub_loop_ms: u32,
    /// In beats of the tempo under the pointer; 0.25 is a sixteenth note.
    pub scrub_loop_beats: f32,
    /// Capped at half the loop width.
    pub scrub_crossfade_ms: u32,
    /// Vinyl scrubbing (ADR-0023): how closely playback follows the hand.
    pub rubber_smoothing_ms: u32,
    /// Times normal speed, either way.
    pub rubber_max_speed: f32,
    /// How long playback takes to spin back up to normal speed after letting go.
    pub rubber_spinup_ms: u32,
    /// How much audio playback may be from the playhead before it jumps there (ADR-0024). Use
    /// [`Settings::max_audio_lag`], which applies the minimum.
    pub max_audio_lag_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_root: Option<PathBuf>,
}

impl Settings {
    pub fn audition_debounce(&self) -> Duration {
        Duration::from_millis(self.audition_debounce_ms)
    }

    pub fn max_audio_lag(&self) -> Duration {
        Duration::from_millis(u64::from(self.max_audio_lag_ms.max(MIN_AUDIO_LAG_MS)))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            export_root: None,
            seek_small: SeekStep::percent(2.0).expect("valid default"),
            seek_large: SeekStep::percent(10.0).expect("valid default"),
            scroll_sensitivity: 1.0,
            invert_scroll: false,
            autoplay: true,
            looping: false,
            play_next: false,
            grid_mode: false,
            offbeat: false,
            audition_debounce_ms: 80,
            audition_restored: false,
            scrub_loop_unit: LoopUnit::Ms,
            scrub_loop_ms: DEFAULT_SCRUB_LOOP_MS,
            scrub_loop_beats: 0.25,
            scrub_crossfade_ms: 20,
            rubber_smoothing_ms: 20,
            rubber_max_speed: 4.0,
            rubber_spinup_ms: 300,
            max_audio_lag_ms: 300,
            last_root: None,
        }
    }
}

pub const DEFAULT_SCRUB_LOOP_MS: u32 = 80;

/// The output delay at a grab counts as lag; a lower limit could make every grab jump.
const MIN_AUDIO_LAG_MS: u32 = 100;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopUnit {
    Ms,
    Beats,
}

/// A keyboard seek step: a percentage of the file or a number of seconds.
///
/// Written as `"2%"` or `"0.25s"`, which is also its serde form. Percentages lie in `(0, 100]`,
/// seconds are positive and finite; anything else fails to parse.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SeekStep {
    unit: StepUnit,
    value: f64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum StepUnit {
    Percent,
    Seconds,
}

/// Steps never resolve to less than this, so a tiny percentage of a short file still moves.
const MIN_STEP_SECONDS: f64 = 0.020;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "invalid seek step {input:?}: expected a percentage in (0, 100] like \"2%\" or positive seconds like \"0.25s\""
)]
pub struct SeekStepError {
    input: String,
}

impl SeekStep {
    pub fn percent(value: f64) -> Result<Self, SeekStepError> {
        if value.is_finite() && value > 0.0 && value <= 100.0 {
            Ok(Self {
                unit: StepUnit::Percent,
                value,
            })
        } else {
            Err(SeekStepError {
                input: format!("{value}%"),
            })
        }
    }

    pub fn seconds(value: f64) -> Result<Self, SeekStepError> {
        if value.is_finite() && value > 0.0 {
            Ok(Self {
                unit: StepUnit::Seconds,
                value,
            })
        } else {
            Err(SeekStepError {
                input: format!("{value}s"),
            })
        }
    }

    /// The step length in frames for a file of `frames` frames at `sample_rate`.
    ///
    /// Rounds to the nearest frame, applies a floor of 20 ms worth of frames, then clamps to
    /// `frames` (a step never exceeds the file).
    pub fn resolve(self, frames: u64, sample_rate: u32) -> u64 {
        let raw = match self.unit {
            StepUnit::Percent => self.value / 100.0 * frames as f64,
            StepUnit::Seconds => self.value * f64::from(sample_rate),
        };
        let floor = (MIN_STEP_SECONDS * f64::from(sample_rate)).round() as u64;
        (raw.round() as u64).max(floor).min(frames)
    }
}

impl fmt::Display for SeekStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.unit {
            StepUnit::Percent => write!(f, "{}%", self.value),
            StepUnit::Seconds => write!(f, "{}s", self.value),
        }
    }
}

impl FromStr for SeekStep {
    type Err = SeekStepError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || SeekStepError {
            input: s.to_owned(),
        };
        let t = s.trim();
        let (number, unit) = if let Some(n) = t.strip_suffix('%') {
            (n, StepUnit::Percent)
        } else if let Some(n) = t.strip_suffix('s') {
            (n, StepUnit::Seconds)
        } else {
            return Err(err());
        };
        let value: f64 = number.trim().parse().map_err(|_| err())?;
        match unit {
            StepUnit::Percent => SeekStep::percent(value),
            StepUnit::Seconds => SeekStep::seconds(value),
        }
        .map_err(|_| err())
    }
}

impl TryFrom<String> for SeekStep {
    type Error = SeekStepError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<SeekStep> for String {
    fn from(step: SeekStep) -> Self {
        step.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(s: &str) -> SeekStep {
        s.parse()
            .unwrap_or_else(|e| panic!("{s} should parse: {e}"))
    }

    #[test]
    fn parses_percent_and_seconds_and_prints_them_back() {
        for text in ["2%", "10%", "100%", "0.25s", "3s"] {
            assert_eq!(step(text).to_string(), text);
        }
        assert_eq!(step(" 2 % "), step("2%"), "whitespace is tolerated");
    }

    #[test]
    fn rejects_malformed_or_out_of_range_steps() {
        for text in [
            "", "2", "%", "s", "abc%", "0%", "-1%", "101%", "0s", "-0.5s", "NaNs", "infs",
        ] {
            assert!(
                text.parse::<SeekStep>().is_err(),
                "{text:?} must be rejected"
            );
        }
    }

    #[test]
    fn resolve_converts_to_frames_rounding_to_nearest() {
        assert_eq!(step("2%").resolve(1_000_000, 44_100), 20_000);
        assert_eq!(
            step("10%").resolve(44_105, 44_100),
            4_411,
            "4410.5 rounds up"
        );
        assert_eq!(step("0.25s").resolve(1_000_000, 48_000), 12_000);
        assert_eq!(
            step("0.00001s").resolve(1_000_000, 100_000),
            2_000,
            "floor applies"
        );
    }

    #[test]
    fn resolve_applies_a_20ms_floor() {
        assert_eq!(
            step("2%").resolve(10_000, 44_100),
            882,
            "2% of 10000 frames is 200, below 20 ms (882 frames)"
        );
        assert_eq!(step("0.001s").resolve(1_000_000, 48_000), 960);
    }

    #[test]
    fn resolve_never_exceeds_the_file() {
        assert_eq!(step("5s").resolve(1_000, 44_100), 1_000);
        assert_eq!(
            step("2%").resolve(100, 44_100),
            100,
            "floor is clamped to the file"
        );
        assert_eq!(step("2%").resolve(0, 44_100), 0);
    }

    #[test]
    fn defaults_match_the_spec() {
        let s = Settings::default();
        assert_eq!(s.seek_small, step("2%"));
        assert_eq!(s.seek_large, step("10%"));
        assert_eq!(s.scroll_sensitivity, 1.0);
        assert!(!s.invert_scroll);
        assert!(s.autoplay);
        assert!(!s.looping);
        assert!(!s.play_next);
        assert!(!s.grid_mode);
        assert!(!s.offbeat);
        assert_eq!(s.audition_debounce(), Duration::from_millis(80));
        assert!(!s.audition_restored);
        assert_eq!(s.export_root, None);
        assert_eq!(s.last_root, None);
    }

    #[test]
    fn the_audio_lag_has_a_minimum() {
        let lag = |ms| {
            Settings {
                max_audio_lag_ms: ms,
                ..Settings::default()
            }
            .max_audio_lag()
        };
        assert_eq!(
            Settings::default().max_audio_lag(),
            Duration::from_millis(300)
        );
        assert_eq!(lag(150), Duration::from_millis(150));
        assert_eq!(lag(0), Duration::from_millis(100));
    }

    #[test]
    fn toml_roundtrip_preserves_every_field() {
        let s = Settings {
            export_root: Some("/exports".into()),
            seek_small: step("0.25s"),
            seek_large: step("15%"),
            scroll_sensitivity: 1.5,
            invert_scroll: true,
            autoplay: false,
            looping: true,
            play_next: true,
            grid_mode: true,
            offbeat: true,
            audition_debounce_ms: 120,
            audition_restored: true,
            scrub_loop_unit: LoopUnit::Beats,
            scrub_loop_ms: 120,
            scrub_loop_beats: 0.5,
            scrub_crossfade_ms: 10,
            rubber_smoothing_ms: 30,
            rubber_max_speed: 2.0,
            rubber_spinup_ms: 500,
            max_audio_lag_ms: 200,
            last_root: Some("/samples".into()),
        };
        let text = toml::to_string(&s).unwrap();
        assert!(
            text.contains("seek_small = \"0.25s\""),
            "string form:\n{text}"
        );
        assert!(text.contains("loop = true"), "loop key:\n{text}");
        assert!(
            text.contains("audition_restored = true"),
            "audition_restored key:\n{text}"
        );
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn toml_ignores_unknown_keys_and_defaults_missing_ones() {
        let s: Settings =
            toml::from_str("seek_small = \"1%\"\nfuture_option = 3\n\n[future_table]\nx = 1\n")
                .unwrap();
        assert_eq!(
            s,
            Settings {
                seek_small: step("1%"),
                ..Settings::default()
            }
        );
        assert_eq!(toml::from_str::<Settings>("").unwrap(), Settings::default());
    }

    #[test]
    fn toml_with_an_invalid_value_fails() {
        assert!(toml::from_str::<Settings>("seek_small = \"fast\"").is_err());
    }
}

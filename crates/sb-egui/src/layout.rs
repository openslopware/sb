use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

/// Pane sizes the user set by dragging; the config file's `[layout]` table.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    /// Logical pixels, including the transport row above the waveform.
    pub waveform_pane_height: f32,
}

impl Layout {
    pub const WAVEFORM_PANE_HEIGHTS: RangeInclusive<f32> = 80.0..=640.0;

    /// Pulls a hand-edited height back into range; NaN becomes the default.
    pub fn clamped(self) -> Self {
        let h = self.waveform_pane_height;
        let range = Self::WAVEFORM_PANE_HEIGHTS;
        Self {
            waveform_pane_height: if h.is_nan() {
                Self::default().waveform_pane_height
            } else {
                h.clamp(*range.start(), *range.end())
            },
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            waveform_pane_height: 120.0,
        }
    }
}

/// The waveform zoom, one value for every file; the state file's `[waveform]` table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waveform {
    /// Seconds across the waveform width; `None` shows each whole file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom_seconds: Option<f64>,
}

impl Waveform {
    /// Drops a zoom that is not a positive, finite number of seconds.
    pub fn clamped(self) -> Self {
        Self {
            zoom_seconds: self.zoom_seconds.filter(|s| s.is_finite() && *s > 0.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(toml: &str) -> Waveform {
        toml::from_str::<Waveform>(toml).unwrap().clamped()
    }

    #[test]
    fn a_zoom_that_is_not_a_positive_finite_number_of_seconds_is_whole() {
        assert_eq!(parsed("zoom_seconds = 1.5").zoom_seconds, Some(1.5));
        assert_eq!(parsed("").zoom_seconds, None);
        for bad in ["0.0", "-2.0", "nan", "inf", "-inf"] {
            assert_eq!(
                parsed(&format!("zoom_seconds = {bad}")).zoom_seconds,
                None,
                "{bad}"
            );
        }
    }

    #[test]
    fn a_whole_file_zoom_writes_nothing() {
        assert_eq!(toml::to_string(&Waveform::default()).unwrap(), "");
    }
}

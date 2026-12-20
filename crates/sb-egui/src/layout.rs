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

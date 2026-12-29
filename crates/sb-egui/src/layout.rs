use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

/// Pane sizes the user set by dragging; the state store's `[layout]` slice (ADR-0036).
///
/// ADR-0047 reshaped the slice: the files/player split drag now sets the file browser's
/// height, replacing the old player-height field whose persisted values are ignored (a
/// one-time pane-size reset, the ADR-0036 no-migration precedent), and the tempo column's
/// width is added.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    /// Logical pixels of the file browser's top panel, search input included (ADR-0047).
    pub files_height: f32,
    /// Logical pixels of the tempo column inside the player region (ADR-0047).
    pub tempo_width: f32,
    /// Logical pixels of the whole-file strip under the waveform. A shorter pane shows it
    /// shorter, down to [`Layout::MINIMAP_HEIGHTS`]' start.
    pub minimap_height: f32,
    /// The pre-ADR-0047 player height. State files saved before ADR-0047 still carry the
    /// key; the value is ignored and the next save drops it, so the field is never set:
    /// [`Layout::clamped`] clears it on load and every construction leaves it `None`.
    /// Kept (rather than dropped) so `deny_unknown_fields` still parses old tables
    /// cleanly instead of failing the whole slice load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waveform_pane_height: Option<f32>,
}

impl Layout {
    /// The file browser's minimum height: at least the search input, the root line and a
    /// few rows (ADR-0047). The upper bound is dynamic per frame in the frontend — the
    /// window height minus the status bar minus [`Layout::PLAYER_MIN_HEIGHT`] — so the
    /// player region keeps its fixed minimum and the browser fills the rest.
    pub const FILES_MIN_HEIGHT: f32 = 120.0;
    /// Absolute sanity bound for hand-edited `files_height` values at load time. The real
    /// upper bound is the dynamic per-frame range in the frontend (window minus status bar
    /// minus [`Layout::PLAYER_MIN_HEIGHT`]), which re-clamps and re-saves every frame.
    pub const FILES_HEIGHT_SANITY_MAX: f32 = 10_000.0;
    /// The player region's fixed minimum height (ADR-0047 amendment): the transport, the
    /// tempo graphs and the pitch fader never shrink below this when the window allows —
    /// the file browser fills the rest instead of taking a proportional share. In
    /// degenerate windows (available height minus this below [`Layout::FILES_MIN_HEIGHT`])
    /// the range collapses to the browser minimum and the player gets what remains.
    pub const PLAYER_MIN_HEIGHT: f32 = 500.0;
    /// The tempo column's width range: narrow enough to leave the waveform room, wide
    /// enough for the live sources' capture wave and BPM plot — the pre-ADR-0047 dialog's
    /// 540 pt content width plus margins. The default fits the three-segment source
    /// selector on one line.
    pub const TEMPO_WIDTHS: RangeInclusive<f32> = 240.0..=560.0;
    pub const MINIMAP_HEIGHTS: RangeInclusive<f32> = 28.0..=320.0;

    /// Pulls hand-edited sizes back into range; NaN becomes the default. The files height
    /// keeps only its minimum and an absolute sanity bound here — the dynamic upper bound
    /// (window minus status bar minus [`Layout::PLAYER_MIN_HEIGHT`]) is applied in the
    /// frontend every frame, which re-clamps and re-saves on window resizes. Also drops
    /// the ignored pre-ADR-0047 player height, so the next save omits its key.
    pub fn clamped(self) -> Self {
        let clamp = |h: f32, range: RangeInclusive<f32>, default: f32| {
            if h.is_nan() {
                default
            } else {
                h.clamp(*range.start(), *range.end())
            }
        };
        let default = Self::default();
        Self {
            files_height: clamp(
                self.files_height,
                Self::FILES_MIN_HEIGHT..=Self::FILES_HEIGHT_SANITY_MAX,
                default.files_height,
            ),
            tempo_width: clamp(self.tempo_width, Self::TEMPO_WIDTHS, default.tempo_width),
            minimap_height: clamp(
                self.minimap_height,
                Self::MINIMAP_HEIGHTS,
                default.minimap_height,
            ),
            waveform_pane_height: None,
        }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            files_height: 280.0,
            tempo_width: 360.0,
            minimap_height: *Self::MINIMAP_HEIGHTS.start(),
            waveform_pane_height: None,
        }
    }
}

/// The waveform zoom and mode, one value for every file; the state store's `[waveform]` slice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Waveform {
    /// Seconds across the waveform width; `None` shows each whole file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom_seconds: Option<f64>,
    #[serde(skip_serializing_if = "WaveMode::is_waveform")]
    pub mode: WaveMode,
}

/// What the zoomable view draws (ADR-0021); the minimap is the same in both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaveMode {
    #[default]
    Waveform,
    Spectrogram,
}

impl WaveMode {
    fn is_waveform(&self) -> bool {
        *self == Self::Waveform
    }

    pub(crate) fn toggled(self) -> Self {
        match self {
            Self::Waveform => Self::Spectrogram,
            Self::Spectrogram => Self::Waveform,
        }
    }
}

impl Waveform {
    /// Drops a zoom that is not a positive, finite number of seconds.
    pub fn clamped(self) -> Self {
        Self {
            zoom_seconds: self.zoom_seconds.filter(|s| s.is_finite() && *s > 0.0),
            mode: self.mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(toml: &str) -> Waveform {
        toml::from_str::<Waveform>(toml).unwrap().clamped()
    }

    fn layout(toml: &str) -> Layout {
        toml::from_str::<Layout>(toml).unwrap().clamped()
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
    fn the_mode_reads_and_writes_in_lowercase_and_defaults_to_waveform() {
        assert_eq!(parsed("").mode, WaveMode::Waveform);
        assert_eq!(parsed("mode = \"spectrogram\"").mode, WaveMode::Spectrogram);
        let saved = Waveform {
            zoom_seconds: None,
            mode: WaveMode::Spectrogram,
        };
        assert_eq!(
            toml::to_string(&saved).unwrap().trim(),
            "mode = \"spectrogram\""
        );
    }

    #[test]
    fn a_hand_edited_minimap_height_is_pulled_into_range() {
        let minimap = |toml: &str| layout(toml).minimap_height;
        assert_eq!(minimap(""), 28.0, "missing");
        assert_eq!(minimap("minimap_height = 64.0"), 64.0);
        assert_eq!(minimap("minimap_height = 2.0"), 28.0);
        assert_eq!(minimap("minimap_height = 9000.0"), 320.0);
        assert_eq!(minimap("minimap_height = nan"), 28.0);
    }

    #[test]
    fn hand_edited_pane_sizes_are_pulled_into_range() {
        assert_eq!(layout("").files_height, 280.0, "missing");
        assert_eq!(layout("files_height = 200.0").files_height, 200.0);
        assert_eq!(
            layout("files_height = 2.0").files_height,
            Layout::FILES_MIN_HEIGHT,
            "the 120 minimum still applies at load"
        );
        assert_eq!(
            layout("files_height = 9000.0").files_height,
            9000.0,
            "no absolute cap at load: the dynamic per-frame max applies in the frontend"
        );
        assert_eq!(
            layout("files_height = 1e9").files_height,
            Layout::FILES_HEIGHT_SANITY_MAX,
            "the documented sanity bound catches absurd hand edits"
        );
        assert_eq!(layout("files_height = nan").files_height, 280.0);
        assert_eq!(layout("").tempo_width, 360.0, "missing");
        assert_eq!(layout("tempo_width = 300.0").tempo_width, 300.0);
        assert_eq!(layout("tempo_width = 2.0").tempo_width, 240.0);
        assert_eq!(layout("tempo_width = 9000.0").tempo_width, 560.0);
        assert_eq!(layout("tempo_width = nan").tempo_width, 360.0);
    }

    #[test]
    fn an_old_player_height_table_loads_with_the_value_ignored() {
        // A state file saved before ADR-0047 carried the player height; the slice must
        // still parse (a payload error must not quarantine the file) and the value is
        // ignored — a one-time pane-size reset, the ADR-0036 precedent.
        let old = "waveform_pane_height = 300.0\nminimap_height = 64.0\n";
        let loaded = toml::from_str::<Layout>(old).expect("the old table still parses");
        assert_eq!(loaded.waveform_pane_height, Some(300.0));
        assert_eq!(loaded.minimap_height, 64.0);
        let clamped = loaded.clamped();
        assert_eq!(clamped.waveform_pane_height, None, "the value is dropped");
        assert_eq!(
            clamped.files_height, 280.0,
            "the files height starts from the default placeholder, which the frontend \\
             replaces on its first frame so the player starts at its fixed minimum"
        );
        assert_eq!(clamped.minimap_height, 64.0, "the other slices survive");
        assert!(
            !toml::to_string(&clamped)
                .unwrap()
                .contains("waveform_pane_height"),
            "the next save drops the key"
        );
    }

    #[test]
    fn a_saved_layout_never_writes_the_old_player_height_key() {
        let saved = toml::to_string(&Layout::default()).unwrap();
        assert!(!saved.contains("waveform_pane_height"), "{saved}");
        let round_tripped: Layout = toml::from_str::<Layout>(&saved).unwrap().clamped();
        assert_eq!(round_tripped, Layout::default());
    }

    #[test]
    fn a_whole_file_zoom_in_waveform_mode_writes_nothing() {
        assert_eq!(toml::to_string(&Waveform::default()).unwrap(), "");
    }
}

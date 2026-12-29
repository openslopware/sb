use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

/// Pane sizes the user set by dragging; the state store's `[layout]` slice (ADR-0036).
///
/// ADR-0047 reshaped the slice, and its amendment reshaped it again: the files/player
/// split drag now sets the PLAYER region's height — the player is the main element and
/// keeps its size across window resizes while the file browser fills whatever is left —
/// replacing the browser-height field, whose persisted values migrate once to a player
/// height and are then ignored, and adding the tempo column's width.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    /// The file browser height persisted by the browser-persisted model. State files
    /// saved before the player-persisted amendment still carry the key; the value is read
    /// once from the raw table to migrate to a player height and then ignored, so the
    /// field is never set: [`Layout::clamped`] clears it on load and every construction
    /// leaves it `None`. Kept (rather than dropped) so `deny_unknown_fields` still parses
    /// old tables cleanly instead of failing the whole slice load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_height: Option<f32>,
    /// Logical pixels of the player region below the top region (ADR-0047 amendment):
    /// the persisted, dragged quantity. The player keeps this size across window resizes
    /// and the file browser fills the rest, so window resizes never overwrite it — only
    /// an explicit drag of the split (and the first-frame default) does. `None` until the
    /// frontend sets it on its first frame (first-run default or legacy migration).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_height: Option<f32>,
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
    /// few rows (ADR-0047). The browser fills whatever the player region leaves, down to
    /// this minimum; a window that shrinks past it starts taking space from the player.
    pub const FILES_MIN_HEIGHT: f32 = 120.0;
    /// The file browser's minimum width: the search input plus a few elided rows stay
    /// readable (ADR-0047 amendment, proposed — flagged for user veto). Used for the
    /// adaptive minimum window size, not for the pane's own layout.
    pub const FILES_MIN_WIDTH: f32 = 200.0;
    /// The player region's minimum height (ADR-0047 amendment): small enough that the
    /// player can turn minimalistic in a small window — the transport row, a waveform
    /// strip and the tempo graphs' scroll fallback still fit — while the browser yields
    /// down to [`Layout::FILES_MIN_HEIGHT`] first. In degenerate windows (available height
    /// minus this below the browser minimum) the browser keeps its minimum and the player
    /// gets what remains.
    pub const PLAYER_MIN_HEIGHT: f32 = 200.0;
    /// The player region's first-run height: the pre-amendment effective default, so a
    /// first run looks as before until the user drags the split.
    pub const PLAYER_DEFAULT_HEIGHT: f32 = 500.0;
    /// Absolute sanity bound for hand-edited `player_height` values at load time. The real
    /// upper bound is dynamic per frame in the frontend (the window height minus the
    /// status bar minus [`Layout::FILES_MIN_HEIGHT`]).
    pub const PLAYER_HEIGHT_SANITY_MAX: f32 = 10_000.0;
    /// The tempo column's width range: narrow enough to leave the waveform room, wide
    /// enough for the live sources' capture wave and BPM plot — the pre-ADR-0047 dialog's
    /// 540 pt content width plus margins. The default fits the three-segment source
    /// selector on one line.
    pub const TEMPO_WIDTHS: RangeInclusive<f32> = 240.0..=560.0;
    pub const MINIMAP_HEIGHTS: RangeInclusive<f32> = 28.0..=320.0;

    /// Pulls hand-edited sizes back into range; a non-finite player height becomes
    /// `None` (unset), which the frontend replaces with the first-run default on its
    /// first frame. The dynamic upper bound (window minus status bar minus
    /// [`Layout::FILES_MIN_HEIGHT`]) is applied in the frontend every frame, transiently —
    /// window resizes never overwrite the stored height. Also drops both deprecated
    /// heights, so the next save omits their keys.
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
            files_height: None,
            player_height: self
                .player_height
                .filter(|h| h.is_finite())
                .map(|h| h.clamp(Self::PLAYER_MIN_HEIGHT, Self::PLAYER_HEIGHT_SANITY_MAX)),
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
            files_height: None,
            player_height: None,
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
        assert_eq!(layout("").player_height, None, "missing means unset");
        assert_eq!(layout("player_height = 300.0").player_height, Some(300.0));
        assert_eq!(
            layout("player_height = 2.0").player_height,
            Some(Layout::PLAYER_MIN_HEIGHT),
            "the 200 minimum still applies at load"
        );
        assert_eq!(
            layout("player_height = 9000.0").player_height,
            Some(9000.0),
            "no absolute cap at load: the dynamic per-frame max applies in the frontend"
        );
        assert_eq!(
            layout("player_height = 1e9").player_height,
            Some(Layout::PLAYER_HEIGHT_SANITY_MAX),
            "the documented sanity bound catches absurd hand edits"
        );
        assert_eq!(
            layout("player_height = nan").player_height,
            None,
            "a non-finite height is unset, and the frontend applies the first-run default"
        );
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
        assert_eq!(clamped.files_height, None, "the deprecated key is dropped");
        assert_eq!(
            clamped.player_height, None,
            "no player height was persisted, so the frontend applies its first-frame default"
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
    fn a_legacy_files_height_table_still_parses_and_is_then_ignored() {
        // A state file saved by the browser-persisted model carried the files height; the
        // slice must still parse (a payload error must not quarantine the file). The raw
        // value is the migration input the frontend reads once; the loaded slice itself
        // drops the key so the next save omits it.
        let old = "files_height = 280.0\nminimap_height = 64.0\n";
        let loaded = toml::from_str::<Layout>(old).expect("the old table still parses");
        assert_eq!(
            loaded.files_height,
            Some(280.0),
            "the migration input survives parsing"
        );
        assert_eq!(loaded.player_height, None);
        let clamped = loaded.clamped();
        assert_eq!(clamped.files_height, None, "the value is dropped on load");
        assert_eq!(clamped.minimap_height, 64.0, "the other slices survive");
        let saved = toml::to_string(&clamped).unwrap();
        assert!(
            !saved.contains("files_height"),
            "the next save drops the key: {saved}"
        );
    }

    #[test]
    fn a_saved_layout_never_writes_the_deprecated_height_keys() {
        let saved = toml::to_string(&Layout::default()).unwrap();
        assert!(!saved.contains("waveform_pane_height"), "{saved}");
        assert!(!saved.contains("files_height"), "{saved}");
        assert!(
            !saved.contains("player_height"),
            "unset means no key: {saved}"
        );
        let round_tripped: Layout = toml::from_str::<Layout>(&saved).unwrap().clamped();
        assert_eq!(round_tripped, Layout::default());
        let with_player = Layout {
            player_height: Some(500.0),
            ..Layout::default()
        };
        let saved = toml::to_string(&with_player).unwrap();
        assert!(saved.contains("player_height = 500.0"), "{saved}");
        let round_tripped: Layout = toml::from_str::<Layout>(&saved).unwrap().clamped();
        assert_eq!(round_tripped, with_player);
    }

    #[test]
    fn a_whole_file_zoom_in_waveform_mode_writes_nothing() {
        assert_eq!(toml::to_string(&Waveform::default()).unwrap(), "");
    }
}

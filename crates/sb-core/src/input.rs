//! Frontend → core input. Frontends translate native events into toolkit-neutral key presses, text,
//! or semantic actions carrying normalised values; all position arithmetic happens in the core.

use serde::{Deserialize, Serialize};

/// Everything a frontend can send to [`AppHandle::dispatch`](crate::AppHandle::dispatch).
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// Resolved by the core's context-aware keymap.
    Key(KeyPress),
    /// Typed text; the core only consumes it while the shelf picker is open or a text input
    /// (the search input, ADR-0046, or the command entry, ADR-0048) holds keyboard focus.
    Text(String),
    /// Bypasses the keymap: mouse and touchpad input, and frontend reports such as page size.
    Action(Action),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyPress {
    pub key: Key,
    pub mods: Mods,
}

impl KeyPress {
    pub fn new(key: Key, mods: Mods) -> Self {
        Self { key, mods }
    }

    pub fn plain(key: Key) -> Self {
        Self::new(key, Mods::NONE)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };
    pub const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    pub const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
}

/// A key, independent of any toolkit.
///
/// Letters are case-sensitive: Shift+s arrives as `Char('S')`, with `mods.shift` set as well when
/// the frontend knows it. The keymap matches on the character for `Char` keys and ignores
/// `shift` there, so frontends need not normalise it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Tab,
    Backspace,
    Delete,
    Space,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pane {
    #[default]
    Tree,
    Shelves,
    Tempo,
}

/// The tempo source of the tempo pane (ADR-0044): a tapped beat (`Tap`) or the live input
/// detecting it (`Ext`, the external source — the [`LiveInput`](crate::LiveInput) port keeps
/// its ADR-0044 domain name). Auto-apply is an independent flag on both sources
/// ([`TempoPane::auto_apply`](crate::TempoPane::auto_apply)), not a source of its own
/// (ADR-0047 amendment).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum TempoSource {
    Tap,
    Ext,
}

/// Semantic commands: the keymap's output, and direct input from pointer devices.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    CursorUp,
    CursorDown,
    PageUp,
    PageDown,
    First,
    Last,
    /// Directory: expand or collapse. File: play from the start. Shelf: expand or collapse.
    Activate,
    CollapseOrParent,
    /// A click on a row; `index` is into that pane's `ListView::rows`.
    SelectRow {
        pane: Pane,
        index: usize,
    },
    TogglePlay,
    Restart,
    Stop,
    ToggleLoop,
    ToggleAutoplay,
    /// Start the next file of the focused pane's folder or shelf when the playing file ends.
    TogglePlayNext,
    /// Grid mode (ADR-0034 amendment): extrapolate beat grids into spans below the confidence
    /// floor, for tracks whose overall tempo confidence reaches the floor.
    ToggleGridMode,
    /// Offbeat (ADR-0034 amendment): shift every beat grid by half a beat, for tracks whose
    /// detected grid lands on the offbeat (ska, dub).
    ToggleOffbeat,
    SeekStep {
        forward: bool,
        large: bool,
    },
    /// Click or drag in the waveform; `0.0..=1.0` of the file, clamped by the core.
    SeekToFraction(f64),
    /// Manual playback rate (ADR-0040): source frames per output frame, pitch
    /// follows speed. Sent by the rate control; the app clamps and forwards it.
    SetRate(f32),
    /// Shows the tempo pane and focuses it (ADR-0043; presented as a pane inside the player
    /// region since ADR-0047, formerly a modal): the first `t` only shows it.
    OpenTapTempo,
    /// One tap of the beat in the tempo pane (ADR-0043), in the `Tap` source. The app
    /// timestamps it and estimates the tempo from the inter-tap intervals.
    TapTempo,
    /// Applies the matching rate to the loaded track (ADR-0043): with the auto-apply flag
    /// off, the apply key applies the estimated rate; with it on, the apply key keeps the
    /// rate the pane is already tracking. Without a computable rate it applies nothing.
    /// Pane visibility is the app's choice (ADR-0047: apply and cancel leave the pane
    /// visible).
    ApplyTapTempo,
    /// Switches the tempo pane to this source (ADR-0044): `Tap` or `Ext`. Sent by the
    /// source selector (pointer input) and by keys that mean one specific source. The
    /// auto-apply flag is independent of the source, toggled by [`Action::ToggleAutoApply`].
    SelectTempoSource(TempoSource),
    /// Switches the tempo pane between the tap and external sources (ADR-0047 amendment):
    /// the source-toggle key, resolved while the pane holds focus.
    ToggleTempoSource,
    /// Toggles the auto-apply flag (ADR-0047 amendment): while on, the rate follows the
    /// tapped or detected beat continuously. Bound globally while the pane is visible;
    /// also sent by the Autoapply pill.
    ToggleAutoApply,
    /// The pointer is held on the waveform at this fraction of the file: loop around it
    /// (ADR-0025). A loop that takes in the playhead leaves it
    /// where it is; else playback starts at the pointer. Sent on press and on every pointer move while held.
    ScrubHold(f64),
    /// Loop from the playhead on (ADR-0025), until `ScrubRelease`.
    HoldFromPlayhead,
    /// Move the running hold loop by this fraction of the file, forward when positive. Without a
    /// hold it does nothing.
    NudgeHold(f64),
    /// End the hold and loop its region from now on: it becomes the file's loop points, and loop
    /// mode is switched on (ADR-0026). Without a hold it does nothing.
    LoopHeld,
    /// A touchpad scroll gesture over the waveform, as `SeekByWidthFraction`: starts a hold at
    /// the playhead, or moves the running one, by this share of the waveform width.
    ScrubScroll(f32),
    /// The held pointer or key was let go, or the fingers of a scroll hold lifted: play on from
    /// the playhead.
    ScrubRelease,
    /// Vinyl scrubbing (ADR-0023): the grabbed waveform puts this fraction of the file under
    /// the playhead. The first rubber action of a grab starts at the playhead.
    RubberTo(f64),
    /// Vinyl scrubbing by a touchpad scroll, as `SeekByWidthFraction`.
    RubberBy(f32),
    /// The waveform was let go: spin back up to normal speed.
    RubberRelease,
    /// Step the hold loop's width through milliseconds, 1/4, 1/2 and 1 beat.
    CycleHoldWidth,
    /// Step the hold loop's width once, stopping at the narrowest and the widest.
    StepHoldWidth {
        wider: bool,
    },
    /// Pixel scroll delta divided by the waveform width (horizontal and vertical summed,
    /// right/down positive). The core applies sensitivity and inversion.
    SeekByWidthFraction(f32),
    /// Wheel notches (line deltas); positive is forward. One notch is one small step.
    SeekLines(f32),
    /// Number of tree rows the frontend can show; used for PageUp/PageDown.
    SetPageSize(usize),
    /// Show or hide a toggleable view (ADR-0047): the tree, shelves and tempo panes.
    /// Hiding the focused view moves focus to the next visible one.
    TogglePane(Pane),
    FocusNext,
    /// Focus the search input above the file list (ADR-0046); bound to a key and sent by
    /// frontends for their own search shortcuts.
    FocusSearch,
    /// Leave the search input for the file list, keeping the term (ADR-0046).
    SearchDone,
    /// Clear the search term from anywhere, keeping keyboard focus (ADR-0046).
    ClearSearch,
    /// Focus the command entry in the status bar (ADR-0048); bound to a key and sent by
    /// frontends for their own command shortcuts.
    FocusCommand,
    /// Run the command entry's text as a command (ADR-0048).
    CommandDone,
    /// Complete the command entry's text to the longest common prefix of the matching
    /// command names (ADR-0048).
    CommandComplete,
    /// Cursor to the next / previous row matching the active search term, wrapping.
    SearchNext,
    SearchPrev,
    OpenShelfPicker,
    AddToLastShelf,
    PickerConfirm,
    /// Ctrl+1…Ctrl+9: add to shelf N (1-based) of the unfiltered picker list.
    PickerQuickPick(u8),
    /// Opens or closes the output target popup in the status bar (ADR-0052); sent by the
    /// output pill.
    ToggleOutputPopup,
    /// Closes the output target popup without selecting (ADR-0052): Esc or a click away
    /// from the popup.
    CloseOutputPopup,
    /// Selects an output target (ADR-0052): the opaque id of one listed target, or `None`
    /// for the default routing. Also closes the popup.
    SelectOutput(Option<String>),
    /// Opens or closes the sync peer popup in the status bar (ADR-0053); sent by the sync
    /// pill and the `sync` command.
    ToggleSyncPopup,
    /// Closes the sync peer popup without selecting (ADR-0053): Esc or a click away from
    /// the popup.
    CloseSyncPopup,
    /// Follows a sync peer (ADR-0053): the opaque id of one listed peer, or `None` to
    /// unfollow. Also closes the popup.
    SelectSyncPeer(Option<String>),
    Delete,
    ConfirmYes,
    ConfirmNo,
    ExportShelf,
    Cancel,
    ToggleHelp,
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_serde_round_trip_includes_tempo() {
        for (pane, name) in [
            (Pane::Tree, "tree"),
            (Pane::Shelves, "shelves"),
            (Pane::Tempo, "tempo"),
        ] {
            let value = toml::Value::try_from(pane).unwrap();
            assert_eq!(
                value,
                toml::Value::String(name.into()),
                "serde name of {pane:?}"
            );
            let back: Pane = value.try_into().unwrap();
            assert_eq!(back, pane);
        }
    }
}

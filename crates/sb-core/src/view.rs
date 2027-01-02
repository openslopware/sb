//! Core → frontend output: the `ViewModel` and the [`AppHandle`] that produces it (ADR-0005).
//!
//! The view model is presentation-ready: names are display strings, lists carry their cursor, and
//! the frontend never computes positions. Redraw strategy is the frontend's choice.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use crate::analysis::{AudioProps, FittedGrid, Peaks, Tempo};
use crate::index::IndexStatus;
use crate::input::{Input, Pane, TempoSource};
use crate::pcm::Pcm;
use crate::ports::OutputTarget;
use crate::timeline::{Frame, Region};

/// The application core as seen by a frontend. Runs on the frontend's thread and never blocks
/// on slow work.
pub trait AppHandle {
    fn dispatch(&mut self, input: Input);
    /// Drains adapter events, fires timers and reads the playhead. Returns whether the view
    /// changed. Call it on every wake-up and on every frame while `view().animating`.
    fn tick(&mut self) -> bool;
    fn view(&self) -> &ViewModel;
    fn should_quit(&self) -> bool;
    /// Called once by the frontend when the window closes, before the handle is dropped.
    fn close(&mut self);
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewModel {
    pub root: PathBuf,
    pub focus: Pane,
    /// The search input above the file list (ADR-0046).
    pub search: SearchBox,
    /// Shortcut hints for the search input, shown as a tooltip while it holds keyboard focus
    /// (ADR-0046). `(keys, description)` rows produced from the app keymap, so they cannot
    /// drift from the real bindings.
    pub search_hints: Vec<(String, String)>,
    /// The command entry in the status bar (ADR-0048).
    pub command: CommandBox,
    /// Completion candidates for the command entry while it holds focus (ADR-0048):
    /// `(name, description)` rows of the commands matching the current text.
    pub command_hints: Vec<(String, String)>,
    /// The highlighted completion candidate (ADR-0048): an index into `command_hints`,
    /// moved by the cursor keys and run by the confirm binding. `None` when no candidate
    /// is highlighted.
    pub command_selected: Option<usize>,
    pub tree: ListView<TreeRow>,
    /// Whether the file browser (tree pane) is shown (ADR-0047). App-owned view state,
    /// persisted as the top-level `[views]` table; defaults to visible.
    pub tree_visible: bool,
    pub shelves: ListView<ShelfRow>,
    /// Whether the shelves pane is shown (ADR-0047). App-owned view state, persisted as the
    /// top-level `[views]` table; defaults to visible.
    pub shelves_visible: bool,
    pub now_playing: Option<NowPlaying>,
    pub modal: Option<Modal>,
    /// The tempo pane (ADR-0043, extended by ADR-0044; presented as a pane inside the player
    /// region since ADR-0047, formerly the tap-tempo modal). `None` while the tempo view is
    /// hidden, `Some` exactly when it is visible.
    pub tempo: Option<TempoPane>,
    /// `Some` while the help overlay is open: `(keys, description)` rows for the active context.
    pub help: Option<Vec<(String, String)>>,
    pub status: Option<Status>,
    /// Background index progress and persistence health; `None` before a scan is accepted or when
    /// the adapter does not support indexing. Independent of the transient [`Status`] above.
    pub index_status: Option<IndexStatus>,
    pub autoplay: bool,
    pub looping: bool,
    pub play_next: bool,
    /// Grid mode (ADR-0034 amendment): beat markers are extrapolated into spans below the
    /// confidence floor when the track's overall tempo confidence reaches the floor.
    pub grid_mode: bool,
    /// Offbeat (ADR-0034 amendment): every beat grid is shifted by half a beat.
    pub offbeat: bool,
    /// The width a held pointer loops (ADR-0025).
    pub hold: HoldWidth,
    /// The status-bar output target selector (ADR-0052).
    pub output: OutputPane,
    /// The status-bar sync selector and phase badge (ADR-0053).
    pub sync: SyncPane,
    /// The view changes continuously (the playhead while playing), so the frontend should keep
    /// calling `tick` and redrawing at a rate of its choice.
    pub animating: bool,
}

impl Default for ViewModel {
    /// A placeholder for a frontend holding a `ViewModel` before the app derives the real
    /// one: no tempo pane and no modal yet. This is not product behavior — visibility
    /// defaults (all views visible, tempo included) are `ViewsState::default()` plus the
    /// app's derive, which replaces this placeholder before first use.
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            focus: Pane::default(),
            search: SearchBox::default(),
            search_hints: Vec::new(),
            command: CommandBox::default(),
            command_hints: Vec::new(),
            command_selected: None,
            tree: ListView::default(),
            tree_visible: true,
            shelves: ListView::default(),
            shelves_visible: true,
            now_playing: None,
            modal: None,
            tempo: None,
            help: None,
            status: None,
            index_status: None,
            autoplay: false,
            looping: false,
            play_next: false,
            grid_mode: false,
            offbeat: false,
            hold: HoldWidth::default(),
            output: OutputPane::default(),
            sync: SyncPane::default(),
            animating: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ListView<T> {
    pub rows: Vec<T>,
    /// `None` only when `rows` is empty.
    pub cursor: Option<usize>,
}

impl<T> Default for ListView<T> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            cursor: None,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Dir,
    File,
}

/// The search input above the file list (ADR-0046): the live filter term and whether the input
/// holds keyboard focus. Always present; an empty term means no filter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchBox {
    pub term: String,
    pub focused: bool,
}

/// The command entry in the status bar (ADR-0048): the live command text without the leading
/// `:`, and whether the entry holds keyboard focus. Always present; an empty text means no
/// command is being typed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandBox {
    pub text: String,
    pub focused: bool,
}

/// One visible row of the flattened tree.
#[derive(Clone, Debug, PartialEq)]
pub struct TreeRow {
    /// 0 for children of the root.
    pub depth: u16,
    pub name: String,
    pub kind: EntryKind,
    /// Directories only.
    pub expanded: bool,
    /// Directories only: a listing was requested and has not arrived yet.
    pub loading: bool,
    /// Directories only: index hits within this directory while a search term is active
    /// (ADR-0046), counted recursively over the bounded result set. `None` when no term is
    /// active or nothing within matches.
    pub search_hits: Option<usize>,
    /// Names of the shelves this file sits on, in shelf display order.
    pub shelves: Vec<String>,
    /// Byte range in `name` matching the search term.
    pub matched: Option<Range<usize>>,
    /// The file's displayable tempo reading, preferring Signal but falling back to Name when the
    /// Signal confidence is below the frontend floor; `None` until one arrives. Files only.
    pub tempo: Option<TempoReading>,
    /// Direct-child tempo aggregate or current index availability. Directories only; `None` when
    /// there is no displayable aggregate or the index is degraded.
    pub folder_tempo: Option<FolderTempo>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FolderTempo {
    /// The current filename or tempo index has not settled.
    Indexing,
    /// Minimum, maximum, arithmetic mean, and population standard deviation of displayable
    /// direct-child file BPM readings.
    Summary {
        min: f32,
        max: f32,
        avg: f32,
        stddev: f32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShelfRow {
    Shelf {
        name: String,
        count: usize,
        expanded: bool,
        last_used: bool,
    },
    /// A member of the expanded shelf above it.
    Member {
        name: String,
        /// The file no longer exists; the member is kept and shown with a warning.
        missing: bool,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PlayState {
    Playing,
    Paused,
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    pub path: PathBuf,
    pub name: String,
    pub state: PlayState,
    pub position: Frame,
    /// The manual playback rate (ADR-0040); 1.0 when unset. While playing, the
    /// position moves at this speed.
    pub rate: f32,
    /// From the player once loaded; `None` until then (or if the player cannot tell).
    pub frames: Option<u64>,
    pub sample_rate: Option<u32>,
    /// One field per facet; `None` until the facet arrives.
    pub properties: Option<AudioProps>,
    pub peaks: Option<Arc<Peaks>>,
    /// At most one reading per [`Basis`](crate::Basis), the `Signal` reading first.
    pub tempo: Vec<TempoReading>,
    /// The fitted global beat grid of ADR-0054 when its whole-track gate passed;
    /// the waveform's top ruler draws it while it exists, and grid mode also draws it
    /// as the bottom ruler. `None` when the gate rejected the track or the fit has not
    /// been computed yet.
    pub fitted_grid: Option<FittedGrid>,
    /// The player's decoded audio of this file, for zoomed detail (ADR-0015).
    pub pcm: Option<Pcm>,
    /// The region looped while a hold lasts (ADR-0025).
    pub hold: Option<Region>,
    /// The file's loop points while they are in effect (ADR-0026); `None` when loop mode is off or
    /// loops the whole file.
    pub loop_region: Option<Region>,
    /// A touchpad scroll grab's hand, unclamped (ADR-0023): the view follows it past the file's
    /// ends, padding with blank, while the audio target stays clamped to the file. `None` unless
    /// a scroll grab is running; a mouse drag's hand lives in the frontend.
    pub hand: Option<f64>,
    /// The waveform is grabbed or spinning back up (ADR-0023): the position moves at a speed
    /// other than the play state suggests, so draw it as read.
    pub scrubbing: bool,
}

/// The status-bar output target selector (ADR-0052): the pill's current target, the flat
/// target list for the popup, and whether the popup is open. Session-scoped; the app owns
/// the state and derives this snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputPane {
    /// The current target's display label; `Default` while the default routing is active.
    pub current: String,
    /// The flat popup rows, the Default row first; empty until the first enumeration
    /// arrives.
    pub targets: Vec<OutputTargetRow>,
    /// Whether the popup is open.
    pub popup: bool,
    /// The highlighted popup row (ADR-0052 keyboard navigation): an index into `targets`,
    /// moved by the cursor keys and confirmed by Enter. `None` when nothing is highlighted.
    pub selected: Option<usize>,
    /// A domain notice, such as a selection failure (ADR-0052).
    pub notice: Option<String>,
}

impl OutputPane {
    /// The label the status-bar pill shows.
    pub fn pill_label(&self) -> &str {
        if self.current.is_empty() {
            "output"
        } else {
            &self.current
        }
    }
}

/// One row of the output target popup (ADR-0052).
#[derive(Clone, Debug, PartialEq)]
pub struct OutputTargetRow {
    /// The opaque id round-tripped to [`Action::SelectOutput`](crate::Action::SelectOutput);
    /// `None` is the Default row (the default routing).
    pub id: Option<String>,
    /// The display label, e.g. `Default`, `Yeti Nano`, `EP-136 ch 3/4`.
    pub label: String,
    /// Whether this row is the current selection.
    pub current: bool,
}

impl OutputTargetRow {
    /// The row for one enumerated target (ADR-0052); `current_id` marks the selection.
    pub fn of(target: &OutputTarget, current_id: Option<&str>) -> Self {
        Self {
            id: Some(target.id.clone()),
            label: target.label(),
            current: current_id == Some(target.id.as_str()),
        }
    }

    /// The Default row (ADR-0052): the default routing, listed first.
    pub fn default_row(current: bool) -> Self {
        Self {
            id: None,
            label: "Default".to_owned(),
            current,
        }
    }
}

/// The status-bar sync selector and phase badge (ADR-0053): the pill's current state, the
/// flat peer list for the popup, and the live phase error. Session-scoped; the app owns the
/// state and derives this snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncPane {
    /// The pill label, e.g. `sync: off`, `sync: ▶ studio`, `sync: ◐ studio`.
    pub pill: String,
    /// The flat popup rows, the None (free) row first; empty until peers arrive.
    pub rows: Vec<SyncPeerRow>,
    /// Whether the popup is open.
    pub popup: bool,
    /// The highlighted popup row: an index into `rows`, moved by the cursor keys and
    /// confirmed by Enter. `None` when nothing is highlighted.
    pub selected: Option<usize>,
    /// A domain notice (cycle refused, peer lost, no tempo reading, sync error).
    pub notice: Option<String>,
    /// The phase badge: the signed phase error in milliseconds; `None` while the badge is
    /// hidden (not following, or no phase reference).
    pub phase_ms: Option<f32>,
    /// The phase badge's state, for its color.
    pub phase_state: PhaseState,
    /// This instance's display name, shown on the popup's self row.
    pub self_name: String,
    /// Short form of this instance's peer id.
    pub self_id_short: String,
    /// How many peers follow this instance (pure information).
    pub followed_by: usize,
}

impl Default for SyncPane {
    /// The off state: the pill reads `sync: off` (an empty label would break the status
    /// bar's layout).
    fn default() -> Self {
        Self {
            pill: "sync: off".to_owned(),
            rows: Vec::new(),
            popup: false,
            selected: None,
            notice: None,
            phase_ms: None,
            phase_state: PhaseState::Hidden,
            self_name: String::new(),
            self_id_short: String::new(),
            followed_by: 0,
        }
    }
}

/// The phase badge's state (ADR-0053), for its color.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PhaseState {
    /// Not following, or no phase reference: the badge is hidden.
    #[default]
    Hidden,
    /// Jump-aligning to the leader at the next beat.
    Aligning,
    /// Phase held within the lock threshold.
    Locked,
    /// Phase error beyond the lock threshold, being corrected.
    Drifting,
    /// The leader is not playing: tempo held, phase hold suspended.
    Pending,
    /// The leader is gone.
    Lost,
    /// This instance is paused locally.
    Paused,
}

/// One row of the sync peer popup (ADR-0053).
#[derive(Clone, Debug, PartialEq)]
pub struct SyncPeerRow {
    /// The opaque id round-tripped to [`Action::SelectSyncPeer`](crate::Action::SelectSyncPeer);
    /// `None` is the None (free) row.
    pub id: Option<String>,
    /// The display label, e.g. `None (free rate)`, `studio-max · 7b91e0`.
    pub label: String,
    /// The row's detail: effective BPM, transport state, and the viewer's phase error to
    /// this peer while it plays.
    pub detail: String,
    /// Whether this row is the followed peer.
    pub following: bool,
}

/// The configured hold-loop width.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum HoldWidth {
    Millis(u32),
    /// `fallback` is `Some(ms)` when the current file has no usable tempo, so the loop is that
    /// many milliseconds wide instead.
    Beats {
        beats: f32,
        fallback: Option<u32>,
    },
}

impl Default for HoldWidth {
    fn default() -> Self {
        Self::Millis(crate::settings::DEFAULT_SCRUB_LOOP_MS)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TempoReading {
    pub tempo: Tempo,
    /// The provider's confidence in `0.0..=1.0`; `None` when it does not estimate one.
    pub confidence: Option<f32>,
}

/// The live input's reading and history in the tempo pane (ADR-0044).
#[derive(Clone, Debug, PartialEq)]
pub struct LiveTempo {
    /// The current detected tempo; `None` until the first reading arrives.
    pub bpm: Option<f32>,
    /// The current reading's confidence in `0.0..=1.0`.
    pub confidence: Option<f32>,
    /// Capture-waveform buckets, oldest first, covering the last ~30 s at the
    /// adapter's event rate.
    pub wave: Arc<[LivePeak]>,
    /// Detected tempo readings, oldest first, covering the last ~30 s.
    pub history: Arc<[LiveTempoPoint]>,
}

/// One capture-waveform bucket of the live input (ADR-0044).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LivePeak {
    pub min: f32,
    pub max: f32,
}

/// One detected tempo reading in the tempo pane's history (ADR-0044).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LiveTempoPoint {
    /// The reading's age in seconds when the view was derived.
    pub age: f32,
    pub bpm: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Modal {
    ShelfPicker {
        filter: String,
        items: Vec<PickerItem>,
        selected: usize,
    },
    Confirm {
        text: String,
        /// Labels of the keys that answer yes and no, such as `y, Enter` and `n, Esc`.
        yes: String,
        no: String,
    },
}

/// The tempo pane (ADR-0043, extended by ADR-0044): matching the loaded track's rate to an
/// external beat — tapped, or detected on the live input. Playback continues while it is
/// visible. Presented as a pane inside the player region since ADR-0047 (formerly the
/// `Modal::TapTempo` overlay, which took all keyboard input). Auto-apply is a flag on
/// either source (ADR-0047 amendment), not a source of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct TempoPane {
    /// The active tempo source (ADR-0044): `Tap` or `Ext`.
    pub source: TempoSource,
    /// While on, the rate follows the tapped or detected beat continuously; toggled by
    /// its key or the Autoapply pill (ADR-0047 amendment). Independent of `source`.
    pub auto_apply: bool,
    /// Taps recorded in the current series; the opening key press does not count.
    pub taps: usize,
    /// The estimated tempo, once two taps span an interval (tap source); shown in the
    /// BPM pill.
    pub tapped_bpm: Option<f32>,
    /// The live input's reading and history; `Some` exactly when the source is `Ext`
    /// (flag on or off), `None` when it is `Tap`.
    pub live: Option<LiveTempo>,
    /// Recent tap trigger ages for the upper capture graph, in seconds before view
    /// derivation, oldest first; filled exactly when the source is `Tap` (mirroring
    /// `live`'s some-iff-`Ext` contract) and empty when it is `Ext`. The app computes the
    /// ages at derive time (`now - instant`), like [`LiveTempoPoint::age`]. Bounded ring
    /// semantics are the app's concern; this payload is a snapshot.
    pub tap_marks: Vec<f32>,
    /// `(age in seconds before view derivation, tapped BPM estimate)` points for the lower
    /// plot, oldest first; filled exactly when the source is `Tap` and empty when it is
    /// `Ext`. Points exist from the second tap of a series onward; the plot draws them
    /// like the Ext reading history, with the track-BPM reference line.
    pub tap_estimates: Vec<(f32, f32)>,
    /// The loaded track's source tempo at the playhead, when one is usable; drawn as the
    /// lower plot's reference line.
    pub track_bpm: Option<f32>,
    /// The rate the apply key applies when the flag is off, or the currently tracked
    /// rate when it is on: source·k ÷ track at the closest metrical ratio k in
    /// {1, 1/2, 2} minimizing |source·k − track| — the source heard at 1:1, half-time
    /// or double-time — clamped to the port range after the choice. `None` when no
    /// estimate or no track tempo exists — the apply key then applies nothing. The
    /// rate preview renders only this factor: the track BPM is the lower plot's
    /// reference line and the corrected target BPM equals the detected BPM shown in
    /// the pill.
    pub rate: Option<f32>,
    /// A domain notice, such as the live input failing to start (ADR-0044).
    pub notice: Option<String>,
    /// Labels of the tap key, e.g. `t`.
    pub tap: String,
    /// Labels of the source-toggle key, e.g. `e` (ADR-0047 amendment).
    pub mode: String,
    /// Labels of the auto-apply key, e.g. `ctrl+a` (ADR-0047 amendment).
    pub flag: String,
    /// Labels of the apply key, e.g. `Enter`.
    pub apply: String,
    /// Labels of the cancel key, e.g. `Esc`.
    pub cancel: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PickerItem {
    Shelf {
        name: String,
        count: usize,
    },
    /// Offered last when the filter text matches no shelf exactly.
    NewShelf {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub text: String,
    pub level: Level,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_model_default_is_a_placeholder_until_the_app_derives_the_real_view() {
        let view = ViewModel::default();
        assert!(view.tree_visible, "the tree pane defaults to visible");
        assert!(view.shelves_visible, "the shelves pane defaults to visible");
        assert_eq!(
            view.tempo, None,
            "the placeholder carries no tempo pane; product visibility defaults (all views visible, tempo included) are ViewsState::default() and the app's derive"
        );
        assert_eq!(view.modal, None);
        assert_eq!(view.focus, Pane::Tree);
    }
}

//! The eframe app: renders the `ViewModel` and feeds input to the `AppHandle`.

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, CentralPanel, Color32, CursorIcon, Event, FontFamily, FontId, FontSelection, Galley,
    Id, Label, Modifiers, MouseWheelUnit, Panel, PointerButton, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, TextStyle, TextWrapMode, TouchPhase, Ui, Vec2, ViewportCommand, WidgetText,
    pos2, vec2,
};
use sb_core::{
    Action, AppHandle, Basis, EntryKind, IndexPersistence, IndexStatus, Input, Level, ListView,
    LivePeak, Modal, NowPlaying, Pane, Peaks, PhaseState, PickerItem, PlayState, Region,
    ScanCoverage, ShelfRow, StateKey, StateStore, StateStoreExt, SyncPane, TempoPane, TempoSource,
    TreeRow, ViewModel,
};

use std::num::{NonZeroU32, NonZeroU64};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::detail::{MidCache, Picture, Sources};
use crate::format;
use crate::input::{Gesture, Route, WaveKey, nudge_key, route, split_wave_keys, wave_gesture};
use crate::playhead::{Playhead, Reading, SNAP_SECONDS};
use crate::spectrogram::{SpectroCache, SpectroPicture};
use crate::wave_view::{Extent, Visible, WaveView, Zoom};
use crate::waveform::{self, Columns, Stack};
use crate::{ColorName, Layout, Theme, WaveMode, Waveform};

/// How long the view takes to return to following the playhead after a scrub.
const RELEASE_GLIDE_SECONDS: f64 = 0.25;

/// UI time per frame spent growing the mid level.
const MID_BUDGET: Duration = Duration::from_millis(2);

pub(crate) mod glyph {
    pub const EXPANDED: &str = "⏷";
    pub const COLLAPSED: &str = "⏵";
    pub const LOADING: &str = "…";
    pub const PLAYING: &str = "▶";
    pub const PAUSED: &str = "⏸";
    pub const STOPPED: &str = "⏹";
    pub const SHELF_BADGE: &str = "⏺";
    pub const MISSING: &str = "⚠";
    pub const LAST_USED: &str = "★";
    #[cfg(test)]
    pub const ALL: [&str; 9] = [
        EXPANDED,
        COLLAPSED,
        LOADING,
        PLAYING,
        PAUSED,
        STOPPED,
        SHELF_BADGE,
        MISSING,
        LAST_USED,
    ];
}

const WAVEFORM_MIN_HEIGHT: f32 = 48.0;
const MINIMAP_MIN_HEIGHT: f32 = *Layout::MINIMAP_HEIGHTS.start();
/// Between the waveform and the minimap; dragging it resizes the minimap.
const MINIMAP_GAP: f32 = 4.0;
/// The strip reserved at the right edge of the waveform pane for the rate fader
/// (ADR-0040): the gap plus the fader column's width.
const RATE_FADER_STRIP: f32 = 104.0;
/// The recomputed-BPM pill above the fader reads larger than the compact badges: it is the
/// live-performance tempo readout, so it scales up from the configured pill size.
const RATE_BPM_FONT_SCALE: f32 = 1.5;
const INDENT: f32 = 16.0;
const BADGE_CHARS: usize = 12;
const INDEX_STATUS_MAX_WIDTH: f32 = 520.0;
const PILL_GAP: f32 = 4.0;
/// Gap between an elided row title and the trailing badges.
const TITLE_BADGE_GAP: f32 = 8.0;
const PILL_PAD_X: f32 = 6.0;
const PILL_PAD_Y: f32 = 2.0;
const PILL_COLORS: [ColorName; 3] = [ColorName::Sky, ColorName::Green, ColorName::Peach];
/// The badge fill alpha. The list-row badges precompute it as an opaque shade over the
/// panel background ([`PillStyle::badge_fill`]) so they read the same on the cursor row;
/// the pills that still blend over varying backgrounds (the tempo pane, key hints, the
/// rate fader) paint it as an alpha. Status buttons paint at their own alphas (see
/// `pill_button`).
const PILL_FILL: f32 = 0.24;
/// How far the mask behind a list-row badge grows past the pill, so the pill's rounded
/// corners cannot let the row title beneath peek through.
const PILL_MASK_PAD: f32 = 1.0;
/// The tempo pane's BPM pill font scale against the body text it replaces
/// (ADR-0043): live-performance readable at twice the body text, above the rate
/// fader's 1.5x pill without crowding the column.
const TAP_BPM_FONT_SCALE: f32 = 2.0;
/// Vertical padding between a pane's or modal's sections. Tight enough that the tempo
/// pane's Ext source fits the player region of an 800 pt window with the file browser
/// shown; a shorter region scrolls.
const SECTION_PAD: f32 = 8.0;
/// Inner pad between the tempo pane's frame and its content, on every side. egui
/// rounds a scroll area's content rect to whole physical pixels but leaves its clip
/// rect unsnapped, so content laid out flush against the clip edge loses up to half a
/// physical pixel of its edge glyphs at fractional pixel densities (the weak
/// captions' first letters were cut at 1.25x). The pad keeps every section clear of
/// the clip edge.
const TEMPO_CONTENT_PAD: f32 = 4.0;
/// Inner margin inside a hint modal's frame, so content never touches the border.
const INNER_PAD: f32 = 20.0;
/// The capture waveform's minimum height in the tempo pane (ADR-0044): below this the
/// columns stop reading as a waveform. In a tall column the wave grows past it.
const LIVE_WAVE_MIN_HEIGHT: f32 = 40.0;
/// The BPM-over-time plot's minimum height in the tempo pane (ADR-0044): below this the
/// history line and the track reference crowd. In a tall column the plot grows past it.
const LIVE_PLOT_MIN_HEIGHT: f32 = 64.0;
/// The share of the flexible visualization height given to the capture wave in the tempo
/// pane's Ext source; the detected-BPM plot takes the rest (it carries the axis labels
/// and the history line, so it gets the larger share).
const LIVE_WAVE_SHARE: f32 = 0.4;
/// The window the capture waveform and the BPM plot cover (ADR-0044): the app's
/// rings hold the last ~30 s, and the plot's x axis spans the same.
const LIVE_WINDOW_SECONDS: f32 = 30.0;
/// The BPM plot's narrowest y span, so a flat or single reading still reads as a line.
const LIVE_PLOT_MIN_SPAN: f32 = 20.0;
/// One dash of the plot's track-reference line; the gap between dashes equals the dash.
const LIVE_PLOT_DASH: f32 = 3.0;
/// Status-button fills: dim while off, colored while on, brighter under the pointer. Deliberately
/// off the badge alpha so a button never reads as a plain badge.
const BUTTON_FILL_OFF: f32 = 0.10;
const BUTTON_FILL_ON: f32 = 0.30;
const BUTTON_FILL_HOVER: f32 = 0.15;
/// Waveform keys the frontend handles itself, appended to the core's help rows.
const WAVE_HELP: [(&str, &str); 7] = [
    ("+ / =", "zoom waveform in"),
    ("-", "zoom waveform out"),
    ("0", "show whole waveform"),
    ("v", "toggle spectrogram"),
    ("h (hold)", "loop from the playhead"),
    (
        "h + Left/Right",
        "move the loop; with Shift, in finer steps",
    ),
    ("h + Enter", "keep looping this range; L ends it"),
];

pub(crate) const WAVEFORM_ID: &str = "waveform";
pub(crate) const MINIMAP_ID: &str = "minimap";
pub(crate) const MINIMAP_RESIZE_ID: &str = "minimap-resize";
/// The drag handle between the tempo column and the transport (ADR-0047).
pub(crate) const TEMPO_SPLIT_ID: &str = "tempo-split";
/// The gap between the tempo column and the transport; dragging it sets the column's width.
const TEMPO_SPLIT_GAP: f32 = 6.0;
/// The narrowest the transport may get while the tempo column is shown: the waveform's
/// own minimum plus the rate fader strip. The column yields before the transport does.
const MIN_TRANSPORT_WIDTH: f32 = 160.0 + RATE_FADER_STRIP;
/// The shelves pane's pinned width inside the top region: the pre-ADR-0047 right panel's
/// width, now a split of the top region rather than a side panel of the window.
const SHELVES_WIDTH: f32 = 300.0;
/// The approved all-visible window minimum — today's static values, which `main.rs` still
/// uses as the pre-first-frame fallback. While all three panes are visible the OS minimum
/// never drops below this, so the all-visible behavior is unchanged; hiding any pane lets
/// the honest computed minimum apply (always smaller).
const ALL_VISIBLE_MIN_WIDTH: f32 = 640.0;
const ALL_VISIBLE_MIN_HEIGHT: f32 = 400.0;

pub(crate) fn row_id(pane: Pane, index: usize) -> Id {
    Id::unique((pane, index))
}

/// Scroll bookkeeping for one list pane, carried across frames.
#[derive(Default)]
pub(crate) struct ListScroll {
    /// The cursor last brought into view; a change triggers scrolling.
    followed: Option<usize>,
    offset: f32,
    viewport: f32,
    /// Minimum row height requested by the pane's painter.
    min_pitch: f32,
}

impl ListScroll {
    fn target(&mut self, cursor: Option<usize>, rows: usize, pitch: f32) -> Option<f32> {
        if cursor == self.followed || self.viewport <= 0.0 {
            return None;
        }
        self.followed = cursor;
        follow_offset(cursor?, rows, pitch, self.offset, self.viewport)
    }

    pub(crate) fn rows_visible(&self, pitch: f32) -> usize {
        ((self.viewport / pitch).floor() as usize).max(1)
    }
}

/// Rows of context kept above and below the cursor while it moves within the viewport.
/// Decision record (user, 2026-12-21): vim-style
/// scrolloff with centring on moves that land outside the viewport, hard-wired (no setting),
/// applied to the tree and the shelves pane alike.
pub(crate) const SCROLLOFF: usize = 5;

/// The scroll offset after the cursor moved to row `cursor` of `rows`, or `None` to stay put.
/// A cursor outside the viewport is centred; one inside scrolls minimally to keep `SCROLLOFF`
/// rows around it, fewer in a short viewport.
pub(crate) fn follow_offset(
    cursor: usize,
    rows: usize,
    pitch: f32,
    offset: f32,
    viewport: f32,
) -> Option<f32> {
    let top = cursor as f32 * pitch;
    let bottom = top + pitch;
    let target = if bottom <= offset || top >= offset + viewport {
        top + pitch / 2.0 - viewport / 2.0
    } else {
        let fit = (viewport / pitch).floor() as usize;
        let margin = SCROLLOFF.min(fit.saturating_sub(1) / 2) as f32 * pitch;
        if top - margin < offset {
            top - margin
        } else if bottom + margin > offset + viewport {
            bottom + margin - viewport
        } else {
            offset
        }
    };
    let target = target.clamp(0.0, (rows as f32 * pitch - viewport).max(0.0));
    (target != offset).then_some(target)
}

pub(crate) struct Frontend {
    pub(crate) app: Box<dyn AppHandle>,
    theme: Theme,
    /// The pane sizes as the user left them; every change is saved to the state store.
    pub(crate) layout: Layout,
    /// The waveform zoom and mode as the user left them; saved like `layout`.
    pub(crate) zoom: Waveform,
    /// The shared state store the `layout` and `zoom` slices persist through (ADR-0036); the
    /// adapter debounces the disk writes.
    state: Arc<dyn StateStore>,
    modifiers: Modifiers,
    pub(crate) tree: ListScroll,
    shelves: ListScroll,
    page_size: Option<usize>,
    waveform: WaveformPane,
    /// The legacy `files_height` a browser-persisted table carried, read once at startup:
    /// on the first frame without a persisted player height it migrates to one
    /// (player = what the browser left), then is dropped.
    legacy_files_height: Option<f32>,
    /// The available height (window minus status bar) as last frame, and the browser
    /// panel's shown height as last frame: together they distinguish an explicit drag of
    /// the split (height changed, available unchanged — persist the player height) from a
    /// window resize (available changed — never overwrite the stored player height).
    prev_available: Option<f32>,
    prev_browser_height: Option<f32>,
    /// The minimum window size last sent to the OS, so an unchanged requirement is not
    /// resent every frame.
    last_min_size: Option<Vec2>,
    /// The files split's rect within the top region as last rendered; known to tests.
    pub(crate) files_rect: Option<Rect>,
    /// The shelves split's rect within the top region as last rendered; known to tests.
    pub(crate) shelves_rect: Option<Rect>,
    /// The tempo column's rect as last rendered; known to tests.
    pub(crate) tempo_rect: Option<Rect>,
    /// The player region's outer rect (the central panel, frame included), recorded for
    /// tests: its height is the window minus the status bar minus the top region.
    pub(crate) player_rect: Option<Rect>,
}

/// The smallest window size, in logical points, that still shows every visible region at
/// its minimum (ADR-0047 amendment). The height is the status bar (measured from its panel
/// response) plus the player region at [`Layout::PLAYER_MIN_HEIGHT`] plus — while the top
/// region is shown — the file browser at [`Layout::FILES_MIN_HEIGHT`]; these are outer
/// quantities (panel response rects and size ranges already include the frame margins), so
/// no margins are added to the height. The width is the larger of the two regions'
/// minimums, each content minimum plus the panel frame's horizontal margins (`frame_x`):
/// the player region needs the transport strip and, while the tempo pane is shown, the
/// tempo column at [`Layout::TEMPO_WIDTHS`]' start plus the split gap; the top region needs
/// the file browser at [`Layout::FILES_MIN_WIDTH`] and the shelves at their pinned width.
/// Hiding panes lowers the minimum, so the window can shrink with them; the static fallback
/// in the binary only applies before the first frame. While ALL THREE panes are visible the
/// approved static minimum ([`ALL_VISIBLE_MIN_WIDTH`] × [`ALL_VISIBLE_MIN_HEIGHT`]) is kept
/// as a floor — the user approved that constraint and only asked for adaptation when panes
/// are hidden — so the all-visible behavior does not change.
pub(crate) fn min_window_size(view: &ViewModel, status_height: f32, frame_x: f32) -> Vec2 {
    let top_visible = view.tree_visible || view.shelves_visible;
    let height = status_height
        + Layout::PLAYER_MIN_HEIGHT
        + if top_visible {
            Layout::FILES_MIN_HEIGHT
        } else {
            0.0
        };
    let player_width = MIN_TRANSPORT_WIDTH
        + if view.tempo.is_some() {
            *Layout::TEMPO_WIDTHS.start() + TEMPO_SPLIT_GAP
        } else {
            0.0
        }
        + frame_x;
    let top_width = if top_visible {
        (if view.tree_visible {
            Layout::FILES_MIN_WIDTH
        } else {
            0.0
        }) + (if view.shelves_visible {
            SHELVES_WIDTH
        } else {
            0.0
        }) + frame_x
    } else {
        0.0
    };
    let computed = vec2(player_width.max(top_width), height);
    if view.tree_visible && view.shelves_visible && view.tempo.is_some() {
        computed.max(vec2(ALL_VISIBLE_MIN_WIDTH, ALL_VISIBLE_MIN_HEIGHT))
    } else {
        computed
    }
}

/// A drag of the waveform (ADR-0023): the pointer and the playhead's frame at the press, the
/// view's start then, the view's scale, and the newest frame the hand puts under the playhead.
/// The target keeps the press frame under the hand's delta; the view shifts by the same delta,
/// so dragging past the file's ends keeps moving the waveform into blank padding there.
#[derive(Clone, Copy, Debug)]
struct Grab {
    x: f32,
    frame: f64,
    /// The view's start at the press; the dragged view shifts it by the hand's delta.
    view_start: f64,
    frames_per_point: f64,
    /// The newest unclamped frame the hand puts under the playhead.
    hand: f64,
    /// The last fraction sent.
    sent: Option<f64>,
}

impl Grab {
    /// The view while grabbed: the press view shifted by the hand's frame delta, so the
    /// waveform moves with the hand past the file's ends instead of stopping there.
    fn view(&self, span: f64) -> Visible {
        Visible {
            start: self.view_start + (self.hand - self.frame),
            frames: span,
        }
    }
}

#[derive(Debug)]
struct HeldView {
    path: PathBuf,
    view: Visible,
    /// The loop `view` was last fitted to.
    fitted: Region,
}

#[derive(Default)]
struct WaveformPane {
    view: WaveView,
    /// Waveform keys typed since the last frame, applied once the waveform's width is known.
    keys: Vec<WaveKey>,
    /// While the pointer holds a loop on the waveform (Shift+primary or the right button): the
    /// range it maps onto and the last fraction sent. The range is frozen because each seek
    /// recentres the view, which would move the frame under a still pointer and seek again
    /// every frame.
    scrub: Option<(Visible, f64)>,
    /// After a scrub: the view at release and when, from which it glides back to following.
    release: Option<(Visible, f64)>,
    /// A Shift touchpad scroll gesture began over the waveform and has not ended (ADR-0025). Only
    /// backends that report scroll phases (Wayland) start one; wheels never do.
    scroll_gesture: bool,
    /// That gesture is holding a loop, so its end releases it and its loop stands the view
    /// still while it plays (ADR-0042).
    scroll_holding: bool,
    /// The loop key is down (ADR-0025).
    hold_key: bool,
    /// `Enter` went to a hold's loop and is still down; its repeats must not reach the core.
    enter_taken: bool,
    /// A pointer hold was locked in with `Enter` (ADR-0026 amendment): it stays inert until the
    /// button is released, as the loop key's does after its lock-in.
    pointer_taken: bool,
    /// A scroll hold was locked in with `Enter` (ADR-0026 amendment): it stays inert until the
    /// fingers lift.
    scroll_taken: bool,
    /// The range shown while a hold's loop or a loop shorter than the view plays; following the
    /// looping playhead would shift the waveform back at every wrap.
    held_view: Option<HeldView>,
    /// The waveform is grabbed by a drag (ADR-0023).
    grab: Option<Grab>,
    /// A plain touchpad scroll gesture began over the waveform and has not ended; its horizontal
    /// steps grab, once one arrives.
    scroll_grab: bool,
    /// That gesture has grabbed the waveform, so its end lets go.
    scroll_grabbing: bool,
    /// The scroll grab's anchor: the hand and the view start when the fingers grabbed, so the
    /// view shifts by the hand's delta without jumping (ADR-0042).
    scroll_anchor: Option<(f64, f64)>,
    mid: MidCache,
    picture: Picture,
    spectro: SpectroCache,
    spectro_picture: SpectroPicture,
    playhead: Playhead,
    minimap: Minimap,
    /// The minimap height the user set, kept while a short pane draws it shorter.
    minimap_height: f32,
    /// The rate fader's range switch (ADR-0040): false is ±25%, true is ±50%.
    rate_wide: bool,
}

/// The whole-file strip under a zoomed waveform.
#[derive(Default)]
struct Minimap {
    picture: Picture,
    /// `picture`'s columns as band stacks.
    stacks: Vec<Option<Stack>>,
    /// What `picture` was drawn for: the overview is drawn once per file, peaks and width.
    drawn: Option<(PathBuf, usize, Option<Arc<Peaks>>)>,
    /// While the pointer is held on the minimap: the last fraction sent.
    held: Option<f64>,
}

impl Minimap {
    fn update(&mut self, path: &Path, peaks: Option<&Arc<Peaks>>, total: NonZeroU64, width: usize) {
        let current = self.drawn.as_ref().is_some_and(|(p, w, drawn)| {
            p == path
                && *w == width
                && match (drawn, peaks) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
        });
        if current {
            return;
        }
        let sources = Sources {
            overview: peaks.map(Arc::as_ref),
            pcm: None,
            mid: None,
        };
        self.picture.draw(sources, whole(total), width);
        self.stacks = waveform::stacks(&self.picture.columns);
        self.drawn = Some((path.to_owned(), width, peaks.cloned()));
    }
}

impl WaveformPane {
    /// Keeps the view still while a hold's loop or the file's loop points play, moving it only
    /// as far as the loop needs to stay in view. A zoom refits it.
    fn hold_view(
        &mut self,
        np: &NowPlaying,
        following: Visible,
        rate: f64,
        now: f64,
        grabbed: bool,
    ) {
        // The loop key and a Shift+scroll hold both stand the view still, so the cursor moves
        // within the loop instead of the waveform shifting under it at every wrap (ADR-0042).
        let held_loop = np.hold.filter(|_| self.hold_key || self.scroll_holding);
        // The position is approximate, so it may lie just outside the loop.
        let around = SNAP_SECONDS * rate;
        let at = np.position.0 as f64;
        let points = np.loop_region.filter(|r| {
            !grabbed
                && r.frames() as f64 <= following.frames
                && at >= r.start().0 as f64 - around
                && at <= r.end().0 as f64 + around
        });
        let last = self.held_view.take().filter(|held| held.path == np.path);
        let Some(region) = held_loop.or(points) else {
            if let Some(held) = last.filter(|_| !self.hold_key) {
                self.release = Some((held.view, now));
            }
            return;
        };
        let fit = |view: Visible| view.showing(region.start().0 as f64, region.end().0 as f64);
        let view = match last {
            Some(held) if held.view.frames == following.frames => {
                if held.fitted == region {
                    held.view
                } else {
                    fit(held.view)
                }
            }
            _ if held_loop.is_some() => following,
            _ => fit(following),
        };
        self.held_view = Some(HeldView {
            path: np.path.clone(),
            view,
            fitted: region,
        });
    }
}

fn whole(total: NonZeroU64) -> Visible {
    Visible {
        start: 0.0,
        frames: total.get() as f64,
    }
}

impl Frontend {
    /// Loads the layout and waveform slices from the shared state store (ADR-0036); a missing or
    /// unreadable slice falls back to the default with a warning.
    pub(crate) fn new(app: Box<dyn AppHandle>, theme: Theme, state: Arc<dyn StateStore>) -> Self {
        let (layout, zoom, legacy_files_height) = crate::initial_state(&state);
        let minimap_height = layout.minimap_height;
        Self {
            app,
            theme,
            layout,
            zoom,
            state,
            modifiers: Modifiers::NONE,
            tree: ListScroll::default(),
            shelves: ListScroll::default(),
            page_size: None,
            legacy_files_height,
            prev_available: None,
            prev_browser_height: None,
            last_min_size: None,
            files_rect: None,
            shelves_rect: None,
            tempo_rect: None,
            player_rect: None,
            waveform: WaveformPane {
                view: WaveView::new(zoom),
                minimap_height,
                ..WaveformPane::default()
            },
        }
    }

    /// Saves the layout slice on change; the adapter debounces the disk write (ADR-0036).
    fn save_layout(&self) {
        if let Err(e) = self.state.save_slice(&StateKey::Layout, &self.layout) {
            log::warn!("cannot save the pane layout: {e}");
        }
    }

    /// Saves the waveform slice on change, like [`Frontend::save_layout`].
    fn save_waveform(&self) {
        if let Err(e) = self.state.save_slice(&StateKey::Waveform, &self.zoom) {
            log::warn!("cannot save the waveform zoom: {e}");
        }
    }

    /// Removes keyboard events before egui sees them and dispatches their translation. Runs
    /// event by event so that text typed right after `s` already lands in the picker. Zoom keys
    /// typed while no modal is open stay in the frontend.
    pub(crate) fn take_keyboard(&mut self, events: &mut Vec<Event>) {
        events.retain_mut(|event| {
            match event {
                Event::ModifiersChanged(m) | Event::Key { modifiers: m, .. } => {
                    self.modifiers = *m;
                }
                _ => {}
            }
            self.loop_key(event);
            let view = self.app.view();
            let text_mode = matches!(view.modal, Some(Modal::ShelfPicker { .. }))
                || view.search.focused
                || view.command.focused;
            // The tempo pane is not a text entry and not a modal: browsing stays true while
            // it holds focus, so the wave and hold keys keep working; its own keys resolve
            // in the app's pane context.
            let browsing = view.modal.is_none()
                && view.help.is_none()
                && !view.search.focused
                && !view.command.focused;
            let looping = view
                .now_playing
                .as_ref()
                .is_some_and(|np| np.hold.is_some());
            if browsing
                && self.waveform.hold_key
                && looping
                && let Some(nudge) = nudge_key(event)
            {
                self.waveform.keys.push(nudge);
                return false;
            }
            if self.take_enter(event, browsing, looping) {
                return false;
            }
            if browsing && let Event::Text(text) = event {
                let (keys, rest) = split_wave_keys(text);
                self.waveform.keys.extend(keys);
                *text = rest;
            }
            match route(event, self.modifiers, text_mode) {
                Route::Egui => true,
                Route::Core(inputs) => {
                    inputs.into_iter().for_each(|i| self.app.dispatch(i));
                    false
                }
            }
        });
    }

    /// `Enter` while a hold is active keeps its loop (ADR-0026): the held region becomes the
    /// file's loop points and loop mode switches on, and the press never reaches the core,
    /// where it would restart the file. Returns whether the event was taken from the core. A
    /// pointer or scroll hold stays inert after the lock-in until it ends, as the loop key's
    /// does.
    ///
    /// The lock-in is unconditional while a hold gesture is active (ADR-0026). Modified
    /// `Enter` (ctrl or alt held) yields to the keymap first, so ctrl+Return reaches the
    /// global-while-visible apply binding even during a hold. Repeats of an already-taken
    /// press stay swallowed in any focus state. Otherwise the press falls through to the
    /// keymap.
    fn take_enter(&mut self, event: &Event, browsing: bool, looping: bool) -> bool {
        match event {
            Event::Key {
                key: egui::Key::Enter,
                pressed: true,
                modifiers,
                ..
            } => {
                // Modified Enter yields to the keymap immediately: ctrl+Return is the apply
                // binding and must not be swallowed by the hold lock-in.
                if modifiers.ctrl || modifiers.alt {
                    return false;
                }
                // Repeats of an already-taken press stay swallowed in any focus state.
                if self.waveform.enter_taken {
                    return true;
                }
                let holding = self.waveform.hold_key
                    || self.waveform.scrub.is_some()
                    || self.waveform.scroll_holding
                    || self.waveform.pointer_taken
                    || self.waveform.scroll_taken;
                // The lock-in is unconditional while a hold is active (ADR-0026): Enter
                // never reaches the core.
                if browsing && holding {
                    self.waveform.enter_taken = true;
                    if looping {
                        self.app.dispatch(Input::Action(Action::LoopHeld));
                        if !self.waveform.hold_key {
                            self.waveform.pointer_taken = self.waveform.scrub.is_some();
                            self.waveform.scroll_taken = self.waveform.scroll_holding;
                        }
                    }
                    return true;
                }
                // No hold active: the press falls through to the keymap.
                false
            }
            Event::Key {
                key: egui::Key::Enter,
                ..
            } => {
                self.waveform.enter_taken = false;
                false
            }
            Event::WindowFocused(false) => {
                self.waveform.enter_taken = false;
                self.waveform.pointer_taken = false;
                self.waveform.scroll_taken = false;
                false
            }
            _ => false,
        }
    }

    /// Loops from the playhead while `h` is down. egui marks key repeats only after this hook, so
    /// presses while it is down already are ignored here. Losing the window's focus lets go, as
    /// the release may then never arrive. The app keymap leaves `h` unbound to avoid double dispatch.
    fn loop_key(&mut self, event: &Event) {
        let down = match event {
            Event::Key {
                key: egui::Key::H,
                pressed,
                modifiers,
                ..
            } => {
                let view = self.app.view();
                let free = modifiers.is_none()
                    && view.modal.is_none()
                    && view.help.is_none()
                    && !view.search.focused
                    && !view.command.focused;
                *pressed && (self.waveform.hold_key || free)
            }
            Event::WindowFocused(false) => false,
            _ => return,
        };
        if down != self.waveform.hold_key {
            self.waveform.hold_key = down;
            self.app.dispatch(Input::Action(if down {
                Action::HoldFromPlayhead
            } else {
                Action::ScrubRelease
            }));
        }
    }

    /// Runs once per pass before `show`. A window closed by the platform becomes
    /// `Action::Quit`, so the core saves its settings before the process exits.
    pub(crate) fn logic(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.app.should_quit() {
            self.app.dispatch(Input::Action(Action::Quit));
        }
        self.app.tick();
    }

    pub(crate) fn show(&mut self, ui: &mut Ui) {
        let mut out = Vec::new();
        let view = self.app.view();
        let animating = view.animating;

        let status =
            Panel::bottom("status").show(ui, |ui| status_bar(ui, &self.theme, view, &mut out));
        // The adaptive minimum window size (ADR-0047 amendment): while panes are hidden
        // the window may shrink, so the OS-enforced minimum follows the visible views
        // instead of staying at the static fallback (which only applies before the first
        // frame). Sent only when the requirement changes; when it grows beyond the current
        // window the OS enforces it — no resize command is sent here.
        let status_height = status.response.rect.height();
        let frame = egui::Frame::central_panel(ui.style());
        let frame_x = (frame.inner_margin.left + frame.inner_margin.right) as f32;
        let min_size = min_window_size(view, status_height, frame_x);
        if self.last_min_size.is_none_or(|last| {
            (last.x - min_size.x).abs() > 0.5 || (last.y - min_size.y).abs() > 0.5
        }) {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::MinInnerSize(min_size));
            self.last_min_size = Some(min_size);
        }
        // The height below the status bar, shared by the top region and the player region
        // (measured here, after the status panel has been shown).
        let available = ui.available_rect_before_wrap().height();
        // The player region is the main element (ADR-0047 amendment): its height is the
        // persisted, dragged quantity and the file browser fills whatever is left. The
        // player keeps its stored size across window resizes — the browser absorbs them,
        // yielding first down to its own minimum before the player gives way, and only
        // transiently: a resize clamp never overwrites the stored height, so growing the
        // window back restores the user's size.
        let player_max = (available - Layout::FILES_MIN_HEIGHT).max(Layout::PLAYER_MIN_HEIGHT);
        // No persisted player height yet: migrate a legacy browser height (the player gets
        // what the browser left) or start at the default. Resolved here every frame until
        // the first save persists it.
        let player_height = match self.layout.player_height {
            Some(height) => height,
            None => {
                let player = self
                    .legacy_files_height
                    .map(|files| available - files)
                    .unwrap_or(Layout::PLAYER_DEFAULT_HEIGHT);
                self.legacy_files_height = None;
                player.clamp(Layout::PLAYER_MIN_HEIGHT, player_max).round()
            }
        };
        let player_effective = player_height.clamp(Layout::PLAYER_MIN_HEIGHT, player_max);
        let browser_height = (available - player_effective).max(0.0);
        // The browser panel's own drag range: down to its minimum (the player growing to
        // fill) and up to what leaves the player its minimum.
        let files_range = Layout::FILES_MIN_HEIGHT
            ..=(available - Layout::PLAYER_MIN_HEIGHT).max(Layout::FILES_MIN_HEIGHT);
        // The top region holds the file browser and the shelves pane side by side: files
        // on the left taking the remaining width, shelves pinned right at its 300pt width,
        // and a lone visible pane filling the region. It renders whenever either view is
        // shown; its bottom-edge drag sets the PLAYER height (the browser fills the rest),
        // and the player region below spans the full width and grows into the freed space
        // while the region is hidden. The search input lives inside the files split, so
        // hiding that view hides it too. Side panels default to a 2 px vertical margin;
        // the central panel uses 8 px all round.
        let mut files_pitch = None;
        self.files_rect = None;
        self.shelves_rect = None;
        let mut shown_browser_height = None;
        if view.tree_visible || view.shelves_visible {
            // egui persists a panel's size in its own memory and would keep the browser at
            // its previous size across window resizes; overwrite it with the computed
            // height so the player keeps its stored size and the browser absorbs the
            // resize. A drag still wins: the panel derives a dragged size from the
            // pointer position, not from the stored state.
            let panel_id = ui.scope_id().with_salt(egui::IdSalt::new("browser"));
            let mut state_rect = ui.available_rect_before_wrap();
            state_rect.set_height(browser_height);
            ui.ctx().data_mut(|d| {
                d.insert_persisted(
                    panel_id,
                    egui::PanelState {
                        outer_rect: state_rect,
                    },
                )
            });
            let shown = Panel::top("browser")
                .frame(egui::Frame::central_panel(ui.style()))
                .resizable(true)
                .default_size(browser_height)
                .size_range(files_range)
                .show(ui, |ui| {
                    let area = ui.available_rect_before_wrap();
                    // Shelves is pinned right at its width while the files split shares the
                    // region; a lone visible pane fills the region's width.
                    let shelves_w = if view.shelves_visible {
                        if view.tree_visible {
                            SHELVES_WIDTH.min(area.width())
                        } else {
                            area.width()
                        }
                    } else {
                        0.0
                    };
                    if view.tree_visible {
                        let rect = Rect::from_min_max(
                            area.min,
                            pos2(
                                area.left() + (area.width() - shelves_w).max(0.0),
                                area.bottom(),
                            ),
                        );
                        let mut files_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(rect)
                                .layout(egui::Layout::top_down(egui::Align::Min))
                                .id_salt("files"),
                        );
                        files_ui.shrink_clip_rect(rect);
                        files_pitch = Some(tree_pane(
                            &mut files_ui,
                            &self.theme,
                            view,
                            &mut self.tree,
                            &mut out,
                        ));
                        self.files_rect = Some(rect);
                    }
                    if view.shelves_visible {
                        let rect = Rect::from_min_max(
                            pos2(area.right() - shelves_w, area.top()),
                            area.max,
                        );
                        let mut shelves_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(rect)
                                .layout(egui::Layout::top_down(egui::Align::Min))
                                .id_salt("shelves"),
                        );
                        shelves_ui.shrink_clip_rect(rect);
                        shelves_pane(&mut shelves_ui, view, &mut self.shelves, &mut out);
                        self.shelves_rect = Some(rect);
                    }
                    // Child uis do not grow their parent: expand the panel's content ui to
                    // the allotted area so the region keeps its set height and the splits'
                    // scroll areas fill it, instead of the frame shrinking to the content.
                    ui.expand_to_include_rect(area);
                });
            shown_browser_height = Some(shown.response.rect.height());
        }
        // Persist the player height only on an explicit drag of the split: the shown
        // browser height changed while the available height did not. A changed available
        // height is a window resize, whose transient clamps must not overwrite the stored
        // player height — growing the window back restores it.
        let mut dragged_player_height = None;
        if let Some(shown) = shown_browser_height {
            if let (Some(prev_available), Some(prev_shown)) =
                (self.prev_available, self.prev_browser_height)
            {
                let resized = (prev_available - available).abs() > 0.5;
                let dragged = (prev_shown - shown).abs() > 0.5;
                if !resized && dragged {
                    dragged_player_height = Some(
                        (available - shown)
                            .round()
                            .clamp(Layout::PLAYER_MIN_HEIGHT, Layout::PLAYER_HEIGHT_SANITY_MAX),
                    );
                }
            }
            self.prev_browser_height = Some(shown);
        } else {
            self.prev_browser_height = None;
        }
        self.prev_available = Some(available);
        // The player region is the invariant central view (ADR-0047): the transport
        // content, with the tempo functions as a toggleable column split off its left
        // edge. The column's width comes from the layout slice; dragging the gap between
        // it and the transport sets it, persisted like the minimap height. A manual
        // split rather than a child panel: panel content wider than the panel grows the
        // panel (egui stores the grown rect), so the column would ratchet wider whenever
        // a reading overflowed instead of keeping the width the user set.
        let mut tempo_width = self.layout.tempo_width;
        self.tempo_rect = None;
        let shown = CentralPanel::default().show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            let mut rest = area;
            if let Some(tempo) = &view.tempo {
                let width = tempo_width
                    .clamp(*Layout::TEMPO_WIDTHS.start(), *Layout::TEMPO_WIDTHS.end())
                    .min(
                        (area.width() - TEMPO_SPLIT_GAP - MIN_TRANSPORT_WIDTH)
                            .max(*Layout::TEMPO_WIDTHS.start()),
                    );
                let column = Rect::from_min_max(area.min, pos2(area.left() + width, area.bottom()));
                self.tempo_rect = Some(column);
                let mut column_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(column)
                        .layout(egui::Layout::top_down(egui::Align::Min))
                        .id_salt("tempo-column"),
                );
                // Content wider or taller than the column clips instead of growing it.
                column_ui.shrink_clip_rect(column);
                pane_frame(&column_ui, view.focus == Pane::Tempo).show(&mut column_ui, |ui| {
                    tempo_pane(ui, &self.theme, tempo, &mut out)
                });
                // The handle lives in the gap, so it never fights the column's scroll
                // bar for the pointer.
                let gap = Rect::from_min_max(
                    pos2(column.right(), area.top()),
                    pos2(column.right() + TEMPO_SPLIT_GAP, area.bottom()),
                );
                let handle = ui.interact(gap, Id::unique(TEMPO_SPLIT_ID), Sense::drag());
                if handle.hovered() || handle.dragged() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
                if handle.dragged() {
                    tempo_width = (tempo_width + handle.drag_delta().x)
                        .clamp(*Layout::TEMPO_WIDTHS.start(), *Layout::TEMPO_WIDTHS.end());
                }
                rest = Rect::from_min_max(
                    pos2(column.right() + TEMPO_SPLIT_GAP, area.top()),
                    area.max,
                );
            }
            let mut transport_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rest)
                    .layout(egui::Layout::top_down(egui::Align::Min))
                    .id_salt("transport"),
            );
            transport_ui.shrink_clip_rect(rest);
            transport(
                &mut transport_ui,
                &self.theme,
                view,
                &mut self.waveform,
                &mut out,
            );
        });
        // The player region's outer rect (frame included), recorded for tests: its height
        // is the space below the status bar minus the top region's height.
        self.player_rect = Some(shown.response.rect);
        modals(ui, &self.theme, view);

        let layout = Layout {
            files_height: None,
            player_height: dragged_player_height.or(Some(player_height)),
            tempo_width: tempo_width.round(),
            minimap_height: self.waveform.minimap_height.round(),
            waveform_pane_height: None,
        };
        if layout != self.layout {
            self.layout = layout;
            self.save_layout();
        }
        let zoom = self.waveform.view.saved();
        if zoom != self.zoom {
            self.zoom = zoom;
            self.save_waveform();
        }

        // The page size follows the files split's list: while that view is hidden no pitch
        // is measured and the last reported size stands.
        if let Some(pitch) = files_pitch {
            let page = self.tree.rows_visible(pitch);
            if self.tree.viewport > 0.0 && self.page_size != Some(page) {
                self.page_size = Some(page);
                out.push(Input::Action(Action::SetPageSize(page)));
            }
        }

        let ctx = ui.ctx().clone();
        if !out.is_empty() {
            out.into_iter().for_each(|i| self.app.dispatch(i));
            ctx.request_repaint();
        }
        if animating {
            ctx.request_repaint();
        }
        if self.app.should_quit() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl eframe::App for Frontend {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.take_keyboard(&mut raw_input.events);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.logic(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn on_exit(&mut self) {
        self.app.close();
    }
}

fn pane_frame(ui: &Ui, focused: bool) -> egui::Frame {
    let visuals = ui.visuals();
    let stroke = if focused {
        Stroke::new(1.5, visuals.selection.bg_fill)
    } else {
        Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color)
    };
    egui::Frame::group(ui.style()).stroke(stroke)
}

/// Draws a virtualised list and returns its row pitch. Clicks become `SelectRow`, double-clicks
/// `Activate`. `paint_row` receives the row's text color and its background fill; the background
/// is painted here for every row so the badges' mask color is exactly what is beneath them, on
/// the cursor row and off it.
fn list<T>(
    ui: &mut Ui,
    pane: Pane,
    rows: &ListView<T>,
    focused: bool,
    scroll: &mut ListScroll,
    out: &mut Vec<Input>,
    paint_row: impl Fn(&Ui, Rect, &T, Color32, Color32),
) -> f32 {
    let pitch = (ui.text_style_height(&TextStyle::Body) + 4.0).max(scroll.min_pitch);
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut area = ScrollArea::vertical().id_salt(pane).auto_shrink(false);
    if let Some(offset) = scroll.target(rows.cursor, rows.rows.len(), pitch) {
        area = area.vertical_scroll_offset(offset);
    }
    let output = area.show_rows(ui, pitch, rows.rows.len(), |ui, range| {
        for index in range {
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), pitch), Sense::hover());
            let response = ui.interact(rect, row_id(pane, index), Sense::click());
            let visuals = ui.visuals();
            let mut color = visuals.text_color();
            let row_bg = if rows.cursor == Some(index) {
                if focused {
                    color = visuals.selection.stroke.color;
                    visuals.selection.bg_fill
                } else {
                    visuals.widgets.inactive.weak_bg_fill
                }
            } else {
                visuals.panel_fill
            };
            ui.painter().rect_filled(rect, 2.0, row_bg);
            paint_row(ui, rect, &rows.rows[index], color, row_bg);
            if response.double_clicked() {
                out.push(Input::Action(Action::Activate));
            } else if response.clicked() {
                // The row is under the pointer already; scrolling it away would misplace a
                // second click.
                scroll.followed = Some(index);
                out.push(Input::Action(Action::SelectRow { pane, index }));
            }
        }
    });
    scroll.offset = output.state.clamped_offset().y;
    scroll.viewport = output.inner_rect.height();
    pitch
}

/// The common vertical text shift for a pill font: how far the cap band — digits and
/// capitals, what pill text is mostly made of — sits from the line box center, measured
/// from a no-descender reference layout in that font at the current pixel density. Every
/// pill of the same font gets the same shift, so baselines stay aligned across pills
/// while the cap band reads centered; descenders keep their natural hang below it. The
/// shift is needed because egui snaps baselines to whole pixels, which can put the line
/// box center up to ~1.5pt off the cap band depending on font size and pixel density.
fn text_shift(ui: &Ui, font: &FontId) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap("0".to_owned(), font.clone(), Color32::WHITE);
    galley.mesh_bounds.center().y - galley.rect.center().y
}

/// The pill's height: enough for the galley's ink plus [`PILL_PAD_Y`] around the shifted
/// text position ([`text_shift`]), at least `min_height`.
fn pill_height(galley: &egui::Galley, min_height: f32, shift: f32) -> f32 {
    let logical_y = galley.rect.center().y + shift;
    let mesh = galley.mesh_bounds;
    let half_height = (min_height / 2.0)
        .max(logical_y - mesh.top() + PILL_PAD_Y)
        .max(mesh.bottom() - logical_y + PILL_PAD_Y)
        .max(galley.rect.height() / 2.0 + PILL_PAD_Y);
    half_height * 2.0
}

#[derive(Clone)]
struct PillStyle {
    theme: Theme,
    font: FontId,
    /// The common [`text_shift`] for this font, applied to every pill painted with it.
    text_shift: f32,
    widths: [f32; 3],
    indexing_width: f32,
    file_width: f32,
    file_name_width: f32,
    height: f32,
}

impl PillStyle {
    fn new(ui: &Ui, theme: &Theme) -> Self {
        let painter = ui.painter();
        let font = theme.pill_font_id();
        let text_shift = text_shift(ui, &font);
        let measure =
            |text: &str| painter.layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE);
        let samples = [
            measure(format::PILL_RANGE_SAMPLE),
            measure(format::PILL_AVG_SAMPLE),
            measure(format::PILL_STDDEV_SAMPLE),
            measure(format::PILL_INDEXING),
            measure(format::PILL_FILE_SAMPLE),
            measure(format::PILL_FILE_NAME_SAMPLE),
        ];
        let height = samples.iter().fold(0.0_f32, |height, sample| {
            height.max(pill_height(sample, 0.0, text_shift))
        });
        Self {
            theme: theme.clone(),
            font,
            text_shift,
            widths: [
                samples[0].mesh_bounds.width() + 2.0 * PILL_PAD_X,
                samples[1].mesh_bounds.width() + 2.0 * PILL_PAD_X,
                samples[2].mesh_bounds.width() + 2.0 * PILL_PAD_X,
            ],
            indexing_width: samples[3].mesh_bounds.width() + 2.0 * PILL_PAD_X,
            file_width: samples[4].mesh_bounds.width() + 2.0 * PILL_PAD_X,
            file_name_width: samples[5].mesh_bounds.width() + 2.0 * PILL_PAD_X,
            height,
        }
    }

    fn min_pitch(&self) -> f32 {
        self.height + 2.0
    }

    /// The badge fill as an opaque shade: the tint at [`PILL_FILL`] over the theme's base
    /// color, which `install` writes as the panel background every list row sits on. A badge
    /// reads the same on the cursor row as on a plain one instead of blending with the
    /// selection color beneath it.
    fn badge_fill(&self, tint: Color32) -> Color32 {
        self.theme
            .color(ColorName::Base)
            .lerp_to_gamma(tint, PILL_FILL)
    }
}

fn tree_pane(
    ui: &mut Ui,
    theme: &Theme,
    view: &ViewModel,
    scroll: &mut ListScroll,
    out: &mut Vec<Input>,
) -> f32 {
    let focused = view.focus == Pane::Tree;
    pane_frame(ui, focused)
        .show(ui, |ui| {
            search_box(ui, theme, view, out);
            ui.label(RichText::new(format!("root: {}", view.root.display())).strong());
            if view.tree.rows.is_empty() {
                ui.weak("No directories or audio files here.");
            }
            let pills = PillStyle::new(ui, theme);
            scroll.min_pitch = pills.min_pitch();
            list(
                ui,
                Pane::Tree,
                &view.tree,
                focused,
                scroll,
                out,
                move |ui, rect, row, color, row_bg| {
                    paint_tree_row(ui, &pills, rect, row, color, row_bg);
                },
            )
        })
        .inner
}

/// The search input above the file list (ADR-0046). The core owns the term and the focus, so
/// this only paints them and turns a click anywhere in the bar into `FocusSearch`; typing
/// reaches the core through its key routing, not an egui text widget. The bar stretches across
/// the pane: the frame hugs its content, so the row is padded out to the available width.
fn search_box(ui: &mut Ui, theme: &Theme, view: &ViewModel, out: &mut Vec<Input>) {
    let focused = view.search.focused;
    let inner = pane_frame(ui, focused).show(ui, |ui| {
        ui.horizontal(|ui| {
            let (text, weak) = match (focused, view.search.term.is_empty()) {
                (true, true) => ("type to filter…".to_owned(), true),
                (true, false) => (fit_search_prompt(ui, "", &view.search.term, "_"), false),
                (false, true) => ("/ search files".to_owned(), true),
                (false, false) => (fit_search_prompt(ui, "", &view.search.term, ""), false),
            };
            let color = if weak {
                ui.visuals().weak_text_color()
            } else {
                ui.visuals().text_color()
            };
            let response = ui.add(
                egui::Label::new(RichText::new(text).monospace().color(color))
                    .sense(egui::Sense::click()),
            );
            let (_, rest) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), response.rect.height()),
                egui::Sense::click(),
            );
            if response.clicked() || rest.clicked() {
                out.push(Input::Action(Action::FocusSearch));
            }
        });
    });
    // Shortcut tooltip while the input holds keyboard focus with an empty term (ADR-0046):
    // the first typed character hides it. Driven by the view state, so Enter, Esc and
    // click-away dismiss it together with the focus; non-interactable so clicks pass through
    // to the rows beneath.
    if focused && view.search.term.is_empty() && !view.search_hints.is_empty() {
        let bar = inner.response.rect;
        egui::Area::new(egui::Id::unique("search_hints"))
            .order(egui::Order::Tooltip)
            .constrain(true)
            .interactable(false)
            .anchor(
                egui::Align2::LEFT_TOP,
                egui::vec2(bar.left(), bar.bottom() + 4.0),
            )
            .show(ui.ctx(), |ui| {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().panel_fill)
                    .show(ui, |ui| {
                        for (keys, description) in &view.search_hints {
                            ui.horizontal(|ui| {
                                key_pill(ui, theme, keys);
                                ui.label(description);
                            });
                        }
                    });
            });
    }
}

fn paint_tree_row(
    ui: &Ui,
    pills: &PillStyle,
    rect: Rect,
    row: &TreeRow,
    color: Color32,
    row_bg: Color32,
) {
    let font = TextStyle::Body.resolve(ui.style());
    let left = rect.left() + 4.0 + INDENT * f32::from(row.depth);
    let marker = match (row.kind, row.expanded) {
        (EntryKind::Dir, true) => glyph::EXPANDED,
        (EntryKind::Dir, false) => glyph::COLLAPSED,
        (EntryKind::File, _) => "",
    };
    let painter = ui.painter_at(rect);
    painter.text(
        egui::pos2(left, rect.center().y),
        Align2::LEFT_CENTER,
        marker,
        font.clone(),
        color,
    );
    // Measure the trailing badges right-to-left first, so the title can be elided before
    // them instead of running underneath.
    let mut right = rect.right() - 6.0;
    let mut placed = Vec::new();
    for badge in row_badges(pills, row) {
        right -= badge.gap_before;
        let tint = pills.theme.color(badge.tint);
        let galley = painter.layout_no_wrap(badge.text.clone(), pills.font.clone(), tint);
        let width = badge
            .min_width
            .max(galley.mesh_bounds.width() + 2.0 * PILL_PAD_X);
        right -= width;
        placed.push((right, width, galley, badge.tint));
    }
    let badges_left = right;

    // The title, head-elided with a leading "…" when it would run under the badges: the fit
    // check against the badges' measured edge is the runtime overlap detection. Below the
    // ellipsis' own width there is no room for even "…", so the title is skipped; the badge
    // masks stay as a safety net either way.
    let name_x = left + INDENT;
    let max_width = (badges_left - TITLE_BADGE_GAP - name_x).max(0.0);
    let measure = |s: &str| {
        painter
            .layout_no_wrap(s.to_owned(), font.clone(), color)
            .size()
            .x
    };
    let mut name_right = name_x;
    if max_width >= measure("…") {
        let (title, tail) = elide_head(&row.name, max_width, &measure);
        let matched = row
            .matched
            .clone()
            .and_then(|m| map_matched(m, row.name.len(), tail));
        let galley = painter.layout_job(name_job_text(ui, &title, matched, font.clone(), color));
        let name =
            Align2::LEFT_CENTER.anchor_size(egui::pos2(name_x, rect.center().y), galley.size());
        painter.galley(name.min, galley, color);
        name_right = name.right();
    }
    if row.loading {
        painter.text(
            egui::pos2(name_right + 8.0, rect.center().y),
            Align2::LEFT_CENTER,
            format!("{} loading", glyph::LOADING),
            font.clone(),
            ui.visuals().weak_text_color(),
        );
    }

    for (x_left, width, galley, tint) in placed {
        let height = pill_height(&galley, pills.height, pills.text_shift);
        let badge_rect = Rect::from_min_size(
            egui::pos2(x_left, rect.center().y - height / 2.0),
            egui::vec2(width, height),
        );
        paint_badge(ui, pills, rect, badge_rect, &galley, tint, row_bg);
    }
}

/// One trailing badge of a tree row: text, tint, minimum width, and the gap before it
/// (towards the previously placed, rightward badge).
struct RowBadge {
    text: String,
    tint: ColorName,
    min_width: f32,
    gap_before: f32,
}

/// The row's trailing badges in paint order (rightmost first) with their gaps: 4pt within
/// a group, 8pt between the tempo column and the shelf badges.
fn row_badges(pills: &PillStyle, row: &TreeRow) -> Vec<RowBadge> {
    let mut badges = Vec::new();
    match row.kind {
        EntryKind::File => {
            if let Some(reading) = &row.tempo
                && let Some(text) = format::file_tempo(reading)
            {
                let min_width = match reading.tempo.basis {
                    Basis::Signal => pills.file_width,
                    Basis::Name => pills.file_name_width,
                };
                badges.push(RowBadge {
                    text,
                    tint: ColorName::Sky,
                    min_width,
                    gap_before: 0.0,
                });
            }
        }
        EntryKind::Dir => {
            if let Some(tempo) = &row.folder_tempo {
                match format::folder_tempo(tempo) {
                    format::FolderPills::Indexing => badges.push(RowBadge {
                        text: format::PILL_INDEXING.to_owned(),
                        tint: ColorName::Subtext0,
                        min_width: pills.indexing_width,
                        gap_before: 0.0,
                    }),
                    format::FolderPills::Summary(texts) => {
                        for index in (0..3).rev() {
                            badges.push(RowBadge {
                                text: texts[index].clone(),
                                tint: PILL_COLORS[index],
                                min_width: pills.widths[index],
                                gap_before: if index == 2 { 0.0 } else { PILL_GAP },
                            });
                        }
                    }
                }
            }
            // Left of the tempo column so the tempo pills keep their alignment (ADR-0046).
            if let Some(count) = row.search_hits {
                badges.push(RowBadge {
                    text: format!("{count} {}", if count == 1 { "match" } else { "matches" }),
                    tint: ColorName::Teal,
                    min_width: 0.0,
                    gap_before: if badges.is_empty() { 0.0 } else { PILL_GAP },
                });
            }
        }
    }
    let tempo_gap = if badges.is_empty() { 0.0 } else { 8.0 };
    let last = row.shelves.len().saturating_sub(1);
    for (index, shelf) in row.shelves.iter().enumerate().rev() {
        badges.push(RowBadge {
            text: format!(
                "{}{}",
                glyph::SHELF_BADGE,
                format::abbreviate(shelf, BADGE_CHARS)
            ),
            tint: ColorName::Blue,
            min_width: 0.0,
            gap_before: if index == last { tempo_gap } else { PILL_GAP },
        });
    }
    badges
}

/// One badge to paint right-aligned: its text, tint and minimum width.
struct Badge<'a> {
    text: &'a str,
    tint: ColorName,
    min_width: f32,
}

/// Paint one badge into `rect`, masking the row content beneath it with the row's own
/// background — the selection color on the cursor row — grown past the pill's rounded
/// corners so no glyph peeks through, then painting the fill as an opaque shade of the tint.
fn paint_badge(
    ui: &Ui,
    style: &PillStyle,
    clip: Rect,
    rect: Rect,
    galley: &Arc<egui::Galley>,
    tint: ColorName,
    backdrop: Color32,
) {
    let color = style.theme.color(tint);
    let mask = rect.expand(PILL_MASK_PAD);
    ui.painter_at(clip)
        .rect_filled(mask, mask.height() / 2.0, backdrop);
    paint_pill_at(
        ui,
        rect,
        galley.clone(),
        color,
        style.badge_fill(color),
        style.text_shift,
    );
}

fn paint_pill(
    ui: &Ui,
    style: &PillStyle,
    clip: Rect,
    right: f32,
    badge: Badge<'_>,
    backdrop: Color32,
) -> f32 {
    let color = style.theme.color(badge.tint);
    let galley =
        ui.painter_at(clip)
            .layout_no_wrap(badge.text.to_owned(), style.font.clone(), color);
    let width = badge
        .min_width
        .max(galley.mesh_bounds.width() + 2.0 * PILL_PAD_X);
    let height = pill_height(&galley, style.height, style.text_shift);
    let rect = Rect::from_min_size(
        egui::pos2(right - width, clip.center().y - height / 2.0),
        egui::vec2(width, height),
    );
    paint_badge(ui, style, clip, rect, &galley, badge.tint, backdrop);
    rect.left()
}

/// Paint a pill into exactly `rect`, its text laid out in the pill font at `color` and its
/// rounded body filled with exactly `fill`. Optical centering uses tight bounds horizontally;
/// vertically the text takes the font's common [`text_shift`] so the cap band reads centered
/// while every pill of the font keeps the same baseline. Callers that want a translucent body
/// pass `color.linear_multiply(alpha)`.
fn paint_pill_at(
    ui: &Ui,
    rect: Rect,
    galley: Arc<egui::Galley>,
    color: Color32,
    fill: Color32,
    shift: f32,
) {
    let painter = ui.painter_at(rect);
    let bounds = galley.mesh_bounds;
    painter.rect_filled(rect, rect.height() / 2.0, fill);
    let text_pos = egui::pos2(
        rect.center().x - bounds.center().x,
        rect.center().y - galley.rect.center().y - shift,
    );
    painter.galley(text_pos, galley, color);
}

/// The tempo pane's centerpiece (ADR-0043): the estimated BPM in a pill at
/// twice the body text it replaces, tempo-sky like every BPM readout, dimmed
/// until two taps span an interval. Padding keeps the compact pills' proportion.
/// In the Ext source (ADR-0044) the pill shows the detected BPM instead, dimmed
/// while the reading's confidence is below the same floor [`format::MIN_CONFIDENCE`]
/// that hides low-confidence tempo readouts elsewhere (ADR-0033 semantics).
fn tap_bpm_pill(ui: &mut Ui, theme: &Theme, bpm: Option<f32>, dim: bool) {
    let body = ui.style().text_styles[&egui::TextStyle::Body].size;
    let size = TAP_BPM_FONT_SCALE * body.max(theme.pill_font_size.get());
    let font = theme.pill_font_id_sized(size);
    let (text, color) = match bpm {
        Some(bpm) => {
            let sky = theme.color(ColorName::Sky);
            (
                format!("{} BPM", format::bpm(bpm)),
                if dim { sky.gamma_multiply(0.45) } else { sky },
            )
        }
        None => ("—.— BPM".to_owned(), theme.color(ColorName::Subtext0)),
    };
    let shift = text_shift(ui, &font);
    let galley = ui.painter().layout_no_wrap(text, font, color);
    let pad = size / crate::theme::DEFAULT_PILL_FONT_SIZE;
    let size = vec2(
        galley.mesh_bounds.width() + 2.0 * PILL_PAD_X * pad,
        galley.rect.height() + 2.0 * PILL_PAD_Y * pad,
    );
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    paint_pill_at(
        ui,
        rect,
        galley,
        color,
        color.linear_multiply(PILL_FILL),
        shift,
    );
}

/// A keyboard shortcut mentioned in the UI: a compact pill in hotkey peach —
/// the stddev pill's color — so key hints read as keys wherever they appear.
/// The size a [`key_pill`] allocates: its text's ink width plus horizontal padding, and
/// its line height plus vertical padding.
fn key_pill_size(ui: &Ui, theme: &Theme, label: &str) -> Vec2 {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        theme.pill_font_id(),
        ui.visuals().text_color(),
    );
    vec2(
        galley.mesh_bounds.width() + 2.0 * PILL_PAD_X,
        galley.rect.height() + 2.0 * PILL_PAD_Y,
    )
}

fn key_pill(ui: &mut Ui, theme: &Theme, label: &str) {
    let color = theme.color(ColorName::Peach);
    let font = theme.pill_font_id();
    let shift = text_shift(ui, &font);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let (rect, _) = ui.allocate_exact_size(key_pill_size(ui, theme, label), Sense::hover());
    paint_pill_at(
        ui,
        rect,
        galley,
        color,
        color.linear_multiply(PILL_FILL),
        shift,
    );
}

/// The row name, with the search match inverted in the accent and underlined so it still shows
/// on the cursor row, whose fill is the accent too.
/// Head-elide `text` to fit `max_width`, keeping the tail: the first tokens disappear
/// behind a leading "…". In the tree the folder path already provides artist and album,
/// so the track name at the end is what identifies the file. Returns the text unchanged
/// (tail = whole text) when it already fits, plus the kept tail's byte length either way.
/// `measure` returns the laid-out width of a string in the title font; the fit check
/// against the trailing elements' measured edge is the runtime overlap detection.
/// (egui natively elides only at the end — `replace_last_glyph_with_overflow_character`
/// trims the last glyphs — so keeping the tail is manual.)
fn elide_head(text: &str, max_width: f32, measure: &impl Fn(&str) -> f32) -> (String, usize) {
    if measure(text) <= max_width {
        return (text.to_owned(), text.len());
    }
    let budget = (max_width - measure("…")).max(0.0);
    let bounds: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    let n = bounds.len() - 1;
    // Widths grow monotonically in the character count, so binary search fits.
    let tail = largest_fit(n, &|k| measure(&text[bounds[n - k]..]), budget);
    (
        format!("…{}", &text[bounds[n - tail]..]),
        bounds[n] - bounds[n - tail],
    )
}

/// Largest k in 0..=n with `width(k)` <= `budget`.
fn largest_fit(n: usize, width: &impl Fn(usize) -> f32, budget: f32) -> usize {
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(mid) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Map a search-match byte range through a head elision: shifted into the kept tail, or
/// dropped when it lies in the elided head. An unelided text (tail = whole text) passes
/// through unchanged.
fn map_matched(matched: Range<usize>, len: usize, tail: usize) -> Option<Range<usize>> {
    if tail == len {
        return Some(matched);
    }
    let cut = len - tail;
    (matched.start >= cut).then(|| {
        let shift = '…'.len_utf8();
        matched.start + shift - cut..matched.end + shift - cut
    })
}

fn name_job_text(
    ui: &Ui,
    text: &str,
    matched: Option<Range<usize>>,
    font: FontId,
    color: Color32,
) -> LayoutJob {
    let plain = TextFormat::simple(font, color);
    let mut job = LayoutJob::default();
    let Some(matched) = matched else {
        job.append(text, 0.0, plain);
        return job;
    };
    let selection = ui.visuals().selection;
    let hit = TextFormat {
        color: selection.stroke.color,
        background: selection.bg_fill,
        underline: Stroke::new(1.0, color),
        ..plain.clone()
    };
    job.append(&text[..matched.start], 0.0, plain.clone());
    job.append(&text[matched.clone()], 0.0, hit);
    job.append(&text[matched.end..], 0.0, plain);
    job
}

fn shelves_pane(ui: &mut Ui, view: &ViewModel, scroll: &mut ListScroll, out: &mut Vec<Input>) {
    let focused = view.focus == Pane::Shelves;
    pane_frame(ui, focused).show(ui, |ui| {
        ui.label(RichText::new("SHELVES").strong());
        if view.shelves.rows.is_empty() {
            ui.weak("No shelves yet. Press s on a file to create one.");
        }
        list(
            ui,
            Pane::Shelves,
            &view.shelves,
            focused,
            scroll,
            out,
            paint_shelf_row,
        );
    });
}

fn paint_shelf_row(ui: &Ui, rect: Rect, row: &ShelfRow, color: Color32, _row_bg: Color32) {
    let font = TextStyle::Body.resolve(ui.style());
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    match row {
        ShelfRow::Shelf {
            name,
            count,
            expanded,
            last_used,
        } => {
            let marker = if *expanded {
                glyph::EXPANDED
            } else {
                glyph::COLLAPSED
            };
            let last = if *last_used {
                format!(" {}", glyph::LAST_USED)
            } else {
                String::new()
            };
            painter.text(
                egui::pos2(rect.left() + 4.0, y),
                Align2::LEFT_CENTER,
                format!("{marker} {name}{last}"),
                font.clone(),
                color,
            );
            painter.text(
                egui::pos2(rect.right() - 6.0, y),
                Align2::RIGHT_CENTER,
                format!("({count})"),
                font,
                color,
            );
        }
        ShelfRow::Member { name, missing } => {
            let (text, color) = if *missing {
                (
                    format!("{} {name} missing", glyph::MISSING),
                    ui.visuals().warn_fg_color,
                )
            } else {
                (name.clone(), color)
            };
            painter.text(
                egui::pos2(rect.left() + 4.0 + 2.0 * INDENT, y),
                Align2::LEFT_CENTER,
                text,
                font,
                color,
            );
        }
    }
}

/// The view shown without a grab: a held range, a release glide, or following the playhead.
/// Pure; the glide's side effects (ending it, repainting) stay with the match in `transport`.
/// A new grab anchors at this view so pressing never jumps it.
fn view_without_grab(
    held: Option<Visible>,
    release: Option<(Visible, f64)>,
    following: Visible,
    now: f64,
) -> Visible {
    match (held, release) {
        (Some(held), _) => held,
        (None, Some((from, at))) => from.toward(following, (now - at) / RELEASE_GLIDE_SECONDS),
        (None, None) => following,
    }
}

/// The transport line's badge texts: one per audio property (sample rate, bit depth,
/// channels, codec), then the tempo, matching the file rows' BPM badge.
fn transport_badge_texts(np: &NowPlaying, at: u64, sync: &SyncPane) -> Vec<(String, ColorName)> {
    let mut badges: Vec<(String, ColorName)> = np
        .properties
        .as_ref()
        .map(|p| {
            format::property_badges(p)
                .into_iter()
                .map(|text| (text, ColorName::Subtext0))
                .collect()
        })
        .unwrap_or_default();
    if let Some(tempo) = format::tempo(&np.tempo, at) {
        badges.push((tempo, ColorName::Sky));
    }
    // The sync phase badge (ADR-0053): the signed phase error while following, colored by
    // the hold state — green locked, peach while correcting or pending, dim when lost.
    if let Some(ms) = sync.phase_ms {
        let tint = match sync.phase_state {
            PhaseState::Locked => ColorName::Green,
            PhaseState::Drifting | PhaseState::Aligning | PhaseState::Pending => ColorName::Peach,
            _ => ColorName::Subtext0,
        };
        badges.push((format!("sync {ms:+.0} ms"), tint));
    }
    badges
}

/// The width the transport badges occupy, so the title can be elided before them. Matches
/// transport_badges' layout: each pill is its ink plus padding, with PILL_GAP plus the
/// layout's item spacing between pills.
fn measure_transport_badges(
    ui: &Ui,
    theme: &Theme,
    np: &NowPlaying,
    at: u64,
    sync: &SyncPane,
) -> f32 {
    let pills = PillStyle::new(ui, theme);
    let badges = transport_badge_texts(np, at, sync);
    let gap = PILL_GAP + ui.spacing().item_spacing.x;
    let gaps = gap * badges.len().saturating_sub(1) as f32;
    badges
        .iter()
        .map(|(text, tint)| {
            let galley =
                ui.painter()
                    .layout_no_wrap(text.clone(), pills.font.clone(), theme.color(*tint));
            galley.mesh_bounds.width() + 2.0 * PILL_PAD_X
        })
        .sum::<f32>()
        + gaps
}

/// The transport line's right-aligned badges, painted from [`transport_badge_texts`].
fn transport_badges(ui: &mut Ui, theme: &Theme, np: &NowPlaying, at: u64, sync: &SyncPane) {
    let badges = transport_badge_texts(np, at, sync);
    if badges.is_empty() {
        return;
    }
    let pills = PillStyle::new(ui, theme);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        for (text, color) in badges.iter().rev() {
            let galley =
                ui.painter()
                    .layout_no_wrap(text.clone(), pills.font.clone(), Color32::WHITE);
            let width = galley.mesh_bounds.width() + 2.0 * PILL_PAD_X;
            let height = pill_height(&galley, pills.height, pills.text_shift);
            let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            // The measured width and height land the pill exactly on its allocation.
            paint_pill(
                ui,
                &pills,
                rect,
                rect.right(),
                Badge {
                    text,
                    tint: *color,
                    min_width: width,
                },
                ui.visuals().panel_fill,
            );
            ui.add_space(PILL_GAP);
        }
    });
}

fn transport(
    ui: &mut Ui,
    theme: &Theme,
    view: &ViewModel,
    pane: &mut WaveformPane,
    out: &mut Vec<Input>,
) {
    ui.horizontal(|ui| match &view.now_playing {
        Some(np) => {
            // Last frame's playhead: this frame's is drawn below, after this line is laid out.
            let at = pane
                .playhead
                .drawn(&np.path)
                .map_or(np.position.0, |f| f as u64);
            // Measure the trailing content first, so the title can be elided before it
            // instead of running under the position, the state glyph and the badges.
            let body = TextStyle::Body.resolve(ui.style());
            let text_color = ui.visuals().text_color();
            let position_text = format::position(np);
            let position_w = ui
                .painter()
                .layout_no_wrap(
                    position_text.clone(),
                    FontId::new(body.size, FontFamily::Monospace),
                    text_color,
                )
                .size()
                .x;
            let state_glyph = match np.state {
                PlayState::Playing => glyph::PLAYING,
                PlayState::Paused => glyph::PAUSED,
                PlayState::Stopped => glyph::STOPPED,
            };
            let glyph_w = ui
                .painter()
                .layout_no_wrap(state_glyph.to_owned(), body.clone(), text_color)
                .size()
                .x;
            let badges_w = measure_transport_badges(ui, theme, np, at, &view.sync);
            let spacing = ui.spacing().item_spacing.x;
            // Two flow gaps (title→position, position→glyph) plus slack for the badges'
            // right alignment inside the panel margin and the glyph→badges gap.
            let trailing = position_w + glyph_w + badges_w + 2.0 * spacing + 8.0;
            let title_max = (ui.available_width() - trailing).max(0.0);
            // Head-elide the title to the remaining width, keeping the track name at the
            // end; the fit check is the runtime overlap detection. Below the ellipsis' own
            // width there is no room for even "…" without pushing into the position text
            // (no mask between flow widgets), so skip the title.
            let measure = |s: &str| {
                WidgetText::from(RichText::new(s).strong())
                    .into_galley(
                        ui,
                        Some(TextWrapMode::Extend),
                        f32::INFINITY,
                        FontSelection::Default,
                    )
                    .size()
                    .x
            };
            if title_max >= measure("…") {
                let (title, _) = elide_head(&np.name, title_max, &measure);
                let alloc_w = measure(&title).min(title_max);
                ui.add_sized(
                    [alloc_w, ui.text_style_height(&TextStyle::Body)],
                    Label::new(RichText::new(title).strong()).truncate(),
                );
            }
            ui.monospace(position_text);
            ui.label(state_glyph);
            transport_badges(ui, theme, np, at, &view.sync);
        }
        None => {
            ui.weak("nothing loaded");
        }
    });

    let file = view.now_playing.as_ref().and_then(|np| {
        Some(Extent {
            frames: NonZeroU64::new(format::total_frames(np)?)?,
            rate: format::sample_rate(np).and_then(NonZeroU32::new),
        })
    });
    // Reserve the right-edge strip for the rate fader (ADR-0040).
    let width = (ui.available_width() - RATE_FADER_STRIP).max(160.0);
    let mut zooms = Vec::new();
    let mut nudge = 0.0;
    for key in std::mem::take(&mut pane.keys) {
        match key {
            WaveKey::Zoom(zoom) => zooms.push(zoom),
            WaveKey::ToggleMode => pane.view.mode = pane.view.mode.toggled(),
            WaveKey::Nudge(step) => nudge += step,
        }
    }
    let height = ui.available_height().max(WAVEFORM_MIN_HEIGHT);
    let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    // The minimap takes its room from the waveform: growing the pane would store the new height.
    // It leaves the waveform at least the minimap's minimum height; a pane too short for both at
    // their minimum shows no minimap.
    let room = height - MINIMAP_GAP - MINIMAP_MIN_HEIGHT;
    let with_minimap = room >= MINIMAP_MIN_HEIGHT;
    let strip_height = pane
        .minimap_height
        .clamp(MINIMAP_MIN_HEIGHT, room.max(MINIMAP_MIN_HEIGHT));
    let rect = if with_minimap {
        area.with_max_y(area.bottom() - MINIMAP_GAP - strip_height)
    } else {
        area
    };
    let minimap = with_minimap.then(|| {
        let rect = area.with_min_y(area.bottom() - strip_height);
        (
            rect,
            ui.interact(rect, Id::unique(MINIMAP_ID), Sense::click_and_drag()),
        )
    });
    let response = ui.interact(rect, Id::unique(WAVEFORM_ID), Sense::click_and_drag());
    if with_minimap {
        let gap = area
            .with_min_y(rect.bottom())
            .with_max_y(rect.bottom() + MINIMAP_GAP);
        let handle = ui.interact(gap, Id::unique(MINIMAP_RESIZE_ID), Sense::drag());
        if handle.hovered() || handle.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        }
        if handle.dragged() {
            let max = room.min(*Layout::MINIMAP_HEIGHTS.end());
            pane.minimap_height =
                (strip_height - handle.drag_delta().y).clamp(MINIMAP_MIN_HEIGHT, max);
        }
    }
    let visuals = ui.visuals();
    let colors = waveform::Colors {
        wave: visuals.selection.bg_fill,
        playhead: visuals.strong_text_color(),
        background: visuals.extreme_bg_color,
        text: visuals.weak_text_color(),
        font: TextStyle::Body.resolve(ui.style()),
        window: visuals.text_color(),
        beat: waveform::BEAT_COLOR,
    };
    let (Some(np), Some(file)) = (view.now_playing.as_ref(), file) else {
        match view.now_playing {
            Some(_) => waveform::paint(ui.painter(), rect, None, Columns::Extremes, None, &colors),
            None => {
                ui.painter().rect_filled(rect, 2.0, colors.background);
            }
        }
        if let Some((strip, _)) = &minimap {
            ui.painter().rect_filled(*strip, 2.0, colors.background);
        }
        return;
    };
    let total = file.frames;
    let reading = Reading {
        frame: np.position.0 as f64,
        rate: f64::from(np.sample_rate.unwrap_or(1)),
        // The drawn playhead advances at the manual rate (ADR-0040) while playing, so it
        // stays with the heard audio; the scrubbing override below still draws it as read.
        speed: if np.state == PlayState::Playing {
            f64::from(np.rate)
        } else {
            0.0
        },
        total: total.get() as f64,
    };
    let now = ui.input(|i| i.time);
    let minimap_held = minimap
        .as_ref()
        .is_some_and(|(_, r)| r.is_pointer_button_down_on());
    let grabbed = pane.grab.is_some() || pane.scroll_grabbing || np.scrubbing;
    // The playhead takes a jump this short for clock noise.
    let short_loop = np
        .loop_region
        .is_some_and(|r| (r.frames() as f64) < 2.0 * SNAP_SECONDS * reading.rate);
    let holding = pane.scroll_holding || pane.hold_key || short_loop;
    if response.is_pointer_button_down_on() || minimap_held || holding || grabbed {
        // Every scrub step is a seek; smoothing would treat small ones as clock noise.
        pane.playhead = Playhead::default();
    }
    let position = pane.playhead.at(&np.path, reading, now);

    let over = response.contains_pointer();
    let share = pane.view.visible(position, file, width).frames / total.get() as f64;
    let was_grabbing = pane.scroll_grabbing;
    ui.input(|i| {
        for event in &i.events {
            let phase = match event {
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    phase,
                    ..
                } => Some(*phase),
                _ => None,
            };
            if over && phase == Some(TouchPhase::Start) {
                let shift = matches!(event, Event::MouseWheel { modifiers, .. } if modifiers.shift);
                pane.scroll_gesture = shift;
                pane.scroll_grab = !shift;
                pane.scroll_taken = false;
            }
            if over && let Some(gesture) = wave_gesture(event, width, share as f32) {
                match gesture {
                    Gesture::Zoom(factor) => zooms.push(Zoom::By(factor)),
                    Gesture::Seek(Action::SeekByWidthFraction(w)) if pane.scroll_gesture => {
                        // A locked-in hold stays inert until the fingers lift (ADR-0026 amendment).
                        if !pane.scroll_taken {
                            out.push(Input::Action(Action::ScrubScroll(w)));
                            pane.scroll_holding = true;
                        }
                    }
                    Gesture::Seek(Action::SeekByWidthFraction(w)) if pane.scroll_grab => {
                        out.push(Input::Action(Action::RubberBy(w)));
                        pane.scroll_grabbing = true;
                    }
                    Gesture::Seek(action) => out.push(Input::Action(action)),
                }
            }
            if matches!(phase, Some(TouchPhase::End | TouchPhase::Cancel)) {
                if pane.scroll_holding {
                    out.push(Input::Action(Action::ScrubRelease));
                }
                if pane.scroll_grabbing {
                    out.push(Input::Action(Action::RubberRelease));
                }
                pane.scroll_gesture = false;
                pane.scroll_holding = false;
                pane.scroll_grab = false;
                pane.scroll_grabbing = false;
                pane.scroll_taken = false;
            }
        }
    });
    for zoom in zooms {
        pane.view.zoom(zoom, file, width);
    }
    // Unless in loop mode the view centres on the playhead: the cursor stays at the centre and
    // the file pads with blank past its ends. In loop mode it follows clamped, so a loop can
    // stand still and the cursor move within it.
    let following = if view.looping {
        pane.view.visible(position, file, width)
    } else {
        pane.view.centred(position, file, width)
    };
    if was_grabbing && !pane.scroll_grabbing {
        // The fingers let go of a scroll grab: glide back from where the hand left the view,
        // as after a drag. The app still reports the hand this frame.
        if let Some(((hand0, view0), hand)) = pane.scroll_anchor.zip(np.hand) {
            pane.release = Some((
                Visible {
                    start: view0 + (hand - hand0),
                    frames: following.frames,
                },
                now,
            ));
        }
        pane.scroll_anchor = None;
    }
    pane.hold_view(np, following, reading.rate, now, grabbed);
    if pane.pointer_taken {
        // `Enter` locked the pointer hold in as the file's loop points (ADR-0026 amendment): its
        // frozen range becomes the loop's standing view, as the loop key's held view does, and
        // the gesture stays inert until the button is released.
        if np.hold.is_none()
            && let Some(region) = np.loop_region
            && let Some((held, _)) = pane.scrub.take()
        {
            pane.held_view = Some(HeldView {
                path: np.path.clone(),
                view: held,
                fitted: region,
            });
        }
        if !response.is_pointer_button_down_on() {
            pane.pointer_taken = false;
        }
    }
    let shown = pane.held_view.as_ref().map_or(following, |held| held.view);
    if nudge != 0.0 {
        let f = nudge * shown.frames / total.get() as f64;
        out.push(Input::Action(Action::NudgeHold(f)));
    }

    // The view on screen before any grab this frame; a new grab anchors at it and then shifts
    // it by the hand's frame delta, so the waveform tracks the hand through the file's ends.
    let anchor = {
        let held = pane
            .scrub
            .map(|(held, _)| held)
            .or(pane.held_view.as_ref().map(|held| held.view));
        view_without_grab(held, pane.release, following, now)
    };
    let shift = ui.input(|i| i.modifiers.shift);
    // The right button holds a loop like Shift+primary does (ADR-0025 amendment). egui's
    // interaction state is button-agnostic, so which button is down is asked of the pointer; a
    // primary press already owns the interaction through `grab` or `scrub`.
    let right = response.is_pointer_button_down_on()
        && ui.input(|i| {
            i.pointer.button_down(PointerButton::Secondary)
                && !i.pointer.button_down(PointerButton::Primary)
        });
    if response.is_pointer_button_down_on()
        && let Some(pos) = response.interact_pointer_pos()
        && (pane.grab.is_some() || (pane.scrub.is_none() && !shift && !right))
    {
        let grab = pane.grab.get_or_insert(Grab {
            x: pos.x,
            frame: position,
            view_start: anchor.start,
            frames_per_point: following.frames / f64::from(width.max(1.0)),
            hand: position,
            sent: None,
        });
        let frame = grab.frame - f64::from(pos.x - grab.x) * grab.frames_per_point;
        grab.hand = frame;
        let f = (frame / total.get() as f64).clamp(0.0, 1.0);
        if grab.sent != Some(f) {
            out.push(Input::Action(Action::RubberTo(f)));
            grab.sent = Some(f);
        }
    } else if let Some(grab) = pane.grab.take() {
        out.push(Input::Action(Action::RubberRelease));
        // The glide returns from where the hand left the view, past the file's ends included.
        pane.release = Some((grab.view(following.frames), now));
    } else if response.is_pointer_button_down_on()
        && let Some(pos) = response.interact_pointer_pos()
        && (pane.scrub.is_some() || shift || right)
        && !pane.pointer_taken
    {
        let held = pane.scrub.map_or(shown, |(held, _)| held);
        let f = held.frame_at(pos.x, rect.left(), width) / total.get() as f64;
        if pane.scrub.map(|(_, sent)| sent) != Some(f) {
            out.push(Input::Action(Action::ScrubHold(f)));
        }
        pane.scrub = Some((held, f));
    } else if !response.is_pointer_button_down_on()
        && let Some((held, _)) = pane.scrub.take()
    {
        out.push(Input::Action(Action::ScrubRelease));
        pane.release = Some((held, now));
    }
    if let Some((strip, r)) = &minimap
        && minimap_held
        && let Some(pos) = r.interact_pointer_pos()
    {
        let f = whole(total).frame_at(pos.x, strip.left(), strip.width()) / total.get() as f64;
        if pane.minimap.held != Some(f) {
            out.push(Input::Action(Action::SeekToFraction(f)));
        }
        pane.minimap.held = Some(f);
    } else {
        pane.minimap.held = None;
    }
    let held = pane
        .scrub
        .map(|(held, _)| held)
        .or(pane.held_view.as_ref().map(|held| held.view));
    let dragged = pane
        .grab
        .map(|grab| grab.view(following.frames))
        .or_else(|| {
            // A scroll grab shifts the view by the hand's delta from where the fingers grabbed,
            // so the waveform tracks them past the file's ends like a drag does (ADR-0042).
            if pane.scroll_grabbing {
                pane.scroll_anchor
                    .zip(np.hand)
                    .map(|((hand0, view0), hand)| Visible {
                        start: view0 + (hand - hand0),
                        frames: following.frames,
                    })
            } else {
                None
            }
        });
    let visible = if let Some(view) = dragged {
        view
    } else {
        // The glide's side effects, as when it is the shown view.
        if held.is_none()
            && let Some((_, at)) = pane.release
        {
            let along = (now - at) / RELEASE_GLIDE_SECONDS;
            if along >= 1.0 {
                pane.release = None;
            } else {
                ui.ctx().request_repaint();
            }
        }
        view_without_grab(held, pane.release, following, now)
    };
    if pane.scroll_grabbing && !was_grabbing {
        // The fingers just grabbed: anchor at the hand and the view on screen, so the view
        // shifts by the hand's delta without jumping.
        pane.scroll_anchor = Some((np.position.0 as f64, visible.start));
    }

    // While grabbed the playhead marks the hand's target rather than the clamped playback
    // position: the view shifts with the hand, so the line stays put on screen and comes to
    // rest over the blank padding once the target runs past the file's ends.
    let marked = pane.grab.map_or(position, |grab| grab.hand);
    let marked = if pane.grab.is_none() && pane.scroll_grabbing {
        np.hand.unwrap_or(marked)
    } else {
        marked
    };
    let playhead = visible.x_of(marked, rect.left(), width);
    match pane.view.mode {
        WaveMode::Waveform => {
            if pane.mid.update(&np.path, np.pcm.as_ref(), MID_BUDGET) {
                ui.ctx().request_repaint();
            }
            let sources = Sources {
                overview: np.peaks.as_deref(),
                pcm: np.pcm.as_ref(),
                mid: pane.mid.level(),
            };
            pane.picture.draw(sources, visible, width.max(0.0) as usize);
            // A view dragged past the file's ends draws blank there, not "loading": what matters
            // is whether the file is known, not whether this view has columns to draw.
            let known = np.peaks.is_some() || np.pcm.is_some();
            waveform::paint(
                ui.painter(),
                rect,
                known.then_some((&pane.picture, visible)),
                Columns::Extremes,
                Some(playhead),
                &colors,
            );
        }
        WaveMode::Spectrogram => {
            let spectro = pane.spectro.update(&np.path, np.pcm.as_ref(), ui.ctx());
            if let Some(spectro) = &spectro {
                let w = width.max(0.0) as usize;
                pane.spectro_picture.draw(ui.ctx(), spectro, visible, w);
            }
            let picture = spectro.is_some().then_some(&pane.spectro_picture);
            waveform::paint_spectrogram(ui.painter(), rect, picture, Some(playhead), &colors);
        }
    }
    if let Some(rate) = file.rate
        && let Some(reading) = np.tempo.iter().find(|r| r.tempo.basis == Basis::Signal)
        && let Some(map) = reading.tempo.map.as_deref()
    {
        // Grid mode extrapolates grids into unconfident spans, but only for tracks whose overall
        // tempo confidence reaches the floor (ADR-0034 amendment).
        let extrapolate = view.grid_mode
            && reading
                .confidence
                .is_some_and(|c| c >= format::MIN_CONFIDENCE);
        // The offbeat toggle shifts every grid by half a beat (ADR-0034 amendment).
        let modes = waveform::BeatModes {
            extrapolate,
            phase_shift: if view.offbeat { 0.5 } else { 0.0 },
        };
        waveform::paint_beats(ui.painter(), rect, visible, map, rate.get(), modes, &colors);
    }
    if let Some(points) = np.loop_region {
        waveform::paint_loop_points(ui.painter(), rect, visible, points, &colors);
    }
    if let Some(hold) = np.hold {
        waveform::paint_span(ui.painter(), rect, visible, hold, 0.25, &colors);
    }
    // Labels and the minimap window mark the visible range whenever it does not cover the whole
    // file; with the centred view that includes whole-file zoom away from mid-file.
    let partial = visible.start > 0.0 || visible.end() < total.get() as f64;
    if partial && let Some(rate) = file.rate {
        waveform::paint_range(
            ui.painter(),
            rect,
            visible,
            total.get() as f64,
            rate.get(),
            &colors,
        );
    }

    let Some((strip, _)) = minimap else {
        return;
    };
    let mm = &mut pane.minimap;
    mm.update(
        &np.path,
        np.peaks.as_ref(),
        total,
        strip.width().max(0.0) as usize,
    );
    let all = whole(total);
    waveform::paint(
        ui.painter(),
        strip,
        (!mm.picture.is_empty()).then_some((&mm.picture, all)),
        Columns::Bands(&mm.stacks),
        Some(all.x_of(position, strip.left(), strip.width())),
        &colors,
    );
    if let Some(points) = np.loop_region {
        waveform::paint_loop_points(ui.painter(), strip, all, points, &colors);
    }
    if partial {
        let x = waveform::window(visible, total.get() as f64, strip.left(), strip.width());
        waveform::paint_window(ui.painter(), strip, x, &colors);
    }

    // The manual rate fader (ADR-0040), mimicking a Technics 1210 pitch fader: a
    // vertical slider in the reserved strip to the right of the waveforms. As on the
    // 1210, the top of the travel is slower and the bottom (toward the user) is
    // faster, with a center detent at 1.00x, and a range switch next to a reset
    // button below. The travel is linear in pitch percent, as on the 1210: the
    // range switch toggles it between ±25% and ±50% around 1.00x, so 1.00x sits
    // exactly centered. Above the slider: the recomputed BPM (source tempo at the
    // playhead times the rate), as a pill in the same sky as the other BPM badges,
    // but at a larger size — the live-performance readout. The strip is wide enough
    // for the range switch and reset side by side.
    let gap = 8.0;
    let strip_w = RATE_FADER_STRIP - gap;
    let x0 = area.right() + gap;
    let (top, bottom) = (area.top(), area.bottom());
    let text_row_h = ui.text_style_height(&TextStyle::Small) + 2.0;
    let button_h = text_row_h + 6.0;
    let bpm_font = theme.pill_font_id_sized(theme.pill_font_size.get() * RATE_BPM_FONT_SCALE);
    let bpm_shift = text_shift(ui, &bpm_font);
    // The BPM pill's row must fit the pill font, which can be taller than the text row.
    let bpm_row_h = {
        let sample = ui.painter().layout_no_wrap(
            format::PILL_FILE_SAMPLE.to_owned(),
            bpm_font.clone(),
            Color32::WHITE,
        );
        text_row_h.max(pill_height(&sample, 0.0, bpm_shift))
    };
    // The rail is exactly slider-width and centered in the strip; the layout
    // alone does not center it reliably.
    let center_x = x0 + strip_w / 2.0;
    let rail_half = 12.0;
    let track = Rect::from_min_max(
        egui::pos2(center_x - rail_half, top + bpm_row_h + 4.0),
        egui::pos2(center_x + rail_half, bottom - button_h - 4.0),
    );
    if track.height() < 24.0 {
        // The pane is too short for the fader; leave the strip empty. Drag the
        // pane divider to give it room; the layout is remembered.
        return;
    }
    let pct = if pane.rate_wide { 0.5 } else { 0.25 };
    // Linear in pitch percent, as on the 1210: t = 0 at the bottom is 1 + pct
    // (faster), t = 1 at the top is 1 - pct (slower), t = 0.5 is exactly 1.00x.
    // The display derivation is unconditional — while the rate lies outside the
    // travel the handle rests at the travel end — but the fader is a CONTROL
    // (ADR-0040), not a regulator: the rate itself lives in the port range and
    // can be set by other means (tap tempo, ADR-0043, which clamps to the port
    // range, not the fader travel). So the detent snap, the conversion and the
    // SetRate push happen only on user interaction; untouched, an applied rate
    // outside the travel or off the 3-decimal grid persists as set. Grabbing
    // the fader takes manual control, like a physical fader: the first drag
    // emits an in-travel rate even from outside the travel.
    let mut t = (0.5 - (f64::from(np.rate) - 1.0) / (2.0 * pct)).clamp(0.0, 1.0);
    // A child ui at the track rect, not `put`: the fader must not advance the
    // cursor or grow the panel. A vertical slider's length is `spacing.slider_width`,
    // not the available height, so set it to the track height to fill the strip.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(track).layout(
        egui::Layout::centered_and_justified(egui::Direction::TopDown),
    ));
    child.spacing_mut().slider_width = track.height();
    let response = child.add(
        egui::Slider::new(&mut t, 0.0..=1.0)
            .vertical()
            .show_value(false),
    );
    // Scrolling over the fader moves the handle with the content; up is slower.
    let mut interacted = response.dragged();
    if response.hovered() {
        let delta = ui.input(|i| i.smooth_scroll_delta.y);
        if delta != 0.0 {
            t = (t + f64::from(delta) * 0.0015).clamp(0.0, 1.0);
            interacted = true;
        }
    }
    // While untouched the readouts show the true rate; while the user works the
    // fader they show the handle's rate.
    let rate = if interacted {
        // The center detent: snap to exactly 1.00x near the middle of the travel.
        if (t - 0.5).abs() < 0.008 {
            t = 0.5;
        }
        let rate = ((1.0 + (0.5 - t) * 2.0 * pct) * 1000.0).round() / 1000.0;
        if rate != f64::from(np.rate) {
            out.push(Input::Action(Action::SetRate(rate as f32)));
        }
        rate
    } else {
        f64::from(np.rate)
    };
    // The factor shows as a tooltip only while the handle is being dragged.
    if response.dragged() {
        response.show_tooltip_text(format!("{rate:.2}x"));
    }
    // The range switch and reset share the bottom row, below the fader: the range
    // switch toggles the travel between ±25% and ±50% around 1.00x, reset returns
    // to exactly 1.00x as on the 1210. The reset reads RST so both labels sit
    // comfortably side by side, with the full word in its tooltip.
    let row_w = strip_w - 8.0;
    let half_w = (row_w - 4.0) / 2.0;
    let range_rect = Rect::from_min_max(
        egui::pos2(x0 + 4.0, bottom - button_h),
        egui::pos2(x0 + 4.0 + half_w, bottom),
    );
    let label = format!("±{}%", if pane.rate_wide { 50 } else { 25 });
    if ui
        .place(
            range_rect,
            egui::Button::new(egui::RichText::new(label).small()),
        )
        .clicked()
    {
        pane.rate_wide = !pane.rate_wide;
    }
    let reset_rect = Rect::from_min_max(
        egui::pos2(x0 + 4.0 + half_w + 4.0, bottom - button_h),
        egui::pos2(x0 + strip_w - 4.0, bottom),
    );
    let reset = ui
        .place(
            reset_rect,
            egui::Button::new(egui::RichText::new("RST").small()),
        )
        .on_hover_text("reset tempo");
    if reset.clicked() && np.rate != 1.0 {
        out.push(Input::Action(Action::SetRate(1.0)));
    }
    let painter = ui.painter();
    let weak = ui.visuals().weak_text_color();
    // The recomputed BPM: the source tempo at the playhead times the rate, as a pill in
    // the same sky as the other BPM badges but larger — the live-performance readout —
    // one decimal like every BPM display.
    if let Some(bpm) = format::source_bpm(&np.tempo, position.max(0.0) as u64) {
        let color = theme.color(ColorName::Sky);
        let galley = painter.layout_no_wrap(
            format!("{:.1} BPM", bpm * rate as f32),
            bpm_font.clone(),
            color,
        );
        let width = galley.mesh_bounds.width() + 2.0 * PILL_PAD_X;
        let height = pill_height(&galley, 0.0, bpm_shift);
        let rect = Rect::from_center_size(
            egui::pos2(center_x, top + bpm_row_h / 2.0),
            vec2(width, height),
        );
        paint_pill_at(
            ui,
            rect,
            galley,
            color,
            color.linear_multiply(PILL_FILL),
            bpm_shift,
        );
    }
    // The center detent's tick, where 1.00x sits.
    let mid_y = track.center().y;
    painter.line_segment(
        [
            egui::pos2(track.left() - 5.0, mid_y),
            egui::pos2(track.right() + 5.0, mid_y),
        ],
        Stroke::new(1.0, weak),
    );
}

/// The click target of a status-bar button, stable across frames and known to tests.
pub(crate) fn status_button_id(name: &'static str) -> Id {
    Id::unique(("status-bar", name))
}

/// Brief hover descriptions for the status pills, with their key hints. Like `WAVE_HELP`, these
/// name the current bindings; if bindings become user settings (ADR-0041), the hints must follow.
fn pill_tooltip(name: &str) -> &'static str {
    match name {
        "hold" => "Hold loop width — click or b to cycle ms, beats and bars; ctrl+up/down steps",
        "loop" => "Loop mode — repeat the file's loop points (L)",
        "grid" => {
            "Grid mode — extrapolate beat markers into low-confidence sections (m); only for tracks with a confident overall tempo"
        }
        "offbeat" => {
            "Offbeat — shift every beat grid by half a beat, for offbeat detections like Ska or Reggae (o)"
        }
        "play next" => "Play the next file when this one ends (shift+A)",
        "play on select" => "Play a file as soon as you select it (a)",
        "files" => "File browser — show or hide the file browser (f)",
        "shelves" => "Shelves pane — show or hide the shelves pane (c)",
        "tempo" => "Tempo pane — show or hide the tempo pane (p)",
        "output" => "Output device — click to choose where this instance plays",
        _ => "",
    }
}

/// A status-bar button painted as a pill: dim while `on` is false, colored while true, both
/// brightening under the pointer. Clicking dispatches `action`.
fn pill_button(
    ui: &mut Ui,
    pills: &PillStyle,
    name: &'static str,
    text: &str,
    on: bool,
    action: Action,
    out: &mut Vec<Input>,
) {
    let color_name = if on {
        ColorName::Green
    } else {
        ColorName::Subtext0
    };
    let color = pills.theme.color(color_name);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), pills.font.clone(), color);
    let width = galley.mesh_bounds.width() + 2.0 * PILL_PAD_X;
    let height = pill_height(&galley, pills.height, pills.text_shift);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let response = ui.interact(rect, status_button_id(name), Sense::click());
    let response = response.on_hover_text(pill_tooltip(name));
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        out.push(Input::Action(action));
    }
    let fill = match (on, response.hovered()) {
        (false, false) => BUTTON_FILL_OFF,
        (false, true) => BUTTON_FILL_OFF + BUTTON_FILL_HOVER,
        (true, false) => BUTTON_FILL_ON,
        (true, true) => BUTTON_FILL_ON + BUTTON_FILL_HOVER,
    };
    paint_pill_at(
        ui,
        rect,
        galley,
        color,
        color.linear_multiply(fill),
        pills.text_shift,
    );
}

fn status_bar(ui: &mut Ui, theme: &Theme, view: &ViewModel, out: &mut Vec<Input>) {
    // The bar's rect, captured before any allocation shrinks the child uis: the completion
    // list anchors to it.
    let bar = ui.max_rect();
    // The text cursor's x, captured while painting the command line: the completion list
    // opens to its right (ADR-0051 amendment).
    let mut cursor_x = bar.left();
    // Flags first, so long index and transient messages truncate instead of pushing them out.
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let pills = PillStyle::new(ui, theme);
            // The output pill sits rightmost: called first in the right-to-left layout.
            // Lit while a specific target is selected, dim on the default routing
            // (ADR-0052). The label is bounded so a long device name cannot eat the
            // status bar; a placeholder view with no current label shows a bare pill.
            let output_label = if view.output.current.is_empty() {
                "output".to_owned()
            } else {
                let text = format!("output: {}", view.output.current);
                if text.chars().count() > 24 {
                    format!("{}…", text.chars().take(23).collect::<String>())
                } else {
                    text
                }
            };
            pill_button(
                ui,
                &pills,
                "output",
                &output_label,
                !view.output.current.is_empty() && view.output.current != "Default",
                Action::ToggleOutputPopup,
                out,
            );
            // The sync pill (ADR-0053): lit while following a peer, dim when off; opens
            // the peer popup. It is shown only when it carries information — peers
            // discovered, a follow active, or the popup open — because the status bar is
            // at capacity at the minimum window width; `:sync` opens the popup anytime.
            // The label is bounded like the output pill's, with a placeholder for views
            // that carry no pill text.
            let sync_visible = view.sync.popup
                || view.sync.rows.len() > 1
                || (!view.sync.pill.is_empty() && view.sync.pill != "sync: off");
            if sync_visible {
                let sync_label = if view.sync.pill.is_empty() {
                    "sync".to_owned()
                } else {
                    let text = view.sync.pill.clone();
                    if text.chars().count() > 24 {
                        format!("{}…", text.chars().take(23).collect::<String>())
                    } else {
                        text
                    }
                };
                pill_button(
                    ui,
                    &pills,
                    "sync",
                    &sync_label,
                    !view.sync.pill.is_empty() && view.sync.pill != "sync: off",
                    Action::ToggleSyncPopup,
                    out,
                );
            }
            // The hold width is no toggle: it always shows enabled and cycles on click.
            pill_button(
                ui,
                &pills,
                "hold",
                &format::hold_width(view.hold),
                true,
                Action::CycleHoldWidth,
                out,
            );
            pill_button(
                ui,
                &pills,
                "loop",
                "loop",
                view.looping,
                Action::ToggleLoop,
                out,
            );
            pill_button(
                ui,
                &pills,
                "grid",
                "grid",
                view.grid_mode,
                Action::ToggleGridMode,
                out,
            );
            pill_button(
                ui,
                &pills,
                "offbeat",
                "offbeat",
                view.offbeat,
                Action::ToggleOffbeat,
                out,
            );
            pill_button(
                ui,
                &pills,
                "play next",
                "play next",
                view.play_next,
                Action::TogglePlayNext,
                out,
            );
            pill_button(
                ui,
                &pills,
                "play on select",
                "play on select",
                view.autoplay,
                Action::ToggleAutoplay,
                out,
            );
            // The view pills: lit while the view is shown, dimmed while hidden; clicking
            // toggles it (ADR-0047). The bar lays out right-to-left, so calling tempo,
            // shelves, files reads files, shelves, tempo on screen next to the toggles.
            pill_button(
                ui,
                &pills,
                "tempo",
                "tempo",
                view.tempo.is_some(),
                Action::TogglePane(Pane::Tempo),
                out,
            );
            pill_button(
                ui,
                &pills,
                "shelves",
                "shelves",
                view.shelves_visible,
                Action::TogglePane(Pane::Shelves),
                out,
            );
            pill_button(
                ui,
                &pills,
                "files",
                "files",
                view.tree_visible,
                Action::TogglePane(Pane::Tree),
                out,
            );
            index_status_line(ui, view);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if view.command.focused {
                    cursor_x = command_line(ui, view);
                } else {
                    status_line(ui, view);
                }
            });
        });
    });
    // The completion list while the command entry holds focus (ADR-0048, placement refined by
    // ADR-0051): it opens above the status bar with its left edge at the text cursor, so the
    // typed input stays visible instead of being overlaid. Driven by the view state, so Enter,
    // Esc and click-away dismiss it together with the focus; non-interactable so clicks pass
    // through to the panes beneath.
    if view.command.focused && !view.command_hints.is_empty() {
        egui::Area::new(egui::Id::unique("command_hints"))
            .order(egui::Order::Tooltip)
            .constrain(true)
            .interactable(false)
            .anchor(
                egui::Align2::LEFT_BOTTOM,
                egui::vec2(cursor_x + 8.0, bar.top() - 4.0),
            )
            .show(ui.ctx(), |ui| {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().panel_fill)
                    .show(ui, |ui| {
                        for (index, (name, description)) in view.command_hints.iter().enumerate() {
                            // The highlighted row inverts like the file browser's focused
                            // cursor row: the selection's background fill behind its
                            // contrasting stroke color, not the default text color (which is
                            // unreadable on that fill).
                            let selected = view.command_selected == Some(index);
                            let visuals = ui.visuals();
                            let color = if selected {
                                visuals.selection.stroke.color
                            } else {
                                visuals.text_color()
                            };
                            let row = |ui: &mut Ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(name).monospace().color(color));
                                    if selected {
                                        ui.label(RichText::new(description).color(color));
                                    } else {
                                        ui.weak(description);
                                    }
                                });
                            };
                            if selected {
                                egui::Frame::new()
                                    .fill(visuals.selection.bg_fill)
                                    .show(ui, row);
                            } else {
                                row(ui);
                            }
                        }
                    });
            });
    }

    // The output target popup (ADR-0052): a flat list of targets above the status bar,
    // opened by the output pill. The core owns the state, like the command hints; the
    // rows are clickable, and a click away from the popup closes it.
    if view.output.popup {
        let popup = egui::Area::new(egui::Id::unique("output_popup"))
            .order(egui::Order::Tooltip)
            .constrain(true)
            // The offset is a delta from the content rect's right-bottom corner (just
            // above the status bar), not an absolute position.
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-8.0, -4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().panel_fill)
                    .show(ui, |ui| {
                        // Rows are painted from no-wrap galleys with explicit rects. A
                        // wrapping row inside an Area can lock the stored area width into
                        // a narrow equilibrium that never recovers: the popup opens
                        // before the async enumeration answers, so the first frames hold
                        // only the Default row, the area stores that tiny width, and the
                        // arrived rows then wrap at it forever. No-wrap galleys demand
                        // their natural width at any offered width, so the area always
                        // grows to the widest row.
                        let body = egui::TextStyle::Body.resolve(ui.style());
                        let visuals = ui.visuals().clone();
                        let pad_x = 8.0_f32;
                        let pad_y = 3.0_f32;
                        let mut galleys = Vec::with_capacity(view.output.targets.len());
                        let mut width: f32 = 0.0;
                        for (index, row) in view.output.targets.iter().enumerate() {
                            // The keyboard highlight inverts like the command-completion
                            // rows (ADR-0051); the active target, when it is not the
                            // highlighted row, shows in the accent color without a fill
                            // (ADR-0052).
                            let color = if view.output.selected == Some(index) {
                                visuals.selection.stroke.color
                            } else if row.current {
                                theme.color(ColorName::Green)
                            } else {
                                visuals.text_color()
                            };
                            let galley =
                                ui.painter()
                                    .layout_no_wrap(row.label.clone(), body.clone(), color);
                            width = width.max(galley.size().x);
                            galleys.push((galley, color));
                        }
                        width += 2.0 * pad_x;
                        for (index, (row, (galley, color))) in
                            view.output.targets.iter().zip(galleys.iter()).enumerate()
                        {
                            let height = galley.size().y + 2.0 * pad_y;
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(width, height),
                                egui::Sense::hover(),
                            );
                            let response = ui.interact(
                                rect,
                                egui::Id::unique(("output_row", index)),
                                egui::Sense::click(),
                            );
                            if response.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if view.output.selected == Some(index) {
                                ui.painter().rect_filled(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    visuals.selection.bg_fill,
                                );
                            }
                            ui.painter().galley(
                                egui::pos2(
                                    rect.left() + pad_x,
                                    rect.center().y - galley.size().y / 2.0,
                                ),
                                galley.clone(),
                                *color,
                            );
                            if response.clicked() {
                                out.push(Input::Action(Action::SelectOutput(row.id.clone())));
                            }
                        }
                        if let Some(notice) = &view.output.notice {
                            ui.separator();
                            let galley = ui.painter().layout_no_wrap(
                                notice.clone(),
                                body.clone(),
                                visuals.warn_fg_color,
                            );
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(
                                    width.max(galley.size().x + 2.0 * pad_x),
                                    galley.size().y + 2.0 * pad_y,
                                ),
                                egui::Sense::hover(),
                            );
                            ui.painter().galley(
                                egui::pos2(rect.left() + pad_x, rect.top() + pad_y),
                                galley,
                                visuals.warn_fg_color,
                            );
                        }
                    })
            });
        // A click outside the popup (and off the pill, which toggles it) closes it.
        if let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            && ui.input(|i| i.pointer.any_click())
        {
            let inside = popup.response.rect.contains(pos);
            let on_pill = ui
                .ctx()
                .read_response(status_button_id("output"))
                .is_some_and(|r| r.rect.contains(pos));
            if !inside && !on_pill {
                out.push(Input::Action(Action::CloseOutputPopup));
            }
        }
    }

    if view.sync.popup {
        let popup = egui::Area::new(egui::Id::unique("sync_popup"))
            .order(egui::Order::Tooltip)
            .constrain(true)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-8.0, -4.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::group(ui.style())
                    .fill(ui.visuals().panel_fill)
                    .show(ui, |ui| {
                        // No-wrap galleys with explicit rects, as the output popup: the
                        // area always grows to the widest row (ADR-0052's locking note).
                        let body = egui::TextStyle::Body.resolve(ui.style());
                        let visuals = ui.visuals().clone();
                        let pad_x = 8.0_f32;
                        let pad_y = 3.0_f32;
                        // The self row (ADR-0053): identity and follower count, painted
                        // first, not clickable.
                        let self_text = format!(
                            "you: {} · {}{}",
                            view.sync.self_name,
                            view.sync.self_id_short,
                            if view.sync.followed_by > 0 {
                                format!(" · followed by {}", view.sync.followed_by)
                            } else {
                                String::new()
                            }
                        );
                        let self_galley = ui.painter().layout_no_wrap(
                            self_text,
                            body.clone(),
                            visuals.weak_text_color(),
                        );
                        let mut galleys = Vec::with_capacity(view.sync.rows.len());
                        let mut width: f32 = self_galley.mesh_bounds.width();
                        for row in view.sync.rows.iter() {
                            // The keyboard highlight inverts; the followed peer shows in
                            // the accent green without a fill (ADR-0053).
                            let color = if view.sync.selected == Some(galleys.len()) {
                                visuals.selection.stroke.color
                            } else if row.following {
                                theme.color(ColorName::Green)
                            } else {
                                visuals.text_color()
                            };
                            let label =
                                ui.painter()
                                    .layout_no_wrap(row.label.clone(), body.clone(), color);
                            let detail = ui.painter().layout_no_wrap(
                                row.detail.clone(),
                                body.clone(),
                                visuals.weak_text_color(),
                            );
                            width = width
                                .max(label.mesh_bounds.width() + 12.0 + detail.mesh_bounds.width());
                            galleys.push((label, detail, color));
                        }
                        width += 2.0 * pad_x;
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(width, self_galley.size().y + 2.0 * pad_y),
                            egui::Sense::hover(),
                        );
                        ui.painter().galley(
                            egui::pos2(rect.left() + pad_x, rect.top() + pad_y),
                            self_galley,
                            visuals.weak_text_color(),
                        );
                        ui.separator();
                        for (index, (row, (label, detail, color))) in
                            view.sync.rows.iter().zip(galleys.iter()).enumerate()
                        {
                            let height = label.size().y.max(detail.size().y) + 2.0 * pad_y;
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(width, height),
                                egui::Sense::hover(),
                            );
                            let response = ui.interact(
                                rect,
                                egui::Id::unique(("sync_row", index)),
                                egui::Sense::click(),
                            );
                            if response.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if view.sync.selected == Some(index) {
                                ui.painter().rect_filled(
                                    rect,
                                    egui::CornerRadius::ZERO,
                                    visuals.selection.bg_fill,
                                );
                            }
                            ui.painter().galley(
                                egui::pos2(
                                    rect.left() + pad_x,
                                    rect.center().y - label.size().y / 2.0,
                                ),
                                label.clone(),
                                *color,
                            );
                            ui.painter().galley(
                                egui::pos2(
                                    rect.right() - pad_x - detail.size().x,
                                    rect.center().y - detail.size().y / 2.0,
                                ),
                                detail.clone(),
                                visuals.weak_text_color(),
                            );
                            if response.clicked() {
                                out.push(Input::Action(Action::SelectSyncPeer(row.id.clone())));
                            }
                        }
                        if let Some(notice) = &view.sync.notice {
                            ui.separator();
                            let galley = ui.painter().layout_no_wrap(
                                notice.clone(),
                                body.clone(),
                                visuals.warn_fg_color,
                            );
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(
                                    width.max(galley.size().x + 2.0 * pad_x),
                                    galley.size().y + 2.0 * pad_y,
                                ),
                                egui::Sense::hover(),
                            );
                            ui.painter().galley(
                                egui::pos2(rect.left() + pad_x, rect.top() + pad_y),
                                galley,
                                visuals.warn_fg_color,
                            );
                        }
                    })
            });
        // A click outside the popup (and off the pill, which toggles it) closes it.
        if let Some(pos) = ui.input(|i| i.pointer.interact_pos())
            && ui.input(|i| i.pointer.any_click())
        {
            let inside = popup.response.rect.contains(pos);
            let on_pill = ui
                .ctx()
                .read_response(status_button_id("sync"))
                .is_some_and(|r| r.rect.contains(pos));
            if !inside && !on_pill {
                out.push(Input::Action(Action::CloseSyncPopup));
            }
        }
    }
}

/// The command entry in the status bar (ADR-0048). The core owns the text and the focus, so
/// this only paints them; typing reaches the core through its key routing, not an egui text
/// widget. The trailing underscore is the cursor. Returns the cursor's x — the right edge of
/// the painted text — for the completion list's anchor (ADR-0051 amendment).
fn command_line(ui: &mut Ui, view: &ViewModel) -> f32 {
    let text = format!(":{}_", view.command.text);
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .monospace()
                .color(ui.visuals().text_color()),
        )
        .truncate(),
    )
    .rect
    .right()
}

fn index_status_line(ui: &mut Ui, view: &ViewModel) {
    let Some(status) = &view.index_status else {
        return;
    };
    let Some(summary) = index_summary(status) else {
        return;
    };
    let visuals = ui.visuals();
    let color = if status.coverage == ScanCoverage::Degraded
        || matches!(
            status.persistence,
            IndexPersistence::Locked | IndexPersistence::Unavailable
        ) {
        visuals.warn_fg_color
    } else {
        visuals.weak_text_color()
    };
    let width = INDEX_STATUS_MAX_WIDTH.min(ui.available_width().max(0.0));
    let height = ui.text_style_height(&TextStyle::Body);
    ui.allocate_ui_with_layout(
        vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.add(egui::Label::new(RichText::new(summary).color(color)).truncate());
        },
    );
}

fn index_summary(status: &IndexStatus) -> Option<String> {
    match status.coverage {
        ScanCoverage::Building => Some(with_skips(
            format!(
                "indexing · {} dirs · {} files · {} errors",
                status.directories, status.files, status.errors
            ),
            status,
        )),
        ScanCoverage::Degraded => {
            let summary = with_skips(format!("index degraded · {} errors", status.errors), status);
            Some(match status.persistence {
                IndexPersistence::Locked => format!("{summary} · writer locked"),
                IndexPersistence::Unavailable => {
                    format!("{summary} · persistence unavailable")
                }
                IndexPersistence::Volatile
                | IndexPersistence::RootLocal
                | IndexPersistence::XdgFallback => summary,
            })
        }
        ScanCoverage::Complete if status.tempo_running => Some(with_skips(
            format!(
                "BPM indexing {}/{}",
                status.tempo_completed, status.tempo_total
            ),
            status,
        )),
        ScanCoverage::Complete => match status.persistence {
            IndexPersistence::Locked => Some(with_skips("writer locked".into(), status)),
            IndexPersistence::Unavailable => {
                Some(with_skips("persistence unavailable".into(), status))
            }
            IndexPersistence::Volatile
            | IndexPersistence::RootLocal
            | IndexPersistence::XdgFallback
                if status.skipped > 0 =>
            {
                Some(format!("index complete · {} skipped", status.skipped))
            }
            IndexPersistence::Volatile
            | IndexPersistence::RootLocal
            | IndexPersistence::XdgFallback => None,
        },
    }
}

/// Appends the soft-fail count to a status summary when any entry was skipped.
fn with_skips(summary: String, status: &IndexStatus) -> String {
    if status.skipped > 0 {
        format!("{summary} · {} skipped", status.skipped)
    } else {
        summary
    }
}

fn fit_search_prompt(ui: &Ui, prefix: &str, text: &str, suffix: &str) -> String {
    let font = FontId::monospace(TextStyle::Body.resolve(ui.style()).size);
    let width = |value: &str| {
        ui.painter()
            .layout_no_wrap(value.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
    };
    let full = format!("{prefix}{text}{suffix}");
    let available = ui.available_width();
    if text.is_empty() || width(&full) <= available {
        return full;
    }

    // Keep the prefix, typed tail, cursor, and source visible; elide the old draft from the front.
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(text.len()))
        .collect();
    let candidate = |at: usize| format!("{prefix}…{}{suffix}", &text[boundaries[at]..]);
    let (mut low, mut high) = (0, boundaries.len() - 1);
    while low < high {
        let mid = (low + high) / 2;
        if width(&candidate(mid)) <= available {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    candidate(low)
}

fn status_line(ui: &mut Ui, view: &ViewModel) {
    let Some(status) = &view.status else {
        ui.label("");
        return;
    };
    let visuals = ui.visuals();
    let color = match status.level {
        Level::Info => visuals.text_color(),
        Level::Warn => visuals.warn_fg_color,
        Level::Error => visuals.error_fg_color,
    };
    ui.add(egui::Label::new(RichText::new(&status.text).color(color)).truncate());
}

/// The click target of a tempo-source segment, stable across frames and known to tests.
pub(crate) fn tempo_source_button_id(source: TempoSource) -> Id {
    Id::unique(("tempo-source", source))
}

/// The click target of the auto-apply flag pill, stable across frames and known to tests.
pub(crate) fn tempo_auto_apply_button_id() -> Id {
    Id::unique("tempo-auto-apply")
}

/// The click target of the apply button, stable across frames and known to tests.
pub(crate) fn tempo_apply_button_id() -> Id {
    Id::unique("tempo-apply")
}

/// The tooltip of a source pill: the source's shortcuts with the pane's dynamic key
/// labels, so the text cannot drift from the keymap. Known to tests. The keys
/// themselves show as key pills on the pills, so each tooltip covers what the
/// source does with the remaining keys.
pub(crate) fn tempo_source_tooltip(pane: &TempoPane, source: TempoSource) -> String {
    let (tap, mode, apply, cancel) = (
        pane.tap.as_str(),
        pane.mode.as_str(),
        pane.apply.as_str(),
        pane.cancel.as_str(),
    );
    match source {
        TempoSource::Tap => {
            format!("Tap the beat with {tap}. {apply} applies the matching rate, {cancel} cancels.")
        }
        TempoSource::Ext => {
            format!(
                "Detect the beat on the external input. {mode} switches from Tap mode; {tap} returns to Tap mode."
            )
        }
    }
}

/// The tooltip of the auto-apply flag pill, with the pane's dynamic key labels.
/// Known to tests.
pub(crate) fn tempo_auto_apply_tooltip(pane: &TempoPane) -> String {
    format!(
        "Auto-apply: while on, the rate follows the tapped or detected beat continuously. Toggle with {}; {} reverts while on.",
        pane.flag, pane.cancel
    )
}

/// The tooltip of the apply button, with the pane's dynamic apply label. Known to tests.
pub(crate) fn tempo_apply_tooltip(pane: &TempoPane) -> String {
    format!("Apply the matching rate ({})", pane.apply)
}

/// The capture waveform's rect, stable across frames and known to tests.
pub(crate) fn live_wave_id() -> Id {
    Id::unique("tempo-live-wave")
}

/// The BPM plot's rect, stable across frames and known to tests.
pub(crate) fn live_plot_id() -> Id {
    Id::unique("tempo-live-plot")
}

/// The tap trigger graph's rect, stable across frames and known to tests.
pub(crate) fn tap_wave_id() -> Id {
    Id::unique("tempo-tap-wave")
}

/// The tapped-estimate plot's rect, stable across frames and known to tests.
pub(crate) fn tap_plot_id() -> Id {
    Id::unique("tempo-tap-plot")
}

/// The warning shown when no track tempo is usable: with the auto-apply flag on the
/// apply key keeps the tracked rate — nothing to keep without a track — and with it
/// off it applies the estimate — nothing to apply. The apply key is named from the
/// pane's dynamic label so the warning cannot drift from the keymap.
fn no_track_tempo_label(pane: &TempoPane) -> String {
    if pane.auto_apply {
        "no usable track tempo".to_owned()
    } else {
        format!("no usable track tempo · {} applies nothing", pane.apply)
    }
}

/// Render the tempo pane's fixed sections top-aligned: the source selector with the
/// auto-apply flag pill, the auto-apply line while the flag is on, the BPM pill, the
/// rate preview row and the notice. The active source and flag show in the selector's
/// highlights, so no separate heading is rendered.
///
/// The rate preview row (ADR-0047 amendment) holds the factor and the apply button side
/// by side, centered, both at body size: the factor like the fader's tooltip style, with
/// a dim placeholder while no rate exists. The row is measured and allocated at its
/// natural width so the shared centered layout centers it. The track BPM and the corrected target BPM
/// are dropped from it — the track BPM is the lower plot's reference line and the target
/// equals the pill's BPM. Without a usable track tempo the no-track warning keeps its own
/// row and the dimmed apply button sits beneath it. The tap count lives inside the Tap
/// capture graph ([`tap_trigger_graph`]), not here.
///
/// `sense` is [`Sense::hover`] for the invisible measuring pass — no id-clash check, no
/// clicks, no cursor changes — and [`Sense::click`] for the real render, so the selector
/// keeps its stable ids exactly once per frame.
fn tempo_fixed_sections(
    ui: &mut Ui,
    theme: &Theme,
    pane: &TempoPane,
    out: &mut Vec<Input>,
    sense: Sense,
) {
    ui.vertical_centered(|ui| {
        tempo_source_selector(ui, theme, pane, out, sense);
        if pane.auto_apply {
            ui.add_space(SECTION_PAD);
            let text = match pane.source {
                TempoSource::Tap => "auto-apply: the rate follows the tapped beat",
                TempoSource::Ext => "auto-apply: the rate follows the detected beat",
            };
            ui.label(RichText::new(text).color(theme.color(ColorName::Green)));
        }
        ui.add_space(SECTION_PAD);
        match pane.source {
            TempoSource::Tap => tap_bpm_pill(ui, theme, pane.tapped_bpm, false),
            TempoSource::Ext => {
                let (bpm, dim) = pane.live.as_ref().map_or((None, false), |live| {
                    (
                        live.bpm,
                        live.confidence.is_some_and(|c| c < format::MIN_CONFIDENCE),
                    )
                });
                tap_bpm_pill(ui, theme, bpm, dim);
            }
        }
        ui.add_space(SECTION_PAD);
        // The rate preview row: the factor and the apply button side by side, centered,
        // both at body size. Without a usable track tempo the warning keeps its own row
        // and the dimmed button sits beneath it.
        match (pane.track_bpm, pane.rate) {
            (None, _) => {
                ui.label(
                    RichText::new(no_track_tempo_label(pane)).color(ui.visuals().warn_fg_color),
                );
                ui.add_space(SECTION_PAD);
                tempo_apply_pill(ui, theme, pane, out, sense);
            }
            (_, rate) => {
                // Measure the row, then allocate it at its natural width so the shared
                // centered layout centers it (a horizontal child ui would hug the left
                // edge inside vertical_centered).
                let (text, color) = match rate {
                    Some(rate) => (format!("{rate:.3}x"), ui.visuals().text_color()),
                    None => ("—.—x".to_owned(), ui.visuals().weak_text_color()),
                };
                let font = TextStyle::Body.resolve(ui.style());
                let factor = ui.painter().layout_no_wrap(text.clone(), font, color);
                let pill = text_pill_parts(ui, "Apply", apply_pill_color(theme, rate.is_some()));
                let gap = 8.0_f32;
                // The label allocates the galley's advance size, not its ink bounds, and
                // the row layout inserts its item spacing between the widgets.
                let row = vec2(
                    factor.size().x + ui.spacing().item_spacing.x + gap + pill.size.x,
                    factor.size().y.max(pill.size.y),
                );
                ui.allocate_ui_with_layout(
                    row,
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(RichText::new(text).color(color));
                        ui.add_space(gap);
                        tempo_apply_pill(ui, theme, pane, out, sense);
                    },
                );
            }
        }
        if let Some(notice) = pane.notice.as_deref() {
            ui.add_space(SECTION_PAD);
            ui.label(RichText::new(notice).color(ui.visuals().warn_fg_color));
        }
    });
}

/// A weak small caption in a graph's top-right corner (ADR-0047 amendment): the
/// subsection names live inside their graphs instead of as flow labels above them. The
/// Tap capture graph's count keeps the opposite (top-left) corner, and the plot's
/// track-BPM reference label stays at the left edge, so no corner texts collide.
fn graph_caption(ui: &Ui, painter: &egui::Painter, rect: Rect, text: &str) {
    painter.text(
        pos2(rect.right() - 4.0, rect.top() + 2.0),
        Align2::RIGHT_TOP,
        text,
        TextStyle::Small.resolve(ui.style()),
        ui.visuals().weak_text_color(),
    );
}

/// The tempo pane's flexible middle (ADR-0044, ADR-0047 amendment): both sources render
/// the same two graphs at the given heights — an upper capture graph (Ext: the live
/// capture wave; Tap: the tap trigger markers) and a lower BPM-over-time plot with the
/// track-BPM reference line (Ext: the reading history; Tap: the tapped estimates). The
/// "capture" and "detected BPM" captions render inside the graph rects ([`graph_caption`]),
/// not as flow labels, so the graphs take the reclaimed height. The same structure is
/// rendered in the invisible measuring pass (at the minimum heights) and in the real
/// render, so the measured overhead carries over exactly.
fn tempo_flexible(ui: &mut Ui, theme: &Theme, pane: &TempoPane, wave_h: f32, plot_h: f32) {
    ui.add_space(SECTION_PAD);
    match pane.source {
        TempoSource::Tap => tap_trigger_graph(ui, theme, pane, wave_h),
        TempoSource::Ext => {
            if let Some(live) = pane.live.as_ref() {
                live_capture_wave(ui, theme, &live.wave, wave_h);
            }
        }
    }
    ui.add_space(SECTION_PAD);
    match pane.source {
        TempoSource::Tap => tempo_bpm_plot(
            ui,
            theme,
            &pane.tap_estimates,
            pane.track_bpm,
            plot_h,
            tap_plot_id(),
            "no estimates yet",
        ),
        TempoSource::Ext => {
            if let Some(live) = pane.live.as_ref() {
                let points: Vec<(f32, f32)> = live
                    .history
                    .iter()
                    .map(|point| (point.age, point.bpm))
                    .collect();
                tempo_bpm_plot(
                    ui,
                    theme,
                    &points,
                    pane.track_bpm,
                    plot_h,
                    live_plot_id(),
                    "no readings yet",
                );
            }
        }
    }
}

/// Render `add` in an invisible child ui spanning `column` and return its result plus the
/// content's measured height. Invisible uis paint nothing and take no input, so this is
/// side-effect free; interactive widgets must use a non-interactive sense in the pass.
fn measure_invisible<R>(ui: &mut Ui, column: Rect, add: impl FnOnce(&mut Ui) -> R) -> (R, f32) {
    let mut measure = ui.new_child(
        egui::UiBuilder::new()
            .invisible()
            .max_rect(column)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    let ret = add(&mut measure);
    let height = measure.min_rect().height();
    (ret, height)
}

/// The tempo column inside the player region (ADR-0043, extended by ADR-0044; presented
/// as a pane since ADR-0047, formerly the tap-tempo modal): one pane, two sources
/// (Tap, Ext) with an independent auto-apply flag (ADR-0047 amendment). The pane
/// consumes the column's full height in every state: the fixed sections (source
/// selector, BPM pill, rate preview row with the apply button, notice) keep their
/// natural height and
/// the flexible middle takes all that remains down to the column bottom — both sources
/// render the same two graphs there, the capture graph and the BPM plot sharing it
/// ([`LIVE_WAVE_SHARE`] to the capture graph, each at or above its minimum). When the
/// column is too short for the fixed sections and the flexible minimums, the pane falls
/// back to one scrolling column, so every section — the plot last in both sources —
/// stays reachable and nothing is clipped unreachably. The pane carries no hotkey
/// legend: the source selector's pills explain their shortcuts in tooltips
/// ([`tempo_source_tooltip`]).
///
/// All content is inset from the pane frame's inner rect by [`TEMPO_CONTENT_PAD`] on
/// every side, inside each clipping region: egui rounds a scroll area's content rect
/// to whole physical pixels but leaves its clip rect unsnapped, so content laid out
/// flush against the clip edge loses up to half a physical pixel of its edge glyphs at
/// fractional pixel densities.
fn tempo_pane(ui: &mut Ui, theme: &Theme, pane: &TempoPane, out: &mut Vec<Input>) {
    let outer = ui.max_rect();
    let column = outer.shrink2(vec2(TEMPO_CONTENT_PAD, TEMPO_CONTENT_PAD));

    // Measure the natural heights invisibly before rendering anything for real. Both
    // sources render the two graphs, so the flexible minimums always count.
    let (_, fixed_h) = measure_invisible(ui, column, |ui| {
        tempo_fixed_sections(ui, theme, pane, out, Sense::hover())
    });
    let (_, flexible_min_h) = measure_invisible(ui, column, |ui| {
        tempo_flexible(ui, theme, pane, LIVE_WAVE_MIN_HEIGHT, LIVE_PLOT_MIN_HEIGHT)
    });

    // The content fills the whole column down to its bottom; the clipping viewport
    // extends TEMPO_CONTENT_PAD past it on every side, so the content inside never
    // sits flush against a clip edge.
    let pad = vec2(TEMPO_CONTENT_PAD, TEMPO_CONTENT_PAD);
    let top_viewport = column.expand2(pad);
    let min_total_h = fixed_h + flexible_min_h;
    let leftover = (column.height() - min_total_h).max(0.0);
    let fill = column.height() >= min_total_h;

    // Render `add` in a child ui inset from `ui`'s rect by TEMPO_CONTENT_PAD on every
    // side, inheriting the parent's clip rect: the inset, not the clip, keeps content
    // clear of the clip edge (see the fn doc). A scope rather than a bare child ui, so
    // the used rect reaches the parent and a scroll area measures the content's full
    // size and can scroll to all of it.
    fn inset_content<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
        let max_rect = ui
            .max_rect()
            .shrink2(vec2(TEMPO_CONTENT_PAD, TEMPO_CONTENT_PAD));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(max_rect)
                .layout(*ui.layout()),
            add,
        )
        .inner
    }

    if fill {
        // The top region's content fills it exactly, so the scroll area never shows a
        // bar; it stays as insurance so a measurement off by a pixel scrolls instead of
        // clipping.
        let mut top_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(top_viewport)
                .layout(egui::Layout::top_down(egui::Align::Min))
                .id_salt("tempo-top"),
        );
        top_ui.shrink_clip_rect(top_viewport);
        ScrollArea::vertical()
            .id_salt("tempo-pane-scroll")
            .show(&mut top_ui, |ui| {
                inset_content(ui, |content| {
                    tempo_fixed_sections(content, theme, pane, out, Sense::click());
                    // The two graphs share the flexible height: the capture graph takes
                    // LIVE_WAVE_SHARE, the plot the rest, each at or above its minimum.
                    let viz_total = LIVE_WAVE_MIN_HEIGHT + LIVE_PLOT_MIN_HEIGHT + leftover;
                    let wave_h = (viz_total * LIVE_WAVE_SHARE).clamp(
                        LIVE_WAVE_MIN_HEIGHT,
                        (viz_total - LIVE_PLOT_MIN_HEIGHT).max(LIVE_WAVE_MIN_HEIGHT),
                    );
                    let plot_h = viz_total - wave_h;
                    tempo_flexible(content, theme, pane, wave_h, plot_h);
                });
            });
    } else {
        // Too short for the fixed sections and the flexible minimums: one scrolling
        // column, so every section stays reachable.
        ScrollArea::vertical()
            .id_salt("tempo-pane-scroll")
            .show(ui, |ui| {
                inset_content(ui, |content| {
                    tempo_fixed_sections(content, theme, pane, out, Sense::click());
                    tempo_flexible(
                        content,
                        theme,
                        pane,
                        LIVE_WAVE_MIN_HEIGHT,
                        LIVE_PLOT_MIN_HEIGHT,
                    );
                });
            });
    }
    // Child uis do not grow their parent: expand the pane frame's content ui to the
    // column so the focus frame spans the full column height in both modes.
    ui.expand_to_include_rect(outer);
}

/// Horizontal padding inside a mode-selector segment, around the key pill and label.
const TEMPO_SEGMENT_PAD_X: f32 = 8.0;
/// Vertical padding inside a mode-selector segment.
const TEMPO_SEGMENT_PAD_Y: f32 = 4.0;
/// The gap between a mode-selector segment's key pill and its label.
const TEMPO_SEGMENT_KEY_GAP: f32 = 6.0;
/// The gap between mode-selector segments in a row.
const TEMPO_SEGMENT_GAP: f32 = 8.0;

/// The laid-out parts of one mode-selector segment: its size and the galleys the
/// render paints. Computed once and shared by the selector's row layout and the
/// segment render, so the wrapped rows and the painting cannot drift apart.
struct TempoSegmentParts {
    size: Vec2,
    key_galley: Arc<Galley>,
    text_galley: Arc<Galley>,
    key_size: Vec2,
    key_shift: f32,
}

fn tempo_source_segment_parts(
    ui: &Ui,
    theme: &Theme,
    key: &str,
    label: &str,
    key_color: Color32,
    text_color: Color32,
) -> TempoSegmentParts {
    let key_font = theme.pill_font_id();
    let key_shift = text_shift(ui, &key_font);
    let key_galley = ui
        .painter()
        .layout_no_wrap(key.to_owned(), key_font, key_color);
    let text_galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        TextStyle::Body.resolve(ui.style()),
        text_color,
    );
    let key_size = vec2(
        key_galley.mesh_bounds.width() + 2.0 * PILL_PAD_X,
        pill_height(&key_galley, 0.0, key_shift),
    );
    let width = 2.0 * TEMPO_SEGMENT_PAD_X
        + key_size.x
        + TEMPO_SEGMENT_KEY_GAP
        + text_galley.mesh_bounds.width();
    let height = key_size.y.max(text_galley.rect.height()) + 2.0 * TEMPO_SEGMENT_PAD_Y;
    TempoSegmentParts {
        size: vec2(width, height),
        key_galley,
        text_galley,
        key_size,
        key_shift,
    }
}

/// One row of the source selector: its pills' indices, packed width and height.
struct SelectorRow {
    segments: Vec<usize>,
    width: f32,
    height: f32,
}

/// One pill of the tempo source selector: a source pill (key pill + label, lit while
/// that source is active) or the auto-apply flag pill (status-bar toggle language,
/// lit while the flag is on).
enum SelectorPill<'a> {
    Source(TempoSource, &'a str, &'a str),
    AutoApply,
}

/// The laid-out parts of a text-only pill (the auto-apply flag pill and the apply
/// button): its size, label galley, color and text shift, shared by the layout and the
/// pill render so the two cannot drift apart.
struct TextPillParts {
    size: Vec2,
    galley: Arc<Galley>,
    color: Color32,
    shift: f32,
}

fn text_pill_parts(ui: &Ui, label: &str, color: Color32) -> TextPillParts {
    let font = TextStyle::Body.resolve(ui.style());
    let shift = text_shift(ui, &font);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let size = vec2(
        galley.mesh_bounds.width() + 2.0 * TEMPO_SEGMENT_PAD_X,
        galley.rect.height() + 2.0 * TEMPO_SEGMENT_PAD_Y,
    );
    TextPillParts {
        size,
        galley,
        color,
        shift,
    }
}

/// The status-bar toggle pills' color language: dim while off, green while on.
fn toggle_pill_color(theme: &Theme, on: bool) -> Color32 {
    theme.color(if on {
        ColorName::Green
    } else {
        ColorName::Subtext0
    })
}

/// The tempo pane's source selector (ADR-0044, amended by ADR-0047): two source
/// pills — Tap and EXT — the active one highlighted, each carrying its key pill so
/// the mouse and keyboard affordances match, plus the auto-apply flag pill in the
/// status-bar toggle language. Clicking a source pill dispatches
/// `Action::SelectTempoSource`, the same action the source keys send; clicking the
/// flag pill dispatches `Action::ToggleAutoApply`. The pills wrap in a narrow
/// column, and every row is centered horizontally: the wrapped layout left-aligns
/// its rows, which left the selector hugging the column's left edge while the rest
/// of the pane centers.
fn tempo_source_selector(
    ui: &mut Ui,
    theme: &Theme,
    pane: &TempoPane,
    out: &mut Vec<Input>,
    sense: Sense,
) {
    let pills = [
        SelectorPill::Source(TempoSource::Tap, "Tap", pane.tap.as_str()),
        SelectorPill::Source(TempoSource::Ext, "EXT", pane.mode.as_str()),
        SelectorPill::AutoApply,
    ];
    let key_color = theme.color(ColorName::Peach);
    let text_color = ui.visuals().text_color();
    let sizes: Vec<Vec2> = pills
        .iter()
        .map(|pill| match pill {
            SelectorPill::Source(_, label, key) => {
                tempo_source_segment_parts(ui, theme, key, label, key_color, text_color).size
            }
            SelectorPill::AutoApply => {
                text_pill_parts(ui, "Autoapply", toggle_pill_color(theme, pane.auto_apply)).size
            }
        })
        .collect();
    // Greedy wrap into rows, the same rule the wrapped layout uses: a segment starts
    // a new row when it does not fit the remaining width.
    let width = ui.available_width();
    let mut rows: Vec<SelectorRow> = Vec::new();
    let mut row = SelectorRow {
        segments: Vec::new(),
        width: 0.0,
        height: 0.0,
    };
    for (index, size) in sizes.iter().enumerate() {
        let packed = if row.segments.is_empty() {
            size.x
        } else {
            row.width + TEMPO_SEGMENT_GAP + size.x
        };
        if !row.segments.is_empty() && packed > width {
            rows.push(std::mem::replace(
                &mut row,
                SelectorRow {
                    segments: Vec::new(),
                    width: 0.0,
                    height: 0.0,
                },
            ));
        }
        row.width = if row.segments.is_empty() {
            size.x
        } else {
            row.width + TEMPO_SEGMENT_GAP + size.x
        };
        row.height = row.height.max(size.y);
        row.segments.push(index);
    }
    if !row.segments.is_empty() {
        rows.push(row);
    }
    let row_gap = ui.spacing().item_spacing.y;
    let total_h = rows.iter().map(|row| row.height).sum::<f32>()
        + row_gap * rows.len().saturating_sub(1) as f32;
    // Allocate the full width so the parent's centering layout cannot shift the rows,
    // then center each row inside it.
    let (bounds, _) = ui.allocate_exact_size(vec2(width.max(0.0), total_h), Sense::hover());
    let mut y = bounds.top();
    for row in &rows {
        let mut x = bounds.center().x - row.width / 2.0;
        for &index in &row.segments {
            let size = sizes[index];
            let rect = Rect::from_min_size(pos2(x, y + (row.height - size.y) / 2.0), size);
            match &pills[index] {
                SelectorPill::Source(source, label, key) => {
                    tempo_source_segment(
                        ui,
                        theme,
                        pane,
                        (*source, *label, *key),
                        rect,
                        out,
                        sense,
                    );
                }
                SelectorPill::AutoApply => {
                    tempo_auto_apply_pill(ui, theme, pane, rect, out, sense);
                }
            }
            x += size.x + TEMPO_SEGMENT_GAP;
        }
        y += row.height + row_gap;
    }
}

/// One source pill of the selector: the key pill and the source's name inside a
/// clickable pill, highlighted while that source is active, painted into `rect`
/// as laid out by [`tempo_source_selector`], with a tooltip explaining the
/// source's shortcuts ([`tempo_source_tooltip`]).
/// `segment` is (source, label, key) as built by [`tempo_source_selector`].
fn tempo_source_segment(
    ui: &mut Ui,
    theme: &Theme,
    pane: &TempoPane,
    segment: (TempoSource, &str, &str),
    rect: Rect,
    out: &mut Vec<Input>,
    sense: Sense,
) {
    let (source, label, key) = segment;
    let on = source == pane.source;
    let key_color = theme.color(ColorName::Peach);
    let text_color = if on {
        theme.color(ColorName::Sky)
    } else {
        theme.color(ColorName::Subtext0)
    };
    let parts = tempo_source_segment_parts(ui, theme, key, label, key_color, text_color);
    let mut response = ui.interact(rect, tempo_source_button_id(source), sense);
    if sense.senses_click() {
        // Only the real render attaches the tooltip: the invisible measuring pass
        // is disabled, so its response could never hover, and it must not register
        // the widget's accessibility description twice either.
        response = response.on_hover_text(tempo_source_tooltip(pane, source));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        out.push(Input::Action(Action::SelectTempoSource(source)));
    }
    let fill = match (on, response.hovered()) {
        (false, false) => BUTTON_FILL_OFF,
        (false, true) => BUTTON_FILL_OFF + BUTTON_FILL_HOVER,
        (true, false) => BUTTON_FILL_ON,
        (true, true) => BUTTON_FILL_ON + BUTTON_FILL_HOVER,
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, rect.height() / 2.0, text_color.linear_multiply(fill));
    if on {
        painter.rect_stroke(
            rect,
            rect.height() / 2.0,
            Stroke::new(1.0, text_color),
            StrokeKind::Inside,
        );
    }
    let key_rect = Rect::from_min_size(
        egui::pos2(
            rect.left() + TEMPO_SEGMENT_PAD_X,
            rect.center().y - parts.key_size.y / 2.0,
        ),
        parts.key_size,
    );
    paint_pill_at(
        ui,
        key_rect,
        parts.key_galley,
        key_color,
        key_color.linear_multiply(PILL_FILL),
        parts.key_shift,
    );
    let text_pos = egui::pos2(
        key_rect.right() + TEMPO_SEGMENT_KEY_GAP,
        rect.center().y - parts.text_galley.rect.center().y,
    );
    painter.galley(text_pos, parts.text_galley, text_color);
}

/// The auto-apply flag pill of the selector, painted into `rect` as laid out by
/// [`tempo_source_selector`]: the status-bar toggle pills' language — dim while the
/// flag is off, green while on, brightening under the pointer. Clicking dispatches
/// `Action::ToggleAutoApply`; the tooltip explains the flag ([`tempo_auto_apply_tooltip`]).
fn tempo_auto_apply_pill(
    ui: &mut Ui,
    theme: &Theme,
    pane: &TempoPane,
    rect: Rect,
    out: &mut Vec<Input>,
    sense: Sense,
) {
    let on = pane.auto_apply;
    let parts = text_pill_parts(ui, "Autoapply", toggle_pill_color(theme, on));
    let mut response = ui.interact(rect, tempo_auto_apply_button_id(), sense);
    if sense.senses_click() {
        // Only the real render attaches the tooltip, as in [`tempo_source_segment`].
        response = response.on_hover_text(tempo_auto_apply_tooltip(pane));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        out.push(Input::Action(Action::ToggleAutoApply));
    }
    let fill = match (on, response.hovered()) {
        (false, false) => BUTTON_FILL_OFF,
        (false, true) => BUTTON_FILL_OFF + BUTTON_FILL_HOVER,
        (true, false) => BUTTON_FILL_ON,
        (true, true) => BUTTON_FILL_ON + BUTTON_FILL_HOVER,
    };
    paint_pill_at(
        ui,
        rect,
        parts.galley,
        parts.color,
        parts.color.linear_multiply(fill),
        parts.shift,
    );
}

/// The apply button's color: the pane's accent while a rate is computable, dimmed
/// (Subtext0, the status-pill off language) when none is.
fn apply_pill_color(theme: &Theme, lit: bool) -> Color32 {
    theme.color(if lit {
        ColorName::Sky
    } else {
        ColorName::Subtext0
    })
}

/// The apply button of the tempo pane (ADR-0047 amendment): a text-only pill beneath
/// the rate preview, in the pane's accent while a rate is computable and dimmed
/// (Subtext0, the status-pill off language) when none is — the app applies nothing
/// then, as with the apply key. Clicking dispatches `Action::ApplyTapTempo` through
/// the out vec, exactly like the auto-apply pill dispatches `ToggleAutoApply`; the
/// tooltip names the dynamic apply key. Rendered in both the measuring and the real
/// pass, so the fixed-section measurement carries it.
fn tempo_apply_pill(
    ui: &mut Ui,
    theme: &Theme,
    pane: &TempoPane,
    out: &mut Vec<Input>,
    sense: Sense,
) {
    let lit = pane.rate.is_some();
    let parts = text_pill_parts(ui, "Apply", apply_pill_color(theme, lit));
    let (rect, _) = ui.allocate_exact_size(parts.size, Sense::hover());
    let mut response = ui.interact(rect, tempo_apply_button_id(), sense);
    if sense.senses_click() {
        // Only the real render attaches the tooltip, as in [`tempo_source_segment`].
        response = response.on_hover_text(tempo_apply_tooltip(pane));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        out.push(Input::Action(Action::ApplyTapTempo));
    }
    let fill = match (lit, response.hovered()) {
        (false, false) => BUTTON_FILL_OFF,
        (false, true) => BUTTON_FILL_OFF + BUTTON_FILL_HOVER,
        (true, false) => BUTTON_FILL_ON,
        (true, true) => BUTTON_FILL_ON + BUTTON_FILL_HOVER,
    };
    paint_pill_at(
        ui,
        rect,
        parts.galley,
        parts.color,
        parts.color.linear_multiply(fill),
        parts.shift,
    );
}

/// The tap trigger graph of the tempo pane's Tap source (ADR-0047 amendment): the
/// recorded tap triggers as a sequence of keyboard-trigger markers — thin vertical
/// spikes rising from the bottom edge at each mark's age position, in the theme's sky —
/// on the same framed background as the Ext capture wave and on the same ~30 s time
/// axis as the BPM plot (age 0 at the right edge, oldest at the left, the app-pruned
/// ring window). The tap count renders inside the graph as weak small text in the
/// top-left corner (ADR-0047 amendment); empty marks render a centered hint, like the
/// Ext wave before its first reading.
fn tap_trigger_graph(ui: &mut Ui, theme: &Theme, pane: &TempoPane, height: f32) {
    let marks = &pane.tap_marks;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.interact(rect, tap_wave_id(), Sense::hover());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 2.0, visuals.extreme_bg_color);
    graph_caption(ui, &painter, rect, "capture");
    if pane.taps > 0 {
        let plural = if pane.taps == 1 { "tap" } else { "taps" };
        painter.text(
            egui::pos2(rect.left() + 4.0, rect.top() + 2.0),
            Align2::LEFT_TOP,
            format!("{} {plural}", pane.taps),
            TextStyle::Small.resolve(ui.style()),
            visuals.weak_text_color(),
        );
    }
    if marks.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "no taps yet",
            TextStyle::Body.resolve(ui.style()),
            visuals.weak_text_color(),
        );
        return;
    }
    // Markers rise from the bottom edge (inset like the plot's inner padding) to a
    // third of the height from the top, so the sequence reads as a trigger lane.
    let bottom = rect.bottom() - 2.0;
    let top = rect.top() + rect.height() / 3.0;
    let x = |age: f32| rect.right() - (age / LIVE_WINDOW_SECONDS).clamp(0.0, 1.0) * rect.width();
    let stroke = Stroke::new(2.0, theme.color(ColorName::Sky));
    for &age in marks {
        let x = x(age);
        painter.line_segment([egui::pos2(x, bottom), egui::pos2(x, top)], stroke);
    }
}

/// The capture waveform of the tempo pane's Ext source (ADR-0044): the last
/// ~30 s of input level peaks as scrolling min/max columns, oldest at the left —
/// the file waveform's column pattern painted straight from the ViewModel's
/// snapshot, raw `Painter` primitives; `Picture`/`MidCache` stay file-typed.
fn live_capture_wave(ui: &mut Ui, theme: &Theme, wave: &[LivePeak], height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.interact(rect, live_wave_id(), Sense::hover());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 2.0, visuals.extreme_bg_color);
    graph_caption(ui, &painter, rect, "capture");
    let mid = rect.center().y;
    let half = rect.height() / 2.0;
    painter.line_segment(
        [egui::pos2(rect.left(), mid), egui::pos2(rect.right(), mid)],
        Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.5)),
    );
    if wave.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "listening…",
            TextStyle::Body.resolve(ui.style()),
            visuals.weak_text_color(),
        );
        return;
    }
    let column = rect.width() / wave.len() as f32;
    let stroke = Stroke::new(1.0, theme.color(ColorName::Sky));
    for (index, peak) in wave.iter().enumerate() {
        let x = rect.left() + (index as f32 + 0.5) * column;
        let top = mid - peak.max.clamp(-1.0, 1.0) * half;
        let bottom = (mid - peak.min.clamp(-1.0, 1.0) * half).max(top + 1.0);
        painter.line_segment([egui::pos2(x, top), egui::pos2(x, bottom)], stroke);
    }
}

/// The BPM-over-time plot shared by both tempo sources (ADR-0044, ADR-0047 amendment):
/// the `(age, BPM)` points — Ext's reading history, Tap's tapped estimates — as a line
/// over the same ~30 s window as the capture graph (age 0 at the right edge, oldest at
/// the left), plus a dashed horizontal reference at the track's tempo when one is
/// usable — visually distinct from the data, in the status green with its BPM labeled.
/// `id` is the source's stable plot id and `empty_text` its empty-state hint. Raw
/// `Painter` primitives, no plot dependency.
fn tempo_bpm_plot(
    ui: &mut Ui,
    theme: &Theme,
    points: &[(f32, f32)],
    track_bpm: Option<f32>,
    height: f32,
    id: Id,
    empty_text: &str,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.interact(rect, id, Sense::hover());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 2.0, visuals.extreme_bg_color);
    graph_caption(ui, &painter, rect, "detected BPM");
    let font = TextStyle::Small.resolve(ui.style());
    let sky = theme.color(ColorName::Sky);
    let green = theme.color(ColorName::Green);
    let inner = rect.shrink2(vec2(2.0, 10.0));
    // The y range covers the readings and the track reference, padded so the
    // line never touches the frame; a flat history still gets a visible span.
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for &(_, bpm) in points {
        lo = lo.min(bpm);
        hi = hi.max(bpm);
    }
    if let Some(track) = track_bpm {
        lo = lo.min(track);
        hi = hi.max(track);
    }
    let (lo, hi) = if lo.is_finite() {
        let mid = (lo + hi) / 2.0;
        let half = ((hi - lo) / 2.0).max(LIVE_PLOT_MIN_SPAN / 2.0) * 1.2;
        (mid - half, mid + half)
    } else {
        (0.0, 1.0)
    };
    let y = |bpm: f32| inner.bottom() - (bpm - lo) / (hi - lo) * inner.height();
    let x = |age: f32| inner.right() - (age / LIVE_WINDOW_SECONDS).clamp(0.0, 1.0) * inner.width();
    if let Some(track) = track_bpm {
        let y = y(track);
        let mut x0 = inner.left();
        while x0 < inner.right() {
            let x1 = (x0 + LIVE_PLOT_DASH).min(inner.right());
            painter.line_segment(
                [egui::pos2(x0, y), egui::pos2(x1, y)],
                Stroke::new(1.0, green),
            );
            x0 += 2.0 * LIVE_PLOT_DASH;
        }
        painter.text(
            egui::pos2(inner.left() + 2.0, y - 2.0),
            Align2::LEFT_BOTTOM,
            format!("track {} BPM", format::bpm(track)),
            font.clone(),
            green,
        );
    }
    if points.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            empty_text,
            font,
            visuals.weak_text_color(),
        );
    } else {
        let points: Vec<egui::Pos2> = points
            .iter()
            .map(|&(age, bpm)| egui::pos2(x(age), y(bpm)))
            .collect();
        for &point in &points {
            painter.circle_filled(point, 2.0, sky);
        }
        if points.len() == 1 {
            painter.circle_filled(points[0], 2.5, sky);
        } else {
            painter.line(points, Stroke::new(1.5, sky));
        }
    }
}

fn modals(ui: &Ui, theme: &Theme, view: &ViewModel) {
    let ctx = ui.ctx();
    match &view.modal {
        Some(Modal::ShelfPicker {
            filter,
            items,
            selected,
        }) => {
            egui::Modal::new(Id::unique("shelf-picker")).show(ctx, |ui| {
                picker(ui, filter, items, *selected);
            });
        }
        Some(Modal::Confirm { text, yes, no }) => {
            egui::Modal::new(Id::unique("confirm")).show(ctx, |ui| {
                egui::Frame::new().inner_margin(INNER_PAD).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(RichText::new(text).strong());
                    ui.add_space(SECTION_PAD);
                    ui.horizontal(|ui| {
                        key_pill(ui, theme, yes);
                        ui.label("yes");
                        ui.add_space(16.0);
                        key_pill(ui, theme, no);
                        ui.label("no");
                    });
                });
            });
        }
        None => {}
    }
    if let Some(rows) = &view.help {
        egui::Modal::new(Id::unique("help")).show(ctx, |ui| {
            ui.label(RichText::new("Keys").strong());
            egui::Grid::new("help-grid")
                .num_columns(2)
                .spacing(vec2(16.0, 4.0))
                .show(ui, |ui| {
                    for (keys, description) in rows
                        .iter()
                        .map(|(k, d)| (k.as_str(), d.as_str()))
                        .chain(WAVE_HELP)
                    {
                        key_pill(ui, theme, keys);
                        ui.label(description);
                        ui.end_row();
                    }
                });
        });
    }
}

fn picker(ui: &mut Ui, filter: &str, items: &[PickerItem], selected: usize) {
    ui.set_min_width(320.0);
    ui.label(RichText::new("Add to shelf").strong());
    ui.monospace(format!("> {filter}_"));
    ui.separator();
    let visuals = ui.visuals().clone();
    for (index, item) in items.iter().enumerate() {
        let text = match item {
            // Ctrl+N picks from the unfiltered list, which is what is shown while the filter is empty.
            PickerItem::Shelf { name, count } if filter.is_empty() && index < 9 => {
                format!("{}  {name} ({count})", index + 1)
            }
            PickerItem::Shelf { name, count } => format!("{name} ({count})"),
            PickerItem::NewShelf { name } => format!("+ New shelf \"{name}\""),
        };
        let mut text = RichText::new(text);
        if index == selected {
            text = text
                .background_color(visuals.selection.bg_fill)
                .color(visuals.selection.stroke.color);
        }
        ui.add(egui::Label::new(text).selectable(false));
    }
    if items.is_empty() {
        ui.weak("Type a name to create a shelf.");
    }
}

#[cfg(test)]
mod tests;

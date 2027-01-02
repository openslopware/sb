//! Headless UI tests: real egui passes with synthetic `RawInput`, no window and no GPU.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use egui::epaint::RectShape;
use egui::{
    Color32, Context, Event, FontId, FullOutput, Modifiers, MouseWheelSource, MouseWheelUnit,
    PointerButton, Pos2, RawInput, Rect, Shape, TouchPhase, ViewportCommand, ViewportId,
    ViewportInfo, pos2, vec2,
};
use sb_core::fakes::{DemoApp, FakeAnalysis, FakeOutputDevices, ManualClock, MemStateStore};
use sb_core::{
    Action, AppHandle, Basis, BeatPhase, EntryKind, Facet, FacetKind, FacetValue, FittedGrid,
    FolderTempo, Frame, IndexPersistence, IndexStatus, Input, Key, KeyPress, ListView, LivePeak,
    LiveTempo, LiveTempoPoint, Mods, NowPlaying, OutputTarget, Pane, PhaseState, PlayState,
    ScanCoverage, StateKey, SyncPane, SyncPeerRow, Tempo, TempoMap, TempoPane, TempoReading,
    TempoSource, TempoSpan, TreeRow, ViewModel, ViewsState,
};

use super::*;

/// Wraps `DemoApp` and records every input the frontend dispatches.
struct Recorder {
    inner: DemoApp,
    log: Rc<RefCell<Vec<Input>>>,
}

impl AppHandle for Recorder {
    fn dispatch(&mut self, input: Input) {
        self.log.borrow_mut().push(input.clone());
        self.inner.dispatch(input);
    }
    fn tick(&mut self) -> bool {
        self.inner.tick()
    }
    fn view(&self) -> &ViewModel {
        self.inner.view()
    }
    fn should_quit(&self) -> bool {
        self.inner.should_quit()
    }

    fn close(&mut self) {
        self.inner.close()
    }
}

struct Fixed(ViewModel);

impl AppHandle for Fixed {
    fn dispatch(&mut self, _: Input) {}
    fn tick(&mut self) -> bool {
        false
    }
    fn view(&self) -> &ViewModel {
        &self.0
    }
    fn should_quit(&self) -> bool {
        false
    }

    fn close(&mut self) {}
}

struct Harness {
    ctx: Context,
    frontend: Frontend,
    log: Rc<RefCell<Vec<Input>>>,
    /// The store the frontend loaded its starting cells from and saves changes to; a clone
    /// shares the same underlying state.
    state: MemStateStore,
    time: f64,
    size: egui::Vec2,
    pointer: Pos2,
    /// Native pixels-per-point sent as viewport info, so fractional densities round
    /// without triggering egui's zoom-factor rescale of the screen rect.
    native_ppp: Option<f32>,
}

/// A store holding the given slices, as a returning user's state file would.
fn store_with(layout: Layout, waveform: Waveform) -> MemStateStore {
    MemStateStore::new()
        .with(StateKey::Layout, toml::Value::try_from(layout).unwrap())
        .with(StateKey::Waveform, toml::Value::try_from(waveform).unwrap())
}

impl Harness {
    fn new() -> Self {
        Self::with_size(vec2(1200.0, 800.0))
    }

    fn with_size(size: egui::Vec2) -> Self {
        Self::with_state_and_size(MemStateStore::new(), size)
    }

    /// A harness whose frontend loads its starting cells from `state`.
    fn with_state(state: MemStateStore) -> Self {
        Self::with_state_and_size(state, vec2(1200.0, 800.0))
    }

    fn with_state_and_size(state: MemStateStore, size: egui::Vec2) -> Self {
        let log = Rc::new(RefCell::new(Vec::new()));
        let app = Recorder {
            inner: DemoApp::new(),
            log: log.clone(),
        };
        Self::run(Box::new(app), log, size, state)
    }

    fn layout(&self) -> Layout {
        self.frontend.layout
    }

    fn zoom(&self) -> Option<f64> {
        self.frontend.zoom.zoom_seconds
    }

    /// A frontend over an app whose view never changes; dispatched input is dropped.
    fn showing(view: ViewModel) -> Self {
        Self::showing_with_size(view, vec2(1200.0, 800.0))
    }

    fn showing_with_size(view: ViewModel, size: egui::Vec2) -> Self {
        // The layout is pinned so geometry tests do not depend on the first-run
        // default; the first-run default has its own tests.
        Self::run(
            Box::new(Fixed(view)),
            Rc::default(),
            size,
            store_with(
                Layout {
                    player_height: Some(Layout::PLAYER_DEFAULT_HEIGHT),
                    ..Layout::default()
                },
                Waveform::default(),
            ),
        )
    }

    fn showing_with_theme(view: ViewModel, theme: crate::Theme) -> Self {
        let mut h = Self::showing(view);
        h.frontend.theme = theme.clone();
        crate::install(&h.ctx, &theme);
        h.settle();
        h
    }

    fn run(
        app: Box<dyn AppHandle>,
        log: Rc<RefCell<Vec<Input>>>,
        size: egui::Vec2,
        state: MemStateStore,
    ) -> Self {
        let theme = crate::Theme::default();
        let mut h = Self {
            ctx: Context::default(),
            frontend: Frontend::new(app, theme.clone(), Arc::new(state.clone())),
            log,
            state,
            time: 0.0,
            size,
            pointer: Pos2::ZERO,
            native_ppp: None,
        };
        h.ctx.set_fonts(crate::fonts::definitions(&theme));
        h.settle();
        h
    }

    /// One frame, as eframe runs it: keyboard hook, `tick`, then the UI pass.
    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.time += 0.05;
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            viewports: [(
                ViewportId::ROOT,
                ViewportInfo {
                    native_pixels_per_point: self.native_ppp,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        self.frontend.take_keyboard(&mut raw.events);
        let frontend = &mut self.frontend;
        let mut output = self.ctx.run_ui(raw, |ui| {
            frontend.logic(ui.ctx());
            frontend.show(ui);
        });
        output.textures_delta.clear();
        output
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.frame(vec![]);
        }
    }

    /// Sets the native pixels-per-point sent as viewport info (fractional densities round
    /// without egui's zoom-factor rescale of the screen rect).
    fn set_native_ppp(&mut self, ppp: f32) {
        self.native_ppp = Some(ppp);
    }

    fn take_log(&self) -> Vec<Input> {
        std::mem::take(&mut *self.log.borrow_mut())
    }

    fn view(&self) -> &ViewModel {
        self.frontend.app.view()
    }

    fn rect(&self, id: Id) -> Rect {
        self.ctx
            .read_response(id)
            .unwrap_or_else(|| panic!("no widget {id:?} in the last frame"))
            .rect
    }

    fn press(&mut self, at: Pos2) {
        self.press_button(at, PointerButton::Primary);
    }

    fn press_button(&mut self, at: Pos2, button: PointerButton) {
        self.pointer = at;
        self.frame(vec![
            Event::PointerMoved(at),
            Event::PointerButton {
                pos: at,
                button,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
    }

    fn move_to(&mut self, at: Pos2) {
        self.pointer = at;
        self.frame(vec![Event::PointerMoved(at)]);
    }

    fn release(&mut self) {
        self.release_button(PointerButton::Primary);
    }

    fn release_button(&mut self, button: PointerButton) {
        let at = self.pointer;
        self.frame(vec![Event::PointerButton {
            pos: at,
            button,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    fn click(&mut self, at: Pos2) {
        self.press(at);
        self.release();
    }

    fn wheel(&mut self, at: Pos2, unit: MouseWheelUnit, delta: egui::Vec2) {
        self.wheel_with(at, unit, delta, Modifiers::NONE);
    }

    fn wheel_with(
        &mut self,
        at: Pos2,
        unit: MouseWheelUnit,
        delta: egui::Vec2,
        modifiers: Modifiers,
    ) {
        self.move_to(at);
        self.scroll(unit, delta, TouchPhase::Move, modifiers);
    }

    /// One scroll event at the current pointer position.
    fn scroll(
        &mut self,
        unit: MouseWheelUnit,
        delta: egui::Vec2,
        phase: TouchPhase,
        modifiers: Modifiers,
    ) {
        self.frame(vec![Event::MouseWheel {
            unit,
            delta,
            phase,
            source: MouseWheelSource::Unknown,
            modifiers,
        }]);
    }
}

#[test]
fn first_run_player_default_is_fixed_and_the_browser_fills_the_rest() {
    // Large windows, empty store (first run): the player starts at its 500 default at
    // both sizes while the browser absorbs the whole window delta — not a fraction.
    let (h2000, _, _, _) = real_harness_with_size(&["a.wav"], vec2(1200.0, 2000.0));
    let (h1400, _, _, _) = real_harness_with_size(&["a.wav"], vec2(1200.0, 1400.0));
    let player2000 = h2000.frontend.player_rect.expect("player region").height();
    let player1400 = h1400.frontend.player_rect.expect("player region").height();
    assert!(
        (player2000 - Layout::PLAYER_DEFAULT_HEIGHT).abs() < 2.0,
        "the player starts at its 500 default: {player2000}"
    );
    assert!(
        (player1400 - Layout::PLAYER_DEFAULT_HEIGHT).abs() < 2.0,
        "the player default is fixed, not proportional: {player1400}"
    );
    assert_eq!(
        h2000.layout().player_height,
        Some(Layout::PLAYER_DEFAULT_HEIGHT),
        "the first-run default is persisted"
    );
    // The browser is the space above the player region (panels are adjacent).
    let browser2000 = h2000.frontend.player_rect.expect("player region").top();
    let browser1400 = h1400.frontend.player_rect.expect("player region").top();
    assert!(
        ((browser2000 - browser1400) - 600.0).abs() < 2.0,
        "the browser absorbs the whole window delta: {browser2000} vs {browser1400}"
    );
    // The status bar height is constant across window sizes.
    let status2000 = 2000.0 - (browser2000 + player2000);
    let status1400 = 1400.0 - (browser1400 + player1400);
    assert!(
        (15.0..60.0).contains(&status2000),
        "status bar height sane: {status2000}"
    );
    assert!(
        (status2000 - status1400).abs() < 2.0,
        "the status bar height is constant: {status2000} vs {status1400}"
    );
    assert_eq!(
        h2000.frontend.zoom,
        Waveform::default(),
        "the waveform slice still defaults"
    );
}

#[test]
fn first_run_small_window_clamps_the_player_default() {
    // 600pt window: the 500 default does not fit above the browser minimum, so the
    // player starts clamped and the browser sits at its 120 minimum.
    let (h, _, _, _) = real_harness_with_size(&["a.wav"], vec2(1200.0, 600.0));
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert_eq!(
        browser,
        Layout::FILES_MIN_HEIGHT,
        "the browser sits at its minimum: {browser}"
    );
    assert!(
        player < Layout::PLAYER_DEFAULT_HEIGHT,
        "the player default clamped down: {player}"
    );
    assert!(player > 300.0, "the remainder is substantial: {player}");
    let status = 600.0 - (browser + player);
    assert!(
        (15.0..60.0).contains(&status),
        "status bar height sane: {status}"
    );
}

#[test]
fn window_grow_keeps_the_player_size_and_the_browser_absorbs_the_delta() {
    // A returning user with 500 persisted at an 800pt window: growing the window leaves
    // the player untouched and the browser takes the whole delta (ADR-0047 amendment —
    // the player is the main element).
    let state = store_with(
        Layout {
            player_height: Some(500.0),
            ..Layout::default()
        },
        Waveform::default(),
    );
    let (mut h, _, _, _) = real_harness_with_size_and_state(&["a.wav"], vec2(1200.0, 800.0), state);
    let player_before = h.frontend.player_rect.expect("player region").height();
    let browser_before = h.frontend.player_rect.expect("player region").top();
    assert!((player_before - 500.0).abs() < 2.0, "{player_before}");

    h.size = vec2(1200.0, 1000.0);
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert!(
        (player - player_before).abs() < 2.0,
        "the player keeps its size on grow: {player_before} -> {player}"
    );
    assert!(
        ((browser - browser_before) - 200.0).abs() < 2.0,
        "the browser absorbs the whole delta: {browser_before} -> {browser}"
    );

    h.size = vec2(1200.0, 1400.0);
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert!(
        (player - player_before).abs() < 2.0,
        "the player still keeps its size: {player}"
    );
    assert!(
        ((browser - browser_before) - 600.0).abs() < 2.0,
        "the browser absorbed both deltas: {browser}"
    );
    assert_eq!(
        h.layout().player_height,
        Some(500.0),
        "the stored player height is untouched by resizes"
    );
}

#[test]
fn window_shrink_gives_the_delta_to_the_browser_first() {
    // A returning user with 500 persisted at a 1000pt window: a moderate shrink leaves
    // the player untouched and the browser gives the space back.
    let state = store_with(
        Layout {
            player_height: Some(500.0),
            ..Layout::default()
        },
        Waveform::default(),
    );
    let (mut h, _, _, _) =
        real_harness_with_size_and_state(&["a.wav"], vec2(1200.0, 1000.0), state);
    let browser_before = h.frontend.player_rect.expect("player region").top();

    h.size = vec2(1200.0, 800.0);
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert!(
        (player - 500.0).abs() < 2.0,
        "the player keeps its size on shrink: {player}"
    );
    assert!(
        ((browser_before - browser) - 200.0).abs() < 2.0,
        "the browser gives the delta back: {browser_before} -> {browser}"
    );
    assert_eq!(h.layout().player_height, Some(500.0));
}

#[test]
fn window_shrink_past_the_browser_minimum_is_transient_and_restores() {
    // A returning user with 800 persisted at a 1200pt window: shrinking past the point
    // where the browser hits its 120 minimum takes the rest from the player — but only
    // transiently. The stored height is not overwritten, so growing back restores it.
    let state = store_with(
        Layout {
            player_height: Some(800.0),
            ..Layout::default()
        },
        Waveform::default(),
    );
    let (mut h, _, _, _) =
        real_harness_with_size_and_state(&["a.wav"], vec2(1200.0, 1200.0), state);
    let player_before = h.frontend.player_rect.expect("player region").height();
    let browser_before = h.frontend.player_rect.expect("player region").top();
    assert!((player_before - 800.0).abs() < 2.0, "{player_before}");

    h.size = vec2(1200.0, 700.0);
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert_eq!(
        browser,
        Layout::FILES_MIN_HEIGHT,
        "the browser yielded to its minimum first: {browser}"
    );
    assert!(
        player < player_before,
        "the player gave way transiently: {player_before} -> {player}"
    );
    assert_eq!(
        h.layout().player_height,
        Some(800.0),
        "the transient clamp is not persisted"
    );

    h.size = vec2(1200.0, 1200.0);
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert!(
        (player - player_before).abs() < 2.0,
        "growing back restores the stored size: {player}"
    );
    assert!(
        (browser - browser_before).abs() < 2.0,
        "the browser returns to what it was: {browser}"
    );
}

#[test]
fn dragging_the_split_sets_the_player_height_and_stops_at_its_minimum() {
    // A returning user with 500 persisted at a 2000pt window. Dragging the split down
    // grows the browser until the player hits its 200 minimum — the user's "cannot size
    // it down" symptom, now with a small minimum; dragging up shrinks the browser to its
    // own minimum and the player fills the rest. Both drags persist the player height.
    // The literal pin guards the user-directed value against a constant drift.
    assert_eq!(
        Layout::PLAYER_MIN_HEIGHT,
        200.0,
        "the user-directed minimum"
    );
    let state = store_with(
        Layout {
            player_height: Some(500.0),
            ..Layout::default()
        },
        Waveform::default(),
    );
    let (mut h, _, _, _) =
        real_harness_with_size_and_state(&["a.wav"], vec2(1200.0, 2000.0), state);
    let rect = h.frontend.player_rect.expect("player region");
    // The player region spans from the browser's bottom edge to the status bar, so its
    // top + height is the height below the status bar.
    let available = rect.top() + rect.height();
    // Drag the panel's bottom edge — the player region's top edge — far down. The panel
    // resize handle is a ±3pt strip on that edge (egui's resize_grab_radius_side).
    let edge = h.frontend.player_rect.expect("player region").top();
    h.move_to(pos2(600.0, edge));
    h.press(pos2(600.0, edge));
    h.move_to(pos2(600.0, 1900.0));
    h.release();
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert!(
        (player - Layout::PLAYER_MIN_HEIGHT).abs() < 2.0,
        "the player stopped at its 200 minimum: {player}"
    );
    assert!(
        (browser - (available - Layout::PLAYER_MIN_HEIGHT)).abs() < 2.0,
        "the browser took everything above the player minimum: {browser}"
    );
    assert_eq!(
        h.layout().player_height,
        Some(Layout::PLAYER_MIN_HEIGHT),
        "the drag persisted the player height"
    );

    // Drag back up: the browser shrinks to its minimum and the player fills the rest.
    let edge = h.frontend.player_rect.expect("player region").top();
    h.move_to(pos2(600.0, edge));
    h.press(pos2(600.0, edge));
    h.move_to(pos2(600.0, 60.0));
    h.release();
    h.settle();
    let player = h.frontend.player_rect.expect("player region").height();
    let browser = h.frontend.player_rect.expect("player region").top();
    assert_eq!(
        browser,
        Layout::FILES_MIN_HEIGHT,
        "the browser stopped at its minimum: {browser}"
    );
    assert!(
        (player - (available - Layout::FILES_MIN_HEIGHT)).abs() < 2.0,
        "the player fills the rest: {player}"
    );
    assert_eq!(
        h.layout().player_height,
        Some((available - Layout::FILES_MIN_HEIGHT).round()),
        "the second drag persisted too"
    );
}

#[test]
fn a_persisted_player_height_wins_over_the_first_run_default() {
    // A returning user's 200 at an 800pt window: persisted wins over the 500 default.
    let state = store_with(
        Layout {
            player_height: Some(200.0),
            ..Layout::default()
        },
        Waveform::default(),
    );
    let (h, _, _, _) = real_harness_with_size_and_state(&["a.wav"], vec2(1200.0, 800.0), state);
    assert_eq!(
        h.layout().player_height,
        Some(200.0),
        "the persisted size wins"
    );
    let player = h.frontend.player_rect.expect("player region").height();
    assert!((player - 200.0).abs() < 2.0, "{player}");
}

#[test]
fn a_load_error_falls_back_to_the_first_run_default() {
    // An unreadable layout table starts like a first run: the default player height is
    // applied on the first frame and persisted.
    let state = MemStateStore::new();
    state.set_corrupt("state.toml.corrupt");
    let (h, _, _, _) = real_harness_with_size_and_state(&["a.wav"], vec2(1200.0, 1000.0), state);
    assert_eq!(
        h.layout().player_height,
        Some(Layout::PLAYER_DEFAULT_HEIGHT),
        "the first-run default applies"
    );
    assert_eq!(h.frontend.zoom, Waveform::default());
}

/// The `MinInnerSize` commands a frame's output carries for the root viewport (egui
/// drains them into `FullOutput::viewport_output` each pass).
fn min_size_commands(output: &FullOutput) -> Vec<Vec2> {
    output
        .viewport_output
        .get(&ViewportId::ROOT)
        .map(|viewport| {
            viewport
                .commands
                .iter()
                .filter_map(|command| match command {
                    ViewportCommand::MinInnerSize(size) => Some(*size),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_minimum_window_size_matrix() {
    // The computation per visibility combination, with a fixed status bar height and
    // frame margin: literal anchors pin the constants the minimum is built from.
    let (h, _, _, _) = real_harness(&["a.wav"]);
    let base = h.view().clone();
    assert!(base.tree_visible && base.shelves_visible && base.tempo.is_some());
    let with = |tree: bool, shelves: bool, tempo: bool| {
        let mut view = base.clone();
        view.tree_visible = tree;
        view.shelves_visible = shelves;
        if !tempo {
            view.tempo = None;
        }
        view
    };
    let status = 25.0;
    let frame_x = 16.0;
    let min = |view: &ViewModel| min_window_size(view, status, frame_x);
    // Widths: player = 264 transport + 240 tempo column + 6 gap + 16 frame = 526 with the
    // tempo pane, 280 without; top = 200 files + 300 shelves + 16 frame = 516, 316 shelves
    // only, 216 files only. Heights: 25 status + 200 player (+ 120 browser while the top
    // region is shown). While all three panes are visible the approved 640x400 floor
    // applies; any hidden pane gets the honest computed minimum (always smaller).
    assert_eq!(
        min(&with(true, true, true)),
        vec2(640.0, 400.0),
        "all visible keeps the approved floor"
    );
    assert_eq!(
        min_window_size(&with(true, true, true), 500.0, frame_x),
        vec2(640.0, 820.0),
        "the floor is a floor, not a cap: a taller status bar still raises the minimum"
    );
    assert_eq!(
        min(&with(false, true, true)),
        vec2(526.0, 345.0),
        "files hidden"
    );
    assert_eq!(
        min(&with(true, false, true)),
        vec2(526.0, 345.0),
        "shelves hidden"
    );
    assert_eq!(
        min(&with(true, true, false)),
        vec2(516.0, 345.0),
        "tempo hidden"
    );
    assert_eq!(
        min(&with(false, false, false)),
        vec2(280.0, 225.0),
        "only player"
    );
    assert_eq!(
        min(&with(false, false, true)),
        vec2(526.0, 225.0),
        "player + tempo only"
    );
    assert_eq!(
        min(&with(true, false, false)),
        vec2(280.0, 345.0),
        "files only"
    );
    assert_eq!(
        min(&with(false, true, false)),
        vec2(316.0, 345.0),
        "shelves only"
    );
}

#[test]
fn the_minimum_window_size_command_follows_the_visible_panes() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    // The measured status bar height (the player region ends where it begins) and the
    // central frame's horizontal margins.
    let status = h.size.y - h.frontend.player_rect.expect("player region").bottom();
    // The central frame's horizontal margins (8 + 8); the literal width asserts below
    // pin it together with the region minimums.
    let frame_x = 16.0;
    let expected = |h: &Harness| min_window_size(h.view(), status, frame_x);
    let tall = status + 320.0; // status + player 200 + browser 120
    let short = status + 200.0; // status + player 200, no top region

    // Construction already sent the all-visible minimum; an unchanged state does not
    // resend it.
    let out = h.frame(vec![]);
    assert!(
        min_size_commands(&out).is_empty(),
        "an unchanged state does not resend"
    );

    // Hiding the tempo pane with its key: the command arrives in the same frame (keys
    // dispatch before the UI pass) and the width drops to the top region's minimum.
    let out = h.frame(vec![text("p")]);
    assert!(h.view().tempo.is_none());
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(516.0, tall)],
        "tempo hidden: {expected:?}",
        expected = expected(&h)
    );
    let out = h.frame(vec![]);
    assert!(
        min_size_commands(&out).is_empty(),
        "no resend when unchanged"
    );

    // Hiding the shelves with its status-bar pill: the pill dispatches at the end of the
    // UI pass, so the command arrives on the NEXT frame (tree only now).
    let at = h.rect(status_button_id("shelves")).center();
    h.move_to(at);
    h.press(at);
    h.release();
    assert!(!h.view().shelves_visible);
    let out = h.frame(vec![]);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(280.0, tall)],
        "files only: {expected:?}",
        expected = expected(&h)
    );

    // Hiding the file tree too: the top region is gone and the height drops by the
    // browser minimum — the window may now shrink to the player alone.
    let out = h.frame(vec![text("f")]);
    assert!(!h.view().tree_visible);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(280.0, short)],
        "only player: {expected:?}",
        expected = expected(&h)
    );

    // Showing the tempo pane again: the width grows back by the column and gap.
    let out = h.frame(vec![text("p")]);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(526.0, short)],
        "player + tempo: {expected:?}",
        expected = expected(&h)
    );

    // Showing the file tree: the top region returns and the height grows back.
    let out = h.frame(vec![text("f")]);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(526.0, tall)],
        "files + tempo: {expected:?}",
        expected = expected(&h)
    );

    // Showing the shelves completes the all-visible state: the approved 640x400 floor
    // applies again, so the command is sent (the computed minimum was smaller).
    let out = h.frame(vec![text("c")]);
    assert!(h.view().tree_visible && h.view().shelves_visible && h.view().tempo.is_some());
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(640.0, 400.0)],
        "all visible keeps the approved floor: {expected:?}",
        expected = expected(&h)
    );

    // Hiding the file tree alone drops the floor: the honest computed minimum applies
    // (the player region binds the width, the top region is still shown).
    let out = h.frame(vec![text("f")]);
    assert!(!h.view().tree_visible);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(526.0, tall)],
        "files hidden: {expected:?}",
        expected = expected(&h)
    );

    // Back to all visible (floor again), then hiding the tempo pane lowers the width to
    // the top region's minimum; showing it restores the floored all-visible command.
    let out = h.frame(vec![text("f")]);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(640.0, 400.0)],
        "all visible again: {expected:?}",
        expected = expected(&h)
    );
    let out = h.frame(vec![text("p")]);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(516.0, tall)],
        "tempo hidden with both browser panes: {expected:?}",
        expected = expected(&h)
    );
    let out = h.frame(vec![text("p")]);
    assert_eq!(
        min_size_commands(&out),
        vec![vec2(640.0, 400.0)],
        "all visible restored: {expected:?}",
        expected = expected(&h)
    );
    let out = h.frame(vec![]);
    assert!(
        min_size_commands(&out).is_empty(),
        "no resend when unchanged"
    );
}

fn key(key: egui::Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn text(s: &str) -> Event {
    Event::Text(s.into())
}

fn actions(log: &[Input]) -> Vec<Action> {
    log.iter()
        .filter_map(|i| match i {
            Input::Action(a) => Some(a.clone()),
            _ => None,
        })
        .collect()
}

fn rendered_text(output: &FullOutput) -> String {
    fn collect(shape: &Shape, out: &mut String) {
        match shape {
            Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }
    let mut out = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut out);
    }
    out
}

#[test]
fn letters_open_the_picker_and_following_text_filters_it_in_the_same_frame() {
    let mut h = Harness::new();
    h.take_log();
    h.frame(vec![
        text("s"),
        text("one"),
        key(egui::Key::Space),
        text(" "),
    ]);
    assert_eq!(
        h.take_log(),
        vec![
            Input::Key(KeyPress::plain(Key::Char('s'))),
            Input::Text("one".into()),
            Input::Text(" ".into()),
        ]
    );
    let output = h.frame(vec![]);
    let shown = rendered_text(&output);
    assert!(shown.contains("> one _"), "filter shown: {shown}");
    assert!(
        shown.contains("one shots (3)"),
        "matching shelf shown: {shown}"
    );
}

#[test]
fn picker_lists_quick_pick_numbers_and_new_shelf_entry() {
    let mut h = Harness::new();
    h.frame(vec![text("s")]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("1  drum loops (2)"), "{shown}");
    assert!(shown.contains("2  one shots (3)"), "{shown}");
    h.frame(vec![text("hats")]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("+ New shelf \"hats\""), "{shown}");
}

#[test]
fn keyboard_events_never_reach_egui() {
    let mut h = Harness::new();
    h.take_log();
    let mut events = vec![
        key(egui::Key::Tab),
        key(egui::Key::ArrowDown),
        text("j"),
        Event::PointerMoved(pos2(5.0, 5.0)),
    ];
    h.frontend.take_keyboard(&mut events);
    assert_eq!(events, vec![Event::PointerMoved(pos2(5.0, 5.0))]);
    assert_eq!(
        h.take_log(),
        vec![
            Input::Key(KeyPress::plain(Key::Tab)),
            Input::Key(KeyPress::plain(Key::Down)),
            Input::Key(KeyPress::plain(Key::Char('j'))),
        ]
    );
}

#[test]
fn ctrl_q_is_sent_as_a_key() {
    let mut h = Harness::new();
    h.take_log();
    h.frame(vec![Event::Key {
        key: egui::Key::Q,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    }]);
    assert_eq!(
        h.take_log(),
        vec![Input::Key(KeyPress::new(Key::Char('q'), Mods::CTRL))]
    );
}

#[test]
fn quitting_closes_the_window() {
    let mut h = Harness::new();
    let output = h.frame(vec![text("q")]);
    assert!(
        output.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::Close)
    );
}

#[test]
fn closing_the_window_dispatches_quit_once() {
    let mut h = Harness::new();
    h.take_log();
    let mut raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    raw.viewports
        .entry(ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    let frontend = &mut h.frontend;
    let _ = h.ctx.run_ui(raw.clone(), |ui| frontend.logic(ui.ctx()));
    assert_eq!(actions(&h.take_log()), [Action::Quit]);
    let frontend = &mut h.frontend;
    let _ = h.ctx.run_ui(raw, |ui| frontend.logic(ui.ctx()));
    assert!(h.take_log().is_empty(), "quit is sent once");
}

#[test]
fn clicking_a_row_selects_it_and_double_click_activates() {
    let mut h = Harness::new();
    let row = h.rect(row_id(Pane::Tree, 5)).center();
    h.take_log();
    h.click(row);
    assert_eq!(
        actions(&h.take_log()),
        vec![Action::SelectRow {
            pane: Pane::Tree,
            index: 5
        }]
    );
    h.click(row);
    assert_eq!(actions(&h.take_log()), vec![Action::Activate]);

    let shelf = h.rect(row_id(Pane::Shelves, 2)).center();
    h.frame(vec![]);
    h.time += 1.0;
    h.click(shelf);
    assert_eq!(
        actions(&h.take_log()),
        vec![Action::SelectRow {
            pane: Pane::Shelves,
            index: 2
        }]
    );
    assert_eq!(h.view().focus, Pane::Shelves);
}

#[test]
fn shift_pressing_and_dragging_in_the_waveform_holds_and_releases_at_fractions() {
    let mut h = paused_at_start();
    // Seek to the middle: at whole-file zoom the centred view then spans the whole file.
    h.frontend
        .app
        .dispatch(Input::Action(Action::SeekToFraction(0.5)));
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = |f: f32| pos2(wave.left() + f * wave.width(), wave.center().y);
    h.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    h.take_log();
    h.press(at(0.25));
    h.move_to(at(0.5));
    h.move_to(at(0.5));
    h.move_to(at(2.0));
    h.release();
    let log = h.take_log();
    let seeks = holds(&log);
    assert_eq!(seeks.len(), 3, "one hold per distinct position: {seeks:?}");
    assert!((seeks[0] - 0.25).abs() < 1e-3, "{seeks:?}");
    assert!((seeks[1] - 0.5).abs() < 1e-3, "{seeks:?}");
    assert_eq!(seeks[2], 1.0, "clamped past the right edge");
    assert_eq!(releases(&log), 1);
}

#[test]
fn right_pressing_and_dragging_in_the_waveform_holds_and_releases_at_fractions() {
    let mut h = paused_at_start();
    // Seek to the middle: at whole-file zoom the centred view then spans the whole file.
    h.frontend
        .app
        .dispatch(Input::Action(Action::SeekToFraction(0.5)));
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = |f: f32| pos2(wave.left() + f * wave.width(), wave.center().y);
    h.take_log();
    h.press_button(at(0.25), PointerButton::Secondary);
    h.move_to(at(0.5));
    h.move_to(at(0.5));
    h.move_to(at(2.0));
    h.release_button(PointerButton::Secondary);
    let log = h.take_log();
    let seeks = holds(&log);
    assert_eq!(seeks.len(), 3, "one hold per distinct position: {seeks:?}");
    assert!((seeks[0] - 0.25).abs() < 1e-3, "{seeks:?}");
    assert!((seeks[1] - 0.5).abs() < 1e-3, "{seeks:?}");
    assert_eq!(seeks[2], 1.0, "clamped past the right edge");
    assert_eq!(releases(&log), 1);
    assert!(
        !actions(&log)
            .iter()
            .any(|a| matches!(a, Action::RubberTo(_) | Action::RubberRelease)),
        "the right button never grabs the waveform: {log:?}"
    );
}

#[test]
fn scrolling_over_the_waveform_seeks_and_over_the_tree_does_not() {
    let mut h = Harness::new();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.take_log();
    h.wheel(
        wave.center(),
        MouseWheelUnit::Point,
        vec2(-wave.width() / 4.0, 0.0),
    );
    h.wheel(wave.center(), MouseWheelUnit::Line, vec2(0.0, -2.0));
    let seeks = actions(&h.take_log());
    assert_eq!(seeks.len(), 2, "{seeks:?}");
    let Action::SeekByWidthFraction(f) = seeks[0] else {
        panic!("{seeks:?}");
    };
    assert!((f - 0.25).abs() < 1e-4, "{f}");
    assert_eq!(seeks[1], Action::SeekLines(2.0));

    let row = h.rect(row_id(Pane::Tree, 0)).center();
    h.wheel(row, MouseWheelUnit::Line, vec2(0.0, -2.0));
    assert_eq!(actions(&h.take_log()), vec![]);
}

#[test]
fn a_shift_phased_touchpad_scroll_holds_until_the_fingers_lift() {
    let mut h = Harness::new();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    h.take_log();
    let quarter = vec2(-wave.width() / 4.0, 0.0);
    let point = MouseWheelUnit::Point;
    h.scroll(point, quarter, TouchPhase::Start, Modifiers::SHIFT);
    h.scroll(point, quarter, TouchPhase::Move, Modifiers::SHIFT);
    h.scroll(point, vec2(0.0, 0.0), TouchPhase::Move, Modifiers::SHIFT);
    let held = actions(&h.take_log());
    assert_eq!(held.len(), 2, "{held:?}");
    assert!(
        held.iter()
            .all(|a| matches!(a, Action::ScrubScroll(f) if (f - 0.25).abs() < 1e-4)),
        "{held:?}"
    );
    // The lift arrives wherever the pointer is.
    h.move_to(h.rect(row_id(Pane::Tree, 0)).center());
    h.take_log();
    h.scroll(point, vec2(0.0, 0.0), TouchPhase::End, Modifiers::SHIFT);
    assert_eq!(actions(&h.take_log()), [Action::ScrubRelease]);

    h.move_to(wave.center());
    h.scroll(point, quarter, TouchPhase::Move, Modifiers::NONE);
    assert!(
        matches!(actions(&h.take_log())[..], [Action::SeekByWidthFraction(_)]),
        "a scroll without a start phase seeks as before"
    );
}

#[test]
fn dragging_grabs_the_waveform_and_letting_go_releases_it() {
    let mut h = paused_at_start();
    h.frame(vec![text("++")]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.take_log();
    h.press(wave.center());
    h.move_to(wave.center() - vec2(wave.width() / 4.0, 0.0));
    h.release();
    let log = actions(&h.take_log());
    let targets: Vec<f64> = log
        .iter()
        .filter_map(|a| match a {
            Action::RubberTo(f) => Some(*f),
            _ => None,
        })
        .collect();
    assert_eq!(targets.len(), 2, "{log:?}");
    assert!(
        targets[0] < 0.01,
        "grabbed where the playhead is: {targets:?}"
    );
    assert!(
        (targets[1] - targets[0] - 0.0625).abs() < 0.01,
        "a quarter width left at quarter zoom plays a sixteenth of the file on: {targets:?}"
    );
    assert_eq!(log.last(), Some(&Action::RubberRelease));
    assert!(holds(&h.log.borrow()).is_empty(), "no hold: {log:?}");
}

#[test]
fn a_grab_view_shifts_the_press_view_by_the_hands_frame_delta() {
    let grab = Grab {
        x: 10.0,
        frame: 100.0,
        view_start: 40.0,
        frames_per_point: 2.0,
        hand: 260.0,
        sent: None,
    };
    let view = grab.view(500.0);
    assert_eq!(view.start, 200.0, "40 + (260 - 100)");
    assert_eq!(view.frames, 500.0);
}

#[test]
fn dragging_past_the_end_keeps_dragging_the_view_into_blank() {
    let mut h = paused_at_start();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let total = h.view().now_playing.as_ref().unwrap().frames.unwrap() as f64;
    h.take_log();
    h.press(wave.center());
    // Two view widths left: at whole-file zoom the hand's target runs a whole file past the end.
    h.move_to(wave.center() - vec2(2.0 * wave.width(), 0.0));
    let log = actions(&h.take_log());
    let targets: Vec<f64> = log
        .iter()
        .filter_map(|a| match a {
            Action::RubberTo(f) => Some(*f),
            _ => None,
        })
        .collect();
    assert_eq!(targets.first(), Some(&0.0), "{targets:?}");
    assert_eq!(
        targets.last(),
        Some(&1.0),
        "the target stays clamped at the end: {targets:?}"
    );
    let grab = h.frontend.waveform.grab.expect("still grabbed");
    let view = grab.view(total);
    assert!(
        view.start >= total,
        "the view followed the hand past the end: {view:?}"
    );
    assert!(
        h.frontend
            .waveform
            .picture
            .columns
            .iter()
            .all(Option::is_none),
        "past the file every column pads with blank"
    );
    let output = h.frame(vec![]);
    assert!(
        !rendered_text(&output).contains("loading waveform"),
        "a known file dragged out of view is blank, not loading"
    );
}

#[test]
fn the_playhead_stays_put_while_dragging_past_the_end() {
    let mut h = paused_at_start();
    // Seek to the middle so the press view is centred on the playhead.
    h.frontend
        .app
        .dispatch(Input::Action(Action::SeekToFraction(0.5)));
    h.frame(vec![text("++")]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let total = h.view().now_playing.as_ref().unwrap().frames.unwrap() as f64;
    h.take_log();
    h.press(wave.center());
    let before = playhead_x(&h.frame(vec![]), wave);
    // Three view widths left: the hand's target runs three quarters of a file past the middle.
    h.move_to(wave.center() - vec2(3.0 * wave.width(), 0.0));
    let after = playhead_x(&h.frame(vec![]), wave);
    let grab = h.frontend.waveform.grab.expect("still grabbed");
    assert!(grab.hand > total, "the hand is past the end: {}", grab.hand);
    assert!(
        before.is_some_and(|x| (x - wave.center().x).abs() < 0.01),
        "the playhead starts at the centre: {before:?}"
    );
    assert!(
        match (before, after) {
            (Some(b), Some(a)) => (a - b).abs() < 0.01,
            _ => false,
        },
        "the playhead stays put while the view drags on: {before:?} -> {after:?}"
    );
}

#[test]
fn dragging_past_the_start_pads_blank_on_the_left() {
    let mut h = paused_at_start();
    h.frame(vec![text("++")]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let total = h.view().now_playing.as_ref().unwrap().frames.unwrap() as f64;
    let span = total / 4.0;
    // At the start the view is centred on the cursor: the track begins at the centre and the
    // left half pads with blank.
    let columns = &h.frontend.waveform.picture.columns;
    let half = columns.len() / 2;
    assert!(
        columns[..half - 1].iter().all(Option::is_none),
        "before the track the view pads with blank"
    );
    assert!(
        columns[half + 1..].iter().any(Option::is_some),
        "the track draws right of the cursor"
    );
    h.take_log();
    h.press(wave.center());
    // Half a view width right: the hand's target runs an eighth of the file before the start.
    h.move_to(wave.center() + vec2(wave.width() / 2.0, 0.0));
    let log = actions(&h.take_log());
    assert!(
        log.iter()
            .filter_map(|a| match a {
                Action::RubberTo(f) => Some(*f),
                _ => None,
            })
            .all(|f| f == 0.0),
        "the target stays clamped at the start: {log:?}"
    );
    let grab = h.frontend.waveform.grab.expect("still grabbed");
    let view = grab.view(span);
    assert!(
        (view.start + total / 4.0).abs() < 1.0,
        "the view followed the hand before the start: {view:?}"
    );
    assert!(
        h.frontend
            .waveform
            .picture
            .columns
            .iter()
            .all(Option::is_none),
        "dragged fully before the start, every column pads with blank"
    );
}

#[test]
fn a_touchpad_scroll_grabs_until_the_fingers_lift() {
    let mut h = Harness::new();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    h.take_log();
    let quarter = vec2(-wave.width() / 4.0, 0.0);
    let point = MouseWheelUnit::Point;
    h.scroll(point, quarter, TouchPhase::Start, Modifiers::NONE);
    h.scroll(point, quarter, TouchPhase::Move, Modifiers::NONE);
    h.scroll(point, vec2(0.0, 0.0), TouchPhase::End, Modifiers::NONE);
    let log = actions(&h.take_log());
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(
        log[..2]
            .iter()
            .all(|a| matches!(a, Action::RubberBy(f) if (f - 0.25).abs() < 1e-4)),
        "{log:?}"
    );
    assert_eq!(log[2], Action::RubberRelease);
}

#[test]
fn scrolling_past_the_end_keeps_scrolling_the_view_into_blank() {
    let mut h = paused_at_start();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let total = h.view().now_playing.as_ref().unwrap().frames.unwrap() as f64;
    h.move_to(wave.center());
    h.take_log();
    let point = MouseWheelUnit::Point;
    // Half a view width per step: five steps run the hand two and a half files past the
    // start. The view lags the hand by one step (the app reports it a frame late), so it
    // ends a full file past the end — clearly past, not just at the boundary, where a
    // column's float rounding would decide whether it still touches the file.
    let step = vec2(-wave.width() / 2.0, 0.0);
    h.scroll(point, step, TouchPhase::Start, Modifiers::NONE);
    for _ in 0..4 {
        h.scroll(point, step, TouchPhase::Move, Modifiers::NONE);
    }
    let log = actions(&h.take_log());
    assert!(
        log.iter().all(|a| matches!(a, Action::RubberBy(_))),
        "a plain scroll grabs: {log:?}"
    );
    let np = h.view().now_playing.clone().unwrap();
    let hand = np.hand.expect("the app tracks the scroll hand");
    assert!(hand > total, "the hand is past the end: {hand}");
    assert_eq!(
        np.position,
        Frame(total as u64),
        "the audio target stays clamped to the file"
    );
    assert!(
        h.frontend
            .waveform
            .picture
            .columns
            .iter()
            .all(Option::is_none),
        "the view followed the hand past the end, every column pads with blank"
    );
    h.scroll(point, vec2(0.0, 0.0), TouchPhase::End, Modifiers::NONE);
    assert_eq!(actions(&h.take_log()), [Action::RubberRelease]);
    assert_eq!(h.view().now_playing.as_ref().unwrap().hand, None);
}

#[test]
fn scrolling_past_the_end_pads_even_in_loop_mode() {
    let mut h = paused_at_start();
    h.frontend.app.dispatch(Input::Action(Action::ToggleLoop));
    h.frame(vec![]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    h.take_log();
    let point = MouseWheelUnit::Point;
    let step = vec2(-wave.width() / 2.0, 0.0);
    h.scroll(point, step, TouchPhase::Start, Modifiers::NONE);
    for _ in 0..3 {
        h.scroll(point, step, TouchPhase::Move, Modifiers::NONE);
    }
    assert!(
        h.view().looping,
        "loop mode clamps the following view, so this only pads via the grab"
    );
    assert!(
        h.frontend
            .waveform
            .picture
            .columns
            .iter()
            .all(Option::is_none),
        "the scroll grab pads past the end in loop mode too"
    );
}

#[test]
fn the_playhead_stays_put_while_scrolling_past_the_end() {
    let mut h = paused_at_start();
    // Seek to the middle so the view is centred on the playhead.
    h.frontend
        .app
        .dispatch(Input::Action(Action::SeekToFraction(0.5)));
    h.frame(vec![]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    let before = playhead_x(&h.frame(vec![]), wave);
    let point = MouseWheelUnit::Point;
    let step = vec2(-wave.width() / 2.0, 0.0);
    h.scroll(point, step, TouchPhase::Start, Modifiers::NONE);
    for _ in 0..3 {
        h.scroll(point, step, TouchPhase::Move, Modifiers::NONE);
    }
    let after = playhead_x(&h.frame(vec![]), wave);
    let hand = h.view().now_playing.as_ref().unwrap().hand.unwrap();
    let total = h.view().now_playing.as_ref().unwrap().frames.unwrap() as f64;
    assert!(hand > total, "the hand is past the end: {hand}");
    assert!(
        before.is_some_and(|x| (x - wave.center().x).abs() < 0.01),
        "the playhead starts at the centre: {before:?}"
    );
    assert!(
        match (before, after) {
            (Some(b), Some(a)) => (a - b).abs() < 0.01,
            _ => false,
        },
        "the playhead stays put while the view scrolls on: {before:?} -> {after:?}"
    );
}

/// A 1 s file at 44.1 kHz with a confident 600 BPM span covering the first half and an
/// unconfident span with a garbage fast tempo covering the second half; the playhead sits in the
/// unconfident half. `overall_confidence` is the file-level tempo confidence.
fn unconfident_gap_view(
    grid_mode: bool,
    overall_confidence: Option<f32>,
    offbeat: bool,
) -> ViewModel {
    let mut signal = reading(600.0, Basis::Signal);
    signal.confidence = overall_confidence;
    signal.tempo.map = Some(Arc::new(TempoMap {
        spans: vec![
            TempoSpan {
                start: 0,
                bpm: 600.0,
                confidence: 1.0,
                beat: Some(BeatPhase {
                    offset: 0.0,
                    confidence: 1.0,
                }),
                candidates: Vec::new(),
            },
            TempoSpan {
                start: 22_050,
                bpm: 100_000.0,
                confidence: 0.05,
                beat: Some(BeatPhase {
                    offset: 0.0,
                    confidence: 0.05,
                }),
                candidates: Vec::new(),
            },
        ],
    }));
    ViewModel {
        now_playing: Some(NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Paused,
            position: Frame(30_000),
            rate: 1.0,
            frames: Some(44_100),
            sample_rate: Some(44_100),
            properties: None,
            peaks: None,
            tempo: vec![signal],
            fitted_grid: None,
            pcm: None,
            hold: None,
            loop_region: None,
            hand: None,
            scrubbing: false,
        }),
        grid_mode,
        offbeat,
        ..ViewModel::default()
    }
}

#[test]
fn beat_markers_survive_the_playhead_entering_an_unconfident_section() {
    // Reading the marker spacing from the span under the playhead used to hide every marker at
    // once; each span is now thinned by its own tempo.
    let mut h = Harness::showing(unconfident_gap_view(false, None, false));
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    // The playhead sits in the unconfident span; the confident span's three in-view beats draw.
    assert_eq!(
        beat_ticks(&output, wave),
        3,
        "confident spans keep their markers"
    );
}

/// The fitted grid of the ruler tests: 600 BPM at 44.1 kHz is a 4410-frame beat,
/// starting at `origin_frame`.
fn fitted_grid_at(origin_frame: f64) -> FittedGrid {
    FittedGrid {
        period_frames: 4410.0,
        origin_frame,
        bpm: 600.0,
        coverage: 0.9,
        spread_beats: 0.01,
        min_quarter_coverage: 0.8,
        fit_ratio: 1.0,
        fit_trim: 0.0,
        fit_bpm: 600.0,
        segments: None,
    }
}

#[test]
fn grid_mode_draws_the_fitted_grid_as_a_bottom_ruler() {
    let bottom_ticks = |grid_mode: bool, fitted: Option<FittedGrid>| {
        let mut view = unconfident_gap_view(grid_mode, Some(1.0), false);
        view.now_playing.as_mut().unwrap().fitted_grid = fitted;
        let mut h = Harness::showing(view);
        let wave = h.rect(Id::unique(WAVEFORM_ID));
        let output = h.frame(vec![]);
        let marks = fitted_tick_marks(&output, wave);
        (marks.len(), beat_ticks(&output, wave))
    };
    // Grid mode on with a fit: bottom ruler drawn.
    let (bottom, top) = bottom_ticks(true, Some(fitted_grid_at(0.0)));
    assert!(
        bottom > 0,
        "the fitted ruler draws ticks along the bottom edge"
    );
    // The top ruler draws the fit-derived grid while the gate passes: it spans the
    // whole visible range, including the unconfident half the per-span primaries
    // skip, and the conforming primaries add no deviation markers.
    assert_eq!(top, 10, "the top ruler draws the fit-derived grid: {top}");
    // Grid mode off: no bottom ruler even with a fit.
    let (bottom, _) = bottom_ticks(false, Some(fitted_grid_at(0.0)));
    assert_eq!(bottom, 0, "grid mode off: no bottom ruler");
    // No fit (the gate rejected the track): nothing at the bottom, however the
    // toggle, and the top ruler falls back to the confident spans' primary markers.
    let (bottom, top) = bottom_ticks(true, None);
    assert_eq!(bottom, 0, "no fit: the bottom stays empty");
    assert_eq!(
        top, 3,
        "no fit: the top ruler falls back to the primaries: {top}"
    );
}

/// The disagreement overlay: while the fit gate passes, a per-span primary that
/// deviates from the fit by more than the fit tolerance stays visible as a dimmed
/// marker on the top ruler.
#[test]
fn the_top_ruler_marks_primaries_that_deviate_from_the_fit() {
    // The fit sits half a beat (2205 frames) off the confident span's primary grid.
    let mut view = unconfident_gap_view(false, Some(1.0), false);
    view.now_playing.as_mut().unwrap().fitted_grid = Some(fitted_grid_at(2205.0));
    let mut h = Harness::showing(view);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    // The fit-derived grid draws 10 ticks across the visible range; the confident
    // span's 3 in-view primary beats each sit half a beat off it and draw as markers.
    assert_eq!(
        beat_ticks(&output, wave),
        13,
        "fit grid ticks plus deviation markers"
    );
}

/// The source frame a screen x maps to, for a whole-file view centred on `position`.
fn frame_at_x(x: f32, wave: Rect, position: u64, total: u64) -> u64 {
    let start = position as f64 - total as f64 / 2.0;
    (start + f64::from(x - wave.left()) / f64::from(wave.width()) * total as f64).round() as u64
}

#[test]
fn offbeat_shifts_beat_markers_by_half_a_beat() {
    // The confident 600 BPM span's in-view beats sit at 8_820, 13_230, 17_640 frames; the
    // offbeat toggle moves every grid half a period (2_205 frames) later.
    let tick_frames = |offbeat: bool| {
        let mut h = Harness::showing(unconfident_gap_view(false, None, offbeat));
        let wave = h.rect(Id::unique(WAVEFORM_ID));
        let output = h.frame(vec![]);
        beat_tick_marks(&output, wave)
            .iter()
            .map(|(x, _)| frame_at_x(*x, wave, 30_000, 44_100))
            .collect::<Vec<_>>()
    };
    let plain = tick_frames(false);
    let shifted = tick_frames(true);
    assert_eq!(plain, [8_820, 13_230, 17_640], "unshifted beats: {plain:?}");
    assert_eq!(
        shifted.len(),
        plain.len(),
        "same beats, shifted: {shifted:?}"
    );
    assert!(
        shifted.iter().zip(&plain).all(|(s, p)| *s == p + 2_205),
        "every marker moved half a beat (2_205 frames): {plain:?} -> {shifted:?}"
    );
}

#[test]
fn beat_markers_persist_at_whole_file_zoom_where_bars_would_crowd() {
    // 174 BPM over an 11-minute file: at whole-file zoom a beat is well under a pixel and even
    // bars would crowd, so the old hard cutoff drew nothing; the stride ladder thins instead.
    const RATE: u32 = 44_100;
    let total = 677.930 * f64::from(RATE);
    let mut signal = reading(174.0, Basis::Signal);
    signal.tempo.map = Some(Arc::new(TempoMap {
        spans: vec![TempoSpan {
            start: 0,
            bpm: 174.0,
            confidence: 1.0,
            beat: Some(BeatPhase {
                offset: 0.0,
                confidence: 1.0,
            }),
            candidates: Vec::new(),
        }],
    }));
    let mut h = Harness::showing(ViewModel {
        now_playing: Some(NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Paused,
            position: Frame(0),
            rate: 1.0,
            frames: Some(total as u64),
            sample_rate: Some(RATE),
            properties: None,
            peaks: None,
            tempo: vec![signal],
            fitted_grid: None,
            pcm: None,
            hold: None,
            loop_region: None,
            hand: None,
            scrubbing: false,
        }),
        ..ViewModel::default()
    });
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    let ticks = beat_ticks(&output, wave);
    assert!(
        ticks > 0,
        "markers thin out instead of vanishing at whole-file zoom: {ticks}"
    );
}

/// A harness over `view` with a transport pane tall enough for the rate fader to draw.
fn fader_harness(view: ViewModel) -> Harness {
    Harness::run(
        Box::new(Fixed(view)),
        Rc::default(),
        vec2(1200.0, 800.0),
        store_with(Layout::default(), Waveform::default()),
    )
}

#[test]
fn the_rate_fader_bpm_is_a_sky_pill() {
    // Rate 1.2x recomputes the 120 BPM source tempo to 144.0 BPM above the fader, while the
    // transport pill keeps the source tempo — so the slider text is unique.
    let signal = reading(120.0, Basis::Signal);
    let view = ViewModel {
        now_playing: Some(NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Paused,
            position: Frame(0),
            rate: 1.2,
            frames: Some(44_100),
            sample_rate: Some(44_100),
            properties: None,
            peaks: None,
            tempo: vec![signal],
            fitted_grid: None,
            pcm: None,
            hold: None,
            loop_region: None,
            hand: None,
            scrubbing: false,
        }),
        ..ViewModel::default()
    };
    let mut h = fader_harness(view);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    let text = text_rects(&output, "144.0 BPM");
    assert_eq!(text.len(), 1, "recomputed BPM shown once: {text:?}");
    let pill = rects_with_fill(&output, translucent_pill_fill(0))
        .into_iter()
        .find(|pill| pill.rect.contains_rect(text[0]) && pill.rect.left() > wave.right())
        .expect("the slider BPM is a sky pill in the fader strip");
    assert!(
        pill.rect.right() <= wave.right() + RATE_FADER_STRIP,
        "the larger BPM pill still fits the fader strip: {pill:?} vs wave {wave:?}"
    );
}

#[test]
fn the_range_switch_sits_next_to_reset_below_the_fader() {
    let view = ViewModel {
        now_playing: Some(NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Paused,
            position: Frame(0),
            rate: 1.0,
            frames: Some(44_100),
            sample_rate: Some(44_100),
            properties: None,
            peaks: None,
            tempo: Vec::new(),
            fitted_grid: None,
            pcm: None,
            hold: None,
            loop_region: None,
            hand: None,
            scrubbing: false,
        }),
        ..ViewModel::default()
    };
    let mut h = fader_harness(view);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    let range = text_rects(&output, "±25%");
    let reset = text_rects(&output, "RST");
    assert_eq!(range.len(), 1, "range switch drawn once");
    assert_eq!(reset.len(), 1, "reset drawn once");
    let (range, reset) = (range[0], reset[0]);
    assert!(
        (range.bottom() - reset.bottom()).abs() < 1.0,
        "same bottom row: {range:?} vs {reset:?}"
    );
    assert!(
        range.right() < reset.left(),
        "range switch left of reset, side by side: {range:?} vs {reset:?}"
    );
    assert!(
        range.left() > wave.right() && reset.right() > wave.right(),
        "both in the fader strip right of the waveform"
    );
    assert!(
        reset.bottom() > wave.bottom() - 40.0,
        "the row sits at the bottom of the strip: {reset:?} vs wave {wave:?}"
    );
    // Clicking the range switch still toggles the travel.
    h.click(range.center());
    let output = h.frame(vec![]);
    assert_eq!(
        text_rects(&output, "±50%").len(),
        1,
        "range switch toggles to ±50%"
    );
}

/// The fader track's center x: the strip starts `gap` right of the waveform area and the
/// rail is centered in it (RATE_FADER_STRIP 104, gap 8, strip_w 96).
fn fader_center_x(wave: Rect) -> f32 {
    wave.right() + 8.0 + (RATE_FADER_STRIP - 8.0) / 2.0
}

#[test]
fn an_applied_rate_outside_the_fader_travel_persists_untouched() {
    let (mut h, clock, analysis, _) = real_harness(&["a.wav"]);
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: 200.0,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(0.9),
        }),
    );
    play_first_file(&mut h);
    // Tempo apply end to end: p hides the view, t shows and focuses it, and three taps
    // one second apart estimate 60 BPM against the track's 200 — matched at
    // double-time (ratio-aware matching, ADR-0053/0043 amendment 2027-01-02), rate
    // 0.6, outside the fader's ±25% travel (ADR-0043 clamps to the port range, not
    // the fader travel). Apply is the global-while-visible ctrl+Return binding
    // (ADR-0047 amendment).
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    for _ in 0..3 {
        h.frame(vec![text("t")]);
        clock.advance(Duration::from_secs(1));
    }
    h.frame(vec![ctrl_key(egui::Key::Enter)]);
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        0.6,
        "the tempo pane applied 0.6"
    );
    // Untouched, the fader must not override the applied rate (ADR-0040: the fader is a
    // control, the rate lives in the port range): no SetRate is emitted and the rate
    // persists across frames, with the handle resting at the travel end.
    h.take_log();
    for _ in 0..3 {
        h.frame(vec![]);
        assert_eq!(
            h.view().now_playing.as_ref().unwrap().rate,
            0.6,
            "the applied rate persists"
        );
    }
    let log = h.take_log();
    assert!(
        !actions(&log)
            .iter()
            .any(|a| matches!(a, Action::SetRate(_))),
        "the fader emitted nothing while untouched: {log:?}"
    );
}

#[test]
fn an_in_range_non_dyadic_rate_is_not_snapped_or_requantized_while_untouched() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    play_first_file(&mut h);
    // A direct SetRate dispatch, as another means of setting the rate within the port
    // range: 1.002 sits near the center detent and off the fader's 3-decimal grid.
    h.frontend
        .app
        .dispatch(Input::Action(Action::SetRate(1.002)));
    h.settle();
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.002);
    h.take_log();
    for _ in 0..3 {
        h.frame(vec![]);
        assert_eq!(
            h.view().now_playing.as_ref().unwrap().rate,
            1.002,
            "no detent snap and no re-quantization while untouched"
        );
    }
    let log = h.take_log();
    assert!(
        !actions(&log)
            .iter()
            .any(|a| matches!(a, Action::SetRate(_))),
        "the fader emitted nothing while untouched: {log:?}"
    );
}

#[test]
fn dragging_the_fader_emits_setrate_and_moves_the_rate() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    play_first_file(&mut h);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = pos2(fader_center_x(wave), wave.center().y);
    h.take_log();
    h.press(at);
    h.move_to(at - vec2(0.0, 60.0));
    h.move_to(at - vec2(0.0, 120.0));
    h.release();
    h.settle();
    let log = h.take_log();
    assert!(
        actions(&log)
            .iter()
            .any(|a| matches!(a, Action::SetRate(_))),
        "the drag emits SetRate: {log:?}"
    );
    let rate = h.view().now_playing.as_ref().unwrap().rate;
    assert!(rate != 1.0, "the drag moved the rate: {rate}");
    assert!(
        (0.75..=1.25).contains(&rate),
        "grabbing the fader takes manual control in-travel: {rate}"
    );
}

#[test]
fn scrolling_over_the_fader_still_adjusts_the_rate() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    play_first_file(&mut h);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = pos2(fader_center_x(wave), wave.center().y);
    h.take_log();
    // A small point delta (< 8pt) counts as a smooth trackpad scroll and lands in
    // smooth_scroll_delta the same frame; up is slower.
    h.wheel(at, MouseWheelUnit::Point, vec2(0.0, 7.0));
    h.frame(vec![]);
    let log = h.take_log();
    assert!(
        actions(&log)
            .iter()
            .any(|a| matches!(a, Action::SetRate(_))),
        "the scroll emits SetRate: {log:?}"
    );
    let rate = h.view().now_playing.as_ref().unwrap().rate;
    assert!(
        (0.75..1.0).contains(&rate),
        "scrolling up slows within the travel: {rate}"
    );
}

/// A 60 s file at 44.1 kHz whose first half is a confident 60 BPM section and whose second half
/// is a confident 600 BPM section, with the playhead at `position_s` seconds.
fn two_tempo_sections_view(position_s: f64) -> ViewModel {
    const RATE: u32 = 44_100;
    let mut signal = reading(60.0, Basis::Signal);
    signal.tempo.map = Some(Arc::new(TempoMap {
        spans: vec![
            TempoSpan {
                start: 0,
                bpm: 60.0,
                confidence: 1.0,
                beat: Some(BeatPhase {
                    offset: 0.0,
                    confidence: 1.0,
                }),
                candidates: Vec::new(),
            },
            TempoSpan {
                start: (30.0 * f64::from(RATE)) as u64,
                bpm: 600.0,
                confidence: 1.0,
                beat: Some(BeatPhase {
                    offset: 0.0,
                    confidence: 1.0,
                }),
                candidates: Vec::new(),
            },
        ],
    }));
    ViewModel {
        now_playing: Some(NowPlaying {
            path: PathBuf::from("/x.wav"),
            name: "x.wav".into(),
            state: PlayState::Paused,
            position: Frame((position_s * f64::from(RATE)) as u64),
            rate: 1.0,
            frames: Some((60.0 * f64::from(RATE)) as u64),
            sample_rate: Some(RATE),
            properties: None,
            peaks: None,
            tempo: vec![signal],
            fitted_grid: None,
            pcm: None,
            hold: None,
            loop_region: None,
            hand: None,
            scrubbing: false,
        }),
        ..ViewModel::default()
    }
}

#[test]
fn beat_markers_are_thinned_per_section() {
    // Playhead at the section boundary: the whole file is in view, slow half left, fast half
    // right. Each section is thinned by its own tempo, so both styles appear at once.
    let mut h = Harness::showing(two_tempo_sections_view(30.0));
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    let ticks = beat_tick_marks(&output, wave);
    let (slow, fast): (Vec<_>, Vec<_>) = ticks.iter().partition(|(x, _)| *x < wave.center().x);
    assert!(!slow.is_empty(), "slow section draws markers");
    assert!(!fast.is_empty(), "fast section draws markers");
    assert!(
        slow.iter().all(|(_, long)| !*long),
        "60 BPM section: short every-beat ticks"
    );
    assert!(
        fast.iter().all(|(_, long)| *long),
        "600 BPM section: long bar ticks, thinned by its own tempo"
    );
}

#[test]
fn a_sections_markers_do_not_flip_when_the_playhead_enters_a_faster_section() {
    // Playhead inside the fast section: the view is [15 s, 75 s], so the slow section's in-view
    // part is [15 s, 30 s). Its markers must keep their own every-beat short style — under the
    // old global stride, the fast centre section would have re-thinned them to long bars.
    let mut h = Harness::showing(two_tempo_sections_view(45.0));
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let output = h.frame(vec![]);
    let boundary_x = wave.left() + wave.width() * 0.25; // 30 s in the [15 s, 75 s] view
    let slow: Vec<_> = beat_tick_marks(&output, wave)
        .into_iter()
        .filter(|(x, _)| *x < boundary_x)
        .collect();
    assert_eq!(slow.len(), 15, "one short tick per second, 15 s to 29 s");
    assert!(
        slow.iter().all(|(_, long)| !*long),
        "the slow section keeps its short every-beat ticks: {slow:?}"
    );
}

#[test]
fn a_vertical_touchpad_gesture_zooms_and_ends_without_a_release() {
    let mut h = Harness::new();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    h.take_log();
    let point = MouseWheelUnit::Point;
    h.scroll(point, vec2(0.0, 40.0), TouchPhase::Start, Modifiers::NONE);
    h.scroll(point, vec2(0.0, 0.0), TouchPhase::End, Modifiers::NONE);
    assert_eq!(actions(&h.take_log()), []);
    assert!(h.zoom().is_some(), "zoomed in");
}

#[test]
fn plus_zooms_the_waveform_outside_a_modal_and_types_in_the_shelf_picker() {
    let mut h = Harness::new();
    h.take_log();
    h.frame(vec![text("+")]);
    let log = h.take_log();
    assert!(
        log.iter().all(|i| !matches!(i, Input::Key(_))),
        "zoom keys stay in the frontend: {log:?}"
    );
    assert_eq!(actions(&log), vec![], "zooming sends nothing: {log:?}");

    h.frame(vec![text("0")]);
    h.frame(vec![text("s")]);
    h.take_log();
    h.frame(vec![text("+")]);
    assert_eq!(h.take_log(), vec![Input::Text("+".into())]);
}

#[test]
fn ctrl_wheel_and_vertical_trackpad_scroll_zoom_the_waveform_not_the_ui() {
    let mut h = Harness::new();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.take_log();
    h.wheel_with(
        wave.center(),
        MouseWheelUnit::Line,
        vec2(0.0, 2.0),
        Modifiers::CTRL,
    );
    assert_eq!(actions(&h.take_log()), vec![]);
    assert_eq!(h.ctx.zoom_factor(), 1.0);

    h.wheel(wave.center(), MouseWheelUnit::Point, vec2(0.0, 300.0));
    let log = h.take_log();
    assert_eq!(actions(&log), vec![], "no seek: {log:?}");
}

/// `DemoApp` whose playing file has decoded audio: a complete mono sine.
struct WithAudio {
    inner: Recorder,
    view: ViewModel,
}

impl WithAudio {
    fn new(log: Rc<RefCell<Vec<Input>>>) -> Self {
        let mut app = Self {
            inner: Recorder {
                inner: DemoApp::new(),
                log,
            },
            view: ViewModel::default(),
        };
        app.refresh();
        app
    }

    fn refresh(&mut self) {
        let pcm = self.view.now_playing.as_ref().and_then(|np| np.pcm.clone());
        self.view = self.inner.view().clone();
        let np = self
            .view
            .now_playing
            .as_mut()
            .expect("the demo plays a file");
        np.pcm = Some(pcm.unwrap_or_else(|| {
            let frames = np.frames.expect("the demo knows its length");
            let samples = (0..frames).map(|f| (f as f32 * 0.05).sin()).collect();
            sb_core::Pcm::from_interleaved(
                std::num::NonZeroU32::new(44_100).unwrap(),
                std::num::NonZeroU16::MIN,
                samples,
                true,
            )
        }));
    }
}

impl AppHandle for WithAudio {
    fn dispatch(&mut self, input: Input) {
        self.inner.dispatch(input);
        self.refresh();
    }
    fn tick(&mut self) -> bool {
        let changed = self.inner.tick();
        self.refresh();
        changed
    }
    fn view(&self) -> &ViewModel {
        &self.view
    }
    fn should_quit(&self) -> bool {
        self.inner.should_quit()
    }

    fn close(&mut self) {
        self.inner.close()
    }
}

/// The longest line drawn inside `rect`, in points.
fn longest_line_in(output: &FullOutput, rect: Rect) -> usize {
    fn longest(shape: &Shape, rect: Rect) -> usize {
        match shape {
            Shape::Path(p) if p.points.iter().any(|&q| rect.contains(q)) => p.points.len(),
            Shape::Vec(shapes) => shapes.iter().map(|s| longest(s, rect)).max().unwrap_or(0),
            _ => 0,
        }
    }
    output
        .shapes
        .iter()
        .map(|c| longest(&c.shape, rect))
        .max()
        .unwrap_or(0)
}

/// The x of the playhead line drawn in `rect`: the full-height 1.5 px vline (wave columns are
/// 1 px, the minimap's playhead lies in another rect).
fn playhead_x(output: &FullOutput, rect: Rect) -> Option<f32> {
    fn find(shape: &Shape, rect: Rect) -> Option<f32> {
        match shape {
            Shape::LineSegment { points, stroke } => (stroke.width == 1.5
                && points[0].x == points[1].x
                && points[0].y == rect.top()
                && points[1].y == rect.bottom())
            .then_some(points[0].x),
            Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, rect)),
            _ => None,
        }
    }
    output.shapes.iter().find_map(|c| find(&c.shape, rect))
}

/// Beat marker ticks drawn along the top of `rect`: short vertical hairlines, unlike the
/// full-height playhead and loop-point lines.
/// Beat marker ticks along the top of `rect` as `(x, is_long)`: short vertical hairlines, unlike
/// the full-height playhead and loop-point lines. Long ticks are bars and coarser levels.
fn beat_tick_marks(output: &FullOutput, rect: Rect) -> Vec<(f32, bool)> {
    fn collect(shape: &Shape, rect: Rect, out: &mut Vec<(f32, bool)>) {
        match shape {
            Shape::LineSegment { points, stroke }
                if stroke.width == 1.0
                    && points[0].x == points[1].x
                    && points[0].y == rect.top()
                    && points[1].y < rect.bottom() =>
            {
                let long = points[1].y - points[0].y > rect.height() * 0.2;
                out.push((points[0].x, long));
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, rect, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, rect, &mut out);
    }
    out
}

fn beat_ticks(output: &FullOutput, rect: Rect) -> usize {
    beat_tick_marks(output, rect).len()
}

/// Tick marks rising from the bottom edge (the fitted grid ruler, ADR-0034 amendment
/// 2027-01-01): vertical 1px lines whose first point sits on the rect's bottom.
fn fitted_tick_marks(output: &FullOutput, rect: Rect) -> Vec<(f32, bool)> {
    fn collect(shape: &Shape, rect: Rect, out: &mut Vec<(f32, bool)>) {
        match shape {
            Shape::LineSegment { points, stroke }
                if stroke.width == 1.0
                    && points[0].x == points[1].x
                    && points[0].y == rect.bottom()
                    && points[1].y > rect.top() =>
            {
                let long = points[0].y - points[1].y > rect.height() * 0.2;
                out.push((points[0].x, long));
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, rect, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, rect, &mut out);
    }
    out
}

#[test]
fn zoomed_detail_draws_from_decoded_audio_without_sending_anything() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut h = Harness::run(
        Box::new(WithAudio::new(log.clone())),
        log,
        vec2(1200.0, 800.0),
        MemStateStore::new(),
    );
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.take_log();
    // Seven steps of 2x: 128x, where one screen column covers less than one sample frame
    // even in the narrower player region, so every visible sample is drawn.
    for _ in 0..7 {
        let output = h.frame(vec![text("+")]);
        assert!(!rendered_text(&output).contains("loading waveform"));
    }
    let output = h.frame(vec![]);
    assert_eq!(actions(&h.take_log()), vec![]);
    assert!(
        longest_line_in(&output, wave) > 100,
        "at 128x zoom every visible sample is on the line"
    );
}

/// Whether a textured mesh is drawn inside `rect`.
fn textured_mesh_in(output: &FullOutput, rect: Rect) -> bool {
    fn any(shape: &Shape, rect: Rect) -> bool {
        match shape {
            Shape::Mesh(m) => {
                m.texture_id != egui::TextureId::default()
                    && m.vertices.iter().any(|v| rect.contains(v.pos))
            }
            Shape::Vec(shapes) => shapes.iter().any(|s| any(s, rect)),
            _ => false,
        }
    }
    output.shapes.iter().any(|c| any(&c.shape, rect))
}

#[test]
fn v_toggles_the_saved_mode() {
    let mut h = Harness::new();
    h.take_log();
    assert_eq!(h.frontend.zoom.mode, WaveMode::Waveform);
    h.frame(vec![text("v")]);
    assert_eq!(h.frontend.zoom.mode, WaveMode::Spectrogram);
    h.frame(vec![text("v")]);
    assert_eq!(h.frontend.zoom.mode, WaveMode::Waveform);
    assert_eq!(actions(&h.take_log()), vec![], "v never reaches the core");
}

#[test]
fn the_spectrogram_mode_draws_a_texture_once_the_transform_is_done() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut h = Harness::run(
        Box::new(WithAudio::new(log.clone())),
        log,
        vec2(1200.0, 800.0),
        store_with(
            Layout::default(),
            Waveform {
                mode: WaveMode::Spectrogram,
                ..Waveform::default()
            },
        ),
    );
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let output = h.frame(vec![]);
        assert!(!rendered_text(&output).contains("loading waveform"));
        if textured_mesh_in(&output, wave) {
            assert!(!rendered_text(&output).contains("analysing"));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no spectrogram drawn");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn shift_clicking_a_zoomed_waveform_seeks_within_the_visible_range() {
    let mut h = paused_at_start();
    h.frame(vec![text("++")]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    h.take_log();
    h.click(pos2(wave.right() - 1.0, wave.center().y));
    let seeks = holds(&h.take_log());
    assert_eq!(seeks.len(), 1, "{seeks:?}");
    assert!(
        (seeks[0] - 0.125).abs() < 0.01,
        "an eighth of the file shows right of the cursor at the start: {seeks:?}"
    );
}

#[test]
fn zoom_keys_update_the_saved_zoom_and_zero_clears_it() {
    let mut h = Harness::new();
    assert_eq!(h.zoom(), None);
    h.frame(vec![text("++")]);
    let np = h.view().now_playing.clone().expect("the demo plays a file");
    let seconds = np.frames.unwrap() as f64 / f64::from(np.sample_rate.unwrap());
    let zoom = h.zoom().expect("zoomed");
    assert!((zoom - seconds / 4.0).abs() < 1e-9, "{zoom} of {seconds}");
    h.frame(vec![text("0")]);
    assert_eq!(h.zoom(), None);
}

#[test]
fn a_zoom_change_saves_the_waveform_slice() {
    let mut h = Harness::new();
    h.frame(vec![text("++")]);
    let saved: Waveform = h
        .state
        .stored(&StateKey::Waveform)
        .expect("the zoom change saves the waveform slice")
        .try_into()
        .unwrap();
    assert_eq!(saved, h.frontend.zoom);
    assert!(saved.zoom_seconds.is_some(), "zoomed in");
    assert!(
        h.state
            .saves()
            .iter()
            .any(|(key, _)| *key == StateKey::Waveform),
        "the save went to the waveform key"
    );

    h.frame(vec![text("v")]);
    let saved: Waveform = h
        .state
        .stored(&StateKey::Waveform)
        .expect("the mode toggle saves the waveform slice")
        .try_into()
        .unwrap();
    assert_eq!(saved.mode, WaveMode::Spectrogram);
}

#[test]
fn a_saved_zoom_opens_zoomed() {
    let np = DemoApp::new()
        .view()
        .now_playing
        .clone()
        .expect("demo file");
    let seconds = np.frames.unwrap() as f64 / f64::from(np.sample_rate.unwrap());
    let log = Rc::new(RefCell::new(Vec::new()));
    let app = Recorder {
        inner: DemoApp::new(),
        log: log.clone(),
    };
    let mut h = Harness::run(
        Box::new(app),
        log,
        vec2(1200.0, 800.0),
        store_with(
            Layout::default(),
            Waveform {
                zoom_seconds: Some(seconds / 4.0),
                ..Waveform::default()
            },
        ),
    );
    pause_at_start(&mut h);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    h.click(pos2(wave.right() - 1.0, wave.center().y));
    let seeks = holds(&h.take_log());
    assert_eq!(seeks.len(), 1, "{seeks:?}");
    assert!((seeks[0] - 0.125).abs() < 0.01, "{seeks:?}");
    assert_eq!(h.zoom(), Some(seconds / 4.0), "clicking keeps the zoom");
}

/// Counts `close` calls.
#[derive(Default)]
struct Closing {
    closed: Rc<Cell<u32>>,
    view: ViewModel,
}

impl AppHandle for Closing {
    fn dispatch(&mut self, _: Input) {}
    fn tick(&mut self) -> bool {
        false
    }
    fn view(&self) -> &ViewModel {
        &self.view
    }
    fn should_quit(&self) -> bool {
        false
    }
    fn close(&mut self) {
        self.closed.set(self.closed.get() + 1);
    }
}

#[test]
fn exiting_closes_the_app_once() {
    let app = Closing::default();
    let closed = app.closed.clone();
    let mut h = Harness::run(
        Box::new(app),
        Rc::default(),
        vec2(1200.0, 800.0),
        MemStateStore::new(),
    );
    h.frame(vec![]);
    assert_eq!(closed.get(), 0);
    eframe::App::on_exit(&mut h.frontend);
    assert_eq!(closed.get(), 1);
}

#[test]
fn page_size_is_reported_when_it_changes() {
    // A returning user's persisted player height: the browser fills the rest, so the
    // page size follows the browser's list as the window resizes (ADR-0047 amendment:
    // the browser absorbs resizes, the player keeps its size).
    let mut h = Harness::with_state_and_size(
        store_with(
            Layout {
                player_height: Some(700.0),
                ..Layout::default()
            },
            Waveform::default(),
        ),
        vec2(1200.0, 1200.0),
    );
    let Some(Action::SetPageSize(tall)) = actions(&h.take_log()).pop() else {
        panic!("no page size reported");
    };
    assert!(tall >= 10, "{tall}");
    h.settle();
    assert_eq!(
        actions(&h.take_log()),
        vec![],
        "unchanged size is not resent"
    );

    // A shorter window shrinks the browser (the player keeps its 700), so the list —
    // and the page size — shrinks with it.
    h.size = vec2(1200.0, 1000.0);
    h.settle();
    let after: Vec<Action> = actions(&h.take_log());
    assert!(
        matches!(after.as_slice(), [Action::SetPageSize(n)] if *n < tall),
        "{after:?}"
    );
    let Action::SetPageSize(mid) = after[0] else {
        unreachable!()
    };

    // Past the browser's minimum the player gives way transiently; the browser stays at
    // its minimum and the page size stops shrinking with the window.
    h.size = vec2(1200.0, 700.0);
    h.settle();
    let after: Vec<Action> = actions(&h.take_log());
    assert!(
        matches!(after.as_slice(), [Action::SetPageSize(n)] if *n < mid),
        "{after:?}"
    );

    // Growing back restores the stored player height and the browser — and the page size.
    h.size = vec2(1200.0, 1200.0);
    h.settle();
    let after: Vec<Action> = actions(&h.take_log());
    assert!(
        matches!(after.as_slice(), [Action::SetPageSize(n)] if *n == tall),
        "{after:?}"
    );
}

#[test]
fn cursor_moving_out_of_view_scrolls_the_tree() {
    let mut h = Harness::with_size(vec2(900.0, 300.0));
    let last = h.view().tree.rows.len() - 1;
    let wave_top = h.rect(Id::unique(WAVEFORM_ID)).top();
    while h.view().tree.cursor != Some(last) {
        h.frame(vec![key(egui::Key::ArrowDown)]);
    }
    h.settle();
    let row = h.rect(row_id(Pane::Tree, last));
    assert!(
        row.bottom() <= wave_top,
        "last row {row:?} hidden behind the transport at {wave_top}"
    );
}

/// The tree's visible part, between its top edge and the pane's clip, as `(top, bottom)` in
/// screen space: rows drawn outside it are clipped.
fn tree_viewport(h: &Harness) -> (f32, f32) {
    let first = h.frontend.tree.offset;
    let pitch = h
        .rect(row_id(Pane::Tree, h.view().tree.cursor.unwrap()))
        .height();
    let top = h
        .rect(row_id(Pane::Tree, h.view().tree.cursor.unwrap()))
        .top()
        - (h.view().tree.cursor.unwrap() as f32 * pitch - first);
    (top, top + h.frontend.tree.viewport)
}

/// A harness whose file browser is short (ADR-0047 amendment: the player height is the
/// layout slice's persisted quantity and the browser fills the rest — at this window
/// size the range collapses to the browser minimum), so the demo tree overflows the
/// list viewport and the scroll-follow logic has to work.
fn short_tree() -> Harness {
    Harness::with_state_and_size(
        store_with(
            Layout {
                player_height: Some(Layout::PLAYER_MIN_HEIGHT),
                ..Layout::default()
            },
            Waveform::default(),
        ),
        vec2(900.0, 300.0),
    )
}

#[test]
fn a_jump_out_of_view_centres_the_cursor_row() {
    let mut h = short_tree();
    h.settle();
    let target = h.view().tree.rows.len() - 3;
    let cursor = h.view().tree.cursor.unwrap();
    assert!(
        h.frontend
            .tree
            .rows_visible(h.rect(row_id(Pane::Tree, cursor)).height())
            < target,
        "the demo tree must not fit the viewport"
    );
    h.frontend.app.dispatch(Input::Action(Action::SelectRow {
        pane: Pane::Tree,
        index: target,
    }));
    h.settle();
    let row = h.rect(row_id(Pane::Tree, target));
    let (top, bottom) = tree_viewport(&h);
    let centre = (top + bottom) / 2.0;
    assert!(
        (row.center().y - centre).abs() <= row.height(),
        "row {row:?} not centred in {top}..{bottom}"
    );
}

#[test]
fn moving_down_keeps_scrolloff_rows_below_the_cursor() {
    let mut h = short_tree();
    h.settle();
    let rows = h.view().tree.rows.len();
    let cursor = h.view().tree.cursor.unwrap();
    let pitch = h.rect(row_id(Pane::Tree, cursor)).height();
    let fit = h.frontend.tree.rows_visible(pitch);
    let margin = SCROLLOFF.min(fit.saturating_sub(1) / 2);
    let mut scrolled = false;
    while h.view().tree.cursor.unwrap() + margin + 1 < rows {
        h.frame(vec![key(egui::Key::ArrowDown)]);
        h.settle();
        scrolled |= h.frontend.tree.offset > 0.0;
        let cursor = h.view().tree.cursor.unwrap();
        let (_, bottom) = tree_viewport(&h);
        let below = h.rect(row_id(Pane::Tree, cursor)).bottom() + margin as f32 * pitch;
        assert!(
            below <= bottom + 0.5,
            "cursor {cursor}: {margin} rows below end at {below}, viewport ends at {bottom}"
        );
    }
    assert!(scrolled, "the tree never scrolled");
}

#[test]
fn clicking_a_row_does_not_scroll() {
    let mut h = short_tree();
    h.settle();
    let cursor = h.view().tree.cursor.unwrap();
    let pitch = h.rect(row_id(Pane::Tree, cursor)).height();
    let last = h.frontend.tree.rows_visible(pitch) - 1;
    let before = h.frontend.tree.offset;
    h.click(h.rect(row_id(Pane::Tree, last)).center());
    h.settle();
    assert_eq!(h.view().tree.cursor, Some(last));
    assert_eq!(h.frontend.tree.offset, before);
}

#[test]
fn follow_offset_keeps_a_margin_and_centres_jumps() {
    // 10 rows of 20 px visible out of 100; margin is SCROLLOFF (5) capped at (10 - 1) / 2 = 4.
    let (pitch, view, rows) = (20.0, 200.0, 100);
    assert_eq!(follow_offset(5, rows, pitch, 0.0, view), None);
    assert_eq!(follow_offset(6, rows, pitch, 0.0, view), Some(20.0));
    assert_eq!(follow_offset(13, rows, pitch, 200.0, view), Some(180.0));
    assert_eq!(follow_offset(50, rows, pitch, 0.0, view), Some(910.0));
    assert_eq!(follow_offset(2, rows, pitch, 900.0, view), Some(0.0));
    assert_eq!(follow_offset(98, rows, pitch, 0.0, view), Some(1800.0));
    assert_eq!(follow_offset(3, 5, pitch, 0.0, view), None);
    // A taller viewport uses the full SCROLLOFF.
    assert_eq!(follow_offset(14, rows, pitch, 0.0, 400.0), None);
    assert_eq!(follow_offset(15, rows, pitch, 0.0, 400.0), Some(20.0));
    // A 4-row viewport keeps one row of margin and does not oscillate.
    assert_eq!(follow_offset(2, rows, pitch, 0.0, 80.0), None);
    assert_eq!(follow_offset(3, rows, pitch, 0.0, 80.0), Some(20.0));
    assert_eq!(follow_offset(3, rows, pitch, 20.0, 80.0), None);
}

#[test]
fn layout_shows_tree_badges_shelves_transport_and_status() {
    let mut h = Harness::new();
    let shown = rendered_text(&h.frame(vec![]));
    for expected in [
        "root: /home/demo/samples",
        "kick_02.wav",
        "⏺one shots",
        "⏺drum loops",
        "… loading",
        "SHELVES",
        "⚠ hat_x.wav missing",
        "44.1 kHz",
        "24 bit",
        "stereo",
        "WAV",
        "120.0-140.0 BPM",
        "avg 130.0",
        "σ 10.0",
        "demo mode: canned data",
        "play on select",
        "play next",
        "loop",
        "grid",
        "offbeat",
        "hold 80 ms",
    ] {
        assert!(
            shown.contains(expected),
            "missing {expected:?} in:\n{shown}"
        );
    }
    assert!(!shown.contains("index complete"), "{shown}");
}

#[test]
fn status_bar_buttons_dispatch_their_actions_on_click() {
    let mut h = Harness::new();
    h.take_log();
    for (name, action) in [
        ("loop", Action::ToggleLoop),
        ("grid", Action::ToggleGridMode),
        ("offbeat", Action::ToggleOffbeat),
        ("play next", Action::TogglePlayNext),
        ("play on select", Action::ToggleAutoplay),
        ("hold", Action::CycleHoldWidth),
        ("output", Action::ToggleOutputPopup),
    ] {
        let at = h.rect(status_button_id(name)).center();
        h.click(at);
        assert_eq!(actions(&h.take_log()), vec![action], "{name}");
        h.move_to(pos2(5.0, 5.0));
    }
    // The demo answers the toggles it knows: loop was off, play on select was on, grid mode off.
    assert!(h.view().looping);
    assert!(!h.view().autoplay);
    assert!(h.view().grid_mode);
    assert!(h.view().offbeat);
}

#[test]
fn status_buttons_are_dim_when_off_and_colored_when_on() {
    let mut h = Harness::new();
    let theme = crate::Theme::default();
    let fill = |name: ColorName, alpha: f32| theme.color(name).linear_multiply(alpha);
    let output = h.frame(vec![]);
    // Demo defaults: loop off, play next off, play on select on; hold always on.
    for (label, expected) in [
        ("loop", fill(ColorName::Subtext0, BUTTON_FILL_OFF)),
        ("play next", fill(ColorName::Subtext0, BUTTON_FILL_OFF)),
        ("play on select", fill(ColorName::Green, BUTTON_FILL_ON)),
        ("hold 80 ms", fill(ColorName::Green, BUTTON_FILL_ON)),
        (
            "output: Default",
            fill(ColorName::Subtext0, BUTTON_FILL_OFF),
        ),
    ] {
        let text = text_rects(&output, label);
        assert_eq!(text.len(), 1, "{label} drawn once: {text:?}");
        let pill = rects_with_fill(&output, expected)
            .into_iter()
            .find(|pill| pill.rect.contains_rect(text[0]))
            .unwrap_or_else(|| panic!("no pill around {label:?}"));
        assert_rounded(&pill);
    }

    // Clicking loop switches it on; with the pointer moved away it takes the enabled fill.
    h.click(h.rect(status_button_id("loop")).center());
    h.move_to(pos2(5.0, 5.0));
    let output = h.frame(vec![]);
    let text = text_rects(&output, "loop");
    let on = fill(ColorName::Green, BUTTON_FILL_ON);
    assert!(
        rects_with_fill(&output, on)
            .iter()
            .any(|pill| pill.rect.contains_rect(text[0])),
        "loop button did not light up"
    );
}

#[test]
fn status_pills_show_tooltips_on_hover() {
    let mut h = Harness::new();
    for (name, hint) in [
        ("hold", "click or b to cycle"),
        ("loop", "loop points (L)"),
        ("grid", "fitted grid"),
        ("offbeat", "half a beat"),
        ("play next", "shift+A"),
        ("play on select", "as soon as you select it (a)"),
    ] {
        h.move_to(h.rect(status_button_id(name)).center());
        // Past egui's 0.5 s tooltip delay, with the pointer still and no recent click. The
        // tooltip opens on the first frame and paints on the next.
        h.time += 0.6;
        h.frame(vec![]);
        let shown = rendered_text(&h.frame(vec![]));
        assert!(
            shown.contains(hint),
            "{name} tooltip missing {hint:?} in:\n{shown}"
        );
        // Move away so the next hover starts without a recently shown tooltip.
        h.move_to(pos2(5.0, 5.0));
        h.time += 0.3;
        h.frame(vec![]);
    }
}

/// Bounding rects of the text shapes whose text is exactly `wanted`.
fn text_rects(output: &FullOutput, wanted: &str) -> Vec<Rect> {
    fn collect(shape: &Shape, wanted: &str, out: &mut Vec<Rect>) {
        match shape {
            Shape::Text(t) if t.galley.text() == wanted => out.push(t.visual_bounding_rect()),
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, wanted, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, wanted, &mut out);
    }
    out
}

/// Absolute font baselines of the text shapes whose text is exactly `wanted`.
fn text_baselines(output: &FullOutput, wanted: &str) -> Vec<f32> {
    fn collect(shape: &Shape, wanted: &str, out: &mut Vec<f32>) {
        match shape {
            Shape::Text(text) if text.galley.text() == wanted => {
                for row in &text.galley.rows {
                    if let Some(glyph) = row.row.glyphs.first() {
                        out.push(text.pos.y + row.pos.y + glyph.pos.y);
                    }
                }
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, wanted, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, wanted, &mut out);
    }
    out
}

/// The opaque fill of the badge colors in `pill_rects`' list: the tint at the badge alpha over
/// the regular panel background, as `PillStyle::badge_fill` precomputes it.
fn pill_fill(index: usize) -> Color32 {
    let theme = crate::Theme::default();
    let names = [
        crate::ColorName::Sky,
        crate::ColorName::Green,
        crate::ColorName::Peach,
        crate::ColorName::Subtext0,
        crate::ColorName::Blue,
    ];
    theme
        .color(crate::ColorName::Base)
        .lerp_to_gamma(theme.color(names[index]), PILL_FILL)
}

/// The translucent fill of the pills that still blend over their background (the rate fader's
/// BPM pill): the tint at the badge alpha.
fn translucent_pill_fill(index: usize) -> Color32 {
    let theme = crate::Theme::default();
    let names = [
        crate::ColorName::Sky,
        crate::ColorName::Green,
        crate::ColorName::Peach,
        crate::ColorName::Subtext0,
        crate::ColorName::Blue,
    ];
    theme.color(names[index]).linear_multiply(PILL_FILL)
}

/// Rounded rectangle shapes painted for tempo and shelf pills, in emission order.
fn pill_rects(output: &FullOutput) -> Vec<RectShape> {
    fn collect(shape: &Shape, out: &mut Vec<RectShape>) {
        match shape {
            Shape::Rect(rect) if (0..5).any(|index| rect.fill == pill_fill(index)) => {
                out.push(rect.clone());
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut out);
    }
    out
}

/// Rounded rectangle shapes painted with exactly `fill`, in emission order.
fn rects_with_fill(output: &FullOutput, fill: Color32) -> Vec<RectShape> {
    fn collect(shape: &Shape, fill: Color32, out: &mut Vec<RectShape>) {
        match shape {
            Shape::Rect(rect) if rect.fill == fill => out.push(rect.clone()),
            Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, fill, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, fill, &mut out);
    }
    out
}

fn assert_rounded(pill: &RectShape) {
    let radius = (pill.rect.height() / 2.0).round() as u8;
    assert!(radius > 0, "pill has no rounded corners: {pill:?}");
    assert_eq!(pill.corner_radius.nw, radius, "{pill:?}");
    assert_eq!(pill.corner_radius.ne, radius, "{pill:?}");
    assert_eq!(pill.corner_radius.sw, radius, "{pill:?}");
    assert_eq!(pill.corner_radius.se, radius, "{pill:?}");
}

/// Top edges of the text shapes whose text is exactly `wanted`.
fn text_tops(output: &FullOutput, wanted: &str) -> Vec<f32> {
    text_rects(output, wanted).iter().map(|r| r.top()).collect()
}

fn tree_row(name: &str, tempo: Option<TempoReading>, shelves: &[&str]) -> TreeRow {
    TreeRow {
        depth: 0,
        name: name.into(),
        kind: EntryKind::File,
        expanded: false,
        loading: false,
        search_hits: None,
        shelves: shelves.iter().map(|s| (*s).into()).collect(),
        matched: None,
        tempo,
        folder_tempo: None,
    }
}

fn folder_row(name: &str, tempo: FolderTempo, shelves: &[&str]) -> TreeRow {
    TreeRow {
        kind: EntryKind::Dir,
        folder_tempo: Some(tempo),
        ..tree_row(name, None, shelves)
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

fn tree_with(rows: Vec<TreeRow>) -> ViewModel {
    ViewModel {
        tree: ListView { rows, cursor: None },
        ..ViewModel::default()
    }
}

#[test]
fn folder_rows_show_rounded_colored_pills_in_the_trailing_column() {
    let mut h = Harness::showing(tree_with(vec![
        folder_row("waiting", FolderTempo::Indexing, &[]),
        folder_row(
            "album",
            FolderTempo::Summary {
                min: 120.0,
                max: 140.0,
                avg: 130.0,
                stddev: 10.0,
            },
            &["one shots"],
        ),
    ]));
    let output = h.frame(vec![]);
    let shown = rendered_text(&output);
    assert!(shown.contains("indexing..."), "{shown}");
    assert_eq!(pill_rects(&output).len(), 5, "five pills drawn");

    for (text, color) in [
        ("120.0-140.0 BPM", 0),
        ("avg 130.0", 1),
        ("σ 10.0", 2),
        ("indexing...", 3),
        ("⏺one shots", 4),
    ] {
        let text = text_rects(&output, text);
        assert_eq!(text.len(), 1, "text drawn once: {text:?}");
        let pill = pill_rects(&output)
            .into_iter()
            .find(|pill| pill.fill == pill_fill(color))
            .expect("matching colored pill");
        assert_rounded(&pill);
        assert!(
            pill.rect.contains_rect(text[0]),
            "text at {:?} escapes its pill at {:?}",
            text[0],
            pill.rect
        );
        assert!(
            (pill.rect.center().x - text[0].center().x).abs() < 0.01,
            "text is not optically centered in its pill: {pill:?} {text:?}"
        );
    }

    let baselines =
        ["120.0-140.0 BPM", "avg 130.0", "σ 10.0"].map(|text| text_baselines(&output, text)[0]);
    assert!(
        (baselines[0] - baselines[1]).abs() < 0.01 && (baselines[1] - baselines[2]).abs() < 0.01,
        "descenders moved a pill baseline: {baselines:?}"
    );

    let range = pill_rects(&output)
        .into_iter()
        .find(|pill| pill.fill == pill_fill(0))
        .unwrap();
    let badges = text_rects(&output, "⏺one shots");
    assert_eq!(badges.len(), 1, "badges drawn once: {badges:?}");
    assert!(
        badges[0].right() <= range.rect.left(),
        "badges at {:?} must sit left of the pills at {:?}",
        badges[0],
        range.rect
    );
}

#[test]
fn badges_keep_their_fill_and_mask_on_the_cursor_row() {
    // A narrow window: the file's long name is head-elided before its tempo badge.
    let name = "a-very-long-file-name-that-reaches-the-trailing-badges.wav";
    let mut view = tree_with(vec![tree_row(
        name,
        Some(reading(120.0, Basis::Signal)),
        &[],
    )]);
    view.tree.cursor = Some(0);
    // A narrow window with the shelves view hidden, so the lone files split fills the
    // top region's width: 300pt is already narrow for the long name.
    view.shelves_visible = false;
    let mut h = Harness::showing_with_size(view, vec2(300.0, 300.0));
    let output = h.frame(vec![]);
    let accent = h.ctx.global_style().visuals.selection.bg_fill;

    // The title is head-elided before the badge instead of running under it.
    let leaves = painted_leaves(&output);
    let laid = text_of(&leaves, name).expect("title painted");
    assert_head_elided(laid, name, "cursor-row title");
    assert!(
        covered_by(&output, name).is_empty(),
        "elided title still covered"
    );

    let tempo = text_rects(&output, "120.0 BPM");
    assert_eq!(tempo.len(), 1, "tempo drawn once: {tempo:?}");
    // The badge keeps the opaque shade it has on a plain row rather than blending with the
    // selection color beneath it.
    let pill = pill_rects(&output)
        .into_iter()
        .find(|pill| pill.fill == pill_fill(0) && pill.rect.contains_rect(tempo[0]))
        .expect("the tempo badge on the cursor row");
    assert!(
        !rects_with_fill(&output, translucent_pill_fill(0))
            .iter()
            .any(|rect| rect.rect.contains_rect(tempo[0])),
        "the cursor-row badge must not blend with the selection color"
    );

    // The mask safety net still paints in the cursor row's background color before the badge.
    let pill_leaf = leaves
        .iter()
        .find(|l| l.fill == Some(pill_fill(0)) && l.rect == pill.rect)
        .expect("pill fill leaf");
    let masked = leaves.iter().any(|m| {
        m.order < pill_leaf.order
            && m.fill == Some(accent)
            && m.rect.contains_rect(pill.rect.expand(0.5))
    });
    assert!(masked, "no accent-colored mask before the cursor-row badge");
}

#[test]
fn badge_text_centers_its_cap_band_with_one_common_shift_per_font() {
    // egui snaps baselines to whole pixels, so the line box center can sit off the cap
    // band by up to ~1.5pt depending on font size and pixel density. Every pill of a font
    // must take the same measured shift: no-descender text reads centered in its pill at
    // any density, baselines stay aligned across pills, and descenders keep their hang.
    let view = tree_with(vec![
        folder_row(
            "album",
            FolderTempo::Summary {
                min: 120.0,
                max: 140.0,
                avg: 130.0,
                stddev: 10.0,
            },
            &[],
        ),
        tree_row("kick.wav", Some(reading(120.0, Basis::Signal)), &[]),
    ]);
    // (text, pill color index, has a descender)
    let pills = [
        ("120.0-140.0 BPM", 0, false),
        ("avg 130.0", 1, true),
        ("σ 10.0", 2, false),
        ("120.0 BPM", 0, false),
    ];

    let mut offsets = Vec::new();
    for ppp in [1.0f32, 1.5] {
        let mut h = Harness::showing(view.clone());
        h.ctx.set_pixels_per_point(ppp);
        let output = h.frame(vec![]);
        let mut row = Vec::new();
        for (text, color, _) in pills {
            let ink = text_rects(&output, text);
            assert_eq!(ink.len(), 1, "{text} drawn once at ppp {ppp}: {ink:?}");
            let pill = pill_rects(&output)
                .into_iter()
                .find(|pill| pill.fill == pill_fill(color) && pill.rect.contains_rect(ink[0]))
                .unwrap_or_else(|| panic!("no pill around {text:?} at ppp {ppp}"));
            row.push(pill.rect.center().y - ink[0].center().y);
        }
        // One common shift keeps every pill's baseline on the same line.
        let baselines =
            ["120.0-140.0 BPM", "avg 130.0", "σ 10.0"].map(|text| text_baselines(&output, text)[0]);
        assert!(
            (baselines[0] - baselines[1]).abs() < 0.01
                && (baselines[1] - baselines[2]).abs() < 0.01,
            "pill baselines moved apart at ppp {ppp}: {baselines:?}"
        );
        offsets.push(row);
    }

    for (ppp, row) in [1.0f32, 1.5].into_iter().zip(&offsets) {
        for (offset, (text, _, descender)) in row.iter().zip(&pills) {
            if *descender {
                // The 'g' hangs below the centered cap band by its natural depth.
                assert!(
                    *offset < -0.5 && *offset > -2.0,
                    "{text} at ppp {ppp}: descender offset {offset}"
                );
            } else {
                assert!(
                    offset.abs() < 0.01,
                    "{text} at ppp {ppp}: cap band off center by {offset}"
                );
            }
        }
    }
    // The descender's hang is a property of the font, not of the pixel density.
    assert!(
        (offsets[0][1] - offsets[1][1]).abs() < 0.5,
        "descender hang changed with density: {:?}",
        [offsets[0][1], offsets[1][1]]
    );
}

#[test]
fn folder_pill_columns_align_across_values_and_shelf_badges() {
    let summary = |min, max, avg, stddev| FolderTempo::Summary {
        min,
        max,
        avg,
        stddev,
    };
    let mut h = Harness::showing(tree_with(vec![
        folder_row("album", summary(120.0, 140.0, 130.0, 10.0), &["one shots"]),
        folder_row("single", summary(90.0, 95.0, 92.0, 0.0), &[]),
        folder_row("decimal", summary(83.4, 121.7, 94.1, 9.1), &["one", "two"]),
        folder_row("sample boundary", summary(999.9, 999.9, 999.9, 999.9), &[]),
    ]));
    let output = h.frame(vec![]);

    for color in 0..3 {
        let mut pills = pill_rects(&output)
            .into_iter()
            .filter(|pill| pill.fill == pill_fill(color))
            .collect::<Vec<_>>();
        assert_eq!(pills.len(), 4, "one pill per row for color {color}");
        pills.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
        let right = pills[0].rect.right();
        let width = pills[0].rect.width();
        for pill in &pills {
            assert!(
                (pill.rect.right() - right).abs() < 0.01,
                "color {color} columns are misaligned: {pills:?}"
            );
            assert!(
                (pill.rect.width() - width).abs() < 0.01,
                "color {color} widths drifted at the sample boundary: {pills:?}"
            );
        }
    }
}

#[test]
fn long_folder_values_expand_pills_without_text_overflow() {
    let summary = |min, max, avg, stddev| FolderTempo::Summary {
        min,
        max,
        avg,
        stddev,
    };
    let mut h = Harness::showing(tree_with(vec![
        folder_row("normal", summary(120.0, 140.0, 130.0, 10.0), &[]),
        folder_row("long", summary(1000.0, 12345.6, 100000.0, 1234.5), &[]),
    ]));
    let output = h.frame(vec![]);

    for (color, long_text) in [
        (0, "1000.0-12345.6 BPM"),
        (1, "avg 100000.0"),
        (2, "σ 1234.5"),
    ] {
        let mut pills = pill_rects(&output)
            .into_iter()
            .filter(|pill| pill.fill == pill_fill(color))
            .collect::<Vec<_>>();
        assert_eq!(pills.len(), 2);
        pills.sort_by(|a, b| a.rect.width().total_cmp(&b.rect.width()));
        assert!(
            pills[0].rect.width() < pills[1].rect.width(),
            "the long value did not expand its pill: {pills:?}"
        );
        let text = text_rects(&output, long_text);
        assert_eq!(text.len(), 1, "long text drawn once: {text:?}");
        let pill = pills
            .iter()
            .find(|pill| pill.rect.contains_rect(text[0]))
            .expect("long text stays inside a pill");
        assert_rounded(pill);
    }
}

#[test]
fn file_tempo_and_shelf_badges_are_independent_pills() {
    let mut h = Harness::showing(tree_with(vec![
        tree_row(
            "kick.wav",
            Some(reading(127.9, Basis::Signal)),
            &["one", "two"],
        ),
        tree_row("named.wav", Some(reading(128.0, Basis::Name)), &[]),
    ]));
    let output = h.frame(vec![]);
    let sky = pill_rects(&output)
        .into_iter()
        .filter(|pill| pill.fill == pill_fill(0))
        .collect::<Vec<_>>();
    assert_eq!(sky.len(), 2, "one file-tempo pill per row");

    let mut by_row = sky.clone();
    by_row.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
    assert!(
        (by_row[0].rect.right() - by_row[1].rect.right()).abs() < 0.01,
        "shelf badges moved the file-tempo column: {by_row:?}"
    );

    for wanted in ["127.9 BPM", "128.0 BPM (name)"] {
        let text = text_rects(&output, wanted);
        assert_eq!(text.len(), 1, "file text drawn once: {text:?}");
        let pill = sky
            .iter()
            .find(|pill| pill.rect.contains_rect(text[0]))
            .expect("file text stays inside its pill");
        assert_rounded(pill);
        assert!(
            (pill.rect.center().x - text[0].center().x).abs() < 0.01,
            "file text is not optically centered: {pill:?} {text:?}"
        );
    }

    let signal_text = text_rects(&output, "127.9 BPM");
    let name_text = text_rects(&output, "128.0 BPM (name)");
    let signal = sky
        .iter()
        .find(|pill| pill.rect.contains_rect(signal_text[0]))
        .unwrap();
    let name = sky
        .iter()
        .find(|pill| pill.rect.contains_rect(name_text[0]))
        .unwrap();
    assert!(
        name.rect.width() > signal.rect.width(),
        "the name-basis sample did not widen its pill"
    );

    let blue = pill_rects(&output)
        .into_iter()
        .filter(|pill| pill.fill == pill_fill(4))
        .collect::<Vec<_>>();
    assert_eq!(blue.len(), 2, "each shelf badge gets its own pill");
    for pill in &blue {
        assert_rounded(pill);
    }
    let one_text = text_rects(&output, "⏺one");
    let two_text = text_rects(&output, "⏺two");
    let one = blue
        .iter()
        .find(|pill| pill.rect.contains_rect(one_text[0]))
        .expect("first badge stays inside its pill");
    let two = blue
        .iter()
        .find(|pill| pill.rect.contains_rect(two_text[0]))
        .expect("second badge stays inside its pill");
    assert!(
        one.rect.left() < two.rect.left() && one.rect.right() <= two.rect.left(),
        "badges changed visual order or overlap: {blue:?}"
    );
    assert!(
        two.rect.right() <= signal.rect.left(),
        "badge pills must remain left of file tempo: {blue:?} {signal:?}"
    );
}

#[test]
fn long_file_tempo_expands_its_pill_without_text_overflow() {
    let mut h = Harness::showing(tree_with(vec![
        tree_row("normal.wav", Some(reading(120.0, Basis::Signal)), &[]),
        tree_row("long.wav", Some(reading(12345.6, Basis::Signal)), &[]),
    ]));
    let output = h.frame(vec![]);
    let mut pills = pill_rects(&output)
        .into_iter()
        .filter(|pill| pill.fill == pill_fill(0))
        .collect::<Vec<_>>();
    assert_eq!(pills.len(), 2);
    pills.sort_by(|a, b| a.rect.width().total_cmp(&b.rect.width()));
    assert!(
        pills[0].rect.width() < pills[1].rect.width(),
        "long file BPM did not expand its pill: {pills:?}"
    );

    for wanted in ["120.0 BPM", "12345.6 BPM"] {
        let text = text_rects(&output, wanted);
        assert_eq!(text.len(), 1);
        let pill = pills
            .iter()
            .find(|pill| pill.rect.contains_rect(text[0]))
            .expect("file BPM stays inside its pill");
        assert_rounded(pill);
    }
}

#[test]
fn pill_font_size_is_independent_of_the_ui_font_size() {
    let view = tree_with(vec![folder_row(
        "album",
        FolderTempo::Summary {
            min: 120.0,
            max: 140.0,
            avg: 130.0,
            stddev: 10.0,
        },
        &[],
    )]);
    let render = |theme: crate::Theme| {
        let mut h = Harness::showing_with_theme(view.clone(), theme);
        let output = h.frame(vec![]);
        pill_rects(&output)
            .into_iter()
            .find(|pill| pill.fill == pill_fill(0))
            .expect("range pill")
            .rect
    };
    let mut default = Harness::showing(view.clone());
    let default_output = default.frame(vec![]);
    let default_height = pill_rects(&default_output)
        .into_iter()
        .find(|pill| pill.fill == pill_fill(0))
        .unwrap()
        .rect
        .height();

    let small = crate::FontSize::try_from(7.0).unwrap();
    let small_rect = render(crate::Theme {
        pill_font_size: small,
        ..crate::Theme::default()
    });
    let large_ui_rect = render(crate::Theme {
        font_size: Some(crate::FontSize::try_from(24.0).unwrap()),
        pill_font_size: small,
        ..crate::Theme::default()
    });
    assert!(small_rect.height() < default_height);
    assert_eq!(
        small_rect.height(),
        large_ui_rect.height(),
        "the 24-point UI font rescaled the 7-point pills"
    );
}

#[test]
fn large_pill_font_grows_row_pitch_without_clipping() {
    let mut h = Harness::showing_with_theme(
        tree_with(vec![
            folder_row(
                "album",
                FolderTempo::Summary {
                    min: 120.0,
                    max: 140.0,
                    avg: 130.0,
                    stddev: 10.0,
                },
                &[],
            ),
            tree_row(
                "kick.wav",
                Some(reading(127.9, Basis::Signal)),
                &["one shots"],
            ),
        ]),
        crate::Theme {
            pill_font_size: crate::FontSize::try_from(32.0).unwrap(),
            ..crate::Theme::default()
        },
    );
    let output = h.frame(vec![]);
    let row = h.rect(row_id(Pane::Tree, 0));
    assert!(row.height() > 32.0, "row pitch did not grow: {row:?}");

    for (text, color) in [("120.0-140.0 BPM", 0), ("avg 130.0", 1), ("σ 10.0", 2)] {
        let text = text_rects(&output, text);
        let pill = pill_rects(&output)
            .into_iter()
            .find(|pill| pill.fill == pill_fill(color) && pill.rect.contains_rect(text[0]))
            .expect("matching pill");
        assert!(
            row.contains_rect(pill.rect),
            "pill at {:?} escapes its row at {:?}",
            pill.rect,
            row
        );
        assert!(pill.rect.contains_rect(text[0]), "text is clipped");
    }

    let file_row = h.rect(row_id(Pane::Tree, 1));
    assert!(
        file_row.height() > 32.0,
        "file row pitch did not grow: {file_row:?}"
    );
    for (wanted, color) in [("127.9 BPM", 0), ("⏺one shots", 4)] {
        let text = text_rects(&output, wanted);
        let pill = pill_rects(&output)
            .into_iter()
            .find(|pill| pill.fill == pill_fill(color) && pill.rect.contains_rect(text[0]))
            .expect("file or shelf pill");
        assert!(
            file_row.contains_rect(pill.rect),
            "pill at {:?} escapes its file row at {:?}",
            pill.rect,
            file_row
        );
        assert!(pill.rect.contains_rect(text[0]), "text is clipped");
    }
}

#[test]
fn a_tree_row_shows_its_tempo_right_aligned_after_the_shelf_badges() {
    let mut h = Harness::showing(tree_with(vec![tree_row(
        "kick.wav",
        Some(reading(127.9, Basis::Signal)),
        &["one shots"],
    )]));
    let output = h.frame(vec![]);
    let shown = rendered_text(&output);
    assert!(shown.contains("127.9 BPM"), "tempo shown: {shown}");
    let tempo = text_rects(&output, "127.9 BPM");
    let badges = text_rects(&output, "⏺one shots");
    assert_eq!(tempo.len(), 1, "tempo drawn once: {tempo:?}");
    assert_eq!(badges.len(), 1, "badges drawn once: {badges:?}");
    assert!(
        badges[0].right() <= tempo[0].left(),
        "badges at {:?} must sit left of the tempo at {:?}",
        badges[0],
        tempo[0]
    );
}

#[test]
fn file_pill_edges_and_widths_align_regardless_of_shelf_badges() {
    let mut h = Harness::showing(tree_with(vec![
        tree_row(
            "kick.wav",
            Some(reading(127.9, Basis::Signal)),
            &["one shots"],
        ),
        tree_row("snare.wav", Some(reading(127.9, Basis::Signal)), &[]),
        tree_row("short.wav", Some(reading(90.0, Basis::Signal)), &[]),
        tree_row("boundary.wav", Some(reading(999.9, Basis::Signal)), &[]),
    ]));
    let output = h.frame(vec![]);
    let mut pills = pill_rects(&output)
        .into_iter()
        .filter(|pill| pill.fill == pill_fill(0))
        .collect::<Vec<_>>();
    assert_eq!(pills.len(), 4, "one file pill per row: {pills:?}");
    pills.sort_by(|a, b| a.rect.top().total_cmp(&b.rect.top()));
    let right = pills[0].rect.right();
    let width = pills[0].rect.width();
    for pill in &pills {
        assert!(
            (pill.rect.right() - right).abs() < 0.01,
            "badge width moved the file-tempo column: {pills:?}"
        );
        assert!(
            (pill.rect.width() - width).abs() < 0.01,
            "file-tempo sample widths drifted: {pills:?}"
        );
    }
}

#[test]
fn a_tree_row_uses_file_bpm_without_a_live_map_suffix() {
    let mut mapped = reading(127.9, Basis::Signal);
    mapped.tempo.map = Some(Arc::new(TempoMap {
        spans: vec![TempoSpan {
            start: 0,
            bpm: 140.2,
            confidence: 1.0,
            beat: None,
            candidates: Vec::new(),
        }],
    }));
    let mut h = Harness::showing(tree_with(vec![tree_row("kick.wav", Some(mapped), &[])]));
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("127.9 BPM"), "file BPM shown: {shown}");
    assert!(!shown.contains("now"), "no live suffix: {shown}");
    assert!(!shown.contains("140.2"), "no map BPM: {shown}");
}

#[test]
fn a_tree_row_labels_a_name_basis_tempo() {
    let mut h = Harness::showing(tree_with(vec![tree_row(
        "kick.wav",
        Some(reading(128.0, Basis::Name)),
        &[],
    )]));
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains("128.0 BPM (name)"),
        "name basis shown: {shown}"
    );
}

#[test]
fn a_tree_row_without_a_tempo_draws_none() {
    let mut h = Harness::showing(tree_with(vec![
        tree_row("kick.wav", None, &["one shots"]),
        tree_row("snare.wav", None, &[]),
    ]));
    let shown = rendered_text(&h.frame(vec![]));
    assert!(!shown.contains("BPM"), "no tempo drawn: {shown}");
    // Shelf badges still render when the file has no tempo.
    assert!(shown.contains("⏺one shots"), "badges kept: {shown}");
}

#[test]
fn an_unconfident_row_tempo_draws_nothing() {
    let mut low = reading(127.9, Basis::Signal);
    low.confidence = Some(0.05);
    let mut h = Harness::showing(tree_with(vec![tree_row("kick.wav", Some(low), &[])]));
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        !shown.contains("BPM"),
        "below the confidence floor nothing is drawn: {shown}"
    );
}

#[test]
fn the_player_flags_sit_in_the_status_bar_below_the_waveform() {
    let mut h = Harness::showing(ViewModel {
        autoplay: true,
        play_next: true,
        looping: false,
        status: Some(sb_core::Status {
            text: "a status message".into(),
            level: sb_core::Level::Info,
        }),
        ..ViewModel::default()
    });
    let output = h.frame(vec![]);
    let wave_bottom = h.rect(Id::unique(WAVEFORM_ID)).bottom();
    for label in ["play on select", "play next", "loop", "a status message"] {
        let tops = text_tops(&output, label);
        assert_eq!(tops.len(), 1, "{label:?} drawn once, at {tops:?}");
        assert!(
            tops[0] >= wave_bottom,
            "{label:?} at {} is above the waveform bottom {wave_bottom}",
            tops[0]
        );
    }
}

fn index_status(coverage: ScanCoverage, persistence: IndexPersistence) -> IndexStatus {
    IndexStatus {
        root: "/lib".into(),
        generation: 1,
        coverage,
        persistence,
        directories: 12,
        files: 34,
        errors: if coverage == ScanCoverage::Degraded {
            2
        } else {
            0
        },
        skipped: 0,
        tempo_running: false,
        tempo_total: 0,
        tempo_completed: 0,
    }
}

#[test]
fn index_status_shows_only_the_latest_activity() {
    let mut status = index_status(ScanCoverage::Building, IndexPersistence::RootLocal);
    status.tempo_running = true;
    status.tempo_total = 34;
    status.tempo_completed = 7;
    assert_eq!(
        index_summary(&status).as_deref(),
        Some("indexing · 12 dirs · 34 files · 0 errors")
    );

    status.coverage = ScanCoverage::Complete;
    assert_eq!(index_summary(&status).as_deref(), Some("BPM indexing 7/34"));

    status.tempo_running = false;
    assert_eq!(index_summary(&status), None);
}

#[test]
fn idle_index_status_keeps_only_warnings() {
    for persistence in [
        IndexPersistence::Volatile,
        IndexPersistence::RootLocal,
        IndexPersistence::XdgFallback,
    ] {
        let status = index_status(ScanCoverage::Complete, persistence);
        assert_eq!(index_summary(&status), None, "{persistence:?}");
    }
    for (persistence, expected) in [
        (IndexPersistence::Locked, "writer locked"),
        (IndexPersistence::Unavailable, "persistence unavailable"),
    ] {
        let status = index_status(ScanCoverage::Complete, persistence);
        assert_eq!(index_summary(&status).as_deref(), Some(expected));
    }
    let degraded = index_status(ScanCoverage::Degraded, IndexPersistence::RootLocal);
    assert_eq!(
        index_summary(&degraded).as_deref(),
        Some("index degraded · 2 errors")
    );
}

#[test]
fn running_bpm_analysis_replaces_filename_index_status() {
    let mut status = index_status(ScanCoverage::Complete, IndexPersistence::RootLocal);
    status.tempo_running = true;
    status.tempo_total = 34;
    status.tempo_completed = 7;
    let mut h = Harness::showing(ViewModel {
        index_status: Some(status),
        ..ViewModel::default()
    });

    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("BPM indexing 7/34"), "{shown}");
    for stale in ["index complete", "root-local", "12 dirs"] {
        assert!(!shown.contains(stale), "stale {stale:?} in:\n{shown}");
    }
}

#[test]
fn index_and_transient_status_coexist_with_the_flags() {
    let mut h = Harness::showing(ViewModel {
        index_status: Some(index_status(
            ScanCoverage::Degraded,
            IndexPersistence::Locked,
        )),
        status: Some(sb_core::Status {
            text: "transient warning".into(),
            level: sb_core::Level::Warn,
        }),
        autoplay: true,
        play_next: true,
        looping: true,
        ..ViewModel::default()
    });
    let shown = rendered_text(&h.frame(vec![]));
    for expected in [
        "index degraded · 2 errors · writer locked",
        "transient warning",
        "play on select",
        "play next",
        "loop",
    ] {
        assert!(
            shown.contains(expected),
            "missing {expected:?} in:\n{shown}"
        );
    }
}

#[test]
fn the_search_box_coexists_with_index_and_transient_status() {
    let mut view = DemoApp::new().view().clone();
    view.search.term = "kick".into();
    view.search.focused = true;
    view.index_status = Some(index_status(
        ScanCoverage::Building,
        IndexPersistence::Volatile,
    ));
    view.status = Some(sb_core::Status {
        text: "transient warning".into(),
        level: sb_core::Level::Warn,
    });
    let mut h = Harness::showing(view);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("kick_"), "{shown}");
    assert!(shown.contains("indexing ·"), "{shown}");
    assert!(shown.contains("transient warning"), "{shown}");
    assert!(shown.contains("loop"), "{shown}");
}

#[test]
fn a_long_index_summary_truncates_without_displacing_flags_or_transient_status() {
    fn find_metrics(shape: &Shape, out: &mut Option<(Rect, f32)>) {
        match shape {
            Shape::Text(text) if text.galley.text().starts_with("indexing") => {
                *out = Some((text.visual_bounding_rect(), text.galley.size().x));
            }
            Shape::Vec(shapes) => {
                for shape in shapes {
                    find_metrics(shape, out);
                }
            }
            _ => {}
        }
    }
    fn metrics(output: &FullOutput) -> (Rect, f32) {
        let mut found = None;
        for clipped in &output.shapes {
            find_metrics(&clipped.shape, &mut found);
        }
        found.expect("index summary metrics")
    }

    let view = ViewModel {
        index_status: Some(IndexStatus {
            directories: u64::MAX,
            files: u64::MAX,
            errors: u64::MAX,
            ..index_status(ScanCoverage::Building, IndexPersistence::XdgFallback)
        }),
        status: Some(sb_core::Status {
            text: "transient-OK".into(),
            level: sb_core::Level::Info,
        }),
        autoplay: true,
        play_next: true,
        looping: true,
        ..ViewModel::default()
    };
    // The narrow case is the app's minimum window width (640 px, main.rs): with the
    // output pill added to the status bar (ADR-0052), any narrower window lets the pill
    // cluster overflow and the index summary truncates to nothing.
    let mut wide = Harness::showing_with_size(view.clone(), vec2(1200.0, 300.0));
    let mut narrow = Harness::showing_with_size(view, vec2(640.0, 300.0));
    let wide_output = wide.frame(vec![]);
    let narrow_output = narrow.frame(vec![]);
    let (_, wide_width) = metrics(&wide_output);
    let (bounds, narrow_width) = metrics(&narrow_output);
    assert!(
        narrow_width < wide_width,
        "galley did not shrink: wide {wide_width}, narrow {narrow_width}"
    );
    assert!(
        bounds.left() >= 0.0 && bounds.right() <= 640.0,
        "index summary escaped the window: {bounds:?}"
    );

    let shown = rendered_text(&narrow_output);
    assert!(shown.contains("indexing ·"), "{shown}");
    assert!(!shown.contains("XDG fallback"), "{shown}");
    for expected in ["play on select", "play next", "loop", "transient-OK"] {
        assert!(
            shown.contains(expected),
            "missing {expected:?} in:\n{shown}"
        );
    }
}

#[test]
fn help_overlay_lists_rows() {
    let mut h = Harness::new();
    h.frame(vec![text("?")]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("Shift+Left / Shift+Right"), "{shown}");
    assert!(shown.contains("seek, large step"), "{shown}");
    assert!(shown.contains("zoom waveform in"), "{shown}");
    assert!(shown.contains("show whole waveform"), "{shown}");
    assert!(shown.contains("h (hold)"), "{shown}");
}

#[test]
fn confirm_dialog_shows_its_answer_keys() {
    let mut h = Harness::showing(ViewModel {
        modal: Some(Modal::Confirm {
            text: "Delete shelf \"kicks\" with 3 files?".into(),
            yes: "y/Enter".into(),
            no: "n/Esc".into(),
        }),
        ..ViewModel::default()
    });
    let shown = rendered_text(&h.frame(vec![]));
    for expected in ["Delete shelf \"kicks\" with 3 files?", "y/Enter", "n/Esc"] {
        assert!(
            shown.contains(expected),
            "missing {expected:?} in:\n{shown}"
        );
    }
}

#[test]
fn repaints_continuously_only_while_animating() {
    let mut h = Harness::new();
    assert!(h.view().animating, "DemoApp starts playing");
    let output = h.frame(vec![]);
    assert_eq!(
        output.viewport_output[&ViewportId::ROOT].repaint_delay,
        Duration::ZERO
    );

    h.frame(vec![key(egui::Key::Space)]);
    assert!(!h.view().animating);
    h.settle();
    let output = h.frame(vec![]);
    assert!(
        output.viewport_output[&ViewportId::ROOT].repaint_delay > Duration::from_secs(1),
        "idle UI must not spin: {:?}",
        output.viewport_output[&ViewportId::ROOT].repaint_delay
    );
}

#[test]
fn every_glyph_is_in_the_default_fonts() {
    let ctx = Context::default();
    let theme = crate::Theme::default();
    ctx.set_fonts(crate::fonts::definitions(&theme));
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    for g in glyph::ALL {
        assert!(
            ctx.fonts_mut(|f| f.has_glyphs(&FontId::proportional(14.0), g)),
            "missing glyph {g:?}"
        );
    }
    for glyph in ["σ", glyph::SHELF_BADGE] {
        assert!(
            ctx.fonts_mut(|f| f.has_glyphs(&theme.pill_font_id(), glyph)),
            "the default pill monospace chain lacks {glyph:?}"
        );
    }
}

/// The resize handle of the top region's panel, as egui's `Panel` registers it: the root
/// ui's scope salting the panel's salt, with `"__resize"` (see `resize_widget_id` in
/// egui's panel.rs). Known to tests so a drag can grab the panel's inner edge exactly.
fn files_resize_id() -> Id {
    egui::ViewportId::ROOT
        .root_ui_id()
        .with_salt(egui::IdSalt::new("browser"))
        .with("__resize")
}

#[test]
fn the_player_region_opens_at_the_stored_height() {
    // A 1200pt window leaves room for both stored player heights.
    let short = Harness::with_state_and_size(
        store_with(
            Layout {
                player_height: Some(500.0),
                ..Layout::default()
            },
            Waveform::default(),
        ),
        vec2(1200.0, 1200.0),
    );
    let tall = Harness::with_state_and_size(
        store_with(
            Layout {
                player_height: Some(600.0),
                ..Layout::default()
            },
            Waveform::default(),
        ),
        vec2(1200.0, 1200.0),
    );
    assert_eq!(tall.layout().player_height, Some(600.0));
    // The player region starts below the file browser: a taller player leaves a shorter
    // browser and raises the waveform by the same amount.
    let pushed =
        tall.rect(Id::unique(WAVEFORM_ID)).top() - short.rect(Id::unique(WAVEFORM_ID)).top();
    assert!((pushed + 100.0).abs() < 1.0, "waveform pushed by {pushed}");
}

#[test]
fn dragging_the_split_edge_stores_the_new_player_height() {
    let mut h = Harness::new();
    let before = h
        .layout()
        .player_height
        .expect("the first-run default is persisted");
    // The first-run player sits at its 500 default with the browser filling the rest, so
    // dragging the edge up shrinks the browser and grows the player.
    let edge = h.rect(files_resize_id()).center();
    h.move_to(edge);
    h.press(edge);
    h.move_to(edge - vec2(0.0, 50.0));
    h.move_to(edge - vec2(0.0, 100.0));
    h.release();
    h.settle();
    let after = h.layout().player_height.expect("the drag persists");
    assert!((after - before - 100.0).abs() < 2.0, "{before} -> {after}");
}

#[test]
fn a_split_drag_saves_the_layout_slice() {
    let mut h = Harness::new();
    let before = h
        .layout()
        .player_height
        .expect("the first-run default is persisted");
    let edge = h.rect(files_resize_id()).center();
    h.move_to(edge);
    h.press(edge);
    h.move_to(edge - vec2(0.0, 100.0));
    h.release();
    h.settle();
    let saved: Layout = h
        .state
        .stored(&StateKey::Layout)
        .expect("the drag saves the layout slice")
        .try_into()
        .unwrap();
    assert_eq!(saved, h.layout(), "the stored slice is the cell's value");
    assert_eq!(
        saved.files_height, None,
        "the deprecated key is never written"
    );
    assert!(
        (saved.player_height.expect("player height saved") - before - 100.0).abs() < 2.0,
        "{before} -> {}",
        saved.player_height.unwrap()
    );
    assert!(
        h.state
            .saves()
            .iter()
            .any(|(key, _)| *key == StateKey::Layout),
        "the save went to the layout key"
    );
}

#[test]
fn shift_holding_still_on_a_zoomed_waveform_holds_once() {
    let mut h = Harness::new();
    h.frame(vec![text("++")]);
    h.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = pos2(wave.right() - 50.0, wave.center().y);
    h.take_log();
    h.press(at);
    for _ in 0..5 {
        h.move_to(at);
    }
    h.release();
    let log = h.take_log();
    assert_eq!(holds(&log).len(), 1, "{log:?}");
    assert_eq!(releases(&log), 1, "{log:?}");
}

/// `DemoApp` with the app's search-input state (ADR-0046): `/` and `FocusSearch` focus the
/// input, text appends to the term while focused, Enter leaves it, Esc clears it.
struct WithSearch {
    inner: Recorder,
    view: ViewModel,
}

impl AppHandle for WithSearch {
    fn dispatch(&mut self, input: Input) {
        match &input {
            Input::Key(k) if k.key == Key::Char('/') && !self.view.search.focused => {
                self.view.search.focused = true;
            }
            Input::Key(k) if k.key == Key::Enter && self.view.search.focused => {
                self.view.search.focused = false;
            }
            Input::Key(k) if k.key == Key::Esc && self.view.search.focused => {
                self.view.search.term.clear();
                self.view.search.focused = false;
            }
            Input::Text(typed) if self.view.search.focused => {
                self.view.search.term.push_str(typed);
            }
            Input::Key(k)
                if k.key == Key::Char('k') && k.mods.ctrl && !self.view.search.focused =>
            {
                self.view.search.focused = true;
            }
            Input::Action(Action::FocusSearch) => self.view.search.focused = true,
            _ => {}
        }
        self.inner.dispatch(input);
    }
    fn tick(&mut self) -> bool {
        self.inner.tick()
    }
    fn view(&self) -> &ViewModel {
        &self.view
    }
    fn should_quit(&self) -> bool {
        false
    }

    fn close(&mut self) {}
}

fn search_harness() -> Harness {
    let log = Rc::new(RefCell::new(Vec::new()));
    let inner = Recorder {
        inner: DemoApp::new(),
        log: log.clone(),
    };
    let view = inner.view().clone();
    Harness::run(
        Box::new(WithSearch { inner, view }),
        log,
        vec2(1200.0, 800.0),
        MemStateStore::new(),
    )
}

fn ctrl_key(key: egui::Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    }
}

#[test]
fn slash_focuses_the_search_input_and_text_types_into_it() {
    let mut h = search_harness();
    h.take_log();
    h.frame(vec![text("/")]);
    assert_eq!(
        h.take_log(),
        vec![Input::Key(KeyPress::plain(Key::Char('/')))]
    );
    h.frame(vec![text("kick")]);
    assert_eq!(h.take_log(), vec![Input::Text("kick".into())]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("kick_"), "search box shown: {shown}");
}

#[test]
fn zoom_keys_type_into_the_focused_search_input() {
    let mut h = search_harness();
    h.frame(vec![text("/")]);
    h.take_log();
    h.frame(vec![text("0n-")]);
    assert_eq!(h.take_log(), vec![Input::Text("0n-".into())]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("0n-_"), "search box shown: {shown}");
}

#[test]
fn ctrl_k_focuses_the_search_input_from_anywhere() {
    let mut h = search_harness();
    h.take_log();
    h.frame(vec![ctrl_key(egui::Key::K)]);
    assert_eq!(
        h.take_log(),
        vec![Input::Key(KeyPress::new(Key::Char('k'), Mods::CTRL))],
        "Ctrl+K reaches the app keymap like any other binding"
    );
    h.frame(vec![text("kick")]);
    assert_eq!(h.take_log(), vec![Input::Text("kick".into())]);
}

#[test]
fn enter_leaves_the_input_and_escape_clears_it() {
    let mut h = search_harness();
    h.frame(vec![text("/"), text("kick")]);
    h.take_log();
    h.frame(vec![key(egui::Key::Enter)]);
    assert_eq!(h.take_log(), vec![Input::Key(KeyPress::plain(Key::Enter))]);
    h.frame(vec![text("x")]);
    assert_eq!(
        h.take_log(),
        vec![Input::Key(KeyPress::plain(Key::Char('x')))],
        "unfocused text goes back to key presses"
    );
    h.frame(vec![text("/"), key(egui::Key::Escape)]);
    assert!(h.view().search.term.is_empty(), "Esc cleared the term");
    assert!(!h.view().search.focused);
}

#[test]
fn the_search_box_renders_its_hint_term_and_cursor() {
    let mut view = DemoApp::new().view().clone();
    view.search.term = "zxqw".into();
    view.search.focused = true;
    let mut h = Harness::showing(view.clone());
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("zxqw_"), "{shown}");

    view.search.focused = false;
    let mut h = Harness::showing(view.clone());
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("zxqw"), "{shown}");
    assert!(!shown.contains("zxqw_"), "{shown}");

    view.search.term.clear();
    let mut h = Harness::showing(view.clone());
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("/ search files"), "{shown}");

    view.search.focused = true;
    let mut h = Harness::showing(view);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("type to filter…"), "{shown}");
}

/// The stroked frame rect containing `point`, smallest first: the search bar rather than the
/// pane frame around it.
fn stroked_rect_containing(output: &FullOutput, point: Pos2) -> Rect {
    fn walk(shape: &Shape, point: Pos2, found: &mut Vec<Rect>) {
        match shape {
            Shape::Rect(r) if r.stroke.width > 0.0 && r.rect.contains(point) => {
                found.push(r.rect);
            }
            Shape::Vec(shapes) => {
                for s in shapes {
                    walk(s, point, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, point, &mut found);
    }
    found.sort_by_key(|rect| rect.width() as u32);
    *found
        .first()
        .expect("a stroked rect contains the hint text")
}

fn hint_text_pos(output: &FullOutput) -> Pos2 {
    fn walk(shape: &Shape, found: &mut Option<Pos2>) {
        match shape {
            Shape::Text(t) if t.galley.text() == "/ search files" => *found = Some(t.pos),
            Shape::Vec(shapes) => {
                for s in shapes {
                    walk(s, found);
                }
            }
            _ => {}
        }
    }
    let mut found = None;
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut found);
    }
    found.expect("the hint text is rendered")
}

#[test]
fn the_search_box_spans_the_pane_and_clicks_anywhere_focus_it() {
    let mut h = Harness::new();
    h.settle();
    let output = h.frame(vec![]);
    let bar = stroked_rect_containing(&output, hint_text_pos(&output));
    assert!(
        bar.width() > 800.0,
        "the bar {bar:?} does not span the pane"
    );

    h.take_log();
    h.click(pos2(bar.right() - 20.0, bar.center().y));
    assert!(
        h.take_log().contains(&Input::Action(Action::FocusSearch)),
        "clicking the empty stretch of the bar focuses the input"
    );
}

#[test]
fn the_search_tooltip_lists_shortcuts_only_while_focused_and_empty() {
    let mut view = DemoApp::new().view().clone();
    view.search_hints = vec![
        ("/, Ctrl+k".into(), "zzfocus zzinput".into()),
        ("Ctrl+l".into(), "zzclear zzterm".into()),
    ];

    // Focused with an empty term: the tooltip shows.
    view.search.focused = true;
    let mut h = Harness::showing(view.clone());
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("zzfocus zzinput"), "{shown}");
    assert!(shown.contains("zzclear zzterm"), "{shown}");
    assert!(shown.contains("Ctrl+l"), "{shown}");

    // The first typed character hides it, even while still focused.
    view.search.term = "k".into();
    let mut h = Harness::showing(view.clone());
    let shown = rendered_text(&h.frame(vec![]));
    assert!(!shown.contains("zzfocus zzinput"), "{shown}");
    assert!(!shown.contains("zzclear zzterm"), "{shown}");

    // Unfocused with an empty term: no tooltip either.
    view.search.term.clear();
    view.search.focused = false;
    let mut h = Harness::showing(view);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(!shown.contains("zzfocus zzinput"), "{shown}");
    assert!(!shown.contains("zzclear zzterm"), "{shown}");
}

#[test]
fn long_search_terms_keep_the_typed_tail_and_cursor_visible() {
    let mut view = DemoApp::new().view().clone();
    view.search.term = format!("{}tail-ß", "0123456789".repeat(40));
    view.search.focused = true;
    let mut h = Harness::showing_with_size(view, vec2(600.0, 800.0));
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains('…'), "{shown}");
    assert!(shown.contains("tail-ß_"), "{shown}");
}

#[test]
fn a_matched_row_draws_its_whole_name_with_the_match_in_the_accent() {
    let mut view = DemoApp::new().view().clone();
    let row = view
        .tree
        .rows
        .iter_mut()
        .find(|r| r.name == "kick_02.wav")
        .expect("demo row");
    row.matched = Some(0..4);
    let mut h = Harness::showing(view);
    let accent = h.ctx.global_style().visuals.selection.bg_fill;
    let output = h.frame(vec![]);
    let hit: Vec<String> = output
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            Shape::Text(t) if t.galley.text() == "kick_02.wav" => Some(t.galley.job.clone()),
            _ => None,
        })
        .flat_map(|job| {
            job.sections
                .iter()
                .filter(|s| s.format.background == accent)
                .map(|s| job.text[s.byte_range.start.0..s.byte_range.end.0].to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(hit, ["kick"]);
}

fn holds(log: &[Input]) -> Vec<f64> {
    actions(log)
        .into_iter()
        .filter_map(|a| match a {
            Action::ScrubHold(f) => Some(f),
            _ => None,
        })
        .collect()
}

fn releases(log: &[Input]) -> usize {
    actions(log)
        .into_iter()
        .filter(|a| *a == Action::ScrubRelease)
        .count()
}

fn seeks(log: &[Input]) -> Vec<f64> {
    actions(log)
        .into_iter()
        .filter_map(|a| match a {
            Action::SeekToFraction(f) => Some(f),
            _ => None,
        })
        .collect()
}

/// The demo plays on wall-clock time, so a zoomed view that should start at frame 0 needs it
/// paused and restarted there; `r` seeks without involving the pointer gestures.
fn paused_at_start() -> Harness {
    let mut h = Harness::new();
    pause_at_start(&mut h);
    h
}

fn pause_at_start(h: &mut Harness) {
    h.frame(vec![key(egui::Key::Space)]);
    h.frame(vec![text("r")]);
    h.settle();
    h.settle();
    h.take_log();
}

fn minimap(h: &Harness) -> Option<Rect> {
    h.ctx.read_response(Id::unique(MINIMAP_ID)).map(|r| r.rect)
}

/// Outlined rectangles on the minimap: the window marking the visible range.
fn minimap_windows(h: &mut Harness) -> usize {
    let strip = minimap(h).expect("minimap");
    h.frame(vec![])
        .shapes
        .iter()
        .filter(|c| match &c.shape {
            Shape::Rect(r) => r.stroke.width > 0.0 && strip.contains_rect(r.rect),
            _ => false,
        })
        .count()
}

#[test]
fn the_minimap_stays_under_the_waveform_at_every_zoom() {
    let mut h = paused_at_start();
    let before = h.layout();
    // Seek to the middle: at whole-file zoom the centred view then covers the whole file.
    h.frontend
        .app
        .dispatch(Input::Action(Action::SeekToFraction(0.5)));
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let strip = minimap(&h).expect("at whole zoom");
    assert_eq!(strip.height(), MINIMAP_MIN_HEIGHT);
    assert!(strip.top() >= wave.bottom(), "{strip:?} under {wave:?}");
    assert!(wave.height() >= MINIMAP_MIN_HEIGHT, "{wave:?}");
    assert_eq!(minimap_windows(&mut h), 0, "the whole file needs no mark");

    for (zoom, windows) in [("+", 1), ("0", 0)] {
        h.frame(vec![text(zoom)]);
        h.frame(vec![]);
        assert_eq!(minimap(&h), Some(strip), "after {zoom}");
        assert_eq!(h.rect(Id::unique(WAVEFORM_ID)), wave, "after {zoom}");
        assert_eq!(minimap_windows(&mut h), windows, "after {zoom}");
    }
    assert_eq!(h.layout(), before, "the pane keeps its height");
}

#[test]
fn the_minimap_keeps_its_place_while_nothing_is_loaded() {
    let mut view = DemoApp::new().view().clone();
    let loaded = minimap(&Harness::showing(view.clone()));
    view.now_playing = None;
    assert!(loaded.is_some());
    assert_eq!(minimap(&Harness::showing(view)), loaded);
}

#[test]
fn a_player_region_too_short_for_both_shows_no_minimap_and_keeps_the_layout() {
    // A very short window leaves the player region (below the file browser and the
    // status bar) too short for the waveform and the minimap together. The stored
    // player height is far above what the window allows, so the clamp is transient and
    // must not overwrite it.
    let mut h = Harness::with_state_and_size(
        store_with(
            Layout {
                player_height: Some(500.0),
                ..Layout::default()
            },
            Waveform::default(),
        ),
        vec2(1200.0, 240.0),
    );
    let before = h.layout();
    h.frame(vec![]);
    assert_eq!(minimap(&h), None);
    assert_eq!(h.layout(), before, "the transient clamp is not persisted");
    assert_eq!(before.player_height, Some(500.0));
}

/// A harness with a zoomed waveform and room for the minimap at its stored height: the
/// player region fills what the file browser and the status bar leave (ADR-0047), so no
/// stored pane height is needed — only a window whose player region leaves the minimap's
/// drag room below the persisted 320pt maximum, so a maximal drag still reaches the
/// waveform's minimum.
fn zoomed_in_a_tall_pane(minimap_height: f32) -> Harness {
    let mut h = Harness::with_state_and_size(
        store_with(
            Layout {
                minimap_height,
                ..Layout::default()
            },
            Waveform::default(),
        ),
        vec2(1200.0, 400.0),
    );
    h.frame(vec![text("+")]);
    h.frame(vec![]);
    h
}

#[test]
fn the_minimap_opens_at_the_stored_height() {
    let h = zoomed_in_a_tall_pane(60.0);
    assert_eq!(minimap(&h).expect("zoomed").height(), 60.0);
}

#[test]
fn dragging_the_gap_above_the_minimap_resizes_it_and_stores_the_height() {
    let mut h = zoomed_in_a_tall_pane(MINIMAP_MIN_HEIGHT);
    let player = h.layout().player_height;
    let strip = minimap(&h).expect("zoomed");
    let gap = pos2(strip.center().x, strip.top() - MINIMAP_GAP / 2.0);
    h.take_log();
    h.press(gap);
    h.move_to(gap - vec2(0.0, 40.0));
    h.release();
    h.frame(vec![]);
    let grown = minimap(&h).expect("zoomed");
    assert_eq!(grown.height(), MINIMAP_MIN_HEIGHT + 40.0, "{grown:?}");
    assert_eq!(grown.bottom(), strip.bottom());
    assert_eq!(h.layout().minimap_height, MINIMAP_MIN_HEIGHT + 40.0);
    assert_eq!(
        h.layout().player_height,
        player,
        "the player region keeps its height"
    );
    assert!(seeks(&h.take_log()).is_empty(), "resizing does not seek");

    let gap = pos2(grown.center().x, grown.top() - MINIMAP_GAP / 2.0);
    h.press(gap);
    h.move_to(gap - vec2(0.0, 1000.0));
    h.release();
    h.frame(vec![]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    assert_eq!(
        wave.height(),
        MINIMAP_MIN_HEIGHT,
        "the waveform keeps its minimum"
    );

    let gap = pos2(grown.center().x, wave.bottom() + MINIMAP_GAP / 2.0);
    h.press(gap);
    h.move_to(gap + vec2(0.0, 1000.0));
    h.release();
    h.frame(vec![]);
    assert_eq!(minimap(&h).expect("zoomed").height(), MINIMAP_MIN_HEIGHT);
}

#[test]
fn clicking_the_minimap_seeks_to_that_share_of_the_whole_file() {
    let mut h = paused_at_start();
    h.frame(vec![text("++")]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let strip = minimap(&h).expect("zoomed");
    h.take_log();
    h.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
    h.click(pos2(wave.right() - 1.0, wave.center().y));
    let main = holds(&h.take_log());
    assert!(
        main.len() == 1 && (main[0] - 0.125).abs() < 0.01,
        "the waveform maps through the zoomed view: {main:?}"
    );
    h.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    h.click(pos2(strip.left() + 0.75 * strip.width(), strip.center().y));
    let mini = seeks(&h.take_log());
    assert!(
        mini.len() == 1 && (mini[0] - 0.75).abs() < 1e-3,
        "the minimap maps onto the whole file: {mini:?}"
    );
}

#[test]
fn dragging_the_minimap_seeks_once_per_distinct_position() {
    let mut h = Harness::new();
    h.frame(vec![text("++")]);
    let strip = minimap(&h).expect("zoomed");
    let at = |f: f32| pos2(strip.left() + f * strip.width(), strip.center().y);
    h.take_log();
    h.press(at(0.25));
    h.move_to(at(0.5));
    h.move_to(at(0.5));
    h.move_to(at(2.0));
    h.release();
    let seeks = seeks(&h.take_log());
    assert_eq!(seeks.len(), 3, "{seeks:?}");
    assert!((seeks[0] - 0.25).abs() < 1e-3, "{seeks:?}");
    assert!((seeks[1] - 0.5).abs() < 1e-3, "{seeks:?}");
    assert_eq!(seeks[2], 1.0, "clamped past the right edge");
}

#[test]
fn releasing_a_minimap_drag_does_not_start_the_waveform_glide() {
    let repaint = |output: &FullOutput| output.viewport_output[&ViewportId::ROOT].repaint_delay;
    let mut h = Harness::new();
    h.frame(vec![key(egui::Key::Space)]);
    h.frame(vec![text("++")]);
    h.settle();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let strip = minimap(&h).expect("zoomed");

    h.press(pos2(wave.center().x, wave.center().y));
    h.release();
    h.frame(vec![]);
    let output = h.frame(vec![]);
    assert_eq!(repaint(&output), Duration::ZERO, "the waveform glides back");
    h.settle();
    h.settle();

    h.press(pos2(strip.center().x, strip.center().y));
    h.release();
    h.frame(vec![]);
    let output = h.frame(vec![]);
    assert!(
        repaint(&output) > Duration::from_secs(1),
        "nothing glides: {:?}",
        repaint(&output)
    );
}

#[test]
fn a_zoomed_waveform_shows_the_times_of_its_visible_range() {
    let np = DemoApp::new()
        .view()
        .now_playing
        .clone()
        .expect("demo file");
    let rate = np.sample_rate.unwrap();
    let eighth = format::time((np.frames.unwrap() as f64 / 8.0).round() as u64, rate);
    let mut h = paused_at_start();
    assert!(!rendered_text(&h.frame(vec![])).contains(&eighth));
    h.frame(vec![text("++")]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains("0:00.000") && shown.contains(&eighth),
        "an eighth of the file shows right of the cursor at the start: {shown}"
    );
}

fn loop_key(pressed: bool) -> Event {
    Event::Key {
        key: egui::Key::H,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn holding_h_loops_once_until_it_is_let_go() {
    let mut h = Harness::new();
    h.take_log();
    for _ in 0..3 {
        h.frame(vec![loop_key(true), text("h")]);
    }
    assert_eq!(actions(&h.take_log()), [Action::HoldFromPlayhead]);
    h.frame(vec![loop_key(false)]);
    assert_eq!(actions(&h.take_log()), [Action::ScrubRelease]);
    h.frame(vec![loop_key(false)]);
    assert_eq!(actions(&h.take_log()), []);
}

#[test]
fn losing_the_window_focus_lets_go_of_h() {
    let mut h = Harness::new();
    h.frame(vec![loop_key(true)]);
    h.take_log();
    h.frame(vec![Event::WindowFocused(false)]);
    h.frame(vec![loop_key(false)]);
    assert_eq!(actions(&h.take_log()), [Action::ScrubRelease]);
}

#[test]
fn h_types_into_the_shelf_picker_but_is_still_let_go_there() {
    let mut h = Harness::new();
    h.frame(vec![loop_key(true)]);
    h.frame(vec![text("s")]);
    h.take_log();
    h.frame(vec![loop_key(false)]);
    assert_eq!(actions(&h.take_log()), [Action::ScrubRelease]);
    h.frame(vec![loop_key(true), text("h"), loop_key(false)]);
    assert_eq!(h.take_log(), [Input::Text("h".into())]);
}

#[test]
fn the_zoomed_view_stands_still_while_h_holds_a_loop() {
    let mut view = DemoApp::new().view().clone();
    let np = view.now_playing.as_mut().expect("demo file");
    let (frames, rate) = (np.frames.unwrap(), np.sample_rate.unwrap());
    let mut show = |h: &mut Harness, at: u64, held: bool| {
        let np = view.now_playing.as_mut().unwrap();
        np.state = PlayState::Paused;
        np.position = sb_core::Frame(at);
        let end = sb_core::Frame(frames * 3 / 4);
        np.hold = held.then(|| sb_core::Region::new(sb_core::Frame(frames / 2), end).unwrap());
        h.frontend.app = Box::new(Fixed(view.clone()));
        rendered_text(&h.frame(vec![]))
    };
    // Two key steps show a quarter of the file, centred on the playhead.
    let left_edge = |at: u64| format::time(at - frames / 8, rate);
    let (from, to) = (frames / 2, frames * 5 / 8);

    let mut h = Harness::new();
    h.frame(vec![text("++")]);
    assert!(show(&mut h, from, false).contains(&left_edge(from)));
    h.frame(vec![loop_key(true)]);
    show(&mut h, from, true);
    let shown = show(&mut h, to, true);
    assert!(shown.contains(&left_edge(from)), "stands still: {shown}");

    h.frame(vec![loop_key(false)]);
    show(&mut h, to, false);
    h.time += RELEASE_GLIDE_SECONDS;
    let shown = show(&mut h, to, false);
    assert!(shown.contains(&left_edge(to)), "follows again: {shown}");
}

#[test]
fn the_zoomed_view_stands_still_while_a_shift_scroll_holds_a_loop() {
    let mut view = DemoApp::new().view().clone();
    let np = view.now_playing.as_mut().expect("demo file");
    let (frames, rate) = (np.frames.unwrap(), np.sample_rate.unwrap());
    let mut show = |h: &mut Harness, at: u64, held: bool| {
        let np = view.now_playing.as_mut().unwrap();
        np.state = PlayState::Paused;
        np.position = sb_core::Frame(at);
        let end = sb_core::Frame(frames * 3 / 4);
        np.hold = held.then(|| sb_core::Region::new(sb_core::Frame(frames / 2), end).unwrap());
        h.frontend.app = Box::new(Fixed(view.clone()));
        rendered_text(&h.frame(vec![]))
    };
    // Two key steps show a quarter of the file, centred on the playhead.
    let left_edge = |at: u64| format::time(at - frames / 8, rate);
    let (from, to) = (frames / 2, frames * 5 / 8);

    let mut h = Harness::new();
    h.frame(vec![text("++")]);
    assert!(show(&mut h, from, false).contains(&left_edge(from)));
    // A Shift+scroll gesture over the waveform holds the loop, as the loop key does.
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    let point = MouseWheelUnit::Point;
    h.scroll(
        point,
        vec2(-wave.width() / 4.0, 0.0),
        TouchPhase::Start,
        Modifiers::SHIFT,
    );
    show(&mut h, from, true);
    let shown = show(&mut h, to, true);
    assert!(shown.contains(&left_edge(from)), "stands still: {shown}");

    h.scroll(point, vec2(0.0, 0.0), TouchPhase::End, Modifiers::SHIFT);
    show(&mut h, to, false);
    h.time += RELEASE_GLIDE_SECONDS;
    let shown = show(&mut h, to, false);
    assert!(shown.contains(&left_edge(to)), "follows again: {shown}");
}

/// The demo file with a loop held at its start, and the harness showing it zoomed by `zoom`.
fn holding_a_loop(zoom: &str) -> Harness {
    let mut view = DemoApp::new().view().clone();
    let np = view.now_playing.as_mut().expect("demo file");
    np.hold = Some(sb_core::Region::new(sb_core::Frame(0), sb_core::Frame(1_000)).unwrap());
    let log = Rc::new(RefCell::new(Vec::new()));
    let app = WithSearch {
        inner: Recorder {
            inner: DemoApp::new(),
            log: log.clone(),
        },
        view,
    };
    let size = vec2(1200.0, 800.0);
    let mut h = Harness::run(Box::new(app), log, size, MemStateStore::new());
    h.frame(vec![text(zoom)]);
    h
}

fn nudges(h: &mut Harness, modifiers: Modifiers) -> Vec<f64> {
    h.take_log();
    for key in [egui::Key::ArrowRight, egui::Key::ArrowLeft] {
        h.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
    }
    let log = h.take_log();
    assert!(
        !log.iter().any(|i| matches!(i, Input::Key(_))),
        "the arrows do not seek too: {log:?}"
    );
    actions(&log)
        .into_iter()
        .map(|a| match a {
            Action::NudgeHold(f) => f,
            other => panic!("expected a nudge, got {other:?}"),
        })
        .collect()
}

#[test]
fn arrows_nudge_the_held_loop_by_a_share_of_the_visible_range() {
    // Two key steps show a quarter of the file.
    for (zoom, share) in [("0", 1.0), ("++", 0.25)] {
        let mut h = holding_a_loop(zoom);
        h.frame(vec![loop_key(true)]);
        for (modifiers, step) in [(Modifiers::NONE, 0.02), (Modifiers::SHIFT, 0.004)] {
            let sent = nudges(&mut h, modifiers);
            let want = [step * share, -step * share];
            assert_eq!(sent.len(), 2, "{sent:?}");
            for (sent, want) in sent.iter().zip(want) {
                assert!((sent - want).abs() < 1e-9, "{sent} vs {want}");
            }
        }
    }
}

#[test]
fn arrows_seek_again_once_h_is_let_go() {
    let mut h = holding_a_loop("0");
    h.frame(vec![loop_key(true)]);
    h.frame(vec![loop_key(false)]);
    h.take_log();
    h.frame(vec![key(egui::Key::ArrowRight)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Right))],
        "the core's seek key"
    );
}

fn enter(pressed: bool) -> Event {
    Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn enter_keeps_the_held_loop_and_its_repeats_never_restart_the_file() {
    let mut h = holding_a_loop("0");
    h.frame(vec![loop_key(true)]);
    h.take_log();
    h.frame(vec![enter(true)]);
    h.frame(vec![enter(true)]);
    assert_eq!(h.take_log(), [Input::Action(Action::LoopHeld)]);
    h.frame(vec![loop_key(false), enter(true)]);
    assert_eq!(h.take_log(), [Input::Action(Action::ScrubRelease)]);
    h.frame(vec![enter(false), enter(true)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Enter))],
        "a new press is the core's again"
    );
}

/// A fake app that models a pointer hold and its lock-in like the real app (ADR-0025, ADR-0026):
/// `ScrubHold` holds a loop around the fraction and plays it, `LoopHeld` makes the held region the
/// file's loop points and ends the hold, `ScrubRelease` ends the hold. Playback advances on tick
/// and wraps within the hold or loop region, as the real player does.
struct HoldApp {
    view: ViewModel,
    log: Rc<RefCell<Vec<Input>>>,
}

impl HoldApp {
    fn harness() -> Harness {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut view = DemoApp::new().view().clone();
        let np = view.now_playing.as_mut().expect("demo file");
        np.state = PlayState::Paused;
        np.position = Frame(np.frames.expect("demo file") / 2);
        Harness::run(
            Box::new(Self {
                view,
                log: log.clone(),
            }),
            log,
            vec2(1200.0, 800.0),
            MemStateStore::new(),
        )
    }

    fn frames(&self) -> u64 {
        self.view
            .now_playing
            .as_ref()
            .and_then(|np| np.frames)
            .expect("demo file")
    }

    /// Holds a loop around `at` and plays from it, as the app does for a hold target.
    fn hold_at(&mut self, at: u64) {
        let np = self.view.now_playing.as_mut().expect("demo file");
        let frames = np.frames.expect("demo file");
        let half = frames / 32;
        let start = at.saturating_sub(half);
        np.hold = Region::new(Frame(start), Frame((start + 2 * half).min(frames))).ok();
        np.position = Frame(at.min(frames - 1));
        np.state = PlayState::Playing;
    }
}

impl AppHandle for HoldApp {
    fn dispatch(&mut self, input: Input) {
        self.log.borrow_mut().push(input.clone());
        let Input::Action(action) = input else {
            return;
        };
        match action {
            Action::ScrubHold(f) => {
                let frames = self.frames();
                self.hold_at((f * frames as f64).round() as u64);
            }
            Action::ScrubScroll(w) => {
                let frames = self.frames();
                let from = self.view.now_playing.as_ref().map_or(0, |np| {
                    np.hold
                        .map_or(np.position.0, |r| (r.start().0 + r.end().0) / 2)
                });
                let at = (from as f64 + f64::from(w) * frames as f64).round() as i64;
                self.hold_at(at.clamp(0, frames as i64 - 1) as u64);
            }
            Action::LoopHeld => {
                let region = self.view.now_playing.as_mut().and_then(|np| np.hold.take());
                if let Some(region) = region {
                    if let Some(np) = self.view.now_playing.as_mut() {
                        np.loop_region = Some(region);
                    }
                    self.view.looping = true;
                }
            }
            Action::ScrubRelease => {
                if let Some(np) = self.view.now_playing.as_mut() {
                    np.hold = None;
                }
            }
            _ => {}
        }
    }

    fn tick(&mut self) -> bool {
        let np = self.view.now_playing.as_mut().expect("demo file");
        if np.state != PlayState::Playing {
            return false;
        }
        let frames = np.frames.expect("demo file");
        let mut at = np.position.0 + frames / 64;
        if let Some(region) = np.hold.or(np.loop_region)
            && at >= region.end().0
        {
            at = region.start().0 + (at - region.end().0) % region.frames();
        }
        np.position = Frame(at.min(frames - 1));
        true
    }

    fn view(&self) -> &ViewModel {
        &self.view
    }

    fn should_quit(&self) -> bool {
        false
    }

    fn close(&mut self) {}
}

#[test]
fn enter_locks_in_a_pointer_hold_and_the_gesture_stays_inert_until_the_button_is_released() {
    let mut h = HoldApp::harness();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = |f: f32| pos2(wave.left() + f * wave.width(), wave.center().y);
    h.take_log();
    h.press_button(at(0.25), PointerButton::Secondary);
    h.move_to(at(0.5));
    let held = holds(&h.take_log());
    assert_eq!(held.len(), 2, "press and move hold: {held:?}");
    assert!((held[0] - 0.25).abs() < 1e-3, "{held:?}");
    assert!((held[1] - 0.5).abs() < 1e-3, "{held:?}");

    h.frame(vec![enter(true)]);
    assert_eq!(actions(&h.take_log()), [Action::LoopHeld]);
    h.move_to(at(0.75));
    h.move_to(at(0.9));
    assert!(
        h.take_log().is_empty(),
        "the locked-in gesture sends no more holds"
    );
    h.frame(vec![enter(false), enter(true)]);
    assert!(
        h.take_log().is_empty(),
        "repeats never reach the core, and no hold is running to lock in"
    );
    h.release_button(PointerButton::Secondary);
    assert!(h.take_log().is_empty());

    h.press_button(at(0.6), PointerButton::Secondary);
    let held = holds(&h.take_log());
    assert_eq!(held.len(), 1, "a new press holds again: {held:?}");
    assert!((held[0] - 0.6).abs() < 1e-3, "{held:?}");
    h.release_button(PointerButton::Secondary);
    assert_eq!(actions(&h.take_log()), [Action::ScrubRelease]);

    h.frame(vec![enter(false), enter(true)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Enter))],
        "Enter is the core's again once no gesture is active"
    );
}

#[test]
fn the_view_stands_still_through_locking_in_a_pointer_hold() {
    let mut h = HoldApp::harness();
    let (frames, rate) = {
        let np = h.view().now_playing.as_ref().expect("demo file");
        (np.frames.unwrap(), np.sample_rate.unwrap())
    };
    h.frame(vec![text("++")]);
    // Two key steps show a quarter of the file, centred on the playhead at its middle.
    let left = format::time(3 * frames / 8, rate);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let at = |f: f32| pos2(wave.left() + f * wave.width(), wave.center().y);
    h.take_log();

    h.press_button(at(0.5), PointerButton::Secondary);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains(&left), "the press view stands: {shown}");
    let held = holds(&h.take_log());
    assert_eq!(held.len(), 1, "the press holds: {held:?}");
    assert!((held[0] - 0.5).abs() < 1e-3, "{held:?}");

    h.frame(vec![enter(true)]);
    assert_eq!(actions(&h.take_log()), [Action::LoopHeld]);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains(&left), "locked in, still standing: {shown}");

    h.move_to(at(0.75));
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains(&left), "the inert gesture: {shown}");

    h.release_button(PointerButton::Secondary);
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains(&left),
        "released, the loop still stands: {shown}"
    );
}

#[test]
fn enter_locks_in_a_scroll_hold_and_the_gesture_stays_inert_until_the_fingers_lift() {
    let mut h = HoldApp::harness();
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    h.move_to(wave.center());
    let point = MouseWheelUnit::Point;
    let quarter = vec2(-wave.width() / 4.0, 0.0);
    h.take_log();
    h.scroll(point, quarter, TouchPhase::Start, Modifiers::SHIFT);
    h.scroll(point, quarter, TouchPhase::Move, Modifiers::SHIFT);
    let sent = actions(&h.take_log());
    assert_eq!(sent.len(), 2, "start and move scroll the hold: {sent:?}");
    assert!(
        sent.iter().all(|a| matches!(a, Action::ScrubScroll(_))),
        "{sent:?}"
    );

    h.frame(vec![enter(true)]);
    assert_eq!(actions(&h.take_log()), [Action::LoopHeld]);
    h.scroll(point, quarter, TouchPhase::Move, Modifiers::SHIFT);
    assert!(
        h.take_log().is_empty(),
        "the locked-in gesture sends no more scrolls"
    );
    h.scroll(point, vec2(0.0, 0.0), TouchPhase::End, Modifiers::SHIFT);
    assert_eq!(actions(&h.take_log()), [Action::ScrubRelease]);

    h.scroll(point, quarter, TouchPhase::Start, Modifiers::SHIFT);
    let sent = actions(&h.take_log());
    assert_eq!(sent.len(), 1, "a new gesture scrolls again: {sent:?}");
    assert!(matches!(sent[0], Action::ScrubScroll(_)), "{sent:?}");
}

#[test]
fn the_zoomed_view_stands_still_while_loop_points_play_and_still_zooms() {
    let mut view = DemoApp::new().view().clone();
    let np = view.now_playing.as_mut().expect("demo file");
    let (frames, rate) = (np.frames.unwrap(), np.sample_rate.unwrap());
    let start = frames / 2;
    let points =
        sb_core::Region::new(sb_core::Frame(start), sb_core::Frame(start + frames / 16)).unwrap();
    np.state = PlayState::Paused;
    np.loop_region = Some(points);
    let mut show = |h: &mut Harness, at: u64, events: Vec<Event>| {
        view.now_playing.as_mut().unwrap().position = sb_core::Frame(at);
        h.frontend.app = Box::new(Fixed(view.clone()));
        rendered_text(&h.frame(events))
    };
    let mut h = Harness::new();
    // Two key steps show a quarter of the file, centred on the playhead.
    show(&mut h, start, vec![text("++")]);
    let edge = format::time(start - frames / 8, rate);
    assert!(show(&mut h, start, vec![]).contains(&edge));
    let shown = show(&mut h, start + frames / 16, vec![]);
    assert!(shown.contains(&edge), "stands still: {shown}");

    // One more step shows an eighth, fitted to the playhead again.
    show(&mut h, start, vec![text("+")]);
    let edge = format::time(start - frames / 16, rate);
    let shown = show(&mut h, start, vec![]);
    assert!(shown.contains(&edge), "zooms: {shown}");
}

#[test]
fn ctrl_arrows_reach_the_core_while_h_is_down() {
    let mut h = holding_a_loop("0");
    h.frame(vec![loop_key(true)]);
    h.take_log();
    h.frame(vec![Event::Key {
        key: egui::Key::ArrowUp,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    }]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::new(Key::Up, Mods::CTRL))],
        "and h stays down"
    );
}

/// A fake app modeling the tempo pane (ADR-0043, presented as a pane since ADR-0047) for
/// frontend tests: the first `t` shows and focuses the pane, further `t` presses tap,
/// Enter applies and Esc cancels while the pane holds focus — both leave the pane
/// visible (ADR-0047). The tempo math itself is tested in sb-app; here the estimate is
/// canned.
struct TapTempoApp {
    view: ViewModel,
    log: Rc<RefCell<Vec<Input>>>,
}

impl TapTempoApp {
    fn harness() -> Harness {
        let log = Rc::new(RefCell::new(Vec::new()));
        let view = DemoApp::new().view().clone();
        Harness::run(
            Box::new(Self {
                view,
                log: log.clone(),
            }),
            log,
            vec2(1200.0, 800.0),
            store_with(Layout::default(), Waveform::default()),
        )
    }

    fn pane(&mut self) -> &mut TempoPane {
        self.view.tempo.as_mut().expect("pane open")
    }
}

impl AppHandle for TapTempoApp {
    fn dispatch(&mut self, input: Input) {
        self.log.borrow_mut().push(input.clone());
        let Input::Key(key) = input else { return };
        let open = self.view.tempo.is_some();
        let focused = self.view.focus == Pane::Tempo;
        match key.key {
            Key::Char('t') if !open => {
                self.view.tempo = Some(TempoPane {
                    source: TempoSource::Tap,
                    auto_apply: false,
                    taps: 0,
                    tapped_bpm: None,
                    live: None,
                    tap_marks: Vec::new(),
                    tap_estimates: Vec::new(),
                    track_bpm: Some(120.0),
                    rate: None,
                    notice: None,
                    tap: "t".into(),
                    mode: "e".into(),
                    flag: "Ctrl+a".into(),
                    apply: "Ctrl+Enter".into(),
                    cancel: "Esc".into(),
                });
                self.view.focus = Pane::Tempo;
            }
            Key::Char('t') => {
                let pane = self.pane();
                pane.taps += 1;
                pane.tap_marks.push(0.0); // age 0: the tap just happened
                if pane.taps >= 2 {
                    pane.tapped_bpm = Some(120.0);
                    pane.tap_estimates.push((0.0, 120.0));
                }
            }
            // Apply and cancel leave the pane visible (ADR-0047 amendment); cancel
            // clears the series, apply keeps it. Apply is ctrl+Return; plain Enter
            // keeps its file-browser role and does nothing here.
            Key::Enter if open && focused && key.mods.ctrl => {
                let pane = self.pane();
                if pane.tapped_bpm.is_some() {
                    pane.rate = Some(1.0);
                }
            }
            Key::Enter if open && focused => {}
            Key::Esc if open && focused => {
                let pane = self.pane();
                pane.taps = 0;
                pane.tapped_bpm = None;
                pane.rate = None;
                pane.tap_marks.clear();
                pane.tap_estimates.clear();
            }
            _ => {}
        }
    }

    fn tick(&mut self) -> bool {
        false
    }

    fn view(&self) -> &ViewModel {
        &self.view
    }

    fn should_quit(&self) -> bool {
        false
    }

    fn close(&mut self) {}
}

#[test]
fn t_opens_the_tempo_pane_and_further_taps_route_as_keys() {
    let mut h = TapTempoApp::harness();
    h.take_log();
    h.frame(vec![text("t")]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Char('t')))],
        "the opening t reaches the app as a key"
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains("Autoapply"),
        "the pane's mode selector is shown: {shown}"
    );
    assert!(
        shown.contains("no taps yet"),
        "the empty trigger graph hint: {shown}"
    );
    assert!(shown.contains("track 120.0 BPM"), "{shown}");
    assert!(
        shown.contains("—.— BPM"),
        "the pill shows a dimmed placeholder until two taps: {shown}"
    );

    h.frame(vec![text("t")]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Char('t')))],
        "a tap in the pane is a key press too"
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("1 tap"), "{shown}");

    h.frame(vec![text("t")]);
    h.take_log();
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("2 taps"), "{shown}");
    assert!(
        shown.contains("—.—x"),
        "no rate until applied, the preview shows its placeholder: {shown}"
    );
    assert!(
        shown.contains("120.0 BPM"),
        "the big pill shows the estimate: {shown}"
    );
    assert!(
        !shown.contains("—.— BPM"),
        "the placeholder is gone: {shown}"
    );

    // Apply is ctrl+Return (ADR-0047 amendment): the factor preview lights up.
    h.frame(vec![ctrl_key(egui::Key::Enter)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::new(Key::Enter, Mods::CTRL))],
        "ctrl+Return reaches the app as a key"
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("1.000x"), "the factor preview: {shown}");
}

#[test]
fn ctrl_return_and_esc_with_the_tempo_pane_focused_route_as_keys_and_leave_it_visible() {
    let mut h = TapTempoApp::harness();
    h.frame(vec![text("t")]);
    h.frame(vec![text("t")]);
    h.frame(vec![text("t")]);
    h.take_log();
    // Apply is the global-while-visible ctrl+Return binding (ADR-0047 amendment).
    h.frame(vec![ctrl_key(egui::Key::Enter)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::new(Key::Enter, Mods::CTRL))],
        "ctrl+Return reaches the app, which applies"
    );
    assert_eq!(
        h.view().tempo.as_ref().unwrap().rate,
        Some(1.0),
        "ctrl+Return applied the matching rate"
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains("Autoapply"),
        "apply leaves the pane visible (ADR-0047): {shown}"
    );
    // Plain Enter keeps its file-browser role: the frontend yields it to the app as a
    // plain key press (the activate binding), not the hold handling.
    h.take_log();
    h.frame(vec![key(egui::Key::Enter)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Enter))],
        "plain Enter reaches the app with its file-browser role"
    );

    h.take_log();
    h.frame(vec![key(egui::Key::Escape)]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Esc))],
        "Esc reaches the app, which cancels"
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains("Autoapply"),
        "cancel leaves the pane visible (ADR-0047): {shown}"
    );
    assert!(
        shown.contains("no taps yet"),
        "cancel clears the series and the graphs: {shown}"
    );
}

#[test]
fn the_tempo_pane_takes_text_keys_as_keys_not_text() {
    let mut h = TapTempoApp::harness();
    h.frame(vec![text("t")]);
    h.take_log();
    h.frame(vec![text("t")]);
    assert_eq!(
        h.take_log(),
        [Input::Key(KeyPress::plain(Key::Char('t')))],
        "no Input::Text while the pane is open"
    );
}

/// A canned live reading set for the tempo pane tests (ADR-0044): `peaks`
/// capture-wave columns and the `(age, bpm)` history points.
fn live_tempo(
    bpm: Option<f32>,
    confidence: Option<f32>,
    peaks: usize,
    history: &[(f32, f32)],
) -> LiveTempo {
    LiveTempo {
        bpm,
        confidence,
        wave: (0..peaks)
            .map(|i| LivePeak {
                min: -0.25 - (i % 3) as f32 * 0.25,
                max: 0.25 + (i % 5) as f32 * 0.15,
            })
            .collect::<Vec<_>>()
            .into(),
        history: history
            .iter()
            .map(|&(age, bpm)| LiveTempoPoint { age, bpm })
            .collect::<Vec<_>>()
            .into(),
    }
}

/// A fake app showing a canned tempo pane (ADR-0044) in a chosen source with
/// canned live data; everything dispatched to it is recorded for assertions.
/// The pane itself never changes — the sb-app state machine is tested there.
struct TempoPaneApp {
    view: ViewModel,
    log: Rc<RefCell<Vec<Input>>>,
}

impl TempoPaneApp {
    fn harness(
        source: TempoSource,
        auto_apply: bool,
        live: Option<LiveTempo>,
        notice: Option<&str>,
    ) -> Harness {
        Self::harness_with_pane(TempoPane {
            source,
            auto_apply,
            taps: 2,
            tapped_bpm: Some(120.0),
            live,
            tap_marks: Vec::new(),
            tap_estimates: Vec::new(),
            track_bpm: Some(120.0),
            rate: Some(1.0),
            notice: notice.map(str::to_owned),
            tap: "t".into(),
            mode: "e".into(),
            flag: "Ctrl+a".into(),
            apply: "Ctrl+Enter".into(),
            cancel: "Esc".into(),
        })
    }

    fn harness_with_pane(pane: TempoPane) -> Harness {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut view = DemoApp::new().view().clone();
        view.tempo = Some(pane);
        view.focus = Pane::Tempo;
        Harness::run(
            Box::new(Self {
                view,
                log: log.clone(),
            }),
            log,
            vec2(1200.0, 800.0),
            store_with(Layout::default(), Waveform::default()),
        )
    }
}

impl AppHandle for TempoPaneApp {
    fn dispatch(&mut self, input: Input) {
        self.log.borrow_mut().push(input);
    }

    fn tick(&mut self) -> bool {
        false
    }

    fn view(&self) -> &ViewModel {
        &self.view
    }

    fn should_quit(&self) -> bool {
        false
    }

    fn close(&mut self) {}
}

/// Vertical line segments drawn inside `rect`: the capture wave's columns.
fn vertical_lines_in(output: &FullOutput, rect: Rect) -> usize {
    fn count(shape: &Shape, rect: Rect, out: &mut usize) {
        match shape {
            Shape::LineSegment { points, .. }
                if points[0].x == points[1].x && rect.contains(points[0]) =>
            {
                *out += 1;
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| count(s, rect, out)),
            _ => {}
        }
    }
    let mut out = 0;
    for clipped in &output.shapes {
        count(&clipped.shape, rect, &mut out);
    }
    out
}

/// Horizontal line segments drawn inside `rect`: the plot's dashed reference line.
fn horizontal_lines_in(output: &FullOutput, rect: Rect) -> usize {
    fn count(shape: &Shape, rect: Rect, out: &mut usize) {
        match shape {
            Shape::LineSegment { points, .. }
                if points[0].y == points[1].y && rect.contains(points[0]) =>
            {
                *out += 1;
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| count(s, rect, out)),
            _ => {}
        }
    }
    let mut out = 0;
    for clipped in &output.shapes {
        count(&clipped.shape, rect, &mut out);
    }
    out
}

/// The fallback colors of the text shapes whose text is exactly `wanted`: what
/// `painter.galley` was asked to paint them in.
fn text_fallback_colors(output: &FullOutput, wanted: &str) -> Vec<Color32> {
    fn collect(shape: &Shape, wanted: &str, out: &mut Vec<Color32>) {
        match shape {
            Shape::Text(t) if t.galley.text() == wanted => out.push(t.fallback_color),
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, wanted, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, wanted, &mut out);
    }
    out
}

#[test]
fn the_selector_offers_two_sources_and_the_auto_apply_flag() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let live = (source == TempoSource::Ext)
                .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
            let mut h = settled(source, auto_apply, live, None);
            let output = h.frame(vec![]);
            let shown = rendered_text(&output);
            for label in ["Tap", "EXT", "Autoapply"] {
                assert!(
                    !text_rects(&output, label).is_empty(),
                    "{label} pill missing in {source:?}/auto_apply={auto_apply}:\n{shown}"
                );
            }
            assert!(
                !text_rects(&output, "t").is_empty(),
                "the tap key pill in {source:?}/auto_apply={auto_apply}:\n{shown}"
            );
            assert!(
                !text_rects(&output, "e").is_empty(),
                "the mode key pill in {source:?}/auto_apply={auto_apply}:\n{shown}"
            );
            for stale in ["Live", "Live-apply"] {
                assert!(
                    text_rects(&output, stale).is_empty(),
                    "no {stale:?} text in {source:?}/auto_apply={auto_apply}:\n{shown}"
                );
            }
        }
    }
}

#[test]
fn clicking_the_selector_pills_dispatches_their_actions() {
    let mut h = settled(TempoSource::Tap, false, None, None);
    h.take_log();
    for source in [TempoSource::Ext, TempoSource::Tap] {
        let at = h.rect(tempo_source_button_id(source)).center();
        h.click(at);
        assert_eq!(
            actions(&h.take_log()),
            vec![Action::SelectTempoSource(source)],
            "clicking the {source:?} pill"
        );
        h.move_to(pos2(5.0, 5.0));
    }
    let at = h.rect(tempo_auto_apply_button_id()).center();
    h.click(at);
    assert_eq!(
        actions(&h.take_log()),
        vec![Action::ToggleAutoApply],
        "clicking the Autoapply pill"
    );
}

#[test]
fn the_active_source_is_highlighted_in_the_selector() {
    let theme = crate::Theme::default();
    let on_fill = theme.color(ColorName::Sky).linear_multiply(BUTTON_FILL_ON);
    let off_fill = theme
        .color(ColorName::Subtext0)
        .linear_multiply(BUTTON_FILL_OFF);
    for source in [TempoSource::Tap, TempoSource::Ext] {
        let live = (source == TempoSource::Ext)
            .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
        let mut h = settled(source, false, live, None);
        let output = h.frame(vec![]);
        let on_rects = rects_with_fill(&output, on_fill);
        let off_rects = rects_with_fill(&output, off_fill);
        for segment in [TempoSource::Tap, TempoSource::Ext] {
            let center = h.rect(tempo_source_button_id(segment)).center();
            let highlighted = on_rects.iter().any(|r| r.rect.contains(center));
            let dimmed = off_rects.iter().any(|r| r.rect.contains(center));
            assert_eq!(
                highlighted,
                segment == source,
                "{segment:?} highlight in {source:?} mode"
            );
            assert_eq!(
                dimmed,
                segment != source,
                "{segment:?} dim in {source:?} mode"
            );
        }
    }
}

#[test]
fn the_fixed_sections_match_the_source_and_the_flag() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let live = (source == TempoSource::Ext)
                .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
            let mut h = settled(source, auto_apply, live, None);
            let output = h.frame(vec![]);
            let shown = rendered_text(&output);
            // The rate preview is factor-only, in both sources.
            assert!(
                shown.contains("1.000x"),
                "{source:?}/auto_apply={auto_apply} factor preview: {shown}"
            );
            assert!(
                !shown.contains("→ rate") && !shown.contains("→"),
                "no track/arrow/target in the preview, {source:?}/auto_apply={auto_apply}: {shown}"
            );
            // The tap count renders inside the Tap capture graph, not in Ext.
            assert_eq!(
                shown.contains("2 taps"),
                source == TempoSource::Tap,
                "{source:?}/auto_apply={auto_apply} tap count in the graph: {shown}"
            );
            let line = match source {
                TempoSource::Tap => "auto-apply: the rate follows the tapped beat",
                TempoSource::Ext => "auto-apply: the rate follows the detected beat",
            };
            assert_eq!(
                shown.contains(line),
                auto_apply,
                "{source:?}/auto_apply={auto_apply} auto-apply line: {shown}"
            );
        }
    }
}

#[test]
fn the_ext_source_shows_the_detected_bpm_and_the_capture_sections() {
    for auto_apply in [false, true] {
        let mut h = settled(
            TempoSource::Ext,
            auto_apply,
            Some(live_tempo(
                Some(128.4),
                Some(0.9),
                64,
                &[(1.5, 126.0), (3.0, 127.2), (4.5, 128.4)],
            )),
            None,
        );
        let output = h.frame(vec![]);
        let shown = rendered_text(&output);
        assert!(
            shown.contains("128.4 BPM"),
            "the big pill shows the detected BPM:\n{shown}"
        );
        assert!(!shown.contains("—.— BPM"), "{shown}");
        assert!(shown.contains("1.000x"), "the factor preview:\n{shown}");
        assert!(
            !text_rects(&output, "track 120.0 BPM").is_empty(),
            "the plot's track reference label:\n{shown}"
        );
        assert!(
            !text_rects(&output, "capture").is_empty(),
            "the capture section caption:\n{shown}"
        );
        // The capture wave draws one min/max column per peak.
        let wave = h.rect(live_wave_id());
        assert_eq!(
            vertical_lines_in(&output, wave),
            64,
            "one column per capture peak"
        );
        // The plot draws the dashed track reference and the history line.
        let plot = h.rect(live_plot_id());
        assert!(
            horizontal_lines_in(&output, plot) > 8,
            "the dashed track reference"
        );
        assert!(
            longest_line_in(&output, plot) >= 3,
            "the detected-BPM history line"
        );
    }
}

#[test]
fn the_bpm_pill_shows_a_placeholder_until_the_first_reading() {
    let mut h = settled(
        TempoSource::Ext,
        false,
        Some(live_tempo(None, None, 0, &[])),
        None,
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("—.— BPM"), "{shown}");
    assert!(shown.contains("listening…"), "empty capture wave:\n{shown}");
    assert!(shown.contains("no readings yet"), "empty history:\n{shown}");

    let mut h = settled(
        TempoSource::Ext,
        false,
        Some(live_tempo(Some(128.4), Some(0.9), 4, &[(1.0, 128.4)])),
        None,
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("128.4 BPM"), "{shown}");
    assert!(!shown.contains("—.— BPM"), "{shown}");
    assert!(!shown.contains("listening…"), "{shown}");
    assert!(!shown.contains("no readings yet"), "{shown}");
}

#[test]
fn a_reading_below_the_confidence_floor_is_dimmed() {
    let theme = crate::Theme::default();
    let sky = theme.color(ColorName::Sky);
    let pill = |confidence: Option<f32>| {
        let mut h = settled(
            TempoSource::Ext,
            false,
            Some(live_tempo(Some(128.4), confidence, 4, &[(1.0, 128.4)])),
            None,
        );
        text_fallback_colors(&h.frame(vec![]), "128.4 BPM")
    };
    assert_eq!(pill(Some(0.9)), vec![sky], "a confident reading");
    assert_eq!(pill(None), vec![sky], "a reading without a confidence");
    assert_eq!(
        pill(Some(0.05)),
        vec![sky.gamma_multiply(0.45)],
        "below format::MIN_CONFIDENCE the pill dims, like the readouts the floor hides"
    );
}

#[test]
fn the_notice_shows_in_the_pane() {
    let mut h = settled(
        TempoSource::Ext,
        false,
        Some(live_tempo(None, None, 0, &[])),
        Some("no input device"),
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(shown.contains("no input device"), "{shown}");
}

/// A tempo-pane harness whose column has settled: `read_response` lags one frame
/// behind the pass that rendered the widget. Three extra frames put that behind
/// us, so rects are stable and colors exact.
fn settled(
    source: TempoSource,
    auto_apply: bool,
    live: Option<LiveTempo>,
    notice: Option<&str>,
) -> Harness {
    let mut h = TempoPaneApp::harness(source, auto_apply, live, notice);
    for _ in 0..3 {
        h.frame(vec![]);
    }
    h
}

// ---------------------------------------------------------------------------
// Title-coverage detection: what is painted over a text, in paint order.
// ---------------------------------------------------------------------------

/// A painted text or rect leaf, in emission order, with its clip rect.
struct PaintedLeaf {
    order: usize,
    text: Option<String>,
    fill: Option<Color32>,
    rect: Rect,
    clip: Rect,
}

impl PaintedLeaf {
    fn desc(&self) -> String {
        if let Some(text) = &self.text {
            format!("text {text:?}")
        } else if let Some(fill) = &self.fill {
            format!("rect fill {fill:?}")
        } else {
            "shape".to_owned()
        }
    }
}

/// Every painted text/rect leaf in emission order (later leaves paint over earlier ones).
fn painted_leaves(output: &FullOutput) -> Vec<PaintedLeaf> {
    fn walk(shape: &Shape, clip: Rect, order: &mut usize, out: &mut Vec<PaintedLeaf>) {
        match shape {
            Shape::Text(t) => out.push(PaintedLeaf {
                order: *order,
                text: Some(t.galley.text().to_owned()),
                fill: None,
                rect: t.visual_bounding_rect(),
                clip,
            }),
            Shape::Rect(r) => out.push(PaintedLeaf {
                order: *order,
                text: None,
                fill: Some(r.fill),
                rect: r.rect,
                clip,
            }),
            Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, order, out)),
            _ => {}
        }
        *order += 1;
    }
    let mut out = Vec::new();
    let mut order = 0;
    for clipped in &output.shapes {
        walk(&clipped.shape, clipped.clip_rect, &mut order, &mut out);
    }
    out
}

/// Find the leaf for `text`: an exact match, else a kept tail suffix (head elision keeps
/// the tail, so a suffix finds shortened titles too).
fn find_text<'a>(leaves: &'a [PaintedLeaf], text: &str) -> Option<&'a PaintedLeaf> {
    let suffix: String = text
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    leaves
        .iter()
        .find(|l| l.text.as_deref() == Some(text))
        .or_else(|| {
            leaves
                .iter()
                .find(|l| l.text.as_deref().is_some_and(|t| t.ends_with(&suffix)))
        })
}

fn intersects(a: Rect, b: Rect) -> bool {
    a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
}

/// Everything painted after `text` whose clipped rect intersects its clipped ink: what
/// covers the text, in paint order.
fn covered_by(output: &FullOutput, text: &str) -> Vec<PaintedLeaf> {
    let leaves = painted_leaves(output);
    let Some((order, ink)) = find_text(&leaves, text).map(|l| (l.order, l.rect.intersect(l.clip)))
    else {
        return Vec::new();
    };
    leaves
        .into_iter()
        .filter(|l| l.order > order && intersects(ink, l.rect.intersect(l.clip)))
        .collect()
}

/// The laid-out text of `text`'s leaf (the elided string when it was shortened).
fn text_of<'a>(leaves: &'a [PaintedLeaf], text: &str) -> Option<&'a str> {
    find_text(leaves, text).and_then(|l| l.text.as_deref())
}

/// Assert the laid-out title is head-elided: a leading "…" with the tail kept.
fn assert_head_elided(laid: &str, full: &str, what: &str) {
    let Some(tail) = laid.strip_prefix('…') else {
        panic!("{what}: not head-elided: {laid:?}");
    };
    assert!(!tail.is_empty(), "{what}: ellipsis alone: {laid:?}");
    assert!(
        tail.len() < full.len(),
        "{what}: nothing elided: {laid:?} vs {full:?}"
    );
    assert!(
        full.ends_with(tail),
        "{what}: tail not kept: {laid:?} vs {full:?}"
    );
}

fn long_now_playing(name: &str) -> NowPlaying {
    NowPlaying {
        path: PathBuf::from("/x.wav"),
        name: name.into(),
        state: PlayState::Playing,
        position: Frame(22_050),
        rate: 1.0,
        frames: Some(44_100),
        sample_rate: Some(44_100),
        properties: Some(sb_core::AudioProps {
            sample_rate: 44_100,
            channels: 2,
            bit_depth: Some(24),
            frames: Some(44_100),
            codec: sb_core::Codec::Wav,
        }),
        peaks: None,
        tempo: vec![reading(120.0, Basis::Signal)],
        fitted_grid: None,
        pcm: None,
        hold: None,
        loop_region: None,
        hand: None,
        scrubbing: false,
    }
}

#[test]
fn tree_titles_head_elide_before_the_badges() {
    let long_file = "a-very-long-file-name-that-reaches-the-trailing-badges.wav";
    let long_folder = "another-very-long-folder-name-that-reaches-the-trailing-pills";
    let mut view = tree_with(vec![
        tree_row(
            long_file,
            Some(reading(120.0, Basis::Signal)),
            &["one shots"],
        ),
        folder_row(
            long_folder,
            FolderTempo::Summary {
                min: 120.0,
                max: 140.0,
                avg: 130.0,
                stddev: 10.0,
            },
            &[],
        ),
    ]);
    // The shelves view hidden, so the lone files split fills the top region's width.
    view.shelves_visible = false;
    // (width, file title, folder title): None = skipped (no room for even "…"), Some(true) =
    // head-elided, Some(false) = full. The files split spans the window width minus the
    // panel margins; the folder row carries three pills and stops fitting one step earlier.
    for (width, file_state, folder_state) in [
        (300.0, Some(true), None),
        (400.0, Some(true), Some(true)),
        (600.0, Some(false), Some(true)),
        (700.0, Some(false), Some(false)),
        (1100.0, Some(false), Some(false)),
    ] {
        let mut h = Harness::showing_with_size(view.clone(), vec2(width, 300.0));
        let output = h.frame(vec![]);
        let leaves = painted_leaves(&output);
        for (text, state) in [(long_file, file_state), (long_folder, folder_state)] {
            let laid = text_of(&leaves, text);
            match state {
                None => assert!(
                    laid.is_none(),
                    "{text:?} at width {width}: title should be skipped, got {laid:?}"
                ),
                Some(elided) => {
                    let laid =
                        laid.unwrap_or_else(|| panic!("{text:?} at width {width}: title missing"));
                    if elided {
                        assert_head_elided(laid, text, &format!("{text:?} at width {width}"));
                    } else {
                        assert_eq!(laid, text, "{text:?} at width {width}: unexpected elision");
                    }
                    let covering = covered_by(&output, text);
                    assert!(
                        covering.is_empty(),
                        "{text:?} at width {width} covered by {:?}",
                        covering.iter().map(|l| l.desc()).collect::<Vec<_>>()
                    );
                }
            }
        }
    }
}

#[test]
fn transport_title_head_elides_before_position_glyph_and_badges() {
    let long_track = "Charlie Power – Flow EP – 04 Charlie Power & Wolf Tech – Old Mix.flac";
    let view = ViewModel {
        now_playing: Some(long_now_playing(long_track)),
        ..ViewModel::default()
    };
    // The transport lives in the full-width player region, as before ADR-0047, so its
    // width is the window minus the panel margins; the window also needs height for the
    // region to exist.
    for (width, elided) in [(600.0, true), (700.0, true), (900.0, true), (1000.0, false)] {
        let mut h = Harness::showing_with_size(view.clone(), vec2(width, 800.0));
        let output = h.frame(vec![]);
        let leaves = painted_leaves(&output);
        let laid = text_of(&leaves, long_track).expect("title painted");
        if elided {
            assert_head_elided(laid, long_track, &format!("width {width}"));
        } else {
            assert_eq!(laid, long_track, "width {width}: unexpected elision");
        }
        for text in [long_track, "0:00.500 / 0:01.000", "▶"] {
            let covering = covered_by(&output, text);
            assert!(
                covering.is_empty(),
                "{text:?} at width {width} covered by {:?}",
                covering.iter().map(|l| l.desc()).collect::<Vec<_>>()
            );
        }
    }
}

/// Wherever something covers a text, a background-colored mask must be painted between
/// them — the safety net that keeps any residual overlap a clean cut instead of mush.
#[test]
fn any_title_coverage_is_masked() {
    let long_file = "a-very-long-file-name-that-reaches-the-trailing-badges.wav";
    let long_track = "Charlie Power – Flow EP – 04 Charlie Power & Wolf Tech – Old Mix.flac";
    let tree = tree_with(vec![tree_row(
        long_file,
        Some(reading(120.0, Basis::Signal)),
        &["one shots"],
    )]);
    let transport = ViewModel {
        now_playing: Some(long_now_playing(long_track)),
        ..ViewModel::default()
    };
    for step in 0..=20 {
        let width = 400.0 + 50.0 * step as f32;
        for (view, texts) in [
            (tree.clone(), vec![long_file]),
            (
                transport.clone(),
                vec![long_track, "0:00.500 / 0:01.000", "▶"],
            ),
        ] {
            let mut h = Harness::showing_with_size(view, vec2(width, 800.0));
            let output = h.frame(vec![]);
            let background = h.ctx.global_style().visuals.panel_fill;
            let leaves = painted_leaves(&output);
            for text in texts {
                let Some(target) = find_text(&leaves, text) else {
                    continue;
                };
                let ink = target.rect.intersect(target.clip);
                for leaf in leaves
                    .iter()
                    .filter(|l| l.order > target.order && intersects(ink, l.rect.intersect(l.clip)))
                {
                    let hit = ink.intersect(leaf.rect.intersect(leaf.clip));
                    let is_mask = leaf.fill == Some(background);
                    let masked = leaves.iter().any(|m| {
                        m.order > target.order
                            && m.order < leaf.order
                            && m.fill == Some(background)
                            && m.rect.contains_rect(hit)
                    });
                    assert!(
                        masked || is_mask,
                        "{text:?} at width {width} covered unmasked by {} over {:?}",
                        leaf.desc(),
                        hit
                    );
                }
            }
        }
    }
}

/// The real App over fake adapters, as the binary composes it, plus the fake handles
/// tests script: the clock drives tap timing, the analysis scripts facet replies.
struct RealApp {
    app: sb_app::App,
    clock: ManualClock,
    analysis: FakeAnalysis,
    /// The app's own state store, to assert what the app persisted.
    state: MemStateStore,
    /// The output-devices fake, to script target lists (ADR-0052).
    outputs: FakeOutputDevices,
}

/// Builds the real App over fake adapters, as the binary composes it.
fn real_app(files: &[&str]) -> RealApp {
    use sb_app::{App, Ports, Startup};
    use sb_core::fakes::{
        FakeExporter, FakeLibrary, FakeLiveInput, FakeOutputDevices, FakePlayer, FakeSyncPeers,
        LoadReply, MemSettingsStore, MemShelfStore, MemStateStore,
    };
    use sb_core::{Settings, ShelfSet, ShelvesState, ViewsState, event_channel};
    use std::path::Path;
    use std::sync::Arc;

    let root = Path::new("/lib");
    let (sink, queue, _wake) = event_channel();
    let library = FakeLibrary::with_files(sink.clone(), root, files);
    let player = FakePlayer::new(sink.clone());
    player.set_load_reply(LoadReply::Loaded {
        frames: Some(44100),
        sample_rate: 44100,
    });
    let analysis = FakeAnalysis::new(sink.clone());
    let clock = ManualClock::new();
    let state = MemStateStore::new();
    let outputs = FakeOutputDevices::new(sink.clone());
    let ports = Ports {
        library: Box::new(library),
        player: Box::new(player),
        analysis: Box::new(analysis.clone()),
        exporter: Box::new(FakeExporter::new(sink.clone())),
        shelf_store: Box::new(MemShelfStore::new(ShelfSet::new())),
        settings_store: Box::new(MemSettingsStore::new(Settings::default())),
        state_store: Arc::new(state.clone()),
        clock: Box::new(clock.clone()),
        live_input: Box::new(FakeLiveInput::new()),
        outputs: Box::new(outputs.clone()),
        sync: Box::new(FakeSyncPeers::new("0000000000000001", "test-host")),
        file_exists: Box::new(|_| true),
    };
    let startup = Startup {
        root: root.to_path_buf(),
        export_root: root.join("exports"),
        settings: Ok(Settings::default()),
        shelves: Ok(ShelfSet::new()),
        session: Ok(None),
        shelves_state: Ok(ShelvesState::default()),
        views: Ok(ViewsState::default()),
    };
    RealApp {
        app: App::new(ports, startup, queue),
        clock,
        analysis,
        state,
        outputs,
    }
}

/// The cursor row must stay rendered when the tree's content size changes under it: dirs
/// expanding in a burst, the filter applied, results arriving, the term cleared. egui applies
/// an explicit scroll offset against the previous frame's content bounds, and its rubber-band
/// spring then drags the view for many frames — off the cursor row, which the follow logic
/// cannot correct because the cursor index did not change. theme.apply disables rubber-banding;
/// without it this test fails within a few frames of the first content change.
#[test]
fn cursor_row_stays_rendered_when_content_size_changes() {
    let mut files: Vec<String> = Vec::new();
    for d in 0..30 {
        for f in 0..10 {
            files.push(format!("d{d:02}/f{f:02}.wav"));
        }
    }
    files.push("d29/kick.wav".into());
    let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();

    let log = Rc::new(RefCell::new(Vec::new()));
    let mut h = Harness::run(
        Box::new(real_app(&file_refs).app),
        log,
        vec2(1200.0, 800.0),
        MemStateStore::new(),
    );
    crate::install(&h.ctx, &crate::Theme::default());

    let assert_cursor_rendered = |h: &Harness, what: &str| {
        let v = h.view();
        let Some(cursor) = v.tree.cursor else {
            return; // empty tree: nothing to keep visible
        };
        assert!(
            h.ctx.read_response(row_id(Pane::Tree, cursor)).is_some(),
            "{what}: cursor row {cursor} ({:?}) not rendered; offset={:.0} viewport={:.0} followed={:?}",
            v.tree.rows[cursor].name,
            h.frontend.tree.offset,
            h.frontend.tree.viewport,
            h.frontend.tree.followed
        );
    };

    for _ in 0..6 {
        h.frame(vec![]);
    }
    assert_cursor_rendered(&h, "settled");

    // Ctrl+K focuses the search input through the app keymap.
    h.frame(vec![ctrl_key(egui::Key::K)]);
    assert!(h.view().search.focused, "Ctrl+K focuses via the keymap");
    h.frame(vec![key(egui::Key::Escape)]);
    assert!(!h.view().search.focused);

    // Expand 29 dirs in one burst, like one tick draining many listing events.
    for d in 0..29 {
        let name = format!("d{d:02}");
        let index = h
            .view()
            .tree
            .rows
            .iter()
            .position(|r| r.name == name)
            .unwrap();
        h.frontend.app.dispatch(Input::Action(Action::SelectRow {
            pane: Pane::Tree,
            index,
        }));
        h.frontend.app.dispatch(Input::Action(Action::Activate));
        h.frontend.app.tick();
    }
    for i in 0..8 {
        h.frame(vec![]);
        assert_cursor_rendered(&h, &format!("post-expand frame {i}"));
    }

    // Filter to the single hit in the last dir, then reveal it with n.
    h.frame(vec![text("/")]);
    h.frame(vec![text("kick")]);
    for i in 0..4 {
        h.frame(vec![]);
        assert_cursor_rendered(&h, &format!("typed frame {i}"));
    }
    h.frame(vec![key(egui::Key::Enter)]);
    for i in 0..4 {
        h.frame(vec![]);
        assert_cursor_rendered(&h, &format!("results frame {i}"));
    }
    h.frame(vec![text("n")]);
    for i in 0..8 {
        h.frame(vec![]);
        assert_cursor_rendered(&h, &format!("reveal frame {i}"));
    }

    // Clear the term: the user's report. The cursor returns to the hit and the view must
    // follow it, on every frame after the content size changes back.
    h.frame(vec![text("/")]);
    h.frame(vec![key(egui::Key::Escape)]);
    for i in 0..10 {
        h.frame(vec![]);
        assert_cursor_rendered(&h, &format!("clear frame {i}"));
    }
    assert_eq!(
        h.view().tree.rows[h.view().tree.cursor.unwrap()].name,
        "kick.wav",
        "clearing returns the cursor to the revealed hit"
    );

    // A term that hides everything parks the cursor; clearing restores it into view.
    h.frame(vec![text("/")]);
    h.frame(vec![text("zzz")]);
    for _ in 0..4 {
        h.frame(vec![]);
    }
    assert!(h.view().tree.rows.is_empty());
    h.frame(vec![key(egui::Key::Escape)]);
    for i in 0..10 {
        h.frame(vec![]);
        assert_cursor_rendered(&h, &format!("regrow frame {i}"));
    }
    assert_eq!(
        h.view().tree.rows[h.view().tree.cursor.unwrap()].name,
        "kick.wav"
    );
}

// ---------------------------------------------------------------------------
// Toggleable view panes (ADR-0047): the real App inside the real Frontend.
// ---------------------------------------------------------------------------

/// Wraps the real App to record every input the frontend dispatches, like `Recorder`
/// does for `DemoApp`.
struct RecordingApp {
    inner: sb_app::App,
    log: Rc<RefCell<Vec<Input>>>,
}

impl AppHandle for RecordingApp {
    fn dispatch(&mut self, input: Input) {
        self.log.borrow_mut().push(input.clone());
        self.inner.dispatch(input);
    }
    fn tick(&mut self) -> bool {
        self.inner.tick()
    }
    fn view(&self) -> &ViewModel {
        self.inner.view()
    }
    fn should_quit(&self) -> bool {
        self.inner.should_quit()
    }
    fn close(&mut self) {
        self.inner.close();
    }
}

/// A real-App harness with the production theme installed, plus the fake handles tests
/// script (the clock drives tap timing, the analysis scripts facet replies).
fn real_harness(files: &[&str]) -> (Harness, ManualClock, FakeAnalysis, MemStateStore) {
    real_harness_with_size(files, vec2(1200.0, 800.0))
}

/// Like [`real_harness`], over a window of the given size.
fn real_harness_with_size(
    files: &[&str],
    size: Vec2,
) -> (Harness, ManualClock, FakeAnalysis, MemStateStore) {
    real_harness_with_size_and_state(files, size, MemStateStore::new())
}

/// Like [`real_harness_with_size`], over a frontend state store holding the given slices
/// (a returning user's persisted pane sizes).
fn real_harness_with_size_and_state(
    files: &[&str],
    size: Vec2,
    state: MemStateStore,
) -> (Harness, ManualClock, FakeAnalysis, MemStateStore) {
    let (h, clock, analysis, app_state, _) = real_harness_full(files, size, state);
    (h, clock, analysis, app_state)
}

/// Like [`real_harness_with_size_and_state`], also returning the output-devices fake so a
/// test can script target lists (ADR-0052).
fn real_harness_full(
    files: &[&str],
    size: Vec2,
    state: MemStateStore,
) -> (
    Harness,
    ManualClock,
    FakeAnalysis,
    MemStateStore,
    FakeOutputDevices,
) {
    let RealApp {
        app,
        clock,
        analysis,
        state: app_state,
        outputs,
    } = real_app(files);
    let log = Rc::new(RefCell::new(Vec::new()));
    let app = RecordingApp {
        inner: app,
        log: log.clone(),
    };
    let mut h = Harness::run(Box::new(app), log, size, state);
    crate::install(&h.ctx, &crate::Theme::default());
    h.settle();
    (h, clock, analysis, app_state, outputs)
}

/// Plays the first file row through the real App and lets the load settle.
fn play_first_file(h: &mut Harness) {
    let index = h
        .view()
        .tree
        .rows
        .iter()
        .position(|r| r.kind == EntryKind::File)
        .expect("a file row");
    h.frontend.app.dispatch(Input::Action(Action::SelectRow {
        pane: Pane::Tree,
        index,
    }));
    h.frontend.app.dispatch(Input::Action(Action::Activate));
    h.settle();
    assert!(h.view().now_playing.is_some(), "the file loads");
}

#[test]
fn the_player_region_fills_the_window_when_the_docks_are_hidden() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    assert!(
        h.view().tempo.is_some(),
        "the tempo view defaults to visible (ADR-0047)"
    );
    let before = h.rect(Id::unique(WAVEFORM_ID));
    // The freed height is the browser's: the player region starts right below it.
    let freed = h.frontend.player_rect.expect("player region").top();
    // f, c, p are the Global view-toggle bindings; per ADR-0041 the keys live in the
    // app keymap, not here.
    for key in ["f", "c", "p"] {
        h.frame(vec![text(key)]);
    }
    h.settle();
    assert!(
        !h.view().tree_visible && !h.view().shelves_visible && h.view().tempo.is_none(),
        "all three docks hidden"
    );
    let after = h.rect(Id::unique(WAVEFORM_ID));
    assert!(
        after.top() < 50.0 && after.width() > 1000.0,
        "the player region fills the window: {after:?} (was {before:?})"
    );
    assert!(
        after.width() > before.width() + 300.0,
        "the freed tempo column widens the wave: {before:?} -> {after:?}"
    );
    assert!(
        ((before.top() - after.top()) - freed).abs() < 2.0,
        "the freed top region raises the wave by the browser height {freed}: {before:?} -> {after:?}"
    );
}

#[test]
fn the_tempo_column_sits_left_of_the_waveform_only_while_shown() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    let split = h.rect(Id::unique(TEMPO_SPLIT_ID));
    assert!(
        split.center().x < wave.left(),
        "the column is left of the wave: {split:?} vs {wave:?}"
    );
    assert!(rendered_text(&h.frame(vec![])).contains("Autoapply"));

    h.frame(vec![text("p")]);
    h.settle();
    assert!(h.view().tempo.is_none());
    assert!(
        h.ctx.read_response(Id::unique(TEMPO_SPLIT_ID)).is_none(),
        "no split handle while the pane is hidden"
    );
    let reclaimed = h.rect(Id::unique(WAVEFORM_ID));
    assert!(
        reclaimed.left() < wave.left() - 300.0,
        "the wave reclaims the column's width: {wave:?} -> {reclaimed:?}"
    );
    assert!(!rendered_text(&h.frame(vec![])).contains("Autoapply"));
}

#[test]
fn the_file_browser_split_is_absent_while_its_view_is_hidden() {
    let (mut h, _, _, _) = real_harness(&["a.wav", "b.wav"]);
    let wave = h.rect(Id::unique(WAVEFORM_ID));
    assert!(h.ctx.read_response(row_id(Pane::Tree, 0)).is_some());
    assert!(rendered_text(&h.frame(vec![])).contains("root: /lib"));
    // Side by side in the top region: files left, shelves pinned right, same edges.
    let files = h.frontend.files_rect.expect("files split");
    let shelves = h.frontend.shelves_rect.expect("shelves split");
    assert!(
        files.right() <= shelves.left(),
        "files left of shelves: {files:?} {shelves:?}"
    );
    assert_eq!(files.top(), shelves.top(), "same top edge");
    assert_eq!(files.bottom(), shelves.bottom(), "same bottom edge");
    assert!(
        (shelves.width() - SHELVES_WIDTH).abs() < 1.0,
        "shelves pinned at 300pt: {shelves:?}"
    );
    assert!(
        wave.right() > 1200.0 - 120.0,
        "the player region spans the full width below the top region: {wave:?}"
    );

    // Hiding the file browser alone leaves the top region up for the shelves pane, which
    // fills its width; the player region does not grow yet.
    h.frame(vec![text("f")]);
    h.settle();
    assert!(!h.view().tree_visible);
    assert!(
        h.ctx.read_response(row_id(Pane::Tree, 0)).is_none(),
        "no tree rows while the view is hidden"
    );
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        !shown.contains("root: /lib") && !shown.contains("search files"),
        "the files split including the search input is hidden: {shown}"
    );
    assert!(
        shown.contains("SHELVES"),
        "the shelves pane remains: {shown}"
    );
    assert!(h.frontend.files_rect.is_none());
    let lone = h
        .frontend
        .shelves_rect
        .expect("shelves fills the top region");
    assert!(
        lone.left() <= files.left() + 1.0 && lone.width() > files.width() + 200.0,
        "the lone shelves pane fills the region width: {files:?} -> {lone:?}"
    );
    let still = h.rect(Id::unique(WAVEFORM_ID));
    assert!(
        (still.top() - wave.top()).abs() < 1.0,
        "the top region remains for the shelves pane: {wave:?} -> {still:?}"
    );
    // The page size follows the files split's list and stands still while it is hidden.
    h.take_log();
    h.frame(vec![]);
    h.frame(vec![]);
    assert!(
        !actions(&h.take_log())
            .iter()
            .any(|a| matches!(a, Action::SetPageSize(_))),
        "no SetPageSize while the files view is hidden"
    );

    // Hiding the shelves pane too removes the top region; the player fills the window.
    h.frame(vec![text("c")]);
    h.settle();
    assert!(!h.view().shelves_visible);
    assert!(
        h.frontend.shelves_rect.is_none(),
        "no top region while both are hidden"
    );
    let freed = h.rect(Id::unique(WAVEFORM_ID));
    assert!(
        freed.top() < wave.top() - 200.0,
        "the player region grows into the freed space: {wave:?} -> {freed:?}"
    );

    // Re-showing both restores the side-by-side splits.
    h.frame(vec![text("f")]);
    h.frame(vec![text("c")]);
    h.settle();
    assert!(h.view().tree_visible && h.view().shelves_visible);
    assert!(
        h.ctx.read_response(row_id(Pane::Tree, 0)).is_some(),
        "the files split comes back"
    );
    let files = h.frontend.files_rect.expect("files split");
    let shelves = h.frontend.shelves_rect.expect("shelves split");
    assert!(
        files.right() <= shelves.left() && files.top() == shelves.top(),
        "side by side again: {files:?} {shelves:?}"
    );
}

#[test]
fn ctrl_return_applies_the_tapped_rate_while_the_tempo_pane_is_focused_even_mid_hold() {
    let (mut h, clock, analysis, _) = real_harness(&["a.wav"]);
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: 120.0,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(0.9),
        }),
    );
    play_first_file(&mut h);
    assert_eq!(h.view().now_playing.as_ref().unwrap().rate, 1.0);

    // p hides the tempo view, so the next t is Global's show-and-focus binding.
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    assert!(h.view().tempo.is_some() && h.view().focus == Pane::Tempo);
    // Three taps 400 ms apart estimate 150 BPM against the track's 120: rate 1.25,
    // exact in binary and inside the rate fader's ±25% range, so the fader does not
    // override the applied rate on the next frame.
    for _ in 0..3 {
        h.frame(vec![text("t")]);
        clock.advance(Duration::from_millis(400));
    }
    // A hold is running (h down) — exactly when the frontend's Enter handling would
    // swallow the key for the hold lock-in (ADR-0026). The focused pane's contexts are
    // more specific (ADR-0047 amendment): ctrl+Return must reach the app as the apply
    // key, and plain Enter keeps its file-browser role.
    h.frame(vec![loop_key(true)]);
    assert!(
        h.view().now_playing.as_ref().unwrap().hold.is_some(),
        "the hold is running"
    );
    h.take_log();
    h.frame(vec![ctrl_key(egui::Key::Enter)]);
    let log = h.take_log();
    assert!(
        log.contains(&Input::Key(KeyPress::new(Key::Enter, Mods::CTRL))),
        "ctrl+Return reached the app as a key: {log:?}"
    );
    assert!(
        !actions(&log).contains(&Action::LoopHeld),
        "ctrl+Return was not stolen by the hold lock-in: {log:?}"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.25,
        "ctrl+Return applied the matching rate: {log:?}"
    );
    assert!(
        h.view().tempo.is_some(),
        "apply leaves the pane visible (ADR-0047)"
    );
    h.frame(vec![loop_key(false)]);
}

#[test]
fn wave_and_hold_keys_keep_working_while_the_tempo_pane_is_focused() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    play_first_file(&mut h);
    // Focus the tempo pane: p hides it, t shows and focuses it (the Global binding).
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    assert_eq!(h.view().focus, Pane::Tempo);

    // The wave zoom keys are the frontend's own, split from typed text while browsing;
    // the tempo contexts bind only t/e/Enter/Esc, so there is no conflict (ADR-0047).
    h.frame(vec![text("+")]);
    h.settle();
    assert!(
        h.zoom().is_some(),
        "plus zooms the waveform with the pane focused"
    );
    h.frame(vec![text("0")]);
    h.settle();
    assert_eq!(h.zoom(), None, "zero returns to the whole file");

    // The hold key is the frontend's own too.
    h.frame(vec![loop_key(true)]);
    assert!(
        h.view().now_playing.as_ref().unwrap().hold.is_some(),
        "h holds a loop with the pane focused"
    );
    h.frame(vec![loop_key(false)]);
    assert!(
        h.view().now_playing.as_ref().unwrap().hold.is_none(),
        "releasing h lets go"
    );

    // The pane's own keys pass through untouched: e switches the source.
    h.frame(vec![text("e")]);
    assert_eq!(
        h.view().tempo.as_ref().unwrap().source,
        TempoSource::Ext,
        "e reaches the app as the mode key"
    );
}

#[test]
fn the_tree_cursor_row_stays_rendered_across_view_toggles() {
    let files: Vec<String> = (0..40).map(|i| format!("f{i:02}.wav")).collect();
    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let (mut h, _, _, _) = real_harness(&refs);
    for _ in 0..25 {
        h.frame(vec![key(egui::Key::ArrowDown)]);
    }
    h.settle();
    let cursor = h.view().tree.cursor.unwrap();
    assert!(cursor > 10, "{cursor}");
    assert!(
        h.ctx.read_response(row_id(Pane::Tree, cursor)).is_some(),
        "the cursor row is rendered before hiding"
    );

    // Hide and re-show the file browser: the scroll position and the followed cursor
    // survive, in the style of cursor_row_stays_rendered_when_content_size_changes.
    h.frame(vec![text("f")]);
    h.settle();
    assert!(!h.view().tree_visible);
    h.frame(vec![text("f")]);
    h.settle();
    assert!(h.view().tree_visible);
    assert!(
        h.ctx.read_response(row_id(Pane::Tree, cursor)).is_some(),
        "the cursor row is rendered again after the toggle (offset={:.0} viewport={:.0})",
        h.frontend.tree.offset,
        h.frontend.tree.viewport
    );
}

#[test]
fn an_old_layout_table_loads_with_the_player_height_ignored() {
    // A state file saved before ADR-0047 carried the player height but neither a files
    // height nor a player height; the slice must still load (a payload error must not
    // quarantine the file) with the old value ignored and nothing to migrate, so the
    // first-run default applies: the player starts at its default and the browser fills
    // the rest.
    let state = MemStateStore::new().with(
        StateKey::Layout,
        toml::from_str::<toml::Value>("waveform_pane_height = 300.0\nminimap_height = 64.0\n")
            .unwrap(),
    );
    let h = Harness::with_state(state);
    assert_eq!(h.layout().minimap_height, 64.0, "the other keys survive");
    assert!(
        (h.frontend.player_rect.expect("player region").height() - Layout::PLAYER_DEFAULT_HEIGHT)
            .abs()
            < 2.0,
        "with nothing to migrate the first-run default applies: {:?}",
        h.frontend.player_rect
    );
    assert_eq!(
        h.layout().tempo_width,
        Layout::default().tempo_width,
        "the new field starts from its default"
    );
    assert_eq!(
        h.layout().waveform_pane_height,
        None,
        "the old value is dropped"
    );
}

#[test]
fn a_legacy_files_height_migrates_to_a_player_height() {
    // A table saved by the browser-persisted model — even alongside the ignored
    // pre-ADR-0047 key — migrates on the first frame: the player gets what the browser
    // left, so the user's browser size survives the model change. The legacy key is then
    // dropped from the next save.
    let state = MemStateStore::new().with(
        StateKey::Layout,
        toml::from_str::<toml::Value>(
            "waveform_pane_height = 300.0\nminimap_height = 64.0\nfiles_height = 200.0\n",
        )
        .unwrap(),
    );
    let h = Harness::with_state(state);
    let rect = h.frontend.player_rect.expect("player region");
    assert!(
        (rect.top() - 200.0).abs() < 2.0,
        "the browser keeps its legacy size: {:?}",
        rect
    );
    let migrated = h.layout().player_height.expect("migrated");
    assert!(
        (migrated - rect.height()).abs() < 2.0,
        "the player height is what the browser left: {migrated} vs {:?}",
        rect
    );
    assert_eq!(h.layout().files_height, None, "the legacy key is dropped");
    assert_eq!(h.layout().minimap_height, 64.0, "the other keys survive");
    let saved = h.state.stored(&StateKey::Layout).expect("saved");
    assert!(
        saved.get("player_height").is_some(),
        "the migration is persisted"
    );
    assert!(
        saved.get("files_height").is_none(),
        "the next save drops the legacy key"
    );
}

#[test]
fn dragging_the_tempo_split_stores_the_column_width() {
    let mut h = TempoPaneApp::harness(TempoSource::Tap, false, None, None);
    let before = h.layout().tempo_width;
    let wave_before = h.rect(Id::unique(WAVEFORM_ID));
    let edge = h.rect(Id::unique(TEMPO_SPLIT_ID)).center();
    h.move_to(edge);
    h.press(edge);
    h.move_to(edge + vec2(60.0, 0.0));
    h.move_to(edge + vec2(120.0, 0.0));
    h.release();
    h.settle();
    let after = h.layout().tempo_width;
    assert!((after - before - 120.0).abs() < 2.0, "{before} -> {after}");
    let wave_after = h.rect(Id::unique(WAVEFORM_ID));
    assert!(
        wave_after.left() > wave_before.left() + 100.0,
        "the transport yields the width: {wave_before:?} -> {wave_after:?}"
    );
    let saved: Layout = h
        .state
        .stored(&StateKey::Layout)
        .expect("the drag saves the layout slice")
        .try_into()
        .unwrap();
    assert_eq!(
        saved.tempo_width, after,
        "the stored slice is the cell's value"
    );
}

#[test]
fn the_status_bar_view_pills_toggle_and_persist_the_views() {
    let (mut h, _, _, state) = real_harness(&["a.wav"]);
    let theme = crate::Theme::default();
    let fill = |name: ColorName, alpha: f32| theme.color(name).linear_multiply(alpha);
    let lit = fill(ColorName::Green, BUTTON_FILL_ON);
    let dim = fill(ColorName::Subtext0, BUTTON_FILL_OFF);

    // All views default to visible (ADR-0047): the pills are present, lit, and their ids
    // stable across frames.
    for name in ["files", "shelves", "tempo"] {
        let rect = h.rect(status_button_id(name));
        h.frame(vec![]);
        assert_eq!(
            h.rect(status_button_id(name)),
            rect,
            "{name} pill id is stable across frames"
        );
        let output = h.frame(vec![]);
        let text = text_rects(&output, name);
        assert_eq!(text.len(), 1, "{name} pill drawn once: {text:?}");
        assert!(
            rects_with_fill(&output, lit)
                .iter()
                .any(|pill| pill.rect.contains_rect(text[0])),
            "{name} pill is lit while the view is shown"
        );
    }

    // Clicking the files pill hides the view, dims the pill, and persists the views slice.
    h.click(h.rect(status_button_id("files")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(
        !h.view().tree_visible,
        "the click toggled the view in the app"
    );
    let output = h.frame(vec![]);
    let text = text_rects(&output, "files");
    assert_eq!(text.len(), 1, "files pill still drawn once: {text:?}");
    assert!(
        rects_with_fill(&output, dim)
            .iter()
            .any(|pill| pill.rect.contains_rect(text[0])),
        "files pill is dimmed while the view is hidden"
    );
    let views: ViewsState = state
        .stored(&StateKey::Views)
        .expect("the app persisted the views slice")
        .try_into()
        .unwrap();
    assert!(
        !views.tree && views.shelves && views.tempo,
        "the files toggle persisted: {views:?}"
    );

    // The tempo pill toggles its own view the same way.
    h.click(h.rect(status_button_id("tempo")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(h.view().tempo.is_none(), "the click hid the tempo view");
    let views: ViewsState = state
        .stored(&StateKey::Views)
        .expect("the app persisted the views slice")
        .try_into()
        .unwrap();
    assert!(!views.tempo, "the tempo toggle persisted: {views:?}");

    // Clicking again re-shows the view and lights the pill.
    h.click(h.rect(status_button_id("tempo")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(
        h.view().tempo.is_some(),
        "the click re-showed the tempo view"
    );
    let output = h.frame(vec![]);
    let text = text_rects(&output, "tempo");
    assert!(
        rects_with_fill(&output, lit)
            .iter()
            .any(|pill| pill.rect.contains_rect(text[0])),
        "tempo pill is lit again"
    );
}

// ---------------------------------------------------------------------------
// The output target selector (ADR-0052): the status-bar pill, the flat target
// popup, row selection and click-away dismissal, driven through the real App.
// ---------------------------------------------------------------------------

#[test]
fn the_output_pill_opens_the_popup_and_a_row_click_selects_the_target() {
    use sb_core::fakes::OutputDevicesCall;

    let (mut h, _, _, _, outputs) =
        real_harness_full(&["a.wav"], vec2(1200.0, 800.0), MemStateStore::new());
    outputs.set_targets(vec![
        OutputTarget {
            id: "yeti".into(),
            device: "Yeti Nano".into(),
            channels: None,
        },
        OutputTarget {
            id: "ep34".into(),
            device: "EP-136".into(),
            channels: Some((3, 4)),
        },
    ]);

    // The pill shows the default routing and no popup is open.
    assert_eq!(h.view().output.current, "Default");
    assert!(!h.view().output.popup);

    // Clicking the pill opens the popup and re-enumerates the targets.
    h.click(h.rect(status_button_id("output")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(h.view().output.popup, "the pill click opened the popup");
    let labels: Vec<&str> = h
        .view()
        .output
        .targets
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(labels, ["Default", "Yeti Nano", "EP-136 ch 3/4"]);

    // The popup paints every row above the status bar.
    let output = h.frame(vec![]);
    for label in ["Default", "Yeti Nano", "EP-136 ch 3/4"] {
        assert_eq!(text_rects(&output, label).len(), 1, "{label} drawn once");
    }

    // Clicking a row selects it: the app forwards the id and closes the popup.
    let row = text_rects(&output, "EP-136 ch 3/4")[0];
    h.click(row.center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(!h.view().output.popup, "selecting closed the popup");
    assert_eq!(h.view().output.current, "EP-136 ch 3/4");
    assert!(
        outputs
            .calls()
            .contains(&OutputDevicesCall::Select(Some("ep34".into()))),
        "the port got the selection"
    );
}

#[test]
fn a_click_away_from_the_output_popup_closes_it_without_selecting() {
    use sb_core::fakes::OutputDevicesCall;

    let (mut h, _, _, _, outputs) =
        real_harness_full(&["a.wav"], vec2(1200.0, 800.0), MemStateStore::new());
    outputs.set_targets(vec![OutputTarget {
        id: "yeti".into(),
        device: "Yeti Nano".into(),
        channels: None,
    }]);
    h.click(h.rect(status_button_id("output")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(h.view().output.popup);

    // A click far from the popup and the pill closes it; nothing is selected.
    h.click(pos2(600.0, 300.0));
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert!(!h.view().output.popup, "the click away closed the popup");
    assert_eq!(h.view().output.current, "Default");
    assert!(
        !outputs
            .calls()
            .iter()
            .any(|c| matches!(c, OutputDevicesCall::Select(_))),
        "no selection was forwarded"
    );
}

#[test]
fn the_output_popup_is_keyboard_drivable_through_the_real_frontend() {
    use sb_core::fakes::OutputDevicesCall;

    let (mut h, _, _, _, outputs) =
        real_harness_full(&["a.wav"], vec2(1200.0, 800.0), MemStateStore::new());
    outputs.set_targets(vec![
        OutputTarget {
            id: "yeti".into(),
            device: "Yeti Nano".into(),
            channels: None,
        },
        OutputTarget {
            id: "ep34".into(),
            device: "EP-136".into(),
            channels: Some((3, 4)),
        },
    ]);

    // Open via the pill: the current row (Default) is highlighted and painted inverted.
    h.click(h.rect(status_button_id("output")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    assert_eq!(h.view().output.selected, Some(0));
    let accent = h.ctx.global_style().visuals.selection.bg_fill;
    let output = h.frame(vec![]);
    let default_row = text_rects(&output, "Default")[0];
    assert!(
        rects_with_fill(&output, accent)
            .iter()
            .any(|r| r.rect.contains_rect(default_row)),
        "the highlighted row is painted inverted"
    );

    // Arrow keys move the highlight; Enter selects the highlighted target.
    h.frame(vec![key(egui::Key::ArrowDown)]);
    h.frame(vec![key(egui::Key::ArrowDown)]);
    assert_eq!(
        h.view().output.selected,
        Some(2),
        "two downs reach the EP-136 row"
    );
    h.frame(vec![key(egui::Key::Enter)]);
    h.settle();
    assert!(!h.view().output.popup, "enter selected and closed");
    assert_eq!(h.view().output.current, "EP-136 ch 3/4");
    assert!(
        outputs
            .calls()
            .contains(&OutputDevicesCall::Select(Some("ep34".into()))),
        "the port got the selection"
    );
}

// ---------------------------------------------------------------------------
// Tempo pane height layout: the pane fills the column, the legend pins to the
// bottom and wraps between pairs, and short columns scroll (user-directed
// follow-up to ADR-0047).
// ---------------------------------------------------------------------------

#[test]
fn tap_mode_fills_the_column_with_the_graphs_down_to_the_bottom() {
    let (mut h, _, analysis, _) = real_harness(&["a.wav"]);
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: 120.0,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(0.9),
        }),
    );
    play_first_file(&mut h);
    h.frame(vec![]);
    let column = h.frontend.tempo_rect.expect("tempo column");

    // Tap renders the same two graphs as Ext: the flexible middle extends to the
    // column bottom, so the plot — the last section — ends at the column bottom
    // (minus the pane frame's padding), with no dead gap below it.
    let wave = h.rect(tap_wave_id());
    let plot = h.rect(tap_plot_id());
    assert!(
        column.contains_rect(wave.expand(1.0)),
        "the trigger graph is inside the column: {wave:?} vs {column:?}"
    );
    assert!(
        wave.bottom() < plot.top(),
        "the capture graph sits above the plot: {wave:?} vs {plot:?}"
    );
    assert!(
        plot.bottom() > column.bottom() - 16.0 && plot.bottom() <= column.bottom() + 1.0,
        "the plot reaches the column bottom: {plot:?} vs {column:?}"
    );
    // Content starts at the column top: the source selector is the first section.
    let selector = h.rect(tempo_source_button_id(TempoSource::Tap));
    assert!(
        selector.top() < column.top() + 16.0,
        "content starts at the column top: {selector:?} vs {column:?}"
    );
}

#[test]
fn both_sources_graphs_grow_with_the_column_height() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        let (wave_id, plot_id) = match source {
            TempoSource::Tap => (tap_wave_id(), tap_plot_id()),
            TempoSource::Ext => (live_wave_id(), live_plot_id()),
        };
        // The player keeps its stored size across window resizes (ADR-0047 amendment),
        // so the two harnesses fixture different stored player heights to get different
        // column heights.
        let (mut h, _, _, _) = real_harness_with_size_and_state(
            &["a.wav"],
            vec2(1200.0, 800.0),
            store_with(
                Layout {
                    player_height: Some(500.0),
                    ..Layout::default()
                },
                Waveform::default(),
            ),
        );
        play_first_file(&mut h);
        // Focus the tempo pane and pick the source: p hides the view, t shows and
        // focuses it, e toggles the source (Tap is the default).
        h.frame(vec![text("p")]);
        h.frame(vec![text("t")]);
        if source == TempoSource::Ext {
            h.frame(vec![text("e")]);
        }
        assert_eq!(h.view().tempo.as_ref().unwrap().source, source);
        h.settle();
        h.frame(vec![]);
        let column = h.frontend.tempo_rect.expect("tempo column");
        let wave_short = h.rect(wave_id);
        let plot_short = h.rect(plot_id);
        // The flexible middle extends to the column bottom: the plot — the last
        // section — ends at the column bottom minus the pane frame's padding.
        assert!(
            plot_short.bottom() > column.bottom() - 16.0
                && plot_short.bottom() <= column.bottom() + 1.0,
            "{source:?} plot reaches the column bottom: {plot_short:?} vs {column:?}"
        );

        // A taller window gives a taller column, and the graphs grow with it.
        let (mut tall, _, _, _) = real_harness_with_size_and_state(
            &["a.wav"],
            vec2(1200.0, 1000.0),
            store_with(
                Layout {
                    player_height: Some(800.0),
                    ..Layout::default()
                },
                Waveform::default(),
            ),
        );
        play_first_file(&mut tall);
        tall.frame(vec![text("p")]);
        tall.frame(vec![text("t")]);
        if source == TempoSource::Ext {
            tall.frame(vec![text("e")]);
        }
        tall.settle();
        let wave_tall = tall.rect(wave_id);
        let plot_tall = tall.rect(plot_id);
        let tall_column = tall.frontend.tempo_rect.expect("tempo column");
        assert!(
            plot_tall.bottom() > tall_column.bottom() - 16.0
                && plot_tall.bottom() <= tall_column.bottom() + 1.0,
            "{source:?} plot reaches the tall column's bottom: {plot_tall:?} vs {tall_column:?}"
        );
        assert!(
            wave_tall.height() > wave_short.height() + 20.0,
            "{source:?} capture graph grows with the column: {wave_short:?} -> {wave_tall:?}"
        );
        assert!(
            plot_tall.height() > plot_short.height() + 20.0,
            "{source:?} BPM plot grows with the column: {plot_short:?} -> {plot_tall:?}"
        );
    }
}

#[test]
fn a_short_column_scrolls_so_the_last_section_stays_reachable() {
    // Both sources end with the BPM plot, so a short column puts it below the fold.
    let (mut h, _, _, _) = real_harness_with_size(&["a.wav"], vec2(1200.0, 240.0));
    let column = h.frontend.tempo_rect.expect("tempo column");
    h.frame(vec![]);
    // The default source is Tap; its estimate plot is the last section.
    let plot = h.rect(tap_plot_id());
    assert!(
        !column.contains_rect(plot),
        "the plot starts below the fold in a short column: {plot:?} vs {column:?}"
    );
    // Scrolling the column down reveals the plot fully inside the column.
    let at = column.center();
    for _ in 0..40 {
        h.wheel(at, MouseWheelUnit::Point, vec2(0.0, -7.0));
    }
    let plot = h.rect(tap_plot_id());
    assert!(
        column.contains_rect(plot.expand(1.0)),
        "the plot is reachable by scrolling: {plot:?} vs {column:?}"
    );
}

// ---------------------------------------------------------------------------
// Tempo pane polish (user-directed follow-up to ADR-0047): the halved BPM pill,
// the centered mode selector, no mode heading, and no content clipped at the
// column edges.
// ---------------------------------------------------------------------------

/// The pill body rect around the tempo pane's BPM text, and the text shape's font
/// size and galley height — everything the pill's metrics derive from.
fn bpm_pill_metrics(output: &FullOutput, wanted: &str) -> (Rect, FontId, f32) {
    fn collect(shape: &Shape, wanted: &str, out: &mut Vec<(Rect, FontId, f32)>) {
        match shape {
            Shape::Text(t) if t.galley.text() == wanted => {
                let font_id = t.galley.job.sections[0].format.font_id.clone();
                out.push((t.visual_bounding_rect(), font_id, t.galley.rect.height()));
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, wanted, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, wanted, &mut out);
    }
    assert_eq!(out.len(), 1, "text drawn exactly once: {out:?}");
    out.pop().unwrap()
}

/// The pill body height the font metrics imply for a galley of `galley_h` at
/// `font_size`: the galley height plus the vertical padding scaled from the pill
/// font size, as [`tap_bpm_pill`] computes it.
fn pill_body_height(galley_h: f32, font_size: f32) -> f32 {
    let pad = font_size / crate::theme::DEFAULT_PILL_FONT_SIZE;
    galley_h + 2.0 * PILL_PAD_Y * pad
}

#[test]
fn the_bpm_pill_is_half_its_former_height_and_centered() {
    let mut h = TempoPaneApp::harness(
        TempoSource::Ext,
        false,
        Some(live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)])),
        None,
    );
    h.settle();
    let output = h.frame(vec![]);
    let column = h.frontend.tempo_rect.expect("tempo column");
    let (text, font_id, galley_h) = bpm_pill_metrics(&output, "128.4 BPM");
    let pill = rects_with_fill(&output, translucent_pill_fill(0))
        .into_iter()
        .find(|shape| shape.rect.contains_rect(text))
        .expect("the BPM pill body around its text");

    // The measured body matches the font metrics at the rendered size, and the
    // metrics at double that size (the old 4x scale against today's 2x) are twice
    // as tall — so the pill is half its former height, from metrics, not magic
    // numbers.
    let measured = pill.rect.height();
    let now = pill_body_height(galley_h, font_id.size);
    let painter = h.ctx.debug_painter();
    let doubled = painter.layout_no_wrap(
        "128.4 BPM".to_owned(),
        FontId::new(font_id.size * 2.0, font_id.family),
        Color32::WHITE,
    );
    let before = pill_body_height(doubled.rect.height(), font_id.size * 2.0);
    assert!(
        (measured - now).abs() < 1.5,
        "pill height matches its font metrics: {measured} vs {now}"
    );
    assert!(
        (now / before - 0.5).abs() < 0.05,
        "the metrics halve with the font scale: {now} vs {before}"
    );
    assert!(
        (measured / before - 0.5).abs() < 0.08,
        "the pill is about half its former height: {measured} vs {before}"
    );
    // The 2x scale itself is pinned against the body text, measured from a rendered
    // body label — so reverting the scale constant fails here, not just in ratio.
    // The selector's pill labels are body text and outlived the legend.
    let (_, body_font, _) = bpm_pill_metrics(&output, "Autoapply");
    let expected = 2.0 * body_font.size.max(crate::theme::DEFAULT_PILL_FONT_SIZE);
    assert!(
        (font_id.size - expected).abs() < 0.01,
        "the pill font is the 2x scale against the body text: {} vs {expected}",
        font_id.size
    );
    // Centered horizontally in the column (the shared centered layout already did
    // this; the selector rework must not disturb it).
    assert!(
        (pill.rect.center().x - column.center().x).abs() < 2.0,
        "the pill is centered in the column: {:?} vs {column:?}",
        pill.rect
    );
}

#[test]
fn the_source_selector_rows_are_centered_in_the_column() {
    let pills = [
        tempo_source_button_id(TempoSource::Tap),
        tempo_source_button_id(TempoSource::Ext),
        tempo_auto_apply_button_id(),
    ];
    let mut h = TempoPaneApp::harness(TempoSource::Tap, false, None, None);
    h.settle();
    let column = h.frontend.tempo_rect.expect("tempo column");
    let rects: Vec<Rect> = pills.iter().map(|id| h.rect(*id)).collect();
    // One row at the default width, centered: equal gaps on both sides.
    assert!(
        rects
            .iter()
            .all(|r| (r.center().y - rects[0].center().y).abs() < 2.0),
        "one selector row at the default width: {rects:?}"
    );
    let left = rects.iter().map(|r| r.left()).fold(f32::INFINITY, f32::min);
    let right = rects
        .iter()
        .map(|r| r.right())
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        ((left + right) / 2.0 - column.center().x).abs() < 2.0,
        "the selector row is centered: left {left} right {right} vs {column:?}"
    );

    // Narrow the column until the selector wraps; every wrapped row stays centered.
    // The default key labels are short enough that the three pills fit even the
    // narrowest column, so this phase uses long labels to force the wrap.
    let pane = TempoPane {
        source: TempoSource::Tap,
        auto_apply: false,
        taps: 2,
        tapped_bpm: Some(120.0),
        live: None,
        tap_marks: Vec::new(),
        tap_estimates: Vec::new(),
        track_bpm: Some(120.0),
        rate: Some(1.0),
        notice: None,
        tap: "Ctrl+Shift+Alt+t".to_owned(),
        mode: "Ctrl+Shift+Alt+e".to_owned(),
        flag: "Ctrl+a".to_owned(),
        apply: "Ctrl+Enter".to_owned(),
        cancel: "Esc".to_owned(),
    };
    let mut h = TempoPaneApp::harness_with_pane(pane);
    h.settle();
    let handle = h.rect(Id::unique(TEMPO_SPLIT_ID)).center();
    h.move_to(handle);
    h.press(handle);
    h.move_to(handle - vec2(140.0, 0.0));
    h.release();
    h.settle();
    let column = h.frontend.tempo_rect.expect("tempo column");
    let rects: Vec<Rect> = pills.iter().map(|id| h.rect(*id)).collect();
    let mut rows: Vec<Vec<Rect>> = Vec::new();
    for rect in rects {
        match rows
            .iter_mut()
            .find(|row| (row[0].center().y - rect.center().y).abs() < 2.0)
        {
            Some(row) => row.push(rect),
            None => rows.push(vec![rect]),
        }
    }
    assert!(
        rows.len() >= 2,
        "the selector wrapped in the narrow column: {rows:?}"
    );
    for row in &rows {
        let left = row.iter().map(|r| r.left()).fold(f32::INFINITY, f32::min);
        let right = row
            .iter()
            .map(|r| r.right())
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            ((left + right) / 2.0 - column.center().x).abs() < 2.0,
            "each wrapped row is centered: {row:?} vs {column:?}"
        );
    }
}

#[test]
fn the_pane_shows_no_mode_heading() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let live = (source == TempoSource::Ext)
                .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
            let mut h = TempoPaneApp::harness(source, auto_apply, live, None);
            h.settle();
            let output = h.frame(vec![]);
            let shown = rendered_text(&output);
            assert!(
                shown.contains("Autoapply"),
                "the pane is shown in {source:?}/auto_apply={auto_apply}: {shown}"
            );
            for heading in ["Tap tempo", "Live tempo", "Live-apply tempo"] {
                assert!(
                    !shown.contains(heading),
                    "no {heading:?} heading in {source:?}/auto_apply={auto_apply}: {shown}"
                );
            }
        }
    }
}

#[test]
fn no_tempo_pane_text_is_clipped_at_the_column_edges() {
    for ppp in [1.0, 1.25, 1.5] {
        for source in [TempoSource::Tap, TempoSource::Ext] {
            for auto_apply in [false, true] {
                for narrow in [false, true] {
                    let live = (source == TempoSource::Ext)
                        .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
                    let mut h = TempoPaneApp::harness(source, auto_apply, live, None);
                    h.set_native_ppp(ppp);
                    if narrow {
                        // A tall window keeps the pane in fill mode at the narrow width.
                        h.size = vec2(1200.0, 1000.0);
                        h.settle();
                        let handle = h.rect(Id::unique(TEMPO_SPLIT_ID)).center();
                        h.move_to(handle);
                        h.press(handle);
                        h.move_to(handle - vec2(140.0, 0.0));
                        h.release();
                    }
                    h.settle();
                    let output = h.frame(vec![]);
                    let column = h.frontend.tempo_rect.expect("tempo column");
                    // Fill mode: the last section is visible without scrolling, so no
                    // tempo text may be clipped away (a short column legitimately clips
                    // below the fold, which is reachable by scrolling).
                    let fill_mode = match source {
                        TempoSource::Tap => column.contains_rect(h.rect(tap_plot_id())),
                        TempoSource::Ext => column.contains_rect(h.rect(live_plot_id())),
                    };
                    assert!(
                        fill_mode,
                        "fill mode at ppp {ppp} {source:?}/auto_apply={auto_apply} narrow={narrow}: the last section must be visible"
                    );
                    fn walk(shape: &Shape, clip: Rect, column: Rect, bad: &mut Vec<String>) {
                        match shape {
                            Shape::Text(t) => {
                                let rect = t.visual_bounding_rect();
                                if column.intersects(rect) && !clip.contains_rect(rect) {
                                    bad.push(format!(
                                        "{:?}: rect {rect:?} clip {clip:?}",
                                        t.galley.text()
                                    ));
                                }
                            }
                            Shape::Vec(shapes) => {
                                for shape in shapes {
                                    walk(shape, clip, column, bad);
                                }
                            }
                            _ => {}
                        }
                    }
                    let mut bad = Vec::new();
                    for clipped in &output.shapes {
                        walk(&clipped.shape, clipped.clip_rect, column, &mut bad);
                    }
                    assert!(
                        bad.is_empty(),
                        "clipped tempo text at ppp {ppp} {source:?}/auto_apply={auto_apply} narrow={narrow}: {bad:?}"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tempo pane without the hotkey legend (user-directed follow-up): the source
// selector's pills carry the shortcut explanations as tooltips instead.
// ---------------------------------------------------------------------------

#[test]
fn the_source_selector_pills_explain_their_shortcuts_on_hover() {
    // Custom key labels prove the tooltip text follows the pane's dynamic labels
    // rather than hardcoded keys.
    let pane = |source: TempoSource| TempoPane {
        source,
        auto_apply: false,
        taps: 2,
        tapped_bpm: Some(120.0),
        live: (source == TempoSource::Ext)
            .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)])),
        tap_marks: Vec::new(),
        tap_estimates: Vec::new(),
        track_bpm: Some(120.0),
        rate: Some(1.0),
        notice: None,
        tap: "x".to_owned(),
        mode: "m".to_owned(),
        flag: "Ctrl+b".to_owned(),
        apply: "F2".to_owned(),
        cancel: "Backspace".to_owned(),
    };
    for source in [TempoSource::Tap, TempoSource::Ext] {
        let pane = pane(source);
        let expected = tempo_source_tooltip(&pane, source);
        assert!(
            expected.contains('x') && expected.contains('m'),
            "the tooltip carries the dynamic key labels: {expected:?}"
        );
        let mut h = TempoPaneApp::harness_with_pane(pane);
        h.settle();
        // No tooltip before hovering.
        let output = h.frame(vec![]);
        assert!(
            text_rects(&output, &expected).is_empty(),
            "no tooltip before hover in {source:?} mode"
        );
        // Hover the pill and let egui's tooltip delay elapse (0.5 s of still
        // pointer at 0.05 s per frame).
        let rect = h.rect(tempo_source_button_id(source));
        h.move_to(rect.center());
        let mut shown = None;
        for _ in 0..40 {
            let output = h.frame(vec![]);
            let rects = text_rects(&output, &expected);
            if !rects.is_empty() {
                shown = Some(rects);
                break;
            }
        }
        let shown =
            shown.unwrap_or_else(|| panic!("no tooltip on hover in {source:?} mode: {expected:?}"));
        assert!(
            shown.iter().all(|r| r.width() > 0.0 && r.height() > 0.0),
            "the tooltip is painted in {source:?} mode: {shown:?}"
        );
    }

    // The Apply button carries the apply tooltip with the dynamic apply label, and its
    // id is stable across frames.
    let apply_pane = pane(TempoSource::Tap);
    let expected = tempo_apply_tooltip(&apply_pane);
    assert!(
        expected.contains("F2"),
        "the apply tooltip carries the dynamic apply label: {expected:?}"
    );
    let mut h = TempoPaneApp::harness_with_pane(apply_pane);
    h.settle();
    let rect = h.rect(tempo_apply_button_id());
    h.frame(vec![]);
    assert_eq!(
        h.rect(tempo_apply_button_id()),
        rect,
        "the apply button keeps its id and rect across frames"
    );
    h.move_to(rect.center());
    let mut shown = None;
    for _ in 0..40 {
        let output = h.frame(vec![]);
        let rects = text_rects(&output, &expected);
        if !rects.is_empty() {
            shown = Some(rects);
            break;
        }
    }
    assert!(
        shown.is_some(),
        "no tooltip on hover over the Apply button: {expected:?}"
    );

    // The Autoapply pill carries the flag tooltip with the dynamic flag label.
    let pane = pane(TempoSource::Tap);
    let expected = tempo_auto_apply_tooltip(&pane);
    assert!(
        expected.contains("Ctrl+b") && expected.contains("Backspace"),
        "the flag tooltip carries the dynamic key labels: {expected:?}"
    );
    let mut h = TempoPaneApp::harness_with_pane(pane);
    h.settle();
    let rect = h.rect(tempo_auto_apply_button_id());
    h.move_to(rect.center());
    let mut shown = None;
    for _ in 0..40 {
        let output = h.frame(vec![]);
        let rects = text_rects(&output, &expected);
        if !rects.is_empty() {
            shown = Some(rects);
            break;
        }
    }
    assert!(
        shown.is_some(),
        "no tooltip on hover over the Autoapply pill: {expected:?}"
    );

    // The wording itself, pinned against the default key labels.
    let h = TempoPaneApp::harness(TempoSource::Tap, false, None, None);
    let pane = h.view().tempo.clone().expect("tempo pane");
    assert_eq!(
        tempo_source_tooltip(&pane, TempoSource::Tap),
        "Tap the beat with t. Ctrl+Enter applies the matching rate, Esc cancels."
    );
    assert_eq!(
        tempo_source_tooltip(&pane, TempoSource::Ext),
        "Detect the beat on the external input. e switches from Tap mode; t returns to Tap mode."
    );
    assert_eq!(
        tempo_auto_apply_tooltip(&pane),
        "Auto-apply: while on, the rate follows the tapped or detected beat continuously. Toggle with Ctrl+a; Esc stops tracking, keeping the current rate."
    );
    assert_eq!(
        tempo_apply_tooltip(&pane),
        "Apply the matching rate (Ctrl+Enter)"
    );
}

#[test]
fn the_selector_shows_tap_ext_autoapply_and_no_live_text() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let live = (source == TempoSource::Ext)
                .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
            let mut h = TempoPaneApp::harness(source, auto_apply, live, None);
            h.settle();
            let output = h.frame(vec![]);
            let column = h.frontend.tempo_rect.expect("tempo column");
            // Every visible text inside the column...
            fn walk(shape: &Shape, clip: Rect, column: Rect, out: &mut Vec<String>) {
                match shape {
                    Shape::Text(t) => {
                        let rect = t.visual_bounding_rect();
                        if column.intersects(rect) && clip.contains_rect(rect) {
                            out.push(t.galley.text().to_owned());
                        }
                    }
                    Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, column, out)),
                    _ => {}
                }
            }
            let mut texts = Vec::new();
            for clipped in &output.shapes {
                walk(&clipped.shape, clipped.clip_rect, column, &mut texts);
            }
            let state = format!("{source:?}/auto_apply={auto_apply}");
            // ...the selector's three labels are all there...
            for label in ["Tap", "EXT", "Autoapply"] {
                assert!(
                    texts.iter().any(|t| t == label),
                    "{label:?} pill missing in {state}: {texts:?}"
                );
            }
            // ...and no Live-source text remains anywhere in the pane.
            assert!(
                !texts.iter().any(|t| t.contains("Live")),
                "no Live text in {state}: {texts:?}"
            );
            // The removed legend's hint texts stay gone too.
            for hint in [
                "tap",
                "live",
                "apply",
                "cancel",
                "tap mode",
                "auto-apply",
                "detect only",
                "keep",
                "revert",
            ] {
                assert!(
                    !texts.iter().any(|t| t == hint),
                    "no legend hint {hint:?} in {state}: {texts:?}"
                );
            }
        }
    }
}

#[test]
fn the_auto_apply_pill_is_lit_exactly_when_the_flag_is_on() {
    let theme = crate::Theme::default();
    let on_fill = theme
        .color(ColorName::Green)
        .linear_multiply(BUTTON_FILL_ON);
    let off_fill = theme
        .color(ColorName::Subtext0)
        .linear_multiply(BUTTON_FILL_OFF);
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let live = (source == TempoSource::Ext)
                .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)]));
            let mut h = TempoPaneApp::harness(source, auto_apply, live, None);
            h.settle();
            let output = h.frame(vec![]);
            let center = h.rect(tempo_auto_apply_button_id()).center();
            let expected = if auto_apply { on_fill } else { off_fill };
            let other = if auto_apply { off_fill } else { on_fill };
            assert!(
                rects_with_fill(&output, expected)
                    .iter()
                    .any(|r| r.rect.contains(center)),
                "the Autoapply pill is {} in {source:?}/auto_apply={auto_apply}",
                if auto_apply { "lit" } else { "dimmed" }
            );
            assert!(
                !rects_with_fill(&output, other)
                    .iter()
                    .any(|r| r.rect.contains(center)),
                "the Autoapply pill is not {} in {source:?}/auto_apply={auto_apply}",
                if auto_apply { "dimmed" } else { "lit" }
            );
        }
    }
}

#[test]
fn clicking_the_auto_apply_pill_toggles_the_flag_in_the_real_app() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    h.settle();
    assert!(
        h.view().tempo.is_some(),
        "the tempo pane is visible by default"
    );
    assert!(
        !h.view().tempo.as_ref().unwrap().auto_apply,
        "the flag starts off"
    );
    let at = h.rect(tempo_auto_apply_button_id()).center();
    h.click(at);
    h.settle();
    assert!(
        h.view().tempo.as_ref().unwrap().auto_apply,
        "clicking the Autoapply pill turns the flag on in the real App"
    );
    let at = h.rect(tempo_auto_apply_button_id()).center();
    h.click(at);
    h.settle();
    assert!(
        !h.view().tempo.as_ref().unwrap().auto_apply,
        "clicking it again turns the flag off"
    );
}

// ---------------------------------------------------------------------------
// Tap-mode graphs and the factor-only rate preview (ADR-0047 amendment):
// the trigger markers, the shared BPM plot, and the smaller factor preview.
// ---------------------------------------------------------------------------

/// A Tap-source pane with the given trigger marks (ages, oldest first) and estimate
/// points ((age, BPM), oldest first) for the graph tests.
fn tap_graph_pane(marks: &[f32], estimates: &[(f32, f32)]) -> TempoPane {
    TempoPane {
        source: TempoSource::Tap,
        auto_apply: false,
        taps: marks.len(),
        tapped_bpm: estimates.last().map(|(_, bpm)| *bpm),
        live: None,
        tap_marks: marks.to_vec(),
        tap_estimates: estimates.to_vec(),
        track_bpm: Some(120.0),
        rate: Some(1.0),
        notice: None,
        tap: "t".into(),
        mode: "e".into(),
        flag: "Ctrl+a".into(),
        apply: "Ctrl+Enter".into(),
        cancel: "Esc".into(),
    }
}

#[test]
fn the_tap_trigger_graph_draws_one_marker_per_mark_on_the_age_axis() {
    let marks = [25.0, 12.0, 3.0]; // ages in seconds, oldest first
    let mut h = TempoPaneApp::harness_with_pane(tap_graph_pane(&marks, &[]));
    h.settle();
    let output = h.frame(vec![]);
    let wave = h.rect(tap_wave_id());
    // One vertical sky marker per mark, rising from the bottom edge...
    let sky = crate::Theme::default().color(ColorName::Sky);
    let mut markers: Vec<(f32, f32, f32)> = Vec::new();
    fn collect(shape: &Shape, rect: Rect, sky: Color32, out: &mut Vec<(f32, f32, f32)>) {
        match shape {
            Shape::LineSegment { points, stroke }
                if points[0].x == points[1].x
                    && stroke.color == sky
                    && rect.contains(points[0]) =>
            {
                out.push((points[0].x, points[0].y, points[1].y));
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, rect, sky, out)),
            _ => {}
        }
    }
    for clipped in &output.shapes {
        collect(&clipped.shape, wave, sky, &mut markers);
    }
    assert_eq!(
        markers.len(),
        marks.len(),
        "one sky marker per mark: {markers:?}"
    );
    for &(_, y0, y1) in &markers {
        assert!(
            y0 > wave.center().y && y1 < wave.center().y,
            "markers rise from the bottom edge: {markers:?} vs {wave:?}"
        );
    }
    // ...at the age positions on the shared ~30 s axis: oldest (largest age) leftmost,
    // newest rightmost, age 0 at the right edge.
    let mut xs: Vec<f32> = markers.iter().map(|(x, _, _)| *x).collect();
    xs.sort_by(|a, b| a.total_cmp(b));
    let mut expected: Vec<f32> = marks
        .iter()
        .map(|age| wave.right() - (age / LIVE_WINDOW_SECONDS).clamp(0.0, 1.0) * wave.width())
        .collect();
    expected.sort_by(|a, b| a.total_cmp(b));
    for (actual, expected) in xs.iter().zip(&expected) {
        assert!(
            (actual - expected).abs() < 1.0,
            "markers at the age positions: {xs:?} vs {expected:?}"
        );
    }
}

#[test]
fn the_tap_plot_draws_the_estimate_line_and_the_track_reference() {
    let estimates = [(20.0, 118.0), (10.0, 122.0), (2.0, 120.0)]; // (age, BPM), oldest first
    let mut h = TempoPaneApp::harness_with_pane(tap_graph_pane(&[25.0, 12.0, 3.0], &estimates));
    h.settle();
    let output = h.frame(vec![]);
    let plot = h.rect(tap_plot_id());
    // The dashed track-BPM reference line and its label, as in the Ext plot...
    assert!(
        horizontal_lines_in(&output, plot) > 8,
        "the dashed track reference"
    );
    assert!(
        !text_rects(&output, "track 120.0 BPM").is_empty(),
        "the reference label"
    );
    // ...and the tapped-estimate history line through the three points.
    assert!(
        longest_line_in(&output, plot) >= 3,
        "the estimate history line"
    );

    // Empty marks and estimates render the empty-state hints.
    let mut h = TempoPaneApp::harness_with_pane(tap_graph_pane(&[], &[]));
    h.settle();
    let shown = rendered_text(&h.frame(vec![]));
    assert!(
        shown.contains("no taps yet"),
        "empty trigger graph: {shown}"
    );
    assert!(
        shown.contains("no estimates yet"),
        "empty tap plot: {shown}"
    );
}

#[test]
fn the_rate_preview_and_apply_button_share_one_row() {
    // The factor and the Apply pill share one centered row, both at body size.
    let mut pane = tap_graph_pane(&[], &[]);
    pane.rate = Some(1.005);
    let mut h = TempoPaneApp::harness_with_pane(pane);
    h.settle();
    let output = h.frame(vec![]);
    let shown = rendered_text(&output);
    let column = h.frontend.tempo_rect.expect("tempo column");
    assert!(shown.contains("1.005x"), "the factor preview: {shown}");
    assert!(!shown.contains("→"), "no arrow in the preview: {shown}");
    assert!(
        !shown.contains("track 120.0 BPM →"),
        "no track BPM in the preview: {shown}"
    );
    let factor = text_rects(&output, "1.005x");
    let button_label = text_rects(&output, "Apply");
    assert_eq!(factor.len(), 1, "factor drawn once: {factor:?}");
    assert_eq!(
        button_label.len(),
        1,
        "apply label drawn once: {button_label:?}"
    );
    // Same row: their vertical bands overlap.
    assert!(
        factor[0].top() < button_label[0].bottom() && button_label[0].top() < factor[0].bottom(),
        "factor and Apply pill share one row: {factor:?} vs {button_label:?}"
    );
    // Same font size: the factor's galley font equals the Apply pill text's.
    let (_, factor_font, _) = bpm_pill_metrics(&output, "1.005x");
    let (_, button_font, _) = bpm_pill_metrics(&output, "Apply");
    assert_eq!(
        factor_font.size, button_font.size,
        "the factor and the Apply pill text share the body font size"
    );
    // The row is centered in the column: factor left edge to button right edge.
    let button = h.rect(tempo_apply_button_id());
    let row_center = (factor[0].left() + button.right()) / 2.0;
    assert!(
        (row_center - column.center().x).abs() < 2.0,
        "the preview row is centered: {row_center} vs {column:?}"
    );

    // No rate yet (track known): the dim placeholder stays on the same row as the
    // dimmed Apply pill.
    let mut pane = tap_graph_pane(&[], &[]);
    pane.rate = None;
    let mut h = TempoPaneApp::harness_with_pane(pane);
    h.settle();
    let output = h.frame(vec![]);
    let shown = rendered_text(&output);
    assert!(shown.contains("—.—x"), "the placeholder preview: {shown}");
    let placeholder = text_rects(&output, "—.—x");
    let button_label = text_rects(&output, "Apply");
    assert_eq!(
        placeholder.len(),
        1,
        "placeholder drawn once: {placeholder:?}"
    );
    assert_eq!(
        button_label.len(),
        1,
        "apply label drawn once: {button_label:?}"
    );
    assert!(
        placeholder[0].top() < button_label[0].bottom()
            && button_label[0].top() < placeholder[0].bottom(),
        "the placeholder shares the row with the dimmed Apply pill: {placeholder:?} vs {button_label:?}"
    );

    // No usable track tempo: the warning keeps its own row, the dimmed button beneath.
    let mut pane = tap_graph_pane(&[], &[]);
    pane.track_bpm = None;
    pane.rate = None;
    let mut h = TempoPaneApp::harness_with_pane(pane);
    h.settle();
    let output = h.frame(vec![]);
    let shown = rendered_text(&output);
    assert!(
        shown.contains("no usable track tempo · Ctrl+Enter applies nothing"),
        "the no-track warning: {shown}"
    );
    assert!(
        !shown.contains("—.—x"),
        "no placeholder without a track: {shown}"
    );
    let warning = text_rects(
        &output,
        "no usable track tempo · Ctrl+Enter applies nothing",
    );
    let button_label = text_rects(&output, "Apply");
    assert_eq!(warning.len(), 1, "warning drawn once: {warning:?}");
    assert_eq!(
        button_label.len(),
        1,
        "apply label drawn once: {button_label:?}"
    );
    assert!(
        warning[0].bottom() < button_label[0].top(),
        "the warning keeps its own row above the button: {warning:?} vs {button_label:?}"
    );
}

// ---------------------------------------------------------------------------
// The apply button and the ctrl+Return apply binding (ADR-0047 amendment):
// the button's lit state, clicking it in the real App, and the key routing.
// ---------------------------------------------------------------------------

#[test]
fn the_apply_button_is_lit_exactly_when_a_rate_exists() {
    let theme = crate::Theme::default();
    let lit_fill = theme.color(ColorName::Sky).linear_multiply(BUTTON_FILL_ON);
    let dim_fill = theme
        .color(ColorName::Subtext0)
        .linear_multiply(BUTTON_FILL_OFF);
    let pane = |source: TempoSource, auto_apply: bool, rate: Option<f32>| TempoPane {
        source,
        auto_apply,
        taps: 2,
        tapped_bpm: Some(120.0),
        live: (source == TempoSource::Ext)
            .then(|| live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)])),
        tap_marks: Vec::new(),
        tap_estimates: Vec::new(),
        track_bpm: Some(120.0),
        rate,
        notice: None,
        tap: "t".into(),
        mode: "e".into(),
        flag: "Ctrl+a".into(),
        apply: "Ctrl+Enter".into(),
        cancel: "Esc".into(),
    };
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            for (rate, lit) in [(Some(1.0), true), (None, false)] {
                let mut h = TempoPaneApp::harness_with_pane(pane(source, auto_apply, rate));
                h.settle();
                let output = h.frame(vec![]);
                let center = h.rect(tempo_apply_button_id()).center();
                let (expected, other) = if lit {
                    (lit_fill, dim_fill)
                } else {
                    (dim_fill, lit_fill)
                };
                let state = format!("{source:?}/auto_apply={auto_apply}/rate={rate:?}");
                assert!(
                    rects_with_fill(&output, expected)
                        .iter()
                        .any(|r| r.rect.contains(center)),
                    "the Apply button is {} in {state}",
                    if lit { "lit" } else { "dimmed" }
                );
                assert!(
                    !rects_with_fill(&output, other)
                        .iter()
                        .any(|r| r.rect.contains(center)),
                    "the Apply button is not {} in {state}",
                    if lit { "dimmed" } else { "lit" }
                );
            }
        }
    }
}

#[test]
fn clicking_the_apply_button_applies_in_the_real_app() {
    let (mut h, clock, analysis, _) = real_harness(&["a.wav"]);
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: 100.0,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(0.9),
        }),
    );
    play_first_file(&mut h);
    // Focus the tempo pane and record three taps one second apart: 60 BPM against the
    // track's 100 — matched at double-time (ratio-aware matching, ADR-0053/0043
    // amendment 2027-01-02), a computable rate of 1.2.
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    for _ in 0..3 {
        h.frame(vec![text("t")]);
        clock.advance(Duration::from_secs(1));
    }
    h.settle();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.0,
        "nothing applied yet"
    );
    // Clicking Apply applies the computed factor.
    let at = h.rect(tempo_apply_button_id()).center();
    h.click(at);
    h.settle();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "the Apply button applied 1.2"
    );
    // With the flag on, apply keeps the tracked rate: the flag applies the computable
    // rate at once, and clicking Apply then changes nothing.
    let at = h.rect(tempo_auto_apply_button_id()).center();
    h.click(at);
    h.settle();
    assert!(
        h.view().tempo.as_ref().unwrap().auto_apply,
        "the flag is on"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "the flag applied the computable rate at once"
    );
    let at = h.rect(tempo_apply_button_id()).center();
    h.click(at);
    h.settle();
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "apply keeps the tracked rate with the flag on"
    );
    assert!(
        h.view().tempo.is_some(),
        "apply leaves the pane visible (ADR-0047)"
    );
}

#[test]
fn ctrl_return_applies_while_tree_focused_with_the_pane_visible() {
    let (mut h, clock, analysis, _) = real_harness(&["a.wav"]);
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: 100.0,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(0.9),
        }),
    );
    play_first_file(&mut h);
    // The pane is visible by default and the tree holds focus: the tap key records
    // taps without stealing focus (the TempoTap context), and ctrl+Return applies
    // through the global-while-visible TempoGlobal context. Three taps one second
    // apart estimate 60 BPM against the track's 100 — matched at double-time
    // (ratio-aware matching, ADR-0053/0043 amendment 2027-01-02), rate 1.2.
    assert_eq!(h.view().focus, Pane::Tree);
    for _ in 0..3 {
        h.frame(vec![text("t")]);
        clock.advance(Duration::from_secs(1));
    }
    assert_eq!(h.view().focus, Pane::Tree, "tapping did not steal focus");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.0,
        "nothing applied yet"
    );
    h.take_log();
    h.frame(vec![ctrl_key(egui::Key::Enter)]);
    let log = h.take_log();
    assert!(
        log.contains(&Input::Key(KeyPress::new(Key::Enter, Mods::CTRL))),
        "ctrl+Return routed to the core as a modifier+key event while browsing: {log:?}"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "ctrl+Return applied 1.2 while tree-focused"
    );
    assert_eq!(h.view().focus, Pane::Tree, "focus stayed with the tree");
}

#[test]
fn enter_with_the_tempo_pane_focused_activates_the_tree_cursor_file() {
    let (mut h, _, _, _) = real_harness(&["a.wav", "b.wav"]);
    h.settle();
    assert!(h.view().now_playing.is_none(), "nothing playing yet");
    // Put the tree cursor on the first file row, then focus the tempo pane.
    let index = h
        .view()
        .tree
        .rows
        .iter()
        .position(|r| r.kind == EntryKind::File)
        .expect("a file row");
    h.frontend.app.dispatch(Input::Action(Action::SelectRow {
        pane: Pane::Tree,
        index,
    }));
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    assert_eq!(h.view().focus, Pane::Tempo);
    // Plain Enter keeps its file-browser role (ADR-0047 amendment): the frontend leaves
    // it to the keymap and the app activates the tree cursor row.
    h.take_log();
    h.frame(vec![key(egui::Key::Enter)]);
    let log = h.take_log();
    assert!(
        log.contains(&Input::Key(KeyPress::plain(Key::Enter))),
        "Enter reached the app as a plain key: {log:?}"
    );
    assert!(
        !actions(&log).contains(&Action::LoopHeld),
        "no hold is active, so no lock-in: {log:?}"
    );
    h.settle();
    let np = h
        .view()
        .now_playing
        .as_ref()
        .expect("the cursor file plays");
    assert_eq!(np.name, "a.wav", "Enter played the tree cursor file");
    assert_eq!(np.state, PlayState::Playing, "the file plays");
}

#[test]
fn the_tap_count_renders_inside_the_capture_graph() {
    // Plural count inside the graph rect...
    let mut h = TempoPaneApp::harness_with_pane(tap_graph_pane(&[25.0, 12.0, 3.0], &[]));
    h.settle();
    let output = h.frame(vec![]);
    let column = h.frontend.tempo_rect.expect("tempo column");
    let wave = h.rect(tap_wave_id());
    let plot = h.rect(tap_plot_id());
    let count = text_rects(&output, "3 taps");
    assert_eq!(count.len(), 1, "count drawn once: {count:?}");
    assert!(
        wave.contains_rect(count[0]),
        "the count renders inside the capture graph: {count:?} vs {wave:?}"
    );
    // ...and no standalone count label remains in the fixed sections: no visible text
    // outside the two graph rects carries a count.
    fn collect_outside(
        shape: &Shape,
        clip: Rect,
        column: Rect,
        wave: Rect,
        plot: Rect,
        out: &mut Vec<String>,
    ) {
        match shape {
            Shape::Text(t) => {
                let rect = t.visual_bounding_rect();
                if column.intersects(rect)
                    && clip.contains_rect(rect)
                    && !wave.contains_rect(rect)
                    && !plot.contains_rect(rect)
                {
                    out.push(t.galley.text().to_owned());
                }
            }
            Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_outside(shape, clip, column, wave, plot, out);
                }
            }
            _ => {}
        }
    }
    let mut outside = Vec::new();
    for clipped in &output.shapes {
        collect_outside(
            &clipped.shape,
            clipped.clip_rect,
            column,
            wave,
            plot,
            &mut outside,
        );
    }
    assert!(
        !outside
            .iter()
            .any(|t| t.ends_with(" taps") || t.ends_with(" tap")),
        "no standalone tap count outside the graphs: {outside:?}"
    );

    // Singular handled.
    let mut pane = tap_graph_pane(&[5.0], &[]);
    pane.taps = 1;
    let mut h = TempoPaneApp::harness_with_pane(pane);
    h.settle();
    let output = h.frame(vec![]);
    let wave = h.rect(tap_wave_id());
    let count = text_rects(&output, "1 tap");
    assert_eq!(count.len(), 1, "singular count drawn once: {count:?}");
    assert!(
        wave.contains_rect(count[0]),
        "the singular count renders inside the graph: {count:?} vs {wave:?}"
    );
    assert!(text_rects(&output, "1 taps").is_empty(), "no wrong plural");

    // Zero marks: the centered empty-state hint still shows, with no corner count.
    let mut h = TempoPaneApp::harness_with_pane(tap_graph_pane(&[], &[]));
    h.settle();
    let output = h.frame(vec![]);
    let wave = h.rect(tap_wave_id());
    let shown = rendered_text(&output);
    assert!(
        shown.contains("no taps yet"),
        "the empty-state hint: {shown}"
    );
    assert!(
        !shown.contains("0 taps"),
        "no corner count at zero: {shown}"
    );
    let hint = text_rects(&output, "no taps yet");
    assert_eq!(hint.len(), 1, "hint drawn once: {hint:?}");
    assert!(
        wave.contains_rect(hint[0]),
        "the hint renders inside the graph: {hint:?} vs {wave:?}"
    );
}

// ---------------------------------------------------------------------------
// Enter routing around holds and the tempo pane (ADR-0026 lock-in precedence over
// the ADR-0047 tempo-focus yield; modified Enter passes through to the keymap).
// Regression tests for the reported "enter restarts instead of locking in" bug.
// ---------------------------------------------------------------------------

/// An Enter key repeat event (the key pressed again while already down).
fn enter_repeat() -> Event {
    Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: true,
        modifiers: Modifiers::NONE,
    }
}

/// Scripts a 120 BPM track tempo into the analysis fake.
/// Scripts a 100 BPM track tempo: three taps one second apart (60 BPM) then match at
/// double-time (ratio-aware matching, ADR-0053/0043 amendment 2027-01-02), a
/// computable rate of 1.2.
fn script_track_tempo(analysis: &FakeAnalysis) {
    analysis.script(
        FacetKind::Tempo,
        Ok(Facet {
            value: FacetValue::Tempo(Tempo {
                bpm: 100.0,
                basis: Basis::Signal,
                map: None,
            }),
            confidence: Some(0.9),
        }),
    );
}

#[test]
fn enter_locks_in_the_hold_while_the_tempo_pane_is_focused() {
    let (mut h, _, analysis, _) = real_harness(&["a.wav"]);
    script_track_tempo(&analysis);
    play_first_file(&mut h);
    // Focus the tempo pane and start a keyboard hold from the playhead.
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    assert_eq!(h.view().focus, Pane::Tempo);
    h.frame(vec![loop_key(true)]);
    assert!(
        h.view().now_playing.as_ref().unwrap().hold.is_some(),
        "the hold is running"
    );
    h.take_log();
    // ADR-0026: Enter while a hold is active locks it in, unconditionally — even with
    // the tempo pane focused. The user reported Enter restarting the file instead.
    h.frame(vec![key(egui::Key::Enter)]);
    let log = h.take_log();
    assert_eq!(
        actions(&log),
        [Action::LoopHeld],
        "Enter locked the hold in: {log:?}"
    );
    assert!(
        !log.contains(&Input::Key(KeyPress::plain(Key::Enter))),
        "Enter never reached the keymap, so no restart: {log:?}"
    );
    h.settle();
    let np = h.view().now_playing.as_ref().unwrap();
    assert!(
        np.loop_region.is_some(),
        "the held region became the file's loop points"
    );
    assert!(np.hold.is_none(), "the hold ended into the loop");
}

#[test]
fn ctrl_return_applies_during_a_hold_while_tree_focused() {
    let (mut h, clock, analysis, _) = real_harness(&["a.wav"]);
    script_track_tempo(&analysis);
    play_first_file(&mut h);
    // Tree focused, pane visible: the tap key records taps without stealing focus.
    for _ in 0..3 {
        h.frame(vec![text("t")]);
        clock.advance(Duration::from_secs(1));
    }
    assert_eq!(h.view().focus, Pane::Tree);
    // Start a keyboard hold, then ctrl+Return: the modified Enter yields to the keymap
    // immediately, so TempoGlobal's apply binding fires instead of the hold lock-in.
    h.frame(vec![loop_key(true)]);
    assert!(
        h.view().now_playing.as_ref().unwrap().hold.is_some(),
        "the hold is running"
    );
    h.take_log();
    h.frame(vec![ctrl_key(egui::Key::Enter)]);
    let log = h.take_log();
    assert!(
        log.contains(&Input::Key(KeyPress::new(Key::Enter, Mods::CTRL))),
        "ctrl+Return reached the app during the hold: {log:?}"
    );
    assert!(
        !actions(&log).contains(&Action::LoopHeld),
        "ctrl+Return was not swallowed by the hold lock-in: {log:?}"
    );
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().rate,
        1.2,
        "ctrl+Return applied the computable rate during the hold"
    );
}

#[test]
fn enter_locks_in_the_hold_while_tree_focused() {
    // Unchanged-behavior guard: the plain lock-in path outside the tempo pane.
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    play_first_file(&mut h);
    assert_eq!(h.view().focus, Pane::Tree);
    h.frame(vec![loop_key(true)]);
    assert!(
        h.view().now_playing.as_ref().unwrap().hold.is_some(),
        "the hold is running"
    );
    h.take_log();
    h.frame(vec![key(egui::Key::Enter)]);
    let log = h.take_log();
    assert_eq!(
        actions(&log),
        [Action::LoopHeld],
        "Enter locked the hold in: {log:?}"
    );
    assert!(
        !log.contains(&Input::Key(KeyPress::plain(Key::Enter))),
        "Enter never reached the keymap: {log:?}"
    );
    h.settle();
    let np = h.view().now_playing.as_ref().unwrap();
    assert!(
        np.loop_region.is_some(),
        "the held region became the loop points"
    );
    assert!(np.hold.is_none(), "the hold ended into the loop");
}

#[test]
fn enter_repeats_stay_swallowed_after_a_taken_press() {
    // Tempo focused: the first Enter locks the hold in; its repeats stay swallowed in
    // any focus state.
    let (mut h, _, analysis, _) = real_harness(&["a.wav"]);
    script_track_tempo(&analysis);
    play_first_file(&mut h);
    h.frame(vec![text("p")]);
    h.frame(vec![text("t")]);
    h.frame(vec![loop_key(true)]);
    h.take_log();
    h.frame(vec![key(egui::Key::Enter), enter_repeat()]);
    let log = h.take_log();
    assert_eq!(
        actions(&log),
        [Action::LoopHeld],
        "one lock-in, the repeat swallowed: {log:?}"
    );
    assert!(
        !log.iter().any(|i| matches!(i, Input::Key(_))),
        "no Enter press or repeat reached the keymap: {log:?}"
    );
    // Tree focused: the same swallowing after a taken press (unchanged behavior).
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    play_first_file(&mut h);
    h.frame(vec![loop_key(true)]);
    h.take_log();
    h.frame(vec![key(egui::Key::Enter), enter_repeat()]);
    let log = h.take_log();
    assert_eq!(
        actions(&log),
        [Action::LoopHeld],
        "tree-focused lock-in with the repeat swallowed: {log:?}"
    );
    assert!(
        !log.iter().any(|i| matches!(i, Input::Key(_))),
        "no Enter press or repeat reached the keymap: {log:?}"
    );
}

// ---------------------------------------------------------------------------
// In-graph captions (ADR-0047 amendment): "capture" and "detected BPM" live inside
// their graph rects as weak small corner text, not as flow labels above them.
// ---------------------------------------------------------------------------

/// Visible texts inside `column` but outside every rect in `inside`.
fn visible_texts_outside(output: &FullOutput, column: Rect, inside: &[Rect]) -> Vec<String> {
    fn collect(shape: &Shape, clip: Rect, column: Rect, inside: &[Rect], out: &mut Vec<String>) {
        match shape {
            Shape::Text(t) => {
                let rect = t.visual_bounding_rect();
                if column.intersects(rect)
                    && clip.contains_rect(rect)
                    && !inside.iter().any(|r| r.contains_rect(rect))
                {
                    out.push(t.galley.text().to_owned());
                }
            }
            Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, clip, column, inside, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, clipped.clip_rect, column, inside, &mut out);
    }
    out
}

#[test]
fn the_graph_captions_render_inside_their_graphs() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let state = format!("{source:?}/auto_apply={auto_apply}");
            let mut h = match source {
                TempoSource::Tap => {
                    let mut pane =
                        tap_graph_pane(&[25.0, 12.0, 3.0], &[(20.0, 118.0), (2.0, 120.0)]);
                    pane.auto_apply = auto_apply;
                    TempoPaneApp::harness_with_pane(pane)
                }
                TempoSource::Ext => TempoPaneApp::harness(
                    source,
                    auto_apply,
                    Some(live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)])),
                    None,
                ),
            };
            h.settle();
            let output = h.frame(vec![]);
            let (wave_id, plot_id) = match source {
                TempoSource::Tap => (tap_wave_id(), tap_plot_id()),
                TempoSource::Ext => (live_wave_id(), live_plot_id()),
            };
            let wave = h.rect(wave_id);
            let plot = h.rect(plot_id);
            // Each caption renders inside its graph rect...
            let capture = text_rects(&output, "capture");
            let detected = text_rects(&output, "detected BPM");
            assert_eq!(
                capture.len(),
                1,
                "capture caption once in {state}: {capture:?}"
            );
            assert_eq!(
                detected.len(),
                1,
                "detected caption once in {state}: {detected:?}"
            );
            assert!(
                wave.contains_rect(capture[0]),
                "capture caption inside the upper graph in {state}: {capture:?} vs {wave:?}"
            );
            assert!(
                plot.contains_rect(detected[0]),
                "detected BPM caption inside the plot in {state}: {detected:?} vs {plot:?}"
            );
            // ...and collides with nothing: the Tap count keeps the opposite corner,
            // the plot's track reference label stays at the left edge.
            if source == TempoSource::Tap {
                let count = text_rects(&output, "3 taps");
                assert_eq!(count.len(), 1, "count drawn once in {state}: {count:?}");
                assert!(
                    !capture[0].intersects(count[0]),
                    "caption and count do not overlap in {state}: {capture:?} vs {count:?}"
                );
            }
            let reference = text_rects(&output, "track 120.0 BPM");
            assert_eq!(
                reference.len(),
                1,
                "track reference once in {state}: {reference:?}"
            );
            assert!(
                !detected[0].intersects(reference[0]),
                "plot caption and track reference do not overlap in {state}: {detected:?} vs {reference:?}"
            );
        }
    }

    // Empty states: the corner captions coexist with the centered hints, no overlap.
    for (pane, wave_id, plot_id, wave_hint, plot_hint) in [
        (
            tap_graph_pane(&[], &[]),
            tap_wave_id(),
            tap_plot_id(),
            "no taps yet",
            "no estimates yet",
        ),
        (
            TempoPane {
                source: TempoSource::Ext,
                live: Some(live_tempo(None, None, 0, &[])),
                ..tap_graph_pane(&[], &[])
            },
            live_wave_id(),
            live_plot_id(),
            "listening…",
            "no readings yet",
        ),
    ] {
        let mut h = TempoPaneApp::harness_with_pane(pane);
        h.settle();
        let output = h.frame(vec![]);
        let wave = h.rect(wave_id);
        let plot = h.rect(plot_id);
        for (text, graph, graph_name) in [
            ("capture", wave, "capture graph"),
            ("detected BPM", plot, "plot"),
            (wave_hint, wave, "capture graph"),
            (plot_hint, plot, "plot"),
        ] {
            let rects = text_rects(&output, text);
            assert_eq!(
                rects.len(),
                1,
                "{text:?} drawn once in the {graph_name}: {rects:?}"
            );
            assert!(
                graph.contains_rect(rects[0]),
                "{text:?} inside the {graph_name}: {rects:?} vs {graph:?}"
            );
        }
        let capture = text_rects(&output, "capture")[0];
        let detected = text_rects(&output, "detected BPM")[0];
        let wave_hint_rect = text_rects(&output, wave_hint)[0];
        let plot_hint_rect = text_rects(&output, plot_hint)[0];
        assert!(
            !capture.intersects(wave_hint_rect),
            "capture caption and empty hint coexist: {capture:?} vs {wave_hint_rect:?}"
        );
        assert!(
            !detected.intersects(plot_hint_rect),
            "plot caption and empty hint coexist: {detected:?} vs {plot_hint_rect:?}"
        );
    }
}

#[test]
fn the_graphs_have_no_standalone_header_labels() {
    for source in [TempoSource::Tap, TempoSource::Ext] {
        for auto_apply in [false, true] {
            let (mut h, wave_id, plot_id) = match source {
                TempoSource::Tap => {
                    let mut pane =
                        tap_graph_pane(&[25.0, 12.0, 3.0], &[(20.0, 118.0), (2.0, 120.0)]);
                    pane.auto_apply = auto_apply;
                    (
                        TempoPaneApp::harness_with_pane(pane),
                        tap_wave_id(),
                        tap_plot_id(),
                    )
                }
                TempoSource::Ext => (
                    TempoPaneApp::harness(
                        source,
                        auto_apply,
                        Some(live_tempo(Some(128.4), Some(0.9), 8, &[(1.0, 128.4)])),
                        None,
                    ),
                    live_wave_id(),
                    live_plot_id(),
                ),
            };
            h.settle();
            let output = h.frame(vec![]);
            let column = h.frontend.tempo_rect.expect("tempo column");
            let wave = h.rect(wave_id);
            let plot = h.rect(plot_id);
            // No visible text outside the two graph rects reads as a subsection header.
            let outside = visible_texts_outside(&output, column, &[wave, plot]);
            let state = format!("{source:?}/auto_apply={auto_apply}");
            for header in ["capture", "detected BPM"] {
                assert!(
                    !outside.iter().any(|t| t == header),
                    "no standalone {header:?} label in {state}: {outside:?}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Command entry (ADR-0048): the real App inside the real Frontend.
// ---------------------------------------------------------------------------

#[test]
fn the_command_entry_opens_with_colon_completes_with_tab_and_runs_with_enter() {
    let (mut h, _, _, app_state) =
        real_harness(&["a/kick.wav", "b/snare.wav", "c/hat.wav", "top.wav"]);

    // ':' in browse mode arrives as text and resolves through the app keymap.
    h.frame(vec![text(":")]);
    assert!(h.view().command.focused, "':' opens the entry");
    assert_eq!(h.view().command.text, "");

    // While the entry holds focus, typed text reaches the core as text, not key presses.
    h.frame(vec![text("sort-folders-by-m")]);
    assert_eq!(h.view().command.text, "sort-folders-by-m");
    assert_eq!(
        h.view()
            .command_hints
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["sort-folders-by-mtime"],
        "the completion candidates follow the text"
    );
    let output = h.frame(vec![]);
    assert!(
        !text_rects(&output, ":sort-folders-by-m_").is_empty(),
        "the entry paints in the status bar with its cursor"
    );
    assert!(
        !text_rects(&output, "sort-folders-by-mtime").is_empty(),
        "the completion list paints the candidate above the bar"
    );

    // Tab completes the unique candidate; Enter runs it and closes the entry.
    h.frame(vec![key(egui::Key::Tab)]);
    assert_eq!(h.view().command.text, "sort-folders-by-mtime");
    h.frame(vec![key(egui::Key::Enter)]);
    assert!(!h.view().command.focused);
    assert_eq!(h.view().command.text, "");
    assert_eq!(
        h.view().status.as_ref().unwrap().text,
        "folders by modification time, newest first"
    );
    let stored = app_state
        .stored(&StateKey::RootSession("/lib".into()))
        .expect("the sort command saves the session");
    let session: sb_core::Session = stored.try_into().unwrap();
    assert_eq!(session.tree.sort, sb_core::FolderSort::Mtime);
}

#[test]
fn typing_in_the_command_entry_never_reaches_the_waveform_keys() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    let zoom_before = h.zoom();
    h.frame(vec![text(":")]);
    assert!(h.view().command.focused);
    // '-', '0' and 'v' are waveform keys in browse mode; in the entry they are text.
    h.frame(vec![text("-0v")]);
    assert_eq!(h.view().command.text, "-0v");
    assert_eq!(h.zoom(), zoom_before, "no waveform zoom while typing");
    h.frame(vec![key(egui::Key::Escape)]);
    assert!(!h.view().command.focused);
    assert_eq!(h.view().command.text, "", "Esc clears the entry");
}

#[test]
fn an_unknown_command_warns_and_keeps_the_entry_open() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    h.frame(vec![text(":")]);
    h.frame(vec![text("nosuch")]);
    h.frame(vec![key(egui::Key::Enter)]);
    assert!(h.view().command.focused, "a typo stays open for correction");
    assert_eq!(
        h.view().status.as_ref().unwrap().text,
        "unknown command: nosuch"
    );
}

#[test]
fn cursor_keys_highlight_a_completion_candidate_and_enter_runs_it() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    h.frame(vec![text(":")]);
    h.frame(vec![text("toggle-")]);
    assert!(h.view().command.focused);
    assert_eq!(h.view().command_hints.len(), 8);
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "typing focuses the first match (ADR-0051)"
    );

    h.frame(vec![key(egui::Key::ArrowDown)]);
    assert_eq!(h.view().command_selected, Some(1));
    h.frame(vec![key(egui::Key::ArrowUp)]);
    assert_eq!(h.view().command_selected, Some(0));

    // Enter runs the highlighted candidate (toggle-shelves), not the typed prefix.
    h.frame(vec![key(egui::Key::ArrowDown)]);
    h.frame(vec![key(egui::Key::Enter)]);
    assert!(!h.view().command.focused);
    assert!(
        !h.view().shelves_visible,
        "the highlighted toggle-shelves ran through the real frontend"
    );
    assert!(h.view().tree_visible);
}

#[test]
fn the_completion_list_opens_right_of_the_cursor_and_keeps_the_input_visible() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    h.frame(vec![text(":")]);
    h.frame(vec![text("toggle-")]);
    let output = h.frame(vec![]);

    let input = text_rects(&output, ":toggle-_");
    assert_eq!(input.len(), 1, "the typed input is painted");
    let candidate = text_rects(&output, "toggle-files");
    assert_eq!(candidate.len(), 1, "the completion list is painted");
    assert!(
        candidate[0].left() >= input[0].right(),
        "the list opens right of the cursor, not over the input: input={input:?} candidate={candidate:?}"
    );
}

#[test]
fn substrings_match_and_the_last_selection_is_remembered_through_the_frontend() {
    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    h.frame(vec![text(":")]);
    h.frame(vec![text("she")]);
    assert_eq!(
        h.view()
            .command_hints
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["toggle-shelves"],
        "a substring matches (ADR-0051)"
    );
    assert_eq!(h.view().command_selected, Some(0));
    h.frame(vec![key(egui::Key::Enter)]);
    assert!(!h.view().shelves_visible);

    // The executed command is remembered: reopening highlights it again.
    h.frame(vec![text(":")]);
    assert!(h.view().command.focused);
    let selected = h.view().command_selected.expect("a remembered highlight");
    assert_eq!(h.view().command_hints[selected].0, "toggle-shelves");
}

#[test]
fn the_highlighted_completion_row_inverts_like_the_file_browser_cursor() {
    /// The layout-section colors of the painted text `wanted`: egui's Label paints the
    /// galley's section colors, and `TextShape::fallback_color` is only the unused fallback.
    fn section_colors(output: &FullOutput, wanted: &str) -> Vec<Color32> {
        fn collect(shape: &Shape, wanted: &str, out: &mut Vec<Color32>) {
            match shape {
                Shape::Text(t) if t.galley.text() == wanted => {
                    out.extend(t.galley.job.sections.iter().map(|sec| sec.format.color));
                }
                Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, wanted, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, wanted, &mut out);
        }
        out
    }

    let (mut h, _, _, _) = real_harness(&["a.wav"]);
    h.frame(vec![text(":")]);
    h.frame(vec![text("sort-folders-by-")]);
    assert_eq!(h.view().command_selected, Some(0));
    let output = h.frame(vec![]);

    let visuals = h.ctx.global_style().visuals.clone();
    assert_eq!(
        section_colors(&output, "sort-folders-by-iname"),
        vec![visuals.selection.stroke.color],
        "the highlighted name paints in the selection's contrasting stroke color"
    );
    assert_eq!(
        section_colors(&output, "folders A to Z, tracks in name order"),
        vec![visuals.selection.stroke.color],
        "the highlighted description inverts too"
    );
    assert_eq!(
        section_colors(&output, "sort-folders-by-mtime"),
        vec![visuals.text_color()],
        "unhighlighted rows keep the default text color"
    );
}

#[test]
fn the_output_popup_sizes_to_its_widest_row_without_wrapping() {
    use sb_core::OutputDevices;
    // Regression: on a real display the popup collapsed to a narrow strip with rows
    // wrapped mid-word. The trigger is the async enumeration: the popup opens while
    // the target list is still empty, the area stores the tiny Default-row width, and
    // the arrived rows wrap at it forever. Rows are now painted from no-wrap galleys,
    // which demand their natural width at any offered width.
    let (mut h, _, _, _, outputs) =
        real_harness_full(&["a.wav"], vec2(1334.0, 908.0), MemStateStore::new());
    // Open the popup before any list has arrived, as the real app does.
    h.click(h.rect(status_button_id("output")).center());
    h.move_to(pos2(5.0, 5.0));
    h.settle();
    // The enumeration answer arrives late.
    let mut targets = vec![
        OutputTarget {
            id: "ep12".into(),
            device: "EP-136 raw 4ch".into(),
            channels: Some((1, 2)),
        },
        OutputTarget {
            id: "ep34".into(),
            device: "EP-136 raw 4ch".into(),
            channels: Some((3, 4)),
        },
    ];
    for n in 1..=10u32 {
        targets.push(OutputTarget {
            id: format!("umc{n}"),
            device: "UMC1820 Multichannel".into(),
            channels: Some((2 * n - 1, 2 * n)),
        });
    }
    targets.push(OutputTarget {
        id: "yeti".into(),
        device: "Yeti Nano Analog Stereo".into(),
        channels: None,
    });
    outputs.set_targets(targets);
    outputs.refresh();
    h.settle();
    let output = h.frame(vec![]);

    // Every row paints its full label on one line: a wrapped row would split the label
    // into several narrower text shapes.
    for label in [
        "Default",
        "EP-136 raw 4ch ch 1/2",
        "EP-136 raw 4ch ch 3/4",
        "UMC1820 Multichannel ch 19/20",
        "Yeti Nano Analog Stereo",
    ] {
        let rects = text_rects(&output, label);
        assert_eq!(rects.len(), 1, "{label} painted once: {rects:?}");
        assert!(
            rects[0].width() > 40.0 && rects[0].height() < 20.0,
            "{label} wrapped into a narrow strip: {:?}",
            rects[0]
        );
    }
    // Rows share one left edge and the popup stays inside the window.
    let widest = text_rects(&output, "UMC1820 Multichannel ch 19/20")[0];
    let default_row = text_rects(&output, "Default")[0];
    assert_eq!(
        widest.left(),
        default_row.left(),
        "rows share one left edge: {widest:?} vs {default_row:?}"
    );
    assert!(
        widest.right() <= 1334.0,
        "the popup escaped the window: {widest:?}"
    );
}

// ---------------------------------------------------------------------------
// The sync selector (ADR-0053): the status-bar pill's visibility rule and the
// peer popup's painting, driven through the DemoApp harness.
// ---------------------------------------------------------------------------

fn sync_view(pill: &str, rows: Vec<SyncPeerRow>, popup: bool) -> ViewModel {
    ViewModel {
        now_playing: Some(long_now_playing("a.wav")),
        sync: SyncPane {
            pill: pill.to_owned(),
            rows,
            popup,
            self_name: "test-host".to_owned(),
            self_id_short: "00000000".to_owned(),
            followed_by: 1,
            notice: Some("cycle refused: studio follows you".to_owned()),
            phase_ms: Some(4.0),
            phase_state: PhaseState::Locked,
            ..SyncPane::default()
        },
        ..ViewModel::default()
    }
}

fn peer_row(id: &str, label: &str, following: bool) -> SyncPeerRow {
    SyncPeerRow {
        id: Some(id.to_owned()),
        label: label.to_owned(),
        detail: "120.0 BPM · playing · +4 ms".to_owned(),
        following,
    }
}

#[test]
fn the_sync_pill_is_hidden_when_idle_and_shown_with_peers_or_a_follow() {
    // Idle: no peers, not following — the pill stays out of the capacity-limited bar.
    let mut idle = Harness::showing(ViewModel::default());
    let shown = rendered_text(&idle.frame(vec![]));
    assert!(
        !shown.contains("sync:"),
        "idle bar shows no sync pill:\n{shown}"
    );

    // Peers discovered: the pill appears, dim, with the off label.
    let mut with_peers = Harness::showing(sync_view(
        "sync: off",
        vec![
            SyncPeerRow {
                id: None,
                label: "None (free rate)".to_owned(),
                detail: String::new(),
                following: true,
            },
            peer_row("aaaaaaaaaaaaaaaa", "studio · aaaaaaaa", false),
        ],
        false,
    ));
    let shown = rendered_text(&with_peers.frame(vec![]));
    assert!(shown.contains("sync: off"), "{shown}");

    // Following: the pill shows the leader and the transport badge the phase error.
    let mut following = Harness::showing(sync_view(
        "sync: ▶ studio",
        vec![
            SyncPeerRow {
                id: None,
                label: "None (free rate)".to_owned(),
                detail: String::new(),
                following: false,
            },
            peer_row("aaaaaaaaaaaaaaaa", "studio · aaaaaaaa", true),
        ],
        false,
    ));
    let shown = rendered_text(&following.frame(vec![]));
    assert!(shown.contains("sync: ▶ studio"), "{shown}");
    assert!(shown.contains("sync +4 ms"), "phase badge: {shown}");
}

#[test]
fn the_sync_popup_paints_the_self_row_peers_and_notice() {
    let mut h = Harness::showing(sync_view(
        "sync: ▶ studio",
        vec![
            SyncPeerRow {
                id: None,
                label: "None (free rate)".to_owned(),
                detail: String::new(),
                following: false,
            },
            peer_row("aaaaaaaaaaaaaaaa", "studio · aaaaaaaa", true),
        ],
        true,
    ));
    let shown = rendered_text(&h.frame(vec![]));
    for expected in [
        "you: test-host · 00000000 · followed by 1",
        "None (free rate)",
        "studio · aaaaaaaa",
        "120.0 BPM · playing · +4 ms",
        "cycle refused: studio follows you",
    ] {
        assert!(
            shown.contains(expected),
            "missing {expected:?} in:\n{shown}"
        );
    }
}

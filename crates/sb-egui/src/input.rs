//! Pure translation from egui events to sb-core inputs. Nothing here touches the `AppHandle`.

use egui::{Event, Modifiers, MouseWheelUnit};
use sb_core::{Action, Input, Key, KeyPress, Mods};

use crate::wave_view::{KEY_STEP, Zoom};

/// egui keys with a fixed sb-core meaning. Letters, digits and symbols arrive as `Event::Text`
/// (which honours the keyboard layout and Shift), except under Ctrl, where egui sends no text.
const NAMED_KEYS: [(egui::Key, Key); 14] = [
    (egui::Key::ArrowUp, Key::Up),
    (egui::Key::ArrowDown, Key::Down),
    (egui::Key::ArrowLeft, Key::Left),
    (egui::Key::ArrowRight, Key::Right),
    (egui::Key::PageUp, Key::PageUp),
    (egui::Key::PageDown, Key::PageDown),
    (egui::Key::Home, Key::Home),
    (egui::Key::End, Key::End),
    (egui::Key::Enter, Key::Enter),
    (egui::Key::Escape, Key::Esc),
    (egui::Key::Tab, Key::Tab),
    (egui::Key::Backspace, Key::Backspace),
    (egui::Key::Delete, Key::Delete),
    (egui::Key::Space, Key::Space),
];

/// Where one egui event goes.
#[derive(Debug, PartialEq)]
pub(crate) enum Route {
    /// Not keyboard input; egui keeps it (pointer, scroll, window events).
    Egui,
    /// Keyboard input, removed from egui so its widgets never react to arrows, Tab or Space.
    /// The list may be empty (key releases, text that the core does not take).
    Core(Vec<Input>),
}

/// Translates one event. `text_mode` is true while a text-accepting target has keyboard focus
/// (the shelf picker modal or the search input); `mods` is the modifier state when the event
/// carries none (text).
pub(crate) fn route(event: &Event, mods: Modifiers, text_mode: bool) -> Route {
    match event {
        Event::Key {
            key,
            pressed,
            modifiers,
            ..
        } => Route::Core(
            pressed
                .then(|| key_press(*key, *modifiers, text_mode))
                .flatten()
                .map(Input::Key)
                .into_iter()
                .collect(),
        ),
        Event::Text(text) if text_mode => Route::Core(vec![Input::Text(text.clone())]),
        Event::Text(text) => Route::Core(
            text.chars()
                .filter(|c| !c.is_whitespace() && !c.is_control())
                .map(|c| Input::Key(char_press(c, mods)))
                .collect(),
        ),
        Event::Paste(text) if text_mode => Route::Core(vec![Input::Text(text.clone())]),
        Event::Paste(_) | Event::Copy | Event::Cut => Route::Core(Vec::new()),
        _ => Route::Egui,
    }
}

fn key_press(key: egui::Key, modifiers: Modifiers, text_mode: bool) -> Option<KeyPress> {
    let mods = core_mods(modifiers);
    if let Some(&(_, named)) = NAMED_KEYS.iter().find(|(k, _)| *k == key) {
        // In text mode Space is part of the filter text; it arrives as `Event::Text(" ")`.
        return (!(text_mode && named == Key::Space)).then_some(KeyPress::new(named, mods));
    }
    if !modifiers.ctrl {
        return None;
    }
    let mut name = key.name().chars();
    match (name.next(), name.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => {
            Some(KeyPress::new(Key::Char(c.to_ascii_lowercase()), mods))
        }
        _ => None,
    }
}

fn char_press(c: char, mods: Modifiers) -> KeyPress {
    KeyPress::new(
        Key::Char(c),
        Mods {
            shift: c.is_uppercase(),
            ..core_mods(mods)
        },
    )
}

fn core_mods(m: Modifiers) -> Mods {
    Mods {
        ctrl: m.ctrl,
        shift: m.shift,
        alt: m.alt,
    }
}

/// What a pointer event over the waveform does.
#[derive(Debug, PartialEq)]
pub(crate) enum Gesture {
    Zoom(f64),
    Seek(Action),
}

/// Zoom of one wheel notch; two notches make one key step.
const NOTCH_ZOOM: f64 = std::f64::consts::SQRT_2;
/// Trackpad scroll worth one wheel notch of zoom.
const POINTS_PER_NOTCH: f32 = 50.0;

/// Classifies one event over the waveform. Zoom: ctrl+wheel in any unit, trackpad pinch, and
/// mostly-vertical scrolls in points (two-finger trackpad scroll). Seek: everything else that
/// scrolls. `share` is the visible fraction of the file, so one width of scrolling moves one
/// visible width.
///
/// egui reports how the *content* moves: scrolling up or left gives positive deltas. Up zooms
/// in, as in browsers; down or right seeks forward, as `Action::SeekByWidthFraction` expects.
pub(crate) fn wave_gesture(event: &Event, width: f32, share: f32) -> Option<Gesture> {
    let (unit, delta, modifiers) = match event {
        Event::Zoom(factor) => return Some(Gesture::Zoom(f64::from(*factor))),
        Event::MouseWheel {
            unit,
            delta,
            modifiers,
            ..
        } => (*unit, *delta, *modifiers),
        _ => return None,
    };
    let notches = |points: f32| match unit {
        MouseWheelUnit::Point => points / POINTS_PER_NOTCH,
        MouseWheelUnit::Line => points,
        // One page is one waveform width of scrolling.
        MouseWheelUnit::Page => points * width / POINTS_PER_NOTCH,
    };
    let zoom = |amount: f32| {
        (amount != 0.0).then(|| Gesture::Zoom(NOTCH_ZOOM.powf(f64::from(notches(amount)))))
    };
    if modifiers.ctrl || modifiers.command {
        return zoom(delta.x + delta.y);
    }
    let forward = -(delta.x + delta.y);
    let seek = |fraction: f32| Gesture::Seek(Action::SeekByWidthFraction(fraction * share));
    match unit {
        MouseWheelUnit::Point if delta.y.abs() > delta.x.abs() => zoom(delta.y),
        MouseWheelUnit::Point => (delta.x != 0.0 && width > 0.0).then(|| seek(-delta.x / width)),
        MouseWheelUnit::Line => {
            (forward != 0.0).then_some(Gesture::Seek(Action::SeekLines(forward)))
        }
        MouseWheelUnit::Page => (forward != 0.0).then(|| seek(forward)),
    }
}

/// A key the waveform keeps from the core.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WaveKey {
    Zoom(Zoom),
    /// Switches between waveform and spectrogram (ADR-0021).
    ToggleMode,
    /// Moves the held loop by this share of the visible range, forward when positive.
    Nudge(f64),
}

/// Share of the visible range one arrow press moves a held loop, and with Shift.
const NUDGE: f64 = 0.02;
const NUDGE_FINE: f64 = 0.004;

/// The nudge an arrow key makes while the loop key holds a loop.
pub(crate) fn nudge_key(event: &Event) -> Option<WaveKey> {
    let Event::Key {
        key,
        pressed: true,
        modifiers,
        ..
    } = event
    else {
        return None;
    };
    if modifiers.ctrl || modifiers.alt || modifiers.command {
        return None;
    }
    let step = if modifiers.shift { NUDGE_FINE } else { NUDGE };
    match key {
        egui::Key::ArrowLeft => Some(WaveKey::Nudge(-step)),
        egui::Key::ArrowRight => Some(WaveKey::Nudge(step)),
        _ => None,
    }
}

/// Splits typed text into waveform keys (`+` and `=` zoom in, `-` out, `0` whole file, `v`
/// toggles the spectrogram) and the rest, which goes on to the core.
pub(crate) fn split_wave_keys(text: &str) -> (Vec<WaveKey>, String) {
    let mut keys = Vec::new();
    let rest = text
        .chars()
        .filter(|c| {
            let key = match c {
                '+' | '=' => WaveKey::Zoom(Zoom::By(KEY_STEP)),
                '-' => WaveKey::Zoom(Zoom::By(1.0 / KEY_STEP)),
                '0' => WaveKey::Zoom(Zoom::Whole),
                'v' => WaveKey::ToggleMode,
                _ => return true,
            };
            keys.push(key);
            false
        })
        .collect();
    (keys, rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{MouseWheelSource, TouchPhase, vec2};

    fn key(key: egui::Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn keys(route: Route) -> Vec<KeyPress> {
        let Route::Core(inputs) = route else {
            panic!("expected core input, got {route:?}");
        };
        inputs
            .into_iter()
            .map(|input| match input {
                Input::Key(k) => k,
                other => panic!("expected a key, got {other:?}"),
            })
            .collect()
    }

    const NONE: Modifiers = Modifiers::NONE;

    #[test]
    fn every_named_key_maps_with_its_modifiers() {
        for (egui_key, core_key) in NAMED_KEYS {
            assert_eq!(
                keys(route(&key(egui_key, NONE), NONE, false)),
                vec![KeyPress::plain(core_key)],
                "{egui_key:?}"
            );
        }
        assert_eq!(
            keys(route(
                &key(egui::Key::ArrowRight, Modifiers::SHIFT),
                NONE,
                false
            )),
            vec![KeyPress::new(Key::Right, Mods::SHIFT)]
        );
    }

    #[test]
    fn key_releases_are_consumed_without_input() {
        let release = Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: NONE,
        };
        assert_eq!(route(&release, NONE, false), Route::Core(vec![]));
    }

    #[test]
    fn key_repeats_are_forwarded() {
        let repeat = Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed: true,
            repeat: true,
            modifiers: NONE,
        };
        assert_eq!(
            keys(route(&repeat, NONE, false)),
            vec![KeyPress::plain(Key::Down)]
        );
    }

    #[test]
    fn plain_letters_come_from_text_not_key_events() {
        assert_eq!(keys(route(&key(egui::Key::S, NONE), NONE, false)), vec![]);
        assert_eq!(
            keys(route(&Event::Text("s".into()), NONE, false)),
            vec![KeyPress::plain(Key::Char('s'))]
        );
    }

    #[test]
    fn uppercase_text_carries_shift() {
        assert_eq!(
            keys(route(&Event::Text("S".into()), Modifiers::SHIFT, false)),
            vec![KeyPress::new(Key::Char('S'), Mods::SHIFT)]
        );
        assert_eq!(
            keys(route(&Event::Text("G".into()), NONE, false)),
            vec![KeyPress::new(Key::Char('G'), Mods::SHIFT)]
        );
    }

    #[test]
    fn symbols_and_digits_come_from_text() {
        assert_eq!(
            keys(route(&Event::Text("?0".into()), NONE, false)),
            vec![
                KeyPress::plain(Key::Char('?')),
                KeyPress::plain(Key::Char('0'))
            ]
        );
    }

    #[test]
    fn space_text_is_dropped_outside_text_mode_because_the_key_event_carries_it() {
        assert_eq!(keys(route(&Event::Text(" ".into()), NONE, false)), vec![]);
    }

    #[test]
    fn ctrl_letters_and_digits_come_from_key_events() {
        assert_eq!(
            keys(route(&key(egui::Key::Q, Modifiers::CTRL), NONE, false)),
            vec![KeyPress::new(Key::Char('q'), Mods::CTRL)]
        );
        assert_eq!(
            keys(route(&key(egui::Key::Num3, Modifiers::CTRL), NONE, true)),
            vec![KeyPress::new(Key::Char('3'), Mods::CTRL)]
        );
    }

    #[test]
    fn text_mode_sends_text_and_keeps_navigation_keys() {
        assert_eq!(
            route(&Event::Text("one s".into()), NONE, true),
            Route::Core(vec![Input::Text("one s".into())])
        );
        assert_eq!(
            route(&Event::Paste("kicks".into()), NONE, true),
            Route::Core(vec![Input::Text("kicks".into())])
        );
        assert_eq!(
            keys(route(&key(egui::Key::Space, NONE), NONE, true)),
            vec![]
        );
        for nav in [
            egui::Key::ArrowDown,
            egui::Key::Enter,
            egui::Key::Escape,
            egui::Key::Backspace,
        ] {
            assert_eq!(keys(route(&key(nav, NONE), NONE, true)).len(), 1, "{nav:?}");
        }
    }

    #[test]
    fn pointer_events_stay_with_egui() {
        assert_eq!(
            route(&Event::PointerMoved(egui::pos2(1.0, 2.0)), NONE, false),
            Route::Egui
        );
        let wheel = Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, 1.0),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: NONE,
        };
        assert_eq!(route(&wheel, NONE, false), Route::Egui);
    }

    fn wheel(unit: MouseWheelUnit, x: f32, y: f32, modifiers: Modifiers) -> Event {
        Event::MouseWheel {
            unit,
            delta: vec2(x, y),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers,
        }
    }

    fn gesture(event: Event) -> Option<Gesture> {
        wave_gesture(&event, 400.0, 0.5)
    }

    fn zoom_of(event: Event) -> f64 {
        match gesture(event) {
            Some(Gesture::Zoom(f)) => f,
            other => panic!("expected a zoom, got {other:?}"),
        }
    }

    #[test]
    fn pinch_zooms_by_its_factor() {
        assert_eq!(gesture(Event::Zoom(1.5)), Some(Gesture::Zoom(1.5)));
    }

    #[test]
    fn ctrl_wheel_zooms_in_any_unit_with_up_zooming_in() {
        for unit in [
            MouseWheelUnit::Line,
            MouseWheelUnit::Point,
            MouseWheelUnit::Page,
        ] {
            assert!(
                zoom_of(wheel(unit, 0.0, 1.0, Modifiers::CTRL)) > 1.0,
                "{unit:?}"
            );
            assert!(
                zoom_of(wheel(unit, 0.0, -1.0, Modifiers::CTRL)) < 1.0,
                "{unit:?}"
            );
        }
        assert!(zoom_of(wheel(MouseWheelUnit::Line, 0.0, 1.0, Modifiers::COMMAND)) > 1.0);
        let two = zoom_of(wheel(MouseWheelUnit::Line, 0.0, 2.0, Modifiers::CTRL));
        assert!(
            (two - KEY_STEP).abs() < 1e-9,
            "two notches are one key step: {two}"
        );
    }

    #[test]
    fn vertical_trackpad_scroll_zooms() {
        let up = zoom_of(wheel(MouseWheelUnit::Point, 2.0, 50.0, NONE));
        assert!((up - std::f64::consts::SQRT_2).abs() < 1e-9, "{up}");
        assert!(zoom_of(wheel(MouseWheelUnit::Point, 0.0, -10.0, NONE)) < 1.0);
    }

    #[test]
    fn horizontal_trackpad_scroll_seeks_by_visible_widths() {
        assert_eq!(
            gesture(wheel(MouseWheelUnit::Point, -40.0, -10.0, NONE)),
            Some(Gesture::Seek(Action::SeekByWidthFraction(0.05)))
        );
        assert_eq!(
            gesture(wheel(MouseWheelUnit::Point, 400.0, 0.0, NONE)),
            Some(Gesture::Seek(Action::SeekByWidthFraction(-0.5)))
        );
    }

    #[test]
    fn wheel_lines_seek_by_notches_with_down_forward() {
        assert_eq!(
            gesture(wheel(MouseWheelUnit::Line, 0.0, -1.0, NONE)),
            Some(Gesture::Seek(Action::SeekLines(1.0)))
        );
        assert_eq!(
            gesture(wheel(MouseWheelUnit::Line, 0.0, 2.0, NONE)),
            Some(Gesture::Seek(Action::SeekLines(-2.0)))
        );
    }

    #[test]
    fn pages_seek_by_visible_widths() {
        assert_eq!(
            gesture(wheel(MouseWheelUnit::Page, 0.0, -1.0, NONE)),
            Some(Gesture::Seek(Action::SeekByWidthFraction(0.5)))
        );
    }

    #[test]
    fn degenerate_scrolls_and_other_events_do_nothing() {
        assert_eq!(gesture(wheel(MouseWheelUnit::Point, 0.0, 0.0, NONE)), None);
        assert_eq!(gesture(wheel(MouseWheelUnit::Line, 1.0, -1.0, NONE)), None);
        assert_eq!(
            gesture(wheel(MouseWheelUnit::Line, 0.0, 0.0, Modifiers::CTRL)),
            None
        );
        assert_eq!(
            wave_gesture(&wheel(MouseWheelUnit::Point, 5.0, 0.0, NONE), 0.0, 1.0),
            None
        );
        assert_eq!(gesture(Event::PointerMoved(egui::pos2(1.0, 2.0))), None);
    }

    #[test]
    fn waveform_keys_are_split_from_typed_text() {
        assert_eq!(
            split_wave_keys("a+=-0vb"),
            (
                vec![
                    WaveKey::Zoom(Zoom::By(KEY_STEP)),
                    WaveKey::Zoom(Zoom::By(KEY_STEP)),
                    WaveKey::Zoom(Zoom::By(1.0 / KEY_STEP)),
                    WaveKey::Zoom(Zoom::Whole),
                    WaveKey::ToggleMode,
                ],
                "ab".to_string()
            )
        );
        assert_eq!(split_wave_keys("j"), (vec![], "j".to_string()));
    }
}

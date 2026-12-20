//! Pure translation from egui events to sb-core inputs. Nothing here touches the `AppHandle`.

use egui::{Event, Modifiers, MouseWheelUnit, Vec2};
use sb_core::{Action, Input, Key, KeyPress, Mods};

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

/// Translates one event. `text_mode` is true while a text-accepting modal (the shelf picker)
/// is open; `mods` is the modifier state when the event carries none (text).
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

/// The seek for a scroll over the waveform. egui reports how the *content* moves, so scrolling
/// down or right (content moving up or left) yields negative deltas; both axes are summed and
/// negated so that down/right is forward, as `Action::SeekByWidthFraction` expects.
pub(crate) fn wheel_seek(unit: MouseWheelUnit, delta: Vec2, width: f32) -> Option<Action> {
    let forward = -(delta.x + delta.y);
    if forward == 0.0 {
        return None;
    }
    match unit {
        MouseWheelUnit::Line => Some(Action::SeekLines(forward)),
        MouseWheelUnit::Point if width > 0.0 => Some(Action::SeekByWidthFraction(forward / width)),
        MouseWheelUnit::Point => None,
        // One page is one waveform width.
        MouseWheelUnit::Page => Some(Action::SeekByWidthFraction(forward)),
    }
}

/// Position of `x` across a span starting at `left`, clamped to `0.0..=1.0`.
pub(crate) fn fraction_at(x: f32, left: f32, width: f32) -> f32 {
    if width <= 0.0 {
        return 0.0;
    }
    ((x - left) / width).clamp(0.0, 1.0)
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

    #[test]
    fn wheel_lines_become_notches_with_down_forward() {
        assert_eq!(
            wheel_seek(MouseWheelUnit::Line, vec2(0.0, -1.0), 400.0),
            Some(Action::SeekLines(1.0))
        );
        assert_eq!(
            wheel_seek(MouseWheelUnit::Line, vec2(0.0, 2.0), 400.0),
            Some(Action::SeekLines(-2.0))
        );
    }

    #[test]
    fn touchpad_points_become_width_fractions_with_axes_summed() {
        assert_eq!(
            wheel_seek(MouseWheelUnit::Point, vec2(-30.0, -10.0), 400.0),
            Some(Action::SeekByWidthFraction(0.1))
        );
        assert_eq!(
            wheel_seek(MouseWheelUnit::Point, vec2(0.0, 400.0), 400.0),
            Some(Action::SeekByWidthFraction(-1.0))
        );
    }

    #[test]
    fn degenerate_scrolls_produce_nothing() {
        assert_eq!(
            wheel_seek(MouseWheelUnit::Point, vec2(5.0, -5.0), 400.0),
            None
        );
        assert_eq!(
            wheel_seek(MouseWheelUnit::Point, vec2(0.0, -5.0), 0.0),
            None
        );
    }

    #[test]
    fn pages_are_waveform_widths() {
        assert_eq!(
            wheel_seek(MouseWheelUnit::Page, vec2(0.0, -1.0), 400.0),
            Some(Action::SeekByWidthFraction(1.0))
        );
    }

    #[test]
    fn fraction_is_clamped() {
        assert_eq!(fraction_at(150.0, 100.0, 200.0), 0.25);
        assert_eq!(fraction_at(50.0, 100.0, 200.0), 0.0);
        assert_eq!(fraction_at(400.0, 100.0, 200.0), 1.0);
        assert_eq!(fraction_at(150.0, 100.0, 0.0), 0.0);
    }
}

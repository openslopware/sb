//! The output target selector (ADR-0052): session-scoped selection, popup state, target
//! lists, and the fallback notices.

mod common;

use common::*;
use sb_core::fakes::OutputDevicesCall;
use sb_core::{Action, AdapterEvent, Key, OutputTarget};

const FILES: &[&str] = &["a.wav", "b.wav"];

fn target(id: &str, device: &str, channels: Option<(u32, u32)>) -> OutputTarget {
    OutputTarget {
        id: id.to_owned(),
        device: device.to_owned(),
        channels,
    }
}

fn scripted_targets() -> Vec<OutputTarget> {
    vec![
        target("yeti", "Yeti Nano", None),
        target("ep136-12", "EP-136", Some((1, 2))),
        target("ep136-34", "EP-136", Some((3, 4))),
    ]
}

#[test]
fn the_pill_shows_the_default_routing_initially() {
    let h = setup(FILES).build();
    assert_eq!(h.view().output.current, "Default");
    assert!(!h.view().output.popup);
    assert_eq!(
        h.view().output.targets.len(),
        1,
        "only the Default row before any enumeration"
    );
    assert!(h.view().output.targets[0].current);
}

#[test]
fn opening_the_popup_refreshes_and_lists_the_targets() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.act(Action::ToggleOutputPopup);
    h.tick();
    assert!(h.view().output.popup);
    assert_eq!(
        h.outputs.take_calls(),
        [OutputDevicesCall::Refresh],
        "opening the popup re-enumerates"
    );
    let labels: Vec<&str> = h
        .view()
        .output
        .targets
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(
        labels,
        ["Default", "Yeti Nano", "EP-136 ch 1/2", "EP-136 ch 3/4"]
    );
    assert!(h.view().output.targets[0].current, "Default stays current");
}

#[test]
fn selecting_a_target_forwards_it_and_marks_the_row() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.act(Action::ToggleOutputPopup);
    h.tick();
    h.act(Action::SelectOutput(Some("ep136-34".to_owned())));
    assert_eq!(
        h.outputs.take_calls(),
        [
            OutputDevicesCall::Refresh,
            OutputDevicesCall::Select(Some("ep136-34".to_owned())),
        ]
    );
    assert!(!h.view().output.popup, "selecting closes the popup");
    assert_eq!(h.view().output.current, "EP-136 ch 3/4");
    let current: Vec<&str> = h
        .view()
        .output
        .targets
        .iter()
        .filter(|r| r.current)
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(current, ["EP-136 ch 3/4"]);
}

#[test]
fn selecting_default_restores_the_default_routing() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.act(Action::ToggleOutputPopup);
    h.tick();
    h.act(Action::SelectOutput(Some("yeti".to_owned())));
    h.act(Action::ToggleOutputPopup);
    h.tick();
    h.act(Action::SelectOutput(None));
    assert_eq!(h.view().output.current, "Default");
    assert!(
        h.outputs.calls().contains(&OutputDevicesCall::Select(None)),
        "the port got the default routing"
    );
}

#[test]
fn cancel_closes_the_popup_without_selecting() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.act(Action::ToggleOutputPopup);
    h.tick();
    h.act(Action::Cancel);
    assert!(!h.view().output.popup);
    assert_eq!(
        h.outputs.take_calls(),
        [OutputDevicesCall::Refresh],
        "no selection was forwarded"
    );
}

#[test]
fn a_list_without_the_current_target_resets_to_default_with_a_notice() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.act(Action::ToggleOutputPopup);
    h.tick();
    h.act(Action::SelectOutput(Some("yeti".to_owned())));
    // The device is gone: a fresh list without it arrives.
    h.sink.emit(AdapterEvent::OutputsListed {
        targets: vec![target("ep136-12", "EP-136", Some((1, 2)))],
    });
    h.tick();
    assert_eq!(h.view().output.current, "Default");
    assert_eq!(
        h.view().output.notice.as_deref(),
        Some("the selected output is gone; back on the default output")
    );
    assert!(
        h.outputs.calls().contains(&OutputDevicesCall::Select(None)),
        "the engine was told to drop the stale route"
    );
}

#[test]
fn an_output_error_sets_the_notice() {
    let mut h = setup(FILES).build();
    h.sink.emit(AdapterEvent::OutputError {
        message: "cannot switch output: device busy".to_owned(),
    });
    h.tick();
    assert_eq!(
        h.view().output.notice.as_deref(),
        Some("cannot switch output: device busy")
    );
}

#[test]
fn the_output_command_opens_the_popup_with_the_current_row_highlighted() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.ch(':');
    h.text("output");
    h.press(Key::Enter);
    h.tick();
    assert!(h.view().output.popup, ":output opened the popup");
    assert!(
        !h.view().command.focused,
        "running the command closed the entry"
    );
    assert_eq!(
        h.view().output.selected,
        Some(0),
        "the Default row is highlighted"
    );
    assert_eq!(
        h.outputs.take_calls(),
        [OutputDevicesCall::Refresh],
        "opening re-enumerates"
    );
}

#[test]
fn arrow_keys_move_the_highlight_and_enter_selects() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.ch(':');
    h.text("output");
    h.press(Key::Enter);
    h.tick();
    h.press(Key::Down);
    assert_eq!(
        h.view().output.selected,
        Some(1),
        "down moves to the Yeti row"
    );
    h.press(Key::Down);
    h.press(Key::Up);
    assert_eq!(h.view().output.selected, Some(1), "up moves back");
    h.press(Key::Enter);
    assert!(!h.view().output.popup, "enter selected and closed");
    assert_eq!(h.view().output.current, "Yeti Nano");
    assert!(
        h.outputs
            .calls()
            .contains(&OutputDevicesCall::Select(Some("yeti".to_owned()))),
        "the port got the selection"
    );
}

#[test]
fn escape_closes_the_popup_from_the_keyboard() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.ch(':');
    h.text("output");
    h.press(Key::Enter);
    h.tick();
    h.press(Key::Down);
    h.press(Key::Esc);
    assert!(!h.view().output.popup);
    assert_eq!(h.view().output.selected, None);
    assert_eq!(h.view().output.current, "Default");
    assert!(
        !h.outputs
            .calls()
            .iter()
            .any(|c| matches!(c, OutputDevicesCall::Select(_))),
        "no selection was forwarded"
    );
}

#[test]
fn a_fresh_list_reanchors_the_highlight_on_the_current_row() {
    let mut h = setup(FILES).build();
    h.outputs.set_targets(scripted_targets());
    h.act(Action::ToggleOutputPopup);
    h.tick();
    h.act(Action::SelectOutput(Some("ep136-34".to_owned())));
    // Reopen: the highlight starts on the current target's row (row 3).
    h.act(Action::ToggleOutputPopup);
    h.tick();
    assert_eq!(h.view().output.selected, Some(3));
    // Arrow away, then a fresh list arrives with the current target at a new position.
    h.press(Key::Up);
    assert_eq!(h.view().output.selected, Some(2));
    h.sink.emit(AdapterEvent::OutputsListed {
        targets: vec![
            target("ep136-34", "EP-136", Some((3, 4))),
            target("yeti", "Yeti Nano", None),
        ],
    });
    h.tick();
    assert_eq!(
        h.view().output.selected,
        Some(1),
        "the highlight follows the current target's new row"
    );
}

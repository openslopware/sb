mod common;

use std::path::PathBuf;

use common::*;
use sb_core::fakes::PlayerCall;
use sb_core::{
    Action, AppHandle, Key, Level, Modal, Pane, PickerItem, ShelfItem, ShelfName, ShelfRow,
    ShelfSet, ShelvesState,
};

const FILES: &[&str] = &["a.wav", "b.wav", "c.wav"];

fn picker(h: &H) -> (String, Vec<PickerItem>, usize) {
    match h.view().modal.clone() {
        Some(Modal::ShelfPicker {
            filter,
            items,
            selected,
        }) => (filter, items, selected),
        other => panic!("expected the picker, got {other:?}"),
    }
}

fn shelf_item(n: &str, count: usize) -> PickerItem {
    PickerItem::Shelf {
        name: n.into(),
        count,
    }
}

fn members(set: &ShelfSet, shelf: &str) -> Vec<PathBuf> {
    set.get(&name(shelf))
        .unwrap()
        .items()
        .iter()
        .map(|i| i.path.clone())
        .collect()
}

#[test]
fn picker_creates_a_shelf_inline_and_adds_the_file() {
    let mut h = setup(FILES).build();
    h.ch('s');
    assert_eq!(picker(&h), (String::new(), vec![], 0));
    h.text("Drum");
    h.text(" Loops");
    assert_eq!(
        picker(&h).1,
        [PickerItem::NewShelf {
            name: "Drum Loops".into()
        }]
    );
    h.press(Key::Enter);
    assert_eq!(h.view().modal, None);
    let stored = h.shelf_store.stored();
    assert_eq!(members(&stored, "drum loops"), [path("a.wav")]);
    assert_eq!(
        h.stored_shelves_state()
            .and_then(|state| state.last_used)
            .as_ref()
            .map(ShelfName::as_str),
        Some("Drum Loops"),
        "the last-used shelf lives in the shelves state slice"
    );
    assert_eq!(
        h.shelves_state_saves().len(),
        1,
        "one slice save per user action"
    );
    assert_eq!(h.shelf_store.save_count(), 1, "one save per user action");
    assert_eq!(h.view().tree.rows[0].shelves, ["Drum Loops"]);
}

#[test]
fn picker_starts_on_the_last_used_shelf() {
    let set = shelf_set(&[("One", &[]), ("Two", &["b.wav"]), ("Three", &[])]);
    let mut h = setup(FILES)
        .shelves(set)
        .shelves_state(ShelvesState {
            last_used: Some(name("Two")),
        })
        .build();
    h.ch('s');
    let (_, items, selected) = picker(&h);
    assert_eq!(
        items,
        [
            shelf_item("One", 0),
            shelf_item("Two", 1),
            shelf_item("Three", 0)
        ]
    );
    assert_eq!(selected, 1);
    h.press(Key::Enter);
    assert_eq!(
        members(&h.shelf_store.stored(), "Two"),
        [path("b.wav"), path("a.wav")]
    );
}

#[test]
fn picker_filters_by_substring_and_offers_a_new_shelf_without_an_exact_match() {
    let set = shelf_set(&[("Kicks", &[]), ("Snares", &[]), ("Kick Loops", &[])]);
    let mut h = setup(FILES).shelves(set).build();
    h.ch('s');
    h.text("KICK");
    assert_eq!(
        picker(&h).1,
        [
            shelf_item("Kicks", 0),
            shelf_item("Kick Loops", 0),
            PickerItem::NewShelf {
                name: "KICK".into()
            }
        ]
    );
    h.text("s");
    let (filter, items, selected) = picker(&h);
    assert_eq!(filter, "KICKs");
    assert_eq!(items, [shelf_item("Kicks", 0)], "exact match: no new entry");
    assert_eq!(selected, 0);
    h.press(Key::Backspace);
    assert_eq!(picker(&h).0, "KICK", "backspace edits the filter");
    h.press(Key::Down);
    h.press(Key::Down);
    h.press(Key::Down);
    assert_eq!(picker(&h).2, 2, "clamped to the last item");
    h.press(Key::Up);
    h.press(Key::Enter);
    assert_eq!(
        members(&h.shelf_store.stored(), "Kick Loops"),
        [path("a.wav")]
    );
}

#[test]
fn picker_takes_all_keyboard_input() {
    let mut h = setup(FILES).build();
    h.ch('s');
    h.ch('q');
    h.press(Key::Space);
    h.press(Key::Tab);
    assert!(!h.app.should_quit());
    assert_eq!(h.view().focus, Pane::Tree);
    assert!(h.player.calls().is_empty());
    h.text("q");
    assert_eq!(picker(&h).0, "q", "text goes to the filter");
    h.press(Key::Esc);
    assert_eq!(h.view().modal, None);
    assert!(h.player.calls().is_empty(), "Esc closes the modal, no stop");
    assert_eq!(h.shelf_store.save_count(), 0);
}

#[test]
fn ctrl_digit_adds_to_shelf_n_of_the_unfiltered_list() {
    let set = shelf_set(&[("One", &[]), ("Two", &[]), ("Three", &[])]);
    let mut h = setup(FILES).shelves(set).build();
    h.ch('s');
    h.text("one");
    h.ctrl('3');
    assert_eq!(h.view().modal, None);
    assert_eq!(members(&h.shelf_store.stored(), "Three"), [path("a.wav")]);
    h.ch('s');
    h.ctrl('9');
    assert!(
        matches!(h.view().modal, Some(Modal::ShelfPicker { .. })),
        "no ninth shelf: nothing happens"
    );
}

#[test]
fn adding_a_file_twice_is_a_no_op_that_says_so() {
    let set = shelf_set(&[("Keep", &["a.wav"])]);
    let mut h = setup(FILES)
        .shelves(set.clone())
        .shelves_state(ShelvesState {
            last_used: Some(name("Keep")),
        })
        .build();
    h.ch('S');
    assert_eq!(
        h.shelf_store.save_count(),
        0,
        "nothing changed, nothing saved"
    );
    assert!(
        h.shelves_state_saves().is_empty(),
        "an already-present file does not move the last-used shelf"
    );
    assert_eq!(h.shelf_store.stored(), set);
    let status = h.view().status.clone().expect("status");
    assert_eq!(status.level, Level::Info);
    assert!(status.text.contains("already"), "{}", status.text);
}

#[test]
fn shift_s_adds_to_the_last_used_shelf_without_the_picker() {
    let set = shelf_set(&[("One", &[]), ("Two", &["c.wav"])]);
    let mut h = setup(FILES)
        .shelves(set)
        .shelves_state(ShelvesState {
            last_used: Some(name("Two")),
        })
        .build();
    h.press(Key::Down);
    h.ch('S');
    assert_eq!(h.view().modal, None);
    assert_eq!(
        members(&h.shelf_store.stored(), "Two"),
        [path("c.wav"), path("b.wav")]
    );
    assert_eq!(h.shelf_store.save_count(), 1);
    assert_eq!(
        h.stored_shelves_state().and_then(|state| state.last_used),
        Some(name("Two")),
        "adding re-affirms the last-used shelf in the state slice"
    );
}

#[test]
fn shift_s_opens_the_picker_when_there_is_no_last_used_shelf() {
    let mut h = setup(FILES).build();
    h.ch('S');
    assert!(matches!(h.view().modal, Some(Modal::ShelfPicker { .. })));
    h.press(Key::Esc);
    let set = shelf_set(&[("One", &[])]);
    let mut h = setup(FILES).shelves(set).build();
    h.ch('S');
    assert!(
        matches!(h.view().modal, Some(Modal::ShelfPicker { .. })),
        "shelves exist but none was used yet"
    );
}

#[test]
fn the_picker_needs_a_file_under_the_cursor() {
    let mut h = setup(&["dir/x.wav"]).build();
    h.ch('s');
    assert_eq!(h.view().modal, None);
}

#[test]
fn shelves_pane_lists_shelves_and_expands_members() {
    let set = shelf_set(&[("One", &["a.wav", "c.wav"]), ("Two", &["b.wav"])]);
    let mut h = setup(FILES)
        .shelves(set)
        .shelves_state(ShelvesState {
            last_used: Some(name("Two")),
        })
        .missing("c.wav")
        .build();
    h.press(Key::Tab);
    assert_eq!(
        h.view().shelves.rows,
        [
            ShelfRow::Shelf {
                name: "One".into(),
                count: 2,
                expanded: false,
                last_used: false
            },
            ShelfRow::Shelf {
                name: "Two".into(),
                count: 1,
                expanded: false,
                last_used: true
            },
        ]
    );
    assert_eq!(h.view().shelves.cursor, Some(0));
    h.press(Key::Enter);
    assert_eq!(
        h.view().shelves.rows[1..3],
        [
            ShelfRow::Member {
                name: "a.wav".into(),
                missing: false
            },
            ShelfRow::Member {
                name: "c.wav".into(),
                missing: true
            },
        ]
    );
    h.ch('j');
    h.ch('j');
    h.press(Key::Backspace);
    assert_eq!(
        h.view().shelves.rows.len(),
        2,
        "Backspace on a member collapses its shelf"
    );
    assert_eq!(h.view().shelves.cursor, Some(0));
    h.ch('l');
    h.press(Key::Backspace);
    assert_eq!(
        h.view().shelves.rows.len(),
        2,
        "Backspace on a shelf collapses it"
    );
}

#[test]
fn moving_onto_a_member_auditions_it() {
    let set = shelf_set(&[("One", &["c.wav", "b.wav"])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.press(Key::Down);
    h.settle();
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("b.wav"),
            play: true
        }]
    );
    h.press(Key::Up);
    h.press(Key::Up);
    h.settle();
    assert_eq!(h.loads().len(), 1, "a shelf row is not auditioned");
}

#[test]
fn d_removes_a_member_and_saves() {
    let set = shelf_set(&[("One", &["a.wav", "b.wav"])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.ch('d');
    assert_eq!(h.view().modal, None, "members go without confirmation");
    assert_eq!(members(&h.shelf_store.stored(), "One"), [path("b.wav")]);
    assert_eq!(h.shelf_store.save_count(), 1);
    assert_eq!(
        h.view().shelves.rows[1],
        ShelfRow::Member {
            name: "b.wav".into(),
            missing: false
        }
    );
    assert_eq!(
        h.view().shelves.cursor,
        Some(0),
        "the removed member's row falls back to its shelf row"
    );
}

#[test]
fn deleting_a_shelf_needs_confirmation() {
    let set = shelf_set(&[("One", &["a.wav"]), ("Two", &[])]);
    let mut h = setup(FILES).shelves(set.clone()).build();
    h.press(Key::Tab);
    h.press(Key::Delete);
    assert!(matches!(h.view().modal, Some(Modal::Confirm { .. })));
    h.ch('n');
    assert_eq!(h.view().modal, None);
    h.ch('d');
    h.press(Key::Esc);
    assert_eq!(h.view().modal, None);
    assert!(h.player.calls().is_empty(), "Esc cancels without stopping");
    assert_eq!(h.shelf_store.save_count(), 0);
    h.ch('d');
    h.ch('y');
    assert_eq!(h.view().modal, None);
    let stored = h.shelf_store.stored();
    assert!(stored.get(&name("One")).is_none());
    assert_eq!(stored.shelves().len(), 1);
    assert_eq!(h.shelf_store.save_count(), 1);
    assert!(h.view().tree.rows[0].shelves.is_empty());
}

#[test]
fn deleting_the_last_used_shelf_clears_it_in_the_state_slice() {
    let set = shelf_set(&[("One", &["a.wav"]), ("Two", &[])]);
    let mut h = setup(FILES)
        .shelves(set)
        .shelves_state(ShelvesState {
            last_used: Some(name("One")),
        })
        .build();
    h.press(Key::Tab);
    h.press(Key::Delete);
    h.ch('y');
    assert_eq!(
        h.stored_shelves_state().and_then(|state| state.last_used),
        None,
        "the deleted shelf must not stay the last-used one"
    );
    assert_eq!(
        h.shelves_state_saves().last(),
        Some(&ShelvesState::default())
    );
}

#[test]
fn the_confirm_dialog_names_the_keys_that_answer_it() {
    fn confirm_labels(h: &H) -> (String, String) {
        match &h.view().modal {
            Some(Modal::Confirm { yes, no, .. }) => (yes.clone(), no.clone()),
            other => panic!("expected a confirm dialog, got {other:?}"),
        }
    }
    fn key(label: &str) -> Key {
        match label {
            "Enter" => Key::Enter,
            "Esc" => Key::Esc,
            _ => {
                let mut chars = label.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    panic!("unexpected key label {label:?}");
                };
                Key::Char(c)
            }
        }
    }
    let open = || {
        let mut h = setup(FILES)
            .shelves(shelf_set(&[("One", &["a.wav"])]))
            .build();
        h.press(Key::Tab);
        h.press(Key::Delete);
        h
    };
    let (yes, no) = confirm_labels(&open());
    assert_eq!((yes.as_str(), no.as_str()), ("y, Enter", "n, Esc"));
    for label in no.split(", ") {
        let mut h = open();
        h.press(key(label));
        assert_eq!(h.view().modal, None, "{label} answers");
        assert_eq!(h.shelf_store.save_count(), 0, "{label} keeps the shelf");
    }
    for label in yes.split(", ") {
        let mut h = open();
        h.press(key(label));
        assert_eq!(h.view().modal, None, "{label} answers");
        assert!(
            h.shelf_store.stored().get(&name("One")).is_none(),
            "{label} deletes the shelf"
        );
    }
}

#[test]
fn adding_from_the_tree_keeps_the_shelves_cursor_on_its_row() {
    let set = shelf_set(&[("One", &["b.wav"]), ("Two", &[])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.press(Key::Down);
    assert_eq!(h.view().shelves.cursor, Some(2), "on Two");
    // Back to the tree: focus cycles through the visible panes (ADR-0047).
    h.press(Key::Tab);
    h.press(Key::Tab);
    h.ch('s');
    h.ctrl('1');
    assert_eq!(h.view().shelves.rows.len(), 4);
    assert_eq!(h.view().shelves.cursor, Some(3), "still on Two");
}

#[test]
fn a_failed_save_is_reported_and_the_change_kept_in_memory() {
    let mut h = setup(FILES).build();
    h.shelf_store.set_fail_saves(true);
    h.ch('s');
    h.text("New");
    h.press(Key::Enter);
    let status = h.view().status.clone().expect("status");
    assert_eq!(status.level, Level::Error);
    assert_eq!(h.view().tree.rows[0].shelves, ["New"]);
}

#[test]
fn shelves_that_could_not_be_read_are_not_overwritten() {
    let io = sb_core::StoreError::Io(std::io::Error::other("permission denied"));
    let mut h = setup(FILES).shelves_result(Err(io)).build();
    let status = h.view().status.clone().expect("startup warning");
    assert!(status.text.contains("permission denied"), "{}", status.text);
    h.ch('s');
    h.text("New");
    h.press(Key::Enter);
    assert_eq!(h.shelf_store.save_count(), 0);
    assert_eq!(h.view().status.as_ref().unwrap().level, Level::Warn);
}

#[test]
fn quick_pick_and_select_row_are_also_direct_actions() {
    let set = shelf_set(&[("One", &[])]);
    let mut h = setup(FILES).shelves(set).build();
    h.act(Action::OpenShelfPicker);
    h.act(Action::PickerQuickPick(1));
    assert_eq!(
        h.shelf_store.stored().get(&name("One")).unwrap().items(),
        [ShelfItem::whole_file(path("a.wav"))]
    );
    h.act(Action::SelectRow {
        pane: Pane::Shelves,
        index: 0,
    });
    assert_eq!(h.view().focus, Pane::Shelves);
    assert_eq!(h.view().shelves.cursor, Some(0));
}

//! Saving the session slice on change and close, and restoring it on start (ADR-0016, ADR-0035).

mod common;

use std::path::PathBuf;

use common::*;
use sb_core::fakes::MemStateStore;
use sb_core::{
    Action, AdapterEvent, IndexStatus, Key, ListView, Pane, ScanCoverage, Session, Settings,
    ShelfCursor, ShelfRow, ShelvesSession, StateKey, StoreError, TreeRow, TreeSession,
};

const LIBRARY: &[&str] = &[
    "drums/kicks/kick_01.wav",
    "drums/kicks/kick_02.wav",
    "drums/snare.wav",
    "synths/pad.wav",
    "loop.wav",
];

const FULL_TREE: &[&str] = &[
    "drums/",
    "  kicks/",
    "    kick_01.wav",
    "    kick_02.wav",
    "  snare.wav",
    "synths/",
    "loop.wav",
];

fn without_folder_tempo(mut tree: ListView<TreeRow>) -> ListView<TreeRow> {
    for row in &mut tree.rows {
        row.folder_tempo = None;
    }
    tree
}

fn tree_session(expanded: &[&str], cursor: Option<&str>) -> Session {
    Session {
        tree: TreeSession {
            expanded: expanded.iter().map(|d| path(d)).collect(),
            cursor: cursor.map(path),
            sort: Default::default(),
        },
        ..Session::default()
    }
}

fn shelves_session(expanded: &[&str], cursor: Option<ShelfCursor>) -> Session {
    Session {
        focus: Pane::Shelves,
        shelves: ShelvesSession {
            expanded: expanded.iter().map(|s| name(s)).collect(),
            cursor,
        },
        ..Session::default()
    }
}

fn audition_restored() -> Settings {
    Settings {
        audition_restored: true,
        ..Settings::default()
    }
}

/// Shelves-pane rows as names, members indented by two spaces and marked `!` when missing.
fn shelf_rows(h: &H) -> Vec<String> {
    h.view()
        .shelves
        .rows
        .iter()
        .map(|row| match row {
            ShelfRow::Shelf { name, .. } => name.clone(),
            ShelfRow::Member { name, missing } => {
                format!("  {name}{}", if *missing { "!" } else { "" })
            }
        })
        .collect()
}

fn stored(h: &H) -> Session {
    h.stored_session().expect("a session for the root")
}

#[test]
fn close_saves_the_tree_the_shelves_pane_and_the_focus() {
    let set = shelf_set(&[("One", &["loop.wav", "drums/snare.wav"]), ("Two", &[])]);
    let mut h = setup(LIBRARY).shelves(set).build();
    h.cursor_to("drums");
    h.act(Action::Activate);
    h.tick();
    h.cursor_to("kicks");
    h.act(Action::Activate);
    h.tick();
    h.cursor_to("kick_02.wav");
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);

    h.close();

    let expected = Session {
        focus: Pane::Shelves,
        tree: TreeSession {
            expanded: vec![path("drums"), path("drums/kicks")],
            cursor: Some(path("drums/kicks/kick_02.wav")),
            sort: Default::default(),
        },
        shelves: ShelvesSession {
            expanded: vec![name("One")],
            cursor: Some(ShelfCursor::Member(name("One"), path("loop.wav"))),
        },
    };
    assert_eq!(stored(&h), expected);
    assert_eq!(
        h.session_saves().last(),
        Some(&expected),
        "close saves the current session slice"
    );

    h.close();
    assert_eq!(stored(&h), expected, "closing again saves the same session");
}

#[test]
fn a_fresh_root_saves_the_first_row_and_no_expanded_directories() {
    let mut h = setup(LIBRARY).build();
    h.close();
    assert_eq!(
        stored(&h),
        Session {
            focus: Pane::Tree,
            tree: TreeSession {
                expanded: vec![],
                cursor: Some(path("drums")),
                sort: Default::default(),
            },
            shelves: ShelvesSession::default(),
        }
    );
}

#[test]
fn nested_directories_restore_whatever_order_their_listings_arrive_in() {
    let orders: [[&str; 3]; 4] = [
        ["", "drums", "drums/kicks"],
        ["drums/kicks", "drums", ""],
        ["drums", "drums/kicks", ""],
        ["drums/kicks", "", "drums"],
    ];
    for order in orders {
        let mut h = setup(LIBRARY)
            .session(tree_session(
                &["drums", "drums/kicks"],
                Some("drums/kicks/kick_02.wav"),
            ))
            .hold_listings()
            .build();
        assert_eq!(
            h.held(),
            [path(""), path("drums"), path("drums/kicks")],
            "the root and every saved directory are listed at once"
        );
        for dir in order {
            h.release(dir);
        }
        assert_eq!(h.tree(), FULL_TREE, "order {order:?}");
        assert_eq!(h.cursor_name(), "kick_02.wav", "order {order:?}");
        assert!(
            h.view().tree.rows.iter().all(|r| !r.loading),
            "order {order:?}"
        );
    }
}

#[test]
fn startup_scan_precedes_root_and_restored_listings() {
    let h = setup(LIBRARY)
        .session(tree_session(
            &["drums", "drums/kicks"],
            Some("drums/kicks/kick_02.wav"),
        ))
        .hold_listings()
        .build();

    assert_eq!(
        h.library_calls(),
        [
            LibraryCall::Scan(path("")),
            LibraryCall::List(path("")),
            LibraryCall::List(path("drums")),
            LibraryCall::List(path("drums/kicks")),
        ]
    );
    assert_eq!(h.held(), [path(""), path("drums"), path("drums/kicks")]);
}

#[test]
fn index_events_do_not_settle_restore_or_trigger_audition() {
    let mut h = setup(LIBRARY)
        .settings(audition_restored())
        .session(tree_session(
            &["drums", "drums/kicks"],
            Some("drums/kicks/kick_02.wav"),
        ))
        .hold_listings()
        .scan_script([scan_status(1, ScanCoverage::Building)])
        .build();
    let before = h.view().tree.clone();
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: IndexStatus {
            directories: 8,
            files: 5,
            ..scan_status(1, ScanCoverage::Complete)
        },
    });

    assert!(h.tick());
    assert_eq!(
        without_folder_tempo(h.view().tree.clone()),
        without_folder_tempo(before),
        "restore and loading rows are untouched"
    );
    assert_eq!(h.view().index_status.as_ref().unwrap().directories, 8);
    assert!(h.loads().is_empty());
    assert!(h.analysis.requests().is_empty());

    h.release("");
    h.press(Key::Down);
    let user_cursor = h.cursor_name();
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(2, ScanCoverage::Building),
    });
    h.release("drums");
    h.release("drums/kicks");
    assert_eq!(h.cursor_name(), user_cursor, "the user's move still wins");
    assert!(h.loads().is_empty());
    assert!(h.analysis.requests().is_empty());
}

#[test]
fn index_status_coexists_with_a_transient_startup_warning() {
    let mut h = setup(LIBRARY)
        .session_error(StoreError::Io(std::io::Error::other("denied")))
        .scan_script([scan_status(1, ScanCoverage::Building)])
        .build();
    let warning = h.status_text();
    let tree_before = h.view().tree.clone();
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: IndexStatus {
            directories: 9,
            files: 4,
            ..scan_status(1, ScanCoverage::Complete)
        },
    });

    assert!(h.tick());
    assert_eq!(h.status_text(), warning);
    assert_eq!(
        without_folder_tempo(h.view().tree.clone()),
        without_folder_tempo(tree_before)
    );
    let index = h.view().index_status.clone().unwrap();
    assert_eq!(index.coverage, ScanCoverage::Complete);
    assert_eq!(index.directories, 9);
    assert_eq!(index.files, 4);
}

#[test]
fn the_cursor_waits_for_its_row_before_moving() {
    let mut h = setup(LIBRARY)
        .session(tree_session(
            &["drums", "drums/kicks"],
            Some("drums/kicks/kick_02.wav"),
        ))
        .hold_listings()
        .build();
    h.release("");
    h.release("drums");
    assert_eq!(h.cursor_name(), "drums", "kicks is still loading");
    assert!(h.view().tree.rows[1].loading);
    h.release("drums/kicks");
    assert_eq!(h.cursor_name(), "kick_02.wav");
}

#[test]
fn saved_directories_that_vanished_or_lie_outside_the_root_are_dropped_silently() {
    let session = Session {
        tree: TreeSession {
            expanded: vec![path("drums"), path("gone"), "/elsewhere/dir".into()],
            cursor: None,
            sort: Default::default(),
        },
        ..Session::default()
    };
    let h = setup(LIBRARY).missing("gone").session(session).build();
    assert_eq!(h.library.requests(), [path(""), path("drums")]);
    assert_eq!(
        h.tree(),
        ["drums/", "  kicks/", "  snare.wav", "synths/", "loop.wav"]
    );
    assert_eq!(h.view().tree.cursor, Some(0));
    assert_eq!(h.view().status, None, "no warning for a vanished directory");
}

#[test]
fn a_vanished_cursor_file_puts_the_cursor_on_its_nearest_visible_ancestor() {
    let h = setup(LIBRARY)
        .session(tree_session(
            &["drums", "drums/kicks"],
            Some("drums/kicks/kick_03.wav"),
        ))
        .build();
    assert_eq!(h.tree(), FULL_TREE);
    assert_eq!(h.cursor_name(), "kicks");

    let h = setup(LIBRARY)
        .missing("drums/old")
        .session(tree_session(
            &["drums", "drums/old"],
            Some("drums/old/x.wav"),
        ))
        .build();
    assert_eq!(
        h.cursor_name(),
        "drums",
        "the cursor's directory vanished too"
    );

    let h = setup(LIBRARY)
        .session(tree_session(&[], Some("gone.wav")))
        .build();
    assert_eq!(
        h.view().tree.cursor,
        Some(0),
        "no visible ancestor keeps the first row"
    );
}

#[test]
fn moving_the_cursor_before_the_listings_finish_cancels_the_restore() {
    let mut h = setup(LIBRARY)
        .session(tree_session(
            &["drums", "drums/kicks"],
            Some("drums/kicks/kick_02.wav"),
        ))
        .hold_listings()
        .build();
    h.release("");
    h.press(Key::Down);
    assert_eq!(h.cursor_name(), "synths");
    h.release("drums");
    h.release("drums/kicks");
    assert_eq!(h.tree(), FULL_TREE, "the directories still open");
    assert_eq!(h.cursor_name(), "synths", "the user's move wins");
}

#[test]
fn closing_before_the_listings_finish_keeps_the_saved_cursor() {
    let saved = tree_session(&["drums", "drums/kicks"], Some("drums/kicks/kick_02.wav"));
    let mut h = setup(LIBRARY)
        .session(saved.clone())
        .hold_listings()
        .build();
    h.release("");
    h.close();
    assert_eq!(stored(&h), saved);
}

#[test]
fn the_shelves_pane_restores_its_expanded_shelves_and_cursor_row() {
    let set = shelf_set(&[
        ("One", &["loop.wav", "drums/snare.wav"]),
        ("Two", &["synths/pad.wav"]),
    ]);
    let h = setup(LIBRARY)
        .shelves(set)
        .missing("drums/snare.wav")
        .session(shelves_session(
            &["One", "Gone"],
            Some(ShelfCursor::Member(name("One"), path("drums/snare.wav"))),
        ))
        .build();
    assert_eq!(
        shelf_rows(&h),
        ["One", "  loop.wav", "  snare.wav!", "Two"],
        "a missing member keeps its marker"
    );
    assert_eq!(h.view().shelves.cursor, Some(2));
}

#[test]
fn a_shelf_cursor_falls_back_to_its_shelf_then_to_the_first_row() {
    let set = || shelf_set(&[("One", &["loop.wav"]), ("Two", &["synths/pad.wav"])]);
    let h = setup(LIBRARY)
        .shelves(set())
        .session(shelves_session(
            &["Two"],
            Some(ShelfCursor::Member(name("Two"), path("gone.wav"))),
        ))
        .build();
    assert_eq!(shelf_rows(&h), ["One", "Two", "  pad.wav"]);
    assert_eq!(
        h.view().shelves.cursor,
        Some(1),
        "the member left its shelf"
    );

    let h = setup(LIBRARY)
        .shelves(set())
        .session(shelves_session(&[], Some(ShelfCursor::Shelf(name("Gone")))))
        .build();
    assert_eq!(h.view().shelves.cursor, Some(0), "the shelf was deleted");
}

#[test]
fn the_focused_pane_is_restored() {
    let h = setup(LIBRARY).session(shelves_session(&[], None)).build();
    assert_eq!(h.view().focus, Pane::Shelves);
}

#[test]
fn a_restored_cursor_plays_nothing_by_default() {
    let mut h = setup(LIBRARY)
        .session(tree_session(&[], Some("loop.wav")))
        .build();
    assert_eq!(h.cursor_name(), "loop.wav");
    h.settle();
    h.settle();
    assert!(h.loads().is_empty());
}

#[test]
fn audition_restored_auditions_the_restored_tree_file() {
    let mut h = setup(LIBRARY)
        .settings(audition_restored())
        .session(tree_session(&["drums"], Some("drums/snare.wav")))
        .build();
    assert!(h.loads().is_empty(), "debounced like a cursor move");
    h.settle();
    assert_eq!(h.loads(), [path("drums/snare.wav")]);
}

#[test]
fn audition_restored_auditions_the_restored_shelf_member() {
    let set = shelf_set(&[("One", &["loop.wav"])]);
    let mut h = setup(LIBRARY)
        .settings(audition_restored())
        .shelves(set)
        .session(shelves_session(
            &["One"],
            Some(ShelfCursor::Member(name("One"), path("loop.wav"))),
        ))
        .build();
    h.settle();
    assert_eq!(h.loads(), [path("loop.wav")]);
}

#[test]
fn a_tree_restore_settling_under_the_shelves_focus_auditions_nothing_more() {
    let set = shelf_set(&[("One", &["loop.wav"])]);
    let mut session = shelves_session(
        &["One"],
        Some(ShelfCursor::Member(name("One"), path("loop.wav"))),
    );
    session.tree = TreeSession {
        expanded: vec![path("drums")],
        cursor: Some(path("drums/snare.wav")),
        sort: Default::default(),
    };
    let mut h = setup(LIBRARY)
        .settings(audition_restored())
        .shelves(set)
        .session(session)
        .hold_listings()
        .build();
    h.settle();
    assert_eq!(h.loads(), [path("loop.wav")]);
    h.release("");
    h.release("drums");
    assert_eq!(h.cursor_name(), "snare.wav");
    h.settle();
    assert_eq!(h.loads(), [path("loop.wav")], "loaded once");
}

#[test]
fn an_unreadable_session_store_is_never_written() {
    let mut h = setup(LIBRARY)
        .session_error(StoreError::Io(std::io::Error::other("denied")))
        .build();
    assert!(h.status_text().contains("session"), "{}", h.status_text());
    h.cursor_to("loop.wav");
    h.close();
    assert!(
        h.session_saves().is_empty(),
        "an unreadable store is never saved to"
    );
}

#[test]
fn a_corrupt_session_store_starts_fresh_and_is_written_on_close() {
    let mut h = setup(LIBRARY)
        .session_error(StoreError::Corrupt {
            backup: "/state/state.toml.corrupt-1".into(),
            reason: "bad toml".into(),
        })
        .build();
    assert!(
        h.status_text().contains("state.toml.corrupt-1"),
        "{}",
        h.status_text()
    );
    assert_eq!(h.view().tree.cursor, Some(0));
    h.close();
    assert_eq!(h.session_saves().len(), 1);
    assert_eq!(h.flushes(), 1, "close flushes the store");
}

#[test]
fn closing_leaves_other_roots_untouched() {
    let other = tree_session(&[], Some("elsewhere.wav"));
    let other_key = StateKey::RootSession(PathBuf::from("/other"));
    let store = MemStateStore::new().with(
        other_key.clone(),
        toml::Value::try_from(&other).expect("session serializes"),
    );
    let mut h = setup(LIBRARY).state_store(store).build();
    assert_eq!(
        h.view().tree.cursor,
        Some(0),
        "another root's entry is not ours"
    );
    h.close();
    assert_eq!(
        h.state_store
            .stored(&other_key)
            .and_then(|v| v.try_into().ok()),
        Some(other),
        "another root's slice is untouched"
    );
    assert!(
        h.state_store.saves().iter().all(|(key, _)| match key {
            StateKey::RootSession(_) => *key == session_key(),
            StateKey::Shelves | StateKey::Views => true,
            // The frontend's slices, not the core's (ADR-0036).
            StateKey::Layout | StateKey::Waveform => false,
        }),
        "only the test root's session slice is saved"
    );
}

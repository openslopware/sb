mod common;

use common::*;
use sb_core::{
    Action, AdapterEvent, AppHandle, EntryKind, FolderTempo, IndexStatus, Key, Level, Pane,
    ScanCoverage,
};

const LIBRARY: &[&str] = &[
    "drums/kicks/kick_01.wav",
    "drums/kicks/kick_02.wav",
    "drums/snare.wav",
    "synths/pad.wav",
    "loop.wav",
    "one.wav",
];

#[test]
fn startup_lists_the_root_and_puts_the_cursor_on_the_first_row() {
    let h = setup(LIBRARY).build();
    assert_eq!(h.library.requests(), [path("")]);
    assert_eq!(h.view().root, path(""));
    assert_eq!(h.tree(), ["drums/", "synths/", "loop.wav", "one.wav"]);
    assert_eq!(h.view().tree.cursor, Some(0));
    assert_eq!(h.view().focus, Pane::Tree);
    assert!(h.loads().is_empty(), "nothing plays at startup");
}

#[test]
fn a_root_that_cannot_be_listed_starts_empty_with_an_error() {
    let mut h = setup(&[]).root_error("permission denied").build();
    assert!(h.tree().is_empty());
    assert_eq!(h.view().tree.cursor, None);
    let status = h.view().status.clone().expect("status");
    assert_eq!(status.level, Level::Error);
    assert!(status.text.contains("permission denied"), "{}", status.text);
    h.press(Key::Down);
    h.press(Key::Enter);
    assert_eq!(
        h.view().tree.cursor,
        None,
        "moving in an empty tree is a no-op"
    );
}

#[test]
fn expand_lists_lazily_and_shows_a_loading_row_until_the_listing_arrives() {
    let mut h = setup(LIBRARY).build();
    h.press(Key::Enter);
    let drums = &h.view().tree.rows[0];
    assert!(
        drums.expanded && drums.loading,
        "expanded and loading before the listing"
    );
    assert_eq!(h.library.requests(), [path(""), path("drums")]);
    h.tick();
    assert!(!h.view().tree.rows[0].loading);
    assert_eq!(
        h.tree(),
        [
            "drums/",
            "  kicks/",
            "  snare.wav",
            "synths/",
            "loop.wav",
            "one.wav"
        ]
    );
    h.press(Key::Enter);
    h.tick();
    assert_eq!(
        h.tree(),
        ["drums/", "synths/", "loop.wav", "one.wav"],
        "collapse"
    );
    h.press(Key::Enter);
    assert_eq!(
        h.library.requests().len(),
        2,
        "a listed directory is not listed again"
    );
    assert_eq!(
        h.tree().len(),
        6,
        "re-expanding shows the cached listing at once"
    );
}

#[test]
fn nested_expansion_indents_children() {
    let mut h = setup(LIBRARY).build();
    h.ch('l');
    h.tick();
    h.press(Key::Down);
    h.ch('l');
    h.tick();
    assert_eq!(
        h.tree(),
        [
            "drums/",
            "  kicks/",
            "    kick_01.wav",
            "    kick_02.wav",
            "  snare.wav",
            "synths/",
            "loop.wav",
            "one.wav"
        ]
    );
}

#[test]
fn the_cursor_stays_on_its_row_when_rows_are_inserted_above_it() {
    let mut h = setup(LIBRARY).build();
    h.press(Key::Enter);
    h.press(Key::Down);
    h.press(Key::Down);
    assert_eq!(h.cursor_name(), "loop.wav");
    h.tick();
    assert_eq!(h.cursor_name(), "loop.wav");
    assert_eq!(h.view().tree.cursor, Some(4));
}

#[test]
fn collapsing_while_loading_hides_the_listing_when_it_arrives() {
    let mut h = setup(LIBRARY).build();
    h.press(Key::Enter);
    h.press(Key::Enter);
    h.tick();
    assert_eq!(h.tree(), ["drums/", "synths/", "loop.wav", "one.wav"]);
    h.press(Key::Enter);
    assert_eq!(h.tree().len(), 6);
    assert_eq!(h.library.requests().len(), 2);
}

#[test]
fn backspace_collapses_an_expanded_directory_or_jumps_to_the_parent() {
    let mut h = setup(LIBRARY).build();
    h.press(Key::Enter);
    h.tick();
    h.press(Key::Down);
    h.press(Key::Enter);
    h.tick();
    h.press(Key::Down);
    assert_eq!(h.cursor_name(), "kick_01.wav");
    h.press(Key::Backspace);
    assert_eq!(h.cursor_name(), "kicks", "file: jump to the parent");
    h.press(Key::Backspace);
    assert_eq!(h.cursor_name(), "kicks", "expanded dir: collapse in place");
    assert_eq!(h.tree().len(), 6);
    h.press(Key::Backspace);
    assert_eq!(
        h.cursor_name(),
        "drums",
        "collapsed dir: jump to the parent"
    );
    h.press(Key::Backspace);
    assert_eq!(h.tree(), ["drums/", "synths/", "loop.wav", "one.wav"]);
    h.press(Key::Backspace);
    assert_eq!(h.cursor_name(), "drums", "top level: nothing above");
    let before = h.tree();
    h.ch('h');
    assert_eq!(h.tree(), before, "h is reserved for the frontend hold key");
}

#[test]
fn up_down_home_end_and_vim_keys_move_and_clamp() {
    let mut h = setup(LIBRARY).build();
    h.press(Key::Up);
    assert_eq!(h.view().tree.cursor, Some(0), "clamped at the top");
    h.ch('j');
    h.ch('j');
    assert_eq!(h.view().tree.cursor, Some(2));
    h.ch('k');
    assert_eq!(h.view().tree.cursor, Some(1));
    h.press(Key::End);
    assert_eq!(h.view().tree.cursor, Some(3));
    h.press(Key::Down);
    assert_eq!(h.view().tree.cursor, Some(3), "clamped at the bottom");
    h.press(Key::Home);
    assert_eq!(h.view().tree.cursor, Some(0));
    h.ch('G');
    assert_eq!(h.view().tree.cursor, Some(3));
    h.ch('g');
    assert_eq!(h.view().tree.cursor, Some(0));
}

#[test]
fn page_keys_move_by_the_page_size_the_frontend_reports() {
    let files: Vec<&'static str> = (0..30)
        .map(|i| &*Box::leak(format!("f{i:02}.wav").into_boxed_str()))
        .collect();
    let mut h = setup(&files).build();
    h.act(Action::SetPageSize(7));
    h.press(Key::PageDown);
    assert_eq!(h.view().tree.cursor, Some(7));
    h.press(Key::PageDown);
    assert_eq!(h.view().tree.cursor, Some(14));
    h.press(Key::PageUp);
    assert_eq!(h.view().tree.cursor, Some(7));
    for _ in 0..5 {
        h.press(Key::PageDown);
    }
    assert_eq!(h.view().tree.cursor, Some(29), "clamped");
    h.act(Action::SetPageSize(0));
    h.press(Key::PageUp);
    assert_eq!(
        h.view().tree.cursor,
        Some(28),
        "page size is at least one row"
    );
}

#[test]
fn select_row_moves_the_cursor_of_the_given_pane() {
    let mut h = setup(LIBRARY).build();
    h.act(Action::SelectRow {
        pane: Pane::Tree,
        index: 3,
    });
    assert_eq!(h.cursor_name(), "one.wav");
    h.act(Action::SelectRow {
        pane: Pane::Tree,
        index: 99,
    });
    assert_eq!(h.cursor_name(), "one.wav", "clamped to the last row");
}

#[test]
fn a_directory_that_fails_to_list_reports_an_error_and_collapses() {
    let mut h = setup(LIBRARY).build();
    h.library.insert_error(path("drums"), "permission denied");
    h.press(Key::Enter);
    h.tick();
    let status = h.view().status.clone().expect("status");
    assert_eq!(status.level, Level::Error);
    assert!(status.text.contains("permission denied"), "{}", status.text);
    let drums = &h.view().tree.rows[0];
    assert!(!drums.expanded && !drums.loading);
    h.press(Key::Enter);
    assert_eq!(h.library.requests().len(), 3, "a failed listing is retried");
}

#[test]
fn tree_rows_show_the_shelves_a_file_sits_on() {
    let shelves = shelf_set(&[("Loops", &["loop.wav"]), ("Keep", &["loop.wav", "one.wav"])]);
    let h = setup(LIBRARY).shelves(shelves).build();
    let rows = &h.view().tree.rows;
    assert_eq!(rows[2].shelves, ["Loops", "Keep"]);
    assert_eq!(rows[3].shelves, ["Keep"]);
    assert!(rows[0].shelves.is_empty());
}

#[test]
fn tab_cycles_focus_through_the_visible_panes() {
    let mut h = setup(LIBRARY).build();
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Shelves);
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Tempo);
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Tree);
}

#[test]
fn tick_reports_whether_the_view_changed() {
    let mut h = setup(LIBRARY).build();
    assert!(!h.tick(), "nothing pending");
    h.press(Key::Enter);
    assert!(h.tick(), "listing arrived");
    assert!(!h.app.should_quit());
}

#[test]
fn startup_scans_before_listing_the_root() {
    let h = setup(LIBRARY).build();
    assert_eq!(
        h.library_calls(),
        [LibraryCall::Scan(path("")), LibraryCall::List(path("")),]
    );
    assert_eq!(h.library.scan_requests(), [path("")]);
    let status = h.view().index_status.clone().expect("startup scan status");
    assert_eq!(status.root, path(""));
    assert_eq!(status.generation, 1);
    assert_eq!(status.coverage, ScanCoverage::Complete);
    assert_eq!(status.directories, 4);
    assert_eq!(status.files, 6);
    assert_eq!(status.errors, 0);
}

#[test]
fn index_status_events_update_status_and_folder_availability() {
    let mut h = setup(LIBRARY).build();
    let before = h.view().clone();
    let status = IndexStatus {
        generation: 2,
        directories: 7,
        ..scan_status(2, ScanCoverage::Building)
    };
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: status.clone(),
    });

    assert!(h.tick());
    let mut expected = before;
    expected.index_status = Some(status);
    for row in &mut expected.tree.rows {
        if row.kind == EntryKind::Dir {
            row.folder_tempo = Some(FolderTempo::Indexing);
        }
    }
    assert_eq!(h.view(), &expected);
}

#[test]
fn stale_index_statuses_and_other_roots_are_ignored() {
    let mut h = setup(LIBRARY).build();
    for status in [
        scan_status(0, ScanCoverage::Building),
        IndexStatus {
            root: "/other".into(),
            ..scan_status(2, ScanCoverage::Building)
        },
    ] {
        let before = h.view().clone();
        h.sink.emit(AdapterEvent::IndexStatusChanged { status });
        assert!(!h.tick());
        assert_eq!(h.view(), &before);
    }

    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(2, ScanCoverage::Building),
    });
    assert!(h.tick());
    assert_eq!(
        h.view().index_status.as_ref().map(|s| s.generation),
        Some(2)
    );
    let before = h.view().clone();
    h.sink.emit(AdapterEvent::IndexStatusChanged {
        status: scan_status(1, ScanCoverage::Complete),
    });
    assert!(!h.tick());
    assert_eq!(h.view(), &before);
}

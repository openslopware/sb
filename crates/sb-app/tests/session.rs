//! Export, persistence, startup, help and quitting.

mod common;

use std::path::PathBuf;

use common::*;
use sb_core::{
    Action, AdapterEvent, AppHandle, ExportFailure, ExportJob, ExportReport, Key, Level, Settings,
    ShelfItem, StoreError,
};

const FILES: &[&str] = &["a.wav", "b.wav"];

#[test]
fn e_exports_the_shelf_under_the_cursor_into_its_own_directory() {
    let set = shelf_set(&[("One", &["a.wav"]), ("../Two", &["a.wav", "b.wav"])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.press(Key::Down);
    h.ch('E');
    assert_eq!(
        h.exporter.jobs(),
        [ExportJob {
            shelf: name("../Two"),
            items: vec![
                ShelfItem::whole_file(path("a.wav")),
                ShelfItem::whole_file(path("b.wav"))
            ],
            target_dir: PathBuf::from(EXPORT_ROOT).join("___Two"),
        }]
    );
}

#[test]
fn e_on_a_member_exports_its_shelf() {
    let set = shelf_set(&[("One", &["a.wav"])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.ch('E');
    assert_eq!(h.exporter.jobs().len(), 1);
    assert_eq!(h.exporter.jobs()[0].shelf, name("One"));
}

#[test]
fn export_progress_and_report_go_to_the_status_line() {
    let set = shelf_set(&[("One", &["a.wav", "b.wav"])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.ch('E');
    h.sink.emit(AdapterEvent::ExportProgress {
        shelf: name("One"),
        done: 1,
        total: 2,
    });
    h.tick();
    assert!(h.status_text().contains("1/2"), "{}", h.status_text());
    h.sink.emit(AdapterEvent::ExportDone {
        shelf: name("One"),
        report: ExportReport {
            copied: 1,
            skipped: 0,
            failed: vec![ExportFailure {
                source: path("b.wav"),
                reason: "no such file".into(),
            }],
        },
    });
    h.tick();
    let status = h.view().status.clone().unwrap();
    assert_eq!(status.level, Level::Warn, "a failure makes it a warning");
    for part in [
        "One",
        "1 copied",
        "0 skipped",
        "1 failed",
        "b.wav",
        "no such file",
    ] {
        assert!(status.text.contains(part), "{part:?} in {}", status.text);
    }
}

#[test]
fn a_clean_export_reports_at_info_level() {
    let set = shelf_set(&[("One", &["a.wav", "b.wav"])]);
    let mut h = setup(FILES).shelves(set).build();
    h.exporter.set_auto_complete(true);
    h.press(Key::Tab);
    h.ch('E');
    h.tick();
    let status = h.view().status.clone().unwrap();
    assert_eq!(status.level, Level::Info);
    assert!(status.text.contains("2 copied"), "{}", status.text);
}

#[test]
fn an_empty_shelf_is_not_exported() {
    let set = shelf_set(&[("Empty", &[])]);
    let mut h = setup(FILES).shelves(set).build();
    h.press(Key::Tab);
    h.ch('E');
    assert!(h.exporter.jobs().is_empty());
    assert!(h.status_text().contains("Empty"), "{}", h.status_text());
}

#[test]
fn a_corrupt_shelf_store_starts_empty_with_a_warning() {
    let corrupt = StoreError::Corrupt {
        backup: "/data/shelves.json.corrupt-1".into(),
        reason: "bad json".into(),
    };
    let mut h = setup(FILES).shelves_result(Err(corrupt)).build();
    assert_eq!(h.tree(), ["a.wav", "b.wav"], "the app still starts");
    assert!(h.view().shelves.rows.is_empty());
    let status = h.view().status.clone().expect("warning");
    assert_eq!(status.level, Level::Warn);
    assert!(
        status.text.contains("/data/shelves.json.corrupt-1"),
        "{}",
        status.text
    );
    h.ch('s');
    h.text("Fresh");
    h.press(Key::Enter);
    assert_eq!(
        h.shelf_store.save_count(),
        1,
        "the backup exists, so saving is safe"
    );
}

#[test]
fn a_corrupt_settings_store_starts_with_defaults_and_a_warning() {
    let corrupt = StoreError::Corrupt {
        backup: "/cfg/config.toml.corrupt-1".into(),
        reason: "bad toml".into(),
    };
    let h = setup(FILES).settings_result(Err(corrupt)).build();
    assert!(h.view().autoplay, "default settings");
    let status = h.view().status.clone().expect("warning");
    assert_eq!(status.level, Level::Warn);
    assert!(
        status.text.contains("config.toml.corrupt-1"),
        "{}",
        status.text
    );
}

#[test]
fn an_invalid_settings_file_is_never_saved_over() {
    let invalid = StoreError::Invalid {
        path: "/cfg/config.toml".into(),
        reason: "line 3, column 7: expected `=`".into(),
    };
    let mut h = setup(FILES).settings_result(Err(invalid)).build();
    assert!(h.view().autoplay, "default settings");
    let status = h.view().status.clone().expect("warning");
    assert_eq!(status.level, Level::Warn);
    assert!(
        status.text.contains("/cfg/config.toml") && status.text.contains("line 3, column 7"),
        "{}",
        status.text
    );
    h.ch('a');
    h.act(Action::Quit);
    assert_eq!(
        h.settings_store.save_count(),
        0,
        "neither the startup root, a change nor quitting writes the file"
    );
}

#[test]
fn settings_are_saved_on_change_and_on_quit_with_the_root() {
    let mut h = setup(FILES).build();
    assert_eq!(
        h.settings_store.stored().last_root,
        Some(path("")),
        "the root is remembered at startup"
    );
    let base = h.settings_store.save_count();
    h.ch('L');
    assert!(h.settings_store.stored().looping);
    h.ch('a');
    assert!(!h.settings_store.stored().autoplay);
    assert_eq!(h.settings_store.save_count(), base + 2);
    h.ch('q');
    assert!(h.app.should_quit());
    assert_eq!(h.settings_store.save_count(), base + 3);
    assert_eq!(
        h.settings_store.stored(),
        Settings {
            looping: true,
            autoplay: false,
            last_root: Some(path("")),
            ..Settings::default()
        }
    );
}

#[test]
fn ctrl_q_quits() {
    let mut h = setup(FILES).build();
    h.ctrl('q');
    assert!(h.app.should_quit());
}

#[test]
fn a_quit_request_from_the_host_quits_like_q() {
    let mut h = setup(FILES).build();
    let base = h.settings_store.save_count();
    h.sink.emit(AdapterEvent::QuitRequested);
    h.tick();
    assert!(h.app.should_quit());
    assert_eq!(h.settings_store.save_count(), base + 1);
    h.close();
    assert_eq!(h.session_saves().len(), 1);
    assert_eq!(h.flushes(), 1, "close flushes the state store");
}

#[test]
fn a_cursor_move_saves_the_session_slice_without_closing() {
    let mut h = setup(FILES).build();
    assert!(
        h.session_saves().is_empty(),
        "nothing is saved before the first change"
    );
    h.press(Key::Down);
    let saves = h.session_saves();
    assert_eq!(saves.len(), 1, "one slice save per cursor move");
    assert_eq!(saves[0].tree.cursor, Some(path("b.wav")));
    assert_eq!(saves[0].focus, sb_core::Pane::Tree);
    assert_eq!(h.flushes(), 0, "the adapter debounces the disk write");
}

#[test]
fn expand_collapse_and_focus_changes_save_the_session_slice() {
    let mut h = setup(&["dir/x.wav", "dir/y.wav", "z.wav"]).build();
    h.act(Action::Activate);
    h.tick();
    let saves = h.session_saves();
    assert_eq!(saves.len(), 1, "expanding the directory saves");
    assert_eq!(saves[0].tree.expanded, [path("dir")]);

    h.press(Key::Down);
    h.press(Key::Tab);
    let saves = h.session_saves();
    assert_eq!(saves.len(), 3, "the cursor move and the focus change save");
    assert_eq!(saves[1].tree.cursor, Some(path("dir/x.wav")));
    assert_eq!(saves[2].focus, sb_core::Pane::Shelves);

    h.press(Key::Backspace);
    assert_eq!(
        h.session_saves().len(),
        3,
        "Backspace with no shelves changes nothing"
    );

    h.close();
    assert_eq!(h.session_saves().len(), 4, "close saves the session slice");
    assert_eq!(h.flushes(), 1);
}

#[test]
fn actions_that_change_no_session_state_save_nothing() {
    let mut h = setup(FILES).build();
    h.ch('?');
    h.ch('?');
    h.ch('L');
    assert!(
        h.session_saves().is_empty(),
        "help and settings toggles leave the session untouched"
    );
}

#[test]
fn help_lists_the_bindings_of_the_focused_pane_and_the_global_ones() {
    let mut h = setup(FILES).build();
    h.ch('?');
    let keys = |h: &H| -> Vec<String> {
        h.view()
            .help
            .clone()
            .expect("help open")
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    };
    let tree = keys(&h);
    for k in ["Space", "Shift+Right", "Down, j", "s", "S", "?"] {
        assert!(tree.contains(&k.to_string()), "{k} in {tree:?}");
    }
    assert!(!tree.contains(&"E".to_string()), "no shelves-pane keys");
    // The tempo pane is visible by default, so its global-while-visible keys are listed
    // (ADR-0047 amendment).
    for k in ["Ctrl+a", "Ctrl+Enter"] {
        assert!(tree.contains(&k.to_string()), "{k} in {tree:?}");
    }
    assert_eq!(h.view().modal, None, "help is not a picker or confirm");
    h.press(Key::Tab);
    assert_eq!(keys(&h), tree, "help takes all input");
    h.press(Key::Esc);
    assert_eq!(h.view().help, None);
    assert!(h.player.calls().is_empty(), "Esc closed help, no stop");
    h.press(Key::Tab);
    h.ch('?');
    let shelves = keys(&h);
    assert!(shelves.contains(&"E".to_string()), "{shelves:?}");
    assert!(!shelves.contains(&"S".to_string()));
    h.ch('?');
    assert_eq!(h.view().help, None, "? toggles");
}

/// The open help overlay's `(keys, description)` rows.
fn help_rows(h: &H) -> Vec<(String, String)> {
    h.view().help.clone().expect("help open")
}

#[test]
fn help_lists_the_global_tempo_keys_only_while_the_pane_is_visible() {
    let mut h = setup(FILES).build();
    // Tree focused, tempo pane visible: flag, apply and the unfocused tap key appear.
    h.ch('?');
    let rows = help_rows(&h);
    assert!(rows.iter().any(|(k, _)| k == "Ctrl+a"), "{rows:?}");
    assert!(rows.iter().any(|(k, _)| k == "Ctrl+Enter"), "{rows:?}");
    assert!(
        rows.iter().any(|(k, d)| k == "t" && d == "tap the beat"),
        "the visible-unfocused tap row: {rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|(_, d)| d == "tap the beat").count(),
        1,
        "no duplicate tap row: {rows:?}"
    );
    h.press(Key::Esc);
    // Tempo focused: the pane context's own tap row, still exactly one.
    h.act(Action::OpenTapTempo);
    h.ch('?');
    let rows = help_rows(&h);
    assert_eq!(
        rows.iter().filter(|(_, d)| d == "tap the beat").count(),
        1,
        "the focused pane context's tap row, no duplicate: {rows:?}"
    );
    assert!(rows.iter().any(|(k, _)| k == "Ctrl+Enter"), "{rows:?}");
    h.press(Key::Esc);
    // Pane hidden: no global tempo rows.
    h.ch('p');
    h.ch('?');
    let rows = help_rows(&h);
    assert!(
        !rows.iter().any(|(k, _)| k == "Ctrl+a" || k == "Ctrl+Enter"),
        "no tempo rows while hidden: {rows:?}"
    );
}

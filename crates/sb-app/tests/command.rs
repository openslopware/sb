//! The status-bar command entry (ADR-0048): opening, typing, completion, execution and the
//! folder sort commands.

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::*;
use sb_core::{
    Action, AppHandle, DirEntry, EntryKind, EntryTimes, FolderSort, Key, Level, Pane, PlayState,
    Session, TreeSession,
};

fn dir_entry(rel: &str, kind: EntryKind, secs: Option<u64>) -> DirEntry {
    let path = path(rel);
    let time = secs.map(|s| UNIX_EPOCH + Duration::from_secs(s));
    DirEntry {
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        path,
        kind,
        times: EntryTimes {
            modified: time,
            created: time,
            changed: time,
        },
    }
}

/// Answers the held root listing with the directories `a` (100s), `b` (300s), `c` (200s) in
/// adapter order, then the file `top.wav`.
fn release_timed_root(h: &mut H) {
    h.library.insert_dir(
        path(""),
        vec![
            dir_entry("a", EntryKind::Dir, Some(100)),
            dir_entry("b", EntryKind::Dir, Some(300)),
            dir_entry("c", EntryKind::Dir, Some(200)),
            dir_entry("top.wav", EntryKind::File, Some(50)),
        ],
    );
    h.release("");
}

/// Types a command into the entry and runs it with Enter.
fn run(h: &mut H, command: &str) {
    h.ch(':');
    h.text(command);
    h.press(Key::Enter);
}

#[test]
fn colon_opens_the_entry_typing_goes_to_it_and_esc_cancels() {
    let mut h = setup(&["a.wav"]).build();
    assert!(!h.view().command.focused);
    assert!(h.view().command_hints.is_empty());

    h.ch(':');
    assert!(h.view().command.focused);
    assert_eq!(h.view().command.text, "");
    assert_eq!(
        h.view().command_hints.len(),
        17,
        "an empty text offers every command: {:?}",
        h.view().command_hints
    );

    h.text("sort-folders-by-m");
    assert_eq!(h.view().command.text, "sort-folders-by-m");
    assert_eq!(
        h.view()
            .command_hints
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["sort-folders-by-mtime"],
        "the hints follow the text"
    );

    h.press(Key::Esc);
    assert!(!h.view().command.focused);
    assert_eq!(h.view().command.text, "", "Esc clears the text");
    assert!(h.view().command_hints.is_empty());
}

#[test]
fn the_entry_and_the_search_input_are_mutually_exclusive() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    assert!(h.view().command.focused);
    h.act(Action::FocusSearch);
    assert!(
        !h.view().command.focused,
        "focusing search closes the entry"
    );
    assert!(h.view().search.focused);
    h.act(Action::FocusCommand);
    assert!(h.view().command.focused);
    assert!(!h.view().search.focused, "opening the entry leaves search");
}

#[test]
fn backspace_edits_the_text() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    h.text("pla");
    h.press(Key::Backspace);
    assert_eq!(h.view().command.text, "pl");
}

#[test]
fn enter_runs_a_sort_command_reorders_the_tree_and_persists_the_mode() {
    let mut h = setup(&["a/kick.wav"]).hold_listings().build();
    release_timed_root(&mut h);
    assert_eq!(h.tree(), ["a/", "b/", "c/", "top.wav"]);

    run(&mut h, "sort-folders-by-mtime");
    assert!(!h.view().command.focused, "a run command closes the entry");
    assert_eq!(h.view().command.text, "");
    assert_eq!(h.tree(), ["b/", "c/", "a/", "top.wav"], "newest first");
    assert_eq!(
        h.status_text(),
        "folders by modification time, newest first"
    );
    assert_eq!(
        h.stored_session().unwrap().tree.sort,
        FolderSort::Mtime,
        "the mode rides the session slice"
    );

    run(&mut h, "sort-folders-by-iname");
    assert_eq!(
        h.tree(),
        ["a/", "b/", "c/", "top.wav"],
        "switching back restores the adapter's order"
    );
}

#[test]
fn a_restored_sort_orders_the_tree_from_startup() {
    let session = Session {
        tree: TreeSession {
            sort: FolderSort::Ctime,
            ..TreeSession::default()
        },
        ..Session::default()
    };
    let mut h = setup(&["a/kick.wav"])
        .session(session)
        .hold_listings()
        .build();
    release_timed_root(&mut h);
    assert_eq!(
        h.tree(),
        ["b/", "c/", "a/", "top.wav"],
        "the restored mode applies to the first listing"
    );
}

#[test]
fn an_unknown_command_keeps_the_entry_open_and_warns() {
    let mut h = setup(&["a.wav"]).build();
    run(&mut h, "sort-folders-by-nope");
    assert!(h.view().command.focused, "a typo stays open for correction");
    assert_eq!(h.view().command.text, "sort-folders-by-nope");
    let status = h.view().status.as_ref().unwrap();
    assert_eq!(status.level, Level::Warn);
    assert_eq!(status.text, "unknown command: sort-folders-by-nope");
}

#[test]
fn tab_completes_unique_prefixes_and_leaves_ambiguous_ones() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    h.text("sort-folders-by-m");
    h.press(Key::Tab);
    assert_eq!(h.view().command.text, "sort-folders-by-mtime");

    h.press(Key::Backspace);
    h.press(Key::Backspace);
    h.press(Key::Backspace);
    h.press(Key::Backspace);
    h.press(Key::Backspace);
    assert_eq!(h.view().command.text, "sort-folders-by-");
    h.press(Key::Tab);
    assert_eq!(
        h.view().command.text,
        "sort-folders-by-",
        "four candidates share no longer prefix"
    );

    h.text("zzz");
    h.press(Key::Tab);
    assert_eq!(
        h.view().command.text,
        "sort-folders-by-zzz",
        "no match, no change"
    );
}

#[test]
fn toggle_commands_dispatch_like_their_status_pills() {
    let mut h = setup(&["a.wav"]).build();
    run(&mut h, "toggle-files");
    assert!(!h.view().tree_visible);
    assert!(!h.stored_views().unwrap().tree);
    run(&mut h, "toggle-files");
    assert!(h.view().tree_visible);

    run(&mut h, "toggle-loop");
    assert!(h.view().looping);
    run(&mut h, "cycle-hold-width");
    assert_ne!(h.view().hold, sb_core::HoldWidth::default());
}

#[test]
fn play_and_pause_resolve_against_the_transport() {
    let mut h = setup(&["a.wav"]).build();
    h.play("a.wav");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );

    run(&mut h, "pause");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Paused
    );
    run(&mut h, "pause");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Paused,
        "pause while paused does not toggle back"
    );

    run(&mut h, "play");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing
    );
    run(&mut h, "play");
    assert_eq!(
        h.view().now_playing.as_ref().unwrap().state,
        PlayState::Playing,
        "play while playing does not toggle to pause"
    );
}

#[test]
fn a_click_on_a_row_leaves_the_command_entry() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    assert!(h.view().command.focused);
    h.act(Action::SelectRow {
        pane: Pane::Tree,
        index: 0,
    });
    assert!(!h.view().command.focused);
}

#[test]
fn the_colon_key_is_bound_globally_and_the_entry_context_takes_the_editing_keys() {
    let mut h = setup(&["a.wav"]).build();
    // The keymap resolves `:` from Global in every browsing context.
    h.ch(':');
    assert!(h.view().command.focused);
    // Character keys stay free in the entry context: they arrive as text, not actions.
    h.ch('q');
    assert!(h.view().command.focused, "q typed, not quit");
    assert!(!h.app.should_quit());
}

#[test]
fn typing_focuses_the_first_match_and_the_cursor_keys_move_the_highlight() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "an empty text offers every command, first highlighted"
    );

    h.text("toggle-");
    assert_eq!(h.view().command_hints.len(), 8);
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "typing focuses the first match (ADR-0051)"
    );

    h.press(Key::Down);
    assert_eq!(h.view().command_selected, Some(1));
    h.press(Key::Up);
    assert_eq!(h.view().command_selected, Some(0));
    h.press(Key::Up);
    assert_eq!(
        h.view().command_selected,
        Some(7),
        "up from the first candidate wraps to the last"
    );
    h.press(Key::Down);
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "down from the last wraps to the first"
    );

    // Enter runs the highlighted candidate, not the typed prefix.
    h.press(Key::Down);
    h.press(Key::Enter);
    assert!(!h.view().command.focused);
    assert!(
        !h.view().shelves_visible,
        "the highlighted toggle-shelves ran"
    );
    assert!(
        h.view().tree_visible,
        "the typed prefix alone is not a command"
    );
}

#[test]
fn editing_the_text_moves_the_highlight_to_the_first_match() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    h.text("toggle-t");
    assert_eq!(
        h.view()
            .command_hints
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["toggle-tempo"]
    );
    assert_eq!(h.view().command_selected, Some(0));

    h.press(Key::Down);
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "one candidate, wraps to itself"
    );
    h.text("empo");
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "typing keeps the focus on the first match"
    );
    h.press(Key::Backspace);
    h.press(Key::Backspace);
    h.press(Key::Backspace);
    h.press(Key::Backspace);
    assert_eq!(h.view().command.text, "toggle-t");
    assert_eq!(
        h.view().command_selected,
        Some(0),
        "backspace re-focuses the first match"
    );

    h.text("zzz");
    assert_eq!(
        h.view().command_selected,
        None,
        "no candidates, nothing to highlight"
    );
    h.press(Key::Down);
    assert_eq!(h.view().command_selected, None);
    h.press(Key::Enter);
    assert!(
        h.view().command.focused,
        "an unknown text still keeps the entry open"
    );
}

#[test]
fn substrings_match_and_an_exact_match_ranks_first() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    h.text("she");
    assert_eq!(
        h.view()
            .command_hints
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["toggle-shelves"],
        "a substring in the middle matches (ADR-0051)"
    );
    h.press(Key::Enter);
    assert!(!h.view().shelves_visible, "the substring match ran");

    // Typing a full command name highlights that command, not an earlier command that
    // merely contains it.
    h.ch(':');
    h.text("play");
    assert_eq!(
        h.view().command_hints[0].0,
        "play",
        "the exact match ranks first"
    );
    assert_eq!(h.view().command_selected, Some(0));
}

#[test]
fn the_last_selection_is_remembered_across_reopening() {
    let mut h = setup(&["a.wav"]).build();
    h.ch(':');
    h.press(Key::Down);
    h.press(Key::Down);
    assert_eq!(h.view().command_selected, Some(2));
    assert_eq!(h.view().command_hints[2].0, "sort-folders-by-btime");
    h.press(Key::Esc);
    assert!(!h.view().command.focused);
    assert_eq!(h.view().command_selected, None);

    h.ch(':');
    assert_eq!(
        h.view().command_selected,
        Some(2),
        "reopening highlights the remembered command (ADR-0051)"
    );
    assert_eq!(h.view().command_hints[2].0, "sort-folders-by-btime");

    // An executed command is remembered too.
    h.press(Key::Enter);
    assert!(!h.view().command.focused);
    h.ch(':');
    assert_eq!(
        h.view().command_selected,
        Some(2),
        "the executed command stays remembered"
    );
}

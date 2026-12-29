mod common;

use common::*;
use sb_core::{Key, Pane};

const LIBRARY: &[&str] = &[
    "drums/kick_01.wav",
    "drums/snare.wav",
    "big_KICK.wav",
    "loop.wav",
    "one.wav",
    "sub_kick.wav",
];

/// The matched text of every highlighted row, in row order.
fn highlighted(h: &H) -> Vec<String> {
    h.view()
        .tree
        .rows
        .iter()
        .filter_map(|r| r.matched.clone().map(|m| r.name[m].to_owned()))
        .collect()
}

#[test]
fn slash_focuses_the_input_and_typing_filters_the_loaded_rows_live() {
    let mut h = setup(LIBRARY).disable_scan().build();
    assert_eq!(
        h.tree(),
        [
            "drums/",
            "big_KICK.wav",
            "loop.wav",
            "one.wav",
            "sub_kick.wav"
        ]
    );
    assert!(!h.view().search.focused);
    h.ch('/');
    assert!(h.view().search.focused);
    assert_eq!(h.view().search.term, "");
    h.text("ki");
    assert_eq!(h.view().search.term, "ki");
    assert_eq!(
        h.tree(),
        ["big_KICK.wav", "sub_kick.wav"],
        "drums/ hides: collapsed and unlisted, nothing known within matches"
    );
    assert_eq!(highlighted(&h), ["KI", "ki"]);
    h.text("ck");
    assert_eq!(h.view().search.term, "kick");
    assert_eq!(h.tree(), ["big_KICK.wav", "sub_kick.wav"]);
    assert_eq!(highlighted(&h), ["KICK", "kick"]);
}

#[test]
fn unbound_keys_and_text_without_focus_do_not_search() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('w');
    assert!(!h.view().search.focused);
    assert!(h.view().tree_visible, "w is unbound");
    h.text("kick");
    assert_eq!(h.view().search.term, "");
    assert_eq!(h.tree().len(), 5, "no filter without a focused input");
}

#[test]
fn enter_leaves_the_input_for_the_file_list_and_keeps_the_term() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    assert!(!h.view().search.focused);
    assert_eq!(h.view().focus, Pane::Tree);
    assert_eq!(h.view().search.term, "kick");
    assert_eq!(
        h.tree(),
        ["big_KICK.wav", "sub_kick.wav"],
        "the filter stays active after leaving the input"
    );
}

#[test]
fn escape_clears_the_term_and_leaves_the_input() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kick");
    h.press(Key::Esc);
    assert!(!h.view().search.focused);
    assert_eq!(h.view().search.term, "");
    assert_eq!(h.tree().len(), 5, "clearing the term restores every row");
    assert!(highlighted(&h).is_empty());
}

#[test]
fn backspace_deletes_the_last_character_of_the_term() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kickx");
    h.press(Key::Backspace);
    assert_eq!(h.view().search.term, "kick");
    assert_eq!(h.tree(), ["big_KICK.wav", "sub_kick.wav"]);
}

#[test]
fn slash_focuses_the_input_from_the_shelves_pane_and_enter_returns_to_the_list() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Shelves);
    h.ch('/');
    assert!(h.view().search.focused);
    h.press(Key::Enter);
    assert_eq!(h.view().focus, Pane::Tree);
    assert!(!h.view().search.focused);
}

#[test]
fn clicking_a_row_leaves_the_input_but_keeps_the_filter() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kick");
    assert!(h.view().search.focused);
    h.cursor_to("big_KICK.wav");
    assert!(!h.view().search.focused);
    assert_eq!(h.view().search.term, "kick");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
}

#[test]
fn expanding_a_directory_applies_the_filter_to_its_listed_rows() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.cursor_to("drums");
    h.press(Key::Enter);
    h.tick();
    assert_eq!(
        h.tree(),
        [
            "drums/",
            "  kick_01.wav",
            "  snare.wav",
            "big_KICK.wav",
            "loop.wav",
            "one.wav",
            "sub_kick.wav"
        ]
    );
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    assert_eq!(
        h.tree(),
        ["drums/", "  kick_01.wav", "big_KICK.wav", "sub_kick.wav"],
        "drums/ stays visible for its listed match; snare.wav and the other files hide"
    );
    assert_eq!(highlighted(&h), ["kick", "KICK", "kick"]);
}

#[test]
fn a_collapsed_directory_with_listed_matches_stays_visible() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.cursor_to("drums");
    h.press(Key::Enter);
    h.tick();
    h.cursor_to("drums");
    h.press(Key::Enter);
    h.tick();
    assert_eq!(h.tree()[0], "drums/", "collapsed again");
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    assert_eq!(
        h.tree(),
        ["drums/", "big_KICK.wav", "sub_kick.wav"],
        "the collapsed directory keeps its row for the match within its listing"
    );
}

#[test]
fn n_and_shift_n_step_through_the_filtered_rows_and_wrap_both_ways() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    h.ch('n');
    assert_eq!(h.cursor_name(), "sub_kick.wav");
    h.ch('n');
    assert_eq!(h.cursor_name(), "big_KICK.wav", "wraps past the end");
    h.ch('N');
    assert_eq!(h.cursor_name(), "sub_kick.wav", "wraps past the start");
}

#[test]
fn n_without_a_term_reports_it() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('n');
    assert!(
        h.status_text().contains("no search term"),
        "{}",
        h.status_text()
    );
}

#[test]
fn no_match_filters_everything_and_n_reports_it() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("hat");
    h.press(Key::Enter);
    assert!(h.tree().is_empty());
    h.ch('n');
    assert_eq!(h.status_text(), "no match for \"hat\"");
}

#[test]
fn a_jump_auditions_the_file_it_lands_on() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    h.ch('n');
    h.settle();
    assert_eq!(h.loads(), [path("sub_kick.wav")]);
}

#[test]
fn ctrl_l_clears_the_term_from_anywhere_and_keeps_focus() {
    let mut h = setup(LIBRARY).disable_scan().build();
    // From the file list, unfocused: clears the term, focus unchanged.
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    assert_eq!(h.view().search.term, "kick");
    assert!(!h.view().search.focused);
    h.ctrl('l');
    assert_eq!(h.view().search.term, "");
    assert!(!h.view().search.focused);
    assert_eq!(h.view().focus, Pane::Tree);
    assert_eq!(h.tree().len(), 5, "the filter is gone");

    // While typing: clears the term and keeps the input focused.
    h.ch('/');
    h.text("kick");
    assert!(h.view().search.focused);
    h.ctrl('l');
    assert_eq!(h.view().search.term, "");
    assert!(
        h.view().search.focused,
        "Ctrl+L keeps the input focused so typing continues"
    );
}

#[test]
fn a_name_matching_folder_shows_its_children_unfiltered() {
    let files = &[
        "drums/kick_01.wav",
        "drums/snare.wav",
        "other/hat.wav",
        "zeta.wav",
    ];
    let mut h = setup(files).disable_scan().build();
    h.cursor_to("drums");
    h.press(Key::Enter);
    h.tick();
    h.cursor_to("other");
    h.press(Key::Enter);
    h.tick();
    h.ch('/');
    h.text("drums");
    h.press(Key::Enter);
    assert_eq!(
        h.tree(),
        ["drums/", "  kick_01.wav", "  snare.wav"],
        "the name-matching folder shows all children even though no filename matches; other/ hides too"
    );
    h.ch('/');
    h.press(Key::Esc);
    h.ch('/');
    h.text("hat");
    h.press(Key::Enter);
    assert_eq!(
        h.tree(),
        ["other/", "  hat.wav"],
        "a filename match inside other/ keeps that folder and the file visible"
    );
}

#[test]
fn clearing_the_term_returns_the_cursor_to_the_previously_selected_row() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.cursor_to("sub_kick.wav");
    h.ch('/');
    h.text("zzz");
    assert!(h.tree().is_empty(), "the term hides every row");
    h.press(Key::Esc);
    assert_eq!(h.tree().len(), 5);
    assert_eq!(
        h.cursor_name(),
        "sub_kick.wav",
        "clearing restores the selected row instead of stranding the cursor on an index"
    );
}

#[test]
fn a_term_that_hides_the_cursor_row_and_matches_it_again_restores_it_mid_typing() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.cursor_to("big_KICK.wav");
    h.ch('/');
    h.text("big");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    h.text("zzz");
    assert!(h.tree().is_empty(), "bigzzz hides every row");
    for _ in 0..3 {
        h.press(Key::Backspace);
    }
    assert_eq!(h.view().search.term, "big");
    assert_eq!(
        h.cursor_name(),
        "big_KICK.wav",
        "the cursor returns as soon as its row matches again"
    );
}

#[test]
fn highlights_slice_names_whose_case_changes_byte_length() {
    let mut h = setup(&["ẞASS_Kick.wav", "İstanbul_kick.wav"])
        .disable_scan()
        .build();
    h.ch('/');
    h.text("kick");
    h.press(Key::Enter);
    assert_eq!(highlighted(&h), ["kick", "Kick"]);
    h.ch('/');
    h.press(Key::Esc);
    h.ch('/');
    h.text("ßa");
    h.press(Key::Enter);
    assert_eq!(highlighted(&h), ["ẞA"]);
}

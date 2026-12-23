mod common;

use common::*;
use sb_core::{Key, Modal, SearchKind};

const LIBRARY: &[&str] = &[
    "drums/kick_01.wav",
    "drums/snare.wav",
    "big_KICK.wav",
    "loop.wav",
    "one.wav",
    "sub_kick.wav",
];

/// Opens the prompt, types `term` and confirms it.
fn search(h: &mut H, term: &str) {
    h.ch('f');
    h.text(term);
    h.press(Key::Enter);
}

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
fn typing_highlights_visible_rows_live_and_enter_jumps_to_the_first_match() {
    let mut h = setup(LIBRARY).build();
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
    h.ch('f');
    h.text("ki");
    assert_eq!(
        h.view().modal,
        Some(Modal::Search {
            text: "ki".into(),
            kind: SearchKind::Visible,
        })
    );
    assert_eq!(
        highlighted(&h),
        ["KI", "ki"],
        "collapsed drums/ is not searched"
    );
    h.text("ck");
    h.press(Key::Enter);
    assert_eq!(h.view().modal, None);
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    assert_eq!(
        highlighted(&h),
        ["KICK", "kick"],
        "the confirmed term stays highlighted"
    );
}

#[test]
fn expanding_a_directory_applies_the_term_to_its_rows() {
    let mut h = setup(LIBRARY).build();
    search(&mut h, "kick");
    h.cursor_to("drums");
    h.press(Key::Enter);
    h.tick();
    assert_eq!(highlighted(&h), ["kick", "KICK", "kick"]);
    h.ch('n');
    assert_eq!(h.cursor_name(), "kick_01.wav");
}

#[test]
fn n_and_shift_n_step_through_matches_and_wrap_both_ways() {
    let mut h = setup(LIBRARY).build();
    search(&mut h, "kick");
    assert_eq!(h.cursor_name(), "big_KICK.wav");
    h.ch('n');
    assert_eq!(h.cursor_name(), "sub_kick.wav");
    h.ch('n');
    assert_eq!(h.cursor_name(), "big_KICK.wav", "wraps past the end");
    h.ch('N');
    assert_eq!(h.cursor_name(), "sub_kick.wav", "wraps past the start");
    h.ch('N');
    assert_eq!(h.cursor_name(), "big_KICK.wav");
}

#[test]
fn enter_starts_at_the_cursor_row_when_it_matches() {
    let mut h = setup(LIBRARY).build();
    h.cursor_to("sub_kick.wav");
    search(&mut h, "kick");
    assert_eq!(h.cursor_name(), "sub_kick.wav");
}

#[test]
fn escape_closes_the_prompt_and_keeps_the_previous_term() {
    let mut h = setup(LIBRARY).build();
    search(&mut h, "kick");
    h.ch('f');
    h.text("loop");
    assert_eq!(
        highlighted(&h),
        ["loop"],
        "the draft highlights while typing"
    );
    h.press(Key::Esc);
    assert_eq!(h.view().modal, None);
    assert_eq!(highlighted(&h), ["KICK", "kick"]);
    h.ch('n');
    assert_eq!(h.cursor_name(), "sub_kick.wav");
}

#[test]
fn backspace_deletes_the_last_character_of_the_draft() {
    let mut h = setup(LIBRARY).build();
    h.ch('f');
    h.text("kickx");
    h.press(Key::Backspace);
    assert_eq!(
        h.view().modal,
        Some(Modal::Search {
            text: "kick".into(),
            kind: SearchKind::Visible,
        })
    );
}

#[test]
fn confirming_an_empty_prompt_clears_the_term() {
    let mut h = setup(LIBRARY).build();
    search(&mut h, "kick");
    search(&mut h, "");
    assert!(highlighted(&h).is_empty());
    let before = h.cursor_name();
    h.ch('n');
    assert_eq!(h.cursor_name(), before);
    assert!(
        h.status_text().contains("no search term"),
        "{}",
        h.status_text()
    );
}

#[test]
fn no_match_reports_in_the_status_and_leaves_the_cursor() {
    let mut h = setup(LIBRARY).build();
    h.cursor_to("loop.wav");
    search(&mut h, "hat");
    assert_eq!(h.cursor_name(), "loop.wav");
    assert_eq!(h.status_text(), "no match for \"hat\"");
    h.ch('N');
    assert_eq!(h.cursor_name(), "loop.wav");
}

#[test]
fn a_jump_auditions_the_file_it_lands_on() {
    let mut h = setup(LIBRARY).build();
    search(&mut h, "kick");
    h.settle();
    assert_eq!(h.loads(), [path("big_KICK.wav")]);
    h.ch('n');
    h.settle();
    assert_eq!(h.loads(), [path("big_KICK.wav"), path("sub_kick.wav")]);
}

#[test]
fn highlights_slice_names_whose_case_changes_byte_length() {
    let mut h = setup(&["ẞASS_Kick.wav", "İstanbul_kick.wav"]).build();
    search(&mut h, "kick");
    assert_eq!(highlighted(&h), ["kick", "Kick"]);
    search(&mut h, "ßa");
    assert_eq!(highlighted(&h), ["ẞA"]);
}

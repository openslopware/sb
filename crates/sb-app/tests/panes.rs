//! Toggleable view panes (ADR-0047): visibility toggles and persistence, focus cycling,
//! restore clamping, and the tempo pane's key resolution.

mod common;

use common::*;
use sb_core::{Action, Key, Pane, Session, StateKey, StoreError, TempoSource, ViewsState};

const FILES: &[&str] = &["a.wav", "b.wav"];
const LIBRARY: &[&str] = &[
    "drums/kick_01.wav",
    "drums/snare.wav",
    "big_KICK.wav",
    "loop.wav",
    "one.wav",
    "sub_kick.wav",
];

fn all_visible() -> ViewsState {
    ViewsState::default()
}

/// All views visible except `hidden`.
fn but_hidden(hidden: Pane) -> ViewsState {
    ViewsState {
        tree: hidden != Pane::Tree,
        shelves: hidden != Pane::Shelves,
        tempo: hidden != Pane::Tempo,
    }
}

#[test]
fn all_views_are_visible_by_default() {
    let h = setup(FILES).build();
    assert!(h.view().tree_visible);
    assert!(h.view().shelves_visible);
    assert!(h.view().tempo.is_some(), "the tempo pane shows by default");
    assert_eq!(h.view().focus, Pane::Tree);
}

#[test]
fn toggle_pane_hides_and_shows_a_view_and_persists_the_views_slice() {
    let mut h = setup(FILES).build();
    h.ch('f');
    assert!(!h.view().tree_visible);
    assert_eq!(
        h.stored_views(),
        Some(ViewsState {
            tree: false,
            ..all_visible()
        }),
        "hiding persists the [views] slice"
    );
    h.ch('f');
    assert!(h.view().tree_visible);
    assert_eq!(h.stored_views(), Some(all_visible()));
    assert_eq!(
        h.views_saves(),
        [
            ViewsState {
                tree: false,
                ..all_visible()
            },
            all_visible()
        ],
        "every change saves the slice"
    );
    // The other two toggle keys work the same way.
    h.ch('c');
    assert!(!h.view().shelves_visible);
    h.ch('p');
    assert!(h.view().tempo.is_none());
    assert_eq!(
        h.stored_views(),
        Some(ViewsState {
            tree: true,
            shelves: false,
            tempo: false,
        })
    );
}

#[test]
fn the_toggle_keys_resolve_from_any_pane_focus() {
    let mut h = setup(FILES).build();
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Shelves);
    h.ch('f');
    assert!(
        !h.view().tree_visible,
        "f toggles the tree from the shelves pane"
    );
    h.ch('p');
    assert!(h.view().tempo.is_none(), "p toggles the tempo pane");
    h.ch('c');
    assert!(!h.view().shelves_visible, "c toggles the shelves pane");
}

#[test]
fn hiding_the_focused_pane_moves_focus_to_the_next_visible_pane() {
    let mut h = setup(FILES).build();
    h.ch('f');
    assert_eq!(h.view().focus, Pane::Shelves, "Tree → Shelves");
    h.ch('f');
    h.ch('c');
    assert_eq!(h.view().focus, Pane::Tempo, "Shelves → Tempo");
    h.ch('c');
    h.ch('p');
    assert_eq!(h.view().focus, Pane::Tree, "Tempo wraps around to Tree");
}

#[test]
fn hiding_a_panel_that_does_not_hold_focus_keeps_the_focus() {
    let mut h = setup(FILES).build();
    h.ch('c');
    assert!(!h.view().shelves_visible);
    assert_eq!(h.view().focus, Pane::Tree);
}

#[test]
fn focus_next_cycles_only_the_visible_panes() {
    let mut h = setup(FILES).build();
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Shelves);
    h.press(Key::Tab);
    assert_eq!(
        h.view().focus,
        Pane::Tree,
        "the hidden tempo pane is skipped"
    );
    h.press(Key::Tab);
    assert_eq!(h.view().focus, Pane::Shelves);
}

#[test]
fn focus_next_reshows_the_most_recently_hidden_pane_when_no_list_pane_is_visible() {
    let mut h = setup(FILES).build();
    h.ch('f');
    h.ch('c');
    assert!(!h.view().tree_visible && !h.view().shelves_visible);
    assert_eq!(h.view().focus, Pane::Tempo);
    h.press(Key::Tab);
    assert!(
        h.view().shelves_visible,
        "the most recently hidden pane returns"
    );
    assert!(!h.view().tree_visible);
    assert_eq!(h.view().focus, Pane::Shelves);
    h.press(Key::Tab);
    assert_eq!(
        h.view().focus,
        Pane::Tempo,
        "cycling resumes over visible panes"
    );
}

#[test]
fn focus_next_with_every_pane_hidden_brings_panes_back_one_by_one() {
    let mut h = setup(FILES).build();
    h.ch('f');
    h.ch('c');
    h.ch('p');
    assert!(!h.view().tree_visible && !h.view().shelves_visible && h.view().tempo.is_none());
    h.press(Key::Tab);
    assert!(
        h.view().tempo.is_some(),
        "the most recently hidden pane returns"
    );
    assert_eq!(h.view().focus, Pane::Tempo);
    h.press(Key::Tab);
    assert!(h.view().tree_visible, "then the tree comes back");
    assert_eq!(h.view().focus, Pane::Tree);
}

#[test]
fn restore_clamps_a_persisted_focus_on_a_hidden_pane_to_the_first_visible_pane() {
    for (hidden, expected) in [
        (Pane::Tree, Pane::Shelves),
        (Pane::Shelves, Pane::Tree),
        (Pane::Tempo, Pane::Tree),
    ] {
        let mut h = setup(FILES)
            .views(but_hidden(hidden))
            .session(Session {
                focus: hidden,
                ..Session::default()
            })
            .build();
        assert_eq!(
            h.view().focus,
            expected,
            "a persisted {hidden:?} focus with {hidden:?} hidden clamps to {expected:?}"
        );
        h.close();
        assert_eq!(
            h.stored_session().map(|s| s.focus),
            Some(expected),
            "the clamped focus is what close saves"
        );
    }
}

#[test]
fn restore_keeps_a_persisted_focus_on_a_visible_pane() {
    let h = setup(FILES)
        .views(but_hidden(Pane::Shelves))
        .session(Session {
            focus: Pane::Tree,
            ..Session::default()
        })
        .build();
    assert_eq!(h.view().focus, Pane::Tree);
}

#[test]
fn hiding_the_tree_clears_the_search_focus_but_keeps_the_term_filtering() {
    let mut h = setup(LIBRARY).disable_scan().build();
    h.ch('/');
    h.text("kick");
    assert!(h.view().search.focused);
    assert_eq!(h.tree(), ["big_KICK.wav", "sub_kick.wav"]);
    h.act(Action::TogglePane(Pane::Tree));
    assert!(!h.view().tree_visible);
    assert!(
        !h.view().search.focused,
        "hiding the tree clears the search focus"
    );
    assert_eq!(h.view().search.term, "kick", "the term is preserved");
    assert_eq!(
        h.tree(),
        ["big_KICK.wav", "sub_kick.wav"],
        "the filter stays active while the view is hidden (ADR-0047 decision 5)"
    );
    h.act(Action::TogglePane(Pane::Tree));
    assert!(h.view().tree_visible);
    assert_eq!(h.view().search.term, "kick");
    assert_eq!(h.tree(), ["big_KICK.wav", "sub_kick.wav"]);
}

#[test]
fn derive_view_reports_the_visibility_flags_and_the_tempo_pane() {
    let mut h = setup(FILES).build();
    assert!(h.view().tree_visible && h.view().shelves_visible);
    let pane = h.view().tempo.as_ref().unwrap();
    assert_eq!(pane.source, TempoSource::Tap);
    assert!(!pane.auto_apply);
    assert!(pane.live.is_none(), "Tap derives no live section");
    assert_eq!(pane.mode, "e", "the source-toggle key label");
    assert_eq!(pane.flag, "Ctrl+a", "the auto-apply key label");
    assert!(
        h.view().modal.is_none(),
        "the modal never carries the tempo pane"
    );
    // Ext derives the live section, flag on or off; the flag is reported independently.
    h.act(Action::SelectTempoSource(TempoSource::Ext));
    let pane = h.view().tempo.as_ref().unwrap();
    assert_eq!(pane.source, TempoSource::Ext);
    assert!(pane.live.is_some(), "Ext derives the live section");
    assert!(!pane.auto_apply);
    h.ctrl('a');
    let pane = h.view().tempo.as_ref().unwrap();
    assert!(
        pane.auto_apply,
        "the flag is reported independently of the source"
    );
    assert!(
        pane.live.is_some(),
        "Ext+auto still derives the live section"
    );
    h.act(Action::TogglePane(Pane::Tempo));
    assert!(
        h.view().tempo.is_none(),
        "hidden tempo view derives no pane"
    );
    assert!(h.view().tree_visible && h.view().shelves_visible);
    h.act(Action::TogglePane(Pane::Tree));
    h.act(Action::TogglePane(Pane::Shelves));
    assert!(!h.view().tree_visible && !h.view().shelves_visible);
    assert!(h.view().tempo.is_none());
}

#[test]
fn an_unreadable_views_slice_starts_all_visible_with_a_warning() {
    let mut h = setup(FILES)
        .views_error(StoreError::Io(std::io::Error::other("denied")))
        .build();
    assert!(
        h.status_text().contains("views state"),
        "{}",
        h.status_text()
    );
    assert!(h.view().tree_visible && h.view().shelves_visible && h.view().tempo.is_some());
    h.ch('f');
    assert!(!h.view().tree_visible, "toggling still works in memory");
    assert_eq!(
        h.state_store.stored(&StateKey::Views),
        None,
        "an unreadable slice is never saved"
    );
}

// ---- the tempo pane's key resolution (ADR-0047 decision 2, ADR-0047 amendment) ----

#[test]
fn text_entry_shadows_the_tap_and_flag_keys() {
    let mut h = setup(FILES).build();
    h.ch('/');
    assert!(h.view().search.focused);
    h.ch('t');
    assert_eq!(
        h.view().tempo.as_ref().unwrap().taps,
        0,
        "typing t does not tap while the search input holds focus"
    );
    h.ctrl('a');
    assert!(
        !h.view().tempo.as_ref().unwrap().auto_apply,
        "text entry shadows the flag key too"
    );
    assert_eq!(h.view().search.term, "");
    h.text("t");
    assert_eq!(h.view().search.term, "t", "the character reaches the term");
    // With the pane hidden, typing t must not show it either.
    h.press(Key::Esc);
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.ch('/');
    h.ch('t');
    assert!(
        h.view().tempo.is_none(),
        "text entry shadows Global's t too"
    );
    assert_eq!(h.view().search.term, "");
}

#[test]
fn the_tap_key_resolves_while_the_pane_is_visible_but_unfocused() {
    let mut h = setup(FILES).build();
    h.ch('t');
    let pane = h.view().tempo.as_ref().unwrap();
    assert_eq!(
        pane.taps, 1,
        "TempoTap fires, shadowing Global's OpenTapTempo"
    );
    assert_eq!(
        h.view().focus,
        Pane::Tree,
        "Global's show-and-focus binding did not fire"
    );
}

#[test]
fn the_flag_key_resolves_while_the_pane_is_visible_whatever_the_focus() {
    let mut h = setup(FILES).build();
    assert_eq!(h.view().focus, Pane::Tree);
    h.ctrl('a');
    assert!(
        h.view().tempo.as_ref().unwrap().auto_apply,
        "ctrl+a toggles the flag with the tree focused (ADR-0047 amendment)"
    );
    assert_eq!(h.view().focus, Pane::Tree, "the flag key moves no focus");
    h.ctrl('a');
    assert!(!h.view().tempo.as_ref().unwrap().auto_apply);
    // With the tempo pane focused too.
    h.act(Action::OpenTapTempo);
    h.ctrl('a');
    assert!(h.view().tempo.as_ref().unwrap().auto_apply);
    h.ctrl('a');
    assert!(!h.view().tempo.as_ref().unwrap().auto_apply);
    // While the pane is hidden the flag key does not resolve at all: press it behind the
    // hidden pane's back, re-show, and the flag must still be off.
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.ctrl('a');
    h.ch('t');
    assert!(
        !h.view().tempo.as_ref().unwrap().auto_apply,
        "the flag key is excluded while the pane is hidden"
    );
}

#[test]
fn the_source_toggle_key_is_pane_focus_only() {
    let mut h = setup(FILES).build();
    h.ch('e');
    assert_eq!(
        h.view().tempo.as_ref().unwrap().source,
        TempoSource::Tap,
        "e does not resolve with the tree focused"
    );
    h.act(Action::OpenTapTempo);
    assert_eq!(h.view().focus, Pane::Tempo);
    h.ch('e');
    assert_eq!(
        h.view().tempo.as_ref().unwrap().source,
        TempoSource::Ext,
        "e toggles the source while the pane holds focus"
    );
}

#[test]
fn the_focused_pane_context_shadows_global() {
    let mut h = setup(FILES).build();
    h.act(Action::OpenTapTempo);
    assert_eq!(h.view().focus, Pane::Tempo);
    h.ch('e');
    assert_eq!(h.view().tempo.as_ref().unwrap().source, TempoSource::Ext);
    h.ch('t');
    assert_eq!(
        h.view().tempo.as_ref().unwrap().source,
        TempoSource::Tap,
        "the pane context's t returns to tapping; Global's OpenTapTempo would not"
    );
}

#[test]
fn a_hidden_pane_excludes_the_tap_context() {
    let mut h = setup(FILES).build();
    h.ch('p');
    assert!(h.view().tempo.is_none());
    h.ch('t');
    assert!(
        h.view().tempo.is_some(),
        "Global's OpenTapTempo fires while hidden"
    );
    assert_eq!(h.view().focus, Pane::Tempo);
    assert_eq!(h.view().tempo.as_ref().unwrap().taps, 0);
}

#[test]
fn a_tap_action_arriving_while_the_pane_is_hidden_is_ignored() {
    let mut h = setup(FILES).build();
    h.ch('p');
    h.act(Action::TapTempo);
    h.act(Action::TapTempo);
    h.act(Action::OpenTapTempo);
    assert_eq!(
        h.view().tempo.as_ref().unwrap().taps,
        0,
        "the keymap cannot produce the action while hidden; a stray one records nothing"
    );
}

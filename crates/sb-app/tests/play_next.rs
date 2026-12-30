mod common;

use std::path::PathBuf;

use common::*;
use sb_core::fakes::PlayerCall;
use sb_core::{Action, AdapterEvent, DirEntry, EntryKind, Key, Pane, PlayState, Settings};

const FILES: &[&str] = &["a.wav", "b.wav", "c.wav", "kit/x.wav", "kit/y.wav"];

fn play_next() -> Settings {
    Settings {
        play_next: true,
        autoplay: false,
        ..Settings::default()
    }
}

fn end(h: &mut H, rel: &str) {
    h.sink.emit(AdapterEvent::PlaybackEnded { path: path(rel) });
    h.tick();
}

fn now_playing(h: &H) -> (PathBuf, PlayState) {
    let np = h.view().now_playing.clone().expect("a current file");
    (np.path, np.state)
}

fn dir_entry(rel: &str, kind: EntryKind) -> DirEntry {
    let path = path(rel);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    DirEntry {
        path,
        name,
        kind,
        times: sb_core::EntryTimes::default(),
    }
}

#[test]
fn off_by_default_an_ended_file_stays_stopped() {
    let mut h = setup(FILES).build();
    assert!(!h.view().play_next);
    h.play("a.wav");
    end(&mut h, "a.wav");
    assert!(h.loads().is_empty());
    assert_eq!(now_playing(&h), (path("a.wav"), PlayState::Stopped));
}

#[test]
fn in_the_tree_the_next_file_of_the_folder_plays_even_with_play_on_select_off() {
    let mut h = setup(FILES).settings(play_next()).build();
    h.play("a.wav");
    end(&mut h, "a.wav");
    assert_eq!(
        h.player.take_calls(),
        [PlayerCall::Load {
            path: path("b.wav"),
            play: true
        }]
    );
    assert_eq!(now_playing(&h), (path("b.wav"), PlayState::Playing));
}

#[test]
fn directories_and_their_visible_contents_are_skipped() {
    let mut h = setup(&["mix/one.wav"]).settings(play_next()).build();
    h.library.insert_dir(
        path("mix"),
        vec![
            dir_entry("mix/one.wav", EntryKind::File),
            dir_entry("mix/sub", EntryKind::Dir),
            dir_entry("mix/two.wav", EntryKind::File),
        ],
    );
    h.library.insert_dir(
        path("mix/sub"),
        vec![dir_entry("mix/sub/deep.wav", EntryKind::File)],
    );
    for dir in ["mix", "sub"] {
        h.cursor_to(dir);
        h.act(Action::Activate);
        h.tick();
    }
    assert_eq!(
        h.tree(),
        ["mix/", "  one.wav", "  sub/", "    deep.wav", "  two.wav"]
    );
    h.play("one.wav");
    end(&mut h, "mix/one.wav");
    assert_eq!(h.loads(), [path("mix/two.wav")]);
}

#[test]
fn the_last_file_of_a_folder_stops() {
    let mut h = setup(FILES).settings(play_next()).build();
    h.cursor_to("kit");
    h.act(Action::Activate);
    h.tick();
    h.play("y.wav");
    end(&mut h, "kit/y.wav");
    assert!(h.loads().is_empty(), "does not continue into the parent");
    assert_eq!(now_playing(&h), (path("kit/y.wav"), PlayState::Stopped));

    h.play("c.wav");
    end(&mut h, "c.wav");
    assert!(h.loads().is_empty(), "does not wrap to the first file");
}

#[test]
fn the_cursor_follows_only_when_it_sat_on_the_ending_file() {
    let mut h = setup(FILES).settings(play_next()).build();
    h.play("a.wav");
    end(&mut h, "a.wav");
    assert_eq!(h.cursor_name(), "b.wav");
    h.player.take_calls();
    h.settle();
    assert!(h.loads().is_empty(), "following arms no audition");

    h.cursor_to("kit");
    end(&mut h, "b.wav");
    assert_eq!(h.loads(), [path("c.wav")]);
    assert_eq!(h.cursor_name(), "kit");
}

#[test]
fn with_shelves_focused_the_next_member_of_the_shelf_it_was_started_from_plays() {
    let set = shelf_set(&[("Set", &["c.wav", "a.wav", "b.wav"])]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.press(Key::Enter);
    h.tick();
    assert_eq!(h.loads(), [path("c.wav")]);
    h.player.take_calls();

    end(&mut h, "c.wav");
    assert_eq!(h.loads(), [path("a.wav")], "shelf order, not folder order");
    assert_eq!(h.view().shelves.cursor, Some(2), "the cursor follows");
    h.player.take_calls();
    h.tick();

    end(&mut h, "a.wav");
    h.player.take_calls();
    h.tick();
    end(&mut h, "b.wav");
    assert!(h.loads().is_empty(), "the last member stops");
}

/// Focuses the shelves, expands the first shelf and plays its first member; clears player calls.
fn play_first_member(h: &mut H) {
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.press(Key::Enter);
    h.tick();
    h.player.take_calls();
}

#[test]
fn a_shelf_file_continues_in_its_shelf_after_focus_moves_to_the_tree() {
    let set = shelf_set(&[("Set", &["kit/x.wav", "kit/y.wav"])]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    play_first_member(&mut h);
    // Focus cycles through the visible panes (ADR-0047): Shelves → Tempo → Tree.
    h.act(Action::FocusNext);
    h.act(Action::FocusNext);
    assert_eq!(h.view().focus, Pane::Tree);
    end(&mut h, "kit/x.wav");
    assert_eq!(h.loads(), [path("kit/y.wav")]);
}

#[test]
fn moving_the_cursor_away_does_not_break_the_chain() {
    let mut h = setup(FILES).settings(play_next()).build();
    h.play("a.wav");
    h.press(Key::Down);
    h.press(Key::Down);
    let moved_to = h.cursor_name();
    h.settle();
    assert!(h.loads().is_empty(), "the playing file is held");
    end(&mut h, "a.wav");
    assert_eq!(
        h.player.calls(),
        [PlayerCall::Load {
            path: path("b.wav"),
            play: true
        }]
    );
    assert_eq!(h.cursor_name(), moved_to);
}

#[test]
fn a_tree_file_continues_in_its_folder_with_shelves_focused() {
    let set = shelf_set(&[("Set", &["a.wav", "c.wav"])]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    h.play("a.wav");
    h.press(Key::Tab);
    end(&mut h, "a.wav");
    assert_eq!(h.loads(), [path("b.wav")]);
}

#[test]
fn a_shelf_file_continues_in_its_shelf_with_the_cursor_on_another_shelf() {
    let set = shelf_set(&[
        ("X", &["kit/x.wav", "kit/y.wav"]),
        ("Y", &["kit/x.wav", "c.wav"]),
    ]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    play_first_member(&mut h);
    h.press(Key::Down);
    h.press(Key::Down);
    assert_eq!(h.view().shelves.cursor, Some(3), "on shelf Y");
    end(&mut h, "kit/x.wav");
    assert_eq!(h.loads(), [path("kit/y.wav")]);
}

#[test]
fn a_file_removed_from_its_shelf_stops_at_its_end() {
    let set = shelf_set(&[("X", &["kit/x.wav", "kit/y.wav"])]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    play_first_member(&mut h);
    h.press(Key::Delete);
    end(&mut h, "kit/x.wav");
    assert!(h.loads().is_empty());
}

#[test]
fn enter_on_the_playing_file_in_a_shelf_moves_the_chain_to_that_shelf() {
    let set = shelf_set(&[("X", &["a.wav", "c.wav"])]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    h.play("a.wav");
    play_first_member(&mut h);
    assert!(h.loads().is_empty(), "restarted, not reloaded");
    h.act(Action::FocusNext);
    end(&mut h, "a.wav");
    assert_eq!(h.loads(), [path("c.wav")]);
}

#[test]
fn loop_on_suppresses_play_next() {
    let settings = Settings {
        looping: true,
        ..play_next()
    };
    let mut h = setup(FILES).settings(settings).build();
    h.play("a.wav");
    end(&mut h, "a.wav");
    assert!(h.loads().is_empty());
}

#[test]
fn shift_a_toggles_play_next_and_persists_it() {
    let mut h = setup(FILES).build();
    h.ch('A');
    assert!(h.view().play_next);
    assert!(h.settings_store.stored().play_next);
    h.ch('A');
    assert!(!h.view().play_next);
    assert!(!h.settings_store.stored().play_next);
}

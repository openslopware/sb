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
    DirEntry { path, name, kind }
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
fn with_shelves_focused_the_next_member_of_the_shelf_under_the_cursor_plays() {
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

#[test]
fn a_file_outside_the_focused_pane_stops() {
    let set = shelf_set(&[("Set", &["kit/x.wav", "kit/y.wav"])]);
    let mut h = setup(FILES).shelves(set).settings(play_next()).build();
    h.press(Key::Tab);
    h.press(Key::Enter);
    h.press(Key::Down);
    h.press(Key::Enter);
    h.tick();
    h.player.take_calls();
    h.act(Action::FocusNext);
    assert_eq!(h.view().focus, Pane::Tree);
    end(&mut h, "kit/x.wav");
    assert!(h.loads().is_empty(), "kit is not listed in the tree");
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

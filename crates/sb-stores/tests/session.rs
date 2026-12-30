use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use sb_core::{
    Pane, Session, ShelfCursor, ShelfName, ShelvesSession, ShelvesState, StateKey, StateStore,
    StateStoreExt, StoreError, TreeSession, ViewsState,
};
use sb_stores::TomlStateStore;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

/// A long flush interval: the background thread never writes during these tests unless
/// flushed, so every file assertion is deterministic.
const LONG: Duration = Duration::from_secs(60);

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Waveform {
    #[serde(skip_serializing_if = "Option::is_none")]
    zoom_seconds: Option<f64>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Layout {
    #[serde(skip_serializing_if = "Option::is_none")]
    shelves_width: Option<f64>,
}

fn session(root: &str) -> Session {
    let keepers = ShelfName::new("Keepers").unwrap();
    Session {
        focus: Pane::Shelves,
        tree: TreeSession {
            expanded: vec![format!("{root}/drums").into(), format!("{root}/fx").into()],
            cursor: Some(format!("{root}/drums/kick.wav").into()),
            sort: Default::default(),
        },
        shelves: ShelvesSession {
            expanded: vec![keepers.clone()],
            cursor: Some(ShelfCursor::Member(
                keepers,
                format!("{root}/drums/kick.wav").into(),
            )),
        },
    }
}

fn root_key(root: &str) -> StateKey {
    StateKey::RootSession(PathBuf::from(root))
}

fn store(tmp: &TempDir) -> TomlStateStore {
    TomlStateStore::with_flush_interval(tmp.path().join("state/state.toml"), LONG)
}

fn saved_roots(store: &TomlStateStore) -> Vec<PathBuf> {
    #[derive(Deserialize)]
    struct File {
        roots: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        path: PathBuf,
    }
    let text = fs::read_to_string(store.path()).unwrap();
    let file: File = toml::from_str(&text).unwrap();
    file.roots.into_iter().map(|e| e.path).collect()
}

#[test]
fn a_saved_session_slice_loads_back_for_its_root() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    store.save_slice(&root_key("/s"), &session("/s")).unwrap();
    store.flush().unwrap();
    assert_eq!(
        store.load_slice::<Session>(&root_key("/s")).unwrap(),
        session("/s")
    );
    assert_eq!(
        store.load_slice::<Session>(&root_key("/other")).unwrap(),
        Session::default()
    );
}

#[test]
fn the_file_has_one_roots_entry_per_root_with_its_path() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    store.save_slice(&root_key("/s"), &session("/s")).unwrap();
    store.flush().unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[[roots]]"), "{text}");
    assert!(text.contains("path = \"/s\""), "{text}");
    assert!(text.contains("focus = \"shelves\""), "{text}");
}

#[test]
fn layout_and_waveform_slices_round_trip_through_their_tables() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    let layout = Layout {
        shelves_width: Some(0.25),
    };
    let waveform = Waveform {
        zoom_seconds: Some(1.5),
    };
    store.save_slice(&StateKey::Layout, &layout).unwrap();
    store.save_slice(&StateKey::Waveform, &waveform).unwrap();
    store.flush().unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[layout]"), "{text}");
    assert!(text.contains("[waveform]"), "{text}");
    assert_eq!(
        store.load_slice::<Layout>(&StateKey::Layout).unwrap(),
        layout
    );
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        waveform
    );
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        ShelvesState::default(),
        "other keys are untouched"
    );
}

#[test]
fn views_slice_round_trips_through_its_table() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    let views = ViewsState {
        tree: true,
        shelves: false,
        tempo: true,
    };
    store.save_slice(&StateKey::Views, &views).unwrap();
    store.flush().unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[views]"), "{text}");
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        views
    );
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        ShelvesState::default(),
        "other keys are untouched"
    );
}

#[test]
fn an_old_state_file_without_a_views_table_loads_all_views_visible() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    fs::write(
        store.path(),
        "[[roots]]\npath = \"/s\"\nfocus = \"tree\"\n\n[layout]\nshelves_width = 0.25\n",
    )
    .unwrap();
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        ViewsState::default(),
        "a missing [views] table means all views visible"
    );
    assert!(
        store.path().exists(),
        "a forward-compatible file is not quarantined"
    );
}

#[test]
fn a_partial_views_table_defaults_the_missing_views_to_visible() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    fs::write(store.path(), "[views]\ntempo = false\n").unwrap();
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        ViewsState {
            tree: true,
            shelves: true,
            tempo: false,
        },
        "views missing from the table default to visible"
    );
}

#[test]
fn views_saves_preserve_unrelated_tables_and_vice_versa() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    let wide = Layout {
        shelves_width: Some(0.25),
    };
    let zoomed = Waveform {
        zoom_seconds: Some(1.5),
    };
    let hidden = ViewsState {
        tree: false,
        shelves: true,
        tempo: false,
    };
    store.save_slice(&StateKey::Layout, &wide).unwrap();
    store.save_slice(&StateKey::Waveform, &zoomed).unwrap();
    store.save_slice(&StateKey::Views, &hidden).unwrap();
    store.save_slice(&root_key("/a"), &session("/a")).unwrap();
    store.flush().unwrap();

    // A views save keeps the other tables and the roots.
    store
        .save_slice(&StateKey::Views, &ViewsState::default())
        .unwrap();
    store.flush().unwrap();
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        ViewsState::default()
    );
    assert_eq!(store.load_slice::<Layout>(&StateKey::Layout).unwrap(), wide);
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        zoomed
    );
    assert_eq!(saved_roots(&store), [PathBuf::from("/a")]);

    // Another table's save keeps the views table.
    store
        .save_slice(&StateKey::Layout, &Layout::default())
        .unwrap();
    store.flush().unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[views]"), "{text}");
    assert!(text.contains("[waveform]"), "{text}");
    assert!(text.contains("[[roots]]"), "{text}");
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        ViewsState::default()
    );
    assert_eq!(saved_roots(&store), [PathBuf::from("/a")]);
}

#[test]
fn a_missing_file_or_slice_loads_defaults_and_creates_nothing() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    assert_eq!(store.load_value(&root_key("/s")).unwrap(), None);
    assert_eq!(store.load_value(&StateKey::Shelves).unwrap(), None);
    assert_eq!(store.load_value(&StateKey::Views).unwrap(), None);
    assert_eq!(store.load_value(&StateKey::Layout).unwrap(), None);
    assert_eq!(store.load_value(&StateKey::Waveform).unwrap(), None);
    assert_eq!(
        store.load_slice::<Session>(&root_key("/s")).unwrap(),
        Session::default()
    );
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        ShelvesState::default()
    );
    assert_eq!(
        store.load_slice::<ViewsState>(&StateKey::Views).unwrap(),
        ViewsState::default()
    );
    assert_eq!(
        store.load_slice::<Layout>(&StateKey::Layout).unwrap(),
        Layout::default()
    );
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        Waveform::default()
    );
    assert!(!store.path().exists());
}

#[test]
fn saving_a_root_moves_it_to_the_front_and_leaves_the_others_untouched() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    for root in ["/a", "/b", "/c"] {
        store.save_slice(&root_key(root), &session(root)).unwrap();
    }
    store.flush().unwrap();
    assert_eq!(saved_roots(&store), ["/c", "/b", "/a"].map(PathBuf::from));

    let mut changed = session("/a");
    changed.focus = Pane::Tree;
    changed.tree.expanded.clear();
    store.save_slice(&root_key("/a"), &changed).unwrap();
    store.flush().unwrap();

    assert_eq!(saved_roots(&store), ["/a", "/c", "/b"].map(PathBuf::from));
    assert_eq!(
        store.load_slice::<Session>(&root_key("/a")).unwrap(),
        changed
    );
    assert_eq!(
        store.load_slice::<Session>(&root_key("/b")).unwrap(),
        session("/b")
    );
    assert_eq!(
        store.load_slice::<Session>(&root_key("/c")).unwrap(),
        session("/c")
    );
}

#[test]
fn only_the_fifty_most_recent_roots_are_kept() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    for i in 0..52 {
        let root = format!("/r{i}");
        store.save_slice(&root_key(&root), &session(&root)).unwrap();
    }
    store.flush().unwrap();
    let roots = saved_roots(&store);
    assert_eq!(roots.len(), 50);
    assert_eq!(roots[0], PathBuf::from("/r51"));
    assert_eq!(roots[49], PathBuf::from("/r2"));
    assert_eq!(
        store.load_slice::<Session>(&root_key("/r1")).unwrap(),
        Session::default()
    );
    assert_eq!(
        store.load_slice::<Session>(&root_key("/r2")).unwrap(),
        session("/r2")
    );
}

#[test]
fn roots_layout_waveform_and_shelves_survive_each_others_saves() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    let wide = Layout {
        shelves_width: Some(0.25),
    };
    let zoomed = Waveform {
        zoom_seconds: Some(1.5),
    };
    let shelves = ShelvesState {
        last_used: Some(ShelfName::new("Keepers").unwrap()),
    };
    store.save_slice(&StateKey::Layout, &wide).unwrap();
    store.save_slice(&StateKey::Waveform, &zoomed).unwrap();
    store.save_slice(&StateKey::Shelves, &shelves).unwrap();
    store.save_slice(&root_key("/a"), &session("/a")).unwrap();
    store.save_slice(&root_key("/b"), &session("/b")).unwrap();
    store.flush().unwrap();
    assert_eq!(store.load_slice::<Layout>(&StateKey::Layout).unwrap(), wide);
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        zoomed
    );
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        shelves
    );

    // A roots save keeps the other tables, and a table save keeps the roots.
    store.save_slice(&root_key("/a"), &session("/a")).unwrap();
    store.flush().unwrap();
    store
        .save_slice(&StateKey::Waveform, &Waveform::default())
        .unwrap();
    store.flush().unwrap();
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        Waveform::default()
    );
    assert_eq!(store.load_slice::<Layout>(&StateKey::Layout).unwrap(), wide);
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        shelves
    );
    assert_eq!(saved_roots(&store), ["/a", "/b"].map(PathBuf::from));

    // And a shelves save keeps the roots and the layout and waveform tables.
    store
        .save_slice(&StateKey::Shelves, &ShelvesState::default())
        .unwrap();
    store.flush().unwrap();
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        ShelvesState::default()
    );
    assert_eq!(saved_roots(&store), ["/a", "/b"].map(PathBuf::from));
    assert_eq!(store.load_slice::<Layout>(&StateKey::Layout).unwrap(), wide);
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        Waveform::default()
    );

    // A layout save keeps the roots, the shelves slice and the waveform table.
    store
        .save_slice(&StateKey::Layout, &Layout::default())
        .unwrap();
    store.flush().unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[waveform]"), "{text}");
    assert!(text.contains("[shelves]"), "{text}");
    assert!(text.contains("[[roots]]"), "{text}");
    assert_eq!(saved_roots(&store), ["/a", "/b"].map(PathBuf::from));
    assert_eq!(
        store
            .load_slice::<ShelvesState>(&StateKey::Shelves)
            .unwrap(),
        ShelvesState::default()
    );
}

#[test]
fn a_corrupt_file_is_quarantined_and_the_next_load_starts_empty() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let garbage = "[[roots]]\npath = = \"/s\"\n";
    fs::write(store.path(), garbage).unwrap();

    let Err(StoreError::Corrupt { backup, reason }) = store.load_value(&root_key("/s")) else {
        panic!("corrupt file must be reported as Corrupt");
    };
    assert!(reason.starts_with("line 2"), "{reason}");
    assert!(!store.path().exists(), "corrupt file is moved away");
    assert_eq!(fs::read_to_string(&backup).unwrap(), garbage);
    assert!(
        backup
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("state.toml.corrupt-"),
        "{backup:?}"
    );
    assert_eq!(store.load_value(&root_key("/s")).unwrap(), None);
}

#[test]
fn an_entry_or_table_of_the_wrong_shape_quarantines_the_file() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();

    // A roots entry without a string path.
    fs::write(store.path(), "[[roots]]\nfocus = \"tree\"\n").unwrap();
    let result = store.load_value(&root_key("/s"));
    assert!(
        matches!(result, Err(StoreError::Corrupt { .. })),
        "{result:?}"
    );
    assert!(!store.path().exists());

    // A shelves key that is not a table.
    fs::write(store.path(), "shelves = 3\n").unwrap();
    let result = store.load_value(&StateKey::Shelves);
    assert!(
        matches!(result, Err(StoreError::Corrupt { .. })),
        "{result:?}"
    );
    assert!(!store.path().exists());

    // A layout, waveform or views key that is not a table.
    for (text, key) in [
        ("layout = 3\n", StateKey::Layout),
        ("waveform = 3\n", StateKey::Waveform),
        ("views = 3\n", StateKey::Views),
    ] {
        fs::write(store.path(), text).unwrap();
        let result = store.load_value(&key);
        assert!(
            matches!(result, Err(StoreError::Corrupt { .. })),
            "{result:?}"
        );
        assert!(!store.path().exists());
    }

    // A save over a wrong-shaped file quarantines it and reports the error at flush.
    fs::write(store.path(), "[[roots]]\nfocus = \"tree\"\n").unwrap();
    store.save_slice(&root_key("/s"), &session("/s")).unwrap();
    let result = store.flush();
    assert!(
        matches!(result, Err(StoreError::Corrupt { .. })),
        "{result:?}"
    );
    assert!(!store.path().exists());
}

#[test]
fn a_failed_write_is_reported_by_flush() {
    let tmp = TempDir::new().unwrap();
    // A regular file where the state directory should be: every write fails with an I/O error.
    let blocker = tmp.path().join("blocker");
    fs::write(&blocker, b"not a directory").unwrap();
    let store = TomlStateStore::with_flush_interval(blocker.join("state.toml"), LONG);
    store.save_slice(&root_key("/s"), &session("/s")).unwrap();
    assert!(matches!(store.flush(), Err(StoreError::Io(_))));
}

#[test]
fn a_save_is_debounced_and_written_without_a_flush() {
    let tmp = TempDir::new().unwrap();
    let interval = Duration::from_millis(100);
    let store = TomlStateStore::with_flush_interval(tmp.path().join("state/state.toml"), interval);
    store.save_slice(&root_key("/s"), &session("/s")).unwrap();
    assert!(
        !store.path().exists(),
        "the write waits for the quiet interval"
    );
    thread::sleep(interval * 5);
    assert!(
        store.path().exists(),
        "the background thread wrote without a flush"
    );
    assert_eq!(saved_roots(&store), [PathBuf::from("/s")]);
    assert_eq!(
        store.load_slice::<Session>(&root_key("/s")).unwrap(),
        session("/s")
    );
}

#[test]
fn layout_and_waveform_saves_are_debounced() {
    let tmp = TempDir::new().unwrap();
    let interval = Duration::from_millis(100);
    let store = TomlStateStore::with_flush_interval(tmp.path().join("state/state.toml"), interval);
    let wide = Layout {
        shelves_width: Some(0.25),
    };
    let zoomed = Waveform {
        zoom_seconds: Some(1.5),
    };
    store.save_slice(&StateKey::Layout, &wide).unwrap();
    store.save_slice(&StateKey::Waveform, &zoomed).unwrap();
    assert!(
        !store.path().exists(),
        "the write waits for the quiet interval"
    );
    thread::sleep(interval * 5);
    assert!(
        store.path().exists(),
        "the background thread wrote without a flush"
    );
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[layout]"), "{text}");
    assert!(text.contains("[waveform]"), "{text}");
    assert_eq!(store.load_slice::<Layout>(&StateKey::Layout).unwrap(), wide);
    assert_eq!(
        store.load_slice::<Waveform>(&StateKey::Waveform).unwrap(),
        zoomed
    );
}

#[test]
fn flush_writes_immediately_without_waiting_for_the_interval() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    store.save_slice(&root_key("/s"), &session("/s")).unwrap();
    store.flush().unwrap();
    assert!(
        store.path().exists(),
        "flush wrote despite the long interval"
    );
    assert_eq!(saved_roots(&store), [PathBuf::from("/s")]);
}

#[test]
fn dropping_the_store_flushes_pending_saves() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("state/state.toml");
    {
        let store = TomlStateStore::with_flush_interval(&path, LONG);
        store.save_slice(&root_key("/s"), &session("/s")).unwrap();
        assert!(!path.exists(), "not written before the drop");
    }
    assert!(path.exists(), "the drop flushed the pending slice");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("path = \"/s\""), "{text}");
}

#[test]
fn default_path_is_state_toml_in_the_app_directory() {
    let path = TomlStateStore::default_path().expect("home dir known");
    assert!(path.ends_with("samplebrowser/state.toml"), "{path:?}");
}

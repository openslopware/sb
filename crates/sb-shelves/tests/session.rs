use std::fs;
use std::path::{Path, PathBuf};

use sb_core::{
    Pane, Session, SessionStore, ShelfCursor, ShelfName, ShelvesSession, StoreError, TreeSession,
};
use sb_shelves::TomlSessionStore;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Waveform {
    #[serde(skip_serializing_if = "Option::is_none")]
    zoom_seconds: Option<f64>,
}

fn session(root: &str) -> Session {
    let keepers = ShelfName::new("Keepers").unwrap();
    Session {
        focus: Pane::Shelves,
        tree: TreeSession {
            expanded: vec![format!("{root}/drums").into(), format!("{root}/fx").into()],
            cursor: Some(format!("{root}/drums/kick.wav").into()),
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

fn store(tmp: &TempDir) -> TomlSessionStore {
    TomlSessionStore::new(tmp.path().join("state/state.toml"))
}

fn saved_roots(store: &TomlSessionStore) -> Vec<PathBuf> {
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
fn a_saved_session_loads_back_for_its_root() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    store.save(Path::new("/s"), &session("/s")).unwrap();
    assert_eq!(store.load(Path::new("/s")).unwrap(), Some(session("/s")));
}

#[test]
fn the_file_has_one_roots_entry_per_root_with_its_path() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    store.save(Path::new("/s"), &session("/s")).unwrap();
    let text = fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("[[roots]]\npath = \"/s\"\n"), "{text}");
    assert!(text.contains("focus = \"shelves\""), "{text}");
}

#[test]
fn missing_file_or_root_loads_as_none_and_creates_nothing() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    assert_eq!(store.load(Path::new("/s")).unwrap(), None);
    assert_eq!(
        store.load_table::<Waveform>("waveform").unwrap(),
        Waveform::default()
    );
    assert!(!store.path().exists());

    store.save(Path::new("/s"), &session("/s")).unwrap();
    assert_eq!(store.load(Path::new("/other")).unwrap(), None);
    assert_eq!(
        store.load_table::<Waveform>("waveform").unwrap(),
        Waveform::default()
    );
}

#[test]
fn saving_a_root_moves_it_to_the_front_and_leaves_the_others_untouched() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    for root in ["/a", "/b", "/c"] {
        store.save(Path::new(root), &session(root)).unwrap();
    }
    assert_eq!(saved_roots(&store), ["/c", "/b", "/a"].map(PathBuf::from));

    let mut changed = session("/a");
    changed.focus = Pane::Tree;
    changed.tree.expanded.clear();
    store.save(Path::new("/a"), &changed).unwrap();

    assert_eq!(saved_roots(&store), ["/a", "/c", "/b"].map(PathBuf::from));
    assert_eq!(store.load(Path::new("/a")).unwrap(), Some(changed));
    assert_eq!(store.load(Path::new("/b")).unwrap(), Some(session("/b")));
    assert_eq!(store.load(Path::new("/c")).unwrap(), Some(session("/c")));
}

#[test]
fn only_the_fifty_most_recent_roots_are_kept() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    for i in 0..52 {
        let root = format!("/r{i}");
        store.save(Path::new(&root), &session(&root)).unwrap();
    }
    let roots = saved_roots(&store);
    assert_eq!(roots.len(), 50);
    assert_eq!(roots[0], PathBuf::from("/r51"));
    assert_eq!(roots[49], PathBuf::from("/r2"));
    assert_eq!(store.load(Path::new("/r1")).unwrap(), None);
    assert_eq!(store.load(Path::new("/r2")).unwrap(), Some(session("/r2")));
}

#[test]
fn roots_and_a_table_survive_each_others_saves() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    let zoomed = Waveform {
        zoom_seconds: Some(1.5),
    };
    store.save_table("waveform", &zoomed).unwrap();
    store.save(Path::new("/a"), &session("/a")).unwrap();
    store.save(Path::new("/b"), &session("/b")).unwrap();
    assert_eq!(store.load_table::<Waveform>("waveform").unwrap(), zoomed);

    store.save_table("waveform", &Waveform::default()).unwrap();
    assert_eq!(
        store.load_table::<Waveform>("waveform").unwrap(),
        Waveform::default()
    );
    assert_eq!(store.load(Path::new("/a")).unwrap(), Some(session("/a")));
    assert_eq!(store.load(Path::new("/b")).unwrap(), Some(session("/b")));

    store.save(Path::new("/a"), &session("/a")).unwrap();
    store.save_table("waveform", &zoomed).unwrap();
    assert_eq!(saved_roots(&store), ["/a", "/b"].map(PathBuf::from));
    assert_eq!(store.load_table::<Waveform>("waveform").unwrap(), zoomed);
}

#[test]
fn a_corrupt_file_is_quarantined_and_the_next_load_starts_empty() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let garbage = "[[roots]]\npath = = \"/s\"\n";
    fs::write(store.path(), garbage).unwrap();

    let Err(StoreError::Corrupt { backup, reason }) = store.load(Path::new("/s")) else {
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
    assert_eq!(store.load(Path::new("/s")).unwrap(), None);
}

#[test]
fn an_entry_or_table_of_the_wrong_shape_quarantines_the_file() {
    let tmp = TempDir::new().unwrap();
    let store = store(&tmp);
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();

    fs::write(store.path(), "[[roots]]\nfocus = \"tree\"\n").unwrap();
    let result = store.save(Path::new("/s"), &session("/s"));
    assert!(
        matches!(result, Err(StoreError::Corrupt { .. })),
        "{result:?}"
    );
    assert!(!store.path().exists());

    fs::write(store.path(), "[waveform]\nzoom_seconds = \"wide\"\n").unwrap();
    let result = store.load_table::<Waveform>("waveform");
    assert!(
        matches!(result, Err(StoreError::Corrupt { .. })),
        "{result:?}"
    );
    assert!(!store.path().exists());
}

#[test]
fn default_path_is_state_toml_in_the_app_directory() {
    let path = TomlSessionStore::default_path().expect("home dir known");
    assert!(path.ends_with("samplebrowser/state.toml"), "{path:?}");
}

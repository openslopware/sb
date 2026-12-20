use std::fs;
use std::path::{Path, PathBuf};

use sb_core::{
    SeekStep, Settings, SettingsStore, ShelfItem, ShelfName, ShelfSet, ShelfStore, StoreError,
};
use sb_shelves::{JsonShelfStore, TomlSettingsStore};
use tempfile::TempDir;

fn sample_shelves() -> ShelfSet {
    let mut set = ShelfSet::new();
    let kicks = ShelfName::new("Kicks").unwrap();
    set.create(kicks.clone()).unwrap();
    set.create(ShelfName::new("Pads").unwrap()).unwrap();
    set.add(&kicks, ShelfItem::whole_file("/s/kick 1.wav"))
        .unwrap();
    set.add(&kicks, ShelfItem::whole_file("/s/kick-ü.wav"))
        .unwrap();
    set
}

fn sample_settings() -> Settings {
    Settings {
        export_root: Some("/exports".into()),
        seek_small: "0.25s".parse::<SeekStep>().unwrap(),
        looping: true,
        audition_debounce_ms: 120,
        last_root: Some("/samples".into()),
        ..Settings::default()
    }
}

fn dir_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn assert_corrupt_is_quarantined<T>(
    path: &Path,
    garbage: &str,
    load: impl Fn() -> Result<T, StoreError>,
    is_empty: impl Fn(&T) -> bool,
) {
    fs::write(path, garbage).unwrap();
    let Err(StoreError::Corrupt { backup, reason }) = load() else {
        panic!("corrupt file must be reported as Corrupt");
    };
    assert!(!reason.is_empty());
    assert!(!path.exists(), "corrupt file is moved away");
    assert_eq!(
        fs::read_to_string(&backup).unwrap(),
        garbage,
        "backup keeps the bytes"
    );
    let backup_name = backup.file_name().unwrap().to_str().unwrap();
    let prefix = format!("{}.corrupt-", path.file_name().unwrap().to_str().unwrap());
    let suffix = backup_name.strip_prefix(&prefix).expect("backup naming");
    let (ts, collision) = suffix.split_once('-').unwrap_or((suffix, "0"));
    assert!(
        ts.parse::<u64>().is_ok() && collision.parse::<u32>().is_ok(),
        "unix timestamp suffix: {backup_name}"
    );
    assert_eq!(backup.parent(), path.parent());

    let next = load().expect("next load starts empty");
    assert!(is_empty(&next));
}

#[test]
fn shelves_roundtrip_through_a_missing_nested_directory() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("a/b/shelves.json");
    let store = JsonShelfStore::new(&path);
    let set = sample_shelves();
    store.save(&set).unwrap();
    assert_eq!(store.load().unwrap(), set);
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["last_used"], "Kicks");
}

#[test]
fn settings_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let store = TomlSettingsStore::new(tmp.path().join("cfg/config.toml"));
    let settings = sample_settings();
    store.save(&settings).unwrap();
    assert_eq!(store.load().unwrap(), settings);
}

#[test]
fn save_replaces_previous_content_and_leaves_no_temp_files() {
    let tmp = TempDir::new().unwrap();
    let store = JsonShelfStore::new(tmp.path().join("shelves.json"));
    store.save(&sample_shelves()).unwrap();
    store.save(&ShelfSet::new()).unwrap();
    assert_eq!(store.load().unwrap(), ShelfSet::new());
    assert_eq!(dir_listing(tmp.path()), ["shelves.json"]);
}

#[test]
fn missing_files_load_as_empty_and_default_without_creating_anything() {
    let tmp = TempDir::new().unwrap();
    let shelves = JsonShelfStore::new(tmp.path().join("nope/shelves.json"));
    let settings = TomlSettingsStore::new(tmp.path().join("nope/config.toml"));
    assert_eq!(shelves.load().unwrap(), ShelfSet::new());
    assert_eq!(settings.load().unwrap(), Settings::default());
    assert!(dir_listing(tmp.path()).is_empty());
}

#[test]
fn corrupt_shelves_are_quarantined_and_next_load_is_empty() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("shelves.json");
    let store = JsonShelfStore::new(&path);
    for garbage in [
        "{not json",
        r#"{"version":2,"shelves":[],"last_used":null}"#,
        r#"{"version":1,"shelves":[],"last_used":"ghost"}"#,
    ] {
        assert_corrupt_is_quarantined(&path, garbage, || store.load(), ShelfSet::is_empty);
    }
    assert_eq!(
        dir_listing(tmp.path()).len(),
        3,
        "backups within one second do not overwrite each other: {:?}",
        dir_listing(tmp.path())
    );
}

#[test]
fn corrupt_settings_are_quarantined_and_next_load_is_default() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let store = TomlSettingsStore::new(&path);
    for garbage in ["seek_small = \"fast\"", "autoplay = = true"] {
        assert_corrupt_is_quarantined(
            &path,
            garbage,
            || store.load(),
            |s| *s == Settings::default(),
        );
    }
}

#[test]
fn settings_that_are_not_utf8_are_corrupt() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
    let store = TomlSettingsStore::new(&path);
    assert!(matches!(store.load(), Err(StoreError::Corrupt { .. })));
    assert_eq!(store.load().unwrap(), Settings::default());
}

#[test]
fn settings_ignore_unknown_keys_and_default_missing_ones() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    fs::write(
        &path,
        "loop = true\nfuture_option = 3\n\n[future_table]\nx = \"y\"\n",
    )
    .unwrap();
    let store = TomlSettingsStore::new(&path);
    assert_eq!(
        store.load().unwrap(),
        Settings {
            looping: true,
            ..Settings::default()
        }
    );
    assert!(
        path.exists(),
        "a forward-compatible file is not quarantined"
    );
}

#[test]
fn unreadable_path_is_an_io_error_not_corruption() {
    let tmp = TempDir::new().unwrap();
    let store = JsonShelfStore::new(tmp.path());
    assert!(matches!(store.load(), Err(StoreError::Io(_))));
    assert!(tmp.path().exists());
}

#[cfg(unix)]
mod failed_save {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct ReadOnlyDir(PathBuf);

    impl ReadOnlyDir {
        /// `None` when the process can write regardless of permissions (root).
        fn new(dir: &Path) -> Option<Self> {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
            let guard = Self(dir.to_owned());
            fs::File::create(dir.join("probe"))
                .is_err()
                .then_some(guard)
        }
    }

    impl Drop for ReadOnlyDir {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn failed_shelf_save_leaves_the_previous_file_intact() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("shelves.json");
        let store = JsonShelfStore::new(&path);
        let old = sample_shelves();
        store.save(&old).unwrap();
        let before = fs::read(&path).unwrap();

        let Some(_ro) = ReadOnlyDir::new(tmp.path()) else {
            eprintln!("skipped: running with permission override");
            return;
        };
        assert!(matches!(
            store.save(&ShelfSet::new()),
            Err(StoreError::Io(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(store.load().unwrap(), old);
        assert_eq!(dir_listing(tmp.path()), ["shelves.json"]);
    }

    #[test]
    fn failed_settings_save_leaves_the_previous_file_intact() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.toml");
        let store = TomlSettingsStore::new(&path);
        let old = sample_settings();
        store.save(&old).unwrap();

        let Some(_ro) = ReadOnlyDir::new(tmp.path()) else {
            eprintln!("skipped: running with permission override");
            return;
        };
        assert!(store.save(&Settings::default()).is_err());
        assert_eq!(store.load().unwrap(), old);
        assert_eq!(dir_listing(tmp.path()), ["config.toml"]);
    }
}

#[test]
fn default_paths_follow_xdg_layout() {
    let shelves = JsonShelfStore::default_path().expect("home dir known");
    let config = TomlSettingsStore::default_path().expect("home dir known");
    assert!(
        shelves.ends_with("samplebrowser/shelves.json"),
        "{shelves:?}"
    );
    assert!(config.ends_with("samplebrowser/config.toml"), "{config:?}");
}

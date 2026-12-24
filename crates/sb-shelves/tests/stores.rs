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
    assert_eq!(json["version"], 2);
    assert!(
        json.get("last_used").is_none(),
        "last_used moved to the state store (ADR-0035): {json}"
    );
}

#[test]
fn a_version_1_shelves_file_loads_with_last_used_dropped() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("shelves.json");
    fs::write(
        &path,
        r#"{"version":1,"shelves":[{"name":"Kicks","items":[{"path":"/s/kick 1.wav","region":null}]}],"last_used":"Kicks"}"#,
    )
    .unwrap();
    let store = JsonShelfStore::new(&path);
    let mut expected = ShelfSet::new();
    let kicks = ShelfName::new("Kicks").unwrap();
    expected.create(kicks.clone()).unwrap();
    expected
        .add(&kicks, ShelfItem::whole_file("/s/kick 1.wav"))
        .unwrap();
    assert_eq!(store.load().unwrap(), expected);

    // Re-saving writes the version 2 shape without the key.
    store.save(&expected).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["version"], 2);
    assert!(json.get("last_used").is_none(), "{json}");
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
        r#"{"version":3,"shelves":[]}"#,
        r#"{"version":2,"shelves":[{"name":"a","items":[]},{"name":"A","items":[]}]}"#,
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
fn invalid_settings_are_left_in_place_with_their_location() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let store = TomlSettingsStore::new(&path);
    for (text, at) in [
        ("loop = true\nseek_small = \"fast\"\n", "line 2, column 14"),
        ("# mine\nautoplay = = true\n", "line 2, column 12"),
    ] {
        fs::write(&path, text).unwrap();
        let Err(StoreError::Invalid {
            path: reported,
            reason,
        }) = store.load()
        else {
            panic!("{text:?} must be reported as Invalid");
        };
        assert_eq!(reported, path);
        assert!(reason.starts_with(at), "{at} expected in {reason:?}");
        assert!(!reason.contains('\n'), "one line: {reason:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "file untouched");
        assert_eq!(dir_listing(tmp.path()), ["config.toml"], "no backup made");
    }
}

#[test]
fn settings_that_are_not_utf8_are_invalid_and_kept() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
    let store = TomlSettingsStore::new(&path);
    assert!(matches!(store.load(), Err(StoreError::Invalid { .. })));
    assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe, 0x00]);
}

#[test]
fn saving_over_a_file_that_no_longer_parses_writes_nothing() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    fs::write(&path, "[theme\npalette = \"mocha\"\n").unwrap();
    let store = TomlSettingsStore::new(&path);
    assert!(matches!(
        store.save(&sample_settings()),
        Err(StoreError::Invalid { .. })
    ));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "[theme\npalette = \"mocha\"\n"
    );
    assert_eq!(dir_listing(tmp.path()), ["config.toml"]);
}

const HAND_EDITED: &str = r##"# samplebrowser config, edited by hand

# louder please
autoplay = false   # keep this comment
seek_small = "1%"
custom_flag = "kept"

[theme]
palette = "mocha" # the dark one
accent = "mauve"

[theme.colors]
blue = "#89b4fa"
"##;

#[test]
fn saving_rewrites_only_the_settings_keys_and_keeps_everything_else() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    fs::write(&path, HAND_EDITED).unwrap();
    let store = TomlSettingsStore::new(&path);
    let mut settings = store.load().unwrap();
    assert_eq!(settings.seek_small, "1%".parse::<SeekStep>().unwrap());
    settings.autoplay = true;
    settings.last_root = Some("/samples".into());
    store.save(&settings).unwrap();

    let saved = fs::read_to_string(&path).unwrap();
    assert_eq!(store.load().unwrap(), settings);
    let expected_head = "# samplebrowser config, edited by hand\n\n# louder please\nautoplay = true   # keep this comment\nseek_small = \"1%\"\ncustom_flag = \"kept\"\n";
    assert!(saved.starts_with(expected_head), "head changed:\n{saved}");
    let tail = &HAND_EDITED[HAND_EDITED.find("\n[theme]").unwrap()..];
    assert!(saved.ends_with(tail), "theme tables changed:\n{saved}");
    for key in [
        "seek_large",
        "loop",
        "audition_debounce_ms",
        "audition_restored",
        "last_root = \"/samples\"",
    ] {
        let at = saved
            .find(key)
            .unwrap_or_else(|| panic!("{key} missing:\n{saved}"));
        assert!(
            at < saved.find("[theme]").unwrap(),
            "{key} must stay a top-level key, above the tables:\n{saved}"
        );
    }
}

#[test]
fn saving_unchanged_settings_leaves_a_hand_edited_file_byte_for_byte() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let store = TomlSettingsStore::new(&path);
    store.save(&sample_settings()).unwrap();
    let mut text = fs::read_to_string(&path).unwrap();
    text = format!("# top\n{text}\n[theme]\nfont = \"Iosevka\"\n");
    fs::write(&path, &text).unwrap();
    store.save(&store.load().unwrap()).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn a_cleared_option_is_removed_from_the_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let store = TomlSettingsStore::new(&path);
    store.save(&sample_settings()).unwrap();
    let cleared = Settings {
        export_root: None,
        ..sample_settings()
    };
    store.save(&cleared).unwrap();
    assert_eq!(store.load().unwrap(), cleared);
    assert!(!fs::read_to_string(&path).unwrap().contains("export_root"));
}

#[cfg(unix)]
#[test]
fn saving_through_a_symlink_keeps_the_link() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("dotfiles/config.toml");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "[theme]\naccent = \"blue\"\n").unwrap();
    let link = tmp.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    TomlSettingsStore::new(&link)
        .save(&sample_settings())
        .unwrap();
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let saved = fs::read_to_string(&target).unwrap();
    assert!(
        saved.contains("accent = \"blue\"") && saved.contains("loop = true"),
        "{saved}"
    );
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

#[derive(serde::Serialize)]
struct Pane {
    height: f32,
}

#[test]
fn a_saved_table_replaces_its_keys_and_keeps_the_rest_of_the_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let original = "\
autoplay = false

[theme]
# hand-written
accent = \"peach\"

[pane]
# dragged by the app
height = 100.0
stale = 1
";
    fs::write(&path, original).unwrap();
    let store = TomlSettingsStore::new(&path);
    store.save_table("pane", &Pane { height: 250.0 }).unwrap();
    store.save(&sample_settings()).unwrap();

    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("# hand-written\naccent = \"peach\""),
        "{text}"
    );
    assert!(
        text.contains("# dragged by the app\nheight = 250.0"),
        "{text}"
    );
    assert!(!text.contains("stale"), "{text}");
    assert_eq!(store.load().unwrap(), sample_settings());
}

#[test]
fn a_table_is_created_in_a_missing_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("new/config.toml");
    let store = TomlSettingsStore::new(&path);
    store.save_table("pane", &Pane { height: 90.0 }).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "[pane]\nheight = 90.0\n"
    );
}

#[test]
fn a_table_is_not_saved_into_an_invalid_file_or_over_a_plain_key() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let store = TomlSettingsStore::new(&path);
    for original in ["autoplay = = true\n", "pane = 3\n"] {
        fs::write(&path, original).unwrap();
        let result = store.save_table("pane", &Pane { height: 90.0 });
        assert!(
            matches!(result, Err(StoreError::Invalid { .. })),
            "{result:?}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}

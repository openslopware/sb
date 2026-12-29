//! The real app over real adapters (the player rendering into a capture, filesystem
//! library, analysis engine, stores and exporter on a tempdir), driven by scripted keys.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use samplebrowser::Cli;
use sb_core::{
    AdapterEvent, AppHandle, Codec, Frame, IndexPersistence, Key, Modal, Pane, PlayState,
    ScanCoverage, ShelfName, ShelfRow, ViewModel,
};

fn playing(name: &str) -> impl Fn(&ViewModel) -> bool + '_ {
    move |v| {
        v.now_playing
            .as_ref()
            .is_some_and(|np| np.name == name && np.state == PlayState::Playing)
    }
}

fn state(v: &ViewModel) -> Option<PlayState> {
    v.now_playing.as_ref().map(|np| np.state)
}

fn position(v: &ViewModel) -> Option<Frame> {
    v.now_playing.as_ref().map(|np| np.position)
}

fn shelf(name: &str) -> impl Fn(&ShelfRow) -> bool + '_ {
    move |r| matches!(r, ShelfRow::Shelf { name: n, .. } if n == name)
}

fn shelves(v: &ViewModel) -> Vec<(String, usize, bool)> {
    v.shelves
        .rows
        .iter()
        .filter_map(|r| match r {
            ShelfRow::Shelf {
                name,
                count,
                last_used,
                ..
            } => Some((name.clone(), *count, *last_used)),
            ShelfRow::Member { .. } => None,
        })
        .collect()
}

fn add_via_picker(d: &mut Driver, shelf: &str) {
    d.ch('s');
    assert!(matches!(d.view().modal, Some(Modal::ShelfPicker { .. })));
    d.text(shelf);
    d.key(Key::Enter);
    assert_eq!(d.view().modal, None, "picker closes after adding");
}

fn media_snapshot(root: &Path) -> Vec<(PathBuf, bool, u64, Option<SystemTime>)> {
    fn visit(dir: &Path, root: &Path, entries: &mut Vec<(PathBuf, bool, u64, Option<SystemTime>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap();
            if relative == Path::new(".samplebrowser") {
                continue;
            }
            let file_type = entry.file_type().unwrap();
            let metadata = entry.metadata().unwrap();
            entries.push((
                relative.to_path_buf(),
                file_type.is_dir(),
                metadata.len(),
                metadata.modified().ok(),
            ));
            if file_type.is_dir() {
                visit(&path, root, entries);
            }
        }
    }

    let mut entries = Vec::new();
    visit(root, root, &mut entries);
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

#[test]
fn browse_audition_shelve_export_and_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    let kick = noise_wav(&lib.join("drums/kicks/kick.wav"), 1.0, 1);
    let snare = noise_wav(&lib.join("drums/kicks/snare.wav"), 1.0, 2);
    let loop_kick = noise_wav(&lib.join("loops/kick.wav"), 1.0, 3);
    let groove = noise_wav(&lib.join("loops/loop.wav"), 0.5, 4);
    let locations = locations(tmp.path());

    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    d.wait("root listing", |v| v.tree.rows.len() == 2);
    assert_eq!(tree(&d), ["drums/", "loops/"]);

    // Expand a nested directory.
    d.key(Key::Enter);
    d.wait("drums listing", |v| v.tree.rows.len() == 3);
    d.tree_cursor_to(1, "kicks");
    d.key(Key::Enter);
    d.wait("kicks listing", |v| v.tree.rows.len() == 5);
    assert_eq!(
        tree(&d),
        [
            "drums/",
            "  kicks/",
            "    kick.wav",
            "    snare.wav",
            "loops/"
        ]
    );

    // Audition: landing on a file plays it after the debounce, and both facets arrive.
    d.tree_cursor_to(2, "kick.wav");
    d.wait("kick.wav playing", playing("kick.wav"));
    d.wait("properties and peaks", |v| {
        v.now_playing
            .as_ref()
            .is_some_and(|np| np.properties.is_some() && np.peaks.is_some())
    });
    let np = d.view().now_playing.clone().unwrap();
    assert_eq!(np.path, kick);
    assert_eq!((np.frames, np.sample_rate), (Some(44_100), Some(RATE)));
    let props = np.properties.unwrap();
    assert_eq!(
        (
            props.sample_rate,
            props.channels,
            props.bit_depth,
            props.codec
        ),
        (RATE, 2, Some(16), Codec::Wav)
    );
    assert_eq!(np.peaks.unwrap().frames, 44_100);
    d.run_for(Duration::from_millis(200));
    assert!(d.audible_samples() > 1000, "the player renders the file");

    // Seek by small (2% = 882 frames) and large (10% = 4410 frames) steps from a stop.
    d.key(Key::Esc);
    assert_eq!(state(d.view()), Some(PlayState::Stopped));
    assert_eq!(position(d.view()), Some(Frame(0)));
    d.key(Key::Right);
    d.wait("small step", |v| position(v) == Some(Frame(882)));
    d.shift(Key::Right);
    d.wait("large step", |v| position(v) == Some(Frame(5_292)));
    d.shift(Key::Left);
    d.wait("large step back", |v| position(v) == Some(Frame(882)));

    // Loop: a 1 s file keeps playing past its end, and ends once the loop is off.
    d.ch('L');
    assert!(d.view().looping);
    d.key(Key::Space);
    d.wait("playing again", playing("kick.wav"));
    d.run_for(Duration::from_millis(1_600));
    assert_eq!(state(d.view()), Some(PlayState::Playing), "still looping");
    assert!(d.audible_samples() > 1000);
    d.ch('L');
    assert!(!d.view().looping);
    d.wait("end of file", |v| state(v) == Some(PlayState::Stopped));

    // Shelves: create one inline, add a second file with `S`, add to a second shelf.
    add_via_picker(&mut d, "drums");
    d.tree_cursor_to(2, "snare.wav");
    d.ch('S');
    d.tree_cursor_to(0, "loops");
    d.key(Key::Enter);
    d.wait("loops listing", |v| v.tree.rows.len() == 7);
    d.tree_cursor_to(1, "kick.wav");
    add_via_picker(&mut d, "loops");
    add_via_picker(&mut d, "drums");
    d.tree_cursor_to(1, "loop.wav");
    add_via_picker(&mut d, "loops");
    let kick_row = d.view().tree.rows.iter().find(|r| r.name == "kick.wav");
    assert_eq!(kick_row.unwrap().shelves, ["drums"]);
    assert_eq!(
        shelves(d.view()),
        [("drums".into(), 3, false), ("loops".into(), 2, true)]
    );

    // Remove the snare from the drums shelf in the shelves pane.
    d.key(Key::Tab);
    assert_eq!(d.view().focus, Pane::Shelves);
    d.shelf_cursor_to(shelf("drums"));
    d.key(Key::Enter);
    d.shelf_cursor_to(|r| matches!(r, ShelfRow::Member { name, .. } if name == "snare.wav"));
    d.ch('d');
    assert_eq!(shelves(d.view())[0], ("drums".into(), 2, false));

    // Export both shelves: flat copies, the clashing name suffixed.
    d.shelf_cursor_to(shelf("drums"));
    d.ch('E');
    d.wait("drums exported", |v| {
        v.status
            .as_ref()
            .is_some_and(|s| s.text.starts_with("exported \"drums\": 2 copied"))
    });
    d.shelf_cursor_to(shelf("loops"));
    d.ch('E');
    d.wait("loops exported", |v| {
        v.status
            .as_ref()
            .is_some_and(|s| s.text.starts_with("exported \"loops\": 2 copied"))
    });
    let export = tmp.path().join("export");
    let listing = |dir: &str| {
        let mut names: Vec<String> = fs::read_dir(export.join(dir))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(listing("drums"), ["kick-2.wav", "kick.wav"]);
    assert_eq!(listing("loops"), ["kick.wav", "loop.wav"]);
    let same = |copy: &str, source: &std::path::Path| {
        assert_eq!(
            fs::read(export.join(copy)).unwrap(),
            fs::read(source).unwrap(),
            "{copy}"
        );
    };
    same("drums/kick.wav", &kick);
    same("drums/kick-2.wav", &loop_kick);
    same("loops/kick.wav", &loop_kick);
    same("loops/loop.wav", &groove);
    assert!(
        !export.join("drums/snare.wav").exists(),
        "{snare:?} removed"
    );

    // A setting change and quit, then a restart without ROOT restores everything.
    d.key(Key::Tab);
    d.ch('a');
    assert!(!d.view().autoplay);
    d.ch('q');
    assert!(d.app.should_quit());
    d.app.close();
    drop(d);

    // ADR-0035: the last-used shelf is app state in the `[shelves]` table of state.toml,
    // written by the debounced store and forced out by `close()`; shelves.json (format v2)
    // holds shelf data only.
    assert_eq!(
        shelves_state(&locations).last_used,
        Some(ShelfName::new("loops").expect("a valid shelf name")),
        "the last-used shelf is in the [shelves] table of state.toml"
    );
    let shelves_json = fs::read_to_string(&locations.shelves).unwrap();
    assert!(
        !shelves_json.contains("last_used"),
        "shelves.json v2 holds no app state: {shelves_json}"
    );

    let mut d = Driver::start(Cli::default(), &locations);
    assert_eq!(d.view().root, lib, "last_root restored");
    assert!(!d.view().autoplay, "settings restored");
    assert_eq!(
        shelves(d.view()),
        [("drums".into(), 2, false), ("loops".into(), 2, true)],
        "shelves and the last-used shelf restored from state.toml"
    );
    d.wait("expanded tree and selected file after restart", |v| {
        v.tree.rows.len() == 7
            && v.tree.cursor.is_some_and(|cursor| {
                v.tree.rows[cursor].depth == 1 && v.tree.rows[cursor].name == "loop.wav"
            })
    });
    assert_eq!(
        tree(&d),
        [
            "drums/",
            "  kicks/",
            "    kick.wav",
            "    snare.wav",
            "loops/",
            "  kick.wav",
            "  loop.wav"
        ]
    );
}

#[test]
fn startup_scan_reports_status_and_nested_browsing_with_a_persistent_index() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("alpha/nested")).unwrap();
    fs::create_dir_all(lib.join("bulk")).unwrap();
    fs::create_dir_all(lib.join("empty")).unwrap();
    fs::write(lib.join("alpha/nested/kick.wav"), b"").unwrap();
    fs::write(lib.join("alpha/nested/notes.txt"), b"not audio").unwrap();
    fs::write(lib.join("cover.jpg"), b"not audio").unwrap();
    for n in 0..250 {
        fs::write(lib.join(format!("bulk/sample-{n:03}.wav")), b"").unwrap();
    }
    let before = media_snapshot(&lib);
    let locations = locations(tmp.path());

    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    d.wait("root listing and initial index status", |v| {
        v.tree.rows.len() == 3 && v.index_status.is_some()
    });
    assert_eq!(tree(&d), ["alpha/", "bulk/", "empty/"]);

    d.key(Key::Enter);
    d.wait("alpha listing", |v| v.tree.rows.len() == 4);
    d.tree_cursor_to(1, "nested");
    d.key(Key::Enter);
    d.wait("nested listing", |v| v.tree.rows.len() == 5);
    assert_eq!(
        tree(&d),
        ["alpha/", "  nested/", "    kick.wav", "bulk/", "empty/"]
    );

    d.wait("completed index", |v| {
        v.index_status
            .as_ref()
            .is_some_and(|status| status.coverage != ScanCoverage::Building)
    });
    let status = d.view().index_status.clone().unwrap();
    assert_eq!(status.root, lib);
    assert_eq!(status.generation, 1);
    assert_eq!(status.coverage, ScanCoverage::Complete);
    assert_eq!(status.persistence, IndexPersistence::RootLocal);
    assert_eq!(
        (status.directories, status.files, status.errors),
        (5, 251, 0)
    );
    assert_eq!(
        media_snapshot(&lib),
        before,
        "media files are untouched; only the app-owned index is added"
    );
    assert!(lib.join(".samplebrowser/index.sqlite").is_file());
}

#[test]
fn complete_index_search_filters_and_reveals_on_demand() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("alpha/nested")).unwrap();
    fs::write(lib.join("alpha/nested/deep-only.wav"), b"").unwrap();
    fs::write(lib.join("z-deep-only.wav"), b"").unwrap();
    let before = media_snapshot(&lib);
    let locations = locations(tmp.path());
    let mut d = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    d.wait("complete index", |v| {
        v.index_status
            .as_ref()
            .is_some_and(|status| status.coverage == ScanCoverage::Complete)
            && v.tree.rows.len() == 2
    });
    d.ch('a');
    assert!(!d.view().autoplay, "empty fixtures must not be auditioned");

    d.ch('/');
    assert!(d.view().search.focused, "slash focuses the search input");
    d.text("deep-only");
    assert_eq!(
        tree(&d),
        ["z-deep-only.wav"],
        "the loaded-row filter applies live; unlisted alpha/ hides until the index answers"
    );
    d.key(Key::Enter);
    assert!(!d.view().search.focused);
    d.wait("index answer keeps the hit directory visible", |v| {
        v.status
            .as_ref()
            .is_some_and(|status| status.text == "2 library matches for \"deep-only\"")
            && v.tree
                .rows
                .iter()
                .any(|row| row.name == "alpha" && row.search_hits == Some(1))
    });
    assert_eq!(
        tree(&d),
        ["alpha/", "z-deep-only.wav"],
        "results badge the hit directory but never move the cursor"
    );

    d.ch('n');
    d.wait("n reveals the first hit on demand", |v| {
        v.tree.cursor.is_some_and(|cursor| {
            v.tree.rows[cursor].depth == 2 && v.tree.rows[cursor].name == "deep-only.wav"
        })
    });
    assert_eq!(
        tree(&d),
        [
            "alpha/",
            "  nested/",
            "    deep-only.wav",
            "z-deep-only.wav"
        ]
    );

    // Collapse the revealed ancestors. A browser search can now reach only the root hit;
    // incorrectly searching the older Complete snapshot would reveal alpha/nested again.
    d.ch('g');
    d.key(Key::Backspace);
    assert_eq!(tree(&d), ["alpha/", "z-deep-only.wav"]);
    let mut rescan = d.view().index_status.clone().unwrap();
    rescan.generation += 1;
    rescan.coverage = ScanCoverage::Building;
    d.sink
        .emit(AdapterEvent::IndexStatusChanged { status: rescan });
    d.app.tick();
    d.ch('n');
    assert_eq!(
        d.view()
            .tree
            .cursor
            .map(|cursor| d.view().tree.rows[cursor].name.as_str()),
        Some("z-deep-only.wav"),
        "the current Building generation jumps between the loaded matches, not the older snapshot"
    );
    assert_eq!(tree(&d), ["alpha/", "z-deep-only.wav"]);
    assert_eq!(
        media_snapshot(&lib),
        before,
        "media files are untouched; only the app-owned index is added"
    );
    assert!(lib.join(".samplebrowser/index.sqlite").is_file());
}

#[test]
fn a_vanished_last_root_falls_back_to_home_and_corrupt_stores_still_start() {
    let tmp = tempfile::tempdir().unwrap();
    let locations = locations(tmp.path());
    fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
    fs::write(&locations.config, "last_root = \"/no/such/dir\"\n").unwrap();
    fs::create_dir_all(locations.shelves.parent().unwrap()).unwrap();
    fs::write(&locations.shelves, "{ not json").unwrap();
    fs::create_dir_all(locations.state.parent().unwrap()).unwrap();
    fs::write(&locations.state, "{ not toml").unwrap();

    let d = Driver::start(Cli::default(), &locations);
    assert_eq!(d.view().root, locations.home);
    let status = d.view().status.clone().expect("a warning");
    assert_eq!(status.level, sb_core::Level::Warn, "{}", status.text);
    assert!(shelves(d.view()).is_empty());
}

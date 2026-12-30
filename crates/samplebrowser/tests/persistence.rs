mod common;

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use samplebrowser::Cli;
use sb_core::{
    AdapterEvent, AppHandle, Basis, EntryKind, EventQueue, Facet, FacetFile, FacetKey, FacetKind,
    FacetValue, FileStamp, IndexNode, IndexPersistence, IndexSearchQuery, IndexSearchResults,
    IndexStatus, Key, Library, LibrarySnapshot, ScanCheckpoint, ScanCoverage, Tempo,
};
use sb_library::{FsLibrary, FsLibraryOptions};

fn print_status(status: &IndexStatus) {
    println!(
        "SB_STATUS coverage={:?} persistence={:?} generation={} directories={} files={} errors={}",
        status.coverage,
        status.persistence,
        status.generation,
        status.directories,
        status.files,
        status.errors
    );
    std::io::stdout().flush().unwrap();
}

fn parse_status(line: &str) -> HashMap<String, String> {
    line.trim()
        .strip_prefix("SB_STATUS ")
        .expect("status prefix")
        .split_whitespace()
        .map(|field| {
            let (key, value) = field.split_once('=').expect("status key=value");
            (key.to_owned(), value.to_owned())
        })
        .collect()
}

fn terminal_status(queue: &EventQueue) -> IndexStatus {
    loop {
        match queue.recv_timeout(TIMEOUT) {
            Some(AdapterEvent::IndexStatusChanged { status })
                if status.coverage != ScanCoverage::Building =>
            {
                return status;
            }
            Some(AdapterEvent::IndexStatusChanged { .. }) => {}
            other => panic!("expected a terminal index status, got {other:?}"),
        }
    }
}

fn search_results(queue: &EventQueue) -> IndexSearchResults {
    loop {
        match queue.recv_timeout(TIMEOUT) {
            Some(AdapterEvent::IndexSearched { results }) => return results,
            Some(AdapterEvent::IndexStatusChanged { .. }) => {}
            other => panic!("expected index search results, got {other:?}"),
        }
    }
}

fn helper_command(mode: &str, root: &Path, locations: &Path) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .arg("persistence_process_helper")
        .arg("--exact")
        .arg("--nocapture")
        .env("SB_PERSISTENCE_HELPER", mode)
        .env("SB_PERSISTENCE_ROOT", root)
        .env("SB_PERSISTENCE_LOCATIONS", locations);
    command
}

fn run_helper(mode: &str, root: &Path, locations: &Path) -> HashMap<String, String> {
    let output = helper_command(mode, root, locations).output().unwrap();
    assert!(
        output.status.success(),
        "helper failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| line.starts_with("SB_STATUS "))
        .map(parse_status)
        .expect("helper status line")
}

#[test]
fn persistence_process_helper() {
    let Ok(mode) = env::var("SB_PERSISTENCE_HELPER") else {
        return;
    };
    let root = PathBuf::from(env::var_os("SB_PERSISTENCE_ROOT").unwrap());
    let locations = locations(Path::new(&env::var_os("SB_PERSISTENCE_LOCATIONS").unwrap()));
    let mut driver = Driver::start(
        Cli {
            root: Some(root),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    driver.wait("terminal index and tempo drain", |view| {
        view.index_status.as_ref().is_some_and(|status| {
            status.coverage != ScanCoverage::Building && !status.tempo_running
        })
    });
    let status = driver.view().index_status.clone().unwrap();
    print_status(&status);
    if mode == "hold" {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
    } else {
        assert_eq!(mode, "once");
    }
}

#[test]
fn persistent_generation_survives_process_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("kick.wav"), b"").unwrap();

    let first = run_helper("once", &lib, tmp.path());
    assert_eq!(first["coverage"], "Complete");
    assert_eq!(first["persistence"], "RootLocal");
    assert_eq!(first["generation"], "1");
    let second = run_helper("once", &lib, tmp.path());
    assert_eq!(second["coverage"], "Complete");
    assert_eq!(second["persistence"], "RootLocal");
    assert_eq!(second["generation"], "2");
    assert!(lib.join(".samplebrowser/index.sqlite").is_file());
}

#[test]
fn restored_snapshot_search_reveals_ancestors_after_process_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("alpha/nested")).unwrap();
    fs::write(lib.join("alpha/nested/deep-only.wav"), b"").unwrap();
    fs::write(lib.join("z-deep-only.wav"), b"").unwrap();
    let first = run_helper("once", &lib, tmp.path());
    assert_eq!(first["generation"], "1");
    assert_eq!(first["persistence"], "RootLocal");

    let locations = locations(tmp.path());
    let mut driver = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    driver.wait("complete rescanned snapshot after restart", |view| {
        view.index_status.as_ref().is_some_and(|status| {
            status.coverage == ScanCoverage::Complete && status.generation == 2
        })
    });
    assert_eq!(
        driver.view().index_status.as_ref().unwrap().persistence,
        IndexPersistence::RootLocal
    );
    driver.ch('a');
    driver.ch('/');
    driver.text("deep-only");
    driver.key(Key::Enter);
    driver.wait("index answer from the restored snapshot", |view| {
        view.status
            .as_ref()
            .is_some_and(|status| status.text.contains(&format!("for {:?}", "deep-only")))
    });
    driver.ch('n');
    driver.wait("nested hit from the restored tree", |view| {
        view.tree.rows.len() == 4
            && view.tree.cursor.is_some_and(|cursor| {
                view.tree.rows[cursor].depth == 2 && view.tree.rows[cursor].name == "deep-only.wav"
            })
    });
    assert_eq!(
        tree(&driver),
        [
            "alpha/",
            "  nested/",
            "    deep-only.wav",
            "z-deep-only.wav"
        ]
    );
    assert_eq!(
        driver.view().status.as_ref().unwrap().text,
        "2 library matches for \"deep-only\""
    );
}

#[test]
fn second_process_shares_the_index_while_the_first_is_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("kick.wav"), b"").unwrap();

    let mut first = helper_command("hold", &lib, tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(first.stdout.take().unwrap());
    let mut line = String::new();
    let first_status = loop {
        line.clear();
        assert!(
            lines.read_line(&mut line).unwrap() > 0,
            "first helper exited"
        );
        if line.starts_with("SB_STATUS ") {
            break parse_status(&line);
        }
    };
    assert_eq!(first_status["persistence"], "RootLocal");
    assert_eq!(first_status["generation"], "1");

    // The first process is idle and holds no lock between operations, so the second process
    // shares the same root-local store instead of falling back to a divergent database.
    let second = run_helper("once", &lib, tmp.path());
    assert_eq!(second["coverage"], "Complete");
    assert_eq!(second["persistence"], "RootLocal");
    assert_eq!(second["generation"], "2");

    first.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(first.wait().unwrap().success());
    let third = run_helper("once", &lib, tmp.path());
    assert_eq!(third["persistence"], "RootLocal");
    assert_eq!(third["generation"], "3");
}

#[test]
fn sqlite_building_checkpoint_resumes_counters_retained_nodes_and_search() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("old")).unwrap();
    fs::write(lib.join("new.wav"), b"").unwrap();
    fs::write(lib.join("old/keep.wav"), b"").unwrap();
    let locations = locations(tmp.path());
    let canonical = fs::canonicalize(&lib).unwrap();
    let old_nodes = vec![
        IndexNode::new(PathBuf::from("old"), EntryKind::Dir, FileStamp::default()),
        IndexNode::new(
            PathBuf::from("old/keep.wav"),
            EntryKind::File,
            FileStamp::default(),
        ),
    ];

    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    selected
        .store
        .publish(&LibrarySnapshot {
            generation: 1,
            nodes: old_nodes.clone(),
        })
        .unwrap();
    selected
        .store
        .save_checkpoint(&ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Building,
            working: vec![IndexNode::new(
                PathBuf::from("new.wav"),
                EntryKind::File,
                FileStamp::default(),
            )],
            retained: old_nodes,
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: Vec::new(),
            directories: 1,
            files: 1,
            errors: 0,
            skipped: 0,
        })
        .unwrap();
    assert_eq!(selected.store.resume_generation(), Some(2));
    drop(selected);

    // Reopen the store and adapter as a new process would; no frontend listing is injected.
    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    let store = selected.store.clone();
    let (sink, queue, _wake) = sb_core::event_channel();
    let library = FsLibrary::new(sink, store.clone());
    assert!(library.scan(&lib));
    let status = terminal_status(&queue);
    assert_eq!(status.coverage, ScanCoverage::Complete);
    assert_eq!(status.persistence, IndexPersistence::RootLocal);
    assert_eq!(status.generation, 2, "the Building generation is resumed");
    assert_eq!(
        (status.directories, status.files, status.errors),
        (1, 1, 0),
        "the persisted counters are retained"
    );

    let stored = store.load().unwrap();
    let active = stored.active.unwrap();
    assert_eq!(active.generation, 2);
    assert!(
        active
            .nodes
            .iter()
            .any(|node| node.path == Path::new("old/keep.wav")),
        "the retained subtree is published after the resumed scan"
    );
    assert!(stored.checkpoint.is_none());

    assert!(library.search(IndexSearchQuery {
        root: lib.clone(),
        generation: 2,
        query_id: 1,
        term: "keep".into(),
        limit: NonZeroUsize::new(10).unwrap(),
    }));
    let results = search_results(&queue);
    assert_eq!(results.hits.len(), 1);
    assert_eq!(results.hits[0].path, lib.join("old/keep.wav"));
}

#[test]
fn reindex_suppresses_building_resume_and_rebuilds_from_the_root() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("new.wav"), b"").unwrap();
    fs::write(lib.join("keep.txt"), b"user data").unwrap();
    let locations = locations(tmp.path());
    let canonical = fs::canonicalize(&lib).unwrap();
    let stale = IndexNode::new(
        PathBuf::from("checkpoint-only.wav"),
        EntryKind::File,
        FileStamp::default(),
    );

    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    selected
        .store
        .publish(&LibrarySnapshot {
            generation: 1,
            nodes: vec![stale.clone()],
        })
        .unwrap();
    selected
        .store
        .save_checkpoint(&ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Building,
            working: vec![stale],
            retained: Vec::new(),
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: Vec::new(),
            directories: 1,
            files: 1,
            errors: 0,
            skipped: 0,
        })
        .unwrap();
    assert_eq!(selected.store.resume_generation(), Some(2));
    let facet_file = FacetFile::read(&lib.join("new.wav"), Some(&lib)).unwrap();
    let facet_key = FacetKey {
        provider: "tempo".into(),
        version: "3".into(),
        kind: FacetKind::Tempo,
    };
    selected
        .store
        .put(
            &facet_file,
            facet_key.clone(),
            Facet {
                value: FacetValue::Tempo(Tempo {
                    bpm: 120.0,
                    basis: Basis::Signal,
                    map: None,
                }),
                confidence: Some(0.9),
            },
        )
        .unwrap();
    assert!(
        selected
            .store
            .get(&facet_file, &facet_key)
            .unwrap()
            .is_some()
    );
    drop(selected);

    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    let store = selected.store.clone();
    let (sink, queue, _wake) = sb_core::event_channel();
    let library = FsLibrary::with_options(
        sink,
        store.clone(),
        FsLibraryOptions {
            reindex: true,
            ..FsLibraryOptions::default()
        },
    );
    assert!(library.scan(&lib));
    let status = terminal_status(&queue);
    assert_eq!(status.coverage, ScanCoverage::Complete);
    assert_eq!(
        status.generation, 3,
        "the old Building generation is not resumed"
    );
    assert!(
        store.get(&facet_file, &facet_key).unwrap().is_none(),
        "reindex cleared the persisted tempo facet on the index worker"
    );
    assert_eq!(
        (status.directories, status.files, status.errors),
        (1, 1, 0),
        "counters come from a fresh root traversal"
    );

    let stored = store.load().unwrap();
    let active = stored.active.unwrap();
    assert_eq!(active.generation, 3);
    assert_eq!(
        active
            .nodes
            .iter()
            .map(|node| node.path.as_path())
            .collect::<Vec<_>>(),
        [Path::new("new.wav")]
    );
    assert!(stored.checkpoint.is_none());
    assert_eq!(fs::read(lib.join("keep.txt")).unwrap(), b"user data");
    assert!(lib.join(".samplebrowser/index.sqlite").is_file());
}

#[test]
fn sqlite_degraded_checkpoint_retries_in_a_fresh_generation_without_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("old")).unwrap();
    fs::write(lib.join("new.wav"), b"").unwrap();
    fs::write(lib.join("old/keep.wav"), b"").unwrap();
    let locations = locations(tmp.path());
    let canonical = fs::canonicalize(&lib).unwrap();
    let old_nodes = vec![
        IndexNode::new(PathBuf::from("old"), EntryKind::Dir, FileStamp::default()),
        IndexNode::new(
            PathBuf::from("old/keep.wav"),
            EntryKind::File,
            FileStamp::default(),
        ),
    ];
    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    selected
        .store
        .publish(&LibrarySnapshot {
            generation: 1,
            nodes: old_nodes.clone(),
        })
        .unwrap();
    selected
        .store
        .save_checkpoint(&ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Degraded,
            working: vec![IndexNode::new(
                PathBuf::from("new.wav"),
                EntryKind::File,
                FileStamp::default(),
            )],
            retained: old_nodes,
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: Vec::new(),
            directories: 1,
            files: 1,
            errors: 1,
            skipped: 0,
        })
        .unwrap();
    assert_eq!(selected.store.resume_generation(), None);
    drop(selected);

    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    let store = selected.store.clone();
    let (sink, queue, _wake) = sb_core::event_channel();
    let library = FsLibrary::new(sink, store.clone());
    assert!(library.scan(&lib));
    let status = terminal_status(&queue);
    assert_eq!(status.coverage, ScanCoverage::Complete);
    assert_eq!(
        status.generation, 3,
        "Degraded state gets a fresh generation"
    );
    assert_eq!(
        (status.directories, status.files, status.errors),
        (2, 2, 0),
        "retry counters start from the new traversal"
    );
    let active = store.load().unwrap().active.unwrap();
    assert_eq!(active.generation, 3);
    assert!(
        active
            .nodes
            .iter()
            .any(|node| node.path == Path::new("old/keep.wav")),
        "the retry did not delete the retained subtree"
    );
    assert!(library.search(IndexSearchQuery {
        root: lib.clone(),
        generation: 3,
        query_id: 1,
        term: "keep".into(),
        limit: NonZeroUsize::new(10).unwrap(),
    }));
    assert_eq!(
        search_results(&queue).hits[0].path,
        lib.join("old/keep.wav")
    );
}

#[cfg(unix)]
fn relative_dot_alias(from: &Path, to: &Path) -> PathBuf {
    use std::path::Component;

    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    let mut alias = PathBuf::new();
    for component in &from[common..] {
        if matches!(component, Component::Normal(_)) {
            alias.push("..");
        }
    }
    for component in &to[common..] {
        alias.push(component.as_os_str());
    }
    alias.push(".");
    alias
}

#[cfg(unix)]
#[test]
fn relative_dot_root_preserves_raw_echo_settings_session_and_search() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join("alpha/nested")).unwrap();
    fs::write(lib.join("alpha/nested/kick.wav"), b"").unwrap();
    let alias = relative_dot_alias(&env::current_dir().unwrap(), &lib);
    assert!(alias.is_relative());
    assert!(alias.as_os_str().as_bytes().ends_with(b"/."));
    assert_eq!(
        fs::canonicalize(&alias).unwrap(),
        fs::canonicalize(&lib).unwrap()
    );
    let locations = locations(tmp.path());
    let mut driver = Driver::start(
        Cli {
            root: Some(alias.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    driver.wait("complete index through relative alias", |view| {
        view.index_status
            .as_ref()
            .is_some_and(|status| status.coverage == ScanCoverage::Complete)
    });
    assert_eq!(
        driver.view().root.as_os_str().as_bytes(),
        alias.as_os_str().as_bytes()
    );
    assert_eq!(
        driver
            .view()
            .index_status
            .as_ref()
            .unwrap()
            .root
            .as_os_str()
            .as_bytes(),
        alias.as_os_str().as_bytes()
    );
    driver.ch('a');
    driver.ch('/');
    driver.text("kick");
    driver.key(Key::Enter);
    driver.wait("index answer through relative alias", |view| {
        view.status
            .as_ref()
            .is_some_and(|status| status.text.contains(&format!("for {:?}", "kick")))
    });
    driver.ch('n');
    driver.wait("search hit through relative alias", |view| {
        view.tree
            .cursor
            .is_some_and(|cursor| view.tree.rows[cursor].name == "kick.wav")
    });
    driver.ch('q');
    assert!(driver.app.should_quit());
    driver.app.close();
    drop(driver);

    let config = fs::read_to_string(&locations.config).unwrap();
    let state = fs::read_to_string(&locations.state).unwrap();
    let serialized = format!("\"{}\"", alias.display());
    assert!(config.contains(&serialized), "{config}");
    assert!(state.contains(&serialized), "{state}");

    let mut restarted = Driver::start(Cli::default(), &locations);
    assert_eq!(
        restarted.view().root.as_os_str().as_bytes(),
        alias.as_os_str().as_bytes(),
        "settings and session retain the original alias rather than the canonical root"
    );
    restarted.wait("root listing after alias restart", |view| {
        !view.tree.rows.is_empty()
    });
}

#[cfg(unix)]
#[test]
fn symlinked_root_preserves_status_echo_and_search_reveal() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    let alias = tmp.path().join("alias");
    fs::create_dir_all(&lib).unwrap();
    fs::write(lib.join("kick.wav"), b"").unwrap();
    std::os::unix::fs::symlink(&lib, &alias).unwrap();
    let locations = locations(tmp.path());
    let mut driver = Driver::start(
        Cli {
            root: Some(alias.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    driver.wait("complete index through alias", |view| {
        view.index_status
            .as_ref()
            .is_some_and(|status| status.coverage == ScanCoverage::Complete)
    });
    let status = driver.view().index_status.clone().unwrap();
    assert_eq!(status.root, alias);
    assert_eq!(status.persistence, IndexPersistence::RootLocal);
    assert_eq!(driver.view().root, alias);

    driver.ch('a');
    driver.ch('/');
    driver.text("kick");
    driver.key(Key::Enter);
    driver.wait("index answer through alias", |view| {
        view.status
            .as_ref()
            .is_some_and(|status| status.text.contains(&format!("for {:?}", "kick")))
    });
    driver.ch('n');
    driver.wait("search hit through alias", |view| {
        view.tree
            .cursor
            .is_some_and(|cursor| view.tree.rows[cursor].name == "kick.wav")
    });
    assert!(lib.join(".samplebrowser/index.sqlite").is_file());
}

#[test]
fn user_owned_index_directory_collision_uses_xdg_without_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(lib.join(".samplebrowser")).unwrap();
    fs::write(lib.join("kick.wav"), b"").unwrap();
    fs::write(lib.join(".samplebrowser/keep.txt"), b"user data").unwrap();
    let locations = locations(tmp.path());
    let mut driver = Driver::start(
        Cli {
            root: Some(lib.clone()),
            export_root: None,
            config: None,
            reindex: false,
        },
        &locations,
    );
    driver.wait("complete fallback index", |view| {
        view.index_status
            .as_ref()
            .is_some_and(|status| status.coverage == ScanCoverage::Complete)
    });
    assert_eq!(
        driver.view().index_status.as_ref().unwrap().persistence,
        IndexPersistence::XdgFallback
    );
    assert_eq!(
        fs::read(lib.join(".samplebrowser/keep.txt")).unwrap(),
        b"user data"
    );
    assert!(!lib.join(".samplebrowser/index.sqlite").exists());
    assert!(
        fs::read_dir(locations.index.unwrap())
            .unwrap()
            .next()
            .is_some(),
        "the XDG fallback database was created"
    );
}

/// Verifies that dropping FsLibrary mid-index followed by reopening the store works cleanly.
/// This is a smoke test for the fix that joins workers in FsLibrary::drop().
///
/// The root cause analysis (see sigterm-sqlite-findings.md) shows that without joining
/// workers, the process can exit before the index worker releases the SQLite connection,
/// leaving WAL sidecar files that cause the store to be bypassed on restart.
#[test]
fn fslibrary_drop_mid_index_then_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("library");
    fs::create_dir_all(&lib).unwrap();
    for i in 0..200 {
        let dir = lib.join(format!("dir{:03}", i));
        fs::create_dir_all(&dir).unwrap();
        for j in 0..20 {
            fs::write(dir.join(format!("file{:03}.wav", j)), b"").unwrap();
        }
    }

    let locations = locations(tmp.path());
    let canonical = fs::canonicalize(&lib).unwrap();

    // Open store, start indexing, drop mid-scan.
    {
        let selected = sb_index::open_stores(
            &canonical,
            locations.index.as_deref(),
            locations.locks.as_deref(),
        );
        let store = selected.store.clone();
        let (sink, _queue, _wake) = sb_core::event_channel();
        let library = FsLibrary::new(sink, store.clone());
        assert!(library.scan(&lib));
        std::thread::sleep(Duration::from_millis(200));
        drop(library);
        drop(selected);
    }

    // Reopen - should succeed cleanly with the fix (workers joined, SQLite closed cleanly).
    let selected = sb_index::open_stores(
        &canonical,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    assert_eq!(
        selected.store.persistence(),
        IndexPersistence::RootLocal,
        "store should reopen as RootLocal after clean FsLibrary shutdown"
    );
}

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sb_core::fakes::FakeIndexSnapshotStore;
use sb_core::{
    AdapterEvent, DirEntry, EntryKind, EventQueue, IndexPersistence, IndexSearchQuery,
    IndexSearchResults, IndexStatus, Library, ScanCoverage, event_channel,
};
use sb_library::FsLibrary;
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(10);

fn touch(dir: &Path, names: &[&str]) {
    for name in names {
        fs::write(dir.join(name), b"").unwrap();
    }
}

fn mkdirs(dir: &Path, names: &[&str]) {
    for name in names {
        fs::create_dir(dir.join(name)).unwrap();
    }
}

fn next_listing(queue: &EventQueue) -> (PathBuf, Result<Vec<DirEntry>, String>) {
    match queue.recv_timeout(TIMEOUT) {
        Some(AdapterEvent::DirListed { dir, result }) => (dir, result),
        other => panic!("expected DirListed, got {other:?}"),
    }
}

fn list_once(dir: &Path) -> Result<Vec<DirEntry>, String> {
    let (sink, queue, _wake) = event_channel();
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));
    library.list(dir);
    let (listed, result) = next_listing(&queue);
    assert_eq!(listed, dir, "DirListed names the requested dir");
    result
}

fn names(entries: &[DirEntry]) -> Vec<(&str, EntryKind)> {
    entries.iter().map(|e| (e.name.as_str(), e.kind)).collect()
}

fn next_status(queue: &EventQueue) -> IndexStatus {
    match queue.recv_timeout(TIMEOUT) {
        Some(AdapterEvent::IndexStatusChanged { status }) => status,
        other => panic!("expected IndexStatusChanged, got {other:?}"),
    }
}

fn terminal_status(queue: &EventQueue) -> IndexStatus {
    loop {
        let status = next_status(queue);
        if status.coverage != ScanCoverage::Building {
            return status;
        }
    }
}

fn search_query(
    root: &Path,
    generation: u64,
    query_id: u64,
    term: &str,
    limit: usize,
) -> IndexSearchQuery {
    IndexSearchQuery {
        root: root.to_path_buf(),
        generation,
        query_id,
        term: term.into(),
        limit: NonZeroUsize::new(limit).unwrap(),
    }
}

fn next_search(queue: &EventQueue) -> IndexSearchResults {
    loop {
        match queue.recv_timeout(TIMEOUT) {
            Some(AdapterEvent::IndexSearched { results }) => return results,
            Some(AdapterEvent::DirListed { .. })
            | Some(AdapterEvent::IndexStatusChanged { .. }) => {}
            other => panic!("expected IndexSearched, got {other:?}"),
        }
    }
}

/// Waits briefly and asserts that no search result arrives.
fn assert_no_search(queue: &EventQueue) {
    loop {
        match queue.recv_timeout(Duration::from_millis(300)) {
            Some(AdapterEvent::IndexSearched { results }) => {
                panic!("unexpected search results: {results:?}")
            }
            Some(_) => {}
            None => break,
        }
    }
}

/// Scans `root` to a terminal status and returns the library, queue and terminal generation.
fn scanned(root: &Path) -> (FsLibrary, EventQueue, u64) {
    let (sink, queue, _wake) = event_channel();
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));
    assert!(library.scan(root));
    let terminal = terminal_status(&queue);
    (library, queue, terminal.generation)
}

fn scan_statuses(root: &Path) -> Vec<IndexStatus> {
    let (sink, queue, _wake) = event_channel();
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));
    assert!(library.scan(root));
    let mut statuses = Vec::new();
    loop {
        let status = next_status(&queue);
        let terminal = status.coverage != ScanCoverage::Building;
        statuses.push(status);
        if terminal {
            return statuses;
        }
    }
}

#[test]
fn shows_directories_and_audio_files_by_case_insensitive_extension() {
    let tmp = TempDir::new().unwrap();
    let audio = [
        "a.wav", "b.WAVE", "c.aif", "d.AIFF", "e.flac", "f.Mp3", "g.ogg", "h.oga", "j.m4a",
    ];
    touch(tmp.path(), &audio);
    touch(
        tmp.path(),
        // i.opus: opus is no longer treated as audio (dropped from AUDIO_EXTENSIONS).
        &[
            "notes.txt",
            "cover.jpg",
            "noext",
            "wav",
            "x.wav.bak",
            "i.opus",
        ],
    );
    mkdirs(tmp.path(), &["kits", "empty.wav.d"]);

    let entries = list_once(tmp.path()).unwrap();

    let mut expected = vec![("empty.wav.d", EntryKind::Dir), ("kits", EntryKind::Dir)];
    expected.extend(audio.iter().map(|n| (*n, EntryKind::File)));
    assert_eq!(names(&entries), expected);
    for entry in &entries {
        assert_eq!(entry.path, tmp.path().join(&entry.name), "entry path");
    }
}

#[test]
fn sorts_directories_first_then_natural_case_insensitive() {
    let tmp = TempDir::new().unwrap();
    touch(
        tmp.path(),
        &["kick10.wav", "Kick3.wav", "kick2.wav", "Snare.wav", "a.wav"],
    );
    mkdirs(tmp.path(), &["zz", "Loops 10", "loops 9"]);

    let entries = list_once(tmp.path()).unwrap();

    assert_eq!(
        names(&entries),
        [
            ("loops 9", EntryKind::Dir),
            ("Loops 10", EntryKind::Dir),
            ("zz", EntryKind::Dir),
            ("a.wav", EntryKind::File),
            ("kick2.wav", EntryKind::File),
            ("Kick3.wav", EntryKind::File),
            ("kick10.wav", EntryKind::File),
            ("Snare.wav", EntryKind::File),
        ]
    );
}

#[test]
fn hides_dot_entries() {
    let tmp = TempDir::new().unwrap();
    touch(tmp.path(), &[".hidden.wav", ".wav", "shown.wav"]);
    mkdirs(tmp.path(), &[".git", "shown"]);

    let entries = list_once(tmp.path()).unwrap();

    assert_eq!(
        names(&entries),
        [("shown", EntryKind::Dir), ("shown.wav", EntryKind::File)]
    );
}

#[cfg(unix)]
#[test]
fn follows_symlinked_files_but_not_symlinked_directories() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    touch(elsewhere.path(), &["target.wav", "target.txt"]);
    mkdirs(elsewhere.path(), &["target-dir"]);
    let e = elsewhere.path();
    symlink(e.join("target.wav"), tmp.path().join("linked.wav")).unwrap();
    symlink(e.join("target.txt"), tmp.path().join("text-link.txt")).unwrap();
    symlink(e.join("target-dir"), tmp.path().join("linked-dir")).unwrap();
    symlink(e.join("missing.wav"), tmp.path().join("broken.wav")).unwrap();

    let entries = list_once(tmp.path()).unwrap();

    assert_eq!(names(&entries), [("linked.wav", EntryKind::File)]);
    assert_eq!(entries[0].path, tmp.path().join("linked.wav"));
}

#[test]
fn a_missing_directory_is_an_error() {
    let tmp = TempDir::new().unwrap();
    assert!(list_once(&tmp.path().join("gone")).is_err());
}

#[test]
fn a_file_is_not_a_listable_directory() {
    let tmp = TempDir::new().unwrap();
    touch(tmp.path(), &["a.wav"]);
    assert!(list_once(&tmp.path().join("a.wav")).is_err());
}

#[cfg(unix)]
#[test]
fn an_unreadable_directory_is_an_error_but_still_shown_in_its_parent() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let locked = tmp.path().join("locked");
    fs::create_dir(&locked).unwrap();
    touch(&locked, &["inside.wav"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: permissions are not enforced for this user");
        return;
    }

    let parent = list_once(tmp.path());
    let locked_result = list_once(&locked);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(names(&parent.unwrap()), [("locked", EntryKind::Dir)]);
    assert!(locked_result.is_err(), "got {locked_result:?}");
}

#[test]
fn lists_ten_thousand_entries_promptly() {
    let tmp = TempDir::new().unwrap();
    for n in 0..10_000 {
        fs::write(tmp.path().join(format!("s{n}.wav")), b"").unwrap();
    }
    let (sink, queue, _wake) = event_channel();
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));

    let start = Instant::now();
    library.list(tmp.path());
    let returned_after = start.elapsed();
    let (_, result) = next_listing(&queue);
    let listed_after = start.elapsed();

    let entries = result.unwrap();
    assert_eq!(entries.len(), 10_000);
    assert_eq!(entries[0].name, "s0.wav");
    assert_eq!(entries[9].name, "s9.wav");
    assert_eq!(entries[10].name, "s10.wav");
    assert_eq!(entries[9_999].name, "s9999.wav");
    assert!(
        returned_after < Duration::from_millis(50),
        "list blocked for {returned_after:?}"
    );
    assert!(
        listed_after < Duration::from_secs(2),
        "listing took {listed_after:?}"
    );
}

/// Holds the worker inside its first `emit` until released, so later requests queue behind it.
struct BlockedWorker {
    queue: EventQueue,
    library: FsLibrary,
    release: mpsc::Sender<()>,
}

fn blocked_worker(first: &Path) -> BlockedWorker {
    let (sink, queue, wake) = event_channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let gate = Mutex::new(Some((entered_tx, release_rx)));
    wake.set(move || {
        if let Some((entered, release)) = gate.lock().unwrap().take() {
            entered.send(()).unwrap();
            release.recv().ok();
        }
    });
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));
    library.list(first);
    entered_rx.recv_timeout(TIMEOUT).expect("worker emitted");
    BlockedWorker {
        queue,
        library,
        release,
    }
}

#[test]
fn a_directory_already_queued_is_listed_once() {
    let tmp = TempDir::new().unwrap();
    let (a, b, c) = (
        tmp.path().join("a"),
        tmp.path().join("b"),
        tmp.path().join("c"),
    );
    mkdirs(tmp.path(), &["a", "b", "c"]);
    let worker = blocked_worker(&a);

    for _ in 0..5 {
        worker.library.list(&b);
    }
    worker.library.list(&c);
    worker.release.send(()).unwrap();

    let order: Vec<PathBuf> = (0..3).map(|_| next_listing(&worker.queue).0).collect();
    assert_eq!(order, [a, b, c], "a duplicate b would precede c");
}

#[test]
fn the_same_directory_can_be_listed_again_after_its_listing_arrived() {
    let tmp = TempDir::new().unwrap();
    let (sink, queue, _wake) = event_channel();
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));

    library.list(tmp.path());
    assert_eq!(next_listing(&queue).1, Ok(vec![]));
    touch(tmp.path(), &["later.wav"]);
    library.list(tmp.path());

    let (_, result) = next_listing(&queue);
    assert_eq!(names(&result.unwrap()), [("later.wav", EntryKind::File)]);
}

#[test]
fn scan_reports_a_complete_recursive_summary_without_writing_the_root() {
    let tmp = TempDir::new().unwrap();
    touch(tmp.path(), &["a.wav", "notes.txt"]);
    mkdirs(tmp.path(), &["empty", "nested"]);
    touch(&tmp.path().join("nested"), &["b.mp3", "c.txt"]);

    let statuses = scan_statuses(tmp.path());

    let first = statuses.first().unwrap();
    assert_eq!(first.coverage, ScanCoverage::Building);
    assert_eq!(first.generation, 1);
    assert_eq!(first.root, tmp.path());
    assert_eq!(first.directories, 0);
    let terminal = statuses.last().unwrap();
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.persistence, IndexPersistence::Volatile);
    assert_eq!(terminal.directories, 3);
    assert_eq!(terminal.files, 2);
    assert_eq!(terminal.errors, 0);
    assert!(!tmp.path().join(".samplebrowser").exists());
}

#[test]
fn accepted_scans_increase_their_generation() {
    let tmp = TempDir::new().unwrap();
    let (sink, queue, _wake) = event_channel();
    let library = FsLibrary::new(sink, Arc::new(FakeIndexSnapshotStore::default()));

    assert!(library.scan(tmp.path()));
    assert_eq!(terminal_status(&queue).generation, 1);
    assert!(library.scan(tmp.path()));
    assert_eq!(terminal_status(&queue).generation, 2);
}

#[test]
fn a_missing_scan_root_is_degraded() {
    let tmp = TempDir::new().unwrap();
    let statuses = scan_statuses(&tmp.path().join("missing"));
    let terminal = statuses.last().unwrap();

    assert_eq!(terminal.coverage, ScanCoverage::Degraded);
    assert_eq!(terminal.directories, 1);
    assert_eq!(terminal.files, 0);
    assert_eq!(terminal.errors, 1);
}

#[cfg(unix)]
#[test]
fn a_broken_symlink_is_a_per_entry_scan_skip() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    symlink(
        tmp.path().join("missing.wav"),
        tmp.path().join("broken.wav"),
    )
    .unwrap();

    let statuses = scan_statuses(tmp.path());
    let terminal = statuses.last().unwrap();
    assert_eq!(
        terminal.coverage,
        ScanCoverage::Complete,
        "a broken symlink is a soft skip, not a degradation"
    );
    assert_eq!(terminal.directories, 1);
    assert_eq!(terminal.files, 0);
    assert_eq!(terminal.errors, 0);
    assert_eq!(terminal.skipped, 1);
}

#[cfg(unix)]
#[test]
fn scan_excludes_the_index_directory_directory_symlinks_and_special_files() {
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    let tmp = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    mkdirs(tmp.path(), &["realdir", ".samplebrowser"]);
    touch(tmp.path(), &["real.wav"]);
    touch(&tmp.path().join("realdir"), &["inside.wav"]);
    touch(&tmp.path().join(".samplebrowser"), &["hidden.wav"]);
    touch(elsewhere.path(), &["external.wav"]);
    symlink(
        elsewhere.path().join("external.wav"),
        tmp.path().join("linked.wav"),
    )
    .unwrap();
    symlink(elsewhere.path(), tmp.path().join("linked-dir")).unwrap();
    let _socket = UnixListener::bind(tmp.path().join("socket.wav")).unwrap();

    let statuses = scan_statuses(tmp.path());
    let terminal = statuses.last().unwrap();
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.directories, 2);
    assert_eq!(terminal.files, 3, "real, nested, and symlinked audio files");
    assert_eq!(terminal.errors, 0);
}

#[test]
fn deep_trees_are_traversed_iteratively() {
    let tmp = TempDir::new().unwrap();
    let mut deep = tmp.path().to_path_buf();
    for n in 0..256 {
        deep = deep.join(format!("d{n}"));
        fs::create_dir(&deep).unwrap();
    }
    touch(&deep, &["end.wav"]);

    let statuses = scan_statuses(tmp.path());
    let terminal = statuses.last().unwrap();
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.directories, 257);
    assert_eq!(terminal.files, 1);
    assert_eq!(terminal.errors, 0);
}

/// A library with one nested directory, one empty directory, and a non-audio file.
fn search_fixture() -> TempDir {
    let tmp = TempDir::new().unwrap();
    mkdirs(tmp.path(), &["kicks", "empty"]);
    touch(tmp.path(), &["Kick_01.wav", "snare.wav", "notes.txt"]);
    touch(&tmp.path().join("kicks"), &["kick_02.wav", "hat.wav"]);
    tmp
}

#[test]
fn search_reports_complete_library_hits() {
    let tmp = search_fixture();
    let (library, queue, generation) = scanned(tmp.path());
    assert_eq!(generation, 1);

    assert!(library.search(search_query(tmp.path(), 1, 7, "kick", 10)));
    let results = next_search(&queue);
    assert_eq!(results.root, tmp.path());
    assert_eq!(results.generation, 1);
    assert_eq!(results.query_id, 7);
    assert!(!results.truncated);
    let hits: Vec<_> = results
        .hits
        .iter()
        .map(|hit| (hit.name.as_str(), hit.kind, hit.path.clone()))
        .collect();
    assert_eq!(
        hits,
        [
            ("kicks", EntryKind::Dir, tmp.path().join("kicks")),
            (
                "Kick_01.wav",
                EntryKind::File,
                tmp.path().join("Kick_01.wav")
            ),
            (
                "kick_02.wav",
                EntryKind::File,
                tmp.path().join("kicks").join("kick_02.wav")
            ),
        ],
        "directories and audio files, best-first; the root itself is excluded"
    );
    for hit in &results.hits {
        assert!(
            hit.name[hit.matched.clone()].eq_ignore_ascii_case("kick"),
            "matched slices the display name: {hit:?}"
        );
    }

    assert!(library.search(search_query(tmp.path(), 1, 8, "empty", 10)));
    let results = next_search(&queue);
    assert_eq!(results.hits.len(), 1, "empty directories are searchable");
    assert_eq!(results.hits[0].kind, EntryKind::Dir);

    assert!(library.search(search_query(tmp.path(), 1, 9, "notes", 10)));
    let results = next_search(&queue);
    assert!(
        results.hits.is_empty(),
        "non-audio files are not in the index"
    );
}

#[test]
fn search_honours_the_limit_and_truncated() {
    let tmp = search_fixture();
    let (library, queue, _) = scanned(tmp.path());

    assert!(library.search(search_query(tmp.path(), 1, 1, "kick", 1)));
    let results = next_search(&queue);
    assert_eq!(results.hits.len(), 1);
    assert_eq!(results.hits[0].name, "kicks", "the best hit wins");
    assert!(results.truncated, "two matches were omitted");

    assert!(library.search(search_query(tmp.path(), 1, 2, "kick", 3)));
    let results = next_search(&queue);
    assert_eq!(results.hits.len(), 3);
    assert!(!results.truncated);
}

#[test]
fn search_rejects_stale_queries_and_answers_the_new_generation_after_a_rescan() {
    let tmp = search_fixture();
    let (library, queue, _) = scanned(tmp.path());

    assert!(library.search(search_query(tmp.path(), 2, 1, "kick", 10)));
    assert_no_search(&queue);
    assert!(library.search(search_query(&tmp.path().join("other"), 1, 2, "kick", 10)));
    assert_no_search(&queue);

    touch(tmp.path(), &["later.wav"]);
    assert!(library.scan(tmp.path()));
    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.generation, 2);

    assert!(library.search(search_query(tmp.path(), 1, 3, "kick", 10)));
    assert_no_search(&queue);
    assert!(library.search(search_query(tmp.path(), 2, 4, "later", 10)));
    let results = next_search(&queue);
    assert_eq!(results.generation, 2);
    assert_eq!(results.query_id, 4);
    let names: Vec<_> = results.hits.iter().map(|hit| hit.name.as_str()).collect();
    assert_eq!(names, ["later.wav"]);
}

#[cfg(unix)]
#[test]
fn search_emits_nothing_while_the_current_scan_is_degraded() {
    let tmp = TempDir::new().unwrap();
    touch(tmp.path(), &["a.wav"]);
    let (library, queue, _) = scanned(tmp.path());

    // Removing the root makes the rescan fail at the root itself, the one hard error
    // that degrades coverage. The older Complete snapshot stays published but must not
    // answer queries.
    std::fs::remove_dir_all(tmp.path()).unwrap();
    assert!(library.scan(tmp.path()));
    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Degraded);
    assert_eq!(terminal.generation, 2);
    assert_eq!(terminal.errors, 1);

    assert!(library.search(search_query(tmp.path(), 1, 1, "a", 10)));
    assert_no_search(&queue);
    assert!(library.search(search_query(tmp.path(), 2, 2, "a", 10)));
    assert_no_search(&queue);
}

#[test]
fn search_is_latest_wins_under_a_query_storm() {
    let tmp = search_fixture();
    let (library, queue, _) = scanned(tmp.path());

    for query_id in 1..=20 {
        assert!(library.search(search_query(tmp.path(), 1, query_id, "kick", 10)));
    }

    let mut seen = Vec::new();
    loop {
        let results = next_search(&queue);
        assert_eq!(results.generation, 1);
        assert_eq!(results.root, tmp.path());
        seen.push(results.query_id);
        if results.query_id == 20 {
            break;
        }
    }
    assert_eq!(
        seen.last(),
        Some(&20),
        "the newest query always answers eventually"
    );
    assert!(
        seen.windows(2).all(|pair| pair[0] < pair[1]),
        "emitted query ids strictly increase: {seen:?}"
    );
}

#[test]
fn search_matched_ranges_slice_unicode_names() {
    let tmp = TempDir::new().unwrap();
    touch(tmp.path(), &["ẞASS_Kick.wav", "İstanbul.wav"]);
    let (library, queue, _) = scanned(tmp.path());

    assert!(library.search(search_query(tmp.path(), 1, 1, "ßa", 10)));
    let results = next_search(&queue);
    assert_eq!(results.hits.len(), 1);
    let hit = &results.hits[0];
    assert_eq!(hit.name, "ẞASS_Kick.wav");
    assert_eq!(&hit.name[hit.matched.clone()], "ẞA");

    assert!(library.search(search_query(tmp.path(), 1, 2, "i\u{307}", 10)));
    let results = next_search(&queue);
    assert_eq!(results.hits.len(), 1);
    let hit = &results.hits[0];
    assert_eq!(hit.name, "İstanbul.wav");
    assert_eq!(&hit.name[hit.matched.clone()], "İ");
    assert!(hit.name.is_char_boundary(hit.matched.start));
    assert!(hit.name.is_char_boundary(hit.matched.end));
}

#[cfg(unix)]
#[test]
fn search_reports_raw_non_utf8_paths_with_lossy_display_names() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = TempDir::new().unwrap();
    let first = OsStr::from_bytes(b"a\xfe.wav");
    let second = OsStr::from_bytes(b"a\xff.wav");
    fs::write(tmp.path().join(second), b"").unwrap();
    fs::write(tmp.path().join(first), b"").unwrap();
    let (library, queue, _) = scanned(tmp.path());

    assert!(library.search(search_query(tmp.path(), 1, 1, "a", 10)));
    let results = next_search(&queue);
    assert_eq!(results.hits.len(), 2);
    assert_eq!(
        results.hits[0].path.file_name(),
        Some(first),
        "raw bytes break the lossy display-name tie"
    );
    assert_eq!(results.hits[1].path.file_name(), Some(second));
    for hit in &results.hits {
        assert_eq!(hit.name, "a\u{fffd}.wav");
        assert_eq!(&hit.name[hit.matched.clone()], "a");
    }
}

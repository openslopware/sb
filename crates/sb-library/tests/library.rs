use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sb_core::{AdapterEvent, DirEntry, EntryKind, EventQueue, Library, event_channel};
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
    let library = FsLibrary::new(sink);
    library.list(dir);
    let (listed, result) = next_listing(&queue);
    assert_eq!(listed, dir, "DirListed names the requested dir");
    result
}

fn names(entries: &[DirEntry]) -> Vec<(&str, EntryKind)> {
    entries.iter().map(|e| (e.name.as_str(), e.kind)).collect()
}

#[test]
fn shows_directories_and_audio_files_by_case_insensitive_extension() {
    let tmp = TempDir::new().unwrap();
    let audio = [
        "a.wav", "b.WAVE", "c.aif", "d.AIFF", "e.flac", "f.Mp3", "g.ogg", "h.oga", "i.opus",
        "j.m4a",
    ];
    touch(tmp.path(), &audio);
    touch(
        tmp.path(),
        &["notes.txt", "cover.jpg", "noext", "wav", "x.wav.bak"],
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
    let library = FsLibrary::new(sink);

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
    let library = FsLibrary::new(sink);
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
    let library = FsLibrary::new(sink);

    library.list(tmp.path());
    assert_eq!(next_listing(&queue).1, Ok(vec![]));
    touch(tmp.path(), &["later.wav"]);
    library.list(tmp.path());

    let (_, result) = next_listing(&queue);
    assert_eq!(names(&result.unwrap()), [("later.wav", EntryKind::File)]);
}

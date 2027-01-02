//! Tests for the SQLite store. Lives in a submodule because of its size.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use sb_core::{
    Basis, BeatPhase, Cost, EntryKind, Facet, FacetFile, FacetKey, FacetKind, FacetValue,
    FileStamp, IndexNode, ProviderInfo, Tempo, TempoMap, TempoSpan,
};
use tempfile::TempDir;

use super::*;

fn node(path: &str, kind: EntryKind, size: u64, modified: Option<SystemTime>) -> IndexNode {
    IndexNode {
        path: PathBuf::from(path),
        kind,
        stamp: FileStamp { size, modified },
    }
}

#[cfg(unix)]
fn raw_node(bytes: &[u8], kind: EntryKind) -> IndexNode {
    IndexNode {
        path: PathBuf::from(bytes_to_os_string(bytes).unwrap()),
        kind,
        stamp: FileStamp {
            size: 7,
            modified: None,
        },
    }
}

fn snapshot(generation: u64) -> LibrarySnapshot {
    LibrarySnapshot {
        generation,
        nodes: vec![
            node("dir", EntryKind::Dir, 0, None),
            node(
                "dir/song.mp3",
                EntryKind::File,
                12_345,
                Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
            ),
        ],
    }
}

fn checkpoint(generation: u64, coverage: ScanCoverage) -> ScanCheckpoint {
    ScanCheckpoint {
        generation,
        coverage,
        working: vec![node("dir", EntryKind::Dir, 0, None)],
        retained: vec![node("old/song.mp3", EntryKind::File, 5, Some(UNIX_EPOCH))],
        remaining: vec![PathBuf::from(""), PathBuf::from("dir")],
        visited: vec![PathBuf::from("dir")],
        authoritative: vec![PathBuf::from("")],
        directories: 4,
        files: 3,
        errors: 2,
        skipped: 0,
    }
}

fn temp_root() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    (dir, root)
}

fn open_root(root: &Path) -> SqliteIndexStore {
    open_root_local(root).expect("open root-local store").store
}

fn db_path(root: &Path) -> PathBuf {
    root.join(ROOT_LOCAL_DIR).join(ROOT_LOCAL_DB)
}

fn set_meta_u64(db: &Path, key: &str, value: u64) {
    let conn = Connection::open(db).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, value.to_be_bytes().as_slice()],
    )
    .unwrap();
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
}

fn sidecar_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn round_trip_root_local() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let mut nodes = vec![
        node("dir", EntryKind::Dir, 0, None),
        node(
            "dir/empty",
            EntryKind::Dir,
            0,
            Some(UNIX_EPOCH + Duration::new(1_700_000_000, 999_999_999)),
        ),
        node(
            "dir/song.mp3",
            EntryKind::File,
            12_345,
            Some(UNIX_EPOCH + Duration::new(1_700_000_001, 1)),
        ),
        node("no-mtime.flac", EntryKind::File, 1, None),
    ];
    #[cfg(unix)]
    nodes.push(raw_node(b"dir/bad-\xff\xfe.mp3", EntryKind::File));
    let active = LibrarySnapshot {
        generation: 11,
        nodes,
    };
    store.publish(&active).unwrap();

    let value = checkpoint(12, ScanCoverage::Building);
    store.save_checkpoint(&value).unwrap();

    let loaded = store.load().unwrap();
    assert_eq!(loaded.active, Some(active));
    assert_eq!(loaded.checkpoint, Some(value));
    assert_eq!(store.generation(), 12);
    assert_eq!(store.resume_generation(), Some(12));
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
}

#[test]
fn empty_snapshot_round_trips() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let empty = LibrarySnapshot {
        generation: 2,
        nodes: vec![],
    };
    store.publish(&empty).unwrap();
    assert_eq!(store.load().unwrap().active, Some(empty));
}

#[test]
fn resume_metadata_and_atomic_publish() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    assert_eq!(store.generation(), 0);
    assert_eq!(store.resume_generation(), None);
    assert_eq!(store.load().unwrap(), StoredIndex::default());

    // A Building checkpoint resumes the same generation and preserves the active snapshot.
    store.publish(&snapshot(5)).unwrap();
    store
        .save_checkpoint(&checkpoint(6, ScanCoverage::Building))
        .unwrap();
    assert_eq!(store.generation(), 6);
    assert_eq!(store.resume_generation(), Some(6));
    let loaded = store.load().unwrap();
    assert_eq!(loaded.active.unwrap().generation, 5);
    assert_eq!(loaded.checkpoint.unwrap().generation, 6);

    // A Degraded checkpoint carries no resume generation.
    store
        .save_checkpoint(&checkpoint(7, ScanCoverage::Degraded))
        .unwrap();
    assert_eq!(store.resume_generation(), None);
    assert_eq!(store.generation(), 7);

    // Publish atomically replaces the active snapshot and clears the checkpoint.
    store.publish(&snapshot(8)).unwrap();
    assert_eq!(store.resume_generation(), None);
    assert_eq!(store.generation(), 8);
    let loaded = store.load().unwrap();
    assert_eq!(loaded.active.unwrap().generation, 8);
    assert_eq!(loaded.checkpoint, None);
}

#[test]
fn generations_stay_monotonic() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(5)).unwrap();
    store
        .save_checkpoint(&checkpoint(3, ScanCoverage::Building))
        .unwrap();
    assert_eq!(store.generation(), 5);
    assert!(store.load().unwrap().checkpoint.is_none());
    store.publish(&snapshot(4)).unwrap();
    assert_eq!(store.generation(), 5);
    assert_eq!(store.load().unwrap().active.unwrap().generation, 5);
}

#[test]
fn equal_generation_resume_is_allowed_but_late_replacement_is_not() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    store
        .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
        .unwrap();
    store
        .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
        .unwrap();
    assert_eq!(store.resume_generation(), Some(2));
    store.publish(&snapshot(2)).unwrap();
    assert_eq!(store.resume_generation(), None);
    let published_nodes = store.load().unwrap().active.unwrap().nodes;

    store
        .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
        .unwrap();
    assert_eq!(store.resume_generation(), None);
    assert!(store.load().unwrap().checkpoint.is_none());
    store
        .publish(&LibrarySnapshot {
            generation: 2,
            nodes: Vec::new(),
        })
        .unwrap();
    assert_eq!(store.load().unwrap().active.unwrap().nodes, published_nodes);

    store
        .save_checkpoint(&checkpoint(3, ScanCoverage::Building))
        .unwrap();
    {
        let conn = store.lock();
        bump_generation(&conn, 4).unwrap();
    }
    assert_eq!(store.generation(), 4);
    assert_eq!(
        store.resume_generation(),
        None,
        "an older checkpoint is not preferred over a newer allocation"
    );
    store
        .save_checkpoint(&checkpoint(4, ScanCoverage::Building))
        .unwrap();
    assert_eq!(
        store.load().unwrap().checkpoint.unwrap().generation,
        3,
        "a late allocation cannot replace the existing checkpoint"
    );
    assert_eq!(store.resume_generation(), None);
    store.publish(&snapshot(5)).unwrap();
    assert_eq!(store.load().unwrap().active.unwrap().generation, 5);
    assert!(store.load().unwrap().checkpoint.is_none());
}

#[test]
fn degraded_checkpoint_rejects_late_equal_generation_writes() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    store
        .save_checkpoint(&checkpoint(2, ScanCoverage::Degraded))
        .unwrap();
    assert_eq!(store.resume_generation(), None);

    store
        .save_checkpoint(&checkpoint(2, ScanCoverage::Building))
        .unwrap();
    assert_eq!(
        store.load().unwrap().checkpoint.unwrap().coverage,
        ScanCoverage::Degraded
    );
    assert_eq!(store.resume_generation(), None);

    store.publish(&snapshot(2)).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.active.unwrap().generation, 1);
    assert_eq!(loaded.checkpoint.unwrap().coverage, ScanCoverage::Degraded);

    store
        .save_checkpoint(&checkpoint(3, ScanCoverage::Building))
        .unwrap();
    assert_eq!(store.resume_generation(), Some(3));
}

#[test]
fn stamps_round_trip_exactly() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let stamps = vec![
        FileStamp {
            size: 0,
            modified: None,
        },
        FileStamp {
            size: i64::MAX as u64,
            modified: Some(UNIX_EPOCH),
        },
        FileStamp {
            size: 1,
            modified: Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
        },
        FileStamp {
            size: 2,
            modified: Some(UNIX_EPOCH - Duration::new(1, 500_000_000)),
        },
        FileStamp {
            size: 3,
            modified: Some(UNIX_EPOCH - Duration::new(3_600, 0)),
        },
    ];
    let nodes: Vec<IndexNode> = stamps
        .iter()
        .enumerate()
        .map(|(index, stamp)| IndexNode {
            path: PathBuf::from(format!("file-{index}")),
            kind: EntryKind::File,
            stamp: stamp.clone(),
        })
        .collect();
    store
        .publish(&LibrarySnapshot {
            generation: 1,
            nodes: nodes.clone(),
        })
        .unwrap();
    let loaded = store.load().unwrap();
    let loaded_stamps: Vec<FileStamp> = loaded
        .active
        .unwrap()
        .nodes
        .iter()
        .map(|node| node.stamp.clone())
        .collect();
    assert_eq!(loaded_stamps, stamps);
}

#[test]
fn root_local_survives_relocation() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("media");
    fs::create_dir_all(&root).unwrap();
    let store = open_root(&root);
    store.publish(&snapshot(4)).unwrap();
    drop(store);

    let moved = dir.path().join("moved");
    fs::rename(&root, &moved).unwrap();
    let store = open_root(&moved);
    assert_eq!(store.load().unwrap().active.unwrap().generation, 4);

    // Root-local meta never persists the root path.
    let conn = Connection::open(db_path(&moved)).unwrap();
    let root_keys: i64 = conn
        .query_row("SELECT COUNT(*) FROM meta WHERE key = 'root'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(root_keys, 0);
}

#[test]
fn xdg_keying_and_collision_detection() {
    let xdg = TempDir::new().unwrap();
    let root_a = TempDir::new().unwrap();
    let root_b = TempDir::new().unwrap();
    let key_a = root_key(root_a.path());
    let key_b = root_key(root_b.path());
    assert_ne!(key_a, key_b);
    assert_eq!(key_a.len(), 64);
    assert_eq!(key_a, root_key(root_a.path()));

    let store = open_xdg(xdg.path(), root_a.path(), &key_a)
        .expect("open XDG store")
        .store;
    assert_eq!(store.persistence(), IndexPersistence::XdgFallback);
    store.publish(&snapshot(3)).unwrap();
    drop(store);

    let store_dir = xdg.path().join(XDG_STORE_DIR);
    let db_a = store_dir.join(format!("{key_a}.sqlite"));
    let db_b = store_dir.join(format!("{key_b}.sqlite"));
    assert!(db_a.is_file());
    assert!(!db_b.exists());

    // The same root reopens the same database; the raw root is recorded in meta.
    let store = open_xdg(xdg.path(), root_a.path(), &key_a)
        .expect("reopen XDG store")
        .store;
    assert_eq!(store.load().unwrap().active.unwrap().generation, 3);
    drop(store);
    let conn = Connection::open(&db_a).unwrap();
    let recorded = meta_get(&conn, META_ROOT).unwrap().unwrap();
    assert_eq!(
        recorded.as_slice(),
        os_str_bytes(root_a.path().as_os_str()).as_ref()
    );
    drop(conn);

    // A database filed under another root's key is a collision: bypassed, untouched.
    fs::copy(&db_a, &db_b).unwrap();
    let before = fs::read(&db_b).unwrap();
    match open_xdg(xdg.path(), root_b.path(), &key_b) {
        Err(OpenError::Collision(_)) => {}
        other => panic!("expected a collision, got {other:?}"),
    }
    assert_eq!(fs::read(&db_b).unwrap(), before);
}

#[test]
fn unknown_paths_are_left_untouched() {
    // .samplebrowser as a plain file.
    let (_dir, root) = temp_root();
    fs::write(root.join(ROOT_LOCAL_DIR), b"user file").unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert_eq!(fs::read(root.join(ROOT_LOCAL_DIR)).unwrap(), b"user file");

    // Directory without the app marker: nothing is written into it.
    let (_dir, root) = temp_root();
    fs::create_dir_all(root.join(ROOT_LOCAL_DIR)).unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert!(!root.join(ROOT_LOCAL_DIR).join(MARKER_FILE).exists());
    assert!(!db_path(&root).exists());

    // Foreign marker content.
    let (_dir, root) = temp_root();
    fs::create_dir_all(root.join(ROOT_LOCAL_DIR)).unwrap();
    fs::write(root.join(ROOT_LOCAL_DIR).join(MARKER_FILE), b"other tool").unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert_eq!(
        fs::read(root.join(ROOT_LOCAL_DIR).join(MARKER_FILE)).unwrap(),
        b"other tool"
    );

    // A foreign SQLite database at the DB path (no meta table) inside an owned directory.
    let (_dir, root) = temp_root();
    fs::create_dir_all(root.join(ROOT_LOCAL_DIR)).unwrap();
    fs::write(root.join(ROOT_LOCAL_DIR).join(MARKER_FILE), MARKER_CONTENT).unwrap();
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute_batch("CREATE TABLE user_data (id INTEGER)")
        .unwrap();
    drop(conn);
    let before = fs::read(db_path(&root)).unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert_eq!(fs::read(db_path(&root)).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn symlinked_index_paths_are_bypassed_without_touching_their_targets() {
    use std::os::unix::fs::symlink;

    // A database symlink must not publish into another root's database.
    let (_dir, root) = temp_root();
    let outside = TempDir::new().unwrap();
    let target_store = open_root(outside.path());
    target_store.publish(&snapshot(7)).unwrap();
    drop(target_store);
    let target = db_path(outside.path());
    let before = fs::read(&target).unwrap();
    fs::create_dir_all(root.join(ROOT_LOCAL_DIR)).unwrap();
    fs::write(root.join(ROOT_LOCAL_DIR).join(MARKER_FILE), MARKER_CONTENT).unwrap();
    symlink(&target, db_path(&root)).unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert_eq!(fs::read(&target).unwrap(), before);

    // A dangling link is still an existing user path, not permission to create its target.
    let (_dir, root) = temp_root();
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("new.sqlite");
    fs::create_dir_all(root.join(ROOT_LOCAL_DIR)).unwrap();
    fs::write(root.join(ROOT_LOCAL_DIR).join(MARKER_FILE), MARKER_CONTENT).unwrap();
    symlink(&target, db_path(&root)).unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert!(!target.exists());
    assert!(
        fs::symlink_metadata(db_path(&root))
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // The app-owned directory and its marker may not be links either.
    let (_dir, root) = temp_root();
    let outside = TempDir::new().unwrap();
    fs::create_dir_all(outside.path().join(ROOT_LOCAL_DIR)).unwrap();
    fs::write(
        outside.path().join(ROOT_LOCAL_DIR).join(MARKER_FILE),
        MARKER_CONTENT,
    )
    .unwrap();
    symlink(
        outside.path().join(ROOT_LOCAL_DIR),
        root.join(ROOT_LOCAL_DIR),
    )
    .unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert!(!db_path(outside.path()).exists());

    let (_dir, root) = temp_root();
    let outside = TempDir::new().unwrap();
    let marker_target = outside.path().join("marker");
    fs::write(&marker_target, MARKER_CONTENT).unwrap();
    fs::create_dir_all(root.join(ROOT_LOCAL_DIR)).unwrap();
    symlink(&marker_target, root.join(ROOT_LOCAL_DIR).join(MARKER_FILE)).unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert_eq!(fs::read(marker_target).unwrap(), MARKER_CONTENT);

    // SQLite sidecars are part of the database path and receive the same protection.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(2)).unwrap();
    drop(store);
    let outside = TempDir::new().unwrap();
    let wal_target = outside.path().join("wal");
    fs::write(&wal_target, b"user data").unwrap();
    let wal = root.join(ROOT_LOCAL_DIR).join("index.sqlite-wal");
    if wal.exists() {
        fs::remove_file(&wal).unwrap();
    }
    symlink(&wal_target, &wal).unwrap();
    assert!(matches!(open_root_local(&root), Err(OpenError::Unknown(_))));
    assert_eq!(fs::read(wal_target).unwrap(), b"user data");
}

#[test]
fn creation_failure_is_reported() {
    let dir = TempDir::new().unwrap();
    let blocker = dir.path().join("file");
    fs::write(&blocker, b"x").unwrap();

    // A root that is not a directory.
    assert!(matches!(
        open_root_local(&blocker),
        Err(OpenError::Failed(_))
    ));

    // An XDG directory below a plain file cannot be created, even when running as root.
    let root = TempDir::new().unwrap();
    let key = root_key(root.path());
    let xdg = blocker.join("xdg");
    assert!(matches!(
        open_xdg(&xdg, root.path(), &key),
        Err(OpenError::Failed(_))
    ));
}

#[test]
fn corrupt_app_owned_db_is_quarantined_and_rebuilt() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(3)).unwrap();
    drop(store);
    fs::write(db_path(&root), b"not a database at all").unwrap();

    let opened = open_root_local(&root).expect("rebuild succeeds");
    let notice = opened.notice.expect("quarantine notice");
    assert!(notice.contains("quarantined"), "{notice}");
    assert_eq!(opened.store.load().unwrap(), StoredIndex::default());

    // The corrupt file was moved aside, not deleted.
    let names = sidecar_names(&root.join(ROOT_LOCAL_DIR));
    let quarantined = names
        .iter()
        .find(|name| name.starts_with("index.sqlite.corrupt-"))
        .expect("quarantined file present");
    let quarantined = root.join(ROOT_LOCAL_DIR).join(quarantined);
    assert_eq!(fs::read(&quarantined).unwrap(), b"not a database at all");
}

#[cfg(unix)]
#[test]
fn rollback_crash_helper() {
    let Some(db) = std::env::var_os("SB_INDEX_ROLLBACK_HELPER") else {
        return;
    };
    let conn = Connection::open(PathBuf::from(db)).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE;
         PRAGMA synchronous = FULL;
         PRAGMA cache_size = 10;
         BEGIN IMMEDIATE;
         CREATE TABLE crash_spill (data BLOB);
         WITH RECURSIVE cnt(x) AS (
             VALUES(1) UNION ALL SELECT x + 1 FROM cnt WHERE x < 512
         )
         INSERT INTO crash_spill SELECT zeroblob(4096) FROM cnt;",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![META_GENERATION, 99_i64],
    )
    .unwrap();
    println!("SB_INDEX_CRASH_READY");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[cfg(unix)]
fn crash_with_uncommitted_generation(db: &Path) {
    // Serialize against tests holding advisory locks: the forked child inherits their lock
    // fds and keeps the flocks alive until its exec (see selection::lock_hold_guard). The
    // ready line is printed post-exec, so the inherited descriptors are closed by the time
    // the guard drops.
    let _guard = crate::selection::lock_hold_guard();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("sqlite::tests::rollback_crash_helper")
        .arg("--exact")
        .arg("--nocapture")
        .env("SB_INDEX_ROLLBACK_HELPER", db)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let ready = loop {
        line.clear();
        let read = stdout.read_line(&mut line).unwrap();
        if read == 0 {
            break false;
        }
        if line.trim() == "SB_INDEX_CRASH_READY" {
            break true;
        }
    };
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        panic!("rollback helper exited before its write was ready");
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
}

#[cfg(unix)]
fn read_hot_journal(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    const MAGIC: &[u8; 8] = &[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    assert!(bytes.len() >= 28, "truncated rollback journal header");
    assert_eq!(&bytes[..8], MAGIC, "invalid rollback journal magic");
    let records = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
    assert!(records > 0, "journal has no spilled records and is not hot");
    bytes
}

#[cfg(unix)]
#[test]
fn crash_left_hot_rollback_journal_is_recovered_natively() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    drop(store);
    let db = db_path(&root);
    crash_with_uncommitted_generation(&db);

    let journal = root.join(ROOT_LOCAL_DIR).join("index.sqlite-journal");
    let journal_before = read_hot_journal(&journal);
    let xdg = TempDir::new().unwrap();
    let locks = TempDir::new().unwrap();
    // Taken only after the spawn above (the spawn helper holds the mutex itself): held across
    // the drop-then-relock below so no crash-helper child can inherit these lock fds
    // (see selection::lock_hold_guard).
    let _guard = crate::selection::lock_hold_guard();
    let selected = crate::open_stores(&root, Some(xdg.path()), Some(locks.path()));

    // The hot journal needs write access to recover, so the open goes read-write and SQLite
    // rolls the uncommitted transaction back natively (ADR-0050); the store stays root-local.
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    let warning = selected.warning.as_deref().expect("recovery notice");
    assert!(warning.contains("recovered crash-left state"), "{warning}");
    assert!(
        !journal.exists(),
        "the recovered journal is deleted after the open"
    );
    let conn = Connection::open(&db).unwrap();
    let generation: Vec<u8> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'generation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        generation,
        1u64.to_be_bytes(),
        "the uncommitted generation 99 was rolled back"
    );
    drop(conn);

    // The recovered store is fully usable.
    selected.store.publish(&snapshot(4)).unwrap();
    assert_eq!(selected.store.load().unwrap().active.unwrap().generation, 4);

    // The missing-main creation path must still preserve an orphaned hot journal.
    drop(selected);
    fs::remove_file(&db).unwrap();
    fs::write(&journal, &journal_before).unwrap();
    let orphan_names = sidecar_names(&root.join(ROOT_LOCAL_DIR));
    let selected = crate::open_stores(&root, Some(xdg.path()), Some(locks.path()));
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    assert!(!db.exists());
    assert_eq!(fs::read(&journal).unwrap(), journal_before);
    assert_eq!(sidecar_names(&root.join(ROOT_LOCAL_DIR)), orphan_names);
}

#[cfg(unix)]
#[test]
fn corrupt_db_with_hot_journal_is_left_untouched() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    drop(store);
    let db = db_path(&root);
    crash_with_uncommitted_generation(&db);
    fs::write(&db, b"corrupt main database").unwrap();
    let journal = root.join(ROOT_LOCAL_DIR).join("index.sqlite-journal");
    let journal_before = read_hot_journal(&journal);
    let main_before = fs::read(&db).unwrap();
    let names_before = sidecar_names(&root.join(ROOT_LOCAL_DIR));

    // Recovery is required before SQLite can classify the main DB. The failed read-only probe
    // must not recover, quarantine, or otherwise change either file.
    assert!(matches!(open_root_local(&root), Err(OpenError::Failed(_))));
    assert_eq!(fs::read(&db).unwrap(), main_before);
    assert_eq!(fs::read(&journal).unwrap(), journal_before);
    assert_eq!(sidecar_names(&root.join(ROOT_LOCAL_DIR)), names_before);
}

#[test]
fn quarantine_moves_all_sidecars() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("index.sqlite");
    fs::write(&db, b"db").unwrap();
    for (suffix, content) in [
        ("-wal", b"wal".as_slice()),
        ("-shm", b"shm"),
        ("-journal", b"journal"),
    ] {
        fs::write(dir.path().join(format!("index.sqlite{suffix}")), content).unwrap();
    }

    let destination = quarantine(&db, "corrupt").unwrap();
    assert_eq!(fs::read(&destination).unwrap(), b"db");
    assert!(!db.exists());
    for (suffix, content) in [
        ("-wal", b"wal".as_slice()),
        ("-shm", b"shm"),
        ("-journal", b"journal"),
    ] {
        assert!(!dir.path().join(format!("index.sqlite{suffix}")).exists());
        let mut sidecar: OsString = destination.as_os_str().to_os_string();
        sidecar.push(suffix);
        assert_eq!(fs::read(PathBuf::from(sidecar)).unwrap(), content);
    }
}

#[test]
fn failed_create_cleanup_removes_rollback_journal() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("index.sqlite");
    fs::write(&db, b"partial").unwrap();
    fs::write(dir.path().join("index.sqlite-journal"), b"hot journal").unwrap();
    remove_with_sidecars(&db);
    assert!(!db.exists());
    assert!(!dir.path().join("index.sqlite-journal").exists());
}

#[test]
fn newer_versions_are_bypassed_untouched() {
    for key in ["schema_version", "filter_version", "encoding_version"] {
        let (_dir, root) = temp_root();
        let store = open_root(&root);
        store.publish(&snapshot(3)).unwrap();
        drop(store);
        let db = db_path(&root);
        set_meta_u64(&db, key, 99);
        let before = fs::read(&db).unwrap();
        match open_root_local(&root) {
            Err(OpenError::Unsupported(_)) => {}
            other => panic!("expected Unsupported for {key}, got {other:?}"),
        }
        assert_eq!(fs::read(&db).unwrap(), before, "{key} must stay untouched");
    }
}

#[test]
fn newer_version_in_live_wal_is_bypassed_without_touching_bytes() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(3)).unwrap();
    let db = db_path(&root);
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA wal_autocheckpoint = 0").unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![META_SCHEMA_VERSION, 99u64.to_be_bytes().as_slice()],
    )
    .unwrap();
    let sidecar = |suffix: &str| {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        PathBuf::from(path)
    };
    let wal = sidecar("-wal");
    assert!(wal.is_file(), "the newer version must be in a live WAL");
    let before_db = fs::read(&db).unwrap();
    let before_wal = fs::read(&wal).unwrap();
    let before_names = sidecar_names(&root.join(ROOT_LOCAL_DIR));

    // Recovery state is present, so the open goes read-write and lets SQLite recover
    // natively; the version is validated on that connection before any application write,
    // and the newer schema is bypassed. Our connection is not the last one (store and conn
    // are still open), so closing it checkpoints nothing and no bytes change.
    assert!(matches!(
        open_root_local(&root),
        Err(OpenError::Unsupported(_))
    ));
    assert_eq!(fs::read(&db).unwrap(), before_db);
    assert_eq!(fs::read(&wal).unwrap(), before_wal);
    assert_eq!(sidecar_names(&root.join(ROOT_LOCAL_DIR)), before_names);
    drop(conn);
    drop(store);
}

#[test]
fn generation_metadata_is_reconciled_without_reusing_old_generations() {
    // A missing v2 floor is repaired from the active snapshot, not reset to zero.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(5)).unwrap();
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute("DELETE FROM meta WHERE key = ?1", [META_GENERATION])
        .unwrap();
    drop(conn);
    let store = open_root(&root);
    assert_eq!(store.generation(), 5);
    assert_eq!(store.load().unwrap().active.unwrap().generation, 5);
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    assert_eq!(meta_get_u64(&conn, META_GENERATION).unwrap(), Some(5));
    drop(conn);

    // Malformed app-owned metadata is quarantined rather than reported as a healthy empty store.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(5)).unwrap();
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![META_GENERATION, b"bad".as_slice()],
    )
    .unwrap();
    drop(conn);
    let opened = open_root_local(&root).expect("corrupt metadata is rebuilt");
    assert!(opened.notice.unwrap().contains("quarantined"));
    assert_eq!(opened.store.generation(), 0);
    assert_eq!(opened.store.load().unwrap(), StoredIndex::default());
}

#[test]
fn newer_v1_filter_is_bypassed_before_migration_writes() {
    let (_dir, root) = temp_root();
    let dir = root.join(ROOT_LOCAL_DIR);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(MARKER_FILE), MARKER_CONTENT).unwrap();
    let db = db_path(&root);
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA_V1_DDL).unwrap();
    meta_put_u64(&conn, META_SCHEMA_VERSION, SCHEMA_VERSION_V1).unwrap();
    meta_put_u64(&conn, META_FILTER_VERSION, FILTER_VERSION + 1).unwrap();
    drop(conn);
    let before = fs::read(&db).unwrap();
    let before_names = sidecar_names(&dir);

    assert!(matches!(
        open_root_local(&root),
        Err(OpenError::Unsupported(_))
    ));
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(sidecar_names(&dir), before_names);
    let conn = Connection::open(&db).unwrap();
    assert_eq!(
        meta_get_u64(&conn, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION_V1)
    );
}

#[test]
fn migration_derives_a_missing_generation_from_preserved_state() {
    let (_dir, root) = temp_root();
    let dir = root.join(ROOT_LOCAL_DIR);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(MARKER_FILE), MARKER_CONTENT).unwrap();
    let db = db_path(&root);
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA_V1_DDL).unwrap();
    meta_put_u64(&conn, META_SCHEMA_VERSION, SCHEMA_VERSION_V1).unwrap();
    meta_put_u64(&conn, META_ACTIVE_GENERATION, 5).unwrap();
    conn.execute(
        "INSERT INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
         VALUES (?1, ?2, 0, NULL, NULL)",
        params![b"dir".as_slice(), KIND_DIR],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO checkpoint (id, generation, coverage, directories, files)
         VALUES (1, 6, ?1, 2, 1)",
        [COVERAGE_DEGRADED],
    )
    .unwrap();
    drop(conn);

    let store = open_root(&root);
    assert_eq!(store.generation(), 6);
    assert_eq!(store.resume_generation(), None);
    let loaded = store.load().unwrap();
    assert_eq!(loaded.active.unwrap().generation, 5);
    assert_eq!(loaded.checkpoint.unwrap().generation, 6);
}

#[test]
fn migration_from_v1_backs_up_and_preserves_data() {
    for with_errors_column in [false, true] {
        let (_dir, root) = temp_root();
        let dir = root.join(ROOT_LOCAL_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(MARKER_FILE), MARKER_CONTENT).unwrap();
        let db = db_path(&root);
        let conn = Connection::open(&db).unwrap();
        if with_errors_column {
            conn.execute_batch(SCHEMA_V2_DDL).unwrap();
        } else {
            conn.execute_batch(SCHEMA_V1_DDL).unwrap();
        }
        // v1 meta: schema 1, no filter/encoding keys yet.
        meta_put_u64(&conn, META_SCHEMA_VERSION, SCHEMA_VERSION_V1).unwrap();
        meta_put_u64(&conn, META_GENERATION, 6).unwrap();
        meta_put_u64(&conn, META_ACTIVE_GENERATION, 5).unwrap();
        conn.execute(
            "INSERT INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
             VALUES (?1, ?2, 0, NULL, NULL)",
            params![b"dir".as_slice(), KIND_DIR],
        )
        .unwrap();
        if with_errors_column {
            conn.execute(
                "INSERT INTO checkpoint (id, generation, coverage, directories, files, errors)
                 VALUES (1, 6, ?1, 2, 1, 0)",
                [COVERAGE_BUILDING],
            )
            .unwrap();
        } else {
            conn.execute(
                "INSERT INTO checkpoint (id, generation, coverage, directories, files)
                 VALUES (1, 6, ?1, 2, 1)",
                [COVERAGE_BUILDING],
            )
            .unwrap();
        }
        drop(conn);

        let opened = open_root_local(&root).expect("migration succeeds");
        let notice = opened.notice.expect("migration notice");
        assert!(notice.contains("migrated"), "{notice}");
        let store = opened.store;
        let loaded = store.load().unwrap();
        let active = loaded.active.expect("active snapshot preserved");
        assert_eq!(active.generation, 5);
        assert_eq!(active.nodes.len(), 1);
        let checkpoint = loaded.checkpoint.expect("checkpoint preserved");
        assert_eq!(checkpoint.generation, 6);
        assert_eq!(
            checkpoint.errors, 0,
            "scan errors default in from the migration"
        );
        assert_eq!(store.generation(), 6);
        assert_eq!(store.resume_generation(), Some(6));

        // Schema is now v4 with the errors column, filter/encoding keys, and tempo facets.
        let conn = Connection::open(&db).unwrap();
        assert_eq!(
            meta_get_u64(&conn, META_SCHEMA_VERSION).unwrap(),
            Some(SCHEMA_VERSION)
        );
        assert!(column_exists(&conn, "checkpoint", "errors").unwrap());
        assert_eq!(
            meta_get_u64(&conn, META_FILTER_VERSION).unwrap(),
            Some(FILTER_VERSION)
        );
        assert_eq!(
            meta_get_u64(&conn, META_ENCODING_VERSION).unwrap(),
            Some(ENCODING_VERSION)
        );
        drop(conn);

        // The pre-migration backup exists and still holds the v1 data.
        let backups: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".pre-v1-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        let backup = Connection::open(&backups[0]).unwrap();
        assert_eq!(
            meta_get_u64(&backup, META_SCHEMA_VERSION).unwrap(),
            Some(SCHEMA_VERSION_V1)
        );
        let count: i64 = backup
            .query_row("SELECT COUNT(*) FROM active_nodes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
}

#[test]
fn migration_from_v2_adds_tempo_facets_with_a_backup() {
    let (_dir, root) = temp_root();
    let dir = root.join(ROOT_LOCAL_DIR);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(MARKER_FILE), MARKER_CONTENT).unwrap();
    let db = db_path(&root);
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA_V2_DDL).unwrap();
    meta_put_u64(&conn, META_SCHEMA_VERSION, SCHEMA_VERSION_V2).unwrap();
    meta_put_u64(&conn, META_FILTER_VERSION, FILTER_VERSION).unwrap();
    meta_put_u64(&conn, META_ENCODING_VERSION, ENCODING_VERSION).unwrap();
    meta_put_u64(&conn, META_ACTIVE_GENERATION, 4).unwrap();
    conn.execute(
        "INSERT INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
         VALUES (?1, ?2, 0, NULL, NULL)",
        params![b"dir".as_slice(), KIND_DIR],
    )
    .unwrap();
    drop(conn);

    let opened = open_root_local(&root).expect("v2 migration succeeds");
    assert!(
        opened.notice.unwrap().contains("from schema v2 to v5"),
        "the notice names the actual source version"
    );
    let store = opened.store;
    assert_eq!(store.load().unwrap().active.unwrap().generation, 4);
    let conn = Connection::open(&db).unwrap();
    assert_eq!(
        meta_get_u64(&conn, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION)
    );
    let facet_tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'facets'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(facet_tables, 1);
    drop(conn);

    let backups: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".pre-v2-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let backup = Connection::open(&backups[0]).unwrap();
    assert_eq!(
        meta_get_u64(&backup, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION_V2)
    );
}

#[test]
fn migration_from_v3_rebuilds_facets_behind_a_generation_fence() {
    let (_dir, root) = temp_root();
    let dir = root.join(ROOT_LOCAL_DIR);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(MARKER_FILE), MARKER_CONTENT).unwrap();
    let db = db_path(&root);
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA_V2_DDL).unwrap();
    conn.execute_batch(SCHEMA_V3_FACETS_DDL).unwrap();
    meta_put_u64(&conn, META_SCHEMA_VERSION, SCHEMA_VERSION_V3).unwrap();
    meta_put_u64(&conn, META_FILTER_VERSION, FILTER_VERSION).unwrap();
    meta_put_u64(&conn, META_ENCODING_VERSION, ENCODING_VERSION).unwrap();
    meta_put_u64(&conn, META_GENERATION, 7).unwrap();
    meta_put_u64(&conn, META_ACTIVE_GENERATION, 7).unwrap();
    conn.execute(
        "INSERT INTO facets
         (path, provider, version, kind, size, mtime_secs, mtime_nanos, bpm, basis, confidence)
         VALUES (?1, 'tempo', '3', 2, 42, 1700000000, 123456789, 99.0, 0, 0.5)",
        [os_str_bytes(OsStr::new("dir/song.wav")).as_ref()],
    )
    .unwrap();
    drop(conn);

    let opened = open_root_local(&root).expect("v3 migration succeeds");
    assert!(
        opened.notice.unwrap().contains("from schema v3 to v5"),
        "the notice names the actual source version"
    );
    let store = opened.store;
    let file = facet_file();
    let key = tempo_key("3");
    assert_eq!(
        store.get(&file, &key).unwrap(),
        None,
        "the preserved v3 row is orphaned behind generation floor 1"
    );
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(tempo_facet()));
    let conn = Connection::open(&db).unwrap();
    assert_eq!(
        meta_get_u64(&conn, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION)
    );
    assert_eq!(meta_get_u64(&conn, META_FACET_GENERATION).unwrap(), Some(1));
    drop(conn);
    drop(store);

    let backups: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".pre-v3-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let backup = Connection::open(&backups[0]).unwrap();
    assert_eq!(
        meta_get_u64(&backup, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION_V3)
    );
    let old_rows: i64 = backup
        .query_row("SELECT COUNT(*) FROM facets", [], |row| row.get(0))
        .unwrap();
    assert_eq!(old_rows, 1, "the backup preserves the intermediate row");
}

#[test]
fn migration_from_compatible_v3_preserves_current_facets_and_a_newer_floor() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    store.clear().unwrap();
    store.clear().unwrap();
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    drop(store);

    // Simulate an intermediate v3 database that already has the generation column and floor.
    let db = db_path(&root);
    set_meta_u64(&db, META_SCHEMA_VERSION, SCHEMA_VERSION_V3);
    let opened = open_root_local(&root).expect("compatible v3 migration succeeds");
    assert!(
        opened.notice.unwrap().contains("from schema v3 to v5"),
        "the notice names the actual source version"
    );
    let store = opened.store;
    assert_eq!(
        store.get(&file, &key).unwrap(),
        Some(tempo_facet()),
        "a compatible table and its current-generation row are kept"
    );
    let conn = Connection::open(&db).unwrap();
    assert_eq!(
        meta_get_u64(&conn, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION)
    );
    assert_eq!(
        meta_get_u64(&conn, META_FACET_GENERATION).unwrap(),
        Some(2),
        "migration never lowers an existing floor to the v3 minimum"
    );
    let temporary_tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'facets_v3'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(temporary_tables, 0, "no rebuild table is left behind");
}

#[test]
fn migration_from_v4_adds_the_skipped_column_with_a_backup() {
    let (_dir, root) = temp_root();
    let dir = root.join(ROOT_LOCAL_DIR);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(MARKER_FILE), MARKER_CONTENT).unwrap();
    let db = db_path(&root);
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA_V4_DDL).unwrap();
    meta_put_u64(&conn, META_SCHEMA_VERSION, SCHEMA_VERSION_V4).unwrap();
    meta_put_u64(&conn, META_FILTER_VERSION, FILTER_VERSION).unwrap();
    meta_put_u64(&conn, META_ENCODING_VERSION, ENCODING_VERSION).unwrap();
    meta_put_u64(&conn, META_GENERATION, 3).unwrap();
    conn.execute(
        "INSERT INTO checkpoint (id, generation, coverage, directories, files, errors)
         VALUES (1, 3, ?1, 2, 1, 0)",
        [COVERAGE_BUILDING],
    )
    .unwrap();
    drop(conn);

    let opened = open_root_local(&root).expect("v4 migration succeeds");
    assert!(
        opened.notice.unwrap().contains("from schema v4 to v5"),
        "the notice names the actual source version"
    );
    let checkpoint = opened.store.load().unwrap().checkpoint.unwrap();
    assert_eq!(checkpoint.generation, 3);
    assert_eq!(checkpoint.directories, 2);
    assert_eq!(
        checkpoint.skipped, 0,
        "a v4 checkpoint gains a zero skip count"
    );
    let conn = Connection::open(&db).unwrap();
    assert_eq!(
        meta_get_u64(&conn, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION)
    );
    drop(conn);

    let backups: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(".pre-v4-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let backup = Connection::open(&backups[0]).unwrap();
    assert_eq!(
        meta_get_u64(&backup, META_SCHEMA_VERSION).unwrap(),
        Some(SCHEMA_VERSION_V4)
    );
}

#[test]
fn filter_and_encoding_invalidate_independently() {
    for key in ["filter_version", "encoding_version"] {
        let (_dir, root) = temp_root();
        let store = open_root(&root);
        store.publish(&snapshot(3)).unwrap();
        drop(store);
        let db = db_path(&root);
        set_meta_u64(&db, key, 0);

        let opened = open_root_local(&root).expect("invalidated store is rebuilt");
        let notice = opened.notice.expect("invalidation notice");
        assert!(notice.contains("quarantined"), "{notice}");
        assert_eq!(opened.store.load().unwrap(), StoredIndex::default());
        let names = sidecar_names(&root.join(ROOT_LOCAL_DIR));
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("index.sqlite.invalid-")),
            "{names:?}"
        );
    }

    // A newer encoding version wins over an older filter version: bypass, untouched.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(3)).unwrap();
    drop(store);
    let db = db_path(&root);
    set_meta_u64(&db, "filter_version", 0);
    set_meta_u64(&db, "encoding_version", 99);
    let before = fs::read(&db).unwrap();
    assert!(matches!(
        open_root_local(&root),
        Err(OpenError::Unsupported(_))
    ));
    assert_eq!(fs::read(&db).unwrap(), before);
}

#[test]
fn corrupt_dtos_are_rejected_on_load() {
    // Absolute node path.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
         VALUES (?1, ?2, 0, NULL, NULL)",
        params![b"/absolute".as_slice(), KIND_FILE],
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        open_root(&root).load(),
        Err(IndexStoreError::Corrupt(_))
    ));

    // Distinct raw BLOB keys that normalize to one adapter path are corrupt, not silently merged.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute(
        "INSERT INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
         VALUES (?1, ?2, 0, NULL, NULL)",
        params![b"dir//song.mp3".as_slice(), KIND_FILE],
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        open_root(&root).load(),
        Err(IndexStoreError::Corrupt(_))
    ));

    // Unknown node kind.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
         VALUES (?1, 99, 0, NULL, NULL)",
        [b"dir".as_slice()],
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        open_root(&root).load(),
        Err(IndexStoreError::Corrupt(_))
    ));

    // Out-of-range mtime nanoseconds.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO active_nodes (path, kind, size, mtime_secs, mtime_nanos)
         VALUES (?1, ?2, 0, 1, 2000000000)",
        params![b"dir".as_slice(), KIND_DIR],
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        open_root(&root).load(),
        Err(IndexStoreError::Corrupt(_))
    ));

    // A checkpoint with Complete coverage.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    drop(store);
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute(
        "INSERT INTO checkpoint (id, generation, coverage, directories, files, errors, skipped)
         VALUES (1, 2, ?1, 0, 0, 0, 0)",
        [COVERAGE_COMPLETE],
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        open_root(&root).load(),
        Err(IndexStoreError::Corrupt(_))
    ));
}

#[test]
fn live_backup_is_consistent_in_wal_mode() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    {
        let conn = store.lock();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }
    store.publish(&snapshot(4)).unwrap();
    store
        .save_checkpoint(&checkpoint(5, ScanCoverage::Building))
        .unwrap();

    let backup_path = root.join("backup.sqlite");
    store.backup_to(&backup_path).unwrap();

    let backup = Connection::open(&backup_path).unwrap();
    let active_count: i64 = backup
        .query_row("SELECT COUNT(*) FROM active_nodes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(active_count, snapshot(4).nodes.len() as i64);
    assert_eq!(meta_get_u64(&backup, META_GENERATION).unwrap(), Some(5));
    let checkpoint_generation: i64 = backup
        .query_row(
            "SELECT generation FROM checkpoint WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(checkpoint_generation, 5);
    drop(backup);

    // The source stays writable after the live backup.
    store.publish(&snapshot(6)).unwrap();
    assert_eq!(store.load().unwrap().active.unwrap().generation, 6);
}

#[test]
fn crash_left_wal_is_recovered_natively_then_bypassed_when_newer() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.publish(&snapshot(1)).unwrap();
    {
        let conn = store.lock();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint = 0")
            .unwrap();
    }
    store.publish(&snapshot(2)).unwrap();
    store
        .save_checkpoint(&checkpoint(3, ScanCoverage::Building))
        .unwrap();
    {
        let conn = store.lock();
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![META_SCHEMA_VERSION, 99u64.to_be_bytes().as_slice()],
        )
        .unwrap();
    }

    // Copy only while the source is idle between committed writes. The main DB still says an
    // older schema; schema 99 exists only in the copied WAL. This is a crash fixture, not the
    // production backup mechanism (which uses VACUUM INTO).
    let source = db_path(&root);
    let mut wal_name = source.as_os_str().to_os_string();
    wal_name.push("-wal");
    let wal = PathBuf::from(wal_name);
    assert!(wal.is_file());
    let copied = TempDir::new().unwrap();
    let copied_root = copied.path().join("root");
    fs::create_dir_all(copied_root.join(ROOT_LOCAL_DIR)).unwrap();
    fs::write(
        copied_root.join(ROOT_LOCAL_DIR).join(MARKER_FILE),
        MARKER_CONTENT,
    )
    .unwrap();
    let copied_db = db_path(&copied_root);
    fs::copy(&source, &copied_db).unwrap();
    let mut copied_wal_name = copied_db.as_os_str().to_os_string();
    copied_wal_name.push("-wal");
    let copied_wal = PathBuf::from(copied_wal_name);
    fs::copy(&wal, &copied_wal).unwrap();
    let before_wal = fs::read(&copied_wal).unwrap();
    drop(store);

    let xdg = TempDir::new().unwrap();
    let locks = TempDir::new().unwrap();
    let _guard = crate::selection::lock_hold_guard();
    let selected = crate::open_stores(&copied_root, Some(xdg.path()), Some(locks.path()));

    // Recovery state is present, so the open goes read-write: SQLite recovers the WAL
    // natively (our connection is the last one, so closing checkpoints it into the main DB
    // and removes the sidecars), the post-open version check then sees schema 99 and bypasses.
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    let warning = selected.warning.as_deref().expect("bypass warning");
    assert!(warning.contains("newer"), "{warning}");
    assert!(
        !copied_wal.exists(),
        "the recovered WAL is checkpointed and removed"
    );
    let conn = Connection::open(&copied_db).unwrap();
    let schema: Vec<u8> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        schema,
        99u64.to_be_bytes(),
        "the recovered main DB now carries the WAL's schema"
    );
    drop(conn);
    drop(selected);

    // Nor may fresh creation consume an orphaned WAL when the main DB is absent.
    fs::remove_file(&copied_db).unwrap();
    fs::write(&copied_wal, &before_wal).unwrap();
    let orphan_names = sidecar_names(&copied_root.join(ROOT_LOCAL_DIR));
    let selected = crate::open_stores(&copied_root, Some(xdg.path()), Some(locks.path()));
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    assert!(!copied_db.exists());
    assert_eq!(fs::read(&copied_wal).unwrap(), before_wal);
    assert_eq!(
        sidecar_names(&copied_root.join(ROOT_LOCAL_DIR)),
        orphan_names
    );
}

fn facet_file() -> FacetFile {
    FacetFile {
        path: PathBuf::from("dir/song.wav"),
        stamp: FileStamp {
            size: 42,
            modified: Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
        },
    }
}

fn tempo_key(version: &str) -> FacetKey {
    FacetKey::new(
        &ProviderInfo {
            id: "tempo".into(),
            version: version.into(),
            produces: vec![FacetKind::Tempo],
            cost: Cost::Moderate,
        },
        FacetKind::Tempo,
    )
}

fn tempo_facet() -> Facet {
    Facet {
        value: FacetValue::Tempo(Tempo {
            bpm: 123.4,
            basis: Basis::Signal,
            map: Some(Arc::new(TempoMap {
                spans: vec![
                    TempoSpan {
                        start: 0,
                        bpm: 120.0,
                        confidence: 0.9,
                        beat: Some(BeatPhase {
                            offset: 120.5,
                            confidence: 0.85,
                        }),
                        // A candidate set (ADR-0056): the primary grid plus a rival.
                        candidates: vec![
                            BeatPhase {
                                offset: 120.5,
                                confidence: 0.85,
                            },
                            BeatPhase {
                                offset: 12020.5,
                                confidence: 0.4,
                            },
                        ],
                    },
                    TempoSpan {
                        start: 44_100,
                        bpm: 128.0,
                        confidence: 0.8,
                        beat: None,
                        candidates: Vec::new(),
                    },
                ],
            })),
        }),
        confidence: Some(0.75),
    }
}

#[test]
fn tempo_facets_round_trip_and_invalidate_by_stamp_version_and_retention() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    let facet = tempo_facet();
    store.put(&file, key.clone(), facet.clone()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(facet.clone()));
    drop(store);
    let store = open_root(&root);
    assert_eq!(
        store.get(&file, &key).unwrap(),
        Some(facet.clone()),
        "an ordinary reopen keeps the same facet generation"
    );

    let mut changed = file.clone();
    changed.stamp.size += 1;
    assert_eq!(store.get(&changed, &key).unwrap(), None);
    assert_eq!(store.get(&file, &tempo_key("4")).unwrap(), None);

    store.retain(&HashSet::from([file.path.clone()])).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(facet.clone()));
    store.retain(&HashSet::new()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), None);

    store.put(&file, key.clone(), facet).unwrap();
    store.clear().unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), None);
}

/// Copy tools and some filesystems truncate modification times to whole seconds. A copied library
/// must still reuse its facets, in either direction, without loosening any other comparison.
#[test]
fn tempo_facets_survive_truncated_modification_times() {
    const SECONDS: u64 = 1_700_000_000;
    let at = |seconds: u64, nanos: u32| {
        let mut file = facet_file();
        file.stamp.modified = Some(UNIX_EPOCH + Duration::new(seconds, nanos));
        file
    };
    let precise = at(SECONDS, 123_456_789);
    let truncated = at(SECONDS, 0);
    let key = tempo_key("3");
    let facet = tempo_facet();

    for (stored, copied) in [(&precise, &truncated), (&truncated, &precise)] {
        let (_dir, root) = temp_root();
        let store = open_root(&root);
        store.put(stored, key.clone(), facet.clone()).unwrap();
        assert_eq!(store.get(copied, &key).unwrap(), Some(facet.clone()));
        assert_eq!(
            store.get(stored, &key).unwrap(),
            Some(facet.clone()),
            "a lookup from the copy leaves the original reusable"
        );

        let mut resized = copied.clone();
        resized.stamp.size += 1;
        assert_eq!(store.get(&resized, &key).unwrap(), None, "size differs");
        assert_eq!(
            store.get(&at(SECONDS + 1, 0), &key).unwrap(),
            None,
            "whole seconds differ"
        );
    }

    let (_dir, root) = temp_root();
    let store = open_root(&root);
    store.put(&precise, key.clone(), facet).unwrap();
    assert_eq!(
        store.get(&at(SECONDS, 987_654_321), &key).unwrap(),
        None,
        "two precise times must match exactly"
    );
}

#[test]
fn invalid_tempo_dto_does_not_disable_the_store() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    let mut invalid = tempo_facet();
    let FacetValue::Tempo(tempo) = &mut invalid.value else {
        unreachable!()
    };
    tempo.map = Some(Arc::new(TempoMap {
        spans: vec![TempoSpan {
            start: 1,
            bpm: 120.0,
            confidence: 0.9,
            beat: None,
            candidates: Vec::new(),
        }],
    }));
    assert!(matches!(
        store.put(&file, key.clone(), invalid),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(tempo_facet()));
}

#[test]
fn tempo_span_beat_must_agree_with_its_first_candidate() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    let mut invalid = tempo_facet();
    let FacetValue::Tempo(tempo) = &mut invalid.value else {
        unreachable!()
    };
    let map = Arc::make_mut(tempo.map.as_mut().unwrap());
    // The primary grid disagrees with the first candidate (ADR-0056 invariant).
    map.spans[0].beat = Some(BeatPhase {
        offset: 999.0,
        confidence: 0.85,
    });
    assert!(matches!(
        store.put(&file, key.clone(), invalid),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
}

#[test]
fn tempo_span_candidates_need_a_primary_grid() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    let mut invalid = tempo_facet();
    let FacetValue::Tempo(tempo) = &mut invalid.value else {
        unreachable!()
    };
    let map = Arc::make_mut(tempo.map.as_mut().unwrap());
    map.spans[0].beat = None;
    assert!(matches!(
        store.put(&file, key.clone(), invalid),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
}

#[test]
fn an_old_format_tempo_map_blob_is_rejected_loudly() {
    // A pre-ADR-0056 fixed-record blob (no format tag) under the current provider key must
    // not be misparsed: the read fails, the row is dropped, and the store stays usable.
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("6");
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    let conn = Connection::open(db_path(&root)).unwrap();
    // The old layout: count u32, then 25-byte records (start, bpm, confidence, tag, offset,
    // confidence) with no format byte.
    let mut old_blob = Vec::new();
    old_blob.extend_from_slice(&1u32.to_le_bytes());
    old_blob.extend_from_slice(&0u64.to_le_bytes());
    old_blob.extend_from_slice(&120.0f32.to_le_bytes());
    old_blob.extend_from_slice(&0.9f32.to_le_bytes());
    old_blob.push(1u8);
    old_blob.extend_from_slice(&120.5f32.to_le_bytes());
    old_blob.extend_from_slice(&0.85f32.to_le_bytes());
    conn.execute(
        "UPDATE facets SET tempo_map = ?1 WHERE path = ?2 AND provider = 'tempo'",
        params![old_blob, os_str_bytes(file.path.as_os_str()).as_ref()],
    )
    .unwrap();
    drop(conn);
    assert_eq!(store.get(&file, &key).unwrap(), None);
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
    // The store still serves a fresh write.
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(tempo_facet()));
}

#[test]
fn failed_reindex_clear_orphans_old_facets_across_reopen() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    let mut old = tempo_facet();
    let FacetValue::Tempo(tempo) = &mut old.value else {
        unreachable!()
    };
    tempo.bpm = 99.0;
    store.put(&file, key.clone(), old).unwrap();

    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_facet_clear
         BEFORE DELETE ON facets
         BEGIN SELECT RAISE(ABORT, 'scripted clear failure'); END;",
    )
    .unwrap();
    drop(conn);
    assert!(store.clear().is_err());
    assert_eq!(
        store.get(&file, &key).unwrap(),
        None,
        "the local generation fence applies even when deletion fails"
    );
    drop(store);

    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute_batch("DROP TRIGGER reject_facet_clear")
        .unwrap();
    drop(conn);
    let store = open_root(&root);
    assert_eq!(
        store.get(&file, &key).unwrap(),
        None,
        "the persisted generation fence orphans the old row after reopen"
    );

    let fresh = tempo_facet();
    store.put(&file, key.clone(), fresh.clone()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(fresh));
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
}

#[test]
fn a_corrupt_stored_facet_is_a_miss_not_a_store_failure() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    let file = facet_file();
    let key = tempo_key("3");
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    let conn = Connection::open(db_path(&root)).unwrap();
    conn.execute("UPDATE facets SET basis = 99", []).unwrap();
    drop(conn);

    assert_eq!(store.get(&file, &key).unwrap(), None);
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
    assert_eq!(
        store.get(&file, &key).unwrap(),
        None,
        "the corrupt row was deleted rather than disabling the store"
    );
    store.put(&file, key.clone(), tempo_facet()).unwrap();
    assert_eq!(store.get(&file, &key).unwrap(), Some(tempo_facet()));
}

#[test]
fn invalid_dtos_are_rejected_on_write() {
    let (_dir, root) = temp_root();
    let store = open_root(&root);
    assert!(matches!(
        store.save_checkpoint(&checkpoint(1, ScanCoverage::Complete)),
        Err(IndexStoreError::Corrupt(_))
    ));
    let mut bad = snapshot(1);
    bad.nodes[0].path = PathBuf::from("/absolute");
    assert!(matches!(
        store.publish(&bad),
        Err(IndexStoreError::Corrupt(_))
    ));
    let mut duplicate = snapshot(1);
    duplicate.nodes.push(duplicate.nodes[0].clone());
    assert!(matches!(
        store.publish(&duplicate),
        Err(IndexStoreError::Corrupt(_))
    ));
    let mut too_big = snapshot(1);
    too_big.nodes[0].stamp.size = i64::MAX as u64 + 1;
    assert!(matches!(
        store.publish(&too_big),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(store.load().unwrap(), StoredIndex::default());
    assert_eq!(store.generation(), 0);
    assert_eq!(store.persistence(), IndexPersistence::RootLocal);
}

#[test]
fn journal_mode_follows_the_filesystem() {
    // Local tempdirs are not network filesystems, so WAL is desired (ADR-0050).
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("index.sqlite");
    assert_eq!(desired_journal_mode(&db), "wal");
}

#[cfg(unix)]
#[test]
fn network_filesystem_magics_are_recognized() {
    assert!(is_network_filesystem(0x6969), "NFS");
    assert!(is_network_filesystem(0xFF534D42), "CIFS");
    assert!(is_network_filesystem(0xFE534D42), "SMB2");
    assert!(is_network_filesystem(0x01021997), "9P");
    assert!(!is_network_filesystem(0xEF53), "ext4");
    assert!(!is_network_filesystem(0x9123683E), "btrfs");
    assert!(!is_network_filesystem(0x2FC12FC1), "zfs");
}

#[test]
fn sqlite_header_check_reads_plain_bytes() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("index.sqlite");
    assert!(!has_sqlite_header(&db), "a missing file has no header");
    fs::write(&db, b"corrupt main database").unwrap();
    assert!(!has_sqlite_header(&db), "garbage is not a SQLite header");
    fs::remove_file(&db).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TABLE t (x INTEGER)").unwrap();
    drop(conn);
    assert!(has_sqlite_header(&db));
}

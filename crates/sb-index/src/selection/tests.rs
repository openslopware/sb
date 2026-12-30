//! Tests for store selection, locking and the fallback wrapper.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::Connection;
use sb_core::{EntryKind, FileStamp, IndexNode, ScanCoverage};
use tempfile::TempDir;

use super::*;
use crate::sqlite;
use crate::volatile::VolatileIndexStore;

fn node(path: &str) -> IndexNode {
    IndexNode {
        path: PathBuf::from(path),
        kind: EntryKind::File,
        stamp: FileStamp {
            size: 42,
            modified: Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
        },
    }
}

fn snapshot(generation: u64) -> LibrarySnapshot {
    LibrarySnapshot {
        generation,
        nodes: vec![node("dir/song.mp3")],
    }
}

fn checkpoint(generation: u64, coverage: ScanCoverage) -> ScanCheckpoint {
    ScanCheckpoint {
        generation,
        coverage,
        working: vec![node("dir/song.mp3")],
        retained: vec![],
        remaining: vec![PathBuf::from("")],
        visited: vec![],
        authoritative: vec![PathBuf::from("")],
        directories: 1,
        files: 1,
        errors: 0,
        skipped: 0,
    }
}

struct Fixture {
    _root_dir: TempDir,
    _xdg_dir: TempDir,
    _lock_dir: TempDir,
    root: PathBuf,
    xdg: PathBuf,
    locks: PathBuf,
}

fn fixture() -> Fixture {
    let root_dir = TempDir::new().unwrap();
    let xdg_dir = TempDir::new().unwrap();
    let lock_dir = TempDir::new().unwrap();
    Fixture {
        root: root_dir.path().to_path_buf(),
        xdg: xdg_dir.path().to_path_buf(),
        locks: lock_dir.path().to_path_buf(),
        _root_dir: root_dir,
        _xdg_dir: xdg_dir,
        _lock_dir: lock_dir,
    }
}

/// Fast timeouts for tests that wait out idle sessions. The reaper tick is 250 ms, so an
/// idle session is released within ~idle + 250 ms; the lock waits must outlast that.
fn fast_timeouts() -> SessionTimeouts {
    SessionTimeouts {
        contention: Duration::from_secs(5),
        verify: Duration::from_secs(3),
        idle: Duration::from_millis(300),
    }
}

/// Sleeps past an idle session's release (idle timeout plus one reaper tick, with margin).
fn wait_for_idle_release() {
    std::thread::sleep(Duration::from_millis(800));
}

fn xdg_db_path(fixture: &Fixture) -> PathBuf {
    fixture
        .xdg
        .join("samplebrowser-index")
        .join(format!("{}.sqlite", sqlite::root_key(&fixture.root)))
}

#[test]
fn root_local_is_selected_with_locks_outside_the_root() {
    let f = fixture();
    let selected = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    assert_eq!(selected.warning, None);
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    selected.store.publish(&snapshot(3)).unwrap();
    assert_eq!(selected.store.generation(), 3);

    // Marker and database inside the root; exactly the root lock file outside it.
    assert!(f.root.join(".samplebrowser/marker").is_file());
    assert!(f.root.join(".samplebrowser/index.sqlite").is_file());
    let lock_names: Vec<String> = fs::read_dir(&f.locks)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(lock_names.len(), 1, "{lock_names:?}");
    assert!(lock_names[0].ends_with(".root.lock"), "{lock_names:?}");
    let root_entries: Vec<String> = fs::read_dir(&f.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(root_entries, vec![".samplebrowser".to_string()]);
}

#[test]
fn second_instance_shares_the_root_local_store() {
    let f = fixture();
    let _guard = lock_hold_guard();
    let first = open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    assert_eq!(first.store.persistence(), IndexPersistence::RootLocal);
    first.store.publish(&snapshot(3)).unwrap();

    // The first instance holds the lock during its idle window, so the second startup probe
    // is contended and health reports Locked until the first operation re-verifies.
    let second = open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    assert_eq!(second.store.persistence(), IndexPersistence::Locked);

    // The first operation waits out the first instance's idle session, then verifies and
    // shares the same root-local store instead of falling back to a divergent database.
    second.store.publish(&snapshot(4)).unwrap();
    assert_eq!(second.store.persistence(), IndexPersistence::RootLocal);
    assert_eq!(first.store.generation(), 4);
    assert_eq!(first.store.load().unwrap().active.unwrap().generation, 4);
    assert!(
        !xdg_db_path(&f).exists(),
        "no divergent XDG store is created"
    );
}

#[test]
fn different_roots_do_not_contend() {
    let f = fixture();
    let other_root = TempDir::new().unwrap();
    let first = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    let second = open_stores(other_root.path(), Some(&f.xdg), Some(&f.locks));
    assert_eq!(first.store.persistence(), IndexPersistence::RootLocal);
    assert_eq!(second.store.persistence(), IndexPersistence::RootLocal);
    assert_eq!(second.warning, None);
}

#[test]
fn root_local_failure_falls_back_to_xdg_or_memory() {
    let f = fixture();
    // .samplebrowser as a plain file: unknown path, never overwritten.
    fs::write(f.root.join(".samplebrowser"), b"user data").unwrap();

    // Held across the drop-then-relock below: a crash-helper child forked in between would
    // inherit the lock fds and keep the flocks alive until its exec (see lock_hold_guard).
    let _guard = lock_hold_guard();
    let selected = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    let warning = selected.warning.as_deref().expect("fallback warning");
    assert!(warning.contains("not a directory"), "{warning}");
    assert_eq!(
        fs::read(f.root.join(".samplebrowser")).unwrap(),
        b"user data"
    );
    selected.store.publish(&snapshot(2)).unwrap();
    assert_eq!(selected.store.generation(), 2);
    drop(selected);

    // Without an XDG directory the outcome is memory with Unavailable health.
    let selected = open_stores(&f.root, None, Some(&f.locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::Unavailable);
    assert!(selected.warning.is_some());
    selected.store.publish(&snapshot(1)).unwrap();
    assert_eq!(selected.store.load().unwrap().active.unwrap().generation, 1);
}

#[test]
fn xdg_fallback_is_shared_between_instances() {
    let f = fixture();
    fs::write(f.root.join(".samplebrowser"), b"user data").unwrap();
    let _guard = lock_hold_guard();
    let first = open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    assert_eq!(first.store.persistence(), IndexPersistence::XdgFallback);
    first.store.publish(&snapshot(2)).unwrap();

    // The XDG lock is held during the first instance's idle window, so the second startup
    // probe is contended there too and health reports Locked until re-verification.
    let second = open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    assert_eq!(second.store.persistence(), IndexPersistence::Locked);

    // The first operation waits out the idle session, re-verifies the XDG tier, and shares it.
    second.store.publish(&snapshot(5)).unwrap();
    assert_eq!(second.store.persistence(), IndexPersistence::XdgFallback);
    assert_eq!(first.store.load().unwrap().active.unwrap().generation, 5);

    // Both tiers' lock files exist on disk but are held only while a session is live.
    let lock_names: Vec<String> = fs::read_dir(&f.locks)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(lock_names.len(), 2, "{lock_names:?}");
}

#[test]
fn xdg_contention_is_locked_even_when_the_root_lock_is_acquired() {
    use fs2::FileExt;
    use std::fs::OpenOptions;

    let f = fixture();
    fs::write(f.root.join(".samplebrowser"), b"user data").unwrap();
    let key = sqlite::root_key(&f.root);
    let lock_path = f.locks.join(format!("sb-index-{key}.xdg.lock"));
    fs::create_dir_all(&f.locks).unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .unwrap();
    lock.try_lock_exclusive().unwrap();

    let selected = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::Locked);
    assert!(
        selected
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("XDG index lock"))
    );
    assert!(!xdg_db_path(&f).exists());
}

#[cfg(unix)]
#[test]
fn creation_failure_falls_back() {
    use std::os::unix::fs::PermissionsExt;

    let f = fixture();
    let mut permissions = fs::metadata(&f.root).unwrap().permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&f.root, permissions).unwrap();
    // Skip when running as root: permission bits do not stop root.
    if fs::write(f.root.join("probe"), b"x").is_ok() {
        let mut permissions = fs::metadata(&f.root).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&f.root, permissions).unwrap();
        let _ = fs::remove_file(f.root.join("probe"));
        return;
    }

    let selected = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    assert!(selected.warning.is_some());

    let mut permissions = fs::metadata(&f.root).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&f.root, permissions).unwrap();
}

#[test]
fn missing_directories_are_created() {
    let base = TempDir::new().unwrap();
    let root = base.path().join("media/root");
    fs::create_dir_all(&root).unwrap();
    let xdg = base.path().join("xdg/nested");
    let locks = base.path().join("locks/nested");

    let selected = open_stores(&root, Some(&xdg), Some(&locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    assert!(locks.is_dir());
    assert!(root.join(".samplebrowser").is_dir());
    drop(selected);

    // A root that does not exist at all cannot host a root-local store; XDG still works.
    let gone = base.path().join("no/such/root");
    let selected = open_stores(&gone, Some(&xdg), Some(&locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    assert!(selected.warning.is_some());
}

#[test]
fn corrupt_root_local_is_quarantined_with_a_notice() {
    let f = fixture();
    // Held across the drop-then-relock below: a crash-helper child forked in between would
    // inherit the lock fds and keep the flocks alive until its exec (see lock_hold_guard).
    let _guard = lock_hold_guard();
    let first = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    first.store.publish(&snapshot(3)).unwrap();
    drop(first);
    fs::write(f.root.join(".samplebrowser/index.sqlite"), b"garbage").unwrap();

    let selected = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    let warning = selected.warning.expect("quarantine notice");
    assert!(warning.contains("quarantined"), "{warning}");
    assert_eq!(selected.store.load().unwrap(), StoredIndex::default());
}

/// Helper process holding SQLite's write lock like an external tool would. Releases after a
/// short hold so the test can verify the store recovers once the lock is gone.
#[test]
fn external_write_lock_helper() {
    let Some(db) = std::env::var_os("SB_INDEX_LOCK_HELPER") else {
        return;
    };
    let conn = Connection::open(PathBuf::from(db)).unwrap();
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT OR REPLACE INTO meta (key, value) VALUES ('blocker', x'00');",
    )
    .unwrap();
    println!("SB_INDEX_LOCK_HELD");
    std::io::Write::flush(&mut std::io::stdout()).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    conn.execute_batch("ROLLBACK;").unwrap();
}

#[test]
fn external_write_lock_causes_contention_error_not_bypass() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let f = fixture();
    let _guard = lock_hold_guard();
    let selected =
        open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    selected.store.publish(&snapshot(1)).unwrap();

    // An external process that does not take the interprocess lock holds SQLite's write
    // lock. Recovery state is delegated to SQLite (ADR-0050), so this must not bypass the
    // store. The operation fails fast with a contention error: save_checkpoint reads meta
    // before writing in one deferred transaction, and SQLite's shared-to-reserved upgrade
    // against another process's write lock returns SQLITE_BUSY immediately (deadlock
    // avoidance, without the busy handler) — pre-existing behavior, pinned here.
    let db = f.root.join(".samplebrowser/index.sqlite");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("selection::tests::external_write_lock_helper")
        .arg("--exact")
        .arg("--nocapture")
        .env("SB_INDEX_LOCK_HELPER", &db)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            lines.read_line(&mut line).unwrap() > 0,
            "lock helper exited"
        );
        if line.starts_with("SB_INDEX_LOCK_HELD") {
            break;
        }
    }

    let value = checkpoint(7, ScanCoverage::Building);
    let result = selected.store.save_checkpoint(&value);
    assert!(
        matches!(result, Err(IndexStoreError::Sqlite(_))),
        "an external write lock surfaces as a contention error, not a bypass: {result:?}"
    );
    assert!(child.wait().unwrap().success());

    // Contention is reported, the primary stays enabled, and once the lock is gone the
    // next operation succeeds on the same store.
    assert_eq!(selected.store.persistence(), IndexPersistence::Locked);
    selected.store.save_checkpoint(&value).unwrap();
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    assert_eq!(selected.store.load().unwrap().checkpoint, Some(value));
}

#[test]
fn invalid_dto_does_not_disable_the_primary() {
    let f = fixture();
    let store = sqlite::open_root_local(&f.root).unwrap().store;
    let wrapper = FallbackStore::new(Arc::new(store), Arc::new(VolatileIndexStore::new()));

    assert!(matches!(
        wrapper.save_checkpoint(&checkpoint(3, ScanCoverage::Complete)),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(wrapper.persistence(), IndexPersistence::RootLocal);

    // The primary still serves writes and reads afterwards.
    wrapper
        .save_checkpoint(&checkpoint(4, ScanCoverage::Building))
        .unwrap();
    assert_eq!(wrapper.persistence(), IndexPersistence::RootLocal);
    assert_eq!(wrapper.load().unwrap().checkpoint.unwrap().generation, 4);
}

#[derive(Copy, Clone)]
enum StubFailure {
    Busy,
    Corrupt,
    Io,
}

impl StubFailure {
    fn error(self) -> IndexStoreError {
        match self {
            StubFailure::Busy => {
                IndexStoreError::Sqlite("DatabaseBusy: database is locked".to_string())
            }
            StubFailure::Corrupt => IndexStoreError::Corrupt("bad dto".to_string()),
            StubFailure::Io => IndexStoreError::Io(std::io::Error::other("disk gone")),
        }
    }
}

#[derive(Default)]
struct StubCalls {
    loads: usize,
    saves: usize,
    publishes: usize,
    clears: usize,
}

#[derive(Default)]
struct StubState {
    active: Option<LibrarySnapshot>,
    checkpoint: Option<ScanCheckpoint>,
    generation: u64,
}

struct StubStore {
    health: IndexPersistence,
    failure: Mutex<Option<StubFailure>>,
    calls: Mutex<StubCalls>,
    state: Mutex<StubState>,
}

impl StubStore {
    fn new(health: IndexPersistence, failure: Option<StubFailure>) -> Self {
        Self {
            health,
            failure: Mutex::new(failure),
            calls: Mutex::new(StubCalls::default()),
            state: Mutex::new(StubState::default()),
        }
    }

    fn set_failure(&self, failure: Option<StubFailure>) {
        *self.failure.lock().unwrap() = failure;
    }

    fn calls(&self) -> StubCalls {
        let calls = self.calls.lock().unwrap();
        StubCalls {
            loads: calls.loads,
            saves: calls.saves,
            publishes: calls.publishes,
            clears: calls.clears,
        }
    }

    fn failed(&self) -> Option<IndexStoreError> {
        (*self.failure.lock().unwrap()).map(StubFailure::error)
    }
}

impl FacetStore for StubStore {
    fn get(&self, _file: &FacetFile, _key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        Ok(None)
    }

    fn put(&self, _file: &FacetFile, _key: FacetKey, _facet: Facet) -> Result<(), IndexStoreError> {
        Ok(())
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        self.calls.lock().unwrap().clears += 1;
        match self.failed() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn retain(&self, _present: &HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        Ok(())
    }
}

impl IndexSnapshotStore for StubStore {
    fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    fn resume_generation(&self) -> Option<u64> {
        self.state
            .lock()
            .unwrap()
            .checkpoint
            .as_ref()
            .filter(|checkpoint| checkpoint.coverage == ScanCoverage::Building)
            .map(|checkpoint| checkpoint.generation)
    }

    fn persistence(&self) -> IndexPersistence {
        self.health
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        self.calls.lock().unwrap().loads += 1;
        if let Some(error) = self.failed() {
            return Err(error);
        }
        let state = self.state.lock().unwrap();
        Ok(StoredIndex {
            active: state.active.clone(),
            checkpoint: state.checkpoint.clone(),
        })
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        self.calls.lock().unwrap().saves += 1;
        if let Some(error) = self.failed() {
            return Err(error);
        }
        let mut state = self.state.lock().unwrap();
        state.generation = state.generation.max(value.generation);
        state.checkpoint = Some(value.clone());
        Ok(())
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        self.calls.lock().unwrap().publishes += 1;
        if let Some(error) = self.failed() {
            return Err(error);
        }
        let mut state = self.state.lock().unwrap();
        state.generation = state.generation.max(value.generation);
        state.active = Some(value.clone());
        state.checkpoint = None;
        Ok(())
    }
}

#[test]
fn load_failure_disables_the_primary_and_serves_the_fallback() {
    let primary = Arc::new(StubStore::new(
        IndexPersistence::RootLocal,
        Some(StubFailure::Io),
    ));
    let fallback = Arc::new(VolatileIndexStore::new());
    fallback.publish(&snapshot(5)).unwrap();
    let wrapper = FallbackStore::new(primary.clone(), fallback);

    assert_eq!(wrapper.load().unwrap().active.unwrap().generation, 5);
    assert_eq!(wrapper.persistence(), IndexPersistence::Unavailable);
    assert_eq!(primary.calls().loads, 1);

    // Disabled: further loads never touch the primary again.
    wrapper.load().unwrap();
    assert_eq!(primary.calls().loads, 1);
}

#[test]
fn contention_propagates_without_disabling_the_primary() {
    let primary = Arc::new(StubStore::new(
        IndexPersistence::RootLocal,
        Some(StubFailure::Busy),
    ));
    let wrapper = FallbackStore::new(primary.clone(), Arc::new(VolatileIndexStore::new()));

    // Contention is transient between sessions: it propagates instead of failing over, so
    // the primary stays enabled and reads and writes never split between the two stores.
    let value = checkpoint(6, ScanCoverage::Building);
    assert!(matches!(
        wrapper.save_checkpoint(&value),
        Err(IndexStoreError::Sqlite(_))
    ));
    assert_eq!(primary.calls().saves, 1);
    assert!(!wrapper.is_disabled());

    // The primary is retried on the next operation.
    primary.set_failure(None);
    wrapper.save_checkpoint(&value).unwrap();
    assert_eq!(primary.calls().saves, 2);
    assert_eq!(wrapper.load().unwrap().checkpoint, Some(value));
}

#[test]
fn facet_clear_never_hides_an_uncleared_primary_behind_the_fallback() {
    let primary = Arc::new(StubStore::new(IndexPersistence::RootLocal, None));
    let fallback = Arc::new(StubStore::new(IndexPersistence::Unavailable, None));
    let wrapper = FallbackStore::new(primary.clone(), fallback.clone());

    wrapper.clear().unwrap();
    assert_eq!((primary.calls().clears, fallback.calls().clears), (1, 1));

    // A contended primary clear propagates: the reindex barrier is not hidden behind the
    // fallback, and the primary stays enabled for the next attempt.
    primary.set_failure(Some(StubFailure::Busy));
    assert!(wrapper.clear().is_err());
    assert_eq!((primary.calls().clears, fallback.calls().clears), (2, 2));
    assert!(!wrapper.is_disabled());

    primary.set_failure(None);
    wrapper.clear().unwrap();
    assert_eq!((primary.calls().clears, fallback.calls().clears), (3, 3));
}

#[test]
fn generation_floor_survives_failover() {
    let primary = Arc::new(StubStore::new(IndexPersistence::RootLocal, None));
    primary.publish(&snapshot(5)).unwrap();
    let wrapper = FallbackStore::new(primary.clone(), Arc::new(VolatileIndexStore::new()));
    assert_eq!(wrapper.generation(), 5);

    // The primary starts failing; the reported generation must not drop.
    primary.set_failure(Some(StubFailure::Io));
    assert_eq!(wrapper.generation(), 5);
    let _ = wrapper.load();
    assert_eq!(wrapper.persistence(), IndexPersistence::Unavailable);
    assert_eq!(wrapper.generation(), 5);
}

#[test]
fn invalid_dto_does_not_disable_the_real_sqlite_primary() {
    let f = fixture();
    let selected = open_stores(&f.root, Some(&f.xdg), Some(&f.locks));
    let mut duplicate = snapshot(1);
    duplicate.nodes.push(duplicate.nodes[0].clone());
    assert!(matches!(
        selected.store.publish(&duplicate),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);

    selected.store.publish(&snapshot(2)).unwrap();
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    let conn = Connection::open(f.root.join(".samplebrowser/index.sqlite")).unwrap();
    let active_generation: Vec<u8> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'active_generation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        active_generation,
        2u64.to_be_bytes(),
        "the next valid write reached SQLite, not the fallback"
    );
}

#[test]
fn invalid_input_does_not_disable_the_primary() {
    let primary = Arc::new(StubStore::new(
        IndexPersistence::RootLocal,
        Some(StubFailure::Corrupt),
    ));
    let wrapper = FallbackStore::new(primary.clone(), Arc::new(VolatileIndexStore::new()));

    assert!(matches!(
        wrapper.save_checkpoint(&checkpoint(2, ScanCoverage::Building)),
        Err(IndexStoreError::Corrupt(_))
    ));
    assert_eq!(wrapper.persistence(), IndexPersistence::RootLocal);
    // The primary is still used for the next write.
    let _ = wrapper.save_checkpoint(&checkpoint(3, ScanCoverage::Building));
    assert_eq!(primary.calls().saves, 2);
}

#[test]
fn metadata_corruption_between_sessions_is_quarantined_and_rebuilt() {
    let f = fixture();
    let selected =
        open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    selected.store.publish(&snapshot(5)).unwrap();
    // Let the session idle out so the next operation re-opens and re-validates the metadata.
    wait_for_idle_release();

    // Corrupt the generation metadata behind the store's back. Every operation re-opens and
    // re-validates, so the next write session quarantines and rebuilds the app-owned store
    // instead of failing over on a connection that was opened before the corruption.
    let conn = Connection::open(f.root.join(".samplebrowser/index.sqlite")).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('generation', ?1)",
        [b"bad".as_slice()],
    )
    .unwrap();
    drop(conn);

    selected.store.publish(&snapshot(6)).unwrap();
    assert_eq!(selected.store.persistence(), IndexPersistence::RootLocal);
    assert_eq!(selected.store.load().unwrap().active.unwrap().generation, 6);

    // The corrupt file was quarantined aside, not overwritten in place.
    let quarantined = fs::read_dir(f.root.join(".samplebrowser"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"));
    assert!(quarantined, "the corrupt database is quarantined aside");
}

#[test]
fn contended_startup_switches_to_the_xdg_tier_on_the_first_operation() {
    use fs2::FileExt;
    use std::fs::OpenOptions;

    let f = fixture();
    let key = sqlite::root_key(&f.root);
    let lock_path = f.locks.join(format!("sb-index-{key}.root.lock"));
    fs::create_dir_all(&f.locks).unwrap();
    let blocker = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    blocker.try_lock_exclusive().unwrap();

    // The startup probe is contended: the selection stays root-local but unverified, and
    // health reports the contention ahead of any store that could still be opened.
    let selected = open_stores_with_timeouts(
        &f.root,
        Some(&f.xdg),
        Some(&f.locks),
        SessionTimeouts {
            contention: Duration::from_millis(500),
            verify: Duration::from_millis(300),
            idle: Duration::from_millis(200),
        },
    );
    assert_eq!(selected.store.persistence(), IndexPersistence::Locked);
    assert!(
        selected
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("root-local index lock"))
    );

    // The first operation waits out the verification bound, then switches to the XDG tier
    // instead of stalling behind the lock holder, and succeeds there.
    selected.store.publish(&snapshot(2)).unwrap();
    assert_eq!(selected.store.persistence(), IndexPersistence::XdgFallback);
    assert!(xdg_db_path(&f).is_file());
    assert!(
        !f.root.join(".samplebrowser/index.sqlite").exists(),
        "the contended root-local store is never opened underneath the lock holder"
    );
}

#[test]
fn lock_held_while_session_idle_then_released() {
    use fs2::FileExt;
    use std::fs::OpenOptions;

    let f = fixture();
    let selected =
        open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    selected.store.publish(&snapshot(3)).unwrap();

    let key = sqlite::root_key(&f.root);
    let lock_path = f.locks.join(format!("sb-index-{key}.root.lock"));
    let probe = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap()
    };

    // Within the idle window the live session still holds the lock.
    let held = probe();
    assert!(
        held.try_lock_exclusive().is_err(),
        "the idle session still holds the lock"
    );
    drop(held);

    // After the idle timeout plus a reaper tick, the lock is released.
    wait_for_idle_release();
    let released = probe();
    released
        .try_lock_exclusive()
        .expect("the idle session released the lock");
    drop(released);

    assert_eq!(selected.store.generation(), 3);
}

#[test]
fn clean_sessions_leave_no_recovery_state() {
    let f = fixture();
    let selected =
        open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    selected.store.publish(&snapshot(3)).unwrap();
    let _ = selected.store.load().unwrap();
    selected.store.generation();

    // While a session is open the WAL sidecars exist; once it idles out, the close
    // checkpoints and removes them.
    wait_for_idle_release();
    let db = f.root.join(".samplebrowser/index.sqlite");
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = db.as_os_str().to_os_string();
        sidecar.push(suffix);
        assert!(
            !PathBuf::from(sidecar).exists(),
            "a clean session close leaves no {suffix} behind"
        );
    }
}

#[test]
fn reopen_revalidates_the_schema_version() {
    let f = fixture();
    let selected =
        open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    selected.store.publish(&snapshot(3)).unwrap();
    // Let the session idle out so the next operation re-opens and re-validates the version.
    wait_for_idle_release();

    // A newer client migrates the store between our operations.
    let db = f.root.join(".samplebrowser/index.sqlite");
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', ?1)",
        [99u64.to_be_bytes().as_slice()],
    )
    .unwrap();
    drop(conn);

    // The next operation re-probes on its fresh session, bypasses the newer store and fails
    // over instead of writing it with an older client.
    selected.store.publish(&snapshot(4)).unwrap();
    assert_eq!(selected.store.persistence(), IndexPersistence::Unavailable);

    // The newer store is left untouched.
    let conn = Connection::open(&db).unwrap();
    let version: Vec<u8> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, 99u64.to_be_bytes());
    let active: Vec<u8> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'active_generation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(active, 3u64.to_be_bytes());
}

#[test]
fn generation_floor_refreshes_across_sessions() {
    let f = fixture();
    let first = open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    let second = open_stores_with_timeouts(&f.root, Some(&f.xdg), Some(&f.locks), fast_timeouts());
    first.store.publish(&snapshot(3)).unwrap();

    // The second instance probed before the publish; its next operation re-opens and
    // refreshes the floor from the store.
    assert_eq!(second.store.generation(), 3);

    // A stale write cannot replace the newer state; the database-side check no-ops it.
    first.store.publish(&snapshot(2)).unwrap();
    assert_eq!(second.store.load().unwrap().active.unwrap().generation, 3);
}

//! Store selection for one canonical root (ADR-0028/0031): root-local SQLite primary, XDG
//! fallback, volatile last resort, guarded by advisory locks outside the media root.
//!
//! Sessions are on demand: every store operation acquires the exclusive interprocess lock,
//! classifies recovery state, opens a fully re-validated session (read-only connection for
//! reads, read-write for writes), runs the operation, and closes everything again. Nothing
//! is held between operations, so multiple instances take turns using the same index at
//! operation granularity instead of one instance holding it for its lifetime.
//!
//! Health priority: lock contention is reported as [`IndexPersistence::Locked`] ahead of any
//! store that could still be opened; without contention the active store reports
//! [`IndexPersistence::RootLocal`], [`IndexPersistence::XdgFallback`] or
//! [`IndexPersistence::Unavailable`]. [`IndexPersistence::Volatile`] is only reported by an
//! explicitly constructed [`VolatileIndexStore`], never by this selection.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use fs2::FileExt;
use sb_core::{
    Facet, FacetFile, FacetKey, FacetStore, IndexPersistence, IndexSnapshotStore, IndexStoreError,
    LibrarySnapshot, ScanCheckpoint, StoredIndex,
};

use crate::sqlite::{self, OpenError, OpenedStore, SqliteIndexStore};
use crate::volatile::VolatileIndexStore;

/// How long an operation waits for the interprocess lock before reporting contention.
///
/// A session holds the lock only for one operation; the bound must exceed the longest
/// operation (a whole-snapshot publish) with margin so a second instance waits out a busy
/// first instance instead of degrading. Measured against a large publish during development.
const CONTENTION_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the first operation waits when startup could not verify the selection because
/// the lock was contended. Short enough to not stall startup behind another instance,
/// long enough to slip between its operations.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(2);

/// Backoff between lock acquisition retries.
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(5);

/// The store selected for one canonical root, plus a human-readable reason whenever the
/// root-local primary could not be used.
pub struct SelectedStore {
    pub store: Arc<dyn IndexSnapshotStore>,
    pub warning: Option<String>,
}

/// Which persistent store the session layer uses. Volatile is never a session selection;
/// it is the fallback wrapper's job.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Selection {
    RootLocal,
    Xdg,
}

impl Selection {
    fn health(self) -> IndexPersistence {
        match self {
            Selection::RootLocal => IndexPersistence::RootLocal,
            Selection::Xdg => IndexPersistence::XdgFallback,
        }
    }
}

/// Selects the index store for `canonical_root`.
///
/// Two advisory `flock` files derived from the SHA-256 of the raw root bytes live in
/// `lock_dir` (the system temp directory when `None`), never inside the media root: one for
/// the root-local store, one for the XDG store. The startup probe tries each lock once,
/// without waiting: an acquired lock is opened read-write (full validation, migration and
/// quarantine included) and closed again, producing the startup warning; a contended lock
/// leaves the selection unverified so the first operation re-verifies it with a bounded
/// wait. Every later operation opens its own session, so the locks are held only while an
/// operation runs. Missing directories are created; every failure is non-fatal and degrades
/// to the next store with a warning.
pub fn open_stores(
    canonical_root: &Path,
    xdg_dir: Option<&Path>,
    lock_dir: Option<&Path>,
) -> SelectedStore {
    open_stores_with_contention_timeout(canonical_root, xdg_dir, lock_dir, CONTENTION_TIMEOUT)
}

/// [`open_stores`] with an explicit contention timeout, for tests that hold locks.
#[doc(hidden)]
pub fn open_stores_with_contention_timeout(
    canonical_root: &Path,
    xdg_dir: Option<&Path>,
    lock_dir: Option<&Path>,
    contention_timeout: Duration,
) -> SelectedStore {
    let mut warnings: Vec<String> = Vec::new();
    let key = sqlite::root_key(canonical_root);
    let lock_dir = lock_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    if let Err(error) = fs::create_dir_all(&lock_dir) {
        warnings.push(format!(
            "cannot create the lock directory {}: {error}",
            lock_dir.display()
        ));
        return memory_store(IndexPersistence::Unavailable, warnings);
    }
    let root_lock_path = lock_dir.join(format!("sb-index-{key}.root.lock"));
    let xdg_lock_path = lock_dir.join(format!("sb-index-{key}.xdg.lock"));

    let mut contended = false;
    let mut session: Option<SessionStore> = None;

    // Root-local probe: one try, no waiting.
    match try_lock(&root_lock_path) {
        Ok(Lock::Acquired(file)) => {
            match probe_store(Selection::RootLocal, canonical_root, xdg_dir, &key) {
                Ok(OpenedStore { store, notice }) => {
                    let floors = (store.generation(), store.facet_generation());
                    if let Some(notice) = notice {
                        warnings.push(notice);
                    }
                    drop(store);
                    session = Some(SessionStore::new(
                        Selection::RootLocal,
                        canonical_root,
                        xdg_dir,
                        &key,
                        &lock_dir,
                        contention_timeout,
                        true,
                        floors,
                        false,
                    ));
                }
                Err(error) => warnings.push(error.warning()),
            }
            drop(file);
        }
        Ok(Lock::Contended) => {
            contended = true;
            warnings.push("another process holds the root-local index lock".to_string());
            // Unverified: the first operation re-probes with a bounded wait and falls back
            // to the XDG tier if the root-local store stays contended or fails to open.
            session = Some(SessionStore::new(
                Selection::RootLocal,
                canonical_root,
                xdg_dir,
                &key,
                &lock_dir,
                contention_timeout,
                false,
                (0, 0),
                true,
            ));
        }
        Err(error) => {
            warnings.push(format!("cannot lock {}: {error}", root_lock_path.display()));
            return memory_store(IndexPersistence::Unavailable, warnings);
        }
    }

    // XDG probe, only when the root-local store could not be opened at all.
    if session.is_none() {
        match xdg_dir {
            Some(xdg_dir) => match try_lock(&xdg_lock_path) {
                Ok(Lock::Acquired(file)) => {
                    match probe_store(Selection::Xdg, canonical_root, Some(xdg_dir), &key) {
                        Ok(OpenedStore { store, notice }) => {
                            let floors = (store.generation(), store.facet_generation());
                            if let Some(notice) = notice {
                                warnings.push(notice);
                            }
                            drop(store);
                            session = Some(SessionStore::new(
                                Selection::Xdg,
                                canonical_root,
                                Some(xdg_dir),
                                &key,
                                &lock_dir,
                                contention_timeout,
                                true,
                                floors,
                                false,
                            ));
                        }
                        Err(error) => warnings.push(error.warning()),
                    }
                    drop(file);
                }
                Ok(Lock::Contended) => {
                    contended = true;
                    warnings.push("another process holds the XDG index lock".to_string());
                }
                Err(error) => {
                    warnings.push(format!("cannot lock {}: {error}", xdg_lock_path.display()))
                }
            },
            None => warnings.push("no XDG directory configured for the index fallback".to_string()),
        }
    }

    let inner: Arc<dyn IndexSnapshotStore> = match session {
        Some(session) => Arc::new(FallbackStore::new(
            Arc::new(session),
            Arc::new(VolatileIndexStore::new()),
        )),
        None => Arc::new(FixedHealthStore::new(
            Arc::new(VolatileIndexStore::new()),
            if contended {
                IndexPersistence::Locked
            } else {
                IndexPersistence::Unavailable
            },
        )),
    };

    if !warnings.is_empty() {
        log::warn!("sb-index: {}", warnings.join("; "));
    }
    let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
    SelectedStore {
        store: inner,
        warning,
    }
}

/// One startup probe on an acquired lock: classify recovery state, then open read-write
/// with full validation. The caller drops the returned store, closing the session.
fn probe_store(
    selection: Selection,
    root: &Path,
    xdg_dir: Option<&Path>,
    key: &str,
) -> Result<OpenedStore, OpenError> {
    let db_path = match selection {
        Selection::RootLocal => sqlite::root_local_db_path(root),
        Selection::Xdg => sqlite::xdg_db_path(xdg_dir.expect("XDG probe has a directory"), key),
    };
    if let Some(suffix) = sqlite::recovery_sidecar_present(&db_path)? {
        let mut sidecar = db_path.as_os_str().to_os_string();
        sidecar.push(suffix);
        return Err(OpenError::Failed(format!(
            "cannot safely use {} while {} exists; leaving recovery state untouched",
            db_path.display(),
            PathBuf::from(sidecar).display()
        )));
    }
    match selection {
        Selection::RootLocal => sqlite::open_root_local(root),
        Selection::Xdg => sqlite::open_xdg(xdg_dir.expect("XDG probe has a directory"), root, key),
    }
}

fn memory_store(health: IndexPersistence, warnings: Vec<String>) -> SelectedStore {
    if !warnings.is_empty() {
        log::warn!("sb-index: {}", warnings.join("; "));
    }
    SelectedStore {
        store: Arc::new(FixedHealthStore::new(
            Arc::new(VolatileIndexStore::new()),
            health,
        )),
        warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
    }
}

enum Lock {
    Acquired(File),
    Contended,
}

/// Takes the advisory exclusive lock on `path`, creating the file when missing.
fn try_lock(path: &Path) -> std::io::Result<Lock> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Lock::Acquired(file)),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(Lock::Contended),
        Err(error) => Err(error),
    }
}

enum AcquireError {
    Contended,
    Io(std::io::Error),
}

/// Takes the exclusive lock, retrying with backoff until `timeout` elapses.
fn acquire_lock(path: &Path, timeout: Duration) -> Result<File, AcquireError> {
    let deadline = Instant::now() + timeout;
    loop {
        match try_lock(path) {
            Ok(Lock::Acquired(file)) => return Ok(file),
            Ok(Lock::Contended) => {
                if Instant::now() >= deadline {
                    return Err(AcquireError::Contended);
                }
                thread::sleep(LOCK_RETRY_INTERVAL);
            }
            Err(error) => return Err(AcquireError::Io(error)),
        }
    }
}

/// Test-only mutex serializing tests that hold advisory locks against tests that spawn child
/// processes.
///
/// `try_lock` keeps each flock alive via a live `File`, and a flock belongs to the open file
/// description: a child forked while a lock file is open inherits the descriptor and keeps the
/// lock until its exec (CLOEXEC), even after the parent thread closed its own copy. A test
/// that drops a [`SelectedStore`] and immediately re-acquires the same lock path then sees
/// spurious contention. Reproduced under strace: the crash-helper spawn's
/// clone3(CLONE_VM|CLONE_VFORK) inherited the victim's lock fd, the victim's re-flock failed
/// with EAGAIN, and the child's exec released the lock 42us later. No parent-side call can
/// prevent descriptor inheritance at fork time, and the lock primitive cannot change (these
/// tests rely on intra-process contention between separate open descriptions), so spawning
/// tests must never overlap lock-holding tests. Tests that drop a SelectedStore and re-open
/// the same root hold this mutex across both `open_stores` calls; the crash-helper spawn in
/// sqlite/tests.rs holds it from before `spawn` until the child's post-exec ready line.
#[cfg(test)]
pub(crate) fn lock_hold_guard() -> MutexGuard<'static, ()> {
    static M: Mutex<()> = Mutex::new(());
    M.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct SessionState {
    selection: Selection,
    lock_path: PathBuf,
    db_path: PathBuf,
    /// Whether a session has been opened successfully at least once. Unverified selections
    /// come from a contended startup probe; their first operation re-verifies with a bounded
    /// wait and may still switch to the XDG tier.
    verified: bool,
    health: IndexPersistence,
    /// The last lock acquisition timed out (startup probe or operation).
    contended: bool,
    floor_generation: u64,
    facet_generation: u64,
}

/// The outcome of probing the XDG tier while switching an unverified selection.
struct XdgSwitch {
    db_path: PathBuf,
    floors: (u64, u64),
    notice: Option<String>,
}

/// The session-managed primary store: every operation opens its own session.
///
/// The state mutex is the in-process gate: it is held across the whole operation, including
/// the lock wait, so two threads of this process never hold sessions at the same time (their
/// flocks would contend with each other). Cross-process, the exclusive flock serializes
/// operations; between operations nothing is held.
pub(crate) struct SessionStore {
    root: PathBuf,
    xdg_dir: Option<PathBuf>,
    key: String,
    xdg_lock_path: PathBuf,
    contention_timeout: Duration,
    state: Mutex<SessionState>,
}

impl SessionStore {
    #[allow(clippy::too_many_arguments)]
    fn new(
        selection: Selection,
        root: &Path,
        xdg_dir: Option<&Path>,
        key: &str,
        lock_dir: &Path,
        contention_timeout: Duration,
        verified: bool,
        floors: (u64, u64),
        contended: bool,
    ) -> Self {
        let xdg_lock_path = lock_dir.join(format!("sb-index-{key}.xdg.lock"));
        let (lock_path, db_path) = match selection {
            Selection::RootLocal => (
                lock_dir.join(format!("sb-index-{key}.root.lock")),
                sqlite::root_local_db_path(root),
            ),
            Selection::Xdg => (
                xdg_lock_path.clone(),
                sqlite::xdg_db_path(xdg_dir.expect("XDG selection has a directory"), key),
            ),
        };
        Self {
            root: root.to_path_buf(),
            xdg_dir: xdg_dir.map(Path::to_path_buf),
            key: key.to_string(),
            xdg_lock_path,
            contention_timeout,
            state: Mutex::new(SessionState {
                selection,
                lock_path: lock_path.to_path_buf(),
                db_path,
                verified,
                health: selection.health(),
                contended,
                floor_generation: floors.0,
                facet_generation: floors.1,
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, SessionState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn open_session(&self, state: &SessionState) -> Result<OpenedStore, OpenError> {
        match state.selection {
            Selection::RootLocal => sqlite::open_root_local(&self.root),
            Selection::Xdg => sqlite::open_xdg(
                self.xdg_dir
                    .as_deref()
                    .expect("XDG selection has a directory"),
                &self.root,
                &self.key,
            ),
        }
    }

    /// Switches an unverified root-local selection to the XDG tier after the first operation
    /// could not verify it. Probes with one try, like the startup probe.
    fn probe_xdg_switch(&self) -> Result<XdgSwitch, OpenError> {
        let xdg_dir = self.xdg_dir.as_deref().ok_or_else(|| {
            OpenError::Failed("no XDG directory configured for the index fallback".into())
        })?;
        let lock_path = self.xdg_lock_path.clone();
        let file = match try_lock(&lock_path) {
            Ok(Lock::Acquired(file)) => file,
            Ok(Lock::Contended) => {
                return Err(OpenError::Failed(
                    "another process holds the XDG index lock".to_string(),
                ));
            }
            Err(error) => {
                return Err(OpenError::Failed(format!(
                    "cannot lock {}: {error}",
                    lock_path.display()
                )));
            }
        };
        let result = probe_store(Selection::Xdg, &self.root, Some(xdg_dir), &self.key);
        drop(file);
        result.map(|OpenedStore { store, notice }| {
            let floors = (store.generation(), store.facet_generation());
            let db_path = sqlite::xdg_db_path(xdg_dir, &self.key);
            drop(store);
            XdgSwitch {
                db_path,
                floors,
                notice,
            }
        })
    }

    /// Runs `op` against a fresh session, updating health and the generation floors.
    ///
    /// Every session opens read-write through the full validation path: a read-only
    /// connection closing as the last connection cannot checkpoint the WAL and would leave
    /// recovery state behind, poisoning the crash-left classification for the next opener.
    /// The read-only probe inside the open still runs first, so newer or foreign databases
    /// gain no sidecars from inspection (ADR-0031). Read operations simply call only read
    /// methods on the session.
    ///
    /// The exclusive lock is held from before recovery-state classification until after the
    /// connection closes, so classification and open are atomic with respect to other
    /// processes: lock acquired plus sidecars present means crash-left recovery state and
    /// the store is bypassed, never auto-recovered (ADR-0031).
    fn with_session<T>(
        &self,
        op: impl FnOnce(&SqliteIndexStore) -> Result<T, IndexStoreError>,
    ) -> Result<T, IndexStoreError> {
        let mut state = self.lock_state();
        let timeout = if state.verified {
            self.contention_timeout
        } else {
            VERIFY_TIMEOUT
        };
        let lock = match acquire_lock(&state.lock_path, timeout) {
            Ok(lock) => lock,
            Err(AcquireError::Contended) => {
                if !state.verified && state.selection == Selection::RootLocal {
                    // Startup could not verify the root-local store; try the XDG tier once
                    // before reporting contention.
                    return self.with_xdg_switch(state, op);
                }
                state.contended = true;
                return Err(contention_error(&state.lock_path));
            }
            Err(AcquireError::Io(error)) => {
                state.health = IndexPersistence::Unavailable;
                return Err(IndexStoreError::Io(error));
            }
        };
        let result = self.run_session(&mut state, op);
        drop(lock);
        result
    }

    /// Retries an unverified operation on the XDG tier after the root-local lock stayed
    /// contended past the verification wait.
    fn with_xdg_switch<T>(
        &self,
        mut state: MutexGuard<'_, SessionState>,
        op: impl FnOnce(&SqliteIndexStore) -> Result<T, IndexStoreError>,
    ) -> Result<T, IndexStoreError> {
        match self.probe_xdg_switch() {
            Ok(switch) => {
                if let Some(notice) = switch.notice {
                    log::warn!("sb-index: {notice}");
                }
                state.selection = Selection::Xdg;
                state.lock_path = self.xdg_lock_path.clone();
                state.db_path = switch.db_path;
                state.verified = true;
                state.contended = false;
                state.health = Selection::Xdg.health();
                state.floor_generation = state.floor_generation.max(switch.floors.0);
                state.facet_generation = state.facet_generation.max(switch.floors.1);
                drop(state);
                self.with_session(op)
            }
            Err(error) => {
                state.contended = true;
                Err(IndexStoreError::Unavailable(error.warning()))
            }
        }
    }

    /// Classification, open, floor refresh, operation, and health bookkeeping for one
    /// acquired lock. The caller holds the lock file across this call and drops it after.
    fn run_session<T>(
        &self,
        state: &mut SessionState,
        op: impl FnOnce(&SqliteIndexStore) -> Result<T, IndexStoreError>,
    ) -> Result<T, IndexStoreError> {
        if let Some(suffix) = match sqlite::recovery_sidecar_present(&state.db_path) {
            Ok(present) => present,
            Err(error) => {
                state.health = IndexPersistence::Unavailable;
                return Err(IndexStoreError::Unavailable(error.warning()));
            }
        } {
            let mut sidecar = state.db_path.as_os_str().to_os_string();
            sidecar.push(suffix);
            state.health = IndexPersistence::Unavailable;
            return Err(IndexStoreError::Unavailable(format!(
                "cannot safely use {} while {} exists; leaving recovery state untouched",
                state.db_path.display(),
                PathBuf::from(sidecar).display()
            )));
        }
        let opened = match self.open_session(state) {
            Ok(opened) => opened,
            Err(error) => {
                state.health = IndexPersistence::Unavailable;
                return Err(IndexStoreError::Unavailable(error.warning()));
            }
        };
        let OpenedStore { store, notice } = opened;
        if let Some(notice) = notice {
            log::warn!("sb-index: {notice}");
        }
        // Another instance may have advanced the store while no session was open; never
        // lower the floors this process has already reported.
        state.floor_generation = state.floor_generation.max(store.generation());
        state.facet_generation = state.facet_generation.max(store.facet_generation());
        state.verified = true;
        let result = op(&store);
        match &result {
            Ok(_) => {
                state.contended = false;
                state.health = state.selection.health();
            }
            Err(error) if is_contention(error) => state.contended = true,
            Err(error) if is_store_failure(error) => state.health = IndexPersistence::Unavailable,
            Err(_) => {}
        }
        // Dropping the store closes the connection; as the last connection it checkpoints
        // the WAL and removes the sidecars, leaving no recovery state behind.
        drop(store);
        result
    }
}

fn contention_error(lock_path: &Path) -> IndexStoreError {
    IndexStoreError::Sqlite(format!(
        "DatabaseBusy: {} is held by another process",
        lock_path.display()
    ))
}

impl FacetStore for SessionStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        self.with_session(|store| store.get(file, key))
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        self.with_session(|store| store.put(file, key.clone(), facet.clone()))
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        self.with_session(|store| store.clear())
    }

    fn retain(&self, present: &HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        self.with_session(|store| store.retain(present))
    }
}

impl IndexSnapshotStore for SessionStore {
    fn generation(&self) -> u64 {
        // Refresh the floor when a session can be opened; serve the cached floor otherwise.
        // The floor only ever grows, so a stale read never reuses an old generation.
        let _ = self.with_session(|_| Ok(()));
        self.lock_state().floor_generation
    }

    fn resume_generation(&self) -> Option<u64> {
        self.with_session(|store| Ok(store.resume_generation()))
            .unwrap_or_default()
    }

    fn persistence(&self) -> IndexPersistence {
        let state = self.lock_state();
        if state.contended {
            IndexPersistence::Locked
        } else {
            state.health
        }
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        self.with_session(|store| store.load())
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        self.with_session(|store| store.save_checkpoint(value))
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        self.with_session(|store| store.publish(value))
    }
}

/// Delegates everything but reports a fixed health, for memory-only outcomes that must not
/// claim [`IndexPersistence::Volatile`].
struct FixedHealthStore {
    inner: Arc<dyn IndexSnapshotStore>,
    health: IndexPersistence,
}

impl FixedHealthStore {
    fn new(inner: Arc<dyn IndexSnapshotStore>, health: IndexPersistence) -> Self {
        Self { inner, health }
    }
}

impl FacetStore for FixedHealthStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        self.inner.get(file, key)
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        self.inner.put(file, key, facet)
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        self.inner.clear()
    }

    fn retain(&self, present: &HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        self.inner.retain(present)
    }
}

impl IndexSnapshotStore for FixedHealthStore {
    fn generation(&self) -> u64 {
        self.inner.generation()
    }

    fn resume_generation(&self) -> Option<u64> {
        self.inner.resume_generation()
    }

    fn persistence(&self) -> IndexPersistence {
        self.health
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        self.inner.load()
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        self.inner.save_checkpoint(value)
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        self.inner.publish(value)
    }
}

/// Retries operations on the fallback store after the primary fails, then disables the primary
/// dynamically. Generations never decrease across the failover; the health reports the degraded
/// state (`Unavailable`). Lock contention is transient between sessions: it propagates to the
/// caller instead of disabling the primary, so a brief cross-process overlap never costs
/// persistence for the rest of the session and never splits reads and writes between the
/// primary and the fallback.
struct FallbackStore {
    primary: Arc<dyn IndexSnapshotStore>,
    fallback: Arc<dyn IndexSnapshotStore>,
    state: Mutex<FallbackState>,
}

struct FallbackState {
    disabled: bool,
    floor_generation: u64,
    degraded_health: IndexPersistence,
}

impl FallbackStore {
    fn new(primary: Arc<dyn IndexSnapshotStore>, fallback: Arc<dyn IndexSnapshotStore>) -> Self {
        Self {
            primary,
            fallback,
            state: Mutex::new(FallbackState {
                disabled: false,
                floor_generation: 0,
                degraded_health: IndexPersistence::Unavailable,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FallbackState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_disabled(&self) -> bool {
        self.lock().disabled
    }

    fn failover(&self, operation: &str, error: &IndexStoreError) {
        let mut state = self.lock();
        if state.disabled {
            return;
        }
        state.disabled = true;
        state.degraded_health = IndexPersistence::Unavailable;
        log::warn!(
            "sb-index: primary store {operation} failed: {error}; disabling it and continuing on the fallback store"
        );
    }

    fn observe(&self, generation: u64) {
        let mut state = self.lock();
        state.floor_generation = state.floor_generation.max(generation);
    }

    fn should_failover(&self, error: &IndexStoreError) -> bool {
        !is_contention(error)
            && (is_store_failure(error)
                || self.primary.persistence() == IndexPersistence::Unavailable)
    }
}

/// Store failures (as opposed to invalid input) that justify failing over to the fallback.
fn is_store_failure(error: &IndexStoreError) -> bool {
    !matches!(
        error,
        IndexStoreError::Corrupt(_) | IndexStoreError::UnsupportedSchema(_)
    )
}

fn is_contention(error: &IndexStoreError) -> bool {
    match error {
        IndexStoreError::Sqlite(message) => {
            message.contains("DatabaseBusy")
                || message.contains("DatabaseLocked")
                || message.contains("database is locked")
                || message.contains("database is busy")
        }
        _ => false,
    }
}

impl FacetStore for FallbackStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        if !self.is_disabled() {
            match self.primary.get(file, key) {
                Ok(facet) => return Ok(facet),
                Err(error) if self.should_failover(&error) => self.failover("facet get", &error),
                Err(error) => return Err(error),
            }
        }
        self.fallback.get(file, key)
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        if !self.is_disabled() {
            match self.primary.put(file, key.clone(), facet.clone()) {
                Ok(()) => return Ok(()),
                Err(error) if self.should_failover(&error) => self.failover("facet put", &error),
                Err(error) => return Err(error),
            }
        }
        self.fallback.put(file, key, facet)
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        // Unlike a write, a clear is a destructive reindex barrier. Success on the fallback must
        // not hide an uncleared primary that a later process could reopen and reuse.
        let primary = if self.is_disabled() {
            Err(IndexStoreError::Unavailable(
                "cannot clear the disabled primary store".into(),
            ))
        } else {
            self.primary.clear()
        };
        let fallback = self.fallback.clear();
        match primary {
            Ok(()) => fallback,
            Err(error) => {
                if self.should_failover(&error) {
                    self.failover("facet clear", &error);
                }
                Err(error)
            }
        }
    }

    fn retain(&self, present: &HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        if !self.is_disabled() {
            match self.primary.retain(present) {
                Ok(()) => return Ok(()),
                Err(error) if self.should_failover(&error) => self.failover("facet retain", &error),
                Err(error) => return Err(error),
            }
        }
        self.fallback.retain(present)
    }
}

impl IndexSnapshotStore for FallbackStore {
    fn generation(&self) -> u64 {
        let mut state = self.lock();
        let generation = if state.disabled {
            self.fallback.generation()
        } else {
            self.primary.generation().max(self.fallback.generation())
        };
        state.floor_generation = state.floor_generation.max(generation);
        state.floor_generation
    }

    fn resume_generation(&self) -> Option<u64> {
        if self.is_disabled() {
            self.fallback.resume_generation()
        } else {
            self.primary.resume_generation()
        }
    }

    fn persistence(&self) -> IndexPersistence {
        let state = self.lock();
        if state.disabled {
            state.degraded_health
        } else {
            self.primary.persistence()
        }
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        if !self.is_disabled() {
            match self.primary.load() {
                Ok(stored) => {
                    let generation = stored
                        .active
                        .as_ref()
                        .map(|active| active.generation)
                        .into_iter()
                        .chain(
                            stored
                                .checkpoint
                                .as_ref()
                                .map(|checkpoint| checkpoint.generation),
                        )
                        .max()
                        .unwrap_or(0);
                    self.observe(generation);
                    return Ok(stored);
                }
                Err(error) if is_contention(&error) => return Err(error),
                Err(error) => self.failover("load", &error),
            }
        }
        self.fallback.load()
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        if !self.is_disabled() {
            match self.primary.save_checkpoint(value) {
                Ok(()) => {
                    self.observe(value.generation);
                    return Ok(());
                }
                Err(error) if self.should_failover(&error) => {
                    self.failover("save_checkpoint", &error)
                }
                Err(error) => return Err(error),
            }
        }
        let result = self.fallback.save_checkpoint(value);
        if result.is_ok() {
            self.observe(value.generation);
        }
        result
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        if !self.is_disabled() {
            match self.primary.publish(value) {
                Ok(()) => {
                    self.observe(value.generation);
                    return Ok(());
                }
                Err(error) if self.should_failover(&error) => self.failover("publish", &error),
                Err(error) => return Err(error),
            }
        }
        let result = self.fallback.publish(value);
        if result.is_ok() {
            self.observe(value.generation);
        }
        result
    }
}

#[cfg(test)]
mod tests;

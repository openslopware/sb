//! Store selection for one canonical root (ADR-0028/0031): root-local SQLite primary, XDG
//! fallback, volatile last resort, guarded by advisory locks outside the media root.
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

use fs2::FileExt;
use sb_core::{
    Facet, FacetFile, FacetKey, FacetStore, IndexPersistence, IndexSnapshotStore, IndexStoreError,
    LibrarySnapshot, ScanCheckpoint, StoredIndex,
};

use crate::sqlite::{self, OpenedStore, SqliteIndexStore};
use crate::volatile::VolatileIndexStore;

/// The store selected for one canonical root, plus a human-readable reason whenever the
/// root-local primary could not be used.
pub struct SelectedStore {
    pub store: Arc<dyn IndexSnapshotStore>,
    pub warning: Option<String>,
}

/// Selects the index store for `canonical_root`.
///
/// Two advisory `flock` files derived from the SHA-256 of the raw root bytes live in `lock_dir`
/// (the system temp directory when `None`), never inside the media root: one for the root-local
/// store, one for the XDG store. The first process holds the root lock and additionally the XDG
/// lock when it falls back; a second process may use the XDG store when it gets that lock, and
/// continues in memory when both locks are held. Missing directories are created; every failure
/// is non-fatal and degrades to the next store with a warning.
pub fn open_stores(
    canonical_root: &Path,
    xdg_dir: Option<&Path>,
    lock_dir: Option<&Path>,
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

    let mut locks: Vec<File> = Vec::new();
    let mut contended = match try_lock(&root_lock_path) {
        Ok(Lock::Acquired(file)) => {
            locks.push(file);
            false
        }
        Ok(Lock::Contended) => {
            warnings.push("another process holds the root-local index lock".to_string());
            true
        }
        Err(error) => {
            warnings.push(format!("cannot lock {}: {error}", root_lock_path.display()));
            return memory_store(IndexPersistence::Unavailable, warnings);
        }
    };

    let mut primary: Option<SqliteIndexStore> = None;
    if !contended {
        match sqlite::open_root_local(canonical_root) {
            Ok(OpenedStore { store, notice }) => {
                primary = Some(store);
                if let Some(notice) = notice {
                    warnings.push(notice);
                }
            }
            Err(error) => warnings.push(error.warning()),
        }
    }

    let mut xdg: Option<SqliteIndexStore> = None;
    if primary.is_none() {
        match xdg_dir {
            Some(xdg_dir) => match try_lock(&xdg_lock_path) {
                Ok(Lock::Acquired(file)) => {
                    locks.push(file);
                    match sqlite::open_xdg(xdg_dir, canonical_root, &key) {
                        Ok(OpenedStore { store, notice }) => {
                            xdg = Some(store);
                            if let Some(notice) = notice {
                                warnings.push(notice);
                            }
                        }
                        Err(error) => warnings.push(error.warning()),
                    }
                }
                Ok(Lock::Contended) => {
                    warnings.push("another process holds the XDG index lock".to_string());
                    contended = true;
                }
                Err(error) => {
                    warnings.push(format!("cannot lock {}: {error}", xdg_lock_path.display()));
                }
            },
            None => {
                warnings.push("no XDG directory configured for the index fallback".to_string());
            }
        }
    }

    let inner: Arc<dyn IndexSnapshotStore> = match (primary, xdg) {
        (Some(store), _) | (None, Some(store)) => Arc::new(FallbackStore::new(
            Arc::new(store),
            Arc::new(VolatileIndexStore::new()),
        )),
        (None, None) => Arc::new(FixedHealthStore::new(
            Arc::new(VolatileIndexStore::new()),
            IndexPersistence::Unavailable,
        )),
    };

    if !warnings.is_empty() {
        log::warn!("sb-index: {}", warnings.join("; "));
    }
    let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
    SelectedStore {
        store: Arc::new(SelectedStoreImpl {
            inner,
            contended,
            _locks: locks,
        }),
        warning,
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

/// The selected store: delegates to the inner store, holds the lock files so the locks stay
/// alive, and reports lock contention with priority over the inner health.
struct SelectedStoreImpl {
    inner: Arc<dyn IndexSnapshotStore>,
    contended: bool,
    _locks: Vec<File>,
}

impl FacetStore for SelectedStoreImpl {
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

impl IndexSnapshotStore for SelectedStoreImpl {
    fn generation(&self) -> u64 {
        self.inner.generation()
    }

    fn resume_generation(&self) -> Option<u64> {
        self.inner.resume_generation()
    }

    fn persistence(&self) -> IndexPersistence {
        if self.contended {
            IndexPersistence::Locked
        } else {
            self.inner.persistence()
        }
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
/// state (`Unavailable`, or `Locked` when the failure was lock contention).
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
        if is_contention(error) {
            state.degraded_health = IndexPersistence::Locked;
        }
        log::warn!(
            "sb-index: primary store {operation} failed: {error}; disabling it and continuing on the fallback store"
        );
    }

    fn observe(&self, generation: u64) {
        let mut state = self.lock();
        state.floor_generation = state.floor_generation.max(generation);
    }

    fn should_failover(&self, error: &IndexStoreError) -> bool {
        is_store_failure(error) || self.primary.persistence() == IndexPersistence::Unavailable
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

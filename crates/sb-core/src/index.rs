//! Domain state for the background library index (ADR-0027…0029).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::analysis::FacetStore;
use crate::view::EntryKind;

/// Traversal state of the current scan generation.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScanCoverage {
    /// The scan is still traversing or reconciling the tree.
    #[default]
    Building,
    /// Traversal finished; everything readable was indexed. Unreadable subdirectories and
    /// per-entry failures (broken symlinks, vanished entries) are soft skips reported in
    /// [`IndexStatus::skipped`] and do not affect coverage.
    Complete,
    /// Traversal finished but the scan root itself could not be read, or a reindex clear
    /// failed. The scanned tree is not published; the previous active snapshot is retained.
    Degraded,
}

/// Persistence health reported independently of scan coverage.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum IndexPersistence {
    /// The index is held in memory only.
    #[default]
    Volatile,
    /// The root-local persistent index is active.
    RootLocal,
    /// The XDG fallback is active because root-local persistence is unavailable.
    XdgFallback,
    /// Another process holds a root-local or XDG writer lock; this process uses fallback storage or memory.
    Locked,
    /// No persistent index is available.
    Unavailable,
}

/// A point-in-time snapshot of index progress and persistence health.
///
/// Counts describe background traversal work observed so far, not totals for the whole library.
/// `generation` increases for every accepted scan, allowing consumers to discard statuses from older
/// scans. Adapters emit no per-file or per-error events: a terminal `Degraded` status carries the
/// final summary counts. `directories` includes failed background visits, `files` counts audio files
/// in successful background listings, and `errors` counts background failures of the root directory
/// itself. Unreadable subdirectories and per-entry failures (broken symlinks, vanished or
/// unclassifiable entries) are soft failures: they increment `skipped`, never `errors`, and do not
/// degrade coverage — the scan publishes everything it could read. A failed background visit of the
/// root increments both `directories` and `errors`. Urgent
/// observations refresh adapter working state but never advance these counts or heal/degrade
/// coverage. `tempo_running` independently reports background facet analysis for this generation;
/// a `Complete` filename snapshot remains searchable while it is true. `tempo_total` is the number
/// of files in that enumeration and `tempo_completed` counts settled requests, whether they produced
/// a reading or failed. Both are zero when no tempo enumeration is active.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexStatus {
    pub root: PathBuf,
    pub generation: u64,
    pub coverage: ScanCoverage,
    pub persistence: IndexPersistence,
    pub directories: u64,
    pub files: u64,
    pub errors: u64,
    /// Soft failures: unreadable subdirectories and per-entry failures (broken symlinks, vanished
    /// or unclassifiable entries). Counted and surfaced, but never degrade coverage.
    pub skipped: u64,
    /// Background tempo requests are still being submitted, running, or queued. False means no
    /// such work is pending, not that every file produced a BPM reading.
    pub tempo_running: bool,
    /// Files in the active background tempo enumeration, independent of traversal's `files` count.
    pub tempo_total: u64,
    /// Submitted tempo requests no longer queued or running; failures included.
    pub tempo_completed: u64,
}

/// Size and modification time used to revalidate a persisted node. `modified == None` means the
/// filesystem did not provide one; it is not treated as proof that the file is unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl FileStamp {
    /// Validates the representation shared by persistent stores, including SQLite's signed
    /// 64-bit size and seconds fields. This is data validation, not a filesystem stat operation.
    pub fn validate(&self) -> Result<(), IndexStoreError> {
        validate_store_u64(self.size, "node size")?;
        if let Some(modified) = self.modified {
            let seconds = match modified.duration_since(UNIX_EPOCH) {
                Ok(duration) => duration.as_secs(),
                Err(error) => error.duration().as_secs(),
            };
            validate_store_u64(seconds, "modification time seconds")?;
        }
        Ok(())
    }
}

fn validate_store_u64(value: u64, what: &str) -> Result<(), IndexStoreError> {
    if value > i64::MAX as u64 {
        return Err(IndexStoreError::Corrupt(format!(
            "{what} {value} does not fit the store"
        )));
    }
    Ok(())
}

/// One live directory or supported audio file in a snapshot. `path` is a raw, relative OS path;
/// display names and search normalization are derived by adapters and never replace its identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexNode {
    pub path: PathBuf,
    pub kind: EntryKind,
    pub stamp: FileStamp,
}

impl IndexNode {
    pub fn new(path: PathBuf, kind: EntryKind, stamp: FileStamp) -> Self {
        let node = Self { path, kind, stamp };
        debug_assert!(node.validate().is_ok());
        node
    }

    pub fn validate(&self) -> Result<(), IndexStoreError> {
        validate_relative(&self.path, false)?;
        self.stamp.validate()
    }
}

/// Validates the path encoding shared by every persistent store. The empty path is accepted only
/// for the root in traversal state; node paths always name a child of the root. Non-normal alias
/// spellings such as `dir//song` and `dir/./song` are rejected so raw storage keys and the
/// adapter's normalized `RelPath` identity cannot collapse distinct values.
pub fn validate_relative(path: &Path, allow_root: bool) -> Result<(), IndexStoreError> {
    if path.as_os_str().is_empty() {
        return if allow_root {
            Ok(())
        } else {
            Err(IndexStoreError::Corrupt("empty node path".into()))
        };
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            _ => {
                return Err(IndexStoreError::Corrupt(format!(
                    "non-relative index path: {}",
                    path.display()
                )));
            }
        }
    }
    if path.is_absolute() || normalized.as_os_str() != path.as_os_str() {
        return Err(IndexStoreError::Corrupt(format!(
            "non-normal relative index path: {}",
            path.display()
        )));
    }
    Ok(())
}

fn validate_nodes(nodes: &[IndexNode]) -> Result<(), IndexStoreError> {
    let mut seen: HashSet<&OsStr> = HashSet::new();
    for node in nodes {
        node.validate()?;
        if !seen.insert(node.path.as_os_str()) {
            return Err(IndexStoreError::Corrupt(format!(
                "duplicate index node path: {}",
                node.path.display()
            )));
        }
    }
    Ok(())
}

fn validate_paths(paths: &[PathBuf]) -> Result<(), IndexStoreError> {
    let mut seen: HashSet<&OsStr> = HashSet::new();
    for path in paths {
        validate_relative(path, true)?;
        if !seen.insert(path.as_os_str()) {
            return Err(IndexStoreError::Corrupt(format!(
                "duplicate checkpoint queue path: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// An immutable, root-relative published tree. The runtime root is deliberately not stored here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibrarySnapshot {
    pub generation: u64,
    pub nodes: Vec<IndexNode>,
}

impl LibrarySnapshot {
    pub fn iter(&self) -> std::slice::Iter<'_, IndexNode> {
        self.nodes.iter()
    }

    pub fn validate(&self) -> Result<(), IndexStoreError> {
        validate_store_u64(self.generation, "generation")?;
        validate_nodes(&self.nodes)
    }
}

/// A resumable traversal and its volatile overlays. `working` and `retained` are both required:
/// serializing only the working tree could permanently lose old, unscanned subtrees after restart.
/// Queue and set paths are relative; the empty path denotes the root directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanCheckpoint {
    pub generation: u64,
    pub coverage: ScanCoverage,
    pub working: Vec<IndexNode>,
    pub retained: Vec<IndexNode>,
    pub remaining: Vec<PathBuf>,
    pub visited: Vec<PathBuf>,
    pub authoritative: Vec<PathBuf>,
    pub directories: u64,
    pub files: u64,
    pub errors: u64,
    pub skipped: u64,
}

impl ScanCheckpoint {
    pub fn validate(&self) -> Result<(), IndexStoreError> {
        if !matches!(
            self.coverage,
            ScanCoverage::Building | ScanCoverage::Degraded
        ) {
            return Err(IndexStoreError::Corrupt(
                "a checkpoint cannot have Complete coverage".into(),
            ));
        }
        validate_store_u64(self.generation, "generation")?;
        validate_store_u64(self.directories, "directory count")?;
        validate_store_u64(self.files, "file count")?;
        validate_store_u64(self.errors, "error count")?;
        validate_store_u64(self.skipped, "skip count")?;
        validate_nodes(&self.working)?;
        validate_nodes(&self.retained)?;
        validate_paths(&self.remaining)?;
        validate_paths(&self.visited)?;
        validate_paths(&self.authoritative)?;
        Ok(())
    }
}

/// One consistent persistent view, loaded on the index worker rather than the frontend thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredIndex {
    pub active: Option<LibrarySnapshot>,
    pub checkpoint: Option<ScanCheckpoint>,
}

#[derive(Debug, thiserror::Error)]
pub enum IndexStoreError {
    #[error("index store unavailable: {0}")]
    Unavailable(String),
    #[error("corrupt index store: {0}")]
    Corrupt(String),
    #[error("unsupported index schema {0}; the file was left untouched")]
    UnsupportedSchema(u64),
    #[error("index store i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("index store sqlite error: {0}")]
    Sqlite(String),
}

/// Root-bound, worker-only synchronous persistence for filename snapshots (ADR-0028/0031).
///
/// Implementations are selected for one canonical root by the composition root. Relative nodes
/// are joined to the root echoed by `Library::scan`, so a symlinked browse alias still works.
/// `generation`, `resume_generation`, and `persistence` are cheap metadata queries used during
/// adapter startup. Full loads and all writes belong on the index worker. Store I/O failures are
/// non-fatal to browsing: implementations or their fallback wrapper continue in memory and report
/// the resulting health through `persistence`. Generations are monotonic per store, not distributed
/// across stores; a stale write must not replace newer active or checkpoint state (a no-op is valid).
pub trait IndexSnapshotStore: FacetStore {
    /// Greatest generation known in metadata, without loading any nodes.
    fn generation(&self) -> u64;
    /// Generation of a `Building` checkpoint that the next first scan should resume.
    fn resume_generation(&self) -> Option<u64>;
    /// Current persistence health; a fallback wrapper may change this after a write error.
    fn persistence(&self) -> IndexPersistence;
    /// Loads active and checkpoint state in one consistent view.
    fn load(&self) -> Result<StoredIndex, IndexStoreError>;
    /// Replaces the resumable checkpoint without changing the published active snapshot.
    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError>;
    /// Atomically publishes a zero-error snapshot and clears its checkpoint.
    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError>;
}

/// A whole-library filename search against one index generation (ADR-0029).
///
/// `query_id` is issued by the caller and increases with every query; the adapter answers only
/// the newest query (latest wins). `generation` is the index generation the caller believes is
/// current and `Complete`; a query for any other generation is stale. `limit` bounds the
/// returned hits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexSearchQuery {
    pub root: PathBuf,
    pub generation: u64,
    pub query_id: u64,
    pub term: String,
    pub limit: NonZeroUsize,
}

/// One matching directory or audio file. `path` is the absolute path built from raw OS name
/// components; `name` is the lossy display name and `matched` slices it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexSearchHit {
    pub path: PathBuf,
    pub name: String,
    pub kind: EntryKind,
    pub matched: Range<usize>,
}

/// The bounded answer to an [`IndexSearchQuery`], emitted as
/// [`AdapterEvent::IndexSearched`](crate::AdapterEvent::IndexSearched).
///
/// Hits are deterministically ordered (display order, then raw relative path) and contain at
/// most `limit` entries; `truncated` is set when any match was omitted. `root`, `generation`
/// and `query_id` identify the query and the index generation that answered it, so callers can
/// discard stale answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexSearchResults {
    pub root: PathBuf,
    pub generation: u64,
    pub query_id: u64,
    pub hits: Vec<IndexSearchHit>,
    pub truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_reject_aliases_that_normalize_to_the_same_identity() {
        for path in [
            "dir//song.mp3",
            "dir/./song.mp3",
            "dir/song.mp3/",
            "./dir/song.mp3",
        ] {
            assert!(
                validate_relative(Path::new(path), false).is_err(),
                "{path:?} must be rejected"
            );
        }
        assert!(validate_relative(Path::new("dir/song.mp3"), false).is_ok());
        assert!(validate_relative(Path::new(""), true).is_ok());
        assert!(validate_relative(Path::new(""), false).is_err());
    }

    #[test]
    fn store_validation_rejects_duplicates_and_unencodable_values() {
        let node =
            |path: &str| IndexNode::new(PathBuf::from(path), EntryKind::File, FileStamp::default());
        let duplicate = LibrarySnapshot {
            generation: 1,
            nodes: vec![node("a.wav"), node("a.wav")],
        };
        assert!(matches!(
            duplicate.validate(),
            Err(IndexStoreError::Corrupt(_))
        ));
        assert!(matches!(
            FileStamp {
                size: i64::MAX as u64 + 1,
                modified: None,
            }
            .validate(),
            Err(IndexStoreError::Corrupt(_))
        ));

        let mut checkpoint = ScanCheckpoint {
            generation: 1,
            coverage: ScanCoverage::Building,
            working: vec![node("a.wav")],
            retained: vec![node("a.wav")],
            remaining: vec![PathBuf::from("dir"), PathBuf::from("dir")],
            visited: Vec::new(),
            authoritative: Vec::new(),
            directories: 0,
            files: 0,
            errors: 0,
            skipped: 0,
        };
        assert!(matches!(
            checkpoint.validate(),
            Err(IndexStoreError::Corrupt(_))
        ));
        checkpoint.remaining.clear();
        assert!(
            checkpoint.validate().is_ok(),
            "the same path in working and retained is intentional"
        );
    }
}

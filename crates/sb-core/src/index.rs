//! Domain state for the background library index (ADR-0027…0029).

use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::PathBuf;

use crate::view::EntryKind;

/// Traversal state of the current scan generation.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScanCoverage {
    /// The scan is still traversing or reconciling the tree.
    #[default]
    Building,
    /// Traversal finished with no directory or per-entry errors.
    Complete,
    /// Traversal finished with at least one directory or per-entry error.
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
    /// Another process holds the root-local writer lock; this process is read-only or volatile.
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
/// in successful background listings, and `errors` counts background directory and per-entry
/// failures. A failed background visit increments both `directories` and `errors`. Urgent
/// observations refresh adapter working state but never advance these counts or heal/degrade
/// coverage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexStatus {
    pub root: PathBuf,
    pub generation: u64,
    pub coverage: ScanCoverage,
    pub persistence: IndexPersistence,
    pub directories: u64,
    pub files: u64,
    pub errors: u64,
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

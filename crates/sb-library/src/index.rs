use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sb_core::{
    AdapterEvent, Clock, EntryKind, EventSink, IndexPersistence, IndexSearchHit, IndexSearchQuery,
    IndexSearchResults, IndexStatus, ScanCoverage, find_match,
};

use crate::arena::{Arena, RelPath};
use crate::listing::{EntryMeta, Reading, display_order};

pub(crate) type ClockHandle = Arc<dyn Clock + Send + Sync>;
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Arena nodes examined per search chunk; the worker drains its queue between chunks so newer
/// queries, observations and rescans are never blocked behind a search.
pub(crate) const SEARCH_CHUNK: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObservationOrigin {
    Scan,
    Urgent,
}

#[derive(Clone, Debug)]
pub(crate) struct Observation {
    pub(crate) dir: PathBuf,
    pub(crate) generation: u64,
    pub(crate) revision: u64,
    pub(crate) origin: ObservationOrigin,
    pub(crate) result: Result<Reading, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub(crate) root: PathBuf,
    pub(crate) generation: u64,
    pub(crate) arena: Arena,
}

/// One matching node while a search runs. The order is worst-first for the bounded max-heap:
/// later display order, then the raw full relative path, so the heap's top is the hit to evict
/// and the ordering is total (relative paths are unique), making the top-N independent of
/// arena insertion order.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RankedHit {
    relative: RelPath,
    meta: EntryMeta,
    matched: Range<usize>,
}

impl PartialOrd for RankedHit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedHit {
    fn cmp(&self, other: &Self) -> Ordering {
        display_order(&self.meta, &other.meta).then_with(|| self.relative.cmp(&other.relative))
    }
}

/// An in-progress whole-library search over an immutable active snapshot.
#[derive(Debug)]
struct SearchState {
    query: IndexSearchQuery,
    snapshot: Arc<Snapshot>,
    /// The next arena node id to examine.
    cursor: usize,
    /// The bounded best-N hits found so far, worst on top.
    heap: BinaryHeap<RankedHit>,
    /// Set once any match was omitted because the heap was full.
    truncated: bool,
    /// The finished results, staged until the worker confirms no newer request is queued.
    ready: Option<IndexSearchResults>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Progress {
    directories: u64,
    files: u64,
    errors: u64,
}

impl Progress {
    fn observe(&mut self, result: &Result<Reading, String>) {
        self.directories += 1;
        match result {
            Ok(reading) => {
                self.files += reading
                    .entries
                    .iter()
                    .filter(|entry| entry.meta.kind == EntryKind::File)
                    .count() as u64;
                self.errors += reading.entry_errors;
            }
            Err(_) => self.errors += 1,
        }
    }
}

#[derive(Debug)]
struct Traversal {
    queue: VecDeque<PathBuf>,
    queued: HashSet<RelPath>,
}

impl Traversal {
    fn new(root: &Path) -> Self {
        let mut queued = HashSet::new();
        queued.insert(RelPath::default());
        Self {
            queue: VecDeque::from([root.to_path_buf()]),
            queued,
        }
    }
}

/// Single-owner index-worker state. Revisions own working-tree freshness; only background scan
/// reads advance traversal coverage and counters. Post-terminal reads update working memory only.
pub(crate) struct IndexState {
    sink: EventSink,
    clock: ClockHandle,
    root: Option<PathBuf>,
    generation: u64,
    coverage: ScanCoverage,
    working: Arena,
    retained: Option<Arena>,
    active: Option<Arc<Snapshot>>,
    visited: HashSet<RelPath>,
    authoritative: HashSet<RelPath>,
    progress: Progress,
    traversal: Option<Traversal>,
    last_progress: Option<Instant>,
    search: Option<SearchState>,
    latest_query_id: Option<u64>,
}

impl IndexState {
    pub(crate) fn new(sink: EventSink, clock: ClockHandle) -> Self {
        Self {
            sink,
            clock,
            root: None,
            generation: 0,
            coverage: ScanCoverage::Building,
            working: Arena::new(),
            retained: None,
            active: None,
            visited: HashSet::new(),
            authoritative: HashSet::new(),
            progress: Progress::default(),
            traversal: None,
            last_progress: None,
            search: None,
            latest_query_id: None,
        }
    }

    pub(crate) fn start_scan(&mut self, root: &Path, generation: u64) {
        if generation <= self.generation {
            return;
        }
        if self.search.take().is_some() {
            log::debug!("index generation {generation} invalidates the in-progress search");
        }
        if self.traversal.is_some() {
            self.merge_retained();
        }
        let same_root = self.root.as_deref() == Some(root);
        let active_generation = self.active.as_ref().map(|snapshot| snapshot.generation);
        log::debug!(
            "starting index generation {generation} for {} (active {active_generation:?})",
            root.display()
        );
        if !same_root {
            self.active = None;
        }
        let previous = std::mem::take(&mut self.working);
        self.retained = same_root.then_some(previous);
        self.root = Some(root.to_path_buf());
        self.generation = generation;
        self.coverage = ScanCoverage::Building;
        self.visited.clear();
        self.authoritative.clear();
        self.progress = Progress::default();
        self.traversal = Some(Traversal::new(root));
        self.last_progress = Some(self.clock.now());
        self.emit_status();
    }

    pub(crate) fn observe(&mut self, observation: Observation) {
        if observation.generation != self.generation {
            return;
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        let Ok(relative) = observation.dir.strip_prefix(&root) else {
            return;
        };
        let relative = RelPath::from_path(relative);
        let in_scan = self.traversal.is_some();
        let applied = self
            .working
            .apply(&relative, observation.revision, &observation.result);
        if !in_scan {
            return;
        }

        if observation.origin == ObservationOrigin::Scan {
            self.progress.observe(&observation.result);
        }
        match &observation.result {
            Ok(reading) => {
                if observation.origin == ObservationOrigin::Scan {
                    self.visited.insert(relative.clone());
                }
                if applied {
                    if reading.entry_errors == 0 {
                        self.authoritative.insert(relative.clone());
                    } else {
                        self.authoritative.remove(&relative);
                    }
                }
                if applied || observation.origin == ObservationOrigin::Scan {
                    self.enqueue_children(&relative, reading);
                }
            }
            Err(_) => {
                if applied {
                    self.authoritative.remove(&relative);
                }
            }
        }
        if observation.origin == ObservationOrigin::Scan {
            self.emit_progress_if_due();
        }
    }

    pub(crate) fn has_traversal(&self) -> bool {
        self.traversal.is_some()
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn next_dir(&mut self) -> Option<PathBuf> {
        let root = self.root.clone()?;
        loop {
            let dir = self.traversal.as_mut()?.queue.pop_front()?;
            let Ok(relative) = dir.strip_prefix(&root) else {
                continue;
            };
            if self.visited.contains(&RelPath::from_path(relative)) {
                continue;
            }
            return Some(dir);
        }
    }

    pub(crate) fn finish_scan(&mut self) {
        if self.traversal.is_none() {
            return;
        }
        self.coverage = if self.progress.errors == 0 {
            ScanCoverage::Complete
        } else {
            ScanCoverage::Degraded
        };
        match self.coverage {
            ScanCoverage::Complete => {
                let root = self.root.clone().unwrap_or_default();
                let snapshot = Snapshot {
                    root: root.clone(),
                    generation: self.generation,
                    arena: self.working.clone(),
                };
                let files = snapshot.arena.relative_files().len();
                let root_entries = snapshot
                    .arena
                    .dir_entries(&snapshot.root, &RelPath::default())
                    .map_or(0, |entries| entries.len());
                log::debug!(
                    "published index generation {} for {} with {} live nodes, {} files, {} root entries",
                    snapshot.generation,
                    snapshot.root.display(),
                    snapshot.arena.live_len(),
                    files,
                    root_entries
                );
                self.active = Some(Arc::new(snapshot));
            }
            ScanCoverage::Degraded => {
                self.merge_retained();
                log::debug!(
                    "index generation {} degraded; retaining the previous active snapshot",
                    self.generation
                );
            }
            ScanCoverage::Building => unreachable!("terminal coverage assigned above"),
        }
        self.retained = None;
        self.traversal = None;
        self.last_progress = Some(self.clock.now());
        self.emit_status();
    }

    /// Starts a whole-library search (ADR-0029). Latest wins by `query_id`: a query older than
    /// or equal to the newest seen so far is dropped, and any newer query supersedes in-progress
    /// work, whether or not it is itself answerable. Only the active snapshot of the current
    /// `Complete` generation answers, for the matching root and generation; anything else
    /// (Building, Degraded, an older published snapshot, a stale query) emits nothing.
    pub(crate) fn start_search(&mut self, query: IndexSearchQuery) {
        if let Some(latest) = self.latest_query_id
            && query.query_id <= latest
        {
            log::debug!(
                "dropping stale search query {} (newest is {})",
                query.query_id,
                latest
            );
            return;
        }
        self.latest_query_id = Some(query.query_id);
        self.search = None;
        let Some(snapshot) = self.active.clone() else {
            log::debug!(
                "search query {} rejected: no active snapshot",
                query.query_id
            );
            return;
        };
        if self.coverage != ScanCoverage::Complete
            || snapshot.generation != self.generation
            || query.generation != self.generation
            || snapshot.root != query.root
        {
            log::debug!(
                "search query {} rejected: coverage {:?}, generation {}, query generation {}, root {}",
                query.query_id,
                self.coverage,
                self.generation,
                query.generation,
                query.root.display()
            );
            return;
        }
        let search = SearchState {
            cursor: 0,
            heap: BinaryHeap::new(),
            truncated: false,
            ready: None,
            query,
            snapshot,
        };
        if search.query.term.is_empty() {
            let ready = Self::empty_results(&search);
            self.search = Some(SearchState {
                ready: Some(ready),
                ..search
            });
            return;
        }
        self.search = Some(search);
    }

    pub(crate) fn has_search(&self) -> bool {
        self.search.is_some()
    }

    /// Whether the search finished iterating and waits for the worker's final queue check
    /// before its results are emitted.
    pub(crate) fn search_ready(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.ready.is_some())
    }

    /// Examines up to [`SEARCH_CHUNK`] more arena nodes. When the iteration completes, the
    /// results are staged in `ready`; the worker emits them only after confirming that no
    /// newer request is queued.
    pub(crate) fn search_chunk(&mut self) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        if search.ready.is_some() {
            return;
        }
        let snapshot = search.snapshot.clone();
        let end = (search.cursor + SEARCH_CHUNK).min(snapshot.arena.node_count());
        while search.cursor < end {
            let id = search.cursor;
            search.cursor += 1;
            let Some((relative, meta)) = snapshot.arena.live_node(id) else {
                continue;
            };
            let Some(matched) = find_match(&meta.display_name, &search.query.term) else {
                continue;
            };
            let hit = RankedHit {
                relative: relative.clone(),
                meta: meta.clone(),
                matched,
            };
            if search.heap.len() < search.query.limit.get() {
                search.heap.push(hit);
            } else {
                search.truncated = true;
                if hit < *search.heap.peek().expect("a full heap has a worst hit") {
                    search.heap.pop();
                    search.heap.push(hit);
                }
            }
        }
        if search.cursor < snapshot.arena.node_count() {
            return;
        }
        let mut ranked = std::mem::take(&mut search.heap).into_vec();
        ranked.sort();
        let hits = ranked
            .into_iter()
            .map(|hit| IndexSearchHit {
                path: snapshot.root.join(hit.relative.as_path()),
                name: hit.meta.display_name,
                kind: hit.meta.kind,
                matched: hit.matched,
            })
            .collect();
        search.ready = Some(IndexSearchResults {
            root: snapshot.root.clone(),
            generation: snapshot.generation,
            query_id: search.query.query_id,
            hits,
            truncated: search.truncated,
        });
    }

    /// Emits the staged results and clears the search. Call only after the worker's final
    /// queue check confirmed no newer request is waiting.
    pub(crate) fn emit_search(&mut self) {
        let Some(search) = self.search.take() else {
            return;
        };
        let Some(results) = search.ready else {
            self.search = Some(search);
            return;
        };
        self.sink.emit(AdapterEvent::IndexSearched { results });
    }

    fn empty_results(search: &SearchState) -> IndexSearchResults {
        IndexSearchResults {
            root: search.snapshot.root.clone(),
            generation: search.snapshot.generation,
            query_id: search.query.query_id,
            hits: Vec::new(),
            truncated: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn active(&self) -> Option<&Arc<Snapshot>> {
        self.active.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn working(&self) -> &Arena {
        &self.working
    }

    fn enqueue_children(&mut self, relative: &RelPath, reading: &Reading) {
        let mut children = Vec::new();
        for entry in reading
            .entries
            .iter()
            .filter(|entry| entry.meta.kind == EntryKind::Dir)
        {
            let child_relative = relative.child(&entry.meta.raw_name);
            let Some(traversal) = self.traversal.as_mut() else {
                return;
            };
            if traversal.queued.insert(child_relative) {
                children.push(entry.path.clone());
            }
        }
        if let Some(traversal) = self.traversal.as_mut() {
            traversal.queue.extend(children);
        }
    }

    fn merge_retained(&mut self) {
        if let Some(retained) = self.retained.take() {
            self.working.merge_retained(&retained, &self.authoritative);
        }
    }

    fn emit_progress_if_due(&mut self) {
        let Some(last) = self.last_progress else {
            return;
        };
        let now = self.clock.now();
        if now.saturating_duration_since(last) < PROGRESS_INTERVAL {
            return;
        }
        self.last_progress = Some(now);
        self.emit_status();
    }

    fn emit_status(&self) {
        self.sink.emit(AdapterEvent::IndexStatusChanged {
            status: IndexStatus {
                root: self.root.clone().unwrap_or_default(),
                generation: self.generation,
                coverage: self.coverage,
                persistence: IndexPersistence::Volatile,
                directories: self.progress.directories,
                files: self.progress.files,
                errors: self.progress.errors,
            },
        });
    }
}

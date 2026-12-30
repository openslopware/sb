use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sb_core::{
    AdapterEvent, Analysis, Clock, EntryKind, EventSink, FacetKind, IndexSearchHit,
    IndexSearchQuery, IndexSearchResults, IndexSnapshotStore, IndexStatus, LibrarySnapshot,
    Priority, ScanCheckpoint, ScanCoverage, StoredIndex, find_match,
};

use crate::arena::{Arena, RelPath};
use crate::listing::{EntryMeta, Reading, display_order};

pub(crate) type ClockHandle = Arc<dyn Clock + Send + Sync>;
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
pub(crate) const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(1);
pub(crate) const CHECKPOINT_READS: usize = 256;
/// Arena nodes examined per search chunk; the worker drains its queue between chunks so newer
/// queries, observations and rescans are never blocked behind a search.
pub(crate) const SEARCH_CHUNK: usize = 512;
/// Files submitted to the analysis engine between index-queue checks.
pub(crate) const TEMPO_CHUNK: usize = 64;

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
    skipped: u64,
}

impl Progress {
    /// `root` marks the visit of the scan root itself: only its failure is a hard error that
    /// degrades coverage. Unreadable subdirectories and per-entry failures are soft skips — the
    /// scan still publishes everything it could read.
    fn observe(&mut self, result: &Result<Reading, String>, root: bool) {
        self.directories += 1;
        match result {
            Ok(reading) => {
                self.files += reading
                    .entries
                    .iter()
                    .filter(|entry| entry.meta.kind == EntryKind::File)
                    .count() as u64;
                self.skipped += reading.entry_skips;
            }
            Err(_) if root => self.errors += 1,
            Err(_) => self.skipped += 1,
        }
    }
}

#[derive(Debug)]
struct Traversal {
    queue: VecDeque<PathBuf>,
    queued: HashSet<RelPath>,
}

struct TempoEnumeration {
    root: PathBuf,
    files: Vec<PathBuf>,
    cursor: usize,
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

    fn resume(root: &Path, remaining: &[PathBuf], visited: &HashSet<RelPath>) -> Self {
        let mut queued = visited.clone();
        let queue: Vec<PathBuf> = remaining
            .iter()
            .map(|relative| {
                queued.insert(RelPath::from_path(relative));
                root.join(relative)
            })
            .collect();
        Self {
            queue: VecDeque::from(queue),
            queued,
        }
    }
}

/// Single-owner index-worker state. Revisions own working-tree freshness; only background scan
/// reads advance traversal coverage and counters. Post-terminal reads update working memory only.
pub(crate) struct IndexState {
    sink: EventSink,
    clock: ClockHandle,
    store: Arc<dyn IndexSnapshotStore>,
    analysis: Option<Arc<dyn Analysis + Send + Sync>>,
    tempo: Option<TempoEnumeration>,
    initialized: bool,
    root: Option<PathBuf>,
    generation: u64,
    coverage: ScanCoverage,
    working: Arena,
    retained: Option<Arena>,
    active: Option<Arc<Snapshot>>,
    visited: HashSet<RelPath>,
    authoritative: HashSet<RelPath>,
    progress: Progress,
    reindex_clear_failed: bool,
    traversal: Option<Traversal>,
    in_flight: Option<PathBuf>,
    last_progress: Option<Instant>,
    last_checkpoint: Option<Instant>,
    checkpoint_reads: usize,
    search: Option<SearchState>,
    latest_query_id: Option<u64>,
}

impl IndexState {
    #[cfg(test)]
    pub(crate) fn new(
        sink: EventSink,
        clock: ClockHandle,
        store: Arc<dyn IndexSnapshotStore>,
    ) -> Self {
        Self::with_analysis(sink, clock, store, None)
    }

    pub(crate) fn with_analysis(
        sink: EventSink,
        clock: ClockHandle,
        store: Arc<dyn IndexSnapshotStore>,
        analysis: Option<Arc<dyn Analysis + Send + Sync>>,
    ) -> Self {
        Self {
            sink,
            clock,
            store,
            analysis,
            tempo: None,
            initialized: false,
            root: None,
            generation: 0,
            coverage: ScanCoverage::Building,
            working: Arena::new(),
            retained: None,
            active: None,
            visited: HashSet::new(),
            authoritative: HashSet::new(),
            progress: Progress::default(),
            reindex_clear_failed: false,
            traversal: None,
            in_flight: None,
            last_progress: None,
            last_checkpoint: None,
            checkpoint_reads: 0,
            search: None,
            latest_query_id: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn start_scan(&mut self, root: &Path, generation: u64) {
        self.start_scan_with_reindex(root, generation, false);
    }

    pub(crate) fn start_scan_with_reindex(&mut self, root: &Path, generation: u64, reindex: bool) {
        if generation <= self.generation {
            return;
        }
        if let Some(analysis) = &self.analysis {
            // The emission barrier keeps older Background events ahead of this generation's status
            // in the event channel, or suppresses them, before the app clears generation state.
            analysis.cancel_background();
        }
        self.tempo = None;
        self.reindex_clear_failed = false;
        if self.search.take().is_some() {
            log::debug!("index generation {generation} invalidates the in-progress search");
        }
        let checkpoint = self.initialize(root);
        if let Some(checkpoint) = checkpoint.filter(|checkpoint| {
            !reindex
                && checkpoint.generation == generation
                && checkpoint.coverage == ScanCoverage::Building
        }) {
            self.resume_checkpoint(root, generation, &checkpoint);
            return;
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
        self.reindex_clear_failed = if reindex {
            match self.store.clear() {
                Ok(()) => false,
                Err(error) => {
                    log::warn!("tempo facet clear failed; degrading the reindex: {error}");
                    true
                }
            }
        } else {
            false
        };
        let previous = std::mem::take(&mut self.working);
        self.retained = same_root.then_some(previous);
        self.root = Some(root.to_path_buf());
        self.generation = generation;
        self.coverage = ScanCoverage::Building;
        self.visited.clear();
        self.authoritative.clear();
        self.progress = Progress::default();
        self.traversal = Some(Traversal::new(root));
        self.in_flight = None;
        self.last_progress = Some(self.clock.now());
        self.last_checkpoint = Some(self.clock.now());
        self.checkpoint_reads = 0;
        self.emit_status();
    }

    /// Loads full trees only on the index worker. The returned checkpoint is resumed only when its
    /// generation matches the scan allocated from the store's cheap metadata.
    fn initialize(&mut self, root: &Path) -> Option<ScanCheckpoint> {
        if self.initialized {
            return None;
        }
        self.initialized = true;
        let stored = match self.store.load() {
            Ok(stored) => stored,
            Err(error) => {
                log::warn!("index load failed; starting from memory: {error}");
                StoredIndex::default()
            }
        };
        let StoredIndex { active, checkpoint } = stored;
        self.root = Some(root.to_path_buf());
        if let Some(value) = active {
            self.active = Self::restore_snapshot(root, &value).map(Arc::new);
            if checkpoint.is_none()
                && let Some(active) = &self.active
            {
                self.working = active.arena.clone();
            }
        }
        if let Some(checkpoint) = &checkpoint {
            // Working nodes win on duplicate paths; retained nodes fill old, unscanned subtrees.
            let mut nodes = checkpoint.working.clone();
            nodes.extend(checkpoint.retained.iter().cloned());
            match Arena::from_nodes(&nodes) {
                Ok(arena) => self.working = arena,
                Err(error) => log::warn!("ignoring corrupt index checkpoint: {error}"),
            }
        }
        checkpoint
    }

    fn restore_snapshot(root: &Path, value: &LibrarySnapshot) -> Option<Snapshot> {
        match Arena::from_nodes(&value.nodes) {
            Ok(arena) => Some(Snapshot {
                root: root.to_path_buf(),
                generation: value.generation,
                arena,
            }),
            Err(error) => {
                log::warn!("ignoring corrupt active index snapshot: {error}");
                None
            }
        }
    }

    fn resume_checkpoint(&mut self, root: &Path, generation: u64, value: &ScanCheckpoint) {
        match Arena::from_nodes(&value.working) {
            Ok(arena) => self.working = arena,
            Err(error) => log::warn!("ignoring corrupt working checkpoint: {error}"),
        }
        self.retained = if value.retained.is_empty() {
            None
        } else {
            match Arena::from_nodes(&value.retained) {
                Ok(arena) => Some(arena),
                Err(error) => {
                    log::warn!("ignoring corrupt retained checkpoint: {error}");
                    None
                }
            }
        };
        self.visited = value
            .visited
            .iter()
            .map(|path| RelPath::from_path(path))
            .collect();
        self.authoritative = value
            .authoritative
            .iter()
            .map(|path| RelPath::from_path(path))
            .collect();
        self.progress = Progress {
            directories: value.directories,
            files: value.files,
            errors: value.errors,
            skipped: value.skipped,
        };
        self.traversal = Some(Traversal::resume(root, &value.remaining, &self.visited));
        self.in_flight = None;
        self.root = Some(root.to_path_buf());
        self.generation = generation;
        self.coverage = ScanCoverage::Building;
        self.last_progress = Some(self.clock.now());
        self.last_checkpoint = Some(self.clock.now());
        self.checkpoint_reads = 0;
        log::debug!(
            "resumed index generation {generation} for {} with {} remaining directories",
            root.display(),
            value.remaining.len()
        );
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
        if observation.origin == ObservationOrigin::Scan
            && self.in_flight.as_deref() == Some(observation.dir.as_path())
        {
            self.in_flight = None;
        }
        let in_scan = self.traversal.is_some();
        let applied = self
            .working
            .apply(&relative, observation.revision, &observation.result);
        if !in_scan {
            return;
        }

        if observation.origin == ObservationOrigin::Scan {
            self.progress
                .observe(&observation.result, relative == RelPath::default());
            self.checkpoint_reads += 1;
        }
        match &observation.result {
            Ok(reading) => {
                if observation.origin == ObservationOrigin::Scan {
                    self.visited.insert(relative.clone());
                }
                if applied {
                    if reading.entry_skips == 0 {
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
        self.persist_checkpoint(false, true);
    }

    pub(crate) fn has_traversal(&self) -> bool {
        self.traversal.is_some()
    }

    pub(crate) fn has_tempo(&self) -> bool {
        self.tempo.is_some()
    }

    pub(crate) fn tempo_submitted(&self) -> bool {
        self.tempo
            .as_ref()
            .is_some_and(|tempo| tempo.cursor == tempo.files.len())
    }

    pub(crate) fn tempo_chunk(&mut self) {
        let Some(analysis) = self.analysis.clone() else {
            self.tempo = None;
            return;
        };
        let submitted = {
            let Some(tempo) = self.tempo.as_mut() else {
                return;
            };
            let end = (tempo.cursor + TEMPO_CHUNK).min(tempo.files.len());
            for relative in &tempo.files[tempo.cursor..end] {
                analysis.request(
                    &tempo.root.join(relative),
                    &[FacetKind::Tempo],
                    Priority::Background,
                );
            }
            tempo.cursor = end;
            tempo.cursor == tempo.files.len()
        };
        if submitted && analysis.background_idle() {
            self.tempo = None;
            self.emit_status();
        } else {
            self.emit_progress_if_due();
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn next_dir(&mut self) -> Option<PathBuf> {
        let root = self.root.clone()?;
        if let Some(dir) = &self.in_flight {
            return Some(dir.clone());
        }
        loop {
            let dir = self.traversal.as_mut()?.queue.pop_front()?;
            let Ok(relative) = dir.strip_prefix(&root) else {
                continue;
            };
            if self.visited.contains(&RelPath::from_path(relative)) {
                continue;
            }
            self.in_flight = Some(dir.clone());
            return Some(dir);
        }
    }

    pub(crate) fn finish_scan(&mut self) {
        if self.traversal.is_none() {
            return;
        }
        self.coverage = if self.progress.errors == 0 && !self.reindex_clear_failed {
            ScanCoverage::Complete
        } else {
            ScanCoverage::Degraded
        };
        // Sessions are opened per operation, so another instance may have advanced the store
        // past this scan while it ran. Our pending writes would be stale no-ops; reload the
        // published state before applying anything.
        let floor = self.store.generation();
        if floor > self.generation {
            log::warn!(
                "index generation {} diverged: the store advanced to generation {floor}; reloading the published state",
                self.generation
            );
            if let Ok(stored) = self.store.load()
                && let Some(active) = stored.active
            {
                let root = self.root.clone().unwrap_or_default();
                self.active = Self::restore_snapshot(&root, &active).map(Arc::new);
            }
            self.traversal = None;
            self.in_flight = None;
            self.last_progress = Some(self.clock.now());
            self.emit_status();
            return;
        }
        match self.coverage {
            ScanCoverage::Complete => {
                self.merge_retained();
                let root = self.root.clone().unwrap_or_default();
                let snapshot = Snapshot {
                    root: root.clone(),
                    generation: self.generation,
                    arena: self.working.clone(),
                };
                let value = LibrarySnapshot {
                    generation: self.generation,
                    nodes: self.working.to_nodes(),
                };
                if let Err(error) = self.store.publish(&value) {
                    log::warn!("index publish failed; keeping the snapshot in memory: {error}");
                }
                let files = snapshot.arena.relative_files();
                let root_entries = snapshot
                    .arena
                    .dir_entries(&snapshot.root, &RelPath::default())
                    .map_or(0, |entries| entries.len());
                log::debug!(
                    "published index generation {} for {} with {} live nodes, {} files, {} root entries",
                    snapshot.generation,
                    snapshot.root.display(),
                    snapshot.arena.live_len(),
                    files.len(),
                    root_entries
                );
                if self.analysis.is_some() {
                    let present = files.iter().cloned().collect();
                    if let Err(error) = self.store.retain(&present) {
                        log::warn!("tempo facet retention failed: {error}");
                    }
                    if !files.is_empty() {
                        self.tempo = Some(TempoEnumeration {
                            root: snapshot.root.clone(),
                            files,
                            cursor: 0,
                        });
                    }
                }
                self.active = Some(Arc::new(snapshot));
                self.retained = None;
            }
            ScanCoverage::Degraded => {
                self.merge_retained();
                self.retained = None;
                self.persist_checkpoint(true, true);
                log::debug!(
                    "index generation {} degraded; retaining the previous active snapshot",
                    self.generation
                );
            }
            ScanCoverage::Building => unreachable!("terminal coverage assigned above"),
        }
        self.traversal = None;
        self.in_flight = None;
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

    pub(crate) fn checkpoint_value(&self) -> Option<ScanCheckpoint> {
        let root = self.root.clone()?;
        let traversal = self.traversal.as_ref()?;
        let mut remaining: Vec<PathBuf> = traversal
            .queue
            .iter()
            .filter_map(|dir| dir.strip_prefix(&root).ok().map(Path::to_path_buf))
            .collect();
        if let Some(dir) = &self.in_flight
            && let Ok(relative) = dir.strip_prefix(&root)
        {
            remaining.insert(0, relative.to_path_buf());
        }
        Some(ScanCheckpoint {
            generation: self.generation,
            coverage: self.coverage,
            working: self.working.to_nodes(),
            retained: self
                .retained
                .as_ref()
                .map_or_else(Vec::new, Arena::to_nodes),
            remaining,
            visited: self.visited.iter().map(|path| path.as_path()).collect(),
            authoritative: self
                .authoritative
                .iter()
                .map(|path| path.as_path())
                .collect(),
            directories: self.progress.directories,
            files: self.progress.files,
            errors: self.progress.errors,
            skipped: self.progress.skipped,
        })
    }

    pub(crate) fn persist_checkpoint(&mut self, force: bool, report_health: bool) {
        if self.traversal.is_none() {
            return;
        }
        let now = self.clock.now();
        let due = force
            || self.checkpoint_reads >= CHECKPOINT_READS
            || self
                .last_checkpoint
                .is_none_or(|last| now.saturating_duration_since(last) >= CHECKPOINT_INTERVAL);
        if !due {
            return;
        }
        let Some(value) = self.checkpoint_value() else {
            return;
        };
        let before = self.store.persistence();
        match self.store.save_checkpoint(&value) {
            Ok(()) => {
                self.last_checkpoint = Some(now);
                self.checkpoint_reads = 0;
            }
            Err(error) => log::warn!("index checkpoint failed: {error}"),
        }
        if report_health && before != self.store.persistence() {
            self.emit_status();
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

    fn tempo_progress(&self) -> (u64, u64) {
        let Some(tempo) = &self.tempo else {
            return (0, 0);
        };
        let submitted = tempo.cursor as u64;
        let pending = self
            .analysis
            .as_ref()
            .map_or(0, |analysis| analysis.background_pending());
        (tempo.files.len() as u64, submitted.saturating_sub(pending))
    }

    fn emit_status(&self) {
        let (tempo_total, tempo_completed) = self.tempo_progress();
        self.sink.emit(AdapterEvent::IndexStatusChanged {
            status: IndexStatus {
                root: self.root.clone().unwrap_or_default(),
                generation: self.generation,
                coverage: self.coverage,
                persistence: self.store.persistence(),
                directories: self.progress.directories,
                files: self.progress.files,
                errors: self.progress.errors + u64::from(self.reindex_clear_failed),
                skipped: self.progress.skipped,
                tempo_running: self.tempo.is_some(),
                tempo_total,
                tempo_completed,
            },
        });
    }
}

impl Drop for IndexState {
    fn drop(&mut self) {
        if self.traversal.is_some() && self.coverage == ScanCoverage::Building {
            self.persist_checkpoint(true, false);
        }
    }
}

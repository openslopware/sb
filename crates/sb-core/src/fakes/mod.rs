//! In-memory implementations of every port and provider role (feature `fakes`).
//!
//! Every fake is a cheap `Clone` handle over shared state: keep one clone in the test to script
//! behaviour and inspect recorded calls, and hand another (boxed) to the code under test.
//!
//! Fakes that report through events take an [`EventSink`] and emit synchronously inside the
//! port call when a reply is scripted, so the event is queued before the call returns and shows
//! up on the next `tick`. Tests can also emit any event themselves through their own clone of
//! the sink.

mod demo;

pub use demo::DemoApp;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::analysis::{
    Analyzer, AnalyzerFactory, AudioProps, AudioSpec, BlockSink, CancelToken, Channels,
    DecodeError, Decoder, Facet, FacetFile, FacetKey, FacetKind, FacetStore, FileAnalyzer,
    Priority, Provenance, ProviderInfo,
};
use crate::event::{AdapterEvent, DirEntry, EntryTimes, EventSink};
use crate::index::{
    IndexPersistence, IndexSearchHit, IndexSearchQuery, IndexSearchResults, IndexSnapshotStore,
    IndexStatus, IndexStoreError, LibrarySnapshot, ScanCheckpoint, ScanCoverage, StoredIndex,
};
use crate::pcm::Pcm;
use crate::ports::{
    Analysis, Clock, ExportJob, ExportReport, Exporter, Library, LiveInput, OutputDevices,
    OutputTarget, OwnSyncState, Player, ScrubFeel, SettingsStore, ShelfStore, StoreError,
    SyncPeers,
};
use crate::search::find as find_match;
use crate::settings::Settings;
use crate::shelf::ShelfSet;
use crate::signals::Signal;
use crate::state::{StateKey, StateStore};
use crate::timeline::{Frame, Region};
use crate::view::EntryKind;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Scriptable in-memory [`IndexSnapshotStore`] for adapter and restart tests.
#[derive(Clone, Default)]
pub struct FakeIndexSnapshotStore {
    state: Arc<Mutex<FakeIndexState>>,
}

#[derive(Default)]
struct FakeIndexState {
    stored: StoredIndex,
    generation: u64,
    persistence: IndexPersistence,
    fail_load: bool,
    fail_writes: bool,
    checkpoints: Vec<ScanCheckpoint>,
    publications: Vec<LibrarySnapshot>,
    facets: HashMap<FacetFile, HashMap<FacetKey, Facet>>,
    facets_invalidated: bool,
}

fn active_generation(state: &FakeIndexState) -> u64 {
    state
        .stored
        .active
        .as_ref()
        .map_or(0, |active| active.generation)
}

fn checkpoint_generation(state: &FakeIndexState) -> u64 {
    state
        .stored
        .checkpoint
        .as_ref()
        .map_or(0, |checkpoint| checkpoint.generation)
}

fn replacement_is_stale(state: &FakeIndexState, generation: u64) -> bool {
    let active = active_generation(state);
    let checkpoint = checkpoint_generation(state);
    let floor = state.generation.max(active).max(checkpoint);
    let matching_building = state.stored.checkpoint.as_ref().is_some_and(|checkpoint| {
        checkpoint.generation == generation && checkpoint.coverage == ScanCoverage::Building
    });
    let matching_terminal = state
        .stored
        .checkpoint
        .as_ref()
        .is_some_and(|checkpoint| checkpoint.generation == generation)
        && !matching_building;
    generation < floor
        || generation <= active
        || matching_terminal
        || (generation == state.generation && !matching_building)
}

impl FakeIndexSnapshotStore {
    pub fn seed(&self, stored: StoredIndex) {
        let mut state = lock(&self.state);
        state.generation = stored
            .active
            .as_ref()
            .map(|value| value.generation)
            .into_iter()
            .chain(stored.checkpoint.as_ref().map(|value| value.generation))
            .max()
            .unwrap_or(0);
        state.stored = stored;
    }

    pub fn stored(&self) -> StoredIndex {
        lock(&self.state).stored.clone()
    }

    pub fn checkpoints(&self) -> Vec<ScanCheckpoint> {
        lock(&self.state).checkpoints.clone()
    }

    pub fn publications(&self) -> Vec<LibrarySnapshot> {
        lock(&self.state).publications.clone()
    }

    pub fn set_persistence(&self, persistence: IndexPersistence) {
        lock(&self.state).persistence = persistence;
    }

    pub fn set_failures(&self, load: bool, writes: bool) {
        let mut state = lock(&self.state);
        state.fail_load = load;
        state.fail_writes = writes;
    }
}

impl FacetStore for FakeIndexSnapshotStore {
    fn get(&self, file: &FacetFile, key: &FacetKey) -> Result<Option<Facet>, IndexStoreError> {
        let state = lock(&self.state);
        if state.fail_load {
            return Err(IndexStoreError::Unavailable("scripted load failure".into()));
        }
        if state.facets_invalidated {
            return Ok(None);
        }
        Ok(state
            .facets
            .get(file)
            .and_then(|facets| facets.get(key))
            .cloned())
    }

    fn put(&self, file: &FacetFile, key: FacetKey, facet: Facet) -> Result<(), IndexStoreError> {
        let mut state = lock(&self.state);
        if state.fail_writes {
            return Err(IndexStoreError::Unavailable(
                "scripted write failure".into(),
            ));
        }
        state
            .facets
            .entry(file.clone())
            .or_default()
            .insert(key, facet);
        Ok(())
    }

    fn clear(&self) -> Result<(), IndexStoreError> {
        let mut state = lock(&self.state);
        state.facets_invalidated = true;
        if state.fail_writes {
            return Err(IndexStoreError::Unavailable(
                "scripted write failure".into(),
            ));
        }
        state.facets.clear();
        state.facets_invalidated = false;
        Ok(())
    }

    fn retain(&self, present: &HashSet<PathBuf>) -> Result<(), IndexStoreError> {
        let mut state = lock(&self.state);
        if state.fail_writes {
            return Err(IndexStoreError::Unavailable(
                "scripted write failure".into(),
            ));
        }
        state.facets.retain(|file, _| present.contains(&file.path));
        Ok(())
    }
}

impl IndexSnapshotStore for FakeIndexSnapshotStore {
    fn generation(&self) -> u64 {
        lock(&self.state).generation
    }

    fn resume_generation(&self) -> Option<u64> {
        let state = lock(&self.state);
        state.stored.checkpoint.as_ref().and_then(|checkpoint| {
            (checkpoint.coverage == ScanCoverage::Building
                && checkpoint.generation == state.generation
                && checkpoint.generation > active_generation(&state))
            .then_some(checkpoint.generation)
        })
    }

    fn persistence(&self) -> IndexPersistence {
        lock(&self.state).persistence
    }

    fn load(&self) -> Result<StoredIndex, IndexStoreError> {
        let state = lock(&self.state);
        if state.fail_load {
            return Err(IndexStoreError::Unavailable("scripted load failure".into()));
        }
        Ok(state.stored.clone())
    }

    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), IndexStoreError> {
        value.validate()?;
        let mut state = lock(&self.state);
        if state.fail_writes {
            return Err(IndexStoreError::Unavailable(
                "scripted write failure".into(),
            ));
        }
        if replacement_is_stale(&state, value.generation) {
            return Ok(());
        }
        state.generation = state.generation.max(value.generation);
        state.stored.checkpoint = Some(value.clone());
        state.checkpoints.push(value.clone());
        Ok(())
    }

    fn publish(&self, value: &LibrarySnapshot) -> Result<(), IndexStoreError> {
        value.validate()?;
        let mut state = lock(&self.state);
        if state.fail_writes {
            return Err(IndexStoreError::Unavailable(
                "scripted write failure".into(),
            ));
        }
        if replacement_is_stale(&state, value.generation) {
            return Ok(());
        }
        state.generation = state.generation.max(value.generation);
        state.stored.active = Some(value.clone());
        state.stored.checkpoint = None;
        state.publications.push(value.clone());
        Ok(())
    }
}

/// A listing, scan or search reply held by [`FakeLibrary::set_hold_replies`].
#[derive(Clone, Debug, PartialEq)]
pub enum PendingLibraryReply {
    DirListed {
        dir: PathBuf,
        result: Result<Vec<DirEntry>, String>,
    },
    Scan {
        root: PathBuf,
        statuses: Vec<IndexStatus>,
    },
    Searched {
        results: IndexSearchResults,
    },
}

/// `Library` over an in-memory tree. Replies are immediate by default; an unknown directory yields
/// `Err("no such directory")`. Holding replies lets tests release listings, scans and searches in
/// any order. Unscripted searches answer from the in-memory tree with the shared matcher.
#[derive(Clone)]
pub struct FakeLibrary {
    sink: EventSink,
    state: Arc<Mutex<LibraryState>>,
}

#[derive(Default)]
struct LibraryState {
    dirs: HashMap<PathBuf, Result<Vec<DirEntry>, String>>,
    requests: Vec<PathBuf>,
    scan_requests: Vec<PathBuf>,
    scan_scripts: HashMap<PathBuf, VecDeque<Vec<IndexStatus>>>,
    generation: u64,
    scan_disabled: bool,
    search_requests: Vec<IndexSearchQuery>,
    search_scripts: HashMap<PathBuf, VecDeque<IndexSearchResults>>,
    search_disabled: bool,
    hold_replies: bool,
    pending: Vec<PendingLibraryReply>,
}

impl FakeLibrary {
    pub fn new(sink: EventSink) -> Self {
        Self {
            sink,
            state: Arc::default(),
        }
    }

    /// Builds the tree from file paths relative to `root` (e.g. `"drums/kicks/kick_01.wav"`);
    /// intermediate directories are created. Listings put directories first, then files, each
    /// sorted by lowercase name (plain, not natural, order).
    pub fn with_files(sink: EventSink, root: &Path, files: &[&str]) -> Self {
        let library = Self::new(sink);
        let mut tree: HashMap<PathBuf, Vec<DirEntry>> = HashMap::new();
        tree.entry(root.to_path_buf()).or_default();
        for file in files {
            let path = root.join(file);
            let mut child = path.clone();
            let mut kind = EntryKind::File;
            while let Some(parent) = child.parent().filter(|_| child != root) {
                let entries = tree.entry(parent.to_path_buf()).or_default();
                if !entries.iter().any(|e| e.path == child) {
                    entries.push(entry(&child, kind));
                }
                child = parent.to_path_buf();
                kind = EntryKind::Dir;
            }
        }
        for (dir, mut entries) in tree {
            entries.sort_by_key(|e| (e.kind == EntryKind::File, e.name.to_lowercase()));
            library.insert_dir(dir, entries);
        }
        library
    }

    pub fn insert_dir(&self, dir: impl Into<PathBuf>, entries: Vec<DirEntry>) {
        lock(&self.state).dirs.insert(dir.into(), Ok(entries));
    }

    /// Adds an empty directory to its parent's listing as well as to the fake filesystem.
    pub fn insert_empty_dir(&self, dir: impl Into<PathBuf>) {
        let dir = dir.into();
        let mut state = lock(&self.state);
        state.dirs.insert(dir.clone(), Ok(Vec::new()));
        let Some(parent) = dir.parent() else {
            return;
        };
        let entries = state
            .dirs
            .entry(parent.to_path_buf())
            .or_insert_with(|| Ok(Vec::new()));
        if let Ok(entries) = entries
            && !entries.iter().any(|entry| entry.path == dir)
        {
            entries.push(entry(&dir, EntryKind::Dir));
            entries.sort_by_key(|entry| (entry.kind == EntryKind::File, entry.name.to_lowercase()));
        }
    }

    pub fn insert_error(&self, dir: impl Into<PathBuf>, message: impl Into<String>) {
        lock(&self.state)
            .dirs
            .insert(dir.into(), Err(message.into()));
    }

    /// Every `list` call, in order.
    pub fn requests(&self) -> Vec<PathBuf> {
        lock(&self.state).requests.clone()
    }

    /// Every `scan` call, including calls rejected by [`FakeLibrary::set_scan_enabled`].
    pub fn scan_requests(&self) -> Vec<PathBuf> {
        lock(&self.state).scan_requests.clone()
    }

    /// Scripts the statuses emitted by the next scan of `root`. Scripts are consumed in order.
    /// The fake overwrites every status's root and assigns one fresh generation per accepted scan,
    /// shared by all statuses in that scan. An empty script leaves the scan ongoing without an
    /// initial event, and a nonterminal last status likewise leaves it ongoing; tests can emit a
    /// later terminal status through their own sink.
    pub fn script_scan(
        &self,
        root: impl Into<PathBuf>,
        statuses: impl IntoIterator<Item = IndexStatus>,
    ) {
        lock(&self.state)
            .scan_scripts
            .entry(root.into())
            .or_default()
            .push_back(statuses.into_iter().collect());
    }

    /// Controls whether `scan` accepts work. Disabled scans return `false` and emit nothing.
    pub fn set_scan_enabled(&self, enabled: bool) {
        lock(&self.state).scan_disabled = !enabled;
    }

    /// Every `search` call, including calls rejected by [`FakeLibrary::set_search_enabled`].
    pub fn search_requests(&self) -> Vec<IndexSearchQuery> {
        lock(&self.state).search_requests.clone()
    }

    /// Scripts the results emitted by the next search of `root`. Scripts are consumed in order
    /// and emitted verbatim, so tests can script stale query ids or generations. Without a
    /// script the fake answers from its in-memory tree (see [`Library::search`]).
    pub fn script_search(&self, root: impl Into<PathBuf>, results: IndexSearchResults) {
        lock(&self.state)
            .search_scripts
            .entry(root.into())
            .or_default()
            .push_back(results);
    }

    /// Controls whether `search` accepts work. Disabled searches return `false` and emit nothing.
    pub fn set_search_enabled(&self, enabled: bool) {
        lock(&self.state).search_disabled = !enabled;
    }

    /// Holds subsequent listing and scan replies instead of emitting them immediately.
    pub fn set_hold_replies(&self, hold: bool) {
        lock(&self.state).hold_replies = hold;
    }

    /// Replies currently held, in request order.
    pub fn pending(&self) -> Vec<PendingLibraryReply> {
        lock(&self.state).pending.clone()
    }

    /// Releases one held reply by its index in [`FakeLibrary::pending`].
    pub fn release(&self, index: usize) {
        let reply = {
            let mut state = lock(&self.state);
            assert!(
                index < state.pending.len(),
                "pending reply index {index} out of range"
            );
            state.pending.remove(index)
        };
        emit_pending(&self.sink, reply);
    }

    /// Releases every held reply in request order.
    pub fn release_all(&self) {
        loop {
            let reply = {
                let mut state = lock(&self.state);
                if state.pending.is_empty() {
                    None
                } else {
                    Some(state.pending.remove(0))
                }
            };
            match reply {
                Some(reply) => emit_pending(&self.sink, reply),
                None => break,
            }
        }
    }

    fn emit(&self, reply: PendingLibraryReply) {
        let mut state = lock(&self.state);
        if state.hold_replies {
            state.pending.push(reply);
            return;
        }
        drop(state);
        emit_pending(&self.sink, reply);
    }
}

fn entry(path: &Path, kind: EntryKind) -> DirEntry {
    DirEntry {
        path: path.to_path_buf(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        kind,
        times: EntryTimes::default(),
    }
}

fn emit_pending(sink: &EventSink, reply: PendingLibraryReply) {
    match reply {
        PendingLibraryReply::DirListed { dir, result } => {
            sink.emit(AdapterEvent::DirListed { dir, result });
        }
        PendingLibraryReply::Scan { statuses, .. } => {
            for status in statuses {
                sink.emit(AdapterEvent::IndexStatusChanged { status });
            }
        }
        PendingLibraryReply::Searched { results } => {
            sink.emit(AdapterEvent::IndexSearched { results });
        }
    }
}

impl Library for FakeLibrary {
    fn list(&self, dir: &Path) {
        let reply = {
            let mut state = lock(&self.state);
            state.requests.push(dir.to_path_buf());
            let result = state
                .dirs
                .get(dir)
                .cloned()
                .unwrap_or_else(|| Err("no such directory".into()));
            PendingLibraryReply::DirListed {
                dir: dir.to_path_buf(),
                result,
            }
        };
        self.emit(reply);
    }

    fn scan(&self, root: &Path) -> bool {
        let reply = {
            let mut state = lock(&self.state);
            state.scan_requests.push(root.to_path_buf());
            if state.scan_disabled {
                return false;
            }
            state.generation += 1;
            let generation = state.generation;
            let scripted = state
                .scan_scripts
                .get_mut(root)
                .and_then(|scripts| scripts.pop_front());
            let statuses = match scripted {
                Some(statuses) => statuses
                    .into_iter()
                    .map(|mut status| {
                        status.root = root.to_path_buf();
                        status.generation = generation;
                        status
                    })
                    .collect(),
                None => {
                    let mut directories = 0;
                    let mut files = 0;
                    let mut errors = u64::from(!state.dirs.contains_key(root));
                    let mut skipped = 0;
                    for (dir, result) in state.dirs.iter().filter(|(dir, _)| dir.starts_with(root))
                    {
                        directories += 1;
                        match result {
                            Ok(entries) => {
                                files += entries
                                    .iter()
                                    .filter(|entry| entry.kind == EntryKind::File)
                                    .count() as u64;
                            }
                            // Soft-fail mirrors the real adapter: only the root's own failure
                            // degrades coverage; unreadable subdirectories are skips.
                            Err(_) if dir == root => errors += 1,
                            Err(_) => skipped += 1,
                        }
                    }
                    vec![IndexStatus {
                        root: root.to_path_buf(),
                        generation,
                        coverage: if errors == 0 {
                            ScanCoverage::Complete
                        } else {
                            ScanCoverage::Degraded
                        },
                        persistence: IndexPersistence::Volatile,
                        directories,
                        files,
                        errors,
                        skipped,
                        tempo_running: false,
                        tempo_total: 0,
                        tempo_completed: 0,
                    }]
                }
            };
            PendingLibraryReply::Scan {
                root: root.to_path_buf(),
                statuses,
            }
        };
        self.emit(reply);
        true
    }

    fn search(&self, query: IndexSearchQuery) -> bool {
        let reply = {
            let mut state = lock(&self.state);
            state.search_requests.push(query.clone());
            if state.search_disabled {
                return false;
            }
            let scripted = state
                .search_scripts
                .get_mut(&query.root)
                .and_then(|scripts| scripts.pop_front());
            let results = match scripted {
                Some(results) => results,
                None => default_search_results(&state.dirs, &query),
            };
            PendingLibraryReply::Searched { results }
        };
        self.emit(reply);
        true
    }
}

/// Unscripted `FakeLibrary` search: matches entry names under `query.root` with the shared
/// matcher, directories first then case-insensitive name and path (a total, deterministic
/// order), bounded to `query.limit`. The root itself is never a hit, and an empty term matches
/// nothing. Results carry the query's identity.
fn default_search_results(
    dirs: &HashMap<PathBuf, Result<Vec<DirEntry>, String>>,
    query: &IndexSearchQuery,
) -> IndexSearchResults {
    let mut hits: Vec<IndexSearchHit> = Vec::new();
    if !query.term.is_empty() {
        for (dir, result) in dirs {
            if !dir.starts_with(&query.root) {
                continue;
            }
            let Ok(entries) = result else {
                continue;
            };
            for entry in entries {
                let Some(matched) = find_match(&entry.name, &query.term) else {
                    continue;
                };
                hits.push(IndexSearchHit {
                    path: entry.path.clone(),
                    name: entry.name.clone(),
                    kind: entry.kind,
                    matched,
                });
            }
        }
    }
    hits.sort_by(|a, b| {
        (a.kind != EntryKind::Dir)
            .cmp(&(b.kind != EntryKind::Dir))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
    let truncated = hits.len() > query.limit.get();
    hits.truncate(query.limit.get());
    IndexSearchResults {
        root: query.root.clone(),
        generation: query.generation,
        query_id: query.query_id,
        hits,
        truncated,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlayerCall {
    Load {
        path: PathBuf,
        play: bool,
    },
    Play,
    Pause,
    Stop,
    Seek(Frame),
    SetLoop(Option<Region>),
    Hold {
        region: Region,
        from: Frame,
        crossfade: u64,
    },
    Release,
    Scrub {
        target: Frame,
        velocity: f32,
        feel: ScrubFeel,
    },
    ScrubEnd(Duration),
    SetRate(f32),
}

/// What [`FakePlayer`] emits when a file is loaded.
#[derive(Clone, Debug, PartialEq)]
pub enum LoadReply {
    /// Emit nothing; the test emits `Loaded` or `PlayerError` itself.
    Silent,
    Loaded {
        frames: Option<u64>,
        sample_rate: u32,
    },
    Error(String),
}

/// `Player` that records calls. `position()` is scripted: `load` and `stop` set it to frame 0,
/// `seek` and `release` to the target (unclamped), and [`FakePlayer::set_position`] to anything. `pcm()` is
/// whatever [`FakePlayer::set_pcm`] last set; no call changes it.
#[derive(Clone)]
pub struct FakePlayer {
    sink: EventSink,
    state: Arc<Mutex<PlayerState>>,
}

struct PlayerState {
    calls: Vec<PlayerCall>,
    position: Option<Frame>,
    pcm: Option<Pcm>,
    output_latency: Duration,
    default_reply: LoadReply,
    replies: HashMap<PathBuf, LoadReply>,
}

impl FakePlayer {
    /// Replies `LoadReply::Silent` until scripted otherwise.
    pub fn new(sink: EventSink) -> Self {
        Self {
            sink,
            state: Arc::new(Mutex::new(PlayerState {
                calls: Vec::new(),
                position: None,
                pcm: None,
                output_latency: Duration::ZERO,
                default_reply: LoadReply::Silent,
                replies: HashMap::new(),
            })),
        }
    }

    /// The reply for every path without a per-path reply.
    pub fn set_load_reply(&self, reply: LoadReply) {
        lock(&self.state).default_reply = reply;
    }

    pub fn set_load_reply_for(&self, path: impl Into<PathBuf>, reply: LoadReply) {
        lock(&self.state).replies.insert(path.into(), reply);
    }

    pub fn set_position(&self, position: Option<Frame>) {
        lock(&self.state).position = position;
    }

    pub fn set_pcm(&self, pcm: Option<Pcm>) {
        lock(&self.state).pcm = pcm;
    }

    /// Scripts the latency [`Player::output_latency`] reports (ADR-0053); zero until set.
    pub fn set_output_latency(&self, latency: Duration) {
        lock(&self.state).output_latency = latency;
    }

    pub fn calls(&self) -> Vec<PlayerCall> {
        lock(&self.state).calls.clone()
    }

    /// Returns and clears the recorded calls.
    pub fn take_calls(&self) -> Vec<PlayerCall> {
        std::mem::take(&mut lock(&self.state).calls)
    }

    fn record(&self, call: PlayerCall) -> MutexGuard<'_, PlayerState> {
        let mut state = lock(&self.state);
        state.calls.push(call);
        state
    }
}

impl Player for FakePlayer {
    fn load(&mut self, path: &Path, play: bool) {
        let reply = {
            let mut state = self.record(PlayerCall::Load {
                path: path.to_path_buf(),
                play,
            });
            state.position = Some(Frame(0));
            state
                .replies
                .get(path)
                .unwrap_or(&state.default_reply)
                .clone()
        };
        let path = path.to_path_buf();
        match reply {
            LoadReply::Silent => {}
            LoadReply::Loaded {
                frames,
                sample_rate,
            } => self.sink.emit(AdapterEvent::Loaded {
                path,
                frames,
                sample_rate,
            }),
            LoadReply::Error(message) => {
                self.sink.emit(AdapterEvent::PlayerError { path, message })
            }
        }
    }

    fn play(&mut self) {
        drop(self.record(PlayerCall::Play));
    }

    fn pause(&mut self) {
        drop(self.record(PlayerCall::Pause));
    }

    fn stop(&mut self) {
        self.record(PlayerCall::Stop).position = Some(Frame(0));
    }

    fn seek(&mut self, to: Frame) {
        self.record(PlayerCall::Seek(to)).position = Some(to);
    }

    fn set_loop(&mut self, region: Option<Region>) {
        drop(self.record(PlayerCall::SetLoop(region)));
    }

    fn hold(&mut self, region: Region, from: Frame, crossfade: u64) {
        drop(self.record(PlayerCall::Hold {
            region,
            from,
            crossfade,
        }));
    }

    fn release(&mut self) {
        drop(self.record(PlayerCall::Release));
    }

    fn scrub(&mut self, target: Frame, velocity: f32, feel: ScrubFeel) {
        drop(self.record(PlayerCall::Scrub {
            target,
            velocity,
            feel,
        }));
    }

    fn scrub_end(&mut self, spin_up: Duration) {
        drop(self.record(PlayerCall::ScrubEnd(spin_up)));
    }

    fn set_rate(&mut self, rate: f32) {
        drop(self.record(PlayerCall::SetRate(rate)));
    }

    fn position(&self) -> Option<Frame> {
        lock(&self.state).position
    }

    fn output_latency(&self) -> Duration {
        lock(&self.state).output_latency
    }

    fn pcm(&self) -> Option<Pcm> {
        lock(&self.state).pcm.clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveInputCall {
    Start,
    Stop,
}

/// `LiveInput` that records calls. It emits nothing by itself: tests emit
/// `LiveInputLevel` / `LiveInputTempo` / `LiveInputError` through their own sink clone.
#[derive(Clone)]
pub struct FakeLiveInput {
    state: Arc<Mutex<LiveInputState>>,
}

struct LiveInputState {
    calls: Vec<LiveInputCall>,
}

impl FakeLiveInput {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(LiveInputState { calls: Vec::new() })),
        }
    }

    pub fn calls(&self) -> Vec<LiveInputCall> {
        lock(&self.state).calls.clone()
    }

    /// Returns and clears the recorded calls.
    pub fn take_calls(&self) -> Vec<LiveInputCall> {
        std::mem::take(&mut lock(&self.state).calls)
    }
}

impl Default for FakeLiveInput {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveInput for FakeLiveInput {
    fn start(&mut self) {
        lock(&self.state).calls.push(LiveInputCall::Start);
    }

    fn stop(&mut self) {
        lock(&self.state).calls.push(LiveInputCall::Stop);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputDevicesCall {
    Refresh,
    Select(Option<String>),
}

/// `OutputDevices` that records calls and answers `refresh` with a scripted target list
/// (ADR-0052). The list is emitted synchronously inside the call, so it is queued before
/// the call returns and shows up on the next `tick`. Tests can also emit
/// `OutputsListed` / `OutputError` themselves through their own sink clone.
#[derive(Clone)]
pub struct FakeOutputDevices {
    sink: EventSink,
    state: Arc<Mutex<OutputDevicesState>>,
}

struct OutputDevicesState {
    calls: Vec<OutputDevicesCall>,
    targets: Vec<OutputTarget>,
}

impl FakeOutputDevices {
    pub fn new(sink: EventSink) -> Self {
        Self {
            sink,
            state: Arc::new(Mutex::new(OutputDevicesState {
                calls: Vec::new(),
                targets: Vec::new(),
            })),
        }
    }

    /// Scripts the target list `refresh` answers with.
    pub fn set_targets(&self, targets: Vec<OutputTarget>) {
        lock(&self.state).targets = targets;
    }

    pub fn calls(&self) -> Vec<OutputDevicesCall> {
        lock(&self.state).calls.clone()
    }

    /// Returns and clears the recorded calls.
    pub fn take_calls(&self) -> Vec<OutputDevicesCall> {
        std::mem::take(&mut lock(&self.state).calls)
    }
}

impl OutputDevices for FakeOutputDevices {
    fn refresh(&self) {
        let targets = {
            let mut state = lock(&self.state);
            state.calls.push(OutputDevicesCall::Refresh);
            state.targets.clone()
        };
        self.sink.emit(AdapterEvent::OutputsListed { targets });
    }

    fn select(&mut self, target: Option<&str>) {
        lock(&self.state)
            .calls
            .push(OutputDevicesCall::Select(target.map(str::to_owned)));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SyncPeersCall {
    SetName(String),
    Follow(Option<String>),
    Publish(OwnSyncState),
}

/// `SyncPeers` that records calls (ADR-0053). The fake emits nothing on its own: tests
/// script peers by emitting `SyncPeerUpdated` / `SyncPeerLost` themselves through their own
/// sink clone, exactly like the output-selector tests do.
#[derive(Clone)]
pub struct FakeSyncPeers {
    id: String,
    name: String,
    calls: Arc<Mutex<Vec<SyncPeersCall>>>,
}

impl FakeSyncPeers {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn calls(&self) -> Vec<SyncPeersCall> {
        lock(&self.calls).clone()
    }

    /// Returns and clears the recorded calls.
    pub fn take_calls(&self) -> Vec<SyncPeersCall> {
        std::mem::take(&mut *lock(&self.calls))
    }
}

impl SyncPeers for FakeSyncPeers {
    fn own_id(&self) -> String {
        self.id.clone()
    }

    fn own_name(&self) -> String {
        self.name.clone()
    }

    fn set_name(&mut self, name: &str) {
        self.name = name.to_owned();
        lock(&self.calls).push(SyncPeersCall::SetName(name.to_owned()));
    }

    fn follow(&mut self, peer: Option<&str>) {
        lock(&self.calls).push(SyncPeersCall::Follow(peer.map(str::to_owned)));
    }

    fn publish(&mut self, own: OwnSyncState) {
        lock(&self.calls).push(SyncPeersCall::Publish(own));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnalysisRequest {
    pub path: PathBuf,
    pub kinds: Vec<FacetKind>,
    pub priority: Priority,
}

/// `Analysis` that records requests. For each requested kind with a scripted reply it emits
/// immediately one `FacetReady` per scripted provider (version `"1"`, the scripted confidence),
/// or one `FacetFailed`; unscripted kinds get no reply.
#[derive(Clone)]
pub struct FakeAnalysis {
    sink: EventSink,
    state: Arc<Mutex<AnalysisState>>,
}

#[derive(Default)]
struct AnalysisState {
    requests: Vec<AnalysisRequest>,
    cancel_background_calls: usize,
    background_busy: bool,
    background_pending: u64,
    /// `Ok` holds one `(provider, facet)` per `FacetReady`, in emit order.
    replies: HashMap<FacetKind, Result<Vec<(String, Facet)>, String>>,
}

impl FakeAnalysis {
    pub fn new(sink: EventSink) -> Self {
        Self {
            sink,
            state: Arc::default(),
        }
    }

    /// `Ok` replies from provider `"fake"`. Replaces an earlier script for `kind`.
    pub fn script(&self, kind: FacetKind, reply: Result<Facet, String>) {
        let reply = reply.map(|facet| vec![("fake".to_string(), facet)]);
        lock(&self.state).replies.insert(kind, reply);
    }

    /// One `FacetReady` per `(provider, facet)`, in order. Replaces an earlier script for `kind`.
    pub fn script_providers<'a>(
        &self,
        kind: FacetKind,
        readings: impl IntoIterator<Item = (&'a str, Facet)>,
    ) {
        let readings = readings
            .into_iter()
            .map(|(provider, facet)| (provider.to_string(), facet))
            .collect();
        lock(&self.state).replies.insert(kind, Ok(readings));
    }

    pub fn requests(&self) -> Vec<AnalysisRequest> {
        lock(&self.state).requests.clone()
    }

    pub fn cancel_background_calls(&self) -> usize {
        lock(&self.state).cancel_background_calls
    }

    /// Controls the background-idle gate independently of the progress count and scripted replies.
    pub fn set_background_busy(&self, busy: bool) {
        lock(&self.state).background_busy = busy;
    }

    /// Controls the queued/running progress count independently of the idle gate and scripted replies.
    pub fn set_background_pending(&self, pending: u64) {
        lock(&self.state).background_pending = pending;
    }
}

impl Analysis for FakeAnalysis {
    fn request(&self, path: &Path, kinds: &[FacetKind], priority: Priority) {
        let replies: Vec<_> = {
            let mut state = lock(&self.state);
            state.requests.push(AnalysisRequest {
                path: path.to_path_buf(),
                kinds: kinds.to_vec(),
                priority,
            });
            kinds
                .iter()
                .filter_map(|k| state.replies.get(k).map(|r| (*k, r.clone())))
                .collect()
        };
        for (kind, reply) in replies {
            match reply {
                Ok(readings) => {
                    for (provider, facet) in readings {
                        self.sink.emit(AdapterEvent::FacetReady {
                            path: path.to_path_buf(),
                            value: facet.value,
                            provenance: Provenance {
                                provider,
                                version: "1".into(),
                                confidence: facet.confidence,
                            },
                            priority,
                        });
                    }
                }
                Err(message) => self.sink.emit(AdapterEvent::FacetFailed {
                    path: path.to_path_buf(),
                    kind,
                    message,
                }),
            }
        }
    }

    fn cancel_background(&self) {
        lock(&self.state).cancel_background_calls += 1;
    }

    fn background_idle(&self) -> bool {
        let state = lock(&self.state);
        !state.background_busy && state.background_pending == 0
    }

    fn background_pending(&self) -> u64 {
        lock(&self.state).background_pending
    }
}

/// What [`FakeDecoder`] does for a path.
#[derive(Clone, Debug)]
pub enum DecodeScript {
    /// Decode this signal; `props()` of the signal are reported as the source properties.
    Audio(Signal),
    Fail(DecodeError),
    /// Block until the cancel token is set, then return `Err(Cancelled)`. For supersede tests.
    HangUntilCancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodeCall {
    pub path: PathBuf,
    pub specs: Vec<AudioSpec>,
    pub range: Option<Region>,
}

/// `Decoder` over scripted in-memory signals. `can_decode` is true for scripted paths only.
///
/// Honours every `Decoder` guarantee: one stream per spec, `Channels::Mono` downmix,
/// nearest-neighbour resampling for `rate: Some(_)`, `range` in source frames, and the cancel
/// token between blocks (`block_frames` source frames per block, default 1024).
#[derive(Clone)]
pub struct FakeDecoder {
    info: ProviderInfo,
    block_frames: usize,
    state: Arc<Mutex<DecoderState>>,
}

#[derive(Default)]
struct DecoderState {
    files: HashMap<PathBuf, DecodeScript>,
    calls: Vec<DecodeCall>,
}

impl FakeDecoder {
    pub fn new(id: &str) -> Self {
        Self {
            info: ProviderInfo {
                id: id.into(),
                version: "1".into(),
                produces: Vec::new(),
                cost: crate::Cost::Moderate,
            },
            block_frames: 1024,
            state: Arc::default(),
        }
    }

    pub fn with_block_frames(mut self, block_frames: usize) -> Self {
        assert!(block_frames > 0);
        self.block_frames = block_frames;
        self
    }

    pub fn insert(&self, path: impl Into<PathBuf>, script: DecodeScript) {
        lock(&self.state).files.insert(path.into(), script);
    }

    pub fn calls(&self) -> Vec<DecodeCall> {
        lock(&self.state).calls.clone()
    }
}

/// `signal` reshaped per `spec`: downmixed and/or nearest-neighbour resampled.
fn reshape(signal: &Signal, spec: &AudioSpec) -> Signal {
    let mut out = match spec.channels {
        Channels::Mono => signal.to_mono(),
        Channels::Native => signal.clone(),
    };
    if let Some(rate) = spec.rate.filter(|&r| r != signal.sample_rate) {
        let ch = usize::from(out.channels);
        let frames = out.frames() * u64::from(rate) / u64::from(signal.sample_rate);
        out.samples = (0..frames)
            .flat_map(|i| {
                let src = (i * u64::from(signal.sample_rate) / u64::from(rate)) as usize;
                out.samples[src * ch..(src + 1) * ch].to_vec()
            })
            .collect();
        out.sample_rate = rate;
    }
    out
}

impl Decoder for FakeDecoder {
    fn info(&self) -> ProviderInfo {
        self.info.clone()
    }

    fn can_decode(&self, path: &Path) -> bool {
        lock(&self.state).files.contains_key(path)
    }

    fn decode(
        &self,
        path: &Path,
        specs: &[AudioSpec],
        range: Option<Region>,
        sink: &mut dyn BlockSink,
        cancel: &CancelToken,
    ) -> Result<AudioProps, DecodeError> {
        let script = {
            let mut state = lock(&self.state);
            state.calls.push(DecodeCall {
                path: path.to_path_buf(),
                specs: specs.to_vec(),
                range,
            });
            state.files.get(path).cloned()
        };
        let signal = match script {
            None => return Err(DecodeError::Unsupported(path.display().to_string())),
            Some(DecodeScript::Fail(err)) => return Err(err),
            Some(DecodeScript::HangUntilCancelled) => {
                while !cancel.is_cancelled() {
                    thread::sleep(Duration::from_millis(1));
                }
                return Err(DecodeError::Cancelled);
            }
            Some(DecodeScript::Audio(signal)) => signal,
        };
        let props = signal.props();
        sink.begin(&props);
        let total = signal.frames();
        let (start, end) = range.map_or((0, total), |r| {
            (r.start().0.min(total), r.end().0.min(total))
        });
        let ch = usize::from(signal.channels);
        let ranged = Signal {
            samples: signal.samples[start as usize * ch..end as usize * ch].to_vec(),
            ..signal
        };
        let streams: Vec<Signal> = specs.iter().map(|spec| reshape(&ranged, spec)).collect();
        let mut offset = 0u64;
        while offset < ranged.frames() {
            if cancel.is_cancelled() {
                return Err(DecodeError::Cancelled);
            }
            let next = (offset + self.block_frames as u64).min(ranged.frames());
            for (index, stream) in streams.iter().enumerate() {
                let ratio = |f: u64| f * stream.frames() / ranged.frames();
                let sch = usize::from(stream.channels);
                let block =
                    &stream.samples[ratio(offset) as usize * sch..ratio(next) as usize * sch];
                if !block.is_empty() {
                    sink.block(index, block);
                }
            }
            offset = next;
        }
        Ok(props)
    }
}

/// `AnalyzerFactory` whose analyzers count the frames they receive and finish with a scripted
/// result. Useful for planner tests; the analyzers do no DSP.
#[derive(Clone)]
pub struct FakeAnalyzerFactory {
    info: ProviderInfo,
    kind: FacetKind,
    input: AudioSpec,
    result: Result<Facet, String>,
    frames_seen: Arc<Mutex<Vec<u64>>>,
}

impl FakeAnalyzerFactory {
    /// `info.produces` is `[kind]`.
    pub fn new(id: &str, kind: FacetKind, input: AudioSpec, result: Result<Facet, String>) -> Self {
        Self {
            info: ProviderInfo {
                id: id.into(),
                version: "1".into(),
                produces: vec![kind],
                cost: crate::Cost::Moderate,
            },
            kind,
            input,
            result,
            frames_seen: Arc::default(),
        }
    }

    /// `Cost::Moderate` unless set here.
    pub fn with_cost(mut self, cost: crate::Cost) -> Self {
        self.info.cost = cost;
        self
    }

    /// Frames each finished analyzer received, one entry per `finish` call.
    pub fn frames_seen(&self) -> Vec<u64> {
        lock(&self.frames_seen).clone()
    }
}

impl AnalyzerFactory for FakeAnalyzerFactory {
    fn info(&self) -> ProviderInfo {
        self.info.clone()
    }

    fn create(&self) -> Box<dyn Analyzer> {
        Box::new(FakeAnalyzer {
            factory: self.clone(),
            channels: 1,
            frames: 0,
        })
    }
}

struct FakeAnalyzer {
    factory: FakeAnalyzerFactory,
    channels: usize,
    frames: u64,
}

impl Analyzer for FakeAnalyzer {
    fn kind(&self) -> FacetKind {
        self.factory.kind
    }

    fn input(&self) -> AudioSpec {
        self.factory.input
    }

    fn begin(&mut self, props: &AudioProps) {
        self.channels = match self.factory.input.channels {
            Channels::Mono => 1,
            Channels::Native => usize::from(props.channels),
        };
    }

    fn process(&mut self, block: &[f32]) {
        self.frames += (block.len() / self.channels) as u64;
    }

    fn finish(&mut self) -> Result<Facet, String> {
        lock(&self.factory.frames_seen).push(self.frames);
        self.factory.result.clone()
    }
}

/// `FileAnalyzer` with one scripted result for every path; records the paths it analysed.
#[derive(Clone)]
pub struct FakeFileAnalyzer {
    info: ProviderInfo,
    result: Result<Vec<Facet>, String>,
    calls: Arc<Mutex<Vec<PathBuf>>>,
}

impl FakeFileAnalyzer {
    pub fn new(info: ProviderInfo, result: Result<Vec<Facet>, String>) -> Self {
        Self {
            info,
            result,
            calls: Arc::default(),
        }
    }

    pub fn calls(&self) -> Vec<PathBuf> {
        lock(&self.calls).clone()
    }
}

impl FileAnalyzer for FakeFileAnalyzer {
    fn info(&self) -> ProviderInfo {
        self.info.clone()
    }

    fn analyze(&self, path: &Path, _cancel: &CancelToken) -> Result<Vec<Facet>, String> {
        lock(&self.calls).push(path.to_path_buf());
        self.result.clone()
    }
}

/// `Exporter` that records jobs. With auto-complete on, each job immediately emits one
/// `ExportProgress { done: total, total }` and an `ExportDone` reporting every item copied.
#[derive(Clone)]
pub struct FakeExporter {
    sink: EventSink,
    state: Arc<Mutex<(Vec<ExportJob>, bool)>>,
}

impl FakeExporter {
    pub fn new(sink: EventSink) -> Self {
        Self {
            sink,
            state: Arc::default(),
        }
    }

    pub fn set_auto_complete(&self, on: bool) {
        lock(&self.state).1 = on;
    }

    pub fn jobs(&self) -> Vec<ExportJob> {
        lock(&self.state).0.clone()
    }
}

impl Exporter for FakeExporter {
    fn export(&self, job: ExportJob) {
        let auto = {
            let mut state = lock(&self.state);
            state.0.push(job.clone());
            state.1
        };
        if auto {
            let total = job.items.len();
            self.sink.emit(AdapterEvent::ExportProgress {
                shelf: job.shelf.clone(),
                done: total,
                total,
            });
            self.sink.emit(AdapterEvent::ExportDone {
                shelf: job.shelf,
                report: ExportReport {
                    copied: total,
                    ..ExportReport::default()
                },
            });
        }
    }
}

/// In-memory store for shelves ([`MemShelfStore`]) or settings ([`MemSettingsStore`]).
#[derive(Clone)]
pub struct MemStore<T> {
    state: Arc<Mutex<MemStoreState<T>>>,
}

struct MemStoreState<T> {
    value: T,
    corrupt_backup: Option<PathBuf>,
    fail_saves: bool,
    saves: usize,
}

pub type MemShelfStore = MemStore<ShelfSet>;
pub type MemSettingsStore = MemStore<Settings>;

impl<T: Clone> MemStore<T> {
    pub fn new(value: T) -> Self {
        Self {
            state: Arc::new(Mutex::new(MemStoreState {
                value,
                corrupt_backup: None,
                fail_saves: false,
                saves: 0,
            })),
        }
    }

    /// Makes every `load` fail with `StoreError::Corrupt { backup, .. }`.
    pub fn set_corrupt(&self, backup: impl Into<PathBuf>) {
        lock(&self.state).corrupt_backup = Some(backup.into());
    }

    /// Makes every `save` fail with an I/O error and keep the stored value.
    pub fn set_fail_saves(&self, fail: bool) {
        lock(&self.state).fail_saves = fail;
    }

    /// The value as last saved (or as constructed).
    pub fn stored(&self) -> T {
        lock(&self.state).value.clone()
    }

    pub fn save_count(&self) -> usize {
        lock(&self.state).saves
    }

    fn load_value(&self) -> Result<T, StoreError> {
        let state = lock(&self.state);
        match &state.corrupt_backup {
            Some(backup) => Err(StoreError::Corrupt {
                backup: backup.clone(),
                reason: "scripted corruption".into(),
            }),
            None => Ok(state.value.clone()),
        }
    }

    fn save_value(&self, value: &T) -> Result<(), StoreError> {
        let mut state = lock(&self.state);
        if state.fail_saves {
            return Err(StoreError::Io(std::io::Error::other(
                "scripted save failure",
            )));
        }
        state.value = value.clone();
        state.saves += 1;
        Ok(())
    }
}

impl ShelfStore for MemStore<ShelfSet> {
    fn load(&self) -> Result<ShelfSet, StoreError> {
        self.load_value()
    }

    fn save(&self, shelves: &ShelfSet) -> Result<(), StoreError> {
        self.save_value(shelves)
    }
}

impl SettingsStore for MemStore<Settings> {
    fn load(&self) -> Result<Settings, StoreError> {
        self.load_value()
    }

    fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        self.save_value(settings)
    }
}

/// In-memory state store: one value per key, with every save and flush recorded in order.
/// Keeps every key (no cap) and no recency order.
#[derive(Clone, Default)]
pub struct MemStateStore {
    state: Arc<Mutex<MemState>>,
}

#[derive(Default)]
struct MemState {
    values: HashMap<StateKey, toml::Value>,
    corrupt_backup: Option<PathBuf>,
    fail_saves: bool,
    fail_flushes: bool,
    saves: Vec<(StateKey, toml::Value)>,
    flushes: usize,
}

impl MemStateStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `value` for `key` without recording a save.
    pub fn with(self, key: StateKey, value: toml::Value) -> Self {
        lock(&self.state).values.insert(key, value);
        self
    }

    /// Makes every `load_value` fail with `StoreError::Corrupt { backup, .. }`.
    pub fn set_corrupt(&self, backup: impl Into<PathBuf>) {
        lock(&self.state).corrupt_backup = Some(backup.into());
    }

    /// Makes every `save_value` fail with an I/O error and keep the stored values.
    pub fn set_fail_saves(&self, fail: bool) {
        lock(&self.state).fail_saves = fail;
    }

    /// Makes every `flush` fail with an I/O error.
    pub fn set_fail_flushes(&self, fail: bool) {
        lock(&self.state).fail_flushes = fail;
    }

    pub fn stored(&self, key: &StateKey) -> Option<toml::Value> {
        lock(&self.state).values.get(key).cloned()
    }

    /// Every successful save, oldest first.
    pub fn saves(&self) -> Vec<(StateKey, toml::Value)> {
        lock(&self.state).saves.clone()
    }

    /// How often `flush` was called.
    pub fn flushes(&self) -> usize {
        lock(&self.state).flushes
    }
}

impl StateStore for MemStateStore {
    fn load_value(&self, key: &StateKey) -> Result<Option<toml::Value>, StoreError> {
        let state = lock(&self.state);
        match &state.corrupt_backup {
            Some(backup) => Err(StoreError::Corrupt {
                backup: backup.clone(),
                reason: "scripted corruption".into(),
            }),
            None => Ok(state.values.get(key).cloned()),
        }
    }

    fn save_value(&self, key: &StateKey, value: &toml::Value) -> Result<(), StoreError> {
        let mut state = lock(&self.state);
        if state.fail_saves {
            return Err(StoreError::Io(std::io::Error::other(
                "scripted save failure",
            )));
        }
        state.values.insert(key.clone(), value.clone());
        state.saves.push((key.clone(), value.clone()));
        Ok(())
    }

    fn flush(&self) -> Result<(), StoreError> {
        let mut state = lock(&self.state);
        state.flushes += 1;
        if state.fail_flushes {
            return Err(StoreError::Io(std::io::Error::other(
                "scripted flush failure",
            )));
        }
        Ok(())
    }
}

/// A clock that only moves when told to.
#[derive(Clone)]
pub struct ManualClock {
    now: Arc<Mutex<Instant>>,
}

impl ManualClock {
    pub fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub fn advance(&self, by: Duration) {
        *lock(&self.now) += by;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }
}

#[cfg(test)]
mod tests;

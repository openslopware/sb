use super::*;
use crate::arena::{Arena, RelPath};
use crate::index::{
    CHECKPOINT_INTERVAL, CHECKPOINT_READS, PROGRESS_INTERVAL, SEARCH_CHUNK, TEMPO_CHUNK,
};
use crate::listing::VisibleEntry;
use sb_core::fakes::{FakeAnalysis, FakeIndexSnapshotStore, ManualClock};
use sb_core::{
    Basis, DirEntry, EntryKind, EventQueue, Facet, FacetFile, FacetKey, FacetKind, FacetStore,
    FacetValue, FileStamp, IndexNode, IndexSearchQuery, IndexSearchResults, IndexStatus,
    LibrarySnapshot, Priority, ScanCheckpoint, ScanCoverage, StoredIndex, Tempo, event_channel,
};
use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::num::NonZeroUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(10);

fn index_state_with_store() -> (IndexState, ManualClock, EventQueue, FakeIndexSnapshotStore) {
    let (sink, queue, _wake) = event_channel();
    let clock = ManualClock::new();
    let store = FakeIndexSnapshotStore::default();
    let state = IndexState::new(sink, Arc::new(clock.clone()), Arc::new(store.clone()));
    (state, clock, queue, store)
}

fn index_state() -> (IndexState, ManualClock, EventQueue) {
    let (state, clock, queue, _) = index_state_with_store();
    (state, clock, queue)
}

fn index_state_with_analysis() -> (
    IndexState,
    ManualClock,
    EventQueue,
    FakeIndexSnapshotStore,
    FakeAnalysis,
) {
    let (sink, queue, _wake) = event_channel();
    let clock = ManualClock::new();
    let store = FakeIndexSnapshotStore::default();
    let analysis = FakeAnalysis::new(sink.clone());
    let state = IndexState::with_analysis(
        sink,
        Arc::new(clock.clone()),
        Arc::new(store.clone()),
        Some(Arc::new(analysis.clone())),
    );
    (state, clock, queue, store, analysis)
}

fn facet_file(path: &str) -> FacetFile {
    FacetFile {
        path: PathBuf::from(path),
        stamp: FileStamp::default(),
    }
}

fn facet_key() -> FacetKey {
    FacetKey {
        provider: "test".into(),
        version: "1".into(),
        kind: FacetKind::Tempo,
    }
}

fn tempo_facet() -> Facet {
    Facet {
        value: FacetValue::Tempo(Tempo {
            bpm: 120.0,
            basis: Basis::Name,
            map: None,
        }),
        confidence: None,
    }
}

fn seed_facet(store: &FakeIndexSnapshotStore, path: &str) {
    store
        .put(&facet_file(path), facet_key(), tempo_facet())
        .unwrap();
}

fn stored_facet(store: &FakeIndexSnapshotStore, path: &str) -> Option<Facet> {
    store.get(&facet_file(path), &facet_key()).unwrap()
}

fn query(
    root: &Path,
    generation: u64,
    query_id: u64,
    term: &str,
    limit: usize,
) -> IndexSearchQuery {
    IndexSearchQuery {
        root: root.to_path_buf(),
        generation,
        query_id,
        term: term.into(),
        limit: NonZeroUsize::new(limit).unwrap(),
    }
}

fn drain_searches(queue: &EventQueue) -> Vec<IndexSearchResults> {
    queue
        .drain()
        .filter_map(|event| match event {
            AdapterEvent::IndexSearched { results } => Some(results),
            AdapterEvent::IndexStatusChanged { .. } => None,
            other => panic!("expected only search results and statuses, got {other:?}"),
        })
        .collect()
}

/// Chunks the in-progress search to completion, emits it if it is answerable, and returns
/// every result emitted since the last drain.
fn run_search(state: &mut IndexState, queue: &EventQueue) -> Vec<IndexSearchResults> {
    while state.has_search() && !state.search_ready() {
        state.search_chunk();
    }
    if state.search_ready() {
        state.emit_search();
    }
    drain_searches(queue)
}

/// Runs a generation-1 scan over `reads` (in BFS order) and asserts it completed.
fn complete_state(
    root: &Path,
    reads: Vec<(&Path, Result<Reading, String>)>,
) -> (IndexState, EventQueue) {
    let (mut state, _clock, queue) = index_state();
    state.start_scan(root, 1);
    for (index, (dir, result)) in reads.into_iter().enumerate() {
        scan_read(&mut state, dir, index as u64 + 1, result);
    }
    assert!(state.next_dir().is_none(), "unread directories remain");
    state.finish_scan();
    let statuses = drain_statuses(&queue);
    assert_eq!(
        statuses.last().map(|status| status.coverage),
        Some(ScanCoverage::Complete)
    );
    (state, queue)
}

fn file(path: &Path) -> VisibleEntry {
    VisibleEntry::new(path.to_path_buf(), EntryKind::File)
}

fn directory(path: &Path) -> VisibleEntry {
    VisibleEntry::new(path.to_path_buf(), EntryKind::Dir)
}

fn node(path: &str, kind: EntryKind) -> IndexNode {
    IndexNode::new(path.into(), kind, FileStamp::default())
}

fn reading(entries: Vec<VisibleEntry>) -> Result<Reading, String> {
    Ok(Reading {
        entries,
        entry_skips: 0,
    })
}

fn observe(state: &mut IndexState, dir: &Path, revision: u64, result: Result<Reading, String>) {
    observe_with_origin(state, dir, revision, ObservationOrigin::Scan, result);
}

fn observe_urgent(
    state: &mut IndexState,
    dir: &Path,
    revision: u64,
    result: Result<Reading, String>,
) {
    observe_with_origin(state, dir, revision, ObservationOrigin::Urgent, result);
}

fn observe_with_origin(
    state: &mut IndexState,
    dir: &Path,
    revision: u64,
    origin: ObservationOrigin,
    result: Result<Reading, String>,
) {
    state.observe(Observation {
        dir: dir.to_path_buf(),
        generation: state.generation(),
        revision,
        origin,
        result,
    });
}

fn scan_read(state: &mut IndexState, dir: &Path, revision: u64, result: Result<Reading, String>) {
    let next = state.next_dir().expect("directory should be queued");
    assert_eq!(next.as_path(), dir);
    observe(state, dir, revision, result);
}

fn drain_statuses(queue: &EventQueue) -> Vec<IndexStatus> {
    queue
        .drain()
        .map(|event| match event {
            AdapterEvent::IndexStatusChanged { status } => status,
            other => panic!("expected only index statuses, got {other:?}"),
        })
        .collect()
}

fn next_status(queue: &EventQueue) -> IndexStatus {
    match queue.recv_timeout(TIMEOUT) {
        Some(AdapterEvent::IndexStatusChanged { status }) => status,
        other => panic!("expected IndexStatusChanged, got {other:?}"),
    }
}

fn terminal_status(queue: &EventQueue) -> IndexStatus {
    loop {
        match queue.recv_timeout(TIMEOUT) {
            Some(AdapterEvent::IndexStatusChanged { status })
                if status.coverage != ScanCoverage::Building =>
            {
                return status;
            }
            Some(AdapterEvent::IndexStatusChanged { .. })
            | Some(AdapterEvent::DirListed { .. }) => {}
            other => panic!("expected a terminal index status, got {other:?}"),
        }
    }
}

fn recv_listing(queue: &EventQueue, expected: &Path) -> Result<Vec<DirEntry>, String> {
    loop {
        match queue.recv_timeout(TIMEOUT) {
            Some(AdapterEvent::DirListed { dir, result }) if dir == expected => return result,
            Some(AdapterEvent::DirListed { .. })
            | Some(AdapterEvent::IndexStatusChanged { .. }) => {}
            other => panic!(
                "expected DirListed for {}, got {other:?}",
                expected.display()
            ),
        }
    }
}

fn next_search(queue: &EventQueue) -> IndexSearchResults {
    loop {
        match queue.recv_timeout(TIMEOUT) {
            Some(AdapterEvent::IndexSearched { results }) => return results,
            Some(AdapterEvent::DirListed { .. })
            | Some(AdapterEvent::IndexStatusChanged { .. }) => {}
            other => panic!("expected IndexSearched, got {other:?}"),
        }
    }
}

fn gate_once(path: &Path) -> (Reader, Receiver<()>, Sender<()>) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let path = path.to_path_buf();
    let release = Mutex::new(Some(release_rx));
    let reader: Reader = Arc::new(move |dir| {
        if dir == path {
            entered_tx.send(()).unwrap();
            let release = release
                .lock()
                .unwrap()
                .take()
                .expect("test gate should be used once");
            release.recv().unwrap();
        }
        listing::read_listing(dir)
    });
    (reader, entered_rx, release_tx)
}

struct ScriptedRead {
    entered: Sender<()>,
    release: Receiver<()>,
    result: Result<Reading, String>,
}

fn scripted_read(result: Result<Reading, String>) -> (ScriptedRead, Receiver<()>, Sender<()>) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    (
        ScriptedRead {
            entered: entered_tx,
            release: release_rx,
            result,
        },
        entered_rx,
        release_tx,
    )
}

fn scripted_reader(scripts: Vec<ScriptedRead>) -> Reader {
    let scripts = Mutex::new(VecDeque::from(scripts));
    Arc::new(move |_| {
        let script = scripts
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected directory read");
        script.entered.send(()).unwrap();
        script.release.recv().unwrap();
        script.result
    })
}

#[test]
fn older_read_cannot_overwrite_newer_arena_contents() {
    let root = Path::new("/lib");
    let relative = RelPath::default();
    let mut arena = Arena::new();
    let newer = reading(vec![file(&root.join("new.wav"))]);
    let older = reading(vec![file(&root.join("old.wav"))]);

    assert!(arena.apply(&relative, 2, &newer));
    assert!(!arena.apply(&relative, 1, &older));

    assert_eq!(arena.relative_files(), [PathBuf::from("new.wav")]);
    assert_eq!(arena.revision(&relative), Some(2));
}

#[test]
fn a_clean_wide_listing_is_not_resorted_per_entry() {
    let root = Path::new("/lib");
    let entries = (0..1_000)
        .map(|n| file(&root.join(format!("s{n:04}.wav"))))
        .collect();
    let mut arena = Arena::new();

    arena.apply(&RelPath::default(), 1, &reading(entries));

    assert!(
        arena.sort_calls() <= 1,
        "one listing caused {} child sorts",
        arena.sort_calls()
    );
    let entries = arena.dir_entries(root, &RelPath::default()).unwrap();
    assert_eq!(entries.len(), 1_000);
    assert_eq!(entries[0].name, "s0000.wav");
    assert_eq!(entries[999].name, "s0999.wav");
}

#[test]
fn a_dirty_listing_preserves_children_it_could_not_classify() {
    let root = Path::new("/lib");
    let relative = RelPath::default();
    let mut arena = Arena::new();
    arena.apply(&relative, 1, &reading(vec![file(&root.join("old.wav"))]));
    let dirty = Ok(Reading {
        entries: vec![],
        entry_skips: 1,
    });

    assert!(arena.apply(&relative, 2, &dirty));
    assert_eq!(arena.relative_files(), [PathBuf::from("old.wav")]);
}

#[test]
fn a_newer_file_classification_rejects_older_directory_children() {
    let root = Path::new("/lib");
    let child = root.join("child");
    let child_relative = RelPath::from_path(Path::new("child"));
    let mut arena = Arena::new();
    arena.apply(
        &child_relative,
        1,
        &reading(vec![file(&child.join("old.wav"))]),
    );
    arena.apply(
        &RelPath::default(),
        10,
        &reading(vec![VisibleEntry::new(child.clone(), EntryKind::File)]),
    );

    assert!(!arena.apply(
        &child_relative,
        8,
        &reading(vec![file(&child.join("new.wav"))]),
    ));
    assert_eq!(arena.meta(&child_relative).unwrap().kind, EntryKind::File);
    assert_eq!(arena.relative_files(), [PathBuf::from("child")]);
    assert_eq!(arena.live_len(), 2);
    assert_eq!(arena.dir_entries(root, &child_relative), None);
}

#[test]
fn deep_arena_creation_removal_and_retention_are_iterative() {
    const DEPTH: usize = 1024;
    let mut deep = RelPath::default();
    for _ in 0..DEPTH {
        deep = deep.child(OsStr::new("d"));
    }
    let mut arena = Arena::new();
    arena.apply(&deep, 1, &reading(vec![]));
    assert_eq!(arena.live_len(), DEPTH + 1);
    let retained = arena.clone();

    arena.apply(&RelPath::default(), 2, &reading(vec![]));
    assert_eq!(arena.live_len(), 1);

    let mut restored = Arena::new();
    restored.merge_retained(&retained, &HashSet::new());
    assert_eq!(restored.live_len(), DEPTH + 1);
}

#[test]
fn skipped_subtree_preserves_uncontradicted_working_nodes_and_publishes() {
    let (mut state, _clock, queue) = index_state();
    let root = Path::new("/lib");
    let keep = root.join("keep");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![directory(&keep), file(&root.join("old.wav"))]),
    );
    scan_read(
        &mut state,
        &keep,
        2,
        reading(vec![file(&keep.join("kept.wav"))]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();
    let first_terminal = terminal_status(&queue);
    assert_eq!(first_terminal.generation, 1);
    assert_eq!(first_terminal.coverage, ScanCoverage::Complete);

    let active = state.active().unwrap().clone();
    assert_eq!(active.generation, 1);
    assert_eq!(
        active.arena.relative_files(),
        [PathBuf::from("keep/kept.wav"), PathBuf::from("old.wav")]
    );

    state.start_scan(root, 2);
    scan_read(&mut state, root, 3, reading(vec![directory(&keep)]));
    scan_read(&mut state, &keep, 4, Err("permission denied".into()));
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.generation, 2);
    assert_eq!(
        terminal.coverage,
        ScanCoverage::Complete,
        "an unreadable subdirectory is a soft skip, not a degradation"
    );
    assert_eq!(terminal.directories, 2);
    assert_eq!(terminal.errors, 0);
    assert_eq!(terminal.skipped, 1);
    assert_eq!(
        state.active().unwrap().generation,
        2,
        "the soft-failed scan still publishes"
    );
    assert_eq!(
        state.active().unwrap().arena.relative_files(),
        [PathBuf::from("keep/kept.wav")],
        "old.wav was confirmed deleted; the skipped keep subtree kept its old nodes"
    );
    assert_eq!(
        state.working().relative_files(),
        [PathBuf::from("keep/kept.wav")]
    );
}

#[test]
fn degraded_root_failure_retains_the_active_snapshot() {
    let (mut state, _clock, queue) = index_state();
    let root = Path::new("/lib");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("old.wav"))]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();
    assert_eq!(terminal_status(&queue).coverage, ScanCoverage::Complete);
    let active = state.active().unwrap().clone();

    state.start_scan(root, 2);
    scan_read(&mut state, root, 2, Err("permission denied".into()));
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.generation, 2);
    assert_eq!(terminal.coverage, ScanCoverage::Degraded);
    assert_eq!(terminal.errors, 1, "only the root's own failure degrades");
    assert_eq!(terminal.skipped, 0);
    assert_eq!(
        state.active().unwrap().generation,
        1,
        "a degraded rescan retains the previous active snapshot"
    );
    assert_eq!(
        state.active().unwrap().arena.relative_files(),
        active.arena.relative_files()
    );
}

#[test]
fn per_entry_skips_do_not_confirm_that_a_missing_child_was_deleted() {
    let (mut state, _clock, queue) = index_state();
    let root = Path::new("/lib");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("old.wav"))]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();
    assert_eq!(terminal_status(&queue).coverage, ScanCoverage::Complete);

    state.start_scan(root, 2);
    scan_read(
        &mut state,
        root,
        2,
        Ok(Reading {
            entries: vec![],
            entry_skips: 1,
        }),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let terminal = terminal_status(&queue);
    assert_eq!(
        terminal.coverage,
        ScanCoverage::Complete,
        "per-entry skips are soft failures"
    );
    assert_eq!(terminal.errors, 0);
    assert_eq!(terminal.skipped, 1);
    assert_eq!(
        state.active().unwrap().generation,
        2,
        "the soft-failed scan still publishes"
    );
    assert_eq!(
        state.active().unwrap().arena.relative_files(),
        [PathBuf::from("old.wav")],
        "the skip did not confirm that the missing child was deleted"
    );
    assert_eq!(state.working().relative_files(), [PathBuf::from("old.wav")]);
}

#[test]
fn an_urgent_clean_read_does_not_heal_a_scan_error() {
    let (mut state, _clock, queue) = index_state();
    let root = Path::new("/lib");
    state.start_scan(root, 1);
    scan_read(&mut state, root, 1, Err("cold read failed".into()));
    observe_urgent(
        &mut state,
        root,
        2,
        reading(vec![file(&root.join("new.wav"))]),
    );
    state.finish_scan();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Degraded);
    assert_eq!(terminal.directories, 1);
    assert_eq!(terminal.files, 0);
    assert_eq!(terminal.errors, 1);
    assert_eq!(
        state.working().relative_files(),
        [PathBuf::from("new.wav")],
        "urgent content is fresh independently of scan coverage"
    );
    assert!(state.active().is_none());
}

#[test]
fn post_terminal_reads_update_working_but_not_the_active_snapshot() {
    let (mut state, _clock, queue) = index_state();
    let root = Path::new("/lib");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        2,
        reading(vec![file(&root.join("new.wav"))]),
    );
    observe_urgent(&mut state, root, 1, Err("stale failure".into()));
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(
        terminal.directories, 1,
        "urgent errors do not alter scan coverage"
    );
    assert_eq!(terminal.files, 1);
    assert_eq!(terminal.errors, 0);
    let active = state.active().unwrap().clone();
    assert_eq!(active.arena.relative_files(), [PathBuf::from("new.wav")]);

    observe_urgent(
        &mut state,
        root,
        3,
        reading(vec![file(&root.join("post.wav"))]),
    );
    assert_eq!(
        state.working().relative_files(),
        [PathBuf::from("post.wav")]
    );
    assert_eq!(
        state.active().unwrap().arena.relative_files(),
        active.arena.relative_files()
    );
    assert_eq!(
        queue.drain().count(),
        0,
        "post-terminal reads emit no scan status"
    );
}

#[test]
fn progress_uses_the_injected_clock_and_terminal_status_is_not_throttled() {
    let (mut state, clock, queue) = index_state();
    let root = Path::new("/lib");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("a.wav"))]),
    );

    clock.advance(PROGRESS_INTERVAL - Duration::from_millis(1));
    observe(
        &mut state,
        root,
        2,
        reading(vec![file(&root.join("a.wav"))]),
    );
    clock.advance(Duration::from_millis(1));
    observe(
        &mut state,
        root,
        3,
        reading(vec![file(&root.join("a.wav"))]),
    );
    state.finish_scan();

    let statuses = drain_statuses(&queue);
    assert_eq!(statuses.len(), 3, "initial, one running update, terminal");
    assert_eq!(statuses[0].coverage, ScanCoverage::Building);
    assert_eq!(statuses[0].directories, 0);
    assert_eq!(statuses[1].coverage, ScanCoverage::Building);
    assert_eq!(statuses[1].directories, 3);
    assert_eq!(statuses[2].coverage, ScanCoverage::Complete);
    assert_eq!(statuses[2].directories, 3);
    assert_eq!(statuses[2].files, 3);
    assert_eq!(statuses[2].errors, 0);
}

#[test]
fn observations_from_a_superseded_generation_are_ignored() {
    let (mut state, _clock, queue) = index_state();
    let root = Path::new("/lib");
    state.start_scan(root, 1);
    state.start_scan(root, 2);
    state.observe(Observation {
        dir: root.to_path_buf(),
        generation: 1,
        revision: 1,
        origin: ObservationOrigin::Scan,
        result: reading(vec![file(&root.join("stale.wav"))]),
    });

    assert_eq!(state.working().live_len(), 1, "only the root remains");
    assert!(state.working().relative_files().is_empty());
    let statuses = drain_statuses(&queue);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.generation)
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn empty_directories_are_present_in_the_arena() {
    let root = Path::new("/lib");
    let empty = root.join("empty");
    let relative = RelPath::from_path(Path::new("empty"));
    let mut arena = Arena::new();
    arena.apply(&RelPath::default(), 1, &reading(vec![directory(&empty)]));
    arena.apply(&relative, 2, &reading(vec![]));

    assert_eq!(arena.dir_entries(root, &relative), Some(vec![]));
    assert_eq!(arena.live_len(), 2);
}

#[cfg(unix)]
#[test]
fn raw_non_utf8_names_have_stable_order_and_listing_parity() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let tmp = TempDir::new().unwrap();
    let first = OsString::from_vec(b"a\xfe.wav".to_vec());
    let second = OsString::from_vec(b"a\xff.wav".to_vec());
    fs::write(tmp.path().join(&first), b"").unwrap();
    fs::write(tmp.path().join(&second), b"").unwrap();
    fs::create_dir(tmp.path().join("empty")).unwrap();

    let reading = listing::read_listing(tmp.path()).unwrap();
    let interactive = reading.dir_entries();
    let mut arena = Arena::new();
    arena.apply(&RelPath::default(), 1, &Ok(reading));
    let indexed = arena.dir_entries(tmp.path(), &RelPath::default()).unwrap();

    assert_eq!(indexed, interactive);
    let files: Vec<_> = interactive
        .iter()
        .filter(|entry| entry.kind == EntryKind::File)
        .collect();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name, files[1].name, "lossy names collide");
    assert_eq!(files[0].path.file_name(), Some(first.as_os_str()));
    assert_eq!(files[1].path.file_name(), Some(second.as_os_str()));
    assert!(interactive.iter().any(|entry| entry.name == "empty"));

    let first_relative = RelPath::from_path(Path::new(&first));
    let second_relative = RelPath::from_path(Path::new(&second));
    assert_ne!(
        arena.meta(&first_relative).unwrap().raw_name,
        arena.meta(&second_relative).unwrap().raw_name
    );
    assert_eq!(
        arena.meta(&first_relative).unwrap().search_name,
        arena.meta(&second_relative).unwrap().search_name
    );
}

#[cfg(unix)]
#[test]
fn live_listings_carry_the_entry_times() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("kick.wav"), b"").unwrap();
    fs::create_dir(tmp.path().join("album")).unwrap();

    let entries = listing::read_listing(tmp.path()).unwrap().dir_entries();
    assert_eq!(entries.len(), 2);
    for entry in &entries {
        assert!(entry.times.modified.is_some(), "{}: mtime", entry.name);
        assert!(
            entry.times.changed.is_some(),
            "{}: ctime on unix",
            entry.name
        );
    }
}

#[test]
fn urgent_listing_finishes_while_the_index_read_is_blocked() {
    let tmp = TempDir::new().unwrap();
    let unvisited = tmp.path().join("unvisited");
    fs::create_dir(&unvisited).unwrap();
    fs::write(unvisited.join("open.wav"), b"").unwrap();
    let (reader, entered, release) = gate_once(tmp.path());
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );

    assert!(library.scan(tmp.path()));
    entered.recv_timeout(TIMEOUT).expect("index read started");
    library.list(&unvisited);
    let entries = recv_listing(&queue, &unvisited).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "open.wav");

    release.send(()).unwrap();
    drop(library);
    workers.join();
}

#[test]
fn index_waits_at_the_urgent_boundary_then_finishes() {
    let scan_root = TempDir::new().unwrap();
    let urgent_root = TempDir::new().unwrap();
    fs::write(scan_root.path().join("scan.wav"), b"").unwrap();
    fs::write(urgent_root.path().join("urgent.wav"), b"").unwrap();
    let (reader, entered, release) = gate_once(urgent_root.path());
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );
    let (wait_tx, wait_rx) = mpsc::channel();
    *lock(&library.shared.urgent_wait) = Some(wait_tx);

    library.list(urgent_root.path());
    entered.recv_timeout(TIMEOUT).expect("urgent read started");
    assert!(library.scan(scan_root.path()));
    assert_eq!(next_status(&queue).coverage, ScanCoverage::Building);
    wait_rx
        .recv_timeout(TIMEOUT)
        .expect("index reached its urgent-I/O wait");

    release.send(()).unwrap();
    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.directories, 1);
    assert_eq!(terminal.files, 1);
    drop(library);
    workers.join();
}

#[test]
fn urgent_content_wins_without_healing_the_older_scan_error() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let (scan_script, scan_entered, scan_release) = scripted_read(Err("stale scan failure".into()));
    let (urgent_script, urgent_entered, urgent_release) =
        scripted_read(reading(vec![file(&root.join("new.wav"))]));
    let reader = scripted_reader(vec![scan_script, urgent_script]);
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );

    assert!(library.scan(root));
    scan_entered
        .recv_timeout(TIMEOUT)
        .expect("scan read started");
    library.list(root);
    urgent_entered
        .recv_timeout(TIMEOUT)
        .expect("urgent read started");

    urgent_release.send(()).unwrap();
    let listed = recv_listing(&queue, root).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "new.wav");
    scan_release.send(()).unwrap();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.generation, 1);
    assert_eq!(terminal.coverage, ScanCoverage::Degraded);
    assert_eq!(terminal.directories, 1, "only the background read counts");
    assert_eq!(terminal.files, 0, "the urgent file is not a scan count");
    assert_eq!(
        terminal.errors, 1,
        "urgent success does not heal scan errors"
    );
    drop(library);
    workers.join();
}

#[test]
fn an_urgent_vanished_directory_does_not_degrade_a_clean_scan() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let missing = root.join("vanished");
    let (root_script, root_entered, root_release) = scripted_read(reading(vec![]));
    let (missing_script, missing_entered, missing_release) =
        scripted_read(Err("directory vanished".into()));
    let reader = scripted_reader(vec![root_script, missing_script]);
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );

    assert!(library.scan(root));
    root_entered
        .recv_timeout(TIMEOUT)
        .expect("scan read started");
    library.list(&missing);
    missing_entered
        .recv_timeout(TIMEOUT)
        .expect("urgent read started");
    missing_release.send(()).unwrap();
    assert!(recv_listing(&queue, &missing).is_err());
    root_release.send(()).unwrap();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.directories, 1);
    assert_eq!(terminal.files, 0);
    assert_eq!(terminal.errors, 0, "urgent failure is not scan coverage");
    drop(library);
    workers.join();
}

#[test]
fn a_rescan_supersedes_a_blocked_generation_before_its_result_is_applied() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let (first_script, first_entered, first_release) =
        scripted_read(Err("superseded failure".into()));
    let (second_script, second_entered, second_release) =
        scripted_read(reading(vec![file(&root.join("new.wav"))]));
    let reader = scripted_reader(vec![first_script, second_script]);
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );

    assert!(library.scan(root));
    first_entered
        .recv_timeout(TIMEOUT)
        .expect("first read started");
    assert!(library.scan(root));
    first_release.send(()).unwrap();
    second_entered
        .recv_timeout(TIMEOUT)
        .expect("second generation started");
    second_release.send(()).unwrap();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.generation, 2, "generation 1 emitted no terminal");
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.directories, 1);
    assert_eq!(terminal.files, 1);
    assert_eq!(terminal.errors, 0);
    drop(library);
    workers.join();
}

#[test]
fn publication_drains_an_observation_arriving_at_the_finish_boundary() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let child = root.join("child");
    let (root_script, root_entered, root_release) = scripted_read(reading(vec![]));
    let (child_script, child_entered, child_release) =
        scripted_read(reading(vec![file(&child.join("inside.wav"))]));
    let reader = scripted_reader(vec![root_script, child_script]);
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );
    let (finish_entered_tx, finish_entered_rx) = mpsc::channel();
    let (finish_release_tx, finish_release_rx) = mpsc::channel();
    *lock(&library.shared.finish_gate) = Some((finish_entered_tx, finish_release_rx));

    assert!(library.scan(root));
    root_entered
        .recv_timeout(TIMEOUT)
        .expect("root read started");
    root_release.send(()).unwrap();
    finish_entered_rx
        .recv_timeout(TIMEOUT)
        .expect("index reached the publication boundary");

    library.shared.revision.store(2, Ordering::SeqCst);
    library
        .index
        .send(IndexRequest::Observe(Observation {
            dir: root.to_path_buf(),
            generation: 1,
            revision: 2,
            origin: ObservationOrigin::Urgent,
            result: reading(vec![directory(&child)]),
        }))
        .unwrap();
    finish_release_tx.send(()).unwrap();
    child_entered
        .recv_timeout(TIMEOUT)
        .expect("the boundary observation enqueued its child");
    child_release.send(()).unwrap();

    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(
        terminal.directories, 2,
        "only the two background reads count"
    );
    assert_eq!(terminal.files, 1);
    assert_eq!(terminal.errors, 0);
    drop(library);
    workers.join();
}

#[test]
fn a_failed_scan_send_does_not_consume_a_generation() {
    let (interactive, _interactive_queue) = mpsc::channel::<InteractiveRequest>();
    let (index, index_queue) = mpsc::channel::<IndexRequest>();
    drop(index_queue);
    let shared = Arc::new(Shared::default());
    let library = FsLibrary {
        interactive,
        index,
        pending: Arc::new(Mutex::new(HashSet::new())),
        shared: shared.clone(),
        store: Arc::new(FakeIndexSnapshotStore::default()),
        workers: Mutex::new(None),
    };

    assert!(!library.scan(Path::new("/lib")));
    assert_eq!(shared.generation.load(Ordering::SeqCst), 0);
}

#[test]
fn drop_cancels_a_blocked_scan_and_workers_join_after_the_gate_opens() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.wav"), b"").unwrap();
    let (reader, entered, release) = gate_once(tmp.path());
    let (sink, queue, _wake) = event_channel();
    let store = Arc::new(FakeIndexSnapshotStore::default());
    let (library, workers) =
        FsLibrary::with_dependencies(sink, Arc::new(SystemClock), reader, store.clone());

    assert!(library.scan(tmp.path()));
    entered.recv_timeout(TIMEOUT).expect("index read started");
    assert_eq!(next_status(&queue).coverage, ScanCoverage::Building);
    drop(library);
    release.send(()).unwrap();

    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        workers.join();
        done_tx.send(()).unwrap();
    });
    done_rx
        .recv_timeout(TIMEOUT)
        .expect("workers did not join after cancellation");
    assert_eq!(queue.drain().count(), 0, "no event follows cancellation");
    let checkpoint = store.checkpoints().last().cloned().unwrap();
    assert_eq!(checkpoint.remaining, [PathBuf::new()]);
    assert_eq!(
        (checkpoint.directories, checkpoint.files, checkpoint.errors),
        (0, 0, 0),
        "the cancelled read has no result or counters"
    );

    // The public allocation path resumes the same generation and rereads the in-flight root.
    let (sink, queue, _wake) = event_channel();
    let reader: Reader = Arc::new(listing::read_listing);
    let (restarted, workers) =
        FsLibrary::with_dependencies(sink, Arc::new(SystemClock), reader, store);
    assert!(restarted.scan(tmp.path()));
    let terminal = terminal_status(&queue);
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(terminal.generation, 1);
    assert_eq!(
        (terminal.directories, terminal.files, terminal.errors),
        (1, 1, 0)
    );
    drop(restarted);
    workers.join();
}

#[test]
fn search_reports_complete_hits_in_display_order() {
    let root = Path::new("/lib");
    let kicks = root.join("kicks");
    let empty = root.join("empty");
    let (mut state, queue) = complete_state(
        root,
        vec![
            (
                root,
                reading(vec![
                    directory(&kicks),
                    directory(&empty),
                    file(&root.join("Kick_01.wav")),
                    file(&root.join("snare.wav")),
                ]),
            ),
            (
                kicks.as_path(),
                reading(vec![
                    file(&kicks.join("kick_02.wav")),
                    file(&kicks.join("hat.wav")),
                ]),
            ),
            (empty.as_path(), reading(vec![])),
        ],
    );

    state.start_search(query(root, 1, 7, "kick", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    let results = &results[0];
    assert_eq!(results.root, root);
    assert_eq!(results.generation, 1);
    assert_eq!(results.query_id, 7);
    assert!(!results.truncated);
    let hits: Vec<_> = results
        .hits
        .iter()
        .map(|hit| (hit.name.as_str(), hit.kind, hit.path.clone()))
        .collect();
    assert_eq!(
        hits,
        [
            ("kicks", EntryKind::Dir, kicks.clone()),
            ("Kick_01.wav", EntryKind::File, root.join("Kick_01.wav")),
            ("kick_02.wav", EntryKind::File, kicks.join("kick_02.wav")),
        ],
        "directories and files, best-first; the root itself is excluded"
    );
    for hit in &results.hits {
        assert!(
            hit.name[hit.matched.clone()].eq_ignore_ascii_case("kick"),
            "matched slices the lossy display name: {hit:?}"
        );
    }
    assert_eq!(
        &results.hits[1].name[results.hits[1].matched.clone()],
        "Kick"
    );

    state.start_search(query(root, 1, 8, "empty", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results[0].hits.len(), 1, "empty directories are searchable");
    assert_eq!(results[0].hits[0].kind, EntryKind::Dir);

    state.start_search(query(root, 1, 9, "notes", 10));
    assert!(run_search(&mut state, &queue)[0].hits.is_empty());
}

#[test]
fn search_rejects_everything_but_the_current_complete_generation() {
    let root = Path::new("/lib");

    // Never scanned.
    let (mut state, _clock, queue) = index_state();
    state.start_search(query(root, 1, 1, "a", 10));
    assert!(!state.has_search());
    assert!(run_search(&mut state, &queue).is_empty());

    // Building.
    let (mut state, _clock, queue) = index_state();
    state.start_scan(root, 1);
    state.start_search(query(root, 1, 1, "a", 10));
    assert!(!state.has_search(), "a Building scan answers no query");
    assert!(run_search(&mut state, &queue).is_empty());
    drain_statuses(&queue);

    // Complete, then queries with a stale generation or a foreign root.
    let (mut state, queue) =
        complete_state(root, vec![(root, reading(vec![file(&root.join("a.wav"))]))]);
    state.start_search(query(root, 2, 1, "a", 10));
    assert!(!state.has_search(), "a stale query generation is rejected");
    state.start_search(query(Path::new("/other"), 1, 2, "a", 10));
    assert!(!state.has_search(), "a foreign root is rejected");
    assert!(run_search(&mut state, &queue).is_empty());

    // Degraded rescan: the older Complete snapshot stays published but must not answer.
    state.start_scan(root, 2);
    scan_read(&mut state, root, 2, Err("permission denied".into()));
    assert!(state.next_dir().is_none());
    state.finish_scan();
    let statuses = drain_statuses(&queue);
    assert_eq!(statuses.last().unwrap().coverage, ScanCoverage::Degraded);
    assert_eq!(
        state.active().unwrap().generation,
        1,
        "the old snapshot is retained"
    );
    state.start_search(query(root, 1, 3, "a", 10));
    assert!(
        !state.has_search(),
        "Degraded wins over the older Complete snapshot"
    );
    state.start_search(query(root, 2, 4, "a", 10));
    assert!(!state.has_search());
    assert!(run_search(&mut state, &queue).is_empty());
}

#[test]
fn post_terminal_working_updates_do_not_change_search_results() {
    let root = Path::new("/lib");
    let (mut state, queue) =
        complete_state(root, vec![(root, reading(vec![file(&root.join("a.wav"))]))]);

    observe_urgent(
        &mut state,
        root,
        2,
        reading(vec![file(&root.join("post.wav"))]),
    );
    assert_eq!(
        state.working().relative_files(),
        [PathBuf::from("post.wav")],
        "working memory saw the urgent read"
    );

    state.start_search(query(root, 1, 1, "a", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    let names: Vec<_> = results[0]
        .hits
        .iter()
        .map(|hit| hit.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["a.wav"],
        "the active snapshot, not working memory, answers the query"
    );
}

#[test]
fn latest_wins_supersedes_queued_in_progress_and_out_of_order_queries() {
    let root = Path::new("/lib");
    let many: Vec<_> = (0..SEARCH_CHUNK + 89)
        .map(|n| file(&root.join(format!("s{n:04}.wav"))))
        .collect();
    let (mut state, queue) = complete_state(root, vec![(root, reading(many))]);

    // A newer query supersedes one that is already mid-iteration.
    state.start_search(query(root, 1, 1, "wav", 10));
    state.search_chunk();
    assert!(state.has_search() && !state.search_ready(), "mid-iteration");
    state.start_search(query(root, 1, 2, "wav", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1, "the superseded query emitted nothing");
    assert_eq!(results[0].query_id, 2);
    assert_eq!(results[0].hits.len(), 10);
    assert!(results[0].truncated);

    // An out-of-order older query is dropped and does not disturb the newer one.
    state.start_search(query(root, 1, 5, "wav", 10));
    state.start_search(query(root, 1, 3, "wav", 10));
    assert!(
        state.has_search(),
        "the stale query did not cancel the newer one"
    );
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].query_id, 5);

    // A query storm answers only the newest query.
    for query_id in 10..20 {
        state.start_search(query(root, 1, query_id, "wav", 10));
    }
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].query_id, 19);
}

#[test]
fn duplicate_query_ids_are_stale_but_the_first_id_may_be_zero() {
    let root = Path::new("/lib");
    let (mut state, queue) = complete_state(
        root,
        vec![(root, reading(vec![file(&root.join("kick.wav"))]))],
    );

    state.start_search(query(root, 1, 0, "kick", 10));
    state.start_search(query(root, 1, 0, "alpha", 10));
    assert!(
        state.has_search(),
        "a duplicate does not cancel the original query"
    );
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].query_id, 0);
    assert_eq!(results[0].hits[0].name, "kick.wav");

    state.start_search(query(root, 1, 0, "alpha", 10));
    assert!(!state.has_search(), "a duplicate id is not a new query");
    assert!(run_search(&mut state, &queue).is_empty());

    state.start_search(query(root, 1, 1, "kick", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].query_id, 1);
}

#[test]
fn a_rescan_invalidates_an_in_progress_search() {
    let root = Path::new("/lib");
    let many: Vec<_> = (0..SEARCH_CHUNK + 89)
        .map(|n| file(&root.join(format!("s{n:04}.wav"))))
        .collect();
    let (mut state, queue) = complete_state(root, vec![(root, reading(many.clone()))]);

    state.start_search(query(root, 1, 1, "wav", 10));
    state.search_chunk();
    assert!(state.has_search() && !state.search_ready(), "mid-iteration");

    state.start_scan(root, 2);
    assert!(
        !state.has_search(),
        "the rescan cleared the in-progress search"
    );
    scan_read(&mut state, root, 2, reading(many));
    assert!(state.next_dir().is_none());
    state.finish_scan();
    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Complete
    );
    assert!(
        drain_searches(&queue).is_empty(),
        "the invalidated query never emitted"
    );

    state.start_search(query(root, 2, 2, "wav", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].query_id, 2);
    assert_eq!(results[0].generation, 2);
}

#[test]
fn top_n_is_bounded_and_deterministic_under_arena_insertion_order() {
    let root = Path::new("/lib");
    let names = ["x10.wav", "x2.wav", "X1.wav", "y.wav", "B.wav", "a.wav"];
    let entries: Vec<_> = names.iter().map(|name| file(&root.join(name))).collect();
    let reversed: Vec<_> = entries.iter().rev().cloned().collect();
    let (mut forward, forward_queue) = complete_state(root, vec![(root, reading(entries))]);
    let (mut backward, backward_queue) = complete_state(root, vec![(root, reading(reversed))]);

    forward.start_search(query(root, 1, 1, "wav", 3));
    backward.start_search(query(root, 1, 1, "wav", 3));
    let forward_results = run_search(&mut forward, &forward_queue);
    let backward_results = run_search(&mut backward, &backward_queue);

    assert_eq!(
        forward_results, backward_results,
        "arena insertion order must not affect results"
    );
    let results = &forward_results[0];
    assert!(results.truncated, "three of six matches were omitted");
    let names: Vec<_> = results.hits.iter().map(|hit| hit.name.as_str()).collect();
    assert_eq!(
        names,
        ["a.wav", "B.wav", "X1.wav"],
        "best three in display order"
    );
    for hit in &results.hits {
        assert_eq!(&hit.name[hit.matched.clone()], "wav");
    }

    forward.start_search(query(root, 1, 2, "wav", 100));
    let results = run_search(&mut forward, &forward_queue);
    assert!(!results[0].truncated, "nothing was omitted");
    assert_eq!(results[0].hits.len(), 6);
}

#[test]
fn unicode_matches_slice_whole_characters_of_the_display_name() {
    let root = Path::new("/lib");
    let (mut state, queue) = complete_state(
        root,
        vec![(
            root,
            reading(vec![
                file(&root.join("ẞASS_Kick.wav")),
                file(&root.join("İstanbul.wav")),
            ]),
        )],
    );

    state.start_search(query(root, 1, 1, "ßa", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results[0].hits.len(), 1);
    let hit = &results[0].hits[0];
    assert_eq!(hit.name, "ẞASS_Kick.wav");
    assert_eq!(&hit.name[hit.matched.clone()], "ẞA");

    state.start_search(query(root, 1, 2, "i", 10));
    let results = run_search(&mut state, &queue);
    let names: Vec<_> = results[0]
        .hits
        .iter()
        .map(|hit| hit.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["ẞASS_Kick.wav"],
        "the i in Kick matches; İstanbul's İ is not a solo i"
    );

    state.start_search(query(root, 1, 3, "i\u{307}", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results[0].hits.len(), 1);
    let hit = &results[0].hits[0];
    assert_eq!(hit.name, "İstanbul.wav");
    assert_eq!(&hit.name[hit.matched.clone()], "İ");
    assert!(hit.name.is_char_boundary(hit.matched.start));
    assert!(hit.name.is_char_boundary(hit.matched.end));
}

#[test]
fn an_empty_term_returns_no_hits() {
    let root = Path::new("/lib");
    let (mut state, queue) =
        complete_state(root, vec![(root, reading(vec![file(&root.join("a.wav"))]))]);

    state.start_search(query(root, 1, 4, "", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(
        results.len(),
        1,
        "an empty term still answers, with no hits"
    );
    assert!(results[0].hits.is_empty());
    assert!(!results[0].truncated);
    assert_eq!(results[0].query_id, 4);
    assert_eq!(results[0].generation, 1);
}

#[cfg(unix)]
#[test]
fn search_uses_raw_non_utf8_paths_and_lossy_display_names() {
    use std::os::unix::ffi::OsStrExt;

    let root = Path::new("/lib");
    let first = OsStr::from_bytes(b"a\xfe.wav");
    let second = OsStr::from_bytes(b"a\xff.wav");
    let (mut state, queue) = complete_state(
        root,
        vec![(
            root,
            reading(vec![file(&root.join(second)), file(&root.join(first))]),
        )],
    );

    state.start_search(query(root, 1, 1, "a", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results[0].hits.len(), 2);
    let first_hit = &results[0].hits[0];
    let second_hit = &results[0].hits[1];
    assert_eq!(
        first_hit.path.file_name(),
        Some(first),
        "raw bytes break the lossy display-name tie"
    );
    assert_eq!(second_hit.path.file_name(), Some(second));
    assert_eq!(first_hit.path, root.join(first));
    for hit in [&first_hit, &second_hit] {
        assert_eq!(hit.name, "a\u{fffd}.wav", "the display name is lossy");
        assert_eq!(&hit.name[hit.matched.clone()], "a");
    }
}

#[test]
fn search_emission_boundary_drains_a_newer_query() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("alpha.wav"), b"").unwrap();
    fs::write(tmp.path().join("beta.wav"), b"").unwrap();
    let reader: Reader = Arc::new(listing::read_listing);
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );

    assert!(library.scan(tmp.path()));
    assert_eq!(terminal_status(&queue).coverage, ScanCoverage::Complete);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *lock(&library.shared.search_gate) = Some((entered_tx, release_rx));

    assert!(library.search(query(tmp.path(), 1, 1, "wav", 10)));
    entered_rx
        .recv_timeout(TIMEOUT)
        .expect("search reached its emission boundary");

    assert!(library.search(query(tmp.path(), 1, 2, "alpha", 10)));
    release_tx.send(()).unwrap();

    let results = next_search(&queue);
    assert_eq!(results.query_id, 2, "the superseded query emitted nothing");
    assert_eq!(results.generation, 1);
    let names: Vec<_> = results.hits.iter().map(|hit| hit.name.as_str()).collect();
    assert_eq!(names, ["alpha.wav"]);
    assert!(
        queue
            .drain()
            .all(|event| !matches!(event, AdapterEvent::IndexSearched { .. })),
        "no further search results"
    );
    drop(library);
    workers.join();
}

#[test]
fn drop_cancels_a_search_staged_at_the_emission_boundary() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("a.wav"), b"").unwrap();
    let reader: Reader = Arc::new(listing::read_listing);
    let (sink, queue, _wake) = event_channel();
    let (library, workers) = FsLibrary::with_dependencies(
        sink,
        Arc::new(SystemClock),
        reader,
        Arc::new(FakeIndexSnapshotStore::default()),
    );

    assert!(library.scan(tmp.path()));
    assert_eq!(terminal_status(&queue).coverage, ScanCoverage::Complete);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *lock(&library.shared.search_gate) = Some((entered_tx, release_rx));

    assert!(library.search(query(tmp.path(), 1, 1, "wav", 10)));
    entered_rx
        .recv_timeout(TIMEOUT)
        .expect("search reached its emission boundary");
    drop(library);
    release_tx.send(()).unwrap();

    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        workers.join();
        done_tx.send(()).unwrap();
    });
    done_rx
        .recv_timeout(TIMEOUT)
        .expect("workers did not join after cancellation");
    assert!(
        queue
            .drain()
            .all(|event| !matches!(event, AdapterEvent::IndexSearched { .. })),
        "no search result follows cancellation"
    );
}

#[test]
fn building_checkpoint_resumes_counters_queue_and_search() {
    let root = Path::new("/lib");
    let (mut state, _clock, _queue, store) = index_state_with_store();
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![
            directory(&root.join("a")),
            directory(&root.join("b")),
            file(&root.join("root.wav")),
        ]),
    );
    assert_eq!(state.next_dir(), Some(root.join("a")), "a is in flight");
    drop(state);

    let checkpoint = store.checkpoints().last().cloned().unwrap();
    assert_eq!(checkpoint.generation, 1);
    assert_eq!(checkpoint.coverage, ScanCoverage::Building);
    assert_eq!(
        checkpoint.remaining,
        [PathBuf::from("a"), PathBuf::from("b")]
    );
    assert_eq!(
        (checkpoint.directories, checkpoint.files, checkpoint.errors),
        (1, 1, 0)
    );

    let (sink, queue, _wake) = event_channel();
    let clock = ManualClock::new();
    let mut resumed = IndexState::new(sink, Arc::new(clock), Arc::new(store.clone()));
    resumed.start_scan(root, 1);
    let building = drain_statuses(&queue).last().cloned().unwrap();
    assert_eq!(building.coverage, ScanCoverage::Building);
    assert_eq!(
        (building.directories, building.files, building.errors),
        (1, 1, 0)
    );

    scan_read(
        &mut resumed,
        &root.join("a"),
        2,
        reading(vec![file(&root.join("a/a.wav"))]),
    );
    scan_read(
        &mut resumed,
        &root.join("b"),
        3,
        reading(vec![file(&root.join("b/b.wav"))]),
    );
    assert!(resumed.next_dir().is_none());
    resumed.finish_scan();
    let complete = drain_statuses(&queue).last().cloned().unwrap();
    assert_eq!(complete.coverage, ScanCoverage::Complete);
    assert_eq!(
        (complete.directories, complete.files, complete.errors),
        (3, 3, 0)
    );

    resumed.start_search(query(root, 1, 1, "a.wav", 10));
    let results = run_search(&mut resumed, &queue);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].hits[0].path, root.join("a/a.wav"));
    assert_eq!(store.publications().len(), 1);
}

#[test]
fn building_resume_merges_retained_nodes_before_complete_publication() {
    let root = Path::new("/lib");
    let old_nodes = vec![
        node("old", EntryKind::Dir),
        node("old/keep.wav", EntryKind::File),
    ];
    let (mut state, _clock, queue, store) = index_state_with_store();
    store.seed(StoredIndex {
        active: Some(LibrarySnapshot {
            generation: 1,
            nodes: old_nodes.clone(),
        }),
        checkpoint: Some(ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Building,
            working: vec![node("new.wav", EntryKind::File)],
            retained: old_nodes,
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: Vec::new(),
            directories: 1,
            files: 1,
            errors: 0,
            skipped: 0,
        }),
    });

    state.start_scan(root, 2);
    assert!(state.next_dir().is_none());
    state.finish_scan();
    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Complete
    );

    let published = store.publications().last().unwrap().clone();
    assert!(
        published
            .nodes
            .iter()
            .any(|node| node.path == Path::new("new.wav"))
    );
    assert!(
        published
            .nodes
            .iter()
            .any(|node| node.path == Path::new("old/keep.wav")),
        "a non-authoritative retained subtree survives the resumed Complete scan"
    );
    state.start_search(query(root, 2, 1, "keep", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results[0].hits[0].path, root.join("old/keep.wav"));
}

#[test]
fn loaded_snapshot_preserves_bounded_latest_wins_and_unicode_search() {
    let root = Path::new("/lib");
    let mut old_nodes = vec![
        node("alpha", EntryKind::Dir),
        node("alpha/nested", EntryKind::Dir),
        node("alpha/nested/ẞASS_Kick.wav", EntryKind::File),
        node("z.wav", EntryKind::File),
    ];
    for n in 0..SEARCH_CHUNK + 20 {
        old_nodes.push(node(&format!("bulk/s{n:04}.wav"), EntryKind::File));
    }
    let (mut state, _clock, queue, store) = index_state_with_store();
    store.seed(StoredIndex {
        active: Some(LibrarySnapshot {
            generation: 1,
            nodes: old_nodes.clone(),
        }),
        checkpoint: Some(ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Building,
            working: Vec::new(),
            retained: old_nodes,
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: Vec::new(),
            directories: 1,
            files: (SEARCH_CHUNK + 22) as u64,
            errors: 0,
            skipped: 0,
        }),
    });
    state.start_scan(root, 2);
    assert!(state.next_dir().is_none());
    state.finish_scan();
    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Complete
    );

    for query_id in 1..10 {
        state.start_search(query(root, 2, query_id, "s0", 10));
    }
    let results = run_search(&mut state, &queue);
    assert_eq!(results.len(), 1, "only the newest query answers");
    assert_eq!(results[0].query_id, 9);
    assert_eq!(results[0].hits.len(), 10);
    assert!(results[0].truncated);
    let first_hits = results[0].hits.clone();

    state.start_search(query(root, 2, 10, "s0", 10));
    let repeated = run_search(&mut state, &queue);
    assert_eq!(
        repeated[0].hits, first_hits,
        "restored ordering is deterministic"
    );
    state.start_search(query(root, 2, 9, "s0", 10));
    assert!(
        run_search(&mut state, &queue).is_empty(),
        "a duplicate/older id is stale"
    );

    state.start_search(query(root, 2, 11, "ßa", 10));
    let unicode = run_search(&mut state, &queue);
    assert_eq!(unicode[0].hits.len(), 1);
    let hit = &unicode[0].hits[0];
    assert_eq!(hit.name, "ẞASS_Kick.wav");
    assert_eq!(&hit.name[hit.matched.clone()], "ẞA");
    assert!(hit.name.is_char_boundary(hit.matched.start));
    assert!(hit.name.is_char_boundary(hit.matched.end));

    state.start_search(query(root, 1, 12, "s0", 10));
    assert!(run_search(&mut state, &queue).is_empty());
    state.start_search(query(Path::new("/other"), 2, 13, "s0", 10));
    assert!(run_search(&mut state, &queue).is_empty());
}

#[test]
fn urgent_overlay_preserves_retained_subtrees_on_complete_resume() {
    let root = Path::new("/lib");
    let old_nodes = vec![
        node("failed", EntryKind::Dir),
        node("failed/old.wav", EntryKind::File),
        node("keep", EntryKind::Dir),
        node("keep/keep.wav", EntryKind::File),
    ];
    let (mut state, _clock, queue, store) = index_state_with_store();
    store.seed(StoredIndex {
        active: Some(LibrarySnapshot {
            generation: 1,
            nodes: old_nodes.clone(),
        }),
        checkpoint: Some(ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Building,
            working: Vec::new(),
            retained: old_nodes,
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: Vec::new(),
            directories: 1,
            files: 0,
            errors: 0,
            skipped: 0,
        }),
    });
    state.start_scan(root, 2);
    observe_urgent(
        &mut state,
        &root.join("failed"),
        1,
        Ok(Reading {
            entries: Vec::new(),
            entry_skips: 1,
        }),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let terminal = drain_statuses(&queue).last().unwrap().clone();
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert_eq!(
        terminal.errors, 0,
        "urgent errors do not change scan coverage"
    );
    assert_eq!(
        state.active().unwrap().arena.relative_files(),
        [
            PathBuf::from("failed/old.wav"),
            PathBuf::from("keep/keep.wav")
        ]
    );
}

#[test]
fn publish_failure_keeps_the_complete_snapshot_searchable() {
    let root = Path::new("/lib");
    let (mut state, _clock, queue, store) = index_state_with_store();
    store.set_failures(false, true);
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("a.wav"))]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();

    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Complete
    );
    assert!(store.publications().is_empty());
    assert_eq!(state.active().unwrap().generation, 1);
    state.start_search(query(root, 1, 1, "a.wav", 10));
    let results = run_search(&mut state, &queue);
    assert_eq!(results[0].hits[0].path, root.join("a.wav"));
}

#[test]
fn degraded_checkpoint_retries_in_a_new_generation_without_deleting_retained_files() {
    let root = Path::new("/lib");
    let old_nodes = vec![
        node("old", EntryKind::Dir),
        node("old/keep.wav", EntryKind::File),
        node("old/unscanned.wav", EntryKind::File),
    ];
    let (mut state, _clock, _queue, store) = index_state_with_store();
    store.seed(StoredIndex {
        active: Some(LibrarySnapshot {
            generation: 1,
            nodes: old_nodes.clone(),
        }),
        checkpoint: Some(ScanCheckpoint {
            generation: 2,
            coverage: ScanCoverage::Degraded,
            working: vec![node("new.wav", EntryKind::File)],
            retained: old_nodes,
            remaining: Vec::new(),
            visited: vec![PathBuf::new()],
            authoritative: vec![PathBuf::new()],
            directories: 1,
            files: 1,
            errors: 1,
            skipped: 0,
        }),
    });

    state.start_scan(root, 3);
    scan_read(&mut state, root, 1, Err("root failed".into()));
    assert!(state.next_dir().is_none());
    state.finish_scan();
    let degraded = store.checkpoints().last().cloned().unwrap();
    assert_eq!(degraded.coverage, ScanCoverage::Degraded);
    assert!(
        degraded
            .working
            .iter()
            .any(|node| node.path == Path::new("old/unscanned.wav"))
    );
    assert_eq!(store.stored().active.unwrap().generation, 1);
    assert_eq!(store.resume_generation(), None);
    drop(state);

    let (sink, queue, _wake) = event_channel();
    let clock = ManualClock::new();
    let mut retry = IndexState::new(sink, Arc::new(clock), Arc::new(store.clone()));
    retry.start_scan(root, 4);
    scan_read(
        &mut retry,
        root,
        1,
        reading(vec![directory(&root.join("old"))]),
    );
    scan_read(
        &mut retry,
        &root.join("old"),
        2,
        reading(vec![
            file(&root.join("old/keep.wav")),
            file(&root.join("old/unscanned.wav")),
        ]),
    );
    assert!(retry.next_dir().is_none());
    retry.finish_scan();
    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Complete
    );
    let publications = store.publications();
    let published = publications.last().unwrap();
    assert_eq!(published.generation, 4);
    assert!(
        published
            .nodes
            .iter()
            .any(|node| node.path == Path::new("old/unscanned.wav"))
    );
    assert!(
        !published
            .nodes
            .iter()
            .any(|node| node.path == Path::new("new.wav"))
    );
}

#[test]
fn checkpoints_use_bounded_reads_and_time_without_counting_urgent_reads() {
    let root = Path::new("/lib");
    let (mut state, clock, _queue, store) = index_state_with_store();
    state.start_scan(root, 1);
    scan_read(&mut state, root, 1, reading(Vec::new()));
    assert!(store.checkpoints().is_empty());

    clock.advance(CHECKPOINT_INTERVAL);
    observe_urgent(&mut state, root, 2, reading(Vec::new()));
    assert_eq!(store.checkpoints().len(), 1);
    assert_eq!(store.checkpoints()[0].directories, 1);

    for revision in 3..3 + CHECKPOINT_READS {
        observe(&mut state, root, revision as u64, reading(Vec::new()));
    }
    assert_eq!(store.checkpoints().len(), 2);
}

#[test]
fn tempo_waits_for_complete_and_is_submitted_in_bounded_chunks() {
    let root = Path::new("/lib");
    let (mut state, _clock, queue, _store, analysis) = index_state_with_analysis();
    state.start_scan(root, 1);
    assert_eq!(analysis.cancel_background_calls(), 1);
    assert!(analysis.requests().is_empty());
    assert!(!state.has_tempo());

    let entries = (0..TEMPO_CHUNK + 2)
        .map(|n| file(&root.join(format!("{n:03}.wav"))))
        .collect();
    scan_read(&mut state, root, 1, reading(entries));
    assert!(analysis.requests().is_empty(), "Building submitted tempo");
    assert!(state.next_dir().is_none());
    state.finish_scan();
    let terminal = drain_statuses(&queue).last().unwrap().clone();
    assert_eq!(terminal.coverage, ScanCoverage::Complete);
    assert!(terminal.tempo_running);
    assert!(state.has_tempo());
    assert!(
        analysis.requests().is_empty(),
        "finish_scan monopolized the worker with the whole warm-up"
    );

    state.tempo_chunk();
    let requests = analysis.requests();
    assert_eq!(requests.len(), TEMPO_CHUNK);
    assert!(state.has_tempo());
    for (n, request) in requests.iter().enumerate() {
        assert_eq!(request.path, root.join(format!("{n:03}.wav")));
        assert_eq!(request.kinds, [FacetKind::Tempo]);
        assert_eq!(request.priority, Priority::Background);
    }

    state.start_scan(root, 2);
    assert_eq!(analysis.cancel_background_calls(), 2);
    assert!(!state.has_tempo());
    assert!(
        !drain_statuses(&queue).last().unwrap().tempo_running,
        "a newer scan clears the previous generation's tempo status"
    );
    state.tempo_chunk();
    assert_eq!(analysis.requests().len(), TEMPO_CHUNK);
}

#[test]
fn tempo_status_reports_settled_progress_with_the_existing_throttle() {
    let root = Path::new("/lib");
    let (mut state, clock, queue, _store, analysis) = index_state_with_analysis();
    state.start_scan(root, 1);
    analysis.set_background_pending(2);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![
            file(&root.join("a.wav")),
            file(&root.join("b.wav")),
            file(&root.join("c.wav")),
        ]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let initial = drain_statuses(&queue).last().unwrap().clone();
    assert!(initial.tempo_running);
    assert_eq!(initial.tempo_total, 3);
    assert_eq!(initial.tempo_completed, 0);

    state.tempo_chunk();
    state.tempo_chunk();
    assert!(
        queue.drain().count() == 0,
        "progress is not emitted before the interval"
    );

    clock.advance(PROGRESS_INTERVAL);
    state.tempo_chunk();
    let progress = next_status(&queue);
    assert!(progress.tempo_running);
    assert_eq!(progress.tempo_total, 3);
    assert_eq!(progress.tempo_completed, 1);

    analysis.set_background_pending(1);
    clock.advance(PROGRESS_INTERVAL);
    state.tempo_chunk();
    let later = next_status(&queue);
    assert_eq!(later.tempo_total, 3);
    assert_eq!(later.tempo_completed, 2);

    analysis.set_background_pending(0);
    state.tempo_chunk();
    let finished = next_status(&queue);
    assert!(!finished.tempo_running);
    assert_eq!(finished.tempo_total, 0);
    assert_eq!(finished.tempo_completed, 0);
}

#[test]
fn tempo_status_waits_for_background_idle_after_all_requests_fail() {
    let root = Path::new("/lib");
    let (mut state, _clock, queue, _store, analysis) = index_state_with_analysis();
    analysis.set_background_busy(true);
    analysis.script(FacetKind::Tempo, Err("no beat found".into()));
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("a.wav")), file(&root.join("b.wav"))]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let running = drain_statuses(&queue).last().unwrap().clone();
    assert_eq!(running.coverage, ScanCoverage::Complete);
    assert!(running.tempo_running);

    state.tempo_chunk();
    assert_eq!(analysis.requests().len(), 2, "both files were submitted");
    assert!(state.has_tempo());
    assert!(state.tempo_submitted());
    let events: Vec<_> = queue.drain().collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AdapterEvent::FacetFailed { .. }))
            .count(),
        2,
        "provider failure is a normal empty BPM result"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AdapterEvent::IndexStatusChanged { .. })),
        "submission alone must not clear the running status"
    );

    analysis.set_background_pending(0);
    assert_eq!(analysis.background_pending(), 0);
    assert!(
        !analysis.background_idle(),
        "cancellation cleanup keeps the final wait open with zero progress-pending work"
    );
    analysis.set_background_busy(false);
    state.tempo_chunk();
    assert!(!state.has_tempo());
    let finished = drain_statuses(&queue);
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].coverage, ScanCoverage::Complete);
    assert!(!finished[0].tempo_running);
}

#[test]
fn degraded_scan_neither_prunes_nor_enumerates_tempo() {
    let root = Path::new("/lib");
    let (mut state, _clock, queue, store, analysis) = index_state_with_analysis();
    seed_facet(&store, "old.wav");
    state.start_scan(root, 1);
    scan_read(&mut state, root, 1, Err("root failed".into()));
    assert!(state.next_dir().is_none());
    state.finish_scan();

    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Degraded
    );
    assert!(stored_facet(&store, "old.wav").is_some());
    assert!(!state.has_tempo());
    assert!(analysis.requests().is_empty());
}

#[test]
fn complete_scan_prunes_missing_facets_before_tempo_submission() {
    let root = Path::new("/lib");
    let (mut state, _clock, _queue, store, analysis) = index_state_with_analysis();
    seed_facet(&store, "keep.wav");
    seed_facet(&store, "gone.wav");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("keep.wav"))]),
    );
    assert!(state.next_dir().is_none());
    state.finish_scan();

    assert!(stored_facet(&store, "keep.wav").is_some());
    assert!(stored_facet(&store, "gone.wav").is_none());
    state.tempo_chunk();
    let requests = analysis.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, root.join("keep.wav"));
    assert!(!state.has_tempo());
}

#[test]
fn reindex_clears_tempo_on_the_index_worker() {
    let root = Path::new("/lib");
    let (mut state, _clock, queue, store, analysis) = index_state_with_analysis();
    seed_facet(&store, "old.wav");
    state.start_scan_with_reindex(root, 1, true);

    assert!(stored_facet(&store, "old.wav").is_none());
    assert_eq!(analysis.cancel_background_calls(), 1);
    assert!(analysis.requests().is_empty());
    scan_read(&mut state, root, 1, reading(Vec::new()));
    assert!(state.next_dir().is_none());
    state.finish_scan();
    assert_eq!(
        drain_statuses(&queue).last().unwrap().coverage,
        ScanCoverage::Complete
    );
}

#[test]
fn failed_reindex_clear_degrades_without_poisoning_checkpoints() {
    let root = Path::new("/lib");
    let (mut state, _clock, queue, store, analysis) = index_state_with_analysis();
    seed_facet(&store, "old.wav");
    store.set_failures(false, true);
    state.start_scan_with_reindex(root, 1, true);
    assert!(
        stored_facet(&store, "old.wav").is_none(),
        "a failed clear still invalidates old facet reads"
    );
    assert_eq!(
        state.checkpoint_value().unwrap().errors,
        0,
        "clear failure is not a traversal error and must not poison resume"
    );
    scan_read(&mut state, root, 1, reading(Vec::new()));
    assert!(state.next_dir().is_none());
    state.finish_scan();

    let terminal = drain_statuses(&queue).last().unwrap().clone();
    assert_eq!(terminal.coverage, ScanCoverage::Degraded);
    assert_eq!(terminal.errors, 1);
    assert!(!state.has_tempo());
    assert!(analysis.requests().is_empty());
}

#[test]
fn finish_scan_reloads_the_published_state_when_the_store_advanced() {
    let (mut state, _clock, _queue, store) = index_state_with_store();
    let root = Path::new("/music");
    state.start_scan(root, 1);
    scan_read(
        &mut state,
        root,
        1,
        reading(vec![file(&root.join("ours.wav"))]),
    );
    assert!(state.next_dir().is_none());

    // Another instance published a newer generation while our scan ran; sessions are opened
    // per operation, so the store changed underneath us.
    store
        .publish(&LibrarySnapshot {
            generation: 2,
            nodes: vec![node("theirs.wav", EntryKind::File)],
        })
        .unwrap();

    state.finish_scan();

    // Our stale publish was skipped and the published state was reloaded instead.
    assert_eq!(
        store.publications().len(),
        1,
        "only the other instance published"
    );
    let active = state.active().expect("the reloaded active snapshot");
    assert_eq!(active.generation, 2);
    assert_eq!(
        active.arena.live_len(),
        2,
        "the root and the published file"
    );
}

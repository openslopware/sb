//! Filesystem [`Library`] adapter (ADR-0027…0029).

mod arena;
mod index;
mod listing;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sb_core::{
    AdapterEvent, Analysis, EventSink, IndexSearchQuery, IndexSnapshotStore, Library, SystemClock,
};

use crate::index::{ClockHandle, IndexState, Observation, ObservationOrigin, PROGRESS_INTERVAL};
use crate::listing::Reading;

const URGENT_RETRY: Duration = Duration::from_millis(10);

type Reader = Arc<dyn Fn(&Path) -> Result<Reading, String> + Send + Sync>;

#[derive(Debug)]
enum InteractiveRequest {
    List(PathBuf),
    Shutdown,
}

#[derive(Debug)]
enum IndexRequest {
    Scan {
        root: PathBuf,
        generation: u64,
        reindex: bool,
    },
    Search {
        query: IndexSearchQuery,
    },
    Observe(Observation),
    Shutdown,
}

#[derive(Default)]
struct ScanState {
    root: Option<PathBuf>,
    started: bool,
    resume: Option<u64>,
    reindex: bool,
}

#[derive(Default)]
struct Shared {
    generation: AtomicU64,
    revision: AtomicU64,
    scan_lock: Mutex<ScanState>,
    urgent: AtomicUsize,
    cancel: AtomicBool,
    #[cfg(test)]
    urgent_wait: Mutex<Option<Sender<()>>>,
    #[cfg(test)]
    finish_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    #[cfg(test)]
    search_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl Shared {
    fn next_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn read_generation(&self) -> u64 {
        let _guard = lock(&self.scan_lock);
        self.generation.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn notify_urgent_wait(&self) {
        if let Some(sender) = lock(&self.urgent_wait).take() {
            let _ = sender.send(());
        }
    }

    #[cfg(test)]
    fn wait_at_finish_check(&self) {
        if let Some((entered, release)) = lock(&self.finish_gate).take() {
            let _ = entered.send(());
            let _ = release.recv();
        }
    }

    #[cfg(test)]
    fn wait_at_search_check(&self) {
        if let Some((entered, release)) = lock(&self.search_gate).take() {
            let _ = entered.send(());
            let _ = release.recv();
        }
    }
}

/// Optional worker integrations selected by the composition root.
#[derive(Default)]
pub struct FsLibraryOptions {
    /// Suppress the first checkpoint resume and clear tempo facets on the index worker.
    pub reindex: bool,
    /// Submit tempo requests only after a zero-error Complete publication.
    pub analysis: Option<Arc<dyn Analysis + Send + Sync>>,
}

/// Independent interactive and background-index workers over a root-bound snapshot store.
///
/// Requests are matched by the path as given, without canonicalisation; the composition root keys
/// persistence separately by canonical root. One adapter serves one browse root. Dropping the
/// adapter signals both workers to checkpoint and abandon queued work at their next directory
/// boundary, then joins them with a bounded timeout so the index worker can persist its final
/// checkpoint and close the SQLite connection cleanly. The timeout protects frontend shutdown
/// from kernel-hung I/O on slow or network filesystems.
pub struct FsLibrary {
    interactive: Sender<InteractiveRequest>,
    index: Sender<IndexRequest>,
    pending: Arc<Mutex<HashSet<PathBuf>>>,
    shared: Arc<Shared>,
    store: Arc<dyn IndexSnapshotStore>,
    workers: Mutex<Option<Vec<JoinHandle<()>>>>,
}

/// How long `Drop` waits for workers to finish their final checkpoint and SQLite cleanup.
/// Beyond this, shutdown proceeds without them to avoid hanging on kernel-hung I/O.
const WORKER_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

struct Workers {
    handles: Vec<JoinHandle<()>>,
}

impl Workers {
    #[cfg(test)]
    fn join(self) {
        for handle in self.handles {
            handle.join().expect("library worker panicked");
        }
    }
}

impl FsLibrary {
    pub fn new(sink: EventSink, store: Arc<dyn IndexSnapshotStore>) -> Self {
        Self::with_options(sink, store, FsLibraryOptions::default())
    }

    pub fn with_options(
        sink: EventSink,
        store: Arc<dyn IndexSnapshotStore>,
        options: FsLibraryOptions,
    ) -> Self {
        let reader: Reader = Arc::new(listing::read_listing);
        let clock: ClockHandle = Arc::new(SystemClock);
        let (library, workers) =
            Self::with_dependencies_options(sink, clock, reader, store, options);
        *library
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(workers.handles);
        library
    }

    #[cfg(test)]
    fn with_dependencies(
        sink: EventSink,
        clock: ClockHandle,
        reader: Reader,
        store: Arc<dyn IndexSnapshotStore>,
    ) -> (Self, Workers) {
        Self::with_dependencies_options(sink, clock, reader, store, FsLibraryOptions::default())
    }

    fn with_dependencies_options(
        sink: EventSink,
        clock: ClockHandle,
        reader: Reader,
        store: Arc<dyn IndexSnapshotStore>,
        options: FsLibraryOptions,
    ) -> (Self, Workers) {
        let reindex = options.reindex;
        let analysis = options.analysis;
        let (interactive, interactive_queue) = mpsc::channel();
        let (index, index_queue) = mpsc::channel();
        let pending = Arc::new(Mutex::new(HashSet::new()));
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(store.generation()),
            scan_lock: Mutex::new(ScanState {
                resume: if reindex {
                    None
                } else {
                    store.resume_generation()
                },
                reindex,
                ..ScanState::default()
            }),
            ..Shared::default()
        });

        let interactive_worker = {
            let pending = pending.clone();
            let shared = shared.clone();
            let index = index.clone();
            let reader = reader.clone();
            let sink = sink.clone();
            thread::Builder::new()
                .name("sb-library-interactive".into())
                .spawn(move || {
                    run_interactive(
                        &interactive_queue,
                        &pending,
                        &index,
                        &sink,
                        &reader,
                        &shared,
                    );
                })
                .expect("spawning the interactive library worker")
        };
        let index_worker = {
            let shared = shared.clone();
            let worker_store = store.clone();
            thread::Builder::new()
                .name("sb-library-index".into())
                .spawn(move || {
                    run_index(
                        &index_queue,
                        sink,
                        clock,
                        &reader,
                        &shared,
                        worker_store,
                        analysis,
                    )
                })
                .expect("spawning the index library worker")
        };

        (
            Self {
                interactive,
                index,
                pending,
                shared,
                store,
                workers: Mutex::new(None),
            },
            Workers {
                handles: vec![interactive_worker, index_worker],
            },
        )
    }
}

impl Library for FsLibrary {
    fn list(&self, dir: &Path) {
        if !lock(&self.pending).insert(dir.to_path_buf()) {
            return;
        }
        if self
            .interactive
            .send(InteractiveRequest::List(dir.to_path_buf()))
            .is_err()
        {
            lock(&self.pending).remove(dir);
            log::error!(
                "interactive library worker is gone; dropping request for {}",
                dir.display()
            );
        }
    }

    fn scan(&self, root: &Path) -> bool {
        let mut scan = lock(&self.shared.scan_lock);
        if self.shared.cancel.load(Ordering::SeqCst) {
            return false;
        }
        if scan.root.as_deref().is_some_and(|bound| bound != root) {
            log::error!(
                "one FsLibrary serves one root; rejecting {}",
                root.display()
            );
            return false;
        }
        // Sessions are opened per operation, so another instance may have published since
        // this process read the floor at construction; refresh it before allocating.
        self.shared
            .generation
            .fetch_max(self.store.generation(), Ordering::SeqCst);
        let next = self.shared.generation.load(Ordering::SeqCst) + 1;
        let generation = if scan.started || scan.reindex {
            next
        } else {
            scan.resume.unwrap_or(next)
        };
        if self
            .index
            .send(IndexRequest::Scan {
                root: root.to_path_buf(),
                generation,
                reindex: scan.reindex,
            })
            .is_err()
        {
            log::error!("index worker is gone; dropping scan for {}", root.display());
            return false;
        }
        if !scan.started {
            scan.started = true;
            scan.root = Some(root.to_path_buf());
            scan.resume = None;
            scan.reindex = false;
        }
        self.shared.generation.store(generation, Ordering::SeqCst);
        true
    }

    fn search(&self, query: IndexSearchQuery) -> bool {
        let _guard = lock(&self.shared.scan_lock);
        if self.shared.cancel.load(Ordering::SeqCst) {
            return false;
        }
        if self.index.send(IndexRequest::Search { query }).is_err() {
            log::error!("index worker is gone; dropping library search");
            return false;
        }
        true
    }
}

impl Drop for FsLibrary {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
        let _ = self.interactive.send(InteractiveRequest::Shutdown);
        let _ = self.index.send(IndexRequest::Shutdown);

        // Join the workers with a bounded timeout. This gives the index worker time to persist
        // its final checkpoint (IndexState::drop) and close the SQLite connection cleanly,
        // preventing WAL sidecar files from being left behind on SIGTERM/SIGINT. The timeout
        // ensures shutdown never hangs indefinitely on kernel-hung I/O.
        let handles = self
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handles) = handles {
            join_with_timeout(handles, WORKER_JOIN_TIMEOUT);
        }
    }
}

/// Joins worker threads, waiting at most `timeout` for all of them to finish. Workers that do
/// not finish within the timeout are detached (their `JoinHandle`s dropped) so shutdown can
/// proceed. This prevents a kernel-hung filesystem read from blocking process exit indefinitely.
fn join_with_timeout(handles: Vec<JoinHandle<()>>, timeout: Duration) {
    let (done_tx, done_rx) = mpsc::channel();
    let joiner = thread::Builder::new()
        .name("sb-library-joiner".into())
        .spawn(move || {
            for handle in handles {
                let _ = handle.join();
            }
            let _ = done_tx.send(());
        });
    let Ok(joiner) = joiner else {
        return;
    };
    match done_rx.recv_timeout(timeout) {
        Ok(()) => {
            let _ = joiner.join();
        }
        Err(_) => {
            // Timeout: detach the joiner (and the workers it is waiting on). Dropping the
            // JoinHandle detaches the thread; the process may exit while workers finish.
            drop(joiner);
            log::warn!(
                "library workers did not finish within {:?}; detaching them for shutdown",
                timeout
            );
        }
    }
}

struct UrgentGuard<'a>(&'a AtomicUsize);

impl<'a> UrgentGuard<'a> {
    fn begin(urgent: &'a AtomicUsize) -> Self {
        urgent.fetch_add(1, Ordering::SeqCst);
        Self(urgent)
    }
}

impl Drop for UrgentGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn run_interactive(
    queue: &Receiver<InteractiveRequest>,
    pending: &Mutex<HashSet<PathBuf>>,
    index: &Sender<IndexRequest>,
    sink: &EventSink,
    reader: &Reader,
    shared: &Shared,
) {
    while let Ok(request) = queue.recv() {
        if shared.cancel.load(Ordering::SeqCst) {
            break;
        }
        let InteractiveRequest::List(dir) = request else {
            break;
        };
        lock(pending).remove(&dir);
        let generation = shared.read_generation();
        let revision = shared.next_revision();
        let urgent = UrgentGuard::begin(&shared.urgent);
        let result = reader(&dir);
        let event_result = match &result {
            Ok(reading) => Ok(reading.dir_entries()),
            Err(error) => Err(error.clone()),
        };
        if !shared.cancel.load(Ordering::SeqCst)
            && index
                .send(IndexRequest::Observe(Observation {
                    dir: dir.clone(),
                    generation,
                    revision,
                    origin: ObservationOrigin::Urgent,
                    result,
                }))
                .is_err()
        {
            log::debug!("index worker stopped before an urgent observation was delivered");
        }
        drop(urgent);
        if !shared.cancel.load(Ordering::SeqCst) {
            sink.emit(AdapterEvent::DirListed {
                dir,
                result: event_result,
            });
        }
    }
}

fn run_index(
    queue: &Receiver<IndexRequest>,
    sink: EventSink,
    clock: ClockHandle,
    reader: &Reader,
    shared: &Shared,
    store: Arc<dyn IndexSnapshotStore>,
    analysis: Option<Arc<dyn Analysis + Send + Sync>>,
) {
    let mut state = IndexState::with_analysis(sink, clock, store, analysis);
    loop {
        if shared.cancel.load(Ordering::SeqCst) {
            break;
        }
        match queue.try_recv() {
            Ok(request) => {
                if !handle_index_request(&mut state, request) {
                    break;
                }
                continue;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }

        if state.search_ready() {
            // Analogous to scan publication: emit only when no newer request is already
            // queued. A drained request may supersede the search (newer query, rescan) or
            // leave it untouched (observation), in which case the next pass emits.
            #[cfg(test)]
            shared.wait_at_search_check();
            match queue.try_recv() {
                Ok(request) => {
                    if !handle_index_request(&mut state, request) {
                        break;
                    }
                }
                Err(TryRecvError::Empty) => state.emit_search(),
                Err(TryRecvError::Disconnected) => break,
            }
            continue;
        }

        if state.has_search() {
            state.search_chunk();
            continue;
        }

        if state.has_tempo() {
            // Submit bounded batches, draining index requests between them. Once everything is
            // submitted, wait for either an index request or the next background-idle poll instead
            // of spinning while the analysis engine drains.
            if state.tempo_submitted() {
                match queue.recv_timeout(PROGRESS_INTERVAL) {
                    Ok(request) => {
                        if !handle_index_request(&mut state, request) {
                            break;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            state.tempo_chunk();
            continue;
        }

        if !state.has_traversal() {
            match queue.recv() {
                Ok(request) => {
                    if !handle_index_request(&mut state, request) {
                        break;
                    }
                }
                Err(_) => break,
            }
            continue;
        }

        if shared.urgent.load(Ordering::SeqCst) > 0 {
            #[cfg(test)]
            shared.notify_urgent_wait();
            match queue.recv_timeout(URGENT_RETRY) {
                Ok(request) => {
                    if !handle_index_request(&mut state, request) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            continue;
        }

        let Some(dir) = state.next_dir() else {
            if shared.urgent.load(Ordering::SeqCst) == 0 {
                #[cfg(test)]
                shared.wait_at_finish_check();
                match queue.try_recv() {
                    Ok(request) => {
                        if !handle_index_request(&mut state, request) {
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => state.finish_scan(),
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            continue;
        };
        let generation = state.generation();
        let revision = shared.next_revision();
        let result = reader(&dir);
        if shared.cancel.load(Ordering::SeqCst) {
            break;
        }
        let observation = Observation {
            dir,
            generation,
            revision,
            origin: ObservationOrigin::Scan,
            result,
        };
        loop {
            match queue.try_recv() {
                Ok(request) => {
                    if !handle_index_request(&mut state, request) {
                        return;
                    }
                    if state.generation() != generation {
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if shared.cancel.load(Ordering::SeqCst) {
            break;
        }
        if state.generation() == generation && state.has_traversal() {
            state.observe(observation);
        }
    }
}

fn handle_index_request(state: &mut IndexState, request: IndexRequest) -> bool {
    match request {
        IndexRequest::Scan {
            root,
            generation,
            reindex,
        } => state.start_scan_with_reindex(&root, generation, reindex),
        IndexRequest::Search { query } => state.start_search(query),
        IndexRequest::Observe(observation) => state.observe(observation),
        IndexRequest::Shutdown => return false,
    }
    true
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;

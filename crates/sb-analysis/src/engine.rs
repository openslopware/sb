use std::collections::{HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use sb_core::{
    AdapterEvent, Analysis, CancelToken, EventSink, FacetKind, FacetStore, Priority,
    SelectionPolicy,
};

use crate::cache::{LruFacetStore, TieredFacetStore};
use crate::plan;
use crate::registry::Registry;

const CACHED_FILES: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// One `Analysis::request`, normalised: `kinds` deduplicated, in request order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Request {
    pub path: PathBuf,
    pub kinds: Vec<FacetKind>,
    pub priority: Priority,
}

struct Running {
    request: Request,
    cancel: CancelToken,
    /// An identical request arrived after the job's latest event, so it runs again when the job
    /// ends having reported nothing more. Cleared under the lanes lock by each emit.
    replay: bool,
}

/// Scheduling state, shared by callers of the port and the worker.
///
/// Every cancel happens under this lock, and every emit checks its job's token under it, so
/// once `request` returns, a superseded job cannot emit again.
#[derive(Default)]
struct Lanes {
    running: Option<Running>,
    /// At most one: a newer Interactive request replaces the queued one.
    interactive: Option<Request>,
    background: VecDeque<Request>,
    background_queued: HashSet<Request>,
    closed: bool,
}

impl Lanes {
    fn queue_background(&mut self, request: Request, front: bool) {
        if !self.background_queued.insert(request.clone()) {
            return;
        }
        if front {
            self.background.push_front(request);
        } else {
            self.background.push_back(request);
        }
    }

    fn submit(&mut self, request: Request) {
        match request.priority {
            Priority::Interactive => self.submit_interactive(request),
            Priority::Background => self.queue_background(request, false),
        }
    }

    fn submit_interactive(&mut self, request: Request) {
        if let Some(running) = &mut self.running
            && running.request == request
            && !running.cancel.is_cancelled()
        {
            running.replay = true;
            self.interactive = None;
            return;
        }
        self.interactive = Some(request);
        if let Some(running) = &self.running
            && !running.cancel.is_cancelled()
        {
            running.cancel.cancel();
            if running.request.priority == Priority::Background {
                let request = running.request.clone();
                self.queue_background(request, true);
            }
        }
    }

    fn cancel_background(&mut self) {
        self.background.clear();
        self.background_queued.clear();
        if let Some(running) = &self.running
            && running.request.priority == Priority::Background
        {
            running.cancel.cancel();
        }
    }

    fn next(&mut self) -> Option<Request> {
        let next = self
            .interactive
            .take()
            .or_else(|| self.background.pop_front());
        if let Some(request) = &next
            && request.priority == Priority::Background
        {
            self.background_queued.remove(request);
        }
        next
    }
}

struct Shared {
    lanes: Mutex<Lanes>,
    work: Condvar,
    sink: EventSink,
}

impl Shared {
    fn lanes(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn background_pending(&self) -> u64 {
        let lanes = self.lanes();
        lanes.background.len() as u64
            + u64::from(lanes.running.as_ref().is_some_and(|running| {
                running.request.priority == Priority::Background && !running.cancel.is_cancelled()
            }))
    }

    fn background_idle(&self) -> bool {
        let lanes = self.lanes();
        lanes.background.is_empty()
            && lanes
                .running
                .as_ref()
                .is_none_or(|running| running.request.priority != Priority::Background)
    }

    /// Blocks until there is a job or the engine is dropped.
    fn next_job(&self) -> Option<(Request, CancelToken)> {
        let mut lanes = self.lanes();
        loop {
            if lanes.closed {
                return None;
            }
            if let Some(request) = lanes.next() {
                let cancel = CancelToken::new();
                lanes.running = Some(Running {
                    request: request.clone(),
                    cancel: cancel.clone(),
                    replay: false,
                });
                return Some((request, cancel));
            }
            lanes = self
                .work
                .wait(lanes)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Reports a job's facet events, unless the job was cancelled. The lane lock stays held through
/// `sink.emit`, making `cancel_background` an emission barrier: earlier events are already queued
/// before cancellation returns, and later ones are suppressed.
pub(crate) struct Reporter {
    shared: Arc<Shared>,
    cancel: CancelToken,
    pub(crate) priority: Priority,
}

impl Reporter {
    pub fn emit(&self, event: AdapterEvent) {
        let mut lanes = self.shared.lanes();
        if self.cancel.is_cancelled() {
            return;
        }
        // Not cancelled, so this job is the running one.
        if let Some(running) = &mut lanes.running {
            running.replay = false;
        }
        self.shared.sink.emit(event);
    }
}

/// The `Analysis` adapter: one worker thread runs one request at a time through the staged
/// planner (see the crate docs).
///
/// Dropping the engine cancels the running job and joins the worker.
pub struct Engine {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn new(sink: EventSink, registry: Registry, policy: Arc<dyn SelectionPolicy>) -> Self {
        Self::with_store(
            sink,
            registry,
            policy,
            Arc::new(LruFacetStore::new(CACHED_FILES)),
        )
    }

    /// Injects a complete facet cache. Paths are absolute unless the caller uses
    /// [`Engine::with_tempo_store`], which also keeps peaks and properties in the local LRU.
    pub fn with_store(
        sink: EventSink,
        registry: Registry,
        policy: Arc<dyn SelectionPolicy>,
        store: Arc<dyn FacetStore>,
    ) -> Self {
        Self::with_store_and_root(sink, registry, policy, None, store)
    }

    /// Persists tempo beneath `root` while retaining the existing LRU for other facet kinds.
    pub fn with_tempo_store(
        sink: EventSink,
        registry: Registry,
        policy: Arc<dyn SelectionPolicy>,
        root: &Path,
        store: Arc<dyn FacetStore>,
    ) -> Self {
        Self::with_store_and_root(
            sink,
            registry,
            policy,
            Some(root.to_path_buf()),
            Arc::new(TieredFacetStore::new(store, CACHED_FILES)),
        )
    }

    fn with_store_and_root(
        sink: EventSink,
        registry: Registry,
        policy: Arc<dyn SelectionPolicy>,
        root: Option<PathBuf>,
        store: Arc<dyn FacetStore>,
    ) -> Self {
        let shared = Arc::new(Shared {
            lanes: Mutex::default(),
            work: Condvar::new(),
            sink,
        });
        let worker = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("sb-analysis".into())
                .spawn(move || {
                    while let Some((request, cancel)) = shared.next_job() {
                        let reporter = Reporter {
                            shared: shared.clone(),
                            cancel: cancel.clone(),
                            priority: request.priority,
                        };
                        plan::run(
                            &request,
                            root.as_deref(),
                            &registry,
                            policy.as_ref(),
                            store.as_ref(),
                            &cancel,
                            &reporter,
                        );
                        let mut lanes = shared.lanes();
                        if let Some(running) = lanes.running.take()
                            && running.replay
                            && !running.cancel.is_cancelled()
                        {
                            lanes.interactive.get_or_insert(running.request);
                        }
                    }
                })
                .expect("spawn the analysis worker")
        };
        Self {
            shared,
            worker: Some(worker),
        }
    }
}

impl Analysis for Engine {
    fn request(&self, path: &Path, kinds: &[FacetKind], priority: Priority) {
        let mut unique = Vec::with_capacity(kinds.len());
        for &kind in kinds {
            if !unique.contains(&kind) {
                unique.push(kind);
            }
        }
        self.shared.lanes().submit(Request {
            path: path.to_path_buf(),
            kinds: unique,
            priority,
        });
        self.shared.work.notify_one();
    }

    fn cancel_background(&self) {
        self.shared.lanes().cancel_background();
    }

    fn background_idle(&self) -> bool {
        self.shared.background_idle()
    }

    fn background_pending(&self) -> u64 {
        self.shared.background_pending()
    }
}

/// Cloneable share of one engine for composition roots that also enumerate background work.
#[derive(Clone)]
pub struct EngineHandle(Arc<Engine>);

impl EngineHandle {
    pub fn new(engine: Engine) -> Self {
        Self(Arc::new(engine))
    }
}

impl Analysis for EngineHandle {
    fn request(&self, path: &Path, kinds: &[FacetKind], priority: Priority) {
        self.0.request(path, kinds, priority);
    }

    fn cancel_background(&self) {
        self.0.cancel_background();
    }

    fn background_idle(&self) -> bool {
        self.0.shared.background_idle()
    }

    fn background_pending(&self) -> u64 {
        self.0.shared.background_pending()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        {
            let mut lanes = self.shared.lanes();
            lanes.closed = true;
            if let Some(running) = &lanes.running {
                running.cancel.cancel();
            }
        }
        self.shared.work.notify_one();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(priority: Priority) -> Request {
        Request {
            path: PathBuf::from("beat.wav"),
            kinds: vec![FacetKind::Tempo],
            priority,
        }
    }

    #[test]
    fn background_dedupe_tracks_queue_membership() {
        let mut lanes = Lanes::default();
        let background = request(Priority::Background);
        lanes.submit(background.clone());
        lanes.submit(background.clone());
        assert_eq!(lanes.background.len(), 1);
        assert_eq!(lanes.next(), Some(background.clone()));
        assert!(lanes.background_queued.is_empty());

        lanes.running = Some(Running {
            request: background.clone(),
            cancel: CancelToken::new(),
            replay: false,
        });
        lanes.submit_interactive(request(Priority::Interactive));
        assert_eq!(lanes.background.len(), 1);
        assert!(lanes.background_queued.contains(&background));
        lanes.queue_background(background.clone(), true);
        assert_eq!(lanes.background.len(), 1, "requeue stays deduplicated");

        lanes.cancel_background();
        assert!(lanes.background.is_empty());
        assert!(lanes.background_queued.is_empty());
    }
}

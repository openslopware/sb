use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use sb_core::{
    AdapterEvent, Analysis, CancelToken, EventSink, FacetKind, Priority, Region, SelectionPolicy,
};

use crate::cache::{FacetStore, LruFacetStore};
use crate::plan;
use crate::range::{self, RangeRequest};
use crate::registry::Registry;

const CACHED_FILES: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// One `Analysis::request`, normalised: `kinds` deduplicated, in request order.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    closed: bool,
}

impl Lanes {
    fn submit(&mut self, request: Request) {
        match request.priority {
            Priority::Interactive => self.submit_interactive(request),
            Priority::Background => {
                if !self.background.contains(&request) {
                    self.background.push_back(request);
                }
            }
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
                self.background.push_front(running.request.clone());
            }
        }
    }

    fn cancel_background(&mut self) {
        self.background.clear();
        if let Some(running) = &self.running
            && running.request.priority == Priority::Background
        {
            running.cancel.cancel();
        }
    }

    fn next(&mut self) -> Option<Request> {
        self.interactive
            .take()
            .or_else(|| self.background.pop_front())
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

/// Reports a job's facet events, unless the job was cancelled.
pub(crate) struct Reporter {
    shared: Arc<Shared>,
    cancel: CancelToken,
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

/// The range worker's state, kept apart from [`Lanes`] so neither worker waits for the other.
///
/// As in [`Lanes`], every cancel and every emit happens under this lock.
#[derive(Default)]
struct RangeSlot {
    /// At most one: a newer request replaces the pending one.
    pending: Option<RangeRequest>,
    running: Option<CancelToken>,
    closed: bool,
}

#[derive(Default)]
struct Ranges {
    slot: Mutex<RangeSlot>,
    work: Condvar,
}

impl Ranges {
    fn slot(&self) -> MutexGuard<'_, RangeSlot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks until there is a request or the engine is dropped.
    fn next_job(&self) -> Option<(RangeRequest, CancelToken)> {
        let mut slot = self.slot();
        loop {
            if slot.closed {
                return None;
            }
            if let Some(request) = slot.pending.take() {
                let cancel = CancelToken::new();
                slot.running = Some(cancel.clone());
                return Some((request, cancel));
            }
            slot = self.work.wait(slot).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// The `Analysis` adapter: one worker thread runs one facet request at a time through the staged
/// planner, a second runs range requests (see the crate docs).
///
/// Dropping the engine cancels the running jobs and joins both workers.
pub struct Engine {
    shared: Arc<Shared>,
    ranges: Arc<Ranges>,
    workers: Vec<JoinHandle<()>>,
}

impl Engine {
    pub fn new(sink: EventSink, registry: Registry, policy: Arc<dyn SelectionPolicy>) -> Self {
        Self::with_store(
            sink,
            registry,
            policy,
            Box::new(LruFacetStore::new(CACHED_FILES)),
        )
    }

    pub(crate) fn with_store(
        sink: EventSink,
        registry: Registry,
        policy: Arc<dyn SelectionPolicy>,
        mut store: Box<dyn FacetStore>,
    ) -> Self {
        let registry = Arc::new(registry);
        let shared = Arc::new(Shared {
            lanes: Mutex::default(),
            work: Condvar::new(),
            sink: sink.clone(),
        });
        let ranges = Arc::new(Ranges::default());
        let facet_worker = {
            let shared = shared.clone();
            let registry = registry.clone();
            thread::Builder::new()
                .name("sb-analysis".into())
                .spawn(move || {
                    while let Some((request, cancel)) = shared.next_job() {
                        let reporter = Reporter {
                            shared: shared.clone(),
                            cancel: cancel.clone(),
                        };
                        plan::run(
                            &request,
                            &registry,
                            policy.as_ref(),
                            store.as_mut(),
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
        let range_worker = {
            let ranges = ranges.clone();
            thread::Builder::new()
                .name("sb-analysis-range".into())
                .spawn(move || {
                    while let Some((request, cancel)) = ranges.next_job() {
                        let range = range::run(&request, &registry, &cancel);
                        let mut slot = ranges.slot();
                        slot.running = None;
                        if let Some(range) = range
                            && !cancel.is_cancelled()
                        {
                            sink.emit(AdapterEvent::RangePeaksReady {
                                path: request.path,
                                range,
                            });
                        }
                    }
                })
                .expect("spawn the range worker")
        };
        Self {
            shared,
            ranges,
            workers: vec![facet_worker, range_worker],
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

    fn request_range(&self, path: &Path, region: Region, buckets: NonZeroUsize) {
        let mut slot = self.ranges.slot();
        slot.pending = Some(RangeRequest {
            path: path.to_path_buf(),
            region,
            buckets,
        });
        if let Some(running) = &slot.running {
            running.cancel();
        }
        drop(slot);
        self.ranges.work.notify_one();
    }

    fn cancel_background(&self) {
        self.shared.lanes().cancel_background();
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
        {
            let mut slot = self.ranges.slot();
            slot.closed = true;
            if let Some(running) = &slot.running {
                running.cancel();
            }
        }
        self.shared.work.notify_one();
        self.ranges.work.notify_one();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

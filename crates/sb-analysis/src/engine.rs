use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};

use sb_core::{
    AdapterEvent, Analysis, CancelToken, EventSink, FacetKind, Priority, SelectionPolicy,
};

use crate::cache::{FacetStore, LruFacetStore};
use crate::plan;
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
    /// Kinds not yet reported. Updated under the lanes lock together with each emit, so an
    /// identical request is kept only while the running job still owes it something.
    owed: Vec<FacetKind>,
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
        if let Some(running) = &self.running
            && running.request == request
            && !running.cancel.is_cancelled()
            && !running.owed.is_empty()
        {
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
                    owed: request.kinds.clone(),
                    request: request.clone(),
                    cancel: cancel.clone(),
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

/// Reports a job's outcome per facet, unless the job was cancelled.
pub(crate) struct Reporter {
    shared: Arc<Shared>,
    cancel: CancelToken,
}

impl Reporter {
    /// `event` is the job's final word on its facet kind.
    pub fn emit(&self, event: AdapterEvent) {
        let kind = match &event {
            AdapterEvent::FacetReady { value, .. } => value.kind(),
            AdapterEvent::FacetFailed { kind, .. } => *kind,
            other => unreachable!("the planner reports facets only, not {other:?}"),
        };
        self.settle(kind, Some(event));
    }

    /// The job gives up on `kind` without an event (the policy skipped it).
    pub fn skip(&self, kind: FacetKind) {
        self.settle(kind, None);
    }

    fn settle(&self, kind: FacetKind, event: Option<AdapterEvent>) {
        let mut lanes = self.shared.lanes();
        if self.cancel.is_cancelled() {
            return;
        }
        // Not cancelled, so this job is the running one.
        if let Some(running) = &mut lanes.running {
            running.owed.retain(|k| *k != kind);
        }
        if let Some(event) = event {
            self.shared.sink.emit(event);
        }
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
            Box::new(LruFacetStore::new(CACHED_FILES)),
        )
    }

    pub(crate) fn with_store(
        sink: EventSink,
        registry: Registry,
        policy: Arc<dyn SelectionPolicy>,
        mut store: Box<dyn FacetStore>,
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
                        };
                        plan::run(
                            &request,
                            &registry,
                            policy.as_ref(),
                            store.as_mut(),
                            &cancel,
                            &reporter,
                        );
                        shared.lanes().running = None;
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

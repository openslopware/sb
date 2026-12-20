//! Filesystem [`Library`] adapter (spec §2).

mod listing;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use sb_core::{AdapterEvent, EventSink, Library};

/// Lists directories on one worker thread and reports each listing as `DirListed`.
///
/// A directory counts as pending from `list` until the worker starts reading it. A request
/// made while the directory is being read is served again, so it sees the newer contents.
/// Requests are matched by the path as given, without canonicalisation.
///
/// Dropping the `FsLibrary` stops the worker once it finishes the directories already queued.
pub struct FsLibrary {
    requests: Sender<PathBuf>,
    pending: Arc<Mutex<HashSet<PathBuf>>>,
}

impl FsLibrary {
    pub fn new(sink: EventSink) -> Self {
        let (requests, queue) = mpsc::channel();
        let pending = Arc::new(Mutex::new(HashSet::new()));
        let worker_pending = pending.clone();
        thread::Builder::new()
            .name("sb-library".into())
            .spawn(move || run_worker(&queue, &worker_pending, &sink))
            .expect("spawning the library worker thread");
        Self { requests, pending }
    }
}

impl Library for FsLibrary {
    fn list(&self, dir: &Path) {
        if !lock(&self.pending).insert(dir.to_path_buf()) {
            return;
        }
        if self.requests.send(dir.to_path_buf()).is_err() {
            log::error!(
                "library worker is gone; dropping request for {}",
                dir.display()
            );
        }
    }
}

fn run_worker(queue: &Receiver<PathBuf>, pending: &Mutex<HashSet<PathBuf>>, sink: &EventSink) {
    for dir in queue {
        lock(pending).remove(&dir);
        let result = listing::read_listing(&dir);
        sink.emit(AdapterEvent::DirListed { dir, result });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

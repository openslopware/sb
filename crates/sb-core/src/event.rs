//! The single event path from adapters to the core (ADR-0005).
//!
//! The composition root calls [`event_channel`] once, hands a clone of the [`EventSink`] to every
//! adapter, the [`EventQueue`] to the core and the [`WakeSlot`] to the frontend.

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, Sender};

use crate::analysis::{FacetKind, FacetValue, Priority, Provenance};
use crate::index::{IndexSearchResults, IndexStatus};
use crate::ports::{ExportReport, OutputTarget, SyncPeer};
use crate::shelf::ShelfName;
use crate::view::EntryKind;

/// Everything adapters report back to the core.
#[derive(Clone, Debug, PartialEq)]
pub enum AdapterEvent {
    /// Answer to `Library::list`. `Err` when the directory as a whole could not be read.
    DirListed {
        dir: PathBuf,
        result: Result<Vec<DirEntry>, String>,
    },
    /// Background index progress or a terminal scan state. Adapters throttle running updates to
    /// roughly four per second and emit one terminal `Complete` or `Degraded` status when traversal
    /// finishes. `tempo_running` independently stays true until background facet analysis drains,
    /// with a final status when it does. Superseded or cancelled scans emit no later events and
    /// require no terminal status. Individual file and error events are not emitted; terminal
    /// statuses carry summary counts.
    IndexStatusChanged {
        status: IndexStatus,
    },
    /// Answer to `Library::search`: the bounded hits of one accepted query against a current
    /// `Complete` index generation. Superseded, stale, or non-`Complete` queries emit nothing.
    IndexSearched {
        results: IndexSearchResults,
    },
    /// The player opened `path`. `frames` is `None` when the length is unknown.
    Loaded {
        path: PathBuf,
        frames: Option<u64>,
        sample_rate: u32,
    },
    /// Playback reached the end of `path` with no loop region set.
    PlaybackEnded {
        path: PathBuf,
    },
    PlayerError {
        path: PathBuf,
        message: String,
    },
    FacetReady {
        path: PathBuf,
        value: FacetValue,
        provenance: Provenance,
        /// The request lane that produced this reading. Folder aggregates use Background/index
        /// readings only, excluding Interactive auditions.
        priority: Priority,
    },
    /// Every candidate provider for `kind` failed.
    FacetFailed {
        path: PathBuf,
        kind: FacetKind,
        message: String,
    },
    ExportProgress {
        shelf: ShelfName,
        done: usize,
        total: usize,
    },
    ExportDone {
        shelf: ShelfName,
        report: ExportReport,
    },
    /// A capture-waveform bucket of the live input (ADR-0044): the min and max of the
    /// captured samples since the previous bucket. Emitted only while the live input is
    /// started, at a bounded rate.
    LiveInputLevel {
        min: f32,
        max: f32,
    },
    /// A detected tempo reading of the live input (ADR-0044). `confidence` is the
    /// estimator's in 0.0..=1.0; readings arrive at any confidence and presentation
    /// filters them (ADR-0033 semantics).
    LiveInputTempo {
        bpm: f32,
        confidence: f32,
    },
    /// The live input failed (ADR-0044): `start` could not open the default input, or the
    /// capture stream failed mid-session. `message` is a domain-terms notice for the tempo
    /// pane (no input device, device busy, permission denied, audio server unavailable).
    /// Consumers gate the notice on their own mode state.
    LiveInputError {
        message: String,
    },
    /// The available output targets (ADR-0052), answering
    /// [`OutputDevices::refresh`](crate::OutputDevices::refresh). A device that disappeared
    /// mid-session is simply absent from later lists.
    OutputsListed {
        targets: Vec<OutputTarget>,
    },
    /// Output enumeration or selection failed (ADR-0052): `message` is a domain-terms
    /// notice (audio server unavailable, device gone, device busy). Consumers gate the
    /// notice on their own selector state.
    OutputError {
        message: String,
    },
    /// A sync peer's heartbeat (ADR-0053): its identity, tempo, beat phase at `at` (local
    /// clock domain), transport state, output latency and follow target. Emitted at the
    /// heartbeat cadence (adapter-throttled) while the peer is present; the core keeps the
    /// latest per peer and extrapolates the phase forward from `at`.
    SyncPeerUpdated {
        peer: SyncPeer,
    },
    /// A sync peer missed three heartbeats (ADR-0053) and is gone.
    SyncPeerLost {
        id: String,
    },
    /// Sync could not run (ADR-0053): `message` is a domain-terms notice (no socket,
    /// permission denied). Consumers gate the notice on their own sync state.
    SyncError {
        message: String,
    },
    /// The host asked the app to quit, for example by a termination signal. The core quits as
    /// it does for `Action::Quit`.
    QuitRequested,
}

/// A directory or audio file in a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub path: PathBuf,
    /// The display name (final path component, lossily decoded).
    pub name: String,
    pub kind: EntryKind,
    /// The entry's filesystem times, for the tree's folder sort modes (ADR-0048). An adapter
    /// that cannot provide a time leaves it `None`; missing values sort after present ones.
    pub times: EntryTimes,
}

/// The filesystem times of a listed entry (ADR-0048). `changed` is the Unix ctime:
/// metadata last changed, not creation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryTimes {
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub changed: Option<SystemTime>,
}

type WakeFn = Box<dyn Fn() + Send + Sync>;

/// Adapter-side handle: queues an event and wakes the frontend in one call.
///
/// Guarantees:
/// - events emitted through one sink (and its clones, from one thread) arrive in emit order;
///   events from different threads may interleave;
/// - `emit` never blocks and never fails: the queue is unbounded, so adapters throttle
///   high-rate events themselves;
/// - every successful `emit` calls the wake function, if one is set;
/// - once the [`EventQueue`] is dropped, `emit` does nothing (and does not wake).
#[derive(Clone)]
pub struct EventSink {
    sender: Sender<AdapterEvent>,
    wake: Arc<OnceLock<WakeFn>>,
}

impl EventSink {
    pub fn emit(&self, event: AdapterEvent) {
        if self.sender.send(event).is_err() {
            return;
        }
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }
}

impl fmt::Debug for EventSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventSink")
            .field("wake_set", &self.wake.get().is_some())
            .finish_non_exhaustive()
    }
}

/// Core-side receiver.
#[derive(Debug)]
pub struct EventQueue {
    receiver: Receiver<AdapterEvent>,
}

impl EventQueue {
    /// Every event queued so far, without blocking. The core calls this from `tick`.
    pub fn drain(&self) -> impl Iterator<Item = AdapterEvent> + '_ {
        self.receiver.try_iter()
    }

    /// Whether no events are waiting. The core uses it after a bounded [`EventQueue::drain`] to
    /// keep the view animating until the queue has caught up.
    pub fn is_empty(&self) -> bool {
        self.receiver.is_empty()
    }

    /// Waits up to `timeout` for the next event. For tests and tooling (conformance checks,
    /// end-to-end tests); the core never blocks and uses [`EventQueue::drain`].
    pub fn recv_timeout(&self, timeout: Duration) -> Option<AdapterEvent> {
        self.receiver.recv_timeout(timeout).ok()
    }
}

/// Frontend-side slot for the wake function, settable once the frontend exists.
///
/// Until it is set, events queue silently. Only the first `set` takes effect.
#[derive(Clone)]
pub struct WakeSlot {
    wake: Arc<OnceLock<WakeFn>>,
}

impl WakeSlot {
    /// `wake` runs on the emitting adapter's thread, so it must be cheap and must not call
    /// back into the core. It means "state may have changed, call `tick`".
    pub fn set(&self, wake: impl Fn() + Send + Sync + 'static) {
        if self.wake.set(Box::new(wake)).is_err() {
            log::warn!("WakeSlot::set called twice; keeping the first wake function");
        }
    }
}

impl fmt::Debug for WakeSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WakeSlot")
            .field("set", &self.wake.get().is_some())
            .finish()
    }
}

pub fn event_channel() -> (EventSink, EventQueue, WakeSlot) {
    let (sender, receiver) = crossbeam_channel::unbounded();
    let wake = Arc::new(OnceLock::new());
    (
        EventSink {
            sender,
            wake: wake.clone(),
        },
        EventQueue { receiver },
        WakeSlot { wake },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    fn ended(n: usize) -> AdapterEvent {
        AdapterEvent::PlaybackEnded {
            path: PathBuf::from(format!("/{n}")),
        }
    }

    fn counting_wake(slot: &WakeSlot) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        slot.set(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        count
    }

    #[test]
    fn events_from_one_sender_arrive_in_emit_order() {
        let (sink, queue, _wake) = event_channel();
        let other = sink.clone();
        let a = thread::spawn(move || (0..500).for_each(|n| sink.emit(ended(n))));
        let b = thread::spawn(move || (1000..1500).for_each(|n| other.emit(ended(n))));
        a.join().unwrap();
        b.join().unwrap();
        let paths: Vec<usize> = queue
            .drain()
            .map(|e| match e {
                AdapterEvent::PlaybackEnded { path } => {
                    path.to_str().unwrap()[1..].parse().unwrap()
                }
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        let from_a: Vec<_> = paths.iter().copied().filter(|&n| n < 1000).collect();
        let from_b: Vec<_> = paths.iter().copied().filter(|&n| n >= 1000).collect();
        assert_eq!(from_a, (0..500).collect::<Vec<_>>(), "sender A order");
        assert_eq!(from_b, (1000..1500).collect::<Vec<_>>(), "sender B order");
    }

    #[test]
    fn every_emit_wakes_once_set() {
        let (sink, queue, slot) = event_channel();
        let wakes = counting_wake(&slot);
        sink.emit(ended(1));
        sink.clone().emit(ended(2));
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert_eq!(queue.drain().count(), 2);
    }

    #[test]
    fn emit_before_set_queues_without_waking() {
        let (sink, queue, slot) = event_channel();
        sink.emit(ended(1));
        let wakes = counting_wake(&slot);
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            0,
            "set does not replay earlier emits"
        );
        assert_eq!(queue.drain().collect::<Vec<_>>(), [ended(1)]);
    }

    #[test]
    fn only_the_first_wake_function_is_kept() {
        let (sink, _queue, slot) = event_channel();
        let first = counting_wake(&slot);
        let second = counting_wake(&slot);
        sink.emit(ended(1));
        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(second.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn emit_after_the_queue_is_dropped_is_a_silent_no_op() {
        let (sink, queue, slot) = event_channel();
        let wakes = counting_wake(&slot);
        drop(queue);
        sink.emit(ended(1));
        assert_eq!(wakes.load(Ordering::SeqCst), 0, "no wake without a queue");
    }

    #[test]
    fn drain_does_not_block_and_recv_timeout_waits() {
        let (sink, queue, _slot) = event_channel();
        assert_eq!(queue.drain().count(), 0, "empty drain returns at once");
        assert_eq!(queue.recv_timeout(Duration::from_millis(10)), None);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            sink.emit(ended(7));
        });
        assert_eq!(queue.recv_timeout(Duration::from_secs(5)), Some(ended(7)));
        t.join().unwrap();
    }

    #[test]
    fn is_empty_tracks_the_queue() {
        let (sink, queue, _slot) = event_channel();
        assert!(queue.is_empty());
        sink.emit(ended(1));
        sink.emit(ended(2));
        assert!(!queue.is_empty());
        assert_eq!(queue.drain().count(), 2);
        assert!(queue.is_empty());
    }
}

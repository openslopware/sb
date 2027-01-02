//! Ports: what the core needs from the outside world (ADR-0001, ADR-0005).
//!
//! Adapters receive an [`EventSink`](crate::EventSink) at construction. Port calls return
//! immediately and report results as [`AdapterEvent`](crate::AdapterEvent)s, except
//! [`ShelfStore`] and [`SettingsStore`], which load and save synchronously (small files).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::analysis::{FacetKind, Priority};
use crate::index::IndexSearchQuery;
use crate::pcm::Pcm;
use crate::settings::Settings;
use crate::shelf::{ShelfItem, ShelfName, ShelfSet};
use crate::timeline::{Frame, Region};

/// Directory listings and background indexing.
///
/// `list` returns at once; the adapter later emits `DirListed { dir, .. }` with the filtered,
/// sorted entries: directories first, then audio files, natural case-insensitive
/// order, hidden entries and symlinked directories excluded. A request for a directory that is
/// already pending is not listed twice.
///
/// `scan` also returns at once. It returns `true` when a scan was accepted, or `false` when this
/// adapter does not support indexing; unsupported adapters emit no scan events. Each accepted scan
/// increments its generation and reports [`IndexStatus`](crate::IndexStatus) through
/// [`AdapterEvent::IndexStatusChanged`](crate::AdapterEvent::IndexStatusChanged), throttled to
/// roughly four events per second while running plus a terminal notification when traversal
/// finishes. A newer scan supersedes older work, and dropping the adapter cancels it, at directory
/// or transaction boundaries. Superseded or cancelled scans emit no later events and require no
/// terminal notification; consumers discard them by generation. Counts describe work observed so
/// far, not library totals; a terminal `Degraded` status carries the final summary counts. No
/// per-file or per-error events are emitted. Directory observations and their revisions stay inside
/// the adapter: deduplicated `list` calls do not create fresh observations. Urgent observations
/// refresh working state but do not advance scan counts or coverage.
///
/// `search` answers whole-library filename queries (ADR-0029). It returns at once and reports
/// `true` when the query was accepted, or `false` when this adapter does not support search or
/// is dead; unsupported adapters emit no search events. An accepted query emits at most one
/// [`AdapterEvent::IndexSearched`](crate::AdapterEvent::IndexSearched), carrying bounded,
/// deterministically ordered hits (display order, then raw relative path) of at most
/// `query.limit` entries, with `truncated` set when any match was omitted. Only a current
/// `Complete` index generation answers queries: while the scan is `Building` or `Degraded`, or
/// for a root or generation that is not current, the adapter emits nothing and the caller
/// searches its own browser state instead. Latest wins by `query_id`: a newer query supersedes
/// older queued or in-progress work, and superseded or stale queries may emit nothing. Starting
/// a scan invalidates in-progress queries, and dropping the adapter cancels them. Hits cover
/// directories and supported audio files under `root`, excluding `root` itself.
pub trait Library {
    fn list(&self, dir: &Path);

    /// Starts a full scan of `root`, returning whether the scan was accepted.
    fn scan(&self, root: &Path) -> bool;

    /// Issues a whole-library filename search, returning whether the query was accepted.
    fn search(&self, query: IndexSearchQuery) -> bool;
}

/// Playback of one file at a time. Whatever the backend, an implementation guarantees
/// (ADR-0008, checked by `conformance::check_player`):
///
/// - `load` replaces the current file, clears the loop region, and never reports events for a
///   replaced file. It emits `Loaded { frames, sample_rate }` once the file is ready, or
///   `PlayerError`. With `play == false` the file is ready to play from frame 0, paused.
/// - `Loaded.frames` may be an estimate for lossy formats: the decoded length can differ from
///   it by a few frames. Once decoding completes the decoded length is the file's length.
/// - `seek(f)` is sample-exact, clamps to `[0, length]` (the estimate until the decoded length
///   is known) and keeps the play state. Right after a seek while paused,
///   `position() == Some(f)`, and `play` resumes with exactly frame `f`. Of several pending
///   seeks the newest wins. Seeks before the file is ready are applied once it is.
/// - Reaching the end without a loop emits `PlaybackEnded` and leaves the player paused at the
///   end, `position() == Some(length)`. A `seek(f)` after that keeps it paused at `f`, and
///   `play` resumes from `f`; `play` with no seek since `PlaybackEnded` restarts from frame 0.
/// - `position()` is cheap and non-blocking. While playing it is the frame currently heard,
///   compensated for output latency (approximate, for the playhead). Between `load` and
///   `Loaded` it is `Some(Frame(0))`, or the newest pending seek target. `None` = nothing
///   loaded; after `PlayerError` it is `None` until the next `load`.
/// - `output_latency()` is the playhead-to-speaker latency (ADR-0053): the time between the
///   frame `position()` reports and that frame being heard at the output — the residue the
///   position compensation leaves. Player sync publishes it in the heartbeat so a follower
///   can compensate systematic phase offset: latency differences between instances map 1:1
///   into phase error. An implementor that cannot measure it returns its best estimate from
///   the output configuration, documented as an estimate on the implementation.
/// - `set_loop(Some(r))` loops `r` gaplessly: frame `r.end - 1` is followed directly by
///   `r.start`, with no gap, click or dropped frame, and no `PlaybackEnded`. A seek past
///   `r.end` plays on to the end of the file, then wraps to `r.start`. Setting, changing or
///   clearing the region takes effect without interrupting playback. `None` = play to the end
///   of the file, then emit `PlaybackEnded`.
/// - `hold(r, from, c)` loops `r` (ADR-0025) and plays, also when paused. The crossfade length is
///   `c' = min(c, r.frames / 2)`. Once settled, every period renders frame `i` of `r` as
///   `source[r.start + i]` for `i < r.frames - c'`, and for the last `c'` frames
///   (`k = i - (r.frames - c')`) as `cos(θ) * source[r.start + i] + sin(θ) * source[r.start - c' + k]`
///   with `θ = π/2 * (k + 0.5) / c'` and frames before the file reading as silence. A hold,
///   first or further, plays straight on when the read position is within `r`. Else the first
///   starts at `from`, a frame within `r`, and a further one keeps the phase, `(cursor -
///   old.start) mod new.frames`. Every jump into or with the loop crossfades from what is already queued over
///   `c'` frames with the same gains, so it is heard about 20 ms later without a gap. While
///   holding, `set_loop` only records the region; `position()` reports the source frame
///   within `r`; no `PlaybackEnded` is emitted.
/// - `release()` ends a hold: plays straight on from the frame the loop has reached, past
///   `r.end`, without a jump, and the `set_loop` region applies again. A release within the
///   wrap's crossfade fades the incoming audio back out. Without a hold it does nothing. `load`
///   also ends a hold.
/// - `scrub(target, velocity, feel)` plays like a record under the hand (ADR-0023), also when
///   paused,
///   ending any hold. `velocity` is the hand's, in source frames per second: the target moves on
///   at it until the next call, for up to 100 ms (`vinyl::EXTRAPOLATE_SECONDS`), and it feeds
///   the speed directly. Targets are source frames; the first is the frame being heard. The read
///   position, ahead of it by the output still queued, closes that lead over about 100 ms
///   (`vinyl::LEAD_SECONDS`), then rests exactly on a still target. The read position moves
///   toward the target with a time constant of `feel.smoothing`, at most `feel.max_speed` times
///   normal speed either way, starting from the current speed (1 when playing, 0 when paused);
///   the speed changes without steps, and pitch follows speed. When it is more than
///   `feel.max_lag` from the target it jumps there instead, crossfading over `feel.crossfade`
///   (ADR-0024); a jump due during a crossfade waits for its end. Audio not decoded yet is
///   silent. The read position stops at the first and last frame. While scrubbing, `set_loop`
///   only records the region, no `PlaybackEnded` is emitted, and `position()` reports the source
///   frame being played.
/// - `scrub_end(spin_up)` ramps the speed from where it is to 1× over `spin_up`, after jumping to
///   the newest target if that is more than `feel.max_lag` away, then plays on sample-exactly
///   from the nearest whole frame; the `set_loop` region applies again. Without a scrub it does
///   nothing.
/// - `stop` halts playback and rewinds to frame 0; the file stays loaded and any hold or scrub
///   ends.
/// - `pcm()` is the current file's audio decoded so far, exactly the frames `play` renders, and
///   cheap to call every frame (ADR-0015). `None` between `load` and the first decoded buffer
///   and after `PlayerError`. Once `is_complete`, its length is the file's length.
/// - Every call returns immediately.
///
/// The sound is always where the caller put the playhead (ADR-0024). Every call that moves it
/// jumps there or, as `scrub` does, follows within a stated limit; it never plays its way there
/// from further off.
/// The playback rate's supported range (ADR-0040): `set_rate` clamps to it.
pub const MIN_RATE: f32 = 0.25;
/// The playback rate's supported range (ADR-0040): `set_rate` clamps to it.
pub const MAX_RATE: f32 = 4.0;

pub trait Player {
    fn load(&mut self, path: &Path, play: bool);
    fn play(&mut self);
    fn pause(&mut self);
    fn stop(&mut self);
    fn seek(&mut self, to: Frame);
    fn set_loop(&mut self, region: Option<Region>);
    fn hold(&mut self, region: Region, from: Frame, crossfade: u64);
    fn release(&mut self);
    fn scrub(&mut self, target: Frame, velocity: f32, feel: ScrubFeel);
    fn scrub_end(&mut self, spin_up: Duration);
    /// Sets the manual playback rate (ADR-0040): source frames consumed per output
    /// frame. 1.0 is normal speed, 0.5 half speed (double duration), 2.0 double
    /// speed. Pitch follows speed, as on a turntable — the same semantics `scrub`
    /// documents. The read position stays continuous across a change, so it is
    /// click-free. Clamps to [`MIN_RATE`]..=[`MAX_RATE`]. While scrubbing, the rate is suspended
    /// and `scrub_end` resumes it. Every call returns immediately.
    fn set_rate(&mut self, rate: f32);
    fn position(&self) -> Option<Frame>;
    /// The playhead-to-speaker output latency (ADR-0053): the time between the frame
    /// [`position()`](Player::position) reports and that frame being heard at the output —
    /// the residue the position compensation leaves. Player sync publishes it in the
    /// heartbeat (ADR-0053 decision 2) so a follower can compensate systematic phase
    /// offset: latency differences between instances map 1:1 into phase error. An
    /// implementor that cannot measure the latency returns its best estimate from the
    /// output configuration, documented as an estimate on the implementation. Cheap and
    /// non-blocking.
    fn output_latency(&self) -> Duration;
    fn pcm(&self) -> Option<Pcm>;
}

/// How a scrub follows its target (ADR-0023).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ScrubFeel {
    pub smoothing: Duration,
    /// Times normal speed, in either direction.
    pub max_speed: f32,
    /// How far, in time at normal speed, playback may be from the target before it jumps there
    /// (ADR-0024).
    pub max_lag: Duration,
    /// Length of that jump's crossfade.
    pub crossfade: Duration,
}

/// The default audio input device as a live beat source (ADR-0044).
///
/// Every call returns at once; results and failures arrive as events (ADR-0005):
/// [`AdapterEvent::LiveInputLevel`](crate::AdapterEvent::LiveInputLevel) buckets for the
/// capture waveform, [`AdapterEvent::LiveInputTempo`](crate::AdapterEvent::LiveInputTempo)
/// readings, and [`AdapterEvent::LiveInputError`](crate::AdapterEvent::LiveInputError) with a
/// domain-terms message when the input cannot be opened or the capture stream fails (no input
/// device, device busy, permission denied, audio server unavailable) — throttled to a bounded
/// rate (roughly a hundred level events per second at most; tempo readings at the estimator's
/// own cadence). No raw audio crosses this port: the adapter owns capture and beat detection
/// and reports readings only, so device format negotiation stays inside the adapter.
///
/// `start` while already started and `stop` while not started are no-ops. `stop` ends capture
/// and returns at once; a few in-flight events may still arrive, so consumers gate live events
/// on their own mode state rather than on call order.
pub trait LiveInput {
    /// Starts capturing the default input device. Returns immediately; failures arrive as
    /// [`AdapterEvent::LiveInputError`](crate::AdapterEvent::LiveInputError).
    fn start(&mut self);
    /// Stops capturing. Returns immediately.
    fn stop(&mut self);
}

/// One selectable output target (ADR-0052): an output device, optionally narrowed to a
/// channel pair within it. A multi-channel device contributes one target per pair, so a
/// musician can route an instance to specific channels without splitting the device in the
/// audio server first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputTarget {
    /// Opaque identifier assigned by the adapter, stable across enumerations while the
    /// device exists. Consumers round-trip it unchanged to
    /// [`OutputDevices::select`]; its format is the adapter's own.
    pub id: String,
    /// The output device's display name.
    pub device: String,
    /// The channel pair within the device, 1-based and inclusive; `None` when the target
    /// is the whole device (a stereo device, or a device offered as one target).
    pub channels: Option<(u32, u32)>,
}

impl OutputTarget {
    /// The display label (ADR-0052): the device name, or the device with its channel
    /// pair, e.g. `EP-136 ch 3/4`.
    pub fn label(&self) -> String {
        match self.channels {
            Some((first, last)) => format!("{} ch {first}/{last}", self.device),
            None => self.device.clone(),
        }
    }
}

/// Output device selection (ADR-0052), the output-side counterpart of [`LiveInput`].
///
/// Every call returns at once; results and failures arrive as events (ADR-0005):
/// [`AdapterEvent::OutputsListed`](crate::AdapterEvent::OutputsListed) with the available
/// targets, and [`AdapterEvent::OutputError`](crate::AdapterEvent::OutputError) with a
/// domain-terms message when enumeration or a selection fails (audio server unavailable,
/// device gone, device busy). The selection is session-scoped: the adapter applies it
/// immediately and does not persist it; a target that disappears mid-session is simply
/// absent from later lists. A stream that fails on the selected route — the device
/// refuses it or never starts — falls back to the default routing and reports the
/// failure as `OutputError`; playback continues rather than failing. (A target that no
/// device answers to at all is ignored by the session manager itself, which links the
/// stream to the default sink silently; adapters cannot detect that case.) No backend
/// terms cross this port: which server, which protocol and how a target maps onto them
/// stay inside the adapter.
pub trait OutputDevices {
    /// Re-enumerates the available output targets. Returns immediately; the list arrives
    /// as [`AdapterEvent::OutputsListed`](crate::AdapterEvent::OutputsListed). An adapter
    /// without output devices emits an empty list.
    fn refresh(&self);
    /// Selects a target by its opaque [`OutputTarget::id`], applied immediately; `None`
    /// restores the default routing. Returns immediately; failures arrive as
    /// [`AdapterEvent::OutputError`](crate::AdapterEvent::OutputError).
    fn select(&mut self, target: Option<&str>);
}

/// The transport state of a sync peer (ADR-0053): what the follower's phase hold keys on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PeerTransport {
    /// No track loaded; the peer has no tempo reading to follow.
    Empty,
    /// A track is loaded but not playing (paused, or never started).
    Paused,
    /// Playing.
    Playing,
    /// Playback reached the end of the track.
    Ended,
}

/// One discovered sync peer's heartbeat state (ADR-0053), in domain vocabulary only.
///
/// `phase` is the peer's beat phase (`0.0..1.0` within a beat, ADR-0040's rate-independent
/// formula) at `at`, expressed in the *local* monotonic clock domain: the adapter owns
/// mapping the sender's clock onto this one (on one machine they are the same clock; any
/// LAN mapping is the adapter's business). The core extrapolates the phase forward from
/// `at` with `bpm`.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncPeer {
    /// Opaque identifier, stable while the peer exists; round-tripped to
    /// [`SyncPeers::follow`]. The format is the adapter's own.
    pub id: String,
    /// Display name (hostname default, user-editable).
    pub name: String,
    /// The peer's effective BPM; `None` while it has no track loaded.
    pub bpm: Option<f32>,
    /// Beat phase at `at`, `0.0..1.0`.
    pub phase: f32,
    /// Local monotonic time the phase was sampled at.
    pub at: Instant,
    /// The peer's transport state; the phase hold runs only while this is `Playing`.
    pub transport: PeerTransport,
    /// The peer's output latency (its [`Player::output_latency`]); differences between
    /// instances map 1:1 into phase offset.
    pub output_latency: Duration,
    /// The peer this peer follows, if any (cycle detection, follower count).
    pub follows: Option<String>,
}

/// This instance's own sync state, published for broadcast (ADR-0053).
#[derive(Clone, Debug, PartialEq)]
pub struct OwnSyncState {
    /// Effective BPM (source tempo under the playhead × rate); `None` without a tempo reading.
    pub bpm: Option<f32>,
    /// Own beat phase at `at`, `0.0..1.0`.
    pub phase: f32,
    /// Local monotonic time the phase was sampled at.
    pub at: Instant,
    /// Own transport state.
    pub transport: PeerTransport,
    /// Own output latency (this instance's [`Player::output_latency`]).
    pub output_latency: Duration,
}

/// Player sync between instances (ADR-0053): discovering peers and following one of them.
///
/// Every call returns at once; peer state arrives as events (ADR-0005):
/// [`AdapterEvent::SyncPeerUpdated`](crate::AdapterEvent::SyncPeerUpdated) at the heartbeat
/// cadence (adapter-throttled, at most about ten per second per peer) while the peer is
/// present, [`AdapterEvent::SyncPeerLost`](crate::AdapterEvent::SyncPeerLost) after three
/// missed heartbeats, and [`AdapterEvent::SyncError`](crate::AdapterEvent::SyncError) with a
/// domain-terms message when the adapter cannot run (no socket, permission denied). No
/// backend terms cross this port: sockets, broadcast addresses and clock mapping stay
/// inside the adapter.
///
/// The follow relation is one-directional and session-scoped: [`SyncPeers::follow`] only
/// records the choice for broadcast (so peers can detect cycles and count followers); the
/// core owns the actual following. A leader's behavior never changes because it is
/// followed, and the adapter never starts or stops playback — transport stays local on
/// every instance.
pub trait SyncPeers {
    /// This instance's opaque peer id (ADR-0053), stable for the process lifetime; the
    /// core uses it for cycle detection and the popup's self row.
    fn own_id(&self) -> String;
    /// This instance's current display name (hostname default until renamed).
    fn own_name(&self) -> String;
    /// Sets this instance's display name. Returns immediately.
    fn set_name(&mut self, name: &str);
    /// Records the follow choice for broadcast: a peer id, or `None` to unfollow.
    /// Returns immediately.
    fn follow(&mut self, peer: Option<&str>);
    /// Publishes this instance's own sync state for broadcast. The core calls it at its own
    /// cadence; the adapter re-broadcasts at the heartbeat rate. Returns immediately.
    fn publish(&mut self, own: OwnSyncState);
}

/// Facet requests (ADR-0006/0007).
///
/// For each requested kind the adapter emits one `FacetReady` per provider that produced it, each
/// as soon as it is known and carrying that provider's provenance and the request's `Priority`.
/// Only when no provider produced the kind does it emit a single `FacetFailed`, once every
/// candidate has failed or the selection policy picks none of the remaining ones. A new
/// `Interactive` request supersedes earlier
/// Interactive requests (latest wins: superseded requests report nothing more), except a request
/// identical to the one in flight, which is kept: it gets the in-flight request's later events,
/// and runs again if there are none.
pub trait Analysis {
    fn request(&self, path: &Path, kinds: &[FacetKind], priority: Priority);
    /// Cancels queued and running Background work without cancelling Interactive work. This is an
    /// emission barrier: when it returns, every event from the cancelled work is either already
    /// queued or suppressed; later requests are unaffected. Index adapters must call it before
    /// publishing a newer generation's status, so a consumer can clear generation-scoped readings
    /// without a late old Background event restoring them. Events already queued retain their
    /// channel order ahead of that newer status.
    fn cancel_background(&self);
    /// Whether no `Background` request is running or queued, including a cancellation-requested
    /// request until the worker settles it. Interactive requests do not count. This is a
    /// point-in-time observation for index adapters reporting facet warm-up separately from
    /// filename traversal; callers must check again after submitting more work.
    fn background_idle(&self) -> bool;
    /// Number of `Background` requests queued or running without cancellation requested. Interactive
    /// requests and superseded attempts do not count, so requeueing cannot move progress backward.
    /// A submitter can subtract this from its own submitted count to report settled work; both
    /// successes and failures count as settled.
    fn background_pending(&self) -> u64;
}

/// Shelf export. `export` returns at once; the adapter emits throttled
/// `ExportProgress` events (at most 20 per second) and finally one `ExportDone`.
pub trait Exporter {
    fn export(&self, job: ExportJob);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportJob {
    pub shelf: ShelfName,
    pub items: Vec<ShelfItem>,
    /// The shelf's own directory (`<export_root>/<ShelfName::dir_name>`); created if missing.
    pub target_dir: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub copied: usize,
    /// The target already existed with the same size.
    pub skipped: usize,
    pub failed: Vec<ExportFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportFailure {
    pub source: PathBuf,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The file could not be parsed. It was moved to `backup`; the caller starts from empty
    /// shelves or default settings.
    #[error("corrupt file moved to {backup}: {reason}")]
    Corrupt { backup: PathBuf, reason: String },
    /// The file could not be parsed and was left in place, because the user edits it by hand.
    /// The caller starts from defaults and must not save to this store for the session.
    #[error("{path} is invalid and was left in place: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Loads and saves shelves synchronously. A missing file loads as an empty set.
pub trait ShelfStore {
    fn load(&self) -> Result<ShelfSet, StoreError>;
    /// Atomic: a failed save leaves the previous file intact.
    fn save(&self, shelves: &ShelfSet) -> Result<(), StoreError>;
}

/// Loads and saves settings synchronously. A missing file loads as defaults.
///
/// The settings file is user-edited, so a file that fails to parse is never moved aside: `load`
/// returns [`StoreError::Invalid`] and the file stays untouched.
pub trait SettingsStore {
    fn load(&self) -> Result<Settings, StoreError>;
    /// Atomic: a failed save leaves the previous file intact.
    fn save(&self, settings: &Settings) -> Result<(), StoreError>;
}

/// Time source for debounce and timers, injectable for deterministic tests.
pub trait Clock {
    fn now(&self) -> Instant;
}

/// The real clock.
#[derive(Copy, Clone, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sb_core::{
    Action, AdapterEvent, AddOutcome, Analysis, AppHandle, AudioProps, Basis, Clock, CommandBox,
    EntryKind, EventQueue, ExportJob, ExportReport, Exporter, FacetKind, FacetValue, FittedGrid,
    FolderTempo, Frame, IndexSearchHit, IndexSearchQuery, IndexSearchResults, IndexStatus, Input,
    Level, Library, ListView, LiveInput, LivePeak, LiveTempo, LiveTempoPoint, MAX_RATE, MIN_RATE,
    Modal, NowPlaying, OutputDevices, OutputPane, OutputTarget, OutputTargetRow, OwnSyncState,
    Pane, Pcm, Peaks, PeerTransport, PhaseState, PlayState, Player, Priority, Region, ScanCoverage,
    ScrubFeel, SearchBox, Session, Settings, SettingsStore, ShelfItem, ShelfName, ShelfRow,
    ShelfSet, ShelfStore, ShelvesState, StateKey, StateStore, StateStoreExt, Status, StoreError,
    SyncGrid, SyncPane, SyncPeer, SyncPeerRow, SyncPeers, Tempo, TempoPane, TempoReading,
    TempoSource, TreeRow, ViewModel, ViewsState, find_match as find,
};

use crate::commands;
use crate::hold::{self, Anchor};
use crate::keymap::{Context, Keymap};
use crate::rubber::Hand;
use crate::seek;
use crate::shelves::{Picker, ShelfPane, ShelfRowId, next_member_after, picker_items};
use crate::sync::{self, SyncState};
use crate::tap_tempo;
use crate::tree::{RevealSettle, RevealStart, Tree};

/// Everything the core talks to. The composition root builds one adapter per port; the state
/// store is shared as an `Arc` with the frontend (ADR-0036), which loads and saves its own
/// slices through the same adapter.
pub struct Ports {
    pub library: Box<dyn Library>,
    pub player: Box<dyn Player>,
    pub analysis: Box<dyn Analysis>,
    pub exporter: Box<dyn Exporter>,
    pub shelf_store: Box<dyn ShelfStore>,
    pub settings_store: Box<dyn SettingsStore>,
    pub state_store: Arc<dyn StateStore>,
    pub clock: Box<dyn Clock>,
    /// The default input device as a live beat source (ADR-0044); started and stopped as the
    /// tempo pane enters and leaves its live sources.
    pub live_input: Box<dyn LiveInput>,
    /// The output target selector (ADR-0052): enumerates the available output targets and
    /// applies the session's selection.
    pub outputs: Box<dyn OutputDevices>,
    /// Player sync between instances (ADR-0053): discovers peers, broadcasts this
    /// instance's heartbeat and records the follow choice.
    pub sync: Box<dyn SyncPeers>,
    /// Whether a path exists: once per member when a shelf is expanded, for the missing marker,
    /// and once per saved expanded directory at startup. `|p| p.exists()` in production.
    pub file_exists: Box<dyn Fn(&Path) -> bool>,
}

/// What the composition root resolved before the core starts.
pub struct Startup {
    /// The browse root (CLI argument, else `last_root`, else `$HOME`).
    pub root: PathBuf,
    /// Where shelves are exported (`--export-root`, else `settings.export_root`, else the
    /// platform default). Not written back to the settings.
    pub export_root: PathBuf,
    /// The results of `SettingsStore::load`, `ShelfStore::load` and the state store's slice
    /// loads for `root` (`RootSession(root)`) and the global slices (`Shelves`, `Views`).
    /// On `Err` the core starts from defaults and shows a warning. After `StoreError::Corrupt`
    /// it saves as usual (the store kept a backup); after any other error, `StoreError::Invalid`
    /// included, it never saves that slice, so an unreadable or hand-edited file is not
    /// overwritten.
    pub settings: Result<Settings, StoreError>,
    pub shelves: Result<ShelfSet, StoreError>,
    pub session: Result<Option<Session>, StoreError>,
    /// The global `[shelves]` slice: the last-used shelf. Same writable rules as the session.
    pub shelves_state: Result<ShelvesState, StoreError>,
    /// The global `[views]` slice: which toggleable views are shown (ADR-0047). Same
    /// writable rules as the session.
    pub views: Result<ViewsState, StoreError>,
}

const DEFAULT_PAGE_SIZE: usize = 10;
const LIBRARY_SEARCH_LIMIT: NonZeroUsize = NonZeroUsize::new(64).unwrap();
/// Most adapter events one `tick` processes; a longer burst keeps the view animating until the
/// queue has drained, so a single tick cannot starve the frontend.
const MAX_EVENTS_PER_TICK: usize = 512;
/// Static rows use the same detected-tempo confidence floor as hold loops and the frontend.
const MIN_CONFIDENCE: f32 = 0.1;
/// Capture-waveform buckets the tempo pane keeps: about 30 s at the live input's bounded
/// rate of up to ~100 buckets/s, capped by count (ADR-0044).
const LIVE_WAVE_CAP: usize = 4096;
/// How long a detected tempo reading stays in the pane's history plot (ADR-0044).
const LIVE_HISTORY_WINDOW: Duration = Duration::from_secs(30);
/// Hard bound on the history ring on top of [`LIVE_HISTORY_WINDOW`].
const LIVE_HISTORY_CAP: usize = 4096;

/// Pushes `value` onto a display ring, pruning entries older than
/// [`LIVE_HISTORY_WINDOW`] and capping the ring at [`LIVE_HISTORY_CAP`], oldest first —
/// the live reading ring's bounding (ADR-0044), shared by the tap graphs (ADR-0047
/// amendment). `stamp` reads an entry's time.
fn push_display_ring<T>(
    ring: &mut VecDeque<T>,
    value: T,
    stamp: impl Fn(&T) -> Instant,
    now: Instant,
) {
    while ring
        .front()
        .is_some_and(|entry| now.saturating_duration_since(stamp(entry)) > LIVE_HISTORY_WINDOW)
    {
        ring.pop_front();
    }
    if ring.len() >= LIVE_HISTORY_CAP {
        ring.pop_front();
    }
    ring.push_back(value);
}

/// The focus cycle order of the toggleable panes (ADR-0047).
const PANE_ORDER: [Pane; 3] = [Pane::Tree, Pane::Shelves, Pane::Tempo];

/// Whether `pane` is shown in `views` (ADR-0047).
fn pane_visible(views: &ViewsState, pane: Pane) -> bool {
    match pane {
        Pane::Tree => views.tree,
        Pane::Shelves => views.shelves,
        Pane::Tempo => views.tempo,
    }
}

/// What takes keyboard input modally. Pane focus is separate and survives modals; the tempo
/// pane is not a mode — its state machine lives in [`TempoState`] and survives hide/show
/// (ADR-0047).
enum Mode {
    Browse,
    Picker(Picker),
    /// Deleting this shelf awaits confirmation.
    Confirm(ShelfName),
    Help,
}

/// The output target selector's session state (ADR-0052). Session-scoped like
/// `loop_points`: never persisted, so the next launch returns to the default routing.
struct OutputState {
    /// The enumerated targets; empty until the first list arrives.
    targets: Vec<OutputTarget>,
    /// The selected target's opaque id; `None` is the default routing.
    current: Option<String>,
    /// The selected target's display label, captured at selection time so the pill can
    /// show it before any list arrives.
    current_label: String,
    /// Whether the status-bar popup is open.
    popup: bool,
    /// The highlighted popup row (ADR-0052 keyboard navigation): an index into the view
    /// rows (the Default row is 0, targets follow). `None` when nothing is highlighted.
    selected: Option<usize>,
    /// A domain notice from the adapter (ADR-0052).
    notice: Option<String>,
}

impl Default for OutputState {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            current: None,
            current_label: "Default".to_owned(),
            popup: false,
            selected: None,
            notice: None,
        }
    }
}

impl OutputState {
    /// The popup row of the current selection (ADR-0052): the Default row (0), or the
    /// target's row (1-based into `targets`). `None` when the current target is not in
    /// the enumerated list (the list has not arrived, or the device is gone).
    fn current_row(&self) -> Option<usize> {
        match &self.current {
            None => Some(0),
            Some(id) => self.targets.iter().position(|t| &t.id == id).map(|i| i + 1),
        }
    }
}

/// The tempo pane's state machine (ADR-0043, extended by ADR-0044; presented as a pane
/// inside the player region since ADR-0047, formerly the tap-tempo modal). Independent of
/// [`Mode`]: the state survives hiding and re-showing the pane, which only stops the capture
/// and resets flag and source, keeping the current rate (ADR-0047, amended 2027-01).
struct TempoState {
    /// The active tempo source; a hidden pane is always back in `Tap`.
    source: TempoSource,
    /// The auto-apply flag (ADR-0047 amendment): while on, the rate follows the tapped or
    /// detected beat continuously. Independent of `source`, it persists across source
    /// switches; a hidden pane is always back to off.
    auto_apply: bool,
    /// The tap times of the current series (ADR-0043); preserved across source switches and
    /// hide/show.
    taps: Vec<Instant>,
    /// Tap trigger times for the upper capture graph (ADR-0047 amendment), Tap source
    /// only. Display history: the 2 s series gap does not reset it, source switches and
    /// hide preserve it, cancel clears it; bounded like the live rings.
    tap_marks: VecDeque<Instant>,
    /// `(time, estimate)` points for the lower BPM plot, pushed after each recorded tap
    /// whose series yields a computable estimate — from the second tap of a series onward
    /// (ADR-0047 amendment). Same display-history semantics and bounding as `tap_marks`.
    tap_estimates: VecDeque<(Instant, f32)>,
    /// Capture-waveform buckets, oldest first, capped by [`LIVE_WAVE_CAP`].
    wave: VecDeque<LivePeak>,
    /// Detected tempo readings as `(at, bpm, confidence)`, oldest first, covering
    /// [`LIVE_HISTORY_WINDOW`].
    history: VecDeque<(Instant, f32, f32)>,
    /// The current live reading as `(bpm, confidence)`; `None` until the first arrives.
    reading: Option<(f32, f32)>,
    /// A domain notice, such as the live input failing to start.
    notice: Option<String>,
}

impl Default for TempoState {
    fn default() -> Self {
        Self {
            source: TempoSource::Tap,
            auto_apply: false,
            taps: Vec::new(),
            tap_marks: VecDeque::new(),
            tap_estimates: VecDeque::new(),
            wave: VecDeque::new(),
            history: VecDeque::new(),
            reading: None,
            notice: None,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct QueryIdentity {
    id: u64,
    generation: u64,
}

/// The search input above the file list (ADR-0046): the live filter term, whether the input
/// holds keyboard focus, and the index query state for the current term. The term filters the
/// loaded rows synchronously; the index query adds whole-library hits when the current
/// generation is Complete (ADR-0029), revealed on demand by `n`/`N`.
#[derive(Default)]
struct Search {
    term: String,
    focused: bool,
    query: Option<QueryIdentity>,
    results: Option<IndexSearchResults>,
}

/// The command entry in the status bar (ADR-0048): the live text without the leading `:`,
/// whether the entry holds keyboard focus, and the highlighted completion candidate (an index
/// into the candidates matching the text). Mutually exclusive with the search input's focus.
#[derive(Default)]
struct CommandLine {
    text: String,
    focused: bool,
    selected: Option<usize>,
    /// The last explicitly highlighted or executed command, remembered across entry
    /// close/reopen (ADR-0051 amendment). In-memory only; not persisted.
    last_selected: Option<String>,
}

struct Audition {
    path: PathBuf,
    origin: Origin,
    due: Instant,
}

/// Where a file was started from; play next continues there.
#[derive(Clone)]
enum Origin {
    Tree,
    Shelf(ShelfName),
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Media {
    Loading,
    Ready { frames: Option<u64>, rate: u32 },
    Failed,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Transport {
    Playing,
    Paused,
    Stopped,
    /// Reached the end without a loop; the playhead stays at the end.
    Ended,
}

/// The file in the player.
struct Current {
    path: PathBuf,
    media: Media,
    transport: Transport,
    /// The manual playback rate (ADR-0040); 1.0 is normal speed. The player resets its
    /// rate per load, so this mirrors that.
    rate: f32,
    position: Frame,
    /// Target of seeks issued since the last tick; flushed as one `Player::seek`.
    pending_seek: Option<Frame>,
    /// Where a hold was put since the last tick; flushed as one `Player::hold`.
    pending_hold: Option<(Frame, Anchor)>,
    /// The region the player loops while the hold lasts.
    holding: Option<Region>,
    /// Where the hold is, from the newest hold action.
    hold_at: Option<(Frame, Anchor)>,
    /// While the waveform is grabbed (ADR-0023): the frame the hand puts under the playhead.
    rubber_at: Option<Frame>,
    /// A scroll grab's hand, unclamped (ADR-0023): the view follows it past the file's ends
    /// while the audio target stays clamped. `None` unless a touchpad scroll grab runs.
    rubber_hand: Option<f64>,
    /// The hand's recent positions, fitted into what `Player::scrub` follows.
    hand: Hand,
    /// When the spin-up after letting go of the waveform ends.
    spun_up_at: Option<Instant>,
    /// Where the waveform was let go. The player still reports what is heard from before its jump
    /// there; until the time given, readings further away than the allowed lag are ignored.
    landing: Option<(Frame, Instant)>,
    properties: Option<AudioProps>,
    peaks: Option<Arc<Peaks>>,
    tempo: Vec<TempoReading>,
    pcm: Option<Pcm>,
    /// Has played since it was loaded; until then it is a preview a cursor move may replace.
    started: bool,
    origin: Origin,
}

impl Current {
    fn place_hold(&mut self, at: Frame, anchor: Anchor) {
        self.pending_seek = None;
        self.pending_hold = Some((at, anchor));
        self.hold_at = Some((at, anchor));
    }

    /// `(frames, sample_rate)` once the player has loaded the file and its length is known.
    fn timeline(&self) -> Option<(u64, u32)> {
        match self.media {
            Media::Ready { frames, rate } => frames
                .or_else(|| self.properties.as_ref()?.frames)
                .map(|n| (n, rate)),
            _ => None,
        }
    }

    fn whole(&self) -> Option<Region> {
        self.timeline().and_then(|(n, _)| Region::whole(n))
    }
}

#[derive(Default)]
struct FolderFileTempo {
    readings: Vec<TempoReading>,
    bpm: Option<f32>,
}

#[derive(Default)]
struct FolderAggregate {
    files: HashMap<PathBuf, FolderFileTempo>,
    /// Displayable BPM is finite and positive, so its IEEE bits preserve numeric order.
    bpms: BTreeMap<u32, usize>,
    sum: f64,
    sum_squares: f64,
    count: usize,
}

impl FolderAggregate {
    fn record(&mut self, path: &Path, tempo: Tempo, confidence: Option<f32>) {
        let (previous, current) = {
            let file = self.files.entry(path.to_path_buf()).or_default();
            record_tempo(&mut file.readings, tempo, confidence);
            let current = displayable_bpm(&file.readings);
            let previous = file.bpm;
            file.bpm = current;
            (previous, current)
        };
        if previous == current {
            return;
        }
        if let Some(previous) = previous {
            self.remove(previous);
        }
        if let Some(current) = current {
            self.insert(current);
        }
    }

    fn insert(&mut self, bpm: f32) {
        let value = f64::from(bpm);
        *self.bpms.entry(bpm.to_bits()).or_default() += 1;
        self.sum += value;
        self.sum_squares += value * value;
        self.count += 1;
    }

    fn remove(&mut self, bpm: f32) {
        let key = bpm.to_bits();
        let empty = {
            let count = self.bpms.get_mut(&key).expect("tracked folder BPM");
            *count -= 1;
            *count == 0
        };
        if empty {
            self.bpms.remove(&key);
        }
        let value = f64::from(bpm);
        self.sum -= value;
        self.sum_squares -= value * value;
        self.count -= 1;
    }

    fn summary(&self) -> Option<FolderTempo> {
        let (&min, _) = self.bpms.first_key_value()?;
        let (&max, _) = self.bpms.last_key_value()?;
        let count = self.count as f64;
        let avg = self.sum / count;
        let variance = (self.sum_squares / count - avg * avg).max(0.0);
        Some(FolderTempo::Summary {
            min: f32::from_bits(min),
            max: f32::from_bits(max),
            avg: avg as f32,
            stddev: variance.sqrt() as f32,
        })
    }
}

pub struct App {
    ports: Ports,
    queue: EventQueue,
    keymap: Keymap,
    settings: Settings,
    settings_writable: bool,
    export_root: PathBuf,
    shelves: ShelfSet,
    shelves_writable: bool,
    /// The global shelves state (the `[shelves]` slice): which shelf was last added to.
    shelves_state: ShelvesState,
    shelves_state_writable: bool,
    /// Which toggleable views are shown (the global `[views]` slice, ADR-0047).
    views: ViewsState,
    views_writable: bool,
    session_writable: bool,
    tree: Tree,
    shelf_pane: ShelfPane,
    /// The tempo pane's state machine (ADR-0043, ADR-0044); survives hide/show (ADR-0047).
    tempo: TempoState,
    /// The output target selector's session state (ADR-0052).
    output: OutputState,
    /// Player sync state (ADR-0053); session-scoped, never persisted.
    sync: SyncState,
    /// The most recently hidden pane; `FocusNext` re-shows it when no list pane is visible
    /// (ADR-0047 decision 3).
    last_hidden: Option<Pane>,
    missing: HashSet<PathBuf>,
    /// Loop points set this session (ADR-0026); a file without any loops whole.
    loop_points: HashMap<PathBuf, Region>,
    /// Every file's tempo readings, Signal-first, however the file was loaded: tree rows show
    /// the first displayable reading, with Name fallback when Signal is below the confidence floor.
    /// Cleared when a newer index generation arrives, so old-generation values do not survive a
    /// rebuild. `NowPlaying.tempo` follows the current file alone.
    tempos: HashMap<PathBuf, Vec<TempoReading>>,
    /// Background/index-only direct-child aggregates, keyed by parent path. Interactive readings
    /// and urgent listing changes stay out of this snapshot; a newer index generation clears these
    /// with `tempos` and the next Background enumeration rebuilds them.
    folder_tempos: HashMap<PathBuf, FolderAggregate>,
    /// Events remain queued after the last bounded drain; keeps the view animating until they
    /// are processed.
    events_pending: bool,
    focus: Pane,
    mode: Mode,
    /// The search input above the file list (ADR-0046).
    search: Search,
    /// The command entry in the status bar (ADR-0048).
    command: CommandLine,
    next_query_id: u64,
    /// Whether the "index search unavailable" warning has been shown this run.
    search_unavailable_warned: bool,
    page_size: usize,
    audition: Option<Audition>,
    current: Option<Current>,
    status: Option<Status>,
    index_status: Option<IndexStatus>,
    /// Whether the adapter accepted the startup scan. False keeps folder rows blank when no status
    /// will arrive; true with no status yet means the accepted index is pending and folders without
    /// readings show `indexing...`.
    index_supported: bool,
    quit: bool,
    view: ViewModel,
}

impl App {
    /// Starts the index scan, lists the root, restores the root's session and the global
    /// views slice (ADR-0047), and saves the settings if the root differs from `last_root`.
    /// The scan is requested before every urgent listing.
    pub fn new(ports: Ports, startup: Startup, queue: EventQueue) -> Self {
        let mut warnings = Vec::new();
        let (settings, settings_writable) = loaded(startup.settings, "settings", &mut warnings);
        let (shelves, shelves_writable) = loaded(startup.shelves, "shelves", &mut warnings);
        let (shelves_state, shelves_state_writable) =
            loaded(startup.shelves_state, "shelves state", &mut warnings);
        let (views, views_writable) = loaded(startup.views, "views state", &mut warnings);
        let (session, session_writable) = loaded(startup.session, "session", &mut warnings);
        let session = session.unwrap_or_default();
        // A persisted focus on a hidden pane clamps to the first visible pane (ADR-0047).
        let mut focus = session.focus;
        if !pane_visible(&views, focus)
            && let Some(first) = PANE_ORDER.into_iter().find(|p| pane_visible(&views, *p))
        {
            focus = first;
        }
        let mut tree = Tree::new(startup.root.clone());
        tree.set_sort(session.tree.sort);
        let restored_dirs = tree.restore(
            session
                .tree
                .expanded
                .into_iter()
                .filter(|dir| (ports.file_exists)(dir)),
            session.tree.cursor,
        );
        let shelf_pane = ShelfPane::restore(&shelves, &session.shelves);
        // The sync identity is cached before the ports move into the app (ADR-0053).
        let sync_own_id = ports.sync.own_id();
        let sync_own_name = ports.sync.own_name();
        let mut app = Self {
            ports,
            queue,
            keymap: Keymap::default(),
            settings,
            settings_writable,
            export_root: startup.export_root,
            shelves,
            shelves_writable,
            shelves_state,
            shelves_state_writable,
            views,
            views_writable,
            session_writable,
            tree,
            shelf_pane,
            tempo: TempoState::default(),
            output: OutputState::default(),
            sync: SyncState {
                own_id: sync_own_id,
                name: sync_own_name,
                ..SyncState::default()
            },
            last_hidden: None,
            loop_points: HashMap::new(),
            tempos: HashMap::new(),
            folder_tempos: HashMap::new(),
            events_pending: false,
            missing: HashSet::new(),
            focus,
            mode: Mode::Browse,
            search: Search::default(),
            command: CommandLine::default(),
            next_query_id: 1,
            search_unavailable_warned: false,
            page_size: DEFAULT_PAGE_SIZE,
            audition: None,
            current: None,
            status: None,
            index_status: None,
            index_supported: false,
            quit: false,
            view: ViewModel::default(),
        };
        if !warnings.is_empty() {
            app.say(Level::Warn, warnings.join("; "));
        }
        app.clear_index_results();
        app.index_supported = app.ports.library.scan(&startup.root);
        app.ports.library.list(&startup.root);
        for dir in &restored_dirs {
            app.ports.library.list(dir);
        }
        for name in &session.shelves.expanded {
            app.check_members(name);
        }
        app.restored(Pane::Shelves);
        if app.settings.last_root.as_deref() != Some(startup.root.as_path()) {
            app.settings.last_root = Some(startup.root);
            app.save_settings();
        }
        app.view = app.derive_view();
        app
    }

    /// The contexts a key press resolves through, most specific first (ADR-0047). Modal
    /// contexts take all input. Text entry (the search input, ADR-0046, or the command entry,
    /// ADR-0048) shadows every pane binding — the tap, flag and apply keys included — so typing
    /// still works. Otherwise the tap key resolves while the tempo pane is visible but
    /// unfocused, the tempo pane's global-while-visible keys (auto-apply flag and apply) while
    /// the pane is visible whatever the focus, then the focused pane's context, then `Global`;
    /// `Global`'s binding of the tap key therefore only fires while the pane is hidden.
    fn contexts(&self) -> Vec<Context> {
        match &self.mode {
            Mode::Picker(_) => return vec![Context::Picker],
            Mode::Confirm(_) => return vec![Context::Confirm],
            Mode::Help => return vec![Context::Help],
            Mode::Browse => {}
        }
        if self.sync.popup {
            // The sync popup owns the keyboard while it is open (ADR-0053); opening it
            // unfocuses any text input.
            return vec![Context::SyncPopup];
        }
        if self.output.popup {
            // The popup owns the keyboard while it is open (ADR-0052); opening it
            // unfocuses any text input.
            return vec![Context::OutputPopup];
        }
        if self.command.focused {
            return vec![Context::Command];
        }
        if self.search.focused {
            return vec![Context::Search];
        }
        let mut contexts = Vec::with_capacity(4);
        if self.views.tempo && self.focus != Pane::Tempo {
            contexts.push(Context::TempoTapGlobal);
        }
        if self.views.tempo {
            contexts.push(Context::TempoGlobal);
        }
        contexts.push(match self.focus {
            Pane::Tree => Context::Tree,
            Pane::Shelves => Context::Shelves,
            Pane::Tempo => match self.tempo.source {
                TempoSource::Tap => Context::TempoTap,
                TempoSource::Ext => Context::TempoExt,
            },
        });
        contexts.push(Context::Global);
        contexts
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::SetPageSize(rows) => self.page_size = rows.max(1),
            Action::Quit => {
                self.save_settings();
                self.quit = true;
            }
            Action::SeekStep { .. }
            | Action::SeekToFraction(_)
            | Action::SeekByWidthFraction(_)
            | Action::SeekLines(_) => self.seek(&action),
            Action::ScrubHold(f) => self.scrub_hold(f),
            Action::SetRate(rate) => self.set_rate(rate),
            Action::HoldFromPlayhead => self.hold_from_playhead(),
            Action::NudgeHold(f) => self.nudge_hold(f),
            Action::LoopHeld => self.loop_held(),
            Action::ScrubRelease => self.scrub_release(),
            Action::ScrubScroll(_) => self.scrub_scroll(&action),
            Action::RubberTo(f) => {
                if let Some(at) = self.frame_at(f) {
                    self.rubber(at);
                }
            }
            Action::RubberBy(w) => {
                // The hand accumulates unclamped, so the view can follow it past the file's
                // ends and back without losing the overshoot; only the audio target is
                // clamped (ADR-0023, ADR-0042).
                let from = self.current.as_ref().map(|c| {
                    c.rubber_hand
                        .unwrap_or(c.rubber_at.map_or(c.position.0 as f64, |f| f.0 as f64))
                });
                let target = self.current.as_ref().and_then(Current::timeline).zip(from);
                if let Some(((frames, rate), from)) = target {
                    let seek = Action::SeekByWidthFraction(w);
                    if let Some(to) = seek::unclamped(&seek, from, frames, rate, &self.settings) {
                        self.rubber_hand(to);
                    }
                }
            }
            Action::RubberRelease => self.rubber_release(),
            _ => match self.mode {
                Mode::Browse => self.browse(action),
                Mode::Picker(_) => self.picker(action),
                Mode::Confirm(_) => self.confirm(action),
                Mode::Help => {
                    if matches!(action, Action::ToggleHelp | Action::Cancel) {
                        self.mode = Mode::Browse;
                    }
                }
            },
        }
    }

    fn browse(&mut self, action: Action) {
        let page = self.page_size as isize;
        match action {
            Action::CursorUp if self.sync.popup => self.step_sync(-1),
            Action::CursorDown if self.sync.popup => self.step_sync(1),
            Action::Activate if self.sync.popup => self.confirm_sync(),
            Action::CursorUp if self.output.popup => self.step_output(-1),
            Action::CursorDown if self.output.popup => self.step_output(1),
            Action::Activate if self.output.popup => self.confirm_output(),
            Action::CursorUp if self.command.focused => self.step_command(-1),
            Action::CursorDown if self.command.focused => self.step_command(1),
            Action::CursorUp => self.move_by(-1),
            Action::CursorDown => self.move_by(1),
            Action::PageUp => self.move_by(-page),
            Action::PageDown => self.move_by(page),
            Action::First => {
                self.move_to(0);
            }
            Action::Last => {
                self.move_to(usize::MAX);
            }
            Action::SelectRow { pane, index } => self.focus_row(pane, index),
            Action::Activate => self.activate(),
            Action::CollapseOrParent => self.collapse_or_parent(),
            Action::TogglePlay => self.toggle_play(),
            Action::Restart => self.restart(),
            Action::Stop => self.stop(),
            Action::Cancel if self.search.focused => self.leave_search(true),
            Action::Cancel if self.command.focused => self.close_command(),
            Action::Cancel if self.sync.popup => self.close_sync_popup(),
            Action::Cancel if self.output.popup => self.close_output_popup(),
            Action::Cancel if self.focus == Pane::Tempo && self.views.tempo => self.cancel_tempo(),
            Action::Cancel => self.stop(),
            Action::OpenTapTempo => self.open_tempo_pane(),
            Action::TogglePane(pane) => self.toggle_pane(pane),
            Action::ToggleLoop => self.toggle_loop(),
            Action::ToggleAutoplay => {
                self.settings.autoplay = !self.settings.autoplay;
                self.save_settings();
            }
            Action::TogglePlayNext => {
                self.settings.play_next = !self.settings.play_next;
                self.save_settings();
            }
            Action::ToggleGridMode => {
                self.settings.grid_mode = !self.settings.grid_mode;
                self.save_settings();
            }
            Action::ToggleOffbeat => {
                self.settings.offbeat = !self.settings.offbeat;
                self.save_settings();
            }
            Action::CycleHoldWidth => {
                hold::cycle(&mut self.settings);
                self.hold_width_changed();
            }
            Action::StepHoldWidth { wider } => {
                if hold::step(&mut self.settings, wider) {
                    self.hold_width_changed();
                }
            }
            Action::FocusNext => self.focus_next(),
            Action::OpenShelfPicker => self.open_picker(),
            Action::AddToLastShelf => match self.shelves_state.last_used.clone() {
                Some(name) if self.shelves.get(&name).is_some() => {
                    if let Some(file) = self.selected_file() {
                        self.add_to(&name, file);
                    }
                }
                _ => self.open_picker(),
            },
            Action::Delete if self.search.focused => {
                let mut term = self.search.term.clone();
                term.pop();
                self.set_term(term);
            }
            Action::Delete if self.command.focused => {
                self.command.text.pop();
                self.follow_first_match();
            }
            Action::Delete => self.delete_in_shelves(),
            Action::ExportShelf => self.export_selected_shelf(),
            Action::ToggleHelp => self.mode = Mode::Help,
            Action::FocusSearch => {
                self.command.focused = false;
                self.search.focused = true;
            }
            Action::FocusCommand => self.open_command(),
            Action::CommandDone => self.run_command(),
            Action::CommandComplete => self.complete_command(),
            Action::SearchDone => self.leave_search(false),
            Action::ClearSearch => self.set_term(String::new()),
            Action::SearchNext => self.step_search(true),
            Action::SearchPrev => self.step_search(false),
            Action::TapTempo => self.tempo_tap(),
            Action::ToggleTempoSource => self.toggle_tempo_source(),
            Action::ToggleAutoApply => self.toggle_auto_apply(),
            Action::SelectTempoSource(source) => self.select_tempo_source(source),
            Action::ApplyTapTempo => self.apply_tempo(),
            Action::ToggleOutputPopup => self.toggle_output_popup(),
            Action::CloseOutputPopup => self.close_output_popup(),
            Action::SelectOutput(id) => self.select_output(id),
            Action::ToggleSyncPopup => self.toggle_sync_popup(),
            Action::CloseSyncPopup => self.close_sync_popup(),
            Action::SelectSyncPeer(id) => self.select_sync_peer(id),
            Action::PickerConfirm
            | Action::PickerQuickPick(_)
            | Action::ConfirmYes
            | Action::ConfirmNo
            | Action::SetPageSize(_)
            | Action::Quit
            | Action::SeekStep { .. }
            | Action::SeekToFraction(_)
            | Action::SeekByWidthFraction(_)
            | Action::SeekLines(_)
            | Action::ScrubHold(_)
            | Action::HoldFromPlayhead
            | Action::NudgeHold(_)
            | Action::LoopHeld
            | Action::ScrubRelease
            | Action::ScrubScroll(_)
            | Action::RubberTo(_)
            | Action::RubberBy(_)
            | Action::RubberRelease
            | Action::SetRate(_) => {}
        }
    }

    // ---- cursor and auditioning ----

    fn move_by(&mut self, delta: isize) {
        let cursor = match self.focus {
            Pane::Tree => self.tree.cursor(),
            Pane::Shelves => self.shelf_pane.cursor(&self.shelves),
            // The tempo pane has no list cursor.
            Pane::Tempo => return,
        };
        if let Some(index) = cursor {
            self.move_to(index.saturating_add_signed(delta));
        }
    }

    /// Puts the focused pane's cursor on `index`; returns whether it moved.
    fn select(&mut self, index: usize) -> bool {
        match self.focus {
            Pane::Tree => self.tree.set_cursor(index),
            Pane::Shelves => self.shelf_pane.set_cursor(&self.shelves, index),
            Pane::Tempo => false,
        }
    }

    /// Moves the focused pane's cursor to `index`: auditions the new row and saves the session
    /// when the cursor moved.
    fn move_to(&mut self, index: usize) -> bool {
        let moved = self.select(index);
        if moved {
            self.landed();
            self.save_session();
        }
        moved
    }

    /// Focuses `pane` and puts its cursor on `index`, saving the session when either changed.
    /// Pointer selection also leaves the search input and the command entry for the list
    /// (ADR-0046, ADR-0048). The tempo pane has no rows: a click on it only takes focus
    /// (ADR-0047). A click on a hidden pane is ignored.
    fn focus_row(&mut self, pane: Pane, index: usize) {
        if !self.visible(pane) {
            return;
        }
        self.search.focused = false;
        self.command.focused = false;
        if pane == Pane::Tempo {
            if self.focus != pane {
                self.focus = pane;
                self.save_session();
            }
            return;
        }
        let focus_changed = self.focus != pane;
        self.focus = pane;
        let moved = self.move_to(index);
        if focus_changed && !moved {
            self.save_session();
        }
    }

    /// The cursor arrived on a new row: arm the audition debounce for a file, cancel it otherwise.
    fn landed(&mut self) {
        let due = self.ports.clock.now() + self.settings.audition_debounce();
        self.audition = self
            .selected_source()
            .map(|(path, origin)| Audition { path, origin, due });
    }

    /// A restored cursor settled in `pane`: audition it like a cursor move when the setting asks
    /// for it and `pane` has the focus.
    fn restored(&mut self, pane: Pane) {
        if self.settings.audition_restored && self.focus == pane {
            self.landed();
        }
    }

    fn selected_file(&self) -> Option<PathBuf> {
        self.selected_source().map(|(path, _)| path)
    }

    /// The audio file under the cursor of the focused pane, and where it sits. While the
    /// tempo pane holds focus, Enter is left to the file browser (ADR-0047 amendment), so
    /// the tempo focus reads the tree cursor exactly like the tree focus does.
    fn selected_source(&self) -> Option<(PathBuf, Origin)> {
        match self.focus {
            Pane::Tree | Pane::Tempo => self
                .tree
                .selected()
                .filter(|r| r.entry.kind == EntryKind::File)
                .map(|r| (r.entry.path.clone(), Origin::Tree)),
            Pane::Shelves => match self.shelf_pane.selected(&self.shelves)? {
                ShelfRowId::Member(shelf, item) => Some((item.path, Origin::Shelf(shelf))),
                ShelfRowId::Shelf(_) => None,
            },
        }
    }

    /// Activates the focused pane's cursor row. While the tempo pane holds focus, Enter is
    /// left to the file browser (ADR-0047 amendment): the tree cursor row activates exactly
    /// as with tree focus — a file plays from the start, a directory toggles — and focus
    /// itself does not move.
    fn activate(&mut self) {
        if let Some((file, origin)) = self.selected_source() {
            return self.play_from_start(file, origin);
        }
        match self.focus {
            Pane::Tree | Pane::Tempo => {
                let on_dir = self
                    .tree
                    .selected()
                    .is_some_and(|r| r.entry.kind == EntryKind::Dir);
                if let Some(dir) = self.tree.toggle() {
                    self.ports.library.list(&dir);
                }
                if on_dir {
                    self.save_session();
                }
            }
            Pane::Shelves => {
                if let Some(ShelfRowId::Shelf(name)) = self.shelf_pane.selected(&self.shelves) {
                    self.shelf_pane.toggle(&self.shelves, &name);
                    if self.shelf_pane.is_expanded(&name) {
                        self.check_members(&name);
                    }
                    self.save_session();
                }
            }
        }
    }

    fn collapse_or_parent(&mut self) {
        let moved = match self.focus {
            Pane::Tree => {
                let collapses = self.tree.selected().is_some_and(|r| {
                    r.entry.kind == EntryKind::Dir && self.tree.is_expanded(&r.entry.path)
                });
                let moved = self.tree.collapse_or_parent();
                if collapses || moved {
                    self.save_session();
                }
                moved
            }
            Pane::Shelves => {
                let before = self.shelf_pane.selected(&self.shelves);
                let mut changed = false;
                if let Some(row) = &before {
                    let shelf = row.shelf().clone();
                    let was_expanded = self.shelf_pane.is_expanded(&shelf);
                    self.shelf_pane.collapse(&self.shelves, &shelf);
                    changed = was_expanded || self.shelf_pane.selected(&self.shelves) != before;
                }
                if changed {
                    self.save_session();
                }
                self.shelf_pane.selected(&self.shelves) != before
            }
            Pane::Tempo => false,
        };
        if moved {
            self.landed();
        }
    }

    fn check_members(&mut self, name: &ShelfName) {
        let Some(shelf) = self.shelves.get(name) else {
            return;
        };
        for item in shelf.items() {
            if (self.ports.file_exists)(&item.path) {
                self.missing.remove(&item.path);
            } else {
                self.missing.insert(item.path.clone());
            }
        }
    }

    // ---- panes (ADR-0047) ----

    /// Whether a toggleable view is shown.
    fn visible(&self, pane: Pane) -> bool {
        pane_visible(&self.views, pane)
    }

    /// The first visible pane in the order Tree, Shelves, Tempo, if any.
    fn first_visible(&self) -> Option<Pane> {
        PANE_ORDER.into_iter().find(|p| self.visible(*p))
    }

    /// The next visible pane after `from` in the cyclic order Tree, Shelves, Tempo.
    fn next_visible(&self, from: Pane) -> Option<Pane> {
        let start = PANE_ORDER.iter().position(|p| *p == from)?;
        (1..=PANE_ORDER.len())
            .map(|i| PANE_ORDER[(start + i) % PANE_ORDER.len()])
            .find(|p| self.visible(*p))
    }

    /// Flips a toggleable view's visibility and persists it (ADR-0047).
    fn toggle_pane(&mut self, pane: Pane) {
        if self.visible(pane) {
            self.hide_pane(pane);
        } else {
            self.show_pane(pane);
        }
    }

    /// Shows a toggleable view and persists the change. Showing moves no focus; callers
    /// that mean to focus the pane do so themselves.
    fn show_pane(&mut self, pane: Pane) {
        match pane {
            Pane::Tree => self.views.tree = true,
            Pane::Shelves => self.views.shelves = true,
            Pane::Tempo => self.views.tempo = true,
        }
        self.save_views();
    }

    /// Hides a toggleable view and persists the change (ADR-0047). Hiding the focused pane
    /// moves focus to the next visible pane in the order Tree, Shelves, Tempo. Hiding the
    /// tempo pane stops its capture, keeps the current rate, and resets flag and source to
    /// off/Tap, preserving the tap series and the reading history; hiding the tree pane
    /// clears the search focus but keeps the term filtering.
    fn hide_pane(&mut self, pane: Pane) {
        match pane {
            Pane::Tree => {
                self.views.tree = false;
                self.search.focused = false;
            }
            Pane::Shelves => self.views.shelves = false,
            Pane::Tempo => {
                self.views.tempo = false;
                self.stop_tempo_tracking();
            }
        }
        self.last_hidden = Some(pane);
        self.save_views();
        if self.focus == pane
            && let Some(next) = self.next_visible(pane)
        {
            self.focus = next;
            self.save_session();
        }
    }

    /// Shows the tempo pane and focuses it (ADR-0047): what the tap key's Global binding
    /// does while the pane is hidden. The pane's state survives; a hidden pane is always
    /// back in the tap source.
    fn open_tempo_pane(&mut self) {
        if !self.views.tempo {
            self.views.tempo = true;
            self.save_views();
        }
        if self.focus != Pane::Tempo {
            self.focus = Pane::Tempo;
            self.save_session();
        }
    }

    /// Cycles focus through the visible panes in the order Tree, Shelves, Tempo (ADR-0047).
    /// When no list pane is visible, re-shows the most recently hidden pane and focuses it;
    /// if that pane is already shown, brings the tree back.
    fn focus_next(&mut self) {
        if self.views.tree || self.views.shelves {
            if let Some(next) = self.next_visible(self.focus)
                && next != self.focus
            {
                self.focus = next;
                self.save_session();
            }
            return;
        }
        let pane = self
            .last_hidden
            .filter(|p| !self.visible(*p))
            .unwrap_or(Pane::Tree);
        self.show_pane(pane);
        self.focus = pane;
        self.save_session();
    }

    // ---- transport ----

    /// Loads `path`, requests its facets and makes it the current file.
    fn start(&mut self, path: PathBuf, origin: Origin, play: bool) {
        self.ports.player.load(&path, play);
        self.ports.analysis.request(
            &path,
            &[FacetKind::Properties, FacetKind::Peaks, FacetKind::Tempo],
            Priority::Interactive,
        );
        self.current = Some(Current {
            path,
            media: Media::Loading,
            transport: if play {
                Transport::Playing
            } else {
                Transport::Paused
            },
            rate: 1.0,
            position: Frame(0),
            pending_seek: None,
            pending_hold: None,
            holding: None,
            hold_at: None,
            rubber_at: None,
            rubber_hand: None,
            hand: Hand::default(),
            spun_up_at: None,
            landing: None,
            properties: None,
            peaks: None,
            tempo: Vec::new(),
            pcm: None,
            started: play,
            origin,
        });
    }

    fn play_from_start(&mut self, path: PathBuf, origin: Origin) {
        self.audition = None;
        match self
            .current
            .as_mut()
            .filter(|c| c.path == path && matches!(c.media, Media::Ready { .. }))
        {
            Some(cur) => {
                cur.origin = origin;
                self.restart();
            }
            None => self.start(path, origin, true),
        }
    }

    /// Plays the file after `ended` where the current file was started from: its folder in the
    /// tree, or its shelf. That pane's cursor follows only if it sat on `ended`.
    fn play_next_after(&mut self, ended: &Path) {
        let Some(origin) = self.current.as_ref().map(|c| c.origin.clone()) else {
            return;
        };
        let next = match &origin {
            Origin::Tree => {
                let next = self.tree.next_file_after(ended);
                let on_ended = self.tree.selected().is_some_and(|r| r.entry.path == ended);
                if on_ended
                    && let Some(row) = next.as_deref().and_then(|p| self.tree.row_of(p))
                    && self.tree.set_cursor(row)
                {
                    self.save_session();
                }
                next
            }
            Origin::Shelf(shelf) => {
                let next = next_member_after(&self.shelves, shelf, ended);
                let on_ended = matches!(
                    self.shelf_pane.selected(&self.shelves),
                    Some(ShelfRowId::Member(s, item)) if s == *shelf && item.path == ended
                );
                if on_ended && let Some(item) = &next {
                    let target = ShelfRowId::Member(shelf.clone(), item.clone());
                    let rows = self.shelf_pane.rows(&self.shelves);
                    if let Some(row) = rows.iter().position(|r| *r == target)
                        && self.shelf_pane.set_cursor(&self.shelves, row)
                    {
                        self.save_session();
                    }
                }
                next.map(|item| item.path)
            }
        };
        if let Some(next) = next {
            self.play_from_start(next, origin);
        }
    }

    /// The current file, unless it failed to load.
    fn playable(&mut self) -> Option<&mut Current> {
        self.current.as_mut().filter(|c| c.media != Media::Failed)
    }

    /// The current file's transport, unless it failed to load.
    fn transport(&self) -> Option<Transport> {
        self.current
            .as_ref()
            .filter(|c| c.media != Media::Failed)
            .map(|c| c.transport)
    }

    fn toggle_play(&mut self) {
        let Some(transport) = self.playable().map(|c| c.transport) else {
            return;
        };
        match transport {
            Transport::Playing => {
                self.ports.player.pause();
                self.set_transport(Transport::Paused);
            }
            Transport::Paused => {
                self.flush_seek();
                // Loop mode resumes at the loop's beginning (ADR-0026 amendment): the loop
                // points when the file has them, the whole file otherwise.
                if self.settings.looping {
                    let start = self.current.as_ref().and_then(|cur| {
                        self.loop_points
                            .get(&cur.path)
                            .copied()
                            .or_else(|| cur.whole())
                            .map(|region| region.start())
                    });
                    if let Some(at) = start {
                        if let Some(cur) = self.current.as_mut() {
                            cur.pending_seek = Some(at);
                        }
                        self.flush_seek();
                    }
                }
                // Quantized start while following (ADR-0053): the silent seek happens
                // before playback starts.
                self.sync_quantized_start();
                self.ports.player.play();
                self.set_transport(Transport::Playing);
            }
            Transport::Stopped => {
                self.flush_seek();
                self.sync_quantized_start();
                self.ports.player.play();
                self.set_transport(Transport::Playing);
            }
            Transport::Ended => self.restart(),
        }
    }

    fn restart(&mut self) {
        let player = &mut self.ports.player;
        let Some(cur) = self.current.as_mut().filter(|c| c.media != Media::Failed) else {
            return;
        };
        cur.pending_seek = None;
        player.seek(Frame(0));
        cur.position = Frame(0);
        if cur.transport != Transport::Playing {
            player.play();
            cur.transport = Transport::Playing;
            cur.started = true;
        }
    }

    fn stop(&mut self) {
        let player = &mut self.ports.player;
        let Some(cur) = self.current.as_mut().filter(|c| c.media != Media::Failed) else {
            return;
        };
        player.stop();
        cur.pending_seek = None;
        cur.pending_hold = None;
        cur.holding = None;
        cur.hold_at = None;
        cur.rubber_at = None;
        cur.rubber_hand = None;
        cur.hand.clear();
        cur.spun_up_at = None;
        cur.landing = None;
        cur.position = Frame(0);
        cur.transport = Transport::Stopped;
    }

    // ---- tempo pane ----

    /// One tap of the beat (ADR-0043). The tap key resolves while the pane is visible,
    /// focused or not (ADR-0047); a tap arriving while the pane is hidden is ignored — the
    /// keymap cannot produce it, and a stray action must not record taps. A switch press
    /// never records a tap: only the Tap source does (ADR-0044). Every recorded tap marks
    /// the trigger graph and, from the second tap of a series onward, points the BPM plot
    /// with its estimate (ADR-0047 amendment) — display history that the series gap does
    /// not reset. With the auto-apply flag on, each tap that changes the estimate applies
    /// the new rate at once — the rate tracks the tapped beat continuously, no Enter
    /// needed (ADR-0047 amendment).
    fn tempo_tap(&mut self) {
        if !self.views.tempo || self.tempo.source != TempoSource::Tap {
            return;
        }
        let now = self.ports.clock.now();
        let previous = self.tap_rate();
        // A key repeat is ignored: no mark, no estimate point, no tracking.
        if !tap_tempo::push_tap(&mut self.tempo.taps, now) {
            return;
        }
        // Display history for the tap graphs (ADR-0047 amendment): every recorded tap
        // marks the trigger graph, and every computable estimate points the BPM plot —
        // from the second tap of a series onward. Display history only: the 2 s series
        // gap does not reset it, source switches and hide preserve it, cancel clears it.
        push_display_ring(&mut self.tempo.tap_marks, now, |at| *at, now);
        if let Some(bpm) = tap_tempo::estimate_bpm(&self.tempo.taps) {
            push_display_ring(
                &mut self.tempo.tap_estimates,
                (now, bpm),
                |point| point.0,
                now,
            );
        }
        if self.tempo.auto_apply
            && let Some(rate) = self.tap_rate()
            && Some(rate) != previous
        {
            self.set_rate(rate);
        }
    }

    /// The source-toggle key of the tempo pane (ADR-0047 amendment): Tap ↔ Ext, resolved
    /// while the pane holds focus. The auto-apply flag persists across the switch.
    fn toggle_tempo_source(&mut self) {
        if !self.views.tempo {
            return;
        }
        let next = match self.tempo.source {
            TempoSource::Tap => TempoSource::Ext,
            TempoSource::Ext => TempoSource::Tap,
        };
        self.select_tempo_source(next);
    }

    /// Toggles the auto-apply flag (ADR-0047 amendment), resolved while the pane is visible
    /// whatever the focus. Turning it on applies a computable rate at once (the tapped
    /// estimate in Tap, the latest reading in Ext); turning it off keeps the current rate
    /// and stops tracking, while the capture runs on in Ext.
    fn toggle_auto_apply(&mut self) {
        if !self.views.tempo {
            return;
        }
        self.tempo.auto_apply = !self.tempo.auto_apply;
        if !self.tempo.auto_apply {
            // Turning off keeps the current rate; tracking simply stops.
            return;
        }
        if let Some(rate) = self.estimated_rate() {
            self.set_rate(rate);
        }
    }

    /// Enter in the tempo pane (ADR-0043, ADR-0044): with the flag off, applies the matching
    /// rate in the Tap and Ext sources; with it on, keeps the rate the tracking has reached
    /// (ADR-0047 amendment). The pane stays visible and the capture runs on (ADR-0047).
    fn apply_tempo(&mut self) {
        if !self.views.tempo || self.tempo.auto_apply {
            return;
        }
        if let Some(rate) = self.estimated_rate() {
            self.set_rate(rate);
        }
    }

    /// Esc while the tempo pane holds focus (ADR-0047): a full reset — stop the capture,
    /// keep the current rate, clear the tap series, the tap graphs and the
    /// live rings, back to the Tap source with the flag off — but the pane stays visible.
    fn cancel_tempo(&mut self) {
        self.stop_tempo_tracking();
        self.tempo.taps.clear();
        self.tempo.tap_marks.clear();
        self.tempo.tap_estimates.clear();
        self.tempo.wave.clear();
        self.tempo.history.clear();
        self.tempo.reading = None;
    }

    /// Stops tempo tracking: keeps the current rate — stopping never resets the tempo
    /// (ADR-0053 decision 7 as amended 2027-01, applied here so the pane and sync cannot
    /// diverge) — stops the capture and clears the notice when the Ext source is active,
    /// and resets source and flag to Tap/off. Shared by hiding the pane (which keeps the
    /// tap series and the rings, ADR-0047) and Esc in the focused pane (which clears them).
    fn stop_tempo_tracking(&mut self) {
        if self.tempo.source == TempoSource::Ext {
            self.ports.live_input.stop();
            self.tempo.notice = None;
        }
        self.tempo.source = TempoSource::Tap;
        self.tempo.auto_apply = false;
    }

    /// Switches the tempo pane to `source` (ADR-0044): the source selector's action, reached
    /// from both keys and pointer input. Crossing from Tap into Ext starts a fresh capture
    /// session — empty rings and notice, then `start`; failures arrive as `LiveInputError`
    /// events, which become the notice. Leaving Ext stops the capture and clears the notice,
    /// so Tap stays unaffected. The tap series is preserved across switches, the auto-apply
    /// flag persists, and no rate change happens: if tracking stops with the switch, the
    /// rate simply stays. Ignored while the pane is hidden.
    fn select_tempo_source(&mut self, source: TempoSource) {
        if !self.views.tempo || self.tempo.source == source {
            return;
        }
        let was_ext = self.tempo.source == TempoSource::Ext;
        self.tempo.source = source;
        if source == TempoSource::Tap {
            if was_ext {
                self.ports.live_input.stop();
                self.tempo.notice = None;
            }
        } else if !was_ext {
            self.tempo.wave.clear();
            self.tempo.history.clear();
            self.tempo.reading = None;
            self.tempo.notice = None;
            self.ports.live_input.start();
        }
    }

    /// Opens or closes the output target popup (ADR-0052). Opening re-enumerates, so the
    /// list is fresh each time (devices come and go), unfocuses any text input so the
    /// popup owns the keyboard, and highlights the current target's row. Outside the
    /// browse mode the popup does not open (modals own their input).
    fn toggle_output_popup(&mut self) {
        if !matches!(self.mode, Mode::Browse) {
            return;
        }
        self.output.popup = !self.output.popup;
        if self.output.popup {
            self.command.focused = false;
            self.search.focused = false;
            // The two popups are mutually exclusive (ADR-0053).
            self.sync.popup = false;
            self.sync.selected = None;
            self.output.selected = self.output.current_row();
            self.ports.outputs.refresh();
        } else {
            self.output.selected = None;
        }
    }

    fn close_output_popup(&mut self) {
        self.output.popup = false;
        self.output.selected = None;
    }

    /// Selects an output target (ADR-0052): `None` is the default routing. The selection
    /// is session-scoped and applied at once; a failure arrives later as `OutputError`.
    fn select_output(&mut self, id: Option<String>) {
        self.output.popup = false;
        self.output.selected = None;
        self.output.notice = None;
        match id {
            None => {
                self.output.current = None;
                self.output.current_label = "Default".to_owned();
                self.ports.outputs.select(None);
            }
            Some(id) => {
                let label = self
                    .output
                    .targets
                    .iter()
                    .find(|t| t.id == id)
                    .map(OutputTarget::label);
                self.output.current = Some(id.clone());
                if let Some(label) = label {
                    self.output.current_label = label;
                }
                self.ports.outputs.select(Some(&id));
            }
        }
    }

    /// Moves the popup highlight by `delta`, wrapping around the rows (ADR-0052 keyboard
    /// navigation; the Default row is 0). Without a highlight, the down key selects the
    /// first row and the up key the last.
    fn step_output(&mut self, delta: isize) {
        let count = self.output.targets.len() + 1;
        let next = match self.output.selected {
            Some(index) => (index + count).saturating_add_signed(delta) % count,
            None if delta >= 0 => 0,
            None => count - 1,
        };
        self.output.selected = Some(next);
    }

    /// Selects the highlighted popup row (ADR-0052): Enter confirms the highlight, like a
    /// click on the row. A stale highlight (the list changed underneath) just closes.
    fn confirm_output(&mut self) {
        let Some(index) = self.output.selected else {
            return;
        };
        let id = match index {
            0 => None,
            i => match self.output.targets.get(i - 1) {
                Some(target) => Some(target.id.clone()),
                None => {
                    self.close_output_popup();
                    return;
                }
            },
        };
        self.select_output(id);
    }

    /// The sync popup rows in display order (ADR-0053): peers by name, then id.
    fn sync_rows(&self) -> Vec<&SyncPeer> {
        let mut peers: Vec<&SyncPeer> = self.sync.peers.values().collect();
        peers.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        peers
    }

    /// The popup row of the followed peer (ADR-0053): the None row (0), or the peer's row
    /// (1-based into the sorted peers). `None` when the followed peer is gone.
    fn follow_row(&self) -> Option<usize> {
        self.sync.follow.as_ref().and_then(|id| {
            self.sync_rows()
                .iter()
                .position(|p| p.id == *id)
                .map(|i| i + 1)
        })
    }

    /// The display name of a peer id, for notices and the pill.
    fn peer_name(&self, id: &str) -> String {
        self.sync
            .peers
            .get(id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| id.chars().take(8).collect())
    }

    /// Opens or closes the sync peer popup (ADR-0053). Opening unfocuses any text input
    /// and closes the output popup; the two popups are mutually exclusive.
    fn toggle_sync_popup(&mut self) {
        if !matches!(self.mode, Mode::Browse) {
            return;
        }
        self.sync.popup = !self.sync.popup;
        if self.sync.popup {
            self.command.focused = false;
            self.search.focused = false;
            self.output.popup = false;
            self.output.selected = None;
            self.sync.selected = self.follow_row().or(Some(0));
        } else {
            self.sync.selected = None;
        }
    }

    fn close_sync_popup(&mut self) {
        self.sync.popup = false;
        self.sync.selected = None;
    }

    /// Follows a sync peer (ADR-0053): `None` unfollows. A follow that would close a
    /// cycle is refused with a notice; a follow while both play jump-aligns at once.
    fn select_sync_peer(&mut self, id: Option<String>) {
        self.sync.popup = false;
        self.sync.selected = None;
        self.sync.notice = None;
        match id {
            None => self.unfollow_sync(),
            Some(id) => {
                if self.sync.follow.as_deref() == Some(id.as_str()) {
                    // Confirming the followed row toggles off (ADR-0053 mockup).
                    self.unfollow_sync();
                    return;
                }
                if !self.sync.peers.contains_key(&id) {
                    self.sync.notice = Some("that peer is gone".to_owned());
                    return;
                }
                if sync::closes_cycle(&self.sync.peers, &self.sync.own_id, &id) {
                    let name = self.peer_name(&id);
                    self.sync.notice = Some(format!("cycle refused: {name} follows you"));
                    return;
                }
                self.sync.follow = Some(id.clone());
                self.sync.mode = PhaseState::Aligning;
                self.ports.sync.follow(Some(&id));
                // Snap an active loop to the beat grid so its wraps preserve phase.
                self.sync_snap_active_loop();
                self.sync_jump_align();
            }
        }
    }

    /// Unfollows (ADR-0053, decision 7 as amended 2027-01): the current rate is kept — the
    /// tempo-matched rate stays instead of jumping back to a rate held at follow time.
    fn unfollow_sync(&mut self) {
        if self.sync.follow.take().is_some() {
            self.ports.sync.follow(None);
        }
        self.sync.mode = PhaseState::Hidden;
        self.sync.phase_ms = None;
    }

    /// Moves the sync popup highlight by `delta`, wrapping (ADR-0053; the None row is 0).
    fn step_sync(&mut self, delta: isize) {
        let count = self.sync.peers.len() + 1;
        let next = match self.sync.selected {
            Some(index) => (index + count).saturating_add_signed(delta) % count,
            None if delta >= 0 => 0,
            None => count - 1,
        };
        self.sync.selected = Some(next);
    }

    /// Confirms the highlighted sync popup row (ADR-0053): Enter follows, like a click.
    fn confirm_sync(&mut self) {
        let Some(index) = self.sync.selected else {
            return;
        };
        let id = match index {
            0 => None,
            i => match self.sync_rows().get(i - 1) {
                Some(peer) => Some(peer.id.clone()),
                None => {
                    self.close_sync_popup();
                    return;
                }
            },
        };
        self.select_sync_peer(id);
    }

    /// The grid phase shift for sync (ADR-0053): the offbeat toggle moves every grid by
    /// half a beat, and sync must respect it like the displayed markers do.
    fn sync_phase_shift(&self) -> f64 {
        if self.settings.offbeat { 0.5 } else { 0.0 }
    }

    /// The sync grid parameters for the current settings (ADR-0053).
    fn sync_grid(&self, sample_rate: u32) -> SyncGrid {
        SyncGrid {
            rate: sample_rate,
            min_confidence: hold::MIN_CONFIDENCE,
            phase_shift: self.sync_phase_shift(),
        }
    }

    /// This instance's beat grid at the predicted playhead (ADR-0053), with the file's
    /// length and sample rate. `None` when no track is loaded or no usable grid exists.
    fn own_grid(&self, now: Instant) -> Option<(sync::Grid, u64, u32)> {
        let cur = self.current.as_ref()?;
        let (frames, sample_rate) = cur.timeline()?;
        let playing = cur.transport == Transport::Playing;
        let at = sync::predicted_frame(
            self.sync.own_pos,
            cur.position,
            playing,
            cur.rate,
            sample_rate,
            now,
        );
        let fit = self
            .sync
            .fit_cache
            .get(&cur.path)
            .and_then(|(_, fit)| fit.as_ref());
        let grid = sync::grid_at(&cur.tempo, at, self.sync_grid(sample_rate), fit)?;
        Some((grid, frames, sample_rate))
    }

    /// ADR-0054: (re)computes the fitted phase signal for the current track and caches
    /// it keyed by path. No-op until the track's timeline (sample rate) is known;
    /// called on load and on tempo facets so either arrival order lands the fit.
    fn sync_recompute_fit(&mut self) {
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let Some((_, sample_rate)) = cur.timeline() else {
            return;
        };
        let path = cur.path.clone();
        let readings = cur.tempo.clone();
        let signal = readings.iter().find(|r| r.tempo.basis == Basis::Signal);
        let map_ptr = signal
            .and_then(|r| r.tempo.map.as_ref())
            .map_or(0, |m| std::sync::Arc::as_ptr(m) as usize);
        if self
            .sync
            .fit_cache
            .get(&path)
            .is_some_and(|(ptr, _)| *ptr == map_ptr)
        {
            return; // same tempo map already fitted
        }
        let started = std::time::Instant::now();
        let fit = signal
            .and_then(|r| r.tempo.map.as_ref())
            .and_then(|map| map.fit_phase_signal(sample_rate, sync::FIT_FULL_WEIGHT_CONFIDENCE));
        log::debug!(target: "sync", "fit {path:?} ({:?}): {}", started.elapsed(), match &fit {
            Some(f) => format!(
                "accepted bpm={:.3} coverage={:.2} spread={:.4} min_quarter={:.2} ratio={:.3} trim={:.2} fit_bpm={:.1} segs={}",
                f.bpm,
                f.coverage,
                f.spread_beats,
                f.min_quarter_coverage,
                f.fit_ratio,
                f.fit_trim,
                f.fit_bpm,
                f.segments.as_ref().map_or(1, |s| s.len())
            ),
            None => "rejected (gate or no grid)".to_owned(),
        });
        if self.sync.fit_cache.len() >= sync::FIT_CACHE_CAP {
            self.sync.fit_cache.clear();
        }
        self.sync.fit_cache.insert(path, (map_ptr, fit));
    }

    /// Jump-aligns to the followed peer (ADR-0053): while both play, seeks to the nearest
    /// frame whose phase matches the leader's now — at the match ratio k, the leader
    /// phase scaled by k (decision 4 amendment 2027-01-02). While paused, the own play
    /// press aligns instead (`sync_quantized_start`).
    fn sync_jump_align(&mut self) {
        let now = self.ports.clock.now();
        let Some(follow) = self.sync.follow.clone() else {
            return;
        };
        let Some(leader) = self.sync.peers.get(&follow).cloned() else {
            return;
        };
        let Some(target) = sync::leader_phase_now(&leader, now) else {
            return;
        };
        let Some((grid, frames, sample_rate)) = self.own_grid(now) else {
            return;
        };
        // Ratio-aware align target (ADR-0053 decision 4 amendment 2027-01-02): the
        // leader phase scaled by the match ratio k, wrapped into the own grid's phase.
        // leader_phase_now guarantees a usable leader BPM here.
        let k = leader
            .bpm
            .map_or(1.0, |bpm| tap_tempo::match_ratio(bpm, grid.bpm).0);
        // Latency-compensated align target (ADR-0053 decision 2): the hold rests where
        // the compensated error is zero, so the align lands there too — the k-scaled
        // leader phase plus the latency offset (own phase ahead when the own latency
        // exceeds the leader's). leader_phase_now guarantees a usable leader BPM here.
        let target = (sync::scaled_phase_target(target, k)
            + sync::latency_offset_beats(
                self.ports.player.output_latency(),
                leader.output_latency,
                leader.bpm.unwrap_or(grid.bpm),
                k,
            ))
        .rem_euclid(1.0);
        // Stay inside the active loop when one is in effect (ADR-0053 loop handling).
        let bounds = self.active_loop();
        let grid_params = self.sync_grid(sample_rate);
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        if cur.transport != Transport::Playing {
            return;
        }
        let from = Frame(sync::predicted_frame(
            self.sync.own_pos,
            cur.position,
            true,
            cur.rate,
            sample_rate,
            now,
        ));
        let Some(to) = grid.frame_at_phase(target, from.0, grid_params, frames, bounds) else {
            return;
        };
        cur.pending_seek = Some(Frame(to));
        self.flush_seek();
    }

    /// Quantized start on the own play press while following (ADR-0053): a silent seek
    /// aligns the phase with the leader before playback starts — at the match ratio k,
    /// to the k-scaled leader phase (decision 4 amendment 2027-01-02). No-ops when not
    /// following, when the leader is not playing, or when no usable grid exists.
    fn sync_quantized_start(&mut self) {
        if self.sync.follow.is_none() {
            return;
        }
        let now = self.ports.clock.now();
        let Some(follow) = self.sync.follow.clone() else {
            return;
        };
        let Some(leader) = self.sync.peers.get(&follow).cloned() else {
            return;
        };
        let Some(target) = sync::leader_phase_now(&leader, now) else {
            return;
        };
        let Some((grid, frames, sample_rate)) = self.own_grid(now) else {
            return;
        };
        // Ratio-aware align target (ADR-0053 decision 4 amendment 2027-01-02): the
        // leader phase scaled by the match ratio k, wrapped into the own grid's phase.
        // leader_phase_now guarantees a usable leader BPM here.
        let k = leader
            .bpm
            .map_or(1.0, |bpm| tap_tempo::match_ratio(bpm, grid.bpm).0);
        // Latency-compensated align target (ADR-0053 decision 2): the hold rests where
        // the compensated error is zero, so the align lands there too — the k-scaled
        // leader phase plus the latency offset (own phase ahead when the own latency
        // exceeds the leader's). leader_phase_now guarantees a usable leader BPM here.
        let target = (sync::scaled_phase_target(target, k)
            + sync::latency_offset_beats(
                self.ports.player.output_latency(),
                leader.output_latency,
                leader.bpm.unwrap_or(grid.bpm),
                k,
            ))
        .rem_euclid(1.0);
        // Stay inside the active loop when one is in effect (ADR-0053 loop handling).
        let bounds = self.active_loop();
        let grid_params = self.sync_grid(sample_rate);
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let from = Frame(sync::predicted_frame(
            self.sync.own_pos,
            cur.position,
            false,
            cur.rate,
            sample_rate,
            now,
        ));
        let Some(to) = grid.frame_at_phase(target, from.0, grid_params, frames, bounds) else {
            return;
        };
        cur.pending_seek = Some(Frame(to));
        self.flush_seek();
    }

    /// The loop region currently in effect (ADR-0026), when loop mode is on: the file's
    /// loop points, else the whole file.
    fn active_loop(&self) -> Option<Region> {
        if !self.settings.looping {
            return None;
        }
        let cur = self.current.as_ref()?;
        self.loop_points
            .get(&cur.path)
            .copied()
            .or_else(|| cur.whole())
    }

    /// Snaps a loop region to the chained beat grid while following (ADR-0053 loop
    /// snapping): a wrap of a non-beat-aligned loop re-injects phase error every wrap,
    /// which the rate hold cannot close before the next wrap. Unchanged when not
    /// following or when no grid is available.
    fn sync_snap_loop(&self, region: Region) -> Region {
        if self.sync.follow.is_none() {
            return region;
        }
        let now = self.ports.clock.now();
        let Some((grid, frames, sample_rate)) = self.own_grid(now) else {
            return region;
        };
        let grid_params = self.sync_grid(sample_rate);
        let start = grid.frame_at_phase(0.0, region.start().0, grid_params, frames, None);
        let end = grid.frame_at_phase(0.0, region.end().0, grid_params, frames, None);
        match (start, end) {
            (Some(s), Some(e)) if e > s => Region::new(Frame(s), Frame(e)).unwrap_or(region),
            _ => region,
        }
    }

    /// Snaps the active loop to the beat grid when a follow starts (ADR-0053), so its
    /// wraps preserve phase.
    fn sync_snap_active_loop(&mut self) {
        let Some(region) = self.active_loop() else {
            return;
        };
        let snapped = self.sync_snap_loop(region);
        if snapped == region {
            return;
        }
        if let Some(cur) = self.current.as_ref() {
            self.loop_points.insert(cur.path.clone(), snapped);
        }
        self.ports.player.set_loop(Some(snapped));
    }

    /// This instance's own heartbeat state (ADR-0053). The output latency is the player's
    /// measured playhead-to-speaker latency (`Player::output_latency`), so followers can
    /// compensate the systematic phase offset (ADR-0053 decision 2).
    fn own_sync_state(&self, now: Instant) -> OwnSyncState {
        let (transport, bpm, phase) = match self.current.as_ref() {
            None => (PeerTransport::Empty, None, 0.0),
            Some(cur) => {
                let transport = match cur.transport {
                    Transport::Playing => PeerTransport::Playing,
                    Transport::Paused | Transport::Stopped => PeerTransport::Paused,
                    Transport::Ended => PeerTransport::Ended,
                };
                match self.own_grid(now) {
                    // The heartbeat carries the effective BPM (source tempo × rate).
                    Some((grid, _, _)) => (transport, Some(grid.bpm * cur.rate), grid.phase),
                    None => (transport, None, 0.0),
                }
            }
        };
        OwnSyncState {
            bpm,
            phase,
            at: now,
            transport,
            output_latency: self.ports.player.output_latency(),
        }
    }

    /// The sync step of `tick` (ADR-0053): tracks the own position sample, publishes the
    /// own heartbeat state at the cadence, and runs the phase control loop.
    fn sync_tick(&mut self) {
        let now = self.ports.clock.now();
        // Position readings right after a seek are stale (the landing window); skip them
        // so the phase prediction does not lurch.
        let landing = self.current.as_ref().is_some_and(|c| c.landing.is_some());
        // Re-anchor only when the position value changes: position() refreshes at
        // output-callback boundaries, so re-stamping the same reading every tick would
        // freeze the prediction between boundaries and jump a whole boundary chunk at
        // each one (ADR-0053 decision 4).
        if !landing
            && let Some(Frame(at)) = self.ports.player.position()
            && self.sync.own_pos.is_none_or(|(Frame(prev), _)| prev != at)
        {
            self.sync.own_pos = Some((Frame(at), now));
        }
        if self.sync.next_publish.is_none_or(|t| now >= t) {
            self.sync.next_publish = Some(now + sync::PUBLISH_EVERY);
            let own = self.own_sync_state(now);
            self.ports.sync.publish(own);
        }
        if self.sync.next_control.is_none_or(|t| now >= t) {
            self.sync.next_control = Some(now + sync::CONTROL_EVERY);
            self.sync_control(now);
            self.sync_resnap_loop_if_needed(now);
        }
    }

    /// The phase control loop (ADR-0053): tempo-match the leader at the closest
    /// metrical ratio — 1:1, half-time or double-time (decision 4 amendment
    /// 2027-01-02) — and hold the phase with a temporary rate offset while the leader
    /// plays. Transport is never touched.
    fn sync_control(&mut self, now: Instant) {
        let Some(follow) = self.sync.follow.clone() else {
            self.sync.mode = PhaseState::Hidden;
            self.sync.phase_ms = None;
            return;
        };
        let Some(leader) = self.sync.peers.get(&follow).cloned() else {
            self.sync.mode = PhaseState::Lost;
            self.sync.phase_ms = None;
            return;
        };
        let Some((grid, _, _)) = self.own_grid(now) else {
            self.sync.mode = PhaseState::Hidden;
            self.sync.phase_ms = None;
            if self.sync.notice.is_none() {
                self.sync.notice = Some("no beat grid for this track; sync unavailable".to_owned());
            }
            return;
        };
        let Some(leader_bpm) = leader.bpm.filter(|b| b.is_finite() && *b > 0.0) else {
            self.sync.mode = PhaseState::Pending;
            self.sync.phase_ms = None;
            return;
        };
        // Tempo match (ADR-0053 decision 4 amendment 2027-01-02): the leader heard at
        // the closest of 1:1, half-time and double-time — k · leader_bpm against the
        // own grid — instead of a forced 1:1 match. Effective BPM = source tempo × rate.
        let (k, match_rate) = tap_tempo::match_ratio(leader_bpm, grid.bpm);
        let playing = self
            .current
            .as_ref()
            .is_some_and(|c| c.transport == Transport::Playing);
        let (mode, phase_ms, rate) = if !playing {
            (PhaseState::Paused, None, match_rate)
        } else if leader.transport != PeerTransport::Playing {
            // A frozen phase is not chased; the tempo match persists (ADR-0053).
            (PhaseState::Pending, None, match_rate)
        } else if let Some(target) = sync::leader_phase_now(&leader, now) {
            // Ratio-aware phase hold (decision 4 amendment 2027-01-02): the own phase
            // against the k-scaled leader phase — at k != 1 the 1:1 error sawtooths and
            // the proportional hold would fight the match.
            // Latency-compensated (ADR-0053 decision 2): each instance's position() is
            // true in its own domain, offset by the playhead-to-speaker residue it
            // publishes, so the latency difference maps 1:1 into phase error. The hold
            // rests where the compensated error is zero — own position-domain phase
            // ahead by the offset when the own latency exceeds the leader's.
            let error_beats = sync::phase_error_beats(grid.phase, target, k)
                - sync::latency_offset_beats(
                    self.ports.player.output_latency(),
                    leader.output_latency,
                    leader_bpm,
                    k,
                );
            // Real-time milliseconds on the matched beat period (leader_bpm · k), so
            // LOCK_MS reads real time at any ratio (basis decision, amendment
            // 2027-01-02).
            let error_ms = sync::phase_error_ms(error_beats, leader_bpm, k);
            let mode = if error_ms.abs() <= sync::LOCK_MS {
                PhaseState::Locked
            } else {
                PhaseState::Drifting
            };
            (
                mode,
                Some(error_ms),
                sync::hold_rate(match_rate, error_beats),
            )
        } else {
            (PhaseState::Pending, None, match_rate)
        };
        self.sync.mode = mode;
        self.sync.phase_ms = phase_ms;
        self.sync_apply_rate(rate);
    }

    /// Applies a rate from the sync loop (ADR-0053), bypassing `set_rate` so the loop
    /// does not break its own follow; unchanged rates are not re-sent.
    fn sync_apply_rate(&mut self, rate: f32) {
        let rate = rate.clamp(MIN_RATE, MAX_RATE);
        let changed = self
            .current
            .as_ref()
            .is_some_and(|c| (c.rate - rate).abs() > 1e-4);
        if !changed {
            return;
        }
        if let Some(cur) = self.playable() {
            cur.rate = rate;
        }
        self.ports.player.set_rate(rate);
    }

    /// Re-snaps explicit loop points to the beat grid when they are not beat-aligned
    /// (ADR-0053): covers loops set before the grid existed or before following started,
    /// and map replacements. Whole-file loops are never snapped; holds and scrubs are
    /// left alone.
    fn sync_resnap_loop_if_needed(&mut self, now: Instant) {
        if self.sync.follow.is_none()
            || !self.settings.looping
            || self
                .current
                .as_ref()
                .is_some_and(|c| c.holding.is_some() || c.rubber_at.is_some())
        {
            return;
        }
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let Some(region) = self.loop_points.get(&cur.path).copied() else {
            return;
        };
        let Some((grid, _, sample_rate)) = self.own_grid(now) else {
            return;
        };
        let grid_params = self.sync_grid(sample_rate);
        let beat_aligned = |frame: Frame| {
            grid.phase_at(frame.0, grid_params)
                .is_some_and(|(phase, _)| phase.min(1.0 - phase) < 0.002)
        };
        if beat_aligned(region.start()) && beat_aligned(region.end()) {
            return;
        }
        let snapped = self.sync_snap_loop(region);
        if snapped == region {
            return;
        }
        if let Some(cur) = self.current.as_ref() {
            self.loop_points.insert(cur.path.clone(), snapped);
        }
        self.ports.player.set_loop(Some(snapped));
        log::debug!(target: "sync", "re-snapped loop {:?} -> {:?}", region, snapped);
    }

    /// The sync view snapshot (ADR-0053).
    fn derive_sync_pane(&self) -> SyncPane {
        let now = self.ports.clock.now();
        let pill = match &self.sync.follow {
            None => "sync: off".to_owned(),
            Some(id) => {
                let glyph = match self.sync.mode {
                    PhaseState::Pending => "◐",
                    PhaseState::Lost => "?",
                    PhaseState::Hidden => "!",
                    _ => "▶",
                };
                format!("sync: {glyph} {}", self.peer_name(id))
            }
        };
        let own = self.own_grid(now);
        let own_playing = self
            .current
            .as_ref()
            .is_some_and(|c| c.transport == Transport::Playing);
        let mut rows = vec![SyncPeerRow {
            id: None,
            label: "None (free rate)".to_owned(),
            detail: String::new(),
            following: self.sync.follow.is_none(),
        }];
        rows.extend(self.sync_rows().iter().map(|p| {
            let short: String = p.id.chars().take(8).collect();
            let mut detail = match p.bpm {
                Some(bpm) if bpm.is_finite() && bpm > 0.0 => {
                    format!("{bpm:.1} BPM · {}", sync::transport_label(p.transport))
                }
                _ => sync::transport_label(p.transport).to_owned(),
            };
            // The viewer's signed phase error to this peer, while both play —
            // ratio-aware, as the control loop computes it for the followed peer
            // (ADR-0053 decision 4 amendment 2027-01-02).
            if own_playing
                && p.transport == PeerTransport::Playing
                && let (Some((grid, _, _)), Some(target), Some(bpm)) =
                    (own.as_ref(), sync::leader_phase_now(p, now), p.bpm)
            {
                let k = tap_tempo::match_ratio(bpm, grid.bpm).0;
                let error =
                    sync::phase_error_ms(sync::phase_error_beats(grid.phase, target, k), bpm, k);
                detail.push_str(&format!(" · {error:+.0} ms"));
            }
            SyncPeerRow {
                id: Some(p.id.clone()),
                label: format!("{} · {short}", p.name),
                detail,
                following: self.sync.follow.as_deref() == Some(p.id.as_str()),
            }
        }));
        SyncPane {
            pill,
            rows,
            popup: self.sync.popup,
            selected: self.sync.selected,
            notice: self.sync.notice.clone(),
            phase_ms: self.sync.phase_ms,
            phase_state: self.sync.mode,
            self_name: self.sync.name.clone(),
            self_id_short: self.sync.own_id.chars().take(8).collect(),
            followed_by: self
                .sync
                .peers
                .values()
                .filter(|p| p.follows.as_deref() == Some(self.sync.own_id.as_str()))
                .count(),
        }
    }

    /// The rate the pane currently estimates (ADR-0043, ADR-0044): the tapped tempo in
    /// the Tap source, the latest confident reading in Ext, each matched to the track's
    /// source tempo at the playhead at the closest metrical ratio — 1:1, half-time or
    /// double-time (ADR-0053/0043/0044 amendments 2027-01-02). `None` when no estimate
    /// or no usable track tempo exists — the apply key then applies nothing.
    fn estimated_rate(&self) -> Option<f32> {
        match self.tempo.source {
            TempoSource::Tap => self.tap_rate(),
            TempoSource::Ext => self.live_rate(),
        }
    }

    /// The rate the tap source estimates: the tapped tempo matched to the track's source
    /// tempo at the playhead at the closest metrical ratio, when both exist (ADR-0043,
    /// ratio-aware since the 2027-01-02 amendment).
    fn tap_rate(&self) -> Option<f32> {
        let tapped = tap_tempo::estimate_bpm(&self.tempo.taps)?;
        let cur = self.current.as_ref()?;
        let track = hold::bpm_at(&cur.tempo, cur.position.0)?;
        Some(tap_tempo::matching_rate(tapped, track))
    }

    /// The rate the Ext source estimates (ADR-0044): the current detected tempo matched to
    /// the track's source tempo at the playhead at the closest metrical ratio (ratio-aware
    /// since the 2027-01-02 amendment), once the reading's confidence reaches the floor
    /// and the track tempo is usable.
    fn live_rate(&self) -> Option<f32> {
        let (bpm, confidence) = self.tempo.reading?;
        if confidence < hold::MIN_CONFIDENCE {
            return None;
        }
        let cur = self.current.as_ref()?;
        let track = hold::bpm_at(&cur.tempo, cur.position.0)?;
        Some(tap_tempo::matching_rate(bpm, track))
    }

    /// Sets the manual playback rate (ADR-0040): source frames per output frame, pitch
    /// following speed. Clamped to the range the `Player` port accepts; forwarded at once
    /// so the heard audio and the drawn playhead stay together.
    fn set_rate(&mut self, rate: f32) {
        let rate = rate.clamp(MIN_RATE, MAX_RATE);
        // A manual rate change while following breaks the follow (ADR-0053): explicit
        // intent wins. The sync loop bypasses this wrapper and calls the port directly.
        if self.sync.follow.is_some() {
            self.unfollow_sync();
        }
        let Some(cur) = self.playable() else {
            return;
        };
        cur.rate = rate;
        self.ports.player.set_rate(rate);
    }

    fn set_transport(&mut self, transport: Transport) {
        if let Some(cur) = self.current.as_mut() {
            cur.transport = transport;
            cur.started |= transport == Transport::Playing;
        }
    }

    fn toggle_loop(&mut self) {
        self.settings.looping = !self.settings.looping;
        self.save_settings();
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        if !self.settings.looping {
            self.loop_points.remove(&cur.path);
        }
        if let Some(region) = cur.whole() {
            self.ports
                .player
                .set_loop(self.settings.looping.then_some(region));
        }
    }

    /// Turns the held loop into the file's loop points and lets go of it. The loop is set before
    /// the release so that playback never leaves the region.
    fn loop_held(&mut self) {
        self.flush_hold();
        let Some(cur) = self.current.as_ref() else {
            return;
        };
        let Some(region) = cur.holding else {
            return;
        };
        let path = cur.path.clone();
        // Snap the new loop points to the beat grid while following (ADR-0053).
        let region = self.sync_snap_loop(region);
        self.loop_points.insert(path, region);
        self.ports.player.set_loop(Some(region));
        self.scrub_release();
        if !self.settings.looping {
            self.settings.looping = true;
            self.save_settings();
        }
    }

    /// Records the target; the player gets one seek per tick (a burst is coalesced).
    fn seek(&mut self, action: &Action) {
        let settings = &self.settings;
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let Some((frames, rate)) = cur.timeline() else {
            return;
        };
        let from = cur.pending_seek.unwrap_or(cur.position);
        if let Some(to) = seek::target(action, from, frames, rate, settings) {
            cur.pending_seek = Some(to);
        }
    }

    /// The frame at fraction `f` of the current file, once its length is known.
    fn frame_at(&self, f: f64) -> Option<Frame> {
        let (frames, rate) = self.current.as_ref()?.timeline()?;
        seek::target(
            &Action::SeekToFraction(f),
            Frame(0),
            frames,
            rate,
            &self.settings,
        )
    }

    fn scrub_hold(&mut self, f: f64) {
        let Some(at) = self.frame_at(f) else {
            return;
        };
        if let Some(cur) = self.current.as_mut() {
            cur.place_hold(at, Anchor::Centre);
        }
    }

    fn hold_from_playhead(&mut self) {
        if let Some(cur) = self.current.as_mut()
            && cur.timeline().is_some()
        {
            let at = cur.pending_seek.unwrap_or(cur.position);
            cur.place_hold(at, Anchor::Start);
        }
    }

    /// Saves the width and gives it to a running hold, which stays where it was put.
    fn hold_width_changed(&mut self) {
        self.save_settings();
        if let Some(cur) = self.current.as_mut()
            && let Some((at, anchor)) = cur.hold_at
        {
            cur.place_hold(at, anchor);
        }
    }

    /// Moves the loop from where it lies, not from the last target: at the end of the file the
    /// loop stops short of that, and nudging back must take effect at once.
    fn nudge_hold(&mut self, f: f64) {
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let Some((frames, _)) = cur.timeline() else {
            return;
        };
        let start = cur.holding.map(|region| (region.start(), Anchor::Start));
        if let Some((from, anchor)) = cur.pending_hold.or(start) {
            let to = from.0 as f64 + f * frames as f64;
            let to = Frame(to.round().clamp(0.0, frames as f64) as u64);
            cur.place_hold(to, anchor);
        }
    }

    /// Starts a hold at the playhead or moves the running one, by a scroll's seek distance.
    fn scrub_scroll(&mut self, action: &Action) {
        let settings = &self.settings;
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let Some((frames, rate)) = cur.timeline() else {
            return;
        };
        let Action::ScrubScroll(w) = *action else {
            return;
        };
        let (from, anchor) = cur.hold_at.unwrap_or((cur.position, Anchor::Centre));
        let seek = Action::SeekByWidthFraction(w);
        if let Some(to) = seek::target(&seek, from, frames, rate, settings) {
            cur.place_hold(to, anchor);
        }
    }

    /// Grabs the waveform, or moves it, so that `at` plays (ADR-0023). Ends any hold.
    fn rubber(&mut self, at: Frame) {
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        cur.pending_seek = None;
        cur.pending_hold = None;
        cur.holding = None;
        cur.hold_at = None;
        cur.landing = None;
        cur.rubber_at = Some(at);
        cur.rubber_hand = None;
    }

    /// Moves a scroll grab's hand to `at`, unclamped: the view follows it past the file's ends
    /// while the audio target stays clamped to the file (ADR-0023, ADR-0042).
    fn rubber_hand(&mut self, at: f64) {
        let frames = self
            .current
            .as_ref()
            .and_then(Current::timeline)
            .map_or(u64::MAX, |(n, _)| n);
        self.rubber(Frame(at.round().clamp(0.0, frames as f64) as u64));
        if let Some(cur) = self.current.as_mut() {
            cur.rubber_hand = Some(at);
        }
    }

    fn scrub_feel(&self) -> ScrubFeel {
        let ms = |ms: u32| Duration::from_millis(u64::from(ms));
        ScrubFeel {
            smoothing: ms(self.settings.rubber_smoothing_ms),
            max_speed: self.settings.rubber_max_speed,
            max_lag: self.settings.max_audio_lag(),
            crossfade: ms(self.settings.scrub_crossfade_ms),
        }
    }

    fn flush_rubber(&mut self) {
        let feel = self.scrub_feel();
        let now = self.ports.clock.now();
        let player = &mut self.ports.player;
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let Some(at) = cur.rubber_at else {
            return;
        };
        let frames = cur.timeline().map_or(u64::MAX, |(n, _)| n);
        if let Some((target, velocity)) = cur.hand.next(now, at, frames) {
            player.scrub(target, velocity, feel);
            // Only a grab of a running playback counts as playing: from paused or stopped
            // the scrub is audible, but playback does not restart (ADR-0023, amendment
            // 2026-12-26).
            if cur.transport == Transport::Playing {
                cur.started = true;
            }
        }
    }

    /// Lets go of the waveform: playback spins back up to normal speed from where the hand is.
    /// A grab that did not begin playing only made the scrub audible: letting go ends the
    /// sound and rests the playhead where the hand is, still paused or stopped (ADR-0023,
    /// amendment 2026-12-26).
    fn rubber_release(&mut self) {
        let feel = self.scrub_feel();
        let spin_up = Duration::from_millis(u64::from(self.settings.rubber_spinup_ms));
        let now = self.ports.clock.now();
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        let Some(at) = cur.rubber_at.take() else {
            return;
        };
        cur.rubber_hand = None;
        if cur.transport != Transport::Playing {
            let rest = if cur.transport == Transport::Paused {
                Transport::Paused
            } else {
                Transport::Stopped
            };
            cur.hand.clear();
            cur.position = at;
            cur.transport = rest;
            cur.spun_up_at = None;
            cur.landing = None;
            self.ports.player.stop();
            self.ports.player.seek(at);
            return;
        }
        if let Some((target, velocity)) = cur.hand.settle(at) {
            self.ports.player.scrub(target, velocity, feel);
            cur.transport = Transport::Playing;
            cur.started = true;
        }
        cur.hand.clear();
        cur.position = at;
        cur.spun_up_at = Some(now + spin_up);
        cur.landing = Some((at, now + feel.max_lag));
        self.ports.player.scrub_end(spin_up);
    }

    /// Ends the hold; playback goes on from the playhead (ADR-0025). A click presses and releases
    /// between two ticks, so the pending hold goes out first.
    fn scrub_release(&mut self) {
        self.flush_hold();
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        cur.hold_at = None;
        if cur.holding.take().is_some() {
            self.ports.player.release();
            self.set_transport(Transport::Playing);
        }
    }

    fn flush_hold(&mut self) -> bool {
        let settings = &self.settings;
        let player = &mut self.ports.player;
        let Some(cur) = self.current.as_mut() else {
            return false;
        };
        let Some(at) = cur.pending_hold.take() else {
            return false;
        };
        let Some((frames, rate)) = cur.timeline() else {
            return false;
        };
        let Some((region, crossfade)) = hold::region(settings, &cur.tempo, at, frames, rate) else {
            return false;
        };
        if cur.holding != Some(region) {
            player.hold(region, at.0, crossfade);
            cur.landing = None;
            cur.holding = Some(region);
        }
        cur.transport = Transport::Playing;
        cur.started = true;
        true
    }

    fn flush_seek(&mut self) -> bool {
        let player = &mut self.ports.player;
        let Some(cur) = self.current.as_mut() else {
            return false;
        };
        let Some(to) = cur.pending_seek.take() else {
            return false;
        };
        if cur.transport == Transport::Ended {
            cur.transport = Transport::Paused;
        }
        player.seek(to);
        cur.landing = None;
        cur.position = to;
        true
    }

    fn read_playhead(&mut self) {
        let now = self.ports.clock.now();
        let max_lag = self.settings.max_audio_lag().as_secs_f64();
        let player = &self.ports.player;
        let Some(cur) = self.current.as_mut() else {
            return;
        };
        if !matches!(cur.media, Media::Ready { .. }) || cur.transport == Transport::Ended {
            return;
        }
        if let Some(Frame(at)) = player.position() {
            if let Some((to, until)) = cur.landing {
                let rate = cur.timeline().map_or(0, |(_, rate)| rate);
                if now < until && at.abs_diff(to.0) as f64 > max_lag * f64::from(rate) {
                    return;
                }
                cur.landing = None;
            }
            let end = cur.timeline().map_or(u64::MAX, |(n, _)| n);
            cur.position = Frame(at.min(end));
        }
    }

    fn read_pcm(&mut self) {
        if let Some(cur) = self.current.as_mut() {
            cur.pcm = match cur.media {
                Media::Ready { .. } => self.ports.player.pcm(),
                Media::Loading | Media::Failed => None,
            };
        }
    }

    // ---- shelves ----

    fn open_picker(&mut self) {
        match self.selected_file() {
            Some(file) => {
                self.mode = Mode::Picker(Picker::new(
                    file,
                    &self.shelves,
                    self.shelves_state.last_used.as_ref(),
                ))
            }
            None => self.say(Level::Info, "move the cursor onto a file to shelve it"),
        }
    }

    fn picker(&mut self, action: Action) {
        let Mode::Picker(picker) = &mut self.mode else {
            return;
        };
        match action {
            Action::CursorUp => picker.step(&self.shelves, -1),
            Action::CursorDown => picker.step(&self.shelves, 1),
            Action::Delete => {
                picker.filter.pop();
                picker.reselect(&self.shelves);
            }
            Action::PickerConfirm => {
                let item = picker_items(&self.shelves, &picker.filter)
                    .into_iter()
                    .nth(picker.selected);
                let file = picker.file.clone();
                match item {
                    Some(sb_core::PickerItem::Shelf { name, .. }) => {
                        self.mode = Mode::Browse;
                        if let Some(name) = self.shelves.find_case_insensitive(&name) {
                            let name = name.name().clone();
                            self.add_to(&name, file);
                        }
                    }
                    Some(sb_core::PickerItem::NewShelf { name }) => {
                        self.mode = Mode::Browse;
                        self.create_and_add(&name, file);
                    }
                    None => {}
                }
            }
            Action::PickerQuickPick(n) => {
                let shelf = usize::from(n)
                    .checked_sub(1)
                    .and_then(|i| self.shelves.shelves().get(i))
                    .map(|s| s.name().clone());
                if let Some(name) = shelf {
                    let file = picker.file.clone();
                    self.mode = Mode::Browse;
                    self.add_to(&name, file);
                }
            }
            Action::Cancel => self.mode = Mode::Browse,
            _ => {}
        }
    }

    /// Replaces the search term (ADR-0046): refilters the tree, drops the stale index state and
    /// issues a fresh query when the index can answer.
    fn set_term(&mut self, term: String) {
        if term == self.search.term {
            return;
        }
        self.search.term = term;
        self.clear_index_results();
        self.apply_filter();
        // A term change may bring the parked cursor row back; results never move the cursor.
        self.tree.restore_parked();
        self.sync_library_search();
    }

    /// Leaves the search input for the file list, keeping the term; `clear` empties it first
    /// (Esc, ADR-0046). Focus returns to the tree, or to the first visible pane when the
    /// tree is hidden (ADR-0047).
    fn leave_search(&mut self, clear: bool) {
        if clear {
            self.set_term(String::new());
        }
        self.search.focused = false;
        let target = if self.visible(Pane::Tree) {
            Some(Pane::Tree)
        } else {
            self.first_visible()
        };
        if let Some(target) = target
            && self.focus != target
        {
            self.focus = target;
            self.save_session();
        }
    }

    // ---- command entry (ADR-0048, refined by ADR-0051) ----

    /// Opens the command entry in the status bar with an empty text, leaving the search input
    /// if it holds focus: the two text entries are mutually exclusive. The highlight starts on
    /// the remembered command when it is still offered, else on the first candidate.
    fn open_command(&mut self) {
        self.search.focused = false;
        self.command.text.clear();
        self.command.focused = true;
        self.command.selected = self.initial_selection();
    }

    /// The highlight when the entry opens (ADR-0051 amendment): the remembered command's
    /// position among the candidates, else the first candidate.
    fn initial_selection(&self) -> Option<usize> {
        let names: Vec<&str> = commands::completing(&self.command.text)
            .map(|command| command.name)
            .collect();
        if let Some(name) = self.command.last_selected.as_deref()
            && let Some(index) = names.iter().position(|candidate| *candidate == name)
        {
            return Some(index);
        }
        (!names.is_empty()).then_some(0)
    }

    /// Leaves the command entry without running anything; the remembered command stays.
    fn close_command(&mut self) {
        self.command.focused = false;
        self.command.text.clear();
        self.command.selected = None;
    }

    /// After the text changed, the highlight follows the first matching candidate
    /// (ADR-0051 amendment).
    fn follow_first_match(&mut self) {
        self.command.selected =
            (commands::completing(&self.command.text).next().is_some()).then_some(0);
    }

    /// Runs the entry's text. A highlighted candidate runs directly; otherwise a known command
    /// executes and the entry closes, while an unknown name keeps the entry open and reports
    /// the error, so a typo can be corrected in place. An executed command becomes the
    /// remembered selection (ADR-0051 amendment).
    fn run_command(&mut self) {
        let selected = self.command.selected.and_then(|index| {
            commands::completing(&self.command.text)
                .nth(index)
                .map(|command| command.name)
        });
        let text = selected
            .map(str::to_owned)
            .unwrap_or_else(|| self.command.text.trim().to_owned());
        let Some(command) = commands::find(&text) else {
            self.say(Level::Warn, format!("unknown command: {text}"));
            return;
        };
        self.command.last_selected = Some(command.name.to_owned());
        self.close_command();
        self.execute_command(command);
    }

    /// Moves the highlighted completion candidate by `delta`, wrapping around the candidates
    /// matching the current text (ADR-0048). Without a highlight, the down key selects the
    /// first candidate and the up key the last. The newly highlighted command becomes the
    /// remembered selection (ADR-0051 amendment).
    fn step_command(&mut self, delta: isize) {
        let count = commands::completing(&self.command.text).count();
        if count == 0 {
            return;
        }
        let next = match self.command.selected {
            Some(index) => (index + count).saturating_add_signed(delta) % count,
            None if delta >= 0 => 0,
            None => count - 1,
        };
        self.command.selected = Some(next);
        if let Some(command) = commands::completing(&self.command.text).nth(next) {
            self.command.last_selected = Some(command.name.to_owned());
        }
    }

    /// Tab completion (ADR-0048, guarded by ADR-0051): extends the text to the longest common
    /// prefix of the matching command names, but only when that prefix still starts with the
    /// typed text — with substring matching (ADR-0051) the candidates may share no prefix with
    /// it, and replacing the text with an unrelated prefix would lose what the user typed. An
    /// ambiguous prefix that is already that common prefix stays as it is; the completion list
    /// shows the candidates.
    fn complete_command(&mut self) {
        let names: Vec<&str> = commands::completing(&self.command.text)
            .map(|command| command.name)
            .collect();
        let Some(prefix) = longest_common_prefix(&names) else {
            return;
        };
        if prefix.len() > self.command.text.len() && prefix.starts_with(&self.command.text) {
            self.command.text = prefix;
            self.follow_first_match();
        }
    }

    fn execute_command(&mut self, command: &commands::Command) {
        match &command.effect {
            commands::Effect::Sort(sort) => {
                self.tree.set_sort(*sort);
                self.save_session();
                self.say(Level::Info, command.description);
            }
            commands::Effect::Action(action) => self.apply(action.clone()),
            commands::Effect::Play => {
                if self.transport() != Some(Transport::Playing) {
                    self.toggle_play();
                }
            }
            commands::Effect::Pause => {
                if self.transport() == Some(Transport::Playing) {
                    self.toggle_play();
                }
            }
        }
    }

    /// Re-applies the term and the current index hits to the tree filter: hits and their
    /// ancestors stay visible so directories containing matches can show their badge.
    fn apply_filter(&mut self) {
        let keep: HashSet<PathBuf> = self
            .search
            .results
            .as_ref()
            .map(|results| results.hits.iter().map(|hit| hit.path.clone()).collect())
            .unwrap_or_default();
        let term = (!self.search.term.is_empty()).then_some(self.search.term.as_str());
        self.tree.set_filter(term, keep);
    }

    fn clear_index_results(&mut self) {
        self.tree.cancel_reveal();
        self.search.query = None;
        self.search.results = None;
    }

    fn complete_generation(&self) -> Option<u64> {
        self.index_status
            .as_ref()
            .filter(|status| {
                status.root.as_path() == self.tree.root()
                    && status.coverage == ScanCoverage::Complete
            })
            .map(|status| status.generation)
    }

    /// Issues an index query for the current term when the current generation is Complete and no
    /// query or answer covers it yet (ADR-0029 source selection). Without a Complete index the
    /// loaded-row filter alone applies; a rejected query warns once per run.
    fn sync_library_search(&mut self) {
        if self.search.term.is_empty() {
            return;
        }
        let Some(generation) = self.complete_generation() else {
            self.clear_index_results();
            self.apply_filter();
            return;
        };
        let covered = self
            .search
            .query
            .is_some_and(|query| query.generation == generation)
            || self
                .search
                .results
                .as_ref()
                .is_some_and(|results| results.generation == generation);
        if covered {
            return;
        }

        let id = self.next_query_id;
        self.next_query_id = self.next_query_id.wrapping_add(1);
        let identity = QueryIdentity { id, generation };
        let query = IndexSearchQuery {
            root: self.tree.root().to_path_buf(),
            generation,
            query_id: id,
            term: self.search.term.clone(),
            limit: LIBRARY_SEARCH_LIMIT,
        };
        self.search.query = Some(identity);
        self.search.results = None;
        self.tree.cancel_reveal();
        if self.ports.library.search(query) {
            return;
        }

        self.search.query = None;
        if !self.search_unavailable_warned {
            self.search_unavailable_warned = true;
            self.say(
                Level::Warn,
                "index search is unavailable; filtering loaded rows",
            );
        }
    }

    /// `n`/`N` (ADR-0046): with a Complete index, cycles the bounded hits, revealing each on
    /// demand; without one, jumps between the loaded rows matching the term (ADR-0029).
    fn step_search(&mut self, forward: bool) {
        if self.search.term.is_empty() {
            return self.say(Level::Info, "no search term; press / to search");
        }
        if self.complete_generation().is_none() {
            return self.jump_visible(1, forward);
        }
        if self.search.query.is_some() {
            return self.say(Level::Info, "searching the library…");
        }
        let Some(results) = self.search.results.clone() else {
            self.sync_library_search();
            return if self.search.query.is_some() {
                self.say(Level::Info, "searching the library…")
            } else {
                self.jump_visible(1, forward)
            };
        };
        if results.hits.is_empty() {
            let term = self.search.term.clone();
            return self.say(Level::Info, format!("no match for \"{term}\""));
        }
        // Navigate from the row the user actually sees, not a cached hit index. A cancelled
        // reveal, manual cursor movement, or a removed hit therefore cannot skip or revisit hits.
        let current = self.tree.selected().and_then(|row| {
            results
                .hits
                .iter()
                .position(|hit| hit.path == row.entry.path)
        });
        let next = match current {
            Some(current) if forward => (current + 1) % results.hits.len(),
            Some(current) => (current + results.hits.len() - 1) % results.hits.len(),
            None if forward => 0,
            None => results.hits.len() - 1,
        };
        self.reveal_hit(results.hits[next].clone());
    }

    /// Moves the tree cursor to the nearest visible row matching the active term, at least
    /// `skip` rows away in the given direction, wrapping. `skip` 0 accepts the cursor's own row.
    fn jump_visible(&mut self, skip: usize, forward: bool) {
        if self.search.term.is_empty() {
            return self.say(Level::Info, "no search term; press / to search");
        }
        let term = self.search.term.clone();
        let rows = self.tree.rows();
        let count = rows.len();
        let cursor = self.tree.cursor().unwrap_or(0);
        let hit = (skip..skip + count)
            .map(|k| {
                if forward {
                    (cursor + k) % count
                } else {
                    (cursor + count * 2 - k) % count
                }
            })
            .find(|&i| find(&rows[i].entry.name, &term).is_some());
        match hit {
            Some(index) => self.focus_row(Pane::Tree, index),
            None => self.say(Level::Info, format!("no match for \"{term}\"")),
        }
    }

    fn reveal_hit(&mut self, hit: IndexSearchHit) {
        match self.tree.reveal(&hit.path) {
            RevealStart::Landed(index) => self.land_reveal(index),
            RevealStart::Waiting(dirs) => {
                for dir in dirs {
                    self.ports.library.list(&dir);
                }
                self.save_session();
                self.say(Level::Info, format!("revealing {}…", hit.name));
            }
            RevealStart::Vanished(path) => {
                self.remove_vanished_hit(&path);
                self.save_session();
                self.say(Level::Warn, format!("library hit vanished: {}", hit.name));
            }
            RevealStart::Rejected(path) => {
                self.say(
                    Level::Warn,
                    format!("library hit is outside the root: {}", path.display()),
                );
            }
        }
    }

    fn settle_reveal(&mut self, dir: &Path) {
        match self.tree.settle_reveal(dir) {
            Some(RevealSettle::Landed(index)) => self.land_reveal(index),
            Some(RevealSettle::Vanished(path)) => {
                self.remove_vanished_hit(&path);
                self.say(
                    Level::Warn,
                    format!("library hit vanished: {}", display_name(&path)),
                );
            }
            None => {}
        }
    }

    fn land_reveal(&mut self, index: usize) {
        self.focus_row(Pane::Tree, index);
        self.library_hit_summary();
    }

    fn library_hit_summary(&mut self) {
        let Some((count, truncated)) = self
            .search
            .results
            .as_ref()
            .map(|results| (results.hits.len(), results.truncated))
        else {
            return;
        };
        let term = self.search.term.clone();
        if count == 0 {
            return self.say(Level::Info, format!("no match for \"{term}\""));
        }
        let suffix = if truncated { "+" } else { "" };
        let noun = if count == 1 { "match" } else { "matches" };
        self.say(
            Level::Info,
            format!("{count}{suffix} library {noun} for \"{term}\""),
        );
    }

    fn remove_vanished_hit(&mut self, path: &Path) {
        let Some(results) = &mut self.search.results else {
            return;
        };
        let Some(index) = results.hits.iter().position(|hit| hit.path == path) else {
            return;
        };
        results.hits.remove(index);
    }

    fn search_results(&mut self, mut results: IndexSearchResults) {
        let Some(generation) = self.complete_generation() else {
            return;
        };
        if results.root.as_path() != self.tree.root() || results.generation != generation {
            return;
        }
        let identity = QueryIdentity {
            id: results.query_id,
            generation: results.generation,
        };
        if self.search.query != Some(identity) {
            return;
        }
        let overflow = results.hits.len() > LIBRARY_SEARCH_LIMIT.get();
        results.hits.truncate(LIBRARY_SEARCH_LIMIT.get());
        results.truncated |= overflow;
        self.search.query = None;
        self.search.results = Some(results);
        // Hits and their ancestors stay visible under the filter; nothing reveals itself —
        // `n`/`N` reveal on demand (ADR-0046).
        self.apply_filter();
        self.library_hit_summary();
    }

    fn confirm(&mut self, action: Action) {
        match action {
            Action::ConfirmYes => {
                if let Mode::Confirm(name) = std::mem::replace(&mut self.mode, Mode::Browse) {
                    let before = self.shelf_pane.selected(&self.shelves);
                    match self.shelves.delete(&name) {
                        Ok(_) => {
                            let was_last_used =
                                self.shelves_state.last_used.as_ref() == Some(&name);
                            self.shelves_changed(before, format!("deleted shelf \"{name}\""));
                            if was_last_used {
                                self.shelves_state.last_used = None;
                                self.save_shelves_state();
                            }
                        }
                        Err(e) => self.say(Level::Error, e.to_string()),
                    }
                }
            }
            Action::ConfirmNo | Action::Cancel => self.mode = Mode::Browse,
            _ => {}
        }
    }

    fn add_to(&mut self, name: &ShelfName, file: PathBuf) {
        let before = self.shelf_pane.selected(&self.shelves);
        let shown = display_name(&file);
        match self.shelves.add(name, ShelfItem::whole_file(file)) {
            Ok(AddOutcome::Added) => {
                self.shelves_state.last_used = Some(name.clone());
                self.shelves_changed(before, format!("added {shown} to \"{name}\""));
                self.save_shelves_state();
            }
            Ok(AddOutcome::AlreadyPresent) => {
                self.say(Level::Info, format!("{shown} is already on \"{name}\""))
            }
            Err(e) => self.say(Level::Error, e.to_string()),
        }
    }

    fn create_and_add(&mut self, text: &str, file: PathBuf) {
        let before = self.shelf_pane.selected(&self.shelves);
        let shown = display_name(&file);
        let created = ShelfName::new(text).and_then(|name| {
            self.shelves.create(name.clone())?;
            self.shelves.add(&name, ShelfItem::whole_file(file))?;
            Ok(name)
        });
        match created {
            Ok(name) => {
                self.shelves_state.last_used = Some(name.clone());
                self.shelves_changed(before, format!("created \"{name}\" and added {shown}"));
                self.save_shelves_state();
            }
            Err(e) => self.say(Level::Error, e.to_string()),
        }
    }

    fn delete_in_shelves(&mut self) {
        if self.focus != Pane::Shelves {
            return;
        }
        match self.shelf_pane.selected(&self.shelves) {
            Some(ShelfRowId::Shelf(name)) => self.mode = Mode::Confirm(name),
            Some(ShelfRowId::Member(name, item)) => {
                if let Ok(true) = self.shelves.remove(&name, &item) {
                    let text = format!("removed {} from \"{name}\"", display_name(&item.path));
                    self.shelves_changed(Some(ShelfRowId::Member(name, item)), text);
                }
            }
            None => {}
        }
    }

    /// After every shelf mutation: keep the shelves cursor on its row, report, save.
    fn shelves_changed(&mut self, before: Option<ShelfRowId>, message: String) {
        self.shelf_pane.retarget(&self.shelves, before);
        self.save_session();
        self.say(Level::Info, message);
        if !self.shelves_writable {
            return self.say(
                Level::Warn,
                "shelf changes are not saved: the shelves file could not be read at startup",
            );
        }
        if let Err(e) = self.ports.shelf_store.save(&self.shelves) {
            self.say(Level::Error, format!("could not save shelves: {e}"));
        }
    }

    fn export_selected_shelf(&mut self) {
        if self.focus != Pane::Shelves {
            return;
        }
        let Some(shelf) = self
            .shelf_pane
            .selected(&self.shelves)
            .and_then(|row| self.shelves.get(row.shelf()))
        else {
            return;
        };
        let name = shelf.name().clone();
        if shelf.items().is_empty() {
            return self.say(
                Level::Info,
                format!("\"{name}\" is empty, nothing to export"),
            );
        }
        let target_dir = self.export_root.join(name.dir_name());
        let text = format!("exporting \"{name}\" to {}", target_dir.display());
        self.ports.exporter.export(ExportJob {
            shelf: name,
            items: shelf.items().to_vec(),
            target_dir,
        });
        self.say(Level::Info, text);
    }

    // ---- settings and status ----

    /// The root's current session slice.
    fn session_slice(&self) -> Session {
        Session {
            focus: self.focus,
            tree: self.tree.session(),
            shelves: self.shelf_pane.session(&self.shelves),
        }
    }

    /// Hands the root's session slice to the state store after a session-relevant change
    /// (cursor move, expand/collapse, focus change); the adapter debounces the disk write.
    fn save_session(&mut self) {
        if !self.session_writable {
            return;
        }
        let key = StateKey::RootSession(self.tree.root().to_path_buf());
        if let Err(e) = self
            .ports
            .state_store
            .save_slice(&key, &self.session_slice())
        {
            self.say(Level::Error, format!("could not save the session: {e}"));
        }
    }

    /// Hands the global shelves slice (the last-used shelf) to the state store.
    fn save_shelves_state(&mut self) {
        if !self.shelves_state_writable {
            return;
        }
        if let Err(e) = self
            .ports
            .state_store
            .save_slice(&StateKey::Shelves, &self.shelves_state)
        {
            self.say(
                Level::Error,
                format!("could not save the shelves state: {e}"),
            );
        }
    }

    /// Hands the global views slice (which toggleable views are shown, ADR-0047) to the
    /// state store; the adapter debounces the disk write.
    fn save_views(&mut self) {
        if !self.views_writable {
            return;
        }
        if let Err(e) = self
            .ports
            .state_store
            .save_slice(&StateKey::Views, &self.views)
        {
            self.say(Level::Error, format!("could not save the views state: {e}"));
        }
    }

    fn save_settings(&mut self) {
        if !self.settings_writable {
            return;
        }
        if let Err(e) = self.ports.settings_store.save(&self.settings) {
            self.say(Level::Error, format!("could not save settings: {e}"));
        }
    }

    fn say(&mut self, level: Level, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            level,
        });
    }

    // ---- events ----

    fn fire_audition(&mut self) {
        let now = self.ports.clock.now();
        if self.audition.as_ref().is_some_and(|a| a.due <= now)
            && let Some(audition) = self.audition.take()
        {
            // With play on select off, a file the user has played stays loaded; Enter switches.
            let held = self.current.as_ref().is_some_and(|c| {
                c.started
                    && c.media != Media::Failed
                    && matches!(c.transport, Transport::Playing | Transport::Paused)
            });
            if self.settings.autoplay || !held {
                self.start(audition.path, audition.origin, self.settings.autoplay);
            }
        }
    }

    fn handle(&mut self, event: AdapterEvent) {
        match event {
            AdapterEvent::DirListed { dir, result } => {
                if let Err(message) = self.tree.listed(&dir, result) {
                    self.say(
                        Level::Error,
                        format!("cannot open {}: {message}", dir.display()),
                    );
                }
                if self.tree.settle_restore() {
                    self.restored(Pane::Tree);
                }
                self.settle_reveal(&dir);
            }
            AdapterEvent::IndexSearched { results } => self.search_results(results),
            AdapterEvent::Loaded {
                path,
                frames,
                sample_rate,
            } => {
                let looping = self.settings.looping;
                let points = self.loop_points.get(&path).copied();
                // Snap stored loop points to the beat grid while following (ADR-0053).
                let points = points.map(|region| self.sync_snap_loop(region));
                if let Some(cur) = current_for(&mut self.current, &path) {
                    cur.media = Media::Ready {
                        frames,
                        rate: sample_rate,
                    };
                    // Player::load clears the loop region.
                    if looping && let Some(region) = points.or(cur.whole()) {
                        self.ports.player.set_loop(Some(region));
                    }
                    // ADR-0054: the sample rate is known now; land the fit.
                    self.sync_recompute_fit();
                }
            }
            AdapterEvent::PlaybackEnded { path } => {
                let Some(cur) = current_for(&mut self.current, &path) else {
                    return;
                };
                cur.transport = Transport::Ended;
                cur.pending_seek = None;
                if let Some((frames, _)) = cur.timeline() {
                    cur.position = Frame(frames);
                }
                if self.settings.play_next && !self.settings.looping {
                    self.play_next_after(&path);
                }
            }
            AdapterEvent::PlayerError { path, message } => {
                if let Some(cur) = current_for(&mut self.current, &path) {
                    cur.media = Media::Failed;
                    cur.transport = Transport::Stopped;
                    cur.pending_seek = None;
                    let text = format!("cannot play {}: {message}", display_name(&path));
                    self.say(Level::Error, text);
                }
            }
            AdapterEvent::FacetReady {
                path,
                value,
                provenance,
                priority,
            } => {
                // Every file's tempo is recorded, not only the current file's, so tree rows can
                // show it; `NowPlaying.tempo` keeps following the current file alone.
                if let FacetValue::Tempo(tempo) = &value {
                    record_tempo(
                        self.tempos.entry(path.clone()).or_default(),
                        tempo.clone(),
                        provenance.confidence,
                    );
                    if priority == Priority::Background
                        && let Some(parent) = path.parent()
                    {
                        self.folder_tempos
                            .entry(parent.to_path_buf())
                            .or_default()
                            .record(&path, tempo.clone(), provenance.confidence);
                    }
                }
                if let Some(cur) = current_for(&mut self.current, &path) {
                    let is_tempo = matches!(value, FacetValue::Tempo(_));
                    match value {
                        FacetValue::Peaks(peaks) => cur.peaks = Some(peaks),
                        FacetValue::Properties(props) => cur.properties = Some(props),
                        FacetValue::Tempo(tempo) => {
                            record_tempo(&mut cur.tempo, tempo, provenance.confidence)
                        }
                    }
                    // ADR-0054: re-fit when the current track's tempo map changes.
                    if is_tempo {
                        self.sync_recompute_fit();
                    }
                }
            }
            AdapterEvent::FacetFailed {
                path,
                kind,
                message,
            } => {
                if current_for(&mut self.current, &path).is_some() {
                    let what = match kind {
                        FacetKind::Peaks => "waveform",
                        FacetKind::Properties => "properties",
                        // One-shots and names without a BPM have no tempo; that is not a fault.
                        FacetKind::Tempo => {
                            log::debug!("no tempo for {}: {message}", path.display());
                            return;
                        }
                    };
                    let text = format!("no {what} for {}: {message}", display_name(&path));
                    self.say(Level::Warn, text);
                }
            }
            AdapterEvent::ExportProgress { shelf, done, total } => self.say(
                Level::Info,
                format!("exporting \"{shelf}\": {done}/{total}"),
            ),
            AdapterEvent::ExportDone { shelf, report } => {
                let level = if report.failed.is_empty() {
                    Level::Info
                } else {
                    Level::Warn
                };
                self.say(level, export_summary(&shelf, &report));
            }
            AdapterEvent::IndexStatusChanged { status } => {
                if status.root.as_path() != self.tree.root()
                    || self
                        .index_status
                        .as_ref()
                        .is_some_and(|current| status.generation < current.generation)
                {
                    return;
                }
                if self
                    .index_status
                    .as_ref()
                    .is_some_and(|current| status.generation > current.generation)
                {
                    // A newer generation rebuilds the index. The adapter's cancellation barrier
                    // orders older Background events ahead of this status or suppresses them, so
                    // they cannot repopulate state after this clear.
                    self.tempos.clear();
                    self.folder_tempos.clear();
                }
                self.index_status = Some(status);
                self.sync_library_search();
            }
            AdapterEvent::QuitRequested => self.apply(Action::Quit),
            // Output-selector events (ADR-0052): the list answers a refresh; a selected
            // target absent from a fresh list is gone, so the selection returns to the
            // default routing with a notice.
            AdapterEvent::OutputsListed { targets } => {
                if let Some(current) = self.output.current.clone()
                    && !targets.iter().any(|t| t.id == current)
                {
                    self.output.current = None;
                    self.output.current_label = "Default".to_owned();
                    self.output.notice =
                        Some("the selected output is gone; back on the default output".to_owned());
                    self.ports.outputs.select(None);
                }
                self.output.targets = targets;
                // Re-anchor the keyboard highlight on the fresh list (ADR-0052): the
                // current target's row when one is selected, else the highlight clamped
                // into the new bounds.
                if self.output.popup {
                    self.output.selected = match self.output.current_row() {
                        Some(row) if self.output.current.is_some() => Some(row),
                        _ => self
                            .output
                            .selected
                            .map(|i| i.min(self.output.targets.len())),
                    };
                }
            }
            AdapterEvent::OutputError { message } => {
                self.output.notice = Some(message);
            }
            // Sync events (ADR-0053): heartbeats update the peer table; a lost peer that
            // was followed keeps the follow relation and shows the lost state.
            AdapterEvent::SyncPeerUpdated { peer } => {
                if peer.id != self.sync.own_id {
                    self.sync.peers.insert(peer.id.clone(), peer);
                    // A follow established before the chain was known can close a cycle
                    // once heartbeats arrive (ADR-0053): break it with a notice.
                    if let Some(follow) = self.sync.follow.clone()
                        && sync::closes_cycle(&self.sync.peers, &self.sync.own_id, &follow)
                    {
                        let name = self.peer_name(&follow);
                        self.sync.notice = Some(format!("cycle refused: {name} follows you"));
                        self.unfollow_sync();
                    }
                }
            }
            AdapterEvent::SyncPeerLost { id } => {
                self.sync.peers.remove(&id);
                if self.sync.follow.as_deref() == Some(id.as_str()) {
                    let name = self.peer_name(&id);
                    self.sync.mode = PhaseState::Lost;
                    self.sync.notice = Some(format!("{name} is gone; still following"));
                }
            }
            AdapterEvent::SyncError { message } => {
                self.sync.notice = Some(message);
            }
            // Live-input events are consumed only while the tempo pane shows the Ext source
            // (ADR-0044); the port's stop note lets in-flight events arrive after a switch
            // or a hide.
            AdapterEvent::LiveInputError { message } => {
                if self.views.tempo && self.tempo.source == TempoSource::Ext {
                    self.tempo.notice = Some(message);
                }
            }
            AdapterEvent::LiveInputLevel { min, max } => {
                if self.views.tempo && self.tempo.source == TempoSource::Ext {
                    if self.tempo.wave.len() >= LIVE_WAVE_CAP {
                        self.tempo.wave.pop_front();
                    }
                    self.tempo.wave.push_back(LivePeak { min, max });
                }
            }
            AdapterEvent::LiveInputTempo { bpm, confidence } => {
                let now = self.ports.clock.now();
                let mut track = None;
                if self.views.tempo && self.tempo.source == TempoSource::Ext {
                    self.tempo.reading = Some((bpm, confidence));
                    push_display_ring(
                        &mut self.tempo.history,
                        (now, bpm, confidence),
                        |point| point.0,
                        now,
                    );
                    // With the auto-apply flag on, the rate follows each confident reading;
                    // dropouts and low-confidence readings hold the last rate (ADR-0044
                    // decision 6, keyed on the flag since the ADR-0047 amendment).
                    if self.tempo.auto_apply && confidence >= hold::MIN_CONFIDENCE {
                        track = Some(bpm);
                    }
                }
                if let Some(bpm) = track
                    && let Some(cur) = self.current.as_ref()
                    && let Some(track_bpm) = hold::bpm_at(&cur.tempo, cur.position.0)
                {
                    // Ratio-aware matching, as the Tap source and the sync follower
                    // (ADR-0053/0043/0044 amendments 2027-01-02).
                    let rate = tap_tempo::matching_rate(bpm, track_bpm);
                    self.set_rate(rate);
                }
            }
        }
    }

    // ---- view ----

    fn folder_tempo(&self, path: &Path) -> Option<FolderTempo> {
        if self.tree.is_known_empty(path) || !self.index_supported {
            return None;
        }
        if self
            .index_status
            .as_ref()
            .is_some_and(|status| status.coverage == ScanCoverage::Degraded)
        {
            return None;
        }
        let summary = self
            .folder_tempos
            .get(path)
            .and_then(FolderAggregate::summary);
        if summary.is_some() {
            return summary;
        }
        match self.index_status.as_ref() {
            None => Some(FolderTempo::Indexing),
            Some(status) => match status.coverage {
                ScanCoverage::Building => Some(FolderTempo::Indexing),
                ScanCoverage::Complete if status.tempo_running => Some(FolderTempo::Indexing),
                ScanCoverage::Complete | ScanCoverage::Degraded => None,
            },
        }
    }

    /// Index hits within `dir` while a term is active (ADR-0046), for the row's match badge.
    fn search_hits(&self, dir: &Path) -> Option<usize> {
        if self.search.term.is_empty() {
            return None;
        }
        let results = self.search.results.as_ref()?;
        let count = results
            .hits
            .iter()
            .filter(|hit| hit.path.starts_with(dir))
            .count();
        (count > 0).then_some(count)
    }

    fn derive_view(&self) -> ViewModel {
        let mut badges: HashMap<&Path, Vec<String>> = HashMap::new();
        for shelf in self.shelves.shelves() {
            for item in shelf.items() {
                let names = badges.entry(item.path.as_path()).or_default();
                if names.last().map(String::as_str) != Some(shelf.name().as_str()) {
                    names.push(shelf.name().to_string());
                }
            }
        }
        let term = (!self.search.term.is_empty()).then_some(self.search.term.as_str());
        let tree = ListView {
            rows: self
                .tree
                .rows()
                .iter()
                .map(|row| {
                    let path = row.entry.path.as_path();
                    let dir = row.entry.kind == EntryKind::Dir;
                    TreeRow {
                        depth: row.depth,
                        name: row.entry.name.clone(),
                        kind: row.entry.kind,
                        expanded: dir && self.tree.is_expanded(path),
                        loading: dir && self.tree.is_loading(path),
                        search_hits: if dir { self.search_hits(path) } else { None },
                        shelves: badges.get(path).cloned().unwrap_or_default(),
                        matched: term.and_then(|t| find(&row.entry.name, t)),
                        tempo: self
                            .tempos
                            .get(path)
                            .and_then(|readings| row_tempo(readings)),
                        folder_tempo: if dir { self.folder_tempo(path) } else { None },
                    }
                })
                .collect(),
            cursor: self.tree.cursor(),
        };
        let last_used = self.shelves_state.last_used.as_ref();
        let shelves = ListView {
            rows: self
                .shelf_pane
                .rows(&self.shelves)
                .into_iter()
                .map(|row| match row {
                    ShelfRowId::Shelf(name) => ShelfRow::Shelf {
                        count: self.shelves.get(&name).map_or(0, |s| s.items().len()),
                        expanded: self.shelf_pane.is_expanded(&name),
                        last_used: last_used == Some(&name),
                        name: name.to_string(),
                    },
                    ShelfRowId::Member(_, item) => ShelfRow::Member {
                        name: display_name(&item.path),
                        missing: self.missing.contains(&item.path),
                    },
                })
                .collect(),
            cursor: self.shelf_pane.cursor(&self.shelves),
        };
        let modal = match &self.mode {
            Mode::Picker(p) => Some(Modal::ShelfPicker {
                filter: p.filter.clone(),
                items: picker_items(&self.shelves, &p.filter),
                selected: p.selected,
            }),
            Mode::Confirm(name) => {
                let count = self.shelves.get(name).map_or(0, |s| s.items().len());
                Some(Modal::Confirm {
                    text: format!("Delete shelf \"{name}\" with {count} files?"),
                    yes: self.keymap.keys(Context::Confirm, &[Action::ConfirmYes]),
                    no: self
                        .keymap
                        .keys(Context::Confirm, &[Action::ConfirmNo, Action::Cancel]),
                })
            }
            Mode::Browse | Mode::Help => None,
        };
        // The tempo pane (ADR-0043, ADR-0044; a pane inside the player region since
        // ADR-0047, formerly the tap-tempo modal): `Some` exactly while the tempo view is
        // visible, destructured from the pane's state machine.
        let tempo = self.views.tempo.then(|| {
            let source = self.tempo.source;
            let context = match source {
                TempoSource::Tap => Context::TempoTap,
                TempoSource::Ext => Context::TempoExt,
            };
            let tapped_bpm = tap_tempo::estimate_bpm(&self.tempo.taps);
            let track_bpm = self
                .current
                .as_ref()
                .and_then(|cur| hold::bpm_at(&cur.tempo, cur.position.0));
            let now = self.ports.clock.now();
            // The Ext source shows the input's reading and history even before the first
            // reading arrives, flag on or off; Tap shows none of it (ADR-0044).
            let live = (source == TempoSource::Ext).then(|| LiveTempo {
                bpm: self.tempo.reading.map(|(bpm, _)| bpm),
                confidence: self.tempo.reading.map(|(_, confidence)| confidence),
                wave: self.tempo.wave.iter().copied().collect::<Vec<_>>().into(),
                history: self
                    .tempo
                    .history
                    .iter()
                    .filter(|(at, ..)| now.saturating_duration_since(*at) <= LIVE_HISTORY_WINDOW)
                    .map(|(at, bpm, _)| LiveTempoPoint {
                        age: now.saturating_duration_since(*at).as_secs_f32(),
                        bpm: *bpm,
                    })
                    .collect::<Vec<_>>()
                    .into(),
            });
            // With the flag off, the rate the apply key would apply; with it on, the rate
            // the tracking currently holds (ADR-0044 decision 6, ADR-0047 amendment).
            // The estimate itself is the shared helper's; tapped_bpm and track_bpm above
            // stay precomputed for the display fields.
            let rate = if self.tempo.auto_apply {
                self.current.as_ref().map(|cur| cur.rate)
            } else {
                self.estimated_rate()
            };
            // The tap graphs (ADR-0047 amendment): trigger ages for the upper capture graph
            // and (age, BPM) estimate points for the lower plot, on the same age time base
            // as the Ext plot and oldest first — filled exactly when the source is Tap,
            // empty in Ext (mirroring live's some-iff-Ext contract).
            let (tap_marks, tap_estimates) = if source == TempoSource::Tap {
                (
                    self.tempo
                        .tap_marks
                        .iter()
                        .filter(|at| now.saturating_duration_since(**at) <= LIVE_HISTORY_WINDOW)
                        .map(|at| now.saturating_duration_since(*at).as_secs_f32())
                        .collect(),
                    self.tempo
                        .tap_estimates
                        .iter()
                        .filter(|(at, _)| now.saturating_duration_since(*at) <= LIVE_HISTORY_WINDOW)
                        .map(|(at, bpm)| (now.saturating_duration_since(*at).as_secs_f32(), *bpm))
                        .collect(),
                )
            } else {
                (Vec::new(), Vec::new())
            };
            TempoPane {
                source,
                auto_apply: self.tempo.auto_apply,
                taps: self.tempo.taps.len(),
                tapped_bpm,
                live,
                tap_marks,
                tap_estimates,
                track_bpm,
                rate,
                notice: self.tempo.notice.clone(),
                tap: self.keymap.keys(
                    context,
                    &[
                        Action::TapTempo,
                        Action::SelectTempoSource(TempoSource::Tap),
                    ],
                ),
                mode: self.keymap.keys(context, &[Action::ToggleTempoSource]),
                flag: self
                    .keymap
                    .keys(Context::TempoGlobal, &[Action::ToggleAutoApply]),
                // The apply key resolves globally while the pane is visible (ADR-0047
                // amendment), so its label comes from that context: "Ctrl+Enter".
                apply: self
                    .keymap
                    .keys(Context::TempoGlobal, &[Action::ApplyTapTempo]),
                cancel: self.keymap.keys(context, &[Action::Cancel]),
            }
        });
        let help = matches!(self.mode, Mode::Help).then(|| {
            let pane = match self.focus {
                Pane::Tree => Context::Tree,
                Pane::Shelves => Context::Shelves,
                Pane::Tempo => match self.tempo.source {
                    TempoSource::Tap => Context::TempoTap,
                    TempoSource::Ext => Context::TempoExt,
                },
            };
            let mut contexts = vec![pane];
            if self.views.tempo {
                // The global-while-visible tempo keys belong in the overlay too
                // (ADR-0047 amendment). The visible-unfocused tap context only joins
                // when the pane is not focused, so "tap the beat" never appears twice.
                contexts.push(Context::TempoGlobal);
                if self.focus != Pane::Tempo {
                    contexts.push(Context::TempoTapGlobal);
                }
            }
            contexts.push(Context::Global);
            self.keymap.help(&contexts)
        });
        // Shortcut rows for the search input's tooltip (ADR-0046), labelled from the keymap so
        // they cannot drift from the bindings.
        let search_hints = [
            (
                self.keymap.keys(Context::Global, &[Action::FocusSearch]),
                "focus the search input",
            ),
            (
                self.keymap.keys(Context::Search, &[Action::SearchDone]),
                "go to the file list (keeps term)",
            ),
            (
                self.keymap.keys(Context::Search, &[Action::Cancel]),
                "clear the term, go to the list",
            ),
            (
                self.keymap.keys(Context::Global, &[Action::ClearSearch]),
                "clear the term from anywhere",
            ),
            (
                self.keymap
                    .keys(Context::Tree, &[Action::SearchNext, Action::SearchPrev]),
                "next / previous match",
            ),
        ]
        .into_iter()
        .filter(|(keys, _)| !keys.is_empty())
        .map(|(keys, description)| (keys, description.to_owned()))
        .collect();
        // A pending audition fires only from `tick`, and the frontend ticks only while animating.
        // So does a queue that a bounded drain has not caught up with yet.
        let animating = self.events_pending
            || self.audition.is_some()
            || self.current.as_ref().is_some_and(|c| {
                c.pending_seek.is_some()
                    || c.pending_hold.is_some()
                    || c.rubber_at.is_some()
                    || (c.transport == Transport::Playing && c.media != Media::Failed)
            });
        let command_hints: Vec<(String, String)> = if self.command.focused {
            commands::completing(&self.command.text)
                .map(|command| (command.name.to_owned(), command.description.to_owned()))
                .collect()
        } else {
            Vec::new()
        };
        let command_selected = self
            .command
            .selected
            .filter(|index| *index < command_hints.len());
        ViewModel {
            root: self.tree.root().to_path_buf(),
            focus: self.focus,
            search: SearchBox {
                term: self.search.term.clone(),
                focused: self.search.focused,
            },
            search_hints,
            command: CommandBox {
                text: self.command.text.clone(),
                focused: self.command.focused,
            },
            command_hints,
            command_selected,
            tree,
            tree_visible: self.views.tree,
            shelves,
            shelves_visible: self.views.shelves,
            now_playing: self.current.as_ref().map(|cur| NowPlaying {
                loop_region: self
                    .loop_points
                    .get(&cur.path)
                    .copied()
                    .filter(|_| self.settings.looping),
                ..now_playing(
                    cur,
                    self.sync
                        .fit_cache
                        .get(&cur.path)
                        .cloned()
                        .and_then(|(_, fit)| fit),
                )
            }),
            modal,
            tempo,
            help,
            status: self.status.clone(),
            index_status: self.index_status.clone(),
            autoplay: self.settings.autoplay,
            looping: self.settings.looping,
            play_next: self.settings.play_next,
            grid_mode: self.settings.grid_mode,
            offbeat: self.settings.offbeat,
            hold: hold::width(
                &self.settings,
                self.current.as_ref().map_or(&[], |c| &c.tempo),
                self.current.as_ref().map_or(0, |c| c.position.0),
            ),
            output: OutputPane {
                current: self.output.current_label.clone(),
                targets: {
                    let mut rows =
                        vec![OutputTargetRow::default_row(self.output.current.is_none())];
                    rows.extend(
                        self.output
                            .targets
                            .iter()
                            .map(|t| OutputTargetRow::of(t, self.output.current.as_deref())),
                    );
                    rows
                },
                popup: self.output.popup,
                selected: self.output.selected,
                notice: self.output.notice.clone(),
            },
            sync: self.derive_sync_pane(),
            animating,
        }
    }

    fn refresh(&mut self) -> bool {
        let view = self.derive_view();
        let changed = view != self.view;
        self.view = view;
        changed
    }
}

impl AppHandle for App {
    fn dispatch(&mut self, input: Input) {
        match input {
            Input::Key(key) => {
                if let Some(action) = self.keymap.resolve(&self.contexts(), key) {
                    self.apply(action);
                }
            }
            Input::Text(text) => {
                if let Mode::Picker(picker) = &mut self.mode {
                    picker.filter.push_str(&text);
                    picker.reselect(&self.shelves);
                } else if self.search.focused {
                    let term = format!("{}{text}", self.search.term);
                    self.set_term(term);
                } else if self.command.focused {
                    self.command.text.push_str(&text);
                    self.follow_first_match();
                }
            }
            Input::Action(action) => self.apply(action),
        }
        self.refresh();
    }

    fn tick(&mut self) -> bool {
        self.fire_audition();
        let events: Vec<AdapterEvent> = self.queue.drain().take(MAX_EVENTS_PER_TICK).collect();
        for event in events {
            self.handle(event);
        }
        self.events_pending = !self.queue.is_empty();
        self.flush_hold();
        self.flush_rubber();
        let now = self.ports.clock.now();
        if let Some(cur) = self.current.as_mut()
            && cur.spun_up_at.is_some_and(|t| now >= t)
        {
            cur.spun_up_at = None;
        }
        // A real player may still report the old position right after a seek.
        if !self.flush_seek() {
            self.read_playhead();
        }
        self.read_pcm();
        self.sync_tick();
        self.refresh()
    }

    fn view(&self) -> &ViewModel {
        &self.view
    }

    fn should_quit(&self) -> bool {
        self.quit
    }

    /// Saves the session, shelves and views slices, then flushes the store. Failures go to
    /// the status line, which the frontend still shows while the window closes. The store is
    /// shared with the frontend (ADR-0036), so the flush writes its pending UI slices too.
    fn close(&mut self) {
        if self.session_writable {
            let key = StateKey::RootSession(self.tree.root().to_path_buf());
            if let Err(e) = self
                .ports
                .state_store
                .save_slice(&key, &self.session_slice())
            {
                self.say(Level::Error, format!("could not save the session: {e}"));
            }
        }
        if self.shelves_state_writable
            && let Err(e) = self
                .ports
                .state_store
                .save_slice(&StateKey::Shelves, &self.shelves_state)
        {
            self.say(
                Level::Error,
                format!("could not save the shelves state: {e}"),
            );
        }
        if self.views_writable
            && let Err(e) = self
                .ports
                .state_store
                .save_slice(&StateKey::Views, &self.views)
        {
            self.say(Level::Error, format!("could not save the views state: {e}"));
        }
        if let Err(e) = self.ports.state_store.flush() {
            self.say(
                Level::Error,
                format!("could not flush the state store: {e}"),
            );
        }
    }
}

/// The loaded value (or the default) and whether the store may be written.
fn loaded<T: Default>(
    result: Result<T, StoreError>,
    what: &str,
    warnings: &mut Vec<String>,
) -> (T, bool) {
    match result {
        Ok(value) => (value, true),
        Err(StoreError::Corrupt { backup, reason }) => {
            warnings.push(format!(
                "the {what} file was unreadable ({reason}) and was moved to {}; starting fresh",
                backup.display()
            ));
            (T::default(), true)
        }
        Err(e) => {
            warnings.push(format!(
                "could not read {what} ({e}); {what} changes will not be saved"
            ));
            (T::default(), false)
        }
    }
}

fn current_for<'a>(current: &'a mut Option<Current>, path: &Path) -> Option<&'a mut Current> {
    current.as_mut().filter(|c| c.path == path)
}

/// The static row's single reading. Prefer one the frontend can display so a hidden low-confidence
/// Signal does not mask a Name claim; if every reading is hidden, keep the Signal-first value for
/// the frontend's existing filter. Non-finite and non-positive BPM values are invalid and hidden.
fn row_tempo(readings: &[TempoReading]) -> Option<TempoReading> {
    let valid = |reading: &&TempoReading| reading.tempo.bpm.is_finite() && reading.tempo.bpm > 0.0;
    readings
        .iter()
        .filter(valid)
        .find(|reading| {
            reading.tempo.basis == Basis::Name
                || reading
                    .confidence
                    .is_none_or(|confidence| confidence >= MIN_CONFIDENCE)
        })
        .or_else(|| readings.iter().find(valid))
        .cloned()
}

/// The BPM a static file row can display, used unchanged in direct-child folder aggregates.
fn displayable_bpm(readings: &[TempoReading]) -> Option<f32> {
    let reading = row_tempo(readings)?;
    let bpm = reading.tempo.bpm;
    match reading.tempo.basis {
        Basis::Signal if reading.confidence.is_some_and(|c| c < MIN_CONFIDENCE) => None,
        Basis::Signal | Basis::Name => Some(bpm),
    }
}

/// Inserts or replaces the reading of `tempo.basis`, keeping the `Signal` reading first.
fn record_tempo(readings: &mut Vec<TempoReading>, tempo: Tempo, confidence: Option<f32>) {
    readings.retain(|r| r.tempo.basis != tempo.basis);
    readings.push(TempoReading { tempo, confidence });
    readings.sort_by_key(|r| r.tempo.basis != Basis::Signal);
}

fn now_playing(cur: &Current, fitted_grid: Option<FittedGrid>) -> NowPlaying {
    let (frames, sample_rate) = match cur.media {
        Media::Ready { frames, rate } => (frames, Some(rate)),
        Media::Loading | Media::Failed => (None, None),
    };
    NowPlaying {
        path: cur.path.clone(),
        name: display_name(&cur.path),
        state: match cur.transport {
            Transport::Playing if cur.media != Media::Failed => PlayState::Playing,
            Transport::Paused => PlayState::Paused,
            Transport::Playing | Transport::Stopped | Transport::Ended => PlayState::Stopped,
        },
        position: cur.rubber_at.or(cur.pending_seek).unwrap_or(cur.position),
        rate: cur.rate,
        frames,
        sample_rate,
        properties: cur.properties.clone(),
        peaks: cur.peaks.clone(),
        tempo: cur.tempo.clone(),
        fitted_grid,
        pcm: cur.pcm.clone(),
        hold: cur.holding,
        loop_region: None,
        hand: cur.rubber_hand,
        scrubbing: cur.rubber_at.is_some() || cur.spun_up_at.is_some(),
    }
}

/// The longest common prefix of `names`; `None` when the list is empty. Command names are
/// ASCII, but the result is still cut on a character boundary.
fn longest_common_prefix(names: &[&str]) -> Option<String> {
    let first = names.first()?;
    let mut end = first.len();
    for name in &names[1..] {
        end = end.min(name.len());
        while end > 0 && first.as_bytes()[..end] != name.as_bytes()[..end] {
            end -= 1;
        }
    }
    while !first.is_char_boundary(end) {
        end -= 1;
    }
    Some(first[..end].to_owned())
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn export_summary(shelf: &ShelfName, report: &ExportReport) -> String {
    let mut text = format!(
        "exported \"{shelf}\": {} copied, {} skipped, {} failed",
        report.copied,
        report.skipped,
        report.failed.len()
    );
    if !report.failed.is_empty() {
        let reasons: Vec<String> = report
            .failed
            .iter()
            .map(|f| format!("{}: {}", f.source.display(), f.reason))
            .collect();
        text.push_str(&format!(" ({})", reasons.join("; ")));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_rings_prune_by_window_and_cap() {
        let base = Instant::now();
        // Window: an entry older than LIVE_HISTORY_WINDOW is pruned on the next push.
        let mut ring: VecDeque<Instant> = VecDeque::new();
        push_display_ring(&mut ring, base, |at| *at, base);
        let later = base + Duration::from_secs(31);
        push_display_ring(&mut ring, later, |at| *at, later);
        assert_eq!(ring.len(), 1, "the 31 s old entry was pruned");
        assert_eq!(ring.front(), Some(&later));
        // Cap: LIVE_HISTORY_CAP entries max, oldest dropped first. (Through tempo_tap the
        // cap is unreachable — the 100 ms minimum tap gap keeps at most ~300 marks inside
        // the 30 s window — so it is guarded here at the ring itself.)
        let mut ring: VecDeque<Instant> = VecDeque::new();
        let now = base + Duration::from_secs(1);
        for i in 0..(LIVE_HISTORY_CAP + 10) {
            push_display_ring(
                &mut ring,
                base + Duration::from_millis(i as u64),
                |at| *at,
                now,
            );
        }
        assert_eq!(ring.len(), LIVE_HISTORY_CAP);
        assert_eq!(
            ring.front(),
            Some(&(base + Duration::from_millis(10))),
            "the oldest entries were dropped"
        );
    }
}

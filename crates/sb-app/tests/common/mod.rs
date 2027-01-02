#![allow(dead_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sb_app::{App, Ports, Startup};
use sb_core::fakes::{
    FakeAnalysis, FakeExporter, FakeLibrary, FakeLiveInput, FakeOutputDevices, FakePlayer,
    FakeSyncPeers, LoadReply, ManualClock, MemSettingsStore, MemShelfStore, MemStateStore,
    PlayerCall,
};
use sb_core::{
    Action, AdapterEvent, AppHandle, Basis, EventSink, FacetValue, IndexPersistence,
    IndexSearchQuery, IndexSearchResults, IndexStatus, Input, Key, KeyPress, Library, Mods,
    Priority, Provenance, ScanCoverage, Session, Settings, ShelfItem, ShelfName, ShelfSet,
    ShelvesState, StateKey, StateStore, StoreError, Tempo, TempoPane, ViewModel, ViewsState,
    event_channel,
};

pub const ROOT: &str = "/lib";
pub const EXPORT_ROOT: &str = "/exports";
pub const RATE: u32 = 44_100;
/// Ten seconds at 44.1 kHz.
pub const FRAMES: u64 = 441_000;

pub fn path(rel: &str) -> PathBuf {
    Path::new(ROOT).join(rel)
}

pub fn scan_status(generation: u64, coverage: ScanCoverage) -> IndexStatus {
    IndexStatus {
        root: path(""),
        generation,
        coverage,
        persistence: IndexPersistence::Volatile,
        ..IndexStatus::default()
    }
}

pub fn name(s: &str) -> ShelfName {
    ShelfName::new(s).unwrap()
}

/// The state-store key of the test root's session slice.
pub fn session_key() -> StateKey {
    StateKey::RootSession(path(""))
}

/// The session slice stored for the test root.
pub fn stored_session(store: &MemStateStore) -> Option<Session> {
    store.stored(&session_key()).and_then(|v| v.try_into().ok())
}

/// Every session slice saved so far, oldest first.
pub fn session_saves(store: &MemStateStore) -> Vec<Session> {
    store
        .saves()
        .into_iter()
        .filter(|(key, _)| *key == session_key())
        .filter_map(|(_, value)| value.try_into().ok())
        .collect()
}

/// The shelves state slice stored under [`StateKey::Shelves`].
pub fn stored_shelves_state(store: &MemStateStore) -> Option<ShelvesState> {
    store
        .stored(&StateKey::Shelves)
        .and_then(|v| v.try_into().ok())
}

/// Every shelves state slice saved so far, oldest first.
pub fn shelves_state_saves(store: &MemStateStore) -> Vec<ShelvesState> {
    store
        .saves()
        .into_iter()
        .filter(|(key, _)| *key == StateKey::Shelves)
        .filter_map(|(_, value)| value.try_into().ok())
        .collect()
}

/// The views slice stored under [`StateKey::Views`].
pub fn stored_views(store: &MemStateStore) -> Option<ViewsState> {
    store
        .stored(&StateKey::Views)
        .and_then(|v| v.try_into().ok())
}

/// Every views slice saved so far, oldest first.
pub fn views_saves(store: &MemStateStore) -> Vec<ViewsState> {
    store
        .saves()
        .into_iter()
        .filter(|(key, _)| *key == StateKey::Views)
        .filter_map(|(_, value)| value.try_into().ok())
        .collect()
}

/// The tempo pane's data, panicking when the pane is hidden.
pub fn tempo_pane(h: &H) -> TempoPane {
    h.view()
        .tempo
        .clone()
        .unwrap_or_else(|| panic!("no tempo pane: {:?}", h.view().tempo))
}

/// Emits a confident Signal tempo reading for a.wav.
pub fn track_tempo(h: &mut H, bpm: f32) {
    h.sink.emit(AdapterEvent::FacetReady {
        path: path("a.wav"),
        value: FacetValue::Tempo(Tempo {
            bpm,
            basis: Basis::Signal,
            map: None,
        }),
        provenance: Provenance {
            provider: "test".into(),
            version: "1".into(),
            confidence: Some(0.9),
        },
        priority: Priority::Interactive,
    });
    h.tick();
}

/// Focuses the tempo pane (ADR-0047: OpenTapTempo shows and focuses it); the source-toggle,
/// apply and cancel keys resolve only while the pane holds focus.
pub fn focus_tempo(h: &mut H) {
    h.act(Action::OpenTapTempo);
}

/// Taps at `offsets` milliseconds from now; the pane is visible by default and the tap key
/// resolves while it is visible, focused or not (ADR-0047).
pub fn tap_at(h: &mut H, offsets_ms: &[u64]) {
    let mut last = 0;
    for &ms in offsets_ms {
        h.advance_ms(ms - last);
        h.ch('t');
        last = ms;
    }
}

/// The rates of the `SetRate` calls recorded since the last take.
pub fn set_rates(h: &mut H) -> Vec<f32> {
    h.player
        .take_calls()
        .into_iter()
        .filter_map(|c| match c {
            PlayerCall::SetRate(rate) => Some(rate),
            _ => None,
        })
        .collect()
}

/// A shelf set built from `(shelf, [relative paths])`, in order.
pub fn shelf_set(shelves: &[(&str, &[&str])]) -> ShelfSet {
    let mut set = ShelfSet::new();
    for (shelf, files) in shelves {
        set.create(name(shelf)).unwrap();
        for f in *files {
            set.add(&name(shelf), ShelfItem::whole_file(path(f)))
                .unwrap();
        }
    }
    set
}

pub struct Setup {
    files: Vec<&'static str>,
    empty_dirs: Vec<&'static str>,
    settings: Result<Settings, StoreError>,
    shelves: Result<ShelfSet, StoreError>,
    shelves_state: Result<ShelvesState, StoreError>,
    reply: LoadReply,
    missing: Vec<PathBuf>,
    root_error: Option<String>,
    state_store: MemStateStore,
    session_error: Option<StoreError>,
    views_error: Option<StoreError>,
    hold_listings: bool,
    hold_search: bool,
    scan_script: Option<Vec<IndexStatus>>,
    scan_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryCall {
    List(PathBuf),
    Scan(PathBuf),
    Search(IndexSearchQuery),
}

/// A library that logs call order and can hold listings so they arrive in any order.
#[derive(Clone)]
pub struct HeldLibrary {
    inner: FakeLibrary,
    pending: Arc<Mutex<Vec<PathBuf>>>,
    pending_search: Arc<Mutex<Vec<IndexSearchQuery>>>,
    calls: Arc<Mutex<Vec<LibraryCall>>>,
    hold_listings: bool,
    hold_search: bool,
}

impl HeldLibrary {
    pub fn calls(&self) -> Vec<LibraryCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Library for HeldLibrary {
    fn list(&self, dir: &Path) {
        self.calls
            .lock()
            .unwrap()
            .push(LibraryCall::List(dir.to_path_buf()));
        if self.hold_listings {
            self.pending.lock().unwrap().push(dir.to_path_buf());
        } else {
            self.inner.list(dir);
        }
    }

    fn scan(&self, root: &Path) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(LibraryCall::Scan(root.to_path_buf()));
        self.inner.scan(root)
    }

    fn search(&self, query: IndexSearchQuery) -> bool {
        self.calls
            .lock()
            .unwrap()
            .push(LibraryCall::Search(query.clone()));
        if self.hold_search {
            self.pending_search.lock().unwrap().push(query);
            true
        } else {
            self.inner.search(query)
        }
    }
}

pub fn setup(files: &[&'static str]) -> Setup {
    Setup {
        files: files.to_vec(),
        empty_dirs: Vec::new(),
        settings: Ok(Settings::default()),
        shelves: Ok(ShelfSet::new()),
        shelves_state: Ok(ShelvesState::default()),
        reply: LoadReply::Loaded {
            frames: Some(FRAMES),
            sample_rate: RATE,
        },
        missing: Vec::new(),
        root_error: None,
        state_store: MemStateStore::new(),
        session_error: None,
        views_error: None,
        hold_listings: false,
        hold_search: false,
        scan_script: None,
        scan_enabled: true,
    }
}

impl Setup {
    pub fn empty_dir(mut self, rel: &'static str) -> Self {
        self.empty_dirs.push(rel);
        self
    }

    pub fn settings(mut self, settings: Settings) -> Self {
        self.settings = Ok(settings);
        self
    }

    pub fn settings_result(mut self, settings: Result<Settings, StoreError>) -> Self {
        self.settings = settings;
        self
    }

    pub fn shelves(mut self, shelves: ShelfSet) -> Self {
        self.shelves = Ok(shelves);
        self
    }

    pub fn shelves_result(mut self, shelves: Result<ShelfSet, StoreError>) -> Self {
        self.shelves = shelves;
        self
    }

    pub fn shelves_state(mut self, shelves_state: ShelvesState) -> Self {
        self.shelves_state = Ok(shelves_state);
        self
    }

    pub fn shelves_state_result(mut self, shelves_state: Result<ShelvesState, StoreError>) -> Self {
        self.shelves_state = shelves_state;
        self
    }

    pub fn load_reply(mut self, reply: LoadReply) -> Self {
        self.reply = reply;
        self
    }

    pub fn root_error(mut self, message: &str) -> Self {
        self.root_error = Some(message.into());
        self
    }

    /// The state store; startup loads `ROOT`'s session slice from it.
    pub fn state_store(mut self, store: MemStateStore) -> Self {
        self.state_store = store;
        self
    }

    /// Stores `session` as `ROOT`'s session slice before startup.
    pub fn session(mut self, session: Session) -> Self {
        let value = toml::Value::try_from(&session).expect("session serializes");
        self.state_store = self.state_store.with(session_key(), value);
        self
    }

    /// Startup gets this error in place of loading the session slice.
    pub fn session_error(mut self, error: StoreError) -> Self {
        self.session_error = Some(error);
        self
    }

    /// Stores `views` as the global `[views]` slice before startup (ADR-0047).
    pub fn views(mut self, views: ViewsState) -> Self {
        let value = toml::Value::try_from(&views).expect("views serialize");
        self.state_store = self.state_store.with(StateKey::Views, value);
        self
    }

    /// Startup gets this error in place of loading the views slice.
    pub fn views_error(mut self, error: StoreError) -> Self {
        self.views_error = Some(error);
        self
    }

    /// Directory listings wait for [`H::release`].
    pub fn hold_listings(mut self) -> Self {
        self.hold_listings = true;
        self
    }

    /// Index queries wait for [`H::release_search`] and can be answered out of order.
    pub fn hold_search(mut self) -> Self {
        self.hold_search = true;
        self
    }

    /// Scripts the startup scan; a nonterminal last status keeps it in flight.
    pub fn scan_script(mut self, statuses: impl IntoIterator<Item = IndexStatus>) -> Self {
        self.scan_script = Some(statuses.into_iter().collect());
        self
    }

    pub fn disable_scan(mut self) -> Self {
        self.scan_enabled = false;
        self
    }

    /// Paths the file probe reports as absent.
    pub fn missing(mut self, rel: &str) -> Self {
        self.missing.push(path(rel));
        self
    }

    /// Builds the app and ticks once, so the root listing is shown.
    pub fn build(self) -> H {
        let (sink, queue, _wake) = event_channel();
        let library = FakeLibrary::with_files(sink.clone(), Path::new(ROOT), &self.files);
        for dir in self.empty_dirs {
            library.insert_empty_dir(path(dir));
        }
        if let Some(message) = &self.root_error {
            library.insert_error(ROOT, message.clone());
        }
        if let Some(statuses) = self.scan_script {
            library.script_scan(ROOT, statuses);
        }
        library.set_scan_enabled(self.scan_enabled);
        let player = FakePlayer::new(sink.clone());
        player.set_load_reply(self.reply);
        let analysis = FakeAnalysis::new(sink.clone());
        let exporter = FakeExporter::new(sink.clone());
        let shelf_store = MemShelfStore::new(self.shelves.as_ref().cloned().unwrap_or_default());
        let settings_store =
            MemSettingsStore::new(self.settings.as_ref().cloned().unwrap_or_default());
        let clock = ManualClock::new();
        let live_input = FakeLiveInput::new();
        let outputs = FakeOutputDevices::new(sink.clone());
        let sync = FakeSyncPeers::new("0000000000000001", "test-host");
        let missing: Arc<Mutex<HashSet<PathBuf>>> =
            Arc::new(Mutex::new(self.missing.into_iter().collect()));
        let probe = missing.clone();
        let held = HeldLibrary {
            inner: library.clone(),
            pending: Arc::default(),
            pending_search: Arc::default(),
            calls: Arc::default(),
            hold_listings: self.hold_listings,
            hold_search: self.hold_search,
        };
        let library_port: Box<dyn Library> = Box::new(held.clone());
        let session = match self.session_error {
            Some(error) => Err(error),
            None => match self.state_store.load_value(&session_key()) {
                Ok(Some(value)) => value
                    .try_into()
                    .map(Some)
                    .map_err(|e| StoreError::Io(std::io::Error::other(e))),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            },
        };
        let views = match self.views_error {
            Some(error) => Err(error),
            None => match self.state_store.load_value(&StateKey::Views) {
                Ok(Some(value)) => value
                    .try_into()
                    .map_err(|e| StoreError::Io(std::io::Error::other(e))),
                Ok(None) => Ok(ViewsState::default()),
                Err(e) => Err(e),
            },
        };
        let ports = Ports {
            library: library_port,
            player: Box::new(player.clone()),
            analysis: Box::new(analysis.clone()),
            exporter: Box::new(exporter.clone()),
            shelf_store: Box::new(shelf_store.clone()),
            settings_store: Box::new(settings_store.clone()),
            state_store: Arc::new(self.state_store.clone()),
            clock: Box::new(clock.clone()),
            live_input: Box::new(live_input.clone()),
            outputs: Box::new(outputs.clone()),
            sync: Box::new(sync.clone()),
            file_exists: Box::new(move |p: &Path| !probe.lock().unwrap().contains(p)),
        };
        let startup = Startup {
            root: PathBuf::from(ROOT),
            export_root: PathBuf::from(EXPORT_ROOT),
            settings: self.settings,
            shelves: self.shelves,
            session,
            shelves_state: self.shelves_state,
            views,
        };
        let app = App::new(ports, startup, queue);
        let mut h = H {
            app,
            sink,
            library,
            player,
            analysis,
            exporter,
            shelf_store,
            settings_store,
            state_store: self.state_store,
            held,
            clock,
            live_input,
            outputs,
            sync,
            missing,
        };
        h.tick();
        h
    }
}

pub struct H {
    pub app: App,
    pub sink: EventSink,
    pub library: FakeLibrary,
    pub player: FakePlayer,
    pub analysis: FakeAnalysis,
    pub exporter: FakeExporter,
    pub shelf_store: MemShelfStore,
    pub settings_store: MemSettingsStore,
    pub state_store: MemStateStore,
    pub held: HeldLibrary,
    pub clock: ManualClock,
    pub live_input: FakeLiveInput,
    pub outputs: FakeOutputDevices,
    pub sync: FakeSyncPeers,
    pub missing: Arc<Mutex<HashSet<PathBuf>>>,
}

impl H {
    pub fn view(&self) -> &ViewModel {
        self.app.view()
    }

    pub fn tick(&mut self) -> bool {
        self.app.tick()
    }

    pub fn close(&mut self) {
        self.app.close();
    }

    /// Directories listed but not yet answered, with [`Setup::hold_listings`].
    pub fn held(&self) -> Vec<PathBuf> {
        self.held.pending.lock().unwrap().clone()
    }

    pub fn library_calls(&self) -> Vec<LibraryCall> {
        self.held.calls()
    }

    pub fn emit_search_results(&mut self, results: IndexSearchResults) {
        self.sink.emit(AdapterEvent::IndexSearched { results });
        self.tick();
    }

    pub fn held_search(&self) -> Vec<IndexSearchQuery> {
        self.held.pending_search.lock().unwrap().clone()
    }

    /// Answers one held query, forcing its root/id/generation to the request identity.
    pub fn release_search(&mut self, index: usize, mut results: IndexSearchResults) {
        let query = {
            let mut pending = self.held.pending_search.lock().unwrap();
            assert!(index < pending.len(), "held query index {index}");
            pending.remove(index)
        };
        results.root = query.root;
        results.generation = query.generation;
        results.query_id = query.query_id;
        self.emit_search_results(results);
    }

    /// Answers the held listing of `ROOT/rel` and ticks.
    pub fn release(&mut self, rel: &str) {
        let dir = path(rel);
        let mut pending = self.held.pending.lock().unwrap();
        let index = pending
            .iter()
            .position(|d| *d == dir)
            .unwrap_or_else(|| panic!("{} is not waiting for a listing", dir.display()));
        pending.remove(index);
        drop(pending);
        self.held.inner.list(&dir);
        self.tick();
    }

    pub fn press(&mut self, key: Key) {
        self.app.dispatch(Input::Key(KeyPress::plain(key)));
    }

    pub fn ch(&mut self, c: char) {
        self.press(Key::Char(c));
    }

    pub fn shift(&mut self, key: Key) {
        self.app
            .dispatch(Input::Key(KeyPress::new(key, Mods::SHIFT)));
    }

    pub fn ctrl(&mut self, c: char) {
        self.app
            .dispatch(Input::Key(KeyPress::new(Key::Char(c), Mods::CTRL)));
    }

    /// ctrl+Return — the tempo pane's global-while-visible apply key (ADR-0047 amendment).
    pub fn ctrl_enter(&mut self) {
        self.app
            .dispatch(Input::Key(KeyPress::new(Key::Enter, Mods::CTRL)));
    }

    pub fn text(&mut self, s: &str) {
        self.app.dispatch(Input::Text(s.into()));
    }

    pub fn act(&mut self, action: Action) {
        self.app.dispatch(Input::Action(action));
    }

    pub fn advance_ms(&mut self, ms: u64) {
        self.clock.advance(Duration::from_millis(ms));
    }

    /// Lets the 80 ms audition debounce expire and processes the resulting events.
    pub fn settle(&mut self) {
        self.advance_ms(80);
        self.tick();
    }

    /// Visible tree rows as `"  name"`, two spaces per depth level, with a trailing `/` for
    /// directories.
    pub fn tree(&self) -> Vec<String> {
        self.view()
            .tree
            .rows
            .iter()
            .map(|r| {
                let dir = if r.kind == sb_core::EntryKind::Dir {
                    "/"
                } else {
                    ""
                };
                format!("{}{}{dir}", "  ".repeat(r.depth as usize), r.name)
            })
            .collect()
    }

    pub fn cursor_name(&self) -> String {
        let v = self.view();
        v.tree.rows[v.tree.cursor.expect("tree cursor")]
            .name
            .clone()
    }

    /// Moves the tree cursor down to the row named `name` without letting the debounce expire.
    pub fn cursor_to(&mut self, name: &str) {
        let index = self
            .view()
            .tree
            .rows
            .iter()
            .position(|r| r.name == name)
            .unwrap_or_else(|| panic!("no row {name}"));
        self.act(Action::SelectRow {
            pane: sb_core::Pane::Tree,
            index,
        });
    }

    /// Plays the file row `name` from the tree (Enter), lets it load, and clears recorded
    /// player calls.
    pub fn play(&mut self, name: &str) {
        self.cursor_to(name);
        self.act(Action::Activate);
        self.tick();
        self.player.take_calls();
    }

    pub fn loads(&self) -> Vec<PathBuf> {
        self.player
            .calls()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCall::Load { path, .. } => Some(path),
                _ => None,
            })
            .collect()
    }

    pub fn status_text(&self) -> String {
        self.view()
            .status
            .as_ref()
            .map(|s| s.text.clone())
            .unwrap_or_default()
    }

    /// The session slice stored for the root.
    pub fn stored_session(&self) -> Option<Session> {
        stored_session(&self.state_store)
    }

    /// Every session slice saved so far, oldest first.
    pub fn session_saves(&self) -> Vec<Session> {
        session_saves(&self.state_store)
    }

    /// The shelves state slice stored under [`StateKey::Shelves`].
    pub fn stored_shelves_state(&self) -> Option<ShelvesState> {
        stored_shelves_state(&self.state_store)
    }

    /// Every shelves state slice saved so far, oldest first.
    pub fn shelves_state_saves(&self) -> Vec<ShelvesState> {
        shelves_state_saves(&self.state_store)
    }

    /// The views slice stored under [`StateKey::Views`].
    pub fn stored_views(&self) -> Option<ViewsState> {
        stored_views(&self.state_store)
    }

    /// Every views slice saved so far, oldest first.
    pub fn views_saves(&self) -> Vec<ViewsState> {
        views_saves(&self.state_store)
    }

    /// How often the state store was flushed.
    pub fn flushes(&self) -> usize {
        self.state_store.flushes()
    }
}

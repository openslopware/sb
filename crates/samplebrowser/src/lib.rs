//! Composition root: wires every adapter to `sb-app`. The binary and the end-to-end tests share
//! [`compose`], so the tests run the same wiring the user does.

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use sb_analysis::{AllListed, ByKind, Engine, EngineHandle, FirstListed, Registry};
use sb_analyzer_peaks::PeaksAnalyzerFactory;
use sb_analyzer_tempo::TempoAnalyzerFactory;
use sb_app::{App, Ports, Startup};
use sb_core::{
    AdapterEvent, EventQueue, EventSink, FacetKind, FacetStore, SelectionPolicy, Session, Settings,
    SettingsStore, ShelfStore, ShelvesState, StateKey, StateStore, StateStoreExt, StoreError,
    SystemClock, ViewsState,
};
use sb_decode::{Engine as DecodeEngine, SymphoniaProbe};
use sb_egui::Theme;
use sb_export::FsExporter;
use sb_extract_filename::FileNameTempo;
use sb_library::{FsLibrary, FsLibraryOptions};
use sb_stores::{JsonShelfStore, TomlSettingsStore, TomlStateStore};
use serde::de::DeserializeOwned;

/// Peak buckets per file: enough for one column per pixel on a 4K-wide waveform.
const PEAK_BUCKETS: NonZeroUsize = NonZeroUsize::new(4096).unwrap();

/// `samplebrowser [ROOT] [--export-root DIR] [--config FILE] [--reindex]`.
#[derive(Debug, Default, Parser)]
#[command(version, about = "Keyboard-first audio sample browser")]
pub struct Cli {
    /// Directory to browse. Defaults to the last root, else $HOME.
    pub root: Option<PathBuf>,
    /// Where shelves are exported, for this run only.
    #[arg(long, value_name = "DIR")]
    pub export_root: Option<PathBuf>,
    /// The config file: settings and [theme]. Defaults to
    /// $XDG_CONFIG_HOME/samplebrowser/config.toml.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Force a fresh full traversal and tempo rebuild, ignoring any resumable checkpoint.
    #[arg(long)]
    pub reindex: bool,
}

impl Cli {
    pub fn config_path(&self, locations: &Locations) -> PathBuf {
        self.config
            .clone()
            .unwrap_or_else(|| locations.config.clone())
    }
}

/// Where the stores live and the fallbacks for root and export root.
#[derive(Clone, Debug)]
pub struct Locations {
    /// The default config file, holding the settings and the theme.
    pub config: PathBuf,
    pub shelves: PathBuf,
    /// The app-written state file: per-root sessions and the global `[shelves]` table
    /// (ADR-0016, ADR-0035), plus the frontend's `[layout]` and `[waveform]` slices
    /// (ADR-0036).
    pub state: PathBuf,
    /// XDG fallback index directory; `None` simulates unavailable persistent fallback storage.
    pub index: Option<PathBuf>,
    /// Interprocess writer locks outside the media root; `None` uses the system temp directory.
    pub locks: Option<PathBuf>,
    pub home: PathBuf,
    pub default_export_root: PathBuf,
}

impl Locations {
    /// The XDG locations. `None` when the platform knows no home directory.
    pub fn platform() -> Option<Self> {
        let user = directories::UserDirs::new()?;
        let home = user.home_dir().to_path_buf();
        let music = user
            .audio_dir()
            .map_or_else(|| home.join("Music"), Path::to_path_buf);
        let state = TomlStateStore::default_path()?;
        let locks = state.parent().map(|dir| dir.join("locks"));
        let index =
            directories::BaseDirs::new().map(|base| base.cache_dir().join("samplebrowser/index"));
        Some(Self {
            config: TomlSettingsStore::default_path()?,
            shelves: JsonShelfStore::default_path()?,
            state,
            index,
            locks,
            default_export_root: music.join("samplebrowser-export"),
            home,
        })
    }
}

fn analysis_registry() -> Registry {
    // ADR-0038, amended by ADR-0045: the pure-Rust symphonia backend and probe are the only
    // ones compiled; the registry's fallback chains stay for future providers (the engine
    // tries the next decoder on failure, and the policy re-ask picks the next probe).
    let builder = Registry::builder().decoder(Arc::new(DecodeEngine::symphonia()));
    let builder = builder.file_analyzer(Arc::new(SymphoniaProbe::new()));
    let builder = builder
        .file_analyzer(Arc::new(FileNameTempo))
        .analyzer(Arc::new(PeaksAnalyzerFactory {
            buckets: PEAK_BUCKETS,
        }))
        .analyzer(Arc::new(TempoAnalyzerFactory::default()));
    let probe_providers = ["symphonia-probe"];
    builder
        .providers(FacetKind::Properties, probe_providers)
        .providers(FacetKind::Peaks, ["peaks"])
        .providers(FacetKind::Tempo, ["tempo", "filename"])
        .build()
        .expect("the built-in analysis registry is consistent")
}

fn analysis_policy() -> Arc<dyn SelectionPolicy> {
    Arc::new(ByKind::new(FirstListed).with(FacetKind::Tempo, AllListed))
}

/// The analysis engine: `symphonia-probe` for properties, `peaks` for the waveform, and for
/// tempo both `filename` and `tempo`, so the name's claim and the detected value both reach
/// the app.
pub fn analysis(sink: EventSink) -> Engine {
    Engine::new(sink, analysis_registry(), analysis_policy())
}

fn persistent_analysis(sink: EventSink, root: &Path, store: Arc<dyn FacetStore>) -> EngineHandle {
    EngineHandle::new(Engine::with_tempo_store(
        sink,
        analysis_registry(),
        analysis_policy(),
        root,
        store,
    ))
}

/// Builds the app from real adapters. Each store is loaded exactly once per slice: after a
/// corrupt file the store has already moved it aside, so a second load of the same slice would
/// hide the warning. `state` is the shared state store (ADR-0036): the caller constructs it,
/// hands a clone to the frontend, and this function puts it in `Ports.state_store` after
/// loading the startup slices.
pub fn compose(
    cli: Cli,
    locations: &Locations,
    state: Arc<dyn StateStore>,
    player: sb_audio::AudioPlayer,
    sink: EventSink,
    queue: EventQueue,
) -> App {
    let config = cli.config_path(locations);
    let settings_store = TomlSettingsStore::new(&config);
    let shelf_store = JsonShelfStore::new(&locations.shelves);
    let settings = settings_store.load();
    let shelves = shelf_store.load();
    log_load("settings", &config, &settings);
    log_load("shelves", &locations.shelves, &shelves);

    let root = cli
        .root
        .or_else(|| last_root(&settings))
        .unwrap_or_else(|| locations.home.clone());
    let export_root = cli
        .export_root
        .or_else(|| settings.as_ref().ok()?.export_root.clone())
        .unwrap_or_else(|| locations.default_export_root.clone());
    log::info!(
        "root {}, export root {}",
        root.display(),
        export_root.display()
    );
    let index_root = canonical_root(&root);
    let selected = sb_index::open_stores(
        &index_root,
        locations.index.as_deref(),
        locations.locks.as_deref(),
    );
    if let Some(warning) = selected.warning {
        log::warn!("index persistence: {warning}");
    }
    let analysis = persistent_analysis(sink.clone(), &root, selected.store.clone());
    // ADR-0044: the default input device as a live beat source — the PipeWire input adapter
    // when compiled in, else a stub whose start fails with a notice.
    #[cfg(feature = "pipewire-input")]
    let live_input: Box<dyn sb_core::LiveInput> =
        match sb_audio::PipeWireLiveInput::new(sink.clone()) {
            Ok(input) => Box::new(input),
            Err(message) => {
                log::warn!("live input unavailable: {message}");
                Box::new(NoLiveInput {
                    sink: sink.clone(),
                    message,
                })
            }
        };
    #[cfg(not(feature = "pipewire-input"))]
    let live_input: Box<dyn sb_core::LiveInput> = Box::new(NoLiveInput {
        sink: sink.clone(),
        message: "live input is not available in this build".into(),
    });
    let library_analysis = analysis.clone();
    // ADR-0035/ADR-0036: one consolidated state store behind the `StateStore` port, shared with
    // the frontend. The composition root loads both app slices and hands them to the app
    // through `Startup`; the adapter debounces the disk writes and `App::close` forces the
    // final flush, the frontend's pending UI slices included.
    let session: Result<Option<Session>, StoreError> =
        state.load_slice(&StateKey::RootSession(root.clone()));
    log_load("session", &locations.state, &session);
    let shelves_state: Result<ShelvesState, StoreError> = state.load_slice(&StateKey::Shelves);
    log_load("shelves state", &locations.state, &shelves_state);
    let views: Result<ViewsState, StoreError> = state.load_slice(&StateKey::Views);
    log_load("views", &locations.state, &views);

    // ADR-0052: the output target selector is a second handle over the same player.
    let outputs = player.output_devices();
    // ADR-0053: the sync heartbeat adapter; degraded (one SyncError) when the socket
    // cannot be opened, so the app always has a port.
    let sync = sb_sync::UdpSyncPeers::new(sink.clone(), sb_sync::DEFAULT_PORT);
    App::new(
        Ports {
            library: Box::new(FsLibrary::with_options(
                sink.clone(),
                selected.store,
                FsLibraryOptions {
                    reindex: cli.reindex,
                    analysis: Some(Arc::new(library_analysis)),
                },
            )),
            player: Box::new(player),
            outputs: Box::new(outputs),
            sync: Box::new(sync),
            analysis: Box::new(analysis),
            exporter: Box::new(FsExporter::new(sink)),
            shelf_store: Box::new(shelf_store),
            settings_store: Box::new(settings_store),
            state_store: state,
            clock: Box::new(SystemClock),
            live_input,
            file_exists: Box::new(|p: &Path| p.exists()),
        },
        Startup {
            root,
            export_root,
            settings,
            shelves,
            session,
            shelves_state,
            views,
        },
        queue,
    )
}

/// Live input unavailable (ADR-0044): the tempo dialog's live sources show this notice and
/// stay usable in tap mode.
struct NoLiveInput {
    sink: EventSink,
    message: String,
}

impl sb_core::LiveInput for NoLiveInput {
    fn start(&mut self) {
        self.sink.emit(AdapterEvent::LiveInputError {
            message: self.message.clone(),
        });
    }

    fn stop(&mut self) {}
}

/// The `[theme]` table of the config file at `path`. A missing file or table is the default
/// theme. An unreadable file or an invalid table is reported and also yields the default theme,
/// so the app always starts.
pub fn load_theme(path: &Path) -> Theme {
    load_table(path, "theme")
}

fn load_table<T: DeserializeOwned + Default>(path: &Path, name: &str) -> T {
    match read_table(path, name) {
        Ok(value) => value,
        Err(e) => {
            log::warn!("[{name}] in {}: {e}; using the defaults", path.display());
            T::default()
        }
    }
}

fn read_table<T: DeserializeOwned + Default>(path: &Path, name: &str) -> Result<T, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e.to_string()),
    };
    let mut file = toml::from_str::<toml::Table>(&text).map_err(|e| e.to_string())?;
    match file.remove(name) {
        None => Ok(T::default()),
        Some(value) => value.try_into().map_err(|e: toml::de::Error| e.to_string()),
    }
}

fn canonical_root(root: &Path) -> PathBuf {
    match fs::canonicalize(root) {
        Ok(root) => root,
        Err(error) => {
            log::warn!("cannot canonicalize index root {}: {error}", root.display());
            if root.is_absolute() {
                root.to_path_buf()
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(root)
            }
        }
    }
}

fn last_root(settings: &Result<Settings, StoreError>) -> Option<PathBuf> {
    let root = settings.as_ref().ok()?.last_root.clone()?;
    if root.is_dir() {
        Some(root)
    } else {
        log::info!("last root {} no longer exists", root.display());
        None
    }
}

fn log_load<T>(what: &str, path: &Path, result: &Result<T, StoreError>) {
    match result {
        Ok(_) => log::debug!("loaded {what} from {}", path.display()),
        Err(e) => log::warn!("{what} at {}: {e}; starting from defaults", path.display()),
    }
}

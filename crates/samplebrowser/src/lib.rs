//! Composition root: wires every adapter to `sb-app`. The binary and the end-to-end tests share
//! [`compose`], so the tests run the same wiring the user does.

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use sb_analysis::{Engine, FirstListed, Registry};
use sb_analyzer_peaks::PeaksAnalyzerFactory;
use sb_app::{App, Ports, Startup};
use sb_core::{
    EventQueue, EventSink, FacetKind, Player, Settings, SettingsStore, ShelfStore, StoreError,
    SystemClock,
};
use sb_decode_gst::{GstDecoder, GstProbe};
use sb_export::FsExporter;
use sb_library::FsLibrary;
use sb_shelves::{JsonShelfStore, TomlSettingsStore};

/// Peak buckets per file: enough for one column per pixel on a 4K-wide waveform.
const PEAK_BUCKETS: NonZeroUsize = NonZeroUsize::new(4096).unwrap();

/// `samplebrowser [ROOT] [--export-root DIR]` (spec §9).
#[derive(Debug, Default, Parser)]
#[command(version, about = "Keyboard-first audio sample browser")]
pub struct Cli {
    /// Directory to browse. Defaults to the last root, else $HOME.
    pub root: Option<PathBuf>,
    /// Where shelves are exported, for this run only.
    #[arg(long, value_name = "DIR")]
    pub export_root: Option<PathBuf>,
}

/// Where the stores live and the fallbacks for root and export root.
#[derive(Clone, Debug)]
pub struct Locations {
    pub settings: PathBuf,
    pub shelves: PathBuf,
    pub home: PathBuf,
    pub default_export_root: PathBuf,
}

impl Locations {
    /// The XDG locations of spec §8. `None` when the platform knows no home directory.
    pub fn platform() -> Option<Self> {
        let user = directories::UserDirs::new()?;
        let home = user.home_dir().to_path_buf();
        let music = user
            .audio_dir()
            .map_or_else(|| home.join("Music"), Path::to_path_buf);
        Some(Self {
            settings: TomlSettingsStore::default_path()?,
            shelves: JsonShelfStore::default_path()?,
            default_export_root: music.join("samplebrowser-export"),
            home,
        })
    }
}

/// The analysis engine with the MVP providers: `gst-probe` for properties, `peaks` for the
/// waveform, chosen by `FirstListed`.
pub fn analysis(sink: EventSink) -> Engine {
    let registry = Registry::builder()
        .decoder(Arc::new(GstDecoder::new()))
        .file_analyzer(Arc::new(GstProbe::new()))
        .analyzer(Arc::new(PeaksAnalyzerFactory {
            buckets: PEAK_BUCKETS,
        }))
        .providers(FacetKind::Properties, ["gst-probe"])
        .providers(FacetKind::Peaks, ["peaks"])
        .build()
        .expect("the built-in analysis registry is consistent");
    Engine::new(sink, registry, Arc::new(FirstListed))
}

/// Builds the app from real adapters. Each store is loaded exactly once: after a corrupt file
/// the store has already moved it aside, so a second load would hide the warning.
pub fn compose(
    cli: Cli,
    locations: &Locations,
    player: Box<dyn Player>,
    sink: EventSink,
    queue: EventQueue,
) -> App {
    let settings_store = TomlSettingsStore::new(&locations.settings);
    let shelf_store = JsonShelfStore::new(&locations.shelves);
    let settings = settings_store.load();
    let shelves = shelf_store.load();
    log_load("settings", &locations.settings, &settings);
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

    App::new(
        Ports {
            library: Box::new(FsLibrary::new(sink.clone())),
            player,
            analysis: Box::new(analysis(sink.clone())),
            exporter: Box::new(FsExporter::new(sink)),
            shelf_store: Box::new(shelf_store),
            settings_store: Box::new(settings_store),
            clock: Box::new(SystemClock),
            file_exists: Box::new(|p: &Path| p.exists()),
        },
        Startup {
            root,
            export_root,
            settings,
            shelves,
        },
        queue,
    )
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

//! Contracts for samplebrowser: domain types, ports, provider roles and the `AppHandle` that
//! frontends drive (ADR-0001).
//!
//! Every other crate depends on this one and nothing else (the binary excepted). Contracts use
//! domain vocabulary only; each adapter maps its backend onto the guarantees stated here.
//!
//! - [`input`] and [`view`]: frontend ↔ core (`Input` in, `ViewModel` out, [`AppHandle`]).
//! - [`timeline`]: sample frames as the one timeline (ADR-0008).
//! - [`event`]: the adapter → core event path (ADR-0005).
//! - [`ports`]: what the core asks of the outside world, with each port's guarantees.
//! - [`search`]: the case-insensitive substring matcher shared by app and adapters.
//! - [`analysis`]: facets and the decoder / analyzer / file-analyzer roles (ADR-0006, ADR-0007).
//! - [`shelf`], [`settings`] and [`session`]: pure domain logic and persisted shapes.
//! - [`state`]: app-owned state slices behind one consolidated `StateStore` port (ADR-0035).
//!
//! Feature-gated test support:
//! - `test-signals`: [`signals`], generated signals and an analyzer driver.
//! - `fakes`: [`fakes`], in-memory implementations of every port and the `DemoApp` frontend
//!   stand-in (implies `test-signals`).
//! - `conformance`: [`conformance`], fixtures and the checks every `Player` and `Decoder`
//!   must pass (implies `test-signals`).

pub mod analysis;
pub mod event;
pub mod index;
pub mod input;
pub mod pcm;
pub mod ports;
pub mod search;
pub mod session;
pub mod settings;
pub mod shelf;
pub mod state;
pub mod timeline;
pub mod view;
pub mod vinyl;

/// Audio file extensions the application treats as sound files, lowercase, matched
/// case-insensitively. The single definition shared by listing, decoding and
/// packaging. Opus is deliberately excluded: not a common music-sample format, and no
/// pure-Rust decoder backs it.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "wave", "aif", "aiff", "flac", "mp3", "ogg", "oga", "m4a",
];

#[cfg(feature = "conformance")]
pub mod conformance;
#[cfg(feature = "fakes")]
pub mod fakes;
#[cfg(feature = "test-signals")]
pub mod signals;

pub use analysis::{
    Analyzer, AnalyzerFactory, AudioProps, AudioSpec, Basis, Beat, BeatPhase, BlockSink,
    CancelToken, Candidate, Channels, Codec, Cost, DecodeError, Decoder, Facet, FacetFile,
    FacetKey, FacetKind, FacetStore, FacetValue, FileAnalyzer, FittedGrid, PeakBucket, Peaks,
    Priority, Provenance, ProviderInfo, SelectionPolicy, SyncGrid, Tempo, TempoMap, TempoSpan,
};
pub use event::{
    AdapterEvent, DirEntry, EntryTimes, EventQueue, EventSink, WakeSlot, event_channel,
};
pub use index::{
    FileStamp, IndexNode, IndexPersistence, IndexSearchHit, IndexSearchQuery, IndexSearchResults,
    IndexSnapshotStore, IndexStatus, IndexStoreError, LibrarySnapshot, ScanCheckpoint,
    ScanCoverage, StoredIndex, validate_relative,
};
pub use input::{Action, Input, Key, KeyPress, Mods, Pane, TempoSource};
pub use pcm::Pcm;
pub use ports::{
    Analysis, Clock, ExportFailure, ExportJob, ExportReport, Exporter, Library, LiveInput,
    MAX_RATE, MIN_RATE, OutputDevices, OutputTarget, OwnSyncState, PeerTransport, Player,
    ScrubFeel, SettingsStore, ShelfStore, StoreError, SyncPeer, SyncPeers, SystemClock,
};
pub use search::find as find_match;
pub use session::{FolderSort, Session, ShelfCursor, ShelvesSession, TreeSession};
pub use settings::{LoopUnit, SeekStep, SeekStepError, Settings};
pub use shelf::{AddOutcome, Shelf, ShelfError, ShelfItem, ShelfName, ShelfSet};
pub use state::{ShelvesState, StateKey, StateStore, StateStoreExt, ViewsState};
pub use timeline::{Frame, InvalidRegion, Region};
pub use view::{
    AppHandle, CommandBox, EntryKind, FolderTempo, HoldWidth, Level, ListView, LivePeak, LiveTempo,
    LiveTempoPoint, Modal, NowPlaying, OutputPane, OutputTargetRow, PhaseState, PickerItem,
    PlayState, SearchBox, ShelfRow, Status, SyncPane, SyncPeerRow, TempoPane, TempoReading,
    TreeRow, ViewModel,
};

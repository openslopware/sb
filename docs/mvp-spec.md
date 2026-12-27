# samplebrowser — MVP specification

Keyboard-first browser for deeply nested directories of audio samples: audition many files
quickly, seek in small and large steps, collect files on named shelves, export shelves as
flat copies. The mouse and touchpad are supported where they make sense: clicking or dragging
in the waveform, and two-finger scrolling to seek.

Architecture: `architecture/` (LikeC4; `npx -y likec4 start architecture`), decisions in
`architecture/adr/`.

## 1. Scope

### In the MVP

1. Browse one root directory as a lazily expanded tree. Only directories and audio files are shown.
2. Audition: moving the cursor onto an audio file plays it from the start (autoplay, toggleable).
3. Transport: play/pause, restart, stop, gapless loop toggle (the whole file in the MVP).
4. Seek: small and large steps by keyboard; click or drag in the waveform; two-finger touchpad
   scroll and mouse wheel over the waveform.
5. Waveform preview of the current file, with a playhead, and its stream properties (sample
   rate, bit depth, channels, duration, codec).
6. Shelves: named collections. Add the current file via a picker (last-used shelf preselected,
   new shelves can be created inline) or instantly to the last-used shelf. Remove members and
   delete shelves.
7. Export one shelf: a flat copy into `<export_root>/<shelf name>/`.
8. Persistence: shelves, last root, last-used shelf, and settings.
9. A help overlay that lists the active key bindings.

### Backlog (not landed)

TUI frontend (the architecture allows it, see ADR-0002), true visible-row filtering on `f` and
combining it with `/` library results, drag and drop to a DAW, tags, key and class detection,
filtering or sorting by BPM or key, multiple roots, format conversion on export, rebindable keys
(ADR-0041: bindings are implementation detail today, user settings later), renaming shelves, and
following symlinked directories.

Landed beyond the original MVP: tempo detection, display and persistence (ADR-0012/0032/0033),
background library indexing and whole-library search (ADR-0027…0032), and the persistent filename
snapshot described in §8, with tempo facets persisted alongside it in the same database.

## 2. Supported files

- Extensions (case-insensitive): `wav, wave, aif, aiff, flac, mp3, ogg, oga, m4a` — the single
  definition is `sb_core::AUDIO_EXTENSIONS` (opus dropped 2026-12-25: not a common
  music-sample format, no pure-Rust decoder).
- Everything the decoder and player adapters can handle plays (decode is the pure-Rust
  symphonia backend; GStreamer was removed entirely in ADR-0045 — see ADR-0003, ADR-0007).
  Files that fail to decode show an error in the status
  line and are skipped by auditioning, without crashing.
- Hidden entries (`.` prefix) are not shown. Symlinked files are followed; symlinked
  directories are not.
- Sort order: directories first, then files; natural, case-insensitive (`kick2` < `kick10`).

## 3. UI layout (egui)

```
┌───────────────────────────────────────────────┬─────────────────────────┐
│ root: ~/samples                                │ SHELVES                 │
│ ▾ drums                                        │ ▸ drum loops      (12)  │
│   ▾ kicks                                      │ ▾ one shots        (3)  │
│       kick_01.wav                ●one shots    │     kick_01.wav         │
│     > kick_02.wav                              │     snare_7.wav         │
│       kick_10.wav                              │     ⚠ hat_x.wav missing │
│   ▸ snares                                     │ ▸ instruments      (0)  │
│ ▸ synths                                       │                         │
├───────────────────────────────────────────────┴─────────────────────────┤
│ kick_02.wav  0:00.412 / 0:01.200  ▶  44.1 kHz · 24 bit · stereo · WAV     │
│ ▁▃▇█▇▅▃▂▁▁▁▁▁│▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁  (waveform, click/drag/scroll to seek)  │
├──────────────────────────────────────────────────────────────────────────┤
│ status: exported "one shots": 3 copied, 0 skipped, 1 missing             │
└──────────────────────────────────────────────────────────────────────────┘
```

- Two focusable panes, **Tree** and **Shelves**; `Tab` switches between them. The focused pane
  is highlighted.
- Tree rows show the names of the shelves a file sits on (abbreviated).
- Modals: the shelf picker, search prompt, delete confirmation, and help overlay. While a modal is
  open it takes all keyboard input.

## 4. Key bindings (defaults)

Letters are case-sensitive; `S` means Shift+s.

### Global

| Key | Action |
|---|---|
| `Space` | play / pause |
| `Right` / `Left` | seek forward / back, small step |
| `Shift+Right` / `Shift+Left` | seek forward / back, large step |
| `r` | restart from the beginning |
| `Esc` | close the modal; otherwise stop playback |
| `L` | toggle loop |
| `h` (hold) | loop from the playhead; arrows nudge, Enter keeps the region (handled by the frontend) |
| `a` | toggle play on select (TOML key `autoplay`) |
| `A` | toggle play next: when a file ends, play the next file of the folder or shelf it was started from; stops at the end; loop wins |
| `+`/`=`, `-`, `0` | zoom the waveform in, out, whole (handled by the frontend) |
| `Tab` | switch focus Tree ↔ Shelves |
| `?` | help overlay |
| `q`, `Ctrl+q` | quit |

### Tree pane

| Key | Action |
|---|---|
| `Down`/`j`, `Up`/`k` | move cursor (auditions the file if autoplay is on) |
| `PageDown`, `PageUp` | move by one page (the page size comes from the frontend, in the ViewModel) |
| `Home`/`g`, `End`/`G` | first / last row |
| `Enter`/`l` | directory: expand/collapse; file: play from the start |
| `Backspace` | collapse the directory, or jump to the parent directory row |
| `s` | add the file to a shelf (opens the picker) |
| `S` | add the file to the last-used shelf, with no picker |
| `f` | search the visible rows (opens the search prompt; true row filtering is a later feature) |
| `/` | search the whole library (uses the current Complete index, or visible rows while building/degraded) |
| `n`, `N` | next / previous match for the most recently confirmed search kind, wrapping |

### Shelves pane

| Key | Action |
|---|---|
| `Down`/`j`, `Up`/`k` | move cursor over shelves and the members of expanded shelves (auditions members) |
| `Enter`/`l`, `Backspace` | expand / collapse a shelf |
| `d`/`Delete` | on a member: remove it from the shelf; on a shelf: delete it (confirmation required) |
| `E` | export the shelf under the cursor |

### Shelf picker (modal)

| Key | Action |
|---|---|
| `Up`/`Down` | select a shelf (starts on the last-used one) |
| typing | filters shelves by substring; if no exact match, the last entry is `+ New shelf "<text>"` |
| `Enter` | add to the selected shelf, or create the new shelf and add |
| `Ctrl+1`…`Ctrl+9` | add to shelf N of the unfiltered list immediately |
| `Esc` | cancel |

### Search prompt

| Key | Action |
|---|---|
| typing | edits the term; case-insensitive substring, highlighted live; the prompt shows `f` or `/` and the library source |
| `Enter` | confirm and jump/reveal the first match; `f` searches visible rows, `/` uses the current Complete index or visible-row fallback; empty clears the term |
| `Backspace` | delete the last character |
| `Esc` | close, keeping the previous term |

## 5. Seeking

Positions are **sample frames** at the file's native rate (ADR-0008). The current file has `N`
frames at rate `R`; `D = N / R` is used for display only. All arithmetic below produces a frame
index, rounded to nearest and clamped to `[0, N]`.

- **Keyboard steps**: small = `seek_small`, large = `seek_large`. Each is a percentage
  (default `2%` and `10%`) or seconds (`"0.25s"`), converted to frames with `R`, with a floor
  of 20 ms worth of frames. Seeking forward past `N` jumps to the end (playback ends, or wraps
  to the loop start if looping).
- **Click** in the waveform jumps to `round(fraction × N)`. **Drag** scrubs continuously.
- **Touchpad / smooth scroll** (pixel deltas) over the waveform moves by
  `delta_px / waveform_width_px × N × scroll_sensitivity` frames (default 1.0), so swiping one
  waveform width moves through the whole file. Horizontal and vertical deltas are summed
  (right/down = forward); `invert_scroll` flips the direction.
- **Mouse wheel** (line deltas) over the waveform: one notch = one small step.
- Scroll over the tree or shelves scrolls the list, not the playhead.
- Seeks keep the play state. A burst of seeks is coalesced: the newest seek wins and the
  others are dropped.
- Frontends pass normalised values only (fraction, width fraction, line count). All position
  arithmetic happens in `sb-app`, so a future TUI behaves identically.
- Seeks are sample-exact (a `Player` guarantee). The waveform zoom has landed (ADR-0014, the
  `+`/`-`/`0` keys); frame nudge keys remain a possible addition.

## 6. Auditioning and playback

- The cursor landing on an audio file arms an **80 ms debounce** (`audition_debounce_ms`). When
  it expires, the file is loaded and played from 0 (if autoplay is on) and peaks are requested.
  Holding `Down` therefore doesn't start a load per row.
- Loading a new file stops the previous one. One file plays at a time.
- With play on select off, moving the cursor keeps a playing or paused file loaded: a file that
  has played since it was loaded is *held*, and the pending audition is dropped (no load, no
  analysis request). `Enter` on a row switches files. The now-playing panel always shows the
  player's file. A file that never played (an unplayed preview), or was stopped, ended or failed
  to load, is not held, so the cursor then loads the new row paused.
- At the end of the file playback stops and the playhead stays at the end. With loop on, the
  app sets the whole file as the player's loop region; the player loops gaplessly (ADR-0008).
  Toggling loop while playing takes effect without interrupting playback.
- When a file fails to load, the status line shows the error and the cursor stays.
- On the same debounce, the app requests the `Properties` and `Peaks` facets from the analysis
  engine at Interactive priority (ADR-0006/0007). Properties (a cheap probe) usually arrive first, and the
  peaks follow once the file is decoded. Until then the waveform area shows a "loading"
  placeholder; the playhead and seeking already work, because the duration comes from the player.
- Moving on to another file supersedes the pending analysis request (latest wins).

## 7. Shelves and export (ADR-0004)

- A shelf has a unique, non-empty name (trimmed, compared case-insensitively) and an ordered list
  of items `{ path, region }` (insertion order, no duplicate `(path, region)` pairs). Paths are
  absolute. `region` is always `None` in the MVP; it is persisted from version 1 on so that
  region export (ADR-0008) needs no migration. A file may sit on several shelves.
- Adding a file to a shelf it is already on is a no-op, and the status line says so.
- The last-used shelf is the one most recently added to. It is persisted.
- Members whose file no longer exists are shown with a warning marker and kept.
- **Export** of shelf `N` into `<export_root>/<sanitised N>/` (the directory is created):
  - Members are processed in shelf order. The first file named `x.wav` keeps the name; later
    different files with the same name become `x-2.wav`, `x-3.wav` (the suffix goes before the
    extension). The plan is computed purely from the shelf contents, so it is deterministic.
  - If the target exists with the same size, the file is skipped. With a different size it is
    overwritten (it is our own earlier export of an older version).
  - Missing sources are counted as failed and don't abort the export.
  - It runs on a worker thread and reports progress (`n/total`) and a final report
    (copied, skipped, failed with reasons) in the status line.
  - Shelf-name sanitising replaces `/`, `\0` and leading dots with `_`.
- `export_root` defaults to `$XDG_MUSIC_DIR/samplebrowser-export` (or `~/Music/…`) and can be set in
  the config and with `--export-root`.

## 8. Persistence

| What | Where | Format |
|---|---|---|
| Shelves | `$XDG_DATA_HOME/samplebrowser/shelves.json` | JSON, `{"version":2,…}` (ADR-0035) |
| Settings, last root, theme | `--config PATH`, else `$XDG_CONFIG_HOME/samplebrowser/config.toml` | TOML, edited by the user and the app (ADR-0010) |
| Session, last-used shelf, pane layout, waveform zoom/mode | `$XDG_STATE_HOME/samplebrowser/state.toml` | TOML, written only by the app (ADR-0016/0035/0036) |
| Filename index snapshots | `<root>/.samplebrowser/index.sqlite`, with XDG cache fallback | SQLite, root-relative nodes and file stamps (ADR-0028/0031) |

- JSON/TOML writes are atomic: write a temp file in the same dir, fsync, rename. SQLite uses short
  transactions, WAL, and `VACUUM INTO` for consistent live backups.
- Shelves are saved after every mutation. Settings are saved on change and on quit.
- App and UI state slices (session, last-used shelf, pane layout, waveform) are saved on change
  through the `StateStore` port; the adapter flushes them debounced (about a second of quiet),
  and a clean quit flushes everything (ADR-0035/0036).
- An unreadable or corrupt `shelves.json` is renamed to `*.corrupt-<timestamp>`, an empty store is
  used, and the status line warns. The app still starts.
- A config file that does not parse is left in place: the app starts with default settings, warns,
  and does not save settings that session. Saves update only the settings keys, in place, so the
  `[theme]` table and comments survive (ADR-0010).
- The `[layout]` and `[waveform]` tables belong to the frontend and live in the state file as
  slices saved on change (ADR-0036); an old `[layout]` table in the config file is ignored.
- Unknown fields in TOML are ignored; missing fields fall back to defaults.

Settings keys: `export_root`, `seek_small`, `seek_large`, `scroll_sensitivity`,
`invert_scroll`, `autoplay`, `loop`, `play_next`, `audition_debounce_ms`, `last_root`.

### Filename index persistence

- The root-local database travels with a copied library and uses validated relative paths plus size
  and exact mtime stamps. XDG fallback is keyed by canonical root and is not portable. Interprocess
  writer locks live outside the media root. Unknown, symlinked, corrupt, or newer stores follow the
  quarantine/bypass rules in ADR-0031 rather than overwriting user data.
- Full trees load on the index worker, never the frontend. A `Building` checkpoint resumes its generation
  and counters; `Degraded` retries in a fresh generation without deleting retained subtrees. Status
  reports scan coverage and persistence health independently. Only current `Complete` generations use
  index search; `Building` and `Degraded` keep the visible-browser fallback.
- The browse-root string is not canonicalized in settings, sessions, status, or search reveal. Unix
  paths use raw OS bytes; Windows uses checked UTF-16LE. Tempo facets are persisted in the same
  database (ADR-0032); tags and artwork are not stored.

## 9. Startup and CLI

```
samplebrowser [ROOT] [--export-root DIR] [--config FILE]
```

`--config` replaces the default config path (§8). The `[theme]` table in that file sets the
palette (Catppuccin `latte`, `frappe`, `macchiato`, `mocha`; default `mocha`), the accent colour,
per-colour overrides and the fonts by family name. `docs/config.example.toml` lists every key.

The root is `ROOT`, else `last_root` if it still exists, else `$HOME`. Logging goes through
`env_logger` with a default filter of `samplebrowser=info,sb_=info`. (`RUST_LOG=` empty means
silence, see the user rules.)

## 10. Architecture summary

See `architecture/images/runtime.png` and `crates.png`.

| Crate | Role | Depends on |
|---|---|---|
| `sb-core` | contracts: types, ports, `AppHandle`, `ShelfSet` domain logic, fakes | — |
| `sb-app` | application core / state machine, keymap, seek math, debounce | `sb-core` |
| `sb-egui` | GUI frontend | `sb-core` |
| `sb-library` | `Library` adapter (fs) | `sb-core` |
| `sb-index` | root-local/XDG/volatile snapshot stores, SQLite, locks and migrations | `sb-core` |
| `sb-audio` | `Player` adapter (in-memory decode, ADR-0009) | `sb-core` |
| `sb-analysis` | `Analysis` adapter, pure Rust: registry, staged planner, `FirstListed` policy, facet cache, fan-out | `sb-core` |
| `sb-decode` | shared decode support crate (ADR-0038, amended by ADR-0045): `Engine` over pluggable backends — the pure-Rust symphonia backend and `SymphoniaProbe` (header read → `Properties`) are the built-in ones; further backends implement the `Backend` trait | `sb-core` |
| `sb-analyzer-peaks` | `Analyzer` plugin: waveform min/max buckets, pure Rust | `sb-core` |
| `sb-stores` | `ShelfStore` + `SettingsStore` + `StateStore` adapters (formerly `sb-shelves`) | `sb-core` |
| `sb-export` | `Exporter` adapter | `sb-core` |
| `samplebrowser` | binary, composition root | all |

Rule: **no crate other than `samplebrowser` depends on more than `sb-core`**, except on designated
*support crates* that themselves depend only on `sb-core` (`sb-index` from ADR-0028/0031; `sb-decode` from
ADR-0038; `sb-proc` later, see ADR-0007). Dev-dependencies are excepted. This is what lets each crate be one agent's task and
keeps the UI and the decode/output backends swappable.

### 10.1 Contract sketch (`sb-core`), frozen in Phase 0

This sketch is normative in intent; the initial scaffold may adjust names and signatures, but must
keep the shape. It is the Phase-0 frozen shape: the code in `sb-core` is authoritative where they
differ (Tempo, Background priority, search modals, live input and more have landed since).

```rust
// ---- input ----
pub enum Input { Key(KeyPress), Text(String), Action(Action) }
pub struct KeyPress { pub key: Key, pub mods: Mods }       // Mods { ctrl, shift, alt }
pub enum Key { Char(char), Up, Down, Left, Right, PageUp, PageDown, Home, End,
               Enter, Esc, Tab, Backspace, Delete, Space }
pub enum Pane { Tree, Shelves }
pub enum Action {                       // semantic; keymap output and direct mouse input
    CursorUp, CursorDown, PageUp, PageDown, First, Last,
    Activate, CollapseOrParent, SelectRow { pane: Pane, index: usize },
    TogglePlay, Restart, Stop, ToggleLoop, ToggleAutoplay,
    SeekStep { forward: bool, large: bool },
    SeekToFraction(f32),                // click/drag, 0..=1
    SeekByWidthFraction(f32),           // touchpad pixel delta / waveform width
    SeekLines(f32),                     // wheel notches
    SetPageSize(usize),                 // frontend reports visible rows
    FocusNext, OpenShelfPicker, AddToLastShelf, PickerConfirm, PickerQuickPick(u8),
    Delete, ConfirmYes, ConfirmNo, ExportShelf, Cancel, ToggleHelp, Quit,
}

// ---- output ----
pub struct ViewModel {
    pub root: PathBuf, pub focus: Pane,
    pub tree: ListView<TreeRow>, pub shelves: ListView<ShelfRow>,
    pub now_playing: Option<NowPlaying>,
    pub modal: Option<Modal>, pub help: Option<Vec<(String, String)>>,
    pub status: Option<Status>, pub autoplay: bool, pub looping: bool,
    pub animating: bool,                // the view changes continuously (playhead); redraw rate is the frontend's choice
}
pub struct ListView<T> { pub rows: Vec<T>, pub cursor: Option<usize> }
pub struct TreeRow { pub depth: u16, pub name: String, pub kind: EntryKind,
                     pub expanded: bool, pub loading: bool, pub shelves: Vec<String> }
pub enum ShelfRow { Shelf { name: String, count: usize, expanded: bool, last_used: bool },
                    Member { name: String, missing: bool } }
pub struct NowPlaying { pub path: PathBuf, pub name: String, pub state: PlayState,
                        pub position: Frame, pub frames: Option<u64>, pub sample_rate: Option<u32>,
                        pub properties: Option<AudioProps>,   // one typed field per facet
                        pub peaks: Option<Arc<Peaks>> }
pub enum Modal { ShelfPicker { filter: String, items: Vec<PickerItem>, selected: usize },
                 Confirm { text: String } }
pub struct Status { pub text: String, pub level: Level }   // Info | Warn | Error

pub trait AppHandle {
    fn dispatch(&mut self, input: Input);
    fn tick(&mut self) -> bool;           // drain events, timers, playhead; true = view changed
    fn view(&self) -> &ViewModel;
    fn should_quit(&self) -> bool;
}

// ---- timeline (ADR-0008) ----
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)] pub struct Frame(pub u64);  // source-rate sample frame
pub struct Region { pub start: Frame, pub end: Frame }   // half-open [start, end)
// Frame 0 = first decoded sample after encoder delay/priming. Every Player and Decoder numbers
// frames identically; `conformance` (feature "conformance") holds the fixtures and checks.

// ---- events (ADR-0005) ----
// One queue from all adapters to the core. emit() queues and wakes the frontend in one call,
// never blocks, never fails; per-adapter order is preserved; a no-op after the core is gone.
#[derive(Clone)] pub struct EventSink { /* channel sender + wake slot, internal */ }
impl EventSink { pub fn emit(&self, event: AdapterEvent); }
pub struct EventQueue { /* receiver, owned by sb-app */ }
impl EventQueue { pub fn drain(&self) -> impl Iterator<Item = AdapterEvent> + '_; }
#[derive(Clone)] pub struct WakeSlot { /* settable once the frontend exists */ }
impl WakeSlot { pub fn set(&self, wake: impl Fn() + Send + Sync + 'static); }
pub fn event_channel() -> (EventSink, EventQueue, WakeSlot);   // built by the composition root

// ---- ports (adapters get an EventSink at construction; calls return immediately,
//      except ShelfStore/SettingsStore, which may block briefly) ----
pub trait Library        { fn list(&self, dir: &Path); }
// Player guarantees, whatever the backend (ADR-0008):
// - load() replaces the current file and never reports events for a replaced one;
// - seek(f) is sample-exact, clamps to [0, frames], keeps the play state; after a seek while
//   paused position() == Some(f); the newest of several pending seeks wins;
// - position() is cheap and non-blocking; while playing it is the audible frame,
//   latency-compensated (approximate, for the playhead);
// - set_loop(Some(r)) loops r gaplessly (end-1 → start, no gap, click or dropped frame), applied
//   without interrupting playback; None = play to the end, then PlaybackEnded.
// Events: Loaded { frames, sample_rate }, PlaybackEnded, PlayerError.
pub trait Player         { fn load(&mut self, path: &Path, play: bool); fn play(&mut self);
                           fn pause(&mut self); fn stop(&mut self); fn seek(&mut self, to: Frame);
                           fn set_loop(&mut self, region: Option<Region>);
                           fn position(&self) -> Option<Frame>; }
pub trait Analysis       { fn request(&self, path: &Path, kinds: &[FacetKind], priority: Priority);
                           fn cancel_background(&self); }   // Interactive: latest request wins
pub trait Exporter       { fn export(&self, job: ExportJob); }   // ExportJob { shelf, items: Vec<ShelfItem>, target_dir }; MVP copies whole files
pub trait ShelfStore     { fn load(&self) -> Result<ShelfSet, StoreError>; fn save(&self, s: &ShelfSet) -> Result<(), StoreError>; }
pub trait SettingsStore  { fn load(&self) -> Result<Settings, StoreError>; fn save(&self, s: &Settings) -> Result<(), StoreError>; }
pub trait Clock          { fn now(&self) -> Instant; }

pub enum AdapterEvent {
    DirListed { dir: PathBuf, result: Result<Vec<DirEntry>, String> },
    Loaded { path: PathBuf, frames: Option<u64>, sample_rate: u32 },
    PlaybackEnded { path: PathBuf }, PlayerError { path: PathBuf, message: String },
    FacetReady { path: PathBuf, value: FacetValue, provenance: Provenance },
    FacetFailed { path: PathBuf, kind: FacetKind, message: String },
    ExportProgress { shelf: String, done: usize, total: usize },
    ExportDone { shelf: String, report: ExportReport },
}

// ---- analysis: facets and provider roles (ADR-0006, ADR-0007) ----
pub enum FacetKind  { Peaks, Properties }                 // Tempo landed (ADR-0012); Key, Class backlog
pub enum FacetValue { Peaks(Arc<Peaks>), Properties(AudioProps) }   // each delivered with Provenance
pub struct Provenance { pub provider: String, pub version: String, pub confidence: Option<f32> }
pub enum Priority   { Interactive, Background }           // Background landed (ADR-0032)
pub struct Peaks { pub min: Vec<f32>, pub max: Vec<f32>, pub frames: u64 } // -1..=1, mono; bucket i covers frames [i*frames/len, (i+1)*frames/len)
pub struct AudioProps { pub sample_rate: u32, pub channels: u16, pub bit_depth: Option<u16>,
                        pub frames: Option<u64>, pub codec: String }  // codec: normalised short name (wav, aiff, flac, mp3, vorbis, opus, aac, alac)
pub struct AudioSpec { pub rate: Option<u32>, pub channels: Channels }  // None = native; Channels: Mono | Native

pub struct ProviderInfo { pub id: String, pub version: String,       // version goes into cache keys
                          pub produces: Vec<FacetKind>, pub cost: Cost } // Cheap | Moderate | Expensive
#[derive(Clone)] pub struct CancelToken(Arc<AtomicBool>);

// Source: file → raw interleaved f32 PCM, one stream per requested AudioSpec.
pub trait BlockSink { fn begin(&mut self, props: &AudioProps); fn block(&mut self, spec: usize, data: &[f32]); }
pub trait Decoder: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn can_decode(&self, path: &Path) -> bool;            // cheap: extension / magic sniff
    fn decode(&self, path: &Path, specs: &[AudioSpec], range: Option<Region>,  // None = whole file
              sink: &mut dyn BlockSink, cancel: &CancelToken) -> Result<AudioProps, DecodeError>;
    // blocks arrive in order from range.start (or frame 0); frame numbering per ADR-0008
}
// Filter: PCM → facet. Pure DSP, no backend dependencies.
pub trait Analyzer: Send {
    fn kind(&self) -> FacetKind;
    fn version(&self) -> u32;
    fn input(&self) -> AudioSpec;
    fn begin(&mut self, props: &AudioProps);              // props.sample_rate = source rate
    fn process(&mut self, block: &[f32]);                 // interleaved per AudioSpec
    // positions in results (onsets, beats, loop candidates) are source frames
    fn finish(&mut self) -> Result<FacetValue, String>;
}
pub trait AnalyzerFactory: Send + Sync { fn info(&self) -> ProviderInfo; fn create(&self) -> Box<dyn Analyzer>; }
// Whole-file tool: path → facets (probes, name parsers, CLI tools).
pub trait FileAnalyzer: Send + Sync {
    fn info(&self) -> ProviderInfo;
    fn analyze(&self, path: &Path, cancel: &CancelToken) -> Result<Vec<FacetValue>, String>;
}
// Which providers run, per facet and stage, given what is known so far. Default: FirstListed;
// the composition root uses AllListed for Tempo (ADR-0012).
pub struct Candidate<'a> { pub info: &'a ProviderInfo, pub failed: bool }
pub trait SelectionPolicy: Send + Sync {
    fn uses_known(&self) -> bool;                         // false → planner need not wait between stages
    fn select(&self, kind: FacetKind, candidates: &[Candidate], known: &[FacetValue]) -> Vec<String>;
}

// ---- domain (pure, in sb-core so both sb-app and sb-stores share it) ----
pub struct ShelfItem { pub path: PathBuf, pub region: Option<Region> }   // region: None in the MVP
pub struct ShelfSet { /* shelves in display order */ }
// create, delete, add(shelf, item) -> Added|AlreadyPresent, remove, find_case_insensitive, shelves_of(path)
pub struct Settings { /* §8 keys, with defaults */ }

// ---- fakes (feature "fakes") ----
// FakeLibrary (in-memory tree), FakePlayer (records calls incl. set_loop, scripted position),
// FakeAnalysis (records requests, scripted facets), FakeDecoder (generated sine/silence,
// scripted failures), FakeFileAnalyzer, FakeExporter, MemShelfStore, MemSettingsStore, ManualClock,
// DemoApp: AppHandle with a canned ViewModel that reacts to a few inputs (for frontend work).
```

## 11. Quality bar

- `make check` = `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`.
- `sb-app` is tested entirely against fakes and `ManualClock`: navigation, debounce, seek
  math, picker, shelf flows, export events, persistence calls.
- Analyzers are tested on synthetic sample blocks with no backend involved. The analysis
  engine (planner, policy, fallback, cancellation, cache) is tested with fake decoders and
  analyzers, with no backend involved.
- Every `Player` and `Decoder` implementation passes the `sb-core` conformance kit (ADR-0008):
  impulse-at-frame-N fixtures for exact seeks and decoded positions, and a bit-exact gapless loop
  check for players (lossless formats; lossy formats documented per backend).
- The audio adapters have integration tests on generated WAV fixtures (`hound` dev-dependency,
  no binary files committed), rendering into the headless fake engine's capture
  (`SB_AUDIO_OUTPUT=fake`), so they run headless and in CI.
- Performance targets (manual check): auditioning starts within 50 ms after the
  debounce for local WAV; expanding a directory with 10k entries doesn't stall the UI; peaks for
  a 10 s WAV arrive within 150 ms; properties within 30 ms.

## 12. Acceptance (MVP done)

With the mouse untouched, the user can: open a nested library, walk 50 files in a row
hearing each, seek within one by small and large steps, add files to two different shelves
(creating one inline), remove one, export both shelves, and find flat copies on disk with
clash suffixes. A looped drum loop repeats without an audible gap. With the touchpad, a two-finger swipe over the waveform scrubs smoothly, and a
click jumps to a position. After a restart, shelves, the last-used shelf and the root are restored.

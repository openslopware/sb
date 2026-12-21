# samplebrowser — MVP task breakdown

Spec: [mvp-spec.md](mvp-spec.md). Architecture: `architecture/` (ADR-0001…0008).

```
Phase 0 (1 agent, blocking)   T0 workspace + sb-core contracts + fakes
                                   │
Phase 1 (9 agents, parallel)  T1 library │ T2 audio │ T3a analysis engine │ T3b peaks analyzer
                              T3c gst decoder │ T4 shelves │ T5 export │ T6 app │ T7 egui
                                   │
Phase 2 (1 agent)             T8 composition root, end-to-end, acceptance
```

## Rules for every Phase 1 agent

- **Own only your crate directory.** Do not edit `sb-core`, the root `Cargo.toml`, or another crate.
  If a contract is missing or wrong, stop and write the need into `docs/contract-requests.md`
  (crate, what, why). The coordinator batches these into an `sb-core` change.
- Code against `sb-core` traits and its `fakes` feature only. Never depend on a sibling crate.
- Use your own target dir to avoid cargo lock contention when sharing one working tree:
  `CARGO_TARGET_DIR=target/<task-id>`.
- External dependencies are pre-declared by T0 in `[workspace.dependencies]` and in your crate's
  `Cargo.toml`. If you need another one, add it to your crate only, as `foo = "=1.2.3"`
  with an exact version, and note it in your handoff. T8 folds it into the workspace.
- Done = `cargo clippy -p <crate> --all-targets -- -D warnings` and `cargo test -p <crate>` are
  green, the public API has doc comments where the contract is non-obvious, and a short
  handoff note is in `crates/<crate>/HANDOFF.md` (what's done, known gaps, deviations).
- TDD: tests first for logic (`sb-app`, `sb-export` naming, `ShelfSet`, sort order).

---

## T0: workspace scaffold and `sb-core` contracts (Phase 0, blocking)

**Owns:** root `Cargo.toml`, `Makefile`, `rust-toolchain.toml`, `CLAUDE.md`, `crates/*/Cargo.toml`
+ stub `lib.rs` of every crate, `crates/sb-core/**`.

- Cargo workspace (edition 2024, resolver 3) with crates under `crates/`: `sb-core`, `sb-app`,
  `sb-egui`, `sb-library`, `sb-audio`, `sb-analysis`, `sb-decode-gst`, `sb-analyzer-peaks`,
  `sb-shelves`, `sb-export`, `samplebrowser`.
  Every crate compiles as a stub, so Phase 1 agents never touch workspace files.
- `[workspace.dependencies]` pre-declares: `crossbeam-channel`, `log`, `env_logger`, `thiserror`,
  `serde`, `serde_json`, `toml`, `directories` (XDG), `gstreamer`, `gstreamer-app`,
  `gstreamer-audio`, `gstreamer-pbutils` (Discoverer), `eframe`/`egui`, `clap`, `lru`, `natord`, `hound` (dev), `tempfile` (dev).
  Each crate's `Cargo.toml` lists what it is expected to use. Generate `Cargo.lock`.
- `sb-core`: every type and trait from spec §10.1; `ShelfSet` domain logic with full unit
  tests (§7: uniqueness, case-insensitive lookup, ordering, no duplicate members, last-used);
  `Settings` with defaults and the `seek_small`/`seek_large` value type (percent | seconds,
  parsing and serde); `SeekStep::resolve(frames, sample_rate) -> u64` (frames, round to nearest,
  20 ms floor).
- Timeline types `Frame`, `Region` and `ShelfItem` (ADR-0008); `EventSink` / `EventQueue` /
  `WakeSlot` and `event_channel()` with the ADR-0005 guarantees (unit tests: order per sender,
  wake on every emit, wake before `set` is a no-op, emit after the queue is dropped is a no-op).
- `conformance` feature (ADR-0008): fixture generators (single-sample impulse at frame N; WAV and
  AIFF via `hound`/own writer, FLAC/MP3/Ogg when an encoder is available, skipped otherwise) and
  reusable check functions `check_decoder(&dyn Decoder)` and `check_player(make: impl Fn(..) ->
  Box<dyn Player>, capture: ...)`: exact frame of the impulse after decode and after seek; range
  decode starts at `range.start`; a gapless loop of a known region repeats bit-exactly (lossless).
  The player check needs a way to capture output: define a small `CaptureOutput` hook that
  player adapters can expose for tests (behind their own test feature).
- Facet model, `Provenance` and the provider roles (`Decoder`, `BlockSink`, `Analyzer`,
  `AnalyzerFactory`, `FileAnalyzer`, `SelectionPolicy`, `CancelToken`) per spec §10.1 /
  ADR-0006/0007, plus test helpers to drive an
  `Analyzer` with a generated signal (sine, silence, noise) in fixed-size blocks.
- `fakes` feature: `FakeLibrary`, `FakePlayer`, `FakeAnalysis`, `FakeDecoder`, `FakeFileAnalyzer`,
  `FakeExporter`, `MemShelfStore`,
  `MemSettingsStore`, `ManualClock`, and `DemoApp` (an `AppHandle` with a believable canned
  ViewModel — tree rows, two shelves, a playing file with synthetic peaks, an open picker
  toggled by `s` — so T7 can build the full UI without T6).
- `Makefile`: `check` (fmt --check, clippy -D warnings, test), `fix`, `run`.
- Repo `CLAUDE.md`: crate ownership rule, the dependency rule (only the binary depends on more
  than `sb-core`), the contract-request process, and the `make check` gate.

**Acceptance:** `make check` is green; `cargo doc -p sb-core` reads as a complete contract;
the T1–T7 agents can start without asking questions.

---

## T1: `sb-library`, filesystem `Library` adapter

**Owns:** `crates/sb-library/**` · **Depends:** T0

- `FsLibrary::new(sink: EventSink)`, with one worker thread fed by a channel. `list(dir)` enqueues and
  returns; the worker emits `DirListed`.
- Filter by spec §2 (extensions, hidden, no symlinked dirs); dirs first, natural case-insensitive
  sort; per-entry I/O errors are skipped, a whole-dir error becomes `Err(message)`.
- A request for a dir that is already queued is deduplicated.

**Tests:** temp-dir fixtures for filter, sort (`kick2` < `kick10`), hidden entries, symlinks,
unreadable dirs, and 10k entries (time budget asserted loosely).

---

## T2: `sb-audio`, GStreamer `Player` adapter

**Owns:** `crates/sb-audio/**` · **Depends:** T0

- Superseded by ADR-0009 during T2: the player decodes into memory and feeds its own output
  pipeline. Original sketch: a single `playbin3`; `video-sink` set to `fakesink`; the audio sink comes from `SB_AUDIO_SINK`
  (default `autoaudiosink`). `GstPlayer::new(sink: EventSink)`. `load` goes READY → set `uri` →
  PAUSED/PLAYING; a bus watch on its own thread emits `Loaded{frames, sample_rate}`,
  `PlaybackEnded` (on EOS), `PlayerError`. Map every GStreamer concept onto the `Player`
  guarantees in `sb-core` (ADR-0008); none of it crosses the crate boundary.
- Frames ↔ GStreamer time without drift (round to nearest, at the source rate). `seek` is
  sample-exact (`FLUSH | ACCURATE`); a seek issued while another is in flight is coalesced
  (newest wins, applied on async-done). `position()` is a cheap query, compensated for sink latency
  while playing.
- **Gapless looping** via `set_loop(Some(region))`: segment seeks (`SEGMENT` flag, re-armed on
  `segment-done`) or an equivalent mechanism, applied without interrupting playback; `None` returns
  to play-to-end. This is the hardest part of the task: prototype it first.
- Seeks while paused or before preroll are applied once prerolled.
- Rapid `load` calls (cursor scrolling) are safe: stale bus messages for a previous URI are dropped.

**Tests** (with `SB_AUDIO_SINK=fakesink`, `hound`-generated WAVs): the `sb-core` conformance
`check_player` passes (exact seek, gapless loop bit-exact via a capture appsink); load → Loaded
with the correct frame count; `PlaybackEnded` emitted without loop and never with loop; a load
storm of 50 files ends with only the last one playing; a corrupt file → `PlayerError`, no panic.

---

## T3a: `sb-analysis`, analysis engine (pure Rust)

**Owns:** `crates/sb-analysis/**` · **Depends:** T0 · see ADR-0006, ADR-0007

- `Engine::new(sink: EventSink, registry: Registry, policy: Arc<dyn SelectionPolicy>)` implements the
  `Analysis` port. `Registry` holds decoders, analyzer factories, file analyzers and a per-`FacetKind`
  ordered provider list; it fails loudly when a list names an unregistered provider.
- `FirstListed` policy (first non-failed candidate, `uses_known() == false`).
- Worker thread with an Interactive lane: a new request supersedes in-flight and queued ones
  (cancels through `CancelToken`), except one identical to the request in flight. Background
  priority is accepted but queued behind Interactive (no library indexing yet).
- Staged planner per request: cache → stage 1 cheap file analyzers → stage 2 one `decode` call
  with the `AudioSpec`s of all selected stream analyzers (first decoder whose `can_decode` is true,
  then the next on failure) → stage 3 expensive file analyzers. Re-ask the policy for a facet whose
  provider failed. Start stage 2 without waiting for stage 1 when `!policy.uses_known()`.
- Facet cache: an LRU (256 files) keyed by path + size + mtime + provider id + version, behind an
  internal trait so a SQLite store can replace it later.
- Emit `FacetReady` with `Provenance` as soon as each facet is known, and `FacetFailed` when every
  candidate has failed.

**Tests** (fakes only, no GStreamer): one decode serves two analyzers with different specs;
fallback to the second decoder; fallback to the second provider in a list; cancellation (A then
B → only B reported, A's decode cancelled); cache hit runs no provider; provider version bump
misses the cache; a misconfigured registry is rejected; a policy that uses `known` sees stage-1
facets before stage 2.

---

## T3c: `sb-decode-gst`, GStreamer `Decoder` and properties probe

**Owns:** `crates/sb-decode-gst/**` · **Depends:** T0

- `GstDecoder: Decoder`: `uridecodebin ! tee`, one `queue ! audioconvert ! audioresample !
  capsfilter(F32LE, rate/channels per spec) ! appsink` branch per requested `AudioSpec`; pushes
  blocks into the `BlockSink` with the spec index; checks the `CancelToken` between buffers and
  tears the pipeline down on cancel; `can_decode` by extension. Honour `range` (seek to
  `range.start`, stop at `range.end`, or decode from 0 and drop frames outside); frame numbering
  per ADR-0008 (priming removed).
- `GstProbe: FileAnalyzer` (cost `Cheap`, produces `Properties`) via Discoverer with a short
  timeout; map caps to the normalised `codec` names from `sb-core`.
- `gst::init()` is idempotent; no global state beyond that.

**Tests** (`hound`-generated WAVs, headless): the `sb-core` conformance `check_decoder` passes;
Properties for mono 16-bit, stereo 24-bit and 48 kHz;
sample counts per spec equal `rate × seconds` for native and resampled specs; two specs from one
decode; cancel mid-file stops promptly; a corrupt file → `DecodeError`, no panic.

---

## T3b: `sb-analyzer-peaks`, waveform `Analyzer`

**Owns:** `crates/sb-analyzer-peaks/**` · **Depends:** T0

- `PeaksAnalyzerFactory { buckets }` → `Analyzer` with input `AudioSpec { rate: None, channels:
  Mono }`. Streaming min/max reduction into `buckets` columns. The total length is unknown up
  front: use `AudioProps.frames` from `begin` when present, otherwise accumulate at a fine
  resolution and downsample in `finish`.
- Output `FacetValue::Peaks` with `frames` = the counted source frames (convert if the input was
  resampled).

**Tests** (pure Rust, via the sb-core signal helpers): a sine → peaks ≈ ±amplitude in every
bucket; silence → zeros; files shorter than `buckets` samples; a wrong frame-count hint is still
correct (accumulation fallback); block-size independence (results identical for block sizes 1,
64 and 4096).

---

## T4: `sb-shelves`, `ShelfStore` + `SettingsStore` adapters

**Owns:** `crates/sb-shelves/**` · **Depends:** T0

- `JsonShelfStore` at `$XDG_DATA_HOME/samplebrowser/shelves.json` (`version: 1`) and
  `TomlSettingsStore` at `$XDG_CONFIG_HOME/samplebrowser/config.toml`. Constructors also take an
  explicit path, for tests.
- Atomic write (temp in the same dir, fsync, rename); creates the parent dirs.
- A corrupt file is renamed to `*.corrupt-<unix-ts>` and `Err(StoreError::Corrupt{backup})` is
  returned. An absent file → `Ok(empty / defaults)`.
- TOML: unknown keys ignored, missing keys defaulted.

**Tests:** round trip; atomicity (the old file survives a simulated failed write); the corrupt-file
path; forward-compatible TOML.

---

## T5: `sb-export`, `Exporter` adapter

**Owns:** `crates/sb-export/**` · **Depends:** T0

- A pure `plan(items: &[ShelfItem]) -> Vec<(PathBuf, String)>` implementing the §7 naming (`x.wav`,
  `x-2.wav`, …; suffix before the extension; no-extension files; dotfiles) and
  `sanitise_shelf_name`.
- `FsExporter::new(sink: EventSink)`: a worker thread executes `ExportJob`s (MVP: whole-file copies;
  items with a `region` are rejected as unsupported); skip when the target exists
  with the same size; overwrite when the size differs; collect per-file failures; emit
  `ExportProgress` (throttled to ≤ 20/s) and `ExportDone{report}`.

**Tests:** plan determinism and clash cases (table-driven); idempotent re-export (second run is
all skipped); missing source reported, export continues; the target dir is created.

---

## T6: `sb-app`, application core (critical path, largest task)

**Owns:** `crates/sb-app/**` · **Depends:** T0

- `App::new(ports: Ports, settings, shelves, root, queue: EventQueue)` implements `AppHandle` (ADR-0005).
- **Tree model:** a flattened visible-rows list over a lazily expanded tree; expand → `Library::list`
  with a `loading` row state; cursor stability when rows are inserted above it; parent jump;
  PageUp/PageDown using the frontend's `SetPageSize`.
- **Keymap:** a context-aware table (global / Tree / Shelves / Picker / Confirm / Help) from
  `KeyPress` to `Action`, per spec §4, also feeding the help overlay. Keep it a data table so it
  can become configurable.
- **Audition:** 80 ms debounce on `Clock`; load and peaks request on expiry; skip for directories.
- **Transport and seek:** spec §5 math in frames (steps, fraction, width fraction × sensitivity ×
  invert, wheel lines; round to nearest); clamping; the loop toggle calls `Player::set_loop` with
  the whole file (`Region { 0, frames }`) or `None`, re-applied after each `load`, and never
  emulates looping by seeking; on debounce expiry request
  `[Properties, Peaks]` at Interactive priority and map `FacetReady` into `NowPlaying` (facets for
  a path other than the current file are ignored); the playhead from `Player::position` in `tick`;
  `animating` while playing.
- **Shelves:** the picker (filter, new shelf entry, Ctrl+1…9 quick pick, last-used preselect),
  `AddToLastShelf` (when no shelf exists → open the picker), the Shelves pane (expand, member
  audition, delete with confirmation), save via `ShelfStore` after each mutation, error → status.
- **Export:** `ExportShelf` → `Exporter::export` with the target dir from settings; progress and
  report → status line.
- **Settings:** toggles persist via `SettingsStore`; `last_root` is saved.

**Tests:** all of the above against fakes with `ManualClock`. Required scenarios: holding Down
across 20 files issues exactly one `load`; loop toggle → `set_loop` calls; seek math table in frames (percent, seconds, floor, clamp, scroll
fractions, inversion); picker create-and-add; idempotent add; export status flow; a corrupt
store at startup → warning status.

---

## T7: `sb-egui`, GUI frontend

**Owns:** `crates/sb-egui/**` · **Depends:** T0 (develops against `DemoApp`)

- `pub fn run(app: Box<dyn AppHandle>, wake: WakeSlot) -> eframe::Result`: an eframe app. On
  startup `wake.set(move || ctx.request_repaint())`; each frame: `tick()`, render `view()`,
  translate input. The redraw strategy is this crate's choice: repaint on wake-ups, and at the
  display rate while `view().animating`.
- Rendering: the tree pane (virtualised rows, indentation, expand markers, shelf badges, cursor
  kept in view), the shelves pane, the transport bar, the waveform painter (min/max columns,
  playhead, a loading placeholder), the stream properties in the transport bar, the status line, the modals (picker, confirm, help).
- Input mapping: egui keys → `KeyPress` (consume them so egui widgets don't steal arrows or
  Tab); text input only while the picker is open; waveform click and drag → `SeekToFraction`;
  `MouseWheel` with `unit == Point` → `SeekByWidthFraction(delta/width)`, `unit == Line` →
  `SeekLines`; clicking a row → `SelectRow`; double-click → `Activate`; report visible rows via
  `SetPageSize`.
- `examples/demo.rs` runs the UI on `DemoApp`.

**Tests:** pure input-translation functions are unit tested (key mapping, scroll unit handling);
the UI is checked manually through the demo. Verify on Wayland that a touchpad produces point deltas.

---

## T8: `samplebrowser` binary, composition root and acceptance (Phase 2)

**Owns:** `crates/samplebrowser/**`, workspace `Cargo.toml` changes, `docs/` updates · **Depends:** T1–T7

- CLI (clap) per spec §9; `env_logger` with `default_filter_or`; `gst::init()` once; build the
  `event_channel()` → `EventSink` to every adapter, `EventQueue` to `App`, `WakeSlot` to the frontend; build the analysis `Registry` (`GstDecoder`, `GstProbe`,
  `PeaksAnalyzerFactory`; lists `Properties: [gst-probe]`, `Peaks: [peaks]`) with `FirstListed`; load the stores (corrupt → warning status, still start);
  construct `App`; `sb_egui::run`.
- Fold any per-crate extra dependencies into `[workspace.dependencies]`; resolve
  `docs/contract-requests.md`.
- End-to-end smoke test: real adapters (fakesink) + the `sb-app` core driven by scripted
  `Input`s over a generated fixture tree → shelve → export → assert the files on disk.
- Run the spec §11 performance checks and the §12 acceptance walk-through manually; record the
  results in `docs/acceptance.md`.
- Flip the ADRs and model to `accepted` where the implementation confirms them; re-export the views.

---

## Post-MVP backlog (not scheduled)

`sb-tui` (ratatui) frontend · `/` fuzzy filter across the tree · drag a file from the tree to a DAW
· ADR-0006 follow-ups: Background lane + library indexer (recursive walk in `sb-library`), SQLite
metadata index, `sb-analyzer-key`, `sb-analyzer-class`, filter/sort by BPM and
key · ADR-0007 follow-ups: `sb-proc` + `sb-tool-*` CLI wrappers, key parsing in `sb-extract-filename`, tag
extraction, `sb-decode-symphonia`, a smarter `SelectionPolicy` driven by earlier facets,
`[analysis]` registry wiring in `config.toml`, a `samplebrowser analyze` subcommand emitting JSON
lines · rebindable keymap from config · shelf rename · multiple roots ·
favourites/ratings · ADR-0008 follow-ups: loop-point and region editing (zoomed waveform with
range peaks, frame-nudge keys), region/loop export via `Decoder(range)` → `Encoder`
(`sb-encode-wav` with `smpl` loop chunk), shelf items with regions.

### Architectural debt

- **`sb-shelves` owns more than shelves.** It implements `ShelfStore`, but also `SettingsStore`
  (`config.toml`, including `[layout]`) and, from ADR-0016, `SessionStore` (`state.toml`). Move
  settings and session persistence into their own adapter crate(s) so `sb-shelves` manages only
  shelves; the shared atomic-write and `toml_edit` merge helpers move with them. Needs an ADR;
  touches the composition root, the model and the ADR references.

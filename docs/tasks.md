# samplebrowser — MVP task breakdown

Spec: [mvp-spec.md](mvp-spec.md). Architecture: `architecture/` (ADR-0001…0008).

> **Historical plan.** The phases below are done. Note (ADR-0045, 2026-12-27): GStreamer was
> removed from the workspace entirely — the GStreamer parts of the T0 dependency list, T2
> (`GstPlayer`), T3c (Gst backend/`GstProbe`) and T8 (`gst::init()`, `GstProbe` wiring)
> descriptions below are retracted history. What shipped instead: the pure-Rust symphonia
> backend and probe in `sb-decode` (ADR-0038 phase 2), the PipeWire output engine and the
> fake headless engine in `sb-audio` (ADR-0039), and the player adapter renamed
> `GstPlayer` → `AudioPlayer` (ADR-0045).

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
  `sb-egui`, `sb-library`, `sb-audio`, `sb-analysis`, `sb-decode`, `sb-analyzer-peaks`,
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

## T3c: `sb-decode`, GStreamer `Decoder` and properties probe (renamed from `sb-decode-gst` by ADR-0038)

**Owns:** `crates/sb-decode/**` · **Depends:** T0

- `Engine` (Gst backend): `Decoder`: `uridecodebin ! tee`, one `queue ! audioconvert ! audioresample !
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
  `event_channel()` → `EventSink` to every adapter, `EventQueue` to `App`, `WakeSlot` to the frontend; build the analysis `Registry` (`sb-decode` `Engine`, `GstProbe`,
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

## Library index implementation (ADR-0027…0029)

The first vertical slice is T9–T13: a responsive, volatile filename index with status reporting.
It excludes SQLite/root writes, global search UI, metadata extraction/analysis, filesystem watching,
multi-writer merging, cross-restart resume, and directory-symlink behavior changes. T14–T16 are
follow-on slices. **T15 supersedes T13/T14's temporary no-root-writes and volatile-only limits for
filename snapshots**; those sections remain below as historical acceptance records. Persistent tempo
facets are T16; other metadata remains later. File contract requests before each `sb-core` change;
crate ownership rules apply.

### T9: core scan/status contracts and fakes

**Owns:** `crates/sb-core/**`, `docs/contract-requests.md` · **Depends:** none · **Blocking**

- File the T9 contract requests, then add non-blocking `Library::scan(root)`, returning whether the
  scan was accepted, and index progress events carrying root, generation, directory/file/error counts, and `Building`/`Complete`/`Degraded`
  coverage. Document the approximately 4 Hz bound, no per-file/per-error events, and degraded summary
  counts so the unbounded event queue cannot be flooded by a scan.
- Add a dedicated `ViewModel` index-status field, separate from transient `Status`. Model the full
  persistence-health enum now (`Volatile`, `RootLocal`, `XdgFallback`, `Locked`, `Unavailable`); the
  first slice always reports `Volatile`.
- Keep `DirListed` unchanged. Generations, revisions, and urgent observations are adapter-internal.
  Every actual directory read produces an observation; deduplicated calls do not invent fresh ones.
- Make `FakeLibrary` script list/scan gates, request logs, progress, generations, and degraded outcomes.
  `DemoApp` must exhibit every scan/persistence state so T12 can proceed without T11.

**Acceptance:** contract documentation is complete, all implementors/fakes compile, `make check` is
green, and no filesystem/SQLite worker lives in `sb-core`.

### T10: two-worker volatile filename index

**Owns:** `crates/sb-library/**` · **Depends:** T9

- Split the current FIFO into independent interactive and index workers. Share classification,
  filtering, and natural sorting; use iterative BFS and an arena keyed by raw relative `OsStr`
  components, with display/search names separate and a raw-name tie-break before `DirEntry` creation.
- Assign scan generations and per-directory revisions when reads start. Forward actual urgent reads
  to the index worker; duplicate startup reads are allowed and deduplication is best-effort only.
- Keep working/publication storage adapter-private and volatile. Publish an active snapshot only
  after zero directory/per-entry errors; `Degraded` retains previous active/working nodes in this
  process. Process exit restart-from-zero is a documented first-slice limit, not a checkpoint claim.
- Throttle progress to approximately 4 Hz, never emit per-file events, document and implement
  cooperative drop/cancellation at directory/transaction boundaries, and throttle scanning during
  urgent I/O.

**Tests:** inject directory-reader gates and prove liveness in both directions (timeouts only detect
deadlock); use `ManualClock` for event counts; script reverse-completion revisions; check filter/order
parity including non-UTF-8 names, empty directories, symlinks, special files, and explicit index-path
exclusion; test degraded summaries and drop/gate/join cancellation. No automated frame-time bound.

### T11: startup and scan-state handling

**Owns:** `crates/sb-app/**` · **Depends:** T9 · **Can run parallel with T10**

- Call `scan(root)` once in `App::new`, then make the existing urgent root/restored-directory calls.
- Handle index status independently of transient `Status`; ignore stale generations. Scan events must
  not set tree `Loading` or alter expansion, cursor, restore, session, audition, or analysis.

**Tests:** startup request count/order, restore with a scan in flight, user cursor movement winning,
transient errors coexisting with scan status, and stale-event rejection.

### T12: status-bar rendering

**Owns:** `crates/sb-egui/**` · **Depends:** T9 · **Can run parallel with T10/T11**

- Render scan coverage and persistence health without displacing flags or the search prompt. Show
  counts rather than invented percentages and truncate long summaries.

**Tests:** headless rendering for every state, long text, search-prompt precedence, and independence
from transient messages.

### T13: composition and first-slice acceptance

**Owns:** `crates/samplebrowser/**`, workspace changes, `docs/acceptance.md` · **Depends:** T10–T12

- Wire `FsLibrary` with its volatile index and resolve the T9 contract requests/workspace changes.
- Keep deterministic blocked-worker proofs in T10/T11 rather than adding a production hook solely for
  this task. Verify real wiring/status with a generated fixture and record release-mode large-library
  responsiveness/memory in `docs/acceptance.md`.

**Acceptance:** the real app starts, renders root, and opens nested directories during a scan; existing
tree/restore/playback tests and `make check` remain green; no `.samplebrowser` or other root writes occur.

> **T15 supersession:** the no-root-writes rule was deliberate for T13 only. T15 adds the app-owned
> `.samplebrowser/index.sqlite` and its sidecars; current tests exclude that exact directory from media
> snapshots and verify collision safety rather than asserting its absence.

### T14: whole-library filename search (ADR-0029)

**Owns:** split into coordinator contract, `sb-library`, `sb-app`, and `sb-egui` tasks · **Depends:** T13

- ADR-0030 fixes the binding: `h` is hold only, Backspace owns collapse/parent in both panes, `f`
  inherits the current visible-row prompt/highlighting (true filtering is later), and new `/` opens
  whole-library search. `n`/`N` follows the most recently confirmed kind; combining both is later.
- Issue index queries on confirmation, not on every draft keystroke, so Escape preserves the previous
  confirmed search. When current scan state is `Building` or `Degraded`, use the existing synchronous browser-state
  search. Only `Complete` uses asynchronous, latest-wins index queries with bounded results, query id,
  and completed generation. An older published Complete snapshot is not used during a non-Complete scan.
- Starting a rescan switches to browser state immediately and invalidates in-flight index queries.
  Index hits are revealed through urgent ancestor listings before moving the cursor; vanished hits do
  not move to a nonexistent row. No partial-index coverage enum is needed.

**Tests:** source switching in both directions, rescan invalidation, query storms, bounded results,
ancestor reveal, vanished/stale hits, and Unicode matching/highlight ranges.

**Acceptance:** the real-composition search/rescan test and all four end-to-end tests pass, the
50,001-file release search measurement is recorded in `docs/acceptance.md`, independent review found
no remaining blocking/medium issues in the final navigation fixes, and
`CARGO_TARGET_DIR=target/t14 make check` passes.

> **T15 supersession:** T14's unchanged-media-root assertion predates persistent snapshots. The current
> composition expects the root-local database and preserves the original browse-root alias for search;
> only the app-owned `.samplebrowser` directory is excluded from media comparisons.

### T15: persistent snapshots and fallback

**Owns:** coordinator scaffold, then `crates/sb-index/**`, then composition · **Depends:** T13 · **Can run parallel with T14**

- Coordinator first adds the workspace member, stub crate, and exact SQLite dependency. File and land
  the `IndexSnapshotStore` contract with memory fakes just in time. The binary injects `sb-core`
  traits; no sibling dependencies are introduced.
- Refactor T10's adapter-private storage onto that SPI and rewire composition. Provide root-local
  relative-path SQLite as primary, canonical-root-keyed XDG fallback with relative nodes, and a
  production volatile store in `sb-index` as last resort. Canonicalize roots without breaking existing session keys: migrate them or
  retain the legacy session key while using the canonical root only for indexing.
- Checkpoint nodes, remaining queue, and errors at bounded count/time intervals. Only zero-error scans
  publish `Complete`; cancellation/`Degraded` remains resumable and never deletes old unscanned nodes
  or facets. Handle raw same-OS paths, index-path exclusion/collisions, migrations, corrupt/newer
  schemas, and live-copy backup/checkpoint rules.
- Enforce one writer per canonical root with a lock outside the media root; subsequent processes use
  XDG/memory and report why. SQLite busy disables root-local writes.

**Tests:** this slice owns all cross-restart resume tests (counters, not wall time), plus crash/cancel
recovery, degraded retry/no deletion, relocation/raw names, read-only/collision/corrupt/newer stores,
second-writer behavior, version invalidation, and backup consistency. Loaded-search coverage is the
sb-library fake-store state matrix for latest-wins/bounds/Unicode/stale identities, plus real SQLite
Building/Degraded resume searches and process-restart ancestor reveal; the full T14 frontend and
source-switching matrix is not rerun against SQLite.

**Implementation notes:**

- The primary is `<root>/.samplebrowser/index.sqlite`; XDG fallback lives below
  `<cache>/samplebrowser/index/samplebrowser-index/<root-hash>.sqlite`. Writer locks are outside the
  media root, normally below the state directory. The original browse-root bytes remain in app state,
  settings, sessions, status events, and search paths; only persistence identity is canonicalized.
- `Building` checkpoints resume the same generation with working+retained trees, queue/set state, and
  counters. `Degraded` checkpoints retry in a fresh generation. Retained nodes are merged before both
  outcomes using authoritative directory state. Checkpoints are bounded to 256 reads or 1 second and
  are best-effort on cooperative cancellation, including the in-flight directory at the queue front.
- Generation floors are monotonic per selected store, not distributed across root-local and XDG.
  Missing/older floors are reconciled from active/checkpoint state; stale replacement writes are
  no-ops. Equal-generation replacement is allowed only for a matching unpublished `Building`
  checkpoint, never after `Complete` or terminal `Degraded` state. Runtime store corruption reports
  `Unavailable` and fails over without losing the in-memory Complete snapshot.
- Existing DBs without WAL/SHM recovery state are probed read-only before write/migration/WAL setup.
  Any WAL/SHM sidecar is bypassed before probing because SQLite can create/update SHM even for a
  read-only WAL open; hot-journal probe failure likewise falls back without write recovery. Symlinked
  index paths and sidecars are bypassed with `NOFOLLOW` opens; unknown/newer stores are not overwritten.
  Raw path aliases are rejected. Unix uses raw OS bytes; Windows uses checked, versioned UTF-16LE.
- Deterministic tests cover public-worker cancel/resume, real SQLite Building/Degraded restart,
  retained urgent overlays, process restart and ancestor reveal, crash-left WAL/SHM and verified
  hot-journal fallback with byte/name preservation, including missing-main orphaned artifacts,
  symlink and raw-name round trips,
  migration/corruption/newer WAL stores, lock pairing,
  runtime failover, and relative/symlink root aliases with settings/session restore. The loaded-search
  latest-wins/bounds/Unicode/stale-identity matrix uses the fake store; real SQLite covers resume and
  restart search smoke tests, not the full T14 frontend matrix. Crash tests kill a helper only after
  a transaction/journal readiness handshake, never at an arbitrary timing.

### T16: persistent background tempo facets

**Owns:** coordinator `sb-core` contract, `sb-index`, `sb-library`, `sb-analysis`, `sb-app`, `sb-egui`,
and composition · **Depends:** T15

- Add root-relative `FacetFile`/`FacetKey` and a thread-safe `FacetStore` shared with
  `IndexSnapshotStore`. Identity includes exact size/mtime, provider id/version, and facet kind.
  Schema v4 persists tempo only; peaks and properties keep their process-local LRU.
- Inject the existing `Analysis` port into `FsLibrary`. Only a zero-error `Complete` snapshot prunes
  missing facets and enumerates files, in bounded worker chunks; `Building` and `Degraded` enumerate
  nothing. New scans cancel older background work, and interactive requests retain preemption.
- Stat before cache/provider emissions. A changed file's result is neither emitted nor cached; the
  request restarts at most three times, then remaining unsuccessful facets fail with
  `file keeps changing` so later work can proceed. Root aliases and relocation preserve relative
  facet identity.
- Add `--reindex` to suppress checkpoint resume and clear tempo on the index worker. A reindex-only
  generation floor invalidates old rows before deletion; once persisted, it keeps them invalid after
  reopen even when deletion fails. Normal scans keep the floor for restart reuse. Clear is a
  destructive barrier across primary/fallback stores, and failure degrades the current scan without
  becoming a persisted traversal error. The conditional double-meta-write-plus-delete reopen limit:
  if both facet-floor metadata writes fail and the facet deletion also fails, the persisted floor
  can remain unchanged, making old rows reachable after reopen; a successful metadata retry or
  deletion removes the ambiguity.
- Share one engine between app and library. Path-keyed tempo events populate `TreeRow.tempo` without
  changing sort/selection; static rows show file BPM only, never a playhead-map suffix. The app drains
  at most 512 adapter events per tick and keeps animating until the queue is empty.
  `IndexStatus.tempo_running` independently stays true until `Analysis::background_idle()` confirms
  the engine drained. After filename Complete, the status bar replaces filetree progress and
  persistence details with only `BPM indexing <completed>/<total>`, using
  `submitted - Analysis::background_pending()` through the existing 250 ms throttle, without disabling
  index search or counting Interactive audition work. A newer traversal replaces older tempo cleanup;
  a healthy drained index leaves no label. Failures count as settled and superseded attempts are not
  double-counted.
- ADR-0033 returns completed low-confidence estimates as `Ok(Facet)` under tempo provider version 4,
  so the existing successful-facet store caches them instead of retrying them on every scan. Genuine
  errors remain retryable; stamp/provider invalidation, UI suppression, and hold-loop confidence
  floors are unchanged. Static rows prefer a displayable reading, preserving confident Signal
  priority and falling back to Name when Signal is hidden. No contract shape or SQLite schema change
  is needed.

**Tests:** no `Building`/`Degraded` enumeration, O(1) deduplicated submission and cancellation,
existing interactive preemption, facet hit/miss/version/stamp invalidation, changes during provider
and cache reads, bounded restarts for a continuously changing file, cleanup only after `Complete`,
real SQLite migration (including compatible v3)/reindex/clear failover and failed-clear reopen
fencing, restart and root relocation, real-composition signal/name BPM rows
without auditioning those files, and tempo status remaining running after submission until the real
engine drains. ADR-0033 adds a fresh-engine zero-provider-call regression for an unchanged
low-confidence facet, genuine-error analyzer regressions, and two real-composition runs proving the
same sub-0.1 facet persists with its map. App tests pin confident Signal priority and Name fallback
in both arrival orders; existing egui/hold tests prove unreliable BPM stays hidden and unused. Tags,
artwork, watchers, and multi-writer facet merging remain later decisions.

**Acceptance:** the real 50,001-file release measurement remains responsive during tempo warm-up,
`CARGO_TARGET_DIR=target/t16 make check` and `git diff --check` pass, LikeC4 validates and exports the
affected views, and independent review finds no blocking/medium issues.

### T17: direct-child folder tempo summaries

**Owns:** coordinator `sb-core` contract, `sb-analysis`, `sb-app`, and `sb-egui` · **Depends:** T16

- Carry the request `Priority` on `FacetReady`. Folder aggregates consume only Background/index
  readings, so Interactive auditions still appear on file rows but never change folder totals.
- Add directory-only `TreeRow.folder_tempo`: `Indexing` or min/max/arithmetic-mean/population-
  standard-deviation BPM. Membership is the tempo event path's direct parent, which works for
  collapsed folders and never recurses. Missing readings are excluded; each file uses the same
  displayable Signal/Name selection and confidence
  floor as its file row.
- Maintain aggregates incrementally with per-file replacement handling, an ordered BPM distribution,
  and sum/sum-of-squares for population variance. Rendering does not list directories, regroup the
  library, decode audio, or query SQLite. New index generations clear all folder contributions.
  `Analysis::cancel_background` is an emission barrier: the library cancels older Background work
  before publishing the newer status, so older events are either queued ahead of that status or
  suppressed and cannot restore cleared contributions. External file additions and changes are
  reflected only by a later index generation; urgent listings and Interactive readings do not mutate
  the current index snapshot.
- A nonempty folder without a displayable direct-child reading shows `indexing...` while the scan
  is accepted but status is pending, coverage is Building, or Complete filename coverage still has
  tempo work running. Its first displayable Background reading makes that folder ready independently
  and immediately exposes a live partial summary; later readings update it, and global tempo progress
  never hides an available summary. Known empty listings stay blank. Settled folders with no
  displayable direct-child readings, including subdirectory-only folders, show nothing; before settle,
  a listed subdirectory-only folder can still show `indexing...` because urgent listings do not prove
  direct-child absence in the index snapshot. Degraded and unsupported indexes also show nothing.
- Render `indexing...` or `min-max BPM · avg N · stddev N` in the existing right-aligned trailing
  column, with shelf badges to its left.

**Tests:** direct-child-only and collapsed-folder membership, min/max/avg/stddev, same-file and
shared-BPM replacement, population variance before and after replacement, low-confidence exclusion,
Name fallback, invalid-BPM suppression, Interactive exclusion, independent per-folder partial readiness
during pending/Building/tempo-running states, known-empty and subdirectory-only folders,
Degraded/unsupported indexes, generation reset, real/fake event priority, exact formatter text,
headless row placement beside shelf badges, and a real-composition proof that auditioning a
not-yet-indexed file leaves the folder snapshot unchanged.

**Acceptance:** affected crate suites and `CARGO_TARGET_DIR=target/t16 make check` pass, formatting
and `git diff --check` are clean, and independent review finds no blocking/medium issues.

### T18: folder statistic pills

**Owns:** `sb-egui` and the composition-root config round-trip · **Depends:** T17

- Split the folder summary into three compact pills: `min-max BPM`, `avg N`, and `σ N`; keep
  `indexing...` as one neutral pill. Use rounded, translucent palette-colored backgrounds and the
  dedicated smaller pill font. T19 extends the same renderer to file BPM and shelf badges.
- Align the range/average/stddev columns by measuring representative monospace content. Paint from
  right to left with fixed gaps. Text is optically centered horizontally within each pill, while
  logical line metrics keep baselines aligned vertically. Background height and width account for
  tight glyph overhang, so long values expand the pill instead of spilling text. Row pitch
  accommodates the configured pill height.
- Add `[theme]` keys `pill_font` and `pill_font_size`. The defaults are built-in monospace and 10
  points, independent of `font`, `mono_font`, and UI `font_size`; the pill family retains built-in
  monospace fallbacks. Shelf-tag pill conversion is deliberately excluded and tracked as T19.

**Tests:** TOML parsing and composition-root round-trip, installed/unknown family fallback, exact pill
segments, rounded shape geometry and colors, text containment, optical centering and shared baselines,
cross-row column alignment beside badges, sample-boundary and long-value expansion, large-font row
containment, default-font sigma coverage, and pill-size independence from UI font scaling.

**Acceptance:** affected crate suites and `CARGO_TARGET_DIR=target/t18 make check` pass, formatting
and `git diff --check` are clean, and independent review finds no blocking/medium issues.

### T19: file BPM and shelf tag pills

**Owns:** `sb-egui` · **Depends:** T18

- Render regular file BPM as a Sky pill with separate representative widths for Signal and Name
  readings. Preserve the existing text, Name suffix, confidence floor, and right-aligned column.
- Render every tree shelf badge as an independent Blue pill with measured content and fixed gaps.
  Paint right-to-left while preserving the original visual order, and keep badges left of file or
  folder tempo pills without moving those columns. The now-playing header and shelves pane are
  unchanged, as are shelf membership and input behavior.

**Tests:** file signal/name geometry, sample-boundary widths and right edges, badge independence and
visual ordering, badge/tempo separation, long file-BPM expansion, and large-font containment for
folder, file, and shelf pills.

**Acceptance:** affected crate suites and `CARGO_TARGET_DIR=target/t18 make check` pass, formatting
and `git diff --check` are clean, and independent review finds no blocking/medium issues.

---

## Post-MVP backlog (not scheduled)

`sb-tui` (ratatui) frontend · `f` true visible-row filtering and combination with `/` library results · drag a file from the tree to a DAW
· ADR-0006 follow-ups: `sb-analyzer-key`, `sb-analyzer-class`, filter/sort by BPM and
key · ADR-0007 follow-ups: `sb-proc` + `sb-tool-*` CLI wrappers, key parsing in `sb-extract-filename`, tag
extraction, `sb-decode-symphonia`, a smarter `SelectionPolicy` driven by earlier facets,
`[analysis]` registry wiring in `config.toml`, a `samplebrowser analyze` subcommand emitting JSON
lines · rebindable keymap from config · shelf rename · multiple roots ·
favourites/ratings · ADR-0008 follow-ups: loop-point and region editing (zoomed waveform with
range peaks, frame-nudge keys), region/loop export via `Decoder(range)` → `Encoder`
(`sb-encode-wav` with `smpl` loop chunk), shelf items with regions · minimap section colouring:
colour-code song sections by dominant frequency content (low/mid/high band energy aggregated
between beat boundaries from the tempo map), quantized to beats, instead of the current
global floor/percentile normalization in `band_heights()` which silences quiet intros on
otherwise loud tracks.

### Architectural debt

- **Persistence adapters live in one crate — accepted reality, renamed `sb-stores` (2026-12-24).**
  The crate always held three file adapters (`ShelfStore`, `SettingsStore`, `StateStore`), and
  the shelves code is a small minority of it. Splitting was rejected: the shared atomic-write
  and `toml_edit` merge helpers would move to `sb-core` or be duplicated, only the composition
  root depends on the crate, and ADR-0035/0036 made the state store the architectural
  centerpiece. The crate was renamed to match what it is; ADR and plan texts written before the
  rename still say `sb-shelves`. Revisit if a fourth store ever arrives.

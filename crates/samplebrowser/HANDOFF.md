# samplebrowser handoff (T8, T13, T14, T15, T16, ADR-0035 unit 3, amended by ADR-0045)

> **Status update (ADR-0045, 2026-12-27): GStreamer removed entirely.** `main.rs` no longer
> calls `gst::init()`; the player is `AudioPlayer::new` (renamed from `GstPlayer`); the
> analysis registry wires only `DecodeEngine::symphonia()` and `SymphoniaProbe` (provider list
> `Properties: ["symphonia-probe"]`); the `gst-output` feature and the `gstreamer` dependency
> are gone. References to them below are history.

The binary is the real app: `cargo run --release -p samplebrowser -- <sample folder>`.

## ADR-0035 unit 3 (composition root)

- `compose` constructs `TomlStateStore::new(&locations.state)` (default flush interval), loads the
  `RootSession(root)` slice as `Result<Option<Session>, StoreError>` and the `Shelves` slice as
  `Result<ShelvesState, StoreError>` via `StateStoreExt::load_slice`, and passes both through
  `Startup` (`session` unchanged in shape, `shelves_state` new). `Ports.session_store` is now
  `Ports.state_store`. `Locations::platform` takes the state path from
  `TomlStateStore::default_path()`; the CLI is unchanged.
- The `[waveform]` table keeps its save-on-exit path: `load_waveform`/`save_waveform` now go
  through `TomlStateStore`'s inherent `load_table`/`save_table`, so the debounced store's in-place
  merge preserves `[waveform]` (and vice versa). `src/main.rs` is unchanged.
- `tests/common/mod.rs` gains `shelves_state(locations)`, which reads the `[shelves]` table
  straight from `state.toml` (call only after `close()`/drop, i.e. after the flush).
  `tests/end_to_end.rs` asserts after quit that the last-used shelf is in `[shelves]` and that
  `shelves.json` (v2) contains no `last_used`; the corrupt-store test now also corrupts
  `state.toml`. Depends on the pinned contracts of units 1 (sb-core `state.rs`, sb-stores
  `TomlStateStore` with `default_path`/`new`/`load_table`/`save_table`) and 2 (`Ports.state_store`,
  `Startup.shelves_state`, `App::close` flushing); unverified until they land (see below).
- No new dependencies.

## Layout

- `src/lib.rs` holds `Cli` (clap, spec §9, including `--reindex`), `Locations` (store paths,
  index/lock paths, `$HOME`, default export root), `analysis(sink)` (the public registry constructor)
  and `compose(cli, locations, player, sink, queue) -> App`. T15 selects an `sb-index` store using a
  canonical persistence root but preserves the original browse root for app state, settings,
  sessions, status events, and search reveal. T16 shares one persistent-tempo engine between app and
  library while retaining that original root for lexical facet paths.
- `src/main.rs` sets up `env_logger` (`samplebrowser=info,sb_=info`), makes `ROOT` absolute
  (it is stored as `last_root`) and rejects a non-directory, builds `AudioPlayer::new` (an
  error exits 1 with the message), composes and calls `sb_egui::run` (1280x800, min 640x400).
- The player is a `compose` argument, so the tests run the binary's exact wiring with
  `AudioPlayer::with_capture`.

Root: `ROOT`, else `last_root` if it is still a directory, else `$HOME`. Export root:
`--export-root`, else `settings.export_root`, else `$XDG_MUSIC_DIR/samplebrowser-export`
(`~/Music/...` when XDG has none). Each store is loaded once and the `Result` goes to `Startup`.

## Integration risks

| Risk | Outcome |
|---|---|
| Closing the window must dispatch `Action::Quit` | Was missing. `Frontend::logic` (sb-egui) now dispatches `Quit` when the viewport reports `close_requested` and the app has not quit yet. Test `closing_the_window_dispatches_quit_once`, mutation-checked. |
| The frontend must tick while `animating` so coalesced seeks reach the player | Holds. eframe runs `raw_input_hook` (keys dispatched), then `logic` (tick), then `ui`; `show` requests a repaint every pass while `animating`, and pointer seeks dispatch at the end of a pass with a repaint. `pending_seek` keeps `animating` true. |
| The audition debounce fires only from `tick` | Was broken: nothing scheduled a tick 80 ms after a cursor move, so a file played only on the next input. `animating` is now also true while an audition is pending (sb-app). Test `a_pending_audition_keeps_the_view_animating_until_it_fires`. |
| `WakeSlot` set by `sb_egui::run` | Holds: set in the eframe creator closure. Events emitted earlier queue and are drained by the first `tick`. |

## Tests

- `tests/end_to_end.rs`: real adapters plus the real `App` via `compose`, scripted keys, a
  generated fixture tree on a tempdir. Expands a nested dir, auditions (`Loaded` frames and
  rate, properties, peaks, non-silent rendered audio), seeks by small and large steps to exact
  frames, loops past the end of a 1 s file and ends once the loop is off, creates a shelf
  inline, adds with `S`, adds to a second shelf, removes a member in the shelves pane, exports
  both shelves and compares the flat copies byte for byte (`kick.wav`, `kick-2.wav`), toggles
  autoplay, quits, restarts without `ROOT` and checks root, settings, shelves and last-used.
  A startup-index test checks real scan status, two nested opens, exact terminal counts, and an
  unchanged media-root snapshot. The T14 search test proves a Complete-index hit reveals collapsed
  ancestors, then injects a newer Building generation and proves the same term uses only visible
  rows rather than the older snapshot; the media root remains unchanged. Another test covers a
  vanished `last_root` and a corrupt shelves file. The original end-to-end scenario was stable over
  5 runs.
- `tests/perf.rs` (ignored): spec §11 measurements and the large-library index/search measurement.
- `tests/persistence.rs`: real subprocess restart and second-writer locking, real SQLite
  Building/Degraded resume with exact counters, retained-node search, process-restart ancestor reveal,
  relative/`.` and symlink root aliases with settings/session restoration, and user-path collision
  fallback. Checkpoint/cancel boundaries are deterministic; store crash tests kill a helper only after
  a transaction/journal readiness handshake, never at an arbitrary timing.

## T13 library-index acceptance

`compose` already constructs `FsLibrary`, so no additional production wiring was needed. The real
end-to-end test passes with `Complete`/`Volatile`, exact counts, and no final media-root changes.
The ignored release measurement opens two nested levels while the 50,001-file scan is asserted to
remain `Building`; its final single-run timings and process-wide RSS are recorded in
`docs/acceptance.md`.

That measurement exposed quadratic per-entry child sorting in `sb-library::Arena`. The clean batch
path now preserves the reading's order instead of re-sorting every insertion, with a deterministic
sort-count regression in `sb-library`. No production test hook or media-root persistence was added.
Final `CARGO_TARGET_DIR=target/t13 make check` passes. T15 subsequently superseded the temporary
no-root-writes rule; that statement is historical.

## T14 library-search acceptance

The real-`compose` test `complete_index_search_reveals_ancestors_and_rescan_falls_back_to_visible_rows`
passes. It distinguishes the two sources by collapsing the indexed path before the rescan: the
Complete query reveals `alpha/nested/deep-only.wav`, while the newer Building generation selects
only the visible root `z-deep-only.wav`. No production test hook or media-root write was added;
the test harness retains an `EventSink` solely to inject the deterministic rescan transition.

The ignored 50,001-file release measurement also passes with
`CARGO_TARGET_DIR=target/t14-app cargo test --release -p samplebrowser --test perf
index_scan_large_library -- --ignored --nocapture --test-threads=1`. On Linux/tmpfs, a visible
indexed hit took 5.6 ms. Revealing `s49999.wav` inside the 50,000-file wide directory took 61.1 ms
end to end, including the urgent listing and derivation of 50,004 core rows; the slowest single
search dispatch/tick was 18.628 ms. These are single-run core measurements, not pure query latency
or egui frame times. The same run reached Complete in 115.1 ms; RSS figures and full details are
in `docs/acceptance.md`. Final `CARGO_TARGET_DIR=target/t14 make check` passes. Its no-media-root-write
assertion is likewise historical; T15 adds only the app-owned index directory.

## T15 persistent snapshot acceptance

`compose` calls `sb_index::open_stores` with the canonical root, configured XDG cache directory, and
state-local lock directory, then injects the selected store into `FsLibrary`. Root-local storage is
`.samplebrowser/index.sqlite`; XDG and locks remain outside the media root. The exact CLI/saved root
is retained everywhere else. Generation numbers are monotonic per selected store, not distributed
across root-local and XDG.

The nine persistence tests pass, including real process restart, second-writer fallback, real SQLite
Building resume at the same generation, Degraded retry at a fresh generation, retained subtrees and
resume search, ancestor reveal after restart, and raw relative/symlink alias restoration. The broader
loaded-search bounds/latest-wins/Unicode/stale-identity matrix remains an `sb-library` fake-store state
test; these real SQLite tests are resume/restart smoke coverage, not the full T14 frontend matrix.
Store tests additionally cover read-only probes, crash-left WAL/SHM and verified hot-journal fallback
with byte/name preservation, symlink collisions, missing/malformed generation metadata, stale and
terminal-generation write suppression,
runtime health failover, and lock pairing. Final release measurements and the workspace gate are
recorded in `docs/acceptance.md`.

## T16 persistent tempo acceptance

- `compose` injects the same selected store into snapshot and facet roles and shares one
  `EngineHandle` between `App` and `FsLibraryOptions`. `Engine::with_tempo_store` keys facets by the
  original browse root, so aliases and relocation retain relative identity. The public `analysis(sink)`
  constructor remains available to the existing tempo-scan example.
- `--reindex` passes through CLI → library request → index worker. It suppresses resume and clears
  tempo before fresh traversal; storage clear failure degrades the scan. No SQLite deletion or clear
  runs on the frontend thread.
- `tests/tempo.rs` proves background signal and filename BPM appear in real browser rows with
  autoplay disabled and without auditioning those files. It waits for the real engine's final
  `tempo_running = false` status, then reads the actual `tempo`/`4` and `filename`/`1` rows after
  shutdown and after renaming the whole library root.
- `tests/persistence.rs` seeds a real SQLite tempo facet and proves `--reindex` removes it while
  rebuilding from the root. Its subprocess helpers wait for `tempo_running = false` before exiting,
  so detached analysis workers cannot leave WAL/SHM state for the next helper; the suite passed three
  consecutive runs. Analysis/store tests cover restart hits, provider/stamp invalidation, relocation,
  changed-file discard/retry, and primary/fallback clear failures.
- ADR-0033 moves completed low-confidence tempo estimates onto the successful-facet cache path under
  provider `tempo`/`4`; genuine errors remain retryable. `tests/tempo.rs` runs a deterministic 60 s
  noise file named `noise_128bpm.wav` through two real application compositions. Both runs keep the
  valid Name BPM visible while verifying the same persisted sub-0.1 Signal facet and nonempty map.
  The engine regression proves a fresh engine performs zero provider calls for that unchanged facet;
  existing egui/hold tests keep unreliable BPM hidden and unused. All three real-composition tempo
  tests pass.

## Spec §11 performance (measured)

`cargo test --release -p samplebrowser --test perf -- --ignored --nocapture`. Two runs, 10
distinct files per row (no analysis cache hits), 16 cores, load average 3 to 8 from other work.
Times start at the `tick` that fires the audition, after the 80 ms debounce. The test polls
`tick` every 0.2 ms. The player renders into the `test-capture` sink in real time, not to a
device.

| Target | Measured (median, range over both runs) |
|---|---|
| Audition starts within 50 ms (1 s WAV) | first non-silent sample rendered 2.0 ms (1.5 to 5.5) |
| Audition starts (10 s WAV) | 2.0 ms (1.7 to 2.0) |
| Properties within 30 ms | 2.0 ms (1.5 to 4.5) |
| Peaks for a 10 s WAV within 150 ms | 4.5 to 4.9 ms (4.1 to 5.2) |
| 10k-entry directory does not stall | `Enter` to 10 001 rows in view 4.6 ms (3.9 to 5.3); slowest single `dispatch`/`tick` while listing and moving 0.7 ms (0.6 to 1.0) |

The first run measured "first audible sample" before `Loaded`, because the previous file was
still rendering. The harness now stops and checks for silence before each move.

Not measured: device output latency (the sink's buffer adds to the audition figure on a real
device), and the UI frame time with 10k rows (the 0.7 ms is the core side only).

## Dependency changes

- T15 adds the `sb-index` support crate and exact workspace dependencies `rusqlite = "=0.44.0"`
  (bundled), `fs2 = "=0.4.3"`, and `sha2 = "=0.11.3"`; only `samplebrowser` composes the sibling
  support crate.
- `egui`'s `monochrome_emoji_fonts` feature moved from sb-egui into `[workspace.dependencies]`.
- Removed unused deps, each confirmed by `cargo check --workspace --all-targets --all-features`:
  sb-analysis `crossbeam-channel`, sb-app `log`, sb-decode-gst `log`, sb-audio dev
  `hound` and `tempfile`, samplebrowser dev `hound`.
- samplebrowser dev-dependencies: `sb-audio` with `test-capture`, `sb-core` with `conformance`.
- samplebrowser `signal-hook = "=0.3.18"` (SIGINT/SIGTERM/SIGHUP quit cleanly), not yet in
  `[workspace.dependencies]`.

## Only checkable on a desktop

The sandbox has no display and no audio device. These need a person: that the window opens and
renders, that sound comes out of `autoaudiosink`, that a loop toggle sounds gapless, touchpad
scrubbing, key repeat while holding Down, and that closing the window saves settings (the code
path is tested, the real winit close event is not). Likewise Ctrl+C or `kill -TERM` saving the
session, layout and zoom, including with the window minimised.

## ADR-0036 unit 3 (wire)

- `main` constructs the shared store (`Arc::new(TomlStateStore::new(&locations.state))`), passes
  a clone into `compose` and the store itself to `sb_egui::run` as the new fourth argument;
  `Options` no longer carries `layout`/`waveform` and the post-run save block is gone.
- `compose` takes `state: Arc<dyn StateStore>`, loads the `RootSession`/`Shelves` startup slices
  from it as before and puts it in `Ports.state_store`. The e2e `Driver` builds the same store.
- `lib.rs` loses `load_layout`/`save_layout`/`load_waveform`/`save_waveform`; `load_theme` and
  its `load_table`/`read_table` helpers stay. No migration: old `[layout]` tables in
  `config.toml` are never read again.
- `tests/config.rs`: the layout round-trip tests moved to the shared store —
  `ui_state_lives_in_the_state_file_through_the_shared_store` round-trips `[layout]`/`[waveform]`
  through `TomlStateStore` at `locations.state` and proves the config file is untouched;
  `an_old_layout_table_in_the_config_is_ignored_and_preserved` covers the no-migration policy;
  the settings-save test now asserts no `[layout]` table appears in `config.toml`.
- `docs/config.example.toml` no longer documents an app-written `[layout]` table; the README
  states where pane sizes and zoom live now.
- No new dependencies. Coordinator-owned docs still describing the old policy:
  `docs/mvp-spec.md` §206/§217 and `docs/tasks.md` mention `[layout]` in `config.toml`.

## ADR-0044: live input wiring

- `compose` builds `Ports.live_input`: `sb_audio::PipeWireLiveInput` when the `pipewire-input`
  feature is compiled in (default; falls back to the stub with a log warning if its
  construction fails), else `NoLiveInput`, a local stub whose `start()` emits
  `AdapterEvent::LiveInputError` ("live input is not available in this build") so the tempo
  dialog's live sources show a notice and stay usable in tap mode.
- `Cargo.toml` gains the `pipewire-input` feature (forwards `sb-audio/pipewire-input`, in
  `default`); the gst-free package build (`make appimage-nogst`) passes
  `pipewire-output,pipewire-input,fake-output`.
- No new dependencies of its own.

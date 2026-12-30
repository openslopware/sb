# samplebrowser

Keyboard-first audio sample browser in Rust. Decisions in `architecture/adr/`, behavior
documented in code doc comments. This file is the single source of truth for all project
rules; `CLAUDE.md` only redirects here.

## Git workflow

- New feature work starts on a fresh branch cut from `master`, named
  `<type>/<short-name>` (e.g. `feat/waveform-zoom`); never commit feature work directly to
  `master`. Minor related features or cleanups may ride along on the same branch — keep
  each branch focused on one topic, not on one single change.
- Every branch ends with a GitHub PR against `master` (`gh pr create`), opened by the agent
  that did the work. Do not merge locally; the PR is the handoff.
- All commits follow Conventional Commits: `<type>(<scope>): <summary>`, types `feat`, `fix`,
  `docs`, `style`, `refactor`, `test`, `chore`, `build`, `ci`. Scope is the crate or area
  (`sb-index`, `appimage`, ...). Breaking changes add `!` and a `BREAKING CHANGE` footer.
  Version bumps commit as `chore(release): bump to x.y.z`.
- UX decisions (layout, workflows, key/gesture bindings, visual design) are proposed as a
  mockup — ASCII, SVG, or generated image — and iterated on until agreed *before*
  implementation starts. Only the decision they led to is recorded (PR description, ADR, or
  doc text).
- Agent working artifacts — bug briefs, spikes, plans, task breakdowns, handoff notes,
  mockups — are temporary: never commit them. Leave them untracked or gitignored (as
  `HANDOFF.md` already is); only decisions and their records are versioned.
- Docs describe current behavior, not history or plans: when a change alters behavior,
  update or delete the affected docs in the same PR. Never frame landed features as future
  work; remove or tombstone stale specs instead of letting them drift.

## Crate ownership

Each task owns exactly one crate directory under `crates/`. Edit only
your own crate. `sb-core`, the root `Cargo.toml`, `Makefile` and other crates belong to the
coordinator. Features that must span crates need explicit coordinator sign-off first; state the
crate span in the PR description.

## Dependency rule

Only the `samplebrowser` binary depends on more than `sb-core`. Every other crate depends on
`sb-core` and external crates only, never on a sibling. Dev-dependencies are excepted, but use
`sb-core`'s `fakes`, `test-signals` and `conformance` features rather than sibling crates.

New external dependencies go into your own crate's `Cargo.toml` with an exact version
(`foo = "=1.2.3"`, not `workspace = true`); the coordinator folds them into the workspace.

## Contract requests

If an `sb-core` contract is missing or wrong, do not edit `sb-core`. Append an entry to
`docs/contract-requests.md` (crate, what, why) and work around it locally until the coordinator
ships the change.

## Contract vocabulary

`sb-core`, `sb-app` and frontends use domain vocabulary only. No backend or toolkit terms (output
engine internals, PipeWire/SPA params, egui types, terminal key codes) appear outside the adapter
crate that uses that backend. Ports state guarantees; adapters map their backend onto them.

## ADR lifecycle

Check an ADR's status before following it; `architecture/adr/` is the source of truth for why.
Statuses: `proposed`, `accepted`, `deprecated`, `superseded by ADR-NNNN`.

- An ADR whose decisions are now known to be wrong is **tombstoned, never silently rewritten**:
  add a warning blockquote at the very top of the file (above the title) — `> **DEPRECATED**` or
  `> **SUPERSEDED by ADR-NNNN**` — with one line on why and a pointer to the replacing ADR, and
  set the Status line to match. The body stays unchanged for history.
- Partial supersession: the tombstone names the superseded sections and states what still stands.
- Mirror the state in the LikeC4 model (`architecture/model.c4`): a tombstoned ADR's elements and
  relationships get `#deprecated`; the replacing ADR's get `#accepted`.
- A tombstoned ADR is history, not guidance: follow the pointer to the replacing ADR.
- Purely editorial changes to any ADR are allowed: rewording, or expanding references to removed
  files, when no functional or architectural decision changes. Decision changes still need a new
  ADR or a status-line amendment.
- ADRs never name specific keys or gesture bindings: a feature is stated as bound to a key or
  gesture, not which one. Current bindings live in `crates/sb-app/src/keymap.rs` (keys) and the
  sb-egui frontend (gestures); both change often (ADR-0041).
- Before a docs sweep, check for an existing amendment pass (status lines, the governing ADR —
  e.g. ADR-0041's 2026-12-27 cleanup) and extend it instead of duplicating it. Sweep the `.c4`
  view labels and `model.c4` too, regenerate the affected diagrams, and record the pass in the
  governing ADR plus the touched status lines.

## Building and the gate

Use your own target dir when sharing the working tree, to avoid cargo lock contention:
`CARGO_TARGET_DIR=target/<task-id> cargo test -p <crate>`.

`make check` (fmt, clippy with `-D warnings` on all targets and features, all tests) must be green
before handing off. `make fix` applies fmt and clippy fixes.

Prove a regression test guards the bug: temporarily revert the fix and confirm the test fails
with the reported symptom before trusting it.

## Debugging playbooks

Lessons from landed increments. Add to this section when a debugging session costs more than an
hour; delete rules that stop being true. Not every environment error scenario needs an entry —
prefer failing loudly (e.g. an out-of-disk-space error) over documenting workarounds.

### Regression reports: reproduce on master first

- Before assuming a regression, simulate the user's scenario on master and on the branch with
  the same script (e.g. a multi-launch run printing index status and DB state after each
  launch). "The indexer starts new on every relaunch" turned out to be pre-existing
  behavior: `App::new` requests a scan unconditionally (sb-app `app.rs`) and `FsLibrary::scan`
  allocates a fresh generation unless a Building checkpoint resumes. Compare both revisions
  before changing behavior.

### Index and scan issues: read the store before the code

- Primary store is root-local: `<root>/.samplebrowser/index.sqlite`; the XDG cache under
  `~/.cache/samplebrowser/index/` is the fallback, keyed by canonical root hash.
- `meta` values are 8-byte big-endian blobs: read with `hex(value)`, not `CAST(value AS INTEGER)`
  (which yields 0).
- The `checkpoint` row is `generation, coverage, directories, files, errors, skipped`; coverage
  codes: 0 = Building, 1 = Complete, 2 = Degraded.
- Before tracing scan code, count real filesystem errors on the tree (`find <root> -xtype l` for
  broken symlinks, `! -readable` for unreadable dirs) and compare with the recorded counts.
- Crash-left recovery state (`-wal`/`-shm`/`-journal`) is recovered natively by SQLite on the
  next read-write open (ADR-0050) — the app no longer bypasses the store for it; a WARN
  notice `recovered crash-left state … natively` marks it. Journal mode is filesystem-aware:
  WAL on local disks, rollback journal (`-journal`, no shared memory) on network mounts. If a
  launch still falls back to XDG/volatile, the WARN line names the reason (permissions,
  newer schema, lock contention, corrupt file).
- Inspecting a WAL database read-only creates `-shm`/`-wal` sidecars, and a read-only last
  close cannot checkpoint, so they persist. Inspect real databases with
  `sqlite3 "file:…?immutable=1"` (ignores the WAL, creates nothing) or on a copy; afterwards
  remove any sidecars your inspection created (`pgrep -af samplebrowser` first). Never open a
  user's live database read-write for inspection, and never delete sidecars while the app is
  running — they are its live WAL state, not crash residue.
- The library may live on a network mount — check `/proc/mounts` early when storage behaves
  oddly (ownership squashed to `nobody`, slow opens). Journal mode is filesystem-aware since
  ADR-0050, and measured costs differ by an order of magnitude between local disk and NFS
  (session open 0.8 ms vs 7.9 ms): measure timing constants on the deployment filesystem,
  not on local tempdirs.

### Schema bumps (sb-index sqlite)

Touch all of: the DDL const (rename to the new version), the accepted-versions match arm, the
migration `ALTER TABLE` guarded by `column_exists`, old-version fixture DDL consts
(`#[cfg(test)]`), migration notice strings in tests (`"from schema vN to vM"`), and raw test
`INSERT`s (new NOT NULL columns need values or defaults).

### SQLite locking: busy errors and test doubles

- SQLITE_BUSY returns immediately — without the busy handler — when a read-then-write
  transaction's shared→reserved upgrade conflicts with another process's write lock
  (deadlock avoidance). Busy timeouts only help pure writes and reader/writer exclusion;
  pin the fast-fail behavior with a test instead of assuming operations wait (pinned in
  sb-index: `external_write_lock_causes_contention_error_not_bypass`).
- Threads cannot model an external lock holder: same-process lock conflicts also return
  SQLITE_BUSY immediately. Use a helper subprocess (pattern: `external_write_lock_helper`
  in sb-index selection tests, spawned via `std::env::current_exe()` with an env var) when
  testing external lock behavior.

### Audio playback issues: silent probes and outside observation

- `pw_time` ticks run at the **graph clock rate** (`pw_time.rate`), not the stream rate:
  on a 48 kHz graph (`clock.allowed-rates: [48000]`) a 96 kHz stream ticks at 48000/s.
  Counting ticks as stream frames publishes the position at the wrong speed (0.5x at
  96 kHz), which makes the frontend's playhead smoothing sawtooth and the cursor-centred
  waveform wobble. Scale tick deltas by `stream_rate * rate.num / rate.denom`; verify with
  a silent probe stream printing `Time::rate()` and tick deltas at several `--rate`s.
- Probe with digital-silence fixtures (`Content::Impulse` with the click on the last frame) so
  nothing audible reaches the monitors; add temporary `log::debug!` lines and remove them before
  committing.
- A/B against `SB_AUDIO_OUTPUT=fake` on the same fixture to separate engine-specific from
  chain-specific behavior.
- Observe from outside: `pw-dump` (negotiated params per node), `pw-top`, and
  `strace -f -e trace=openat` (what a client actually dlopens — `ldd` only shows link-time deps).
- Before playing any test audio, check where the default sink routes (`pw-dump` → `node.target`):
  "virtual" sinks can loop back to real hardware.

### Timing constants and callback boundaries

Any timeout watching a counter updated at process-callback boundaries must exceed the boundary
period with margin. The PipeWire heard counter refreshes only at boundaries (~256 ms apart with
daemon-default buffering); `TAIL_STALL` was 100 ms against that and cut file tails mid-gap.
Measure the period first (temporary boundary logs), then set the constant.

### SPA pods

Read `/usr/include/spa-0.2/spa/param/*.h` for required keys and value types before hand-building
a pod. A malformed pod stalls negotiation silently (stream stuck in Paused, no error) — the
ParamBuffers attempt stalled because the required `buffers` key was missing and `blocks` was
mistyped as an Id (per the header every key is an Int; `blocks` is data blocks per buffer, 1 for
interleaved). Gate param offers behind a startup watchdog that fails loudly.

### Search filter and cursor

- The tree cursor follows a path, not an index: `rebuild` parks the cursor's path (`parked`)
  when the filter hides its row, and `restore_parked` returns to it on term changes only.
  Results and listings must never move the cursor (ADR-0046) — if the view drifts when search
  answers arrive, check that nothing calls `restore_parked` outside `set_term`.
- egui 0.38 applies an explicit `vertical_scroll_offset` against the *previous* frame's content
  bounds; when the row count changes between frames (filter applied/cleared, listings arriving),
  the rubber-band spring drags the view for many frames — off the cursor row, which the follow
  logic cannot correct because the cursor index did not change. `theme.apply` disables
  rubber-banding; `cursor_row_stays_rendered_when_content_size_changes` (sb-egui tests, real App
  + real Frontend) guards it. Reproduce scroll drift with that test's real-app harness, not with
  DemoApp scripted views.

### Frontend behavior bugs: reproduce with the real app

- Scripted ViewModels (DemoApp) miss event timing and state interactions — scroll and focus
  drift reproduced only with the real `App` inside the sb-egui `Harness` (sb-app dev-dependency,
  permitted for dev-deps; see `cursor_row_stays_rendered_when_content_size_changes`).
- Fakes answer synchronously into the event queue; for timing-dependent bugs, inject events in
  real-adapter order or use the real composition (`samplebrowser` test `Driver`).
- Read the vendored egui source in the cargo registry before theorizing about layout or scroll
  behavior — the answer is usually in `Frame::show` / `ScrollArea::prepare` / `scroll_physics.rs`.

### Container and smoke-test parity

- A build/verify container must replicate what a real user machine has, not what the image
  happened to pull in transitively: `pw_context_new` fails outright without
  `/usr/share/pipewire/client.conf`, which the AppImage Dockerfile used to get via the
  GStreamer packages. Install `pipewire-bin` (ships `client.conf` on 24.04 and 26.04) even
  though the daemon is never started.
- Smoke tests match current failure signatures only (`panicked`, `no audio stream`,
  `cannot open the audio output`). A designed degraded-mode notice — e.g. the ADR-0044
  live-input daemon-less warning — must not fail the build; grep patterns left over from a
  removed backend fail releases on healthy output.
- Prove a smoke-test fix both ways: green on the matrix legs, and failing with the old
  script / passing with the new one in a container that lacks the subsystem entirely
  (e.g. a PipeWire-less distro).

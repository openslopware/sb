# Contract requests

Requests for `sb-core` changes from Phase 1 agents. Append one entry per need; the coordinator
batches them into an `sb-core` change and marks each entry resolved.

Format: `- [ ] <crate>: <what> — <why>`

## Open

## Resolved

- [x] ADR-0053 (landed 2027-01-02), sb-core: `Player::output_latency() -> Duration` — the
  playhead-to-speaker latency (the time between the frame `position()` reports and that frame
  being heard at the output), published in the sync heartbeat so followers compensate
  systematic phase offset. Landed across sb-core (port, `FakePlayer` with scriptable latency,
  the conformance kit's `RefPlayer` and a new `check_player` guarantee), sb-audio (the PipeWire
  engine publishes the stream clock's measured delay to the device, with the requested quantum
  at the stream rate as the documented estimate until the first clock report; the fake engine
  honestly reports zero — its `position()` is already the heard frame), and sb-app (the
  heartbeat publishes the real value; the phase hold, badge and jump-align/quantized-start
  targets subtract/add the latency difference on the matched beat period). sb-sync needed no
  change — the codec already carried the field.

- [x] ADR-0053 decision 4 amendment (landed 2027-01-02), sb-core: `TempoPane::rate`'s doc
  comment in `crates/sb-core/src/view.rs` now describes the ratio-aware match — source·k ÷
  track at the closest metrical ratio k in {1, 1/2, 2} minimizing |source·k − track|,
  clamped to the port range after the choice. Doc-comment only; no contract change.

- [x] ADR-0044 (landed 2026-12-26), sb-core: the `LiveInput` port, `AdapterEvent::LiveInputLevel`
  / `LiveInputTempo` / `LiveInputError`, `TempoSource`, `Action::SelectTempoSource` /
  `ToggleLiveTempo`, the `Modal::TapTempo` live fields and `LiveTempo`/`LivePeak`/
  `LiveTempoPoint`, plus `FakeLiveInput`. Landed with one revision during integration:
  `start()` returns `()` and never blocks — failures arrive as `LiveInputError` events
  (ADR-0005 conformance); see the ADR-0044 landing status note.

- [x] sb-core, sb-analysis, sb-app, sb-egui: directory-only `TreeRow.folder_tempo` and request
  priority on `FacetReady` — folder rows show min/max/avg/stddev BPM for direct child audio files
  using only index-driven Background facets. Each folder shows `indexing...` until its first
  displayable reading, then live partial stats even while other folders or global tempo work are
  still pending; settled folders without readings and empty folders show nothing. Interactive
  audition readings are excluded; no recursive listing or UI-thread store query is needed.
- [x] Readiness follow-up: sb-core, sb-analysis, sb-library, sb-app: document and test the
  `Analysis::cancel_background` emission barrier — the real reporter holds the lane lock through
  emission, and the library cancels older Background work before publishing a newer generation, so
  cleared folder/file readings cannot be restored by a late old Background event. No event-shape
  change or generation field is needed.
- [x] BPM progress follow-up, sb-core, sb-analysis, sb-library, sb-egui: `Analysis::background_pending()`
  and `IndexStatus.tempo_total`/`tempo_completed` — the status bar reports settled/total tempo requests
  through the existing 250 ms throttle; failures count as settled, Interactive work is excluded, and
  superseded attempts are not double-counted.
- [x] Low-confidence follow-up: sb-analyzer-tempo, sb-analysis, sb-index, sb-app, sb-egui,
  sb-core: completed estimates below confidence 0.1 use the existing `Ok(Facet)` + `Facet.confidence`
  and `FacetStore` path — no `sb-core` shape or SQLite schema change is needed; `TreeRow.tempo`'s doc
  now records its displayable-reading/Name-fallback selection. Unchanged files hit the persistent
  cache, genuine errors remain retryable, and existing UI/hold confidence floors still suppress them.
- [x] Follow-up: sb-library, sb-analysis, sb-app, sb-egui: generation-scoped
  `IndexStatus.tempo_running` and `Analysis::background_idle()` — the status bar distinguishes a
  Complete filename snapshot from BPM analysis still running or queued, without disabling search or
  counting interactive audition work.
- [x] sb-analysis, sb-index: root-relative `FacetFile`/`FacetKey` and an injectable, thread-safe
  `FacetStore` shared with `IndexSnapshotStore`, including clear and Complete-only retention — tempo
  persists with exact file stamps and provider versions without frontend I/O or sibling-crate
  dependencies.
- [x] sb-library: inject the existing `Analysis` port for Complete-only background tempo
  enumeration and worker-side reindex reset — older or partial snapshots schedule no decoding, and
  interactive work retains preemption.
- [x] sb-app, sb-egui: optional per-row `TempoReading` fed by path-keyed facet events, with
  bounded adapter-event draining — available BPM appears without changing ordering or stalling on
  a large cache warm-up.

- [x] sb-library, sb-index: root-bound `IndexSnapshotStore` with relative nodes/stamps,
  consistent active+checkpoint loads, working+retained checkpoint state, cheap generation/resume
  metadata, and nonfatal health reporting — persistent resume must not block the frontend or lose
  unscanned subtrees.
- [x] sb-core fakes: scriptable in-memory snapshot state, load/write failures, and
  checkpoint/publication logs — deterministic restart, retention, and fallback tests.
- [x] samplebrowser, sb-library: inject a canonical-root-keyed store while preserving the
  exact browse-root echo and legacy session/settings keys — symlinked and relative aliases must
  not break restore, status filtering, or search reveal.
- [x] sb-library, sb-app: non-blocking latest-wins `Library::search` with app-issued query
  ids, current-Complete generation checks, deterministic bounded hits, and `IndexSearched` results
  — whole-library filename search must not use partial/older snapshots or flood the UI thread.
- [x] sb-app, sb-egui: `OpenLibrarySearch`, kind-tagged `Modal::Search`, and one shared
  Unicode filename matcher in `sb-core` — `/` opens library search, `f` keeps visible-row search,
  and adapter hits must have the same whole-character match ranges as browser highlighting.
- [x] sb-core fakes: scriptable search queries/results with hold/release and enable/disable
  controls — deterministic source-switching, query-storm, stale-result, and reveal tests.

- [x] sb-library, sb-app: cooperative drop/cancellation and observation semantics — cancel at
  directory/transaction boundaries, keep `DirListed` unchanged, emit adapter-internal observations
  for actual reads only, and let generations invalidate superseded scans without a terminal event.
  Deduplicated calls do not invent fresh observations; urgent observations refresh working state but
  do not advance background scan counts or coverage.
- [x] sb-library, sb-app: non-blocking `Library::scan(root)` returning whether the scan was accepted,
  and index progress events with root, generation, counts, and coverage — start a full scan without
  blocking lazy listings; document the approximately 4 Hz bound and degraded summary counts so scans
  cannot flood the unbounded event queue.
- [x] sb-app, sb-egui: dedicated `ViewModel` index status with `Building`/`Complete`/`Degraded` and
  `Volatile`/`RootLocal`/`XdgFallback`/`Locked`/`Unavailable` persistence health — render scan state
  independently of transient status; the first slice reports `Volatile`.
- [x] sb-core fakes: scriptable `FakeLibrary` list/scan gates, request logs, progress, generations, and
  degraded outcomes, plus every scan state in `DemoApp` — deterministic responsiveness tests and
  frontend development without real workers.

- [x] sb-export, sb-app: shelf-name sanitising in `sb-core` — `ShelfName::dir_name`; both copies
  deleted.
- [x] sb-analysis: duplicate analyzer version — `Analyzer::version` removed; `ProviderInfo.version`
  is the only version.
- [x] sb-analyzer-peaks: exact `Peaks` bucket rule — documented as `floor(k * len / frames)`, with
  `len <= frames`.
- [x] sb-analysis: outcome for a facet the policy skips — reported as `FacetFailed`; no new event.
- [x] sb-egui: confirm dialog names its answer keys — `Modal::Confirm { text, yes, no }`, filled by
  sb-app from its keymap table.
- [x] sb-audio, sb-app: player behaviour after the end, for a seek outside the loop, `position()`
  before `Loaded`, and estimated `Loaded.frames` — documented on `Player` as sb-audio implements
  it.
- [x] sb-audio, sb-app: `seek()` after `PlaybackEnded` — the player is paused at the end; a seek
  keeps it paused and `play` resumes from the target. Checked by `check_player`; sb-app's
  workaround deleted.

## Declined

- sb-analysis: `Provenance.confidence` source — nothing consumes it yet; revisit with tempo and key
  detection.
- sb-app: file-exists port — the closure in sb-app's `Ports` is already at the boundary; a TUI can
  pass the same closure.
- samplebrowser: `ViewModel` next-wake deadline — `animating` covers pending timers with about
  80 ms of extra repaints per cursor move; no user-visible gain.

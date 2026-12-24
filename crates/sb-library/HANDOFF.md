# sb-library handoff (T10, T14, T15, T16)

## Done

`FsLibrary::new(sink: EventSink, store: Arc<dyn IndexSnapshotStore>)` implements `sb_core::Library`
with independent interactive and index workers. `list(dir)` remains urgent and unchanged at the event
boundary. `scan(root)` starts or resumes an iterative-BFS filename index and returns immediately;
full snapshot loads and checkpoint writes stay on the index worker.

- `src/lib.rs` owns the request channels, read-start generations/revisions, urgent-I/O counter,
  cooperative cancellation, and worker loops. Production drop signals cancellation and detaches;
  tests retain and join the handles.
- `src/listing.rs` shares classification, filtering, per-entry error counting, and natural sorting.
  Raw OS names break display-name ties before `DirEntry` creation. `.samplebrowser` is excluded
  explicitly in addition to the normal hidden-entry rule.
- `src/arena.rs` owns the stable-id working tree. Raw relative `OsStr` components are identity;
  display and lowercase search names are derived metadata. Tombstones keep live ids stable. Clean
  batch listings keep the reading's order instead of re-sorting the parent per inserted entry; a
  test-only sort counter guards against that quadratic regression.
- `src/index.rs` owns scan generations, BFS state, throttled status, working+retained checkpoint
  state, and active snapshot publication. Only a drained background traversal with zero
  directory/per-entry errors publishes `Complete`; retained nodes are merged before either outcome.
- `src/tests.rs` injects reader gates and `ManualClock` through a private constructor. It covers
  both worker directions, urgent-I/O waiting, threaded reverse completion and rescan, the
  publication boundary, dirty-listing retention, degraded active/working snapshots, stale
  generations, raw non-UTF-8 parity, empty directories, deep iterative arena operations, and
  drop/gate/join cancellation.
- `tests/library.rs` covers the public port: recursive counts, generations, missing roots, broken
  symlinks, index/symlink/special-file exclusion, deep trees, and all pre-existing listing behavior.

## Contract guarantees

| Guarantee | How |
|---|---|
| `list` returns at once | A pending-set insert and unbounded channel send; no index-worker queue or lock is held across I/O. |
| Independent urgent opens | Interactive and index threads have separate receivers. A gated index read does not block a gated-test urgent listing. |
| Directories first, then natural case-insensitive order | Shared `display_order`: kind, natural lossy display name, exact display name, then raw OS name. |
| Audio extensions | `wav wave aif aiff flac mp3 ogg oga opus m4a`, ASCII case-insensitive, on the final extension only. Directories and empty directories are included. |
| Hidden/index entries excluded | Raw dot-file filtering plus explicit `.samplebrowser` exclusion; no index files are written in T10. |
| Symlinks and special files | Symlinked files are followed under the link path; symlinked directories and special files are skipped. |
| Entry and directory errors | Interactive listings keep `DirListed` unchanged and skip bad entries. Background visits increment `directories`; successful background listings add files, and any background directory/per-entry error keeps the generation `Degraded`. Urgent reads never heal or cause scan errors. |
| Pending list dedup | A path already queued is not sent again. The worker removes it when the read starts, so a later request can refresh it. Deduplicated calls create no observation. |
| Actual reads produce observations | Every interactive read gets a read-start revision and is forwarded on the adapter-internal unbounded observation channel. Scan and urgent reads share the revision atomic. |
| Older reads cannot overwrite newer ones | The index worker single-owns the arena and gates contents/metadata by revision. After each scan read it drains observations that arrived during the read before applying its own result. |
| Urgent I/O throttles scanning | The index waits between directory reads while the urgent counter is nonzero. The counter is released before `DirListed` wakes the frontend. |
| Bounded event volume | Initial `Building`, running updates at 250 ms using the injected clock, and an unthrottled terminal status. No per-file or per-error events. |
| Complete publication | BFS is drained, urgent I/O is zero, and a final channel check is empty. Retained nodes are merged using authoritative directory state, then a zero-error background summary is published through the store and retained in memory even if publishing fails. |
| Degraded retention | The previous active snapshot is untouched. Working memory retains old subtrees except where the latest clean listing proves removal; dirty and failed listings do not prove deletion. |
| Cooperative drop | Drop sets cancellation and wakes both channels. Workers abandon queued work at the next directory boundary and emit nothing after cancellation. Production does not join. A best-effort checkpoint puts the in-flight directory at the front of `remaining` and excludes its unread result. |

Revisions decide working-tree freshness for both urgent and scan readings. Only `Scan` observations
advance `directories`/`files`/`errors`, visited coverage, and progress events. Urgent observations
can refresh working nodes, clean-listing authority, and BFS discovery, but never heal or degrade
coverage. After a terminal status, reads update working memory only: they emit no scan status and do
not rewrite the active snapshot.

## Known gaps

- T10's adapter-private volatile storage was replaced by the injected store in T15; the original
  volatile-only limit is historical, not a current gap. Persistent checkpoints can hold working and
  retained trees simultaneously, increasing memory and write volume during a rescan.
- Changing roots drops the previous active/retention state. Multiple simultaneous roots remain
  future work. T16 adds tempo facets; tags, artwork, and watchers remain later work.
- Continuous urgent I/O can starve the background scan; urgent responsiveness is deliberately
  prioritized. Independent threads do not remove kernel or shared-disk contention.
- Production drop detaches rather than joins. A worker finishes its current OS read before exiting;
  no shutdown bound is promised for kernel-hung I/O.
- Dedup matches the path as given. `a/b` and `a/./b` are different requests.
- Arena tombstones and the active clone remain until the next generation/process exit. The T13
  single-run, process-wide large-library memory and responsiveness measurements are recorded in
  `docs/acceptance.md`; they are not cross-machine benchmarks or index-only allocation figures.
- Counts summarize background readings, not a transactional filesystem snapshot. Concurrent mutation
  can leave file totals different from the published arena. Any background error keeps that
  generation `Degraded`; only a new generation retries it. There is no watcher in T10.

## Deviations

None from the listing contract. Natural order comes from `natord`, with exact display and raw-name
tie-breaks for deterministic ordering.

## Contract requests

The T10 cooperative drop/cancellation, superseded-scan terminal wording, and adapter-internal
observation request is resolved in `docs/contract-requests.md`. T11 still owns app startup and
stale-generation handling.

## New dependencies

No external dependencies. The crate uses `sb-core`, `natord`, and `log`, plus `tempfile` for tests.
The `sb-core` dev-dependency enables its existing `fakes` feature for `ManualClock`; production
constructors use `SystemClock` and the real filesystem reader.

Verification used `CARGO_TARGET_DIR=target/t10`: 36 tests pass, the 20 deterministic tests passed
ten consecutive runs, lib-only/all-target/workspace Clippy passes with `-D warnings`, and the full
`make check`, rustdoc, and `git diff --check` gates pass. Independent final review reported no
blockers.

T13 acceptance added the wide-listing sort regression and fixed its quadratic insertion path. All
37 crate tests pass, the 50,001-file real-composition release measurement passes with both nested
opens during `Building`, and the final `CARGO_TARGET_DIR=target/t13 make check` gate passes. Exact
measurements and limits are in `docs/acceptance.md`.

## T14: whole-library search (ADR-0029)

`FsLibrary::search(query: IndexSearchQuery) -> bool` mirrors `scan`'s cancellation and dead-worker
guards and queues `IndexRequest::Search` on the index worker. Accepted queries emit at most one
`AdapterEvent::IndexSearched`.

- **Source selection**: only the active `Arc<Snapshot>` answers, and only when coverage is
  `Complete`, the snapshot generation is the current generation, and the query's root and
  generation match. `Building`, `Degraded`, rescan, stale generations, and foreign roots emit
  nothing; working/retained/older snapshots are never searched. Post-terminal urgent reads update
  working memory only and cannot change results.
- **Latest wins**: `IndexState` tracks the newest app-issued `query_id`; older or duplicate queries
  are dropped and any newer query supersedes queued/in-progress work (valid or not). The first id
  may be zero. Starting a scan clears the in-progress search. Drop cancels at the next chunk boundary.
- **Cooperative chunking**: the worker examines at most `SEARCH_CHUNK` (512) arena nodes per pass
  and drains its queue between passes, so newer queries, observations, and rescans are never
  blocked. Before emission it re-checks the queue (analogous to scan publication, with a
  test-only `search_gate` mirroring `finish_gate`); a drained observation leaves the staged
  results pending, a newer query or rescan discards them.
- **Matching**: directories and audio files, excluding the root, matched with `sb_core`'s shared
  `find_match` against the lossy display name; `hit.matched` slices that name on whole-character
  boundaries. Hit paths join raw `RelPath` components onto the snapshot root.
- **Bounded deterministic top-N**: hits are ordered by `display_order(meta)` then raw full
  relative path (a total order, so arena insertion order cannot affect results). A max-heap of at
  most `query.limit` hits is maintained while scanning — the worst is evicted when a better hit
  arrives — and `truncated` is set iff any match was omitted. An empty term answers immediately
  with no hits.
- **Tests**: `src/tests.rs` covers Complete hits and ordering, Building/Degraded/stale/foreign
  rejection, post-terminal working updates, mid-iteration, out-of-order and duplicate-id supersede,
  query storms, rescan invalidation, insertion-order-independent top-N, Unicode whole-char ranges, empty
  terms, raw non-UTF-8 paths, the threaded emission boundary, and drop cancellation.
  `tests/library.rs` covers the public port end-to-end on a real filesystem, including stale
  query rejection, degraded rescans, query storms, Unicode ranges, and non-UTF-8 paths.

T14 verification used `CARGO_TARGET_DIR=target/t14-library`: 56 crate tests pass (33 unit + 23
integration), `cargo fmt -p sb-core -p sb-library` is clean, and Clippy over both crates with
`--all-targets --all-features -D warnings` passes.

## T15: resumable persistent snapshots (ADR-0031)

- `EntryMeta` carries `FileStamp`; filesystem stat remains in `sb-library::listing`, keeping `sb-core`
  contracts-only. `Arena::to_nodes` persists live raw relative nodes only, while `from_nodes` rebuilds
  display ordering and excludes tombstones, arena ids, and revision clocks.
- The first scan uses a stored `Building` resume generation when present, otherwise the next store
  floor. `Building` resumes counters, queue, visited/authoritative sets, working nodes, and retained
  nodes in the same generation. `Degraded` offers no resume generation and retries fresh. Retained
  nodes are merged before Complete as well as Degraded, covering urgent overlays and non-authoritative
  directories.
- Checkpoints run after 256 scan reads or 1 second, on degradation, and best-effort on drop. Urgent
  reads do not advance checkpoint read counters. Drop tracks `in_flight` and prepends it to `remaining`;
  removing that tracking would lose a popped-but-unread directory.
- Publish failure leaves the current Complete snapshot searchable in memory. Store health is reported
  from the injected store rather than hardcoded `Volatile`. Generations are monotonic per selected
  store; root-local and XDG histories are intentionally independent.
- Tests cover public-worker cancellation and resume, exact in-flight queue/counters, same-generation
  Building resume, fresh-generation Degraded retry, retained urgent overlays, and publish failure.
  The loaded-snapshot latest-wins/bounded/Unicode/stale-identity matrix uses this crate's fake store;
  real SQLite evidence is Building/Degraded resume search and process-restart ancestor reveal through
  `samplebrowser`, not a rerun of the full T14 frontend matrix. The current targeted suite is 40 unit
  + 23 integration tests; final workspace verification and release measurements are recorded in
  `docs/acceptance.md`.

## T16: Complete-only tempo enumeration and reindex

- `FsLibraryOptions` carries `reindex` and an optional thread-safe `Analysis` handle. Composition
  shares one engine with the app; `FsLibrary::new` keeps the no-background-analysis default.
- Every accepted new scan cancels older engine background work before publishing its status. The
  port's emission-barrier contract orders already-emitted old events ahead of that status or
  suppresses them, so the app's generation clear cannot be undone by late old Background work. Only
  zero-error `Complete` publication calls `FacetStore::retain` and creates a tempo enumeration from
  the arena's sorted root-relative files. `Building` and `Degraded` create none.
- The index worker submits at most `TEMPO_CHUNK` (64) requests per pass and drains its request queue
  between passes. Search retains priority, urgent observations stay responsive, and a rescan drops
  the remaining enumeration. Requests use `Priority::Background`, preserving interactive preemption.
  `IndexStatus.tempo_running` stays true after the last submission until `Analysis::background_idle()`
  confirms the engine drained; the worker polls with `PROGRESS_INTERVAL` rather than spinning, and a
  newer scan clears the previous generation's flag. `tempo_total` is the enumeration's file count and
  `tempo_completed` is `submitted - Analysis::background_pending()`, emitted through the same 250 ms
  throttle. Failures count as settled; Interactive work and superseded attempts do not move progress
  backward. Empty Complete snapshots start no tempo work.
- `--reindex` allocates a fresh generation, suppresses checkpoint resume, and clears facets on the
  index worker before traversal. Clear failure forces `Degraded` and reports one terminal error through
  separate state, not `progress.errors`, so checkpoints cannot poison a later resumed session. The
  store's generation fence invalidates old reads even when deletion fails; failover cannot hide an
  uncleared primary.
- Seven focused state tests cover bounded submission/cancellation, Complete-only retention,
  Building/Degraded silence, successful reindex clear, clear-failure degradation, status remaining
  running after failed submissions until background idle, and throttled settled/total progress. The
  targeted suite passes 47 unit + 23 integration tests; final evidence is in `docs/acceptance.md`.

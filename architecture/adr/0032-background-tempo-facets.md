# ADR-0032: Background tempo facets share the portable index

- Status: accepted
- Date: 2026-12-23
- View: adr_0032 (`architecture/images/adr/adr_0032.png`)
- Builds on: ADR-0006, ADR-0028, ADR-0029, ADR-0031

## Context

Filename snapshots are persisted, but tempo is computed only for the auditioned file and cached in
a 256-file process-local LRU. The browser cannot show BPM for the other files, and a restart loses
the work. This ADR starts with tempo only; tags, artwork, watchers, and multi-writer facet merging
remain separate decisions. A large library must not make startup wait for decoding, a cache warm-up must not
flood the frontend, and `--reindex` must not clear a large store on the UI thread.

## Decision

Share one root-bound store between `IndexSnapshotStore` and an injectable `FacetStore`. Facet identity
uses a lexically root-relative path, exact size/mtime, provider id/version, and facet kind. Schema v4
adds tempo rows with basis, confidence, tempo map, and a reindex-only generation namespace; peaks and
properties keep their existing LRU. The analysis engine receives the store on its worker, re-stats
before cache and provider emissions, and restarts a changing file at most three times. Exhausting
that budget fails only remaining unsuccessful facets with `file keeps changing`; kinds already
reported by an earlier attempt are not terminally failed.

`FsLibrary` injects the existing `Analysis` port. A new scan cancels older background work; only a
zero-error `Complete` publication prunes missing facets and enumerates that snapshot's files at
`Priority::Background`, 64 files per worker pass with request-queue checks between passes. Interactive
requests keep their existing preemption. Facet events update a per-path app cache and `TreeRow.tempo`;
static rows format file BPM without consulting a playhead map. The frontend drains at most 512 events
per tick until the queue is empty. `IndexStatus.tempo_running` stays true from Complete publication
until `Analysis::background_idle()` confirms that no background request is running or queued;
interactive requests do not count. The index worker polls that point-in-time query with a timeout,
not a busy loop, and the status bar appends `BPM indexing` until the final status. Background queue
dedupe is O(1), so submission does not become quadratic on a large library. `--reindex` suppresses checkpoint resume and clears tempo facets on the
index worker before a fresh generation. Clear advances and persists a facet-generation floor before
deletion, making older rows unreachable even when deletion fails; normal scans never advance that
floor, so ordinary restart hits remain reusable. Clear attempts primary and fallback but propagates
any primary failure, so fallback success cannot hide old rows. A clear failure degrades the current
scan without being persisted as a traversal error.

## Consequences

- Tempo survives restarts and library relocation with the same root-local/XDG fallback and locking as
  filenames. Cached values appear after the current scan reaches `Complete`, not from an older snapshot
  during `Building`.
- The existing decoder, provider policy, cancellation, and interactive preemption are reused. No
  snapshot clone or frontend SQLite read is introduced.
- Schema v4 needs a transactional, backed-up migration from v1/v2/v3. Intermediate v3 facet tables
  without the generation column are rebuilt with their rows preserved behind the new floor. Tempo
  serialization must validate paths, stamps, finite BPM/confidence, basis, and map spans. Non-tempo
  facets are not persisted yet. If both facet-floor metadata writes and the subsequent deletion fail,
  the current process remains fenced but old rows can become reachable after reopen because the
  persisted floor was not advanced; the clear reports an error rather than claiming success.
- Background result bursts are bounded per frontend tick. Failed tempo analysis remains a normal empty
  row, not a user-facing error. A corrupt stored facet is deleted and treated as a cache miss, not as
  a store-wide persistence failure. File deletion is pruned only after `Complete`.

## Alternatives considered

- **Read SQLite from `derive_view`** — rejected because synchronous facet I/O would stall the frontend.
- **Clone and send the whole active snapshot to the analysis engine** — rejected because large trees
  would be duplicated and the engine would need a second snapshot-owner port. The library already owns
  the arena and can enumerate it on its worker.
- **Delete the SQLite file for `--reindex`** — rejected because it is synchronous, destroys recovery
  evidence, and bypasses the store's collision/fallback rules. The worker clears facets and suppresses
  resume instead.
- **Persist every facet now** — rejected for this slice because peaks would dominate database size;
  tempo is the requested first facet and the contract remains generic for later providers.

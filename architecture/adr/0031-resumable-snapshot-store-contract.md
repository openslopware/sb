> **SUPERSEDED in part by ADR-0049 and ADR-0050.** The lock-lifetime sentences in "Root identity and
> fallback" ("A process falling back from root-local holds the XDG lock too, preventing two
> XDG writers", and contention on either lock reporting `Locked` as a sticky selection
> outcome) and the contention-failover behavior in "Checkpoint and generation rules" are
> replaced by per-operation sessions ([ADR-0049](0049-on-demand-index-sessions.md)): locks
> are held only while an operation runs, instances share one store, and contention propagates
> to the caller instead of disabling the primary. Crash-left bypass, read-only probing before
> read-write open, the generation and checkpoint rules, and the fallback tiers still stand.
> Body kept unchanged for history.

# ADR-0031: Resumable snapshot store contract and fallback semantics

- Status: superseded in part by ADR-0049 (lock lifetime, contention failover) and ADR-0050 (crash-left bypass); rest accepted
- Date: 2026-12-23
- View: adr_0031 (`architecture/images/adr/adr_0031.png`)
- Builds on: ADR-0027, ADR-0028, ADR-0029
- Narrows: ADR-0028's schematic store signatures and generation/checkpoint details

## Context

The volatile worker and Complete-only search source are proven (ADR-0029/0030). Persistence must keep that worker without making startup wait for a full tree load, losing retained subtrees on restart, or reusing a generation after a crash. ADR-0028's trait signatures were explicitly schematic. The current app also filters every index event and query by the exact browse-root string, while persistence must be keyed by canonical root.

## Decision

### Store contract and loading

- `sb-core` owns root-relative `IndexNode`, `FileStamp`, `LibrarySnapshot`, `ScanCheckpoint`, `StoredIndex`, and the synchronous `IndexSnapshotStore` port. `sb-index` owns SQLite, raw path/time encoding, migrations, locks, and fallback selection. Adapters name only the shared port.
- A store is bound to one canonical root. `generation()`, `resume_generation()`, and `persistence()` are cheap metadata queries used at adapter startup. `load()` reads full trees only on the index worker; checkpoint and publish writes also stay there. This keeps full cache loading off the frontend thread.
- `load()` returns active and checkpoint state together. `save_checkpoint()` replaces only checkpoint state. `publish()` atomically replaces active state and clears the checkpoint. Generations remain adapter-owned and monotonic in store metadata; publish does not allocate a second generation. The allocation floor is the maximum of recorded, active, and checkpoint generations: missing/older metadata is reconciled, v1 migration derives it from preserved state, and malformed app-owned metadata is quarantined. Late stale writes are no-ops and cannot replace newer nodes or clear a newer checkpoint. Equal-generation replacement is allowed only while a matching unpublished `Building` checkpoint exists above the active generation; equality with an active `Complete` generation, a terminal `Degraded` checkpoint, or a recorded allocation without that Building checkpoint is stale.
- Generation monotonicity is **per selected store**, not a distributed sequence across root-local and XDG. A second process using XDG has an independent history; consumers never compare generations emitted by different processes or stores. Returning to a store resumes its own floor.
- Nodes contain raw relative paths, kind, size, and optional exact mtime. Process-local arena ids, tombstones, and logical revision clocks are not persisted. Rebuilt arenas derive display names and ordering afresh. Non-normal aliases such as `dir//song` and `dir/./song` are rejected so distinct storage keys cannot collapse into one arena identity. Unix stores raw OS bytes; Windows uses versioned UTF-16LE with checked conversion rather than unchecked reconstruction of external BLOBs.

### Checkpoint and generation rules

- A checkpoint contains working **and retained** nodes, remaining queue, visited and authoritative sets, and scan counters. Urgent overlays during a scan are included, as ADR-0027 requires; retained nodes make their restoration safe after restart.
- Checkpoints are written at bounded read/time intervals, on degradation, and best-effort on cooperative cancellation. A cancel checkpoint puts the in-flight directory at the front of `remaining` and excludes its unread result, then emits no event. Kernel-hung I/O remains outside the shutdown guarantee.
- A `Building` checkpoint resumes the **same generation**, including counters and remaining queue. A `Degraded` checkpoint does not offer a resume generation: its working+retained nodes seed a fresh generation, resetting current errors so successful retries can publish. Clean listings still prove deletion; cancellation/degradation alone never deletes old data.
- Only a zero-error traversal publishes `Complete`. Retained nodes are merged using the authoritative-directory set before both Complete and Degraded outcomes, so urgent overlays and resumed scans cannot drop uncontradicted subtrees. Publish failure leaves a usable in-memory Complete snapshot and degrades persistence health independently. Search continues to follow ADR-0029's coverage rule. SQLite metadata/I/O failures mark the primary `Unavailable` and fail over without lowering the cached generation floor; invalid caller DTOs do not disable a healthy store.
- Crash-left recovery state is preserved rather than automatically recovered in the media root. Any existing WAL/SHM sidecar is bypassed before SQLite open because even a read-only WAL probe can create or update SHM before the schema version is known. A hot rollback journal that makes the read-only ownership probe fail also selects fallback without read-write recovery. Root DB/sidecar bytes and names remain unchanged and the fallback stays writable. Missing-main creation rejects orphaned WAL/SHM/journal artifacts by the same rule. External SQLite recovery is required before reusing that root-local store; corrupt stores that can be classified without recovery are quarantined with their sidecars.

### Root identity and fallback

- Composition canonicalizes only the persistence identity. The app, session store, settings, status events, and search keep the original browse-root string. Relative nodes are joined to that echoed root at the adapter boundary, so symlinked and `.`-containing aliases restore and reveal correctly.
- Root-local SQLite uses an app-owned `.samplebrowser` marker and relative paths. Unknown collisions are never overwritten. Symbolic links at the index directory, marker, database, or WAL/SHM/journal sidecars are bypassed, and SQLite opens use `NOFOLLOW`. XDG fallback is keyed by a hash of raw canonical-root bytes and stores that root for collision detection. Explicit memory is the last resort.
- Existing databases without WAL/SHM recovery state are probed read-only before any read-write open, migration, or WAL configuration, so newer/foreign stores do not gain sidecars or journal recovery from an older client. Existing WAL/SHM state is bypassed before that probe. Root and XDG writer locks are separate files outside the media root. A process falling back from root-local holds the XDG lock too, preventing two XDG writers. Contention on either lock reports `Locked`; other root-local failures report `XdgFallback`; total persistence failure reports `Unavailable`.
- A fallback wrapper disables a failed primary dynamically, retries the operation on fallback, preserves generation monotonicity, and reports health changes. Schema/filter/encoding versions invalidate independently. Newer versions are left untouched; supported migrations are transactional and backed up. Live backup uses SQLite consistency mechanisms, not copying a WAL database naively.

## Consequences

- Startup performs bounded store selection and metadata reads, not a full snapshot load. Large checkpoint writes can still contend for disk with interactive reads; worker independence does not eliminate filesystem contention.
- Root-local writing supersedes the temporary no-root-writes constraint. Scan exclusion now protects the app-owned database and its sidecars.
- Checkpoints can contain two trees during a rescan, increasing temporary memory and write volume. This is intentional to avoid data loss; later compaction must preserve the same recovery invariants.
- Facet persistence can enumerate `LibrarySnapshot` and attach facets to the existing node stamp
  without changing path identity or persisting the runtime root.

## Alternatives considered

- **Load the full store before spawning workers** — rejected because it makes startup wait for cache size and corruption handling.
- **Resume every checkpoint in a new generation** — rejected because counters/queue identity become ambiguous and old errors can prevent a clean retry forever.
- **Checkpoint only scan-origin nodes** — rejected because urgent overlays would be lost or could suppress retained restoration after restart.
- **Canonicalize the app root everywhere** — rejected because exact root-keyed sessions, settings, status filters, and search reveal would break for aliases.
- **Copy SQLite files for backup** — rejected while WAL is active; use SQLite backup/VACUUM INTO so sidecars are included consistently.

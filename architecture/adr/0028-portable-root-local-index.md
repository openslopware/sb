> **SUPERSEDED in part by ADR-0049.** The single-writer lock lifetime ("Initially enforce
> one writer per canonical root with an interprocess lock outside the media root; a second
> process uses the XDG fallback or volatile memory and reports why") and the clause "SQLite
> busy/lock failure also disables root-local persistence rather than risking a write" are
> replaced by per-operation sessions ([ADR-0049](0049-on-demand-index-sessions.md)): the
> flock is held only during an operation, instances share the store, and contention
> propagates instead of disabling persistence. Everything else — root-local layout, path
> encoding, generations, checkpoints, freshness — still stands. Body kept unchanged for
> history.

# ADR-0028: Make the metadata index portable with the library

- Status: superseded in part by ADR-0049 (single-writer lock lifetime); rest accepted;
  amended 2027-01-02: persisted facets also match when size and whole-second mtime agree and
  either mtime has no sub-second part. Copy tools and some filesystems truncate mtimes, which
  otherwise forces a full re-analysis of a copied library. Two precise mtimes must still match
  exactly; a same-size edit within the same second can go unnoticed when one is truncated.
- Date: 2026-12-23
- View: adr_0028 (`architecture/images/adr/adr_0028.png`)
- Narrows: ADR-0006's index location and keying; extends its closed facet model later for tags/artwork. The analyzer SPI, lanes, and provider versioning remain unchanged.

## Context

ADR-0006 planned SQLite under `$XDG_CACHE_HOME`, keyed by absolute path, size, mtime, provider, and provider version. That works for one installation but cannot be reused after copying a library to another root or client. The next iterations also need file stats, container tags, BPM from several providers, stream properties, and potentially large album artwork.

A root-local index introduces read-only roots, corrupt or newer-schema files, simultaneous clients, live copies, non-UTF-8 names, long scans that span sessions, and files changing while metadata is extracted. The current `FacetStore` and `Engine::with_store` are crate-private, and the analysis port accepts explicit paths only, so persistence and background enumeration need an explicit shared contract.

## Decision

**Use shared storage ports, a root-local relative-path SQLite primary index with XDG fallback, and resumable generations.**

### Ownership and contract

- Put SQLite, migrations, and path encoding in an `sb-index` support crate. `sb-library` and `sb-analysis` name only `sb-core` traits; the composition root injects the same concrete store as each required trait. No new sibling dependency is introduced.
- Define two worker-only synchronous ports in `sb-core` (schematic, not final signatures):

```rust
trait IndexSnapshotStore: Send + Sync {
    fn active(&self) -> Result<Option<Arc<LibrarySnapshot>>, StoreError>;
    fn load_checkpoint(&self) -> Result<Option<ScanCheckpoint>, StoreError>;
    fn save_checkpoint(&self, value: &ScanCheckpoint) -> Result<(), StoreError>;
    fn publish(&self, value: &LibrarySnapshot) -> Result<Generation, StoreError>;
}

trait FacetStore: Send + Sync {
    fn get(&self, file: &FileStamp, key: &FacetKey) -> Result<Option<Facet>, StoreError>;
    fn put(&self, file: &FileStamp, key: FacetKey, value: Facet) -> Result<(), StoreError>;
}
```

- `LibrarySnapshot` is immutable and iterable by relative path/kind/file stamp. Background analysis calls `active()` on its own worker to enumerate files, then uses the existing per-path `Analysis` requests. This supplies the enumeration path that an adapter-private tree would otherwise lack.
- Move/generalize the current private absolute-path `FileStamp` and `FacetKey` into the shared contract. Make the analysis engine's store-injection constructor public. Next-iteration tag/artwork facets also require typed `sb-core` values and `Basis::Tag` alongside `Signal` and `Name`.
- Provide volatile memory implementations of both ports. A read-only, locked, or colliding root uses the XDG fallback; if that is unavailable too, browsing, scanning, searching, and analysis continue in memory. Persistence health is reported separately from scan health.

### Location and schema

- Store an app-owned hidden index such as `.samplebrowser/index.sqlite` in the media root. Canonicalize CLI and saved roots once in the composition root. Persist only validated raw relative `OsStr` components; join them to the canonical runtime root at the adapter boundary and never persist that root.
- Separate `nodes` (relative path, parent, display name, kind, size, mtime, generation), typed `facets` (path, kind, provider id/version, file stamp, versioned value, confidence/basis), `scan_errors`, traversal checkpoints, and `meta` (schema, filter, path-encoding, and generation versions). Do not add a column per future metadata type.
- Explicitly exclude the app-owned index directory and its journal/WAL/artifact files by relative path. If a user-created file or directory collides with that path, do not overwrite it; warn and use memory/XDG instead.
- Keep artwork and other large values out of the filename tree and lazy-load them through a separate artifact table or content-addressed files below the index directory. Preserve raw container tags alongside normalized typed facets, and retain all BPM providers rather than collapsing tag/name/signal claims too early.

### Generations, checkpoints, and freshness

- A `Building` generation checkpoints its nodes, remaining traversal queue, and errors in short transactions at a bounded count/time interval. It is resumable but not active. A crash rolls back to the last checkpoint; cancellation leaves a checkpoint for the next startup instead of restarting a long first scan from zero.
- A traversal with zero directory or per-entry errors becomes `Complete` and atomically publishes a new active snapshot. A traversal ending with any such error is `Degraded`: the previous active snapshot remains published, fresh nodes/errors stay in the resumable checkpoint and current working memory, and failed paths are retried later. Neither cancellation nor degradation deletes old, unscanned subtrees or their facets.
- Facets are retained and revalidated independently by relative file stamp and provider version. Missing-file facet deletion happens only after a complete scan confirms the path is gone.
- Treat size + mtime as an invalidation heuristic, not proof of identity. Re-stat during startup reconciliation and before facet use; stat before and after tag/BPM/art extraction and discard or retry if the file changed. Changes after a completed scan remain stale until another scan because there is no watcher initially. Equal-size/mtime-preserving rewrites can require a later content hash or manual rescan.
- Use short transactions and cooperative cancellation. Initially enforce one writer per canonical root with an interprocess lock outside the media root; a second process uses the XDG fallback or volatile memory and reports why. SQLite busy/lock failure also disables root-local persistence rather than risking a write. Simultaneous writers across synchronized clients are unsupported initially and must never silently erase newer or unknown facets.
- Copying a live database requires a close, checkpoint, or SQLite backup; WAL sidecars are part of the database state.

## Consequences

- Writing beside user media is a new convention. Relocating or copying the root can reuse the index, but existing shelves and session state still contain absolute paths and do not become portable as a side effect.
- Supported older schemas migrate transactionally with a backup. A corrupt app-owned index can be quarantined and rebuilt without preventing startup. An unknown or newer schema is left untouched and used read-only or bypassed for memory/XDG—never overwritten by an older client. Schema, traversal-filter, and provider versions invalidate independently.
- Same-OS relocation is the initial portability guarantee and preserves raw `OsStr` components losslessly. Cross-OS reuse is not guaranteed initially; it requires an agreed Unicode subset or a more complex encoding contract for arbitrary non-UTF-8 names. Search normalization never alters path identity.
- The index is a derived, best-effort cache, not a live database of the filesystem. Status must distinguish `Building`, `Complete`, `Degraded`, and persistence unavailable/locked so users do not mistake a partial or stale snapshot for complete freshness.

## Alternatives considered

- **XDG absolute-path cache as the primary index** — rejected because absolute paths and local file identities do not travel with the library. XDG is retained only as the chosen read-only/locked-root fallback.
- **Whole-tree JSON/TOML snapshot** — simple to inspect, but requires repeated whole-file rewrites, gives no indexed facet queries, and makes large artwork and crash-safe incremental updates awkward.
- **Content hash as the only file identity** — strong against same-size/mtime-preserving rewrites and useful for deduplication, but hashing every file during a filename scan is too expensive for the first iteration.

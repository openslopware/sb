# sb-index handoff (T15, T16)

## Done

`sb-index` implements the `sb-core` `IndexSnapshotStore` port without depending on another sibling
crate. `open_stores(canonical_root, xdg_dir, lock_dir)` selects a root-bound store and returns an
optional warning; `VolatileIndexStore` is also public for an explicit memory-only composition.

- **Root local:** `<root>/.samplebrowser/index.sqlite`, guarded by an app-owned `marker`. Nodes are
  relative, so moving the whole library moves a reusable filename snapshot. The runtime root is not
  written into root-local metadata.
- **XDG fallback:** `<xdg_dir>/samplebrowser-index/<sha256-root>.sqlite`, with the raw canonical root
  in metadata for collision detection. Node paths remain relative; only the store key is root-specific.
- **Memory:** dynamic failover and total persistence failure continue in memory. `Locked`,
  `Unavailable`, `RootLocal`, and `XdgFallback` health is independent of scan coverage.
- **SQLite:** schema v4, transactional v1/v2/v3→v4 migration with a pre-migration `VACUUM INTO` backup, WAL,
  exact size/mtime seconds+nanoseconds (including pre-epoch), active snapshots, and complete
  working+retained/queue/set checkpoints. Full loads use one read transaction on the index worker;
  generation/resume/health metadata queries are cheap.
- **Recovery:** the allocation floor is the maximum of recorded, active, and checkpoint generations.
  Missing/older metadata is reconciled, v1 derives a missing floor from preserved state, and malformed
  app-owned metadata is quarantined. A cached floor never decreases at runtime. Stale checkpoint and
  publication calls are no-ops and cannot clear newer recovery state. Equal-generation replacement is
  allowed only for a matching unpublished `Building` checkpoint; terminal `Degraded` and active
  `Complete` generations reject late equal writes.
- **Safety:** existing DBs without WAL/SHM recovery state are probed read-only before read-write open,
  migration, or WAL setup. Any WAL/SHM sidecar is bypassed before probing because SQLite can
  create/update SHM even for a read-only WAL open. Symlinked index directories, markers, DBs, and
  WAL/SHM/journal sidecars are bypassed; SQLite opens use `NOFOLLOW`. Unknown/newer stores are left
  untouched. Crash fixtures prove crash-left WAL and verified hot-journal fallback with byte/name
  preservation and no SHM creation, including orphaned sidecars when the main DB is missing. Hot-journal probe failure falls back without write recovery.
  Corrupt stores classifiable without recovery are quarantined with sidecars. Live backup uses
  `VACUUM INTO`, not a naive WAL-file copy.
- **Paths:** non-normal aliases such as `dir//song` and `dir/./song` are rejected. Unix uses raw OS
  bytes (encoding v1); Windows uses checked UTF-16LE (encoding v2), including unpaired surrogates,
  without unchecked reconstruction of external BLOBs. Cross-OS reuse is not promised.
- **Locking:** root and XDG `flock` files are separate and outside the media root. A root-local
  fallback holds both. Contention on either reports `Locked`, including when only the XDG lock is
  contended. `lock_dir == None` uses the system temp directory.

## Contract guarantees

| Guarantee | Implementation |
|---|---|
| Startup does not load the whole tree | Selection and metadata probes are bounded; `load()` is called by the library index worker. |
| A copied root-local library reuses filenames | Only validated relative node paths and stamps are stored; no runtime root is required. |
| Older workers cannot erase newer state | Generation floors and stale-write no-ops cover active nodes, checkpoints, and metadata. |
| Persistence failure is nonfatal | The fallback wrapper retries in memory and preserves a monotonic generation floor; SQLite failures mark `Unavailable`. |
| Invalid caller DTOs do not disable a healthy store | Validation errors are distinguished from a primary that has marked itself unavailable. |
| Newer/foreign DB inspection does not write | WAL/SHM state is bypassed before open; other DBs are probed read-only. Crash fixtures compare DB, WAL/journal, and sidecar names and bytes. |
| Backups are consistent during WAL writes | `VACUUM INTO` creates a transactionally consistent independent DB. |

## Known limits and deviations

- Generations are monotonic **per selected store**, not a distributed sequence across root-local and
  XDG. A second process using XDG has an independent history; consumers must not compare generations
  across processes or stores.
- XDG is selected at startup. Runtime failure of an already selected primary fails over to memory, not
  to a lazily opened XDG store. Health becomes `Unavailable`, or `Locked` for SQLite contention.
- Crash-left WAL/SHM and hot rollback journals are preserved and bypassed, not automatically recovered.
  External SQLite recovery is required before that root-local DB can be reused; fallback history is
  independent.
- `FsLibrary` drop is deliberately nonblocking and does not join workers. A worker can retain the store
  and writer lock while finishing its cooperative checkpoint; kernel-hung I/O has no shutdown bound.
- `backup_to` is crate-internal for migration and consistency tests. There is no public backup/restore
  CLI yet.
- Collision handling rejects static symlink/path cases; it is not a defense against a malicious actor
  concurrently swapping parent directories or hard-linking database files. App writer locks coordinate
  cooperating processes, not hostile filesystem mutation.
- Reindex fencing across reopen is conditional if both facet-floor metadata writes fail **and** the
  facet deletion also fails. The advanced local floor still hides old rows in the current process and
  the clear reports an error, but the persisted floor can remain unchanged, making old rows reachable
  after reopen. A successful metadata retry or deletion removes this ambiguity.
- T16 persists tempo facets only. Tags, artwork, other facet kinds, watchers, and multi-writer facet
  merging remain later work. Peaks and properties are not written to SQLite.

## Dependencies

Exact workspace versions: `rusqlite = "=0.44.0"` with `default-features = false` and `bundled`,
`fs2 = "=0.4.3"`, and `sha2 = "=0.11.3"`. The crate otherwise uses `sb-core` and the standard library.

## Verification

`CARGO_TARGET_DIR=target/t15-core cargo test -p sb-index` passes **54 tests**, covering round trips,
raw paths/stamps, relocation, XDG keying, plain and symlink collisions, corrupt quarantine and
hot-journal preservation, crash-left WAL/SHM bypass without side effects, newer schemas/filter/encoding
(including live WAL), v1 migration with present/missing generation metadata, stale and
terminal-generation writes, independent
invalidation, locks and lock pairing, dynamic fallback/health, volatile behavior, and live backup
consistency. The current targeted run also passes 97 `sb-core` tests and 40 `sb-library` unit + 23
integration tests. Final workspace Clippy/tests, independent review, LikeC4 validation, and release
measurements are recorded in `docs/acceptance.md`.

## T16: portable tempo facets

- `FacetStore` is implemented by SQLite, volatile memory, the selection wrapper, and dynamic
  failover. Tempo identity is root-relative path + exact size/mtime + provider id/version/kind.
  Reads reject stale stamps; writes validate BPM, confidence, basis, and tempo-map spans.
- Schema v4 adds the `facets` table and backs up v1/v2/v3 databases before migration. Intermediate v3
  tables lacking the generation column are rebuilt transactionally, with old rows preserved at
  generation 0 behind floor 1. Rows carry a reindex-only generation namespace; ordinary reopen/scan
  reuse keeps the same floor. `retain` prunes
  missing paths only when called by the library after a zero-error `Complete` scan.
- `clear` advances a local and persisted generation floor before deletion, retrying the meta write once
  and attempting deletion even after a meta failure. A persisted floor makes old rows miss after reopen
  even when deletion fails; fresh rows use the new floor and clean older identities on write. The
  conditional double-meta-write-plus-delete failure limit is listed above.
- Failover clear is deliberately stronger than ordinary writes: it attempts primary and fallback, but
  any primary failure is returned. A successful volatile clear cannot hide old primary rows. Stored
  row corruption deletes only that facet and returns a miss; actual SQLite failures still degrade health.
- The targeted T16 suite passes 62 tests, including normal reopen hits, failed-clear fencing across
  reopen, stamp/provider/retention invalidation, v2/v3→v4 migration with missing and compatible
  generation columns, corrupt-row recovery, and clear failover. Final workspace and release evidence is recorded in `docs/acceptance.md`.

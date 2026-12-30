# ADR-0049: On-demand index sessions share the store between instances

- Status: accepted; amended by ADR-0050 (filesystem-aware journal mode, native crash recovery)
- Date: 2026-12-30
- View: adr_0049 (`architecture/images/adr/adr_0049.png`)
- Supersedes in part: ADR-0028 (single-writer lock lifetime), ADR-0031 (lock lifetime and
  contention failover)
- Builds on: ADR-0028, ADR-0031, ADR-0032

## Context

The index store was opened once at startup and held — SQLite connection, WAL sidecars, and
the interprocess flock — for the whole process lifetime (ADR-0028/0031). A second instance
therefore always fell back to the XDG store (a divergent database for the same root) or
volatile memory, even while the first instance sat idle. Two facts sharpen the problem: every
launch rescans and republishes, and the tempo analysis engine writes facets through the same
store long after the initial scan, so the app has no real "read-only browsing" state; and the
crash-left recovery rule (bypass any store with WAL sidecars present) relies on the flock
being the liveness signal, which only works if every open connection holds it.

## Decision

- **Burst sessions with idle release.** An operation reuses the live session or opens a
  fresh one — exclusive flock, recovery-state classification, fully re-validated read-write
  open — and a background reaper closes sessions that idle out (~2 s). The lock is held
  across bursts of operations but released whenever the instance is idle, so instances take
  turns instead of one instance owning the store for its lifetime. Version re-validation
  happens on every open, not every operation: while the flock is held no other cooperating
  instance can open the store, so the database cannot change underneath a live session.
- **Every open re-validates.** The full read-only probe (schema, filter, encoding, XDG root
  collision) runs before every read-write open, so a store migrated, replaced, or corrupted
  by another instance between operations is migrated, bypassed, or quarantined before any
  pending write is applied. Generation and facet-generation floors are refreshed from meta on
  every session open and never lowered in-process.
- **Crash-left classification keeps the flock as the liveness signal.** Lock acquired plus
  WAL sidecars present means no live cooperating process holds the database: crash-left
  recovery state, bypassed untouched (the ADR-0031 rule stands). Lock contended means a live
  session exists: wait with backoff up to a bounded timeout, then report contention. An
  external tool holding the database without taking the flock is indistinguishable from
  crash-left and is bypassed — the safe direction.
- **Sessions open read-write, even for reads.** A read-only connection closing as the last
  connection cannot checkpoint the WAL and leaves `-wal`/`-shm` behind (verified
  empirically), which would poison the crash-left classification for the next opener. The
  read-only probe inside the open still runs first, so newer or foreign stores gain no
  sidecars from inspection; read operations simply call only read methods on the session.
- **Contention propagates; store failures fail over.** Lock and SQLite contention is
  transient between sessions: the operation error reaches the caller (which logs and retries
  at its next interval) and the primary stays enabled, so reads and writes never split
  between primary and fallback. Non-contention store failures keep the ADR-0031 failover:
  disable the primary, serve the volatile fallback, preserve the generation floor.
- **The startup probe tries once.** Selection and warnings are produced eagerly as before. A
  contended startup lock leaves the selection unverified; the first operation re-verifies
  with a bounded wait (2 s) and switches to the XDG tier if the root-local store stays
  contended or fails to open, so a mixed-version instance never stalls behind an old-version
  lock holder.
- **Divergence reload in the library.** Before a scan's terminal persist, the index worker
  compares the store floor with its scan generation; if the store advanced, the pending
  publish or checkpoint is skipped and the published snapshot is reloaded. Scan allocation
  refreshes the floor from the store first.

## Consequences

- Multiple instances share one root-local index. The lock is held across operation bursts
  and released ~2 s after the last operation, so a second instance waits out an active burst
  (up to the 30 s contention timeout, then reports contention) and takes over once the first
  instance idles. Readers do not run concurrently with a writer in this increment.
- A fresh session open costs ~700 µs measured locally (more on network mounts); operations
  within a burst reuse the connection at in-process query cost. This matters on slow
  storage: strictly per-operation opens made each facet lookup cost ~30 ms over NFS,
  stretching a 16k-file tempo enumeration to many minutes; burst sessions reduce that to one
  open per burst. Facet write batching remains deferred: a write-behind buffer would change
  durability semantics and needs its own measurement.
- Concurrent scans of the same root can allocate the same generation; the database-side
  stale checks make one publish a no-op, and the loser reloads the published state at scan
  end with a warning logged.
- Mixed-version instances are safe in both directions: an old-version instance holds the
  flock for its lifetime, so a new-version instance waits out its verification bound once and
  moves to the XDG tier; an old-version instance starting while a new-version session runs
  falls back as before.
- External tools (a sqlite3 CLI) holding the index open cause a bypass (false-positive
  crash-left classification); documented and safe.

## Alternatives considered

- **Strictly per-operation sessions** — the first increment of this decision; replaced by
  burst sessions because per-lookup opens over network mounts made each facet lookup cost
  ~30 ms, stretching a 16k-file tempo enumeration to many minutes per launch.
- **Read-only connections for read operations** — rejected: a read-only last close cannot
  checkpoint and leaves WAL sidecars behind, poisoning the crash-left classification for
  every subsequent opener (verified empirically).
- **Shared (SH) flock for readers** — rejected: any exclusive probe is blocked by any shared
  holder, so probe-first classification serializes readers anyway; one exclusive lock per
  operation is simpler and sound.
- **Lock-free reads with sidecar-based liveness** — rejected: readers keep sidecars alive
  invisibly, so a later opener misclassifies them as crash-left and diverges to the XDG
  store.
- **Write-behind facet batching** — deferred, not rejected: ~700 µs per put fits the
  decode-bound analysis cadence; batching changes durability semantics and needs its own
  measurement first.

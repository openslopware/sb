# ADR-0050: Delegate crash recovery to SQLite and choose the journal mode per filesystem

- Status: accepted
- Date: 2026-12-30
- View: adr_0050 (`architecture/images/adr/adr_0050.png`)
- Supersedes in part: ADR-0031 (crash-left bypass rule)
- Amends: ADR-0049 (journal mode is now filesystem-aware)
- Builds on: ADR-0028, ADR-0031, ADR-0049

## Context

ADR-0031 chose to bypass any store with crash-left recovery state (WAL sidecars, hot
rollback journal) rather than let SQLite recover it, preserving the bytes for forensics. In
practice this created a permanent-fallback failure mode: one unclean exit left sidecars,
every later launch bypassed root-local, and the app ran on the XDG fallback (or volatile
memory) — losing all persisted state, including tempo facets, until someone deleted the
sidecars by hand. The reporter's library lives on NFSv4 (`local_lock=none`), where WAL's
shared-memory wal-index is fragile and every read-only open creates sidecars, making the
bypass trigger frequently. A spike on that mount (140 MB database, 17k rows x 8 KB blobs)
measured: session open 0.8 ms in rollback-journal mode vs 7.9 ms in WAL; publish 3.11 s vs
4.38 s; crash mid-publish leaves a hot journal that a read-write reopen recovers
automatically in 0.16 s (17.6 MB journal), deleting it and restoring consistency.

## Decision

- **Journal mode follows the filesystem.** Local disks keep WAL; detected network
  filesystems (NFS, CIFS/SMB, 9P, Ceph, AFS, CODA, NCP — via `statfs` magic) use the
  rollback journal (`journal_mode=delete`). The mode is set at every open and converted if
  the file last saw a different one; the conversion runs under the interprocess lock.
  Windows keeps WAL (no statfs; same limitation as before).
- **Crash recovery is delegated to SQLite.** The application no longer bypasses stores with
  recovery state. Open flow: a clean database gets the read-only probe guard (newer or
  foreign stores are bypassed before any read-write open touches them); a database with
  recovery state, or one whose probe cannot read (a hot journal needs write access), is
  opened read-write directly so SQLite recovers natively — but only over a valid SQLite
  header read as plain bytes, so corrupt files and their recovery state stay untouched. The
  schema/filter/encoding versions are validated on the read-write connection before any
  application-level write. A successful recovery surfaces as a notice ("recovered
  crash-left state … natively").
- **Busy timeout raised from 1 s to 10 s.** In rollback-journal mode readers and writers
  exclude each other; the spike measured a writer waiting 1.8 s behind a 2 s read
  transaction and readers blocked for a ~3.5 s republish on NFS. The longer wait lets these
  resolve by waiting instead of erroring. The interprocess flock still bounds whole
  operations (30 s contention timeout).
- **Accepted tradeoff:** in rollback-journal mode readers and writers exclude each other.
  Measured on the reporter's NFS mount: small writes (facet puts) block readers ~4 ms; a
  full republish blocks readers for its whole ~3.5 s; writers wait behind long reads
  (~1.8 s measured). Accepted because writes are rare and user-serialized. Cooperating
  instances still serialize on the interprocess flock.
- **Known tradeoff:** recovering a newer-version database that has crash-left state may
  checkpoint its WAL once (a format-stable page copy) before the post-open version check
  bypasses it; schema writes never happen on a newer database, because validation precedes
  every application-level write.

## Consequences

- The permanent-fallback/amnesia failure class is gone: crash residue heals on the next
  launch instead of poisoning the store until manual cleanup.
- The sidecar-classification code (bypass decisions, `recovery_sidecar_present` routing in
  the session layer) is deleted; `recovery_sidecar_present` remains only as an open-flow
  router inside sb-index.
- Orphaned sidecars without a main database are still refused at creation (unknown files are
  never overwritten), and corrupt files with recovery state stay untouched via the header
  check.
- Reader/writer exclusion in rollback mode is bounded by the busy timeout; a second
  instance browsing during a republish waits rather than errors.

## Alternatives considered

- **Keep the application-level bypass** — rejected: it caused the permanent-fallback
  amnesia chain on network mounts and duplicated recovery logic SQLite already has.
- **Standalone database server** — rejected: violates the portability requirement (the
  index must travel with the library).
- **redb / LMDB** — rejected for now: both are mmap-based and inherit the NFS problem, and
  redb's key-value model would require rewriting the store layer. Revisit if the library
  moves to local disk and a pure-Rust engine is wanted.

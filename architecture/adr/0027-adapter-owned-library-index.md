# ADR-0027: Keep the whole-library index behind the Library port

- Status: accepted
- Date: 2026-12-23
- View: adr_0027 (`architecture/images/adr/adr_0027.png`)
- Builds on: ADR-0001 (ports and adapters), ADR-0005 (synchronous core, asynchronous adapters), ADR-0006 (background analysis)
- Superseded by: ADR-0029 (search-source selection and partial-index coverage only)

## Context

The browser currently retains only visited directory listings. `FsLibrary` has one FIFO worker, so putting a recursive scan on that worker would delay every on-demand open behind it. The app also ignores unsolicited listings, restore waits for all `Loading` directories, and the event queue is unbounded. Emitting one event per scanned file would therefore move the stall onto the frontend thread.

The new index must contain the whole filename tree in memory, start without delaying the UI, allow unvisited directories to open during the scan, expose scan state in the status bar, and support whole-library search and metadata later. The default root can be `$HOME`, so traversal scope and filesystem contention are acceptance criteria, not implementation details.

## Decision

**Keep index ownership inside `sb-library`, behind the `Library` port.**

- Split the adapter into an **interactive listing worker** and a **background index worker**. `list(dir)` remains urgent and independent; a new non-blocking `scan(root)` starts cache loading and reconciliation. Neither worker queues behind the other. A kernel-hung filesystem can still stall both, and shared-disk contention can slow both; the guarantee concerns userspace queueing, not impossible latency bounds.
- `App::new` calls `scan(root)` once, then makes the existing urgent root/restored-directory `list` calls. An urgent observation is also sent to the index worker. Duplicate in-flight reads during startup are allowed; deduplication is an optimization, never a correctness dependency.
- The index worker owns the complete in-memory tree. The existing lazy `sb-app::Tree` remains the representation of visible/expanded rows; it does not consume unsolicited scan listings or mark directories `Loading` because of background work.
- Scanner and interactive listings share the same classification, filtering, and sorting code. The first scope is the current browser-visible set: directories and supported audio, with empty directories included. Symlinked directories and special files are not traversed; symlinked files are followed. The app-owned index path is excluded explicitly. Indexing literally all filenames is outside this decision and would require a new reveal/activation design before whole-library search is exposed.
- Use an arena-based working tree: stable node ids, parent/children lists in display order, and a raw relative-path-to-node lookup. Raw `OsStr` components are identity; lossy display names and normalized search text are separate, with a raw-name tie-break for deterministic ordering.
- Each `scan(root)` increments a scan generation. A shared adapter-owned atomic assigns each directory observation a logical revision when its read starts. Events carry generation, relative directory, and revision, so an older observation cannot overwrite a newer one merely by finishing later. Urgent observations update working memory and the next scheduled checkpoint, not SQLite on every navigation.
- Traverse iteratively, breadth-first, with cooperative cancellation. Publish throttled progress (about 4 Hz), never per-file events. Scan status is a dedicated `ViewModel` field, separate from transient last-message-wins `status`. Directory and per-entry failures produce a persistent degraded count/summary; individual errors go to the log/store rather than thousands of status messages.
- Add asynchronous, latest-wins `search(query)` when whole-library search is implemented. Results are bounded and carry a query id, generation, and coverage (`Partial`, `Complete`, or `Degraded`). Selecting a hit reveals it by urgently listing and expanding its ancestors, then moves the cursor; the existing visible-row search remains a separate mode.
- Dropping the adapter signals cancellation and prevents new directory work. The worker checkpoints at the next cooperative directory/transaction boundary and exits; the frontend never waits for the remaining scan. A hard shutdown time bound is impossible for kernel-hung I/O and must not be promised.

## Consequences

- The first slice changes `sb-core` contracts/events/fakes, `sb-library`, composition/startup wiring, and a small status field/renderer in `sb-app`/`sb-egui`. Contract changes go through `docs/contract-requests.md` under the repository rules. The visible tree, cursor restore, and session format can remain unchanged.
- The adapter owns the harder problems: mutable-versus-published snapshots, query consistency, observation revisions, persistence, and cancellation. These stay out of the deterministic app core.
- Independent threads do not eliminate filesystem contention. Throttle or pause the index worker while urgent reads are active, and test slow/network filesystems rather than assuming separate workers guarantee latency.
- Search before a complete scan must be labelled partial or deferred asynchronously. “Scan complete” means a best-effort traversal finished without directory or per-entry errors, not that a watcher keeps the tree live. Startup reconciliation, urgent observations, and metadata-use revalidation provide freshness until a watcher or manual rescan is added.
- Future background analysis enumerates files through the shared immutable snapshot port in ADR-0028; it does not need a sibling dependency on `sb-library`. Synchronous search inside `sb-app` or an index-driven visible tree would still revisit this decision.

## Alternatives considered

- **Literally all filenames** — rejected for the first slice. It increases the default `$HOME` scan/persistence scope and non-audio hits cannot be revealed or activated by the current tree without additional product semantics.
- **Option B: app-owned immutable snapshots plus versioned on-demand overlays** — enables synchronous in-core search and index-driven visible rows, but requires generation/revision merging, restore changes, careful snapshot swaps, and protection against stale scan results overwriting newer openings. Deferred unless those capabilities are required.
- **One worker with urgent-priority queueing** — smaller, but an urgent open still waits for a cache load, current huge directory read, or stalled network filesystem. It does not provide the required independence.
- **Shared mutable `RwLock` tree** — rejected for the app core under ADR-0005; it adds lock contention and nondeterministic tests. Any short-lived synchronisation should remain inside the adapter.

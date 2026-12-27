# ADR-0029: Use the index for search only when it is Complete

- Status: accepted
- Date: 2026-12-23
- View: adr_0029 (`architecture/images/adr/adr_0029.png`)
- Supersedes: ADR-0027's search-source selection and partial-index coverage behavior only

## Context

ADR-0027 allowed asynchronous search against the index worker's partial working tree while a scan was running. That would require callers to interpret partial or degraded coverage and could return names that are absent from the browser's current state.

The desired behavior is simpler: a Complete index answers whole-library searches; while a scan is running, searching uses the file browser's existing state.

## Decision

- When the current scan state is `Building` or `Degraded`, search uses the existing synchronous visible-browser-state search in `sb-app`. No index query is issued and no partial index results are presented.
- Only when the current scan state is `Complete` does search use the asynchronous, latest-wins index query. Results are bounded and carry a query id and the completed index generation. Selecting a hit still reveals it through urgent ancestor listings before moving the cursor.
- Starting a rescan immediately switches the source back to browser state and invalidates in-flight index queries. Results from an older generation are dropped.
- The current scan state wins even if an older Complete snapshot remains published: `Building` or `Degraded` means browser state, not fallback to the older index.
- The key binding or mode that exposes whole-library search remains a UI decision (settled by
  ADR-0030); this ADR defines only the source selection.

## Consequences

- The search implementation does not need a partial-index coverage enum. It needs an explicit
  source selector and generation/query-id invalidation when the source changes.
- Browser-state search keeps its current synchronous behavior and coverage. Index search starts only after an error-free traversal, so its results have a well-defined generation.
- A Complete index can still be older than urgent browser observations. Reveal revalidates the ancestor listings; a vanished hit must be handled without moving the cursor to a nonexistent row.
- ADR-0027's ownership, independent-worker, traversal, and status decisions are unchanged.

## Alternatives considered

- **Search the partial working index** — rejected because partial and degraded coverage makes result completeness harder to understand and can diverge from browser state.
- **Use an older Complete index during a rescan** — rejected because the requested behavior explicitly uses browser state whenever the current scan is not Complete.
- **Defer all searching until the first Complete index** — rejected because the existing browser state already supports useful searching during the scan.

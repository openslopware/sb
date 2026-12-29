> **SUPERSEDED by ADR-0046** — the two search keys, the kind-tagged modal prompt,
> confirmation-only queries and kind-following match navigation are replaced by one search input
> above the file list. The hold-key and Backspace collapse/parent decisions still stand, restated
> in ADR-0046. Body unchanged for history.

# ADR-0030: Separate visible-row and whole-library search keys

- Status: superseded by ADR-0046 (search portions; hold and collapse decisions stand)
- Date: 2026-12-23
- View: adr_0030 (`architecture/images/adr/adr_0030.png`)
- Builds on: ADR-0025, ADR-0026, ADR-0029
- Supersedes: the keyboard-binding portions of ADR-0025/0026 and ADR-0029's open UI-binding decision only

## Context

The tree had one search mode on a single key, while other keys held a loop from the playhead and
collapsed a row or moved to its parent. Whole-library search needs a distinct binding without
silently removing visible-row search. The hold key is handled by `sb-egui`, so leaving it in the
app keymap would dispatch hold and collapse for one physical press.

ADR-0029 defines the search source but deliberately leaves its UI binding open. The desired
long-term direction is a true visible-row filter on the visible-row search binding, whole-library
search on the library search binding, and the ability to combine them later.

## Decision

- **The hold key is exclusively the frontend's** while browsing. Press starts `HoldFromPlayhead`;
  release and focus loss end it. It is unbound in the app keymap so one physical press cannot
  dispatch hold and collapse.
- **One bound key owns `CollapseOrParent` in both Tree and Shelves.** Tree keeps its existing
  binding; Shelves gains the same alias.
- **The visible-row search key inherits the current visible-row search unchanged**: prompt, live
  substring highlighting, confirmed term, and match navigation. Changing it to filter visible rows
  instead of highlight/navigate is a separate later feature.
- **The library search key opens whole-library search.** Confirmation uses ADR-0029's source
  selector: only a current `Complete` generation issues an asynchronous index query; `Building`,
  `Degraded`, or no index uses existing visible browser state. The cancel key preserves the
  previous confirmed search; index queries are issued on confirmation, not for every draft
  keystroke.
- **The match-navigation keys follow the most recently confirmed search kind.** Index hits are bounded,
  deterministic, query-id/generation checked, and revealed through urgent ancestor listings before
  the cursor moves. Combining visible filtering and library results is later work.
- Keep **one `Modal::Search` variant with a `SearchKind` field**, rather than two modal variants,
  so prompt rendering and status-bar precedence cover both kinds by construction. The prompt shows
  its mode prefix and, for library search, whether the current source is `index` or `browser`.
  Current bindings live in `crates/sb-app/src/keymap.rs` and the sb-egui frontend.

## Consequences

- The keymap, frontend hold handling, help text, prompts, and tests change atomically. Existing
  muscle memory for the remapped keys intentionally changes.
- Visible-row behavior remains available while an index builds and does not depend on query
  delivery. Library-result staleness is rejected by query id and generation before reveal.
- A single active term drives highlighting and match navigation; simultaneous filters/results are not added
  here. Raw path identity and the shared Unicode matcher remain adapter/app contract concerns.

## Alternatives considered

- **Keep the existing key for visible rows and add another library key** — rejected because the
  requested target mapping gives each search mode its own key, with combination possible later.
- **Leave the hold key as collapse as well as hold** — rejected because one physical press would
  dispatch both actions; the collapse binding preserves collapse/parent without that conflict.
- **Use separate modal variants** — rejected because status-bar search precedence and text routing
  could silently cover only one variant. A kind field keeps both paths exhaustive.
- **Query the index on every draft keystroke** — deferred; confirmation-only queries preserve the
  existing cancel/previous-term behavior and avoid result churn. Latest-wins still covers repeated
  confirmed queries and query storms.

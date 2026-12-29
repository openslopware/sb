> **SUPERSEDED IN PART by ADR-0047** — the search input being always visible (Decision,
> first bullet: "always visible") is replaced: the input is now visible while the file
> browser view is shown, and its filter term stays active while the view is hidden. See
> [ADR-0047](0047-toggleable-view-panes.md). Everything else in this ADR stands. Body
> unchanged for history.

# ADR-0046: One search input above the file list

- Status: superseded in part by ADR-0047 (the always-visible decision only; everything else stands)
- Date: 2026-12-29
- View: adr_0046 (`architecture/images/adr/adr_0046.png`)
- Supersedes: the search-mode decisions of ADR-0030 (both search keys, the kind-tagged modal prompt, confirmation-only queries, kind-following match navigation)
- Builds on: ADR-0029 (source selection unchanged)

## Context

Two search capabilities shared one modal prompt drawn in the status bar: one jumped between the
loaded rows, the other ran an asynchronous whole-library index query revealed on confirmation,
and the match-navigation bindings followed the most recently confirmed kind. ADR-0030
deliberately deferred a true visible-row filter and per-keystroke queries.

The desired direction is one search feature: a persistent text input above the file list that
filters the view as you type, keeps the whole-library reach of the index query, and drops the
second search binding, the modal prompt and the confirm step.

## Decision

- **One search input above the file list** (`ViewModel.search: SearchBox`), always visible; an
  empty term means no filter. It is focused by a dedicated binding in the app keymap (Global
  context, so it works from either pane), by a second focus binding, and by clicking the bar.
  Per ADR-0041 this ADR states features as bound to keys, never which keys: current bindings
  live in `crates/sb-app/src/keymap.rs` (keys) and the sb-egui frontend (gestures).
- **Typing filters the loaded rows live**: case-insensitive substring matching with the shared
  matcher. A file row stays when its name matches; a directory row stays when its name matches,
  its listed subtree contains a match, or it ancestors an index hit. A directory whose own name
  matches shows its whole listed subtree unfiltered — its children are the context of the match,
  not candidates to filter, even when no filename within matches. Match highlighting in row
  names stays. The visible set is re-derived on every tree rebuild, so a listing that arrives
  under an active term takes effect immediately.
- **The term drives the index query** (ADR-0029 source selection unchanged): every term change
  issues a latest-wins query when the current generation is Complete; Building/Degraded issues
  none and the loaded-row filter alone applies. Results never move the cursor.
- **Hit directories stay visible with a match-count badge** (`TreeRow.search_hits`): hits and
  their ancestors remain rows under the filter, so a collapsed or unlisted directory containing
  hits shows its bounded hit count.
- **The match-navigation bindings reveal on demand**: with a Complete index they cycle the
  bounded hits, revealing each through urgent ancestor listings as before; without one they jump
  between the loaded rows matching the term, wrapping.
- **The confirm binding leaves the input for the file list, keeping the term; the cancel binding
  clears the term and leaves.** Pointer selection of a row also leaves the input. The shelves
  pane is not filtered; the term is not persisted.
- **A clear binding clears the term from anywhere, keeping keyboard focus** (bound in the Global
  and search-input contexts). The second focus binding moved into the app keymap alongside the
  first — the frontend no longer dispatches it — and help rows join multiple keys with a comma
  separator.
- **While the input holds keyboard focus with an empty term, a tooltip below the bar lists the
  search shortcuts** — the first typed character hides it. Rows are produced from the keymap
  (`ViewModel.search_hints`) so they cannot drift from the bindings. It dismisses with the focus
  (the confirm or cancel binding, or click-away).
- **ADR-0030's remaining decisions stand**, restated here so the tombstoned ADR's living parts
  have a current home: the hold binding stays exclusively the frontend's, and one binding owns
  collapse/parent in Tree and Shelves.

## Consequences

- `Mode::Search`, `Modal::Search`, `SearchKind`, `OpenSearch`, `OpenLibrarySearch` and
  `SearchConfirm` are deleted; `FocusSearch`, `SearchDone` and `ClearSearch` replace them. The
  status-bar prompt and its source indicator go away, and the index status line is always visible
  again.
- A loading directory with no known matches hides under an active term until its listing arrives.
- ADR-0030 is tombstoned (search portions superseded; hold and collapse decisions restated
  above). ADR-0029 stands; only its UI-binding pointer moves to this ADR.

## Alternatives considered

- **Auto-expanding every hit's ancestors on each answer** — rejected: broad terms would expand
  dozens of directories at once and persist them in the session; on-demand reveal keeps expansion
  deliberate.
- **Filtering loaded rows only, dropping the index query** — rejected: files in never-expanded
  directories could not be found at all.
- **Debouncing the per-term queries** — rejected as unnecessary: latest-wins supersedes
  intermediate keystrokes before they emit, so only the final term's answer arrives.

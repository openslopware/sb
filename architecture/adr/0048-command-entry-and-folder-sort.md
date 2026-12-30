> **AMENDED by ADR-0051** — the completion matching (substrings, exact match ranks first), the
> highlight behavior (follows the first match while typing; last selection remembered) and the
> completion list placement (right of the text cursor) are refined by
> [ADR-0051](0051-command-launcher-refinements.md). Everything else in this ADR stands. Body
> unchanged for history.

# ADR-0048: Command entry and folder sort orders

- Status: accepted (amended by ADR-0051: matching, highlight and popup placement only; everything else stands)
- Date: 2026-12-30
- View: adr_0048 (`architecture/images/adr/adr_0048.png`)
- Builds on: ADR-0046 (core-owned text input pattern), ADR-0047 (status-bar pills and view toggles)

## Context

The tree lists every directory the same way — directories first, then files, each in natural
case-insensitive name order, applied once by the listing adapter. A musician browsing albums
wants the most recently added or changed folders at the top while the tracks inside each
folder keep their natural order. Separately, the growing set of toggles (view pills, mode
flags, transport) is reachable only through its own key or status-bar pill; a keyboard-first
app needs one discoverable place to reach all of them without remembering every binding.

## Decision

- **A command entry in the status bar**, opened by a dedicated binding in the app keymap
  (Global context). Per ADR-0041 this ADR states features as bound to keys, never which keys:
  current bindings live in `crates/sb-app/src/keymap.rs`. The core owns the text and the focus
  (`ViewModel.command: CommandBox`), exactly like the search input (ADR-0046); the frontend
  only paints them and routes typing as `Input::Text` while the entry holds focus. The entry
  and the search input are mutually exclusive: opening one leaves the other, and pointer
  selection of a row leaves both.
- **Simple imperative commands, no key/value settings.** One registry in `sb-app`
  (`commands.rs`) is the single table completion and execution share, so the two cannot drift.
  Commands mirror existing actions rather than duplicating them: the view toggles, the mode
  flags, the hold-width cycle, and the folder sorts below. `:play` and `:pause` resolve
  against the current transport inside the app (play unless playing, pause unless playing),
  so no new transport actions enter the core contract.
- **Completion by prefix, with cursor-key selection.** While the entry holds focus, the view
  carries the matching commands (`ViewModel.command_hints`) and the frontend lists them above
  the status bar. The completion binding extends the text to the longest common prefix of the
  candidates; an ambiguous prefix that already is that common prefix stays, and the list shows
  the candidates. The cursor bindings highlight a candidate (`ViewModel.command_selected`),
  wrapping through the list — the down key from no highlight selects the first candidate, the up
  key the last — and the frontend paints the highlighted row; editing the text (typing, delete,
  completion) clears the highlight. The confirm binding runs the highlighted candidate when one
  is highlighted and the text otherwise: a known command executes and the entry closes; an
  unknown name warns on the status line and keeps the entry open so a typo can be corrected in
  place. The cancel binding closes the entry and clears the text and the highlight; the delete
  binding erases the last character.
- **Folder sort orders** (`FolderSort`, persisted as `TreeSession.sort` in the per-root
  session slice, default `iname`): `iname` keeps the adapter's display order (directories
  first, natural case-insensitive names); `mtime`, `btime` and `ctime` order the directories
  newest first by modification, creation (birth) and metadata-change time respectively, with
  the adapter's order breaking ties and directories missing the asked time sorting last.
  Files keep the adapter's natural order in every mode, so play next still follows the
  tracks' order.
- **The sort applies at row derivation, never to stored listings.** Listings keep the
  adapter's display order in the tree's store; the visible rows are derived through the active
  order on every rebuild. Switching back to `iname` therefore restores the adapter's order
  exactly, and the app needs no natural-sort comparator of its own.
- **Timestamps travel with the listing.** `DirEntry` carries `EntryTimes` (modified, created,
  changed); the filesystem adapter reads them on every live listing (modification and creation
  from `std::fs::Metadata`, the Unix ctime from `MetadataExt`; absent off Unix or when
  unreadable). Nodes restored from the persisted index carry no times — the index schema is
  unchanged — so a restored listing sorts its directories by name until a live read refreshes
  it. `ctime` is the Unix inode-change time (metadata last changed), not creation time;
  creation time is `btime`.

## Consequences

- `Action::FocusCommand`, `CommandDone` and `CommandComplete` join the core contract;
  `Cancel` and `Delete` are reused for the entry's cancel and backspace, as the search input
  already does. `ViewModel` gains `command` and `command_hints`.
- The keymap gains a `Command` context (confirm, complete, cursor-key highlight, delete,
  cancel; every character key stays free for the command text) and a Global binding that opens
  the entry.
- The frontend's text routing treats the command entry like the search input: typing reaches
  the core as `Input::Text`, and the waveform's zoom and hold keys stay inert while it holds
  focus.
- A sort command re-derives the rows immediately; no re-listing is needed, and the mode
  survives restarts through the session slice.

## Alternatives considered

- **Sorting inside the listing adapter, with the mode passed through the `Library::list`
  port** — rejected: a mode switch would re-list every expanded directory, and the port
  contract would grow a presentation concern.
- **Re-sorting the stored listings in place on a mode switch** — rejected: the adapter's
  natural order would be lost, so switching back to `iname` could not restore it without a
  natural-sort comparator in the app.
- **Frontend-owned command text** — rejected: the search input precedent (ADR-0046) keeps text
  and focus in the core, which makes the behavior testable without a frontend and keeps every
  frontend consistent.
- **Persisting btime/ctime in the index schema** — rejected for this increment: the schema
  bump would touch DDL, migrations and fixtures; live listings already carry fresh times, and
  restored listings degrade to name order until read.

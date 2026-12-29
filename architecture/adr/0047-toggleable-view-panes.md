# ADR-0047: Toggleable view panes

- Status: accepted
- Date: 2026-12-29
- View: adr_0047 (`architecture/images/adr/adr_0047.png`)
- Supersedes in part: ADR-0046 (the search input's always-visible decision), ADR-0043 and
  ADR-0044 (the tempo dialog's modal presentation only)
- Builds on: ADR-0036 (UI state slices in the shared state store), ADR-0041 (bindings live in
  code, tests and the README key table, never in ADRs)

## Context

The window layout is fixed: the file browser, the player region and the Shelves pane are all
always shown, and the tempo functions live in a modal dialog (ADR-0043, extended by ADR-0044)
that takes all keyboard input while open. Daily use wants the opposite emphasis: the player
region is the invariant view and should grow into any freed space, while the file
browser, the Shelves pane and the tempo functions are needed only some of the time. The search
input (ADR-0046) is tied to the file browser's visibility, and the tempo dialog's modal
keyboard contract collides with browsing and playback bindings.

## Decision

1. **The window layout keeps the player region invariant and the status bar always visible,
   beneath one toggleable top region.** The player region spans the full window width below
   the top region (the pre-ADR-0047 arrangement) and fills the window when the top region is
   absent. The top region holds the file browser (Tree pane) and the Shelves pane side by
   side — files left, shelves pinned right at its width — and renders whenever either browser
   pane is visible: a lone visible pane fills the region's width, and with both hidden there
   is no top region and the player fills the window. The file browser, the Shelves pane and
   the Tempo functions are **toggleable views**, each bound to a key in the app keymap's
   Global context. Per ADR-0041 this ADR states features as bound to keys, never which keys:
   current bindings live in `crates/sb-app/src/keymap.rs` (keys) and the sb-egui frontend
   (gestures).
2. **The tempo dialog becomes a pane inside the player region**, as a column left of the
   waveform visualization. Its state machine (ADR-0043's tap series, ADR-0044's three tempo
   sources) survives hide/show. The tap key resolves globally while the pane is visible,
   yielding to text entry; the live-toggle/apply/cancel keys resolve only while the pane
   holds focus. Hiding the pane during live-apply reverts the rate — to the rate held when
   tracking started, the last rate set outside live-apply tracking, adapting ADR-0044's
   dialog-open reference to a pane that is visible by default. Hiding the pane stops
   live capture and returns the source to tap, preserving the tap series and reading history
   so a re-shown pane resumes where it left off; cancel additionally clears the series and
   history (a full reset) while leaving the pane visible; apply leaves the pane visible and
   does not stop capture.
3. **Focus cycles only visible panes** and re-shows the most recently hidden view when none is
   visible; a persisted focus on a hidden view is clamped on restore.
4. **Visibility is app-owned**, persisted as a global `[views]` table in `state.toml` (default
   all visible). Pane sizes stay in the frontend-owned `[layout]` slice (ADR-0036), whose
   shape changes: the files/player split drag now sets the file browser height, replacing the
   old player-height field whose persisted values become ignored, and the tempo column width
   is added. On first run (no persisted file-browser height) the file browser's height
   defaults to a share of the window height (~45%), clamped to the slice's range; persisted
   drags win afterwards.
5. **The search input is visible while the file browser view is shown, and its filter term
   stays active while the view is hidden** (amending ADR-0046's always-visible decision).

## Consequences

- `Modal::TapTempo` leaves the `Modal` enum; the tempo functions become pane state in the
  ViewModel. The remaining modals (shelf picker, confirm) are unaffected.
- Live capture is tied to pane visibility: hiding the pane stops capture (nothing runs
  invisibly) and returns the source to tap with the tap series and reading history
  preserved; cancel clears series and history (a full reset, on top of the standing
  live-apply rate revert) and leaves the pane visible; apply leaves the pane visible and
  keeps capture running.
- `state.toml` gains the global `[views]` table; the `[layout]` slice's shape change ignores
  previously persisted player-height values (a one-time pane-size reset, the ADR-0036
  no-migration precedent) and gains the tempo column width.
- The keymap gains the view-toggle bindings in the Global context; the tempo pane's key
  resolution (tap global-while-visible yielding to text entry, live-toggle/apply/cancel
  focus-only) keeps those bindings clear of the browsing and stop-playback bindings.
- ADR-0046 is superseded in part (always-visible search input); ADR-0043 and ADR-0044 are
  superseded in part (modal presentation only — the tap-matching mechanism, the live sources
  and the live-apply revert mechanism stand). Tombstones per the ADR lifecycle convention.
- A tabbed-dock layout remains a possible follow-up; a fully user-arranged dock layout was
  considered and deferred (see Alternatives).

## Alternatives considered

- **Tabbed docks now** — deferred: a possible follow-up once toggleable panes are in daily
  use; landing plain toggleable views first avoids a dock framework for the immediate need.
- **Fully dynamic user-arranged dock layout** — deferred: arrangement persistence,
  discoverability and restore semantics cost more than current demand justifies.
- **Frontend-owned visibility in the `[layout]` slice** — rejected: the keymap must respect
  visibility (a hidden view's bindings must not fire), so visibility is app-owned state, not
  a frontend payload.
- **All tempo keys global while the pane is visible** — rejected: the live-toggle/apply/cancel
  keys (Enter among them) collide with browsing and stop-playback bindings; only the tap key
  resolves globally while visible, yielding to text entry.
- **Per-root visibility in the root session** — rejected: window layout is global, not per
  root; visibility lives in the global `[views]` table.

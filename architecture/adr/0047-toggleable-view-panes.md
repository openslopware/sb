# ADR-0047: Toggleable view panes

- Status: accepted (decision 3 amended 2027-01 by user product decision, recorded with
  ADR-0053's decision 7 amendment: the held-rate re-capture and the hide/cancel rate
  revert are removed — stopping tempo tracking, by hiding the pane or cancel, keeps the
  current rate, so the tempo pane and player sync cannot diverge; the revert mechanism
  inherited from ADR-0044 no longer stands; decision 3 amended again 2027-01-02 by user
  product decision, with ADR-0053's decision 4 amendment: the tracked rate in both
  sources matches the tapped or detected beat at the closest metrical ratio k in
  {1, 1/2, 2} — 1:1, half-time or double-time, not forced 1:1 — clamped to the port
  range after the choice)
- Date: 2026-12-29
- View: adr_0047 (`architecture/images/adr/adr_0047.png`)
- Supersedes in part: ADR-0046 (the search input's always-visible decision), ADR-0043 (the
  tempo dialog's modal presentation), ADR-0044 (the modal presentation and the three-source
  Live/Live-apply model)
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
   waveform visualization. Both sources render the same two graphs in the pane's flexible
   middle — an upper capture graph and a lower BPM-over-time plot with the track-BPM
   reference line: in Ext they show the live capture wave and reading history (ADR-0044's
   capture waveform and BPM plot), in Tap the capture graph shows the tap triggers as a
   sequence of keyboard-trigger markers and the lower plot the tapped-estimate history,
   working exactly like the Ext plot. The rate preview label above the graphs is factor-only
   — track BPM and corrected target BPM are dropped from it, both remaining visible in the
   graphs and the tempo pill. Its state machine (ADR-0043's tap series, ADR-0044's live capture
   and readings) survives hide/show. The tap and apply bindings resolve globally while the
   pane is visible, yielding to text entry; the source-toggle and cancel bindings resolve
   only while the pane holds focus (decision 3). Hiding the pane stops live capture and resets flag
   and source to off/Tap (decision 3), preserving the tap series and reading history so a
   re-shown pane resumes where it left off; cancel does the same and additionally clears the
   series and history (a full reset) while leaving the pane visible; apply leaves the pane
   visible and does not stop capture.
3. **The tempo sources are Tap and Ext, with auto-apply as an independent flag.** ADR-0044's
   Live source is renamed Ext and its Live-apply source is deleted: auto-apply is no longer a
   source but a flag under either source, giving four states (Tap, Tap+auto, Ext, Ext+auto).
   With the flag off the source only estimates; with it on the rate tracks continuously — the
   tapped estimate in Tap, the detected Ext reading in Ext (ADR-0044's live-apply behavior).
   Turning the flag off keeps the current rate; turning it on re-captures the held rate — the
   last rate set outside tracking — which hide and cancel revert to when the flag is on
   (adapting ADR-0044's dialog-open reference to a pane that is visible by default). Source
   switches keep the flag and do not revert. **Key scheme** (mechanism and scopes, never key
   names — bindings live in `crates/sb-app/src/keymap.rs` and the sb-egui frontend per
   ADR-0041): the tap binding keeps its dual role, recording taps in the Tap source and
   switching Ext back to Tap; a source-toggle binding moves Tap↔Ext, pane-focus-only, taking
   over the removed live-toggle binding's role (that binding leaves the tempo contexts); a
   flag-toggle binding switches the auto-apply flag, resolving globally while the pane is
   visible, yielding to text entry; the apply binding resolves globally while the pane is
   visible, yielding to text entry (decision 2), applying the current estimate with the flag
   off and keeping the tracked rate with it on; the pane's focused contexts carry no apply
   binding, so the activate binding keeps its file-browser role regardless of pane focus;
   cancel cancels per decision 2. The selector becomes two source pills (Tap, Ext) plus an
   auto-apply toggle pill, lit while the flag is on.
4. **Focus cycles only visible panes** and re-shows the most recently hidden view when none is
   visible; a persisted focus on a hidden view is clamped on restore.
5. **Visibility is app-owned**, persisted as a global `[views]` table in `state.toml` (default
   all visible). Pane sizes stay in the frontend-owned `[layout]` slice (ADR-0036), whose
   shape changes: **the split drag sets the player height, and the player height is the
   persisted quantity** — with a fixed first-run default (500) and a fixed small minimum
   (200), in logical pixels and not proportional to the window — and the tempo column width
   is added. The file browser fills whatever is left and absorbs window resizes: it grows
   when the window grows, shrinks to its own minimum first when the window shrinks, and only
   then does the player yield transiently, without overwriting the stored choice. First-launch
   migration is unambiguous: an ADR-0047-era persisted browser height (the intermediate
   `files_height` field) migrates to the player height (`player_height`), while a pre-ADR-0047
   persisted player height (the original `waveform_pane_height` field) stays ignored — the
   ADR-0036 one-time-reset precedent applies to it, so the fixed default stands until the
   first drag. The OS window's minimum size adapts to which panes are visible — computed from
   the layout minimums (player minimum height and width, the tempo column's minimum width
   when shown, the file browser's minimum height and width when the top region is shown, plus
   status bar and frame margins) and applied at runtime through the frontend's viewport
   command, while the static startup minimum in `main.rs` remains only as the pre-first-frame
   fallback.
6. **The search input is visible while the file browser view is shown, and its filter term
   stays active while the view is hidden** (amending ADR-0046's always-visible decision).

## Consequences

- `Modal::TapTempo` leaves the `Modal` enum; the tempo functions become pane state in the
  ViewModel. The remaining modals (shelf picker, confirm) are unaffected.
- Live capture is tied to pane visibility: hiding the pane stops capture (nothing runs
  invisibly), reverts the rate when the auto-apply flag is on, and resets flag and source to
  off/Tap with the tap series and reading history preserved; cancel does the same and
  additionally clears series and history (a full reset), leaving the pane visible; apply
  leaves the pane visible and keeps capture running.
- `state.toml` gains the global `[views]` table; the `[layout]` slice now persists the player
  height (fixed first-run default and minimum) alongside the tempo column width. First-launch
  migration is one-directional: ADR-0047-era browser heights (`files_height`) migrate to the
  player height — a one-time migration departing from ADR-0036's no-migration precedent —
  while pre-ADR-0047 player heights (`waveform_pane_height`) stay ignored under that
  precedent.
- The keymap gains the view-toggle bindings in the Global context; the tempo pane's key
  resolution (tap, flag-toggle and apply global-while-visible, yielding to text entry;
  source-toggle and cancel focus-only) keeps those bindings clear of the browsing and
  stop-playback bindings, the activate binding keeps its file-browser role regardless of
  pane focus, and the removed live-toggle binding leaves the tempo contexts.
- ADR-0046 is superseded in part (always-visible search input); ADR-0043 is superseded in
  part (modal presentation only — the tap-matching mechanism stands); ADR-0044 is superseded
  in part (modal presentation and the three-source model — the live capture mechanism and
  the revert mechanism stand, the revert now keyed on the flag). Tombstones per the ADR
  lifecycle convention.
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
- **All tempo keys global while the pane is visible** — rejected: the source-toggle and
  cancel bindings collide with browsing and stop-playback bindings and stay focus-only; the
  tap, flag-toggle and apply bindings resolve globally while visible, yielding to text entry.
- **Per-root visibility in the root session** — rejected: window layout is global, not per
  root; visibility lives in the global `[views]` table.

> **SUPERSEDED in part by ADR-0035 and ADR-0036.** The save-only-on-clean-close policy for
> app-owned state is replaced by a central debounced flush behind the consolidated `StateStore`
> port ([ADR-0035](0035-consolidated-state-store.md)); the UI-state persistence path (`run()`
> in/out, `[waveform]` saved by the composition root on exit) is replaced by frontend slice saves
> through the shared port ([ADR-0036](0036-ui-state-shared-store.md)). Also superseded: the
> `SessionStore` port bullet (the port was removed and replaced by `StateStore` in ADR-0035; the
> `Session` type survives) and the "`[layout]` stays in the config file" clause (`[layout]` moved
> to the state file in ADR-0036; `last_root` stays). Restore semantics, file layout and session
> shape still stand. Body kept unchanged for history.

# ADR-0016: Session state is restored per root from an app-owned state file

- Status: superseded in part by ADR-0035 and ADR-0036 (save policy, `SessionStore` port,
  `[layout]` location, UI-state persistence path); amended 2026-12-29 (specific key mention
  removed per ADR-0041)
- Date: 2026-12-21
- View: adr_0016 (`architecture/images/adr/adr_0016.png`)
- Extends: ADR-0010, ADR-0011

## Context

The user wants a restart to resume where they left off: the tree's open directories and cursor,
the shelves pane, and the waveform zoom. Browse state belongs to a root: launching in another
directory starts fresh, and relaunching in the earlier one finds its state again. The zoom is
kept across restarts and across files, so auditioning one file after another keeps it.

ADR-0010 and ADR-0011 deferred separating app state from the user's config. Browse state is
large, changes constantly and is never hand-edited, so it does not belong in `config.toml`.

## Decision

- A new file, `$XDG_STATE_HOME/samplebrowser/state.toml` (the data dir where the platform has no
  state dir), is written only by the app. Like `shelves.json`, a file that does not parse is
  moved aside and the app starts fresh. `last_root` and `[layout]` stay in the config file.
- The file holds one `[[roots]]` entry per root, most recently used first, capped at 50.
  An entry stores the focused pane, the tree's expanded directories and cursor path, and the
  shelves pane's expanded shelves and cursor (shelf, and member path when on a member).
- `sb-core` gains a `Session` value type and a `SessionStore` port (`load(root)`,
  `save(root, &Session)`); `sb-shelves` implements it. The composition root loads the root's
  session into `Startup`, like settings and shelves.
- `AppHandle` gains `close()`. The frontend calls it when the window closes. `sb-app` then saves
  its session. `sb-app` writes the file only after a successful or `NotFound` load.
- On start, `sb-app` lists every saved expanded directory along with the root and puts the cursor
  on the saved path once its row appears. Directories that no longer exist are dropped. If the
  saved path is gone once listing settles, the cursor goes to its nearest visible ancestor. Moving
  the cursor before then cancels the restore.
- A new setting, `audition_restored` (default `false`), plays the restored file the way a cursor
  move does with autoplay. By default the cursor comes back silently.
- The zoom is frontend state. The waveform keeps one zoom, stored as seconds across the waveform
  width, so it means the same at any sample rate. A new file no longer resets it; the zoom-reset binding still shows
  the whole file. `sb-egui::run` returns it next to `Layout`. The composition root keeps it in
  the state file's `[waveform]` table (`zoom_seconds`, absent = whole file) and writes it back on
  exit through the store's in-place merge.

## Consequences

- Restarting in a root restores the view; other roots keep their own entries.
- Like `[layout]`, state is saved only on a clean close. SIGINT, SIGTERM and SIGHUP count as
  one: the composition root turns them into `AdapterEvent::QuitRequested`, which quits like the
bound quit key.
  A crash or SIGKILL loses the session.
- Restoring a deep tree lists several directories at start. The listings are concurrent, so the
  cursor may land a moment after the window opens.
- `Session` lives in the core contracts and uses domain terms only, so a TUI frontend restores
  the same state. The zoom stays in `sb-egui`; a TUI would keep its own.
- `[layout]` could later move into the state file without another file format.
- `sb-shelves` now holds three stores. Splitting settings and session persistence out of it was
  later done by ADR-0035 (`sb-stores`).

## Alternatives considered

- **A `[session]` table in `config.toml`:** puts constantly changing machine state into the
  file the user edits, and grows it by one entry per root ever opened.
- **Move `last_root` and `[layout]` into the state file now:** cleaner ownership, but more
  churn than this feature needs. The user chose to leave them in the config file.
- **Zoom carried over only by play-next:** the user wants every newly shown file to keep it.
- **Zoom as a frame count:** changes meaning between files with different sample rates.
- **Saving through the composition root after `run` returns:** `run` consumes the `AppHandle`,
  so it would have to hand the app back. A `close()` call keeps saving inside `sb-app`, next to
  the settings and shelf saves.

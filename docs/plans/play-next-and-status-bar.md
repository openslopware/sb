# Plan: "play next" after a track ends, player flags in a status bar

Hand-off brief. Read `CLAUDE.md`, spec §4 and §6 first. No ADR needed: the player port already
reports `AdapterEvent::PlaybackEnded`; this is app logic plus small contract additions.

## Behaviour

- New player setting **play next** (persisted, default off), toggled by a key (decision A).
- When a file ends (`PlaybackEnded`) and play next is on and loop is off, the app starts the next
  file from the start, immediately (no audition debounce):
  - **Tree focused:** the next *file* after the playing one in the same directory, in listing
    order, from the parent's `Listing::Listed` entries (so it works even if the user scrolled
    away). Directories are skipped. Last file of the folder → stop (decision B).
  - **Shelves focused:** the member after the playing file in the shelf under the cursor; last
    member → stop.
  - The playing file is not in the focused pane's list (e.g. started from a shelf, tree now
    focused and the file's folder unknown) → stop as today.
- Loop on wins: a looping file never ends, so play next never fires. Turning loop off mid-track
  lets play next take over at the end.
- The cursor follows the advance only if it was on the ending file (decision C).
- Play next starts files even when play-on-select is off; it is a separate switch.

## Status bar

- The bottom `status` panel (`sb-egui/src/frontend.rs`, `status_line`) becomes a status bar:
  status message left, flags right: `play on select`, `play next`, `loop`, each strong when on and
  weak when off (reuse `flag`). Remove the flags from the transport header.
- Labels only change in the UI; the TOML key `autoplay` and `Action::ToggleAutoplay` stay, so old
  config files load.

## Open decisions (defaults in bold)

- A. Key: **`A` (Shift+a, next to `a` = play on select)** · or `c` ("continue").
- B. End of folder/shelf: **stop** · or wrap to the first file.
- C. Cursor: **follows only if it sat on the ending file** · always follows · never moves.

## Steps

1. **`sb-core` contract (coordinator)**
   - `Settings.play_next: bool` with `#[serde(default)]`, TOML key `play_next`; extend the settings
     round-trip test and `docs/config.example.toml` if it lists player flags.
   - `Action::TogglePlayNext`; `ViewModel.play_next: bool`.
2. **`sb-app`**
   - `keymap.rs`: `Global` binding per decision A, help text "toggle play next".
   - `browse`: toggle + `save_settings`, like `ToggleAutoplay`.
   - `tree.rs`: `next_file_after(&Path) -> Option<PathBuf>` over the parent dir's listing.
     `shelves.rs`: `next_member_after(&ShelfSet, &ShelfName, &Path) -> Option<PathBuf>`.
   - `handle(PlaybackEnded)`: after marking `Ended`, if `play_next && !looping`, resolve the next
     file by `self.focus` and call `play_from_start`; move the cursor per decision C (via the pane's
     `set_cursor`, not `select`, so no extra audition is armed).
   - Tests with the fake player: advances in the tree, skips dirs, stops at the end, shelf order,
     loop suppresses, off by default, setting persists.
3. **`sb-egui`**: status bar per above; frontend test that the three flags render in the status
   panel and not in the transport.
4. Spec §4/§6 and `docs/acceptance.md` checklist line updated by the coordinator.

`make check` green before hand-back. Verify by ear: a folder of short one-shots with play next on.

# Bug: moving the cursor stops playback when play on select is off

Crate: `sb-app` (fix and tests). Spec wording in `docs/mvp-spec.md` §6 is the coordinator's.

## Before you start

- **Another agent is working in `sb-app` at the same time** (session state restore, ADR-0016). It
  has uncommitted edits in `crates/sb-app/src/{app,tree,shelves}.rs` and
  `crates/sb-app/tests/common/mod.rs`, plus a new `tests/restore.rs`. Don't revert, reformat or
  stage its hunks. Run `git diff crates/sb-app` first and leave alone anything you didn't write.
  If it hasn't landed yet, ask the user whether to wait for it or to build on top of it.
- Code is referred to by **function name**, not line number, because `app.rs` is moving under the
  other agent's edits. Everything in this report is in `crates/sb-app/src/app.rs` unless it names
  another file.
- Build with your own target dir: `CARGO_TARGET_DIR=target/bugfix cargo test -p sb-app`.
  `make check` must be green before handing back.
- Commits: run plain `git commit` from the repo root, as its own command. Stage files by path,
  never `git add -A`. No `Signed-off-by`. Only commit when the user asks.
- The two decisions below are settled with the user. Don't reopen them.

## Symptom

With play on select **off** (`a`, `Settings.autoplay = false`, labelled "play on select" in the UI)
and a file playing or paused:

1. Move the cursor to another file (`j`/`k`, a search jump, `h` to a parent, …).
2. After the 80 ms audition debounce the old file **stops**. The new file is loaded paused, which
   is right because play on select is off. Stopping the old file is the bug.
3. With play next (`A`) on, nothing advances after that: the old file never reaches its end, so
   no `PlaybackEnded` arrives.

Expected:

- The player keeps its file, playing or paused, and the now-playing panel keeps showing it.
- When the file ends and play next is on, the next file is picked from **where the playing file
  came from** (its tree folder, or the shelf it was started from), not from the focused pane or
  the cursor.

## Settled decisions

1. **The now-playing panel always shows the player's file.** There is no separate "inspected"
   file, so no `sb-core` or view-model change is needed.
2. **With play on select off, a playing *or paused* file stays loaded** when the cursor moves.
   `Enter` on a row is how the user switches.

## Root cause

`App` has a single `current: Option<Current>` slot. It is both "the file the panel shows" and "the
file the player has loaded". Every debounced audition calls `start`:

```rust
fn fire_audition(&mut self) {
    ...
    self.start(audition.path, self.settings.autoplay);
}

fn start(&mut self, path: PathBuf, play: bool) {
    self.ports.player.load(&path, play);   // replaces the player's file, so the old one stops
    self.ports.analysis.request(..);
    self.current = Some(Current { path, ... });
}
```

`Player::load` replaces whatever is loaded, whatever the value of `play` (see the `Player` contract
in `crates/sb-core/src/ports.rs`). So `autoplay = false` only decides whether the *new* file starts;
the old one is unloaded either way. `current` now names the new file, so
`current_for(&mut self.current, &path)` filters out any late `PlaybackEnded` for the old one.

### Second defect: play next follows the UI, not the playback

`play_next_after(ended)` picks its source from **`self.focus`** and, for shelves, from **the shelf
under the shelf cursor**. Once fix 1 lets playback survive cursor moves, this goes wrong:

- Start a tree file, `Tab` to the shelves, let it end. The next file is looked up in whatever shelf
  the shelf cursor is on (usually it isn't a member, so playback stops) instead of the tree folder.
- Start a member of shelf X, move the shelf cursor to shelf Y, let it end. The next file comes from
  Y, or nothing plays.

## Fix 1: don't replace a held file on audition

**Trap:** a preview load is itself `Paused`. With play on select off, `fire_audition` loads the
selected file with `play = false`. If "paused" alone kept a file loaded, the first preview would
block every later one. The guard has to tell "the user paused it" apart from "loaded paused as a
preview", so add a flag to `Current`:

```rust
struct Current {
    ...
    /// Has played since it was loaded; until then it is a preview a cursor move may replace.
    started: bool,
}
```

- `start(path, play)` sets `started: play`.
- Set `started = true` wherever the transport becomes `Playing`:
  - `toggle_play` already goes through `set_transport(Transport::Playing)`. Set the flag inside
    `set_transport` when the new value is `Playing`.
  - `restart` assigns `cur.transport = Transport::Playing` directly. Make it go through
    `set_transport`, or set the flag there too. It borrows `self.ports.player` and `self.current`
    at the same time, so restructure it if you call `set_transport`.
- Then in `fire_audition`:

```rust
fn fire_audition(&mut self) {
    let now = self.ports.clock.now();
    if self.audition.as_ref().is_some_and(|a| a.due <= now)
        && let Some(audition) = self.audition.take()
    {
        let held = self.current.as_ref().is_some_and(|c| {
            c.started
                && c.media != Media::Failed
                && matches!(c.transport, Transport::Playing | Transport::Paused)
        });
        if self.settings.autoplay || !held {
            self.start(audition.path, self.settings.autoplay);
        }
    }
}
```

When the file is held, drop the audition completely: no `player.load`, no analysis request, no
change to `current`. The cursor stays where the user put it. `Space`, seeks, `L` and `r` keep acting
on the player's file.

A file that was stopped (`Esc`), ended, failed to load, or is an unplayed preview is not held.
Cursor moves then work as today: the selected file is loaded paused and analysed.

Things to check:

- `derive_view`'s `animating` flag reads `self.audition.is_some()`. A dropped audition is `take()`n,
  so the frontend stops ticking for it. Nothing changes here, but don't leave the audition armed.
- With play on select **on**, nothing changes: the audition always loads and plays.
- The other agent's `restored(pane)` calls `landed()` when the `audition_restored` setting is on, so
  a restored cursor auditions on startup. Nothing is playing at startup, so the guard doesn't
  interfere.

## Fix 2: remember where the playing file came from

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    Tree,
    Shelf(ShelfName),
}

struct Current { ..., origin: Origin }
```

- Add an `origin` parameter to `start` and `play_from_start`. To get it, write a helper next to
  `selected_file` that returns `(PathBuf, Origin)` for the focused pane's cursor row: `Pane::Tree` →
  `Origin::Tree`; `Pane::Shelves` with `ShelfRowId::Member(shelf, item)` → `Origin::Shelf(shelf)`.
  The `Audition` struct needs the origin too, since it is recorded in `landed()` and used later in
  `fire_audition`.
- Callers:
  - `fire_audition` uses the audition's origin.
  - `activate` uses the helper's origin.
  - `play_next_after` passes the ended file's origin on, so a chain stays in its folder or shelf.
- `play_from_start` takes the `restart()` shortcut when the same file is already loaded. It must
  still **overwrite `origin`**: playing `a.wav` from the tree and then pressing `Enter` on the same
  file inside a shelf switches the chain to that shelf.
- In `play_next_after(ended)`, read the origin from `self.current` (it is the ended file, because
  `handle` only calls it after `current_for` matched) instead of from `self.focus`:
  - `Origin::Tree` → `self.tree.next_file_after(ended)` (`tree.rs`).
  - `Origin::Shelf(name)` → `next_member_after(&self.shelves, &name, ended)` (`shelves.rs`). If the
    shelf has been deleted or no longer contains `ended`, stop as at the end of a list.
- The cursor follows as before: it moves to the next file only if it sat on `ended`. Restrict that
  to the origin's pane: compare against that pane's cursor row, not `selected_file()`, which reads
  the focused pane. Otherwise leave the cursor alone; the panel shows the new file.
- `play_from_start` sets `self.audition = None`. Leave that as it is: a pending audition would be
  dropped anyway while the next file plays, and it is still wanted when play on select is on.

## Existing tests that change (`crates/sb-app/tests/`)

- `audition.rs::with_autoplay_off_the_file_is_loaded_paused_and_still_analysed`: still holds, since
  nothing was playing. Keep it.
- `play_next.rs::a_file_outside_the_focused_pane_stops` encodes the old focus-based rule. With
  origins, `kit/x.wav` started from shelf "Set" continues with `kit/y.wav` even after focus moves to
  the tree. Rewrite it to assert that, and rename it.
- `play_next.rs::with_shelves_focused_the_next_member_of_the_shelf_under_the_cursor_plays`: the
  behaviour holds, but the name describes the old rule. Rename it to "…of the shelf it was started
  from…".
- `play_next.rs::the_cursor_follows_only_when_it_sat_on_the_ending_file`: should pass unchanged.
  Check it.

Helpers in `tests/common/mod.rs`: `setup(files).settings(..).shelves(shelf_set(..)).build()`,
`h.play(name)` (cursor to a tree row, `Enter`, tick, clear player calls), `h.cursor_to(name)`,
`h.press(Key::Down)`, `h.ch('a')`, `h.settle()` (lets the debounce fire), `h.loads()`,
`h.player.take_calls()`, `h.analysis.requests()`. `play_next.rs` has `end(&mut h, rel)` (emits
`PlaybackEnded`) and `now_playing(&h)`. The other agent is editing `common/mod.rs`, so add new
helpers to your test file rather than there.

## New tests

`audition.rs`, each with `Settings { autoplay: false, .. }`:

- Play `a.wav`, press `Down`, settle. Expect no `PlayerCall::Load`, no new analysis request, and
  `now_playing` still `a.wav` / `Playing`.
- Play `a.wav`, pause it with `Space`, press `Down`, settle. Expect no load, and `now_playing` still
  `a.wav` / `Paused`.
- Nothing played yet: `Down`, settle, `Down`, settle. Expect two paused loads; a preview never blocks
  the next preview.
- Play `a.wav`, stop it with `Esc`, `Down`, settle. Expect a paused load of the new row. Do the same
  after `PlaybackEnded` with play next off.
- Preview `a.wav` (paused load), press `Space` to play it, `Down`, settle. Expect no load: once it
  has played, it is held.
- With autoplay **on**: play `a.wav`, `Down`, settle. Expect `Load { b.wav, play: true }`
  (regression guard).

`play_next.rs`, with `play_next()` settings (play next on, autoplay off):

- Play `a.wav`, move the cursor two rows down, settle (no load), end `a.wav`. Expect
  `Load { b.wav, play: true }` and the cursor still where it was moved to.
- Play `a.wav` from the tree, `Tab` to the shelves, end `a.wav`. Expect `b.wav` (tree folder).
- Two shelves X and Y. Start a member of X, move the shelf cursor onto Y, end the file. Expect the
  next member of X.
- Start a member of shelf X, delete X (or remove the playing member from it), end the file. Expect
  no load.
- Play `a.wav` from the tree, then `Enter` on `a.wav` as a member of shelf X, end it. Expect the next
  member of X, not `b.wav`.

## Docs

Raise the spec change with the coordinator rather than editing `docs/mvp-spec.md` from this task.
§6 should say:

> With play on select off, moving the cursor keeps a playing or paused file loaded; `Enter`
> switches. The now-playing panel always shows the player's file. Play next continues from the
> folder or shelf the playing file was started from.

The `A` row in the key table ("the next file of its folder (tree focused) or of the shelf under the
cursor (shelves focused)") needs the same change. The table is in `docs/mvp-spec.md`, and the README
mirrors it.

## Verification

1. `make check` green.
2. By ear (the user does this): play on select off, play next on, a folder of 3 to 4 s loops. Start
   the first one, browse elsewhere in the tree and into the shelves, pause and resume. The folder
   should keep playing through in order and the panel should keep showing the playing file. Repeat
   starting from a shelf, with the shelf cursor moved to another shelf.

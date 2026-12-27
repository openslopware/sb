# ADR-0026: Loop points come from a held loop and last for the session

- Status: accepted; amended 2026-12-26 (the confirm key locks in any hold; resuming from pause
  starts at the loop's beginning, see Amendments)
- Date: 2026-12-22
- View: adr_0026
- Builds on: ADR-0008 (regions on the frame timeline), ADR-0025 (holding the bound key loops from the playhead)
- Superseded by: ADR-0030 for the hold keyboard binding only (the key was remapped); loop-point decisions remain accepted

## Context

Loop mode (a bound key) loops the whole file. The player loops any region gaplessly
(`Player::set_loop`), but nothing in the app could choose one. Holding the bound key and nudging
with bound arrows already finds a loop by ear.

## Decision

- The confirm key while the hold key is down makes that loop the file's loop points and switches
  loop mode on. The hold ends without a jump, and playback stays in the region. Letting go of the
  hold key afterwards does nothing.
- The app calls `set_loop(region)`, then `release()`. The player records a loop set during a hold
  and applies it on the release; the conformance kit checks this.
- The app keeps loop points per file until it quits. Loading the file again loops them again while
  loop mode is on.
- Switching loop mode off forgets the current file's loop points, so switching it on again
  loops the whole file.
- `NowPlaying::loop_region` holds the points in effect. The waveform and the minimap shade them and
  mark both ends. A zoomed view that shows the whole loop stands still while it plays.
- The confirm key pressed while the hold key is down never reaches the core, repeats included:
  there it would restart the file.

## Consequences

- The hold crossfades its wrap and the loop does not, so a loop can click where the hold did not.
- Playback started before the loop runs into it; playback started after it plays to the end of the
  file, then goes on at the loop's start.
- Loop points are lost on quit, and shelves and export do not know them.

## Alternatives considered

- **Saving loop points to disk:** needs a store and a rule for files that change; deferred.
- **Keeping the points when loop mode is switched off:** needs another key to clear them.

## Amendment (2026-12-26): the confirm key locks in any hold, not just the loop key's

The Decision tied the lock-in to the loop key. The confirm key now locks in whatever hold is
active — the loop key's, a pointer hold (the bound drag or button gestures, ADR-0025 amendment),
or a modified scroll hold — making the held region the file's loop points and switching loop mode
on, as before. While a hold gesture is active, the confirm key never reaches the core. A pointer or scroll hold stays
inert after its lock-in until the button is released or the fingers lift, as the loop key does,
and a pointer hold's frozen range becomes the loop's standing view, as the loop key's held view
does.

## Amendment (2026-12-26): resuming from pause starts at the loop's beginning

Resuming playback from pause while loop mode is on seeks to the loop's beginning before playing:
the loop points' start when the file has them, frame 0 for a whole-file loop. Pausing and
resuming therefore restarts the loop phase, as on a loop station. Resuming from stopped is
unchanged: stop rewinds to frame 0 and playback runs into the loop from there.

# ADR-0026: Loop points come from a held loop and last for the session

- Status: accepted
- Date: 2026-12-22
- View: adr_0026
- Builds on: ADR-0008 (regions on the frame timeline), ADR-0025 (holding `f` loops from the playhead)
- Superseded by: ADR-0030 for the hold keyboard binding only (`f` → `h`); loop-point decisions remain accepted

## Context

Loop mode (`L`) loops the whole file. The player loops any region gaplessly (`Player::set_loop`),
but nothing in the app could choose one. Holding `f` and nudging with the arrows already finds a
loop by ear.

## Decision

- `Enter` while `f` holds a loop makes that loop the file's loop points and switches loop mode on.
  The hold ends without a jump, and playback stays in the region. Letting go of `f` afterwards does
  nothing.
- The app calls `set_loop(region)`, then `release()`. The player records a loop set during a hold
  and applies it on the release; the conformance kit checks this.
- The app keeps loop points per file until it quits. Loading the file again loops them again while
  loop mode is on.
- Switching loop mode off with `L` forgets the current file's loop points, so switching it on again
  loops the whole file.
- `NowPlaying::loop_region` holds the points in effect. The waveform and the minimap shade them and
  mark both ends. A zoomed view that shows the whole loop stands still while it plays.
- `Enter` pressed while `f` is down never reaches the core, repeats included: there it would restart
  the file.

## Consequences

- The hold crossfades its wrap and the loop does not, so a loop can click where the hold did not.
- Playback started before the loop runs into it; playback started after it plays to the end of the
  file, then goes on at the loop's start.
- Loop points are lost on quit, and shelves and export do not know them.

## Alternatives considered

- **Saving loop points to disk:** needs a store and a rule for files that change; deferred.
- **Keeping the points when loop mode is switched off:** needs another key to clear them.

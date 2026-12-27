# ADR-0025: A hold loops around the pointer and moves the playhead only when it must

- Status: accepted; amended 2026-12-22 (a bound key loops from the playhead on, see Amendment)
  and 2026-12-26 (an additional mouse button also holds, see Amendment)
- Date: 2026-12-22
- View: adr_0025 (`architecture/images/adr/adr_0025.png`)
- Supersedes: ADR-0022 (hold-to-loop scrubbing)
- Builds on: ADR-0009 (the player feeds the output from its own decoded copy), ADR-0012 and
  ADR-0017 (tempo and tempo map), ADR-0014 (waveform gestures)
- Superseded by: ADR-0030 for the hold keyboard binding only (the key was remapped); gesture and audio decisions remain accepted

## Context

Holding the pointer on the zoomable waveform keeps the sound around it audible as a short,
crossfaded loop. ADR-0022 tied the playhead to the pointer: every press started the loop at its
left edge, every move shifted the playhead with the loop, and releasing jumped to the pointer. In
use, those jumps were the problem. The user wants the loop to be laid around the sound that is
playing, and to be left without interrupting it.

The player decides frame by frame what it pushes to the output and keeps only 20 ms queued ahead of
the sink, so a loop can start, move and end without a flush.

winit reports touchpad scrolls with phases on Wayland (`Start`, `Move`, and `End` when the fingers
lift), and as bare deltas on X11. Mouse wheels have no reliable end.

## Decision

**The rule.** The playhead moves only when the loop would otherwise not contain it.

| Event | Playhead inside the loop | Playhead outside the loop |
|---|---|---|
| Press | plays on, into the loop | jumps to the pointer |
| Move | plays on | jumps into the loop, keeping its offset from the loop's start |
| Release | plays on, past the loop's end | cannot happen |

The loop is centred on the pointer and shifted to stay inside the file. A press, and so a release,
always plays, also when playback was paused before.

A click is a press and a release, so it seeks only when the playhead lies outside the loop a hold
there would play: more than half a loop width away. The minimap always seeks.

**Gestures (`sb-egui`).** A bound button held on the zoomable waveform holds, and dragging moves
the loop. A bound horizontal scroll gesture that began with a `Start` phase holds too: the loop is
centred on the playhead plus the scrolled distance (with `scroll_sensitivity` and `invert_scroll`),
and lifting the fingers releases. Scrolls without a `Start` phase seek; vertical scrolls zoom. With
the bound modifier, both gestures scrub like vinyl instead (ADR-0023). Current bindings live in the
sb-egui frontend.

The frontend emits `Action::ScrubHold(fraction)` on press and on every pointer step,
`Action::ScrubScroll(width fraction)` for scroll steps, and `Action::ScrubRelease` at the end of
either. While held, the waveform shades the looped span.

**Width (`sb-app`).** The app turns the pointer into a region, at most once per tick:

- `scrub_loop_unit = "ms" | "beats"`, `scrub_loop_ms = 80`, `scrub_loop_beats = 0.25`;
- beats use the tempo under the pointer: the tempo map's span there, else the file's BPM, else the
  one in the file name. Without a usable tempo the width is `scrub_loop_ms`, and the status bar says
  so;
- A bound key steps through `scrub_loop_ms`, 1/4, 1/2 and 1 beat, then 1, 2 and 4 bars, and saves
  the setting. A configured beat width between steps moves to the next larger one. A bar is 4 beats: the
  app detects no time signature;
- `scrub_crossfade_ms = 20`, capped at half the width.

**Player contract (`sb-core`).**

```rust
fn hold(&mut self, region: Region, from: Frame, crossfade: u64);
fn release(&mut self);
```

- `hold` loops `region`, with an equal-power crossfade at every wrap. When the read position is
  within `region` it plays on. Otherwise a first hold starts at `from`, and a further one keeps the
  phase. It overrides the `set_loop` region until the release.
- `release` ends the hold without a jump. Without a hold it does nothing.

The player applies the rule, not the app: only the player knows the exact read position, and the
position the app sees trails it by the output delay.

**Player adapter (`sb-audio`).** Jumps crossfade from the audio already queued.

- A move waits for a running fade or wrap crossfade to finish, at most one crossfade length, so
  fades never cut each other off.
- A release within the wrap crossfade fades the loop's start back out and plays on forwards. A move
  still waiting then counts only if it would have taken the playhead elsewhere.

## Consequences

- Wide loops can be placed and shifted around the playing sound without disturbing it.
- After a drag the playhead can be up to half a loop width from the pointer, and playback goes on
  from the playhead.
- Clicks near the playhead do not seek. At 80 ms this is not noticeable; with a 4-bar loop it covers
  2 bars either side.
- Narrow loops are left behind by small moves, so dragging them still sounds like a scan through the
  file.
- A lost `End` phase leaves the loop running until the next gesture ends.
- The conformance kit checks starting, moving and releasing for every player.

## Alternatives considered

Built under ADR-0022 and replaced after use:

- **Releasing plays on from the pointer:** heard and seen as the playhead being repositioned.
- **A press always starts the loop at its left edge:** jumps away from the sound being looped, and
  with wide loops a click would play from bars before the pointer.
- **Every move takes the playhead along:** repositions it although the loop still contains it.

Not built:

- **Jumping to the pointer only after short clicks:** needs a time threshold.
- **Applying the rule in the app:** its position is late by the output delay.
- **Starting the loop only after the pointer stays still:** the loop should follow the pointer from
  the press.
- **Width in milliseconds only:** beat-sized loops stay musical across tempos.
- **Reusing `set_loop` plus `seek`:** a seek flushes and cuts the audio, and the user's own loop would
  have to be saved and restored.

## Amendment (2026-12-22): a bound key loops from the playhead on

Holding the bound key holds a loop as the pointer does, but the loop starts at the playhead instead
of being centred on the pointer. Letting go plays on from the playhead. Width, crossfade and the player calls
are the same; the frontend sends `Action::HoldFromPlayhead` on the press and `Action::ScrubRelease`
on the release.

- The start is the frame heard at the press. The player has read slightly ahead of it and plays on
  to the loop's end before the first wrap. If the loop is shorter than that lead, it jumps to the
  start at once.
- Less than one width before the end of the file, the loop shifts back to stay inside it.
- A touchpad scroll while the key is down moves the loop's start.
- While the hold key is down, the bound nudge keys move the loop by 2 % of the visible range, or
  0.4 % with the bound modifier, instead of seeking. The frontend sends `Action::NudgeHold(fraction of the file)`, as only it knows
  the zoom. The playhead follows the rule above.
- A zoomed view stands still while the hold key is down, shifts only as far as a moved loop needs to stay in
  view, and glides back to following afterwards.
- Losing the window's focus lets go, as the key's release may not be delivered.
- Two further bound keys step the width through the same sizes as the cycle key, wider and
  narrower, stopping at either end. A new width, also from the cycle key, applies to a running hold
  at once: a loop held by the key keeps its start, one held by the pointer its centre.

## Amendment (2026-12-26): an additional mouse button also holds a loop

The Gestures paragraph above predates the plain/modifier reversal: an unmodified primary drag (and
an unmodified scroll) now scrubs like vinyl (ADR-0023), and the modifier is what holds. The hold
activations are now:

- **Mouse:** the modified drag gesture on the zoomable waveform, or the additional bound button
  pressed on it — press holds around the pointer, dragging moves the loop, releasing plays on from
  the playhead. egui's interaction state is button-agnostic, so the frontend asks the pointer which
  button is down; before this amendment the additional-button drag accidentally started a vinyl
  grab, which it no longer does.
- **Touchpad:** unchanged — the modified horizontal scroll gesture that began with a `Start` phase
  holds, and lifting the fingers releases.

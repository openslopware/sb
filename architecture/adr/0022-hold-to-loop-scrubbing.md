# ADR-0022: Holding the pointer on the waveform loops around it with a crossfade

- Status: superseded by ADR-0025 (releasing, pressing and moving no longer reposition the playhead
  needlessly); amended 2026-12-21 (touchpad scroll holds; a bound key cycles widths up to 4 bars,
  see Amendments)
- Date: 2026-12-21
- View: adr_0022 (`architecture/images/adr/adr_0022.png`)
- Builds on: ADR-0009 (the player feeds the output from its own decoded copy), ADR-0012 and
  ADR-0017 (tempo and tempo map), ADR-0014 (waveform gestures)

## Context

Pressing on the zoomable waveform seeks; dragging sends one seek per pointer step, which sounds
choppy, and holding still plays on from the press point. The user wants a held pointer to keep
the sound around it audible: a short loop centred on the pointer, crossfaded so the wrap does not
click, with a width tuned over time in the config file, in milliseconds or in beats.

The player already decides frame by frame what it pushes to the output (ADR-0009), and keeps only
two 10 ms blocks queued in `appsrc` ahead of the sink. A change to what it pushes is heard after at
most 20 ms plus the device buffer, without a flush.

On Linux, winit reports touchpad scrolling as deltas only, with no sign of fingers resting on the
pad. A touchpad hold is therefore a physical press or tap-and-drag, which arrives as a held button
like the mouse.

## Decision

**Gesture (`sb-egui`).** While a bound press gesture holds on the zoomable waveform, playback is a
loop centred on the pointer (current bindings in the sb-egui frontend). It starts on press; dragging moves it. On release, playback continues
from the release point and plays, also when it was paused before the press. The minimap keeps
seeking only. Rubberband (vinyl-like) scrubbing, when built, goes behind a modifier key.

The frontend emits `Action::ScrubHold(fraction)` on press and on every pointer step, and
`Action::ScrubRelease(fraction)` on release. While held, the waveform shades the looped span and
the playhead bypasses smoothing, as during today's drag.

**Width (`sb-app`).** The app turns the pointer into a region: centred on the pointer, clamped to
the file. The width comes from settings:

- `scrub_loop_unit = "ms" | "beats"`, cycled by a bound key and saved like `loop` and `autoplay`;
- `scrub_loop_ms = 80`;
- `scrub_loop_beats = 0.25` (a sixteenth note), converted with the tempo under the pointer: the
  tempo map's span there, else the file's BPM. With no usable tempo (no facet, or below the
  confidence floor with no map) the width falls back to `scrub_loop_ms`, and the status bar says
  so;
- `scrub_crossfade_ms = 20`, capped at half the width.

The status bar shows the active width (`hold 80 ms`, `hold 1/4 beat`).

**Player contract (`sb-core`).** Two calls join the `Player` port:

```rust
/// Loops `region` with an equal-power crossfade of `crossfade` frames at every wrap, starting
/// at once, also when paused. A further call moves the loop, keeping the phase within it, and
/// crossfades from what is playing. Overrides the `set_loop` region until `release`.
fn hold(&mut self, region: Region, crossfade: u64);
/// Ends a hold: crossfades into playback from `at`, playing, and restores the `set_loop` region.
fn release(&mut self, at: Frame);
```

Keeping the phase on a move makes a drag sound like a scan through the file instead of a train of
restarts every frame.

**Player adapter (`sb-audio`).** The deck mixes the crossfades from its in-memory PCM while
pushing; no flush, so a fade starts from the audio actually queued. `position()` reports the
source frame within the loop, as for an ordinary loop wrap.

## Consequences

- Holding is heard 20 ms plus the device buffer after the press; the device buffer is to be
  measured on PipeWire before tuning the defaults.
- Dragging no longer seeks per step; the click-seek on release replaces it.
- The `Player` port grows two methods; the fake player and the conformance suite gain cases for
  wrap, move, release and hold while paused.
- Beat widths follow the live tempo map, so a held loop in a tempo-changing file matches the
  local tempo.
- Settings grow four keys; the width cycle gains a global key binding.
- A tui frontend has no pointer; the port is there if it wants a key-driven hold.

## Alternatives considered

- **Start the loop only after the pointer stays still (about 150 ms):** keeps per-step seeking on
  drag; rejected, the user wants the loop to follow the pointer from the press.
- **Loop starting at the pointer (stutter):** rejected, the user wants the sound around the
  pointer.
- **Return to the pre-press play state on release:** rejected for continuing playback from the
  release point.
- **Width in milliseconds only:** rejected; beat-sized loops stay musical across tempos.
- **Rubberband scrubbing on plain drag:** deferred behind a modifier.
- **Reusing `set_loop` plus `seek`:** a seek flushes and cuts the audio, and `set_loop` has no
  crossfade or phase-keeping move; the user's loop mode would also have to be saved and restored by
  the app.
- **Touchpad hold by resting two fingers:** not reported by winit on Linux.

## Amendment (2026-12-21): touchpad scroll gestures hold too

The Context above says winit reports touchpad scrolling as deltas only. That holds on X11. On
Wayland, winit 0.30 marks each scroll event with a phase, and egui 0.38 passes it on: `Start` on
the first event of a gesture, `Move` after, `End` from the compositor's axis stop when the fingers
lift. Fingers resting on the pad send nothing and do not end the gesture. Mouse wheels report
discrete steps with no reliable end.

A bound horizontal scroll gesture over the zoomable waveform that began with a `Start` phase now
holds:
`Action::ScrubScroll(width fraction)` starts a hold at the playhead or moves the running one by
the distance a scroll seek would move (with `scroll_sensitivity` and `invert_scroll`), and the
`End` or `Cancel` phase sends `Action::ScrubScrollEnd`, which releases at the held frame as a
pointer release does. Vertical scrolls still zoom. Scrolls without a `Start` phase (wheels, X11)
still seek.

A scroll only starts once the fingers move past the touchpad's threshold, so a hold is "touch,
nudge, rest". A lost `End` leaves the loop running until the next gesture ends.

Rejected: a modifier for scroll holds (the user wants plain scrolling to hold), and a setting
choosing between hold and seek (no second use for it yet).

## Amendment (2026-12-21): a bound key cycles through beat widths

A quarter beat is 83–125 ms at 120–180 BPM, so toggling between `scrub_loop_ms = 80` and 1/4 beat
was barely audible. The key now steps through `scrub_loop_ms`, 1/4, 1/2 and 1 beat, then back to
milliseconds, saving `scrub_loop_unit` and `scrub_loop_beats`. A configured beat width between
steps moves to the next larger one; one above the last step moves to milliseconds.

The cycle continues past 1 beat to 1, 2 and 4 bars (4, 8 and 16 beats), shown as bars. A bar is
4 beats: the app detects no time signature.

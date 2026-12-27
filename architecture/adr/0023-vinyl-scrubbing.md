# ADR-0023: A bound grab gesture scrubs the waveform like vinyl

- Status: accepted; amended 2026-12-21 (absolute scrub targets, see Amendment) and 2026-12-26
  (a grab from paused or stopped stays so, see Amendment);
  the lag behind the hand is limited by ADR-0024
- Date: 2026-12-21
- View: adr_0023 (`architecture/images/adr/adr_0023.png`)
- Builds on: ADR-0009 (the player feeds the output from its own decoded copy), ADR-0014 (zoom
  and follow rule), ADR-0022 (hold-to-loop scrubbing, touchpad scroll phases)

## Context

ADR-0022 left variable-speed scrubbing for later, behind a modifier. The user wants it to feel
like a record under the hand: the waveform is grabbed where it is and moves with the hand, so the
speed and direction of playback are the speed and direction of the hand, and the pitch follows.
Letting go spins playback back up to normal speed.

The player already pushes every output frame from its in-memory decode (ADR-0009), about 20 ms
ahead of the sink. Its map from output frames back to source frames assumes 1× speed between
jumps. The frontend sends input at its frame rate, about 60 times a second and unevenly; speed
taken from those steps directly would change in jumps every 16 ms and be heard as zipper noise.

## Decision

**Gesture (`sb-egui`).** A bound drag gesture on the zoomable waveform grabs it, without a jump:
the frame under the pointer stays under the pointer, so dragging right rewinds and dragging left
plays forward. The equivalent bound scroll gesture — one that began with a `Start` phase
(ADR-0022) — moves the waveform with the fingers the same way; lifting the fingers lets go.
Unmodified presses and scrolls hold-to-loop as before (ADR-0022). Current bindings live in the
sb-egui frontend.

While grabbed, the view and the playhead are drawn from the hand, not from the player: the target
frame sits at the centre the follow rule (ADR-0014) would put the playhead at, and the view
scrolls with it. On release the view glides back to following, as after a hold.

The frontend emits `Action::RubberTo(fraction)` with the target from a drag, or
`Action::RubberBy(width fraction)` from a scroll (which the core scales like a scroll seek,
including `scroll_sensitivity` and `invert_scroll`), and `Action::RubberRelease` on letting go.

**App (`sb-app`).** The first rubber action of a grab starts at the playhead; the app keeps the
target frame, clamps it to the file and sends at most one target per tick. Playback counts as
playing from the grab on. The grab ends any hold.

**Player contract (`sb-core`).** Two calls join the `Player` port:

```rust
/// Plays following `target`, which the caller updates about once per UI frame (ADR-0023). The
/// read position moves toward the newest target with a time constant of `feel.smoothing`, at
/// most `feel.max_speed` times normal speed in either direction, and the speed itself changes
/// smoothly; pitch follows speed. Starts at once, also when paused, and ends a hold. While
/// scrubbing, `set_loop` only records the region and no `PlaybackEnded` is emitted;
/// `position()` reports the source frame being played.
fn scrub(&mut self, target: Frame, feel: ScrubFeel);
/// Ends a scrub: the speed ramps from where it is to 1× over `spin_up`, playing on from the
/// current position; the `set_loop` region applies again.
fn scrub_end(&mut self, spin_up: Duration);
```

`ScrubFeel { smoothing: Duration, max_speed: f32 }` is a new `sb-core` value. A scrub reading
before the first or after the last frame stays at the edge.

**Player adapter (`sb-audio`).** The deck keeps a fractional read position and a speed, steps them
per output frame and reads the decoded audio with 4-point cubic interpolation. Its map from output
to source frames gains a speed per span, so `position()` stays right at any speed.

**Settings.** `rubber_smoothing_ms = 20`, `rubber_max_speed = 4.0`, `rubber_spinup_ms = 300`.

## Consequences

- The sound follows the hand about 40 ms late: 20 ms of smoothing and 20 ms queued output.
- Reverse and slow playback sound like vinyl, with the dull top end of slowed audio; there is no
  time-stretching.
- The `Player` port grows two methods and a value type; the fake player and the conformance kit
  gain cases for following a moving target, the speed limit, reverse playback and spin-up.
- The grab modifier becomes a waveform modifier; the modified wheel or a scroll without phases
  (X11) keeps seeking.
- A tui frontend has no pointer; the port is there if it wants a key-driven jog.

## Alternatives considered

- **Rubber band (a spring between hand and position):** smoother speed changes with lag and
  overshoot; rejected, the user wants the record locked to the hand.
- **Shuttle (drag distance sets a speed):** good for long files, but not vinyl; rejected.
- **Stopping or restoring the earlier play state on release:** rejected for spinning up like a
  released record.
- **Dragging the playhead (press jumps, drag right plays forward):** consistent with clicks and
  holds, but the hand would move against the waveform; rejected for grabbing it.
- **A key that switches the waveform between hold and vinyl:** a mode to remember; rejected for
  a held modifier.
- **Pitch-preserving time-stretch:** much more work, and smeared at the near-zero and reverse
  speeds scrubbing lives at; rejected.
- **Speed from each UI step directly:** stair-stepped at 60 Hz, heard as zipper noise.

## Amendment (2026-12-21): scrub targets are absolute

The first implementation took a scrub's targets relative to the read position at the grab. The
read position runs ahead of what is heard by the queued output (20 ms in `appsrc` plus the
device buffer), and a still record has nothing in flight to absorb that lead, so playback rested
that far ahead of the hand and resumed from there on release: the view jumped forward.

Targets are now absolute source frames, the first being the frame heard at the grab. The lead
is closed over about 100 ms (`vinyl::LEAD_SECONDS`) instead of at once, so a grab while playing
draws playback back gently rather than in a jerk; a still record then rests exactly on the
target, and releasing resumes from the frame under the drawn playhead.

## Amendment (2026-12-21): the hand's velocity

A slow drag moves the pointer in whole-pixel steps at uneven times, and a touchpad adds jitter.
Following each step at the 20 ms smoothing turned that into speed changes heard as a wobble;
80 ms smoothing hid it but loosened the record from the hand.

The app now measures the hand's velocity between the pixel steps of the last 150 ms and sends
it with each target, the target extrapolated from the last step by at most one step's time; a
gap twice the usual between steps counts as a stop and sends the last step at zero velocity.
`Player::scrub` takes that velocity, and the player feeds it into the record's speed and keeps
extrapolating the target for up to 100 ms (`vinyl::EXTRAPOLATE_SECONDS`) between updates, so
the smoothing only corrects the remaining error and can stay at 20 ms.

## Amendment (2026-12-26): a grab from paused or stopped stays so

"Playback counts as playing from the grab on" held only for a player that was already running.
Grabbed while paused or stopped, the scrub sound was welcome but the transport flipped to
playing and letting go spun up into playback the user had not asked for.

A grab from paused or stopped (or from ended, which looks stopped) now stays so: the app keeps
sending `scrub` targets, so the hand is heard, but leaves the transport alone while it moves.
The transport at the release decides how it rests — pausing mid-drag rests paused. On release
the app ends the sound and rests the playhead where the hand is: the player gets `stop` then
`seek` to that frame, and no `scrub_end` spin-up follows; a paused grab rests paused, a stopped
or ended one rests stopped. Play continues from there when the user asks for it. Starting
playback during the grab turns it into a playing grab, and releasing then spins up as before. Grabs from
playing are unchanged, and so is hold-to-loop (ADR-0025), which still starts playback from
paused or stopped.

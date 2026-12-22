# ADR-0024: The sound stays at the playhead, and jumps when it falls too far behind

- Status: accepted
- Date: 2026-12-22
- View: adr_0024 (`architecture/images/adr/adr_0024.png`)
- Builds on: ADR-0009 (the player feeds the output from its own decoded copy), ADR-0023
  (vinyl scrubbing), ADR-0025 (hold-to-loop around the playhead)

## Context

The playhead tells the user which part of the file they are hearing. Seeks and holds keep that
true, because they jump. Vinyl scrubbing (ADR-0023) does not: the playhead is drawn from the hand,
while the sound chases it at no more than `rubber_max_speed` (4×). Nothing limits the distance
between them:

- When the hand moves faster than 4×, the sound falls behind for as long as the movement lasts.
  Zoomed out, a small drag covers many seconds of audio. After a 20 s move the sound needs 5 s to
  arrive, playing everything in between at a raised pitch.
- Letting go during the chase starts the spin-up from wherever the sound has got to, not from where
  the hand put the playhead. The playhead then falls back to the sound.

## Decision

**The rule.** The sound is always at the playhead. This holds for every way of moving the
playhead, existing or future, and takes precedence over smooth or continuous sound.

- The sound may lag the playhead by at most `max_audio_lag_ms` of audio, 300 by default.
- Within the limit, a gesture may close the gap audibly, as vinyl scrubbing does.
- Beyond the limit, the sound jumps to the playhead. It does not play what lies in between.
- A feature that cannot keep to this needs an ADR that amends this one.

**What is measured.** Lag is the distance in the file, in either direction, between the frame the
playhead is asked to be at and the frame the player is about to queue, divided by the sample rate.
The output delay (20 ms queued plus the device buffer) comes on top, as for every other change to
the sound.

**Vinyl scrubbing.** The player checks the lag for every block it queues (10 ms):

- Over the limit, it moves the read position to the target and crossfades from the old position
  over `scrub_crossfade_ms`, without a flush. It goes on at the hand's velocity, limited to
  `rubber_max_speed`.
- A jump during a running crossfade waits for it to finish, then goes to the newest target. A
  hand that keeps outrunning the limit is therefore heard as a series of short snippets, each
  taken from where the hand was when it started.
- Letting go applies the same check to the last target before the spin-up starts. Within the
  limit, the spin-up starts from the sound's position and the playhead follows the sound. After a
  jump it starts from a standstill at the target. The app sends the hand's exact last position for
  this, and keeps the playhead there until the jump is heard.
- Grabbing the waveform again during the spin-up follows the hand at once.

**Seeks and holds.** A seek jumps to the requested frame. A hold lays its loop around the pointer
and moves the playhead only when it must (ADR-0025); the playhead stays with the sound, not with the
pointer. Both already keep to the rule.

**Audio not decoded yet.** While scrubbing it is silent. Playback after letting go waits until the
requested frame is decoded, then starts there. It does not play other audio in the meantime.

**Contract (`sb-core`).** `ScrubFeel` gains `max_lag: Duration` and `crossfade: Duration`. The
`Player` documentation states the rule, and the conformance kit checks it for every
implementation.

**Settings.** `max_audio_lag_ms = 300`, with a minimum of 100: below that, the output delay
present at every grab could trigger a jump by itself.

## Consequences

- With the defaults, a chase lasts about 75 ms at most once the hand is still (300 ms of audio
  at 4×).
- Fast scrubs lose the continuous high-pitched sweep. Zoomed far out, one pixel can be more than
  300 ms of audio, so nearly every movement jumps.
- Slow and moderate scrubs, up to `rubber_max_speed`, sound as before.
- While the hand outruns the limit, the lag can exceed it for the length of one crossfade.
- The jump is part of the vinyl motion in `sb-core` that the deck and the conformance reference
  player share. The conformance kit checks that a far target is reached by a jump, a near one
  without, and that letting go right after a far move plays on from the target.

## Alternatives considered

- **Raising or removing `rubber_max_speed`:** the sound arrives sooner, but as a shriek, and any
  finite speed can still be outrun.
- **Limiting the time to catch up instead of the distance:** at 4×, 300 ms of catching up allows
  the sound to be 1.2 s away from the playhead. Smoother when zoomed out, but the playhead would
  visibly point at something else than what is heard.
- **Drawing the playhead at the sound while scrubbing:** they always match, but the waveform
  slips away from the hand, which ADR-0023 rules out.
- **Muting while over the limit:** never plays the wrong audio, but fast scrubs go silent and
  give no orientation.
- **A flushing seek for each jump:** cuts the output and leaves a gap; the deck can crossfade
  from its in-memory copy.
- **A limit for vinyl scrubbing only (`rubber_max_lag_ms`):** the rule covers every gesture, so
  the setting does too.

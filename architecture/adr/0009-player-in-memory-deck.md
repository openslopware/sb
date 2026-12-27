# ADR-0009: The player renders from its own in-memory decode

- Status: accepted; "the in-memory buffer belongs to the player alone" amended by ADR-0015 (the
  player shares a read-only snapshot of it)
- Date: 2026-12-20
- View: adr_0009 (`architecture/images/adr/adr_0009.png`)
- Amends: ADR-0003 (its MVP implementation note), ADR-0007 ("Playback is out of scope")

## Context

ADR-0003 noted that `sb-audio` would drive one long-lived `playbin3` and loop with segment seeks.
ADR-0008 requires gapless, sample-exact looping, and spec §6 requires that toggling loop while a
file plays takes effect without interrupting it. That toggle is how the MVP's loop key works.

An early prototype used `playbin3` before the adapter was written:

- A paused, accurate seek was sample-exact.
- Segment-seek loops set before playback were bit-exact over five periods.
- A loop turned on about 100 ms into a 0.5 s file failed. The demuxer had already read the whole
  file and signalled its end, so each re-armed seek ended immediately: 22,050 frames came out
  instead of 34,047. The demuxer runs seconds ahead of the output, so any loop decision made
  there arrives too late.

## Decision

`sb-audio` decodes each loaded file into memory with its own short-lived pipeline and feeds one
long-lived output pipeline from a cursor it controls. A seek, a loop wrap and a loop change are
all a choice of which decoded frame to push next, so they are sample-exact and gapless by
construction. Playback starts as soon as the first decoded samples exist, without waiting for
the whole decode.

ADR-0003's decision stands: playback and analysis still decode independently and share no
decode or state. The in-memory buffer belongs to the player alone.

## Consequences

- Loop on, loop off and region changes work while playing, and the `sb-core` conformance kit
  checks them bit-exactly, including a loop enabled in the last 16 ms of a file.
- The decoded file stays in RAM as 32-bit floats: about 230 MB for a 10-minute, 48 kHz stereo
  file. That is fine for samples and loops. Auditioning long tracks needs a streaming or
  windowed buffer later.
- A loop change is heard after about 20 ms of queued output plus the sink's own buffer
  (`pulsesink` defaults to 200 ms).
- End of file is detected from the sink's reported position, with a 100 ms stall fallback.
- The adapter owns more code than a `playbin3` wrapper would: two pipelines, a feed cursor and a
  map from output frames to source frames. All of it stays inside `sb-audio`.
- No contract changed. The `Player` port, its guarantees and the conformance kit are as ADR-0008
  defines them.

## Alternatives considered

- **One `playbin3` with segment seeks** (ADR-0003's note): bit-exact only when the loop is set
  before playback, so it fails spec §6.
- **Re-seek `playbin3` on loop toggle with a flushing seek**: breaks gaplessness at the toggle and
  still depends on demuxer timing.
- **Decode once and share the buffer with analysis**: rejected in ADR-0003 and still rejected.
  It would couple the two sides and make playback wait for analysis-format decoding.

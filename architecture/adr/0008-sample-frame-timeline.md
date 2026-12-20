# ADR-0008: Sample frames as the canonical timeline

- Status: accepted
- Date: 2026-12-20
- View: adr_0008 (`architecture/images/adr/adr_0008.png`)
- Amends: the `Player` guarantees in the spec (§10.1); constrains `Decoder` (ADR-0007)

## Context

Seeking must be possible down to a single sample. Planned features build on exact positions:
setting loop points, exporting loops, and marking subsections of a file to export separately.
A `Duration` with a ±1 ms tolerance cannot express that. Exact positions are also only useful if
every component agrees on them: a loop point picked while listening (player) must cut at the
same sample when exported (decoder), and a transient found by an analyzer must line up with the
waveform and the playhead.

The traps are backend-specific and must not leak (ADR-0001). Time units differ between
backends, positions get rounded when converted, output devices run at a different sample rate,
and lossy formats add encoder delay ("priming" samples at the start of MP3/AAC). The contract
has to define one timeline, and each adapter has to map its backend onto it.

## Decision

1. **Unit.** All positions and lengths in contracts are **sample frames at the source file's
   native rate**: `pub struct Frame(pub u64)`. A frame is one sample per channel. `AudioProps`
   carries `sample_rate` and `frames: Option<u64>`. `Duration` is derived for display only and
   never flows back into a position.
2. **Origin.** Frame 0 is the first sample of the decoded audio after the decoder has removed
   encoder delay/priming. Every `Player` and `Decoder` must produce the same frame numbering for
   the same file. Frames are never device frames or resampled frames.
3. **Player guarantees** (replacing ±1 ms):
   - `seek(Frame)` is sample-exact: after seeking while paused, `position() == Some(f)`, and
     playback resumes with exactly frame `f`.
   - While playing, `position()` reports the frame currently heard, compensated for output
     latency. It is approximate by nature and only used for the playhead.
   - `Loaded` reports `frames` and `sample_rate`.
   - **Gapless looping is a player responsibility:** `set_loop(Option<Region>)`. With a loop
     region set, playback runs from `region.end - 1` straight into `region.start` with no gap,
     click or dropped frame. Toggling or changing the region takes effect without interrupting
     playback. `None` = no loop: playback ends at the end of the file (`PlaybackEnded`). The MVP
     loop toggle sets the whole file as the region. The app never emulates looping by seeking on
     `PlaybackEnded`, which would leave an audible gap.
4. **Decoder/analyzer guarantees.** `BlockSink` blocks are delivered in order from frame 0 (or
   from a requested start frame, see 6). Analyzers that produce positions (onsets, beats, loop
   candidates) report them in source frames, even when their `AudioSpec` was resampled; the
   engine passes the source rate in `begin` for the conversion.
5. **Conformance tests ship with the contract.** `sb-core` provides a `conformance` test kit:
   generated fixtures with markers at known frames (a single-sample impulse at frame N, in WAV,
   AIFF, FLAC, and in MP3 and Ogg where an encoder is available), and checks every `Player` and
   `Decoder` implementation must pass. For players, this includes a gapless-loop check: a
   rendered loop of a known region, captured through a test output, must repeat bit-exactly
   (lossless formats). Swapping or adding a backend means passing this kit.
   Lossy formats are verified against the backend's own decode of the same file; a combination of
   backends that disagree on priming is flagged and not used together.
6. **Prepared for regions (post-MVP, types only now).** `pub struct Region { start: Frame, end:
   Frame }` (half-open) is in `sb-core`. Shelf items become `ShelfItem { path, region:
   Option<Region> }`; the MVP always stores `None` and has no region UI. `Decoder::decode` gains
   an optional `range: Option<Region>`, so region rendering and range analysis (zoomed waveforms)
   need no contract break later. MVP decoders may decode from 0 and skip frames before
   `start`.

**Post-MVP, sketched to check that the contracts hold:** region and loop export renders
`Decoder(range) → Encoder` (a new provider role, e.g. a WAV writer that embeds loop points in a
`smpl` chunk) instead of copying the file. `sb-export` receives the decoder and encoder injected
as traits, so it still depends only on `sb-core`.

## Consequences

- Loop-point editing later is only a matter of UI and `set_loop` calls; the player already loops
  sample-exactly.
- Seek arithmetic in `sb-app` works in frames: percentages and seconds from the settings are
  converted with the file's rate. A future "nudge by 1 frame" key and zoomed sample-level views
  need no contract change.
- Every playback/decoder adapter carries the burden of exact mapping. It converts frames to its
  backend's units without drift (for example, nanoseconds ↔ frames with round-to-nearest) and
  handles priming. The conformance kit makes that testable.
- Lossy formats are best-effort where the backend can't remove priming exactly. The kit
  documents which formats are exact for each backend.
- The persisted shelf format gains an optional `region` per item from version 1 on, so there's
  no migration later.
- The waveform `Peaks` facet stays a whole-file overview. Sample-level zoom will need range
  requests (point 6), which the contract already allows.

## Alternatives considered

- **`Duration` (nanoseconds) everywhere** — fine enough in resolution, but every conversion can
  round off by one frame, and nothing forces player and decoder onto the same origin.
- **Seconds as `f64`** — the same problems, and unstable equality.
- **Frames at the output device rate** — depends on the machine; positions would change when
  the device changes, and exported cuts would not match.
- **Add regions later with a contract change** — touches `sb-core`, `sb-app`, `sb-shelves`,
  `sb-export` and the persisted format after Phase 0; the types cost almost nothing now.

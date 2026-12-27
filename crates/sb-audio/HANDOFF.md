# sb-audio handoff (T2, amended by ADR-0039, ADR-0044, ADR-0045)

> **Status update (ADR-0045, 2026-12-27): GStreamer removed entirely.** The player adapter is
> `AudioPlayer` (renamed from `GstPlayer`); the output engines are the rust-native PipeWire
> engine (ADR-0039, feature `pipewire-output`) and the headless fake engine (feature
> `fake-output`), both behind the `OutputEngine` seam (`output.rs`). `SB_AUDIO_OUTPUT` selects
> `pipewire` / `fake` / `auto`; `SB_AUDIO_SINK` and the `gst` value are gone. Decode is the
> pure-Rust symphonia backend via `sb-decode`; the worker's primary/fallback decode chain
> keeps the fallback slot for a future second backend. Mechanism descriptions below that
> reference GStreamer, `appsrc`, ASYNC_DONE or segment seeks are T2-era history (see ADR-0039
> for the PipeWire engine's mechanisms); the `Player` guarantees and the deck/worker design
> are unchanged.

`AudioPlayer` implements the `Player` port. It passes `sb_core::conformance::check_player`
and its own port-level tests, all headless on the fake engine.

## Public API

- `AudioPlayer::new(events: EventSink) -> Result<AudioPlayer, InitError>`. Plays through the
  engine `SB_AUDIO_OUTPUT` selects: `pipewire`, `fake`, or `auto` (PipeWire when compiled in,
  else the fake engine).
- `AudioPlayer::with_capture(events) -> Result<(AudioPlayer, Capture), InitError>`, behind
  feature `test-capture` (with `fake-output`). `Capture` implements
  `sb_core::conformance::CaptureOutput`. It renders in real time at the source rate and
  channel count.
- `InitError`.
- `PipeWireLiveInput::new(events: EventSink) -> Result<Self, String>` (feature
  `pipewire-input`, in the default set), implementing `sb_core::LiveInput` (ADR-0044): the
  default input device as a live beat source. See "Live input" below.

## Design

tasks.md sketched one `playbin3` with segment seeks. That design cannot toggle a loop while
playing (evidence below), which is the MVP's main loop use (spec §6). The adapter therefore
decodes into memory first and feeds one long-lived output pipeline from a cursor:

- **Decode**, one per `load` (ADR-0038): a `sb-decode` call on its own thread
  (`decoder.rs`), `specs = [AudioSpec::NATIVE]`, no range — F32LE interleaved at the source
  rate and channel count, decoded as fast as it can into the deck. The backend is the
  pure-Rust `SymphoniaBackend` (the only one since ADR-0045); the worker's fallback slot
  stays for a future second backend. A failure after the first block is reported as-is,
  since the worker may have opened the output on that format.
- **Output**, long-lived: an engine behind the `OutputEngine` seam (`output.rs`) —
  `PipeWireOutput` (`pipewire_output.rs`, ADR-0039) on a dedicated thread with a process
  callback, or `FakeOutput` (`fake_output.rs`) rendering into memory in real time. A feed
  cursor into the decoded samples pushes 10 ms blocks and keeps about 20 ms queued.
  Playback starts as soon as the first decoded buffers exist. It does not wait for
  the whole decode.

Seeks, loop wraps and loop changes are all decisions about which decoded frame is pushed next.
They are exact by construction, and no demuxer seek precision is involved.

### Data shapes

- `Deck` (`deck.rs`), one `Mutex`. It holds the decoded `Pcm` (samples, rate, channels,
  `complete`), the `loop_region`, the `Feed` and the `Playhead` read model.
  - `Feed` has `cursor` (next source frame), `out` (output frames pushed since the last flush)
    and `spans` (output frame -> source frame at each wrap, capped at 4096). Its `state` is
    `Running` or `Tail { out_end }`.
  - `Playhead` is `Unloaded`, `Exact(Frame)` or `Rolling`. `Rolling` asks the output pipeline
    and maps the answer through `spans`.
- The `Worker` lifecycle (`worker.rs`) is
  `Phase = Idle | Opening(Opening) | Open(Open) | Failed`.
  - `Opening` holds the decoder plus a pending `play` and `seek`, applied when the output
    starts.
  - `Open` holds `playing`, `announced` (`Loaded` sent), `flush: Idle | InFlight { queued }`
    and `end: Feeding | Draining | Ended`.
- `Gate` holds the load generation and the `EventSink`. `load()` advances the generation under
  the same lock that `emit` checks, so once `load` returns no event for a replaced file can be
  emitted.

### Threads and what each owns

- **Caller thread.** It runs the `Player` methods. It writes only the playhead (on `load`,
  `seek` and `stop`), tagged with a command sequence number, and sends a message. `position()`
  reads the playhead and, when `Rolling`, queries the output pipeline.
- **Worker thread.** It owns the output pipeline, the decode handles and the `Phase` state
  machine. Commands and messages arrive on one channel, so they are handled in posting order.
  - Output messages carry an epoch, which is bumped after each READY.
  - Decode messages (`DecoderFormat`, `DecoderDone`) carry the load generation.
  - The worker overwrites the playhead only when the caller has written nothing newer than the
    commands the worker has handled.
- **Decode thread** (one per load, `decoder.rs`). It runs the `sb-decode` call; its `BlockSink`
  appends samples to the deck (checking the generation) and pumps. Dropping the handle cancels
  the decode and joins the thread before the deck is reset.
- **Output engine thread** (PipeWire) / render thread (fake). The engine pulls blocks on its
  own schedule (process callback / real-time render); a flush moves the feed to the flush
  target and posts `Msg::Flushed`.

Every pump pushes while holding the deck lock, so buffers leave in cursor order. A refused push
(flushing or stopped) leaves the cursor where it was.

## Live input (ADR-0044)

`pipewire_input.rs` mirrors `pipewire_output.rs`'s dedicated-thread pattern (pipewire-rs
types are `!Send`): own thread, `MainLoopRc`, command-poll timer, stream callbacks on the
mainloop (no RT_PROCESS). Every port call returns at once (ADR-0005): the daemon connect
and stream negotiation run asynchronously on the capture thread, and failures arrive as
`AdapterEvent::LiveInputError` with a domain-terms message — "audio server unavailable"
(daemon unreachable), "no input device" (stream error, open failure, or the 3 s negotiation
timeout), "input device busy", "permission denied" — whether the open failed or the capture
stream failed mid-session. `start` while a stream exists and `stop` while none does are
no-ops; after a failure the stream is torn down, so a later `start` retries. Differences
from the output engine:

- The daemon connection is deferred to the first `start`; the format param offers F32LE
  with rate and channels left open, so the graph negotiates the source's native format and
  `param_changed` parses it and resets the block processor.
- The process callback reads the dequeued buffer (chunk offset/size, LE f32) and hands it to
  `BlockProcessor`, the daemon-free path: level bucket (min/max, one per 10 ms of capture,
  ≤100 events/s), downmix to mono (channel mean), rubato `SincFixedIn` resample to 44.1 kHz
  (same parameters as sb-decode's backend, 1024-frame chunks) when the source rate differs,
  then `sb_analyzer_tempo::live::LiveTempo`. `LiveInputTempo` is emitted whenever the
  estimator's reading changes; `LiveInputLevel` per bucket. No raw audio crosses the port.
- Tests: `BlockProcessor` unit tests run headless (level throttling and extrema, anti-phase
  downmix cancellation, no reading before ~6 s, 120 BPM click tracks at 44.1 kHz mono and
  48 kHz stereo read within 0.5 BPM, session restart re-emits).
  `tests/pipewire_input_error.rs` is hermetic and runs by default: with `PIPEWIRE_REMOTE`
  pointed at a nonexistent socket it asserts `start` returns at once and the failure
  arrives as `LiveInputError` ("audio server unavailable"), including on a retried start.
  `tests/pipewire_input_live.rs` is gated on `SB_PIPEWIRE_TEST=1` like `pipewire_live.rs`
  and asserts capture-level events arrive from the real default source; the mid-capture
  error path (daemon dropping the source mid-session) is not exercised live — it shares the
  state-error handler with the open-failure path.

## How each `Player` guarantee is met

- **`load` replaces the file, clears the loop, never reports a replaced file.** The output goes
  to READY, which joins its threads. Then the epoch is bumped, the old decode is cancelled and
  its thread joined, and the deck is reset. Events pass through `Gate`. Tests: the conformance
  replace check, and the 50-file load storm, after which only the last file's events appear.
- **`Loaded { frames, sample_rate }` once ready.** It is emitted on the output's first preroll.
  `frames` is the decoded count if decoding has finished by then, otherwise the decode's
  duration estimate (the `begin` props, a container duration query). It is exact for WAV, AIFF and FLAC; see Lossy formats for the one
  exception.
- **Paused after `load(_, false)`.** The output prerolls paused at frame 0.
- **`seek` is sample-exact, clamps, keeps the play state.** The worker sets the deck's flush
  target and flush-seeks the output to time 0. `seek-data` moves the cursor. `position()`
  returns the target at once from the caller-written playhead. The tests check the exact
  rendered frame and frame count after a seek.
- **Newest of several pending seeks wins.** Seeks during an in-flight flush coalesce into
  `queued` and are applied on ASYNC_DONE.
- **Seeks before ready apply once ready.** They are held in `Opening.seek`, and the output
  starts at that frame.
- **`position()` is cheap and non-blocking.** It takes one short mutex and at most one position
  query. While playing, the audio sink's position query reports the frame heard, compensated
  for latency.
- **Gapless `set_loop`.** See the next section.
- **`None` plays to the end, then `PlaybackEnded`.** See the next section.
- **`stop` halts and rewinds to 0.** The output pauses and flushes to 0.
- **Every call returns immediately.** Each call takes one short mutex and one channel send.
  The storm test asserts 50 loads in under 200 ms.

## Gapless looping

`Deck::next_step` decides each push:

- With a loop region, and the cursor at or before the region end, the limit is the region
  end. Otherwise it is the end of the file.
- At the limit, the cursor wraps to `region.start`. With no region it stops in
  `Tail { out_end }`.
- The output timeline never jumps. Output timestamps keep counting, so the sink sees one
  continuous stream, and a wrap is a seamless sample splice. Only `spans` records the source
  jump.
- A cursor past the region end, as after seeking beyond it, plays to the end of the file and
  then wraps. Spec §5 says seeking past N "wraps to the loop start if looping".

A loop change applies from the cursor, which is about 20 ms ahead of the sink, plus the device
buffer.

EOS is held back. At `Tail` the worker polls the output position every 5 ms. It pushes EOS only
when everything fed has been heard, or when the position has stalled for 100 ms while playing.
So a loop enabled during the last moments of a file resumes the feed with no gap. A sample
shorter than the device buffer is always in that state. If the sink had already run dry, the
adapter flush-restarts at `region.start` instead, because continuing the timeline would hand
the sink late buffers.

### Evidence

The prototype ran on playbin3, outside the crate, and has since been deleted:

- **A.** A paused `FLUSH|ACCURATE` seek to frame 20000 rendered 24100 frames, bit-exact. EOS
  carries the seek's seqnum.
- **B.** Segment-seek loops of [5001, 9000) and of the whole file were bit-exact over 5
  periods. SEGMENT_DONE does not carry the seek seqnum.
- **C.** Toggling the loop on while playing in real time did not work. The stop-only segment
  update arrived about 100 ms into a 0.5 s file. playbin3 had already demuxed the whole file
  and sent EOS. Each re-arm seek returned SEGMENT_DONE about 20 µs later, and the output was
  22050 frames instead of the 34047 expected. The demuxer runs seconds ahead of the sink, so
  any loop decision made there comes too late.

The adapter's own tests compare every rendered frame bit for bit against the float WAV source:

- `check_player`: paused seek then play to the end, seek after the end then play, whole-file
  loop, inner loop [5001, 9000), replacement.
- Enabling the loop mid-play.
- Enabling it in the last 16 ms of a 4000-frame file. A mutation check showed this test fails
  when the resume branch is replaced by a flush.
- Clearing the loop while looping. The output ends exactly at a pass boundary, then
  `PlaybackEnded`.
- Changing the region while looping.
- Seeking to the end while looping, which wraps.

## Lossy formats (measured, impulse at frame 22051 of a 44100-frame stereo file)

| Format | Encoder | `Loaded.frames` | Frames rendered | Impulse offset |
| --- | --- | --- | --- | --- |
| MP3 | `lame` (gapless tag), `mpg123audiodec` | 44100 | 44100 | 0 |
| Ogg Vorbis | `ffmpeg -c:a libvorbis`, `vorbisdec` | 44100 | 44101 | 0 |

Priming is removed exactly for both. Vorbis decodes one frame more than the source length.
`Loaded` reports the container's estimate (44100) because it is emitted before decoding
finishes. From then on the adapter uses the decoded count (44101) for clamping and for the end
of the file. The test asserts an offset within plus or minus 2 frames and prints the numbers.

## Tests

`CARGO_TARGET_DIR=target/t2 cargo test -p sb-audio --all-features` runs these. Without
`test-capture`, only the unit tests and `device_sink` run.

- `time` unit tests: the frame <-> nanosecond round trip is exact at 8 rates, and
  element-computed (floored) timestamps round back to the same frame.
- `tests/conformance.rs`: `check_player`.
- `tests/player.rs`, 13 tests:
  - Loaded length and rate for WAV16, WAV F32, AIFF and FLAC.
  - An empty file.
  - Enabling the loop mid-play, and in the tail.
  - Clearing the loop.
  - Changing the region.
  - The load storm.
  - Corrupt, non-audio and missing files, followed by recovery.
  - A burst of paused seeks.
  - A seek before ready.
  - `stop`, and play after the end.
  - Position tracking and seeking to the end.
  - Lossy offsets.
- `tests/device_sink.rs`: `SB_AUDIO_SINK` is honoured (`fakesink sync=true`, real-time end), and
  an unknown sink is an `InitError`.

All 8 consecutive full runs passed, as did 4 concurrent runs of `player.rs`.

## Deviations from tasks.md

- **No `playbin3` and no demuxer segment seeks.** See Evidence. Frames and nanoseconds convert
  only on the output timeline: frames to ns round up, ns to frames round to nearest. The round
  trip is exact.
- **`new` returns `Result<GstPlayer, InitError>`.** GStreamer may be missing, or
  `SB_AUDIO_SINK` may be invalid. T8 can show that instead of panicking.
- **"Stale bus messages for a previous URI are dropped"** is implemented with per-load decode
  threads tagged by generation, the output epoch, and `Gate`. There are no URI comparisons.

## Known gaps and risks

- **Memory.** The whole decoded file is held as `f32`: frames × channels × 4 bytes. A
  10-minute 48 kHz stereo file is about 230 MB. That is fine for samples but heavy for long
  recordings. A bounded window around the cursor and the loop region would fix it, without
  changing the contract.
- **Not verified on a real device.** The sandbox has no audio device or PipeWire socket. These
  are expectations, not measurements:
  - Loop changes should be heard after about 20 ms plus the sink's buffer (`pulsesink` defaults
    to 200 ms).
  - The device sink should clip buffers to the segment the same way the capture does.
  - T8 should listen to a loop toggle on a short one-shot and on a long file.
- **End detection is position-based.** EOS is pushed when the heard position reaches the fed
  end, or after a 100 ms stall. A backend whose position query misbehaves would delay
  `PlaybackEnded` by up to that stall.
- **Late loop enable.** A loop enabled after the sink has played every fed frame (the file
  already ended audibly, but EOS is not yet out) restarts with a flush, which leaves a short gap.
- **First audio stream only.** A format change mid-stream drops the changed buffers, with a
  warning.
- **Loaded before decode finishes.** For long lossy files, `Loaded.frames` is the container's
  estimate (see Lossy formats).

## Contract requests

1. Resolved in sb-core: `Loaded.frames` may be an estimate; seeks clamp to the decoded length.
2. Resolved in sb-core: `play()` after `PlaybackEnded` restarts from frame 0.
3. Resolved in sb-core: a seek past the loop region plays to the file end, then wraps.
4. Resolved in sb-core: `position()` before `Loaded` and after `PlayerError` is specified.
5. Resolved in sb-core: the end of playback pauses the player, so a seek after `PlaybackEnded`
   stays paused.

## New dependencies

`sb-analyzer-tempo` and `rubato` (both already workspace dependencies), optional and gated
under feature `pipewire-input` (`dep:pipewire`, `dep:spa-sys`, `dep:sb-analyzer-tempo`,
`dep:rubato`; in the default set) for the live input adapter (ADR-0044) — builds without
the feature compile neither. Feature `test-capture` enables `sb-core/conformance` for
`CaptureOutput`. The integration tests that need features declare `required-features`.

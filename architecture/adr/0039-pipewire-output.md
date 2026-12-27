> **SUPERSEDED by ADR-0045** (partial): the `GstOutput` fallback engine, the `gst-output`
> cargo feature and the GStreamer fallbacks in the engine selection are removed; requirement
> 2 (a build with no GStreamer references at all) is fulfilled and is now the only build. The
> output-engine seam, the PipeWire engine and the latency decisions stand.

# ADR-0039: Rust-native playback output through PipeWire, GStreamer output as fallback

- Status: accepted; the GStreamer output engine superseded by ADR-0045 (the seam, PipeWire
  engine and latency decisions stand)
- Date: 2026-12-25
- View: adr_0039 (`architecture/images/adr/adr_0039.png`)
- Extends: ADR-0009 (in-memory deck), ADR-0038 (shared decode crate), ADR-0003

## Context

Decode and probe are rust-native primary since ADR-0038 (symphonia backend/probe, Gst
fallbacks). The remaining GStreamer role with no rust-native counterpart is playback
**output**: `appsrc ! audioconvert ! audioresample ! <sink>`, the position clock queries,
and the flush/EOS bus messages in `sb-audio`.

Requirements, decided 2026-12-25:

1. A rust-native playback output engine, with the GStreamer output as fallback.
2. Eventually a build with **no GStreamer references at all** — the build system must
   support it (cargo features), not just the code.
3. **PipeWire with tight latency control**: quantum/buffer negotiation and latency
   reporting must be accessible, not hidden behind an abstraction.
4. C libraries are acceptable (libpipewire); GStreamer references are not, in the
   gst-free build.

The `Player` port guarantees (ADR-0008/0009) must survive any output engine: sample-exact
seeks, gapless loops and loop changes, latency-compensated `position()`, `PlaybackEnded`
timing, and every call returning immediately.

## Decision

1. **An output-engine seam inside `sb-audio`.** The deck pump already pushes f32 blocks
   and the worker already handles output messages; the seam formalizes this as an output
   trait (accept blocks, report heard frames, flush). Two engines implement it:
   `PipeWireOutput` (primary) and `GstOutput` (the current pipeline, fallback). Selection
   mirrors the decode chain: primary first, fallback when the primary fails to initialise.
2. **pipewire-rs** (`pipewire` + `libspa-sys` crates, libpipewire 1.6 dev present in this
   environment) as the PipeWire client: a stream with F32 interleaved at the deck's rate
   and channel count, SPA buffers/quantum params for latency control, and the pull-based
   `on_process` callback filling buffers from the deck's feed cursor — the callback *is*
   today's `need-data` pump, so the 10 ms blocks / ~20 ms lead become explicit quantum and
   buffer params. `RT_PROCESS` for realtime processing.
3. **Build structure for gst-free builds**: cargo features. `sb-audio` gains
   `pipewire-output` and `gst-output` (both default); `sb-decode` gains a `gst` feature
   (default) gating `GstBackend`/`GstProbe`; the binary composes whichever engines are
   compiled and feature-gates its `gst::init()`. A build with the gst features disabled
   has no GStreamer references; it still links libpipewire (accepted) and libc.
4. **Latency control**: quantum and buffer sizes become explicit stream params (today they
   are implicit in appsrc's lead), and `position()` compensation reads PipeWire's
   time/latency params instead of the gst clock query.
5. **Seek design (from the measured spike findings)**: seeks are feed-cursor moves with a
   bounded lead drain, or crossfades — `stream.flush()` is **not** used for seeks: the
   epoch-correlated monitor recording showed it does not retract queued audio and produces
   an audible discontinuity pop. The deck's cursor-owned seek model (ADR-0009) carries over
   unchanged; only the output timeline restart changes mechanism.
6. **Threading**: pipewire-rs 0.10 types are entirely `!Send`/`!Sync`, so `PipeWireOutput`
   lives on a dedicated output thread running its mainloop. The worker and caller threads
   communicate with it via messages and atomics (`heard_frames` published for
   `position()`); decoder-thread pumps route through the output engine rather than touching
   the stream directly.

## Consequences

- `sb-audio` gains an output-engine seam; the deck/feed/worker machinery is already
  output-agnostic (pump pushes blocks, worker handles messages) and stays.
- New C dependency: libpipewire (accepted). A gst-free build still links libpipewire.
- Testing: the conformance/player tests currently render through a gst capture sink. A
  PipeWire output needs either a running PipeWire daemon (binaries and dev files are
  present in this environment) or a fake output engine on the new seam for headless
  tests — decided in the feasibility spike.
- Packaging: PipeWire is normally a user session service the app connects to, not a
  bundled library; gst-free builds drop the bundled gst plugins (packaging already
  follows `sb_core::AUDIO_EXTENSIONS`).

## Implementation questions — status after the spike

1. **Seek/flush semantics — answered** (decision 5 above): flush does not retract and
   pops; seeks are cursor moves with bounded lead drain or crossfades.
2. **Headless testing — partially answered**: the live session plus monitor recording
   (parecord on the sink monitor) works as a verification harness; spawning an isolated
   daemon for automated tests is still open. A fake output engine on the seam remains
   the fallback plan for headless CI.
3. **Heard-frames query — answered**: `heard ≈ ticks − delay` (`queued` reads 0 with the
   MAP_BUFFERS pull model); published via atomics from the output thread.
4. **Defaults — partially answered**: the requested quantum is honored, but buffers
   negotiate at ~48 quanta, so buffer-count negotiation (`SPA_PARAM_Buffers` via
   `update_params`) is the dominant lever; a hand-rolled pod stalled negotiation and
   needs a proper pod builder.

## Spike findings (preliminary, 2026-12-25; raw logs were experiment output, not retained)

- The requested `node.latency` quantum **is honored** (all timings multiples of the
  requested 256), but buffers negotiate at **48 quanta** (~256 ms) per process call, so
  `ahead` (written − stream position) sits at ~12032 fr. Quantum alone does not bound
  latency; buffer-count negotiation (`SPA_PARAM_Buffers` via `update_params`) is the
  dominant lever — a hand-rolled pod stalled negotiation and needs a proper builder.
- `stream.flush(drain=false)` exists and returns Ok, but an epoch-correlated monitor
  recording (parecord on the sink monitor + epoch prints in the spike) shows it does
  **not** retract queued audio: heard segment durations match written durations
  (440 Hz: 3.008 s heard vs 3.072 s written; 880 Hz: 3.000 s vs 3.072 s) and the pitch
  switch was heard with the same write→hear latency as ordinary audio (~1.84 s vs
  ~1.83 s onset latency on this chain). The flush **is not click-free**: a measured
  discontinuity pop (jump 7032 ≈ 21% full scale) sits exactly at the flush, plus small
  frame losses (~0.06-0.07 s per segment). **Design implication: seeks must not rely on
  flush()** — move the feed cursor and let a small lead drain (bounded latency), or
  crossfade. Total write→hear latency on the test chain was ~1.8 s, dominated by the
  virtual-sink/monitor path rather than the stream's own ~0.25 s lead.
- Heard-frames formula that works with the MAP_BUFFERS pull model:
  `heard ≈ ticks − delay` (`queued` reads 0); `delay` was a stable 3 × quantum.
- pipewire-rs 0.10.1 is entirely `!Send`/`!Sync`: the single-threaded `MainLoopRc` +
  `Loop::add_timer` pattern works cleanly for diagnostics/flush/quit.

## Alternatives considered

- **cpal** — rejected for this requirement: `BufferSize::Fixed` is a request the PipeWire
  server quantum can override (confirmed by issue reports), and cpal exposes no quantum or
  latency params. Remains a candidate for a future cross-platform output engine.
- **jack via pipewire-jack** — an extra compatibility layer between the app and PipeWire;
  native stream params preferred.
- **alsa-rs via pipewire-alsa** — the bridge translates ALSA period sizes to server
  quanta; requests may not be honored.
- **rodio / portaudio-rs / sdl2** — playback-only or coarse latency control; not appropriate.
- **A pure-Rust PipeWire protocol implementation** — not realistic.

## Status note — build structure and headless test engine landed (2026-12-26)

Recorded after the increment that followed the PipeWireOutput engine; the decision text
above is unchanged.

- **Decision 3 (gst-free build structure) — landed.** `sb-audio` has `gst-output` and
  `pipewire-output` (both default) plus `fake-output`; `sb-decode` has `gst` (default);
  the binary forwards `gst-output`/`pipewire-output` and gates `gst::init()` and the Gst
  decoder/probe registration. Workspace deps on `sb-audio`/`sb-decode` use
  `default-features = false` so `--no-default-features` really drops GStreamer. Verified:
  `cargo build -p samplebrowser --no-default-features --features pipewire-output` compiles
  clean, `cargo tree` lists no gstreamer crates, and `ldd` shows no libgst* (only
  libpipewire/libc).
- **Runtime selection — landed as decided.** `SB_AUDIO_OUTPUT` unset or `auto` prefers
  PipeWire when compiled in (GStreamer fallback on init failure), else GStreamer; the
  explicit `gst|pipewire|fake` override wins.
- **Headless testing (open question 2) — answered by option A.** A fake output engine on
  the seam (`sb-audio/src/fake_output.rs`, feature `fake-output`) queues pushed blocks like
  the appsrc and plays them in real time on a render thread, with gst-like flush semantics
  (timeline restart at 0, queue dropped, deck flush target applied). The whole player
  suite and the player conformance kit pass on it unchanged, so the test Rig defaults to it
  (`SB_AUDIO_OUTPUT=fake` forced once per test process; `=gst` keeps the suite on the gst
  capture). Live-daemon tests sit behind `SB_PIPEWIRE_TEST=1`
  (`tests/pipewire_live.rs`, verified against the session daemon). The gst-free test run
  (`cargo test -p sb-audio --no-default-features --features pipewire-output,fake-output,test-capture`)
  is green; only the opus fallback test and the `SB_AUDIO_SINK` test are gst-only.
- **Still open:** buffer-count negotiation (`SPA_PARAM_Buffers`) for tight latency control
  (decision 4) — deliberately out of scope for this increment.

## Status note — playhead smoothing, tail stall, buffer negotiation landed (2026-12-26)

Recorded after the playback-smoothness increment; the decision text above is unchanged.
All measurements below are from silent probe runs (digital-silence fixtures) against the
session daemon on the ADR-0039 spike chain (virtual-stereo loopback to the UMC1820).

- **Playhead interpolation — landed.** `position()` read the raw heard counter, which
  only advances at process-callback boundaries; with the daemon-default buffering
  (~48 quanta, ~256 ms per callback) the playhead froze for a quarter second and jumped
  (measured: 15 position changes in 4 s, 12288-frame steps). The output thread now also
  publishes a smoothed playhead atomic — heard plus wall-clock elapsed since the last
  boundary, re-anchored at each boundary, clamped to 500 ms run-ahead, mirroring the fake
  engine's `due()`. The raw counter stays authoritative for the worker's tail watch.
  Measured after: 795 changes in 4 s, ~240-frame (5 ms) steps. A playhead-smoothness
  watch was added to `tests/pipewire_live.rs`.
- **Tail stall window — fixed.** `TAIL_STALL` was 100 ms while the heard counter updates
  only at callback boundaries (~256 ms apart), so the stall detector fired mid-gap and
  ended playback early (measured: `PlaybackEnded` at raw heard 37120 of out_end 48000,
  cutting the last ~227 ms and snapping the playhead). Raised to 600 ms with a comment
  tying it to the engine's heard-update period; the tail now fires via
  `heard >= out_end` (measured: `heard=48384 out_end=48000 stalled=false`).
- **Decision 4 (buffer-count negotiation) — landed.** The stream now offers an explicit
  `SPA_PARAM_Buffers` pod at connect (default 512 frames/buffer x 16 buffers, stride =
  channels x 4, align 16; `SB_PIPEWIRE_BUFFERS=<frames>` overrides, `=0` disables). The
  earlier hand-rolled attempt stalled because the pod was malformed: the required
  `SPA_PARAM_BUFFERS_buffers` key was missing and `blocks` (data blocks per buffer) was
  mistyped as an Id instead of an Int — per spa/param/buffers.h all keys are Int.
  Measured with the offer: process-callback boundaries every ~10.7 ms (512-frame steps,
  was ~256 ms / 12288 frames), seek->flush-apply latency 1.9-10.3 ms (was up to ~256 ms,
  the scrub-burst period), 1 s file plays in real time with the playhead arriving at the
  end smoothly (+99..167-frame final steps, was a +6438-frame snap), and 1 % CPU for the
  engine. A startup watchdog posts `Msg::OutputError` if a stream has not reached
  Streaming within 5 s, so a rejected offer on some other daemon fails loudly with the
  opt-out named instead of stalling silently in Paused.

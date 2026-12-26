# PipeWire output spike (ADR-0039 feasibility)

Binary: `spike/src/bin/pw_output.rs` (pipewire-rs 0.10.1, libpipewire 1.6.12).
Run from `spike/`:

```sh
cargo run --bin pw_output -- --quantum 256 --seconds 6 --flush-at 3
# options: --quantum N --rate R --channels C --seconds N --flush-at N --target NODE_ID --buffers N
# sink node ids on this machine (pw-dump): 51 FiiO BTR1K (BT), 44 Behringer UMC1820,
# 69 Virtual Stereo Output, 71 Yeti Nano
```

You hear a 440 Hz tone (amplitude 0.2) on the default output; at `--flush-at` the stream
is flushed and the tone switches to 880 Hz. **Listen for when the pitch changes**:

- pitch changes *immediately* at the flush → queued audio was retracted (seek-safe design possible)
- pitch changes *late* (after the `ahead` buffer drains, ~0.25 s here) → queued audio plays
  out first; sample-exact seeks need a design answer (smaller lead, or another retraction mechanism)

The binary prints a diagnostics line every 500 ms:
`ticks` (stream position, frames) · `delay` (PipeWire's reported device+graph delay, frames) ·
`queued` (bytes queued; reads 0 with the MAP_BUFFERS pull model) · `heard~` (ticks − delay −
queued_frames) · `written` (frames we pushed) · `ahead` (written − ticks = total buffering
in the path) · `calls` (process-callback invocations).

## Findings so far (this machine, live session)

1. **Seek/flush**: `stream.flush(drain=false)` exists, returns Ok, stream stays Streaming,
   `ticks` continues monotonically (no position jump). The `ahead` column did not shrink
   after flush (12032 → 14592 fr), so the numbers show no retraction — the audible
   pitch-switch test above is the definitive check (pending your run).
2. **Session/headless**: connecting to the running session daemon is trivial (this machine
   runs pipewire + wireplumber + pipewire-pulse). Whether an *isolated* daemon can be
   spawned for automated tests is still open; the spike used the live session.
3. **Heard frames**: `Time { now(ns), ticks(frames), delay(frames), queued(bytes) }`.
   `delay` was a stable 768 fr (= 3 × the requested 256 quantum). `queued` reads 0 with
   the MAP_BUFFERS pull model, so `heard ≈ ticks − delay` is the usable formula here;
   `ahead` (written − ticks) is the honest end-to-end buffering metric.
4. **Defaults / latency control**: the requested `node.latency=256/48000` **was honored**
   (every timing is a multiple of 256; the session's `default.clock.quantum` is 1024 but
   the stream ran at 256). However each process call fills a **48-quantum buffer**
   (12288 fr ≈ 256 ms), so total buffering (`ahead`) is ~12032 fr ≈ 250 ms. **Quantum
   alone does not bound latency — buffer count is the dominant lever.**
5. **Buffer negotiation**: a hand-rolled `SPA_PARAM_Buffers` pod (blocks/size/stride via
   `PodSerializer`) **stalls negotiation** — the stream never leaves Paused and `time()`
   returns EIO, for any `--buffers N`. The pod may be malformed or the request refused;
   needs the proper pod builder or further investigation. This is the key lever for
   tight latency and the top implementation item.

## API notes for the implementation (pipewire-rs 0.10.1)

- All types are `!Send`/`!Sync`: use the single-threaded `MainLoopRc` + `Loop::add_timer`
  pattern (diagnostics/flush/quit from a timer callback on the loop thread) — no locking
  needed. `ThreadLoop` exists for multi-threaded apps.
- `StreamBox` borrows the `Core`; a `'static` timer closure needs the core leaked or
  scoped accordingly (the spike leaks it — fine for process-lifetime objects).
- `Pod::from_bytes` returns borrowed views over the byte buffer; keep the store alive
  across `connect` (connect copies the params).
- `properties!` accepts any `Into<Vec<u8>>` (Strings work) — `NODE_LATENCY => "256/48000"`
  requests the quantum.
- `AudioFormat::F32LE` is the interleaved f32 variant (`F32P` is planar).
- `stream.update_params(&mut [&Pod])` exists for runtime renegotiation (untested here).

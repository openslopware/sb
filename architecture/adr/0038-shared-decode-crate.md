> **SUPERSEDED by ADR-0045** (partial): decision 2's "the GStreamer backend comes first",
> the Gst backend/probe and the `gst` cargo feature are retracted — the symphonia backend is
> now the only one compiled. The shared `sb-decode` crate, its streaming API and the
> pluggable-backend decision stand.

# ADR-0038: One shared decode crate behind playback and analysis

- Status: accepted; the GStreamer backend/probe superseded by ADR-0045 (the crate, API and
  pluggable backends stand)
- Date: 2026-12-25
- View: adr_0038 (`architecture/images/adr/adr_0038.png`)
- Amends: ADR-0003 (consequence), ADR-0007 (crate table, dependency rule)

## Context

Playback and analysis decode independently (ADR-0003), and today they also *implement*
decoding independently: `sb-audio` runs its own `uridecodebin ! audioconvert ! appsink`
pipeline per load (native rate/channels, streaming into the `Deck`), while `sb-decode-gst`
runs its own `uridecodebin ! tee !` per-`AudioSpec` pipeline with `audioresample` branches.
The two share no code — ADR-0003 lists that as a deliberate consequence ("so two agents can
build them in parallel").

That separation now costs us: any alternative decode backend — in particular the pure-Rust
symphonia decoder under discussion — would have to be written twice, once per consumer. At
the same time ADR-0037 (proposed) wants the player process to shed GStreamer, and static
AppImage packaging favours pure-Rust decoding.

The two consumers' needs overlap on a common denominator — path → stream of native-rate f32
blocks + props (rate, channels, frame estimate) + cancel + error/codec mapping + format
sniffing — and differ on everything built on top: multi-spec fan-out, range decodes and
resampling (analysis) versus streaming append into the `Deck` with early playback start
(playback; seeks happen over decoded memory, never in the decoder).

Forces: behavior parity must be provable (the conformance kits `check_player` and
`check_decoder` guard both adapters); the support-crate dependency rule (mvp-spec §10,
ADR-0007) already has precedent for shared libraries (`sb-proc`, `sb-index`); the extraction
must not force a backend switch.

## Decision

1. **A new support crate `sb-decode`** (depends only on `sb-core`, like `sb-proc`) owns all
   file→PCM decoding, exposing one streaming API shaped like the `Decoder` port:
   `decode(path, specs, range, sink, cancel) -> Result<AudioProps, DecodeError>`, plus cheap
   `can_decode` sniffing and codec identification.
2. **Backends are pluggable inside the crate.** The GStreamer backend comes first — today's
   `sb-decode-gst` decoder/probe code moved verbatim, a behavior-preserving extraction. The
   pure-Rust symphonia backend (with rubato resampling) follows behind the same API,
   folding the planned `sb-decode-symphonia` (ADR-0007) into a backend rather than a
   separate crate.
3. **`sb-audio` decodes through `sb-decode`** with `specs = [NATIVE]`, `range = None` and a
   sink that appends to the `Deck`; its output pipeline (appsrc → sink) stays in `sb-audio`.
4. **`sb-decode` implements the `sb-core` `Decoder` port** for the analysis engine;
   `sb-decode-gst` is retired once the extraction is proven by the conformance kits.
5. **Extraction lands before any backend switch.** `check_player`, `check_decoder` and the
   bit-exact port tests must pass unchanged at every step.

## Consequences

- ADR-0003's *contract* is unchanged — playback and analysis still decode each file
  independently, share no runtime state, and their backends remain replaceable. Its
  "share no code beyond backend initialisation" *consequence* is amended: the two
  workstreams now couple on one crate's API, which is the real cost of this decision.
- mvp-spec §10 and ADR-0007's amended dependency rule gain `sb-decode` as a designated
  support crate; ADR-0007's crate table row for `sb-decode-symphonia` is amended accordingly.
- ADR-0037 benefits directly: the player process can drop GStreamer for decoding (audio
  output remains a separate decision).
- Resampling for non-native specs moves behind the shared API: the Gst backend keeps
  `audioresample`; the symphonia backend must reproduce the exact-length guarantees in Rust.

## Spike evidence (2026-12-25, worktree `vibe/symphonia-spike`, `spike/` crate)

Measured with symphonia 0.5.5 + rubato 0.15 against the sb-core conformance kit and the
same fixtures GStreamer was measured on (full output: `spike/RESULTS.md` on the spike
branch):

- **Lossless parity: PASS.** `check_decoder` passes in full — WAV16, WAV float, AIFF16 and
  FLAC16 whole and range decodes, mono + native in one decode, begin-before-blocks, cancel.
  AIFF is supported (symphonia 0.5.5 `aiff` feature). Impulse positions and frame counts are
  exact.
- **MP3 gapless: GAP.** Impulse lands at +1105 frames (the LAME encoder delay) and the decode
  delivers 46080 frames for a 44100-frame source; GStreamer measures offset 0 / 44100.
  symphonia 0.5.5 does not trim priming/padding from the LAME tag — the backend must parse
  the Xing/LAME header and trim itself.
- **Ogg Vorbis: offset exact, length needs trim.** Impulse at offset 0 (matches GStreamer),
  but 44224 frames delivered vs GStreamer's 44101 — the final partial packet is not trimmed
  to the granule position. Backend must trim the tail.
- **Estimates exist up front** (`n_frames` on codec params) for every format including Opus,
  but lossy estimates are raw container counts (MP3 46080, Vorbis 44224), not
  gapless-adjusted like GStreamer's; AIFF's estimate is 2 frames off. Begin props may carry
  estimates per the port contract, so this is acceptable with documentation.
- **Seek is packet-granular, not sample-accurate.** `SeekMode::Accurate` lands before the
  target on every format (WAV 21888 vs 22051; FLAC 20480; MP3 20736; Vorbis 22016, whose
  first packet decodes 0 frames). Range-exact delivery requires decode-and-trim by packet
  timestamp in the backend (or decode-from-start, as the spike's decoder does).
- **Opus: confirmed gap.** The Ogg demuxer finds the stream and its params, but no decoder is
  registered ("unsupported codec").
- **rubato does not hit exact lengths natively.** 44100→48000 gives 47963 (single chunk) or
  49004 (1024-frame chunks) vs the required 48000; similar over/undershoot at other ratios.
  The backend must trim or zero-pad at EOS — the same hold-back/trim strategy the Gst
  backend uses with `audioresample`.

None of the gaps block the shared-crate decision: all are backend-internal compensation work,
and the conformance kit proves the API shape is implementable over symphonia.

## Alternatives considered

- **Status quo: separate implementations** — every new backend is written twice; rejected.
- **Thin native-only shared core** — forces resampling into the consumers, so even the
  GStreamer backend would change behavior (it uses `audioresample` today); no
  behavior-preserving extraction is possible; rejected.
- **symphonia crate for analysis only (ADR-0007 as written)** — keeps the duplication for
  playback; retained as the fallback if the spike shows parity gaps that cannot be
  compensated behind the shared API.

## Implementation status

- **Phase 1 (extraction) landed 2026-12-25** on branch `vibe/symphonia-spike`: `sb-decode` with
  the `Backend` trait, `Engine` (implements the `Decoder` port, keeps the `gst-decoder`/`1` and
  `gst-probe`/`1` identities) and the `GstBackend` (code moved from `sb-decode-gst`, which is
  retired); `sb-audio` decodes through `Engine::decode` with `specs = [NATIVE]` on a per-load
  thread (`sb-audio/src/decoder.rs`), cancelling and joining on replacement. `check_player`,
  `check_decoder` and the full workspace suite pass unchanged. The output caps are now built in
  `sb-audio` (F32LE interleaved, rate, channels) instead of taken from the decoder's appsink.
- **Phase 2 (symphonia backend) landed 2026-12-25** on branch `vibe/symphonia-backend`:
  `SymphoniaBackend` behind `Backend` with `enable_gapless: true` (MP3 reaches full parity
  through the flag alone), Vorbis native delivery capped at the granule-exact `n_frames`,
  multi-spec fan-out with rubato EOS hold-back/trim to exact
  `round(source_frames × rate / source_rate)` lengths, and an AIFF estimate fix (the backend
  reads COMM `numSampleFrames`; symphonia 0.5.5 over-reports from the SSND length by
  `8 / block_size` frames). Wiring: the analysis registry registers `Engine::symphonia()`
  first and `Engine::gst()` second (the engine falls back on failure — Opus covered);
  sb-audio decodes symphonia-primary with Gst fallback when the primary fails before its
  first block. Verification: the sb-decode symphonia suite (conformance, lossy tolerance,
  bit-exactness, resampled exactness, props, broken files, opus-unsupported) and the full
  sb-audio suite with symphonia primary (bit-for-bit player tests, lossy offsets, an Opus
  fallback test) — all green. Known limitations are documented in `crates/sb-decode/HANDOFF.md`
  (container-length trust for resampled EOS targets, rubato drift bound, decode-to-EOF ranges).
  Unrelated pre-existing flake: sb-index selection lock tests are timing-sensitive under full
  parallel workspace load (reproduces on master).
- **Probe + extension-list consolidation landed 2026-12-25** on the same branch:
  `SymphoniaProbe` (pure-Rust `Properties` provider, header-only, sharing the backend's format
  knowledge via `symphonia_common.rs`) registered first with `GstProbe` as fallback; the
  audio-extension list moved to `sb_core::AUDIO_EXTENSIONS` as the single definition for
  listing, `can_decode` and packaging, with **opus dropped** (opus files are no longer listed,
  probed or decoded through the normal paths; the Gst caps table and `Codec::Opus` remain for
  direct probes).

## Re-evaluation (2026-12-25, symphonia-first)

New measurements correct part of the spike evidence above: the spike ran with
`FormatOptions::default()`, whose `enable_gapless` defaults to **false**. With
`enable_gapless: true`:

- **The MP3 gap is closed by the flag.** Impulse offset 0, 44100/44100 frames, gapless-adjusted
  estimate 44100 — full parity with the Gst backend; no LAME-tag parsing needed in the backend.
- **Ogg Vorbis**: impulse offset 0; the estimate becomes granule-exact (44100 — the last Ogg
  page granule measures 44100), but whole-decode delivery still over-delivers (44224). The
  backend must cap native delivery at the gapless-aware `n_frames`. GStreamer delivers 44101
  (one over the granule); the documented tolerance is +0..+1 vs source, so the granule-exact
  44100 is within tolerance.
- **Bit-exactness verified**: decoded WAV16 / WAV-float / AIFF16 / FLAC16 samples match the
  sb-core fixture signals with zero mismatches (max abs diff 0), so the playback bit-for-bit
  tests can pass on a symphonia backend.
- `check_decoder` still passes with the flag on.

### Phase 2 plan (decided 2026-12-25)

1. `SymphoniaBackend` in `sb-decode` behind the existing `Backend` trait: the spike decode loop
   + `enable_gapless: true` + codec/error mapping + cancel; native delivery capped at the
   gapless-aware `n_frames` (fixes the Vorbis tail; no-op for exact formats).
2. Multi-spec fan-out: one native decode, per-spec mono mean (the Gst backend's exact formula)
   and rubato resampling with EOS hold-back/trim-pad, so resampled streams span exactly
   `round(source_frames × rate / source_rate)` frames.
3. Provider wiring: `Engine::symphonia()` (new provider id) registered **first**, the Gst engine
   second as fallback — the analysis engine already tries the next decoder on failure, which
   covers Opus; `sb-audio` gains the same primary/fallback chain (fallback only when the primary
   fails before its first block, so a half-opened output is never switched).
4. Verification gates: sb-decode conformance + lossy tolerance table + bit-exactness test +
   resampled-length test against the symphonia engine; sb-audio's full suite (bit-for-bit
   player tests) with symphonia primary; an Opus file test proving the Gst fallback.

Scope decisions: ogg support means **Ogg Vorbis**; Opus-in-Ogg rides the Gst fallback (no
vendored-libopus backend now). Playback **output** remains GStreamer (appsrc → sink); a
rust-native output (cpal & co.) is a separate decision, not part of this plan.

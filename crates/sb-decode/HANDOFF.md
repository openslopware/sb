# sb-decode handoff (T3c, ADR-0038)

The shared decode support crate behind playback and analysis (ADR-0038). One streaming API,
`decode(path, specs, range, sink, cancel) -> AudioProps`, with pluggable backends:

- `Engine` wraps a `Backend` plus the provider identity and implements the `sb_core` `Decoder`
  port for the analysis engine (`Engine::gst()` keeps the `gst-decoder`/`1` identity, so facet
  cache keys and provider lists are unchanged). `sb-audio` calls `Engine::decode` directly with
  `specs = [AudioSpec::NATIVE]` and no range, on its own decode thread (`sb-audio/src/decoder.rs`).
- `GstBackend` (was `sb-decode-gst`'s `GstDecoder`) turns a file into one PCM stream per
  requested `AudioSpec` from a single decode. `GstProbe: FileAnalyzer` produces the `Properties`
  facet through GStreamer's Discoverer without decoding. Both call `gst::init()` lazily, which is
  idempotent. The crate keeps no other global state.
- `SymphoniaProbe` (landed, ADR-0038 phase 2): the pure-Rust `Properties` provider — symphonia
  header probe with `enable_gapless`, sharing `map_codec` / `aiff_comm_frames` /
  `frames_estimate` / `sample_bit_depth` with the backend via `symphonia_common.rs`. Header-only
  and interruptible between steps (no uninterruptible Discoverer call). Registered first in the
  analysis registry with `GstProbe` as fallback (`["symphonia-probe", "gst-probe"]`); new
  provider id, so facet cache keys do not collide. Lossy `frames` estimates are gapless-adjusted
  rather than raw container duration.
- `SymphoniaBackend` (landed, ADR-0038 phase 2): pure Rust, symphonia 0.5 demux/decode +
  rubato 0.15 resampling, `enable_gapless: true`. Lossless decodes are bit-identical to the
  stored signal; MP3 reaches full gapless parity through the flag alone; Ogg Vorbis delivery is
  capped at the granule-exact `n_frames` (GStreamer delivers one frame over the granule; both
  inside the documented +0..=+1 tolerance). Resampled specs hold back one rubato output block
  and trim/zero-pad it at EOS to exactly `round(source_frames × rate / source_rate)`.
  Opus has no symphonia decoder: the decode fails `Unsupported` before the first block, which
  is the signal that engages the Gst fallback (analysis registry order; sb-audio's
  primary/fallback chain).

## Design

```
uridecodebin ─pad-added─▶ tee ─┬─ queue ! audioconvert ! audioresample ! appsink(F32LE, source rate)   branch 0
                               └─ queue ! audioconvert ! audioresample ! appsink(F32LE, rate R)        one per distinct rate
```

Data shapes, all in `src/gst_backend.rs`:

- `Branch { rate, consumers: Vec<(spec index, Channels)>, position, window, held, eos }`. Specs
  are grouped by rate, so specs that differ only in channels share a branch. Branch 0 always runs
  at the source rate, even when no spec asks for it, because its frame count is the returned
  `AudioProps.frames`.
- `Event { Samples, Eos, Failed }` on one bounded channel (64 buffers). The appsink callbacks, the
  bus sync handler (errors) and `no-more-pads` (no audio stream) all send into it. The calling
  thread drains it and is the only caller of the `BlockSink`, which is not `Send`.
- `Shared { source, chain }`. `pad-added` writes the decoded format (rate, channels, depth).
  `autoplug-continue` records the caps chain the codec is derived from.

Channel layout is applied in Rust. `Mono` is the arithmetic mean of all channels, exactly as
`sb-core` defines it, rather than `audioconvert`'s mix matrix.

`src/codec.rs` holds the single caps → `Codec` table, shared by the decoder (autoplug caps chain)
and the probe (Discoverer topology, walked via `previous()`). The innermost mapped caps wins.

| GStreamer caps | `Codec` |
| --- | --- |
| `audio/x-wav` | `Wav` |
| `audio/x-aiff` | `Aiff` |
| `audio/x-flac` | `Flac` |
| `audio/x-alac` | `Alac` |
| `audio/x-vorbis` | `Vorbis` |
| `audio/x-opus` | `Opus` |
| `audio/mpeg, mpegversion=1, layer=3` (or no layer) | `Mp3` |
| `audio/mpeg, mpegversion=1, layer=1/2` | `Other("mp1")` / `Other("mp2")` |
| `audio/mpeg, mpegversion=2/4` | `Aac` |
| anything else | `Other(<innermost non-raw caps name without the audio/x- prefix>)` |

`bit_depth` is `Some` only for lossless codecs (Wav, Aiff, Flac, Alac), taken from the decoded
format's depth. Lossy codecs report `None`.

## Guarantees

- Passes `sb_core::conformance::check_decoder`. That covers WAV 16, WAV float, AIFF 16 and FLAC 16:
  exact impulse frame, whole and range decodes, mono and native in one decode, `begin` before
  blocks, and cancel.
- Native-rate streams are bit-exact to the stored 16-bit signal (test
  `every_spec_gets_rate_times_seconds_frames_from_one_decode`).
- Resampled streams span exactly `round(source_frames × rate / source_rate)` frames.
  `audioresample` can end a frame short (measured: 95,999 of 96,000 for 2 s 44.1 kHz → 48 kHz).
  Resampled branches therefore hold back their latest block and trim it, or zero-pad it, at EOS.
- Range: delivery starts at exactly `range.start` and stops at `range.end` (clamped to the file).
  For resampled specs the range is scaled to the branch rate, rounded to nearest.
- `begin` props carry the duration-query estimate in `frames`. The returned props carry the exact
  counted frames.
- Cancel is checked every 10 ms and before each block. Teardown drops the channel receiver before
  setting the pipeline to Null, so a streaming thread blocked on a full channel cannot deadlock
  the state change. Measured latency is under 100 ms from another thread (asserted).
- Errors map to `DecodeError::Unsupported` for `TypeNotFound`, `CodecNotFound`, `WrongType` and
  "no audio stream", and to `DecodeError::Failed` otherwise. Garbage, truncated, non-audio and
  missing files return errors without panicking.
- `GstProbe`: cost `Cheap`, produces `[Properties]`, Discoverer timeout 2 s.

## Lossy offsets (GStreamer 1.28.10, `measure_lossy_offsets`)

44.1 kHz stereo, impulse at frame 22,051, 44,100 source frames, decoded as `AudioSpec::MONO`.

| Format | Encoder | Impulse found | Offset | Decoded frames | Asserted tolerance |
| --- | --- | --- | --- | --- | --- |
| MP3 | `lame -b 192` (gapless tag) | 22,051 | 0 | 44,100 | offset 0, length +0 |
| Ogg Vorbis | `ffmpeg -c:a libvorbis` | 22,051 | 0 | 44,101 | offset 0, length +0..+1 |

GStreamer removes priming exactly for both formats. T0 saw Vorbis drop 128 frames through ffmpeg,
so the two backends disagree on Vorbis. ADR-0008 says such a pair must not be used together. With
GStreamer decoding both sides in the MVP (sb-audio uses playbin3), this does not bite yet.
Clipping each appsink buffer to its segment was tried and removed, because it changed neither
number. `GstAudioDecoder` already clips its output.

## Tests

- `tests/decoder.rs`. The conformance kit; lossy tolerance; per-spec frame counts for native,
  mono, 22.05 kHz mono and 48 kHz native from one decode; mono is the channel mean; props on
  `begin` and on return; cancel from another thread; broken files; `can_decode` extensions.
- `tests/probe.rs`. Mono 16-bit, stereo 24-bit and 48 kHz WAV properties; AIFF, FLAC, MP3 and
  Vorbis codecs and bit depths; Opus and AAC/M4A when ffmpeg can encode them; broken and missing
  files; a pre-cancelled token; the provider info.
- `src/codec.rs` unit tests. The caps table, including MP3-in-WAV, MP2 and WavPack → `Other`.

## Extension list

`sb_core::AUDIO_EXTENSIONS` is the single definition (listing, `can_decode`, packaging).
Opus was dropped from it on 2026-12-25: opus files are no longer listed as audio, probed or
decoded through the normal paths. The Gst caps table and `Codec::Opus` remain for direct probes
of opus files, and the fallback chain still covers non-opus symphonia gaps.

## Known gaps (symphonia backend)

- AIFF `n_frames`: symphonia 0.5.5 derives it from the raw SSND chunk length, which includes
  the 8 offset/blockSize bytes, over-reporting by `8 / block_size` frames. The backend reads
  the COMM chunk's `numSampleFrames` directly for the estimate (what GStreamer's aiffparse
  reports); decoded audio was always exact.
- Resampled delivery trusts the container length for its EOS target; a container that
  under-reports its length (e.g. CBR MP3 without a Xing tag) can truncate a resampled stream
  early. Lossless containers are exact and conformance-checked.
- Rubato's EOS trim bounds cumulative rounding drift to under one output block at the 1024-frame
  chunk size; larger drift would leave a resampled stream slightly long (documented, untested).
- Range decodes run from frame 0 to EOF (same documented gap as the Gst backend).
- Opus: no decoder (fallback engages); AIFF-C, WavPack, Musepack: not enabled.

## Known gaps (Gst backend)

- Range decodes always run from frame 0 to EOF and drop frames outside the range (ADR-0008 point 6
  allows this). A long file with a short range pays for the whole decode. A sample-exact seek is a
  later optimisation.
- Only the first audio stream is decoded. Extra audio streams are left unlinked.
- The probe's `frames` comes from the container duration. It is exact for PCM and FLAC (asserted)
  and an estimate for lossy formats.
- The probe cannot be interrupted mid-call. `cancel` is checked before and after, and the
  Discoverer timeout (2 s) bounds it.
- The spec §11 performance targets (properties within 30 ms, peaks for a 10 s WAV within 150 ms)
  were not measured here. They are T8's manual check.
- Frame counting assumes the decoder emits contiguous output (no timestamp gaps). That holds for
  every tested format.

## Deviations

- The task names a `capsfilter` per branch. The caps are set on the `appsink` instead (same
  negotiation, one element fewer).
- Mono is downmixed in Rust rather than by `audioconvert`, so `Mono` is the exact channel mean
  for any channel count, and mono and native specs at one rate share a branch.
- Branch 0 at the source rate always exists, even when every spec is resampled.

## Contract requests

None.

## New dependencies

None. Uses the pre-declared `gstreamer`, `gstreamer-app`, `gstreamer-audio`,
`gstreamer-pbutils` and `log` (declared, currently unused), plus `hound` and `tempfile` as
dev-dependencies.

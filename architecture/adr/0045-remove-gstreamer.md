# ADR-0045: Remove GStreamer entirely

- Status: accepted
- Date: 2026-12-27
- View: adr_0045 (`architecture/images/adr/adr_0045.png`)
- Supersedes (partially): ADR-0003 (MVP implementation note), ADR-0007 (GStreamer provider
  roles and crate table rows), ADR-0038 (the GStreamer backend/probe), ADR-0039 (the
  GStreamer output engine and the gst cargo features). The non-GStreamer decisions of those
  ADRs stand; each carries a tombstone note naming what is retracted.

## Context

ADR-0039 set the direction: a rust-native output engine with GStreamer as fallback, and
"eventually a build with no GStreamer references at all". That build existed as a cargo
feature combination (`appimage-nogst`), but GStreamer remained the default: the decode
fallback in `sb-decode` (covering symphonia gaps such as Opus), the Discoverer probe
fallback, and the `GstOutput` fallback engine in `sb-audio`.

In practice the fallbacks had become dead weight:

- The pure-Rust stack is primary everywhere and covers every extension in
  `sb_core::AUDIO_EXTENSIONS` (wav, aiff, flac, mp3, ogg/vorbis, m4a/aac — m4a decodes
  through symphonia's isomp4+aac, verified against ffmpeg-encoded files). Opus was already
  dropped from `AUDIO_EXTENSIONS` because symphonia has no decoder for it.
- Two decode paths double the conformance surface: every behavior had to hold on both the
  symphonia and the Gst backend (frame-offset tolerances, probe mappings, fallback wiring).
- Packaging carried the whole GStreamer runtime: `make-appimage.sh` bundled a plugin
  subset plus `gst-plugin-scanner`, `AppRun` rewrote `GST_*` paths, and the Docker build
  installed the GStreamer dev packages. The `WITH_LIBAV` knob existed only to give the Gst
  path m4a decoding that symphonia already provides natively.

The decision has been made to remove GStreamer support entirely rather than keep it as an
optional fallback.

## Decision

1. **GStreamer leaves the workspace completely.** No `gstreamer*` crates in the root
   `Cargo.toml`, no GStreamer code, no cargo features gating it. `sb-decode` loses its
   `gst` feature, `GstBackend`, `GstProbe` and the caps codec table; `sb-audio` loses its
   `gst-output` feature, `GstOutput` (pipeline.rs), the appsink test capture and the
   gst-clock position source; the binary loses its `gst-output` feature, `gst::init()` and
   the `GstProbe` wiring.
2. **The abstraction seams stay, so other backends can plug in.** `sb-decode` keeps the
   `Backend` trait with the symphonia backend as the built-in implementation;
   `sb-audio` keeps the `OutputEngine` seam (PipeWire device engine, fake headless engine)
   and the worker's primary/fallback decode chain; the analysis registry keeps its ordered
   provider chains. A future pure-Rust Opus decoder or a second output engine implements
   the same traits — no contract changes.
3. **`GstPlayer` is renamed `AudioPlayer`.** The adapter implements the `Player` port and
   never was GStreamer-specific in contract; the name was. `SB_AUDIO_OUTPUT` keeps working
   with the values `pipewire`, `fake`, `auto` (PipeWire when compiled in, else the fake
   engine); `SB_AUDIO_SINK` (gst-launch sink descriptions) is gone. An explicit engine
   choice no longer falls back to another engine.
4. **Format coverage is symphonia's, and the Opus loss is accepted.** Every extension in
   `AUDIO_EXTENSIONS` decodes; `.opus` files fail with a clear `Unsupported`/`PlayerError`
   instead of being decoded by a fallback. Should Opus support become required, it is a new
   backend behind the `Backend` trait (decision 2), not a reason to keep GStreamer.
5. **Packaging simplifies to the gst-free build, which is now the only build.**
   `make-appimage.sh` bundles just the binary and its shared-library closure (libpipewire);
   `AppRun` sets only `LD_LIBRARY_PATH`; the `appimage-nogst` make target, the `GST_FREE`
   and `WITH_LIBAV` knobs and the GStreamer packages in the Dockerfile are retired. The
   AppImage smoke test runs on the fake engine (the `appimage` target builds with
   `--features fake-output`) and additionally generates an m4a file.
6. **The retired ADRs are tombstoned, not rewritten** (repo ADR lifecycle): ADR-0003,
   ADR-0007, ADR-0038 and ADR-0039 each carry a note naming the retracted sections and what
   still stands, mirrored as `#deprecated` in the LikeC4 model.

## Consequences

- Building and running need no GStreamer packages; the AppImage shrinks to the binary plus
  the libpipewire closure, and the LGPL question reduces to libpipewire (shipped as a
  separate shared file).
- One decode path to conformance-test: `check_decoder`/`check_player` guard the symphonia
  backend and the PipeWire/fake engines only. Documented behavioral differences from the
  retired Gst path (e.g. the Ogg Vorbis +1-frame delivery tolerance) are no longer
  maintained on both sides.
- Facet cache keys are unaffected: the provider identities `symphonia-decoder` and
  `symphonia-probe` are unchanged, so cached facets stay valid; rows cached under the
  retired `gst-decoder`/`gst-probe` identities simply never match again.
- The player suite and the player conformance kit run on the fake engine's capture (they
  already defaulted to it); the gst-only tests (device sink, opus fallback playback) are
  deleted, and the opus decode test now asserts the accepted `Unsupported` failure.
- `SB_AUDIO_OUTPUT=gst` and `SB_AUDIO_SINK` stop working; anyone scripting against them
  must move to `pipewire`/`fake`/`auto`.

## Alternatives considered

- **Keep GStreamer as an optional, non-default fallback** — rejected by the decision to
  remove support entirely: two decode paths double the conformance and packaging surface
  for a fallback that already almost never engages.
- **Add a pure-Rust Opus decoder in the same change** — out of scope; the `Backend` seam
  (decision 2) makes it a self-contained follow-up, and Opus is already outside
  `AUDIO_EXTENSIONS`.
- **Keep the `GstPlayer` name to minimize the diff** — rejected: the name would be a
  permanent lie about what the adapter is, and the rename is mechanical.

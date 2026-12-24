# AppImage packaging

`make-appimage.sh` packs the release binary plus the GStreamer runtime it needs into
a single AppImage under `target/appimage/`, so the app runs on a machine with no
GStreamer installed.

```sh
make appimage    # builds the release binary, packs the AppImage, smoke-tests it
```

Or step by step:

```sh
cargo build --release -p samplebrowser
packaging/appimage/make-appimage.sh
packaging/appimage/verify-appimage.sh   # newest AppImage in target/appimage/
```

Needs `patchelf`, `curl` and FUSE. `appimagetool` is downloaded on first use into
`${XDG_CACHE_HOME:-~/.cache}/samplebrowser/appimage/`.

## What goes in

- `usr/bin/samplebrowser` — the release binary, debug info stripped, rpath `$ORIGIN/../lib`.
- `usr/lib/` — the shared-library closure of the binary and the plugins, minus the
  glibc family (`libc`, `libm`, `ld-linux`, …), which stays on the host.
- `usr/lib/gstreamer-1.0/` — the plugin subset plus `gst-plugin-scanner`.
- `AppRun` — sets `GST_PLUGIN_SYSTEM_PATH_1_0`, `GST_PLUGIN_SCANNER`, `GST_REGISTRY`
  (in the user's cache, never in the read-only bundle) and `LD_LIBRARY_PATH`.

The plugin list in `make-appimage.sh` covers the elements `sb-audio` and
`sb-decode-gst` create and one decoder per extension in `sb-library`'s
`AUDIO_EXTENSIONS`: wav, aiff, flac, mp3, ogg/vorbis, opus.

## m4a is not bundled by default

`m4a` needs the mp4 demuxer plus an AAC decoder. On Arch that means `libgstlibav`,
whose dependency closure adds ~200 MB (x265, aom, icu, rsvg, …) to the AppDir. Build
with `WITH_LIBAV=1 make appimage` to include it; without it, m4a files show up in the
browser but fail to decode, and the host's GStreamer plugins are *not* consulted
because `AppRun` replaces the plugin path.

`SB_AUDIO_SINK` descriptions are likewise limited to the bundled elements.

## Notes

- `samplebrowser.png` is a placeholder icon; replace it before publishing.
- The bundle targets the glibc of the build machine's vintage. Building on the oldest
  distro you want to support keeps the requirement low.
- Bundled GStreamer is LGPL; shipping the shared libraries as separate files keeps
  that simple. Statically linking them instead would add LGPL relinking obligations.

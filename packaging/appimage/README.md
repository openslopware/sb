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

## Which glibc the artifact requires

An AppImage needs glibc only up to the version of the machine it is **built** on,
and we deliberately do not bundle `libc`/`libm`. So the build machine chooses your
user base:

- `make appimage` on Arch builds against glibc 2.44 — fine for your own machines,
  useless for anyone on an older distro (a user on glibc < 2.44 sees
  ``version `GLIBC_2.44' not found``).
- `make appimage-docker` builds the whole stack — Rust, GStreamer, plugins — inside
  an Ubuntu container (see `Dockerfile`), which covers that Ubuntu and everything
  newer. The baseline is a parameter, and the artifact filename carries it so
  builds never collide:

  ```sh
  make appimage-docker                 # Ubuntu 22.04, glibc 2.35 — widest compatibility
  make appimage-docker UBUNTU=24.04    # glibc 2.39
  make appimage-docker UBUNTU=26.04    # glibc 2.43
  WITH_LIBAV=1 make appimage-docker UBUNTU=26.04
  ```

  Each baseline gets its own image tag (`samplebrowser-appimage:ubuntu<version>`),
  so their build caches are independent. The image build runs the same pack +
  smoke-test steps and copies the artifact back into `target/appimage/`, named
  `samplebrowser-<version>-<commit>-ubuntu<baseline>-<arch>.AppImage`.

`make-appimage.sh` finds the GStreamer plugin directory and `gst-plugin-scanner`
itself (Arch, Debian/Ubuntu multiarch and Fedora layouts), so both targets share
one script; `GST_PLUGIN_DIR` and `GST_PLUGIN_SCANNER` override the discovery.

## Testing on another distro

`container-verify.sh` runs the same smoke test inside a foreign distro container,
which is how a glibc floor is checked before publishing:

```sh
docker run --rm -v "$PWD":/repo:ro -v "$PWD"/target/appimage/samplebrowser-*.AppImage:/app/sb.AppImage:ro \
  debian:12 bash /repo/packaging/appimage/container-verify.sh
```

It installs only X/GL and ffmpeg — no GStreamer — so a pass proves the bundle is
self-contained on that distro. The Ubuntu 22.04 build was verified this way on
Debian 12 (glibc 2.36, pass) and Ubuntu 20.04 (glibc 2.31, fails at `GLIBC_2.35`
as expected).

## CI

Two workflows in `.github/workflows/` build AppImages on GitHub Actions, both via
`make appimage-docker`, so CI and local builds are the same code path and every
build is smoke-tested inside the image build:

- `nightly-appimage.yml` — daily at 03:23 UTC plus manual dispatch. Builds all
  three baselines in parallel and attaches the AppImages to the workflow run as
  artifacts (14 days retention; download from the Actions tab). Scheduled runs
  use the default branch.
- `release-appimage.yml` — on pushing a tag matching `v*`, or manually with an
  existing tag name. Builds all baselines, then creates the GitHub release if it
  does not exist (with generated notes) and uploads the AppImages as release
  assets, so users can download them from the release page:

  ```sh
  git tag v0.2.0 && git push origin v0.2.0
  ```

  Re-running the workflow on the same tag overwrites the assets (`--clobber`).
  The release job needs `contents: write`, which the workflow grants only to that
  job. To publish nightlies to users as well, point the nightly workflow at a
  rolling pre-release (e.g. tag `nightly`) the same way — that publishes
  unreviewed code automatically, so it is deliberately not enabled.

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
- Bundled GStreamer is LGPL; shipping the shared libraries as separate files keeps
  that simple. Statically linking them instead would add LGPL relinking obligations.

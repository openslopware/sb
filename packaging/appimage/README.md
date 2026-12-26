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
  make appimage-docker                 # Ubuntu 24.04, glibc 2.39 (default; 22.04 can
                                       # no longer build — libspa 0.10 needs newer
                                       # SPA headers than its PipeWire 0.3.48 ships)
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

## Gst-free bundles

`make appimage-nogst` builds with `--no-default-features --features pipewire-output,fake-output`
and packs with `GST_FREE=1`: no GStreamer plugins or libraries are bundled, `AppRun`
skips the `GST_*` environment, and the smoke test runs the app on the headless fake
output engine (compiled into this package build) instead of a fakesink. The bundle still carries libpipewire (the
library closure bundles it) and needs a running PipeWire session on the target
machine. Artifacts get a `-nogst` suffix so they never collide with GStreamer
bundles of the same commit. `make appimage-docker` currently builds the
with-GStreamer variant only.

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
as expected); with the 24.04 default the floor is glibc 2.39.

## CI

Two workflows in `.github/workflows/` build AppImages on GitHub Actions, both via
`make appimage-docker`, so CI and local builds are the same code path and every
build is smoke-tested inside the image build:

- `nightly-appimage.yml` — daily at 03:23 UTC plus manual dispatch. Builds all
  three baselines in parallel and attaches the AppImages to the workflow run as
  artifacts (14 days retention; download from the Actions tab). Scheduled runs
  use the default branch.
- `release-appimage.yml` — cuts a release and attaches the AppImages as release
  assets. Two ways to run it:
  - **Automated:** Actions → release-appimage → Run workflow with
    `version: 0.2.2`. The prepare job runs `packaging/release/bump-version.sh`
    (one line in the root `Cargo.toml` — every crate inherits
    `version.workspace = true` — plus a `Cargo.lock` refresh via
    `cargo metadata`), commits and pushes the bump to the dispatched branch, then
    the matrix builds from that commit and the release job creates the tag
    `v0.2.2` and the release. Tag and artifact filenames agree because the tagged
    commit carries the bumped version. The push needs the branch to accept pushes
    from the workflow token; if `master` is branch-protected, use the manual path.
  - **Manual:** `packaging/release/bump-version.sh 0.2.2`, commit, then
    `git tag v0.2.2 && git push origin v0.2.2` — the tag push triggers the same
    workflow. If the tag and `Cargo.toml` disagree, the prepare job bumps the
    version itself, pushes the bump commit to the default branch and moves the
    tag onto it, so tag, manifest and artifact filenames agree; if they already
    agree the tag is built untouched. Dispatching with `tag: v0.2.2` rebuilds an
    existing tag without moving it, warning on mismatch. Moving a tag needs the
    repo to allow force-pushing tags, and the bump push needs the default branch
    to accept pushes from the workflow token — if either is protected, use the
    automated path or bump locally before tagging.

  The bump and the build live in one workflow because a tag pushed with
  `GITHUB_TOKEN` does not trigger other workflows. `gh` is always called with
  `--repo` because the release job has no git checkout, and a newly created tag is
  pinned with `--target` to the exact commit that was built. Re-running overwrites
  assets (`--clobber`); only the prepare (bump path) and release jobs get
  `contents: write`. To publish nightlies to users as well, point the nightly workflow at a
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
`sb-decode` create and one decoder per extension in `sb-library`'s
`sb_core::AUDIO_EXTENSIONS`: wav, aiff, flac, mp3, ogg/vorbis (opus dropped 2026-12-25).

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

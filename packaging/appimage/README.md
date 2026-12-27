# AppImage packaging

`make-appimage.sh` packs the release binary plus its shared-library closure
(libpipewire and friends) into a single AppImage under `target/appimage/`, so the
app runs on a machine with none of those installed. Decoding is pure Rust
(symphonia, ADR-0045) — no GStreamer plugins or runtime are bundled or needed.

```sh
make appimage    # builds the release binary, packs the AppImage, smoke-tests it
```

Or step by step:

```sh
cargo build --release -p samplebrowser --features fake-output
packaging/appimage/make-appimage.sh
packaging/appimage/verify-appimage.sh   # newest AppImage in target/appimage/
```

The `fake-output` feature is only for the smoke test: `verify-appimage.sh` runs
the app headless with `SB_AUDIO_OUTPUT=fake`. The engine is inert unless that
variable is set.

Needs `patchelf`, `curl` and FUSE. `appimagetool` is downloaded on first use into
`${XDG_CACHE_HOME:-~/.cache}/samplebrowser/appimage/`.

## Which glibc the artifact requires

An AppImage needs glibc only up to the version of the machine it is **built** on,
and we deliberately do not bundle `libc`/`libm`. So the build machine chooses your
user base:

- `make appimage` on Arch builds against glibc 2.44 — fine for your own machines,
  useless for anyone on an older distro (a user on glibc < 2.44 sees
  ``version `GLIBC_2.44' not found``).
- `make appimage-docker` builds the whole stack — Rust, PipeWire headers — inside
  an Ubuntu container (see `Dockerfile`), which covers that Ubuntu and everything
  newer. The baseline is a parameter, and the artifact filename carries it so
  builds never collide:

  ```sh
  make appimage-docker                 # Ubuntu 24.04, glibc 2.39 (default; 22.04 can
                                       # no longer build — libspa 0.10 needs newer
                                       # SPA headers than its PipeWire 0.3.48 ships)
  make appimage-docker UBUNTU=26.04    # glibc 2.43
  ```

  Each baseline gets its own image tag (`samplebrowser-appimage:ubuntu<version>`),
  so their build caches are independent. The image build runs the same pack +
  smoke-test steps and copies the artifact back into `target/appimage/`, named
  `samplebrowser-<version>-<commit>-ubuntu<baseline>-<arch>.AppImage`.

## Testing on another distro

`container-verify.sh` runs the same smoke test inside a foreign distro container,
which is how a glibc floor is checked before publishing:

```sh
docker run --rm -v "$PWD":/repo:ro -v "$PWD"/target/appimage/samplebrowser-*.AppImage:/app/sb.AppImage:ro \
  debian:12 bash /repo/packaging/appimage/container-verify.sh
```

It installs only X/GL and ffmpeg — no audio libraries — so a pass proves the
bundle is self-contained on that distro. With no PipeWire client config present,
the live-input adapter logs its designed daemon-less notice (ADR-0044); the smoke
test tolerates that warning. The Ubuntu 22.04 build was verified this
way on Debian 12 (glibc 2.36, pass) and Ubuntu 20.04 (glibc 2.31, fails at
`GLIBC_2.35` as expected); with the 24.04 default the floor is glibc 2.39.

## CI

A workflow in `.github/workflows/` builds AppImages on GitHub Actions via
`make appimage-docker`, so CI and local builds are the same code path and every
build is smoke-tested inside the image build:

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
  `contents: write`.

## What goes in

- `usr/bin/samplebrowser` — the release binary, debug info stripped, rpath `$ORIGIN/../lib`.
- `usr/lib/` — the shared-library closure of the binary, minus the glibc family
  (`libc`, `libm`, `ld-linux`, …), which stays on the host. This carries
  libpipewire; the target machine still needs a running PipeWire session for
  audio output.
- `AppRun` — sets `LD_LIBRARY_PATH` to the bundled `usr/lib` and execs the binary.

## Format coverage

Decoding is symphonia (pure Rust), covering every extension in
`sb_core::AUDIO_EXTENSIONS`: wav, aiff, flac, mp3, ogg/vorbis and m4a/aac. Opus
has no symphonia decoder and was dropped from `AUDIO_EXTENSIONS` (ADR-0045);
opus files do not appear in the browser.

## Notes

- `samplebrowser.png` is a placeholder icon; replace it before publishing.
- libpipewire is LGPL; shipping the shared library as a separate file keeps
  that simple. Statically linking it instead would add LGPL relinking obligations.

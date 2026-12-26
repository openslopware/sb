# samplebrowser

Keyboard-first browser for folders of audio samples. Hear each file as the cursor lands on it, collect keepers on shelves, export a shelf as a folder.

![Screenshot](docs/screenshot.png)

## Run

Needs Rust (pinned in `rust-toolchain.toml`) and an audio output backend: GStreamer
for the default build, PipeWire for the rust-native build (see
[Development](#development) for both, and for building without GStreamer). On Arch,
for the default GStreamer build:

```sh
sudo pacman -S --needed gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad-libs gst-libav
cargo run --release -p samplebrowser -- ~/samples
```

Always use `--release`. Analysis is several times slower in debug. The output engine
is selected with `SB_AUDIO_OUTPUT` (`auto` by default: PipeWire when compiled in,
GStreamer as fallback) — see [Development](#development).

### AppImage

The AppImage bundles GStreamer and its plugins, so it needs neither Rust nor a
GStreamer install:

```sh
chmod +x samplebrowser-*.AppImage
./samplebrowser-*.AppImage ~/samples
```

The root folder is the first argument, exactly as with the cargo-run binary; with
no argument it opens the last folder, else `$HOME`. `--export-root`, `--config`
and `--reindex` work the same way.

Build one yourself with `make appimage` (output in `target/appimage/`, see
[`packaging/appimage/README.md`](packaging/appimage/README.md)); use
`make appimage-docker` for a portable build, which compiles everything on an
Ubuntu baseline you choose — `UBUNTU=24.04` (default, glibc 2.39, runs on Ubuntu
24.04/26.04, Debian 13 and similar) or `UBUNTU=26.04` (glibc 2.43). 22.04 can no
longer build: the PipeWire backend's libspa needs newer SPA headers than its
PipeWire 0.3.48 ships. A plain `make appimage` on Arch needs glibc 2.44.
In all bundles `m4a` files are listed but not decoded (libav is left out to keep
the download near 25 MB; set `WITH_LIBAV=1` to include it), and `SB_AUDIO_SINK`
descriptions can only name the bundled elements.

## Development

### Prerequisites

- Rust, pinned in `rust-toolchain.toml`.
- An audio backend, depending on the build: GStreamer development files for
  `gst-output` builds (Arch: `gstreamer gst-plugins-base gst-plugins-good
  gst-plugins-bad-libs gst-libav`; Debian/Ubuntu: `libgstreamer1.0-dev`
  `libgstreamer-plugins-base1.0-dev` plus the plugin packages), or PipeWire for
  `pipewire-output` builds (Arch: `pipewire`; Debian/Ubuntu: `libpipewire-0.3-dev`).
  The PipeWire engine needs a running PipeWire session at runtime.
- Test and packaging tools: `ffmpeg`, `lame`, `flac` (test fixtures are encoded with
  them), and for AppImage packaging `patchelf`, `curl`, `file`, FUSE and `xvfb-run`.

### Build

Default build — both output engines compiled in, GStreamer decode backend and probe
included:

```sh
cargo build --release -p samplebrowser
./target/release/samplebrowser ~/samples
```

Build with **no GStreamer references** (PipeWire output only, symphonia decode and
probe):

```sh
cargo build --release -p samplebrowser --no-default-features --features pipewire-output
./target/release/samplebrowser ~/samples    # needs a running PipeWire session
```

Prove a build has no GStreamer in it (both commands print nothing):

```sh
cargo tree -p samplebrowser --no-default-features --features pipewire-output | grep -i gstreamer
ldd target/release/samplebrowser | grep -i gst
```

### Choosing the output engine at runtime

`SB_AUDIO_OUTPUT` selects the output engine: `auto` (the default — PipeWire when
compiled in, GStreamer as fallback when the session daemon is unreachable), `gst`,
`pipewire`, or `fake` (the headless in-memory engine the tests use). `SB_AUDIO_SINK`
sets the GStreamer sink description (`autoaudiosink` by default, e.g.
`fakesink sync=true` for headless runs); `SB_PIPEWIRE_QUANTUM` overrides the PipeWire
quantum (default 256 frames), and `SB_PIPEWIRE_BUFFERS` overrides the offered PipeWire
buffer size in frames (default 512; `0` disables the offer and leaves buffering to the
daemon default). Decode always prefers the pure-Rust symphonia backend
with the GStreamer backend as fallback when compiled in.

### Tests

```sh
make check     # fmt + clippy + the full workspace suite
```

The suite runs on the headless fake output engine by default — no audio daemon and no
GStreamer needed. To run it on the GStreamer capture instead:
`SB_AUDIO_OUTPUT=gst cargo test -p sb-audio --all-features`. Tests that need the real
PipeWire daemon are skipped unless opted in:

```sh
SB_PIPEWIRE_TEST=1 cargo test -p sb-audio --all-features --test pipewire_live
```

Gst-free test run (fake engine, no GStreamer compiled in):

```sh
cargo test -p sb-audio --no-default-features --features pipewire-output,fake-output,test-capture
```

Known flake: the `sb-index` `selection::*` lock-contention tests fail intermittently
under full parallel workspace load (reproduces on any checkout); run them alone to
confirm.

### Packaging

With GStreamer — bundles the GStreamer runtime and the plugin subset for
`sb_core::AUDIO_EXTENSIONS`, so the target machine needs no GStreamer install:

```sh
make appimage          # local build; needs patchelf, curl, FUSE
make appimage-docker   # portable glibc baseline in Docker: UBUNTU=24.04 (default), 26.04
```

Without GStreamer — PipeWire output only, no plugins bundled (the target machine
needs a running PipeWire session; libpipewire itself is bundled). The package build
also compiles in the headless `fake` engine so the bundle can smoke-test itself
without an audio daemon (`SB_AUDIO_OUTPUT=fake`):

```sh
make appimage-nogst
```

Both write to `target/appimage/` and smoke-test the result
(`packaging/appimage/verify-appimage.sh`: a headless run under Xvfb that checks every
generated sample file got analysed — through a fakesink for GStreamer bundles, through
the fake engine for gst-free ones). `WITH_LIBAV=1` adds m4a/aac support to GStreamer
bundles at ~200 MB of extra codec dependencies. `make appimage-docker` currently
builds the with-GStreamer variant only. See
[packaging/appimage/README.md](packaging/appimage/README.md) for glibc baselines and
cross-distro verification.

## Your library

- Pass the folder as the argument: `samplebrowser ~/samples`.
- Start with no argument and it opens the last folder, else `$HOME`.

## Keys

Press `?` in the app for the full list.

| Key | Action |
|---|---|
| `j` / `k` | Move down / up (plays the file if play on select is on) |
| `l` / `h` | Open folder or play file / close folder |
| `Space` | Play / pause (in loop mode, resuming starts at the loop's beginning) |
| `Left` / `Right` | Seek (`Shift` for bigger steps) |
| `r` | Restart the file |
| `/`, `n`, `N` | Search visible rows, next / previous match |
| `s` / `S` | Add to a shelf / add to the last-used shelf |
| `Tab` | Switch between file tree and shelves |
| `E` | Export the shelf under the cursor |
| `a` / `A` / `L` | Toggle play on select / play next / loop |
| `+` `-` `0` | Zoom waveform in / out / whole |
| `Shift` + drag or right-drag on waveform | Loop around the pointer; drag to move it, release to play on, `Enter` to keep it as the loop |
| hold `h` | Loop from the playhead; `Left` / `Right` move the loop (`Shift` for finer steps), `Enter` keeps looping it until `L` |
| `v` | Toggle spectrogram |
| `b` | Hold loop width: ms, 1/4, 1/2, 1 beat, 1, 2, 4 bars |
| `Ctrl` + `Up` / `Down` | Wider / narrower hold loop, also while it plays |
| `t` | Tempo dialog: match the track's rate to an external beat — tap it, or press `l` for the live input (detect and display; `l` again toggles auto-apply, `t` returns to tapping; the modes are also clickable). `Enter` applies the matching rate, `Esc` cancels (in auto-apply: `Enter` keeps the tracked rate, `Esc` reverts it) |
| drag on waveform | Scrub like vinyl; let go to spin back up |
| `q` | Quit |

## Config

`~/.config/samplebrowser/config.toml`. Every key is in [`docs/config.example.toml`](docs/config.example.toml). Full behaviour: [`docs/mvp-spec.md`](docs/mvp-spec.md).

Open folders, cursors and focus are restored per root folder, and the pane sizes and waveform zoom globally, from `~/.local/state/samplebrowser/state.toml`, which only the app writes. UI state is saved as it changes, so a crash loses at most a second of it.

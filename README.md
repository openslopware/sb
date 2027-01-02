# samplebrowser

Keyboard-first browser for folders of audio samples. Hear each file as the cursor lands on it, collect keepers on shelves, export a shelf as a folder.

![Screenshot](docs/screenshot.png)

## Run

Needs Rust (pinned in `rust-toolchain.toml`) and PipeWire (the audio output backend;
decoding is pure Rust). On Arch:

```sh
sudo pacman -S --needed pipewire
cargo run --release -p samplebrowser -- ~/samples
```

Always use `--release`. Analysis is several times slower in debug. The output engine
is selected with `SB_AUDIO_OUTPUT` (`auto` by default: PipeWire when compiled in) —
see [Development](#development). A running PipeWire session is required at runtime.

### AppImage

The AppImage bundles the binary and its library closure (libpipewire), so it needs
neither Rust nor PipeWire development files — only a running PipeWire session:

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
All formats in `sb_core::AUDIO_EXTENSIONS` decode in every bundle (pure-Rust
symphonia); opus is not supported (no symphonia decoder, ADR-0045).

## Development

### Prerequisites

- Rust, pinned in `rust-toolchain.toml`.
- PipeWire for the `pipewire-output` build (Arch: `pipewire`; Debian/Ubuntu:
  `libpipewire-0.3-dev` `libspa-0.2-dev`). The PipeWire engine needs a running
  PipeWire session at runtime. No GStreamer packages are needed (ADR-0045).
- Test and packaging tools: `ffmpeg`, `lame`, `flac` (test fixtures are encoded with
  them), and for AppImage packaging `patchelf`, `curl`, `file`, FUSE and `xvfb-run`.

### Build

Default build — PipeWire output engine, pure-Rust symphonia decode and probe (the
only backends since ADR-0045 removed GStreamer entirely):

```sh
cargo build --release -p samplebrowser
./target/release/samplebrowser ~/samples    # needs a running PipeWire session
```

### Choosing the output engine at runtime

`SB_AUDIO_OUTPUT` selects the output engine: `auto` (the default — PipeWire when
compiled in, else the fake engine), `pipewire`, or `fake` (the headless in-memory
engine the tests use). `SB_PIPEWIRE_QUANTUM` overrides the PipeWire quantum (default
256 frames), and `SB_PIPEWIRE_BUFFERS` overrides the offered PipeWire buffer size in
frames (default 512; `0` disables the offer and leaves buffering to the daemon
default). Decode is the pure-Rust symphonia backend; further backends plug into the
same `sb-decode` `Backend` trait (ADR-0045).

### Tests

```sh
make check     # fmt + clippy + the full workspace suite
```

The suite runs on the headless fake output engine by default — no audio daemon
needed. Tests that need the real PipeWire daemon are skipped unless opted in:

```sh
SB_PIPEWIRE_TEST=1 cargo test -p sb-audio --all-features --test pipewire_live
```

### Packaging

```sh
make appimage          # local build; needs patchelf, curl, FUSE
make appimage-docker   # portable glibc baseline in Docker: UBUNTU=24.04 (default), 26.04
```

Both write to `target/appimage/` and smoke-test the result
(`packaging/appimage/verify-appimage.sh`: a headless run under Xvfb on the fake
engine that checks every generated sample file got analysed). The bundle carries the
binary and its library closure (libpipewire); the target machine needs a running
PipeWire session. The package build compiles in the headless `fake` engine so the
bundle can smoke-test itself without an audio daemon (`SB_AUDIO_OUTPUT=fake`). See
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
| `:` | Command entry in the status bar: type any part of a command (substrings match, an exact name ranks first), `Up`/`Down` pick a match, `Tab` completes, `Enter` runs the highlighted match, `Esc` cancels; the last pick is remembered on reopening — sort the folders (`:sort-folders-by-iname` / `…-mtime` / `…-btime` / `…-ctime`, newest first, tracks keep their name order), toggle the panes and modes, `:play` / `:pause` |
| `s` / `S` | Add to a shelf / add to the last-used shelf |
| `Tab` | Cycle focus through the visible panes (file browser, shelves, tempo); with every list pane hidden, brings back the most recently hidden one |
| `f` / `c` / `p` | Show / hide the file browser / shelves / tempo pane — the player always stays and takes the freed space |
| status bar pills | The same three toggles as clickable pills (files, shelves, tempo), lit while the view is shown |
| sync pill (status bar) | Player sync between instances: appears once peers are discovered or a follow is active; click it or run `:sync` anytime to open the peer popup, `Up`/`Down` pick a discovered player, `Enter` follows it (tempo matched at the closest of 1:1, half-time or double-time, plus beat phase, jump-aligned), `Esc` closes; the transport line shows the live phase error while following |
| `E` | Export the shelf under the cursor |
| `a` / `A` / `L` | Toggle play on select / play next / loop |
| `+` `-` `0` | Zoom waveform in / out / whole |
| `Shift` + drag or right-drag on waveform | Loop around the pointer; drag to move it, release to play on, `Enter` to keep it as the loop |
| hold `h` | Loop from the playhead; `Left` / `Right` move the loop (`Shift` for finer steps), `Enter` keeps looping it until `L` |
| `v` | Toggle spectrogram |
| `b` | Hold loop width: ms, 1/4, 1/2, 1 beat, 1, 2, 4 bars |
| `Ctrl` + `Up` / `Down` | Wider / narrower hold loop, also while it plays |
| `t` | Tempo pane: shows and focuses it when hidden; taps the beat in Tap mode, returns to Tap mode from EXT — match the track's rate to a beat at the closest of 1:1, half-time or double-time (a tapped or detected beat an octave away keeps the track's natural rate). With the pane focused: `e` switches between Tap and EXT (external input), `Esc` cancels (keeping the current rate). `ctrl+Return` applies the matching rate anywhere while the pane is visible (also the Apply pill; with auto-apply on it keeps the tracked rate). `ctrl+a` toggles auto-apply anywhere while the pane is visible — the rate then follows your taps (Tap) or the detected beat (EXT) continuously. `Enter` stays the file browser's key: it plays or expands the row under the file browser cursor even while the tempo pane is focused. Hiding the pane stops the input and reverts auto-apply but keeps your taps; `Esc` clears them. Modes, auto-apply and apply are also clickable pills |
| drag on waveform | Scrub like vinyl; let go to spin back up |
| `q` | Quit |

## Config

`~/.config/samplebrowser/config.toml`. Every key is in [`docs/config.example.toml`](docs/config.example.toml). Design decisions:
[`architecture/adr/`](architecture/adr/).

Open folders, cursors, focus and the tree's folder sort order are restored per root folder, and the pane sizes, waveform zoom and which views are shown globally, from `~/.local/state/samplebrowser/state.toml`, which only the app writes. UI state is saved as it changes, so a crash loses at most a second of it.

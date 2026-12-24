# samplebrowser

Keyboard-first browser for folders of audio samples. Hear each file as the cursor lands on it, collect keepers on shelves, export a shelf as a folder.

![Screenshot](docs/screenshot.png)

## Run

Needs Rust (pinned in `rust-toolchain.toml`) and GStreamer. On Arch:

```sh
sudo pacman -S --needed gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad-libs gst-libav
cargo run --release -p samplebrowser -- ~/samples
```

Always use `--release`. Analysis is several times slower in debug.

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
Ubuntu baseline you choose — `UBUNTU=22.04` (default, glibc 2.35, runs on Ubuntu
22.04/24.04/26.04, Debian 12 and similar), `UBUNTU=24.04` (glibc 2.39) or
`UBUNTU=26.04` (glibc 2.43). A plain `make appimage` on Arch needs glibc 2.44.
In all bundles `m4a` files are listed but not decoded (libav is left out to keep
the download near 25 MB; set `WITH_LIBAV=1` to include it), and `SB_AUDIO_SINK`
descriptions can only name the bundled elements.

## Your library

- Pass the folder as the argument: `samplebrowser ~/samples`.
- Start with no argument and it opens the last folder, else `$HOME`.

## Keys

Press `?` in the app for the full list.

| Key | Action |
|---|---|
| `j` / `k` | Move down / up (plays the file if play on select is on) |
| `l` / `h` | Open folder or play file / close folder |
| `Space` | Play / pause |
| `Left` / `Right` | Seek (`Shift` for bigger steps) |
| `r` | Restart the file |
| `/`, `n`, `N` | Search visible rows, next / previous match |
| `s` / `S` | Add to a shelf / add to the last-used shelf |
| `Tab` | Switch between file tree and shelves |
| `E` | Export the shelf under the cursor |
| `a` / `A` / `L` | Toggle play on select / play next / loop |
| `+` `-` `0` | Zoom waveform in / out / whole |
| hold on waveform | Loop around the pointer; drag to move it, release to play on from the playhead |
| hold `f` | Loop from the playhead; `Left` / `Right` move the loop (`Shift` for finer steps), `Enter` keeps looping it until `L` |
| `v` | Toggle spectrogram |
| `b` | Hold loop width: ms, 1/4, 1/2, 1 beat, 1, 2, 4 bars |
| `Ctrl` + `Up` / `Down` | Wider / narrower hold loop, also while it plays |
| `Shift` + drag on waveform | Scrub like vinyl; let go to spin back up |
| `q` | Quit |

## Config

`~/.config/samplebrowser/config.toml`. Every key is in [`docs/config.example.toml`](docs/config.example.toml). Full behaviour: [`docs/mvp-spec.md`](docs/mvp-spec.md).

Open folders, cursors and focus are restored per root folder, and the pane sizes and waveform zoom globally, from `~/.local/state/samplebrowser/state.toml`, which only the app writes. UI state is saved as it changes, so a crash loses at most a second of it.

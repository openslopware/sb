# samplebrowser

A keyboard-first browser for folders of audio samples. Walk a deep folder tree and hear each file as the cursor lands on it, collect the keepers on named shelves, and export a shelf as a flat folder of copies.

## Requirements

- Rust 1.100. `rust-toolchain.toml` pins the version, so rustup installs it on the first build.
- GStreamer 1.x with its development files, `pkg-config`, and the GStreamer plugins for the formats you play.

On Arch Linux:

```sh
sudo pacman -S --needed pkgconf gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad-libs gst-libav
```

On Debian or Ubuntu:

```sh
sudo apt install pkg-config libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
	gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav
```

The base and good plugins cover WAV, FLAC, MP3, Ogg Vorbis, Opus, and the audio output. The bad plugins add AIFF, and libav adds M4A. If a decoder is missing, that file shows an error in the status bar and the other files still play.

## Build and run

Build and start the app on your sample folder:

```sh
cargo run --release -p samplebrowser -- ~/samples
```

Always build with `--release`. Analysis is several times slower in a debug build. For a 6-minute FLAC, the waveform and tempo took 832 ms in a release build and more than 5 s in a debug build ([ADR-0013](architecture/adr/0013-cheap-analyzers-first.md)).

`make run` builds the release binary and starts it with no folder, so it opens the folder you used last. The binary is `target/release/samplebrowser`. Copy it to a directory on your `PATH` to run `samplebrowser ~/samples` directly.

```
samplebrowser [ROOT] [--export-root DIR] [--config FILE]
```

| Argument | Meaning |
|---|---|
| `ROOT` | The folder to browse. Defaults to the last folder, else `$HOME`. |
| `--export-root DIR` | Where shelves are exported, for this run only. |
| `--config FILE` | The config file to use instead of `$XDG_CONFIG_HOME/samplebrowser/config.toml`. |
| `-h`, `--help` | Print help. |
| `-V`, `--version` | Print the version. |

## Point it at your sample library

The app browses one folder at a time, called the root.

1. Pass the folder as the first argument. A relative path works. The app stores it as an absolute path.
2. Start the app with no argument the next time. It opens the saved root, which is the `last_root` key in the config file. If that folder no longer exists, it opens `$HOME`.
3. To switch libraries, start the app with another folder. That folder becomes the new `last_root`.

The tree shows folders and files with these extensions, in any case: `wav`, `wave`, `aif`, `aiff`, `flac`, `mp3`, `ogg`, `oga`, `opus`, `m4a`. Names that start with `.` are hidden. The app follows symlinked files but not symlinked folders.

## Your first five minutes

1. Start the app on your library. The file tree has focus.
2. Press `j` or `Down` to move through the files. Each file plays from the start when the cursor lands on it. Press `l` to open a folder and `h` to close it or go to the parent.
3. Press `Right` and `Left` to seek by 2% of the file, or `Shift+Right` and `Shift+Left` to seek by 10%. You can also click in the waveform to jump, or drag to scrub. Press `Space` to pause and `L` to loop the file.
4. Press `s` to add the file to a shelf. Type a new name and press `Enter` to create the shelf and add the file. After that, `S` adds a file to the same shelf without the picker.
5. Press `Tab` to move to the shelves pane. Put the cursor on a shelf and press `E` to export it. The app copies the shelf's files into `~/Music/samplebrowser-export/<shelf name>/` and reports the result in the status bar.
6. Press `?` to see every key, and `q` to quit. The next start restores your shelves, the last-used shelf, the root, and your settings.

An export never renames your originals. Two different files with the same name become `x.wav` and `x-2.wav` in the export folder. A file that is already there with the same size is skipped.

## Keyboard shortcuts

Letters are case-sensitive, so `S` means Shift+s. While a dialog is open (the shelf picker, the search prompt, a confirmation, or the help), only that dialog's keys work. In the tree and the shelves, the focused pane's keys apply first, then the global keys.

### Global

| Key | Action |
|---|---|
| `Space` | Play or pause. |
| `Right`, `Left` | Seek forward or back by `seek_small`, 2% of the file by default. |
| `Shift+Right`, `Shift+Left` | Seek forward or back by `seek_large`, 10% of the file by default. |
| `r` | Restart the file from the beginning. |
| `Esc` | Stop playback. |
| `L` | Turn loop on or off. Loop repeats the current file without a gap. |
| `a` | Turn play on select on or off. When it is on, the file under the cursor plays as soon as the cursor lands on it. |
| `A` | Turn play next on or off. When it is on and a file ends, the next file starts. See below. |
| `+`, `=` | Zoom the waveform in. |
| `-` | Zoom the waveform out. |
| `0` | Show the whole waveform. |
| `Tab` | Switch between the file tree and the shelves. |
| `?` | Show the key help. |
| `q`, `Ctrl+q` | Quit. |

Play next follows the pane that has focus when the file ends. In the tree, it plays the next file in the same folder. In the shelves, it plays the next file on the shelf under the cursor. It stops after the last file, and it does nothing while loop is on.

The status bar shows play on select, play next, and loop as on or off. The app saves all three in the config file.

### File tree

| Key | Action |
|---|---|
| `Down`, `j` | Move down. |
| `Up`, `k` | Move up. |
| `PageDown`, `PageUp` | Move one page down or up. |
| `Home`, `g` | Go to the first row. |
| `End`, `G` | Go to the last row. |
| `Enter`, `l` | Open or close a folder. On a file, play it from the start. |
| `h`, `Backspace` | Close the folder, or go to the parent folder. |
| `s` | Add the file to a shelf. This opens the shelf picker. |
| `S` | Add the file to the last-used shelf, without the picker. |
| `/` | Search the visible rows. This opens the search prompt. |
| `n`, `N` | Go to the next or previous match. The search wraps around. |

Search matches part of a file or folder name and ignores case. It searches only the rows you can see, so files inside closed folders do not match.

### Shelves

| Key | Action |
|---|---|
| `Down`, `j` | Move down through the shelves and the files of open shelves. |
| `Up`, `k` | Move up. |
| `Enter`, `l` | Open or close the shelf. |
| `h` | Close the shelf. |
| `d`, `Delete` | On a file, remove it from the shelf. On a shelf, delete the shelf after you confirm. Files on disk are not touched. |
| `E` | Export the shelf under the cursor. |

### Shelf picker

| Key | Action |
|---|---|
| Type | Filter the shelves by name. If no shelf has that exact name, the last entry is `+ New shelf "<name>"`. |
| `Up`, `Down` | Select a shelf. The picker starts on the last-used shelf. |
| `Enter` | Add the file to the selected shelf, or create the new shelf and add the file. |
| `Ctrl+1` to `Ctrl+9` | Add the file to shelf 1 to 9, as numbered while the filter is empty. |
| `Backspace` | Delete the last character of the filter. |
| `Esc` | Cancel. |

### Search prompt

| Key | Action |
|---|---|
| Type | Edit the search term. Matches are highlighted as you type. |
| `Enter` | Search, and jump to the first match at or after the cursor. With an empty term, clear the search. |
| `Backspace` | Delete the last character. |
| `Esc` | Close the prompt and keep the previous search. |

### Confirmation

| Key | Action |
|---|---|
| `y`, `Enter` | Yes. |
| `n` | No. |
| `Esc` | Cancel. |

### Help

| Key | Action |
|---|---|
| `?`, `Esc` | Close the help. |

### Mouse and touchpad

| Input | Action |
|---|---|
| Click a row | Move the cursor to the row. |
| Double-click a row | Same as `Enter`. |
| Click in the waveform | Jump to that position. |
| Drag in the waveform | Scrub. |
| Mouse wheel over the waveform | Seek one small step per notch. |
| `Ctrl` and mouse wheel over the waveform | Zoom. Scroll up to zoom in. |
| Two-finger swipe left or right over the waveform | Seek. One waveform width of swiping moves through the visible part of the file. |
| Two-finger swipe up or down, or pinch, over the waveform | Zoom. |
| Drag the top edge of the waveform pane | Resize the pane. The app saves the height in the config file. |

## Configuration

The config file is `$XDG_CONFIG_HOME/samplebrowser/config.toml`, usually `~/.config/samplebrowser/config.toml`, or the file you pass with `--config`. [`docs/config.example.toml`](docs/config.example.toml) lists every key: the seek steps, scroll behaviour, the three playback switches, `export_root`, and the colour theme and fonts. When the app saves, it rewrites only its own keys and keeps your comments and the `[theme]` table.

Shelves are stored in `$XDG_DATA_HOME/samplebrowser/shelves.json`, usually `~/.local/share/samplebrowser/shelves.json`. Exports go to `$XDG_MUSIC_DIR/samplebrowser-export` unless you set `export_root` or pass `--export-root`.

The full behaviour is in the [MVP specification](docs/mvp-spec.md).

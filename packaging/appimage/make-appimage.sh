#!/usr/bin/env bash
# Build a self-contained AppImage of samplebrowser into target/appimage/.
#
# The binary links libgstreamer & friends, and GStreamer loads its elements from
# plugin .so files at runtime, so "static linking" cannot remove them. Instead this
# script copies the binary, the GStreamer libraries, and the plugin subset the app
# actually uses into an AppDir, rewrites their rpaths to $ORIGIN, and packs it with
# appimagetool. The result runs on a machine with no GStreamer installed.
#
# Usage:
#   packaging/appimage/make-appimage.sh [path-to-binary]
#
# Knobs (environment):
#   WITH_LIBAV=1     also bundle libav + the mp4 demuxer, which adds m4a/aac support
#                    at the cost of ~200 MB of codec dependencies (x265, aom, icu, ...)
#   GST_PLUGIN_DIR   where to read libgst*.so from (default: first of the usual
#                    layouts that holds libgstcoreelements.so)
#   GST_PLUGIN_SCANNER  path of gst-plugin-scanner (default: found by search)
#   GST_FREE=1     pack a binary built without GStreamer
#                    (--no-default-features --features pipewire-output): no plugins are
#                    bundled and AppRun skips the GST_* environment. The binary still
#                    links libpipewire, which the library closure below bundles.
#
# Needs: patchelf, strip, ldd, curl, and FUSE (or appimagetool is extracted and run
# from its squashfs instead). appimagetool itself is downloaded on first use and
# cached under ${XDG_CACHE_HOME:-~/.cache}/samplebrowser/appimage/.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"

bin=${1:-target/release/samplebrowser}
with_libav=${WITH_LIBAV:-0}
gst_free=${GST_FREE:-0}
suffix=""
(( gst_free )) && suffix=-nogst
arch=$(uname -m)

[[ -x $bin ]] || { echo "no binary at $bin; run: cargo build --release -p samplebrowser" >&2; exit 1; }
for tool in patchelf strip ldd curl file; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

# Plugin layouts differ per distro: Arch uses /usr/lib/gstreamer-1.0, Debian and
# Ubuntu use the multiarch directory, Fedora /usr/lib64. pkg-config's pluginsdir
# variable is not reliable across them, so probe for a directory that actually
# holds the core plugin.
if (( ! gst_free )) && [[ -z ${GST_PLUGIN_DIR:-} ]]; then
  multiarch=$(gcc -print-multiarch 2>/dev/null || true)
  for cand in /usr/lib/gstreamer-1.0 "/usr/lib/$multiarch/gstreamer-1.0" /usr/lib64/gstreamer-1.0; do
    if [[ -f $cand/libgstcoreelements.so ]]; then
      GST_PLUGIN_DIR=$cand
      break
    fi
  done
fi
if (( ! gst_free )); then
  : "${GST_PLUGIN_DIR:?no GStreamer plugin directory found; set GST_PLUGIN_DIR}"
  [[ -f $GST_PLUGIN_DIR/libgstcoreelements.so ]] \
    || { echo "no libgstcoreelements.so in $GST_PLUGIN_DIR" >&2; exit 1; }
fi

# The scanner sits next to the plugins on Arch but one directory deeper on
# Debian/Ubuntu, so fall back to a search.
if (( ! gst_free )) && [[ -z ${GST_PLUGIN_SCANNER:-} ]]; then
  if [[ -f $GST_PLUGIN_DIR/gst-plugin-scanner ]]; then
    GST_PLUGIN_SCANNER=$GST_PLUGIN_DIR/gst-plugin-scanner
  else
    GST_PLUGIN_SCANNER=$(find /usr/lib /usr/libexec -name gst-plugin-scanner -print -quit 2>/dev/null || true)
  fi
fi
if (( ! gst_free )); then
  : "${GST_PLUGIN_SCANNER:?no gst-plugin-scanner found; set GST_PLUGIN_SCANNER}"
fi

version=$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)
# VCS_REF is passed by the Docker build, which copies the tree without .git.
commit=${VCS_REF:-$(git rev-parse --short HEAD 2>/dev/null || echo unknown)}
# APPIMAGE_BASELINE (e.g. ubuntu22.04) is set by the Docker build and keeps
# artifacts of different baselines from overwriting each other.
baseline=${APPIMAGE_BASELINE:-}
build=target/appimage
appdir=$build/SampleBrowser.AppDir
out=$build/samplebrowser-${version}-${commit}${baseline:+-$baseline}${suffix}-${arch}.AppImage

# Elements the app needs, evidenced by crates/sb-audio and crates/sb-decode:
#   uridecodebin/decodebin (playback), appsrc/appsink (app), filesrc/queue/fakesink
#   (coreelements), typefinding (typefindfunctions), the output chain
#   (audioconvert, audioresample), autoaudiosink (autodetect) and its sinks,
#   plus one decoder per extension in sb-library's AUDIO_EXTENSIONS.
# m4a needs isomp4 (qtdemux) and a decoder, which on this system means libav.
plugins=(
  coreelements app playback typefindfunctions
  audioconvert audioresample audiorate audioparsers autodetect volume
  alsa pulseaudio pipewire
  wavparse aiff flac mpg123 id3demux ogg vorbis
)
(( with_libav )) && plugins+=(isomp4 libav)

rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/lib"
(( gst_free )) || mkdir -p "$appdir/usr/lib/gstreamer-1.0"

cp "$bin" "$appdir/usr/bin/samplebrowser"
strip --strip-debug "$appdir/usr/bin/samplebrowser"

if (( ! gst_free )); then
  for p in "${plugins[@]}"; do
    src=$GST_PLUGIN_DIR/libgst$p.so
    [[ -f $src ]] || { echo "missing plugin: $src" >&2; exit 1; }
    cp -L "$src" "$appdir/usr/lib/gstreamer-1.0/"
  done
  cp -L "$GST_PLUGIN_SCANNER" "$appdir/usr/lib/gstreamer-1.0/gst-plugin-scanner"
fi

# Copy the shared-library closure of the binary and the plugins into usr/lib.
# The glibc family stays on the host: bundling libc/libm/ld-linux breaks more
# machines than it fixes, and every target has them.
exclude='^(ld-linux|ld-2\.|libc\.|libm\.|libdl\.|libpthread\.|librt\.|libutil\.|libresolv\.|libnsl\.|libanl\.)'
declare -A seen=()
queue=("$appdir/usr/bin/samplebrowser" "$appdir"/usr/lib/gstreamer-1.0/*)
for seed in "${queue[@]}"; do
  seen[$(basename "$seed")]=1
done

while ((${#queue[@]})); do
  cur=${queue[0]}
  queue=("${queue[@]:1}")
  [[ -f $cur ]] || continue
  while read -r dep; do
    [[ -n $dep ]] || continue
    base=$(basename "$dep")
    [[ -n ${seen[$base]:-} ]] && continue
    seen[$base]=1
    [[ $base =~ $exclude ]] && continue
    cp -L "$(readlink -f "$dep")" "$appdir/usr/lib/$base"
    queue+=("$appdir/usr/lib/$base")
  done < <(ldd "$cur" 2>/dev/null | awk '{for (i = 1; i <= NF; i++) if ($i ~ /^\//) print $i}')
done

# Every bundled file looks for its dependencies next to itself.
patchelf --set-rpath '$ORIGIN/../lib' "$appdir/usr/bin/samplebrowser"
find "$appdir/usr/lib" -maxdepth 1 -type f -exec patchelf --set-rpath '$ORIGIN' {} +
if (( ! gst_free )); then
  find "$appdir/usr/lib/gstreamer-1.0" -type f -exec patchelf --set-rpath '$ORIGIN/..' {} +
fi

install -m755 "$here/AppRun" "$appdir/AppRun"
install -m644 "$here/samplebrowser.desktop" "$appdir/samplebrowser.desktop"
install -m644 "$here/samplebrowser.png" "$appdir/samplebrowser.png"
cp "$appdir/samplebrowser.png" "$appdir/.DirIcon"

cache=${XDG_CACHE_HOME:-$HOME/.cache}/samplebrowser/appimage
mkdir -p "$cache"
tool=$cache/appimagetool-$arch.AppImage
if [[ ! -x $tool ]]; then
  echo "downloading appimagetool into $cache"
  curl -fL -o "$tool" \
    "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$arch.AppImage"
  chmod +x "$tool"
fi
# appimagetool is itself an AppImage; run it extracted when FUSE is unavailable.
if ! "$tool" --version >/dev/null 2>&1; then
  (cd "$cache" && rm -rf squashfs-root && "$tool" --appimage-extract >/dev/null)
  tool=$cache/squashfs-root/AppRun
fi

rm -f "$out"
ARCH=$arch "$tool" "$appdir" "$out" >/dev/null

echo
echo "AppDir: $(du -sh "$appdir" | cut -f1) in $(find "$appdir" -type f | wc -l) files"
echo "wrote $out ($(du -h "$out" | cut -f1))"

#!/usr/bin/env bash
# Build a self-contained AppImage of samplebrowser into target/appimage/.
#
# Decoding is pure Rust (symphonia) and the only C library the binary links is
# libpipewire (ADR-0045 removed GStreamer entirely), so this script copies the
# binary and its shared-library closure into an AppDir, rewrites rpaths to
# $ORIGIN, and packs it with appimagetool. The result runs on a machine with
# no PipeWire development files installed (a running PipeWire session is still
# needed for audio output).
#
# Usage:
#   packaging/appimage/make-appimage.sh [path-to-binary]
#
# Needs: patchelf, strip, ldd, curl, file, and FUSE (or appimagetool is extracted
# and run from its squashfs instead). appimagetool itself is downloaded on first
# use and cached under ${XDG_CACHE_HOME:-~/.cache}/samplebrowser/appimage/.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"

bin=${1:-target/release/samplebrowser}
arch=$(uname -m)

[[ -x $bin ]] || { echo "no binary at $bin; run: cargo build --release -p samplebrowser" >&2; exit 1; }
for tool in patchelf strip ldd curl file; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

version=$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)
# VCS_REF is passed by the Docker build, which copies the tree without .git.
commit=${VCS_REF:-$(git rev-parse --short HEAD 2>/dev/null || echo unknown)}
# APPIMAGE_BASELINE (e.g. ubuntu24.04) is set by the Docker build and keeps
# artifacts of different baselines from overwriting each other.
baseline=${APPIMAGE_BASELINE:-}
build=target/appimage
appdir=$build/SampleBrowser.AppDir
out=$build/samplebrowser-${version}-${commit}${baseline:+-$baseline}-${arch}.AppImage

rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/lib"

cp "$bin" "$appdir/usr/bin/samplebrowser"
strip --strip-debug "$appdir/usr/bin/samplebrowser"

# Copy the shared-library closure of the binary into usr/lib.
# The glibc family stays on the host: bundling libc/libm/ld-linux breaks more
# machines than it fixes, and every target has them.
exclude='^(ld-linux|ld-2\.|libc\.|libm\.|libdl\.|libpthread\.|librt\.|libutil\.|libresolv\.|libnsl\.|libanl\.)'
declare -A seen=()
queue=("$appdir/usr/bin/samplebrowser")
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

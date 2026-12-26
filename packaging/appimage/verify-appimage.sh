#!/usr/bin/env bash
# Smoke-test a built AppImage without touching the host audio setup:
# extract it, generate one file per supported format, run the app headless under
# Xvfb, and check that every file got analysed (a row in the index's facets table
# proves the bundle decoded it). GStreamer bundles run with SB_AUDIO_SINK=fakesink;
# gst-free bundles (no usr/lib/gstreamer-1.0 in the AppDir) run with the headless
# fake output engine (SB_AUDIO_OUTPUT=fake) instead.
#
# Usage: packaging/appimage/verify-appimage.sh [path/to/samplebrowser-*.AppImage]
# With no argument, verifies the newest AppImage in target/appimage/.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

if [[ $# -gt 0 ]]; then
  appimage=$1
else
  appimage=$(ls -t target/appimage/samplebrowser-*.AppImage 2>/dev/null | head -1)
  [[ -n $appimage ]] || { echo "no AppImage in target/appimage/; run make appimage first" >&2; exit 1; }
fi
appimage=$(readlink -f "$appimage")
echo "verifying $appimage"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

"$appimage" --appimage-extract >/dev/null
mv squashfs-root appdir

mkdir -p samples home
# A 120 BPM click track, four seconds long: long enough for the tempo analyzer
# (which needs two beats) and with onsets that repeat at a beat period. Only tempo
# facets are persisted to the index (peaks and properties stay in an in-memory LRU,
# see sb-analysis's TieredFacetStore), so a tempo row per file is the end-to-end
# proof that the bundle decoded it.
# One file per extension in sb_core::AUDIO_EXTENSIONS that ffmpeg can encode here
# (m4a needs libav, which is only bundled with WITH_LIBAV=1, so it is not generated).
# Opus was dropped from AUDIO_EXTENSIONS, so no opus file is generated or expected.
for spec in "wav:pcm_s16le" "flac:flac" "mp3:libmp3lame" "ogg:libvorbis" "aiff:pcm_s16be"; do
  ext=${spec%%:*}
  codec=${spec##*:}
  ffmpeg -v error -f lavfi \
    -i "aevalsrc=if(lt(mod(t\,0.5)\,0.02)\,sin(2*PI*1000*t)\,0):s=44100:d=4" \
    -c:a "$codec" -y "samples/click.$ext"
done
echo "generated: $(ls samples)"

# GStreamer bundles play through a fakesink; gst-free bundles through the fake
# output engine (no audio device and no GStreamer needed for the smoke test).
if [[ -d $work/appdir/usr/lib/gstreamer-1.0 ]]; then
  export SB_AUDIO_OUTPUT=gst
  export SB_AUDIO_SINK="fakesink sync=true"
else
  export SB_AUDIO_OUTPUT=fake
  unset SB_AUDIO_SINK
fi

set +e
xvfb-run -a env \
  HOME="$work/home" \
  XDG_CONFIG_HOME="$work/home/.config" \
  XDG_STATE_HOME="$work/home/.state" \
  XDG_CACHE_HOME="$work/home/.cache" \
  RUST_LOG=info \
  timeout --signal=TERM 45 "$work/appdir/AppRun" "$work/samples" >run.log 2>&1
status=$?
set -e

echo "exit status: $status (124 = still running when the timeout sent TERM, which is expected)"
if [[ $status -ne 0 && $status -ne 124 ]]; then
  echo "FAILED: app exited abnormally" >&2
  tail -40 run.log >&2
  exit 1
fi

if grep -Ei "panicked|cannot create|no audio stream|GStreamer is not available|no suitable audio" run.log; then
  echo "FAILED: errors in the log" >&2
  exit 1
fi

python3 - "$work/samples" <<'EOF'
import sqlite3, sys, pathlib
root = pathlib.Path(sys.argv[1])
expected = len(list(root.glob("click.*")))
rows = 0
for db in root.rglob("*.sqlite"):
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    tables = {r[0] for r in conn.execute("select name from sqlite_master where type='table'")}
    if "facets" not in tables:
        continue
    rows += conn.execute("select count(*) from facets where provider = 'tempo'").fetchone()[0]
print(f"tempo facets: {rows} of {expected} files")
if rows < expected:
    print("FAILED: not every format was decoded inside the bundle", file=sys.stderr)
    sys.exit(1)
EOF

echo "OK: bundle decoded and indexed the test files"

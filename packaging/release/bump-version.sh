#!/usr/bin/env bash
# Set the workspace version and refresh Cargo.lock.
#
# Every crate inherits `version.workspace = true`, so the single
# [workspace.package] version in the root Cargo.toml is the only manifest edit.
# `cargo metadata` then rewrites the workspace members' entries in Cargo.lock
# without touching dependency versions, and needs no system libraries because it
# resolves without running build scripts.
#
# Usage: packaging/release/bump-version.sh X.Y.Z
set -euo pipefail

version=${1:?usage: bump-version.sh X.Y.Z}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
  || { echo "not a plain X.Y.Z version: $version" >&2; exit 1; }

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

python3 - "$version" <<'EOF'
import re, sys

version = sys.argv[1]
path = "Cargo.toml"
text = open(path).read()
# Replace only the version line inside [workspace.package]; every crate
# inherits it via version.workspace = true.
match = re.search(r'(\[workspace\.package\]\s*)version = "[^"]*"', text)
if not match:
    sys.exit("no version line found in [workspace.package] in Cargo.toml")
text = text[:match.start()] + match.group(1) + f'version = "{version}"' + text[match.end():]
open(path, "w").write(text)
print(f"Cargo.toml [workspace.package] version -> {version}")
EOF

cargo metadata --format-version 1 >/dev/null
echo "Cargo.lock refreshed"
git diff --stat 2>/dev/null || true

#!/usr/bin/env bash

set -euo pipefail

if [[ "$(uname)" != "Darwin" ]]; then
    echo "error: macOS is required to package Panes.app" >&2
    exit 1
fi

root_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dist_dir="${PANES_DIST_DIR:-"$root_dir/dist"}"
architecture="${1:-$(uname -m)}"
PANES_DIST_DIR="$dist_dir" "$root_dir/scripts/bundle-macos.sh" "$architecture"
version="$(plutil -extract CFBundleShortVersionString raw "$dist_dir/Panes.app/Contents/Info.plist")"

archive="$dist_dir/panes-v$version-macos-$architecture.zip"
rm -f "$archive"
ditto -c -k --sequesterRsrc --keepParent "$dist_dir/Panes.app" "$archive"

echo "Created $archive"

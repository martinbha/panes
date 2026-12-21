#!/usr/bin/env bash
set -euo pipefail

image="${1:?Pass the path to a Panes DMG}"
architecture="${2:?Pass arm64 or x86_64}"
mount="$(mktemp -d "${TMPDIR:-/tmp}/panes-install-test.XXXXXX")"
trap 'rmdir "$mount"' EXIT
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$image" >/dev/null
trap 'hdiutil detach "$mount" >/dev/null && rmdir "$mount"' EXIT

app="$mount/Panes.app"
binary="$app/Contents/MacOS/panes"
version="$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")"
if [[ "$(basename "$image")" != "Panes-v$version-macos-$architecture.dmg" ||
      "$(lipo -archs "$binary")" != "$architecture" ]]; then
    echo "Unexpected version or architecture in $image" >&2
    exit 1
fi
if [[ "$(readlink "$mount/Applications")" != /Applications ||
      ! -s "$mount/.DS_Store" || ! -s "$mount/.background.tiff" ]]; then
    echo "Missing drag-and-drop layout in $image" >&2
    exit 1
fi
codesign --verify --deep --strict "$app"
"$binary" --runtime-summary | grep -Fx 'panes runtime target: macos'

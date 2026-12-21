#!/usr/bin/env bash
set -euo pipefail

root_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dist_dir="${PANES_DIST_DIR:-"$root_dir/dist"}"
app="$dist_dir/Panes.app"
architecture="${1:-$(uname -m)}"

if ! command -v dmgbuild >/dev/null; then
    echo "Install scripts/dmg-requirements.txt in a Python 3.11+ environment first." >&2
    exit 1
fi

"$root_dir/scripts/package-macos.sh" "$architecture"
version="$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")"
image="Panes-v$version-macos-$architecture.dmg"

work="$(mktemp -d "${TMPDIR:-/tmp}/panes-dmg.XXXXXX")"
trap 'rm -rf "$work"' EXIT
# Render both scales from the vector original. dmgbuild combines them for Retina.
background="$root_dir/assets/macos/Installer.svg"
sed 's/width="640" height="380"/width="1280" height="760"/' "$background" > "$work/retina.svg"
sips -s format png "$background" --out "$work/install.png" >/dev/null
sips -s format png "$work/retina.svg" --out "$work/install@2x.png" >/dev/null

dmgbuild -s "$root_dir/assets/macos/dmg.py" -D "app=$app" \
    -D "background=$work/install.png" "Panes" "$work/$image"
hdiutil verify "$work/$image" >/dev/null
mv -f "$work/$image" "$dist_dir/$image"
echo "Created $dist_dir/$image"

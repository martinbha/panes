#!/usr/bin/env bash
set -euo pipefail

version="$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])')"
tag="v$version"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ||
      ( "$GITHUB_REF" != refs/heads/main && "$GITHUB_REF" != "refs/tags/$tag" ) ]]; then
    echo "Expected main or a tag matching the workspace version ($tag)." >&2
    exit 1
fi
if git show-ref --verify --quiet "refs/tags/$tag" &&
   [[ "$(git rev-parse "refs/tags/$tag^{commit}")" != "$GITHUB_SHA" ]]; then
    echo "$tag already points to a different commit." >&2
    exit 1
fi

cd dist
arm="Panes-$tag-macos-arm64.dmg"
intel="Panes-$tag-macos-x86_64.dmg"
setup="Panes-$tag-windows-x64-setup.exe"
portable="Panes-$tag-windows-x64-portable.zip"
cp "panes-$tag-windows-x86_64.zip" "$portable"
for file in "$arm" "$intel" "$setup" "$portable"; do
    if [[ ! -s "$file" ]]; then
        echo "Missing release file: $file" >&2
        exit 1
    fi
done
unzip -t "$portable"
sha256sum "$arm" "$intel" "$setup" "$portable" > SHA256SUMS.txt

# Include drafts in the check so a retry cannot create a second release.
existing="$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases" --jq '.[].tag_name')"
if grep -Fxq "$tag" <<< "$existing"; then
    echo "A release or draft for $tag already exists." >&2
    exit 1
fi
gh release create "$tag" --repo "$GITHUB_REPOSITORY" --draft --target "$GITHUB_SHA" \
    --title "Panes $tag" --notes-file ../docs/release-notes.md \
    "$arm#macOS · Apple silicon" "$intel#macOS · Intel" \
    "$setup#Windows · x64 installer" "$portable#Windows · x64 portable ZIP" SHA256SUMS.txt

# Packaging and releasing Panes

## Prepare a GitHub release

1. Set `[workspace.package].version` in the root `Cargo.toml` to the desired
   `MAJOR.MINOR.PATCH`, update `Cargo.lock`, and merge the changes to `main`.
2. Run **Actions → Draft release → Run workflow** on `main`. Alternatively,
   push a matching version tag such as `v0.1.0` on the release commit.
3. Review the draft in **Releases**. Add highlights for this version above the
   [installation notes](release-notes.md). Check the target commit and the five
   files below, then publish when ready.

| Download | Intended platform |
| --- | --- |
| `Panes-v<VERSION>-macos-arm64.dmg` | Apple silicon, macOS 13 or later |
| `Panes-v<VERSION>-macos-x86_64.dmg` | Intel, macOS 13 or later |
| `Panes-v<VERSION>-windows-x64-setup.exe` | Windows 10 or 11, x64 |
| `Panes-v<VERSION>-windows-x64-portable.zip` | Windows x64 without setup |
| `SHA256SUMS.txt` | SHA-256 digests of all four downloads |

The release workflow runs the same tests and packaging jobs as CI. All three
native builds must pass before the draft job can upload files. A version mismatch
or existing release for that version stops the draft job. Inspect any partial
draft before retrying. Only the draft job has write access. Regular pushes to
`main` and pull requests produce test artifacts only.

The Mac apps use ad-hoc signatures without Developer ID or notarization. The
Windows app and setup program are unsigned. Keep the warning in the release
notes. Upgrades are manual and preserve user configuration. Do not commit
artifacts from `dist` or `target`.

## Build locally on macOS

Use Xcode Command Line Tools, the pinned Rust toolchain, and Python 3.11 or
later. Install the packaging tools in an isolated environment.

```bash
python3 -m venv target/dmg-env
source target/dmg-env/bin/activate
python -m pip install --require-hashes --only-binary :all: -r scripts/dmg-requirements.txt
rustup target add aarch64-apple-darwin x86_64-apple-darwin
scripts/installer-macos.sh arm64
scripts/installer-macos.sh x86_64
```

Omit the architecture to build for the current Mac. Each run writes its own
DMG and development ZIP, and replaces the staging bundle at `dist/Panes.app`.
Use `PANES_DIST_DIR` for a separate destination and `CARGO_TARGET_DIR` for build
products. For the app bundle or ZIP alone, use `scripts/bundle-macos.sh` or
`scripts/package-macos.sh` with the same optional architecture.

On the matching Mac, run `scripts/test-macos-installer.sh <dmg-path> <architecture>`
to mount the image read-only and check the layout, signature, binary architecture,
version, and runtime summary. Also test dragging the app to Applications, first
launch, Accessibility authorization, and replacing a previous version.

## Build locally on Windows

Use 64-bit Windows, PowerShell 7, the MSVC Rust toolchain, Windows SDK, and
[Inno Setup 6.7](https://jrsoftware.org/inno-setup). Put ISCC on PATH if using
a custom compiler location.

```powershell
./scripts/package-windows.ps1 -Installer
```

The script downloads and verifies Microsoft's signed Evergreen WebView2
bootstrapper before embedding it in Setup. Installation needs internet access
only if the runtime is missing. Run without `-Installer` for just the existing
portable ZIP. Both modes accept `-DistDir` and `-TargetDir`.

Setup installs under the current user's Programs directory, creates a Start
Menu shortcut, and offers a desktop shortcut. Keep the installer AppId stable
for upgrades. CI tests installation, reinstall and removal in a clean account.
Before publishing, also try an upgrade with Panes running and verify that the
Settings window opens on a machine that initially lacked WebView2.

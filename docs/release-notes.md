Move and resize windows with keyboard shortcuts or the Panes tray menu. Open **Settings** to customize shortcuts and launch at login.

## Choose a download

- **Mac with Apple silicon** — Download the arm64 DMG.
- **Mac with an Intel processor** — Download the x86_64 DMG.
- **Windows 10 or 11, x64** — Choose the setup EXE to install for your account, or extract the portable ZIP and run `panes.exe`.

## Installation

**macOS 13 or later** — Drag Panes to Applications, eject the disk image, and open Panes from Applications. Grant Panes access under **System Settings → Privacy & Security → Accessibility** to let it move windows.

**Windows** — Setup checks for Microsoft Edge WebView2, which powers Settings. An internet connection is needed if Setup has to install that runtime. Portable users can [install WebView2 separately](https://developer.microsoft.com/microsoft-edge/webview2/).

**Updating** — Quit Panes from the tray or menu bar first. Replace the Mac app or run the new Windows installer. Your saved shortcuts and preferences remain in place.

## Download verification

The macOS app is ad-hoc signed and has not been notarized by Apple. The Windows downloads are unsigned. You may see [macOS verification warnings](https://support.apple.com/en-us/102445) or a Windows SmartScreen prompt. Only proceed if you trust the source.

Compare the downloaded file with its entry in `SHA256SUMS.txt` using `shasum -a 256 <file>` on macOS or `Get-FileHash <file> -Algorithm SHA256` in PowerShell.

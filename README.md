# LunaSeek

[English](README.md) [中文](README.cn.md)

A resident local app launcher. A global hotkey opens a centered search window; type a few characters, pick a result, and launch an installed program. The interaction follows the PowerToys Run apps plugin. LunaSeek draws its own UI and leaves blur and rounded corners to the OS compositor. There is no WebView.

## Features

- **Hotkey.** `Alt+Space` on Windows, `Ctrl+Option+Space` on macOS. Pressing it again, pressing `Esc`, or leaving the window hides it. The process keeps running.
- **Installed apps.** Windows indexes Start Menu Win32 shortcuts and the signed-in user's main packaged apps (UWP / MSIX). Notepad and Paint are findable by execution alias even without a shortcut. macOS indexes `.app` bundles under `/Applications`, `~/Applications`, `/System/Applications`, and `/System/Library/CoreServices/Applications`, including `Wrapper/*.app`, and does not recurse into a bundle.
- **Chinese and fuzzy match.** Search covers the display name, executable name, full pinyin, and pinyin initials. A query is split on whitespace, and every word must hit the same field. An empty query lists nothing. A query returns at most 16 rows.
- **Usage ranking.** On Windows, UserAssist and feature-usage counts combine with LunaSeek's own successful launches from the last 30 days. The bonus is capped so it only separates near ties.
- **Launch.** `Enter` or a click launches as the interactive user. `Ctrl+Enter` uses the current process token. The shield button requests elevation through UAC. `Ctrl+Shift+E` or the row's folder button reveals the target in Explorer or Finder. A failed launch reopens the window and keeps the query.
- **Custom apps.** The plus button or a drop adds an executable. If it points at the same target as an installed entry, only the custom row remains.
- **System look.** Borderless, topmost, transparent window. Windows 11 uses Acrylic and system corners; Windows 10 uses Acrylic; macOS uses Vibrancy; Linux uses a translucent solid color when no shared blur protocol is available. The Windows palette follows the light or dark app theme.
- **Offline.** No network requests. Icons stay in memory.

- **Always there.** On Windows LunaSeek starts at sign-in (on by default) without opening the window. Starting it again shows the running instance. The tray menu has Show, Start at login, and Exit (labelled in Chinese); hotkey, theme, and result count live in `config.toml`.

Not wired up yet: login autostart, a config file, and a menu-bar quit item on macOS; a global hotkey and a system app index on Linux. On Linux the window opens, and manually added programs are searchable.

## Stack

| Layer | Choice |
| --- | --- |
| Language | Rust 2021, stable toolchain |
| UI | [Slint](https://slint.dev) 1.18 (one `app.slint`) |
| Window and events | winit |
| Drawing | Skia OpenGL (`renderer-skia-opengl`). The software renderer is not a shipping configuration |
| Blur and corners | OS compositor: Windows DWM Acrylic, macOS `NSVisualEffectView`, Linux translucent fill |
| Matching | `nucleo-matcher` |
| Pinyin | `pinyin`, applied while building the index: toneless full spelling and initials |
| Windows API | `windows` crate 0.61 (shortcuts, packages, hotkey, tray, launch) |
| macOS | FSEvents, `RegisterEventHotKey`, `/usr/bin/open` |
| Fonts | System UI fonts. Chinese on Windows falls back to Microsoft YaHei. No font files are bundled |

Tauri / Wry, Electron, and the system WebView are out. One UI description, window ownership in winit, and platform code that turns on the native material.

## Architecture

Dependencies point one way. The binary depends on the UI crate, the core crate, and the platform crate for the **current target**. Core does not depend on Slint, winit, or `windows`. A cross build compiles only the platform crate for that target.

```text
LunaSeek/
├── crates/lunaseek/                  binary: process lifetime, wiring core to the UI
├── crates/lunaseek-ui/               .slint, view models, window-effect call sites
├── crates/lunaseek-core/             query, match, rank, history score, snapshot (no IO)
└── crates/lunaseek-platform/
    ├── windows/                      Start Menu, packages, hotkey, tray, Acrylic, launch
    ├── macos/                        .app index, FSEvents, Vibrancy, hotkey, launch
    └── linux/                        degraded window, file dialog and launch for custom apps
```

The process stays resident. Startup creates the transparent topmost window, starts indexing in the background, then enters the Slint / winit event loop.

| Thread | Role |
| --- | --- |
| UI / winit | Draw, input, query the published snapshot |
| Windows message loop | Global hotkey, notification icon and its menu |
| `lunaseek-app-index` | Full scans, debounced rescans, usage merge |
| Start Menu watchers (Windows) | One thread per Start Menu directory, blocked in `ReadDirectoryChangesW` |
| Icons | Windows decodes newly seen apps after a scan; macOS loads icons for the current result set, at most 16 |

When a scan finishes, the indexer replaces the current result with an immutable snapshot. Queries read that snapshot and do not wait on disk. A Windows Start Menu change rescans after about 300 ms of quiet, and a full scan still runs at least every 60 seconds. macOS uses FSEvents: 500 ms of quiet, bursts coalesced for at most 2 seconds, and no polling while idle. Startup publishes `~/Library/Caches/LunaSeek/applications-v1.json` first, then refreshes in the background.

Stable ids: `win32:` plus target path and arguments, `pkg:` plus AUMID, `custom:` plus path. Win32 shortcuts that share a target collapse into one row. Uninstallers, help documents, license files, and shortcuts whose targets are gone stay out of the index.

## Usage

Rust stable is required. Windows builds target MSVC. Linux also needs the font and window-system packages used by the release workflow:

```bash
sudo apt-get install --no-install-recommends -y \
  pkg-config libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libx11-dev libx11-xcb-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev \
  libxcb-xfixes0-dev libwayland-dev libegl1-mesa-dev libssl-dev
```

Run:

```powershell
cargo run -p lunaseek
```

`cargo run` opens the window immediately. Exit a running LunaSeek first, or the new process only brings that one up. Debug builds never register autostart. If the hotkey is already taken, the process stays up and the tray shows a notification. Seed the query at startup:

```powershell
$env:LUNASEEK_QUERY = "微信"
cargo run -p lunaseek
```

```bash
LUNASEEK_QUERY=Safari cargo run -p lunaseek
```

Release build:

```powershell
cargo build --release -p lunaseek
```

A GitHub Release produces a Windows x64 setup and portable zip, macOS Apple Silicon and Intel zips, and a Linux x64 zip. The Windows packages carry the VC runtime DLLs next to `lunaseek.exe`; keep them together.

Keys:

| Key | Action |
| --- | --- |
| `Alt+Space` (Windows) / `Ctrl+Option+Space` (macOS) | Show or hide |
| `Esc`, focus loss | Hide |
| `Up` / `Down` | Move the selection; it does not wrap |
| `Enter`, click | Launch as the signed-in user |
| `Ctrl+Enter` | Launch with the current process token |
| Shield | Run as administrator (unsupported on macOS; packaged apps report that elevation is unavailable) |
| `Ctrl+Shift+E`, folder button | Reveal the target in the file manager |

Local files:

| Platform | Path | Contents |
| --- | --- | --- |
| Windows | `%ProgramData%\LunaSeek\custom-apps.json` | Custom apps. A legacy `%LOCALAPPDATA%\LunaSeek\custom-apps.json` is copied once if the new file is missing |
| Windows | `%LOCALAPPDATA%\LunaSeek\config.toml` | Hotkey, theme, maximum results, autostart. Created on first run in the signed-in user's profile; restart LunaSeek after editing |
| Windows | `%LOCALAPPDATA%\LunaSeek\launches.txt` | Successful launches, one `milliseconds<TAB>app id` per line, kept for 30 days |
| macOS | `~/Library/Application Support/LunaSeek/custom-apps.json` | Custom apps |
| macOS | `~/Library/Caches/LunaSeek/applications-v1.json` | App index cache |
| Linux | `$XDG_DATA_HOME/lunaseek/custom-apps.json` (default `~/.local/share/lunaseek/`) | Custom apps |

Tests:

```powershell
cargo test --workspace
```

Unit tests do not depend on which programs are installed. The end-to-end suite drives the real executable in Windows Sandbox, both as the signed-in user and as a different administrator. Run it before a release; GitHub runners cannot:

```powershell
.\tests\sandbox\run.ps1
.\tests\sandbox\run.ps1 -Baseline v1.0.2   # also prove the cases fail on an old release
```

On macOS, also run `cargo test -p lunaseek --test macos-window`.

## Privacy

LunaSeek does not collect telemetry, analytics, crash reports, or account data, and it does not sync anything. The program opens no network connection. Search, ranking, and launch history stay on the machine.

What it reads locally, and does not send anywhere:

- Installed-app metadata already on the system: Windows Start Menu shortcuts and packaged-app manifests, or macOS `.app` bundles in the standard application directories.
- On Windows, existing UserAssist and feature-usage counts, used only to rank results.
- The local files listed above: custom apps, LunaSeek's own launch log, and the macOS index cache.

Icons are decoded into process memory and are not written to disk. Elevation happens only when you use the shield button. Closing the search window hides it; it does not upload a session.

## License

LunaSeek's own source is released under the [MIT License](LICENSE). Copyright (c) 2026 Tian, Kevin (Jie).

The user interface is built with [Slint](https://slint.dev). Slint is not MIT. This desktop application uses it under the [Slint Royalty-free Desktop, Mobile, and Web Applications License, version 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md). That license covers a normal desktop program at no cost and requires this attribution. It does not cover embedded systems. Other dependencies keep their own licenses.

[![Made with Slint](https://github.com/slint-ui/slint/raw/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

Scope and tradeoffs are in [docs/需求规格.md](docs/需求规格.md), [docs/技术设计.md](docs/技术设计.md), and [docs/p0-验证.md](docs/p0-验证.md).

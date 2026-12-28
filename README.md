# CopyVault v3

Ultra-fast, lightweight clipboard manager for Windows — rewritten in **Rust + Windows WebView2**.

| Metric | v2 (Python + PySide6) | v3 (Rust + WebView2) |
|--------|-----------------------|----------------------|
| **Single `.exe` size** | 58.13 MB | **1.86 MB** (96.8% smaller, 31× reduction) |
| **Cold startup** | ~2s PyInstaller unpack | Instant (native binary) |
| **UI** | Basic Qt list dialog | Raycast-style split-pane command palette with live rich previews |
| **Image paste** | Thumbnail only (no paste) | Full PNG capture & real `CF_DIB` clipboard restore |
| **Encryption** | Python `cryptography` | Native Windows DPAPI (`CryptProtectData`) |

## Quick Start

1. Run `dist\CopyVault.exe` — it starts in the system tray automatically (single-instance).
2. Press **`Ctrl+Shift+V`** (or click the tray icon) to open CopyVault.
   - If your old config had `Win+V` and Windows Clipboard History owns `Win+V`, CopyVault automatically falls back to `Ctrl+Shift+V` and shows a banner so you can pick any shortcut.
3. Press **`Ctrl+1`–`9`** for instant quick-paste, or **`Enter`** to paste the selected clip (`Shift+Enter` for trimmed plain text).

## Build From Source

Requires Rust (`x86_64-pc-windows-msvc`) and MSVC Build Tools. WebView2 is built into Windows 11.

```powershell
cd copyvault
.\build.ps1
```

Outputs `dist\CopyVault.exe` (~1.86 MB, stripped, LTO, single-file with embedded UI & icon).

## Features

- **Raycast-style split-pane UI** with Windows 11 rounded corners, live OS dark/light theme sync, Windows accent color, plus `Obsidian`, `OLED`, and `Daylight` themes
- **Smart category tabs** with live counts: `All`, `Pinned`, `Text`, `Code`, `JSON`, `Links`, `Colors`, `Images`, `Files`, `Secrets`
- **Rich live previews**:
  - **Code & Commands**: syntax tinting + wrap toggle
  - **JSON**: syntax highlighting + instant **Pretty / Minify** toggle
  - **Colors** (`#hex`, `rgb()`, `hsl()`): live color swatch hero + click-to-copy **HEX / RGB / HSL** cards
  - **Images**: checkered alpha canvas preview with dimensions & size + real `CF_DIB` paste
  - **URLs**: link card with **Open in Browser**
  - **Files**: per-file `Exists` / `Missing` check + **Reveal in Explorer**
  - **Secrets**: detects API keys (`sk_live_`, `sk-`, `ghp_`, `AKIA`, `AIza`, `xoxb-`), JWTs, private keys, `password=`, SSNs, cards, and emails — **blurred in UI by default** with a Reveal toggle
- **Actions & Transforms Palette (`Ctrl+K`)**:
  - Paste, Paste Plain, Copy Only, Add/Remove Stack, Pin, Edit, Delete
  - Transforms: `UPPERCASE`, `lowercase`, `Title Case`, `Single Line`, Pretty/Minify JSON, URL Encode/Decode, Base64 Encode/Decode, Color HEX/RGB/HSL
- **Paste Stack (FIFO Queue)** (`Ctrl+S`): queue multiple clips and paste them sequentially one by one
- **Inline Snippet Editor** (`Ctrl+E`): edit clip content and category directly
- **Smart deduplication**: copying an existing item bumps it to the top instead of duplicating
- **Pause / Resume Capture** from header or tray menu
- **Ignored apps list**: skip password managers (`keepass`, `1password`, `bitwarden`, `lastpass`, or custom)
- **Interactive Hotkey Recorder** in Settings with live conflict detection & fallback
- **Optional DPAPI encryption** (native Windows user-bound encryption at rest)
- **Optional local Ollama AI tagging** (runs asynchronously via raw HTTP — zero bloat)
- **Database stats, Export JSON, Clear Unpinned / All**
- **Seamless v2 migration**: automatically reads and upgrades existing `%APPDATA%\CopyVault\clipboard.db` and `config.json`

## Keyboard Shortcuts

| Key | Action |
|-----|--------|
| `↑` / `↓` | Navigate clips |
| `Enter` | Paste selected clip |
| `Shift+Enter` | Paste trimmed plain text |
| `Ctrl+1`–`9` | Quick-paste top 9 visible items |
| `Ctrl+K` | Open Actions & Transforms palette |
| `Ctrl+P` | Pin / Unpin |
| `Ctrl+S` | Add / Remove from Paste Stack |
| `Ctrl+E` | Edit text clip |
| `Ctrl+Shift+C` | Copy to clipboard without pasting |
| `Tab` / `Shift+Tab` | Cycle category tabs |
| `Delete` | Delete clip |
| `Esc` | Close modal/settings or hide popup |

## Project Layout

```text
copyvault/
  Cargo.toml          # Rust dependencies & size-optimized release profile
  build.rs            # Embeds resources/icon.ico + PerMonitorV2 DPI manifest
  src/
    main.rs           # tao + wry window, IPC bridge, event routing
    win32.rs          # Clipboard listener, CF_DIB/HDROP/text, hotkey, SendInput, tray, DWM
    db.rs             # SQLite (rusqlite bundled) with v2 migration, dedup, fuzzy search
    config.rs         # %APPDATA%\CopyVault config, startup registry, theme/accent
    classifier.rs     # Smart tagging, secret redaction, optional Ollama HTTP
    dpapi.rs          # Native Windows DPAPI encryption + base64 codec
  ui/
    index.html        # Embedded Raycast-style single-file frontend
  resources/icon.ico  # App & tray icon
  build.ps1           # One-command release build script
  dist/CopyVault.exe  # Built 1.86 MB standalone executable
  legacy_python/      # Backup of the previous Python/PySide6 v2 source
```

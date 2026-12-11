# ClipOxide

[![CI](https://github.com/devDocs404/ClipOxide/actions/workflows/ci.yml/badge.svg)](https://github.com/devDocs404/ClipOxide/actions/workflows/ci.yml)
[![Release](https://github.com/devDocs404/ClipOxide/actions/workflows/release.yml/badge.svg)](https://github.com/devDocs404/ClipOxide/actions/workflows/release.yml)

An ultra-fast, lightweight, native Windows 10/11 clipboard optimizer written in Rust — inspired by [Clop](https://lowtechguys.com/clop/).

Take a screenshot with `Win + Shift + S` or `PrintScreen`, or copy a large block of text with `Ctrl + C`: **ClipOxide** intercepts the clipboard event natively with zero polling, optimizes the payload in the background, and updates the clipboard so `Ctrl + V` immediately pastes the smaller image or `@file` reference.

---

## Download

Grab the latest standalone Windows executable directly from GitHub Releases (no installer or runtime required):

- **Direct Download**: [`ClipOxide-windows-x86_64.exe`](https://github.com/devDocs404/ClipOxide/releases/latest/download/ClipOxide-windows-x86_64.exe)
- **All Releases & Checksums**: [GitHub Releases](https://github.com/devDocs404/ClipOxide/releases/latest)

---

## Features

- **Zero-Polling Clipboard Hook**: Uses a hidden Win32 `HWND_MESSAGE` window with `AddClipboardFormatListener` (`WM_CLIPBOARDUPDATE`) for ~0% idle CPU.
- **Fast Image Optimization & Downscaling**:
  - Encodes to **WebP**, **JPEG**, or lossless **PNG** (`oxipng` + `jpeg-encoder` + `webp`).
  - SIMD-accelerated `Lanczos3` downscaling by percentage or max dimension (`fast_image_resize`), never upscaling.
  - **Alpha-Safe JPEG Fallback**: Automatically falls back to PNG when transparency (`alpha < 255`) is present.
  - **Hybrid Clipboard Output**: Writes `CF_HDROP` for WebP/JPEG (preserving exact compressed bytes in browsers, Discord, Slack, Explorer) and `CF_HDROP` + `"PNG"` format for PNGs.
- **Large Text → `@file` (Antigravity Workflow)**:
  - Automatically saves huge copied text blocks (configurable char/line threshold, default `1500` chars or `30` lines) into `<project>\.clipoxide\clip_<timestamp>.txt` (pruned to the newest 20 files).
  - Replaces the clipboard with `@.clipoxide/clip_<timestamp>.txt` for instant pasting into AI coding assistants.
  - Supports native folder selection, 1-click **Recent Folders** switching in the system tray, and optional Antigravity window-title auto-matching.
- **Modern Windows 11/12 Fluent UI & Non-Focus-Stealing Badge**:
  - Dark-mode Fluent Settings window with DWM rounded corners and Mica backdrop, plus a 2-tab layout (`Images` | `Text -> @file`).
  - Floating corner badge (`WS_EX_NOACTIVATE`) showing savings (`-XX%`) and a **1-click Undo** button without stealing focus before `Ctrl + V`.
- **Potato-PC Friendly Footprint**:
  - Compiles to a single ~2.5 MB native executable with no Electron or WebView runtime.
  - Spills undo backups to `%TEMP%\ClipOxide\_backup\` and trims the process working set (`K32EmptyWorkingSet`) when idle.

---

## Privacy & Security

- **100% Local & Offline**: No telemetry, no network calls, and no cloud uploads.
- **Password Manager Protection**: Respects Windows' standard `ExcludeClipboardContentFromMonitorProcessing` clipboard format so secrets copied from password managers are ignored and never written to disk.
- **Local Git Safety**: When saving `.clipoxide/clip_*.txt` inside a Git repository, ClipOxide automatically appends `.clipoxide/` to `.git/info/exclude` (local-only) to help prevent accidental commits of pasted logs.
- **DIB Header Safety Limits**: Rejects malformed clipboard bitmaps exceeding `16,384 × 16,384` or `100,000,000` pixels to guard against OOM allocations.

---

## Building from Source

### Prerequisites
- Windows 10 or Windows 11 (`x86_64-pc-windows-msvc`)
- [Rust toolchain](https://rustup.rs/) with MSVC C++ Build Tools (Visual Studio Build Tools / `cl.exe` + Windows SDK `rc.exe`)

> **Note**: [`.cargo/config.toml`](.cargo/config.toml) sets `CFLAGS = "/std:c11"` so `libdeflate-sys` compiles cleanly on recent MSVC toolchains.

### Run Tests & Static Analysis
```powershell
cargo test
cargo clippy --all-targets
```

### Build Release Executable
```powershell
cargo build --release
```
The compiled standalone executable is written to `target\release\clipoxide.exe`.

### Creating a New Automated Release
Pushing any `v*` tag automatically runs tests, builds the release binary, generates a `.sha256` checksum, and publishes `ClipOxide-windows-x86_64.exe` to GitHub Releases:
```powershell
git tag v0.1.0
git push origin v0.1.0
```

---

## Usage & Configuration

1. Run `target\release\clipoxide.exe` (single-instance guarded).
2. Right-click the **ClipOxide** icon in the Windows System Tray to:
   - Pause/Resume Image Optimization
   - Toggle `Text -> @file (Antigravity)`
   - Switch formats (`WebP` / `JPEG` / `PNG`) or select an Antigravity project folder
   - **Restore Original** (undoes the last optimization)
   - **Open Output Folder** (`%TEMP%\ClipOxide`)
   - Open **Settings...** (includes optional **Start with Windows** via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`)
3. Configuration is stored at `%APPDATA%\ClipOxide\config.toml`.

---

## Project Structure

| File | Responsibility |
| :--- | :--- |
| `src/main.rs` | Single-instance guard, `HWND_MESSAGE` clipboard hook, worker thread, working-set trimming |
| `src/clipboard.rs` | Win32 `PNG`/`CF_DIBV5`/`CF_DIB`/`CF_HDROP`/`CF_UNICODETEXT` I/O, exclusion checks, disk-spilled undo |
| `src/dib.rs` | Pure-Rust `CF_DIB`/`CF_DIBV5` decoder (24/32-bit `BI_RGB` & `BI_BITFIELDS`, zero-alpha normalization) |
| `src/optimizer.rs` | `fast_image_resize` + WebP/JPEG/PNG encoders, alpha fallback, size guardrail |
| `src/text_handler.rs` | Large text threshold detection, `.clipoxide/` file writer & pruner, `.git/info/exclude`, folder picker |
| `src/badge.rs` | Double-buffered `WS_EX_NOACTIVATE` floating corner badge with **Undo** button |
| `src/settings_ui.rs` | Custom double-buffered Windows 11/12 Fluent dark Settings window |
| `src/tray.rs` | System tray icon and menu controller (`tray-icon`) |
| `src/config.rs` | TOML config persistence & Windows startup registry sync |
| `build.rs` | Procedural multi-size `.ico` generator & Windows resource embedding (`winresource`) |

---

## License

Licensed under the [MIT License](LICENSE).

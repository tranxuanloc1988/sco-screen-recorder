# SCO Screen Recorder

Free, open-source screen recorder for **Windows** and **macOS** — native
Rust engine, no Electron, no FFmpeg.

![SCO Screen Recorder V3 — main window](screenshots/sco-main.png)
![REC toolbar — floats over the taskbar](screenshots/sco-toolbar.png)

| Platform | Source | Download |
|---|---|---|
| Windows 10/11 (x64) | [`windows/`](windows/) | [Releases](../../releases) — setup.exe / portable zip / MSIX |
| macOS | [`macos/`](macos/) | build from source — `macos/scripts/package-dmg.sh` |

## Features

- Full-screen / window / region capture, webcam overlay (PiP), mic + system audio
- H.264 encoding (hardware MFT when available, software fallback for low-end machines)
- Floating REC toolbar, auto-complete (split by time or file size), pause/resume
- Crash-safe recording (fragmented MP4 while writing, publish on stop) + built-in
  file repair (`recorder-cli --repair` / "Sửa" button) — Bandicam bdfix-style
- Instant stop & save — validation is a memory-mapped fMP4 metadata scan
- Minimize-to-tray, global hotkeys, English + Vietnamese UI
- **Free for everyone — no license, no activation, no account**

## Build

- Windows: `cd windows && cargo build --release -p sco-gui -p recorder-cli`
  (installer: `windows/scripts/installer.iss` via Inno Setup 6)
- macOS: `cd macos` — see `macos/README.md` and `macos/scripts/build-intel.sh`

## License

MIT — see [LICENSE](LICENSE). Use it, fork it, ship it.

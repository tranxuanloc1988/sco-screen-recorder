# SCO Screen Recorder V3

Rust-native Windows screen recorder. One recording engine, adaptive
backends. Dedicated GPU optional, never mandatory.

- Target users: office staff, hotel front desk, teachers, trainers.
- Minimum target: Windows 10/11 x64, 4 GB RAM, integrated GPU, no dGPU.
- No Tauri/WebView2/Node.js/FFmpeg — pure Rust + Windows APIs.

Status: **Phase 0** — foundation, hardware probe, GUI spike.
See `docs/V3_MASTER_PLAN.md` and `AGENTS.md`.

## Quick use

    recorder-cli --profile auto --duration 60 --out rec.mp4 --report rec.txt
    recorder-cli --list-monitors

`auto` resolves cached hardware capabilities (7d TTL, `--reprobe` to
refresh) and picks a verified backend combo. Run with no args for the
full profile list.

F1 capture targets: `--window HWND|title` (WGC, `--list-windows`),
`--region X,Y,W,H` (source px crop, compositor-level). Window closed →
safe ERROR stop (no auto-switch). DPI: physical pixels end-to-end.

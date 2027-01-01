# Feature Matrix — Windows V3 → macOS Intel

Source of truth: `sco-screen-recorder-v3` crate inventory (2026-12-26).
Status marks the macOS implementation state: `NOT STARTED` →
`IMPLEMENTED` → `SPIKE VERIFIED` → `RUNTIME VERIFIED` → `OWNER ACCEPTED`.

## A. Capture

| V3 (Windows)                     | Mechanism                    | macOS backend                          | Min OS | Status      |
|----------------------------------|------------------------------|----------------------------------------|--------|-------------|
| Full display capture             | WGC / GDI BitBlt             | ScreenCaptureKit `SCDisplay`           | 12.3   | NOT STARTED |
| Window capture (`--window`)      | WGC window item              | ScreenCaptureKit `SCWindow`            | 12.3   | NOT STARTED |
| Region capture (`--region`)      | compositor crop              | `SCContentFilter` source rect + crop   | 12.3   | NOT STARTED |
| Multi-monitor (`--monitor`)      | `\.\DISPLAYn`               | `SCShareableContent.displays`          | 12.3   | NOT STARTED |
| Cursor in frame (`--cursor`)     | WGC flag / GDI DrawIconEx    | `SCStreamConfiguration.showsMousePointer` | 12.3 | NOT STARTED |
| Mouse FX (halo, click ripple)    | compositor-drawn cursor      | Metal overlay pass                     | 12.3   | NOT STARTED |
| Capture fallback chain           | WGC → GDI                    | none needed (SCK only; 12.0–12.2 = AVCaptureScreenInput fallback, optional) | — | NOT STARTED |

## B. Audio

| V3                              | Mechanism                    | macOS backend                              | Status      |
|---------------------------------|------------------------------|--------------------------------------------|-------------|
| Mic recording (`--mic`)         | WASAPI capture endpoint      | AVCaptureSession / CoreAudio               | NOT STARTED |
| Mic device select               | endpoint id                  | AVCaptureDevice selection                  | NOT STARTED |
| System audio (`--system-audio`) | WASAPI loopback              | ScreenCaptureKit audio — **macOS 13+ only** | NOT STARTED |
| System audio device select      | render endpoint id           | n/a (SCK captures whole system mix)        | NOT STARTED |
| Per-source volume               | linear gain 1.0 = unity      | AudioUnit mix / sample gain                | NOT STARTED |
| Backup mic → `.mic2.m4a`        | second endpoint, AAC sidecar | second AVCapture input + AVAssetWriter AAC | NOT STARTED |
| A/V sync (no drift)             | shared media clock t0        | CMSampleBuffer PTS on host clock           | NOT STARTED |

**Rule:** system audio UI is disabled on macOS 12.x — no backend claim
until verified (per owner decision).

## C. Camera

| V3                              | Mechanism                    | macOS backend                | Status      |
|---------------------------------|------------------------------|------------------------------|-------------|
| Webcam overlay (`--cam`)        | Media Foundation             | AVCaptureSession             | NOT STARTED |
| Overlay shape/pos/size/margin   | compositor rect presets      | Metal overlay geometry       | NOT STARTED |
| Corner radius, border, mirror   | compositor draw params       | Metal pipeline params        | NOT STARTED |
| Warm camera handoff (preview→record, skip ~19 s USB negotiate) | adopted feed | keep AVCaptureSession alive across state change | NOT STARTED |
| Device presence fast check      | MF enum                      | AVCaptureDevice.default / discovery | NOT STARTED |

## D. Compositor

| V3                              | macOS backend                       | Status      |
|---------------------------------|-------------------------------------|-------------|
| CPU path (tier-1)               | Core Image / vImage CPU path        | NOT STARTED |
| GPU path (D3D11)                | Metal                               | NOT STARTED |
| Camera overlay draw             | Metal                               | NOT STARTED |
| Branding banners (header/footer, ReserveSpace vs Overlay layout, opacity, aspect, halign) | Metal + Core Image | NOT STARTED |
| Crop / scale to output dims     | Metal transform                     | NOT STARTED |

## E. Encoder / Output

| V3                              | macOS backend                       | Status      |
|---------------------------------|-------------------------------------|-------------|
| H.264 SW (tier-1)               | VideoToolbox SW session             | NOT STARTED |
| H.264 HW                        | VideoToolbox HW (Intel QuickSync)   | NOT STARTED |
| HEVC                            | VideoToolbox HEVC (HW on supported) | NOT STARTED |
| Bitrate / fps / dims control    | VTSession properties                | NOT STARTED |
| MP4 output                      | AVAssetWriter (.mp4)                | NOT STARTED |
| MOV output                      | AVAssetWriter (.mov)                | NOT STARTED |
| `.part.mp4` → finalize rename   | same contract                       | NOT STARTED |
| Repair (`--repair`)             | moov-less mp4 re-box — new impl     | NOT STARTED |
| `.mic2.m4a` sidecar             | AVAssetWriter AAC                   | NOT STARTED |

## F. Session / App

| V3                              | macOS equivalent                    | Status      |
|---------------------------------|-------------------------------------|-------------|
| start/stop/pause/resume         | session state machine (Rust core)   | NOT STARTED |
| PREPARING readiness gate        | same (devices init before t0)       | NOT STARTED |
| Countdown before record         | same                                | NOT STARTED |
| Profiles (540p15, 720p20, …)    | same profile table, macOS backends  | NOT STARTED |
| `auto` profile via hw probe     | sysctl-based tier detect (CPU/iGPU) | NOT STARTED |
| Fault-injection matrix          | same enum, wired per backend        | NOT STARTED |
| Latency stats + metrics CSV     | same                                | NOT STARTED |
| Crash recovery (.part finalize) | same semantics                      | NOT STARTED |
| GUI (egui 9.5k LOC)             | SwiftUI (new)                       | NOT STARTED |
| System tray                     | NSStatusItem menu bar               | NOT STARTED |
| Settings + i18n                 | SwiftUI settings + .strings         | NOT STARTED |
| License client                  | port crate (HTTP, platform-free)    | NOT STARTED |
| CLI (--list-*, --profile, --repair) | same flags on same config struct | NOT STARTED |

## Reuse candidates (platform-free Rust from V3)

- `recording-profiles` — table shape; backend enums get macOS variants.
- `sco-log` — logging spine, no OS deps.
- `license-client` — HTTP client, no OS deps (verify).
- Session state machine shape + SessionConfig/SessionExtras fields —
  re-created in `sco-core` with macOS types where Windows types appear
  (`HWND` → `SCWindow` id; endpoint id strings stay strings).
- `recovery`/`mic2out` concepts — re-implemented on AVAssetWriter.

## Deliberately NOT ported

- `d3d11-core`, `compositor-d3d11`, `capture-wgc`, `capture-screen`
  (GDI), `capture-camera` (MF), `capture-audio` (WASAPI),
  `media-encoder` (MFT), `hardware-probe` (Windows counters),
  `spike-*`, `sco-gui` (egui) — platform internals, replaced per matrix.

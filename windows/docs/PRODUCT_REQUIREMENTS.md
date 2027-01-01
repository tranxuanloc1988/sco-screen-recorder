# PRODUCT_REQUIREMENTS — SCO Screen Recorder V3 (product phase)

Source: OWNER DIRECTIVE "FEATURE FIRST & ACCELERATED PRODUCT DELIVERY".
Primary deliverable: **a functional, usable Windows screen recorder app
as soon as possible**. Rust native, unified recording engine, no
FFmpeg/Tauri/WebView2/Node/external subprocess.

## Milestone status

- **Recording readiness gate — RUNTIME VERIFIED** (P0 fix). RECORDING
  no longer starts until every enabled source is live: screen probe
  frame + camera streaming + audio packets + encoder init must all
  report ready before t0 is armed (PREPARING status lists what is
  pending). Verified on this machine: screen-only, +mic, +system
  audio, fast cam (gate held 2.4s), slow-negotiate cam vid_0c45
  (gate held 16s — was the "~19s missing webcam" bug), 30s combo
  cam+mic+system — all outputs start at pts=0 with overlay visible
  at frame 0 and A/V durations within 4ms. Also fixed a latent
  `queued`-counter send/recv race that could panic debug builds
  (KNOWN_ISSUES #19/#20).
- **F1 — RUNTIME VERIFIED** @ `4352539` (manual override `ecb6081`,
  target-loss safe finalize `0229181`). Verified: multi-res manual
  override 1280x720@30 confirmed in output mp4; region crop accuracy
  (visual frame check); window-closed → stop within 1s, partial output
  finalized valid, no auto-switch. Known issues: GDI crop path does not
  track window move/resize mid-session (WGC path does); overload=true
  on ultra-low software ladder at high fps (dup frames fill CFR grid —
  timeline correct, flagged in diagnostics).
- **1.0.0 — OWNER ACCEPTED / OFFICIAL RELEASE** (2026-12-11). Owner
  accepted the current build after hands-on testing: floating toolbar,
  branding banners, mouse effects, backup mic (.mic2.m4a), camera
  preview, stop latency. Shipped as Inno Setup installer
  (`dist/sco-screen-recorder-v3-1.0.0-win64-setup.exe`, non-admin,
  `%LOCALAPPDATA%\Programs`) + portable zip
  (`-win64-portable.zip`). Version stamped 1.0.0 in both binaries'
  Cargo.tomls; VERSIONINFO resource embedded via embed-resource.
- **F6 — OWNER ACCEPTED** (was INTERNAL ALPHA READY @ `c4545bc`,
  embed-resource version info 0.6.0-alpha.1, portable zip 2.9MB,
  scripts/package-alpha.ps1 repeatable, CHANGELOG.md +
  KNOWN_ISSUES.md). Official installer added via
  `scripts/installer.iss` (Inno Setup 6, PrivilegesRequired=lowest) —
  supersedes `install.cmd` as the primary install path.
- **F5 — OWNER ACCEPTED** (was IMPLEMENTED @ `c22f59e`). Settings
  persist (LOCALAPPDATA JSON), Win32 tray (Shell_NotifyIconW on hotkey
  pump), history panel +open-folder, floating toolbar viewport,
  VI/EN i18n, UI lock while recording. Engine path already
  runtime-verified; interactive tray/toolbar smoke verified by the
  owner on a real desktop (accepted).
- **F4 — RUNTIME VERIFIED** @ `46bbcc2`. Pause/resume = compressed
  media clock (media = qpc − t0 − paused_total); capture+audio both
  freeze, paused span excluded from output, ts monotonic. Countdown,
  global hotkeys (Ctrl+Alt+R/P), --no-cursor (WGC native). Verified:
  6s run w/ 2s pause → media 4066ms gate PASS; A/V drift gate PASS.
  Floating toolbar → F5.
- **F3 — RUNTIME VERIFIED** @ `f7a1fc3`. capture-camera (MF Source
  Reader), threaded latest-frame feed, CPU overlay into compositor
  (draw_overlay aspect-fit/clipped), CLI --camera/--cam-x/y/w/h/
  --list-cameras, GUI checkbox+device+position. Verified on 2 real USB
  cameras; GPU sessions report gpu_input_path=cpu-buffer honestly.
  Known: webcam PiP freezes on static screen under WGC event-driven
  capture (needs camera-freshness trigger — follow-up).
  Upgrade (overlay shapes + live preview): `CameraOverlayConfig`
  (5 shapes incl. center-cropped 1:1, 9-anchor grid + custom, size %,
  margin, radius, border ring, mirror), cached mask LUT, floating
  egui preview viewport excluded from capture; runtime-verified on
  real cams (see CHANGELOG Unreleased).
- **F2 — RUNTIME VERIFIED** @ `d5745ac`. Mic+system mux, A/V end drift
  gate 150ms, monotonic ts validated in output mp4.

## Feature groups (approved scope, milestone order)

### F1 Screen recording
- Full-screen recording (multi-monitor), monitor selection — engine done (WGC/GDI).
- Window recording — pick an HWND, capture that window only.
- Region recording — drag-select rect on a monitor.
- Resolution / FPS / quality settings — profiles + manual override
  (`--profile auto` resolution logic exists; GUI exposes profile picker).

### F2 Audio
- Microphone capture (WASAPI), system audio loopback (WASAPI loopback).
- Device selection, per-source enable/disable, volume/mix.
- **A/V synchronization** — audio on the session QPC clock, muxer keeps
  A/V streams interleaved; correct timeline is a hard rule.

### F3 Webcam
- Camera selection (MF enum), live preview, overlay into composition
  (position + size), enable/disable.

### F4 Recording controls
- Start / pause / resume / stop, recording timer, countdown.
- Global hotkeys, floating recording toolbar, cursor visibility/effects.
- Pause/resume = engine-level slot freeze — timeline must not emit
  phantom media for the paused span (design before coding).

### F5 Production GUI
- Native Windows app; main recording interface; settings; device
  selection; profiles; output folder; recording history; open folder;
  **Vietnamese + English**; system tray; error/status surface.
- **One framework only** — pick after short parity spike (egui vs
  Win32-native; spike crates exist). No dual-framework maintenance.

### F6 Package
- Windows executable + portable zip + installer (Inno Setup — no
  external runtime deps), version info, CHANGELOG, KNOWN_ISSUES.
- 1.0.0 = first official owner-accepted release.

## Engineering invariants (carried from Phase 0)

Unified engine · CPU compatibility mandatory, dGPU optional · bounded
queues · deterministic cleanup · no silent fallback/downgrade · no
unfinalized-file publication · no CMD popup (GUI subsystem).
Recording integrity > development speed.

## Reporting

Milestone reports only: Phase-0 closure → screen ready → audio ready →
webcam ready → controls ready → GUI ready → Alpha ready. Owner decision
needed only for architecture change, real blocker, scope change, or
public-release prep.

# AGENTS.md — SCO Screen Recorder macOS (Intel)

Native macOS screen recorder. **Separate app from Windows V3** — V3
stays untouched at `../sco-screen-recorder-v3`.

## Hard rules (carried from V3, adapted)

- ONE recording engine — adaptive backends per component
  (capture / compositor / encoder), never two engines, never silent
  fallback. Backend selection logged + visible in diagnostics.
- Hardware tiers (measured, not name-based):
  - Tier 1: weak CPU/iGPU, SW encode, 720p 15–30fps
  - Tier 2: HW VideoToolbox (Intel QuickSync), 1080p30
  - Tier 3: strong GPU, 1080p–4K 30–60fps
- NO FFmpeg runtime/fallback, NO external recording subprocess,
  NO mechanical D3D11/WGC/MFT → Apple API rename ports. Real macOS
  backends only.
- Dedicated GPU optional, never mandatory.
- Deployment target: **macOS 12.3** (ScreenCaptureKit floor).
- System audio = ScreenCaptureKit audio → **macOS 13+ only**. UI
  disables it on 12.x; never claim it works on 12 without a verified
  backend.

## Reuse vs rebuild (per docs/feature-matrix.md)

- Reuse (platform-free): session state machine shape, profile table,
  config fields, `.part.mp4` finalize contract, `.mic2.m4a` sidecar,
  fault-injection enum, repair semantics, license-client approach.
- Rebuild (native): capture (SCK), mic/camera (AVFoundation), system
  audio (SCK 13+), compositor (Metal / Core Image), encoder
  (VideoToolbox + AVAssetWriter), UI (SwiftUI).

## FFI ownership rules

- Session handles are opaque Rust-owned pointers; `sco_session_free`
  exactly once.
- Media callbacks fire on engine threads — hop to a Swift queue before
  AppKit/SwiftUI.
- Never pass Swift/Metal objects into Rust without a lifetime wrapper;
  Metal textures cross as opaque u64 handles valid for the call only.
- Strings cross as borrowed `*const c_char` valid for the call.
- All recording work off the main thread.

## Acceptance states (same as V3)

`NOT STARTED` → `IMPLEMENTED` → `SPIKE VERIFIED` → `RUNTIME VERIFIED` →
`OWNER ACCEPTED` · `BLOCKED`

Never report DONE without runtime evidence on the target hardware
class (Intel Mac).

## Stack

Rust 1.95+ engine (`crates/`, `sco-ffi` staticlib) + SwiftUI app
(`app/SCORecorder`, SPM executable — no .xcodeproj) + native bridges
(`platform/macos/NativeBridge`). Build/sign/notarize via `scripts/`
on the signing Mac (loctran@192.168.1.174, macOS 14.8.10, Xcode 15.4,
Developer ID + notary key already provisioned — see
`scohos-macos-sign` skill for the credential inventory).

## Phases

P0 feature matrix (done) → P1 scaffold+build → P2 capture engine →
P3 audio+camera → P4 compositor+encoder+UI → P5 test+release
(dmg, Developer ID, notarized). No phase skip without gate evidence.

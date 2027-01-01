# SCO Screen Recorder — macOS (Intel)

Native macOS screen recorder, built alongside (not from) the Windows
V3 project. Rust recording engine + SwiftUI app + Apple-native
backends (ScreenCaptureKit, AVFoundation, Metal, VideoToolbox).

- Target: x86_64, macOS 12.3+
- Output: `SCO Screen Recorder.app` + `SCO-Screen-Recorder-Intel.dmg`
- Signing: Developer ID + notarized (SCO VIETNAM)

Status: scaffold (P1). Feature plan: `docs/feature-matrix.md`.
Build: `scripts/build-intel.sh` on a Mac with Xcode + Rust.

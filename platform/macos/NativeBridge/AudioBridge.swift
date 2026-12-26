import AVFoundation

/// Mic capture (AVCaptureSession) + system audio (ScreenCaptureKit
/// audio, macOS 13+ only). Backup mic feeds a second writer, never
/// mixed into the video track — V3 .mic2.m4a parity.
final class AudioBridge {
    /// True on macOS 13+ — the UI disables system audio below this.
    static var systemAudioSupported: Bool {
        if #available(macOS 13.0, *) { return true }
        return false
    }

    // TODO(P3): AVCaptureSession mic input with host-clock PTS,
    // per-source gain, backup-mic sidecar stream.
}

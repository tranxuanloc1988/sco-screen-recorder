import AVFoundation

/// Webcam capture + warm-handoff: the same AVCaptureSession is kept
/// alive across preview→record transitions so the ~seconds USB
/// negotiate does not hold the PREPARING gate (V3 F5 parity).
final class CameraBridge: NSObject {
    // TODO(P3): AVCaptureSession, device discovery, warm session pool,
    // frames as CVPixelBuffer → Metal texture cache.
}

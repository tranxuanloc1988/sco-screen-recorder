import AVFoundation
import ScreenCaptureKit

/// TCC permission gate — camera, mic and screen recording all require
/// user grants. Screen capture has no request API; SCShareableContent
/// failing is the de-facto denial signal.
enum PermissionManager {
    static func requestMicrophone() async -> Bool {
        await AVCaptureDevice.requestAccess(for: .audio)
    }

    static func requestCamera() async -> Bool {
        await AVCaptureDevice.requestAccess(for: .video)
    }

    /// True when ScreenCaptureKit can enumerate content — i.e. Screen
    /// Recording permission already granted.
    @available(macOS 12.3, *)
    static func screenCaptureAuthorized() async -> Bool {
        do {
            _ = try await SCShareableContent.excludingDesktopWindows(
                false, onScreenWindowsOnly: true)
            return true
        } catch {
            return false
        }
    }
}

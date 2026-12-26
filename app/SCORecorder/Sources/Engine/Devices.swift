import AVFoundation
import ScreenCaptureKit
import CoreGraphics

/// Device/source enumeration for pickers + CLI parity (`--list-*`).
enum Devices {

    struct DisplayItem: Identifiable, Hashable {
        let id: CGDirectDisplayID
        let title: String
        let width: Int
        let height: Int
        let isMain: Bool
    }

    struct WindowItem: Identifiable, Hashable {
        let id: CGWindowID
        let title: String
        let app: String
    }

    static func displays() async throws -> [DisplayItem] {
        let content = try await SCShareableContent.excludingDesktopWindows(
            false, onScreenWindowsOnly: true)
        return content.displays.map { d in
            DisplayItem(
                id: d.displayID,
                title: "Display \(d.displayID) — \(d.width)×\(d.height)",
                width: Int(d.width), height: Int(d.height),
                isMain: d.displayID == CGMainDisplayID())
        }
    }

    static func windows() async throws -> [WindowItem] {
        let content = try await SCShareableContent.excludingDesktopWindows(
            false, onScreenWindowsOnly: true)
        return content.windows.compactMap { w in
            let t = w.title ?? ""
            let app = w.owningApplication?.applicationName ?? ""
            guard !t.isEmpty || !app.isEmpty else { return nil }
            return WindowItem(id: w.windowID, title: t, app: app)
        }
    }

    static func microphones() -> [AVCaptureDevice] {
        AVCaptureDevice.DiscoverySession(
            deviceTypes: [.builtInMicrophone, .externalUnknown],
            mediaType: .audio, position: .unspecified
        ).devices
    }

    static func cameras() -> [AVCaptureDevice] {
        AVCaptureDevice.DiscoverySession(
            deviceTypes: [.externalUnknown, .builtInWideAngleCamera],
            mediaType: .video, position: .unspecified
        ).devices
    }

    /// Coarse hardware tier for `auto` profile: 0 weak, 1 normal,
    /// 2 strong. Heuristic on Intel: cores + RAM.
    static func hardwareTier() -> UInt8 {
        let cores = ProcessInfo.processInfo.processorCount
        let ram = ProcessInfo.processInfo.physicalMemory
        if cores >= 8 && ram >= 16 << 30 { return 2 }
        if cores >= 4 && ram >= 8 << 30 { return 1 }
        return 0
    }
}

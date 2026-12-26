import SwiftUI

/// SCO Screen Recorder — macOS Intel.
/// UI shell; the recording session lives in the Rust engine and is
/// reached through `EngineBridge` (see Engine/).
@main
struct SCORecorderApp: App {
    @StateObject private var model = RecordingViewModel()
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        WindowGroup("SCO Screen Recorder") {
            ContentView()
                .environmentObject(model)
                .onAppear { delegate.model = model }
        }
        // MenuBarExtra requires macOS 13; a manual NSStatusItem tray is
        // on the backlog — window UI covers controls until then.
    }
}

/// Finalize any in-flight recording when the app exits — leaves a
/// valid .part file at worst, a completed .mp4 at best.
final class AppDelegate: NSObject, NSApplicationDelegate {
    weak var model: RecordingViewModel?

    /// Quick bar + status item keep the app alive without the main
    /// window — closing it must not quit the app.
    func applicationShouldTerminateAfterLastWindowClosed(
        _ sender: NSApplication) -> Bool { false }

    /// Headless smoke test: `--autotest <seconds>` records mic+camera
    /// then stops, writes /tmp/sco-autotest.json, exits.
    func applicationDidFinishLaunching(_ notification: Notification) {
        let args = CommandLine.arguments
        guard let i = args.firstIndex(of: "--autotest"),
              i + 1 < args.count,
              let secs = Double(args[i + 1]), secs > 0
        else { return }
        Task { @MainActor in
            var m = model
            for _ in 0..<50 where m == nil {
                try? await Task.sleep(nanoseconds: 100_000_000)
                m = model
            }
            guard let m else { NSApp.terminate(nil); return }
            await m.refreshDevices()
            m.micEnabled = true
            m.camEnabled = true
            m.start()
            try? await Task.sleep(
                nanoseconds: UInt64(secs * 1_000_000_000))
            m.stop()
            for _ in 0..<300 {
                if m.state == .done || m.state == .failed { break }
                try? await Task.sleep(nanoseconds: 200_000_000)
            }
            var rep: [String: Any] = [
                "state": m.state.rawValue,
                "status": m.statusLine,
                "stats": m.statsText,
                "history": m.history,
            ]
            if let e = m.lastError { rep["error"] = e }
            if let d = try? JSONSerialization.data(
                withJSONObject: rep, options: .prettyPrinted) {
                try? d.write(
                    to: URL(fileURLWithPath: "/tmp/sco-autotest.json"))
            }
            NSApp.terminate(nil)
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        model?.applicationWillTerminate()
    }
}

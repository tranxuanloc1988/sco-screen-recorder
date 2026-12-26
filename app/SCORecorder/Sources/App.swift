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
        .windowResizability(.contentSize)

        MenuBarExtra("SCO Recorder", systemImage: "record.circle") {
            TrayMenu()
                .environmentObject(model)
        }
        .menuBarExtraStyle(.menu)
    }
}

/// Finalize any in-flight recording when the app exits — leaves a
/// valid .part file at worst, a completed .mp4 at best.
final class AppDelegate: NSObject, NSApplicationDelegate {
    weak var model: RecordingViewModel?

    func applicationWillTerminate(_ notification: Notification) {
        model?.applicationWillTerminate()
    }
}

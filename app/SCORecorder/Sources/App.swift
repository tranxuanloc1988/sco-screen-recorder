import SwiftUI

/// SCO Screen Recorder — macOS Intel.
/// UI shell; the recording session lives in the Rust engine and is
/// reached through `EngineBridge` (see NativeBridge/).
@main
struct SCORecorderApp: App {
    @StateObject private var model = RecordingViewModel()

    var body: some Scene {
        WindowGroup("SCO Screen Recorder") {
            ContentView()
                .environmentObject(model)
        }
        .windowResizability(.contentSize)

        MenuBarExtra("SCO Recorder", systemImage: "record.circle") {
            TrayMenu()
                .environmentObject(model)
        }
        .menuBarExtraStyle(.menu)
    }
}

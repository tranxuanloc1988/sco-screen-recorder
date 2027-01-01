import SwiftUI

struct TrayMenu: View {
    @EnvironmentObject private var model: RecordingViewModel

    var body: some View {
        Button(model.canStop ? "Stop Recording" : "Start Recording") {
            model.canStop ? model.stop() : model.start()
        }
        Divider()
        Button("Quit") { NSApplication.shared.terminate(nil) }
    }
}

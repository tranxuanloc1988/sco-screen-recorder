import SwiftUI

struct ContentView: View {
    @EnvironmentObject private var model: RecordingViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            // TODO(P4): source picker (display/window/region),
            // camera overlay controls, audio mix, profile picker,
            // branding banners, output dir.
            Text("SCO Screen Recorder")
                .font(.title2)
            Text(model.statusLine)
                .foregroundStyle(.secondary)
            RecordingControlsView()
        }
        .padding(16)
        .frame(minWidth: 420)
    }
}

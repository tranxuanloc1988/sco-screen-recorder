import SwiftUI

struct RecordingControlsView: View {
    @EnvironmentObject private var model: RecordingViewModel

    var body: some View {
        HStack {
            Button("Start", action: model.start)
                .disabled(!model.canStart)
            Button("Pause", action: model.pause)
                .disabled(!model.canPause)
            Button("Resume", action: model.resume)
                .disabled(!model.canResume)
            Button("Stop", action: model.stop)
                .disabled(!model.canStop)
        }
    }
}

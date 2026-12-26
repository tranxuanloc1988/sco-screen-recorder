import SwiftUI

struct ContentView: View {
    @EnvironmentObject private var model: RecordingViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("SCO Screen Recorder")
                    .font(.title3).bold()
                Spacer()
                Text(model.elapsedText)
                    .font(.system(.title3, design: .monospaced))
            }

            // Source
            Picker("Source", selection: $model.sourceKind) {
                ForEach(RecordingViewModel.SourceKind.allCases) {
                    Text($0.rawValue).tag($0)
                }
            }
            .pickerStyle(.segmented)

            switch model.sourceKind {
            case .display:
                Picker("Display", selection: $model.selectedDisplayID) {
                    ForEach(model.displays) {
                        Text($0.title).tag(Optional($0.id))
                    }
                }
            case .window:
                Picker("Window", selection: $model.selectedWindowID) {
                    ForEach(model.windows) {
                        Text("\($0.app) — \($0.title)").tag(Optional($0.id))
                    }
                }
            case .region:
                HStack {
                    Text("x,y,w,h:")
                    TextField("x", value: $model.regionX,
                              format: .number).frame(width: 60)
                    TextField("y", value: $model.regionY,
                              format: .number).frame(width: 60)
                    TextField("w", value: $model.regionW,
                              format: .number).frame(width: 70)
                    TextField("h", value: $model.regionH,
                              format: .number).frame(width: 70)
                }
            }

            // Audio
            GroupBox("Audio") {
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Toggle("Mic", isOn: $model.micEnabled)
                        Picker("", selection: $model.selectedMic) {
                            Text("Default").tag(String?.none)
                            ForEach(model.mics, id: \.id) {
                                Text($0.name).tag(String?.some($0.id))
                            }
                        }.disabled(!model.micEnabled)
                    }
                    HStack {
                        Toggle("System audio", isOn: $model.systemAudioEnabled)
                            .disabled(!model.systemAudioSupported)
                        if !model.systemAudioSupported {
                            Text("macOS 13+")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        Toggle("Backup mic (.m4a)", isOn: $model.mic2Enabled)
                    }
                }
            }

            // Camera
            GroupBox("Camera overlay") {
                HStack {
                    Toggle("Camera", isOn: $model.camEnabled)
                    Picker("", selection: $model.selectedCam) {
                        Text("Default").tag(String?.none)
                        ForEach(model.cams, id: \.id) {
                            Text($0.name).tag(String?.some($0.id))
                        }
                    }.disabled(!model.camEnabled)
                    Picker("", selection: $model.camShape) {
                        Text("Rect").tag(0)
                        Text("Circle").tag(1)
                        Text("Rounded").tag(2)
                    }.frame(width: 90).disabled(!model.camEnabled)
                }
            }

            // Profile + options
            HStack {
                Picker("Profile", selection: $model.profile) {
                    ForEach(model.profileNames, id: \.self) {
                        Text($0).tag($0)
                    }
                }
                Toggle("Cursor", isOn: $model.showCursor)
                Stepper("Countdown \(model.countdownSecs)s",
                        value: $model.countdownSecs, in: 0...10)
            }

            // Output
            HStack {
                Text("Output:")
                Text(model.outputURL.path)
                    .lineLimit(1).truncationMode(.middle)
                    .foregroundStyle(.secondary)
                Button("Choose…") {
                    let p = NSOpenPanel()
                    p.canChooseDirectories = true
                    p.canChooseFiles = false
                    if p.runModal() == .OK, let u = p.url {
                        model.outputURL = u
                    }
                }
            }

            if let err = model.lastError {
                Text(err).foregroundStyle(.red).font(.caption)
            }

            Divider()
            HStack {
                RecordingControlsView()
                Spacer()
                Button("Refresh devices") {
                    Task { await model.refreshDevices() }
                }
            }
            Text(model.statusLine)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .padding(16)
        .frame(minWidth: 520)
        .task { await model.refreshDevices() }
    }
}

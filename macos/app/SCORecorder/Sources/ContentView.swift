import SwiftUI
import UniformTypeIdentifiers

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
                    if model.micEnabled || model.systemAudioEnabled {
                        HStack(spacing: 12) {
                            if model.micEnabled {
                                Text("Mic vol")
                                Slider(value: $model.micVolume,
                                       in: 0...2).frame(width: 110)
                            }
                            if model.systemAudioEnabled {
                                Text("Sys vol")
                                Slider(value: $model.systemVolume,
                                       in: 0...2).frame(width: 110)
                            }
                        }
                    }
                }
            }

            // Camera
            GroupBox("Camera overlay") {
                VStack(alignment: .leading, spacing: 6) {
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
                    HStack {
                        Picker("Position", selection: $model.camPosition) {
                            ForEach(
                                Array([
                                    "Top-left","Top","Top-right",
                                    "Center-left","Center","Center-right",
                                    "Bottom-left","Bottom","Bottom-right",
                                ].enumerated()), id: \.offset) {
                                Text($0.element).tag($0.offset)
                            }
                        }
                        .frame(width: 160).disabled(!model.camEnabled)
                        Text("Size")
                        Slider(value: $model.camSizePct,
                               in: 10...50).frame(width: 90)
                            .disabled(!model.camEnabled)
                        Text("\(Int(model.camSizePct))%")
                            .font(.caption).frame(width: 34)
                        Toggle("Mirror", isOn: $model.camMirror)
                        Toggle("Preview", isOn: $model.camPreviewEnabled)
                            .disabled(!model.camEnabled)
                            .disabled(!model.camEnabled)
                    }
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
                Picker("Auto split", selection: $model.splitMinutes) {
                    Text("Off").tag(0)
                    Text("5 min").tag(5)
                    Text("10 min").tag(10)
                    Text("30 min").tag(30)
                    Text("60 min").tag(60)
                    Text("120 min").tag(120)
                }.frame(width: 130)
                .help("Finalize and start a new file every N minutes")
            }

            // Manual output overrides
            GroupBox("Output settings") {
                HStack(spacing: 12) {
                    Picker("Codec", selection: $model.codec) {
                        Text("H.264").tag("h264")
                        Text("HEVC").tag("hevc")
                    }.frame(width: 130)
                    Picker("Res", selection: $model.resolution) {
                        Text("Source").tag("Source")
                        Text("1920x1080").tag("1920x1080")
                        Text("1280x720").tag("1280x720")
                        Text("960x540").tag("960x540")
                    }.frame(width: 130)
                    Picker("FPS", selection: $model.fps) {
                        Text("Auto").tag(0)
                        Text("15").tag(15)
                        Text("24").tag(24)
                        Text("30").tag(30)
                        Text("60").tag(60)
                    }.frame(width: 90)
                    Text("Mbps")
                    Slider(value: $model.bitrateMbps,
                           in: 0...40).frame(width: 90)
                    Text(model.bitrateMbps == 0
                         ? "auto" : String(format: "%.0f",
                                           model.bitrateMbps))
                        .font(.caption).frame(width: 34)
                }
            }

            // Branding
            GroupBox("Branding") {
                HStack {
                    Text("Header")
                    BannerField(path: $model.headerPath)
                    Text("Footer")
                    BannerField(path: $model.footerPath)
                    Toggle("Overlay", isOn: $model.brandingOverlay)
                }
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

            if !model.statsText.isEmpty {
                Text(model.statsText)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(.secondary)
            }

            if !model.history.isEmpty {
                GroupBox("Recent") {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(model.history.prefix(3),
                                id: \.self) { p in
                            HStack {
                                Text(URL(fileURLWithPath: p)
                                    .lastPathComponent)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                                    .font(.caption)
                                Spacer()
                                Button("Show") {
                                    NSWorkspace.shared
                                        .activateFileViewerSelecting(
                                            [URL(fileURLWithPath: p)])
                                }
                                .font(.caption)
                            }
                        }
                    }
                }
            }

            Divider()
            HStack {
                RecordingControlsView()
                Spacer()
                Button("Save settings") {
                    model.saveSettings()
                }
                Button("Quick bar") {
                    QuickActionPanelController.shared.toggle(model: model)
                }
                Button("Refresh devices") {
                    Task { await model.refreshDevices() }
                }
            }
            Text(model.statusLine)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .padding(16)
        .frame(minWidth: 560)
        .task {
            await model.refreshDevices()
            QuickActionPanelController.shared.show(model: model)
            StatusBarController.shared.install(model: model)
        }
    }
}

/// Image-file picker row for header/footer banners.
private struct BannerField: View {
    @Binding var path: String
    var body: some View {
        HStack {
            Text(path.isEmpty ? "—"
                 : URL(fileURLWithPath: path).lastPathComponent)
                .lineLimit(1).truncationMode(.middle)
                .font(.caption).frame(maxWidth: 90)
            Button("…") {
                let p = NSOpenPanel()
                p.allowedContentTypes = [.png, .jpeg, .tiff]
                if p.runModal() == .OK, let u = p.url {
                    path = u.path
                }
            }
            .font(.caption)
            if !path.isEmpty {
                Button("×") { path = "" }.font(.caption)
            }
        }
    }
}

import SwiftUI
import AppKit

/// Floating quick-action bar (QuickRecorder-style): a translucent
/// draggable pill with one-click record buttons per capture mode and
/// toggles for mic / system audio / camera. Visibility of each button
/// is managed from the gear popover and persisted in UserDefaults.

// MARK: - Action model

enum QuickActionID: String, CaseIterable, Identifiable {
    case mic, systemAudio, camera, display, region, window
    var id: String { rawValue }
}

private struct QuickAction: Identifiable {
    let id: QuickActionID
    let title: String
    let icon: String
}

private let quickActions: [QuickAction] = [
    .init(id: .mic, title: "Mic", icon: "mic.fill"),
    .init(id: .systemAudio, title: "Sys Audio", icon: "speaker.wave.2.fill"),
    .init(id: .camera, title: "Camera", icon: "web.camera"),
    .init(id: .display, title: "Screen", icon: "display"),
    .init(id: .region, title: "Area", icon: "viewfinder"),
    .init(id: .window, title: "Window", icon: "macwindow"),
]

// MARK: - SwiftUI bar

struct QuickActionBarView: View {
    @ObservedObject var model: RecordingViewModel
    @AppStorage("qa.hidden") private var hiddenRaw = ""
    @State private var managing = false

    private var hidden: Set<String> {
        Set(hiddenRaw.split(separator: ",").map(String.init))
    }
    private var visible: [QuickAction] {
        quickActions.filter { !hidden.contains($0.id.rawValue) }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 1) {
                ForEach(visible) { a in
                    actionButton(a)
                }
                recordButton
                manageButton
            }
            .padding(.horizontal, 4)
            .padding(.vertical, 3)

            if managing { managePanel }
        }
        .background(
            RoundedRectangle(cornerRadius: 9)
                .fill(.regularMaterial)
                .opacity(0.92)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 9)
                .stroke(.white.opacity(0.12), lineWidth: 1)
        )
        .clipShape(RoundedRectangle(cornerRadius: 9))
    }

    // MARK: Mode / toggle buttons

    @ViewBuilder
    private func actionButton(_ a: QuickAction) -> some View {
        let active = isActive(a.id)
        let disabled = isDisabled(a.id)
        Button {
            handle(a.id)
        } label: {
            Image(systemName: a.icon)
                .font(.system(size: 11))
                .frame(width: 28, height: 24)
                .foregroundStyle(disabled
                    ? AnyShapeStyle(.tertiary)
                    : active
                        ? AnyShapeStyle(.white)
                        : AnyShapeStyle(.primary))
                .background(
                    RoundedRectangle(cornerRadius: 6)
                        .fill(active
                            ? Color.accentColor.opacity(0.85)
                            : Color.clear))
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .help(a.title)
    }

    private func isActive(_ id: QuickActionID) -> Bool {
        switch id {
        case .mic: return model.micEnabled
        case .systemAudio: return model.systemAudioEnabled
        case .camera: return model.camEnabled
        case .display: return model.sourceKind == .display
        case .region: return model.sourceKind == .region
        case .window: return model.sourceKind == .window
        }
    }

    private func isDisabled(_ id: QuickActionID) -> Bool {
        switch id {
        case .systemAudio: return !model.systemAudioSupported
        case .display, .region, .window: return !model.canStart
        default: return false
        }
    }

    private func handle(_ id: QuickActionID) {
        switch id {
        case .mic: model.micEnabled.toggle()
        case .systemAudio: model.systemAudioEnabled.toggle()
        case .camera: model.camEnabled.toggle()
        case .display: quickRecord(.display)
        case .region: quickRecord(.region)
        case .window: quickRecord(.window)
        }
    }

    /// One-click record: pick source, start immediately.
    private func quickRecord(_ kind: RecordingViewModel.SourceKind) {
        model.sourceKind = kind
        if model.canStart { model.start() }
    }

    // MARK: Record / manage

    private var recordButton: some View {
        Button {
            model.canStop ? model.stop() : model.start()
        } label: {
            HStack(spacing: 3) {
                Image(systemName: model.canStop
                      ? "stop.fill" : "record.circle")
                    .font(.system(size: 11))
                    .foregroundStyle(model.canStop ? .white : .red)
                if model.state != .idle {
                    Text(model.elapsedText)
                         .font(.system(size: 9, weight: .medium)
                            .monospacedDigit())
                }
            }
            .frame(height: 24)
            .padding(.horizontal, 5)
            .background(
                RoundedRectangle(cornerRadius: 6)
                    .fill(model.canStop
                        ? Color.red.opacity(0.85) : Color.clear))
        }
        .buttonStyle(.plain)
        .disabled(!model.canStart && !model.canStop)
        .help(model.canStop ? "Stop recording" : "Start recording")
    }

    private var manageButton: some View {
        Button { managing.toggle() } label: {
            Image(systemName: "gearshape.fill")
                .font(.system(size: 10))
                .frame(width: 20, height: 24)
                .foregroundStyle(managing ? Color.accentColor : .secondary)
        }
        .buttonStyle(.plain)
        .help("Manage quick actions")
    }

    /// Second row — show/hide each button, open main window, hide bar.
    private var managePanel: some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(quickActions) { a in
                Toggle(a.title, isOn: Binding(
                    get: { !hidden.contains(a.id.rawValue) },
                    set: { on in
                        var h = hidden
                        if on { h.remove(a.id.rawValue) }
                        else { h.insert(a.id.rawValue) }
                        hiddenRaw = h.sorted().joined(separator: ",")
                    }))
                    .font(.caption)
                    .toggleStyle(.checkbox)
            }
            Divider()
            HStack {
                Button("Main window") {
                    NSApp.activate(ignoringOtherApps: true)
                    NSApp.windows.first { !($0 is NSPanel) }?
                        .makeKeyAndOrderFront(nil)
                }
                Spacer()
                Button("Hide bar") {
                    QuickActionPanelController.shared.hide()
                }
            }
            .font(.caption)
        }
        .padding(10)
        .frame(width: 200)
    }
}

// MARK: - Floating panel host

final class QuickActionPanelController {
    static let shared = QuickActionPanelController()
    private var panel: NSPanel?

    func show(model: RecordingViewModel) {
        if panel == nil {
            let p = NSPanel(
                contentRect: NSRect(x: 0, y: 0, width: 0, height: 0),
                styleMask: [.nonactivatingPanel, .borderless],
                backing: .buffered, defer: false)
            p.isFloatingPanel = true
            p.level = .floating
            p.isOpaque = false
            p.backgroundColor = .clear
            p.hasShadow = true
            p.isMovableByWindowBackground = true
            p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            let host = NSHostingView(
                rootView: QuickActionBarView(model: model))
            p.contentView = host
            p.setContentSize(host.fittingSize)
            // Restore the dragged position; default = bottom-center.
            if let s = UserDefaults.standard
                .string(forKey: "qa.origin"), !s.isEmpty {
                p.setFrameOrigin(NSPointFromString(s))
            } else if let screen = NSScreen.main {
                let f = screen.visibleFrame
                p.setFrameOrigin(NSPoint(
                    x: f.minX + 20,
                    y: f.minY + 50))
            }
            NotificationCenter.default.addObserver(
                forName: NSWindow.didMoveNotification,
                object: p, queue: .main) { note in
                if let w = note.object as? NSWindow {
                    UserDefaults.standard.set(
                        NSStringFromPoint(w.frame.origin),
                        forKey: "qa.origin")
                }
            }
            panel = p
        }
        panel?.orderFront(nil)
    }

    func hide() { panel?.orderOut(nil) }

    var isVisible: Bool { panel?.isVisible == true }

    func toggle(model: RecordingViewModel) {
        isVisible ? hide() : show(model: model)
    }
}

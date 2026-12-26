import SwiftUI
import AppKit
import CoreImage

/// Webcam preview model — CameraEngine pushes CIImage frames; we
/// throttle to ~10 fps and publish NSImage for the panel.
final class CameraPreviewModel: ObservableObject {
    /// Mutated only inside the MainActor task in `publish`.
    @Published var image: NSImage?
    /// Overlay styling mirrored from the VM — shape + mirror only;
    /// position/size are output-frame properties, not previewable.
    var shape = 0
    var mirror = false
    private let ctx = CIContext()
    private var lastPost: CFTimeInterval = 0

    nonisolated func publish(_ ci: CIImage) {
        let cg = ctx.createCGImage(ci, from: ci.extent)
        Task { @MainActor [weak self] in
            guard let self else { return }
            let now = CACurrentMediaTime()
            guard now - lastPost > 0.1, let cg else { return }
            lastPost = now
            image = NSImage(
                cgImage: cg,
                size: NSSize(width: cg.width, height: cg.height))
        }
    }
}

struct CameraPreviewView: View {
    @ObservedObject var preview: CameraPreviewModel
    @ObservedObject var model: RecordingViewModel

    var body: some View {
        let base = ZStack {
            Color.black
            if let img = preview.image {
                Image(nsImage: img)
                    .resizable()
                    .aspectRatio(contentMode: .fit)
                    .scaleEffect(x: model.camMirror ? -1 : 1)
            } else {
                ProgressView()
                    .controlSize(.small)
            }
        }
        .frame(width: 320, height: 240)

        switch model.camShape {
        case 1:
            base.clipShape(Circle())
                .overlay(Circle()
                    .stroke(.white.opacity(0.2), lineWidth: 1))
        case 2:
            base.clipShape(RoundedRectangle(cornerRadius: 36))
                .overlay(RoundedRectangle(cornerRadius: 36)
                    .stroke(.white.opacity(0.2), lineWidth: 1))
        default:
            base.clipShape(RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10)
                    .stroke(.white.opacity(0.2), lineWidth: 1))
        }
    }
}

/// Floating preview panel — top-right of screen, draggable.
final class CameraPreviewPanelController {
    static let shared = CameraPreviewPanelController()
    let previewModel = CameraPreviewModel()
    private var panel: NSPanel?

    func show(model: RecordingViewModel) {
        if panel == nil {
            let p = NSPanel(
                contentRect: NSRect(x: 0, y: 0, width: 340, height: 260),
                styleMask: [.nonactivatingPanel, .titled, .closable],
                backing: .buffered, defer: false)
            p.title = "Camera"
            p.isFloatingPanel = true
            p.level = .floating
            p.isMovableByWindowBackground = true
            p.collectionBehavior = [.canJoinAllSpaces]
            p.contentView = NSHostingView(
                rootView: CameraPreviewView(
                    preview: previewModel, model: model))
            if let f = NSScreen.main?.visibleFrame {
                p.setFrameTopLeftPoint(NSPoint(
                    x: f.maxX - 360, y: f.maxY - 40))
            }
            // Closing the window hides it — the toggle stays the
            // source of truth for the camera session itself.
            p.delegate = PanelCloseDelegate.shared
            panel = p
        }
        panel?.orderFront(nil)
    }

    func hide() { panel?.orderOut(nil) }
    var isVisible: Bool { panel?.isVisible == true }
}

/// Hides instead of closes — panel is reused per session.
private final class PanelCloseDelegate: NSObject, NSWindowDelegate {
    static let shared = PanelCloseDelegate()
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        sender.orderOut(nil)
        return false
    }
}

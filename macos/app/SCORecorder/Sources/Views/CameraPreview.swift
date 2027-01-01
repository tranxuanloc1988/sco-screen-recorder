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
                    .aspectRatio(contentMode: .fill)
                    .scaleEffect(x: model.camMirror ? -1 : 1)
            } else {
                ProgressView()
                    .controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .clipped()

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

/// Floating preview panel — borderless + transparent so the shape
/// mask is real (circle = circle on screen, like the recorded
/// overlay). `place(position:sizeFrac:on:)` pins it where the
/// overlay lands in the output — during recording it IS the
/// on-screen representation of the overlay.
final class CameraPreviewPanelController {
    static let shared = CameraPreviewPanelController()
    let previewModel = CameraPreviewModel()
    private var panel: NSPanel?

    func show(model: RecordingViewModel) {
        if panel == nil {
            let p = NSPanel(
                contentRect: NSRect(x: 0, y: 0, width: 320, height: 240),
                styleMask: [.nonactivatingPanel, .borderless],
                backing: .buffered, defer: false)
            p.isFloatingPanel = true
            p.level = .floating
            p.isOpaque = false
            p.backgroundColor = .clear
            p.hasShadow = false
            p.isMovableByWindowBackground = true
            p.collectionBehavior = [.canJoinAllSpaces]
            p.contentView = NSHostingView(
                rootView: CameraPreviewView(
                    preview: previewModel, model: model))
            if let f = NSScreen.main?.visibleFrame {
                p.setFrameTopLeftPoint(NSPoint(
                    x: f.maxX - 340, y: f.maxY - 20))
            }
            panel = p
        }
        panel?.orderFront(nil)
    }

    /// Pin the panel at the 9-grid position on `screen`, sized as a
    /// fraction of the screen — mirrors Compositor.OverlaySpec.
    /// Circle shape needs a square window; other shapes keep the
    /// camera's 4:3 aspect.
    func place(position: Int, sizeFrac: CGFloat, shape: Int = 0,
               on screen: NSScreen? = NSScreen.main) {
        guard let p = panel, let f = screen?.visibleFrame else { return }
        let m: CGFloat = 20
        let w = f.width * sizeFrac
        let h = shape == 1 ? w : w * 3 / 4
        let x: CGFloat = switch position % 3 {
        case 0: f.minX + m
        case 1: f.midX - w / 2
        default: f.maxX - w - m
        }
        let y: CGFloat = switch position / 3 {
        case 0: f.maxY - h - m
        case 1: f.midY - h / 2
        default: f.minY + m
        }
        p.setFrame(NSRect(x: x, y: y, width: w, height: h),
                   display: true)
    }

    func hide() { panel?.orderOut(nil) }
    var isVisible: Bool { panel?.isVisible == true }
}


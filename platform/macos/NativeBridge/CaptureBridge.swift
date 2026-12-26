import ScreenCaptureKit
import CoreMedia

/// ScreenCaptureKit backend — display/window/region sources.
/// Frames arrive on a private queue as CMSampleBuffers, are stamped
/// with the shared host-clock PTS and forwarded into the Rust pipeline
/// through sco-ffi. macOS 12.3+.
final class CaptureBridge: NSObject, SCStreamOutput {
    private var stream: SCStream?

    enum Source {
        case display(CGDirectDisplayID)
        case window(CGWindowID)
        case region(CGDirectDisplayID, CGRect)
    }

    func start(
        source: Source,
        showCursor: Bool,
        fps: Int32,
        onFrame: @escaping (CMSampleBuffer) -> Void
    ) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(
            false, onScreenWindowsOnly: true)

        let filter: SCContentFilter
        switch source {
        case .display(let id):
            guard let display = content.displays.first(where: {
                $0.displayID == id
            }) else { throw CaptureError.sourceNotFound }
            filter = SCContentFilter(display: display, excludingWindows: [])
        case .window(let id):
            guard let window = content.windows.first(where: {
                $0.windowID == id
            }) else { throw CaptureError.sourceNotFound }
            filter = SCContentFilter(desktopIndependentWindow: window)
        case .region(let id, let rect):
            guard let display = content.displays.first(where: {
                $0.displayID == id
            }) else { throw CaptureError.sourceNotFound }
            filter = SCContentFilter(
                display: display, excludingWindows: [])
            _ = rect // applied via config.sourceRect below
        }

        let config = SCStreamConfiguration()
        config.showsCursor = showCursor
        config.minimumFrameInterval = CMTime(value: 1, timescale: fps)
        config.queueDepth = 4
        // TODO(P2): sourceRect/destinationRect for region + scaling.

        let stream = SCStream(filter: filter, configuration: config, delegate: nil)
        self.stream = stream
        try stream.addStreamOutput(self, type: .screen,
                                   sampleHandlerQueue: .global(qos: .userInitiated))
        try await stream.startCapture()
        _ = onFrame
    }

    func stop() async throws {
        try await stream?.stopCapture()
        stream = nil
    }

    func stream(_ stream: SCStream,
                didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                of type: SCStreamOutputType) {
        // TODO(P2): stamp host-clock PTS, forward via ffi.
    }

    enum CaptureError: Error { case sourceNotFound }
}

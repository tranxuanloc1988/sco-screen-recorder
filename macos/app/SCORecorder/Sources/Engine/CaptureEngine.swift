import ScreenCaptureKit
import CoreMedia

/// ScreenCaptureKit backend — display/window/region video (+ system
/// audio on macOS 13+). Frames arrive off the main thread with
/// CMSampleBuffer PTS on the host clock.
final class CaptureEngine: NSObject, SCStreamOutput, SCStreamDelegate {

    enum Source {
        case display(CGDirectDisplayID)
        case window(CGWindowID)
        case region(CGDirectDisplayID, CGRect)
    }

    enum CaptureError: LocalizedError {
        case sourceNotFound
        case streamFailed(String)
        var errorDescription: String? {
            switch self {
            case .sourceNotFound: return "capture source not found"
            case .streamFailed(let e): return e
            }
        }
    }

    private var stream: SCStream?
    private let queue = DispatchQueue(label: "sco.capture", qos: .userInitiated)
    private let audioQueue = DispatchQueue(label: "sco.capture.audio",
                                           qos: .userInitiated)

    var onVideoFrame: ((CVPixelBuffer, CMTime) -> Void)?
    var onAudioBuffer: ((CMSampleBuffer) -> Void)?
    var onError: ((String) -> Void)?

    func start(source: Source, showCursor: Bool, fps: Int32,
               captureSystemAudio: Bool, outWidth: Int,
               outHeight: Int) async throws {
        let content = try await SCShareableContent.excludingDesktopWindows(
            false, onScreenWindowsOnly: true)

        // Our own windows (quick bar, camera preview, main window)
        // must never appear in the recording — QuickRecorder parity.
        let ownPID = ProcessInfo.processInfo.processIdentifier
        let ownWindows = content.windows.filter {
            $0.owningApplication?.processID == ownPID
        }

        let filter: SCContentFilter
        var sourceRect: CGRect? = nil
        switch source {
        case .display(let id):
            guard let d = content.displays.first(where: {
                $0.displayID == id
            }) else { throw CaptureError.sourceNotFound }
            filter = SCContentFilter(display: d,
                                     excludingWindows: ownWindows)
        case .window(let id):
            guard let w = content.windows.first(where: {
                $0.windowID == id
            }) else { throw CaptureError.sourceNotFound }
            filter = SCContentFilter(desktopIndependentWindow: w)
        case .region(let id, let rect):
            guard let d = content.displays.first(where: {
                $0.displayID == id
            }) else { throw CaptureError.sourceNotFound }
            filter = SCContentFilter(display: d,
                                     excludingWindows: ownWindows)
            sourceRect = rect
        }

        let config = SCStreamConfiguration()
        config.showsCursor = showCursor
        config.minimumFrameInterval = CMTime(value: 1, timescale: fps)
        config.queueDepth = 5
        config.width = outWidth
        config.height = outHeight
        config.pixelFormat = kCVPixelFormatType_32BGRA
        if let r = sourceRect {
            config.sourceRect = r
        }
        if #available(macOS 13.0, *) {
            config.capturesAudio = captureSystemAudio
            config.excludesCurrentProcessAudio = true
        }

        let stream = SCStream(filter: filter, configuration: config,
                              delegate: self)
        self.stream = stream
        try stream.addStreamOutput(self, type: .screen,
                                   sampleHandlerQueue: queue)
        if #available(macOS 13.0, *), captureSystemAudio {
            try stream.addStreamOutput(self, type: .audio,
                                       sampleHandlerQueue: audioQueue)
        }
        // Screen + mic on 12.3+: `capturesAudio` also carries mic when
        // configured — macOS 13+ splits `.microphone` type.
        try await stream.startCapture()
    }

    func stop() {
        let s = stream
        stream = nil
        Task { try? await s?.stopCapture() }
    }

    // MARK: - SCStreamOutput

    func stream(_ stream: SCStream,
                didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                of type: SCStreamOutputType) {
        guard sampleBuffer.isValid,
              CMSampleBufferDataIsReady(sampleBuffer) else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        switch type {
        case .screen:
            if let pb = CMSampleBufferGetImageBuffer(sampleBuffer) {
                onVideoFrame?(pb, pts)
            }
        case .audio:
            onAudioBuffer?(sampleBuffer)
        default:
            break
        }
    }

    // MARK: - SCStreamDelegate

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        onError?("capture stopped: \(error.localizedDescription)")
    }
}

import AVFoundation
import CoreImage
import CoreMedia

/// Webcam capture — AVCaptureSession video data output. The session is
/// kept alive across preview→record so recording can adopt a "warm"
/// camera without the USB negotiate stall (V3 F5 parity).
final class CameraEngine: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {

    private var session: AVCaptureSession?
    private var output: AVCaptureVideoDataOutput?
    private let queue = DispatchQueue(label: "sco.camera", qos: .userInitiated)

    /// Latest frame as CIImage — sampled by the compositor per output
    /// frame. Written on `queue`, read on the capture queue.
    private let frameLock = NSLock()
    private var latest: CIImage?

    var onError: ((String) -> Void)?
    /// Every captured frame — used by the preview panel.
    var onFrame: ((CIImage) -> Void)?

    /// Fast presence check — V3 parity: a bad id is a hard PREPARING
    /// error, never a silent drop.
    static func deviceExists(id: String) -> Bool {
        AVCaptureDevice(uniqueID: id) != nil
    }

    /// Open the camera (or reuse the warm preview session).
    func start(deviceId: String?, warm: CameraEngine?) throws {
        if let warm, warm.session?.isRunning == true {
            // Adopt the warm feed — same device.
            session = warm.session
            output = warm.output
            output?.setSampleBufferDelegate(self, queue: queue)
            return
        }

        let device: AVCaptureDevice? = {
            if let id = deviceId, !id.isEmpty {
                return AVCaptureDevice(uniqueID: id)
            }
            return AVCaptureDevice.default(for: .video)
        }()
        guard let dev = device else {
            throw NSError(domain: "sco", code: 4, userInfo: [
                NSLocalizedDescriptionKey: "camera device not found"])
        }
        let input = try AVCaptureDeviceInput(device: dev)
        let out = AVCaptureVideoDataOutput()
        out.videoSettings = [
            kCVPixelBufferPixelFormatTypeKey as String:
                kCVPixelFormatType_32BGRA,
        ]
        out.alwaysDiscardsLateVideoFrames = true
        out.setSampleBufferDelegate(self, queue: queue)

        let s = AVCaptureSession()
        s.beginConfiguration()
        s.sessionPreset = .high
        guard s.canAddInput(input), s.canAddOutput(out) else {
            throw NSError(domain: "sco", code: 5, userInfo: [
                NSLocalizedDescriptionKey: "camera session cannot add IO"])
        }
        s.addInput(input)
        s.addOutput(out)
        s.commitConfiguration()
        s.startRunning()
        session = s
        output = out
        AudioEngine.dlog(
            "cam start dev=\(dev.localizedName) auth=\(AVCaptureDevice.authorizationStatus(for: .video).rawValue)")
    }

    /// Preview-only session (UI warm capture) — same pipeline.
    func startPreview(deviceId: String?) throws {
        try start(deviceId: deviceId, warm: nil)
    }

    var isRunning: Bool { session?.isRunning == true }

    /// Latest frame — consumed by the compositor each output frame.
    func latestFrame() -> CIImage? {
        frameLock.lock()
        defer { frameLock.unlock() }
        return latest
    }

    func stop() {
        session?.stopRunning()
        session = nil
        output = nil
        frameLock.lock()
        latest = nil
        frameLock.unlock()
    }

    // MARK: - AVCaptureVideoDataOutputSampleBufferDelegate

    private var cbCount = 0

    func captureOutput(_ output: AVCaptureOutput,
                       didOutput sampleBuffer: CMSampleBuffer,
                       from connection: AVCaptureConnection) {
        cbCount += 1
        guard let pb = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            AudioEngine.dlog("cam cb#\(cbCount) no imageBuffer")
            return
        }
        let img = CIImage(cvPixelBuffer: pb)
        if cbCount <= 3 {
            AudioEngine.dlog("cam cb#\(cbCount) extent=\(img.extent)")
        }
        frameLock.lock()
        latest = img
        frameLock.unlock()
        onFrame?(img)
    }
}

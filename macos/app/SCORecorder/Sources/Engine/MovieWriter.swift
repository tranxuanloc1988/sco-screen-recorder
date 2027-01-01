import AVFoundation
import CoreMedia

/// AVAssetWriter wrapper — V3 output contract:
/// - writes `<stem>.part.<ext>` first, renames to final on clean stop
/// - pause gaps are rebased out of the output timeline (continuous media)
/// - optional `.mic2.m4a` AAC sidecar for the backup mic
/// - crash leaves the .part file (recoverable)
final class MovieWriter {
    enum WriterError: Error {
        case cannotCreate(String)
    }

    private let finalURL: URL
    private let partURL: URL
    private var writer: AVAssetWriter?
    private var videoInput: AVAssetWriterInput?
    private var videoAdaptor: AVAssetWriterInputPixelBufferAdaptor?
    private var audioInput: AVAssetWriterInput?
    private var mic2Writer: AVAssetWriter?
    private var mic2Input: AVAssetWriterInput?
    private var started = false
    private var sessionStartedAt: CMTime?

    /// Pause bookkeeping: accumulated media-time already excluded.
    private var pausedTotal: CMTime = .zero
    private var pauseStartedAt: CMTime?

    let width: Int
    let height: Int
    let fps: Int32
    let bitrate: Int

    init(finalURL: URL, width: Int, height: Int, fps: Int32, bitrate: Int,
         codec: String = "h264", wantAudio: Bool, mic2: Bool) throws {
        self.finalURL = finalURL
        self.width = width
        self.height = height
        self.fps = fps
        self.bitrate = bitrate

        var part = finalURL.deletingPathExtension()
        part = part.appendingPathExtension("part")
            .appendingPathExtension(finalURL.pathExtension)
        self.partURL = part
        try? FileManager.default.removeItem(at: part)

        guard let w = try? AVAssetWriter(url: part, fileType: .mp4) else {
            throw WriterError.cannotCreate(part.path)
        }
        writer = w

        let codecType: AVVideoCodecType =
            codec == "hevc" ? .hevc : .h264
        let videoSettings: [String: Any] = [
            AVVideoCodecKey: codecType,
            AVVideoWidthKey: width,
            AVVideoHeightKey: height,
            AVVideoCompressionPropertiesKey: [
                AVVideoAverageBitRateKey: bitrate,
                AVVideoExpectedSourceFrameRateKey: fps,
                AVVideoMaxKeyFrameIntervalKey: fps * 2,
            ],
        ]
        let vi = AVAssetWriterInput(mediaType: .video, outputSettings: videoSettings)
        vi.expectsMediaDataInRealTime = true
        videoInput = vi
        let attrs: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String:
                kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey as String: width,
            kCVPixelBufferHeightKey as String: height,
        ]
        videoAdaptor = AVAssetWriterInputPixelBufferAdaptor(
            assetWriterInput: vi, sourcePixelBufferAttributes: attrs)
        if w.canAdd(vi) { w.add(vi) }

        if wantAudio {
            let a = AVAssetWriterInput(
                mediaType: .audio,
                outputSettings: [
                    AVFormatIDKey: kAudioFormatMPEG4AAC,
                    AVSampleRateKey: 48000,
                    AVNumberOfChannelsKey: 2,
                    AVEncoderBitRateKey: 192_000,
                ])
            a.expectsMediaDataInRealTime = true
            audioInput = a
            if w.canAdd(a) { w.add(a) }
        }

        if mic2 {
            let stem = finalURL.deletingPathExtension()
            let m2 = stem.appendingPathExtension("mic2.m4a")
            try? FileManager.default.removeItem(at: m2)
            if let mw = try? AVAssetWriter(url: m2, fileType: .m4a) {
                let mi = AVAssetWriterInput(
                    mediaType: .audio,
                    outputSettings: [
                        AVFormatIDKey: kAudioFormatMPEG4AAC,
                        AVSampleRateKey: 48000,
                        AVNumberOfChannelsKey: 2,
                        AVEncoderBitRateKey: 128_000,
                    ])
                mi.expectsMediaDataInRealTime = true
                if mw.canAdd(mi) { mw.add(mi) }
                mic2Writer = mw
                mic2Input = mi
            }
        }
    }

    /// Arm the session at the PTS of the first video frame.
    private func ensureStarted(at pts: CMTime) {
        guard let w = writer, !started else { return }
        w.startWriting()
        w.startSession(atSourceTime: pts)
        mic2Writer?.startWriting()
        mic2Writer?.startSession(atSourceTime: pts)
        sessionStartedAt = pts
        started = true
    }

    /// Media-time after subtracting paused intervals.
    private func adjusted(_ pts: CMTime) -> CMTime {
        var total = pausedTotal
        if let p = pauseStartedAt {
            total = total + (pts - p)
        }
        return pts - total
    }

    func pause(at pts: CMTime) {
        if pauseStartedAt == nil { pauseStartedAt = pts }
    }

    func resume(at pts: CMTime) {
        if let p = pauseStartedAt {
            pausedTotal = pausedTotal + (pts - p)
            pauseStartedAt = nil
        }
    }

    private var loggedWriterError = false

    func appendVideo(pixelBuffer: CVPixelBuffer, pts: CMTime) {
        let t = adjusted(pts)
        ensureStarted(at: t)
        guard let a = videoAdaptor, let i = videoInput, i.isReadyForMoreMediaData else {
            if !loggedWriterError, let w = writer, w.status == .failed {
                loggedWriterError = true
                AudioEngine.dlog("writer FAILED: \(w.error?.localizedDescription ?? "?")")
            }
            return
        }
        a.append(pixelBuffer, withPresentationTime: t)
    }

    /// Mixed program audio (PCM f32 48k stereo sample buffer).
    func appendAudio(sampleBuffer: CMSampleBuffer) {
        guard started, let i = audioInput, i.isReadyForMoreMediaData else { return }
        var timing = CMSampleTimingInfo(
            duration: CMSampleBufferGetDuration(sampleBuffer),
            presentationTimeStamp: adjusted(
                CMSampleBufferGetPresentationTimeStamp(sampleBuffer)),
            decodeTimeStamp: .invalid)
        var out: CMSampleBuffer?
        guard CMSampleBufferCreateCopyWithNewTiming(
            allocator: kCFAllocatorDefault,
            sampleBuffer: sampleBuffer,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleBufferOut: &out) == noErr, let out else { return }
        i.append(out)
    }

    /// Backup mic → `.mic2.m4a` sidecar (same pause semantics).
    func appendMic2(sampleBuffer: CMSampleBuffer) {
        guard started, let i = mic2Input, i.isReadyForMoreMediaData else { return }
        var timing = CMSampleTimingInfo(
            duration: CMSampleBufferGetDuration(sampleBuffer),
            presentationTimeStamp: adjusted(
                CMSampleBufferGetPresentationTimeStamp(sampleBuffer)),
            decodeTimeStamp: .invalid)
        var out: CMSampleBuffer?
        guard CMSampleBufferCreateCopyWithNewTiming(
            allocator: kCFAllocatorDefault,
            sampleBuffer: sampleBuffer,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleBufferOut: &out) == noErr, let out else { return }
        i.append(out)
    }

    /// Finish container, rename `.part` → final. Returns final URL.
    func finalize() async throws -> URL {
        // markAsFinished throws an objc exception (uncatchable) when
        // the writer is not in .writing — gate every call on status.
        if writer?.status == .writing {
            videoInput?.markAsFinished()
            audioInput?.markAsFinished()
            if let w = writer { await w.finishWriting() }
        } else {
            writer?.cancelWriting()
        }
        if mic2Writer?.status == .writing {
            mic2Input?.markAsFinished()
            if let mw = mic2Writer { await mw.finishWriting() }
        } else {
            mic2Writer?.cancelWriting()
        }
        guard FileManager.default.fileExists(atPath: partURL.path) else {
            throw WriterError.cannotCreate(
                "no media written: \(partURL.path)")
        }
        try? FileManager.default.removeItem(at: finalURL)
        try FileManager.default.moveItem(at: partURL, to: finalURL)
        return finalURL
    }

    /// Abandon: best-effort cancel — .part left on disk for recovery.
    func cancel() {
        writer?.cancelWriting()
        mic2Writer?.cancelWriting()
    }
}

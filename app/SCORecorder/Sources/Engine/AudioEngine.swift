import AVFoundation
import CoreMedia

/// Mic capture (AVCaptureSession) + mix. All sources are converted to
/// one canonical format — 48 kHz stereo float32 — summed with gain and
/// emitted as CMSampleBuffers to the writer. Backup mic goes to a
/// separate callback (`.mic2.m4a` sidecar, never mixed).
final class AudioEngine: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate {

    /// True on macOS 13+ — system audio via ScreenCaptureKit; the UI
    /// disables the toggle below this (owner rule).
    static var systemAudioSupported: Bool {
        if #available(macOS 13.0, *) { return true }
        return false
    }

    /// Canonical target format for the program mix.
    static let targetFormat = AVAudioFormat(
        commonFormat: .pcmFormatFloat32,
        sampleRate: 48000, channels: 2, interleaved: false)!

    private var micSession: AVCaptureSession?
    private var mic2Session: AVCaptureSession?
    private var micOutput: AVCaptureAudioDataOutput?
    private var mic2Output: AVCaptureAudioDataOutput?
    private let queue = DispatchQueue(label: "sco.audio", qos: .userInitiated)

    private var micConverter: AVAudioConverter?
    private var mic2Converter: AVAudioConverter?
    private var sysConverter: AVAudioConverter?
    private let mixLock = NSLock()
    /// Latest system-audio chunk — mixed into the next mic chunk.
    private var sysTail: AVAudioPCMBuffer?
    private var sysGain: Float = 1.0
    private var micGain: Float = 1.0
    private var mic2Gain: Float = 1.0

    var onMixed: ((CMSampleBuffer) -> Void)?
    var onMic2: ((CMSampleBuffer) -> Void)?
    var onError: ((String) -> Void)?

    private var mixingFormatDesc: CMAudioFormatDescription?

    // MARK: - Mic sessions

    /// Start a mic capture session. `mic2 = true` starts the backup
    /// input — same call shape, routed to the sidecar callback.
    func startMic(deviceId: String?, gain: Float, mic2: Bool) throws {
        let device: AVCaptureDevice? = {
            if let id = deviceId, !id.isEmpty {
                return AVCaptureDevice(uniqueID: id)
            }
            return AVCaptureDevice.default(for: .audio)
        }()
        guard let dev = device else {
            throw NSError(domain: "sco", code: 2, userInfo: [
                NSLocalizedDescriptionKey: "mic device not found"])
        }
        let input = try AVCaptureDeviceInput(device: dev)
        let output = AVCaptureAudioDataOutput()
        output.setSampleBufferDelegate(self, queue: queue)

        let s = AVCaptureSession()
        s.beginConfiguration()
        guard s.canAddInput(input), s.canAddOutput(output) else {
            throw NSError(domain: "sco", code: 3, userInfo: [
                NSLocalizedDescriptionKey: "mic session cannot add IO"])
        }
        s.addInput(input)
        s.addOutput(output)
        s.commitConfiguration()
        s.startRunning()

        if mic2 {
            mic2Session = s
            mic2Output = output
            mic2Gain = gain
        } else {
            micSession = s
            micOutput = output
            micGain = gain
        }
    }

    func setMicGain(_ g: Float) { micGain = g }
    func setSystemGain(_ g: Float) { sysGain = g }

    // MARK: - System audio (fed by CaptureEngine, macOS 13+)

    func feedSystemAudio(_ sampleBuffer: CMSampleBuffer) {
        guard let inBuf = pcmBuffer(from: sampleBuffer),
              let converted = convert(inBuf, to: Self.targetFormat,
                                      converter: &sysConverter)
        else { return }
        mixLock.lock()
        sysTail = converted
        mixLock.unlock()
    }

    // MARK: - AVCaptureAudioDataOutputSampleBufferDelegate

    func captureOutput(_ output: AVCaptureOutput,
                       didOutput sampleBuffer: CMSampleBuffer,
                       from connection: AVCaptureConnection) {
        guard let inBuf = pcmBuffer(from: sampleBuffer) else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)

        if output === mic2Output {
            guard let conv = convert(inBuf, to: Self.targetFormat,
                                     converter: &mic2Converter),
                  let sb = sampleBuffer(from: conv, pts: pts)
            else { return }
            if mic2Gain != 1 {
                applyGain(conv, gain: mic2Gain)
            }
            onMic2?(sb)
            return
        }

        // Primary mic: convert → mix with stashed system tail → emit.
        guard let mic = convert(inBuf, to: Self.targetFormat,
                                converter: &micConverter) else { return }
        applyGain(mic, gain: micGain)

        mixLock.lock()
        let sys = sysTail
        sysTail = nil
        mixLock.unlock()

        if let sys {
            mixInto(mic: mic, sys: sys, sysGain: sysGain)
        }
        guard let sb = sampleBuffer(from: mic, pts: pts) else { return }
        onMixed?(sb)
    }

    /// System-audio-only mode (no mic): emit the sys tail directly.
    func flushSystemAudio(pts: CMTime) {
        mixLock.lock()
        let sys = sysTail
        sysTail = nil
        mixLock.unlock()
        guard let sys else { return }
        applyGain(sys, gain: sysGain)
        if let sb = sampleBuffer(from: sys, pts: pts) {
            onMixed?(sb)
        }
    }

    var micActive: Bool { micSession?.isRunning == true }

    func stop() {
        micSession?.stopRunning()
        mic2Session?.stopRunning()
        micSession = nil
        mic2Session = nil
    }

    // MARK: - PCM helpers

    /// Decode a CMSampleBuffer's block into an AVAudioPCMBuffer in the
    /// buffer's own declared format.
    private func pcmBuffer(from sb: CMSampleBuffer) -> AVAudioPCMBuffer? {
        guard let fmtDesc = CMSampleBufferGetFormatDescription(sb),
              let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(fmtDesc),
              let format = AVAudioFormat(streamDescription: asbd),
              let bb = CMSampleBufferGetDataBuffer(sb)
        else { return nil }

        let frames = AVAudioFrameCount(CMSampleBufferGetNumSamples(sb))
        guard let buf = AVAudioPCMBuffer(
            pcmFormat: format, frameCapacity: frames) else { return nil }
        buf.frameLength = frames

        var size = 0
        var data: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(
            bb, atOffset: 0, lengthAtOffsetOut: nil,
            totalLengthOut: &size, dataPointerOut: &data) == noErr,
            let src = data else { return nil }

        let abl = UnsafeMutableAudioBufferListPointer(
            buf.mutableAudioBufferList)
        var offset = 0
        for ab in abl {
            let n = min(Int(ab.mDataByteSize), size - offset)
            guard n > 0 else { break }
            memcpy(ab.mData, src + offset, n)
            offset += n
        }
        return buf
    }

    private func convert(_ buf: AVAudioPCMBuffer,
                         to format: AVAudioFormat,
                         converter: inout AVAudioConverter?)
        -> AVAudioPCMBuffer? {
        if buf.format == format { return buf }
        if converter == nil {
            converter = AVAudioConverter(from: buf.format, to: format)
        }
        guard let conv = converter else { return nil }
        let cap = AVAudioFrameCount(
            Double(buf.frameLength) * format.sampleRate
                / buf.format.sampleRate) + 1024
        guard let out = AVAudioPCMBuffer(
            pcmFormat: format, frameCapacity: cap) else { return nil }
        var error: NSError?
        var provided = false
        conv.convert(to: out, error: &error) { _, status in
            if provided {
                status.pointee = .noDataNow
                return nil
            }
            provided = true
            status.pointee = .haveData
            return buf
        }
        if error != nil { return nil }
        return out
    }

    private func applyGain(_ buf: AVAudioPCMBuffer, gain: Float) {
        guard gain != 1.0, let data = buf.floatChannelData else { return }
        for ch in 0..<Int(buf.format.channelCount) {
            var p = data[ch]
            for i in 0..<Int(buf.frameLength) {
                p[i] *= gain
            }
        }
    }

    /// Sum system tail into the mic buffer (in-place, clipped).
    private func mixInto(mic: AVAudioPCMBuffer,
                         sys: AVAudioPCMBuffer, sysGain: Float) {
        guard let micData = mic.floatChannelData,
              let sysData = sys.floatChannelData else { return }
        let frames = min(Int(mic.frameLength), Int(sys.frameLength))
        let chs = min(Int(mic.format.channelCount),
                      Int(sys.format.channelCount))
        for ch in 0..<chs {
            var d = micData[ch]
            var s = sysData[ch]
            for i in 0..<frames {
                let v = d[i] + s[i] * sysGain
                d[i] = max(-1, min(1, v))
            }
        }
    }

    /// Wrap a canonical PCM buffer in a CMSampleBuffer for the writer.
    private func sampleBuffer(from buf: AVAudioPCMBuffer,
                              pts: CMTime) -> CMSampleBuffer? {
        if mixingFormatDesc == nil {
            var asbd = AudioStreamBasicDescription(
                mSampleRate: 48000,
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat
                    | kAudioFormatFlagIsPacked
                    | kAudioFormatFlagIsNonInterleaved,
                mBytesPerPacket: 4,
                mFramesPerPacket: 1,
                mBytesPerFrame: 4,
                mChannelsPerFrame: 2,
                mBitsPerChannel: 32,
                mReserved: 0)
            var desc: CMAudioFormatDescription?
            CMAudioFormatDescriptionCreate(
                allocator: kCFAllocatorDefault,
                asbd: &asbd, layoutSize: 0, layout: nil,
                magicCookieSize: 0, magicCookie: nil,
                extensions: nil, formatDescriptionOut: &desc)
            mixingFormatDesc = desc
        }
        guard let desc = mixingFormatDesc else { return nil }

        let frames = Int(buf.frameLength)
        let bytesPerCh = frames * 4
        var bb: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil,
            blockLength: bytesPerCh * 2,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil, offsetToData: 0,
            dataLength: bytesPerCh * 2,
            flags: 0, blockBufferOut: &bb) == noErr, let bb else { return nil }

        for ch in 0..<2 {
            if let d = buf.floatChannelData?[min(ch, Int(buf.format.channelCount) - 1)] {
                CMBlockBufferReplaceDataBytes(
                    with: d, blockBuffer: bb,
                    offsetIntoDestination: ch * bytesPerCh,
                    dataLength: bytesPerCh)
            }
        }

        var sb: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: Int64(frames), timescale: 48000),
            presentationTimeStamp: pts,
            decodeTimeStamp: .invalid)
        var sizes = [bytesPerCh, bytesPerCh]
        CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb, formatDescription: desc,
            sampleCount: frames, sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 2, sampleSizeArray: &sizes,
            sampleBufferOut: &sb)
        return sb
    }
}

import AVFoundation
import CoreMedia

/// Mic capture (AVCaptureSession) + mix. All sources are converted to
/// one canonical format — 48 kHz stereo float32 — summed with gain and
/// emitted as CMSampleBuffers to the writer. Backup mic goes to a
/// separate callback (`.mic2.m4a` sidecar, never mixed).
final class AudioEngine: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate {

    /// Debug log — /tmp/sco-audio.log, truncated per session.
    static var debugLog = true
    static func dlog(_ s: String) {
        guard debugLog else { return }
        let line = "\(Date()): \(s)\n"
        let url = URL(fileURLWithPath: "/tmp/sco-audio.log")
        if let h = try? FileHandle(forWritingTo: url) {
            h.seekToEndOfFile(); h.write(line.data(using: .utf8)!)
            try? h.close()
        } else {
            try? line.write(to: url, atomically: true, encoding: .utf8)
        }
    }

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
        // Devices deliver int24 interleaved — AVAudioPCMBuffer/
        // AVAudioConverter reject it (paramErr -50). Request float32
        // deinterleaved; sample rate stays device-native, the converter
        // resamples to 48k.
        output.audioSettings = [
            AVFormatIDKey: kAudioFormatLinearPCM,
            AVLinearPCMBitDepthKey: 32,
            AVLinearPCMIsFloatKey: true,
            AVLinearPCMIsBigEndianKey: false,
            AVLinearPCMIsNonInterleaved: true,
        ]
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
        Self.dlog("startMic mic2=\(mic2) dev=\(dev.localizedName) fmt=\(dev.activeFormat)")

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

    private var cbCount = 0

    func captureOutput(_ output: AVCaptureOutput,
                       didOutput sampleBuffer: CMSampleBuffer,
                       from connection: AVCaptureConnection) {
        cbCount += 1
        guard let inBuf = pcmBuffer(from: sampleBuffer) else {
            if cbCount <= 5 {
                let d = CMSampleBufferGetFormatDescription(sampleBuffer)
                Self.dlog("cb#\(cbCount) pcmBuffer nil fmt=\(String(describing: d))")
            }
            return
        }
        if cbCount <= 5 {
            Self.dlog("cb#\(cbCount) fmt=\(inBuf.format) frames=\(inBuf.frameLength)")
        }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)

        if output === mic2Output {
            guard let conv = convert(inBuf, to: Self.targetFormat,
                                     converter: &mic2Converter)
            else { return }
            applyGain(conv, gain: mic2Gain)
            guard let sb = makePCMSampleBuffer(from: conv, pts: pts)
            else { return }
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
        guard let sb = makePCMSampleBuffer(from: mic, pts: pts) else { return }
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
        if let sb = makePCMSampleBuffer(from: sys, pts: pts) {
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

    /// Decode a CMSampleBuffer into a deinterleaved float32
    /// AVAudioPCMBuffer. Uses GetAudioBufferListWithRetainedBlockBuffer
    /// so the REAL channel layout drives the copy — the delivered
    /// block may be interleaved even when the ASBD says otherwise
    /// (observed: R channel = NaN garbage, L = LRLR → crackle).
    private func pcmBuffer(from sb: CMSampleBuffer) -> AVAudioPCMBuffer? {
        guard let fmtDesc = CMSampleBufferGetFormatDescription(sb),
              let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(fmtDesc)
        else { return nil }
        let a = asbd.pointee
        guard a.mFormatID == kAudioFormatLinearPCM,
              a.mFormatFlags & kAudioFormatFlagIsFloat != 0,
              let format = AVAudioFormat(
                  commonFormat: .pcmFormatFloat32,
                  sampleRate: a.mSampleRate,
                  channels: AVAudioChannelCount(a.mChannelsPerFrame),
                  interleaved: false)
        else {
            Self.dlog("pcmBuffer unsupported fmt flags=\(a.mFormatFlags) id=\(a.mFormatID)")
            return nil
        }
        let nCh = Int(a.mChannelsPerFrame)
        let frames = AVAudioFrameCount(CMSampleBufferGetNumSamples(sb))
        guard let buf = AVAudioPCMBuffer(
            pcmFormat: format, frameCapacity: frames) else { return nil }
        buf.frameLength = frames

        // Fetch the real AudioBufferList (two-call sizing idiom).
        var sizeNeeded = 0
        CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sb, bufferListSizeNeededOut: &sizeNeeded,
            bufferListOut: nil, bufferListSize: 0,
            blockBufferAllocator: nil, blockBufferMemoryAllocator: nil,
            flags: 0, blockBufferOut: nil)
        guard sizeNeeded > 0 else {
            Self.dlog("pcmBuffer abl size 0")
            return nil
        }
        let raw = UnsafeMutableRawPointer.allocate(
            byteCount: sizeNeeded,
            alignment: MemoryLayout<AudioBufferList>.alignment)
        defer { raw.deallocate() }
        let abl = raw.assumingMemoryBound(to: AudioBufferList.self)
        var bb: CMBlockBuffer?
        let rc = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sb, bufferListSizeNeededOut: nil,
            bufferListOut: abl, bufferListSize: sizeNeeded,
            blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: CMBlockBufferFlags(
                kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment),
            blockBufferOut: &bb)
        guard rc == noErr else {
            Self.dlog("pcmBuffer abl rc=\(rc)")
            return nil
        }
        let bufs = UnsafeMutableAudioBufferListPointer(abl)
        guard let dst = buf.floatChannelData else { return nil }
        let nf = Int(frames)

        if bufs.count == nCh {
            // Deinterleaved planes — straight per-channel copy.
            for ch in 0..<nCh {
                let n = min(Int(bufs[ch].mDataByteSize) / 4, nf)
                memcpy(dst[ch], bufs[ch].mData, n * 4)
            }
        } else if bufs.count == 1,
                  Int(bufs[0].mNumberChannels) == nCh {
            // Interleaved — deinterleave manually.
            let src = bufs[0].mData!.assumingMemoryBound(to: Float.self)
            for ch in 0..<nCh {
                for i in 0..<nf {
                    dst[ch][i] = src[i * nCh + ch]
                }
            }
        } else {
            Self.dlog("pcmBuffer layout bufs=\(bufs.count) ch=\(nCh)")
            return nil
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
        // One-shot convert(to:from:) returns paramErr on SRC (14.x).
        // Streaming block API: feed the buffer once, then noDataNow —
        // keeps converter state alive across chunks (endOfStream would
        // flush it dead, inputRanDry status is expected here).
        var err: NSError?
        var fed = false
        let status = conv.convert(to: out, error: &err) { _, st in
            if fed {
                st.pointee = .noDataNow
                return nil
            }
            fed = true
            st.pointee = .haveData
            return buf
        }
        if status == .error || err != nil {
            Self.dlog("convert fail err=\(err?.localizedDescription ?? "st=\(status.rawValue)")")
            return nil
        }
        guard out.frameLength > 0 else {
            Self.dlog("convert 0 frames in=\(buf.frameLength)")
            return nil
        }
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
    private func makePCMSampleBuffer(from buf: AVAudioPCMBuffer,
                              pts: CMTime) -> CMSampleBuffer? {
        if mixingFormatDesc == nil {
            var asbd = AudioStreamBasicDescription(
                mSampleRate: 48000,
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat
                    | kAudioFormatFlagIsPacked,
                mBytesPerPacket: 8,
                mFramesPerPacket: 1,
                mBytesPerFrame: 8,
                mChannelsPerFrame: 2,
                mBitsPerChannel: 32,
                mReserved: 0)
            var layout = AudioChannelLayout()
            layout.mChannelLayoutTag = kAudioChannelLayoutTag_Stereo
            var desc: CMAudioFormatDescription?
            let rc = CMAudioFormatDescriptionCreate(
                allocator: kCFAllocatorDefault,
                asbd: &asbd,
                layoutSize: MemoryLayout<AudioChannelLayout>.size,
                layout: &layout,
                magicCookieSize: 0, magicCookie: nil,
                extensions: nil, formatDescriptionOut: &desc)
            mixingFormatDesc = desc
            Self.dlog("mkpcm desc rc=\(rc)")
        }
        guard let desc = mixingFormatDesc else {
            Self.dlog("mkpcm desc nil")
            return nil
        }

        let frames = Int(buf.frameLength)
        guard let chData = buf.floatChannelData else {
            Self.dlog("mkpcm no channel data")
            return nil
        }

        // Interleaved stereo float32 in a plain CMBlockBuffer —
        // per-sample size derives from the ASBD (bytesPerFrame=8).
        let nCh = Int(buf.format.channelCount)
        var interleaved = [Float](repeating: 0, count: frames * 2)
        for ch in 0..<min(nCh, 2) {
            let src = chData[ch]
            for i in 0..<frames {
                interleaved[i * 2 + ch] = max(-1, min(1, src[i]))
            }
        }
        if nCh < 2 {
            for i in 0..<frames { interleaved[i * 2 + 1] = interleaved[i * 2] }
        }
        let totalBytes = frames * 8
        // Debug dump — raw program mix, /tmp/sco-mix.f32.
        interleaved.withUnsafeBytes { raw in
            let u = URL(fileURLWithPath: "/tmp/sco-mix.f32")
            if let h = try? FileHandle(forWritingTo: u) {
                h.seekToEndOfFile()
                h.write(Data(raw))
                try? h.close()
            } else {
                try? Data(raw).write(to: u)
            }
        }

        var bb: CMBlockBuffer?
        let bbRc = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil,
            blockLength: totalBytes,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil, offsetToData: 0,
            dataLength: totalBytes,
            flags: 0, blockBufferOut: &bb)
        guard bbRc == noErr, let bb else {
            Self.dlog("mkpcm blockbuf rc=\(bbRc)")
            return nil
        }
        interleaved.withUnsafeBytes { raw in
            CMBlockBufferReplaceDataBytes(
                with: raw.baseAddress!, blockBuffer: bb,
                offsetIntoDestination: 0, dataLength: totalBytes)
        }

        var sb: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: Int64(frames), timescale: 48000),
            presentationTimeStamp: pts,
            decodeTimeStamp: .invalid)
        let sbRc = CMSampleBufferCreate(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb, dataReady: true,
            makeDataReadyCallback: nil, refcon: nil,
            formatDescription: desc,
            sampleCount: frames, sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 0, sampleSizeArray: nil,
            sampleBufferOut: &sb)
        if sb == nil {
            Self.dlog("mkpcm sb rc=\(sbRc) frames=\(frames)")
        }
        return sb
    }
}

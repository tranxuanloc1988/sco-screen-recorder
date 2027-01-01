import CScoFFI
import CoreImage
import CoreMedia
import Foundation

/// Orchestrator — owns the Rust session handle and wires the native
/// bridges (capture / audio / camera / compositor / writer) into one
/// recording pipeline. All media flows off the main thread.
final class RecorderEngine {

    /// Runtime config assembled by the UI → JSON → sco_engine_create.
    struct Config {
        var profile: String = "auto"
        var output: URL
        var display: UInt32?
        var window: UInt32?
        var region: (UInt32, UInt32, UInt32, UInt32)?
        var audioMic: String?      // "" = default device
        var audioMicVolume: Float = 1.0
        var audioSystem: Bool = false
        var audioSystemVolume: Float = 1.0
        var audioMic2: String?
        var audioMic2Volume: Float = 1.0
        var camera: String?        // "" = default device
        var cameraOverlay: Compositor.OverlaySpec = .init()
        var countdownSecs: UInt32 = 0
        var showCursor: Bool = true
        var brandingHeader: String?
        var brandingFooter: String?
        var brandingOverlayLayout = false
        var hwTier: UInt8 = 0
        /// "h264" (default) or "hevc" — VideoToolbox via AVAssetWriter.
        var codec: String = "h264"
        /// Manual output overrides — nil = take from `profile`.
        /// All four are sent together; Rust validates the manual set.
        var width: Int?
        var height: Int?
        var fps: Int32?
        var bitrate: Int?

        var json: String {
            var d: [String: Any] = [
                "profile": profile,
                "output": output.path,
                "hw_tier": hwTier,
                "audio_system": audioSystem,
                "audio_mic_volume": audioMicVolume,
                "audio_system_volume": audioSystemVolume,
                "audio_mic2_volume": audioMic2Volume,
                "countdown_secs": countdownSecs,
                "show_cursor": showCursor,
            ]
            d["display"] = display.map { NSNumber(value: $0) } ?? NSNull()
            d["window"] = window.map { NSNumber(value: $0) } ?? NSNull()
            d["audio_mic"] = audioMic ?? NSNull()
            d["audio_mic2"] = audioMic2 ?? NSNull()
            d["camera"] = camera ?? NSNull()
            if let r = region {
                d["region"] = [r.0, r.1, r.2, r.3]
            }
            if let w = width, let h = height {
                // Rust applies the manual set only when "width" is sent.
                d["width"] = w
                d["height"] = h
                d["fps"] = Int(fps ?? 30)
                d["bitrate"] = bitrate ?? 6_000_000
            }
            return (try? String(
                data: JSONSerialization.data(withJSONObject: d),
                encoding: .utf8)) ?? "{}"
        }
    }

    private var handle: OpaquePointer?
    private var capture = CaptureEngine()
    private var audio = AudioEngine()
    private var camera: CameraEngine?
    private var compositor: Compositor?
    private var writer: MovieWriter?
    private var config: Config?
    private var lastPts: CMTime = .zero
    private var countdownTimer: Timer?
    /// Preview session adopted at record start (V3 warm handoff).
    var warmCamera: CameraEngine?
    /// Forwarded camera frames — keeps the preview panel live while
    /// recording (QuickRecorder parity: preview stays on screen).
    var cameraFrameSink: ((CIImage) -> Void)?

    /// Events hop to the caller's queue (main thread for the VM).
    var onEvent: (([String: Any]) -> Void)?

    // MARK: - Lifecycle

    /// Resolve the output filename: `<dir>/sco-rec-YYYYMMDD-HHMMSS.mp4`.
    static func defaultOutput(in dir: URL) -> URL {
        let f = DateFormatter()
        f.dateFormat = "yyyyMMdd-HHmmss"
        return dir.appendingPathComponent(
            "sco-rec-\(f.string(from: Date())).mp4")
    }

    /// Build + validate the session (Rust), wire the pipeline.
    func start(_ cfg: Config) throws {
        guard handle == nil else { return }

        // Rust session — validation errors surface here.
        let h = cfg.json.withCString { sco_engine_create($0) }
        guard let h else {
            let e = sco_last_error().map { String(cString: $0) } ?? "unknown"
            throw NSError(domain: "sco", code: 10, userInfo: [
                NSLocalizedDescriptionKey: e])
        }
        handle = h
        config = cfg

        let ctx = Unmanaged.passUnretained(self).toOpaque()
        sco_engine_on_event(h, { ctx, json in
            guard let ctx, let json else { return }
            let engine = Unmanaged<RecorderEngine>
                .fromOpaque(ctx).takeUnretainedValue()
            let s = String(cString: json)
            let obj = (try? JSONSerialization.jsonObject(
                with: Data(s.utf8))) as? [String: Any] ?? [:]
            engine.onEvent?(obj)
        }, ctx)

        // Native pipeline — PREPARING work.
        sco_engine_set_preparing(h, "opening devices")

        compositor = Compositor(
            width: resolvedWidth(cfg), height: resolvedHeight(cfg))
        if cfg.camera != nil {
            compositor?.overlay = cfg.cameraOverlay
        }
        if let path = cfg.brandingHeader {
            compositor?.header = try Compositor.loadBanner(
                path: path, opacityPct: 100, heightPx: nil,
                keepAspect: true, align: 0)
        }
        if let path = cfg.brandingFooter {
            compositor?.footer = try Compositor.loadBanner(
                path: path, opacityPct: 100, heightPx: nil,
                keepAspect: true, align: 0)
        }
        compositor?.bannerLayoutReserveSpace = !cfg.brandingOverlayLayout

        let wantAudio = cfg.audioMic != nil || cfg.audioSystem
        let w = try MovieWriter(
            finalURL: cfg.output,
            width: resolvedWidth(cfg), height: resolvedHeight(cfg),
            fps: resolvedFps(cfg), bitrate: resolvedBitrate(cfg),
            codec: cfg.codec,
            wantAudio: wantAudio, mic2: cfg.audioMic2 != nil)
        writer = w

        capture.onVideoFrame = { [weak self] pb, pts in
            self?.onVideoFrame(pb, pts: pts)
        }
        capture.onAudioBuffer = { [weak self] sb in
            self?.audio.feedSystemAudio(sb)
            if self?.audio.micActive == false {
                // system-audio-only: emit the tail as the program mix.
                self?.audio.flushSystemAudio(
                    pts: CMSampleBufferGetPresentationTimeStamp(sb))
            }
        }
        capture.onError = { [weak self] e in self?.fail(e) }
        audio.onMixed = { [weak self] sb in
            self?.writer?.appendAudio(sampleBuffer: sb)
            self?.stat("audio", 1)
            AudioEngine.dlog("onMixed append")
        }
        audio.onMic2 = { [weak self] sb in
            self?.writer?.appendMic2(sampleBuffer: sb)
        }
        audio.onError = { [weak self] e in self?.fail(e) }

        if let camId = cfg.camera {
            let cam = CameraEngine()
            // V3 parity: bad device id = hard PREPARING error.
            if !camId.isEmpty && !CameraEngine.deviceExists(id: camId) {
                throw NSError(domain: "sco", code: 11, userInfo: [
                    NSLocalizedDescriptionKey:
                        "camera device not present: \(camId)"])
            }
            try cam.start(deviceId: camId.isEmpty ? nil : camId,
                          warm: warmCamera)
            cam.onError = { [weak self] e in self?.fail(e) }
            cam.onFrame = { [weak self] img in
                self?.cameraFrameSink?(img)
            }
            camera = cam
        }

        if let mic = cfg.audioMic {
            try audio.startMic(
                deviceId: mic.isEmpty ? nil : mic,
                gain: cfg.audioMicVolume, mic2: false)
        }
        if let mic2 = cfg.audioMic2 {
            try audio.startMic(
                deviceId: mic2.isEmpty ? nil : mic2,
                gain: cfg.audioMic2Volume, mic2: true)
        }
        audio.setSystemGain(cfg.audioSystemVolume)

        let source: CaptureEngine.Source
        if let w = cfg.window {
            source = .window(w)
        } else if let r = cfg.region, let d = cfg.display {
            source = .region(d, CGRect(x: CGFloat(r.0), y: CGFloat(r.1),
                                       width: CGFloat(r.2),
                                       height: CGFloat(r.3)))
        } else {
            source = .display(cfg.display ?? CGMainDisplayID())
        }

        sco_engine_set_preparing(h, "starting capture")
        let showCursor = cfg.showCursor
        let wantSysAudio = cfg.audioSystem
        let fps = resolvedFps(cfg)
        let ow = resolvedWidth(cfg), oh = resolvedHeight(cfg)
        let cap = capture
        Task {
            do {
                try await cap.start(
                    source: source, showCursor: showCursor, fps: fps,
                    captureSystemAudio: wantSysAudio,
                    outWidth: ow, outHeight: oh)
            } catch {
                self.fail("capture: \(error.localizedDescription)")
            }
        }

        // Countdown → RECORDING.
        if cfg.countdownSecs > 0 {
            sco_engine_set_preparing(h, "countdown")
            var remaining = cfg.countdownSecs
            countdownTimer = Timer.scheduledTimer(
                withTimeInterval: 1, repeats: true) { [weak self] t in
                guard let self, let h = self.handle else {
                    t.invalidate()
                    return
                }
                remaining = remaining > 0 ? remaining - 1 : 0
                sco_engine_tick_countdown(h)
                sco_engine_set_preparing(
                    h, "starting in \(remaining)s")
                if remaining == 0 {
                    t.invalidate()
                    sco_engine_mark_recording(h)
                }
            }
        } else {
            sco_engine_mark_recording(h)
        }
    }

    private func onVideoFrame(_ pb: CVPixelBuffer, pts: CMTime) {
        guard let h = handle, sco_engine_state(h) == 1 else { return }
        lastPts = pts
        guard let comp = compositor,
              let out = comp.composite(source: pb,
                                       camera: camera?.latestFrame())
        else {
            stat("drop", 1)
            return
        }
        writer?.appendVideo(pixelBuffer: out, pts: pts)
        stat("capture", 1)
        stat("encode", 1)
    }

    func pause() {
        guard let h = handle, sco_engine_pause(h) else { return }
        writer?.pause(at: lastPts)
    }

    func resume() {
        guard let h = handle, sco_engine_resume(h) else { return }
        writer?.resume(at: lastPts)
    }

    /// Stop → FINALIZING → finalize container → mark_done/failed.
    func stop(completion: @escaping (String?) -> Void) {
        guard let h = handle else { return }
        sco_engine_stop(h)
        countdownTimer?.invalidate()
        capture.stop()
        audio.stop()
        camera?.stop()
        camera = nil
        let w = writer
        writer = nil
        Task {
            do {
                let url = try await w?.finalize()
                if let url {
                    url.path.withCString {
                        sco_engine_mark_done(h, $0)
                    }
                }
                completion(nil)
            } catch {
                self.fail("finalize: \(error.localizedDescription)")
                completion(error.localizedDescription)
            }
        }
    }

    /// Crash/abandon path — cancel writers, leave .part files.
    func abort() {
        capture.stop()
        audio.stop()
        camera?.stop()
        writer?.cancel()
        if let h = handle {
            sco_engine_mark_failed(h, "aborted")
        }
    }

    func reportJSON() -> String? {
        guard let h = handle,
              let p = sco_engine_report_json(h) else { return nil }
        defer { sco_str_free(p) }
        return String(cString: p)
    }

    func free() {
        if let h = handle {
            sco_engine_free(h)
            handle = nil
        }
    }

    private func stat(_ key: String, _ n: UInt64) {
        guard let h = handle else { return }
        key.withCString { sco_engine_stat_add(h, $0, n) }
    }

    private func fail(_ msg: String) {
        guard let h = handle else { return }
        sco_engine_mark_failed(h, msg)
        onEvent?(["type": "error", "value": msg])
    }

    // MARK: - Profile resolution (Rust owns the table)

    private var profileCache: [String: Any]?

    private func profileJSON(_ cfg: Config) -> [String: Any] {
        if let c = profileCache { return c }
        let result: [String: Any]
        if cfg.profile == "auto" {
            guard let p = sco_auto_profile_json(cfg.hwTier) else { return [:] }
            defer { sco_str_free(p) }
            result = (try? JSONSerialization.jsonObject(
                with: Data(String(cString: p).utf8)))
                as? [String: Any] ?? [:]
        } else {
            guard let all = sco_profiles_json() else { return [:] }
            defer { sco_str_free(all) }
            let arr = (try? JSONSerialization.jsonObject(
                with: Data(String(cString: all).utf8)))
                as? [[String: Any]] ?? []
            result = arr.first { ($0["name"] as? String) == cfg.profile }
                ?? arr.first { ($0["name"] as? String) == "std 1080p30" }
                ?? arr.first ?? [:]
        }
        profileCache = result
        return result
    }

    private func resolvedWidth(_ c: Config) -> Int {
        (profileJSON(c)["width"] as? Int) ?? 1920
    }
    private func resolvedHeight(_ c: Config) -> Int {
        (profileJSON(c)["height"] as? Int) ?? 1080
    }
    private func resolvedFps(_ c: Config) -> Int32 {
        Int32((profileJSON(c)["fps"] as? Int) ?? 30)
    }
    private func resolvedBitrate(_ c: Config) -> Int {
        (profileJSON(c)["bitrate"] as? Int) ?? 6_000_000
    }
}

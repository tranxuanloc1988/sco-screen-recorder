import CScoFFI
import Combine
import Foundation
import SwiftUI

/// Mirrors the Rust session state machine; driven by engine events
/// (arrive on engine threads — hop to MainActor here).
@MainActor
final class RecordingViewModel: ObservableObject {

    enum State: String {
        case idle, preparing, recording, paused, finalizing, done, failed
    }

    // Source selection
    enum SourceKind: String, CaseIterable, Identifiable {
        case display = "Display"
        case window = "Window"
        case region = "Region"
        var id: String { rawValue }
    }

    // MARK: - Published UI state

    @Published private(set) var state: State = .idle
    @Published private(set) var statusLine = "Ready"
    @Published private(set) var elapsedText = "00:00"
    @Published private(set) var lastError: String?
    @Published var outputURL: URL = FileManager.default
        .urls(for: .moviesDirectory, in: .userDomainMask).first
        ?? URL(fileURLWithPath: NSHomeDirectory())

    // Pickers
    @Published var sourceKind: SourceKind = .display
    @Published var displays: [Devices.DisplayItem] = []
    @Published var windows: [Devices.WindowItem] = []
    @Published var selectedDisplayID: UInt32?
    @Published var selectedWindowID: UInt32?
    @Published var regionX: Double = 0
    @Published var regionY: Double = 0
    @Published var regionW: Double = 1280
    @Published var regionH: Double = 720
    @Published var mics: [(id: String, name: String)] = []
    @Published var selectedMic: String?
    @Published var selectedMic2: String?
    @Published var micEnabled = false
    @Published var mic2Enabled = false
    @Published var systemAudioEnabled = false
    @Published var micVolume: Float = 1.0
    @Published var systemVolume: Float = 1.0
    @Published var cams: [(id: String, name: String)] = []
    @Published var selectedCam: String?
    @Published var camEnabled = false
    @Published var camMirror = false
    @Published var camShape = 0  // 0 rect, 1 circle, 2 rounded
    @Published var camSizePct: Double = 25
    @Published var profile = "auto"
    @Published var profileNames: [String] = ["auto"]
    @Published var countdownSecs: Int = 0
    @Published var showCursor = true
    @Published var headerPath = ""
    @Published var footerPath = ""

    var systemAudioSupported: Bool { AudioEngine.systemAudioSupported }
    var canStart: Bool { state == .idle || state == .done || state == .failed }
    var canPause: Bool { state == .recording }
    var canResume: Bool { state == .paused }
    var canStop: Bool { state == .recording || state == .paused }

    private var engine: RecorderEngine?
    private var tickTimer: Timer?

    init() {
        loadProfiles()
    }

    private func loadProfiles() {
        guard let p = sco_profiles_json() else { return }
        defer { sco_str_free(p) }
        if let arr = (try? JSONSerialization.jsonObject(
            with: Data(String(cString: p).utf8))) as? [[String: Any]] {
            profileNames = ["auto"] + arr.compactMap {
                $0["name"] as? String
            }
        }
    }

    /// Refresh device lists — called by the UI on appear / refresh.
    func refreshDevices() async {
        statusLine = "Enumerating…"
        do {
            displays = try await Devices.displays()
            windows = try await Devices.windows()
            if selectedDisplayID == nil {
                selectedDisplayID = displays.first(where: { $0.isMain })?.id
                    ?? displays.first?.id
            }
        } catch {
            statusLine = "Screen capture permission needed — grant in System Settings → Privacy & Security → Screen Recording"
            displays = []
            windows = []
        }
        mics = Devices.microphones().map {
            ($0.uniqueID, $0.localizedName)
        }
        cams = Devices.cameras().map {
            ($0.uniqueID, $0.localizedName)
        }
    }

    // MARK: - Controls

    func start() {
        lastError = nil
        var cfg = RecorderEngine.Config(
            profile: profile,
            output: RecorderEngine.defaultOutput(in: outputURL),
            hwTier: Devices.hardwareTier())
        switch sourceKind {
        case .display:
            cfg.display = selectedDisplayID
        case .window:
            cfg.window = selectedWindowID
        case .region:
            cfg.display = selectedDisplayID
            cfg.region = (UInt32(max(0, regionX)),
                          UInt32(max(0, regionY)),
                          UInt32(max(2, regionW)),
                          UInt32(max(2, regionH)))
        }
        cfg.audioMic = micEnabled ? (selectedMic ?? "") : nil
        cfg.audioMicVolume = micVolume
        cfg.audioSystem = systemAudioEnabled && systemAudioSupported
        cfg.audioSystemVolume = systemVolume
        cfg.audioMic2 = mic2Enabled ? (selectedMic2 ?? "") : nil
        cfg.camera = camEnabled ? (selectedCam ?? "") : nil
        cfg.cameraOverlay = Compositor.OverlaySpec(
            shape: [.rect, .circle, .rounded][camShape],
            sizeFrac: camSizePct / 100,
            mirror: camMirror)
        cfg.countdownSecs = UInt32(countdownSecs)
        cfg.showCursor = showCursor
        cfg.brandingHeader = headerPath.isEmpty ? nil : headerPath
        cfg.brandingFooter = footerPath.isEmpty ? nil : footerPath

        let e = RecorderEngine()
        e.onEvent = { [weak self] ev in
            guard let self else { return }
            let t = ev["type"] as? String ?? ""
            let v = ev["value"]
            Task { @MainActor in
                switch t {
                case "state":
                    if let s = v as? String {
                        self.apply(stateName: s)
                    }
                case "preparing":
                    self.statusLine = v as? String ?? self.statusLine
                case "error":
                    self.lastError = v as? String
                    self.statusLine = "Error: \(v as? String ?? "")"
                default:
                    break
                }
            }
        }
        do {
            try e.start(cfg)
            engine = e
            apply(stateName: "PREPARING")
            startTick()
        } catch {
            lastError = error.localizedDescription
            statusLine = "Error: \(error.localizedDescription)"
        }
    }

    func pause() { engine?.pause() }
    func resume() { engine?.resume() }

    func stop() {
        statusLine = "Finalizing…"
        engine?.stop { [weak self] err in
            Task { @MainActor in
                if let err {
                    self?.lastError = err
                    self?.statusLine = "Error: \(err)"
                }
                self?.engine?.free()
                self?.engine = nil
                self?.stopTick()
            }
        }
    }

    func applicationWillTerminate() {
        engine?.abort()
    }

    // MARK: - State mapping

    private func apply(stateName: String) {
        switch stateName {
        case "PREPARING":
            state = .preparing
            statusLine = "Preparing…"
        case "RECORDING":
            state = .recording
            statusLine = "Recording"
        case "PAUSED":
            state = .paused
            statusLine = "Paused"
        case "FINALIZING":
            state = .finalizing
            statusLine = "Finalizing…"
        case "DONE":
            state = .done
            statusLine = "Done — saved"
            stopTick()
            if let r = engine?.reportJSON(),
               let d = r.data(using: .utf8),
               let obj = try? JSONSerialization.jsonObject(with: d)
                   as? [String: Any],
               let out = obj["output"] as? String {
                statusLine = "Saved: \(out)"
            }
            engine?.free()
            engine = nil
        case "FAILED":
            state = .failed
            stopTick()
        default:
            break
        }
    }

    private func startTick() {
        tickTimer?.invalidate()
        tickTimer = Timer.scheduledTimer(
            withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            Task { @MainActor in
                guard let self, let e = self.engine else { return }
                let ms = e.reportJSON()
                    .flatMap { $0.data(using: .utf8) }
                    .flatMap {
                        (try? JSONSerialization.jsonObject(with: $0))
                            as? [String: Any]
                    }?["recording_ms"] as? Int ?? 0
                let s = ms / 1000
                self.elapsedText = String(
                    format: "%02d:%02d", s / 60, s % 60)
            }
        }
    }

    private func stopTick() {
        tickTimer?.invalidate()
        tickTimer = nil
    }
}

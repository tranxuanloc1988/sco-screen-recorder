import Combine
import Foundation

/// Mirrors the Rust session state machine; driven by engine events
/// arriving on a dedicated queue (never the main thread — hop here).
@MainActor
final class RecordingViewModel: ObservableObject {
    enum State { case idle, preparing, recording, paused, finalizing, failed }

    @Published private(set) var state: State = .idle
    @Published private(set) var statusLine = "Ready"

    var canStart: Bool { state == .idle || state == .failed }
    var canPause: Bool { state == .recording }
    var canResume: Bool { state == .paused }
    var canStop: Bool { state == .recording || state == .paused }

    func start() { /* TODO(P2): sco_session_start via EngineBridge */ }
    func pause() { /* TODO(P2) */ }
    func resume() { /* TODO(P2) */ }
    func stop() { /* TODO(P2) */ }
}

//! Session state machine — mirrors V3 `State` semantics.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use crate::config::{SessionConfig, SessionExtras};

/// V3 `recorder_core::State`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    /// Devices initializing; countdown may run. Nothing reaches the
    /// output timeline until t0 is armed.
    Preparing = 0,
    Recording = 1,
    Paused = 2,
    /// Stop requested; pipeline draining + finalize in progress.
    Finalizing = 3,
    Done = 4,
    /// Hard failure; report carries the error.
    Failed = 5,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Preparing => "PREPARING",
            Self::Recording => "RECORDING",
            Self::Paused => "PAUSED",
            Self::Finalizing => "FINALIZING",
            Self::Done => "DONE",
            Self::Failed => "FAILED",
        }
    }
}

/// Per-session latency / throughput evidence (V3 `LatencyStats`).
#[derive(Clone, Debug, Default)]
pub struct LatencyStats {
    pub capture_frames: u64,
    pub encoded_frames: u64,
    pub dropped_frames: u64,
    pub audio_samples: u64,
    pub max_queue_depth: usize,
}

/// Final report returned by `Session::wait` (V3 `SessionReport`).
#[derive(Clone, Debug)]
pub struct SessionReport {
    pub state: State,
    pub output: Option<std::path::PathBuf>,
    pub recording_ms: u64,
    pub paused_ms: u64,
    pub stats: LatencyStats,
    pub error: Option<String>,
}

/// Recording session — engine-neutral. The concrete pipeline
/// (capture/audio/camera/compositor/encoder backends) is injected by
/// the platform layer at `start_with`; this type owns the state
/// machine, clocks and stats only.
pub struct Session {
    state: AtomicU8,
    t0: Instant,
    // TODO(P2): pipeline handle, event channel, stats.
}

impl Session {
    /// V3 `Session::start` — builds a session; actual backend wiring
    /// lands in P2 (capture engine).
    pub fn start(_cfg: SessionConfig) -> Result<std::sync::Arc<Self>, String> {
        Err("macOS pipeline not implemented yet (P2)".into())
    }

    pub fn start_with(
        cfg: SessionConfig,
        _extras: SessionExtras,
    ) -> Result<std::sync::Arc<Self>, String> {
        Self::start(cfg)
    }

    pub fn state(&self) -> State {
        match self.state.load(Ordering::SeqCst) {
            0 => State::Preparing,
            1 => State::Recording,
            2 => State::Paused,
            3 => State::Finalizing,
            4 => State::Done,
            _ => State::Failed,
        }
    }
}

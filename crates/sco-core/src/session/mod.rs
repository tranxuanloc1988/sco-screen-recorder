//! Session state machine + clocks + stats — V3 `recorder-core`
//! semantics. Owns lifecycle only; the platform layer (Swift) runs the
//! media path and reports stats/events back.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::{SessionConfig, SessionExtras};
use crate::events::SessionEvent;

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

/// Per-session evidence (V3 `LatencyStats`).
#[derive(Clone, Debug, Default)]
pub struct LatencyStats {
    pub capture_frames: u64,
    pub encoded_frames: u64,
    pub dropped_frames: u64,
    pub audio_buffers: u64,
    pub max_queue_depth: usize,
}

/// Final report (V3 `SessionReport`).
#[derive(Clone, Debug)]
pub struct SessionReport {
    pub state: State,
    pub output: Option<PathBuf>,
    pub recording_ms: u64,
    pub paused_ms: u64,
    pub stats: LatencyStats,
    pub error: Option<String>,
}

struct Clocks {
    /// Armed when capture actually starts (after countdown).
    t0: Option<Instant>,
    /// Accumulated pause time — subtracted from recording_ms.
    paused_total: Duration,
    paused_at: Option<Instant>,
}

type EventSink = Box<dyn FnMut(SessionEvent) + Send>;

/// Recording session — engine-neutral orchestration core.
pub struct Session {
    cfg: SessionConfig,
    #[allow(dead_code)]
    extras: SessionExtras,
    state: AtomicU8,
    clocks: Mutex<Clocks>,
    stats: Stats,
    sink: Mutex<Option<EventSink>>,
    preparing_status: Mutex<String>,
    countdown_remaining: AtomicU8,
    error: Mutex<Option<String>>,
    output_final: Mutex<Option<PathBuf>>,
}

#[derive(Default)]
struct Stats {
    capture_frames: AtomicU64,
    encoded_frames: AtomicU64,
    dropped_frames: AtomicU64,
    audio_buffers: AtomicU64,
    max_queue_depth: AtomicU64,
}

impl Session {
    /// Create + validate config, enter PREPARING. Backend wiring is the
    /// platform layer's job; `Session::start` only gates the lifecycle.
    pub fn start(cfg: SessionConfig) -> Result<std::sync::Arc<Self>, String> {
        Self::start_with(cfg, SessionExtras::default())
    }

    pub fn start_with(
        cfg: SessionConfig,
        extras: SessionExtras,
    ) -> Result<std::sync::Arc<Self>, String> {
        validate(&cfg)?;
        let s = Self {
            state: AtomicU8::new(State::Preparing as u8),
            countdown_remaining: AtomicU8::new(cfg.countdown_secs.min(255) as u8),
            cfg,
            extras,
            clocks: Mutex::new(Clocks {
                t0: None,
                paused_total: Duration::ZERO,
                paused_at: None,
            }),
            stats: Stats::default(),
            sink: Mutex::new(None),
            preparing_status: Mutex::new("initializing".into()),
            error: Mutex::new(None),
            output_final: Mutex::new(None),
        };
        Ok(std::sync::Arc::new(s))
    }

    pub fn set_event_sink(&self, sink: EventSink) {
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    fn emit(&self, ev: SessionEvent) {
        let mut g = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = g.as_mut() {
            s(ev);
        }
    }

    fn transition(&self, to: State) {
        self.state.store(to as u8, Ordering::SeqCst);
        self.emit(SessionEvent::StateChanged(to));
    }

    /// Platform calls when devices are ready and countdown (if any) is
    /// done — arms the media clock, enters RECORDING.
    pub fn mark_recording(&self) {
        let mut c = self.clocks.lock().unwrap_or_else(|e| e.into_inner());
        if c.t0.is_none() {
            c.t0 = Some(Instant::now());
            drop(c);
            self.transition(State::Recording);
        }
    }

    /// Countdown tick — platform drives, core exposes remaining.
    pub fn tick_countdown(&self) {
        let _ = self
            .countdown_remaining
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                Some(v.saturating_sub(1))
            });
    }

    pub fn countdown_remaining(&self) -> Option<u32> {
        let v = self.countdown_remaining.load(Ordering::SeqCst);
        (self.state() == State::Preparing && v > 0).then_some(v as u32)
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

    /// V3 `pause` — only from RECORDING.
    pub fn pause(&self) -> bool {
        if self.state() != State::Recording {
            return false;
        }
        let mut c = self.clocks.lock().unwrap_or_else(|e| e.into_inner());
        c.paused_at = Some(Instant::now());
        drop(c);
        self.transition(State::Paused);
        true
    }

    /// V3 `resume` — only from PAUSED.
    pub fn resume(&self) -> bool {
        if self.state() != State::Paused {
            return false;
        }
        let mut c = self.clocks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = c.paused_at.take() {
            c.paused_total += at.elapsed();
        }
        drop(c);
        self.transition(State::Recording);
        true
    }

    pub fn is_paused(&self) -> bool {
        self.state() == State::Paused
    }

    /// Stop: RECORDING/PAUSED/PREPARING → FINALIZING. Platform then
    /// drains, finalizes the container and calls `mark_done`/`mark_failed`.
    pub fn stop(&self) {
        match self.state() {
            State::Recording | State::Paused | State::Preparing => {
                // Close out any open pause before the clocks freeze.
                let mut c = self.clocks.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(at) = c.paused_at.take() {
                    c.paused_total += at.elapsed();
                }
                drop(c);
                self.transition(State::Finalizing);
            }
            _ => {}
        }
    }

    /// Platform reports successful finalize (`.part` renamed to final).
    pub fn mark_done(&self, final_path: PathBuf) {
        *self.output_final.lock().unwrap_or_else(|e| e.into_inner()) = Some(final_path);
        self.transition(State::Done);
    }

    /// Platform reports a hard failure anywhere in the pipeline.
    pub fn mark_failed(&self, msg: impl Into<String>) {
        let m = msg.into();
        *self.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.clone());
        self.emit(SessionEvent::Error(m));
        self.transition(State::Failed);
    }

    /// PREPARING status line (V3 `preparing_status`).
    pub fn set_preparing_status(&self, s: impl Into<String>) {
        let s = s.into();
        *self.preparing_status.lock().unwrap_or_else(|e| e.into_inner()) = s.clone();
        self.emit(SessionEvent::PreparingStatus(s));
    }

    pub fn preparing_status(&self) -> String {
        self.preparing_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Stats ingestion from the platform layer.
    pub fn add_capture_frames(&self, n: u64) {
        self.stats.capture_frames.fetch_add(n, Ordering::Relaxed);
    }
    pub fn add_encoded_frames(&self, n: u64) {
        self.stats.encoded_frames.fetch_add(n, Ordering::Relaxed);
    }
    pub fn add_dropped_frames(&self, n: u64) {
        self.stats.dropped_frames.fetch_add(n, Ordering::Relaxed);
    }
    pub fn add_audio_buffers(&self, n: u64) {
        self.stats.audio_buffers.fetch_add(n, Ordering::Relaxed);
    }
    pub fn observe_queue_depth(&self, d: u64) {
        self.stats.max_queue_depth.fetch_max(d, Ordering::Relaxed);
    }

    fn stats_snapshot(&self) -> LatencyStats {
        LatencyStats {
            capture_frames: self.stats.capture_frames.load(Ordering::Relaxed),
            encoded_frames: self.stats.encoded_frames.load(Ordering::Relaxed),
            dropped_frames: self.stats.dropped_frames.load(Ordering::Relaxed),
            audio_buffers: self.stats.audio_buffers.load(Ordering::Relaxed),
            max_queue_depth: self.stats.max_queue_depth.load(Ordering::Relaxed) as usize,
        }
    }

    /// V3 `recording_ms` — media time excluding pauses; 0 until t0.
    pub fn recording_ms(&self) -> u64 {
        let c = self.clocks.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t0) = c.t0 else { return 0 };
        let mut paused = c.paused_total;
        if let Some(at) = c.paused_at {
            paused += at.elapsed();
        }
        t0.elapsed().saturating_sub(paused).as_millis() as u64
    }

    pub fn paused_ms(&self) -> u64 {
        let c = self.clocks.lock().unwrap_or_else(|e| e.into_inner());
        let mut p = c.paused_total;
        if let Some(at) = c.paused_at {
            p += at.elapsed();
        }
        p.as_millis() as u64
    }

    /// V3 `wait` — snapshot report (blocking drain is platform-side).
    pub fn wait(&self) -> SessionReport {
        SessionReport {
            state: self.state(),
            output: self
                .output_final
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            recording_ms: self.recording_ms(),
            paused_ms: self.paused_ms(),
            stats: self.stats_snapshot(),
            error: self.error.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }

    pub fn output_path(&self) -> &PathBuf {
        &self.cfg.output
    }

    /// The `.part.<ext>` staging path written during recording.
    pub fn part_path(&self) -> PathBuf {
        let o = &self.cfg.output;
        let stem = o.with_extension("");
        let ext = o.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
        stem.with_extension(format!("part.{ext}"))
    }
}

/// Config validation — hard PREPARING errors (V3 semantics: no silent
/// drops, mutually exclusive sources, file existence where required).
fn validate(cfg: &SessionConfig) -> Result<(), String> {
    if cfg.window.is_some() && (cfg.display.is_some() || cfg.region.is_some()) {
        return Err("window capture is mutually exclusive with display/region".into());
    }
    if cfg.region.is_some() && cfg.display.is_none() {
        return Err("region requires a display source".into());
    }
    for (name, spec) in [
        ("audio_mic", &cfg.audio_mic),
        ("audio_mic2", &cfg.audio_mic2),
        ("camera", &cfg.camera),
    ] {
        if let Some(id) = spec {
            if id.trim().is_empty() && *spec != Some(String::new()) {
                let _ = name; // Some("") = default device — allowed
            }
        }
    }
    crate::config::profiles::validate_manual_override(
        cfg.profile.width,
        cfg.profile.height,
        cfg.profile.fps,
        cfg.profile.bitrate,
    )
    .map_err(|e| format!("profile: {e}"))?;
    if let Some(parent) = cfg.output.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(format!("output directory does not exist: {}", parent.display()));
        }
    }
    Ok(())
}

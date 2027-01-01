//! Unified recording engine — single session lifecycle, per-component
//! backend configuration from `recording-profiles`. D4 configures the
//! CPU compatibility path: GDI capture → CPU compositor → SW H.264 MFT.
//!
//! State machine:
//!   Idle → Preparing → Recording → Stopping → Finalizing → Completed
//!                                  ↘ (any error) → Error
//!
//! Guarantees:
//! - One recording session per process (global guard — concurrent
//!   `start` is rejected).
//! - Idempotent `stop()`; bounded shutdown (queue drains, one Finalize,
//!   threads joined).
//! - Monotonic session clock; sample timestamps are capture-slot based,
//!   so a dropped frame leaves a real gap — durations stay correct.
//! - Output written to `<name>.part`, renamed to final only after a
//!   successful Finalize; on failure `.part` remains as evidence.
//! - Bounded queue between capture and encode; backpressure drops the
//!   newest frame at input (counted) — never unbounded growth.
//! - No busy-wait: capture paced by absolute-deadline sleep.
//! - No silent backend fallback: the live MFT is verified after the
//!   first sample; an `sw` profile landing on an `hw` MFT is an error.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use capture_audio::{qpc_100ns, AudioCapture, Flow as AudioFlow};
use capture_camera::CameraCapture;
use capture_screen::{input as mouse_input, GdiCapture, Monitor};
use capture_wgc::{GpuFrame, WgcCapture};
use compositor::{BrandingConfig, CpuCompositor};
// Shared overlay contract — same type the GUI preview draws from.
pub use compositor::{center_crop_square, CameraOverlayConfig, CameraPosition, CameraShape};
// Branding + mouse-effects contracts (GUI maps settings → these).
pub use compositor::{
    BrandingLayout, ClickFxConfig, HAlign, HighlightCfg, MouseButton, MouseFxConfig,
};
use compositor_d3d11::GpuCompositor;
use d3d11_core::Device;
use frame_pool::{Frame, FramePool};
use media_encoder::{encoder_table, mf_startup, Mp4Validation, Sink, SinkConfig, WriteDiag};
use recording_profiles::{CaptureBackend, CompositorBackend, EncoderBackend, Profile};

mod mic2out;
mod procstats;
pub mod recovery;

pub use mic2out::Mic2Stats;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Idle = 0,
    Preparing = 1,
    Recording = 2,
    Stopping = 3,
    Finalizing = 4,
    Completed = 5,
    Error = 6,
    /// F4: slot freeze — capture suspended, media clock held at the
    /// pause boundary; no phantom media is emitted for the span.
    Paused = 7,
}

impl State {
    fn from_u8(v: u8) -> State {
        match v {
            1 => State::Preparing,
            2 => State::Recording,
            3 => State::Stopping,
            4 => State::Finalizing,
            5 => State::Completed,
            6 => State::Error,
            7 => State::Paused,
            _ => State::Idle,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            State::Idle => "IDLE",
            State::Preparing => "PREPARING",
            State::Recording => "RECORDING",
            State::Stopping => "STOPPING",
            State::Finalizing => "FINALIZING",
            State::Completed => "COMPLETED",
            State::Error => "ERROR",
            State::Paused => "PAUSED",
        }
    }
}

/// One-session-per-process guard (concurrent sessions are rejected).
static SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);

pub struct SessionConfig {
    pub profile: Profile,
    /// Final output path; recording writes `<name>.part.mp4` first.
    pub output: PathBuf,
    /// Monitor device name (`\\.\DISPLAY1`); None = primary.
    pub monitor: Option<String>,
    /// F1: capture this window (HWND) instead of a monitor (WGC only).
    /// Mutually exclusive with `monitor`/`region`; no fallback when the
    /// window dies — the session errors and finalizes.
    pub window: Option<isize>,
    /// F1: crop rect (x,y,w,h) in capture-source physical pixels —
    /// region recording. Applied in the compositor; out dims unchanged.
    pub region: Option<(u32, u32, u32, u32)>,
    /// Controlled fault injection for the failure-injection matrix —
    /// exercises the real error/cleanup path without touching disk or
    /// hardware. Never enabled in production sessions.
    pub fault: Fault,
    /// Optional per-sample resource CSV (time-series evidence for
    /// memory-growth evaluation, section H of the D4 directive).
    pub metrics_csv: Option<PathBuf>,
    /// F2: record microphone — None = off, Some(id) or Some("") for the
    /// system default capture endpoint.
    pub audio_mic: Option<String>,
    /// F2: record system audio (WASAPI loopback).
    pub audio_system: bool,
    /// F2: render endpoint id for loopback; None/empty = system default.
    pub audio_system_device: Option<String>,
    /// F2: linear capture gain, 1.0 = unity (UI volume/mix control).
    pub audio_mic_volume: f32,
    /// F2: linear loopback gain, 1.0 = unity.
    pub audio_system_volume: f32,
    /// Backup mic — a SECOND capture endpoint recorded alongside mic1
    /// but NOT mixed into the mp4: its packets go to a separate
    /// `<stem>.mic2.m4a` (AAC at the native device rate/channels)
    /// next to the video. Same semantics as `audio_mic`: Some("") =
    /// system default endpoint; an init failure is a hard PREPARING
    /// error.
    pub audio_mic2: Option<String>,
    /// Backup mic linear gain for the .mic2.m4a, 1.0 = unity.
    pub audio_mic2_volume: f32,
    /// F3: record a webcam overlay — None = off, Some(id) or Some("")
    /// for the first/default video capture device. A device id that
    /// fails the fast presence check is a hard PREPARING error (no
    /// silent drop); device open/negotiation then runs async — the
    /// overlay simply appears when frames start arriving.
    pub camera: Option<String>,
    /// F5: pre-opened feed for the same `camera` device (GUI warm
    /// capture / preview handoff). When set, the session ADOPTS this
    /// feed instead of opening the device again — a warm camera skips
    /// the ~19 s USB negotiate that otherwise holds the readiness
    /// gate in PREPARING. Ignored (fresh open) when the feed is dead
    /// or bound to a different device id.
    pub camera_warm: Option<Arc<CameraCapture>>,
    /// F3: full camera overlay appearance — shape, position preset or
    /// custom rect, size %, margin, corner radius, border and mirror.
    /// Only consulted when `camera` is Some; the default is the
    /// legacy look (rectangle, bottom-right, 25% width, aspect-fit).
    pub camera_overlay: CameraOverlayConfig,
    /// F4: seconds to count down inside PREPARING before the capture
    /// loop starts (0 = off). Device init happens first; the media
    /// clock (t0) is only armed after the countdown, so nothing leaks
    /// into the output timeline.
    pub countdown_secs: u32,
    /// F4: include the system cursor in the captured frames. WGC draws
    /// the cursor itself (toggled via SetIsCursorCaptureEnabled); the
    /// GDI/BitBlt path rasterizes it into the DIB between the BitBlt
    /// and the frame copy (DrawIconEx at ptScreenPos−hotspot−monitor
    /// origin — F5 fix, no longer a no-op there).
    pub show_cursor: bool,
}

/// Optional session extras — branding + mouse effects. Kept separate
/// from `SessionConfig` (which callers build as an exhaustive literal)
/// so existing constructions compile unchanged; `Session::start(cfg)`
/// is exactly `start_with(cfg, SessionExtras::default())`.
#[derive(Clone, Debug, Default)]
pub struct SessionExtras {
    /// Header/footer banners. File paths are decoded once in
    /// PREPARING — a missing/corrupt file is a hard error naming the
    /// path (never silently disabled).
    pub branding: Option<BrandingSpec>,
    /// Mouse effects: halo, click ripples, compositor-drawn cursor.
    /// When enabled with a WGC backend, WGC's native cursor capture
    /// is turned OFF and everything is drawn in the compositor
    /// (no double-draw); when None the legacy paths are untouched.
    pub mouse_fx: Option<MouseFxConfig>,
}

/// Branding parameters the session is given (files, not pixels —
/// decode happens in PREPARING via `compositor::load_banner`).
#[derive(Clone, Debug, Default)]
pub struct BrandingSpec {
    pub header: Option<BannerSpec>,
    pub footer: Option<BannerSpec>,
    /// `ReserveSpace` (default) splits the canvas into bands and
    /// letterboxes the screen into the middle; `Overlay` pins banners
    /// over the top/bottom edges of the full content.
    pub layout: BrandingLayout,
}

/// One banner source: an image file + draw parameters.
#[derive(Clone, Debug)]
pub struct BannerSpec {
    /// PNG / JPEG / WebP path.
    pub path: PathBuf,
    /// 0..=100 — combined with the image's own alpha at draw time.
    pub opacity_pct: u32,
    /// Fixed banner height in output px; None = scaled-to-width
    /// aspect height.
    pub height_px: Option<u32>,
    /// true = preserve aspect (never distort); false = stretch to
    /// the canvas width.
    pub keep_aspect: bool,
    pub h_align: HAlign,
}

impl BannerSpec {
    pub fn new(path: PathBuf, opacity_pct: u32, height_px: Option<u32>) -> Self {
        Self {
            path,
            opacity_pct,
            height_px,
            keep_aspect: true,
            h_align: HAlign::Center,
        }
    }
}

/// Fault-injection points inside the pipeline.
#[derive(Clone, Debug)]
pub enum Fault {
    None,
    /// Simulate disk-full after N encoded samples (encoder errors).
    DiskFullAtSample(u64),
    /// Simulate encoder runtime failure after N samples.
    EncodeErrorAtSample(u64),
    /// Simulate capture device failure after N grabs.
    CaptureErrorAtSample(u64),
    /// Simulate disk-full surfacing at Finalize/publish.
    DiskFullAtFinalize,
    /// Simulate encoder init failure (before BeginWriting path).
    EncoderInitFailure,
    /// Simulate D3D11 device creation failure.
    DeviceInitFailure,
    /// Simulate WGC session init failure.
    WgcInitFailure,
    /// Simulate GPU device-removed after N captured frames.
    DeviceRemovedAt(u64),
    /// Simulate the target monitor disappearing (liveness check fails).
    MonitorLost,
}

struct Shared {
    state: AtomicU8,
    /// Session stop flag — shared with device-init waits (e.g. camera
    /// negotiation) so `stop()` aborts a stuck PREPARING promptly.
    stop: Arc<AtomicBool>,
    queued: AtomicU64,
    queue_hwm: AtomicU64,
    capture_attempts: AtomicU64,
    captured: AtomicU64,
    capture_failures: AtomicU64,
    pool_drops: AtomicU64,
    queue_drops: AtomicU64,
    written: AtomicU64,
    /// WGC: polls with no frame (static screen — not a defect).
    no_change: AtomicU64,
    /// WGC: frames superseded before consumption (drain keeps newest).
    stale_drops: AtomicU64,
    /// GPU texture pool in-use high-water.
    gpu_pool_hwm: AtomicU64,
    /// Recording-phase end on the session clock (100ns) — set by the
    /// capture thread when its loop exits; the encoder uses it as the
    /// last sample's duration end. Arc'd so the mic2 wav drain thread
    /// can clip its tail to the same boundary.
    rec_end_100ns: Arc<AtomicU64>,
    /// Peak DXGI local/shared video-memory usage (bytes) — sampled on
    /// the monitor-alive cadence in GPU sessions.
    gpu_mem_local_peak: AtomicU64,
    gpu_mem_shared_peak: AtomicU64,
    // --- F4 pause / countdown state ---
    /// Session pause flag shared with every AudioCapture thread —
    /// while set, audio packets are drained-but-discarded at source.
    paused: Arc<AtomicBool>,
    /// QPC (100ns) at which the CURRENT pause began; 0 = not paused.
    /// Written before `paused` flips so the media clock freezes at
    /// exactly this instant.
    pause_begin_100ns: AtomicI64,
    /// Sum of all completed pause spans on the media clock (100ns).
    paused_total_100ns: AtomicI64,
    /// Session media origin (QPC 100ns) — armed at RECORDING entry.
    t0_qpc_100ns: AtomicI64,
    /// F4: countdown seconds still to run inside PREPARING; 0 = done.
    countdown_remaining_secs: AtomicI64,
    /// Number of pause→resume cycles this session.
    pause_events: AtomicU64,
    /// Mouse-fx: click events that landed inside the capture area
    /// and produced a ripple.
    mouse_clicks: AtomicU64,
    // --- Recording-readiness gate (P0) ---
    /// Sources the PREPARING gate is still waiting on: bit0 screen,
    /// bit1 camera, bit2 audio, bit3 encoder. 0 = gate not entered or
    /// passed. Drives the status line (`preparing_status`).
    gate_pending: AtomicU8,
    /// ms from pipeline start until the screen capture delivered its
    /// first frame; u64::MAX while pending.
    screen_ready_ms: AtomicU64,
    /// ms until every enabled audio endpoint delivered a packet.
    audio_ready_ms: AtomicU64,
    /// Encoder thread finished sink+compositor init (pre-t0).
    enc_ready: AtomicBool,
    /// WriteSample diagnostics shared with the media sink — the
    /// watchdog reads which stream is parked inside WriteSample and
    /// since when; the sampler reports it on the [stats] line.
    ws_diag: Arc<WriteDiag>,
    /// Encoder flagged stalled: a WriteSample parked >10s, or
    /// `written` froze >10s while input kept arriving. Latched — once
    /// set it stays (evidence); the stop path uses it to skip the
    /// doomed drain and salvage the fMP4 fragment immediately.
    enc_stalled: AtomicBool,
    /// Mixed audio blocks dropped because the audio pump channel was
    /// full (pump backpressure — encoder output already lost).
    audio_pump_drops: AtomicU64,
    err: Mutex<Option<String>>,
}

/// F4 pure clock rule — media time = real time minus ALL paused wall
/// time. While a pause is in progress the value freezes at the pause
/// boundary (`pause_begin - t0 - completed`), so consumers reading the
/// clock during the pause see a constant.
fn media_ts_100ns(qpc_now: i64, t0: i64, paused_total: i64, pause_begin: i64) -> i64 {
    let effective = if pause_begin != 0 {
        pause_begin
    } else {
        qpc_now
    };
    effective - t0 - paused_total
}

impl Shared {
    fn set_state(&self, s: State) {
        self.state.store(s as u8, Ordering::SeqCst);
    }
    fn state(&self) -> State {
        State::from_u8(self.state.load(Ordering::SeqCst))
    }
    fn fail(&self, e: impl Into<String>) {
        *self.err.lock().unwrap() = Some(e.into());
        self.set_state(State::Error);
        self.stop.store(true, Ordering::SeqCst);
    }
    /// F4: session media time right now (100ns). Frozen while paused.
    fn media_now_100ns(&self) -> i64 {
        media_ts_100ns(
            qpc_100ns(),
            self.t0_qpc_100ns.load(Ordering::Relaxed),
            self.paused_total_100ns.load(Ordering::Relaxed),
            self.pause_begin_100ns.load(Ordering::Relaxed),
        )
    }
    fn is_paused(&self) -> bool {
        self.pause_begin_100ns.load(Ordering::Relaxed) != 0
    }
    /// Total paused wall time so far (100ns) — completed spans plus
    /// the in-progress one.
    fn paused_elapsed_100ns(&self) -> i64 {
        let total = self.paused_total_100ns.load(Ordering::Relaxed);
        let pb = self.pause_begin_100ns.load(Ordering::Relaxed);
        if pb != 0 {
            total + (qpc_100ns() - pb).max(0)
        } else {
            total
        }
    }
}

#[derive(Default, Clone)]
pub struct LatencyStats {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub avg_ms: f64,
    pub max_ms: u64,
    pub samples: u64,
}

fn percentiles(v: &mut [u64]) -> LatencyStats {
    if v.is_empty() {
        return LatencyStats::default();
    }
    v.sort_unstable();
    let at = |p: f64| v[((v.len() - 1) as f64 * p) as usize] as f64;
    LatencyStats {
        p50_ms: at(0.50),
        p95_ms: at(0.95),
        p99_ms: at(0.99),
        avg_ms: v.iter().sum::<u64>() as f64 / v.len() as f64,
        max_ms: *v.last().unwrap(),
        samples: v.len() as u64,
    }
}

#[derive(Clone)]
pub struct SessionReport {
    pub final_state: State,
    pub error: Option<String>,
    pub monitor: Monitor,
    /// F1: what was captured — "monitor X" / "window 0xHWND" /
    /// "region x,y,w,h". Never implies a mid-session target switch.
    pub capture_target: String,
    pub profile_name: String,
    /// Verified MFT friendly name (+[hw]/[sw]); never assumed.
    pub encoder_name: Option<String>,
    pub encoder_verified_hw: Option<bool>,
    // --- Frame accounting (section C — each category separate) ---
    /// Slot boundaries elapsed during RECORDING (wall/interval).
    pub scheduled_slots: u64,
    /// grab() calls issued.
    pub capture_attempts: u64,
    /// Successful grabs.
    pub frames_captured: u64,
    /// scheduled_slots - capture_attempts (deadline missed entirely).
    pub missed_capture_slots: u64,
    /// grab() errors.
    pub capture_failures: u64,
    /// acquire() returned None (pool exhausted).
    pub pool_drops: u64,
    /// try_send on full queue (backpressure policy drop).
    pub queue_drops: u64,
    /// Sum of every drop category.
    pub frames_dropped: u64,
    /// WriteSample calls = encoder input frames.
    pub frames_written: u64,
    /// Samples read back from the produced mp4.
    pub mp4_samples: u32,
    /// output_samples - encoded_input, ONLY when verified positive
    /// (muxer padding / duplicated frames evidence).
    pub duplicated_frames: i64,
    pub queue_high_water: u64,
    pub capture_ms: LatencyStats,
    pub composite_ms: LatencyStats,
    pub encode_ms: LatencyStats,
    /// Wall seconds PREPARING→post-Finalize (includes startup+finalize).
    pub wall_s: f64,
    /// RECORDING-phase wall duration — the duration the video must match.
    pub recording_wall_ms: u64,
    /// Read-back mp4 duration in ms.
    pub output_media_duration_ms: u64,
    /// |recording_wall - output_media| in ms.
    pub duration_error_ms: u64,
    /// Gate: error <= max(2 frame intervals, 100ms).
    pub duration_gate_pass: bool,
    /// Capture throughput class: OK / CAPTURE-BOUND / DEGRADED —
    /// functional PASS (valid file) never implies performance PASS.
    pub capture_status: String,
    pub actual_capture_fps: f64,
    pub encoder_init_ms: u64,
    pub finalize_ms: u64,
    pub output_path: PathBuf,
    pub output_bytes: u64,
    /// Read-back validation of the produced mp4 (kept for compat).
    pub mp4_duration_s: f64,
    pub cpu_pct_avg: f64,
    pub cpu_pct_peak: f64,
    pub ws_avg_mb: u64,
    pub ws_peak_mb: u64,
    pub private_peak_mb: u64,
    pub gdi_handles_start: u32,
    pub gdi_handles_end: u32,
    pub gdi_handles_peak: u32,
    pub proc_handles_peak: u32,
    pub threads_peak: u32,
    // --- D5 GPU diagnostics ---
    /// Backend triple actually used, e.g. "wgc+d3d11+hwmft".
    pub backend_combo: String,
    /// GPU adapter description when a D3D11 device was created.
    pub gpu_adapter: String,
    /// Adapter-reported dedicated video memory (MB) — device budget,
    /// NOT a usage counter.
    pub gpu_dedicated_mem_mb: u64,
    /// GPU Video Encode utilization — NOT AVAILABLE until PDH counters
    /// are implemented; never reported as 0.
    pub gpu_video_encode: String,
    /// Input transport actually negotiated to the encoder:
    /// "dxgi-surface", "readback (…UNSUPPORTED…)", or "cpu-buffer".
    /// Zero-copy is claimed ONLY on the verified dxgi-surface path.
    pub gpu_input_path: String,
    /// GPU→CPU readback latency (when the pipeline stage needed it).
    pub readback_ms: LatencyStats,
    /// CPU→GPU upload latency.
    pub upload_ms: LatencyStats,
    /// GPU BGRA→NV12 conversion latency (P5 zero-copy path).
    pub colorconv_ms: LatencyStats,
    /// GPU texture pool high-water (in-use max).
    pub gpu_pool_hwm: u64,
    /// WGC polls that returned no frame = event-driven "no change"
    /// (static screen evidence — NOT missed slots; WGC is
    /// arrival-based so slot-miss accounting doesn't apply).
    pub wgc_no_change: u64,
    /// WGC frames drained as stale (newer frame superseded them).
    pub wgc_stale_dropped: u64,
    /// Peak DXGI adapter LOCAL memory usage (MB) — real driver-side GPU
    /// memory consumed (QueryVideoMemoryInfo). 0 when no GPU device.
    pub gpu_mem_local_peak_mb: u64,
    /// Peak DXGI adapter NON_LOCAL (shared/system) usage MB.
    pub gpu_mem_shared_peak_mb: u64,
    /// App-owned GPU texture pool bytes (MB): capture + compositor +
    /// NV12 pools. Application-allocation component of GPU memory.
    pub app_gpu_pool_mb: u64,
    /// App-owned CPU frame pool bytes (MB): capture + output pools.
    pub app_cpu_pool_mb: u64,
    /// D6.7: basic overload indicator — queue/pool drops or sustained
    /// encode p99 above one frame interval. Surfaces "the machine can't
    /// keep up at this profile" without mid-session intervention.
    pub overload_detected: bool,
    /// F2: AAC audio samples written to the mp4.
    pub audio_samples: u64,
    /// F2: audio chunks dropped at the capture queue (overflow).
    pub audio_dropped: u64,
    /// F2: compressed audio samples read back during mp4 validation.
    pub audio_readback_samples: u32,
    /// F2: end timestamp of the final audio sample, milliseconds.
    pub audio_media_duration_ms: u64,
    /// F2: readback timestamps monotonic.
    pub audio_ts_monotonic: bool,
    // --- Backup mic (separate m4a) ---
    /// Published `<stem>.mic2.m4a` path; empty when mic2 disabled.
    pub audio_mic2_path: PathBuf,
    /// Sample frames written to the mic2 m4a (native device format).
    pub audio_mic2_samples: u64,
    /// Media duration covered by the mic2 m4a, milliseconds.
    pub audio_mic2_duration_ms: u64,
    /// Mic2 chunks dropped at the capture queue (overflow).
    pub audio_mic2_dropped: u64,
    /// F3: a webcam was requested and its device presence verified
    /// this session.
    pub camera_active: bool,
    /// F3: camera frames the feed delivered (latest-frame overlay —
    /// not a 1:1 mapping onto output samples).
    pub camera_frames: u64,
    /// F3: ms from session start until the camera delivered its first
    /// frame — async init runs on the capture thread, so a slow USB
    /// device (observed ~19 s negotiate) shows up HERE instead of
    /// blocking PREPARING. None when no frame ever arrived.
    pub camera_ready_ms: Option<u64>,
    /// F3: overlay appearance actually applied ("circle@br 25% …").
    pub camera_overlay: String,
    // --- F4 controls ---
    /// Total wall time the session spent paused (ms). Excluded from
    /// `recording_wall_ms` — the output media covers only active time.
    pub paused_ms: u64,
    /// Pause→resume cycles issued.
    pub pause_events: u64,
    // --- Branding + mouse effects ---
    /// Branding layout applied, e.g. "reserve header=header.png
    /// (1920x80@100%) footer=…". Empty = branding off.
    pub branding: String,
    /// Mouse-effects descriptor (`MouseFxConfig::describe()`).
    /// Empty = effects off (native cursor path).
    pub mouse_fx: String,
    /// Click events that landed inside the capture area this session.
    pub mouse_clicks: u64,
    // --- P0 readiness gate ---
    /// Total PREPARING span (ms): device init + readiness gate +
    /// countdown. NOT part of the recorded media timeline.
    pub preparing_ms: u64,
    /// ms until the screen capture delivered its first frame (GDI =
    /// probe grab, WGC = first arrived frame). None = never / n/a.
    pub screen_ready_ms: Option<u64>,
    /// Encoder flagged stalled mid-session (WriteSample parked >10s
    /// or `written` frozen while input arrived). Evidence flag — when
    /// set, the stop path salvages the fragment instead of draining.
    pub encoder_stalled: bool,
    /// Mixed audio blocks dropped at the pump channel (backpressure).
    pub audio_pump_drops: u64,
    /// ms until every enabled audio endpoint delivered its first
    /// WASAPI packet. None = no audio or never.
    pub audio_ready_ms: Option<u64>,
    /// Timestamp of the first video sample handed to the muxer, ms on
    /// the session media clock. Must be ≈0 under the readiness gate —
    /// a positive gap is the "audio-only head" defect.
    pub first_video_pts_ms: Option<i64>,
    /// Timestamp of the first audio sample written, ms.
    pub first_audio_pts_ms: Option<i64>,
    /// Coarse pixel stats of the first encoded frame (CPU paths only):
    /// % of sampled pixels near-white / near-black — first-frame
    /// content sanity evidence for blank/white-head investigations.
    pub first_frame_white_pct: Option<u32>,
    pub first_frame_black_pct: Option<u32>,
}

impl Default for SessionReport {
    fn default() -> Self {
        SessionReport {
            final_state: State::Idle,
            error: None,
            monitor: Monitor {
                device: "?".into(),
                device_id: String::new(),
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
                work_left: 0,
                work_top: 0,
                work_right: 0,
                work_bottom: 0,
                primary: false,
            },
            capture_target: String::new(),
            profile_name: "?".into(),
            encoder_name: None,
            encoder_verified_hw: None,
            scheduled_slots: 0,
            capture_attempts: 0,
            frames_captured: 0,
            missed_capture_slots: 0,
            capture_failures: 0,
            pool_drops: 0,
            queue_drops: 0,
            frames_dropped: 0,
            frames_written: 0,
            mp4_samples: 0,
            duplicated_frames: 0,
            queue_high_water: 0,
            capture_ms: LatencyStats::default(),
            composite_ms: LatencyStats::default(),
            encode_ms: LatencyStats::default(),
            wall_s: 0.0,
            recording_wall_ms: 0,
            output_media_duration_ms: 0,
            duration_error_ms: 0,
            duration_gate_pass: false,
            capture_status: "UNKNOWN".into(),
            actual_capture_fps: 0.0,
            encoder_init_ms: 0,
            finalize_ms: 0,
            output_path: PathBuf::new(),
            output_bytes: 0,
            mp4_duration_s: 0.0,
            cpu_pct_avg: 0.0,
            cpu_pct_peak: 0.0,
            ws_avg_mb: 0,
            ws_peak_mb: 0,
            private_peak_mb: 0,
            gdi_handles_start: 0,
            gdi_handles_end: 0,
            gdi_handles_peak: 0,
            proc_handles_peak: 0,
            threads_peak: 0,
            backend_combo: String::new(),
            gpu_adapter: String::new(),
            gpu_dedicated_mem_mb: 0,
            gpu_video_encode: "NOT AVAILABLE (PDH counters not implemented)".into(),
            gpu_input_path: "n/a".into(),
            readback_ms: LatencyStats::default(),
            upload_ms: LatencyStats::default(),
            colorconv_ms: LatencyStats::default(),
            gpu_pool_hwm: 0,
            wgc_no_change: 0,
            wgc_stale_dropped: 0,
            gpu_mem_local_peak_mb: 0,
            gpu_mem_shared_peak_mb: 0,
            app_gpu_pool_mb: 0,
            app_cpu_pool_mb: 0,
            overload_detected: false,
            audio_samples: 0,
            audio_dropped: 0,
            audio_readback_samples: 0,
            audio_media_duration_ms: 0,
            audio_ts_monotonic: true,
            audio_mic2_path: PathBuf::new(),
            audio_mic2_samples: 0,
            audio_mic2_duration_ms: 0,
            audio_mic2_dropped: 0,
            camera_active: false,
            camera_frames: 0,
            camera_ready_ms: None,
            camera_overlay: String::new(),
            paused_ms: 0,
            pause_events: 0,
            branding: String::new(),
            mouse_fx: String::new(),
            mouse_clicks: 0,
            preparing_ms: 0,
            encoder_stalled: false,
            audio_pump_drops: 0,
            screen_ready_ms: None,
            audio_ready_ms: None,
            first_video_pts_ms: None,
            first_audio_pts_ms: None,
            first_frame_white_pct: None,
            first_frame_black_pct: None,
        }
    }
}

/// Running or finished session. `stop()` is idempotent; `wait()` joins
/// the pipeline (bounded shutdown) and returns the full report.
pub struct Session {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
    report: Arc<Mutex<Option<SessionReport>>>,
}

impl Session {
    pub fn start(cfg: SessionConfig) -> Result<Arc<Session>, String> {
        Self::start_with(cfg, SessionExtras::default())
    }

    /// `start` + optional extras (branding, mouse effects) — kept
    /// separate so `SessionConfig` literals stay source-compatible.
    pub fn start_with(cfg: SessionConfig, extras: SessionExtras) -> Result<Arc<Session>, String> {
        if SESSION_ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("another recording session is active".into());
        }
        // Reject backend combinations outside the D5 interop matrix —
        // structural enforcement of "no silent fallback". GDI capture
        // only pairs with the CPU path (P1); WGC drives P2–P5.
        let p = cfg.profile;
        let ok = match p.capture {
            CaptureBackend::Gdi => {
                p.compositor == CompositorBackend::Cpu && p.encoder == EncoderBackend::SwMft
            }
            CaptureBackend::Wgc => matches!(
                (p.compositor, p.encoder),
                (CompositorBackend::Cpu, EncoderBackend::SwMft)
                    | (CompositorBackend::Cpu, EncoderBackend::HwMft)
                    | (CompositorBackend::Gpu, EncoderBackend::SwMft)
                    | (CompositorBackend::Gpu, EncoderBackend::HwMft)
            ),
        };
        if !ok {
            SESSION_ACTIVE.store(false, Ordering::SeqCst);
            return Err(format!(
                "profile '{}' requests a backend combination outside the P1–P5 interop matrix",
                p.name
            ));
        }

        let shared = Arc::new(Shared {
            state: AtomicU8::new(State::Preparing as u8),
            stop: Arc::new(AtomicBool::new(false)),
            queued: AtomicU64::new(0),
            queue_hwm: AtomicU64::new(0),
            capture_attempts: AtomicU64::new(0),
            captured: AtomicU64::new(0),
            capture_failures: AtomicU64::new(0),
            pool_drops: AtomicU64::new(0),
            queue_drops: AtomicU64::new(0),
            written: AtomicU64::new(0),
            no_change: AtomicU64::new(0),
            stale_drops: AtomicU64::new(0),
            gpu_pool_hwm: AtomicU64::new(0),
            rec_end_100ns: Arc::new(AtomicU64::new(0)),
            gpu_mem_local_peak: AtomicU64::new(0),
            gpu_mem_shared_peak: AtomicU64::new(0),
            paused: Arc::new(AtomicBool::new(false)),
            pause_begin_100ns: AtomicI64::new(0),
            paused_total_100ns: AtomicI64::new(0),
            t0_qpc_100ns: AtomicI64::new(0),
            countdown_remaining_secs: AtomicI64::new(0),
            pause_events: AtomicU64::new(0),
            mouse_clicks: AtomicU64::new(0),
            gate_pending: AtomicU8::new(0),
            screen_ready_ms: AtomicU64::new(u64::MAX),
            audio_ready_ms: AtomicU64::new(u64::MAX),
            enc_ready: AtomicBool::new(false),
            ws_diag: Arc::new(WriteDiag::default()),
            enc_stalled: AtomicBool::new(false),
            audio_pump_drops: AtomicU64::new(0),
            err: Mutex::new(None),
        });
        let report = Arc::new(Mutex::new(None::<SessionReport>));
        let wshared = Arc::clone(&shared);
        let wreport = Arc::clone(&report);
        let worker = std::thread::spawn(move || {
            let r = pipeline_main(wshared, cfg, extras);
            *wreport.lock().unwrap() = Some(r);
        });
        Ok(Arc::new(Session {
            shared,
            worker: Mutex::new(Some(worker)),
            report,
        }))
    }

    pub fn state(&self) -> State {
        self.shared.state()
    }

    /// Idempotent — safe to call repeatedly and from any state.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        match self.shared.state() {
            State::Preparing | State::Recording | State::Paused => {
                self.shared.set_state(State::Stopping)
            }
            _ => {}
        }
    }

    /// F4: suspend the session — the capture loop stops producing
    /// slots, the media clock freezes at this instant, and audio
    /// packets are discarded at source. Idempotent; only valid from
    /// RECORDING. Returns false when the request was ignored.
    pub fn pause(&self) -> bool {
        if self.shared.state() != State::Recording {
            return false;
        }
        // Set the freeze boundary first, then flip the flag — a
        // consumer that observes `paused` always finds a valid
        // pause_begin to freeze at.
        if self
            .shared
            .pause_begin_100ns
            .compare_exchange(0, qpc_100ns(), Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false; // already pausing
        }
        self.shared.paused.store(true, Ordering::SeqCst);
        self.shared.set_state(State::Paused);
        true
    }

    /// F4: resume a paused session. Adds the paused span to
    /// `paused_total` BEFORE clearing the boundary — the media clock
    /// therefore never jumps forward past the freeze point; it merely
    /// continues from where it stopped. Idempotent.
    pub fn resume(&self) -> bool {
        let pb = self.shared.pause_begin_100ns.load(Ordering::SeqCst);
        if pb == 0 {
            return false;
        }
        let span = (qpc_100ns() - pb).max(0);
        self.shared
            .paused_total_100ns
            .fetch_add(span, Ordering::SeqCst);
        self.shared.pause_begin_100ns.store(0, Ordering::SeqCst);
        self.shared.paused.store(false, Ordering::SeqCst);
        self.shared.pause_events.fetch_add(1, Ordering::SeqCst);
        if self.shared.state() == State::Paused {
            self.shared.set_state(State::Recording);
        }
        true
    }

    /// True while the session is paused (media clock frozen).
    pub fn is_paused(&self) -> bool {
        self.shared.is_paused()
    }

    /// Encoder-stall flag (latched by the watchdog): a WriteSample
    /// parked >10s or `written` frozen while input kept arriving.
    /// The stop path short-circuits the doomed drain when this is set;
    /// the GUI can surface it in the status line while STOPPING.
    pub fn encoder_stalled(&self) -> bool {
        self.shared.enc_stalled.load(Ordering::Relaxed)
    }

    /// RECORDING-phase media time in ms — the span the output mp4
    /// actually covers (excludes paused time). This is the number a UI
    /// "recording timer" MUST show:
    /// - 0 while PREPARING — device init and the countdown are off the
    ///   media timeline (a slow camera negotiation is NOT recorded).
    /// - Frozen at the final media duration once the capture loop
    ///   exits — a UI polling during STOPPING/FINALIZING reads the true
    ///   recorded length, not session wall time.
    pub fn recording_ms(&self) -> u64 {
        let end = self.shared.rec_end_100ns.load(Ordering::Relaxed);
        if end != 0 {
            return end / 10_000;
        }
        if self.shared.t0_qpc_100ns.load(Ordering::Relaxed) == 0 {
            return 0; // media clock not armed yet (PREPARING)
        }
        (self.shared.media_now_100ns().max(0) / 10_000) as u64
    }

    /// F4: total paused wall time so far (ms) — completed spans plus
    /// the in-progress one. Subtract from wall elapsed for a live
    /// "recording time" display.
    pub fn paused_ms(&self) -> u64 {
        (self.shared.paused_elapsed_100ns().max(0) / 10_000) as u64
    }

    /// PREPARING progress for a status line: which enabled sources the
    /// readiness gate is still waiting for. Returns "initializing
    /// devices" before the gate starts and "ready" once it passed —
    /// a slow USB camera (~19 s negotiate) shows up here as honest
    /// `waiting for: camera` instead of inflating the recorded time.
    pub fn preparing_status(&self) -> String {
        if self.shared.state() != State::Preparing {
            return self.shared.state().name().to_string();
        }
        let mask = self.shared.gate_pending.load(Ordering::Relaxed);
        if mask == 0 {
            return "initializing devices".into();
        }
        let mut w = Vec::new();
        if mask & 0x1 != 0 {
            w.push("screen");
        }
        if mask & 0x2 != 0 {
            w.push("camera");
        }
        if mask & 0x4 != 0 {
            w.push("audio");
        }
        if mask & 0x8 != 0 {
            w.push("encoder");
        }
        format!("waiting for: {}", w.join(", "))
    }

    /// F4: countdown seconds still pending inside PREPARING.
    /// `None` once the countdown finished / was never configured.
    pub fn countdown_remaining(&self) -> Option<u32> {
        let r = self.shared.countdown_remaining_secs.load(Ordering::Relaxed);
        if r > 0 {
            Some(r as u32)
        } else {
            None
        }
    }

    /// Join the pipeline; returns the full report. Repeat calls return
    /// the same cached report.
    pub fn wait(&self) -> SessionReport {
        if let Some(w) = self.worker.lock().unwrap().take() {
            let _ = w.join();
        }
        self.report
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| SessionReport {
                final_state: self.shared.state(),
                error: self.shared.err.lock().unwrap().clone(),
                frames_captured: self.shared.captured.load(Ordering::Relaxed),
                frames_dropped: self.shared.queue_drops.load(Ordering::Relaxed)
                    + self.shared.pool_drops.load(Ordering::Relaxed),
                frames_written: self.shared.written.load(Ordering::Relaxed),
                queue_high_water: self.shared.queue_hwm.load(Ordering::Relaxed),
                ..Default::default()
            })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
        if let Some(w) = self.worker.lock().unwrap().take() {
            let _ = w.join();
        }
        SESSION_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Frame in flight between capture and encoder: either a CPU BGRA
/// buffer (GDI path) or a GPU texture (WGC path). Both carry the
/// real-arrival pts on the session monotonic clock.
enum PixelFrame {
    Cpu(Frame),
    Gpu(GpuFrame),
}

impl PixelFrame {
    fn pts_100ns(&self) -> i64 {
        match self {
            PixelFrame::Cpu(f) => f.pts_100ns,
            PixelFrame::Gpu(g) => g.pts_100ns,
        }
    }
}

unsafe impl Send for PixelFrame {}

/// Lookahead holder for the encoder thread: keeps one composed product
/// (CPU frame or GPU texture) until the NEXT frame's pts fixes its
/// duration.
enum PendingFrame {
    Cpu(Frame),
    Tex(d3d11_core::GpuTexture, i64),
}

impl PendingFrame {
    fn pts(&self) -> i64 {
        match self {
            PendingFrame::Cpu(f) => f.pts_100ns,
            PendingFrame::Tex(_, t) => *t,
        }
    }
}

/// First-written-sample instrumentation (P0 output integrity): proves
/// the first video sample sits at pts≈0 on the session clock and
/// records a coarse white/black pixel ratio of the first CPU-side
/// image — evidence for "audio-only head" / "white frame" reports.
struct FirstProbe {
    pts_100ns: i64,
    white_pct: Option<u32>,
    black_pct: Option<u32>,
}

/// Sampled pixel stats (every 1024th BGRA pixel): % near-white and
/// % near-black — cheap sanity check, no full histogram.
fn frame_stats_pct(data: &[u8]) -> (u32, u32) {
    let (mut white, mut black, mut n) = (0u64, 0u64, 0u64);
    for px in data.as_chunks::<4>().0.iter().step_by(1024) {
        let (b, g, r) = (px[0], px[1], px[2]);
        if r >= 240 && g >= 240 && b >= 240 {
            white += 1;
        }
        if r <= 16 && g <= 16 && b <= 16 {
            black += 1;
        }
        n += 1;
    }
    if n == 0 {
        return (0, 0);
    }
    ((white * 100 / n) as u32, (black * 100 / n) as u32)
}

/// Emit one encoded sample: fault injection, then dispatch —
/// CPU buffer → `Sink::write`; GPU texture → `Sink::write_tex` when the
/// sink was created with a DXGI device manager (GPU-resident input),
/// otherwise readback → `write` (measured as readback latency).
#[allow(clippy::too_many_arguments)]
fn emit_sample(
    sink: &mut Option<Sink>,
    prev: PendingFrame,
    dur: i64,
    probe: &mut Option<FirstProbe>,
    fault: &Fault,
    samples_done: &mut u64,
    encode_lat: &mut Vec<u64>,
    readback_lat: &mut Vec<u64>,
    staging: &mut Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    out_pool: &mut Option<FramePool>,
    dev: Option<&Device>,
    shared: &Shared,
    reopen_cpu: &mut dyn FnMut(&mut Option<Sink>) -> Result<(), String>,
    input_path: &mut String,
) -> Result<(), String> {
    if matches!(fault, Fault::DiskFullAtSample(n) if *samples_done >= *n) {
        return Err("disk full (injected at WriteSample)".into());
    }
    if matches!(fault, Fault::EncodeErrorAtSample(n) if *samples_done >= *n) {
        return Err("encoder runtime failure (injected)".into());
    }
    let t = Instant::now();
    let prev_pts = prev.pts();
    // CPU pixel stats only exist where the frame is already in memory —
    // the pure DXGI path never materializes bytes (probe stays None
    // there, honestly "not measured").
    let mut sample_stats = match &prev {
        PendingFrame::Cpu(f) => Some(frame_stats_pct(&f.data)),
        PendingFrame::Tex(_, _) => None,
    };
    match prev {
        PendingFrame::Cpu(f) => sink
            .as_mut()
            .unwrap()
            .write(&f.data, f.pts_100ns, dur)
            .map_err(|e| format!("encode: {e}"))?,
        PendingFrame::Tex(tex, pts) => {
            if sink.as_ref().map(|s| s.stats.dxgi_input).unwrap_or(false) {
                match sink.as_mut().unwrap().write_tex(&tex.tex, pts, dur) {
                    Ok(()) => {}
                    Err(e) => {
                        // Hw MFT bound but rejected the DXGI sample —
                        // demote the input transport to readback with
                        // explicit evidence (input path only; backend
                        // triple unchanged).
                        *input_path = format!("readback (dxgi-surface REJECTED on write: {e})");
                        reopen_cpu(sink)?;
                    }
                }
            }
            if !sink.as_ref().map(|s| s.stats.dxgi_input).unwrap_or(false) {
                // Texture product, CPU-input sink: readback then write.
                let d = dev.ok_or("tex input without device")?;
                let mut desc =
                    windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
                unsafe {
                    tex.GetDesc(&mut desc);
                }
                let need = (desc.Width * desc.Height * 4) as usize;
                let mut f = out_pool
                    .as_mut()
                    .and_then(|p| p.acquire())
                    .filter(|f| f.data.len() >= need)
                    .unwrap_or_else(|| Frame::oneshot(desc.Width, desc.Height, vec![0u8; need]));
                let us = d3d11_core::readback_frame(d, &tex.tex, &mut f.data, staging)
                    .map_err(|e| format!("readback-for-encode: {e}"))?;
                readback_lat.push(us / 1000);
                sample_stats = Some(frame_stats_pct(&f.data));
                sink.as_mut()
                    .unwrap()
                    .write(&f.data, pts, dur)
                    .map_err(|e| format!("encode: {e}"))?;
            }
        }
    }
    if probe.is_none() {
        *probe = Some(FirstProbe {
            pts_100ns: prev_pts,
            white_pct: sample_stats.map(|s| s.0),
            black_pct: sample_stats.map(|s| s.1),
        });
        sco_log::slog!(
            "first video sample: pts={}ms white={:?}% black={:?}%",
            prev_pts / 10_000,
            sample_stats.map(|s| s.0),
            sample_stats.map(|s| s.1)
        );
    }
    encode_lat.push(t.elapsed().as_millis() as u64);
    *samples_done += 1;
    shared.written.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Bound on `enc.join()` — the encoder thread's drain ends in
/// throttled IMFSinkWriter::WriteSample calls; if the MFT behind the
/// sink stops draining (measured live: SW-MFT overload wedged
/// WriteSample for >12 min), ONE call never returns. A legit drain
/// of even a deep queue takes tens of seconds, not minutes — 30s is
/// generous (the recorded-session backlog is bounded by the frame
/// queue, not by MF's internal pool).
const ENC_JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound on `Sink::finish()` — Finalize drains the MFT's pending
/// output and can park the same way.
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(30);

/// The sink writer is parked inside a throttled WriteSample/Finalize
/// that will never return. We cannot kill its thread — abandon it,
/// keep the playable fMP4 fragment, and name the surviving artifact
/// in the session error. A rename to the final name only works if
/// the wedged writer released the file; otherwise the .part stays.
fn abandon_stuck_sink(
    rep: &mut SessionReport,
    tmp: &std::path::Path,
    abs_out: &std::path::Path,
    stage: &str,
    secs: u64,
) -> String {
    let _ = std::fs::rename(tmp, abs_out);
    let kept = if abs_out.exists() { abs_out } else { tmp };
    rep.output_path = kept.to_path_buf();
    rep.output_bytes = std::fs::metadata(kept).map(|m| m.len()).unwrap_or(0);
    sco_log::slog!(
        "[stop] {stage} TIMED OUT after {secs}s — sink abandoned, kept {}",
        kept.display()
    );
    format!(
        "{stage} timed out after {secs}s — encoder thread abandoned \
         (still blocked in the MF sink); playable fragment kept at {}",
        kept.display()
    )
}

/// Entire pipeline on the worker thread: PREPARING → paced capture loop
/// → drain + Finalize → publish → validate. Errors funnel through
/// `shared.fail` → one deterministic cleanup path.
/// Encoder-thread return.
struct EncOut {
    sink: Sink,
    init_ms: u64,
    /// Input transport actually used (see SessionReport.gpu_input_path).
    input_path: String,
    composite_lat: Vec<u64>,
    encode_lat: Vec<u64>,
    readback_lat: Vec<u64>,
    upload_lat: Vec<u64>,
    colorconv_lat: Vec<u64>,
    /// Compositor-side GPU pool bytes at drain time (0 for CPU comp).
    gpu_pool_bytes: u64,
    /// F2: audio chunks dropped (source queues overflowed).
    audio_dropped: u64,
    /// Audio samples actually written by the pump thread (the sink's
    /// own `audio_samples_in` stays 0 — the pump writes through a
    /// cloned handle, not `Sink::write_audio`).
    audio_samples: u64,
    /// F3: camera frames the feed delivered during the session.
    camera_frames: u64,
    /// F3: ms until the first camera frame (None = never delivered).
    camera_ready_ms: Option<u64>,
    /// P0: first video sample's pts on the session clock + first audio
    /// block's pts (None = none written).
    first_video_pts_ms: Option<i64>,
    first_audio_pts_ms: Option<i64>,
    /// P0: first-frame pixel stats (CPU-measurable paths only).
    first_frame_white_pct: Option<u32>,
    first_frame_black_pct: Option<u32>,
    /// Helper thread running the aux device teardown (camera reader +
    /// WASAPI joins) so it overlaps sink Finalize/publish instead of
    /// serializing into the stop path. Joined by the caller before the
    /// session reports done — devices are really released by then.
    aux_teardown: Option<JoinHandle<()>>,
}

type EncResult = Result<EncOut, String>;

fn pipeline_main(shared: Arc<Shared>, cfg: SessionConfig, extras: SessionExtras) -> SessionReport {
    sco_log::section("recording session");
    sco_log::slog!(
        "session start: profile='{}' out='{}' target={} capture={:?} comp={:?} enc={:?} \
         mic={:?} sys={} mic2={:?} cam={:?} cursor={} countdown={}s",
        cfg.profile.name,
        cfg.output.display(),
        if let Some(h) = cfg.window {
            format!("window {h:#x}")
        } else if let Some((x, y, w, h)) = cfg.region {
            format!("region {x},{y},{w}x{h}")
        } else {
            format!("monitor {}", cfg.monitor.as_deref().unwrap_or("primary"))
        },
        cfg.profile.capture,
        cfg.profile.compositor,
        cfg.profile.encoder,
        cfg.audio_mic,
        cfg.audio_system,
        cfg.audio_mic2,
        cfg.camera,
        cfg.show_cursor,
        cfg.countdown_secs,
    );
    // Per-30s resource + pipeline-depth evidence in the log file —
    // the memory-growth hunt's primary instrument (RADAR_PRE_LEAK
    // investigation): a rising ws_mb/private_mb trend across samples
    // identifies the dying-session growth, and queue/queue_hwm shows
    // whether the bounded backpressure held.
    let probe_shared = Arc::clone(&shared);
    let sampler = procstats::Sampler::spawn_logged(
        cfg.metrics_csv.clone(),
        std::sync::Arc::new(move || {
            // ws= shows which WriteSample is in flight right now
            // ("V:pts/dur" | "A:pts/dur" | "-") — the parked-call
            // evidence the wedge hunt needed: a frozen `written`
            // WITH an in-flight ws= entry is a throttled WriteSample
            // that never returned.
            let ws = match probe_shared.ws_diag.active.load(Ordering::Relaxed) {
                0 => "-".to_string(),
                tag => {
                    let pts = probe_shared.ws_diag.pts_100ns.load(Ordering::Relaxed) / 10_000;
                    let parked = (qpc_100ns()
                        - probe_shared.ws_diag.start_qpc_100ns.load(Ordering::Relaxed))
                        / 10_000;
                    format!(
                        "{}:{}ms/{}ms",
                        if tag == 1 { "V" } else { "A" },
                        pts,
                        parked
                    )
                }
            };
            format!(
                "state={} queued={} qhwm={} captured={} written={} qdrop={} pdrop={} ws={} stalled={}",
                probe_shared.state().name(),
                probe_shared.queued.load(Ordering::Relaxed),
                probe_shared.queue_hwm.load(Ordering::Relaxed),
                probe_shared.captured.load(Ordering::Relaxed),
                probe_shared.written.load(Ordering::Relaxed),
                probe_shared.queue_drops.load(Ordering::Relaxed),
                probe_shared.pool_drops.load(Ordering::Relaxed),
                ws,
                probe_shared.enc_stalled.load(Ordering::Relaxed) as u8,
            )
        }),
    );
    let t_wall = Instant::now();
    let mut rep = SessionReport {
        profile_name: cfg.profile.name.into(),
        capture_target: if let Some(h) = cfg.window {
            format!("window {h:#x}")
        } else if let Some((x, y, w, h)) = cfg.region {
            format!(
                "region {x},{y},{w}x{h} @{}",
                cfg.monitor.as_deref().unwrap_or("primary")
            )
        } else {
            format!("monitor {}", cfg.monitor.as_deref().unwrap_or("primary"))
        },
        ..Default::default()
    };

    let run = || -> Result<(), String> {
        // ---- PREPARING ----
        mf_startup()?;
        let table = encoder_table();
        let p = cfg.profile;
        // Encoder-stall watchdog (the "Stop does nothing" insurance):
        // latches `enc_stalled` when a WriteSample call is parked >10s
        // in the sink's throttling gate — OR when `written` freezes
        // >10s while capture input keeps arriving (parked anywhere
        // else). The flag feeds the [stats] line, the session report
        // and the stop path (which then salvages the fragment instead
        // of waiting out a doomed drain). Exits on shared.stop.
        {
            let wd = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("stall-watch".into())
                .spawn(move || {
                    let mut last_written = u64::MAX;
                    let mut last_progress = Instant::now();
                    while !wd.stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_secs(1));
                        let act = wd.ws_diag.active.load(Ordering::Relaxed);
                        if act != 0 {
                            let parked_ms = (qpc_100ns()
                                - wd.ws_diag.start_qpc_100ns.load(Ordering::Relaxed))
                                / 10_000;
                            if parked_ms > 10_000 && !wd.enc_stalled.swap(true, Ordering::SeqCst) {
                                sco_log::slog!(
                                    "[stall] WriteSample({}) parked {}ms pts={}ms — \
                                     encoder flagged STALLED (stop will salvage, not drain)",
                                    if act == 1 { "video" } else { "audio" },
                                    parked_ms,
                                    wd.ws_diag.pts_100ns.load(Ordering::Relaxed) / 10_000,
                                );
                            }
                        }
                        let w = wd.written.load(Ordering::Relaxed);
                        if w != last_written {
                            last_written = w;
                            last_progress = Instant::now();
                        } else if wd.state() == State::Recording
                            && wd.captured.load(Ordering::Relaxed) > w
                            && last_progress.elapsed() > Duration::from_secs(10)
                            && !wd.enc_stalled.swap(true, Ordering::SeqCst)
                        {
                            sco_log::slog!(
                                "[stall] written frozen {}s while captured={} — \
                                 encoder flagged STALLED (not inside WriteSample)",
                                last_progress.elapsed().as_secs(),
                                wd.captured.load(Ordering::Relaxed),
                            );
                        }
                    }
                })
                .ok(); // watchdog is best-effort — a spawn failure must not kill the session
        }
        rep.backend_combo = format!(
            "{}+{}+{}",
            match p.capture {
                CaptureBackend::Gdi => "gdi",
                CaptureBackend::Wgc => "wgc",
            },
            match p.compositor {
                CompositorBackend::Cpu => "cpu",
                CompositorBackend::Gpu => "d3d11",
            },
            match p.encoder {
                EncoderBackend::SwMft => "swmft",
                EncoderBackend::HwMft => "hwmft",
            },
        );

        // ---- Branding + mouse effects (extras) ----
        // Banner files decode ONCE here — PREPARING hard error naming
        // the file when missing/corrupt (never silently disabled).
        // The decoded BrandingConfig is session-level: the per-frame
        // draw is a pure blit, zero allocation.
        let SessionExtras {
            branding: branding_spec,
            mouse_fx: mouse_fx_cfg,
        } = extras;
        let branding: Option<BrandingConfig> = match &branding_spec {
            Some(spec) => {
                let load = |b: &BannerSpec, slot: &str| {
                    compositor::load_banner(
                        &b.path,
                        b.opacity_pct,
                        b.height_px,
                        b.keep_aspect,
                        b.h_align,
                    )
                    .map_err(|e| format!("branding {slot}: {e}"))
                };
                Some(BrandingConfig {
                    header: spec
                        .header
                        .as_ref()
                        .map(|b| load(b, "header"))
                        .transpose()?,
                    footer: spec
                        .footer
                        .as_ref()
                        .map(|b| load(b, "footer"))
                        .transpose()?,
                    layout: spec.layout,
                })
            }
            None => None,
        };
        if let (Some(b), Some(spec)) = (&branding, &branding_spec) {
            // Descriptor for the report: layout + each banner's
            // file/dims/opacity.
            let mut parts = vec![format!("layout={}", b.layout.name())];
            for (tag, spec_b, img) in [
                ("header", &spec.header, &b.header),
                ("footer", &spec.footer, &b.footer),
            ] {
                if let (Some(s), Some(i)) = (spec_b, img) {
                    parts.push(format!(
                        "{tag}={}({}x{}@{}%{}{}{:?})",
                        s.path.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
                        i.w,
                        i.h,
                        i.opacity_pct,
                        if i.keep_aspect { " aspect" } else { " stretch" },
                        i.height_override_px
                            .map(|h| format!(" h{h}px"))
                            .unwrap_or_default(),
                        i.h_align
                    ));
                }
            }
            rep.branding = parts.join(" ");
        }
        // Mouse effects config — a fully-off config behaves as None.
        let mouse_fx: Option<MouseFxConfig> = mouse_fx_cfg.filter(|f| f.enabled());
        if let Some(f) = &mouse_fx {
            rep.mouse_fx = f.describe();
        }
        // ReserveSpace → the screen is letterboxed into the middle
        // band; that means the composite itself must run on the CPU
        // path (the GPU compositor has no band viewport).
        let content_vp: Option<(u32, u32, u32, u32)> = branding
            .as_ref()
            .filter(|b| b.layout == BrandingLayout::ReserveSpace)
            .map(|b| compositor::content_band(p.width, p.height, b));
        let force_cpu_composite = content_vp.is_some();
        // Any CPU-overlay stage (mouse fx, camera, banners) forces the
        // cpu-buffer encoder input — the drawn product is CPU pixels.
        let cpu_overlays = mouse_fx.is_some() || branding.is_some() || cfg.camera.is_some();
        // Compositor-drawn cursor replaces BOTH native cursor paths —
        // WGC's baked-in cursor is disabled and the GDI in-frame
        // rasterization is skipped (never double-draw).
        let capture_cursor = cfg.show_cursor && mouse_fx.is_none();

        // D3D11 device when ANY stage needs GPU — shared so capture,
        // compositor and encoder all live on the same adapter (required
        // for the DXGI-surface input path).
        let need_gpu = p.capture == CaptureBackend::Wgc
            || p.compositor == CompositorBackend::Gpu
            || p.encoder == EncoderBackend::HwMft;
        if need_gpu && matches!(cfg.fault, Fault::DeviceInitFailure) {
            return Err("D3D11 device creation failure (injected)".into());
        }
        let dev = if need_gpu {
            let d = Device::new(p.encoder == EncoderBackend::HwMft)?;
            rep.gpu_adapter = d.adapter_name();
            rep.gpu_dedicated_mem_mb = d.dedicated_video_mem() / (1024 * 1024);
            Some(d)
        } else {
            None
        };

        // Capture backend — independent selection, resolved by monitor
        // device name / device_id (never an index).
        let mut cap_gdi: Option<GdiCapture> = None;
        let mut cap_wgc: Option<WgcCapture> = None;
        let (src_w, src_h);
        match p.capture {
            CaptureBackend::Gdi => {
                let c = GdiCapture::new(cfg.monitor.as_deref())?;
                rep.monitor = c.monitor().clone();
                let d = c.dims();
                src_w = d.0;
                src_h = d.1;
                cap_gdi = Some(c);
            }
            CaptureBackend::Wgc => {
                if matches!(cfg.fault, Fault::WgcInitFailure) {
                    return Err("WGC session init failure (injected)".into());
                }
                let d = dev.as_ref().ok_or("wgc requires D3D11 device")?;
                let c = match cfg.window {
                    Some(h) => {
                        WgcCapture::new_window(Arc::clone(d), h, p.queue_depth + 2, capture_cursor)?
                    }
                    None => WgcCapture::new(
                        Arc::clone(d),
                        cfg.monitor.as_deref(),
                        p.queue_depth + 2,
                        capture_cursor,
                    )?,
                };
                rep.monitor = c.monitor.clone();
                let d2 = c.dims();
                src_w = d2.0;
                src_h = d2.1;
                cap_wgc = Some(c);
            }
        }
        // cap_pool only feeds the GDI grab path — WGC frames are
        // GpuFrames; allocating it for GPU sessions wasted ~50MB at
        // 1080p (D6.3 unused-allocation fix).
        let cap_pool = (p.capture == CaptureBackend::Gdi)
            .then(|| FramePool::new(src_w, src_h, p.queue_depth + 2));
        let out_pool = FramePool::new(p.width, p.height, 2);
        // CPU compositor runs when the profile declares it OR when
        // ReserveSpace branding forces the CPU path (band viewport —
        // the GPU compositor has no band concept).
        let comp_cpu = if p.compositor == CompositorBackend::Cpu || force_cpu_composite {
            Some(CpuCompositor::new_viewport(
                src_w, src_h, p.width, p.height, cfg.region, content_vp,
            ))
        } else {
            None
        };
        // Virtual-desktop origin of the captured content — maps screen
        // cursor coords into source pixels for mouse effects.
        let capture_origin: (i32, i32) = match &cap_gdi {
            Some(c) => {
                let m = c.monitor();
                (m.left, m.top)
            }
            None => cap_wgc.as_ref().map(|c| c.src_origin()).unwrap_or((0, 0)),
        };
        // Low-level mouse hook — only when click ripples are wanted.
        // Dedicated pump thread; unhooked+joined on drop (also on any
        // error path out of run()). Pre-recording events are flushed
        // at t0.
        let _mouse_hook = match &mouse_fx {
            Some(f) if f.wants_clicks() => Some(mouse_input::MouseHook::start()?),
            _ => None,
        };

        // MFCreateSinkWriterFromURL needs an absolute path/URL —
        // resolve relative output paths against the cwd up front.
        let abs_out = std::path::absolute(&cfg.output).unwrap_or_else(|_| cfg.output.clone());
        // Temp name keeps the .mp4 extension — MF resolves the container
        // sink BY extension, so `x.part` fails with "object not found".
        // `x.part.mp4` marks the temp state and still resolves.
        let mut tmp = abs_out.clone();
        tmp.set_file_name(format!(
            "{}.part.mp4",
            abs_out
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("out")
        ));
        if matches!(cfg.fault, Fault::EncoderInitFailure) {
            return Err("encoder initialization failure (injected)".into());
        }
        // P5 tries the DXGI-surface input first (zero-copy). Two
        // checkpoints can demote it to the readback path, always with
        // evidence in gpu_input_path — never a silent fallback:
        //   1. the negotiated transform is not a hardware MFT;
        //   2. the hw MFT is bound but REJECTS the first DXGI sample
        //      (driver/MFT input limitation, e.g. QSV via IMFSinkWriter).
        // The backend triple itself never changes mid-session.
        // F3: a camera overlay draws into CPU output pixels, so camera
        // sessions take the declared cpu-buffer input path — the GPU
        // product is read back (measured in readback_ms) and written
        // as a memory buffer. Declared in gpu_input_path, never silent.
        let try_dxgi = p.compositor == CompositorBackend::Gpu
            && p.encoder == EncoderBackend::HwMft
            && !cpu_overlays;

        let frame_dur_100ns = 10_000_000i64 / p.fps as i64;
        let interval = Duration::from_secs_f64(1.0 / p.fps as f64);

        // F2: audio sources initialize BEFORE the session zero point.
        // Otherwise device-init time shifts early capture deadlines and
        // makes the paced video loop run catch-up (over-dense timestamps).
        // Pre-zero audio packets are discarded inside capture-audio.
        // Mic default if `""`; system via WASAPI loopback.
        // P0: mic + loopback init run on sibling threads (parallel
        // PREPARING — each Activate/Start takes ~100-300 ms) while the
        // order of results still matches the declared sources so mixer
        // gains line up by index.
        let mut audio_jobs: Vec<(AudioFlow, Option<String>, f32)> = Vec::new();
        if let Some(id) = &cfg.audio_mic {
            audio_jobs.push((
                AudioFlow::Mic,
                Some(id.clone()).filter(|s| !s.is_empty()),
                cfg.audio_mic_volume,
            ));
        }
        if cfg.audio_system {
            audio_jobs.push((
                AudioFlow::Loopback,
                cfg.audio_system_device.clone().filter(|id| !id.is_empty()),
                cfg.audio_system_volume,
            ));
        }
        // Backup mic: a SECOND capture endpoint that is NOT part of the
        // muxed mix — it drains into `<stem>.mic2.m4a` via a dedicated
        // writer thread below. Same session paused flag + t0 arming and
        // same readiness-gate rules as mic1; init joins the same
        // parallel-init scope. Explicit request → init failure is a
        // hard error naming the device (never silently dropped).
        let (audio_caps_vec, mic2_cap) = std::thread::scope(|s| {
            let handles: Vec<_> = audio_jobs
                .iter()
                .map(|(flow, id, _)| {
                    let flow = *flow;
                    let id = id.clone();
                    let paused = Arc::clone(&shared.paused);
                    s.spawn(move || AudioCapture::new(flow, id.as_deref(), paused))
                })
                .collect();
            let mic2_dev = cfg.audio_mic2.clone().filter(|id| !id.is_empty());
            let mic2_h = cfg.audio_mic2.as_ref().map(|_| {
                let paused = Arc::clone(&shared.paused);
                s.spawn(move || AudioCapture::new(AudioFlow::Mic, mic2_dev.as_deref(), paused))
            });
            let caps = handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("audio init thread panicked".into()))
                })
                .collect::<Result<Vec<_>, String>>()?;
            let mic2 = mic2_h
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("audio init thread panicked".into()))
                })
                .transpose()
                .map_err(|e| {
                    format!(
                        "backup mic '{}': {e}",
                        cfg.audio_mic2
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("(default)")
                    )
                })?;
            Ok::<_, String>((caps, mic2))
        })?;
        let audio_caps: Vec<Arc<AudioCapture>> = audio_caps_vec.into_iter().map(Arc::new).collect();
        let mic2_cap: Option<Arc<AudioCapture>> = mic2_cap.map(Arc::new);
        let audio_gains: Vec<f32> = audio_jobs.iter().map(|j| j.2).collect();
        let audio_fmt = audio_caps.first().map(|c| (c.rate, c.channels));
        // Backup-mic AAC writer — `<stem>.mic2.part.m4a` is created
        // eagerly here (a create failure is a hard PREPARING error);
        // the drain thread serializes chunks at their session pts and
        // the file is renamed to `.mic2.m4a` only after the mp4
        // publishes. The thread owns a clone of the capture; the
        // pipeline keeps `mic2_cap` for gate + t0 arming.
        let mut mic2_out = match &mic2_cap {
            Some(c) => {
                let stem = abs_out
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("out");
                let part = abs_out.with_file_name(format!("{stem}.mic2.part.m4a"));
                let fin = abs_out.with_file_name(format!("{stem}.mic2.m4a"));
                Some(mic2out::Mic2M4a::start(
                    Arc::clone(c),
                    part,
                    fin,
                    cfg.audio_mic2_volume,
                    Arc::clone(&shared.rec_end_100ns),
                    128_000,
                )?)
            }
            None => None,
        };

        // F3: webcam overlay feed — dedicated thread, latest-frame
        // swap; the consumer (encoder thread) never blocks on the
        // camera. Init BEFORE the session zero point like audio: a
        // slow camera start must not shift early capture deadlines.
        // Presence check is the only synchronous part (milliseconds —
        // an explicit id that doesn't enumerate is a hard error);
        // device open + negotiation proceed on the capture thread while
        // the P0 readiness gate below waits for the FIRST FRAME — an
        // enabled-but-slow camera (~19 s observed) now shows up as
        // honest PREPARING time, not missing overlay in the output.
        let cam = match &cfg.camera {
            Some(id) => {
                // F5 device handoff: an already-open warm feed for the
                // SAME device is adopted wholesale (its worker thread,
                // negotiated media type and delivered frames all move
                // with the Arc) — a ~19 s USB negotiate the GUI already
                // paid never shows up in this session's PREPARING.
                // Mismatched-id / dead feeds fall through to the normal
                // fresh async open.
                let adopt = cfg.camera_warm.clone().filter(|w| {
                    !w.dead() && w.device_id() == Some(id.as_str()).filter(|s| !s.is_empty())
                });
                match adopt {
                    Some(w) => Some(w),
                    None => {
                        // Preferred dims = resolved box guess (cam
                        // aspect unknown pre-init); ranks the native
                        // media-type pick — delivered frames keep the
                        // camera's own dims.
                        let (bw, bh) = cfg.camera_overlay.request_size(p.width, p.height);
                        Some(Arc::new(CameraCapture::new_cancellable(
                            if id.is_empty() {
                                None
                            } else {
                                Some(id.as_str())
                            },
                            bw.max(160),
                            bh.max(120),
                            Arc::clone(&shared.stop),
                        )?))
                    }
                }
            }
            None => None,
        };
        // Gate-side handle: the feed object itself moves into the
        // encoder thread (its consumer); the Arc clone lets PREPARING
        // poll frames()/dead() concurrently.
        let cam_gate = cam.clone();
        rep.camera_active = cam.is_some();
        // Static-screen freshness: when overlays must animate (mouse
        // fx, webcam), every CFR slot needs a composite even if WGC
        // emits nothing — the capture loop replays the last frame.
        let live_overlays = mouse_fx.is_some() || cam.is_some();
        if rep.camera_active {
            rep.camera_overlay = cfg.camera_overlay.describe();
        }
        // Overlay STYLE is resolved now; the RECT is resolved per
        // frame inside the encoder thread — camera dims aren't known
        // until the async negotiate completes, so the overlay box
        // derives its aspect from the first delivered frame.
        let cam_style = cfg.camera_overlay.style();
        // F4 countdown: all devices are up, but the media origin (t0)
        // is not armed yet — audio packets still carry origin==0 and
        // are discarded at source, so the countdown span can never
        // leak into the output timeline. Cancel via stop() = abort.
        if cfg.countdown_secs > 0 && !shared.stop.load(Ordering::Relaxed) {
            for rem in (1..=cfg.countdown_secs as i64).rev() {
                if shared.stop.load(Ordering::Relaxed) {
                    return Err("session cancelled during countdown".into());
                }
                shared
                    .countdown_remaining_secs
                    .store(rem, Ordering::Relaxed);
                // Sleep in slices so stop()/drop() stay responsive.
                let end = Instant::now() + Duration::from_secs(1);
                while Instant::now() < end {
                    if shared.stop.load(Ordering::Relaxed) {
                        shared.countdown_remaining_secs.store(0, Ordering::Relaxed);
                        return Err("session cancelled during countdown".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            shared.countdown_remaining_secs.store(0, Ordering::Relaxed);
        }
        if shared.stop.load(Ordering::Relaxed) {
            return Err("session stopped before recording started".into());
        }

        // Encoder side: bounded channel of PixelFrame, drains on
        // capture exit. Timestamps are REAL capture/arrival times on
        // the session clock; durations come from a one-frame lookahead:
        // dur_i = pts_{i+1} − pts_i → output timeline always covers
        // the wall clock (P0 fix).
        // P0: the thread spawns inside PREPARING — sink init (MFT
        // negotiation is the largest single init cost) overlaps the
        // readiness gate instead of eating into the recorded timeline.
        let (tx, rx) = mpsc::sync_channel::<PixelFrame>(p.queue_depth);
        let eshared = Arc::clone(&shared);
        let fault = cfg.fault.clone();
        let edev = dev.clone();
        let tmp_enc = tmp.clone();
        let audio_fmt2 = audio_fmt;
        let audio_caps_enc = audio_caps.clone();
        let audio_gains2 = audio_gains;
        let enc = std::thread::spawn(move || -> EncResult {
            // P0: an init failure BEFORE the readiness flag must wake
            // the PREPARING gate immediately — publish through
            // shared.fail (state→Error + stop) so pipeline_main aborts
            // with THIS message instead of timing out the gate.
            macro_rules! init_fail {
                ($e:expr) => {{
                    eshared.fail(format!("encoder init: {}", $e));
                    return Err($e);
                }};
            }
            // Sink lives entirely on this thread — including a
            // possible dxgi→readback reopen before the first sample.
            let dxgi_manager = edev.as_ref().and_then(|d| d.dxgi_manager.clone());
            let open_sink = |dxgi_input: bool| -> Result<Sink, String> {
                Sink::new(
                    &tmp_enc,
                    &SinkConfig {
                        width: p.width,
                        height: p.height,
                        fps: p.fps,
                        bitrate: p.bitrate,
                        hw: p.encoder == EncoderBackend::HwMft,
                        dxgi_manager: dxgi_manager.clone(),
                        dxgi_input,
                        audio: audio_fmt2,
                        // Fragmented MP4: a killed .part.mp4 stays
                        // playable to the last completed fragment —
                        // the crash-safe publish contract.
                        fmp4: true,
                        diag: Some(eshared.ws_diag.clone()),
                    },
                )
            };
            let mut sink = match open_sink(try_dxgi) {
                Ok(s) => s,
                Err(e) => init_fail!(e),
            };
            let mut init_ms = sink.stats.init_ms;
            let mut input_path = String::from("cpu-buffer");
            if try_dxgi {
                let bound = sink.encoder_identity(&table);
                let hw = sink.verified_hw();
                if hw == Some(true) {
                    input_path = format!("dxgi-surface ({})", bound.unwrap_or_else(|| "?".into()));
                } else {
                    input_path = format!(
                        "readback (dxgi-surface UNSUPPORTED: bound mft={:?} hw={:?})",
                        bound, hw
                    );
                    drop(sink);
                    sink = match open_sink(false) {
                        Ok(s) => s,
                        Err(e) => init_fail!(e),
                    };
                    init_ms = init_ms.max(sink.stats.init_ms);
                }
            }
            // Reopen path for a DXGI-write rejection on the FIRST
            // sample (zero samples committed → safe to rebuild).
            // Old writer must DROP before reopen — MF locks the file.
            let mut reopen_cpu = |s: &mut Option<Sink>| -> Result<(), String> {
                if s.as_ref().map(|x| x.stats.samples_in).unwrap_or(0) > 0 {
                    return Err("dxgi write failed mid-stream".into());
                }
                drop(s.take());
                *s = Some(open_sink(false)?);
                Ok(())
            };
            let mut sink = Some(sink);
            // Audio pump decoupling (the wedge fix): WriteSample(audio)
            // runs on a dedicated thread via a cloned COM handle, so a
            // video WriteSample parked in MF throttling cannot starve
            // the mux's audio side into the A/V-interleave
            // self-deadlock (the owner-log wedge: `written` frozen
            // ~13min while queued bytes oscillated). Emitted blocks
            // ride a bounded channel — full means the pump is parked
            // or behind; the block drops (counted) instead of blocking
            // this thread on the audio side's throttle.
            //
            // The pump only spawns once the sink is COMMITTED: the
            // first video sample closes the dxgi→readback reopen
            // window (reopen_cpu refuses once samples_in > 0), so the
            // handle can never target an abandoned writer. Blocks
            // emitted before that sit in the channel buffer.
            let (atx, arx) = mpsc::sync_channel::<(i64, i64, Vec<f32>)>(64);
            let mut arx = Some(arx);
            let mut audio_pump: Option<JoinHandle<Result<u64, String>>> = None;
            // P0: first video/audio sample pts + first-frame pixel
            // stats, reported for output-integrity evidence.
            let mut first_probe: Option<FirstProbe> = None;
            let mut first_audio_pts: Option<i64> = None;
            // F2: audio drain — on every wake and on recv timeout so
            // audio flows even when video arrival stalls (static screen).
            let mut mixer = audio_fmt2.map(|(r, c)| AudioMixer::with_gains(r, c, audio_gains2));
            let audio_caps = audio_caps_enc;
            let mut audio_drain = |sink: &mut Option<Sink>,
                                   flush: bool,
                                   session_end_100ns: i64|
             -> Result<(), String> {
                let Some(m) = mixer.as_mut() else {
                    return Ok(());
                };
                for (i, c) in audio_caps.iter().enumerate() {
                    for ch in c.drain() {
                        m.push(i, ch);
                    }
                }
                let session_now_frames =
                    (session_end_100ns as i128 * m.rate as i128 / 10_000_000) as i64;
                while let Some((pts, pcm)) = m.emit_block(flush, session_now_frames) {
                    if sink.is_some() {
                        let frames = pcm.len() / m.ch as usize;
                        let dur = frames as i64 * 10_000_000 / m.rate as i64;
                        // Hand the block to the pump thread. A full
                        // channel = the pump is parked in WriteSample
                        // or behind — drop (counted) rather than let
                        // the audio side block THIS thread.
                        if atx.try_send((pts, dur.max(1), pcm)).is_err() {
                            eshared.audio_pump_drops.fetch_add(1, Ordering::Relaxed);
                        }
                        if first_audio_pts.is_none() {
                            first_audio_pts = Some(pts);
                            sco_log::slog!("first audio sample: pts={}ms", pts / 10_000);
                        }
                    }
                }
                Ok(())
            };
            let mut composite_lat = Vec::<u64>::new();
            let mut encode_lat = Vec::<u64>::new();
            let mut readback_lat = Vec::<u64>::new();
            let mut upload_lat = Vec::<u64>::new();
            let mut colorconv_lat = Vec::<u64>::new();
            // NV12 conversion only when the sink takes DXGI
            // surfaces AND negotiated NV12 input (ARGB32 input eats
            // the BGRA product directly).
            let want_nv12 = sink
                .as_ref()
                .map(|s| {
                    s.stats.dxgi_input
                        && s.input_sub == windows::Win32::Media::MediaFoundation::MFVideoFormat_NV12
                })
                .unwrap_or(false);
            // Effective compositor backend: ReserveSpace branding
            // forces the CPU path (band viewport); everything else
            // follows the profile.
            let comp_kind = if force_cpu_composite {
                CompositorBackend::Cpu
            } else {
                p.compositor
            };
            let mut comp_gpu = if p.compositor == CompositorBackend::Gpu && !force_cpu_composite {
                let d = match edev.as_ref() {
                    Some(d) => d,
                    None => init_fail!("gpu compositor requires device".to_string()),
                };
                match GpuCompositor::new(Arc::clone(d), p.width, p.height, 3) {
                    Ok(c) => Some(c),
                    Err(e) => init_fail!(e),
                }
            } else {
                None
            };
            let mut comp_cpu = comp_cpu;
            let mut out_pool = Some(out_pool);
            // CPU staging pools for readback/upload paths — created
            // lazily at first need so pure-GPU pipelines never
            // allocate them.
            // Reusable readback scratch (Gpu→Cpu compositor path) —
            // sized on first use, reclaimed after each composite.
            let mut scratch_buf: Vec<u8> = Vec::new();
            let mut staging_tex: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> =
                None;
            let mut identity_checked = false;
            let mut pending: Option<PendingFrame> = None;
            let mut samples_done = 0u64;
            // Spawn the audio pump once the sink is COMMITTED: the
            // first video sample closes the dxgi→readback reopen
            // window (reopen_cpu refuses once samples_in > 0), so the
            // handle can never target an abandoned writer. Blocks
            // emitted before that sit in the bounded channel buffer.
            macro_rules! maybe_spawn_pump {
                () => {
                    if audio_pump.is_none() && samples_done > 0 {
                        if let Some(ah) = sink.as_ref().and_then(|s| s.audio_handle()) {
                            let rx = arx.take().expect("arx taken once");
                            audio_pump = Some(
                                std::thread::Builder::new()
                                    .name("audio-pump".into())
                                    .spawn(move || -> Result<u64, String> {
                                        let mut n = 0u64;
                                        while let Ok((pts, dur, pcm)) = rx.recv() {
                                            ah.write(&pcm, pts, dur)?;
                                            n += 1;
                                        }
                                        Ok(n)
                                    })
                                    .map_err(|e| format!("audio pump spawn: {e}"))?,
                            );
                        }
                    }
                };
            }
            // P0 readiness gate: sink + compositor are up — tell
            // PREPARING the encoder is armed. Everything past this
            // point is runtime error handling (join surfaces it).
            eshared.enc_ready.store(true, Ordering::Relaxed);
            // F3: camera loss/no-show is logged once (auxiliary —
            // never kills the session, unlike the main capture
            // target). `cam_gave_up` latches the drop decision.
            let mut cam_gave_up = false;
            // F3: shape/border mask LUTs — built once per resolved
            // geometry; zero per-frame allocation.
            let mut cam_mask = compositor::OverlayMaskCache::default();
            // Mouse-effects state: cursor raster cache + live ripple
            // list. `fx_src_dims` / `cur_content` track the last
            // composite so clicks arriving between frames map through
            // the live transform.
            let mut cursor_cache = mouse_input::CursorImageCache::new();
            let mut click_tracker = compositor::ClickTracker::new();
            // Crop dims (region) clamped like CpuCompositor does — for
            // the GPU-path content rect math below.
            let crop_dims_of = |dims: (u32, u32)| -> (u32, u32) {
                match cfg.region {
                    Some((x, y, w, h)) => {
                        let x = x.min(dims.0.saturating_sub(1));
                        let y = y.min(dims.1.saturating_sub(1));
                        (w.min(dims.0 - x).max(1), h.min(dims.1 - y).max(1))
                    }
                    None => dims,
                }
            };
            let mut fx_src_dims = (src_w, src_h);
            let mut cur_content: (u32, u32, u32, u32) = comp_cpu
                .as_ref()
                .map(|c| c.content_rect())
                .unwrap_or((0, 0, p.width, p.height));
            sco_log::slog!(
                "sink open: container={} dxgi_input={} init={}ms",
                sink.as_ref().map(|s| s.stats.container).unwrap_or("?"),
                sink.as_ref().map(|s| s.stats.dxgi_input).unwrap_or(false),
                init_ms,
            );
            // Sink-writer internal queue telemetry — MF_SINK_WRITER_
            // STATISTICS rides the same 30 s cadence as [stats]. A
            // growing `queued`/`outstanding` trend is the direct
            // evidence of the encoder falling behind the feed
            // (the historical unbounded-MF-queue death).
            let mut last_sink_stats = Instant::now();
            loop {
                if last_sink_stats.elapsed() >= Duration::from_secs(30) {
                    last_sink_stats = Instant::now();
                    if let Some((recv, proc_n, qbytes, outst)) =
                        sink.as_mut().and_then(|s| s.queue_stats())
                    {
                        sco_log::slog!(
                            "[stats] sink: recv={} processed={} queued={}KB outstanding={}",
                            recv,
                            proc_n,
                            qbytes / 1024,
                            outst
                        );
                    }
                }
                // Spawn the audio pump once the sink is committed
                // (first video sample written — reopen window closed).
                maybe_spawn_pump!();
                let pf = match rx.recv_timeout(Duration::from_millis(30)) {
                    Ok(pf) => Some(pf),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let end = eshared.rec_end_100ns.load(Ordering::Relaxed) as i64;
                        let t_flush = Instant::now();
                        audio_drain(&mut sink, true, end)?;
                        // Sub-stage evidence: the historical stop wedge
                        // sat in a throttled WriteSample here — without
                        // the bracket lines the file only said "still
                        // STOPPING".
                        sco_log::slog!(
                            "[stop] enc: audio tail flush: {}ms",
                            t_flush.elapsed().as_millis()
                        );
                        break;
                    }
                };
                // The media clock only exists after t0 (RECORDING
                // entry): while the readiness gate still runs, media_now
                // would return a huge raw QPC — draining audio against
                // it would emit unbounded silence blocks, and the
                // camera watchdog would trip instantly. All media-clock
                // consumers are gated on the arm.
                let clock_armed = eshared.t0_qpc_100ns.load(Ordering::Relaxed) != 0;
                let audio_now = if clock_armed {
                    eshared.media_now_100ns()
                } else {
                    0
                };
                // F4: the drain horizon is the MEDIA clock — frozen
                // while paused, so no audio blocks are emitted for the
                // paused span (source packets are discarded upstream
                // in capture-audio).
                if clock_armed {
                    audio_drain(&mut sink, false, audio_now)?;
                }
                // F3 camera watchdog (aux source): a feed that went
                // Dead (init failure / unplug) or never delivered a
                // frame after 30 s of RECORDED time is logged once and
                // dropped — the session continues without an overlay.
                // Runs even when no video frame arrived this wake.
                if clock_armed && !cam_gave_up {
                    if let Some(c) = cam.as_ref() {
                        if c.dead() {
                            sco_log::slog!(
                                "camera {} — overlay dropped, session continues",
                                c.init_error()
                                    .map(|e| format!("unavailable ({e})"))
                                    .unwrap_or_else(|| "lost mid-session".into())
                            );
                            cam_gave_up = true;
                        } else if c.frames() == 0 && audio_now > 300_000_000 {
                            sco_log::slog!(
                                "camera delivered no frames in 30s of recording — \
                                 overlay dropped, session continues"
                            );
                            cam_gave_up = true;
                        }
                    }
                }
                // Mouse-fx click events → ripple queue. Mapping uses
                // the live transform; clicks outside the captured area
                // are dropped (never drawn over bars/bands).
                if clock_armed {
                    if let Some(fxc) = &mouse_fx {
                        for ev in mouse_input::drain_clicks() {
                            let btn = match ev.button {
                                mouse_input::MouseBtn::Left => MouseButton::Left,
                                mouse_input::MouseBtn::Right => MouseButton::Right,
                            };
                            let Some(rgb) = fxc.click_fx.color(btn) else {
                                continue;
                            };
                            if let Some((ox, oy)) = compositor::map_screen_to_output(
                                (ev.x, ev.y),
                                capture_origin,
                                fx_src_dims,
                                cfg.region,
                                cur_content,
                            ) {
                                click_tracker.push(ox, oy, rgb);
                                eshared.mouse_clicks.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }
                let Some(pf) = pf else { continue };
                eshared.queued.fetch_sub(1, Ordering::Relaxed);
                let pts = pf.pts_100ns();
                fx_src_dims = match &pf {
                    PixelFrame::Cpu(f) => (f.width, f.height),
                    PixelFrame::Gpu(g) => (g.w, g.h),
                };
                // --- compositor stage ---
                let product: PendingFrame = match (pf, comp_kind) {
                    (PixelFrame::Cpu(f), CompositorBackend::Cpu) => {
                        let mut of = match out_pool.as_mut().unwrap().acquire() {
                            Some(f) => f,
                            None => {
                                eshared.pool_drops.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                        };
                        let t = Instant::now();
                        comp_cpu
                            .as_mut()
                            .unwrap()
                            .process(&f, &mut of)
                            .map_err(|e| format!("composite: {e}"))?;
                        composite_lat.push(t.elapsed().as_millis() as u64);
                        of.pts_100ns = pts;
                        drop(f);
                        PendingFrame::Cpu(of)
                    }
                    (PixelFrame::Gpu(g), CompositorBackend::Cpu) => {
                        // GPU frame → CPU compositor: readback.
                        let mut of = match out_pool.as_mut().unwrap().acquire() {
                            Some(f) => f,
                            None => {
                                eshared.pool_drops.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                        };
                        // Readback into a persistent scratch buffer
                        // sized to the SOURCE (reused across frames —
                        // no per-frame 8MB churn, D6.3).
                        let need = (g.w * g.h * 4) as usize;
                        scratch_buf.resize(need, 0);
                        let d = edev.as_ref().unwrap();
                        let us = d3d11_core::readback_frame(
                            d,
                            &g.tex,
                            &mut scratch_buf,
                            &mut staging_tex,
                        )
                        .map_err(|e| format!("readback: {e}"))?;
                        readback_lat.push(us / 1000);
                        let mut sf =
                            frame_pool::Frame::oneshot(g.w, g.h, std::mem::take(&mut scratch_buf));
                        sf.pts_100ns = pts;
                        if comp_cpu.as_ref().map(|c| c.src_dims()) != Some((g.w, g.h)) {
                            *comp_cpu.as_mut().unwrap() = CpuCompositor::new_viewport(
                                g.w, g.h, p.width, p.height, cfg.region, content_vp,
                            );
                        }
                        let t = Instant::now();
                        comp_cpu
                            .as_mut()
                            .unwrap()
                            .process(&sf, &mut of)
                            .map_err(|e| format!("composite: {e}"))?;
                        composite_lat.push(t.elapsed().as_millis() as u64);
                        // Reclaim the scratch allocation for the next
                        // frame — the oneshot frame is done.
                        scratch_buf = std::mem::take(&mut sf.data);
                        of.pts_100ns = pts;
                        PendingFrame::Cpu(of)
                    }
                    (PixelFrame::Gpu(g), CompositorBackend::Gpu) => {
                        let t = Instant::now();
                        let of = comp_gpu
                            .as_mut()
                            .unwrap()
                            .process(&g.tex, cfg.region)
                            .map_err(|e| format!("gpu composite: {e}"))?;
                        composite_lat.push(t.elapsed().as_millis() as u64);
                        let (inuse, _cap) = comp_gpu.as_ref().unwrap().out_pool().occupancy();
                        eshared
                            .gpu_pool_hwm
                            .fetch_max(inuse as u64, Ordering::Relaxed);
                        if want_nv12 {
                            // P5 zero-copy: BGRA → NV12 on GPU,
                            // texture goes straight to the encoder.
                            let t = Instant::now();
                            let nv = comp_gpu
                                .as_mut()
                                .unwrap()
                                .to_nv12(&of.tex)
                                .map_err(|e| format!("nv12 convert: {e}"))?;
                            colorconv_lat.push(t.elapsed().as_millis() as u64);
                            PendingFrame::Tex(nv, pts)
                        } else {
                            PendingFrame::Tex(of, pts)
                        }
                    }
                    (PixelFrame::Cpu(f), CompositorBackend::Gpu) => {
                        // CPU source into GPU compositor: upload.
                        let d = edev.as_ref().unwrap();
                        let t = Instant::now();
                        let tex = d3d11_core::upload_frame(d, &f.data, src_w, src_h)
                            .map_err(|e| format!("upload: {e}"))?;
                        upload_lat.push(t.elapsed().as_millis() as u64);
                        drop(f);
                        let t = Instant::now();
                        let of = comp_gpu
                            .as_mut()
                            .unwrap()
                            .process(&tex, cfg.region)
                            .map_err(|e| format!("gpu composite: {e}"))?;
                        composite_lat.push(t.elapsed().as_millis() as u64);
                        PendingFrame::Tex(of, pts)
                    }
                };
                // ---- Unified CPU overlay stage (render order) ----
                //   canvas → screen (composited above) → mouse
                //   highlight + cursor + click rings → webcam overlay
                //   → header/footer banners.
                // A GPU product reads back into CPU pixels whenever
                // ANY overlay is active (overlay sessions never open
                // dxgi_input — see try_dxgi); with everything off the
                // pure-GPU path is untouched.
                let cam_frame = match cam.as_ref() {
                    Some(c) if !cam_gave_up && c.alive() => c.latest(),
                    _ => None,
                };
                // Where the screen pixels landed — mouse fx and (under
                // ReserveSpace branding) the camera overlay map into
                // this rect.
                cur_content = match comp_kind {
                    CompositorBackend::Cpu => comp_cpu
                        .as_ref()
                        .map(|c| c.content_rect())
                        .unwrap_or(cur_content),
                    CompositorBackend::Gpu => {
                        let (cw, ch) = crop_dims_of(fx_src_dims);
                        compositor::letterbox_rect(cw, ch, p.width, p.height)
                    }
                };
                let overlays_active =
                    cam_frame.is_some() || mouse_fx.is_some() || branding.is_some();
                let mut product = product;
                if overlays_active {
                    if let PendingFrame::Tex(tex, pts) = product {
                        let need = (p.width * p.height * 4) as usize;
                        let mut of = out_pool
                            .as_mut()
                            .and_then(|po| po.acquire())
                            .filter(|f| f.data.len() >= need)
                            .unwrap_or_else(|| Frame::oneshot(p.width, p.height, vec![0u8; need]));
                        let d = edev.as_ref().ok_or("overlay readback without device")?;
                        let us =
                            d3d11_core::readback_frame(d, &tex.tex, &mut of.data, &mut staging_tex)
                                .map_err(|e| format!("readback-for-overlay: {e}"))?;
                        readback_lat.push(us / 1000);
                        of.pts_100ns = pts;
                        product = PendingFrame::Cpu(of);
                    }
                    if let PendingFrame::Cpu(of) = &mut product {
                        // 1) mouse effects — highlight, cursor, rings.
                        if let Some(fx) = &mouse_fx {
                            // Cursor position → output px via the same
                            // transform the screen pixels took; None =
                            // outside the capture area (skip drawing).
                            let cur = mouse_input::poll_cursor().and_then(|cs| {
                                compositor::map_screen_to_output(
                                    cs.pos,
                                    capture_origin,
                                    fx_src_dims,
                                    cfg.region,
                                    cur_content,
                                )
                                .map(|pt| (cs.icon, pt))
                            });
                            if let (Some(hl), Some((_, (ox, oy)))) = (fx.highlight, cur) {
                                compositor::draw_disc(
                                    &mut of.data,
                                    p.width,
                                    p.height,
                                    ox,
                                    oy,
                                    hl.radius_px,
                                    hl.rgb,
                                    hl.opacity_pct.min(100) * 255 / 100,
                                );
                            }
                            if fx.show_cursor {
                                if let Some((icon, (ox, oy))) = cur {
                                    if let Some(img) = cursor_cache.get(icon, fx.cursor_scale_pct) {
                                        compositor::blit_bgra(
                                            &mut of.data,
                                            p.width,
                                            p.height,
                                            &img.bgra,
                                            img.w,
                                            img.h,
                                            ox - img.hot_x,
                                            oy - img.hot_y,
                                            fx.cursor_color,
                                        );
                                    }
                                }
                            }
                            click_tracker.draw(
                                &mut of.data,
                                p.width,
                                p.height,
                                fx.click_fx.max_radius_px(),
                                fx.click_fx.duration(),
                            );
                        }
                        // 2) webcam overlay — inside the content band
                        // under ReserveSpace, anchored to the full
                        // canvas otherwise (legacy behavior).
                        if let Some(cf) = cam_frame {
                            let (ax, ay, aw, ah) = if force_cpu_composite {
                                cur_content
                            } else {
                                (0, 0, p.width, p.height)
                            };
                            let r = cfg.camera_overlay.resolve(aw, ah, cf.w, cf.h);
                            compositor::draw_overlay_ex(
                                &mut of.data,
                                p.width,
                                p.height,
                                &cf.data,
                                cf.w,
                                cf.h,
                                (r.0 + ax, r.1 + ay, r.2, r.3),
                                &cam_style,
                                &mut cam_mask,
                            );
                        }
                        // 3) banners last — always on top.
                        if let Some(b) = &branding {
                            compositor::draw_branding(&mut of.data, p.width, p.height, b);
                        }
                    }
                }
                if let Some(prev) = pending.replace(product) {
                    let dur = (pending.as_ref().unwrap().pts() - prev.pts()).max(1);
                    emit_sample(
                        &mut sink,
                        prev,
                        dur,
                        &mut first_probe,
                        &fault,
                        &mut samples_done,
                        &mut encode_lat,
                        &mut readback_lat,
                        &mut staging_tex,
                        &mut out_pool,
                        edev.as_deref(),
                        &eshared,
                        &mut reopen_cpu,
                        &mut input_path,
                    )?;
                }
                if !identity_checked && samples_done > 0 {
                    if let Some(name) = sink.as_mut().unwrap().encoder_identity(&table) {
                        // No silent fallback, both directions.
                        let vhw = sink.as_ref().unwrap().verified_hw();
                        if p.encoder == EncoderBackend::SwMft && vhw == Some(true) {
                            return Err(format!(
                                "SW profile resolved to HW MFT '{name}' — refusing silent fallback"
                            ));
                        }
                        if p.encoder == EncoderBackend::HwMft && vhw == Some(false) {
                            return Err(format!(
                                "HW profile resolved to SW MFT '{name}' — refusing silent fallback"
                            ));
                        }
                        identity_checked = true;
                    }
                }
            }
            // Drain: last frame's duration ends at recording stop.
            if let Some(last) = pending.take() {
                let end = eshared.rec_end_100ns.load(Ordering::Relaxed) as i64;
                let dur = (end - last.pts()).max(frame_dur_100ns);
                let t_last = Instant::now();
                emit_sample(
                    &mut sink,
                    last,
                    dur,
                    &mut first_probe,
                    &fault,
                    &mut samples_done,
                    &mut encode_lat,
                    &mut readback_lat,
                    &mut staging_tex,
                    &mut out_pool,
                    edev.as_deref(),
                    &eshared,
                    &mut reopen_cpu,
                    &mut input_path,
                )?;
                sco_log::slog!(
                    "[stop] enc: last frame WriteSample: {}ms",
                    t_last.elapsed().as_millis()
                );
            }
            // If the ONLY committed video sample was the tail frame
            // above, the pump hasn't spawned yet — do it now so the
            // tail-flushed audio blocks actually reach the sink.
            maybe_spawn_pump!();
            // Audio tail: close the channel and join the pump so EVERY
            // queued WriteSample(audio) has returned before the caller
            // runs sink.finish(). A pump parked in WriteSample wedges
            // this thread — bounded by the caller's enc-join budget,
            // which then salvages the fragment instead of hanging.
            drop(atx);
            let audio_samples = match audio_pump {
                Some(p) => match p.join() {
                    Ok(Ok(n)) => n,
                    Ok(Err(e)) => return Err(format!("audio pump: {e}")),
                    Err(_) => return Err("audio pump thread panicked".into()),
                },
                None => 0,
            };
            // Aux teardown on a helper thread: dropping the captures
            // joins their device threads (camera reader teardown ~0.5s
            // on slow USB units, WASAPI ~200ms/endpoint) — that cost
            // used to serialize into enc.join. Stop flags are already
            // raised by the caller; nothing past this point reads the
            // captures, so the joins can overlap the caller's sink
            // Finalize + publish + validate. Report values that need
            // the captures are extracted BEFORE the move.
            let audio_dropped_v: u64 = audio_caps.iter().map(|c| c.dropped()).sum();
            let camera_frames_v = cam.as_ref().map_or(0, |c| c.frames());
            let camera_ready_v = cam.as_ref().and_then(|c| c.ready_ms());
            let aux_teardown = std::thread::spawn(move || {
                let t_aux = Instant::now();
                drop(cam);
                drop(audio_caps);
                sco_log::slog!(
                    "[stop] aux device teardown: {}ms",
                    t_aux.elapsed().as_millis()
                );
            });
            Ok(EncOut {
                sink: sink.ok_or("encoder sink missing")?,
                init_ms,
                input_path,
                composite_lat,
                encode_lat,
                readback_lat,
                upload_lat,
                colorconv_lat,
                gpu_pool_bytes: comp_gpu.as_ref().map_or(0, |c| c.pool_bytes()),
                audio_dropped: audio_dropped_v,
                audio_samples,
                camera_frames: camera_frames_v,
                camera_ready_ms: camera_ready_v,
                first_video_pts_ms: first_probe.as_ref().map(|f| f.pts_100ns / 10_000),
                first_audio_pts_ms: first_audio_pts.map(|p| p / 10_000),
                first_frame_white_pct: first_probe.as_ref().and_then(|f| f.white_pct),
                first_frame_black_pct: first_probe.as_ref().and_then(|f| f.black_pct),
                aux_teardown: Some(aux_teardown),
            })
        });

        // ---- Recording-readiness gate (P0, owner directive) ----
        // RECORDING (state + media clock t0 + timer) starts ONLY once
        // every ENABLED source has proven it delivers media: screen
        // first frame, camera first frame (when enabled), an audio
        // packet from every enabled endpoint, encoder initialized.
        // All inits already run concurrently — camera negotiate on its
        // own thread, audio endpoints in parallel, sink+compositor on
        // the encoder thread — so the gate is a pure wait and a slow
        // USB camera becomes honest PREPARING time instead of a
        // missing overlay or an audio-only head in the output.
        // Timeout / dead device = hard PREPARING error naming the
        // device (the user explicitly enabled it; never silently
        // disabled).
        let mut gate_pending: u8 = 0x1 | 0x8; // screen + encoder always required
        if cam_gate.is_some() {
            gate_pending |= 0x2;
        }
        if !audio_caps.is_empty() || mic2_cap.is_some() {
            gate_pending |= 0x4;
        }
        shared.gate_pending.store(gate_pending, Ordering::Relaxed);
        let gate_deadline = Instant::now() + Duration::from_secs(30);
        // Audio gets its own tighter deadline: endpoint init already
        // succeeded and a healthy mic delivers packets in <100ms —
        // waiting 30s on a silent stream only delays the named error.
        let audio_deadline = Instant::now() + Duration::from_secs(8);
        // First WGC frame, held for re-injection after t0 — on a
        // static screen it may be the only frame WGC emits, so it
        // must not be consumed-and-lost by the readiness probe.
        let mut held_frame: Option<GpuFrame> = None;
        while gate_pending != 0 {
            // Async init failures (encoder thread) are published via
            // shared.fail — surface them immediately, not at timeout.
            if shared.state() == State::Error {
                return Err(shared
                    .err
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "pipeline error".into()));
            }
            if shared.stop.load(Ordering::Relaxed) {
                return Err("session stopped before recording started".into());
            }
            // Screen: GDI proves itself with a real probe grab
            // (discarded); WGC waits for the first arrived frame.
            if gate_pending & 0x1 != 0 {
                match cap_gdi.as_mut() {
                    Some(cap) => {
                        let mut probe = vec![0u8; (src_w * src_h * 4) as usize];
                        match cap.grab(&mut probe, false) {
                            Ok(_) => {
                                gate_pending &= !0x1;
                                shared
                                    .screen_ready_ms
                                    .store(t_wall.elapsed().as_millis() as u64, Ordering::Relaxed);
                            }
                            Err(e) => return Err(format!("screen capture: {e}")),
                        }
                    }
                    None => match cap_wgc.as_mut().unwrap().grab(Duration::from_millis(4)) {
                        Ok(Some(g)) => {
                            held_frame = Some(g);
                            gate_pending &= !0x1;
                            shared
                                .screen_ready_ms
                                .store(t_wall.elapsed().as_millis() as u64, Ordering::Relaxed);
                        }
                        Ok(None) => {}
                        Err(e) => return Err(format!("screen capture: {e}")),
                    },
                }
            }
            // Camera: first delivered frame. A Dead feed here = init
            // failure while explicitly enabled → hard error.
            if gate_pending & 0x2 != 0 {
                let c = cam_gate.as_ref().unwrap();
                if c.dead() {
                    return Err(format!(
                        "camera '{}' failed to start: {}",
                        cfg.camera
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("(default)"),
                        c.init_error().unwrap_or_else(|| "device lost".into())
                    ));
                }
                if c.frames() > 0 {
                    gate_pending &= !0x2;
                }
            }
            // Audio: every enabled endpoint (mic1/sys mix sources AND
            // the backup mic) must prove its stream runs. MIC proof =
            // ≥1 delivered packet (a live mic emits ~100/s even in
            // silence). LOOPBACK proof = packet OR `primed` — on an
            // idle desktop WASAPI loopback legitimately delivers NO
            // packets until audio plays (the event never fires), so
            // a healthy-but-silent render endpoint answers a priming
            // GetBuffer instead. A post-start stream error surfaces
            // immediately, not at the audio deadline.
            if gate_pending & 0x4 != 0 {
                let audio_up = |c: &Arc<AudioCapture>| {
                    c.packets() > 0 || (c.flow() == AudioFlow::Loopback && c.primed())
                };
                let dead = audio_caps
                    .iter()
                    .chain(mic2_cap.iter())
                    .find_map(|c| c.fatal_error().map(|e| (c.label().to_string(), e)));
                if let Some((lbl, e)) = dead {
                    return Err(format!("audio endpoint '{lbl}' failed: {e}"));
                }
                if audio_caps.iter().all(audio_up) && mic2_cap.as_ref().is_none_or(audio_up) {
                    gate_pending &= !0x4;
                    shared
                        .audio_ready_ms
                        .store(t_wall.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
            }
            // Encoder: sink + compositor init on the encoder thread.
            if gate_pending & 0x8 != 0 && shared.enc_ready.load(Ordering::Relaxed) {
                gate_pending &= !0x8;
            }
            shared.gate_pending.store(gate_pending, Ordering::Relaxed);
            if gate_pending == 0 {
                break;
            }
            // Audio deadline: name the endpoint(s) still silent —
            // never a vague "audio endpoint" after 30s.
            if gate_pending & 0x4 != 0 && Instant::now() >= audio_deadline {
                let pending: Vec<String> = audio_caps
                    .iter()
                    .chain(mic2_cap.iter())
                    .filter(|c| {
                        !(c.packets() > 0 || (c.flow() == AudioFlow::Loopback && c.primed()))
                    })
                    .map(|c| c.label().to_string())
                    .collect();
                return Err(format!(
                    "audio readiness timeout (8s) — endpoint(s) not streaming: {}. \
                     A mic must deliver packets; loopback delivers only while audio plays. \
                     Check the device(s) or disable them.",
                    pending.join(", ")
                ));
            }
            if Instant::now() >= gate_deadline {
                let mut waiting: Vec<String> = Vec::new();
                if gate_pending & 0x1 != 0 {
                    waiting.push("screen capture (no frame)".into());
                }
                if gate_pending & 0x2 != 0 {
                    waiting.push(format!(
                        "camera '{}'",
                        cfg.camera
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("(default)")
                    ));
                }
                if gate_pending & 0x4 != 0 {
                    waiting.push("audio endpoint".into());
                }
                if gate_pending & 0x8 != 0 {
                    waiting.push("encoder".into());
                }
                return Err(format!(
                    "recording readiness timeout (30s) — still waiting for: {}. \
                     Check the device(s) or disable them.",
                    waiting.join(", ")
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        shared.gate_pending.store(0, Ordering::Relaxed);

        // ---- RECORDING ----
        // All enabled sources proven → arm the media clock (t0) and
        // flip state. Everything before this line is PREPARING time.
        rep.preparing_ms = t_wall.elapsed().as_millis() as u64;
        shared.set_state(State::Recording);
        sco_log::slog!(
            "state=RECORDING combo={} preparing={}ms screen_ready={:?}ms audio_ready={:?}ms",
            rep.backend_combo,
            rep.preparing_ms,
            shared.screen_ready_ms.load(Ordering::Relaxed),
            shared.audio_ready_ms.load(Ordering::Relaxed),
        );
        let mut t0 = Instant::now(); // wall-clock pacing origin (re-anchored on resume)
        let session_t0_qpc = qpc_100ns(); // single media-timeline origin
        shared.t0_qpc_100ns.store(session_t0_qpc, Ordering::Relaxed);
        // Drop clicks recorded during PREPARING — they must not
        // surface as ripples at frame 0.
        mouse_input::clear_clicks();
        if let Some(w) = cap_wgc.as_mut() {
            w.start_clock_at(session_t0_qpc);
        }
        // Arm every audio origin — mic1/sys mix sources AND the backup
        // mic — on the same session t0 so all timelines agree.
        for c in audio_caps.iter().chain(mic2_cap.iter()) {
            c.t0_qpc_100ns
                .store(session_t0_qpc as u64, Ordering::Relaxed);
        }

        // Capture loop. GDI: paced by absolute deadline (pts = real
        // grab completion). WGC: arrival-driven — pts = WGC
        // SystemRelativeTime on the same QPC domain as the session
        // clock; "no frame" = static screen, not a missed slot.
        let mut capture_lat = Vec::<u64>::new();
        let mut slot: u64 = 0;
        let mut faults_done = 0u64;
        let mut alive_check = Instant::now();
        // F4: frames arriving while paused (or carried over from the
        // paused span in the WGC frame pool) must never reach the
        // encoder — they are dropped by these two thresholds.
        //   last_sent_pts  — strict monotonicity guard on the media ts
        //   min_accept_pts — media time at the last resume; anything
        //                    stamped earlier belongs to the pause span.
        let mut last_sent_pts = i64::MIN;
        let mut min_accept_pts = i64::MIN;
        // Target-loss is terminal but NOT a reason to discard footage:
        // defer the error, finalize/publish the partial output, then
        // report the error with the file already valid on disk.
        let mut deferred_target_loss: Option<String> = None;
        // Transient-grab tolerance (Bandicam-style): a single BitBlt
        // miss — secure desktop/UAC, screen lock, driver flip — drops
        // the slot instead of killing the session; the media-clock gap
        // simply widens the previous frame. Only a sustained outage
        // (>5 s consecutive) is fatal. `Some(t)` = first failure of the
        // current streak; cleared on the next successful grab.
        let mut first_fail_at: Option<Instant> = None;
        // Re-inject the gate-probe frame: the newest screen content at
        // RECORDING entry — on a static screen possibly the only frame
        // WGC will ever emit this session. Stamped on the media clock
        // (≈0); materialize clamps any pre-t0 backlog to pts=0 too, so
        // no negative pts can reach the muxer.
        if let Some(mut g) = held_frame.take() {
            g.pts_100ns = shared.media_now_100ns().max(0);
            shared.captured.fetch_add(1, Ordering::Relaxed);
            last_sent_pts = g.pts_100ns;
            // +1 BEFORE the send: the consumer may fetch_sub the moment
            // the frame lands — adding after the send races into a
            // transient underflow (queued wraps to u64::MAX, then +1
            // overflows in debug builds).
            shared.queued.fetch_add(1, Ordering::Relaxed);
            match tx.try_send(PixelFrame::Gpu(g)) {
                Ok(()) => {
                    let q = shared.queued.load(Ordering::Relaxed);
                    shared.queue_hwm.fetch_max(q, Ordering::Relaxed);
                }
                Err(_) => {
                    shared.queued.fetch_sub(1, Ordering::Relaxed);
                    shared.queue_drops.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        while !shared.stop.load(Ordering::Relaxed) {
            // ---- F4 pause freeze ----
            // Suspend slot production entirely. The media clock is
            // already frozen (pause_begin set by Session::pause), audio
            // packets are discarded at source. On resume: re-anchor the
            // pacing origin so the pause isn't consumed as missed
            // slots, re-anchor the WGC media origin to the compressed
            // timeline, and set min_accept_pts so backlog frames from
            // the paused span are dropped.
            if shared.is_paused() {
                let p_start = Instant::now();
                while shared.is_paused() && !shared.stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                let p_span = p_start.elapsed();
                t0 += p_span;
                alive_check += p_span;
                if let Some(w) = cap_wgc.as_mut() {
                    // resume() has already folded the span into
                    // paused_total — new WGC origin = t0 + paused_total.
                    w.start_clock_at(
                        session_t0_qpc + shared.paused_total_100ns.load(Ordering::Relaxed),
                    );
                }
                min_accept_pts = shared.media_now_100ns();
                continue;
            }
            let deadline = t0 + interval.mul_f64(slot as f64);
            match cap_gdi.as_mut() {
                Some(cap) => {
                    // F1 target-loss: GDI captures the monitor and crops,
                    // so a closed window is invisible to the grab itself.
                    // Poll IsWindow on a 1s cadence; terminate WITHOUT
                    // auto-switching to any other target (owner rule).
                    if let (Some(wh), true) =
                        (cfg.window, alive_check.elapsed() > Duration::from_secs(1))
                    {
                        alive_check = Instant::now();
                        let hwnd = windows::Win32::Foundation::HWND(wh as *mut _);
                        // SAFETY: IsWindow is safe to call with any hwnd
                        // value — it simply returns false for dead ones.
                        let valid = unsafe {
                            windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd))
                        };
                        if !valid.as_bool() {
                            shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                            deferred_target_loss = Some(format!(
                                "window {:#x} closed — session terminated (no auto-switch)",
                                wh
                            ));
                            break;
                        }
                    }
                    let now = Instant::now();
                    if deadline > now {
                        std::thread::sleep(deadline - now);
                    }
                    if shared.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if shared.is_paused() {
                        continue; // F4: freeze before producing the slot
                    }
                    shared.capture_attempts.fetch_add(1, Ordering::Relaxed);
                    match cap_pool.as_ref().unwrap().acquire() {
                        Some(mut f) => {
                            if matches!(cfg.fault, Fault::CaptureErrorAtSample(n) if faults_done >= n)
                            {
                                shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                                return Err("capture failure (injected)".into());
                            }
                            match cap.grab(&mut f.data, capture_cursor) {
                                Ok(ms) => {
                                    faults_done += 1;
                                    first_fail_at = None;
                                    capture_lat.push(ms);
                                    // F4: stamp on the (possibly
                                    // frozen/shifted) media clock.
                                    f.pts_100ns = shared.media_now_100ns();
                                    shared.captured.fetch_add(1, Ordering::Relaxed);
                                    if shared.is_paused() {
                                        continue; // grabbed mid-pause — emit nothing
                                    }
                                    last_sent_pts = f.pts_100ns;
                                    shared.queued.fetch_add(1, Ordering::Relaxed);
                                    match tx.try_send(PixelFrame::Cpu(f)) {
                                        Ok(()) => {
                                            let q = shared.queued.load(Ordering::Relaxed);
                                            shared.queue_hwm.fetch_max(q, Ordering::Relaxed);
                                        }
                                        Err(mpsc::TrySendError::Full(_)) => {
                                            shared.queued.fetch_sub(1, Ordering::Relaxed);
                                            shared.queue_drops.fetch_add(1, Ordering::Relaxed);
                                        }
                                        Err(mpsc::TrySendError::Disconnected(_)) => {
                                            shared.queued.fetch_sub(1, Ordering::Relaxed);
                                            break;
                                        }
                                    }
                                }
                                Err(e) => {
                                    shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                                    match first_fail_at {
                                        None => {
                                            first_fail_at = Some(Instant::now());
                                            sco_log::slog!(
                                                "capture: transient grab failure — dropping slots ({e})"
                                            );
                                        }
                                        Some(t) if t.elapsed() > Duration::from_secs(5) => {
                                            return Err(format!("capture: {e} (sustained >5s)"));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        None => {
                            shared.pool_drops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                None => {
                    // WGC: wait for a frame until just past the slot
                    // deadline; timeout = static screen (no_change), not
                    // a missed capture slot.
                    let cap = cap_wgc.as_mut().unwrap();
                    if alive_check.elapsed() > Duration::from_secs(1) {
                        alive_check = Instant::now();
                        // Real GPU-memory sampling (IDXGIAdapter3) on
                        // the same 1s cadence — driver-side usage,
                        // separate from app pool byte accounting.
                        if let Some((lu, _lb, su, _sb)) = cap.video_mem_info() {
                            shared.gpu_mem_local_peak.fetch_max(lu, Ordering::Relaxed);
                            shared.gpu_mem_shared_peak.fetch_max(su, Ordering::Relaxed);
                        }
                        let alive = cap.target_alive() && !matches!(cfg.fault, Fault::MonitorLost);
                        if !alive {
                            shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                            let what = if let Some(h) = cfg.window {
                                format!("window {h:#x} closed")
                            } else {
                                format!("monitor {} disconnected", cap.monitor.device)
                            };
                            deferred_target_loss =
                                Some(format!("{what} — session terminated (no auto-switch)"));
                            break;
                        }
                    }
                    // Pace to the slot deadline first: arrivals during
                    // the slot accumulate in the WGC frame pool; the
                    // post-deadline grab drains to the NEWEST frame —
                    // one sample per slot, superseded arrivals counted
                    // as wgc_stale_dropped. Frames arriving faster than
                    // the target rate are decimated to the CFR grid.
                    let now = Instant::now();
                    if deadline > now {
                        std::thread::sleep(deadline - now);
                    }
                    if shared.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if shared.is_paused() {
                        continue; // F4: freeze before producing the slot
                    }
                    shared.capture_attempts.fetch_add(1, Ordering::Relaxed);
                    match cap.grab(Duration::from_millis(4)) {
                        Ok(Some(g)) => {
                            first_fail_at = None;
                            capture_lat.push(0);
                            shared.captured.fetch_add(1, Ordering::Relaxed);
                            let sup = cap.take_superseded();
                            if sup > 0 {
                                shared.stale_drops.fetch_add(sup, Ordering::Relaxed);
                            }
                            // F4: drop frames that belong to the paused
                            // span — either grabbed while the pause flag
                            // was already set, or backlog arrivals whose
                            // pts lands below the resume point.
                            if shared.is_paused()
                                || g.pts_100ns < min_accept_pts
                                || g.pts_100ns <= last_sent_pts
                            {
                                shared.stale_drops.fetch_add(1, Ordering::Relaxed);
                                continue;
                            }
                            last_sent_pts = g.pts_100ns;
                            shared.queued.fetch_add(1, Ordering::Relaxed);
                            match tx.try_send(PixelFrame::Gpu(g)) {
                                Ok(()) => {
                                    let q = shared.queued.load(Ordering::Relaxed);
                                    shared.queue_hwm.fetch_max(q, Ordering::Relaxed);
                                }
                                Err(mpsc::TrySendError::Full(PixelFrame::Gpu(g))) => {
                                    drop(g);
                                    shared.queued.fetch_sub(1, Ordering::Relaxed);
                                    shared.queue_drops.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(mpsc::TrySendError::Disconnected(_)) => {
                                    shared.queued.fetch_sub(1, Ordering::Relaxed);
                                    break;
                                }
                                Err(_) => {
                                    shared.queued.fetch_sub(1, Ordering::Relaxed);
                                }
                            }
                        }
                        Ok(None) => {
                            first_fail_at = None;
                            shared.no_change.fetch_add(1, Ordering::Relaxed);
                            // Static-screen freshness: mouse fx /
                            // webcam must animate even when WGC emits
                            // nothing — replay the retained last frame
                            // stamped at media-now so the compositor
                            // produces a fresh output frame this slot.
                            if live_overlays {
                                if let Some(g) = cap.replay_last(shared.media_now_100ns().max(0)) {
                                    if g.pts_100ns > last_sent_pts && !shared.is_paused() {
                                        last_sent_pts = g.pts_100ns;
                                        shared.queued.fetch_add(1, Ordering::Relaxed);
                                        match tx.try_send(PixelFrame::Gpu(g)) {
                                            Ok(()) => {
                                                let q = shared.queued.load(Ordering::Relaxed);
                                                shared.queue_hwm.fetch_max(q, Ordering::Relaxed);
                                            }
                                            Err(mpsc::TrySendError::Full(PixelFrame::Gpu(g))) => {
                                                drop(g);
                                                shared.queued.fetch_sub(1, Ordering::Relaxed);
                                                shared.queue_drops.fetch_add(1, Ordering::Relaxed);
                                            }
                                            Err(mpsc::TrySendError::Disconnected(_)) => {
                                                shared.queued.fetch_sub(1, Ordering::Relaxed);
                                                break;
                                            }
                                            Err(_) => {
                                                shared.queued.fetch_sub(1, Ordering::Relaxed);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if e.contains("pool exhausted") {
                                shared.pool_drops.fetch_add(1, Ordering::Relaxed);
                            } else {
                                shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                                match first_fail_at {
                                    None => {
                                        first_fail_at = Some(Instant::now());
                                        sco_log::slog!(
                                            "wgc capture: transient failure — dropping slots ({e})"
                                        );
                                    }
                                    Some(t) if t.elapsed() > Duration::from_secs(5) => {
                                        return Err(format!("wgc capture: {e} (sustained >5s)"));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    if matches!(cfg.fault, Fault::CaptureErrorAtSample(n) if faults_done >= n) {
                        shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                        return Err("capture failure (injected)".into());
                    }
                    if matches!(cfg.fault, Fault::DeviceRemovedAt(n) if faults_done >= n) {
                        shared.capture_failures.fetch_add(1, Ordering::Relaxed);
                        return Err("D3D11 device removed (injected)".into());
                    }
                    faults_done += 1;
                }
            }
            slot += 1;
        }
        let rec_wall = t0.elapsed();
        // F4: the recording end on the MEDIA clock — frozen while
        // paused, so a stop-during-pause ends the timeline at the
        // pause boundary, and completed pauses are compressed out.
        let rec_end_media = shared.media_now_100ns().max(0);
        shared
            .rec_end_100ns
            .store(rec_end_media as u64, Ordering::Relaxed);
        // "recording wall" = active media time (the duration the video
        // must match); paused wall time is reported separately.
        rep.recording_wall_ms = (rec_end_media / 10_000) as u64;
        rep.paused_ms = (shared.paused_elapsed_100ns().max(0) / 10_000) as u64;
        rep.pause_events = shared.pause_events.load(Ordering::Relaxed);
        rep.actual_capture_fps =
            shared.captured.load(Ordering::Relaxed) as f64 / rec_wall.as_secs_f64().max(0.001);

        // ---- STOPPING / FINALIZING ----
        let t_stop = Instant::now();
        if shared.state() != State::Error {
            shared.set_state(State::Stopping);
        }
        sco_log::slog!(
            "state=STOPPING recording={}ms captured={} written={} qdrops={} paused={}ms",
            rep.recording_wall_ms,
            shared.captured.load(Ordering::Relaxed),
            shared.written.load(Ordering::Relaxed),
            shared.queue_drops.load(Ordering::Relaxed),
            rep.paused_ms,
        );
        // Raise every aux-source stop flag UP FRONT: each WASAPI
        // endpoint's capture thread exits on its own ~200ms poll
        // cadence, so signalling them together lets those threads exit
        // concurrently and the joins (on Drop — moved to a helper
        // thread inside the encoder drain below) overlap the drain +
        // finalize instead of serializing the stop path. Buffered
        // chunks stay readable for the final drains.
        for c in audio_caps.iter().chain(mic2_cap.iter()) {
            c.request_stop();
        }
        drop(tx); // close channel → encoder drains, then returns sink.
                  // WGC keeps producing frames into its pool until the session
                  // closes — stop production NOW so drain-time arrivals never
                  // accumulate; pool/item objects still drop at teardown.
        if let Some(w) = cap_wgc.as_mut() {
            w.stop_capture();
        }
        // Backup mic: stop the drain thread — it flushes the capture
        // queue, clips the tail at rec_end_100ns and finalizes the m4a
        // container. Releasing the pipeline's capture handle leaves
        // the writer thread holding the last Arc, so the WASAPI
        // thread stops when the writer exits. A failure to
        // write/finalize is a session error (explicit request — no
        // silent loss); the bounded finish abandons a parked MF call
        // and keeps the playable fMP4 fragment.
        drop(mic2_cap);
        let mic2_stats = mic2_out.as_mut().map(|m| m.finish()).transpose()?;
        sco_log::slog!(
            "[stop] mic2 m4a finalize: {}ms",
            t_stop.elapsed().as_millis()
        );
        if let Some(st) = &mic2_stats {
            rep.audio_mic2_samples = st.frames;
            rep.audio_mic2_duration_ms = st.duration_ms;
            rep.audio_mic2_dropped = st.dropped;
        }
        rep.encoder_stalled = shared.enc_stalled.load(Ordering::Relaxed);
        rep.audio_pump_drops = shared.audio_pump_drops.load(Ordering::Relaxed);
        // Stalled encoder (watchdog-latched): the in-flight
        // WriteSample is parked for good — give it a short grace to
        // disprove the diagnosis, then salvage the fragment instead
        // of waiting out the full drain bound on a dead encoder.
        let join_budget = if rep.encoder_stalled {
            sco_log::slog!("[stop] encoder stalled — fast-salvage stop (5s grace)");
            Duration::from_secs(5)
        } else {
            ENC_JOIN_TIMEOUT
        };
        // Bounded join — `enc.join()` has no timeout and the drain
        // ends in throttled WriteSample calls that can park forever
        // on a drowned MFT. Rust can't cancel the blocked thread, so
        // the join itself runs on a helper; on timeout we keep the
        // playable fragment and end the session as an error instead
        // of hanging in STOPPING (the owner-facing "Stop does
        // nothing" bug). 15 s heartbeat logs show a legit slow drain
        // is still making the stop wait visible.
        let (jtx, jrx) = mpsc::channel();
        let _enc_joiner = std::thread::Builder::new()
            .name("enc-join".into())
            .spawn(move || {
                let _ = jtx.send(enc.join());
            });
        let joined = {
            let mut waited = Duration::ZERO;
            loop {
                // 5s ticks so the stalled fast-salvage budget (5s)
                // isn't overshot by the heartbeat interval.
                match jrx.recv_timeout(Duration::from_secs(5)) {
                    Ok(r) => break Some(r),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        waited += Duration::from_secs(5);
                        if waited >= join_budget {
                            break None;
                        }
                        if waited.as_secs().is_multiple_of(15) {
                            sco_log::slog!(
                                "[stop] encoder drain still running after {}s",
                                waited.as_secs()
                            );
                        }
                    }
                    // Helper died before sending — same abandon path.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                }
            }
        };
        let EncOut {
            sink,
            init_ms,
            input_path,
            mut composite_lat,
            mut encode_lat,
            mut readback_lat,
            mut upload_lat,
            mut colorconv_lat,
            gpu_pool_bytes,
            audio_dropped,
            audio_samples,
            camera_frames,
            camera_ready_ms,
            first_video_pts_ms,
            first_audio_pts_ms,
            first_frame_white_pct,
            first_frame_black_pct,
            aux_teardown,
        } = match joined {
            Some(Ok(Ok(v))) => v,
            Some(Ok(Err(e))) => return Err(e),
            Some(Err(_)) => return Err("encoder thread panicked".into()),
            None => {
                return Err(abandon_stuck_sink(
                    &mut rep,
                    &tmp,
                    &abs_out,
                    "encoder drain+join",
                    join_budget.as_secs(),
                ));
            }
        };
        sco_log::slog!(
            "[stop] encoder drain+join: {}ms",
            t_stop.elapsed().as_millis()
        );
        rep.encoder_init_ms = init_ms;
        rep.gpu_input_path = input_path;
        rep.screen_ready_ms = match shared.screen_ready_ms.load(Ordering::Relaxed) {
            u64::MAX => None,
            v => Some(v),
        };
        rep.audio_ready_ms = match shared.audio_ready_ms.load(Ordering::Relaxed) {
            u64::MAX => None,
            v => Some(v),
        };
        rep.first_video_pts_ms = first_video_pts_ms;
        rep.first_audio_pts_ms = first_audio_pts_ms;
        rep.first_frame_white_pct = first_frame_white_pct;
        rep.first_frame_black_pct = first_frame_black_pct;
        // Per-component memory accounting (D6.2): app-owned pool bytes
        // vs driver-side GPU usage (sampled via IDXGIAdapter3).
        rep.app_cpu_pool_mb = ((if cap_pool.is_some() {
            src_w as u64 * src_h as u64 * 4 * (p.queue_depth + 2) as u64
        } else {
            0
        }) + (p.width as u64 * p.height as u64 * 4 * 2))
            / (1024 * 1024);
        rep.app_gpu_pool_mb =
            (gpu_pool_bytes + cap_wgc.as_ref().map_or(0, |c| c.pool_bytes())) / (1024 * 1024);
        rep.gpu_mem_local_peak_mb =
            shared.gpu_mem_local_peak.load(Ordering::Relaxed) / (1024 * 1024);
        rep.gpu_mem_shared_peak_mb =
            shared.gpu_mem_shared_peak.load(Ordering::Relaxed) / (1024 * 1024);
        rep.composite_ms = percentiles(&mut composite_lat);
        rep.encode_ms = percentiles(&mut encode_lat);
        rep.capture_ms = percentiles(&mut capture_lat);
        rep.readback_ms = percentiles(&mut readback_lat);
        rep.upload_ms = percentiles(&mut upload_lat);
        rep.colorconv_ms = percentiles(&mut colorconv_lat);

        if shared.state() == State::Error {
            return Err(shared.err.lock().unwrap().clone().unwrap_or_default());
        }
        shared.set_state(State::Finalizing);
        if matches!(cfg.fault, Fault::DiskFullAtFinalize) {
            return Err("disk full (injected at finalize)".into());
        }
        let t_fin = Instant::now();
        // Finalize drains the MFT's pending output — the same class
        // of park-forever MF call as WriteSample, so bound it the
        // same way (helper thread owns the sink; on timeout the
        // fragment is still kept).
        let (ftx, frx) = mpsc::channel();
        let _fin_joiner = std::thread::Builder::new()
            .name("sink-finalize".into())
            .spawn(move || {
                let _ = ftx.send(sink.finish());
            });
        // Same fast-salvage policy as the drain join: a stalled
        // encoder gets a short grace, then the fragment is kept.
        let fin_budget = if rep.encoder_stalled {
            Duration::from_secs(10)
        } else {
            FINALIZE_TIMEOUT
        };
        let stats = match frx.recv_timeout(fin_budget) {
            Ok(r) => r?,
            Err(_) => {
                return Err(abandon_stuck_sink(
                    &mut rep,
                    &tmp,
                    &abs_out,
                    "sink Finalize",
                    fin_budget.as_secs(),
                ));
            }
        };
        sco_log::slog!("[stop] sink Finalize: {}ms", t_fin.elapsed().as_millis());
        rep.finalize_ms = stats.finalize_ms;
        rep.encoder_name = stats.encoder_name;
        rep.encoder_verified_hw = stats.encoder_hw;
        rep.audio_samples = stats.audio_samples_in + audio_samples;
        rep.audio_dropped = audio_dropped;
        rep.camera_frames = camera_frames;
        rep.camera_ready_ms = camera_ready_ms;

        // Publish: rename .part → final. Failure keeps .part evidence.
        std::fs::rename(&tmp, &abs_out).map_err(|e| format!("publish rename: {e}"))?;
        rep.output_path = abs_out.clone();
        rep.output_bytes = std::fs::metadata(&abs_out).map(|m| m.len()).unwrap_or(0);
        sco_log::slog!(
            "published: {} ({} bytes)",
            abs_out.display(),
            rep.output_bytes
        );
        // Backup mic publishes with the same semantics: rename the
        // finalized .part.m4a → .mic2.m4a only after the mp4 rename
        // succeeded; on failure the .part.m4a remains as evidence.
        if let Some(m) = &mic2_out {
            std::fs::rename(&m.part_path, &m.final_path)
                .map_err(|e| format!("mic2 publish rename: {e}"))?;
            rep.audio_mic2_path = m.final_path.clone();
        }

        // Validate produced mp4 (parse + duration + sample count).
        let v: Mp4Validation = media_encoder::validate_mp4(&abs_out, true);
        if !v.ok {
            return Err(format!(
                "output validation: {}",
                v.error.unwrap_or_default()
            ));
        }
        let expect_audio = cfg.audio_mic.is_some() || cfg.audio_system;
        if expect_audio {
            if !v.has_audio || v.audio_samples == 0 {
                return Err("output validation: audio stream missing/empty".into());
            }
            if !v.audio_ts_monotonic {
                return Err("output validation: non-monotonic audio timestamps".into());
            }
            let video_end_ms = (v.last_sample_end_100ns / 10_000).max(0) as u64;
            let audio_end_ms = (v.audio_last_sample_end_100ns / 10_000).max(0) as u64;
            if audio_end_ms.abs_diff(video_end_ms) > 150 {
                return Err(format!(
                    "output validation: A/V end drift {}ms exceeds 150ms \
                     (video_end={video_end_ms}ms audio_end={audio_end_ms}ms)",
                    audio_end_ms.abs_diff(video_end_ms)
                ));
            }
        }
        rep.audio_readback_samples = v.audio_samples;
        rep.audio_media_duration_ms = (v.audio_last_sample_end_100ns / 10_000).max(0) as u64;
        rep.audio_ts_monotonic = v.audio_ts_monotonic;
        rep.mp4_duration_s = v.duration_s;
        rep.mp4_samples = v.video_samples;
        // Media duration for the gate = last sample's end timestamp —
        // the real timeline coverage, not just the container field.
        rep.output_media_duration_ms = (v.last_sample_end_100ns / 10_000).max(0) as u64;
        sco_log::slog!(
            "[stop] finalize→validated: {}ms",
            t_fin.elapsed().as_millis()
        );
        // Aux teardown (camera reader + WASAPI joins) ran alongside
        // the drain/finalize above — join so the session only reports
        // done once the devices are really released.
        let t_aux = Instant::now();
        if let Some(h) = aux_teardown {
            let _ = h.join();
        }
        if t_aux.elapsed().as_millis() > 1 {
            sco_log::slog!(
                "[stop] aux teardown join wait: {}ms",
                t_aux.elapsed().as_millis()
            );
        }
        // Capture-side teardown — timed: WGC frame-pool close + GDI
        // handles + the D3D11 device release.
        let t_td = Instant::now();
        drop(cap_wgc);
        drop(cap_gdi);
        drop(dev);
        drop(audio_caps);
        sco_log::slog!(
            "[stop] capture/device teardown: {}ms",
            t_td.elapsed().as_millis()
        );
        sco_log::slog!("[stop] total: {}ms", t_stop.elapsed().as_millis());
        if let Some(e) = deferred_target_loss {
            return Err(e);
        }
        Ok(())
    };

    match run() {
        Ok(()) => {
            rep.final_state = State::Completed;
            shared.set_state(State::Completed);
            sco_log::slog!(
                "session done: {} written={} captured={} dropped={} recording={}ms wall={:.1}s",
                if rep.output_bytes > 0 {
                    format!("{} bytes", rep.output_bytes)
                } else {
                    "no output".into()
                },
                rep.frames_written,
                shared.captured.load(Ordering::Relaxed),
                shared.queue_drops.load(Ordering::Relaxed)
                    + shared.pool_drops.load(Ordering::Relaxed),
                rep.recording_wall_ms,
                t_wall.elapsed().as_secs_f64(),
            );
        }
        Err(e) => {
            rep.final_state = State::Error;
            rep.error = Some(e.clone());
            sco_log::slog!("session ERROR: {e}");
            shared.fail(e);
        }
    }
    rep.wall_s = t_wall.elapsed().as_secs_f64();
    rep.capture_attempts = shared.capture_attempts.load(Ordering::Relaxed);
    rep.frames_captured = shared.captured.load(Ordering::Relaxed);
    rep.capture_failures = shared.capture_failures.load(Ordering::Relaxed);
    rep.pool_drops = shared.pool_drops.load(Ordering::Relaxed);
    rep.queue_drops = shared.queue_drops.load(Ordering::Relaxed);
    rep.frames_dropped = rep.pool_drops + rep.queue_drops;
    rep.frames_written = shared.written.load(Ordering::Relaxed);
    rep.queue_high_water = shared.queue_hwm.load(Ordering::Relaxed);
    rep.duplicated_frames = rep.mp4_samples as i64 - rep.frames_written as i64;
    rep.wgc_no_change = shared.no_change.load(Ordering::Relaxed);
    rep.wgc_stale_dropped = shared.stale_drops.load(Ordering::Relaxed);
    rep.mouse_clicks = shared.mouse_clicks.load(Ordering::Relaxed);
    rep.gpu_pool_hwm = shared.gpu_pool_hwm.load(Ordering::Relaxed);

    // Duration gate (section D): error <= max(2 frame intervals, 100ms).
    let gate_ms = duration_gate_limit_ms(cfg.profile.fps);
    rep.duration_error_ms = rep.recording_wall_ms.abs_diff(rep.output_media_duration_ms);
    rep.duration_gate_pass =
        rep.final_state == State::Completed && rep.duration_error_ms <= gate_ms;
    rep.scheduled_slots = scheduled_slots(rep.recording_wall_ms, cfg.profile.fps);
    rep.missed_capture_slots = rep.scheduled_slots.saturating_sub(rep.capture_attempts);
    // Performance label — functional PASS never implies performance
    // PASS (section E). WGC is event-driven: a quiet desktop delivers
    // no frames, so "missed" is only meaningful for paced (GDI) capture;
    // WGC degraded = drops/failures, not no-change polls.
    rep.capture_status = if rep.final_state != State::Completed {
        "DEGRADED".into()
    } else if cfg.profile.capture == CaptureBackend::Wgc {
        // Superseded arrivals (wgc_stale_dropped) are the designed
        // newest-per-slot decimation, not a fault.
        if rep.queue_drops + rep.pool_drops > 0 {
            "DEGRADED".into()
        } else {
            "OK".into()
        }
    } else if rep.missed_capture_slots * 100 > rep.scheduled_slots.max(1) {
        "CAPTURE-BOUND".into()
    } else {
        "OK".into()
    };
    // D6.7: overload = real drops OR encoder p99 above a frame
    // interval (needs enough samples — a single first-frame warmup
    // spike on a static desktop is not sustained overload).
    rep.overload_detected = rep.queue_drops + rep.pool_drops > 0
        || (rep.encode_ms.samples >= 10
            && rep.encode_ms.p99_ms as u64 > (1000 / cfg.profile.fps.max(1)) as u64);
    sampler.stop_and_fill(&mut rep);
    rep
}

/// Duration acceptance limit: max(2 frame intervals, 100 ms).
fn duration_gate_limit_ms(fps: u32) -> u64 {
    ((2_000.0 / fps as f64).max(100.0)) as u64
}

/// Slots the pacing loop should have attempted in `wall_ms`.
fn scheduled_slots(wall_ms: u64, fps: u32) -> u64 {
    (wall_ms as f64 / (1000.0 / fps as f64)).floor() as u64
}

/// Sample durations (100ns) for a list of real-clock capture timestamps:
/// lookahead deltas, with the last sample ending at `end_100ns` (recording
/// stop). Sum of durations always covers [first_pts, end] — the output
/// timeline tracks the wall clock even when captures are late or missing.
/// This is the P0 fix: previously pts = slot_index * interval, so a capture
/// slower than the slot compressed the timeline (15 s wall → 14.25 s mp4).
/// (Test-only mirror of the encoder thread's streaming lookahead — the
/// production path computes the same durations incrementally without
/// buffering all timestamps.)
#[cfg(test)]
fn sample_durations_100ns(pts: &[i64], end_100ns: i64, frame_dur_100ns: i64) -> Vec<i64> {
    pts.iter()
        .enumerate()
        .map(|(i, &p)| {
            let next = pts.get(i + 1).copied().unwrap_or(end_100ns);
            (next - p).max(if i + 1 == pts.len() {
                frame_dur_100ns
            } else {
                1
            })
        })
        .collect()
}

// ---- F2: audio mixing -----------------------------------------------
// Timestamped chunks are kept as sparse pieces: capture gaps are silence
// by construction, not by materializing seconds of zeroes (bounded memory).
// Blocks are emitted only when their end is older than a small jitter
// horizon on the SAME QPC session clock as video — audio never runs ahead
// of wall time and late/missing packets leave true silence.

struct AudioPiece {
    /// Absolute session sample-index of the first frame in `pcm`.
    start: i64,
    /// Interleaved f32 PCM in the sink format, gain already applied.
    pcm: Vec<f32>,
}

struct AudioSrc {
    pieces: std::collections::VecDeque<AudioPiece>,
}

struct AudioMixer {
    srcs: Vec<AudioSrc>,
    /// Next un-emitted sample index (frames, not interleaved samples).
    cursor: i64,
    rate: u32,
    ch: u16,
    gains: Vec<f32>,
}

impl AudioMixer {
    fn with_gains(rate: u32, ch: u16, gains: Vec<f32>) -> Self {
        let n = gains.len();
        Self {
            srcs: (0..n)
                .map(|_| AudioSrc {
                    pieces: std::collections::VecDeque::new(),
                })
                .collect(),
            cursor: 0,
            rate,
            ch,
            gains,
        }
    }

    fn block_frames(&self) -> i64 {
        ((self.rate as i64) + 25) / 50 // 20 ms, rounded
    }

    fn piece_frames(&self, p: &AudioPiece) -> i64 {
        (p.pcm.len() / self.ch as usize) as i64
    }

    /// Push one captured chunk; converts channels/rate to the sink
    /// format (nearest-sample resample; mono→dup, >2ch→first N) and
    /// applies the source gain. Leading samples already emitted by the
    /// mixer are trimmed — late packets lose audio but never shift time.
    fn push(&mut self, i: usize, c: capture_audio::AudioChunk) {
        let ch_in = c.channels as usize;
        let ch_out = self.ch as usize;
        if ch_in == 0 || c.pcm.len() < ch_in {
            return;
        }
        let n_in = c.pcm.len() / ch_in;
        let n_out = if c.rate == self.rate {
            n_in
        } else {
            n_in * self.rate as usize / c.rate as usize
        };
        if n_out == 0 {
            return;
        }
        let mut idx0 = (c.pts_100ns as i128 * self.rate as i128 / 10_000_000) as i64;
        if idx0 + n_out as i64 <= self.cursor {
            return; // entirely before the emitted timeline
        }
        let mut first = 0usize;
        if idx0 < self.cursor {
            first = (self.cursor - idx0) as usize;
            if first >= n_out {
                return;
            }
            idx0 += first as i64;
        }
        let gain = self.gains.get(i).copied().unwrap_or(1.0).clamp(0.0, 4.0);
        let mut pcm = Vec::with_capacity((n_out - first) * ch_out);
        for f in first..n_out {
            let si = if c.rate == self.rate {
                f
            } else {
                f * c.rate as usize / self.rate as usize
            };
            let base = si * ch_in;
            for ch in 0..ch_out {
                let v = if ch_in == 1 {
                    c.pcm[base]
                } else if ch < ch_in {
                    c.pcm[base + ch]
                } else {
                    c.pcm[base + ch_in - 1]
                };
                pcm.push((v * gain).clamp(-1.0, 1.0));
            }
        }
        if pcm.is_empty() {
            return;
        }
        let mut piece = AudioPiece { start: idx0, pcm };
        let src = &mut self.srcs[i];
        // WASAPI positions are monotonic per source. If device timestamps
        // overlap slightly (driver jitter), trim the new piece rather than
        // rewriting already queued audio.
        if let Some(back) = src.pieces.back() {
            let back_end = back.start + (back.pcm.len() / ch_out) as i64;
            if piece.start < back_end {
                let overlap = (back_end - piece.start) as usize;
                let frames = piece.pcm.len() / ch_out;
                if overlap >= frames {
                    return;
                }
                piece.start += overlap as i64;
                piece.pcm.drain(..overlap * ch_out);
            }
        }
        src.pieces.push_back(piece);
    }

    /// Emit one mixed block when its end is inside the readable horizon.
    /// `session_now` is the current/end session time in output-sample
    /// frames. Normal operation keeps a ~60 ms jitter horizon; `flush`
    /// emits through the exact recording end, including a final partial
    /// block so the audio stream covers the video wall-clock interval.
    fn emit_block(&mut self, flush: bool, session_now: i64) -> Option<(i64, Vec<f32>)> {
        let nblock = self.block_frames();
        let jitter = self.rate as i64 * 60 / 1000;
        let horizon = if flush {
            session_now
        } else {
            session_now - jitter
        };
        if self.cursor >= horizon {
            return None;
        }
        let len = if flush {
            // Silence-collapse: when the audio path starved mid-session
            // (throttled WriteSample(audio) already slows the drain
            // loop), the emit cursor can sit far behind rec_end —
            // flushing the gap in 20 ms blocks costs thousands of
            // throttled WriteSample calls on the way out (the "stop
            // never finishes" wedge). Silence is identical at any block
            // size, so emit up to 5 s per call.
            (self.rate as i64 * 5).min(horizon - self.cursor)
        } else {
            if self.cursor + nblock > horizon {
                return None;
            }
            nblock
        };
        if len <= 0 {
            return None;
        }
        let n_ch = self.ch as usize;
        let pts = self.cursor * 10_000_000 / self.rate as i64;
        let mut outs = Vec::with_capacity(len as usize * n_ch);
        for f in 0..len {
            let sidx = self.cursor + f;
            for ch in 0..n_ch {
                let mut acc = 0f32;
                for src in &self.srcs {
                    for piece in &src.pieces {
                        let end = piece.start + self.piece_frames(piece);
                        if sidx < piece.start {
                            break; // pieces are in timestamp order
                        }
                        if sidx < end {
                            acc += piece.pcm[((sidx - piece.start) as usize) * n_ch + ch];
                            break;
                        }
                    }
                }
                outs.push(acc.clamp(-1.0, 1.0));
            }
        }
        self.cursor += len;
        // Drop/trim consumed piece heads.
        for src in &mut self.srcs {
            while let Some(front) = src.pieces.front() {
                let end = front.start + (front.pcm.len() / n_ch) as i64;
                if end > self.cursor {
                    break;
                }
                src.pieces.pop_front();
            }
            if let Some(front) = src.pieces.front_mut() {
                if front.start < self.cursor {
                    let trim = (self.cursor - front.start) as usize;
                    let frames = front.pcm.len() / n_ch;
                    let trim = trim.min(frames);
                    front.pcm.drain(..trim * n_ch);
                    front.start += trim as i64;
                }
            }
        }
        Some((pts, outs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_chunk(
        pts_100ns: i64,
        frames: usize,
        value: f32,
        rate: u32,
        channels: u16,
    ) -> capture_audio::AudioChunk {
        capture_audio::AudioChunk {
            pts_100ns,
            pcm: vec![value; frames * channels as usize],
            channels,
            rate,
        }
    }

    #[test]
    fn mixer_gap_is_timeline_silence_without_allocation() {
        let mut m = AudioMixer::with_gains(48_000, 2, vec![1.0]);
        m.push(0, test_chunk(0, 480, 0.5, 48_000, 2));
        m.push(0, test_chunk(200_000, 480, 1.0, 48_000, 2)); // starts at frame 960
        let (pts, pcm) = m.emit_block(true, 960).expect("first block");
        assert_eq!(pts, 0);
        assert_eq!(pcm.len(), 960 * 2);
        for f in 0..480 {
            assert_eq!(pcm[f * 2], 0.5, "covered frame {f}");
        }
        for f in 480..960 {
            assert_eq!(pcm[f * 2], 0.0, "gap frame {f} must be silence");
        }
    }

    #[test]
    fn mixer_flush_emits_exact_partial_tail() {
        let mut m = AudioMixer::with_gains(48_000, 2, vec![1.0]);
        m.push(0, test_chunk(0, 960, 0.25, 48_000, 2));
        let (_, pcm) = m.emit_block(true, 500).expect("partial flush");
        assert_eq!(pcm.len(), 500 * 2);
        assert!(m.emit_block(true, 500).is_none(), "no media past end");
    }

    #[test]
    fn mixer_applies_gain_and_clamps_sum() {
        let mut m = AudioMixer::with_gains(48_000, 2, vec![2.0, 2.0]);
        for i in 0..2 {
            m.push(i, test_chunk(0, 960, 0.4, 48_000, 2));
        }
        let (_, pcm) = m.emit_block(true, 960).expect("block");
        assert!(pcm.iter().all(|&v| (v - 1.0).abs() < 1e-6));
    }

    #[test]
    fn mixer_overlapping_driver_timestamps_never_panic_or_regress() {
        let mut m = AudioMixer::with_gains(48_000, 2, vec![1.0]);
        m.push(0, test_chunk(0, 960, 0.5, 48_000, 2));
        m.push(0, test_chunk(50_000, 960, 1.0, 48_000, 2)); // 480-frame overlap
        let (_, pcm) = m.emit_block(true, 960).expect("block");
        assert_eq!(pcm.len(), 960 * 2);
        assert!(pcm.iter().all(|v| v.is_finite()));
        let (_, pcm2) = m.emit_block(true, 1920).expect("second block");
        assert_eq!(pcm2.len(), 960 * 2);
    }

    #[test]
    fn gate_limits() {
        assert_eq!(duration_gate_limit_ms(20), 100); // 2×50=100
        assert_eq!(duration_gate_limit_ms(15), 133); // 2×66.7
        assert_eq!(duration_gate_limit_ms(60), 100); // floor is 100ms
    }

    #[test]
    fn slot_counting() {
        assert_eq!(scheduled_slots(15_051, 20), 301);
        assert_eq!(scheduled_slots(15_023, 15), 225);
    }

    /// P0 regression: captures running slower than the slot interval
    /// must NOT compress the output timeline.
    /// Old code: pts = slot*50ms → 172 frames × 50ms = 8.6s media for 15s wall.
    /// Fixed code: pts = real grab time, durations lookahead → covers wall.
    #[test]
    fn slow_capture_does_not_compress_timeline() {
        // 15 s wall, 20 fps target; capture actually ~87 ms per grab
        // → ~172 frames instead of 300 (observed on the loaded test box).
        let fps = 20u32;
        let frame_dur = 10_000_000i64 / fps as i64; // 500_000 (50 ms)
        let grab_step = 870_000i64; // 87 ms
        let n = 172usize;
        let pts: Vec<i64> = (0..n as i64).map(|i| i * grab_step).collect();
        let wall_end = 15_000_000i64 * 10; // 15.0 s

        let durs = sample_durations_100ns(&pts, wall_end, frame_dur);
        assert_eq!(durs.len(), n);
        // Timeline spans from first pts to wall end.
        let total = pts[0] + durs.iter().sum::<i64>();
        assert_eq!(total, wall_end);
        // Media duration error vs wall: <= gate (100 ms @20fps).
        let media_ms = total / 10_000;
        assert!((media_ms - 15_000).unsigned_abs() <= duration_gate_limit_ms(fps));
        // Every interior duration = real grab interval, not the slot.
        assert_eq!(durs[0], grab_step);
        // Last frame pads to the recording stop (monotonic end).
        assert!(durs[n - 1] >= frame_dur);
    }

    #[test]
    fn gap_from_dropped_capture_widens_previous_frame() {
        // Frame at t=0, next at t=150ms (two slots missed between).
        let pts = vec![0i64, 1_500_000];
        let durs = sample_durations_100ns(&pts, 2_000_000, 500_000);
        assert_eq!(durs[0], 1_500_000); // 150 ms, not the 50 ms slot
        assert_eq!(durs[1], 500_000); // tail = end - pts, >= frame dur
    }

    #[test]
    fn pts_are_monotonic() {
        let pts = vec![0i64, 500_000, 1_000_000, 1_500_000];
        let durs = sample_durations_100ns(&pts, 2_000_000, 500_000);
        let mut t = 0i64;
        for (i, d) in durs.iter().enumerate() {
            assert_eq!(t, pts[i]);
            t += d;
            assert!(t > pts[i]);
        }
        assert_eq!(t, 2_000_000);
    }

    // ---- F4: pause = engine-level slot freeze ----------------------

    /// The media clock must freeze at the pause boundary and resume
    /// seamlessly — media time at resume == media time at pause begin,
    /// and it never runs backwards or jumps across the span.
    #[test]
    fn media_clock_freezes_and_resumes_seamlessly() {
        let t0 = 0i64;
        // Pause at qpc=1000.
        assert_eq!(media_ts_100ns(999, t0, 0, 0), 999);
        // During the pause every reading freezes at the boundary.
        assert_eq!(media_ts_100ns(1000, t0, 0, 1000), 1000);
        assert_eq!(media_ts_100ns(1499, t0, 0, 1000), 1000);
        // Resume at qpc=1500: span folded into paused_total first.
        let paused_total = 500i64;
        assert_eq!(media_ts_100ns(1500, t0, paused_total, 0), 1000); // seamless
        assert_eq!(media_ts_100ns(1600, t0, paused_total, 0), 1100);
        // Resume ordering: paused_total added BEFORE pause_begin clears
        // → intermediate state freezes BELOW the boundary, never past.
        assert_eq!(media_ts_100ns(1600, t0, paused_total, 1000), 500);
    }

    /// Two pauses accumulate; the second freeze holds at its own
    /// boundary and total removed time is the sum of both spans.
    #[test]
    fn multiple_pauses_accumulate() {
        let t0 = 0i64;
        // Pause1: qpc 100→300 (span 200). Pause2: qpc 500→900 (span 400).
        let total = 600i64;
        assert_eq!(media_ts_100ns(950, t0, total, 0), 350);
        // In-progress pause2 (begin=900 is wrong; use real values:
        // after pause1 resume at 300, media continues; pause2 begins at
        // qpc=500 → media 300; frozen while paused:
        assert_eq!(media_ts_100ns(600, t0, 200, 500), 300);
        assert_eq!(media_ts_100ns(899, t0, 200, 500), 300);
    }

    /// The output timeline must contain NO media for the paused span:
    /// the pre-pause frame simply holds one slot interval, the next
    /// frame continues right at the resume boundary, total media
    /// duration excludes the paused wall time, and ts stay monotonic.
    #[test]
    fn paused_span_is_excluded_from_output_timeline() {
        let fps = 20u32;
        let frame_dur = 10_000_000i64 / fps as i64; // 500_000 (50 ms)
                                                    // 6 s wall clock, paused on wall [2.0 s, 4.0 s) → 4 s media.
        let pause_begin_media = 2_000_000i64; // 2 s on media clock
        let pause_span = 2_000_000i64; // 2 s removed
        let wall_end = 6_000_000i64;
        let media_end = wall_end - pause_span; // 4 s

        // Slot production is suspended during the pause: pts only exist
        // for active slots. Post-resume frames are stamped on the
        // compressed clock (qpc - t0 - paused_total).
        let mut pts: Vec<i64> = Vec::new();
        let mut w = 0i64;
        while w < wall_end {
            if w < pause_begin_media {
                pts.push(w);
            } else if w >= pause_begin_media + pause_span {
                pts.push(w - pause_span); // shifted into compressed time
            }
            w += frame_dur;
        }
        let pre_last = *pts.iter().rfind(|&&p| p < pause_begin_media).unwrap();
        let post_first = *pts.iter().find(|&&p| p >= pause_begin_media).unwrap();
        assert_eq!(pre_last, 1_500_000);
        assert_eq!(post_first, 2_000_000);

        let durs = sample_durations_100ns(&pts, media_end, frame_dur);
        // Strictly monotonic, gap-free coverage [0, media_end].
        let mut t = pts[0];
        for (i, d) in durs.iter().enumerate() {
            assert_eq!(t, pts[i], "non-contiguous at sample {i}");
            t += d;
        }
        assert_eq!(t, media_end, "output must cover exactly the active time");
        // The boundary frame holds ~one slot — no phantom 2 s hold.
        let boundary = pts.iter().position(|&p| p == pre_last).unwrap();
        assert_eq!(durs[boundary], frame_dur);
        // Media duration == active time — gate vs. recording_wall_ms
        // (which is also active time) passes trivially.
        // (test constants are in 100ns units: 4_000_000 = 400 ms)
        assert_eq!(media_end / 10_000, 400);
        // WGC backlog guard arithmetic: a frame arriving mid-pause at
        // wall 3.0 s stamps below the resume point after re-anchor.
        let mid_pause_arrival_pts = 3_000_000i64 - pause_span;
        assert!(mid_pause_arrival_pts < post_first); // → dropped
    }
}

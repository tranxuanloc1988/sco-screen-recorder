//! sco-audio — microphone + system audio contract.
//!
//! Mic = AVCaptureSession/CoreAudio input (macOS 12+).
//! System audio = ScreenCaptureKit audio (macOS 13+ ONLY — the UI must
//! disable the toggle on 12.x; no fallback is claimed).

/// One interleaved PCM buffer, native device format.
pub struct AudioBuffer {
    /// Host-clock PTS in nanoseconds — same clock domain as video.
    pub pts_ns: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved f32 samples.
    pub samples: Vec<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioSourceKind {
    /// AVCaptureDevice audio input.
    Microphone,
    /// ScreenCaptureKit system mix — macOS 13+.
    SystemAudio,
    /// Second capture input for `.mic2.m4a` sidecar (not mixed).
    BackupMicrophone,
}

pub trait AudioCapture: Send {
    /// Enumerate audio input devices (`--list-audio`).
    fn inputs() -> Result<Vec<AudioDevice>, String>
    where
        Self: Sized;
    fn start(
        &mut self,
        kind: AudioSourceKind,
        device_id: Option<String>,
        gain: f32,
        on_buffer: Box<dyn FnMut(AudioBuffer) + Send>,
    ) -> Result<(), String>;
    fn stop(&mut self);
}

#[derive(Clone, Debug)]
pub struct AudioDevice {
    /// AVCaptureDevice.uniqueID ("" = system default).
    pub id: String,
    pub name: String,
}

/// True when ScreenCaptureKit system audio is available (macOS 13+).
pub fn system_audio_supported() -> bool {
    // Runtime check on the Swift side; core keeps the gate value so
    // UI and session agree on the same rule.
    false // TODO(P3): wire NSProcessInfo.operatingSystemVersion >= 13
}

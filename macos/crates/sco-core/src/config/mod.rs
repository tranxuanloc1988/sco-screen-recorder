//! Session configuration — V3 `SessionConfig`/`SessionExtras` ported
//! with platform-neutral types.

use std::path::PathBuf;

pub mod profiles;

/// Recording profile selection — resolved from `recording_profiles`
/// table ported for macOS backends.
#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Encoder bitrate in bits/s.
    pub bitrate: u32,
    /// Bounded capture→encode queue depth (frames).
    pub queue_depth: usize,
    /// Prefer hardware VideoToolbox session when available.
    pub hw_encoder: bool,
}

/// How the captured content is laid out relative to branding bands.
#[derive(Clone, Copy, Debug, Default)]
pub enum BrandingLayout {
    /// Split canvas into bands; letterbox content in the middle.
    #[default]
    ReserveSpace,
    /// Pin banners over the top/bottom edges of full content.
    Overlay,
}

#[derive(Clone, Copy, Debug, Default)]
pub enum HAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// One banner source: an image file + draw parameters (V3 `BannerSpec`).
#[derive(Clone, Debug)]
pub struct BannerSpec {
    /// PNG / JPEG / WebP path — decoded once in PREPARING.
    pub path: PathBuf,
    /// 0..=100 combined with image alpha.
    pub opacity_pct: u32,
    /// Fixed banner height in output px; None = scaled-to-width.
    pub height_px: Option<u32>,
    pub keep_aspect: bool,
    pub h_align: HAlign,
}

#[derive(Clone, Debug, Default)]
pub struct BrandingSpec {
    pub header: Option<BannerSpec>,
    pub footer: Option<BannerSpec>,
    pub layout: BrandingLayout,
}

/// Mouse effects drawn by the compositor (V3 `MouseFxConfig` shape).
#[derive(Clone, Debug)]
pub struct MouseFxConfig {
    pub halo: bool,
    pub click_ripple: bool,
    /// When true, native cursor capture is disabled and the cursor is
    /// drawn entirely by the compositor (no double-draw).
    pub compositor_cursor: bool,
}

/// Camera overlay appearance (V3 `CameraOverlayConfig` shape).
#[derive(Clone, Debug)]
pub struct CameraOverlayConfig {
    pub shape: OverlayShape,
    /// Normalized rect (0.0–1.0) in output space; None = preset.
    pub custom_rect: Option<(f32, f32, f32, f32)>,
    /// Overlay width as fraction of output width.
    pub size_frac: f32,
    pub margin_px: u32,
    pub corner_radius_px: u32,
    pub border_px: u32,
    pub mirror: bool,
}

impl Default for CameraOverlayConfig {
    fn default() -> Self {
        Self {
            shape: OverlayShape::Rectangle,
            custom_rect: None,
            size_frac: 0.25,
            margin_px: 16,
            corner_radius_px: 0,
            border_px: 0,
            mirror: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum OverlayShape {
    #[default]
    Rectangle,
    Circle,
    RoundedRect,
}

/// Controlled fault injection for the failure matrix (V3 `Fault`).
#[derive(Clone, Debug)]
pub enum Fault {
    None,
    /// Simulate disk-full after N encoded samples.
    DiskFull { after_samples: u64 },
    /// Capture source dies mid-session.
    CaptureDeath { after_samples: u64 },
    /// Encoder stalls.
    EncoderStall,
}

/// V3 `SessionConfig` — platform-neutral.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub profile: Profile,
    /// Final output path; writes `<name>.part.mp4` first.
    pub output: PathBuf,
    /// `SCDisplay.displayID`; None = main display.
    pub display: Option<u32>,
    /// `SCWindow.windowID` — mutually exclusive with display/region.
    pub window: Option<u32>,
    /// Crop rect (x,y,w,h) in source pixels — region recording.
    pub region: Option<(u32, u32, u32, u32)>,
    pub fault: Fault,
    pub metrics_csv: Option<PathBuf>,
    /// AVCaptureDevice uniqueID for mic; Some("") = system default.
    pub audio_mic: Option<String>,
    /// System audio via ScreenCaptureKit — **macOS 13+ only**.
    pub audio_system: bool,
    /// Render endpoint override — reserved; SCK captures the system mix.
    pub audio_system_device: Option<String>,
    pub audio_mic_volume: f32,
    pub audio_system_volume: f32,
    /// Backup mic → separate `<stem>.mic2.m4a` (not mixed).
    pub audio_mic2: Option<String>,
    pub audio_mic2_volume: f32,
    /// AVCaptureDevice uniqueID for camera; Some("") = default.
    pub camera: Option<String>,
    pub camera_overlay: CameraOverlayConfig,
    /// Seconds inside PREPARING before t0 is armed.
    pub countdown_secs: u32,
    /// Include cursor in captured frames.
    pub show_cursor: bool,
}

/// V3 `SessionExtras` — branding + mouse effects, kept separate so
/// existing `SessionConfig` literals compile unchanged.
#[derive(Clone, Debug, Default)]
pub struct SessionExtras {
    pub branding: Option<BrandingSpec>,
    pub mouse_fx: Option<MouseFxConfig>,
}

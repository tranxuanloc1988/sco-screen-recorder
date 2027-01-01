//! sco-capture — screen capture trait + macOS backend surface.
//!
//! Implementation lives in the Swift `CaptureBridge` (ScreenCaptureKit)
//! and enters Rust through `sco-ffi`. This crate defines the contract.

/// One captured video frame handed to the pipeline.
pub struct CapturedFrame {
    /// Host-clock PTS in nanoseconds — shared with audio/camera.
    pub pts_ns: u64,
    pub width: u32,
    pub height: u32,
    /// Pixel bytes owned by the platform buffer; lifetime managed by
    /// the FFI boundary (CVPixelBuffer retained on the Swift side).
    pub pixels: FramePixels,
}

pub enum FramePixels {
    /// CPU path — BGRA rows, tightly packed.
    Cpu { data: Vec<u8>, stride: usize },
    /// GPU path — Metal texture handle (opaque to Rust).
    MetalTexture(u64),
}

/// Display/window/region source selection, mirrors
/// `SessionConfig::{display,window,region}` after validation.
#[derive(Clone, Debug)]
pub enum CaptureSource {
    Display { display_id: u32 },
    Window { window_id: u32 },
    /// Crop inside a display capture.
    Region { display_id: u32, rect: (u32, u32, u32, u32) },
}

/// Contract the ScreenCaptureKit backend fulfils.
pub trait Capture: Send {
    /// Enumerate shareable displays (`--list-monitors`).
    fn displays() -> Result<Vec<DisplayInfo>, String>
    where
        Self: Sized;
    /// Enumerate shareable windows (`--list-windows`).
    fn windows() -> Result<Vec<WindowInfo>, String>
    where
        Self: Sized;
    /// Start streaming frames; frames arrive on `on_frame` with
    /// monotonically increasing host-clock PTS.
    fn start(
        &mut self,
        source: CaptureSource,
        show_cursor: bool,
        on_frame: Box<dyn FnMut(CapturedFrame) + Send>,
    ) -> Result<(), String>;
    fn stop(&mut self);
}

#[derive(Clone, Debug)]
pub struct DisplayInfo {
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    /// CGDisplay frame in global space.
    pub origin: (i32, i32),
    pub is_main: bool,
}

#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub window_id: u32,
    pub app_name: String,
    pub title: String,
    pub frame: (i32, i32, u32, u32),
}

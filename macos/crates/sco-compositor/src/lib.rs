//! sco-compositor — frame composition contract (Metal GPU / Core Image
//! CPU). Draws: source scale+crop, camera overlay, branding banners,
//! mouse effects, compositor cursor.

use sco_core::config::{BrandingSpec, CameraOverlayConfig, MouseFxConfig};

/// Composited output frame ready for the encoder.
pub struct CompositedFrame {
    pub pts_ns: u64,
    /// Metal texture handle at output dims.
    pub texture: u64,
}

pub trait Compositor: Send {
    /// Set output geometry (from the resolved profile).
    fn configure(&mut self, width: u32, height: u32);
    fn set_camera_overlay(&mut self, cfg: Option<CameraOverlayConfig>);
    fn set_branding(&mut self, spec: Option<&BrandingSpec>);
    fn set_mouse_fx(&mut self, fx: Option<&MouseFxConfig>);
    /// Push the latest source/camera frames; produce one output frame.
    fn composite(&mut self, pts_ns: u64) -> Option<CompositedFrame>;
}

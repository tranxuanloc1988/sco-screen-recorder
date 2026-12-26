//! sco-camera — webcam capture contract (AVFoundation).

/// One camera frame for the overlay path.
pub struct CameraFrame {
    pub pts_ns: u64,
    pub width: u32,
    pub height: u32,
    /// Metal texture handle (opaque) — GPU path preferred so the
    /// compositor never round-trips through CPU.
    pub texture: u64,
}

pub trait CameraCapture: Send {
    /// Enumerate video devices (`--list-cameras`).
    fn devices() -> Result<Vec<CameraDevice>, String>
    where
        Self: Sized;
    /// Fast presence check — V3 parity: a bad id is a hard PREPARING
    /// error, never a silent drop.
    fn exists(device_id: &str) -> bool
    where
        Self: Sized;
    fn start(
        &mut self,
        device_id: Option<String>,
        on_frame: Box<dyn FnMut(CameraFrame) + Send>,
    ) -> Result<(), String>;
    fn stop(&mut self);
}

#[derive(Clone, Debug)]
pub struct CameraDevice {
    /// AVCaptureDevice.uniqueID ("" = default).
    pub id: String,
    pub name: String,
}

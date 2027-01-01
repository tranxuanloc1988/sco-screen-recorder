//! Media Foundation H.264 encode path for the unified recording engine.
//! The `sw` flag is a REQUEST — the MFT actually servicing the stream is
//! always verified after samples flow (GetTransformForStream + CLSID
//! match). No silent fallback: `verify_sw()` fails if a hardware MFT
//! snuck into a software pipeline.

pub mod encoders;
pub mod remux;
pub mod sink;
pub mod validate;

pub use encoders::{encoder_table, friendly_name, EncEntry};
pub use remux::{remux_fmp4_to_mp4, scan_fmp4, Fmp4TrackScan, RemuxStats};
pub use sink::{AudioHandle, AudioSink, EncStats, Sink, SinkConfig, WriteDiag};
pub use validate::{validate_mp4, Mp4Validation};

/// Call once per process before any MF object is created.
/// Safe to call repeatedly (MFStartup is refcounted).
pub fn mf_startup() -> Result<(), String> {
    unsafe {
        windows::Win32::Media::MediaFoundation::MFStartup(
            windows::Win32::Media::MediaFoundation::MF_VERSION,
            windows::Win32::Media::MediaFoundation::MFSTARTUP_FULL,
        )
        .map_err(|e| format!("MFStartup: {e}"))
    }
}

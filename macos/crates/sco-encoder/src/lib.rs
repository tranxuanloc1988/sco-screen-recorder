//! sco-encoder — VideoToolbox + AVAssetWriter contract.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
pub enum Codec {
    H264,
    Hevc,
}

#[derive(Clone, Copy, Debug)]
pub enum Container {
    Mp4,
    Mov,
}

pub struct EncoderConfig {
    pub codec: Codec,
    pub container: Container,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// Hardware VideoToolbox preferred; SW session is the tier-1 path.
    pub hardware: bool,
    /// Writes `<stem>.part.<ext>` first; finalized on clean stop.
    pub output: PathBuf,
    /// Optional AAC sidecar for the backup mic (`<stem>.mic2.m4a`).
    pub mic2_output: Option<PathBuf>,
}

/// Contract implemented by `VideoEncoder.swift` + AVAssetWriter.
pub trait Encoder: Send {
    fn configure(&mut self, cfg: EncoderConfig) -> Result<(), String>;
    /// Encode one composited frame (Metal texture + host-clock PTS).
    fn encode_frame(&mut self, texture: u64, pts_ns: u64) -> Result<(), String>;
    /// Append one PCM buffer to the video's audio track.
    fn encode_audio(&mut self, samples: &[f32], rate: u32, ch: u16, pts_ns: u64)
        -> Result<(), String>;
    /// Append one PCM buffer to the `.mic2.m4a` sidecar.
    fn encode_mic2(&mut self, samples: &[f32], rate: u32, ch: u16, pts_ns: u64)
        -> Result<(), String>;
    /// Finish the container and rename `.part` → final path.
    fn finalize(&mut self) -> Result<PathBuf, String>;
}

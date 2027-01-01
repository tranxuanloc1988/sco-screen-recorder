//! Recording profiles — named configurations consumed by the unified
//! engine. Per-component backend selection is explicit in every profile
//! (no silent fallback): capture, compositor and encoder are chosen
//! independently and logged by recorder-core at session start.

/// Which capture backend a profile requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureBackend {
    /// Windows Graphics Capture (D5 — not in D4 CPU path).
    Wgc,
    /// GDI BitBlt monitor capture (D4 compatibility backend).
    Gdi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositorBackend {
    Cpu,
    /// D3D11 compositor (D5).
    Gpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderBackend {
    /// Media Foundation H.264, software transforms only.
    SwMft,
    /// Media Foundation H.264, hardware transforms allowed.
    HwMft,
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub name: &'static str,
    pub capture: CaptureBackend,
    pub compositor: CompositorBackend,
    pub encoder: EncoderBackend,
    /// Output (encoder) dims. Capture may be larger — compositor scales.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Encoder bitrate in bits/s.
    pub bitrate: u32,
    /// Bounded capture→encode queue depth (frames).
    pub queue_depth: usize,
}

/// Tier-1 / minimal-resource profile: GDI + CPU compositor + SW MFT.
/// 960×540 keeps H.264-friendly even dims on a 16:9 source.
pub const LOW_540P15: Profile = Profile {
    name: "ultra-low 540p15",
    capture: CaptureBackend::Gdi,
    compositor: CompositorBackend::Cpu,
    encoder: EncoderBackend::SwMft,
    width: 960,
    height: 540,
    fps: 15,
    bitrate: 1_200_000,
    queue_depth: 4,
};

/// Low-resource profile: 1280×720 @20, same CPU pipeline.
pub const LOW_720P20: Profile = Profile {
    name: "low 720p20",
    capture: CaptureBackend::Gdi,
    compositor: CompositorBackend::Cpu,
    encoder: EncoderBackend::SwMft,
    width: 1280,
    height: 720,
    fps: 20,
    bitrate: 2_500_000,
    queue_depth: 4,
};

/// Exploratory (not a D4 gate): 1080p30 through the CPU pipeline —
/// stresses the software encoder on this Tier-2 dev box only.
pub const EXP_1080P30_SW: Profile = Profile {
    name: "exploratory 1080p30-sw",
    capture: CaptureBackend::Gdi,
    compositor: CompositorBackend::Cpu,
    encoder: EncoderBackend::SwMft,
    width: 1920,
    height: 1080,
    fps: 30,
    bitrate: 6_000_000,
    queue_depth: 4,
};

// ---- D5 interop matrix (P1–P5) — each is a separate named profile;
// --backend override flags build any triple on demand (recorder-cli).
const fn d5(
    name: &'static str,
    comp: CompositorBackend,
    enc: EncoderBackend,
    w: u32,
    h: u32,
    fps: u32,
    br: u32,
) -> Profile {
    Profile {
        name,
        capture: CaptureBackend::Wgc,
        compositor: comp,
        encoder: enc,
        width: w,
        height: h,
        fps,
        bitrate: br,
        queue_depth: 4,
    }
}

/// P2: WGC + CPU compositor + SW MFT.
pub const WGC_CPU_SW_720P20: Profile = d5(
    "wgc-cpu-sw-720p20",
    CompositorBackend::Cpu,
    EncoderBackend::SwMft,
    1280,
    720,
    20,
    2_500_000,
);
/// P3: WGC + CPU compositor + HW MFT.
pub const WGC_CPU_HW_720P20: Profile = d5(
    "wgc-cpu-hw-720p20",
    CompositorBackend::Cpu,
    EncoderBackend::HwMft,
    1280,
    720,
    20,
    2_500_000,
);
/// P4: WGC + D3D11 compositor + SW MFT.
pub const WGC_GPU_SW_720P20: Profile = d5(
    "wgc-gpu-sw-720p20",
    CompositorBackend::Gpu,
    EncoderBackend::SwMft,
    1280,
    720,
    20,
    2_500_000,
);
/// P5: WGC + D3D11 compositor + HW MFT (target zero-copy).
pub const WGC_GPU_HW_720P20: Profile = d5(
    "wgc-gpu-hw-720p20",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    1280,
    720,
    20,
    2_500_000,
);
/// D5 benchmark rungs on the accelerated pipeline.
pub const WGC_GPU_HW_720P30: Profile = d5(
    "wgc-gpu-hw-720p30",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    1280,
    720,
    30,
    3_000_000,
);
pub const WGC_GPU_HW_1080P30: Profile = d5(
    "wgc-gpu-hw-1080p30",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    1920,
    1080,
    30,
    6_000_000,
);
pub const WGC_GPU_HW_540P15: Profile = d5(
    "wgc-gpu-hw-540p15",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    960,
    540,
    15,
    1_200_000,
);
/// Exploratory rungs (not D5 gates).
pub const EXP_WGC_1080P60: Profile = d5(
    "wgc-gpu-hw-1080p60",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    1920,
    1080,
    60,
    10_000_000,
);
pub const EXP_WGC_1440P30: Profile = d5(
    "wgc-gpu-hw-1440p30",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    2560,
    1440,
    30,
    12_000_000,
);
pub const EXP_WGC_4K30: Profile = d5(
    "wgc-gpu-hw-4k30",
    CompositorBackend::Gpu,
    EncoderBackend::HwMft,
    3840,
    2160,
    30,
    20_000_000,
);

pub fn all() -> &'static [Profile] {
    &[
        LOW_540P15,
        LOW_720P20,
        EXP_1080P30_SW,
        WGC_CPU_SW_720P20,
        WGC_CPU_HW_720P20,
        WGC_GPU_SW_720P20,
        WGC_GPU_HW_720P20,
        WGC_GPU_HW_720P30,
        WGC_GPU_HW_1080P30,
        WGC_GPU_HW_540P15,
        EXP_WGC_1080P60,
        EXP_WGC_1440P30,
        EXP_WGC_4K30,
    ]
}

pub fn by_name(n: &str) -> Option<Profile> {
    all().iter().copied().find(|p| {
        p.name
            .split_whitespace()
            .last()
            .map(|s| s.eq_ignore_ascii_case(n))
            .unwrap_or(false)
    })
}

/// Validate a user-supplied manual override. H.264 dimensions must be
/// even; bounds are product-policy guardrails, not hardware probing.
pub fn validate_manual_override(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<(), String> {
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return Err("resolution width/height must be non-zero even numbers".into());
    }
    if !(1..=60).contains(&fps) {
        return Err("fps must be in 1..=60".into());
    }
    if !(300_000..=50_000_000).contains(&bitrate) {
        return Err("bitrate must be in 300kbps..=50Mbps".into());
    }
    Ok(())
}

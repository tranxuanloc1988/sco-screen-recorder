//! Recording profiles — V3 `recording-profiles` table ported to macOS
//! backends. Same quality ladder; capture/compositor/encoder backends
//! are selected by the platform layer, not encoded here.

use super::Profile;

/// Tier-1 / minimal-resource: CPU composite + SW VideoToolbox.
/// 960×540 keeps H.264-friendly even dims on 16:9 sources.
pub const LOW_540P15: Profile = Profile {
    name: "ultra-low 540p15",
    width: 960,
    height: 540,
    fps: 15,
    bitrate: 1_200_000,
    queue_depth: 4,
    hw_encoder: false,
};

/// Low-resource: 720p20, CPU path.
pub const LOW_720P20: Profile = Profile {
    name: "low 720p20",
    width: 1280,
    height: 720,
    fps: 20,
    bitrate: 2_500_000,
    queue_depth: 4,
    hw_encoder: false,
};

/// Balanced: 1080p30, HW encoder preferred.
pub const STD_1080P30: Profile = Profile {
    name: "std 1080p30",
    width: 1920,
    height: 1080,
    fps: 30,
    bitrate: 6_000_000,
    queue_depth: 6,
    hw_encoder: true,
};

/// High: 1080p60, HW encoder.
pub const HIGH_1080P60: Profile = Profile {
    name: "high 1080p60",
    width: 1920,
    height: 1080,
    fps: 60,
    bitrate: 12_000_000,
    queue_depth: 8,
    hw_encoder: true,
};

static ALL: &[Profile] = &[LOW_540P15, LOW_720P20, STD_1080P30, HIGH_1080P60];

pub fn all() -> &'static [Profile] {
    ALL
}

pub fn by_name(n: &str) -> Option<Profile> {
    ALL.iter().find(|p| p.name == n).copied()
}

/// Resolve `auto` — tier pick by reported hardware class (0=weak,
/// 1=HW-encode capable, 2=strong). Platform layer supplies the tier;
/// core owns the mapping.
pub fn auto(tier: u8) -> Profile {
    match tier {
        0 => LOW_540P15,
        1 => STD_1080P30,
        _ => HIGH_1080P60,
    }
}

/// V3 `validate_manual_override` — even dims, sane ranges.
pub fn validate_manual_override(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<(), String> {
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return Err("width/height must be non-zero even values".into());
    }
    if !(1..=60).contains(&fps) {
        return Err("fps must be 1..=60".into());
    }
    if !(100_000..=80_000_000).contains(&bitrate) {
        return Err("bitrate out of range".into());
    }
    Ok(())
}

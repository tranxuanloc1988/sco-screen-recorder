//! F5: persisted GUI settings + recording history.
//!
//! One JSON file next to the hardware-probe caps cache:
//! `%LOCALAPPDATA%\sco-screen-recorder-v3\gui-settings.json`.
//! Corrupt/missing files fall back to defaults — never panic on load.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// History keeps the newest N entries (F5 requirement: last ~50).
pub const HISTORY_MAX: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryEntry {
    /// Absolute path of the produced .mp4 (post-publish path).
    pub path: String,
    pub unix_secs: u64,
    /// RECORDING-phase media duration (rep.output_media_duration_ms).
    pub duration_ms: u64,
    pub profile: String,
    pub ok: bool,
    /// Short status token shown in the list (final state / error).
    pub status: String,
}

/// One branding banner draft (header or footer). GUI values — the
/// app resolves `path` and converts to `recorder_core::BannerSpec`
/// at Start (the engine decodes the file in PREPARING).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandBanner {
    pub on: bool,
    /// Absolute path, or a bundled file name resolved against the
    /// asset dirs at Start (settings path → %LOCALAPPDATA% assets →
    /// exe-dir assets → crate assets).
    pub path: String,
    /// Manual banner height in output px; "" = auto
    /// (scaled-to-width aspect height — BannerSpec::height_px None).
    pub height: String,
    /// 0..=100
    pub opacity: u32,
    pub keep_aspect: bool,
    /// "left" | "center" | "right"
    pub h_align: String,
}

impl Default for BrandBanner {
    fn default() -> Self {
        Self {
            on: false,
            path: String::new(),
            height: String::new(),
            opacity: 100,
            keep_aspect: true,
            h_align: "center".into(),
        }
    }
}

/// A branding profile (banner pair + layout). "sco-hos" is the
/// bundled preset and cannot be renamed or deleted; users add
/// custom profiles on top of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandProfile {
    pub id: String,
    pub name: String,
    /// Bundled preset — rename/delete disabled in the UI.
    pub builtin: bool,
    pub header: BrandBanner,
    pub footer: BrandBanner,
    /// "overlay" | "reserve" (default reserve — banners never cover
    /// content).
    pub layout: String,
}

impl Default for BrandProfile {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            builtin: false,
            header: BrandBanner::default(),
            footer: BrandBanner::default(),
            layout: "reserve".into(),
        }
    }
}

/// The bundled "SCO HOS" preset (assets live next to the exe /
/// in crates/sco-gui/assets during dev).
pub fn sco_hos_profile() -> BrandProfile {
    BrandProfile {
        id: "sco-hos".into(),
        name: "SCO HOS".into(),
        builtin: true,
        header: BrandBanner {
            on: true,
            path: "sco-hos-header.png".into(),
            ..Default::default()
        },
        footer: BrandBanner {
            on: true,
            path: "sco-hos-footer.png".into(),
            ..Default::default()
        },
        layout: "reserve".into(),
    }
}

/// Mouse-effects draft (Mouse tab). Maps to
/// `recorder_core::MouseFxConfig` at Start; `show_cursor` stays a
/// top-level GuiSettings field (it also drives the legacy
/// native-cursor path when all effects are off).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MouseFxSettings {
    /// 50..=250 (%)
    pub cursor_scale: u32,
    pub cursor_tint_on: bool,
    /// R,G,B
    pub cursor_tint: [u8; 3],
    pub hl_on: bool,
    /// Highlight halo color R,G,B (default yellow).
    pub hl_rgb: [u8; 3],
    /// Halo radius, output px, 10..=100.
    pub hl_radius: u32,
    /// 0..=100
    pub hl_opacity: u32,
    pub click_left_on: bool,
    /// R,G,B (default #FF0000).
    pub click_left_rgb: [u8; 3],
    pub click_right_on: bool,
    /// R,G,B (default #0078FF).
    pub click_right_rgb: [u8; 3],
    /// Ripple size vs the 30px reference radius, 50..=200.
    pub click_size: u32,
    /// Ripple lifetime ms, 100..=1000 (default 350).
    pub click_duration: u32,
}

impl Default for MouseFxSettings {
    fn default() -> Self {
        Self {
            cursor_scale: 100,
            cursor_tint_on: false,
            cursor_tint: [0, 120, 255],
            hl_on: true,
            hl_rgb: [255, 220, 0],
            hl_radius: 32,
            hl_opacity: 25,
            click_left_on: true,
            click_left_rgb: [255, 0, 0],
            click_right_on: true,
            click_right_rgb: [0, 120, 255],
            click_size: 100,
            click_duration: 350,
        }
    }
}

/// Bandicam-style "Auto Complete Recording" (Output tab). When
/// `enabled`, a live RECORDING session is stopped once the armed
/// limit is reached and `after` decides what happens next:
/// "new" = roll over into a fresh recording (separate mp4, ~1-2 s
/// gap — GUI-level stop/start, NOT engine-seamless), "stop" = just
/// stop, "exit" = stop then quit after finalize.
/// `mode`: "time" (media-clock seconds — pauses excluded) or
/// "size" (`.part.mp4` byte size; the mic2 .m4a is not counted).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoComplete {
    pub enabled: bool,
    /// "time" | "size"
    pub mode: String,
    /// Seconds limit for mode "time" (default 3600).
    pub limit_secs: u64,
    /// MB limit for mode "size" (default 2048).
    pub limit_mb: u64,
    /// "new" | "stop" | "exit"
    pub after: String,
}

impl Default for AutoComplete {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "time".into(),
            limit_secs: 3600,
            limit_mb: 2048,
            after: "new".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiSettings {
    /// "monitor" | "window" | "region"
    pub mode: String,
    /// Monitor device name (`\\.\DISPLAY1`) — matched on load, index
    /// is NOT persisted (enumeration order can change).
    pub monitor_device: String,
    /// Window titles are the only persistable window identity (HWNDs
    /// die with the window); best-effort match on load.
    pub window_title: String,
    /// x,y,w,h text fields for region mode.
    pub region: Vec<String>,
    /// Profile suffix name ("720p20" style, matching profile_names).
    pub profile: String,
    /// Manual override text fields.
    pub width: String,
    pub height: String,
    pub fps: String,
    pub bitrate: String,
    pub out_dir: String,
    /// Optional output filename prefix — Windows-illegal chars are
    /// stripped and the value trimmed/capped before use; "" = plain
    /// `rec-<ts>` naming, "SCOVN" → `SCOVN-rec-<ts>.mp4`.
    pub out_prefix: String,
    pub mic_enabled: bool,
    /// WASAPI endpoint id (stable across sessions); falls back to a
    /// name match when the id changed (driver update / re-enumeration).
    pub mic_device: String,
    pub mic_volume: f32,
    pub sys_enabled: bool,
    pub sys_device: String,
    pub sys_volume: f32,
    /// Backup/secondary mic — recorded to a SEPARATE `<stem>.mic2.m4a`
    /// next to the mp4 (not mixed into the video audio track).
    pub mic2_enabled: bool,
    /// WASAPI endpoint id (same matching rules as mic_device).
    pub mic2_device: String,
    pub mic2_volume: f32,
    pub cam_enabled: bool,
    pub cam_device: String,
    /// LEGACY (pre-overlay-settings): 0=bottom-right 1=top-right
    /// 2=bottom-left 3=top-left 4=custom. Still written for downgrade
    /// compat; `cam_position` (name string) wins when present.
    pub cam_pos: usize,
    /// CameraPosition::name(): "tl".."br" or "custom". Empty on files
    /// written before the overlay upgrade → fall back to `cam_pos`.
    pub cam_position: String,
    /// CameraShape::name(): "" or "rect" = rectangle.
    pub cam_shape: String,
    /// x,y,w,h text fields for the custom camera overlay position
    /// (output pixels — same units as the CLI --cam-x/y/w/h).
    pub cam_rect: Vec<String>,
    /// Overlay width as % of output width (5..=90).
    pub cam_size_pct: u32,
    /// Keep camera aspect (fit); false = stretch to the box.
    pub cam_aspect_lock: bool,
    /// Edge margin for preset anchors, output px.
    pub cam_margin: u32,
    /// Corner radius, output px (Rounded* shapes).
    pub cam_radius: u32,
    pub cam_border: bool,
    /// Border color R,G,B.
    pub cam_border_color: [u8; 3],
    /// Border ring thickness, output px.
    pub cam_border_w: u32,
    /// Horizontal flip.
    pub cam_mirror: bool,
    /// Floating live preview window toggle.
    pub cam_preview: bool,
    /// Last dragged position of the floating REC toolbar (egui
    /// points — same units as the viewport outer_rect). None = the
    /// bottom-left default anchor is used on next show.
    pub toolbar_pos: Option<(f32, f32)>,
    pub countdown: String,
    pub show_cursor: bool,
    /// "en" | "vi"
    pub language: String,
    /// "light" | "dark" | "system" — GUI/UX Phase 1 theme preference.
    pub theme: String,
    /// X button hides to tray instead of quitting.
    pub minimize_to_tray: bool,
    /// Auto-hide the settings window to the tray once a session
    /// actually reaches RECORDING (PREPARING still shows progress —
    /// gate errors stay visible). Toolbar + tray keep working via the
    /// hidden-root WM_PAINT pump.
    pub hide_to_tray_on_record: bool,
    /// Branding profile selection: "" = off (the "None" entry),
    /// "sco-hos" = the bundled preset, else a custom profile id.
    pub brand_sel: String,
    /// Branding profiles — always contains the bundled "sco-hos"
    /// preset plus any custom entries.
    pub brand_profiles: Vec<BrandProfile>,
    /// Mouse tab (cursor scale/tint, highlight halo, click rings).
    pub mouse_fx: MouseFxSettings,
    /// Output tab auto-complete (Bandicam-style stop/rollover).
    pub auto_complete: AutoComplete,
    /// Newest-first recording history (≤ HISTORY_MAX).
    pub history: Vec<HistoryEntry>,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            mode: "monitor".into(),
            monitor_device: String::new(),
            window_title: String::new(),
            region: vec!["100".into(), "100".into(), "640".into(), "480".into()],
            profile: String::new(),
            width: String::new(),
            height: String::new(),
            fps: String::new(),
            bitrate: String::new(),
            out_dir: String::new(),
            out_prefix: String::new(),
            mic_enabled: false,
            mic_device: String::new(),
            mic_volume: 1.0,
            sys_enabled: false,
            sys_device: String::new(),
            sys_volume: 1.0,
            mic2_enabled: false,
            mic2_device: String::new(),
            mic2_volume: 1.0,
            cam_enabled: false,
            cam_device: String::new(),
            cam_pos: 0,
            cam_position: String::new(),
            cam_shape: String::new(),
            cam_rect: Vec::new(),
            cam_size_pct: 25,
            cam_aspect_lock: true,
            cam_margin: 16,
            cam_radius: 12,
            cam_border: false,
            cam_border_color: [255, 255, 255],
            cam_border_w: 3,
            cam_mirror: false,
            cam_preview: false,
            toolbar_pos: None,
            countdown: "0".into(),
            show_cursor: true,
            language: "en".into(),
            theme: "system".into(),
            minimize_to_tray: true,
            hide_to_tray_on_record: true,
            brand_sel: String::new(),
            brand_profiles: vec![sco_hos_profile()],
            mouse_fx: MouseFxSettings::default(),
            auto_complete: AutoComplete::default(),
            history: Vec::new(),
        }
    }
}

/// Same directory convention as `hwprobe::caps_cache_path()`
/// (%LOCALAPPDATA%\sco-screen-recorder-v3\).
pub fn settings_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| {
            PathBuf::from(d)
                .join("sco-screen-recorder-v3")
                .join("gui-settings.json")
        })
        .unwrap_or_else(|| PathBuf::from("gui-settings.json"))
}

impl GuiSettings {
    /// None = no usable file (missing or corrupt) → fresh defaults.
    pub fn load(path: &Path) -> Option<GuiSettings> {
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Best-effort atomic-ish write (tmp + rename); errors are logged
    /// to stderr — a settings write failure must never kill the app.
    pub fn save(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        match serde_json::to_vec_pretty(self) {
            Ok(buf) => {
                if std::fs::write(&tmp, buf).is_ok() {
                    let _ = std::fs::rename(&tmp, path);
                }
            }
            Err(e) => sco_log::slog!("settings save failed: {e}"),
        }
    }
}

/// Newest-first insert, capped at HISTORY_MAX.
pub fn push_history(history: &mut Vec<HistoryEntry>, entry: HistoryEntry) {
    history.insert(0, entry);
    history.truncate(HISTORY_MAX);
}

/// UTC timestamp "YYYY-MM-DD HH:MM" for the history list — civil
/// calendar conversion (Howard Hinnant), no chrono dependency.
pub fn format_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        y,
        m,
        d,
        secs / 3600,
        (secs % 3600) / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join("sco_gui_settings_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("rt.json");
        let mut s = GuiSettings {
            mode: "region".into(),
            profile: "720p20".into(),
            out_dir: "C:\\vids".into(),
            mic_enabled: true,
            mic_volume: 1.5,
            cam_preview: true,
            toolbar_pos: Some((42.0, 700.0)),
            language: "vi".into(),
            minimize_to_tray: false,
            ..Default::default()
        };
        push_history(
            &mut s.history,
            HistoryEntry {
                path: "C:\\vids\\a.mp4".into(),
                unix_secs: 1_700_000_000,
                duration_ms: 1234,
                profile: "720p20".into(),
                ok: true,
                status: "COMPLETED".into(),
            },
        );
        s.save(&path);
        let loaded = GuiSettings::load(&path).expect("must load");
        assert_eq!(loaded, s);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn corrupt_or_missing_returns_none() {
        let dir = std::env::temp_dir().join("sco_gui_settings_test");
        let _ = std::fs::create_dir_all(&dir);
        let bad = dir.join("bad.json");
        std::fs::write(&bad, b"{not json").unwrap();
        assert!(GuiSettings::load(&bad).is_none());
        assert!(GuiSettings::load(&dir.join("nope.json")).is_none());
        let _ = std::fs::remove_file(&bad);
    }

    #[test]
    fn missing_fields_use_defaults() {
        // Old/partial file: {"language":"vi"} → vi lang, other defaults.
        let dir = std::env::temp_dir().join("sco_gui_settings_test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("partial.json");
        std::fs::write(&p, b"{\"language\":\"vi\"}").unwrap();
        let s = GuiSettings::load(&p).unwrap();
        assert_eq!(s.language, "vi");
        assert!(s.minimize_to_tray); // struct Default, not false
        assert!(s.show_cursor);
        assert_eq!(s.mic_volume, 1.0);
        assert_eq!(s.region.len(), 4);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn history_is_capped_and_newest_first() {
        let mut h = Vec::new();
        for i in 0..(HISTORY_MAX + 10) {
            push_history(
                &mut h,
                HistoryEntry {
                    unix_secs: i as u64,
                    ..Default::default()
                },
            );
        }
        assert_eq!(h.len(), HISTORY_MAX);
        assert_eq!(h[0].unix_secs, (HISTORY_MAX + 9) as u64); // newest first
        assert_eq!(h.last().unwrap().unix_secs, 10); // oldest evicted
    }

    #[test]
    fn auto_complete_defaults() {
        let ac = AutoComplete::default();
        assert!(!ac.enabled);
        assert_eq!(ac.mode, "time");
        assert_eq!(ac.limit_secs, 3600);
        assert_eq!(ac.limit_mb, 2048);
        assert_eq!(ac.after, "new");
        // An old settings file without the block deserializes to
        // disabled defaults (never an armed rollover on upgrade).
        let s: GuiSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.auto_complete, AutoComplete::default());
    }

    #[test]
    fn utc_format() {
        // 2023-11-14T22:13:20Z
        assert_eq!(format_utc(1_700_000_000), "2023-11-14 22:13");
        // epoch
        assert_eq!(format_utc(0), "1970-01-01 00:00");
    }
}

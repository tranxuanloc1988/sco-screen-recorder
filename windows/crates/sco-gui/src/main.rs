//! SCO Screen Recorder V3 — production GUI (F5).
//! egui + Glow per ADR-0003. One framework only.
#![windows_subsystem = "windows"] // no CMD popup

mod i18n;
mod sco_theme;
mod settings;
mod tray;

use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use capture_audio::{enumerate_devices as enumerate_audio_devices, AudioDevice, Flow as AudioFlow};
use capture_camera::{enumerate_cameras, CamFrame, CameraCapture, CameraDevice, HRes};
use capture_screen::{enumerate_monitors, enumerate_windows, Monitor, WindowInfo};
use eframe::egui;
use i18n::{t, Lang};
use recorder_core::{
    BannerSpec, BrandingLayout, BrandingSpec, CameraOverlayConfig, CameraPosition, CameraShape,
    ClickFxConfig, HAlign, HighlightCfg, MouseFxConfig, Session, SessionConfig, SessionExtras,
    SessionReport, State,
};
use recording_profiles as profiles;
use settings::{
    format_utc, push_history, sco_hos_profile, AutoComplete, BrandBanner, BrandProfile,
    GuiSettings, HistoryEntry, MouseFxSettings,
};
use tray::{MenuLabels, TrayHandle, TrayState, TrayVisual, UiEvent};

/// History-row "Repair" (fMP4 → regular MP4 remux) worker result —
/// sent on `App::repair_tx`/`repair_rx`, applied by `poll_repair`.
struct RepairDone {
    src: String,
    out: PathBuf,
    result: Result<media_encoder::RemuxStats, String>,
}

/// GUI/UX Phase 1: left-sidebar settings sections (draw order = nav order).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Video,
    Audio,
    Webcam,
    Mouse,
    Branding,
    Output,
    Hotkeys,
    Advanced,
}

const SECTIONS: [Section; 9] = [
    Section::General,
    Section::Video,
    Section::Audio,
    Section::Webcam,
    Section::Mouse,
    Section::Branding,
    Section::Output,
    Section::Hotkeys,
    Section::Advanced,
];

impl Section {
    fn i18n_key(self) -> &'static str {
        match self {
            Section::General => "sec_general",
            Section::Video => "sec_video",
            Section::Audio => "sec_audio",
            Section::Webcam => "sec_webcam",
            Section::Mouse => "sec_mouse",
            Section::Branding => "sec_branding",
            Section::Output => "sec_output",
            Section::Hotkeys => "sec_hotkeys",
            Section::Advanced => "sec_advanced",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Monitor,
    Window,
    Region,
}

impl Mode {
    fn from_name(s: &str) -> Mode {
        match s {
            "window" => Mode::Window,
            "region" => Mode::Region,
            _ => Mode::Monitor,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Mode::Monitor => "monitor",
            Mode::Window => "window",
            Mode::Region => "region",
        }
    }
}

/// i18n keys for the 3x3 position grid (row-major) + Custom.
const CAM_POS_LABELS: [&str; 10] = [
    "pos_tl",
    "pos_tc",
    "pos_tr",
    "pos_ml",
    "pos_c",
    "pos_mr",
    "pos_bl",
    "pos_bc",
    "pos_br",
    "pos_custom",
];
/// cam_pos_sel index of the free-position (x,y,w,h) entry.
const CAM_POS_CUSTOM: usize = 9;
/// i18n keys for CameraShape::ALL order.
const CAM_SHAPE_LABELS: [&str; 5] = [
    "shape_rect",
    "shape_roundrect",
    "shape_circle",
    "shape_square",
    "shape_roundsquare",
];
/// Title of the floating preview viewport — also the needle the
/// WDA_EXCLUDEFROMCAPTURE scan looks for.
const CAM_PREVIEW_TITLE: &str = "SCO Camera Preview";
/// Title of the floating REC toolbar viewport — the needle the
/// native fixup scan (topmost verify + capture exclusion) looks for.
const TOOLBAR_TITLE: &str = "SCO REC";
/// Root window title — also the needle `start_hidden_root_pump` uses
/// to resolve the root HWND via FindWindowW.
const ROOT_TITLE: &str = "SCO Screen Recorder V3";

/// Default output folder: %USERPROFILE%\Videos\SCO ("recordings" as a
/// last-resort relative fallback). Shared by App::new and
/// Restore Defaults.
fn default_out_dir() -> String {
    std::env::var_os("USERPROFILE")
        .map(|u| PathBuf::from(u).join("Videos").join("SCO"))
        .unwrap_or_else(|| PathBuf::from("recordings"))
        .to_string_lossy()
        .into_owned()
}

/// Output filename prefix sanitizer — strips Windows-illegal filename
/// chars (`<>:"/\|?*` + control chars), trims whitespace/stray dots at
/// the edges, caps at 32 chars. Empty result = no prefix and the file
/// keeps the plain `rec_<ts>` naming.
fn sanitize_out_prefix(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|c| {
            !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()
        })
        .take(32)
        .collect();
    filtered
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_string()
}

/// Default free rect (legacy bottom-right, ~25% width) — used to seed
/// empty custom x/y/w/h fields.
fn default_cam_rect(out_w: u32, out_h: u32) -> (u32, u32, u32, u32) {
    CameraOverlayConfig::default().resolve(out_w, out_h, 4, 3)
}

/// egui textures want RGBA; `CamFrame` data is BGRA — swap channels.
/// The camera's RGB32 alpha (X) byte is driver-defined (often 0) —
/// force 255 or the texture renders fully transparent.
fn bgra_to_color_image(f: &CamFrame) -> egui::ColorImage {
    let mut px = f.data.clone();
    for c in px.as_chunks_mut::<4>().0 {
        c.swap(0, 2);
        c[3] = 255;
    }
    egui::ColorImage::from_rgba_unmultiplied([f.w as usize, f.h as usize], &px)
}

/// Aspect-fit `src` inside `box_`, centered — mirrors
/// `compositor::draw_overlay` so the preview PiP is true-to-size.
fn aspect_fit_rect(box_: egui::Rect, src: egui::Vec2) -> egui::Rect {
    let scale = (box_.width() / src.x.max(1.0)).min(box_.height() / src.y.max(1.0));
    egui::Rect::from_center_size(
        box_.center(),
        egui::vec2((src.x * scale).max(1.0), (src.y * scale).max(1.0)),
    )
}

/// Painted corner radius (painter pts) for the overlay shape — the
/// ONE formula shared by `paint_cam_overlay`, the window-region clip
/// and the hover-chip placement so all three agree on the curve.
/// `scale` = painter pts per output px.
fn overlay_corner_pt(r: egui::Rect, cfg: &CameraOverlayConfig, scale: f32) -> f32 {
    match cfg.shape {
        CameraShape::Circle => r.width().min(r.height()) / 2.0,
        CameraShape::RoundedRectangle | CameraShape::RoundedSquare => {
            (cfg.corner_radius as f32 * scale).clamp(0.0, r.width().min(r.height()) / 2.0)
        }
        _ => 0.0,
    }
}

/// Paint the camera overlay EXACTLY as `compositor::draw_overlay_ex`
/// composites it — same pure math (center-crop UV for 1:1 shapes,
/// aspect-lock/stretch handled by the box aspect, corner radius and
/// border scaled to preview pts, mirror via flipped UV). `r` is the
/// resolved overlay box in painter coords; `scale` = painter pts per
/// output px (radius/border conversion). `guide` draws a thin outline
/// when no border is configured.
fn paint_cam_overlay(
    painter: &egui::Painter,
    r: egui::Rect,
    tex: Option<&egui::TextureHandle>,
    cfg: &CameraOverlayConfig,
    src_dims: (u32, u32),
    scale: f32,
    guide: bool,
) {
    let (mut u0, mut v0, mut u1, mut v1) = (0.0f32, 0.0f32, 1.0f32, 1.0f32);
    if cfg.shape.is_square() && src_dims.0 > 0 && src_dims.1 > 0 {
        let (cx, cy, side) = recorder_core::center_crop_square(src_dims.0, src_dims.1);
        u0 = cx as f32 / src_dims.0 as f32;
        v0 = cy as f32 / src_dims.1 as f32;
        u1 = (cx + side) as f32 / src_dims.0 as f32;
        v1 = (cy + side) as f32 / src_dims.1 as f32;
    }
    if cfg.mirror {
        std::mem::swap(&mut u0, &mut u1);
    }
    let uv = egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1));
    let corner = overlay_corner_pt(r, cfg, scale);
    let stroke = if cfg.border {
        egui::Stroke::new(
            (cfg.border_width as f32 * scale).max(1.0),
            egui::Color32::from_rgb(cfg.border_rgb[0], cfg.border_rgb[1], cfg.border_rgb[2]),
        )
    } else if guide {
        egui::Stroke::new(1.0f32, egui::Color32::WHITE)
    } else {
        egui::Stroke::NONE
    };
    let shape = match tex {
        Some(t) => {
            // epaint cannot stroke a textured rect in one shape (the
            // stroke would sample the texture); split fill + border.
            painter.add(
                egui::epaint::RectShape::new(
                    r,
                    corner,
                    egui::Color32::WHITE,
                    egui::Stroke::NONE,
                    egui::StrokeKind::Inside,
                )
                .with_texture(t.id(), uv),
            );
            if stroke != egui::Stroke::NONE {
                egui::epaint::RectShape::new(
                    r,
                    corner,
                    egui::Color32::TRANSPARENT,
                    stroke,
                    egui::StrokeKind::Inside,
                )
            } else {
                return;
            }
        }
        None => egui::epaint::RectShape::new(
            r,
            corner,
            egui::Color32::from_gray(60),
            stroke,
            egui::StrokeKind::Inside,
        ),
    };
    painter.add(shape);
}

/// Checkerboard backdrop for the mouse-fx live preview — visualizes
/// transparent scene pixels.
fn paint_checkerboard(p: &egui::Painter, rect: egui::Rect) {
    const CELL: f32 = 8.0;
    p.rect_filled(rect, 0.0, egui::Color32::from_gray(45));
    let mut y = rect.top();
    let mut row = 0u32;
    while y < rect.bottom() {
        let mut x = rect.left();
        let mut col = row;
        while x < rect.right() {
            if col.is_multiple_of(2) {
                p.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(x, y),
                        egui::vec2(CELL, CELL).min(rect.max - egui::pos2(x, y)),
                    ),
                    0.0,
                    egui::Color32::from_gray(70),
                );
            }
            x += CELL;
            col += 1;
        }
        y += CELL;
        row += 1;
    }
}

/// App-managed asset dir for imported banner images:
/// `%LOCALAPPDATA%\sco-screen-recorder-v3\assets\`. Packaged builds
/// also stage a read-only `assets\` next to the exe with the bundled
/// SCO HOS images; dev builds resolve them from the crate's assets.
fn app_assets_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| {
            PathBuf::from(d)
                .join("sco-screen-recorder-v3")
                .join("assets")
        })
        .unwrap_or_else(|| PathBuf::from("assets"))
}

/// Directories a relative banner name resolves against, in order:
/// imported files (%LOCALAPPDATA% assets) → exe-dir `assets`
/// (packaged bundle) → crate assets (dev builds).
fn banner_asset_dirs() -> Vec<PathBuf> {
    let mut v = vec![app_assets_dir()];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            v.push(d.join("assets"));
        }
    }
    v.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"));
    v
}

/// Resolve a banner path from the settings draft. Absolute paths are
/// used as-is; bare names are searched in `banner_asset_dirs`. The
/// engine decodes the file itself in PREPARING — here we only check
/// the file EXISTS so the Start can fail fast with a named path.
fn resolve_banner_path(s: &str) -> Result<PathBuf, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty path".into());
    }
    let p = PathBuf::from(s);
    if p.is_absolute() {
        return if p.exists() {
            Ok(p)
        } else {
            Err(format!("file not found: {s}"))
        };
    }
    for d in banner_asset_dirs() {
        let c = d.join(s);
        if c.exists() {
            return Ok(c);
        }
    }
    Err(format!("file not found in asset dirs: {s}"))
}

/// OS open-file dialog (COMDLG32 GetOpenFileNameW — no extra
/// dependency). PNG/JPEG/WebP filter; None = user cancelled.
fn pick_banner_file() -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };
    let mut file = [0u16; 1024];
    let filter: Vec<u16> = "Banner image\0*.png;*.jpg;*.jpeg;*.webp\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: find_own_window(ROOT_TITLE).unwrap_or_default(),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    unsafe {
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let end = file.iter().position(|&c| c == 0).unwrap_or(file.len());
            Some(String::from_utf16_lossy(&file[..end]))
        } else {
            None
        }
    }
}

/// OS folder picker (IFileOpenDialog + FOS_PICKFOLDERS — same
/// no-extra-dependency approach as pick_banner_file). `current`
/// pre-selects the folder when it exists; None = user cancelled or
/// the dialog itself failed (both mean "no change").
fn pick_folder(current: &str) -> Option<String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    unsafe {
        // The common item dialog needs an apartment-threaded COM —
        // S_FALSE when another component already inited is fine.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dlg.GetOptions().ok()?;
        // FORCEFILESYSTEM keeps virtual shell folders (Libraries etc.)
        // out — only real paths can be returned.
        dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        if !current.is_empty() {
            let path = HSTRING::from(current);
            if let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(path.as_ptr()), None)
            {
                let _ = dlg.SetFolder(&item);
            }
        }
        // Cancel surfaces as Err(ERROR_CANCELLED).
        dlg.Show(find_own_window(ROOT_TITLE)).ok()?;
        let item = dlg.GetResult().ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
        s.filter(|p| !p.is_empty())
    }
}

/// Write-probe `dir` by create+delete of a temp dotfile — the only
/// reliable ACL check on Windows (metadata/attribute reads lie).
fn dir_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".sco-write-{}", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Copy a picked banner into the app-managed assets dir (deduped
/// name) and return the absolute destination path to store in the
/// profile — imported files survive reinstalls since they live under
/// %LOCALAPPDATA%, not next to the exe.
fn import_banner(src: &str) -> Result<String, String> {
    let dir = app_assets_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = Path::new(src)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "bad file name".to_string())?;
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, format!(".{e}")),
        None => (name, String::new()),
    };
    let mut dest = dir.join(name);
    let mut i = 0u32;
    while dest.exists() {
        i += 1;
        dest = dir.join(format!("{stem}_{i}{ext}"));
    }
    std::fs::copy(src, &dest).map_err(|e| format!("copy failed: {e}"))?;
    Ok(dest.to_string_lossy().into_owned())
}

/// Banner rect math for the layout preview — mirrors
/// `compositor::banner_rect` (height override vs scaled-to-width,
/// keep-aspect, half-canvas clamp, h-align). `img_wh` = decoded image
/// dims; returns (x, w, h) in output px — callers pin to top/bottom.
fn brand_draw_rect(img_wh: (u32, u32), b: &BrandBanner, out_w: u32, out_h: u32) -> (u32, u32, u32) {
    let (iw, ih) = (img_wh.0.max(1), img_wh.1.max(1));
    let ho = b.height.trim().parse::<u32>().ok().filter(|h| *h > 0);
    let (mut w, mut h) = match ho {
        Some(oh) => {
            let oh = oh.max(1);
            if b.keep_aspect {
                ((iw as u64 * oh as u64 / ih as u64).max(1) as u32, oh)
            } else {
                (out_w.max(1), oh)
            }
        }
        None => {
            let w = out_w.max(1);
            let h = if b.keep_aspect {
                (ih as u64 * w as u64 / iw as u64).max(1) as u32
            } else {
                ih
            };
            (w, h)
        }
    };
    if h > out_h / 2 {
        h = (out_h / 2).max(1);
        if b.keep_aspect && ho.is_none() {
            // width-pinned: nothing to re-fit
        } else if b.keep_aspect {
            w = (iw as u64 * h as u64 / ih as u64).min(out_w as u64) as u32;
        } else {
            w = w.min(out_w.max(1));
        }
    }
    let w = w.min(out_w.max(1));
    let x = match b.h_align.as_str() {
        "left" => 0,
        "right" => out_w.saturating_sub(w),
        _ => out_w.saturating_sub(w) / 2,
    };
    (x, w, h)
}

/// egui RGB picker bound to a [u8;3] — shared by the mouse/branding
/// color controls.
fn rgb_edit(ui: &mut egui::Ui, rgb: &mut [u8; 3]) {
    let mut c = [
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
    ];
    if ui.color_edit_button_rgb(&mut c).changed() {
        *rgb = [
            (c[0] * 255.0) as u8,
            (c[1] * 255.0) as u8,
            (c[2] * 255.0) as u8,
        ];
    }
}

/// Unique id for a user-created branding profile (millis timestamp —
/// collision-proof enough for a local list).
fn new_profile_id() -> String {
    format!(
        "u{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}

/// Rolling MF→texture lag stats for the live camera preview:
/// `captured_at` (set on the camera thread when the reader delivers)
/// vs the GUI texture-upload Instant — a real glass-ish latency
/// measurement logged every ~5s while the preview is live.
#[derive(Default)]
struct PreviewLag {
    sum_ms: u64,
    max_ms: u64,
    n: u64,
    seq0: u64,
    t0: Option<Instant>,
}

impl PreviewLag {
    /// Record one freshly-uploaded frame; flushes a log line every
    /// ~5s of samples so preview regressions are diagnosable from the
    /// production log file.
    fn note(&mut self, age: Duration, seq: u64) {
        if self.t0.is_none() {
            self.t0 = Some(Instant::now());
            self.seq0 = seq;
            self.sum_ms = 0;
            self.max_ms = 0;
            self.n = 0;
        }
        let ms = age.as_millis() as u64;
        self.sum_ms += ms;
        self.max_ms = self.max_ms.max(ms);
        self.n += 1;
        if self
            .t0
            .is_some_and(|t0| t0.elapsed() >= Duration::from_secs(5))
        {
            let fps = seq.saturating_sub(self.seq0) as f64
                / self.t0.unwrap().elapsed().as_secs_f64().max(0.001);
            sco_log::slog!(
                "[cam-preview] frames={} ({fps:.1}fps) lag_ms avg={} max={}",
                self.n,
                self.sum_ms / self.n.max(1),
                self.max_ms
            );
            *self = PreviewLag::default();
        }
    }
}

/// One animated click ripple in the mouse-effects preview canvas.
struct MouseRing {
    /// Canvas-relative position 0..=1.
    x: f32,
    y: f32,
    start: Instant,
    left: bool,
}

/// Locate THIS process's top-level window by exact title. Hidden
/// windows count — a WDA flag applied while the root sits in the
/// tray still sticks for when it reappears.
fn find_own_window(title: &str) -> Option<windows::Win32::Foundation::HWND> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
    };
    struct Ctx {
        pid: u32,
        title: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.pid {
            let mut buf = [0u16; 256];
            let n = GetWindowTextW(hwnd, &mut buf) as usize;
            if n > 0 && String::from_utf16_lossy(&buf[..n]) == ctx.title {
                ctx.found = Some(hwnd);
                return BOOL(0); // stop enumerating
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        pid: std::process::id(),
        title: title.to_string(),
        found: None,
    };
    let _ = unsafe { EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize)) };
    ctx.found
}

/// WDA_EXCLUDEFROMCAPTURE on one HWND — monitor/window/region
/// captures (WGC, Win10 2004+) can never see the window. Returns
/// false when the OS call fails (older Windows / exotic path); the
/// caller retries a few times then gives up and documents the gap.
///
/// `SCO_NO_WDA=1` (diagnostic) skips exclusion entirely — makes the
/// preview/toolbar windows VISIBLE in screenshots for pixel checks.
fn exclude_hwnd_from_capture(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
    };
    if std::env::var_os("SCO_NO_WDA").is_some() {
        return false;
    }
    unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() }
}

/// Clip the floating preview HWND to the painted overlay SHAPE —
/// not framebuffer alpha. Verified on this machine: a "transparent"
/// egui+glow window composites its unpainted pixels as OPAQUE BLACK
/// (WGL surface alpha is ignored by the compositor — blur-behind,
/// WS_EX_LAYERED and an alpha-capable pixel format all still showed
/// black), so the only reliable see-through is a window REGION:
/// the outside pixels simply do not exist — for the DWM, for
/// captures AND for hit-testing (corner clicks pass through).
///
/// `img_px` is the painted image rect in WINDOW-physical px (the
/// window is borderless → client origin == window origin);
/// `corner_px` is the painted corner radius from
/// `overlay_corner_pt`, converted to px. A zero corner resets the
/// region to the full rectangle. Returns true when applied.
fn clip_preview_to_shape(
    hwnd: windows::Win32::Foundation::HWND,
    img_px: (i32, i32, i32, i32),
    shape: CameraShape,
    corner_px: i32,
) -> bool {
    use windows::Win32::Graphics::Gdi::{
        CreateEllipticRgn, CreateRoundRectRgn, SetWindowRgn, HRGN,
    };
    let (l, t, r, b) = img_px;
    unsafe {
        let rgn: Option<HRGN> = if corner_px <= 0 {
            None // resets to the full window rect
        } else {
            Some(match shape {
                CameraShape::Circle => CreateEllipticRgn(l, t, r, b),
                _ => {
                    // CreateRoundRectRgn takes the corner-ellipse
                    // DIAMETER, and its right/bottom are exclusive.
                    let d = corner_px * 2;
                    CreateRoundRectRgn(l, t, r + 1, b + 1, d, d)
                }
            })
        };
        if rgn.as_ref().is_some_and(|h| h.is_invalid()) {
            return false;
        }
        // The system owns the region after a successful call.
        SetWindowRgn(hwnd, rgn, true) != 0
    }
}

/// Re-insert the HWND at the TOP of the topmost z-band without
/// activating it. The WS_EX_TOPMOST style bit survives forever, but
/// band ORDER does not: a toolwindow that is never activated sinks
/// below other topmost windows (the taskbar, the camera preview,
/// any third-party always-on-top window) and can be painted over
/// entirely. A periodic HWND_TOPMOST re-issue pulls it back.
/// SWP_NOACTIVATE + NOMOVE + NOSIZE make the raise invisible — no
/// focus steal, no geometry change; SWP_ASYNCWINDOWPOS posts the
/// z-order request instead of synchronously entering the owning
/// thread's queue, so it is also safe from the watchdog thread;
/// SWP_SHOWWINDOW resurrects the bar if it ever ended up hidden.
fn raise_topmost(hwnd: windows::Win32::Foundation::HWND) {
    raise_topmost_inner(hwnd, true)
}

/// `show` adds SWP_SHOWWINDOW (revives an accidentally hidden bar).
/// The mouse-fx overlay keeps its HWND cached while disabled —
/// force-showing it would flash a stale halo over nothing, so its
/// raises pass `show=false` and are gated on IsWindowVisible anyway.
fn raise_topmost_inner(hwnd: windows::Win32::Foundation::HWND, show: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_SHOWWINDOW,
    };
    let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    if show {
        flags |= SWP_SHOWWINDOW;
    }
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    }
}

/// Toolbar z-order watchdog — INDEPENDENT of the egui repaint loop.
///
/// `apply_native_fixups` only runs inside `App::update`, and egui is
/// event-driven: an idle toolbar with no repaint requests NEVER runs
/// fixups, so a competing topmost window (another always-on-top app,
/// our own camera preview viewport, the taskbar) covered the bar
/// permanently — measured live: the 2s `raise_topmost` cadence issued
/// zero re-raises while the app sat idle (owner report: "toolbar
/// buried under other windows"). The same stall hits recording
/// whenever the update pump starves (hidden-root pump losing its HWND
/// after a winit window recreation, event-loop stall).
///
/// This thread resolves the toolbar HWND by exact title + pid —
/// re-resolving whenever the handle dies (winit recreation → new
/// HWND, which also needs WDA_EXCLUDEFROMCAPTURE re-applied or the
/// bar lands in the next recording) — and re-issues HWND_TOPMOST
/// every ~250ms. SetWindowPos on a window owned by another thread is
/// permitted for z-order (activation is the restricted operation and
/// SWP_NOACTIVATE avoids it); SWP_ASYNCWINDOWPOS additionally makes
/// the request a posted message, so a busy UI thread can't deadlock
/// the watchdog. Runs idle too — the idle bar is the quick-start
/// launcher and must stay visible.
fn start_toolbar_topmost_watchdog() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    };
    /// Resolve a top-level window by exact title, restricted to this
    /// process. FindWindowW walks the window list internally — no
    /// messages sent, so a hung foreign window can't stall us.
    unsafe fn resolve_own(title: &[u16]) -> Option<HWND> {
        let found = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())).ok()?;
        if found.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(found, Some(&mut pid));
        (pid == std::process::id()).then_some(found)
    }
    let _ = std::thread::Builder::new()
        .name("toolbar-topmost-watchdog".into())
        .spawn(move || {
            let title: Vec<u16> = TOOLBAR_TITLE
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let fx_title: Vec<u16> = crate::tray::FX_OVERLAY_TITLE
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut hwnd: isize = 0;
            let mut fx_hwnd: isize = 0;
            loop {
                std::thread::sleep(Duration::from_millis(250));
                unsafe {
                    let mut h = HWND(hwnd as *mut std::ffi::c_void);
                    if hwnd == 0 || !IsWindow(Some(h)).as_bool() {
                        // (Re)resolve — the HWND dies on viewport
                        // recreation.
                        match resolve_own(&title) {
                            Some(found) => {
                                hwnd = found.0 as isize;
                                h = found;
                                // Fresh HWND (recreated viewport) lost
                                // the capture-exclusion affinity —
                                // re-apply so the bar stays out of
                                // recordings even while App::update
                                // is stalled.
                                let _ = exclude_hwnd_from_capture(h);
                            }
                            None => {
                                hwnd = 0;
                            }
                        }
                    }
                    if hwnd != 0 {
                        raise_topmost(h);
                    }
                    // Same band-order sink for the mouse-fx overlay
                    // (halo/ripple layered window): its hwnd persists
                    // hidden while fx is off, so only a VISIBLE
                    // overlay is re-raised and never force-shown.
                    let mut fh = HWND(fx_hwnd as *mut std::ffi::c_void);
                    if fx_hwnd == 0 || !IsWindow(Some(fh)).as_bool() {
                        match resolve_own(&fx_title) {
                            Some(found) => {
                                fx_hwnd = found.0 as isize;
                                fh = found;
                            }
                            None => {
                                fx_hwnd = 0;
                                continue;
                            }
                        }
                    }
                    if IsWindowVisible(fh).as_bool() {
                        raise_topmost_inner(fh, false);
                    }
                }
            }
        });
}

/// Verify WS_EX_TOPMOST on the HWND; apply HWND_TOPMOST when the bit
/// is missing. `ViewportBuilder::with_always_on_top` should already
/// have set it — this is the OS-level backstop the owner asked for.
/// SWP_NOACTIVATE: never steals focus, no foreground loops.
fn ensure_topmost(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowPos, GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, WS_EX_TOPMOST,
    };
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOPMOST.0 == 0 {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        // Re-read — report whether the bit actually stuck.
        GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
    }
}

/// REC toolbar default position: bottom-left of the monitor, parked
/// INSIDE the taskbar band — the owner wants the capsule resting on
/// top of the taskbar ("nằm trên taskbar"). Safe now that the
/// topmost latches/watchdog keep the bar painting over the opaque
/// taskbar (pre-0127524 the untopmost bar sank under it — the very
/// bug the work-area parking fixed). `Monitor` rects are physical
/// px (the process is DPI-aware); egui viewport positions are
/// points → divide by `ppp`.
fn toolbar_pos(m: &Monitor, ppp: f32) -> egui::Pos2 {
    const MARGIN_LEFT_PX: f32 = 16.0;
    const MARGIN_BOTTOM_PX: f32 = 4.0; // small inset — capsule bottom
                                       // corner radius stays on-screen
    const TOOLBAR_H_PT: f32 = 34.0; // 24pt chips + 2×5pt frame margin
    let left = if m.work_right > m.work_left {
        m.work_left
    } else {
        m.left
    };
    // Raw monitor bottom — deliberately NOT the work-area bottom, so
    // the default seat overlaps the taskbar instead of hovering 12px
    // above it.
    let bottom = m.bottom;
    egui::pos2(
        (left as f32 + MARGIN_LEFT_PX) / ppp,
        (bottom as f32 - MARGIN_BOTTOM_PX) / ppp - TOOLBAR_H_PT,
    )
}

/// Disjoint borrows the toolbar needs — bundled so the viewport
/// callback stays simple (idle toggles edit live config fields;
/// structural actions are flagged for the caller to apply: Start
/// needs `&mut App`, showing the main window targets ROOT).
struct ToolbarCtx<'a> {
    lang: Lang,
    session: &'a Option<Arc<Session>>,
    mic_on: &'a mut bool,
    sys_on: &'a mut bool,
    cam_on: &'a mut bool,
    want_start: &'a mut bool,
    want_main: &'a mut bool,
    /// "Out" chip — flag for the caller (needs `&mut App` for out_dir);
    /// `out_dir` feeds the hover text.
    want_open_out: &'a mut bool,
    /// Stop pressed on the bar — the caller updates the status line
    /// instantly (the saving face itself flips via Session::stop's
    /// synchronous state change on the very next repaint).
    want_stop: &'a mut bool,
    /// Quit chosen on the bar (right-click menu / power chip) — the
    /// caller runs the SAME path as tray "Exit" (`request_quit`), so
    /// a live session stops + finalizes before the process closes.
    want_quit: &'a mut bool,
    /// Right-click menu face is showing (App-owned — persists across
    /// update() calls while the bar sits detached in its viewport).
    menu_open: &'a mut bool,
    out_dir: &'a str,
}

/// Painted toolbar glyphs — no font dependency. egui's bundled fonts
/// lack mic/speaker/camera/folder emoji, and even the settings "⚙" is
/// font-fallback-dependent; simple stroked shapes always render.
#[derive(Clone, Copy)]
enum TbIcon {
    Mic,
    Speaker,
    Camera,
    Folder,
    Gear,
    Power,
}

/// Chip visual state — mirrors the text-chip recipes in sco_theme:
/// `Ghost` = plain ghost button (settings/out), `Toggle` = on/off
/// source chip (mic/audio/cam), `Indicator` = locked mid-session pill
/// (hover-only — no runtime device toggle in the engine).
#[derive(Clone, Copy)]
enum ChipState {
    Ghost,
    Toggle(bool),
    Indicator(bool),
}

/// Sampled arc (egui has no arc primitive) — angles in degrees,
/// y-axis pointing down (screen coords).
fn arc_pts(c: egui::Pos2, r: f32, a0: f32, a1: f32) -> Vec<egui::Pos2> {
    const N: usize = 12;
    (0..=N)
        .map(|i| {
            let a = (a0 + (a1 - a0) * i as f32 / N as f32).to_radians();
            c + egui::vec2(r * a.cos(), r * a.sin())
        })
        .collect()
}

/// Paint an icon inside `r` (the chip rect shrunk to the glyph box),
/// stroke color `c`. All shapes are strokes/lines/polygons sized off
/// the box so they scale with the 24pt chip.
fn paint_tb_icon(p: &egui::Painter, r: egui::Rect, icon: TbIcon, c: egui::Color32) {
    let st = egui::Stroke::new(1.5f32, c);
    let ctr = r.center();
    let (cx, cy) = (ctr.x, ctr.y);
    match icon {
        TbIcon::Mic => {
            // Capsule body.
            p.rect_stroke(
                egui::Rect::from_center_size(ctr + egui::vec2(0.0, -2.0), egui::vec2(6.0, 9.0)),
                3.0,
                st,
                egui::StrokeKind::Inside,
            );
            // Cradle arc (U) + stem + base.
            p.add(egui::Shape::line(
                arc_pts(ctr + egui::vec2(0.0, -0.5), 6.0, 15.0, 165.0),
                st,
            ));
            p.line_segment([egui::pos2(cx, cy + 5.0), egui::pos2(cx, cy + 7.0)], st);
            p.line_segment(
                [
                    egui::pos2(cx - 3.0, cy + 7.0),
                    egui::pos2(cx + 3.0, cy + 7.0),
                ],
                st,
            );
        }
        TbIcon::Speaker => {
            // Body: small box + cone — convex polygon, filled.
            let pts = vec![
                egui::pos2(cx - 6.5, cy - 2.5),
                egui::pos2(cx - 2.5, cy - 2.5),
                egui::pos2(cx + 1.5, cy - 5.5),
                egui::pos2(cx + 1.5, cy + 5.5),
                egui::pos2(cx - 2.5, cy + 2.5),
                egui::pos2(cx - 6.5, cy + 2.5),
            ];
            p.add(egui::Shape::convex_polygon(pts, c, egui::Stroke::NONE));
            // Two sound arcs to the right.
            p.add(egui::Shape::line(
                arc_pts(egui::pos2(cx + 1.5, cy), 4.0, -50.0, 50.0),
                st,
            ));
            p.add(egui::Shape::line(
                arc_pts(egui::pos2(cx + 1.5, cy), 7.0, -42.0, 42.0),
                st,
            ));
        }
        TbIcon::Camera => {
            // Body + top bump + lens.
            p.rect_stroke(
                egui::Rect::from_min_size(egui::pos2(cx - 7.0, cy - 3.0), egui::vec2(14.0, 8.5)),
                2.0,
                st,
                egui::StrokeKind::Inside,
            );
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(cx - 4.5, cy - 5.5), egui::vec2(5.0, 2.5)),
                0.8,
                c,
            );
            p.circle_stroke(egui::pos2(cx, cy + 1.0), 2.6, st);
        }
        TbIcon::Folder => {
            // Outline with a tab notch — concave, so stroke-only.
            let pts = vec![
                egui::pos2(cx - 7.0, cy - 4.5),
                egui::pos2(cx - 2.5, cy - 4.5),
                egui::pos2(cx - 1.0, cy - 2.5),
                egui::pos2(cx + 7.0, cy - 2.5),
                egui::pos2(cx + 7.0, cy + 5.0),
                egui::pos2(cx - 7.0, cy + 5.0),
            ];
            p.add(egui::Shape::closed_line(pts, st));
        }
        TbIcon::Gear => {
            p.circle_stroke(ctr, 4.2, st);
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                p.line_segment(
                    [
                        ctr + egui::vec2(5.4 * a.cos(), 5.4 * a.sin()),
                        ctr + egui::vec2(7.4 * a.cos(), 7.4 * a.sin()),
                    ],
                    st,
                );
            }
            p.circle_filled(ctr, 1.3, c);
        }
        TbIcon::Power => {
            // Broken circle (gap at the top) + stem through the gap.
            p.add(egui::Shape::line(arc_pts(ctr, 5.2, -60.0, 240.0), st));
            p.line_segment([egui::pos2(cx, cy - 7.0), egui::pos2(cx, cy - 1.5)], st);
        }
    }
}

/// 24pt icon chip — same footprint/visuals as the text chips it
/// replaces (ghost / toggle / locked-indicator), with a painted glyph
/// instead of a label. Tooltips stay i18n via `on_hover_text`.
fn tb_icon_chip(ui: &mut egui::Ui, icon: TbIcon, state: ChipState) -> egui::Response {
    let interactive = !matches!(state, ChipState::Indicator(_));
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(30.0, sco_theme::TOOLBAR_BTN_H),
        if interactive {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let on = match state {
        ChipState::Ghost => true,
        ChipState::Toggle(on) | ChipState::Indicator(on) => on,
    };
    let base_fill = match state {
        ChipState::Ghost | ChipState::Toggle(false) => egui::Color32::TRANSPARENT,
        ChipState::Toggle(true) | ChipState::Indicator(true) => sco_theme::DARK_PRIMARY_TINT,
        ChipState::Indicator(false) => sco_theme::DARK_DISABLED_BG,
    };
    let base_border = match state {
        ChipState::Toggle(true) => sco_theme::PRIMARY_HOVER,
        _ => sco_theme::DARK_BORDER,
    };
    let (fill, border) = if !interactive {
        (base_fill, base_border)
    } else if resp.is_pointer_button_down_on() {
        (sco_theme::DARK_TINT_PRESSED, sco_theme::PRIMARY)
    } else if resp.hovered() {
        (sco_theme::DARK_PRIMARY_TINT, sco_theme::PRIMARY_HOVER)
    } else {
        (base_fill, base_border)
    };
    let p = ui.painter();
    p.rect_filled(rect, egui::CornerRadius::same(sco_theme::RADIUS), fill);
    p.rect_stroke(
        rect,
        egui::CornerRadius::same(sco_theme::RADIUS),
        egui::Stroke::new(1.0f32, border),
        egui::StrokeKind::Inside,
    );
    let fg = if on {
        sco_theme::DARK_TEXT
    } else {
        sco_theme::DARK_TEXT_SECONDARY
    };
    paint_tb_icon(p, rect.shrink(4.0), icon, fg);
    resp
}

/// Contents of the floating toolbar — one capsule, one face per
/// session state (owner mockup). Returns the laid-out CONTENT width
/// in points — the caller sizes the window to it (auto-fit: no fixed
/// widths per face, no trailing empty bar after the last chip).
///
/// Right-click anywhere on the bar (chips included — the raw pointer
/// flag is watched, not widget attribution) flips the bar into a menu
/// face offering the same "Open app" / "Exit" pair as the tray, so a
/// tray-hidden bar is never an orphan window. (An egui Popup/Area is
/// clipped to `ctx.content_rect()` — the 34pt strip itself — so a
/// floating context menu can't render outside this viewport; the menu
/// lives INSIDE the bar instead.)
///
/// - idle:      [grip][●REC][Mic][Audio][Cam][Out][⚙][⏻]
/// - recording: [grip][red dot][MM:SS][Pause][Mic][Cam][⚙][Out][Stop]
/// - paused:    [grip][amber dot][MM:SS][Resume][Mic][Cam][⚙][Out][Stop]
/// - preparing/countdown: [grip][status | countdown][Cancel] — no timer
/// - stopping/finalizing: [grip]["saving…"] — controls disabled
fn toolbar_contents(ui: &mut egui::Ui, tb: &mut ToolbarCtx) -> f32 {
    // Reborrow the bundled fields so the body reads flat.
    let lang = tb.lang;
    let session = tb.session;
    let mic_on = &mut *tb.mic_on;
    let sys_on = &mut *tb.sys_on;
    let cam_on = &mut *tb.cam_on;
    let want_start = &mut *tb.want_start;
    let want_main = &mut *tb.want_main;
    let want_open_out = &mut *tb.want_open_out;
    let want_stop = &mut *tb.want_stop;
    let want_quit = &mut *tb.want_quit;
    let menu_open = &mut *tb.menu_open;
    let out_dir = tb.out_dir;
    // Compact bar spacing (capsule chips are 24pt tall, tight pads).
    ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
    ui.spacing_mut().button_padding = egui::vec2(6.0, 2.0);
    // Everything on the bar is a drag target EXCEPT the buttons —
    // a `Sense::drag` response must never swallow a click area.
    let start_drag = |ui: &egui::Ui, r: &egui::Response| {
        if r.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
    };
    // Right-click ANYWHERE on the bar toggles the menu face. Chips
    // win widget click attribution (`secondary_clicked()` on the bar
    // response only fires on non-widget gaps), so the raw pointer
    // flag is checked instead — every secondary click inside this
    // viewport lands on the bar. The rect guard keeps the embedded
    // fallback (in-window Window) from triggering on right-clicks
    // elsewhere in the main window.
    if ui.input(|i| {
        i.pointer.secondary_clicked()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| ui.max_rect().contains(p))
    }) {
        *menu_open = !*menu_open;
    }
    if *menu_open && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        *menu_open = false;
    }
    // Extra width a truncated label would want (the preparing status
    // text): sizing to the TRUNCATED label would spiral the bar down
    // to nothing — the window grows toward the galley width instead
    // (capped so a long readiness string can't make a huge bar).
    let mut extra_w = 0.0f32;
    let mut content_w = 0.0f32;
    ui.horizontal_centered(|ui| {
        // Painted grip (no font glyph dependency — "⠿"-style
        // braille glyphs can be missing on font fallback paths).
        let (grect, gresp) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), egui::Sense::drag());
        for i in 0..3 {
            ui.painter().vline(
                grect.left() + 2.0 + i as f32 * 3.5,
                grect.y_range(),
                egui::Stroke::new(1.5f32, sco_theme::DARK_TEXT_SECONDARY),
            );
        }
        start_drag(ui, &gresp);
        gresp.on_hover_text(t(lang, "tb_drag"));
        // Painted status dot helper — no glyph dependency.
        let status_dot = |ui: &mut egui::Ui, color: egui::Color32| {
            let (drect, dresp) =
                ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::drag());
            ui.painter().circle_filled(drect.center(), 4.0, color);
            start_drag(ui, &dresp);
        };
        // Compact icon chips — painted glyphs (no font dependency),
        // full names stay as i18n tooltips.
        let settings_chip = |ui: &mut egui::Ui, want_main: &mut bool| {
            if tb_icon_chip(ui, TbIcon::Gear, ChipState::Ghost)
                .on_hover_text(t(lang, "tb_set_tip"))
                .clicked()
            {
                *want_main = true;
            }
        };
        // "Out" chip — opens the output folder (same shell_open path
        // as the history panel / tray menu). Works on every live face
        // too — checking a finished mp4 must not need the window.
        let out_chip = |ui: &mut egui::Ui, want: &mut bool, dir: &str| {
            if tb_icon_chip(ui, TbIcon::Folder, ChipState::Ghost)
                .on_hover_text(format!("{}: {}", t(lang, "tb_out_tip"), dir))
                .clicked()
            {
                *want = true;
            }
        };
        if *menu_open {
            // -------- menu face (right-click): the same open/quit
            // pair the tray offers — the only exit path while the
            // main window hides to tray. Opens over ANY face incl. a
            // live session (Exit runs the request_quit drain).
            if sco_theme::toolbar_button(ui, t(lang, "tray_open")).clicked() {
                *want_main = true;
                *menu_open = false;
            }
            if sco_theme::toolbar_danger_button(ui, t(lang, "tray_exit")).clicked() {
                *want_quit = true;
                *menu_open = false;
            }
            if sco_theme::toolbar_button(ui, t(lang, "btn_cancel")).clicked() {
                *menu_open = false;
            }
        } else {
            match session.as_ref().map(|s| (s, s.state())) {
                // -------- preparing/countdown face: readiness status
                // (or countdown) + Cancel — NO timer; early stop is
                // supported by the readiness gate.
                Some((s, State::Preparing)) => {
                    status_dot(ui, sco_theme::WARNING);
                    let txt = match s.countdown_remaining() {
                        Some(rem) => t(lang, "status_countdown").replace("{}", &rem.to_string()),
                        None => s.preparing_status(),
                    };
                    // Un-truncated galley width (cap 360) → the bar grows
                    // toward it instead of spiraling down on truncated text.
                    let galley_w = ui
                        .painter()
                        .layout_no_wrap(
                            txt.clone(),
                            egui::FontId::proportional(sco_theme::FONT_BODY),
                            sco_theme::DARK_TEXT,
                        )
                        .size()
                        .x
                        .min(360.0);
                    let r = ui.add(
                        egui::Label::new(egui::RichText::new(txt).color(sco_theme::DARK_TEXT))
                            .sense(egui::Sense::drag())
                            .truncate(),
                    );
                    extra_w += galley_w - r.rect.width();
                    start_drag(ui, &r);
                    if sco_theme::toolbar_button(ui, t(lang, "btn_cancel")).clicked() {
                        s.stop();
                    }
                }
                // -------- live faces: recording (red) / paused (amber)
                Some((s, State::Recording)) | Some((s, State::Paused)) => {
                    let paused = s.state() == State::Paused;
                    status_dot(
                        ui,
                        if paused {
                            sco_theme::WARNING
                        } else {
                            sco_theme::DANGER
                        },
                    );
                    // Engine media clock — digits only, mono is safe.
                    let sec = s.recording_ms() / 1000;
                    let r = ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("{:02}:{:02}", sec / 60, sec % 60))
                                .monospace()
                                .color(egui::Color32::WHITE),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    start_drag(ui, &r);
                    if paused {
                        if sco_theme::toolbar_success_button(ui, t(lang, "tb_resume")).clicked() {
                            s.resume();
                        }
                    } else if sco_theme::toolbar_button(ui, t(lang, "tb_pause")).clicked() {
                        s.pause();
                    }
                    // Mic/cam are LOCKED mid-session (no runtime device
                    // toggle in the engine) — honest indicator pills,
                    // hover explains why they don't respond.
                    tb_icon_chip(ui, TbIcon::Mic, ChipState::Indicator(*mic_on)).on_hover_text(
                        format!("{} · {}", t(lang, "tb_mic_tip"), t(lang, "tb_locked")),
                    );
                    tb_icon_chip(ui, TbIcon::Camera, ChipState::Indicator(*cam_on)).on_hover_text(
                        format!("{} · {}", t(lang, "tb_cam_tip"), t(lang, "tb_locked")),
                    );
                    settings_chip(ui, want_main);
                    out_chip(ui, want_open_out, out_dir);
                    if sco_theme::toolbar_danger_button(ui, t(lang, "btn_stop")).clicked() {
                        s.stop();
                        *want_stop = true;
                    }
                }
                // -------- finalizing face: saving status, all controls
                // disabled — a drain must never start a new session.
                Some((_, _)) => {
                    let r = ui.add(
                        egui::Label::new(
                            egui::RichText::new(t(lang, "status_saving"))
                                .color(sco_theme::DARK_TEXT_SECONDARY),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    start_drag(ui, &r);
                }
                // -------- idle face: [●REC][mic][sys-audio][cam][settings]
                None => {
                    if sco_theme::toolbar_danger_button(ui, t(lang, "tb_rec")).clicked() {
                        *want_start = true;
                    }
                    if tb_icon_chip(ui, TbIcon::Mic, ChipState::Toggle(*mic_on))
                        .on_hover_text(t(lang, "tb_mic_tip"))
                        .clicked()
                    {
                        *mic_on = !*mic_on;
                    }
                    if tb_icon_chip(ui, TbIcon::Speaker, ChipState::Toggle(*sys_on))
                        .on_hover_text(t(lang, "tb_audio_tip"))
                        .clicked()
                    {
                        *sys_on = !*sys_on;
                    }
                    if tb_icon_chip(ui, TbIcon::Camera, ChipState::Toggle(*cam_on))
                        .on_hover_text(t(lang, "tb_cam_tip"))
                        .clicked()
                    {
                        *cam_on = !*cam_on;
                    }
                    out_chip(ui, want_open_out, out_dir);
                    settings_chip(ui, want_main);
                    // Tiny power chip — a real quit path on the bar itself
                    // (the right-click menu below has the same entry).
                    if tb_icon_chip(ui, TbIcon::Power, ChipState::Ghost)
                        .on_hover_text(t(lang, "tb_quit_tip"))
                        .clicked()
                    {
                        *want_quit = true;
                    }
                }
            }
        }
        // Content width = the laid-out union so far (auto-fit). The
        // trailing filler only exists while the OS window is wider
        // than the content (settle frames) — after auto-fit there is
        // no leftover bar space at all.
        content_w = ui.min_rect().width();
        if ui.available_width() > 4.0 {
            let r = ui.allocate_response(ui.available_size(), egui::Sense::drag());
            start_drag(ui, &r);
        }
    });
    // 2Hz refresh while live so the timer ticks without busy-waiting.
    if session.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
    content_w + extra_w
}

/// Keep the app pump alive while the root window is hidden to tray.
///
/// `Visible(false)` (SW_HIDE) removes the window's WS_VISIBLE bit, and
/// a hidden HWND never receives OS WM_PAINT — so winit stops emitting
/// RedrawRequested and `App::update` stalls. `update()` isn't just the
/// settings window: it also runs the floating REC toolbar's egui pass
/// (the toolbar is an immediate viewport piggybacked on the root
/// redraw) and drains the tray's UiEvent channel. While hidden, this
/// thread posts WM_PAINT to the root at 10Hz; posted messages reach
/// the wndproc regardless of visibility (unlike RedrawWindow, which is
/// visibility-gated), and each one becomes a RedrawRequested → a full
/// update/paint pass. When `hidden` is false the thread sleeps.
/// `fast` raises the pump to ~30Hz — set while a live camera preview
/// texture is wanted, so the floating preview keeps a near-realtime
/// cadence even with the root parked in the tray.
fn start_hidden_root_pump(hidden: Arc<AtomicBool>, fast: Arc<AtomicBool>) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_PAINT,
    };
    let _ = std::thread::Builder::new()
        .name("hidden-root-pump".into())
        .spawn(move || {
            let title: Vec<u16> = ROOT_TITLE
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut hwnd: isize = 0;
            loop {
                std::thread::sleep(if fast.load(Ordering::Relaxed) {
                    Duration::from_millis(33)
                } else {
                    Duration::from_millis(100)
                });
                if !hidden.load(Ordering::Relaxed) {
                    continue;
                }
                unsafe {
                    if hwnd == 0 {
                        // Resolve once by exact title + pid. FindWindowW
                        // walks the window list internally — unlike
                        // EnumWindows + GetWindowTextW it sends no
                        // messages, so a hung foreign window can't stall
                        // this thread.
                        let Ok(found) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) else {
                            continue;
                        };
                        let mut pid = 0u32;
                        GetWindowThreadProcessId(found, Some(&mut pid));
                        if pid != std::process::id() {
                            continue;
                        }
                        hwnd = found.0 as isize;
                    }
                    let _ = PostMessageW(
                        Some(HWND(hwnd as *mut std::ffi::c_void)),
                        WM_PAINT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });
}

/// Pull queued hardware input (mouse/keyboard/raw-input) out of the
/// message queue ahead of the posted-message backlog.
///
/// Windows retrieves messages in a fixed order: sent → posted → input
/// → paint → timer (MSDN `GetMessage`), so POSTED messages always
/// outrank real mouse/keyboard input. winit additionally interrupts
/// its `PeekMessage` dispatch loop after every RedrawRequested —
/// meaning while `start_hidden_root_pump` posts WM_PAINT at ~30Hz
/// (recording with the root parked in the tray = the common case) and
/// the camera preview adds ~30 repaint posts/s, the posted queue never
/// stays empty and toolbar clicks starved for tens of seconds.
/// A *filtered* peek over the input message ranges bypasses the
/// backlog; winit buffers the resulting window events and egui sees
/// them on the next pass (~one frame later instead of never).
#[cfg(target_os = "windows")]
fn drain_queued_input() {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_NOYIELD, PM_REMOVE, WM_INPUT,
        WM_KEYFIRST, WM_MOUSELAST,
    };
    // While any window holds the mouse capture (toolbar StartDrag →
    // the OS modal move loop, or a click still held), the queue's
    // mouse messages belong to that gesture — pulling them out from
    // under the tracking loop breaks the drag instantly. Skipped
    // drain costs nothing: the user is already interacting, so there
    // is no backlog starvation to fix.
    unsafe {
        if !GetCapture().0.is_null() {
            return;
        }
    }
    let mut msg = MSG::default();
    let mut pulled = 0u32;
    unsafe {
        // Keys 0x0100–0x0108 + mouse 0x0200–0x020E; bounded so a pathological
        // flood can't pin a frame.
        for _ in 0..64 {
            if !PeekMessageW(
                &mut msg,
                None,
                WM_KEYFIRST,
                WM_MOUSELAST,
                PM_REMOVE | PM_NOYIELD,
            )
            .as_bool()
            {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            pulled += 1;
        }
        // WM_INPUT (0x00FF) sits below the key/mouse range — winit's
        // raw-input device events starve the same way.
        for _ in 0..16 {
            if !PeekMessageW(&mut msg, None, WM_INPUT, WM_INPUT, PM_REMOVE | PM_NOYIELD).as_bool() {
                break;
            }
            DispatchMessageW(&msg);
            pulled += 1;
        }
    }
    if pulled > 0 {
        sco_log::slog!("input-drain n={pulled}");
    }
}

#[cfg(not(target_os = "windows"))]
fn drain_queued_input() {}

/// Open a file/folder with its shell association (explorer / default
/// player) — ShellExecuteW via the existing windows-rs dependency.
fn shell_open(path: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let f: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR::null(),
            PCWSTR(f.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Engine `State` (+ "last run failed" flag) → tray badge state.
/// Pure so the mapping is unit-testable without a live Session.
fn visual_for(state: Option<State>, last_failed: bool) -> TrayVisual {
    match state {
        Some(State::Idle | State::Preparing) => TrayVisual::Preparing,
        Some(State::Recording) => TrayVisual::Recording,
        Some(State::Paused) => TrayVisual::Paused,
        Some(State::Stopping | State::Finalizing) => TrayVisual::Finalizing,
        Some(State::Error) => TrayVisual::Error,
        Some(State::Completed) => TrayVisual::Ready,
        None => {
            if last_failed {
                TrayVisual::Error
            } else {
                TrayVisual::Ready
            }
        }
    }
}

struct App {
    lang: Lang,
    /// Persisted theme preference (sco_theme::Theme).
    theme: sco_theme::Theme,
    /// Active settings sidebar section.
    section: Section,
    minimize_to_tray: bool,
    mode: Mode,
    monitors: Vec<Monitor>,
    mon_sel: usize,
    windows: Vec<WindowInfo>,
    win_sel: usize,
    region: [String; 4],
    profile_names: Vec<String>,
    prof_sel: usize,
    auto_profile_rx: Option<mpsc::Receiver<String>>,
    width_txt: String,
    height_txt: String,
    fps_txt: String,
    bitrate_txt: String,
    out_dir: String,
    /// Output filename prefix draft — persisted as
    /// GuiSettings::out_prefix (sanitized at snapshot/use).
    out_prefix: String,
    mic_enabled: bool,
    sys_enabled: bool,
    mic_devices: Vec<AudioDevice>,
    mic_sel: usize,
    sys_devices: Vec<AudioDevice>,
    sys_sel: usize,
    mic_volume: f32,
    sys_volume: f32,
    /// Backup/secondary mic — separate `<stem>.mic2.m4a` next to the
    /// mp4. Shares the `mic_devices` list for its combo.
    mic2_enabled: bool,
    mic2_sel: usize,
    mic2_volume: f32,
    cam_enabled: bool,
    cam_devices: Vec<CameraDevice>,
    cam_sel: usize,
    /// 0..8 = CameraPosition::GRID index, 9 = custom.
    cam_pos_sel: usize,
    /// Overlay appearance (persisted — see GuiSettings).
    cam_shape_sel: usize,
    cam_size_pct: u32,
    cam_aspect_lock: bool,
    cam_margin: u32,
    cam_radius: u32,
    cam_border: bool,
    cam_border_rgb: [u8; 3],
    cam_border_w: u32,
    cam_mirror: bool,
    /// x,y,w,h text fields for the Custom camera position (output px).
    cam_rect: [String; 4],
    /// Floating live preview window toggle (persisted).
    cam_preview: bool,
    /// Preview viewport bookkeeping: first-placement done, last
    /// observed outer pos / commanded inner width (for drag→position
    /// and resize→size mapping), WDA exclusion state.
    preview_vp_init: bool,
    preview_vp_pos: Option<egui::Pos2>,
    preview_vp_inner_w: Option<f32>,
    /// Inner width we last COMMANDED via InnerSize (settings→window
    /// direction); Some while the OS window hasn't applied it yet —
    /// suppresses the user-resize detection for that span.
    preview_vp_cmd_w: Option<f32>,
    preview_exclude_ok: bool,
    preview_exclude_tries: u32,
    /// Resolved HWND of the preview viewport — reset detection makes a
    /// recreated window (new handle) re-run WDA exclusion + the shape
    /// clip; also the target of the SetWindowRgn shape clip.
    preview_hwnd: Option<windows::Win32::Foundation::HWND>,
    /// Last applied window-region key (img rect px + corner px +
    /// shape) — dedups the per-frame SetWindowRgn.
    preview_rgn_key: Option<(i32, i32, i32, i32, i32, u8)>,
    /// Recording-time preview bookkeeping — display-only placement:
    /// the OS window is pinned to the SAVED overlay rect (mapped to
    /// monitor px) while a session is live so the owner sees the PiP
    /// exactly where it lands in the video. The user's dragged pos is
    /// stashed at the record edge and restored on stop — never
    /// written back to the saved overlay settings.
    preview_rec_seen: bool,
    preview_pre_rec_pos: Option<egui::Pos2>,
    preview_restore_pos: Option<egui::Pos2>,
    /// User closed the preview mid-recording — honored for the rest
    /// of THIS session (the `cam_preview` idle setting is untouched).
    preview_rec_dismissed: bool,
    /// Last (pos,size) the pinned placement commanded — dedups the
    /// per-frame OuterPosition/InnerSize commands.
    preview_pinned: Option<(egui::Pos2, egui::Vec2)>,
    /// Hover "pin" chip on the frameless preview — toggles the
    /// always-on-top window level (default pinned on top).
    preview_pin_top: bool,
    /// Overlay-rect origin (output px) at canvas drag start.
    canvas_drag: Option<(f32, f32)>,
    /// Live camera feed — the GUI's warm capture: opened as soon as
    /// the webcam toggle is on (preview or not) and HANDED to the
    /// session at Start (device handoff — the ~19 s USB negotiate is
    /// paid in the background, not inside PREPARING). Arc-shared so
    /// the session can adopt the same feed; None while recording /
    /// opening / camera off.
    preview_cam: Option<Arc<CameraCapture>>,
    /// Async open handshake: MF device init can take many seconds on
    /// slow USB cameras — it must never run on the UI thread.
    preview_open_rx: Option<mpsc::Receiver<HRes<CameraCapture>>>,
    /// Device id the live/pending preview is bound to (change = reopen).
    preview_dev: String,
    preview_tex: Option<egui::TextureHandle>,
    preview_err: Option<String>,
    /// Last `cap.frames()` counter value uploaded to `preview_tex` —
    /// distinguishes a NEW camera frame from re-reading the same one.
    preview_frame_seq: u64,
    /// MF→texture lag measurement (capture Instant → GUI upload):
    /// running sum/max/count + window start + frame counter baseline,
    /// flushed to the log every ~5s while the preview is live.
    preview_lag: Option<PreviewLag>,
    show_cursor: bool,
    /// Branding tab: selected profile id ("" = off) + the editable
    /// profile list (always contains the bundled sco-hos preset).
    brand_sel: String,
    brand_profiles: Vec<BrandProfile>,
    /// Banner thumbnail cache: profile path string → decode result
    /// (texture + dims, or the named error — shown once instead of
    /// re-decoding every frame).
    brand_tex: std::collections::HashMap<String, Result<(egui::TextureHandle, u32, u32), String>>,
    /// Mouse tab values — persisted as GuiSettings::mouse_fx.
    mouse: MouseFxSettings,
    /// Live ripple animation state for the mouse preview canvas.
    mouse_rings: Vec<MouseRing>,
    mouse_ring_next: Instant,
    mouse_ring_left: bool,
    mouse_ring_seq: u32,
    /// Live mouse-fx overlay latch — the last pushed
    /// TrayCmd::SetMouseFx state (the overlay window itself lives on
    /// the pump thread).
    fx_overlay_on: bool,
    /// GuiSettings::hide_to_tray_on_record — auto-hide the window to
    /// the tray on the PREPARING→RECORDING edge (default ON).
    hide_on_record: bool,
    /// Auto-complete live values — persisted as
    /// GuiSettings::auto_complete (Output tab group, Bandicam-style).
    ac_enabled: bool,
    /// 0 = by media-clock time, 1 = by `.part.mp4` byte size.
    ac_mode_sel: usize,
    /// Limit text fields — seconds / MB per mode.
    ac_time_txt: String,
    ac_size_txt: String,
    /// After-action: 0 = start a new recording (rollover),
    /// 1 = stop only, 2 = stop + exit app.
    ac_after_sel: usize,
    /// Set when the auto-complete limit issued the stop for the
    /// current session — the after-action runs exactly once on the
    /// terminal state; cleared when a new session arms.
    ac_fired: bool,
    countdown_txt: String,
    ui_rx: mpsc::Receiver<UiEvent>,
    tray: TrayHandle,
    settings_path: PathBuf,
    /// True when the loaded settings file carried a profile choice —
    /// the auto-probe must not override a deliberate user selection.
    profile_persisted: bool,
    /// Last persisted snapshot — the Cancel/Apply dirty baseline.
    last_saved: GuiSettings,
    /// Brief "Saved" toast in the footer (set by Apply/Save).
    saved_toast: Option<Instant>,
    session: Option<Arc<Session>>,
    /// Output path of the live session — reused to refresh the
    /// status line on the PREPARING→RECORDING edge (the gate's
    /// "Đang khởi tạo thiết bị…" must not outlive actual recording).
    session_out: Option<PathBuf>,
    /// Engine state observed on the previous `poll_session` — edge
    /// detection for status-line transitions.
    last_session_state: Option<State>,
    rec_unix: u64,
    last_report: Option<SessionReport>,
    status: String,
    /// Status line carries an error message — drives the red tint
    /// (the engine state alone can't classify pre-session errors
    /// like "invalid video config").
    status_err: bool,
    history: Vec<HistoryEntry>,
    force_quit: bool,
    quit_after_stop: bool,
    last_tip: String,
    /// Language the tray menu labels were last pushed in — None until
    /// the first sync so labels always get sent once.
    last_menu_lang: Option<Lang>,
    /// Last visual state pushed to the tray (icon + menu enablement).
    last_tray_state: TrayState,
    /// One-shot anchor for the floating toolbar — applied on the
    /// first show only (persisted pos if any, else bottom-left),
    /// so a user drag is never overridden.
    toolbar_placed: bool,
    /// Last dragged toolbar position in points (GuiSettings).
    toolbar_pos: Option<(f32, f32)>,
    /// Last observed outer-rect min of the toolbar viewport — the
    /// drag-detection baseline (points).
    toolbar_vp_pos: Option<egui::Pos2>,
    /// Debounce timer for the position-only settings write — fires
    /// once the window has sat still for ~600ms.
    toolbar_pos_pending: Option<Instant>,
    /// Toolbar right-click menu face is showing (toggled by
    /// secondary-click on the bar, Esc, or a menu pick).
    toolbar_menu_open: bool,
    /// OS-level fixups applied once each HWND exists (retried for a
    /// few seconds, then we stop asking — KNOWN_ISSUES documents the
    /// residual gap):
    /// - toolbar: WS_EX_TOPMOST verify/enforce (backstop for
    ///   `with_always_on_top`) + WDA_EXCLUDEFROMCAPTURE.
    /// - root: WDA_EXCLUDEFROMCAPTURE so the settings window can't
    ///   leak into a monitor/region recording either.
    tb_topmost_ok: bool,
    tb_exclude_ok: bool,
    tb_native_tries: u32,
    /// Toolbar HWND the latches above were applied to — a recreated
    /// viewport gets a new handle and the fixups must re-run (the
    /// watchdog thread re-detects the same swap independently).
    tb_hwnd: Option<windows::Win32::Foundation::HWND>,
    root_exclude_ok: bool,
    root_exclude_tries: u32,
    /// True while the root window is hidden to the tray (SW_HIDE).
    /// A hidden window never gets OS WM_PAINT, so winit stops emitting
    /// RedrawRequested and `update()` — which also drains the
    /// toolbar's queued pointer input and the tray's UiEvent channel —
    /// stalls. While set, `start_hidden_root_pump` posts WM_PAINT to
    /// the root to keep that pump alive.
    root_hidden: Arc<AtomicBool>,
    /// "Pump fast" hint for `start_hidden_root_pump`: while set AND
    /// `root_hidden`, WM_PAINT posts at ~30Hz instead of 10Hz. Set by
    /// `poll_camera_preview` whenever a live camera texture is wanted
    /// — without it the floating preview would tick at the 10Hz
    /// housekeeping rate while the root sits in the tray.
    root_hidden_fast: Arc<AtomicBool>,
    /// While a session is live the root window shows only the compact
    /// recording view; this flag flips it to the (read-only-disabled)
    /// settings chrome via the "Cài đặt" button, and back via the
    /// footer's "◄ Recording" button. Reset on every Start.
    rec_show_settings: bool,
    /// History "Repair" (fMP4 → regular MP4) workers — completion
    /// channel + in-flight source paths so a row can't be re-clicked
    /// mid-remux.
    repair_tx: mpsc::Sender<RepairDone>,
    repair_rx: mpsc::Receiver<RepairDone>,
    repairing: std::collections::HashSet<String>,
}

impl App {
    fn new(ui_rx: mpsc::Receiver<UiEvent>, tray: TrayHandle, settings_path: PathBuf) -> Self {
        let out_dir = default_out_dir();
        let profile_names: Vec<String> = profiles::all()
            .iter()
            .map(|p| p.name.split_whitespace().last().unwrap().to_string())
            .collect();
        let def = profile_names
            .iter()
            .position(|n| n == "540p15")
            .unwrap_or(0);
        let (repair_tx, repair_rx) = mpsc::channel();
        let root_hidden = Arc::new(AtomicBool::new(false));
        let root_hidden_fast = Arc::new(AtomicBool::new(false));
        start_hidden_root_pump(root_hidden.clone(), root_hidden_fast.clone());
        // Z-order enforcement must outlive repaint stalls: egui is
        // event-driven, so `apply_native_fixups` (inside `update`)
        // stops running whenever nothing requests a repaint — an idle
        // toolbar then stays buried under any topmost competitor
        // forever. This thread owns the periodic HWND_TOPMOST re-issue.
        start_toolbar_topmost_watchdog();
        let mut app = Self {
            lang: Lang::En,
            theme: sco_theme::Theme::default(),
            section: Section::General,
            minimize_to_tray: true,
            mode: Mode::Monitor,
            monitors: enumerate_monitors(),
            mon_sel: 0,
            windows: enumerate_windows(),
            win_sel: 0,
            region: ["100".into(), "100".into(), "640".into(), "480".into()],
            profile_names,
            prof_sel: def,
            auto_profile_rx: None,
            width_txt: String::new(),
            height_txt: String::new(),
            fps_txt: String::new(),
            bitrate_txt: String::new(),
            out_dir,
            out_prefix: String::new(),
            mic_enabled: false,
            sys_enabled: false,
            mic_devices: enumerate_audio_devices(AudioFlow::Mic),
            mic_sel: 0,
            sys_devices: enumerate_audio_devices(AudioFlow::Loopback),
            sys_sel: 0,
            mic_volume: 1.0,
            sys_volume: 1.0,
            mic2_enabled: false,
            mic2_sel: 0,
            mic2_volume: 1.0,
            cam_enabled: false,
            cam_devices: enumerate_cameras(),
            cam_sel: 0,
            cam_pos_sel: 8, // bottom-right
            cam_shape_sel: 0,
            cam_size_pct: 25,
            cam_aspect_lock: true,
            cam_margin: 16,
            cam_radius: 12,
            cam_border: false,
            cam_border_rgb: [255, 255, 255],
            cam_border_w: 3,
            cam_mirror: false,
            cam_rect: [String::new(), String::new(), String::new(), String::new()],
            cam_preview: false,
            preview_vp_init: false,
            preview_vp_pos: None,
            preview_vp_inner_w: None,
            preview_vp_cmd_w: None,
            preview_exclude_ok: false,
            preview_exclude_tries: 0,
            preview_hwnd: None,
            preview_rgn_key: None,
            preview_rec_seen: false,
            preview_pre_rec_pos: None,
            preview_restore_pos: None,
            preview_rec_dismissed: false,
            preview_pinned: None,
            preview_pin_top: true,
            canvas_drag: None,
            preview_cam: None,
            preview_open_rx: None,
            preview_dev: String::new(),
            preview_tex: None,
            preview_err: None,
            preview_frame_seq: 0,
            preview_lag: None,
            show_cursor: true,
            brand_sel: String::new(),
            brand_profiles: vec![sco_hos_profile()],
            brand_tex: std::collections::HashMap::new(),
            mouse: MouseFxSettings::default(),
            mouse_rings: Vec::new(),
            mouse_ring_next: Instant::now(),
            mouse_ring_left: true,
            mouse_ring_seq: 0,
            fx_overlay_on: false,
            hide_on_record: true,
            ac_enabled: false,
            ac_mode_sel: 0,
            ac_time_txt: "120".into(),
            ac_size_txt: "2048".into(),
            ac_after_sel: 0,
            ac_fired: false,
            countdown_txt: "0".into(),
            ui_rx,
            tray,
            settings_path,
            profile_persisted: false,
            last_saved: GuiSettings::default(),
            saved_toast: None,
            session: None,
            session_out: None,
            last_session_state: None,
            rec_unix: 0,
            last_report: None,
            status: String::new(),
            status_err: false,
            history: Vec::new(),
            force_quit: false,
            quit_after_stop: false,
            last_tip: String::new(),
            last_menu_lang: None,
            last_tray_state: TrayState {
                visual: TrayVisual::Ready,
                cam_preview: false,
                mic_enabled: false,
            },
            toolbar_placed: false,
            toolbar_pos: None,
            toolbar_vp_pos: None,
            toolbar_pos_pending: None,
            toolbar_menu_open: false,
            tb_topmost_ok: false,
            tb_exclude_ok: false,
            tb_native_tries: 0,
            tb_hwnd: None,
            root_exclude_ok: false,
            root_exclude_tries: 0,
            root_hidden,
            root_hidden_fast,
            rec_show_settings: false,
            repair_tx,
            repair_rx,
            repairing: std::collections::HashSet::new(),
        };
        app.fill_manual_from_profile();
        app.set_status(t(app.lang, "status_ready"), false);
        if let Some(s) = GuiSettings::load(&app.settings_path) {
            app.apply_settings(&s);
        }
        // Auto-profile only when the user never picked one — a
        // persisted profile is a deliberate choice, don't override it.
        if !app.profile_persisted {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let (pick, _, _) =
                    hwprobe::resolve_auto_profile(&hwprobe::caps_cache_path(), false);
                let _ = tx.send(pick);
            });
            app.auto_profile_rx = Some(rx);
        }
        app.last_saved = app.snapshot();
        app.salvage_killed_session_artifacts();
        app
    }

    /// P0 recovery: a killed/crashed run leaves `<name>.part.mp4` and
    /// `*.mic2.part.m4a` orphans in the output dir (plus legacy
    /// `*.mic2.part.wav`). Salvage what the container still allows
    /// (fMP4 parts play to the last fragment; a legacy part.wav just
    /// needs its RIFF header patched), report each
    /// outcome to the persistent log, and surface salvaged files in
    /// the history list + status line so the owner SEES the recovery.
    fn salvage_killed_session_artifacts(&mut self) {
        let dir = PathBuf::from(&self.out_dir);
        let items = recorder_core::recovery::recover_output_dir(&dir);
        if items.is_empty() {
            return;
        }
        let mut repaired = 0usize;
        let mut failed = 0usize;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        for it in &items {
            match &it.result {
                recorder_core::recovery::SalvageResult::Repaired(p) => {
                    repaired += 1;
                    sco_log::slog!(
                        "recovery: salvaged {} -> {}",
                        it.part.display(),
                        p.display()
                    );
                    push_history(
                        &mut self.history,
                        HistoryEntry {
                            path: p.display().to_string(),
                            unix_secs: now,
                            duration_ms: 0,
                            profile: String::new(),
                            ok: true,
                            status: "RECOVERED".into(),
                        },
                    );
                }
                recorder_core::recovery::SalvageResult::Unrecoverable(why) => {
                    failed += 1;
                    sco_log::slog!("recovery: {} unrecoverable: {why}", it.part.display());
                }
            }
        }
        // Persist the recovered paths into history immediately.
        if repaired > 0 {
            self.last_saved = {
                let snap = self.snapshot();
                snap.save(&self.settings_path);
                snap
            };
        }
        self.set_status(
            format!(
                "Recovered {repaired} unfinished file(s){} — see log",
                if failed > 0 {
                    format!(", {failed} unrecoverable")
                } else {
                    String::new()
                }
            ),
            failed > 0,
        );
    }

    /// History row "Repair": remux the fMP4 at `path` into a regular
    /// MP4 at `<stem>.fixed.mp4` on a worker thread — multi-GB remux
    /// takes tens of seconds, never on the UI thread. Writes a temp
    /// sibling first, then atomically publishes as `.fixed.mp4`.
    fn start_repair(&mut self, path: String) {
        if self.repairing.contains(&path) {
            return;
        }
        let input = PathBuf::from(&path);
        let stem = input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("rec")
            .to_string();
        let out = input.with_file_name(format!("{stem}.fixed.mp4"));
        let tmp = out.with_file_name(format!("{stem}.fixed.remux-tmp"));
        let tx = self.repair_tx.clone();
        let src = path.clone();
        self.repairing.insert(path.clone());
        std::thread::spawn(move || {
            let result = media_encoder::remux_fmp4_to_mp4(&input, &tmp).and_then(|st| {
                recorder_core::recovery::replace_file_atomic(&tmp, &out)?;
                Ok(st)
            });
            if result.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            let _ = tx.send(RepairDone { src, out, result });
        });
        self.set_status(
            t(self.lang, "status_repairing").replace("{}", &format!("{stem}.fixed.mp4")),
            false,
        );
    }

    /// Apply finished repair results — status line + history entry +
    /// immediate settings save, same as the salvage path.
    fn poll_repair(&mut self) {
        let mut done = Vec::new();
        while let Ok(d) = self.repair_rx.try_recv() {
            done.push(d);
        }
        if done.is_empty() {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        for d in done {
            self.repairing.remove(&d.src);
            match d.result {
                Ok(st) => {
                    sco_log::slog!(
                        "repair: {} -> {} (fragments={} kept={} bytes={} dur={}ms)",
                        d.src,
                        d.out.display(),
                        st.fragments,
                        st.fragments_kept,
                        st.output_bytes,
                        st.duration_ms
                    );
                    let name = d
                        .out
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| d.out.display().to_string());
                    self.set_status(t(self.lang, "status_repair_ok").replace("{}", &name), false);
                    push_history(
                        &mut self.history,
                        HistoryEntry {
                            path: d.out.display().to_string(),
                            unix_secs: now,
                            duration_ms: 0,
                            profile: String::new(),
                            ok: true,
                            status: "REPAIRED".into(),
                        },
                    );
                }
                Err(e) => {
                    sco_log::slog!("repair: {} failed: {}", d.src, e);
                    self.set_status(t(self.lang, "status_repair_fail").replace("{}", &e), true);
                }
            }
        }
        self.last_saved = {
            let snap = self.snapshot();
            snap.save(&self.settings_path);
            snap
        };
    }

    fn apply_settings(&mut self, s: &GuiSettings) {
        self.lang = Lang::from_name(&s.language);
        self.theme = sco_theme::Theme::from_name(&s.theme);
        self.minimize_to_tray = s.minimize_to_tray;
        self.mode = Mode::from_name(&s.mode);
        if let Some(i) = self
            .monitors
            .iter()
            .position(|m| m.device == s.monitor_device)
        {
            self.mon_sel = i;
        }
        if !s.window_title.is_empty() {
            if let Some(i) = self
                .windows
                .iter()
                .position(|w| w.visible && w.title == s.window_title)
            {
                self.win_sel = i;
            }
        }
        for (i, v) in s.region.iter().enumerate().take(4) {
            self.region[i] = v.clone();
        }
        if let Some(i) = self.profile_names.iter().position(|n| n == &s.profile) {
            self.prof_sel = i;
            self.fill_manual_from_profile();
            self.profile_persisted = true;
        }
        if !s.width.is_empty() {
            self.width_txt = s.width.clone();
        }
        if !s.height.is_empty() {
            self.height_txt = s.height.clone();
        }
        if !s.fps.is_empty() {
            self.fps_txt = s.fps.clone();
        }
        if !s.bitrate.is_empty() {
            self.bitrate_txt = s.bitrate.clone();
        }
        if !s.out_dir.is_empty() {
            self.out_dir = s.out_dir.clone();
        }
        // The persisted value was sanitized at save; re-run the
        // filter so a hand-edited settings file can't inject bad
        // filename chars.
        self.out_prefix = sanitize_out_prefix(&s.out_prefix);
        self.mic_enabled = s.mic_enabled;
        self.mic_sel = Self::find_device(&self.mic_devices, &s.mic_device);
        self.mic_volume = s.mic_volume.clamp(0.0, 2.0);
        self.sys_enabled = s.sys_enabled;
        self.sys_sel = Self::find_device(&self.sys_devices, &s.sys_device);
        self.sys_volume = s.sys_volume.clamp(0.0, 2.0);
        self.mic2_enabled = s.mic2_enabled;
        self.mic2_sel = Self::find_device(&self.mic_devices, &s.mic2_device);
        self.mic2_volume = s.mic2_volume.clamp(0.0, 2.0);
        self.cam_enabled = s.cam_enabled;
        self.cam_sel = Self::find_device(&self.cam_devices, &s.cam_device);
        // New string position wins; legacy int cam_pos is the fallback
        // (0=br 1=tr 2=bl 3=tl 4+=custom → new grid indices).
        self.cam_pos_sel = CameraPosition::from_name(&s.cam_position)
            .map(|p| p.grid_index())
            .unwrap_or(match s.cam_pos {
                1 => 2, // tr
                2 => 6, // bl
                3 => 0, // tl
                4 => CAM_POS_CUSTOM,
                _ => 8, // br
            });
        self.cam_shape_sel = CameraShape::from_name(&s.cam_shape)
            .and_then(|sh| CameraShape::ALL.iter().position(|x| *x == sh))
            .unwrap_or(0);
        self.cam_size_pct = s.cam_size_pct.clamp(5, 90);
        self.cam_aspect_lock = s.cam_aspect_lock;
        self.cam_margin = s.cam_margin.min(200);
        self.cam_radius = s.cam_radius.min(200);
        self.cam_border = s.cam_border;
        self.cam_border_rgb = s.cam_border_color;
        self.cam_border_w = s.cam_border_w.clamp(1, 32);
        self.cam_mirror = s.cam_mirror;
        for (i, v) in s.cam_rect.iter().enumerate().take(4) {
            self.cam_rect[i] = v.clone();
        }
        self.cam_preview = s.cam_preview;
        self.toolbar_pos = s.toolbar_pos;
        self.countdown_txt = s.countdown.clone();
        self.show_cursor = s.show_cursor;
        self.hide_on_record = s.hide_to_tray_on_record;
        self.brand_sel = s.brand_sel.clone();
        self.brand_profiles = s.brand_profiles.clone();
        // The bundled preset must always exist (older files predate
        // profiles); a file that somehow lost it gets it back at #0.
        if !self.brand_profiles.iter().any(|p| p.id == "sco-hos") {
            self.brand_profiles.insert(0, sco_hos_profile());
        }
        self.brand_tex.clear();
        self.mouse = s.mouse_fx.clone();
        self.mouse.cursor_scale = self.mouse.cursor_scale.clamp(50, 250);
        self.mouse.hl_radius = self.mouse.hl_radius.clamp(10, 100);
        self.mouse.hl_opacity = self.mouse.hl_opacity.min(100);
        self.mouse.click_size = self.mouse.click_size.clamp(50, 200);
        self.mouse.click_duration = self.mouse.click_duration.clamp(100, 1000);
        self.ac_enabled = s.auto_complete.enabled;
        self.ac_mode_sel = if s.auto_complete.mode == "size" { 1 } else { 0 };
        self.ac_after_sel = match s.auto_complete.after.as_str() {
            "stop" => 1,
            "exit" => 2,
            _ => 0,
        };
        self.ac_time_txt = (s.auto_complete.limit_secs / 60).max(1).to_string();
        self.ac_size_txt = s.auto_complete.limit_mb.to_string();
        self.history = s.history.clone();
        self.set_status(t(self.lang, "status_ready"), false);
    }

    /// Status line setter — keeps the error flag in sync so the UI
    /// can tint the line without re-parsing the message text.
    fn set_status(&mut self, s: impl Into<String>, is_error: bool) {
        self.status = s.into();
        self.status_err = is_error;
    }

    /// Match a persisted device by stable endpoint id first, then by
    /// display name (driver re-enumeration can regenerate ids).
    fn find_device<T: HasDevId>(devs: &[T], saved: &str) -> usize {
        if saved.is_empty() {
            return 0;
        }
        devs.iter()
            .position(|d| d.dev_id() == saved)
            .or_else(|| devs.iter().position(|d| d.dev_name() == saved))
            .unwrap_or(0)
    }

    fn snapshot(&self) -> GuiSettings {
        GuiSettings {
            mode: self.mode.name().into(),
            monitor_device: self
                .monitors
                .get(self.mon_sel)
                .map(|m| m.device.clone())
                .unwrap_or_default(),
            window_title: self
                .windows
                .get(self.win_sel)
                .map(|w| w.title.clone())
                .unwrap_or_default(),
            region: self.region.to_vec(),
            profile: self
                .profile_names
                .get(self.prof_sel)
                .cloned()
                .unwrap_or_default(),
            width: self.width_txt.clone(),
            height: self.height_txt.clone(),
            fps: self.fps_txt.clone(),
            bitrate: self.bitrate_txt.clone(),
            out_dir: self.out_dir.clone(),
            // Sanitized at snapshot — garbage never reaches the file.
            out_prefix: sanitize_out_prefix(&self.out_prefix),
            mic_enabled: self.mic_enabled,
            mic_device: self
                .mic_devices
                .get(self.mic_sel)
                .map(|d| d.id.clone())
                .unwrap_or_default(),
            mic_volume: self.mic_volume,
            sys_enabled: self.sys_enabled,
            sys_device: self
                .sys_devices
                .get(self.sys_sel)
                .map(|d| d.id.clone())
                .unwrap_or_default(),
            sys_volume: self.sys_volume,
            mic2_enabled: self.mic2_enabled,
            mic2_device: self
                .mic_devices
                .get(self.mic2_sel)
                .map(|d| d.id.clone())
                .unwrap_or_default(),
            mic2_volume: self.mic2_volume,
            cam_enabled: self.cam_enabled,
            cam_device: self
                .cam_devices
                .get(self.cam_sel)
                .map(|d| d.id.clone())
                .unwrap_or_default(),
            cam_pos: match self.cam_pos_sel {
                8 => 0, // br
                2 => 1, // tr
                6 => 2, // bl
                0 => 3, // tl
                CAM_POS_CUSTOM => 4,
                _ => 0,
            },
            cam_position: if self.cam_pos_sel == CAM_POS_CUSTOM {
                CameraPosition::Custom
            } else {
                CameraPosition::GRID[self.cam_pos_sel.min(8)]
            }
            .name()
            .into(),
            cam_shape: CameraShape::ALL[self.cam_shape_sel.min(4)].name().into(),
            cam_rect: self.cam_rect.to_vec(),
            cam_size_pct: self.cam_size_pct,
            cam_aspect_lock: self.cam_aspect_lock,
            cam_margin: self.cam_margin,
            cam_radius: self.cam_radius,
            cam_border: self.cam_border,
            cam_border_color: self.cam_border_rgb,
            cam_border_w: self.cam_border_w,
            cam_mirror: self.cam_mirror,
            cam_preview: self.cam_preview,
            toolbar_pos: self.toolbar_pos,
            countdown: self.countdown_txt.clone(),
            show_cursor: self.show_cursor,
            hide_to_tray_on_record: self.hide_on_record,
            brand_sel: self.brand_sel.clone(),
            brand_profiles: self.brand_profiles.clone(),
            mouse_fx: self.mouse.clone(),
            auto_complete: AutoComplete {
                enabled: self.ac_enabled,
                mode: if self.ac_mode_sel == 1 {
                    "size"
                } else {
                    "time"
                }
                .into(),
                limit_secs: self
                    .ac_time_txt
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(60)
                    .saturating_mul(60),
                limit_mb: self.ac_size_txt.trim().parse().unwrap_or(2048),
                after: match self.ac_after_sel {
                    1 => "stop",
                    2 => "exit",
                    _ => "new",
                }
                .into(),
            },
            language: self.lang.name().into(),
            theme: self.theme.name().into(),
            minimize_to_tray: self.minimize_to_tray,
            history: self.history.clone(),
        }
    }

    /// Dirty = the live controls differ from the last persisted
    /// snapshot. Drives the Apply/Cancel enablement in the footer.
    fn is_dirty(&self) -> bool {
        self.snapshot() != self.last_saved
    }

    /// Reuse the same validations Start applies — invalid video
    /// overrides, region fields, or a broken custom camera rect must
    /// not be persisted by Apply/Save either.
    fn validate_draft(&self) -> Result<(), String> {
        let prof = self
            .build_profile()
            .map_err(|e| t(self.lang, "status_bad_video_cfg").replace("{}", &e.to_string()))?;
        if self.mode == Mode::Region {
            let v: Vec<u32> = self
                .region
                .iter()
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            if v.len() != 4 || v[2] == 0 || v[3] == 0 {
                return Err(t(self.lang, "status_bad_region").into());
            }
        }
        if self.cam_enabled && self.cam_pos_sel == CAM_POS_CUSTOM {
            self.custom_cam_rect(prof.width, prof.height)
                .map_err(|e| t(self.lang, "status_bad_cam_rect").replace("{}", &e.to_string()))?;
        }
        // Branding: an enabled banner must at least name a file —
        // same "format error" class as the region fields. Whether the
        // file resolves/decodes is checked at Start / by the engine.
        if let Some(p) = self.brand_profiles.iter().find(|p| p.id == self.brand_sel) {
            for (b, key) in [(&p.header, "brand_header"), (&p.footer, "brand_footer")] {
                if b.on && b.path.trim().is_empty() {
                    return Err(t(self.lang, "status_bad_brand").replace(
                        "{}",
                        &format!("{} {}", t(self.lang, key), t(self.lang, "brand_no_file")),
                    ));
                }
            }
        }
        // Auto-complete: an armed limit must be a positive number.
        if self.ac_enabled {
            let ok = match self.ac_mode_sel {
                0 => self.ac_time_txt.trim().parse::<u64>().is_ok_and(|v| v > 0),
                _ => self.ac_size_txt.trim().parse::<u64>().is_ok_and(|v| v > 0),
            };
            if !ok {
                return Err(t(self.lang, "status_bad_ac_limit").into());
            }
        }
        Ok(())
    }

    /// Apply = validate + persist now. False (status already set)
    /// when validation fails.
    fn apply_draft(&mut self) -> bool {
        if let Err(e) = self.validate_draft() {
            self.set_status(e, true);
            return false;
        }
        let snap = self.snapshot();
        snap.save(&self.settings_path);
        self.last_saved = snap;
        self.saved_toast = Some(Instant::now());
        true
    }

    /// Save = persist + close the window to the tray.
    fn save_and_hide(&mut self, ctx: &egui::Context) {
        if self.apply_draft() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.root_hidden.store(true, Ordering::Relaxed);
        }
    }

    /// Cancel = reload the last persisted settings into the controls.
    fn cancel_draft(&mut self) {
        let s = self.last_saved.clone();
        self.apply_settings(&s);
    }

    /// Restore Defaults = reset every control to GuiSettings::default().
    /// History is recorded data, not a setting — it is preserved.
    fn restore_defaults(&mut self) {
        let history = std::mem::take(&mut self.history);
        self.apply_settings(&GuiSettings::default());
        self.history = history;
        self.prof_sel = self
            .profile_names
            .iter()
            .position(|n| n == "540p15")
            .unwrap_or(0);
        self.fill_manual_from_profile();
        self.mon_sel = 0;
        self.win_sel = 0;
        self.out_dir = default_out_dir();
        self.cam_rect = Default::default();
        // Re-anchor the toolbar — defaults include the cleared
        // toolbar_pos, so next frame parks bottom-left again.
        self.toolbar_placed = false;
        self.toolbar_vp_pos = None;
        self.toolbar_pos_pending = None;
        self.set_status(t(self.lang, "status_ready"), false);
    }

    fn fill_manual_from_profile(&mut self) {
        if let Some(p) = profiles::by_name(&self.profile_names[self.prof_sel]) {
            self.width_txt = p.width.to_string();
            self.height_txt = p.height.to_string();
            self.fps_txt = p.fps.to_string();
            self.bitrate_txt = format!("{:.1}", p.bitrate as f64 / 1_000_000.0);
        }
    }

    /// Profile + manual overrides as they would apply at start —
    /// shared by the Start path and the custom camera-rect defaults.
    fn build_profile(&self) -> Result<recording_profiles::Profile, String> {
        let mut prof = profiles::by_name(&self.profile_names[self.prof_sel]).unwrap();
        if let Ok(v) = self.width_txt.trim().parse::<u32>() {
            prof.width = v;
        }
        if let Ok(v) = self.height_txt.trim().parse::<u32>() {
            prof.height = v;
        }
        if let Ok(v) = self.fps_txt.trim().parse::<u32>() {
            prof.fps = v;
        }
        if let Ok(v) = self.bitrate_txt.trim().parse::<f64>() {
            prof.bitrate = (v * 1_000_000.0) as u32;
        }
        profiles::validate_manual_override(prof.width, prof.height, prof.fps, prof.bitrate)?;
        Ok(prof)
    }

    /// Capture source dims in physical px — monitor rect / window
    /// rect / typed region, matching `SessionConfig`'s source pick.
    /// Used to scale output-px effect sizes (halo, ripples) to screen
    /// px for the live mouse-fx overlay.
    fn capture_src_dims(&self) -> (u32, u32) {
        match self.mode {
            Mode::Region => {
                let v: Vec<u32> = self
                    .region
                    .iter()
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
                if v.len() == 4 && v[2] > 0 && v[3] > 0 {
                    (v[2], v[3])
                } else {
                    (1920, 1080)
                }
            }
            Mode::Window => self
                .windows
                .get(self.win_sel)
                .map(|w| {
                    (
                        (w.rect.right - w.rect.left).max(1) as u32,
                        (w.rect.bottom - w.rect.top).max(1) as u32,
                    )
                })
                .unwrap_or((1920, 1080)),
            Mode::Monitor => self
                .monitors
                .get(self.mon_sel)
                .map(|m| (m.width().max(1), m.height().max(1)))
                .unwrap_or((1920, 1080)),
        }
    }

    /// Parse + bounds-check the Custom camera rect fields against the
    /// output dims (same validation domain as CLI --cam-x/y/w/h).
    fn custom_cam_rect(&self, out_w: u32, out_h: u32) -> Result<(u32, u32, u32, u32), String> {
        let v: Vec<u32> = self
            .cam_rect
            .iter()
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if v.len() != 4 || v[2] == 0 || v[3] == 0 {
            return Err("need x,y,w,h with w,h > 0".into());
        }
        let (x, y, w, h) = (v[0], v[1], v[2], v[3]);
        if x + w > out_w || y + h > out_h {
            return Err(format!(
                "rect {x},{y} {w}x{h} exceeds output {out_w}x{out_h}"
            ));
        }
        Ok((x, y, w, h))
    }

    /// The full overlay contract from the GUI controls — the SAME
    /// `CameraOverlayConfig` the session and the preview draw from.
    fn camera_overlay_cfg(&self) -> CameraOverlayConfig {
        CameraOverlayConfig {
            shape: CameraShape::ALL[self.cam_shape_sel.min(CameraShape::ALL.len() - 1)],
            position: if self.cam_pos_sel == CAM_POS_CUSTOM {
                CameraPosition::Custom
            } else {
                CameraPosition::GRID[self.cam_pos_sel.min(8)]
            },
            size_pct: self.cam_size_pct,
            custom: {
                let v: Vec<u32> = self
                    .cam_rect
                    .iter()
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
                (v.len() == 4).then(|| (v[0], v[1], v[2], v[3]))
            },
            aspect_lock: self.cam_aspect_lock,
            margin: self.cam_margin,
            corner_radius: self.cam_radius,
            border: self.cam_border,
            border_rgb: self.cam_border_rgb,
            border_width: self.cam_border_w,
            mirror: self.cam_mirror,
        }
    }

    /// Branding + mouse effects from the draft — the same
    /// `SessionExtras` recorder-cli builds from --brand-*/--mouse-*
    /// flags. Banner paths resolve HERE (settings path →
    /// %LOCALAPPDATA% assets → exe-dir assets → crate assets); an
    /// unresolvable file aborts the start with a named error — the
    /// engine would reject it in PREPARING anyway, failing fast just
    /// keeps the message on the status line instead of the session
    /// report.
    fn build_extras(&self) -> Result<SessionExtras, String> {
        let branding = match self.brand_profiles.iter().find(|p| p.id == self.brand_sel) {
            Some(p) if p.header.on || p.footer.on => {
                let conv = |b: &BrandBanner| -> Result<Option<BannerSpec>, String> {
                    if !b.on {
                        return Ok(None);
                    }
                    let path = resolve_banner_path(&b.path)?;
                    Ok(Some(BannerSpec {
                        path,
                        opacity_pct: b.opacity.min(100),
                        height_px: b.height.trim().parse::<u32>().ok().filter(|h| *h > 0),
                        keep_aspect: b.keep_aspect,
                        h_align: match b.h_align.as_str() {
                            "left" => HAlign::Left,
                            "right" => HAlign::Right,
                            _ => HAlign::Center,
                        },
                    }))
                };
                Some(BrandingSpec {
                    header: conv(&p.header)?,
                    footer: conv(&p.footer)?,
                    layout: BrandingLayout::from_name(&p.layout).unwrap_or_default(),
                })
            }
            _ => None,
        };
        // Any real effect → the compositor-drawn path (WGC's native
        // cursor capture is turned off inside the engine — no
        // double-draw). Everything off → None: the legacy native
        // cursor path stays and `show_cursor` keeps working there.
        let m = &self.mouse;
        let any_fx = m.hl_on
            || m.click_left_on
            || m.click_right_on
            || m.cursor_tint_on
            || m.cursor_scale != 100;
        let mouse_fx = if any_fx {
            Some(MouseFxConfig {
                show_cursor: self.show_cursor,
                cursor_scale_pct: m.cursor_scale.clamp(50, 250),
                cursor_color: m.cursor_tint_on.then_some(m.cursor_tint),
                highlight: m.hl_on.then_some(HighlightCfg {
                    rgb: m.hl_rgb,
                    radius_px: m.hl_radius.clamp(10, 100),
                    opacity_pct: m.hl_opacity.min(100),
                }),
                click_fx: ClickFxConfig {
                    left: m.click_left_on.then_some(m.click_left_rgb),
                    right: m.click_right_on.then_some(m.click_right_rgb),
                    size_pct: m.click_size.clamp(50, 200),
                    duration_ms: m.click_duration.clamp(100, 1000),
                },
            })
        } else {
            None
        };
        Ok(SessionExtras { branding, mouse_fx })
    }

    fn start_recording(&mut self) {
        let prof = match self.build_profile() {
            Ok(p) => p,
            Err(e) => {
                self.set_status(
                    t(self.lang, "status_bad_video_cfg").replace("{}", &e.to_string()),
                    true,
                );
                return;
            }
        };
        // Fail loudly on a missing/unwritable output dir — previously
        // the create_dir_all error was swallowed and the session died
        // later inside the encoder with a less obvious message.
        if let Err(e) = std::fs::create_dir_all(&self.out_dir)
            .map_err(|e| e.to_string())
            .and_then(|()| dir_writable(Path::new(&self.out_dir)))
        {
            self.set_status(t(self.lang, "status_bad_out_dir").replace("{}", &e), true);
            return;
        }
        // Optional persisted prefix: "SCOVN" → `SCOVN-rec-<ts>.mp4`,
        // empty keeps the plain `rec_<ts>` naming. Derived artifacts
        // (.part.mp4, <stem>.mic2.m4a) follow the same stem inside
        // recorder-core via file_stem().
        let pfx = sanitize_out_prefix(&self.out_prefix);
        // Human-sortable local timestamp: rec-YYYYMMDD-HHMMSS —
        // the old unix-seconds name was unreadable in Explorer.
        // Same-second collisions (rapid manual stop/start) get a -N
        // suffix so an existing file is never clobbered.
        let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let stamp = format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        );
        let mut name = if pfx.is_empty() {
            format!("rec-{stamp}.mp4")
        } else {
            format!("{pfx}-rec-{stamp}.mp4")
        };
        let mut out = PathBuf::from(&self.out_dir).join(&name);
        for n in 1..100u32 {
            if !out.exists() {
                break;
            }
            let stem = name.trim_end_matches(".mp4");
            name = format!("{stem}-{n}.mp4");
            out = PathBuf::from(&self.out_dir).join(&name);
        }
        // F5 device handoff: the warm capture the GUI already opened
        // for this exact device (preview OR background warm-open since
        // the webcam toggle flipped on) moves into the session —
        // PREPARING then sees camera frames immediately instead of
        // paying a second ~19 s USB negotiate. A dead feed or a
        // device-id mismatch is NOT adopted (the session does the
        // normal fresh open). preview_tex survives either way: the
        // floating preview keeps the last frame as a static image
        // while the session owns the feed.
        let cam_id = self
            .cam_devices
            .get(self.cam_sel)
            .map(|d| d.id.clone())
            .unwrap_or_default();
        let warm_cam: Option<Arc<CameraCapture>> = if self.cam_enabled {
            self.preview_cam.clone().filter(|c| {
                !c.dead() && c.device_id() == (!cam_id.is_empty()).then_some(cam_id.as_str())
            })
        } else {
            None
        };
        // When the session adopts the warm feed the GUI keeps an Arc
        // clone of the SAME CameraCapture — one device open, and
        // latest() feeds both the encoder's overlay and the floating
        // preview (which stays live during recording, pinned to the
        // saved overlay position). Not adopted (dead / wrong device) →
        // the stale feed is dropped so post-session polls reopen.
        self.preview_cam = warm_cam.clone();
        let cfg = SessionConfig {
            profile: prof,
            output: out.clone(),
            monitor: self.monitors.get(self.mon_sel).map(|m| m.device.clone()),
            window: (self.mode == Mode::Window)
                .then(|| self.windows.get(self.win_sel).map(|w| w.hwnd))
                .flatten(),
            region: if self.mode == Mode::Region {
                let v: Vec<u32> = self
                    .region
                    .iter()
                    .filter_map(|s| s.trim().parse().ok())
                    .collect();
                (v.len() == 4 && v[2] > 0 && v[3] > 0).then(|| (v[0], v[1], v[2], v[3]))
            } else {
                None
            },
            fault: recorder_core::Fault::None,
            metrics_csv: None,
            audio_mic: self.mic_enabled.then(|| {
                self.mic_devices
                    .get(self.mic_sel)
                    .map(|d| d.id.clone())
                    .unwrap_or_default()
            }),
            audio_system: self.sys_enabled,
            audio_system_device: self.sys_enabled.then(|| {
                self.sys_devices
                    .get(self.sys_sel)
                    .map(|d| d.id.clone())
                    .unwrap_or_default()
            }),
            audio_mic_volume: self.mic_volume,
            audio_system_volume: self.sys_volume,
            audio_mic2: self.mic2_enabled.then(|| {
                self.mic_devices
                    .get(self.mic2_sel)
                    .map(|d| d.id.clone())
                    .unwrap_or_default()
            }),
            audio_mic2_volume: self.mic2_volume,
            camera: self.cam_enabled.then(|| {
                self.cam_devices
                    .get(self.cam_sel)
                    .map(|d| d.id.clone())
                    .unwrap_or_default()
            }),
            camera_warm: warm_cam,
            camera_overlay: if self.cam_enabled {
                let mut ov = self.camera_overlay_cfg();
                if ov.position == CameraPosition::Custom {
                    // Free position — reject the start on invalid rect
                    // (explicit status, no silent clamp).
                    match self.custom_cam_rect(prof.width, prof.height) {
                        Ok(r) => ov.custom = Some(r),
                        Err(e) => {
                            self.set_status(
                                t(self.lang, "status_bad_cam_rect").replace("{}", &e.to_string()),
                                true,
                            );
                            return;
                        }
                    }
                }
                ov
            } else {
                CameraOverlayConfig::default()
            },
            countdown_secs: self.countdown_txt.trim().parse::<u32>().unwrap_or(0),
            show_cursor: self.show_cursor,
        };
        self.preview_open_rx = None;
        let extras = match self.build_extras() {
            Ok(x) => x,
            Err(e) => {
                self.set_status(
                    t(self.lang, "status_bad_brand").replace("{}", &e.to_string()),
                    true,
                );
                return;
            }
        };
        match Session::start_with(cfg, extras) {
            Ok(s) => {
                self.session = Some(s);
                self.session_out = Some(out.clone());
                self.last_session_state = None;
                // Re-arm auto-complete for the new segment — the
                // after-action fired on the previous session's
                // terminal state must not leak into this one.
                self.ac_fired = false;
                // Log the ARMED auto-complete config — the UI text is
                // read live at poll time, so this is the only record
                // of which limit a given segment ran under.
                if self.ac_enabled {
                    let (mode, lim) = if self.ac_mode_sel == 1 {
                        ("size", format!("{} MB", self.ac_size_txt.trim()))
                    } else {
                        ("time", format!("{} min", self.ac_time_txt.trim()))
                    };
                    sco_log::slog!(
                        "auto-complete armed: mode={} limit={} after={}",
                        mode,
                        lim,
                        self.ac_after_sel
                    );
                }
                // Fresh session → back to the compact recording view.
                self.rec_show_settings = false;
                self.rec_unix = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                self.last_report = None;
                self.set_status(
                    t(self.lang, "status_recording").replace("{}", &out.display().to_string()),
                    false,
                );
            }
            Err(e) => self.set_status(
                t(self.lang, "status_error").replace("{}", &e.to_string()),
                true,
            ),
        }
    }

    fn toggle_start_stop(&mut self) {
        if let Some(s) = &self.session {
            s.stop();
            self.set_status(t(self.lang, "status_stopping"), false);
        } else {
            self.start_recording();
        }
    }

    fn toggle_pause_resume(&mut self) {
        if let Some(s) = &self.session {
            if s.is_paused() {
                if s.resume() {
                    self.set_status(t(self.lang, "status_resumed"), false);
                }
            } else if s.pause() {
                self.set_status(t(self.lang, "status_paused"), false);
            }
        }
    }

    /// Tray "Exit" (or any explicit quit): stop an active session
    /// first so the mp4 finalizes, then close once it's done.
    fn request_quit(&mut self, ctx: &egui::Context, src: &str) {
        // Quit paths were previously unlogged — a clean tray/toolbar
        // exit looked identical to a silent crash in the file log.
        sco_log::slog!(
            "quit requested: src={} session_active={}",
            src,
            self.session.is_some()
        );
        self.force_quit = true;
        if let Some(s) = self.session.clone() {
            s.stop();
            self.quit_after_stop = true;
            // If the window is hidden egui may sleep — a watcher
            // guarantees a repaint when the worker joins.
            let ctx2 = ctx.clone();
            std::thread::spawn(move || {
                s.wait();
                ctx2.request_repaint();
            });
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn poll_session(&mut self, ctx: &egui::Context) {
        if let Some(s) = self.session.clone() {
            let st = s.state();
            let prev = self.last_session_state;
            match st {
                State::Recording | State::Paused => {
                    // Auto-complete limit check — RECORDING only. While
                    // PAUSED the media clock and the encoder are both
                    // frozen, so neither limit can legitimately
                    // progress; PREPARING (incl. countdown) never
                    // reaches this arm.
                    if matches!(st, State::Recording) {
                        self.poll_auto_complete(&s);
                    }
                    // First live tick (PREPARING → RECORDING edge):
                    // hand the status line back — the gate's "Đang
                    // khởi tạo thiết bị…" otherwise sits above the
                    // running timer for the whole session. Pause↔
                    // Resume flips are already announced by the
                    // toggle handler, so only refresh when the PREV
                    // state was not already a live one.
                    if !matches!(prev, Some(State::Recording | State::Paused)) {
                        let out = self
                            .session_out
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        self.set_status(
                            t(self.lang, "status_recording").replace("{}", &out),
                            false,
                        );
                        // F5 auto-hide (default ON): once the session is
                        // ACTUALLY recording, the settings window goes to
                        // the tray — same path as close-to-tray
                        // (Visible(false) + the hidden-root WM_PAINT pump
                        // keeps toolbar/tray events flowing). Done on the
                        // edge, not at Start, so PREPARING progress and
                        // gate errors stay visible.
                        if self.hide_on_record {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                            self.root_hidden.store(true, Ordering::Relaxed);
                        }
                    }
                    ctx.request_repaint_after(Duration::from_millis(250))
                }
                State::Preparing => {
                    // PREPARING covers device init too — a slow camera
                    // negotiation (seconds) must be visible as
                    // "preparing", NOT masquerade as recording time.
                    if let Some(rem) = s.countdown_remaining() {
                        self.set_status(
                            t(self.lang, "status_countdown").replace("{}", &rem.to_string()),
                            false,
                        );
                    } else {
                        self.set_status(t(self.lang, "status_preparing"), false);
                    }
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                State::Idle | State::Stopping | State::Finalizing => {
                    // Same edge-refresh on the way out: a toolbar Stop
                    // (no toggle handler) must not leave "Recording →"
                    // sitting above the saving face.
                    if matches!(st, State::Stopping | State::Finalizing)
                        && !matches!(prev, Some(State::Stopping | State::Finalizing))
                    {
                        self.set_status(t(self.lang, "status_saving"), false);
                    }
                    ctx.request_repaint_after(Duration::from_millis(250));
                }
                _ => {
                    let rep = s.wait();
                    let ok = rep.error.is_none()
                        && rep.final_state == State::Completed
                        && rep.duration_gate_pass;
                    let short = rep
                        .error
                        .clone()
                        .unwrap_or_else(|| rep.final_state.name().to_string());
                    push_history(
                        &mut self.history,
                        HistoryEntry {
                            path: rep.output_path.to_string_lossy().into_owned(),
                            unix_secs: self.rec_unix,
                            duration_ms: rep.output_media_duration_ms,
                            profile: rep.profile_name.clone(),
                            ok,
                            status: short.clone(),
                        },
                    );
                    // Flush history immediately — the debounce is for
                    // interactive edits; a finished recording must not
                    // be lost on a fast exit.
                    self.last_saved = {
                        let snap = self.snapshot();
                        snap.save(&self.settings_path);
                        snap
                    };
                    self.set_status(
                        t(self.lang, "status_done")
                            .replacen("{}", rep.final_state.name(), 1)
                            .replacen("{}", rep.error.as_deref().unwrap_or("done"), 1)
                            .replacen("{}", &rep.mp4_samples.to_string(), 1)
                            .replacen("{}", &rep.output_media_duration_ms.to_string(), 1),
                        rep.error.is_some(),
                    );
                    self.last_report = Some(rep);
                    self.session = None;
                    self.session_out = None;
                    self.windows = enumerate_windows();
                    // Drop the last Arc BEFORE a rollover restart —
                    // Session::drop is what clears the engine's
                    // one-session-per-process guard (SESSION_ACTIVE);
                    // while `s` is alive Session::start_with would
                    // reject the new session as "another session is
                    // active".
                    drop(s);
                    // Auto-complete after-action — exactly once per
                    // issued limit-stop (ac_fired). An explicit quit
                    // (tray Exit / Stop&exit) always wins over a
                    // rollover restart.
                    let ac_fired = std::mem::take(&mut self.ac_fired);
                    if self.quit_after_stop {
                        self.quit_after_stop = false;
                        sco_log::slog!("quit: session drained — closing now");
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else if ac_fired && self.ac_after_sel == 0 {
                        // Rollover into a NEW file: same session config,
                        // fresh timestamped name (rec-A.mp4, rec-B.mp4).
                        self.start_recording();
                    }
                }
            }
            // Edge baseline for the status-line refresh — a None
            // session resets it via the else below.
            if self.session.is_some() {
                self.last_session_state = Some(st);
            }
        } else {
            self.last_session_state = None;
        }
    }

    /// Bandicam-style auto-complete — called from `poll_session` ONLY
    /// while the session is in RECORDING. Stops the session once the
    /// armed limit is reached; `ac_fired` then runs the after-action
    /// exactly once on the terminal state (see poll_session). Runs at
    /// the 250 ms repaint cadence, so the real stop lands within
    /// ~0.3 s of the threshold. Rollover is GUI-level stop/start —
    /// segments are separate mp4s with a ~1-2 s gap (finalize +
    /// PREPARING), NOT engine-seamless.
    fn poll_auto_complete(&mut self, s: &Arc<Session>) {
        if !self.ac_enabled || self.ac_fired {
            return;
        }
        let hit = match self.ac_mode_sel {
            // By time — the engine media clock, same source the timer
            // shows: pauses and PREPARING device init never count.
            0 => {
                let lim = self.ac_time_txt.trim().parse::<u64>().unwrap_or(0);
                lim > 0 && s.recording_ms() >= lim.saturating_mul(60_000)
            }
            // By size — live `<stem>.part.mp4` byte count (the mic2
            // .m4a is not counted — documented in the Output note).
            1 => {
                let lim = self.ac_size_txt.trim().parse::<u64>().unwrap_or(0);
                lim > 0
                    && self
                        .part_mp4_size()
                        .is_some_and(|b| b >= lim.saturating_mul(1024 * 1024))
            }
            _ => false,
        };
        if !hit {
            return;
        }
        self.ac_fired = true;
        if self.ac_after_sel == 2 {
            // Stop & exit — reuse the tray-Exit drain path: the
            // terminal-state handler closes the app only AFTER the
            // worker joins (the mp4 still finalizes first).
            self.force_quit = true;
            self.quit_after_stop = true;
        }
        s.stop();
        sco_log::slog!(
            "auto-complete: limit reached — stopping segment {}",
            self.session_out
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
        self.set_status(t(self.lang, "status_ac_fired"), false);
    }

    /// Byte size of the live session's `<stem>.part.mp4` — the file
    /// the encoder is writing before the publish rename.
    fn part_mp4_size(&self) -> Option<u64> {
        let out = self.session_out.as_ref()?;
        let stem = out.file_stem()?.to_str()?;
        let part = out.with_file_name(format!("{stem}.part.mp4"));
        std::fs::metadata(part).ok().map(|m| m.len())
    }

    /// Map the engine/session state onto the tray's visual states.
    /// After a failed run the Error badge stays until the next session
    /// — a persistent "last recording failed" signal.
    fn tray_visual(&self) -> TrayVisual {
        visual_for(
            self.session.as_ref().map(|s| s.state()),
            self.last_report.as_ref().is_some_and(|r| r.error.is_some()),
        )
    }

    /// Sync tray icon, tooltip and localized menu labels with app state.
    fn sync_tray(&mut self) {
        // Menu labels only depend on language — push once per change.
        if self.last_menu_lang != Some(self.lang) {
            self.tray.set_menu(MenuLabels {
                open: t(self.lang, "tray_open").into(),
                start: t(self.lang, "tray_start").into(),
                pause: t(self.lang, "tray_pause").into(),
                resume: t(self.lang, "tray_resume").into(),
                stop: t(self.lang, "tray_stop").into(),
                toggle_preview: t(self.lang, "tray_toggle_preview").into(),
                toggle_mic: t(self.lang, "tray_toggle_mic").into(),
                open_output: t(self.lang, "tray_open_output").into(),
                settings: t(self.lang, "tray_settings").into(),
                about: t(self.lang, "tray_about").into(),
                exit: t(self.lang, "tray_exit").into(),
            });
            self.last_menu_lang = Some(self.lang);
        }
        // Badge icon + menu enablement/checkmarks.
        let st = TrayState {
            visual: self.tray_visual(),
            cam_preview: self.cam_preview,
            mic_enabled: self.mic_enabled,
        };
        if st != self.last_tray_state {
            self.tray.set_state(st);
            self.last_tray_state = st;
        }
        // Tooltip reflects the same visual state (timer where relevant).
        let visual = st.visual;
        let tip = match visual {
            TrayVisual::Recording | TrayVisual::Paused => {
                let sec = self.active_secs();
                let key = if visual == TrayVisual::Paused {
                    "tray_tip_paused"
                } else {
                    "tray_tip_rec"
                };
                t(self.lang, key)
                    .replacen("{:02}", &format!("{:02}", sec / 60), 1)
                    .replacen("{:02}", &format!("{:02}", sec % 60), 1)
            }
            TrayVisual::Preparing => t(self.lang, "tray_tip_preparing").into(),
            TrayVisual::Finalizing => t(self.lang, "tray_tip_finalizing").into(),
            TrayVisual::Error => t(self.lang, "tray_tip_error").into(),
            TrayVisual::Ready => t(self.lang, "tray_tip_idle").into(),
        };
        if tip != self.last_tip {
            self.tray.set_tooltip(tip.clone());
            self.last_tip = tip;
        }
    }

    /// Seconds shown on timers/tray — the ENGINE media clock, not the
    /// wall time since Start. PREPARING (device init — can be seconds
    /// for a slow USB camera) and STOPPING/FINALIZING never count as
    /// recorded time; the value freezes at the true media duration
    /// once capture ends. Fixes the "recorded 20s, file is 12s"
    /// discrepancy (the 8 s gap was device-init wall time shown as
    /// recording time on the toolbar).
    fn active_secs(&self) -> u64 {
        match &self.session {
            Some(s) => s.recording_ms() / 1000,
            None => 0,
        }
    }

    /// Camera warm/preview pump — keeps a low-res `CameraCapture` alive
    /// while `cam_enabled && !recording` (the feed is the WARM capture:
    /// the device opens in the background the moment the webcam toggle
    /// flips on, so a later Start can adopt it instantly instead of
    /// paying the ~19 s negotiate inside PREPARING). While the preview
    /// toggle is on the newest frame also lands in `preview_tex`
    /// (fresh-frame repaint + ~30fps poll ceiling — near-realtime).
    /// The MF device open runs on a worker (init can take
    /// seconds on slow USB cameras); the result arrives over
    /// `preview_open_rx`.
    fn poll_camera_preview(&mut self, ctx: &egui::Context) {
        let want_dev = self
            .cam_devices
            .get(self.cam_sel)
            .map(|d| d.id.clone())
            .unwrap_or_default();
        // Texture consumers decide the hidden-pump cadence UP FRONT —
        // every early return below has already published the flag.
        // While the root sits in the tray a live preview needs ~30Hz
        // WM_PAINTs; otherwise the 10Hz housekeeping rate would make
        // the floating preview visibly laggy (owner report).
        let want_tex = self.cam_preview
            || self.section == Section::Webcam
            || (self.session.is_some() && self.cam_enabled && !self.preview_rec_dismissed);
        self.root_hidden_fast.store(want_tex, Ordering::Relaxed);
        // The feed stays alive while a session is live ONLY when it is
        // the session-shared one (start_recording kept an Arc clone of
        // the adopted warm capture — the preview then keeps updating
        // from latest() with no second device open). A recording with
        // an un-adopted feed (dead / device mismatch → session opened
        // its own) still drops it — never a second device open.
        let want_active =
            self.cam_enabled && (self.session.is_none() || self.preview_cam.is_some());
        if !want_active || self.preview_dev != want_dev {
            // Toggled off, recording started without handoff, camera
            // off, or device changed — Drop joins the reader thread;
            // dropping the open-rx frees the worker's result when it
            // lands. The texture survives a recording pause (static
            // frame shown); a device change clears it (wrong camera =
            // stale image).
            self.preview_cam = None;
            self.preview_open_rx = None;
            self.preview_frame_seq = 0;
            self.preview_lag = None;
            if self.preview_dev != want_dev {
                self.preview_tex = None;
            }
            self.preview_err = None;
            self.preview_dev.clear();
            if !want_active {
                return;
            }
            self.preview_dev = want_dev.clone();
        }
        if self.preview_cam.is_none() && self.preview_err.is_none() {
            let res = self.preview_open_rx.as_ref().map(|rx| rx.try_recv());
            match res {
                Some(Ok(Ok(cap))) => {
                    self.preview_cam = Some(Arc::new(cap));
                    self.preview_open_rx = None;
                }
                Some(Ok(Err(e))) => {
                    self.preview_err = Some(e);
                    self.preview_open_rx = None;
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.preview_err = Some("camera init thread died".into());
                    self.preview_open_rx = None;
                }
                Some(Err(mpsc::TryRecvError::Empty)) => {}
                None => {
                    let (tx, rx) = mpsc::channel();
                    self.preview_open_rx = Some(rx);
                    let dev = (!want_dev.is_empty()).then_some(want_dev.clone());
                    std::thread::spawn(move || {
                        // Preview size hint — ranks the native
                        // media-type pick; delivered frames keep the
                        // camera's own dims (native negotiate is what
                        // keeps slow USB opens near-instant).
                        let _ = tx.send(CameraCapture::new(dev.as_deref(), 320, 240));
                    });
                }
            }
            // Poll the handshake without stalling the UI.
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        // Async init: the feed returns Pending then either streams or
        // dies — a Dead feed surfaces its init error the same way the
        // old synchronous open did (preview is best-effort, not modal).
        if let Some(cap) = &self.preview_cam {
            if cap.dead() && self.preview_err.is_none() {
                self.preview_err = Some(
                    cap.init_error()
                        .unwrap_or_else(|| "camera unavailable".into()),
                );
                self.preview_cam = None;
            }
        }
        // Texture updates only matter when something draws them —
        // the floating preview (idle toggle OR the auto-shown
        // recording-time placement), or the webcam section's canvas.
        // The warm feed itself needs no UI cadence.
        if !want_tex {
            return;
        }
        if let Some(cap) = &self.preview_cam {
            if let Some(f) = cap.latest() {
                let size = [f.w as usize, f.h as usize];
                let seq = cap.frames();
                // Upload only a NEW frame — the same sample re-read is
                // a wasted texture upload, and `frames()` is the feed's
                // publish counter.
                if f.data.len() == size[0] * size[1] * 4 && seq != self.preview_frame_seq {
                    self.preview_frame_seq = seq;
                    // Real capture→display latency: the frame carries
                    // the Instant the reader delivered it (same
                    // monotonic clock, same process).
                    self.preview_lag
                        .get_or_insert_with(PreviewLag::default)
                        .note(f.captured_at.elapsed(), seq);
                    let img = bgra_to_color_image(&f);
                    match &mut self.preview_tex {
                        Some(tex) if tex.size() == size => {
                            tex.set(img, egui::TextureOptions::LINEAR)
                        }
                        slot => {
                            *slot = Some(ctx.load_texture(
                                "cam_preview",
                                img,
                                egui::TextureOptions::LINEAR,
                            ))
                        }
                    }
                    // A new frame just landed — paint it NOW instead of
                    // waiting out the poll interval; this locks the
                    // preview cadence to the camera's own rate.
                    ctx.request_repaint();
                }
            }
            // Poll the feed at a ~30fps ceiling — the fresh-frame
            // repaint above is the low-latency path; this catches the
            // first frame after an idle gap and Pending polls.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    /// PiP preview canvas: a scaled-down OUTPUT frame (320pt wide,
    /// profile aspect) with the camera overlay at its true relative
    /// position/size/shape — the same `CameraOverlayConfig::resolve`
    /// math the encoder runs. Dragging the canvas moves the overlay
    /// and switches the position to Custom.
    fn draw_cam_preview(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.preview_err {
            ui.colored_label(
                egui::Color32::LIGHT_RED,
                t(self.lang, "cam_preview_err").replace("{}", e),
            );
        }
        let (out_w, out_h) = self
            .build_profile()
            .map(|p| (p.width, p.height))
            .unwrap_or((960, 540));
        const CANVAS_W: f32 = 320.0;
        let canvas_h = (CANVAS_W * out_h as f32 / out_w.max(1) as f32).max(1.0);
        let (resp, painter) =
            ui.allocate_painter(egui::vec2(CANVAS_W, canvas_h), egui::Sense::drag());
        let out_rect = resp.rect;
        painter.rect_filled(out_rect, 2u8, egui::Color32::from_gray(20));
        painter.rect_stroke(
            out_rect,
            2u8,
            egui::Stroke::new(1.0f32, egui::Color32::GRAY),
            egui::StrokeKind::Inside,
        );
        painter.text(
            out_rect.left_top() + egui::vec2(4.0, 2.0),
            egui::Align2::LEFT_TOP,
            format!("{} {}×{}", t(self.lang, "cam_preview_out"), out_w, out_h),
            egui::FontId::proportional(10.0),
            egui::Color32::GRAY,
        );
        if self.session.is_some() {
            painter.text(
                out_rect.center(),
                egui::Align2::CENTER_CENTER,
                t(self.lang, "cam_preview_rec"),
                egui::FontId::proportional(12.0),
                egui::Color32::LIGHT_GRAY,
            );
        }
        let cfg = self.camera_overlay_cfg();
        let src_dims = self
            .preview_tex
            .as_ref()
            .map(|tex| (tex.size()[0] as u32, tex.size()[1] as u32))
            .unwrap_or((4, 3));
        let (x, y, w, h) = cfg.resolve(out_w, out_h, src_dims.0, src_dims.1);
        // Custom position still validates the typed fields (explicit
        // error text, no silent clamp on START); the canvas itself
        // draws the clamped resolve result.
        let invalid =
            self.cam_pos_sel == CAM_POS_CUSTOM && self.custom_cam_rect(out_w, out_h).is_err();
        if invalid {
            painter.text(
                out_rect.center(),
                egui::Align2::CENTER_CENTER,
                self.custom_cam_rect(out_w, out_h).err().unwrap_or_default(),
                egui::FontId::proportional(11.0),
                egui::Color32::LIGHT_RED,
            );
            return;
        }
        let s = CANVAS_W / out_w.max(1) as f32;
        let pip = egui::Rect::from_min_size(
            out_rect.min + egui::vec2(x as f32 * s, y as f32 * s),
            egui::vec2(w as f32 * s, h as f32 * s),
        );
        // Drag anywhere on the canvas → free-position the overlay
        // (switches the picker to Custom).
        if resp.drag_started() {
            self.canvas_drag = Some((x as f32, y as f32));
        }
        if resp.dragged() {
            if let Some((x0, y0)) = self.canvas_drag {
                let d = resp.drag_delta();
                let nx = (x0 + d.x / s)
                    .round()
                    .clamp(0.0, out_w.saturating_sub(w) as f32);
                let ny = (y0 + d.y / s)
                    .round()
                    .clamp(0.0, out_h.saturating_sub(h) as f32);
                self.cam_pos_sel = CAM_POS_CUSTOM;
                self.cam_rect = [
                    (nx as u32).to_string(),
                    (ny as u32).to_string(),
                    w.to_string(),
                    h.to_string(),
                ];
            }
        } else {
            self.canvas_drag = None;
        }
        paint_cam_overlay(
            &painter,
            pip,
            self.preview_tex.as_ref(),
            &cfg,
            src_dims,
            s,
            true,
        );
        // "Opening" covers both the spawn handshake AND the feed's
        // Pending state — slow USB devices can negotiate for many
        // seconds before the first frame (async init contract).
        let cam_opening = self.preview_open_rx.is_some()
            || self
                .preview_cam
                .as_ref()
                .is_some_and(|c| c.pending() || (c.alive() && c.frames() == 0));
        if cam_opening && self.session.is_none() && self.preview_tex.is_none() {
            painter.text(
                out_rect.center(),
                egui::Align2::CENTER_CENTER,
                t(self.lang, "cam_preview_opening"),
                egui::FontId::proportional(12.0),
                egui::Color32::LIGHT_GRAY,
            );
        }
    }

    /// 3×3 visual position grid + Custom — each tile is a mini output
    /// frame with the PiP marker at its anchor.
    fn camera_pos_grid(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            egui::Grid::new("cam_pos_grid")
                .spacing([4.0, 4.0])
                .show(ui, |ui| {
                    for row in 0..3 {
                        for col in 0..3 {
                            let idx = row * 3 + col;
                            let sel = self.cam_pos_sel == idx;
                            let (rect, resp) = ui
                                .allocate_exact_size(egui::vec2(40.0, 26.0), egui::Sense::click());
                            let p = ui.painter();
                            p.rect_filled(
                                rect,
                                4u8,
                                if sel {
                                    egui::Color32::from_rgb(50, 90, 150)
                                } else {
                                    egui::Color32::from_gray(32)
                                },
                            );
                            // Mini PiP marker at the anchor position.
                            let inner = rect.shrink(4.0);
                            let mw = inner.width() * 0.32;
                            let mh = inner.height() * 0.42;
                            let px = match col {
                                0 => inner.left(),
                                1 => inner.center().x - mw / 2.0,
                                _ => inner.right() - mw,
                            };
                            let py = match row {
                                0 => inner.top(),
                                1 => inner.center().y - mh / 2.0,
                                _ => inner.bottom() - mh,
                            };
                            p.rect_filled(
                                egui::Rect::from_min_size(egui::pos2(px, py), egui::vec2(mw, mh)),
                                2u8,
                                if sel {
                                    egui::Color32::WHITE
                                } else {
                                    egui::Color32::from_gray(150)
                                },
                            );
                            let resp = resp.on_hover_text(t(self.lang, CAM_POS_LABELS[idx]));
                            if resp.clicked() {
                                self.cam_pos_sel = idx;
                            }
                        }
                        ui.end_row();
                    }
                });
            ui.vertical(|ui| {
                ui.selectable_value(
                    &mut self.cam_pos_sel,
                    CAM_POS_CUSTOM,
                    t(self.lang, "pos_custom"),
                );
                ui.small(t(self.lang, "cam_drag_hint"));
            });
        });
    }

    /// Floating live preview viewport — an independent egui window
    /// showing the webcam EXACTLY as the overlay composites it (shape,
    /// border, mirror, center-crop). Dragging maps the window to a
    /// Custom overlay position; resizing maps to size %.
    ///
    /// While a session is live the window is PINNED to the saved
    /// overlay rect mapped to screen px — the owner sees the PiP
    /// exactly where it lands in the video. The feed keeps updating
    /// from the session-shared CameraCapture (Arc clone — never a
    /// second device open). The pinned placement is DISPLAY-ONLY: the
    /// user's dragged position is stashed at the record edge and
    /// restored on stop, and drag/resize→settings mapping is
    /// suppressed for the duration. The window is marked
    /// WDA_EXCLUDEFROMCAPTURE so captures can't see it (see
    /// KNOWN_ISSUES caveat for the window-capture edge).
    fn show_cam_preview_window(&mut self, ctx: &egui::Context) {
        // Live states only — Stopping/Finalizing/Completed/Error still
        // keep `self.session` alive for tens of seconds while the
        // encoder drains and the mp4 validates (46 s seen on a 1.1 GB
        // segment), which left a frozen preview on screen that whole
        // time. The camera feed is already dead at STOPPING, so the
        // preview closes the moment the session leaves a live state.
        let session_live = self.session.as_ref().is_some_and(|s| {
            matches!(
                s.state(),
                State::Preparing | State::Recording | State::Paused
            )
        });
        // Session-edge bookkeeping — entering a session stashes the
        // user placement + clears the per-session dismiss; leaving
        // one queues the restore for the next shown frame.
        if session_live != self.preview_rec_seen {
            if session_live {
                self.preview_pre_rec_pos = self.preview_vp_pos;
                self.preview_rec_dismissed = false;
            } else {
                self.preview_restore_pos = self.preview_pre_rec_pos.take();
            }
            self.preview_rec_seen = session_live;
            self.preview_pinned = None;
        }
        // Pinned = session live + camera enabled + not dismissed for
        // this session. The idle `cam_preview` toggle only governs
        // the out-of-recording preview; during recording the PiP
        // placement preview shows regardless.
        let pinned = session_live && self.cam_enabled && !self.preview_rec_dismissed;
        if !(self.cam_enabled && (self.cam_preview || pinned)) {
            self.preview_vp_init = false;
            self.preview_vp_pos = None;
            self.preview_vp_inner_w = None;
            self.preview_vp_cmd_w = None;
            self.preview_exclude_ok = false;
            self.preview_exclude_tries = 0;
            self.preview_hwnd = None;
            self.preview_rgn_key = None;
            self.preview_restore_pos = None;
            self.preview_pinned = None;
            return;
        }
        // Track the preview HWND: a recreated viewport gets a NEW
        // handle, which loses BOTH the capture-exclusion flag and the
        // shape clip — the latches must reset so they re-apply.
        let hwnd = find_own_window(CAM_PREVIEW_TITLE);
        if hwnd != self.preview_hwnd {
            self.preview_hwnd = hwnd;
            self.preview_exclude_ok = false;
            self.preview_exclude_tries = 0;
            self.preview_rgn_key = None;
        }
        // Exclude the preview HWND from captures — retried until the
        // OS window exists (first frames) or the call keeps failing
        // (~5s of frames), then we give up and document the caveat.
        if !self.preview_exclude_ok {
            self.preview_exclude_tries += 1;
            let applied = hwnd.map(exclude_hwnd_from_capture).unwrap_or(false);
            if applied || self.preview_exclude_tries > 300 {
                self.preview_exclude_ok = true;
            }
        }
        let (out_w, out_h) = self
            .build_profile()
            .map(|p| (p.width, p.height))
            .unwrap_or((960, 540));
        let cfg = self.camera_overlay_cfg();
        let src_dims = self
            .preview_tex
            .as_ref()
            .map(|tex| (tex.size()[0] as u32, tex.size()[1] as u32))
            .unwrap_or((4, 3));
        let orect = cfg.resolve(out_w, out_h, src_dims.0, src_dims.1);
        // Which monitor the overlay lands on: the CAPTURED monitor
        // while recording monitor-mode (the PiP lands there), else
        // primary — same convention as the first-show placement.
        let mon = (if session_live && self.mode == Mode::Monitor {
            self.monitors.get(self.mon_sel)
        } else {
            None
        })
        .or_else(|| self.monitors.iter().find(|m| m.primary))
        .or(self.monitors.first());
        let ppp = ctx.pixels_per_point().max(0.25);
        // The window shows the overlay at MONITOR scale — i.e. exactly
        // the size it will occupy in the recording when the output
        // covers that monitor.
        let (iw_pt, ih_pt) = mon
            .map(|m| {
                let sx = m.width() as f32 / out_w.max(1) as f32;
                let sy = m.height() as f32 / out_h.max(1) as f32;
                (
                    (orect.2 as f32 * sx / ppp).max(60.0),
                    (orect.3 as f32 * sy / ppp).max(60.0),
                )
            })
            .unwrap_or((240.0, 240.0));
        // Frameless + fully transparent viewport (owner request): no
        // OS chrome, no window background — only the camera overlay
        // shape itself paints. Drag-to-move works on the image; the
        // pin/close controls appear on hover only. Same decorations-
        // off + transparent pattern as the REC toolbar. The title is
        // kept — the WDA_EXCLUDEFROMCAPTURE scan finds the HWND by it.
        let mut builder = egui::ViewportBuilder::default()
            .with_title(CAM_PREVIEW_TITLE)
            .with_min_inner_size([40.0, 40.0])
            .with_resizable(true)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false);
        if !self.preview_vp_init {
            // First show ONLY: initial size + park the window where the
            // overlay will land on the primary monitor. inner_size is
            // re-applied by the builder patch whenever it changes, so
            // it must NOT be set on later frames — a fixed value here
            // would snap back every user resize. Later size changes
            // go through ViewportCommand::InnerSize instead.
            builder = builder.with_inner_size([iw_pt, ih_pt]);
            if let Some(m) = mon {
                let sx = m.width() as f32 / out_w.max(1) as f32;
                let sy = m.height() as f32 / out_h.max(1) as f32;
                builder = builder.with_position(egui::pos2(
                    (m.left as f32 + orect.0 as f32 * sx) / ppp,
                    (m.top as f32 + orect.1 as f32 * sy) / ppp,
                ));
            }
            self.preview_vp_init = true;
        }
        let vp_id = egui::ViewportId::from_hash_of("sco_cam_preview");
        let lang = self.lang;
        let recording = self.session.is_some();
        let tex = self.preview_tex.clone();
        let no_tex = tex.is_none();
        let aspect = egui::vec2(orect.2.max(1) as f32, orect.3.max(1) as f32);
        let out_w_px = orect.2.max(1) as f32;
        let pinned_live = pinned;
        let shape = cfg.shape;
        let (outer, inner, close_req, want_close, want_pin, drawn) =
            ctx.show_viewport_immediate(vp_id, builder, |vctx, class| {
                let mut want_close = false;
                let mut want_pin = false;
                // Returns (img rect, corner radius) in painter pts —
                // the window-region clip + chip anchors need them.
                let content = |ui: &mut egui::Ui| {
                    let rect = ui.max_rect();
                    let p = ui.painter();
                    let img = aspect_fit_rect(rect, aspect);
                    let scale = img.width() / out_w_px;
                    // Drag-to-move: the camera image itself is the drag
                    // handle (frameless — no title bar to grab). The
                    // recording-time pinned placement ignores user
                    // drag entirely (display-only, never persisted).
                    if !pinned_live {
                        let resp =
                            ui.interact(img, egui::Id::new("cam_preview_img"), egui::Sense::drag());
                        if resp.drag_started_by(egui::PointerButton::Primary) {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                    }
                    paint_cam_overlay(p, img, tex.as_ref(), &cfg, src_dims, scale, true);
                    // Live feed during recording (session-shared capture)
                    // — the note only remains as the "no frame" case.
                    if recording && no_tex {
                        p.rect_filled(img, 0.0, egui::Color32::from_black_alpha(120));
                        p.text(
                            img.center(),
                            egui::Align2::CENTER_CENTER,
                            t(lang, "cam_preview_rec"),
                            egui::FontId::proportional(12.0),
                            egui::Color32::WHITE,
                        );
                    }
                    (img, overlay_corner_pt(img, &cfg, scale))
                };
                let mut drawn = None;
                match class {
                    egui::ViewportClass::Embedded => {
                        egui::Window::new(t(lang, "cam_preview_title")).show(vctx, |ui| {
                            content(ui);
                        });
                    }
                    _ => {
                        // Transparent frame — the OS window itself is
                        // invisible; only painted pixels show.
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(vctx, |ui| {
                                let (img, corner) = content(ui);
                                drawn = Some((img, corner, vctx.pixels_per_point()));
                                // Hover chrome: [pin][✕] top-right +
                                // a resize grip bottom-right — hidden
                                // whenever the pointer leaves the
                                // window (auto-hide on mouse-leave).
                                if !ui.rect_contains_pointer(ui.max_rect()) {
                                    return;
                                }
                                const CHIP: f32 = 16.0;
                                // The OS window is clipped to the
                                // painted shape (SetWindowRgn) — chips
                                // anchored at the raw corner of a
                                // curved shape sit OUTSIDE the region
                                // (invisible + unclickable). The
                                // corner-square inset radius*(1-1/√2)
                                // lands them inside the curve; for a
                                // plain rectangle corner=0 → unchanged.
                                let safe =
                                    img.shrink(corner * (1.0 - std::f32::consts::FRAC_1_SQRT_2));
                                let close = egui::Rect::from_min_size(
                                    safe.right_top() + egui::vec2(-CHIP - 2.0, 2.0),
                                    egui::vec2(CHIP, CHIP),
                                );
                                let pin = close.translate(egui::vec2(-CHIP - 3.0, 0.0));
                                let close_r = ui.interact(
                                    close,
                                    egui::Id::new("cam_preview_close"),
                                    egui::Sense::click(),
                                );
                                let pin_r = ui.interact(
                                    pin,
                                    egui::Id::new("cam_preview_pin"),
                                    egui::Sense::click(),
                                );
                                let p = ui.painter();
                                for (r, resp) in [(pin, &pin_r), (close, &close_r)] {
                                    p.rect_filled(
                                        r,
                                        4u8,
                                        if resp.hovered() {
                                            egui::Color32::from_black_alpha(220)
                                        } else {
                                            egui::Color32::from_black_alpha(150)
                                        },
                                    );
                                    p.rect_stroke(
                                        r,
                                        4u8,
                                        egui::Stroke::new(
                                            1.0f32,
                                            egui::Color32::from_white_alpha(90),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                // Pin glyph: head + stem (thumbtack).
                                let pc = pin.center();
                                let fg = |r: &egui::Response| {
                                    if r.hovered() {
                                        egui::Color32::WHITE
                                    } else {
                                        egui::Color32::from_white_alpha(210)
                                    }
                                };
                                p.circle_filled(pc + egui::vec2(0.0, -3.0), 2.8, fg(&pin_r));
                                p.line_segment(
                                    [pc + egui::vec2(0.0, -0.5), pc + egui::vec2(0.0, 5.0)],
                                    egui::Stroke::new(1.5f32, fg(&pin_r)),
                                );
                                let pin_clicked = pin_r.clicked();
                                pin_r.on_hover_text(t(lang, "pv_pin_tip"));
                                // ✕ glyph.
                                let cc = close.center();
                                p.line_segment(
                                    [cc + egui::vec2(-4.0, -4.0), cc + egui::vec2(4.0, 4.0)],
                                    egui::Stroke::new(1.5f32, fg(&close_r)),
                                );
                                p.line_segment(
                                    [cc + egui::vec2(-4.0, 4.0), cc + egui::vec2(4.0, -4.0)],
                                    egui::Stroke::new(1.5f32, fg(&close_r)),
                                );
                                let close_clicked = close_r.clicked();
                                close_r.on_hover_text(t(lang, "pv_close_tip"));
                                if close_clicked {
                                    want_close = true;
                                }
                                if pin_clicked {
                                    want_pin = true;
                                }
                                // Resize grip — painted corner notch,
                                // BeginResize hands the drag to the OS.
                                if !pinned_live {
                                    let grip = egui::Rect::from_min_size(
                                        safe.right_bottom() - egui::vec2(14.0, 14.0),
                                        egui::vec2(14.0, 14.0),
                                    );
                                    let grip_r = ui.interact(
                                        grip,
                                        egui::Id::new("cam_preview_grip"),
                                        egui::Sense::drag(),
                                    );
                                    p.add(egui::Shape::convex_polygon(
                                        vec![
                                            grip.right_bottom(),
                                            grip.left_bottom(),
                                            grip.right_top(),
                                        ],
                                        if grip_r.hovered() {
                                            egui::Color32::from_white_alpha(90)
                                        } else {
                                            egui::Color32::from_white_alpha(45)
                                        },
                                        egui::Stroke::NONE,
                                    ));
                                    if grip_r.drag_started_by(egui::PointerButton::Primary) {
                                        vctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(
                                            egui::ResizeDirection::SouthEast,
                                        ));
                                    }
                                }
                            });
                    }
                }
                (
                    vctx.input(|i| i.viewport().outer_rect),
                    vctx.input(|i| i.viewport().inner_rect),
                    vctx.input(|i| i.viewport().close_requested()),
                    want_close,
                    want_pin,
                    drawn,
                )
            });
        // --- clip the OS window to the painted shape ---
        // Transparent framebuffer alpha is NOT honored by the
        // compositor on this box (verified: blur-behind, alpha pixel
        // format and WS_EX_LAYERED all still show opaque black), so
        // the see-through is a window REGION instead — the outside
        // pixels do not exist at all, under WDA or not.
        if let (Some(hwnd), Some((img, corner_pt, vp_ppp))) = (self.preview_hwnd, drawn) {
            let px = |v: f32| (v * vp_ppp).round() as i32;
            let key = (
                px(img.min.x),
                px(img.min.y),
                px(img.max.x),
                px(img.max.y),
                px(corner_pt),
                shape as u8,
            );
            if self.preview_rgn_key != Some(key)
                && clip_preview_to_shape(hwnd, (key.0, key.1, key.2, key.3), shape, key.4)
            {
                self.preview_rgn_key = Some(key);
            }
        }
        if want_pin {
            self.preview_pin_top = !self.preview_pin_top;
            ctx.send_viewport_cmd_to(
                vp_id,
                egui::ViewportCommand::WindowLevel(if self.preview_pin_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }),
            );
        }
        // --- map window interactions back to settings ---
        if close_req || want_close {
            if session_live {
                // Recording-time placement is display-only — closing
                // hides it for THIS session only (idle setting kept).
                self.preview_rec_dismissed = true;
            } else {
                self.cam_preview = false;
            }
            return;
        }
        if pinned {
            // Pin the OS window to the mapped overlay rect. Sent only
            // when the target changes (the first camera frame refines
            // the box aspect); user drag/resize → settings mapping is
            // suppressed — the pinned geometry is never persisted.
            if let Some(m) = mon {
                let sx = m.width() as f32 / out_w.max(1) as f32;
                let sy = m.height() as f32 / out_h.max(1) as f32;
                let pos = egui::pos2(
                    (m.left as f32 + orect.0 as f32 * sx) / ppp,
                    (m.top as f32 + orect.1 as f32 * sy) / ppp,
                );
                let size = egui::vec2(iw_pt, ih_pt);
                let changed = self
                    .preview_pinned
                    .map(|(pp, ps)| (pp - pos).length_sq() > 1.0 || (ps - size).length_sq() > 1.0)
                    .unwrap_or(true);
                if changed {
                    ctx.send_viewport_cmd_to(vp_id, egui::ViewportCommand::OuterPosition(pos));
                    ctx.send_viewport_cmd_to(vp_id, egui::ViewportCommand::InnerSize(size));
                    self.preview_pinned = Some((pos, size));
                }
            }
            if let Some(or) = outer {
                self.preview_vp_pos = Some(or.min);
            }
            return;
        }
        // One-shot restore of the pre-recording window position (the
        // user's own placement — the pinned overlay spot is never
        // persisted).
        if let Some(p) = self.preview_restore_pos.take() {
            ctx.send_viewport_cmd_to(vp_id, egui::ViewportCommand::OuterPosition(p));
        }
        // User drag → Custom position on the containing monitor.
        if let Some(or) = outer {
            if let Some(prev) = self.preview_vp_pos {
                if (or.min - prev).length_sq() > 4.0 {
                    let cpx = or.center() * ppp; // screen px
                    if let Some(m) = self
                        .monitors
                        .iter()
                        .find(|m| {
                            cpx.x >= m.left as f32
                                && cpx.x < m.right as f32
                                && cpx.y >= m.top as f32
                                && cpx.y < m.bottom as f32
                        })
                        .or(mon)
                    {
                        let sx = m.width() as f32 / out_w.max(1) as f32;
                        let sy = m.height() as f32 / out_h.max(1) as f32;
                        let ox = ((or.min.x * ppp - m.left as f32) / sx).round().max(0.0) as u32;
                        let oy = ((or.min.y * ppp - m.top as f32) / sy).round().max(0.0) as u32;
                        self.cam_pos_sel = CAM_POS_CUSTOM;
                        self.cam_rect = [
                            ox.min(out_w.saturating_sub(orect.2)).to_string(),
                            oy.min(out_h.saturating_sub(orect.3)).to_string(),
                            orect.2.to_string(),
                            orect.3.to_string(),
                        ];
                    }
                }
            }
            self.preview_vp_pos = Some(or.min);
        }
        // User resize → size % (preset) or scaled custom w/h;
        // settings change → push InnerSize to the OS window. A
        // commanded size stays "in flight" until the window applies
        // it, so it is never misread as a user resize.
        if let Some(ir) = inner {
            let obs = ir.width();
            if let Some(cmd) = self.preview_vp_cmd_w {
                if (obs - cmd).abs() <= 2.0 {
                    self.preview_vp_cmd_w = None;
                    self.preview_vp_inner_w = Some(obs);
                }
            }
            let settled = self.preview_vp_cmd_w.is_none();
            let user_resized = settled
                && self
                    .preview_vp_inner_w
                    .map(|prev| (obs - prev).abs() > 2.0)
                    .unwrap_or(false);
            if user_resized {
                let overlay_w_out = mon
                    .map(|m| obs * ppp * out_w as f32 / m.width() as f32)
                    .unwrap_or(obs * ppp);
                if self.cam_pos_sel == CAM_POS_CUSTOM {
                    let factor = overlay_w_out / out_w_px;
                    let nw = overlay_w_out.round().max(1.0) as u32;
                    let nh = (orect.3 as f32 * factor).round().max(1.0) as u32;
                    self.cam_rect[2] = nw.min(out_w).to_string();
                    self.cam_rect[3] = nh.min(out_h).to_string();
                } else {
                    self.cam_size_pct =
                        ((overlay_w_out * 100.0 / out_w as f32).round() as u32).clamp(5, 90);
                }
                self.preview_vp_inner_w = Some(obs);
            } else if settled {
                self.preview_vp_inner_w = Some(obs);
                if (iw_pt - obs).abs() > 2.0 {
                    ctx.send_viewport_cmd_to(
                        vp_id,
                        egui::ViewportCommand::InnerSize(egui::vec2(iw_pt, ih_pt)),
                    );
                    self.preview_vp_cmd_w = Some(iw_pt);
                }
            }
        }
    }

    /// Live mouse-fx overlay — pushes a config to the tray pump
    /// thread, which owns a small per-pixel-alpha layered window that
    /// tracks the real cursor and rasterizes the SAME halo +
    /// click-ripple math the compositor renders into the mp4
    /// (radius/opacity/rf-alpha curve). The system cursor stays
    /// untouched — the overlay draws AROUND it — and its
    /// WS_EX_TRANSPARENT|WS_EX_LAYERED|WS_EX_NOACTIVATE styles make it
    /// fully click-through; WDA_EXCLUDEFROMCAPTURE (applied by the
    /// pump at window creation) keeps it out of the capture. The
    /// overlay only exists while a session is recording/paused AND an
    /// effect is enabled; the command is latched (sent once per flip).
    fn sync_mouse_fx_overlay(&mut self) {
        let live = self
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.state(), State::Recording | State::Paused));
        let m = &self.mouse;
        let clicks_on = m.click_left_on || m.click_right_on;
        let want = live && (m.hl_on || clicks_on);
        if want == self.fx_overlay_on {
            return;
        }
        self.fx_overlay_on = want;
        let cfg = want.then(|| {
            // Effect sizes are configured in OUTPUT px — map to screen
            // px via the captured-source→output ratio (the scale
            // component of the compositor's map_screen_to_output;
            // letterbox ignored — the overlay tracks the cursor so
            // only SIZE matters).
            let out_w = self.build_profile().map(|p| p.width).unwrap_or(960);
            let (src_w, _) = self.capture_src_dims();
            let s = src_w.max(1) as f32 / out_w.max(1) as f32;
            tray::FxCfg {
                halo: m.hl_on.then_some((
                    m.hl_rgb,
                    (m.hl_opacity.min(100) * 255 / 100) as u8,
                    m.hl_radius as f32 * s,
                )),
                clicks_on,
                click_left_rgb: m.click_left_rgb,
                click_right_rgb: m.click_right_rgb,
                ring_max_px: 30.0 * m.click_size as f32 / 100.0 * s,
                ring_stroke_px: (3.0 * s).max(1.0), // compositor uses 3px output
                ring_dur_ms: m.click_duration.clamp(100, 1000),
            }
        });
        self.tray.set_mouse_fx(cfg);
    }

    /// Default position for the floating REC toolbar — bottom-left of
    /// the primary monitor, above the taskbar.
    fn toolbar_default_pos(&self, ctx: &egui::Context) -> egui::Pos2 {
        let ppp = ctx.pixels_per_point().max(0.25);
        match self
            .monitors
            .iter()
            .find(|m| m.primary)
            .or(self.monitors.first())
        {
            Some(m) => toolbar_pos(m, ppp),
            None => {
                // No monitor info — this viewport's monitor, in points.
                let ms = ctx
                    .input(|i| i.viewport().monitor_size)
                    .unwrap_or(egui::vec2(1280.0, 720.0));
                // monitor_size is already the WORK area on egui —
                // same convention as `toolbar_pos`.
                egui::pos2(16.0, ms.y - 4.0 - 34.0)
            }
        }
    }

    /// First-show anchor for the floating toolbar: the persisted
    /// drag position when it still lands inside a monitor's rect
    /// (stored in points; monitor rects are physical px → scale by
    /// ppp to compare), else the bottom-left default. The check uses
    /// the RAW monitor rect on purpose: parked-inside-the-taskbar is
    /// now the owner's desired seat, and the topmost watchdog keeps
    /// the bar painted over it — clamping band positions to the work
    /// area would fight the drag the user just made.
    fn toolbar_initial_pos(&self, ctx: &egui::Context) -> egui::Pos2 {
        if let Some((x, y)) = self.toolbar_pos {
            let ppp = ctx.pixels_per_point().max(0.25);
            let px = egui::pos2(x * ppp, y * ppp);
            const TB_H_PX: f32 = 34.0; // capsule height (pt→px via ppp)
            let onscreen = self.monitors.iter().any(|m| {
                // The whole 34px capsule must be inside some monitor —
                // an off-screen drag position still falls back.
                px.x >= m.left as f32
                    && px.x < m.right as f32
                    && px.y >= m.top as f32
                    && px.y + TB_H_PX * ppp <= m.bottom as f32
            });
            if onscreen {
                return egui::pos2(x, y);
            }
        }
        self.toolbar_default_pos(ctx)
    }

    /// One-shot OS-level fixups once each HWND exists — retried for
    /// a few seconds of frames, then we stop asking and the residual
    /// gap is documented in KNOWN_ISSUES:
    /// - toolbar HWND: WS_EX_TOPMOST verify + HWND_TOPMOST backstop
    ///   (SWP_NOACTIVATE — never steals focus, survives alt-tab) and
    ///   WDA_EXCLUDEFROMCAPTURE so captures can't see the bar.
    /// - root HWND: WDA_EXCLUDEFROMCAPTURE — the settings window must
    ///   not land in a monitor/region recording either. Applies even
    ///   while the root is hidden to the tray (the flag persists).
    ///
    /// Continuous z-order enforcement is NOT here: this fn only runs
    /// while `update` runs, and egui repaints are event-driven — an
    /// idle toolbar never re-raised (a competing topmost window
    /// covered it permanently; measured live). The repaint-INDEPENDENT
    /// `start_toolbar_topmost_watchdog` thread owns the periodic
    /// HWND_TOPMOST re-issue; this fn's latch set is still worth
    /// doing so the fix-ups land on the very first frame.
    fn apply_native_fixups(&mut self) {
        const MAX_TRIES: u32 = 300;
        if let Some(hwnd) = find_own_window(TOOLBAR_TITLE) {
            // A recreated viewport gets a NEW HWND — the latches below
            // were applied to the old handle and must re-run here or
            // the bar loses both topmost and capture exclusion (the
            // watchdog thread does the same checks on its own cadence).
            if self.tb_hwnd != Some(hwnd) {
                self.tb_hwnd = Some(hwnd);
                self.tb_topmost_ok = false;
                self.tb_exclude_ok = false;
                self.tb_native_tries = 0;
            }
            let fixups_pending =
                !(self.tb_topmost_ok && self.tb_exclude_ok) && self.tb_native_tries <= MAX_TRIES;
            if fixups_pending {
                self.tb_native_tries += 1;
                if !self.tb_exclude_ok {
                    self.tb_exclude_ok = exclude_hwnd_from_capture(hwnd);
                }
                if !self.tb_topmost_ok {
                    self.tb_topmost_ok = ensure_topmost(hwnd);
                }
            }
        }
        if !self.root_exclude_ok && self.root_exclude_tries <= MAX_TRIES {
            self.root_exclude_tries += 1;
            if let Some(hwnd) = find_own_window(ROOT_TITLE) {
                self.root_exclude_ok = exclude_hwnd_from_capture(hwnd);
            }
        }
    }

    /// Position-only settings write: load the file, patch just
    /// `toolbar_pos`, save — a toolbar drag must NEVER flush the
    /// user's unsaved draft edits along with it.
    fn persist_toolbar_pos(&mut self) {
        let mut s =
            GuiSettings::load(&self.settings_path).unwrap_or_else(|| self.last_saved.clone());
        s.toolbar_pos = self.toolbar_pos;
        s.save(&self.settings_path);
        self.last_saved.toolbar_pos = self.toolbar_pos;
    }

    /// Floating always-on-top toolbar — ONE viewport, one face per
    /// session state on a dark capsule (owner mockup):
    ///
    /// - idle: quick-start bar [●REC][Mic][Audio][Cam][Out][⚙][⏻] —
    ///   the same source toggles as the settings window, so the bar
    ///   doubles as a tray-mode launcher. Capture mode/target stays
    ///   in the Video section (no duplicated config chips). Width
    ///   auto-fits the laid-out chips (InnerSize per frame).
    /// - recording: [red dot][MM:SS][Tạm dừng][Mic][Cam][⚙][Out]
    ///   [Dừng]; paused: amber dot + green [Tiếp tục]. Mic/cam are
    ///   honest LOCKED pills (no mid-session device toggle).
    /// - preparing/countdown: readiness text (Session::
    ///   preparing_status — "waiting for: camera…") or the countdown,
    ///   plus Cancel (Session::stop works from PREPARING). No timer.
    /// - stopping/finalizing: "Đang lưu…" — controls disabled.
    ///
    /// The bar is always shown (idle bar = quick-start while the
    /// main window hides to tray); the dragged position persists in
    /// GuiSettings.
    fn show_rec_toolbar(&mut self, ctx: &egui::Context) {
        const TB_H: f32 = 34.0; // 24pt chips + 2×5pt frame margin
                                // AUTO-FIT width: the builder size is a constant floor that
                                // never changes between frames (egui only re-applies a builder
                                // value that changed, so it can't fight the per-frame
                                // InnerSize commands); the real width comes from the laid-out
                                // content each frame — no fixed widths per face, no trailing
                                // empty bar after the last chip.
        let mut builder = egui::ViewportBuilder::default()
            .with_title(TOOLBAR_TITLE)
            .with_inner_size([150.0, TB_H])
            .with_min_inner_size([120.0, TB_H])
            .with_resizable(false)
            .with_decorations(false)
            // Transparent OS window → real rounded capsule corners.
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_close_button(false)
            .with_minimize_button(false)
            .with_maximize_button(false);
        // First show only: park at the persisted/default anchor;
        // after that a user-dragged position is never overridden.
        if !self.toolbar_placed {
            builder = builder.with_position(self.toolbar_initial_pos(ctx));
            self.toolbar_placed = true;
        }
        let lang = self.lang;
        let session = self.session.clone();
        // Disjoint field borrows — the idle face edits the live
        // source toggles directly (same draft semantics as the
        // settings window); structural actions (Start, show main
        // window) are flagged and applied after the callback.
        let mic_on = &mut self.mic_enabled;
        let sys_on = &mut self.sys_enabled;
        let cam_on = &mut self.cam_enabled;
        let out_dir = self.out_dir.as_str();
        let mut want_start = false;
        let mut want_main = false;
        let mut want_open_out = false;
        let mut want_stop = false;
        let mut want_quit = false;
        let menu_open = &mut self.toolbar_menu_open;
        // Each arm builds a fresh ToolbarCtx — only one runs, so the
        // &mut reborrows never alias. Returns the content width the
        // bar laid out to this frame (for auto-fit).
        let mut tb_ctx = |ui: &mut egui::Ui| -> f32 {
            toolbar_contents(
                ui,
                &mut ToolbarCtx {
                    lang,
                    session: &session,
                    mic_on: &mut *mic_on,
                    sys_on: &mut *sys_on,
                    cam_on: &mut *cam_on,
                    want_start: &mut want_start,
                    want_main: &mut want_main,
                    want_open_out: &mut want_open_out,
                    want_stop: &mut want_stop,
                    want_quit: &mut want_quit,
                    menu_open: &mut *menu_open,
                    out_dir,
                },
            )
        };
        let outer = ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("sco_rec_toolbar"),
            builder,
            |vctx, class| {
                match class {
                    egui::ViewportClass::Embedded => {
                        // Backend without multi-viewport — in-window
                        // fallback keeps the same two faces.
                        egui::Window::new("SCO")
                            .collapsible(false)
                            .resizable(false)
                            .show(vctx, |ui| {
                                tb_ctx(ui);
                            });
                    }
                    _ => {
                        let content_w = egui::CentralPanel::default()
                            .frame(
                                egui::Frame::new()
                                    .fill(sco_theme::DARK_SURFACE)
                                    .corner_radius(egui::CornerRadius::same(sco_theme::RADIUS * 2))
                                    .stroke(egui::Stroke::new(1.0f32, sco_theme::DARK_BORDER))
                                    .inner_margin(egui::Margin::symmetric(10, 5)),
                            )
                            .show(vctx, |ui| tb_ctx(ui))
                            .inner;
                        // Size the OS window to the content + frame
                        // margins (2×10 horizontal). Only send when it
                        // differs — steady-state issues zero commands.
                        let want_w = content_w + 20.0;
                        let cur_w = vctx
                            .input(|i| i.viewport().inner_rect.map(|r| r.width()))
                            .unwrap_or(0.0);
                        if (cur_w - want_w).abs() > 1.5 {
                            vctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                                want_w, TB_H,
                            )));
                        }
                    }
                }
                vctx.input(|i| i.viewport().outer_rect)
            },
        );
        if want_main {
            // SW_SHOW alone does not un-minimize a minimized window —
            // clear that state first or the restore is invisible.
            ctx.send_viewport_cmd_to(
                egui::ViewportId::ROOT,
                egui::ViewportCommand::Minimized(false),
            );
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
            self.root_hidden.store(false, Ordering::Relaxed);
        }
        if want_quit {
            // Same path as tray "Exit": a live session is stopped and
            // drained first (quit_after_stop → finalize → close), so
            // quitting mid-recording never corrupts the mp4.
            self.request_quit(ctx, "toolbar");
        }
        if want_open_out {
            let _ = std::fs::create_dir_all(&self.out_dir);
            shell_open(&self.out_dir);
        }
        if want_stop {
            // Instant "Đang lưu…" on the status line — the faces
            // themselves already flipped via Session::stop's
            // synchronous state change this same frame.
            self.set_status(t(self.lang, "status_saving"), false);
        }
        if want_start {
            self.start_recording();
        }
        // Drag → remember the spot (debounced file write; the dirty
        // baseline moves with it so a drag never shows as "unsaved
        // changes").
        if let Some(or) = outer {
            if self
                .toolbar_vp_pos
                .map(|p| (or.min - p).length_sq() > 4.0)
                .unwrap_or(false)
            {
                self.toolbar_pos = Some((or.min.x, or.min.y));
                self.last_saved.toolbar_pos = self.toolbar_pos;
                self.toolbar_pos_pending = Some(Instant::now());
            }
            self.toolbar_vp_pos = Some(or.min);
        }
        if let Some(t0) = self.toolbar_pos_pending {
            if t0.elapsed() >= Duration::from_millis(600) {
                self.toolbar_pos_pending = None;
                self.persist_toolbar_pos();
            } else {
                ctx.request_repaint_after(Duration::from_millis(650));
            }
        }
    }

    // --------------------------------------------------------------
    // GUI/UX Phase 1 — settings sections (sidebar content)
    // --------------------------------------------------------------

    /// Status tint follows the engine state: green while recording,
    /// amber while preparing/paused, red on any error (including
    /// pre-session config errors via `status_err`, which the engine
    /// state can't see).
    fn status_color(&self) -> Option<egui::Color32> {
        match self.session.as_ref().map(|s| s.state()) {
            Some(State::Recording) => Some(sco_theme::SUCCESS),
            Some(State::Preparing | State::Paused) => Some(sco_theme::WARNING),
            Some(State::Error) => Some(sco_theme::DANGER),
            _ if self.status_err => Some(sco_theme::DANGER),
            _ => None,
        }
    }

    fn status_line(&self, ui: &mut egui::Ui) {
        match self.status_color() {
            Some(c) => {
                ui.colored_label(c, &self.status);
            }
            None => {
                ui.label(&self.status);
            }
        }
    }

    /// Compact session view — while a session exists the root window
    /// shows ONLY this (no sidebar, no footer, no config panels). One
    /// block per engine state:
    /// - PREPARING: compact readiness block — status line, device
    ///   readiness detail (`Session::preparing_status` / countdown),
    ///   and a Cancel button (Session::stop is honored mid-gate).
    /// - RECORDING/PAUSED: the big media-clock timer + Pause/Resume +
    ///   Stop + Settings.
    /// - STOPPING/FINALIZING: a small "saving" note — every control
    ///   stays disabled; a drain must never start a new session.
    ///
    /// Settings flips `rec_show_settings` to reveal the normal
    /// chrome — every config panel already renders disabled under a
    /// live session, so it is read-only in practice; the footer's
    /// "◄ Recording" returns here.
    fn ui_recording_minimal(&mut self, ctx: &egui::Context) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let lang = self.lang;
        let state = s.state();
        let paused = s.is_paused();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(48.0);
                self.status_line(ui);
                ui.add_space(20.0);
                match state {
                    State::Preparing => {
                        // Compact block — no giant sparse text. The
                        // heading stays proportional (VI glyphs).
                        ui.label(
                            egui::RichText::new(t(lang, "status_preparing"))
                                .size(20.0)
                                .strong(),
                        );
                        ui.add_space(10.0);
                        if let Some(rem) = s.countdown_remaining() {
                            ui.label(
                                egui::RichText::new(
                                    t(lang, "status_countdown").replace("{}", &rem.to_string()),
                                )
                                .size(28.0)
                                .color(sco_theme::WARNING),
                            );
                        } else {
                            // Readiness gate detail — "waiting for:
                            // camera…" / "initializing devices".
                            ui.label(
                                egui::RichText::new(s.preparing_status())
                                    .color(ui.visuals().weak_text_color()),
                            );
                        }
                        ui.add_space(28.0);
                        if sco_theme::secondary_button(ui, t(lang, "btn_cancel")).clicked() {
                            s.stop();
                        }
                    }
                    State::Recording | State::Paused => {
                        // Engine media clock — PREPARING device init
                        // and FINALIZING drain never count as recorded
                        // time (digits only → mono is glyph-safe).
                        let sec = s.recording_ms() / 1000;
                        ui.label(
                            egui::RichText::new(format!("{:02}:{:02}", sec / 60, sec % 60))
                                .monospace()
                                .size(56.0)
                                .color(if paused {
                                    sco_theme::WARNING
                                } else {
                                    sco_theme::DANGER
                                }),
                        );
                        if paused {
                            ui.colored_label(sco_theme::WARNING, t(lang, "status_paused"));
                        }
                        // Armed auto-complete indicator — the owner
                        // sees at a glance that the session will stop
                        // itself at the configured limit.
                        if self.ac_enabled {
                            let limit = if self.ac_mode_sel == 1 {
                                format!("{} MB", self.ac_size_txt.trim())
                            } else {
                                format!("{} min", self.ac_time_txt.trim())
                            };
                            ui.small(t(lang, "ac_armed").replace("{}", &limit));
                        }
                        ui.add_space(36.0);
                        ui.horizontal(|ui| {
                            if sco_theme::secondary_button(
                                ui,
                                t(lang, if paused { "tb_resume" } else { "tb_pause" }),
                            )
                            .clicked()
                            {
                                if paused {
                                    s.resume();
                                } else {
                                    s.pause();
                                }
                            }
                            if sco_theme::danger_button(ui, t(lang, "btn_stop")).clicked() {
                                s.stop();
                                // Instant saving face: the state flip
                                // is synchronous — announce it on the
                                // status line this same frame too.
                                self.set_status(t(lang, "status_saving"), false);
                            }
                            if sco_theme::secondary_button(ui, t(lang, "tray_settings")).clicked() {
                                self.rec_show_settings = true;
                            }
                            // Hide-to-tray: the owner restores the
                            // window via the tray icon, then has no way
                            // to send it back down — same code path as
                            // close-to-tray (Visible(false) + the
                            // hidden-root WM_PAINT pump keeps toolbar /
                            // tray / hotkeys alive; the session is
                            // NEVER touched).
                            if sco_theme::secondary_button(ui, t(lang, "rec_hide")).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                                self.root_hidden.store(true, Ordering::Relaxed);
                            }
                        });
                    }
                    _ => {
                        // Stopping/Finalizing — saving note only; no
                        // controls, no new session from here.
                        ui.colored_label(
                            sco_theme::WARNING,
                            egui::RichText::new(t(lang, "status_saving")).size(20.0),
                        );
                    }
                }
            });
        });
    }

    /// General: language + theme, close-to-tray, countdown, cursor.
    /// Recording controls live on the floating toolbar (owner
    /// directive) — no duplicated Start/Pause/Stop here; the footer
    /// status line still reflects the session state.
    fn ui_general(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.horizontal(|ui| {
            ui.label(t(self.lang, "language"));
            egui::ComboBox::from_id_salt("lang")
                .selected_text(match self.lang {
                    Lang::En => "English",
                    Lang::Vi => "Tiếng Việt",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.lang, Lang::En, "English");
                    ui.selectable_value(&mut self.lang, Lang::Vi, "Tiếng Việt");
                });
            ui.label(t(self.lang, "theme_label"));
            egui::ComboBox::from_id_salt("theme")
                .selected_text(t(self.lang, self.theme.i18n_key()))
                .show_ui(ui, |ui| {
                    for th in sco_theme::Theme::ALL {
                        ui.selectable_value(&mut self.theme, th, t(self.lang, th.i18n_key()));
                    }
                });
        });
        ui.checkbox(&mut self.minimize_to_tray, t(self.lang, "close_to_tray"));
        ui.checkbox(&mut self.hide_on_record, t(self.lang, "hide_on_record"));
        ui.add_enabled_ui(!recording, |ui| {
            ui.horizontal(|ui| {
                ui.label(t(self.lang, "countdown_s"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.countdown_txt)
                        .desired_width(48.0)
                        .min_size(egui::vec2(48.0, sco_theme::INPUT_H)),
                );
            });
        });
    }

    /// Video: mode + target (monitor/window/region), profile, manual
    /// resolution/fps/bitrate overrides.
    fn ui_video(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.add_enabled_ui(!recording, |ui| {
            ui.horizontal(|ui| {
                ui.label(t(self.lang, "mode"));
                ui.selectable_value(&mut self.mode, Mode::Monitor, t(self.lang, "mode_monitor"));
                ui.selectable_value(&mut self.mode, Mode::Window, t(self.lang, "mode_window"));
                ui.selectable_value(&mut self.mode, Mode::Region, t(self.lang, "mode_region"));
            });

            match self.mode {
                Mode::Monitor | Mode::Region => {
                    egui::ComboBox::from_label(t(self.lang, "monitor"))
                        .selected_text(
                            self.monitors
                                .get(self.mon_sel)
                                .map(|m| format!("{} {}x{}", m.device, m.width(), m.height()))
                                .unwrap_or_default(),
                        )
                        .show_ui(ui, |ui| {
                            for (i, m) in self.monitors.iter().enumerate() {
                                ui.selectable_value(
                                    &mut self.mon_sel,
                                    i,
                                    format!("{} {}x{}", m.device, m.width(), m.height()),
                                );
                            }
                        });
                }
                Mode::Window => {
                    if ui.button(t(self.lang, "refresh")).clicked() {
                        self.windows = enumerate_windows();
                    }
                    egui::ComboBox::from_label(t(self.lang, "window"))
                        .width(400.0)
                        .selected_text(
                            self.windows
                                .get(self.win_sel)
                                .map(|w| w.title.clone())
                                .unwrap_or_default(),
                        )
                        .show_ui(ui, |ui| {
                            for (i, w) in self.windows.iter().enumerate() {
                                if w.visible {
                                    ui.selectable_value(&mut self.win_sel, i, &w.title);
                                }
                            }
                        });
                }
            }
            if self.mode == Mode::Region {
                ui.horizontal(|ui| {
                    for (i, l) in ["x", "y", "w", "h"].iter().enumerate() {
                        ui.label(*l);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.region[i])
                                .desired_width(60.0)
                                .min_size(egui::vec2(60.0, sco_theme::INPUT_H)),
                        );
                    }
                    ui.label(t(self.lang, "phys_px"));
                });
            }

            ui.add_space(sco_theme::FIELD_GAP);
            let old_prof = self.prof_sel;
            egui::ComboBox::from_label(t(self.lang, "profile"))
                .selected_text(&self.profile_names[self.prof_sel])
                .show_ui(ui, |ui| {
                    for (i, n) in self.profile_names.iter().enumerate() {
                        ui.selectable_value(&mut self.prof_sel, i, n);
                    }
                });
            if self.prof_sel != old_prof {
                self.fill_manual_from_profile();
            }
            ui.horizontal(|ui| {
                ui.label("WxH");
                ui.add(
                    egui::TextEdit::singleline(&mut self.width_txt)
                        .desired_width(60.0)
                        .min_size(egui::vec2(60.0, sco_theme::INPUT_H)),
                );
                ui.label("×");
                ui.add(
                    egui::TextEdit::singleline(&mut self.height_txt)
                        .desired_width(60.0)
                        .min_size(egui::vec2(60.0, sco_theme::INPUT_H)),
                );
                ui.label("FPS");
                ui.add(
                    egui::TextEdit::singleline(&mut self.fps_txt)
                        .desired_width(44.0)
                        .min_size(egui::vec2(44.0, sco_theme::INPUT_H)),
                );
                ui.label("Mbps");
                ui.add(
                    egui::TextEdit::singleline(&mut self.bitrate_txt)
                        .desired_width(52.0)
                        .min_size(egui::vec2(52.0, sco_theme::INPUT_H)),
                );
            });
        });
    }

    /// Audio: mic + system-audio devices and gains.
    fn ui_audio(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.add_enabled_ui(!recording, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.mic_enabled, t(self.lang, "mic"));
                if ui.small_button("↻").clicked() {
                    self.mic_devices = enumerate_audio_devices(AudioFlow::Mic);
                }
            });
            ui.add_enabled_ui(self.mic_enabled, |ui| {
                egui::ComboBox::from_label(t(self.lang, "mic_device"))
                    .width(360.0)
                    .selected_text(
                        self.mic_devices
                            .get(self.mic_sel)
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| t(self.lang, "default_device").into()),
                    )
                    .show_ui(ui, |ui| {
                        for (i, d) in self.mic_devices.iter().enumerate() {
                            ui.selectable_value(&mut self.mic_sel, i, &d.name);
                        }
                    });
                ui.add(
                    egui::Slider::new(&mut self.mic_volume, 0.0..=2.0)
                        .text(t(self.lang, "mic_gain")),
                );
            });
            // Backup/secondary mic — separate .mic2.m4a next to the
            // mp4 (NOT mixed into the video audio track).
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.mic2_enabled, t(self.lang, "mic2"));
                if ui.small_button("↻").clicked() {
                    self.mic_devices = enumerate_audio_devices(AudioFlow::Mic);
                }
            });
            ui.add_enabled_ui(self.mic2_enabled, |ui| {
                egui::ComboBox::from_label(t(self.lang, "mic2_device"))
                    .width(360.0)
                    .selected_text(
                        self.mic_devices
                            .get(self.mic2_sel)
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| t(self.lang, "default_device").into()),
                    )
                    .show_ui(ui, |ui| {
                        for (i, d) in self.mic_devices.iter().enumerate() {
                            ui.selectable_value(&mut self.mic2_sel, i, &d.name);
                        }
                    });
                ui.add(
                    egui::Slider::new(&mut self.mic2_volume, 0.0..=2.0)
                        .text(t(self.lang, "mic2_gain")),
                );
                ui.label(t(self.lang, "mic2_note"));
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.sys_enabled, t(self.lang, "sys_audio"));
                if ui.small_button("↻").clicked() {
                    self.sys_devices = enumerate_audio_devices(AudioFlow::Loopback);
                }
            });
            ui.add_enabled_ui(self.sys_enabled, |ui| {
                egui::ComboBox::from_label(t(self.lang, "sys_device"))
                    .width(360.0)
                    .selected_text(
                        self.sys_devices
                            .get(self.sys_sel)
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| t(self.lang, "default_device").into()),
                    )
                    .show_ui(ui, |ui| {
                        for (i, d) in self.sys_devices.iter().enumerate() {
                            ui.selectable_value(&mut self.sys_sel, i, &d.name);
                        }
                    });
                ui.add(
                    egui::Slider::new(&mut self.sys_volume, 0.0..=2.0)
                        .text(t(self.lang, "sys_gain")),
                );
            });
        });
    }

    /// Webcam: enable, device, shape, 3x3 position grid + custom rect,
    /// size/margin/radius, border + palette, mirror, aspect lock, the
    /// floating preview toggle and the placement canvas.
    fn ui_webcam(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.cam_enabled, t(self.lang, "webcam"));
            if ui.small_button("↻").clicked() {
                self.cam_devices = enumerate_cameras();
            }
            if self.cam_enabled && self.cam_devices.is_empty() {
                ui.label(t(self.lang, "no_camera"));
            }
        });
        ui.add_enabled_ui(self.cam_enabled && !recording, |ui| {
            egui::ComboBox::from_label(t(self.lang, "camera"))
                .width(360.0)
                .selected_text(
                    self.cam_devices
                        .get(self.cam_sel)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| t(self.lang, "default_device").into()),
                )
                .show_ui(ui, |ui| {
                    for (i, d) in self.cam_devices.iter().enumerate() {
                        ui.selectable_value(&mut self.cam_sel, i, &d.name);
                    }
                });
            // Shape + 3x3 position grid (not just a dropdown) +
            // appearance controls.
            ui.horizontal(|ui| {
                egui::ComboBox::from_label(t(self.lang, "cam_shape"))
                    .selected_text(t(self.lang, CAM_SHAPE_LABELS[self.cam_shape_sel]))
                    .show_ui(ui, |ui| {
                        for (i, k) in CAM_SHAPE_LABELS.iter().enumerate() {
                            ui.selectable_value(&mut self.cam_shape_sel, i, t(self.lang, k));
                        }
                    });
                ui.checkbox(&mut self.cam_mirror, t(self.lang, "cam_mirror"));
                ui.checkbox(&mut self.cam_aspect_lock, t(self.lang, "cam_lock"));
            });
            self.camera_pos_grid(ui);
            if self.cam_pos_sel == CAM_POS_CUSTOM {
                // Free position (CLI-equivalent --cam-x/y/w/h, output
                // pixels). Empty fields start from the bottom-right
                // default of the current profile.
                if self.cam_rect.iter().all(|s| s.trim().is_empty()) {
                    let (ow, oh) = self
                        .build_profile()
                        .map(|p| (p.width, p.height))
                        .unwrap_or((960, 540));
                    let (x, y, w, h) = default_cam_rect(ow, oh);
                    self.cam_rect = [x.to_string(), y.to_string(), w.to_string(), h.to_string()];
                }
                ui.horizontal(|ui| {
                    for (i, l) in ["x", "y", "w", "h"].iter().enumerate() {
                        ui.label(*l);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.cam_rect[i])
                                .desired_width(52.0)
                                .min_size(egui::vec2(52.0, sco_theme::INPUT_H)),
                        );
                    }
                    ui.label(t(self.lang, "out_px"));
                });
            }
            ui.horizontal(|ui| {
                ui.add(
                    egui::Slider::new(&mut self.cam_size_pct, 5..=90)
                        .text(t(self.lang, "cam_size")),
                );
                ui.add(
                    egui::Slider::new(&mut self.cam_margin, 0..=128)
                        .text(t(self.lang, "cam_margin")),
                );
            });
            ui.horizontal(|ui| {
                let rounded = matches!(
                    CameraShape::ALL[self.cam_shape_sel.min(4)],
                    CameraShape::RoundedRectangle | CameraShape::RoundedSquare
                );
                ui.add_enabled(
                    rounded,
                    egui::Slider::new(&mut self.cam_radius, 0..=128)
                        .text(t(self.lang, "cam_radius")),
                );
                ui.checkbox(&mut self.cam_border, t(self.lang, "cam_border"));
                ui.add_enabled_ui(self.cam_border, |ui| {
                    // Quick palette (mockup order:
                    // blue red white black green orange)
                    // + the full egui color picker; both write
                    // cam_border_rgb which flows into
                    // SessionConfig.camera_overlay.
                    for c in [
                        [0x30, 0x90, 0xE0],
                        [0xE0, 0x30, 0x30],
                        [0xFF, 0xFF, 0xFF],
                        [0x10, 0x10, 0x10],
                        [0x30, 0xB0, 0x50],
                        [0xF0, 0x9A, 0x00],
                    ] {
                        let sel = self.cam_border_rgb == c;
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
                        let p = ui.painter();
                        p.rect_filled(
                            rect.shrink(1.5),
                            3u8,
                            egui::Color32::from_rgb(c[0], c[1], c[2]),
                        );
                        // Always outline (dark swatches vanish on the
                        // dark theme); selected = primary ring.
                        p.rect_stroke(
                            rect.shrink(1.5),
                            3u8,
                            egui::Stroke::new(
                                1.0f32,
                                if sel {
                                    sco_theme::PRIMARY
                                } else {
                                    sco_theme::BORDER
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        if resp.clicked() {
                            self.cam_border_rgb = c;
                        }
                    }
                    let mut c = [
                        self.cam_border_rgb[0] as f32 / 255.0,
                        self.cam_border_rgb[1] as f32 / 255.0,
                        self.cam_border_rgb[2] as f32 / 255.0,
                    ];
                    if ui.color_edit_button_rgb(&mut c).changed() {
                        self.cam_border_rgb = [
                            (c[0] * 255.0) as u8,
                            (c[1] * 255.0) as u8,
                            (c[2] * 255.0) as u8,
                        ];
                    }
                    ui.add(
                        egui::Slider::new(&mut self.cam_border_w, 1..=32)
                            .text(t(self.lang, "cam_border_w")),
                    );
                });
            });
            // Floating live preview window (independent of recording)
            // + the inline placement canvas.
            ui.checkbox(&mut self.cam_preview, t(self.lang, "cam_preview"));
            self.draw_cam_preview(ui);
        });
    }

    /// Banner thumbnail: resolve + decode once per path, cached as
    /// Result so a broken file shows its error instead of re-decoding
    /// every frame. Cache is capped — a flood of renamed paths just
    /// wipes it.
    fn banner_tex(
        &mut self,
        ctx: &egui::Context,
        path: &str,
    ) -> Result<(egui::TextureHandle, u32, u32), String> {
        if self.brand_tex.len() > 24 {
            self.brand_tex.clear();
        }
        if !self.brand_tex.contains_key(path) {
            let v = resolve_banner_path(path).and_then(|p| {
                image::open(&p)
                    .map(|img| {
                        let rgba = img.to_rgba8();
                        let (w, h) = (rgba.width(), rgba.height());
                        let ci = egui::ColorImage::from_rgba_unmultiplied(
                            [w as usize, h as usize],
                            &rgba.into_raw(),
                        );
                        (
                            ctx.load_texture(
                                format!("brand:{path}"),
                                ci,
                                egui::TextureOptions::LINEAR,
                            ),
                            w,
                            h,
                        )
                    })
                    .map_err(|e| format!("{e}"))
            });
            self.brand_tex.insert(path.to_string(), v);
        }
        self.brand_tex.get(path).cloned().unwrap()
    }

    /// Mouse: show cursor + scale/tint, highlight halo, click
    /// ripples — persisted as `GuiSettings::mouse_fx` and mapped to
    /// `MouseFxConfig` at Start (compositor-drawn; the engine turns
    /// WGC's native cursor capture off while any effect is on, no
    /// double-draw). The old "Show cursor" checkbox from General
    /// lives here now (it still drives the legacy native path when
    /// everything else is off). Click SOUND is out of scope.
    fn ui_mouse(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.add_enabled_ui(!recording, |ui| {
            let lang = self.lang;
            ui.checkbox(&mut self.show_cursor, t(lang, "show_cursor"));
            ui.add_enabled_ui(self.show_cursor, |ui| {
                ui.add(
                    egui::Slider::new(&mut self.mouse.cursor_scale, 50..=250)
                        .text(t(lang, "mouse_scale")),
                );
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.mouse.cursor_tint_on, t(lang, "mouse_tint"));
                    if self.mouse.cursor_tint_on {
                        rgb_edit(ui, &mut self.mouse.cursor_tint);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.mouse.hl_on, t(lang, "mouse_hl"));
                if self.mouse.hl_on {
                    rgb_edit(ui, &mut self.mouse.hl_rgb);
                }
            });
            ui.add_enabled_ui(self.mouse.hl_on, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Slider::new(&mut self.mouse.hl_radius, 10..=100)
                            .text(t(lang, "hl_radius")),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.mouse.hl_opacity, 0..=100)
                            .text(t(lang, "hl_opacity")),
                    );
                });
            });
            ui.add_space(sco_theme::FIELD_GAP);
            sco_theme::section_head(ui, t(lang, "mouse_clicks").to_string());
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.mouse.click_left_on, t(lang, "click_left"));
                if self.mouse.click_left_on {
                    rgb_edit(ui, &mut self.mouse.click_left_rgb);
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.mouse.click_right_on, t(lang, "click_right"));
                if self.mouse.click_right_on {
                    rgb_edit(ui, &mut self.mouse.click_right_rgb);
                }
            });
            ui.horizontal(|ui| {
                ui.add(
                    egui::Slider::new(&mut self.mouse.click_size, 50..=200)
                        .text(t(lang, "click_size")),
                );
                ui.add(
                    egui::Slider::new(&mut self.mouse.click_duration, 100..=1000)
                        .text(t(lang, "click_duration")),
                );
            });
            ui.small(t(lang, "mouse_sound_note"));
            ui.add_space(sco_theme::FIELD_GAP);
            self.draw_mouse_preview(ui);
            ui.add_space(sco_theme::FIELD_GAP);
            if sco_theme::secondary_button(ui, t(lang, "btn_restore_defaults")).clicked() {
                self.mouse = MouseFxSettings::default();
                self.show_cursor = true;
            }
        });
    }

    /// Live preview for the mouse tab: checkerboard backdrop +
    /// compositor-drawn cursor (scale/tint) + highlight halo +
    /// simulated click ripples animating on the same progress curve
    /// as `compositor::ring_progress`.
    fn draw_mouse_preview(&mut self, ui: &mut egui::Ui) {
        let (out_w, out_h) = self
            .build_profile()
            .map(|p| (p.width, p.height))
            .unwrap_or((960, 540));
        const CANVAS_W: f32 = 320.0;
        let canvas_h = (CANVAS_W * out_h as f32 / out_w.max(1) as f32).max(1.0);
        let (resp, painter) =
            ui.allocate_painter(egui::vec2(CANVAS_W, canvas_h), egui::Sense::hover());
        let rect = resp.rect;
        paint_checkerboard(&painter, rect);
        painter.rect_stroke(
            rect,
            2u8,
            egui::Stroke::new(1.0f32, egui::Color32::GRAY),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.left_top() + egui::vec2(4.0, 2.0),
            egui::Align2::LEFT_TOP,
            t(self.lang, "mouse_preview"),
            egui::FontId::proportional(10.0),
            egui::Color32::GRAY,
        );
        let s = CANVAS_W / out_w.max(1) as f32; // preview pts per output px
        let now = Instant::now();
        // Simulated clicks, ~1.1s apart, alternating buttons.
        if now >= self.mouse_ring_next {
            self.mouse_ring_seq = self.mouse_ring_seq.wrapping_add(1);
            let n = self.mouse_ring_seq;
            self.mouse_rings.push(MouseRing {
                x: ((n * 37) % 82 + 9) as f32 / 100.0,
                y: ((n * 53) % 68 + 16) as f32 / 100.0,
                start: now,
                left: self.mouse_ring_left,
            });
            self.mouse_ring_left = !self.mouse_ring_left;
            self.mouse_ring_next = now + Duration::from_millis(1100);
        }
        // Ripples — rf = 0.15+0.85p, alpha = (1-p)·230, 3px stroke:
        // visually the same math as compositor::ring_progress.
        let dur = Duration::from_millis(self.mouse.click_duration.max(1) as u64);
        let max_r = 30.0 * self.mouse.click_size as f32 / 100.0 * s;
        self.mouse_rings.retain(|rg| {
            let p = now.duration_since(rg.start).as_secs_f32() / dur.as_secs_f32();
            if p >= 1.0 {
                return false;
            }
            let (on, rgb) = if rg.left {
                (self.mouse.click_left_on, self.mouse.click_left_rgb)
            } else {
                (self.mouse.click_right_on, self.mouse.click_right_rgb)
            };
            if on {
                let (rf, a) = (0.15 + 0.85 * p, ((1.0 - p) * 230.0) as u8);
                painter.circle_stroke(
                    rect.min + egui::vec2(rg.x * rect.width(), rg.y * rect.height()),
                    max_r * rf,
                    egui::Stroke::new(
                        (3.0 * s).max(1.0),
                        egui::Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], a),
                    ),
                );
            }
            true
        });
        // Halo + cursor arrow parked left-of-center.
        let cur = rect.min + egui::vec2(rect.width() * 0.38, rect.height() * 0.45);
        if self.mouse.hl_on {
            let [r, g, b] = self.mouse.hl_rgb;
            painter.circle_filled(
                cur,
                self.mouse.hl_radius as f32 * s,
                egui::Color32::from_rgba_unmultiplied(
                    r,
                    g,
                    b,
                    (self.mouse.hl_opacity.min(100) * 255 / 100) as u8,
                ),
            );
        }
        if self.show_cursor {
            // Arrow body ≈24px scaled by cursor_scale; tinted solid
            // when a tint is set, else the real white+dark-edge look.
            let u = 24.0 * self.mouse.cursor_scale as f32 / 100.0 * s / 16.0;
            let pts: Vec<egui::Pos2> = [
                [0.0, 0.0],
                [0.0, 15.0],
                [4.0, 11.0],
                [7.0, 17.0],
                [9.0, 15.5],
                [6.0, 10.0],
                [11.0, 10.0],
            ]
            .iter()
            .map(|p| cur + egui::vec2(p[0] * u, p[1] * u))
            .collect();
            let fill = if self.mouse.cursor_tint_on {
                let t3 = self.mouse.cursor_tint;
                egui::Color32::from_rgb(t3[0], t3[1], t3[2])
            } else {
                egui::Color32::WHITE
            };
            painter.add(egui::Shape::convex_polygon(
                pts,
                fill,
                egui::Stroke::new(1.0f32, egui::Color32::from_gray(30)),
            ));
        }
        // Ripples animate while this canvas is on screen.
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }

    /// Branding: header/footer banners grouped in profiles — "None"
    /// (off), the bundled "SCO HOS" preset, and user-created customs
    /// (new / duplicate / rename / delete). Files resolve at Start
    /// via `resolve_banner_path` → `SessionExtras.branding`; the
    /// engine decodes them in PREPARING (missing/corrupt = hard
    /// error naming the file).
    fn ui_branding(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.add_enabled_ui(!recording, |ui| {
            let lang = self.lang;
            ui.horizontal(|ui| {
                ui.label(t(lang, "brand_profile"));
                let sel_name = self
                    .brand_profiles
                    .iter()
                    .find(|p| p.id == self.brand_sel)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| t(lang, "brand_none").into());
                egui::ComboBox::from_id_salt("brand_prof")
                    .selected_text(sel_name)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(self.brand_sel.is_empty(), t(lang, "brand_none"))
                            .clicked()
                        {
                            self.brand_sel.clear();
                        }
                        for p in &self.brand_profiles {
                            let id = p.id.clone();
                            if ui
                                .selectable_label(self.brand_sel == id, p.name.clone())
                                .clicked()
                            {
                                self.brand_sel = id;
                            }
                        }
                    });
                if ui.small_button(t(lang, "brand_new")).clicked() {
                    let id = new_profile_id();
                    let n = self.brand_profiles.iter().filter(|p| !p.builtin).count() + 1;
                    self.brand_profiles.push(BrandProfile {
                        id: id.clone(),
                        name: format!("Custom {n}"),
                        ..Default::default()
                    });
                    self.brand_sel = id;
                }
                let sel = self
                    .brand_profiles
                    .iter()
                    .find(|p| p.id == self.brand_sel)
                    .cloned();
                if let Some(src) = sel {
                    if ui.small_button(t(lang, "brand_dup")).clicked() {
                        let mut d = src.clone();
                        d.id = new_profile_id();
                        d.builtin = false;
                        d.name = format!("{} copy", d.name);
                        self.brand_sel = d.id.clone();
                        self.brand_profiles.push(d);
                    }
                    if !src.builtin && ui.small_button(t(lang, "brand_del")).clicked() {
                        self.brand_profiles.retain(|p| p.id != self.brand_sel);
                        self.brand_sel.clear();
                    }
                }
            });
            let Some(pi) = self
                .brand_profiles
                .iter()
                .position(|p| p.id == self.brand_sel)
            else {
                ui.add_space(sco_theme::FIELD_GAP);
                self.draw_brand_preview(ui);
                return;
            };
            // Custom profiles get an editable name; the bundled
            // preset keeps "SCO HOS".
            if !self.brand_profiles[pi].builtin {
                ui.horizontal(|ui| {
                    ui.label(t(lang, "brand_name"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.brand_profiles[pi].name)
                            .desired_width(200.0)
                            .min_size(egui::vec2(200.0, sco_theme::INPUT_H)),
                    );
                });
            }
            ui.horizontal(|ui| {
                ui.label(t(lang, "brand_layout"));
                ui.selectable_value(
                    &mut self.brand_profiles[pi].layout,
                    "reserve".into(),
                    t(lang, "layout_reserve"),
                );
                ui.selectable_value(
                    &mut self.brand_profiles[pi].layout,
                    "overlay".into(),
                    t(lang, "layout_overlay"),
                );
            });
            ui.add_space(sco_theme::FIELD_GAP);
            self.ui_brand_banner(ui, pi, true, "brand_header");
            ui.add_space(sco_theme::FIELD_GAP);
            self.ui_brand_banner(ui, pi, false, "brand_footer");
            ui.add_space(sco_theme::FIELD_GAP);
            self.draw_brand_preview(ui);
        });
    }

    /// One banner block (header or footer): enable + file + Browse
    /// (COMDLG32 picker → copy into %LOCALAPPDATA% assets) +
    /// thumbnail + height/opacity + keep-aspect + h-align. The
    /// banner is edited as a local clone so `self` stays free for
    /// status lines and the texture cache.
    fn ui_brand_banner(&mut self, ui: &mut egui::Ui, pi: usize, header: bool, key: &'static str) {
        let lang = self.lang;
        let mut b = if header {
            self.brand_profiles[pi].header.clone()
        } else {
            self.brand_profiles[pi].footer.clone()
        };
        ui.checkbox(&mut b.on, t(lang, key));
        ui.add_enabled_ui(b.on, |ui| {
            let mut picked = None;
            ui.horizontal(|ui| {
                ui.label(t(lang, "brand_file"));
                ui.add(
                    egui::TextEdit::singleline(&mut b.path)
                        .desired_width(300.0)
                        .min_size(egui::vec2(300.0, sco_theme::INPUT_H)),
                );
                if ui.button(t(lang, "brand_browse")).clicked() {
                    picked = pick_banner_file();
                }
            });
            if let Some(f) = picked {
                match import_banner(&f) {
                    Ok(abs) => {
                        self.brand_tex.remove(&b.path);
                        b.path = abs;
                    }
                    Err(e) => {
                        self.set_status(t(lang, "status_bad_brand").replace("{}", &e), true);
                    }
                }
            }
            // Thumbnail + decoded dims.
            if b.path.trim().is_empty() {
                ui.small(t(lang, "brand_no_file"));
            } else {
                match self.banner_tex(ui.ctx(), &b.path) {
                    Ok((tex, w, h)) => {
                        ui.horizontal(|ui| {
                            let th = 28.0f32;
                            let tw = (th * w as f32 / h.max(1) as f32).min(300.0);
                            ui.image((tex.id(), egui::vec2(tw, th)));
                            ui.small(format!("{w}×{h}"));
                        });
                    }
                    Err(e) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, e);
                    }
                }
            }
            ui.horizontal(|ui| {
                ui.label(t(lang, "brand_height"));
                ui.add(
                    egui::TextEdit::singleline(&mut b.height)
                        .desired_width(60.0)
                        .min_size(egui::vec2(60.0, sco_theme::INPUT_H)),
                );
                ui.add(egui::Slider::new(&mut b.opacity, 0..=100).text(t(lang, "brand_opacity")));
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut b.keep_aspect, t(lang, "brand_keep_aspect"));
                ui.label(t(lang, "brand_halign"));
                ui.selectable_value(&mut b.h_align, "left".into(), t(lang, "halign_l"));
                ui.selectable_value(&mut b.h_align, "center".into(), t(lang, "halign_c"));
                ui.selectable_value(&mut b.h_align, "right".into(), t(lang, "halign_r"));
            });
        });
        if header {
            self.brand_profiles[pi].header = b;
        } else {
            self.brand_profiles[pi].footer = b;
        }
    }

    /// Branding layout preview — same 320pt output-frame canvas idiom
    /// as the webcam PiP canvas. `reserve` shows the letterboxed
    /// content band between the banners; `overlay` draws the banners
    /// over the content edge, both using `brand_draw_rect` (the same
    /// math the compositor runs).
    fn draw_brand_preview(&mut self, ui: &mut egui::Ui) {
        let (out_w, out_h) = self
            .build_profile()
            .map(|p| (p.width, p.height))
            .unwrap_or((960, 540));
        const CANVAS_W: f32 = 320.0;
        let canvas_h = (CANVAS_W * out_h as f32 / out_w.max(1) as f32).max(1.0);
        let (resp, painter) =
            ui.allocate_painter(egui::vec2(CANVAS_W, canvas_h), egui::Sense::hover());
        let rect = resp.rect;
        painter.rect_filled(rect, 2u8, egui::Color32::from_gray(20));
        painter.rect_stroke(
            rect,
            2u8,
            egui::Stroke::new(1.0f32, egui::Color32::GRAY),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.left_top() + egui::vec2(4.0, 2.0),
            egui::Align2::LEFT_TOP,
            format!("{} {}×{}", t(self.lang, "brand_preview"), out_w, out_h),
            egui::FontId::proportional(10.0),
            egui::Color32::GRAY,
        );
        let s = CANVAS_W / out_w.max(1) as f32;
        let Some(prof) = self
            .brand_profiles
            .iter()
            .find(|p| p.id == self.brand_sel)
            .cloned()
        else {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                t(self.lang, "brand_none"),
                egui::FontId::proportional(12.0),
                egui::Color32::LIGHT_GRAY,
            );
            return;
        };
        let reserve = prof.layout != "overlay";
        // Resolve each banner's rect (needs decoded dims — the
        // thumbnail cache supplies them; unresolved files fall back
        // to the bundled banner proportions for the sketch).
        let mut band = |slot: &BrandBanner| -> Option<(u32, u32, u32, Option<egui::TextureId>)> {
            if !slot.on {
                return None;
            }
            let tex = self.banner_tex(ui.ctx(), &slot.path).ok();
            let dims = tex.as_ref().map(|(_, w, h)| (*w, *h)).unwrap_or((1920, 42));
            let (x, w, h) = brand_draw_rect(dims, slot, out_w, out_h);
            Some((x, w, h, tex.map(|(t, _, _)| t.id())))
        };
        let hb = band(&prof.header);
        let fb = band(&prof.footer);
        let hh = hb.map(|(_, _, h, _)| h).unwrap_or(0);
        let fh = fb.map(|(_, _, h, _)| h).unwrap_or(0);
        // Content band — reserve letterboxes it between the banners.
        let (cy, ch) = if reserve {
            (hh, out_h.saturating_sub(hh + fh).max(1))
        } else {
            (0, out_h)
        };
        let crect = egui::Rect::from_min_size(
            rect.min + egui::vec2(0.0, cy as f32 * s),
            egui::vec2(out_w as f32 * s, ch as f32 * s),
        );
        painter.rect_filled(crect, 0.0, egui::Color32::from_gray(48));
        painter.text(
            crect.center(),
            egui::Align2::CENTER_CENTER,
            t(self.lang, "brand_content"),
            egui::FontId::proportional(11.0),
            egui::Color32::GRAY,
        );
        for (band_, top) in [(hb, true), (fb, false)] {
            let Some((x, w, h, tex)) = band_ else {
                continue;
            };
            let r = egui::Rect::from_min_size(
                rect.min + egui::vec2(x as f32 * s, if top { 0.0 } else { (out_h - h) as f32 * s }),
                egui::vec2(w as f32 * s, h as f32 * s),
            );
            painter.rect_filled(r, 0.0, egui::Color32::from_gray(28));
            let slot = if top { &prof.header } else { &prof.footer };
            match tex {
                Some(id) => {
                    let a = (slot.opacity.min(100) * 255 / 100) as u8;
                    painter.image(
                        id,
                        r,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::from_white_alpha(a),
                    );
                }
                None => {
                    painter.text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        t(self.lang, "brand_no_file"),
                        egui::FontId::proportional(10.0),
                        egui::Color32::LIGHT_GRAY,
                    );
                }
            }
        }
    }

    /// Output: destination folder + recording history.
    fn ui_output(&mut self, ui: &mut egui::Ui) {
        let recording = self.session.is_some();
        ui.add_enabled_ui(!recording, |ui| {
            ui.horizontal(|ui| {
                ui.label(t(self.lang, "output_dir"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.out_dir)
                        .desired_width(380.0)
                        .min_size(egui::vec2(380.0, sco_theme::INPUT_H)),
                );
                // Native folder picker — write-probes the picked dir
                // before adopting it; cancel/unwritable = no change.
                if ui
                    .button(t(self.lang, "out_browse"))
                    .on_hover_text(t(self.lang, "out_browse_tip"))
                    .clicked()
                {
                    if let Some(d) = pick_folder(&self.out_dir) {
                        match dir_writable(Path::new(&d)) {
                            Ok(()) => self.out_dir = d,
                            Err(e) => self.set_status(
                                t(self.lang, "status_bad_out_dir").replace("{}", &e),
                                true,
                            ),
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(t(self.lang, "out_prefix"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.out_prefix)
                        .desired_width(180.0)
                        .min_size(egui::vec2(180.0, sco_theme::INPUT_H)),
                )
                .on_hover_text(t(self.lang, "out_prefix_hint"));
                // Inline validation — the saved/used value is the
                // sanitized one, so warn while the draft still holds
                // characters that will be stripped.
                let clean = sanitize_out_prefix(&self.out_prefix);
                if clean != self.out_prefix {
                    ui.colored_label(
                        sco_theme::DANGER,
                        t(self.lang, "out_prefix_warn").replace("{}", &clean),
                    );
                }
            });
        });
        ui.add_space(sco_theme::FIELD_GAP);
        // Bandicam-style auto-complete (GuiSettings::auto_complete) —
        // locked while a session is live, same as the paths above.
        sco_theme::section_head(ui, t(self.lang, "ac_title").to_string());
        ui.add_enabled_ui(!recording, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.ac_enabled, t(self.lang, "ac_enable"));
                ui.label(t(self.lang, "ac_mode"));
                egui::ComboBox::from_id_salt("ac_mode")
                    .selected_text(t(
                        self.lang,
                        if self.ac_mode_sel == 1 {
                            "ac_mode_size"
                        } else {
                            "ac_mode_time"
                        },
                    ))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.ac_mode_sel, 0, t(self.lang, "ac_mode_time"));
                        ui.selectable_value(&mut self.ac_mode_sel, 1, t(self.lang, "ac_mode_size"));
                    });
                // One numeric field whose meaning follows the mode.
                let (txt, unit) = if self.ac_mode_sel == 1 {
                    (&mut self.ac_size_txt, "ac_mb")
                } else {
                    (&mut self.ac_time_txt, "ac_min")
                };
                ui.add(egui::TextEdit::singleline(txt).desired_width(70.0));
                ui.label(t(self.lang, unit));
            });
            ui.horizontal(|ui| {
                ui.label(t(self.lang, "ac_after"));
                egui::ComboBox::from_id_salt("ac_after")
                    .selected_text(t(
                        self.lang,
                        match self.ac_after_sel {
                            1 => "ac_after_stop",
                            2 => "ac_after_exit",
                            _ => "ac_after_new",
                        },
                    ))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.ac_after_sel,
                            0,
                            t(self.lang, "ac_after_new"),
                        );
                        ui.selectable_value(
                            &mut self.ac_after_sel,
                            1,
                            t(self.lang, "ac_after_stop"),
                        );
                        ui.selectable_value(
                            &mut self.ac_after_sel,
                            2,
                            t(self.lang, "ac_after_exit"),
                        );
                    });
            });
            ui.small(t(self.lang, "ac_note"));
        });
        if recording {
            ui.small(t(self.lang, "tb_locked"));
        }
        ui.add_space(sco_theme::FIELD_GAP);
        // F5: recording history/library (newest first, ≤50).
        ui.horizontal(|ui| {
            sco_theme::section_head(ui, t(self.lang, "history").to_string());
            if ui
                .button(t(self.lang, "open_folder"))
                .on_hover_text(self.out_dir.clone())
                .clicked()
            {
                let _ = std::fs::create_dir_all(&self.out_dir);
                shell_open(&self.out_dir);
            }
        });
        if self.history.is_empty() {
            ui.label(t(self.lang, "history_empty"));
        } else {
            let lang = self.lang;
            // History-row Repair clicks are collected here and started
            // after the loop (needs &mut self inside a &self borrow).
            let mut repair_req: Option<String> = None;
            egui::ScrollArea::vertical()
                .id_salt("history")
                .max_height(300.0)
                .show(ui, |ui| {
                    egui::Grid::new("history_grid")
                        .num_columns(6)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.small(t(lang, "col_file"));
                            ui.small(t(lang, "col_when"));
                            ui.small(t(lang, "col_dur"));
                            ui.small(t(lang, "col_profile"));
                            ui.small(t(lang, "col_status"));
                            ui.label("");
                            ui.end_row();
                            for e in &self.history {
                                let name = Path::new(&e.path)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| e.path.clone());
                                let exists = Path::new(&e.path).exists();
                                let mut text = egui::RichText::new(name.clone());
                                if !exists {
                                    text = text.weak();
                                }
                                let resp = ui
                                    .add(egui::Label::new(text).sense(egui::Sense::click()))
                                    .on_hover_text(e.path.clone());
                                if resp.double_clicked() {
                                    shell_open(&e.path);
                                }
                                ui.small(format_utc(e.unix_secs));
                                ui.small(format!("{:.1}s", e.duration_ms as f64 / 1000.0));
                                ui.small(&e.profile);
                                let st = if e.ok {
                                    egui::RichText::new(t(lang, "status_ok"))
                                        .color(sco_theme::SUCCESS)
                                } else {
                                    egui::RichText::new(&e.status).color(sco_theme::DANGER)
                                };
                                ui.label(st).on_hover_text(&e.status);
                                if exists {
                                    ui.horizontal(|ui| {
                                        if ui.small_button("▶").clicked() {
                                            shell_open(&e.path);
                                        }
                                        // Repair: fMP4 → regular MP4
                                        // into `<stem>.fixed.mp4`.
                                        if e.path.to_lowercase().ends_with(".mp4") {
                                            if self.repairing.contains(&e.path) {
                                                ui.small(t(lang, "repairing"));
                                            } else if ui
                                                .small_button(t(lang, "repair"))
                                                .on_hover_text(t(lang, "repair_tip"))
                                                .clicked()
                                            {
                                                repair_req = Some(e.path.clone());
                                            }
                                        }
                                    });
                                } else {
                                    ui.small(t(lang, "file_missing"));
                                }
                                ui.end_row();
                            }
                        });
                });
            if let Some(p) = repair_req {
                self.start_repair(p);
            }
        }
    }

    /// Hotkeys: the currently-registered global hotkeys (read-only —
    /// reassignment UI is a later phase).
    fn ui_hotkeys(&mut self, ui: &mut egui::Ui) {
        let lang = self.lang;
        egui::Grid::new("hotkeys_grid")
            .num_columns(2)
            .spacing([24.0, 10.0])
            .show(ui, |ui| {
                ui.label(t(lang, "hk_start_stop"));
                ui.monospace("Ctrl+Alt+R");
                ui.end_row();
                ui.label(t(lang, "hk_pause_resume"));
                ui.monospace("Ctrl+Alt+P");
                ui.end_row();
            });
        ui.add_space(sco_theme::FIELD_GAP);
        ui.small(t(self.lang, "hk_note"));
    }

    /// Advanced: status + last-run diagnostics + about, plus the
    /// Restore Defaults escape hatch (also in the footer).
    fn ui_advanced(&mut self, ui: &mut egui::Ui) {
        sco_theme::section_head(ui, t(self.lang, "adv_status").to_string());
        self.status_line(ui);
        if let Some(r) = &self.last_report {
            ui.small(format!(
                "gate={} status={} captured={} written={} drops={} audio={}/{}",
                if r.duration_gate_pass { "PASS" } else { "FAIL" },
                r.capture_status,
                r.frames_captured,
                r.frames_written,
                r.frames_dropped,
                r.audio_samples,
                r.audio_readback_samples
            ));
        }
        ui.add_space(sco_theme::FIELD_GAP);
        sco_theme::section_head(ui, t(self.lang, "adv_about").to_string());
        ui.label(format!(
            "{}  v{}",
            t(self.lang, "app_title"),
            env!("CARGO_PKG_VERSION")
        ));
        ui.horizontal(|ui| {
            ui.small(t(self.lang, "adv_settings_file"));
            ui.monospace(self.settings_path.display().to_string());
        });
        ui.horizontal(|ui| {
            ui.small(t(self.lang, "adv_log_dir"));
            if let Some(dir) = sco_log::log_dir() {
                ui.monospace(dir.display().to_string());
                if ui
                    .button(t(self.lang, "open_folder"))
                    .on_hover_text(dir.display().to_string())
                    .clicked()
                {
                    let _ = std::fs::create_dir_all(&dir);
                    shell_open(&dir.display().to_string());
                }
            }
        });
        ui.add_space(sco_theme::FIELD_GAP);
        if sco_theme::secondary_button(ui, t(self.lang, "btn_restore_defaults")).clicked() {
            self.restore_defaults();
        }
    }
}

trait HasDevId {
    fn dev_id(&self) -> &str;
    fn dev_name(&self) -> &str;
}
impl HasDevId for AudioDevice {
    fn dev_id(&self) -> &str {
        &self.id
    }
    fn dev_name(&self) -> &str {
        &self.name
    }
}
impl HasDevId for CameraDevice {
    fn dev_id(&self) -> &str {
        &self.id
    }
    fn dev_name(&self) -> &str {
        &self.name
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Final settings flush + tray icon removal so no ghost icon
        // lingers until mouseover.
        let snap = self.snapshot();
        snap.save(&self.settings_path);
        self.tray.shutdown();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Pull queued mouse/keyboard input past the posted-message
        // backlog before doing any UI work — see drain_queued_input.
        drain_queued_input();
        // Design system — re-applied every frame so `System` tracks a
        // live OS light/dark switch; token-tuned visuals go into both
        // egui style slots.
        sco_theme::apply(ctx, self.theme);
        if let Some(rx) = &self.auto_profile_rx {
            if let Ok(pick) = rx.try_recv() {
                if let Some(i) = self.profile_names.iter().position(|n| n == &pick) {
                    self.prof_sel = i;
                    self.fill_manual_from_profile();
                    self.set_status(
                        t(self.lang, "status_auto_profile").replace("{}", &pick),
                        false,
                    );
                }
                self.auto_profile_rx = None;
            }
        }
        self.poll_session(ctx);
        self.poll_repair();
        if !self.repairing.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        self.poll_camera_preview(ctx);
        self.apply_native_fixups();
        self.show_cam_preview_window(ctx);
        self.sync_mouse_fx_overlay();
        // F4 global hotkeys + F5 tray events — one channel.
        while let Ok(ev) = self.ui_rx.try_recv() {
            match ev {
                UiEvent::StartStop => self.toggle_start_stop(),
                UiEvent::PauseResume => self.toggle_pause_resume(),
                UiEvent::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.root_hidden.store(false, Ordering::Relaxed);
                }
                UiEvent::ToggleCamPreview => self.cam_preview = !self.cam_preview,
                // Mic toggling is locked while a session is live (the
                // tray menu grays it out — belt & suspenders here).
                UiEvent::ToggleMic => {
                    if self.session.is_none() {
                        self.mic_enabled = !self.mic_enabled;
                    }
                }
                UiEvent::OpenOutput => {
                    let _ = std::fs::create_dir_all(&self.out_dir);
                    shell_open(&self.out_dir);
                }
                UiEvent::Exit => self.request_quit(ctx, "tray"),
            }
        }
        // F5: close button hides to tray (configurable); the only real
        // exit paths are the tray menu and force_quit. While a session
        // is live the hide is FORCED regardless of the setting — an
        // X-quit would drop the whole process mid-write and kill the
        // recording (owner report: "can't hide it back, close must
        // never kill the session"). Tray "Exit" still quits cleanly
        // via request_quit (stop → finalize → close).
        // Minimize button gets the same hide-to-tray treatment as X —
        // plain minimize parks the window on the taskbar, and every
        // "open" path below only sends Visible(true)/SW_SHOW which does
        // NOT restore a minimized window (owner: "không thu hẹp mini
        // được" — the settings window came back invisible after a
        // taskbar minimize).
        if ctx.input(|i| i.viewport().minimized) == Some(true)
            && (self.minimize_to_tray || self.session.is_some())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.root_hidden.store(true, Ordering::Relaxed);
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.force_quit || (!self.minimize_to_tray && self.session.is_none()) {
                // allow close
                sco_log::slog!(
                    "window X: allowed close (force_quit={} minimize_to_tray={})",
                    self.force_quit,
                    self.minimize_to_tray
                );
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.root_hidden.store(true, Ordering::Relaxed);
            }
        }

        // Live session → minimal view: status + timer + pause/stop +
        // settings; sidebar/footer/config panels stay hidden. The
        // "Cài đặt" button flips rec_show_settings for a read-only
        // look at the settings chrome.
        if self.session.is_some() && !self.rec_show_settings {
            self.ui_recording_minimal(ctx);
            self.show_rec_toolbar(ctx);
            self.sync_tray();
            return;
        }

        let dirty = self.is_dirty();
        let saved_recent = self
            .saved_toast
            .is_some_and(|t0| t0.elapsed() < Duration::from_secs(2));
        if !saved_recent {
            self.saved_toast = None;
        }

        // GUI/UX Phase 1: settings-style window — left sidebar nav,
        // a footer action bar, one scrollable section at a time.
        // Footer first so it spans the full window width.
        egui::TopBottomPanel::bottom("settings_footer")
            .resizable(false)
            .exact_height(sco_theme::FOOTER_H)
            .frame(
                egui::Frame::new()
                    .fill(sco_theme::SURFACE)
                    .inner_margin(egui::Margin::symmetric(16, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // While recording the chrome only appears via the
                    // compact view's Settings button — offer the way
                    // back to the minimal view here.
                    if self.session.is_some() {
                        if sco_theme::secondary_button(ui, t(self.lang, "btn_rec_view")).clicked() {
                            self.rec_show_settings = false;
                        }
                        ui.add_space(8.0);
                    }
                    if sco_theme::secondary_button(ui, t(self.lang, "btn_restore_defaults"))
                        .clicked()
                    {
                        self.restore_defaults();
                    }
                    ui.add_space(8.0);
                    self.status_line(ui);
                    if saved_recent {
                        ui.colored_label(
                            sco_theme::SUCCESS,
                            format!("✓ {}", t(self.lang, "status_saved")),
                        );
                        // Repaint once so the toast fades on schedule.
                        ui.ctx().request_repaint_after(Duration::from_secs(2));
                    } else if dirty {
                        ui.colored_label(sco_theme::TEXT_SECONDARY, t(self.lang, "status_unsaved"));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if sco_theme::primary_button(ui, t(self.lang, "btn_save")).clicked() {
                            self.save_and_hide(ctx);
                        }
                        if ui
                            .add_enabled_ui(dirty, |ui| {
                                sco_theme::secondary_button(ui, t(self.lang, "btn_apply"))
                            })
                            .inner
                            .clicked()
                        {
                            self.apply_draft();
                        }
                        if ui
                            .add_enabled_ui(dirty, |ui| {
                                sco_theme::secondary_button(ui, t(self.lang, "btn_cancel"))
                            })
                            .inner
                            .clicked()
                        {
                            self.cancel_draft();
                        }
                    });
                });
            });

        // Left sidebar navigation — fixed 160pt, token-styled rows.
        egui::SidePanel::left("settings_nav")
            .resizable(false)
            .exact_width(sco_theme::SIDEBAR_W)
            .show(ctx, |ui| {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(t(self.lang, "app_title"))
                        .size(sco_theme::FONT_SECTION)
                        .strong(),
                );
                ui.add_space(10.0);
                for sec in SECTIONS {
                    if ui
                        .add(
                            egui::Button::selectable(
                                self.section == sec,
                                t(self.lang, sec.i18n_key()),
                            )
                            .min_size(egui::vec2(ui.available_width(), sco_theme::NAV_ROW_H)),
                        )
                        .clicked()
                    {
                        self.section = sec;
                    }
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            sco_theme::page_title(ui, t(self.lang, self.section.i18n_key()));
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match self.section {
                    Section::General => self.ui_general(ui),
                    Section::Video => self.ui_video(ui),
                    Section::Audio => self.ui_audio(ui),
                    Section::Webcam => self.ui_webcam(ui),
                    Section::Mouse => self.ui_mouse(ui),
                    Section::Branding => self.ui_branding(ui),
                    Section::Output => self.ui_output(ui),
                    Section::Hotkeys => self.ui_hotkeys(ui),
                    Section::Advanced => self.ui_advanced(ui),
                });
        });

        self.show_rec_toolbar(ctx);
        self.sync_tray();
    }
}

/// Keeps the single-instance mutex alive for the process lifetime —
/// Drop closes it; a forced kill releases it via the OS handle
/// cleanup either way (a crashed copy never wedges the lock).
struct InstanceGuard(windows::Win32::Foundation::HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Named-mutex single instance (session-scoped `Local\` — another
/// user's concurrent copy on a different session is unaffected).
/// Returns None when a copy is already running; the caller should
/// wake it via `wake_existing_instance` and exit — two instances
/// would each add their own tray icon.
fn acquire_single_instance() -> Option<InstanceGuard> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    const NAME: &str = "Local\\SCO-ScreenRecorder-V3-SingleInstance";
    let wname: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateMutexW(None, true, PCWSTR(wname.as_ptr())).ok()?;
        if h.is_invalid() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return None;
        }
        Some(InstanceGuard(h))
    }
}

/// Second launch: ask the running copy to surface its window, then
/// exit. Preferred route is the tray pump's hidden window (found by
/// class name) — its wndproc turns WM_SHOW_MAIN into UiEvent::Show,
/// so the unhide runs through the app's own bookkeeping (root_hidden
/// → hidden-pump). Fallback: raw ShowWindow/SetForegroundWindow on
/// the root HWND (covers the startup race where the first copy holds
/// the mutex but its tray window isn't created yet — retried ~2s).
fn wake_existing_instance() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, PostMessageW, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    unsafe {
        let cls: Vec<u16> = tray::TRAY_CLASS_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        for _ in 0..20 {
            if let Ok(h) = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
                if !h.is_invalid() {
                    let _ = PostMessageW(Some(h), tray::WM_SHOW_MAIN, WPARAM(0), LPARAM(0));
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let title: Vec<u16> = ROOT_TITLE
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if let Ok(h) = FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) {
            if !h.is_invalid() {
                let _ = ShowWindow(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    // Persistent logging FIRST — this is a `windows`-subsystem binary,
    // so stderr goes nowhere; the rolling file under %LOCALAPPDATA% is
    // the only post-mortem record of a killed/crashed session.
    let log_path = sco_log::init();
    sco_log::install_panic_hook();
    // SEH dumper — panic hook never sees access violations (the
    // recurring 0xc0000005 silent deaths); this writes crash-*.dmp
    // + a RIP line into the log dir on the next fatal SEH.
    sco_log::install_crash_dumper();
    sco_log::section("sco-gui start");
    sco_log::slog!(
        "version={} exe={}",
        env!("CARGO_PKG_VERSION"),
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );
    sco_log::slog!(
        "log file: {}",
        log_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<none>".into())
    );
    capture_screen::set_dpi_awareness();
    // Single instance: a second launch forwards "show main window" to
    // the running copy and exits — prevents duplicate tray icons.
    let _instance = match acquire_single_instance() {
        Some(g) => g,
        None => {
            sco_log::slog!("second instance — waking existing and exiting");
            wake_existing_instance();
            return Ok(());
        }
    };
    // Titlebar/task-switcher icon — the embedded 256px logo. The EXE
    // icon (taskbar/alt-tab/taskmgr/shortcut) comes from the `1 ICON`
    // resource embedded by build.rs. Never panic on a decode hiccup.
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/128x128@2x.png"))
        .unwrap_or_default();
    let opts = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title(ROOT_TITLE)
            .with_icon(Arc::new(icon))
            .with_inner_size([960.0, 700.0])
            .with_min_inner_size([760.0, 480.0])
            // eframe picks ONE GL config for ALL viewports, and only
            // requests an alpha-capable pixel format
            // (WGL_TRANSPARENT_ARB) when the ROOT viewport is
            // transparent. Without it every "transparent" child
            // viewport (camera preview, REC toolbar) composites its
            // unpainted pixels as OPAQUE BLACK — the reported black
            // box around the circular camera image. The root's own
            // content is fully painted, so this is visually free.
            .with_transparent(true),
        ..Default::default()
    };
    eframe::run_native(
        "sco-screen-recorder-v3",
        opts,
        Box::new(|cc| {
            // Segoe UI (owner font spec) — loaded from the OS font dir;
            // egui defaults stay as the fallback.
            sco_theme::install_fonts(&cc.egui_ctx);
            let (rx, tray) = tray::spawn(cc.egui_ctx.clone());
            Ok(Box::new(App::new(rx, tray, settings::settings_path())))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_frame_becomes_rgba_texture() {
        let f = CamFrame {
            w: 2,
            h: 1,
            // Two BGRA pixels.
            data: vec![1, 2, 3, 255, 10, 20, 30, 255],
            captured_at: Instant::now(),
        };
        let img = bgra_to_color_image(&f);
        assert_eq!(img.size, [2, 1]);
        assert_eq!(img.pixels[0], egui::Color32::from_rgb(3, 2, 1));
        assert_eq!(img.pixels[1], egui::Color32::from_rgb(30, 20, 10));
    }

    #[test]
    fn aspect_fit_mirrors_draw_overlay() {
        // compositor::draw_overlay: aspect-fit INSIDE, centered.
        let b = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
        // Same aspect → fills the box exactly.
        assert_eq!(aspect_fit_rect(b, egui::vec2(200.0, 100.0)), b);
        // Narrower source → height-bound, centered horizontally.
        let r = aspect_fit_rect(b, egui::vec2(100.0, 100.0));
        assert_eq!(r.size(), egui::vec2(50.0, 50.0));
        assert_eq!(r.center(), b.center());
        // Wider source → width-bound, centered vertically.
        let r = aspect_fit_rect(b, egui::vec2(400.0, 100.0));
        assert_eq!(r.size(), egui::vec2(100.0, 25.0));
        assert_eq!(r.center(), b.center());
    }

    #[test]
    fn tray_visual_mapping() {
        assert_eq!(visual_for(None, false), TrayVisual::Ready);
        assert_eq!(visual_for(None, true), TrayVisual::Error);
        assert_eq!(
            visual_for(Some(State::Preparing), false),
            TrayVisual::Preparing
        );
        assert_eq!(visual_for(Some(State::Idle), false), TrayVisual::Preparing);
        assert_eq!(
            visual_for(Some(State::Recording), false),
            TrayVisual::Recording
        );
        assert_eq!(visual_for(Some(State::Paused), false), TrayVisual::Paused);
        assert_eq!(
            visual_for(Some(State::Stopping), false),
            TrayVisual::Finalizing
        );
        assert_eq!(
            visual_for(Some(State::Finalizing), false),
            TrayVisual::Finalizing
        );
        assert_eq!(visual_for(Some(State::Error), false), TrayVisual::Error);
        assert_eq!(visual_for(Some(State::Completed), false), TrayVisual::Ready);
    }

    #[test]
    fn toolbar_defaults_bottom_left() {
        let m = Monitor {
            device: "\\\\.\\DISPLAY1".into(),
            device_id: String::new(),
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            // 48px taskbar at the bottom — the default seat parks the
            // capsule inside that band (resting on the taskbar).
            work_left: 0,
            work_top: 0,
            work_right: 1920,
            work_bottom: 1032,
            primary: true,
        };
        // ppp=1: 16px from the left edge, bottom edge 4px above the
        // RAW monitor bottom — the capsule rests inside the taskbar
        // band, painted over it by the topmost latch.
        let p = toolbar_pos(&m, 1.0);
        assert_eq!(p.x, 16.0);
        assert_eq!(p.y, 1080.0 - 4.0 - 34.0);
        // 150% DPI — same physical margins, fewer points.
        let p = toolbar_pos(&m, 1.5);
        assert!((p.x - 16.0 / 1.5).abs() < 0.01);
        assert!((p.y - ((1080.0 - 4.0) / 1.5 - 34.0)).abs() < 0.01);
        // Synthetic monitor with no work rect → same raw-bottom anchor.
        let mut m2 = m;
        m2.work_left = 0;
        m2.work_top = 0;
        m2.work_right = 0;
        m2.work_bottom = 0;
        let p = toolbar_pos(&m2, 1.0);
        assert_eq!(p.y, 1080.0 - 4.0 - 34.0);
    }

    #[test]
    fn out_prefix_sanitized() {
        assert_eq!(sanitize_out_prefix(""), "");
        assert_eq!(sanitize_out_prefix("SCOVN"), "SCOVN");
        // Windows-forbidden filename chars + control chars stripped.
        assert_eq!(sanitize_out_prefix("a<b>c:d\"e/f\\g|h?i*j"), "abcdefghij");
        assert_eq!(sanitize_out_prefix("ab\u{7}cd"), "abcd");
        // Whitespace and stray dots trimmed at the edges only.
        assert_eq!(sanitize_out_prefix("  sco. "), "sco");
        assert_eq!(sanitize_out_prefix("my cam-01"), "my cam-01");
        // All-invalid input collapses to no prefix.
        assert_eq!(sanitize_out_prefix("???"), "");
        // Capped at 32 chars.
        assert_eq!(sanitize_out_prefix(&"x".repeat(40)).len(), 32);
    }

    #[test]
    fn dirty_diff_uses_full_snapshot() {
        // Footer Apply/Cancel enablement compares the live snapshot to
        // the persisted one — ANY field change must flip equality.
        let a = GuiSettings::default();
        assert_eq!(a, a.clone());
        for mutate in [
            |s: &mut GuiSettings| s.theme = "dark".into(),
            |s: &mut GuiSettings| s.mic_volume = 1.5,
            |s: &mut GuiSettings| s.cam_size_pct = 30,
            |s: &mut GuiSettings| s.out_dir = "D:\\x".into(),
            |s: &mut GuiSettings| s.out_prefix = "SCOVN".into(),
            |s: &mut GuiSettings| s.brand_sel = "sco-hos".into(),
            |s: &mut GuiSettings| s.mouse_fx.cursor_scale = 150,
        ] {
            let mut b = a.clone();
            mutate(&mut b);
            assert_ne!(a, b);
        }
    }
}

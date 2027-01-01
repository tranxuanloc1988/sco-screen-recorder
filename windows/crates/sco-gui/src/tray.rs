//! F5 system tray + F4 global hotkeys — one Win32 message-pump thread.
//!
//! Approach: raw `Shell_NotifyIconW` on a hidden top-level window
//! instead of the `tray-icon` crate — zero new deps (the windows-rs
//! features needed are already in the workspace surface) and it shares
//! the hotkey thread's GetMessageW pump. A message-only window would be
//! smaller, but those do NOT receive broadcast messages — a normal
//! invisible window is required so the `TaskbarCreated` broadcast
//! reaches us for Explorer-restart recovery.
//!
//! Branding: the tray icon is generated at runtime from the embedded
//! logo RGBA (PNG decoded once via `eframe::icon_data`), composited with
//! a per-state badge, and handed to Shell via `CreateIconIndirect` —
//! six visual states, one icon slot (NIM_ADD once, NIM_MODIFY after).
//! The EXE icon itself comes from the `1 ICON` resource embedded by
//! build.rs, which covers taskbar / alt-tab / taskmgr / shortcuts.
//!
//! Events flow GUI←thread via `UiEvent` channel (the egui loop drains
//! it); GUI→thread via `TrayCmd` channel + a wake PostMessageW.

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{mpsc, Arc};

use std::time::Instant;

use eframe::egui;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetMessageW, GetSystemMetrics, KillTimer, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, SetTimer,
    SetWindowDisplayAffinity, SetWindowsHookExW, ShowWindow, TrackPopupMenu, TranslateMessage,
    UnhookWindowsHookEx, UpdateLayeredWindow, HICON, HMENU, ICONINFO, MB_ICONINFORMATION,
    MENU_ITEM_FLAGS, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, MSLLHOOKSTRUCT,
    SM_CXSMICON, SW_SHOWNA, TPM_NONOTIFY, TPM_RETURNCMD, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE,
    WH_MOUSE_LL, WINDOW_EX_STYLE, WM_APP, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_NCHITTEST, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_OVERLAPPED, WS_POPUP,
};

const WM_TRAYICON: u32 = WM_APP + 1;
/// Wake posted by `TrayHandle` so the pump drains the command queue.
const WM_TRAYCMD: u32 = WM_APP + 2;
/// "Show the main window" — posted by a second instance (single-
/// instance IPC). The running copy turns it into `UiEvent::Show`, so
/// the unhide goes through the app's own bookkeeping (root_hidden).
pub const WM_SHOW_MAIN: u32 = WM_APP + 3;

/// Window class of this pump's hidden window — the discovery key a
/// second instance FindWindowW's to reach `WM_SHOW_MAIN`. Keep in
/// sync with the `w!` literal used at CreateWindowExW below.
pub const TRAY_CLASS_NAME: &str = "ScoScreenRecorderTray";

/// Title of the mouse-fx overlay window — the toolbar z-order
/// watchdog (`start_toolbar_topmost_watchdog` in main.rs) resolves it
/// by exact title + pid for its topmost re-raise, so keep in sync
/// with the CreateWindowExW title in `fx_window`.
pub const FX_OVERLAY_TITLE: &str = "SCO Mouse FX";

const TRAY_UID: u32 = 1;

/// Fixed tray-icon identity {F6A4C2D8-3B7E-4A91-9C5D-0E8F2B1A6D74}.
///
/// With `NIF_GUID` Windows keys the notification-area entry on
/// (exe path, guidItem) instead of (hWnd, uID) — without it every
/// launch's fresh hwnd mints a NEW cached entry under
/// Settings ▸ Taskbar ▸ other system tray icons (the accumulating
/// duplicate "SCO Screen Recorder" rows the owner reported). A GUID
/// makes the icon identity stable across restarts, hwnd generations
/// and TaskbarCreated re-adds.
///
/// ⚠ NEVER CHANGE THIS VALUE. A new GUID abandons the user's saved
/// visibility choice, orphans the old Settings entry and starts a
/// fresh one. (Windows still lists one entry PER EXE PATH — that
/// part is unavoidable OS bookkeeping, not ours.)
const TRAY_GUID: GUID = GUID::from_u128(0xf6a4c2d8_3b7e_4a91_9c5d_0e8f2b1a6d74);
const IDM_OPEN: usize = 1001;
const IDM_START: usize = 1002;
const IDM_PAUSE: usize = 1003;
const IDM_RESUME: usize = 1004;
const IDM_STOP: usize = 1005;
const IDM_PREVIEW: usize = 1006;
const IDM_MIC: usize = 1007;
const IDM_OUTPUT: usize = 1008;
const IDM_SETTINGS: usize = 1009;
const IDM_ABOUT: usize = 1010;
const IDM_EXIT: usize = 1011;

const ID_HOTKEY_START_STOP: i32 = 1;
const ID_HOTKEY_PAUSE_RESUME: i32 = 2;
const VK_R: u32 = 0x52;
const VK_P: u32 = 0x50;

/// Logo source for the runtime-composited tray icons. 128px is enough:
/// tray icons render at SM_CXSMICON (16–32 px by DPI).
const ICON_PNG: &[u8] = include_bytes!("../assets/128x128.png");

/// Events delivered to the egui app thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// Ctrl+Alt+R or tray "Start/Stop".
    StartStop,
    /// Ctrl+Alt+P or tray Pause/Resume.
    PauseResume,
    /// Tray "Open app" / "Settings" / left-click / double-click.
    Show,
    /// Tray "Toggle Camera Preview".
    ToggleCamPreview,
    /// Tray "Toggle Microphone".
    ToggleMic,
    /// Tray "Open output folder".
    OpenOutput,
    /// Tray "Exit".
    Exit,
}

/// Live mouse-fx overlay config — the GUI maps output-px sizes to
/// SCREEN px (captured-source→output ratio) before sending, so the
/// pump thread's layered window can rasterize with no further
/// context. Mirrors the compositor's mousefx visuals (same radius /
/// ring_progress math).
#[derive(Clone, Copy, Debug)]
pub struct FxCfg {
    /// Halo disc: rgb + alpha (0-255) + radius in screen px.
    pub halo: Option<([u8; 3], u8, f32)>,
    /// Click ripples enabled (either button) — gates the LL hook's
    /// ring capture.
    pub clicks_on: bool,
    /// Left/right click ring colors.
    pub click_left_rgb: [u8; 3],
    pub click_right_rgb: [u8; 3],
    /// Max ring radius in screen px (compositor's 30px·size%).
    pub ring_max_px: f32,
    /// Ring stroke width in screen px (compositor uses 3 output px).
    pub ring_stroke_px: f32,
    /// Ripple lifetime in ms.
    pub ring_dur_ms: u32,
}

/// Engine visual states shown on the tray icon + used for menu
/// enablement. The GUI maps `recorder_core::State` onto these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayVisual {
    Ready = 0,
    Preparing = 1,
    Recording = 2,
    Paused = 3,
    Finalizing = 4,
    Error = 5,
}

/// Snapshot of everything the tray needs to render state: badge icon,
/// menu item enablement, checkmarks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayState {
    pub visual: TrayVisual,
    pub cam_preview: bool,
    pub mic_enabled: bool,
}

/// All tray context-menu labels (localized; pushed on language change).
#[derive(Clone)]
pub struct MenuLabels {
    pub open: String,
    pub start: String,
    pub pause: String,
    pub resume: String,
    pub stop: String,
    pub toggle_preview: String,
    pub toggle_mic: String,
    pub open_output: String,
    pub settings: String,
    pub about: String,
    pub exit: String,
}

impl Default for MenuLabels {
    fn default() -> Self {
        Self {
            open: "Open app".into(),
            start: "Start recording".into(),
            pause: "Pause".into(),
            resume: "Resume".into(),
            stop: "Stop recording".into(),
            toggle_preview: "Camera preview".into(),
            toggle_mic: "Microphone".into(),
            open_output: "Open output folder".into(),
            settings: "Settings".into(),
            about: "About".into(),
            exit: "Exit".into(),
        }
    }
}

/// GUI→tray-thread commands.
pub enum TrayCmd {
    SetTooltip(String),
    SetMenu(Box<MenuLabels>),
    /// Engine state + toggle checkmarks — drives icon + menu enablement.
    SetState(TrayState),
    /// Live mouse-fx overlay: `Some(cfg)` shows/updates the pump
    /// thread's per-pixel-alpha layered window, `None` hides it. Only
    /// sent on state flips — the window tracks the cursor on its own
    /// timer with no further GUI traffic.
    SetMouseFx(Option<FxCfg>),
    /// Remove the icon and quit the pump thread.
    Shutdown,
}

/// Which menu items are enabled for a given visual state. Pure fn —
/// unit-tested headless.
fn menu_enable(v: TrayVisual) -> [bool; 5] {
    // [start, pause, resume, stop, mic]
    [
        matches!(v, TrayVisual::Ready | TrayVisual::Error),
        v == TrayVisual::Recording,
        v == TrayVisual::Paused,
        matches!(v, TrayVisual::Recording | TrayVisual::Paused),
        !matches!(
            v,
            TrayVisual::Recording
                | TrayVisual::Paused
                | TrayVisual::Preparing
                | TrayVisual::Finalizing
        ),
    ]
}

/// Optional white glyph drawn inside the state badge.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    None,
    /// Pause: two vertical bars.
    Bars,
    /// Error: X cross.
    Cross,
}

/// Badge color + glyph per visual state (bottom-right dot, ~30% of
/// icon). Ready carries no badge — the plain logo is the idle look.
fn badge_style(v: TrayVisual) -> Option<([u8; 3], Glyph)> {
    match v {
        TrayVisual::Ready => None,
        TrayVisual::Preparing => Some(([0xF0, 0x9A, 0x00], Glyph::None)), // amber
        TrayVisual::Recording => Some(([0xE0, 0x30, 0x30], Glyph::None)), // red
        TrayVisual::Paused => Some(([0xF5, 0xC5, 0x00], Glyph::Bars)),    // yellow
        TrayVisual::Finalizing => Some(([0x30, 0x90, 0xE0], Glyph::None)), // blue
        TrayVisual::Error => Some(([0xB0, 0x10, 0x10], Glyph::Cross)),    // dark red + X
    }
}

/// Box-average downscale of an RGBA buffer. Each dest pixel averages
/// the integer source rect it maps to — exact for integral ratios
/// (128→16 = 8×8 box); degenerates to nearest on upscales.
fn downscale_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return out;
    }
    for dy in 0..dh {
        let y0 = (dy * sh) / dh;
        let y1 = (((dy + 1) * sh).div_ceil(dh)).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = (dx * sw) / dw;
            let x1 = (((dx + 1) * sw).div_ceil(dw)).max(x0 + 1).min(sw);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * sw + sx) * 4) as usize;
                    r += src[i] as u64;
                    g += src[i + 1] as u64;
                    b += src[i + 2] as u64;
                    a += src[i + 3] as u64;
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = ((dy * dw + dx) * 4) as usize;
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
            out[o + 3] = (a / n) as u8;
        }
    }
    out
}

/// Composite a filled status badge (dark-outlined colored dot, optional
/// white glyph) onto the bottom-right of an RGBA icon buffer.
fn composite_badge(px: &mut [u8], w: u32, h: u32, rgb: [u8; 3], glyph: Glyph) {
    if w < 8 || h < 8 {
        return; // too small for a readable badge — keep the base icon
    }
    let (wf, hf) = (w as f32, h as f32);
    let r = wf * 0.30;
    let (cx, cy) = (wf - r - 0.5, hf - r - 0.5);
    let dark = [0x20u8, 0x20, 0x20, 0xFFu8];
    let fill = [rgb[0], rgb[1], rgb[2], 0xFF];
    for y in 0..h {
        for x in 0..w {
            let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
            if d > r + 1.0 {
                continue;
            }
            let o = ((y * w + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&if d > r - 1.0 { dark } else { fill });
        }
    }
    // Glyph pixels are white inside the badge, inset by ~35% of r.
    let inside = |x: u32, y: u32| -> bool {
        ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() <= r - 2.0
    };
    let paint = |px: &mut [u8], x: u32, y: u32| {
        if x < w && y < h && inside(x, y) {
            let o = ((y * w + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        }
    };
    match glyph {
        Glyph::None => {}
        Glyph::Bars => {
            let bw = (r * 0.28).max(1.0) as i32;
            let bh = (r * 0.9).max(2.0) as i32;
            let gap = (r * 0.32).max(1.0) as i32;
            let (ix, iy) = (cx as i32, cy as i32);
            for dy in -bh / 2..=bh / 2 {
                for bx in [-gap, gap] {
                    for dx in -bw / 2..=bw / 2 {
                        paint(px, (ix + bx + dx) as u32, (iy + dy) as u32);
                    }
                }
            }
        }
        Glyph::Cross => {
            let arm = (r * 0.55).max(2.0) as i32;
            let (ix, iy) = (cx as i32, cy as i32);
            for d in -arm..=arm {
                for t in -1i32..=1 {
                    paint(px, (ix + d) as u32, (iy + d + t) as u32);
                    paint(px, (ix + d) as u32, (iy - d + t) as u32);
                }
            }
        }
    }
}

thread_local! {
    static EV_TX: RefCell<Option<mpsc::Sender<UiEvent>>> = const { RefCell::new(None) };
    static CMD_RX: RefCell<Option<mpsc::Receiver<TrayCmd>>> = const { RefCell::new(None) };
    static EV_CTX: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
    static MENU_LABELS: RefCell<MenuLabels> = RefCell::new(MenuLabels::default());
    static TRAY_STATE: Cell<TrayState> = const {
        Cell::new(TrayState {
            visual: TrayVisual::Ready,
            cam_preview: false,
            mic_enabled: false,
        })
    };
    static HAS_ICON: Cell<bool> = const { Cell::new(false) };
    /// Per-state HICON cache (index = TrayVisual as usize).
    static ICONS: RefCell<[Option<HICON>; 6]> = const { RefCell::new([None; 6]) };
    /// Decoded logo RGBA + dims — decoded once from ICON_PNG.
    static BASE_RGBA: RefCell<Option<(Vec<u8>, u32, u32)>> = const { RefCell::new(None) };
    /// Last tooltip for TaskbarCreated re-add.
    static LAST_TIP: RefCell<String> = const { RefCell::new(String::new()) };
    /// Registered "TaskbarCreated" broadcast message id (0 = failed).
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// Live mouse-fx overlay state — `Some` while the layered window
    /// is up (TrayCmd::SetMouseFx). The hook proc only records click
    /// ripples while cfg.clicks_on.
    static FX_CFG: RefCell<Option<FxCfg>> = const { RefCell::new(None) };
    /// Overlay window hwnd (0 = not created yet).
    static FX_HWND: Cell<isize> = const { Cell::new(0) };
    /// Active click ripples — (x, y, left, t0) in virtual-desktop px.
    static FX_RINGS: RefCell<Vec<(i32, i32, bool, Instant)>> = const { RefCell::new(Vec::new()) };
    /// Overlay DIB + memory DC — (hdc, hbm, old_obj, bits, w, h).
    static FX_DIB: RefCell<Option<FxDib>> = const { RefCell::new(None) };
}

/// Handle kept by the app — sends commands + wakes the pump.
#[derive(Clone)]
pub struct TrayHandle {
    tx: mpsc::Sender<TrayCmd>,
    hwnd: Arc<AtomicIsize>,
}

impl TrayHandle {
    fn send(&self, cmd: TrayCmd) {
        if self.tx.send(cmd).is_ok() {
            let h = self.hwnd.load(Ordering::SeqCst);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as _)), WM_TRAYCMD, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    pub fn set_tooltip(&self, tip: String) {
        self.send(TrayCmd::SetTooltip(tip));
    }

    pub fn set_menu(&self, labels: MenuLabels) {
        self.send(TrayCmd::SetMenu(Box::new(labels)));
    }

    pub fn set_state(&self, st: TrayState) {
        self.send(TrayCmd::SetState(st));
    }

    pub fn shutdown(&self) {
        self.send(TrayCmd::Shutdown);
    }

    /// Show/update (`Some`) or hide (`None`) the live mouse-fx
    /// overlay — a per-pixel-alpha layered window owned by the pump
    /// thread (true click-through + WDA_EXCLUDEFROMCAPTURE, which an
    /// egui transparent viewport cannot combine on Windows).
    pub fn set_mouse_fx(&self, cfg: Option<FxCfg>) {
        self.send(TrayCmd::SetMouseFx(cfg));
    }
}

/// Dropping the last-handle app path must not orphan the pump thread
/// or leave a ghost icon — best-effort shutdown (channel may be gone).
impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn emit(ev: UiEvent, ctx: &egui::Context) {
    EV_TX.with(|tx| {
        if let Some(tx) = &*tx.borrow() {
            let _ = tx.send(ev);
        }
    });
    // Wake egui — it sleeps when unfocused/hidden.
    ctx.request_repaint();
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fill_tip(dst: &mut [u16; 128], s: &str) {
    dst.fill(0);
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(127)) {
        *d = c;
    }
}

/// Shared NOTIFYICONDATAW identity: once an icon is registered with a
/// GUID, every NIM_* call must carry `NIF_GUID` + the same `guidItem`
/// for the shell to find it (hWnd/uID are then ignored for identity,
/// though hWnd still receives the callback messages). Callers `|=`
/// their field flags on top of `NIF_GUID`.
fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_GUID,
        guidItem: TRAY_GUID,
        ..Default::default()
    }
}

/// Decoded logo RGBA, cached. `None` on decode failure (never — the
/// asset is compile-time — but never panic on the pump thread).
fn base_rgba() -> Option<(Vec<u8>, u32, u32)> {
    BASE_RGBA.with(|b| {
        let mut b = b.borrow_mut();
        if b.is_none() {
            match eframe::icon_data::from_png_bytes(ICON_PNG) {
                Ok(ic) => *b = Some((ic.rgba, ic.width, ic.height)),
                Err(e) => {
                    sco_log::slog!("tray: logo decode failed: {e}");
                    return None;
                }
            }
        }
        b.clone()
    })
}

/// Build an HICON from RGBA pixels: 32bpp top-down DIB (premultiplied
/// BGRA) + monochrome mask where bit=1 marks transparent pixels.
unsafe fn hicon_from_rgba(rgba: &[u8], w: u32, h: u32) -> Option<HICON> {
    if w == 0 || h == 0 || rgba.len() != (w * h * 4) as usize {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbm_color =
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
    if hbm_color.is_invalid() || bits.is_null() {
        sco_log::slog!("tray: CreateDIBSection failed");
        return None;
    }
    let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
    for (i, c) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let (r, g, b, a) = (c[0] as u32, c[1] as u32, c[2] as u32, c[3] as u32);
        // Premultiplied BGRA.
        dst[i * 4] = ((b * a + 127) / 255) as u8;
        dst[i * 4 + 1] = ((g * a + 127) / 255) as u8;
        dst[i * 4 + 2] = ((r * a + 127) / 255) as u8;
        dst[i * 4 + 3] = a as u8;
    }
    // AND mask rows are 32-bit aligned; bit set = transparent.
    let row = (w.div_ceil(32)) * 4;
    let mut mask = vec![0u8; (row * h) as usize];
    for y in 0..h {
        for x in 0..w {
            if rgba[((y * w + x) * 4 + 3) as usize] < 128 {
                mask[(y * row + x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
    }
    let hbm_mask = CreateBitmap(w as i32, h as i32, 1, 1, Some(mask.as_ptr() as _));
    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = CreateIconIndirect(&info);
    let _ = DeleteObject(hbm_color.into());
    let _ = DeleteObject(hbm_mask.into());
    match hicon {
        Ok(h) if !h.is_invalid() => Some(h),
        Ok(_) => None,
        Err(e) => {
            sco_log::slog!("tray: CreateIconIndirect failed: {e}");
            None
        }
    }
}

/// HICON for a visual state — base logo downscaled to the tray size
/// with the state badge composited; cached per state.
fn state_icon(v: TrayVisual) -> HICON {
    ICONS.with(|icons| {
        let idx = v as usize;
        if let Some(h) = icons.borrow()[idx] {
            return h;
        }
        let h = (|| unsafe {
            let (base, sw, sh) = base_rgba()?;
            let isz = GetSystemMetrics(SM_CXSMICON).clamp(16, 64) as u32;
            let mut px = downscale_rgba(&base, sw, sh, isz, isz);
            if let Some((rgb, glyph)) = badge_style(v) {
                composite_badge(&mut px, isz, isz, rgb, glyph);
            }
            hicon_from_rgba(&px, isz, isz)
        })()
        .unwrap_or_default();
        if !h.is_invalid() {
            icons.borrow_mut()[idx] = Some(h);
        } else {
            sco_log::slog!("tray: state icon build failed for {v:?}");
        }
        h
    })
}

/// NIM_* with failure logging (existing eprintln pattern).
fn notify(msg: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE, nid: &NOTIFYICONDATAW) {
    unsafe {
        if !Shell_NotifyIconW(msg, nid).as_bool() {
            let e = windows::core::Error::from_thread();
            sco_log::slog!("tray: Shell_NotifyIconW({msg:?}) failed: {e}");
        }
    }
}

/// (Re)add the icon — initial add + TaskbarCreated recovery.
fn tray_add(hwnd: HWND) {
    let st = TRAY_STATE.with(|s| s.get());
    let mut nid = base_nid(hwnd);
    // dwState/dwStateMask stay 0 → icon is added VISIBLE (no
    // NIS_HIDDEN); the user's Settings visibility toggle is theirs.
    nid.uFlags |= NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAYICON;
    nid.hIcon = state_icon(st.visual);
    let tip = LAST_TIP.with(|t| t.borrow().clone());
    fill_tip(
        &mut nid.szTip,
        if tip.is_empty() {
            "SCO Screen Recorder V3"
        } else {
            tip.as_str()
        },
    );
    notify(NIM_ADD, &nid);
    HAS_ICON.with(|f| f.set(true));
}

/// hWnd/uID identify the icon for NIM_DELETE — needs the real hwnd.
fn tray_remove(hwnd: HWND) {
    if HAS_ICON.with(|f| f.get()) {
        notify(NIM_DELETE, &base_nid(hwnd));
    }
    HAS_ICON.with(|f| f.set(false));
}

/// Swap the displayed icon for a new visual state.
fn apply_state(hwnd: HWND, st: TrayState) {
    TRAY_STATE.with(|s| s.set(st));
    if HAS_ICON.with(|f| f.get()) {
        let mut nid = base_nid(hwnd);
        nid.uFlags |= NIF_ICON;
        nid.hIcon = state_icon(st.visual);
        notify(NIM_MODIFY, &nid);
    }
}

/// Drain pending TrayCmds — called on every WM_TRAYCMD wake and once
/// after the window exists (covers sends that raced window creation).
fn drain_cmds(hwnd: HWND) {
    CMD_RX.with(|rx| {
        if let Some(rx) = &*rx.borrow() {
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    TrayCmd::SetTooltip(tip) => {
                        LAST_TIP.with(|t| *t.borrow_mut() = tip.clone());
                        if HAS_ICON.with(|f| f.get()) {
                            let mut nid = base_nid(hwnd);
                            nid.uFlags |= NIF_TIP;
                            fill_tip(&mut nid.szTip, &tip);
                            notify(NIM_MODIFY, &nid);
                        }
                    }
                    TrayCmd::SetMenu(labels) => {
                        MENU_LABELS.with(|l| *l.borrow_mut() = *labels);
                    }
                    TrayCmd::SetState(st) => apply_state(hwnd, st),
                    TrayCmd::SetMouseFx(cfg) => apply_fx_cfg(hwnd, cfg),
                    TrayCmd::Shutdown => unsafe {
                        let _ = DestroyWindow(hwnd);
                        PostQuitMessage(0);
                    },
                }
            }
        }
    });
}

fn append_item(menu: HMENU, flags: u32, id: usize, label: &str) {
    let ws = wide(label);
    unsafe {
        let _ = AppendMenuW(menu, MENU_ITEM_FLAGS(flags), id, PCWSTR(ws.as_ptr()));
    }
}

fn show_tray_menu(hwnd: HWND, ctx: &egui::Context) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let st = TRAY_STATE.with(|s| s.get());
        let [en_start, en_pause, en_resume, en_stop, en_mic] = menu_enable(st.visual);
        let l = MENU_LABELS.with(|l| l.borrow().clone());
        let add = |flags: u32, id: usize, label: &str| append_item(menu, flags, id, label);
        add(MF_STRING.0, IDM_OPEN, &l.open);
        let _ = SetMenuDefaultItem(menu, IDM_OPEN as u32, 0);
        add(MF_SEPARATOR.0, 0, "");
        add(
            MF_STRING.0 | if en_start { 0 } else { MF_GRAYED.0 },
            IDM_START,
            &l.start,
        );
        add(
            MF_STRING.0 | if en_pause { 0 } else { MF_GRAYED.0 },
            IDM_PAUSE,
            &l.pause,
        );
        add(
            MF_STRING.0 | if en_resume { 0 } else { MF_GRAYED.0 },
            IDM_RESUME,
            &l.resume,
        );
        add(
            MF_STRING.0 | if en_stop { 0 } else { MF_GRAYED.0 },
            IDM_STOP,
            &l.stop,
        );
        add(MF_SEPARATOR.0, 0, "");
        add(
            MF_STRING.0 | if st.cam_preview { MF_CHECKED.0 } else { 0 },
            IDM_PREVIEW,
            &l.toggle_preview,
        );
        add(
            MF_STRING.0
                | if st.mic_enabled { MF_CHECKED.0 } else { 0 }
                | if en_mic { 0 } else { MF_GRAYED.0 },
            IDM_MIC,
            &l.toggle_mic,
        );
        add(MF_SEPARATOR.0, 0, "");
        add(MF_STRING.0, IDM_OUTPUT, &l.open_output);
        add(MF_STRING.0, IDM_SETTINGS, &l.settings);
        add(MF_STRING.0, IDM_ABOUT, &l.about);
        add(MF_SEPARATOR.0, 0, "");
        add(MF_STRING.0, IDM_EXIT, &l.exit);
        // Required so the popup dismisses when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        match cmd.0 as usize {
            IDM_OPEN | IDM_SETTINGS => emit(UiEvent::Show, ctx),
            IDM_START | IDM_STOP => emit(UiEvent::StartStop, ctx),
            IDM_PAUSE | IDM_RESUME => emit(UiEvent::PauseResume, ctx),
            IDM_PREVIEW => emit(UiEvent::ToggleCamPreview, ctx),
            IDM_MIC => emit(UiEvent::ToggleMic, ctx),
            IDM_OUTPUT => emit(UiEvent::OpenOutput, ctx),
            IDM_ABOUT => {
                let text = wide(&format!(
                    "SCO Screen Recorder V3\nversion {}",
                    env!("CARGO_PKG_VERSION")
                ));
                let cap = wide("SCO Screen Recorder");
                let _ = MessageBoxW(
                    Some(hwnd),
                    PCWSTR(text.as_ptr()),
                    PCWSTR(cap.as_ptr()),
                    MB_ICONINFORMATION,
                );
            }
            IDM_EXIT => emit(UiEvent::Exit, ctx),
            _ => {}
        }
    }
}

// ---- Live mouse-fx overlay (halo + click ripples) ------------------
//
// An egui viewport can't be BOTH click-through and per-pixel-alpha on
// Windows: mouse-passthrough adds WS_EX_LAYERED, and layered windows
// composite via UpdateLayeredWindow's DIB, ignoring GL framebuffer
// alpha. So the overlay is a small NATIVE window owned by this pump
// thread: WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE |
// WS_EX_TOPMOST + WDA_EXCLUDEFROMCAPTURE, redrawn ~30fps from WM_TIMER
// (cursor tracking + ripple animation) — no egui round-trip per move.
const FX_TIMER_ID: usize = 3;
const FX_TIMER_MS: u32 = 33;

/// Overlay backing store — (mem DC, DIB, object the DC originally
/// held, DIB bits pointer, w, h).
type FxDib = (HDC, HBITMAP, isize, *mut u8, i32, i32);

/// Rasterize the halo + live ripples into a premultiplied BGRA buffer.
/// Window-relative coords; `half` = window center offset.
fn fx_rasterize(buf: &mut [u8], w: i32, h: i32, cfg: &FxCfg, origin: (i32, i32), now: Instant) {
    buf.fill(0);
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    /// Src-over blend of a coverage-weighted pixel into premultiplied
    /// BGRA: dst = src*cov + dst*(1-cov) per channel (alpha too).
    fn blend(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: [u8; 3], cov: f32) {
        if x < 0 || y < 0 || x >= w || y >= h || cov <= 0.0 {
            return;
        }
        let cov = cov.min(1.0);
        let o = ((y * w + x) * 4) as usize;
        for i in 0..4 {
            let s = if i == 3 {
                255.0
            } else {
                rgb[[2, 1, 0][i]] as f32
            };
            buf[o + i] = (s * cov + buf[o + i] as f32 * (1.0 - cov)) as u8;
        }
    }
    FX_RINGS.with(|rings| {
        let dur = (cfg.ring_dur_ms.max(1) as f32) / 1000.0;
        rings.borrow_mut().retain(|r| {
            let p = now.duration_since(r.3).as_secs_f32() / dur;
            p < 1.0
        });
        for y in 0..h {
            for x in 0..w {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                // Halo — filled disc, soft 1px edge.
                if let Some((rgb, a, r)) = cfg.halo {
                    let cov = ((r + 0.5) - d).clamp(0.0, 1.0) * a as f32 / 255.0;
                    blend(buf, w, h, x, y, rgb, cov);
                }
            }
        }
        // Ripples — ring_progress: rf = 0.15+0.85p, alpha = (1-p)·230.
        for rg in rings.borrow().iter() {
            let p = now.duration_since(rg.3).as_secs_f32() / dur;
            if !(0.0..1.0).contains(&p) {
                continue;
            }
            let rgb = if rg.2 {
                cfg.click_left_rgb
            } else {
                cfg.click_right_rgb
            };
            let rr = (0.15 + 0.85 * p) * cfg.ring_max_px;
            let a = (1.0 - p) * 230.0 / 255.0;
            let (lx, ly) = ((rg.0 - origin.0) as f32, (rg.1 - origin.1) as f32);
            let half_st = cfg.ring_stroke_px / 2.0;
            let (x0, x1) = (
                (lx - rr - half_st - 1.0) as i32,
                (lx + rr + half_st + 1.0) as i32,
            );
            let (y0, y1) = (
                (ly - rr - half_st - 1.0) as i32,
                (ly + rr + half_st + 1.0) as i32,
            );
            for y in y0.max(0)..y1.min(h) {
                for x in x0.max(0)..x1.min(w) {
                    let d = ((x as f32 - lx).powi(2) + (y as f32 - ly).powi(2)).sqrt();
                    let cov = ((half_st + 0.5) - (d - rr).abs()).clamp(0.0, 1.0) * a;
                    blend(buf, w, h, x, y, rgb, cov);
                }
            }
        }
    });
}

/// Push the rendered DIB to the overlay window at `origin` — position
/// and per-pixel alpha in one call (no separate SetWindowPos needed).
unsafe fn fx_present(hwnd: HWND, w: i32, h: i32, origin: (i32, i32)) {
    FX_DIB.with(|d| {
        if let Some((hdc, _, _, _, _, _)) = &*d.borrow() {
            let dst = POINT {
                x: origin.0,
                y: origin.1,
            };
            let size = SIZE { cx: w, cy: h };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(*hdc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    });
}

/// (Re)create the DIB + memory DC at the needed size.
unsafe fn fx_dib_ensure(w: i32, h: i32) -> Option<*mut u8> {
    FX_DIB.with(|d| {
        let mut d = d.borrow_mut();
        if let Some((_, _, _, bits, dw, dh)) = &*d {
            if *dw == w && *dh == h {
                return Some(*bits);
            }
        }
        // Size changed (or first frame) — drop the old pair.
        if let Some((hdc, hbm, old, _, _, _)) = d.take() {
            SelectObject(hdc, HBITMAP(old as _).into());
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(hdc);
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm =
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        let hdc = CreateCompatibleDC(None);
        if hbm.is_invalid() || hdc.is_invalid() || bits.is_null() {
            sco_log::slog!("fx: DIB alloc failed");
            return None;
        }
        let old = SelectObject(hdc, hbm.into());
        *d = Some((hdc, hbm, old.0 as isize, bits as *mut u8, w, h));
        Some(bits as *mut u8)
    })
}

/// One overlay frame: move to cursor, rasterize fx, present.
unsafe fn fx_tick(hwnd: HWND) {
    let Some(cfg) = FX_CFG.with(|c| *c.borrow()) else {
        return;
    };
    let mut pt = POINT::default();
    if GetCursorPos(&mut pt).is_err() {
        return;
    }
    let halo_r = cfg.halo.map(|h| h.2).unwrap_or(0.0);
    let half = (halo_r.max(cfg.ring_max_px) + cfg.ring_stroke_px / 2.0 + 6.0)
        .clamp(24.0, 320.0)
        .ceil() as i32;
    let (w, h) = (half * 2, half * 2);
    let origin = (pt.x - half, pt.y - half);
    let Some(bits) = fx_dib_ensure(w, h) else {
        return;
    };
    let buf = std::slice::from_raw_parts_mut(bits, (w * h * 4) as usize);
    fx_rasterize(buf, w, h, &cfg, origin, Instant::now());
    fx_present(hwnd, w, h, origin);
}

/// Create the overlay window if needed; returns its hwnd.
unsafe fn fx_window() -> Option<HWND> {
    let cur = FX_HWND.with(|h| h.get());
    if cur != 0 {
        return Some(HWND(cur as _));
    }
    let inst = GetModuleHandleW(None).unwrap_or_default();
    let cls = w!("ScoMouseFxOverlay");
    let wc = WNDCLASSW {
        hInstance: inst.into(),
        lpszClassName: cls,
        lpfnWndProc: Some(fx_wndproc),
        ..Default::default()
    };
    RegisterClassW(&wc);
    let title_w: Vec<u16> = FX_OVERLAY_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(
            WS_EX_LAYERED.0
                | WS_EX_TRANSPARENT.0
                | WS_EX_NOACTIVATE.0
                | WS_EX_TOPMOST.0
                | WS_EX_TOOLWINDOW.0,
        ),
        cls,
        PCWSTR(title_w.as_ptr()),
        WS_POPUP,
        0,
        0,
        8,
        8,
        None,
        None,
        Some(inst.into()),
        None,
    )
    .ok()?;
    // Excluded from our own screen capture — same rule as every
    // other recorder window (hard rule in AGENTS.md).
    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    SetTimer(Some(hwnd), FX_TIMER_ID, FX_TIMER_MS, None);
    let _ = ShowWindow(hwnd, SW_SHOWNA);
    FX_HWND.with(|c| c.set(hwnd.0 as isize));
    Some(hwnd)
}

/// Overlay wndproc — only the redraw timer matters; all input passes
/// through via WS_EX_TRANSPARENT | WS_EX_LAYERED hit-testing.
/// WM_NCHITTEST → HTTRANSPARENT is the hard guarantee: WS_EX_TRANSPARENT
/// only yields to same-thread sibling windows — for other processes'
/// windows the layered alpha governs, and the semi-transparent halo
/// pixels otherwise swallow every click under the cursor.
unsafe extern "system" fn fx_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(-1); // HTTRANSPARENT
    }
    if msg == WM_TIMER && wparam.0 == FX_TIMER_ID {
        fx_tick(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        let _ = KillTimer(Some(hwnd), FX_TIMER_ID);
        FX_HWND.with(|c| c.set(0));
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// TrayCmd::SetMouseFx — show/hide the overlay on cfg flips.
fn apply_fx_cfg(tray_hwnd: HWND, cfg: Option<FxCfg>) {
    let _ = tray_hwnd;
    let changed = FX_CFG.with(|c| {
        let mut c = c.borrow_mut();
        let new_is = cfg.is_some();
        let was = c.is_some();
        *c = cfg;
        new_is != was
    });
    if let Some(c) = cfg {
        if !c.clicks_on {
            FX_RINGS.with(|r| r.borrow_mut().clear());
        }
        unsafe {
            if let Some(h) = fx_window() {
                let _ = ShowWindow(h, SW_SHOWNA); // no-op if already up
            }
        }
    } else if changed {
        // Hide — keep hwnd + DIB cached for the next session.
        let h = FX_HWND.with(|h| h.get());
        if h != 0 {
            unsafe {
                let _ = ShowWindow(
                    HWND(h as _),
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                );
            }
        }
        FX_RINGS.with(|r| r.borrow_mut().clear());
    }
}

/// Low-level mouse hook for the GUI's live-fx overlay — installed on
/// THIS pump thread (it owns the GetMessageW loop the hook needs to be
/// serviced). Button-downs become overlay ripples while the overlay is
/// live with click fx on; moves pass straight through (the overlay
/// polls GetCursorPos on its timer — no per-move work here).
/// This is SEPARATE from the engine's own WH_MOUSE_LL (capture-screen's
/// MouseHook feeds the compositor's click queue) — two hooks coexist.
unsafe extern "system" fn mouse_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let on = FX_CFG.with(|c| c.borrow().is_some_and(|c| c.clicks_on));
        if on {
            let msg = wparam.0 as u32;
            if msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN {
                let pt = (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt;
                FX_RINGS.with(|r| {
                    let mut r = r.borrow_mut();
                    if r.len() >= 32 {
                        r.remove(0);
                    }
                    r.push((pt.x, pt.y, msg == WM_LBUTTONDOWN, Instant::now()));
                });
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TRAYICON {
        // uVersion stays 0 → lParam carries the mouse message id.
        match lparam.0 as u32 {
            // Left click restores the window (dblclk still works — the
            // second click is just another Show).
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => EV_CTX.with(|c| {
                if let Some(c) = &*c.borrow() {
                    emit(UiEvent::Show, c);
                }
            }),
            WM_RBUTTONUP => EV_CTX.with(|c| {
                if let Some(c) = &*c.borrow() {
                    show_tray_menu(hwnd, c);
                }
            }),
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == WM_TRAYCMD {
        drain_cmds(hwnd);
        return LRESULT(0);
    }
    // Second instance asked us to surface the main window — route it
    // through the normal Show event so the GUI's hidden bookkeeping
    // (root_hidden → WM_PAINT pump) stays consistent.
    if msg == WM_SHOW_MAIN {
        EV_CTX.with(|c| {
            if let Some(c) = &*c.borrow() {
                emit(UiEvent::Show, c);
            }
        });
        return LRESULT(0);
    }
    // Explorer restarted → our icon slot died with it; re-add.
    if msg == TASKBAR_CREATED.with(|t| t.get()) && msg != 0 {
        tray_add(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        tray_remove(hwnd);
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Spawn the combined hotkey + tray pump. Returns the event receiver
/// and a handle for commands (tooltip/menu/state/shutdown).
pub fn spawn(ctx: egui::Context) -> (mpsc::Receiver<UiEvent>, TrayHandle) {
    let (ev_tx, ev_rx) = mpsc::channel::<UiEvent>();
    let (cmd_tx, cmd_rx) = mpsc::channel::<TrayCmd>();
    let hwnd_cell = Arc::new(AtomicIsize::new(0));
    let hwnd_cell2 = Arc::clone(&hwnd_cell);
    std::thread::spawn(move || unsafe {
        EV_TX.with(|t| *t.borrow_mut() = Some(ev_tx));
        EV_CTX.with(|t| *t.borrow_mut() = Some(ctx));
        CMD_RX.with(|t| *t.borrow_mut() = Some(cmd_rx));

        // F4 global hotkeys — bound to this thread's message queue.
        let mods = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
        let ok_r = RegisterHotKey(None, ID_HOTKEY_START_STOP, mods, VK_R).is_ok();
        let ok_p = RegisterHotKey(None, ID_HOTKEY_PAUSE_RESUME, mods, VK_P).is_ok();

        // WH_MOUSE_LL for the live mouse-fx overlay — same pump services
        // the callback; MOUSE_FX_ON gates forwarding (TrayCmd::SetMouseFx).
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), None, 0).ok();

        // Hidden TOP-LEVEL window (not HWND_MESSAGE): tray callback
        // target + menu anchor + TaskbarCreated broadcast receiver.
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("ScoScreenRecorderTray");
        let wc = WNDCLASSW {
            hInstance: inst.into(),
            lpszClassName: cls,
            lpfnWndProc: Some(wndproc),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            w!("ScoTray"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None, // no parent — still invisible (no WS_VISIBLE)
            None,
            Some(inst.into()),
            None,
        );
        if let Ok(hwnd) = hwnd {
            hwnd_cell2.store(hwnd.0 as isize, Ordering::SeqCst);
            TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w!("TaskbarCreated"))));

            tray_add(hwnd);

            // Drain commands queued before the hwnd was published.
            drain_cmds(hwnd);

            // If both hotkeys failed to register (already taken by
            // another app) the tray + app still work — non-fatal.
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_HOTKEY {
                    let ev = match msg.wParam.0 as i32 {
                        ID_HOTKEY_START_STOP => Some(UiEvent::StartStop),
                        ID_HOTKEY_PAUSE_RESUME => Some(UiEvent::PauseResume),
                        _ => None,
                    };
                    if let Some(ev) = ev {
                        EV_CTX.with(|c| {
                            if let Some(c) = &*c.borrow() {
                                emit(ev, c);
                            }
                        });
                    }
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            // Cleanup — reachable via Shutdown (DestroyWindow→WM_DESTROY)
            // and any pump exit. Idempotent (HAS_ICON guard).
            if let Some(h) = mouse_hook {
                let _ = UnhookWindowsHookEx(h);
            }
            tray_remove(hwnd);
            ICONS.with(|icons| {
                for h in icons.borrow_mut().iter_mut().flatten() {
                    let _ = DestroyIcon(*h);
                }
            });
            if ok_r {
                let _ = UnregisterHotKey(None, ID_HOTKEY_START_STOP);
            }
            if ok_p {
                let _ = UnregisterHotKey(None, ID_HOTKEY_PAUSE_RESUME);
            }
        }
    });
    (
        ev_rx,
        TrayHandle {
            tx: cmd_tx,
            hwnd: hwnd_cell,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_exact_integral_box() {
        // 4x4 → 2x2: each dest pixel averages a 2x2 block.
        let mut src = vec![0u8; 4 * 4 * 4];
        for i in 0..16 {
            src[i * 4] = i as u8; // r = index
            src[i * 4 + 3] = 255;
        }
        let out = downscale_rgba(&src, 4, 4, 2, 2);
        assert_eq!(out.len(), 16);
        // Top-left dest pixel averages src indices 0,1,4,5 = 2.5 → 2.
        assert_eq!(out[0], (1 + 4 + 5) / 4);
        assert_eq!(out[3], 255);
        // Bottom-right averages 10,11,14,15 = 12.
        assert_eq!(out[12], (10 + 11 + 14 + 15) / 4);
    }

    #[test]
    fn downscale_empty_is_safe() {
        assert!(downscale_rgba(&[], 0, 0, 4, 4).iter().all(|&b| b == 0));
        assert!(downscale_rgba(&[0; 16], 2, 2, 0, 0).is_empty());
    }

    #[test]
    fn badge_fills_bottom_right() {
        let (w, h) = (32u32, 32u32);
        let mut px = vec![0u8; (w * h * 4) as usize]; // fully transparent
        composite_badge(&mut px, w, h, [0xE0, 0x30, 0x30], Glyph::None);
        // Center of badge area is painted.
        let (bx, by) = ((w as f32 * 0.7) as u32, (h as f32 * 0.7) as u32);
        let o = ((by * w + bx) * 4) as usize;
        assert_eq!(px[o], 0xE0);
        assert_eq!(px[o + 3], 255);
        // Top-left corner untouched.
        assert_eq!(&px[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn badge_too_small_is_noop() {
        let mut px = vec![7u8; 4 * 4 * 4];
        let before = px.clone();
        composite_badge(&mut px, 4, 4, [255, 0, 0], Glyph::None);
        assert_eq!(px, before);
    }

    #[test]
    fn badge_glyph_paints_white() {
        let (w, h) = (48u32, 48u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        composite_badge(&mut px, w, h, [0xB0, 0x10, 0x10], Glyph::Cross);
        // The badge center is covered by the X glyph → white.
        let r = w as f32 * 0.30;
        let (cx, cy) = ((w as f32 - r - 0.5) as u32, (h as f32 - r - 0.5) as u32);
        let o = ((cy * w + cx) * 4) as usize;
        assert_eq!(&px[o..o + 4], &[0xFF, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn base_nid_carries_stable_guid_identity() {
        // NIF_GUID + fixed guidItem is what keeps Windows from minting
        // a new "other system tray icons" Settings entry per launch —
        // guard against a future refactor dropping it.
        let nid = base_nid(HWND::default());
        assert!(nid.uFlags.contains(NIF_GUID));
        assert_eq!(nid.guidItem, TRAY_GUID);
        assert_ne!(nid.guidItem, GUID::zeroed());
        assert_eq!(nid.uID, TRAY_UID);
    }

    #[test]
    fn menu_enable_mapping() {
        // [start, pause, resume, stop, mic]
        assert_eq!(
            menu_enable(TrayVisual::Ready),
            [true, false, false, false, true]
        );
        assert_eq!(
            menu_enable(TrayVisual::Preparing),
            [false, false, false, false, false]
        );
        assert_eq!(
            menu_enable(TrayVisual::Recording),
            [false, true, false, true, false]
        );
        assert_eq!(
            menu_enable(TrayVisual::Paused),
            [false, false, true, true, false]
        );
        assert_eq!(
            menu_enable(TrayVisual::Finalizing),
            [false, false, false, false, false]
        );
        assert_eq!(
            menu_enable(TrayVisual::Error),
            [true, false, false, false, true]
        );
    }

    #[test]
    fn every_state_has_a_style_or_none_ready() {
        for v in [
            TrayVisual::Ready,
            TrayVisual::Preparing,
            TrayVisual::Recording,
            TrayVisual::Paused,
            TrayVisual::Finalizing,
            TrayVisual::Error,
        ] {
            let style = badge_style(v);
            assert_eq!(style.is_none(), v == TrayVisual::Ready);
        }
    }
}

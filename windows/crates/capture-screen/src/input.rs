//! Live-cursor rasterization + low-level mouse hook — the input side
//! of compositor mouse effects.
//!
//! - `poll_cursor` / `CursorImageCache`: read the live pointer position
//!   and rasterize the current cursor to a scaled BGRA bitmap. The
//!   raster is cached by (hCursor, scale) — zero per-frame GDI work in
//!   steady state.
//! - `MouseHook`: `WH_MOUSE_LL` on a dedicated message-pump thread —
//!   records button-down events (position only, bounded queue, nothing
//!   else) for the click-ripple effect. Unhooked + joined on Drop.
//!
//! Alpha recovery for the cursor uses the two-pass trick: the icon is
//! drawn once over a black DIB and once over a white DIB; per pixel
//! the coverage is `255 - (white_pass - black_pass)` and the color is
//! unpremultiplied from the black pass. Works for 32bpp alpha cursors
//! AND monochrome/XOR cursors without touching icon internals.
//! Scaling is done by `DrawIconEx`'s own stretch (HALFTONE-quality on
//! modern GDI) — deliberately not a hand-rolled resampler.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, DrawIconEx, GetCursorInfo, GetIconInfo, PeekMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, HC_ACTION, HICON, ICONINFO, MSG, MSLLHOOKSTRUCT, PM_REMOVE, WH_MOUSE_LL,
    WM_LBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN,
};

/// Live cursor state at poll time. `pos` is in virtual-desktop coords.
#[derive(Clone, Copy, Debug)]
pub struct CursorState {
    pub pos: (i32, i32),
    /// Opaque identity of the current cursor image (HICON bits).
    pub icon: usize,
}

/// Poll the global cursor: None when hidden. Cheap (~µs).
pub fn poll_cursor() -> Option<CursorState> {
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING {
            return None;
        }
        Some(CursorState {
            pos: (ci.ptScreenPos.x, ci.ptScreenPos.y),
            icon: ci.hCursor.0 as usize,
        })
    }
}

/// Rasterized cursor, top-down premultiplied-style BGRA + hotspot
/// (already scaled to the bitmap size).
#[derive(Clone, Debug)]
pub struct CursorImage {
    pub bgra: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub hot_x: i32,
    pub hot_y: i32,
}

/// Draw `hicon` into a fresh `w`×`h` top-down 32bpp DIB pre-filled with
/// `fill` (BGRA byte), returning the pixels. None on any GDI failure.
fn render_icon(hicon: HICON, w: u32, h: u32, fill: u8) -> Option<Vec<u8>> {
    unsafe {
        let memdc = CreateCompatibleDC(None);
        if memdc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(memdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(memdc);
            return None;
        }
        let n = (w * h * 4) as usize;
        std::ptr::write_bytes(bits as *mut u8, fill, n);
        let old = SelectObject(memdc, dib.into());
        let _ = DrawIconEx(memdc, 0, 0, hicon, w as i32, h as i32, 0, None, DI_NORMAL);
        let mut out = vec![0u8; n];
        std::ptr::copy_nonoverlapping(bits as *const u8, out.as_mut_ptr(), n);
        SelectObject(memdc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(memdc);
        Some(out)
    }
}

/// Icon pixel size: from the color bitmap when present, else the mask
/// (mask height counts the AND+XOR planes — halve it).
unsafe fn icon_dims(ii: &ICONINFO) -> Option<(u32, u32)> {
    let mut bm = BITMAP::default();
    if !ii.hbmColor.is_invalid()
        && windows::Win32::Graphics::Gdi::GetObjectW(
            ii.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) != 0
    {
        return Some((bm.bmWidth.max(1) as u32, bm.bmHeight.max(1) as u32));
    }
    if !ii.hbmMask.is_invalid()
        && windows::Win32::Graphics::Gdi::GetObjectW(
            ii.hbmMask.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        ) != 0
    {
        let h = if ii.hbmColor.is_invalid() {
            (bm.bmHeight / 2).max(1)
        } else {
            bm.bmHeight
        };
        return Some((bm.bmWidth.max(1) as u32, h as u32));
    }
    None
}

/// Rasterize `hicon` at `scale_pct` (50..=250) to premultiplied-style
/// BGRA. Two-pass black/white draw recovers coverage; color is
/// unpremultiplied from the black pass.
pub fn rasterize_cursor(icon: usize, scale_pct: u32) -> Option<CursorImage> {
    unsafe {
        let hicon = HICON(icon as *mut _);
        let mut ii = ICONINFO::default();
        if GetIconInfo(hicon, &mut ii).is_err() {
            return None;
        }
        let dims = icon_dims(&ii);
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        let (iw, ih) = dims?;
        let s = scale_pct.clamp(50, 250) as u64;
        let w = ((iw as u64 * s) / 100).clamp(1, 512) as u32;
        let h = ((ih as u64 * s) / 100).clamp(1, 512) as u32;
        let black = render_icon(hicon, w, h, 0)?;
        let white = render_icon(hicon, w, h, 255)?;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for i in (0..bgra.len()).step_by(4) {
            // Coverage = how much the icon changed the background.
            let d = (white[i] as i32 - black[i] as i32)
                .abs()
                .max((white[i + 1] as i32 - black[i + 1] as i32).abs())
                .max((white[i + 2] as i32 - black[i + 2] as i32).abs());
            let a = (255 - d).clamp(0, 255) as u32;
            if a == 0 {
                continue; // fully transparent
            }
            // black pass holds color*coverage (bg contributed 0).
            bgra[i] = (black[i] as u32 * 255 / a).min(255) as u8;
            bgra[i + 1] = (black[i + 1] as u32 * 255 / a).min(255) as u8;
            bgra[i + 2] = (black[i + 2] as u32 * 255 / a).min(255) as u8;
            bgra[i + 3] = a as u8;
        }
        Some(CursorImage {
            bgra,
            w,
            h,
            hot_x: (ii.xHotspot as u64 * s / 100) as i32,
            hot_y: (ii.yHotspot as u64 * s / 100) as i32,
        })
    }
}

/// Per-session cursor raster cache — re-rasterizes only when the
/// cursor handle or requested scale changes.
#[derive(Default)]
pub struct CursorImageCache {
    key: Option<(usize, u32)>,
    img: Option<CursorImage>,
}

impl CursorImageCache {
    pub fn new() -> Self {
        Self::default()
    }
    /// Current cursor raster at `scale_pct`, or None if unavailable.
    pub fn get(&mut self, icon: usize, scale_pct: u32) -> Option<&CursorImage> {
        if self.key != Some((icon, scale_pct)) {
            self.img = rasterize_cursor(icon, scale_pct);
            self.key = Some((icon, scale_pct));
        }
        self.img.as_ref()
    }
}

// ---- WH_MOUSE_LL click capture ------------------------------------
//
// One bounded global queue: at most one session per process installs
// the hook (SESSION_ACTIVE guard), and the hook is torn down on
// session drop. Only BUTTON-DOWN events are recorded — no moves, no
// keys, nothing stored beyond the queue; contents are drained into the
// compositor per frame and never persisted.

/// A captured button-down in virtual-desktop coords.
#[derive(Clone, Copy, Debug)]
pub struct ClickEvent {
    pub x: i32,
    pub y: i32,
    pub button: MouseBtn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseBtn {
    Left,
    Right,
}

static CLICK_QUEUE: Mutex<VecDeque<ClickEvent>> = Mutex::new(VecDeque::new());
static HOOK_QUIT: AtomicBool = AtomicBool::new(false);

const MAX_CLICKS: usize = 256;

unsafe extern "system" fn mouse_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let button = match wparam.0 as u32 {
            WM_LBUTTONDOWN => Some(MouseBtn::Left),
            WM_RBUTTONDOWN => Some(MouseBtn::Right),
            _ => None,
        };
        if let Some(button) = button {
            let pt = (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt;
            let mut q = CLICK_QUEUE.lock().unwrap();
            if q.len() >= MAX_CLICKS {
                q.pop_front(); // bounded — drop oldest
            }
            q.push_back(ClickEvent {
                x: pt.x,
                y: pt.y,
                button,
            });
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Drain all queued click events (encoder-side, per composite).
pub fn drain_clicks() -> Vec<ClickEvent> {
    CLICK_QUEUE.lock().unwrap().drain(..).collect()
}

/// Discard pending events (session boundary — pre-recording clicks
/// must not surface as ripples at frame 0).
pub fn clear_clicks() {
    CLICK_QUEUE.lock().unwrap().clear();
}

/// Running hook: Drop unhooks and joins the pump thread.
pub struct MouseHook {
    thread: Option<JoinHandle<()>>,
}

impl MouseHook {
    /// Install the hook on a dedicated message-pump thread.
    /// Errors fail the session — click fx was explicitly requested.
    pub fn start() -> Result<Self, String> {
        HOOK_QUIT.store(false, Ordering::SeqCst);
        clear_clicks();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::spawn(move || unsafe {
            let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), None, 0) {
                Ok(h) => h,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("SetWindowsHookExW(WH_MOUSE_LL): {e}")));
                    return;
                }
            };
            if ready_tx.send(Ok(())).is_err() {
                let _ = UnhookWindowsHookEx(hook);
                return;
            }
            let mut msg = MSG::default();
            // PeekMessage pump: low-level hooks are dispatched while we
            // pump; PM_REMOVE discards (we only need the callback).
            while !HOOK_QUIT.load(Ordering::Relaxed) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    if msg.message == WM_QUIT {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            let _ = UnhookWindowsHookEx(hook);
        });
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("mouse hook thread died during init".into())
            }
        }
    }
}

impl Drop for MouseHook {
    fn drop(&mut self) {
        HOOK_QUIT.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

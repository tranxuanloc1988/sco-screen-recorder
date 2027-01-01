//! GDI screen-capture backend (compatibility path of the unified engine).
//!
//! Design notes:
//! - Monitors are located by DEVICE NAME (`\\.\DISPLAY1`) — better than
//!   index but NOT a persistent hardware identity (renames when
//!   topology changes). `device_id` carries the DisplayConfig monitor
//!   interface path (vendor/product string) for revalidation; a future
//!   MonitorIdentity should match on device_id first and fall back to
//!   device name with a warning (KNOWN_ISSUES: identity is
//!   topology-volatile, never silent).
//! - A per-device display DC is created with CreateDCW(device). Its
//!   origin is the monitor's own top-left corner, so negative virtual-
//!   desktop coordinates never reach BitBlt.
//! - The DIB section is top-down (negative biHeight) so rows land in
//!   the frame buffer in the order MF expects, and GrabBitBlt writes
//!   directly into it — the only copy is the single memcpy into the
//!   caller's pooled frame.
//! - HDC/HBITMAP/DIB are created once and reused; they are released on
//!   Drop. Resolution changes are detected per grab and recreate the DIB.
//! - Documented limitation (capture is BitBlt-based): content rendered
//!   exclusively on GPU overlay/flip-model paths may be missing or black;
//!   DRM/protected video is not captured. Window-scoped capture is not
//!   implemented — this backend is monitor-scoped only.
//! - The system cursor is composited by hand: `grab(dst, true)` draws it
//!   into the DIB via `DrawIconEx` between the BitBlt and the copy
//!   (native rendering — alpha cursors blend, XOR/mono cursors invert),
//!   positioned at `ptScreenPos − hotspot − monitor origin`. Region
//!   crops still apply downstream in the compositor, so a cursor
//!   outside the region never lands in the output.

pub mod input;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, EnumWindows, GetCursorInfo, GetIconInfo, GetSystemMetrics, GetWindowRect, IsWindow,
    IsWindowVisible, SendMessageTimeoutW, CURSORINFO, CURSOR_SHOWING, DI_NORMAL,
    EDD_GET_DEVICE_INTERFACE_NAME, HICON, ICONINFO, MONITORINFOF_PRIMARY, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, WM_GETTEXT,
};

#[derive(Clone, Debug)]
pub struct Monitor {
    /// `\\.\DISPLAYn` — volatile name used for CreateDCW (may rename on
    /// topology change; not persistent identity).
    pub device: String,
    /// Monitor interface path from EnumDisplayDevicesW
    /// (EDD_GET_DEVICE_INTERFACE_NAME) — e.g.
    /// `\\?\DISPLAY#DEL40B7#...` — the closest thing to a persistent
    /// monitor hardware identity without DisplayConfig topology trees.
    pub device_id: String,
    /// Virtual-desktop rect (can be negative for non-primary).
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// Work area (`MONITORINFO.rcWork` — the monitor rect minus the
    /// taskbar and any docked app bars), same virtual-desktop space.
    /// Windows that must remain VISIBLE park against this rect, never
    /// against the raw monitor rect (a bar parked inside the taskbar
    /// band gets painted over by the taskbar even when topmost).
    /// Zero-filled when unavailable — callers fall back to the raw rect.
    pub work_left: i32,
    pub work_top: i32,
    pub work_right: i32,
    pub work_bottom: i32,
    pub primary: bool,
}

impl Monitor {
    pub fn width(&self) -> u32 {
        (self.right - self.left) as u32
    }
    pub fn height(&self) -> u32 {
        (self.bottom - self.top) as u32
    }
}

/// Call once at process start so GDI reports physical pixels, not
/// DPI-scaled logical ones. Failure is non-fatal (degrades to scaled).
pub fn set_dpi_awareness() {
    unsafe {
        // Per-Monitor V2 → EnumDisplayMonitors gives physical pixels.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

struct EnumCtx {
    out: Vec<Monitor>,
}

unsafe extern "system" fn enum_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    let mut mi = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
        let end = mi
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(mi.szDevice.len());
        let r = mi.monitorInfo.rcMonitor;
        let w = mi.monitorInfo.rcWork;
        let device = String::from_utf16_lossy(&mi.szDevice[..end]);
        ctx.out.push(Monitor {
            device_id: monitor_device_id(&device),
            device,
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
            work_left: w.left,
            work_top: w.top,
            work_right: w.right,
            work_bottom: w.bottom,
            primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    BOOL(1)
}

/// Persistent-ish monitor interface path for a `\\.\DISPLAYn` device
/// (empty string on failure — name lookup still works).
fn monitor_device_id(device: &str) -> String {
    unsafe {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let dev = wide(device);
        if !EnumDisplayDevicesW(
            windows::core::PCWSTR(dev.as_ptr()),
            0,
            &mut dd,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
        .as_bool()
        {
            return String::new();
        }
        let end = dd
            .DeviceID
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(dd.DeviceID.len());
        String::from_utf16_lossy(&dd.DeviceID[..end])
    }
}

/// All currently attached display monitors, in EnumDisplayMonitors
/// order. Re-call after a display change — identity survives reorder.
pub fn enumerate_monitors() -> Vec<Monitor> {
    unsafe {
        let mut ctx = EnumCtx { out: Vec::new() };
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_cb),
            LPARAM(&mut ctx as *mut _ as isize),
        );
        ctx.out
    }
}

/// Look up a monitor by device name, else return primary.
pub fn find_monitor(device: Option<&str>) -> Result<Monitor, String> {
    let mons = enumerate_monitors();
    match device {
        Some(d) => mons
            .into_iter()
            .find(|m| m.device.eq_ignore_ascii_case(d))
            .ok_or_else(|| format!("monitor '{d}' not found")),
        None => mons
            .into_iter()
            .find(|m| m.primary)
            .or_else(|| enumerate_monitors().into_iter().next())
            .ok_or_else(|| "no monitors".to_string()),
    }
}

/// Refresh a monitor's rect (picks up resolution/position changes).
pub fn refresh_monitor(m: &mut Monitor) -> Result<(), String> {
    let cur = find_monitor(Some(&m.device))?;
    *m = cur;
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Live GDI grabber for one monitor. Owns a display DC, a memory DC and
/// a top-down DIB section sized to the monitor; all reused per grab.
pub struct GdiCapture {
    monitor: Monitor,
    screen_dc: HDC,
    mem_dc: HDC,
    dib: HBITMAP,
    dib_bits: *mut u8,
    /// Current DIB pixel dims (differ from monitor rect only between a
    /// resize event and the next `grab`'s recreate step — kept in sync
    /// by `ensure_sized`).
    dib_w: u32,
    dib_h: u32,
    /// Saved object to restore before deleting mem_dc objects.
    old_obj: HGDIOBJ,
}

// Raw HDC/HBITMAP handles are not Sync by windows-rs default; we only
// ever use the grabber on its owner thread.
unsafe impl Send for GdiCapture {}

impl GdiCapture {
    /// `device` = None → primary monitor.
    pub fn new(device: Option<&str>) -> Result<Self, String> {
        set_dpi_awareness();
        let monitor = find_monitor(device)?;
        unsafe {
            let dev = wide(&monitor.device);
            let screen_dc = CreateDCW(
                windows::core::PCWSTR(wide("DISPLAY").as_ptr()),
                windows::core::PCWSTR(dev.as_ptr()),
                None,
                None,
            );
            if screen_dc.is_invalid() {
                return Err(format!("CreateDCW({}) failed", monitor.device));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                let _ = DeleteDC(screen_dc);
                return Err("CreateCompatibleDC failed".into());
            }
            let mut cap = Self {
                monitor,
                screen_dc,
                mem_dc,
                dib: HBITMAP::default(),
                dib_bits: std::ptr::null_mut(),
                dib_w: 0,
                dib_h: 0,
                old_obj: HGDIOBJ::default(),
            };
            cap.ensure_sized()?;
            Ok(cap)
        }
    }

    /// (Re)create the DIB to match the monitor's current pixel size.
    /// Called lazily inside grab when a resolution change is detected.
    fn ensure_sized(&mut self) -> Result<(), String> {
        let w = self.monitor.width();
        let h = self.monitor.height();
        if w == self.dib_w && h == self.dib_h && !self.dib_bits.is_null() {
            return Ok(());
        }
        unsafe {
            // Release the previous DIB (restore stock object first).
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
                self.dib = HBITMAP::default();
                self.dib_bits = std::ptr::null_mut();
            }
            if w == 0 || h == 0 {
                return Err("monitor reports 0 size".into());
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
            let dib = CreateDIBSection(Some(self.mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection {w}x{h}: {e}"))?;
            if dib.is_invalid() || bits.is_null() {
                return Err("CreateDIBSection returned null".into());
            }
            let _ = &bmi;
            self.old_obj = SelectObject(self.mem_dc, dib.into());
            self.dib = dib;
            self.dib_bits = bits as *mut u8;
            self.dib_w = w;
            self.dib_h = h;
            Ok(())
        }
    }

    /// Current output dimensions (physical pixels).
    pub fn dims(&self) -> (u32, u32) {
        (self.dib_w, self.dib_h)
    }

    pub fn monitor(&self) -> &Monitor {
        &self.monitor
    }

    /// Grab the monitor into `dst` (must be ≥ w*h*4). Returns the grab
    /// wall time in milliseconds. On a resolution change, re-creates the
    /// DIB first so the returned frame is always full-size; a monitor
    /// that vanished is a hard error (bounded shutdown path).
    /// `draw_cursor` = F5 cursor compositing — BitBlt alone never sees
    /// the pointer; when true the live cursor is rasterized into the
    /// frame before the copy (`SessionConfig::show_cursor`).
    pub fn grab(&mut self, dst: &mut [u8], draw_cursor: bool) -> Result<u64, String> {
        let t0 = std::time::Instant::now();
        // Pick up resolution moves/changes cheaply (GetMonitorInfoW is
        // ~µs; monitor vanish → error for the state machine).
        refresh_monitor(&mut self.monitor)
            .map_err(|_| format!("monitor {} disappeared", self.monitor.device))?;
        self.ensure_sized()?;
        let (w, h) = (self.dib_w, self.dib_h);
        let need = (w * h * 4) as usize;
        if dst.len() < need {
            return Err(format!("dst {} < {need}", dst.len()));
        }
        unsafe {
            // Per-device DC: (0,0) is the monitor's own top-left —
            // virtual-desktop coordinates (incl. negative) never appear.
            if BitBlt(
                self.mem_dc,
                0,
                0,
                w as i32,
                h as i32,
                Some(self.screen_dc),
                0,
                0,
                SRCCOPY,
            )
            .is_err()
            {
                return Err("BitBlt failed".into());
            }
            if draw_cursor {
                self.draw_cursor_into_frame();
            }
            std::ptr::copy_nonoverlapping(self.dib_bits, dst.as_mut_ptr(), need);
        }
        Ok(t0.elapsed().as_millis() as u64)
    }

    /// F5: rasterize the live system cursor into the freshly grabbed
    /// DIB (post-BitBlt, pre-copy). The image top-left lands at
    /// `ptScreenPos − hotspot − monitor origin` — off-monitor positions
    /// clip harmlessly. DrawIconEx renders natively: alpha cursors
    /// blend, monochrome/XOR cursors (I-beam…) invert correctly.
    /// Best-effort: any query failure just skips the draw — the cursor
    /// is never a reason to fail a grab.
    fn draw_cursor_into_frame(&mut self) {
        unsafe {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING {
                return;
            }
            // Hotspot lookup — GetIconInfo hands out fresh bitmap
            // objects that must be released immediately.
            let mut ii = ICONINFO::default();
            let (hx, hy) = if GetIconInfo(HICON(ci.hCursor.0), &mut ii).is_ok() {
                let hot = (ii.xHotspot as i32, ii.yHotspot as i32);
                if !ii.hbmMask.is_invalid() {
                    let _ = DeleteObject(ii.hbmMask.into());
                }
                if !ii.hbmColor.is_invalid() {
                    let _ = DeleteObject(ii.hbmColor.into());
                }
                hot
            } else {
                (0, 0)
            };
            let (x, y) = cursor_draw_pos(
                (ci.ptScreenPos.x, ci.ptScreenPos.y),
                (hx, hy),
                (self.monitor.left, self.monitor.top),
            );
            // cx/cy = 0 → the icon's own resource size (DPI-scaled).
            let _ = DrawIconEx(
                self.mem_dc,
                x,
                y,
                HICON(ci.hCursor.0),
                0,
                0,
                0,
                None,
                DI_NORMAL,
            );
        }
    }
}

/// Frame-space top-left of the cursor image: cursor position (virtual
/// desktop coords) minus the icon hotspot minus the captured frame's
/// origin (monitor left/top — region crops are applied later in the
/// compositor, in source space, so they need no extra term here).
/// Pure — unit-tested without touching GDI.
pub fn cursor_draw_pos(pos: (i32, i32), hotspot: (i32, i32), origin: (i32, i32)) -> (i32, i32) {
    (pos.0 - hotspot.0 - origin.0, pos.1 - hotspot.1 - origin.1)
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        unsafe {
            if !self.dib.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                let _ = DeleteObject(self.dib.into());
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_invalid() {
                let _ = DeleteDC(self.screen_dc);
            }
        }
    }
}

/// Quick heuristic sanity for callers that want a cheap WGC-style
/// "is GDI capture plausible" answer without grabbing a frame.
pub fn gdi_bench(iters: u32) -> Result<f64, String> {
    set_dpi_awareness();
    unsafe {
        let w = GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN);
        let h = GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN);
        let src = GetDC(None);
        if src.is_invalid() {
            return Err("GetDC failed".into());
        }
        let dc = CreateCompatibleDC(Some(src));
        let bmp = CreateCompatibleBitmap(src, w, h);
        SelectObject(dc, bmp.into());
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            let _ = BitBlt(dc, 0, 0, w, h, Some(src), 0, 0, SRCCOPY);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        let _ = ReleaseDC(None, src);
        Ok(ms)
    }
}

// ---- F1: top-level window enumeration (window capture target) -------

pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub rect: RECT,
    pub visible: bool,
}

unsafe extern "system" fn enum_win_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<WindowInfo>);
    if IsWindow(Some(hwnd)).as_bool() {
        // GetWindowTextW on a foreign HWND sends WM_GETTEXT and waits
        // for the reply with NO timeout — a single hung top-level
        // window would freeze the whole enumeration (and the GUI
        // thread that called it). SendMessageTimeoutW bounds each
        // HWND to 100ms; a timed-out window reads as an empty title
        // and is skipped like any untitled window.
        let mut buf = [0u16; 256];
        let mut copied = 0usize;
        let ret = SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_BLOCK | SMTO_ABORTIFHUNG,
            100,
            Some(&mut copied),
        );
        let title = if ret.0 != 0 {
            String::from_utf16_lossy(&buf[..copied.min(buf.len() - 1)])
        } else {
            String::new()
        };
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        if !title.trim().is_empty() {
            v.push(WindowInfo {
                hwnd: hwnd.0 as isize,
                title,
                rect,
                visible: IsWindowVisible(hwnd).as_bool(),
            });
        }
    }
    true.into()
}

/// Enumerate titled top-level windows (for `--list-windows` and the
/// GUI picker). Includes invisible-but-titled entries flagged so.
pub fn enumerate_windows() -> Vec<WindowInfo> {
    let mut v = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(enum_win_cb),
            LPARAM(&mut v as *mut Vec<WindowInfo> as isize),
        );
    }
    v
}

/// Find a window by exact hwnd string or title substring
/// (case-insensitive, first match). None = not found.
pub fn find_window(sel: &str) -> Option<WindowInfo> {
    let wins = enumerate_windows();
    if let Ok(h) = sel.parse::<isize>() {
        return wins.into_iter().find(|w| w.hwnd == h);
    }
    let needle = sel.to_lowercase();
    wins.into_iter()
        .find(|w| w.title.to_lowercase().contains(&needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_draw_pos_math() {
        // Monitor at virtual origin (-1920, 0); cursor tip at
        // (-1800, 50), hotspot (7, 1) → image top-left in frame space.
        assert_eq!(cursor_draw_pos((-1800, 50), (7, 1), (-1920, 0)), (113, 49));
        // Off-monitor positions go negative — GDI clips them.
        assert_eq!(cursor_draw_pos((-3000, 0), (0, 0), (-1920, 0)), (-1080, 0));
    }

    /// Runtime proof the DrawIconEx path rasterizes: park the cursor
    /// at the primary monitor's center, then a cursor-grabbed frame
    /// must differ from a plain grab in the pixels around the cursor.
    /// Tolerated skips: no cursor visible (headless session) or a
    /// GdiCapture init failure — the assertion only runs when the
    /// environment can actually answer.
    #[test]
    fn grabbed_frame_contains_drawn_cursor() {
        use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
        let mut cap = match GdiCapture::new(None) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skip: GdiCapture unavailable ({e})");
                return;
            }
        };
        let (w, h) = cap.dims();
        let m = cap.monitor().clone();
        let (cx, cy) = (m.left + m.width() as i32 / 2, m.top + m.height() as i32 / 2);
        unsafe {
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_err() {
                eprintln!("skip: GetCursorInfo failed");
                return;
            }
            let old = ci.ptScreenPos;
            if SetCursorPos(cx, cy).is_err() {
                eprintln!("skip: SetCursorPos failed");
                return;
            }
            // Let the OS publish the new cursor state.
            std::thread::sleep(std::time::Duration::from_millis(60));
            let mut ci2 = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            let ok = GetCursorInfo(&mut ci2).is_ok() && ci2.flags == CURSOR_SHOWING;
            if !ok {
                eprintln!("skip: cursor not showing (headless?)");
                let _ = SetCursorPos(old.x, old.y);
                return;
            }
            let mut plain = vec![0u8; (w * h * 4) as usize];
            let mut with = vec![0u8; (w * h * 4) as usize];
            // Diff only inside a box around the drawn spot — unrelated
            // screen animation between the two grabs must not flake
            // the assertion. Cursor state can flicker between the
            // showing-check and the grab (focus/window-under-cursor),
            // so allow a few attempts.
            let bx = (cx - m.left - 64).clamp(0, w as i32) as usize;
            let by = (cy - m.top - 64).clamp(0, h as i32) as usize;
            let mut diffs = 0u64;
            for _ in 0..4 {
                cap.grab(&mut plain, false).expect("plain grab");
                cap.grab(&mut with, true).expect("cursor grab");
                diffs = 0;
                for y in by..(by + 128).min(h as usize) {
                    for x in bx..(bx + 128).min(w as usize) {
                        let o = (y * w as usize + x) * 4;
                        if with[o..o + 3] != plain[o..o + 3] {
                            diffs += 1;
                        }
                    }
                }
                if diffs > 8 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            let _ = SetCursorPos(old.x, old.y);
            assert!(
                diffs > 8,
                "cursor draw produced {diffs} differing pixels in its box"
            );
        }
    }
}

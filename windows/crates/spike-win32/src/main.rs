// D2 GUI spike — pure Win32 native GUI. No GPU renderer at all:
// GDI window + static text + button + progress bar. This is the
// floor option if egui backends can't run on Tier-1 hardware.

use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, COLOR_WINDOW,
    HBRUSH, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// Workload mode: a colored box sweeping the window at ~60fps so WGC
// gets real frame changes (static desktop delivers ~0 changes/s).
static mut TICK: u32 = 0;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            TICK += 1;
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let t = TICK;
            // Background color cycles every frame — guarantees change.
            let bg = CreateSolidBrush(windows::Win32::Foundation::COLORREF(
                (t * 37) & 0xFF | (((t * 11) & 0xFF) << 8) | (((t * 7) & 0xFF) << 16),
            ));
            FillRect(hdc, &rc, bg);
            let _ = DeleteObject(bg.into());
            // Sweeping box.
            let w = rc.right - rc.left;
            let x = ((t as i32 * 8) % (w - 80).max(80)).abs();
            let bx = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00FF00));
            FillRect(
                hdc,
                &RECT {
                    left: x,
                    top: 60,
                    right: x + 80,
                    bottom: 140,
                },
                bx,
            );
            let _ = DeleteObject(bx.into());
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_COMMAND => {
            // Button clicked — just flash a label change in a real app.
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

fn main() {
    let t0 = Instant::now();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let inst = GetModuleHandleW(None).unwrap();
        let cls = w!("scov3_spike_win32");
        let wc = WNDCLASSW {
            hInstance: inst.into(),
            lpszClassName: cls,
            lpfnWndProc: Some(wndproc),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let tiny = std::env::args().any(|a| a == "--tiny");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            w!("SCO V3 spike — Win32 native"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            if tiny { 120 } else { 800 },
            if tiny { 90 } else { 480 },
            None,
            None,
            Some(inst.into()),
            None,
        )
        .unwrap();
        // Static text
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("SCO V3 — GUI spike\nbackend: Win32 native (GDI, no GPU)\nMàn hình · Cửa sổ · Vùng chọn"),
            WS_CHILD | WS_VISIBLE,
            20,
            20,
            720,
            70,
            Some(hwnd),
            None,
            Some(inst.into()),
            None,
        );
        // Progress bar (PBS class — common control v6 via manifest not needed for default look)
        let pb = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("msctls_progress32"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            20,
            110,
            400,
            24,
            Some(hwnd),
            None,
            Some(inst.into()),
            None,
        );
        const PBM_SETPOS: u32 = WM_USER + 2; // 0x402
        const PBM_SETRANGE32: u32 = WM_USER + 6; // 0x406
        if let Ok(pb) = pb {
            let _ = SendMessageW(pb, PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(100 << 16)));
            let _ = SendMessageW(pb, PBM_SETPOS, Some(WPARAM(62)), Some(LPARAM(0)));
        }
        // Button
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Bắt đầu quay"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0001), // BS_PUSHBUTTON
            20,
            160,
            160,
            36,
            Some(hwnd),
            None,
            Some(inst.into()),
            None,
        );
        // --animate: 16ms timer → repaint loop (dynamic workload for
        // WGC capture benchmarks).
        if std::env::args().any(|a| a == "--animate") {
            let _ = SetTimer(Some(hwnd), 1, 16, None);
        }
        println!("startup_ms={}", t0.elapsed().as_millis());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

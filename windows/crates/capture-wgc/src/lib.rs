//! WGC (Windows Graphics Capture) monitor backend — the GPU-tier
//! capture path of the unified engine.
//!
//! Design notes:
//! - Monitor is resolved by DEVICE NAME / device_id (never an index):
//!   re-enumerate at session start, match `\\.\DISPLAYn` or the
//!   EDD interface path, take the monitor's CURRENT rect center →
//!   `MonitorFromPoint` → `HMONITOR` → `CreateForMonitor`. Stable
//!   within the current topology only (HMONITOR is per-boot).
//!   If the monitor disappears mid-session we ERROR — never switch
//!   to another monitor, never silently fall back to GDI.
//! - Frames arrive via `CreateFreeThreaded` + `TryGetNextFrame` poll;
//!   the ARRIVAL timestamp is `frame.SystemRelativeTime` (QPC domain —
//!   the same counter `Instant` wraps), mapped onto the session
//!   monotonic clock: pts = rel_time − t0_qpc. No slot-index stamps.
//! - Each arrived frame is copied into a bounded GpuTexturePool and
//!   the WGC frame is closed immediately (frame-pool starvation is a
//!   documented WGC failure mode).
//! - Resize: `ContentSize` mismatch → recreate the frame pool (bounded
//!   gap, no crash). Disconnect: monitor re-check → deterministic
//!   error. Device-lost: surfaced via `Device::removed_reason`.
//! - Polling uses a short sleep when no frame is ready (no busy-wait);
//!   the capture thread is expected to pace itself by wall clock, the
//!   pts still come from WGC, not from the pace schedule.

use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{factory, Interface};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, HMONITOR, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use capture_screen::{enumerate_monitors, Monitor};
use d3d11_core::{Device, GpuTexture, GpuTexturePool, HRes};

fn he(ctx: &str, e: windows::core::Error) -> String {
    format!("{ctx}: {e}")
}

fn qpc_100ns() -> i64 {
    unsafe {
        let mut c = 0i64;
        let mut f = 0i64;
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
        if f == 0 {
            return 0;
        }
        // i128 to avoid overflow on long uptimes.
        ((c as i128) * 10_000_000 / f as i128) as i64
    }
}

/// A captured frame living on the GPU. `pts_100ns` is on the session
/// monotonic clock; texture returns to its pool on drop.
pub struct GpuFrame {
    pub tex: GpuTexture,
    pub pts_100ns: i64,
    pub w: u32,
    pub h: u32,
}

pub struct WgcCapture {
    dev: Arc<Device>,
    pub monitor: Monitor,
    /// Kept to prove monitor liveness checks reference the same topology
    /// object we captured on (HMONITOR is per-boot, not persisted).
    _hmonitor: HMONITOR,
    /// F1: window-capture target (HWND). When set, liveness = IsWindow.
    hwnd: Option<isize>,
    /// Kept alive for the session lifetime — dropping `item` ends capture.
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    out_pool: GpuTexturePool,
    t0_qpc_100ns: i64,
    content: SizeInt32,
    missed_streak: u32,
    /// Frames drained past (superseded by a newer arrival) — cumulative.
    superseded: u64,
    /// Virtual-desktop origin (left,top) of the captured content —
    /// monitor rect for monitor capture, window rect for window
    /// capture. Used to map screen-space cursor coords into source
    /// pixels (mouse effects / overlays).
    src_origin: (i32, i32),
    /// Retained copy of the most recent frame — lets `replay_last`
    /// emit a fresh compositable frame when WGC produces nothing on a
    /// static screen (mouse-fx/webcam animation must not freeze).
    last: Option<GpuTexture>,
}

unsafe impl Send for WgcCapture {}

impl WgcCapture {
    /// `selector` = device name (`\\.\DISPLAYn`) or device_id path.
    /// `queue_depth` bounds the output texture pool.
    /// `cursor` = F4 cursor visibility; false disables WGC's baked-in
    /// cursor drawing (SetIsCursorCaptureEnabled).
    pub fn new(
        dev: Arc<Device>,
        selector: Option<&str>,
        queue_depth: usize,
        cursor: bool,
    ) -> HRes<Self> {
        let mons = enumerate_monitors();
        let monitor = match selector {
            Some(s) => mons
                .into_iter()
                .find(|m| m.device == s || m.device_id == s)
                .ok_or_else(|| format!("monitor '{s}' not found"))?,
            None => mons
                .iter()
                .find(|m| m.primary)
                .or_else(|| mons.first())
                .cloned()
                .ok_or("no monitor")?,
        };

        unsafe {
            // HMONITOR from the monitor's CURRENT rect center — stable
            // within the live topology; stale rects are impossible
            // because we just enumerated.
            let pt = POINT {
                x: monitor.left + monitor.width() as i32 / 2,
                y: monitor.top + monitor.height() as i32 / 2,
            };
            let hmonitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONULL);
            if hmonitor.0.is_null() {
                return Err(format!("no HMONITOR at rect of {}", monitor.device));
            }

            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| he("capture item factory", e))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(hmonitor)
                .map_err(|e| he("CreateForMonitor", e))?;
            let src_origin = (monitor.left, monitor.top);
            Self::open(
                dev,
                monitor,
                hmonitor,
                None,
                item,
                queue_depth,
                cursor,
                src_origin,
            )
        }
    }

    /// F1: capture a top-level window by HWND. Same frame-pool/session
    /// machinery — only the GraphicsCaptureItem source differs.
    /// `monitor` for the report = the monitor the window's center is on.
    pub fn new_window(
        dev: Arc<Device>,
        hwnd: isize,
        queue_depth: usize,
        cursor: bool,
    ) -> HRes<Self> {
        use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
        unsafe {
            let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
            if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(h)).as_bool() {
                return Err(format!("window {hwnd:#x} is not a valid HWND"));
            }
            let hmonitor = MonitorFromWindow(h, MONITOR_DEFAULTTONULL);
            if hmonitor.0.is_null() {
                return Err(format!("no HMONITOR for window {hwnd:#x}"));
            }
            // Report monitor = the one containing the window center.
            let mons = enumerate_monitors();
            let mut rc = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut rc);
            let (cx, cy) = ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
            let monitor = mons
                .iter()
                .find(|m| {
                    cx >= m.left
                        && cx < m.left + m.width() as i32
                        && cy >= m.top
                        && cy < m.top + m.height() as i32
                })
                .or_else(|| mons.iter().find(|m| m.primary))
                .or_else(|| mons.first())
                .cloned()
                .ok_or("no monitor")?;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| he("capture item factory", e))?;
            let item: GraphicsCaptureItem = interop
                .CreateForWindow(h)
                .map_err(|e| he("CreateForWindow", e))?;
            Self::open(
                dev,
                monitor,
                hmonitor,
                Some(hwnd),
                item,
                queue_depth,
                cursor,
                (rc.left, rc.top),
            )
        }
    }

    /// Shared open path: item → frame pool → session → out pool.
    #[allow(clippy::too_many_arguments)]
    unsafe fn open(
        dev: Arc<Device>,
        monitor: Monitor,
        hmonitor: HMONITOR,
        hwnd: Option<isize>,
        item: GraphicsCaptureItem,
        queue_depth: usize,
        cursor: bool,
        src_origin: (i32, i32),
    ) -> HRes<Self> {
        {
            let size = item.Size().map_err(|e| he("item.Size", e))?;

            let winrt = dev.winrt_device()?;
            let idev: IDirect3DDevice = winrt.cast().map_err(|e| he("cast IDirect3DDevice", e))?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &idev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|e| he("CreateFreeThreaded", e))?;
            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|e| he("CreateCaptureSession", e))?;
            // F4: cursor visibility — WGC draws the system cursor into
            // the frames itself; disable it only when requested (the
            // default is already enabled, so we skip the call then —
            // keeps the API requirement at the lowest OS version).
            if !cursor {
                session
                    .SetIsCursorCaptureEnabled(false)
                    .map_err(|e| he("SetIsCursorCaptureEnabled(false)", e))?;
            }
            session.StartCapture().map_err(|e| he("StartCapture", e))?;

            let out_pool = GpuTexturePool::new(
                &dev,
                size.Width as u32,
                size.Height as u32,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                windows::Win32::Graphics::Direct3D11::D3D11_BIND_SHADER_RESOURCE
                    | windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET,
                queue_depth,
            )?;

            Ok(Self {
                dev,
                monitor,
                _hmonitor: hmonitor,
                hwnd,
                _item: item,
                pool,
                session,
                out_pool,
                t0_qpc_100ns: 0,
                content: size,
                missed_streak: 0,
                superseded: 0,
                src_origin,
                last: None,
            })
        }
    }

    /// Mark session-clock origin: pts = SystemRelativeTime − this.
    /// Called by recorder-core at RECORDING entry.
    pub fn start_clock(&mut self) {
        self.start_clock_at(qpc_100ns());
    }

    /// Use the recorder's single session QPC origin — audio, WGC and
    /// GDI timestamps must share exactly one zero point for A/V sync.
    pub fn start_clock_at(&mut self, t0_qpc_100ns: i64) {
        self.t0_qpc_100ns = t0_qpc_100ns;
    }

    /// Frames drained-and-superseded since the last call.
    pub fn take_superseded(&mut self) -> u64 {
        std::mem::replace(&mut self.superseded, 0)
    }

    /// Live adapter memory counters (local usage/budget, shared
    /// usage/budget) via IDXGIAdapter3 — real GPU-mem metric.
    pub fn video_mem_info(&self) -> Option<(u64, u64, u64, u64)> {
        self.dev.video_mem_info()
    }

    /// Bytes held by the capture-side texture pool (driver-side est).
    pub fn pool_bytes(&self) -> u64 {
        self.out_pool.bytes()
    }

    /// Stop frame production NOW (session.Close) without tearing down
    /// the pools — called the moment the recorder exits its capture
    /// loop so WGC stops feeding frames during the encoder drain;
    /// the pool/item teardown still happens on Drop. Idempotent —
    /// a repeated Close is harmless.
    pub fn stop_capture(&mut self) {
        let _ = self.session.Close();
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.content.Width as u32, self.content.Height as u32)
    }

    /// Virtual-desktop origin (left,top) of the captured content —
    /// needed to map cursor screen coords into source pixels.
    pub fn src_origin(&self) -> (i32, i32) {
        self.src_origin
    }

    /// Fresh compositable copy of the most recent captured frame,
    /// stamped with the caller's pts — used to keep mouse-effects /
    /// webcam animation alive on a STATIC screen where WGC emits no
    /// new frames. None when nothing was ever captured or the output
    /// pool is exhausted.
    pub fn replay_last(&mut self, pts_100ns: i64) -> Option<GpuFrame> {
        let src = self.last.as_ref()?;
        let out = self.out_pool.acquire()?;
        unsafe {
            self.dev.ctx.CopyResource(&out.tex, &src.tex);
        }
        Some(GpuFrame {
            tex: out,
            pts_100ns,
            w: self.content.Width as u32,
            h: self.content.Height as u32,
        })
    }

    /// Verify the monitor still exists in the live topology (slow —
    /// callers run this on a ~1s cadence, not per frame).
    pub fn monitor_alive(&self) -> bool {
        enumerate_monitors()
            .iter()
            .any(|m| m.device_id == self.monitor.device_id || m.device == self.monitor.device)
    }

    /// F1: liveness for the actual capture target — window sessions
    /// check IsWindow; monitor sessions check topology presence.
    /// NEVER substitutes another target when this returns false.
    pub fn target_alive(&self) -> bool {
        match self.hwnd {
            Some(h) => unsafe {
                windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(
                    windows::Win32::Foundation::HWND(h as *mut _),
                ))
                .as_bool()
            },
            None => self.monitor_alive(),
        }
    }

    /// Poll for the newest frame. `wait` bounds how long we block for
    /// an arrival (recorder passes the remaining slot slack). Returns
    /// Ok(None) on timeout — the caller decides whether the slot was
    /// missed. Errors are real failures (device lost, closed).
    pub fn grab(&mut self, wait: Duration) -> HRes<Option<GpuFrame>> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(err) = self.dev.removed_reason() {
                return Err(format!("D3D11 device removed: {err}"));
            }
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    self.missed_streak = 0;
                    // Drain: keep only the newest frame; count the
                    // superseded ones (recorder reports them as
                    // `wgc_stale_dropped`).
                    let mut latest = frame;
                    while let Ok(next) = self.pool.TryGetNextFrame() {
                        latest = next;
                        self.superseded += 1;
                    }
                    return self.materialize(latest);
                }
                Err(e) => {
                    // TryGetNextFrame fails when empty; treat transient
                    // empty as wait, real errors surface via HRESULT.
                    self.missed_streak += 1;
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    let _ = e;
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    fn materialize(&mut self, frame: Direct3D11CaptureFrame) -> HRes<Option<GpuFrame>> {
        unsafe {
            let sz = frame
                .ContentSize()
                .map_err(|e| he("frame.ContentSize", e))?;
            let rel = frame
                .SystemRelativeTime()
                .map_err(|e| he("frame.SystemRelativeTime", e))?
                .Duration;
            let surface = frame.Surface().map_err(|e| he("frame.Surface", e))?;
            let access: IDirect3DDxgiInterfaceAccess =
                surface.cast().map_err(|e| he("surface access cast", e))?;
            let tex: ID3D11Texture2D = access
                .GetInterface()
                .map_err(|e| he("surface->ID3D11Texture2D", e))?;

            // Resolution change → recreate the frame pool once.
            if sz.Width != self.content.Width || sz.Height != self.content.Height {
                self.pool
                    .Recreate(
                        &self
                            .dev
                            .winrt_device()?
                            .cast::<IDirect3DDevice>()
                            .map_err(|e| he("winrt cast", e))?,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        sz,
                    )
                    .map_err(|e| he("frame-pool Recreate", e))?;
                self.content = sz;
            }

            let out = match self.out_pool.acquire() {
                Some(t) => t,
                None => {
                    let _ = frame.Close();
                    return Err("gpu texture pool exhausted".into());
                }
            };
            self.dev.ctx.CopyResource(&out.tex, &tex);
            // Retain a private copy for replay_last (static-screen
            // freshness) — lazily acquired once; a failed acquire is
            // non-fatal (replay just has nothing to emit).
            if self.last.is_none() {
                self.last = self.out_pool.acquire();
            }
            if let Some(last) = self.last.as_ref() {
                self.dev.ctx.CopyResource(&last.tex, &tex);
            }
            let _ = frame.Close();

            // Clamp to the session timeline: WGC frames captured BEFORE
            // the media origin (PREPARING backlog — StartCapture runs
            // during device init / the readiness gate) must not enter
            // the muxer with a negative pts. The newest pre-t0 frame is
            // honest "screen state at t=0" — on a static screen it may
            // be the only frame WGC ever emits for the session.
            // Post-pause backlog is still filtered downstream by the
            // recorder's min_accept_pts resume threshold.
            let pts = (rel - self.t0_qpc_100ns).max(0);
            Ok(Some(GpuFrame {
                tex: out,
                pts_100ns: pts,
                w: sz.Width as u32,
                h: sz.Height as u32,
            }))
        }
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

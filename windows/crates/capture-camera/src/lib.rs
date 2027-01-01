//! MediaFoundation webcam capture (F3) — `MFEnumDeviceSources` for
//! enumeration, `IMFSourceReader` for frames. The reader streams the
//! camera's NATIVE uncompressed type (NV12/YUY2/I420/RGB) and we
//! convert to BGRA in software — requesting RGB32 through the MF
//! video processor wedges slow USB drivers (vid_0c45: 22-108 s inside
//! SetCurrentMediaType; native accept + first frame ≈ 0.5 s). The
//! legacy video-processor negotiate remains ONLY as the fallback for
//! compressed-only cameras (MJPG...). Mirrors capture-audio's thread
//! model: the camera runs on
//! its own thread, the consumer swaps out the LATEST frame — the
//! paced capture loop never stalls waiting for the webcam.
//!
//! Frames are delivered as top-down BGRA (RGB32 samples can arrive
//! bottom-up; the read path flips rows by stride sign). A dead device
//! (unplug / driver error / end-of-stream) sets the feed `Dead` —
//! the recorder treats camera loss as auxiliary, not terminal.
//!
//! Async init contract (F3 fix): `CameraCapture::new*` performs only
//! a FAST presence check on the calling thread (device enumeration +
//! symbolic-link match — sub-second). The device activation and media
//! type negotiation run entirely on the capture thread (~0.5 s on the
//! vid_0c45 via the native-type fast path; the legacy RGB32 negotiate
//! — kept for compressed-only cameras — is what used to take ~19 s).
//! The feed starts `Pending`; it turns
//! `Streaming` when the reader is up and `Dead` on any terminal
//! failure — an explicit `--camera` id that doesn't enumerate is still
//! a hard `Err` from `new`, everything past that point is the
//! recorder's auxiliary-source call.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::core::PWSTR;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

pub type HRes<T> = Result<T, String>;

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Camera feed lifecycle (see the async-init contract above).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CamState {
    /// Device presence verified; activation/negotiation in flight.
    Pending = 0,
    /// Reader loop running (frames may or may not have arrived yet).
    Streaming = 1,
    /// Terminal: init failed, stream errored, or capture stopped.
    Dead = 2,
}

impl CamState {
    fn from_u8(v: u8) -> CamState {
        match v {
            0 => CamState::Pending,
            1 => CamState::Streaming,
            _ => CamState::Dead,
        }
    }
}

pub struct CameraDevice {
    /// `MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK` —
    /// the stable per-device id used to select a camera.
    pub id: String,
    pub name: String,
}

/// One camera frame: top-down BGRA32, tightly packed (`w*h*4`).
pub struct CamFrame {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
    /// When the reader delivered this sample (same-process monotonic
    /// clock) — lets the preview measure MF→display lag honestly.
    pub captured_at: Instant,
}

fn mf_attr() -> HRes<IMFAttributes> {
    unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 4).map_err(|e| format!("MFCreateAttributes: {e}"))?;
        a.ok_or_else(|| "MFCreateAttributes returned null".into())
    }
}

fn alloc_string(attrs: &IMFAttributes, key: &windows::core::GUID) -> String {
    unsafe {
        let mut p = PWSTR::null();
        let mut n = 0u32;
        let s = attrs
            .GetAllocatedString(key, &mut p, &mut n)
            .ok()
            .and_then(|_| p.to_string().ok())
            .unwrap_or_default();
        if !p.is_null() {
            CoTaskMemFree(Some(p.0 as *const _));
        }
        s
    }
}

/// Enumerate the video-capture device activates (each is a COM
/// object; the backing array is freed here).
fn enum_activates() -> HRes<Vec<IMFActivate>> {
    unsafe {
        let attrs = mf_attr()?;
        attrs
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(|e| format!("SetGUID source type: {e}"))?;
        let mut parray: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut parray, &mut count)
            .map_err(|e| format!("MFEnumDeviceSources: {e}"))?;
        let mut out = Vec::new();
        if !parray.is_null() {
            for a in std::slice::from_raw_parts(parray, count as usize)
                .iter()
                .flatten()
            {
                out.push(a.clone());
            }
            CoTaskMemFree(Some(parray as *const _));
        }
        Ok(out)
    }
}

/// All attached video capture devices. Empty on failure or when no
/// camera exists — enumeration is never a hard error.
pub fn enumerate_cameras() -> Vec<CameraDevice> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        let acts = match enum_activates() {
            Ok(a) => a,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for a in &acts {
            let id = alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK);
            let name = alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
            let _ = a.ShutdownObject();
            out.push(CameraDevice { id, name });
        }
        out
    }
}

/// FAST device-presence check — enumeration + symbolic-link match on
/// the calling thread. This is the only synchronous camera work the
/// recorder runs inside PREPARING: it answers "is there such a device"
/// in milliseconds and surfaces not-found as a hard error while the
/// slow device open proceeds in the background.
pub fn check_device(device_id: Option<&str>) -> HRes<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        let acts = enum_activates()?;
        let r = pick_activate(&acts, device_id).map(|_| ());
        for a in &acts {
            let _ = a.ShutdownObject();
        }
        r
    }
}

/// Live webcam feed. Grabs on a dedicated thread; `latest()` swaps
/// the newest frame (older frames are superseded, never queued — the
/// overlay always draws the freshest camera image).
pub struct CameraCapture {
    latest: Arc<Mutex<Option<Arc<CamFrame>>>>,
    state: Arc<AtomicU8>,
    frames: Arc<AtomicU64>,
    /// Negotiated RGB32 output dims, packed w<<32|h; 0 while Pending.
    dims: Arc<AtomicU64>,
    /// ms from construction until the FIRST frame landed; u64::MAX
    /// while none has arrived (or never will).
    ready_ms: Arc<AtomicU64>,
    /// Terminal init/read error, for diagnostics (aux source — the
    /// recorder logs it and continues without the overlay).
    init_error: Arc<Mutex<Option<String>>>,
    /// F5: the device id this feed was opened for (None = default
    /// pick) — lets a session adopt only a feed bound to the SAME
    /// device it was asked to record (GUI warm/preview handoff).
    dev_id: Option<String>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl CameraCapture {
    /// `device_id` None = first enumerated camera (default).
    /// `want_w`/`want_h` = preferred output size — used only to rank
    /// the native media type pick (≥ this width when available); the
    /// delivered frame keeps the camera's native dims.
    /// Fails hard when no matching device exists (no silent drop —
    /// `--camera` is an explicit request); device-open and negotiate
    /// run on the capture thread after this returns.
    pub fn new(device_id: Option<&str>, want_w: u32, want_h: u32) -> HRes<Self> {
        Self::new_cancellable(device_id, want_w, want_h, Arc::new(AtomicBool::new(false)))
    }

    /// `new` + a shared `cancel` flag (the recorder's session stop):
    /// while set, a still-pending device open aborts at the next
    /// checkpoint instead of keeping the reader thread alive until
    /// the feed is dropped. NEVER blocks on device negotiation —
    /// returns as soon as the fast presence check resolves, so a
    /// slow USB camera can no longer hold PREPARING hostage.
    pub fn new_cancellable(
        device_id: Option<&str>,
        want_w: u32,
        want_h: u32,
        cancel: Arc<AtomicBool>,
    ) -> HRes<Self> {
        // Fast check only: an explicit id that doesn't enumerate is a
        // hard error here — everything else (busy driver, slow
        // negotiate) degrades to a Dead/Pending feed, never a session
        // blocker.
        check_device(device_id)?;
        let latest = Arc::new(Mutex::new(None::<Arc<CamFrame>>));
        let state = Arc::new(AtomicU8::new(CamState::Pending as u8));
        let frames = Arc::new(AtomicU64::new(0));
        let dims = Arc::new(AtomicU64::new(0));
        let ready_ms = Arc::new(AtomicU64::new(u64::MAX));
        let init_error = Arc::new(Mutex::new(None::<String>));
        let stop = Arc::new(AtomicBool::new(false));
        let dev = device_id.map(|s| s.to_string());
        let handle = {
            let latest = Arc::clone(&latest);
            let state = Arc::clone(&state);
            let frames = Arc::clone(&frames);
            let dims = Arc::clone(&dims);
            let ready_ms = Arc::clone(&ready_ms);
            let init_error = Arc::clone(&init_error);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                if let Err(e) = capture_thread(
                    dev, want_w, want_h, latest, state, frames, dims, ready_ms, stop, cancel,
                ) {
                    sco_log::slog!("camera capture thread: {e}");
                    *init_error.lock().unwrap() = Some(e);
                }
            })
        };
        Ok(Self {
            latest,
            state,
            frames,
            dims,
            ready_ms,
            init_error,
            dev_id: device_id.map(|s| s.to_string()),
            stop,
            handle: Some(handle),
        })
    }

    /// The device id this feed was opened for — `None` = the
    /// first/default device pick. Used by the warm handoff check
    /// (session adopts the feed only for an exact id match).
    pub fn device_id(&self) -> Option<&str> {
        self.dev_id.as_deref()
    }

    /// Newest captured frame (shared — no pixel copy).
    pub fn latest(&self) -> Option<Arc<CamFrame>> {
        self.latest.lock().unwrap().clone()
    }

    /// Feed lifecycle: Pending → Streaming → Dead.
    pub fn state(&self) -> CamState {
        CamState::from_u8(self.state.load(Ordering::Relaxed))
    }

    /// Device open/negotiation still in flight on the capture thread.
    /// Frames may legitimately take many seconds on slow USB cameras —
    /// Pending is not an error.
    pub fn pending(&self) -> bool {
        self.state() == CamState::Pending
    }

    /// Reader loop running. (False while Pending AND after Dead —
    /// distinguish with `pending()`/`dead()`.)
    pub fn alive(&self) -> bool {
        self.state() == CamState::Streaming
    }

    /// Terminal: init failed, stream errored, or the feed was stopped.
    /// Sticky — the recorder treats this as "no overlay, session
    /// continues" (auxiliary source).
    pub fn dead(&self) -> bool {
        self.state() == CamState::Dead
    }

    /// Negotiated output dims (RGB32); (0,0) while Pending.
    pub fn dims(&self) -> (u32, u32) {
        let v = self.dims.load(Ordering::Relaxed);
        ((v >> 32) as u32, v as u32)
    }

    /// ms from construction to the first delivered frame; None if no
    /// frame ever arrived (diagnostics — `camera_ready_ms` report).
    pub fn ready_ms(&self) -> Option<u64> {
        match self.ready_ms.load(Ordering::Relaxed) {
            u64::MAX => None,
            v => Some(v),
        }
    }

    /// Terminal init/read error text, when the thread recorded one.
    pub fn init_error(&self) -> Option<String> {
        self.init_error.lock().unwrap().clone()
    }

    /// Frames successfully read since start (report accounting).
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // A Pending feed may be parked inside a blocking MF call that
        // can't observe `stop` until it returns — detach instead of
        // joining so a stuck device never hangs the caller on teardown
        // (the previous blocking-init code did the same on abort).
        // Streaming/Dead feeds join normally: the read loop polls
        // `stop` every sample.
        if self.pending() {
            return;
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Pick the activate matching `device_id` (symbolic link), else the
/// first device. Explicit ids that don't match are a hard error.
fn pick_activate(acts: &[IMFActivate], device_id: Option<&str>) -> HRes<IMFActivate> {
    match device_id {
        Some(id) => acts
            .iter()
            .find(|a| {
                alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK) == id
            })
            .cloned()
            .ok_or_else(|| format!("camera '{id}' not found")),
        None => acts
            .first()
            .cloned()
            .ok_or_else(|| "no camera found".to_string()),
    }
}

fn pack2(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

/// Native pixel formats we can convert to BGRA in software — the
/// negotiated camera sample layout. The fast init path never asks the
/// source reader's video processor for RGB32: on slow USB drivers
/// (vid_0c45 measured) ANY RGB32 request wedges the driver's format
/// negotiation for 20-110 s, while accepting a NATIVE type completes
/// in ~1 ms and streams within ~0.5 s (see cam-probe).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixFmt {
    /// 4 bytes/px BGRX, sign of stride selects bottom-up (MF RGB32).
    Bgr32,
    /// 3 bytes/px BGR, sign of stride selects bottom-up (MF RGB24).
    Rgb24,
    /// Planar 4:2:0: Y plane + interleaved UV plane.
    Nv12,
    /// Packed 4:2:2: [Y U Y V] byte pairs.
    Yuy2,
    /// Planar 4:2:0: Y + U + V planes (MF I420/IYUV).
    I420,
    /// Planar 4:2:0: Y + V + U planes (MF YV12).
    Yv12,
}

/// Map a native MF subtype GUID to a software-convertible PixFmt.
/// Compressed formats (MJPG, H264...) return None — those cameras use
/// the legacy video-processor negotiate instead (rare; most UVC cams
/// offer NV12 or YUY2).
fn pix_fmt_of(subtype: &windows::core::GUID) -> Option<PixFmt> {
    Some(match *subtype {
        g if g == MFVideoFormat_RGB32 || g == MFVideoFormat_ARGB32 => PixFmt::Bgr32,
        g if g == MFVideoFormat_RGB24 => PixFmt::Rgb24,
        g if g == MFVideoFormat_NV12 => PixFmt::Nv12,
        g if g == MFVideoFormat_YUY2 => PixFmt::Yuy2,
        g if g == MFVideoFormat_I420 || g == MFVideoFormat_IYUV => PixFmt::I420,
        g if g == MFVideoFormat_YV12 => PixFmt::Yv12,
        _ => return None,
    })
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// BT.601 studio-swing YUV → B,G,R — the colourspace USB cameras
/// deliver (NV12/YUY2/I420 all share it).
#[inline]
fn yuv_to_bgr(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let c = y as i32 - 16;
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    (
        clamp_u8((298 * c + 516 * d + 128) >> 8),
        clamp_u8((298 * c - 100 * d - 208 * e + 128) >> 8),
        clamp_u8((298 * c + 409 * e + 128) >> 8),
    )
}

/// NV12: Y plane `stride*h`, then interleaved U,V at `stride*(h/2)`.
fn nv12_to_bgra(src: &[u8], w: usize, h: usize, stride: usize, out: &mut [u8]) -> bool {
    let uv_base = stride * h;
    if src.len() < uv_base + stride * (h / 2) {
        return false;
    }
    for y in 0..h {
        let yr = y * stride;
        let ur = uv_base + (y / 2) * stride;
        for x in 0..w {
            let uvi = ur + (x & !1);
            if uvi + 1 >= src.len() {
                return false;
            }
            let (b, g, r) = yuv_to_bgr(src[yr + x], src[uvi], src[uvi + 1]);
            let o = (y * w + x) * 4;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
            out[o + 3] = 255;
        }
    }
    true
}

/// Planar 4:2:0: Y plane `stride*h`, then two chroma planes at
/// `stride/2` rows-cols each. `swap_uv` covers YV12 (V plane first).
fn i420_to_bgra(
    src: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    swap_uv: bool,
    out: &mut [u8],
) -> bool {
    let cw = stride / 2;
    let ch = h / 2;
    let u_base = stride * h;
    let v_base = u_base + cw * ch;
    if src.len() < v_base + cw * ch {
        return false;
    }
    let (u_base, v_base) = if swap_uv {
        (v_base, u_base)
    } else {
        (u_base, v_base)
    };
    for y in 0..h {
        let yr = y * stride;
        let cr = (y / 2) * cw;
        for x in 0..w {
            let ci = cr + x / 2;
            let (b, g, r) = yuv_to_bgr(src[yr + x], src[u_base + ci], src[v_base + ci]);
            let o = (y * w + x) * 4;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
            out[o + 3] = 255;
        }
    }
    true
}

/// YUY2 packed pairs: bytes [Y0 U Y1 V] per 2 pixels.
fn yuy2_to_bgra(src: &[u8], w: usize, h: usize, stride: usize, out: &mut [u8]) -> bool {
    if src.len() < stride * h || stride < (w / 2) * 4 {
        return false;
    }
    for y in 0..h {
        let row = &src[y * stride..y * stride + stride];
        for x in 0..w {
            let p = (x / 2) * 4;
            if p + 3 >= row.len() {
                return false;
            }
            let (yy, u, v) = if x & 1 == 0 {
                (row[p], row[p + 1], row[p + 3])
            } else {
                (row[p + 2], row[p + 1], row[p + 3])
            };
            let (b, g, r) = yuv_to_bgr(yy, u, v);
            let o = (y * w + x) * 4;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
            out[o + 3] = 255;
        }
    }
    true
}

/// Packed BGR(A) rows → top-down BGRA; negative `stride` means the
/// sample is stored bottom-up (MF RGB convention).
fn packed_to_bgra(src: &[u8], w: usize, h: usize, stride: i32, bpp: usize, out: &mut [u8]) -> bool {
    let sstride = stride.unsigned_abs() as usize;
    let row_bytes = w * bpp;
    if sstride < row_bytes || src.len() < (h - 1) * sstride + row_bytes {
        return false;
    }
    let bottom_up = stride < 0;
    for y in 0..h {
        let so = if bottom_up {
            (h - 1 - y) * sstride
        } else {
            y * sstride
        };
        let srow = &src[so..so + row_bytes];
        let orow = &mut out[y * w * 4..(y + 1) * w * 4];
        if bpp == 4 {
            orow.copy_from_slice(srow);
        } else {
            for x in 0..w {
                orow[x * 4] = srow[x * 3];
                orow[x * 4 + 1] = srow[x * 3 + 1];
                orow[x * 4 + 2] = srow[x * 3 + 2];
                orow[x * 4 + 3] = 255;
            }
        }
    }
    true
}

/// Convert one delivered sample buffer to top-down tightly-packed
/// BGRA (`w*h*4`). Returns None when the buffer is shorter than the
/// negotiated layout requires (never panics — a malformed driver
/// buffer is a dropped frame, not a crash).
fn convert_frame(fmt: PixFmt, src: &[u8], w: u32, h: u32, stride: i32) -> Option<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; w * h * 4];
    let ok = match fmt {
        PixFmt::Bgr32 => packed_to_bgra(src, w, h, stride, 4, &mut out),
        PixFmt::Rgb24 => packed_to_bgra(src, w, h, stride, 3, &mut out),
        PixFmt::Nv12 => nv12_to_bgra(src, w, h, stride.unsigned_abs() as usize, &mut out),
        PixFmt::Yuy2 => yuy2_to_bgra(src, w, h, stride.unsigned_abs() as usize, &mut out),
        PixFmt::I420 => i420_to_bgra(src, w, h, stride.unsigned_abs() as usize, false, &mut out),
        PixFmt::Yv12 => i420_to_bgra(src, w, h, stride.unsigned_abs() as usize, true, &mut out),
    };
    ok.then_some(out)
}

/// One negotiable native type, ranked for the fast init path.
struct NativeCand {
    mt: IMFMediaType,
    fmt: PixFmt,
    w: u32,
    h: u32,
    rate: u32,
}

impl NativeCand {
    fn px(&self) -> u64 {
        self.w as u64 * self.h as u64
    }
    /// 0 = best — prefer the rate closest to 30 fps.
    fn rate_rank(&self) -> u32 {
        (self.rate.min(30) as i32 - 30).unsigned_abs()
    }
}

/// Pick and SET a native uncompressed media type — the fast path that
/// sidesteps the slow RGB32/video-processor driver negotiation.
/// Preference: smallest uncompressed frame with width ≥ max(640,
/// want_w) and rate ≥10 (PiP needs ~640 px+; smaller looks soft), else
/// the largest uncompressed frame ≥320 wide; ties break toward ~30
/// fps. Returns (fmt, w, h, stride) of the negotiated type, or None
/// when no uncompressed native type exists / every Set fails — the
/// caller then uses the legacy RGB32 negotiate.
fn negotiate_native(reader: &IMFSourceReader, want_w: u32) -> Option<(PixFmt, u32, u32, i32)> {
    unsafe {
        let mut cands: Vec<NativeCand> = Vec::new();
        // Bounded scan — each GetNativeMediaType is sub-ms even on the
        // vid_0c45 (64 types measured at 0 ms total on this driver).
        for i in 0..256u32 {
            match reader.GetNativeMediaType(VIDEO_STREAM, i) {
                Ok(mt) => {
                    let g = mt.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                    let Some(fmt) = pix_fmt_of(&g) else { continue };
                    let fsz = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    let (w, h) = ((fsz >> 32) as u32, fsz as u32);
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let rate = mt
                        .GetUINT64(&MF_MT_FRAME_RATE)
                        .map(|v| (v >> 32) as u32)
                        .unwrap_or(0);
                    cands.push(NativeCand {
                        mt,
                        fmt,
                        w,
                        h,
                        rate,
                    });
                }
                Err(_) => break,
            }
        }
        // Preference order, best-first: wide+fast candidates by
        // smallest frame / best rate; then the under-width leftovers
        // by largest frame / best rate.
        let min_w = want_w.max(640);
        cands.sort_by_key(|c| {
            let primary = c.w >= min_w && c.rate >= 10;
            (
                !primary,
                if primary {
                    c.px()
                } else {
                    u64::MAX - c.px().min(u64::MAX - 1)
                },
                c.rate_rank(),
            )
        });
        // Try candidates in preference order until a Set sticks — a
        // refused native type isn't fatal, try the next-best.
        for cand in cands.iter().take(4) {
            if reader
                .SetCurrentMediaType(VIDEO_STREAM, None, &cand.mt)
                .is_err()
            {
                continue;
            }
            let cur = reader.GetCurrentMediaType(VIDEO_STREAM).ok()?;
            let fsz = cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let (w, h) = ((fsz >> 32) as u32, fsz as u32);
            if w == 0 || h == 0 {
                return None;
            }
            // Planar-YUV default stride is positive w; packed RGB
            // defaults to bottom-up (negative) when the attribute is
            // absent — same convention the legacy path used.
            let default_stride = match cand.fmt {
                PixFmt::Bgr32 => -(w as i32) * 4,
                PixFmt::Rgb24 => -(w as i32) * 3,
                PixFmt::Yuy2 => w as i32 * 2,
                _ => w as i32,
            };
            let stride = cur
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|v| v as i32)
                .unwrap_or(default_stride);
            return Some((cand.fmt, w, h, stride));
        }
        None
    }
}

/// Legacy negotiate: RGB32 output via the reader's video processor.
/// Kept for cameras whose native list is compressed-only (MJPG...) —
/// correct but SLOW on drivers like vid_0c45 (measured 22-108 s in
/// SetCurrentMediaType); only runs when `negotiate_native` found no
/// uncompressed type.
fn negotiate_rgb32(reader: &IMFSourceReader, want_w: u32, want_h: u32) -> HRes<(u32, u32, i32)> {
    unsafe {
        let mt = MFCreateMediaType().map_err(|e| e.to_string())?;
        macro_rules! set {
            ($call:expr) => {
                $call.map_err(|e| e.to_string())?;
            };
        }
        set!(mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video));
        set!(mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32));
        set!(mt.SetUINT64(&MF_MT_FRAME_SIZE, pack2(want_w, want_h)));
        set!(mt.SetUINT64(&MF_MT_FRAME_RATE, pack2(30, 1)));
        set!(mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack2(1, 1)));
        set!(mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32));
        if reader.SetCurrentMediaType(VIDEO_STREAM, None, &mt).is_err() {
            // Some drivers reject a rescaled RGB32 request — retry
            // with a subtype-only request (native size).
            let mt2 = MFCreateMediaType().map_err(|e| e.to_string())?;
            set!(mt2.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video));
            set!(mt2.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32));
            reader
                .SetCurrentMediaType(VIDEO_STREAM, None, &mt2)
                .map_err(|e| format!("camera SetCurrentMediaType RGB32: {e}"))?;
        }
        let cur = reader
            .GetCurrentMediaType(VIDEO_STREAM)
            .map_err(|e| format!("GetCurrentMediaType: {e}"))?;
        let fsz = cur
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|e| format!("MF_MT_FRAME_SIZE: {e}"))?;
        let (w, h) = ((fsz >> 32) as u32, fsz as u32);
        let stride = cur
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|v| v as i32)
            .unwrap_or(-(w as i32) * 4);
        Ok((w, h, stride))
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_thread(
    device_id: Option<String>,
    want_w: u32,
    want_h: u32,
    latest: Arc<Mutex<Option<Arc<CamFrame>>>>,
    state: Arc<AtomicU8>,
    frames: Arc<AtomicU64>,
    dims: Arc<AtomicU64>,
    ready_ms: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
) -> HRes<()> {
    let t_open = Instant::now();
    // One terminal-error path: mark the feed Dead (init_failed is NOT
    // set for aborts — those aren't device faults) and bubble the
    // message up to the constructor's `init_error` slot.
    macro_rules! fail {
        ($msg:expr) => {{
            state.store(CamState::Dead as u8, Ordering::Relaxed);
            return Err($msg);
        }};
    }
    let aborted = |stop: &AtomicBool, cancel: &AtomicBool| {
        stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed)
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            fail!(format!("MFStartup: {e}"));
        }
        let acts = match enum_activates() {
            Ok(a) => a,
            Err(e) => fail!(e),
        };
        let act = match pick_activate(&acts, device_id.as_deref()) {
            Ok(a) => a,
            Err(e) => fail!(e),
        };
        if aborted(&stop, &cancel) {
            let _ = act.ShutdownObject();
            fail!("camera init aborted (stop requested)".into());
        }
        let source: IMFMediaSource = match act.ActivateObject() {
            Ok(s) => s,
            Err(e) => fail!(format!("camera ActivateObject: {e}")),
        };
        // Early-exit helper: the same device shutdown as the normal
        // loop tail (aborted handshakes must not hold the USB device
        // open). Every negotiate failure lands here — Dead is sticky.
        macro_rules! shutdown_and_return {
            ($reader:expr, $e:expr) => {{
                let _ = $reader.Flush(VIDEO_STREAM);
                source.Shutdown().ok();
                let _ = act.ShutdownObject();
                state.store(CamState::Dead as u8, Ordering::Relaxed);
                return $e;
            }};
        }
        // Same teardown when no live reader exists yet (mid-fallback).
        macro_rules! shutdown_no_reader {
            ($e:expr) => {{
                source.Shutdown().ok();
                let _ = act.ShutdownObject();
                state.store(CamState::Dead as u8, Ordering::Relaxed);
                return $e;
            }};
        }
        // Fast path first: a reader WITHOUT the video processor
        // delivers the camera's NATIVE samples, and accepting a native
        // media type is an instant driver call (measured ~1 ms on the
        // vid_0c45 vs 22-108 s for ANY RGB32 output request — the
        // video-processor format negotiation is what wedges that
        // driver). We convert NV12/YUY2/I420/RGB to BGRA ourselves.
        let rattrs = match mf_attr() {
            Ok(a) => a,
            Err(e) => fail!(e),
        };
        let _ = rattrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1);
        let mut reader: IMFSourceReader =
            match MFCreateSourceReaderFromMediaSource(&source, &rattrs) {
                Ok(r) => r,
                Err(e) => fail!(format!("MFCreateSourceReaderFromMediaSource: {e}")),
            };
        if aborted(&stop, &cancel) {
            shutdown_and_return!(reader, Err("camera init aborted (stop requested)".into()));
        }
        let (fmt, w, h, stride) = match negotiate_native(&reader, want_w) {
            Some(n) => n,
            None => {
                // Rare: compressed-only native list (MJPG...). Recreate
                // the reader WITH the video processor and request
                // RGB32 — the legacy path. Correct but can be slow on
                // vid_0c45-class drivers; only reached when no
                // uncompressed native type exists.
                drop(reader);
                let rattrs = match mf_attr() {
                    Ok(a) => a,
                    Err(e) => shutdown_no_reader!(Err(e)),
                };
                if let Err(e) = rattrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) {
                    shutdown_no_reader!(Err(format!("SetUINT32 video processing: {e}")));
                }
                let _ = rattrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                let _ = rattrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1);
                reader = match MFCreateSourceReaderFromMediaSource(&source, &rattrs) {
                    Ok(r) => r,
                    Err(e) => shutdown_no_reader!(Err(format!(
                        "MFCreateSourceReaderFromMediaSource: {e}"
                    ))),
                };
                match negotiate_rgb32(&reader, want_w, want_h) {
                    Ok((w, h, stride)) => (PixFmt::Bgr32, w, h, stride),
                    Err(e) => shutdown_and_return!(reader, Err(e)),
                }
            }
        };
        if aborted(&stop, &cancel) {
            shutdown_and_return!(reader, Err("camera init aborted (stop requested)".into()));
        }
        dims.store(pack2(w, h), Ordering::Relaxed);
        state.store(CamState::Streaming as u8, Ordering::Relaxed);

        let mut convert_warned = false;
        while !stop.load(Ordering::Relaxed) {
            let mut idx = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample = None;
            if let Err(e) = reader.ReadSample(
                VIDEO_STREAM,
                0,
                Some(&mut idx),
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            ) {
                sco_log::slog!("camera ReadSample: {e}");
                break;
            }
            let _ = (idx, ts);
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0
                || flags & (MF_SOURCE_READERF_ERROR.0 as u32) != 0
            {
                sco_log::slog!("camera stream ended (flags={flags:#x})");
                break;
            }
            let Some(s) = sample else { continue };
            let buf = match s.ConvertToContiguousBuffer() {
                Ok(b) => b,
                Err(e) => {
                    sco_log::slog!("camera ConvertToContiguousBuffer: {e}");
                    continue;
                }
            };
            let mut ptr = std::ptr::null_mut();
            let mut curlen = 0u32;
            if buf.Lock(&mut ptr, None, Some(&mut curlen)).is_err() {
                continue;
            }
            let src = std::slice::from_raw_parts(ptr, curlen as usize);
            // Native samples arrive in the negotiated camera format —
            // convert to the BGRA the overlay/encoder consume. A
            // short/malformed buffer drops the frame (logged once).
            if let Some(data) = convert_frame(fmt, src, w, h, stride) {
                *latest.lock().unwrap() = Some(Arc::new(CamFrame {
                    w,
                    h,
                    data,
                    captured_at: Instant::now(),
                }));
                if frames.fetch_add(1, Ordering::Relaxed) == 0 {
                    ready_ms.store(t_open.elapsed().as_millis() as u64, Ordering::Relaxed);
                }
            } else if !convert_warned {
                convert_warned = true;
                sco_log::slog!(
                    "camera: underrun converting {fmt:?} {w}x{h} stride={stride} len={curlen}"
                );
            }
            let _ = buf.Unlock();
        }
        state.store(CamState::Dead as u8, Ordering::Relaxed);
        let _ = reader.Flush(VIDEO_STREAM);
        source.Shutdown().ok();
        let _ = act.ShutdownObject();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_is_clean_with_or_without_hardware() {
        // Contract: never panics, returns [] on camera-less machines.
        for d in enumerate_cameras() {
            println!("cam id={} name={}", d.id, d.name);
            assert!(!d.id.is_empty() || !d.name.is_empty());
        }
    }

    #[test]
    fn explicit_bad_device_id_is_a_hard_error() {
        // No silent drop: a requested id that doesn't exist must fail.
        let r = CameraCapture::new(Some("\\\\?\\nonexistent#camera#0000"), 320, 240);
        assert!(r.is_err(), "bogus camera id must not init");
    }

    /// The presence check is the ONLY synchronous work — construction
    /// must return in <2s even when the device needs ~19s to negotiate
    /// (the PREPARING regression this async-init design fixes).
    #[test]
    fn open_returns_fast_even_on_slow_devices() {
        let t = Instant::now();
        let r = CameraCapture::new(None, 320, 240);
        let ms = t.elapsed().as_millis();
        println!("CameraCapture::new took {ms}ms");
        assert!(ms < 2000, "presence check blocked {ms}ms");
        match r {
            Ok(cap) => assert!(cap.pending() || cap.alive() || cap.dead()),
            Err(e) => assert!(e.contains("no camera"), "unexpected error: {e}"),
        }
    }

    /// Software-converter vectors — pure CPU, no hardware needed.
    /// These guard the fast-init decode path (native NV12/YUY2/I420/
    /// RGB → BGRA) that replaced the video-processor RGB32 request.
    mod convert {
        use super::*;

        #[test]
        fn yuv_gray_levels() {
            // Neutral chroma → pure gray ramp, BT.601 studio swing.
            assert_eq!(yuv_to_bgr(16, 128, 128), (0, 0, 0));
            assert_eq!(yuv_to_bgr(235, 128, 128), (255, 255, 255));
            let (b, g, r) = yuv_to_bgr(126, 128, 128);
            assert!((124..=132).contains(&b) && b == g && g == r);
            // Saturated red (SMPTE bars red ≈ Y81 U90 V240).
            let (b, g, r) = yuv_to_bgr(81, 90, 240);
            assert!(r > 240 && g < 20 && b < 20, "{r},{g},{b}");
        }

        #[test]
        fn nv12_frame_converts() {
            // 4x2 gray frame: Y plane + one interleaved UV row.
            let (w, h, stride) = (4usize, 2usize, 4usize);
            let mut src = vec![126u8; stride * h];
            src.extend(vec![128u8; stride * (h / 2)]);
            let out = convert_frame(PixFmt::Nv12, &src, w as u32, h as u32, stride as i32)
                .expect("valid nv12");
            assert_eq!(out.len(), w * h * 4);
            let (b, g, r, a) = (out[0], out[1], out[2], out[3]);
            assert!(b == g && g == r && a == 255 && (120..=136).contains(&b));
            // Short buffer → dropped frame, not a panic.
            assert!(convert_frame(PixFmt::Nv12, &src[..6], 4, 2, 4).is_none());
        }

        #[test]
        fn i420_and_yv12_chroma_order() {
            // 4x2 frame, high-V chroma → red. I420 stores U first;
            // YV12 stores V first — swapping must recover the same hue.
            let (w, h, stride) = (4usize, 2usize, 4usize);
            let mk = |u: u8, v: u8, swap: bool| {
                let mut src = vec![81u8; stride * h];
                src.extend([u8::MAX; 0]);
                let cw = stride / 2;
                let mut u_plane = vec![128u8; cw * (h / 2)];
                let mut v_plane = vec![128u8; cw * (h / 2)];
                u_plane.fill(u);
                v_plane.fill(v);
                if swap {
                    src.extend(v_plane);
                    src.extend(u_plane);
                } else {
                    src.extend(u_plane);
                    src.extend(v_plane);
                }
                let fmt = if swap { PixFmt::Yv12 } else { PixFmt::I420 };
                convert_frame(fmt, &src, w as u32, h as u32, stride as i32).expect("i420")
            };
            let a = mk(90, 240, false);
            let b = mk(90, 240, true);
            assert_eq!(a, b, "I420/YV12 chroma order must normalize");
            assert!(b[2] > 240 && b[0] < 20, "expected red, got {b:?}");
        }

        #[test]
        fn yuy2_pairs() {
            // 4x1: pairs [Y0 U Y1 V] — white.
            let src = [235u8, 128, 235, 128, 235, 128, 235, 128];
            let out = convert_frame(PixFmt::Yuy2, &src, 4, 1, 8).expect("yuy2");
            assert_eq!(&out[0..4], &[255, 255, 255, 255]);
            assert_eq!(&out[12..16], &[255, 255, 255, 255]);
            assert!(convert_frame(PixFmt::Yuy2, &src[..4], 4, 1, 8).is_none());
        }

        #[test]
        fn rgb24_bottom_up_flips() {
            // 2x2, negative stride = bottom-up: first stored row is the
            // BOTTOM of the image.
            let (w, h) = (2usize, 2usize);
            let bot = [255u8, 0, 0, 255, 0, 0]; // blue row (BGR triplets)
            let top = [0u8, 0, 255, 0, 0, 255]; // red row
            let mut src = bot.to_vec();
            src.extend(top);
            let out = convert_frame(PixFmt::Rgb24, &src, w as u32, h as u32, -((w * 3) as i32))
                .expect("rgb24");
            // BGR triplet [0,0,255] = red → BGRA [0,0,255,255].
            assert_eq!(&out[0..4], &[0, 0, 255, 255], "top-left must be RED");
            assert_eq!(&out[4..8], &[0, 0, 255, 255]);
            // Bottom row = stored first (blue [255,0,0] → BGRA B=255).
            assert_eq!(&out[8..12], &[255, 0, 0, 255], "bottom-left must be BLUE");
        }

        #[test]
        fn bgr32_copy_stride_flip() {
            // 2x1 top-down RGB32 (positive stride).
            let src = [1u8, 2, 3, 4, 5, 6, 7, 8];
            let out = convert_frame(PixFmt::Bgr32, &src, 2, 1, 8).expect("bgr32");
            assert_eq!(out, src.to_vec());
            assert!(convert_frame(PixFmt::Bgr32, &src[..4], 2, 1, 8).is_none());
        }
    }

    /// Live-device check: opens every enumerated camera BY its exact
    /// symbolic-link id and confirms frames flow (skips cleanly on
    /// camera-less machines). Polls generously — a slow USB device may
    /// need ~20s before the first frame lands.
    #[test]
    fn enumerated_cameras_capture_frames() {
        for d in enumerate_cameras() {
            let cap = CameraCapture::new(Some(&d.id), 320, 240)
                .unwrap_or_else(|e| panic!("open {}: {e}", d.name));
            let deadline = Instant::now() + std::time::Duration::from_secs(45);
            while cap.frames() == 0 && !cap.dead() && Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            assert!(!cap.dead(), "camera {} died during capture", d.name);
            let n = cap.frames();
            let f = cap.latest();
            let (w, h) = cap.dims();
            println!(
                "{}: {}x{} frames={} latest={} ready_ms={:?}",
                d.name,
                w,
                h,
                n,
                f.is_some(),
                cap.ready_ms()
            );
            assert!(n > 0, "camera {} produced no frames in 45s", d.name);
            assert!(f.is_some(), "camera {} latest frame missing", d.name);
        }
    }
}

#[cfg(test)]
mod cancellation {
    use super::*;
    /// The cancel flag must reach the capture thread: a pre-cancelled
    /// feed dies at the first init checkpoint instead of running a
    /// full negotiation. (The constructor itself never waits on the
    /// device, so cancellation is a thread-side concern now.)
    #[test]
    fn camera_thread_respects_cancel() {
        if enumerate_cameras().is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(true)); // pre-cancelled
        let cap = CameraCapture::new_cancellable(None, 320, 240, cancel)
            .expect("presence check passed above");
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while !cap.dead() && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(cap.dead(), "cancelled init must terminate the feed");
        assert_eq!(cap.frames(), 0, "cancelled feed must not capture");
    }
}

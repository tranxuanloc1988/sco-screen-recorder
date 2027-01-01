//! MediaFoundation webcam init probe — per-step timing for every
//! enumerated video capture device. Diagnostic for "slow USB camera
//! holds PREPARING" reports: times each stage of CameraCapture's init
//! so a wedged driver call shows WHICH step stalls (ActivateObject /
//! source-reader creation / native-type enumeration /
//! SetCurrentMediaType / first ReadSample).
//!
//! Strategy comparison — each runs on a FRESH device open so a slow
//! driver negotiation can't be hidden by a previous call's cache:
//!   [A] library path      RGB32 640x480 out, video processing on
//!   [B] native default    no SetCurrentMediaType, reader w/o VP
//!   [C] RGB32 subtype     RGB32 request with NO frame size (VP on)
//!   [D] RGB32 native size RGB32 at the camera's own resolution (VP on)
//!   [E] native prefer     pick a preferred native type (VP off) —
//!                         smallest uncompressed ≥ ~640px else MJPG
//!
//! Usage: cam-probe [--id <symbolic-link-substr>] [--limit N] [--only A|B|C|D|E]
//!   --id      substring match on the symbolic link (e.g. vid_0c45)
//!   --limit N cap native-type enumeration prints (default 64)
//!   --only    run just one strategy letter

use std::time::{Duration, Instant};

use capture_camera::{enumerate_cameras, CameraCapture, CameraDevice};
use windows::core::PWSTR;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn ms(t: Instant) -> u128 {
    t.elapsed().as_millis()
}

fn subtype_name(g: &windows::core::GUID) -> String {
    let known = [
        (MFVideoFormat_RGB32, "RGB32"),
        (MFVideoFormat_ARGB32, "ARGB32"),
        (MFVideoFormat_RGB24, "RGB24"),
        (MFVideoFormat_YUY2, "YUY2"),
        (MFVideoFormat_NV12, "NV12"),
        (MFVideoFormat_MJPG, "MJPG"),
        (MFVideoFormat_I420, "I420"),
        (MFVideoFormat_IYUV, "IYUV"),
        (MFVideoFormat_H264, "H264"),
        (MFVideoFormat_YV12, "YV12"),
    ];
    for (k, n) in known {
        if *g == k {
            return n.to_string();
        }
    }
    format!("{:?}", g.data4)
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

fn mf_attr() -> Result<IMFAttributes, String> {
    unsafe {
        let mut a = None;
        MFCreateAttributes(&mut a, 4).map_err(|e| format!("MFCreateAttributes: {e}"))?;
        a.ok_or_else(|| "MFCreateAttributes returned null".into())
    }
}

fn find_activate(id: &str) -> Result<IMFActivate, String> {
    unsafe {
        let attrs = mf_attr()?;
        attrs
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(|e| format!("SetGUID: {e}"))?;
        let mut parray: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut parray, &mut count)
            .map_err(|e| format!("MFEnumDeviceSources: {e}"))?;
        let mut found = None;
        if !parray.is_null() {
            for a in std::slice::from_raw_parts(parray, count as usize)
                .iter()
                .flatten()
            {
                if alloc_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK) == id {
                    found = Some(a.clone());
                } else {
                    let _ = a.ShutdownObject();
                }
            }
            CoTaskMemFree(Some(parray as *const _));
        }
        found.ok_or_else(|| format!("camera '{id}' not found"))
    }
}

fn make_reader(source: &IMFMediaSource, video_processing: bool) -> Result<IMFSourceReader, String> {
    unsafe {
        let rattrs = mf_attr()?;
        if video_processing {
            rattrs
                .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                .map_err(|e| format!("video-processing attr: {e}"))?;
            let _ = rattrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        }
        let _ = rattrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1);
        MFCreateSourceReaderFromMediaSource(source, &rattrs)
            .map_err(|e| format!("MFCreateSourceReaderFromMediaSource: {e}"))
    }
}

/// Enumerate native types, timing EACH GetNativeMediaType call.
/// Returns the full list for the native-pick strategies.
fn enum_native_types(reader: &IMFSourceReader, limit: u32, verbose: bool) -> Vec<IMFMediaType> {
    let mut out = Vec::new();
    unsafe {
        let t_all = Instant::now();
        let mut slowest = (0u128, 0u32);
        for i in 0..limit {
            let t = Instant::now();
            match reader.GetNativeMediaType(VIDEO_STREAM, i) {
                Ok(mt) => {
                    let e = ms(t);
                    if e > slowest.0 {
                        slowest = (e, i);
                    }
                    if verbose && i < 12 {
                        let fsz = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                        let rate = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                        let st = mt
                            .GetGUID(&MF_MT_SUBTYPE)
                            .map(|g| subtype_name(&g))
                            .unwrap_or_else(|_| "?".into());
                        println!(
                            "      type[{i:>2}] {:>5}ms  {}x{} @ {}/{} {st}",
                            e,
                            (fsz >> 32) as u32,
                            fsz as u32,
                            (rate >> 32) as u32,
                            rate as u32,
                        );
                    } else if verbose && e > 100 {
                        println!("      type[{i:>2}] {:>5}ms  (slow call)", e);
                    }
                    out.push(mt);
                }
                Err(_) => break,
            }
        }
        if verbose {
            println!(
                "    enum-native total {:>6}ms — {} types (slowest call {}ms at idx {})",
                ms(t_all),
                out.len(),
                slowest.0,
                slowest.1
            );
        }
    }
    out
}

fn mt_info(mt: &IMFMediaType) -> (u32, u32, String) {
    unsafe {
        let fsz = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        let st = mt
            .GetGUID(&MF_MT_SUBTYPE)
            .map(|g| subtype_name(&g))
            .unwrap_or_else(|_| "?".into());
        ((fsz >> 32) as u32, fsz as u32, st)
    }
}

fn rgb32_type(w: u32, h: u32, with_size: bool) -> Result<IMFMediaType, String> {
    unsafe {
        let mt = MFCreateMediaType().map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .map_err(|e| e.to_string())?;
        if with_size {
            mt.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)
                .map_err(|e| e.to_string())?;
            mt.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1)
                .map_err(|e| e.to_string())?;
            mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
                .map_err(|e| e.to_string())?;
            mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| e.to_string())?;
        }
        Ok(mt)
    }
}

/// Read until the FIRST real sample (stream ticks / format-change
/// flags carry no sample — the library loop tolerates the same).
/// Returns (ms to first real sample, delivered subtype name).
fn first_sample_ms(reader: &IMFSourceReader) -> Result<(u128, String), String> {
    unsafe {
        let t = Instant::now();
        for _ in 0..200 {
            let mut idx = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample = None;
            reader
                .ReadSample(
                    VIDEO_STREAM,
                    0,
                    Some(&mut idx),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| format!("ReadSample: {e}"))?;
            let _ = (idx, ts);
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                return Err("end-of-stream".into());
            }
            if let Some(_s) = sample {
                // IMFSample carries no media type — the reader's
                // CURRENT media type is what the sample was delivered
                // as, so report that.
                let st = reader
                    .GetCurrentMediaType(VIDEO_STREAM)
                    .and_then(|mt| mt.GetGUID(&MF_MT_SUBTYPE))
                    .map(|g| subtype_name(&g))
                    .unwrap_or_else(|_| "?".into());
                return Ok((ms(t), st));
            }
        }
        Err("no sample after 200 reads".into())
    }
}

/// Fresh device open; returns the live (act, source, reader) triple
/// plus the ms the activate+reader took. The caller owns shutdown.
fn open(
    id: &str,
    vp: bool,
) -> Result<(IMFActivate, IMFMediaSource, IMFSourceReader, u128), String> {
    unsafe {
        let t0 = Instant::now();
        let act = find_activate(id)?;
        let t = Instant::now();
        let source: IMFMediaSource = act
            .ActivateObject()
            .map_err(|e| format!("ActivateObject: {e}"))?;
        let act_ms = ms(t);
        let t = Instant::now();
        let reader = make_reader(&source, vp)?;
        println!(
            "    ActivateObject   {:>6}ms | CreateReader(vp={}) {:>6}ms",
            act_ms,
            vp as u8,
            ms(t)
        );
        Ok((act, source, reader, ms(t0)))
    }
}

fn close(act: &IMFActivate, source: &IMFMediaSource, reader: &IMFSourceReader) {
    unsafe {
        let _ = reader.Flush(VIDEO_STREAM);
        source.Shutdown().ok();
        let _ = act.ShutdownObject();
    }
}

fn set_mt(reader: &IMFSourceReader, mt: &IMFMediaType, tag: &str) -> bool {
    unsafe {
        let t = Instant::now();
        match reader.SetCurrentMediaType(VIDEO_STREAM, None, mt) {
            Ok(()) => {
                println!("    {tag:<18}{:>6}ms", ms(t));
                true
            }
            Err(e) => {
                println!("    {tag:<18}FAIL {e}");
                false
            }
        }
    }
}

fn report_sample(reader: &IMFSourceReader) {
    match first_sample_ms(reader) {
        Ok((m, st)) => println!("    first ReadSample {:>6}ms  (delivered {st})", m),
        Err(e) => println!("    first ReadSample FAIL {e}"),
    }
}

/// [A] library path: RGB32 640x480@30 request, video processing on.
fn strat_a(id: &str, enum_limit: u32) {
    println!("  [A] library path (SetCurMT RGB32 640x480@30, VP on)");
    let t0 = Instant::now();
    match open(id, true) {
        Ok((act, src, reader, _)) => {
            enum_native_types(&reader, enum_limit, true);
            if let Ok(mt) = rgb32_type(640, 480, true) {
                set_mt(&reader, &mt, "SetCurMT RGB32");
            }
            report_sample(&reader);
            println!("    ---- total       {:>6}ms", ms(t0));
            close(&act, &src, &reader);
        }
        Err(e) => println!("    FAIL open: {e}"),
    }
}

/// [B] native default: no SetCurrentMediaType at all, reader without
/// video processing — the camera's own first type streams raw.
fn strat_b(id: &str) {
    println!("  [B] native default (no SetCurMT, VP off)");
    let t0 = Instant::now();
    match open(id, false) {
        Ok((act, src, reader, _)) => {
            report_sample(&reader);
            println!("    ---- total       {:>6}ms", ms(t0));
            close(&act, &src, &reader);
        }
        Err(e) => println!("    FAIL open: {e}"),
    }
}

/// [C] RGB32 subtype-only request (no frame size) — the library's
/// existing fallback branch, VP on.
fn strat_c(id: &str) {
    println!("  [C] RGB32 subtype-only SetCurMT (VP on)");
    let t0 = Instant::now();
    match open(id, true) {
        Ok((act, src, reader, _)) => {
            if let Ok(mt) = rgb32_type(0, 0, false) {
                set_mt(&reader, &mt, "SetCurMT RGB32*");
            }
            report_sample(&reader);
            println!("    ---- total       {:>6}ms", ms(t0));
            close(&act, &src, &reader);
        }
        Err(e) => println!("    FAIL open: {e}"),
    }
}

/// [D] RGB32 at the camera's NATIVE resolution — isolates "rescale
/// request" vs "format conversion" as the slow part.
fn strat_d(id: &str) {
    println!("  [D] RGB32 at native size (VP on)");
    let t0 = Instant::now();
    match open(id, true) {
        Ok((act, src, reader, _)) => {
            // Default current type = native type 0 → its frame size.
            let (w, h) = unsafe {
                reader
                    .GetCurrentMediaType(VIDEO_STREAM)
                    .and_then(|m| m.GetUINT64(&MF_MT_FRAME_SIZE))
                    .map(|v| ((v >> 32) as u32, v as u32))
                    .unwrap_or((0, 0))
            };
            println!("    native size      {w}x{h}");
            if let Ok(mt) = rgb32_type(w, h, true) {
                set_mt(&reader, &mt, "SetCurMT RGB32");
            }
            report_sample(&reader);
            println!("    ---- total       {:>6}ms", ms(t0));
            close(&act, &src, &reader);
        }
        Err(e) => println!("    FAIL open: {e}"),
    }
}

/// [E] native pick: choose a preferred native type — smallest
/// uncompressed (NV12/YUY2/I420/RGB24/RGB32) with width ≥ 480 and a
/// sane rate, else any MJPG ≥ 480 — set it raw (VP off), sample it.
/// This is the candidate library fix: skip the RGB32/video-processor
/// negotiation entirely, convert in-process instead.
fn strat_e(id: &str, enum_limit: u32) {
    println!("  [E] native-pick (VP off, raw native frames)");
    let t0 = Instant::now();
    match open(id, false) {
        Ok((act, src, reader, _)) => {
            let types = enum_native_types(&reader, enum_limit, false);
            let uncompressed = |g: &windows::core::GUID| {
                [
                    MFVideoFormat_NV12,
                    MFVideoFormat_YUY2,
                    MFVideoFormat_I420,
                    MFVideoFormat_IYUV,
                    MFVideoFormat_RGB24,
                    MFVideoFormat_RGB32,
                    MFVideoFormat_ARGB32,
                ]
                .contains(g)
            };
            let mut best: Option<&IMFMediaType> = None;
            let mut best_px = u64::MAX;
            let mut best_mjpg: Option<&IMFMediaType> = None;
            let mut mjpg_px = u64::MAX;
            for mt in &types {
                let (w, h, _st) = mt_info(mt);
                if w < 480 || h == 0 {
                    continue;
                }
                let rate = unsafe {
                    mt.GetUINT64(&MF_MT_FRAME_RATE)
                        .map(|v| (v >> 32) as u32)
                        .unwrap_or(0)
                };
                if rate < 10 {
                    continue;
                }
                let px = w as u64 * h as u64;
                let g = unsafe { mt.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default() };
                if uncompressed(&g) && px < best_px {
                    best = Some(mt);
                    best_px = px;
                }
                if g == MFVideoFormat_MJPG && px < mjpg_px {
                    best_mjpg = Some(mt);
                    mjpg_px = px;
                }
            }
            let pick = best.or(best_mjpg);
            match pick {
                Some(mt) => {
                    let (w, h, st) = mt_info(mt);
                    println!("    picked native    {w}x{h} {st}");
                    set_mt(&reader, mt, "SetCurMT native");
                }
                None => println!("    no preferred native type — default current stays"),
            }
            report_sample(&reader);
            println!("    ---- total       {:>6}ms", ms(t0));
            close(&act, &src, &reader);
        }
        Err(e) => println!("    FAIL open: {e}"),
    }
}

/// [L] the REAL library path — `CameraCapture::new` + ready_ms. This
/// is the before/after number that matters (time to first delivered
/// frame through the production code).
fn strat_l(id: &str) {
    println!("  [L] library CameraCapture::new(640x480) — ready_ms");
    let t0 = Instant::now();
    let cap = match CameraCapture::new(Some(id), 640, 480) {
        Ok(c) => c,
        Err(e) => {
            println!("    FAIL new: {e}");
            return;
        }
    };
    println!("    new() returned   {:>6}ms (presence check only)", ms(t0));
    let deadline = Instant::now() + Duration::from_secs(150);
    while cap.frames() == 0 && !cap.dead() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    if cap.dead() {
        println!(
            "    feed DEAD after {}ms — {}",
            ms(t0),
            cap.init_error().unwrap_or_default()
        );
        return;
    }
    if cap.frames() == 0 {
        println!("    no frame after {}ms", ms(t0));
        return;
    }
    let (w, h) = cap.dims();
    println!(
        "    first frame      {:>6}ms  ({}x{}, ready_ms={:?}, frames={})",
        cap.ready_ms().unwrap_or(0),
        w,
        h,
        cap.ready_ms(),
        cap.frames()
    );
    println!("    ---- total       {:>6}ms", ms(t0));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let only_id = args
        .iter()
        .position(|a| a == "--id")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let enum_limit = args
        .iter()
        .position(|a| a == "--limit")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(64u32);
    let only_strat = args
        .iter()
        .position(|a| a == "--only")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.chars().next())
        .map(|c| c.to_ascii_uppercase());

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    }
    let devs: Vec<CameraDevice> = enumerate_cameras()
        .into_iter()
        .filter(|d| {
            only_id
                .as_ref()
                .map(|w| d.id.contains(w.as_str()))
                .unwrap_or(true)
        })
        .collect();
    if devs.is_empty() {
        println!("no cameras matched");
        return;
    }
    for d in &devs {
        println!("[cam] {}", d.name);
        println!("    id={}", d.id);
        let run = |letter: char, f: fn(String, u32)| {
            if only_strat.map(|s| s != letter).unwrap_or(false) {
                return;
            }
            // Each strategy runs on a worker so a wedged blocking call
            // reports instead of hanging the whole probe.
            let id = d.id.clone();
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                f(id, enum_limit);
                let _ = tx.send(());
            });
            if rx.recv_timeout(Duration::from_secs(120)).is_err() {
                println!("    *** strategy {letter} STILL RUNNING after 120s — wedged ***");
            }
        };
        run('L', |id, _| strat_l(&id));
        run('A', |id, n| strat_a(&id, n));
        run('B', |id, _| strat_b(&id));
        run('C', |id, _| strat_c(&id));
        run('D', |id, _| strat_d(&id));
        run('E', |id, n| strat_e(&id, n));
    }
}

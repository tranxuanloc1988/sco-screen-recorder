//! sco-ffi — C ABI between the Rust engine and the Swift app.
//!
//! Ownership rules (see AGENTS.md):
//! - Session handles are opaque `*mut` pointers owned by Rust; the
//!   Swift side must call `sco_engine_free` exactly once.
//! - Event callbacks fire on engine threads, never the main thread.
//!   Swift must hop to its own queue before touching AppKit.
//! - Strings cross as `*const c_char` borrowed for the call duration.
//! - Config + reports are JSON strings (UTF-8), parsed/serialized
//!   in Rust — Swift never builds the struct layout.

use std::ffi::{c_char, c_void, CString};
use std::path::PathBuf;
use std::sync::Arc;

use sco_core::events::SessionEvent;
use sco_core::session::{Session, SessionReport};
use serde_json::json;

type EventCallback = extern "C" fn(*mut c_void, *const c_char);

/// Event payload JSON shape:
/// `{"type":"state"|"preparing"|"error","value":...}`
fn event_json(ev: &SessionEvent) -> String {
    match ev {
        SessionEvent::StateChanged(s) => {
            json!({"type":"state","value":s.name()}).to_string()
        }
        SessionEvent::PreparingStatus(s) => {
            json!({"type":"preparing","value":s}).to_string()
        }
        SessionEvent::Stats(_) => {
            json!({"type":"stats"}).to_string()
        }
        SessionEvent::Error(e) => {
            json!({"type":"error","value":e}).to_string()
        }
    }
}

extern "C" fn noop_cb(_ctx: *mut c_void, _json: *const c_char) {}

/// Create a session from a JSON config (see config.rs fields).
/// Returns NULL on validation failure; call `sco_last_error`.
#[no_mangle]
pub extern "C" fn sco_engine_create(json_cfg: *const c_char) -> *mut Session {
    let Some(cfg_str) = cstr(json_cfg) else {
        set_last_error("null config");
        return std::ptr::null_mut();
    };
    let cfg: serde_json::Value = match serde_json::from_str(&cfg_str) {
        Ok(v) => v,
        Err(e) => {
            set_last_error(&format!("config JSON: {e}"));
            return std::ptr::null_mut();
        }
    };
    let sc = match config_from_json(&cfg) {
        Ok(c) => c,
        Err(e) => {
            set_last_error(&e);
            return std::ptr::null_mut();
        }
    };
    match Session::start(sc) {
        Ok(s) => Arc::into_raw(s) as *mut Session,
        Err(e) => {
            set_last_error(&e);
            std::ptr::null_mut()
        }
    }
}

/// Register the engine→Swift event callback. `ctx` is passed back
/// verbatim (Swift self pointer). Call before `sco_engine_begin`.
#[no_mangle]
pub extern "C" fn sco_engine_on_event(
    h: *mut Session,
    cb: Option<EventCallback>,
    ctx: *mut c_void,
) {
    let Some(s) = session(h) else { return };
    let cb = cb.unwrap_or(noop_cb);
    // ctx is an opaque Swift self pointer — carried as usize so the
    // sink closure is Send (Swift owns the pointed object's lifetime).
    let ctx = ctx as usize;
    s.set_event_sink(Box::new(move |ev| {
        if let Ok(c) = CString::new(event_json(&ev)) {
            cb(ctx as *mut c_void, c.as_ptr());
        }
    }));
}

/// Devices ready → RECORDING. Idempotent.
#[no_mangle]
pub extern "C" fn sco_engine_mark_recording(h: *mut Session) {
    if let Some(s) = session(h) {
        s.mark_recording();
    }
}

#[no_mangle]
pub extern "C" fn sco_engine_tick_countdown(h: *mut Session) {
    if let Some(s) = session(h) {
        s.tick_countdown();
    }
}

#[no_mangle]
pub extern "C" fn sco_engine_countdown_remaining(h: *mut Session) -> i32 {
    session(h)
        .and_then(|s| s.countdown_remaining().map(|v| v as i32))
        .unwrap_or(-1)
}

#[no_mangle]
pub extern "C" fn sco_engine_state(h: *mut Session) -> u8 {
    session(h).map(|s| s.state() as u8).unwrap_or(5)
}

#[no_mangle]
pub extern "C" fn sco_engine_pause(h: *mut Session) -> bool {
    session(h).map(|s| s.pause()).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn sco_engine_resume(h: *mut Session) -> bool {
    session(h).map(|s| s.resume()).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn sco_engine_stop(h: *mut Session) {
    if let Some(s) = session(h) {
        s.stop();
    }
}

#[no_mangle]
pub extern "C" fn sco_engine_mark_done(h: *mut Session, final_path: *const c_char) {
    if let (Some(s), Some(p)) = (session(h), cstr(final_path)) {
        s.mark_done(PathBuf::from(p));
    }
}

#[no_mangle]
pub extern "C" fn sco_engine_mark_failed(h: *mut Session, msg: *const c_char) {
    if let (Some(s), Some(m)) = (session(h), cstr(msg)) {
        s.mark_failed(m);
    }
}

#[no_mangle]
pub extern "C" fn sco_engine_set_preparing(h: *mut Session, status: *const c_char) {
    if let (Some(s), Some(m)) = (session(h), cstr(status)) {
        s.set_preparing_status(m);
    }
}

/// Stats ingestion: key ∈ "capture"|"encode"|"drop"|"audio"|"queue".
#[no_mangle]
pub extern "C" fn sco_engine_stat_add(h: *mut Session, key: *const c_char, n: u64) {
    let (Some(s), Some(k)) = (session(h), cstr(key)) else { return };
    match k.as_str() {
        "capture" => s.add_capture_frames(n),
        "encode" => s.add_encoded_frames(n),
        "drop" => s.add_dropped_frames(n),
        "audio" => s.add_audio_buffers(n),
        "queue" => s.observe_queue_depth(n),
        _ => {}
    }
}

#[no_mangle]
pub extern "C" fn sco_engine_recording_ms(h: *mut Session) -> u64 {
    session(h).map(|s| s.recording_ms()).unwrap_or(0)
}

/// Final report as a JSON string — caller frees via `sco_str_free`.
#[no_mangle]
pub extern "C" fn sco_engine_report_json(h: *mut Session) -> *mut c_char {
    let Some(s) = session(h) else {
        return cstring(r#"{"state":"FAILED","error":"bad handle"}"#);
    };
    let r: SessionReport = s.wait();
    cstring(
        &json!({
            "state": r.state.name(),
            "output": r.output,
            "recording_ms": r.recording_ms,
            "paused_ms": r.paused_ms,
            "stats": {
                "capture_frames": r.stats.capture_frames,
                "encoded_frames": r.stats.encoded_frames,
                "dropped_frames": r.stats.dropped_frames,
                "audio_buffers": r.stats.audio_buffers,
                "max_queue_depth": r.stats.max_queue_depth,
            },
            "error": r.error,
        })
        .to_string(),
    )
}

/// `.part.<ext>` staging path for the configured output — caller frees.
#[no_mangle]
pub extern "C" fn sco_engine_part_path(h: *mut Session) -> *mut c_char {
    let Some(s) = session(h) else {
        return cstring("");
    };
    cstring(&s.part_path().to_string_lossy())
}

/// Profile table as JSON — caller frees.
#[no_mangle]
pub extern "C" fn sco_profiles_json() -> *mut c_char {
    let list: Vec<_> = sco_core::config::profiles::all()
        .iter()
        .map(|p| {
            json!({
                "name": p.name, "width": p.width, "height": p.height,
                "fps": p.fps, "bitrate": p.bitrate,
                "queue_depth": p.queue_depth, "hw_encoder": p.hw_encoder,
            })
        })
        .collect();
    cstring(&json!(list).to_string())
}

/// `auto` profile resolution for a hardware tier (0/1/2) — caller frees.
#[no_mangle]
pub extern "C" fn sco_auto_profile_json(tier: u8) -> *mut c_char {
    let p = sco_core::config::profiles::auto(tier);
    cstring(
        &json!({
            "name": p.name, "width": p.width, "height": p.height,
            "fps": p.fps, "bitrate": p.bitrate,
            "queue_depth": p.queue_depth, "hw_encoder": p.hw_encoder,
        })
        .to_string(),
    )
}

/// Last-FFI-error string — caller frees.
#[no_mangle]
pub extern "C" fn sco_last_error() -> *mut c_char {
    let e = LAST_ERROR.with(|c| c.borrow().clone());
    cstring(&e)
}

/// Free a string returned by this library.
#[no_mangle]
pub extern "C" fn sco_str_free(s: *mut c_char) {
    if !s.is_null() {
        unsafe { drop(CString::from_raw(s)) };
    }
}

/// Release the session handle.
#[no_mangle]
pub extern "C" fn sco_engine_free(h: *mut Session) {
    if !h.is_null() {
        unsafe { drop(Arc::from_raw(h)) };
    }
}

// ---- helpers ----------------------------------------------------------

thread_local! {
    static LAST_ERROR: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn set_last_error(e: &str) {
    LAST_ERROR.with(|c| *c.borrow_mut() = e.to_string());
}

fn cstring(s: &str) -> *mut c_char {
    CString::new(s).map(|c| c.into_raw()).unwrap_or(std::ptr::null_mut())
}

fn cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { std::ffi::CStr::from_ptr(p) }
        .to_str()
        .ok()
        .map(|s| s.to_string())
}

fn session(h: *mut Session) -> Option<Arc<Session>> {
    if h.is_null() {
        return None;
    }
    // Borrow without consuming: clone the Arc from the raw pointer.
    Some(unsafe { Arc::increment_strong_count(h); Arc::from_raw(h) })
}

fn config_from_json(v: &serde_json::Value) -> Result<sco_core::config::SessionConfig, String> {
    use sco_core::config::*;
    let g = |k: &str| v.get(k);
    let str_opt = |k: &str| g(k).and_then(|x| x.as_str()).map(String::from);
    let u32v = |k: &str, d: u32| g(k).and_then(|x| x.as_u64()).map(|x| x as u32).unwrap_or(d);
    let f32v = |k: &str, d: f32| g(k).and_then(|x| x.as_f64()).map(|x| x as f32).unwrap_or(d);
    let boolv = |k: &str| g(k).and_then(|x| x.as_bool()).unwrap_or(false);

    let profile_name = str_opt("profile").unwrap_or_else(|| "std 1080p30".into());
    let profile = if profile_name == "auto" {
        profiles::auto(u32v("hw_tier", 1) as u8)
    } else {
        let mut p = profiles::by_name(&profile_name)
            .unwrap_or_else(|| profiles::auto(u32v("hw_tier", 1) as u8));
        if g("width").is_some() {
            p.width = u32v("width", p.width);
            p.height = u32v("height", p.height);
            p.fps = u32v("fps", p.fps);
            p.bitrate = u32v("bitrate", p.bitrate);
        }
        p
    };

    let output = str_opt("output")
        .map(PathBuf::from)
        .ok_or("config.output required")?;

    let region = g("region").and_then(|r| {
        let a = r.as_array()?;
        if a.len() != 4 {
            return None;
        }
        Some((
            a[0].as_u64()? as u32,
            a[1].as_u64()? as u32,
            a[2].as_u64()? as u32,
            a[3].as_u64()? as u32,
        ))
    });

    Ok(SessionConfig {
        profile,
        output,
        display: g("display").and_then(|x| x.as_u64()).map(|x| x as u32),
        window: g("window").and_then(|x| x.as_u64()).map(|x| x as u32),
        region,
        fault: Fault::None,
        metrics_csv: str_opt("metrics_csv").map(PathBuf::from),
        audio_mic: g("audio_mic").and_then(|x| {
            if x.is_null() {
                None
            } else {
                x.as_str().map(String::from)
            }
        }),
        audio_system: boolv("audio_system"),
        audio_system_device: None,
        audio_mic_volume: f32v("audio_mic_volume", 1.0),
        audio_system_volume: f32v("audio_system_volume", 1.0),
        audio_mic2: g("audio_mic2").and_then(|x| {
            if x.is_null() {
                None
            } else {
                x.as_str().map(String::from)
            }
        }),
        audio_mic2_volume: f32v("audio_mic2_volume", 1.0),
        camera: g("camera").and_then(|x| {
            if x.is_null() {
                None
            } else {
                x.as_str().map(String::from)
            }
        }),
        camera_overlay: CameraOverlayConfig::default(),
        countdown_secs: u32v("countdown_secs", 0),
        show_cursor: !g("show_cursor").is_some_and(|x| x.as_bool() == Some(false)),
    })
}

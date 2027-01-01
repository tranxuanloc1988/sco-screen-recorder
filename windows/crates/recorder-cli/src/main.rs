//! recorder-cli — diagnostic recording driver for D4 verification.
//! In-process API consumer (same call path the production app will
//! use); the CLI itself is only for dev/test artifacts.
//!
//!   recorder-cli --profile 540p15 --duration 60 --out rec.mp4
//!   recorder-cli --profile 720p20 --duration 30 --monitor \\.\DISPLAY1
//!   recorder-cli --cycles 100 --profile 540p15 --duration 2
//!   recorder-cli --profile 720p20 --duration 60 --stress 4
//!   recorder-cli --profile 720p20 --duration 60 --csv metrics.csv
//!   recorder-cli --fault diskfull:100 | encode:100 | capture:50
//!                | diskfull-finalize | enc-init
//!   recorder-cli --concurrent-test | --stop-twice-test
//!   recorder-cli --list-monitors

use std::path::PathBuf;
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use capture_screen::enumerate_monitors;
use recorder_core::{Fault, Session, SessionConfig, SessionReport, State};
use recording_profiles as profiles;

fn usage() -> ! {
    eprintln!(
        "usage: recorder-cli [--profile NAME] [--duration SECS] [--out FILE]\n\
         \x20   [--monitor DEV] [--cycles N] [--stress N] [--report FILE]\n\
         \x20   [--csv FILE] [--fault SPEC] [--list-monitors] [--list-windows]\n\
         \x20   [--window HWND|TITLE] [--region X,Y,W,H]\n\
         \x20   [--camera [ID]] [--cam-x N --cam-y N --cam-w N --cam-h N]\n\
         \x20   [--cam-shape S] [--cam-pos P] [--cam-size PCT] [--cam-margin PX]\n\
         \x20   [--cam-radius PX] [--cam-border] [--cam-border-color R,G,B]\n\
         \x20   [--cam-border-w PX] [--cam-mirror] [--cam-stretch]\n\
         \x20   [--list-cameras] [--bad-path-test] [--bad-monitor-test]\n\
         \x20   [--mic [ID]] [--mic-vol N] [--mic2 [ID]] [--mic2-vol N]\n\
         \x20   [--system-audio] [--system-device ID] [--system-vol N] [--list-audio]\n\
         \x20   [--concurrent-test] [--stop-twice-test] [--reprobe]\n\
         \x20   [--countdown SECS] [--no-cursor]\n\
         \x20   [--brand-header FILE] [--brand-footer FILE]\n\
         \x20   [--brand-layout overlay|reserve] [--brand-opacity N] [--brand-height N]\n\
         \x20   [--mouse-highlight] [--mouse-clicks] [--cursor-scale PCT] [--cursor-color R,G,B]\n\
         \x20   [--pause-at SECS] [--pause-for SECS] (F4 verification)\n\
         profiles: auto, {}",
        profiles::all()
            .iter()
            .map(|p| p.name.split_whitespace().last().unwrap())
            .collect::<Vec<_>>()
            .join(", ")
    );
    exit(2);
}

fn resolve_auto_profile(reprobe: bool) -> String {
    let path = hwprobe::caps_cache_path();
    let (pick, caps, cached) = hwprobe::resolve_auto_profile(&path, reprobe);
    eprintln!(
        "auto: {} wgc={} hw_enc={} d3d11={} ram_mb={} -> {}",
        if cached {
            format!("cached capabilities ({})", path.display())
        } else {
            "fresh probe".to_string()
        },
        caps.wgc_ok,
        caps.hw_encoders,
        caps.d3d11_ok,
        caps.ram_total_mb,
        pick
    );
    pick
}

fn arg_val<'a>(args: &'a [String], k: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == k)
        .and_then(|i| args.get(i + 1))
        .map(|s| s.as_str())
}

fn report_text(r: &SessionReport) -> String {
    format!(
        "state={} capture_status={} duration_gate={} error={}\n\
         monitor={} id={} primary={} rect={}x{}@({},{}) profile={} target={}\n\
         encoder={} verified_hw={:?}\n\
         combo={} gpu={} vram_mb={} gpu_enc={}\n\
         gpu_input_path={}\n\
         slots sched={} attempts={} missed={} | captured={} capture_fail={}\n\
         drops pool={} queue={} total={} | encoded_in={} mp4_samples={} dup_frames={}\n\
         queue_hwm={} gpu_pool_hwm={} wgc_no_change={} wgc_stale={}\n\
         rec_wall_ms={} media_dur_ms={} duration_error_ms={} gate<=max(2xint,100ms)\n\
         wall_s={:.2} actual_capture_fps={:.2} mp4_duration_s={:.2}\n\
         encoder_init_ms={} finalize_ms={} output_bytes={}\n\
         capture_ms p50={:.0} p95={:.0} p99={:.0} avg={:.1} max={} n={}\n\
         composite_ms p50={:.0} p95={:.0} p99={:.0} avg={:.1} max={} n={}\n\
         encode_ms p50={:.0} p95={:.0} p99={:.0} avg={:.1} max={} n={}\n\
         readback_ms p50={:.0} p95={:.0} p99={:.0} avg={:.1} max={} n={}\n\
         upload_ms p50={:.0} p95={:.0} p99={:.0} avg={:.1} max={} n={}\n\
         colorconv_ms p50={:.0} p95={:.0} p99={:.0} avg={:.1} max={} n={}\n\
         cpu% avg={:.1} peak={:.1} | ws_mb avg={} peak={} | private_peak_mb={}\n\
         gpu_mem local_peak_mb={} shared_peak_mb={} | app_pools cpu={}MB gpu={}MB\n\
         gdi_handles {} -> {} peak={} | proc_handles_peak={} | threads_peak={}\n\
         overload={} audio_samples={} audio_drops={} readback={} audio_dur_ms={} audio_ts_mono={}\n\
         enc_stalled={} pump_drops={}\n\
         mic2_samples={} mic2_drops={} mic2_dur_ms={} mic2_m4a={}\n\
         camera_active={} camera_frames={} camera_ready_ms={:?} overlay={}\n\
         preparing_ms={} screen_ready_ms={:?} audio_ready_ms={:?}\n\
         first_video_pts_ms={:?} first_audio_pts_ms={:?} first_frame white={:?}% black={:?}%\n\
         paused_ms={} pause_events={}\n\
         branding={} mouse_fx={} mouse_clicks={}\n\
         output={}",
        r.final_state.name(),
        r.capture_status,
        if r.duration_gate_pass { "PASS" } else { "FAIL" },
        r.error.as_deref().unwrap_or("-"),
        r.monitor.device,
        r.monitor.device_id,
        r.monitor.primary,
        r.monitor.width(),
        r.monitor.height(),
        r.monitor.left,
        r.monitor.top,
        r.profile_name,
        r.capture_target,
        r.encoder_name.as_deref().unwrap_or("?"),
        r.encoder_verified_hw,
        r.backend_combo,
        r.gpu_adapter,
        r.gpu_dedicated_mem_mb,
        r.gpu_video_encode,
        r.gpu_input_path,
        r.scheduled_slots,
        r.capture_attempts,
        r.missed_capture_slots,
        r.frames_captured,
        r.capture_failures,
        r.pool_drops,
        r.queue_drops,
        r.frames_dropped,
        r.frames_written,
        r.mp4_samples,
        r.duplicated_frames,
        r.queue_high_water,
        r.gpu_pool_hwm,
        r.wgc_no_change,
        r.wgc_stale_dropped,
        r.recording_wall_ms,
        r.output_media_duration_ms,
        r.duration_error_ms,
        r.wall_s,
        r.actual_capture_fps,
        r.mp4_duration_s,
        r.encoder_init_ms,
        r.finalize_ms,
        r.output_bytes,
        r.capture_ms.p50_ms,
        r.capture_ms.p95_ms,
        r.capture_ms.p99_ms,
        r.capture_ms.avg_ms,
        r.capture_ms.max_ms,
        r.capture_ms.samples,
        r.composite_ms.p50_ms,
        r.composite_ms.p95_ms,
        r.composite_ms.p99_ms,
        r.composite_ms.avg_ms,
        r.composite_ms.max_ms,
        r.composite_ms.samples,
        r.encode_ms.p50_ms,
        r.encode_ms.p95_ms,
        r.encode_ms.p99_ms,
        r.encode_ms.avg_ms,
        r.encode_ms.max_ms,
        r.encode_ms.samples,
        r.readback_ms.p50_ms,
        r.readback_ms.p95_ms,
        r.readback_ms.p99_ms,
        r.readback_ms.avg_ms,
        r.readback_ms.max_ms,
        r.readback_ms.samples,
        r.upload_ms.p50_ms,
        r.upload_ms.p95_ms,
        r.upload_ms.p99_ms,
        r.upload_ms.avg_ms,
        r.upload_ms.max_ms,
        r.upload_ms.samples,
        r.colorconv_ms.p50_ms,
        r.colorconv_ms.p95_ms,
        r.colorconv_ms.p99_ms,
        r.colorconv_ms.avg_ms,
        r.colorconv_ms.max_ms,
        r.colorconv_ms.samples,
        r.cpu_pct_avg,
        r.cpu_pct_peak,
        r.ws_avg_mb,
        r.ws_peak_mb,
        r.private_peak_mb,
        r.gpu_mem_local_peak_mb,
        r.gpu_mem_shared_peak_mb,
        r.app_cpu_pool_mb,
        r.app_gpu_pool_mb,
        r.gdi_handles_start,
        r.gdi_handles_end,
        r.gdi_handles_peak,
        r.proc_handles_peak,
        r.threads_peak,
        r.overload_detected,
        r.audio_samples,
        r.audio_dropped,
        r.audio_readback_samples,
        r.audio_media_duration_ms,
        r.audio_ts_monotonic,
        r.encoder_stalled,
        r.audio_pump_drops,
        r.audio_mic2_samples,
        r.audio_mic2_dropped,
        r.audio_mic2_duration_ms,
        if r.audio_mic2_path.as_os_str().is_empty() {
            "-".to_string()
        } else {
            r.audio_mic2_path.display().to_string()
        },
        r.camera_active,
        r.camera_frames,
        r.camera_ready_ms,
        r.camera_overlay,
        r.preparing_ms,
        r.screen_ready_ms,
        r.audio_ready_ms,
        r.first_video_pts_ms,
        r.first_audio_pts_ms,
        r.first_frame_white_pct,
        r.first_frame_black_pct,
        r.paused_ms,
        r.pause_events,
        r.branding,
        r.mouse_fx,
        r.mouse_clicks,
        r.output_path.display(),
    )
}

/// Spin threads for the CPU-overload matrix entry; stop when `done`.
fn stress_threads(n: usize, done: Arc<AtomicBool>) {
    for _ in 0..n {
        let d = Arc::clone(&done);
        std::thread::spawn(move || {
            let mut x = 0u64;
            while !d.load(Ordering::Relaxed) {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                std::hint::black_box(x);
            }
        });
    }
}

/// `recorder-cli --repair <in.mp4> [out.mp4]` — Bandicam-bdfix class
/// repair: remux a fragmented (or crash-truncated) mp4 into a regular
/// one, then prove it through the real validation + decode paths.
fn repair_cli(args: &[String], pos: usize) -> ! {
    let Some(in_s) = args.get(pos + 1).filter(|s| !s.starts_with("--")) else {
        eprintln!("--repair needs an input file: recorder-cli --repair <in.mp4> [out.mp4]");
        exit(2);
    };
    let input = PathBuf::from(in_s);
    let output = args
        .get(pos + 2)
        .filter(|s| !s.starts_with("--"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("rec");
            input.with_file_name(format!("{stem}.fixed.mp4"))
        });
    if !input.is_file() {
        eprintln!("repair: input {} not found", input.display());
        exit(2);
    }
    println!("repair: {} -> {}", input.display(), output.display());
    let st = match media_encoder::remux_fmp4_to_mp4(&input, &output) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("repair failed: {e}");
            exit(1);
        }
    };
    println!(
        "remux: fragments={} kept={} truncated_tail={} bytes {} -> {}",
        st.fragments, st.fragments_kept, st.truncated_tail, st.input_bytes, st.output_bytes
    );
    for t in &st.tracks {
        println!(
            "  track {} ts={}: {} samples ({} keyframes, {} dropped) {:.1}s",
            t.track_id,
            t.timescale,
            t.samples,
            t.keyframes,
            t.dropped,
            t.duration_ms as f64 / 1000.0
        );
    }
    println!("duration: {:.1}s", st.duration_ms as f64 / 1000.0);

    // Verify through the real MF read-back + decode path.
    media_encoder::mf_startup().unwrap_or_else(|e| {
        eprintln!("MFStartup: {e}");
        exit(1)
    });
    let v = media_encoder::validate_mp4(&output, true);
    println!(
        "validate: ok={} dur={:.1}s video_samples={} ts_mono={} audio={} audio_samples={} {}x{} err={:?}",
        v.ok,
        v.duration_s,
        v.video_samples,
        v.ts_monotonic,
        v.has_audio,
        v.audio_samples,
        v.w,
        v.h,
        v.error
    );
    if !v.ok {
        eprintln!("repair verify: output failed validation");
        exit(1);
    }
    // Decode evidence across the file: start / middle / near-end.
    let dur_100ns = (v.duration_s * 10_000_000.0) as i64;
    for (label, pos) in [
        ("start", 0i64),
        ("mid", dur_100ns / 2),
        ("end", (dur_100ns as f64 * 0.97) as i64),
    ] {
        match media_encoder::validate::read_decoded_frames_at(&output, pos, 4) {
            Ok(fr) => {
                let first = fr.first().map(|f| f.ts_100ns).unwrap_or(-1);
                println!(
                    "decode @{label}: {} frames (first_ts={:.2}s, {}px)",
                    fr.len(),
                    first as f64 / 10_000_000.0,
                    fr.first().map(|f| f.pixels).unwrap_or(0)
                );
                if fr.is_empty() {
                    eprintln!("repair verify: no decodable frames at {label}");
                    exit(1);
                }
            }
            Err(e) => {
                eprintln!("repair verify: decode @{label} failed: {e}");
                exit(1);
            }
        }
    }
    println!("repair: OK");
    exit(0);
}

fn parse_fault(s: &str) -> Fault {
    match s.split(':').collect::<Vec<_>>().as_slice() {
        ["diskfull", n] => Fault::DiskFullAtSample(n.parse().unwrap_or(0)),
        ["encode", n] => Fault::EncodeErrorAtSample(n.parse().unwrap_or(0)),
        ["capture", n] => Fault::CaptureErrorAtSample(n.parse().unwrap_or(0)),
        ["diskfull-finalize"] => Fault::DiskFullAtFinalize,
        ["enc-init"] => Fault::EncoderInitFailure,
        ["dev-init"] => Fault::DeviceInitFailure,
        ["wgc-init"] => Fault::WgcInitFailure,
        ["devremoved", n] => Fault::DeviceRemovedAt(n.parse().unwrap_or(0)),
        ["monlost"] => Fault::MonitorLost,
        _ => {
            eprintln!(
                "unknown --fault '{s}' (diskfull:N encode:N capture:N diskfull-finalize enc-init \
                 dev-init wgc-init devremoved:N monlost)"
            );
            exit(2);
        }
    }
}

fn main() {
    // Console app — stderr is live — but the persistent file keeps a
    // record after the window closes, same as the GUI.
    sco_log::init();
    sco_log::install_panic_hook();
    sco_log::section("recorder-cli start");
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = args.iter().position(|a| a == "--repair") {
        repair_cli(&args, pos);
    }
    if args.iter().any(|a| a == "--list-windows") {
        for w in capture_screen::enumerate_windows() {
            println!(
                "hwnd={} visible={} {}x{} @ ({},{})  \"{}\"",
                w.hwnd,
                w.visible,
                w.rect.right - w.rect.left,
                w.rect.bottom - w.rect.top,
                w.rect.left,
                w.rect.top,
                w.title
            );
        }
        return;
    }
    if args.iter().any(|a| a == "--list-audio") {
        println!("microphones:");
        for d in capture_audio::enumerate_devices(capture_audio::Flow::Mic) {
            println!("id={} name={}", d.id, d.name);
        }
        println!("system loopback render endpoints:");
        for d in capture_audio::enumerate_devices(capture_audio::Flow::Loopback) {
            println!("id={} name={}", d.id, d.name);
        }
        return;
    }

    if args.iter().any(|a| a == "--list-cameras") {
        for d in capture_camera::enumerate_cameras() {
            println!("id={} name={}", d.id, d.name);
        }
        return;
    }

    if args.iter().any(|a| a == "--list-monitors") {
        for m in enumerate_monitors() {
            println!(
                "{} [{}] {}x{} @ ({},{}) primary={}",
                m.device,
                m.device_id,
                m.width(),
                m.height(),
                m.left,
                m.top,
                m.primary
            );
        }
        return;
    }

    let prof_arg = arg_val(&args, "--profile").unwrap_or("540p15").to_string();
    // D6.6: `--profile auto` resolves a profile from cached/probed
    // hardware capabilities; `--reprobe` forces a fresh quick probe.
    let prof_name = if prof_arg.eq_ignore_ascii_case("auto") {
        resolve_auto_profile(args.iter().any(|a| a == "--reprobe"))
    } else {
        prof_arg.clone()
    };
    let mut profile = profiles::by_name(&prof_name).unwrap_or_else(|| {
        eprintln!("unknown profile '{prof_name}'");
        usage();
    });
    // F1 manual overrides: profile remains the backend selection;
    // resolution/FPS/bitrate are explicit user configuration, never a
    // silent quality downgrade.
    if let Some(v) = arg_val(&args, "--width").and_then(|x| x.parse::<u32>().ok()) {
        profile.width = v;
    }
    if let Some(v) = arg_val(&args, "--height").and_then(|x| x.parse::<u32>().ok()) {
        profile.height = v;
    }
    if let Some(v) = arg_val(&args, "--fps").and_then(|x| x.parse::<u32>().ok()) {
        profile.fps = v;
    }
    if let Some(v) = arg_val(&args, "--bitrate-kbps").and_then(|x| x.parse::<u32>().ok()) {
        profile.bitrate = v * 1000;
    }
    if let Err(e) = profiles::validate_manual_override(
        profile.width,
        profile.height,
        profile.fps,
        profile.bitrate,
    ) {
        eprintln!("invalid manual video configuration: {e}");
        exit(2);
    }
    let duration = arg_val(&args, "--duration")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(10);
    let cycles = arg_val(&args, "--cycles")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    let stress = arg_val(&args, "--stress")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let monitor = arg_val(&args, "--monitor").map(|s| s.to_string());
    // F1: --window <hwnd|title-substring>, --region x,y,w,h (source px).
    let window: Option<isize> = arg_val(&args, "--window").map(|s| {
        capture_screen::find_window(s)
            .unwrap_or_else(|| {
                eprintln!("window '{s}' not found");
                exit(2);
            })
            .hwnd
    });
    let region: Option<(u32, u32, u32, u32)> = arg_val(&args, "--region").map(|s| {
        let v: Vec<u32> = s.split(',').filter_map(|t| t.trim().parse().ok()).collect();
        if v.len() != 4 || v[2] == 0 || v[3] == 0 {
            eprintln!("--region needs x,y,w,h (w,h > 0)");
            exit(2);
        }
        (v[0], v[1], v[2], v[3])
    });
    // F2: --mic [device-id|""] , --system-audio, device selection + mix gain.
    let audio_mic = if args.iter().any(|a| a == "--mic") {
        match arg_val(&args, "--mic") {
            // Bare `--mic` means default endpoint; the next flag is not a value.
            Some(v) if !v.starts_with("--") => Some(v.to_string()),
            _ => Some(String::new()),
        }
    } else {
        None
    };
    let audio_system = args.iter().any(|a| a == "--system-audio");
    let audio_system_device = arg_val(&args, "--system-device").map(|s| s.to_string());
    let audio_mic_volume = arg_val(&args, "--mic-vol")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(1.0);
    let audio_system_volume = arg_val(&args, "--system-vol")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(1.0);
    // Backup mic: second endpoint → separate <stem>.mic2.m4a next to
    // the mp4 (NOT mixed into the video). Bare `--mic2` = default
    // capture endpoint, same idiom as --mic.
    let audio_mic2 = if args.iter().any(|a| a == "--mic2") {
        match arg_val(&args, "--mic2") {
            Some(v) if !v.starts_with("--") => Some(v.to_string()),
            _ => Some(String::new()),
        }
    } else {
        None
    };
    let audio_mic2_volume = arg_val(&args, "--mic2-vol")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(1.0);
    // F3: --camera [device-id|""] (bare flag like --mic) + optional
    // overlay rect in output pixels.
    let camera = if args.iter().any(|a| a == "--camera") {
        match arg_val(&args, "--camera") {
            Some(v) if !v.starts_with("--") => Some(v.to_string()),
            _ => Some(String::new()),
        }
    } else {
        None
    };
    let cam_w = arg_val(&args, "--cam-w").and_then(|s| s.parse::<u32>().ok());
    let cam_h = arg_val(&args, "--cam-h").and_then(|s| s.parse::<u32>().ok());
    // Full overlay config: --cam-shape/pos/size/margin/radius/border*/
    // mirror/stretch; --cam-x/y/w/h keep working as a Custom rect.
    let mut camera_overlay = recorder_core::CameraOverlayConfig::default();
    if let Some(v) = arg_val(&args, "--cam-shape") {
        camera_overlay.shape = recorder_core::CameraShape::from_name(v).unwrap_or_else(|| {
            eprintln!("unknown --cam-shape '{v}' (rect roundrect circle square roundsquare)");
            exit(2);
        });
    }
    if let Some(v) = arg_val(&args, "--cam-pos") {
        camera_overlay.position =
            recorder_core::CameraPosition::from_name(v).unwrap_or_else(|| {
                eprintln!("unknown --cam-pos '{v}' (tl tc tr ml c mr bl bc br custom)");
                exit(2);
            });
    }
    if let Some(v) = arg_val(&args, "--cam-size").and_then(|s| s.parse::<u32>().ok()) {
        camera_overlay.size_pct = v.clamp(5, 90);
    }
    if let Some(v) = arg_val(&args, "--cam-margin").and_then(|s| s.parse::<u32>().ok()) {
        camera_overlay.margin = v;
    }
    if let Some(v) = arg_val(&args, "--cam-radius").and_then(|s| s.parse::<u32>().ok()) {
        camera_overlay.corner_radius = v;
    }
    if args.iter().any(|a| a == "--cam-border") {
        camera_overlay.border = true;
    }
    if let Some(v) = arg_val(&args, "--cam-border-color") {
        let c: Vec<u8> = v.split(',').filter_map(|t| t.trim().parse().ok()).collect();
        if c.len() != 3 {
            eprintln!("--cam-border-color needs r,g,b");
            exit(2);
        }
        camera_overlay.border_rgb = [c[0], c[1], c[2]];
    }
    if let Some(v) = arg_val(&args, "--cam-border-w").and_then(|s| s.parse::<u32>().ok()) {
        camera_overlay.border_width = v.max(1);
    }
    if args.iter().any(|a| a == "--cam-mirror") {
        camera_overlay.mirror = true;
    }
    if args.iter().any(|a| a == "--cam-stretch") {
        camera_overlay.aspect_lock = false;
    }
    match (cam_w, cam_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            let x = arg_val(&args, "--cam-x")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or_else(|| profile.width.saturating_sub(w + 8));
            let y = arg_val(&args, "--cam-y")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or_else(|| profile.height.saturating_sub(h + 8));
            camera_overlay.position = recorder_core::CameraPosition::Custom;
            camera_overlay.custom = Some((x, y, w, h));
        }
        _ => {} // engine default: bottom-right ~25% width
    }
    let fault = arg_val(&args, "--fault")
        .map(parse_fault)
        .unwrap_or(Fault::None);
    let csv = arg_val(&args, "--csv").map(PathBuf::from);
    // F4: countdown before capture starts; cursor baked into WGC
    // frames can be disabled; --pause-at/--pause-for drive a real
    // pause mid-session for verification.
    let countdown_secs = arg_val(&args, "--countdown")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let show_cursor = !args.iter().any(|a| a == "--no-cursor");
    // Branding: --brand-header/--brand-footer FILE (+ shared
    // --brand-layout/--brand-opacity/--brand-height). Files decode in
    // PREPARING — a bad path is a hard session error.
    let brand_header = arg_val(&args, "--brand-header").map(PathBuf::from);
    let brand_footer = arg_val(&args, "--brand-footer").map(PathBuf::from);
    let brand_opacity = arg_val(&args, "--brand-opacity")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(100)
        .min(100);
    let brand_height = arg_val(&args, "--brand-height")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|h| *h > 0);
    let brand_layout = match arg_val(&args, "--brand-layout") {
        Some(v) => recorder_core::BrandingLayout::from_name(v).unwrap_or_else(|| {
            eprintln!("unknown --brand-layout '{v}' (overlay|reserve)");
            exit(2);
        }),
        None => recorder_core::BrandingLayout::ReserveSpace,
    };
    let branding = if brand_header.is_some() || brand_footer.is_some() {
        Some(recorder_core::BrandingSpec {
            header: brand_header
                .map(|p| recorder_core::BannerSpec::new(p, brand_opacity, brand_height)),
            footer: brand_footer
                .map(|p| recorder_core::BannerSpec::new(p, brand_opacity, brand_height)),
            layout: brand_layout,
        })
    } else {
        None
    };
    // Mouse effects: --mouse-highlight / --mouse-clicks / cursor
    // scale+color. Any of them enables the compositor-drawn path —
    // the native WGC/GDI cursors are disabled (no double-draw).
    let mouse_fx = {
        let want_hl = args.iter().any(|a| a == "--mouse-highlight");
        let want_clicks = args.iter().any(|a| a == "--mouse-clicks");
        let scale = arg_val(&args, "--cursor-scale")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(100)
            .clamp(50, 250);
        let color = arg_val(&args, "--cursor-color").map(|s| {
            let c: Vec<u8> = s.split(',').filter_map(|t| t.trim().parse().ok()).collect();
            if c.len() != 3 {
                eprintln!("--cursor-color needs r,g,b");
                exit(2);
            }
            [c[0], c[1], c[2]]
        });
        if want_hl || want_clicks || scale != 100 || color.is_some() {
            let mut f = recorder_core::MouseFxConfig {
                show_cursor,
                ..Default::default()
            };
            if !want_hl {
                f.highlight = None;
            }
            if !want_clicks {
                f.click_fx = recorder_core::ClickFxConfig {
                    left: None,
                    right: None,
                    ..Default::default()
                };
            }
            f.cursor_scale_pct = scale;
            f.cursor_color = color;
            Some(f)
        } else {
            None
        }
    };
    let extras = recorder_core::SessionExtras { branding, mouse_fx };
    let pause_at = arg_val(&args, "--pause-at").and_then(|s| s.parse::<u64>().ok());
    let pause_for = arg_val(&args, "--pause-for")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(2);
    let out = arg_val(&args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("rec_{prof_name}.mp4")));

    // P0 recovery: salvage `.part` orphans a previous KILLED run left
    // in the output dir before this session starts — same routine the
    // GUI runs at App::new. Printed AND logged (evidence both ways).
    if let Some(dir) = out.parent() {
        for it in recorder_core::recovery::recover_output_dir(dir) {
            match &it.result {
                recorder_core::recovery::SalvageResult::Repaired(p) => {
                    println!("recovered: {} -> {}", it.part.display(), p.display());
                    sco_log::slog!(
                        "recovery: salvaged {} -> {}",
                        it.part.display(),
                        p.display()
                    );
                }
                recorder_core::recovery::SalvageResult::Unrecoverable(why) => {
                    eprintln!("unrecoverable: {} ({why})", it.part.display());
                    sco_log::slog!("recovery: {} unrecoverable: {why}", it.part.display());
                }
            }
        }
    }

    // --- Failure-path matrix entries (exit fast, evidence in output) ---
    if args.iter().any(|a| a == "--bad-path-test") {
        let cfg = SessionConfig {
            profile,
            output: PathBuf::from("Z:\\no\\such\\dir\\x.mp4"),
            monitor: None,
            window: None,
            region: None,
            fault: Fault::None,
            metrics_csv: None,
            audio_mic: None,
            audio_system: false,
            audio_system_device: None,
            audio_mic_volume: 1.0,
            audio_system_volume: 1.0,
            audio_mic2: None,
            audio_mic2_volume: 1.0,
            camera: None,
            camera_overlay: recorder_core::CameraOverlayConfig::default(),
            camera_warm: None,
            countdown_secs: 0,
            show_cursor: true,
        };
        match Session::start(cfg) {
            Ok(s) => println!("{}", report_text(&s.wait())),
            Err(e) => println!("start rejected (expected): {e}"),
        }
        return;
    }
    if args.iter().any(|a| a == "--bad-monitor-test") {
        let cfg = SessionConfig {
            profile,
            output: PathBuf::from("badmon.mp4"),
            monitor: Some("\\\\.\\DISPLAY99".into()),
            window: None,
            region: None,
            fault: Fault::None,
            metrics_csv: None,
            audio_mic: None,
            audio_system: false,
            audio_system_device: None,
            audio_mic_volume: 1.0,
            audio_system_volume: 1.0,
            audio_mic2: None,
            audio_mic2_volume: 1.0,
            camera: None,
            camera_overlay: recorder_core::CameraOverlayConfig::default(),
            camera_warm: None,
            countdown_secs: 0,
            show_cursor: true,
        };
        match Session::start(cfg) {
            Ok(s) => println!("{}", report_text(&s.wait())),
            Err(e) => println!("start rejected (expected): {e}"),
        }
        return;
    }
    if args.iter().any(|a| a == "--concurrent-test") {
        let cfg = SessionConfig {
            profile,
            output: out.clone(),
            monitor: monitor.clone(),
            window: None,
            region: None,
            fault: Fault::None,
            metrics_csv: None,
            audio_mic: None,
            audio_system: false,
            audio_system_device: None,
            audio_mic_volume: 1.0,
            audio_system_volume: 1.0,
            audio_mic2: None,
            audio_mic2_volume: 1.0,
            camera: None,
            camera_overlay: recorder_core::CameraOverlayConfig::default(),
            camera_warm: None,
            countdown_secs: 0,
            show_cursor: true,
        };
        let s1 = Session::start(cfg).expect("first session must start");
        let cfg2 = SessionConfig {
            profile,
            output: PathBuf::from("concurrent_2.mp4"),
            monitor: None,
            window: None,
            region: None,
            fault: Fault::None,
            metrics_csv: None,
            audio_mic: None,
            audio_system: false,
            audio_system_device: None,
            audio_mic_volume: 1.0,
            audio_system_volume: 1.0,
            audio_mic2: None,
            audio_mic2_volume: 1.0,
            camera: None,
            camera_overlay: recorder_core::CameraOverlayConfig::default(),
            camera_warm: None,
            countdown_secs: 0,
            show_cursor: true,
        };
        match Session::start(cfg2) {
            Ok(_) => println!("concurrent start: UNEXPECTEDLY ACCEPTED"),
            Err(e) => println!("concurrent start rejected (expected): {e}"),
        }
        std::thread::sleep(Duration::from_secs(2));
        s1.stop();
        let r = s1.wait();
        println!("first session: {}", r.final_state.name());
        return;
    }
    if args.iter().any(|a| a == "--stop-twice-test") {
        let cfg = SessionConfig {
            profile,
            output: out.clone(),
            monitor: monitor.clone(),
            window: None,
            region: None,
            fault: Fault::None,
            metrics_csv: None,
            audio_mic: None,
            audio_system: false,
            audio_system_device: None,
            audio_mic_volume: 1.0,
            audio_system_volume: 1.0,
            audio_mic2: None,
            audio_mic2_volume: 1.0,
            camera: None,
            camera_overlay: recorder_core::CameraOverlayConfig::default(),
            camera_warm: None,
            countdown_secs: 0,
            show_cursor: true,
        };
        let s = Session::start(cfg).expect("session must start");
        std::thread::sleep(Duration::from_secs(2));
        s.stop();
        s.stop(); // idempotent — must not panic/hang/double-finalize
        s.stop();
        let r = s.wait();
        println!(
            "stop x3 -> {} err={} written={} dur={:.2}s",
            r.final_state.name(),
            r.error.as_deref().unwrap_or("-"),
            r.frames_written,
            r.mp4_duration_s
        );
        return;
    }

    let mut all_ok = true;
    let mut gdi_before: Option<u32> = None;
    let mut log = String::new();
    for c in 0..cycles {
        let path = if cycles > 1 {
            out.with_file_name(format!("cycle_{c:04}.mp4"))
        } else {
            out.clone()
        };
        let cfg = SessionConfig {
            profile,
            output: path.clone(),
            monitor: monitor.clone(),
            window,
            region,
            audio_mic: audio_mic.clone(),
            audio_system,
            audio_system_device: audio_system_device.clone(),
            audio_mic_volume,
            audio_system_volume,
            audio_mic2: audio_mic2.clone(),
            audio_mic2_volume,
            camera: camera.clone(),
            camera_warm: None,
            camera_overlay,
            countdown_secs,
            show_cursor,
            fault: fault.clone(),
            metrics_csv: csv.clone(),
        };
        let sess = match Session::start_with(cfg, extras.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("cycle {c}: start rejected: {e}");
                all_ok = false;
                break;
            }
        };

        let done = Arc::new(AtomicBool::new(false));
        if stress > 0 {
            stress_threads(stress, Arc::clone(&done));
        }

        // Wait until RECORDING or ERROR, then run for `duration`.
        // The readiness gate can legitimately hold PREPARING for the
        // full 30 s device timeout (a slow USB camera negotiates ~19s);
        // surface which source is still pending instead of silence.
        let deadline = std::time::Instant::now() + Duration::from_secs(45 + countdown_secs as u64);
        let mut last_cd: Option<u32> = None;
        let mut last_prep = String::new();
        while sess.state() == State::Preparing && std::time::Instant::now() < deadline {
            let prep = sess.preparing_status();
            if prep != last_prep {
                println!("preparing: {prep}");
                last_prep = prep;
            }
            if let Some(rem) = sess.countdown_remaining() {
                if last_cd != Some(rem) {
                    println!("countdown {rem}...");
                    last_cd = Some(rem);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if cycles == 1 {
            println!(
                "state={} profile={} duration={}s out={}",
                sess.state().name(),
                profile.name,
                duration,
                path.display()
            );
        }
        // F4 drive: optional mid-run pause (--pause-at/--pause-for).
        let rec_begin = std::time::Instant::now();
        let mut paused_done = pause_at.is_none();
        while rec_begin.elapsed() < Duration::from_secs(duration) {
            if !paused_done && rec_begin.elapsed().as_secs() >= pause_at.unwrap_or(u64::MAX) {
                println!("pause() at {}s for {}s", pause_at.unwrap_or(0), pause_for);
                if sess.pause() {
                    std::thread::sleep(Duration::from_secs(pause_for));
                    println!("resume() — paused_ms={}", sess.paused_ms());
                    sess.resume();
                } else {
                    println!("pause() rejected (state={})", sess.state().name());
                }
                paused_done = true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        sess.stop();
        done.store(true, Ordering::Relaxed);
        let r = sess.wait();
        if gdi_before.is_none() {
            gdi_before = Some(r.gdi_handles_start);
        }
        let ok = r.final_state == State::Completed
            && r.error.is_none()
            && r.output_bytes > 1024
            && r.output_media_duration_ms > 0;
        all_ok &= ok;
        log.push_str(&format!("--- cycle {c} ---\n{}\n", report_text(&r)));
        if cycles > 1 && c % 10 == 0 {
            eprintln!(
                "cycle {c}: {} gdi {}->{} captured={} written={}",
                r.final_state.name(),
                r.gdi_handles_start,
                r.gdi_handles_end,
                r.frames_captured,
                r.frames_written
            );
        }
        drop(sess); // releases SESSION_ACTIVE
    }
    if let Some(g0) = gdi_before {
        log.push_str(&format!("gdi_handles session-start baseline={g0}\n"));
    }
    if let Some(rf) = arg_val(&args, "--report") {
        let _ = std::fs::write(rf, &log);
    } else {
        print!("{log}");
    }
    exit(if all_ok { 0 } else { 1 });
}

//! WASAPI endpoint probe — per-step init timing + first-packet
//! latency for every active capture/loopback endpoint. Diagnostic
//! tool for "audio endpoint hangs readiness gate" reports: runs each
//! stage of AudioCapture's init with millisecond timestamps so a dead
//! or wedged endpoint shows WHICH call stalls (Activate / GetMixFormat
//! / Initialize / Start / first delivered packet).
//!
//! Usage: audio-probe [--ms N]   (packet-watch window per endpoint,
//! default 6000ms; pass `--id <endpoint>` to probe just one)

use std::sync::mpsc;
use std::time::{Duration, Instant};

use capture_audio::{enumerate_devices, Flow};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

fn probe_endpoint(flow: Flow, id: &str, name: &str, watch_ms: u64) {
    let flow_name = if flow == Flow::Mic { "mic" } else { "loopback" };
    // Each stage runs on the calling thread with a timestamp so a hang
    // is visible as "last printed step never returned".
    unsafe {
        let t = Instant::now();
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        println!("[{flow_name}] {name}\n    id={id}");
        let en: IMMDeviceEnumerator = match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        {
            Ok(e) => e,
            Err(e) => {
                println!("    FAIL CoCreateInstance enumerator: {e}");
                return;
            }
        };
        let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
        let dev: IMMDevice = match en.GetDevice(PWSTR(wide.as_ptr() as *mut _)) {
            Ok(d) => d,
            Err(e) => {
                println!("    FAIL GetDevice: {e}");
                return;
            }
        };
        println!("    GetDevice          {:>6}ms", t.elapsed().as_millis());
        let t = Instant::now();
        let client: IAudioClient = match dev.Activate(CLSCTX_ALL, None) {
            Ok(c) => c,
            Err(e) => {
                println!("    FAIL Activate: {e}");
                return;
            }
        };
        println!("    Activate           {:>6}ms", t.elapsed().as_millis());
        let t = Instant::now();
        let fmt = match client.GetMixFormat() {
            Ok(f) => f,
            Err(e) => {
                println!("    FAIL GetMixFormat: {e}");
                return;
            }
        };
        // WAVEFORMATEX is packed(1) — copy fields out via unaligned
        // reads rather than forming references.
        let rate = std::ptr::read_unaligned(std::ptr::addr_of!((*fmt).nSamplesPerSec));
        let nch = std::ptr::read_unaligned(std::ptr::addr_of!((*fmt).nChannels));
        println!(
            "    GetMixFormat       {:>6}ms ({rate}Hz {nch}ch)",
            t.elapsed().as_millis(),
        );
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | if flow == Flow::Loopback {
                AUDCLNT_STREAMFLAGS_LOOPBACK
            } else {
                0
            };
        let ev = match CreateEventW(None, false, false, None) {
            Ok(h) => h,
            Err(e) => {
                println!("    FAIL CreateEvent: {e}");
                return;
            }
        };
        let t = Instant::now();
        if let Err(e) = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 30_000_000, 0, fmt, None)
        {
            println!("    FAIL Initialize: {e}");
            let _ = CloseHandle(ev);
            return;
        }
        println!("    Initialize         {:>6}ms", t.elapsed().as_millis());
        if let Err(e) = client.SetEventHandle(ev) {
            println!("    FAIL SetEventHandle: {e}");
            let _ = CloseHandle(ev);
            return;
        }
        let cap: IAudioCaptureClient = match client.GetService() {
            Ok(c) => c,
            Err(e) => {
                println!("    FAIL GetService: {e}");
                let _ = CloseHandle(ev);
                return;
            }
        };
        let t = Instant::now();
        if let Err(e) = client.Start() {
            println!("    FAIL Start: {e}");
            let _ = CloseHandle(ev);
            return;
        }
        println!("    Start              {:>6}ms", t.elapsed().as_millis());
        // Watch: how long until the FIRST packet, how many in watch_ms.
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_millis(watch_ms);
        let mut packets = 0u32;
        let mut frames = 0u64;
        let mut waits = 0u32;
        let mut timeouts = 0u32;
        let mut first_pkt: Option<u128> = None;
        while Instant::now() < deadline {
            if WaitForSingleObject(ev, 200) != WAIT_OBJECT_0 {
                timeouts += 1;
                // Probe GetBuffer even when the event did NOT fire —
                // distinguishes "endpoint idle, stream healthy" from
                // "endpoint dead" (an error here = broken).
                let mut n0 = 0u32;
                let mut d0 = std::ptr::null_mut();
                let mut f0 = 0u32;
                match cap.GetBuffer(&mut d0, &mut n0, &mut f0, None, None) {
                    Ok(()) => {
                        if n0 > 0 {
                            packets += 1;
                            frames += n0 as u64;
                            if first_pkt.is_none() {
                                first_pkt = Some(t0.elapsed().as_millis());
                            }
                        }
                        let _ = cap.ReleaseBuffer(n0);
                    }
                    Err(e) => println!("    GetBuffer (no-event) err: {e}"),
                }
                continue;
            }
            waits += 1;
            loop {
                let mut n = 0u32;
                let mut data = std::ptr::null_mut();
                let mut f = 0u32;
                match cap.GetBuffer(&mut data, &mut n, &mut f, None, None) {
                    Ok(()) => {
                        if n == 0 {
                            let _ = cap.ReleaseBuffer(0);
                            break;
                        }
                        packets += 1;
                        frames += n as u64;
                        if first_pkt.is_none() {
                            first_pkt = Some(t0.elapsed().as_millis());
                        }
                        let _ = cap.ReleaseBuffer(n);
                    }
                    Err(e) => {
                        println!("    GetBuffer err: {e}");
                        break;
                    }
                }
            }
        }
        let _ = client.Stop();
        let _ = CloseHandle(ev);
        match first_pkt {
            Some(ms) => println!(
                "    first-packet {ms}ms — {packets} packets / {frames} frames in {watch_ms}ms \
                 (event wakes={waits} timeouts={timeouts})"
            ),
            None => {
                println!("    NO PACKETS in {watch_ms}ms (event wakes={waits} timeouts={timeouts})")
            }
        }
    }
}

/// Resolve the system-default endpoint id for a flow (eConsole role).
fn default_endpoint_id(flow: Flow) -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let df = if flow == Flow::Mic { eCapture } else { eRender };
        let dev = en.GetDefaultAudioEndpoint(df, eConsole).ok()?;
        dev.GetId().ok()?.to_string().ok()
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let watch_ms = args
        .iter()
        .position(|a| a == "--ms")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(6000);
    let only = args
        .iter()
        .position(|a| a == "--id")
        .and_then(|i| args.get(i + 1))
        .cloned();

    // --default: resolve the system default endpoint id for each flow
    // (same selection `AudioCapture::new(None)` would use).
    let default_only = args.iter().any(|a| a == "--default");
    // Init runs per endpoint on a worker so a wedged blocking COM call
    // reports "still running after Ns" instead of hanging the probe.
    for flow in [Flow::Mic, Flow::Loopback] {
        for d in enumerate_devices(flow) {
            if let Some(want) = &only {
                if &d.id != want {
                    continue;
                }
            }
            if default_only && d.id != default_endpoint_id(flow).unwrap_or_default() {
                continue;
            }
            let (flow, id, name) = (flow, d.id.clone(), d.name.clone());
            let (tx, rx) = mpsc::channel::<()>();
            std::thread::spawn(move || {
                probe_endpoint(flow, &id, &name, watch_ms);
                let _ = tx.send(());
            });
            let deadline = Duration::from_millis(watch_ms + 30_000);
            if rx.recv_timeout(deadline).is_err() {
                println!("    *** probe thread STILL RUNNING after {:?} — a blocking COM init call is wedged on this endpoint ***", deadline);
                return; // leave the thread parked; process exit reaps it
            }
        }
    }
}

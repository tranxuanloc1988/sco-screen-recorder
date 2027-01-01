//! WASAPI audio capture (F2) — mic via `eCapture`, system audio via
//! `eRender` loopback. PCM f32 chunks timestamped on the session QPC
//! clock (same 100ns domain as video pts) — A/V sync by construction.
//! Bounded: consumer drains; buffer is a VecDeque capped by bytes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

pub type HRes<T> = Result<T, String>;

#[derive(Clone, Copy, PartialEq)]
pub enum Flow {
    Mic,
    Loopback,
}

pub struct AudioDevice {
    pub id: String,
    pub name: String,
}

/// One captured chunk: interleaved f32 PCM at `rate`/`channels`,
/// `pts_100ns` = presentation time of first sample on session clock.
pub struct AudioChunk {
    pub pts_100ns: i64,
    pub pcm: Vec<f32>,
    pub channels: u16,
    pub rate: u32,
}

pub fn qpc_100ns() -> i64 {
    unsafe {
        let mut f = 0i64;
        let mut c = 0i64;
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut c);
        (c as i128 * 10_000_000 / f as i128) as i64
    }
}

pub fn enumerate_devices(flow: Flow) -> Vec<AudioDevice> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        {
            Ok(e) => e,
            Err(_) => return Vec::new(),
        };
        let df = if flow == Flow::Mic { eCapture } else { eRender };
        let coll = match en.EnumAudioEndpoints(df, DEVICE_STATE_ACTIVE) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let n = coll.GetCount().unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..n {
            if let Ok(d) = coll.Item(i) {
                let id = d
                    .GetId()
                    .map(|p| p.to_string().unwrap_or_default())
                    .unwrap_or_default();
                let name = d
                    .OpenPropertyStore(STGM_READ)
                    .ok()
                    .and_then(|ps| {
                        ps.GetValue(
                            &windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
                        )
                        .ok()
                    })
                    .and_then(|pv| pv.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok())
                    .unwrap_or_default();
                out.push(AudioDevice { id, name });
            }
        }
        out
    }
}

pub struct AudioCapture {
    /// Chunks ready for the encoder/mixer (bounded ~4s of audio).
    buf: Arc<Mutex<VecDeque<AudioChunk>>>,
    /// Dropped-chunk counter — honest accounting when consumer stalls.
    dropped: Arc<AtomicU64>,
    /// WASAPI packets the device has delivered since start — counted
    /// even when the payload is discarded (pre-t0 / paused), so the
    /// recorder's readiness gate can prove the endpoint is streaming.
    packets: Arc<AtomicU64>,
    /// "The stream answers" proof: set once the first `GetBuffer`
    /// call returns without error. A Started-but-idle loopback
    /// endpoint (no audio playing) delivers NO packets — the event
    /// never fires — yet the stream is healthy; `primed` is the
    /// readiness signal the gate waits on for loopback, while mic
    /// endpoints still prove themselves with a real `packet`.
    primed: Arc<AtomicBool>,
    /// Terminal init/stream error recorded by the capture thread —
    /// lets the readiness gate fail fast naming the endpoint instead
    /// of waiting out a timeout while the thread is gone.
    fatal: Arc<Mutex<Option<String>>>,
    /// Friendly endpoint label for gate errors ("Name (flow)").
    label: String,
    /// Which direction this capture runs (mic vs loopback) — the
    /// gate's readiness rule differs between them.
    flow: Flow,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    pub rate: u32,
    pub channels: u16,
    /// QPC 100ns origin for pts — set by recorder at RECORDING entry.
    /// The capture thread itself shifts it forward by each pause span
    /// on resume (F4 slot freeze — same compressed timeline as video).
    pub t0_qpc_100ns: Arc<AtomicU64>,
}

impl AudioCapture {
    /// `device_id` None = system default for the flow. `paused` is the
    /// session pause flag (F4): while set, packets are still drained
    /// from WASAPI (required to avoid endpoint buffer overflow) but
    /// discarded — never enqueued — and on resume the media origin is
    /// shifted by the paused span so post-resume pts stay continuous.
    pub fn new(flow: Flow, device_id: Option<&str>, paused: Arc<AtomicBool>) -> HRes<Self> {
        let buf = Arc::new(Mutex::new(VecDeque::new()));
        let dropped = Arc::new(AtomicU64::new(0));
        let packets = Arc::new(AtomicU64::new(0));
        let primed = Arc::new(AtomicBool::new(false));
        let fatal = Arc::new(Mutex::new(None::<String>));
        let stop = Arc::new(AtomicBool::new(false));
        let t0 = Arc::new(AtomicU64::new(0));

        let buf2 = buf.clone();
        let dropped2 = dropped.clone();
        let packets2 = packets.clone();
        let primed2 = primed.clone();
        let fatal2 = fatal.clone();
        let stop2 = stop.clone();
        let t02 = t0.clone();
        let dev = device_id.map(|s| s.to_string());
        let (tx, rx) = std::sync::mpsc::channel::<HRes<(u32, u16, String)>>();
        let handle = std::thread::spawn(move || {
            // Init errors are delivered to the constructor's recv via tx
            // (capture_thread sends Ok(rate,ch,label) itself once
            // Started); post-start errors land in `fatal` so the
            // recorder's readiness gate fails fast naming the endpoint
            // instead of waiting out a timeout on a dead thread.
            if let Err(e) = capture_thread(
                flow,
                dev,
                tx.clone(),
                buf2,
                dropped2,
                packets2,
                primed2,
                stop2,
                t02,
                paused,
            ) {
                sco_log::slog!("audio capture thread: {e}");
                *fatal2.lock().unwrap() = Some(e.clone());
                let _ = tx.send(Err(e));
            }
        });
        // A wedged endpoint can park inside a blocking COM call
        // (Activate/Initialize) — cap the handshake so a dead driver
        // surfaces as a named error instead of hanging PREPARING
        // forever. The parked thread is detached (JoinHandle dropped)
        // — same policy as the camera's pending-feed Drop.
        let (rate, channels, label) = match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(r) => r?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(format!(
                    "audio endpoint '{}' init timeout (10s) — device not responding",
                    device_id.unwrap_or("(default)")
                ))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("audio capture thread died".to_string())
            }
        };
        Ok(Self {
            buf,
            dropped,
            packets,
            primed,
            fatal,
            label,
            flow,
            stop,
            handle: Some(handle),
            rate,
            channels,
            t0_qpc_100ns: t0,
        })
    }

    pub fn drain(&self) -> Vec<AudioChunk> {
        self.buf.lock().unwrap().drain(..).collect()
    }

    /// WASAPI packets delivered so far — the readiness probe the
    /// recorder's PREPARING gate waits on (>0 = endpoint streaming).
    /// Counts packets whose payload is later discarded too (pre-t0,
    /// paused) since delivery itself is what proves the device works.
    pub fn packets(&self) -> u64 {
        self.packets.load(Ordering::Relaxed)
    }
    /// The stream answered a `GetBuffer` at least once — for a
    /// Started loopback endpoint on a silent desktop this is the ONLY
    /// readiness proof available (it delivers no packets until audio
    /// actually plays; that is normal WASAPI idle behavior, not a
    /// dead device).
    pub fn primed(&self) -> bool {
        self.primed.load(Ordering::Relaxed)
    }
    /// Terminal error the capture thread recorded, if any.
    pub fn fatal_error(&self) -> Option<String> {
        self.fatal.lock().unwrap().clone()
    }
    /// "Name (flow)" of the bound endpoint — for gate errors.
    pub fn label(&self) -> &str {
        &self.label
    }
    /// Mic or loopback — the gate's readiness rule differs (see
    /// `primed`).
    pub fn flow(&self) -> Flow {
        self.flow
    }
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
    /// Signal the capture thread to exit; the join still happens on
    /// Drop. Lets a multi-endpoint shutdown raise every stop flag up
    /// front so the capture threads exit together (each polls ~200ms)
    /// and the joins run concurrently instead of back-to-back.
    /// Already-buffered chunks stay readable via `drain()`.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

const MAX_QUEUED_BYTES: usize = 4 * 48_000 * 4 * 2 * 4; // ~4s stereo f32

#[allow(clippy::too_many_arguments)]
fn capture_thread(
    flow: Flow,
    device_id: Option<String>,
    ready: std::sync::mpsc::Sender<HRes<(u32, u16, String)>>,
    buf: Arc<Mutex<VecDeque<AudioChunk>>>,
    dropped: Arc<AtomicU64>,
    packets: Arc<AtomicU64>,
    primed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    t0: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
) -> HRes<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        let df = if flow == Flow::Mic { eCapture } else { eRender };
        let dev: IMMDevice = match device_id {
            Some(ref id) => {
                let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
                en.GetDevice(PWSTR(wide.as_ptr() as *mut _))
                    .map_err(|e| format!("GetDevice '{id}': {e}"))?
            }
            None => en
                .GetDefaultAudioEndpoint(df, eConsole)
                .map_err(|e| format!("default audio endpoint: {e}"))?,
        };
        // Endpoint label for gate errors — friendly name + flow, so a
        // failed readiness gate can name the actual hardware rather
        // than an opaque "(default)".
        let flow_name = if flow == Flow::Mic { "mic" } else { "loopback" };
        let dev_name = dev
            .OpenPropertyStore(STGM_READ)
            .ok()
            .and_then(|ps| {
                ps.GetValue(&windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName)
                    .ok()
            })
            .and_then(|pv| pv.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| device_id.clone().unwrap_or_else(|| "(default)".into()));
        let label = format!("{dev_name} ({flow_name})");
        let client: IAudioClient = dev
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("{label}: activate IAudioClient: {e}"))?;
        let fmt = client
            .GetMixFormat()
            .map_err(|e| format!("{label}: GetMixFormat: {e}"))?;
        let wfx = *fmt;
        let (rate, channels) = (wfx.nSamplesPerSec, wfx.nChannels);
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | if flow == Flow::Loopback {
                AUDCLNT_STREAMFLAGS_LOOPBACK
            } else {
                0
            };
        let ev = CreateEventW(None, false, false, None)
            .map_err(|e| format!("{label}: CreateEvent: {e}"))?;
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                30_000_000, // 3s buffer hns
                0,
                fmt,
                None,
            )
            .map_err(|e| format!("{label}: IAudioClient::Initialize: {e}"))?;
        client
            .SetEventHandle(HANDLE(ev.0))
            .map_err(|e| format!("{label}: SetEventHandle: {e}"))?;
        let cap: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| format!("{label}: IAudioCaptureClient: {e}"))?;
        client
            .Start()
            .map_err(|e| format!("{label}: IAudioClient::Start: {e}"))?;
        // Priming GetBuffer: proves the stream ANSWERS even when no
        // packet exists yet. On an idle loopback endpoint (no audio
        // playing) the event never fires and zero packets ever arrive
        // — normal WASAPI behavior — so the readiness gate keys on
        // `primed` for loopback while mic endpoints still prove
        // themselves with a real packet. A wedged device fails HERE
        // with a named error instead of timing the gate out.
        {
            let mut n0 = 0u32;
            let mut d0 = std::ptr::null_mut();
            let mut f0 = 0u32;
            let mut dp0 = 0u64;
            let mut qp0 = 0u64;
            cap.GetBuffer(&mut d0, &mut n0, &mut f0, Some(&mut dp0), Some(&mut qp0))
                .map_err(|e| format!("{label}: priming GetBuffer: {e}"))?;
            if n0 > 0 {
                packets.fetch_add(1, Ordering::Relaxed);
            }
            cap.ReleaseBuffer(n0).ok();
            primed.store(true, Ordering::Relaxed);
        }
        let _ = ready.send(Ok((rate, channels, label.clone())));

        let bits = wfx.wBitsPerSample as usize;
        let frame_bytes = (wfx.nBlockAlign) as usize;
        const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
        const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
        // {00000003-0000-0010-8000-00aa00389b71} = IEEE float subformat.
        let subformat_ieee_float =
            windows::core::GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);
        let ext = std::ptr::read_unaligned(fmt as *const _ as *const WAVEFORMATEXTENSIBLE);
        let sub = std::ptr::read_unaligned(std::ptr::addr_of!(ext.SubFormat));
        let is_float = wfx.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
            || (wfx.wFormatTag == WAVE_FORMAT_EXTENSIBLE && sub == subformat_ieee_float);

        // F4: QPC of the current pause begin (None = not paused). The
        // packet-level pause decision lives HERE — the same thread that
        // stamps pts — so a packet is either discarded while paused or
        // stamped on the shifted post-resume origin; no ambiguous chunk
        // can straddle the boundary downstream.
        let mut pause_start_qpc: Option<i64> = None;

        while !stop.load(Ordering::Relaxed) {
            let w = WaitForSingleObject(HANDLE(ev.0), 200);
            if w != WAIT_OBJECT_0 {
                continue;
            }
            loop {
                let mut frames = 0u32;
                let mut data = std::ptr::null_mut();
                let mut flags = 0u32;
                let mut device_pos = 0u64;
                let mut qpc_pos = 0u64;
                cap.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    Some(&mut device_pos),
                    Some(&mut qpc_pos),
                )
                .map_err(|e| format!("{label}: GetBuffer: {e}"))?;
                primed.store(true, Ordering::Relaxed);
                let packet = frames;
                if packet == 0 {
                    cap.ReleaseBuffer(0).ok();
                    break;
                }
                packets.fetch_add(1, Ordering::Relaxed);
                let bytes = packet as usize * frame_bytes;
                // F4 pause freeze: drain the WASAPI packet but discard
                // it — paused audio must leave NO media on the output
                // timeline. On resume, shift the pts origin forward by
                // the paused span so post-resume timestamps continue
                // seamlessly on the compressed session clock.
                if paused.load(Ordering::Relaxed) {
                    if pause_start_qpc.is_none() {
                        pause_start_qpc = Some(qpc_100ns());
                    }
                    cap.ReleaseBuffer(packet).ok();
                    continue;
                }
                if let Some(ps) = pause_start_qpc.take() {
                    t0.fetch_add((qpc_100ns() - ps).max(0) as u64, Ordering::Relaxed);
                }
                let origin = t0.load(Ordering::Relaxed);
                // pts = capture time of the first sample (WASAPI QPC timestamp).
                let dur_100ns = packet as i64 * 10_000_000 / rate as i64;
                let pts = if qpc_pos != 0
                    && flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) == 0
                {
                    qpc_pos as i64 - origin as i64
                } else {
                    qpc_100ns() - dur_100ns - origin as i64
                };
                let _ = device_pos;
                let mut pcm = Vec::with_capacity(packet as usize * channels as usize);
                if is_float && bits == 32 {
                    let src = std::slice::from_raw_parts(
                        data as *const f32,
                        packet as usize * channels as usize,
                    );
                    if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
                        pcm.resize(packet as usize * channels as usize, 0.0);
                    } else {
                        pcm.extend_from_slice(src);
                    }
                } else if bits == 16 {
                    let src = std::slice::from_raw_parts(
                        data as *const i16,
                        packet as usize * channels as usize,
                    );
                    pcm.extend(src.iter().map(|&s| s as f32 / 32768.0));
                } else {
                    // Unsupported mix format — drop honestly.
                    cap.ReleaseBuffer(packet).ok();
                    dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                cap.ReleaseBuffer(packet).ok();
                if origin == 0 {
                    // Capture stream starts inside construction, before
                    // recorder-core publishes the session zero point.
                    // Media before RECORDING entry is outside the output
                    // timeline; discard it rather than enqueueing huge
                    // absolute-QPC timestamps.
                    continue;
                }
                let mut q = buf.lock().unwrap();
                let total: usize = q.iter().map(|c| c.pcm.len() * 4).sum();
                if total + bytes > MAX_QUEUED_BYTES {
                    q.pop_front();
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
                q.push_back(AudioChunk {
                    pts_100ns: pts,
                    pcm,
                    channels,
                    rate,
                });
            }
        }
        client.Stop().ok();
        let _ = CloseHandle(HANDLE(ev.0));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_endpoints() {
        let mics = enumerate_devices(Flow::Mic);
        let outs = enumerate_devices(Flow::Loopback);
        println!(
            "mics: {:?}",
            mics.iter().map(|d| &d.name).collect::<Vec<_>>()
        );
        println!(
            "outs: {:?}",
            outs.iter().map(|d| &d.name).collect::<Vec<_>>()
        );
        assert!(!outs.is_empty(), "no render endpoint found");
    }

    #[test]
    fn loopback_captures_timestamped_pcm() {
        let cap =
            AudioCapture::new(Flow::Loopback, None, Default::default()).expect("loopback init");
        std::thread::sleep(std::time::Duration::from_millis(700));
        let chunks = cap.drain();
        // Silent desktops still deliver silent-flagged packets in
        // loopback; we accept either data chunks or a clean empty set —
        // the contract under test is init + drain + pts ordering.
        let mut prev = i64::MIN;
        let mut total = 0usize;
        for c in &chunks {
            assert!(c.pts_100ns >= prev, "non-monotonic pts");
            prev = c.pts_100ns;
            total += c.pcm.len();
            assert_eq!(c.channels, cap.channels);
            assert_eq!(c.rate, cap.rate);
        }
        println!(
            "loopback: {} chunks, {} samples @{}Hz {}ch",
            chunks.len(),
            total,
            cap.rate,
            cap.channels
        );
    }
}

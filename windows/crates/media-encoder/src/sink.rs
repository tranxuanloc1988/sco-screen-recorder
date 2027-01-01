//! IMFSinkWriter wrapper for the unified recording engine.
//!
//! `hw` is a REQUEST flag mapped to MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS.
//! The MFT actually servicing the stream is verified after samples flow
//! via GetTransformForStream (identity returned by `encoder_identity()`)
//! — a `sw` request that somehow resolved to a hardware MFT is reported,
//! never silently accepted.

use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Instant;
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::IPersist;

use crate::encoders::EncEntry;

/// Session-clock helper (100ns) — same QPC domain the pipeline uses
/// for media timestamps, so a watcher can compute how long an
/// in-flight WriteSample has been parked.
pub fn qpc_100ns() -> i64 {
    unsafe {
        let mut f = 0i64;
        let mut c = 0i64;
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut c);
        (c as i128 * 10_000_000 / f as i128) as i64
    }
}

/// Cross-thread `WriteSample` diagnostics — shared between the sink
/// (encoder thread), the audio pump thread (`AudioHandle`), and the
/// session's stall watchdog. `active` names the stream currently
/// inside a WriteSample call (0 = idle, 1 = video, 2 = audio);
/// `start_qpc_100ns` + `pts_100ns` let an observer see exactly which
/// call is parked and for how long — the evidence the "Stop does
/// nothing" wedge needed (throttled WriteSample(video) never returns
/// once the fMP4 mux starves the video stream waiting for audio).
#[derive(Default)]
pub struct WriteDiag {
    /// 0 = idle, 1 = video WriteSample in flight, 2 = audio.
    pub active: AtomicU8,
    /// QPC (100ns) when the in-flight call started.
    pub start_qpc_100ns: AtomicI64,
    /// pts (100ns) of the sample inside the in-flight call.
    pub pts_100ns: AtomicI64,
    /// Slowest observed WriteSample per stream (ms).
    pub max_video_ms: AtomicU64,
    pub max_audio_ms: AtomicU64,
    /// Calls that took >500 ms — sustained throttling evidence.
    pub slow_calls: AtomicU64,
}

/// Stream tags written into `WriteDiag::active`.
pub const WS_IDLE: u8 = 0;
pub const WS_VIDEO: u8 = 1;
pub const WS_AUDIO: u8 = 2;

/// One WriteSample under diagnostics: mark the in-flight slot, call,
/// clear it, log slow returns (>500 ms). The slow-log fires on
/// RETURN — a call that never returns is still visible to the
/// watchdog via the latched `active`/`start` values.
fn timed_write(
    writer: &IMFSinkWriter,
    stream_index: u32,
    tag: u8,
    sample: &IMFSample,
    ts_100ns: i64,
    dur_100ns: i64,
    diag: Option<&WriteDiag>,
) -> Result<u64, String> {
    unsafe {
        sample.SetSampleTime(ts_100ns).map_err(|e| e.to_string())?;
        sample
            .SetSampleDuration(dur_100ns.max(1))
            .map_err(|e| e.to_string())?;
        if let Some(d) = diag {
            d.pts_100ns.store(ts_100ns, Ordering::Relaxed);
            d.start_qpc_100ns.store(qpc_100ns(), Ordering::Relaxed);
            d.active.store(tag, Ordering::Relaxed);
        }
        let t = Instant::now();
        let r = writer.WriteSample(stream_index, sample);
        let ms = t.elapsed().as_millis() as u64;
        if let Some(d) = diag {
            d.active.store(WS_IDLE, Ordering::Relaxed);
            let slot = if tag == WS_VIDEO {
                &d.max_video_ms
            } else {
                &d.max_audio_ms
            };
            slot.fetch_max(ms, Ordering::Relaxed);
            if ms > 500 {
                d.slow_calls.fetch_add(1, Ordering::Relaxed);
            }
        }
        if ms > 500 {
            sco_log::slog!(
                "[enc] WriteSample({}) returned after {}ms (pts={}ms)",
                if tag == WS_VIDEO { "video" } else { "audio" },
                ms,
                ts_100ns / 10_000
            );
        }
        r.map_err(|e| {
            if tag == WS_VIDEO {
                format!("WriteSample: {e}")
            } else {
                format!("WriteSample audio: {e}")
            }
        })?;
        Ok(ms)
    }
}

pub struct SinkConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// true = allow hardware MFTs, false = software-only path.
    pub hw: bool,
    /// MF DXGI device manager bound to the session's D3D11 device —
    /// enables `MF_SINK_WRITER_D3D_MANAGER` so a hardware MFT can
    /// consume `ID3D11Texture2D` samples directly (GPU-resident path).
    /// None → CPU memory-buffer input only.
    pub dxgi_manager: Option<IMFDXGIDeviceManager>,
    /// true = samples will be NV12 DXGI surfaces (`write_tex`) —
    /// input media type negotiates MFVideoFormat_NV12. false = CPU
    /// RGB32 memory buffers (even when a hw MFT encodes; MF inserts a
    /// format converter itself). MUST match the actual write path:
    /// sending DXGI buffers on an RGB32 stream fails E_INVALIDARG.
    pub dxgi_input: bool,
    /// F2: add an AAC audio stream — (rate, channels) of the PCM-f32
    /// samples fed to `write_audio`.
    pub audio: Option<(u32, u16)>,
    /// Crash-safe container: write FRAGMENTED mp4 via
    /// `MFCreateFMPEG4MediaSink` — moov + each completed moof fragment
    /// land on disk as the stream runs, so a killed `.part.mp4` still
    /// plays to the last fragment (Bandicam-style recovery; a regular
    /// mp4 has no moov until Finalize and is dead on a kill). If the
    /// fMP4 sink can't be created we fall back to the standard mp4
    /// sink — LOUDLY LOGGED, never silent.
    pub fmp4: bool,
    /// Optional WriteSample diagnostics shared with the session's
    /// stall watchdog (which stream is in-flight, since when, pts).
    /// Cheap: a few atomic stores per call.
    pub diag: Option<Arc<WriteDiag>>,
}

#[derive(Default)]
pub struct EncStats {
    pub init_ms: u64,
    pub samples_in: u64,
    /// Audio samples written (F2).
    pub audio_samples_in: u64,
    /// Sum of WriteSample wall time (enqueue + MFT queue pressure).
    pub write_total_ms: u64,
    pub write_max_ms: u64,
    pub finalize_ms: u64,
    /// Verified friendly name + [hw]/[sw] tag; None until samples flow.
    pub encoder_name: Option<String>,
    /// True if the verified MFT has the hardware flag.
    pub encoder_hw: Option<bool>,
    /// Sink was bound to a DXGI device manager at creation — texture
    /// samples (`write_tex`) are the GPU-resident input path.
    pub dxgi_input: bool,
    /// Container actually negotiated: "fmp4" (fragmented — kill-safe)
    /// or "mp4" (regular — moov only at Finalize). Reported in the
    /// session log; never assumed from the request flag.
    pub container: &'static str,
}

fn set_ratio(mt: &IMFMediaType, key: &GUID, num: u32, den: u32) -> Result<(), String> {
    unsafe {
        mt.SetUINT64(key, ((num as u64) << 32) | den as u64)
            .map_err(|e| e.to_string())
    }
}

fn mt_video(sub: GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType, String> {
    unsafe {
        let mt = MFCreateMediaType().map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &sub)
            .map_err(|e| e.to_string())?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| e.to_string())?;
        set_ratio(&mt, &MF_MT_FRAME_RATE, fps, 1)?;
        set_ratio(&mt, &MF_MT_FRAME_SIZE, w, h)?;
        set_ratio(&mt, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
        Ok(mt)
    }
}

/// One MF memory buffer per write — the buffer is pooled internally by
/// MF; we still create a fresh IMFMediaBuffer per sample because MF
/// semantics want ownership transfer per sample. Data copy: 1.
fn make_sample(data: &[u8], need: usize) -> Result<IMFSample, String> {
    unsafe {
        let buf = MFCreateMemoryBuffer(need as u32).map_err(|e| e.to_string())?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None).map_err(|e| e.to_string())?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, need);
        buf.Unlock().ok();
        buf.SetCurrentLength(need as u32)
            .map_err(|e| e.to_string())?;
        let sample = MFCreateSample().map_err(|e| e.to_string())?;
        sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
        Ok(sample)
    }
}

pub struct Sink {
    writer: IMFSinkWriter,
    vstream: u32,
    /// F2: audio stream index (u32::MAX = none).
    astream: u32,
    w: u32,
    h: u32,
    /// WriteSample diagnostics shared with the session watchdog.
    diag: Option<Arc<WriteDiag>>,
    /// Negotiated input subtype (RGB32 / ARGB32 / NV12) — the caller
    /// uses it to decide which surface format to hand `write_tex`.
    pub input_sub: GUID,
    pub stats: EncStats,
}

// COM raw pointers aren't auto-Send. The Sink is moved into the
// dedicated encoder thread once and used only there — MF SinkWriter is
// safe for serial use on a non-creating thread in an MTA/no-STA context.
unsafe impl Send for Sink {}

/// Off-thread audio writer: a second COM pointer (AddRef'd clone) into
/// the SAME sink writer, bound to the audio stream. A dedicated pump
/// thread owns this so `WriteSample(audio)` keeps flowing even while
/// `WriteSample(video)` is parked in throttling — the fMP4 mux
/// interleaves A/V and stops requesting video when audio lags, so a
/// blocked video write on the same thread used to starve audio into
/// a self-deadlock (the owner-log wedge: `written` frozen ~13 min).
/// Per-stream writes from different threads are how the throttled
/// writer is meant to be fed; serialization across streams is
/// internal to MF.
pub struct AudioHandle {
    writer: IMFSinkWriter,
    astream: u32,
    diag: Option<Arc<WriteDiag>>,
}

unsafe impl Send for AudioHandle {}

impl AudioHandle {
    /// Write one interleaved f32 PCM chunk to the AAC stream.
    /// Returns the WriteSample wall time (ms).
    pub fn write(&self, pcm_f32: &[f32], ts_100ns: i64, dur_100ns: i64) -> Result<u64, String> {
        if pcm_f32.is_empty() {
            return Ok(0);
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(pcm_f32.as_ptr() as *const u8, pcm_f32.len() * 4) };
        let sample = make_sample(bytes, bytes.len())?;
        timed_write(
            &self.writer,
            self.astream,
            WS_AUDIO,
            &sample,
            ts_100ns,
            dur_100ns,
            self.diag.as_deref(),
        )
    }
}

/// AAC-160kbps output media type — used as the audio AddStream target
/// on the regular-mp4 path AND as the `pAudioMediaType` of
/// `MFCreateFMPEG4MediaSink` on the fMP4 path.
unsafe fn mt_audio_out(rate: u32, ch: u16) -> Result<IMFMediaType, String> {
    let mt = MFCreateMediaType().map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
        .map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch as u32)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AVG_BITRATE, 160_000)
        .map_err(|e| e.to_string())?;
    Ok(mt)
}

/// PCM-f32 input media type for the audio stream.
unsafe fn mt_audio_in(rate: u32, ch: u16) -> Result<IMFMediaType, String> {
    let mt = MFCreateMediaType().map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
        .map_err(|e| e.to_string())?;
    mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch as u32)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, ch as u32 * 4)
        .map_err(|e| e.to_string())?;
    mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * ch as u32 * 4)
        .map_err(|e| e.to_string())?;
    Ok(mt)
}

/// (writer, video stream index, audio stream index or u32::MAX).
type Opened = (IMFSinkWriter, u32, u32);

/// Standard mp4 container: `MFCreateSinkWriterFromURL` resolves the
/// .mp4 mux by extension; streams come from `AddStream` calls.
unsafe fn open_url(
    wide: &[u16],
    attrs: &IMFAttributes,
    out_mt: &IMFMediaType,
    audio: Option<(u32, u16)>,
) -> Result<Opened, String> {
    let writer = MFCreateSinkWriterFromURL(windows::core::PCWSTR(wide.as_ptr()), None, attrs)
        .map_err(|e| format!("MFCreateSinkWriterFromURL: {e}"))?;
    let vstream = writer
        .AddStream(out_mt)
        .map_err(|e| format!("AddStream: {e}"))?;
    let astream = if let Some((rate, ch)) = audio {
        let a_mt = mt_audio_out(rate, ch)?;
        writer
            .AddStream(&a_mt)
            .map_err(|e| format!("AddStream audio: {e}"))?
    } else {
        u32::MAX
    };
    Ok((writer, vstream, astream))
}

/// Fragmented mp4 container (`MFCreateFMPEG4MediaSink`, mf.dll —
/// Windows 10 1703+): moov + sequential moof/mdat fragments are
/// committed as samples flow, so a process kill leaves a file that
/// plays to the last completed fragment. The media sink pre-creates
/// the stream sinks — video index 0, audio index 1 — so NO AddStream
/// calls happen here; the caller SetInputMediaType's by index.
unsafe fn open_fmp4(
    out: &Path,
    attrs: &IMFAttributes,
    out_mt: &IMFMediaType,
    audio: Option<(u32, u16)>,
) -> Result<Opened, String> {
    // MFCreateFile rejects every URL form we tried (0x8007007B) —
    // instead wrap a seekable file IStream (shlwapi, accepts a plain
    // DOS path) as an IMFByteStream via MFCreateMFByteStreamOnStream.
    // The fMP4 sink only needs seek+read+write, which IStream gives.
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
    const STGM_READWRITE: u32 = 0x2;
    const STGM_CREATE: u32 = 0x1000;
    let wide: Vec<u16> = out
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let stm = SHCreateStreamOnFileEx(
        windows::core::PCWSTR(wide.as_ptr()),
        STGM_CREATE | STGM_READWRITE,
        0,
        true,
        None,
    )
    .map_err(|e| format!("SHCreateStreamOnFileEx: {e}"))?;
    let byte_stream = MFCreateMFByteStreamOnStream(&stm)
        .map_err(|e| format!("MFCreateMFByteStreamOnStream: {e}"))?;
    let a_mt = match audio {
        Some((rate, ch)) => Some(mt_audio_out(rate, ch)?),
        None => None,
    };
    let media_sink = MFCreateFMPEG4MediaSink(&byte_stream, out_mt, a_mt.as_ref())
        .map_err(|e| format!("MFCreateFMPEG4MediaSink: {e}"))?;
    let writer = MFCreateSinkWriterFromMediaSink(&media_sink, attrs)
        .map_err(|e| format!("MFCreateSinkWriterFromMediaSink: {e}"))?;
    // Stream indexes are fixed by construction order (video first).
    Ok((writer, 0, if a_mt.is_some() { 1 } else { u32::MAX }))
}

impl Sink {
    pub fn new(out: &Path, cfg: &SinkConfig) -> Result<Self, String> {
        let t0 = Instant::now();
        unsafe {
            let wide: Vec<u16> = out
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4).map_err(|e| e.to_string())?;
            let attrs = attrs.ok_or("MFCreateAttributes none")?;
            // Throttling stays ON (flag = 0): with throttling disabled
            // the sink writer accepts samples faster than the MFT/mux
            // can drain them and the per-sample MF buffers (8 MB each
            // at 1080p) pile up in the internal queue — the unbounded
            // growth RADAR flagged on long sessions. With throttling,
            // an overloaded encoder back-pressures the encoder thread
            // and the pipeline's BOUNDED queue drops the newest frame
            // (queue_drops counter) — bounded memory by design.
            attrs
                .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 0)
                .map_err(|e| e.to_string())?;
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, cfg.hw as u32)
                .map_err(|e| e.to_string())?;
            attrs
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .map_err(|e| e.to_string())?;
            // Register the sink writer's work queue with MMCSS —
            // on a CPU-saturated box the async MFT's work items can
            // starve at default priority (threads were observed
            // exiting over a long session; a starved queue parks the
            // throttled WriteSample indefinitely). Best-effort: a
            // rejected class is logged, never fatal.
            {
                let cls: Vec<u16> = "Pro Audio".encode_utf16().chain(Some(0)).collect();
                if let Err(e) = attrs.SetString(
                    &MF_READWRITE_MMCSS_CLASS,
                    windows::core::PCWSTR(cls.as_ptr()),
                ) {
                    sco_log::slog!("MMCSS class on sink writer rejected: {e} (non-fatal)");
                }
            }
            if let Some(mgr) = &cfg.dxgi_manager {
                attrs
                    .SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, mgr)
                    .map_err(|e| format!("SetUnknown D3D_MANAGER: {e}"))?;
            }

            let out_mt = mt_video(MFVideoFormat_H264, cfg.width, cfg.height, cfg.fps)?;
            out_mt
                .SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate)
                .map_err(|e| e.to_string())?;
            // fMP4 first when requested — a regular-mp4 fallback is
            // logged LOUDLY (crash-salvage works only on fMP4 parts).
            let (writer, vstream, astream, container) = if cfg.fmp4 {
                match open_fmp4(out, &attrs, &out_mt, cfg.audio) {
                    Ok(o) => (o.0, o.1, o.2, "fmp4"),
                    Err(e) => {
                        sco_log::slog!(
                            "fmp4 media sink unavailable ({e}) — \
                             REGULAR mp4 container fallback (killed .part.mp4 unrecoverable)"
                        );
                        let (w, v, a) = open_url(&wide, &attrs, &out_mt, cfg.audio)?;
                        (w, v, a, "mp4")
                    }
                }
            } else {
                let (w, v, a) = open_url(&wide, &attrs, &out_mt, cfg.audio)?;
                (w, v, a, "mp4")
            };
            // Input type follows the write path, not just the encoder:
            // DXGI-surface input negotiates ARGB32 — the sw H.264 MFT
            // accepts NV12 (and would grab a plain-NV12 stream, then
            // fail WriteSample on DXGI buffers); ARGB32 steers MF's
            // selection to DXGI-aware hw encoders. Memory-buffer input
            // stays RGB32.
            let (in_sub, stride) = if cfg.dxgi_input {
                (MFVideoFormat_ARGB32, cfg.width * 4)
            } else {
                (MFVideoFormat_RGB32, cfg.width * 4)
            };
            let input_sub = in_sub;
            let in_mt = mt_video(in_sub, cfg.width, cfg.height, cfg.fps)?;
            in_mt
                .SetUINT32(&MF_MT_DEFAULT_STRIDE, stride)
                .map_err(|e| e.to_string())?;
            if cfg.dxgi_input {
                // Hint MFT selection toward DXGI-aware transforms — a
                // software MFT accepts NV12 too, and picking it makes
                // WriteSample reject DXGI buffers (E_INVALIDARG).
                in_mt
                    .SetUINT32(&MF_SA_D3D11_AWARE, 1)
                    .map_err(|e| e.to_string())?;
            }
            writer
                .SetInputMediaType(vstream, &in_mt, None)
                .map_err(|e| format!("SetInputMediaType: {e}"))?;
            // F2: optional AAC audio stream — in interleaved f32 PCM
            // at the source rate/channels.
            if astream != u32::MAX {
                let (rate, ch) = cfg.audio.unwrap();
                let in_mt = mt_audio_in(rate, ch)?;
                writer
                    .SetInputMediaType(astream, &in_mt, None)
                    .map_err(|e| format!("SetInputMediaType audio: {e}"))?;
            }
            writer
                .BeginWriting()
                .map_err(|e| format!("BeginWriting: {e}"))?;
            let mut s = Self {
                writer,
                vstream,
                astream,
                w: cfg.width,
                h: cfg.height,
                diag: cfg.diag.clone(),
                input_sub,
                stats: EncStats {
                    dxgi_input: cfg.dxgi_input,
                    container,
                    ..Default::default()
                },
            };
            s.stats.init_ms = t0.elapsed().as_millis() as u64;
            Ok(s)
        }
    }

    /// Write one BGRA32 top-down frame. `ts`/`dur` in 100ns units;
    /// timestamps must be monotonic — a dropped frame simply means its
    /// slot never arrives and the previous sample's longer gap stays
    /// valid.
    pub fn write(&mut self, data: &[u8], ts_100ns: i64, dur_100ns: i64) -> Result<(), String> {
        let need = (self.w * self.h * 4) as usize;
        if data.len() < need {
            return Err(format!("frame {} < {need}", data.len()));
        }
        let sample = make_sample(data, need)?;
        self.push_sample(&sample, ts_100ns, dur_100ns)
    }

    /// GPU-resident input: wrap a D3D11 texture as an MF DXGI surface
    /// buffer and write it. Zero-copy on the GPU side — MF/the MFT
    /// reads the texture through the DXGI device manager bound at
    /// `Sink::new`. Only valid when the sink was created with
    /// `dxgi_manager` and the input media type negotiates.
    pub fn write_tex(
        &mut self,
        tex: &ID3D11Texture2D,
        ts_100ns: i64,
        dur_100ns: i64,
    ) -> Result<(), String> {
        let sample = unsafe {
            // Prefer the dedicated surface-sample API — it stamps the
            // DXGI-surface attributes the sink writer validates on
            // WriteSample (plain MFCreateSample+AddBuffer fails
            // E_INVALIDARG on some encoder paths).
            match MFCreateVideoSampleFromSurface(tex) {
                Ok(s) => s,
                Err(_) => {
                    let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)
                        .map_err(|e| format!("MFCreateDXGISurfaceBuffer: {e}"))?;
                    let s = MFCreateSample().map_err(|e| e.to_string())?;
                    s.AddBuffer(&buf).map_err(|e| e.to_string())?;
                    s
                }
            }
        };
        self.push_sample(&sample, ts_100ns, dur_100ns)
    }

    /// F2: write one interleaved f32 PCM chunk to the AAC stream.
    /// No-op safe-guard if the sink has no audio stream (callers gate
    /// on `has_audio`).
    pub fn write_audio(
        &mut self,
        pcm_f32: &[f32],
        ts_100ns: i64,
        dur_100ns: i64,
    ) -> Result<(), String> {
        if self.astream == u32::MAX || pcm_f32.is_empty() {
            return Ok(());
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(pcm_f32.as_ptr() as *const u8, pcm_f32.len() * 4) };
        let sample = make_sample(bytes, bytes.len())?;
        let ms = timed_write(
            &self.writer,
            self.astream,
            WS_AUDIO,
            &sample,
            ts_100ns,
            dur_100ns,
            self.diag.as_deref(),
        )?;
        self.stats.write_total_ms += ms;
        self.stats.write_max_ms = self.stats.write_max_ms.max(ms);
        self.stats.audio_samples_in += 1;
        Ok(())
    }

    /// Handle for the dedicated audio pump thread — a cloned COM
    /// pointer bound to this sink's audio stream. `WriteSample(audio)`
    /// from the pump keeps the mux's audio side fed while a throttled
    /// `WriteSample(video)` is parked on the encoder thread — breaks
    /// the A/V-interleave self-deadlock. None when the sink has no
    /// audio stream.
    pub fn audio_handle(&self) -> Option<AudioHandle> {
        if self.astream == u32::MAX {
            return None;
        }
        Some(AudioHandle {
            writer: self.writer.clone(),
            astream: self.astream,
            diag: self.diag.clone(),
        })
    }

    pub fn has_audio(&self) -> bool {
        self.astream != u32::MAX
    }

    fn push_sample(
        &mut self,
        sample: &IMFSample,
        ts_100ns: i64,
        dur_100ns: i64,
    ) -> Result<(), String> {
        let ms = timed_write(
            &self.writer,
            self.vstream,
            WS_VIDEO,
            sample,
            ts_100ns,
            dur_100ns,
            self.diag.as_deref(),
        )?;
        self.stats.samples_in += 1;
        self.stats.write_total_ms += ms;
        self.stats.write_max_ms = self.stats.write_max_ms.max(ms);
        Ok(())
    }

    /// Identify the MFT actually on the video stream by CLSID match
    /// against the enumerated encoder table. Call after ≥1 write.
    pub fn encoder_identity(&mut self, table: &[EncEntry]) -> Option<String> {
        if self.stats.encoder_name.is_some() {
            return self.stats.encoder_name.clone();
        }
        unsafe {
            let ex = self.writer.cast::<IMFSinkWriterEx>().ok()?;
            for idx in 0..4u32 {
                let mut tr: Option<IMFTransform> = None;
                let mut cat = GUID::zeroed();
                if ex
                    .GetTransformForStream(self.vstream, idx, Some(&mut cat), &mut tr)
                    .is_err()
                {
                    break;
                }
                if cat != MFT_CATEGORY_VIDEO_ENCODER {
                    continue;
                }
                let t = tr?;
                let clsid = t
                    .GetAttributes()
                    .ok()
                    .and_then(|a| a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok())
                    .or_else(|| t.cast::<IPersist>().ok().and_then(|p| p.GetClassID().ok()));
                // hw truth comes from the activate table (CLSID match):
                // MF_TRANSFORM_FLAGS_Attribute on the transform INSTANCE
                // is often absent even for hardware MFTs — reading it
                // here mislabels Quick Sync as [sw].
                let entry = clsid.and_then(|c| table.iter().find(|e| e.clsid == Some(c)));
                let hwbit = entry.map(|e| e.hw).unwrap_or_else(|| {
                    t.GetAttributes()
                        .ok()
                        .and_then(|a| a.GetUINT32(&MF_TRANSFORM_FLAGS_Attribute).ok())
                        .unwrap_or(0)
                        & MFT_ENUM_FLAG_HARDWARE.0 as u32
                        != 0
                });
                let name = entry.map(|e| e.name.clone()).unwrap_or_else(|| {
                    format!(
                        "<unidentified MFT clsid={}>",
                        clsid
                            .map(|c| format!("{c:?}"))
                            .unwrap_or_else(|| "?".into())
                    )
                });
                self.stats.encoder_hw = Some(hwbit);
                self.stats.encoder_name =
                    Some(format!("{name} {}", if hwbit { "[hw]" } else { "[sw]" }));
                return self.stats.encoder_name.clone();
            }
            None
        }
    }

    /// True only if the verified MFT carries the hardware flag.
    /// Caller uses this to enforce the no-silent-fallback rule.
    pub fn verified_hw(&self) -> Option<bool> {
        self.stats.encoder_hw
    }

    /// MF_SINK_WRITER_STATISTICS for the video stream —
    /// (samples received, samples processed, bytes queued,
    /// outstanding sample requests). The memory-leak hunt's direct
    /// instrument: a persistently growing `queued`/`outstanding`
    /// means the mux/MFT is falling behind the feed rate.
    pub fn queue_stats(&self) -> Option<(u64, u64, u32, u32)> {
        unsafe {
            let mut st = MF_SINK_WRITER_STATISTICS {
                cb: std::mem::size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
                ..Default::default()
            };
            self.writer.GetStatistics(self.vstream, &mut st).ok()?;
            Some((
                st.qwNumSamplesReceived,
                st.qwNumSamplesProcessed,
                st.dwByteCountQueued,
                st.dwNumOutstandingSinkSampleRequests,
            ))
        }
    }

    /// Drain + finalize the mp4. Consumes the sink.
    pub fn finish(mut self) -> Result<EncStats, String> {
        let t0 = Instant::now();
        unsafe {
            self.writer
                .Finalize()
                .map_err(|e| format!("Finalize: {e}"))?;
        }
        self.stats.finalize_ms = t0.elapsed().as_millis() as u64;
        Ok(self.stats)
    }
}

/// Audio-only AAC sink — the backup-mic `.m4a` writer (replaces the
/// raw s16 wav: ~1 MB/min at 128 kbps instead of ~11.5 MB/min PCM).
/// Single stream (index 0), f32-PCM input → AAC MFT → mp4 container.
/// Fragmented (`MFCreateFMPEG4MediaSink` with a NULL video media type)
/// so a killed `.part.m4a` still plays to the last moof — same
/// crash-salvage contract as the video fMP4. Falls back to the
/// regular MPEG4 sink (moov at Finalize) with a loud log line.
pub struct AudioSink {
    writer: IMFSinkWriter,
    /// Samples accepted by the sink writer.
    pub samples_in: u64,
    /// "fmp4" | "mp4" — the negotiated container, reported honestly.
    pub container: &'static str,
    diag: Option<Arc<WriteDiag>>,
}

unsafe impl Send for AudioSink {}

impl AudioSink {
    /// `out` is the `.part.m4a` path (extension is cosmetic — the
    /// container comes from the media sink, not the name).
    /// `rate`/`channels` describe BOTH the f32 PCM input and the AAC
    /// output negotiation; `bitrate` is the AAC target (bps).
    pub fn new(
        out: &Path,
        rate: u32,
        channels: u16,
        bitrate: u32,
        diag: Option<Arc<WriteDiag>>,
    ) -> Result<Self, String> {
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4).map_err(|e| e.to_string())?;
            let attrs = attrs.ok_or("MFCreateAttributes none")?;
            attrs
                .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 0)
                .map_err(|e| e.to_string())?;
            attrs
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .map_err(|e| e.to_string())?;
            {
                let cls: Vec<u16> = "Pro Audio".encode_utf16().chain(Some(0)).collect();
                let _ = attrs.SetString(
                    &MF_READWRITE_MMCSS_CLASS,
                    windows::core::PCWSTR(cls.as_ptr()),
                );
            }
            let a_out = mt_audio_out(rate, channels)?;
            a_out
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
                .map_err(|e| e.to_string())?;
            // Same byte-stream trick as the video fMP4 path — a
            // seekable IStream wrapped as IMFByteStream.
            use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
            const STGM_READWRITE: u32 = 0x2;
            const STGM_CREATE: u32 = 0x1000;
            let wide: Vec<u16> = out
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let stm = SHCreateStreamOnFileEx(
                windows::core::PCWSTR(wide.as_ptr()),
                STGM_CREATE | STGM_READWRITE,
                0,
                true,
                None,
            )
            .map_err(|e| format!("SHCreateStreamOnFileEx: {e}"))?;
            let byte_stream = MFCreateMFByteStreamOnStream(&stm)
                .map_err(|e| format!("MFCreateMFByteStreamOnStream: {e}"))?;
            let (media_sink, container) = match MFCreateFMPEG4MediaSink(&byte_stream, None, &a_out)
            {
                Ok(s) => (s, "fmp4"),
                Err(e) => {
                    sco_log::slog!(
                        "audio-only fmp4 sink unavailable ({e}) — \
                             REGULAR mp4 container fallback (killed .part.m4a unrecoverable)"
                    );
                    (
                        MFCreateMPEG4MediaSink(&byte_stream, None, &a_out)
                            .map_err(|e| format!("MFCreateMPEG4MediaSink: {e}"))?,
                        "mp4",
                    )
                }
            };
            let writer = MFCreateSinkWriterFromMediaSink(&media_sink, &attrs)
                .map_err(|e| format!("MFCreateSinkWriterFromMediaSink: {e}"))?;
            let in_mt = mt_audio_in(rate, channels)?;
            writer
                .SetInputMediaType(0, &in_mt, None)
                .map_err(|e| format!("SetInputMediaType audio: {e}"))?;
            writer
                .BeginWriting()
                .map_err(|e| format!("BeginWriting: {e}"))?;
            let s = Self {
                writer,
                samples_in: 0,
                container,
                diag,
            };
            Ok(s)
        }
    }
    /// Write one interleaved f32 PCM chunk (native rate/channels).
    /// pts/dur in 100ns on the session clock. Returns WriteSample ms.
    pub fn write(&mut self, pcm_f32: &[f32], ts_100ns: i64, dur_100ns: i64) -> Result<u64, String> {
        if pcm_f32.is_empty() {
            return Ok(0);
        }
        let bytes =
            unsafe { std::slice::from_raw_parts(pcm_f32.as_ptr() as *const u8, pcm_f32.len() * 4) };
        let sample = make_sample(bytes, bytes.len())?;
        let ms = timed_write(
            &self.writer,
            0,
            WS_AUDIO,
            &sample,
            ts_100ns,
            dur_100ns,
            self.diag.as_deref(),
        )?;
        self.samples_in += 1;
        Ok(ms)
    }

    /// Drain the AAC MFT + commit the container. Consumes the sink.
    pub fn finish(self) -> Result<u64, String> {
        unsafe {
            self.writer
                .Finalize()
                .map_err(|e| format!("Finalize audio: {e}"))?;
        }
        Ok(self.samples_in)
    }
}

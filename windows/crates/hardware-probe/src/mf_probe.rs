// Encode verification probe — a diagnostic MF SinkWriter, NOT the
// recording engine. Verifies encoders by initializing and encoding
// real frames, then identifies the actual MFT via
// IMFSinkWriterEx::GetTransformForStream (per BENCHMARK_PLAN.md —
// never inferred from the hardware flag alone).
//
// Media-type setup pattern ported from sco-v2 encode.rs (see
// docs/adr/0002-code-reuse-from-v2.md).

use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

pub struct ProbeOpts {
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub frames: u32,
    pub hw: bool,
}

pub struct BenchResult {
    pub label: String,
    pub hw_requested: bool,
    pub ok: bool,
    pub error: Option<String>,
    /// Friendly name of the MFT actually used (verified, not assumed).
    pub encoder_name: Option<String>,
    pub init_ms: u64,
    pub write_total_ms: u64,
    pub write_avg_ms: f64,
    pub write_max_ms: u64,
    pub finalize_ms: u64,
    pub total_ms: u64,
    pub frames_in: u32,
    pub frames_out: u32,
    pub duration_s: f64,
    pub file_bytes: u64,
    /// Completed encode throughput: frames written / write-phase seconds.
    pub completed_fps: f64,
    pub cpu_pct: f64,
    pub peak_ws_mb: u64,
}

fn ft_to_u64(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// Process CPU time (kernel+user) in 100ns units.
fn proc_time_100ns() -> u64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_ok() {
            ft_to_u64(&k) + ft_to_u64(&u)
        } else {
            0
        }
    }
}

fn peak_working_set_mb() -> u64 {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb).is_ok() {
            (c.PeakWorkingSetSize / 1_048_576) as u64
        } else {
            0
        }
    }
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

struct EncProbe {
    writer: IMFSinkWriter,
    vstream: u32,
    w: u32,
    h: u32,
    first_ts: i64,
}

impl EncProbe {
    fn new(out: &Path, o: &ProbeOpts, bitrate: u32) -> Result<(Self, u64), String> {
        let t0 = Instant::now();
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| format!("MFStartup: {e}"))?;
            let wide: Vec<u16> = out
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 3).map_err(|e| e.to_string())?;
            let attrs = attrs.ok_or("MFCreateAttributes none")?;
            attrs
                .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)
                .map_err(|e| e.to_string())?;
            // 1 = allow HW MFTs (QSV/NVENC/AMF); 0 = software only.
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, o.hw as u32)
                .map_err(|e| e.to_string())?;
            attrs
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .map_err(|e| e.to_string())?;
            let writer =
                MFCreateSinkWriterFromURL(windows::core::PCWSTR(wide.as_ptr()), None, &attrs)
                    .map_err(|e| format!("MFCreateSinkWriterFromURL: {e}"))?;

            let out_mt = mt_video(MFVideoFormat_H264, o.w, o.h, o.fps)?;
            out_mt
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
                .map_err(|e| e.to_string())?;
            let vstream = writer
                .AddStream(&out_mt)
                .map_err(|e| format!("AddStream: {e}"))?;
            let in_mt = mt_video(MFVideoFormat_RGB32, o.w, o.h, o.fps)?;
            in_mt
                .SetUINT32(&MF_MT_DEFAULT_STRIDE, o.w * 4)
                .map_err(|e| e.to_string())?;
            writer
                .SetInputMediaType(vstream, &in_mt, None)
                .map_err(|e| format!("SetInputMediaType: {e}"))?;
            writer
                .BeginWriting()
                .map_err(|e| format!("BeginWriting: {e}"))?;
            let init_ms = t0.elapsed().as_millis() as u64;
            Ok((
                Self {
                    writer,
                    vstream,
                    w: o.w,
                    h: o.h,
                    first_ts: -1,
                },
                init_ms,
            ))
        }
    }

    /// Identify the MFT actually servicing the video stream by matching
    /// its CLSID (MF_TRANSFORM_CLSID_Attribute, else IPersist::GetClassID)
    /// against the enumerated encoder table. Verified, never assumed.
    fn encoder_name(&self, table: &[crate::detect::EncEntry]) -> Option<String> {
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
                // CLSID from transform attributes first.
                let clsid = t
                    .GetAttributes()
                    .ok()
                    .and_then(|a| a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok())
                    .or_else(|| {
                        t.cast::<windows::Win32::System::Com::IPersist>()
                            .ok()
                            .and_then(|p| p.GetClassID().ok())
                    });
                if let Some(c) = clsid {
                    if let Some(e) = table.iter().find(|e| e.clsid == Some(c)) {
                        return Some(format!(
                            "{}{}",
                            e.name,
                            if e.hw { " [hw]" } else { " [sw]" }
                        ));
                    }
                }
                // Unidentified — report HW flag so verification still works.
                let hwbit = t
                    .GetAttributes()
                    .ok()
                    .and_then(|a| a.GetUINT32(&MF_TRANSFORM_FLAGS_Attribute).ok())
                    .unwrap_or(0)
                    & MFT_ENUM_FLAG_HARDWARE.0 as u32
                    != 0;
                return Some(format!(
                    "<unidentified MFT{} clsid={}>",
                    if hwbit { " hw" } else { " sw" },
                    clsid
                        .map(|c| format!("{c:?}"))
                        .unwrap_or_else(|| "?".into())
                ));
            }
            None
        }
    }

    /// Returns per-call wall ms.
    fn write(&mut self, data: &[u8], ts: i64, dur: i64) -> Result<u64, String> {
        let t0 = Instant::now();
        unsafe {
            if self.first_ts < 0 {
                self.first_ts = ts;
            }
            let need = (self.w * self.h * 4) as usize;
            if data.len() < need {
                return Err(format!("frame {} < {need}", data.len()));
            }
            let buf = MFCreateMemoryBuffer(need as u32).map_err(|e| e.to_string())?;
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None).map_err(|e| e.to_string())?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, need);
            buf.Unlock().ok();
            buf.SetCurrentLength(need as u32)
                .map_err(|e| e.to_string())?;
            let sample = MFCreateSample().map_err(|e| e.to_string())?;
            sample.AddBuffer(&buf).map_err(|e| e.to_string())?;
            sample
                .SetSampleTime(ts - self.first_ts)
                .map_err(|e| e.to_string())?;
            sample
                .SetSampleDuration(dur.max(1))
                .map_err(|e| e.to_string())?;
            self.writer
                .WriteSample(self.vstream, &sample)
                .map_err(|e| e.to_string())?;
            Ok(t0.elapsed().as_millis() as u64)
        }
    }

    fn finish(self) -> Result<u64, String> {
        let t0 = Instant::now();
        unsafe {
            self.writer
                .Finalize()
                .map_err(|e| format!("Finalize: {e}"))?;
            Ok(t0.elapsed().as_millis() as u64)
        }
    }
}

/// Completed-throughput encode benchmark: real init + WriteSample calls +
/// Finalize, with per-phase timing, process CPU%, peak working set, and
/// the verified encoder name. Output file is size-checked then deleted.
pub fn encode_bench(
    w: u32,
    h: u32,
    fps: u32,
    frames: u32,
    hw: bool,
    table: &[crate::detect::EncEntry],
) -> BenchResult {
    let label = format!("{w}x{h}@{fps} {}", if hw { "hw" } else { "sw" });
    let mut b = BenchResult {
        label,
        hw_requested: hw,
        ok: false,
        error: None,
        encoder_name: None,
        init_ms: 0,
        write_total_ms: 0,
        write_avg_ms: 0.0,
        write_max_ms: 0,
        finalize_ms: 0,
        total_ms: 0,
        frames_in: frames,
        frames_out: 0,
        duration_s: 0.0,
        file_bytes: 0,
        completed_fps: 0.0,
        cpu_pct: 0.0,
        peak_ws_mb: 0,
    };
    let out: PathBuf = std::env::temp_dir().join(format!(
        "v3bench_{}x{}_{}{}.mp4",
        w,
        h,
        fps,
        if hw { "hw" } else { "sw" }
    ));
    let o = ProbeOpts {
        w,
        h,
        fps,
        frames,
        hw,
    };
    let bitrate = (w as u64 * h as u64 * fps as u64 / 10).clamp(1_000_000, 40_000_000) as u32;
    let cpu0 = proc_time_100ns();
    let t_total = Instant::now();
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as u64)
        .unwrap_or(1)
        .max(1);

    let r = (|| -> Result<(), String> {
        let (mut p, init_ms) = EncProbe::new(&out, &o, bitrate)?;
        b.init_ms = init_ms;
        b.encoder_name = p.encoder_name(table); // may be None until first sample
                                                // Synthetic BGRA32 top-down frame, one reused buffer (frame-pool
                                                // principle); ~64px row mutated per frame = low variability.
        let mut frame = vec![0u8; (w * h * 4) as usize];
        let dur = 10_000_000i64 / fps as i64;
        for i in 0..frames {
            let row = (i * 7) % h;
            for x in 0..w.min(64) as usize {
                let off = (row * w) as usize * 4 + x * 4;
                frame[off] = (i * 37) as u8;
                frame[off + 1] = (i * 17) as u8;
            }
            let ms = p.write(&frame, i as i64 * dur, dur)?;
            b.write_total_ms += ms;
            b.write_max_ms = b.write_max_ms.max(ms);
            b.frames_out += 1;
        }
        if b.encoder_name.is_none() {
            // MFT may only materialize once samples have flowed.
            b.encoder_name = p.encoder_name(table);
        }
        b.finalize_ms = p.finish()?;
        Ok(())
    })();
    b.total_ms = t_total.elapsed().as_millis() as u64;
    b.peak_ws_mb = peak_working_set_mb();
    let wall_100ns = (b.total_ms as u64).max(1) * 10_000;
    b.cpu_pct = (proc_time_100ns() - cpu0) as f64 / wall_100ns as f64 / cores as f64 * 100.0;

    match r {
        Ok(()) => {
            b.ok = true;
            b.write_avg_ms = b.write_total_ms as f64 / b.frames_out.max(1) as f64;
            b.duration_s = b.frames_out as f64 / fps as f64;
            b.file_bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            if b.file_bytes < 1024 {
                b.ok = false;
                b.error = Some(format!("output too small: {} B", b.file_bytes));
            }
            b.completed_fps = b.frames_out as f64 / (b.write_total_ms as f64 / 1000.0).max(0.001);
        }
        Err(e) => b.error = Some(e),
    }
    let _ = std::fs::remove_file(&out);
    b
}

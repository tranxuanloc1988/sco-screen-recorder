//! hardware-probe — V3 Phase-0 capability detection + verified benchmarks.
//!
//! Library API for in-process use by the recorder (`probe()`), plus a
//! standalone CLI (`hw-probe`). No Tauri, no UI framework, no FFmpeg.
//!
//! Methodology (docs/BENCHMARK_PLAN.md): encoders are verified by
//! initializing an MF SinkWriter and encoding real frames; the actual
//! MFT is identified via IMFSinkWriterEx::GetTransformForStream, never
//! inferred from the hardware flag alone.

mod detect;
mod mf_probe;

pub use mf_probe::{BenchResult, ProbeOpts};

use std::time::Instant;

pub struct Report {
    pub cpu_brand: String,
    pub cores_physical: usize,
    pub cores_logical: usize,
    pub simd: Vec<String>,
    pub ram_total_mb: u64,
    pub ram_avail_mb: u64,
    pub gpus: Vec<detect::GpuInfo>,
    pub d3d11_level: String,
    pub wgc: Result<bool, String>,
    pub encoders_all: Vec<String>,
    pub encoders_hw: Vec<String>,
    pub gdi_ms_per_frame: Result<f64, String>,
    /// Quick probe elapsed (the part allowed to run at app startup).
    pub quick_probe_ms: u64,
    pub fingerprint: String,
    pub benches: Vec<BenchResult>,
}

/// `deep` = run encode benchmarks (first run / on-demand / fingerprint
/// change). Quick probe only does capability detection — safe to run at
/// every app startup (measured: see `quick_probe_ms`).
pub fn probe(deep: bool) -> Report {
    let t0 = Instant::now();
    let (cpu_brand, phys, logi) = detect::cpu();
    let gpus = detect::gpus();
    let enc = detect::encoder_table();
    let all: Vec<String> = enc.iter().map(|e| e.name.clone()).collect();
    let hw: Vec<String> = enc
        .iter()
        .filter(|e| e.hw)
        .map(|e| e.name.clone())
        .collect();
    let fingerprint = format!(
        "{}|{}|{}|{}",
        cpu_brand,
        gpus.iter()
            .map(|g| format!("{}:{:x}", g.name, g.vendor_id))
            .collect::<Vec<_>>()
            .join("+"),
        hw.len(),
        all.len()
    );
    let mut r = Report {
        cpu_brand,
        cores_physical: phys,
        cores_logical: logi,
        simd: detect::simd_caps(),
        ram_total_mb: detect::ram().0,
        ram_avail_mb: detect::ram().1,
        gpus,
        d3d11_level: detect::d3d11_level(),
        wgc: detect::wgc_supported(),
        encoders_all: all,
        encoders_hw: hw,
        gdi_ms_per_frame: detect::gdi_capture_bench(5),
        quick_probe_ms: t0.elapsed().as_millis() as u64,
        fingerprint,
        benches: Vec::new(),
    };
    if deep {
        // Phase-0 matrix: low-spec + mainstream, hw + sw each.
        for (w, h, fps) in [
            (960u32, 540u32, 15u32),
            (1280, 720, 20),
            (1280, 720, 30),
            (1920, 1080, 30),
        ] {
            let frames = fps * 2;
            r.benches
                .push(mf_probe::encode_bench(w, h, fps, frames, true, &enc));
            r.benches
                .push(mf_probe::encode_bench(w, h, fps, frames, false, &enc));
        }
    }
    r
}

pub fn report_text(r: &Report) -> String {
    let mut s = String::new();
    s.push_str("=== SCO hardware-probe ===\n");
    s.push_str(&format!("fingerprint: {}\n", r.fingerprint));
    s.push_str(&format!(
        "cpu      : {} ({} physical / {} logical)\n",
        r.cpu_brand, r.cores_physical, r.cores_logical
    ));
    s.push_str(&format!("simd     : {}\n", r.simd.join(" ")));
    s.push_str(&format!(
        "ram      : {} MB total / {} MB avail\n",
        r.ram_total_mb, r.ram_avail_mb
    ));
    for (i, g) in r.gpus.iter().enumerate() {
        s.push_str(&format!(
            "gpu[{}]   : {} | vram {} MB | vendor {:#06x}{}\n",
            i,
            g.name,
            g.vram_mb,
            g.vendor_id,
            if g.software { " | WARP/software" } else { "" }
        ));
    }
    s.push_str(&format!("d3d11    : {}\n", r.d3d11_level));
    match &r.wgc {
        Ok(b) => s.push_str(&format!("wgc      : supported={b}\n")),
        Err(e) => s.push_str(&format!("wgc      : ERROR {e}\n")),
    }
    s.push_str("encoders (all):\n");
    for n in &r.encoders_all {
        s.push_str(&format!("  - {n}\n"));
    }
    s.push_str("encoders (hardware):\n");
    for n in &r.encoders_hw {
        s.push_str(&format!("  - {n}\n"));
    }
    match r.gdi_ms_per_frame {
        Ok(ms) => s.push_str(&format!("gdi grab : {ms:.2} ms/frame (primary screen)\n")),
        Err(ref e) => s.push_str(&format!("gdi grab : ERROR {e}\n")),
    }
    s.push_str(&format!("quick probe: {} ms\n", r.quick_probe_ms));
    if !r.benches.is_empty() {
        s.push_str("encode bench (completed-throughput methodology):\n");
        for b in &r.benches {
            s.push_str(&format!(
                "  {:<16} {}\n",
                b.label,
                if b.ok { "OK" } else { "FAIL" }
            ));
            s.push_str(&format!(
                "    encoder    : {}\n",
                b.encoder_name.as_deref().unwrap_or("?")
            ));
            if b.ok {
                s.push_str(&format!(
                    "    init {} ms | writesample total {} ms (avg {:.2} max {} ms) | finalize {} ms | total {} ms\n",
                    b.init_ms, b.write_total_ms, b.write_avg_ms, b.write_max_ms, b.finalize_ms, b.total_ms
                ));
                s.push_str(&format!(
                    "    frames {}/{} | nominal {:.2}s | file {} KB | {:.1} completed-fps | cpu {:.0}% | peak {} MB\n",
                    b.frames_out, b.frames_in, b.duration_s, b.file_bytes / 1024,
                    b.completed_fps, b.cpu_pct, b.peak_ws_mb
                ));
            } else {
                s.push_str(&format!(
                    "    error      : {}\n",
                    b.error.as_deref().unwrap_or("?")
                ));
            }
        }
        s.push_str("frame source: synthetic BGRA32 top-down, one reused buffer,\n");
        s.push_str("  ~64px row mutated per frame (low content variability).\n");
        s.push_str("  color conversion: none | gpu readback: n/a (synthetic)\n");
        s.push_str("  gpu video-encode usage: not measured (PDH pending)\n");
    }
    s
}

// ---- D6.5: basic capability cache -----------------------------------
// The quick probe costs ~0.8s (MFT table + GDI bench). Cache the
// essentials keyed by hardware fingerprint; GUI/CLI consumers load the
// cache when it's fresh and matching, else re-probe. Plain key=value —
// no serde dependency.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct CachedCaps {
    pub fingerprint: String,
    /// Unix seconds when the cache was written.
    pub unix_time: u64,
    pub wgc_ok: bool,
    pub hw_encoders: u32,
    /// D3D11 device could be created (level string non-empty / != "none").
    pub d3d11_ok: bool,
    pub gdi_ms: f64,
    pub ram_total_mb: u64,
}

pub fn caps_from_report(r: &Report) -> CachedCaps {
    CachedCaps {
        fingerprint: r.fingerprint.clone(),
        unix_time: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        wgc_ok: matches!(r.wgc, Ok(true)),
        hw_encoders: r.encoders_hw.len() as u32,
        d3d11_ok: !r.d3d11_level.is_empty() && r.d3d11_level != "none",
        gdi_ms: r.gdi_ms_per_frame.clone().unwrap_or(f64::MAX),
        ram_total_mb: r.ram_total_mb,
    }
}

/// Load a cache file; `None` if missing/malformed. Callers decide
/// whether it's still usable (freshness, fingerprint match).
pub fn load_cache(path: &Path) -> Option<CachedCaps> {
    let txt = std::fs::read_to_string(path).ok()?;
    let mut c = CachedCaps {
        fingerprint: String::new(),
        unix_time: 0,
        wgc_ok: false,
        hw_encoders: 0,
        d3d11_ok: false,
        gdi_ms: f64::MAX,
        ram_total_mb: 0,
    };
    let mut have_fp = false;
    for line in txt.lines() {
        let (k, v) = line.split_once('=')?;
        match k.trim() {
            "fingerprint" => {
                c.fingerprint = v.to_string();
                have_fp = true;
            }
            "unix_time" => c.unix_time = v.trim().parse().ok()?,
            "wgc_ok" => c.wgc_ok = v.trim() == "1",
            "hw_encoders" => c.hw_encoders = v.trim().parse().ok()?,
            "d3d11_ok" => c.d3d11_ok = v.trim() == "1",
            "gdi_ms" => c.gdi_ms = v.trim().parse().ok()?,
            "ram_total_mb" => c.ram_total_mb = v.trim().parse().ok()?,
            _ => {}
        }
    }
    have_fp.then_some(c)
}

pub fn save_cache(path: &Path, c: &CachedCaps) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(
        path,
        format!(
            "fingerprint={}\nunix_time={}\nwgc_ok={}\nhw_encoders={}\n\
             d3d11_ok={}\ngdi_ms={}\nram_total_mb={}\n",
            c.fingerprint,
            c.unix_time,
            c.wgc_ok as u8,
            c.hw_encoders,
            c.d3d11_ok as u8,
            c.gdi_ms,
            c.ram_total_mb
        ),
    )
}

/// Capability cache location shared by CLI and GUI.
pub fn caps_cache_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| {
            PathBuf::from(d)
                .join("sco-screen-recorder-v3")
                .join("caps.txt")
        })
        .unwrap_or_else(|| PathBuf::from("caps.txt"))
}

/// Verified-combo ladder — only profiles proven on the D5 matrix.
pub fn pick_profile(caps: &CachedCaps) -> &'static str {
    if caps.wgc_ok && caps.hw_encoders > 0 && caps.d3d11_ok {
        "wgc-gpu-hw-720p30"
    } else if caps.wgc_ok {
        "wgc-cpu-sw-720p20"
    } else {
        "540p15"
    }
}

/// Resolve the automatic profile from a fresh cache (<7 days), else run
/// the quick probe and refresh the cache. Returns (profile, caps, cached).
pub fn resolve_auto_profile(path: &Path, reprobe: bool) -> (String, CachedCaps, bool) {
    const MAX_AGE_SECS: u64 = 7 * 24 * 3600;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let cached = load_cache(path).filter(|c| now.saturating_sub(c.unix_time) < MAX_AGE_SECS);
    let (caps, used_cache) = match (reprobe, cached) {
        (false, Some(c)) => (c, true),
        _ => {
            let r = probe(false);
            let c = caps_from_report(&r);
            let _ = save_cache(path, &c);
            (c, false)
        }
    };
    (pick_profile(&caps).to_string(), caps, used_cache)
}

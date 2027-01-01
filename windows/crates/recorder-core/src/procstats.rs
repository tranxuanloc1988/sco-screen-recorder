//! Process resource telemetry — one sampler thread at 2 Hz for the
//! life of the session. Aggregates on the fly (bounded memory); the
//! pipeline calls `stop_and_fill` once at the end.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::*;

use crate::SessionReport;

#[derive(Default)]
struct Agg {
    samples: u64,
    cpu_sum: f64,
    cpu_peak: f64,
    ws_sum: u64,
    ws_peak: u64,
    private_peak: u64,
    gdi_start: u32,
    gdi_end: u32,
    gdi_peak: u32,
    handles_peak: u32,
    threads_peak: u32,
}

fn ft_u64(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn proc_time_100ns() -> u64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_ok() {
            ft_u64(&k) + ft_u64(&u)
        } else {
            0
        }
    }
}

fn mem() -> (u64, u64, u64) {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut _, c.cb).is_ok() {
            (
                (c.WorkingSetSize / 1_048_576) as u64,
                (c.PeakWorkingSetSize / 1_048_576) as u64,
                (c.PrivateUsage / 1_048_576) as u64,
            )
        } else {
            (0, 0, 0)
        }
    }
}

fn gdi_handles() -> u32 {
    unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) }
}

fn proc_handles() -> u32 {
    unsafe {
        let mut n = 0u32;
        let _ = GetProcessHandleCount(GetCurrentProcess(), &mut n);
        n
    }
}

fn thread_count() -> u32 {
    unsafe {
        let pid = GetCurrentProcessId();
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return 0;
        };
        let mut te = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut n = 0u32;
        if Thread32First(snap, &mut te).is_ok() {
            loop {
                if te.th32OwnerProcessID == pid {
                    n += 1;
                }
                if Thread32Next(snap, &mut te).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        n
    }
}

pub struct Sampler {
    agg: Arc<Mutex<Agg>>,
    stop: Arc<AtomicU64>,
    handle: JoinHandle<()>,
}

impl Sampler {
    /// `csv` = optional per-sample time-series output
    /// (t_ms,cpu,ws,private,gdi,handles,threads) — evidence for
    /// memory-growth evaluation on long runs.
    #[allow(dead_code)]
    pub fn spawn(csv: Option<std::path::PathBuf>) -> Self {
        Self::spawn_impl(csv, None)
    }

    /// `spawn` + a probe closure whose result is appended to the
    /// every-30s `[stats]` line written to the persistent log — the
    /// pipeline's queue depth/drops ride the same sample so memory
    /// growth is correlatable with backpressure state.
    pub fn spawn_logged(
        csv: Option<std::path::PathBuf>,
        probe: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Self {
        Self::spawn_impl(csv, Some(probe))
    }

    fn spawn_impl(
        csv: Option<std::path::PathBuf>,
        probe: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    ) -> Self {
        let agg = Arc::new(Mutex::new(Agg {
            gdi_start: gdi_handles(),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicU64::new(0));
        let (agg_w, stop_w) = (Arc::clone(&agg), Arc::clone(&stop));
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(1.0);
        let handle = std::thread::spawn(move || {
            let mut csvw = csv.and_then(|p| {
                std::fs::File::create(p).ok().map(|mut f| {
                    use std::io::Write;
                    let _ = writeln!(f, "t_ms,cpu_pct,ws_mb,private_mb,gdi,proc_handles,threads");
                    f
                })
            });
            let t_start = Instant::now();
            let mut last_cpu = proc_time_100ns();
            let mut last_t = Instant::now();
            let mut sample_n = 0u64;
            while stop_w.load(Ordering::Relaxed) == 0 {
                // Sliced sleep (~500ms total): `stop_and_fill` joins
                // this thread on the session stop path — sleeping the
                // full interval in one shot would serialize up to 500ms
                // of dead wait into stop→completed.
                for _ in 0..50 {
                    if stop_w.load(Ordering::Relaxed) != 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                if stop_w.load(Ordering::Relaxed) != 0 {
                    break;
                }
                let now_cpu = proc_time_100ns();
                let now_t = Instant::now();
                let dt = now_t.duration_since(last_t).as_secs_f64();
                let pct =
                    (now_cpu - last_cpu) as f64 / 10_000_000.0 / dt.max(0.001) / cores * 100.0;
                last_cpu = now_cpu;
                last_t = now_t;
                let (ws, ws_peak, private) = mem();
                let g = gdi_handles();
                let ph = proc_handles();
                let tc = thread_count();
                {
                    let mut a = agg_w.lock().unwrap();
                    a.samples += 1;
                    a.cpu_sum += pct;
                    a.cpu_peak = a.cpu_peak.max(pct);
                    a.ws_sum += ws;
                    a.ws_peak = a.ws_peak.max(ws_peak);
                    a.private_peak = a.private_peak.max(private);
                    a.gdi_end = g;
                    a.gdi_peak = a.gdi_peak.max(g);
                    a.handles_peak = a.handles_peak.max(ph);
                    a.threads_peak = a.threads_peak.max(tc);
                }
                if let Some(f) = csvw.as_mut() {
                    use std::io::Write;
                    let _ = writeln!(
                        f,
                        "{},{:.2},{},{},{},{},{}",
                        t_start.elapsed().as_millis(),
                        pct,
                        ws,
                        private,
                        g,
                        ph,
                        tc
                    );
                }
                sample_n += 1;
                // ~30 s cadence at the 2 Hz sampler rate: ws + private
                // + handle counts + the pipeline probe, in the file
                // that survives a kill — growth evidence for the
                // RADAR_PRE_LEAK sessions.
                if sample_n.is_multiple_of(60) {
                    if let Some(p) = &probe {
                        sco_log::slog!(
                            "[stats] t={}s ws_mb={} priv_mb={} gdi={} handles={} threads={} {}",
                            t_start.elapsed().as_secs(),
                            ws,
                            private,
                            g,
                            ph,
                            tc,
                            p()
                        );
                    }
                }
            }
        });
        Self { agg, stop, handle }
    }

    /// Stop, join, copy aggregates into the report.
    pub fn stop_and_fill(self, rep: &mut SessionReport) {
        self.stop.store(1, Ordering::Relaxed);
        let _ = self.handle.join();
        let a = self.agg.lock().unwrap();
        let n = a.samples.max(1) as f64;
        rep.cpu_pct_avg = a.cpu_sum / n;
        rep.cpu_pct_peak = a.cpu_peak;
        rep.ws_avg_mb = (a.ws_sum as f64 / n) as u64;
        rep.ws_peak_mb = a.ws_peak;
        rep.private_peak_mb = a.private_peak;
        rep.gdi_handles_start = a.gdi_start;
        rep.gdi_handles_end = a.gdi_end;
        rep.gdi_handles_peak = a.gdi_peak;
        rep.proc_handles_peak = a.handles_peak;
        rep.threads_peak = a.threads_peak;
    }
}

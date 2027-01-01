//! Persistent rolling file logger — the production GUI is a
//! `windows`-subsystem binary, so `eprintln!` output is lost and the
//! owner was blind during long-session failures (RADAR_PRE_LEAK,
//! orphaned `.part` files). `slog!` mirrors `eprintln!` AND appends a
//! timestamped line to a log file under
//! `%LOCALAPPDATA%\sco-screen-recorder-v3\logs\`.
//!
//! Rotation: files are named `sco-v3-<yyyymmdd>.log` (one per day);
//! when a file grows past ~20 MB the logger rolls to
//! `sco-v3-<yyyymmdd>-<n>.log`. At `init()` the directory is pruned
//! to the 10 newest log files. Every line is flushed immediately —
//! the whole point is surviving a process kill/crash.
//!
//! `install_panic_hook()` logs panic message + file:line before the
//! default hook runs — call once from each binary's `main`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

/// Per-file cap before rolling to a `-N` suffix for the same day.
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Retention: newest N log files are kept at init.
const KEEP_FILES: usize = 10;

struct Inner {
    file: File,
    /// Current file length — avoids a stat syscall per line.
    len: u64,
    path: PathBuf,
    /// Suffix counter for same-day rolls (`-1`, `-2`, ...).
    roll_idx: u32,
}

static LOG: Mutex<Option<Inner>> = Mutex::new(None);
/// Log directory resolved at init — `log_dir()` reads it.
static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Lock-free copy of the log dir for the SEH crash handler — the
/// faulting thread may hold `LOG`/`DIR`, so the handler must not
/// touch either mutex.
static DIR_CRASH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Local civil time for timestamps/filenames (local time on purpose —
/// this is an operator-facing diagnostic file, not a wire format).
struct Stamp {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    min: u32,
    sec: u32,
    millis: u32,
}

fn now_local() -> Stamp {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    unsafe {
        let st = GetLocalTime();
        Stamp {
            year: st.wYear as i32,
            month: st.wMonth as u32,
            day: st.wDay as u32,
            hour: st.wHour as u32,
            min: st.wMinute as u32,
            sec: st.wSecond as u32,
            millis: st.wMilliseconds as u32,
        }
    }
}

fn stamp_line(s: &Stamp) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        s.year, s.month, s.day, s.hour, s.min, s.sec, s.millis
    )
}

fn stamp_day(s: &Stamp) -> String {
    format!("{:04}{:02}{:02}", s.year, s.month, s.day)
}

/// Default log directory: `%LOCALAPPDATA%\sco-screen-recorder-v3\logs`
/// (same root as the caps cache), falling back to the temp dir.
pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("sco-screen-recorder-v3").join("logs")
}

/// Directory the logger was initialized against (None = not started).
pub fn log_dir() -> Option<PathBuf> {
    DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn prune(dir: &Path) {
    let mut logs: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name();
                    let s = name.to_str()?;
                    if s.starts_with("sco-v3-") && s.ends_with(".log") {
                        let t = e
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        Some((t, e.path()))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    logs.sort_by_key(|a| std::cmp::Reverse(a.0)); // newest first
    for (_, p) in logs.into_iter().skip(KEEP_FILES) {
        let _ = std::fs::remove_file(p);
    }
}

fn open_log(dir: &Path, roll_idx: u32) -> std::io::Result<(File, PathBuf, u64)> {
    let day = stamp_day(&now_local());
    let name = if roll_idx == 0 {
        format!("sco-v3-{day}.log")
    } else {
        format!("sco-v3-{day}-{roll_idx}.log")
    };
    let path = dir.join(name);
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((file, path, len))
}

/// Initialize the rolling logger at the default directory. Idempotent.
/// Returns the active log file path when started (for diagnostics).
pub fn init() -> Option<PathBuf> {
    init_at(&default_dir())
}

/// Initialize against an explicit directory — tests and the CLI can
/// pin logs next to artifacts. Idempotent: a second call is a no-op
/// returning the existing file's path.
pub fn init_at(dir: &Path) -> Option<PathBuf> {
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(inner) = guard.as_ref() {
        return Some(inner.path.clone());
    }
    if std::fs::create_dir_all(dir).is_err() {
        return None;
    }
    prune(dir);
    match open_log(dir, 0) {
        Ok((file, path, len)) => {
            // A same-day file already at the cap rolls immediately.
            if len >= MAX_FILE_BYTES {
                let mut n = 1u32;
                let opened = loop {
                    match open_log(dir, n) {
                        Ok(v) => break v,
                        Err(_) => {
                            n += 1;
                            if n > 64 {
                                return None;
                            }
                        }
                    }
                };
                *guard = Some(Inner {
                    file: opened.0,
                    len: opened.2,
                    path: opened.1,
                    roll_idx: n,
                });
            } else {
                *guard = Some(Inner {
                    file,
                    len,
                    path,
                    roll_idx: 0,
                });
            }
            *DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
            let _ = DIR_CRASH.set(dir.to_path_buf());
            guard.as_ref().map(|i| i.path.clone())
        }
        Err(_) => None,
    }
}

/// Write one line to the log file (and stderr). Thread-safe; a
/// poisoned mutex recovers (logging must never panic on behalf of the
/// caller). When the file passes the size cap the next write rolls to
/// a new same-day file first.
pub fn line(msg: &str) {
    let stamp = stamp_line(&now_local());
    let tid = std::thread::current().id();
    let text = format!("{} [t{:?}] {}\n", stamp, tid, msg);
    eprintln!("{}", text.trim_end());
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(inner) = guard.as_mut() {
        if inner.len + text.len() as u64 > MAX_FILE_BYTES {
            // Roll to the next same-day file; failure keeps appending.
            inner.roll_idx += 1;
            if let Some(dir) = inner.path.parent().map(|p| p.to_path_buf()) {
                if let Ok((file, path, len)) = open_log(&dir, inner.roll_idx) {
                    inner.file = file;
                    inner.path = path;
                    inner.len = len;
                }
            }
        }
        // Flush per line — the file is the post-mortem record of a
        // possibly-killed process; buffering would lose the tail.
        let _ = inner.file.write_all(text.as_bytes());
        let _ = inner.file.flush();
        inner.len += text.len() as u64;
    }
}

/// Log a panic (`panic!("{}", ...)` style) — payload + file:line —
/// then run the previous hook (stderr report). Install once in each
/// binary's `main` BEFORE any threads spawn.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "?".into());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string payload>".into()
        };
        line(&format!("PANIC at {loc}: {payload}"));
        prev(info);
    }));
}

/// SEH crash capture — `install_panic_hook` never sees access
/// violations/stack overflows because they kill the process through
/// SEH, not Rust panics (the recurring 0xc0000005 silent deaths: a
/// call/jump through a null or dangling fn pointer, "unknown" fault
/// module, zero log output). A first-chance vectored handler writes a
/// minidump + a RIP/fault-address line BEFORE the process dies; it
/// always chains on, so WER still produces its own report.
///
/// Order matters: the dump is written BEFORE the log line — if the
/// faulting thread holds the `LOG` mutex, `line()` would block and
/// the dump would be lost.
#[cfg(windows)]
pub fn install_crash_dumper() {
    use windows::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    unsafe {
        // first=1: run ahead of the unhandled-exception filter while
        // the faulting stack is still intact.
        AddVectoredExceptionHandler(1, Some(crash_handler));
    }
}

#[cfg(windows)]
unsafe extern "system" fn crash_handler(
    info: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Diagnostics::Debug::{
        MiniDumpWriteDump, MINIDUMP_EXCEPTION_INFORMATION,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
    };
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    /// Codes worth dumping: AV (incl. DEP execute faults), stack
    /// overflow, fail-fast/GS, heap corruption. Others (debug break,
    /// C++ exception) pass through untouched.
    const FATAL: [u32; 5] = [
        0xC0000005, // AV incl. DEP execute-fault
        0xC00000FD, // stack overflow
        0xC0000409, // fail-fast / GS
        0xC0000374, // heap corruption
        0xC000001D, // illegal instruction (ud2 / corrupt code)
    ];
    let (code, addr, tid) = unsafe {
        let ep = &*info;
        let rec = &*ep.ExceptionRecord;
        (
            rec.ExceptionCode.0 as u32,
            rec.ExceptionAddress as usize,
            GetCurrentThreadId(),
        )
    };
    if !FATAL.contains(&code) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // ---- 1. Minidump first (no locks, no LOG mutex) ----
    let mut dump_path = String::from("<no log dir>");
    if let Some(dir) = DIR_CRASH.get() {
        let s = now_local();
        let name = format!(
            "crash-{}-{:04}{:02}{:02}-{:02}{:02}{:02}.dmp",
            std::process::id(),
            s.year,
            s.month,
            s.day,
            s.hour,
            s.min,
            s.sec
        );
        let path = dir.join(name);
        dump_path = path.display().to_string();
        if let Ok(file) = File::create(&path) {
            let mei = MINIDUMP_EXCEPTION_INFORMATION {
                ThreadId: tid,
                ExceptionPointers: info,
                ClientPointers: windows::core::BOOL(0),
            };
            unsafe {
                let _ = MiniDumpWriteDump(
                    GetCurrentProcess(),
                    GetCurrentProcessId(),
                    windows::Win32::Foundation::HANDLE(file.as_raw_handle() as _),
                    windows::Win32::System::Diagnostics::Debug::MiniDumpNormal,
                    Some(&mei),
                    None,
                    None,
                );
            }
        }
    }
    // ---- 2. Log line last (may block if the lock is held — the dump
    // is already safe on disk) ----
    line(&format!(
        "SEH FATAL: code={code:#010x} rip={addr:#x} tid={tid} dump={dump_path}"
    ));
    EXCEPTION_CONTINUE_SEARCH
}

/// Wall-clock timestamp (local) for callers that need to correlate
/// events with log lines — exposes the same stamp format.
pub fn ts_now() -> String {
    stamp_line(&now_local())
}

/// Session-boundary helper: a visually separated block so a killed
/// session's lifecycle is easy to find when scanning the file.
pub fn section(title: &str) {
    line(&format!("==== {title} ===="));
}

/// Emit a timestamped line to stderr AND the rolling log file.
/// Drop-in replacement for `eprintln!` diagnostics:
/// `sco_log::slog!("stop: {}ms", ms)`.
#[macro_export]
macro_rules! slog {
    ($($t:tt)*) => {{
        $crate::line(&format!($($t)*));
    }};
}

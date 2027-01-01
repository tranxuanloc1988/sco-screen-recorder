// Manual crash-path verification: installs the SEH dumper, then calls
// through a NULL fn pointer — the exact DEP/null-jump signature of the
// 0xc0000005 production crashes (execute fault, "unknown" module).
// Expected: crash-<pid>-<ts>.dmp written in the log dir + a SEH FATAL
// line in the day's log file, then the process still dies.
fn main() {
    let dir = std::env::temp_dir().join("sco-crash-test");
    sco_log::init_at(&dir);
    sco_log::install_crash_dumper();
    sco_log::slog!("crashme: handler installed, jumping to null");
    unsafe {
        // Volatile null read — compiles to a real load → 0xC0000005,
        // unlike a null fn call which the optimizer lowers to ud2.
        let p = std::ptr::null::<u64>();
        std::hint::black_box(std::ptr::read_volatile(p));
    }
}

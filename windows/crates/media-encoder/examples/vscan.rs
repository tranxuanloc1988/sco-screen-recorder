//! Debug: run the fast fMP4 scan on a file and print per-track stats +
//! elapsed time — compare against the MF read-back in `validate_mp4`.
fn main() {
    media_encoder::mf_startup().unwrap();
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: vscan <file.mp4>");
        std::process::exit(2);
    };
    let p = std::path::Path::new(&arg);
    let t = std::time::Instant::now();
    match media_encoder::scan_fmp4(p) {
        Ok(tracks) => {
            println!("scan: {:?}", t.elapsed());
            for t in tracks {
                println!(
                    "  track {} ts={} audio={} samples={} first={} last_end={} mono={} dur_ms={}",
                    t.track_id,
                    t.timescale,
                    t.is_audio,
                    t.samples,
                    t.first_ts,
                    t.last_end_ts,
                    t.monotonic,
                    t.last_end_ts as u64 * 1000 / t.timescale.max(1) as u64
                );
            }
        }
        Err(e) => println!("scan err: {e}"),
    }
    let t = std::time::Instant::now();
    let v = media_encoder::validate_mp4(p, true);
    println!(
        "validate_mp4(full): {:?} ok={} dur={:.1}s v={} (end {}ms) a={} (end {}ms) vmono={} amono={} err={:?}",
        t.elapsed(),
        v.ok,
        v.duration_s,
        v.video_samples,
        v.last_sample_end_100ns / 10_000,
        v.audio_samples,
        v.audio_last_sample_end_100ns / 10_000,
        v.ts_monotonic,
        v.audio_ts_monotonic,
        v.error
    );
}

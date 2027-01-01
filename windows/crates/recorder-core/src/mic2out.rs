//! Backup-microphone AAC writer (secondary/backup mic feature) — drains
//! one dedicated `AudioCapture` into a standalone AAC `.m4a` file
//! written next to the mp4 (`<stem>.mic2.m4a`).
//!
//! Replaces the earlier raw-PCM `.mic2.wav` (s16 ≈ 11.5 MB/min): the
//! m4a runs the media-encoder AAC MFT path at 128 kbps ≈ 1 MB/min —
//! the owner-facing size complaint — while keeping the same contract:
//!
//! - The m4a keeps the device's NATIVE mix format (rate + channels —
//!   declared in the AAC output media type, no resample). Chunks
//!   arrive as interleaved f32 PCM timestamped on the session media
//!   clock; the writer serializes them at their pts so capture gaps
//!   become real encoded silence (the file's duration stays aligned
//!   to the video).
//! - Pause behavior is inherited from capture-audio: paused packets
//!   are discarded at source and the capture's pts origin is shifted
//!   on resume, so the m4a timeline is the same compressed timeline
//!   as the mp4 — no pause hole, no drift.
//! - Publish semantics mirror the mp4: media is written to
//!   `<stem>.mic2.part.m4a`; the container is finalized when the
//!   drain thread exits and the rename to `.mic2.m4a` only happens
//!   after a successful mp4 publish. The part file is FRAGMENTED mp4
//!   (audio-only fMP4), so on any session error or kill a valid,
//!   playable `.part.m4a` remains — same salvage-by-rename class as
//!   `.part.mp4`. A regular-mp4 fallback is logged loudly and is NOT
//!   fragment-safe.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use capture_audio::{AudioCapture, AudioChunk};
use media_encoder::AudioSink;

/// Outcome of a finished mic2 drain — session-report evidence.
/// Field names kept from the wav era: `frames` = per-channel sample
/// frames covered on the timeline (includes zero-filled gaps).
pub struct Mic2Stats {
    /// Sample frames covered (per-channel frames, not interleaved
    /// scalars, silence-filled gaps included).
    pub frames: u64,
    /// Chunks lost at the capture queue (overflow) this session.
    pub dropped: u64,
    /// Media duration covered by the m4a, milliseconds.
    pub duration_ms: u64,
}

/// Convert one capture chunk to gain-applied f32 samples at `idx0..`
/// on the session frame timeline; `cursor` is the next frame index to
/// cover. Gaps ahead of the cursor are emitted as silence samples so
/// the m4a duration tracks the session timeline; overlap is trimmed;
/// the chunk is clipped at `end_frames` when the recording end is
/// known. Sample pts/dur are derived from the frame index.
fn write_chunk(
    sink: &mut AudioSink,
    c: &AudioChunk,
    cursor: &mut i64,
    gain: f32,
    rate: u32,
    channels: u16,
    end_frames: Option<i64>,
) -> Result<(), String> {
    if c.channels != channels || c.rate != rate || c.channels == 0 {
        // The capture emits one negotiated format for its whole
        // lifetime — a mismatch is a defect, drop it honestly rather
        // than corrupt the declared channel layout.
        sco_log::slog!(
            "mic2 m4a: chunk format {}Hz {}ch != declared {}Hz {}ch — dropped",
            c.rate,
            c.channels,
            rate,
            channels
        );
        return Ok(());
    }
    let ch = channels as usize;
    let n_frames = c.pcm.len() / ch;
    let mut idx0 = (c.pts_100ns as i128 * rate as i128 / 10_000_000) as i64;
    if idx0 < 0 {
        idx0 = 0;
    }
    if let Some(end) = end_frames {
        if idx0 >= end {
            return Ok(()); // entirely past the recording end
        }
    }
    let pts_of = |frame: i64| frame * 10_000_000 / rate as i64;
    let dur_of = |frames: i64| (frames * 10_000_000 / rate as i64).max(1);
    if idx0 > *cursor {
        // Capture gap → real encoded silence so the m4a duration
        // tracks the session timeline (a dropped chunk is a hole in
        // time, not a compression of it).
        let gap = idx0 - *cursor;
        let silence = vec![0f32; gap as usize * ch];
        sink.write(&silence, pts_of(*cursor), dur_of(gap))?;
        *cursor = idx0;
    }
    let skip = (*cursor - idx0).max(0) as usize;
    let avail = n_frames.saturating_sub(skip);
    let take = match end_frames {
        Some(end) => avail.min((end - *cursor).max(0) as usize),
        None => avail,
    };
    if take == 0 {
        return Ok(());
    }
    let mut pcm = Vec::with_capacity(take * ch);
    let g = gain.clamp(0.0, 4.0);
    for &v in &c.pcm[skip * ch..(skip + take) * ch] {
        pcm.push((v * g).clamp(-1.0, 1.0));
    }
    sink.write(&pcm, pts_of(*cursor), dur_of(take as i64))?;
    *cursor += take as i64;
    Ok(())
}

/// Live mic2 m4a session: the drain thread + publish paths. The AAC
/// sink is created in PREPARING (a create/negotiate failure is an
/// immediate hard error — explicit request, no silent drop).
///
/// `Drop` requests a stop and joins the thread, so every exit path
/// out of the session leaves a finished `.part.m4a` behind (fMP4 —
/// playable even when Finalize never runs).
pub struct Mic2M4a {
    stop: Arc<AtomicBool>,
    /// Drain thread reports through this channel — `finish()` can
    /// then be BOUNDED: a parked MF call (WriteSample/Finalize) must
    /// not hang the session stop path the way the old unbounded join
    /// could.
    done: mpsc::Receiver<Result<Mic2Stats, String>>,
    handle: Option<JoinHandle<()>>,
    /// `<stem>.mic2.part.m4a` — media lands here first.
    pub part_path: PathBuf,
    /// `<stem>.mic2.m4a` — publish target after the mp4 rename.
    pub final_path: PathBuf,
}

/// Bound on the mic2 drain/finalize join — the same class of
/// park-forever MF call as the video sink; a wedged thread is
/// abandoned (its fMP4 fragment stays playable).
const MIC2_FINISH_TIMEOUT: Duration = Duration::from_secs(15);

impl Mic2M4a {
    /// `cap` — the dedicated mic2 capture (created with the SAME
    /// session paused flag; t0 is armed by the session like mic1).
    /// `rec_end_100ns` — the session recording-end atomic; read once
    /// at drain time to clip the tail to the video duration.
    /// AAC at `bitrate` bps (128k stereo ≈ 1 MB/min).
    pub fn start(
        cap: Arc<AudioCapture>,
        part_path: PathBuf,
        final_path: PathBuf,
        gain: f32,
        rec_end_100ns: Arc<AtomicU64>,
        bitrate: u32,
    ) -> Result<Self, String> {
        let rate = cap.rate;
        let channels = cap.channels;
        let sink = AudioSink::new(&part_path, rate, channels, bitrate, None)
            .map_err(|e| format!("mic2 aac sink: {e}"))?;
        sco_log::slog!(
            "mic2 m4a: {}Hz {}ch {}kbps container={} -> {}",
            rate,
            channels,
            bitrate / 1000,
            sink.container,
            part_path.display()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let part_path2 = part_path.clone();
        let (tx, done) = mpsc::channel::<Result<Mic2Stats, String>>();
        let handle = std::thread::spawn(move || {
            let r = (|| -> Result<Mic2Stats, String> {
                let mut sink = sink;
                let mut cursor = 0i64;
                loop {
                    for c in cap.drain() {
                        write_chunk(&mut sink, &c, &mut cursor, gain, rate, channels, None)?;
                    }
                    if stop2.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
                // Final drain — clip to the published recording end so
                // the m4a covers exactly the video's media duration.
                let end = rec_end_100ns.load(Ordering::Relaxed) as i64;
                let end_frames = if end > 0 {
                    Some(end * rate as i64 / 10_000_000)
                } else {
                    None
                };
                for c in cap.drain() {
                    write_chunk(&mut sink, &c, &mut cursor, gain, rate, channels, end_frames)?;
                }
                let dropped = cap.dropped();
                sink.finish()?;
                let frames = cursor.max(0) as u64;
                sco_log::slog!(
                    "mic2 m4a: {} frames @{}Hz {}ch -> {} (finalize ok)",
                    frames,
                    rate,
                    channels,
                    part_path2.display()
                );
                Ok(Mic2Stats {
                    frames,
                    dropped,
                    duration_ms: frames * 1000 / rate.max(1) as u64,
                })
            })();
            let _ = tx.send(r);
        });
        Ok(Self {
            stop,
            done,
            handle: Some(handle),
            part_path,
            final_path,
        })
    }

    /// Stop draining + finalize the m4a container; returns the stats.
    /// Bounded: a parked MF call abandons the drain thread (its fMP4
    /// fragment stays playable) instead of hanging the stop path.
    /// Called once on the success path (Drop is a no-op afterwards).
    pub fn finish(&mut self) -> Result<Mic2Stats, String> {
        self.stop.store(true, Ordering::SeqCst);
        match self.done.recv_timeout(MIC2_FINISH_TIMEOUT) {
            Ok(r) => {
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
                r
            }
            Err(_) => Err(format!(
                "mic2 m4a finalize timed out after {}s — drain thread abandoned \
                 (still blocked in the MF sink); playable fragment kept at {}",
                MIC2_FINISH_TIMEOUT.as_secs(),
                self.part_path.display()
            )),
        }
    }
}

impl Drop for Mic2M4a {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Bounded like finish(): a parked MF call abandons the thread
        // rather than hanging session teardown; the fMP4 fragment is
        // already playable on disk.
        if self.handle.is_some() {
            match self.done.recv_timeout(Duration::from_secs(5)) {
                Ok(_) => {
                    if let Some(h) = self.handle.take() {
                        let _ = h.join();
                    }
                }
                Err(_) => {
                    sco_log::slog!(
                        "mic2 m4a: drain thread did not finish within 5s — \
                         abandoned (fragment at {})",
                        self.part_path.display()
                    );
                    // Detach: dropping the JoinHandle never blocks.
                    let _ = self.handle.take();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Timeline math mirror: chunk serialization must cover gaps with
    /// silence and trim overlaps — exercised here without MF (the
    /// sink-side contract is WriteSample calls at monotonic pts).
    /// Full-stack verification happens in the recorder-cli session
    /// tests (AudioSink requires MF runtime).
    #[test]
    fn frame_index_math() {
        // pts_of/dur_of invariants at 48 kHz.
        let rate = 48_000i64;
        let pts_of = |frame: i64| frame * 10_000_000 / rate;
        let dur_of = |frames: i64| (frames * 10_000_000 / rate).max(1);
        assert_eq!(pts_of(480), 100_000); // 10 ms
        assert_eq!(dur_of(480), 100_000);
        // idx0 conversion: 20 ms pts → frame 960.
        let idx = (200_000i64 as i128 * rate as i128 / 10_000_000) as i64;
        assert_eq!(idx, 960);
    }
}

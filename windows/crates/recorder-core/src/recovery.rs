//! Crash salvage for orphaned `.part` artifacts (P0 recovery).
//!
//! A session killed mid-recording (RADAR/OOM, power loss, task kill)
//! leaves `<stem>.part.mp4` and possibly `<stem>.mic2.part.m4a`
//! (or legacy `.mic2.part.wav`) behind — the publish rename never
//! ran. Salvage classes:
//!
//! - `*.part.wav` — streaming PCM WAV (legacy mic2 format); only the
//!   RIFF/data sizes in the 44-byte header were left unpatched.
//!   Salvage = patch the sizes from the real file length (identical
//!   math to the old `wavout::WavWriter::finalize`), then rename
//!   `.part.wav`→`.wav`.
//! - `*.part.m4a` — backup-mic AAC track, written as fragmented mp4:
//!   moov + every completed moof fragment are already on disk — same
//!   salvage-by-rename class as `.part.mp4` (moov probe below).
//! - `*.part.mp4` — with the fragmented MP4 (fMP4) media sink the
//!   moov + every completed moof fragment are already on disk: the
//!   file plays to the last fragment, so salvage = a rename. A
//!   legacy non-fragmented mp4 writes moov only at Finalize — a
//!   killed one has NO moov and is honestly unrecoverable (kept as
//!   evidence, reported to the caller).
//!
//! `recover_output_dir` is invoked by the GUI at startup and by the
//! CLI; it never deletes anything and never panics on a corrupt file.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// One scanned artifact + the salvage outcome.
pub struct SalvageItem {
    /// The `<name>.part.*` file found.
    pub part: PathBuf,
    pub result: SalvageResult,
}

pub enum SalvageResult {
    /// File was made valid and published to this final path.
    Repaired(PathBuf),
    /// Left in place — not salvageable; human-readable reason.
    Unrecoverable(String),
}

impl SalvageItem {
    pub fn repaired_path(&self) -> Option<&Path> {
        match &self.result {
            SalvageResult::Repaired(p) => Some(p.as_path()),
            _ => None,
        }
    }
}

/// Public name a `.part` artifact publishes to:
/// `x.part.mp4`→`x.mp4`, `x.mic2.part.m4a`→`x.mic2.m4a`,
/// `x.mic2.part.wav`→`x.mic2.wav` (legacy mic2 format).
fn publish_name(part: &Path) -> Option<String> {
    let name = part.file_name()?.to_str()?;
    if let Some(stem) = name.strip_suffix(".part.mp4") {
        Some(format!("{stem}.mp4"))
    } else if let Some(stem) = name.strip_suffix(".part.m4a") {
        Some(format!("{stem}.m4a"))
    } else {
        name.strip_suffix(".part.wav")
            .map(|stem| format!("{stem}.wav"))
    }
}

/// Target path for the rename — the publish name, or a
/// `.recovered-N` variant when the final name is already taken
/// (e.g. an old successful publish colliding with a later orphan).
fn claim_target(part: &Path) -> Option<PathBuf> {
    let publish = publish_name(part)?;
    let dir = part.parent()?.to_path_buf();
    let target = dir.join(&publish);
    if !target.exists() {
        return Some(target);
    }
    let stem = Path::new(&publish)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("rec");
    let ext = Path::new(&publish)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("bin");
    for n in 1u32..100 {
        let t = dir.join(format!("{stem}.recovered-{n}.{ext}"));
        if !t.exists() {
            return Some(t);
        }
    }
    None
}

/// Patch the RIFF/data sizes of a streaming `.part.wav` — the exact
/// finalize the writer thread would have run. Validates the layout
/// first so a non-sco file is never munged.
fn repair_wav_header(path: &Path) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("open: {e}"))?;
    let len = f.metadata().map_err(|e| format!("metadata: {e}"))?.len();
    if len < 44 {
        return Err(format!("truncated wav header ({len} bytes)"));
    }
    let mut h = [0u8; 44];
    f.read_exact(&mut h)
        .map_err(|e| format!("read header: {e}"))?;
    if &h[0..4] != b"RIFF" || &h[8..12] != b"WAVE" || &h[36..40] != b"data" {
        return Err("not a sco PCM wav (RIFF/WAVE/data markers missing)".into());
    }
    // Same math as WavWriter::finalize: data = body bytes, riff = 36+data.
    let data = (len - 44).min(u32::MAX as u64) as u32;
    let riff = 36u32.saturating_add(data);
    f.seek(SeekFrom::Start(4))
        .and_then(|_| f.write_all(&riff.to_le_bytes()))
        .and_then(|_| f.seek(SeekFrom::Start(40)))
        .and_then(|_| f.write_all(&data.to_le_bytes()))
        .and_then(|_| f.flush())
        .map_err(|e| format!("patch: {e}"))?;
    Ok(())
}

/// Walk the top-level mp4 box headers (within the first MiB) looking
/// for `moov`. A fragmented file carries moov early (before the first
/// moof fragment); a killed regular mp4 is `ftyp`+`free`+a tail `mdat`
/// with moov never written — that's the unrecoverable signature.
fn mp4_has_moov(path: &Path) -> bool {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut buf = vec![0u8; 1024 * 1024];
    let n = f.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let ty = &buf[pos + 4..pos + 8];
        let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
        if ty == b"moov" {
            return true;
        }
        let size = match size32 {
            0 => break, // box extends to EOF
            1 => {
                // 64-bit largesize.
                if pos + 16 > buf.len() {
                    break;
                }
                u64::from_be_bytes(buf[pos + 8..pos + 16].try_into().unwrap()) as usize
            }
            s => s as usize,
        };
        if size < 8 {
            break;
        }
        pos += size;
    }
    false
}

/// Atomically replace `dst` with `src` (same-volume MoveFileExW with
/// REPLACE_EXISTING — the Windows atomic rename; plain fs::rename
/// fails when dst exists).
pub fn replace_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    let wide =
        |p: &Path| -> Vec<u16> { p.to_string_lossy().encode_utf16().chain(Some(0)).collect() };
    let (src_w, dst_w) = (wide(src), wide(dst));
    unsafe {
        windows::Win32::Storage::FileSystem::MoveFileExW(
            windows::core::PCWSTR(src_w.as_ptr()),
            windows::core::PCWSTR(dst_w.as_ptr()),
            windows::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                | windows::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| format!("MoveFileExW {} -> {}: {e}", src.display(), dst.display()))
    }
}

/// After the `.part.mp4` publish rename, upgrade the salvaged fMP4 to
/// a regular mp4 in a background thread (multi-GB remux takes tens of
/// seconds — must not block startup): remux `target` → sibling
/// `<name>.remux-tmp`, verify it via `validate_mp4`, then atomically
/// replace `target`. On any failure the renamed fMP4 stays in place
/// (it remains playable) — the source is only replaced after the
/// remux verifies.
pub fn spawn_fmp4_remux_upgrade(target: PathBuf) {
    let tmp = target.with_file_name(format!(
        "{}.remux-tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("out.mp4")
    ));
    let _ = std::thread::Builder::new()
        .name("fmp4-remux".into())
        .spawn(move || {
            let result = (|| -> Result<media_encoder::RemuxStats, String> {
                let st = media_encoder::remux_fmp4_to_mp4(&target, &tmp)?;
                let _ = media_encoder::mf_startup();
                let v = media_encoder::validate_mp4(&tmp, false);
                if !v.ok {
                    return Err(format!(
                        "remuxed output failed validation: {:?}",
                        v.error
                    ));
                }
                replace_file_atomic(&tmp, &target)?;
                Ok(st)
            })();
            match result {
                Ok(st) => sco_log::slog!(
                    "recovery remux: {} upgraded to regular mp4 (fragments={} kept={} bytes={} dur={}ms truncated={})",
                    target.display(),
                    st.fragments,
                    st.fragments_kept,
                    st.output_bytes,
                    st.duration_ms,
                    st.truncated_tail
                ),
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    sco_log::slog!(
                        "recovery remux: {} remux failed: {} — salvaged fMP4 left in place",
                        target.display(),
                        e
                    );
                }
            }
        });
}

/// Scan `dir` for `*.part.wav` / `*.part.m4a` / `*.part.mp4` orphans
/// and salvage what the file format still allows. Returns one item
/// per orphan.
pub fn recover_output_dir(dir: &Path) -> Vec<SalvageItem> {
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for e in rd.flatten() {
        let path = e.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".part.wav") {
            let result = match repair_wav_header(&path) {
                Ok(()) => match claim_target(&path)
                    .and_then(|t| std::fs::rename(&path, &t).ok().map(|_| t))
                {
                    Some(t) => SalvageResult::Repaired(t),
                    None => SalvageResult::Unrecoverable("header patched; rename failed".into()),
                },
                Err(e) => SalvageResult::Unrecoverable(e),
            };
            out.push(SalvageItem { part: path, result });
        } else if name.ends_with(".part.mp4") || name.ends_with(".part.m4a") {
            let result = if mp4_has_moov(&path) {
                // Fragmented stream — every completed fragment is
                // already valid media; salvage = publish rename.
                match claim_target(&path).and_then(|t| std::fs::rename(&path, &t).ok().map(|_| t)) {
                    Some(t) => {
                        // `.part.mp4` salvaged files are still fMP4 —
                        // upgrade them to regular mp4 in a background
                        // thread (multi-GB remux takes tens of seconds;
                        // must not block startup).
                        if name.ends_with(".part.mp4") {
                            spawn_fmp4_remux_upgrade(t.clone());
                        }
                        SalvageResult::Repaired(t)
                    }
                    None => SalvageResult::Unrecoverable("rename failed".into()),
                }
            } else {
                SalvageResult::Unrecoverable(
                    "regular mp4 — moov never finalized (recorded pre-fMP4 or container fallback)"
                        .into(),
                )
            };
            out.push(SalvageItem { part: path, result });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn wav_part_header_is_patched_and_renamed() {
        let dir = std::env::temp_dir().join(concat!("sco_recovery_test_", line!()));
        let _ = std::fs::create_dir_all(&dir);
        let part = dir.join("t.mic2.part.wav");
        let mut f = File::create(&part).unwrap();
        // Minimal header with zeroed sizes + 8 bytes of PCM payload.
        let mut h = [0u8; 44];
        h[0..4].copy_from_slice(b"RIFF");
        h[8..12].copy_from_slice(b"WAVE");
        h[12..16].copy_from_slice(b"fmt ");
        h[36..40].copy_from_slice(b"data");
        f.write_all(&h).unwrap();
        f.write_all(&[1u8, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        drop(f);
        let items = recover_output_dir(&dir);
        assert_eq!(items.len(), 1);
        let fixed = dir.join("t.mic2.wav");
        assert!(matches!(&items[0].result, SalvageResult::Repaired(p) if p == &fixed));
        let bytes = std::fs::read(&fixed).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
        let _ = std::fs::remove_file(&fixed);
    }

    #[test]
    fn fmp4_part_renamed_regular_mp4_left_alone() {
        let dir = std::env::temp_dir().join(concat!("sco_recovery_test_", line!()));
        let _ = std::fs::create_dir_all(&dir);
        // Fragmented: ftyp + styp + moov (small) + moof.
        let frag = dir.join("frag.part.mp4");
        let mut f = File::create(&frag).unwrap();
        let bx = |ty: &[u8; 4], payload: &[u8]| -> Vec<u8> {
            let mut v = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(ty);
            v.extend_from_slice(payload);
            v
        };
        f.write_all(&bx(b"ftyp", b"isml\0\0\0\0")).unwrap();
        f.write_all(&bx(b"styp", b"msdh")).unwrap();
        f.write_all(&bx(b"moov", &[0u8; 64])).unwrap();
        f.write_all(&bx(b"moof", &[0u8; 32])).unwrap();
        f.write_all(&[7u8; 100]).unwrap(); // half-written tail
        drop(f);
        // Regular: ftyp + free + mdat to EOF, moov never written.
        let reg = dir.join("reg.part.mp4");
        let mut f = File::create(&reg).unwrap();
        f.write_all(&bx(b"ftyp", b"mp42\0\0\0\0")).unwrap();
        f.write_all(&bx(b"free", &[0u8; 16])).unwrap();
        f.write_all(&bx(b"mdat", &[9u8; 128])).unwrap();
        drop(f);

        let items = recover_output_dir(&dir);
        assert_eq!(items.len(), 2);
        let fixed = dir.join("frag.mp4");
        assert!(fixed.exists(), "fmp4 part must be renamed");
        assert!(reg.exists(), "regular part must stay as evidence");
        let _ = std::fs::remove_file(&fixed);
        let _ = std::fs::remove_file(&reg);
    }
}

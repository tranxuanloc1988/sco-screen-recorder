//! fMP4 → regular MP4 remuxer (Bandicam "bdfix" class repair).
//!
//! Our fragmented recordings (MF sink) are `ftyp, uuid, pdin, moov
//! (empty stbl + mvex), moof/mdat, moof/mdat, …` — they only play in
//! Media Foundation. This walks the top-level boxes, rebuilds every
//! track's sample tables (stts/ctts/stss/stsc/stsz/co64) from the
//! trun entries, and writes a single-mdat MP4 — playable anywhere.
//!
//! Crash-tail tolerance: a trailing `mdat` truncated mid-write (or a
//! truncated last `moof`) ends the index — partially-written samples
//! are dropped cleanly, everything before them is kept.
//!
//! Format facts verified on a real 2.8 GB salvage
//! (`SCO-OTAVN-rec-1797397552.mp4`):
//! - every moof: mfhd + one traf per track; traf = tfhd + trun.
//! - tfhd flags 0x000001 → base_data_offset points AT the payload of
//!   the immediately following mdat (mdat start + 8).
//! - trun version 1, flags 0x000f01 → data_offset + duration + size +
//!   flags + composition-time-offset (signed). data_offset is relative
//!   to base_data_offset: track 1 reads 0, track 2 reads <video bytes>
//!   so both tracks' samples sit contiguously inside the mdat.
//! - sample_flags bit 0x00010000 = non-sync; cto is 0 for every sample.
//!
//! Stream-friendly: sample payloads move through `io::copy` over a
//! buffered reader/writer — the file is never loaded whole.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const IO_BUF: usize = 1024 * 1024;
/// Sanity ceiling for a single moov/moof — real moofs are ~500 bytes.
const MAX_PARSE_BOX: u64 = 256 * 1024 * 1024;

#[derive(Debug)]
pub struct TrackRemuxStat {
    pub track_id: u32,
    pub timescale: u32,
    pub samples: u64,
    pub keyframes: u64,
    /// Samples declared by trun but absent from the file (tail loss).
    pub dropped: u64,
    /// Track duration converted to milliseconds.
    pub duration_ms: u64,
}

#[derive(Debug)]
pub struct RemuxStats {
    pub input_bytes: u64,
    pub output_bytes: u64,
    /// moof fragments found in the input (including the dead tail).
    pub fragments: u32,
    /// Fragments that contributed at least one sample.
    pub fragments_kept: u32,
    /// True when a truncated tail was detected and dropped.
    pub truncated_tail: bool,
    pub tracks: Vec<TrackRemuxStat>,
    /// Longest track duration, milliseconds.
    pub duration_ms: u64,
}

// ---------- big-endian readers ----------

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn bei32(b: &[u8], o: usize) -> i32 {
    i32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

/// Child boxes inside a box-content slice: (type, offset, total size).
fn child_boxes(buf: &[u8]) -> Vec<(u32, usize, usize)> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= buf.len() {
        let size32 = be32(buf, p);
        let (size, hlen) = match size32 {
            0 => (buf.len() - p, 8),
            1 => {
                if p + 16 > buf.len() {
                    break;
                }
                (be64(buf, p + 8) as usize, 16)
            }
            s => (s as usize, 8),
        };
        if size < hlen || p + size > buf.len() {
            break;
        }
        out.push((be32(buf, p + 4), p, size));
        p += size;
    }
    out
}

fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

fn bx(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(name);
    v.extend_from_slice(body);
    v
}
fn full_box(name: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + body.len());
    v.extend_from_slice(&((12 + body.len()) as u32).to_be_bytes());
    v.extend_from_slice(name);
    v.push(version);
    v.extend_from_slice(&(flags & 0x00ff_ffff).to_be_bytes()[1..4]);
    v.extend_from_slice(body);
    v
}

// ---------- moov parsing ----------

struct TrakSrc {
    /// Raw tkhd box (duration patched on write).
    tkhd: Vec<u8>,
    track_id: u32,
    /// Raw mdhd box (duration patched on write).
    mdhd: Vec<u8>,
    timescale: u32,
    /// mdia children other than mdhd/minf, verbatim (e.g. hdlr).
    mdia_extra: Vec<u8>,
    /// minf children before stbl, verbatim (vmhd/smhd + dinf).
    minf_head: Vec<u8>,
    stsd: Vec<u8>,
    /// stbl children we don't regenerate, verbatim.
    stbl_extra: Vec<u8>,
    /// trak children other than tkhd/mdia, verbatim (e.g. edts).
    trak_extra: Vec<u8>,
}

struct MoovSrc {
    mvhd: Vec<u8>,
    mv_timescale: u32,
    traks: Vec<TrakSrc>,
    /// moov children kept verbatim (mvhd/trak replaced, mvex dropped).
    extra: Vec<u8>,
}

/// Patch the duration field of mvhd/mdhd (`is_tkhd=false`) or tkhd
/// (`is_tkhd=true`) — field position depends on box version.
fn patch_duration(box_bytes: &mut [u8], is_tkhd: bool, value: u64) -> Result<(), String> {
    let ver = box_bytes.get(8).copied().unwrap_or(0);
    // `off` counts from the start of the box CONTENT (after the 8-byte
    // header): version/flags(4), creation/modification times, then the
    // duration field.
    let (off, wide) = match (ver, is_tkhd) {
        (0, false) => (16usize, false), // mvhd/mdhd v0: vf4 c4 m4 ts4 → dur4
        (1, false) => (24, true),       // v1: vf4 c8 m8 ts4 → dur8
        (0, true) => (20, false),       // tkhd v0: vf4 c4 m4 id4 res4 → dur4
        (1, true) => (28, true),        // tkhd v1: vf4 c8 m8 id4 res4 → dur8
        _ => return Err(format!("unsupported duration box version {ver}")),
    };
    let at = 8 + off;
    if wide {
        if at + 8 > box_bytes.len() {
            return Err("duration field past box end".into());
        }
        box_bytes[at..at + 8].copy_from_slice(&value.to_be_bytes());
    } else {
        if at + 4 > box_bytes.len() {
            return Err("duration field past box end".into());
        }
        box_bytes[at..at + 4].copy_from_slice(&(value.min(u32::MAX as u64) as u32).to_be_bytes());
    }
    Ok(())
}

fn parse_moov(moov: &[u8]) -> Result<MoovSrc, String> {
    if moov.len() < 8 || be32(moov, 4) != fourcc(b"moov") {
        return Err("moov box not found at expected offset".into());
    }
    let mut mvhd = None;
    let mut traks = Vec::new();
    let mut extra = Vec::new();
    for (t, off, size) in child_boxes(&moov[8..]) {
        let body = &moov[8 + off..8 + off + size];
        match t {
            t if t == fourcc(b"mvhd") => mvhd = Some(body.to_vec()),
            t if t == fourcc(b"trak") => traks.push(parse_trak(body)?),
            // mvex only makes sense with moofs — dropping it turns the
            // moov into a clean regular-mp4 one.
            t if t == fourcc(b"mvex") => {}
            _ => extra.extend_from_slice(body),
        }
    }
    let mvhd = mvhd.ok_or("moov has no mvhd")?;
    if traks.is_empty() {
        return Err("moov has no traks".into());
    }
    // mvhd: content + 4 (vf) + c/m times + timescale(4) + duration.
    let mv_timescale = match mvhd.get(8).copied().unwrap_or(0) {
        0 => be32(&mvhd, 8 + 4 + 8),
        1 => be32(&mvhd, 8 + 4 + 16),
        v => return Err(format!("mvhd version {v}")),
    };
    let mv_timescale = if mv_timescale == 0 {
        1000 // a busted timescale must not sink the whole repair
    } else {
        mv_timescale
    };
    Ok(MoovSrc {
        mvhd,
        mv_timescale,
        traks,
        extra,
    })
}

fn parse_trak(trak: &[u8]) -> Result<TrakSrc, String> {
    if trak.len() < 8 || be32(trak, 4) != fourcc(b"trak") {
        return Err("trak box malformed".into());
    }
    let mut tkhd = None;
    let mut mdia = None;
    let mut trak_extra = Vec::new();
    for (t, off, size) in child_boxes(&trak[8..]) {
        let body = &trak[8 + off..8 + off + size];
        match t {
            t if t == fourcc(b"tkhd") => tkhd = Some(body.to_vec()),
            t if t == fourcc(b"mdia") => mdia = Some(body),
            _ => trak_extra.extend_from_slice(body),
        }
    }
    let tkhd = tkhd.ok_or("trak has no tkhd")?;
    let mdia = mdia.ok_or("trak has no mdia")?;
    let track_id = match tkhd.get(8).copied().unwrap_or(0) {
        0 => be32(&tkhd, 8 + 4 + 4 + 4),
        1 => be32(&tkhd, 8 + 4 + 8 + 8),
        v => return Err(format!("tkhd version {v}")),
    };

    let mut mdhd = None;
    let mut minf = None;
    let mut mdia_extra = Vec::new();
    for (t, off, size) in child_boxes(&mdia[8..]) {
        let body = &mdia[8 + off..8 + off + size];
        match t {
            t if t == fourcc(b"mdhd") => mdhd = Some(body.to_vec()),
            t if t == fourcc(b"minf") => minf = Some(body),
            _ => mdia_extra.extend_from_slice(body),
        }
    }
    let mdhd = mdhd.ok_or("mdia has no mdhd")?;
    let minf = minf.ok_or("mdia has no minf")?;
    let timescale = match mdhd.get(8).copied().unwrap_or(0) {
        0 => be32(&mdhd, 8 + 4 + 4 + 4),
        1 => be32(&mdhd, 8 + 4 + 8 + 8),
        v => return Err(format!("mdhd version {v}")),
    };
    if timescale == 0 {
        return Err(format!("track {track_id}: mdhd timescale is 0"));
    }

    let mut stbl = None;
    let mut minf_head = Vec::new();
    for (t, off, size) in child_boxes(&minf[8..]) {
        let body = &minf[8 + off..8 + off + size];
        match t {
            t if t == fourcc(b"stbl") => stbl = Some(body),
            _ => minf_head.extend_from_slice(body),
        }
    }
    let stbl = stbl.ok_or("minf has no stbl")?;

    let mut stsd = None;
    let mut stbl_extra = Vec::new();
    for (t, off, size) in child_boxes(&stbl[8..]) {
        let body = &stbl[8 + off..8 + off + size];
        match t {
            t if t == fourcc(b"stsd") => stsd = Some(body.to_vec()),
            // Rebuilt below; anything else survives verbatim.
            t if t == fourcc(b"stts")
                || t == fourcc(b"ctts")
                || t == fourcc(b"stsc")
                || t == fourcc(b"stsz")
                || t == fourcc(b"stco")
                || t == fourcc(b"co64")
                || t == fourcc(b"stss") => {}
            _ => stbl_extra.extend_from_slice(body),
        }
    }
    let stsd = stsd.ok_or("stbl has no stsd")?;
    Ok(TrakSrc {
        tkhd,
        track_id,
        mdhd,
        timescale,
        mdia_extra,
        minf_head,
        stsd,
        stbl_extra,
        trak_extra,
    })
}

// ---------- fragment (moof) parsing ----------

struct SampleIx {
    /// Absolute file offset of the payload.
    src_off: u64,
    size: u32,
    dur: u32,
    /// Composition (presentation) offset — trun v1 is signed.
    cto: i64,
    sync: bool,
}

/// One trun's kept samples — contiguous in the source mdat.
struct RunIx {
    samples: Vec<SampleIx>,
}

struct TrafIx {
    track_id: u32,
    /// Index into `MoovSrc::traks`.
    trak: usize,
    runs: Vec<RunIx>,
    /// Declared-but-absent samples (truncated tail).
    dropped: u64,
    /// tfdt base-media-decode-time, when the fragment carries one —
    /// our MF writer emits none and decode time accumulates per track.
    tfdt: Option<u64>,
}

struct FragIx {
    trafs: Vec<TrafIx>,
    kept_any: bool,
}

/// tfhd decoded fields.
struct Tfhd {
    track_id: u32,
    base_data_offset: Option<u64>,
    def_dur: u32,
    def_size: u32,
    def_flags: u32,
    base_is_moof: bool,
}

fn parse_tfhd(b: &[u8]) -> Result<Tfhd, String> {
    let flags = be32(b, 8) & 0x00ff_ffff;
    let track_id = be32(b, 12);
    let mut p = 16usize;
    let mut bdo = None;
    let mut dur = 0u32;
    let mut size = 0u32;
    let mut sflags = 0u32;
    if flags & 0x01 != 0 {
        bdo = Some(be64(b, p));
        p += 8;
    }
    if flags & 0x02 != 0 {
        p += 4; // sample_description_index — single stsd entry, unused
    }
    if flags & 0x08 != 0 {
        dur = be32(b, p);
        p += 4;
    }
    if flags & 0x10 != 0 {
        size = be32(b, p);
        p += 4;
    }
    if flags & 0x20 != 0 {
        sflags = be32(b, p);
        p += 4;
    }
    if p > b.len() {
        return Err("tfhd overruns box".into());
    }
    Ok(Tfhd {
        track_id,
        base_data_offset: bdo,
        def_dur: dur,
        def_size: size,
        def_flags: sflags,
        base_is_moof: flags & 0x02_0000 != 0,
    })
}

/// Parse one traf's truns into sample lists with absolute file offsets.
/// `moof_pos` is the implicit base-data-offset; `[avail_start,
/// avail_end)` is the usable mdat payload of the following mdat —
/// samples outside it are the dropped crash tail.
fn parse_traf(
    traf: &[u8],
    moof_pos: u64,
    avail_start: u64,
    avail_end: u64,
) -> Result<TrafIx, String> {
    let mut tfhd = None;
    let mut tfdt = None;
    let mut truns = Vec::new();
    for (t, off, size) in child_boxes(&traf[8..]) {
        let body = &traf[8 + off..8 + off + size];
        match t {
            t if t == fourcc(b"tfhd") => tfhd = Some(parse_tfhd(body)?),
            t if t == fourcc(b"tfdt") => {
                // v0: u32 base-decode-time, v1: u64.
                let need = if body.get(8).copied().unwrap_or(0) == 1 {
                    20
                } else {
                    16
                };
                if body.len() >= need {
                    tfdt = Some(if need == 20 {
                        be64(body, 12)
                    } else {
                        be32(body, 12) as u64
                    });
                }
            }
            t if t == fourcc(b"trun") => truns.push(body),
            _ => {}
        }
    }
    let tfhd = tfhd.ok_or("traf has no tfhd")?;
    let base = if tfhd.base_is_moof {
        moof_pos
    } else {
        tfhd.base_data_offset.unwrap_or(moof_pos)
    };
    let (def_dur, def_size, def_flags) = (tfhd.def_dur, tfhd.def_size, tfhd.def_flags);
    let track_id = tfhd.track_id;
    let mut runs = Vec::new();
    let mut cursor = base;
    let mut dropped = 0u64;
    for trun in truns {
        let vflags = be32(trun, 8);
        let ver = vflags >> 24;
        let flags = vflags & 0x00ff_ffff;
        let count = be32(trun, 12) as usize;
        let mut p = 16usize;
        if flags & 0x01 != 0 {
            // Signed offset relative to base_data_offset.
            cursor = base.wrapping_add(bei32(trun, p) as i64 as u64);
            p += 4;
        }
        let first_sample_flags = if flags & 0x04 != 0 {
            let v = be32(trun, p);
            p += 4;
            Some(v)
        } else {
            None
        };
        let per = ((flags & 0x100 != 0) as usize)
            + ((flags & 0x200 != 0) as usize)
            + ((flags & 0x400 != 0) as usize)
            + ((flags & 0x800 != 0) as usize);
        if p + per * 4 * count > trun.len() {
            return Err("trun sample table overruns box".into());
        }
        let mut run = RunIx {
            samples: Vec::with_capacity(count),
        };
        for i in 0..count {
            let mut dur = def_dur;
            let mut size = def_size;
            let mut sflags = def_flags;
            let mut cto = 0i64;
            if flags & 0x100 != 0 {
                dur = be32(trun, p);
                p += 4;
            }
            if flags & 0x200 != 0 {
                size = be32(trun, p);
                p += 4;
            }
            if flags & 0x400 != 0 {
                sflags = be32(trun, p);
                p += 4;
            }
            if flags & 0x800 != 0 {
                cto = if ver == 1 {
                    bei32(trun, p) as i64
                } else {
                    be32(trun, p) as i64
                };
                p += 4;
            }
            if let Some(f) = first_sample_flags {
                if i == 0 {
                    sflags = f;
                }
            }
            let end = cursor.saturating_add(size as u64);
            if size == 0 || cursor < avail_start || end > avail_end {
                // Outside the usable mdat tail — this sample (and, in
                // practice, everything after it) never made it to disk.
                dropped += 1;
                continue;
            }
            run.samples.push(SampleIx {
                src_off: cursor,
                size,
                dur,
                cto,
                // ISO sample flags: bit 16 = sample_is_non_sync_sample.
                sync: sflags & 0x0001_0000 == 0,
            });
            cursor = end;
        }
        if !run.samples.is_empty() {
            runs.push(run);
        }
    }
    Ok(TrafIx {
        trak: usize::MAX,
        track_id,
        runs,
        dropped,
        tfdt,
    })
}

// ---------- top-level walk ----------

struct BoxHdr {
    off: u64,
    size: u64,  // declared size (may exceed the file)
    avail: u64, // bytes actually present
    hlen: u64,
    typ: [u8; 4],
}

fn read_top_box<R: Read + Seek>(
    r: &mut R,
    off: u64,
    file_len: u64,
) -> Result<Option<BoxHdr>, String> {
    if off + 8 > file_len {
        return Ok(None);
    }
    r.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
    let mut hdr = [0u8; 16];
    r.read_exact(&mut hdr[..8])
        .map_err(|e| format!("box header @{off:#x}: {e}"))?;
    let size32 = be32(&hdr, 0);
    let mut ty = [0u8; 4];
    ty.copy_from_slice(&hdr[4..8]);
    let (size, hlen) = match size32 {
        0 => (file_len - off, 8u64),
        1 => {
            r.read_exact(&mut hdr[8..16])
                .map_err(|e| format!("largesize @{off:#x}: {e}"))?;
            (be64(&hdr, 8), 16)
        }
        s => (s as u64, 8),
    };
    if size < hlen {
        return Ok(None); // corrupt tail — stop without failing
    }
    let avail = size.min(file_len - off);
    Ok(Some(BoxHdr {
        off,
        size,
        avail,
        hlen,
        typ: ty,
    }))
}

/// Read a whole box (header re-attached) — moov and moofs only, never mdat.
fn read_box_full<R: Read + Seek>(r: &mut R, b: &BoxHdr) -> Result<Vec<u8>, String> {
    if b.avail > MAX_PARSE_BOX || b.avail < b.hlen {
        return Err(format!(
            "box {:02x?} @{:#x} size {} is not parseable",
            b.typ, b.off, b.avail
        ));
    }
    let mut body = vec![0u8; (b.avail - b.hlen) as usize];
    r.seek(SeekFrom::Start(b.off + b.hlen))
        .map_err(|e| e.to_string())?;
    r.read_exact(&mut body)
        .map_err(|e| format!("read {:02x?} @{:#x}: {e}", b.typ, b.off))?;
    let mut full = Vec::with_capacity(body.len() + b.hlen as usize);
    if b.hlen == 16 {
        full.extend_from_slice(&1u32.to_be_bytes());
        full.extend_from_slice(&b.typ);
        full.extend_from_slice(&b.avail.to_be_bytes());
    } else {
        full.extend_from_slice(&(b.avail as u32).to_be_bytes());
        full.extend_from_slice(&b.typ);
    }
    full.extend_from_slice(&body);
    Ok(full)
}

// ---------- stbl generation ----------

/// Run-length compress a value list into (count, value) pairs.
fn run_len<I: Iterator<Item = i64>>(vals: I) -> Vec<(u32, i64)> {
    let mut out: Vec<(u32, i64)> = Vec::new();
    for v in vals {
        if let Some(last) = out.last_mut() {
            if last.1 == v {
                last.0 += 1;
                continue;
            }
        }
        out.push((1, v));
    }
    out
}

fn build_stbl(src: &TrakSrc, samples: &[&SampleIx], offsets: &[u64]) -> Result<Vec<u8>, String> {
    let n = samples.len();
    if n == 0 {
        return Err("cannot rebuild stbl for a track with zero samples".into());
    }
    // stts — run-length over durations.
    let stts_entries = run_len(samples.iter().map(|s| s.dur as i64));
    let mut body = Vec::with_capacity(4 + 8 * stts_entries.len());
    body.extend_from_slice(&(stts_entries.len() as u32).to_be_bytes());
    for (count, delta) in &stts_entries {
        body.extend_from_slice(&count.to_be_bytes());
        body.extend_from_slice(&(*delta as u32).to_be_bytes());
    }
    let stts = full_box(b"stts", 0, 0, &body);

    // ctts — only when any sample carries a nonzero composition
    // offset (ours are all 0; kept for correctness). v1 when a
    // negative offset exists.
    let ctts = if samples.iter().any(|s| s.cto != 0) {
        let neg = samples.iter().any(|s| s.cto < 0);
        let entries = run_len(samples.iter().map(|s| s.cto));
        let mut body = Vec::with_capacity(4 + 8 * entries.len());
        body.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (count, off) in &entries {
            body.extend_from_slice(&count.to_be_bytes());
            if neg {
                body.extend_from_slice(&(*off as i32).to_be_bytes());
            } else {
                body.extend_from_slice(&(*off as u32).to_be_bytes());
            }
        }
        Some(full_box(b"ctts", if neg { 1 } else { 0 }, 0, &body))
    } else {
        None
    };

    // stss — only when at least one non-sync sample exists (an absent
    // stss means "all sync" — the audio track lands there).
    let stss = if samples.iter().any(|s| !s.sync) {
        let syncs: Vec<u32> = samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.sync)
            .map(|(i, _)| i as u32 + 1)
            .collect();
        let mut body = Vec::with_capacity(4 + 4 * syncs.len());
        body.extend_from_slice(&(syncs.len() as u32).to_be_bytes());
        for n in &syncs {
            body.extend_from_slice(&n.to_be_bytes());
        }
        Some(full_box(b"stss", 0, 0, &body))
    } else {
        None
    };

    // stsc — one sample per chunk: a single row covers the file.
    let mut body = Vec::with_capacity(4 + 12);
    body.extend_from_slice(&1u32.to_be_bytes()); // entry count
    body.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
    body.extend_from_slice(&1u32.to_be_bytes()); // samples_per_chunk
    body.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
    let stsc = full_box(b"stsc", 0, 0, &body);

    // stsz — explicit per-sample sizes.
    let mut body = Vec::with_capacity(8 + 4 * n);
    body.extend_from_slice(&0u32.to_be_bytes()); // sample_size → table
    body.extend_from_slice(&(n as u32).to_be_bytes());
    for s in samples {
        body.extend_from_slice(&s.size.to_be_bytes());
    }
    let stsz = full_box(b"stsz", 0, 0, &body);

    // co64 — one chunk offset per sample (stsc: 1 sample/chunk).
    // 64-bit unconditionally: salvaged files exceed 4 GB.
    let mut body = Vec::with_capacity(4 + 8 * n);
    body.extend_from_slice(&(n as u32).to_be_bytes());
    for o in offsets {
        body.extend_from_slice(&o.to_be_bytes());
    }
    let co64 = full_box(b"co64", 0, 0, &body);

    let mut stbl = Vec::new();
    stbl.extend_from_slice(&src.stsd);
    stbl.extend_from_slice(&stts);
    if let Some(c) = ctts {
        stbl.extend_from_slice(&c);
    }
    if let Some(s) = stss {
        stbl.extend_from_slice(&s);
    }
    stbl.extend_from_slice(&stsc);
    stbl.extend_from_slice(&stsz);
    stbl.extend_from_slice(&co64);
    stbl.extend_from_slice(&src.stbl_extra);
    Ok(bx(b"stbl", &stbl))
}

fn rebuild_trak(
    src: &TrakSrc,
    samples: &[&SampleIx],
    offsets: &[u64],
    media_dur: u64,
    movie_dur: u64,
) -> Result<Vec<u8>, String> {
    let mut tkhd = src.tkhd.clone();
    patch_duration(&mut tkhd, true, movie_dur)?;
    let mut mdhd = src.mdhd.clone();
    patch_duration(&mut mdhd, false, media_dur)?;
    let stbl = build_stbl(src, samples, offsets)?;

    let mut minf = Vec::new();
    minf.extend_from_slice(&src.minf_head);
    minf.extend_from_slice(&stbl);
    let minf = bx(b"minf", &minf);

    let mut mdia = Vec::new();
    mdia.extend_from_slice(&mdhd);
    mdia.extend_from_slice(&src.mdia_extra);
    mdia.extend_from_slice(&minf);
    let mdia = bx(b"mdia", &mdia);

    let mut trak = Vec::new();
    trak.extend_from_slice(&tkhd);
    trak.extend_from_slice(&src.trak_extra);
    trak.extend_from_slice(&mdia);
    Ok(bx(b"trak", &trak))
}

/// Build the regenerated moov. `rel_offsets` are chunk offsets
/// relative to the mdat payload start — `base` shifts them absolute
/// (identical box length either way, so the size-probe pass works).
fn build_moov(
    moov_src: &MoovSrc,
    trak_samples: &[Vec<&SampleIx>],
    rel_offsets: &[Vec<u64>],
    base: u64,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut mvhd = moov_src.mvhd.clone();
    let media_durs: Vec<u64> = trak_samples
        .iter()
        .map(|v| v.iter().map(|s| s.dur as u64).sum())
        .collect();
    let movie_durs: Vec<u64> = media_durs
        .iter()
        .zip(moov_src.traks.iter())
        .map(|(d, t)| d * moov_src.mv_timescale as u64 / t.timescale as u64)
        .collect();
    patch_duration(
        &mut mvhd,
        false,
        movie_durs.iter().copied().max().unwrap_or(0),
    )?;
    body.extend_from_slice(&mvhd);
    body.extend_from_slice(&moov_src.extra);
    for (i, trak) in moov_src.traks.iter().enumerate() {
        let abs: Vec<u64> = rel_offsets[i].iter().map(|o| base + o).collect();
        body.extend_from_slice(&rebuild_trak(
            trak,
            &trak_samples[i],
            &abs,
            media_durs[i],
            movie_durs[i],
        )?);
    }
    Ok(bx(b"moov", &body))
}

// ---------- shared fMP4 index (passes 1+2) ----------

/// What the box walk + moof parse learn about an input file — the
/// moov, every parseable fragment, and whether the tail was cut
/// mid-write. Shared by the remuxer and the fast validation scan.
struct Fmp4Index {
    moov_src: MoovSrc,
    frags: Vec<FragIx>,
    /// moof boxes seen at top level (including the dead tail).
    fragments: u32,
    truncated_tail: bool,
    /// File offset of moov — the prelude is `[0, prelude_end)`.
    prelude_end: u64,
    input_bytes: u64,
}

/// Walk top-level boxes and parse every usable moof — only moov and
/// moof bodies are read; mdat payloads are skipped by seeking.
/// Errors when the file is not a fragmented mp4 (no moof found).
fn index_fmp4(input: &Path) -> Result<Fmp4Index, String> {
    let f = File::open(input).map_err(|e| format!("open {}: {e}", input.display()))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("stat {}: {e}", input.display()))?
        .len();
    // Raw File, not BufReader: this pass reads only headers and ~500 B
    // moofs. A 1 MB BufReader would prefetch megabytes of mdat payload
    // on every header read — effectively scanning the whole file.
    let mut r = f;

    // ---- pass 1: top-level box walk ---------------------------------
    let mut moov_off = None::<u64>;
    let mut moov_bytes = None::<Vec<u8>>;
    // Each moof plus the payload range of the mdat that follows it.
    let mut frag_boxes: Vec<(BoxHdr, Option<(u64, u64)>)> = Vec::new();
    let mut pending_moof: Option<usize> = None;
    let mut saw_truncated_box = false;

    let mut pos = 0u64;
    while let Some(b) = read_top_box(&mut r, pos, file_len)? {
        let complete = b.avail >= b.size;
        let next = pos + b.size;
        match &b.typ {
            b"moov" => {
                moov_off = Some(b.off);
                moov_bytes = Some(read_box_full(&mut r, &b)?);
            }
            b"moof" => {
                if !complete {
                    saw_truncated_box = true; // can't parse a partial moof
                    break;
                }
                pending_moof = Some(frag_boxes.len());
                frag_boxes.push((b, None));
            }
            b"mdat" => {
                if let Some(i) = pending_moof.take() {
                    frag_boxes[i].1 = Some((b.off + b.hlen, b.off + b.avail));
                }
                if !complete {
                    saw_truncated_box = true;
                    break;
                }
            }
            _ => {
                if !complete {
                    saw_truncated_box = true;
                    break;
                }
            }
        }
        pos = next;
    }

    let moov_bytes = moov_bytes.ok_or("no moov box — not a salvageable mp4")?;
    if frag_boxes.is_empty() {
        return Err("not a fragmented mp4 (no moof boxes found)".into());
    }
    let prelude_end = moov_off.ok_or("moov offset missing")?;
    let moov_src = parse_moov(&moov_bytes)?;
    let trak_of_id: BTreeMap<u32, usize> = moov_src
        .traks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.track_id, i))
        .collect();

    // ---- pass 2: parse moofs → sample index --------------------------
    let mut frags: Vec<FragIx> = Vec::with_capacity(frag_boxes.len());
    let mut stop = false; // first truncated fragment ends the usable stream
    for (moof_box, mdat) in &frag_boxes {
        if stop {
            break;
        }
        let (avail_start, avail_end) = match mdat {
            Some((s, e)) => (*s, *e),
            // moof with no following mdat — payloads are gone.
            None => (0, 0),
        };
        let moof = read_box_full(&mut r, moof_box)?;
        let mut frag = FragIx {
            trafs: Vec::new(),
            kept_any: false,
        };
        for (t, off, size) in child_boxes(&moof[8..]) {
            if t != fourcc(b"traf") {
                continue;
            }
            let mut traf = match parse_traf(
                &moof[8 + off..8 + off + size],
                moof_box.off,
                avail_start,
                avail_end,
            ) {
                Ok(x) => x,
                Err(_) => {
                    stop = true; // unparseable moof — stream ends here
                    break;
                }
            };
            let Some(&ti) = trak_of_id.get(&traf.track_id) else {
                continue; // data for a track the moov doesn't describe
            };
            traf.trak = ti;
            if traf.dropped > 0 {
                stop = true; // partial tail — keep what's there, end scan
            }
            if traf.runs.iter().any(|x| !x.samples.is_empty()) {
                frag.kept_any = true;
            }
            frag.trafs.push(traf);
        }
        frags.push(frag);
    }
    let dropped_total: u64 = frags
        .iter()
        .flat_map(|f| f.trafs.iter())
        .map(|t| t.dropped)
        .sum();
    let truncated_tail = saw_truncated_box || dropped_total > 0;

    Ok(Fmp4Index {
        moov_src,
        frags,
        fragments: frag_boxes.len() as u32,
        truncated_tail,
        prelude_end,
        input_bytes: file_len,
    })
}

// ---------- public API ----------

/// Per-track totals from the moof index — sample counts and timestamp
/// extents computed without touching any payload (mdats are skipped).
/// Timestamp fields are in track-timescale ticks.
pub struct Fmp4TrackScan {
    pub track_id: u32,
    pub timescale: u32,
    pub is_audio: bool,
    pub samples: u64,
    /// Presentation time of the first sample.
    pub first_ts: i64,
    /// pts+dur of the last usable sample.
    pub last_end_ts: i64,
    /// True when every sample's pts is non-decreasing.
    pub monotonic: bool,
}

/// hdlr 'soun' inside the trak's mdia marks the audio track.
fn trak_is_audio(t: &TrakSrc) -> bool {
    for (ty, off, _size) in child_boxes(&t.mdia_extra) {
        if ty == fourcc(b"hdlr") && off + 20 <= t.mdia_extra.len() {
            return &t.mdia_extra[off + 16..off + 20] == b"soun";
        }
    }
    false
}

/// Read-only memory map. The moof walk touches only metadata pages —
/// no thousands of tiny file reads (the dominant cost on multi-GB
/// recordings), and mdat pages are never faulted.
struct Mapped {
    map: windows::Win32::Foundation::HANDLE,
    view: windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl Mapped {
    fn open(path: &Path) -> Result<Self, String> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::FileSystem::*;
        use windows::Win32::System::Memory::*;
        unsafe {
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let f = CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| format!("open {}: {e}", path.display()))?;
            let result = (|| {
                let mut len = 0i64;
                GetFileSizeEx(f, &mut len).map_err(|e| format!("size: {e}"))?;
                let map = CreateFileMappingW(f, None, PAGE_READONLY, 0, 0, None)
                    .map_err(|e| format!("mapping: {e}"))?;
                let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
                if view.Value.is_null() {
                    CloseHandle(map).ok();
                    return Err(format!("map view: {}", windows::core::Error::from_thread()));
                }
                Ok(Mapped {
                    map,
                    view,
                    len: len.max(0) as usize,
                })
            })();
            CloseHandle(f).ok();
            result
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.view.Value as *const u8, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Memory::UnmapViewOfFile;
            let _ = UnmapViewOfFile(self.view);
            CloseHandle(self.map).ok();
        }
    }
}

/// Index an fMP4 and reduce each track to validation stats via a
/// memory-mapped box walk — the same parse the remuxer performs, minus
/// any payload I/O. On multi-GB recordings this is what makes post-stop
/// validation effectively instant instead of an O(file) MF read-back
/// (~46 s → ~ms).
pub fn scan_fmp4(path: &Path) -> Result<Vec<Fmp4TrackScan>, String> {
    let mapped = Mapped::open(path)?;
    let b = mapped.bytes();

    // ---- top-level walk on the mapped bytes -------------------------
    let mut moov: Option<&[u8]> = None;
    // (moof file offset, moof length, following mdat payload range)
    let mut moofs: Vec<(u64, u64, u64, u64)> = Vec::new();
    let mut pending: Option<usize> = None;
    let mut pos = 0usize;
    while pos + 8 <= b.len() {
        let size32 = be32(b, pos);
        let (size, hlen) = match size32 {
            0 => (b.len() - pos, 8usize),
            1 => {
                if pos + 16 > b.len() {
                    break;
                }
                (be64(b, pos + 8) as usize, 16)
            }
            s => (s as usize, 8),
        };
        if size < hlen || size == 0 {
            break;
        }
        let avail = size.min(b.len() - pos);
        let typ = &b[pos + 4..pos + 8];
        match typ {
            b"moov" => moov = Some(&b[pos..pos + avail]),
            b"moof" => {
                if avail < size {
                    break; // partial moof — can't parse
                }
                pending = Some(moofs.len());
                moofs.push((pos as u64, avail as u64, 0, 0));
            }
            b"mdat" => {
                if let Some(i) = pending.take() {
                    moofs[i].2 = (pos + hlen) as u64;
                    moofs[i].3 = (pos + avail) as u64;
                }
                if avail < size {
                    break;
                }
            }
            _ => {
                if avail < size {
                    break;
                }
            }
        }
        pos += size;
    }
    let moov = moov.ok_or("no moov box — not a fragmented mp4")?;
    if moofs.is_empty() {
        return Err("not a fragmented mp4 (no moof boxes found)".into());
    }
    let moov_src = parse_moov(moov)?;
    let trak_of_id: BTreeMap<u32, usize> = moov_src
        .traks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.track_id, i))
        .collect();

    // ---- moof parse → per-track accumulation ------------------------
    let mut scans: Vec<Fmp4TrackScan> = moov_src
        .traks
        .iter()
        .map(|t| Fmp4TrackScan {
            track_id: t.track_id,
            timescale: t.timescale,
            is_audio: trak_is_audio(t),
            samples: 0,
            first_ts: 0,
            last_end_ts: 0,
            monotonic: true,
        })
        .collect();
    // Decode time accumulates per track; a traf's tfdt overrides it.
    let mut dts = vec![0i64; scans.len()];
    let mut prev_pts = vec![i64::MIN; scans.len()];
    'moofs: for (moof_off, moof_len, avail_start, avail_end) in &moofs {
        let moof = &b[*moof_off as usize..(*moof_off + *moof_len) as usize];
        for (t, off, size) in child_boxes(&moof[8..]) {
            if t != fourcc(b"traf") {
                continue;
            }
            let traf = match parse_traf(
                &moof[8 + off..8 + off + size],
                *moof_off,
                *avail_start,
                *avail_end,
            ) {
                Ok(x) => x,
                Err(_) => break 'moofs, // unparseable moof — stream ends
            };
            let Some(&ti) = trak_of_id.get(&traf.track_id) else {
                continue;
            };
            if let Some(base) = traf.tfdt {
                dts[ti] = base as i64;
            }
            for run in &traf.runs {
                for s in &run.samples {
                    let pts = dts[ti] + s.cto;
                    if pts < prev_pts[ti] {
                        scans[ti].monotonic = false;
                    }
                    prev_pts[ti] = pts;
                    if scans[ti].samples == 0 {
                        scans[ti].first_ts = pts;
                    }
                    scans[ti].samples += 1;
                    scans[ti].last_end_ts = pts + s.dur as i64;
                    dts[ti] += s.dur as i64;
                }
            }
            if traf.dropped > 0 {
                break 'moofs; // crash tail — the rest never hit disk
            }
        }
    }
    Ok(scans)
}

/// Remux `input` (fragmented MP4) into `output` (regular MP4).
///
/// Stream-friendly: only moov + moof boxes are loaded; sample payloads
/// move through buffered copies. A truncated tail is dropped cleanly.
/// Errors when the file is not a fragmented mp4 (no moof found).
pub fn remux_fmp4_to_mp4(input: &Path, output: &Path) -> Result<RemuxStats, String> {
    let Fmp4Index {
        moov_src,
        frags,
        fragments: frag_total,
        truncated_tail,
        prelude_end,
        input_bytes: file_len,
    } = index_fmp4(input)?;
    let f = File::open(input).map_err(|e| format!("open {}: {e}", input.display()))?;
    let mut r = BufReader::with_capacity(IO_BUF, f);

    // ---- pass 3: assign output offsets -------------------------------
    // Chunk data lands in write order: fragment order, traf order —
    // each track's samples stay in decode order (MP4 requires decode-
    // ordered chunks; the original interleaving is preserved).
    // Offsets are recorded relative to the mdat payload start because
    // that position depends on the regenerated moov's length, which
    // itself embeds the offsets — resolved by building moov twice
    // (identical length; only co64 values differ).
    let mut trak_samples: Vec<Vec<&SampleIx>> = moov_src.traks.iter().map(|_| Vec::new()).collect();
    let mut trak_rel: Vec<Vec<u64>> = moov_src.traks.iter().map(|_| Vec::new()).collect();
    let mut rel = 0u64;
    for frag in &frags {
        for traf in &frag.trafs {
            for run in &traf.runs {
                for s in &run.samples {
                    trak_samples[traf.trak].push(s);
                    trak_rel[traf.trak].push(rel);
                    rel += s.size as u64;
                }
            }
        }
    }
    if trak_samples.iter().all(|v| v.is_empty()) {
        return Err("no usable samples survived (file truncated at first fragment)".into());
    }
    let mdat_payload_len = rel;
    let mdat_hlen: u64 = if mdat_payload_len + 8 > u32::MAX as u64 {
        16
    } else {
        8
    };

    // Size probe: moov length is a function of table shapes only —
    // co64 values shift by `base` without changing the box size.
    let moov_len = build_moov(&moov_src, &trak_samples, &trak_rel, 0)?.len() as u64;
    let base = prelude_end + moov_len + mdat_hlen;
    let moov_out = build_moov(&moov_src, &trak_samples, &trak_rel, base)?;
    debug_assert_eq!(moov_out.len() as u64, moov_len);

    // ---- pass 4: write -----------------------------------------------
    let out_f = File::create(output).map_err(|e| format!("create {}: {e}", output.display()))?;
    let mut w = BufWriter::with_capacity(IO_BUF, out_f);

    // Prelude (ftyp + uuid + pdin — everything before moov), verbatim.
    r.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    std::io::copy(&mut r.by_ref().take(prelude_end), &mut w)
        .map_err(|e| format!("write prelude: {e}"))?;

    w.write_all(&moov_out)
        .map_err(|e| format!("write moov: {e}"))?;

    if mdat_hlen == 16 {
        w.write_all(&1u32.to_be_bytes())
            .map_err(|e| e.to_string())?;
        w.write_all(b"mdat").map_err(|e| e.to_string())?;
        w.write_all(&(mdat_payload_len + 16).to_be_bytes())
            .map_err(|e| e.to_string())?;
    } else {
        w.write_all(&((mdat_payload_len + 8) as u32).to_be_bytes())
            .map_err(|e| e.to_string())?;
        w.write_all(b"mdat").map_err(|e| e.to_string())?;
    }

    // Sample payload: contiguous run copies in layout order.
    for frag in &frags {
        for traf in &frag.trafs {
            for run in &traf.runs {
                let src = run.samples[0].src_off;
                let len: u64 = run.samples.iter().map(|s| s.size as u64).sum();
                r.seek(SeekFrom::Start(src)).map_err(|e| e.to_string())?;
                let copied = std::io::copy(&mut r.by_ref().take(len), &mut w)
                    .map_err(|e| format!("copy sample run @{src:#x}: {e}"))?;
                if copied != len {
                    return Err(format!("short copy @{src:#x}: got {copied} of {len} bytes"));
                }
            }
        }
    }
    w.flush().map_err(|e| format!("flush: {e}"))?;
    let output_bytes = prelude_end + moov_len + mdat_hlen + mdat_payload_len;

    let mut tracks = Vec::with_capacity(moov_src.traks.len());
    for (i, t) in moov_src.traks.iter().enumerate() {
        let media_dur: u64 = trak_samples[i].iter().map(|s| s.dur as u64).sum();
        let dropped: u64 = frags
            .iter()
            .flat_map(|f| f.trafs.iter())
            .filter(|x| x.trak == i)
            .map(|x| x.dropped)
            .sum();
        tracks.push(TrackRemuxStat {
            track_id: t.track_id,
            timescale: t.timescale,
            samples: trak_samples[i].len() as u64,
            keyframes: trak_samples[i].iter().filter(|s| s.sync).count() as u64,
            dropped,
            duration_ms: media_dur * 1000 / t.timescale as u64,
        });
    }
    let duration_ms = tracks.iter().map(|t| t.duration_ms).max().unwrap_or(0);

    Ok(RemuxStats {
        input_bytes: file_len,
        output_bytes,
        fragments: frag_total,
        fragments_kept: frags.iter().filter(|f| f.kept_any).count() as u32,
        truncated_tail,
        tracks,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    //! Killed-process repair: a dropped (never Finalize()'d) fMP4 sink
    //! leaves a `.part`-style file; remux must turn it into a regular
    //! mp4 that passes the full MF read-back validation.
    use super::*;
    use crate::sink::{Sink, SinkConfig};
    use crate::validate::{read_decoded_frames, validate_mp4};
    use std::path::PathBuf;

    fn test_path(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn remux_killed_fmp4_produces_regular_mp4() {
        crate::mf_startup().unwrap();
        let src = test_path("fmp4_remux_src.mp4");
        let dst = test_path("fmp4_remux_dst.mp4");
        let (w, h, fps) = (160u32, 120u32, 30u32);
        {
            let mut sink = Sink::new(
                &src,
                &SinkConfig {
                    width: w,
                    height: h,
                    fps,
                    bitrate: 1_000_000,
                    hw: false,
                    dxgi_manager: None,
                    dxgi_input: false,
                    audio: None,
                    fmp4: true,
                    diag: None,
                },
            )
            .unwrap();
            let frame_dur = 10_000_000i64 / fps as i64;
            let frame: Vec<u8> = vec![64u8, 64, 200, 255]
                .into_iter()
                .cycle()
                .take((w * h * 4) as usize)
                .collect();
            for i in 0..90 {
                sink.write(&frame, i as i64 * frame_dur, frame_dur).unwrap();
            }
            drop(sink); // NO finish() — the kill signature
        }
        // The sink's writer thread commits bytes asynchronously — wait
        // until the moov has actually landed on disk (same race the
        // fmp4_survives_unfinalized_drop test tolerates).
        for _ in 0..150 {
            let bytes = std::fs::read(&src).unwrap_or_default();
            if bytes.windows(4).any(|w| w == b"moov") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        let st = remux_fmp4_to_mp4(&src, &dst).unwrap();
        assert!(st.fragments >= 1, "expected ≥1 fragment: {st:?}");
        assert_eq!(st.tracks.len(), 1);
        assert!(st.tracks[0].samples > 0);
        assert!(st.output_bytes > 0 && st.output_bytes < st.input_bytes + 64 * 1024 * 1024);

        // The remuxed file must pass the REAL validation path and
        // decode actual frames.
        let v = validate_mp4(&dst, true);
        assert!(v.ok, "remuxed mp4 failed validation: {:?}", v.error);
        assert!(v.video_samples > 0);
        assert!(v.duration_s > 0.0);
        let frames = read_decoded_frames(&dst, 8).unwrap();
        assert!(!frames.is_empty(), "remuxed mp4 decodes no frames");
        // Decoder output has stride padding — just require real pixels.
        assert!(frames[0].pixels > 0);

        // A regular mp4 has no moof left.
        let v2 = remux_fmp4_to_mp4(&dst, &test_path("fmp4_remux_dst2.mp4"));
        assert!(v2.is_err(), "remuxed output should not be fragmented");

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
    }
}

//! Output validation — open the produced mp4 with IMFSourceReader and
//! read it back: container duration, video media type, and a read pass
//! counting compressed frames. Proves the file is a parseable mp4, not
//! just >1KB.

use std::path::Path;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToUInt64;

pub struct Mp4Validation {
    pub ok: bool,
    /// MF_PD_DURATION → seconds.
    pub duration_s: f64,
    /// Compressed video samples read back from the file.
    pub video_samples: u32,
    pub w: u32,
    pub h: u32,
    pub fps_num: u32,
    /// True when every read-back sample timestamp is non-decreasing.
    pub ts_monotonic: bool,
    /// First sample timestamp, 100ns units (should be ~0).
    pub first_ts_100ns: i64,
    /// End time of the last sample (ts + duration), 100ns — the real
    /// timeline coverage; may differ from the container duration.
    pub last_sample_end_100ns: i64,
    /// Samples violating monotonic ordering.
    pub ts_violations: u32,
    /// F2: audio stream presence/readback evidence.
    pub has_audio: bool,
    pub audio_samples: u32,
    pub audio_first_ts_100ns: i64,
    pub audio_last_sample_end_100ns: i64,
    pub audio_ts_monotonic: bool,
    pub error: Option<String>,
}

fn unpack_u64(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

fn ticks_to_100ns(v: i64, timescale: u32) -> i64 {
    ((v as i128 * 10_000_000) / timescale.max(1) as i128).clamp(i64::MIN as i128, i64::MAX as i128)
        as i64
}

pub fn validate_mp4(path: &Path, count_samples: bool) -> Mp4Validation {
    let mut out = Mp4Validation {
        ok: false,
        duration_s: 0.0,
        video_samples: 0,
        w: 0,
        h: 0,
        fps_num: 0,
        ts_monotonic: true,
        first_ts_100ns: 0,
        last_sample_end_100ns: 0,
        ts_violations: 0,
        has_audio: false,
        audio_samples: 0,
        audio_first_ts_100ns: 0,
        audio_last_sample_end_100ns: 0,
        audio_ts_monotonic: true,
        error: None,
    };
    let r = (|| -> Result<(), String> {
        unsafe {
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let reader = MFCreateSourceReaderFromURL(windows::core::PCWSTR(wide.as_ptr()), None)
                .map_err(|e| format!("SourceReader: {e}"))?;

            // MF_PD_DURATION lives in the finalized moov — a KILLED
            // fMP4 (moov written up-front, no trailer) legitimately
            // lacks it (MF_E_ATTRIBUTENOTFOUND). Not fatal: the
            // sample pass below still proves the file plays, and
            // duration_s falls back to the last sample's coverage.
            if let Ok(pv) = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            {
                let dur = PropVariantToUInt64(&pv).map_err(|e| format!("PropVariant: {e}"))?;
                out.duration_s = dur as f64 / 10_000_000.0;
            }

            let mt = reader
                .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
                .map_err(|e| format!("NativeMediaType: {e}"))?;
            let (w, h) = unpack_u64(mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
            let (fps, _fd) = unpack_u64(mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0));
            out.w = w;
            out.h = h;
            out.fps_num = fps;

            if count_samples {
                // Fast path: our recordings are fragmented mp4 — the
                // remuxer's moof index yields the same sample counts and
                // timestamp extents by reading only box metadata (O(kB),
                // not O(file)); a multi-GB finalize validates in ~ms
                // instead of a full MF read-back. Falls back to the MF
                // sample pass for regular mp4 or parse failures.
                if let Ok(tracks) = crate::remux::scan_fmp4(path) {
                    if let Some(t) = tracks.iter().find(|t| !t.is_audio) {
                        out.video_samples = u32::try_from(t.samples).unwrap_or(u32::MAX);
                        out.first_ts_100ns = ticks_to_100ns(t.first_ts, t.timescale);
                        out.last_sample_end_100ns = ticks_to_100ns(t.last_end_ts, t.timescale);
                        out.ts_monotonic = t.monotonic;
                        out.ts_violations = if t.monotonic { 0 } else { 1 };
                    }
                    if let Some(t) = tracks.iter().find(|t| t.is_audio) {
                        out.has_audio = true;
                        out.audio_samples = u32::try_from(t.samples).unwrap_or(u32::MAX);
                        out.audio_first_ts_100ns = ticks_to_100ns(t.first_ts, t.timescale);
                        out.audio_last_sample_end_100ns =
                            ticks_to_100ns(t.last_end_ts, t.timescale);
                        out.audio_ts_monotonic = t.monotonic;
                    }
                    return Ok(());
                }

                let mut prev_ts: Option<i64> = None;
                loop {
                    let mut flags = 0u32;
                    let mut sample: Option<IMFSample> = None;
                    reader
                        .ReadSample(
                            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                            0,
                            None,
                            Some(&mut flags),
                            None,
                            Some(&mut sample),
                        )
                        .map_err(|e| format!("ReadSample: {e}"))?;
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        break;
                    }
                    if let Some(s) = sample {
                        out.video_samples += 1;
                        let ts = s.GetSampleTime().unwrap_or(0);
                        let sd = s.GetSampleDuration().unwrap_or(0);
                        if out.video_samples == 1 {
                            out.first_ts_100ns = ts;
                        }
                        if let Some(p) = prev_ts {
                            if ts < p {
                                out.ts_monotonic = false;
                                out.ts_violations += 1;
                            }
                        }
                        prev_ts = Some(ts);
                        out.last_sample_end_100ns = ts + sd;
                    }
                }

                // F2: audio stream readback — absence is data, not a
                // validation failure (video-only recordings are legal).
                if reader
                    .GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0)
                    .is_ok()
                {
                    out.has_audio = true;
                    let mut prev_ts: Option<i64> = None;
                    loop {
                        let mut flags = 0u32;
                        let mut sample: Option<IMFSample> = None;
                        reader
                            .ReadSample(
                                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                                0,
                                None,
                                Some(&mut flags),
                                None,
                                Some(&mut sample),
                            )
                            .map_err(|e| format!("ReadSample audio: {e}"))?;
                        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                            break;
                        }
                        if let Some(s) = sample {
                            out.audio_samples += 1;
                            let ts = s.GetSampleTime().unwrap_or(0);
                            let sd = s.GetSampleDuration().unwrap_or(0);
                            if out.audio_samples == 1 {
                                out.audio_first_ts_100ns = ts;
                            }
                            if let Some(p) = prev_ts {
                                if ts < p {
                                    out.audio_ts_monotonic = false;
                                }
                            }
                            prev_ts = Some(ts);
                            out.audio_last_sample_end_100ns = ts + sd;
                        }
                    }
                }
            }
            Ok(())
        }
    })();
    match r {
        Ok(()) => {
            // Killed-file fallback: no PD duration → use the sample
            // timeline coverage we actually read back.
            if out.duration_s <= 0.0 && out.last_sample_end_100ns > 0 {
                out.duration_s = out.last_sample_end_100ns as f64 / 10_000_000.0;
            }
            out.ok = out.duration_s > 0.0
                && (!count_samples || (out.video_samples > 0 && out.ts_monotonic));
            if !out.ok {
                out.error = Some(if !out.ts_monotonic {
                    format!(
                        "non-monotonic sample timestamps ({} violations)",
                        out.ts_violations
                    )
                } else {
                    "duration/samples empty".into()
                });
            }
        }
        Err(e) => out.error = Some(e),
    }
    out
}

/// One decoded video frame: timestamp, duration and mean Y/U/V channel
/// values (NV12 decode output — Y plane then interleaved UV).
pub struct DecodedFrame {
    pub ts_100ns: i64,
    pub dur_100ns: i64,
    pub mean_y: f64,
    pub mean_u: f64,
    pub mean_v: f64,
    /// Pixels in the Y plane.
    pub pixels: u64,
}

/// Decode-pass readback: re-open the file with the video stream
/// negotiated to RGB32 so `ReadSample` returns uncompressed frames —
/// deterministic decoded-frame evidence (count, timestamps, pixels),
/// unlike the compressed-sample pass in `validate_mp4`.
pub fn read_decoded_frames(path: &Path, max_frames: usize) -> Result<Vec<DecodedFrame>, String> {
    read_decoded_frames_at(path, 0, max_frames)
}

/// `read_decoded_frames` starting at `seek_100ns` (0 = file start) —
/// lets repair verification sample the beginning/middle/end without
/// decoding the whole stream.
pub fn read_decoded_frames_at(
    path: &Path,
    seek_100ns: i64,
    max_frames: usize,
) -> Result<Vec<DecodedFrame>, String> {
    unsafe {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let reader = MFCreateSourceReaderFromURL(windows::core::PCWSTR(wide.as_ptr()), None)
            .map_err(|e| format!("SourceReader: {e}"))?;
        // Ask for decoded NV12 output — the H.264 decoder's canonical
        // output format (RGB32 was rejected by the source reader).
        let mt = MFCreateMediaType().map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| e.to_string())?;
        reader
            .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &mt)
            .map_err(|e| format!("SetCurrentMediaType NV12: {e}"))?;

        if seek_100ns > 0 {
            // VT_I8 PROPVARIANT holding the 100ns seek position.
            let mut pv = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
            let inner = &mut *pv.Anonymous.Anonymous;
            inner.vt = windows::Win32::System::Variant::VT_I8;
            inner.Anonymous.hVal = seek_100ns;
            // NB: a NULL guidTimeFormat ACCESS-VIOLATES inside MF —
            // GUID_NULL (zeroed) is the required "100 ns units" value.
            reader
                .SetCurrentPosition(&windows::core::GUID::zeroed(), &pv)
                .map_err(|e| format!("SetCurrentPosition: {e}"))?;
        }

        let mut out = Vec::new();
        loop {
            if out.len() >= max_frames {
                break;
            }
            let mut flags = 0u32;
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    None,
                    Some(&mut sample),
                )
                .map_err(|e| format!("ReadSample: {e}"))?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
            let Some(s) = sample else { continue };
            let buf = s.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut len))
                .map_err(|e| e.to_string())?;
            let data = std::slice::from_raw_parts(ptr as *const u8, len as usize);
            // NV12: Y plane (2/3 of bytes) then interleaved UV (1/3).
            let split = (len as usize) * 2 / 3;
            let y_plane = &data[..split];
            let uv_plane = &data[split..];
            let y: u64 = y_plane.iter().map(|&v| v as u64).sum();
            let mut u_acc = 0u64;
            let mut v_acc = 0u64;
            let mut uv_n = 0u64;
            for pair in uv_plane.as_chunks::<2>().0 {
                u_acc += pair[0] as u64;
                v_acc += pair[1] as u64;
                uv_n += 1;
            }
            buf.Unlock().ok();
            let ny = (y_plane.len().max(1)) as f64;
            let nu = (uv_n.max(1)) as f64;
            out.push(DecodedFrame {
                ts_100ns: s.GetSampleTime().unwrap_or(0),
                dur_100ns: s.GetSampleDuration().unwrap_or(0),
                mean_y: y as f64 / ny,
                mean_u: u_acc as f64 / nu,
                mean_v: v_acc as f64 / nu,
                pixels: y_plane.len() as u64,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    //! Deterministic decoded-frame regression (D6.1): synthetic frames
    //! through the REAL Sink → mp4 → decode → compare. No screen content
    //! involved — input pixels are fully controlled.
    use super::*;
    use crate::sink::{Sink, SinkConfig};
    use std::path::PathBuf;

    fn test_path(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&p);
        p
    }

    /// Write N solid-color frames with real timestamps; the decode pass
    /// must return exactly N frames, monotonic, each ≈ its input color
    /// (H.264 chroma subsampling shifts colors — tolerance applies).
    #[test]
    fn decoded_frames_match_written_frames() {
        crate::mf_startup().unwrap();
        let path = test_path("d6_decode_match.mp4");
        let (w, h, fps) = (160u32, 120u32, 10u32);
        // BGRA solid colors chosen to survive BT.601 chroma quantization.
        let colors: [[u8; 4]; 5] = [
            [255, 0, 0, 255],     // blue
            [0, 255, 0, 255],     // green
            [0, 0, 255, 255],     // red
            [0, 0, 0, 255],       // black
            [255, 255, 255, 255], // white
        ];
        {
            let mut sink = Sink::new(
                &path,
                &SinkConfig {
                    width: w,
                    height: h,
                    fps,
                    bitrate: 2_000_000,
                    hw: false,
                    dxgi_manager: None,
                    dxgi_input: false,
                    audio: None,
                    fmp4: false,
                    diag: None,
                },
            )
            .unwrap();
            let frame_dur = 10_000_000i64 / fps as i64;
            for (i, c) in colors.iter().enumerate() {
                let frame: Vec<u8> = (0..(w * h * 4) as usize).map(|p| c[p % 4]).collect();
                sink.write(&frame, i as i64 * frame_dur, frame_dur).unwrap();
            }
            let st = sink.finish().unwrap();
            assert_eq!(st.samples_in, colors.len() as u64);
        }
        let v = validate_mp4(&path, true);
        assert!(v.ok, "validation: {:?}", v.error);
        let frames = read_decoded_frames(&path, 16).unwrap();
        assert_eq!(
            frames.len(),
            colors.len(),
            "decoded sample count must equal written count"
        );
        // Expected values in NV12 space (BT.601 studio-swing — same
        // matrix the GPU compositor's to_nv12 pass uses).
        let to_yuv = |c: [u8; 4]| -> (f64, f64, f64) {
            let (b, g, r) = (c[0] as f64, c[1] as f64, c[2] as f64);
            (
                16.0 + (65.481 * r + 128.553 * g + 24.966 * b) / 255.0,
                128.0 + (-37.797 * r - 74.203 * g + 112.0 * b) / 255.0,
                128.0 + (112.0 * r - 93.786 * g - 18.214 * b) / 255.0,
            )
        };
        let mut prev = -1i64;
        for (i, (f, c)) in frames.iter().zip(colors.iter()).enumerate() {
            assert!(f.ts_100ns >= prev, "non-monotonic ts at {i}");
            prev = f.ts_100ns;
            let (ey, eu, ev) = to_yuv(*c);
            let dy = (f.mean_y - ey).abs();
            let du = (f.mean_u - eu).abs();
            let dv = (f.mean_v - ev).abs();
            assert!(
                dy <= 24.0 && du <= 24.0 && dv <= 24.0,
                "frame {i}: decoded YUV ({:.0},{:.0},{:.0}) vs expected ({:.0},{:.0},{:.0})",
                f.mean_y,
                f.mean_u,
                f.mean_v,
                ey,
                eu,
                ev
            );
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Crash-safety (P0): an fMP4 sink DROPPED mid-stream — never
    /// Finalize()'d, the killed-process signature — must still leave
    /// a readable file on disk, because moov + every completed moof
    /// fragment are committed as samples flow. This is the property
    /// that makes a `.part.mp4` salvaged by rename alone.
    #[test]
    fn fmp4_survives_unfinalized_drop() {
        crate::mf_startup().unwrap();
        let path = test_path("fmp4_killed.mp4");
        let (w, h, fps) = (160u32, 120u32, 30u32);
        {
            let mut sink = Sink::new(
                &path,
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
            assert_eq!(sink.stats.container, "fmp4");
            let frame_dur = 10_000_000i64 / fps as i64;
            let frame: Vec<u8> = vec![64u8, 64, 200, 255]
                .into_iter()
                .cycle()
                .take((w * h * 4) as usize)
                .collect();
            // ~3 s — past at least one fragment boundary.
            for i in 0..90 {
                sink.write(&frame, i as i64 * frame_dur, frame_dur).unwrap();
            }
            drop(sink); // NO finish() — the kill signature
        }
        // Container-level check: moov must be present in the head.
        let head = std::fs::read(&path).unwrap();
        let found_moov = head.windows(4).any(|w| w == b"moov");
        assert!(found_moov, "killed fmp4 must carry moov before finalize");
        // And the source reader must be able to play it back.
        let v = validate_mp4(&path, true);
        assert!(
            v.ok && v.video_samples > 0,
            "killed fmp4 must read back: {:?}",
            v.error
        );
        let _ = std::fs::remove_file(&path);
    }
}

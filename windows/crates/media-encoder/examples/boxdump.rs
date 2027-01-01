//! Debug: write a dropped-fMP4 like the remux test, then dump top-level
//! boxes to see what the walk sees.
use media_encoder::sink::{Sink, SinkConfig};
use std::path::PathBuf;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}
fn be64(b: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(b[o..o + 8].try_into().unwrap())
}

fn main() {
    media_encoder::mf_startup().unwrap();
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("boxdump_src.mp4"));
    let _ = std::fs::remove_file(&path);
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
        let frame_dur = 10_000_000i64 / fps as i64;
        let frame: Vec<u8> = vec![64u8, 64, 200, 255]
            .into_iter()
            .cycle()
            .take((w * h * 4) as usize)
            .collect();
        for i in 0..90 {
            sink.write(&frame, i as i64 * frame_dur, frame_dur).unwrap();
        }
        drop(sink);
    }
    for _ in 0..150 {
        let bytes = std::fs::read(&path).unwrap_or_default();
        if bytes.windows(4).any(|w| w == b"moov") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let b = std::fs::read(&path).unwrap();
    println!("file {} bytes", b.len());
    let mut pos = 0usize;
    while pos + 8 <= b.len() {
        let size32 = be32(&b, pos);
        let (size, hlen) = match size32 {
            0 => (b.len() - pos, 8usize),
            1 => (be64(&b, pos + 8) as usize, 16),
            s => (s as usize, 8),
        };
        println!(
            "  @{pos:#x} type={} size={size} hlen={hlen} avail={}",
            String::from_utf8_lossy(&b[pos + 4..pos + 8]),
            size.min(b.len() - pos)
        );
        if size < hlen || size == 0 {
            break;
        }
        pos += size;
        if pos >= b.len() {
            break;
        }
    }
}

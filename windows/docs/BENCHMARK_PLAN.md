# Benchmark Plan — SCO V3

## Levels

1. **Microbenchmark** — một thành phần độc lập (encoder, capture grab).
   Dùng cho Phase-0 capability verification.
2. **Pipeline benchmark** — capture → composite → encode → finalize,
   đo trên pipeline giống engine thật.
3. **Real application recording test** — app đầy đủ, UI + session engine.

Không suy diễn pipeline performance từ microbenchmark.

## Required metrics (per run)

| Metric | Cách đo |
|---|---|
| Frame source | ghi rõ: synthetic / GDI grab / WGC real screen |
| Content variability | % pixel đổi mỗi frame |
| Input pixel format | BGRA32 top-down/bottom-up, stride |
| Color conversion cost | ms/frame hoặc "none" |
| GPU readback cost | ms/frame hoặc "n/a" |
| Encoder init time | SinkWriter create + SetInputMediaType + BeginWriting |
| WriteSample timing | tổng + avg + max ms/frame |
| Flush/finalize timing | Finalize() wall time |
| Total completion time | init → last finalize |
| Frames in/out | pushed vs written |
| Output duration | seconds of mp4 produced |
| CPU usage | GetProcessTimes delta / elapsed / logical cores |
| GPU Video Encode usage | PDH `GPU Engine ... video encode` nếu đo được, else n/a |
| RAM peak | PeakWorkingSetSize |
| Actual encoder used | IMFSinkWriterEx::GetTransformForStream →
MFT_FRIENDLY_NAME_Attribute |

Không dùng enqueue throughput thay cho completed throughput — mọi con số
phải đến sau khi frame thực sự được encode (Finalize thành công + file hợp lệ).

Verify SW encode: phải xác nhận MFT thực tế là software
(`H264 Encoder MFT` / không có `MFT_ENUM_FLAG_HARDWARE`), không chỉ dựa
vào `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS=0`.

## Reproducible workloads (D6.2 baseline)

WGC is event-driven — capture fps follows on-screen change rate, so
benchmarks must pin the workload:

| Workload | Command | Arrival rate |
|---|---|---|
| static | idle desktop | ~0–2fps (cursor/taskbar only) |
| dynamic-small | `spike-win32.exe --animate --tiny` (120x90 repaint @~60fps) | ~30–60fps |
| dynamic-large | `spike-win32.exe --animate` (800x480) | ~30–60fps, more pixels changed per arrival |

Rules: state which workload was used; one benchmark at a time (no
parallel runs — they contend on the iGPU); CSV via `--csv` for
time-series. The animated window repaints a cycling background + a
sweeping box every ~16ms, so every WM_PAINT produces a frame arrival —
a deterministic change-rate generator, though WGC arrival grouping is
compositor-scheduled (not guaranteed per-repaint).

Memory accounting fields (D6.2): `gpu_mem local_peak_mb` = real
driver-side usage via IDXGIAdapter3::QueryVideoMemoryInfo (1s cadence);
`shared_peak_mb` = non-local; `app_pools cpu/gpu MB` = app-owned pool
bytes (capture frame pool + output pool + GPU texture pools). These are
reported alongside ws/private so application vs driver allocations are
distinguished.

## Artifacts

- Mỗi run ghi `benchmarks/hwprobe-<timestamp>.txt` (raw metrics).
- Matrix tổng hợp trong `docs/HARDWARE_COMPATIBILITY.md`.
- Artifact mp4 xoá sau khi verify size + duration hợp lệ.

## Phase-0 matrix (per machine)

- 960×540 @ 15fps · 30 frames — hw + sw
- 1280×720 @ 20fps · 40 frames — hw + sw
- 1280×720 @ 30fps · 60 frames — hw + sw
- 1920×1080 @ 30fps · 60 frames — hw + sw
- GDI grab ms/frame (primary screen, 5 iters)
- (D6) E2E: real WGC screen → composite → encode, 10s

## Methodology findings (D4, 2025-12-09)

- **Muxer slot padding**: WriteSample timestamps are capture-slot based;
  dropped slots produce padded output samples so mp4_samples ==
  slots attempted, durations stay wall-correct. Verify with
  `mp4_samples` vs `frames_written` delta, not assumed CFR.
- **capture_ms is BitBlt wall time** — the pipeline capture loop is
  paced, so grab time > slot interval degrades to grab-bound fps
  (observed: 720p20 effective ~19fps on 1080p GDI ~52ms).
- **Debug ≠ evidence**: compositor avg 75ms debug vs 8.8ms release.
  All benchmark artifacts must come from `--release`.
- **Real-desktop runs report the live MFT** via GetTransformForStream;
  SW identity confirmed by hw-flag=false even when CLSID is wrapped.
- GPU Video Encode PDH: still pending (KNOWN_ISSUES #6).

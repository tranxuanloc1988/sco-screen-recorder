# Performance Policy — Adaptive Performance Controller

## Monitored signals (during recording)

CPU usage · GPU usage · available RAM · encoder latency · queue depth ·
dropped frames · disk write latency · audio/video drift.

## Overload ladder (apply in order)

1. Giảm preview FPS → tắt preview.
2. Giảm UI refresh rate.
3. Giảm camera FPS.
4. Giảm hiệu ứng không thiết yếu (mouse FX quality, preview overlays).
5. Điều tiết frame capture — drop frame nhưng GIỮ timestamp + audio sync.
6. Cảnh báo user nếu config vượt phần cứng.

## Hard rules

- KHÔNG đổi resolution hoặc encoder giữa phiên quay MP4 nếu chưa có cơ
  chế kiểm chứng.
- KHÔNG làm mất audio hoặc phá vỡ timestamps khi giảm tải.
- Bảo vệ file đang ghi > duy trì preview đẹp.
- Mọi thay đổi adaptive phải log + hiện trong diagnostics (no silent).

## Idle discipline

- Preview pause khi minimize.
- UI repaint event-driven only.
- Không busy-wait loop; sleep/blocking waits.
- Không background polling khi không cần.
- Deterministic cleanup; no unbounded memory growth.

## Measured baselines (D4 release, i7-8700 — Tier-2)

| Path | p50 | p99 |
|---|---|---|
| GDI grab 1080p | ~48ms | ~74ms |
| CPU downscale 1080p→960x540 | 8ms | 15ms |
| CPU downscale 1080p→720 | 13ms | 42ms |
| WriteSample SW 720p | 1ms | 5ms |
| Encoder init (SW) | ~140-290ms | |
| Finalize (SW, 15s file) | ~93-1200ms | |
| Process WS during 720p20 | ~108MB avg / 155MB pk under stress | |

Budget check 540p15 (66ms slot): capture ~48 + composite ~9 ≈ 57ms —
fits; 720p20 (50ms slot) is capture-bound by design of the GDI path.

## Measured baselines (D5 iGPU path, WGC+D3D11+QSV readback, Machine A)

Dynamic workload = spike-win32 --animate window repainting at ~60fps;
static desktop numbers noted separately.

| Path | p50 | p99 |
|---|---|---|
| WGC grab 720p20 dyn | ~0ms (slot-paced) | — |
| GPU composite (letterbox) 1080p | 0ms | 4ms |
| NV12 convert (2-pass) | <1ms | — |
| GPU→CPU readback 720p | 6ms | 11ms |
| GPU→CPU readback 1080p | 12ms | 20ms |
| QSV WriteSample 720p30 | 8ms | 14ms |
| QSV WriteSample 1080p30 | 17ms | 35ms |
| QSV WriteSample 1440p30 | 30ms | 59ms |
| QSV WriteSample 4K30 | 97ms | 163ms |

Budget check 1080p30 (33ms slot): readback ~12 + encode ~17 ≈ 29ms —
fits with little headroom (queue drops appear in bursts → DEGRADED
label is honest). 1440p30 is at budget, 4K30 exceeds it: on UHD 630
via the sink-writer path the practical ceiling is ~1080p30-60.

Resource footprints (dynamic 15s runs): 720p20 ws ~170-190MB, 1080p30
ws ~230-350MB, 1440p ~460MB, 4K ~1.2GB peak — RAM≤150MB target is only
met below 1080p on this path; the readback staging adds CPU buffers.

## Current status (Phase 0 closure — FEATURE FIRST)

Implemented now (D6.7 basic controller): bounded capture→encode queue +
bounded pools, `overload_detected` report flag (queue/pool drops, or
encode p99 > frame interval with ≥10 samples), `capture_status`
OK/DEGRADED/CAPTURE-BOUND label, deterministic safe stop. The full
overload ladder above is the policy target — UI-driven stages (preview
FPS, camera FPS, fx quality) apply once GUI/camera features land.
RAM<150MB is no longer a release gate; hard perf budgets resume in a
post-MVP optimization phase (docs/POST_MVP_OPTIMIZATION.md).

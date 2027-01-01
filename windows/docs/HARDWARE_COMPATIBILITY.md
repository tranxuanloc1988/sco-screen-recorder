# Hardware Compatibility Matrix — Phase 0

Measured on real hardware via `hw-probe`
(`cargo run -p hardware-probe --bin hw-probe`).
Methodology: `docs/BENCHMARK_PLAN.md` — real init + WriteSample +
Finalize, per-phase timing, actual MFT identified via
`IMFSinkWriterEx::GetTransformForStream` + CLSID match.

## Machine A — dev box (2025-12-09) — **Tier 2**

| Thành phần | Giá trị |
|---|---|
| CPU | Intel Core i7-8700 @ 3.20GHz — **6 physical / 12 logical** |
| SIMD | SSE2, SSSE3, SSE4.1, SSE4.2, AVX, AVX2 |
| RAM | 20,254 MB total |
| GPU | Intel UHD Graphics 630 (**integrated, HW encoder present**) + WARP |
| D3D11 | 0xb000 (11.0) |
| WGC | supported |
| GDI BitBlt | ~37–56 ms/frame |
| Quick probe | ~780 ms (one-time; cached after) |

**Classification: Tier 2 — integrated GPU with hardware encoder. This
machine is NOT evidence for Tier-1 / low-spec acceptance.**

## Encoder inventory (verified via GetTransformForStream)

| Encoder | Verified use |
|---|---|
| Intel® Quick Sync Video H.264 Encoder MFT | **hw** — CLSID matched at idx1 of transform chain |
| H264 Encoder MFT (Microsoft) | **sw** — identified via MF_TRANSFORM_FLAGS (CLSID not exposed — MFT is wrapped) |

## Encode benchmarks (completed-throughput; synthetic BGRA32 top-down
## source, ~64px row mutated/frame, no color conversion, no GPU readback)

| Config | Path | init | WriteSample avg/max | finalize | total | completed-fps | cpu | peak WS | file |
|---|---|---|---|---|---|---|---|---|---|
| 960×540@15 | hw QSV | 366ms | 0.4/1 ms | 190ms | 618ms | 7,500 | 5–9% | 136MB | 122KB/2s |
| 960×540@15 | sw MS | 62–70ms | 1.0/2 ms | 39ms | 165ms | ~1,000–1,670 | 15–27% | 136MB | 7KB/2s |
| 1280×720@20 | hw QSV | ~230ms | 1.3/3 ms | ~280ms | ~640ms | ~770 | 12% | 232MB | 225KB/2s |
| 1280×720@20 | sw MS | ~18ms | 3.3–4.1/7 ms | ~55ms | ~250ms | ~310 | 33–46% | 232MB | 15KB/2s |
| 1280×720@30 | hw QSV | ~340ms | 1.3/4 ms | ~360ms | ~860ms | ~630–870 | 13% | 316MB | 337KB/2s |
| 1280×720@30 | sw MS | ~18ms | 3.5–4.2/12 ms | ~55ms | ~340ms | ~240–320 | 26% | 316MB | 22KB/2s |
| 1920×1080@30 | hw QSV | ~240–510ms | 0.9–4.1/12 ms | ~470ms | ~1000ms | ~246 | 13–21% | 508MB | 759KB/2s |
| 1920×1080@30 | sw MS | ~21ms | 8.5/13 ms | ~25–80ms | ~600ms | ~113–118 | 51% | 508MB | 32KB/2s |

GPU Video Encode usage: not measured (PDH pending, tracked in
BENCHMARK_PLAN).

Raw artifacts: `benchmarks/hwprobe-20261209-125008.txt`,
`benchmarks/gui-spike-20261209-125635.txt`.

## D5 iGPU pipeline results (2026-12-09, Machine A — wgc+d3d11+hwmft)

Real recordings, dynamic workload (animated window ≈30-60fps arrivals):

| Profile | duration err | actual capture | encode p50 | cpu avg | ws peak | verdict |
|---|---|---|---|---|---|---|
| 720p20 dyn | 0ms | 19.9fps | ~8ms | 3.2% | 189MB | functional+timeline PASS |
| 720p30 dyn | 16ms | 29.7fps | 8ms | 4.8% | 215MB | functional+timeline PASS, DEGRADED (23 queue drops) |
| 1080p30 dyn | 21ms | 29.2fps | 17ms | 8.0% | 361MB | functional+timeline PASS, realtime OK |
| 1080p60 dyn | 34ms | 32.0fps | 19ms | 8.8% | 406MB | arrival-limited, timeline PASS |
| 1440p30 dyn | 34ms | 25.8fps | 30ms | 11.3% | 463MB | encoder-bound, DEGRADED |
| 4K30 dyn | 34ms | 24.5fps | 97ms | 11.2% | 1.2GB | encoder-bound, DEGRADED |

Static desktop: ~0-2fps arrivals (WGC event-driven) — mp4 duration still
covers wall clock via lookahead durations + CFR padding.
Zero-copy: UNSUPPORTED on this QSV (WriteSample E_INVALIDARG on DXGI
surfaces) — P5 uses the readback path with recorded evidence.

**60-min acceptance run** (wgc+d3d11+hwmft 720p30, dynamic workload with
a ~10min static gap): wall 3600.03s → media 3599.99s (err 34ms, gate
PASS), 36,505 encoded, 15 queue drops total, 6,824 superseded arrivals,
encode p50 8ms / readback p50 5ms, cpu 2.2% avg, ws avg 186MB peak
336MB, private peak 404MB, finalize 2.25s, output 1.35GB valid mp4.
**100 start/stop cycles** (720p20, 2s each): 100/100 COMPLETED, 0 ERROR.
Artifacts: `benchmarks/d5/bm_*.txt`, `benchmarks/d5/dyn_*.txt`,
`benchmarks/d5/long_60min.{txt,csv}`, `benchmarks/d5/cycles100.txt`.

## Phase-0 gate status (this machine)

- [x] HW H.264 encode — QSV verified (CLSID-identified)
- [x] SW H.264 encode — MS H264 MFT verified (sw flag), valid mp4
- [x] WGC capture — supported=true (engine impl pending D5)
- [x] GDI grab — 37–56ms/frame
- [ ] GPU compositor — NOT STARTED (D5)
- [x] GUI spike — egui+glow RUNTIME VERIFIED on Tier-2, Tier-1 pending
- [x] Benchmarks 540p/720p/1080p hw+sw

## To add a machine

```
cargo run -p hardware-probe --bin hw-probe -- --out benchmarks/hwprobe-<hostname>.txt
```

Every low-spec acceptance machine needs a row here before release.

## D4 real-pipeline runs (release build, this machine, 2025-12-09)

Real desktop recording: GDI capture 1920x1080 → CPU downscale → SW H.264
MFT → mp4. Artifacts: benchmarks/d4_*.txt + *.mp4 (local).

| Run | Result | cap fps | drops | q_hwm | cap p50/p99 ms | comp p50/p99 | enc p50/p99 | cpu avg/pk | ws pk | mp4 dur |
|---|---|---|---|---|---|---|---|---|---|---|
| 540p15 15s | COMPLETED | 15.0 | 0 | 1 | 46/68 | 8/15 | 1/2 | 4.6/7.8% | 107MB | 15.07s/985KB |
| 720p20 15s | COMPLETED | 18.9* | 0 | 1 | 51/74 | 13/42 | 1/5 | 8.6/11.8% | 129MB | 14.25s/2.2MB |
| 720p20 20s +11 spin thr | COMPLETED | 20.0 | 17 | 4 | 46/59 | 29/126 | 2/23 | 71.8/83.6% | 155MB | 20.10s/3.5MB |
| 540p15 ×100 cycles 1s | 100/100 OK | ~15 | 0 | 1 | 34-58/~75 | 7-15/~25 | 0-1/~3 | ~4% | ~116MB | ~1.07s each |

*720p20 is capture-bound on this box: GDI grab ~52ms ≈ 50ms slot —
no drops, effective ~19fps. 540p15 has full headroom.
Stress run: 17 capture drops under 11-thread CPU saturation — bounded
queue + backpressure worked; muxer padded slots (samples=captured).
GDI handle peak stable 3-4 across all runs incl. 100 cycles — no leak.

> NOTE (D4 review 2026-12-09): the runs above are the PRE-FIX baseline
> (`5cc99a7`, binary sha `268187…6F5968`) — its slot-indexed timestamps
> compressed the timeline under slow capture (15s→14.25s). Post-fix
> numbers live in `benchmarks/postfix-*`; both are kept for comparison.

## Monitor identity (D4 review correction)

- `\\.\DISPLAYn` is **not** a persistent hardware identity — it is an
  enumeration-order name that can rebind on topology/driver/monitor
  changes. GDI `CreateDCW` still uses it (required for the DC), but the
  engine now also captures `device_id` — the monitor interface path
  from `EnumDisplayDevicesW` + `EDD_GET_DEVICE_INTERFACE_NAME`
  (e.g. `\\?\DISPLAY#AUS24DB#…#UID206419#{…}`), a per-unit hardware
  string stable across index reordering.
- A full `MonitorIdentity` redesign (DisplayConfig query, topology
  revalidation, adapter-LUID + target-id matching) is scheduled; the
  current `device_id` is the interim upgrade and is printed in every
  session report and `--list-monitors`.

## D4 failure-path verification

| Case | Result |
|---|---|
| Output dir nonexistent | ERROR at PREPARING, "path not found", clean exit |
| Monitor device missing | ERROR at PREPARING, "monitor not found" |
| SW profile → hw MFT | Hard error (structural check post-first-sample) |
| disk-full at WriteSample (injected `--fault diskfull:N`) | ERROR, `.part.mp4` kept, nothing published |
| disk-full at finalize (injected) | ERROR after drain, `.part.mp4` kept |
| encoder init failure (injected `--fault enc-init`) | ERROR at PREPARING, clean cleanup |
| encoder runtime failure (injected `--fault encode:N`) | ERROR mid-session, `.part.mp4` kept |
| capture failure (injected `--fault capture:N`) | ERROR, counted in `capture_failures` |
| concurrent Session::start | Rejected (SESSION_ACTIVE guard), first session unaffected |
| stop ×3 | Idempotent — COMPLETED, single finalize, valid mp4 |
| stop while queue saturated (stress + stop mid-load) | Drains queue, COMPLETED, gate PASS |

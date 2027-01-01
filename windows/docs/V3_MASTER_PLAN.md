# SCO Screen Recorder V3 — Master Plan

Native Rust desktop screen recorder. Single recording engine, adaptive
backends. Dedicated GPU is optional, never mandatory.

**Product principles**

- Lightweight — phần mềm nhẹ.
- Low-spec friendly — hỗ trợ máy cấu hình thấp.
- Native — không phụ thuộc web runtime.
- Adaptive — tự thích ứng phần cứng.
- Stable — quay và lưu video đáp tin cậy.
- GPU optional — không bắt buộc card đồ họa rời.

Target users: người dùng phổ thông, nhân viên văn phòng, lễ tân khách
sạn, giáo viên, người làm đào tạo. Không thiết kế với giả định người
dùng có GPU rời NVIDIA/AMD.

## 1. Kiến trúc tổng thể

```
SCO Screen Recorder V3 — Rust Native Desktop Application

  Native UI (egui/eframe, pending Phase-0 GUI spike)
  App Controller — state machine
        |
  Recording Session Engine — single session, unified clock, lifecycle
        |
  +-----------+-----------+-----------+-----------+
  | Screen    | Camera    | System    | Mic       |
  | WGC / GDI | MF Reader | WASAPI    | WASAPI    |
  +-----------+-----------+-----------+-----------+
        |                         |
  Compositor               Audio Mixer
  (GPU D3D11 | CPU+SIMD)   (resample, sync, gain)
        |                         |
  Media Foundation Encoder — H.264 video + AAC audio
        |
  MP4 output — recording, finalization, validation
```

Không FFmpeg runtime, không FFmpeg fallback, không external recording
subprocess. Vẫn chỉ có **một recording engine duy nhất** — không quay
lại kiến trúc native engine + FFmpeg fallback của V2.

## 2. Session lifecycle (state machine)

```
            +------+
            | IDLE | <---------------------------+
            +--+---+                             |
               | Start                           |
            +--v------+                          |
            |PREPARING|                          |
            +--+------+                          |
               | Ready                           |
            +--v---------+      +---------+      |
            | RECORDING  |<---->| PAUSED  |      |
            +--+---------+      +----+----+      |
               | Stop               |            |
            +--v---------+          |            |
            | STOPPING   |<---------+            |
            +--+---------+                       |
            +--v-----------+                     |
            | FINALIZING   |                     |
            +--+-----------+                     |
               | Verified                        |
            +--v-----------+                     |
            | COMPLETED    |---------------------+
            +--------------+

  ERROR — reachable from any state; every error goes through
  cleanup before returning to IDLE.
```

## 3. Adaptive Recording Engine — low-spec addendum (canonical)

Khả năng chạy trên máy cấu hình thấp là **yêu cầu kiến trúc bắt buộc**,
không phải tính năng tối ưu bổ sung sau này.

### 3.1 Ba cấp độ phần cứng

- **Tier 1 — CPU / GPU tích hợp yếu**: Intel Celeron, Pentium, Core i3
  đời cũ, máy văn phòng RAM 4–8 GB. Software encoding · 720p · 15–30 FPS.
- **Tier 2 — GPU tích hợp có hardware encoder**: Intel UHD, Iris Xe, AMD
  Radeon tích hợp có hỗ trợ mã hóa video. HW encoding · 1080p · 30 FPS.
- **Tier 3 — GPU hiệu năng cao**: NVIDIA, AMD, Intel Arc hoặc iGPU thế
  hệ mới đủ mạnh. HW encoding · 1080p–4K · 30–60 FPS.

Đây là cấu hình định hướng. Phần mềm phải kiểm tra khả năng **thực tế**
của thiết bị, không phân loại chỉ dựa vào tên CPU hoặc GPU.

### 3.2 Phân tách công việc theo thành phần

| Công việc               | GPU tích hợp   | CPU              |
|-------------------------|----------------|------------------|
| Capture màn hình        | WGC / D3D11    | GDI capture      |
| Xử lý hình ảnh, overlay | GPU compositor | CPU compositor   |
| Encode video H.264      | Hardware MFT   | Software MFT     |
| Capture âm thanh        | Không cần      | WASAPI           |
| Trộn âm thanh           | Không cần      | Rust DSP         |
| Ghi file MP4            | Không cần      | Media Foundation |

GPU tích hợp yếu vẫn có thể có bộ mã hóa video chuyên dụng → máy không
chơi game nặng vẫn quay 1080p tốt. **Không mặc định chuyển CPU encoding
chỉ vì phát hiện GPU tích hợp.**

### 3.3 Adaptive backends — một engine, nhiều đường xử lý

```
SCO Screen Recorder V3 — Hardware Capability Detection
        |
Adaptive Recording Controller (CPU · GPU · RAM · Encoder)
        |
+-----------------------+   +------------------------+
| GPU Path              |   | CPU Path               |
|   WGC Capture         |   |   WGC Readback / GDI   |
|   D3D11 Compositor    |   |   Rust CPU Compositor  |
|   Hardware H.264      |   |   Software H.264       |
+-----------------------+   +------------------------+
        |
Unified Recording Engine — Session · Clock · Audio · Lifecycle
        |
MP4 Output — H.264 + AAC
```

Hai đường là minh họa — engine có thể kết hợp WGC capture + GPU
compositor + CPU encoder hoặc tổ hợp khác.

### 3.4 hardware-probe (chạy khi mở app)

Module Rust `hardware-probe` kiểm tra:

- CPU, số core, SIMD (SSE2/SSE4.1/AVX/AVX2).
- RAM tổng và khả dụng.
- GPU adapter, driver, D3D11 feature level.
- WGC availability.
- HW + SW H.264 encoder availability.
- Khả năng resolution/FPS mong muốn.
- Benchmark ngắn: thử khởi tạo encoder và encode frame thật — không
  chỉ kiểm tra encoder tồn tại.

### 3.5 Recording profiles

Tự động (khuyến nghị, mặc định) · Máy cấu hình rất thấp · Tiết kiệm
tài nguyên · Cân bằng · Chất lượng cao · Custom. Tham số: độ phân giải,
FPS, bitrate, encoder, preview, camera.

### 3.6 Adaptive Performance Controller

Theo dõi trong lúc quay: CPU usage, GPU usage, available RAM, encoder
latency, queue depth, dropped frames, disk write latency, A/V drift.

Khi quá tải — thứ tự ưu tiên giảm tải:

1. Giảm preview FPS → tắt preview.
2. Giảm UI refresh.
3. Giảm camera FPS.
4. Giảm hiệu ứng không thiết yếu.
5. Điều tiết frame capture (giữ timestamp + đồng bộ âm thanh).
6. Cảnh báo người dùng nếu cấu hình vượt phần cứng.

Không tự đổi độ phân giải hoặc encoder giữa phiên quay MP4 nếu chưa có
cơ chế kiểm chứng. Ưu tiên bảo vệ file video/audio đang ghi hơn preview.

### 3.7 Tách FPS theo thành phần

| Thành phần        | Bình thường | Máy yếu        |
|-------------------|-------------|----------------|
| Screen recording  | 30 FPS      | 15–20 FPS      |
| Camera            | 30 FPS      | 10–15 FPS      |
| Preview           | 30 FPS      | 5 FPS hoặc tắt |
| Audio meter       | 30/s        | 10/s           |
| Recording timer   | 1/s         | 1/s            |
| System monitoring | 2/s         | 1/s            |

Camera 15 FPS vẫn vào video 30 FPS bằng cách tái sử dụng frame gần nhất.

### 3.8 Tối ưu tài nguyên

- Frame pacing, bounded frame queues, buffer reuse, frame pooling.
- Hạn chế cấp phát bộ nhớ liên tục; no busy-wait; no unbounded growth.
- SIMD cho CPU compositor.
- Giảm độ phân giải trước bước xử lý tốn tài nguyên khi phù hợp.
- Không xử lý lại camera overlay nếu frame camera chưa đổi.
- Event-driven UI repaint; tạm ngừng preview khi minimize; giảm FPS
  floating toolbar; hạn chế animation.

Dữ liệu thô BGRA 4 byte/px chưa nén:

| Độ phân giải | Throughput    |
|--------------|---------------|
| 540p · 15 FPS  | 29.7 MiB/s  |
| 720p · 30 FPS  | 105.5 MiB/s |
| 1080p · 30 FPS | 237.3 MiB/s |
| 4K · 30 FPS    | 949.2 MiB/s |

Mỗi lần copy frame thừa = CPU/RAM xử lý lượng lớn không cần thiết →
thiết kế pipeline hiệu quả ngay từ đầu.

### 3.9 GUI compatibility

`egui`/`eframe` vẫn dùng GPU render — phải verify trên GPU tích hợp đời
cũ trong Phase 0. Nếu backend render không đạt: đánh giá software
rendering hoặc Win32 native GUI. **Không chốt GUI framework trước
khi hoàn thành compatibility spike.**

### 3.10 Cấu hình máy

**Tối thiểu** (mục tiêu): Windows 10/11 x64 · Celeron/Core i3 · RAM 4 GB
· Intel HD hoặc tương đương · không cần GPU rời · recording 540p–720p,
15–20 FPS. Các CPU Celeron đời quá cũ có thể không encode nổi H.264
đồng thời với webcam — phải kiểm thử trên phần cứng thật.

**Khuyến nghị**: Core i5/Ryzen 5 · RAM 8 GB · Intel UHD/Iris Xe/AMD
Radeon · recording 1080p30.

### 3.11 Crate layout (as built — D5)

```
crates/
├── hardware-probe/        # standalone capability CLI (dev/test only)
├── capture-screen/        # gdi.rs (D4 CPU path)
├── capture-wgc/           # D5.1 WGC monitor capture (CreateFreeThreaded,
│                          #  drain-to-newest, device_id monitor identity,
│                          #  SystemRelativeTime pts on session QPC domain)
├── d3d11-core/            # D5 shared D3D11 device + IMFDXGIDeviceManager +
│                          #  bounded GpuTexturePool + upload/readback helpers
├── compositor/            # cpu.rs (D4 bilinear+letterbox)
├── compositor-d3d11/      # D5.2 GPU compositor: fullscreen-triangle VS/PS,
│                          #  letterbox viewport, real 2-pass BGRA→NV12
├── media-encoder/         # sink.rs (SinkWriter + identity verify + optional
│                          #  DXGI-surface input + CPU-input reopen retry);
│                          #  encoders.rs (CLSID table); validate.rs (readback)
├── frame-pool/            # bounded preallocated BGRA buffers
├── recording-profiles/    # backend-triple profiles: wgc-cpu/gpu × sw/hw,
│                          #  540p15…4K30 (gdi+cpu+sw kept for D4 regression)
├── recorder-core/         # session engine: PixelFrame Cpu|Gpu dispatch,
│                          #  newest-per-slot WGC decimation, procstats sampler
├── recorder-cli/          # diagnostic binary (dev/test)
├── performance-controller/# → adaptive controller (later phase)
└── spike-*/               # GUI evidence crates; spike-win32 --animate is the
                           #  dynamic-content benchmark workload (not production)
```

Docs: `HARDWARE_COMPATIBILITY.md`, `LOW_SPEC_SUPPORT.md`,
`PERFORMANCE_POLICY.md`, `ENCODER_SELECTION.md`, `BENCHMARK_PLAN.md`,
`CLOCK_AND_TIMESTAMPS.md`, `docs/adr/adaptive-media-pipeline.md`,
`docs/adr/cpu-software-rendering.md`.

## 4. Phase 0 — verification gates (bắt buộc trước Phase 1)

1. Verify hardware H.264 encoding.
2. Verify software H.264 encoding.
3. Verify WGC capture.
4. Verify GDI compatibility capture.
5. Verify CPU compositor.
6. Verify GPU compositor.
7. Verify GUI compatibility (egui spike hoặc alternative).
8. Benchmark tối thiểu 540p, 720p, 1080p.
9. Hoàn thiện Hardware Compatibility Matrix.
10. Cập nhật architecture, ADR, test plan, acceptance gates.

Acceptance test tối thiểu trên **phần cứng thật** (không mock):

- 540p15 software encoding; 720p20 software encoding; 1080p30 HW encoding.
- Screen+mic, screen+sysaudio, screen+cam+mic+sysaudio.
- Preview-disabled mode; 60-minute recording; 100 start/stop cycles.
- Low-memory behavior; CPU overload; encoder init failure; GPU device
  failure; A/V synchronization.

Không báo cáo CPU-only support hoàn thành nếu chưa tạo được video thực
bằng software encoding. Không phát hành nếu chưa có bằng chứng nghiệm
thu cấu hình máy yếu.

## 5. So sánh V3 ban đầu → V3 điều chỉnh

| Tiêu chí                | V3 ban đầu            | V3 điều chỉnh             |
|-------------------------|-----------------------|---------------------------|
| Screen capture          | WGC                   | WGC + GDI compatibility   |
| Compositor              | D3D11                 | D3D11 + CPU               |
| Encoder                 | Media Foundation      | Media Foundation adaptive |
| GPU mạnh                | Ưu tiên               | Không bắt buộc            |
| Máy không có HW encoder | Chưa chi tiết         | Software encoding         |
| Preview                 | Cố định theo cấu hình | Adaptive                  |
| Hiệu năng               | Cấu hình thủ công     | Tự động + thủ công        |
| Kiểm thử máy yếu        | Phase 6               | Bắt đầu ngay Phase 0      |
| Recording engine        | Single engine         | Single engine             |
| FFmpeg runtime          | Không                 | Không                     |

## 6. Benchmark methodology (mandatory)

Báo cáo benchmark phải ghi rõ:

- Frame source và mức độ thay đổi nội dung.
- Input pixel format.
- Color conversion cost.
- GPU readback cost.
- Encoder initialization time.
- WriteSample timing.
- Flush và finalize timing.
- Tổng thời gian hoàn thành.
- Số frame đầu vào và đầu ra.
- Output duration.
- CPU usage.
- GPU Video Encode usage.
- RAM peak.
- Encoder thực tế được sử dụng (xác minh qua
  `IMFSinkWriterEx::GetTransformForStream` + `MFT_FRIENDLY_NAME_Attribute`,
  không chỉ dựa vào flag disable hardware transforms).

Không dùng enqueue throughput thay cho completed encoding throughput.
Lưu benchmark artifacts và raw metrics trong `benchmarks/`.

Phân biệt: microbenchmark (encoder riêng lẻ), pipeline benchmark
(capture → composite → encode), real application recording test.

## 7. Hardware selection policy

- Không mặc định software encoder khi GPU là integrated GPU.
- Ưu tiên hardware encoder đã được xác minh (init + encode thật).
- Capture / compositor / encoder backend chọn ĐỘC LẬP trong cùng một
  recording session engine.
- Không tạo hai recording engines. Không silent fallback.
- Mọi lựa chọn backend phải ghi log và hiển thị trong diagnostics.

## 8. Startup performance policy

Không chạy full encoding benchmark mỗi lần mở ứng dụng.

- Quick probe: capability check mỗi lần mở app (< ~100ms).
- Deep benchmark: lần đầu, khi user yêu cầu, hoặc khi
  hardware/driver/encoder fingerprint đổi.
- Cache kết quả theo hardware fingerprint + driver version.
- Deep benchmark không được block UI.

## 9. Phase 0 tracker

Trạng thái: `NOT STARTED` / `IMPLEMENTED` / `SPIKE VERIFIED` /
`RUNTIME VERIFIED` / `OWNER ACCEPTED` / `BLOCKED`.
V2 spike results are reference only, NOT V3 acceptance evidence.

| Hạng mục | Trạng thái | Ghi chú |
|---|---|---|
| D1 Repo + foundation | IMPLEMENTED | workspace, AGENTS.md, docs, CI gates |
| D2 GUI spike (egui glow/wgpu, Win32) | IMPLEMENTED | evidence in docs/ |
| D3 hardware-probe crate | IMPLEMENTED | standalone lib + CLI, no Tauri |
| D4 CPU pipeline (GDI+CPU comp+SW enc) | **OWNER ACCEPTED — CONDITIONAL** | tag `v3-phase0-d4-accepted` @ `9720a59`. Functional accepted; performance PARTIAL/CAPTURE-BOUND (GDI ~52ms/frame → ~19fps at 720p20); P0 timeline fix + frame accounting + failure injection 10/10 + 60-min flat memory verified |
| D5 iGPU pipeline (WGC+D3D11+QSV) | **OWNER ACCEPTED — CONDITIONAL** | tag `v3-phase0-d5-accepted` @ `4a24f61`. Functional accepted; timeline VERIFIED; performance PARTIAL/DEGRADED; GPU-resident encoding NOT VERIFIED (dxgi-surface rejected at WriteSample → readback path w/ evidence) |
| D6 Adaptive engine & perf (SLIMMED — FEATURE FIRST) | **CLOSED** | D6.1–2 owner-accepted `b71f471`; D6.3 unused-alloc cleanup (lazy cap_pool, readback scratch reuse); D6.4 zero-copy **DEFERRED**→POST_MVP_OPTIMIZATION O2; D6.5 caps cache (7d TTL, `--reprobe`); D6.6 `--profile auto` verified-combo ladder + manual override; D6.7 basic controller (bounded queues + `overload_detected` + safe stop); D6.8 regression PASS (P1 missed=0, auto→P5 OK); D6.9 docs done |
| D6 E2E benchmarks | PARTIAL | D4 pipeline runs done (not encoder-only); content-type matrix + D5 pending |
| D7 Low-spec env (2vCPU/4GB) | DEFERRED→product acceptance | no Tier-1 hardware; never claimed VERIFIED |
| D8 Phase-0 closure docs | **CLOSED** | POST_MVP_OPTIMIZATION.md + PRODUCT_REQUIREMENTS.md created per FEATURE FIRST directive |

Reference hardware (dev box): i7-8700 (6 physical / 12 logical cores),
Intel UHD 630 iGPU → **Tier 2** (integrated GPU with hardware encoder).
NOT evidence for Tier-1 / low-spec acceptance.

## 10. V2 reference (archive)

sco-v2 (`E:\vibecode\screenrecorder\sco-v2`, tag `v2-final-archive`):
Tauri+React app with native MF engine technical spike — archived, no
further feature development. Reference only per
`docs/adr/0002-code-reuse-from-v2.md`.

## 11. Phase 1 — product feature tracker (FEATURE FIRST directive)

Trạng thái: NOT STARTED / IN PROGRESS / READY / OWNER ACCEPTED.
Milestone-based reporting; no per-change approvals.

| Nhóm | Trạng thái | Ghi chú |
|---|---|---|
| F1 Screen recording (monitor/window/region) | IN PROGRESS | full-monitor done; window + region pending |
| F2 Audio (mic+system WASAPI, mix, A/V sync) | NOT STARTED | |
| F3 Webcam overlay | NOT STARTED | |
| F4 Recording controls (pause/resume/hotkeys/toolbar) | NOT STARTED | |
| F5 Production GUI (ONE framework, VI+EN, tray) | NOT STARTED | framework pick after parity spike |
| F6 Internal Alpha (exe+portable+installer) | NOT STARTED | |

Phase 0 (D1–D8) = CLOSED per owner acceptance chain (D4/D5 conditional
accepts preserved at their tags). Deferred perf work lives in
docs/POST_MVP_OPTIMIZATION.md — non-blocking.

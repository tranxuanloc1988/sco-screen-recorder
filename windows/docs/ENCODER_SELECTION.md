# Encoder Selection Policy

## Principles

- **Hardware encoder first, but verified** — chỉ chọn HW MFT sau khi
  khởi tạo + encode thật thành công (deep benchmark hoặc init test).
- iGPU ≠ no encoder. Intel UHD/Iris Xe (QSV), AMD iGPU (AMF/VCE), thế hệ
  mới đều có HW MFT. Không auto-fallback sang SW vì GPU tích hợp.
- Software MFT (`H264 Encoder MFT`, Microsoft) là đường bắt buộc phải có —
  máy không HW encoder vẫn phải quay được.
- Selection độc lập với capture + compositor backend — encoder SW vẫn
  chạy được với WGC capture + CPU compositor.

## Selection order (Auto profile)

1. Deep benchmark / cached result: encoder nào đạt ≥ target enc-fps
   tại resolution/FPS mục tiêu?
2. HW encoder pass → chọn HW.
3. HW fail hoặc enc-fps thấp → SW encoder + giảm res/FPS theo profile.
4. Cả hai fail → báo lỗi explicit, KHÔNG silent degrade sang config khác.

## Rules

- `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS = 1` → MF tự pick HW nếu có;
  `= 0` → ép software. Selection điều khiển qua flag này + verified list.
- Log encoder thực tế dùng (`GetTransformForStream` friendly name) vào
  diagnostics mỗi phiên.
- Không đổi encoder giữa phiên quay (MP4 stream config cố định).
- Deep benchmark cache theo hardware fingerprint + driver version —
  invalidate khi fingerprint đổi.

## Known encoders (Windows 10/11)

| Friendly name | Loại |
|---|---|
| Intel® Quick Sync Video H.264 Encoder MFT | HW (iGPU+) |
| NVIDIA NVENC H.264 Encoder MFT | HW |
| AMD H.264 Encoder MFT | HW |
| H264 Encoder MFT | SW (Microsoft, luôn có) |

## Verified evidence (D4, 2025-12-09, this machine)

- `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS=0` + first-sample
  `GetTransformForStream` verification — every D4 session logs the
  actual MFT name + [hw]/[sw] tag and hard-errors if an `sw` request
  resolved to `hw`.
- SW path on this box: Microsoft "H264 Encoder MFT" (CLSID not exposed
  on live transform — reported `<unidentified MFT [sw]>`, hw flag=false).
- SW throughput from probe: 540p15 ~1000-1670 enc-fps, 720p20-30
  ~240-310, 1080p30 ~113-118 (all >> realtime at target rates).
- Real-pipeline SW encode cost 720p20: WriteSample p50 1ms / p99 5ms.

## Verified evidence (D5, 2026-12-09, this machine)

- HW profile binds `Intel® Quick Sync Video H.264 Encoder MFT [hw]` at
  `AddStream` — verified via `GetTransformForStream` CLSID match BEFORE
  the first WriteSample, on every hw session. An `sw` profile resolving
  to `hw` (or vice versa) is a hard error — no silent fallback either way.
- **DXGI-surface zero-copy: UNSUPPORTED on this QSV** — NV12 DXGI input
  MT accepted, QSV binds, but `WriteSample` of an
  `MFCreateDXGISurfaceBuffer` sample returns `E_INVALIDARG`
  (0x80070057). Implemented policy: first-sample write failure reopens
  the sink as CPU-memory input and continues on the readback path —
  recorded as `gpu_input_path=readback (dxgi-surface REJECTED on write:
  …)` in every report. NOT claimed as zero-copy.
- Input media types: `MFVideoFormat_NV12` with `MF_SA_D3D11_AWARE` when
  `dxgi_input`, `MFVideoFormat_RGB32` for CPU-memory input.
- DXGI device manager: `MFCreateDXGIDeviceManager` + `ResetDevice` must
  precede `OpenDeviceHandle` (wrong order → `MF_E_DXGI_DEVICE_NOT_INITIALIZED`).
- Real-pipeline QSV encode cost (readback path): 720p30 p50 8ms,
  1080p30 p50 17ms, 1440p30 p50 30ms (≈slot budget — encoder-bound),
  4K30 p50 97ms (over budget — honest DEGRADED).

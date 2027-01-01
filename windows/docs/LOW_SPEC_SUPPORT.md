# Low-Spec Support

Khả năng chạy trên máy cấu hình thấp là **yêu cầu kiến trúc bắt buộc**
từ Phase 0, không phải optimization sau này.

## Target

**Minimum**: Windows 10/11 x64 · Celeron/Core i3 hoặc tương đương ·
RAM 4 GB · Intel HD iGPU · không dGPU · recording 540p–720p, 15–20fps.

**Recommended**: Core i5/Ryzen 5 · RAM 8 GB · UHD/Iris Xe · 1080p30.

Cảnh báo: Celeron đời quá cũ có thể không encode nổi H.264 đồng thời
với webcam — phải kiểm thử phần cứng thật trước khi claim.

## Bắt buộc kỹ thuật

- Full CPU path: GDI capture + CPU compositor + SW H.264 MFT → MP4.
- Software encoding phải được verify bằng video thật, không chỉ flag
  disable hardware.
- Bounded queues, frame pooling, buffer reuse, frame pacing.
- FPS độc lập: screen 15–20 / cam 10–15 / preview ≤5 hoặc tắt.
- Preview tự tắt khi minimize; UI repaint event-driven, không render
  60fps liên tục.
- Không busy-wait, không background polling thừa, không unbounded growth.
- Giảm res trước bước xử lý tốn tài nguyên khi phù hợp.
- Không xử lý lại cam overlay khi frame cam chưa đổi.

## Frame data volume (BGRA 4B/px, uncompressed)

| | |
|---|---|
| 540p · 15 FPS | 29.7 MiB/s |
| 720p · 30 FPS | 105.5 MiB/s |
| 1080p · 30 FPS | 237.3 MiB/s |
| 4K · 30 FPS | 949.2 MiB/s |

Mỗi copy thừa = CPU/RAM xử lý lượng lớn không cần thiết.

## Acceptance tests (physical low-spec hw)

540p15 SW · 720p20 SW · screen+mic · screen+sysaudio ·
screen+cam+mic+sysaudio · preview-off · 60-min record · 100 start/stop
cycles · low-RAM · CPU-overload · encoder-init-failure · GPU-failure ·
A/V sync. **VM/2vCPU-4GB là evidence phụ, không thay thế máy thật.**

## D4 pipeline verification (Tier-2 box — NOT Tier-1 evidence)

- GDI capture + CPU compositor + SW H.264 + bounded queues + frame pool:
  RUNTIME VERIFIED end-to-end (540p15 ✓, 720p20 ✓, stress ✓, 100
  start/stop cycles ✓, failure paths ✓).
- WS peak under load ~155MB, private peak ~162MB — fits 4GB targets.
- Remaining for physical Tier-1 acceptance (BLOCKED): run the same
  matrix on Celeron-class/4GB hardware; D7 VM-constrained run is a
  partial proxy only.
- 720p20 marginal on this CPU under contention (capture-bound GDI);
  Auto profile on Tier-1 should default to 540p15.

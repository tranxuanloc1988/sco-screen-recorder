# ADR 0001 — Single Recording Engine, Adaptive Backends

Status: accepted (owner directive 2025-12-09)

## Context

V2 có hai đường: native engine + FFmpeg subprocess fallback. Fallback
subprocess gây orphan process, "device in use", stop-hang, startup chậm
— chính các bug đã trả giá ở V2.

## Decision

V3 dùng **một recording session engine duy nhất**. Adaptivity nằm bên
trong: mỗi thành phần (screen capture, compositor, encoder) có backend
riêng chọn độc lập theo capability đo được:

- capture: WGC (primary) · GDI (compatibility)
- compositor: D3D11 GPU · Rust CPU (+SIMD)
- encoder: MF Hardware H.264 MFT · MF Software H.264 MFT

Không FFmpeg runtime/fallback, không external subprocess, không hai
engines.

## Consequences

- Mọi lựa chọn backend log + hiện diagnostics; không silent fallback.
- Profile (Auto/Low/Balanced/High/Custom) map vào backend + res/FPS/bitrate.
- Đổi backend giữa phiên bị cấm (MP4 stream config cố định).
- Backend phải verify bằng init + encode/grab thật trước khi chọn.

# ADR 0003 — GUI Rendering Backend / CPU Software Rendering

Status: provisional — egui+glow selected pending Tier-1 verification

## Context

V3 cần native GUI (không WebView2). Candidates:

- egui/eframe + Glow (OpenGL) — phổ biến, nhẹ hơn wgpu.
- egui/eframe + wgpu — hiện đại, nặng dep hơn.
- Win32 native GUI — không GPU dependency, UI code thủ công.

Rủi ro chính: egui render qua GPU; iGPU đời cũ/driver lỗi có thể không
đạt. Low-spec target bắt buộc verify trên phần cứng yếu.

## Spike results (2025-12-09, i7-8700 + UHD 630, Tier-2)

| Backend | Startup | Idle CPU | WS | Exe |
|---|---|---|---|---|
| egui + Glow | 141 ms | 0.02% | 65.7 MB | 8.7 MB |
| egui + wgpu | 254–856 ms | 0.02% | 225 MB | 10.8 MB |
| Win32 native | 44 ms | 0% | 10.5 MB | 0.1 MB |

Caveat: eframe disables wgpu backends by default — opt-in via
`egui-wgpu` dep required (done in spike-egui-wgpu).

## Decision

**egui/eframe + Glow** — primary GUI backend: nhẹ nhất trong các lựa chọn
immediate-mode hiện đại, event-driven repaint (idle ~0%), widget đầy đủ.

**Win32 native** — documented fallback nếu GL init fail trên máy Tier-1.
Startup app phải detect GL context failure và báo lỗi rõ (không crash).

Re-verify bắt buộc trên Tier-1 hardware trước OWNER ACCEPTED.


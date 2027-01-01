# D2 — GUI Compatibility Spike Results

Measured 2025-12-09 on dev box (i7-8700, UHD 630 iGPU, 20GB RAM, Win10/11
x64, Tier-2 class). Each spike: 800×480 window, heading, progress bar,
button — identical UI. Startup = process start → first frame
(self-reported). Idle CPU/RAM = 6s sample, no interaction.

| Backend | Startup | Idle CPU | Working set | Exe size | DPI |
|---|---|---|---|---|---|
| **egui/eframe 0.33 + Glow** | 141 ms | 0.02% | 65.7 MB | 8.7 MB | auto (winit handles) |
| **egui/eframe 0.33 + wgpu** | 254 ms | 0.02% | 225 MB | 10.8 MB | auto |
| **Win32 native (GDI)** | 44 ms | 0.00% | 10.5 MB | 0.1 MB | SetProcessDpiAwarenessContext(PMV2) |

Raw artifacts: `benchmarks/gui-spike-*.txt`.

## Findings

- **glow**: khởi động nhanh, RAM chấp nhận được cho mục tiêu 4GB (~1.6%),
  exe 8.7MB. OpenGL 3.3+ driver cần thiết — iGPU Intel đời rất cũ
  (pre-2012) hoặc remote/VM không có GL driver có thể fail → cần
  fallback detection lúc start (try glow → error → thông báo/switch).
- **wgpu**: startup chậm nhất (~2× glow trong lần đo thứ hai; lần đầu
  856ms), RAM 225MB — quá nặng cho target 4GB so với lợi ích. Ngoài ra
  eframe mặc định TẮT backend (dx12/vulkan/gles) — phải opt-in qua
  `egui-wgpu` dep (đã ghi chú trong crate).
- **win32**: nhanh nhất, nhẹ nhất bằng 1 bậc (10MB RAM, 120KB exe), không
  GPU dependency. Chi phí: UI code thủ công (owner-draw, layout bằng
  tay), không có widget hiện đại.

## Preliminary choice (ADR 0003)

**egui + Glow là primary GUI backend** — đủ nhẹ cho target, widget sẵn
có, preview video có thể vẽ qua texture GL. **Win32 native** là fallback
ghi nhận nếu GL init fail trên máy Tier-1 — engine phải probe
`eglGetProcAddress`/context creation trước khi đánh giá final.

Cần verify lại trên máy Tier-1 thật (BLOCKED — chưa có).

## Preview capability note

egui+GL có thể vẽ frame preview dạng texture mỗi frame (BGRA→RGBA upload)
— chi phí GPU-upload ~8MB/frame ở 1080p, cần frame pooling + upload chỉ
khi đổi (đã ghi trong PERFORMANCE_POLICY).

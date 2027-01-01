# ADR 0002 — Code Reuse From sco-v2 (archived)

Status: accepted (owner directive 2025-12-09, section A)

## Context

sco-v2 (Tauri+React, tag `v2-final-archive`) chứa native MF engine đã
verify trên hardware thật: WGC capture, MF SinkWriter H264/AAC, WASAPI
audio, CPU compositor, MF SourceReader camera, real pause.

## Decision

- sco-v2 = technical reference, archived. Không dev thêm trên V2.
- Cho phép port các đoạn Rust **độc lập, đã audit** — mỗi lần port phải
  có ADR note + test evidence trong V3.
- CẤM copy nguyên recording engine, dependency tree, lifecycle
  architecture của V2.

## Ported so far

| Đoạn | Nguồn V2 | V3 | Evidence |
|---|---|---|---|
| hwprobe detection code | `src-tauri/src/hwprobe.rs` (được viết trong session này, trước directive) | `crates/hardware-probe` | probe chạy đúng, benchmark đầy đủ methodology mới (timing tách init/write/finalize, real encoder name, CPU/RAM) |
| MF SinkWriter media-type setup pattern | `src-tauri/src/engine/encode.rs` | `crates/hardware-probe` `encode_probe` (diagnostic-only, không phải engine) | hw-probe bench OK cả HW lẫn SW path |

## Test evidence

`benchmarks/hwprobe-*.txt` trên dev box (i7-8700 + UHD 630, Tier 2).

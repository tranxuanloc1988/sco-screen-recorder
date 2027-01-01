# POST_MVP_OPTIMIZATION — Deferred Optimization Backlog

Status: **APPROVED backlog (owner directive FEATURE FIRST)**. These items
are real engineering work, deferred — they must NOT block feature
completion or the internal Alpha. Pull an item back only if it fixes a
recording-integrity/user-facing bug, or during a dedicated optimization
phase.

| # | Item | Context / evidence | Why deferred |
|---|---|---|---|
| O1 | Advanced RAM optimization | app_pools 54–142MB + MF/QSV internals + DXGI driver allocs; ws peaks 142MB@720p→423MB@4K | No leak over time (60-min flat); RAM<150MB no longer required |
| O2 | Zero-copy DXGI-surface encode | QSV binds at AddStream but WriteSample of DXGI surface → `E_INVALIDARG`; readback path live + evidenced | Requires `IMFSinkWriterEx`/direct MFT or vendor-specific path; current readback meets use |
| O3 | Direct MFT encode path | Bypass SinkWriter for surface input; enables zero-copy + finer pacing | Large API surface; only needed for O2 |
| O4 | GPU engine-utilization counters | DXGI memory works (`QueryVideoMemoryInfo`); Video Encode % via PDH = NOT AVAILABLE | PDH plumbing effort for a diagnostic, not user-facing |
| O5 | SIMD optimization | CPU compositor + BGRA→NV12 are scalar/SSE-baseline | GPU path is default on capable machines; CPU path already hits 720p20 |
| O6 | High-resolution performance | 4K30 encoder-bound on UHD630 (encode p99 ~97ms, queue drops) | Alpha targets ≤1080p30; 4K is optional capability |
| O7 | Advanced adaptive algorithms | Full overload ladder (preview→fx→capture→bitrate) in PERFORMANCE_POLICY | Basic controller (bounded queues + `overload_detected` + safe stop) covers Alpha |
| O8 | Persistent monitor identity (DisplayConfig path mapping) | monitor_id string only in reports | Not user-blocking; needed when multi-monitor topology changes mid-session |
| O9 | Physical Tier-1 (2vCPU/4GB) validation | no hardware | Moved to product-acceptance phase; never claimed |
| O10 | Content-type benchmark matrix (static/scroll/video×resolution) | dynamic+static covered; scrolling mode not implemented in spike | Perf-tuning evidence, not a gate |

Related residuals live in KNOWN_ISSUES.md (they are tracked there as
defects/verifications, not optimizations).

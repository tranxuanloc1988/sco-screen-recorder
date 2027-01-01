# Known Issues — V3 Phase 0 (D5 in progress, D4 CONDITIONAL ACCEPTED @ `v3-phase0-d4-accepted`/`9720a59`)

## Residual tracking (owner directive §3 — not closed by D4 acceptance)

| Residual | Owner | Priority | Target phase | Acceptance requirement |
|---|---|---|---|---|
| Physical disk-full filesystem test (real isolated volume) | dev | P2 | D6/D7 | Fill a small dedicated volume mid-recording; ERROR + no publish, real fs evidence |
| GPU Video Encode PDH counter | dev | P2 | D5.5 | Real PDH `GPU Engine(*video encode*)\Utilization` sampling; report NOT AVAILABLE until implemented |
| Persistent MonitorIdentity (DisplayConfig + topology revalidation) | dev | P1 | D5.1 | `device_id` (EDD interface path) implemented as interim; full DisplayConfig topology matching still open |
| Decoded-frame duplication verification | dev | P2 | D5.4 | Statistical proof (dup = missed+drops) exists; per-frame decode-compare of padded samples still open |
| Timestamp boundary regression + canonical clock contract doc | dev | P1 | D5.1 | CLOCK_AND_TIMESTAMPS.md written; WGC SystemRelativeTime verified same QPC domain as session Instant (monotonic + duration gates PASS) |
| QSV DXGI-surface zero-copy input | dev | P1 | D6 | `WriteSample` of MFCreateDXGISurfaceBuffer sample → E_INVALIDARG on this Intel MFT; readback fallback with recorded evidence (`gpu_input_path`). Retry with direct IMFSinkWriterEx path or ARGB32 surface on other vendors (NVIDIA/AMD) still open |
| GPU memory usage metric | dev | P2 | D5.5 | Dedicated/total video mem reported at init; per-frame GPU mem sampling not implemented (NOT AVAILABLE) |
| GUI parity spike (egui+glow vs Win32 full workload) | dev | P3 | post-D5 | Same-workload comparison per ADR-0003 PROVISIONAL |
| Physical Tier-1 acceptance | owner hw | P0 | D7 | BLOCKED — no Tier-1 hardware; VM test is D7 only |
| Disk-full real-volume + physical disconnect/DP-change WGC tests | dev | P2 | D5.6 | Fault injection exists; physical hardware events pending |


| # | Issue | Status | Note |
|---|-------|--------|------|
| 1 | `GetGuiResources` returns 0 at session start/end boundaries | OPEN | GDI handles mid-session measure correctly (peak=4 for DC/memDC/DIB/stock). Start/end=0 suspected: count only populated while objects live. Impact: leak check relies on peak + end-delta across cycles — watch cycles report. |
| 2 | MS software H.264 MFT hides CLSID on live transform | DOCUMENTED | Reported `<unidentified MFT [sw]>`; hw flag still verified. QSV exposes CLSID and identifies fully. |
| 3 | `mp4_samples` exceeds `encoded_input_frames` | CONFIRMED muxer padding | Post-fix runs prove it: encoded_in=172, mp4_samples=300, dup=128 ≈ missed slots (129). `duplicated_frames` now reported as its own metric; padding preserves CFR + wall-clock timeline. |
| 4 | GDI capture slower than slot on loaded box → CAPTURE-BOUND | OBSERVED | grab p50 68–87ms under load vs 50–66ms slots → missed slots counted, status labeled CAPTURE-BOUND not PASS (functional vs performance split). Sustainable-fps evidence in each run report. |
| 5 | Disk-full on real volume not yet tested | PARTIAL | Controlled injection implemented (`--fault diskfull:N` WriteSample error + `diskfull-finalize`) → ERROR, `.part.mp4` kept, nothing published. Real isolated-volume fill still pending hardware. |
| 6 | GPU Video Encode PDH counter not implemented | NOT AVAILABLE | Per directive I: reported as NOT AVAILABLE — no 0-value claim. hw runs verified via CPU%/wall throughput + CLSID. |
| 7 | Physical Tier-1 acceptance (2-4GB, Celeron-class) | BLOCKED | No Tier-1 hardware available on this machine; all evidence is Tier-2. VM-constrained test is D7. |
| 8 | Debug-build compositor is ~9× slower than release | OBSERVED | 75ms avg debug vs 8.8ms release. Use `--release` for all matrix runs; never report debug timings as evidence. |
| 9 | Frame-pool for output is sized 2, not queue_depth+2 | MINOR | Out-pool only needs in-flight + spare; intentional but noted for future tuning if encode p99 grows. |
| 10 | GUI parity spike (egui+glow vs Win32 full workload) | DEFERRED | Owner directive §2: after CPU pipeline stabilizes. ADR 0003 stays PROVISIONAL. |
| 11 | ~~Duration discrepancy 720p20: 15s → 14.25s media~~ | FIXED 2026-12-09 | Root cause: `pts = slot*interval` — grab slower than slot stamped the NEXT slot index → 5% timeline compression. Fix: real-clock `frame.pts_100ns` + lookahead sample durations + final drain to rec_end. Post-fix: wall 15051ms → media 15107ms (err 56ms, gate PASS). 5 regression unit tests in recorder-core. |
| 12 | Monitor identity is topology-volatile | DOCUMENTED | `\\.\DISPLAYn` renames on topology/driver changes — NOT persistent identity. `device_id` (monitor interface path via `EnumDisplayDevicesW`/`EDD_GET_DEVICE_INTERFACE_NAME`, e.g. `\\?\DISPLAY#AUS24DB#...#UID206419`) is now captured + reported; MonitorIdentity redesign (DisplayConfig topology + revalidation) is open work for a later increment. |
| 13 | Zero-drop reports did not imply target FPS | FIXED 2026-12-09 | Old report only counted queue/pool drops — missed capture deadlines were invisible. Split accounting now reports attempts/missed/captured separately; `capture_status` derives from missed%, not from drop count. |
| 14 | WGC arrivals out-ran the CFR grid | FIXED 2026-12-09 | `grab(wait)` returned on first arrival → loop iterated at arrival rate (~34-39fps into a 30fps stream — this was the pre-fix `actual_capture_fps=34.0` on 1080p30, audited in D6.1) → muxer coalesced samples (dup_frames=-114) + queue bursts. Fix: slot-paced grab — sleep to slot deadline, then drain frame pool to newest (≤1 sample/slot, superseded counted as `wgc_stale_dropped`). Post-fix 1080p30: 29.20fps effective ≈ slot grid minus empty-arrival slots. |
| 18 | Source reader rejected RGB32 as H.264 decode output | DOCUMENTED | `SetCurrentMediaType(RGB32)` → `MF_E_INVALIDMEDIATYPE 0xC00D36B4`; H.264 decoder's canonical output is NV12 — `read_decoded_frames` negotiates NV12 and compares in YUV space. |
| 15 | DXGI-surface WriteSample rejected by QSV | UNSUPPORTED (evidence recorded) | NV12 DXGI input MT accepted + QSV binds at AddStream, but WriteSample returns E_INVALIDARG. Sink reopens CPU-input on first-sample failure → readback path; report records `gpu_input_path=readback (dxgi-surface REJECTED on write: …)`. True zero-copy still open for other vendors/paths. |
| 16 | `IMFDXGIDeviceManager` open order | FIXED | `ResetDevice(device, token)` must precede `OpenDeviceHandle` — wrong order gave `0x80041000` (MF_E_DXGI_DEVICE_NOT_INITIALIZED). |
| 17 | GPU texture pool HWM + occupancy | IMPLEMENTED | `gpu_pool_hwm` reported per session; per-frame GPU memory sampling NOT AVAILABLE (residual). |
| 19 | Recording started before sources were ready (audio-only head / late webcam overlay / white first frames / A-V offset) | FIXED 2026-12-11 | t0 was armed the moment devices were *created*, but MF camera negotiate + encoder init + WGC first frame completed asynchronously → output head had no audio (~3-4s), webcam overlay appeared ~15-19s in on slow-negotiate cameras (vid_0c45 measured 15.7s), first composited frames could be uninitialized. Fix: readiness gate — RECORDING (and t0) only arm after every enabled source reports ready (WGC probe frame held + re-injected stamped t0, camera `ready_ms`, audio packet counter, encoder init); PREPARING status lists pending sources. Post-fix matrix: first video pts=0ms and overlay visible at frame 0 on both fast (2.4s) and slow (15.7s) cameras; first audio pts=0ms; 30s combo A/V dur 30033/30037ms mono=true. |
| 20 | `shared.queued` counter race → `attempt to add with overflow` panic | FIXED 2026-12-11 | Producer did `try_send` then `fetch_add(1)`; consumer `recv` then `fetch_sub(1)` — the sub could land before the add → `queued` wrapped to `u64::MAX` → `prev+1` overflowed in debug builds (panic in recorder-core pipeline thread). Fix: increment before send, decrement on send failure; `queue_hwm` sampled via `load`. |

## Phase-0 closure note (FEATURE FIRST directive)

All residuals above remain OPEN unless individually verified — the
FEATURE FIRST directive does not close any of them. Deferred
performance/optimization items were moved to
docs/POST_MVP_OPTIMIZATION.md (backlog, non-blocking). New as of D6.3:
readback scratch buffer is reused across frames (was a per-frame ~8MB
allocation at 1080p); WGC sessions no longer allocate the GDI capture
pool (~50MB saved).

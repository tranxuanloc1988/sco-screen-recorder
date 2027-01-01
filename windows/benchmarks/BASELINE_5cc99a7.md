# Baseline manifest — matrix run 5/30/60min (in progress)

- Commit: 5cc99a7 (D4 CPU compatibility pipeline)
- Binary: C:\Users\locnd\cargo-target\sco-v3\release\recorder-cli.exe
- SHA256: 2681870127A88F7C8A85ABBEC4840C1E7AFB5F6640BBA36FDFD4D351B76F5968
- Build: cargo 1.x release, lto=thin, strip=symbols, workspace shared windows 0.62.2
- Config: profile=540p15 (GDI+CPU+SW MFT), queue_depth=4, monitor=\.\DISPLAY1 1920x1080 primary
- Hardware: i7-8700 6C/12T, Intel UHD 630 (iGPU), 20GB RAM, Win10/11 x64 — Tier 2
- Runs: --cycles 100 --duration 1 (done), --duration 300/1800/3600 sequential
- Artifacts: benchmarks/d4_*.txt reports + *.mp4 (local only, gitignored)
- Known defect in this baseline: P0 duration discrepancy — pts uses
  slot-index not wall clock; output may run ~missed_slots*interval short.

## Baseline matrix results (COMPLETE 15:32)

| Run | wall_s | mp4_s | captured | dropped | cap_fps | cpu avg/pk | ws avg/pk | gdi pk | result |
|---|---|---|---|---|---|---|---|---|---|
| 5min 540p15 | 302.5 | 300.07 | 4501 | 0 | 15.00 | 5.6/9.6 | 101/115 | 4 | COMPLETED |
| 30min 540p15 | 1812.6 | 1800.07 | 27001 | 24 | 15.00 | 5.3/10.5 | 115/158 | 4 | COMPLETED |
| 60min 540p15 | 3621.4 | 3600.07 | 54001 | 0 | 15.00 | 4.5/10.5 | 99/114 | 4 | COMPLETED |

- Duration correct on 540p15 (capture kept pace — compression only
  appeared when grab > slot interval, i.e. 720p20 / loaded runs).
- 30min's 24 drops + 158MB peak correlate with parallel post-fix test
  load on the box; 60min alone: 0 drop, 114MB peak — flat, no growth.
- GDI peak constant 4 across 61,503 total frames — no handle leak.
- Proc handles ~540, threads ~31 stable — no thread leak.

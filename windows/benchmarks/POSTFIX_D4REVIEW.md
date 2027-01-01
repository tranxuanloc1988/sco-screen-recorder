# Post-fix run manifest — D4 review P0 corrections (2026-12-09)

- Base: 5cc99a7 + P0 fixes (real-clock pts, split accounting, fault
  injection, duration gate, monitor device_id, CSV time-series)
- Fix binary: target-fix/release/recorder-cli.exe
- SHA256: 7fdfbdb0677e8fc9a8dd66bef7fa133d481dd106dd2a9ad527a66fab70c93448
- Baseline binary (untouched, matrix still running): sha 26818701...6F5968
- Hardware: i7-8700 + UHD 630 Tier-2; runs below executed WHILE the
  baseline 30-min matrix ran in parallel (loaded box — explains
  elevated grab latency; also a live CAPTURE-BOUND demonstration).

## Regression results (post-fix)

| Run | wall_ms | media_ms | err_ms | gate | sched | attempts | missed | captured | q_drops | enc_in | mp4_samples | dup | status |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 540p15 15s | 15023 | 15089 | 66 | PASS | 225 | 210 | 15 | 210 | 0 | 210 | 225 | 15 | CAPTURE-BOUND |
| 720p20 15s | 15051 | 15107 | 56 | PASS | 301 | 172 | 129 | 172 | 0 | 172 | 300 | 128 | CAPTURE-BOUND |
| 720p20 +11 stress 20s | 20039 | 20078 | 39 | PASS | 400 | 284 | 116 | 284 | 33 | 251 | 400 | 149 | CAPTURE-BOUND |

Consistency check (stress): captured(284)=attempts; enc_in(251)=
captured-queue_drops(33); mp4_samples(400)=enc_in(251)+dup(149)≈sched.
Muxer padding CONFIRMED: dup frames ≈ missed+queue_drops.

Baseline comparison: 720p20 15s was 14.25s media (compressed -5%)
→ post-fix 15.11s (+0.4% err). P0 closed.

## Failure-injection matrix (all injected, controlled)

| Case | Result |
|---|---|
| --fault diskfull:50 | ERROR @WriteSample; fault_diskfull_50.part.mp4 kept, NOT published |
| --fault encode:50 | ERROR encoder runtime; .part.mp4 kept |
| --fault capture:30 | ERROR capture; capture_failures=1 counted; .part kept |
| --fault enc-init | ERROR at PREPARING; clean cleanup |
| --fault diskfull-finalize | ERROR after drain; .part.mp4 kept |
| --concurrent-test | 2nd Session::start rejected; 1st COMPLETED |
| --stop-twice-test (x3) | Idempotent; COMPLETED; valid mp4 |
| bad-path / bad-monitor | ERROR at PREPARING (from baseline, still valid) |

## CSV time-series

reg_540p15.csv, reg_720p20.csv — 2Hz per-sample rows
(t_ms,cpu,ws,private,gdi,proc_handles,threads) committed as evidence.

## Post-fix long matrix (COMPLETE 17:08) — directive H

| Run | wall_ms | media_ms | err | gate | sched | attempts | missed | drops | enc_in/samples | dup | cpu avg/pk | ws avg/pk | priv pk | gdi pk | status |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 5min 540p15 | 300035 | 300066 | 31 | PASS | 4500 | 4501 | 0 | 0 | 4501/4501 | 0 | 4.9/9.4 | 101/114 | 131 | 4 | OK |
| 30min 540p15 | 1800055 | 1800066 | 11 | PASS | 27000 | 27001 | 0 | 0 | 27001/27001 | 0 | 5.0/10.0 | 116/134 | 133 | 4 | OK |
| 60min 540p15 | 3600032 | 3600066 | 34 | PASS | 54000 | 54001 | 0 | 0 | 54001/54001 | 0 | 4.3/10.0 | 102/115 | 136 | 4 | OK |

Memory time-series (CSV, 2Hz): ws ramps 87->105MB in ~60s (encoder
warm-up) then flat 101-107MB for the full hour — no growth trend.
GDI constant 3-4, proc handles ~540, threads ~31 — no leaks.
Latency post-fix 60min: cap p50=39/p99=67, comp p50=6/p99=14,
enc p50=1/p99=2 — equal or better than baseline (no accounting
overhead regression).

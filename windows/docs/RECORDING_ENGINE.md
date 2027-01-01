# Recording Engine — unified engine, D4 CPU + D5 iGPU paths

Status: D4 RUNTIME VERIFIED + D5 backends recording on Tier-2 dev box
(i7-8700 + UHD 630). Physical Tier-1 acceptance: BLOCKED.

## Architecture

```
                 ┌─────────────── Session (1 per process) ──────────────┐
                 │                                                      │
 GDI monitor ──► │ capture thread ─► bounded queue ─► encoder thread    │
  (per-device    │  paced grabs      (cap=profile.    │  compositor      │
   DC, top-down  │  into frame pool   queue_depth)    │  (cpu bilinear / │
   DIB)          │                      PixelFrame    │   d3d11 letterbox │
                 │                       Cpu|Gpu      │  + NV12 convert) │
                 │                                   │  MFT sw/hw       │
 WGC monitor ──► │  newest-per-slot                  │  → .part.mp4 → mp4│
  (free-threaded │  slot-paced grab,                  │                  │
   frame pool,   │  drains superseded,                │                  │
   real pts)     │  monitor-alive 1s recheck          │                  │
                 └──────────────────────────────────────┬──────────────┘
                                        procstats sampler @ 2 Hz
```

One engine. Profiles carry an independent backend triple
(capture × compositor × encoder); `Session::start` validates the triple
against the supported P1–P5 matrix and hard-errors on unknown combos —
still no silent fallback:

- **P1** gdi + cpu + sw (D4 compatibility path, regression baseline)
- **P2** wgc + cpu + sw — WGC frames read back into the CPU compositor
- **P3** wgc + cpu + hw — QSV via CPU-memory input
- **P4** wgc + d3d11 + sw — GPU composite, readback, software encode
- **P5** wgc + d3d11 + hw — full iGPU path; DXGI-surface input is tried
  first and falls back to readback with recorded evidence when the MFT
  rejects it (see ENCODER_SELECTION / KNOWN_ISSUES)

## WGC capture semantics (D5.1)

- Monitor resolved by device name/`device_id` (`EnumDisplayDevicesW`
  interface path) via `MonitorFromPoint` on the monitor's current rect —
  never by index; no auto-switch if it vanishes (deterministic ERROR).
- `CreateFreeThreaded` pool + `TryGetNextFrame` poll, immediate
  `frame.Close()`; resolution change → `pool.Recreate` once.
- Slot pacing: each loop iteration sleeps to the slot deadline, THEN
  grabs — arrivals accumulate in the frame pool and the drain keeps the
  newest frame ⇒ ≤1 sample per slot (CFR decimation), superseded
  arrivals counted as `wgc_stale_dropped`, `wgc_no_change` counts empty
  polls (static desktop ⇒ arrival-driven, not "missed").
- Frame pts = `SystemRelativeTime − start_clock()` on the same QPC
  domain as the session clock — no clock translation needed.

## State machine

```
Idle → Preparing → Recording → Stopping → Finalizing → Completed
                              ↘ (any stage error) → Error
```

- Transitions are monotonic except `Error`, which any state may enter.
- `stop()` is idempotent: sets a flag; capture loop exits at next
  boundary; encoder drains the queue, one `Finalize` runs, threads join.
- Concurrent sessions: `SESSION_ACTIVE` global guard — `start` while
  active fails immediately.
- Bounded shutdown: capture exits on flag or queue error; encoder
  finishes all queued frames; `wait()` joins everything.

## Timing model — real-clock pts (fixed 2026-12-09, P0)

- Monotonic session clock `t0` (Instant) at RECORDING entry. All sample
  timestamps are `t0.elapsed()` in 100ns units — the same clock a future
  audio track will use (shared session clock, audio-ready).
- Capture pacing uses a slot counter for DEADLINES ONLY
  (`t0 + slot*interval`, absolute — no drift, no busy-wait). Slots never
  become sample timestamps.
- `frame.pts_100ns` = real grab-completion time on the session clock.
  A grab slower than the slot interval stamps LATER — the timeline is
  never compressed.
- Encoder lookahead: sample N is written with duration
  `pts[N+1] − pts[N]`; the final sample's duration ends at recording
  stop (`rec_end_100ns`). A dropped/missed capture therefore widens the
  previous frame — output always covers the wall clock.
- Muxer still pads remaining uncovered slots to keep CFR
  (`mp4_samples ≈ scheduled_slots`); `duplicated_frames =
  mp4_samples − encoded_input` counts them exactly.

**P0 root cause (archived)**: previously `pts = slot_index * interval`;
when grab (~52–87ms) exceeded the 50ms slot, deadlines stayed in the
past and the loop grabbed continuously, but every grab still stamped the
NEXT slot — 15.05s wall compressed into 14.25s media (5% timeline
compression). Now: 15.05s wall → 15.11s media, error 56ms ≤ gate.

## Frame accounting (split metrics, P0 closure)

| Counter | Meaning |
|---|---|
| `scheduled_slots` | floor(recording_wall / interval) |
| `capture_attempts` | pacing-loop attempts that ran |
| `missed_capture_slots` | scheduled − attempts (deadline misses) |
| `captured_frames` | successful grabs |
| `capture_failures` | grab errors (also via fault injection) |
| `pool_exhaustion_drops` | acquire() failed — capture or output pool |
| `queue_drops` | try_send hit full bounded queue |
| `encoded_input_frames` | samples actually written to the MFT |
| `output_video_samples` | samples in the produced mp4 |
| `duplicated_frames` | output − input (muxer-padded slots; can be negative if input out-rates the CFR grid) |
| `wgc_no_change` | WGC polls returning no frame (static content) |
| `wgc_stale_dropped` | arrivals superseded by a newer frame in the same slot |
| `recording_wall_duration_ms` | t0 → stop, session clock |
| `output_media_duration_ms` | mp4 duration read back via SourceReader (last sample end) |
| `duration_error_ms` | |wall − media| |
| `gpu_pool_hwm` | GPU texture pool high-water mark |
| `gpu_input_path` | `"zero-copy"` / `"readback (evidence)"` / `"cpu-buffer"` |
| `readback_ms` / `upload_ms` / `colorconv_ms` | GPU↔CPU transport + NV12 conversion latency percentiles |

Duration gate: `error ≤ max(2 frame intervals, 100ms)`; plus monotonic
timestamps and no cumulative drift by construction. Functional PASS ≠
performance PASS: `capture_status` reports `OK` / `CAPTURE-BOUND`
(>1% missed slots) / `DEGRADED` (error path).

## Fault injection (test-only knobs, `SessionConfig.fault`)

`diskfull:N` (WriteSample fails at sample N — controlled disk-full
substitute, no real volume fill), `encode:N`, `capture:N`,
`diskfull-finalize`, `enc-init`. All funnel into the same ERROR →
deterministic cleanup path; `.part.mp4` evidence is preserved and
nothing unpublished gets renamed.

## Per-sample time-series

`--csv file.csv` writes t_ms,cpu,ws,private,gdi,proc_handles,threads
every 500ms — memory-growth evidence for the 5/30/60-min matrix.

## Backpressure & memory

- `FramePool` per stage, preallocated `queue_depth + margin`; `acquire`
  fails instead of growing → counted drop.
- `sync_channel(queue_depth)` between capture and encode; on full, the
  capture thread drops the frame (counted) — newest-at-input policy.
- Queue high-water mark tracked via CAS `fetch_max`.
- One memcpy per stage (BitBlt→DIB→frame; compositor writes dst once;
  one memcpy into the MF buffer).

## Output safety

- Temp file is `name.part.mp4` — keeps the `.mp4` extension because MF
  resolves the container sink BY extension (`x.part` fails
  `MFCreateSinkWriterFromURL` with "object does not exist").
- Renamed to final only after `Finalize` + mp4 read-back validation
  (duration > 0, sample count > 0 via IMFSourceReader).
- On error the `.part.mp4` remains as diagnostic evidence.

## Encoder verification

- `hw:false` → `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS=0` request.
- After the first sample, `GetTransformForStream` identifies the actual
  MFT; CLSID is matched against `encoder_table()` (name + hw flag).
- `sw` request resolved to `hw` MFT → hard error (verified_hw==Some(true)
  under an sw profile). Never silent.

## Metrics collected per session

capture/composite/encode latency (p50/p95/p99/avg/max), queue HWM, the
full split frame-accounting set above, actual capture fps
(recording-phase wall), encoder init ms, finalize ms, output bytes, mp4
duration/samples read-back, duration error + gate verdict, CPU%
avg/peak, WS avg/peak, private bytes peak, GDI handles start/end/peak,
process handles peak, thread count peak, verified encoder name,
optional 2Hz CSV time-series.

## Known limitations (documented, not claimed otherwise)

- GDI backend is monitor-scoped; BitBlt content missing on some
  GPU-only flip-model paths; no DRM content. Window capture
  is not implemented in this backend. (Cursor: composited by hand
  into GDI frames via DrawIconEx when `show_cursor` is on — WGC
  uses its native cursor flag.)
- MS H.264 software MFT does not expose its CLSID through the live
  transform → reported as `<unidentified MFT [sw]>`; hw/sw classification
  is still verified via MF_TRANSFORM_FLAGS.
- Pause/resume not in D4 scope.

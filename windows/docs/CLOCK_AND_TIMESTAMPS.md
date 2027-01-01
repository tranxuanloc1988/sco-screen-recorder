# Clock and Timestamps — canonical contract

One monotonic session clock governs every sample timestamp in a
recording. Future audio tracks MUST use the same clock — this document
is the contract.

## Session clock

- `t0 = Instant::now()` at RECORDING entry (capture thread) — plus
  `WgcCapture::start_clock()` which stores the same instant in QPC
  100ns units for WGC frame arrival times.
- Both GDI frame stamps and WGC `SystemRelativeTime` deltas resolve onto
  the same monotonic domain: Windows QPC. `Instant` on this platform is
  QPC-based, and `SystemRelativeTime` is QPC-based — no cross-domain
  translation is needed. Verified empirically: WGC runs pass the
  monotonic-timestamp + duration gates.
- `rec_end_100ns` is stored on stop; the encoder drains with it so the
  last sample's duration ends exactly at recording end.

## Frame timestamps

- `frame.pts_100ns` = real capture-completion time on the session clock
  (never `slot * interval` — see KNOWN_ISSUES #11: that compressed the
  timeline when capture ran slower than the slot).
- Slot counters are used ONLY to compute pacing deadlines
  (`t0 + slot*interval`, absolute — immune to drift, no busy-wait).
  Slots never become sample timestamps.
- WGC: slot-paced grab — the loop sleeps to the slot deadline then
  drains the frame pool to the newest arrival, so at most one sample is
  emitted per CFR slot; arrivals are never timestamped with slot times.

## Sample durations

- Encoder lookahead: sample N is written with duration
  `pts[N+1] − pts[N]` (min 1 × 100ns). The final drained sample's
  duration ends at `rec_end_100ns`.
- Therefore a missed capture slot widens the previous sample — output
  always covers the wall clock; video never runs faster than real time.
- The sink still pads remaining grid positions to keep the declared
  CFR media type: `duplicated_frames = output_samples − encoded_input`
  (positive = padded, negative = input out-rated the grid and the muxer
  coalesced — both are counted, not hidden).

## Gates (D directive)

- `duration_error_ms = |recording_wall_ms − output_media_duration_ms|`
  where media duration = last-sample end read back via SourceReader.
- PASS ⇔ error ≤ max(2 × frame interval, 100ms).
- Read-back validation also requires: duration > 0, sample count > 0,
  and strictly non-decreasing sample timestamps (`ts_monotonic`).

## Audio integration readiness

- The session clock is shared by design: when WASAPI/camera tracks land,
  their pts must be captured-time on this same `t0` domain so A/V drift
  stays bounded by capture jitter, never by clock skew.

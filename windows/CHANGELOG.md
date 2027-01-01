# Changelog — SCO Screen Recorder V3

All notable changes per milestone. **1.0.0 is the first official
release** — the owner-accepted evolution of the internal alpha line.
Phase-0 engineering work (D4–D6, tags `v3-phase0-d*-accepted`) predates
this list — see `docs/V3_MASTER_PLAN.md`.

## [1.1.0] — 2026-12-31 — free release: licensing removed

- **License system removed** — no activation, no key, no License
  section, no gate on Start or on the auto-complete rollover. The
  `license-client` dependency is dropped from the GUI; recording is
  free for everyone.
- **Minimize button hides to tray** — title-bar minimize used to park
  the window on the taskbar (inconsistent with X → tray), and every
  open path sent only `Visible(true)`/`SW_SHOW`, which does NOT
  restore a minimized window — so a minimized app could not be
  brought back ("không thu hẹp mini được"). Minimize now hides to the
  tray like X, and all show paths send `Minimized(false)` first.

## [1.0.11] — 2026-12-31 — patch release: instant stop

- **Post-stop validation is now memory-mapped** — `validate_mp4` used
  to re-read every sample of the produced file through the MF source
  reader (≈46 s on a 1.1 GB recording, blocking Stop and the
  auto-complete rollover). Our output is fragmented MP4, so a moof
  index walk on a read-only memory map now produces identical sample
  counts/timestamp stats in ~ms–sub-second while faulting only
  metadata pages; regular MP4 keeps the MF path. Stop → publish →
  next-segment rollover is near-instant, Bandicam-style.
- **Toolbar drag fixed** — `drain_queued_input` kept pulling
  WM_MOUSEMOVE/LBUTTONUP out of the OS modal move loop a toolbar
  StartDrag depends on, so the capsule never moved; the drain now
  yields whenever the mouse is captured. Default seat moved onto the
  taskbar band (bottom-left, resting over it) and dragged-in-band
  positions now restore instead of being clamped back.

## [1.0.10] — 2026-12-16 — patch release: filenames + crash forensics

- **Readable output names** — `SCO-OTAVN-rec-20261216-171702.mp4`
  (local YYYYMMDD-HHMMSS, sortable in Explorer) replaces the
  unix-seconds stem; same-second collisions get a `-N` suffix.
- **SEH crash dumper** — a vectored exception handler writes
  `logs/crash-<pid>-<ts>.dmp` + a `SEH FATAL: rip=…` line before the
  process dies, finally catching the recurring 0xc0000005 silent
  crash in the act.

## [1.0.9] — 2026-12-16 — patch release: resilience + file repair

Two stability lessons from the owner's real sessions (a BitBlt transient
killed a recording; a 0xc0000005 crash left a 2.8 GB fMP4 salvage).

- **Transient grab tolerance** — a single BitBlt/WGC grab failure
  (secure desktop/UAC, screen lock, display driver flip) dropped the
  whole session before; now the slot is skipped and the media-clock
  gap widens the previous frame. Only a sustained >5 s outage errors
  the session; window-closed / monitor-gone stays deferred-fatal.
- **bdfix-style repair** — `media-encoder::remux` converts a
  fragmented MP4 (incl. crash-truncated tails) into a regular MP4
  playable everywhere: `recorder-cli --repair file.mp4`, a "Sửa"
  button on history entries, and automatic background remux after the
  startup salvage path — fMP4 crash-safety while recording, regular
  MP4 compatibility after. Verified on a live 2.8 GB, 67-minute
  salvage (13 391 fragments, decodes at start/mid/end).

## [1.0.8] — 2026-12-16 — patch release: exit-path observability

Post-mortem of the "app exited after rollover" report: the
auto-complete rollover itself worked correctly (fired at the armed
60-minute limit — the value in settings at session start), the 1.15 GB
segment published cleanly and the next segment started ~46 s later.
The process exit ~20 min later was a clean quit, not a crash — but no
quit path logged anything, making it indistinguishable from one.

- **Exit-path logging** — `request_quit` now logs its source
  (`tray` / `toolbar`) and whether a session was active; the
  drain-close (`quit_after_stop`) and window-X allowed-close paths
  log their reason too.
- **Startup version line** — `version=` + exe path at `sco-gui
  start` so logs identify which build produced them.
- **Armed auto-complete config logged** at every session start
  (mode / limit / after) — the value the segment actually ran under,
  not just what's in settings now.
- **`ac_time_txt` default** was the seconds-era `"3600"` — under
  minutes semantics that meant 60 hours; now `"120"`.

## [1.0.7] — 2026-12-16 — patch release: tray identity + quit paths

Tray icon dedupe, a log-folder shortcut in Advanced, and a real exit
path on the floating SCO REC bar.

- **Stable tray icon identity (NIF_GUID)** — the tray icon was keyed
  by (hWnd, uID), so every launch's fresh hwnd minted a new cached
  entry under Settings ▸ Personalization ▸ Taskbar ▸ other system
  tray icons and visibility toggles never stuck. `NOTIFYICONDATAW`
  now carries a fixed `guidItem` (`TRAY_GUID` in
  `crates/sco-gui/src/tray.rs` — never change it) in every `NIM_*`
  call, so the identity survives restarts, hwnd generations and
  TaskbarCreated re-adds. Idle/fallback tooltip is the stable
  "SCO Screen Recorder V3"; the icon is added visible (no
  `NIS_HIDDEN`) and `NIM_DELETE` still runs on WM_DESTROY + pump
  exit. OS caveat: Windows still caches one Settings row per exe
  path — stale rows minted by earlier builds are dead cache, not
  live icons (KNOWN_ISSUES).
- **Log folder in Advanced** — the Advanced tab now shows the
  resolved log directory (`sco_log::log_dir()`) with an **Open
  folder** button (VI: "Mở thư mục") that creates the dir if needed
  and opens it in Explorer — same affordance as the history list.
- **Toolbar right-click menu + power chip** — a tray-hidden SCO REC
  bar previously had no exit path (orphan window). Right-click
  anywhere on the bar (raw secondary-click flag — chips win widget
  attribution) flips the bar into a menu face with the same
  **Open app / Exit** pair the tray offers; an egui Popup/Area is
  clipped to the 34pt viewport so the menu lives inside the bar.
  A tiny painted power chip on the idle face is a visible quit
  affordance. Exit reuses `request_quit` (stop → drain → close) —
  identical to tray Exit mid-session.

## [1.0.6] — 2026-12-16 — patch release: auto-complete limit unit → minutes

The "Auto Complete Recording" **By time** limit now takes **minutes**
(VI: "phút") instead of seconds — the previous seconds input made the
common 1-hour case read `3600`, which was error-prone to edit.

- Input field, unit label, and armed hint (`auto-stop @ N min`) all
  show minutes; the value is converted back to seconds internally
  (`GuiSettings.auto_complete.limit_secs` unchanged — settings files
  stay compatible, an existing `3600` shows as `60`).
- Field semantics: default `60` (min) when unparsable/empty; on load
  the stored seconds are floored to whole minutes (`/60`, min `1`);
  the trigger check multiplies the entered minutes by 60 000 ms.
- By file size (MB) is unchanged. No other behavior change.

## [1.0.5] — 2026-12-16 — patch release: auto-complete recording (segment rollover)

Bandicam-style "Auto Complete Recording" — a new group on the Output
tab (VI: "Tự động kết thúc"), persisted as `GuiSettings.auto_complete`:

- Enable checkbox + mode combo **By time / By file size** + numeric
  limit (seconds, default 3600 / MB, default 2048) + after-action
  combo **Start a new recording / Stop only / Stop & exit app**.
- The check runs in the GUI update loop only while the session is
  RECORDING (never PAUSED — the media clock and encoder are frozen
  there; never during countdown/PREPARING). By-time uses the engine
  media clock (`Session::recording_ms` — the same source the toolbar
  timer shows); by-size stats the live `<stem>.part.mp4` byte count
  (the mic2 `.m4a` is not counted — see KNOWN_ISSUES).
- **Start a new recording** = GUI-level rollover: the finished file
  publishes, then a fresh session starts with the same config and a
  new timestamped name — rec-A.mp4, rec-B.mp4 … Runtime verified:
  60 s limit → 3 segments (~60 s media each), publish→new-session gap
  ≈230 ms (media gap ~1-2 s by design, documented). **Stop only**
  verified: 2 MB size limit fired once, single file, no restart.
  **Stop & exit** verified: file published, app quit after finalize.
- Each segment lands in the recording history individually; the armed
  state shows a small `auto-stop @ <limit>` hint under the minimal
  recording timer. The group is locked while a session is live.
- Edge handling: the after-action fires exactly once per issued
  limit-stop (re-armed when the new session starts); a rollover
  restart that fails surfaces a normal status error — no silent loop;
  the license check is evaluated without re-prompting the activation
  dialog. `BySilent` mode and shutdown/hibernate after-actions are
  intentionally out of scope (KNOWN_ISSUES).
- **License gate-off + test fix** — `UNLICENSED_RECORD_ALLOWED` was
  already flipped to `true` in the shipped 1.0.4 binaries
  (commit `32c62d0`: gate stays off until the SCOVN license server is
  deployed — unlicensed installs CAN record; flip back to `false` to
  enforce). This release adds the matching test fix: the license
  policy test now asserts `allows_recording() ==
  UNLICENSED_RECORD_ALLOWED` instead of hard-coding `false`, so the
  gate passes under either policy.

## [1.0.4] — 2026-12-16 — patch release: camera init fast path + dead-click fixes

Camera init fast path: native media type, no video-processor
negotiate.

Root cause (measured with new `cam-probe`): on the vid_0c45 USB
camera, `ActivateObject` ≈68 ms, source-reader creation ≈2 ms, and
native-type enumeration ≈0 ms — the ~19-22 s stall lived entirely
inside `SetCurrentMediaType(RGB32 …)` through the source reader's
video processor (22 s cold; repeated requests degrade the driver to
54 s/108 s). A `SetCurrentMediaType` of a NATIVE type returns in ~1 ms
and the first frame lands in ~0.5 s — Bandicam-class open latency.

- capture-camera no longer requests RGB32 via `MF_SOURCE_READER_
  ENABLE_VIDEO_PROCESSING`. It enumerates native types (bounded,
  sub-ms), picks the smallest uncompressed frame ≥ max(640, want_w)
  at ≥10 fps — NV12/YUY2/I420/IYUV/YV12/RGB24/RGB32 — sets it directly
  (~1 ms), and converts to BGRA in software. Cameras whose native
  list is compressed-only (MJPG…) still take the legacy
  video-processor RGB32 negotiate as fallback.
- `cam-probe` diagnostic binary added (`cargo run -p capture-camera
  --bin cam-probe`): per-step init timing + strategy comparison
  (RGB32 request vs native pick vs no-negotiate) per camera.
- Measured after fix on this machine (cam-probe `[L]` = real
  `CameraCapture::new` ready_ms): vid_0c45 **570 ms** to first frame
  (was ≈22.5 s), control "Web Camera" vid_1bcf **328 ms** (was ≈2.1 s).
  Live GUI session on vid_0c45: `preparing=483ms`, camera ~29.7 fps,
  preview lag avg ≈16 ms — the warm-handoff gate no longer waits.
- **GUI dead clicks — input-queue starvation fix** — recording with
  the root window hidden made every floating-toolbar click dead.
  Windows retrieves POSTED messages before hardware INPUT (MSDN
  `GetMessage` order) and winit interrupts its `PeekMessage` dispatch
  after every `RedrawRequested`, so the ~30 Hz hidden-root `WM_PAINT`
  pump plus ~30 Hz repaint-proxy posts starved mouse/keyboard input
  for tens of seconds. `update()` now drains the input ranges
  (keys/mouse + `WM_INPUT`) with a filtered `PeekMessage` at the top
  of the pass — filtered retrieval bypasses the posted backlog; winit
  buffers the re-entrant window events and egui sees them next frame.
- **GUI dead clicks — mouse-fx overlay `HTTRANSPARENT`** — the
  layered click-halo overlay answered default hit-testing, so its
  semi-transparent pixels swallowed clicks for other processes'
  windows (`WS_EX_TRANSPARENT` only yields to same-thread siblings).
  The overlay wndproc now returns `HTTRANSPARENT` (-1) on
  `WM_NCHITTEST` — the hard pass-through guarantee.

## [1.0.3] — 2026-12-15 — patch release: permanent WriteSample wedge fix + mic2 → AAC .m4a

Owner log evidence: a 1080p30-sw GDI+CPU+SwMft session with
mic+mic2+cam wedged at t≈334s — `written` frozen at 3706 for ~13 min
while `captured`→24113 (`qdrop`→20400); the sink-writer `recv`
statistic froze while `processed` kept climbing — a `WriteSample`
parked in MF throttling that never returned.

- **Audio pump decoupling (root-cause fix)** — `WriteSample(audio)`
  now runs on a dedicated pump thread via a cloned `IMFSinkWriter`
  COM handle (`Sink::audio_handle()`). The fMP4 mux interleaves A/V
  and stops requesting video when audio lags: a parked video write on
  the shared thread starved audio into a self-deadlock — that
  coupling is gone. Mixer blocks ride a bounded 64-block channel;
  overflow drops (`audio_pump_drops` report field) instead of
  blocking the encoder thread. The pump spawns only after the first
  committed video sample (the dxgi→readback reopen window closes), so
  its handle can never target an abandoned writer, and is joined
  before `Sink::finish`.
- **WriteSample instrumentation** — every call stamps stream/pts/
  start into a shared `WriteDiag` (`ws=V:pts/parked` on the 30 s
  `[stats]` line); calls returning after >500 ms are logged with the
  sample pts. A parked call that never returns is now visible —
  the exact evidence the owner log lacked.
- **Stall watchdog + fast-salvage stop** — a `stall-watch` thread
  latches `enc_stalled` when a WriteSample parks >10 s or `written`
  freezes >10 s while input arrives (`stalled=1` on `[stats]`,
  `encoder_stalled` in the report, `Session::encoder_stalled()` for
  the GUI). Stop budgets: `enc.join()`/`Finalize` 30 s each (was
  90/60); stalled → 5 s/10 s, then the playable fMP4 fragment is
  kept and the session errors out instead of hanging STOPPING.
- **Backup mic: `.mic2.wav` → `.mic2.m4a` (AAC 128 kbps)** — the
  raw-PCM WAV ran ~11.5 MB/min (owner saw ~296 MB); the AAC m4a is
  ~1 MB/min at the device's native rate/channels on the same
  pts-aligned timeline. Written as fragmented mp4 via a new
  audio-only `media_encoder::AudioSink`
  (`MFCreateFMPEG4MediaSink`, regular-mp4 fallback logged) so a
  killed session leaves a playable `.mic2.part.m4a` that startup
  recovery publishes by rename (legacy `.mic2.part.wav` salvage
  retained). Same publish contract: `.part` → rename after the mp4
  publishes. `recorder-cli` report field renamed `mic2_wav`→`mic2_m4a`;
  GUI strings updated. Verified: 25 s session → m4a 429 KB
  (~1.03 MB/min), `mic2_dur_ms=25143` vs video `25133`; kill-test
  orphans salvaged on next launch.
- **fmt**: `license-client/examples/mint.rs` reformatted (gate was
  failing on it).

## [1.0.2] — 2026-12-15 — patch release: license activation + recording-time fixes

- **Owner bug batch (v1.0.1 recording-time reports)** — four fixes:
  - Fix: mouse-fx overlay could sink below other topmost windows and
    the taskbar — the `toolbar-topmost-watchdog` thread now also
    resolves the `SCO Mouse FX` hwnd and re-issues HWND_TOPMOST while
    it is VISIBLE (no SWP_SHOWWINDOW — the hwnd stays cached while fx
    is off; force-showing it would flash a stale halo). Verified live:
    overlay ranks above camera preview + toolbar + Shell_TrayWnd.
  - Fix: "Stop does nothing" — a wedged session sat in `state=
    STOPPING` for >12 min inside `enc.join()`: the encoder thread's
    drain ends in throttled `IMFSinkWriter::WriteSample` calls, and a
    drowned SW-MFT queue can park one call permanently. The join and
    `Sink::finish` (same MF call class) now run on helper threads
    with 90 s / 60 s bounds + 15 s heartbeat logs; on timeout the
    playable fMP4 fragment is kept (renamed when the wedged writer
    releases the file) and the session ends as an error naming the
    artifact instead of hanging. Sub-stage `[stop] enc:` logs
    (audio-tail flush, last WriteSample) pinpoint any future wedge,
    and the audio flush emits silence in ≤5 s blocks instead of 20 ms
    ones — a starved audio path no longer costs thousands of blocked
    WriteSamples on the way out. Verified: 31 s + 61 s live sessions
    stop in ~640/780 ms.
  - Fix: recording view had no way back to the tray — new "Hide"
    button on the minimal recording view (same Visible(false) path as
    close-to-tray; the hidden-root pump keeps toolbar/tray/hotkeys
    alive). The X button during a live session now ALWAYS hides to
    tray regardless of the close-to-tray setting — quitting
    mid-write would kill the session; tray "Exit" still quits
    cleanly (stop → finalize → close).
  - Fix (hardening): a persisted toolbar position parked inside the
    taskbar/app-bar band (the exact shape of the fixed "toolbar
    nowhere on screen" bug) now restores at the default anchor — the
    restore check uses the monitor WORK area and requires the whole
    34 px capsule to clear the band. Verified live: a band-parked
    saved position restored at bottom-left default.
  - Note on "toolbar missing in screenshot": all recorder windows are
    `WDA_EXCLUDEFROMCAPTURE` **by design** (they must not land in
    recordings) — screenshots/screen-captures cannot contain them.
    The toolbar was live-verified present + interactable on the
    physical screen during the wedged session (topmost band rank,
    WindowFromPoint hits, drag moves it).
- **License management (client side)** — new `license-client` crate +
  a "License" settings section: Email + activation key →
  `POST {base}/activate` on the SCOVN backend binds the key to
  `sha256(MachineGuid)` (1 key = 1 device) and returns a signed
  Ed25519 token persisted to
  `%LOCALAPPDATA%\sco-screen-recorder-v3\license.json`. Verification
  is fully offline (embedded public key); a background `/verify` can
  revoke, unreachable servers fall back to a documented 30-day grace.
  Unlicensed installs cannot record (`UNLICENSED_RECORD_ALLOWED`).
  Server contract + CI4 sketch: `docs/LICENSE_SERVER.md`; dev keypair:
  `docs/LICENSE_DEV_SIGNING_KEY.md` (rotate for production).

## [1.0.1] — 2026-12-15 — patch release: P0 reliability + MSIX packaging

Owner-reported P0: no diagnostic log (the `windows`-subsystem GUI loses
all stderr), a suspected memory leak killing long sessions
(`RADAR_PRE_LEAK_64` in Event Log), and killed sessions leaving
unrecoverable `.part.mp4` orphans (regular mp4 has no moov until
Finalize).

- **Persistent rolling file logger** — new `sco-log` crate:
  timestamped lines to
  `%LOCALAPPDATA%\sco-screen-recorder-v3\logs\sco-v3-<date>.log`,
  per-line flush, ~20 MB per-file roll + 10-file retention, panic hook
  (payload + file:line) in both binaries. All diagnostics in
  recorder-core, capture-audio, capture-camera, wavout, tray and
  settings now route through `sco_log::slog!` (stderr + file).
- **30 s session telemetry** — the existing 2 Hz procstats sampler now
  emits a `[stats]` line every ~30 s during recording:
  `ws_mb/priv_mb/gdi/handles/threads` plus pipeline
  `queued/qhwm/captured/written/qdrop/pdrop`; the encoder thread logs
  `IMFSinkWriter::GetStatistics` (received/processed/queued KB/
  outstanding) on the same cadence — the direct instrument for the
  memory-growth hunt.
- **Memory: sink-writer throttling re-enabled** — the sink writer is
  created with `MF_SINK_WRITER_DISABLE_THROTTLING = 0`. With throttling
  OFF the writer accepted samples faster than the MFT/mux drained them
  and multi-MB MF sample buffers accumulated unboundedly — the growth
  signature RADAR flagged. With throttling ON an overloaded encoder
  back-pressures the encoder thread and the BOUNDED capture→encoder
  queue drops the newest frame (`queue_drops`) instead — bounded
  memory by design. Verified: 5 min 720p30 session, `queued` stayed
  ~3.6 MB / `outstanding` ≤2 and ws_mb flat.
- **Crash-safe container: fragmented MP4** — recordings now write via
  `MFCreateFMPEG4MediaSink` (mf.dll) over an `IStream` byte stream
  (`SHCreateStreamOnFileEx` + `MFCreateMFByteStreamOnStream` —
  `MFCreateFile` rejects every URL form on this path) with
  `MFCreateSinkWriterFromMediaSink`. moov + every completed moof
  fragment land on disk as samples flow, so a hard-killed `.part.mp4`
  plays to the last fragment. If the fMP4 sink can't be created the
  sink falls back to the regular mp4 container — LOUDLY logged, never
  silent. The negotiated container is reported in the session log
  (`sink open: container=fmp4`).
- **Startup `.part` recovery** — `recorder_core::recovery::
  recover_output_dir` runs at GUI startup (App::new) and on every
  recorder-cli launch: `*.mic2.part.wav` gets its RIFF/data header
  sizes patched (same math as WavWriter::finalize) and publishes to
  `.mic2.wav`; a fragmented `*.part.mp4` publishes by rename; a
  non-fragmented orphan is kept in place and reported unrecoverable.
  Salvaged files land in the GUI history list with status
  `RECOVERED`, and every outcome is logged.
- `validate_mp4` tolerates a missing `MF_PD_DURATION` (absent on a
  killed fMP4 — duration falls back to last-sample coverage).
- **WASAPI readiness gate no longer hangs on idle loopback** (owner
  report — `--mic`/`--system-audio` sessions timed out after 30 s and
  left dead `.part.mp4` orphans). Root cause, measured with the new
  `capture-audio --bin audio-probe` diagnostic (per-endpoint init-step
  timing + packet watch): a Started loopback endpoint on a silent
  desktop delivers ZERO packets — the event never fires until audio
  plays — while every mic streams ~100 packets/s even in silence.
  Requiring a packet from every endpoint made system-audio sessions
  unstartable without playback. Fixes:
  - capture-audio primes each stream with one `GetBuffer` right after
    `Start()`: an idle-but-healthy loopback answers `Ok` (empty) →
    `AudioCapture::primed()` is the loopback readiness proof; mic
    endpoints still must deliver a real packet. Verified on this
    machine: gate clears in ~200–470 ms (was a guaranteed 30 s
    timeout), and loopback packets arrive mid-recording the moment
    audio actually plays.
  - Post-start stream failures (e.g. `GetBuffer` device-invalidated)
    publish to `AudioCapture::fatal_error()` — the gate fails fast
    naming the endpoint instead of waiting out a timeout on a dead
    thread.
  - Audio readiness gets its own 8 s deadline (was the shared 30 s);
    the timeout error names each still-silent endpoint by friendly
    name ("audio endpoint 'Loa-Samsung (loopback)' ...").
  - `AudioCapture::new`'s init handshake is bounded by a 10 s
    `recv_timeout` — a wedged `Activate`/`Initialize` (dead driver)
    becomes a named PREPARING error instead of silently blocking the
    scoped init join forever.
  - Every init/stream error is prefixed with the endpoint label
    ("\<friendly name\> (mic|loopback)").
- **Camera preview is near-realtime** (owner report — the floating
  preview visibly lagged vs Bandicam's near-instant). Each `CamFrame`
  now carries the capture `Instant`; the GUI measures and logs
  `[cam-preview] frames=… lag_ms avg=… max=…` every ~5 s. Fixes:
  - `preview_tex` uploads only on a FRESH `frames()` publish and
    requests an immediate repaint — the preview cadence locks to the
    camera rate instead of a fixed 70 ms (~14 fps) poll; the trailing
    poll ceiling dropped to 33 ms.
  - The hidden-root WM_PAINT pump runs at ~30 Hz while a live preview
    texture is wanted (`root_hidden_fast`) — previously a hidden root
    (incl. the default hide-on-record) throttled the preview to the
    10 Hz housekeeping rate.
  - Measured on this machine (USB Camera): capture→texture lag
    avg ~20 ms / max <50 ms at ~29.7 fps — under the ~100 ms
    glass-to-glass target once present time is added.
- **MSIX packaging** — `packaging/msix/` (AppxManifest + Store tile
  assets) + `scripts/package-msix.ps1` pack the desktop-bridge
  full-trust bundle via the SDK `makeappx.exe` under the reserved
  Store identity (`SCOVN.SCOScreenRecorder`); `-SelfSign` dev-signs
  for local sideload. Submission flow + packaged-runtime notes in
  `docs/STORE_PUBLISH.md`.
- Verified: `recorder-cli` killed with TerminateProcess mid-recording
  left an 8.9 MB `victim.part.mp4`; relaunch salvaged it to
  `victim.mp4` — IMFSourceReader read-back 746 samples / 24.9 s,
  monotonic. Unit test `fmp4_survives_unfinalized_drop` covers the
  drop-without-Finalize case.

## [1.0.0] — 2026-12-11 — first official release (owner-accepted alpha line)

Owner accepted the build after hands-on testing (toolbar, branding,
mouse effects, backup mic, camera preview, stop latency). Shipped as an
Inno Setup installer
(`dist/sco-screen-recorder-v3-1.0.0-win64-setup.exe`, non-admin —
installs to `%LOCALAPPDATA%\Programs\SCO Screen Recorder V3` with Start
Menu + optional Desktop shortcut) and a portable zip
(`dist/sco-screen-recorder-v3-1.0.0-win64-portable.zip`) via
`scripts/package-alpha.ps1`.

Everything since `0.6.0-alpha.1`:

- Camera overlay upgrade: 5 shapes (incl. center-cropped 1:1), 9-anchor
  grid + custom rect, border ring, mirror, and a floating **live camera
  preview** viewport — now frameless/transparent with a
  window-region clip matching the overlay shape, painted resize grip,
  hover pin/close chips, drag-to-move; shows the composited overlay
  (mirror/shape/border) while recording without grabbing the device.
- **Live mouse-effects overlay** in the preview window plus compositor
  mouse fx in the output: cursor halo (color/radius/opacity), scaled +
  tinted cursor, left/right click ripples mapped through the same
  screen→output transform (dropped outside the capture area).
- **Icon toolbar**: unified per-state faces
  (`[●REC][Mic][Audio][Camera][Out][Settings]` idle / red dot + MM:SS +
  Pause/Mic/Cam/Stop live), auto-fit width, always-on-top watchdog
  thread, capture-excluded (WDA_EXCLUDEFROMCAPTURE — verified zero
  toolbar pixels in monitor captures).
- **Branding**: header/footer PNG banners (`overlay|reserve` layout,
  opacity/height/align), bundled SCO HOS preset + user profiles,
  Branding tab with live canvas preview; rendered last in the frame
  pipeline so nothing overdraws them.
- **Backup mic → separate `.mic2.wav`** (`--mic2`, GUI Audio tab):
  second WASAPI endpoint recorded alongside mic1, written to a
  sibling PCM wav on the session timeline (native device format,
  `.part.wav` publish semantics mirroring the mp4).
- **Stop latency fix**: overlapped aux-device teardown with encoder
  drain + early WGC/audio stop — Stop→completed ≈307 ms on a 10 s
  cam+mic+system session; every stop path flips the UI synchronously.
- **Recording readiness gate** (P0): RECORDING arms only after screen
  probe frame + camera first frame + audio packets + encoder init —
  no audio-only head, no late webcam, no white first frames.
- Configurable **output filename prefix** and an **output-folder
  picker** (folder browse dialog) in Settings ▸ General.
- GDI-path cursor rasterized into frames; camera warm-capture handoff
  kills the ~19 s USB-negotiate PREPARING stall; WGC last-frame replay
  keeps overlays animating on static screens; auto-hide-to-tray on
  record; tray state badges + localized context menu; VI font fix.

The milestone sections below were written while these were unreleased;
they are all part of 1.0.0.

## [1.0.0] — Engine+GUI: backup mic → separate .mic2.wav

- Feat: secondary/backup microphone (`SessionConfig::audio_mic2` +
  `audio_mic2_volume`, CLI `--mic2 [ID] --mic2-vol N`, GUI Audio tab
  "Backup mic" checkbox + device combo + gain slider). A second
  WASAPI capture endpoint records alongside mic1 but is NOT mixed
  into the mp4 — a dedicated drain thread writes it to
  `<stem>.mic2.wav` next to the video (PCM s16, NATIVE device
  rate/channels declared in the WAV header — no resample). Chunks are
  serialized at their session pts so capture gaps become zero-fill and
  the wav duration tracks the video; pause/cancel semantics come free
  from the shared session pause flag + t0 arming (mic2 joins the
  PREPARING readiness gate like mic1 — 30s timeout = clear error;
  init failure names the device, never silently dropped). Publish
  mirrors the mp4: media lands in `<stem>.mic2.part.wav`, the header
  is finalized at drain end, and the rename happens only after the
  mp4 `.part.mp4`→`.mp4` rename succeeds — a session error leaves a
  playable `.part.wav` as evidence. New `SessionReport` fields:
  `audio_mic2_path`, `audio_mic2_samples`, `audio_mic2_duration_ms`,
  `audio_mic2_dropped` (CLI prints `mic2_*` line).
- GUI: persisted `mic2_enabled` / `mic2_device` (endpoint id) /
  `mic2_volume` in gui-settings.json; i18n keys mic2/mic2_device/
  mic2_gain/mic2_note EN+VI.
- Verified on dev box (4 mic endpoints): 8s wgc-gpu-hw-720p30 session
  mic1+mic2+sys → mic2_test.mic2.wav = 391754 frames @48kHz stereo,
  8161ms vs video 8133ms; ffprobe pcm_s16le; non-silent samples.
  Bogus mic2 id → `ERROR backup mic '{id}': GetDevice: Element not
  found.` before recording starts.

## [1.0.0] — GUI: branding + mouse tabs, toolbar auto-fit

- Feat: new sidebar section **Branding / Nhận diện** (after Webcam).
  Profile system in gui-settings.json — `None` (off), the bundled
  `SCO HOS` preset (header/footer PNGs copied into
  `crates/sco-gui/assets/` and staged next to the exe by
  `package-alpha.ps1` into `assets\`), plus user profiles
  (new/rename/duplicate/delete). Per banner: enable, file (COMDLG32
  `GetOpenFileNameW` picker → copied into
  `%LOCALAPPDATA%\sco-screen-recorder-v3\assets\`), decoded
  thumbnail+dims, height auto/manual, opacity, keep-aspect, h-align;
  layout `overlay|reserve` (default reserve); live canvas preview
  reusing the webcam canvas idiom. Maps to
  `SessionExtras.branding` (`Session::start_with`) — paths resolve
  settings → app assets dir → exe-dir assets, unresolved file aborts
  Start with a named error.
- Feat: new sidebar section **Mouse / Chuột** — show cursor (moved
  here from General), cursor scale 50–250% + tint, highlight halo
  (color/radius/opacity, default yellow 32px 25%), left/right click
  rings (colors #FF0000/#0078FF, size 50–200%, duration 100–1000ms
  default 350). Live animated preview: checkerboard + cursor + halo
  + ripples on the same progress curve as the compositor. Click
  sound is out of scope. Maps to `SessionExtras.mouse_fx`; any real
  effect on → compositor path (native WGC cursor capture off inside
  the engine), everything off → legacy native path keeps
  `show_cursor`. Per-tab Restore defaults.
- Feat: toolbar width AUTO-FITS the laid-out chips — per-frame
  `ViewportCommand::InnerSize` to content measurement; fixed
  per-face widths and the trailing empty bar are gone. Default
  position raised 5px (work-area bottom margin 7→12px). Compact
  chips (Cam label, ⚙ settings) with i18n full-name tooltips;
  always-on-top watchdog, drag, persist, off-screen snap and DPI
  behavior unchanged.
- i18n: sec_mouse/sec_branding + 40 keys EN+VI. Dirty/Apply/Cancel
  covers all new fields; bundled preset is re-seeded if a settings
  file loses it.

## [1.0.0] — Engine: branding banners + mouse effects

- Feat: video branding header/footer banners (`SessionExtras::branding`,
  CLI `--brand-header FILE --brand-footer FILE --brand-layout
  overlay|reserve --brand-opacity N --brand-height N`). PNG/JPEG/WebP
  decoded via `image` crate in PREPARING — a missing/corrupt file is a
  hard error naming the file, before recording starts. `overlay` draws
  the banner alpha-blended over the content edge; `reserve` shrinks the
  screen into a letterboxed band between the two banner strips
  (`CpuCompositor::new_viewport` sub-rect). Banners render LAST in the
  frame pipeline so nothing (camera, fx) can overdraw them.
- Feat: compositor mouse effects (`SessionExtras::mouse_fx`, CLI
  `--mouse-highlight --mouse-clicks`): yellow cursor halo, live cursor
  rasterized to BGRA via two-pass DrawIconEx (WGC native cursor is
  disabled and the GDI baked cursor skipped when this is on — no
  double-draw), and click ripples — expanding blue/red rings on
  left/right button-down captured by a `WH_MOUSE_LL` hook on a
  dedicated pump thread (bounded queue, down-events only, nothing
  persisted). Cursor position and click points map through the same
  transform the pixels took (`map_screen_to_output` + monitor
  `src_origin` + `content_rect`), so fx track the cursor exactly under
  scaling/letterboxing/reserve-space and are dropped outside the
  capture area.
- Fix: WGC static-screen freshness — `capture-wgc` retains the last
  frame (`replay_last`) and the capture loop injects it per slot while
  overlays are active, so mouse fx and the webcam overlay keep
  animating when the screen emits no new frames. This also resolves
  the known "webcam PiP freezes on static screens under WGC" issue.
- Render order per frame (unified CPU BGRA overlay stage): canvas →
  screen → mouse highlight+cursor+click rings → webcam overlay →
  header/footer banners. A GPU-composited frame is read back into CPU
  pixels whenever any overlay is active (`gpu_input_path` reports the
  route); the pure-GPU path is untouched with everything off.
- Report: `branding=` descriptor, `mouse_fx=` descriptor,
  `mouse_clicks=` count (mapped in-capture-area button-downs).
- Verified live (720p20, debug build): reserve+overlay banner frames
  via ffmpeg extraction, GPU-compositor overlay path, halo+cursor
  tracking, left/right ripples animating in output, static-screen fx
  animation (wgc_stale replays), missing-file hard error. GUI wiring
  follows separately — the GUI keeps calling `Session::start` and is
  untouched by this change.

## [1.0.0] — Toolbar always-on-top enforcement

- Fix: floating toolbar could be covered by other always-on-top
  windows indefinitely — the 2s `raise_topmost` re-assertion lived
  inside `apply_native_fixups`, which only runs while `App::update`
  runs. egui is event-driven: an idle bar (or any repaint stall —
  hidden-root pump losing its HWND after a winit window recreation,
  event-loop stall) never re-raised, so a competing WS_EX_TOPMOST
  window covered the bar permanently (reproduced live: zero re-raises
  over 5.5s under a foreign topmost window). Z-order enforcement is
  now owned by a dedicated `toolbar-topmost-watchdog` thread that
  re-resolves the toolbar HWND by exact title + pid every ~250ms and
  unconditionally re-issues `SetWindowPos(HWND_TOPMOST)` —
  `SWP_ASYNCWINDOWPOS|SWP_NOACTIVATE|SWP_NOMOVE|SWP_NOSIZE|
  SWP_SHOWWINDOW`, so it is repaint-independent, thread-safe,
  focus-free, and resurrects the bar even if it ends up hidden. A
  swapped HWND (recreated viewport) also gets WDA_EXCLUDEFROMCAPTURE
  re-applied in the watchdog AND in `apply_native_fixups` (new
  `tb_hwnd` latch) — previously the post-create latches stayed
  `true`, so a recreated bar would have leaked into recordings.
  Verified live: idle toolbar + foreign topmost window over it →
  bar re-asserts band-top within ~0.5s (previously: never);
  maximized browser + normal cover window while recording → bar
  still owns every pixel.

## [1.0.0] — Toolbar Out button, auto-hide, GDI cursor, camera handoff

- Feat: "Out" chip on the floating toolbar — idle face `[●REC][Mic]
  [Audio][Camera][Out][Settings]`, recording/paused faces gain the
  chip before Stop. Opens the output folder via the same ShellExecuteW
  path as the history panel (hover shows the resolved dir); works
  while a session is live so a finished mp4 can be checked without
  un-hiding the window. Face widths 360→410 (idle) / 420→470 (live).
- Feat: `hide_to_tray_on_record` (default ON, Settings ▸ General).
  On the PREPARING→RECORDING edge the settings window goes to the
  tray via the existing `Visible(false)` + `root_hidden` path — the
  hidden-root WM_PAINT pump keeps toolbar/tray/hotkeys alive.
  Deliberately NOT at Start: PREPARING progress and readiness-gate
  errors stay visible; only a session that actually records hides.
- Fix: mouse cursor missing in GDI-path recordings. BitBlt never
  captures the pointer, so `GdiCapture::grab(dst, draw_cursor)` now
  rasterizes the live cursor into the DIB post-BitBlt via
  `GetCursorInfo` + `DrawIconEx` (native rendering — alpha cursors
  blend, XOR/mono cursors invert), positioned at
  `ptScreenPos − hotspot − monitor origin`. Only on the GDI backend
  and only when `show_cursor` is on — WGC keeps its native
  `SetIsCursorCaptureEnabled`. Runtime-verified:
  `grabbed_frame_contains_drawn_cursor` parks the pointer at monitor
  center and pixel-diffs a plain vs cursor grab.
- Fix: ~20 s PREPARING stall on slow USB cameras (e.g. vid_0c45).
  The GUI now keeps ONE warm `CameraCapture` per selected device —
  opened on a worker the moment the webcam toggle flips on (preview
  visible or not) — and hands it to `SessionConfig::camera_warm` at
  Start. The session adopts the feed when the device id matches
  (else fresh open), so the readiness gate sees camera frames
  immediately instead of paying a second ~19 s MF negotiate.
  `CameraCapture` exposes `device_id()`/`pending()`/`alive()` for
  the match check; dead/mismatched feeds are never adopted.

## [1.0.0] — Toolbar visibility + status-line fixes

- Fix: floating toolbar invisible while recording. The 0127523 park
  position (raw monitor bottom − 7px) placed the whole 34pt capsule
  INSIDE the taskbar band; the never-activated toolwindow sinks to
  the bottom of the topmost z-band, so the opaque taskbar painted
  over it entirely. Verified via FindWindowW/GetWindowRect/z-order
  probe: HWND existed, WS_VISIBLE + WS_EX_TOPMOST set, but ranked
  below Shell_TrayWnd and fully inside 0,1032–1920,1080. `Monitor`
  now carries the rcWork rect; the bar parks above the work-area
  edge, and a 2s `SetWindowPos(HWND_TOPMOST)` re-raise keeps it on
  top of the band (the style bit persists but band order does not).
- Fix: stale "Đang khởi tạo thiết bị…" status for the whole
  session. `poll_session` only repainted on Recording; the
  preparing/countdown status text was never handed back — the
  minimal-view status line kept showing it above the running timer.
  Poll now edge-detects state transitions and restores
  "Đang ghi → path" on the PREPARING→RECORDING edge (and "Đang
  lưu…" on the way to STOPPING/FINALIZING).
- Face widths widened to fit all chips at both locales (idle
  280→360pt, preparing 340→360, live 360→420) — the idle
  "Settings"/"Cài đặt" chip was clipped at the window edge.

## [1.0.0] — Floating toolbar unification + capture exclusion

- Toolbar reworked to one face per session state (owner mockup):
  idle `[●REC][Mic][Audio][Camera][Settings]` (capture-mode chips
  removed — mode/target stays in Settings ▸ Video); recording
  `[red dot][MM:SS][Pause][Mic][Cam][Settings][Stop]`; paused swaps
  in amber dot + green Resume; preparing/countdown shows readiness
  text (`Session::preparing_status` — "waiting for: camera…") or the
  countdown + Cancel (early stop is honored by the readiness gate),
  no timer; stopping/finalizing shows "Saving…" with all controls
  disabled.
- OS-level toolbar fixups: WS_EX_TOPMOST verified per HWND with a
  `SetWindowPos(HWND_TOPMOST, SWP_NOACTIVATE)` backstop (no focus
  stealing), and `WDA_EXCLUDEFROMCAPTURE` applied to the toolbar,
  the settings window and the camera preview — verified via a real
  monitor capture: extracted mp4 frames contain zero toolbar pixels.
- Geometry: 34pt capsule (24pt chips), bottom margin 7px, default
  bottom-left, dragged position persisted, off-screen saved position
  snaps back to default.
- Minimal recording view restructured per state — compact preparing
  block (status + readiness detail + Cancel) instead of the giant
  sparse text; finalizing shows a "saving" note only.
- Fixed Vietnamese glyph loss on heading/mono text: Segoe UI now
  leads the Proportional family AND terminates the Monospace family
  as a glyph fallback (timers keep mono metrics; VI codepoints no
  longer tofu). Regression tests assert both registrations.
- Settings ▸ General no longer duplicates recording controls — Start/
  Pause/Stop/timer live on the toolbar only; the footer status line
  still reflects session state. Save/Apply/Cancel/Restore unchanged.

## [1.0.0] — Tray icon / branding / state overhaul

- P0 fix — recording readiness gate: RECORDING (t0) now arms only
  after every enabled source is ready (screen probe frame, camera
  first frame, audio packets, encoder init). Fixes audio-only head,
  webcam overlay appearing ~15-19s in on slow-negotiate cameras,
  white/uninitialized first frames, and A/V offset. New report
  fields: `preparing_ms`, `screen_ready_ms`, `audio_ready_ms`,
  `camera_ready_ms`, `first_video_pts_ms`, `first_audio_pts_ms`,
  `first_frame white%/black%`. Also fixed a `queued`-counter
  send/recv race that could panic debug builds.
- V2 official logo reused as the app brand: multi-size RGBA ICO
  (16–256) committed at `crates/sco-gui/assets/sco.ico`
  (`scripts/make-ico.py` regenerates it; PNG frames — legal Vista+).
- `1 ICON` resource embedded into `recorder-gui.exe` via the existing
  `embed-resource` build.rs — covers taskbar / alt-tab / taskmgr /
  shortcut / Start Menu automatically.
- Window titlebar icon via `ViewportBuilder::with_icon`
  (`eframe::icon_data::from_png_bytes` — no new deps).
- Tray icon per engine state: base logo downscaled at runtime to
  `SM_CXSMICON` + composited badge dot (Recording red, Paused
  yellow-bars, Preparing amber, Finalizing blue, Error dark-red X —
  Ready = plain logo) via `CreateIconIndirect`. One icon slot:
  `NIM_ADD` once, `NIM_MODIFY` on state change, `NIM_DELETE` on every
  exit path (Shutdown, WM_DESTROY, `TrayHandle::Drop`).
- Full localized context menu (en+vi): Open app / Start / Pause /
  Resume / Stop / Camera preview ✓ / Microphone ✓ / Open output
  folder / Settings / About / Exit — grayed per state, checkmarks for
  toggles.
- Left-click restores the window; `TaskbarCreated` broadcast re-adds
  the icon after Explorer restart (hidden top-level window — a
  message-only window cannot receive broadcasts).
- Tooltips follow state (timer for Recording/Paused, text for
  Preparing/Finalizing/Error).

## [0.6.0-alpha.1] — F6 Internal Alpha package (this release)

- Release packaging for owner testing: portable zip
  (`dist/sco-screen-recorder-v3-0.6.0-alpha.1-win64-portable.zip`) with
  `recorder-gui.exe` + `recorder-cli.exe` + README-ALPHA + KNOWN_ISSUES.
- `scripts/package-alpha.ps1` — repeatable build+stage+zip, no external
  deps (Compress-Archive only).
- Internal `install.cmd` — copies to `%LOCALAPPDATA%\Programs`, Start
  Menu shortcut via WScript.Shell. No admin/registry.
- Windows VERSIONINFO resource embedded in `recorder-gui.exe` via
  `embed-resource` build script (product/version from Cargo metadata).
- `CHANGELOG.md` + `KNOWN_ISSUES.md` at repo root.

## [1.0.0] — Camera overlay + live preview

- `compositor::overlay`: `CameraOverlayConfig` contract (shape
  rectangle/rounded/circle/square/rounded-square, 9-anchor grid +
  custom rect, size %, margin, corner radius, border ring, mirror),
  cached shape masks (`OverlayMaskCache` — zero per-frame allocation),
  `draw_overlay_ex` (1:1 center-crop for square shapes, aspect-fit vs
  stretch, transparent mask — never a black box), shared pure helpers
  (`center_crop_square`, `fit_rect`, `resolve`) reused by the preview.
- `SessionConfig.camera_rect` → `camera_overlay: CameraOverlayConfig`;
  session report carries `overlay=` descriptor.
- recorder-cli: `--cam-shape/--cam-pos/--cam-size/--cam-margin/
  --cam-radius/--cam-border/--cam-border-color/--cam-border-w/
  --cam-mirror/--cam-stretch`; `--cam-x/y/w/h` still works (→ Custom).
- GUI: 3×3 visual position grid + appearance controls + draggable
  placement canvas; floating live preview viewport (independent
  window, WDA_EXCLUDEFROMCAPTURE, pauses to a static frame while
  recording owns the device, drag→custom position, resize→size %).
- Verified on real hardware: circle+border+mirror 540p15 and
  rounded-square+border 1080p30 recordings frame-extracted — mask
  corners stay scene pixels (not black), border ring matches the
  configured color.

## F5 Production GUI — `c22f59e`

- egui+glow production GUI on the unified engine: settings persisted to
  `%LOCALAPPDATA%\sco-screen-recorder-v3\gui-settings.json`, Win32 tray
  (Shell_NotifyIconW on the hotkey pump thread), recording history +
  open-folder, floating toolbar viewport, VI/EN i18n, UI lock while
  recording. Status `IMPLEMENTED`; interactive smoke pending owner check.

## F4 Recording controls — `46bbcc2` (RUNTIME VERIFIED)

- Pause/resume = compressed media clock (media = qpc − t0 − paused_total):
  capture+audio freeze, paused span excluded from output, ts monotonic.
- Countdown, global hotkeys Ctrl+Alt+R / Ctrl+Alt+P, `--no-cursor`
  (WGC native).

## F3 Webcam capture + overlay — `f7a1fc3` (RUNTIME VERIFIED)

- `capture-camera` crate (MF Source Reader), threaded latest-frame feed,
  CPU overlay into the compositor (aspect-fit/clipped `draw_overlay`).
- CLI `--camera/--cam-x/y/w/h/--list-cameras`; GUI checkbox + device +
  position. Verified on two real USB cameras.

## F2 Audio — `d5745ac` (+ `e944669`, RUNTIME VERIFIED)

- `capture-audio` crate: WASAPI mic + system loopback capture.
- Mic+system mux into the session, A/V end-drift gate 150 ms, monotonic
  timestamps validated in output mp4.

## F1 Screen recording — `ecb6081`, `0229181`, `4352539`
  (+ `f8ab8fb`, `8b983d5`, RUNTIME VERIFIED)

- Full-screen (multi-monitor), window (WGC `CreateForWindow`) and region
  (compositor crop) capture targets.
- Manual resolution/fps/bitrate override + shared auto-profile for CLI
  and GUI (`--profile auto` via caps cache).
- Stop+finalize partial output on capture-target loss — no auto-switch.
- GUI shell crate `sco-gui` (egui+glow) introduced.

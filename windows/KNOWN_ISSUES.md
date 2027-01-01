# Known Issues — SCO Screen Recorder V3

Source: milestone status in `docs/PRODUCT_REQUIREMENTS.md`. Check here
before reporting a bug.

## Capture

- **GDI window capture does not track window move/resize mid-session.**
  If a recorded window is moved or resized while capturing via the GDI
  path, the crop rectangle is stale until the next session. The WGC
  path handles this correctly. (F1)
- ~~Webcam PiP freezes on static screens under WGC~~ **FIXED** — WGC
  now retains the last frame and replays it per slot while overlays
  (camera/mouse-fx) are active, so overlays keep animating when the
  screen emits no new frames. (F3)
- **`overload=true` flag on the ultra-low software ladder at high fps.**
  On Tier-1 software encoding at high target fps, duplicate frames fill
  the CFR grid — output timeline is still correct, and the flag is
  visible in the diagnostics report. (F1/Phase-0 perf policy)

## Audio

- ~~`--system-audio` sessions time out "waiting for audio endpoint"
  (30 s, then a dead `.part.mp4`)~~ **FIXED** — root cause measured
  with `capture-audio --bin audio-probe`: a Started loopback endpoint
  on a SILENT desktop legitimately delivers zero packets (the event
  never fires until something plays), while a mic always streams.
  The gate now accepts a priming-`GetBuffer` answer (`primed`) as the
  loopback readiness proof — verified: gate clears in ~200–470 ms,
  and packets still arrive mid-recording the moment audio plays.
  Mics still must deliver a real packet; a silent mic now fails at
  8 s (was 30 s) naming the endpoint, post-start stream errors fail
  immediately with the device name, and a wedged Activate/Initialize
  is a 10 s named init error instead of a silent forever-block.
- **Backup mic (.mic2.m4a, AAC 128 kbps ≈ 1 MB/min) keeps the
  device's NATIVE mix format** — sample rate and channel count are
  whatever WASAPI negotiated for that endpoint (commonly 48kHz
  stereo; mono/44.1kHz devices stay mono/44.1kHz). It is NOT
  resampled to match the mp4's audio track. Chunks are placed on
  the session timeline by pts, so a device that stalls mid-session
  leaves a real silence gap rather than shifting the tail — the
  m4a duration always tracks the video duration. The container is
  fragmented mp4: a killed session leaves a playable
  `.mic2.part.m4a` that startup recovery publishes by rename
  (a regular-mp4 fallback is logged loudly and is NOT
  fragment-safe). Same-endpoint selection for mic1+mic2 is allowed
  (shared-mode clients coexist) but pointless — the two m4a/mp4
  tracks would be near-identical. (Replaces the earlier raw-PCM
  `.mic2.wav` — ~11.5 MB/min was the owner-facing size complaint.)

## Reliability (P0 — logging / leak / kill-safety)

- ~~No diagnostic log in production~~ **FIXED** — the `windows`-
  subsystem GUI lost all stderr; `sco-log` now appends every
  diagnostic line to `%LOCALAPPDATA%\sco-screen-recorder-v3\logs\
  sco-v3-<date>.log` (20 MB roll, 10-file retention, per-line flush,
  panic hook). Check the newest file there first when diagnosing.
- ~~RADAR_PRE_LEAK_64 on long sessions~~ **FIXED (primary suspect)** —
  the sink writer was created with throttling disabled, so when the
  encoder/MFT fell behind, multi-MB MF sample buffers queued
  unboundedly. Throttling is now ON (`MF_SINK_WRITER_DISABLE_THROTTLING
  = 0`) — overload back-pressures into the bounded capture→encoder
  queue (`queue_drops` instead of memory growth). Watch the every-30s
  `[stats]` lines (`ws_mb`, `queued`, sink `GetStatistics`) for any
  remaining growth source.
- ~~Killed sessions leave dead `.part.mp4`~~ **FIXED** — output is now
  fragmented MP4 (moov committed up-front; moof fragments append as
  samples flow), and startup recovery salvages orphans: fMP4 `.part.
  mp4` / `.mic2.part.m4a` → rename-publish (moov probe); legacy
  `.mic2.part.wav` → RIFF header patch + rename.
  A `.part.*` with NO moov (non-fragmented — i.e. recorded before
  this fix, or after a logged fMP4-sink fallback) stays in place and is
  reported unrecoverable — its bytes contain no playable index.
- **fMP4 fallback is possible but logged.** If
  `MFCreateFMPEG4MediaSink` ever fails on a machine, the sink falls
  back to the regular mp4 container and the session log says so —
  kill-safety is lost for that session only (`.part` orphans stay
  unrecoverable). Look for `container=mp4` in the log.
- **RECOVERED history rows have duration 0.** Salvaged files enter the
  history list with `status=RECOVERED`; media duration isn't probed at
  recovery time (rename is the whole salvage) so the column shows 0 —
  cosmetic.

## GUI

- ~~Floating camera preview visibly lags (Bandicam is near-instant)~~
  **FIXED** — two cadence bugs: the texture poll was capped at ~14 fps
  (70 ms repaint) and, worse, while the root sat hidden in the tray
  the whole app only repainted at the 10 Hz housekeeping WM_PAINT
  rate (recording auto-hide made this the common case). The texture
  now uploads only on a FRESH frame publish with an immediate repaint
  (camera-rate locked, ~30 fps), the poll ceiling is 33 ms, and the
  hidden-root pump raises to ~30 Hz while a live preview is wanted.
  Every `CamFrame` now carries its capture `Instant`; the GUI logs
  `[cam-preview] frames=… lag_ms avg=… max=…` every ~5 s — measured
  here: avg ~20 ms, max <50 ms at ~29.7 fps (capture→texture; add
  ~one vsync for glass-to-glass).
- **Tray state icons are composited at runtime**, not hand-drawn
  assets — the badge (colored dot + glyph) is generated from the base
  logo at the system small-icon size. Check legibility at 125%/150%
  DPI on the owner's display. (F5)
- ~~Duplicate "SCO Screen Recorder" entries accumulate in Settings ▸
  Personalization ▸ Taskbar ▸ other system tray icons~~ **FIXED** —
  the icon was registered by (hWnd, uID) only, so every launch's
  fresh hwnd minted a new cached Settings row. `NOTIFYICONDATAW` now
  carries a fixed `guidItem` (`NIF_GUID`, `TRAY_GUID` in
  `crates/sco-gui/src/tray.rs` — NEVER change it) so the icon
  identity is stable across restarts and Explorer-restart re-adds,
  and the idle tooltip is the stable "SCO Screen Recorder V3". The
  icon is added VISIBLE (no `NIS_HIDDEN`) and `NIM_DELETE` runs on
  WM_DESTROY + pump exit, so no ghost icons. **OS caveat:** Windows
  still caches one Settings row PER EXE PATH (install path / old
  version = separate row — unavoidable OS bookkeeping); stale rows
  minted by earlier builds remain until Windows prunes them — they
  are dead cache, not live icons. (F5)
- **Tray manual smoke checklist** (cannot be automated — needs a real
  desktop): left-click restores the window; right-click menu items
  enable/disable per engine state (Start only when idle, Pause only
  while recording, Resume only while paused, Mic grayed while a
  session is live); badge dot appears for Preparing/Recording/Paused/
  Finalizing/Error; tooltips follow state; Exit via menu removes the
  icon (no ghost on hover); killing `explorer.exe` and restarting it
  restores the icon (TaskbarCreated recovery). (F5)
- **Recorder windows and capture exclusion.** The floating toolbar,
  the settings window, the live camera preview AND the mouse-fx
  overlay are all marked `WDA_EXCLUDEFROMCAPTURE` (applied once the
  OS window exists; retried for ~5s). WGC monitor/region and window
  captures on Windows 10 2004+ therefore cannot see them — verified
  on the dev box by recording the monitor while the toolbar was
  visible and extracting an mp4 frame: the toolbar region contains
  desktop pixels, zero capsule pixels. **Diagnostic consequence:**
  ANY capture-based probe (PIL ImageGrab/BitBlt, PrintWindow,
  DXGI duplication, Magnification API) sees "through" these windows
  onto whatever is behind them — a missing toolbar in a screenshot
  is EXPECTED, not evidence of a render failure; on-screen
  presence can only be checked via hwnd state (visible/topmost/
  WindowFromPoint) or by watching the physical display. Caveat: if
  the affinity call fails on an exotic windowing path (never
  observed), the windows could be captured — the
  `affinityOk/affinity` state can be checked via
  `GetWindowDisplayAffinity`. The webcam overlay is unaffected (it
  is composited media, not an excluded window). (F3+)
- **MF sink writer can park a throttled call indefinitely.** If the
  encoder MFT behind `IMFSinkWriter` stops draining (observed:
  SW-MFT overload → WriteSample blocked >12 min, session wedged in
  STOPPING — owner log: `written` frozen at 3706 from t≈334s while
  `captured`→24113, `recv` frozen while MF `queued` oscillated
  0–24MB), the drain/`Finalize` path cannot be cancelled. Layers
  now in place:
  - *Root-cause fix*: `WriteSample(audio)` moved off the encoder
    thread onto a dedicated pump (cloned COM handle, bounded 64-block
    channel) — the fMP4 mux interleaves A/V and starves the video
    stream when audio lags, so a parked video write on the same
    thread used to deadlock audio into a permanent wedge. Channel
    overflow drops blocks (`pump_drops` in the report) rather than
    blocking the encoder thread.
  - *Diagnosis*: every WriteSample stamps which stream is in flight
    + pts + park duration (`ws=V:…/A:…` and `stalled=` on the 30s
    `[stats]` line); a call returning after >500ms is logged.
  - *Watchdog*: a WriteSample parked >10s — or `written` frozen
    >10s while input arrives — latches `enc_stalled` (session report
    `encoder_stalled`, `Session::encoder_stalled()` for the GUI).
  - *Fast stop*: `enc.join()` and `Sink::finish` stay bounded
    (30 s each, helper threads); when the stall flag is latched the
    budgets shrink to 5 s/10 s — the session errors out fast and
    keeps the playable fMP4 fragment instead of hanging STOPPING.
  The wedged MF thread itself is abandoned until process exit —
  it may still hold the .part file and the camera capture handle.
  Sub-stage `[stop] enc:` log lines bracket the audio-tail flush
  and the final WriteSample so a future wedge names its site.
- **Extreme encoder overload can fail the A/V-drift validation at
  stop.** On a config far beyond the hardware (measured:
  exploratory 1080p30-sw on a Tier-1 box — ~4 fps effective encode,
  ~85% queue drops, `overload=true`), the published mp4's audio
  track can end >150 ms past the video track (AAC tail vs the
  dropped-frame video grid) and the session ends ERROR even though
  media was published. Supported-profile sessions (the `auto` pick)
  are unaffected; if you see this, the profile is too heavy for the
  machine, not a wedge.
- **Recording-history timestamps are UTC**, not local time, in the
  history panel and `gui-settings.json`. (F5)
- **Global hotkey conflicts are silent.** If Ctrl+Alt+R or Ctrl+Alt+P
  are already registered by another application, registration fails
  and the hotkeys simply do not work — no user-facing warning. (F4/F5)
- **Tray / floating-toolbar interactive smoke pending owner check** —
  engine path is runtime-verified; desktop interaction verified on the
  dev box only (toolbar face transitions idle→preparing→recording→
  idle verified via window-rect probe + global-hotkey driven session).
  (F5)
- **Preparing-face readiness detail is English-only.** `Session::
  preparing_status()` returns engine tokens ("waiting for: camera…");
  the localized heading sits above it. (F5)
- **Branding assets resolve at Start, decode in PREPARING.** Banner
  paths resolve settings → `%LOCALAPPDATA%\sco-screen-recorder-v3\
  assets` → `<exe>\assets`; a missing/corrupt file is a hard
  PREPARING error naming the file (never silently dropped). The ⚙
  settings chip glyph depends on font fallback — if it ever renders
  as a box, the chip is still clickable and has a Settings tooltip.
  Click SOUND is intentionally not included (Mouse tab). (GUI phase)
- **F5 follow-ups pending owner smoke on a real desktop**: (a) toolbar
  "Out" chip — opens the output folder mid-recording via ShellExecuteW;
  (b) `hide_to_tray_on_record` (default ON) — the settings window
  auto-hides to tray on the PREPARING→RECORDING edge, restore via
  tray/hotkey/toolbar Settings chip; (c) GDI-path cursor — composited
  by hand into frames (`grabbed_frame_contains_drawn_cursor`
  pixel-diffs a parked cursor — runtime verified on dev box);
  (d) camera device handoff — RESOLVED + measured: the ~19 s vid_0c45
  stall was `SetCurrentMediaType(RGB32)` inside the MF video processor
  (cam-probe evidence), not enumeration. The capture now negotiates a
  native uncompressed type directly (~1 ms) and converts to BGRA in
  software — vid_0c45 first frame ≈570 ms (was ≈22.5 s), control cam
  ≈328 ms; live session `preparing=483ms` with the camera on.
  Compressed-only cameras (MJPG…) still use the legacy negotiate as
  fallback — untested, none on hand.
- **Auto-complete (Bandicam-style) — documented design limits**: the
  rollover is GUI-level stop→start, NOT engine-seamless — segments are
  separate mp4s with a ~1-2 s media gap between files (measured
  ~0.3-0.7 s on this box: publish→new-session-start ≈230 ms). The
  by-size limit counts the `.part.mp4` only (the mic2 `.m4a` sidecar
  is not included). Limits never fire while PAUSED (media clock and
  encoder are both frozen) or during countdown/PREPARING. The
  `BySilent` (silent-duration) mode is not implemented — no voice
  activity detection exists in the engine. Bandicam's shutdown /
  hibernate after-actions are intentionally out of scope. (GUI)

## Packaging (F6 / 1.0.0)

- Official installer (`scripts/installer.iss` →
  `dist/sco-screen-recorder-v3-1.0.0-win64-setup.exe`) is a NON-admin
  Inno Setup install (`PrivilegesRequired=lowest`) to
  `%LOCALAPPDATA%\Programs\SCO Screen Recorder V3` with an
  Add/Remove Programs entry, Start Menu shortcut and optional Desktop
  icon. No auto-update, no autostart.
- Portable zip still ships `install.cmd` (same layout) as a zero-admin
  alternative — it copies files and adds a Start Menu shortcut only,
  no registry entries. Uninstall = delete the install folder +
  shortcut.
- `recorder-cli.exe` carries no embedded version resource
  (recorder-gui.exe does). Not a runtime defect.

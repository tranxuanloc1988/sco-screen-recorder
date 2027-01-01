# AGENTS.md — SCO Screen Recorder V3

Native Rust desktop screen recorder. **Dedicated GPU is optional, never
mandatory.**

## Hard rules

- NO `src-tauri`, NO JavaScript/TypeScript frontend, NO Node.js in the app.
- NO FFmpeg runtime, NO FFmpeg fallback, NO WebView2, NO external
  recording subprocess.
- ONE recording engine — adaptive backends selected per component
  (capture / compositor / encoder), never two engines, never silent
  fallback. Every backend selection is logged and visible in diagnostics.
- Hardware support tiers (measured, not name-based):
  - Tier 1: CPU/iGPU yếu, software encoding, 720p 15–30fps.
  - Tier 2: iGPU có HW encoder (UHD/Iris Xe/Radeon iGPU), 1080p30.
  - Tier 3: GPU hiệu năng cao, 1080p–4K 30–60fps.
- iGPU is NOT a reason to force software encoding — prefer verified HW MFT.

## Acceptance states (use exactly these)

`NOT STARTED` → `IMPLEMENTED` → `SPIKE VERIFIED` → `RUNTIME VERIFIED` →
`OWNER ACCEPTED` · `BLOCKED`

- Never report DONE for a V2 technical spike — V2 results are reference
  only, not V3 acceptance evidence.
- Physical low-spec acceptance = `BLOCKED` until tested on real Tier-1
  hardware (a VM is resource-constrained evidence only, not a substitute).

## V2 code reuse policy (see docs/adr/0002)

- sco-v2 (`E:\vibecode\screenrecorder\sco-v2`, tag `v2-final-archive`)
  is archived — reference only, no more feature work.
- Small audited standalone Rust pieces may be ported, each with an ADR +
  test evidence. Do NOT copy the recording engine, dependency tree, or
  lifecycle architecture wholesale.

## Commands

```bash
cargo build                              # workspace
cargo run -p hardware-probe --bin hw-probe          # diagnostic CLI
cargo run -p hardware-probe --bin hw-probe -- --no-bench
cargo test --workspace
cargo fmt --all -- --check && cargo clippy --workspace -- -D warnings
powershell scripts/quality-gate.ps1      # fmt + clippy + test gates
```

## Docs

- `docs/V3_MASTER_PLAN.md` — architecture + low-spec addendum (canonical)
- `docs/HARDWARE_COMPATIBILITY.md` — measured matrices per machine
- `docs/BENCHMARK_PLAN.md`, `ENCODER_SELECTION.md`, `LOW_SPEC_SUPPORT.md`,
  `PERFORMANCE_POLICY.md` — policies
- `docs/adr/` — architecture decision records
- `benchmarks/` — raw metrics artifacts (tracked)

## Git

- Commit style: conventional commits, short subject.
- Branch `main`. No remote configured yet — ask before pushing anywhere.
- Do not rewrite history.

## Status (Phase 0 CLOSED — FEATURE FIRST)

- D4 accepted (tag `v3-phase0-d4-accepted` @ 9720a59), D5 accepted
  (tag `v3-phase0-d5-accepted` @ 4a24f61), D6.1–2 accepted @ b71f471.
- Phase 0 closed via slimmed D6. Deferred optimization backlog →
  docs/POST_MVP_OPTIMIZATION.md. Product scope →
  docs/PRODUCT_REQUIREMENTS.md; milestone reporting only.
- `recorder-cli --profile auto` picks a verified combo from the caps
  cache (`%LOCALAPPDATA%\sco-screen-recorder-v3\caps.txt`, 7d TTL,
  `--reprobe` to refresh). Report adds `overload=` flag.

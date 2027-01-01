# Quality gates — run before every commit-worthy change.
# Exit non-zero on any failure.
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)

Write-Host "== cargo fmt --check ==" -ForegroundColor Cyan
cargo fmt --all -- --check
if ($LASTEXITCODE) { exit $LASTEXITCODE }

Write-Host "== cargo clippy ==" -ForegroundColor Cyan
cargo clippy --workspace --all-targets -- -D warnings
if ($LASTEXITCODE) { exit $LASTEXITCODE }

Write-Host "== cargo test ==" -ForegroundColor Cyan
cargo test --workspace
if ($LASTEXITCODE) { exit $LASTEXITCODE }

Write-Host "ALL GATES PASS" -ForegroundColor Green

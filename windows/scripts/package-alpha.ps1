# F6 — release packaging, portable zip (repeatable).
#
# Builds release binaries, stages a folder with both executables,
# README.txt, install.cmd and KNOWN_ISSUES.md, then zips it to
# dist/sco-screen-recorder-v3-<ver>-win64-portable.zip .
#
# Usage:
#   powershell scripts/package-alpha.ps1            # build + package
#   powershell scripts/package-alpha.ps1 -SkipBuild # repackage only
#
# No external deps: Compress-Archive only. The official installer is
# built separately: scripts/installer.iss via ISCC (Inno Setup 6).
[CmdletBinding()]
param(
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

# Version: sco-gui/Cargo.toml is the single source of truth.
$ver = (Select-String -Path 'crates/sco-gui/Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "== packaging version $ver ==" -ForegroundColor Cyan

if (-not $SkipBuild) {
    Write-Host "== cargo build --release -p sco-gui -p recorder-cli ==" -ForegroundColor Cyan
    cargo build --release -p sco-gui -p recorder-cli
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}

$targetDir = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
$binDir = Join-Path $targetDir 'release'
foreach ($exe in 'recorder-gui.exe', 'recorder-cli.exe') {
    if (-not (Test-Path (Join-Path $binDir $exe))) { throw "missing $binDir\$exe" }
}

$pkgName = "sco-screen-recorder-v3-$ver-win64-portable"
$stage = Join-Path $root "dist\$pkgName"
$zip = "$stage.zip"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
if (Test-Path $zip) { Remove-Item -Force $zip }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Copy-Item (Join-Path $binDir 'recorder-gui.exe') $stage
Copy-Item (Join-Path $binDir 'recorder-cli.exe') $stage
Copy-Item (Join-Path $root 'KNOWN_ISSUES.md') $stage
Copy-Item (Join-Path $root 'CHANGELOG.md') $stage
# Bundled branding assets (SCO HOS header/footer banners) — the GUI
# resolves bare banner file names against <exe-dir>\assets (after the
# user-managed %LOCALAPPDATA%\sco-screen-recorder-v3\assets dir).
$assetsOut = Join-Path $stage 'assets'
New-Item -ItemType Directory -Force -Path $assetsOut | Out-Null
Copy-Item (Join-Path $root 'crates/sco-gui/assets/sco-hos-*.png') $assetsOut

$readme = @"
SCO Screen Recorder V3 — $ver
=================================================
Official release (owner-accepted). Report bugs with the
mp4/part.mp4 artifacts + console output.

Contents
--------
  recorder-gui.exe   production GUI (egui, no console window)
  recorder-cli.exe   command-line recorder / diagnostics
  assets\            bundled SCO HOS branding banners (GUI Branding tab)
  install.cmd        optional installer (see below)
  KNOWN_ISSUES.md    read before reporting bugs
  CHANGELOG.md       release history

Quickstart (EN)
---------------
GUI: run recorder-gui.exe, pick Monitor/Window/Region, Start.
     Hotkeys: Ctrl+Alt+R = start/stop, Ctrl+Alt+P = pause/resume.
CLI: recorder-cli --profile auto --duration 10 --out test.mp4
     recorder-cli --list-monitors | --list-windows | --list-cameras
     Run recorder-cli with no args for full usage.

Huong dan nhanh (VI)
--------------------
GUI: chay recorder-gui.exe, chon Monitor/Window/Region, bam Start.
     Phim tat: Ctrl+Alt+R = ghi/dung, Ctrl+Alt+P = tam dung/tiep tuc.
CLI: recorder-cli --profile auto --duration 10 --out test.mp4

No install required
-------------------
Portable: the zip runs from any folder — recorder-gui.exe needs no
installer and no external runtime (no FFmpeg, no WebView2).

Recommended install: sco-screen-recorder-v3-$ver-win64-setup.exe
(Inno Setup, no admin needed — installs to
%LOCALAPPDATA%\Programs\SCO Screen Recorder V3 with Start Menu
shortcut and an Add/Remove Programs entry).

Alternative: run install.cmd (inside this zip). It copies the exes to
%LOCALAPPDATA%\Programs\SCO Screen Recorder V3 and adds a Start Menu
shortcut. Uninstall = delete that folder + the
"SCO Screen Recorder V3" shortcut under
%APPDATA%\Microsoft\Windows\Start Menu\Programs.

Settings / data
---------------
%LOCALAPPDATA%\sco-screen-recorder-v3\
  gui-settings.json   GUI settings (persisted)
  caps.txt            hardware caps cache (7-day TTL; --reprobe refresh)
  assets\             imported branding images (Branding tab)
History entries live in gui-settings.json; timestamps are UTC.
"@
Set-Content -Path (Join-Path $stage 'README.txt') -Value $readme -Encoding UTF8

$install = @'
@echo off
rem Installer — SCO Screen Recorder V3 (zip alternative to setup.exe)
rem Copies binaries to %LOCALAPPDATA%\Programs and adds a Start Menu
rem shortcut. No admin, no registry, no external runtime.
setlocal
set "DEST=%LOCALAPPDATA%\Programs\SCO Screen Recorder V3"
if not exist "%DEST%" mkdir "%DEST%"
copy /y "%~dp0recorder-gui.exe" "%DEST%\" >nul
copy /y "%~dp0recorder-cli.exe" "%DEST%\" >nul
copy /y "%~dp0README.txt" "%DEST%\" >nul
copy /y "%~dp0KNOWN_ISSUES.md" "%DEST%\" >nul
copy /y "%~dp0CHANGELOG.md" "%DEST%\" >nul
if not exist "%DEST%\assets" mkdir "%DEST%\assets"
copy /y "%~dp0assets\*.*" "%DEST%\assets\" >nul
powershell -NoProfile -ExecutionPolicy Bypass -Command "$w = New-Object -ComObject WScript.Shell; $l = $w.CreateShortcut((Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\SCO Screen Recorder V3.lnk')); $l.TargetPath = '%DEST%\recorder-gui.exe'; $l.WorkingDirectory = '%DEST%'; $l.Save()"
echo Installed to %DEST%
echo Start Menu: SCO Screen Recorder V3
pause
'@
Set-Content -Path (Join-Path $stage 'install.cmd') -Value $install -Encoding ASCII

Compress-Archive -Path "$stage\*" -DestinationPath $zip -CompressionLevel Optimal
$size = (Get-Item $zip).Length
Write-Host ("== package ready: {0} ({1:N1} MB) ==" -f $zip, ($size / 1MB)) -ForegroundColor Green
Get-ChildItem $stage | Select-Object Name, Length

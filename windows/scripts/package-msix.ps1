# MSIX packaging - SCO Screen Recorder V3 (Microsoft Store / sideload).
#
# Stages the desktop-bridge layout (exes at package root + assets\ +
# Assets\ Store logos + AppxManifest.xml) and packs it with the Windows
# SDK makeappx.exe. No repack-from-installer - we ship plain binaries.
#
# Usage:
#   powershell scripts/package-msix.ps1              # build + pack
#   powershell scripts/package-msix.ps1 -SkipBuild   # repack only
#   powershell scripts/package-msix.ps1 -SelfSign    # + dev cert sign
#
# Output: dist\sco-screen-recorder-v3_<ver>.0_x64.msix
#
# -SelfSign creates/reuses a CurrentUser code-signing cert whose
# subject MUST equal the manifest Identity Publisher
# (CN=B6258A94-9AA5-489A-A2E5-F5A10EE7D65B — the reserved Store
# publisher), exports dist\sco-msix-dev.pfx and signs the msix.
# DEV/LOCAL-TEST ONLY: Microsoft Store re-signs the package on
# submission — the uploaded msix does NOT need our signature at all;
# never ship the pfx. To sideload the signed msix, trust the cert
# first:
#   Import-Certificate -FilePath dist\sco-msix-dev.cer `
#     -CertStoreLocation Cert:\CurrentUser\Root
#   Add-AppxPackage dist\sco-screen-recorder-v3_<ver>.0_x64.msix
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$SelfSign
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

# Version: sco-gui/Cargo.toml is the single source of truth.
$ver = (Select-String -Path 'crates/sco-gui/Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "== msix packaging version $ver ==" -ForegroundColor Cyan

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

# Locate newest Windows SDK makeappx/signtool.
function Find-SdkTool([string]$name) {
    $kits = 'C:\Program Files (x86)\Windows Kits\10\bin'
    $hit = Get-ChildItem $kits -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName "x64\$name" } |
        Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $hit) { throw "$name not found under $kits - install the Windows SDK" }
    return $hit
}
$makeappx = Find-SdkTool 'makeappx.exe'
Write-Host "== makeappx: $makeappx ==" -ForegroundColor Cyan

# Stage - mirrors the portable/installer layout plus Assets\ + manifest.
$stage = Join-Path $root "dist\sco-screen-recorder-v3-$ver-msix"
$msix = Join-Path $root "dist\sco-screen-recorder-v3_$($ver).0_x64.msix"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
if (Test-Path $msix) { Remove-Item -Force $msix }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

Copy-Item (Join-Path $binDir 'recorder-gui.exe') $stage
Copy-Item (Join-Path $binDir 'recorder-cli.exe') $stage
Copy-Item (Join-Path $root 'KNOWN_ISSUES.md') $stage
Copy-Item (Join-Path $root 'CHANGELOG.md') $stage
Copy-Item (Join-Path $root 'packaging\msix\AppxManifest.xml') $stage
# Single Assets\ dir: Store tile logos + bundled branding banners.
# (Windows FS is case-insensitive, so 'assets' and 'Assets' cannot
# coexist; banner_asset_dirs resolves 'assets' -> 'Assets' anyway.)
$assetsOut = Join-Path $stage 'Assets'
New-Item -ItemType Directory -Force -Path $assetsOut | Out-Null
Copy-Item (Join-Path $root 'packaging\msix\Assets\*') $assetsOut
Copy-Item (Join-Path $root 'crates\sco-gui\assets\sco-hos-*.png') $assetsOut

& $makeappx pack /d $stage /p $msix /o /nv
if ($LASTEXITCODE) { throw "makeappx pack failed ($LASTEXITCODE)" }
$size = (Get-Item $msix).Length
Write-Host ("== msix packed: {0} ({1:N1} MB) ==" -f $msix, ($size / 1MB)) -ForegroundColor Green

if ($SelfSign) {
    $signtool = Find-SdkTool 'signtool.exe'
    # MUST match manifest Identity Publisher (reserved Store publisher).
    $subject = 'CN=B6258A94-9AA5-489A-A2E5-F5A10EE7D65B'
    $cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
        Where-Object { $_.Subject -eq $subject } | Select-Object -First 1
    if (-not $cert) {
        Write-Host "== creating self-signed dev cert ($subject) ==" -ForegroundColor Cyan
        $cert = New-SelfSignedCertificate -Type Custom -Subject $subject `
            -KeyUsage DigitalSignature -FriendlyName 'SCO MSIX dev signing' `
            -CertStoreLocation Cert:\CurrentUser\My `
            -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
    }
    $pfx = Join-Path $root 'dist\sco-msix-dev.pfx'
    $cer = Join-Path $root 'dist\sco-msix-dev.cer'
    $sec = ConvertTo-SecureString -String 'sco-msix-dev' -Force -AsPlainText
    Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $sec | Out-Null
    Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    & $signtool sign /fd sha256 /a /f $pfx /p 'sco-msix-dev' $msix
    if ($LASTEXITCODE) { throw "signtool sign failed ($LASTEXITCODE)" }
    Write-Host "== signed (DEV cert, thumbprint $($cert.Thumbprint)) ==" -ForegroundColor Green
    Write-Host "   sideload: Import-Certificate -FilePath '$cer' -CertStoreLocation Cert:\CurrentUser\Root"
    Write-Host "             Add-AppxPackage '$msix'"
}

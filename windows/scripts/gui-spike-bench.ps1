# D2 GUI spike measurement — startup (self-reported), idle CPU% + RAM
# (process sampling), exe size. Writes benchmarks/gui-spike-<ts>.txt.
$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot
$target = "C:/Users/locnd/cargo-target/sco-v3/release"
$ts = Get-Date -Format 'yyyyMMdd-HHmmss'
$out = Join-Path $root "benchmarks/gui-spike-$ts.txt"

$results = @()
foreach ($exe in @('spike-egui-glow.exe', 'spike-egui-wgpu.exe', 'spike-win32.exe')) {
    $path = Join-Path $target $exe
    if (-not (Test-Path $path)) { $results += "$exe : MISSING"; continue }
    $size = (Get-Item $path).Length

    $p = Start-Process -FilePath $path -PassThru -RedirectStandardOutput "$env:TEMP\$exe.out" -RedirectStandardError "$env:TEMP\$exe.err"
    Start-Sleep -Seconds 3

    # Sample CPU time + working set over ~6s of idle.
    $proc = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
    if (-not $proc) { $results += "$exe : exited early"; continue }
    $cpu0 = $proc.CPU
    Start-Sleep -Seconds 6
    $proc.Refresh()
    $cpuDelta = ($proc.CPU - $cpu0) / 6.0          # CPU-seconds per second
    $cores = [Environment]::ProcessorCount
    $idleCpuPct = [math]::Round($cpuDelta * 100 / $cores, 2)
    $wsMB = [math]::Round($proc.WorkingSet64 / 1MB, 1)
    $peakMB = [math]::Round($proc.PeakWorkingSet64 / 1MB, 1)

    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    $stdout = Get-Content "$env:TEMP\$exe.out" -ErrorAction SilentlyContinue
    $startup = ($stdout | Select-String 'startup_ms=(\d+)').Matches.Groups[1].Value
    if (-not $startup) { $startup = '?' }

    $results += ("{0,-22} startup {1,5} ms | idle cpu {2,6}% | ws {3,7} MB | peak {4,7} MB | exe {5,6:N1} MB" -f
        $exe, $startup, $idleCpuPct, $wsMB, $peakMB, ($size / 1MB))
}

$results | Tee-Object $out
Write-Host "saved -> $out"

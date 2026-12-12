<#
.SYNOPSIS
  Headless LiteWall resource benchmark: plays a 1440p60 video loop on one monitor for N
  seconds and logs peak RSS, private bytes, average CPU% and GPU engine utilisation.

.DESCRIPTION
  Fails (exit 1) when average CPU > MaxCpu (% of the whole machine, Task-Manager style)
  or when memory climbs monotonically (each 10 s window's mean private bytes higher than
  the previous one by > 0.5 MB across the whole run).

  Runs an isolated daemon instance (own pipe + config) with --ignore-occlusion so that
  windows covering the monitor don't pause playback mid-benchmark.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File bench\bench.ps1 -Seconds 60
#>
param(
    [int]$Seconds = 60,
    [string]$Monitor = "primary",
    [string]$Video = "",
    [double]$MaxCpu = 2.0,
    [string]$Profile = "release",
    [string]$Out = ""
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$bin = Join-Path $root "target\$Profile"
$cli = Join-Path $bin "litewall.exe"
$daemon = Join-Path $bin "litewalld.exe"
if (-not (Test-Path $daemon)) { throw "build first: cargo build --$Profile ($daemon missing)" }

$media = Join-Path $root "bench\media"
New-Item -ItemType Directory -Force $media | Out-Null
if (-not $Video) {
    $Video = Join-Path $media "h264_1440p60.mp4"
    if (-not (Test-Path $Video)) {
        Write-Host "generating 1440p60 H.264 test clip with ffmpeg..."
        & ffmpeg -v error -y -f lavfi -i "testsrc2=size=2560x1440:rate=60" -t 20 -c:v libx264 -preset veryfast -pix_fmt yuv420p -b:v 12M $Video
    }
}

$work = Join-Path $env:TEMP "litewall-bench"
New-Item -ItemType Directory -Force $work | Out-Null
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $work "config.json")
$env:LITEWALL_CONFIG = Join-Path $work "config.json"
$env:LITEWALL_LOG = Join-Path $work "litewall.log"
$env:LITEWALL_PIPE = "\\.\pipe\litewall-bench"
Remove-Item -Force -ErrorAction SilentlyContinue $env:LITEWALL_LOG

& $cli stop 2>$null | Out-Null
$p = Start-Process -FilePath $daemon -ArgumentList "--no-tray", "--ignore-occlusion" -PassThru
$deadline = (Get-Date).AddSeconds(10)
# The probe fails until the daemon is up; under ErrorActionPreference=Stop PowerShell 5 would turn
# its stderr into a terminating error, so probe with errors tolerated.
do {
    Start-Sleep -Milliseconds 100
    $ErrorActionPreference = "Continue"
    & $cli status *> $null
    $ok = ($LASTEXITCODE -eq 0)
    $ErrorActionPreference = "Stop"
} until ($ok -or (Get-Date) -gt $deadline)
& $cli set $Monitor $Video
if ($LASTEXITCODE -ne 0) { Stop-Process -Id $p.Id -Force; throw "set failed" }

Start-Sleep -Seconds 3   # warm-up: decoder + swapchain allocation
$cores = [Environment]::ProcessorCount
$gpuJob = Start-Job -ScriptBlock {
    param($procId, $n)
    $samples = @()
    for ($i = 0; $i -lt $n; $i++) {
        try {
            $c = Get-Counter -Counter "\GPU Engine(pid_$($procId)_*)\Utilization Percentage" -ErrorAction Stop
            $byType = @{}
            foreach ($s in $c.CounterSamples) {
                if ($s.InstanceName -match "engtype_(.+)$") {
                    $t = $matches[1]
                    if (-not $byType.ContainsKey($t)) { $byType[$t] = 0.0 }
                    $byType[$t] += $s.CookedValue
                }
            }
            $samples += , $byType
        } catch { Start-Sleep -Seconds 1 }
    }
    $samples
} -ArgumentList $p.Id, $Seconds

$proc = Get-Process -Id $p.Id
$statusBefore = & $cli status --json | ConvertFrom-Json
$t0 = Get-Date
$cpu0 = $proc.TotalProcessorTime.TotalSeconds
$rows = @()
for ($i = 1; $i -le $Seconds; $i++) {
    Start-Sleep -Seconds 1
    $proc.Refresh()
    $rows += [pscustomobject]@{
        t        = $i
        ws_mb    = [math]::Round($proc.WorkingSet64 / 1MB, 2)
        priv_mb  = [math]::Round($proc.PrivateMemorySize64 / 1MB, 2)
        cpu_s    = $proc.TotalProcessorTime.TotalSeconds
    }
}
$elapsed = ((Get-Date) - $t0).TotalSeconds
$cpu1 = $proc.TotalProcessorTime.TotalSeconds
$statusAfter = & $cli status --json | ConvertFrom-Json
$gpu = Receive-Job -Job $gpuJob -Wait -AutoRemoveJob
& $cli stop | Out-Null
Start-Sleep -Milliseconds 500
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }

$cpuMachine = 100.0 * ($cpu1 - $cpu0) / $elapsed / $cores
$cpuCore = 100.0 * ($cpu1 - $cpu0) / $elapsed
$peakWs = ($rows | Measure-Object ws_mb -Maximum).Maximum
$peakPriv = ($rows | Measure-Object priv_mb -Maximum).Maximum
$avgWs = ($rows | Measure-Object ws_mb -Average).Average

# Monotonic-climb check on 10 s windows of private bytes.
$win = @()
for ($k = 0; $k + 10 -le $rows.Count; $k += 10) { $win += ($rows[$k..($k + 9)] | Measure-Object priv_mb -Average).Average }
$monotonic = $win.Count -ge 3
for ($k = 1; $k -lt $win.Count; $k++) { if ($win[$k] - $win[$k - 1] -le 0.5) { $monotonic = $false } }

$gpuTypes = @{}
foreach ($s in $gpu) { foreach ($k in $s.Keys) { if (-not $gpuTypes.ContainsKey($k)) { $gpuTypes[$k] = @() }; $gpuTypes[$k] += $s[$k] } }
$gpuSummary = [ordered]@{}
foreach ($k in ($gpuTypes.Keys | Sort-Object)) {
    $gpuSummary[$k] = [math]::Round(($gpuTypes[$k] | Measure-Object -Average).Average, 2)
}

$m = $statusAfter.monitors | Where-Object { $_.wallpaper } | Select-Object -First 1
$mb = $statusBefore.monitors | Where-Object { $_.device -eq $m.device } | Select-Object -First 1
$presents = $m.presents - $mb.presents
$result = [ordered]@{
    date                = (Get-Date).ToString("s")
    gpu                 = $statusAfter.gpu
    video               = $Video
    monitor             = "$($m.device) $($m.size[0])x$($m.size[1]) @$($m.refresh_hz)Hz"
    seconds             = [math]::Round($elapsed, 1)
    presented_fps       = [math]::Round($presents / $elapsed, 2)
    content             = $m.content
    cpu_percent_machine = [math]::Round($cpuMachine, 3)
    cpu_percent_core    = [math]::Round($cpuCore, 2)
    logical_cores       = $cores
    peak_working_set_mb = $peakWs
    avg_working_set_mb  = [math]::Round($avgWs, 2)
    peak_private_mb     = $peakPriv
    private_10s_windows = ($win | ForEach-Object { [math]::Round($_, 2) })
    ram_monotonic_climb = $monotonic
    gpu_engine_avg_pct  = $gpuSummary
    max_cpu_percent     = $MaxCpu
}
$pass = ($cpuMachine -le $MaxCpu) -and (-not $monotonic) -and ($presents -gt 0)
$result.pass = $pass
$json = $result | ConvertTo-Json -Depth 5
if (-not $Out) { $Out = Join-Path $root ("bench\results\bench-" + (Get-Date -Format "yyyyMMdd-HHmmss") + ".json") }
New-Item -ItemType Directory -Force (Split-Path $Out) | Out-Null
$json | Set-Content -Encoding utf8 $Out
$json
Write-Host ("RESULT: " + $(if ($pass) { "PASS" } else { "FAIL" }) + "  (saved $Out)")
if (-not $pass) { exit 1 }

<#
.SYNOPSIS
  Live occlusion test: opens a maximized window on the target monitor and verifies that
  LiteWall freezes that monitor (presents stop, decoder paused, GPU video engine idle),
  then closes it and verifies playback resumes. Also checks a borderless "fullscreen" window.

  Uses an isolated daemon instance (own pipe/config). Exit code 0 = pass.
#>
param([string]$Profile = "release", [string]$Video = "")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$cli = Join-Path $root "target\$Profile\litewall.exe"
$daemon = Join-Path $root "target\$Profile\litewalld.exe"
if (-not $Video) { $Video = Join-Path $root "bench\media\h264_1440p60.mp4" }
# Bound the CLI itself: a blocked pipe must not stall startup or cleanup.
function Invoke-Control($command, [int]$timeoutMs) {
    $info = [Diagnostics.ProcessStartInfo]::new($cli, $command)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $info.RedirectStandardError = $true
    $client = [Diagnostics.Process]::Start($info)
    try {
        $outputTask = $client.StandardOutput.ReadToEndAsync()
        $null = $client.StandardError.ReadToEndAsync()
        if (!$client.WaitForExit($timeoutMs)) { throw "$command timeout" }
        if ($client.ExitCode -eq 0) { return $outputTask.Result }
    } finally {
        if (!$client.HasExited) { $client.Kill() }
        $client.Dispose()
    }
}
function Query([int]$timeoutMs = 3000, [switch]$Probe) {
    if ($p.HasExited) { throw 'daemon exited' }
    $json = Invoke-Control 'status --json' $timeoutMs
    if (!$json -and $Probe) { return }
    $s = $json | ConvertFrom-Json
    if ($p.HasExited -or $s.pid -ne $p.Id) { throw 'daemon mismatch or unavailable' }
    $s
}
function Wait-Ready {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (($remaining = 10000 - $timer.ElapsedMilliseconds) -gt 0) {
        if (Query -timeoutMs $remaining -Probe) { return }
        Start-Sleep -Milliseconds 100
    }
    throw 'daemon startup timeout'
}
function Stop-OwnedDaemon {
    if (!$p -or $p.HasExited) { return }
    try {
        $null = Query -timeoutMs 1000
        $null = Invoke-Control 'stop' 2000
        $null = $p.WaitForExit(5000)
    } catch { Write-Warning "Graceful shutdown failed: $_" }
    finally {
        if (!$p.HasExited) {
            $p.Kill()
            if (!$p.WaitForExit(5000)) { throw 'daemon failed to exit' }
        }
    }
}
function Primary() { (Query).monitors | Where-Object { $_.primary } }

$failures = @()
function Check($name, $cond, $detail) {
    if ($cond) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}

$runId = [guid]::NewGuid()
$work = Join-Path $env:TEMP "litewall-occl-$runId"
New-Item -ItemType Directory $work | Out-Null
$oldPipe, $oldConfig, $oldLog = $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG
$p = $fp = $null
try {
    $env:LITEWALL_CONFIG = Join-Path $work "config.json"
    $env:LITEWALL_LOG = Join-Path $work "litewall.log"
    $env:LITEWALL_PIPE = "\\.\pipe\litewall-occl-$runId"
    $p = Start-Process -FilePath $daemon -ArgumentList "--no-tray" -PassThru
    Wait-Ready
    . (Join-Path $root 'scripts/owned-set.ps1')
    Set-OwnedWallpaper primary (Resolve-Path -LiteralPath $Video).Path

    Start-Sleep -Seconds 2
    $a = Primary
    if ($a.covered) {
        Write-Host "primary monitor is already covered by a user window ($($a.covered)); cannot run live test"
        exit 2
    }
    $b0 = $a.presents; Start-Sleep -Seconds 1; $b1 = (Primary).presents
    Check "plays while uncovered" (($b1 - $b0) -gt 30) "presents/s=$($b1 - $b0)"

    function DedicatedMiB {
        $counter = Get-Counter -Counter "\GPU Process Memory(pid_$($p.Id)_*)\Dedicated Usage" -ErrorAction Stop
        return ($counter.CounterSamples | Measure-Object CookedValue -Sum).Sum / 1MB
    }
    foreach ($mode in @("maximized", "borderless-fullscreen")) {
        $activeVRAM = DedicatedMiB
        $formScript = @"
    Add-Type -AssemblyName System.Windows.Forms
    `$f = New-Object System.Windows.Forms.Form
    `$f.Text = 'LiteWall occlusion test'
    `$f.BackColor = 'DimGray'
    `$s = [System.Windows.Forms.Screen]::PrimaryScreen
    `$f.StartPosition = 'Manual'
    `$f.Location = `$s.Bounds.Location
    if ('$mode' -eq 'maximized') { `$f.WindowState = 'Maximized' } else { `$f.FormBorderStyle = 'None'; `$f.Bounds = `$s.Bounds; `$f.TopMost = `$true }
    `$t = New-Object System.Windows.Forms.Timer
    `$t.Interval = 7500
    `$t.Add_Tick({ `$f.Close() })
    `$t.Start()
    [System.Windows.Forms.Application]::Run(`$f)
"@
        $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($formScript))
        $t0 = Get-Date
        $fp = Start-Process powershell -ArgumentList "-NoProfile", "-EncodedCommand", $enc -PassThru
        # Wait until LiteWall reports the monitor covered (measure reaction latency).
        $covered = $null
        while (((Get-Date) - $t0).TotalSeconds -lt 4) {
            $m = Primary
            if ($m.covered) { $covered = $m.covered; break }
            Start-Sleep -Milliseconds 50
        }
        $lat = [math]::Round(((Get-Date) - $t0).TotalMilliseconds)
        Check "$mode window detected" ($covered -ne $null) "reason=$covered after ${lat}ms (includes PowerShell/WinForms startup)"
        Start-Sleep -Milliseconds 500
        $c0 = (Primary).presents; Start-Sleep -Seconds 1; $m = Primary; $c1 = $m.presents
        Check "$mode : rendering frozen" (($c1 - $c0) -eq 0) "presents/s=$($c1 - $c0) playing=$($m.playing)"
        try {
            $g = Get-Counter -Counter "\GPU Engine(pid_$($p.Id)_*)\Utilization Percentage" -ErrorAction Stop
            $sum = ($g.CounterSamples | Measure-Object CookedValue -Sum).Sum
            Check "$mode : GPU idle" ($sum -lt 0.5) ("GPU engine sum={0:N2}%" -f $sum)
        } catch { Write-Host "SKIP  GPU counter unavailable" }
        $pausedVRAM = DedicatedMiB
        Check "$mode : decoder released" ($m.content -like '*decoder released*' -and !$m.playing) $m.content
        Check "$mode : VRAM drops" ($pausedVRAM -lt $activeVRAM) ("{0:N2} -> {1:N2} MiB" -f $activeVRAM,$pausedVRAM)
        if (!$fp.WaitForExit(10000)) { throw "test window timeout" }
        Start-Sleep -Milliseconds 700
        Check "$mode : timestamp preserved" ((Primary).position_ms -ge $m.position_ms - 20) "paused at $($m.position_ms) ms"
        $d0 = (Primary).presents; Start-Sleep -Seconds 1; $d1 = (Primary).presents
        Check "$mode closed: playback resumed" (($d1 - $d0) -gt 30) "presents/s=$($d1 - $d0)"
    }
} finally {
    try {
        if ($fp -and !$fp.HasExited) { $fp.Kill() }
    } finally {
        try { Stop-OwnedDaemon } finally {
            $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG = $oldPipe, $oldConfig, $oldLog
        }
    }
}
if ($failures.Count) { Write-Host "OCCLUSION LIVE TEST: FAIL ($($failures -join ', '))"; exit 1 }
Write-Host "OCCLUSION LIVE TEST: PASS"

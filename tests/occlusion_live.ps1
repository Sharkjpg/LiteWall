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
$work = Join-Path $env:TEMP "litewall-occl"
New-Item -ItemType Directory -Force $work | Out-Null
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $work "config.json")
$env:LITEWALL_CONFIG = Join-Path $work "config.json"
$env:LITEWALL_LOG = Join-Path $work "litewall.log"
$env:LITEWALL_PIPE = "\\.\pipe\litewall-occl"
Remove-Item -Force -ErrorAction SilentlyContinue $env:LITEWALL_LOG

$p = Start-Process -FilePath $daemon -ArgumentList "--no-tray" -PassThru
$deadline = (Get-Date).AddSeconds(10)
do { Start-Sleep -Milliseconds 100; & $cli status *> $null } until ($LASTEXITCODE -eq 0 -or (Get-Date) -gt $deadline)
& $cli set primary $Video | Out-Null

function Primary() { (& $cli status --json | ConvertFrom-Json).monitors | Where-Object { $_.primary } }

$failures = @()
function Check($name, $cond, $detail) {
    if ($cond) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}

Start-Sleep -Seconds 2
$a = Primary
if ($a.covered) {
    Write-Host "primary monitor is already covered by a user window ($($a.covered)); cannot run live test"
    & $cli stop | Out-Null
    exit 2
}
$b0 = $a.presents; Start-Sleep -Seconds 1; $b1 = (Primary).presents
Check "plays while uncovered" (($b1 - $b0) -gt 30) "presents/s=$($b1 - $b0)"

foreach ($mode in @("maximized", "borderless-fullscreen")) {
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
`$t.Interval = 5000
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
    $fp.WaitForExit(10000) | Out-Null
    Start-Sleep -Milliseconds 700
    $d0 = (Primary).presents; Start-Sleep -Seconds 1; $d1 = (Primary).presents
    Check "$mode closed: playback resumed" (($d1 - $d0) -gt 30) "presents/s=$($d1 - $d0)"
}

& $cli stop | Out-Null
Start-Sleep -Milliseconds 300
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
if ($failures.Count) { Write-Host "OCCLUSION LIVE TEST: FAIL ($($failures -join ', '))"; exit 1 }
Write-Host "OCCLUSION LIVE TEST: PASS"

<#
.SYNOPSIS
  Live staggered-pause test across displays. The primary plays one video slot and a
  secondary monitor plays a second slot (a copy of the same clip). A maximized window
  parks only the primary while the secondary keeps playing; a later global pause parks
  the secondary and must retire the decoder device. Both must resume afterwards.

  Uses an isolated daemon instance (own pipe/config). Exit code 0 = pass, 2 = skipped.
#>
param([string]$Profile = "release", [string]$Video = "")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$daemon = Join-Path $root "target\$Profile\litewalld.exe"
if (-not $Video) { $Video = Join-Path $root "bench\media\h264_1440p60.mp4" }

function Invoke-Pipe($request, [int]$timeoutMs = 5000) {
    $name = $env:LITEWALL_PIPE.Substring(9)
    $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', $name, [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::Asynchronous)
    try {
        $pipe.Connect($timeoutMs)
        $data = [Text.Encoding]::UTF8.GetBytes(($request | ConvertTo-Json -Compress) + "`n")
        if (!$pipe.WriteAsync($data, 0, $data.Length).Wait($timeoutMs)) { throw 'pipe write timeout' }
        $reply = [IO.StreamReader]::new($pipe, [Text.Encoding]::UTF8).ReadLineAsync()
        if (!$reply.Wait(30000)) { throw 'pipe response timeout' }
        $r = $reply.Result | ConvertFrom-Json
        if (!$r.ok) { throw "request failed: $($r.msg)" }
        $r
    } finally { $pipe.Dispose() }
}
function Query {
    if ($p.HasExited) { throw 'daemon exited' }
    $s = Invoke-Pipe @{cmd = 'status'}
    if ($s.pid -ne $p.Id) { throw 'daemon mismatch' }
    $s
}
function Mon($index) { (Query).monitors | Where-Object { $_.index -eq $index } }
function Rate($index) { $a = (Mon $index).presents; Start-Sleep -Seconds 1; (Mon $index).presents - $a }
function DedicatedMiB {
    $c = Get-Counter -Counter "\GPU Process Memory(pid_$($p.Id)_*)\Dedicated Usage" -ErrorAction Stop
    ($c.CounterSamples | Measure-Object CookedValue -Sum).Sum / 1MB
}
$failures = @()
function Check($name, $cond, $detail) {
    if ($cond) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}

$runId = [guid]::NewGuid()
$work = Join-Path $env:TEMP "litewall-stagger-$runId"
New-Item -ItemType Directory $work | Out-Null
$copy = Join-Path $work "second.mp4"
Copy-Item -LiteralPath $Video $copy
$oldPipe, $oldConfig, $oldLog = $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG
$p = $fp = $null
try {
    $env:LITEWALL_CONFIG = Join-Path $work "config.json"
    $env:LITEWALL_LOG = Join-Path $work "litewall.log"
    $env:LITEWALL_PIPE = "\\.\pipe\litewall-stagger-$runId"
    $p = Start-Process -FilePath $daemon -ArgumentList "--no-tray" -PassThru
    $deadline = (Get-Date).AddSeconds(10)
    while ($true) {
        try { $null = Query; break } catch { if ((Get-Date) -gt $deadline) { throw } ; Start-Sleep -Milliseconds 100 }
    }
    $mons = (Query).monitors
    $prim = ($mons | Where-Object { $_.primary }).index
    $sec = ($mons | Where-Object { !$_.primary -and !$_.covered } | Select-Object -First 1).index
    if (!$sec) {
        # Every secondary is covered by a user window: that window is the early pause.
        $sec = ($mons | Where-Object { !$_.primary -and $_.covered } | Select-Object -First 1).index
        if (!$sec -or (Mon $prim).covered) { Write-Host "SKIP  needs an uncovered primary and a secondary monitor"; exit 2 }
        Write-Host "INFO  secondary $sec already covered by a user window; using it as the early pause"
        $null = Invoke-Pipe @{cmd = 'set'; monitor = "$sec"; path = $copy}
        $null = Invoke-Pipe @{cmd = 'set'; monitor = "$prim"; path = (Resolve-Path -LiteralPath $Video).Path}
        Start-Sleep -Seconds 2
        $m = Mon $sec
        Check "early pause: covered secondary parked" (!$m.playing -and $m.content -like '*decoder released*') $m.content
        $r = Rate $prim
        Check "early pause: primary still plays" ($r -gt 30) "presents/s=$r"
        Check "early pause: device retained" ((Query).decoders_active -eq 1) "decoders_active=$((Query).decoders_active)"
        $active = DedicatedMiB
        $null = Invoke-Pipe @{cmd = 'pause'}
        Start-Sleep -Milliseconds 1200
        $paused = DedicatedMiB
        Check "late pause: both parked" ((Query).decoders_active -eq 0) "decoders_active=$((Query).decoders_active)"
        Check "late pause: VRAM" ($paused -lt 50) ("{0:N2} -> {1:N2} MiB" -f $active, $paused)
        $log = Get-Content -LiteralPath $env:LITEWALL_LOG -Raw
        Check "late pause: device retired" ($log -match 'retired decoder device') ""
        Check "no retain warning" ($log -notmatch 'retaining device') ""
        $null = Invoke-Pipe @{cmd = 'resume'}
        Start-Sleep -Milliseconds 800
        $r = Rate $prim
        Check "primary resumes" ($r -gt 30) "presents/s=$r $((Mon $prim).content)"
        $m = Mon $sec
        Check "covered secondary stays parked" (!$m.playing -and $m.presents -eq (Mon $sec).presents) $m.content
        if ($failures.Count) { Write-Host "STAGGER LIVE TEST: FAIL ($($failures -join ', '))"; exit 1 }
        Write-Host "STAGGER LIVE TEST: PASS (user-covered variant)"
        exit 0
    }
    $null = Invoke-Pipe @{cmd = 'set'; monitor = "$prim"; path = (Resolve-Path -LiteralPath $Video).Path}
    $null = Invoke-Pipe @{cmd = 'set'; monitor = "$sec"; path = $copy}
    Start-Sleep -Seconds 2
    $cov = @((Query).monitors | Where-Object { $_.covered } | ForEach-Object { "$($_.index)/$($_.device)=$($_.covered)" })
    if ($cov | Where-Object { $_ -match "^($prim|$sec)/" }) { Write-Host "SKIP  monitor already covered by a user window: $($cov -join ', ')"; exit 2 }
    Check "both play" (((Rate $prim) -gt 30) -and ((Rate $sec) -gt 30)) ""
    $active = DedicatedMiB

    $formScript = @"
    Add-Type -AssemblyName System.Windows.Forms
    `$f = New-Object System.Windows.Forms.Form
    `$f.Text = 'LiteWall stagger test'
    `$f.BackColor = 'DimGray'
    `$f.StartPosition = 'Manual'
    `$f.Location = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds.Location
    `$f.WindowState = 'Maximized'
    `$t = New-Object System.Windows.Forms.Timer
    `$t.Interval = 9000
    `$t.Add_Tick({ `$f.Close() })
    `$t.Start()
    [System.Windows.Forms.Application]::Run(`$f)
"@
    $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($formScript))
    $fp = Start-Process powershell -ArgumentList "-NoProfile", "-EncodedCommand", $enc -PassThru
    $t0 = Get-Date
    while (!(Mon $prim).covered) {
        if (((Get-Date) - $t0).TotalSeconds -gt 4) { throw 'primary never covered' }
        Start-Sleep -Milliseconds 50
    }
    Start-Sleep -Milliseconds 800
    $m = Mon $prim
    Check "early pause: primary parked" ($m.content -like '*decoder released*' -and !$m.playing) $m.content
    $r = Rate $sec
    Check "early pause: secondary still plays" ($r -gt 30) "presents/s=$r $((Mon $sec).content)"
    Check "early pause: device retained" ((Query).decoders_active -eq 1) "decoders_active=$((Query).decoders_active)"

    $null = Invoke-Pipe @{cmd = 'pause'}
    Start-Sleep -Milliseconds 1200
    $s = Query
    $paused = DedicatedMiB
    Check "late pause: both parked" ($s.decoders_active -eq 0) "decoders_active=$($s.decoders_active)"
    Check "late pause: VRAM" ($paused -lt 50) ("{0:N2} -> {1:N2} MiB" -f $active, $paused)
    $log = Get-Content -LiteralPath $env:LITEWALL_LOG -Raw
    Check "late pause: device retired" ($log -match 'retired decoder device') ""
    Check "no retain warning" ($log -notmatch 'retaining device') ""

    $null = Invoke-Pipe @{cmd = 'resume'}
    Start-Sleep -Milliseconds 800
    $r = Rate $sec
    Check "secondary resumes while primary covered" ($r -gt 30) "presents/s=$r"
    if (!$fp.WaitForExit(15000)) { throw 'test window timeout' }
    Start-Sleep -Milliseconds 800
    $r = Rate $prim
    Check "primary resumes after uncover" ($r -gt 30) "presents/s=$r $((Mon $prim).content)"
    $r = Rate $sec
    Check "secondary keeps playing" ($r -gt 30) "presents/s=$r"
} finally {
    try { if ($fp -and !$fp.HasExited) { $fp.Kill() } } finally {
        try {
            if ($p -and !$p.HasExited) {
                try { $null = Invoke-Pipe @{cmd = 'quit'} 2000; $null = $p.WaitForExit(5000) } catch {}
                if (!$p.HasExited) { $p.Kill() }
            }
        } finally {
            $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG = $oldPipe, $oldConfig, $oldLog
        }
    }
}
if ($failures.Count) { Write-Host "STAGGER LIVE TEST: FAIL ($($failures -join ', '))"; exit 1 }
Write-Host "STAGGER LIVE TEST: PASS"

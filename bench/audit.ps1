param([Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9_-]+$')][string]$Label,[ValidateRange(3,60)][int]$Seconds=12)
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot -Parent
$cli=Join-Path $root 'target/release/litewall.exe'
$video=(Resolve-Path "$PSScriptRoot/media/h264_1440p60.mp4").Path
$dir=New-Item -ItemType Directory -Force "$root/target/audit/$Label-$PID"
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
    $start = [Diagnostics.Stopwatch]::GetTimestamp()
    $json = Invoke-Control 'status --json' $timeoutMs
    $end = [Diagnostics.Stopwatch]::GetTimestamp()
    if (!$json -and $Probe) { return }
    $s = $json | ConvertFrom-Json
    if ($p.HasExited -or $s.pid -ne $p.Id) { throw 'daemon mismatch or unavailable' }
    $s | Add-Member -NotePropertyName midpointSeconds -NotePropertyValue (($start + $end) / (2.0 * [Diagnostics.Stopwatch]::Frequency))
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
function Assert-State($name, $status) {
    if ($status.session_locked -ne $false) { throw 'Session locked or status missing' }
    $primary = @($status.monitors | Where-Object primary)
    if ($primary.Count -ne 1 -or $primary[0].error) { throw 'Expected one healthy primary display' }
    if ($name -ne 'paused' -and (!$primary[0].playing -or $primary[0].covered)) { throw 'Inactive primary workload' }
    if ($status.paused -ne ($name -eq 'paused')) { throw "Unexpected pause state for $name" }
    if ($name -eq 'paused' -and ($status.monitors | Where-Object { $_.playing })) { throw 'Playback still active after pause' }
    if ($name -ne 'multi') { return }
    $expected = @('Maximized', $null, 'Union')
    if ($status.monitors.Count -ne 3) { throw 'Multi requires three monitors' }
    for ($i=0; $i -lt 3; $i++) {
        $m = $status.monitors[$i]
        if ($m.device -cne "DISPLAY$($i+1)" -or !$m.PSObject.Properties['covered'] -or $expected[$i] -cne $m.covered) {
            throw "Expected DISPLAY1 Maximized, DISPLAY2 uncovered, DISPLAY3 Union; got $($m.device) '$($m.covered)' at index $i"
        }
    }
}
function Mean($items){ if(@($items).Count){[math]::Round(($items | Measure-Object -Average).Average,4)} }
function Sample($name){
    Start-Sleep -Seconds 4
    $a=Query
    Assert-State $name $a
    $p.Refresh(); $cpu=$p.TotalProcessorTime.TotalSeconds
    $clock=[Diagnostics.Stopwatch]::StartNew()
    $paths=@("\GPU Engine(pid_$($p.Id)_*)\Utilization Percentage","\GPU Process Memory(pid_$($p.Id)_*)\Dedicated Usage")
    $samples=@(Get-Counter -Counter $paths -MaxSamples $Seconds | ForEach-Object {
        $p.Refresh(); $row=@{ws=$p.WorkingSet64/1MB; t=$clock.Elapsed.TotalSeconds}
        foreach($c in $_.CounterSamples){
            if($c.Status -notin 0,1 -or $null -eq $c.CookedValue -or [double]::IsNaN($c.CookedValue) -or [double]::IsInfinity($c.CookedValue) -or $c.CookedValue -lt 0){throw "bad counter $($c.Path)"}
            if($c.Path -like '*Dedicated Usage'){$row['vram']+=$c.CookedValue/1MB}
            elseif($c.InstanceName -match 'engtype_(.+)$'){$row[$matches[1]]+=$c.CookedValue}
        }
        foreach($key in 'video codec 0','3D','vram'){
            if(!$row.ContainsKey($key)){throw "Missing $key counter at $($row.t)s"}
        }
        [pscustomobject]$row
    })
    $p.Refresh(); $used=$p.TotalProcessorTime.TotalSeconds-$cpu; $duration=$clock.Elapsed.TotalSeconds
    $b=Query
    Assert-State $name $b
    if($samples.Count -ne $Seconds){throw "Incomplete counter samples: $($samples.Count)/$Seconds"}
    $fpsSeconds=$b.midpointSeconds-$a.midpointSeconds
    if($a.monitors.Count -ne $b.monitors.Count){throw 'Monitor count changed'}
    $fps=for($i=0;$i -lt $b.monitors.Count;$i++){
        $first=$a.monitors[$i]; $last=$b.monitors[$i]
        if($first.device -cne $last.device -or $first.covered -cne $last.covered){throw 'Monitor or coverage changed during sample'}
        $frames=$last.presents-$first.presents
        if ($first.primary -and $name -ne 'paused' -and $frames -le 0) { throw 'Primary made no progress' }
        if ($first.covered -and $frames -ne 0) { throw 'Covered display presented frames' }
        if($name -eq 'paused' -and $frames -ne 0){throw 'Presents changed while paused'}
        [math]::Round($frames/$fpsSeconds,3)
    }
    $result=[ordered]@{name=$name;seconds=$duration;fpsSeconds=$fpsSeconds;cpu=100*$used/$duration/[Environment]::ProcessorCount;gpu3d=Mean $samples.'3D';videoCodec0=Mean $samples.'video codec 0';ws=Mean $samples.ws;vram=Mean $samples.vram;fps=$fps;covered=@($b.monitors|ForEach-Object {"$($_.covered)"})}
    $result | ConvertTo-Json -Compress
    @{summary=$result;before=$a;after=$b;samples=$samples} | ConvertTo-Json -Depth 14 | Set-Content -Encoding UTF8 "$dir/$name.json"
}
$oldPipe, $oldConfig, $oldLog = $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG
try {
    foreach($case in 'video','scene','multi'){
        $env:LITEWALL_PIPE="\\.\pipe\lw-audit-$PID-$case-$([guid]::NewGuid())"
        $env:LITEWALL_CONFIG="$dir/$case-config.json"; $env:LITEWALL_LOG="$dir/$case.log"
        $opts=@('--no-tray'); if($case -ne 'multi'){$opts+='--ignore-occlusion'}
        $p=Start-Process "$root/target/release/litewalld.exe" -ArgumentList $opts -PassThru
        try {
            Wait-Ready
            . (Join-Path $root 'scripts/owned-set.ps1')
            if($case -eq 'video'){ Set-OwnedWallpaper primary $video }
            elseif($case -eq 'scene'){ Set-OwnedWallpaper primary 'workshop:2683675669' }
            else {
                Set-OwnedWallpaper all $video
                Set-OwnedWallpaper 1 'workshop:2683675669'
            }
            Sample $case
            if($case -eq 'video'){ & $cli pause; if($LASTEXITCODE){throw 'pause failed'}; Sample 'paused' }
        } finally {
            Stop-OwnedDaemon
        }
    }
} finally {
    $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG = $oldPipe, $oldConfig, $oldLog
}
Write-Host $dir.FullName

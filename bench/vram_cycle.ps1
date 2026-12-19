# Wallpaper-switch leak test and pause/resume cycle against the running daemon.
#
#   powershell -NoProfile -File bench/vram_cycle.ps1 -Monitor 2 -Specs 'bench/media/h264_1440p60.mp4','workshop:2683675669' -Cycles 10
#
# For each cycle, assigns every spec in turn to -Monitor, waits -Settle seconds and records
# `litewall vram` (DXGI dedicated/shared + tracked categories). Then pause -> resume -> pause
# -> resume on the last spec. Restores the monitor's original wallpaper at the end.
# Pass: dedicated MiB for each spec in the last cycle is within -ToleranceMb of cycle 1.
param(
    [Parameter(Mandatory)][string]$Monitor,
    [Parameter(Mandatory)][string[]]$Specs,
    [ValidateRange(1,100)][int]$Cycles = 10,
    [ValidateRange(1,60)][int]$Settle = 4,
    [double]$ToleranceMb = 16
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$cli = Join-Path $root 'target/release/litewall.exe'
$dir = New-Item -ItemType Directory -Force "$root/target/vram/cycle-$PID"

function Cli([string[]]$a) {
    $out = & $cli @a
    if ($LASTEXITCODE) { throw "litewall $($a -join ' ') failed: $out" }
    $out
}
function Vram { (Cli 'vram') -join "`n" | ConvertFrom-Json }

$status = (Cli 'status', '--json') -join "`n" | ConvertFrom-Json
$mon = $status.monitors | Where-Object { "$($_.index)" -eq $Monitor -or $_.device -eq $Monitor } | Select-Object -First 1
if (!$mon) { throw "monitor $Monitor not found" }
$original = $mon.wallpaper
$originalFit = $mon.fit
$rows = @()
try {
    $base = Vram
    $rows += [pscustomobject]@{ cycle = 0; step = 'start'; spec = $original; dedicated = $base.dedicated_mb; shared = $base.shared_mb; tracked = $base.tracked_mb }
    for ($c = 1; $c -le $Cycles; $c++) {
        foreach ($s in $Specs) {
            $spec = if (Test-Path $s) { (Resolve-Path $s).Path } else { $s }
            $null = Cli 'set', $Monitor, $spec
            Start-Sleep -Seconds $Settle
            $v = Vram
            $v | ConvertTo-Json -Depth 6 | Set-Content "$dir/c$c-$($Specs.IndexOf($s)).json"
            $rows += [pscustomobject]@{ cycle = $c; step = 'set'; spec = $s; dedicated = $v.dedicated_mb; shared = $v.shared_mb; tracked = $v.tracked_mb }
            Write-Host ("cycle {0,2} {1,-40} dedicated {2,8:N1} MiB  shared {3,7:N1}  tracked {4,8:N1}" -f $c, $s, $v.dedicated_mb, $v.shared_mb, $v.tracked_mb)
        }
    }
    foreach ($step in 'pause', 'resume', 'pause', 'resume') {
        $null = Cli $step
        # Paused content is trimmed after a short delay; resume should be immediate.
        Start-Sleep -Seconds ($(if ($step -eq 'pause') { 7 } else { 2 }))
        $v = Vram
        $rows += [pscustomobject]@{ cycle = $Cycles; step = $step; spec = $Specs[-1]; dedicated = $v.dedicated_mb; shared = $v.shared_mb; tracked = $v.tracked_mb }
        Write-Host ("{0,-6} dedicated {1,8:N1} MiB  shared {2,7:N1}  tracked {3,8:N1}" -f $step, $v.dedicated_mb, $v.shared_mb, $v.tracked_mb)
    }
} finally {
    if ($original) { $null = & $cli set $Monitor $original --fit $originalFit } else { $null = & $cli clear $Monitor }
    $rows | Export-Csv -NoTypeInformation "$dir/cycle.csv"
}
$fail = $false
foreach ($s in $Specs) {
    $first = ($rows | Where-Object { $_.cycle -eq 1 -and $_.spec -eq $s -and $_.step -eq 'set' }).dedicated
    $last = ($rows | Where-Object { $_.cycle -eq $Cycles -and $_.spec -eq $s -and $_.step -eq 'set' }).dedicated
    $delta = $last - $first
    Write-Host ("{0}: cycle 1 {1:N1} -> cycle {2} {3:N1} MiB (delta {4:N1})" -f $s, $first, $Cycles, $last, $delta)
    if ([math]::Abs($delta) -gt $ToleranceMb) { $fail = $true }
}
Write-Host "raw: $dir"
if ($fail) { Write-Host 'FAIL: dedicated VRAM drifted across cycles'; exit 1 }
Write-Host 'PASS'

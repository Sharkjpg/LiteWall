<#
  Live camera-parallax test: sets a parallax-enabled workshop scene on the primary monitor of an
  isolated daemon, moves the cursor to the left and right edges, snapshots each, and checks the
  frames differ (layers moved). Restores the cursor. Exit 0 = pass.
#>
param([string]$Spec = "workshop:2292746477", [string]$Profile = "release")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$cli = Join-Path $root "target\$Profile\litewall.exe"
$daemon = Join-Path $root "target\$Profile\litewalld.exe"
$work = Join-Path $env:TEMP "litewall-parallax"
New-Item -ItemType Directory -Force $work | Out-Null
Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $work "config.json")
$env:LITEWALL_CONFIG = Join-Path $work "config.json"
$env:LITEWALL_LOG = Join-Path $work "litewall.log"
$env:LITEWALL_PIPE = "\\.\pipe\litewall-parallax"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$p = Start-Process -FilePath $daemon -ArgumentList "--no-tray", "--ignore-occlusion" -PassThru
Start-Sleep -Milliseconds 800
& $cli set primary $Spec | Out-Null
$sb = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds; $L = [int]$sb.X; $R = [int]($sb.X + $sb.Width); $MY = [int]($sb.Y + $sb.Height / 2)
$orig = [System.Windows.Forms.Cursor]::Position
$shots = @()
foreach ($x in @(($L + 5), ($R - 5))) {
    [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point($x, $MY)
    Start-Sleep -Milliseconds 1500
    $f = Join-Path $work "p_$x.png"
    & $cli snapshot primary $f | Out-Null
    $shots += $f
}
[System.Windows.Forms.Cursor]::Position = $orig
& $cli status | Select-Object -Skip 3 -First 2
& $cli stop | Out-Null
Start-Sleep -Milliseconds 300
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
$a = [System.Drawing.Bitmap]::FromFile($shots[0]); $c = [System.Drawing.Bitmap]::FromFile($shots[1])
$diff = 0; $n = 0
for ($y = 0; $y -lt $a.Height; $y += 37) { for ($x = 0; $x -lt $a.Width; $x += 37) {
    $p1 = $a.GetPixel($x, $y); $p2 = $c.GetPixel($x, $y)
    $diff += [math]::Abs($p1.R - $p2.R) + [math]::Abs($p1.G - $p2.G) + [math]::Abs($p1.B - $p2.B); $n++ } }
$a.Dispose(); $c.Dispose()
$mean = $diff / $n / 3
"mean per-channel difference between cursor-left and cursor-right frames: {0:N2}" -f $mean
if ($mean -gt 2) { "PARALLAX LIVE TEST: PASS"; exit 0 } else { "PARALLAX LIVE TEST: FAIL"; exit 1 }

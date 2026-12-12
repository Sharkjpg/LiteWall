<#
.SYNOPSIS
  Live tray test: an isolated daemon's right-click menu "Open wallpaper browser" starts
  litewall-ui.exe, and choosing it again focuses the open window instead of starting another.
  Exit code 0 = pass.
#>
param([string]$Profile = "release")
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$daemon = Join-Path $root "target\$Profile\litewalld.exe"
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public class T {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, IntPtr n);
  public static IntPtr Find(uint pid, string cls) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); var s = new StringBuilder(64);
      GetClassName(h, s, 64); if (p == pid && s.ToString() == cls) { found = h; return false; } return true; }, IntPtr.Zero);
    return found;
  }
}
"@
$failures = @()
function Check($name, $cond, $detail) {
    if ($cond) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}
$runId = [guid]::NewGuid()
$work = Join-Path $env:TEMP "litewall-tray-$runId"
New-Item -ItemType Directory $work | Out-Null
$old = $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG, $env:LITEWALL_UI_IDLE
$before = @(Get-Process litewall-ui -ErrorAction SilentlyContinue | ForEach-Object Id)
$p = $null
try {
    $env:LITEWALL_CONFIG = Join-Path $work "config.json"
    $env:LITEWALL_LOG = Join-Path $work "litewall.log"
    $env:LITEWALL_PIPE = "\\.\pipe\litewall-tray-$runId"
    $env:LITEWALL_UI_IDLE = "0"
    $p = Start-Process -FilePath $daemon -PassThru
    $tray = [IntPtr]::Zero
    for ($i = 0; $i -lt 50 -and $tray -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $tray = [T]::Find([uint32]$p.Id, "LiteWallTray") }
    if ($tray -eq [IntPtr]::Zero) { throw "tray window not found" }
    function Open-FromMenu {
        # WM_APP+1 with WM_RBUTTONUP, as Explorer sends on a right-click.
        [T]::PostMessage($tray, 0x8001, [IntPtr]0, [IntPtr]0x205) | Out-Null
        $menu = [IntPtr]::Zero
        for ($i = 0; $i -lt 30 -and $menu -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $menu = [T]::FindWindow("#32768", [IntPtr]::Zero) }
        if ($menu -eq [IntPtr]::Zero) { throw "tray menu did not open" }
        # Keyboard into the menu window itself (a script cannot give the daemon focus): first item, Enter.
        [T]::PostMessage($menu, 0x0100, [IntPtr]0x28, [IntPtr]0) | Out-Null
        Start-Sleep -Milliseconds 150
        [T]::PostMessage($menu, 0x0100, [IntPtr]0x0D, [IntPtr]0) | Out-Null
    }
    Open-FromMenu
    $ui = $null
    for ($i = 0; $i -lt 50 -and !$ui; $i++) {
        Start-Sleep -Milliseconds 100
        $ui = Get-Process litewall-ui -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id } | Select-Object -First 1
    }
    Check "menu opens the wallpaper browser" ($ui -ne $null) "pid=$($ui.Id)"
    Start-Sleep -Seconds 1
    Open-FromMenu
    Start-Sleep -Seconds 2
    $now = @(Get-Process litewall-ui -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id })
    Check "second open focuses, no duplicate" ($now.Count -eq 1) "instances=$($now.Count)"
} finally {
    Get-Process litewall-ui -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id } | Stop-Process -Force
    Get-Process litewall -ErrorAction SilentlyContinue | Where-Object { $_.StartTime -gt $p.StartTime } | Stop-Process -Force
    if ($p -and !$p.HasExited) { $p.Kill(); $null = $p.WaitForExit(5000) }
    $env:LITEWALL_PIPE, $env:LITEWALL_CONFIG, $env:LITEWALL_LOG, $env:LITEWALL_UI_IDLE = $old
}
if ($failures.Count) { Write-Host "TRAY LIVE TEST: FAIL ($($failures -join ', '))"; exit 1 }
Write-Host "TRAY LIVE TEST: PASS"

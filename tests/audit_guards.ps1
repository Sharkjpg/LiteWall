# Check the actual benchmark predicates without starting a renderer.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$path = Join-Path $root 'bench/audit.ps1'
$tokens=$errors=$null
$ast = [Management.Automation.Language.Parser]::ParseFile($path,[ref]$tokens,[ref]$errors)
if ($errors) { throw $errors[0] }
$guard = $ast.Find({param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Assert-State'},$true)
$check = $guard.Body.GetScriptBlock()
function Assert-State($name,$status) { & $check }
$m = [pscustomobject]@{primary=$true;playing=$true;covered=$null;error=$null}
$s = [pscustomobject]@{session_locked=$false;paused=$false;monitors=@($m)}
Assert-State video $s
foreach ($case in 'locked','inactive') {
    $s.session_locked = $case -eq 'locked'
    $m.playing = $case -ne 'inactive'
    $rejected = $false
    try { Assert-State video $s } catch { $rejected = $true }
    if (!$rejected) {throw "Accepted $case video benchmark"}
}
foreach ($script in 'bench/audit.ps1','tests/occlusion_live.ps1') {
    if (Select-String -Path (Join-Path $root $script) -Pattern '&\s+\$cli\s+set\b') { throw "Autostarting assignment in $script" }
}
Write-Host 'Benchmark guard tests passed'

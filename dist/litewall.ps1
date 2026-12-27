# PowerShell tab completion for litewall on Windows.
# Holds only fixed words and never contacts the daemon. `litewall completions powershell` prints it,
# and tests in src/bin/litewall.rs check the command list against the Windows help text.

# -Native is needed because litewall is an .exe, not a PowerShell function or cmdlet.
Register-ArgumentCompleter -Native -CommandName litewall, litewall.exe -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    # Words that end before the cursor; the word still being typed ends at the cursor, so it is left out.
    $words = @($commandAst.CommandElements |
        Where-Object { $_.Extent.EndOffset -lt $cursorPosition } |
        ForEach-Object { $_.ToString() })
    # $at is the position of the word being typed: 1 is the command itself.
    $at = $words.Count
    $command = $words[1]
    $previous = $words[-1]

    # Top-level commands of the Windows build (Linux-only ones are left out).
    $commands = -split 'set clear playlist web pause resume toggle list status vram reload wallpaper-dir detect search start stop snapshot presets compat shaders smoke completions help'
    # Flags each command reads; offered only once a dash has been typed.
    $flags = @{
        set      = '--fit'
        playlist = '--fit --random'
        list     = '--json'
        # `status` can print its report as JSON instead of text.
        status   = '--json'
        search   = '--facets --json'
        presets  = '--type --json'
        compat   = '--missing --background --json --until-done'
        smoke    = '--all --count --ids --settle --type --out'
    }

    # The first matching case wins, so option values come before positional arguments.
    $choices = @(
        if ($at -eq 1) { $commands }
        elseif ($previous -eq '--fit' -and $command -in 'set', 'playlist') { -split 'cover contain stretch' }
        elseif ($previous -eq '--type' -and $command -eq 'presets') { -split 'video scene web application' }
        elseif ($previous -eq '--type' -and $command -eq 'smoke') { -split 'video scene preset' }
        # These options take free text or a path: offer nothing so PowerShell completes file names.
        elseif ($previous -in '--count', '--ids', '--settle', '--out') { }
        elseif ($wordToComplete.StartsWith('-')) { -split $flags[$command] }
        elseif ($at -eq 2 -and $command -in 'set', 'clear', 'playlist', 'snapshot') { 'primary', 'all' }
        elseif ($at -eq 3 -and $command -eq 'playlist') { 'stop' }
        elseif ($at -eq 2 -and $command -eq 'web') { 'on', 'off' }
        elseif ($at -eq 2 -and $command -eq 'wallpaper-dir') { 'auto' }
        elseif ($at -eq 2 -and $command -eq 'completions') { 'powershell' }
    )

    # Keep the choices that start with the typed text; with none, PowerShell falls back to file names.
    $choices |
        Where-Object { $_.StartsWith($wordToComplete, [StringComparison]::OrdinalIgnoreCase) } |
        ForEach-Object { [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }
}

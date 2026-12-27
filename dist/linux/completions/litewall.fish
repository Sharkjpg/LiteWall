# Fish tab completion for litewall. Static: never contacts the daemon. A test in src/bin/litewall.rs checks the commands.
# True when subcommand $argv[1] is in use and $argv[3] words precede the cursor (test operator $argv[2]).
function __litewall_at
    set -l words (commandline -opc)
    test "$words[2]" = "$argv[1]"; and test (count $words) $argv[2] $argv[3]
end
# No file names by default; -F below turns them on where a path is expected.
complete -c litewall -f
set -l commands set random clear playlist pause resume toggle list status vram reload wallpaper-dir detect search plasma battery start stop snapshot presets compat shaders smoke completions help
complete -c litewall -n __fish_use_subcommand -a "$commands"
for cmd in set random clear playlist snapshot; complete -c litewall -n "__litewall_at $cmd -eq 2" -a 'primary all'; end
complete -c litewall -n '__litewall_at playlist -eq 3' -a stop
# `random` takes one wallpaper type, before or after the monitor.
complete -c litewall -n '__litewall_at random -ge 2' -l type -xa 'video scene web'
complete -c litewall -n '__litewall_at completions -eq 2' -a powershell
complete -c litewall -n '__litewall_at set -ge 3; or __litewall_at playlist -ge 4; or __litewall_at snapshot -eq 3' -F
complete -c litewall -n '__litewall_at wallpaper-dir -eq 2' -a 'auto (__fish_complete_directories)'
complete -c litewall -n '__litewall_at plasma -eq 2; or __litewall_at battery -eq 2' -a 'on off'
complete -c litewall -n '__fish_seen_subcommand_from set playlist' -l fit -xa 'cover contain stretch'
complete -c litewall -n '__litewall_at presets -ge 2' -l type -xa 'video scene web application'
# Flags without a value, as "subcommand flag" pairs.
for pair in 'playlist random' {status,search,presets,compat}' json' 'search facets' 'compat '{missing,background,until-done} 'smoke all'
    set -l p (string split ' ' $pair)
    complete -c litewall -n "__litewall_at $p[1] -ge 2" -l $p[2]
end
# These smoke flags need a free-form value: -x requires one and offers no file names.
for flag in count ids settle; complete -c litewall -n '__litewall_at smoke -ge 2' -l $flag -x; end
complete -c litewall -n '__litewall_at smoke -ge 2' -l type -xa 'video scene preset'
complete -c litewall -n '__litewall_at smoke -ge 2' -l out -xa '(__fish_complete_directories)'

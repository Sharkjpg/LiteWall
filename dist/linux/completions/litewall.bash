# Bash tab completion for litewall. Static: never contacts the daemon. A test in src/bin/litewall.rs checks the commands.
# Fills COMPREPLY from fixed words; `compopt` turns on path completion where a path is expected.
_litewall() {
    local cur=${COMP_WORDS[COMP_CWORD]} words=
    # An option's value comes first, then the word's position after the subcommand.
    case "${COMP_WORDS[1]}:${COMP_WORDS[COMP_CWORD-1]}:$COMP_CWORD" in
    *:1) words="set random clear playlist pause resume toggle list status vram reload wallpaper-dir detect search plasma battery start stop snapshot presets compat shaders smoke completions help" ;;
    set:--fit:* | playlist:--fit:*) words="cover contain stretch" ;;
    random:--type:*) words="video scene web" ;;
    # `random` takes a monitor and `--type` in either order.
    random:*:2) words="primary all --type" ;;
    random:video:4 | random:scene:4 | random:web:4) words="primary all" ;;
    random:*:3) words="--type" ;;
    presets:--type:*) words="video scene web application" ;;
    smoke:--type:*) words="video scene preset" ;;
    smoke:--out:*) compopt -o dirnames ;;
    smoke:--count:* | smoke:--ids:* | smoke:--settle:*) ;; # free text
    set:*:2 | clear:*:2 | playlist:*:2 | snapshot:*:2) words="primary all" ;;
    playlist:*:3) words="stop" ;;
    completions:*:2) words="powershell" ;;
    snapshot:*:3) compopt -o default ;;
    set:* | playlist:*) # wallpaper paths, or flags once a dash is typed
        [[ ${COMP_WORDS[1]} == set ]] && words="--fit" || words="--fit --random"
        [[ $cur == -* ]] || { words=; compopt -o default; } ;;
    wallpaper-dir:*:2) words="auto"; compopt -o plusdirs ;;
    plasma:*:2 | battery:*:2) words="on off" ;;
    status:*) words="--json" ;;
    search:*) words="--facets --json" ;;
    presets:*) words="--type --json" ;;
    compat:*) words="--missing --background --json --until-done" ;;
    smoke:*) words="--count --all --ids --type --settle --out" ;;
    esac
    COMPREPLY=($(compgen -W "$words" -- "$cur"))
}
complete -F _litewall litewall

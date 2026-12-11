# Source me in bash for isolated dev runs:  . scripts/devenv.sh
export LW_DEV="${TMPDIR:-/tmp}/litewall-dev"
mkdir -p "$LW_DEV"
export LITEWALL_CONFIG="$(cygpath -w "$LW_DEV")\\config.json"
export LITEWALL_LOG="$(cygpath -w "$LW_DEV")\\litewall.log"
export LITEWALL_PIPE='\\.\pipe\litewall-dev'
LW_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
lw() { "$LW_ROOT/target/${LW_PROFILE:-debug}/litewall.exe" "$@"; }

#!/usr/bin/env bash
# Usage: scripts/memprobe.sh <spec> [extra env assignments...]
# Starts an isolated release daemon, sets <spec> on the primary monitor, waits, prints memory.
cd "$(dirname "$0")/.." || exit 1
. scripts/devenv.sh
export LW_PROFILE=release
spec="$1"; shift
for kv in "$@"; do export "$kv"; done
./target/release/litewall.exe stop </dev/null >/dev/null 2>&1
sleep 1
rm -f "$LW_DEV/config.json"
timeout 30 ./target/release/litewall.exe set primary "$spec" </dev/null >/dev/null
sleep "${WAIT:-4}"
timeout 10 ./target/release/litewall.exe status </dev/null | sed -n 2p
timeout 10 ./target/release/litewall.exe stop </dev/null >/dev/null

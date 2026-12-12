#!/usr/bin/env bash
# Usage: scripts/shots.sh <outdir> <settle-seconds> <spec>...
# Renders each spec on the primary monitor of an isolated release daemon and saves
# <outdir>/<n>.png plus a side-by-side with the preset preview (when found) as <outdir>/<n>_cmp.png.
cd "$(dirname "$0")/.." || exit 1
. scripts/devenv.sh
out="$1"; settle="$2"; shift 2
mkdir -p "$out"
W=$(cygpath -w "$out")
CLI=./target/release/litewall.exe
$CLI stop </dev/null >/dev/null 2>&1; sleep 1
rm -f "$LW_DEV/config.json"
for spec in "$@"; do
  id="${spec#workshop:}"
  timeout 60 $CLI set primary "$spec" </dev/null >/dev/null || { echo "$id: set failed"; continue; }
  sleep "$settle"
  timeout 20 $CLI snapshot primary "$W\\$id.png" </dev/null >/dev/null
  prev=""
  for d in "D:/Steam Library/steamapps/workshop/content/431960/$id" "G:/SteamLibrary/steamapps/workshop/content/431960/$id" "D:/Steam Library/steamapps/common/wallpaper_engine/projects/defaultprojects/$id"; do
    for e in jpg gif png; do [ -f "$d/preview.$e" ] && { prev="$d/preview.$e"; break 2; }; done
  done
  if [ -n "$prev" ]; then
    ffmpeg -v error -y -i "$out/$id.png" -i "$prev" -frames:v 1 -filter_complex "[0]scale=640:360[a];[1]scale=640:360[b];[a][b]hstack" "$out/${id}_cmp.png"
  fi
  echo "$id: $(timeout 10 $CLI status </dev/null | grep -A1 '(primary)' | tail -1 | sed 's/^ *//')"
done
$CLI stop </dev/null >/dev/null 2>&1

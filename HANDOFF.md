# LiteWall — HANDOFF

_Last updated: Stage 1 complete._

## Current stage
**Stage 1 (core engine, local media, tray/CLI, occlusion) — DONE, committed.**
Next: Stage 2 (Steam Workshop scanner, project.json index, .pkg/.tex, static scene layers).

## Machine this was built/tested on
RX 9070 XT (RDNA4), Ryzen 9 5900X (24 logical cores), Windows build 26300 (24H2+ desktop layout).
Monitors: DISPLAY1 1920x1080@144 (left), DISPLAY2 2560x1440@210 primary, DISPLAY3 1080x1920@144 portrait (right).
Wallpaper Engine is installed and was running during tests (LiteWall windows sit above WE's windows in the same WorkerW).

## What works (verified)
| Feature | Evidence |
|---|---|
| WorkerW attach (24H2: WorkerW child of Progman), per-monitor windows + FLIP_DISCARD swapchains | log `layout=ProgmanChild`, desktop screenshot showed video behind icons |
| HW decode H.264 mp4 / VP9 webm / HEVC mkv, NV12 → BT.709 shader | `litewall snapshot` PNGs checked; HEVC 1920x1088 padding cropped |
| Software-decode refusal | every frame must cast to `IMFDXGIBuffer`, else error "SOFTWARE DECODE DETECTED" (not triggered on this GPU) |
| PNG/JPG (mips), animated GIF/WebP | snapshots OK |
| Fit cover/contain/stretch, portrait monitor | unit tests + snapshot of 16:9 on 1080x1920 (contain) |
| Occlusion: maximized / borderless fullscreen / union (incl. taskbar) | 15 unit tests + `tests/occlusion_live.ps1` PASS: detected, 0 presents/s, GPU engines 0.00%, resumes at 61 presents/s |
| Decoder release after 5 s paused, re-open + seek on resume | log `decoder released while paused` → resumed OK |
| Session lock pauses all | WTS notification wired (not exercised automatically) |
| Tray (pause/resume, reload, open log, quit) + CLI over named pipe | manual |

## Benchmark (bench/bench.ps1, release, 60 s, 2560x1440 H.264 60 fps on the 210 Hz primary)
`bench/results/bench-20261211-001049.json`:
- presented 59.96 fps, 3834 frames shown, 0 dropped
- **CPU 0.42 % of machine** (10.1 % of one core)
- **Working set avg 56.1 MB, peak 60.4 MB**; private commit 183–189 MB, flat (no climb)
- GPU: video codec 12.0 %, 3D 1.5 %
- PASS (limit 2 % CPU, no monotonic RAM climb)

Idle numbers (static image only, before trim): WS 52 MB, private 73 MB.
Paused/idle after trim: WS ~4 MB (Windows `SetProcessWorkingSetSize(-1,-1)` once everything is idle).

**Honest caveat on RAM:** working set meets the targets (<80 MB playing, <30 MB idle after
trim), but *private commit* is dominated by the AMD D3D11 driver + decoder surface pool:
~73 MB baseline, ~185 MB with one 1440p decoder (12-surface NV12 pool). Switching
wallpapers repeatedly plateaued around 490 MB private (driver caches; it stops growing
after ~3 cycles — not a per-switch leak, but worth investigating; see Known issues).

## Known bugs / limitations
- Private commit plateau after many wallpaper switches (see above). Next step: try
  `MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT` / smaller decoder pool, and check whether
  `IMFDXGIDeviceManager` keeps video decoder heaps alive after reader release.
- Occlusion poll costs ~0.2 ms in a test process but ~1.5 ms averaged in the daemon
  (below-normal priority); still ~0.03 % machine CPU at 4 Hz.
- Animated GIF/WebP frames are all uploaded to VRAM (budget 768 MB, rejected beyond).
- No per-monitor FPS cap yet (`fps_cap` in config is reserved).
- Log timestamps are UTC.

## Layout
- `src/daemon.rs` event loop (waitable timer + MsgWait), surfaces, slots, IPC handler
- `src/desktop.rs` WorkerW discovery + surface windows
- `src/occlusion.rs` pure coverage logic (unit-tested) + Win32 snapshot
- `src/media/video.rs` MF source reader HW decode; `src/media/image.rs` images/animations
- `src/gfx/` D3D11 device, shaders (`core.hlsl`), fit math
- `src/bin/litewall.rs` CLI, `src/bin/litewalld.rs` daemon
- `bench/bench.ps1`, `tests/occlusion_live.ps1`, `scripts/devenv.sh` (isolated dev instance)

## Exact next steps
1. Stage 2: `src/we/` — Steam library discovery (libraryfolders.vdf), WE install `assets/`,
   project.json index + `litewall presets`, play `video` presets, refuse `application`.
2. `.pkg` unpacker + `.tex` decoder with unit tests; render static scene image layers.

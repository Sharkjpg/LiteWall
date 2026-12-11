# LiteWall — HANDOFF

_Last updated: Stage 3 complete._

## Current stage
**Stages 1, 2, 3 — DONE, committed and pushed** (`github.com/Sharkjpg/LiteWall`, private).
Next: Stage 4 (stretch goals): particles, WASAPI audio FFT, SceneScript (QuickJS), opt-in WebView2.

## Stage 3 results (shaders, effects, blend modes)
- `src/we/shader.rs`: WE GLSL dialect → HLSL. Inlines `#include` (preset → `assets/shaders`), reads
  `// [COMBO]` + uniform JSON annotations, runs `D3DPreprocess` with combo values, hoists declarations,
  maps attributes/varyings (incl. arrays) to D3D11 entry points, rewrites GLSL-only constructs
  (`vec3(x)` casts, `mod`, `atan`, `fract`, `mix`, `inverse`), compiles vs/ps_5_0 and reflects
  `$Globals` so uniforms are filled by name. `LITEWALL_DUMP_HLSL=<dir>` dumps translated sources.
- `src/we/effects.rs`: per-layer effect chains: material/shader/combos/textures/constants (shader
  defaults < material < scene override), named FBOs with downscale, `bind`, `target`, `copy`/`swap`
  commands, ping-pong render targets sized to the layer's on-screen footprint, texture-driven combos
  (e.g. MASK only when a mask exists), wrap samplers for tiling textures, `g_Time`/`g_Texture*Resolution`/
  `g_PointerPosition`/... globals. Compose/fullscreen layers apply effects to what is already drawn.
  Any load/compile failure → logged, that effect skipped, scene keeps rendering.
- **`litewall shaders`: 48/48 stock effects in `assets/effects` translate + compile** (blur, blurprecise,
  scroll, shake, waterripple, waterwaves, waterflow, godrays, shine, pulse, opacity, tint, vhs, …).
  Compiling is not the same as pixel-exact output: only a handful of scenes were visually compared
  against their previews.
- Blend modes: WE `colorBlendMode` 1–30 (`src/gfx/blend.hlsl`) against a copy of the target. GPU unit
  test `gfx::tests::blend_modes_on_gpu` checks normal/multiply/screen/add/difference/50% alpha.
  Visual check: "Oblivion" (1372945451) went from washed-out grey to matching its preview.
- Camera parallax (cursor-driven, smoothed by `cameraparallaxdelay`, per-layer `parallaxDepth`); only
  redraws when the cursor moves. `tests/parallax_live.ps1` PASS (mean per-channel diff 8.9 between
  cursor-left/right frames). Unit test `parallax_math`. The 5%-of-scene amplitude is my guess, not WE's
  exact constant.
- Explicitly unsupported (skipped with a log line): `fluidsimulation`, `depthparallax`, `depthshimmer`.
  A few workshop-authored shaders fail to compile (e.g. an audio oscilloscope exceeds the 32-output VS
  limit) — logged and skipped.
- Smoke (`bench/results/smoke-all-stage3.json`): 192 video+scene presets → **180 ok, 12 graceful errors,
  0 panics**; 114 scenes run 746 effects. 10-preset mix (`smoke-10-stage3.json`): 10/10 ok.

## Benchmarks (bench/bench.ps1, release build, RX 9070 XT, 2560x1440@210 Hz primary)
| Content | fps | CPU (machine) | Working set avg / peak | Private commit | GPU | Result |
|---|---|---|---|---|---|---|
| H.264 1440p60 video, 60 s (`bench-video-1440p60-stage3.json`) | 59.96 | **0.064 %** | **16.6 / 21.0 MB** | 189 MB flat | video 12.1 %, 3D 1.4 % | PASS |
| Scene "Oblivion", 12 effects, 30 s (`bench-scene-oblivion-stage3.json`) | 30.06 | **0.139 %** | **7.7 / 7.8 MB** | 592 MB flat | 3D 7.5 % | PASS |
| Stage 1 baseline video (before post-load trim) | 59.96 | 0.42 % | 56.1 / 60.4 MB | 183–189 MB | | PASS |

- Static/paused idle: working set ~2–7 MB after trim.
- Occlusion live test re-run after Stage 3: PASS (0 presents and GPU 0.00 % while covered).
- Working set is trimmed once 2 s after every load (texture decode + shader compile leave ~200–300 MB of
  transient pages; peak WS during load is 250–330 MB for 4K scenes).

**Honest caveat on RAM:** working set (Task Manager's Memory column) is well inside the targets.
*Private commit* is high and dominated by the AMD D3D11 driver: ~73 MB baseline, ~185 MB with a 1440p
decoder, 190–600 MB for 4K scenes (scales with texture size; uploading the file's own mips as IMMUTABLE
did not reduce it). It is flat over time (no leak), but it is real commit charge.

## Stage 2 results (summary)
- Discovery via registry + `libraryfolders.vdf` (workshop on `D:\Steam Library` and `G:\SteamLibrary`;
  WE assets in `D:\...\wallpaper_engine\assets`). **234 presets** indexed: 157 scene, 35 video, 21 web,
  21 property-presets, 1 unreadable. `litewall presets`. Web flagged unsupported; application never launched.
- `.pkg` (PKGV0001–0024), `.tex` (TEXV0005, TEXB0001–0004, LZ4, RGBA/DXT1/3/5/RG88/R8, embedded
  PNG/JPEG, sprite sheets). Scenes: image/solid layers, parents, rotation, scale, alpha, colour,
  brightness, blending, sprite animation, camera shake.

## Machine this was built/tested on
RX 9070 XT (RDNA4), Ryzen 9 5900X (24 logical cores), Windows build 26300 (24H2+ desktop layout).
Monitors: DISPLAY1 1920x1080@144 (left), DISPLAY2 2560x1440@210 primary, DISPLAY3 1080x1920@144 portrait.
Wallpaper Engine was installed and running during tests.

## What works (verified)
| Feature | Evidence |
|---|---|
| WorkerW attach (24H2 layout), per-monitor windows + FLIP_DISCARD swapchains | log `layout=ProgmanChild`, desktop screenshot |
| HW decode H.264 / VP9 / HEVC, NV12 → BT.709 | snapshots; all 35 workshop video presets play |
| Software-decode refusal | every frame must be an `IMFDXGIBuffer` (not triggered on this GPU) |
| PNG/JPG, animated GIF/WebP | snapshots |
| Occlusion pause/resume | unit tests + live test PASS |
| WE scenes + 48/48 stock effects compile + blend modes + parallax | `litewall shaders`, smoke, GPU unit test, live parallax test |
| Tray + CLI | manual |

## Known bugs / limitations
- Not implemented: particles (1086 particle objects across the library), text layers, 3D models, puppet
  warps, MP4 textures, audio reactivity (AUDIOPROCESSING combos forced to 0), SceneScript, web presets.
- Effects that sample `_rt_FullFrameBuffer` see the target *including letterbox/crop*, which differs
  slightly from WE when fit != scene aspect.
- Compose layers use an axis-aligned approximation (rotation of compose layers ignored).
- Private commit (see above). Log timestamps are UTC.

## Layout
- `src/daemon.rs` event loop, surfaces, slots, IPC; `src/desktop.rs` WorkerW; `src/occlusion.rs`
- `src/media/` video + images; `src/gfx/` D3D11, `core.hlsl`, `blend.hlsl`, fit math
- `src/we/` steam discovery, project index, pkg, tex, vfs, scene parse, render, shader translator, effects
- `src/smoke.rs` headless preset smoke test; `src/bin/` CLI + daemon
- `bench/bench.ps1`, `tests/occlusion_live.ps1`, `tests/parallax_live.ps1`, `scripts/devenv.sh`, `scripts/memprobe.sh`

## Commands to verify
```
cargo test --release
target\release\litewall.exe shaders
target\release\litewall.exe smoke --count 10        (or --all)
powershell -ExecutionPolicy Bypass -File bench\bench.ps1 -Seconds 60
powershell -ExecutionPolicy Bypass -File tests\occlusion_live.ps1
powershell -ExecutionPolicy Bypass -File tests\parallax_live.ps1
```

## Exact next steps (Stage 4)
1. Particles: parse `particles/*.json` (emitters boxrandom/sphererandom; initializers lifetime, size,
   velocity, colour, alpha; operators movement, alphafade, sizechange, oscillate), GPU-instanced quads
   with the `genericparticle` material/texture, capped instance count.
2. WASAPI loopback + FFT (16/32/64 bands) only while an active scene uses AUDIOPROCESSING; feed
   `g_AudioSpectrum*` uniforms and re-enable the combo.
3. QuickJS for SceneScript (property scripts on alpha/origin/scale/visible).
4. Opt-in WebView2 child process for `web` presets.

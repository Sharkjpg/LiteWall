# LiteWall — HANDOFF

_Last updated: fidelity pass + v0.2.0 release._

## Current stage
**Stages 1–3 + Stage 4 step 11 (particles) DONE, plus a full fidelity pass. Pushed; release
v0.2.0 (`LiteWall-v0.2.0-win64.zip`) on GitHub.** Next: step 12 WASAPI loopback audio FFT,
then SceneScript (QuickJS), then opt-in WebView2.

## Fidelity pass (every scene vs its Wallpaper Engine preview)
Method: `litewall smoke --all --settle 2` renders every preset headlessly;
`scripts/fidelity.py` scores each render against the preset's `preview.*` (64x36 luma
correlation + mean abs error) to rank suspects; `scripts/sheet.py` builds render|preview contact
sheets that were inspected by eye. Previews are single author-made frames (often re-framed or
taken mid-animation), so the score is a triage tool, not a pass mark.

Bugs found and fixed (each verified on the affected presets):
1. **Shader varying linkage** (`shader.rs`): a varying declared in only one stage shifted the
   pixel shader's input registers (D3D11 links by register). Both stages now emit every shared
   varying in slot order. Fixed black screens (cutout_vignette: "Glitched", "Cyberpunk") and
   streaks ("Dieselpunk City", fluid scenes). Regression test `vs_only_varyings_keep_ps_layout_aligned`.
2. **Multi-page sprite sheets** (`render.rs`): frame UVs used the last atlas page's size. Fixed
   "Intel Inside" (2x2 tiling), "Botanical" (vertical streaks), "lofi" (GIF frames).
3. **Timeline keyframe animations** (`scene.rs` `PropAnim`): origin/scale/angles/alpha curves
   (loop/mirror/single, relative/absolute, bezier handles) now animate. Fixed "Cyberpunk" flashing
   overlays drawn permanently. Test `timeline_animation_evaluates`.
4. **Custom layer shaders** (`effects.rs` `material_effect`): non-stock layer materials (e.g.
   `flowimage`, workshop tint shaders) now run their own shader as the first pass. Fixed "Deep Space".
5. **Layer colour applied before effects** (WE order). Fixed "Colour Swirls" (solid black layer +
   generator effect rendered black).
6. **REFRACT particles** sample the frame behind them (one shared copy per run of particle
   layers). Fixed "COSMO 9031" rain-on-visor rendered as a white noise square.
7. **Perspective particles** (`flags & 4`) scale with depth through the scene camera (fov).
8. **Audio-driven emitters** emit nothing without audio (as WE does when silent). Fixed "2Pac"
   white blob.
9. **`usershadervalues`** (user property → shader constant) applied to effect/material passes and
   USERCOLORBLEND particle shaders.
10. **3D `.mdl` scenes** (9 stock defaults) now refused cleanly instead of drawing a misleading
    fragment (e.g. only the particles).

Result (`bench/results/smoke-all-fidelity.json`): 192 video+scene presets → **180 ok, 12 clean
refusals (9 x 3D, 3 x nothing 2D), 0 panics**; 10-preset mix 10/10. Visually confirmed matching
their previews after the fixes: Glitched, Cyberpunk, Dieselpunk, COSMO 9031, Intel Inside,
Botanical, lofi, Deep Space, Colour Swirls, Metro 2033, Reze Dead, Bloody Forest, Ferris Wheel,
Tarkov, Ghost of Tsushima, humidifier, Hyper Beast, Red Sky Snow, plus the earlier set.

Still visibly different (known):
- "Shimmering Particles": HDR + bloom scene; additive bokeh still much brighter than WE.
- "Eagle Flag": custom `flag` shader ships only as compiled blobs (no source) → raw texture.
- "Helldivers 2", "Customisable Topographic": depend on SceneScript / text layers.
- "Oblivion": slight light fringe on the alpha cut-outs of the main layer.

Resources after the pass (30 s, `bench/results/bench-fidelity-*.json`, all PASS):

| Content | fps | CPU (machine) | WS avg | Private peak | 3D GPU | vs before |
|---|---|---|---|---|---|---|
| 1440p60 H.264 video | 60.19 | 0.163 % | 17.3 MB | 189 MB | 1.31 % | CPU 0.42→0.16 %, WS 56→17 MB |
| Oblivion (12 effects) | 30.02 | 0.083 % | 8.2 MB | 621 MB | 6.77 % | ≈ same |
| COSMO 9031 (12.7k particles + refraction) | 30.03 | 0.182 % | 10.7 MB | 462 MB | 3.82 % | CPU 0.235→0.182 %, private same |
| Into The Woods (121 systems, 118 refracting) | 30.06 | 0.056 % | 9.7 MB | 207 MB | 1.14 % | CPU 0.138→0.056 %; +16 MB private / +0.3 % GPU for the refraction frame copy |

## Stage 4 / particles results
- `src/we/particles.rs`: parser + CPU simulation covering every block used in the local library
  (1086 particle objects, 348 distinct systems): emitters `sphererandom`/`boxrandom`; initializers
  lifetime/size/color/alpha/velocity/rotation/angularvelocity/turbulentvelocity; operators movement,
  angularmovement, alphafade, alphachange, sizechange, colorchange, oscillatealpha/size/position,
  turbulence (curl noise), vortex, controlpointattract (mouse-following control points); renderers
  sprite + trail family (velocity-stretched sprites); children static/eventfollow/eventspawn/eventdeath;
  `instanceoverride` (rate, count, size, speed, alpha, lifetime, color/colorn, brightness); `starttime`
  prewarm; sprite-sheet animation modes. Caps: 8000 particles per system, child depth 3. Unknown
  blocks are logged once and ignored (`remapvalue`, `mapsequencebetweencontrolpoints`).
- `src/we/particle_gpu.rs` + `src/gfx/particle.hlsl`: one dynamic vertex buffer + one indexed draw per
  system node; R8 textures act as alpha masks; material blending + overbright. Custom particle shaders
  (not `genericparticle`) are drawn with the generic shader and warned about.
- User properties: scene bindings (`{"user": ...}`, incl. `condition` combos) now resolve against the
  `project.json` defaults. This fixed "Shimmering Particles" drawing both style variants at once.
- Tests: `cargo test --release` 66 passed (9 new particle tests + user-property + affine-inverse).
  Ignored real-library test: **348/348 particle systems parse**.
- Smoke (`bench/results/smoke-all-stage4-particles.json`): 192 video+scene presets → **185 ok (was 180),
  7 graceful errors, 0 panics**. 10-preset mix: 10/10. `litewall shaders`: still 48/48.
- Visual check: 11 particle-heavy scenes compared against previews; sparks/dust/snow/stars appear in
  plausible places and density. Not pixel-exact (no WE particle shader variants, HDR bloom, depth blur).

| Scene (30 s, release, 2560x1440@210) | fps | CPU (machine) | WS avg / peak | Private | 3D GPU | Result |
|---|---|---|---|---|---|---|
| "Into The Woods", 121 particle systems (`bench-scene-particles-intothewoods.json`) | 30.15 | **0.138 %** | 9.7 / 9.9 MB | 191 MB flat | 0.87 % | PASS |
| "COSMO 9031", 9 systems / **12,751 live particles** (`bench-scene-particles-heaviest.json`) | 30.27 | **0.235 %** | 10.7 / 10.9 MB | 461 MB flat | 2.76 % | PASS |

- `tests\occlusion_live.ps1` was **not** re-run for this milestone (PowerShell blocked in an unattended
  turn). Particle scenes use the same slot pause path as everything else; re-run it to confirm.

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
- Particles: no HDR bloom, ropes drawn as stretched sprites, event-child bursts approximated,
  REFRACT ignores the normal-map offset, custom particle shaders other than USERCOLORBLEND use the
  generic one.
- Keyframe bezier handles are applied in value space only (timing assumed linear between keys).
- Not implemented: text layers, 3D models, puppet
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
- Fidelity tooling: `scripts/fidelity.py` (score renders vs previews), `scripts/sheet.py` (contact
  sheets), `scripts/layers.py` (dump a workshop scene's layers), `scripts/texinfo.py` (dump .tex),
  debug env vars `LITEWALL_SKIP_EFFECTS=a,b`, `LITEWALL_HIDE_LAYERS=id,id`, `LITEWALL_TRACE_UNIFORMS=1`,
  `LITEWALL_NO_EFFECTS=1`, `LITEWALL_DUMP_HLSL=dir`
- `dist/QUICKSTART.txt` goes into the release zip; `.cargo/config.toml` links the CRT statically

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
1. (done: occlusion_live PASS, parallax_live PASS on the fidelity build)
2. WASAPI loopback + FFT (16/32/64 bands) only while an active scene uses AUDIOPROCESSING; feed
   `g_AudioSpectrum*` uniforms and re-enable the combo.
3. QuickJS for SceneScript (property scripts on alpha/origin/scale/visible).
4. Opt-in WebView2 child process for `web` presets.

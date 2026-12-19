# LiteWall — HANDOFF

## v0.5.5 — VRAM floor pass merged, ported to Linux, Linux desktop work merged (2026-12-19)
Merged `audit/vram-floor` (485999b), then ported its fixes to the GL backend (7e6c46b), merged the
uncommitted Linux desktop work that the installed Linux build had been running from the `startup`
worktree (fa5a8e4/63dc481: Plasma integration, search, playlists, library scan), and fixed a GIF
freeze (2c16ffb). **Measured on Linux only** (CachyOS, RX 9070 XT, Mesa 26.3, three monitors
DP-1 1080p144 / DP-2 1440p210 / HDMI-A-1 1080x1920); the Windows build compiles (CI) but was not
run, so the Windows "After" column in the table below is still open.

**Linux port.** `src/linux/we/effects.rs` used the same unbounded target pool: now `GenPool` +
`snap_extent` like Windows, screen copies per monitor size. `src/linux/media/image.rs` regenerated
from the Windows copy (LZ4 frames, one texture refilled with `glTexSubImage2D`). `assign_all` drops
unused slots before loading. Scene textures shared by path. `litewall vram` / `status`
`dedicated_vram_mb`/`shared_vram_mb` read the daemon's `drm-total-vram`/`drm-total-gtt` from
`/proc/self/fdinfo` (per DRM client, deduplicated); untracked = EGL window buffers, mpv's VA-API
surfaces, Mesa internals.

**GIF freeze fix (both platforms).** `ImageContent::next_deadline` used the frame last shown; when
the loop wrapped between `update` and `next_deadline`, the last frame's end was taken from the
*next* loop, so animations froze for a full loop (reproduced with resident and streamed GIFs:
1–4 distinct snapshots out of 10). Now the frame due at the current time decides. After: 10/10
distinct snapshots, streamed frames pixel-identical (max diff 0) to the decoded GIF.

**Linux before/after** (process dedicated = drm-total-vram, MiB; old = installed startup build,
new = this release; same daemon config, measured by a scratch `bench.py`, 4 s means after settling):
| Workload | Dedicated MiB | Shared (GTT) MiB |
|---|---:|---:|
| Three monitors playing (B-side II, Luminiscent flow 2, 2000² H.264) | 519.6 → 519.4 | 24.0 → 24.0 |
| Paused | 466.2 → 466.2 | 20.0 → 20.0 |
| DP-1 = 1080p 90-frame GIF (+ other two) | **1221.4 → 470.1** | 85.0 → 31.9 |
| DP-1 = Hyper Beast 4K (+ other two), right after the GIF | **1313.3 → 562.0** | 71.7 → 71.7 |
| 10-cycle switch on DP-2 (video → Hyper Beast → GIF): peak | **1305.0 → 630.2** | |
| … settled per spec, min–max over 10 cycles | video 409–1161 → 403–412; Hyper Beast 531–532 → 530–533; GIF 1164–1292 → 403–405 | |
| … growth cycle 2 → 10 | −4.7/−0.8/−0.8 → −4.6/0.0/0.0 (PASS both) | |

`litewall vram`, normal wallpapers playing: dedicated 518.8, shared 85.0, tracked 242.1, untracked
276.6 MiB. Biggest: scene textures 127.5 (2), effect RGBA8 targets 43.9 (4), output frames 29.9
(3), video render target 15.3, effect screen copy 14.1, effect textures 11.2 (6).

**What the ~1.6 GB was (Linux evidence).** Not the four steady workloads (≈520 MiB). The old build
reached 1.2–1.3 GB as soon as one large animated GIF/WebP was on a monitor (≈712 MiB of resident
frames, path 1 below) and stayed there after switching away (old+new loaded during the switch,
path 3; video settled at up to 1161 MiB in the old build's cycles). Two such GIFs or a GIF during
a switch reaches 1.6 GB+. Both are gone in v0.5.5.

**Checks (Linux):** `cargo build --release --locked` OK; `cargo test --release --locked` 99 pass
(4 ignored need `D:\Steam Library` paths); clippy all targets: no new warnings on Linux or
`x86_64-pc-windows-msvc` (2 fewer in `src/we/effects.rs`; pre-existing deny
`not_unsafe_ptr_arg_deref` in `src/linux/gfx/mod.rs` unchanged); `litewall shaders` 46/48 (same as
the old build: nitro, shimmer fail on Mesa); `smoke --all --settle 2`: 213 tested, 194 OK, 19
refusals (8 web off, 9 `.mdl`, 1 MPEG-2 without hw decoder, 1 text-only), 0 panics; pause/resume
on all three monitors (presents stop/continue); Hyper Beast renders (19 layers, 17 effects).
Not run: the `.ps1` benches, `tests/occlusion_live.ps1`, `tests/video_live.py` (Windows-only).
Open: paused Linux daemon still holds ≈466 MiB (Windows drops to 15 MiB; no paused teardown on GL).

## VRAM floor pass — branch `audit/vram-floor` (2026-12-19, code + static analysis; Windows not yet measured — Linux numbers in v0.5.5 above)
**Branch choice:** the brief named `audit/parity-efficiency` (238c385), but `main` (2fdff0d, v0.5.4) already
contains all of it plus the merged `audit/vram-decode` work (direct NV12 sampling, paused-device retirement,
15 MiB paused floor), WebView2 and the UI. Fixing the stale audit branch would duplicate/conflict, so this
branch is cut from `origin/main` (nothing reverted). Done in a Linux cloud session **without the RX 9070 XT**:
every change is `cargo check`/`clippy`-clean for `x86_64-pc-windows-msvc`, shared logic is unit-tested on Linux
(87 pass), but nothing was run on Windows/a GPU. The benchmark table below is the open item.

**Where 1.6 GB can come from.** Every recorded run of the four audit workloads on this machine is far below it:
video 172, paused 15, Hyper Beast scene 193, three-monitor multi 249 MiB dedicated (main HANDOFF, release, three
runs). So the ~1.6 GB reading is either (a) a workload outside those four, or (b) the adapter-wide number
(Task Manager → Performance → GPU "Dedicated GPU memory" counts DWM, browsers, Wallpaper Engine, games), not the
LiteWall process (Details tab "Dedicated GPU memory" column, or `litewall vram`). Code paths that reach it:
1. **Animated GIF/WebP: up to 768 MiB of resident frames per wallpaper** (`media/image.rs` `ANIM_VRAM_BUDGET`).
   Every frame was its own RGBA8 texture: 1920×1080 = 7.9 MiB/frame, so a ~97-frame 1080p GIF sits at 768 MiB;
   two such slots (two displays with different GIFs) or old + new during a switch = **~1.5 GiB**.
2. **Unbounded effect render-target pool** (`we/effects.rs`): ping-pong + named FBOs were keyed by the exact
   on-screen footprint and only released on a pause trim. A layer whose footprint changes (timeline scale
   keyframes, animated parent) allocated a new set every frame: 2560×1440 RGBA8 pair = 28.1 MiB, more with
   RGBA16F FBOs (8 B/px). Grows for as long as the scene plays unoccluded. (Hyper Beast's stable 193 MiB means it
   is not affected; scale-animated scenes are.)
3. **Switch high-water mark** (`daemon.rs assign_selected`): new slots loaded before old ones were dropped.
4. Smaller: per-user duplicate texture uploads (image layers / effects / particles had separate caches); a single
   screen-copy texture reallocated whenever one scene alternates between differently sized monitors;
   decoded textures created RENDER_TARGET + GENERATE_MIPS.

Already minimal (checked, unchanged): one shared `ID3D11Device`; swapchains BGRA8, 2 buffers, FLIP_DISCARD, no
depth/MSAA anywhere; RGBA16F only where a WE effect's FBO asks for it (dropping it changes bloom/HDR output);
one decoder per distinct video, NV12 sampled directly; paused teardown + `IDXGIDevice3::Trim`; WebView2 opt-in,
processes gone when unused (tests/web_live.py).

**Commits (one fix each):**
| Commit | Change | Expected delta (computed, unmeasured) |
|---|---|---|
| 792ec9d | `litewall vram`: DXGI local/non-local usage + tracked allocations by category and per slot; `status` gains `dedicated_vram_mb`/`shared_vram_mb` | attribution only |
| 7b0db2f | Effect targets evicted after 16 unused scene draws; extents snap up to 8 px (>64 px); screen copies per monitor size | unbounded → bounded (≈ live sizes + ≤16 draws of stale shapes) |
| eb1fa0d | GIF/WebP > 32 MiB of frames: LZ4-compressed frames in RAM (lossless), one texture refilled on frame change; reject > 512 MiB compressed | 1080p 97-frame GIF 768 → 7.9 MiB VRAM; RAM + compressed frames (GIF content typically 5–20× smaller) |
| 3e3e530 | Drop unused slots (and trim) before loading replacements | switch peak old+new → max(old,new) |
| d4179d4 | One `Rc<GpuTex>` per .tex path shared by image layers, effects, particles | duplicates only |
| 8cf325a | Decoded textures: CPU 2×2 box mips, IMMUTABLE, SRV-only (no RT/GENERATE_MIPS) | driver metadata only; same texel bytes |
| 6a8ca93 | `bench/vram_cycle.ps1`: N-cycle switch leak test + pause→resume→pause trace (parse-checked only) | — |
| de15301 | type aliases (clippy) | — |

**Before vs after, Windows (fill in on the RX 9070 XT; v0.5.5 was measured on Linux only, see above):** "Before" = main HANDOFF "VRAM branch Phase 4" release three-run means, except paused dedicated 15.4 MiB from the later buffered-resume runs (Phase 4 said 114.9 before parking). Shared VRAM was never recorded. "After" not measured.
| Workload | Dedicated MiB | Shared MiB | WS MiB | CPU % | 3D GPU % |
|---|---:|---:|---:|---:|---:|
| 1440p60 H.264 video | 172.4 → ? | — → ? | 16.4 → ? | 0.12 → ? | 0.92 → ? |
| Paused / occluded | 15.4 → ? | — → ? | 4.2 → ? | 0.005 → ? | 0.00 → ? |
| Hyper Beast 4K scene | 193.4 → ? | — → ? | 8.5 → ? | 0.11 → ? | 7.98 → ? |
| Three-monitor layout | 249.4 → ? | — → ? | 16.7 → ? | 0.21 → ? | 0.87 → ? |
| Animated 1080p GIF, ~90 frames | ≈ 700 (computed) → ≈ 8 (computed) | | | | |
None of the four audit workloads uses an animated GIF or a scale-animated effect layer, so expect them to be
about unchanged; the wins are in the paths above. **To finish:**
```
cargo build --release --locked && cargo test --release --locked -- --include-ignored
target\release\litewall.exe shaders ; target\release\litewall.exe smoke --all --settle 2 --out target\check\vram-floor
powershell -NoProfile -File bench\audit.ps1 vramfloor 12          (compare with main's three-run means)
target\release\litewall.exe vram                                  (with your real ~1.6 GB setup: which category/slot?)
powershell -NoProfile -File bench\vram_cycle.ps1 -Monitor 2 -Specs 'bench\media\h264_1440p60.mp4','workshop:2683675669',<a GIF> -Cycles 10
python tests\video_live.py final release ; powershell -File tests\occlusion_live.ps1 ; tests\stagger_live.ps1
```
Visual checks still owed: GIF playback timing/colours after streaming (pixels are byte-identical by
construction), scenes with heavy effects for any softening from 8 px snapping (≤7 px oversize, resampled onto
the layer quad as before), mip-level shimmer on minified images (CPU box vs driver GenerateMips).

**Residual floor (from the measured numbers above):** ~15 MiB with the device alive and nothing playing
(D3D11 device + driver heaps: `examples/residency` "device 15.39"). Playing adds swapchains (2 × w×h×4 per
display: 1080p 15.8, 1440p 28.1, 1080×1920 15.8 MiB = 59.8 MiB for all three) plus content: H.264 1440p decoder
array (12 × NV12 = 63 MiB, MF-owned) or scene textures + effect targets. Further cuts trade quality/latency:
BufferCount 1 isn't allowed with flip model; a texture cap below native (e.g. 2048) softens 4K scenes on the
1440p/portrait panels (cover on 1080×1920 shows a 3840 scene at 0.89×); BC7 re-encoding of embedded PNG/JPEG
scene textures is lossy and costs load time; RGBA16F→RGBA8 changes bloom. Not implemented, not needed for the
evidence so far.

**Open:** all measurements above; `litewall vram` "untracked" includes driver allocation padding, shader
caches and MF internals, so it does not reach zero; Linux backend not touched (same unbounded pool pattern in
`src/linux/we/effects.rs`, not changed per scope).

## v0.5.4 — stuck red grades, release workflow (2026-12-16)
`compat::check` saves a red "crashed" marker before each probe. Both browsers counted it as a
final grade, so the last wallpaper checked could stay red with Apply disabled. Now
`Cache::verdict_during` reports the marker as Unknown while the checker runs, and
`poll_grades` re-reads the cache once the process has exited (a real crash still ends red).
Checked live on Linux (GTK, Xvfb); the Windows change is the same logic, compiled only.
`.github/workflows/release.yml` builds and packages both platforms on every push to main.
To release: bump `Cargo.toml`/`Cargo.lock`, push, then push an annotated tag `vX.Y.Z`; the
text after the tag's subject line becomes the release notes.
Testing without a GPU: use `GALLIUM_DRIVER=softpipe`. Mesa 25.2.8 llvmpipe shows mpv video as
black, in plain `mpv --vo=gpu` too. Linux is still untested on a real GPU.

## v0.5.0 — Linux port (2026-12-13)
Linux code lives in `src/linux/` (pulled in with `#[path]` from `lib.rs`, so module paths
match Windows); shared files only gained `cfg` blocks. GL renders into FBOs with D3D's
top-down layout and vertex shaders negate clip y, so the WE code paths are shared; windows
get a flipped blit on present. Before mpv renders, `GlHandle::prepare_foreign` unbinds our
samplers (a bound sampler overrode mpv's filtering and broke colours). Tested only headless
(Xvfb + Openbox, sway headless) on llvmpipe: images, video, multi-monitor, hotplug,
occlusion pause/resume, IPC, tests (80 pass). Not yet run on a real GPU/desktop.
`litewall-ui` on Linux is `src/bin/ui/gtk.rs` (GTK 4.0 API, ListView), sharing
`ui/library.rs` with Windows; it is behind the default `ui` feature.

## v0.4.0 — tray item, compatibility grades, opt-in web wallpapers (2026-12-12)
**Tray / grades:** tray menu "Open wallpaper browser" (also double-click). `src/compat.rs` grades every item green/yellow/red; video/scene items are loaded offscreen (`litewall compat`, cached in compat.json by file stamp + version), web/application/missing-dependency items are graded statically. With web on: 234 items → 118 green, 106 yellow, 10 red (9 `.mdl` 3D scenes, 1 text-only scene).
**Web engine (`src/web.rs`):** off by default (`web_wallpapers`, `litewall web on|off`, UI checkbox). WebView2 via `webview2-com` 0.38 (static loader, no DLL). One environment per daemon; one controller per display, parented to the surface window (no swapchain for web surfaces; `Content::web()`), synced from `update_play_states` → `sync_web`. Page served from `https://litewall.web/` (virtual host → wallpaper folder). Injected shim: `wallpaperPropertyListener` setter delivers `applyGeneralProperties({fps})` + `applyUserProperties` (project properties with property-preset overrides), no-op audio/media listeners, batching `requestAnimationFrame` capped at 30 fps (or the display/global cap) that sleeps on `setTimeout` between frames. Popups, downloads and permission prompts blocked. Covered/locked: `IsVisible=false` + `TrySuspend` + memory target LOW. User pause: `CapturePreview` PNG → `desktop::Still`, then hide/suspend (capture 0.1–4.3 s depending on page).
**RAM budget (`web_memory_mb`, default 50, 0 = off):** Chromium switches give 4 processes (browser with in-process GPU and network, one renderer — site isolation off so YouTube iframes share it — storage utility, crashpad). Real floor without trimming measured 65–75 MB (even `--single-process` 65 MB), so `web::Trimmer` applies OS hard working-set caps of 60% of budget (30 MB) to every child (`SetProcessWorkingSetSizeEx` HARDWS_MAX) and `EmptyWorkingSet` when the daemon+children private working set passes 90% of budget; checks every 250 ms for 6 s after any change, then 2 s, 30 s when nothing plays. Caps below ~28 MB thrash (22 MB → 243% of a core on Cyberpunk). Cost: Cyberpunk Rain 29 → ~35–50% of a core; 3 displays of it 159% → 220%. Commit charge is unchanged (~150–380 MB); only resident memory is capped.
**Measured (tests/web_live.py, all 17 installed web wallpapers, 1920x1080, 30 fps cap, RX 9070 XT):** steady playing 21–44 MB total (daemon + WebView2, private working set), peak after load 28–48 MB; first-second load spike up to 52 MB before caps apply; paused 6–36 MB at 0% WebView2 CPU/GPU; CPU playing 3–77% of one core (ZZZ TV ~80–100%, page-inherent: 83–100% uncapped). 30 fps cap: Rain Drops 63% → 35% of a core vs 60 fps. Timer-driven pages (`setInterval`) are not throttled. `tests/web_live.py` also checks pause/resume and process cleanup (none left after `web off`, switching to video, or quit).
**Static web issues** (`web::issues_for`, UTF-8/UTF-16 sources): audio listener → "audio visualisation stays still", media integration, mouse handlers → "mouse interaction is not forwarded", file/directory properties.
**Verification:** fmt, clippy (20/27 pre-existing), 88 unit tests, video_live bridge/still/caps/final, ui_live, occlusion/stagger/tray live tests PASS. Resume latency today 17–26 ms on both this build and 92db63f (A/B, machine load), vs 14 ms earlier.
Open: mouse forwarding (needs composition hosting), audio input for visualisers, `setInterval` throttling, per-display still capture on uncover-while-paused flashes one resumed frame.

## Review fixes — staggered pause and slow tick (2026-12-12)
**Staggered pauses across displays:** `video_trim_plan` parks each video slot once it is trim-due, giving it a resume buffer from a shared 96 MiB budget that already accounts for frames held by other slots. It retires the D3D device only when every slot is due. Slots that are still playing keep the device. `park_video` freezes only due outputs, so a display that pauses early no longer blocks or gets torn down by one that pauses later. Hardware test `staggered_video_trim_reserves_existing_buffers`. Live `tests/stagger_live.ps1`: this desk had user windows covering DISPLAY1/3, so the test used the covered-secondary variant (parked from the start, never decoded a frame). Primary played at 61/s, device retained (1 decoder). Global pause: 0 decoders, 172.39 → 15.39 MiB, device retired, no retain warning. Primary resumed at 61/s; covered secondary stayed parked. The window-driven variant (secondary decoded, then paused) needs an uncovered secondary and was not run live. It is covered only by the hardware test.
**Slow ticks:** only the first buffered Present skips decoder work. Later ticks show the newest due bridge frame and keep advancing preroll, so overdue bridge frames can't starve the decoder reopen. The handoff to direct NV12 resyncs only if the clock is more than a frame ahead. `nv12_direct_matches_copy_and_trims` now checks a 100 ms late second tick and a monotonic handoff.
**Verification (release):** fmt check, `git diff --check`, build; `cargo test --release -- --include-ignored` 80 passed. Clippy: warnings only. `video_live.py`: bridge 14.87 ms resume, 58 first-second presents, max gap 47.21 ms, back to direct NV12. still: identical paused pixels, 15.39 MiB. caps 20.00/59.99/29.99. final: 14.48/17.98/12.98 ms (mean 15.15 vs 60.21 original, 177.19 pre-buffer), paused 15.39/15.89/15.89 MiB. `occlusion_live.ps1` PASS (171.64 → 15.39, 199.89 → 15.89 MiB, 0.00% GPU, timestamps kept, 62/s on resume). `smoke --all --settle 2 --out target/check/review-fixes`: 192/192 statuses match `verified` (180 ok, 12 prior refusals, 0 panics). Shaders 48/48.
Still open (not blockers): private memory while paused rises by up to 96 MiB of CPU NV12 frames plus one still per parked output. P010, very long GOPs and mixed scene+video still use the slower resume path.

## Buffered resume — initial release checks (before review fixes)
`python tests/video_live.py final control` (saved af63cba executables, target/check/final-28d4702917) vs `final release` (final-c6a4c8633f): H.264 1440p60, three 5.5s pauses, request to first observed Present mean 177.19 → 14.85 ms. Paused dedicated 114.89/143.64/143.64 → 15.39/15.89/15.89 MiB. **Cost:** process private at idle trim 171.4/157.1/156.8 → 329.0/308.5/302.2 MB from logs; neither private commit nor trimmed working set equals physical RAM in use. Buffer up to 96 MiB of future NV12 frames plus one 32-bit CPU still per parked output. No ongoing CPU decoding. One-off device creation, readback and synchronous MF calls can delay IPC. No accelerated resume claim for P010, mixed scene/video, very long GOP or arbitrary resolution.

An early IMF2DBuffer prototype resumed quickly but hit a 142 ms gap. Reusable staging texture instead: `bridge release` bridge-72a089b8ad observed 60 samples in first second, max gap 37.16 ms, returned to direct NV12. `still release` still-1896600bfa equal before/after snapshot pixels. Hardware oracle compares buffered and direct draws of the same sample. These checks do not establish scanout or rule out flicker. `tests/occlusion_live.ps1` maximized/fullscreen 15.39/15.89 MiB, zero presents and 0.00% GPU while covered. Review flagged staggered pause and slow tick cases for further work. Main worktree has unrelated uncommitted native UI changes; do not overwrite.

## Parking prototype
`python tests/video_live.py trim debug`: 15.39 MiB paused but 343 ms resume. `bridge debug` failed at 254 ms, 45 first-second presents. Next: bounded upcoming decoded samples for accurate restart.

## Device lifetime investigation (af63cba)
Release video_live trim failed 114.89 MiB, resume 219–226 ms. `cargo run --offline --locked --example residency` without presentation: device 15.39, open 15.64, decoded 142.39, trimmed 84.89, manager gone 84.89, device gone 0 MiB. Device lifetime matters independently of the swapchain; this does not identify individual driver allocations.

## VRAM branch — Phase 4: release verification and review corrections
Base 238c385 vs reviewed build (6fa1d26 plus this commit). No merge or push. Unchanged `powershell.exe -NoProfile -File bench/audit.ps1 LABEL 12`, three independent runs each, averaged per run. Raw in target/audit/{base1-27344,base2-36884,base3-9760,final1-21340,final2-30016,final3-24628}. Primary frame interval is 1000/presents per second, not scanout percentiles. Multi: side panels covered Maximized/Union, only primary presenting. Not a three-active-output load. CPU noisy; no significance claims.

| Case | CPU % | GPU 3D % | Codec 0 % | WS MiB | dedicated MiB | primary ms |
|---|---:|---:|---:|---:|---:|---:|
| video | 0.2054 → 0.1175 | 1.5071 → 0.9228 | 12.0213 → 12.2130 | 16.0700 → 16.3583 | 177.8906 → 172.3906 | 16.6606 → 16.6694 |
| paused | 0.0160 → 0.0054 | 0.0000 → 0.0000 | 0.0333 → 0.0000 | 3.4149 → 4.2075 | 120.6406 → 114.8906 | — |
| scene | 0.1641 → 0.1144 | 8.5698 → 7.9814 | 0.0000 → 0.0000 | 8.6148 → 8.4541 | 193.8945 → 193.3867 | 33.3500 → 33.3597 |
| multi | 0.2199 → 0.2111 | 1.4114 → 0.8743 | 12.0516 → 12.2380 | 16.8915 → 16.6615 | 252.4817 → 249.3984 | 16.6694 → 16.6645 |
| Resume to first observed present (ms) | — | — | — | — | — | 60.2097 → 172.1081 |

**Failed acceptance:** `python tests/video_live.py trim release` exits 1, 114.89 MiB vs <50. Repeated manual pauses (baseline/final modes, 5.5 s): 120.64/190.15/213.15 → 114.89/143.64/143.64. Retained output explains only part; investigate driver allocation lifetimes with ETW before dropping visible frames. Resume samples 67.160/56.320/57.149 → 220.623/100.892/194.809 ms: slower despite correct position (-20 to +150 ms probe tolerance). No claim of seamless scanout/audio. WS increased video and paused, codec increased video/multi, intervals slightly longer video/scene. No overall win claimed.

Review supersedes Phase 3's fail-on-non-SRV behavior: transactional view changes, logged GPU-only copy fallback when MF returns inaccessible planes; hardware regression forces fallback and compares with oracle. Seek preroll yields after ~3 ms batches while retaining previous display; errors reset reader. MF open/individual synchronous reads can still block. Long GOP, loop boundaries, device changes, P010 and unsupported bind negotiation need more testing.

`cargo build --release --offline --locked`, `cargo fmt --all --check`, audit guards and diff check pass. Debug test 73 pass/6 ignored; `cargo test --release --offline --locked -- --include-ignored` 79 pass, none ignored. Release Clippy all targets succeeds with 27 lib-test warnings (20 duplicates). `python tests/shaders_check.py target/release/litewall.exe`: 48/48 stock clean, both target scenes pass. `target/release/litewall smoke --all --settle 2 --out target/check/verified`: 192 tested of 234 indexed; 180 OK, 12 prior refusals, zero new failures or panics; 35 direct NV12. Workshop diagnostics X3571 ×16, X3206 ×16, X3570 ×5, X3078 ×1, X4008 ×1 (2440553694 constellation division by zero); no error X in stderr. No visual certification from compilation. Keep official side-by-side checks for pow domains, depth loop, spectrum, caustics, conditioned groups and missing assets.

`tests/occlusion_live.ps1`: maximized 172.39 → 114.89 MiB, fullscreen 217.14 → 143.64, both zero presents/0.00% GPU covered, resumed 62/63 presents per sample second. Parallax live passed (7.83 mean delta). `python tests/video_live.py caps release`: 19.997/59.992/29.996 FPS all visible; direct probe passed. See target/check/{measurements.json,verified.stderr,review-clippy.log,trim.log,occlusion.log}.

## VRAM branch — Phase 3
`MF_SOURCE_READER_D3D11_BIND_FLAGS` requests shader access; H264 here returns flags 0x208, NV12 array size 12. Full-array views rejected (E_INVALIDARG). Single-slice plane views cached per pool, sample retained through all clone draws. No GPU copy in video playback; test-only copy oracle compares 16 decoded frames after identical 256×144 presentation (failed with slice zero, passed with actual indexed views). Non-SRV decoders now fail explicitly; P010 unverified. Debug 35/35 video smoke. `python tests/video_live.py caps debug`: one MF pool, 19.997/59.992/29.996 presents/s. Use config `"monitor_fps":{"DISPLAY1":20,"DISPLAY2":60,"DISPLAY3":30}` then reload. These cap draws/presents, not the shared content clock. GetDesc1 returned two buffers in DXGI_FORMAT_B8G8R8A8_UNORM (87) for all three. Mixed audit layout loads a second 4K scene, not three independent video decoders. No sharing of a final scene render across different viewport/parallax transforms.

## VRAM branch — Phase 2
Delay swapchain creation until first use. Preserve presented frame on pause. After 250 ms release pending sample, video texture, flush/deselect reader and remove transforms, clear scene scratch RTs and context bindings, flush and call IDXGIDevice3::Trim. Seek through preroll to avoid replaying the previous keyframe; time logged to first Present, not scanout. `python tests/video_live.py resume debug` failed before seek fix; afterward 223.74ms at ~3.6s. No audio path. `tests/occlusion_live.ps1 -Profile debug` passed twice (maximized 178.89→120.64 MiB, fullscreen 217.14→143.64 MiB, zero presents and 0% GPU covered). **Target missed**: `python tests/video_live.py trim debug` still fails <50. Isolated probe: empty 15.39, paused 120.64, cleared 90.64 MiB. 30 MiB attributable to retained presented surface; driver/MF residual not resolved. Repeated pause growth already present at base. No guarantee against visible stutter.

## VRAM branch (238c385) — Phase 1
Formatting only e2f8874. `python tests/shaders_check.py target/debug/litewall.exe`: originally six stock compiler warnings, now 48/48 with no compiler warnings. Preserve unrelated asset diagnostics (refractnormal, waterflowphase, waterripplenormal absent). Normalize matched HLSL signatures only: fixed-count depth unroll, explicit vector projections and nonnegative pow domains. Water caustics uses the supplied vec4 mask UV; 32 scalar audio varyings now occupy eight float4 registers. 2559267316 and 2956847316 smoke passed with no diagnostics on the targeted passes (hue_shift and gradient_color still warn). No audio runtime implied.

_Audit worktree: audit/parity-efficiency, base f2c6a8d. See Phase 4 results for the latest measured state. Historical release notes follow the audit._

## Audit branch — Phase 1, baseline f2c6a8d (historical entries below are not acceptance tests)

Windows 11 / RX 9070 XT: DISPLAY1 1920×1080@144, primary 2560×1440@210, DISPLAY3 1080×1920@144. `desktop.rs` asks Progman for WorkerW (observed ProgmanChild; classic sibling and Progman fallback). `daemon.rs` owns a surface per monitor, shares path-keyed content slots, polls occlusion and responds to events, sleeps on messages/high-resolution timer, trims after 5s paused. `gfx/mod.rs` uses D3D11, flip-discard and Present(0); `media/video.rs` negotiates DXGI NV12/P010, copies one subresource into a sampleable texture, then shades YUV. Snapshot readback is separate. `loader` → project/pkg + layered VFS → property resolution → scene → render/effects (translated HLSL, reflected globals, ping-pong and named targets); CPU particle simulation → particle_gpu. No live puppet or script runtime.

Ranked gaps from source inspection (not measured WE deltas):
1. Blocking: 3D, web playback, SceneScript, text, sound/FFT and puppet deformation absent. Preset defaults are not live WE overrides. No synchronized official-build reference captures. Previews and compilation cannot prove parity.
2. High: composition variants collapsed, full-screen copies not isolated child buffers; hidden ancestors lost, only Z rotation, center/anchor handling incomplete. Verify order, UV insets, DPI, blend/color controls, HDR/bloom and LUT. Effects iterate authored order but use identity transforms, same current/previous pointer, constant parallax, no true depth/simulation or verified frame delta. Compiler diagnostics dropped on success. Blob-only shaders and unsupported passes remain gaps.
3. High: clamped cross-monitor mouse, unused influence, synthetic shake, paths unverified, particle approximations/caps (trail sprites, generic materials, turbulence, children and control points); clone-specific mouse simulation suspect. Nonfinite number strings can contaminate transforms.
4. Efficiency: GPU video copy; per-pass uniform map clones, allocations for constants and bindings, drawable list and changed path clones per frame; linear parent/particle searches. Shared clock not independent display caps; periodic polling, shader reuse, long-run COM lifetime and resume jitter require instrumentation.

`cargo build --release --locked`, `cargo test --release --locked`: 68 passed, 5 ignored then all 5 passed explicitly. Reader.format dead-field warning. `cargo fmt --check` fails at baseline; Clippy warnings in target/audit/clippy.before. `litewall shaders`: 48/48 stock. Live parallax passed (9.37 mean channel difference; animated snapshot not proof). PowerShell occlusion test first aborted on expected startup stderr; retry handling narrowed to readiness probe. Pilot discarded: AMD counter is Video Codec 0, not VideoDecode; existing windows already covered side monitors. No Steam writes or changes to original branch.

**Phase 1 smoke record:** `litewall smoke --all --settle 2 --out target/audit/base` (original checkout) 180 OK / 192, zero panics; 9 unsupported .mdl + no drawable layers 3358966387, 3449595825, 764162681. Logs in `target/audit/base.stderr` show Workshop compile failures despite successful frames: CRT 2116673772 X3003 duplicate lw_mod; caustics 2545066564 X3018 .zw; oscilloscope 2799421411 X4571 34 VS outputs vs 32 (twice); frame builder 3676150801 X3000 unexpected dot. Live occlusion retry passed both modes: no presents and 0.00% GPU while covered, 62/61 presents on resume (approx. one-second windows).

### Phase 1 preliminary measurements (supersede before comparison) —

Independent review found a small upward FPS bias: status calls straddled a shorter CPU sample window. Coverage/paused-state and daemon ownership checks also need tightening. Do not use these FPS values as acceptance criteria.

Command: `powershell -NoProfile -File bench/audit.ps1 before 12`

Raw `target/audit/before-4024/`. Machine CPU and process GPU %, AMD Video Codec 0 (not decode-exclusive), working set and dedicated VRAM MiB. Primary interval = reciprocal present throughput, **not** jitter/scanout. 4s warmup, 12 counter samples. 1440p60 H264 and Workshop 2683675669 Hyper Beast (18 effects, 16 particle systems, camera parallax) ignore coverage; multi uses actual governor, scene on 1 maximized over, video cloned on 2/3. DISPLAY3 also union-covered by existing windows; not a controlled single-cover run. No windows moved. Repeat with `after 12`; compare coverage first.

|Case|CPU|3D|Codec|WS|VRAM|presents/s 1,2,3|primary ms|
|---|---:|---:|---:|---:|---:|---|---:|
| video | 0.385 | 1.266 | 11.940 | 17.232 | 178.141 | [0, 60.141, 0] | 16.63 |
| paused | 0.005 | 0.000 | 0.038 | 3.483 | 120.641 | [0, 0, 0] | — |
| scene | 0.149 | 7.242 | 0.000 | 8.663 | 193.894 | [0, 30.068, 0] | 33.26 |
| multi | 0.332 | 1.619 | 12.080 | 16.895 | 258.148 | [0, 60.064, 0] | 16.65 |

### Phase 1 corrected baseline — target/audit/before-32220

Same command and units as above. CLI midpoint timing, sample validity, endpoint coverage, pause state and daemon ownership checks now enforced. Both occlusion cases passed live again (0 presents, 0.00% GPU; resumed 62/63). The two-covered layout is repeatable but the one-covered-only scenario and frame jitter are still outstanding.

|Case|CPU|3D|Codec|WS|VRAM|presents/s 1,2,3|primary ms|
|---|---:|---:|---:|---:|---:|---|---:|
| video | 0.435 | 1.529 | 12.145 | 16.156 | 177.391 | [0, 60.016, 0] | 16.66 |
| paused | 0.005 | 0.000 | 0.035 | 3.277 | 120.641 | [0, 0, 0] | — |
| scene | 0.219 | 8.431 | 0.000 | 8.706 | 193.894 | [0, 30.098, 0] | 33.22 |
| multi | 0.155 | 1.373 | 11.816 | 17.081 | 258.148 | [0, 59.993, 0] | 16.67 |

### Phase 2 scoped parity pass (not full WE equivalence)

72 debug library tests passed, 5 opt-in. Each regression failed before its fix. Manual WE comparison protocol: same preset/defaults, monitor, DPI, time and cursor; compare full-resolution frames, not previews.
- 4f0c7f6: sweep beyond both edges onto adjacent displays; camera motion no longer stops at the boundary. Smoothing scale and influence still require measurement.
- 63a0268: hide a grandparent locator; child particles/images should disappear, visible sibling unchanged. Test forward references and cycles. Static visibility only.
- 0b05c37: on a private scene copy compare invalid bool, NaN, overflow and bad vector components with omitted/default fields. Other parsers not exhaustively covered.
- 8bbdb3a: full D3D compiler diagnostics now retained, including successful builds.
- cda51a2: 2385178420 CRT scanline pass no longer collides with built-in mod. 20→21 active effects in smoke; compare scanline spacing, intensity and movement. Clock still unsupported; pulse/tint X3571 warnings. Remaining Phase 1 gaps are open, no official pixel-level sign-off.

### Phase 3 scoped efficiency pass

Per-pass uniforms persist instead of deep cloning. Refresh dynamic values, including dimensions per target, in place; keep authored defaults. Eight active SRV/sampler slots now use stack arrays. `cargo test --offline --lib globals_reuse_storage` failed on replaced storage before, passed after with changed time, width, texel size and unchanged authored alpha. 73 debug tests passed, 5 opt-in. No performance claim until measurement. MF decoder array (12 slices in video.log) still uses one GPU copy; no CPU readback in normal playback. No format/color conversion substitution. Other hot allocations, independent caps, strict zero-copy, long-run leaks and official parity remain open.

### Phase 4 — release checks

`cargo build --release --locked --offline` passed (unused Reader.format); `cargo test --release --locked --offline -- --include-ignored` 78 passed, zero ignored. `cargo clippy --offline --locked --release --all-targets --message-format=short` exited 0 (21 library, 27 test incl. duplicates; no new warning signatures); `cargo fmt --check` still fails as at baseline. `git diff --check f2c6a8d` clean. Logs under target/audit. `litewall shaders` 48/48, six previously silent warnings: depthparallax X3570, fluidsimulation_clear/lightshafts/pulse X3571, shimmer X3206 twice. Live parallax 9.38 mean difference. Occlusion refused twice (primary already maximized); after user uncovered it, both cases passed, 0 presents/0.00% GPU and 61/63 presents on resume. Full smoke then matched benchmark queued separately to avoid GPU contention.

### Phase 4 results — scoped build, not a parity or speed certification

`powershell -NoProfile -File bench/audit.ps1 before 12` and `after 12`, raw before-32220 → after-14456. Same inputs, sample counts, monitor coverage and midpoint timing. Harness subsequently rejects locked/inactive cases and uses direct isolated pipe assignment; verified original snapshots against conditions. Guard tests passed; live test repeated via pipe passed. Excluded partial after-5792: 3s pre-assignment status timeout during video startup (3523ms resync). Raised only the pre-assignment timeout to 10s and repeated **all** cases. Both multi logs show dropped frames at startup. Two covered monitors, not one. AMD codec counter is shared-purpose. Times below are throughput reciprocals, not frame latency/percentiles.

| Workload | Machine CPU % | 3D % | Codec % | WS MiB | VRAM MiB | FPS 1/2/3 | Mean ms primary |
|---|---:|---:|---:|---:|---:|---|---:|
| video | 0.435 → 0.377 | 1.529 → 1.602 | 12.145 → 12.090 | 16.156 → 15.937 | 177.391 | [0, 60.016, 0] → [0, 59.978, 0] | 16.66 → 16.67 |
| paused | 0.005 → 0.011 | 0.000 | 0.035 → 0.033 | 3.277 → 3.219 | 120.641 | [0, 0, 0] | — |
| scene | 0.219 → 0.070 | 8.431 → 9.072 | 0.000 | 8.706 → 8.773 | 193.894 | [0, 30.098, 0] → [0, 29.998, 0] | 33.22 → 33.34 |
| multi | 0.155 → 0.284 | 1.373 → 1.505 | 11.816 → 11.782 | 17.081 → 17.182 | 258.148 → 258.398 | [0, 59.993, 0] → [0, 60.026, 0] | 16.67 → 16.66 |

Single short runs: less CPU on primary scene/video, higher 3D usage and multi CPU. No net efficiency claim. Check startup stalls and repeat controlled A/B with one side uncovered and an actual presentation trace before accepting.

`litewall smoke --all --settle 2` matched all 192 IDs/statuses (180 OK, 12 errors, 0 panics). 52/180 RGB frames identical to **LiteWall baseline**, not official WE; animations and mouse were not synchronized. `target/audit/after.stderr`: X3571 ×56, X3206 ×16, X3570 ×5, X3078 and X4008 ×1 each (constellation variable shadow/divide by zero). Remaining errors X3018 water_caustics, X4571 oscilloscope twice. Frame builder no longer reported, not proven fixed. Inspect 3299228616 language/clock groups (79→10 layers, largest RGB change; author preview thumbnail MAE 46.5→29.9), 3122339805 Pixels (24.5→25.0), 3397664520, 3669800784, 3713073223, and 2385178420 CRT; previews are not acceptance tests. Also compare Hyper Beast lens flare, Shimmering Particles, Eagle Flag, Helldivers 2 and Oblivion. No live official WE frame captures; unresolved requirements remain as listed above. No integration into concurrently edited main or Steam installation.

## Historical stage (v0.2.0)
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

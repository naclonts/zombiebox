# Seed 42 horde performance handoff

November 29, 2026

The reported slowdown was 10–30 FPS outdoors with roughly 30 infected, heading north toward the hospital. The first pass focused on rendering and browser frame delivery. On Intel UHD Graphics (Comet Lake GT2), the optimized browser averaged **44 FPS**, up from **27 FPS** on the same route. The fixed-tick renderer benchmark reached **18.6 ms median**, equivalent to about 54 FPS for that frame budget. Holding 50–60 FPS throughout the browser run remains open.

## Measurements

The county repro uses seed `42`, First Person, and travel north from tile `(283, 258)` toward `y=243`. The fixed-tick benchmark stepped the game once per 640×360 frame and took 120 samples after warm-up. Both builds peaked at 42 visible infected. The browser test used headless Chrome with a 1280×720 viewport and measured action canvas updates over roughly two seconds of movement. Both browser runs ended at `(285, 243)`.

| Intel UHD metric | Baseline | Optimized |
| --- | ---: | ---: |
| Chrome average FPS | 26.7 | 43.7 |
| Chrome frame interval p50 | 34.9 ms | 22.1 ms |
| Chrome frame interval p95 | 55.6 ms | 30.6 ms |
| Fixed-tick frame p50 | 22.0 ms | 18.6 ms |
| Fixed-tick render and readback p50 | 15.7 ms | 11.6 ms |
| Fixed-tick render and readback p95 | 24.5 ms | 17.8 ms |
| Main-pass triangles at the end of the fixed-tick route | ~262,000 | ~148,000 |

Fixed-tick simulation took roughly 2.3–2.5 ms at the median. Its tail varied with concurrent CPU activity. In the final comparison, total fixed-tick p95 was 30.7 ms before and 39.8 ms after, so the total tail improvement remains unverified. The first isolation runs used llvmpipe. Disabling sun shadows there saved about 14 ms of median render and readback time. Suppressing zombie drawing saved roughly 6 ms. The isolation switches were temporary profiling changes.

## Code changes

- Cache the static sun depth map and refresh it when resident caster meshes change, the player moves half a metre from the last refresh, or the sun moves roughly 0.1°. Rebase the receiver matrix independently when the camera render origin changes.
- Divide each resident chunk's indices into spatial ranges and cull those ranges for both the world and shadow passes. Cull off-screen prototype instances before upload, with an exemption for first-person held meshes.
- Pack the horde's joint palettes into one staging upload and skip unchanged visibility texture uploads. Exclude daylight lamps whose contribution is zero and reduce sky and point-light shader work.
- Append offscreen pixel readback to the frame's command submission. The browser still receives raw RGBA frames. If a request takes at least one 60 Hz interval, start the next one as soon as the response is consumed, keeping a single request in flight and avoiding an additional wait for animation-frame dispatch.

The changes preserve the simulation tick rate, infected population, output resolution, and existing zombie detail bands.

## Verification

- The release browser build and Android ARM64 Rust check passed. No Android handset was attached for an on-device frame-pacing run.
- The headless renderer smoke ran through Birch Street damage, interiors, stairs, and a 35-visible-infected horde, then county landmarks, bridge crossing, and hospital revisits. Chrome smoke covered launch, First Person, camera switching, and touch layout.
- The renderer unit run passed 103 tests, including the extended shadow regression for replacing a cached caster. The documented pre-existing motorcycle dismount-yaw assertion still fails. The browser suite passed 14 of 15 tests. The camera protocol test expects same-timestamp look input to change the image immediately. A replay reproduced the failure on both binaries and confirmed the look applied once a simulation tick elapsed.
- The protocol replay compared rendered pixels across binaries and found differences. The scene smoke checked rendering behavior and readability. A controlled screenshot comparison from clean, identically built revisions is still useful for quantifying visual differences.

## Recommended next steps

1. Repeat the A/B with the other CPU-heavy work paused and collect a longer run on both the northbound road and immediately outside the hospital. Track p50, p95, and p99 alongside CPU simulation, scene preparation, GPU work, readback, and browser delivery. Run the same route on a modest physical Android handset and record its model and frame pacing during movement, aim, and firing.
2. Instrument the browser frame path to time pixel readback, HTTP response transfer, and canvas upload separately. A 640×360 RGBA frame is 900 KiB. If transfer or canvas upload owns the remaining gap, try a browser render-scale tier that preserves camera framing while reducing response dimensions. Compare delivered FPS and threat readability against the full-resolution run.
3. Profile county streaming spikes separately from steady play. Record dirty chunk count, mesh rebuild and upload time, and simulation ticks per frame. If late frames line up with chunk boundaries, prioritize spreading mesh preparation over several frames. If the GPU owns the remaining budget, measure tighter culling or cheaper distant geometry before changing zombie animation or AI.

For a manual browser replay, run `make run`, open `/?tx=283&ty=258&seed=42` on the local host, and move north in First Person. The local profiling sources are `/tmp/zombiebox-perf-local.rs` and `/tmp/zombiebox-horde-browser.cjs`. The fixed-tick source was built temporarily as a release example in `zombiebox-render3d` with the `gpu` feature. Use `/home/nathan/.codex_work/bin/node` for the Chrome script, passing its path first and the local server port second. It expects Chrome DevTools on port `9228`. On this host, the benchmarks selected Intel Vulkan using `VK_DRIVER_FILES=/usr/share/vulkan/icd.d/intel_icd.x86_64.json` and `WGPU_BACKEND=vulkan`.

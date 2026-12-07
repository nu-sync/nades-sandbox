# Digital Twin Architecture & Engineering Decisions

This document locks in the architectural decisions for bringing `nades-sandbox` to 1:1 visual parity with Counter-Strike 2 while maximizing **long-term maintainability, performance, and visual quality**.

---

## 1. Core Architectural Decisions

### Decision 1 · Scoped Clean-Room Digital Twin → Unified Production Cutover *(Shipped)*
- **Choice:** Build and validate the next-generation map renderer side-by-side in **`crates/twin`** (Phase 1 on Pack v4, Phase 2 on Pack v5), then promote its unified shaders, quality presets, mip-offset upload, and 6-pass Forward+ frame graph cleanly into **`crates/render`** (Phase 3), retiring both legacy `crates/render/src/map.wgsl` and the temporary `crates/twin` scaffolding.
- **Why:**
  - ~75% of the workspace (~29k LOC across `physics`, `effects`, `scene`, `mcp`, `control`, `sandbox`, `demo`, `source2`) has zero realism debt and encodes 70+ empirically calibrated decisions.
  - 95% of the realism debt lived in map packing (`crates/packer`) and map rendering (`crates/render/src/{map,post}.{rs,wgsl}`).
  - Building side-by-side enabled **pixel-for-pixel, millisecond-for-millisecond A/B comparisons** via `bench/twin.py` on identical cameras (`--map`, `--setpos`, `--setang`, `--eye`, `--size`, `--quality`, `--render`, `--bench-offscreen`) before retiring the legacy renderer.
  - **Cutover (Shipped in [S75](../decisions.md)):** `crates/render/` is now the single source of truth, `--debug shaded|ao|normals|depth|albedo|ibl|lights` lives directly on `nades-sandbox`, `bench/twin.py` was promoted to [`bench/quality.py`](../../bench/quality.py), and `crates/twin/` has been retired.

### Decision 2 · Explicit Forward+ Frame Graph with Depth-Normal Prepass
- **Choice:** Replace the single-pass uber-shader (`map.wgsl`) with an explicit multi-pass frame graph and modular WGSL shaders:
  1. **Depth + View-Space Normal Prepass** *(Medium / High / Ultra)* — draws opaque and alpha-tested geometry (`Alpha-to-Coverage` at 4× MSAA) to `Depth32Float` + `Rgba8Unorm` octahedral view-space normals.
     - **Why this matters:** Eliminates opaque PBR overdraw (critical as CS2 shaders, cubemaps, and indoor lights get heavier) *and* gives XeGTAO crisp geometry + normal-aware depth upfront.
  2. **Compute MSAA Resolve** *(High / Ultra)* — resolves 4× MSAA depth and view normals into single-sample textures via compute (mirroring Source 2 Viewer's compute resolve).
  3. **XeGTAO Compute Pass** *(Medium half-res; High / Ultra full-res)* — horizon-based ground-truth ambient occlusion + edge-aware bilateral denoise into an `Rgba16Float` AO buffer.
  4. **Sky + Forward PBR Opaque & Mask Pass** (`depth_compare: Equal` when prepass ran) — samples the denoised GTAO buffer and applies AO **strictly to indirect diffuse and specular occlusion** (with Jimenez multi-bounce AO on `Ultra`), never muddying direct sunlight or emissives.
  5. **Opaque Color Snapshot → Water, Glass & Effects Pass** — copies the resolved opaque HDR buffer when refractive surfaces are in view so `csgo_water_fancy` and `csgo_glass` can sample real scene color + depth for absorption and refraction.
  6. **Post-Processing Pass** — exposure reduction, 4-level compute bloom, tone curve, and 3D LUT (and later local `post_processing_volume` blending, local contrast, and vignette).

```mermaid
flowchart LR
    P["1. Depth+Normal Prepass<br/>(MSAA 4x + A2C on High/Ultra)"] --> R["2. Compute Resolve<br/>(Depth + View Normal)"]
    R --> AO["3. XeGTAO Compute<br/>(Horizon Integrate + Bilateral Denoise)"]
    AO --> F["4. Forward PBR Pass<br/>(Equal-Z, Indirect AO, Wetness, Foliage)"]
    F --> C["5. Opaque HDR Resolve + Copy"]
    C --> W["6. Water, Glass & Effects<br/>(Depth Absorption, Refraction, Fresnel)"]
    W --> Post["7. Exposure, Bloom, Tonemap, 3D LUT"]
```

### Decision 3 · Two-Stage Asset Ingestion Decoupled via Pack v5 *(Stages A & B Shipped)*
- **Choice:** Decouple renderer progress from binary parser work across three clean stages:
  - **Stage A (Shipped — Phase 1):** Proved the clean-room Forward+ frame graph, modular WGSL, `Low`/`Medium`/`High`/`Ultra` presets, 4× MSAA + A2C, XeGTAO, 16× anisotropy, wetness/puddles, backlit `csgo_foliage`, and refractive `csgo_water_fancy` / Fresnel `csgo_glass` on Pack v4.
  - **Stage B (Shipped — Phase 2 & Phase 3):** Single `nades_pack::VERSION = 5` bump adding `csgo_complex`/`csgo_vertexlitgeneric` PBR+emissive+detail params, `EnvMapArray` parallax-corrected BC6H cubemaps with SH normalization, `csgo_simple_3layer_parallax`, real `csgo_effects` `g_tMask1..3` masks, indoor lights (`light_omni2`/`light_barn`/`light_rect`) with 4-channel baked shadows, explicit `F_WETNESS` gating, and 2048 px mip-0 textures across all 7 pool maps + 3 shared packs (`shared/textures.pack`, `shared/effects.pack`, `shared/viewmodel.pack`).
  - **Stage C (Future — Direct Rust Source 2 Reader):** Swap the packer front-end from `Source2Viewer-CLI → glTF → Bun` to native Rust KV3 + `VBIB` reading in `crates/source2`, targeting the same Pack v5 layout—unlocking `env_decal`, `SceneAggregate` clutter, and removing Bun/glTF without touching the renderer.

### Decision 4 · Single Pack Serving All Four Quality Presets via Mip-Offset Upload *(Shipped)*
- **Choice:** One Pack v5 file on disk stores up to 2048 px mip-0 textures. At GPU upload time (`crates/render/src/upload.rs`), each `Quality` preset selects its starting mip (`Low`: ≤512 px, `Medium`/`High`: ≤1024 px, `Ultra`: ≤2048 px), anisotropy (`4×`/`8×`/`16×`), MSAA (`1×`/`4×`), and XeGTAO quality (`Off`/`HalfRes`/`FullRes`/`Ultra`).
- **Why:** Zero duplicate packs on disk, full 2048 px surface detail at default `Ultra`, 8 GiB 7-map residency available at `High` (1024 px), instant A/B benchmarking across all four presets, and WebGPU-spec-compliant MSAA sample counts (`1` and `4` across Metal, Vulkan, and DX12).

### Decision 5 · Modular WGSL Shaders Matching Source 2 Families *(Shipped)*
- **Choice:** Split shading logic into focused, composable WGSL modules inside `crates/render/src/shaders/` (`common.wgsl`, `lighting.wgsl`, `prepass.wgsl`, `resolve_msaa4.wgsl`, `resolve_1x.wgsl`, `gtao.wgsl`, `map.wgsl`, `transparent.wgsl`) alongside `smoke.wgsl`, `throw.wgsl`, and `post.wgsl`, retiring legacy monolithic `crates/render/src/map.wgsl`.
- **Why:** Cleaner maintenance, single source of truth in `crates/render/`, lower per-pipeline VGPR pressure, and direct 1:1 correspondence with Source 2 Viewer's `.slang` shader structure.

---

## 2. Cutover Criteria — All Four Gates Met & Shipped ([S75](../decisions.md))

1. **Visual superiority — MET:** Verified across all 7 Pack v5 maps in **[index.html](index.html)** (`de_nuke` indoor `EnvMapArray` cubemaps, brushed steel, blazing `F_SELF_ILLUM` lamps, 4-channel `light_barn` shadows; `de_cache` 3-layer parallax windows & wet puddles; `de_inferno` refractive fountain; `de_ancient` A2C foliage & SSS; `de_dust2` / `de_anubis` / `de_mirage` `csgo_vertexlitgeneric` metalness/tint & real `csgo_effects` masks).
2. **Transparent preset costs — MET:** Alternated `n = 5` preset tables below show `Low`–`Ultra` running 1.93–3.21 ms at `1280×720` and 3.80–12.22 ms at `2880×1800` Retina, with 3-tier VRAM scaling saving 23–59% below `Ultra` and keeping all 7 Pack v5 maps resident at `High` inside the 8 GiB budget.
3. **Full simulator & MCP integration — MET:** Dynamic throw `PointLight`s, arcs, flying grenades, flash stars, fire flipbooks/patches, volumetric smoke depth clipping (`High` 4× & `Low` 1×, `a_second_smoke_meets_its_own_frames_depth_on_new_targets` passed), v2 player POV viewmodels (`writes_depth()` + `resolve_depth_msaa4` keeping weapons crisp inside smoke), HUD/crosshair, byte-exact `nv12_vs_ffmpeg`, and MCP `verify` (23/23 checks) + headless `low`/`ultra` `view_render` & `lineup_render` all passed.
4. **Cross-platform green — MET:** `cargo test --release --workspace` (incl. `standalone.rs` & Pack v5 guard), ignored pack/packer/sandbox GPU tests, `cargo clippy --release --workspace --all-targets -- -D warnings`, `just check-windows`, and `just format-check` all passed with zero warnings.

---

## Phase 1 Measured Results (`crates/twin` on Pack v4)

Measured via [`bench/quality.py`](../../bench/quality.py) (then `bench/twin.py`, `.runs/twin-20261206-204541/`, **5 alternated rounds × 90 offscreen frames**, order reversed on odd rounds, warm-up launch discarded, macOS load average `7.54–8.69`).

### Visual Comparison (v1 vs `twin: low` vs `twin: ultra` vs `XeGTAO`)

![Phase 1 full-frame comparison](images/twin-phase1-sheet.jpg)

### 2× Detail Crops (MSAA + Sharpened A2C, Water, Wetness, XeGTAO)

![Phase 1 2x detail crops](images/twin-phase1-crops.jpg)

### Static Map GPU Allocation (`gpu_mb`, Mip-Capped per Preset)

*Pack v4 currently caps material textures to 1024 px at pack time, so `Medium`, `High`, and `Ultra` upload the full pack while `Low` slices off the top mip(s) down to ≤ 512 px on GPU upload (keeping lightmaps, light probes, and sky cubes full-resolution). Once Pack v5 retains 2048 px mips, `Ultra` unlocks full 2048 px surface detail while `Medium`/`High` remain capped at 1024 px.*

| Map | `Low` (512 px) | `Medium` / `High` (1024 px) | `Ultra` (2048 px cap) | `Low` VRAM Saved |
| :--- | ---: | ---: | ---: | ---: |
| `de_inferno` | 801.6 MB | 1,132.5 MB | 1,132.5 MB | −330.9 MB (−29.2%) |
| `de_nuke` | 422.7 MB | 592.7 MB | 592.7 MB | −170.0 MB (−28.7%) |
| `de_cache` | 695.8 MB | 960.6 MB | 960.6 MB | −264.8 MB (−27.6%) |
| `de_ancient` | 758.8 MB | 927.0 MB | 927.0 MB | −168.2 MB (−18.1%) |
| `de_anubis` | 459.0 MB | 612.3 MB | 612.3 MB | −153.3 MB (−25.0%) |
| `de_mirage` | 281.4 MB | 324.4 MB | 324.4 MB | −43.0 MB (−13.3%) |

### Frame Time Scaling (`median_ms` / `p95_ms`, Alternated `n = 5`)

| Scene (`map`) | Size | `v1` (`nades-sandbox`) | `Low` (1×, no AO) | `Medium` (1×, half AO, refract) | `High` (4× MSAA, full AO) | `Ultra` (4× MSAA, 4×4 AO, 16× AF) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `inferno_water` (`de_inferno`) | `1280×720` | 4.749 / 6.626 ms | **2.230** / 3.850 ms | 3.140 / 4.700 ms | 3.380 / 4.910 ms | **4.370** / 6.480 ms |
| `nuke_indoor` (`de_nuke`) | `1280×720` | 1.560 / 2.535 ms | 2.460 / 4.080 ms | 2.960 / 4.440 ms | 3.000 / 4.410 ms | 3.060 / 4.030 ms |
| `cache_courtyard` (`de_cache`) | `1280×720` | 2.479 / 3.590 ms | **1.790** / 2.770 ms | **2.120** / 3.220 ms | 2.670 / 3.520 ms | 2.970 / 4.330 ms |
| `inferno_water` (`de_inferno`) | `2880×1800` | 5.672 / 8.472 ms | **3.480** / 5.380 ms | **5.650** / 9.190 ms | 11.660 / 16.750 ms | 12.690 / 20.480 ms |
| `nuke_indoor` (`de_nuke`) | `2880×1800` | 1.840 / 2.771 ms | 3.140 / 4.950 ms | 5.490 / 7.890 ms | 8.310 / 11.410 ms | 12.170 / 15.870 ms |
| `cache_courtyard` (`de_cache`) | `2880×1800` | 3.589 / 4.708 ms | **2.890** / 3.860 ms | 4.180 / 5.050 ms | 8.390 / 9.050 ms | 10.580 / 12.480 ms |

Key observations:
- **Every preset holds > 75 fps even at full 2880×1800 Retina** (`Ultra`: 10.58–12.69 ms) and **230–335 fps at 1280×720** (`Ultra`: 2.97–4.37 ms).
- **`Low` fixes the white-milk water bug** via a non-refractive alpha-blended Fresnel path (skipping the full-frame HDR opaque copy) while cutting VRAM by **13–29%** and running **faster than `v1`** on Inferno and Cache.
- **Next-phase targets visible in the renders:** Cache's 47 `csgo_simple_3layer_parallax.vfx` windows (visible above the doorway in `cache_courtyard`) and Nuke's `csgo_complex.vfx` steel/emissives + `EnvMapArray` indoor cubemaps were addressed in **Phase 2 (Pack v5)** below.

---

## Phase 2 Measured Results (Pack v5 Across All 7 Maps)

Measured via [`bench/quality.py`](../../bench/quality.py) (then `bench/twin.py`, `.runs/twin-20261206-223801/`, **5 alternated rounds × 90 offscreen frames**, warm-up discarded, `vm.loadavg` `10.88–12.69`) and exported to **[index.html](index.html)**.

### 3-Tier Single-Pack VRAM (`gpu_mb`, Pack v5)

| Map | Disk Pack (MiB) | `Low` (512 px) | `Medium` / `High` (1024 px) | `Ultra` (2048 px) | `Low` vs `Ultra` Saved |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `de_inferno` | 1,855.7 | 945.1 MB | 1,282.5 MB | 1,895.7 MB | −50% |
| `de_cache` | 1,733.4 | 756.8 MB | 1,032.8 MB | 1,846.9 MB | −59% |
| `de_ancient` | 1,511.8 | 886.1 MB | 1,054.9 MB | 1,534.9 MB | −42% |
| `de_dust2` | 751.2 | 502.8 MB | 667.9 MB | 941.7 MB | −47% |
| `de_anubis` | 624.9 | 528.9 MB | 695.3 MB | 820.1 MB | −36% |
| `de_nuke` | 752.6 | 508.3 MB | 704.1 MB | 798.1 MB | −36% |
| `de_mirage` | 387.9 | 326.0 MB | 371.1 MB | 422.1 MB | −23% |

### Pack v5 Frame Time Scaling (`median_ms`, Alternated `n = 5`)

| Scene (`map`) | Size | `v1` (legacy) | `Low` (1×, no AO) | `Medium` (1×, half AO) | `High` (4× MSAA, full AO) | `Ultra` (4× MSAA, 4×4 AO, 2048 px) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `inferno_water` (`de_inferno`) | `1280×720` | 3.661 ms | **1.970 ms** | 2.890 ms | 2.810 ms | **3.140 ms** |
| `nuke_indoor` (`de_nuke`) | `1280×720` | 1.528 ms | 2.390 ms | 2.880 ms | 3.070 ms | **3.210 ms** |
| `cache_windows` (`de_cache`) | `1280×720` | 2.541 ms | **1.930 ms** | **2.270 ms** | 2.760 ms | **2.840 ms** |
| `cache_courtyard` (`de_cache`) | `1280×720` | 2.710 ms | **2.080 ms** | **2.500 ms** | 2.970 ms | **3.110 ms** |
| `inferno_water` (`de_inferno`) | `2880×1800` | 5.453 ms | **3.800 ms** | 6.070 ms | 9.970 ms | **11.360 ms** |
| `nuke_indoor` (`de_nuke`) | `2880×1800` | 1.985 ms | 3.130 ms | 5.660 ms | 9.710 ms | **10.740 ms** |
| `cache_windows` (`de_cache`) | `2880×1800` | 4.046 ms | **3.550 ms** | 5.260 ms | 11.040 ms | **12.220 ms** |
| `cache_courtyard` (`de_cache`) | `2880×1800` | 4.195 ms | **4.110 ms** | 5.140 ms | 12.140 ms | **10.980 ms** |

---

## Phase 3 Production Cutover Results (`nades-sandbox` & `nades-mcp`)

- **Default `Ultra` preset across the production stack:** `nades-sandbox --quality low|medium|high|ultra` (plus `NADES_SANDBOX_QUALITY`, persisted state, and `--ui` dropdown), `nades-control` `Quality` enum & `AppState.quality`, and optional `quality` on MCP `app_start`, `view_render`, `video_render`, and `lineup_render`.
- **Startup & steady offscreen (`de_cache`, `High` baseline via `bench/startup.py`):** `frame:presented` **172.2 ms** (`loaded` 135.1 ms) under moderate load (205.5 ms median under heavy 21–24 load); steady offscreen `2880×1800` **9.04–10.68 ms** median; visible footprint **2,193.8 MB** (GPU 1,849.7 MB), peak **2,311.1 MB**, max RSS **249.4 MB** (`Ultra` `de_cache` single-map startup: `presented` **199.8–226.0 ms**, `first_gpu` **22.2–32.5 ms**, peak **3,120 MB**).
- **7-map resident session at `High`:** All 7 Pack v5 maps stay resident simultaneously at **6,985 MB** GPU ledger / **7,619 MB** physical footprint (peak 8,172 MB, within the 8,589.9 MB SPEC §9 budget).
- **Simulator & MCP verification:** Smoke depth clipping (`High` 4× & `Low` 1×), molotov/incendiary fire + dynamic point lights, HE/flash bursts + arcs, v2 player POV viewmodels + HUD, `nv12_vs_ffmpeg` (0 byte diffs), and MCP `verify` (23/23 checks) + headless `low`/`ultra` `view_render` & `lineup_render` all verified green ([S75](../decisions.md)).

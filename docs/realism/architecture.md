# Digital Twin Architecture & Engineering Decisions

This document locks in the architectural decisions for bringing `nades-sandbox` to 1:1 visual parity with Counter-Strike 2 while maximizing **long-term maintainability, performance, and visual quality**.

---

## 1. Core Architectural Decisions

### Decision 1 · Scoped Clean-Room Digital Twin (`crates/twin`), Not a Full Rewrite
- **Choice:** Build a clean-room map renderer and test harness in **`crates/twin`** (library `nades_twin` + thin binary `nades-twin`) inside the existing workspace, running side-by-side against `crates/render` (`nades-sandbox`).
- **Why:**
  - ~75% of the workspace (~29k LOC across `physics`, `effects`, `scene`, `mcp`, `control`, `sandbox`, `demo`, `source2`) has zero realism debt and encodes 70+ empirically calibrated decisions. Rewriting the full app would waste weeks before improving a single pixel.
  - 95% of the realism debt lives in just ~9k LOC: map packing (`crates/packer`) and map rendering (`crates/render/src/{map,post}.{rs,wgsl}`).
  - A thin workspace twin binary has no dependency on `egui`, `winit`, `nades-mcp`, `nades-demo`, or `nades-physics`, yielding **2–3 second rebuild cycles** and zero risk of regressing the production app.
  - `nades-twin` implements the exact same `--map`, `--setpos`, `--setang`, `--eye`, `--size`, `--render`, and `--bench-offscreen` interface as `nades-sandbox` (plus `--quality low|medium|high|ultra`), enabling **pixel-for-pixel, millisecond-for-millisecond A/B comparisons** on identical cameras.
  - **Cutover:** Once `nades_twin` surpasses `crates/render` across visual and preset benchmarks, `crates/sandbox` adopts it cleanly and retires the legacy map renderer.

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

### Decision 3 · Two-Stage Asset Ingestion Decoupled via Pack v5
- **Choice:** Decouple renderer progress from binary parser work across three clean stages:
  - **Stage A (Immediate, zero repack):** `crates/twin` opens existing **Pack v4** files directly to prove the clean-room frame graph, modular WGSL, `Low`/`Medium`/`High`/`Ultra` presets, 4× MSAA + A2C, XeGTAO, 16× anisotropy, `in.paint.z` wetness/puddles, backlit `csgo_foliage`, and refractive `csgo_water_fancy` / Fresnel `csgo_glass` right away.
  - **Stage B (Pack v5 schema):** Single schema bump adding `csgo_complex`/`csgo_vertexlitgeneric` PBR+emissive+detail params, `EnvMapArray` parallax-corrected BC6H cubemaps, `csgo_simple_3layer_parallax`, real `csgo_effects` masks, indoor lights (`light_omni2`/`light_barn`/`light_rect`), 4-channel shadow metadata, local `post_processing_volume` boxes, and optional 2048 px mip-0 textures.
  - **Stage C (Direct Rust Source 2 Reader):** Swap the packer front-end from `Source2Viewer-CLI → glTF → Bun` to native Rust KV3 + `VBIB` reading in `crates/source2`, targeting the exact same Pack v5 layout—unlocking `env_decal`, `SceneAggregate` clutter, and removing Bun/glTF forever without touching the renderer.

### Decision 4 · Single Pack Serving All Four Quality Presets via Mip-Offset Upload
- **Choice:** One pack on disk stores the highest configured mip level (up to 2048 px in Pack v5; 1024 px in Pack v4). At GPU upload time, each `Quality` preset selects its starting mip (`Low`: ≤512 px, `Medium`/`High`: ≤1024 px, `Ultra`: ≤2048 px), anisotropy (`4×`/`8×`/`16×`), MSAA (`1×`/`4×`), and XeGTAO quality (`Off`/`HalfRes`/`FullRes`/`Ultra`).
- **Why:** Zero duplicate packs on disk, instant A/B benchmarking of memory and frame-time costs across all four presets, and WebGPU-spec-compliant MSAA sample counts (`1` and `4` across Metal, Vulkan, and DX12).

### Decision 5 · Modular WGSL Shaders Matching Source 2 Families
- **Choice:** Split shading logic into focused, composable WGSL modules inside `crates/twin/src/shaders/` (`common.wgsl`, `lighting.wgsl`, `prepass.wgsl`, `resolve.wgsl`, `gtao.wgsl`, `map.wgsl`, `water.wgsl`, `post.wgsl`) validated at unit-test time rather than growing a monolithic 2,000+ line shader.
- **Why:** Cleaner maintenance, lower per-pipeline VGPR register pressure on the GPU, and direct 1:1 correspondence with Source 2 Viewer's `.slang` shader structure.

---

## 2. Cutover Criteria (When `twin` Replaces `crates/render`)

The clean-room twin becomes the production renderer inside `crates/sandbox` once all four gates pass:
1. **Visual superiority:** Lower `blurred |Δ|` and higher full-res SSIM than `nades-sandbox` across the 7-map baseline and the 5 map/indoor stress cameras (water, Nuke indoor metal/lamps, Cache parallax windows/wetness, Ancient foliage, Dust2/Mirage).
2. **Transparent preset costs:** Measured `Low` / `Medium` / `High` / `Ultra` benchmark tables proving `Medium` stays within interactive 120 Hz headroom while `High`/`Ultra` deliver clear, documented parity gains.
3. **Full simulator integration:** Throw arcs, grenades, fire flipbooks, volumetric smoke composite (with probe lighting and ground shadows), and `nades-mcp` 66-check `verify` pass cleanly on `render-v2`.
4. **Cross-platform green:** `cargo test --release --workspace`, `cargo clippy --release --workspace --all-targets -- -D warnings`, and `just check-windows` all pass.

---

## Phase 1 Measured Results (`crates/twin` on Pack v4)

Measured via [`bench/twin.py`](../../bench/twin.py) (`.runs/twin-20261206-204541/`, **5 alternated rounds × 90 offscreen frames**, order reversed on odd rounds, warm-up launch discarded, macOS load average `7.54–8.69`).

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
- **Next-phase targets visible in the renders:** Cache's 47 `csgo_simple_3layer_parallax.vfx` windows (visible above the doorway in `cache_courtyard`) and Nuke's `csgo_complex.vfx` steel/emissives + `EnvMapArray` indoor cubemaps remain the biggest remaining gap and are slated for **Phase 2 (Pack v5)**.

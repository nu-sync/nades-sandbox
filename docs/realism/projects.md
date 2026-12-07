# Realism Projects, Pack v5 Plan & Quality Presets

This roadmap tracks the projects derived from [gap-analysis.md](gap-analysis.md), prioritized around **map surface and indoor fidelity** and backed by **configurable quality presets (`Low`, `Medium`, `High`, `Ultra`)**. **Phases 1, 2 (Pack v5 across all 7 maps), and 3 (Production Cutover into `nades-sandbox` and `nades-mcp`) are now shipped and verified**—open **[index.html](index.html)** for the interactive Pack v5 visual & performance comparison and [architecture.md](architecture.md) / [S75](../decisions.md) for measured numbers.

---

## 1. Quality Presets & Cost-Benchmarking Framework *(Shipped)*

`nades-sandbox` now ships with four named presets (`--quality low|medium|high|ultra`, `NADES_SANDBOX_QUALITY`, persisted state, `--ui` selector, and an optional `quality` parameter on MCP `app_start`, `view_render`, `video_render`, and `lineup_render`), defaulting to **`Ultra`** (full 2048 px surface detail, 4× MSAA, 4×4 XeGTAO, 16× AF; use `--quality high` when keeping all 7 Pack v5 maps resident simultaneously within [SPEC.md §9](../../SPEC.md)'s 8 GiB budget — **6,985 MB** GPU ledger / **7,619 MB** physical footprint):

| Feature / Knob | `Low` *(Fastest / Budget)* | `Medium` *(Balanced Interactive)* | `High` *(1024 px / 7-Map Resident)* | `Ultra` *(Shipped Default · 1:1 CS2 Parity)* |
|---|---|---|---|---|
| **Anti-Aliasing** | Off (1×) | Off (1×) | **4× MSAA + sharpened A2C** *(compute resolve)* | **4× MSAA + sharpened A2C** *(compute resolve)* |
| **Ambient Occlusion (XeGTAO)** | Off | **Half-res XeGTAO** *(indirect only)* | **Full-res XeGTAO** *(indirect + multi-bounce)* | **Full-res XeGTAO 4×4** *(indirect + multi-bounce)* |
| **Material Texture Cap** | 512 px | 1024 px | **1024 px** *(Pack v4-class resident VRAM)* | **2048 px** *(full Pack v5 mip-0)* |
| **Anisotropic Filtering** | 4× | 8× | **16×** | **16×** |
| **CS2 Material Shaders** | Basic PBR + fast Fresnel water | `complex` + `vertexlit` + 3-layer parallax + refractive water/glass | **Full Pack v5 set** (`complex` metal/emissive/tint/detail, 3-layer parallax, refractive water, Fresnel glass, foliage SSS, `F_WETNESS` puddles, real `csgo_effects` masks) | **Full Pack v5 set** at 2048 px |
| **Reflections (`EnvMapArray`)** | Sky cube only | Local parallax-corrected indoor cubemaps | **Parallax-corrected indoor cubemaps** + SH normalization + specular AO | **Parallax-corrected indoor cubemaps** + SH normalization + specular AO |
| **Indoor Direct Lights** | Sun + throw `PointLight` | Sun + throw `PointLight` | **Sun + indoor lights (`omni2`/`barn`/`rect`) + 4-ch baked shadows + throw `PointLight`** | **Sun + indoor lights (`omni2`/`barn`/`rect`) + 4-ch baked shadows + throw `PointLight`** |
| **Volumetric Smoke & Post** | 16-sample stills / 4-sample video, master `.vpost` | 16-sample stills / 4-sample video, master `.vpost` | 16-sample stills / 4-sample video, master `.vpost` *(local volumes & CSM planned in P7b/P8)* | 16-sample stills / 4-sample video, master `.vpost` *(SSR & froxel fog planned in P8)* |

### How Every Preset & Project Is Benchmarked

Each project lands with a paired benchmark matrix comparing `Low` / `Medium` / `High` / `Ultra` (alternated runs, `n ≥ 5`, load average recorded, matching `AGENTS.md` rules):
1. **Frame cost (`--bench-offscreen` + `wgpu-profiler` GPU pass timestamps):** Total ms/frame at 1920×1080 and 2880×1800, plus per-pass breakdown (Opaque/Mask, MSAA resolve, XeGTAO, Water/Glass, Smoke, Post).
2. **Memory & pack cost (`upload_memory`, `bench/resident.py`):** Per-map VRAM delta, pack size on disk, and 7-map resident footprint.
3. **Visual fidelity (`bench/realism.py` v2):** Existing 7-map `blurred |Δ|` plus full-res **SSIM / chroma delta** across a **dedicated map-fidelity stress suite**:
   - **Nuke A site** (indoor `csgo_complex` metal, wall lamps, epoxy floor reflections)
   - **Inferno B fountain & Anubis canal** (`csgo_water_fancy` refraction/reflection)
   - **Cache A outdoor & indoor** (`csgo_simple_3layer_parallax` windows, wet floor `paint.z`, indoor cubemaps)
   - **Ancient T / temple** (`csgo_foliage` translucency, Alpha-to-Coverage canopies, SSAO)
   - **Mirage & Dust2** (`csgo_vertexlitgeneric`, fences/antennas MSAA, shadowed corners)

---

## 2. Project Sequence (Ordered for Map Surface & Indoor Fidelity)

```mermaid
flowchart TD
    P1["P1: Quality Presets & Realism Stress Benchmark"] --> P2["P2: 4x MSAA + Alpha-to-Coverage (Renderer-only)"]
    P1 --> P3["P3: XeGTAO Screen-Space AO (Renderer-only)"]
    P1 --> P4["P4: Pack Format v5 Schema & Packer Upgrade"]
    P4 --> P5["P5: csgo_complex, csgo_vertexlitgeneric & Local Cubemaps"]
    P4 --> P6["P6: Dedicated Surface Shaders (Water, Parallax Windows, Glass, Foliage, Wetness)"]
    P5 --> P7["P7: Indoor Direct Lights, Dynamic Shadows & Probe-Lit Smokes"]
    P6 --> P7
    P7 --> P8["P8: Local Post Volumes, Full .vpost & Volumetric Fog"]
    P4 -.-> P9["P9: Direct Source 2 VPK/Mesh Reader in Rust"]
    P5 -.-> P10["P10 (Deferred): Probe-Lit PBR Viewmodels"]
```

---

### P1 · Quality Preset Scaffolding & Benchmark Harness — **Shipped** ([S74–S75](../decisions.md))
- **Delivered:** `Quality` / `QualityConfig` (`Low`, `Medium`, `High`, `Ultra`, default `Ultra`) in `crates/render/src/quality.rs`, `crates/control`, `crates/mcp`, and `nades-sandbox` (`--quality`, `--debug`, `NADES_SANDBOX_QUALITY`, persisted state, `--ui` dropdown), plus [`bench/quality.py`](../../bench/quality.py) and **[index.html](index.html)**.

### P2 · Hardware MSAA (4×) + Alpha-to-Coverage + Compute Resolve — **Shipped** ([S74–S75](../decisions.md))
- **Delivered:** Depth + octahedral view-space normal prepass with sharpened 4× MSAA Alpha-to-Coverage on `Stage::Mask`, compute resolve (`resolve_msaa4.wgsl` / `resolve_1x.wgsl` + depth-only re-resolve for forward depth writers), and MSAA-matched `ThrowLayer` scene rendering in `crates/render/`.

### P3 · XeGTAO Screen-Space Ambient Occlusion — **Shipped** ([S74–S75](../decisions.md))
- **Delivered:** Intel XeGTAO horizon-based compute AO + 5×5 cross-bilateral edge-aware denoiser (`crates/render/src/shaders/gtao.wgsl`) with half-res (`Medium`), full-res (`High`), and 4×4 (`Ultra`) modes, modulating indirect diffuse (with Jimenez multi-bounce recovery) and specular AO only.

### P4 · Pack Format v5 Milestone (Unified Realism Data Schema) — **Shipped** ([S75](../decisions.md))
- **Delivered:** `nades_pack::VERSION = 5` across all 7 pool maps + 3 shared packs (`shared/textures.pack`, `shared/effects.pack`, `shared/viewmodel.pack`):
  1. Expanded material parameters (`Shading::Complex` metalness/emissive/tint/detail, `Shading::Parallax` 3-layer windows + cubemaps, explicit `F_WETNESS` gating, real `g_tMask1..3` on `Shading::Effects`).
  2. Per-map `EnvMapArray` parallax-corrected BC6H indoor cubemap volumes with SH normalization.
  3. Indoor direct lights (`light_omni2`, `light_barn`, `light_rect`) and 4-channel `direct_light_shadows` metadata.
  4. Single-pack 2048 px mip-0 storage with upload-time mip-offset slicing (`crates/render/src/upload.rs`) serving `Low` (512 px), `Medium`/`High` (1024 px), and `Ultra` (2048 px).
  - *Remaining optional v5+ extensions:* local `post_processing_volume` boxes and `env_volumetric_fog_controller` (tracked under P8).

### P5 · Core Map PBR (`csgo_complex`, `csgo_vertexlitgeneric`) & Local Parallax Cubemaps — **Shipped** ([S75](../decisions.md))
- **Delivered:** `Shading::Complex` PBR metalness, `F_SELF_ILLUM` HDR emissives feeding bloom, `F_TINT_MASK`, detail textures, and per-draw parallax-corrected `EnvMapArray` indoor cubemaps with SH normalization in `crates/render/src/shaders/{lighting,map}.wgsl`.

### P6 · Dedicated CS2 Surface Shaders (Water, Parallax Windows, Glass, Foliage, Wetness) — **Shipped** ([S75](../decisions.md))
- **Delivered:** Opaque HDR snapshot + Pass 5 transparent shading (`crates/render/src/shaders/transparent.wgsl`) and Pass 4 surface upgrades:
  1. `csgo_water_fancy.vfx`: Beer-Lambert depth absorption, dual scrolling ripples, Fresnel cubemap reflection, scene refraction (and fast Fresnel fallback on `Low`).
  2. `csgo_simple_3layer_parallax.vfx`: 3-layer tangent-space interior ray-offset with outer glass Fresnel reflection (all 47 Cache windows & 9 Inferno windows).
  3. `csgo_glass.vfx`: Schlick Fresnel reflection and tinted refraction.
  4. `csgo_foliage.vfx`: Backlit sun translucency and attenuated AO.
  5. `csgo_environment_blend.vfx` explicit `F_WETNESS` puddles (`in.paint.z`) and `csgo_effects.vfx` real `g_tMask1..3` masks.

### P7 · Indoor Direct Lights *(Shipped)*; Dynamic Shadows & Probe-Lit Smokes *(Remaining)*
- **Shipped ([S75](../decisions.md)):** Stationary/baked-shadow indoor direct lights (`light_omni2`, `light_barn`, `light_rect`) with per-draw light lists and 4-channel `direct_light_shadows` masking, plus dynamic throw `PointLight`s in `lighting.wgsl`.
- **Remaining follow-ups (P7b):** On-demand shadow atlas for unbaked dynamic indoor lights, 2–3 cascade **Sun Cascaded Shadow Map (CSM)** for dynamic props/grenades, and probe-lit volumetric smoke with soft ground shadows.

### P8 · Local Post-Processing Volumes, Full `.vpost` & Volumetric Fog *(Planned)*
- **Scope:**
  - Blend active `post_processing_volume` parameters smoothly based on camera position (e.g., walking between Nuke outside and indoor A/B, or Inferno mid and apartments).
  - Upgrade `post.wgsl` with center-weighted luminance histogram exposure, `CLocalContrastLayer`, and `CVignetteLayer`.
  - Add a froxel-grid compute pass for `env_volumetric_fog_controller` / `env_volumetric_fog_volume` and optional water/floor SSR on `Ultra`.

### P9 · Structural Unlock: Direct Source 2 VPK/Mesh Packer in Rust *(Planned)*
- **Scope:** As outlined in [`SPEC.md §13`](../../SPEC.md), read `.vwrld_c`, `.vwnod_c`, `.vmdl_c`, and `.vmat_c` directly in `crates/source2` / `crates/packer`, eliminating the `Source2Viewer-CLI → glTF → Bun glTF-Transform` round-trip.
- **Target impact:** Unlocks `env_decal` projected decals, `SceneAggregate` instanced clutter/grass/debris, exact static shader combo flags (`F_*`), faster packing, and zero external Node/Bun tooling.

---

## 3. Deferred / Lower-Priority Track

### P10 · Probe-Lit PBR Viewmodels & Grenades *(Deferred)*
- **Scope:** Upgrade `viewmodel.pack` and `crates/render/src/throw.wgsl` from 512 px diffuse-only Blinn-Phong to tangent-space PBR (1024–2048 px BC7 albedo/normal/roughness/metalness/AO) sampling the map's `probe_irradiance`, `probe_shadows`, and `EnvMapArray` cubemaps at the player's eye position.
- **Why deferred:** Map surfaces, reflections, and indoor lighting affect every camera angle (free-cam, lineup aim, grenade follow, orbit, and POV), whereas viewmodels appear only in player-POV frames. Once P5 (`EnvMapArray` + PBR) lands, P10 can reuse the exact same BRDF and probe/cubemap bindings with minimal extra shader code.

# Realism Projects, Pack v5 Plan & Quality Presets

This roadmap turns the findings in [gap-analysis.md](gap-analysis.md) into concrete, independently shippable projects prioritized around **map surface and indoor fidelity**, backed by **configurable quality presets (`Low`, `Medium`, `High`, `Ultra`)** so we can benchmark the exact GPU frame-time and memory cost of every realism upgrade.

---

## 1. Quality Presets & Cost-Benchmarking Framework

`nades-sandbox` currently runs a full 2880×1800 frame in **2.8–4.0 ms** and keeps all 7 pool maps resident in **~6.2 GB VRAM** ([SPEC.md §9](../../SPEC.md)). Because we are willing to spend more GPU time and memory for higher visual quality—while still wanting fast interactive browsing and transparent cost data—realism features should be gated behind four named presets (`--quality low|medium|high|ultra`, `[render] quality` in `config.toml`, and an optional `quality` field on MCP render/video tools):

| Feature / Knob | `Low` *(Fastest / Budget)* | `Medium` *(Balanced Interactive)* | `High` *(Default Target)* | `Ultra` *(1:1 CS2 Parity / Offline Video)* |
|---|---|---|---|---|
| **Anti-Aliasing** | Off (1×) | Off (1×) | **4× MSAA + A2C** *(compute depth/normal resolve)* | **4× MSAA + A2C** *(compute depth/normal resolve)* |
| **Ambient Occlusion (XeGTAO)** | Off | **Half-res GTAO** *(indirect only)* | **Full-res GTAO** *(medium slices, indirect only)* | **Full-res GTAO** *(high slices + multi-bounce)* |
| **Texture Cap (`DETAIL` / `DATA`)** | 512 / 256 px | 1024 / 512 px *(today)* | **1024 / 512 px** + detail maps | **2048 / 1024 px** + detail maps *(resident budget opt-in)* |
| **Anisotropic Filtering** | 4× | 8× *(today)* | **16×** | **16×** |
| **CS2 Material Shaders** | Basic (`env` + `complex` metal/emissive) | `complex` + `vertexlit` + basic water/glass | **Full set** (water refraction, 3-layer parallax, glass, foliage, puddles, real effect masks) | **Full set** + high-precision parallax & detail normals |
| **Reflections (`EnvMapArray`)** | Sky cube only *(today)* | Local cubemaps (1 nearest volume) | **Parallax-corrected cubemap blending** + specular occlusion | **Parallax cubemaps + SSR** (water & glossy floors) |
| **Indoor Direct Lights & CSM** | Sun only *(today)* | Sun + top indoor lights (unshadowed) | **Indoor lights (`omni2`/`barn`/`rect`) + shadow atlas** | **Indoor lights + shadow atlas + 3-cascade Sun CSM** |
| **Volumetric Smoke & Fog** | 1 sample, uniform light | 4 samples, probe-lit smoke | **8 samples, probe-lit + ground shadow** | **16 samples, probe-lit + ground shadow + froxel volumetric fog** |
| **Post-Processing** | Master `.vpost` | Master `.vpost` | **Blended local `post_processing_volume`s** + local contrast/vignette | **Blended local volumes** + histogram exposure + full `.vpost` |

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

### P1 · Quality Preset Scaffolding & Expanded Realism Benchmark
- **Scope:** Add `Quality` enum (`Low`, `Medium`, `High`, `Ultra`) to `crates/config`, CLI (`--quality`), `crates/render`, and MCP render/video tools. Extend `bench/realism.py` (or add `bench/quality.py`) with the 5-map indoor/surface stress cameras, full-res SSIM/edge metrics, and a preset timing/VRAM comparison table.
- **Pack bump:** None.
- **Why first:** Every subsequent project can immediately slot into the presets and report exact ms/frame, VRAM, and visual-diff deltas across tiers.

### P2 · Hardware MSAA (2×/4×) + Alpha-to-Coverage + Compute Resolve
- **Scope:** Update `crates/render/src/map.rs` and `throw.rs` to support multisampled HDR color + `Depth32Float` targets (`sample_count: 1 | 2 | 4`), enable `alpha_to_coverage_enabled: true` on `Stage::Mask` pipelines, and add a compute resolve pass (producing resolved HDR color and resolved depth for effects feathering, XeGTAO, water refraction, and smoke compositing—mirroring Source 2 Viewer's compute resolve).
- **Pack bump:** None (renderer-only, ships independently before Pack v5).
- **Target impact:** Eliminates stair-stepping and pixel-shimmering on fences, railings, wires, Nuke corrugated walls, and Ancient/Inferno foliage canopies.

### P3 · XeGTAO Screen-Space Ambient Occlusion
- **Scope:** Port Intel/Source 2 Viewer's **XeGTAO** compute pipeline to WGSL (`crates/render/src/ao.wgsl` + `ao.rs`): depth prefilter pyramid → GTAO horizon-integration pass (reconstructing view normals from depth, or reading a compact normal attachment from the opaque pass) → edge-aware spatial denoise. Modulate **indirect diffuse/specular occlusion only** (never direct sun light) to match CS2.
- **Pack bump:** None (renderer-only, ships independently before Pack v5).
- **Target impact:** Grounds containers, crates, pillars, beams, and foliage; directly targets the +3 to +7 dark-tercile gap recorded in `S42`.

### P4 · Pack Format v5 Milestone (Unified Realism Data Schema)
- **Scope:** Bundle all new pack data into a single clean `nades_pack::VERSION = 5` schema bump so all 7 pool maps only need to be repacked once:
  1. **Expanded material parameters** (`crates/pack/src/scene.rs`, `crates/packer/src/materials.rs`):
     - `Shading::Complex` (covering `csgo_complex.vfx`, `csgo_vertexlitgeneric.vfx`, `csgo_simple.vfx`): `g_tMetalness` / `g_flMetalness`, `g_flRoughnessScaleFactor`, `g_tSelfIllumMask` + `g_vSelfIllumTint` + `g_flSelfIllumScale`, `g_vColorTint` + `g_tTintMask`, `g_tDetail` + `g_tDetailNormal` + detail scale/blend, cloth/transmission flags.
     - `Shading::Water` (`csgo_water_fancy.vfx`): normal maps, flow/scroll speeds, absorption/fog color & depth, refraction scale, foam parameters.
     - `Shading::Parallax` (`csgo_simple_3layer_parallax.vfx`): layers 1–3 textures, depth offsets, interior tint/emissive scale, glass roughness.
     - `Shading::Glass` (`csgo_glass.vfx`): tint, opacity, Fresnel/roughness, dirt mask.
     - `Shading::Foliage` (`csgo_foliage.vfx`): subsurface/translucency tint & factor.
     - `Shading::Overlay` (`csgo_static_overlay.vfx`): decal blend mode and depth bias flag.
     - Real `g_tMask1..3` texture slots on `Shading::Effects` (replacing the 64×64 synthetic noise).
     - Full layer-2 normal/roughness/AO on `Shading::Layered` (`csgo_lightmappedgeneric.vfx`).
  2. **Local cubemap volumes (`EnvMapArray`):** Parse `env_combined_light_probe_volume` and `env_cubemap_box` `cubemaptexture` entries from each map VPK into a BC6H cube-array texture with OBB transforms, edge fades, and priorities.
  3. **Indoor direct lights & multi-channel shadows:** Extract `light_omni2`, `light_barn`, `light_rect`, `light_spot` entities (position, orientation, color, intensity, range, cone/barn shape, baked shadow channel index) and expose all 4 channels of `direct_light_shadows`.
  4. **Local `post_processing_volume` boxes & `env_volumetric_fog_controller`:** Store all enabled post-processing volumes (bounds + fade distance + full `.vpost` layers including local contrast and vignette) and volumetric fog parameters.
  5. **Configurable texture ceiling:** Allow packing full 2048 px hero textures (`--max-tex 2048` or storing mip 0 in the pack and skipping mip 0 on GPU upload for `Low`/`Medium`/`High` presets!). *Storing mip 0 once in the pack and selecting the starting upload mip per quality preset means a single pack serves every preset cleanly.*

### P5 · Core Map PBR (`csgo_complex`, `csgo_vertexlitgeneric`) & Local Parallax Cubemaps
- **Scope:** Implement `Shading::Complex` in `crates/render/src/map.wgsl` (metalness, emissive self-illum feeding HDR bloom, roughness scaling, tint masks, detail textures) and replace sky-only IBL with parallax-corrected `EnvMapArray` cubemap sampling + lightmap specular occlusion (matching `sample_probes`' per-draw volume list optimization).
- **Target impact:** Upgrades **1,881 materials (39.8% of all maps; 80.4% of Nuke, 75.8% of Dust2)** and fixes indoor reflections everywhere. Wall lamps, signs, and screens on Nuke/Inferno/Cache come alive with real HDR glow.

### P6 · Dedicated CS2 Surface Shaders (Water, Parallax Windows, Glass, Foliage, Wetness)
- **Scope:** Add a pre-transparent opaque scene-color copy (for refraction/SSR) and implement dedicated shader branches in `map.wgsl` (porting Source 2 Viewer's `.slang` shaders):
  1. **`csgo_water_fancy.vfx`:** Depth-based color absorption/turbidity, dual scrolling normal ripples, Fresnel local-cubemap reflection (+ optional SSR on `Ultra`), scene-color refraction, and shoreline depth-feathered foam. *(Fixes solid white water on Inferno, Anubis, Ancient, Nuke.)*
  2. **`csgo_simple_3layer_parallax.vfx`:** Ray-offset 3-layer parallax interior rooms behind reflective glass. *(Fixes 47 windows on Cache and 9 on Inferno.)*
  3. **`csgo_glass.vfx`:** Schlick Fresnel cubemap reflection, tinted translucent transmission, roughness/dirt mask.
  4. **`csgo_foliage.vfx`:** Warm backlit sun transmission + two-sided normal wrap lighting.
  5. **`csgo_environment_blend.vfx` wetness/puddles + `csgo_effects.vfx` real masks:** Wire up the already-packed `in.paint.z` wetness channel (darken albedo, flatten normals, drop roughness to ~0.05, boost local cubemap reflection) and bind real `g_tMask1..3` textures.
  6. **`csgo_static_overlay.vfx`:** Proper decal blend modes and depth bias.

### P7 · Indoor Direct Lights, Dynamic Shadows & Probe-Lit Smokes
- **Scope:**
  - Shade stationary/dynamic indoor lights (`light_omni2`, `light_barn`, `light_rect`) using a per-cluster/per-draw light list, multi-channel `direct_light_shadows`, and an on-demand shadow atlas for shadow-casting indoor lights (following S2V's shadow atlas design).
  - Add a 2–3 cascade **Sun Cascaded Shadow Map (CSM)** (`High`/`Ultra`) for dynamic props and grenades.
  - Upgrade `smoke.wgsl` to sample the map's 3D `probe_irradiance` atlas for local colored bounce lighting instead of hardcoded `sky_color`, and project a soft shadow attenuation term onto map surfaces underneath active smokes.

### P8 · Local Post-Processing Volumes, Full `.vpost` & Volumetric Fog
- **Scope:**
  - Blend active `post_processing_volume` parameters smoothly based on camera position (e.g., walking between Nuke outside and indoor A/B, or Inferno mid and apartments).
  - Upgrade `post.wgsl` with center-weighted luminance histogram exposure, `CLocalContrastLayer`, and `CVignetteLayer`.
  - Add a froxel-grid compute pass for `env_volumetric_fog_controller` / `env_volumetric_fog_volume` (`Ultra` preset).

### P9 · Structural Unlock: Direct Source 2 VPK/Mesh Packer in Rust
- **Scope:** As outlined in [`SPEC.md §13`](../../SPEC.md), read `.vwrld_c`, `.vwnod_c`, `.vmdl_c`, and `.vmat_c` directly in `crates/source2` / `crates/packer`, eliminating the `Source2Viewer-CLI → glTF → Bun glTF-Transform` round-trip.
- **Target impact:** Unlocks `env_decal` projected decals, `SceneAggregate` instanced clutter/grass/debris, exact static shader combo flags (`F_*`), faster packing, and zero external Node/Bun tooling.

---

## 3. Deferred / Lower-Priority Track

### P10 · Probe-Lit PBR Viewmodels & Grenades *(Optional / Later)*
- **Scope:** Upgrade `viewmodel.pack` and `crates/render/src/throw.wgsl` from 512 px diffuse-only Blinn-Phong to tangent-space PBR (1024–2048 px BC7 albedo/normal/roughness/metalness/AO) sampling the map's `probe_irradiance`, `probe_shadows`, and `EnvMapArray` cubemaps at the player's eye position.
- **Why deferred:** Map surfaces, reflections, and indoor lighting affect every camera angle (free-cam, lineup aim, grenade follow, orbit, and POV), whereas viewmodels appear only in player-POV frames. Once P5 (`EnvMapArray` + PBR) lands, P10 can reuse the exact same BRDF and probe/cubemap bindings with minimal extra shader code.

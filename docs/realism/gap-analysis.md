# Realism Gap Analysis & Ecosystem Survey

This document records the original **v1 (Pack v4)** code, shader, lighting, and asset-pipeline audit against Counter-Strike 2 (Source 2), along with how other open-source projects on GitHub solve these problems. Most map/indoor gaps identified here are now shipped in production `nades-sandbox` on Pack v5—see [architecture.md](architecture.md), [projects.md](projects.md), and [index.html](index.html).

---

## 1. Material Shader Audit Across All 7 Pool Maps

In [`crates/packer/src/materials.rs`](../../crates/packer/src/materials.rs), the v1 `describe()` explicitly handled only five shader families (`csgo_environment.vfx`, `csgo_environment_blend.vfx`, 2-layer `csgo_lightmappedgeneric.vfx`, `csgo_effects.vfx`, `csgo_unlitgeneric.vfx`, and `csgo_black_unlit.vfx`). Every other shader fell through to `Shading::Generic`, which in the retired v1 `map.wgsl` (now replaced by [`crates/render/src/shaders/map.wgsl`](../../crates/render/src/shaders/map.wgsl)) evaluated only base color, normal/roughness from `g_tNormal`, and `g_tAmbientOcclusion`, while **hardcoding `s.metalness = 0.0`**.

Scanning all 7 local map packs (`de_ancient`, `de_anubis`, `de_cache`, `de_dust2`, `de_inferno`, `de_mirage`, `de_nuke`) yields **4,727 materials**:

```mermaid
xychart-beta
    title "CS2 Shaders Across All 7 Pool Maps (4,727 materials)"
    x-axis ["env_blend", "vertexlit*", "complex*", "env", "lightmapped~", "foliage*", "overlay*", "effects~", "parallax*", "glass/water*"]
    y-axis "Material Count" 0 --> 1400
    bar [1300, 1152, 729, 576, 458, 166, 128, 76, 56, 26]
```

*\*Falls back to `Shading::Generic` today; `~` partially implemented.*

### Per-Map & Aggregate Breakdown

| CS2 Shader (`.vfx`) | Total | Share | Heaviest Maps | Current Implementation | Missing Features Visible vs. CS2 |
|---|---:|---:|---|---|---|
| `csgo_environment_blend` | 1,300 | 27.5% | Cache 710, Inferno 436, Ancient 152 | Partial (`environment`) | Packed wetness/puddles (`in.paint.z`) ignored; no detail normal/albedo; no local cubemaps or specular occlusion |
| `csgo_vertexlitgeneric` | 1,152 | 24.4% | **Dust2 588 (75.8%)**, **Anubis 246 (59.0%)**, **Mirage 209 (49.4%)** | **Generic fallback** | `metalness = 0.0` hardcoded; drops metalness, roughness scale, tint masks, emissive, detail maps |
| `csgo_complex` | 729 | 15.4% | **Nuke 468 (80.4%)**, Cache 120, Inferno 96 | **Generic fallback** | `metalness = 0.0` hardcoded; drops `g_tMetalness`, `F_SELF_ILLUM` (indoor lights/screens stay unlit), `g_tDetail`, `g_tTintMask`, roughness scale, cloth/transmission |
| `csgo_environment` | 576 | 12.2% | Inferno 355, Ancient 109, Cache 108 | Partial (`environment`) | No detail textures, no local cubemap reflection, no lightmap specular occlusion |
| `csgo_lightmappedgeneric` | 458 | 9.7% | Mirage 182, Dust2 112, Anubis 75 | Partial (`two_layer` / `Generic`) | 1-layer falls back to `Generic`; 2-layer drops layer 2 normal/roughness and hardcodes `metalness = 0.0`, `occlusion = 1.0` |
| `csgo_foliage` | 166 | 3.5% | Inferno 59, Dust2 33, Anubis 24, Ancient 17 | **Generic fallback** | No backlit sun translucency/subsurface wrap; opaque flat leaves; harsh alpha-cutout aliasing at 1× MSAA |
| `csgo_static_overlay` | 128 | 2.7% | Cache 68, Inferno 20, Nuke 19, Anubis 12 | **Generic fallback** | Missing decal blend/stain modes, roughness/normal-only decals, and depth-bias z-fighting control |
| `csgo_effects` | 76 | 1.6% | Dust2 29, Anubis 28, Nuke 8 | Partial (`effects`) | Substitutes a single 64×64 procedural value-noise texture (`noise_texture` in `map.rs`) for `g_tMask1..3` |
| `csgo_simple_3layer_parallax` | 56 | 1.2% | **Cache 47**, Inferno 9 | **Generic fallback** | Windows draw flat `g_tLayer1Color` as blurry grey pillows instead of 3-layer parallax-shifted lit interiors behind glass |
| `csgo_black_unlit` | 23 | 0.5% | Cache 13, Nuke 3 | Supported | — |
| `csgo_glass` | 20 | 0.4% | Nuke 8, Cache 7, Inferno 3, Mirage 1, Anubis 1 | **Generic fallback** | No Fresnel reflection from local cubemap, glass tint absorption, roughness blur, or background refraction |
| `csgo_simple` / `2way_blend` / `generic` | 27 | 0.6% | Inferno 18, Anubis 4 | **Generic fallback** | Missing PBR metalness/roughness/tint/blend params |
| `csgo_water_fancy` | 6 | 0.1% | Anubis 3, Ancient 1, Inferno 1, Nuke 1 | **Generic fallback** | **Renders solid blinding white** (no `g_tColor`, defaults to `vec4(1.0)`); no refraction, depth fog, scrolling normals, Fresnel reflections, or shoreline foam |
| `csgo_unlitgeneric` | 6 | 0.1% | Ancient 2, Mirage 2 | Supported | — |

**Summary:** 2,287 of 4,727 materials (**48.4%**) receive only the `Generic` fallback, and another ~1,950+ environment/lightmapped/effects materials omit wetness, detail maps, or real mask textures.

---

## 2. Lighting, Reflections, Clarity & Atmosphere Gaps

### 2.1 Sky-Only Specular Reflections (No Local Cubemaps)
In `crates/render/src/map.wgsl` (`fn light`), specular IBL samples only `sky_cube` (box-mipmapped rather than GGX-prefiltered), attenuated by `min(dot(indirect, LUMA) / sky_light, 1.0)`.
- **Why this hurts indoor fidelity:** Indoors on Nuke, Cache, Inferno, Dust2 tunnels, and Mirage apartments, floors, glass, and metal surfaces reflect an outdoor sky instead of the room's walls, ceiling lights, and architecture.
- **What CS2 does:** Each `env_combined_light_probe_volume` and `env_cubemap_box` entity bakes an HDR, pre-convolved cubemap into the map VPK. The shader projects the reflection ray against the volume's oriented bounding box (parallax correction) and blends overlapping volumes by priority and edge fade—using the exact same volume structure `nades-sandbox` already implements for diffuse `probe_volumes` in [`crates/packer/src/entities.rs`](../../crates/packer/src/entities.rs).

### 2.2 Missing Screen-Space Ambient Occlusion (SSAO / XeGTAO)
No screen-space AO pass runs in `crates/render`.
- **Measured evidence:** In [S42](../decisions.md), comparing renders against in-game captures by luminance tercile showed the darkest third reading **+3 levels bright on Dust2/Nuke and +6 to +7 levels bright on Cache/Inferno**.
- **Visual effect:** Containers, vending machines, wooden crates, pillars, doorways, and foliage roots lack contact shadows and appear slightly detached from the floor and walls.

### 2.3 Zero Anti-Aliasing (`sample_count: 1`) & No Alpha-to-Coverage
`crates/render/src/map.rs` creates both the HDR scene target and `Depth32Float` buffer with `sample_count: 1` and default `MultisampleState`.
- **Visual effect:** Chain-link fences (Mirage, Dust2), wrought-iron balconies, crane cables, corrugated walls (Nuke), roof railings (Cache), and alpha-tested foliage canopies (Ancient, Inferno) suffer from jagged stair-stepping and sub-pixel shimmering—especially noticeable in 1080p MP4 renders.
- **What CS2 does:** Hardware **4×/8× MSAA** paired with **Alpha-to-Coverage** on alpha-tested foliage/fences, preserving sharp silhouettes without temporal ghosting.

### 2.4 Single Direct Light (Sun Only) & Missing Dynamic Shadows
- **Indoor lights ignored:** `map.wgsl` only reads one shadow channel (`frame.shadow_mask`) for `light_environment` (the sun). Stationary and dynamic indoor lights (`light_omni2`, `light_barn`, `light_rect`, `light_spot`) are never extracted or evaluated. While indirect bounce lives in `irradiance.vtex_c`, crisp direct normal-mapped shading and specular pools on floors/props under indoor fixtures are completely absent.
- **No Cascaded Shadow Maps (CSM):** Dynamic props, flying grenades, and viewmodels neither cast nor receive crisp real-time sun shadows.
- **Volumetric smoke lighting & shadows:** [`crates/render/src/smoke.rs`](../../crates/render/src/smoke.rs) hardcodes `sky_color = (0.62, 0.68, 0.76) * 0.9` + `sun_color * 1.6` rather than sampling the map's 3D light probe atlas, and [`smoke.wgsl`](../../crates/render/src/smoke.wgsl) casts no shadow onto geometry beneath the smoke cloud.

### 2.5 Global-Only Post-Processing & Missing Volumetric Fog
- [`crates/packer/src/lump.rs`](../../crates/packer/src/lump.rs) selects only the single master `post_processing_volume` and reads three `.vpost` layers (`CToneMappingLayer`, `CBloomLayer`, `CColorLookupColorCorrectionLayer`). Local indoor/outdoor `post_processing_volume` blending, `CLocalContrastLayer`, `CVignetteLayer`, and center-weighted histogram auto-exposure are omitted.
- Only `env_gradient_fog` and `env_cubemap_fog` are rendered; `env_volumetric_fog_controller` / `env_volumetric_fog_volume` (froxel atmospheric light scattering) is not implemented.

### 2.6 Asset Pipeline Ceiling (glTF Round-Trip & Texture Caps)
[`crates/packer/src/export.rs`](../../crates/packer/src/export.rs) exports maps via `Source2Viewer-CLI → glTF → Bun glTF-Transform`, capping base/normal textures at **1024 px** (`DETAIL_SIZE`), data textures at **512 px** (`DATA_SIZE`), and excluding `shaders_vulkan_*`.
- **What gets lost:** `env_decal` projected decals, `SceneAggregate` clutter/debris/grass props, cubemap volume textures, non-sun light entities, and native 2048 px hero texture sharpness.
- **Anisotropy:** `material_sampler` uses `anisotropy_clamp: 8` rather than `16`, softening oblique floor/wall details.

### 2.7 Deferred Gap: First-Person Viewmodels & Grenades
*(Lower priority than map/indoor fidelity per project direction, documented for completeness.)*
- [`crates/render/src/throw.wgsl`](../../crates/render/src/throw.wgsl) shades viewmodels and grenades with a basic Blinn-Phong formula (`max(dot(n, sun), 0) * sun.w + 0.35` + `pow(R·V, 24) * 0.4`), completely ignoring `probe_irradiance`, `probe_shadows`, and cubemaps.
- [`crates/packer/src/viewmodel.rs`](../../crates/packer/src/viewmodel.rs) exports only 512×512 RGBA8 diffuse textures (no tangents, normal maps, roughness, metalness, or AO).

---

## 3. Pipeline Architecture: Current vs. CS2 Parity

```mermaid
flowchart LR
    subgraph Current["Current nades-sandbox Pipeline (Pack v4)"]
        direction TB
        C1["glTF Export + 1024px/512px Caps"] --> C2["Map Pass (1x MSAA, Sky-Only IBL, Sun Only, 48% Generic Fallback)"]
        C2 --> C3["Effects & Throw Pass (Synthetic Masks, Blinn-Phong Models)"]
        C3 --> C4["Smoke Composite (Constant Sky/Sun Light, No Ground Shadow)"]
        C4 --> C5["Post Pass (Master .vpost Only, Unweighted Exposure, Bloom, LUT)"]
    end

    subgraph Parity["Target CS2 Parity Pipeline (Pack v5+)"]
        direction TB
        P1["Pack v5 / Direct VPK Ingestion (Cubemaps, Indoor Lights, Full Shader Params, 2K Tier)"] --> P2["Opaque & Mask Pass (4x MSAA + Alpha-to-Coverage, Full CS2 Shaders, EnvMapArray, Indoor Lights + CSM)"]
        P2 --> P3["Compute MSAA Resolve + XeGTAO Pass (Contact/Crevice AO on Indirect Light)"]
        P3 --> P4["Transparent & Water Pass (Scene-Copy Refraction, Water Depth Fog/SSR, Glass Fresnel, Real Effect Masks)"]
        P4 --> P5["Smoke & Volumetric Fog Pass (Probe-Lit Smoke + Ground Shadow, Froxel Fog)"]
        P5 --> P6["Post Pass (Blended Post Volumes, Histogram Exposure, Local Contrast, Vignette, Bloom, LUT)"]
    end
```

---

## 4. What Other GitHub Projects Do

| Project / Ecosystem | Approach & Stack | Techniques Used for Visual Fidelity | Lessons for `nades-sandbox` |
|---|---|---|---|
| **[ValveResourceFormat / Source 2 Viewer](https://github.com/ValveResourceFormat/ValveResourceFormat)** *(Primary reference)* | C# + OpenGL 4.6 (`Renderer/Shaders/*.slang`); parses `.vwrld_c`/`.vwnod_c`/`.vmdl_c`/`.vmat_c`/`.vtex_c` directly | Per-shader CS2 `.slang` ports (`csgo_environment` with puddles/wetness/snow, `csgo_complex`, `csgo_glass`, `csgo_water_fancy`, `csgo_foliage`, `csgo_static_overlay`, `csgo_weapon`, `csgo_character`); **`SceneEnvMap` / `EnvMapArray`** parallax cubemaps + lightmap specular occlusion; **`light_omni2` / `light_barn` / `light_rect`** with shadow atlases; **compute MSAA & depth resolve**; **XeGTAO**; **`ProjectedDecal`**; **`VolumetricFog`**; GPU-culled clutter (`SceneAggregate`) | **Direct technical blueprint.** Nearly every missing visual cue in `nades-sandbox` corresponds to an MIT-licensed shader or pass already reverse-engineered in S2V. Porting S2V's `.slang` math to WGSL is the fastest path to 1:1 CS2 parity. |
| **[GameTechDev/XeGTAO](https://github.com/GameTechDev/XeGTAO)** *(Intel)* | HLSL compute shader (adopted by Valve in Source 2 & ported by S2V) | Horizon-based ground-truth ambient occlusion + edge-aware spatial denoiser from `Depth32Float` (+ reconstructed or G-buffer normals) | Clean WGSL compute port (~0.3–0.6 ms); immediately closes `S42`'s dark-tercile gap with zero pack changes. |
| **Browser CS2 3D Viewers** ([`dannycake/cs2-demoviewer`](https://github.com/dannycake/cs2-demoviewer), [`Buco7854/cswatch`](https://github.com/Buco7854/cswatch), [`3kh0/cs2go`](https://github.com/3kh0/cs2go)) | Three.js / WebGL / early WebGPU + glTF exports + Rust/WASM demo parsers | Optimize for zero-install browser playback using simplified glTF PBR and custom WebGL utility shaders | `nades-sandbox` is already ahead of browser viewers on lighting accuracy. Their visual ceiling demonstrates why relying on standard glTF materials stalls short of CS2 parity. |
| **Engine Bridges** (`S2MapsTool` for UE5 & Unity URP; [`REDxEYE/SourceIO`](https://github.com/REDxEYE/SourceIO) for Blender) | Extract VPKs and rebuild maps in UE5 (Lumen + Nanite), Unity URP, or Blender Cycles | Leverage off-the-shelf GI, reflections, and post-FX; similar to broadcast pipelines like Skybox Broadcast | Looks cinematic, but **diverges from CS2's exact look** unless Source 2's VRAD3 lightmaps, `MatrixColorCorrect2`, cubemaps, and `.vpost` curves are preserved verbatim. |
| **Native Source / Asset Viewers** ([`magcius/noclip.website`](https://github.com/magcius/noclip.website), [`SamJUK/CS3D`](https://github.com/SamJUK/CS3D)) | Direct BSP/VMT/VTF readers (WebGL) or PBR weapon viewers with HDR IBL | `noclip.website` achieves strong Source 1 parity by reading native lightmaps, cubemaps, water, and overlays directly instead of flattening to glTF | Reinforces moving off the glTF export bottleneck long-term (already noted in [`SPEC.md §13`](../../SPEC.md)) and pairing full PBR textures with HDR IBL. |

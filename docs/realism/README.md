# Visual Realism & CS2 Parity

**Goal:** Bridge the visual gap between `nades-sandbox` and Counter-Strike 2 (Source 2) toward 1:1 visual parity, with **map surface and indoor fidelity** as the primary priority and **configurable quality presets (`Low`, `Medium`, `High`, `Ultra`)** so every fidelity upgrade has a measured GPU and memory price tag.

> Player first-person viewmodels (hands, gloves, weapons) are intentionally lower priority than map geometry, materials, reflections, and indoor lighting; viewmodel PBR upgrades are tracked separately as a deferred project.

---

## Status: Phases 1, 2 (Pack v5), and 3 (Production Cutover) Shipped & Verified

All three phases of the realism roadmap are now **shipped in production `nades-sandbox` and `nades-mcp`** (see [S74–S75](../decisions.md) and [architecture.md](architecture.md)):

- **Phase 1 — Clean-Room Forward+ Frame Graph (`S74`):** 6-pass Forward+ pipeline (Sky + 3D Skybox → Depth + Octahedral View-Normal Prepass with sharpened 4× MSAA Alpha-to-Coverage → Compute MSAA/1× Resolve + Intel **XeGTAO** + 5×5 cross-bilateral denoiser → Equal-Z Forward PBR → Opaque-copy Refractive Water / Fresnel Glass / Effects → CS2 Exposure + Bloom + LUT Post) and 4-tier quality presets (`Low`, `Medium`, `High`, `Ultra`).
- **Phase 2 — Pack Format v5 across all 7 Pool Maps (`S75`):** `csgo_complex.vfx` & `csgo_vertexlitgeneric.vfx` PBR metalness, `F_SELF_ILLUM` HDR emissive lamps, `F_TINT_MASK`, detail textures, 3-layer tangent-space `csgo_simple_3layer_parallax.vfx` windows, explicit `F_WETNESS` puddles, real `csgo_effects.vfx` `g_tMask1..3` masks, per-map `EnvMapArray` parallax-corrected indoor cubemaps with SH normalization, indoor direct lights (`light_omni2`/`light_barn`/`light_rect`) with 4-channel baked shadows, and 2048 px material mip-0 textures (sliced on upload so `Low` caps at 512 px, `Medium`/`High` at 1024 px, and `Ultra` at 2048 px).
- **Phase 3 — Production Cutover (`S75`, −1,485 net LOC):** Modular WGSL shaders (`crates/render/src/shaders/`), `Quality`/`QualityConfig` (`crates/render/src/quality.rs`), and mip-offset texture upload (`crates/render/src/upload.rs`) are now the single source of truth in `crates/render/`. Legacy `crates/render/src/map.wgsl` and the temporary `crates/twin/` wrapper are retired, `--debug shaded|ao|normals|depth|albedo|ibl|lights` lives directly on `nades-sandbox`, and `nades-sandbox` / `nades-mcp` default to **`--quality ultra`** (configurable via `--quality low|medium|high|ultra`, `NADES_SANDBOX_QUALITY`, the `--ui` selector, and the optional MCP `quality` parameter) with full simulator parity across dynamic throw `PointLight`s, arcs, flying grenades, fire flipbooks, volumetric smoke, player POV viewmodels, HUD/crosshair, NV12 GPU video encoding, and 7-map GPU residency within the 8 GiB budget.

Open **[index.html](index.html)** in any browser for the interactive Phase 2 Pack v5 comparison sheet across all 8 benchmark cameras (4-up sheet, all 6 tiers `v1`/`Low`/`Medium`/`High`/`Ultra`/`XeGTAO`, draggable A/B wipe slider, 2× detail crops, Spacebar blink lightbox, and inline SVG frame-time/VRAM charts).

---

## Original Baseline Audit (Historical v1 Findings — Resolved by Pack v5 + Forward+)

Before the Pack v5 & Forward+ cutover, `nades-sandbox` (v1) reproduced Source 2's static lighting foundation—BC6H irradiance and directional lightmaps, baked sun shadows, 3D light probe atlases, 3-layer `csgo_environment_blend`, CS2's tone curve, 3D LUT, bloom, gradient/cubemap fog, and volumetric smoke raymarching.

An empirical audit of the v1 renderer, all **7 packed pool maps (4,727 materials)**, live diagnostic renders, and open-source Source 2 renderers on GitHub traced the look-and-feel gap to **five primary map/indoor causes** (items 1–3 and the core of 4–5 are now shipped in `nades-sandbox` on Pack v5):

1. **48.4% of map materials (2,287 / 4,727) fall back to `Shading::Generic` with `metalness = 0.0` hardcoded.**
   - `csgo_complex.vfx` (**80.4% of Nuke**, 15.4% overall) and `csgo_vertexlitgeneric.vfx` (**75.8% of Dust2**, **59.0% of Anubis**, **49.4% of Mirage**, 24.4% overall) lose metalness, emissive/self-illumination (leaving indoor lamps dead), roughness scaling, tint masks, and detail maps.
   - Specialized shaders—`csgo_water_fancy.vfx`, `csgo_simple_3layer_parallax.vfx` (**47 windows on Cache**), `csgo_glass.vfx`, `csgo_foliage.vfx` (**166 materials**), and `csgo_static_overlay.vfx` (**128 materials**)—also fall through to `Generic`.
   - Even in `csgo_environment_blend.vfx`, vertex-painted **wetness/puddles (`in.paint.z`)** is already packed into every vertex and never read by the shader, and `csgo_effects.vfx` uses a 64×64 synthetic noise texture instead of the game's mask textures.

2. **All reflections sample only the outdoor skybox—zero local parallax-corrected cubemaps.**
   - Every reflective pixel on the map (even underground in Nuke or inside Cache's warehouse) reflects the outdoor sky cube scaled by indirect luminance, rather than CS2's per-room `env_cubemap_box` / `env_combined_light_probe_volume` HDR cubemap arrays.

3. **Zero anti-aliasing (`sample_count: 1`) and zero Screen-Space Ambient Occlusion (SSAO / XeGTAO).**
   - Thin edges, fences, railings, wires, corrugated ribs, and foliage canopies stair-step and shimmer without MSAA + Alpha-to-Coverage.
   - Props, crates, pillars, and wall-floor joints lack contact shadows and crevice darkening, matching the **+3 to +7 luma-level brightness excess in darks** already measured in [S42](../decisions.md).

4. **Single direct light (sun only), no dynamic shadows, and global-only post-processing.**
   - Only 1 of 4 baked shadow channels is used (the sun). Indoor lights (`light_omni2`, `light_barn`, `light_rect`), Cascaded Shadow Maps (CSM), volumetric smoke ground shadows, `env_volumetric_fog_controller`, and local indoor/outdoor `post_processing_volume` blending are not implemented.

5. **Lossy glTF export round-trip and texture resolution caps.**
   - Packing via `Source2Viewer-CLI → glTF → glTF-Transform` caps textures at 1024 px (data at 512 px), uses 8× anisotropy instead of 16×, and strips `env_decal` projected decals, `SceneAggregate` clutter props, cubemap volumes, and non-sun light entities.

---

## Diagnostic Renders (Historical v1 Baseline vs. Shipped Pack v5)

The renders below captured the original **v1 baseline** defects prior to Pack v5 & Forward+; open **[index.html](index.html)** to compare every camera side-by-side against the shipped `Low` / `Medium` / `High` / `Ultra` renders:

| Map & Area | What the Render Shows | Root Cause |
|---|---|---|
| **Inferno B Fountain**<br>![Inferno water](images/inferno-water.jpg) | Fountain water renders as **solid blinding white milk**; pillars and B-board lack ground contact darkening. | `csgo_water_fancy.vfx` falls back to `Generic` with no `g_tColor` (defaults to white); no XeGTAO. |
| **Nuke A Site (Indoor)**<br>![Nuke indoor](images/nuke-indoor.jpg) | Steel containers and ramp look chalky matte; wall light fixtures are dead grey; blue epoxy floor has no indoor reflections; corrugated ribs alias. | 80.4% of Nuke is `csgo_complex.vfx` (`metalness = 0`, no `F_SELF_ILLUM`); no local cubemaps; 1× MSAA. |
| **Cache Outdoor A**<br>![Cache parallax windows](images/cache-parallax-windows.jpg) | Industrial windows look like **flat blurry grey pillows**; roof stairs, crane wires, and brick lines show jagged aliasing. | 47 `csgo_simple_3layer_parallax.vfx` materials rendered flat; `csgo_glass` unsupported; 1× MSAA. |
| **Cache Indoor**<br>![Cache indoor](images/cache-indoor.jpg) | Warehouse floor and metal containers look dry and lifted; indoor surfaces reflect the outdoor skybox. | `in.paint.z` wetness ignored; sky-only IBL (`sky_cube`); no XeGTAO; no indoor direct lights. |
| **Ancient Temple**<br>![Ancient foliage](images/ancient-foliage.jpg) | Tree canopies shatter into 1-pixel alpha-cutout speckles; leaves look flat/opaque; iron door hardware has no metallic sheen. | 1× MSAA (no Alpha-to-Coverage); `csgo_foliage.vfx` has no backlit translucency; `csgo_complex` zero metalness. |

---

## Lessons from Other Open-Source Projects

- **[ValveResourceFormat / Source 2 Viewer](https://github.com/ValveResourceFormat/ValveResourceFormat)** is the gold-standard blueprint for 1:1 CS2 parity outside Source 2. Its OpenGL renderer reads `.vwrld_c`/`.vwnod_c`/`.vmdl_c`/`.vmat_c`/`.vtex_c` directly (no glTF loss) and implements dedicated `.slang` ports of CS2's `.vfx` shaders, `SceneEnvMap`/`EnvMapArray` parallax cubemaps, `light_omni2`/`light_barn`/`light_rect` with shadow atlases, compute-resolved MSAA, **XeGTAO**, `ProjectedDecal`, `VolumetricFog`, and GPU-culled clutter.
- **[GameTechDev/XeGTAO](https://github.com/GameTechDev/XeGTAO)** (Intel's open-source GTAO, adopted by Valve for modern Source 2 and ported by S2V) provides a clean reference for a WGSL compute AO pass.
- **Browser CS2 3D viewers** (`dannycake/cs2-demoviewer`, `Buco7854/cswatch`, `3kh0/cs2go`) already trail `nades-sandbox` in lighting accuracy; their ceiling confirms that standard glTF pipelines cap fidelity well below CS2.
- **Engine bridges** (`S2MapsTool` for UE5/Unity URP, `REDxEYE/SourceIO` for Blender) achieve cinematic visuals via Lumen/Cycles, but diverge from CS2's exact colors and exposure unless CS2's shader math, baked lighting, and `.vpost` stack are preserved.

---

## Interactive Comparison & Verified Results

Open **[index.html](index.html)** for the full interactive contact-sheet comparison across Inferno, Nuke (A & B sites), Cache (parallax windows & rainy courtyard), Ancient, Mirage, and Anubis. Key verified Phase 2 & Phase 3 highlights (full tables in [architecture.md](architecture.md#phase-2-measured-results-pack-v5-across-all-7-maps) and [S75](../decisions.md)):

- **Frame time ([`bench/quality.py`](../../bench/quality.py), alternated `n = 5`):** **1.93–3.21 ms** at `1280×720` across all presets (`Low` through `Ultra`), and **3.80–12.22 ms** at full `2880×1800` Retina (all presets < 16.7 ms 60 fps).
- **Single-pack 3-tier VRAM:** `Ultra` (default, 2048 px) unlocks full texture sharpness; `High` (1024 px) keeps all **7 Pack v5 maps resident simultaneously** in **6,985 MB** GPU ledger / **7,619 MB** physical footprint (within the 8 GiB SPEC §9 budget); `Low` (512 px) cuts VRAM **23–59%** below `Ultra`.
- **Production simulator & MCP:** Full parity verified on smoke depth clipping (`High` 4× & `Low` 1×), molotov/incendiary flames + dynamic point lights, flash/HE bursts + arcs, v2 player POV viewmodels inside smoke, byte-exact `nv12_vs_ffmpeg`, and MCP `view_render` / `lineup_render` quality presets.

![Phase 1 side-by-side contact sheet](images/twin-phase1-sheet.jpg)

---

## Documents in This Folder

| Document | Contents |
|---|---|
| **[index.html](index.html)** | Interactive Pack v5 visual & performance contact sheet (8 scenes × 6 views, draggable A/B wipe slider, 2× crops, inline SVG charts). |
| **[architecture.md](architecture.md)** | Forward+ frame graph, modular WGSL shaders, 4-tier quality presets, Pack v5 schema, cutover gate verification, and Phase 1 / Phase 2 / Phase 3 measured benchmark tables. |
| **[gap-analysis.md](gap-analysis.md)** | Original 7-map v1 shader distribution audit (4,727 materials), pipeline architecture comparison, and GitHub ecosystem survey. |
| **[projects.md](projects.md)** | Project tracker (**P1–P7** core parity shipped, remaining follow-ups **P7b–P9**, deferred **P10** viewmodels) and the shipped **`Low` / `Medium` / `High` / `Ultra`** quality preset matrix. |

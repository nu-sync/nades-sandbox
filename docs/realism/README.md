# Visual Realism & CS2 Parity

**Goal:** Bridge the visual gap between `nades-sandbox` and Counter-Strike 2 (Source 2) toward 1:1 visual parity, with **map surface and indoor fidelity** as the primary priority and **configurable quality presets (`Low`, `Medium`, `High`, `Ultra`)** so every fidelity upgrade has a measured GPU and memory price tag.

> Player first-person viewmodels (hands, gloves, weapons) are intentionally lower priority than map geometry, materials, reflections, and indoor lighting; viewmodel PBR upgrades are tracked separately as a deferred project.

---

## High-Level Findings

`nades-sandbox` already reproduces much of Source 2's static lighting foundation—BC6H irradiance and directional lightmaps, baked sun shadows, 3D light probe atlases, 3-layer `csgo_environment_blend`, CS2's tone curve, 3D LUT, bloom, gradient/cubemap fog, and volumetric smoke raymarching.

An empirical audit of the renderer, all **7 packed pool maps (4,727 materials)**, live diagnostic renders, and open-source Source 2 renderers on GitHub traced the remaining look-and-feel gap to **five primary map/indoor causes**:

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

## Diagnostic Renders (Current Baseline)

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

## Phase 1 Digital Twin (`crates/twin`) — Live & Measured

Phase 1 of the side-by-side clean-room renderer (**[`crates/twin`](../../crates/twin)**, CLI binary `nades-twin`, benchmarked by [`bench/twin.py`](../../bench/twin.py)) is implemented on top of existing Pack v4 files without touching `nades-sandbox` (v1). Open **[index.html](index.html)** in any browser for the interactive contact-sheet comparison (4-up sheet, all 6 tiers, draggable A/B wipe slider, 2× detail crops, full-res Spacebar blink lightbox, and inline SVG frame-time/VRAM charts):

- **6-pass frame graph:** Sky + 3D Skybox → Depth + Octahedral View-Normal Prepass (with sharpened Alpha-to-Coverage on `Stage::Mask`) → Compute MSAA Resolve + **XeGTAO** + 5×5 cross-bilateral edge-aware denoiser → Equal-Z Forward PBR with 4× MSAA hardware resolve → Opaque-copy Refractive Water / Fresnel Glass / Depth-feathered Effects → CS2 Exposure + Bloom + LUT Post.
- **Zero-asset-rebuild quality tiers (`--quality low|medium|high|ultra`):** `Low` saves **13–29% VRAM** via mip-offset texture slicing and eliminates the white-milk water bug; `High` and `Ultra` deliver razor-sharp 4× MSAA wire/foliage antialiasing, full-res XeGTAO contact shadows, Beer-Lambert refractive water, vertex-painted wetness/puddles, and backlit foliage translucency while staying at **2.97–4.37 ms @ 1280×720** and **10.58–12.69 ms @ 2880×1800** (`Ultra`, alternated `n = 5`). See [architecture.md](architecture.md#phase-1-measured-results-cratestwin-on-pack-v4) for full tables and 2× detail crops.

![Phase 1 side-by-side contact sheet](images/twin-phase1-sheet.jpg)

---

## Documents in This Folder

| Document | Contents |
|---|---|
| **[architecture.md](architecture.md)** | Locked-in architectural decisions for the **Scoped Clean-Room Digital Twin (`crates/twin`)**, Depth-Normal Prepass → XeGTAO → Forward MSAA+A2C frame graph, two-stage Pack v5 / direct VPK plan, and cutover criteria. |
| **[gap-analysis.md](gap-analysis.md)** | Full 7-map shader distribution audit (4,727 materials), exact file/line references in `crates/packer` and `crates/render`, current-vs-target pipeline architecture diagram, and GitHub ecosystem survey. |
| **[projects.md](projects.md)** | Prioritized project backlog (**P1–P9** for map/indoor parity, **Pack v5** milestone plan, **deferred P10** for viewmodels) and the **`Low` / `Medium` / `High` / `Ultra` quality preset & benchmarking matrix**. |

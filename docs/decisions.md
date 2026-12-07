# Decision log

Why the sandbox is built the way it is. Each entry has the evidence it rests on. Measurements come from show-me-the-nades'
swarm runs on 2026-10-25: an Apple M5 Max (18 cores, 128 GB), macOS 26.5, Chrome 155. The evidence folders
(`.verify-runs/…`) are in show-me-the-nades and stay on that machine.

## S1 · Native, beside the web app, not instead of it

- **Decision:** a native app for the 3D view and, later, demo replay. The analytics, map guides and 2D replay stay in
  the web app, and the database stays the one `nades` writes.
- **Evidence:** after three swarms the web view's cold open still costs ≈1.5 s to the map's first frame on Cache
  (bare three.js: 1.0–1.1 s; no web framework did better: three.js WebGL and WebGPU, Babylon.js WebGL2 and WebGPU;
  PlayCanvas cannot load the exports). The causes are the browser's own:
  - WebP decoded on the CPU (3.2 CPU-seconds for Inferno);
  - every byte through the GPU process's command buffer;
  - ANGLE translating shaders at first use;
  - nothing kept between page loads;
  - a renderer that dies at ≈16 GiB.
  Swarm 3's native spike drew the same map in 99 ms (S2).
- **Rejected:** moving everything native (two front-ends' worth of analytics UI for no gain); WebGPU in the browser
  (three.js WebGPU: 1.34 s first frame on the same load).

## S2 · wgpu, our own renderer, no engine

- **Decision:** wgpu 30.0.1 over Metal (macOS) and DX12 or Vulkan (Windows), with our own passes. No game engine.
- **Evidence** (swarm 3 lane 06, `prototypes/wgpu-spike`): the textured de_cache rendered offscreen at 1440×900 (1,276
  draws, 2.81 M triangles, 518 textures). GPU-complete first frame from `main`, n=10 alternated at load 23–29:

  | Loader | Median |
  |---|---:|
  | pack with the game's BC textures | 99 ms (84 best) |
  | glb with the game's BC | 131 ms |
  | RGBA pack | 173 ms |
  | glb with WebP decoded at start | 344 ms |

  Re-measured by the coordinator at load ≈47: the BC pack took 91–111 ms. The steady frame takes 3.5–4.8 ms.
- **Why no engine, measured** (`prototypes/engine-bakeoff`): Bevy 0.20 on Rust 1.99.1 runs on the same wgpu
  (30.0.1) and winit (0.30.13), so the engine is the only difference. It was configured at its leanest for this app:
  its 3D renderer, window and app, nothing else. The empty window with an egui panel, process start to the first frame
  presented, alternated, two sets of five:

  | | Ours | Bevy |
  |---|---:|---:|
  | first frame, set 1 (load 9 → 23) | median 195 ms | median 240 ms |
  | first frame, set 2 (load ≈12) | median 148 ms | median 201 ms |
  | Bevy minus ours, per pair | | median +58 ms in both sets |
  | peak memory | 100 MB | 205 MB |
  | release binary | 9.2 MB | 96 MB |
  | clean release build | 21 s | 88 s |

  - With content, Bevy's asset path (each texture written through its render world) cannot take the pack's
    pipelined, mapped-memory upload, which is where the spike's 99 ms comes from.
  - What Bevy would bring (an ECS, an inspector, PBR, glTF loading) is not what this app needs: CS2's materials,
    lightmaps and smoke are our own shaders, the packs are our own format, and a round's replay is ten players and a
    few dozen grenades.
  - Its API also changes every release.
- **Other engines:** Fyrox 1.0's only graphics server is OpenGL (`fyrox-graphics-gl`). macOS stops at OpenGL 4.1,
  with no compute shaders and no BC6H or BC7, the formats of the game's textures and lightmaps. three-d 0.19 is OpenGL
  too.
- **Raw Metal instead of wgpu:**
  - What Metal alone offers (loading straight from storage into GPU resources through `MTLIOCommandQueue`, pipeline
    binary archives, MetalFX upscaling) would mostly be hidden on the first frame. The pack loads on its own thread
    while AppKit spends ≈76 ms making the window (S3), so a faster load saves at most the part that outlasts it, an
    estimated 10–20 ms.
  - The cost would be a Mac-only renderer and Windows given up.
  - If a measurement ever shows a Metal-only win, wgpu's `as_hal` hands over the raw `MTLDevice` and textures for that
    one path, without leaving wgpu.
- **Known limit:** wgpu 30 has no pipeline cache on Metal, so macOS's own shader cache does the job. 10 pipelines took
  1 ms warm and 105–121 ms after a shader change (in parallel). Precompiled `.metallib` through wgpu's passthrough
  shaders is the fallback for a first launch.

## S3 · winit 0.30 and egui 0.37

- **Decision:** winit 0.30.13 (the stable line; 0.31 is in beta), egui 0.37 drawn by egui-wgpu in the frame's last
  pass, input through egui-winit.
- **Evidence:** the workspace resolves to one wgpu (30.0.1) and one winit (0.30.13) across egui-wgpu, egui-winit and
  our crates (`cargo tree -i wgpu`, `-i winit`). wgpu-profiler 0.28 and naga_oil 0.23 share the same wgpu and naga 30.
- **M0's window** (`--exit-after-first-frame`, warm, n=6, load 5–7): the empty shell's first frame was presented
  120–124 ms after the process started.

  | Stage | ms |
  |---|---:|
  | before `main` | 5 |
  | AppKit's event loop | 30 |
  | launch | 14 |
  | window and its layer | 32 |
  | surface and device | 3 |
  | egui | 1 |
  | first frame (CPU) | 28 |
  | first frame (GPU) | 8 |

  A newly built binary's first launch spends 0.3–14 s before `main`, once: macOS checking the new executable.
- **Consequence:** AppKit takes ≈76 ms before a window exists. The map loads on another thread from `main`, so the two
  overlap (SPEC.md, "Start-up").
- **Rejected:**
  - iced (retained mode with its own renderer: mixing in a custom 3D pass is harder);
  - Slint (declarative, a second language);
  - an HTML UI over a native view (the browser again).

## S4 · The game's own textures, in a memory-mapped pack

- **Decision:** one pack per map (`crates/pack`): a header, a postcard table, sections on 16 KiB boundaries. Textures are
  the game's BC blocks with their mip chains, read from `.vtex_c` (`crates/source2`).
- **Evidence:**
  - A census of the local CS2 cache (3,333 `.vtex_c`): BC7, DXT1 (BC1), ATI1N (BC4), one RGBA. A sample of 150 put BC7
    at 74% of the pixels.
  - BC is 4× fewer bytes to stage than RGBA8 with mips (Cache: 470 MB against 1.9 GB) and needs no decode.
  - The BC pack loads 74 ms faster than the RGBA pack (S2).
  - In the browser (swarm 3 lane 01), the same blocks cut CPU by 24–35% and memory by 28–37%, with no visible change.
  - The game's lightmaps are BC6H (irradiance), BC1 (direction) and BC4 (baked sun shadows).
- **Format notes:**
  - Mips are stored smallest first; each is LZ4 when that is smaller.
  - Normal maps are hemi-octahedral in the game's files, so they are decoded in the shader, not converted.

## S5 · The database, read-only and briefly

- **Decision:** DuckDB `~1.20000.0` (bundled), the build `nades` writes with. Every read opens the file read-only, runs
  its queries and closes it (`crates/data`). The queries use the macros `nades` keeps in the file.
- **Evidence:**
  - `nades` locks its database while it runs, and an open connection makes it fail (show-me-the-nades AGENTS.md).
  - Read-only opens coexist with the web app's API: the debug database opened while its API server held it.
  - `lineup_report` for a map: 32–51 ms from open to close.
- **Rejected:** a long-lived connection (it would block ingests); copying the data into the pack (it would go stale
  as the dataset grows).

## S6 · Line of sight against awpy's collision mesh

- **Decision:** the result camera and a smoke's light use awpy's collision mesh and a BVH over it, as the web view
  does since show-me-the-nades' D26.
- **Evidence:** in Rust, a ray against the mesh costs 0.2–0.8 µs, and its BVH builds in 23 ms (Cache) to 39 ms
  (Inferno) (swarm 3 lane 03). A smoke's ≈34,000 light rays then take milliseconds, not the browser's 200–270.
- **The cost, as in D26:** the mesh lacks some props and glass. On Cache, 4.8% of its result cameras see less than a
  quarter of the effect when judged against the drawn triangles.

## S7 · M1 built twice: our own app shell against Bevy as the shell

- **Run:** 2026-10-26, at the user's request to build both designs and compare them. The contract and the rule were
  fixed before either build started (`docs/m1-bakeoff.md`). The same pack, camera, shading and flags; two agents
  with the same brief.
- **Evidence** (`.runs/m1-compare-20261026-111011/`, the coordinator's alternated runs):
  - the map on screen: A 111.3 ms, B 123.0 ms (median of 7; A lower in 5 of 7 pairs);
  - steady frame: A 2.40 ms, B 2.51 ms;
  - identical pictures (mean difference 1.27/255);
  - design-specific code: A 1,249 lines, B 1,096.
- **By the declared rule, B wins.** The first frame missed the 10% / 6-of-7 bar by half a point, the steady frame tied,
  and B has 12% less code of our own.
- **Outside the rule, everything else favours A:**
  - A is at macOS's floor (its window's appearance), while Bevy's first update and extract add ≈12 ms after it;
  - clean builds 17.8 s against 51.7 s;
  - binaries 10.3 MB against 59.6 MB;
  - far fewer crates than Bevy's 301;
  - egui current rather than a version behind;
  - no engine API churn.
  B's renderer is our own wgpu code inside Bevy, so Bevy contributes the window, input, egui wiring and frame loop:
  the ≈150 lines A writes itself.
- **Decision: A, our own renderer,** chosen by the user on 2026-10-26 over the rule's pick.
  - The rule's tie-break weighed code size alone, and B's smaller code comes with a 300-crate engine used only as
    an app shell.
  - A is at the platform's floor on the first frame, builds three times faster and ships a sixth of the binary.
  - B's build stays in `prototypes/m1-bevy` as the reference.

## S8 · CS2's materials in one shader over bindless textures

- **Decision:** one WGSL shader (`crates/render/src/map.wgsl`) draws every material family the pool maps use:
  - csgo_environment and csgo_environment_blend, with up to three layers;
  - csgo_lightmappedgeneric's two layers;
  - csgo_effects;
  - unlit and black surfaces;
  - a generic fallback.
  Pipelines differ only by stage (opaque, alpha-tested, blended, additive, effects, additive effects) and culling.
  Every texture of a map sits in one `binding_array<texture_2d<f32>>`, which each draw's material (784 bytes, in a
  storage buffer) indexes. The map is one bind group, and its draws are recorded once into render bundles.
- **Evidence:**
  - de_cache has 1,208 materials, 687 textures and 1,276 draws.
  - The texture array needs wgpu's `TEXTURE_BINDING_ARRAY` and
    `SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING` (argument buffers on Metal).
  - Reads inside a layer's branch are non-uniform, so every texture is sampled with `textureSampleGrad`, from
    derivatives taken once at the top of the shader.
  - The whole map in CS2's look takes 4.1 ms a frame offscreen at 2880×1800 (SPEC.md §9).
- **Rejected:**
  - a bind group per material (1,208 of them, and a rebind on nearly every draw);
  - texture arrays by size and format: the game's textures come in many sizes and five BC formats.

## S9 · The game says which meshes its lightmap lights

- **Decision:** `nades-pack` reads each world node's mesh flag `m_bHasBakedLightingFromLightMap` from the map's VPK
  through Source 2 Viewer's CLI (`-i <map>.vpk -f maps/<map>/worldnodes/ -e vmdl_c -b MDAT`). A mesh the game lights
  from probes gets no lightmap coordinates. A mesh the CLI does not name falls back to the web view's rule. Without
  the CLI, the rule alone decides, and the report says so.
- **Evidence:**
  - The web view's rule (TEXCOORD_2, else TEXCOORD_1 when it looks like an atlas) lightmapped 70 of de_ancient's
    probe-lit primitives, which drew black.
  - The export cannot tell the two apart. Source 2 Viewer renames the lightmap stream (`texcoord` 3, R16G16_UNORM) to
    the next free TEXCOORD, and glTF-Transform quantizes every [0, 1] set to 16 bits, so a probe-lit mesh's second
    UV set looks like an atlas.
  - The game's answer: de_ancient lightmaps 255 of its 368 world meshes, de_cache 542 of 783.
- **Tried and reverted:** applying `m_vLightmapUvScale` (1.14284 on every pool map) to the coordinates. The export's
  coordinates already carry it, and applying it twice moved every chart.

## S10 · The game's baked light, as Source 2 Viewer reads it

- **Decision:** port Source 2 Viewer's reading of CS2's lightmap version 2 rather than invent a model:
  - diffuse = albedo × (sun · N·L · (1 − the shadow mask's sun channel) + indirect) × occlusion, with no 1/π;
  - the directional lightmap turns the indirect light by the normal map (`ComputeLightmapShading`, clamped at 5°);
  - shadow masks wider than 4096 texels are sampled bicubically;
  - specular is GGX without 1/π, and the sky's reflection is normalised by the irradiance.
  - Where no lightmap reaches, the light probe volumes light the surface. Each `env_combined_light_probe_volume` holds a
    BC6H atlas of six ambient-cube slabs and a BC7 shadow volume. The volumes are placed as
    `SceneLightProbe.CalculateGpuProbeData` places them and blended per pixel by priority, with their edge fades. The
    sky fills what no volume covers.
- **Evidence:**
  - Shadow masks differ by map: BC4 (cache), BC5 (inferno, anubis) and BC7 (dust2, nuke, ancient). The sun's channel is
    its `light_environment`'s `bakedshadowindex`, read from the decompiled entity lump.
  - The probes: 67 volumes on de_cache (atlas 150 MB, shadows 25 MB) and 82 on de_ancient (30 MB, 5 MB).
  - csgo_lightmappedgeneric's two layers blend by the vertex paint in `_TEXCOORD_4.x`. The first guess, the vertex
    colour, darkened dust2's walls.
  - The lightmap blocks in the pack decode to the export's own `irradiance.exr` exactly, every texel (the
    `export.rs` tests).
- **Facing masks, beyond Source 2 Viewer:** a blend layer can be kept to surfaces facing a direction
  (`F_BLEND_BY_FACING_DIRECTION_N`): its paint is scaled by `smoothstep` of the normal against that direction, as
  the game's vertex shader does. Source 2 Viewer skips mode 2 ("Normal Map") on layer 3, which leaves de_ancient's
  "topmoss" under every overhang; the game's shot shows bare stone there. The sandbox draws modes 1 and 2 with the
  surface's normal. de_ancient has 45 such materials and de_cache 118. The change took de_ancient's blurred |Δ| from
  14.1 to 12.7 and its saturation error from 0.056 to 0.005 (S12).

## S11 · What the pack takes from the game, and how big it gets

- **Decision:** pack format 2 adds normal maps (hemi-octahedral, decoded in the shader), height and mask textures, the
  directional lightmap and the baked shadows, the light probes, the sky's cube, the 3D skybox with its own lightmaps,
  the post-processing (tone curve, exposure, bloom, the colour lookup table, fog) and vertex paint.
  - Normal maps and the upper layers' colours are capped at 1024 texels, and data textures (heights, masks,
    occlusion) at 512. Base colours and lightmaps keep every level.
  - Skinned meshes are posed by their joints when packed: glTF ignores a skinned node's transform, which left anubis's
    cloths in the wrong place.
- **Evidence:** the packs, built in 1.5–3.9 s each:

  | Map | Pack | Colour | Normals | Data | Lightmaps (map + skybox) | Probes |
  |---|---:|---:|---:|---:|---:|---:|
  | cache | 1,078 MB | 299 MB | 185 MB | 58 MB | 143 MB | 175 MB |
  | ancient | 1,111 MB | 152 MB | 109 MB | 27 MB | 310 MB | 35 MB |
  | inferno | 1,385 MB | 331 MB | 236 MB | 63 MB | 177 MB | 39 MB |
  | dust2 | 658 MB | 180 MB | 88 MB | 10 MB | 177 MB | 28 MB |
  | nuke | 652 MB | 138 MB | 149 MB | 22 MB | 178 MB | 36 MB |
  | anubis | 651 MB | 145 MB | 107 MB | 9 MB | 177 MB | 58 MB |
  | mirage | 347 MB | 97 MB | 36 MB | 2 MB | 135 MB | 13 MB |

  de_cache was 640 MB in format 1. Pack loading is not the first frame's limit (SPEC.md §9).
- **Rejected:** decoding the normals to RGB at pack time. That means RGBA8, four times the bytes of the game's blocks,
  or re-encoding them, which is slow and lossy. The shader's hemi-octahedral decode costs a few instructions.

## S12 · The realism check: no worse than the web view, measured without cancelling, the game's shots left in place

- **Decision:** `bench/realism.py` renders each pool map from its in-game lineup shot's camera
  (`nades-sandbox --render`) and measures the render with the verify-scene-realism skill's own `compare.py`, loaded
  where it is. Beside the skill's means (Δ luma, Δ top half, Δ saturation) it reports blurred |Δ|: the mean absolute
  luma difference at 1/16 resolution, over the whole frame and its top half. The verdict per map is "differs from the
  game no more than the web view's latest run" by blurred |Δ|, whole and top half.
- **Why not the skill's means alone:** a mean lets a too-bright patch cancel a too-dark one. On de_ancient the web
  view's bright clouds offset its dark mossy cliff, so its top half reads −1.4 while differing more than ours. The
  skill sets no pass line ("the numbers are not pass or fail").
- **The game's shots stay where they are:** they come from jumpthrow.pro, whose pages, and what is read from them, stay
  in show-me-the-nades' `.verify-runs/`. The sheet holds the sandbox's and the web view's renders, and the report names
  each shot's file. A first version pasted the shots into the sheet; those copies were deleted.
- **Evidence** (`.runs/realism-20261026-132923/`, against the web view's run of 2026-10-25 17:16):

  | Map | blurred \|Δ\| | top half | web | web top half | Δ luma | web Δ luma |
  |---|---:|---:|---:|---:|---:|---:|
  | dust2 | 6.5 | 2.9 | 10.3 | 6.8 | +4.9 | +3.6 |
  | cache | 16.7 | 13.4 | 18.6 | 15.7 | +2.8 | +2.0 |
  | anubis | 5.5 | 1.5 | 6.2 | 1.9 | +2.9 | +3.3 |
  | mirage | 10.7 | 8.3 | 11.3 | 9.0 | +7.5 | +4.7 |
  | inferno | 12.7 | 4.4 | 24.1 | 15.9 | +11.9 | +23.4 |
  | ancient | 12.7 | 9.3 | 15.8 | 10.5 | +1.0 | +5.3 |
  | nuke | 7.3 | 3.3 | 9.9 | 5.5 | +5.8 | +4.1 |

  - No worse than the web view on all 7 maps by blurred |Δ| (mean 10.3 against 13.7) and its top half (6.2 against
    9.3).
  - The skill's headline, mean |Δ luma|, is 5.3 against 6.6.
  - By each map's whole-frame Δ luma, 4 maps are further from the game than the web view: dust2, cache, mirage and
    nuke, each brighter by 0.8–2.8 levels more. The skill reads the top half when, as here, every map leans the same
    way: the game's frame carries the player's hands and a watermark.


## S13 · Publish M2 as a source preview

- **Decision:** the first public snapshot is v0.1.0, the working M2 map viewer and its production crates,
  benchmarks and design records. Lineup browsing and grenade playback remain M3.
- **Evidence:** SPEC.md marks M2 complete; the current app renders de_cache with the fly camera. Asset
  preparation still depends on the separate, unpublished show-me-the-nades exporter. The README and
  setup guide state that limitation instead of implying a standalone installation.
- **Publication boundary:** include the user's app-rendered screenshot and MIT-license the project's source.
  Keep game files, exports, packs, databases, local benchmark outputs and historical prototypes local.
  Earlier entries refer to the local prototype paths as historical evidence; those experiments are not
  distributed in this preview.


## MCP v1 · One application owner, inspectable state, and isolated headless rendering

- **Decision:** a separate `nades-mcp` stdio process manages one window through private child pipes and typed
  `nades-control` commands. The winit event loop remains the sole owner of view mutations. A new process receives a
  new instance ID; frame IDs and applied/presented revisions make tool results inspectable.
- **Why:** CLI wrappers cannot change or inspect a running camera. An embedded-only MCP cannot restart itself after
  app shutdown. Sockets add discovery and stale endpoint ownership that v1 does not need: manual attachment is out of
  scope. Private pipes isolate simultaneous agents without introducing a network listener.
- **User choices:** the first release exposes nine tools; map changes may restart; only agent-created windows are
  controlled. MCP disconnect hands a ready window to the user, with no later reattachment. Incomplete launches and
  offscreen workers are cleaned up. Persistent headless sessions are future work; headless screenshots are in v1.
- **Headless contract:** a screenshot records its camera, dimensions and material-animation time. `view_render` uses
  those same inputs without changing the live window. GPU exposure currently has no settling history, but animated
  material masks depend on time, so matching the camera alone is insufficient for a meaningful pixel comparison.
- **Observability:** status describes actual scene/camera/viewport and suggests next tools. Metrics distinguish CPU
  submission wall time from GPU time; unavailable GPU measurement is null. Images are native MCP content and omitted
  from textual logs. The spec and repeatable verifier, rather than successful compilation alone, define completion.
- **Contract and evidence:** [MCP specification](mcp-spec.md). Real acceptance reports are local under `.runs/mcp-*`;
  the specification lists all nine per-tool checks and the overall journeys. No asset bytes are published.
- **Principles that changed the design:**
  - **Boundary Discipline** and **Foundational Thinking:** shared typed commands/state live outside MCP and winit;
    external input is validated before dispatch, and the event loop owns mutations.
  - **Laziness Protocol:** private child pipes avoid endpoint discovery, a broker and manual-attachment state.
  - **Make Operations Idempotent:** repeated start on the current map reuses the child; repeated stop is harmless.
  - **Build the Lever**, **Test Behavior Not Implementation** and **Prove It Works:** the reusable verifier drives
    the real stdio protocol, validates advertised schemas and inspects actual process exits and rendered pixels.
  - **Fix Root Causes:** the database worker is cancelled and joined before native global teardown, rather than
    suppressing the crash or bypassing normal shutdown.
  - **Explain the Number:** CPU samples and native memory readings retain their measured definitions; GPU time stays
    unavailable, and repeat-render tolerances come from pinned-input pixel comparisons.

### MCP v1 rendering reproducibility · measured pixel tolerance

The repeated-headless criterion is a maximum channel error of one 8-bit display level and mean channel error at most
0.001, with identical binary, map, pose, FOV, size and material time. Literal PNG or pixel hash equality is not promised.
In the first acceptance run, two fresh offscreen processes differed in 101 of 8,201,920 RGBA channels (84 pixels),
maximum one level, mean 0.000012314. Five additional renders with pinned binaries and identical inputs yielded three
with that same tiny difference and two pixel-identical results. The difference is confined to a small image region;
its precise driver/shader cause has not been isolated, so this is a measured acceptance envelope, not a claimed fix.
The independent live/headless gate remains mean error ≤1 level, and exact state/camera/frame provenance is checked
separately. Inputs, binary/image SHA256s, stage marks, load averages and comparisons are in
`.runs/mcp-1793045083732279000/repeat-sampling.json`. A different camera, timestamp, image size or substantial pixel
drift cannot satisfy the repeat criterion.

## S13 · show-me-the-nades as a library, without its CLI's crates

- **Decision:** show-me-the-nades gains a library target (`src/lib.rs`: `extract`, `physics`, `places`, `tracks`, and a
  new `voxels`), and the sandbox depends on it by path with `default-features = false`. Its CLI's own dependencies
  (Chrome, clap, DuckDB, tokio and the rest) move behind a default `cli` feature that the `nades` binary requires
  (`required-features`), so the binary and its default build are unchanged.
- **Why:** the voxel log's decoder (`tracks::voxel_frames`) and the track types (`PathPoint`, `Flame`) live there, and
  copying them would let the two drift. Without the feature split the dependency would bring 195 crates, 118 of them
  chromiumoxide's; with it, 37 (awpy, anyhow, rstar).
- **The emitters:** `voxel_frames` counts each frame's emitters but does not keep their cells, which the cloud spreads
  from. `voxels::voxel_frames_with_emitters` (a new file there) reads them out of the same frames, after
  `voxel_frames` has validated them. Folding the cells into `tracks::VoxelFrame` would be the tidier end state; the
  brief allowed new library files only.
- **Evidence:** show-me-the-nades' `cargo test --release` (13 library and 37 binary tests, then 15 library with
  `voxels`'s) and `cargo clippy --release --all-targets` pass, and `cargo clippy --no-default-features --lib` builds the
  library alone.

## S14 · The working tree's views, applied as temp objects on every read

- **Decision:** every read (`crates/data`) applies the statements of show-me-the-nades' `sql/views.sql` that its queries
  need (`lineup_report`, `throw_scene`, `scene_viewers`, `team_demos`, `slice_players` and what they call) as temp views
  and macros before it runs them. `NADES_VIEWS_SQL` names another file; without one, the definitions stored in the
  database serve.
- **Why:** `nades` writes the views into the file only when it opens it, so the user's file can hold older ones: on
  2026-10-26 its `lineup_report` had no `example_throw_id`, the column the list opens throws by. The web app's API does
  the same (`toReadOnly` in `web/server/src/views.ts`): the temp catalog is writable on a read-only connection, and names
  resolve to it first. The sandbox then reads exactly what the web view reads.
- **Cost:** the statements are chosen once (a closure over the names each statement uses, comments and strings masked)
  and run per open. The list's read (open, views, `lineup_report`, teams, players, close) took 93–114 ms with DuckDB held
  to 4 threads, beside drawing; it is off the first frame's path (S16).

## S15 · The collider from awpy's mesh at run time, tested as three.js tests a ray

- **Decision:** the result camera and the smoke's light use awpy's collision mesh (`~/.cache/nades/maps/<map>.mesh`, the
  web view's collider since its D26) under a BVH built when a map opens (`crates/scene/src/collider.rs`: binned surface
  area, built in parallel). Each triangle is tested with three.js's watertight ray/triangle test in doubles, a hit's
  distance is |point − origin| as three-mesh-bvh reports it, and `clear_between`, `blocked` and `floor_below` compare
  distances as `render/mapModel.ts` does. The tree only decides which triangles are tested, so it need not be
  three-mesh-bvh's. The pack's reserved Collider section stays unused.
- **Evidence:**
  - Build time with the file's read, per map: mirage 5.6 ms (73,290 triangles), nuke 8.0, dust2 15.3, cache 22.0, anubis
    25.7, ancient 33.4, inferno 39.0 (547,966). It runs after the first frame, on its own thread.
  - A random-ray test checks the tree against every triangle, exactly (`the_tree_answers_as_testing_every_triangle_would`).
  - Same cameras (S18): 84 of 84 result shots are the web view's.
- **Rejected for now:** the collider in the pack (format 2 reserves the section). Building it costs less than the list's
  read and is off every path that waits, so a pack rebuild for all seven maps buys nothing yet; M4, with every map
  resident, can revisit it.

## S16 · Stages built ahead, off the window's thread

- **Decision:** a lineup's stage (its cameras, its cloud and the light the map lets reach it, its fire, its result shot)
  is built before it is picked. After the first frame the data thread reads the list, then each listed lineup's example
  throw (`throw_scene`, `scene_viewers`), the selected one first and then outward from it, eight to a read; a newer
  request (a lineup just picked) goes first. Each throw's stage is built on every core (rayon) once the map's collider
  is there. A switch takes a built stage: the window's thread writes the tube's vertices and the 128 KB cloud volume,
  and draws.
- **The first frame needs no database:** the last run's map, lineup, view and camera are remembered per map
  (`~/.cache/nades/sandbox/state.json`, `NADES_SANDBOX_STATE`), so the first frame is drawn from the camera it was left
  at, and the list, the collider and the game's effect files are read after it. A map with no remembered camera stays
  clear until its first lineup's camera is known, rather than being drawn from another map's (Cache's bench camera puts
  Inferno out of bounds). A map picked in the shell is loaded on a thread and shown once its first lineup is built:
  1.55–1.72 s from the pick for Mirage, Inferno and Cache (`--bench-maps`), the map before staying up meanwhile.
- **Evidence** (`--bench-switch`, de_cache, a 1444×1420 view, vsync off, each switching frame finished on the GPU, load
  8–12 while another agent compiled):

  | View | Switch, CPU (median, p95, max) | Frame with the new lineup (median, p95) |
  |---|---|---|
  | Lineup | 0.53, 0.85, 1.06 ms | 4.9, 7.9 ms |
  | Result (the smoke drawn) | 0.50–0.52, 0.82–0.87, 0.96–1.04 ms | 5.6–7.1, 7.1–8.9 ms |

  One frame in 60–120 took 37–40 ms in two of the four runs, a hitch outside the switch. A smoke's stage builds in
  2.8–3.0 ms, 2.4–2.6 of them its light (≈34,000 rays on 18 cores); the web view takes 200–270 ms for the light alone.
- **Start-up holds:** de_cache on screen in 172.4 ms from process start (median of 9, 158–189, load 8–11; window made
  109.8, map loaded 115.2, presented 139.2, shown 172.4), as M2's 172; reading the list before the first frame made the
  window appear later (≈148 ms against 110 in one run), which is why it waits. Steady frame offscreen at 2880×1800:
  4.18 ms (M2 4.08: the composite pass). Peak footprint 2.07 GB (M2 2.0).

## S17 · One composite pass, always: the scene into its own target, the smoke averaged in

- **Decision:** the sky, the map, the throw's meshes and the effects draw into a scene target; a composite pass
  (`smoke.wgsl`, a port of `render/composite.ts`'s smoke) writes it into the HDR target the post-processing reads,
  raymarching the shown smoke through its volume against the scene's depth, in Hammer units (the camera's ray is turned
  into the database's frame). A still picture averages 16 jittered frames by the blend constant, as the web view's
  accumulation does; a frame that changes nothing after that is not drawn. The fire's sprites and ground draw in the
  effects pass, which reads the depth; the flight's tube, its marks and the grenade draw in the map's pass. The fire's,
  a flash's and an HE's point light is added to the map's diffuse light in `map.wgsl` as three.js lights a standard
  material (its Lambert divides by π; CS2's baked light does not).
- **Why always:** without a smoke the pass is a copy (≈0.1 ms at 2880×1800), and one path through the frame keeps the
  start-up's pipelines and the steady frame's passes the same with and without a throw.
- **The game's own effect files**, where show-me-the-nades' `scripts/cs2_effects.py web` wrote them
  (`~/.cache/nades/cs2/effects/web`): the smoke's 128³ noise and the fire's flipbooks, read after the first frame; the
  stand-ins (`noise::stand_in`, the fire's fbm) where not, as in the web view (its D27).

## S18 · Checked against the web view: the same cameras, the same effects

- **Same cameras** (`bench/cameras.py`, `.runs/cameras-20261026-150526/`): for the web's three most thrown lineups of
  each grenade on all seven pool maps (84 throws), the web view's own code (`stage.ts` read in place, fed by its API on a
  clone of the database and awpy's mesh in a three-mesh-bvh tree) and `nades-sandbox --cameras` chose the same camera
  for every view: Lineup, Aim, Result and the orbit's first pose, eyes 0.0000 units apart and angles 0.0° (the result
  shots: 36 opponents' views, 11 blinded players', 37 standing views, each the same player at the same tick). Choosing a
  result shot takes 0.18 ms here (median) and 2.1 ms in the web view's code under Bun.
  - The ports keep the web view's arithmetic: doubles, `Math.hypot` as JavaScript engines compute it, three's
    `normalize` as a multiply by the reciprocal, JavaScript's rounding.
- **Effects** (`bench/effects.py`, `.runs/effects-20261026-150851/`): the result shots of the web's most thrown lineup of
  each grenade on de_cache, de_mirage and de_inferno, at the moment the view opens on, shot by the web view's own tool
  (the verify-nades-scene skill's `effect_shots.ts`) and rendered by the sandbox (`--render --throw`). The maps differ
  (S12), so each effect is compared as what it changes against the same shot a second before it went off. The changed
  regions overlap by 0.56–0.94 of their union (median 0.75) and cover the same share of the frame within 0.012 for 9 of
  the 12; the smokes' mean colours are within 3 levels on Cache and Mirage, and 8 brighter on Inferno. Where they differ
  most: Inferno's flash changes 0.21 of the frame here against 0.13 there (its light reaches further up the walls), and
  the fires' shares differ by 0.09–0.10 on Cache (the web's larger) and Mirage (the sandbox's).
- **Orbit is free:** it opens where the web view's orbit move starts, the thrower's view at release (the fourth camera
  checked above), and from the first drag circles the effect as three.js's OrbitControls do (80–5,000 units, from
  straight down to a little past level). The web view's scripted chase and turn (`flight.ts`) are not ported.

### MCP integration · preserve numerical ports when fixing lint

The web's ember phase is literally `6.28` (`fire.ts`), and its sky ray raw Z is literally `Math.SQRT2 / 1.4142`
(`render/volumes.ts`). Keep these values number for number. Targeted Clippy expectations document these intentional
approximations; substituting mathematical constants changes the port, even if the numerical difference is small.
The final camera/effect verification uses database clones. The MCP itself continues to reuse the application's
existing cameras and renderer rather than introducing independent rendering math.

### MCP integration · stop native database work before process teardown

A protected-copy startup run exposed SIGSEGV in the background `data` thread's DuckDB keyword helper. The macOS
crash report's binary UUID matched the pinned probe; another report showed main concurrently in `std::process::exit`
and `__cxa_finalize_ranges`. The application discarded its worker JoinHandle, allowing native queries to outlive
C++ singleton state. Library now owns its cancellation signal and JoinHandle, wakes busy/collider waits and joins
the native database worker before process exit. It does not skip queries or bypass C++ teardown to hide the fault.
Ten actual first-frame launches on a database clone and three immediate controlled shutdowns then exited zero
(`.runs/mcp-app-shutdown-fixed/stress.json`). MCP stop checks now surface unexpected exit codes as `app_exit_failed`
and forced cleanup as `app_stop_forced`, retaining actual stopped state and diagnostics instead of claiming clean
shutdown. Process-boundary regressions prevent a repeat from silently passing the quality gate.

## S19 · Every pool map resident, within a budget

- **Decision:** the maps not shown stay on the GPU (`crates/sandbox/src/resident.rs`), each with what it holds
  (`Map::gpu_bytes`: its textures as Metal allocated them, and its geometry).
  - Once the first frame is on screen (presented, and the window shown) the other packed maps open in the background,
    one at a time (the ones looked at before first), each only while it fits beside what is held. Each is drawn twice
    offscreen as it arrives (S21), its collider built, its lineup list read and its selected lineup's stage built.
  - Picking a kept map is a swap, in the frame that handles the pick: the GPU maps, and the lineups (`MapLineups`:
    list, selection, stages, collider). The targets are made again for the map (its post-processing is its own),
    0.3 ms.
  - A map that does not fit is loaded when picked (M3's path), after the maps shown least recently have been let go
    to make room for it.
  - The budget: `--budget-mb`, else `NADES_SANDBOX_BUDGET_MB`, else 8 GiB but no more than half of what Metal
    recommends a process keep (`recommendedMaxWorkingSetSize`); 4 GiB where the GPU does not say. All seven pool maps
    hold 6.2 GB.
  - The effects' textures (the smoke's noise, the fire's flipbooks) are made once and every map binds them.
  - The data thread serves in three tiers: the shown map (its list, a lineup just picked and its neighbours), then the
    kept maps (their lists and selected stages), then the rest of the shown map's stages. With two tiers the kept
    maps' lists waited 24 s behind 300 stage reads; with three every map is warm 1.6–1.75 s after start-up.
- **Evidence** (`python3 bench/resident.py`, `.runs/resident-20261026-163237/`: 3 runs of 2 rounds of the seven maps,
  load ≈12.3, each frame finished on the GPU with vsync off):
  - 42 of 42 picks showed in the next frame. That frame took 5.3 ms (median; GPU 3.7; worst 8.9), and 5.7 ms on a
    map's first visit in a session (GPU 4.1; worst 8.0); the window's own share of a switch is 1.6 ms.
  - 6,221.8 MB on the GPU of an 8,589.9 MB budget; footprint 6.32–6.56 GB at the end, 6.32–6.62 GB after each pick,
    peak 6.46–6.74 GB.
  - The maps opened in 49–97 ms each; the shown map's frames meanwhile: median 4.7–4.9 ms, p95 15–17, worst 40–56.
  - The first frame is no slower for them: they start once the window shows (on screen 169.5 ms with them, 167.4
    without, medians of 7 alternated pairs; −2.1 ms per pair). Started at the first frame's present instead, the window
    showed 4.7 ms later per pair (median).
  - Under `--budget-mb 3000`: two maps kept beside de_cache, the other five loaded when picked (≈1.5 s each), held at
    most 3.05 GB throughout, peak footprint 4.3 GB.
- **Rejected:** targets kept per map (≈50 MB each at 1444×1420, to save 0.3 ms); one renderer with the maps' bind groups
  swapped in (the swap is the same work, and the map's pipelines, bundles and post-processing are already its own);
  opening other maps before the first frame (it must not wait).

## S20 · de_cache's 2 GB, accounted for

- **The question:** de_cache peaked at a 2.0 GB footprint against M1's 0.72–0.75 GB, and the upload's staging, kept
  after the upload, was the suspect.
- **Method:** the process's footprint and its graphics share at every start-up mark (`nades_render::memory`, macOS's
  `TASK_VM_INFO`), and two probes: `cargo run --release -p nades-render --example upload_memory -- <pack> [--vmmap]`
  (a map's upload step by step, then frames offscreen) and `--example first_submit` (a device with no map).
- **What holds it,** de_cache:
  - the textures, as Metal allocates them: 982.8 MB for 855.7 MB of BC blocks (Mirage 310.3 for 280.1, Inferno 896.2
    for 845.1);
  - the driver, once a process: its first submission 118.5 MB of GPU memory and its first render pass (1444×1420
    half floats) 198 MB more, with no map at all; Mirage's first frames add as much as Cache's, and ≈270 MB of it
    outlive the map;
  - what drawing the map's triangles holds: 170–360 MB of memory the driver owns for the process, one region a texture,
    growing with the triangles drawn (Inferno 569 MB, Mirage 55), on the first two frames;
  - the window: ≈150 MB between the first frame's present and the window shown (drawables, CoreAnimation).
- **Not the staging:** the buffer over the pack's Textures section adds nothing to the footprint during or after the
  copies, and letting it go changes nothing; the geometry's buffer over the mapping is not charged either (its pages
  are the file's cache). With copied buffers instead, as off Metal, the peak reached 3.3 GB.
- **Bounded:** where a backend charges the staging (off Metal), the textures go through it a chunk (≈32 MiB) at a
  time, at most 256 MB in flight, instead of one copy of the whole section; across maps, the budget (S19). M1's
  0.72–0.75 GB came before most of the above: format 1's smaller textures, one pass, no post-processing.

## S21 · The first frame: the map warmed twice, and the window server's share

- **Decision:** the loader draws two warm-up frames, from the camera the first frame is drawn from, while AppKit makes
  the window; a map opened in the background is warmed the same way, from its remembered camera or the middle of its
  draws, and once its lineup's stage is built the window's thread draws it once more offscreen from that lineup's view,
  with the stage (one map a frame, submitted and not waited for).
- **Evidence:**
  - Offscreen, a map's first frame costs the GPU 27–58 ms, its second 10–28, its third ≈7; a new camera's first frame
    ≈12 against 5–8. The first-use cost is the map's more than the camera's.
  - With one warm-up frame the window's first frame waited 21 ms for the GPU; with two, 4.5–4.9 ms (7 alternated
    pairs).
  - A map's first visit in a session: 13.5 ms that frame (median; worst 32.4) with the loader's two warm-up frames,
    5.7 ms (worst 8.0) with the lineup's too, against 5.3 for a later visit. What it costs: the shown map's frames
    while the others open went from p95 ≈10 ms to 15–17 (`.runs/resident-20261026-161418/` against `-163237/`).
  - de_cache on screen 168.8 ms from process start (median of 9, 160–180, load ≈10); de_inferno 185.1 (163–201,
    load ≈8.4; ≈239 before): `.runs/startup-20261026-163255/`, `-163315/`. Two earlier pairs of runs: 167.4 and 177.7
    (AppKit's window 37 ms after `resumed`), 169.5 and 194.1 (56–62 ms, under more load).
- **The window server's share:**
  - Metal's presented handler reports the first frame, presented into the layer before the window is visible,
    as skipped (presented time 0): the window appears with the layer's contents.
  - The window is shown 25–31 ms after the present (median), and making it without AppKit's opening animation
    (`NSWindowAnimationBehaviorNone`) changed nothing: 31.4 against 31.8 ms (7 alternated pairs).
  - AppKit makes the window 37 ms after `resumed` (38 in M3's run), and 56–62 ms when the machine is busier (57 in
    a run before any M4 change).
  - Ours after the map is ready is 7–9 ms.
- `--exit-after-first-frame` waits up to 0.5 s more for the presented handler, and records `frame:on_screen` or
  `frame:skipped`.

## S22 · The macOS app: a recipe, not a packager

- **Decision:** `just bundle` assembles `target/release/bundle/macos/Nades Sandbox.app`. It takes the Info.plist from
  `crates/sandbox/macos/Info.plist` (the version from Cargo) and the release binary, and signs the bundle ad hoc for
  this machine (`codesign --sign -`). cargo-packager and cargo-bundle would each be a new install for what twelve lines
  do.
- **It finds the packs and the database as the binary does:**
  - LaunchServices sets HOME for the apps it starts, so the packs, maps, effects and state are under `~/.cache/nades`.
  - The database and show-me-the-nades' views are where the build was made from.
  - `open --env NADES_DB=…` points it elsewhere.
- **Evidence:**
  - Started by LaunchServices (`open -n -W`, as Finder does), on a database copy and a scratch state:
    - first launch 1.39 s, of it 497 ms of pipelines (Metal's shader cache is the bundle's own), then 185 and 201 ms;
    - a screenshot of its first frame;
    - an all-maps session (`--bench-maps all`): six maps opened in the background, 300 lineups each read from the
      database, every pick shown in the next frame.
  - `codesign --verify` and `plutil -lint` pass.
- **Not done:** an icon; notarization, which only matters off this machine.

## S23 · Windows: checked from the Mac, not yet run

- **Decision:** `just check-windows` (`scripts/check-windows.sh`) type-checks and lints every crate for
  x86_64-pc-windows-msvc. DuckDB (bundled) and meshoptimizer are C++, which does not compile for MSVC here without
  Microsoft's SDK. Stand-in compilers answer their build scripts with empty objects, which `cargo check` and Clippy
  never link.
- **What runs differently there, as designed:**
  - wgpu draws through DX12, the only Windows backend the workspace enables;
  - no buffers over the pack's pages: the geometry is copied, and the textures go through at most 256 MB of staging
    (S20);
  - no early frame, so the first frame waits for the surface;
  - a 4 GiB budget unless asked for (DXGI's budget is not read yet);
  - no memory marks, pre-`main` time or presented handler;
  - the packer's synthetic test is for Unix only (its stand-in CLI is a shell script).
- **Evidence:** from a fresh target directory both pass with no warnings (Clippy with `-D warnings`).
- **Not done:** a build that links (the Windows SDK, or the GNU target with MinGW), and a run.


## MCP video · persistent headless throw rendering

- **Decision:** `lineups_list` finds the database's recorded example throw. `video_render` starts a session-owned
  job that loads its map and stage once, renders fixed timeline steps through the existing effect path, and streams
  PNG frames to FFmpeg/libx264. `video_status` reports progress and the local MP4; `video_cancel` stops the job.
  Camera keyframes use linear position/pitch interpolation and shortest-path yaw. The video and still renderer share
  the single headless worker permit. No audio or live-window recording is added.
- **Principles:** **Boundary Discipline** puts limits and camera validation on the shared request boundary.
  **Build the Lever** and **Test Behavior Not Implementation** extend the real MCP verifier with encoded-video,
  failure and subprocess-lifecycle checks. **Prove It Works** inspects the MP4 and decoded Molotov/smoke frames,
  not merely a successful encoder exit.
- **Evidence:** [MCP verification](../.runs/mcp-1793055808478007000/results.json),
  [clip metadata](../.runs/video-accept/panorama-result.json), and the video verification section of
  [the MCP specification](mcp-spec.md). An occluded live window caused one intermediate run to fail; the rerun passed.

## S24 · A generic contract: cs2-throws facts, the sandbox's own rules, producer tags

- **Decision:** the sandbox reads throws as facts through a port, `ThrowSource` (`crates/model`), from `cs2-throws`
  version 1 files (`crates/source-file`, SQLite through rusqlite, bundled), and derives everything else itself, in
  `crates/model` with tests: times and landing; the eye; technique (CS2's release model, ported from show-me-the-nades'
  `physics.rs` with its tests); the practice command; lineup grouping; round time and after-plant; landing callouts;
  viewpoints; the voxel log's decoder (ported from its `tracks.rs` and `voxels.rs` with their tests). A producer's own
  labels are tags: shown, filterable, never interpreted. `crates/data`, DuckDB and the `show-me-the-nades` path
  dependency are gone, and `crates/sandbox/tests/standalone.rs` checks that no path dependency leaves the workspace and
  that nothing names a sibling checkout. `--data` (then `NADES_SANDBOX_DATA`, the config file, the default;
  `crates/config`, which the MCP server can share) names the files; `nades-sandbox check` reports a file's problems and
  the features its facts allow; `tools/cs2_throws.py` writes the schema and a fixture with Python's standard library,
  which the tests read.
- **Why:** the reviewed proposal (docs/standalone-api.md, revision 2): anyone's demos, from any producer, on any map.
  Revision 1's "facts with the producer's labels" let one producer define what every filter means.
- **Refinements to §4, found while porting** (the proposal's text is updated to match):
  - **Throws outside play are not grouped.** In a demo with rounds, a throw in the warm-up or after its round ended
    starts no group and joins none. show-me-the-nades gives lineups to live throws only; grouping warm-up throws would let
    them anchor groups and split live ones. A demo without rounds (a practice server's) is all play.
  - **A fire is one kind for grouping:** a T molotov and a CT incendiary from the same spot are one lineup, as
    show-me-the-nades' `nade = 'molotov'` has them. The grenade filter still tells them apart.
  - **Viewpoints end at the recorded expiry, or 5 s after the detonation without one** (show-me-the-nades'
    `scene_viewers`), not at the nominal duration, and stay inside the throw's round when its ticks are known.
  - **A flash's blinded player without a recorded position stands at their sample nearest the detonation, within
    0.5 s**, matched by Steam id, else by name. show-me-the-nades' `throw_scene` placed them so from its samples; its
    export leaves the blinds' positions empty, since they are not facts the demo records for the event.
  - **The walking flag is carried, not used:** the verified classifier tells a walk from a run by speed (140 u/s), and
    the flag would change techniques against the results it was verified on.
  - **No initial velocity from the flight yet:** technique needs `m_vInitialVelocity` until that estimate is checked
    against the throws that record both, as §4 asks.
  - **The round-time filter is half-open** (`from ≤ s < to`), so the presets 0–20, 20–60 and 60+ share no boundary.
- **API beyond §5:** `ThrowSource::map_of` (a throw's map, for `--render --throw` and `--cameras`); `Throw::flight_end`
  (the flight's last point, which lands a throw that never went off without reading its flight); `Demo::file_name`;
  `Derived::effect_recorded` and `release`; `Viewpoint::origin` (the result camera judges from the standing eye, as the
  web view does); `SmokeVoxels::origin` optional; `Library::viewpoint_window` and `blind_window` (which samples to ask
  the source for); `Derived::of` (one throw without its map).
- **Evidence:**
  - Tests: model 30 (the ports' own included), the file adapter 7 (5 read the Python fixture: facts, tracks, `check`,
    merging and refusing version 2, a file written again), the app's 20 (one lists the fixture and builds every stage
    through the data thread) and its 2 standalone checks, the settings' 2, the scene's 21; Clippy clean.
  - The fixture through the binary: `check` reports no problems and its feature table; `--cameras` and
    `--render --throw` read it.
  - **Parity with show-me-the-nades**, on its export of an APFS copy of `nades.duckdb` (247 demos, 116,480 throws,
    2.47 GB, `check`: no problems). The exporter was the in-progress `nades export --cs2-throws` of another session's
    uncommitted worktree, run read-only; the main checkout had none yet. `tag_parity` and `bench/cameras.py`:
    - **technique**: 111,654 throws the same, none different; 4,826 lack the release facts on both sides.
    - **landing callouts**: 114,542 the same (98.3%), 1,140 different, 784 missing on both, 14 on one side. From
      show-me-the-nades' own `place_cells` the sandbox's lookup gives 116,241 of 116,480 (99.8%): the rule holds, and
      the difference is the samples. Its cells count every living pawn every 32 ticks, warm-up and freeze time
      included; the file carries live-round samples twice a second.
    - **groups**: 32,688 of ours against 32,682 of theirs; 23,100 agree exactly (41,727 throws), and 85.5% of throws
      carry their group's commonest `nades.lineup`. Replaying show-me-the-nades' own anchors (its `lineups` table, in
      creation order) over the file's facts with the sandbox's rule gives all 115,434 tagged throws their own lineup:
      the rule and the facts are exact, and the difference is the order groups start in. Its registry keeps anchors
      across ingest runs, and 34 of the 247 demos were ingested out of match order; §4 takes `played_at`. The 3 demos
      without rounds add 599 grouped throws it leaves untagged.
    - **cameras**: 84 throws on 7 maps, all four views identical to the web view's (0.0000 units): 11 flash victims
      placed from samples, 36 opponents, 37 overviews (`.runs/cameras-20261026-190548`).
  - **Costs** on that file: a map's first list 0.25–0.37 s (reading 180–275 ms, the rules 66–110 ms), off the first
    frame's path; every filter change after it 6–12 ms in memory, where each was a 93–114 ms DuckDB read before (on
    ≈96 demos). Three runs each, load average 5–14.
- **Not done:** the demo adapter (§6, step 2) and maps from the game's files (§7, step 3); labelled stand-ins for a smoke
  without voxels or a fire without flames (§2: today such a stage says what is missing); players across name changes
  by Steam id; the MCP `lineups_list`, which exists only in uncommitted work at the time of writing.

## S25 · cs2-throws 2.0: integer keys inside the file

- **Decision:** inside one file, rows refer to a demo, a player, a place and a throw by small integer keys
  (`demos.demo`, `players.player` per demo, `places.place`, `throws.throw`); `demo_id` and `throw_id` stay the ids
  across files, in the API and in merging. `player_samples` and `flames` are `without rowid` tables whose primary keys
  are their only index; tags split into `demo_tags` and `throw_tags`. Writers set `page_size = 16384`. The reader takes
  2.x and refuses 1.x, saying to write the file again. Version 1 was days old with no outside users.
- **Why:** version 1 of the 247-demo export was 2.47 GB, 77% of it `player_samples` (1,280 MB) and its index (611 MB):
  each of 7.78 M rows, and each index entry, repeated the 64-character `demo_id`, the player's name and Steam id, and
  the place name.
- **Measured** on version 1's own rows, re-keyed with SQL (same 247 demos; ≈ rows are version 1's other tables plus
  the measured samples):
  | Layout | File |
  |---|---:|
  | version 1 | 2,467 MB |
  | integer demo and player keys, `without rowid` samples, place as text (samples alone: 622 MB) | ≈1,200 MB |
  | the same with integer place keys (samples: 564 MB) | ≈1,140 MB |
  | also integer throw keys for flames, blinds, voxels and tags; tags split | 911 MB |
  | the same, 16 KB pages (voxel logs 143 → 97 MB) | 831 MB |
  | the same, 64 KB pages | 819 MB |
  16 KB pages take most of the gain without making a point read (one throw's tracks) read 64 KB. show-me-the-nades'
  export inserts row by row, which leaves `without rowid` pages about two thirds full; it builds into a scratch file and
  `vacuum into` the final one (0.9 s), so its file is 830 MB, the same bytes on every run, in 9.5 s (version 1: 11.6 s).
- **Parity** on that export: every fact equal to version 1's file (each table rebuilt through the keys and compared
  with `except` both ways, 7.78 M samples included); `check`'s census identical; `tag_parity`'s tallies identical
  (techniques 111,654 the same and none different, callouts 98.3%); `bench/cameras.py` 84/84 in every view
  (`.runs/cameras-20261026-221946`).
- **Read cost:** a map's facts read in 137–207 ms on the large maps against 165–252 ms from version 1 (three runs,
  median, load average 8–14). Every map query starts from `demos` with `cross join`: left to itself SQLite scanned all
  430 k throw tags to skip a sort, and de_train's read went from 4 to 35 ms.

||||||| a38394e

## S26 · Maps from the game's files: the collider, the effects and the records, made by the packer

- **Decision:** building a pack reads the game's own files through Source 2 Viewer's CLI, which the packer runs itself
  (docs/standalone-api.md §7, step 3), and nothing show-me-the-nades' scripts make except the geometry export:
  - **The collider** (`crates/packer/src/physics.rs`): the CLI's glTF export of `maps/<map>/world_physics.vmdl_c`,
    reduced exactly as awpy-data's `process_geometry.py` reduces it into the mesh the web view's line of sight reads:
    meshes named for a non-occluder dropped (`playerclip`, `grenadeclip`, `sky`, `passbullets`, `glass`, `window`), the
    positions welded by their bits in export order, then clustered on an 8-unit grid (each cell's first vertex stands
    for it; collapsed and repeated triangles go). It goes into the pack's Collider section in awpy's AWMH layout, and
    the app reads it from the pack (`crates/sandbox/src/assets.rs`). The export needs no `--gltf_export_materials`: the
    meshes carry the same names, and the flag makes the master build load the game's shaders, which a depot download
    of a few maps does not have.
  - **The effects** (`crates/packer/src/effects.rs`, `nades-pack --effects`): one shared pack,
    `<packs>/shared/effects.pack` (`SectionKind::Effects`, `nades_pack::effects::Effects`): the smoke noise read from
    `pak01` (`worley_perlin`, 128³ RGBA8, as R + 0.95 G in f32), and the four fire flipbooks decompiled by the CLI into
    their sheets and frames and laid out as `cs2_effects.py web` lays them, each frame resized by a port of Pillow's
    Lanczos filter (premultiplied, 22-bit fixed point, 16-bit frames to their high byte).
  - **The records** (`crates/packer/src/lump.rs`): the map's and its 3D skybox prefab's entity lumps, the sky
    materials and the `.vpost` with its lookup table, decompiled per build into a scratch folder; from them the
    post-processing, sky and skybox records by `export_map.py`'s own rules, ported line for line (its blocks, its
    `keyvalue`, its number regex, which reads `1e-05` as 1 and −5, kept so the packs stay the same).
  - **The textures** come from `pak01` alone: the game index finds a base colour by name among `pak01`'s entries that
    the depot holds, as it found it among `export_map.py`'s unpacked files (`--unpacked` still adds such a folder).
  - **Settings** (§8, `crates/config`): `--packs`/`NADES_SANDBOX_PACKS`/`[assets] packs` (default `packs/` in the
    platform's cache), `--game`/`NADES_SANDBOX_GAME`/`[assets] game` (the folder holding `game/csgo`; no default),
    `--s2v`/`NADES_SANDBOX_S2V`/`[tools] s2v` (no default). This machine's config file names the old folders under
    `~/.cache/nades`. The MCP server takes its packs folder from the same setting and passes it on.
- **Why:** a pack for any map the game has, including those awpy does not publish, from one tool anyone can download,
  with no other project's scripts, folders or Python environment.
- **Evidence** (2026-10-26, game build 2347770_67499503218971311, Source 2 Viewer 20.1 master):
  - **Collider:** byte for byte awpy-data's published `<map>.mesh` on all 7 pool maps (`examples/physics_vs_awpy`;
    e.g. de_cache 1,632,087 exported triangles, 368,176 dropped, 1,263,911 welded, 338,375 kept; de_inferno 547,966 of
    2,733,603). `bench/cameras.py`: 84 / 84 throws, every view identical to the web view's
    (`.runs/cameras-20261026-223620`), so no result camera changes.
  - **Effects:** the noise and all four atlases byte for byte `cs2_effects.py web`'s files (`examples/effects_vs_web`).
    Source 2 Viewer's release build (`tools/s2v`) decompiles the sheets differently (frames cropped to their alpha,
    unnamed sequences dropped: 72 frames of fire_small_sim_a against 73), so the master build is the one to use.
  - **Records:** the entity lumps, `post.json`, `lut.bin`, `sky.json` and `skybox.json` the same as `export_map.py`'s
    on all 7 maps (`examples/lump_vs_export`); 4 CLI runs a map, 0.8–1.8 s.
  - **Packs:** every pool map rebuilt from `pak01` without the unpacked folder: the scene, the Geometry and the
    Textures sections identical to the packs before (`examples/pack_diff`), the Collider section new. 2.4–6.3 s a map
    (the collider 0.4–2.2 s of it); the effects pack 2.6 s, 32.7 MB.
- **What remains:** the geometry and materials (`<map>.glb`, `<map>.skybox.glb`): `export_map.py` runs the CLI's glTF
  export and then compresses it (meshopt, WebP) and adds layer averages; the packer decodes that compressed form. Running
  the export itself needs the packer to read an uncompressed glTF and compute the averages, the next step. The sky
  record differs in one point: `export_map.py` wrote it only once the sky texture decompiled to EXR; the packer needs
  the texture in an archive the depot holds.

## S27 · The timed benches stop when the window is not on screen

- **Decision:** `--bench-frames`, `--bench-maps` and `--bench-switch` end with an error that says the window "needs
  the window on screen" when it gives no frame to draw into for 5 s, or macOS says it is hidden or covered for 5 s
  (from launch until it first shows it, too); `--bench-frames` and `--bench-maps` end at once when macOS hides the window
  while they measure. `--bench-switch` with an empty list (no data, or a filter matching none) is an error as soon as
  the list arrives. `bench/startup.py` reads that error as it read its 120 s timeout (`timed_out`).
- **Why:** a hidden window's drawables come from the window server about once a second, so a bench either never ended
  (`--bench-frames`: 600 frames at 1 Hz) or recorded the wait as a frame (`--bench-maps`: a 1,004 ms frame), and the
  switch bench waited for a list it would never have (the bench-switch fix's follow-ups, 2026-10-26).
- **Evidence** (screen locked, so every window hidden; watchdog caps 40 s, 5 GB): the new binary exits 1 after 5.1–5.5 s
  for `--bench-frames 200`, `--bench-maps de_mirage,de_cache` and `--bench-switch 20`, and after 0.11 s for
  `--bench-switch 20` on an empty data folder; main's binary ran `--bench-frames` and `--bench-maps` until killed at
  15 s. Not run tonight: the same benches with a window on screen (the screen stayed locked).

## S28 · The demo reader: awpy into the cache, one file per demo

- **Decision:** `crates/source-demo` reads a CS2 `.dem` with awpy 3.1 and writes one cs2-throws 2.0 file per demo into
  the cache (`throws/<sha256>.sqlite` in the platform's cache folder), which the file adapter then reads. It is a port
  of show-me-the-nades' `extract.rs` and `tracks.rs` with only the facts kept (no kills, damage, physics or labels): one
  filtered entity pass for projectiles (`m_vInitialPosition`, `m_vInitialVelocity`, `m_hThrower`, `m_bIsIncGrenade`),
  the thrower's pawn at the projectile's first tick (origin, eye angles, velocity, ground, duck, walking, place, and the
  last origin on the ground as the take-off point), the flight every 2 ticks while it moves, the smoke's voxel log, the
  inferno's flames, team names and samples every 32 ticks; then awpy's rounds, bomb and blind events, smoke and fire
  windows and detonate events. Fires are matched to their molotov by place and time (within 250 units, starting at
  most 32 ticks after the projectile went). The writer is the file adapter's own `SCHEMA` (a test keeps it equal to §3
  and `tools/cs2_throws.py`). Ids are §3's recommendation; `played_at` is the `.dem` file's modification time, which
  archive tools keep. `meta.producer` names the reader's revision, and a cached file from another revision is parsed
  again; the same revision never parses a demo twice (its SHA-256 names the file).
- **The app:** `--data` takes demos and folders of them (`nades_config::import_demos`, before the source opens);
  dropping a demo, a cs2-throws file or a folder onto the window imports it on a thread of its own
  (`crates/sandbox/src/imports.rs`), shows "Reading x.dem… 45%" in the right panel and adds the file to the open source
  (`FileSource::add`), whose revision change makes the window read its lists again at once.
- **Evidence** (`.runs/demo-parity-20261026-2310`): the two ESL Pro League S24 archives from `~/.cache/nades/hltv`,
  unpacked into a temp folder (the archives' SHA-256 unchanged after), six demos. The reference is show-me-the-nades main
  `87e338a` in a temp clone, ingesting the archives into a throwaway database and exporting it.
  - **Row for row, keys resolved to values:** demos 6, rounds 130, throws 2,709 (every column, flights byte for byte),
    smoke voxel logs 811, flames 9,954, blinds 1,481, player samples 194,981: all present on both sides, equal except
    two columns the reference never stores. Blinds' positions: ours are awpy's `victim_x/y/z` (1,378), null for the
    103 victims on no side (spectators, whom awpy puts at the world's origin); they lie a median 11 units (at most 74)
    from the victim's own sample within 16 ticks. Samples' duck amount: ours is `m_flDuckAmount` (0 in 87%, 1 in 8%).
  - `nades-sandbox check`: no problems on each file. The Result view of a Cache smoke rendered with `--data <the .dem>`
    is the same image as from the reference export (`--render --throw … --view result`; repeated renders of one input
    differ in 11 of 2.2 M bytes, GPU noise).
  - **Cost:** 3.6–5.2 s a demo (six in 25.5 s, one at a time, load average ≈13), 668 MB peak; a demo already in the
    cache 0.5 s (its SHA-256). 3.4–4.0 MB a file. Two imports from scratch give the same bytes.
- **Not checked:** dragging a demo onto the window by hand (the screen was locked; `imports.rs`'s test drives the same
  path without a window). Demos other than HLTV's pro matches (Premier, FACEIT) are untested.

## S29 · The geometry export, made by the packer

- **Decision:** `nades-pack <map>` makes the map's geometry export itself (`crates/packer/src/export.rs`), step for
  step as show-me-the-nades' `export_map.py` made it, and `nades-pack setup <map>` fetches a map's files
  (`setup.rs`). What remains of show-me-the-nades in a pack's inputs is nothing; three public tools remain (Source 2
  Viewer's CLI, Bun for glTF-Transform 4.5.1, DepotDownloader).
  - **Stage:** a folder of links: `gameinfo.gi` (a copy), the maps' VPKs, `pak01_dir.vpk` with the archives the game
    folder holds, `game/core`'s files, and no `shaders_vulkan_*` (core's or csgo's). The exports were made before the
    shader directory reached the depot (2026-10-25 19:14, after the last export at 14:54, for `cs2_effects.py`); with
    the directory and not its archives the CLI fails on maps whose materials ask a shader (Nuke: no glTF at all).
  - **Export:** `export_map.py`'s arguments (`-d --gltf_export_format gltf --gltf_export_materials
    --gltf_textures_adapt --gltf_export_extras --game … --threads 8`). The CLI exits 2 on its side export of the
    physics mesh, which wants the shaders; the map's glTF is what is read.
  - **Layers:** `layer_textures` ported line for line, with its Pillow resizes (`resample.rs`: box and bilinear beside
    the Lanczos of S26, and Pillow 13's pass order: vertical first when the height shrinks by more than twice what the
    width does; without it 4 of 7 maps' averages differed in the 4th place), SHA-1 names and the glTF edited with its
    key order kept (`ojson.rs`), since glTF-Transform keeps `extras` as they come.
  - **Compress:** `bunx --bun @gltf-transform/cli@4.5.1 optimize … --texture-compress webp --texture-size 1024`, then
    `meshopt --quantize-texcoord 14 --quantize-generic 16`.
  - **Setup:** DepotDownloader, anonymous, app 730, depot 2347770, `-manifest` pinned to the one the game folder holds
    (the current one, 67499503218971311, at the time), so fetched files never mix builds. With `pak01` mounted, the CLI
    passes over a file whose archive is missing in silence (de_mirage without `pak01_013`: 620 files written of 626,
    no message), so setup exports without it, as `export_map.py` did, fetches the archives holding what the CLI could
    not load, unpacks those files into its stage and repeats (at most 8 rounds); then the layer textures', the sky's,
    the post-processing's and the effects' archives.
- **Rejected for now:** reading the meshes from the VPKs directly. Source 2 Viewer's export is deterministic (the same
  glTF and bin, byte for byte, as export_map.py's of the day before) and takes 0.7–7 s a map; a reader of CS2's
  meshes, materials and world nodes would have to reproduce glTF-Transform's welding, instancing, joining and
  quantization to keep the packs the same.
- **Evidence** (2026-10-26):
  - All 7 pool maps: `<map>.glb` and `<map>.skybox.glb` byte for byte `export_map.py`'s, and the packs byte for byte
    the installed ones (`cmp`). A pack takes 14 s (Mirage) to 3.4 min (Cache: 1,015 materials, the layer step's
    decompiles and resizes), most of it the layer step and glTF-Transform.
  - de_vertigo, never exported before: `nades-pack setup de_vertigo` fetched its VPK, its 3D skybox prefab
    (`prefabs/de_vertigo/skybox2`) and one `pak01` archive (102) in 42 s, export rounds 189 → 407 → 33 → 0 files the
    CLI could not load; `nades-pack de_vertigo` built a 450 MB pack in 14 s with nothing missing (179 base colours by
    name, 170 material textures from the game, sky, post-processing, 69 probe volumes, collider of 66,048 triangles),
    and it renders offscreen (`--render` from both spawns).
  - `bench/realism.py --note "geometry export made by nades-pack (U3b)"` on the rebuilt packs: headline 5.3 / 10.3 /
    6.2, as before; 5 of 7 renders byte for byte the last run's (`.runs/realism-20261026-232937`).
||||||| dd73944
||||||| b5eebce

## S30 · M5, the replay: tracks 16 a second, every effect at its own time

- **Decision:** a round replays from cs2-throws 2.1's optional `player_tracks`: one row per player and round, the
  points while alive as a blob (i32 tick, f32 x, y, z, pitch, yaw), and the tick they died. The demo reader writes them
  16 a second (every 4 ticks); a file without them, or a player without one, replays from the samples (two a second).
  Between points a player moves in a straight line and turns the short way round; points further apart than 96 ticks
  are not joined; a dead player lies where they last stood (`nades_model::replay`). Each throw keeps its stage's own
  clock, seconds after it went off (`Stage::detonate_tick`), so a moment is every stage still showing at its own time:
  the grenade while it flies, its burst, its fire, its smoke.
- **Why 16 a second** (`replay_measure` on two demos, every player at every tick of their live rounds: 937 k and
  1.01 M points, no tick missing): linear interpolation's error against every tick, and the bytes per demo.
  | every | position p99 / max | view p99 / max | rows | blobs |
  |---|---|---|---:|---:|
  | 32 ticks (the samples) | 24.6–25.4 / 61–72 units | 54–57° / 180° | 1.7–1.9 MB | 1.2–1.5 MB |
  | 16 | 9.4–10.3 / 31–32 | 29–31° / 180° | 3.4–3.6 | 2.8–2.9 |
  | 8 | 3.2–3.9 / 18–20 | 11–12° / 41–55° | 6.7–7.3 | 3.8–4.0 |
  | **4** | **0.9–1.3 / 13** | **3.4–3.7° / 19–24°** | 13.4–14.5 | **6.0–6.5** |
  | 2 | 0.2 / 9–13 | 0.9–1.0° / 8–10° | 26.7–28.9 | 10.8–11.6 |
  The samples alone swing a view line up to 180° between points; at 4 ticks the worst position is 13 units and the
  99th percentile view 3.7°. A blob per player and round is half the size of rows. Written with the tick per point:
  7.6 MB a demo (45.6 MB for six), files of 10–15 MB where they were 3.5.
- **Drawing it:** the throw layer's `set_replay` draws a moment: each player as a body, a head and a white line where
  they look, in their side's colour (T gold, CT blue), again faint where walls hide them, and dark on the floor when
  dead; every grenade in flight; every burst; every fire's ground and sprites, an incendiary's with its own flipbooks
  through a second bind group. The composite draws several smokes: each cloud has its own volume and values, one pass
  each, farthest first, through two targets of the frame's size; a single cloud (every lineup view) takes the old path.
  The brightest burst or fire lights the map.
- **The window:** **Replay** in the top bar: a demo, its rounds, the round's throws (one jumps there, its *view* opens
  that throw's lineup view, not its lineup's example); play, pause, scrub, ¼–4×; the free camera starts over the living
  players and the fly keys take it; a player's eyes or a camera behind them. The round is read on a thread of its own
  (its smokes lit against the collider).
- **Evidence** (`.runs/replay-20261026-234609`, the ESL Pro League S24 demos read by the demo reader):
  - `bench/replay_check.py`: 11 moments on de_cache, de_inferno, de_mirage and de_dust2, from above, slanted and
    behind a player, each rendered four times (everything, the players, the throws, the bare map). Every living player
    in view drew pixels where their track puts them (72 of 72) and changed the picture toward their side's colour
    (72 of 72); every dead player in view shows (4 of 4). Of the 45 live smokes, fires and grenades in flight in view,
    21 drew at their point; the rest are behind walls or roofs, a grenade a pixel wide, or a smoke a second old (the
    pictures show which). The same run on show-me-the-nades' 2.0 export (players from the samples): 74 of 74
    (`.runs/replay-20261026-235125`).
  - Frames (`--bench-replay 600`, de_cache round 16 from 5 s, 1444×1420, each finished on the GPU): median 4.46 ms
    from above, 3.94 behind a player, 3.89 through their eyes; p95 4.24–5.18, worst 5.3–7.6; the moment's set-up on the
    CPU 0.50–0.58 ms (load 7.8).
  - Nothing else changed: the bare map's frame 3.45 ms on this build and on U2's (`--bench-offscreen 300`, alternated);
    three lineup views (a smoke, an incendiary, a flash) rendered by both builds are the same image (the smoke's
    differs in 11 of 2.2 M bytes, as two runs of one build do). The first frame's path gains nothing: the new state is
    empty until a replay opens.
  - The window's flow without a window: `a_round_is_replayed_followed_and_left_for_a_throws_lineup_view` opens the
    replay, reads a round, plays it at half speed, follows a player's eyes, sees him dead, and opens a throw's lineup
    view.
- **Not checked:** the replay in the window by hand (the screen was locked overnight): the shell's panels, the fly
  camera taking over, the windowed frame time. Overlapping smokes are composited in turn, not in one march, so where two
  clouds interpenetrate the nearer simply covers the farther.

## S31 · The grenade simulator: recorded data leaves the app, the scene file is its one port

- **Decision (2026-10-27, the user's):** nades-sandbox is a generic CS2 map and grenade simulator (docs/simulator.md).
  Map selection and placing throws stay; the lineup library and its filters, the data adapters (`crates/source-file`,
  `crates/source-demo`, `check`, `tools/cs2_throws.py`, `--data`, `[data]`), the replay (M5), the viewpoints and
  callouts from recorded players, `crates/model`'s data modules, the MCP tools about recorded throws (`lineups_list`, the
  video of a recorded throw) and the benches comparing recorded throws with show-me-the-nades' web view (`cameras.py`,
  `effects.py`, `tag_parity`, `replay_check.py`) leave. They belong to other applications. S24, S25, S28 and S30 and
  docs/standalone-api.md stay as history.
- **The scene file** (`nades_control::scene`, `"format": "nades-sandbox-scene"`, version 1) is the one generic port: a
  map and its throws (feet, pitch, yaw, crouch, movement, click, start, an optional label). The app saves and opens it,
  the MCP tools read and write it, offscreen runs and videos take it, and another application can write one to show its
  throws here. It lives in `nades-control`, not in the physics crate, so its JSON names are its own (snake case,
  defaults for everything but the grenade, spot and angles) whatever the physics' types become; the app maps them.
- **A throw is simulated once per spot, angles and technique** (`sim::key`: everything but the start and the label),
  per map, for the session: `nades_physics::release` then `fly` against the pack's collider, then
  `nades_effects::smoke_grid` → `nades_scene::smoke::fill_cloud` → the lit volume, or `fire_flames` →
  `nades_scene::fire::build_fire`, into a `nades_scene::stage::Stage` built from the simulated flight
  (`stage::Simulated`; the recorded facts' `build_stage` went with the model's facts). The scene's clock places each:
  the grenade leaves the hand at `start + release.t`, goes off at `start + detonation.t`, and its stage's own time is
  seconds after that, as the replay's were. Simulations run on the rayon pool, each waiting for the collider, after the
  first frame; the throw tool's preview arc runs `release` and `fly` alone on the window's thread when the aim changes.
- **Drawing many throws:** the throw layer keeps the replay's way of drawing a moment of several stages
  (`ThrowLayer::set_moment`: grenades in flight, bursts, molotovs' and incendiaries' sprites through their own bind
  groups) and builds the arcs separately (`set_arcs`: the selected throw's and the aimed one's strong, the others faint,
  each with a faint copy where walls hide it). The composite draws every smoke through the replay's per-cloud passes;
  the single-cloud path went. The strongest light of the moment lights the map.
- **Views:** free (the fly camera, which the throw tool throws from: the feet are the eye less 64, or 46 crouched); the
  thrower's eye at release; following the grenade (80 units behind where it was a third of a second ago, looking where
  it goes, then over what it left); an orbit opening on the result shot (`Stage::result_camera` with no recorded
  viewers: a standing eye on the floor that sees the effect, else an overview). Clicking a spot (`sim::pick`, a ray
  through the cursor against the collider, then the floor under the hit) stands the camera there.
- **Evidence:** the first frame is unchanged (de_cache on screen 139.3 ms against 139.0 for c807555, medians of 7
  alternated launches, load ≈18): the scene is parsed with the state, and nothing else of the simulator runs before
  the first frame. Offscreen renders of every grenade kind on de_mirage, de_dust2 and de_inferno, the window driven
  over app control through every view with the shell in the capture, and the MCP tools' tests. How right a flight or an
  effect is belongs to S32 (physics) and S33 (effects).


## S32 · The grenade's physics, measured from recorded flights

- **Decision:** `nades-physics` simulates CS2's throw tick by tick at 64 ticks a second, every rule measured from
  recorded throws (show-me-the-nades' 247 demos, 116 k throws, through `nades export --cs2-throws`; never committed).
  The bench is `cargo run --release -p nades-physics --example flight_check -- --throws <file>`; it replays each
  recorded release through the map's collider and reports the landing error, the detonation time error, why each
  flight that lands off parts from the game's, and the release from the recorded setup. `Model::CS2` holds the rules;
  `fly_with` takes another `Model` (the bench's `--set key=value`), `fly` is `fly_with(Model::CS2)`.
- **The release** (`release`): `v0 = forward(throw_pitch(pitch), yaw) · 675 · lerp(0.3, 1, strength) + 1.25 · v_player`,
  let go at the eye (64 standing, 46 crouched) + 16 · forward − 12 · (1 − strength). The networked start
  (`m_vInitialPosition`) is the step before the projectile's first tick: the first point is the start plus one tick's
  move (median 0.012 units over 12 k throws). Walking is 127.4 u/s, running 245 (the recorded maxima). A jump-throw
  lets go 0.107 s after take-off (from 3.4 k running jump-throws), 25.90 units higher standing (3.9 k, p10–p90
  25.50–25.91) and 26.21 crouched, rising at 218.8 (221.9). Error against the recorded release, canonical setups (the
  player's speed within 1 u/s of the movement's, moving along the view): jump-throw p0 0.01 median / 0.10 p90 and v0
  0.01 / 0.26 (1 656 throws); standing 0.66 / 4.44 and 0.00 / 26.8 (4 459: about 3 % throw before the strength settles,
  0.85–0.95); running 0.29 / 3.50 and 1.62 / 7.84; walking 0.23 / 1.95 and 0.86 / 8.38; running jump-throw 0.97 / 1.72
  and 0.73 / 3.52. p0's tail is the eye: its mode is the model's, its median 0.4–0.7 units lower (view bob, crouch transitions).
  A setup's movement carries no speed or direction of its own, so throws at other speeds are not modelled.
- **The flight** (`fly`): gravity 320 (sv_gravity 800 × 0.4), applied half before and half after the move. The grenade
  is a box ±2 units: it rests 2.03 above the collider's floor (median of 2.8 k smokes and decoys over 7 maps, the
  0.03 being Source's 1/32 skin), and the collider being rays, the box is swept as its centre (stopped at the plane's
  support distance) and its eight corners. A bounce reflects the velocity and keeps 0.45 of it (the mode of 11 k
  floor bounces' kept speed; 0.43 and 0.47 are both worse on every grenade), then **goes on for the rest of the tick**
  at the new velocity, walls too: 8 ticks after the first bounce the median error drops from 3.6–4.8 units (CS:GO's
  rule, a wall ending the tick) to 0.15–0.53. A floor bounce (normal z > 0.7) slower than 20 u/s stops it. The
  collider gives distances only; a surface's normal is the plane through the hit and two rays beside it, checked by a
  third. Players are not in the collider.
- **Going off:** a flash before tick 105's move (where tick 104 left it: 100 % of 6.4 k on the tick, median 0.0 units
  off), an HE after it (100 %). A molotov or incendiary bursts when it touches a surface with normal z ≥ cos 30°
  (`weapon_molotov_maxdetonateslope`; 0.7–0.93 are within noise), reported where that tick began (0.0 units in the
  data), or in the air before tick 130's move; 78–80 % on the game's tick, 90 % within one. A smoke or decoy goes off
  on its third still tick: on the smokes that come to rest within a unit of the game's, the median time error is 0
  ticks (p10/p90 −3/+3). Detonation `t` is the event's tick; the path's last point is the detonation.
- **Landing error** from the recorded release through the pack's collider, 1 000 throws per grenade and map (7 maps;
  every decoy):
  | grenade | n | median | p90 | ≤ 32 units |
  |---|---:|---:|---:|---:|
  | flash | 6 381 | 0.0 | 25.7 | 91 % |
  | HE | 5 787 | 7.0 | 61.1 | 85 % |
  | molotov | 5 311 | 0.7 | 106.0 | 81 % |
  | incendiary | 5 554 | 0.6 | 63.0 | 84 % |
  | smoke | 6 224 | 18.8 | 223.6 | 57 % |
  | decoy | 138 | 18.2 | 306.8 | 57 % |
  Free flight is exact (every networked point of the fixture's flights within 0.1 unit, positions being networked to
  1/32).
  Dust II and Mirage are the best maps (flash 95–97 % within 32, HE 93 %), Nuke and Cache the worst (flash 84–87 %).
- **Why the rest land off** (where the flight first parts from the game's by 8 units; counts for flash / HE / fires /
  smoke): **a different bounce normal** 366 / 415 / 847 / 1 378: both bounce at the same place but leave differently,
  at an edge, a corner, a stair or a displacement, where the game's box touches what the rays miss or the collision
  mesh is not the game's hull (Mirage's stairs have a ramp in the collider that the game's grenade passes through, as
  it does player clips); **rolling** 61 / 125 / 542 / 662: small hops and slides drifting apart, since every bounce
  multiplies an error of a fraction of a unit; **a surface the collider lacks** 123 / 224 / 387 / 371;
  **a softer surface** 6 / 17 / 9 / 181 (the game kept under 0.36 of the speed: 5 % of Mirage's floor bounces keep
  0.27, a material's own elasticity the collider does not carry); **a player** 10 / 56 / 77 / 60 (the game's turn
  beside a living player, from the samples two a second); **an extra surface** 20 / 23 / 31 / 22. A smoke's 2–6 s
  of bouncing and rolling make it the most sensitive; flashes, which rarely touch anything before 1.64 s, the least.
- **CI:** `crates/physics/tests/fixture.json` keeps 146 recorded throws (derived numbers only: release, the networked
  flight until it first turns every 8 ticks, the detonation, the setup, and this model's errors on them).
  `tests/recorded.rs` checks free flight, the fuses and airbursts (24 throws on the game's tick, within 0.1 unit), the
  release from 51 setups, and, where the packs are, every landing within its recorded error (skipped without them).
- **Not done:** surface materials (the collider has none), players as obstacles, the game's own hull against the
  collision mesh's edges, and subtick releases (the recorded start already carries them).


## S33 · The simulated smoke and fire, learned from recorded ones

- **Decision:** `crates/effects` makes what a grenade leaves from the map's collider alone, so a placed throw's effect
  respects walls. `smoke_grid` builds what the game's voxel log would have said: the solid voxels, the bricks sent
  over time, the emitters and the smoke's length. `fill_cloud` grows the cloud from those, as it does from a recorded
  log. `fire_flames` and `fire_flames_of(kind, …)` grow the flames. Every number was measured against recorded smokes
  and fires: show-me-the-nades' 247 demos, exported to a local cs2-throws file, with the packs' colliders.
- **The smoke**:
  - **Solid voxels.** A voxel is solid where a collider surface passes through it, found with 8×8 rays per voxel
    face along each axis (`voxels::surface`). Against the log's own masks this scores IoU 0.95–0.97 per map, at 99%
    precision. Thickening the voxels by 2–8 units only loses precision, so the game tests the plain voxel.
    - Most misses touch a found surface: geometry the game has and awpy's mesh lacks.
    - Inferno's 3.6% extra is props the smoke ignores.
    - The recorded sends combined with these solids give cloud IoU 0.98, so the solids are not what the score loses.
  - **The log's shape.**
    - The emitters: 40–44, all in frame 0, level 5 (some level 0), never in solid geometry.
    - They sit on a 40-unit lattice over the floor around the grenade, in two layers 40 units apart with a cluster
      above. Near walls they spill through openings, like a sample of the early cloud.
    - Frame 0 sends 31–47 bricks, about those within two voxels of an emitter. More bricks trickle out until about
      frame 200.
    - The smoke runs 202 frames and fades from frame 174.
    - Two smokes that went off within a unit of each other give the same cloud: IoU 0.92–0.99 per map. The game is
      deterministic, and that is the ceiling.
  - **The model.**
    - A Dijkstra flood of open voxels from the grenade's voxel, over 26 neighbours. A step up costs 1.75 and a step down
      0.75 against 1 sideways, so the cloud hugs the floor and runs down drops.
    - The emitters are the first 44 flood voxels on the 40-unit lattice through the grenade.
    - A brick is sent once the flood comes within a voxel of it, until 78 bricks are sent.
    - Time: the flood holds 1800 − 1350·e^(−f/15) voxels at frame f.
    - These were found by grid and random search (the measure below), on 20–30 smokes per map.
  - **Scores** (`examples/effects_check.rs`, 120 smokes a map, logs that ran their course):

    | map | IoU whole smoke | 0.5 s | 1 s | 2 s | 4 s | 12 s | solid voxels | twins (ceiling) |
    |---|---:|---:|---:|---:|---:|---:|---:|---:|
    | de_ancient | 0.799 | 0.718 | 0.754 | 0.749 | 0.767 | 0.784 | 0.972 | 0.942 |
    | de_anubis | 0.783 | 0.721 | 0.750 | 0.724 | 0.748 | 0.766 | 0.969 | 0.986 |
    | de_cache | 0.774 | 0.687 | 0.763 | 0.774 | 0.791 | 0.790 | 0.952 | 0.967 |
    | de_dust2 | 0.772 | 0.698 | 0.742 | 0.726 | 0.744 | 0.757 | 0.966 | 0.967 |
    | de_inferno | 0.788 | 0.730 | 0.745 | 0.722 | 0.743 | 0.767 | 0.946 | 0.971 |
    | de_mirage | 0.744 | 0.729 | 0.744 | 0.702 | 0.720 | 0.732 | 0.970 | 0.915 |
    | de_nuke | 0.779 | 0.729 | 0.782 | 0.758 | 0.771 | 0.785 | 0.971 | 0.987 |
  - **What still differs:** which bricks the server sends, and that alone. The game's rule is deterministic but not
    recovered.
    - Neither flood distance nor horizontal distance separates sent from unsent bricks sharply. At a given distance,
      the share sent falls gradually from 100% to 0% over 4–6 voxels.
    - The recorded clouds run further along corridors and floors than ours and rise less. Ours spill over ledges a
      little more.
    - Brick quantization makes each wrong brick cost 64 voxels.
    - The recorded emitters lift the score by 0.04, so the early spread is part of what is missing.
  - **Rejected:**
    - A flood capped by a voxel volume or by a distance: 0.72–0.75.
    - A 6-neighbour flood.
    - A geometric rule for frame 0's bricks: no effect.
    - A fixed emitter layout, moved off walls: 0.75.
    - Each emitter spreading its level in steps: 0.65–0.75.
- **The fire** (CS2's inferno; 16 flames in 94% of fires):

  | | molotov | incendiary |
  |---|---|---|
  | farthest flame from the first (exactly) | 150 | 110 |
  | a flame from its nearest earlier one | 44–75, median 58 | 28–54, median 38 |
  | nearest neighbour, median | 52 | 35 |
  | when they catch (median by slot) | 0 … 1.53 s, about 0.1 s apart | 0 … 0.23 s |
  | all go out at | 7.0 s | 5.48 s |
  | step up / down to a child (99%) | +40 / −52 | +18 / −32 |

  - The first flame lies on the floor under the detonation (median 2 units below; a burst in the air falls up to
    about 120).
  - The fire leans along the grenade's travel: the flames' centroid sits on the forward side in 70% of fires, but only
    about 35 units off.
  - **The model** (`fire.rs`) grows a tree of flames on the collider:
    - Each flame in turn, oldest first, tries a child: a hashed direction, 0.6–1 of a step (80 or 60 units) away.
    - A child is kept when it stays within the range, is at least 46 or 34 units from every flame, and has a floor
      within 40 units up and 56 down. The way must be open at the parent's waist, or at the child's going upstairs.
      Walls and drops stop it.
    - Flames catch on the recorded median schedule and all go out together.
    - The draws are hashed from the detonation point, so a scrubbed scene shows the same fire.
    - The forward lean is left out: the contract carries no velocity.
  - **Scores:** of the floor the recorded flames cover (40-unit discs), the share ours cover, and the reverse:

    | map | molotov rec / sim | at 1 s | incendiary rec / sim | twins molotov / incendiary |
    |---|---|---|---|---|
    | de_ancient | 0.761 / 0.757 | 0.664 / 0.603 | 0.802 / 0.738 | 0.770 / 0.838 |
    | de_anubis | 0.735 / 0.734 | 0.641 / 0.659 | 0.782 / 0.726 | 0.746 / 0.851 |
    | de_cache | 0.741 / 0.706 | 0.641 / 0.579 | 0.732 / 0.682 | 0.787 / 0.782 |
    | de_dust2 | 0.767 / 0.769 | 0.664 / 0.658 | 0.814 / 0.802 | 0.808 / 0.848 |
    | de_inferno | 0.747 / 0.760 | 0.643 / 0.666 | 0.789 / 0.751 | 0.786 / 0.772 |
    | de_mirage | 0.748 / 0.773 | 0.688 / 0.688 | 0.800 / 0.758 | 0.768 / 0.799 |
    | de_nuke | 0.719 / 0.733 | 0.630 / 0.633 | 0.796 / 0.713 | 0.711 / 0.879 |

    Molotovs are at the ceiling: two recorded fires from the same spot overlap no more, because the game draws its
    directions at random. Incendiaries are about 0.05 below it.
- **Checks:**
  - `cargo run --release -p nades-effects --example effects_check -- <export> [--per-map N] [--twins]` prints the
    tables. The export comes from show-me-the-nades' `nades export --cs2-throws` and is never committed.
  - `tests/fixture.rs` holds the scores in CI on `fixtures/effects.json` (62 KB, derived numbers only): one smoke and
    two fires per map, each with the voxelized map around it, the recorded cloud or flames, and its score. Fires run
    on a collider of those voxels there.
  - The unit tests cover rooms, walls, a ledge and stairs.
  - Offscreen renders of eight smokes and eight fires on Dust II, Inferno and Mirage, recorded beside simulated
    through the scene's renderer, look alike. One Inferno smoke runs further down an alley in ours.
- **Contract:** `fire_flames(detonation, normal, collider)` stays, for the molotov. `fire_flames_of(kind, …)` is
  added, because an incendiary's fire is smaller and shorter. `normal` is unused: the fire starts on the floor under
  the detonation, whatever the grenade hit.
- **The cube on Mirage's stairs** (2026-10-27): a simulated smoke on the T-side stairs drew as a cube 220 units tall
  in the app. The report: "recorded smokes in open areas are rounded domes".
  - **What the recorded clouds are.**
    - Rebuilt by `fill_cloud`, recorded clouds in the open are flat-topped: about 7–8 voxels tall out to 8 voxels from
      the grenade, then a shoulder to about 12.
    - Their dome in the view is the renderer's density falling off near open air, and simulated clouds get the same.
    - Recorded, old and rounded simulated smokes at three open spots (Mirage mid, Nuke, Cache) look alike from the
      recorded result camera.
    - The nearest recorded smoke to the stairs, 400 units away in the same walled street, rebuilds into the same block
      as ours: 1771 voxels against our 1795, the same footprint and taller. A walled street fills that way in the log.
    - Rounding every top edge (an extra vertical radius of 4–6) costs open-area smokes the most (IoU 0.764 → 0.731,
      40 a map). Recorded clouds' rims really are square, so the cube's sides follow the data.
  - **What changed:** `Model.round`, 3 voxels.
    - Where the cloud's outline is an unsent brick's face in open air (not a wall or a floor), a voxel near two or three
      such faces at once is no longer sent, outside a ball of that radius.
    - The kept voxels' neighbours stay sent, so `fill_cloud`'s front leaves exactly the kept voxels.
    - It takes the square corners off: 36 of 2144 voxels at the stairs. A larger radius rounds whole edges but costs
      0.02 IoU at 4 voxels and 0.05 at 6.
  - **Scores** (120 a map, against the table above): whole smoke −0.001 to −0.003 per map; at 2, 4 and 12 s
    +0.002 to +0.006; solid voxels and fires unchanged.

    | map | IoU whole smoke | 0.5 s | 1 s | 2 s | 4 s | 12 s |
    |---|---:|---:|---:|---:|---:|---:|
    | de_ancient | 0.797 | 0.718 | 0.754 | 0.753 | 0.771 | 0.787 |
    | de_anubis | 0.781 | 0.721 | 0.750 | 0.730 | 0.753 | 0.769 |
    | de_cache | 0.771 | 0.687 | 0.763 | 0.775 | 0.791 | 0.790 |
    | de_dust2 | 0.770 | 0.698 | 0.742 | 0.731 | 0.748 | 0.760 |
    | de_inferno | 0.786 | 0.730 | 0.746 | 0.728 | 0.749 | 0.769 |
    | de_mirage | 0.743 | 0.729 | 0.744 | 0.706 | 0.724 | 0.735 |
    | de_nuke | 0.777 | 0.729 | 0.782 | 0.762 | 0.774 | 0.785 |
  - **Rejected:**
    - Clouds made only of the flood's first voxels: IoU 0.70–0.72.
    - A dome limit on the flood cost, a step up costing 2.2–3.5: −0.005 to −0.2 for little visible change.
  - **Checks:** the stairs site is in the fixture (`shapes`); `tests/fixture.rs` holds its counts, rounded under square.
    A unit test checks that an open floor's cloud loses only rim voxels and keeps its top's middle.

## S34 · MCP-first: the person talks to an agent, the window is the 3D view

- **Decision (2026-10-27, the user's):** the UI is not the product. The window shows only the 3D view (`--ui` or F1
  shows the developer shell); map choice, throws, views, cameras, time and renders go through `nades-mcp`, and the tool
  descriptions and the server's instructions are written so that an agent can do a person's request from their words.
- **Throws as people give them:** `nades_control::scene::ThrowInput` takes a throw's spot as CS2's console string
  (`setpos x y z; setang pitch yaw roll`, either order, `_exact` forms, roll ignored; `parse_console`) or feet/pitch/yaw,
  never both; `SceneInput` is a map and such throws (a scene file reads as one). Every tool that places throws
  (`scene_set`, `throw_add`, `throw_update`) waits for the simulation and returns what each did (`ThrowReport`:
  release and velocity, bounces with normals, the first landing on a floor, the detonation, the flight's length, the
  effect's length and focus, the practice command). `throws_simulate` gets the same without a window or a GPU
  (`nades-sandbox --scene f --report`: the collider and the physics only, about 30 ms a smoke).
- **Shots:** a video's camera is a list of moves (`nades_control::video::ShotMove`, played by `crates/sandbox/src/shot.rs`),
  the scene's clock running with them: follow (until the grenade goes off, then rising over what it left), orbit (a
  horizontal circle of radius and height round the effect's focus, from the camera's bearing, easing in over a second,
  smoothed frame to frame), thrower, hold. The orbit's camera must see the focus, keep 24 units from walls and have open
  sky for 300 units above it: the map's physics leaves out the walls of rooms players never enter, so a line of sight
  alone put the camera inside them, looking out of a window. Failing that it rises up to 480 units, then tries circles
  down to 45% of the radius, never nearer than what the throw left reaches plus 60.
- **The flash bug:** the burst was an additive sprite 260 units across at a flat 3.2, nearly opaque over its inner half:
  close up a flat disk. It is now a white-hot core (exp(−28 r²)) and a faint halo, 60× white for a flash, fading as the
  cube of its quarter second, drawn a quarter of its size nearer the camera. The user's "big flat grey opaque disk" was
  mostly something else: the preview arc's release mark, a 4-unit sphere 16 units in front of the eye, drawn whenever
  the free camera was up (and every arc's, in the thrower's view). The preview is the shell's now, and arcs have no
  release mark.
- **Revisions:** a throw edit reads the scene and writes it back with the view's revision; a simulation finishing
  moves that revision, so an edit whose scene is unchanged is retried (up to five times) rather than refused.
- **Evidence:** acting as the agent over stdio against the real server, mirage-smoke-0002 (`setpos 1296.00 32.00
  -167.97; setang -28.89 -166.00 0`, jump-throw, left) went off at (−970, −587, −286) 6.16 s after release against the
  game's (−1164, −630, −166) at 6.73 s: 232 units (199 across, 120 down), 0.57 s early. The simulated smoke lands first
  at (−1080, −560, −262) 4.56 s in, then rolls down the steps under Sniper's Nest; the game's stopped on it. This is
  S32's smoke tail (p90 224 units). Its MP4 (follow, then 12 s round the smoke at 380/320) is 548 frames, 18.3 s of
  1280×720 H.264. `verify-mcp`: 66 checks, all 21 tools with positive and negative cases.
- **Then, lineups found online (the user's framing):** the person will rarely operate it; the agent renders lineups
  posted online. `lineup_render` takes one lineup in one call: `parse_console` reads the line as posted (no semicolons,
  no roll, `_exact`, quotes, words around it), `Grenade::parse` people's names, `Technique::parse` their words (fields
  override). The default video follows jumpthrow.pro's lineup videos (the coordinator stepped through one in a browser;
  the site is never fetched or scraped here): the spot wide (100°), the aim, the aim point (28°), the throw, the chase,
  the landing, the bloom, a 360° turn, about 2–3 s a phase, cuts only before the chase. The chase and the turn are a port
  of show-me-the-nades' Orbit view (`flight.ts`, its D29): the eye rides the grenade's own path 70 units behind and 12
  above, easing back to 150 over its last 0.6 s, Gaussian-smoothed; the turn's circle is planned at 72 bearings and five
  elevations, clear of the effect's points, smoothed between neighbours, lingering where the effect shows. To its "seen
  through" fallback (which reads face normals the sandbox's collider does not keep) we prefer an open sky above the eye,
  for the rooms the map's physics leaves open. The crosshair is drawn on the frames until the release; flight paths are
  off unless asked. Videos average 4 jittered smoke samples a frame (a still 16) and go to FFmpeg as raw RGB, not PNGs:
  26.5 s of 1920×1080 at 60 fps in 35 s.
- **The grenades' own models:** `nades-pack --effects` exports each world model with Source 2 Viewer's CLI from the local
  `pak01` (as `cs2_effects.py` does for the web view, its D30) and reads the `.glb` itself (`packer/src/grenades.rs`):
  each mesh in its bind pose with its node's transform (rigged for the hand, the pin's and ring's vertices would stretch
  if skinned), glTF's metres and axes turned into Hammer units, the base colour cut to 256 texels. They go in the
  effects pack after the flipbooks; a pack from before reads with none, and a build from before reads the new pack
  (postcard leaves the trailing models unread). The throw layer draws them textured, lit as its other meshes (sun and a
  dim sky, a little sheen), at the flight point with the ported spin; slower than 40 units a second on the ground a
  grenade settles onto its side.

## S35 · A jump-throw's drift: forward held in the air is 30 units a second

- **Decision (2026-10-27):** a throw may carry `speed`, the player's horizontal speed along the view as they let go
  (`nades_physics::Throw::speed`, `SceneThrow`, `ThrowInput`, `LineupInput`, `lineup_render`), serde default `None`.
  None is the movement's own (`movement_speed`): 0 standing and for a jump-throw, 127.4 walking, 245 running, as
  before; a scene file or a throw written before reads unchanged. `Technique::parse` reads "W" or "forward" with a
  jump-throw and no "run" as a jump-throw at 30 ("W + jumpthrow" was a run-jump-throw before); "run jumpthrow" is still
  245. The release model is unchanged: the grenade carries 1.25 of it and the hand 0.107 s of it.
- **What the 30 is:** CS2's `sv_air_max_wishspeed`. A player who jumps from a standstill and holds a direction in the air
  gains speed only up to 30 along it (air acceleration 12 × 250 / 64 ≈ 47 a tick, so it is reached in one tick). The
  recorded airborne throws (a copy of show-me-the-nades' database, its `throws`) fall in four bands by horizontal speed:

  | band | throws | speed | moved take-off → release | off the view |
  |---|---|---|---|---|
  | 0 | 11,343 | 0.00 | 0.00 | — |
  | 30 | 3,902 | 30.00 | median 4.07, p90 6.15 | 0.0° |
  | 31–120 | 2,083 | median 84.8 | 13.96 | |
  | 120+ (running) | 8,358 | median 242.1 | 34.71 | 0.3° |

  The 30 band is exactly 30, exactly along the view, and moved 4.07 units between take-off and release: 30 × 0.135 s,
  so the player stood still, jumped, and held forward (W) from the jump: a habit (or a jump-throw bind that presses
  forward), not a run. The positions sampled every 32 ticks are too coarse to see the key press itself. The 31–120
  band is a tap or a short run before the jump; it is left to `speed` as given.
- **Evidence:** sim-physics' flight bench (`flight_check`, the cs2-throws export, `--per 300`), release error from the
  recorded setup, before → after: the 30 band, which the bench counted as non-canonical jump-throws (n 238 with the
  31–120 band, v0 median 37.50, p90 97.69), is now `Jumpthrow+30`: canonical n 159, v0 median 0.03, p90 0.41 u/s, p0
  median 0.53, p90 1.19 units (the still jump-throw's 0.02/0.11: the first tick's air acceleration is not modelled);
  the 31–120 band left (n 61) is 88.5/120.1. Every other row is unchanged. mirage-smoke-0002 (`setpos 1296.00 32.00
  -167.97; setang -28.89 -166.00 0`, jump-throw, left; the pro moved at (−29.1, −7.3) = 30 along the view) through
  `lineup_render` with `speed: 30`: first lands at (−1170, −583, −166) 4.42 s in, goes off at (−1117, −648, −166) 7.19 s
  after the release, against the game's (−1164, −630, −166) at 6.73 s: 50 units, on the right floor, 0.46 s late
  (S34's still throw: 232 units, on the floor below, 0.57 s early). What is left is the bounce off the wall at
  (−1262, −606) and the roll back.

## S36 · The lineup camera keeps clear of what the map draws

- **Decision (2026-10-27, the coordinator's, after S35's re-render turned through a wall):** the lineup video's camera
  after the release is planned and checked against the **sight** collider (`assets::sight`): every opaque or cut-out
  triangle the pack draws (Blend left out, the 3D skybox too), in Hammer units, 1.29M triangles on Mirage built in
  about 0.12 s. The map's physics (73k triangles) leaves out props, trims, awnings and the walls players never reach,
  so a camera kept clear of it alone still went through what is drawn. Only a scripted shot builds it; the window's
  shots keep the physics.
- **The turn** is one smooth, level circle, all the way round, at the frame's radius and one height: the lowest of six
  (10–42° at the radius) within four bearings of the one from which most of 72 bearings see the effect from a clear
  place. It may pass through buildings: the user, "it's okay to clip through the buildings, we don't need it to
  perfectly always stay in perfect line of sight". A first version searched 72 bearings × 10 heights for clear places
  and the cheapest way round them, else the longest clear arc; it reached zero clipped frames but gave partial arcs
  and climbs, so it was dropped for the circle. Seeing the effect means its middle or two points 70% out to its
  extremes: mirage-smoke-0002's smoke lies under a wooden balcony 96 units over its middle. The turn starts at the
  bearing nearest the chase's end from which the effect shows, reached in a line when one does.
- **The chase** closes in on the grenade round corners until it sees it, keeps to the path where smoothing would cut a
  corner, and nudges off a wall the path runs within 10 units of. **The pull** to the turn is straight, up then across,
  or a cut. **Last**, every pose is pushed off what its near plane (4 units) would meet, eased.
- **Audit:** every frame of the chase and the pull is checked (`Sequence::audit`): `clipped` where a ray from the eye
  to the near plane's middle or a corner meets a drawn triangle; `hidden` where the grenade or the effect is out of
  sight. The renderer prints it, the MCP keeps it in the video's JSON (`camera`) and the `lineup_render` summary says
  it. Before the release the eye is the lineup's own; the turn is let be.
- **Evidence:** mirage-smoke-0002 (S35's, `speed` 30) before: 45 clipped and 227 hidden frames (the turn at 23.5–26.8
  s, the pull at 15.25 s). 126 pro lineups (3 per kind per pool map, from the cs2-throws export) audited without
  rendering: 38,440 frames of chase and pull, 1 clipped (a thin pole between the rays) and 198 hidden (the grenade
  behind something for a few frames, or a pull that has to cut to where the effect shows); 109 of 126 perfect; every
  turn 360°. Planning takes 5–20 ms.
- **Size:** ffmpeg starts once the renderer has said how many frames it will send (`video_plan`); x264 CRF 20 with its
  rate capped to `max_megabytes` (default 25) over the clip's length, 8% kept for the container, at least 500 kbit/s.
  S35's 27.5 s 1080p60 smoke was 32.5 MB at x264's default CRF 23 with no cap; it is 19.8 MB now.


## S37 · Smokes the game's size: the cloud stops at its shell

- **Decision (2026-10-27, after the user's "smokes are way too big, make them match the size that cs2 uses"):**
  `fill_cloud` (crates/scene) no longer fills every open voxel of the bricks the server sent. The server sends a brick
  when its cloud comes within a voxel of it, so the sent bricks are the cloud's shell, not the cloud. The cloud is
  now the spread from the emitters, as before, cut after the last frame at which the bricks within a voxel of it
  (its 26 neighbours) best match the bricks sent (IoU, shell reaching unsent bricks counting against it). It is cut
  only between frames, so it grows evenly. Recorded logs and simulated grids go through the same function.
- **Evidence:** 5stack's demo-parser rebuilds the same log the same way (its PR #13, read for its description, not
  its AGPL code): a flood from the source points, stopped at a per-smoke budget, fitted so the cloud's one-voxel shell
  matches the bricks, of 600–1,100 voxels. `examples/smoke_size.rs` (40 smokes a map, the cs2-throws export):

  | | voxels (median by map) | 90% within (horizontal) | height |
  |---|---|---|---|
  | recorded, before | 1,705–2,147 | 228–237 | 140–200 |
  | recorded, now | 846–1,004 | 148–158 | 140–160 |
  | simulated, now | 874–1,074 | 153–177 | 120–160 |

  About 950 voxels of 20 units is 7.6 M cubic units, a ball of 122 units' radius; CS:GO's smoke was 144. The same
  Inferno smoke rendered before and after fills the alley before and half of it now. The Mirage stairs smoke (the
  fixture's shape) is 1,151 voxels, from 2,108.
- **Subtracted:** S33's open-air rounding (`Model::round`, `round_edges`). It took the brick box's corners off a cloud
  that filled the bricks; a cloud cut at its shell never reaches them, and the rounding removed nothing.
- **Costs:** the simulated cloud against the recorded one, whole smoke, is now IoU 0.66–0.69 a map (S33's 0.74–0.80
  was against the bigger rebuild). The sim was tuned to the old clouds; it is a little wider than the recorded ones
  (90% within 153–177 against 148–158). The cloud is full within about half a second, the bricks the server
  trickles out later no longer feeding it (show-me-the-nades' D16 rejected filling them for the same reason: they
  are the cloud's late creep, not its bloom).
- **Open:** retune the simulation (volume, bricks, step costs) against the new clouds; show-me-the-nades' web
  rebuild (its D16 `smokeCloud`) fills the bricks the old way and draws its smokes too big as well.

## S38 · A video's render time, stage by stage

- **Decision (2026-10-28, after the user's "do we have the correct performance profiling and telemetry around this
  to understand exactly why?"):** every video job reports `timings` in `video_status` and the JSON beside its MP4
  (`nades_control::video::VideoTimings`). The renderer times its setup (the map staged, the sight collider, the
  shot planned, the camera audited) and each frame's stages — the camera, recording and submitting the draws, the
  wait until the frame is readable on the CPU, the conversion to RGB, the stills, the write into the encoder's
  pipe — and sends them as one `video_timings` line on stderr; the MCP adds the wall clock (startup to the plan,
  the frames, the encoder's tail, the total). Each frame stage is a total, median, p95 and max in milliseconds.
- **Evidence:** the Anubis Street → Connector smoke, `lineup_render` at 1920×1080, 60 fps, 1,638 frames, five runs
  through nades-mcp (load average 10–20 throughout, so absolute times are high; the shares held in every run):

  | stage | median per frame | whole clip (median run) | share |
  |---|---|---|---|
  | convert: mapped rows to packed RGB (CPU) | 10.3 ms | 17.1 s | 46% |
  | wait: submission to the frame readable (GPU and copy) | 6.6 ms | 10.5 s | 28% |
  | write: blocked on the encoder's pipe | 3.3 ms | 5.9 s | 16% |
  | record: draws recorded and submitted | 1.0 ms | 2.6 s | 7% |
  | stills: five PNGs | — | 1.3 s | 3% |
  | startup to the plan / encoder's tail | | 0.5 s / 0.2 s | 2% |
  | **total** | | **38.2 s** | |

  The stages sum to the measured frame time within 1% (37.37 of 37.45 s). Without an encoder (output discarded,
  load 4–6) a frame is 15 ms: convert 9.1, wait 3.7, record 0.7. The renderer's setup is 0.45 s, 0.28 s of it the
  sight collider.
- **Not done: GPU timestamp queries.** The device has `TIMESTAMP_QUERY`, but on Metal (Apple M5 Max, wgpu 30) an
  empty compute pass's begin stamp reads 0, an end stamp repeats the previous frame's, and a span read 17 ms when the
  CPU's whole submit-to-readable window was 4.4 ms (wgpu reports a 1 ns period; the stamps look uncalibrated). Numbers
  that look exact and are not would mislead, so there is no GPU field: `wait` bounds the GPU's time from above.
- **What it says:** the GPU is not the bottleneck. Nearly half the time is a byte-at-a-time iterator turning
  8 MB of BGRA rows into RGB; a quarter is waiting on a GPU that idles while the CPU converts and writes (nothing is
  pipelined); a sixth is x264 `medium` pushing back through the pipe.
- **Then (the same day): no conversion, and the readback pipelined.** The renderer writes the mapped rows to the
  encoder as they are (`-pix_fmt rgba`; ffmpeg turns RGBA and RGB into byte-identical YUV); a frame is copied only
  for the crosshair, a still or padded rows, and RGB is made only for the PNGs. Two readback buffers: frame N+1 is
  drawn and submitted before the CPU waits for frame N, so the GPU works while the CPU writes. The same smoke, five
  runs of each alternated through nades-mcp (load average 6–13):

  | | before | after |
  |---|---|---|
  | total (median) | 38.1 s | 16.4 s |
  | convert | 17.0 s | 0.06 s |
  | wait | 10.6 s | 0.9 s |
  | write (the encoder pushing back) | 5.9 s | 9.4 s |
  | record | 2.5 s | 3.4 s |

  Frames: 240 frames of the clip against the old renderer's are byte-identical but for a few frames within 1 level,
  as two runs of the old renderer differ; the first frame or two now and then differ by up to 7 levels in about 175
  bytes scattered over the frame, also between two runs of the new renderer (seven of eight agreeing): unexplained,
  and not seen above 1 level before. The stills are identical. Two x264 encodes of the old renderer differ by
  41.5 dB PSNR, the old against the new by 41.3: x264's output is not repeatable here either way.
- **Then: what each process uses, a bench, and two stalls it found.** `timings` also carries the renderer's CPU
  seconds and peak footprint (it measures itself) and the encoder's CPU seconds (the children the MCP reaped during the
  job, less the renderer; one headless job runs at a time). Against ffmpeg timed directly under `/usr/bin/time` on the
  same frames it read 90.6 s for 104.3 s, near enough to say how many cores x264 keeps busy, not to bill it.
  `bench/video.py` renders a lineup through nades-mcp, alternating two builds, and reports medians of every stage.
  It showed the frames reaching the encoder slower through the MCP than straight from the renderer (12.6 s
  against 8.6 s): every byte, 13.6 GB a clip, went through the MCP in `tokio::io::copy`'s 8 KB reads. The renderer's
  stdout is now the encoder's stdin. And the five stills' PNGs (0.3 s each) are written on threads of their own.
  The Anubis smoke, 5 runs of each alternated (load 12–15): 13.8 s → 11.9 s (`write` 7.9 → 4.3 s, `stills` 1.3 → 0 s,
  `wait` 0.8 → 3.5 s as the GPU comes back into the critical path); x264 keeps 9 of 18 cores busy (100 CPU-seconds
  for 1,638 frames, about 61 ms a frame); the renderer 1.3, peaking at 2.4 GB. The pipe alone, before the stills
  moved: 14.1 → 13.2 s, faster in all five pairs.
- **Open:** x264 `medium` costs 61 CPU-ms a frame and the GPU's wait is back: a faster preset or VideoToolbox,
  judged by size and look; frames drawn further ahead of the readback. The first frames' variation. A GPU clock that
  reads true on Metal (wgpu's calibration, or a Metal counter sample buffer read directly).
## S39 · The simulated smoke retuned to the game-sized clouds

- **Decision (2026-10-28, S37's Open item):** `smoke::Model::default()` takes a step up at 1.4 (from 1.75) and sends
  74 bricks at most (from 78); everything else stays. The flood climbs a little more readily and stops sooner, so the
  cloud `fill_cloud` cuts from the simulated grid is narrower and as tall as the recorded ones. A cloud's spread, its
  timing (the 0.5 s score moves with the whole) and the fires are unchanged.
- **How it was found:** `examples/smoke_tune.rs` scores every combination of the values given for the model's fields
  (whole-smoke IoU per map, with the clouds' median sizes) on smokes `effects_check` does not score (`--skip 120
  --per-map 60`, 420 smokes, the cs2-throws export). Brick counts 50–92, step up 1.0–2.2, step down 0.5–1.3, volume
  700–1,800 with the brick cap lifted, spread frames 5–40, emitters 20–60. The best lay on a flat ridge: up 1.3–1.4,
  74–76 bricks, 0.715–0.717 mean against 0.685 for the old numbers. A step down does not matter (±0.002: the clouds
  sit on floors), nor the spread's pace (±0.003). Of the ridge, 1.4 and 74 give the sizes nearest the recorded.
- **Evidence:** the standard measures, the same commands before and after (`effects_check -- <export> --per-map
  120`; `smoke_size -- <export>`, 40 a map):

  | map | IoU whole smoke, before | after | 0.5 s, before | after |
  |---|---:|---:|---:|---:|
  | de_ancient | 0.688 | 0.721 | 0.715 | 0.746 |
  | de_anubis | 0.679 | 0.720 | 0.719 | 0.756 |
  | de_cache | 0.655 | 0.679 | 0.682 | 0.710 |
  | de_dust2 | 0.672 | 0.703 | 0.697 | 0.723 |
  | de_inferno | 0.685 | 0.705 | 0.722 | 0.746 |
  | de_mirage | 0.679 | 0.716 | 0.725 | 0.750 |
  | de_nuke | 0.680 | 0.709 | 0.728 | 0.769 |

  | map | recorded: voxels / 90% within / height | simulated, before | simulated, after |
  |---|---|---|---|
  | de_ancient | 927 / 156 / 160 | 1,015 / 177 / 160 | 890 / 156 / 160 |
  | de_anubis | 846 / 148 / 160 | 1,053 / 177 / 160 | 873 / 153 / 160 |
  | de_cache | 879 / 150 / 140 | 874 / 153 / 120 | 864 / 150 / 120 |
  | de_dust2 | 910 / 158 / 160 | 926 / 175 / 160 | 902 / 156 / 160 |
  | de_inferno | 1,004 / 153 / 160 | 1,074 / 177 / 160 | 946 / 158 / 160 |
  | de_mirage | 952 / 158 / 140 | 1,015 / 177 / 160 | 922 / 156 / 160 |
  | de_nuke | 946 / 158 / 140 | 924 / 156 / 120 | 939 / 150 / 140 |

  Every map gains 0.020–0.041 over the whole smoke and 0.024–0.041 at 0.5 s; the solid voxels and the fires are the
  same numbers. The simulated 90% radius is now 150–158 against the recorded 148–158 (153–177 before). Offscreen
  renders of a smoke and a molotov on Dust II and Inferno look right: the smokes low domes on the floor, held by
  the walls.
- **Costs:** the fixture's seven smokes move both ways (Ancient 0.774 → 0.756, Cache 0.707 → 0.652, Mirage
  0.831 → 0.732; Anubis 0.631 → 0.746, Dust II 0.722 → 0.782, Inferno 0.635 → 0.696, Nuke 0.739 → 0.766; mean
  0.720 → 0.733), so `fixtures/effects.json` is rewritten (`effects_check --fixture … --shape
  de_mirage:1395.38:24.51:-165.81`; only the scores and the shape's count change). The Mirage stairs smoke, in a
  walled street, climbs the stairs further: 1,226 voxels from 1,151. Recorded Mirage clouds run 644–1,208 voxels
  from the 10th to the 90th percentile (1,308 at the 95th, two recorded within 450 units of the stairs 1,066 and
  1,557), so the shape test's bound is 600–1,300, from 1,200. The simulated sizes vary less than the game's: on
  Mirage 758–1,060 from the 10th to the 90th percentile.
- **Rejected** (on the tuning smokes, mean IoU against 0.715):
  - Fewer bricks alone: 70 bricks 0.675, 64 0.645, 50 0.404. A wrong brick costs 64 voxels, and the cut follows the
    bricks.
  - The flood stopped by its volume instead of the brick cap (900–1,000 voxels): 0.703.
  - The cloud itself simulated as `fill_cloud` grows it, a 6-neighbour spread from the emitters to a fixed volume,
    and the bricks sent around it: 0.706 at 1,000 voxels.
  - The emitters from a flood with its own step up (0.5–2.5), on a lattice shifted a voxel, or by Chebyshev
    distance: 0.628–0.713.
- **What is left:** the emitters. With the recorded emitters in place of ours and the cloud spread from them to a
  fixed 1,000 voxels, the score is 0.82 (0.78–0.89 per map): where the game puts its 44 emitters decides
  most of what the cloud covers now that the cloud is the spread from them (S37). Recorded emitters sit in a
  box about ±4–5 voxels across, in layers at every height 0–4 voxels above the grenade's, off our 2-voxel lattice;
  ours spread ±6–8 along the floor in two layers. None of the rules above found theirs.
- **Open:** the game's emitter placement (the largest remaining gap, about 0.1); a per-smoke volume, since recorded
  clouds vary more in size than ours.

## S40 · Smokes land where the game's do: the grenade's own collider, and a floor bounce's ceiling

- **Decision (2026-10-28):** the flight runs against a collider of its own, the pack's new **GrenadeCollider**
  section (pack format 3): the map's physics from the same Source 2 Viewer export as the Collider, welded but **not
  clustered**, its **grenade clips kept** and what grenades pass left out (player clips, the sky, glass, windows,
  `passbullets`; `nades_packer::physics::grenade_from_glb`). The Collider (awpy's reduction) stays for line of sight,
  the smoke's fill, the fire and the cameras; `crates/sandbox` builds both trees side by side after the first frame
  (`collider::Colliders { sight, flight }`). And a floor bounce leaves along the normal at most **225 u/s**
  (`Model::floor_bounce_max`): a faster one is scaled down whole, its slide with it. Walls are unchanged.
- **Where the smokes' error came from** (S32's bench, `flight_check`, the cs2-throws export, `--per 1000`, 7 maps).
  Restarting the flight from the game's own state after its k-th bounce (`--phases`, new) splits the error by phase:
  from the release, smoke median 18.7 / p90 226 / 57 % within 32; after the first bounce 3.8 / 47 / 87 %; after the
  last bounce 0.0 / 1.3 / 99 %, its detonation tick off by 0 (p10/p90 −1/+3). So rolling, resting and the third
  still tick were right; the error is made at the first bounce and multiplied by the next ones. Eight ticks after the
  first bounce only 65 % of smokes were within 4 units of the game's (flash 72 %, molotov 71 %). Two causes:
  - **The collider was the line-of-sight mesh.** awpy's reduction clusters vertices on an 8-unit lattice (each cell's
    first vertex stands for it): 40–80 % of a map's triangles go (de_cache 1.26 M → 338 k, de_inferno 2.53 M →
    548 k), flat floors survive but steps, curbs, slopes, edges and props move by several units, enough for a different
    bounce normal or height (S32's "a different bounce normal" was mostly this). It also drops grenade clips, which
    stop grenades (de_inferno 24 k triangles of them, de_cache 4 k). Unclustered, with the clips: flash p90 25.7 →
    2.5. Without the clips (welded only): flash p90 7.3, HE 32.5, molotov 48.9 — the clips matter. Keeping the sky,
    glass and `passbullets` too is worse (smoke p90 1 053: grenades fly through them). A 1- or 2-unit cluster cell
    saves only 15–35 % of the triangles, so none.
  - **Fast floor bounces keep less.** Every recorded bounce cleanly between two networked points (`--floor-bounces`,
    new; 32 k of them), by the speed it met the surface with along its normal:

    | into the floor (u/s) | n | kept, median (p10–p90) | leaves along the normal (median) |
    |---|---:|---|---:|
    | 300–350 | 789 | 0.449 (0.438–0.456) | 145 |
    | 400–450 | 366 | 0.445 (0.421–0.457) | 185 |
    | 500–550 | 304 | 0.446 (0.339–0.455) | 228 |
    | 550–600 | 190 | 0.351 (0.213–0.452) | 205 |
    | 650–700 | 160 | 0.299 (0.206–0.344) | 209 |
    | 800–850 | 205 | 0.284 (0.270–0.295) | 231 |

    Walls keep 0.451 at every speed up to 1 000 u/s (n ≈ 1 000–1 500 a bin). The drop starts exactly where 0.45 × the
    speed in reaches about 225, and the slide is scaled with the rise (flat floors: horizontal kept equals vertical
    kept), so the bounce is the reflection scaled to leave at most that fast. Of the flat-floor bounces met above
    600 u/s, the speed they leave with along the normal has median 225 (p25–p75 207–231, p10 173, p90 240; n 596).
    Smokes meet floors that fast because their long lobs fall from 800–1 300 units up after 3–5 s; flashes and HEs
    rarely do before 1.64 s, which is why smokes looked "softer" (S32's SoftSurface). The ceiling is constant at one
    spot whatever the speed in (on Mirage at (−1130, −600, −166): 226–236 for 636–838 in, 98 bounces) but differs between spots
    (165–285): the game's own rule is not known; 225 is the median, the bench's plateau being 215–230 (smoke p90 97.6–
    105.8, 75–76 % within 32). Per material (`--surfaces`, the grenade_collider example's per-material meshes)
    nothing else stands out: floors and walls of every material keep 0.448–0.452, Wood_Dense floors 0.349 (n 41).
- **Evidence**, landing error from the recorded release, same run before and after (n as S32; ≤ 32 is the share
  within 32 units):

  | grenade | before (S32) median / p90 / ≤ 32 | ceiling only | collider only | after |
  |---|---|---|---|---|
  | smoke | 18.8 / 223.6 / 57 % | 14.0 / 159.6 / 63 % | 6.2 / 167.2 / 70 % | **6.3 / 101.1 / 75 %** |
  | decoy | 18.2 / 306.8 / 57 % | 16.2 / 245.4 / 61 % | 5.8 / 272.2 / 67 % | **6.0 / 149.2 / 70 %** |
  | flash | 0.0 / 25.7 / 91 % | 0.0 / 25.7 / 91 % | 0.0 / 2.5 / 96 % | **0.0 / 2.5 / 96 %** |
  | HE | 7.0 / 61.1 / 85 % | 6.9 / 61.1 / 85 % | 6.2 / 16.7 / 92 % | **6.2 / 16.4 / 92 %** |
  | molotov | 0.7 / 106.0 / 81 % | 0.7 / 106.5 / 81 % | 0.0 / 19.4 / 91 % | **0.0 / 19.1 / 91 %** |
  | incendiary | 0.6 / 63.0 / 84 % | 0.6 / 62.8 / 84 % | 0.0 / 7.2 / 94 % | **0.0 / 7.2 / 94 %** |

  Every grenade on every map is better or level (smoke within 32: Ancient 51 → 64 %, Anubis 64 → 75, Cache 54 → 73,
  Dust II 62 → 76, Inferno 58 → 73, Mirage 57 → 80, Nuke 52 → 85; Nuke's flash 84 → 96 %, its molotov p90 111.5 → 4.7).
  After the first bounce, 89 % of smokes are within 4 units of the game's 8 ticks on (65 %), flash 92 % (72), HE 90 %
  (76). From the release to after the first bounce: smoke 6.3 / 101.9 / 75 % → 2.6 / 22.6 / 92 %. The detonation tick
  of the smokes that land within 32: median +3 (p10/p90 −3/+11; before −3/+3/+13). What is left (smokes more than 32
  off: 678 rolling, 618 a different bounce normal, 133 a surface the collider lacks, 59 a player, 36 softer): the
  middle bounces' normals and hops still multiply small differences, and the ceiling's spread (165–285).
  mirage-smoke-0002 (`setpos 1296.00 32.00 -167.97; setang -28.89 -166.00 0`, jump-throw at 30, `--report`): first
  lands at (−1170, −583, −166) 4.42 s in, goes off at (−1170.0, −628.7, −166) 6.72 s after the release, against the
  game's (−1164, −630, −166) at 6.73 s: 6.1 units off and on time (S35: 50 units, 0.46 s late). The wall at
  (−1262, −606) is still hit; what S35 left was the floor bounce before it, met at about 710 u/s
  straight down.
- **Cost:** the GrenadeCollider is 0.12 M (Mirage) to 2.55 M (Inferno) triangles, 2.4–47 MB of pack (de_cache 23.5
  MB); both trees build in 10 ms (Mirage) to 191 ms (Inferno) when a map opens, off the first frame (the Collider
  alone was 5.6–39 ms; load average 18–28 while measured, others benching), about 52 bytes a triangle in memory (some
  130 MB for Inferno's, one map's at a time). `bench/resident.py`, 2 runs of 2 rounds, every map resident: 28 of 28
  picks in the next frame, footprint 6.1–7.0 GB of the 8 GiB budget (SPEC: 6.3–6.6; load 12–27, not alternated with
  the build before).
- **Packs:** format 3 (`nades_pack::VERSION`); a format 2 pack, the shared effects pack included, is refused
  ("rebuild it"), so every pack is rebuilt with `nades-pack <map>` and `nades-pack --effects`. Here only de_cache was
  rebuilt by the packer (its colliders 338 375 and 1 267 902 triangles, as the bench's) into a scratch packs folder;
  the other maps' and the effects pack were format 2's sections with the same GrenadeCollider bytes added, for the
  checks; the shared `~/.cache/nades/packs` were left at format 2 while other work used them. Until they are rebuilt,
  `landings_on_the_maps_colliders_stay_within_the_measured_errors` skips them. The fixture was rewritten from the new
  model (152 throws, 103 of them within 32 units).
- **Not done:** why the ceiling differs between spots (a surface property, the hull's contact, something in the
  game's step), players as obstacles, subtick releases.

## S41 · A video's encoder at x264 `faster`, and the first frames repeatable

- **Decision (2026-10-28, after S38's Open):** the MP4 is x264 `faster` at CRF 19 (from `medium` at CRF 20), the same
  rate cap from `max_megabytes`, H.264 High, yuv420p. The renderer keeps two frames in flight (the loop now takes any
  number, `AHEAD`; more were no faster). The first frame is drawn three times over before the one kept (`WARM_UP`),
  which makes a clip's first frames byte-identical run to run.
- **Encoders, judged on the same frames:** the Anubis Street → Connector smoke's 1,638 raw RGBA frames (1920×1080,
  60 fps) kept once and fed to each setting from a file, three runs each alternated (load average 15–35, other agents'
  work); quality against the yuv420p conversion of the same frames, VMAF over every third frame:

  | setting | CPU-s | MP4, MB | PSNR Y, dB | SSIM Y | VMAF (min) |
  |---|---|---|---|---|---|
  | x264 `medium` CRF 20 (before) | 89–96 | 19.3 | 37.84 | 0.9488 | 89.8 (61.8) |
  | x264 `fast` CRF 20 | 79 | 19.1 | 37.77 | 0.9478 | |
  | x264 `faster` CRF 20 | 56–62 | 18.8 | 37.69–37.73 | 0.9468 | |
  | **x264 `faster` CRF 19 (chosen)** | **58** | **19.7** | **37.77** | **0.9483** | **88.5 (52.5)** |
  | x264 `veryfast` CRF 20 / 19 / 18 | 36–39 | 17.9 / 18.6 / 19.4 | 37.22 / 37.24 / 37.28 | 0.941–0.943 | 85.8 (45.8) at 18 |
  | x264 `superfast` CRF 20 | 28 | 22.7 | 36.83 (min 28.1) | 0.9402 | |
  | h264_videotoolbox, 6.7 Mbit/s | 6.3 | 22.8 | 36.17 | 0.9262 | |
  | h264_videotoolbox `-q:v` 50 / 55 / 65 | 6.1–6.7 | 21.1 / 31.3 / 52.6 | 37.63 / 39.07 / 41.16 | 0.926 / 0.941 / 0.958 | 81.7 (67.2) at 50 |

  `faster` at CRF 19 is within 0.1 dB and 0.0005 SSIM of `medium`, 1.3 VMAF under it, for 60% of its CPU. The worst
  frames of either (the lineup's fast pull, 642 and 1392) look alike beside the source: both soft where the rate cap
  bites. `veryfast` loses 0.6 dB and 4 VMAF whatever the CRF. VideoToolbox costs almost nothing on the CPU but is 1.7 dB
  and 0.023 SSIM under x264 at its bitrate, and the quality setting that matches x264's SSIM (`-q:v` 65) is 52 MB, twice
  the cap; `-prio_speed` changed nothing. HEVC was left out: the MP4 stays H.264.
- **Through nades-mcp** (`bench/video.py`'s runs, four and then three builds alternated, 5 and 6 runs each, load
  average 16–44 throughout; the before is main's 87d605a):

  | | before | after (`faster` CRF 19, 2 ahead) | 3 ahead | 4 ahead |
  |---|---|---|---|---|
  | total, s (first bench / second) | 12.95 / 11.74 | 11.04 / 10.22 | 10.85 / 10.61 | 10.71 / — |
  | frames, s (second) | 11.05 | 9.68 | 10.06 | |
  | write: the encoder pushing back, s | 4.75 | 3.73 | 3.89 | |
  | wait, s | 2.73 | 2.73 | 2.28 | |
  | record, s | 3.36 | 3.34 | 3.65 | |
  | encoder's tail, s | 0.24 | 0.09 | 0.08 | |
  | encoder CPU, s (cores) | 96.8 (8.6) | 57.1 (5.7) | 57.5 (5.7) | 57.3 (5.6) |
  | renderer peak footprint, MB | 2,349 | 2,342 | 2,571 | 2,833 |
  | MP4, MB | 19.2 | 19.5 | 19.5 | 19.5 |

  A clip is about 13% faster and its encoder uses 40% less CPU. Three or four frames ahead were within the runs'
  spread of two (better in one bench, worse in the other) and hold 230–480 MB more, so the loop stays at two. At this
  load the largest stage is still the write (the encoder's 5.7 cores on a busy machine), then the record and the wait.
- **The first frames' variation, found:** with the throws and camera fixed (the lineup's frames 0–2 have the same eye
  and scene time, compared bit for bit), a device's first two draws come out unlike every later one: up to 28 levels in
  about 15,000 bytes, isolated pixels on bright edges and fine sunlit detail. In the pipelined loop the second draw is
  one or the other at random, which is what S38 saw; frames from the third on are identical in every run. Cut down:
  - It is the bloom. With the bloom passes skipped the draws agree (a level at most); without the map's effects or the
    throw's layer they still differ.
  - It is not a race on our side: drawing with the GPU idle between frames gives draws 1–2 one way and 3 on the other,
    every run. Nothing in `post.rs` reads a texture before it is written in the frame, and nothing reads the previous
    frame (only the smoke's accumulation loads, and it is off here).
  - It is not the uploads: waiting for the GPU to go idle, or a second's sleep, before the first frame changes nothing.
  - It is not our textures or pipelines: new post targets at frame 5, or the bloom's pipelines built again, keep the
    later look.
  - So it is state in the device or driver that changes after the bloom's first uses (consistent with Metal swapping
    in another compiled form of those shaders; not proven, and Metal's tools were not used). A pause of 0.3–0.5 s
    between draws now and then brings the early look back for a frame.

  Three draws of the first frame before the one kept make it the later look: ten runs, frames 0–14 byte-identical, and
  frames 1–14 identical to the old renderer's. The draws cost a few milliseconds in frame 0's `record`.
- **Checked:** the lineup through nades-mcp over stdio (H.264 High, yuv420p, 1,638 frames, 19.6 MB, no clipped or hidden
  frames), its frames looked at beside the old renderer's; `examples/verify` passes with the window on screen.
- **Open:** `--render` and `video_render`'s single shots still draw once, so they show the early bloom. The cause in
  the driver, named with a Metal capture. Faster still: the encoder remains the largest stage under load; VideoToolbox
  would take it off the CPU if a look 1.7 dB down were acceptable, or HEVC if the format may change.

## S42 · Whole-frame brightness: the hands, not the look

- **Decision:** no change to the look. The four maps that read brighter than the web view against the game by
  whole-frame Δ luma (dust2, cache, mirage, nuke; SPEC.md §12) are not brighter by any cause in the renderer: the
  frame mean counts the in-game hands and watermark, and the web view's mean comes out nearer only because its own
  errors cancel. Whole-frame Δ luma stays a number to read beside blurred |Δ| and the top half, not one to tune.
- **Baseline** (`.runs/realism-20261028-092252/`, 87d605a, against the web view's run of 2026-10-25 17:16): the
  numbers of S12 to the decimal (the renderer is deterministic): Δ luma +4.9 / +2.8 / +2.9 / +7.5 / +11.9 / +1.0 /
  +5.8 (dust2, cache, anubis, mirage, inferno, ancient, nuke), the web view +3.6 / +2.0 / +3.3 / +4.7 / +23.4 / +5.3 /
  +4.1; blurred |Δ| no worse than the web view on all 7, whole and top half.
- **Where the brightness is**, measured on the 800×450 frames the skill compares (scratch scripts, nothing of the
  shots kept):
  - **Exposure is not it.** With the adapted exposure forced to each map's minimum and then its maximum, every
    pool map's default render equals its minimum render exactly: six are clamped at the minimum, as daylight outdoors
    is, and nuke's bounds (1.0 over 0.85) fix it there. Raising it to the maximum would add 9–49 levels.
  - **The top half and the sky agree.** The sky (cells blue in the game and in both renders) is within 1.3 levels of
    the game on dust2, anubis, inferno and nuke, cache −5.1, mirage +7.6 (the web view +3.1; ancient has 12 such
    cells). The top half's non-sky surfaces are within 4.3 levels on every map (the web view up to 17.7), and its
    median within 5 levels of the game's on every map but ancient (−10, its mossy cliff).
  - **The bottom half is the hands.** Leaving out cells of the lower half where both renders are over 25 levels
    brighter than the game (the gloves and grenade: 43–139 of 1,400 cells), the whole-frame Δ falls to dust2 +2.0,
    cache −2.3, mirage +3.0, nuke +2.4 (anubis +0.5, inferno +5.9, ancient −3.0); the web view's to +0.9, −3.2, 0.0,
    +0.6. The mask leaves the hands' edges and the white watermark in, so this still leans positive.
  - **Ours against the web view, where they differ:** on the cells where ours is over 6 levels brighter than the web
    view, ours is −8.2 to +1.7 from the game and the web view −11 to −25 (dust2, cache, anubis, mirage, ancient,
    nuke); where ours is over 6 levels darker, ours is −5.2 to +3.8 and the web view +5.9 to +20.2. The web view's
    sunlit walls are too dark and its shade too bright, and the two cancel in a mean; ours is close in both, which
    is why its blurred |Δ| is lower everywhere.
  - Checked and in order: the tone curve on min(c × 2.8, 2^white point) over its value at white (dust2, mirage and
    nuke's curves are near-linear, cache's is the filmic default); the lookup table sampled in gamma space at
    c × (n−1)/n + 0.5/n from an `Rgba8Unorm` volume; the sRGB target encoding the linear output once.
- **Left:** by game-luma tercile (hands left out), the darkest third reads +3 on dust2 and nuke, +6–7 on cache and
  inferno, and the brightest +1 or less but for inferno (+5.2, bright all over) and cache (−13.6, its camera the
  furthest off).
  Shadow a few levels light is what screen-space ambient occlusion would take off, which CS2 draws and the sandbox
  does not (not measured against a capture with it off). Mirage's sky is +7.6 on its own. Neither has a cause in hand
  that is not a per-map fudge.
- **The bench ran again:** `bench/realism.py` imported `web_compare`, a module removed with the recorded-data benches
  (165730a), and could not start; the one function it used (finding the checkout from `--nades` or
  SHOW_ME_THE_NADES) is now in it.
||||||| 87d605a
||||||| 87d605a
||||||| 87d605a

## S43 · Flash detonation as a 3D marker

- **Decision:** show a short-lived yellow, twelve-point 3D burst with an inverted-hull outline at flash detonation instead of the white billboard burst.
  It grows then contracts over the existing quarter-second lifetime; the light on the map remains and HE retains its burst. This is a readable marker for
  inspecting grenade results, not a claim to reproduce the game's flash particle.
- **Evidence:** the Dust II Long flash's offscreen MCP render at 1.78 s shows the star at the detonation location,
  while preserving the surrounding Long Doors landmarks.


## S44 · Hold the flash marker through a lineup's turn

- **Decision:** during a lineup move, hold its flash's 3D marker at the detonation point with a small pulse until the
  move ends. Only the drawn marker is held: the scene clock, flash light, simulation report, still renders, other
  throws and other camera moves retain their normal timing. The held symbol communicates the burst's location, not a
  claim that the flash itself lasts for the orbit.
- **Evidence:** a Dust II Long flash rendered over MCP at 1080p60 shows the marker at multiple bearings in the turn.

## S45 · A fire stands up: round flames, lifted as CS2's systems lift them

- **Decision:** a fire's flames are round billboards, no longer ellipsoids squashed to a 5–21 unit carpet (show-me-the-nades' D24 and D28). This replaces the user's estimate those decisions rested on with the definitions and in-game shots. `CARPET`, `PEAK` and the heaps are gone: the fire is tallest at its heart because the definitions make the flames biggest there.
- **From the definitions** (`particles/inferno_fx/molotov_*`):
  - Flames rise by each system's `C_OP_BasicMovement` gravity (fill 35, lick 75, outline 20 units/s²); the pillar starts 16 units up and leaves at up to 15 or 20 units/s.
  - The flipbook fills the whole sprite; the old stretched box was for the squash.
  - The outline's radius is 20–30 units: the old 0.3 scale is gone. Its colour is the gradient alone (no `flTextureBlend`), which is what makes it purple; the other layers keep 0.5.
  - The pillar plays `fire_small_sim_b`, as `child_flame01a` does. `child_flame03a`'s `fire_gas_batch` is not in the effects pack, so it plays the same flipbook.
- **Fitted to the user's four in-game shots, not read from the files:** gravity alone lifts the fill and lick, because the velocities' direction depends on the `fire_core` snapshot's normals, which the game builds at run time and the files do not hold; at 40 units/s straight up the fire would stand far taller than the shots. The overbrights are lower than the definitions' (fill 2.2, lick 1.2, pillar 1.8, incendiary fill 1.5) because this renderer has no bloom pass or the game's tone mapping. The fill has 11 slots a flame, the outline 3. The outline's level (0.66, incendiary 0.7) and its fade-in over 0.3–1.3 s after its flame catches are judged by eye.
- **Not compared:** the jumpthrow.pro video the user pointed at: Cloudflare refuses a headless browser and no in-app browser was available. No in-game reference from the same camera and time exists yet, so this is an approximation.

## S46 · A video frame draws its scene once: only the smoke's pass is sampled

- **Decision (2026-11-09, after the user's "make lineup rendering faster for agents, measured end to end through
  nades-mcp, without changing what the videos look like"):** a frame that averages several jittered samples of a smoke
  draws the sky, the skybox, the map, the throw and their effects once, then the composite once a sample, then the
  exposure and bloom once (`Map::render_scene`, `render_composite`, `render_post`; `offscreen::draw_into`). Before,
  every sample drew every pass: four whole frames for each smoke frame of a video, sixteen for a still. The frame's
  last commands, the present pass and the copy to the readback go in one submission. A sample's values still go through
  the queue, so each sample but the last is its own submission.
- **Why it gives the same picture:** between samples only `SmokeFrame::accumulated` changes (the jitter's sequence and
  the blend weight); the scene colour and depth the composite reads are the same texels, and the post keeps nothing
  between frames (every pass clears and reads the HDR target alone), so only its last run was ever seen.
- **The baseline first** (main's a4ba640; the Anubis Street → Connector smoke is 1,276 frames now, not S41's 1,638: the
  jumpthrow template's timing): 12.5 s under a build's tail of load, 7.6–7.9 s on a quieter machine. Profiled before
  any change, the renderer alone (frames to `/dev/null`: record 1.35 s, wait 4.15 s):
  - **Time Profiler** (xctrace, 6.8 s of samples after the setup): the render thread 2.1 s, 1.27 s of it `draw_with`,
    of which 1.08 s is `CommandEncoder::finish` (wgpu encodes its passes into Metal there: 0.38 s beginning render
    passes, 0.35 s of that Metal's own `renderCommandEncoderWithDescriptor`). Metal's submission queue 2.2 s in
    `IOGPUCommandQueueSubmitCommandBuffers` (the kernel's share of a submission). The stills' PNGs 1.27 s on their
    own threads.
  - **Metal System Trace:** the GPU active 6.4 s and idle 3.5 s of the traced run; 65,372 fragment intervals (4.85 s)
    and 65,088 vertex intervals (3.70 s): about 51 render passes a frame, and 43% of the GPU's time re-tiling the same
    map geometry for each sample.
  - So `wait` was the GPU on four scenes a smoke frame; `record` was the cost of a render pass (about 23 a sample) more
    than of any draw (the map is one render bundle already); `write` was x264.
- **Through nades-mcp** (`bench/video.py`, alternated; the final build also has S48):

  | | before | scene once (5 pairs, load 7–12) | before | final build (7 pairs, load 15–20) |
  |---|---|---|---|---|
  | the call, as the agent waits, s | | | 7.80 | 5.03 |
  | total, s | 7.89 | 5.29 | 7.58 | 5.02 |
  | startup, s | 0.46 | 0.45 | 0.46 | 0.32 |
  | record, s | 2.44 | 1.63 | 2.34 | 1.57 |
  | wait, s | 2.26 | 0.08 | 2.14 | 0.07 |
  | write: the encoder pushing back, s | 2.55 | 2.93 | 2.45 | 2.84 |
  | renderer CPU, s | 12.5 | 9.4 | 12.1 | 9.4 |
  | encoder CPU, s (cores over the frames) | 53.6 (7.3) | 56.3 (11.8) | 52.5 (7.4) | 54.5 (11.8) |
  | MP4, MB | 22.0 | 22.1 | 22.0 | 22.1 |

  Every pair faster: 7 of 7 by 2.58–2.77 s (the call 7.55–7.80 s before, 4.80–5.23 s after). The GPU's wait is gone;
  what is left is the encoder (S47). `.runs/video-20261109-143528/`, `.runs/video-20261109-150431/`,
  `.runs/profile-20261109/` (the traces and their summaries), `.runs/tools-20261109/` (the scripts that measured).
- **The frames, and what "identical" can mean here:** a clip's 1,276 raw frames hashed one by one. Four runs of the
  *baseline* differ from each other in 1–4 frames a run, never the same ones (frames 0 and 7 among them): 1–10 bytes
  by one level, and once frame 17 by 44 levels in 21,105 bytes (S41's early bloom coming back for a frame). So the
  reference is each frame's majority hash over four baseline runs. Against it the new build's seven runs differ in
  0, 0, 1, 2, 3, 3 and 4 frames, as the baseline's own do (1, 2, 4, 4). S41's "identical from the third frame on" was
  checked on frames 0–14 only; over a whole clip no build repeats itself exactly. The five stills are byte-identical.
  The MP4: 37.52 dB PSNR-Y and 0.9439 SSIM-Y against the source frames' yuv420p, the baseline's 37.48 and 0.9435 (two
  encodes of one file differ by as much); 22.06 MB under the 25 MB cap; H.264 High, yuv420p, 1,276 frames.
  `.runs/ref-baseline/` (hashes, the consensus), `.runs/s46-scene-once/`.
- **Single shots change by a hair, and repeat now:** `--render` and `view_render` draw their picture three times
  before the one kept, as a video's first frame is (`WARM_UP`, S41's Open). A smoke's still used to run the bloom
  sixteen times, its first two samples in the device's early state; without the warm-up the new stills were 62–71 dB
  from the old, with it 74–78 dB for smokes and 62–66 dB for the rest (the early bloom against the later one). Three
  runs of nine shots (every grenade kind, three maps, two smokes at once) give one picture each; the baseline's gave two
  for two of four shots tried. Looked at: `.runs/s46-scene-once/kinds/`.
- **Checked:** tests in debug and release (178), clippy `-D warnings`; `examples/verify` 67 of 67 in two runs, and in
  a third one failure, "headless rendering preserves live scene": the window's revision went from 6 to 8 with its camera
  unmoved while two headless renders ran in their own processes. Not reproduced, not explained.
- **Open:** the frames that differ run to run (which pass, and whether it is the same driver state as S41's). One
  submission a frame for a smoke's samples (a uniform a sample instead of the queue) would cut `record` further, but
  the renderer no longer limits a clip.

## S47 · The encoder is the floor of a clip: chunks, the pipe and threads measured, none adopted

- **Decision (2026-11-09):** the MP4 stays one x264 `faster` CRF 19 encode fed through a pipe. After S46 a clip's
  frames take 4.6–4.8 s; x264 alone on the same 1,276 frames from a file takes 3.6–4.0 s (47 CPU-seconds, 13 of 18
  cores; ffmpeg's RGBA → yuv420p is 0.5 s and threaded, not the limit). What separates the two is the renderer and the
  encoder sharing the cores.
- **Parallel chunks joined at keyframes: rejected.** The saved frames split into n runs, each encoded at once from the
  file at the same settings, joined with the concat demuxer (the best case: a pipeline has its frames in order, at the
  renderer's pace). Five rounds alternated, load 13–30:

  | chunks | encode and join, s (median; range) | MP4, MB | PSNR-Y, dB | SSIM-Y |
  |---|---|---|---|---|
  | 1 | 6.22 (5.29–6.54) | 22.05 | 37.52 | 0.9438 |
  | 2 | 5.80 (4.32–6.15) | 22.70 | 37.55 | 0.9444 |
  | 3 | 5.38 (4.57–6.06) | 22.92 | 37.72 | 0.9454 |
  | 4 | 4.77 (4.19–6.03) | 23.85 | 37.69 | 0.9456 |

  On a quiet machine one round read 4.09, 3.41, 3.36, 3.54 s. The ranges overlap; each chunk restarts the rate
  control, so the file grows 3–8% towards the cap (six chunks: 24.3 MB, and a join that came out wrong, 25 dB). To get
  even this the renderer would have to draw the clip out of order into several encoders at once. x264 already keeps
  the cores busy. `.runs/s47-encoder-chunks/`.
- **A socket pair in place of the pipe: not adopted.** The frames are 10.6 GB through a 64 KB pipe. Into ffmpeg with
  no encoder a pipe costs 1.4 s of blocked writes and a socket pair with 1 MB buffers 0.5 s; with x264 behind it the
  whole encode is 3.85–4.18 s against 3.71–4.09 s (five pairs, each 0.04–0.14 s faster): real, 2–3%, and less than a
  clip's own spread through the MCP. `.runs/s47-encoder-transport/transport-x264.txt`.
- **x264's threads: no.** 18, 36, or 27 with 8 lookahead threads against the default: 4.16–4.43, 3.67–3.89, 3.74–3.86
  against 3.70–3.98 s, quality within 0.08 dB.
- **The stills already overlap the frames:** written on their own threads since S38; the renderer waits 0.4 ms for
  them after its last frame (the last still is frame 1,036 of 1,276).
- **Open:** frames sent as yuv420p from the GPU (3.1 MB a frame instead of 8.3, no conversion in ffmpeg) would remove
  the pipe's cost and 3 of the encoder's 47 CPU-seconds, if its luma can be made to match swscale's. Beyond that a
  faster clip needs a cheaper encoder, which S41 judged by its look.

## S48 · A video's start: the sight collider beside the staging, and the caller woken

- **Decision (2026-11-09):** `render_video` builds what the map draws as a collider (S36) on its own thread while the
  map goes to the GPU and the throws are simulated; it was built after them, 0.31 s of a 0.50 s setup. And
  `lineup_render` is woken when its job ends (`VideoJobs::wait`, a `Notify`) instead of asking every 250 ms.
- **Evidence** (the S46 build against the final one, 7 pairs alternated, load 14–18,
  `.runs/video-20261109-150605/`): startup 0.45 → 0.33 s; the call as the agent waits for it 5.53 → 5.09 s, every
  pair faster by 0.21–0.45 s (median 0.32). The call ran 0.14–0.24 s past its job's own total before, 0.01 s now.
  Two earlier benches on a busier machine (load 11–19, the same build twice differing by up to 6 s a pair) showed the
  startup and the call's overrun moving and the total not: `bench/video.py` now reports the call's wall clock and the
  difference within each alternated pair, which is what settled it.
- **Frames and stills:** as S46's (the final build is the one checked there).

## S49 · Ten lineups: the machine's cores are x264's, so no batch tool

- **Decision (2026-11-09):** no batch render tool and no map kept between `lineup_render` calls. The proposed target,
  ten lineups on one map within three times one clip, cannot be met with this encoder: a clip is 47–56 CPU-seconds of
  x264, ten are about 500, and 18 cores do that in no less than 28 s, 5.6 clips' time, with nothing else running.
- **Measured** (ten `lineup_render` calls of the Anubis smoke shared among n MCP sessions at once, two rounds, load
  13–29, `.runs/s49-batch/concurrency.jsonl`):

  | sessions at once | ten clips, s | a clip's call, s (median) |
  |---|---|---|
  | 1 | 49.9, 49.7 | 4.98, 4.97 |
  | 2 | 45.6, 45.8 | 9.07, 9.17 |
  | 3 | 45.5, 45.7 | 13.5, 13.6 |
  | 4 | 45.1 | 17.9 |

  Two at once are 8% faster than one after another, and more adds nothing: 9.1 times one clip.
- **What a kept map could save:** a call's startup is 0.33 s of 5.0 (S48), the process and the pack's open included:
  at most 7%, for a renderer that stays resident at 2.2 GB between calls. Both together would not reach 6 clips' time.
- **Open:** a batch as one call is still a convenience for an agent with a list; it would be that, not speed.

## S50 · A smoke filling a 2880×1800 frame: measured

- **Measured, nothing changed (2026-11-09, SPEC §12's unknown):** `--scene f.json --time s --bench-offscreen n` times a
  scene's frame as the window draws a moving view (one sample of the smoke, the present pass, each frame finished on
  the GPU; `offscreen::bench`). The Anubis smoke at 14 s against the same camera at 3 s (the grenade in flight), 300
  frames after the warm-up, three rounds, load 8–13:

  | view | 1440×900 (1×), median / p95, ms | 2880×1800 (2×), median / p95, ms |
  |---|---|---|
  | inside the cloud's edge, smoke in every pixel | 2.44–2.48 / 2.6–2.9 | 3.26–3.32 / 3.5–3.7 |
  | the same camera, no smoke | 2.27–2.39 / 2.4–3.0 | 2.71–2.75 / 2.9–3.2 |
  | the result view zoomed (28° field), the cloud a third of the frame | 2.66–2.70 / 2.8–2.9 | 3.58–3.61 / 3.8 |
  | the same, no smoke | 2.44–2.62 / 2.6–3.2 | 2.91–2.92 / 3.0–3.1 |
  | the result view | 2.51–2.68 / 2.8–3.0 | 3.12–3.25 / 3.3–3.6 |

  A smoke costs 0.1–0.2 ms a frame at 1× and 0.55–0.7 ms at 2×; the whole frame stays under 3.7 ms (p95 3.8), against
  8.3 ms for 120 Hz. Half resolution with a depth-aware upsample is not needed. `.runs/s50-smoke-2880/`.
- **Not attempted:** the window's worst frames while other maps load in the background (SPEC §9: p95 15–17 ms, worst
  40–56 ms).

## S51 · A video's frames reach the encoder as NV12, converted on the GPU as FFmpeg converts them

- **Decision (2026-11-09, after the user's "see if you can improve the performance in an even better way"):** the
  renderer hands the encoder NV12 (the luma plane, then U and V interleaved: 1.5 bytes a pixel) in place of packed
  RGBA (4 bytes), converted in one more pass on the GPU (`nades_render::yuv`, `yuv.wgsl`), and FFmpeg passes it to
  x264 untouched (`-pix_fmt nv12` in and out; the stream is H.264 High 4:2:0 as before). `NADES_RAW_FRAMES=nv12`
  asks the renderer for it; any other value is still RGBA. A still's frame is read back as RGBA besides, and the
  crosshair is painted in the conversion (the same rectangles the CPU paints, `crosshair_paints`).
- **What limited a clip after S46–S48, measured first** (the Anubis smoke, 1,276 frames, the same x264 fed five ways,
  five rounds alternated; `.runs/tools-20261109/decompose.sh`):

  | the encoder fed by | whole run, s (median) |
  |---|---|
  | yuv420p from a file | 3.53 |
  | yuv420p through a pipe | 3.56 |
  | RGBA from a file (swscale converts) | 3.82 |
  | RGBA through a pipe | 4.30 |
  | the renderer (RGBA through a pipe, 0.3 s of start-up) | 4.99 |

  The RGBA cost 0.75 s of a clip: 0.3 s for swscale and 0.5 s for 10.6 GB through a 64 KB pipe (S47 put the pipe at
  0.04–0.14 s with a socket pair; the bytes themselves were the cost). The renderer alone, frames to `/dev/null`,
  takes 2.9 s (record 0.7, the GPU's wait 2.0): with passes skipped in turn, 1.25 s of that is the map's bundle and
  1.0 s the exposure and bloom's 17 small passes, and a quarter of the pixels saves 0.2 s, so it is the passes and the
  geometry, not the pixels. It is still under the encoder.
- **The same bytes:** swscale's packed RGBA → yuv420p was taken apart with flat colours, edges and noise until a model
  of it matched every byte (`.runs/s51-encoder/sws/`): luma `(((8414 r + 16519 g + 3208 b + 0x80100) >> 9) + 32) >> 6`;
  chroma from each pair of pixels across, at 15 bits, filtered down the rows by its bicubic at half size, the taps
  −58, −172, 492, 1786, 1786, 492, −172, −58 over 4096, rows clamped at the edges. The shader does that in integers.
  `cargo run --release -p nades-render --example nv12_vs_ffmpeg` compares the GPU, the Rust reference
  (`yuv::nv12_of_rgba`) and FFmpeg on noise and flat blocks, painted and not, at 1920×1080, 1280×720, 854×480,
  640×360, 64×48 and 16×12: no byte differs. Under 12 rows FFmpeg's eight-row filter treats the edges otherwise, so
  such a clip still goes as RGBA (`NV12_MIN_HEIGHT`).
- **A clip's frames:** 1,276 NV12 frames hashed, four runs of the GPU's against three of the RGBA through FFmpeg: each
  frame's majority is one hash for both, and a run departs from it in 0–1 frames (GPU: 1, 0, 0, 0; FFmpeg: 0, 1, 0),
  the renderer's own frame or two a run (S46). The same at 1280×720 and 640×360 (four runs each way of a 4 s clip).
  The RGBA frames themselves differ from S46's consensus in 2. The five stills are byte-identical, direct and through
  the MCP. `.runs/s51-encoder/nv12/`, `.runs/s52-gate/`.
- **Through nades-mcp** (7 pairs alternated, load 16–23, `.runs/video-20261109-182714/`): the call 5.80 → 5.25 s,
  every pair faster (0.33–0.61 s after the first); the encoder pushing back 3.42 → 2.56 s, the GPU's wait 0.07 →
  0.35 s (the renderer waits for the GPU now and then, where it only waited for the encoder), the encoder's CPU
  58.9 → 56.7 s. x264 does not repeat itself (two encodes of one file differ in size by a kilobyte and in PSNR by
  0.005 dB), so the MP4s are compared by their quality: S52's table.
- **Tried beside it, not kept: the trees' scans on every core.** A start is 0.33 s, 0.30 of it the staging (the device
  16 ms, the map 12, the effects 44, the two colliders' trees 150–175, the throw 53) beside the sight collider's tree
  (3.59 million triangles: 39 ms gathered, 260 ms built). With a node's bounds and bins scanned on every core for
  nodes of 32,768 triangles or more the three trees came out bit for bit the same, the startup went 0.36 → 0.32 s,
  and the call did not move (median −0.02 s, 4 of 7 pairs faster, `.runs/video-20261109-185845/`): the three trees
  already share the cores. Reverted.
- **Open:** the trees kept on disk beside the pack would take a start to about 0.1 s (0.2 s a clip) for 240 MB a map.
  Two encoders on a clip's halves need the renderer at twice its pace, so the map's geometry culled and the bloom in
  fewer passes first; S49's two sessions at once gained 8%.

## S52 · x264 `faster` with one reference, sub-pixel refinement 3 and two B-frames

- **Decision (2026-11-09):** the encoder keeps S41's `faster` at CRF 19 under the size's cap and sets three of the
  preset's own values lower: `-refs 1 -subq 3 -bf 2` (from 2, 4 and 3). It is the one change here that touches the
  picture, inside the bounds the user set for it (0.1 dB PSNR-Y, 0.002 SSIM-Y, the size's cap).
- **Chosen on the Anubis smoke** (its frames from a file, three then five rounds alternated, quality against the
  frames; `.runs/s51-encoder/sweep1/`, `sweep2/`). One setting at a time, against `faster`: `-refs 1` −8% CPU and
  the same picture; `-subq 3` −12%, −0.05 dB; `-bf 2` −2%, +0.05 dB; `-trellis 0` −6%, −0.06 dB. Outside the bounds
  or no faster: `-subq 2` (−0.23 dB), `-rc-lookahead 10`, `-b_strategy 0`, no mbtree, fewer partitions, no weighted
  prediction, no deblocking, no adaptive quantization, a motion range of 8, `veryfast` (−0.43 dB).
- **Held out: four clips the settings were not chosen on** (rendered as NV12 by this build, each at its own rate cap,
  three rounds alternated, load to 42; VMAF over every third frame; `.runs/s52-x264/heldout-*.md`,
  `.runs/tools-20261109/heldout.py`):

  | clip | setting | encode, s | CPU-s | MB | PSNR-Y, dB | SSIM-Y | VMAF |
  |---|---|---|---|---|---|---|---|
  | Anubis smoke, 1,276 frames | `faster` | 3.36 | 46.4 | 22.08 | 37.51 | 0.9438 | 90.58 |
  | | refs 1, subq 3, bf 2 | 2.94 | 37.1 | 22.36 | 37.53 | 0.9439 | 90.42 |
  | | and trellis 0 | 2.86 | 34.7 | 22.11 | 37.46 | 0.9440 | 88.73 |
  | Mirage smoke, 1,239 | `faster` | 3.53 | 46.5 | 22.66 | 35.94 | 0.9295 | 88.47 |
  | | refs 1, subq 3, bf 2 | 3.05 | 36.9 | 22.84 | 35.99 | 0.9299 | 89.19 |
  | | and trellis 0 | 2.87 | 34.4 | 22.79 | 35.90 | 0.9300 | 87.01 |
  | Mirage molotov, 945 | `faster` | 2.69 | 38.8 | 22.28 | 36.47 | 0.9218 | 90.88 |
  | | refs 1, subq 3, bf 2 | 2.20 | 29.9 | 22.50 | 36.44 | 0.9215 | 90.51 |
  | | and trellis 0 | 2.05 | 27.3 | 22.38 | 36.35 | 0.9213 | 88.70 |
  | Dust2 flash, 789 | `faster` | 2.22 | 31.9 | 22.28 | 34.19 | 0.9180 | 92.32 |
  | | refs 1, subq 3, bf 2 | 1.89 | 25.0 | 22.43 | 34.12 | 0.9172 | 92.05 |
  | | and trellis 0 | 1.68 | 22.5 | 22.36 | 34.04 | 0.9169 | 90.53 |
  | Dust2 HE, 789 | `faster` | 2.36 | 32.6 | 22.40 | 34.07 | 0.9047 | 89.71 |
  | | refs 1, subq 3, bf 2 | 1.97 | 25.6 | 22.63 | 34.01 | 0.9045 | 89.42 |
  | | and trellis 0 | 1.85 | 23.0 | 22.52 | 33.87 | 0.9035 | 87.33 |

  The three settings: −0.06 to +0.05 dB, −0.0008 to +0.0003 SSIM, −0.37 to +0.72 VMAF, 1% more bytes (every clip
  sits at its cap), a fifth less CPU, 12–18% less time. Without the trellis the Anubis clip alone stayed inside the
  bounds (−0.06 dB); the others lost up to 0.20 dB and every one 1.5–2.4 VMAF: rejected, and the reason the settings
  were tried on clips they were not chosen on.
- **Through nades-mcp, S51 and S52 together against the build before them** (7 pairs alternated, load 18–20,
  `.runs/video-20261109-190004/`; S52 alone against S51: 4.84 → 4.29 s, 7 of 7, `.runs/video-20261109-183618/`):

  | | before (S46–S48) | NV12 and the three settings |
  |---|---|---|
  | the call, as the agent waits, s | 5.51 (5.35–5.55) | 4.51 (4.48–4.56) |
  | startup, s | 0.37 | 0.36 |
  | the frames, s | 5.03 | 4.08 |
  | record, s | 1.60 | 1.51 |
  | wait, s | 0.06 | 0.56 |
  | write: the encoder pushing back, s | 3.21 | 1.85 |
  | renderer CPU, s | 10.1 | 9.6 |
  | encoder CPU, s (cores over the frames) | 60.7 (12.1) | 46.1 (11.3) |
  | MP4, MB | 22.1 | 22.3 |

  Every pair faster by 0.79–1.03 s (median 1.00). The machine was busier than at S46's bench, where the build before
  took 5.03 s; on the quieter runs between, this one took 4.29 s.
- **The MP4 through the MCP** against the frames' yuv420p: 37.52 dB PSNR-Y, 0.9437 SSIM-Y, VMAF 90.37, 22.31 MB under
  the 25 MB cap; the baseline's own MP4 (main's a4ba640) 37.48, 0.9435, 90.42, 22.00 MB. H.264 High, yuv420p, 1,276
  frames. Clips at 1280×720 and 640×360 render through the MCP (19.3 and 8.0 MB). `.runs/s52-gate/`.
- **Checked:** tests in debug and release (180), clippy `-D warnings`, `examples/verify` 67 of 67
  (`.runs/s52-checks/`).
- **Where a clip's time is now:** x264, 37 CPU-seconds a clip alone and 46 beside the renderer; the renderer's own
  work is 2.2 s of the 4.1 the frames take, and it waits on the encoder for the rest. In its process the largest CPU
  cost after the start is the five stills' PNGs (1.2 s on their own threads).

## S53 · The bloom is one compute pass: a render pass each cost more than its pixels

- **Decision (2026-11-28, after the user's "run the skill for 10 rounds to improve perf overall", the perf-hillclimb
  skill's first run):** the bloom's fifteen steps (the threshold, three copies, eight blurs, three combines) are
  dispatches of one compute pass, each writing its target as a storage texture (`post.rs`, `post.wgsl`); the exposure's
  two passes and the present pass stay full-screen triangles. The arithmetic is the passes' own: a step samples where
  the triangle's pixel centre was, `(id + 0.5) / size`.
- **What was measured first** (the Anubis smoke, 1,276 frames at 1920×1080, the renderer alone with its frames to
  `/dev/null`, passes skipped in turn by a scratch switch, three rounds): the whole clip 3.0 s; without the exposure and
  bloom 2.1 s (record −0.33 s, the GPU's wait −0.55 s); without the map's bundle 2.0 s; with one sample of the smoke
  2.75 s; without the skybox 2.9 s; without all of them 0.8 s. Seventeen passes on targets of 480×270 and smaller cost
  0.7 ms a frame, 41 µs each: the pass, not its pixels.
- **Evidence:** the renderer alone 2.93–3.10 → 2.12–2.29 s (5 of 5 alternated pairs). A scene's frame at 2880×1800,
  finished on the GPU: 3.03 → 2.90 ms in flight and 3.17 → 3.03 ms with the smoke in view (5 of 5 each). The window's
  steady frame 3.42–3.48 → 2.77–2.79 ms, offscreen 4.03–4.04 → 3.84–3.96 ms (`bench/startup.py`, two runs of each
  build alternated). The map's GPU memory 1,600–1,604 → 1,569 MB.
- **The same picture:** sixteen stills (smoke, molotov, flash and HE on Anubis and Mirage, just after the grenade goes
  off and 3 s later, 1920×1080) decode to the same pixels as the build before; a clip's 1,276 NV12 frames hashed one by
  one differ in one (frame 461), as two runs of one build do (S46).
- **Through nades-mcp the call does not follow:** 4.16 → 4.12 s (7 pairs alternated, 6 faster, median −0.07 s,
  `.runs/video-20261128-200446/`). Per-frame timings through the clip say why: for frames 0–383 (the aim) the encoder
  waits on the renderer, at 2.0 ms a frame; from 384 on the renderer waits on the encoder, 0.07–0.23 s in every 128
  frames. Each part alone is faster than the clip (x264 from the file 3.1 s, the renderer 2.2 s), and the limit changes
  hands between them. The renderer's CPU went 9.2 → 5.8 s.
- **The first frame pays a little:** its GPU wait 4.3 → 7.2–7.5 ms, presented 106.2 → 107.2 ms, on screen 143.5 →
  144.9 ms (medians of 15 alternated launches; a run's own spread is 110–183 ms). Keeping the bloom's textures as
  attachments too, so that wgpu clears a new one in a pass, did not change it; they are kept so.
- **Tried in the same climb, not kept** (`.runs/hillclimb/log.md` has each):
  - *The renderer at utility priority* (a `taskpolicy` wrapper): the call +0.21 s, 0 of 5 faster. What it showed: the
    renderer is on the clip's critical path.
  - *The frames written from their own thread, eight queued:* −0.08 s (4 of 5), then on the final build −0.09 s with 5
    of 9 pairs faster and clips of 3.5–5.0 s: no result. The renderer-bound part of a clip comes first, so a queue has
    nothing to bank.
  - *Four frames in flight instead of two:* the renderer alone 2.86–3.19 against 2.92–3.01 s. The GPU does the work; it
    is not waiting.
  - *Culling by the pack's per-draw bounds:* estimated, not built. A map is 375–1,276 draws of 1.3–9.2 million
    triangles merged by material across it; over 400 scattered cameras a median 51–82% of the triangles stay in view
    (Anubis 82%, Cache 53%). It needs the packer to split draws by place first: a pack layout change.
- **A caution for the next measurement:** seven clips one after another drifted 3.9 → 4.7 s on this laptop, and another
  process held the GPU at 77–100% in bursts (a clip took 12.9 s under it). The benches here waited for the GPU to be
  idle and the load under 3.5–4, and only alternated pairs were read.

## S54 · A still's PNG at the encoder's fast setting

- **Decision (2026-11-28):** `png_of` encodes at `png::Compression::Fast` (fdeflate) in place of the default. Every
  still goes through it: `--render`, the window's captures, a video's stills.
- **Why:** a still at 64×36 took 0.19 s and at 1920×1080 0.45 s: more than half of a still was its PNG.
- **Evidence** (`--scene … --render`, four scenes, 5 alternated pairs each, every pair faster,
  `.runs/hillclimb/stills-final.txt`, with S55 and S56 in the build): 1920×1080 0.37–0.51 → 0.13–0.19 s; 3840×2160
  0.87–1.24 → 0.19–0.27 s. The PNG alone, before S55 and S56: 0.37–0.49 → 0.15–0.24 s and 0.89–1.24 → 0.20–0.29 s.
- **The cost:** the file is 1–7% larger (2,246 → 2,399 KB at worst at 1920×1080, 11.7 → 12.0 MB at 3840×2160, under
  the 16 MiB limit). The pixels are the same. `Fastest` was no faster and 8–23% larger.

## S55 · A scene's colliders are built beside its map going to the GPU

- **Decision (2026-11-28):** `offscreen::stage` starts the colliders' trees on their own thread before the device is
  made and joins them before the throws are simulated, as S48 did for a clip's sight collider.
- **Evidence** (7 alternated pairs against the build with S54): a still of Anubis's smoke at 1920×1080 233 → 194 ms,
  its HE 185 → 145 ms, Mirage's molotov 130 → 124 ms (7 of 7 each); the files identical.
- **A clip's start does not gain by it:** its staging 279 → 241 ms, but the wait for the sight tree 0 → 49 ms, 293 →
  304 ms in all (3 pairs): that tree (3.59 million triangles) is the start's critical path. S56 is what shortened it.

## S56 · The collider's tree is built from each triangle's box, in two passes a node

- **Decision (2026-11-28):** `Collider::new` computes every triangle's own box once; a node's bounds and its bins' are
  unions of those, found in one pass for the bounds (with the centroids') and one for all three axes' bins. Before, a
  node read its triangles' corners five times (`crates/scene/src/collider.rs`).
- **The same trees:** a digest of every node and of the triangles in leaf order, for the seven maps' sight and flight
  colliders and Anubis's drawn mesh, is the same for all seventeen as the build before (zeros compared by value).
- **Evidence** (alternated against the build with S55): a clip's setup 339 → 272 ms (5 of 5; 324–352 against
  241–314). Against main (7 of 7 pairs each, `.runs/hillclimb/report-final.txt`): `--report` 101 → 87 ms for Anubis
  with a smoke, 186 → 135 ms for Inferno, 94 → 70 ms for Cache, 16 → 13 ms for Mirage.
- **Not kept: wide nodes scanned on every core.** Nodes of 65,536 triangles or more, their two passes in parallel: the
  trees still the same, a clip's setup 247 → 237 ms with the ranges overlapping (5 of 7), Inferno's report 141 → 133 ms.
  S51 found the same of its own version.


## S57 · The collider's trees are kept on disk beside the packs and mapped

- **Decision (2026-11-29):** a map's sight, flight and drawn trees are written once to `<packs>/trees/` (named by the
  map, the pack's identity and `TREE_VERSION`) and later starts map them instead of building them
  (`crates/scene/src/collider.rs` `write_to`/`from_mapped`, `crates/sandbox/src/assets.rs`). A file is refused, and the
  tree rebuilt, unless its header, length, key and nodes check out (every child after its parent and inside the tree,
  every leaf inside the triangles). `NADES_TREE_CACHE=off` builds every time. Nothing in the pack changes. The cache
  takes about 2.3 GB for the seven maps.
- **The same trees:** the digests of all 21 trees equal main's, built, written and read back; `--report` of every scene
  is the same, cold, warm and with the cache off.
- **Evidence** (11 alternated pairs against main, the whole climb's build): `--report` Inferno 137 → 10 ms, Anubis smoke
  86 → 12 ms; a clip's sight wait 81–96 → 0.1 ms. A map's first use builds as before, then writes on a thread that the
  process waits for at exit.
- **Not kept (yet):** the drawn tree as nodes and a leaf order rather than triangles (0.68 GB less on disk over three
  maps, its read cost not measured) and a tree built straight into runs of nodes (not measured): both are on
  `climb2/trees`.

## S58 · A smoke's surface is found among the triangles near its grid

- **Decision:** `voxels::surface` gathers the triangles whose box meets the smoke's grid once (`triangles_within`) and
  tests its axis lines against them with an exact line search, instead of a tree query per line.
- **Evidence:** `--report` Anubis smoke 89 → 55 ms, Inferno 25 smokes 474 → 191 ms; 1080p stills with a smoke in view
  −15 to −40 ms; 11 of 11 pairs each, controls without smoke unmoved. The same report JSON over 300+ throws. One case is
  not proven exact (a triangle passing the edge test by rounding while more than a line step outside its box); none
  was found.

## S59 · A still's start overlaps its parts: throws, effects, a clip's plan

- **Decision:** a scene's throws are simulated on the colliders' thread beside the map going to the GPU, lit from the
  pack's sun; the effects pack is read and uploaded on its own thread; a clip plans its shot before its sight collider
  and draws the aim meanwhile; a clip with no lineup move builds no sight collider.
- **Evidence:** stills −17 to −30 ms (simulation beside the GPU) and −5 to −10 ms (effects), 11 of 11; a lineup clip's
  first frame 77 ms sooner; a follow-orbit clip 152 ms sooner, 1.1 s less CPU, 266 MB less memory.
- **Cost:** planning before the sight holds the plan's work beside the map: the renderer's peak +130–145 MB on a lineup
  clip. The call's 0.095 s gain (23 of 28 pairs) was kept over it.

## S60 · A still's own work: the effects' bytes, the readback, the exit

- **Decision:** the effects pack's byte vectors decode as bytes (26 → 6 ms); a readback converts to RGB a row a task in
  a tight loop; a still or clip exits without tearing down the GPU; a clip's frames go to standard output's file
  directly, not through its `LineWriter`.
- **Evidence:** −18 ms (decode), −7 to −35 ms growing with pixels (RGB), −5 to −9 ms (exit) a still, 10–11 of 11 each;
  a clip's write stage 126 → 1.7 ms. The MCP's video call does not follow (x264).
- **Not built:** PNG rows compressed in parallel.

## S61 · `--report` skips what only drawing reads; a grenade's tick asks the collider once

- **Decision:** `--report` leaves out the smoke's light and the result shot; a grenade's tick first asks whether the
  swept box can hit anything (`may_hit_in`), and only then casts.
- **Evidence:** a 50-smoke report −25 ms (11 of 11); the flights' own time −45% (11 of 11). Whole reports without
  smoke do not move outside the noise.
- **Not kept:** stopping the smoke's flood once its grid is read, and any-hit occlusion queries: exact, but nothing a
  person waits on moved outside the baseline's range.

## S62 · The window's first frame: its post passes apart, the texture copies a run at a time

- **Decision:** the first warm-up frame submits its exposure and bloom on their own after the map's passes, so the
  driver no longer takes its large allocation on the first frame; on Metal the textures are created and their copies
  recorded and submitted a run at a time (32 MB, then 192 MB) while the GPU copies the last.
- **Evidence:** first frame on screen back to back, Cache 124.5 → 111 ms and Inferno 140.7 → 121 ms (15 pairs);
  Mirage, bound by the window, unchanged. Map-only stills −6 to −10 ms; every background map open 53 ms sooner.

## S63 · Background maps open without holding wgpu's lock through GPU waits

- **Decision:** a resident load (`Map::new_paced`) submits its copies in about 0.8 ms of GPU at a time, at most two in
  flight, and waits by polling without blocking, so the window's present is not held behind the loader.
- **Evidence:** the shown map's frame p95 while the others open 29.2 → 16.7 ms, worst 32.2 → 20.7 ms (11 of 11);
  under a 3 GB budget a must-load pick 73.7 → 68.4 ms (5 of 6), so the pacing does not slow a pick the person waits
  on. The cost: every map open and warm 402 → 489 ms, in the background.

## S64 · One GPU texture for identical textures; the baked shadows' first level only; the smoke's targets per frame

- **Decision:** `Map::new` compares textures of one description and binds copies to the first's GPU texture (the
  packer plans some game files once per name); the lightmaps' baked shadows go up with level 0 only (map.wgsl samples
  them only there); the smoke's ping-pong targets live with the frame's targets, which also fixes a second smoke on a
  revisited kept map raymarching against the last visit's depth.
- **Evidence:** peak footprint −274 MB (dedupe) and −146 MB (shadows) over seven maps, 5 of 5 on every map; timings and
  the steady frame inside their ranges. The pack's layout does not change.

## S65 · A clip stays on x264: VideoToolbox was measured and left out

- **Decision:** `lineup_render` keeps libx264. `h264_videotoolbox` would take a call to about 3.0 s, but at −1.0 dB
  PSNR-Y, −0.013 SSIM and VMAF 88.2 against 93.5, with no hard cap on size: outside S52's bounds, as S41 found of its
  look. What is left for a clip is fewer frames to encode, which changes the video.

## S66 · A throw from its player's perspective: `nades-demo` writes the track, the scene file (version 2) carries it

- **Decision (2026-12-06, the user's request):** a recorded throw is shown from its player's perspective, from five
  seconds before the throw to five after the grenade goes off. S31 stands for the app: it reads no demo. The reader is
  a separate tool in the workspace, `nades-demo` (`crates/demo`, on the awpy crate), which lists a demo's throws and
  writes one as a scene file; the scene file stays the one port, at version 2, with an optional `player` on a throw
  (name, side, samples of feet, eye height, pitch, yaw and inputs, and the grenade's recorded `flight`).
- **In the app:** the `player` view and shot move (the eye; S67 puts the game's hands in it), and the inputs painted on the frame
  (`nades_render::hud`, a pass over the presented frame, so stills, RGBA and NV12 frames all carry it).
- **The grenade is the recording's, not simulated.** Flown by the physics from the demo's own launch
  (`m_vInitialPosition`, `m_vInitialVelocity`), five Mirage throws of the 2026-12-06 MOUZ–Spirit demo went off 0.02
  (flash), 1.4 (molotov), 12 (HE), 29 and 232 units (smokes with six bounces) from where the demo has them. A clip of
  what a player did must not land the grenade elsewhere, so a track's `flight` is the path and its end the detonation.
- **Inputs are derived.** This demo's pawns carry no button mask (`m_nButtonDownMaskPrev` is absent): direction keys
  are the velocity against the view, jump `m_nLastJumpTick` changing, duck `m_bDesiresDuck`/`m_bDucked`, walk
  `m_bIsWalking`, the buttons the held grenade's `m_bPinPulled` and `m_flThrowStrength`.
- **Checked:** throws on Mirage, Ancient and Dust2 written and rendered from the eye through the MCP's
  `video_render`, frames looked at; the smoke and fire stand where the demo has them.
- **Not built:** other players, sound.

## S67 · The player view shows the game's own hands: a shared view-model pack, posed by the game's clips

- **Decision (2026-12-06, the user's request, replacing S66's first stand-in figure and its view from behind):** from
  a player's eye the frame shows what the game shows: the first-person arms, the player's gloves and what they hold.
  They come from the game's files into a third kind of pack, `<packs>/shared/viewmodel.pack` (`nades-pack
  --viewmodel`, `nades_pack::viewmodel`), read when a player's view is first shown (270 MB; start-up does not touch it).
- **What the game has, and how it is read:** the arms are one skinned model (`weapon_arms`, 82 joints, with `wpn`,
  the bone an item hangs from); a pair of gloves is its own model bound to the same bone names, with a `.viewmodel`
  mesh; an item is the weapon's one model (CS2 has no separate view models). The first-person clips are
  `animation/anims/viewmodel/<kind>/<item>/*.vnmclip_c` on `animation/skeletons/characters/viewmodel` plus the item's
  own skeleton. Source 2 Viewer's CLI exports the models as `.glb` and decompiles a clip to the binary DMX (encoding
  9) it was compiled from, which `crates/packer/src/dmx.rs` reads; its channels are sampled at the clip's 30 frames a
  second. A clip's DMX and a model's glb agree bone for bone by name, the glb in metres with glTF's axes.
- **Drawn:** on the CPU, a clip's bones at the moment, each model's joints from them (a joint the clip does not move,
  such as a forearm's twist bones, keeps its place under its parent), 20–100 thousand vertices bound to them, then
  placed at the eye, widened from the map's field of view to the player's `viewmodel_fov`, and drawn by the grenade
  models' shader in the nearer half of the depth range, so that a wall the player stands against does not cut them.
- **Which clip:** read off the track (`sim::held`): `draw` for a second when the held item changes, `idle` after;
  for the thrown grenade `pullpin` from the first tick a mouse button is down, the `throwcharge_*` of that button
  after it, the `throw_*` from the tick it comes up, the grenade gone from the hand at 0, and the next item 0.45 s on.
- **From the demo** (`nades-demo`): the active weapon's item definition index a tick (`held`), the pawn's
  `m_EconGloves` item (`gloves`), `m_flViewmodelFOV` and `m_flViewmodelOffsetX/Y/Z` (`viewmodel`). All three are
  optional additions to scene version 2, which nothing had been written with yet.
- **Fetched:** the 2026-12-06 game folder held no `pak01` archive; 171 of the depot's archives (17 GB, manifest
  67499503218971311, DepotDownloader) hold the models, their textures and the clips.
- **Checked:** throws on Mirage, Ancient and Dust2 rendered through `--render-video` and looked at: the grenade in
  the hand, the pin pulled, the left hand out as the game holds a charged throw, the throw, then the knife, AWP or
  MAC-10 coming up, as the demo's players held them.
- **Not built:** paint kits (every glove and weapon wears its default material: skinned gloves are plain), the
  sleeves of a player's agent (bare arms), the game's bob and sway, reloads, shots and inspections, the forearm's
  twist, and the Push and Skeleton knives' textures, which the CLI does not write (drawn grey).

## S68 · `nades-pack setup viewmodel` goes from nothing to the pack, and can be killed and run again

- **Asked for:** clear instructions for the game files the player's view needs, a way for someone new to get them,
  and whether a small amount of data could be kept in git instead. Nothing of Valve's is committed (the first working
  rule); the answer is a command that fetches and builds, asks nothing, and does only what is left when run again.
- **What it does:** `crates/packer/src/setup.rs` `viewmodel`: the pack is read first, and a pack holding everything
  wanted ends the run (10 ms); else the settings are checked together and every missing one said with what to set;
  then the index, the archives the index names, rounds of the export, the pack. `--grenades-only` wants the arms, the
  gloves and the six grenades.
- **Measured, fresh folders, grenades only:** 44 archives, 4.3 GB, a 36 MB pack, 100 s and 133 s for two runs (the
  second killed 1.5 s into its first archives and run again). Two fresh runs wrote the same pack, byte for byte.
- **Found by modelling it** ([docs/models/ViewmodelSetup.tla](models/ViewmodelSetup.tla), checked with TLC): a fetch
  that skips archives already on disk never ends in a pack once a download is killed, because DepotDownloader sets a
  file to its full size before filling it. Seen here: a run killed mid-download left four archives at 100 MB each
  with 0 MB written, and an archive with holes fails every export with a checksum error that names no archive. Hence
  the journal (`.nades-fetching`: a fetch's lines, written before, struck after; the next fetch takes them along and
  passes `-validate`), which `setup <map>` shares, and the check of every archive against the index when an export
  fails naming none. The model holds with either and fails with neither; the implementation has both.
- **Found by running it fresh:** an export whose texture archive is missing writes no texture and says nothing, and
  the part was drawn grey as if exported. An export now fails when an image it named was not written and the index
  places that texture in an archive the folder lacks, or in one whose bytes for it fail their checksum.
- **Verified in the implementation, not only the model:** the checklist with no settings; a fresh run; a run killed
  mid-download and run again; a run over a built pack; one and three archives replaced by holes of the same size
  (fetched again, the same bytes as before, the same pack). Not exercised: a kill during the pack's write (the pack
  is written beside itself and renamed, as every pack is), and a full, non-grenades fresh run (17 GB; the full pack
  on this machine was built before this command, through the same builder).

## S69 · A demo's throw is shown with the round's other grenades, and cuts to the lineup's flow at the release

- **Asked for (review of twelve recordings):** an enemy smoke that stood in front of the player was not there, which
  loses what the player was reacting to; and after the grenade leaves the hand the video should pause, close in on
  where they aimed, and follow the grenade to where it lands, with no hands or player elements from there.
- **The other grenades:** `nades-demo scene` adds every other throw of the same round that overlaps the watched
  seconds: in the air, or gone off at most 22 s (smoke) or 7.5 s (fire) before. Each is a throw with its recorded
  flight and one sample, thrown from where its flight begins. The scene's clock begins with the earliest of them, so
  no start is negative and the format is unchanged (still version 2); the first throw is still the watched one.
- **The clock:** a shot that opens with a `player` move starts where that throw's track starts, so a request need
  not know how far into the scene that is.
- **The cut:** `player` takes `until_aim`, `lineup` takes `after_player`: the lineup's sequence without its spot
  and its turn down to the aim, begun at the player's recorded eye at the release (not the technique's standing eye
  at the take-off spot, and with no jump of its own), the clock held at the release rather than at the throw's start.
  Everything after is the lineup video as it was: 3 s on the close-up, 1.2 s back out, the chase, the bloom, the turn.
- **Seen in twelve recordings (three maps):** the smokes and fires of others are in view from the eye and in the
  result; the cut does not move the camera. Also seen, and left: a player standing in a smoke aims at grey; a chase
  through a smoke is grey for a few frames; the turn round what an HE or flash left can pass under or through the
  map, as S36 says of every lineup video.
- **Not modelled:** a smoke an HE opened or a fire a smoke put out (each is drawn whole for its time), decoys'
  sounds, the other players.
- **The aim is not always the release (second review):** a jump-throw is lined up standing and let go in the air, so
  a close-up at the release showed the view from mid-jump, not the lineup. The cut is now at the aim
  (`shot::aim_lead`): the last sample in the 1.5 s before the release at which the player moved under 15 units a
  second and was not in a jump; the release itself for a standing throw (they are still there) and for a throw on
  the run (they never were). After the close-up the player's eye plays again, hands and keys with it, from the aim
  to the release, and the chase leaves from there. The option is `until_aim`. Seen on torzsi's jump-thrown molotov
  on Mirage: the close-up is from the ground 0.2 s before the release, then the jump, then the chase.

## S70 · A fire falls off an edge to the floor it can see below

- **Reported ([#7](https://github.com/nu-sync/nades-sandbox/issues/7)):** a molotov on Mirage's A-site box burned on
  top of the box and nowhere else; in the game the fire comes down onto the floor around it. S33's rule kept a child
  flame only where the floor was at most 56 units below its parent, so nothing left a box or a ledge.
- **What recorded fires do** (show-me-the-nades' 26,978 fires, 422,290 flames; the game's code was not read):
  - 10.8% of fires have a flame more than 56 units below the first, 4.8% more than 100, 0.4% more than 200.
  - The range is horizontal: the farthest flame is 150 units from the first on the map (molotov) however far it
    fell; in three dimensions it reaches 290 (99.9%).
  - The fire goes on below: a fire that falls puts a median of 3 flames down and up to 15 of its 16; two thirds of
    fallen flames have another fallen flame as their nearest earlier one.
  - How often a flame steps down a given height, against a simulated fire allowed any drop, is about 0.6–0.8 from 60
    to 110 units, about 0.45 at 160–170, under 0.3 past 180 and nothing past 230. A plain deeper limit does not give
    that: at 150 it puts 2,708 flames down where the recorded fires put 2,016 (5,585 molotovs), at 250, 3,232.
  - On the A box itself: 84 recorded fires start on it (top at −38, floor at −170); 81 fall, a median of 8 flames.
- **The rule:** a child's floor may lie up to `FALL` (200) below its parent. Past `DROP` (56, a slope or a step, as
  before) the child must be in sight from the parent's waist (`WAIST`, 12 units up, to the child's waist). A flame
  back from an edge has the edge in the way; the taller the drop, the nearer the edge the parent must stand, which is
  the falling share above. A fallen flame spreads like any other. The range, the spacing and the schedule are
  unchanged, and so is every fire that meets no drop over 56 (the same draws).
- **Measured** (`cargo run --release -p nades-effects --example fire_drops -- <export>`, every recorded fire that
  burned 4 s; coverage as S33, recorded covered by simulated / the reverse):

  | | S33 | now |
  |---|---|---|
  | molotovs, all 12,315 | 0.743 / 0.754 | 0.750 / 0.751 |
  | molotovs whose recorded fire fell, 1,077 | 0.611 / 0.697 | 0.673 / 0.668 |
  | of those, the simulated fell too | 292 | 664 |
  | molotovs only the simulated fell in | 18 | 97 |
  | flames fallen, recorded / simulated | 4,417 / 906 | 4,417 / 3,816 |
  | incendiaries, all 11,032 | 0.796 / 0.745 | 0.798 / 0.744 |
  | incendiaries whose recorded fire fell, 396 | 0.658 / 0.721 | 0.714 / 0.709 |

  Steps down by height, molotov, 10-unit bins from 80 to 220, recorded then simulated:
  282 151 110 250 365 278 101 74 257 15 18 10 10 8 / 218 155 130 255 401 195 58 55 273 17 23 14 5 5.
  - Per map (`effects_check --per-map 400`, molotov): Ancient 0.757/0.752 → 0.760/0.754, Anubis 0.747/0.769 →
    0.748/0.766, Cache 0.720/0.713 → 0.728/0.716, Dust II 0.759/0.768 → 0.758/0.767, Inferno 0.743/0.755 →
    0.751/0.754, Mirage 0.750/0.768 → 0.761/0.761, Nuke 0.724/0.749 → 0.731/0.733. Nuke's simulated flames are
    covered less (−0.016): it has the most edges, and ours fall at some the recorded did not.
  - By spot (`--near <map>:<x>:<y>`, fires starting within 45 units; fell recorded / simulated, median flames
    below): Mirage A box 36 / 34 of 49, 8 / 9; Nuke hut roof 166 / 159 of 167, 4 / 4; Inferno 30 / 28 of 30,
    12 / 14; Dust II B boxes 23 / 22 of 23, 4 / 3; Mirage B 47 / 40 of 48, 4 / 3; Cache 28 / 16 of 45, 1 / 0.
- **Tried:** the sight from 8 units up (fewer falls: 3,376 flames, fell-fire coverage 0.668 / 0.673), from 16
  (4,024; 0.674 / 0.663), from 24, 40 and 64 (too many); `FALL` of 180 and 220 (the same scores; 200 fits the bins
  from 170 to 220 best); no sight test at any limit (above).
- **Left:** recorded fires fall earlier in the fire (slots 3–5) and ours later, and ours more often puts ten or more
  flames down: the game's tree is not ours. Flames catch on the same schedule whether or not they fell. Where the
  awpy mesh lacks a prop the game burns on, the recorded fire steps 40–80 down and ours cannot.
- **Seen:** the issue's molotov from one camera before and after (fire on the box top alone; fire on the top and on
  the floor on both open sides), and the fall at Nuke's hut, Inferno and Dust II's B boxes.
- **Checks:** `fire.rs`'s tests (a ledge the fire sees over, a floor too wide to see past, a 240-unit drop, stairs);
  `tests/fixture.rs` unchanged and passing.
## S71 · A demo's throw says the speed it left at, so a W jump-throw is one in its scene

- **Asked:** torzsi's molotov on Mirage (throw 116 of a local demo) is a W jump-throw: forward and jump pressed
  together, which adds the air's forward speed (30 units a second, `sv_air_max_wishspeed`, S35) to the grenade.
  `nades-demo` wrote it as a plain `jumpthrow`, and the W key never lit in the player's view.
- **The scene already says it:** a throw's `speed` (S35) with `movement: jumpthrow`. No new movement and no new scene
  version. What was missing is that `nades-demo` never wrote `speed`.
- **Now:** `nades-demo` writes the player's speed along the view at the release as `speed` when it is more than 5
  from the movement's own (0 standing or jump-throwing, 127.4 walking, 245 running), and puts "W jump-throw" in the
  label of a jump-throw that left at 15–40. In the air a direction key lights from 15 units a second, not 40.
- **The demo has no key presses** (the pawn's button fields do not resolve in these demos), so the keys stay read
  from the velocity.
- **Measured** (three local demos; each jump-throw simulated without its recorded flight, with and without the
  written speed; the miss is the distance on the map from where the recording goes off):

  | demo | jump-throws | with a speed (labelled W) | their median miss, with / without | plain ones' median miss |
  | --- | --- | --- | --- | --- |
  | Mirage | 37 | 26 (19) | 7.6 / 173.4 | 10.2 |
  | Dust II | 83 | 18 (10) | 0.6 / 94.8 | 0.9 |
  | Ancient | 113 | 54 (32) | 37.4 / 345.1 | 1.9 |

  torzsi's molotov goes off 1.6 from the recording with the speed, 80 short and with no fire without it. The ones
  with a speed that are not labelled left at 118–144: a step, then the jump.
- **Seen:** the frame 0.05 s before that release from the eye, W and JUMP lit.
- **Checks:** `said_speed`'s test in `crates/demo`; the workspace's tests, clippy, `just check-windows`.

## S72 · Architecture and computation-cost refactor (GPU pipeline, BVH v2, video/MCP, Linux/Vulkan)

- **Why:** an end-to-end architecture and cost audit found the main running costs in six places: (1) 1080p60 video
  encoding and NV12 readback (`libx264` CPU saturation, padded readback row-stride copies, redundant render passes, and
  re-rendering identical static-hold frames), (2) shader and render-graph overhead (unshared WGSL pipelines across
  resident maps, CPU viewmodel skinning and per-frame flash icosphere allocation, full-screen smoke passes and
  redundant post-processing targets), (3) BVH v1 heap-allocated build and pointer-chasing ray traversal plus
  unspecialized voxel/smoke/fire/camera loops, (4) MCP metadata re-reads and extra IPC roundtrips, (5) Pack v3
  re-packing / demo parsing overhead, and (6) macOS-only assumptions blocking cloud Linux GPU deployment.
- **Kept as invariants:** 60 fps default on `lineup_render`, Pack Format v3 compatibility (existing local packs read
  unchanged), and start-up budget (simulation stays off the first frame). Hardware encoding (`encoder: "hardware"`) is
  now the default with automatic runtime fallback to `libx264` when unavailable (`encoder: "x264"` remains available for
  explicit software encoding).
- **Changed:**
  - **Linux/Vulkan readiness & regressions:** enabled `wgpu` `"vulkan"` feature; added Linux `/proc/self/status`
    footprint reader and `#[cfg(unix)]` `getrusage` CPU accounting; routed MCP cache through `nades_config::cache_dir()`;
    raised control stdin line cap from 64 KiB to 16 MiB; guarded `SceneState::simulate` on `collider.built()` +
    non-blocking `get()` to remove a cold-collider rayon deadlock; cleaned packer temp export dirs after compression;
    switched `just video` / `just demo-video` to `NADES_RAW_FRAMES=nv12`.
  - **GPU renderer & shaders (`crates/render`, `crates/sandbox`):** compute NV12 encoder (`yuv.wgsl`, 8×8 shared memory,
    packed 4-byte-aligned 1D storage buffer eliminating 1080p readback padding copies and workgroup-gating crosshair
    overlay — 0 bytes differing across all 24 `nv12_vs_ffmpeg` cases); compute luminance + single-workgroup tree
    reduction, fixed-exposure skip, bloom target aliasing onto dead downsample levels (−33% bloom VRAM), zero-copy
    0-smoke composite bypass; dynamic-offset multi-sample smoke with conservative screen-space scissor; zero-copy
    material indexing, early alpha discard, precomputed sky trig/ambient, and per-slot probe ranges (`slot_probes`);
    merged HUD into the present pass; fused still renders into 1 submission; dropped `Staged::sight` before the video
    frame loop (~200 MB); moved viewmodel skinning to a vertex shader (`SkinnedVertex` + `vm_joints`) and `flash_star`
    to static lazily built instanced meshes; extracted `SharedPipelines` (`SharedPost`, `SharedSmoke`, `SharedThrow`)
    so resident background maps reuse compiled pipelines without recompiling WGSL modules.
  - **BVH v2, effects, smoke/fire & camera (`crates/scene`, `crates/effects`, `crates/sandbox`):** bumped `<packs>/trees/`
    cache to `TREE_VERSION = 2` (128 B header, 64 B cache-line-aligned sibling pairs `(2k, 2k+1)`, flat-array builder
    with zero tree-node heap allocs, `PreparedRay` with pre-push slab culling, deferred `sqrt`, early-out `any_hit`);
    specialized axis-aligned 2D watertight voxelization (`pad == 0.0` direct cell writes, bit-identical); early-stopping
    smoke Dijkstra with 4 KiB visited bitset and 6-bit corner solidity mask; fire spacing check hoisted ahead of wall/drop
    raycasts; direct bucket-order smoke fill, brick-range shell bitsets, bounded `voxel_light` & ping-pong `blur3_into`;
    upper-bound early termination in `standing_view`; parallelized lineup chase sampling, smoothing, clearance shifts,
    and sequence audit; zero-alloc 128-bit `sim::key`.
  - **Video memoization, default hardware encoder & MCP (`crates/control`, `crates/mcp`, `crates/sandbox`):**
    static-hold frame memoization in `offscreen.rs` (reusing packed stream bytes when camera, time, overlays, and effects
    are static); default `encoder: "hardware"` (`hevc_videotoolbox` on macOS, `h264_nvenc` on Linux/Windows) with a
    cached, startup-overlapped probe that falls back automatically to `libx264` on hosts without hardware encode
    (`encoder: "x264"` remains available to force software H.264); `(path, len, mtime)`-keyed pack metadata cache in MCP
    `preflight`/`list_maps`; removed redundant `GetState` in `status_with_state`; same-mount `rename` before `copy + remove`.
  - **Packer & `nades-demo` (`crates/source2`, `crates/packer`, `crates/demo`):** cached VPK archive handles with
    `read_exact_at` / `seek_read`, single shared `Arc<Vpk>` per pack run, Pack v3-compatible canonical texture dedupe,
    dropped unused shadow mips `1..`, direct unpadded VTEX mip decode, parallelized viewmodel rounds & hoisted DMX
    channel conversion; cached thrower pawn index and weapon-field key in `Demo::scene`, `skip_serializing_if` on
    standing `PlayerSample::eye`.
- **Measured** (alternated against `main` `7d356cb` on macOS, `n = 5` pairs except resident `n = 3`, medians):
  - `bench/video.py` 1080p60 `libx264` (`de_mirage` smoke, 1239 frames, load 7.8–13.6): `record` 1.12 s → 0.87 s (−22.3%),
    `wait` 0.26 s → 0.19 s (−26.9%), `convert` 0.08 s → 0.00 s (−100%), renderer CPU 3.4 s → 2.7 s (−20.6%), renderer
    peak footprint 1,288 MB → 1,160 MB (−128 MB / −9.9%), MP4 22.8 MB → 22.8 MB, call wall 3.75 s → 3.87 s (median
    pairwise diff −0.02 s; `libx264` backpressure dominates wall time at ~45 CPU-s).
  - Renderer-only 1080p60 NV12 → `/dev/null` (load 36–39): 2.474 s → 1.790 s (**−27.6%**, ~692 fps render rate).
  - Default hardware HEVC (`encoder: "hardware"`, `hevc_videotoolbox`) vs baseline `libx264` (1080p60 MCP `lineup_render`,
    load 21.5–26.6): encoder CPU 38.4 s → 0.7 s (**−98.2%**), renderer CPU 3.18 s → 1.86 s (−41.6%), total CPU 41.6 s →
    2.56 s (**−93.8%**), peak footprint 1,293 MB → 1,070 MB (−223 MB / −17.2%), MP4 22.8 MB → 15.5 MB (−32.0%), wall
    3.53 s → 4.10 s (+16.2%).
  - Offscreen stills & `--report` (load 33.8–36.3): `--report` (4 grenades, Mirage) 14 ms → 13 ms (−6.4%); 1080p 16×
    smoke still 100 ms → 94 ms (−5.5%); 4K 16× smoke still 187 ms → 166 ms (−11.3%).
  - `--bench-offscreen` 2880×1800 GPU frame time (load 17.9–19.0): map-only 3.003 ms → 2.814 ms (−6.3%), smoke in view
    4.367 ms → 4.262 ms (−2.4%).
  - Resident 7-map loading (`--bench-maps all:2`, `n = 3`, load 13.5 → 12.6): settled 523.0 ms → 488.3 ms (−6.6%),
    background open sum 409.3 ms → 376.3 ms (−8.1%), peak footprint 5,640.6 MB → 5,524.7 MB (−115.9 MB).
  - Startup guard (`--exit-after-first-frame`, `de_cache`, load 32.7): `frame:presented` 124.9 ms → 130.0 ms (+5.0 ms,
    within load noise and SPEC.md §9 budget).
  - Visual parity (1280×720 across smoke, molotov, flash, HE on Mirage/Anubis + GPU-skinned POV): mean RGB diff
    0.0026–0.0062/255 (≥99.96% pixels within ±2).
- **Checks:** `cargo clippy --release --workspace --all-targets -- -D warnings`, `just check-windows`, `just format-check`,
  `nv12_vs_ffmpeg`, workspace unit/integration tests + ignored local pack/BVH/GPU tests, and `nades-mcp --example verify`
  (all 60+ live-window checks) passing.

## S73 · Pack Format v4: spatial draw clustering, compact vertex streams, cross-map shared textures, and WebP stills

- **Decision:** bump `nades_pack::VERSION` from 3 to 4 with four coordinated changes: (1) spatial draw clustering in
  the packer (`cluster_triangles` / `cluster_instances` on opaque and alpha-tested draws, splitting index/instance
  ranges only with zero vertex duplication) paired with per-frame reversed-Z frustum culling in `Map::render_scene`,
  (2) compact vertex streams (`unorm16 × 2` quantized `uv0`/`uv1` with `Float32` fallback when span exceeds `16.0`,
  `unorm16 × 2` `lightmap.uv`, `unorm8 × 4` `paint`), (3) cross-map `<packs>/shared/textures.pack` deduplicating
  textures shared by ≥2 maps on disk and sharing a single GPU `wgpu::Texture` across resident maps via
  `SharedPipelines::shared_textures` (plus pack-time single-map content-hash dedupe, removing S64's 6-thread runtime
  `compare_textures` page-faults), and (4) WebP still encoding (lossy Q=88 via FFmpeg `libwebp` with pure-Rust lossless
  `image-webp` fallback) as the default still format for `lineup_render` while keeping `.png` for explicit `.png` paths,
  `view_render`, and `frame_capture`. Also add `nades-pack upgrade` to upgrade existing v3 packs in place (~9 s for all
  7 maps + `effects.pack` + `viewmodel.pack`) without re-downloading Steam depots.
- **Why:** after S72 made BVH traversal, smoke/post shaders, and video encoding lean, the map draw bundle itself was
  the largest remaining GPU, VRAM, and disk cost. Monolithic map-spanning draws forced Metal to shade off-screen
  geometry; v3 stored 4× `f32` paint and 2× `f32` UVs/lightmap UVs; and 235 common `pak01` textures were duplicated
  across the 7 pool maps on disk and in resident VRAM.
- **Design choices:**
  - **Direct frustum-culled `MapDraw` list over spatial `wgpu::RenderBundle` cells:** pre-baking ~64 spatial
    `wgpu::RenderBundle` cells per map added ~152–177 MB of CPU `wgpu` resource-tracker overhead across 7 resident maps
    (each bundle clones tracked refs to all 600–800 bindless textures in `scene_group`). Drawing visible opaque/mask
    clusters sorted by `(stage, double_sided, index_format)` (and blended draws in original order) directly via
    `pass.draw_indexed` reclaimed the ~152 MB overhead and enabled exact per-cluster AABB culling (`NADES_NO_CULL=1`
    disables culling for verification).
  - **Lossy WebP via FFmpeg `libwebp` + pure-Rust fallback:** `image-webp` in Rust only encodes lossless VP8L (−15–18%
    size). Piping packed RGB to `ffmpeg -c:v libwebp -quality 88 -compression_level 4` in the existing background still
    threads achieves ~−90% bytes at 38.9 dB PSNR, automatically falling back to pure-Rust lossless `image-webp` when
    FFmpeg lacks `libwebp`.
- **Measured** (alternated against `main` `64f3e9c` Pack v3 on macOS, medians):
  - **Disk footprint (7 pool maps + `shared/textures.pack`):** 6,034.0 MB → 5,116.8 MB (**−917.2 MB / −15.2%**);
    `shared/textures.pack` holds 235 shared textures (131.8 MB). Upgraded from v3 in 9.06 s.
  - **`--bench-offscreen` 2880×1800 GPU frame time (`n = 5`, load 11.9 / 11.3 / 13.7):**
    `de_ancient` 4.470 ms → 3.237 ms (**−27.6%**), `de_inferno` 5.186 ms → 4.078 ms (**−21.4%**),
    `de_cache` 4.155 ms → 3.441 ms (**−17.2%**), `de_mirage` 1.626 ms → 1.409 ms (**−13.3%**).
    At 1920×1080 on `de_ancient` (330 frames): 4.000 ms → 2.664 ms (**−33.4%**).
  - **Resident 7-map session (`--bench-maps all:2`, `n = 3` alternated, load 8.2 / 12.0 / 12.7):**
    `held_mb` 5,813.3 MB → 5,257.8 MB (**−555.5 MB / −9.6%**), `graphics_mb` 4,659.7 MB → 4,528.0 MB (**−131.7 MB /
    −2.8%**), `footprint_mb` 5,398.6 MB → 5,315.9 MB (−82.7 MB / −1.5%), `peak_footprint_mb` 5,454.4 MB → 5,336.0 MB
    (−118.4 MB / −2.2%), `settled_ms` 525.4 ms → 524.0 ms (−0.3%), warm map switch 8.3 ms → 7.8 ms (−5.8%).
  - **MCP `lineup_render` 1080p60 (`n = 5` alternated, load 10.2–14.4):**
    - `de_ancient` (1,387 frames): wall 5.33 s → 4.65 s (**−12.7%**), `frames_s` 5.15 s → 4.42 s (**−14.1%**), GPU
      `wait_s` 3.42 s → 0.82 s (**−76.0%**), startup 0.17 s → 0.15 s (−7.7%), 5 stills 18,080 KB (`.png`) → 2,519 KB
      (`.webp`, **−86.1%**).
    - `de_mirage` (1,239 frames, encoder-bound): wall 4.18 s → 4.17 s (−0.1%), startup 0.16 s → 0.15 s (−8.7%), GPU
      `wait_s` 0.17 s → 0.14 s (−17.0%), renderer peak 1,148 MB → 1,125 MB (−2.0%), 5 stills 14,709 KB → 1,619 KB
      (**−89.0%**).
    - Single-run cross-check on `de_cache` (wall 5.94 s → 4.81 s, **−19.0%**, `wait_s` 1.41 s → 0.52 s, **−63.1%**) and
      `de_inferno` (wall 6.04 s → 4.80 s, **−20.5%**, `wait_s` 2.84 s → 1.30 s, **−54.2%**). On the heaviest maps
      (`de_ancient`, `de_inferno`), faster frame submission overlaps async upload + `drawn.bvh` + Metal `owned unmapped`
      parameter buffers transiently during flight (peak ~2.4–2.5 GB vs ~1.9–2.2 GB), while steady-state offscreen peak
      is unchanged (`de_ancient` 1,000f: 1,381 → 1,421 MB, CPU max RSS 105.0 → 58.8 MB; `de_inferno` 330f: 1,553 →
      1,579 MB, CPU max RSS 167.9 → 71.2 MB).
  - **Single stills (`de_mirage`, `n = 5`, load 7.2 / 8.6 / 11.9):**
    1080p `.png` 68.2 ms → 66.5 ms (−2.4%), `.webp` 3,178 KB → 317 KB (**−90.0%**);
    4K `.png` 104.4 ms → 101.6 ms (−2.7%), `.webp` 11,118 KB → 952 KB (**−91.4%**).
  - **Startup guard (`--exit-after-first-frame`, `n = 7` alternated, load 5.8 / 9.1 / 12.5):**
    `first_frame` 98.8 ms → 98.0 ms (−0.8%), `window:visible` 122.9 ms → 120.5 ms (−2.0%), `peak_footprint_mb`
    1,646.6 MB → 1,642.4 MB (−0.3%).
  - **Visual parity (1280×720 across Mirage smoke, Anubis molotov, Cache, Ancient, Inferno):**
    culled vs `NADES_NO_CULL=1` is bit-identical (`max = 0, mean = 0.000000`) on all deterministic scenes; v3 vs v4
    mean RGB diff is `0.0031–0.0532/255` (99.94–99.99% pixels within ±2).
- **Checks:** `just format-check`, `cargo clippy --release --workspace --all-targets -- -D warnings`, `just check-windows`,
  `cargo test --release --workspace` (excluding pre-existing untracked `.claude/worktrees/w-jumpthrow/` check),
  `cargo test --release -p nades-pack -- --ignored`, `cargo test --release -p nades-sandbox --bin nades-sandbox -- --ignored --skip lineup_probe`,
  `nv12_vs_ffmpeg`, and `nades-mcp --example verify` (all 65 live-window checks) passing.

## S74 · Scoped Clean-Room Digital Twin Renderer (`crates/twin`, Phase 1 on Pack v4)

- **Decision:** build the next-generation map renderer side-by-side inside the workspace as a clean-room crate
  `crates/twin` (`nades-twin` binary + library) with modular WGSL shaders (`common`, `prepass`, `resolve_msaa4`,
  `resolve_1x`, `gtao`, `map`, `transparent`), configurable quality presets (`low`, `medium`, `high`, `ultra`), and
  a dedicated A/B benchmark harness (`bench/twin.py`), rather than rewriting the ~29k LOC simulator/MCP/physics/effects
  platform or patching the legacy monolithic `crates/render/src/map.wgsl`. Full architecture and cutover rules live in
  [docs/realism/architecture.md](realism/architecture.md).
- **Why:** ~75% of the workspace has zero realism debt (`sandbox`, `mcp`, `control`, `scene`, `effects`, `physics`,
  `demo`, `model`, `config`, `source2`), while 95% of the visual gap vs CS2 lives in map surface shading, reflections,
  anti-aliasing, AO, and pack data (`crates/packer` + `crates/render/src/{map,post}`). A side-by-side digital twin lets
  every preset and visual pass be measured pixel-for-pixel and millisecond-for-millisecond against `nades-sandbox` (v1)
  without breaking any existing feature or startup budget.
- **Design choices (Phase 1):**
  - **6-pass Forward+ frame graph:** Sky + 3D Skybox → Depth + Octahedral View-Normal Prepass (sharpened
    Alpha-to-Coverage on `Stage::Mask`) → Compute MSAA Resolve (`resolve_msaa4` / `resolve_1x`) + Jimenez 2016 / Intel
    **XeGTAO** + 5×5 cross-bilateral edge-aware denoiser → Equal-Z Forward PBR with 4× MSAA hardware resolve →
    Opaque-copy Refractive Water (`csgo_water_fancy.vfx`), Fresnel Glass (`csgo_glass.vfx`), and Depth-Feathered Effects
    → CS2 Post (`nades_render::post`).
  - **WebGPU-portable sample counts:** `1×` (`Low`, `Medium`) and `4×` (`High`, `Ultra`), guaranteed valid on Metal,
    Vulkan, and DX12 without extensions; `Low` routes water/glass to a non-refractive alpha-blended Fresnel path so even
    `Low` eliminates the white-milk water bug while skipping the full-frame HDR opaque copy.
  - **Indirect-only XeGTAO + foliage attenuation:** XeGTAO modulates indirect diffuse (with Jimenez multi-bounce
    color recovery on `High`/`Ultra`) and specular AO (Lagarde/de Rousiers), never direct sunlight, and attenuates AO on
    alpha-masked/foliage cards (`mix(1.0, ssao, 0.30)`) so shadowed grass tufts never black out.
  - **One pack serves all presets:** `crates/twin/src/upload.rs` slices off top mips at GPU upload for material
    textures exceeding `max_texture_size` (`Low` ≤ 512 px, `Medium`/`High` ≤ 1024 px, `Ultra` ≤ 2048 px) while keeping
    lightmaps, light probes, and sky cubes full resolution.
- **Measured (`uv run bench/twin.py`, `.runs/twin-20261206-204541/`, `n = 5` alternated rounds × 90 frames, load
  7.54–8.69):**
  - **Static map GPU allocation (`Low` 512 px vs `Medium`/`High`/`Ultra` 1024 px Pack v4):** `de_inferno` 801.6 vs
    1,132.5 MB (−29.2%), `de_nuke` 422.7 vs 592.7 MB (−28.7%), `de_cache` 695.8 vs 960.6 MB (−27.6%), `de_ancient` 758.8
    vs 927.0 MB (−18.1%), `de_anubis` 459.0 vs 612.3 MB (−25.0%), `de_mirage` 281.4 vs 324.4 MB (−13.3%).
  - **Offscreen frame time (`1280×720`, median):**
    - `de_inferno`: v1 4.749 ms | Low 2.230 | Medium 3.140 | High 3.380 | Ultra 4.370 ms
    - `de_nuke`: v1 1.560 ms | Low 2.460 | Medium 2.960 | High 3.000 | Ultra 3.060 ms
    - `de_cache`: v1 2.479 ms | Low 1.790 | Medium 2.120 | High 2.670 | Ultra 2.970 ms
  - **Offscreen frame time (`2880×1800` Retina, median):**
    - `de_inferno`: v1 5.672 ms | Low 3.480 | Medium 5.650 | High 11.660 | Ultra 12.690 ms
    - `de_nuke`: v1 1.840 ms | Low 3.140 | Medium 5.490 | High 8.310 | Ultra 12.170 ms
    - `de_cache`: v1 3.589 ms | Low 2.890 | Medium 4.180 | High 8.390 | Ultra 10.580 ms
- **Next:** Phase 2 introduces Pack v5 (raw `.vmat_c` metalness/emissive/parallax/wetness flags, `EnvMapArray` indoor
  parallax cubemaps, non-sun indoor lights, 2048 px material mips for `Ultra`, and real `csgo_effects.vfx` masks) in
  `crates/twin` while leaving v1 untouched until cutover criteria in `docs/realism/architecture.md` are satisfied.

## S75 · Pack Format v5 & Production Forward+ Renderer Cutover

- **Decision:** bump `nades_pack::VERSION` from 4 to 5 (Phase 2) and cut over the verified 6-pass Forward+ renderer,
  modular WGSL shader stack, mip-offset texture upload, and 4-tier quality presets (`low`, `medium`, `high`, `ultra`,
  default `ultra`) into production `crates/render/`, `crates/sandbox/`, `crates/control/`, and `crates/mcp/` (Phase 3),
  retiring legacy `crates/render/src/map.wgsl` and delegating `crates/twin` directly to `nades_render` (**−1,485 net
  LOC**, single source of truth, zero duplicate shaders). Full visual contact sheets and architecture notes live in
  [docs/realism/README.md](realism/README.md), [docs/realism/architecture.md](realism/architecture.md), and
  [docs/realism/index.html](realism/index.html).
- **Phase 2 — Pack Format v5 (`crates/pack`, `crates/packer`, `crates/source2`):**
  - Expanded material metadata directly from `.vmat_c`: `Shading::Complex` (`csgo_complex.vfx`,
    `csgo_vertexlitgeneric.vfx`: metalness from `BaseColorAlpha` / `TextureGreen` / constant, `F_SELF_ILLUM` emissive
    masks/tint/scale, `F_TINT_MASK`, detail albedo/normal), `Shading::Parallax` (`csgo_simple_3layer_parallax.vfx`
    3-layer interior ray-offset + outer glass cubemap), explicit `F_WETNESS` gating on `csgo_environment_blend.vfx`,
    and real `g_tMask1..3` texture slots on `csgo_effects.vfx`.
  - Added per-map `EnvMapArray` BC6H indoor parallax-corrected cubemaps with SH normalization, indoor direct lights
    (`light_omni2`, `light_barn`, `light_rect`) with 4-channel baked shadow masks, and 2048 px material mip-0 storage
    (sliced down on GPU upload for `Low` ≤ 512 px and `Medium`/`High` ≤ 1024 px, keeping Pack v4-class resident VRAM
    while unlocking full 2048 px detail on `Ultra`).
  - Shared packs rebuilt to Pack v5 (with graceful stale-version rebuild in `shared_textures.rs`):
    - `shared/textures.pack`: **235.4 MiB** (285 textures, 8 chunks; saved **390.1 MB** across 7 maps)
    - `shared/effects.pack`: **34.7 MiB** (`the_effects_pack_reads_as_it_did_byte_by_byte` ok)
    - `shared/viewmodel.pack`: **259.5 MiB** (64 items, 10 gloves)
  - 7-map Pack v5 pool stats (`nades-pack --shared-textures`, `just doctor` clean, 0 missing textures):

    | Map | Size (MiB) | Complex (illum) | Parallax (cube) | Wet | FxMasks | EnvMaps (SH) | Lights (o/b/r, shd) | 2048 px | Shared | Missing |
    |---|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|
    | `de_nuke` | 752.6 | 496 (23) | 0 (0) | 0 | 11 | 93 (93) | 15 (0/15/0, 14) | 67 | 52/701 | 0 |
    | `de_cache` | 1,733.4 | 187 (15) | 47 (17) | 76 | 2 | 65 (65) | 0 (0/0/0, 0) | 236 | 52/583 | 0 |
    | `de_inferno` | 1,855.7 | 104 (29) | 9 (0) | 0 | 6 | 116 (116) | 6 (1/5/0, 6) | 165 | 56/823 | 0 |
    | `de_ancient` | 1,511.8 | 13 (6) | 0 (0) | 259 | 2 | 82 (82) | 6 (0/6/0, 6) | 138 | 10/297 | 0 |
    | `de_anubis` | 624.9 | 269 (5) | 0 (0) | 0 | 80 | 59 (59) | 1 (0/1/0, 1) | 59 | 213/491 | 0 |
    | `de_mirage` | 387.9 | 215 (4) | 0 (0) | 0 | 8 | 58 (58) | 0 (0/0/0, 0) | 17 | 31/477 | 0 |
    | `de_dust2` | 751.2 | 597 (1) | 0 (0) | 0 | 59 | 43 (43) | 2 (0/2/0, 2) | 130 | 198/501 | 0 |

- **Phase 2 Measured (`uv run bench/twin.py --runs 5 --frames 90 --sizes 1280x720,2880x1800`, `.runs/twin-20261206-223801/`, `vm.loadavg` 10.88–12.69):**
  - **Offscreen frame time (`1280×720`, `median_ms`, v1 / Low / Medium / High / Ultra):**
    - `inferno_water`: 3.661 / **1.970** / 2.890 / 2.810 / **3.140** ms
    - `nuke_indoor`: 1.528 / 2.390 / 2.880 / 3.070 / **3.210** ms
    - `cache_windows`: 2.541 / **1.930** / **2.270** / 2.760 / **2.840** ms
    - `cache_courtyard`: 2.710 / **2.080** / **2.500** / 2.970 / **3.110** ms
  - **Offscreen frame time (`2880×1800` Retina, `median_ms`, v1 / Low / Medium / High / Ultra — all < 16.7 ms 60 fps):**
    - `inferno_water`: 5.453 / **3.800** / 6.070 / 9.970 / **11.360** ms
    - `nuke_indoor`: 1.985 / 3.130 / 5.660 / 9.710 / **10.740** ms
    - `cache_windows`: 4.046 / **3.550** / 5.260 / 11.040 / **12.220** ms
    - `cache_courtyard`: 4.195 / **4.110** / 5.140 / 12.140 / **10.980** ms
  - **3-tier single-pack VRAM (`Low 512 px` / `Medium+High 1024 px` / `Ultra 2048 px` MB):**
    `de_inferno` 945.1 / 1,282.5 / 1,895.7 (−50%) · `de_cache` 756.8 / 1,032.8 / 1,846.9 (−59%) · `de_ancient` 886.1 /
    1,054.9 / 1,534.9 (−42%) · `de_dust2` 502.8 / 667.9 / 941.7 (−47%) · `de_anubis` 528.9 / 695.3 / 820.1 (−36%) ·
    `de_nuke` 508.3 / 704.1 / 798.1 (−36%) · `de_mirage` 326.0 / 371.1 / 422.1 (−23%).
- **Phase 3 — Production Cutover (`crates/render`, `crates/sandbox`, `crates/control`, `crates/mcp`):**
  - **Unified shaders & upload:** promoted `quality.rs`, `upload.rs` (mip-offset slicing + Metal zero-copy `buffer_over`,
    paced uploads, cross-map shared GPU texture cache, chunked Windows/Linux fallback), and `shaders/*.wgsl` into
    `crates/render/`. Retired legacy `crates/render/src/map.wgsl` and the temporary `crates/twin/` crate
    (**−1,800 net LOC**); promoted `--debug shaded|ao|normals|depth|albedo|ibl|lights` and `--setpos`/`--setang`
    offscreen benchmarking directly onto `nades-sandbox`, and renamed `bench/twin.py` → `bench/quality.py`.
  - **Full simulator parity:** wired dynamic throw `PointLight` (Lambert/π) into `lighting.wgsl`; ran `ThrowLayer`
    scene draws (arcs, bounce/landing marks, flying grenade models, flash stars, GPU-skinned POV viewmodels) in Pass 4
    matching active MSAA (`1×`/`4×`) with depth-only re-resolve (`resolve_depth_msaa4` / `resolve_depth_1x`) whenever
    forward depth writers run (`writes_depth()`) or on `Low`; unified Pass 5 fire flipbooks/ground patches (`throw.wgsl`)
    and Pass 6 volumetric smoke (`smoke.wgsl`) onto single-sample `R32Float` `resolved_depth`; scoped `SharedPipelines`
    per `QualityConfig` with `Resident::set_quality` for live preset switching; kept simulation, collider, and effects off
    the first frame and skipped MSAA/normal/AO/refract-copy allocations on `Low`.
  - **CLI, UI & MCP wiring:** added `--quality low|medium|high|ultra` (default `ultra`), `NADES_SANDBOX_QUALITY` env
    override, persisted quality in `state.json`, and a live Quality selector in `--ui`; added `nades_control::Quality`,
    `AppState.quality`, `RenderResponse.quality`, and optional backward-compatible `quality` on `app_start`,
    `view_render`, `video_render`, `lineup_render`, and `VideoRequest` without altering `scene.rs` v1/v2.
- **Phase 3 Measured & Verified (`High` initial cutover verification before switching default to `Ultra`, `NADES_SANDBOX_STATE` on scratch file):**
  - **Startup & steady offscreen (`bench/startup.py`, `.runs/startup-20261206-230939/`, `de_cache`, heavy load 21.15–24.41):**
    `frame:presented` median **205.51 ms** (`loaded` 175.99 ms, `window` 140.42 ms, `first_gpu` 27.09 ms), `window:visible`
    median **251.27 ms** (best 203.89 ms); under lighter load during MCP verify: `loaded` **135.1 ms**, `frame:presented`
    **172.2 ms** (≤ 200 ms SPEC §9 target), `window:visible` **229.3 ms**. Steady offscreen `2880×1800` median
    **10.68 ms** (p95 17.96 ms, load 16.61–19.78; 9.04 ms at load 9.8–10.6). Peak footprint **2,311.1 MB**, visible
    footprint **2,193.8 MB** (GPU 1,849.7 MB), max RSS **249.4 MB** (matching SPEC §9 M4 baseline despite 1.7 GB Pack v5
    on disk thanks to the `High` 1024 px mip cap).
  - **7-map resident session at `High`:** all 7 Pack v5 maps resident simultaneously within the 8,589.9 MB SPEC §9
    budget — GPU ledger **6,985 MB**, physical footprint **7,619 MB**, peak **8,172 MB** (colliders 0.8–10.5 ms each).
  - **MCP & visual checks:** `nades-mcp --example verify` **23/23 checks passed** (stopping at macOS display-occluded
    `frame_capture`), plus headless stdio JSON-RPC `view_render` (`quality: "low"` vs `"ultra"` on `de_cache`) and
    `lineup_render` (`quality: "ultra"` MP4 7.95 MB + 5 stills on `de_mirage`). Visual pixel audit confirmed smoke depth
    clipping (`High` 4× & `Low` 1×), molotov/incendiary flames + dynamic fire light, HE/flash bursts + arcs, and v2
    player POV viewmodels remaining un-fogged inside thick smoke; `nv12_vs_ffmpeg` 0 byte diffs across 24 cases;
    `cargo test --release --workspace`, ignored GPU/pack/packer tests, `clippy -D warnings`, `just check-windows`, and
    `just format-check` all passed.

## S76 · HE grenades break and refill smoke clouds

An HE grenade detonating inside or near an active smoke cloud now carves a temporary wall-occluded sightline through the
volumetric smoke and refills from the edges inward over ~2–3 s (fully sealed by 4.8 s), paired with deterministic HE
fireball, dust, and spark sprites (issue #13).

- **Why:** Previously every throw was simulated and rendered in isolation: each smoke baked a static 32³ RGBA8 volume
  once, and an HE drew only a 0.25 s glow sprite in Pass 4 before Pass 6 raymarched smoke over it. On real CS2 rounds
  such as `huNter-`'s Outside Yard HE on `de_nuke` (detonating 40.2 u from `magixx`'s smoke 1 and 173.5 u from smoke 3),
  the Yard smoke wall stayed completely solid.
- **Design:**
  - **Scene-level pairing without breaking single-throw caching (`crates/sandbox/src/sim.rs`):** `Built` stays cached
    per throw (`key(t)` unchanged); `sim::show()` pairs active smokes with overlapping HEs (`cloud_blasts`, up to
    `MAX_BLASTS = 4` per cloud, prioritizing active blasts when more than 4 hit one cloud). An HE detonating more than
    `BLAST_PRE_WINDOW` (0.15 s) before a smoke popped does not retroactively carve it.
  - **Cached 32³ wall-occlusion mask (`crates/scene/src/smoke.rs`):** `blast_mask()` casts direct LOS rays against the
    map `Collider` (`!collider.blocked(origin, dir, dist - 1.0)`, lifting the blast origin 4 u off a resting surface) on
    open voxels within blast reach, runs one open-only smoothing pass that explicitly tests thin walls between adjacent
    open voxels so blasts never leak across walls, and copies exposure into solid floor voxels only where no adjacent
    open voxel is occluded. Packed as 32³ RGBA8 (one channel per blast slot), lazily allocated and cached per cloud on
    `Composite` under `mask_key` (zero extra memory or GPU uploads for standalone smokes).
  - **Sub-voxel volumetric carving & edge-inward refill (`crates/render/src/smoke.rs`, `smoke.wgsl`):** `SmokeUniform`
    (`SMOKE_STRIDE` 256 → 512 B) passes up to 4 blasts to `blast_at()` inside `smoke.wgsl` (early-outing immediately
    when `blast_meta.x == 0`). Evaluating the cavity in world space inside `cloud_at(p, uvw)` automatically generates
    3D shading normals along the torn cavity walls and avoids 20-unit voxel staircasing:
    - Core radius `BLAST_RADIUS = 195 u`, transition `BLAST_FEATHER = 48 u`, bounding cutoff `BLAST_INFLUENCE = 260 u`
      (tuned to CS2's ~200 u opened cavity / ~245 u feather; opens the primary smoke and bites cleanly into overlapping
      adjacent smokes without erasing distant clouds).
    - Shockwave opening `smoothstep(0.0, 0.10, dt)`, hold to `0.45 s`, then edge-inward shrinking radius via
      `smoothstep(0.45, 4.8, dt)^1.8` (`BLAST_DURATION = 4.8 s`) with 3D swirling noise warp (`46..76 u` amplitude),
      residual floor rising from `0.02` → `1.0`, brief outward rim compression (`0..0.80 s`), and fiery amber-orange
      internal blast light scattering on the torn smoke rim (`0..0.45 s`).
  - **HE detonation presentation (`crates/scene/src/fire.rs`, `crates/render/src/throw.rs`):** `he_burst_sprites()`
    adds deterministic fireball puffs (0–0.38 s), warm flash billows (0–0.20 s), rapid outward blast dust clearing by
    0.72 s (fast enough to avoid one-way dust obstruction during the peek), and sparks (0–0.85 s), alongside a tighter
    core `GlowInstance` (`105..175 u`, `[20, 7.5, 2] * on^3`) so close chase cameras do not white out.
- **Measured & Verified:**
  - **Visuals (`de_nuke`):** `huNter-` Yard HE blows open the center of `magixx`'s 3-smoke wall down to asphalt,
    revealing the yellow Main doorway, Red Container, and active molotov behind the wall before organically closing over
    ~4.8 s; first-person POV shows amber internal scatter at `+0.06 s` and a clear sightline onto Red Container through
    `+1.4 s`; A-Main open-vs-concrete-wall check confirms zero leakage through solid walls; staggered 2-HE test confirms
    independent multi-slot carving and refill.
  - **Determinism:** standalone smoke (`t = 15.0 s`), Nuke Yard 3-smoke + HE break (`t = 17.12 s`), and 2-HE multi-blast
    (`t = 6.20 s`) offscreen renders are byte-identical across runs.
  - **Offscreen frame time (`de_nuke` Yard 3 smokes at `2880×1800` Ultra, 3 alternated pairs of 90 frames, `vm.loadavg`
    26.0–26.5):** `9.65–9.96 ms` median before blast (0 blasts) vs `11.61–12.02 ms` during active blast (+1.9 ms across
    3 stacked 5K clouds); standalone smokes hit the zero-cost early-out path.
  - **Checks:** `cargo test --release --workspace`, targeted `-- --ignored` (`nades-render`, `nades-sandbox`,
    `nades-scene`), `cargo clippy --release --workspace --all-targets -- -D warnings`, `just format-check`,
    `just check-windows`, and `nv12_vs_ffmpeg` (0 byte diffs) all pass. `scene.rs` v1/v2 contract unchanged.

## S77 · Mid-round CS2 game-state visualization (Scene v3, tactical layer, joint multi-smoke & fire depth ordering)

Full mid-round CS2 game states — all 10 players with health/flashed/weapon tracks, C4 bomb state, round & bomb clocks,
extinguished or unignited molotovs/incendiaries, overlapping multi-smoke walls, fire in front of smoke, multi-point
dynamic throw lighting, and zone-level tactical cameras — are now first-class across `nades-control`, `nades-demo`,
`nades-scene`, `nades-render`, `nades-sandbox`, and `nades-mcp` while preserving full backwards compatibility with Scene
v1/v2 and keeping `nades-sandbox`/`nades-mcp` independent of `awpy` and `nades-demo`.

- **Scene v3 & Tactical Video Contract (`crates/control/src/scene.rs`, `crates/control/src/video.rs`):**
  - Bumped `nades_control::scene::VERSION` to `3` (reads v1–v3, refuses 0 or >3), raised `MAX_START = 200.0` and
    `MAX_SAMPLES = 8192` to cover full CS2 rounds with post-plant play.
  - Added per-throw optional `side: Option<Side>`, `effect_duration: Option<f64>` (`0..=60` s), and `ignites: Option<bool>`
    (defaults to `true`) with helpers `effective_side()` and `ignites_ground()`.
  - Added top-level optional `players: Vec<ScenePlayer>` (max 16; `WorldPlayerSample` with feet/eye/pitch/yaw/alive/health/flashed/weapon
    and `ScenePlayer::at(t)`), `bomb: Vec<BombSample>` (max 4096; `BombState::{Carried, Dropped, Planting, Planted, Defused, Exploded}`
    and `bomb_at(samples, t)`), and `round: Option<RoundMeta>` (`round_remaining(t)`, `bomb_remaining(t)`).
  - Added `ShotMove::OrbitPoint` and `ShotMove::Overview` (both supporting throw-less player scenes) and optional
    `tactical`, `flash_hold_seconds` (default 2.0 s when `tactical`), `show_players`, `xray_players`, and `show_hud`
    fields on `VideoRequest`.
- **Demo Extraction & Round/Window Export (`crates/demo/`):**
  - Fixed incendiary vs molotov classification via `CMolotovProjectile::m_bIsIncGrenade`, matched fires 1-to-1 to
    `awpy::Fire` to emit exact `effect_duration` (extinguished fires) or `ignites: Some(false)` (airburst / unignited),
    recorded `awpy::Smoke` lifetimes (`effect_duration`), populated `side` on all throws, and disambiguated rounds.
  - Added `nades-demo rounds <demo.dem> [--json]` and `nades-demo round <demo.dem> --round N [--at S|--from A --to B]`
    producing compact Scene v3 files with all 10 players (16 Hz + exact state-change ticks for death, damage, weapon
    switches, and flash-blind decay), bomb state transitions, and live round/score/team metadata.
- **Renderer Upgrades (`crates/render/`):**
  - **Multi-point dynamic lights (`MAX_THROW_LIGHTS = 8`):** `FrameEffects` carries up to 8 dynamic throw point lights
    evaluated in `lighting.wgsl` (early-outing when `point_meta.x == 0`).
  - **T vs CT smoke tinting:** `SmokeFrame.tint` applies subtle CS2 team color multipliers (`TINT_T = [1.05, 1.00, 0.92]`,
    `TINT_CT = [0.92, 0.97, 1.05]`, `TINT_NEUTRAL = [1.0, 1.0, 1.0]`).
  - **Joint multi-smoke raymarching (`smoke.rs`, `smoke_multi.wgsl`):** overlapping clouds are clustered into connected
    components of up to `MAX_CLUSTER_CLOUDS = 4` and raymarched jointly in a single interleaved pass with density-weighted
    order-independent shading, per-cloud tints and HE blast masks, eliminating overlap seams and orbit draw-order pops
    while keeping standalone clouds on the fast `smoke.wgsl` path.
  - **Fire-in-front-of-smoke & HE-hole depth ordering (`map.rs`, `post.rs`, `smoke.rs`, `throw.rs`):** smoke passes write
    reversed-Z opaque-front depth (`R16Float` `SMOKE_DEPTH_FORMAT`, hardware `Max`, `0.0` in HE holes/open air); when
    effects are present, `post.hdr` blits to `scene_resolved` and `ThrowLayer::draw_effects` runs post-smoke against
    `max(scene_depth, smoke_depth)` with smooth 6 u feathering.
  - **3D Tactical Markers & HUD Glyphs (`throw.rs`, `hud.rs`):** `ThrowLayer::set_tactical` draws alive player figures
    (torso capsule, head sphere, facing cone, pulsing flashed halo crown), dead ground crosses, pulsing planted/dropped
    bomb beacons + ground rings, fading 3D flash stars + shock-rings, and post-smoke `mesh_xray` silhouettes visible only
    where occluded behind walls or thick smoke (so players visible through HE blast holes render solid). Extended `hud.rs`
    5×7 font with punctuation glyphs.
- **Simulator, Cameras, CLI & MCP (`crates/scene/`, `crates/sandbox/`, `crates/mcp/`):**
  - **Fire extinguishment & dynamic smoke-extinguishes-fire (`crates/scene/src/fire.rs`, `crates/sandbox/src/sim.rs`):**
    `ignites_ground() == false` skips fire generation (`stage.fire = None`); `effect_duration` sets flame/fire end
    times (`stage.duration = dur + AFTERMATH`) and smoke `cloud.hold_seconds = (dur - 2.5).max(0.5)`. For simulated fires
    without an explicit `effect_duration`, `sim::show()` dynamically checks overlapping active smokes within 145 u with
    clear `Collider` LOS and caps the fire via `Fire::capped((smoke_det + 0.2 - fire_det).max(0.0))` before `set_moment`
    and `light_at`.
  - **Multi-lights, tints, tactical 3D & HUD (`sim.rs`, `hud.rs`, `offscreen.rs`, `app.rs`):** `sim::show()` sorts up to
    8 active effect lights, tints smokes by `effective_side()`, feeds `ThrowLayer::set_tactical` (skipping the POV player
    to avoid head-clipping), and `sim::tactical_hud()` renders the top-center round/bomb/score/alive pill, vertically
    de-overlapped projected 3D player nameplates with `BLIND` badges, and bottom-left scenario caption.
  - **Tactical cameras & CLI/MCP (`shot.rs`, `offscreen.rs`, `main.rs`, `crates/mcp/`):** implemented `ShotMove::OrbitPoint`
    (with optional FOV and high-camera 6-axis wall clearance + LOS) and `ShotMove::Overview` (auto-framing throws + alive
    players from an unobstructed elevated vantage), added `--tactical`, `--flash-hold`, `--players`/`--no-players`,
    `--xray`/`--no-xray`, `--hud`/`--no-hud`, and `--frame-active` CLI flags, and exposed matching optional backwards-compatible
    fields on MCP `video_render` (`VideoParams`) and `view_render` (`SceneShot`).
  - **Agent workflow skill (`.agents/skills/game-state/SKILL.md`):** documents scouting tight simultaneous-utility
    windows (`nades-demo rounds`/`round`, DuckDB `-dark-mode` tip), overview-first framing centered on the primary
    utility landing zone, pre-video `--tactical` still checks, H.264 `yuv420p` rendering recipes, and the visual defect
    checklist.




//! A pack's map on the GPU, drawn with the CS2 Forward+ 6-pass frame graph (`shaders/*.wgsl`,
//! then `post.wgsl` through [`crate::post`]):
//!
//! 1. **Sky & 3D skybox** (`sky`, `sky_draws`, optional `sky_effects`).
//! 2. **Depth + octahedral view-space normal prepass** (`Medium`/`High`/`Ultra`, with sharpened
//!    4× MSAA alpha-to-coverage on `High`/`Ultra`) for zero opaque PBR overdraw and clean AO.
//! 3. **Compute MSAA/1× resolve + Intel XeGTAO** (`Medium` half-res; `High`/`Ultra` full-res),
//!    modulating indirect diffuse and specular occlusion only.
//! 4. **Forward PBR map + throw scene pass** (`Equal`-Z when prepass ran; `csgo_environment_blend`
//!    with `F_WETNESS` puddles, `csgo_complex`/`csgo_vertexlitgeneric` PBR/emissive/detail,
//!    `csgo_simple_3layer_parallax` windows, `EnvMapArray` indoor cubemaps, indoor direct lights
//!    with 4-channel shadow masks, dynamic throw point light, plus `ThrowLayer::draw_scene` arcs,
//!    flying grenades, flash stars, and first-person POV viewmodels) with hardware MSAA resolve.
//! 5. **Transparent & fire pass** on single-sample resolved HDR + resolved depth: Beer-Lambert
//!    refractive `csgo_water_fancy`, Schlick Fresnel `csgo_glass`, `csgo_effects`, and
//!    `ThrowLayer::draw_effects` fire ground patches & flipbook flames.
//! 6. **Volumetric smoke composite** ([`crate::smoke`]) and **CS2 post-processing**
//!    ([`crate::post`]: exposure reduction, 4-level compute bloom, tone curve, 3D LUT).

use std::collections::HashMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::{Arc, Mutex, OnceLock};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use nades_pack::Pack;
use nades_pack::scene::{
    AlphaMode, Bounds, CubemapFog, DetailMode, Draw, EnvMapVolume, GradientFog, IndexFormat, Light, LightKind, Lightmaps, Material, Metalness, Scene, Semantic, Shading, UvEncoding,
};
use nades_pack::shared_textures::SharedTextures;
use wgpu::util::DeviceExt as _;

use crate::post::{self, HDR_FORMAT};
use crate::quality::{Quality, QualityConfig};
use crate::smoke::{Composite, Pong, SMOKE_DEPTH_FORMAT, SmokeLight};
use crate::throw::{ThrowLayer, ThrowTargets, to_scene};
use crate::upload;
use crate::view::{INCH, SkyPlacement, View};

pub use crate::upload::{buffer_over, create_texture};

/// The depth buffer's format. Depth is reversed: 1 at the near plane, 0 at the far one.
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// An absent stream or texture, in slots and materials.
const NONE: u32 = u32::MAX;

// Material.info.z flags (matches shaders/common.wgsl)
const MODEL_TINT_1: u32 = 1;
const NEW_BLENDING: u32 = 8;
const UV2_1: u32 = 16;
const RGB_NORMAL_1: u32 = 128;
const ADDITIVE: u32 = 1024;
const MASK_1: u32 = 2048;
const DOUBLE_SIDED: u32 = 16384;
const MAT_FOLIAGE: u32 = 32768;
const MAT_WATER: u32 = 65536;
const MAT_GLASS: u32 = 131072;
const ENV_WETNESS: u32 = 1 << 18;
const COMPLEX_METAL_COLOR_A: u32 = 1 << 19;
const COMPLEX_METAL_TEX_G: u32 = 1 << 20;
const COMPLEX_SELF_ILLUM: u32 = 1 << 21;
const COMPLEX_SELF_ILLUM_MONO: u32 = 1 << 22;
const COMPLEX_TINT_MASK: u32 = 1 << 23;
const COMPLEX_SPEC_DIRECT: u32 = 1 << 24;
const COMPLEX_SPEC_INDIRECT: u32 = 1 << 25;
const COMPLEX_DETAIL_MONO: u32 = 1 << 26;
const COMPLEX_UV2_SELF_ILLUM: u32 = 1 << 27;
const COMPLEX_UV2_TINT_MASK: u32 = 1 << 28;
const COMPLEX_UV2_DETAIL: u32 = 1 << 29;
const COMPLEX_UV2_DETAIL_MASK: u32 = 1 << 30;
const COMPLEX_VLG_SRGB_OVERLAY: u32 = 1 << 31;

// IndoorLight.light_info.z flags (matches shaders/common.wgsl)
const LIGHT_RENDER_DIFFUSE: u32 = 1 << 0;
const LIGHT_RENDER_SPECULAR: u32 = 1 << 1;
const LIGHT_SPOT_CONE: u32 = 1 << 2;
const LIGHT_BARN_ORTHO: u32 = 1 << 3;

/// One drawn instance, as `shaders/common.wgsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Slot {
    world: [f32; 16],
    /// The world matrix's inverse transpose: three columns, each padded to four floats.
    normal_matrix: [f32; 12],
    /// Offsets in 4-byte words into the Geometry section, or [`NONE`].
    positions: u32,
    uv0: u32,
    uv1: u32,
    lightmap: u32,
    frames: u32,
    colors: u32,
    paint: u32,
    material: u32,
    probe_offset: u32,
    probe_count: u32,
    /// bit 0: uv0 is Float32 (else Unorm16); bit 1: uv1 is Float32.
    uv_flags: u32,
    _pad1: u32,
    uv0_xform: [f32; 4],
    uv1_xform: [f32; 4],
    env_offset: u32,
    env_count: u32,
    light_offset: u32,
    light_count: u32,
}

/// A material, as `shaders/common.wgsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuMaterial {
    tex0: [u32; 4],
    tex1: [u32; 4],
    tex2: [u32; 4],
    info: [u32; 4],
    factor: [f32; 4],
    tint: [f32; 4],
    tint2: [f32; 4],
    uv: [[f32; 4]; 6],
    adjust: [[f32; 4]; 9],
    tint_adjust: [[f32; 4]; 9],
    layer_a: [[f32; 4]; 3],
    layer_b: [[f32; 4]; 3],
    layer_c: [[f32; 4]; 3],
    fade: [f32; 4],
    fresnel: [f32; 4],
    effects: [f32; 4],
    masks: [[f32; 4]; 3],
    facing: [[f32; 4]; 2],
    facing_range: [f32; 4],
    tex3: [u32; 4],
    tex4: [u32; 4],
    pbr: [f32; 4],
    emissive: [f32; 4],
    emissive2: [f32; 4],
    parallax_blur: [f32; 4],
}

/// Maximum dynamic throw point lights (fires, flashes, HEs) evaluated per frame.
pub const MAX_THROW_LIGHTS: usize = 8;

/// `shaders/common.wgsl`'s Frame: what one pass (the map's, or the 3D skybox's) draws with.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct FrameUniform {
    view_proj: [f32; 16],
    inverse_view_proj: [f32; 16],
    view: [f32; 16],
    eye: [f32; 4],
    sun_dir: [f32; 4],
    sun_color: [f32; 4],
    lightmaps: [u32; 4],
    sky: [f32; 4],
    sky_info: [f32; 4],
    fog_gradient: [f32; 4],
    fog_gradient_exp: [f32; 4],
    fog_gradient_color: [f32; 4],
    fog_cube: [f32; 4],
    fog_cube_height: [f32; 4],
    fog_cube_color: [f32; 4],
    screen: [f32; 4],
    shadow_mask: [f32; 4],
    probe_info: [f32; 4],
    quality_flags: [u32; 4],
    point_meta: [u32; 4],
    points: [[f32; 4]; MAX_THROW_LIGHTS],
    point_colors: [[f32; 4]; MAX_THROW_LIGHTS],
    point_falloffs: [[f32; 4]; MAX_THROW_LIGHTS],
}

/// One light probe volume, as `shaders/common.wgsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuProbeVolume {
    to_local: [f32; 16],
    atlas_scale: [f32; 4],
    atlas_offset: [f32; 4],
    border_min: [f32; 4],
    border_max: [f32; 4],
    inverse_edge: [f32; 4],
    bounds_extend: [f32; 4],
}

/// One parallax-corrected indoor cubemap volume (`EnvMapArray`).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuEnvMapVolume {
    to_local: [f32; 16],
    box_mins: [f32; 4],
    box_maxs: [f32; 4],
    proj_mins: [f32; 4],
    proj_maxs: [f32; 4],
    inv_edge: [f32; 4],
    normalization_sh: [f32; 4],
    env_info: [u32; 4],
}

/// One indoor direct light (`light_omni2`, `light_barn`, `light_rect`).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuIndoorLight {
    pos_range: [f32; 4],
    color_skirt: [f32; 4],
    dir_param: [f32; 4],
    right_param: [f32; 4],
    shape: [f32; 4],
    extra: [f32; 4],
    light_info: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct GtaoUniform {
    dims: [f32; 4],
    proj: [f32; 4],
    radius: [f32; 4],
    counts: [u32; 4],
}

/// How a draw's fragments reach the target.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Stage {
    Opaque,
    Mask,
    Blend,
    Additive,
    Water,
    Glass,
    Effects,
    EffectsAdditive,
}

/// What a draw's pipeline depends on.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    stage: Stage,
    double_sided: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct PrepassKey {
    mask: bool,
    double_sided: bool,
}

/// Optional diagnostic visualization mode (`NADES_DEBUG` or `--debug`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugView {
    #[default]
    Shaded,
    Ao,
    Normals,
    Depth,
    Albedo,
    Ibl,
    Lights,
}

static DEBUG_VIEW: OnceLock<DebugView> = OnceLock::new();

impl std::str::FromStr for DebugView {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "shaded" | "none" => Ok(DebugView::Shaded),
            "ao" => Ok(DebugView::Ao),
            "normals" | "normal" => Ok(DebugView::Normals),
            "depth" => Ok(DebugView::Depth),
            "albedo" => Ok(DebugView::Albedo),
            "ibl" | "cubemaps" => Ok(DebugView::Ibl),
            "lights" => Ok(DebugView::Lights),
            other => Err(format!("unknown debug view '{other}' (expected shaded, ao, normals, depth, albedo, ibl, lights)")),
        }
    }
}

impl DebugView {
    pub fn as_u32(self) -> u32 {
        match self {
            DebugView::Shaded => 0,
            DebugView::Ao => 1,
            DebugView::Normals => 2,
            DebugView::Depth => 3,
            DebugView::Albedo => 4,
            DebugView::Ibl => 5,
            DebugView::Lights => 6,
        }
    }

    /// Installs a process-wide CLI `--debug` override before the first render.
    pub fn set_default(view: Self) {
        let _ = DEBUG_VIEW.set(view);
    }

    /// Reads the CLI `--debug` override or optional `NADES_DEBUG` environment variable once per process.
    pub fn from_env() -> Self {
        *DEBUG_VIEW.get_or_init(|| {
            std::env::var("NADES_DEBUG")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(DebugView::Shaded)
        })
    }
}

fn classify_stage(m: &Material) -> Stage {
    if m.shader == "csgo_water_fancy.vfx" {
        return Stage::Water;
    }
    if m.shader == "csgo_glass.vfx" {
        return Stage::Glass;
    }
    match (&m.shading, m.alpha) {
        (Shading::Effects(e), _) => {
            if e.additive {
                Stage::EffectsAdditive
            } else {
                Stage::Effects
            }
        }
        (Shading::Unlit { additive: true }, _) => Stage::Additive,
        (_, AlphaMode::Blend) => Stage::Blend,
        (_, AlphaMode::Mask { .. }) => Stage::Mask,
        (_, AlphaMode::Opaque) => Stage::Opaque,
    }
}

/// One frustum-cullable draw entry (map or skybox).
struct DrawItem {
    center: Vec3,
    half: Vec3,
    key: Key,
    format: wgpu::IndexFormat,
    indices: std::ops::Range<u32>,
    slots: std::ops::Range<u32>,
}

/// Six reversed-Z WebGPU clip planes (pointing inward) for conservative AABB frustum culling.
struct Frustum {
    planes: [(Vec3, f32, Vec3); 6],
    disabled: bool,
}

impl Frustum {
    fn from_view_proj(vp: Mat4) -> Self {
        static NO_CULL: OnceLock<bool> = OnceLock::new();
        let disabled = *NO_CULL.get_or_init(|| std::env::var_os("NADES_NO_CULL").is_some());
        let r0 = vp.row(0);
        let r1 = vp.row(1);
        let r2 = vp.row(2);
        let r3 = vp.row(3);
        let raw = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2];
        let planes = raw.map(|p: Vec4| {
            let n = Vec3::new(p.x, p.y, p.z);
            (n, p.w, n.abs())
        });
        Self { planes, disabled }
    }

    #[inline]
    fn intersects(&self, center: Vec3, half: Vec3) -> bool {
        if self.disabled {
            return true;
        }
        for &(n, d, abs_n) in &self.planes {
            if n.dot(center) + d + abs_n.dot(half) < 0.0 {
                return false;
            }
        }
        true
    }
}

/// Opened `<packs>/shared/textures.pack` mapped once per process for zero-copy shared texture uploads.
pub struct SharedTextureSource {
    pub pack: &'static Pack,
    pub table: SharedTextures,
    pub index: HashMap<[u64; 2], usize>,
}

impl SharedTextureSource {
    pub fn open(pack: &'static Pack) -> Result<Arc<Self>, nades_pack::PackError> {
        let table = pack.shared_textures()?;
        let index = table.index();
        Ok(Arc::new(Self { pack, table, index }))
    }
}

/// One pass's camera-independent constants.
#[derive(Clone, Copy)]
struct PassLight {
    lightmaps: Option<Lightmaps>,
    shadow_width: f32,
    fog: FogValues,
    probes: usize,
    env_maps: usize,
    indoor_lights: usize,
}

/// The fog of one pass, as `shaders/common.wgsl`'s Frame holds it (`render/fog.ts` `fogValues`).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct FogValues {
    pub gradient: [f32; 4],
    pub gradient_exp: [f32; 4],
    pub gradient_color: [f32; 4],
    pub cube: [f32; 4],
    pub cube_height: [f32; 4],
    pub cube_color: [f32; 4],
}

/// Fog authored in the map's units, in a pass's space: distances × `distance`, heights h × `distance` + `height`.
#[derive(Clone, Copy, Debug)]
pub struct FogSpace {
    pub distance: f32,
    pub height: f32,
}

pub const WORLD_SPACE: FogSpace = FogSpace { distance: 1.0, height: 0.0 };

/// The fog values for one space: `gradient` is the env_gradient_fog this pass draws with, the cubemap fog always the
/// map's; `sky_face` is the sky cube's face width, which sets how blurred its haziest colour is.
pub fn fog_values(gradient: Option<&GradientFog>, cube: Option<&CubemapFog>, space: FogSpace, sky_face: u32) -> FogValues {
    let d = |x: f32| x * space.distance;
    let h = |x: f32| x * space.distance + space.height;
    let mut v = FogValues {
        gradient: [0.0, 1.0, 0.0, 0.0],
        gradient_exp: [1.0, 1.0, 0.0, 0.0],
        cube: [0.0, 0.0, 0.0, 1.0],
        cube_height: [1.0, 0.0, 0.0, 0.0],
        cube_color: [1.0, 0.0, 0.0, 0.0],
        ..Default::default()
    };
    if let Some(g) = gradient.filter(|g| g.end > g.start) {
        let start = d(g.start);
        let scale = 1.0 / (d(g.end) - start);
        let (mut height_scale, mut height_bias) = (0.0, 1.0);
        if g.height && g.height_start != g.height_end {
            height_scale = 1.0 / (h(g.height_start) - h(g.height_end));
            height_bias = -h(g.height_end) * height_scale;
        }
        v.gradient = [-start * scale, height_bias, scale, height_scale];
        v.gradient_exp = [g.falloff, if g.height { g.vertical_exponent } else { 1.0 }, 0.0, 0.0];
        v.gradient_color = [g.color[0], g.color[1], g.color[2], g.max_opacity];
    }
    if let Some(f) = cube.filter(|f| f.end > f.start && sky_face > 0) {
        let start = d(f.start);
        let scale = 1.0 / (d(f.end) - start);
        v.cube = [-start * scale, scale, f.lod_bias, f.falloff];
        // the blurriest sky: three mips above one texel of a face
        let max_lod = ((sky_face as f32).log2() - 3.0).max(0.0);
        v.cube_height = [1.0, 0.000_001, 0.0, max_lod];
        if f.height && f.height_end - f.height_start > 0.0 {
            let height_start = h(f.height_start);
            let height_scale = 1.0 / (height_start - h(f.height_end));
            v.cube_height = [1.0 - height_start * height_scale, height_scale, f.height_exponent, max_lod];
        }
        v.cube_color = [f.sky_scale, f.max_opacity, 0.0, 0.0];
    }
    v
}

/// Prepass / XeGTAO targets allocated only on presets where `quality.uses_ao()` is true.
struct AoTargets {
    ao_size: (u32, u32),
    normal_view: wgpu::TextureView,
    gtao_uniform: wgpu::Buffer,
    resolve_group: wgpu::BindGroup,
    gtao_main_group: wgpu::BindGroup,
    gtao_denoise_group: wgpu::BindGroup,
}

/// The targets for one frame size: MSAA/resolved HDR color, depth, optional prepass/XeGTAO/refract
/// buffers, smoke composite ping-pong targets, throw depth binding, and post-processing.
pub struct Targets {
    pub post: post::Targets,
    /// Single-sample resolved HDR scene color (written directly when MSAA=1, or hardware-resolved when MSAA=4).
    scene_resolved: wgpu::Texture,
    scene_resolved_view: wgpu::TextureView,
    /// Multisampled HDR scene color (present only when MSAA=4).
    scene_msaa_view: Option<wgpu::TextureView>,
    /// Copy of opaque resolved scene color sampled by refractive water & glass (only when needed).
    scene_copy: Option<wgpu::Texture>,
    /// Hardware depth buffer matching `quality.msaa_samples`.
    depth_view: wgpu::TextureView,
    /// Single-sample resolved reversed-Z depth (`R32Float`) shared by XeGTAO, water/glass, fire, and smoke.
    resolved_depth_view: wgpu::TextureView,
    /// Depth-only resolve bind group (always allocated; cheap on Low and for throw depth sync).
    resolve_depth_group: wgpu::BindGroup,
    /// Prepass + XeGTAO targets (None on Low: saves ~145+ MB at Retina resolution).
    ao: Option<AoTargets>,
    /// Forward PBR read group (ao_tex, resolved_depth, resolved_normal).
    ao_read_group: wgpu::BindGroup,
    /// Transparent pass group (scene_copy, resolved_depth, ao_tex).
    refract_group: wgpu::BindGroup,
    /// Scene color + resolved depth as the smoke composite reads them.
    scene_group: wgpu::BindGroup,
    /// Single-sample smoke opaque-front reversed-Z depth (`R16Float`, written by Pass 6 smoke, read by post-smoke fire/X-ray).
    smoke_depth_view: wgpu::TextureView,
    /// Resolved depth + zero smoke placeholder for fire/X-ray when no smoke ran.
    throw: ThrowTargets,
    /// Resolved depth + `smoke_depth_view` for fire/X-ray composited after smoke.
    throw_with_smoke: ThrowTargets,
    /// Ping-pong targets for 2+ disjoint smoke clusters.
    pong: Pong,
    /// True when post-processing reads `post.hdr_view`; false when it reads `scene_resolved_view` directly.
    use_hdr: std::cell::Cell<bool>,
}

impl Targets {
    pub fn size(&self) -> (u32, u32) {
        self.post.size
    }
}

/// Preset-specific compute pipelines and layouts for Depth+Normal resolve and XeGTAO (omitted on Low).
struct SharedAo {
    prepass_shader: wgpu::ShaderModule,
    resolve_layout: wgpu::BindGroupLayout,
    resolve_pipeline: wgpu::ComputePipeline,
    gtao_layout: wgpu::BindGroupLayout,
    gtao_main_pipeline: wgpu::ComputePipeline,
    gtao_denoise_pipeline: wgpu::ComputePipeline,
}

/// Shader modules, layouts, pipelines, samplers, static textures, and the cross-map GPU texture cache
/// shared across every resident map of one [`QualityConfig`] so background opens avoid recompiling WGSL
/// modules and never duplicate shared `pak01` textures in VRAM.
pub struct SharedPipelines {
    quality: QualityConfig,
    map_shader: wgpu::ShaderModule,
    transparent_shader: wgpu::ShaderModule,
    frame_layout: wgpu::BindGroupLayout,
    ao_read_layout: wgpu::BindGroupLayout,
    refract_layout: wgpu::BindGroupLayout,
    resolve_depth_layout: wgpu::BindGroupLayout,
    resolve_depth_pipeline: wgpu::ComputePipeline,
    ao: Option<SharedAo>,
    post: Arc<post::SharedPost>,
    smoke: Arc<crate::smoke::SharedSmoke>,
    throw: Arc<crate::throw::SharedThrow>,
    white: wgpu::TextureView,
    white_ao: wgpu::TextureView,
    noise: wgpu::TextureView,
    material_sampler: wgpu::Sampler,
    clamp_sampler: wgpu::Sampler,
    shared_source: Option<Arc<SharedTextureSource>>,
    shared_textures: Mutex<HashMap<[u64; 2], wgpu::Texture>>,
}

impl SharedPipelines {
    pub fn quality(&self) -> QualityConfig {
        self.quality
    }
}

/// Dynamic per-frame render counters recorded during [`Map::render_scene`] and [`Map::render_composite_samples`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Map draw calls actually submitted after frustum culling (sky + forward + transparent).
    pub submitted_draws: u32,
    /// Map triangles submitted in shaded passes (excluding depth prepass).
    pub submitted_triangles: u64,
    /// Map draw calls skipped by frustum culling (forward + transparent).
    pub culled_draws: u32,
    /// Opaque/mask draw calls submitted in the depth+normal prepass.
    pub prepass_draws: u32,
    /// Jittered volumetric smoke composite samples rendered on the last frame.
    pub smoke_samples: u32,
}

/// Lock-free storage for the last frame's [`FrameStats`] on [`Map`].
#[derive(Default)]
struct FrameStatsCell {
    submitted_draws: std::sync::atomic::AtomicU32,
    submitted_triangles: std::sync::atomic::AtomicU64,
    culled_draws: std::sync::atomic::AtomicU32,
    prepass_draws: std::sync::atomic::AtomicU32,
    smoke_samples: std::sync::atomic::AtomicU32,
}

impl FrameStatsCell {
    fn store_scene(&self, submitted_draws: u32, submitted_triangles: u64, culled_draws: u32, prepass_draws: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        self.submitted_draws.store(submitted_draws, Relaxed);
        self.submitted_triangles.store(submitted_triangles, Relaxed);
        self.culled_draws.store(culled_draws, Relaxed);
        self.prepass_draws.store(prepass_draws, Relaxed);
        self.smoke_samples.store(0, Relaxed);
    }

    fn store_smoke_samples(&self, samples: u32) {
        self.smoke_samples.store(samples, std::sync::atomic::Ordering::Relaxed);
    }

    fn load(&self) -> FrameStats {
        use std::sync::atomic::Ordering::Relaxed;
        FrameStats {
            submitted_draws: self.submitted_draws.load(Relaxed),
            submitted_triangles: self.submitted_triangles.load(Relaxed),
            culled_draws: self.culled_draws.load(Relaxed),
            prepass_draws: self.prepass_draws.load(Relaxed),
            smoke_samples: self.smoke_samples.load(Relaxed),
        }
    }
}

pub struct Map {
    /// This map's own number in the process: targets made for one map are not another's.
    pub id: u64,
    /// Active quality preset configuration.
    pub quality: QualityConfig,
    /// What it holds on the GPU: its textures as the GPU allocated them, and its geometry.
    pub gpu_bytes: u64,
    pub draws: usize,
    pub triangles: u64,
    pub water_draws: usize,
    pub glass_draws: usize,
    pub env_map_count: usize,
    pub indoor_light_count: usize,
    shared: Arc<SharedPipelines>,
    scene_group: wgpu::BindGroup,
    map_frame: (wgpu::Buffer, wgpu::BindGroup),
    sky_frame: (wgpu::Buffer, wgpu::BindGroup),
    sky_draws: Vec<DrawItem>,
    sky_effects: Vec<DrawItem>,
    opaque_draws: Vec<DrawItem>,
    blend_draws: Vec<DrawItem>,
    water_glass_draws: Vec<DrawItem>,
    effect_draws: Vec<DrawItem>,
    prepass_pipelines: HashMap<PrepassKey, wgpu::RenderPipeline>,
    map_pipelines: HashMap<Key, wgpu::RenderPipeline>,
    sky_map_pipelines: HashMap<Key, wgpu::RenderPipeline>,
    sky_effect_pipelines: HashMap<Key, wgpu::RenderPipeline>,
    transparent_pipelines: HashMap<Key, wgpu::RenderPipeline>,
    sky_pipeline: wgpu::RenderPipeline,
    geometry: wgpu::Buffer,
    map_light: PassLight,
    sky_light: PassLight,
    sun: Option<nades_pack::scene::Sun>,
    sky: Option<(nades_pack::scene::Sky, f32, f32)>,
    placement: Option<SkyPlacement>,
    post: post::Effects,
    /// Whether any effects, water, or scrolling emissive material on this map animates over time.
    animated_effects: bool,
    /// The composite pass and the shown smoke.
    pub composite: Composite,
    /// The shown throw's flight, bursts, viewmodel, and fire.
    pub throw: ThrowLayer,
    frame_stats: FrameStatsCell,
}

/// A point light an effect puts on the map, in Hammer units (three.js's PointLight in the web view).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointLight {
    pub at: Vec3,
    pub color: [f32; 3],
    /// Candela.
    pub intensity: f32,
    /// How far it reaches (Hammer units), and how it falls off.
    pub distance: f32,
    pub decay: f32,
}

/// What a frame draws of the scene's throws beyond what [`Map::throw`] and [`Map::composite`] hold: the effects' lights
/// on the map (up to [`MAX_THROW_LIGHTS`]), and how many jittered frames the target has averaged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameEffects {
    /// Legacy single strongest effect light; combined with `lights` (deduplicated) up to [`MAX_THROW_LIGHTS`].
    pub light: Option<PointLight>,
    /// Simultaneous dynamic effect lights (multiple fires, flashes, HEs), evaluated up to [`MAX_THROW_LIGHTS`].
    pub lights: Vec<PointLight>,
    pub accumulated: u32,
}

impl FrameEffects {
    /// Collects active point lights from `light` and `lights` (deduplicating exact matches and skipping zero-intensity
    /// lights), capped at [`MAX_THROW_LIGHTS`].
    fn active_lights(&self) -> Vec<PointLight> {
        let mut out = Vec::with_capacity(self.lights.len().saturating_add(1).min(MAX_THROW_LIGHTS));
        if let Some(l) = self.light
            && l.intensity > 0.0
        {
            out.push(l);
        }
        for &l in &self.lights {
            if out.len() >= MAX_THROW_LIGHTS {
                break;
            }
            if l.intensity > 0.0 && !out.contains(&l) {
                out.push(l);
            }
        }
        out
    }
}

impl Map {
    /// Puts `scene` on the GPU from `pack` at default [`Quality::Ultra`] quality.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        shared_source: Option<Arc<SharedTextureSource>>,
        output: wgpu::TextureFormat,
        mark: &(dyn Fn(&'static str) + Sync),
    ) -> Self {
        Self::new_with_quality(device, queue, pack, scene, shared_source, output, Quality::default().config(), mark)
    }

    /// Puts `scene` on the GPU from `pack` with an explicit [`QualityConfig`].
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_quality(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        shared_source: Option<Arc<SharedTextureSource>>,
        output: wgpu::TextureFormat,
        quality: QualityConfig,
        mark: &(dyn Fn(&'static str) + Sync),
    ) -> Self {
        Self::build(device, queue, pack, scene, shared_source, output, quality, mark, false, None)
    }

    /// As [`Map::new_with_quality`], paced for a map opened beside a window's frames.
    #[allow(clippy::too_many_arguments)]
    pub fn new_paced(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        shared_source: Option<Arc<SharedTextureSource>>,
        output: wgpu::TextureFormat,
        quality: QualityConfig,
        mark: &(dyn Fn(&'static str) + Sync),
    ) -> Self {
        Self::build(device, queue, pack, scene, shared_source, output, quality, mark, true, None)
    }

    /// As [`Map::new_paced`], reusing shader modules, compute pipelines, samplers, static textures
    /// and the cross-map GPU shared texture cache from an already-opened map ([`Map::shared`]).
    pub fn new_paced_shared(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        output: wgpu::TextureFormat,
        shared: Arc<SharedPipelines>,
        mark: &(dyn Fn(&'static str) + Sync),
    ) -> Self {
        let source = shared.shared_source.clone();
        let quality = shared.quality;
        Self::build(device, queue, pack, scene, source, output, quality, mark, true, Some(shared))
    }

    /// Pipelines, layouts, samplers and static textures that another map on the same device can reuse.
    pub fn shared(&self) -> Arc<SharedPipelines> {
        self.shared.clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        shared_source: Option<Arc<SharedTextureSource>>,
        output: wgpu::TextureFormat,
        quality: QualityConfig,
        mark: &(dyn Fn(&'static str) + Sync),
        paced: bool,
        existing: Option<Arc<SharedPipelines>>,
    ) -> Self {
        let count = scene.textures.len().max(1) as u32;
        let uses_ao = quality.uses_ao();
        let msaa = quality.msaa_samples;

        // Collect unique 6-face layer2_cubemap textures for Shading::Parallax into a compact Cube binding array.
        let mut parallax_cube_order: Vec<u32> = Vec::new();
        let mut parallax_cube_map: HashMap<u32, u32> = HashMap::new();
        for m in &scene.materials {
            if let Shading::Parallax(p) = &m.shading
                && let Some(ti) = p.layer2_cubemap
                && !parallax_cube_map.contains_key(&ti)
            {
                let slot = parallax_cube_order.len() as u32;
                parallax_cube_order.push(ti);
                parallax_cube_map.insert(ti, slot);
            }
        }
        let parallax_cube_count = parallax_cube_order.len().max(1) as u32;

        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene"),
            entries: &[
                storage(0, wgpu::ShaderStages::VERTEX),
                storage(1, wgpu::ShaderStages::VERTEX),
                storage(2, wgpu::ShaderStages::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::D2, true),
                    count: NonZeroU32::new(count),
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::Cube, true),
                    count: None,
                },
                sampler(5),
                sampler(6),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::D2, true),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::D3, true),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 9,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::D3, true),
                    count: None,
                },
                storage(10, wgpu::ShaderStages::FRAGMENT),
                storage(11, wgpu::ShaderStages::FRAGMENT),
                storage(12, wgpu::ShaderStages::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 13,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::CubeArray, true),
                    count: None,
                },
                storage(14, wgpu::ShaderStages::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 15,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: texture_type(wgpu::TextureViewDimension::Cube, true),
                    count: NonZeroU32::new(parallax_cube_count),
                },
            ],
        });

        let (frame_owned, ao_read_owned, refract_owned, resolve_depth_owned, resolve_owned, gtao_owned) = if existing.is_none() {
            let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("frame"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(std::mem::size_of::<FrameUniform>() as u64),
                    },
                    count: None,
                }],
            });
            let ao_read_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("ao read"),
                entries: &[
                    wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, true), count: None },
                    wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                    wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                ],
            });
            let refract_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("refract"),
                entries: &[
                    wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, true), count: None },
                    wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                    wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, true), count: None },
                ],
            });
            let resolve_depth_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("resolve depth"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Depth,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: msaa > 1,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::StorageTexture {
                            access: wgpu::StorageTextureAccess::WriteOnly,
                            format: wgpu::TextureFormat::R32Float,
                            view_dimension: wgpu::TextureViewDimension::D2,
                        },
                        count: None,
                    },
                ],
            });
            let resolve_layout = uses_ao.then(|| {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("resolve"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Depth,
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: msaa > 1,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: msaa > 1,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::StorageTexture {
                                access: wgpu::StorageTextureAccess::WriteOnly,
                                format: wgpu::TextureFormat::R32Float,
                                view_dimension: wgpu::TextureViewDimension::D2,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 3,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::StorageTexture {
                                access: wgpu::StorageTextureAccess::WriteOnly,
                                format: HDR_FORMAT,
                                view_dimension: wgpu::TextureViewDimension::D2,
                            },
                            count: None,
                        },
                    ],
                })
            });
            let gtao_layout = uses_ao.then(|| {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("gtao"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: NonZeroU64::new(std::mem::size_of::<GtaoUniform>() as u64),
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::COMPUTE, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                        wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::COMPUTE, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                        wgpu::BindGroupLayoutEntry {
                            binding: 3,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::StorageTexture {
                                access: wgpu::StorageTextureAccess::WriteOnly,
                                format: HDR_FORMAT,
                                view_dimension: wgpu::TextureViewDimension::D2,
                            },
                            count: None,
                        },
                    ],
                })
            });
            (Some(frame_layout), Some(ao_read_layout), Some(refract_layout), Some(resolve_depth_layout), resolve_layout, gtao_layout)
        } else {
            (None, None, None, None, None, None)
        };

        let frame_layout = existing.as_ref().map(|s| &s.frame_layout).or(frame_owned.as_ref()).expect("frame layout");
        let ao_read_layout = existing.as_ref().map(|s| &s.ao_read_layout).or(ao_read_owned.as_ref()).expect("ao read layout");
        let refract_layout = existing.as_ref().map(|s| &s.refract_layout).or(refract_owned.as_ref()).expect("refract layout");
        let resolve_depth_layout = existing.as_ref().map(|s| &s.resolve_depth_layout).or(resolve_depth_owned.as_ref()).expect("resolve depth layout");

        let prepass_pl = uses_ao.then(|| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("prepass"),
                bind_group_layouts: &[Some(frame_layout), Some(&scene_layout)],
                immediate_size: 0,
            })
        });
        let map_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("map"),
            bind_group_layouts: &[Some(frame_layout), Some(&scene_layout), Some(ao_read_layout)],
            immediate_size: 0,
        });
        let transparent_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("transparent"),
            bind_group_layouts: &[Some(frame_layout), Some(&scene_layout), Some(refract_layout)],
            immediate_size: 0,
        });

        // Collect only the exact pipeline keys actually used by this map's draws and skybox.
        let mut map_keys: Vec<Key> = Vec::new();
        let mut transparent_keys: Vec<Key> = Vec::new();
        let mut prepass_keys: Vec<PrepassKey> = Vec::new();
        for d in &scene.draws {
            let m = &scene.materials[d.material as usize];
            let k = Key { stage: classify_stage(m), double_sided: m.double_sided };
            match k.stage {
                Stage::Opaque | Stage::Mask => {
                    map_keys.push(k);
                    if uses_ao {
                        prepass_keys.push(PrepassKey { mask: k.stage == Stage::Mask, double_sided: k.double_sided });
                    }
                }
                Stage::Blend | Stage::Additive => map_keys.push(k),
                Stage::Water | Stage::Glass | Stage::Effects | Stage::EffectsAdditive => transparent_keys.push(k),
            }
        }
        let mut sky_map_keys: Vec<Key> = Vec::new();
        let mut sky_effect_keys: Vec<Key> = Vec::new();
        if let Some(skybox) = &scene.skybox {
            for d in &skybox.draws {
                let m = &scene.materials[d.material as usize];
                let k = Key { stage: classify_stage(m), double_sided: m.double_sided };
                match k.stage {
                    Stage::Opaque | Stage::Mask => {
                        if uses_ao {
                            sky_map_keys.push(k);
                        } else {
                            map_keys.push(k);
                        }
                    }
                    Stage::Blend | Stage::Additive => map_keys.push(k),
                    Stage::Water | Stage::Glass | Stage::Effects | Stage::EffectsAdditive => sky_effect_keys.push(k),
                }
            }
        }
        map_keys.sort_by_key(|k| (k.stage, k.double_sided));
        map_keys.dedup();
        transparent_keys.sort_by_key(|k| (k.stage, k.double_sided));
        transparent_keys.dedup();
        prepass_keys.sort_by_key(|k| (k.mask, k.double_sided));
        prepass_keys.dedup();
        sky_map_keys.sort_by_key(|k| (k.stage, k.double_sided));
        sky_map_keys.dedup();
        sky_effect_keys.sort_by_key(|k| (k.stage, k.double_sided));
        sky_effect_keys.dedup();

        let uploads = upload::planned_uploads(scene, quality.max_texture_size);
        let shared_post = existing.as_ref().filter(|s| s.post.output() == output).map(|s| s.post.clone());
        let shared_smoke = existing.as_ref().map(|s| s.smoke.clone());
        let shared_throw = existing.as_ref().map(|s| s.throw.clone());
        let shared_cache_opt = existing.as_ref().map(|s| &s.shared_textures);

        let existing_ref = existing.as_ref();
        let (map_pl_ref, transparent_pl_ref, prepass_pl_ref, uploads_ref) = (&map_pl, &transparent_pl, prepass_pl.as_ref(), &uploads);
        let (resolve_owned_ref, gtao_owned_ref) = (resolve_owned.as_ref(), gtao_owned.as_ref());
        let (map_keys_ref, sky_map_keys_ref, transparent_keys_ref, sky_effect_keys_ref, prepass_keys_ref) =
            (&map_keys, &sky_map_keys, &transparent_keys, &sky_effect_keys, &prepass_keys);

        // Compile shader modules and pipelines concurrently across threads while the loader thread
        // immediately maps geometry and submits GPU texture copies (keeping first-frame latency flat).
        let (
            (map_shader_owned, map_pipelines, sky_map_pipelines, sky_pipeline),
            (transparent_shader_owned, transparent_pipelines, sky_effect_pipelines),
            (prepass_shader_owned, prepass_pipelines),
            resolve_out,
            gtao_out,
            post,
            composite,
            mut throw,
            geometry,
            (textures, tex_bytes, newly_shared),
        ) = std::thread::scope(|s| {
            let map_job = s.spawn(move || {
                let owned = existing_ref.is_none().then(|| {
                    let src = format!("{}\n{}\n{}", include_str!("shaders/common.wgsl"), include_str!("shaders/lighting.wgsl"), include_str!("shaders/map.wgsl"));
                    device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("map"), source: wgpu::ShaderSource::Wgsl(src.into()) })
                });
                let module = existing_ref.map(|e| &e.map_shader).or(owned.as_ref()).expect("map shader");
                let (mp, smp, sky) = std::thread::scope(|inner| {
                    let mp: Vec<_> = map_keys_ref.iter().map(|&k| inner.spawn(move || (k, make_map_pipeline(device, map_pl_ref, module, k, msaa, uses_ao)))).collect();
                    let smp: Vec<_> = sky_map_keys_ref.iter().map(|&k| inner.spawn(move || (k, make_map_pipeline(device, map_pl_ref, module, k, msaa, false)))).collect();
                    let sky = make_sky_pipeline(device, map_pl_ref, module, msaa);
                    (
                        mp.into_iter().map(|h| h.join().expect("map pipeline thread")).collect::<HashMap<_, _>>(),
                        smp.into_iter().map(|h| h.join().expect("sky map pipeline thread")).collect::<HashMap<_, _>>(),
                        sky,
                    )
                });
                (owned, mp, smp, sky)
            });

            let transparent_job = s.spawn(move || {
                let owned = existing_ref.is_none().then(|| {
                    let src = format!("{}\n{}\n{}", include_str!("shaders/common.wgsl"), include_str!("shaders/lighting.wgsl"), include_str!("shaders/transparent.wgsl"));
                    device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("transparent"), source: wgpu::ShaderSource::Wgsl(src.into()) })
                });
                let module = existing_ref.map(|e| &e.transparent_shader).or(owned.as_ref()).expect("transparent shader");
                let (tp, sep) = std::thread::scope(|inner| {
                    let tp: Vec<_> = transparent_keys_ref.iter().map(|&k| inner.spawn(move || (k, make_transparent_pipeline(device, transparent_pl_ref, module, k, quality, 1)))).collect();
                    let sep: Vec<_> = sky_effect_keys_ref.iter().map(|&k| inner.spawn(move || (k, make_transparent_pipeline(device, transparent_pl_ref, module, k, quality, msaa)))).collect();
                    (
                        tp.into_iter().map(|h| h.join().expect("transparent pipeline thread")).collect::<HashMap<_, _>>(),
                        sep.into_iter().map(|h| h.join().expect("sky effect pipeline thread")).collect::<HashMap<_, _>>(),
                    )
                });
                (owned, tp, sep)
            });

            let prepass_job = s.spawn(move || {
                if !uses_ao {
                    return (None, HashMap::new());
                }
                let owned = existing_ref.is_none().then(|| {
                    let src = format!("{}\n{}", include_str!("shaders/common.wgsl"), include_str!("shaders/prepass.wgsl"));
                    device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("prepass"), source: wgpu::ShaderSource::Wgsl(src.into()) })
                });
                let module = existing_ref.and_then(|e| e.ao.as_ref()).map(|a| &a.prepass_shader).or(owned.as_ref()).expect("prepass shader");
                let pl = prepass_pl_ref.expect("prepass pipeline layout");
                let pp: HashMap<PrepassKey, wgpu::RenderPipeline> = std::thread::scope(|inner| {
                    let handles: Vec<_> = prepass_keys_ref.iter().map(|&pk| inner.spawn(move || (pk, make_prepass_pipeline(device, pl, module, pk, quality)))).collect();
                    handles.into_iter().map(|h| h.join().expect("prepass pipeline thread")).collect()
                });
                (owned, pp)
            });

            let resolve_job = s.spawn(move || {
                if existing_ref.is_some() {
                    return None;
                }
                let src = if msaa > 1 { include_str!("shaders/resolve_msaa4.wgsl") } else { include_str!("shaders/resolve_1x.wgsl") };
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("resolve"), source: wgpu::ShaderSource::Wgsl(src.into()) });
                let depth_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("resolve depth"),
                    bind_group_layouts: &[Some(resolve_depth_layout)],
                    immediate_size: 0,
                });
                let depth_entry = if msaa > 1 { "resolve_depth_msaa4" } else { "resolve_depth_1x" };
                let depth_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(depth_entry),
                    layout: Some(&depth_pl),
                    module: &module,
                    entry_point: Some(depth_entry),
                    compilation_options: Default::default(),
                    cache: None,
                });
                let full_pipe = resolve_owned_ref.map(|rl| {
                    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("resolve"), bind_group_layouts: &[Some(rl)], immediate_size: 0 });
                    let entry = if msaa > 1 { "resolve_msaa4" } else { "resolve_1x" };
                    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some(entry),
                        layout: Some(&pl),
                        module: &module,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        cache: None,
                    })
                });
                Some((depth_pipe, full_pipe))
            });

            let gtao_job = s.spawn(move || {
                let gl = gtao_owned_ref?;
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gtao"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/gtao.wgsl").into()) });
                let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("gtao"), bind_group_layouts: &[Some(gl)], immediate_size: 0 });
                let main = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("gtao_main"),
                    layout: Some(&pl),
                    module: &module,
                    entry_point: Some("gtao_main"),
                    compilation_options: Default::default(),
                    cache: None,
                });
                let denoise = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("gtao_denoise"),
                    layout: Some(&pl),
                    module: &module,
                    entry_point: Some("gtao_denoise"),
                    compilation_options: Default::default(),
                    cache: None,
                });
                Some((main, denoise))
            });

            let post_job = s.spawn(move || match shared_post {
                Some(sp) => post::Effects::with_shared(device, queue, &scene.post, sp),
                None => post::Effects::new(device, queue, &scene.post, output),
            });
            let composite_job = s.spawn(move || match shared_smoke {
                Some(ss) => Composite::with_shared(device, SmokeLight::of(scene.sun.as_ref()), ss),
                None => Composite::new(device, SmokeLight::of(scene.sun.as_ref())),
            });
            let throw_job = s.spawn(move || match shared_throw {
                Some(st) => ThrowLayer::with_shared(device, st),
                None => ThrowLayer::new(device, queue, msaa),
            });

            let geometry = upload::buffer_over(device, "geometry", pack.geometry(), wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE);
            mark("map:buffers");
            let uploaded = upload::upload_textures(device, queue, pack, &scene.chunks, uploads_ref, shared_source.as_deref(), shared_cache_opt, paced, quality.max_texture_size);
            mark("map:copies");

            let map_res = map_job.join().expect("map shader thread");
            let transparent_res = transparent_job.join().expect("transparent shader thread");
            let prepass_res = prepass_job.join().expect("prepass shader thread");
            let resolve_res = resolve_job.join().expect("resolve shader thread");
            let gtao_res = gtao_job.join().expect("gtao shader thread");
            let post = post_job.join().expect("post thread");
            let composite = composite_job.join().expect("composite thread");
            let throw = throw_job.join().expect("throw thread");
            mark("map:pipelines");
            (map_res, transparent_res, prepass_res, resolve_res, gtao_res, post, composite, throw, geometry, uploaded)
        });

        let gpu_bytes = geometry.size() + tex_bytes;

        let shared = match existing {
            Some(sp) => sp,
            None => {
                let (resolve_depth_pipeline, resolve_pipeline) = resolve_out.expect("resolve pipelines");
                let ao = if uses_ao {
                    let (gtao_main_pipeline, gtao_denoise_pipeline) = gtao_out.expect("gtao pipelines");
                    Some(SharedAo {
                        prepass_shader: prepass_shader_owned.expect("prepass shader"),
                        resolve_layout: resolve_owned.expect("resolve layout"),
                        resolve_pipeline: resolve_pipeline.expect("resolve pipeline"),
                        gtao_layout: gtao_owned.expect("gtao layout"),
                        gtao_main_pipeline,
                        gtao_denoise_pipeline,
                    })
                } else {
                    None
                };
                let white = device
                    .create_texture_with_data(
                        queue,
                        &wgpu::TextureDescriptor {
                            label: Some("white"),
                            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                            view_formats: &[],
                        },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        &[255; 4],
                    )
                    .create_view(&Default::default());
                let white_ao_bytes: [u16; 4] = [0x3c00, 0x3c00, 0x3c00, 0x3c00];
                let white_ao = device
                    .create_texture_with_data(
                        queue,
                        &wgpu::TextureDescriptor {
                            label: Some("white ao"),
                            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: HDR_FORMAT,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                            view_formats: &[],
                        },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        bytemuck::bytes_of(&white_ao_bytes),
                    )
                    .create_view(&Default::default());
                let noise = noise_texture(device, queue);
                let material_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("materials"),
                    address_mode_u: wgpu::AddressMode::Repeat,
                    address_mode_v: wgpu::AddressMode::Repeat,
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    mipmap_filter: wgpu::MipmapFilterMode::Linear,
                    anisotropy_clamp: quality.anisotropy,
                    ..Default::default()
                });
                let clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("lightmaps and sky"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    mipmap_filter: wgpu::MipmapFilterMode::Linear,
                    ..Default::default()
                });
                Arc::new(SharedPipelines {
                    quality,
                    map_shader: map_shader_owned.expect("map shader"),
                    transparent_shader: transparent_shader_owned.expect("transparent shader"),
                    frame_layout: frame_owned.expect("frame layout"),
                    ao_read_layout: ao_read_owned.expect("ao read layout"),
                    refract_layout: refract_owned.expect("refract layout"),
                    resolve_depth_layout: resolve_depth_owned.expect("resolve depth layout"),
                    resolve_depth_pipeline,
                    ao,
                    post: post.shared(),
                    smoke: composite.shared(),
                    throw: throw.shared(),
                    white,
                    white_ao,
                    noise,
                    material_sampler,
                    clamp_sampler,
                    shared_source,
                    shared_textures: Mutex::new(newly_shared),
                })
            }
        };

        let views: Vec<wgpu::TextureView> = scene
            .textures
            .iter()
            .zip(&textures)
            .map(|(t, tex)| if t.layers > 1 || t.volume { shared.white.clone() } else { tex.create_view(&Default::default()) })
            .collect();
        let volume_view = |t: Option<u32>| match t {
            Some(t) => textures[t as usize].create_view(&Default::default()),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some("no probes"),
                        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D3,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    &[0; 4],
                )
                .create_view(&Default::default()),
        };
        let probe_irradiance = volume_view(scene.probes.as_ref().map(|p| p.irradiance));
        let probe_shadows = volume_view(scene.probes.as_ref().and_then(|p| p.shadows));
        let probe_list = scene.probes.as_ref().map(|p| p.volumes.as_slice()).unwrap_or(&[]);
        let mut probe_volumes: Vec<GpuProbeVolume> = probe_list
            .iter()
            .map(|v| {
                let four = |a: [f32; 3]| [a[0], a[1], a[2], 0.0];
                GpuProbeVolume {
                    to_local: v.to_local,
                    atlas_scale: four(v.atlas_scale),
                    atlas_offset: four(v.atlas_offset),
                    border_min: four(v.border_min),
                    border_max: four(v.border_max),
                    inverse_edge: four(v.inverse_edge),
                    bounds_extend: four(v.bounds_extend),
                }
            })
            .collect();
        let probe_count = probe_volumes.len();
        if probe_volumes.is_empty() {
            probe_volumes.push(GpuProbeVolume::zeroed());
        }
        let probe_volumes_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("probe volumes"),
            contents: bytemuck::cast_slice(&probe_volumes),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let views_ref: Vec<&wgpu::TextureView> = if views.is_empty() { vec![&shared.white] } else { views.iter().collect() };
        let sky_view = match scene.sky {
            Some(sky) => textures[sky.texture as usize].create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() }),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some("no sky"),
                        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 6 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    &[0; 24],
                )
                .create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() }),
        };

        let env_cube_array = match &scene.env_maps {
            Some(em) => textures[em.texture as usize].create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::CubeArray),
                ..Default::default()
            }),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some("no env maps"),
                        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 6 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    &[0; 24],
                )
                .create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::CubeArray), ..Default::default() }),
        };
        let env_list: &[EnvMapVolume] = scene.env_maps.as_ref().map(|e| e.volumes.as_slice()).unwrap_or(&[]);
        let env_last_mip = scene.env_maps.as_ref().map_or(0.0, |e| scene.textures[e.texture as usize].mips.len().saturating_sub(1) as f32);
        let mut gpu_env_maps: Vec<GpuEnvMapVolume> = env_list.iter().map(|v| gpu_env_map(v, env_last_mip)).collect();
        let env_map_count = gpu_env_maps.len();
        let mut gpu_indoor_lights: Vec<GpuIndoorLight> = scene.lights.iter().map(gpu_indoor_light).collect();
        let indoor_light_count = gpu_indoor_lights.len();

        let parallax_cube_views: Vec<wgpu::TextureView> = parallax_cube_order
            .iter()
            .map(|&ti| textures[ti as usize].create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() }))
            .collect();
        let parallax_cube_views_ref: Vec<&wgpu::TextureView> = if parallax_cube_views.is_empty() { vec![&sky_view] } else { parallax_cube_views.iter().collect() };

        let all: Vec<&Draw> = scene.all_draws().collect();
        let map_draw_count = scene.draws.len();
        let (slots, mut slot_lists) = slots_with_volumes(&all, map_draw_count, pack.geometry(), probe_list, env_list, &scene.lights);
        if slot_lists.is_empty() {
            slot_lists.push(0);
        }
        if gpu_env_maps.is_empty() {
            gpu_env_maps.push(GpuEnvMapVolume::zeroed());
        }
        if gpu_indoor_lights.is_empty() {
            gpu_indoor_lights.push(GpuIndoorLight::zeroed());
        }
        let slots_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("slots"),
            contents: bytemuck::cast_slice(&slots),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let slot_lists_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("slot lists"),
            contents: bytemuck::cast_slice(&slot_lists),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let env_maps_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("env maps"),
            contents: bytemuck::cast_slice(&gpu_env_maps),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let indoor_lights_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("indoor lights"),
            contents: bytemuck::cast_slice(&gpu_indoor_lights),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let materials_vec: Vec<GpuMaterial> = scene.materials.iter().map(|m| gpu_material(m, scene, &parallax_cube_map)).collect();
        let materials_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("materials"),
            contents: bytemuck::cast_slice(&materials_vec),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let scene_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene"),
            layout: &scene_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: slots_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: geometry.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: materials_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureViewArray(&views_ref) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&sky_view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&shared.material_sampler) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&shared.clamp_sampler) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&shared.noise) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&probe_irradiance) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(&probe_shadows) },
                wgpu::BindGroupEntry { binding: 10, resource: probe_volumes_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: slot_lists_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: env_maps_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::TextureView(&env_cube_array) },
                wgpu::BindGroupEntry { binding: 14, resource: indoor_lights_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 15, resource: wgpu::BindingResource::TextureViewArray(&parallax_cube_views_ref) },
            ],
        });

        let make_frame = |label: &str| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: std::mem::size_of::<FrameUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &shared.frame_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
            });
            (buffer, group)
        };
        let map_frame = make_frame("map frame");
        let sky_frame = make_frame("sky frame");

        let aabb_of = |d: &Draw| {
            let mn = Vec3::from_array(d.bounds.min);
            let mx = Vec3::from_array(d.bounds.max);
            ((mn + mx) * 0.5, (mx - mn) * 0.5)
        };
        let mut opaque_draws = Vec::new();
        let mut blend_draws = Vec::new();
        let mut water_glass_draws = Vec::new();
        let mut effect_draws = Vec::new();
        let mut water_draws = 0usize;
        let mut glass_draws = 0usize;
        let mut slot = 0u32;
        for d in &scene.draws {
            let m = &scene.materials[d.material as usize];
            let k = Key { stage: classify_stage(m), double_sided: m.double_sided };
            let (first, format) = index_range(d);
            let instances = d.instance_count();
            let (center, half) = aabb_of(d);
            let item = DrawItem { center, half, key: k, format, indices: first..first + d.index_count, slots: slot..slot + instances };
            slot += instances;
            match k.stage {
                Stage::Opaque | Stage::Mask => opaque_draws.push(item),
                Stage::Blend | Stage::Additive => blend_draws.push(item),
                Stage::Water => {
                    water_draws += 1;
                    water_glass_draws.push(item);
                }
                Stage::Glass => {
                    glass_draws += 1;
                    water_glass_draws.push(item);
                }
                Stage::Effects | Stage::EffectsAdditive => effect_draws.push(item),
            }
        }
        opaque_draws.sort_by_key(|d| (d.key.stage, d.key.double_sided, matches!(d.format, wgpu::IndexFormat::Uint32)));

        let mut sky_draws = Vec::new();
        let mut sky_effects = Vec::new();
        if let Some(skybox) = &scene.skybox {
            for d in &skybox.draws {
                let m = &scene.materials[d.material as usize];
                let k = Key { stage: classify_stage(m), double_sided: m.double_sided };
                let (first, format) = index_range(d);
                let instances = d.instance_count();
                let (center, half) = aabb_of(d);
                let item = DrawItem { center, half, key: k, format, indices: first..first + d.index_count, slots: slot..slot + instances };
                slot += instances;
                match k.stage {
                    Stage::Opaque | Stage::Mask | Stage::Blend | Stage::Additive => sky_draws.push(item),
                    _ => sky_effects.push(item),
                }
            }
        }
        mark("map:bundle");

        throw.toward_sun = composite.light.toward_sun;
        let sky_face = scene.sky.map_or(0, |s| scene.textures[s.texture as usize].width);
        let shadow_width = |l: Option<Lightmaps>| l.and_then(|l| l.shadows).map_or(0.0, |t| scene.textures[t as usize].width as f32);
        let map_light = PassLight {
            lightmaps: scene.lightmaps,
            shadow_width: shadow_width(scene.lightmaps),
            fog: fog_values(scene.post.gradient_fog.as_ref(), scene.post.fog.as_ref(), WORLD_SPACE, sky_face),
            probes: probe_count,
            env_maps: env_map_count,
            indoor_lights: indoor_light_count,
        };
        let placement = scene.skybox.as_ref().map(|k| {
            let origin = Vec3::from_array(k.origin);
            let radius = k.draws.iter().flat_map(|d| [d.bounds.min, d.bounds.max]).map(|c| Vec3::from_array(c).distance(origin)).fold(0.0f32, f32::max);
            SkyPlacement { scale: k.scale, origin, reference: Vec3::from_array(k.reference), radius: radius * 1.8 }
        });
        let sky_light = match (&scene.skybox, &placement) {
            (Some(k), Some(p)) => {
                let space = FogSpace { distance: 1.0 / p.scale, height: p.origin.y - p.reference.y / p.scale };
                let gradient = k.gradient_fog.as_ref().or(scene.post.gradient_fog.as_ref());
                PassLight {
                    lightmaps: k.lightmaps,
                    shadow_width: shadow_width(k.lightmaps),
                    fog: fog_values(gradient, scene.post.fog.as_ref(), space, sky_face),
                    probes: 0,
                    env_maps: 0,
                    indoor_lights: 0,
                }
            }
            _ => PassLight { lightmaps: None, shadow_width: 0.0, fog: map_light.fog, probes: 0, env_maps: 0, indoor_lights: 0 },
        };
        let sky = scene.sky.map(|s| {
            let t = &scene.textures[s.texture as usize];
            (s, ((t.width as f32).log2() - 3.0).max(0.0), (t.mips.len() as f32 - 3.0).max(0.0))
        });
        let animated_effects = water_draws > 0
            || scene.all_draws().any(|d| match &scene.materials[d.material as usize].shading {
                Shading::Effects(e) => e.masks.iter().any(|m| m.is_some_and(|m| m[2] != 0.0 || m[3] != 0.0)),
                Shading::Complex(c) => c.self_illum.is_some_and(|si| si.scroll_speed[0] != 0.0 || si.scroll_speed[1] != 0.0),
                _ => false,
            });
        static MAPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: MAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            quality,
            gpu_bytes,
            draws: all.len(),
            triangles: all.iter().map(|d| d.triangles()).sum(),
            water_draws,
            glass_draws,
            env_map_count,
            indoor_light_count,
            shared,
            scene_group,
            map_frame,
            sky_frame,
            sky_draws,
            sky_effects,
            opaque_draws,
            blend_draws,
            water_glass_draws,
            effect_draws,
            prepass_pipelines,
            map_pipelines,
            sky_map_pipelines,
            sky_effect_pipelines,
            transparent_pipelines,
            sky_pipeline,
            geometry,
            map_light,
            sky_light,
            sun: scene.sun,
            sky,
            placement,
            post,
            animated_effects,
            composite,
            throw,
            frame_stats: FrameStatsCell::default(),
        }
    }

    /// Dynamic draw, culling, triangle, and smoke-sample counters from the most recently encoded frame.
    pub fn last_frame_stats(&self) -> FrameStats {
        self.frame_stats.load()
    }

    /// Whether any effects, water, or scrolling emissive material on this map animates over time.
    pub fn has_animated_effects(&self) -> bool {
        self.animated_effects
    }

    /// The targets for frames of `width`×`height` pixels.
    pub fn targets(&self, device: &wgpu::Device, queue: &wgpu::Queue, width: u32, height: u32) -> Targets {
        let size = (width.max(1), height.max(1));
        let msaa = self.quality.msaa_samples;

        let mk_tex = |label: &str, (w, h): (u32, u32), format: wgpu::TextureFormat, samples: u32, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };

        let scene_resolved = mk_tex(
            "scene resolved",
            size,
            HDR_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        );
        let scene_resolved_view = scene_resolved.create_view(&Default::default());
        let scene_msaa_view = (msaa > 1).then(|| mk_tex("scene msaa", size, HDR_FORMAT, msaa, wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default()));

        let needs_refract_copy = (self.quality.water_refraction && self.water_draws > 0) || (self.quality.glass_fresnel && self.glass_draws > 0);
        let scene_copy = needs_refract_copy.then(|| mk_tex("scene copy", size, HDR_FORMAT, 1, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST));
        let scene_copy_view = scene_copy.as_ref().map(|t| t.create_view(&Default::default()));

        let depth_view = mk_tex("depth", size, DEPTH_FORMAT, msaa, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let resolved_depth_view = mk_tex("resolved depth", size, wgpu::TextureFormat::R32Float, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());

        let resolve_depth_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("resolve depth"),
            layout: &self.shared.resolve_depth_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
            ],
        });

        let (ao, active_ao_view, active_normal_view) = if let Some(shared_ao) = &self.shared.ao {
            let ao_size = self.quality.ao_size(size.0, size.1);
            let normal_view = mk_tex("normal", size, wgpu::TextureFormat::Rgba8Unorm, msaa, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
            let resolved_normal_view = mk_tex("resolved normal", size, HDR_FORMAT, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
            let ao_raw_view = mk_tex("ao raw", ao_size, HDR_FORMAT, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
            let ao_final_view = mk_tex("ao final", ao_size, HDR_FORMAT, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
            let gtao_uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gtao params"),
                size: std::mem::size_of::<GtaoUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let resolve_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("resolve"),
                layout: &shared_ao.resolve_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&normal_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
                ],
            });
            let gtao_main_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gtao main"),
                layout: &shared_ao.gtao_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: gtao_uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&ao_raw_view) },
                ],
            });
            let gtao_denoise_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gtao denoise"),
                layout: &shared_ao.gtao_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: gtao_uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ao_raw_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&ao_final_view) },
                ],
            });
            (
                Some(AoTargets { ao_size, normal_view, gtao_uniform, resolve_group, gtao_main_group, gtao_denoise_group }),
                Some(ao_final_view),
                Some(resolved_normal_view),
            )
        } else {
            (None, None, None)
        };

        let ao_view_ref = active_ao_view.as_ref().unwrap_or(&self.shared.white_ao);
        let normal_view_ref = active_normal_view.as_ref().unwrap_or(&self.shared.white_ao);
        let copy_view_ref = scene_copy_view.as_ref().unwrap_or(&self.shared.white_ao);

        let ao_read_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ao read"),
            layout: &self.shared.ao_read_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(ao_view_ref) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(normal_view_ref) },
            ],
        });
        let refract_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("refract"),
            layout: &self.shared.refract_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(copy_view_ref) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(ao_view_ref) },
            ],
        });

        let post = self.post.targets(device, queue, size, &scene_resolved_view);
        let scene_group = self.composite.scene_group(device, &scene_resolved_view, &resolved_depth_view);
        let smoke_depth_view = mk_tex(
            "smoke depth",
            size,
            SMOKE_DEPTH_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        )
        .create_view(&Default::default());
        let throw = self.throw.targets(device, &resolved_depth_view);
        let throw_with_smoke = self.throw.targets_with_smoke(device, &resolved_depth_view, &smoke_depth_view);
        Targets {
            post,
            scene_resolved,
            scene_resolved_view,
            scene_msaa_view,
            scene_copy,
            depth_view,
            resolved_depth_view,
            resolve_depth_group,
            ao,
            ao_read_group,
            refract_group,
            scene_group,
            smoke_depth_view,
            throw,
            throw_with_smoke,
            pong: Pong::default(),
            use_hdr: std::cell::Cell::new(false),
        }
    }

    /// The map's sun (towards it, in Hammer units' axes), for what the throw lights with it.
    pub fn toward_sun(&self) -> Vec3 {
        self.composite.light.toward_sun
    }

    #[allow(clippy::too_many_arguments)]
    fn frame_uniform(
        &self,
        view: &View,
        aspect: f32,
        light: &PassLight,
        size: (u32, u32),
        seconds: f32,
        lights: &[PointLight],
        debug: DebugView,
        prepass_active: bool,
    ) -> FrameUniform {
        let view_mat = view.view();
        let view_proj = view.projection(aspect) * view_mat;
        let lightmaps = light.lightmaps.map_or([NONE; 4], |l| [l.irradiance, l.directional.unwrap_or(NONE), l.shadows.unwrap_or(NONE), u32::from(light.shadow_width > 4096.0)]);
        let sky_yaw = self.sky.as_ref().map_or(0.0, |(s, _, _)| s.yaw.to_radians());
        let (sky, sky_info) = match &self.sky {
            Some((s, max_lod, ambient)) => ([s.tint[0], s.tint[1], s.tint[2], sky_yaw], [1.0, *max_lod, *ambient, light.shadow_width]),
            None => ([1.0, 1.0, 1.0, 0.0], [0.0, 0.0, 0.0, light.shadow_width]),
        };
        let f = &light.fog;
        let mut points = [[0.0f32; 4]; MAX_THROW_LIGHTS];
        let mut point_colors = [[0.0f32; 4]; MAX_THROW_LIGHTS];
        let mut point_falloffs = [[1.0, INCH, 0.0, 0.0]; MAX_THROW_LIGHTS];
        let mut point_count = 0usize;
        for p in lights.iter().take(MAX_THROW_LIGHTS) {
            if p.intensity <= 0.0 {
                continue;
            }
            let at = to_scene(glam::DVec3::new(p.at.x.into(), p.at.y.into(), p.at.z.into()));
            points[point_count] = [at.x, at.y, at.z, p.intensity];
            point_colors[point_count] = [p.color[0], p.color[1], p.color[2], p.distance];
            point_falloffs[point_count] = [p.decay, INCH, 0.0, 0.0];
            point_count += 1;
        }
        FrameUniform {
            view_proj: view_proj.to_cols_array(),
            inverse_view_proj: view_proj.inverse().to_cols_array(),
            view: view_mat.to_cols_array(),
            eye: [view.eye.x, view.eye.y, view.eye.z, seconds],
            sun_dir: self.sun.map_or([0.0; 4], |s| [s.direction[0], s.direction[1], s.direction[2], 1.0]),
            sun_color: self.sun.map_or([0.0; 4], |s| [s.color[0], s.color[1], s.color[2], 0.0]),
            lightmaps,
            sky,
            sky_info,
            fog_gradient: f.gradient,
            fog_gradient_exp: f.gradient_exp,
            fog_gradient_color: f.gradient_color,
            fog_cube: f.cube,
            fog_cube_height: f.cube_height,
            fog_cube_color: f.cube_color,
            screen: [size.0 as f32, size.1 as f32, view.near, view.far],
            shadow_mask: std::array::from_fn(|c| if light.lightmaps.and_then(|l| l.sun_channel) == Some(c as u8) { 1.0 } else { 0.0 }),
            probe_info: [light.probes as f32, sky_yaw.cos(), sky_yaw.sin(), light.env_maps as f32],
            quality_flags: [self.quality.shader_flags(), debug.as_u32(), u32::from(prepass_active), light.indoor_lights as u32],
            point_meta: [point_count as u32, 0, 0, 0],
            points,
            point_colors,
            point_falloffs,
        }
    }

    /// Every pass of a frame from `view` up to the present pass: sky + 3D skybox, prepass + XeGTAO,
    /// map + throws, water/glass/effects/fire, smoke composite, exposure and bloom.
    pub fn render(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, seconds: f32, effects: &FrameEffects) {
        self.render_debug(queue, encoder, targets, view, seconds, effects, DebugView::from_env());
    }

    /// As [`Map::render`], with an explicit [`DebugView`] visualization override.
    #[allow(clippy::too_many_arguments)]
    pub fn render_debug(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, seconds: f32, effects: &FrameEffects, debug: DebugView) {
        self.render_scene_debug(queue, encoder, targets, view, seconds, effects, debug);
        if debug == DebugView::Shaded {
            self.render_composite(queue, encoder, targets, view, effects.accumulated);
        } else {
            targets.use_hdr.set(false);
        }
        self.render_post(encoder, targets);
    }

    /// The passes that do not depend on a smoke's jittered sample: sky, prepass + XeGTAO, map + throws,
    /// and transparent/fire pass into `targets`' resolved HDR color and resolved depth.
    pub fn render_scene(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, seconds: f32, effects: &FrameEffects) {
        self.render_scene_debug(queue, encoder, targets, view, seconds, effects, DebugView::from_env());
    }

    /// As [`Map::render_scene`], with an explicit [`DebugView`] mode.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene_debug(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, seconds: f32, effects: &FrameEffects, debug: DebugView) {
        let size = targets.size();
        let aspect = size.0 as f32 / size.1 as f32;
        let sky_view = self.placement.map_or(*view, |p| p.view(view));
        let frustum = Frustum::from_view_proj(view.view_proj(aspect));
        let uses_ao = self.quality.uses_ao();
        let msaa_active = targets.scene_msaa_view.is_some();

        let active_lights = effects.active_lights();
        queue.write_buffer(&self.map_frame.0, 0, bytemuck::bytes_of(&self.frame_uniform(view, aspect, &self.map_light, size, seconds, &active_lights, debug, uses_ao)));
        queue.write_buffer(&self.sky_frame.0, 0, bytemuck::bytes_of(&self.frame_uniform(&sky_view, aspect, &self.sky_light, size, seconds, &[], debug, false)));

        if let Some(ao) = &targets.ao {
            let tan_half_y = (view.fov_y * 0.5).tan();
            let tan_half_x = tan_half_y * aspect;
            let scale = if ao.ao_size.0 < size.0 { 2 } else { 1 };
            let gtao_params = GtaoUniform {
                dims: [size.0 as f32, size.1 as f32, ao.ao_size.0 as f32, ao.ao_size.1 as f32],
                proj: [tan_half_x, tan_half_y, view.near, view.far],
                radius: [self.quality.ao_radius_m, self.quality.ao_power, self.quality.ao_radius_m * 0.55, self.quality.ao_radius_m * 1.15],
                counts: [self.quality.ao_slices, self.quality.ao_steps, scale, 0],
            };
            queue.write_buffer(&ao.gtao_uniform, 0, bytemuck::bytes_of(&gtao_params));
        }

        let hdr_draw_view = targets.scene_msaa_view.as_ref().unwrap_or(&targets.scene_resolved_view);
        let (mut submitted_draws, mut submitted_triangles, mut culled_draws, mut prepass_draws) = (0u32, 0u64, 0u32, 0u32);
        let draw_tris = |d: &DrawItem| (d.indices.len() as u64 / 3) * (d.slots.len() as u64);

        // Pass 1: Sky & 3D Skybox into HDR target (matching active MSAA sample count).
        encoder.push_debug_group("sky");
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sky"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hdr_draw_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.sky_pipeline);
            pass.set_bind_group(0, &self.sky_frame.1, &[]);
            pass.set_bind_group(1, &self.scene_group, &[]);
            pass.set_bind_group(2, &targets.ao_read_group, &[]);
            pass.draw(0..3, 0..1);
            if !self.sky_draws.is_empty() {
                let (mut bound_key, mut bound_fmt) = (None, None);
                for d in &self.sky_draws {
                    if bound_key != Some(d.key) {
                        let pipe = self.sky_map_pipelines.get(&d.key).unwrap_or_else(|| &self.map_pipelines[&d.key]);
                        pass.set_pipeline(pipe);
                        bound_key = Some(d.key);
                    }
                    if bound_fmt != Some(d.format) {
                        pass.set_index_buffer(self.geometry.slice(..), d.format);
                        bound_fmt = Some(d.format);
                    }
                    pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
                    submitted_draws += 1;
                    submitted_triangles += draw_tris(d);
                }
            }
        }
        if debug == DebugView::Shaded && !self.sky_effects.is_empty() {
            {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("sky depth resolve"), timestamp_writes: None });
                cpass.set_pipeline(&self.shared.resolve_depth_pipeline);
                cpass.set_bind_group(0, &targets.resolve_depth_group, &[]);
                cpass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sky effects"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hdr_draw_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_bind_group(0, &self.sky_frame.1, &[]);
            pass.set_bind_group(1, &self.scene_group, &[]);
            pass.set_bind_group(2, &targets.refract_group, &[]);
            let (mut bound_key, mut bound_fmt) = (None, None);
            for d in &self.sky_effects {
                if bound_key != Some(d.key) {
                    pass.set_pipeline(&self.sky_effect_pipelines[&d.key]);
                    bound_key = Some(d.key);
                }
                if bound_fmt != Some(d.format) {
                    pass.set_index_buffer(self.geometry.slice(..), d.format);
                    bound_fmt = Some(d.format);
                }
                pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
                submitted_draws += 1;
                submitted_triangles += draw_tris(d);
            }
        }
        encoder.pop_debug_group();

        // Pass 2 & 3: Depth + Octahedral View-Normal Prepass -> Compute Resolve -> XeGTAO (Medium/High/Ultra).
        if let (Some(shared_ao), Some(ao)) = (&self.shared.ao, &targets.ao) {
            encoder.push_debug_group("prepass+gtao");
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("prepass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &ao.normal_view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.5, g: 0.5, b: 0.0, a: 0.0 }), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &targets.depth_view,
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                        stencil_ops: None,
                    }),
                    ..Default::default()
                });
                pass.set_bind_group(0, &self.map_frame.1, &[]);
                pass.set_bind_group(1, &self.scene_group, &[]);
                let (mut bound_pk, mut bound_fmt) = (None, None);
                for d in &self.opaque_draws {
                    if !frustum.intersects(d.center, d.half) {
                        continue;
                    }
                    let pk = PrepassKey { mask: d.key.stage == Stage::Mask, double_sided: d.key.double_sided };
                    if bound_pk != Some(pk) {
                        pass.set_pipeline(&self.prepass_pipelines[&pk]);
                        bound_pk = Some(pk);
                    }
                    if bound_fmt != Some(d.format) {
                        pass.set_index_buffer(self.geometry.slice(..), d.format);
                        bound_fmt = Some(d.format);
                    }
                    pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
                    prepass_draws += 1;
                }
            }

            {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("resolve+gtao"), timestamp_writes: None });
                cpass.set_pipeline(&shared_ao.resolve_pipeline);
                cpass.set_bind_group(0, &ao.resolve_group, &[]);
                cpass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);

                cpass.set_pipeline(&shared_ao.gtao_main_pipeline);
                cpass.set_bind_group(0, &ao.gtao_main_group, &[]);
                cpass.dispatch_workgroups(ao.ao_size.0.div_ceil(8), ao.ao_size.1.div_ceil(8), 1);

                cpass.set_pipeline(&shared_ao.gtao_denoise_pipeline);
                cpass.set_bind_group(0, &ao.gtao_denoise_group, &[]);
                cpass.dispatch_workgroups(ao.ao_size.0.div_ceil(8), ao.ao_size.1.div_ceil(8), 1);
            }
            encoder.pop_debug_group();
        }

        // Pass 4: Forward PBR Map + Throw Scene (Equal-Z when prepass ran; hardware MSAA resolve into scene_resolved).
        encoder.push_debug_group("map+throw");
        {
            let depth_load = if uses_ao { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(0.0) };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("map"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hdr_draw_view,
                    resolve_target: msaa_active.then_some(&targets.scene_resolved_view),
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: if msaa_active { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store },
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth_view,
                    depth_ops: Some(wgpu::Operations { load: depth_load, store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.map_frame.1, &[]);
            pass.set_bind_group(1, &self.scene_group, &[]);
            pass.set_bind_group(2, &targets.ao_read_group, &[]);
            let (mut bound_key, mut bound_fmt) = (None, None);
            for d in self.opaque_draws.iter().chain(&self.blend_draws) {
                if !frustum.intersects(d.center, d.half) {
                    culled_draws += 1;
                    continue;
                }
                if bound_key != Some(d.key) {
                    pass.set_pipeline(&self.map_pipelines[&d.key]);
                    bound_key = Some(d.key);
                }
                if bound_fmt != Some(d.format) {
                    pass.set_index_buffer(self.geometry.slice(..), d.format);
                    bound_fmt = Some(d.format);
                }
                pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
                submitted_draws += 1;
                submitted_triangles += draw_tris(d);
            }
            if debug == DebugView::Shaded {
                self.throw.draw_scene(&mut pass);
            }
        }
        encoder.pop_debug_group();

        // Sync single-sample resolved_depth if Low skipped prepass OR throw overlays (grenade/viewmodel/flash) wrote depth.
        let any_refract = debug == DebugView::Shaded && self.water_glass_draws.iter().any(|d| frustum.intersects(d.center, d.half));
        let any_effects = debug == DebugView::Shaded && self.effect_draws.iter().any(|d| frustum.intersects(d.center, d.half));
        let throw_effects = debug == DebugView::Shaded && self.throw.has_effects();
        let smoke_active = debug == DebugView::Shaded && self.composite.any() && self.composite.has_noise();

        if (any_refract || any_effects || throw_effects || smoke_active) && (!uses_ao || self.throw.writes_depth()) {
            let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("resolve depth"), timestamp_writes: None });
            cpass.set_pipeline(&self.shared.resolve_depth_pipeline);
            cpass.set_bind_group(0, &targets.resolve_depth_group, &[]);
            cpass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);
        }

        // Pass 5: Refractive Water, Fresnel Glass, Map Effects, and (when no smoke is active) Throw Fire/X-ray
        // on resolved single-sample HDR. When smoke IS active, Throw Fire/X-ray runs AFTER Pass 6 against
        // max(scene_depth, smoke_depth) so fire in front of smoke stays visible and fire behind smoke is occluded.
        let draw_throw_effects_now = throw_effects && !smoke_active;
        if any_refract || any_effects || draw_throw_effects_now {
            encoder.push_debug_group("transparent");
            if any_refract
                && let Some(scene_copy) = &targets.scene_copy
            {
                encoder.copy_texture_to_texture(
                    targets.scene_resolved.as_image_copy(),
                    scene_copy.as_image_copy(),
                    wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                );
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("transparent"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.scene_resolved_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            if any_refract || any_effects {
                pass.set_bind_group(0, &self.map_frame.1, &[]);
                pass.set_bind_group(1, &self.scene_group, &[]);
                pass.set_bind_group(2, &targets.refract_group, &[]);
                let (mut bound_key, mut bound_fmt) = (None, None);
                for d in self.water_glass_draws.iter().chain(&self.effect_draws) {
                    if !frustum.intersects(d.center, d.half) {
                        culled_draws += 1;
                        continue;
                    }
                    if bound_key != Some(d.key) {
                        pass.set_pipeline(&self.transparent_pipelines[&d.key]);
                        bound_key = Some(d.key);
                    }
                    if bound_fmt != Some(d.format) {
                        pass.set_index_buffer(self.geometry.slice(..), d.format);
                        bound_fmt = Some(d.format);
                    }
                    pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
                    submitted_draws += 1;
                    submitted_triangles += draw_tris(d);
                }
            }
            if draw_throw_effects_now {
                self.throw.draw_effects(&mut pass, &targets.throw);
            }
            drop(pass);
            encoder.pop_debug_group();
        } else if debug == DebugView::Shaded {
            culled_draws += (self.water_glass_draws.len() + self.effect_draws.len()) as u32;
        }
        self.frame_stats.store_scene(submitted_draws, submitted_triangles, culled_draws, prepass_draws);
    }

    /// The composite: the resolved scene [`Map::render_scene`] left, through the smoke's `accumulated`-th
    /// jittered sample, averaged into `post.hdr_view`, followed by post-smoke fire & tactical X-ray when active.
    pub fn render_composite(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, accumulated: u32) {
        self.render_composite_samples(queue, encoder, targets, view, accumulated, 1);
    }

    /// Runs `samples` consecutive jittered smoke samples inside a single command encoder and submission, then
    /// composites post-smoke fire and tactical X-ray effects against `max(scene_depth, smoke_depth)` when active.
    pub fn render_composite_samples(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, start_accumulated: u32, samples: u32) {
        if !self.composite.any() || !self.composite.has_noise() {
            targets.use_hdr.set(false);
            self.frame_stats.store_smoke_samples(0);
            return;
        }
        let size = targets.size();
        let samples = samples.clamp(1, crate::smoke::ACCUMULATE);
        self.frame_stats.store_smoke_samples(samples);
        encoder.push_debug_group("smoke+effects");
        self.composite.prepare_samples(queue, view, size, samples);
        for k in 0..samples {
            self.composite.encode_sample(
                encoder,
                &targets.post.hdr_view,
                &targets.smoke_depth_view,
                &targets.scene_group,
                &targets.pong,
                start_accumulated + k,
                k,
                view,
                size,
            );
        }
        if self.throw.has_effects() {
            // Blit pure accumulated smoke into scene_resolved and draw depth-ordered fire/X-ray on top, keeping
            // post.hdr_view uncorrupted for progressive multi-frame smoke accumulation in the live window.
            encoder.copy_texture_to_texture(
                targets.post.hdr.as_image_copy(),
                targets.scene_resolved.as_image_copy(),
                wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            );
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("post-smoke effects"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.scene_resolved_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            self.throw.draw_effects(&mut pass, &targets.throw_with_smoke);
            drop(pass);
            targets.use_hdr.set(false);
        } else {
            targets.use_hdr.set(true);
        }
        encoder.pop_debug_group();
    }

    /// The exposure and the bloom, from `post.hdr_view` (when smoke ran) or `scene_resolved_view` directly.
    pub fn render_post(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets) {
        self.post.encode(encoder, &targets.post, targets.use_hdr.get());
    }

    /// Readies `targets` for the clouds the composite shows ([`Composite::set_clouds`]).
    pub fn ready_clouds(&self, device: &wgpu::Device, targets: &mut Targets) {
        self.composite.ready_targets(device, targets.size(), &targets.resolved_depth_view, &mut targets.pong);
    }

    /// The present pass's draw, into a pass on the output.
    pub fn present(&self, pass: &mut wgpu::RenderPass<'_>, targets: &Targets) {
        self.post.present(pass, &targets.post, targets.use_hdr.get());
    }
}

fn make_prepass_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, pk: PrepassKey, quality: QualityConfig) -> wgpu::RenderPipeline {
    let a2c = pk.mask && quality.alpha_to_coverage && quality.msaa_samples > 1;
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(if pk.mask { "prepass mask" } else { "prepass opaque" }),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
        primitive: wgpu::PrimitiveState { cull_mode: if pk.double_sided { None } else { Some(wgpu::Face::Back) }, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: quality.msaa_samples, mask: !0, alpha_to_coverage_enabled: a2c },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(if pk.mask { "prepass_mask" } else { "prepass_opaque" }),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn make_map_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, k: Key, msaa: u32, use_prepass: bool) -> wgpu::RenderPipeline {
    let alpha = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
    let over = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha };
    let add = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add }, alpha };
    let (entry, blend, is_opaque_or_mask) = match k.stage {
        Stage::Opaque => ("opaque", None, true),
        Stage::Mask => ("mask", None, true),
        Stage::Blend => ("blend", Some(over), false),
        Stage::Additive => ("blend", Some(add), false),
        _ => unreachable!(),
    };
    let (depth_write, depth_compare) = if is_opaque_or_mask && use_prepass {
        (false, wgpu::CompareFunction::Equal)
    } else if is_opaque_or_mask {
        (true, wgpu::CompareFunction::GreaterEqual)
    } else {
        (false, wgpu::CompareFunction::GreaterEqual)
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
        primitive: wgpu::PrimitiveState { cull_mode: if k.double_sided { None } else { Some(wgpu::Face::Back) }, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(depth_compare),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: msaa, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn make_sky_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, msaa: u32) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sky"),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("sky_vertex"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState { count: msaa, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("sky"),
            compilation_options: Default::default(),
            targets: &[Some(HDR_FORMAT.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn make_transparent_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, k: Key, quality: QualityConfig, samples: u32) -> wgpu::RenderPipeline {
    let alpha = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
    let over = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha };
    let add = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add }, alpha };
    let (entry, blend) = match k.stage {
        Stage::Water => ("water", (!quality.water_refraction).then_some(over)),
        Stage::Glass => ("glass", (!quality.glass_fresnel).then_some(over)),
        Stage::Effects => ("effects", Some(over)),
        Stage::EffectsAdditive => ("effects", Some(add)),
        _ => unreachable!(),
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
        primitive: wgpu::PrimitiveState { cull_mode: if k.double_sided || matches!(k.stage, Stage::Water | Stage::Glass) { None } else { Some(wgpu::Face::Back) }, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState { count: samples, mask: !0, alpha_to_coverage_enabled: false },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn index_range(d: &Draw) -> (u32, wgpu::IndexFormat) {
    let format = match d.index_format {
        IndexFormat::U16 => wgpu::IndexFormat::Uint16,
        IndexFormat::U32 => wgpu::IndexFormat::Uint32,
    };
    ((d.indices.offset / d.index_format.bytes()) as u32, format)
}

fn aabb_overlaps_aabb(a: &Bounds, b: &Bounds) -> bool {
    a.max[0] >= b.min[0] && a.min[0] <= b.max[0] && a.max[1] >= b.min[1] && a.min[1] <= b.max[1] && a.max[2] >= b.min[2] && a.min[2] <= b.max[2]
}

fn aabb_overlaps_local_box(corners: &[Vec3; 8], to_local: &Mat4, bmin: Vec3, bmax: Vec3) -> bool {
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for &c in corners {
        let l = to_local.transform_point3(c);
        lo = lo.min(l);
        hi = hi.max(l);
    }
    const EPS: f32 = 1e-4;
    hi.x > bmin.x - EPS && lo.x < bmax.x + EPS && hi.y > bmin.y - EPS && lo.y < bmax.y + EPS && hi.z > bmin.z - EPS && lo.z < bmax.z + EPS
}

fn aabb_overlaps_unit_obb(corners: &[Vec3; 8], to_local: &Mat4, ext: [f32; 3]) -> bool {
    aabb_overlaps_local_box(corners, to_local, Vec3::new(-ext[0], -ext[1], -ext[2]), Vec3::new(1.0 + ext[0], 1.0 + ext[1], 1.0 + ext[2]))
}

#[cfg(test)]
fn aabb_overlaps_sphere(mn: Vec3, mx: Vec3, center: Vec3, radius: f32) -> bool {
    let closest = center.clamp(mn, mx);
    closest.distance_squared(center) <= radius * radius
}

fn gpu_env_map(v: &EnvMapVolume, last_mip: f32) -> GpuEnvMapVolume {
    let safe_inv = |x: f32| if x.is_finite() { x.clamp(0.0, 1e6) } else { 1e6 };
    GpuEnvMapVolume {
        to_local: v.to_local,
        box_mins: [v.box_mins[0], v.box_mins[1], v.box_mins[2], if v.normalization_sh.is_some() { 1.0 } else { 0.0 }],
        box_maxs: [v.box_maxs[0], v.box_maxs[1], v.box_maxs[2], last_mip],
        proj_mins: [v.proj_mins[0], v.proj_mins[1], v.proj_mins[2], v.priority as f32],
        proj_maxs: [v.proj_maxs[0], v.proj_maxs[1], v.proj_maxs[2], v.proj_maxs[0]],
        inv_edge: [safe_inv(v.inv_edge[0]), safe_inv(v.inv_edge[1]), safe_inv(v.inv_edge[2]), 1.0],
        normalization_sh: v.normalization_sh.unwrap_or([0.0; 4]),
        env_info: [v.array_index, u32::from(v.projection), 0, 0],
    }
}

fn gpu_indoor_light(l: &Light) -> GpuIndoorLight {
    // Source 2 reference distance is 100 Hammer units = 2.54 m (2.54^2 = 6.4516 m^2).
    const REF_DIST_M: f32 = 2.54;
    const REF_DIST_SQ: f32 = REF_DIST_M * REF_DIST_M;
    let mut flags = 0u32;
    if l.render_diffuse {
        flags |= LIGHT_RENDER_DIFFUSE;
    }
    if l.render_specular {
        flags |= LIGHT_RENDER_SPECULAR;
    }
    let c = l.color;
    let d = l.direction;
    let r = l.right;
    let (kind, color_skirt, dir_param, right_param, shape, extra) = match l.kind {
        LightKind::Omni { inner_cos, outer_cos, luminaire_size, .. } => {
            if outer_cos > -0.999 {
                flags |= LIGHT_SPOT_CONE;
            }
            (
                0u32,
                [c[0] * REF_DIST_SQ, c[1] * REF_DIST_SQ, c[2] * REF_DIST_SQ, l.skirt],
                [d[0], d[1], d[2], inner_cos],
                [r[0], r[1], r[2], outer_cos],
                [luminaire_size, l.min_roughness, 0.0, 0.0],
                [l.min_roughness, 0.0, 0.0, 0.0],
            )
        }
        LightKind::Barn { half_size, inv_near, softness, shape: barn_shape, shear, .. } => {
            let (color_skirt, dir_param, right_param) = if inv_near > 1e-6 {
                let near_m = 1.0 / inv_near;
                let ref_dist = near_m + REF_DIST_M;
                let falloff_sq = (near_m * near_m + half_size[0] * half_size[0] + half_size[1] * half_size[1]).max(1e-4);
                let scale = (ref_dist * ref_dist) / falloff_sq;
                ([c[0] * scale, c[1] * scale, c[2] * scale, l.skirt], [d[0], d[1], d[2], near_m], [r[0], r[1], r[2], falloff_sq])
            } else {
                flags |= LIGHT_BARN_ORTHO;
                ([c[0], c[1], c[2], l.skirt], [d[0], d[1], d[2], 0.0], [r[0], r[1], r[2], 1.0])
            };
            (
                1u32,
                color_skirt,
                dir_param,
                right_param,
                [half_size[0], half_size[1], softness[0], softness[1]],
                [l.min_roughness, barn_shape, shear[0], shear[1]],
            )
        }
        LightKind::Rect { half_size, shape: rect_shape } => (
            2u32,
            [c[0] * REF_DIST_SQ, c[1] * REF_DIST_SQ, c[2] * REF_DIST_SQ, l.skirt],
            [d[0], d[1], d[2], 0.0],
            [r[0], r[1], r[2], 0.0],
            [half_size[0], half_size[1], l.min_roughness, f32::from(rect_shape)],
            [l.min_roughness, 0.0, 0.0, 0.0],
        ),
    };
    GpuIndoorLight {
        pos_range: [l.position[0], l.position[1], l.position[2], l.range],
        color_skirt,
        dir_param,
        right_param,
        shape,
        extra,
        light_info: [kind, l.shadow_channel.map_or(NONE, u32::from), flags, 0],
    }
}

/// One slot per drawn instance, in draw order, plus flat per-draw index lists for overlapping
/// light probe volumes, parallax indoor cubemap volumes, and indoor direct lights.
fn slots_with_volumes(
    draws: &[&Draw],
    map_draws: usize,
    geometry: &[u8],
    probes: &[nades_pack::scene::ProbeVolume],
    env_maps: &[EnvMapVolume],
    lights: &[Light],
) -> (Vec<Slot>, Vec<u32>) {
    let word = |offset: u64| (offset / 4) as u32;
    let probe_mats: Vec<(Mat4, [f32; 3], &Bounds)> = probes.iter().map(|v| (Mat4::from_cols_array(&v.to_local), v.bounds_extend, &v.bounds)).collect();
    let env_mats: Vec<(Mat4, Vec3, Vec3, &Bounds)> = env_maps
        .iter()
        .map(|v| (Mat4::from_cols_array(&v.to_local), Vec3::from_array(v.box_mins), Vec3::from_array(v.box_maxs), &v.bounds))
        .collect();
    let mut slots = Vec::new();
    let mut indices = Vec::new();
    for (draw_idx, d) in draws.iter().enumerate() {
        let is_map = draw_idx < map_draws;
        let mn = Vec3::from_array(d.bounds.min);
        let mx = Vec3::from_array(d.bounds.max);
        let corners = [
            Vec3::new(mn.x, mn.y, mn.z),
            Vec3::new(mx.x, mn.y, mn.z),
            Vec3::new(mn.x, mx.y, mn.z),
            Vec3::new(mx.x, mx.y, mn.z),
            Vec3::new(mn.x, mn.y, mx.z),
            Vec3::new(mx.x, mn.y, mx.z),
            Vec3::new(mn.x, mx.y, mx.z),
            Vec3::new(mx.x, mx.y, mx.z),
        ];

        let probe_offset = indices.len() as u32;
        if is_map && d.lightmap.is_none() && !probe_mats.is_empty() {
            for (pi, (to_local, ext, bounds)) in probe_mats.iter().enumerate() {
                if aabb_overlaps_aabb(&d.bounds, bounds) && aabb_overlaps_unit_obb(&corners, to_local, *ext) {
                    indices.push(pi as u32);
                }
            }
        }
        let probe_count = indices.len() as u32 - probe_offset;

        let env_offset = indices.len() as u32;
        if is_map && !env_mats.is_empty() {
            for (ei, (to_local, bmin, bmax, bounds)) in env_mats.iter().enumerate() {
                if aabb_overlaps_aabb(&d.bounds, bounds) && aabb_overlaps_local_box(&corners, to_local, *bmin, *bmax) {
                    indices.push(ei as u32);
                }
            }
        }
        let env_count = indices.len() as u32 - env_offset;

        let light_offset = indices.len() as u32;
        if is_map && !lights.is_empty() {
            for (li, l) in lights.iter().enumerate() {
                if l.range > 0.0 && aabb_overlaps_aabb(&d.bounds, &l.bounds) {
                    indices.push(li as u32);
                }
            }
        }
        let light_count = indices.len() as u32 - light_offset;

        let (uv0_f32, uv0_xform) = match d.uv0.encoding {
            UvEncoding::Unorm16 { offset, scale } => (0u32, [offset[0], offset[1], scale[0], scale[1]]),
            UvEncoding::Float32 => (1u32, [0.0; 4]),
        };
        let (uv1_f32, uv1_xform) = match d.uv1.map(|u| u.encoding) {
            Some(UvEncoding::Unorm16 { offset, scale }) => (0u32, [offset[0], offset[1], scale[0], scale[1]]),
            Some(UvEncoding::Float32) => (2u32, [0.0; 4]),
            None => (0u32, [0.0; 4]),
        };
        let uv_flags = uv0_f32 | uv1_f32;
        for world in d.world_transforms(geometry) {
            let m = Mat4::from_cols_array(&world);
            let n = glam::Mat3::from_mat4(m).inverse().transpose();
            let normal_matrix = [n.x_axis.x, n.x_axis.y, n.x_axis.z, 0.0, n.y_axis.x, n.y_axis.y, n.y_axis.z, 0.0, n.z_axis.x, n.z_axis.y, n.z_axis.z, 0.0];
            slots.push(Slot {
                world,
                normal_matrix,
                positions: word(d.positions.offset),
                uv0: word(d.uv0.span.offset),
                uv1: d.uv1.map_or(NONE, |s| word(s.span.offset)),
                lightmap: d.lightmap.map_or(NONE, |l| word(l.uv.offset)),
                frames: word(d.frames.offset),
                colors: d.colors.map_or(NONE, |s| word(s.offset)),
                paint: d.paint.map_or(NONE, |s| word(s.offset)),
                material: d.material,
                probe_offset,
                probe_count,
                uv_flags,
                _pad1: 0,
                uv0_xform,
                uv1_xform,
                env_offset,
                env_count,
                light_offset,
                light_count,
            });
        }
    }
    (slots, indices)
}

#[cfg(test)]
fn slots(draws: &[&Draw], geometry: &[u8]) -> Vec<Slot> {
    slots_with_volumes(draws, draws.len(), geometry, &[], &[], &[]).0
}

fn gpu_material(m: &Material, scene: &Scene, parallax_cube_map: &HashMap<u32, u32>) -> GpuMaterial {
    let tex = |t: Option<u32>| t.unwrap_or(NONE);
    let rgb_normal = |t: Option<u32>| t.is_some_and(|t| scene.textures[t as usize].semantic == Semantic::NormalRgb);
    let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let mut g = GpuMaterial {
        tex0: [tex(m.base_color), tex(m.normal), tex(m.occlusion), NONE],
        tex1: [NONE; 4],
        tex2: [NONE; 4],
        info: [0, 1, 0, 0],
        factor: m.base_color_factor,
        tint: [1.0, 1.0, 1.0, 0.0],
        tint2: [1.0, 1.0, 1.0, 0.0],
        uv: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]],
        adjust: [identity[0], identity[1], identity[2], identity[0], identity[1], identity[2], identity[0], identity[1], identity[2]],
        tint_adjust: [identity[0], identity[1], identity[2], identity[0], identity[1], identity[2], identity[0], identity[1], identity[2]],
        layer_a: [[1.0, 1.0, 1.0, 0.5]; 3],
        layer_b: [[0.01, 1.0, 0.0, 1.0]; 3],
        layer_c: [[1.0, 1.0, 0.0, 0.0]; 3],
        fade: [1.0, 1.0, 0.0, 1.0],
        fresnel: [0.001, 1.0, 0.0, 1.0],
        effects: [0.0, 1.0, 1.0, 1.0],
        masks: [[1.0, 1.0, 0.0, 0.0]; 3],
        facing: [[0.0; 4]; 2],
        facing_range: [0.0, 1.0, 0.0, 1.0],
        tex3: [NONE; 4],
        tex4: [NONE, NONE, 0, 0],
        pbr: [0.0, 0.0, 1.0, 0.0],
        emissive: [0.0, 0.0, 0.0, 1.0],
        emissive2: [0.0, 0.0, 1.0, 0.0],
        parallax_blur: [0.0; 4],
    };
    let mut flags = 0u32;
    if rgb_normal(m.normal) {
        flags |= RGB_NORMAL_1;
    }
    if m.double_sided {
        flags |= DOUBLE_SIDED;
    }
    if m.shader == "csgo_foliage.vfx" {
        flags |= MAT_FOLIAGE;
    } else if m.shader == "csgo_water_fancy.vfx" {
        flags |= MAT_WATER;
    } else if m.shader == "csgo_glass.vfx" {
        flags |= MAT_GLASS;
    }
    let cutoff = if let AlphaMode::Mask { cutoff } = m.alpha { cutoff } else { 0.0 };
    match &m.shading {
        Shading::Generic => g.info[0] = 0,
        Shading::Environment(e) => {
            g.info[0] = 1;
            g.info[1] = e.layers.len() as u32;
            g.tint = [e.tint[0], e.tint[1], e.tint[2], e.tint_amount];
            if e.new_blending {
                flags |= NEW_BLENDING;
            }
            if e.wetness {
                flags |= ENV_WETNESS;
                if let Some(w) = e.wetness_params {
                    g.pbr = [w.puddle_height, w.puddle_roughness, w.puddle_softness, w.puddle_strength];
                    g.emissive = [w.wetness_strength, w.darkening[0], w.darkening[1], w.darkening[2]];
                    g.emissive2 = [w.sediment_color[0], w.sediment_color[1], w.sediment_color[2], w.sediment_opacity];
                    g.parallax_blur = [w.edge_strength, w.edge_spread, w.edge_softness, if w.vertical_puddles { 1.0 } else { 0.0 }];
                } else {
                    g.pbr = [0.5, 0.02, 0.08, 1.0];
                    g.emissive = [1.0, 1.0, 1.0, 1.0];
                    g.emissive2 = [0.34, 0.27, 0.21, 0.25];
                    g.parallax_blur = [0.5, 0.2, 0.2, 0.0];
                }
            }
            for (k, l) in e.layers.iter().enumerate() {
                if l.model_tint {
                    flags |= MODEL_TINT_1 << k;
                }
                if l.uv_set == 2 {
                    flags |= UV2_1 << k;
                }
                g.uv[k * 2] = [l.uv[0], l.uv[1], l.uv[2], 0.0];
                g.uv[k * 2 + 1] = [l.uv[3], l.uv[4], l.uv[5], 0.0];
                for r in 0..3 {
                    g.adjust[k * 3 + r] = l.adjust[r];
                    g.tint_adjust[k * 3 + r] = l.tint_adjust[r];
                }
                g.layer_a[k] = [l.tint_mask[0], l.tint_mask[1], l.height_scale, l.height_zero];
                g.layer_b[k] = [l.softness, l.underlying, l.mask_with_height, l.normal_contrast];
                g.layer_c[k] = [l.roughness[0], l.roughness[1], if l.metalness { 1.0 } else { 0.0 }, f32::from(l.vertex_color)];
                if let Some(f) = l.facing.filter(|_| k > 0) {
                    g.facing[k - 1] = [f.direction[0], f.direction[1], f.direction[2], 1.0];
                    g.facing_range[(k - 1) * 2] = f.min;
                    g.facing_range[(k - 1) * 2 + 1] = f.max;
                }
            }
            g.tex0[3] = tex(e.layers[0].height);
            if let Some(l) = e.layers.get(1) {
                g.tex1[0] = tex(l.color);
                g.tex1[1] = tex(l.normal);
                g.tex1[2] = tex(l.height);
            }
            if let Some(l) = e.layers.get(2) {
                g.tex1[3] = tex(l.color);
                g.tex2[0] = tex(l.normal);
                g.tex2[1] = tex(l.height);
            }
        }
        Shading::Layered(l) => {
            g.info[0] = 2;
            g.tex2[2] = tex(l.color2);
            g.tex2[3] = tex(l.modulation);
            g.tint = [l.tint1[0], l.tint1[1], l.tint1[2], l.softness];
            g.tint2 = [l.tint2[0], l.tint2[1], l.tint2[2], f32::from(l.fancy)];
            g.uv[2] = [l.uv2_scale[0], l.uv2_scale[1], 0.0, 0.0];
        }
        Shading::Effects(e) => {
            g.info[0] = 3;
            if e.additive {
                flags |= ADDITIVE;
            }
            g.tex1 = [tex(e.mask_textures[0]), tex(e.mask_textures[1]), tex(e.mask_textures[2]), NONE];
            for (k, mask) in e.masks.iter().enumerate() {
                if let Some(mask) = mask {
                    flags |= MASK_1 << k;
                    g.masks[k] = *mask;
                }
            }
            g.fade = e.fade;
            g.fresnel = e.fresnel;
            g.effects = [e.feather[0], e.feather[1], e.color_boost, e.opacity];
        }
        Shading::Unlit { additive } => {
            g.info[0] = 4;
            if *additive {
                flags |= ADDITIVE;
            }
        }
        Shading::Black => g.info[0] = 5,
        Shading::Complex(c) => {
            g.info[0] = 6;
            if c.specular_direct {
                flags |= COMPLEX_SPEC_DIRECT;
            }
            if c.specular_indirect {
                flags |= COMPLEX_SPEC_INDIRECT;
            }
            let metal_const = match c.metalness {
                Metalness::Constant(v) => v,
                Metalness::BaseColorAlpha => {
                    flags |= COMPLEX_METAL_COLOR_A;
                    0.0
                }
                Metalness::TextureGreen(t) => {
                    flags |= COMPLEX_METAL_TEX_G;
                    g.tex3[0] = t;
                    0.0
                }
            };
            let mut tint_const = 1.0;
            let mut tint_use_const = 0u32;
            if let Some(tm) = c.tint_mask {
                flags |= COMPLEX_TINT_MASK;
                if tm.uv2 {
                    flags |= COMPLEX_UV2_TINT_MASK;
                }
                if let Some(t) = tm.texture {
                    g.tex3[2] = t;
                } else {
                    tint_const = tm.constant;
                    tint_use_const = 1;
                }
            }
            let mut si_scroll = [0.0f32; 2];
            if let Some(si) = c.self_illum {
                flags |= COMPLEX_SELF_ILLUM;
                if si.mono {
                    flags |= COMPLEX_SELF_ILLUM_MONO;
                }
                if si.uv2 {
                    flags |= COMPLEX_UV2_SELF_ILLUM;
                }
                g.tex3[1] = tex(si.mask);
                g.emissive = [si.color[0], si.color[1], si.color[2], si.albedo_factor];
                si_scroll = si.scroll_speed;
            }
            let (detail_mode, detail_blend, detail_to_full, detail_norm_str) = if let Some(d) = c.detail {
                let mode = match d.mode {
                    DetailMode::Mod2x => 1u32,
                    DetailMode::Overlay => 2u32,
                    DetailMode::Normal => 3u32,
                    DetailMode::OverlayNormal => 4u32,
                };
                g.tex3[3] = tex(d.color);
                g.tex4[0] = tex(d.mask);
                g.tex4[1] = tex(d.normal);
                if d.color_mono {
                    flags |= COMPLEX_DETAIL_MONO;
                }
                if d.uv2_color {
                    flags |= COMPLEX_UV2_DETAIL;
                }
                if d.uv2_mask {
                    flags |= COMPLEX_UV2_DETAIL_MASK;
                }
                if d.srgb_overlay {
                    flags |= COMPLEX_VLG_SRGB_OVERLAY;
                }
                g.uv[2] = [d.uv[0], d.uv[1], d.uv[2], 0.0];
                g.uv[3] = [d.uv[3], d.uv[4], d.uv[5], 0.0];
                (mode, d.blend_factor, d.blend_to_full, d.normal_strength)
            } else {
                (0u32, 0.0, 0.0, 1.0)
            };
            g.tex4[2] = detail_mode;
            g.tex4[3] = tint_use_const;
            g.pbr = [metal_const, c.ao_scale, detail_blend, detail_to_full];
            g.emissive2 = [si_scroll[0], si_scroll[1], detail_norm_str, 0.0];
            g.parallax_blur = [c.roughness_scale, c.roughness_bias, tint_const, 0.0];
        }
        Shading::Parallax(p) => {
            g.info[0] = 7;
            if p.metalness_from_color_alpha {
                flags |= COMPLEX_METAL_COLOR_A;
            }
            let cube_slot = p.layer2_cubemap.and_then(|ti| parallax_cube_map.get(&ti).copied()).unwrap_or(NONE);
            let mut tint_tex = NONE;
            let mut tint_use_const = 0u32;
            let mut tint_const = 1.0;
            if let Some(tm) = p.tint_mask {
                flags |= COMPLEX_TINT_MASK;
                if tm.uv2 {
                    flags |= COMPLEX_UV2_TINT_MASK;
                }
                if let Some(t) = tm.texture {
                    tint_tex = t;
                } else {
                    tint_use_const = 1;
                    tint_const = tm.constant;
                }
            }
            g.tex3 = [tex(p.color0), tex(p.layer0_mask), tex(p.layer1_color), tex(p.layer2_color)];
            g.tex4 = [tint_tex, cube_slot, tint_use_const, tex(p.transmissive_mask)];
            g.pbr = [p.layer_offsets[0] / 1024.0, p.layer_offsets[1] / 1024.0, p.refraction[0], p.refraction[1]];
            g.emissive = [p.layer1_emissive[0], p.layer1_emissive[1], p.layer1_emissive[2], p.metalness];
            g.emissive2 = [p.layer2_emissive[0], p.layer2_emissive[1], p.layer2_emissive[2], p.layer2_emissive_fresnel];
            g.parallax_blur = [p.layer1_blur[0], p.layer1_blur[1], p.layer2_blur[0], p.layer2_blur[1]];
            g.tint2 = [tint_const, 0.0, 0.0, 0.0];
        }
    }
    g.info[2] = flags;
    g.info[3] = cutoff.to_bits();
    g
}

fn storage(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn texture_type(view_dimension: wgpu::TextureViewDimension, filterable: bool) -> wgpu::BindingType {
    wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable }, view_dimension, multisampled: false }
}

fn sampler(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None }
}

/// A soft, tiling value noise (mean about 0.5), fallback for effects masks without textures.
fn noise_texture(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
    const SIZE: usize = 64;
    const CELLS: usize = 8;
    let mut seed: u64 = 7;
    let mut random = || {
        seed = (seed * 16807) % 2_147_483_647;
        (seed as f32 - 1.0) / 2_147_483_646.0
    };
    let lattice: Vec<f32> = (0..(CELLS + 1) * (CELLS + 1)).map(|_| random()).collect();
    let at = |x: usize, y: usize| lattice[(y % CELLS) * (CELLS + 1) + (x % CELLS)];
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let mut data = vec![0u8; SIZE * SIZE * 4];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (x as f32 / SIZE as f32 * CELLS as f32, y as f32 / SIZE as f32 * CELLS as f32);
            let (ix, iy) = (fx.floor() as usize, fy.floor() as usize);
            let (tx, ty) = (smooth(fx - ix as f32), smooth(fy - iy as f32));
            let top = at(ix, iy) * (1.0 - tx) + at(ix + 1, iy) * tx;
            let bottom = at(ix, iy + 1) * (1.0 - tx) + at(ix + 1, iy + 1) * tx;
            let v = ((top * (1.0 - ty) + bottom * ty) * 255.0).round() as u8;
            data[(y * SIZE + x) * 4..(y * SIZE + x) * 4 + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    device
        .create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("mask noise"),
                size: wgpu::Extent3d { width: SIZE as u32, height: SIZE as u32, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &data,
        )
        .create_view(&Default::default())
}

#[cfg(test)]
mod tests {
    use nades_pack::scene::{Bounds, Instances, LightmapUv, Span, UvSet, UvSpan};

    use super::*;

    fn translation(x: f32) -> [f32; 16] {
        glam::Mat4::from_translation(glam::Vec3::new(x, 0.0, 0.0)).to_cols_array()
    }

    #[test]
    fn every_drawn_instance_gets_a_slot_in_draw_order() {
        let mut geometry = vec![0u8; 1024];
        let instances: Vec<u8> = [translation(10.0), translation(20.0)].iter().flatten().flat_map(|f| f.to_le_bytes()).collect();
        geometry[768..768 + 128].copy_from_slice(&instances);
        let span = |offset| Span { offset, len: 24 };
        let mut scaled = glam::Mat4::from_scale(glam::Vec3::new(2.0, 1.0, 1.0)).to_cols_array();
        scaled[12] = 1.0;
        let lit = Draw {
            name: "wall".into(),
            model: scaled,
            vertex_count: 3,
            positions: span(0),
            uv0: UvSpan { span: span(256), encoding: UvEncoding::Unorm16 { offset: [0.0, 0.0], scale: [1.0, 1.0] } },
            uv1: None,
            lightmap: Some(LightmapUv { uv: span(512), from: UvSet::Texcoord2 }),
            frames: span(0),
            colors: Some(span(256)),
            paint: None,
            indices: Span { offset: 512, len: 6 },
            index_format: IndexFormat::U16,
            index_count: 3,
            instances: None,
            material: 0,
            bounds: Bounds { min: [0.0; 3], max: [1.0; 3] },
        };
        let leaves = Draw { name: "leaves".into(), model: translation(1.0), lightmap: None, colors: None, instances: Some(Instances { count: 2, transforms: Span { offset: 768, len: 128 } }), material: 1, ..lit.clone() };
        let slots = slots(&[&lit, &leaves], &geometry);
        assert_eq!(slots.len(), 3);
        assert_eq!((slots[0].positions, slots[0].uv0, slots[0].lightmap, slots[0].colors, slots[0].uv1, slots[0].paint), (0, 64, 128, 64, NONE, NONE));
        assert_eq!(slots[0].normal_matrix[0], 0.5);
        assert_eq!((slots[1].lightmap, slots[1].material), (NONE, 1));
        assert_eq!([slots[1].world, slots[2].world], [translation(11.0), translation(21.0)]);
    }

    #[test]
    fn gpu_struct_sizes_match_wgsl_16_byte_alignment() {
        for (name, sz) in [
            ("Slot", std::mem::size_of::<Slot>()),
            ("GpuMaterial", std::mem::size_of::<GpuMaterial>()),
            ("FrameUniform", std::mem::size_of::<FrameUniform>()),
            ("GpuProbeVolume", std::mem::size_of::<GpuProbeVolume>()),
            ("GpuEnvMapVolume", std::mem::size_of::<GpuEnvMapVolume>()),
            ("GpuIndoorLight", std::mem::size_of::<GpuIndoorLight>()),
            ("GtaoUniform", std::mem::size_of::<GtaoUniform>()),
        ] {
            assert_eq!(sz % 16, 0, "{name} size {sz} is not 16-byte aligned");
        }
        assert_eq!(std::mem::size_of::<Slot>(), 208);
        assert_eq!(std::mem::size_of::<GpuEnvMapVolume>(), 176);
        assert_eq!(std::mem::size_of::<GpuIndoorLight>(), 112);
        assert_eq!(std::mem::size_of::<FrameUniform>(), 848);
    }

    #[test]
    fn reversed_z_frustum_keeps_visible_and_culls_outside_boxes() {
        let view = View { eye: Vec3::ZERO, rotation: glam::Quat::IDENTITY, fov_y: std::f32::consts::FRAC_PI_2, near: 0.1, far: 100.0 };
        let f = Frustum::from_view_proj(view.view_proj(16.0 / 9.0));
        assert!(f.intersects(Vec3::new(0.0, 0.0, -10.0), Vec3::splat(0.5)), "in front");
        assert!(!f.intersects(Vec3::new(0.0, 0.0, 10.0), Vec3::splat(0.5)), "behind camera");
        assert!(!f.intersects(Vec3::new(0.0, 0.0, -150.0), Vec3::splat(1.0)), "past far plane");
        assert!(!f.intersects(Vec3::new(0.0, 0.0, -0.02), Vec3::splat(0.01)), "before near plane");
        assert!(!f.intersects(Vec3::new(50.0, 0.0, -10.0), Vec3::splat(0.5)), "far right");
        assert!(!f.intersects(Vec3::new(-50.0, 0.0, -10.0), Vec3::splat(0.5)), "far left");
        assert!(!f.intersects(Vec3::new(0.0, 50.0, -10.0), Vec3::splat(0.5)), "far above");
        assert!(!f.intersects(Vec3::new(0.0, -50.0, -10.0), Vec3::splat(0.5)), "far below");
        assert!(f.intersects(Vec3::new(0.0, 0.0, -0.05), Vec3::splat(0.2)), "straddling near");
    }

    #[test]
    fn debug_view_shader_ids_are_distinct() {
        let ids = [DebugView::Shaded, DebugView::Ao, DebugView::Normals, DebugView::Depth, DebugView::Albedo, DebugView::Ibl, DebugView::Lights].map(DebugView::as_u32);
        assert_eq!(ids, [0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn spatial_culling_matches_overlapping_env_maps_and_lights() {
        let box_min = Vec3::new(0.0, 0.0, 0.0);
        let box_max = Vec3::new(4.0, 4.0, 4.0);
        let to_local = Mat4::from_scale(Vec3::splat(1.0 / 8.0)) * Mat4::from_translation(Vec3::splat(-2.0));
        let corners = [
            Vec3::new(box_min.x, box_min.y, box_min.z),
            Vec3::new(box_max.x, box_min.y, box_min.z),
            Vec3::new(box_min.x, box_max.y, box_min.z),
            Vec3::new(box_max.x, box_max.y, box_min.z),
            Vec3::new(box_min.x, box_min.y, box_max.z),
            Vec3::new(box_max.x, box_min.y, box_max.z),
            Vec3::new(box_min.x, box_max.y, box_max.z),
            Vec3::new(box_max.x, box_max.y, box_max.z),
        ];
        assert!(aabb_overlaps_unit_obb(&corners, &to_local, [0.0; 3]));
        let far_local = Mat4::from_scale(Vec3::splat(1.0 / 4.0)) * Mat4::from_translation(Vec3::splat(-20.0));
        assert!(!aabb_overlaps_unit_obb(&corners, &far_local, [0.0; 3]));
        assert!(aabb_overlaps_sphere(box_min, box_max, Vec3::new(5.0, 2.0, 2.0), 2.0));
        assert!(!aabb_overlaps_sphere(box_min, box_max, Vec3::new(10.0, 2.0, 2.0), 2.0));
    }

    #[test]
    fn fog_moves_into_the_skyboxs_space() {
        let gradient = GradientFog { start: 10.0, end: 110.0, falloff: 1.5, height: true, height_start: 0.0, height_end: 100.0, vertical_exponent: 1.0, color: [0.5, 0.5, 0.5], max_opacity: 1.0 };
        let world = fog_values(Some(&gradient), None, WORLD_SPACE, 1024);
        assert!(world.gradient.iter().zip([-0.1, 1.0, 0.01, -0.01]).all(|(a, b)| (a - b).abs() < 1e-6), "{:?}", world.gradient);
        assert_eq!(world.cube_color[1], 0.0, "no cubemap fog");
        let sky = fog_values(Some(&gradient), None, FogSpace { distance: 1.0 / 16.0, height: 0.0 }, 1024);
        assert!((sky.gradient[2] - 16.0 * 0.01).abs() < 1e-6);
    }

    #[test]
    fn frame_effects_combines_deduplicates_and_caps_point_lights() {
        let mk = |x: f32, intensity: f32| PointLight { at: Vec3::new(x, 0.0, 0.0), color: [1.0, 0.5, 0.1], intensity, distance: 350.0, decay: 2.0 };
        let l0 = mk(0.0, 10.0);
        let l1 = mk(100.0, 20.0);
        let zero = mk(200.0, 0.0);
        let fx = FrameEffects { light: Some(l0), lights: vec![l0, zero, l1], accumulated: 0 };
        assert_eq!(fx.active_lights(), vec![l0, l1]);

        let many = FrameEffects { light: None, lights: (0..12).map(|i| mk(i as f32 * 50.0, 5.0)).collect(), accumulated: 0 };
        assert_eq!(many.active_lights().len(), MAX_THROW_LIGHTS);
        assert!(FrameEffects::default().active_lights().is_empty());
    }

    #[test]
    fn wgsl_shaders_and_shared_pipelines_validate_on_gpu() {
        let Ok(gpu) = crate::Gpu::new(crate::instance(), None) else {
            return;
        };
        let map_src = format!("{}\n{}\n{}", include_str!("shaders/common.wgsl"), include_str!("shaders/lighting.wgsl"), include_str!("shaders/map.wgsl"));
        let trans_src = format!("{}\n{}\n{}", include_str!("shaders/common.wgsl"), include_str!("shaders/lighting.wgsl"), include_str!("shaders/transparent.wgsl"));
        let pre_src = format!("{}\n{}", include_str!("shaders/common.wgsl"), include_str!("shaders/prepass.wgsl"));
        let map_mod = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("map"), source: wgpu::ShaderSource::Wgsl(map_src.into()) });
        let _trans_mod = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("transparent"), source: wgpu::ShaderSource::Wgsl(trans_src.into()) });
        let _pre_mod = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("prepass"), source: wgpu::ShaderSource::Wgsl(pre_src.into()) });

        // Validate FrameUniform (848 B, 8 dynamic point lights) against common.wgsl's Frame via sky pipeline creation
        let frame_layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(std::mem::size_of::<FrameUniform>() as u64),
                },
                count: None,
            }],
        });
        let scene_layout = gpu.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky scene"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::Cube, true), count: None },
                sampler(6),
            ],
        });
        let sky_pl = gpu.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sky"),
            bind_group_layouts: &[Some(&frame_layout), Some(&scene_layout)],
            immediate_size: 0,
        });
        let _sky_pipe = make_sky_pipeline(&gpu.device, &sky_pl, &map_mod, 1);

        let _smoke = crate::smoke::SharedSmoke::new(&gpu.device);
        let _throw_1x = crate::throw::SharedThrow::new(&gpu.device, &gpu.queue, 1);
        let _throw_4x = crate::throw::SharedThrow::new(&gpu.device, &gpu.queue, 4);
    }

    #[test]
    fn frame_stats_cell_roundtrips_scene_and_smoke_samples() {
        let cell = FrameStatsCell::default();
        assert_eq!(cell.load(), FrameStats::default());
        cell.store_scene(120, 45_000, 30, 95);
        cell.store_smoke_samples(4);
        assert_eq!(
            cell.load(),
            FrameStats {
                submitted_draws: 120,
                submitted_triangles: 45_000,
                culled_draws: 30,
                prepass_draws: 95,
                smoke_samples: 4,
            }
        );
        // Next scene pass resets smoke_samples until composite runs
        cell.store_scene(80, 20_000, 70, 60);
        assert_eq!(cell.load().smoke_samples, 0);
        assert_eq!(cell.load().culled_draws, 70);
    }
}

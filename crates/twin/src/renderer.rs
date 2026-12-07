//! Clean-room multi-pass frame-graph renderer (`TwinMap`) supporting hardware MSAA (1×/4×) +
//! sharpened Alpha-to-Coverage, Depth+Normal prepass, compute MSAA resolve, Intel XeGTAO
//! (indirect-only with Jimenez multi-bounce & Lagarde specular occlusion), upward-facing puddle
//! wetness, backlit foliage translucency, and refractive water & Fresnel glass.

use std::collections::HashMap;
use std::num::{NonZeroU32, NonZeroU64};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use nades_pack::Pack;
use nades_pack::scene::{AlphaMode, Draw, IndexFormat, Lightmaps, Material, Scene, Semantic, Shading, UvEncoding};
use nades_render::map::{DEPTH_FORMAT, FogSpace, FogValues, SharedTextureSource, WORLD_SPACE, buffer_over, fog_values};
use nades_render::post::{self, HDR_FORMAT};
use nades_render::view::{SkyPlacement, View};
use wgpu::util::DeviceExt as _;

use crate::quality::QualityConfig;
use crate::upload;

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

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Slot {
    world: [f32; 16],
    normal_matrix: [f32; 12],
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
    uv_flags: u32,
    _pad1: u32,
    uv0_xform: [f32; 4],
    uv1_xform: [f32; 4],
}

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
}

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
}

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

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct GtaoUniform {
    dims: [f32; 4],
    proj: [f32; 4],
    radius: [f32; 4],
    counts: [u32; 4],
}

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

/// Optional visual diagnostic visualization mode (`--debug`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugView {
    #[default]
    Shaded,
    Ao,
    Normals,
    Depth,
    Albedo,
}

impl DebugView {
    pub fn as_u32(self) -> u32 {
        match self {
            DebugView::Shaded => 0,
            DebugView::Ao => 1,
            DebugView::Normals => 2,
            DebugView::Depth => 3,
            DebugView::Albedo => 4,
        }
    }
}

struct DrawItem {
    center: Vec3,
    half: Vec3,
    key: Key,
    format: wgpu::IndexFormat,
    indices: std::ops::Range<u32>,
    slots: std::ops::Range<u32>,
}

struct Frustum {
    planes: [(Vec3, f32, Vec3); 6],
}

impl Frustum {
    fn from_view_proj(vp: Mat4) -> Self {
        let r0 = vp.row(0);
        let r1 = vp.row(1);
        let r2 = vp.row(2);
        let r3 = vp.row(3);
        let raw = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2];
        let planes = raw.map(|p: Vec4| {
            let n = Vec3::new(p.x, p.y, p.z);
            (n, p.w, n.abs())
        });
        Self { planes }
    }

    #[inline]
    fn intersects(&self, center: Vec3, half: Vec3) -> bool {
        for &(n, d, abs_n) in &self.planes {
            if n.dot(center) + d + abs_n.dot(half) < 0.0 {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
struct PassLight {
    lightmaps: Option<Lightmaps>,
    shadow_width: f32,
    fog: FogValues,
    probes: usize,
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

pub struct TwinTargets {
    pub size: (u32, u32),
    pub ao_size: (u32, u32),
    pub post: post::Targets,
    /// Single-sample resolved HDR scene color (written directly when MSAA=1, or hardware-resolved when MSAA=4).
    scene_resolved: wgpu::Texture,
    scene_resolved_view: wgpu::TextureView,
    /// Multisampled HDR scene color (present only when MSAA=4).
    scene_msaa_view: Option<wgpu::TextureView>,
    /// Copy of opaque resolved scene color sampled by refractive water & glass.
    scene_copy: wgpu::Texture,
    /// Depth buffer matching `quality.msaa_samples`.
    depth_view: wgpu::TextureView,
    /// View-space octahedral normal buffer matching `quality.msaa_samples` (written by prepass).
    normal_view: wgpu::TextureView,
    /// Uniform buffer for XeGTAO pass parameters.
    gtao_uniform: wgpu::Buffer,
    /// Bind groups for resolve, GTAO main/denoise, forward map AO read, and transparent refraction.
    resolve_group: wgpu::BindGroup,
    gtao_main_group: wgpu::BindGroup,
    gtao_denoise_group: wgpu::BindGroup,
    ao_read_group: wgpu::BindGroup,
    refract_group: wgpu::BindGroup,
}

pub struct TwinMap {
    pub quality: QualityConfig,
    pub gpu_bytes: u64,
    pub draws: usize,
    pub triangles: u64,
    pub water_draws: usize,
    pub glass_draws: usize,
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
    transparent_pipelines: HashMap<Key, wgpu::RenderPipeline>,
    sky_pipeline: wgpu::RenderPipeline,
    resolve_pipeline: wgpu::ComputePipeline,
    resolve_layout: wgpu::BindGroupLayout,
    gtao_main_pipeline: wgpu::ComputePipeline,
    gtao_denoise_pipeline: wgpu::ComputePipeline,
    gtao_layout: wgpu::BindGroupLayout,
    ao_read_layout: wgpu::BindGroupLayout,
    refract_layout: wgpu::BindGroupLayout,
    geometry: wgpu::Buffer,
    map_light: PassLight,
    sky_light: PassLight,
    sun: Option<nades_pack::scene::Sun>,
    sky: Option<(nades_pack::scene::Sky, f32, f32)>,
    placement: Option<SkyPlacement>,
    post: post::Effects,
    white_ao: wgpu::TextureView,
}

impl TwinMap {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        shared_source: Option<&SharedTextureSource>,
        output: wgpu::TextureFormat,
        quality: QualityConfig,
    ) -> Self {
        let count = scene.textures.len().max(1) as u32;
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("twin scene"),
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
            ],
        });
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("twin frame"),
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
            label: Some("twin ao read"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, true), count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
            ],
        });
        let refract_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("twin refract"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, true), count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, false), count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2, true), count: None },
            ],
        });
        let resolve_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("twin resolve"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: quality.msaa_samples > 1,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: quality.msaa_samples > 1,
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
        });
        let gtao_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("twin gtao"),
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
        });

        let common_wgsl = include_str!("shaders/common.wgsl");
        let prepass_src = format!("{common_wgsl}\n{}", include_str!("shaders/prepass.wgsl"));
        let map_src = format!("{common_wgsl}\n{}", include_str!("shaders/map.wgsl"));
        let transparent_src = format!("{common_wgsl}\n{}", include_str!("shaders/transparent.wgsl"));
        let resolve_src = if quality.msaa_samples > 1 { include_str!("shaders/resolve_msaa4.wgsl") } else { include_str!("shaders/resolve_1x.wgsl") };
        let gtao_src = include_str!("shaders/gtao.wgsl");

        let prepass_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("twin prepass"), source: wgpu::ShaderSource::Wgsl(prepass_src.into()) });
        let map_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("twin map"), source: wgpu::ShaderSource::Wgsl(map_src.into()) });
        let transparent_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("twin transparent"), source: wgpu::ShaderSource::Wgsl(transparent_src.into()) });
        let resolve_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("twin resolve"), source: wgpu::ShaderSource::Wgsl(resolve_src.into()) });
        let gtao_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("twin gtao"), source: wgpu::ShaderSource::Wgsl(gtao_src.into()) });

        let prepass_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("twin prepass"),
            bind_group_layouts: &[Some(&frame_layout), Some(&scene_layout)],
            immediate_size: 0,
        });
        let map_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("twin map"),
            bind_group_layouts: &[Some(&frame_layout), Some(&scene_layout), Some(&ao_read_layout)],
            immediate_size: 0,
        });
        let transparent_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("twin transparent"),
            bind_group_layouts: &[Some(&frame_layout), Some(&scene_layout), Some(&refract_layout)],
            immediate_size: 0,
        });
        let resolve_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("twin resolve"),
            bind_group_layouts: &[Some(&resolve_layout)],
            immediate_size: 0,
        });
        let gtao_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("twin gtao"),
            bind_group_layouts: &[Some(&gtao_layout)],
            immediate_size: 0,
        });

        let resolve_entry = if quality.msaa_samples > 1 { "resolve_msaa4" } else { "resolve_1x" };
        let resolve_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(resolve_entry),
            layout: Some(&resolve_pl),
            module: &resolve_mod,
            entry_point: Some(resolve_entry),
            compilation_options: Default::default(),
            cache: None,
        });
        let gtao_main_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gtao_main"),
            layout: Some(&gtao_pl),
            module: &gtao_mod,
            entry_point: Some("gtao_main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let gtao_denoise_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gtao_denoise"),
            layout: Some(&gtao_pl),
            module: &gtao_mod,
            entry_point: Some("gtao_denoise"),
            compilation_options: Default::default(),
            cache: None,
        });

        // Prepass pipelines (opaque + mask, single/double-sided)
        let mut prepass_pipelines = HashMap::new();
        for mask in [false, true] {
            for double_sided in [false, true] {
                let pk = PrepassKey { mask, double_sided };
                let a2c = mask && quality.alpha_to_coverage && quality.msaa_samples > 1;
                prepass_pipelines.insert(
                    pk,
                    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(if mask { "twin prepass mask" } else { "twin prepass opaque" }),
                        layout: Some(&prepass_pl),
                        vertex: wgpu::VertexState { module: &prepass_mod, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
                        primitive: wgpu::PrimitiveState { cull_mode: if double_sided { None } else { Some(wgpu::Face::Back) }, ..Default::default() },
                        depth_stencil: Some(wgpu::DepthStencilState {
                            format: DEPTH_FORMAT,
                            depth_write_enabled: Some(true),
                            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                            stencil: Default::default(),
                            bias: Default::default(),
                        }),
                        multisample: wgpu::MultisampleState { count: quality.msaa_samples, mask: !0, alpha_to_coverage_enabled: a2c },
                        fragment: Some(wgpu::FragmentState {
                            module: &prepass_mod,
                            entry_point: Some(if mask { "prepass_mask" } else { "prepass_opaque" }),
                            compilation_options: Default::default(),
                            targets: &[Some(wgpu::ColorTargetState {
                                format: wgpu::TextureFormat::Rgba8Unorm,
                                blend: None,
                                write_mask: wgpu::ColorWrites::ALL,
                            })],
                        }),
                        multiview_mask: None,
                        cache: None,
                    }),
                );
            }
        }

        // Collect all draw keys needed for map & skybox.
        let mut keys: Vec<Key> = scene
            .all_draws()
            .map(|d| {
                let m = &scene.materials[d.material as usize];
                Key { stage: classify_stage(m), double_sided: m.double_sided }
            })
            .collect();
        keys.sort_by_key(|k| (k.stage, k.double_sided));
        keys.dedup();

        let mut map_pipelines = HashMap::new();
        let mut sky_map_pipelines = HashMap::new();
        let mut transparent_pipelines = HashMap::new();
        for &k in &keys {
            match k.stage {
                Stage::Opaque | Stage::Mask | Stage::Blend | Stage::Additive => {
                    map_pipelines.insert(k, make_map_pipeline(device, &map_pl, &map_mod, k, quality.msaa_samples, quality.uses_ao()));
                    // Skybox never uses the map prepass, so it always writes/compares GreaterEqual.
                    sky_map_pipelines.insert(k, make_map_pipeline(device, &map_pl, &map_mod, k, quality.msaa_samples, false));
                }
                Stage::Water | Stage::Glass | Stage::Effects | Stage::EffectsAdditive => {
                    transparent_pipelines.insert(k, make_transparent_pipeline(device, &transparent_pl, &transparent_mod, k, quality));
                }
            }
        }
        let sky_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("twin sky"),
            layout: Some(&map_pl),
            vertex: wgpu::VertexState { module: &map_mod, entry_point: Some("sky_vertex"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: quality.msaa_samples, mask: !0, alpha_to_coverage_enabled: false },
            fragment: Some(wgpu::FragmentState {
                module: &map_mod,
                entry_point: Some("sky"),
                compilation_options: Default::default(),
                targets: &[Some(HDR_FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });

        let post = post::Effects::new(device, queue, &scene.post, output);
        let geometry = buffer_over(device, "twin geometry", pack.geometry(), wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE);
        let uploads = upload::planned_uploads(scene, quality.max_texture_size);
        let (textures, tex_bytes) = upload::upload_all(device, queue, pack, &scene.chunks, &uploads, shared_source, quality.max_texture_size);
        let gpu_bytes = geometry.size() + tex_bytes;

        let white = device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("twin white"),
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
                    label: Some("twin white ao"),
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
            label: Some("twin materials"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: quality.anisotropy,
            ..Default::default()
        });
        let clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("twin clamp"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let views: Vec<wgpu::TextureView> = scene
            .textures
            .iter()
            .zip(&textures)
            .map(|(t, tex)| if t.is_cube() || t.volume { white.clone() } else { tex.create_view(&Default::default()) })
            .collect();
        let volume_view = |t: Option<u32>| match t {
            Some(t) => textures[t as usize].create_view(&Default::default()),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some("twin no probes"),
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
            label: Some("twin probe volumes"),
            contents: bytemuck::cast_slice(&probe_volumes),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let views_ref: Vec<&wgpu::TextureView> = if views.is_empty() { vec![&white] } else { views.iter().collect() };
        let sky_view = match scene.sky {
            Some(sky) => textures[sky.texture as usize].create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() }),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some("twin no sky"),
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

        let all: Vec<&Draw> = scene.all_draws().collect();
        let map_draw_count = scene.draws.len();
        let (slots, mut slot_probes) = slots_with_probes(&all, map_draw_count, pack.geometry(), probe_list);
        if slot_probes.is_empty() {
            slot_probes.push(0);
        }
        let slots_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("twin slots"),
            contents: bytemuck::cast_slice(&slots),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let slot_probes_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("twin slot probes"),
            contents: bytemuck::cast_slice(&slot_probes),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let materials_vec: Vec<GpuMaterial> = scene.materials.iter().map(|m| gpu_material(m, scene)).collect();
        let materials_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("twin materials"),
            contents: bytemuck::cast_slice(&materials_vec),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let scene_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("twin scene"),
            layout: &scene_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: slots_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: geometry.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: materials_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureViewArray(&views_ref) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&sky_view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&material_sampler) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&clamp_sampler) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&noise) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&probe_irradiance) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(&probe_shadows) },
                wgpu::BindGroupEntry { binding: 10, resource: probe_volumes_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: slot_probes_buf.as_entire_binding() },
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
                layout: &frame_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
            });
            (buffer, group)
        };
        let map_frame = make_frame("twin map frame");
        let sky_frame = make_frame("twin sky frame");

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

        let sky_face = scene.sky.map_or(0, |s| scene.textures[s.texture as usize].width);
        let shadow_width = |l: Option<Lightmaps>| l.and_then(|l| l.shadows).map_or(0.0, |t| scene.textures[t as usize].width as f32);
        let map_light = PassLight {
            lightmaps: scene.lightmaps,
            shadow_width: shadow_width(scene.lightmaps),
            fog: fog_values(scene.post.gradient_fog.as_ref(), scene.post.fog.as_ref(), WORLD_SPACE, sky_face),
            probes: probe_count,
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
                PassLight { lightmaps: k.lightmaps, shadow_width: shadow_width(k.lightmaps), fog: fog_values(gradient, scene.post.fog.as_ref(), space, sky_face), probes: 0 }
            }
            _ => PassLight { lightmaps: None, shadow_width: 0.0, fog: map_light.fog, probes: 0 },
        };
        let sky = scene.sky.map(|s| {
            let t = &scene.textures[s.texture as usize];
            (s, ((t.width as f32).log2() - 3.0).max(0.0), (t.mips.len() as f32 - 3.0).max(0.0))
        });

        Self {
            quality,
            gpu_bytes,
            draws: all.len(),
            triangles: all.iter().map(|d| d.triangles()).sum(),
            water_draws,
            glass_draws,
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
            transparent_pipelines,
            sky_pipeline,
            resolve_pipeline,
            resolve_layout,
            gtao_main_pipeline,
            gtao_denoise_pipeline,
            gtao_layout,
            ao_read_layout,
            refract_layout,
            geometry,
            map_light,
            sky_light,
            sun: scene.sun,
            sky,
            placement,
            post,
            white_ao,
        }
    }

    pub fn targets(&self, device: &wgpu::Device, queue: &wgpu::Queue, width: u32, height: u32) -> TwinTargets {
        let size = (width.max(1), height.max(1));
        let ao_size = self.quality.ao_size(size.0, size.1);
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
            "twin scene resolved",
            size,
            HDR_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let scene_resolved_view = scene_resolved.create_view(&Default::default());
        let scene_msaa_view = (msaa > 1).then(|| mk_tex("twin scene msaa", size, HDR_FORMAT, msaa, wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default()));
        let scene_copy = mk_tex("twin scene copy", size, HDR_FORMAT, 1, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
        let scene_copy_view = scene_copy.create_view(&Default::default());

        let depth_view = mk_tex("twin depth", size, DEPTH_FORMAT, msaa, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let normal_view = mk_tex("twin normal", size, wgpu::TextureFormat::Rgba8Unorm, msaa, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());

        let resolved_depth_view = mk_tex("twin resolved depth", size, wgpu::TextureFormat::R32Float, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let resolved_normal_view = mk_tex("twin resolved normal", size, HDR_FORMAT, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let ao_raw_view = mk_tex("twin ao raw", ao_size, HDR_FORMAT, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let ao_final_view = mk_tex("twin ao final", ao_size, HDR_FORMAT, 1, wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());

        let gtao_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("twin gtao params"),
            size: std::mem::size_of::<GtaoUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let resolve_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("twin resolve"),
            layout: &self.resolve_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&normal_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
            ],
        });
        let gtao_main_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("twin gtao main"),
            layout: &self.gtao_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: gtao_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&ao_raw_view) },
            ],
        });
        let gtao_denoise_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("twin gtao denoise"),
            layout: &self.gtao_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: gtao_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ao_raw_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&ao_final_view) },
            ],
        });
        let active_ao = if self.quality.uses_ao() { &ao_final_view } else { &self.white_ao };
        let ao_read_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("twin ao read"),
            layout: &self.ao_read_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(active_ao) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&resolved_normal_view) },
            ],
        });
        let refract_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("twin refract"),
            layout: &self.refract_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&scene_copy_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&resolved_depth_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(active_ao) },
            ],
        });

        let post = self.post.targets(device, queue, size, &scene_resolved_view);
        TwinTargets {
            size,
            ao_size,
            post,
            scene_resolved,
            scene_resolved_view,
            scene_msaa_view,
            scene_copy,
            depth_view,
            normal_view,
            gtao_uniform,
            resolve_group,
            gtao_main_group,
            gtao_denoise_group,
            ao_read_group,
            refract_group,
        }
    }

    fn frame_uniform(&self, view: &View, light: &PassLight, size: (u32, u32), seconds: f32, debug: DebugView, prepass_active: bool) -> FrameUniform {
        let aspect = size.0 as f32 / size.1 as f32;
        let view_mat = view.view();
        let view_proj = view.projection(aspect) * view_mat;
        let lightmaps = light.lightmaps.map_or([NONE; 4], |l| [l.irradiance, l.directional.unwrap_or(NONE), l.shadows.unwrap_or(NONE), u32::from(light.shadow_width > 4096.0)]);
        let sky_yaw = self.sky.as_ref().map_or(0.0, |(s, _, _)| s.yaw.to_radians());
        let (sky, sky_info) = match &self.sky {
            Some((s, max_lod, ambient)) => ([s.tint[0], s.tint[1], s.tint[2], sky_yaw], [1.0, *max_lod, *ambient, light.shadow_width]),
            None => ([1.0, 1.0, 1.0, 0.0], [0.0, 0.0, 0.0, light.shadow_width]),
        };
        let f = &light.fog;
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
            probe_info: [light.probes as f32, sky_yaw.cos(), sky_yaw.sin(), 0.0],
            quality_flags: [self.quality.shader_flags(), debug.as_u32(), u32::from(prepass_active), 0],
        }
    }

    /// Executes the full multi-pass frame graph up to `present()`.
    pub fn render(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &TwinTargets, view: &View, seconds: f32, debug: DebugView) {
        let size = targets.size;
        let aspect = size.0 as f32 / size.1 as f32;
        let sky_view = self.placement.map_or(*view, |p| p.view(view));
        let frustum = Frustum::from_view_proj(view.view_proj(aspect));
        let uses_ao = self.quality.uses_ao();
        let msaa_active = targets.scene_msaa_view.is_some();

        queue.write_buffer(&self.map_frame.0, 0, bytemuck::bytes_of(&self.frame_uniform(view, &self.map_light, size, seconds, debug, uses_ao)));
        queue.write_buffer(&self.sky_frame.0, 0, bytemuck::bytes_of(&self.frame_uniform(&sky_view, &self.sky_light, size, seconds, debug, false)));

        if uses_ao {
            let tan_half_y = (view.fov_y * 0.5).tan();
            let tan_half_x = tan_half_y * aspect;
            let scale = if targets.ao_size.0 < size.0 { 2 } else { 1 };
            let gtao_params = GtaoUniform {
                dims: [size.0 as f32, size.1 as f32, targets.ao_size.0 as f32, targets.ao_size.1 as f32],
                proj: [tan_half_x, tan_half_y, view.near, view.far],
                radius: [self.quality.ao_radius_m, self.quality.ao_power, self.quality.ao_radius_m * 0.55, self.quality.ao_radius_m * 1.15],
                counts: [self.quality.ao_slices, self.quality.ao_steps, scale, 0],
            };
            queue.write_buffer(&targets.gtao_uniform, 0, bytemuck::bytes_of(&gtao_params));
        }

        let hdr_draw_view = targets.scene_msaa_view.as_ref().unwrap_or(&targets.scene_resolved_view);

        // Pass 1: Sky & 3D Skybox into HDR target (matching MSAA count).
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("twin sky"),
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
                        pass.set_pipeline(&self.sky_map_pipelines[&d.key]);
                        bound_key = Some(d.key);
                    }
                    if bound_fmt != Some(d.format) {
                        pass.set_index_buffer(self.geometry.slice(..), d.format);
                        bound_fmt = Some(d.format);
                    }
                    pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
                }
            }
        }

        // Pass 2 & 3: Depth + Octahedral View-Normal Prepass -> Compute Resolve -> XeGTAO.
        if uses_ao {
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("twin prepass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &targets.normal_view,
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
                }
            }

            {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("twin resolve+gtao"), timestamp_writes: None });
                cpass.set_pipeline(&self.resolve_pipeline);
                cpass.set_bind_group(0, &targets.resolve_group, &[]);
                cpass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);

                cpass.set_pipeline(&self.gtao_main_pipeline);
                cpass.set_bind_group(0, &targets.gtao_main_group, &[]);
                cpass.dispatch_workgroups(targets.ao_size.0.div_ceil(8), targets.ao_size.1.div_ceil(8), 1);

                cpass.set_pipeline(&self.gtao_denoise_pipeline);
                cpass.set_bind_group(0, &targets.gtao_denoise_group, &[]);
                cpass.dispatch_workgroups(targets.ao_size.0.div_ceil(8), targets.ao_size.1.div_ceil(8), 1);
            }
        }

        // Pass 4: Forward PBR Map Pass (Equal-Z when prepass ran; hardware MSAA resolve into scene_resolved).
        {
            let depth_load = if uses_ao { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(0.0) };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("twin map"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hdr_draw_view,
                    resolve_target: msaa_active.then_some(&targets.scene_resolved_view),
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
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
            }
        }

        // Pass 5: Refractive Water, Fresnel Glass, and Depth-Feathered Effects on resolved single-sample HDR.
        let any_refract = self.water_glass_draws.iter().any(|d| frustum.intersects(d.center, d.half));
        let any_effects = self.effect_draws.iter().any(|d| frustum.intersects(d.center, d.half));
        if debug == DebugView::Shaded && (any_refract || any_effects) {
            if !uses_ao {
                // Populate resolved_depth for Low preset (no prepass ran).
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("twin resolve low"), timestamp_writes: None });
                cpass.set_pipeline(&self.resolve_pipeline);
                cpass.set_bind_group(0, &targets.resolve_group, &[]);
                cpass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);
            }
            if any_refract && (self.quality.water_refraction || self.quality.glass_fresnel) {
                encoder.copy_texture_to_texture(
                    targets.scene_resolved.as_image_copy(),
                    targets.scene_copy.as_image_copy(),
                    wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                );
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("twin transparent"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.scene_resolved_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_bind_group(0, &self.map_frame.1, &[]);
            pass.set_bind_group(1, &self.scene_group, &[]);
            pass.set_bind_group(2, &targets.refract_group, &[]);
            let (mut bound_key, mut bound_fmt) = (None, None);
            for d in self.water_glass_draws.iter().chain(&self.effect_draws) {
                if !frustum.intersects(d.center, d.half) {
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
            }
        }
        let _ = &self.sky_effects;

        // Pass 6: CS2 exposure reduction & 4-level compute bloom.
        self.post.encode(encoder, &targets.post, false);
    }

    pub fn present(&self, pass: &mut wgpu::RenderPass<'_>, targets: &TwinTargets) {
        self.post.present(pass, &targets.post, false);
    }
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

fn make_transparent_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, k: Key, quality: QualityConfig) -> wgpu::RenderPipeline {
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
        multisample: Default::default(),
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

fn slots_with_probes(draws: &[&Draw], map_draws: usize, geometry: &[u8], probes: &[nades_pack::scene::ProbeVolume]) -> (Vec<Slot>, Vec<u32>) {
    let word = |offset: u64| (offset / 4) as u32;
    let probe_mats: Vec<(Mat4, [f32; 3])> = probes.iter().map(|v| (Mat4::from_cols_array(&v.to_local), v.bounds_extend)).collect();
    let mut slots = Vec::new();
    let mut indices = Vec::new();
    for (draw_idx, d) in draws.iter().enumerate() {
        let probe_offset = indices.len() as u32;
        if draw_idx < map_draws && d.lightmap.is_none() && !probe_mats.is_empty() {
            let [mn, mx] = [d.bounds.min, d.bounds.max];
            let corners = [
                Vec3::new(mn[0], mn[1], mn[2]),
                Vec3::new(mx[0], mn[1], mn[2]),
                Vec3::new(mn[0], mx[1], mn[2]),
                Vec3::new(mx[0], mx[1], mn[2]),
                Vec3::new(mn[0], mn[1], mx[2]),
                Vec3::new(mx[0], mn[1], mx[2]),
                Vec3::new(mn[0], mx[1], mx[2]),
                Vec3::new(mx[0], mx[1], mx[2]),
            ];
            for (pi, (to_local, ext)) in probe_mats.iter().enumerate() {
                let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
                for c in corners {
                    let l = to_local.transform_point3(c);
                    lo = lo.min(l);
                    hi = hi.max(l);
                }
                const EPS: f32 = 1e-4;
                if hi.x > -ext[0] - EPS && lo.x < 1.0 + ext[0] + EPS && hi.y > -ext[1] - EPS && lo.y < 1.0 + ext[1] + EPS && hi.z > -ext[2] - EPS && lo.z < 1.0 + ext[2] + EPS {
                    indices.push(pi as u32);
                }
            }
        }
        let probe_count = indices.len() as u32 - probe_offset;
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
            });
        }
    }
    (slots, indices)
}

fn gpu_material(m: &Material, scene: &Scene) -> GpuMaterial {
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

fn texture_type(dimension: wgpu::TextureViewDimension, filterable: bool) -> wgpu::BindingType {
    wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable }, view_dimension: dimension, multisampled: false }
}

fn sampler(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None }
}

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
                label: Some("twin mask noise"),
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
    use glam::Vec3;
    use nades_render::View;

    use super::{DebugView, Frustum};

    #[test]
    fn frustum_culls_boxes_behind_and_outside_camera() {
        let view = View::from_setpos([0.0, 0.0, 0.0], 0.0, 0.0, 64.0);
        let f = Frustum::from_view_proj(view.view_proj(16.0 / 9.0));
        let forward = view.forward();
        // Box 10m directly ahead of eye is visible.
        assert!(f.intersects(view.eye + forward * 10.0, Vec3::splat(1.0)));
        // Box 10m directly behind camera is culled.
        assert!(!f.intersects(view.eye - forward * 10.0, Vec3::splat(1.0)));
        // Box far above the frustum is culled.
        assert!(!f.intersects(view.eye + forward * 5.0 + Vec3::new(0.0, 50.0, 0.0), Vec3::splat(1.0)));
    }

    #[test]
    fn debug_view_shader_ids_are_distinct() {
        let ids = [DebugView::Shaded, DebugView::Ao, DebugView::Normals, DebugView::Depth, DebugView::Albedo].map(DebugView::as_u32);
        assert_eq!(ids, [0, 1, 2, 3, 4]);
    }
}

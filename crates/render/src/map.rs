//! A pack's map on the GPU, drawn in CS2's look (`map.wgsl`, then `post.wgsl` through [`crate::post`]).
//!
//! - **Uploads.** The pack's Geometry and Textures sections become GPU buffers. On Metal they are the pack's own
//!   mapped pages (`newBufferWithBytesNoCopy`): nothing is copied or zero-filled on the CPU. The GPU copies each
//!   texture's mips out of that buffer as the pack lays them out. Elsewhere each section is copied once.
//! - **One bind group for the scene.** Every texture is in one binding array, every material in one table, every
//!   drawn instance in one slot table; `map.wgsl` pulls the vertices from the Geometry section. A draw is one
//!   `draw_indexed` whose instances index the slots, so the only state that changes between draws is the pipeline.
//! - **The draws are recorded once** into render bundles (the map's, the 3D skybox's), which every frame executes;
//!   csgo_effects surfaces, which read the depth drawn before them, draw in passes of their own.
//! - **A frame** is: the sky and the 3D skybox from the sky camera; the map over them with the depth cleared, and the
//!   shown throw's flight ([`crate::throw`]); the map's effects and the throw's fire; the composite, which adds the
//!   smoke ([`crate::smoke`]); then exposure, bloom and the present pass ([`crate::post`]).

use std::borrow::{Borrow, Cow};
use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use nades_pack::Pack;
use nades_pack::scene::{AlphaMode, Chunk, CubemapFog, Draw, GradientFog, IndexFormat, Lightmaps, Material, Scene, Semantic, Shading, Texture, TextureFormat};
use wgpu::util::DeviceExt as _;

use crate::post::{self, HDR_FORMAT};
use crate::smoke::{Composite, Pong, SmokeLight};
use crate::throw::{ThrowLayer, ThrowTargets, to_scene};
use crate::view::{INCH, SkyPlacement, View};

/// The depth buffer's format. Depth is reversed: 1 at the near plane, 0 at the far one.
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// An absent stream or texture, in slots and materials.
const NONE: u32 = u32::MAX;

/// One drawn instance, as `map.wgsl` reads it.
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
    _pad: [u32; 2],
}

/// A material, as `map.wgsl` reads it.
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

/// `map.wgsl`'s Frame: what one pass (the map's, or the 3D skybox's) draws with.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct FrameUniform {
    view_proj: [f32; 16],
    inverse_view_proj: [f32; 16],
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
    point: [f32; 4],
    point_color: [f32; 4],
    point_falloff: [f32; 4],
}

/// One light probe volume, as `map.wgsl` reads it.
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

// info.z flags, as map.wgsl names them
const MODEL_TINT_1: u32 = 1;
const NEW_BLENDING: u32 = 8;
const UV2_1: u32 = 16;
const RGB_NORMAL_1: u32 = 128;
const ADDITIVE: u32 = 1024;
const MASK_1: u32 = 2048;
const DOUBLE_SIDED: u32 = 16384;

/// How a draw's fragments reach the target.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
enum Stage {
    Opaque,
    Mask,
    Blend,
    Additive,
    Effects,
    EffectsAdditive,
}

/// What a draw's pipeline depends on.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    stage: Stage,
    double_sided: bool,
}

fn stage(m: &Material) -> Stage {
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

fn key(scene: &Scene, material: u32) -> Key {
    let m = &scene.materials[material as usize];
    Key { stage: stage(m), double_sided: m.double_sided }
}

/// One effects draw, recorded each frame (it reads the depth drawn before it).
struct EffectDraw {
    key: Key,
    indices: std::ops::Range<u32>,
    format: wgpu::IndexFormat,
    slots: std::ops::Range<u32>,
}

/// One pass's camera-independent constants.
#[derive(Clone, Copy)]
struct PassLight {
    lightmaps: Option<Lightmaps>,
    shadow_width: f32,
    fog: FogValues,
    /// Light probe volumes it samples: the map's in the map's pass, none in the skybox's (its own space).
    probes: usize,
}

/// The fog of one pass, as map.wgsl's Frame holds it (render/fog.ts `fogValues`).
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
    let mut v = FogValues { gradient: [0.0, 1.0, 0.0, 0.0], gradient_exp: [1.0, 1.0, 0.0, 0.0], cube: [0.0, 0.0, 0.0, 1.0], cube_height: [1.0, 0.0, 0.0, 0.0], cube_color: [1.0, 0.0, 0.0, 0.0], ..Default::default() };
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

/// The targets for one frame size: the scene's colour and depth, and the post-processing's.
pub struct Targets {
    pub post: post::Targets,
    /// The scene before the composite pass adds the smoke into `post.hdr`.
    scene: wgpu::TextureView,
    depth: wgpu::TextureView,
    /// The depth as the effects passes read it.
    depth_group: wgpu::BindGroup,
    /// The scene's colour and depth, as the composite reads them.
    scene_group: wgpu::BindGroup,
    throw: ThrowTargets,
    /// The targets the smoke's passes go through before the last, over this depth ([`Map::ready_clouds`]).
    pong: Pong,
    /// True when the composite pass wrote to `post.hdr_view`; false when no smoke ran and `post` reads `scene` directly.
    use_hdr: std::cell::Cell<bool>,
}

impl Targets {
    pub fn size(&self) -> (u32, u32) {
        self.post.size
    }
}

/// Shader modules, layouts, pipelines, samplers and static textures shared across every resident map so background
/// map opens avoid recompiling `map.wgsl`, `post.wgsl`, `smoke.wgsl` and `throw.wgsl`.
pub struct SharedPipelines {
    shader: wgpu::ShaderModule,
    frame_layout: wgpu::BindGroupLayout,
    depth_layout: wgpu::BindGroupLayout,
    post: Arc<post::SharedPost>,
    smoke: Arc<crate::smoke::SharedSmoke>,
    throw: Arc<crate::throw::SharedThrow>,
    white: wgpu::TextureView,
    noise: wgpu::TextureView,
    material_sampler: wgpu::Sampler,
    clamp_sampler: wgpu::Sampler,
}

pub struct Map {
    /// This map's own number in the process: targets made for one map are not another's.
    pub id: u64,
    /// What it holds on the GPU: its textures as the GPU allocated them, and its geometry.
    pub gpu_bytes: u64,
    pub draws: usize,
    pub triangles: u64,
    shared: Arc<SharedPipelines>,
    scene_group: wgpu::BindGroup,
    map_frame: (wgpu::Buffer, wgpu::BindGroup),
    sky_frame: (wgpu::Buffer, wgpu::BindGroup),
    map_bundle: wgpu::RenderBundle,
    sky_bundle: Option<wgpu::RenderBundle>,
    map_effects: Vec<EffectDraw>,
    sky_effects: Vec<EffectDraw>,
    pipelines: HashMap<Key, wgpu::RenderPipeline>,
    sky_pipeline: wgpu::RenderPipeline,
    geometry: wgpu::Buffer,
    map_light: PassLight,
    sky_light: PassLight,
    sun: Option<nades_pack::scene::Sun>,
    sky: Option<(nades_pack::scene::Sky, f32, f32)>,
    placement: Option<SkyPlacement>,
    post: post::Effects,
    /// Whether any effects material on this map has time-panning masks.
    animated_effects: bool,
    /// The composite pass and the shown smoke.
    pub composite: Composite,
    /// The shown throw's flight, bursts and fire.
    pub throw: ThrowLayer,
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

/// What a frame draws of the scene's throws beyond what [`Map::throw`] and [`Map::composite`] hold: the effects' light
/// on the map, and how many jittered frames the target has averaged.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameEffects {
    pub light: Option<PointLight>,
    pub accumulated: u32,
}

impl Map {
    /// Puts `scene` on the GPU from `pack` and records its draws for `output` targets. The texture copies are
    /// submitted before it returns; the GPU runs them ahead of any frame. `mark` records start-up stages.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, pack: &'static Pack, scene: &Scene, output: wgpu::TextureFormat, mark: &(dyn Fn(&'static str) + Sync)) -> Self {
        Self::build(device, queue, pack, scene, output, mark, false, None)
    }

    /// As [`Map::new`], for a map opened beside a window's frames: the texture copies go to the GPU in submissions of
    /// about 0.8 ms of copying, at most two of them on the GPU at once, the older waited for without holding wgpu's
    /// device lock ([`crate::Submitted`]). One submission of all of a map's copies took the GPU 13–64 ms, and every
    /// window frame submitted meanwhile waited behind it; now a frame waits behind two at most. The last ones may
    /// still be on the GPU when it returns.
    pub fn new_paced(device: &wgpu::Device, queue: &wgpu::Queue, pack: &'static Pack, scene: &Scene, output: wgpu::TextureFormat, mark: &(dyn Fn(&'static str) + Sync)) -> Self {
        Self::build(device, queue, pack, scene, output, mark, true, None)
    }

    /// As [`Map::new_paced`], reusing shader modules, pipelines, samplers and static textures from an already-opened
    /// map ([`Map::shared`]).
    pub fn new_paced_shared(device: &wgpu::Device, queue: &wgpu::Queue, pack: &'static Pack, scene: &Scene, output: wgpu::TextureFormat, shared: Arc<SharedPipelines>, mark: &(dyn Fn(&'static str) + Sync)) -> Self {
        Self::build(device, queue, pack, scene, output, mark, true, Some(shared))
    }

    /// Pipelines, layouts, samplers and static textures that another map on the same device can reuse.
    pub fn shared(&self) -> Arc<SharedPipelines> {
        self.shared.clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn build(device: &wgpu::Device, queue: &wgpu::Queue, pack: &'static Pack, scene: &Scene, output: wgpu::TextureFormat, mark: &(dyn Fn(&'static str) + Sync), paced: bool, existing: Option<Arc<SharedPipelines>>) -> Self {
        let count = scene.textures.len().max(1) as u32;
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene"),
            entries: &[
                storage(0, wgpu::ShaderStages::VERTEX),
                storage(1, wgpu::ShaderStages::VERTEX),
                storage(2, wgpu::ShaderStages::FRAGMENT),
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2), count: NonZeroU32::new(count) },
                wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::Cube), count: None },
                sampler(5),
                sampler(6),
                wgpu::BindGroupLayoutEntry { binding: 7, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D2), count: None },
                wgpu::BindGroupLayoutEntry { binding: 8, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D3), count: None },
                wgpu::BindGroupLayoutEntry { binding: 9, visibility: wgpu::ShaderStages::FRAGMENT, ty: texture_type(wgpu::TextureViewDimension::D3), count: None },
                storage(10, wgpu::ShaderStages::FRAGMENT),
                storage(11, wgpu::ShaderStages::FRAGMENT),
            ],
        });
        let (shader_owned, frame_owned, depth_owned) = if existing.is_none() {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("map"), source: wgpu::ShaderSource::Wgsl(include_str!("map.wgsl").into()) });
            let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("frame"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: NonZeroU64::new(std::mem::size_of::<FrameUniform>() as u64) },
                    count: None,
                }],
            });
            let depth_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("scene depth"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                }],
            });
            (Some(shader), Some(frame_layout), Some(depth_layout))
        } else {
            (None, None, None)
        };
        let shader = existing.as_ref().map(|s| &s.shader).or(shader_owned.as_ref()).expect("map shader");
        let frame_layout = existing.as_ref().map(|s| &s.frame_layout).or(frame_owned.as_ref()).expect("frame layout");
        let depth_layout = existing.as_ref().map(|s| &s.depth_layout).or(depth_owned.as_ref()).expect("depth layout");
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("map"), bind_group_layouts: &[Some(frame_layout), Some(&scene_layout)], immediate_size: 0 });
        let effects_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("effects"), bind_group_layouts: &[Some(frame_layout), Some(&scene_layout), Some(depth_layout)], immediate_size: 0 });
        let mut keys: Vec<Key> = scene.all_draws().map(|d| key(scene, d.material)).collect();
        keys.sort_by_key(|k| (k.stage, k.double_sided));
        keys.dedup();

        let uploads = uploads(scene);
        let kinds = kinds(&uploads);

        let shared_post = existing.as_ref().filter(|s| s.post.output() == output).map(|s| s.post.clone());
        let shared_smoke = existing.as_ref().map(|s| s.smoke.clone());
        let shared_throw = existing.as_ref().map(|s| s.throw.clone());
        let (layout, effects_layout, uploads, kinds) = (&layout, &effects_layout, &uploads, &kinds);
        let (pipelines, sky_pipeline, post, textures, firsts, geometry, composite, mut throw) = std::thread::scope(|s| {
            let copies = compare_textures(s, pack.textures(), &scene.chunks, uploads, kinds);
            // each pipeline on its own thread, while this one sets up the buffers and textures
            let pipelines: Vec<_> = keys.iter().map(|&k| s.spawn(move || (k, pipeline(device, if matches!(k.stage, Stage::Effects | Stage::EffectsAdditive) { effects_layout } else { layout }, shader, k)))).collect();
            let sky = s.spawn(move || sky_pipeline(device, layout, shader));
            let post = s.spawn(move || match shared_post {
                Some(sp) => post::Effects::with_shared(device, queue, &scene.post, sp),
                None => post::Effects::new(device, queue, &scene.post, output),
            });
            let composite = s.spawn(move || match shared_smoke {
                Some(ss) => Composite::with_shared(device, SmokeLight::of(scene.sun.as_ref()), ss),
                None => Composite::new(device, SmokeLight::of(scene.sun.as_ref())),
            });
            let throw = s.spawn(move || match shared_throw {
                Some(st) => ThrowLayer::with_shared(device, st),
                None => ThrowLayer::new(device, queue),
            });
            let geometry = buffer_over(device, "geometry", pack.geometry(), wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE);
            mark("map:buffers");
            // one GPU texture for each set of byte-identical ones, each made once the comparisons say whether it is a copy
            let (textures, firsts) = upload_textures(device, queue, pack, &scene.chunks, uploads, (kinds, &copies), paced);
            mark("map:copies");
            let pipelines: HashMap<Key, wgpu::RenderPipeline> = pipelines.into_iter().map(|p| p.join().expect("a pipeline thread")).collect();
            let sky = sky.join().expect("the sky's pipeline thread");
            let post = post.join().expect("the post-processing's thread");
            let composite = composite.join().expect("the composite's thread");
            let throw = throw.join().expect("the throw's thread");
            mark("map:pipelines");
            (pipelines, sky, post, textures, firsts, geometry, composite, throw)
        });

        let gpu_bytes = geometry.size() + uploads.iter().zip(&textures).enumerate().filter(|&(i, _)| firsts[i] == i).map(|(_, (t, texture))| allocated_bytes(texture).unwrap_or_else(|| texture_bytes(t))).sum::<u64>();
        let shared = match existing {
            Some(sp) => sp,
            None => {
                let white = device
                    .create_texture_with_data(
                        queue,
                        &wgpu::TextureDescriptor { label: Some("white"), size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        &[255; 4],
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
                    anisotropy_clamp: 8,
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
                    shader: shader_owned.expect("shader"),
                    frame_layout: frame_owned.expect("frame layout"),
                    depth_layout: depth_owned.expect("depth layout"),
                    post: post.shared(),
                    smoke: composite.shared(),
                    throw: throw.shared(),
                    white,
                    noise,
                    material_sampler,
                    clamp_sampler,
                })
            }
        };
        let views: Vec<wgpu::TextureView> = scene.textures.iter().zip(&textures).map(|(t, texture)| if t.is_cube() || t.volume { shared.white.clone() } else { texture.create_view(&Default::default()) }).collect();
        let volume_view = |t: Option<u32>| match t {
            Some(t) => textures[t as usize].create_view(&Default::default()),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor { label: Some("no probes"), size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D3, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] },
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
                GpuProbeVolume { to_local: v.to_local, atlas_scale: four(v.atlas_scale), atlas_offset: four(v.atlas_offset), border_min: four(v.border_min), border_max: four(v.border_max), inverse_edge: four(v.inverse_edge), bounds_extend: four(v.bounds_extend) }
            })
            .collect();
        let probe_count = probe_volumes.len();
        if probe_volumes.is_empty() {
            probe_volumes.push(GpuProbeVolume::zeroed());
        }
        let probe_volumes = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("probe volumes"), contents: bytemuck::cast_slice(&probe_volumes), usage: wgpu::BufferUsages::STORAGE });
        let views: Vec<&wgpu::TextureView> = if views.is_empty() { vec![&shared.white] } else { views.iter().collect() };
        let sky_view = match scene.sky {
            Some(sky) => textures[sky.texture as usize].create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() }),
            None => device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor { label: Some("no sky"), size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 6 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] },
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
        let slots = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("slots"), contents: bytemuck::cast_slice(&slots), usage: wgpu::BufferUsages::STORAGE });
        let slot_probes = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("slot probes"), contents: bytemuck::cast_slice(&slot_probes), usage: wgpu::BufferUsages::STORAGE });
        let materials: Vec<GpuMaterial> = scene.materials.iter().map(|m| gpu_material(m, scene)).collect();
        let materials = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("materials"), contents: bytemuck::cast_slice(&materials), usage: wgpu::BufferUsages::STORAGE });
        let scene_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene"),
            layout: &scene_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: slots.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: geometry.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: materials.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureViewArray(&views) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&sky_view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&shared.material_sampler) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&shared.clamp_sampler) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&shared.noise) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&probe_irradiance) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(&probe_shadows) },
                wgpu::BindGroupEntry { binding: 10, resource: probe_volumes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: slot_probes.as_entire_binding() },
            ],
        });
        let frame = |label: &str| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: std::mem::size_of::<FrameUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some(label), layout: &shared.frame_layout, entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }] });
            (buffer, group)
        };
        let map_frame = frame("map frame");
        let sky_frame = frame("sky frame");

        // the draws: a bundle of the opaque and blended ones per pass, the effects listed for each frame
        let record = |draws: &[Draw], first_slot: u32, frame: &wgpu::BindGroup| -> (Option<wgpu::RenderBundle>, Vec<EffectDraw>) {
            let mut encoder = device.create_render_bundle_encoder(&wgpu::RenderBundleEncoderDescriptor {
                label: Some("map"),
                color_formats: &[Some(HDR_FORMAT)],
                depth_stencil: Some(wgpu::RenderBundleDepthStencil { format: DEPTH_FORMAT, depth_read_only: false, stencil_read_only: true }),
                sample_count: 1,
                multiview: None,
            });
            encoder.set_bind_group(0, frame, &[]);
            encoder.set_bind_group(1, &scene_group, &[]);
            let (mut bound_key, mut bound_format) = (None, None);
            let mut slot = first_slot;
            let mut effects = Vec::new();
            for d in draws {
                let k = key(scene, d.material);
                let (first, format) = index_range(d);
                let instances = d.instance_count();
                if matches!(k.stage, Stage::Effects | Stage::EffectsAdditive) {
                    effects.push(EffectDraw { key: k, indices: first..first + d.index_count, format, slots: slot..slot + instances });
                    slot += instances;
                    continue;
                }
                if bound_key != Some(k) {
                    encoder.set_pipeline(&pipelines[&k]);
                    bound_key = Some(k);
                }
                if bound_format != Some(format) {
                    encoder.set_index_buffer(geometry.slice(..), format);
                    bound_format = Some(format);
                }
                encoder.draw_indexed(first..first + d.index_count, 0, slot..slot + instances);
                slot += instances;
            }
            (Some(encoder.finish(&wgpu::RenderBundleDescriptor { label: Some("map") })), effects)
        };
        let (map_bundle, map_effects) = record(&scene.draws, 0, &map_frame.1);
        let map_slots = scene.draws.iter().map(Draw::instance_count).sum();
        let (sky_bundle, sky_effects) = match &scene.skybox {
            Some(skybox) if !skybox.draws.is_empty() => record(&skybox.draws, map_slots, &sky_frame.1),
            _ => (None, Vec::new()),
        };
        mark("map:bundle");

        throw.toward_sun = composite.light.toward_sun;
        let sky_face = scene.sky.map_or(0, |s| scene.textures[s.texture as usize].width);
        let shadow_width = |l: Option<Lightmaps>| l.and_then(|l| l.shadows).map_or(0.0, |t| scene.textures[t as usize].width as f32);
        let map_light = PassLight { lightmaps: scene.lightmaps, shadow_width: shadow_width(scene.lightmaps), fog: fog_values(scene.post.gradient_fog.as_ref(), scene.post.fog.as_ref(), WORLD_SPACE, sky_face), probes: probe_count };
        let placement = scene.skybox.as_ref().map(|k| {
            let origin = Vec3::from_array(k.origin);
            let radius = k.draws.iter().flat_map(|d| [d.bounds.min, d.bounds.max]).map(|corner| Vec3::from_array(corner).distance(origin)).fold(0.0f32, f32::max);
            SkyPlacement { scale: k.scale, origin, reference: Vec3::from_array(k.reference), radius: radius * 1.8 }
        });
        let sky_light = match (&scene.skybox, &placement) {
            (Some(k), Some(p)) => {
                let space = crate::map::FogSpace { distance: 1.0 / p.scale, height: p.origin.y - p.reference.y / p.scale };
                let gradient = k.gradient_fog.as_ref().or(scene.post.gradient_fog.as_ref());
                PassLight { lightmaps: k.lightmaps, shadow_width: shadow_width(k.lightmaps), fog: fog_values(gradient, scene.post.fog.as_ref(), space, sky_face), probes: 0 }
            }
            _ => PassLight { lightmaps: None, shadow_width: 0.0, fog: map_light.fog, probes: 0 },
        };
        let sky = scene.sky.map(|s| {
            let t = &scene.textures[s.texture as usize];
            (s, ((t.width as f32).log2() - 3.0).max(0.0), (t.mips.len() as f32 - 3.0).max(0.0))
        });
        let animated_effects = scene.all_draws().any(|d| {
            matches!(&scene.materials[d.material as usize].shading, Shading::Effects(e) if e.masks.iter().any(|m| m.is_some_and(|m| m[2] != 0.0 || m[3] != 0.0)))
        });
        static MAPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: MAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            gpu_bytes,
            draws: all.len(),
            triangles: all.iter().map(|d| d.triangles()).sum(),
            shared,
            scene_group,
            map_frame,
            sky_frame,
            map_bundle: map_bundle.expect("recorded"),
            sky_bundle,
            map_effects,
            sky_effects,
            pipelines,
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
        }
    }

    /// Whether any effects material on this map has time-panning masks.
    pub fn has_animated_effects(&self) -> bool {
        self.animated_effects
    }

    /// The targets for frames of `width`×`height` pixels.
    pub fn targets(&self, device: &wgpu::Device, queue: &wgpu::Queue, width: u32, height: u32) -> Targets {
        let size = (width.max(1), height.max(1));
        let depth = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("depth"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let depth_group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("scene depth"), layout: &self.shared.depth_layout, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth) }] });
        let scene = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("scene"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let post = self.post.targets(device, queue, size, &scene);
        let scene_group = self.composite.scene_group(device, &scene, &depth);
        let throw = self.throw.targets(device, &depth);
        Targets { post, scene, depth, depth_group, scene_group, throw, pong: Pong::default(), use_hdr: std::cell::Cell::new(false) }
    }

    /// The map's sun (towards it, in Hammer units' axes), for what the throw lights with it.
    pub fn toward_sun(&self) -> Vec3 {
        self.composite.light.toward_sun
    }

    fn frame_uniform(&self, view: &View, aspect: f32, light: &PassLight, size: (u32, u32), seconds: f32, point: Option<&PointLight>) -> FrameUniform {
        let view_proj = view.view_proj(aspect);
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
            point: point.map_or([0.0; 4], |p| {
                let at = to_scene(glam::DVec3::new(p.at.x.into(), p.at.y.into(), p.at.z.into()));
                [at.x, at.y, at.z, p.intensity]
            }),
            point_color: point.map_or([0.0; 4], |p| [p.color[0], p.color[1], p.color[2], p.distance]),
            point_falloff: [point.map_or(1.0, |p| p.decay), INCH, 0.0, 0.0],
        }
    }

    /// The csgo_effects surfaces of one pass (and, in the map's, the throw's fire), over the depth drawn before them.
    fn effects_pass(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets, frame: &wgpu::BindGroup, draws: &[EffectDraw], throw: bool) {
        let throw = throw && self.throw.has_effects();
        if draws.is_empty() && !throw {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("effects"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &targets.scene, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &targets.depth, depth_ops: None, stencil_ops: None }),
            ..Default::default()
        });
        if !draws.is_empty() {
            pass.set_bind_group(0, frame, &[]);
            pass.set_bind_group(1, &self.scene_group, &[]);
            pass.set_bind_group(2, &targets.depth_group, &[]);
            let (mut bound_key, mut bound_format) = (None, None);
            for d in draws {
                if bound_key != Some(d.key) {
                    pass.set_pipeline(&self.pipelines[&d.key]);
                    bound_key = Some(d.key);
                }
                if bound_format != Some(d.format) {
                    pass.set_index_buffer(self.geometry.slice(..), d.format);
                    bound_format = Some(d.format);
                }
                pass.draw_indexed(d.indices.clone(), 0, d.slots.clone());
            }
        }
        if throw {
            self.throw.draw_effects(&mut pass, &targets.throw);
        }
    }

    /// Every pass of a frame from `view` up to the present pass: the sky and the 3D skybox, the map and the shown throw,
    /// their effects, the composite (with the smoke), the exposure and the bloom, into `targets`. `seconds` animates
    /// the map effects' masks; `effects` says what of the throw this frame draws (its layer holds the rest).
    pub fn render(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, seconds: f32, effects: &FrameEffects) {
        self.render_scene(queue, encoder, targets, view, seconds, effects);
        self.render_composite(queue, encoder, targets, view, effects.accumulated);
        self.render_post(encoder, targets);
    }

    /// The passes that do not depend on a smoke's jittered sample: the sky and the 3D skybox, the map and the shown
    /// throw, their effects, into `targets`' scene colour and depth. A frame that averages several samples of its smoke
    /// draws these once (S46).
    pub fn render_scene(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, seconds: f32, effects: &FrameEffects) {
        let size = targets.size();
        let aspect = size.0 as f32 / size.1 as f32;
        let sky_view = self.placement.map_or(*view, |p| p.view(view));
        queue.write_buffer(&self.map_frame.0, 0, bytemuck::bytes_of(&self.frame_uniform(view, aspect, &self.map_light, size, seconds, effects.light.as_ref())));
        queue.write_buffer(&self.sky_frame.0, 0, bytemuck::bytes_of(&self.frame_uniform(&sky_view, aspect, &self.sky_light, size, seconds, None)));
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sky"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &targets.scene, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &targets.depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }), stencil_ops: None }),
                ..Default::default()
            });
            pass.set_pipeline(&self.sky_pipeline);
            pass.set_bind_group(0, &self.sky_frame.1, &[]);
            pass.set_bind_group(1, &self.scene_group, &[]);
            pass.draw(0..3, 0..1);
            if let Some(bundle) = &self.sky_bundle {
                pass.execute_bundles(std::iter::once(bundle));
            }
        }
        self.effects_pass(encoder, targets, &self.sky_frame.1, &self.sky_effects, false);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("map"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &targets.scene, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &targets.depth, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }), stencil_ops: None }),
                ..Default::default()
            });
            pass.execute_bundles(std::iter::once(&self.map_bundle));
            self.throw.draw_scene(&mut pass);
        }
        self.effects_pass(encoder, targets, &self.map_frame.1, &self.map_effects, true);
    }

    /// The composite: the scene [`Map::render_scene`] left, through the smoke's `accumulated`-th jittered sample, averaged
    /// into the HDR target. Skipped completely when no smoke is active (post reads `targets.scene` directly).
    pub fn render_composite(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, accumulated: u32) {
        self.render_composite_samples(queue, encoder, targets, view, accumulated, 1);
    }

    /// Runs `samples` consecutive jittered smoke samples inside a single command encoder and single queue submission,
    /// using dynamic uniform offsets and screen-space scissor bounds on samples after the first.
    pub fn render_composite_samples(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &Targets, view: &View, start_accumulated: u32, samples: u32) {
        if !self.composite.any() || !self.composite.has_noise() {
            targets.use_hdr.set(false);
            return;
        }
        targets.use_hdr.set(true);
        let size = targets.size();
        let samples = samples.clamp(1, crate::smoke::ACCUMULATE);
        self.composite.prepare_samples(queue, view, size, samples);
        for k in 0..samples {
            self.composite.encode_sample(encoder, &targets.post.hdr_view, &targets.scene_group, &targets.pong, start_accumulated + k, k, view, size);
        }
    }

    /// The exposure and the bloom, from the HDR target (or `targets.scene` when no smoke ran); they keep nothing between frames.
    pub fn render_post(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets) {
        self.post.encode(encoder, &targets.post, targets.use_hdr.get());
    }

    /// Readies `targets` for the clouds the composite shows ([`Composite::set_clouds`]): the targets their passes go
    /// through, made the first time a frame shows two or more.
    pub fn ready_clouds(&self, device: &wgpu::Device, targets: &mut Targets) {
        self.composite.ready_targets(device, targets.size(), &targets.depth, &mut targets.pong);
    }

    /// The present pass's draw, into a pass on the output.
    pub fn present(&self, pass: &mut wgpu::RenderPass<'_>, targets: &Targets) {
        self.post.present(pass, &targets.post, targets.use_hdr.get());
    }
}

/// A draw's first index and its format, in the Geometry section bound whole as the index buffer.
fn index_range(d: &Draw) -> (u32, wgpu::IndexFormat) {
    let format = match d.index_format {
        IndexFormat::U16 => wgpu::IndexFormat::Uint16,
        IndexFormat::U32 => wgpu::IndexFormat::Uint32,
    };
    ((d.indices.offset / d.index_format.bytes()) as u32, format)
}

/// One slot per drawn instance, in draw order, plus the flat list of light-probe volume indices overlapping each
/// probe-lit draw's world-space AABB (cutting per-pixel probe loops from 67–82 volumes down to typically 1–4).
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
        for world in d.world_transforms(geometry) {
            let m = Mat4::from_cols_array(&world);
            let n = glam::Mat3::from_mat4(m).inverse().transpose();
            let normal_matrix = [n.x_axis.x, n.x_axis.y, n.x_axis.z, 0.0, n.y_axis.x, n.y_axis.y, n.y_axis.z, 0.0, n.z_axis.x, n.z_axis.y, n.z_axis.z, 0.0];
            slots.push(Slot {
                world,
                normal_matrix,
                positions: word(d.positions.offset),
                uv0: word(d.uv0.offset),
                uv1: d.uv1.map_or(NONE, |s| word(s.offset)),
                lightmap: d.lightmap.map_or(NONE, |l| word(l.uv.offset)),
                frames: word(d.frames.offset),
                colors: d.colors.map_or(NONE, |s| word(s.offset)),
                paint: d.paint.map_or(NONE, |s| word(s.offset)),
                material: d.material,
                probe_offset,
                probe_count,
                _pad: [0; 2],
            });
        }
    }
    (slots, indices)
}

#[cfg(test)]
fn slots(draws: &[&Draw], geometry: &[u8]) -> Vec<Slot> {
    slots_with_probes(draws, draws.len(), geometry, &[]).0
}

fn color_rows(m: &nades_pack::scene::ColorMatrix) -> [[f32; 4]; 3] {
    *m
}

/// A material as `map.wgsl` reads it.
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
    let mut flags = 0;
    if rgb_normal(m.normal) {
        flags |= RGB_NORMAL_1;
    }
    if m.double_sided {
        flags |= DOUBLE_SIDED;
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
                let (a, t) = (color_rows(&l.adjust), color_rows(&l.tint_adjust));
                for r in 0..3 {
                    g.adjust[k * 3 + r] = a[r];
                    g.tint_adjust[k * 3 + r] = t[r];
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

/// map.wgsl's `debug_mode` from `NADES_DEBUG`: what a frame shows instead of the picture, for debugging.
fn debug_mode() -> f64 {
    match std::env::var("NADES_DEBUG").as_deref() {
        Ok("unlit") => 1.0,
        Ok("indirect") => 2.0,
        Ok("visibility") => 3.0,
        Ok("albedo") => 4.0,
        Ok("irradiance") => 5.0,
        Ok("direction") => 6.0,
        Ok("normal") => 7.0,
        _ => 0.0,
    }
}

fn pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule, k: Key) -> wgpu::RenderPipeline {
    let alpha = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
    let over = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha };
    let add = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add }, alpha };
    let (fragment, blend, writes) = match k.stage {
        Stage::Opaque => ("opaque", None, true),
        Stage::Mask => ("mask", None, true),
        Stage::Blend => ("blend", Some(over), false),
        Stage::Additive => ("blend", Some(add), false),
        Stage::Effects => ("effects", Some(over), false),
        Stage::EffectsAdditive => ("effects", Some(add), false),
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: Some(layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
        primitive: wgpu::PrimitiveState { cull_mode: if k.double_sided { None } else { Some(wgpu::Face::Back) }, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(writes),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment),
            compilation_options: wgpu::PipelineCompilationOptions { constants: &[("debug_mode", debug_mode())], ..Default::default() },
            targets: &[Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn sky_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &wgpu::ShaderModule) -> wgpu::RenderPipeline {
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
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState { module: shader, entry_point: Some("sky"), compilation_options: Default::default(), targets: &[Some(HDR_FORMAT.into())] }),
        multiview_mask: None,
        cache: None,
    })
}

/// A texture as the pack describes it, empty: its format, size, layers and mip chain.
pub fn create_texture(device: &wgpu::Device, t: &Texture) -> wgpu::Texture {
    use wgpu::TextureFormat as F;
    let format = match (t.format, t.srgb) {
        (TextureFormat::Bc1, false) => F::Bc1RgbaUnorm,
        (TextureFormat::Bc1, true) => F::Bc1RgbaUnormSrgb,
        (TextureFormat::Bc3, false) => F::Bc3RgbaUnorm,
        (TextureFormat::Bc3, true) => F::Bc3RgbaUnormSrgb,
        (TextureFormat::Bc4, _) => F::Bc4RUnorm,
        (TextureFormat::Bc5, _) => F::Bc5RgUnorm,
        (TextureFormat::Bc6h, _) => F::Bc6hRgbUfloat,
        (TextureFormat::Bc7, false) => F::Bc7RgbaUnorm,
        (TextureFormat::Bc7, true) => F::Bc7RgbaUnormSrgb,
        (TextureFormat::Rgba8, false) => F::Rgba8Unorm,
        (TextureFormat::Rgba8, true) => F::Rgba8UnormSrgb,
    };
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(&t.name),
        size: wgpu::Extent3d { width: t.width, height: t.height, depth_or_array_layers: t.layers },
        mip_level_count: t.mips.len() as u32,
        sample_count: 1,
        dimension: if t.volume { wgpu::TextureDimension::D3 } else { wgpu::TextureDimension::D2 },
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// A soft, tiling value noise (mean about 0.5), the stand-in for the effects' masks the export leaves out
/// (show-me-the-nades' csgoEffects.ts `noise`).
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
            &wgpu::TextureDescriptor { label: Some("mask noise"), size: wgpu::Extent3d { width: SIZE as u32, height: SIZE as u32, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, view_formats: &[] },
            wgpu::util::TextureDataOrder::LayerMajor,
            &data,
        )
        .create_view(&Default::default())
}

/// Staging the Textures section may hold in flight where the GPU cannot read the pack's own pages.
const STAGING: u64 = 256 << 20;
/// A paced upload's submission on Metal, in bytes of copying: about 0.8 ms of the GPU's (an M5 Max copies 43 GB/s, and
/// spends 2 µs more on each copy, fitted over four maps' uploads).
#[cfg(target_os = "macos")]
const PACED_SUBMISSION: u64 = 32 << 20;
/// What one copy costs the GPU beside its bytes, in bytes copied in the same time (2 µs at 43 GB/s).
#[cfg(target_os = "macos")]
const COPY_BYTES: u64 = 86 << 10;
/// A paced upload's submissions on the GPU at once: the one being copied and the next, so that the GPU need not wait
/// for the uploading thread to wake (≈0.76 ms after a half-millisecond sleep).
const PACED_AHEAD: usize = 2;

/// The Metal upload's first submission, in texture bytes: small, so that the GPU starts copying at once.
#[cfg(target_os = "macos")]
const FIRST_RUN: u64 = 32 << 20;
/// The Metal upload's later submissions: each one is created and recorded while the GPU copies the one before.
#[cfg(target_os = "macos")]
const RUN: u64 = 192 << 20;

/// The scene's textures as they go to the GPU: the lightmaps' baked shadows (the map's and the 3D skybox's) with their
/// first mip only. map.wgsl samples them at level 0 only (`shadow_bicubic` and the single tap beside it, on the clamp
/// sampler), so the 4096² second level of an 8192² texture is never read: 11–22 MB a texture as Metal allocates it,
/// 146 MB across the seven pool maps. A texture that is also anything else (a material's, the sky, a probe atlas,
/// another lightmap) keeps its mips; a shader change that samples the shadows with gradients needs them back.
fn uploads(scene: &Scene) -> Vec<Cow<'_, Texture>> {
    let lightmaps = || [scene.lightmaps, scene.skybox.as_ref().and_then(|k| k.lightmaps)].into_iter().flatten();
    let shadows: HashSet<u32> = lightmaps().filter_map(|l| l.shadows).collect();
    let others: HashSet<u32> = scene
        .materials
        .iter()
        .flat_map(Material::textures)
        .chain(scene.sky.map(|s| s.texture))
        .chain(scene.probes.iter().flat_map(|p| [Some(p.irradiance), p.shadows]).flatten())
        .chain(lightmaps().flat_map(|l| [Some(l.irradiance), l.directional]).flatten())
        .collect();
    let level0 = |i: usize| shadows.contains(&(i as u32)) && !others.contains(&(i as u32));
    scene.textures.iter().enumerate().map(|(i, t)| if level0(i) && t.mips.len() > 1 { Cow::Owned(Texture { mips: t.mips[..1].to_vec(), ..t.clone() }) } else { Cow::Borrowed(t) }).collect()
}

/// For each texture, the first with its description: format, sRGB, size, layers and mip layout. Only textures of one
/// description can be copies of each other ([`compare_textures`]).
fn kinds(textures: &[impl Borrow<Texture>]) -> Vec<usize> {
    type Kind = (TextureFormat, bool, u32, u32, u32, bool, Vec<(u32, u32, u32, u32, u32)>);
    let mut firsts: HashMap<Kind, usize> = HashMap::new();
    textures.iter().enumerate().map(|(i, t)| (i, t.borrow())).map(|(i, t)| *firsts.entry((t.format, t.srgb, t.width, t.height, t.layers, t.volume, t.mips.iter().map(|m| (m.width, m.height, m.bytes_per_row, m.rows, m.layers)).collect())).or_insert(i)).collect()
}

/// Compares, on threads of `s`, each texture that has an earlier one of its description ([`kinds`]) with those, and
/// sends what they find as they find it, in each thread's order: (the texture, the first with its description and its
/// bytes), whose GPU texture both use. The packer plans a game file once for each name its materials give it (its path,
/// the export's image name, `.vtex` or `.vtex_c`), so a pack holds some of its textures two or three times (Cache 140
/// copies, 110 MB as Metal allocates them; 263 MB across the seven pool maps).
///
/// A texture is compared only with earlier ones of its description, its smallest mips first, so two that differ part
/// within a few bytes. What costs is reading both of each copy's bytes out of the mapping (Cache: 220 MB, mostly page
/// faults), which the threads share while the GPU textures are made in order.
fn compare_textures<'scope, 'env, T: Borrow<Texture> + Sync>(s: &'scope std::thread::Scope<'scope, 'env>, section: &'env [u8], chunks: &'env [Chunk], textures: &'env [T], kinds: &'env [usize]) -> std::sync::mpsc::Receiver<(usize, usize)> {
    let bytes = move |i: usize| {
        let t: &Texture = textures[i].borrow();
        let base = chunks[t.chunk as usize].offset;
        t.mips.iter().rev().map(move |m| &section[(base + m.offset) as usize..(base + m.offset + m.len()) as usize])
    };
    // the earliest equal one is its own first: bytes equal to the same bytes are equal
    let first = move |i: usize| (kinds[i]..i).filter(|&j| kinds[j] == kinds[i]).find(|&j| bytes(j).eq(bytes(i))).unwrap_or(i);
    let later = move || (0..kinds.len()).filter(move |&i| kinds[i] != i);
    let threads = std::thread::available_parallelism().map_or(1, |p| p.get()).min(COMPARE_THREADS).min(later().count()).max(1);
    let (found, copies) = std::sync::mpsc::channel();
    for k in 0..threads {
        let found = found.clone();
        s.spawn(move || {
            for i in later().skip(k).step_by(threads) {
                // the receiver stops listening only when Map::new is unwinding
                let _ = found.send((i, first(i)));
            }
        });
    }
    copies
}

/// Threads at most that compare a map's textures ([`compare_textures`]).
const COMPARE_THREADS: usize = 6;

/// Texture `i`'s first ([`compare_textures`]): itself unless it is a copy of an earlier one, waiting for the comparisons
/// to say.
fn first_of(firsts: &mut [Option<usize>], copies: &std::sync::mpsc::Receiver<(usize, usize)>, i: usize) -> usize {
    loop {
        if let Some(first) = firsts[i] {
            return first;
        }
        let (j, first) = copies.recv().expect("the textures' comparisons");
        firsts[j] = Some(first);
    }
}

/// Creates every texture of `uploads` ([`create_texture`], in order) but the copies of earlier ones (their
/// GPU texture is the earlier one's, [`compare_textures`]) and copies its mips from the pack's Textures section into
/// it. Answers the textures and each one's first.
///
/// - On Metal the GPU reads the mapping itself: one buffer over the whole section. The pack's pages are the staging,
///   and macOS charges them to the file's cache, not to the process (S20). The textures are created and their copies
///   recorded and submitted a run at a time ([`FIRST_RUN`] bytes, then [`RUN`]), so that the GPU copies while the rest
///   are created and recorded: in one submission, de_cache's 687 textures and 5,263 copies took ≈10 ms of the CPU
///   before the GPU began its ≈30 ms of copies, on the start's critical path.
/// - Elsewhere the section goes through staging buffers a chunk (≈32 MiB) at a time, at most [`STAGING`] bytes of them in
///   flight, so an upload never holds a copy of a whole map's textures.
/// - `paced` ([`Map::new_paced`]): submissions of [`PACED_SUBMISSION`] (Metal) or a chunk (elsewhere), at most
///   [`PACED_AHEAD`] of them on the GPU, the older ones waited for without holding wgpu's device lock.
fn upload_textures(device: &wgpu::Device, queue: &wgpu::Queue, pack: &'static Pack, chunks: &[Chunk], uploads: &[Cow<'_, Texture>], (kinds, copies): (&[usize], &std::sync::mpsc::Receiver<(usize, usize)>), paced: bool) -> (Vec<wgpu::Texture>, Vec<usize>) {
    let mut firsts: Vec<Option<usize>> = kinds.iter().enumerate().map(|(i, &kind)| (kind == i).then_some(i)).collect();
    let done = |firsts: Vec<Option<usize>>| firsts.into_iter().map(|f| f.expect("every texture compared")).collect();
    let copy = |encoder: &mut wgpu::CommandEncoder, buffer: &wgpu::Buffer, base: u64, t: &Texture, texture: &wgpu::Texture| {
        for (level, mip) in t.mips.iter().enumerate() {
            let (width, height) = mip.copy_size(t.format);
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo { buffer, layout: wgpu::TexelCopyBufferLayout { offset: base + mip.offset, bytes_per_row: Some(mip.bytes_per_row), rows_per_image: Some(mip.rows) } },
                wgpu::TexelCopyTextureInfo { texture, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width, height, depth_or_array_layers: mip.layers },
            );
        }
    };
    // a paced upload's submissions that may still be on the GPU, oldest first
    let mut ahead: std::collections::VecDeque<crate::Submitted> = Default::default();
    let mut submit = |encoder: wgpu::CommandEncoder| {
        let commands = encoder.finish();
        while paced
            && ahead.len() >= PACED_AHEAD
            && let Some(oldest) = ahead.pop_front()
        {
            oldest.wait(device);
        }
        let index = queue.submit([commands]);
        if paced {
            ahead.push_back(crate::Submitted::now(queue));
        }
        index
    };
    #[cfg(target_os = "macos")]
    if let Some(texels) = metal::no_copy(device, "textures", pack.textures(), wgpu::BufferUsages::COPY_SRC) {
        let encoder = || device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("textures") });
        let mut textures: Vec<wgpu::Texture> = Vec::with_capacity(uploads.len());
        let (mut recording, mut recorded, mut run, mut cost) = (encoder(), 0, FIRST_RUN, 0);
        for (i, t) in uploads.iter().enumerate() {
            let first = first_of(&mut firsts, copies, i);
            if first != i {
                textures.push(textures[first].clone());
                continue;
            }
            let texture = create_texture(device, t);
            copy(&mut recording, &texels, chunks[t.chunk as usize].offset, t, &texture);
            textures.push(texture);
            recorded += texture_bytes(t);
            cost += texture_bytes(t) + COPY_BYTES * t.mips.len() as u64;
            // paced, submissions the GPU copies in ≈0.8 ms; otherwise runs recorded while the GPU copies the last
            if if paced { cost >= PACED_SUBMISSION } else { recorded >= run } {
                submit(std::mem::replace(&mut recording, encoder()));
                (recorded, run, cost) = (0, RUN, 0);
            }
        }
        submit(recording);
        return (textures, done(firsts));
    }
    let mut textures: Vec<wgpu::Texture> = Vec::with_capacity(uploads.len());
    for (i, t) in uploads.iter().enumerate() {
        let first = first_of(&mut firsts, copies, i);
        textures.push(if first == i { create_texture(device, t) } else { textures[first].clone() });
    }
    let firsts: Vec<usize> = done(firsts);
    let own = || uploads.iter().zip(&textures).enumerate().filter(|&(i, _)| firsts[i] == i).map(|(_, pair)| pair);
    let section = pack.textures();
    let mut in_flight: std::collections::VecDeque<(wgpu::SubmissionIndex, u64)> = Default::default();
    let mut held = 0;
    for (k, chunk) in chunks.iter().enumerate() {
        // a chunk of copies only is not staged
        let mut own = own().filter(|(t, _)| t.chunk as usize == k).peekable();
        if own.peek().is_none() {
            continue;
        }
        let staging = buffer_copy(device, "textures chunk", &section[chunk.range()], wgpu::BufferUsages::COPY_SRC);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("textures") });
        for (t, texture) in own {
            copy(&mut encoder, &staging, 0, t, texture);
        }
        let size = staging.size();
        in_flight.push_back((submit(encoder), size));
        held += size;
        // the oldest chunks' staging is let go once the GPU has copied out of it (paced, it has: no wait)
        while held > STAGING
            && let Some((index, size)) = in_flight.pop_front()
        {
            let _ = device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
            held -= size;
        }
    }
    (textures, firsts)
}

/// A texture's bytes as the GPU stores them: whole blocks, every mip and layer, no row padding.
fn texture_bytes(t: &Texture) -> u64 {
    let block = t.format.block_dim();
    t.mips.iter().map(|m| u64::from(m.width.div_ceil(block)) * u64::from(m.height.div_ceil(block)) * u64::from(t.format.block_bytes()) * u64::from(m.layers)).sum()
}

/// What the GPU allocated for `texture` (Metal says; 4–15% above its blocks), where the backend can say.
fn allocated_bytes(texture: &wgpu::Texture) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        use objc2_metal::MTLAllocation as _;
        // SAFETY: only the texture's allocated size is read
        unsafe { texture.as_hal::<wgpu::hal::api::Metal>().map(|raw| raw.raw_handle().allocatedSize() as u64) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = texture;
        None
    }
}

/// A GPU buffer holding a copy of `bytes`, written through a mapping at creation.
fn buffer_copy(device: &wgpu::Device, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    let size = (bytes.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT).max(wgpu::COPY_BUFFER_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: true });
    buffer.get_mapped_range_mut(..bytes.len() as u64).expect("mapped at creation").copy_from_slice(bytes);
    buffer.unmap();
    buffer
}

/// A GPU buffer holding `bytes`: on Metal the bytes' own pages, elsewhere (or where Metal declines) a copy.
pub fn buffer_over(device: &wgpu::Device, label: &str, bytes: &'static [u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    #[cfg(target_os = "macos")]
    if let Some(buffer) = metal::no_copy(device, label, bytes, usage) {
        return buffer;
    }
    buffer_copy(device, label, bytes, usage)
}

#[cfg(target_os = "macos")]
mod metal {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2_metal::{MTLDevice as _, MTLResourceOptions};
    use wgpu::hal::api::Metal;

    /// Apple silicon's page size, which the pack aligns its sections to.
    const PAGE: usize = 16 * 1024;

    /// A Metal buffer whose storage is `bytes` themselves (no copy), when they start on a page and Metal accepts them.
    pub fn no_copy(device: &wgpu::Device, label: &str, bytes: &'static [u8], usage: wgpu::BufferUsages) -> Option<wgpu::Buffer> {
        let pointer = NonNull::new(bytes.as_ptr().cast_mut().cast::<c_void>())?;
        if !(pointer.as_ptr() as usize).is_multiple_of(PAGE) || bytes.is_empty() {
            return None;
        }
        // whole pages: the mapping covers the last page too
        let length = bytes.len().next_multiple_of(PAGE);
        // SAFETY: the pages belong to a read-only mapping that lives as long as the process (`bytes` is 'static) and
        // that nothing writes; the GPU only reads them (vertex, index, storage and copy-source use)
        unsafe {
            let raw = device.as_hal::<Metal>()?.raw_device().newBufferWithBytesNoCopy_length_options_deallocator(pointer, length, MTLResourceOptions::StorageModeShared, None)?;
            let buffer = wgpu::hal::metal::Device::buffer_from_raw(raw, length as u64);
            Some(device.create_buffer_from_hal::<Metal>(buffer, &wgpu::BufferDescriptor { label: Some(label), size: length as u64, usage, mapped_at_creation: false }))
        }
    }
}

fn storage(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }, count: None }
}

fn texture_type(view_dimension: wgpu::TextureViewDimension) -> wgpu::BindingType {
    wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension, multisampled: false }
}

fn sampler(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None }
}

#[cfg(test)]
mod tests {
    use nades_pack::scene::{Bounds, Instances, LightmapUv, Span, UvSet};

    use super::*;

    fn translation(x: f32) -> [f32; 16] {
        glam::Mat4::from_translation(glam::Vec3::new(x, 0.0, 0.0)).to_cols_array()
    }

    /// A draw's instances become a run of slots, each with `model × instance`, its normal matrix, its streams as word
    /// offsets (absent ones marked) and its material.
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
            uv0: span(256),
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
        // a normal scaled by the inverse transpose: x halves
        assert_eq!(slots[0].normal_matrix[0], 0.5);
        assert_eq!((slots[1].lightmap, slots[1].material), (NONE, 1));
        assert_eq!([slots[1].world, slots[2].world], [translation(11.0), translation(21.0)]);
        assert_eq!(std::mem::size_of::<Slot>(), 160, "map.wgsl's Slot is 160 bytes");
        assert_eq!(std::mem::size_of::<GpuMaterial>(), 784, "map.wgsl's Material is 784 bytes");
        assert_eq!(std::mem::size_of::<FrameUniform>(), 416, "map.wgsl's Frame is 416 bytes");
        assert_eq!(std::mem::size_of::<GpuProbeVolume>(), 160, "map.wgsl's ProbeVolume is 160 bytes");
    }

    /// A texture is a copy only of an earlier one with its description and its bytes: the same bytes in another format
    /// (here sRGB) or the same description with other bytes are textures of their own.
    #[test]
    fn copies_are_textures_of_one_description_and_the_same_bytes() {
        use nades_pack::scene::{Chunk, Mip, TextureSource};
        let texture = |format, srgb, size: u32, rows, offset| Texture {
            name: String::new(),
            format,
            srgb,
            semantic: Semantic::Data,
            width: size,
            height: size,
            layers: 1,
            volume: false,
            chunk: 0,
            mips: vec![Mip { width: size, height: size, offset, bytes_per_row: 256, rows, layers: 1 }],
            source: TextureSource::ExportImage { image: 0 },
        };
        // four BC4 textures (bytes a, b, a, b) and two RGBA8 ones of the same bytes, linear and sRGB
        let scene = Scene {
            textures: vec![
                texture(TextureFormat::Bc4, false, 8, 2, 0),
                texture(TextureFormat::Bc4, false, 8, 2, 512),
                texture(TextureFormat::Bc4, false, 8, 2, 1024),
                texture(TextureFormat::Rgba8, false, 4, 4, 2048),
                texture(TextureFormat::Rgba8, true, 4, 4, 3072),
                texture(TextureFormat::Bc4, false, 8, 2, 1536),
            ],
            chunks: vec![Chunk { offset: 0, len: 4096 }],
            ..Default::default()
        };
        let mut section = vec![0u8; 4096];
        for (at, value) in [(0, 1), (512, 2), (1024, 1), (1536, 2), (2048, 3), (3072, 3)] {
            section[at..at + 512].fill(value);
        }
        // the last byte differs from texture 0's: compared to the end
        section[1024 + 511] = 9;
        let kinds = kinds(&scene.textures);
        assert_eq!(kinds, [0, 0, 0, 3, 4, 0]);
        let mut firsts: Vec<usize> = (0..kinds.len()).collect();
        std::thread::scope(|s| {
            for (i, first) in compare_textures(s, &section, &scene.chunks, &scene.textures, &kinds) {
                firsts[i] = first;
            }
        });
        assert_eq!(firsts, [0, 1, 2, 3, 4, 1]);
    }

    /// The lightmaps' baked shadows go to the GPU with level 0 only, the map's and the 3D skybox's, unless something that
    /// samples with mips uses the same texture.
    #[test]
    fn only_the_baked_shadows_lose_their_mips() {
        use nades_pack::scene::{Mip, Skybox, TextureSource};
        let mip = |size: u32| Mip { width: size, height: size, offset: 0, bytes_per_row: 256, rows: size / 4, layers: 1 };
        let texture = || Texture { name: String::new(), format: TextureFormat::Bc4, srgb: false, semantic: Semantic::Shadows, width: 16, height: 16, layers: 1, volume: false, chunk: 0, mips: vec![mip(16), mip(8), mip(4)], source: TextureSource::ExportImage { image: 0 } };
        let lightmaps = |irradiance, shadows| Some(Lightmaps { irradiance, directional: None, shadows: Some(shadows), sun_channel: Some(0) });
        let wall = Material { name: "wall".into(), shader: String::new(), shading: Shading::Generic, base_color: Some(3), base_color_factor: [1.0; 4], normal: None, occlusion: None, alpha: AlphaMode::Opaque, double_sided: false };
        // 0 the map's irradiance, 1 its shadows, 2 the skybox's shadows, 3 the skybox's irradiance and a wall's colour
        let scene = Scene {
            textures: vec![texture(), texture(), texture(), texture()],
            materials: vec![wall],
            lightmaps: lightmaps(0, 1),
            skybox: Some(Skybox { draws: Vec::new(), lightmaps: lightmaps(3, 2), scale: 16.0, origin: [0.0; 3], reference: [0.0; 3], gradient_fog: None }),
            ..Default::default()
        };
        let mips = |scene: &Scene| uploads(scene).iter().map(|t| t.mips.len()).collect::<Vec<_>>();
        assert_eq!(mips(&scene), [3, 1, 1, 3]);
        // a shadow texture a material also samples keeps its mips
        let mut shared = scene.clone();
        shared.skybox.as_mut().unwrap().lightmaps = lightmaps(0, 3);
        assert_eq!(mips(&shared), [3, 1, 3, 3]);
    }

    #[test]
    fn fog_moves_into_the_skyboxs_space() {
        let gradient = GradientFog { start: 10.0, end: 110.0, falloff: 1.5, height: true, height_start: 0.0, height_end: 100.0, vertical_exponent: 1.0, color: [0.5, 0.5, 0.5], max_opacity: 1.0 };
        let world = fog_values(Some(&gradient), None, WORLD_SPACE, 1024);
        assert!(world.gradient.iter().zip([-0.1, 1.0, 0.01, -0.01]).all(|(a, b)| (a - b).abs() < 1e-6), "{:?}", world.gradient);
        assert_eq!(world.cube_color[1], 0.0, "no cubemap fog");
        // a skybox at 1/16 sees the same fog at a sixteenth of the distance
        let sky = fog_values(Some(&gradient), None, FogSpace { distance: 1.0 / 16.0, height: 0.0 }, 1024);
        assert!((sky.gradient[2] - 16.0 * 0.01).abs() < 1e-6);
    }
}

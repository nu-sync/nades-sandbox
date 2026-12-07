//! The composite pass (`smoke.wgsl` and `smoke_multi.wgsl`): the scene's colour into the HDR target the
//! post-processing reads, with the scene's smokes raymarched over it against the scene's depth, as show-me-the-nades'
//! web view draws it (`render/composite.ts`). Also outputs reversed-Z smoke opaque-front depth (`R16Float`, hardware
//! `Max`) so post-smoke fire and tactical X-ray passes depth-order accurately against smoke walls and HE blast holes.
//!
//! Each cloud is a 32³ RGBA volume ([`nades_scene::smoke::smoke_volume`]) with its own values ([`Composite::set_clouds`]).
//! Non-overlapping clouds run on the fast single-cloud pipeline (`smoke.wgsl`). Overlapping clouds (e.g. paired Nuke
//! outside smoke walls) are clustered into connected components of up to [`MAX_CLUSTER_CLOUDS`] (4) clouds and
//! raymarched jointly in one interleaved pass (`smoke_multi.wgsl`), eliminating overlap seams and orbit draw-order
//! pops. Disjoint clusters run farthest first through up to two ping-pong targets of the frame's size.

use std::num::NonZeroU64;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use nades_scene::smoke::{CELLS, Cloud, GRID, MAX_BLASTS};

use crate::post::HDR_FORMAT;
use crate::throw::{source_to_scene, to_source_dir};
use crate::view::{INCH, View};

/// Jittered frames a still view averages before its image is final (the web view's ACCUMULATE).
pub const ACCUMULATE: u32 = 16;

/// Maximum overlapping smoke clouds raymarched jointly in one multi-cloud pass.
pub const MAX_CLUSTER_CLOUDS: usize = 4;

/// Format of the single-sample smoke opaque-front reversed-Z depth target (WebGPU-portable blendable `Max`).
pub const SMOKE_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

/// Neutral smoke tint (bit-identical to untinted smoke).
pub const TINT_NEUTRAL: [f32; 3] = [1.0, 1.0, 1.0];
/// Subtle CS2 Terrorist warm-tan smoke tint.
pub const TINT_T: [f32; 3] = [1.05, 1.00, 0.92];
/// Subtle CS2 Counter-Terrorist cool blue-grey smoke tint.
pub const TINT_CT: [f32; 3] = [0.92, 0.97, 1.05];

/// Dynamic uniform offset stride for single-cloud multi-sample smoke passes in one submission.
const SMOKE_STRIDE: u64 = 512;

/// Dynamic uniform offset stride for joint multi-cloud passes (multiple of 256 B WebGPU uniform alignment).
const MULTI_SMOKE_STRIDE: u64 = 1280;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct SmokeUniform {
    inverse_view_proj: [f32; 16],
    view_proj: [f32; 16],
    eye: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    back: [f32; 4],
    origin: [f32; 4],
    box_min: [f32; 4],
    box_max: [f32; 4],
    sun_dir: [f32; 4],
    sun_color: [f32; 4],
    sky_color: [f32; 4],
    screen: [f32; 4],
    // rgb subtle team tint multiplier ([1,1,1] neutral), w unused
    tint: [f32; 4],
    // x: blast slot count (0..=MAX_BLASTS), y: 1 when 32³ blast_mask is uploaded, zw: unused
    blast_meta: [f32; 4],
    // xyz: blast detonation position (Hammer units), w: seconds since detonation (< 0 inactive)
    blast_pos: [[f32; 4]; MAX_BLASTS],
    // x: core clear radius, y: edge feather width, z: total break duration (s), w: unused
    blast_params: [[f32; 4]; MAX_BLASTS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct CloudUniform {
    origin: [f32; 4],
    box_min: [f32; 4],
    box_max: [f32; 4],
    tint: [f32; 4],
    blast_meta: [f32; 4],
    blast_pos: [[f32; 4]; MAX_BLASTS],
    blast_params: [[f32; 4]; MAX_BLASTS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct MultiSmokeUniform {
    inverse_view_proj: [f32; 16],
    view_proj: [f32; 16],
    eye: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    back: [f32; 4],
    union_min: [f32; 4],
    union_max: [f32; 4],
    sun_dir: [f32; 4],
    sun_color: [f32; 4],
    sky_color: [f32; 4],
    screen: [f32; 4],
    clouds: [CloudUniform; MAX_CLUSTER_CLOUDS],
}

const _: () = assert!(std::mem::size_of::<SmokeUniform>().is_multiple_of(16));
const _: () = assert!(std::mem::size_of::<SmokeUniform>() <= SMOKE_STRIDE as usize);
const _: () = assert!(std::mem::size_of::<CloudUniform>().is_multiple_of(16));
const _: () = assert!(std::mem::size_of::<MultiSmokeUniform>().is_multiple_of(16));
const _: () = assert!(std::mem::size_of::<MultiSmokeUniform>() <= MULTI_SMOKE_STRIDE as usize);

/// One HE blast carving a temporary hole in a smoke cloud.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SmokeBlast {
    /// World detonation position in Hammer units.
    pub pos: [f32; 3],
    /// Seconds elapsed since this HE detonated (`< 0` while inactive).
    pub elapsed: f32,
    /// Core clearing radius in Hammer units.
    pub radius: f32,
    /// Edge transition width in Hammer units.
    pub feather: f32,
    /// Total duration (seconds) until the cavity fully seals.
    pub duration: f32,
}

/// What one frame's composite draws of the smoke.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeFrame {
    /// Seconds after detonation.
    pub seconds: f32,
    /// 1 while the cloud holds, falling to 0 as it fades.
    pub fade: f32,
    /// Jittered frames averaged into the target so far: 0 starts the picture over.
    pub accumulated: u32,
    /// Up to [`MAX_BLASTS`] HE blasts interacting with this cloud (channel `k` of the blast mask).
    pub blasts: [SmokeBlast; MAX_BLASTS],
    /// Number of valid entries in `blasts` (`0..=MAX_BLASTS`).
    pub blast_count: u32,
    /// Non-zero hash of the blast set whose 32³ wall-occlusion mask is uploaded on this cloud.
    pub mask_key: u64,
    /// Subtle RGB team tint multiplier (`[1.0, 1.0, 1.0]` neutral; see [`TINT_T`] / [`TINT_CT`]).
    pub tint: [f32; 3],
}

impl Default for SmokeFrame {
    fn default() -> Self {
        Self {
            seconds: 0.0,
            fade: 0.0,
            accumulated: 0,
            blasts: [SmokeBlast::default(); MAX_BLASTS],
            blast_count: 0,
            mask_key: 0,
            tint: TINT_NEUTRAL,
        }
    }
}

fn effective_tint(tint: [f32; 3]) -> [f32; 4] {
    if tint == [0.0, 0.0, 0.0] {
        [1.0, 1.0, 1.0, 0.0]
    } else {
        [tint[0], tint[1], tint[2], 0.0]
    }
}

/// The light the smoke is drawn in: towards the sun (Hammer units' axes), the sun's colour and the sky's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeLight {
    pub toward_sun: Vec3,
    pub sun_color: Vec3,
    pub sky_color: Vec3,
}

impl SmokeLight {
    /// The web view's light for a map: its sun (direction raised to at least 0.25 up, colour × brightness × 1.6), or
    /// its stand-in sun; and its sky's fill.
    pub fn of(sun: Option<&nades_pack::scene::Sun>) -> Self {
        let sky_color = Vec3::new(0.62, 0.68, 0.76) * 0.9;
        match sun {
            Some(s) => {
                let mut d = to_source_dir(Vec3::from_array(s.direction)).normalize();
                if d.z < 0.25 {
                    d.z = 0.25;
                    d = d.normalize();
                }
                // the pack's colour is already colour × brightness
                Self { toward_sun: d, sun_color: Vec3::from_array(s.color) * 1.6, sky_color }
            }
            None => Self { toward_sun: Vec3::new(0.45, 0.3, 0.84).normalize(), sun_color: Vec3::new(1.0, 0.95, 0.86) * 3.2, sky_color },
        }
    }
}

/// Smoke composite pipelines (single-cloud and joint multi-cloud), layouts, samplers and placeholder textures
/// shared across every resident map.
pub struct SharedSmoke {
    pipeline: wgpu::RenderPipeline,
    multi_pipeline: wgpu::RenderPipeline,
    smoke_layout: wgpu::BindGroupLayout,
    multi_smoke_layout: wgpu::BindGroupLayout,
    scene_layout: wgpu::BindGroupLayout,
    placeholder_noise: wgpu::Texture,
    placeholder_mask: wgpu::Texture,
    placeholder_volume: wgpu::Texture,
    clamped: wgpu::Sampler,
    repeated: wgpu::Sampler,
}

impl SharedSmoke {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("smoke"), source: wgpu::ShaderSource::Wgsl(include_str!("smoke.wgsl").into()) });
        let multi_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("smoke multi"), source: wgpu::ShaderSource::Wgsl(include_str!("smoke_multi.wgsl").into()) });
        let fragment = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let volume_type = wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D3, multisampled: false };
        let smoke_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("smoke"),
            entries: &[
                fragment(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: NonZeroU64::new(std::mem::size_of::<SmokeUniform>() as u64) }),
                fragment(1, volume_type),
                fragment(2, volume_type),
                fragment(3, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                fragment(4, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                fragment(5, volume_type),
            ],
        });
        let multi_smoke_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("smoke multi"),
            entries: &[
                fragment(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: NonZeroU64::new(std::mem::size_of::<MultiSmokeUniform>() as u64) }),
                fragment(1, volume_type),
                fragment(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                fragment(3, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                fragment(4, volume_type),
                fragment(5, volume_type),
                fragment(6, volume_type),
                fragment(7, volume_type),
                fragment(8, volume_type),
                fragment(9, volume_type),
                fragment(10, volume_type),
                fragment(11, volume_type),
            ],
        });
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("smoke scene"),
            entries: &[
                fragment(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                fragment(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("smoke"), bind_group_layouts: &[Some(&smoke_layout), Some(&scene_layout)], immediate_size: 0 });
        let multi_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("smoke multi"), bind_group_layouts: &[Some(&multi_smoke_layout), Some(&scene_layout)], immediate_size: 0 });
        // the running average: the new frame by the blend constant, what is there by one less it
        let average = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::OneMinusConstant, operation: wgpu::BlendOperation::Add };
        // reversed-Z smoke opaque-front depth: keep the nearest (largest) opaque-front depth across passes/samples
        let max_depth = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Max };
        let targets = [
            Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend: Some(wgpu::BlendState { color: average, alpha: average }), write_mask: wgpu::ColorWrites::ALL }),
            Some(wgpu::ColorTargetState { format: SMOKE_DEPTH_FORMAT, blend: Some(wgpu::BlendState { color: max_depth, alpha: max_depth }), write_mask: wgpu::ColorWrites::RED }),
        ];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("composite"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("fullscreen"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("composite"), compilation_options: Default::default(), targets: &targets }),
            multiview_mask: None,
            cache: None,
        });
        let multi_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("composite multi"),
            layout: Some(&multi_layout),
            vertex: wgpu::VertexState { module: &multi_shader, entry_point: Some("fullscreen"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState { module: &multi_shader, entry_point: Some("composite_multi"), compilation_options: Default::default(), targets: &targets }),
            multiview_mask: None,
            cache: None,
        });
        let placeholder_noise = volume_texture(device, "no smoke noise", 1, wgpu::TextureFormat::R8Unorm);
        let placeholder_mask = volume_texture(device, "no blast mask", 1, wgpu::TextureFormat::Rgba8Unorm);
        let placeholder_volume = volume_texture(device, "no smoke volume", 1, wgpu::TextureFormat::Rgba8Unorm);
        let clamped = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("smoke volume"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let repeated = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("smoke noise"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { pipeline, multi_pipeline, smoke_layout, multi_smoke_layout, scene_layout, placeholder_noise, placeholder_mask, placeholder_volume, clamped, repeated }
    }
}

/// One cluster of active clouds rendered in a single pass.
enum Cluster {
    /// Standalone non-overlapping cloud: runs on the fast single-cloud pipeline (`smoke.wgsl`).
    Single(usize),
    /// Overlapping cluster of 2..=[`MAX_CLUSTER_CLOUDS`] clouds: raymarched jointly (`smoke_multi.wgsl`).
    Multi(MultiCluster),
}

struct MultiCluster {
    members: Vec<usize>,
    union_min: Vec3,
    union_max: Vec3,
    /// `(slot.key, slot.mask.is_some())` per member, used to reuse bind groups across frames with zero allocations.
    signature: Vec<(u64, bool)>,
    uniform: wgpu::Buffer,
    group: wgpu::BindGroup,
}

pub struct Composite {
    shared: Arc<SharedSmoke>,
    uniform: wgpu::Buffer,
    volume: wgpu::Texture,
    noise: Option<wgpu::Texture>,
    group: wgpu::BindGroup,
    pub light: SmokeLight,
    /// The clouds shown.
    slots: Vec<Slot>,
    /// Active clusters derived from `slots`' overlapping AABBs.
    clusters: Vec<Cluster>,
    /// Recycled uniform buffers for multi-cloud clusters to avoid per-frame allocations.
    multi_pool: Vec<wgpu::Buffer>,
}

/// One cloud on the GPU.
struct Slot {
    key: u64,
    uniform: wgpu::Buffer,
    volume: wgpu::Texture,
    /// Lazily allocated 32³ RGBA8 per-blast wall-occlusion mask; None binds `placeholder_mask`.
    mask: Option<wgpu::Texture>,
    mask_key: u64,
    group: wgpu::BindGroup,
    cloud: (Vec3, Vec3, Vec3),
    frame: Option<SmokeFrame>,
}

/// The targets the clouds' passes go through before the last, for one frame's targets: each a colour target and its
/// bind group with that frame's depth. They belong to the frame's targets ([`crate::map::Targets`]) and go with them, so
/// a pass never reads another frame size's or another visit's depth, and a map kept on the GPU holds none. Made on the
/// first frame that shows two disjoint clusters (one) or three (two); Metal commits a target's pages when first written.
#[derive(Default)]
pub struct Pong {
    views: Vec<wgpu::TextureView>,
    groups: Vec<wgpu::BindGroup>,
}

/// A cloud's grid corner and box, in Hammer units.
fn placement(cloud: &Cloud) -> (Vec3, Vec3, Vec3) {
    let (lo, hi) = cloud.bounding_box();
    let f = |v: glam::DVec3| Vec3::new(v.x as f32, v.y as f32, v.z as f32);
    (f(cloud.origin), f(lo), f(hi))
}

fn boxes_overlap(a_min: Vec3, a_max: Vec3, b_min: Vec3, b_max: Vec3) -> bool {
    a_min.x <= b_max.x && b_min.x <= a_max.x && a_min.y <= b_max.y && b_min.y <= a_max.y && a_min.z <= b_max.z && b_min.z <= a_max.z
}

/// Clusters world AABBs into connected components of overlapping boxes, splitting any component larger than
/// [`MAX_CLUSTER_CLOUDS`] into spatially compact chunks of at most [`MAX_CLUSTER_CLOUDS`].
fn cluster_boxes(boxes: &[(Vec3, Vec3)]) -> Vec<Vec<usize>> {
    let n = boxes.len();
    let mut visited = vec![false; n];
    let mut clusters = Vec::new();
    for start in 0..n {
        if visited[start] {
            continue;
        }
        let mut comp = Vec::new();
        let mut stack = vec![start];
        visited[start] = true;
        while let Some(i) = stack.pop() {
            comp.push(i);
            let (a_min, a_max) = boxes[i];
            for j in 0..n {
                if !visited[j] && boxes_overlap(a_min, a_max, boxes[j].0, boxes[j].1) {
                    visited[j] = true;
                    stack.push(j);
                }
            }
        }
        comp.sort_unstable();
        if comp.len() <= MAX_CLUSTER_CLOUDS {
            clusters.push(comp);
        } else {
            // Split oversized overlapping components into spatially tight groups of <= MAX_CLUSTER_CLOUDS.
            let mut rem = comp;
            while rem.len() > MAX_CLUSTER_CLOUDS {
                let centroid = rem.iter().fold(Vec3::ZERO, |acc, &idx| acc + (boxes[idx].0 + boxes[idx].1) * 0.5) / rem.len() as f32;
                let seed_pos = rem
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| {
                        let da = ((boxes[**a].0 + boxes[**a].1) * 0.5).distance_squared(centroid);
                        let db = ((boxes[**b].0 + boxes[**b].1) * 0.5).distance_squared(centroid);
                        da.total_cmp(&db)
                    })
                    .map(|(p, _)| p)
                    .unwrap_or(0);
                let seed = rem.swap_remove(seed_pos);
                let seed_c = (boxes[seed].0 + boxes[seed].1) * 0.5;
                rem.sort_by(|&a, &b| {
                    let da = ((boxes[a].0 + boxes[a].1) * 0.5).distance_squared(seed_c);
                    let db = ((boxes[b].0 + boxes[b].1) * 0.5).distance_squared(seed_c);
                    da.total_cmp(&db)
                });
                let mut group = Vec::with_capacity(MAX_CLUSTER_CLOUDS);
                group.push(seed);
                group.extend(rem.drain(..MAX_CLUSTER_CLOUDS - 1));
                group.sort_unstable();
                clusters.push(group);
            }
            if !rem.is_empty() {
                rem.sort_unstable();
                clusters.push(rem);
            }
        }
    }
    clusters
}

fn volume_texture(device: &wgpu::Device, label: &str, size: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// The smoke's noise (a cube of `texels`, one channel each: 128³ for the game's) on the GPU.
pub fn noise_texture(device: &wgpu::Device, queue: &wgpu::Queue, texels: &[u8]) -> wgpu::Texture {
    let size = (texels.len() as f64).cbrt().round() as u32;
    let noise = volume_texture(device, "smoke noise", size, wgpu::TextureFormat::R8Unorm);
    queue.write_texture(
        noise.as_image_copy(),
        texels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size), rows_per_image: Some(size) },
        wgpu::Extent3d { width: size, height: size, depth_or_array_layers: size },
    );
    noise
}

impl Composite {
    pub fn new(device: &wgpu::Device, light: SmokeLight) -> Self {
        Self::with_shared(device, light, Arc::new(SharedSmoke::new(device)))
    }

    pub fn with_shared(device: &wgpu::Device, light: SmokeLight, shared: Arc<SharedSmoke>) -> Self {
        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("smoke"), size: SMOKE_STRIDE, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let volume = volume_texture(device, "smoke volume", GRID as u32, wgpu::TextureFormat::Rgba8Unorm);
        let group = Self::bind(device, &shared.smoke_layout, &uniform, &volume, &shared.placeholder_noise, &shared.placeholder_mask, &shared.clamped, &shared.repeated);
        Self { shared, uniform, volume, noise: None, group, light, slots: Vec::new(), clusters: Vec::new(), multi_pool: Vec::new() }
    }

    pub fn shared(&self) -> Arc<SharedSmoke> {
        self.shared.clone()
    }

    /// Shows these clouds, each `(key, cloud, volume, frame)`: a key seen before keeps its volume on the GPU.
    pub fn set_clouds(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, clouds: &[(u64, &Cloud, &[u8], Option<SmokeFrame>)]) {
        let mut old: Vec<Slot> = std::mem::take(&mut self.slots);
        for &(key, cloud, volume, frame) in clouds.iter().filter(|(_, _, v, _)| v.len() == CELLS * 4) {
            let slot = match old.iter().position(|s| s.key == key) {
                Some(i) => old.swap_remove(i),
                None => {
                    // a slot of a cloud gone is filled again, else a new one is made
                    let mut slot = old.pop().unwrap_or_else(|| {
                        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("smoke"), size: SMOKE_STRIDE * u64::from(ACCUMULATE), usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                        let volume = volume_texture(device, "smoke volume", GRID as u32, wgpu::TextureFormat::Rgba8Unorm);
                        let noise = self.noise.clone().unwrap_or_else(|| self.shared.placeholder_noise.clone());
                        let group = Self::bind(device, &self.shared.smoke_layout, &uniform, &volume, &noise, &self.shared.placeholder_mask, &self.shared.clamped, &self.shared.repeated);
                        Slot { key, uniform, volume, mask: None, mask_key: 0, group, cloud: placement(cloud), frame }
                    });
                    queue.write_texture(
                        slot.volume.as_image_copy(),
                        volume,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(GRID as u32 * 4), rows_per_image: Some(GRID as u32) },
                        wgpu::Extent3d { width: GRID as u32, height: GRID as u32, depth_or_array_layers: GRID as u32 },
                    );
                    slot.key = key;
                    slot.mask_key = 0;
                    slot
                }
            };
            self.slots.push(Slot { cloud: placement(cloud), frame, ..slot });
        }
        self.rebuild_clusters(device, false);
    }

    /// Rebuilds active clusters from `self.slots`, reusing existing multi-cloud buffers and bind groups when unchanged.
    fn rebuild_clusters(&mut self, device: &wgpu::Device, force_rebind: bool) {
        let old_clusters = std::mem::take(&mut self.clusters);
        let mut old_multi: Vec<MultiCluster> = Vec::new();
        for c in old_clusters {
            if let Cluster::Multi(mc) = c {
                old_multi.push(mc);
            }
        }
        let active: Vec<usize> = self.slots.iter().enumerate().filter_map(|(i, s)| s.frame.is_some().then_some(i)).collect();
        if active.is_empty() {
            for mc in old_multi {
                self.multi_pool.push(mc.uniform);
            }
            return;
        }
        let boxes: Vec<(Vec3, Vec3)> = active.iter().map(|&i| (self.slots[i].cloud.1, self.slots[i].cloud.2)).collect();
        let grouped = cluster_boxes(&boxes);
        let noise = self.noise.as_ref().unwrap_or(&self.shared.placeholder_noise);
        for group in grouped {
            if group.len() == 1 {
                self.clusters.push(Cluster::Single(active[group[0]]));
                continue;
            }
            let members: Vec<usize> = group.into_iter().map(|g| active[g]).collect();
            let (mut u_min, mut u_max) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            let mut signature = Vec::with_capacity(members.len());
            for &idx in &members {
                let s = &self.slots[idx];
                u_min = u_min.min(s.cloud.1);
                u_max = u_max.max(s.cloud.2);
                signature.push((s.key, s.mask.is_some()));
            }
            let reused = if !force_rebind {
                old_multi.iter().position(|mc| mc.signature == signature).map(|pos| old_multi.swap_remove(pos))
            } else {
                None
            };
            if let Some(mut mc) = reused {
                mc.members = members;
                mc.union_min = u_min;
                mc.union_max = u_max;
                self.clusters.push(Cluster::Multi(mc));
            } else {
                let uniform = old_multi
                    .pop()
                    .map(|mc| mc.uniform)
                    .or_else(|| self.multi_pool.pop())
                    .unwrap_or_else(|| {
                        device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("smoke multi"),
                            size: MULTI_SMOKE_STRIDE * u64::from(ACCUMULATE),
                            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        })
                    });
                let vols: [&wgpu::Texture; MAX_CLUSTER_CLOUDS] = std::array::from_fn(|k| {
                    members.get(k).map_or(&self.shared.placeholder_volume, |&idx| &self.slots[idx].volume)
                });
                let masks: [&wgpu::Texture; MAX_CLUSTER_CLOUDS] = std::array::from_fn(|k| {
                    members
                        .get(k)
                        .and_then(|&idx| self.slots[idx].mask.as_ref())
                        .unwrap_or(&self.shared.placeholder_mask)
                });
                let group = Self::bind_multi(device, &self.shared.multi_smoke_layout, &uniform, noise, &self.shared.clamped, &self.shared.repeated, vols, masks);
                self.clusters.push(Cluster::Multi(MultiCluster { members, union_min: u_min, union_max: u_max, signature, uniform, group }));
            }
        }
        for mc in old_multi {
            self.multi_pool.push(mc.uniform);
        }
    }

    /// Whether cloud `key` already holds the 32³ wall-occlusion mask for `mask_key` on the GPU.
    pub fn has_mask(&self, key: u64, mask_key: u64) -> bool {
        mask_key != 0 && self.slots.iter().any(|s| s.key == key && s.mask.is_some() && s.mask_key == mask_key)
    }

    /// Uploads a 32³ RGBA8 wall-occlusion mask for cloud `key` under `mask_key`, allocating the 3D texture lazily.
    pub fn set_cloud_mask(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: u64, mask_key: u64, mask_bytes: &[u8]) {
        if mask_bytes.len() != CELLS * 4 {
            return;
        }
        let Some(slot) = self.slots.iter_mut().find(|s| s.key == key) else {
            return;
        };
        let created = slot.mask.is_none();
        let mask_tex = slot.mask.get_or_insert_with(|| volume_texture(device, "smoke blast mask", GRID as u32, wgpu::TextureFormat::Rgba8Unorm));
        queue.write_texture(
            mask_tex.as_image_copy(),
            mask_bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(GRID as u32 * 4), rows_per_image: Some(GRID as u32) },
            wgpu::Extent3d { width: GRID as u32, height: GRID as u32, depth_or_array_layers: GRID as u32 },
        );
        if created {
            let noise = self.noise.as_ref().unwrap_or(&self.shared.placeholder_noise);
            slot.group = Self::bind(device, &self.shared.smoke_layout, &slot.uniform, &slot.volume, noise, mask_tex, &self.shared.clamped, &self.shared.repeated);
        }
        slot.mask_key = mask_key;
        if created {
            self.rebuild_clusters(device, false);
        }
    }

    /// Makes the shown clouds' next pass their `accumulated`-th jittered sample of the same moment.
    pub fn set_sample(&mut self, accumulated: u32) {
        for frame in self.slots.iter_mut().filter_map(|s| s.frame.as_mut()) {
            frame.accumulated = accumulated;
        }
    }

    /// Whether a cloud shows this frame.
    pub fn any(&self) -> bool {
        !self.clusters.is_empty()
    }

    /// How many targets the shown clusters' passes go through before the last: one for two disjoint clusters, two for more.
    fn between(&self) -> usize {
        self.clusters.len().saturating_sub(1).min(2)
    }

    /// Adds to `pong` the targets the shown clusters' passes go through that it lacks, for frames of `size` over `depth`.
    pub fn ready_targets(&self, device: &wgpu::Device, size: (u32, u32), depth: &wgpu::TextureView, pong: &mut Pong) {
        for label in ["smoke pass a", "smoke pass b"].into_iter().take(self.between()).skip(pong.views.len()) {
            let view = device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: HDR_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            pong.groups.push(self.scene_group(device, &view, depth));
            pong.views.push(view);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, uniform: &wgpu::Buffer, volume: &wgpu::Texture, noise: &wgpu::Texture, mask: &wgpu::Texture, clamped: &wgpu::Sampler, repeated: &wgpu::Sampler) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("smoke"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: uniform, offset: 0, size: NonZeroU64::new(std::mem::size_of::<SmokeUniform>() as u64) }) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&volume.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&noise.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(clamped) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(repeated) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&mask.create_view(&Default::default())) },
            ],
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_multi(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        uniform: &wgpu::Buffer,
        noise: &wgpu::Texture,
        clamped: &wgpu::Sampler,
        repeated: &wgpu::Sampler,
        vols: [&wgpu::Texture; MAX_CLUSTER_CLOUDS],
        masks: [&wgpu::Texture; MAX_CLUSTER_CLOUDS],
    ) -> wgpu::BindGroup {
        let vol_views = vols.map(|t| t.create_view(&Default::default()));
        let mask_views = masks.map(|t| t.create_view(&Default::default()));
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("smoke multi"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: uniform, offset: 0, size: NonZeroU64::new(std::mem::size_of::<MultiSmokeUniform>() as u64) }) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&noise.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(clamped) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(repeated) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&vol_views[0]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&vol_views[1]) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&vol_views[2]) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&vol_views[3]) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&mask_views[0]) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(&mask_views[1]) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&mask_views[2]) },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(&mask_views[3]) },
            ],
        })
    }

    /// The per-size bind group: the scene's colour and depth.
    pub fn scene_group(&self, device: &wgpu::Device, color: &wgpu::TextureView, depth: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("smoke scene"),
            layout: &self.shared.scene_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(color) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth) }],
        })
    }

    /// Whether the smoke's noise is on the GPU.
    pub fn has_noise(&self) -> bool {
        self.noise.is_some()
    }

    /// Raymarches the smoke through `noise` ([`noise_texture`], made once and shared by every map's composite).
    pub fn set_noise(&mut self, device: &wgpu::Device, noise: &wgpu::Texture) {
        self.group = Self::bind(device, &self.shared.smoke_layout, &self.uniform, &self.volume, noise, &self.shared.placeholder_mask, &self.shared.clamped, &self.shared.repeated);
        for slot in &mut self.slots {
            let mask = slot.mask.as_ref().unwrap_or(&self.shared.placeholder_mask);
            slot.group = Self::bind(device, &self.shared.smoke_layout, &slot.uniform, &slot.volume, noise, mask, &self.shared.clamped, &self.shared.repeated);
        }
        self.noise = Some(noise.clone());
        self.rebuild_clusters(device, true);
    }

    /// Writes this frame's values: each cloud's own, from `view` into frames of `size`.
    pub fn prepare(&self, queue: &wgpu::Queue, view: &View, size: (u32, u32)) {
        self.prepare_samples(queue, view, size, 1);
    }

    /// Writes `samples` consecutive jittered sample uniforms (1..=ACCUMULATE) per active cluster in one upload each,
    /// allowing every sample to run in a single command encoder and single queue submission.
    pub fn prepare_samples(&self, queue: &wgpu::Queue, view: &View, size: (u32, u32), samples: u32) {
        let count = samples.clamp(1, ACCUMULATE) as usize;
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let view_proj_mat = view.view_proj(aspect) * source_to_scene();
        let view_proj = view_proj_mat.to_cols_array();
        let inv_view_proj = view_proj_mat.inverse().to_cols_array();
        let axis = |v: Vec3| {
            let d = to_source_dir(view.rotation * v);
            [d.x, d.y, d.z, 0.0]
        };
        let (right, up, back) = (axis(Vec3::X), axis(Vec3::Y), axis(Vec3::Z));
        let eye = to_source_dir(view.eye) / INCH;
        let l = &self.light;

        let pack_blasts = |f: SmokeFrame| {
            let b_count = f.blast_count.min(MAX_BLASTS as u32);
            let mut blast_pos = [[0.0f32; 4]; MAX_BLASTS];
            let mut blast_params = [[0.0f32; 4]; MAX_BLASTS];
            for i in 0..b_count as usize {
                let b = f.blasts[i];
                blast_pos[i] = [b.pos[0], b.pos[1], b.pos[2], b.elapsed];
                blast_params[i] = [b.radius, b.feather, b.duration, 0.0];
            }
            (b_count, blast_pos, blast_params)
        };

        let base = |cloud: Option<(Vec3, Vec3, Vec3)>, frame: Option<SmokeFrame>, has_mask: bool, extra_accum: u32| {
            let (origin, lo, hi) = cloud.unwrap_or((Vec3::ZERO, Vec3::ZERO, Vec3::ZERO));
            let on = frame.is_some() && cloud.is_some() && self.noise.is_some();
            let f = frame.unwrap_or_default();
            let (b_count, blast_pos, blast_params) = pack_blasts(f);
            SmokeUniform {
                inverse_view_proj: inv_view_proj,
                view_proj,
                eye: [eye.x, eye.y, eye.z, if on { 1.0 } else { 0.0 }],
                right,
                up,
                back,
                origin: [origin.x, origin.y, origin.z, GRID as f32 * 20.0],
                box_min: [lo.x, lo.y, lo.z, f.seconds],
                box_max: [hi.x, hi.y, hi.z, f.fade],
                sun_dir: [l.toward_sun.x, l.toward_sun.y, l.toward_sun.z, (f.accumulated + extra_accum) as f32],
                sun_color: [l.sun_color.x, l.sun_color.y, l.sun_color.z, 0.0],
                sky_color: [l.sky_color.x, l.sky_color.y, l.sky_color.z, 0.0],
                screen: [size.0 as f32, size.1 as f32, 0.0, 0.0],
                tint: effective_tint(f.tint),
                blast_meta: [b_count as f32, if has_mask { 1.0 } else { 0.0 }, 0.0, 0.0],
                blast_pos,
                blast_params,
            }
        };

        if !self.any() {
            let u = base(None, None, false, 0);
            queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
            return;
        }

        let mut single_staging = [0u8; SMOKE_STRIDE as usize * ACCUMULATE as usize];
        let u_size = std::mem::size_of::<SmokeUniform>();
        let mut multi_staging = Vec::new();
        let multi_size = std::mem::size_of::<MultiSmokeUniform>();

        for cluster in &self.clusters {
            match cluster {
                Cluster::Single(idx) => {
                    let slot = &self.slots[*idx];
                    let has_mask = slot.mask.is_some() && slot.frame.is_some_and(|f| f.mask_key != 0 && f.mask_key == slot.mask_key);
                    for k in 0..count {
                        let u = base(Some(slot.cloud), slot.frame, has_mask, k as u32);
                        let at = k * SMOKE_STRIDE as usize;
                        single_staging[at..at + u_size].copy_from_slice(bytemuck::bytes_of(&u));
                    }
                    queue.write_buffer(&slot.uniform, 0, &single_staging[..count * SMOKE_STRIDE as usize]);
                }
                Cluster::Multi(mc) => {
                    let total_bytes = count * MULTI_SMOKE_STRIDE as usize;
                    if multi_staging.len() < total_bytes {
                        multi_staging.resize(total_bytes, 0);
                    }
                    let base_accum = self.slots[mc.members[0]].frame.map_or(0, |f| f.accumulated);
                    let active_count = if self.noise.is_some() { mc.members.len().min(MAX_CLUSTER_CLOUDS) as f32 } else { 0.0 };
                    let mut clouds = [CloudUniform::default(); MAX_CLUSTER_CLOUDS];
                    for (ci, &idx) in mc.members.iter().take(MAX_CLUSTER_CLOUDS).enumerate() {
                        let slot = &self.slots[idx];
                        let (origin, lo, hi) = slot.cloud;
                        let f = slot.frame.unwrap_or_default();
                        let has_mask = slot.mask.is_some() && f.mask_key != 0 && f.mask_key == slot.mask_key;
                        let (b_count, blast_pos, blast_params) = pack_blasts(f);
                        clouds[ci] = CloudUniform {
                            origin: [origin.x, origin.y, origin.z, GRID as f32 * 20.0],
                            box_min: [lo.x, lo.y, lo.z, f.seconds],
                            box_max: [hi.x, hi.y, hi.z, f.fade],
                            tint: effective_tint(f.tint),
                            blast_meta: [b_count as f32, if has_mask { 1.0 } else { 0.0 }, 0.0, 0.0],
                            blast_pos,
                            blast_params,
                        };
                    }
                    for k in 0..count {
                        let u = MultiSmokeUniform {
                            inverse_view_proj: inv_view_proj,
                            view_proj,
                            eye: [eye.x, eye.y, eye.z, active_count],
                            right,
                            up,
                            back,
                            union_min: [mc.union_min.x, mc.union_min.y, mc.union_min.z, 0.0],
                            union_max: [mc.union_max.x, mc.union_max.y, mc.union_max.z, 0.0],
                            sun_dir: [l.toward_sun.x, l.toward_sun.y, l.toward_sun.z, (base_accum + k as u32) as f32],
                            sun_color: [l.sun_color.x, l.sun_color.y, l.sun_color.z, 0.0],
                            sky_color: [l.sky_color.x, l.sky_color.y, l.sky_color.z, 0.0],
                            screen: [size.0 as f32, size.1 as f32, 0.0, 0.0],
                            clouds,
                        };
                        let at = k * MULTI_SMOKE_STRIDE as usize;
                        multi_staging[at..at + multi_size].copy_from_slice(bytemuck::bytes_of(&u));
                    }
                    queue.write_buffer(&mc.uniform, 0, &multi_staging[..total_bytes]);
                }
            }
        }
    }

    /// Screen-space bounding scissor covering all active clouds' AABBs, or None when any corner is near/behind the
    /// camera so the pass conservatively shades the whole frame.
    fn scissor(&self, view: &View, size: (u32, u32)) -> Option<[u32; 4]> {
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let vp = view.view_proj(aspect) * source_to_scene();
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for slot in self.slots.iter().filter(|s| s.frame.is_some()) {
            let (_, lo, hi) = slot.cloud;
            for ix in 0..2 {
                let x = if ix == 0 { lo.x } else { hi.x };
                for iy in 0..2 {
                    let y = if iy == 0 { lo.y } else { hi.y };
                    for iz in 0..2 {
                        let z = if iz == 0 { lo.z } else { hi.z };
                        let clip = vp * glam::Vec4::new(x, y, z, 1.0);
                        if clip.w <= 0.01 {
                            return None;
                        }
                        let ndc = clip.truncate() / clip.w;
                        let px = (ndc.x * 0.5 + 0.5) * size.0 as f32;
                        let py = (0.5 - ndc.y * 0.5) * size.1 as f32;
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                    }
                }
            }
        }
        let x0 = (min_x.floor() as i32 - 2).clamp(0, size.0 as i32) as u32;
        let y0 = (min_y.floor() as i32 - 2).clamp(0, size.1 as i32) as u32;
        let x1 = (max_x.ceil() as i32 + 2).clamp(0, size.0 as i32) as u32;
        let y1 = (max_y.ceil() as i32 + 2).clamp(0, size.1 as i32) as u32;
        Some([x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)])
    }

    /// The pass: `scene` (colour and depth) into `target` and `smoke_depth`, averaged in by `1 / (accumulated + 1)`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        smoke_depth: &wgpu::TextureView,
        scene: &wgpu::BindGroup,
        pong: &Pong,
        accumulated: u32,
        view: &View,
    ) {
        self.encode_sample(encoder, target, smoke_depth, scene, pong, accumulated, 0, view, (0, 0));
    }

    /// Encodes sample `sample_index` (prepared by [`Composite::prepare_samples`]) into `target` (weight
    /// `1 / (accumulated + 1)`) and updates `smoke_depth` via hardware `Max`. When `accumulated > 0` and `size.0 > 0`,
    /// scissor-clips the final pass to the clouds' screen AABB.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_sample(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        smoke_depth: &wgpu::TextureView,
        scene: &wgpu::BindGroup,
        pong: &Pong,
        accumulated: u32,
        sample_index: u32,
        view: &View,
        size: (u32, u32),
    ) {
        if self.clusters.is_empty() || pong.views.len() < self.between() {
            return self.pass(encoder, target, smoke_depth, &self.shared.pipeline, &self.group, 0, scene, accumulated, true, accumulated == 0, None);
        }
        let sample = sample_index.min(ACCUMULATE - 1) as u64;
        let single_offset = (sample * SMOKE_STRIDE) as u32;
        let multi_offset = (sample * MULTI_SMOKE_STRIDE) as u32;
        let scissor = (accumulated > 0 && size.0 > 0 && size.1 > 0).then(|| self.scissor(view, size)).flatten();
        if let Some([_, _, w, h]) = scissor
            && (w == 0 || h == 0)
        {
            return;
        }
        let eye = to_source_dir(view.eye) / INCH;
        let cluster_dist = |c: &Cluster| -> f32 {
            match c {
                Cluster::Single(idx) => {
                    let (_, lo, hi) = self.slots[*idx].cloud;
                    ((lo + hi) * 0.5).distance(eye)
                }
                Cluster::Multi(mc) => ((mc.union_min + mc.union_max) * 0.5).distance(eye),
            }
        };
        let mut order: Vec<usize> = (0..self.clusters.len()).collect();
        order.sort_by(|&a, &b| cluster_dist(&self.clusters[b]).total_cmp(&cluster_dist(&self.clusters[a])));
        let (&nearest_idx, farther) = order.split_last().expect("a cluster shown");
        let mut from = scene;
        for (i, &ci) in farther.iter().enumerate() {
            let (pipe, group, offset) = match &self.clusters[ci] {
                Cluster::Single(idx) => (&self.shared.pipeline, &self.slots[*idx].group, single_offset),
                Cluster::Multi(mc) => (&self.shared.multi_pipeline, &mc.group, multi_offset),
            };
            let clear_depth = accumulated == 0 && i == 0;
            self.pass(encoder, &pong.views[i % 2], smoke_depth, pipe, group, offset, from, accumulated, false, clear_depth, None);
            from = &pong.groups[i % 2];
        }
        let (pipe, group, offset) = match &self.clusters[nearest_idx] {
            Cluster::Single(idx) => (&self.shared.pipeline, &self.slots[*idx].group, single_offset),
            Cluster::Multi(mc) => (&self.shared.multi_pipeline, &mc.group, multi_offset),
        };
        let clear_depth = accumulated == 0 && farther.is_empty();
        self.pass(encoder, target, smoke_depth, pipe, group, offset, from, accumulated, true, clear_depth, scissor);
    }

    /// One composite pass: `scene` through `smoke`'s cloud(s) into `target` (averaged when `average`, else written)
    /// and `smoke_depth` (cleared when `clear_depth`, else max-blended).
    #[allow(clippy::too_many_arguments)]
    fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        smoke_depth: &wgpu::TextureView,
        pipeline: &wgpu::RenderPipeline,
        smoke: &wgpu::BindGroup,
        offset: u32,
        scene: &wgpu::BindGroup,
        accumulated: u32,
        average: bool,
        clear_depth: bool,
        scissor: Option<[u32; 4]>,
    ) {
        let accumulated = if average { accumulated } else { 0 };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("composite"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: if accumulated == 0 { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: smoke_depth,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: if clear_depth { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store },
                }),
            ],
            ..Default::default()
        });
        if let Some([x, y, w, h]) = scissor {
            pass.set_scissor_rect(x, y, w, h);
        }
        let weight = 1.0 / (f64::from(accumulated) + 1.0);
        pass.set_blend_constant(wgpu::Color { r: weight, g: weight, b: weight, a: weight });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, smoke, &[offset]);
        pass.set_bind_group(1, scene, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_sizes_fit_dynamic_strides_and_16_byte_alignment() {
        assert_eq!(std::mem::size_of::<SmokeUniform>(), 464);
        assert_eq!(std::mem::size_of::<CloudUniform>(), 208);
        assert_eq!(std::mem::size_of::<MultiSmokeUniform>(), 1120);
        assert!(std::mem::size_of::<SmokeUniform>() <= SMOKE_STRIDE as usize);
        assert!(std::mem::size_of::<MultiSmokeUniform>() <= MULTI_SMOKE_STRIDE as usize);
        assert_eq!(SmokeFrame::default().tint, TINT_NEUTRAL);
    }

    #[test]
    fn disjoint_clouds_stay_single_and_overlapping_clouds_cluster() {
        let b = |cx: f32| (Vec3::new(cx - 100.0, -100.0, 0.0), Vec3::new(cx + 100.0, 100.0, 150.0));
        // Two disjoint clouds -> two singleton clusters
        let disjoint = cluster_boxes(&[b(0.0), b(400.0)]);
        assert_eq!(disjoint, vec![vec![0], vec![1]]);

        // Three-cloud chain (0 overlaps 1, 1 overlaps 2) + one disjoint (3) -> [0,1,2] and [3]
        let chained = cluster_boxes(&[b(0.0), b(150.0), b(300.0), b(900.0)]);
        assert_eq!(chained, vec![vec![0, 1, 2], vec![3]]);

        // Six overlapping clouds -> split into groups of <= 4 covering every cloud exactly once
        let six = cluster_boxes(&[b(0.0), b(60.0), b(120.0), b(180.0), b(240.0), b(300.0)]);
        assert!(six.len() == 2 && six.iter().all(|g| !g.is_empty() && g.len() <= MAX_CLUSTER_CLOUDS));
        let mut flat: Vec<usize> = six.into_iter().flatten().collect();
        flat.sort_unstable();
        assert_eq!(flat, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn multi_cloud_clustering_and_encoding_run_cleanly_on_gpu() {
        let Ok(gpu) = crate::Gpu::new(crate::instance(), None) else {
            return;
        };
        let mut comp = Composite::new(&gpu.device, SmokeLight::of(None));
        // Realistic mid-range Worley-Perlin noise texel (~20/255 * 4.83 ≈ 0.38)
        let noise = noise_texture(&gpu.device, &gpu.queue, &vec![20u8; 8 * 8 * 8]);
        comp.set_noise(&gpu.device, &noise);

        let cloud_a = Cloud {
            origin: glam::DVec3::new(0.0, 0.0, 0.0),
            solid: vec![0u8; CELLS],
            arrival: vec![0u8; CELLS],
            count: 100,
            bounds: ([4, 4, 4], [18, 18, 12]),
            hold_seconds: 15.0,
        };
        let cloud_b = Cloud {
            origin: glam::DVec3::new(180.0, 0.0, 0.0),
            solid: vec![0u8; CELLS],
            arrival: vec![0u8; CELLS],
            count: 100,
            bounds: ([4, 4, 4], [18, 18, 12]),
            hold_seconds: 15.0,
        };
        // Volume RGBA: [density=255, arrival=0 (arrived at t=0), ambient_probe=200, sun_probe=200]
        let vol: Vec<u8> = [255u8, 0, 200, 200].into_iter().cycle().take(CELLS * 4).collect();
        let fa = SmokeFrame { seconds: 5.0, fade: 1.0, tint: TINT_T, ..Default::default() };
        let fb = SmokeFrame { seconds: 5.0, fade: 1.0, tint: TINT_CT, ..Default::default() };

        // Standalone cloud stays on fast Cluster::Single path
        comp.set_clouds(&gpu.device, &gpu.queue, &[(1, &cloud_a, &vol, Some(fa))]);
        assert_eq!(comp.clusters.len(), 1);
        assert!(matches!(comp.clusters[0], Cluster::Single(_)));
        assert_eq!(comp.between(), 0);

        // Two overlapping clouds merge into 1 Cluster::Multi (0 pong targets needed!)
        comp.set_clouds(&gpu.device, &gpu.queue, &[(1, &cloud_a, &vol, Some(fa)), (2, &cloud_b, &vol, Some(fb))]);
        assert_eq!(comp.clusters.len(), 1);
        assert!(matches!(comp.clusters[0], Cluster::Multi(_)));
        assert_eq!(comp.between(), 0);

        // Execute an actual render pass into HDR + SMOKE_DEPTH_FORMAT targets and verify smoke_depth > 0
        let size = (64, 64);
        let mk = |label, format, usage| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let scene_col = mk("scene col", HDR_FORMAT, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default());
        let scene_dep = mk("scene dep", wgpu::TextureFormat::R32Float, wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let hdr_tex = mk("hdr", HDR_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
        let hdr = hdr_tex.create_view(&Default::default());
        let smoke_dep_tex = mk("smoke dep", SMOKE_DEPTH_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
        let smoke_dep = smoke_dep_tex.create_view(&Default::default());
        let scene_group = comp.scene_group(&gpu.device, &scene_col, &scene_dep);
        let mut pong = Pong::default();
        comp.ready_targets(&gpu.device, size, &scene_dep, &mut pong);

        // Camera looking directly at the overlapping cloud pair centered near (260, 220, 160)
        let view = View::from_cs([-260.0, 220.0, 160.0], 0.0, 0.0, 74.0);
        let bytes_per_row = 256u32; // >= 64 * 2, aligned to 256
        let read_center_depth = |comp: &Composite| -> u16 {
            comp.prepare_samples(&gpu.queue, &view, size, 2);
            let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("smoke depth readback"),
                size: u64::from(bytes_per_row * size.1),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            comp.encode_sample(&mut encoder, &hdr, &smoke_dep, &scene_group, &pong, 0, 0, &view, size);
            comp.encode_sample(&mut encoder, &hdr, &smoke_dep, &scene_group, &pong, 1, 1, &view, size);
            encoder.copy_texture_to_buffer(
                smoke_dep_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(size.1) },
                },
                wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            );
            gpu.queue.submit([encoder.finish()]);
            let slice = readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            gpu.wait_idle();
            let data = slice.get_mapped_range().expect("mapped smoke depth");
            let center_off = (32 * bytes_per_row + 32 * 2) as usize;
            let bits = u16::from_le_bytes([data[center_off], data[center_off + 1]]);
            drop(data);
            readback.unmap();
            bits
        };

        let solid_depth = read_center_depth(&comp);
        assert!(solid_depth > 0, "center pixel inside overlapping smoke cluster must record non-zero reversed-Z smoke_depth (got {solid_depth})");

        // An HE blast carving clean through the overlapping smoke pair must leave smoke_depth == 0 in the open hole
        let mut blasts = [SmokeBlast::default(); MAX_BLASTS];
        blasts[0] = SmokeBlast { pos: [300.0, 220.0, 160.0], elapsed: 0.25, radius: 360.0, feather: 48.0, duration: 4.8 };
        let fa_blast = SmokeFrame { blasts, blast_count: 1, ..fa };
        let fb_blast = SmokeFrame { blasts, blast_count: 1, ..fb };
        comp.set_clouds(&gpu.device, &gpu.queue, &[(1, &cloud_a, &vol, Some(fa_blast)), (2, &cloud_b, &vol, Some(fb_blast))]);
        let carved_depth = read_center_depth(&comp);
        assert_eq!(carved_depth, 0, "HE blast hole through overlapping clouds must clear smoke_depth to 0 so fire behind stays visible");

        // A front-only HE blast pushes smoke_depth farther back (smaller reversed-Z) to the intact back cloud wall
        blasts[0] = SmokeBlast { pos: [140.0, 220.0, 160.0], elapsed: 0.25, radius: 220.0, feather: 40.0, duration: 4.8 };
        let fa_front = SmokeFrame { blasts, blast_count: 1, ..fa };
        let fb_front = SmokeFrame { blasts, blast_count: 1, ..fb };
        comp.set_clouds(&gpu.device, &gpu.queue, &[(1, &cloud_a, &vol, Some(fa_front)), (2, &cloud_b, &vol, Some(fb_front))]);
        let pushed_back_depth = read_center_depth(&comp);
        assert!(
            pushed_back_depth > 0 && pushed_back_depth < solid_depth,
            "front-only HE carve should push smoke_depth farther back (0 < {pushed_back_depth} < {solid_depth})"
        );
    }
}

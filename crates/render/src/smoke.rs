//! The composite pass (`smoke.wgsl`): the scene's colour into the HDR target the post-processing reads, with the
//! scene's smokes raymarched over it against the scene's depth, as show-me-the-nades' web view draws it
//! (`render/composite.ts`). It always runs; without a smoke it is a copy.
//!
//! Each cloud is a 32³ RGBA volume ([`nades_scene::smoke::smoke_volume`]) with its own values ([`Composite::set_clouds`]);
//! the pass runs once per cloud, the farthest first, through two targets of the frame's size, the last into the frame's
//! own. The noise is the game's 128³ texture, or the stand-in, put on the GPU once ([`noise_texture`]) and shared by
//! every map. A still view averages jittered frames ([`SmokeFrame::accumulated`]), so it converges to a clean image as
//! the web view's does.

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

/// Dynamic uniform offset stride for multi-sample smoke passes in one submission.
const SMOKE_STRIDE: u64 = 512;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct SmokeUniform {
    inverse_view_proj: [f32; 16],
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
    // x: blast slot count (0..=MAX_BLASTS), y: 1 when 32³ blast_mask is uploaded, zw: unused
    blast_meta: [f32; 4],
    // xyz: blast detonation position (Hammer units), w: seconds since detonation (< 0 inactive)
    blast_pos: [[f32; 4]; MAX_BLASTS],
    // x: core clear radius, y: edge feather width, z: total break duration (s), w: unused
    blast_params: [[f32; 4]; MAX_BLASTS],
}

const _: () = assert!(std::mem::size_of::<SmokeUniform>() <= SMOKE_STRIDE as usize);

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

/// Smoke composite pipeline, layouts, samplers and placeholder textures shared across every resident map.
pub struct SharedSmoke {
    pipeline: wgpu::RenderPipeline,
    smoke_layout: wgpu::BindGroupLayout,
    scene_layout: wgpu::BindGroupLayout,
    placeholder_noise: wgpu::Texture,
    placeholder_mask: wgpu::Texture,
    clamped: wgpu::Sampler,
    repeated: wgpu::Sampler,
}

impl SharedSmoke {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("smoke"), source: wgpu::ShaderSource::Wgsl(include_str!("smoke.wgsl").into()) });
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
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("smoke scene"),
            entries: &[
                fragment(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                fragment(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("smoke"), bind_group_layouts: &[Some(&smoke_layout), Some(&scene_layout)], immediate_size: 0 });
        // the running average: the new frame by the blend constant, what is there by one less it
        let average = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::OneMinusConstant, operation: wgpu::BlendOperation::Add };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("composite"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("fullscreen"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("composite"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend: Some(wgpu::BlendState { color: average, alpha: average }), write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let placeholder_noise = volume_texture(device, "no smoke noise", 1, wgpu::TextureFormat::R8Unorm);
        let placeholder_mask = volume_texture(device, "no blast mask", 1, wgpu::TextureFormat::Rgba8Unorm);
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
        Self { pipeline, smoke_layout, scene_layout, placeholder_noise, placeholder_mask, clamped, repeated }
    }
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
/// first frame that shows two clouds (one) or three (two); Metal commits a target's pages when it is first written.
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
        Self { shared, uniform, volume, noise: None, group, light, slots: Vec::new() }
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
    }

    /// Makes the shown clouds' next pass their `accumulated`-th jittered sample of the same moment.
    pub fn set_sample(&mut self, accumulated: u32) {
        for frame in self.slots.iter_mut().filter_map(|s| s.frame.as_mut()) {
            frame.accumulated = accumulated;
        }
    }

    /// Whether a cloud shows this frame.
    pub fn any(&self) -> bool {
        self.slots.iter().any(|s| s.frame.is_some())
    }

    /// How many targets the shown clouds' passes go through before the last: one for two clouds, two for more.
    fn between(&self) -> usize {
        self.slots.iter().filter(|s| s.frame.is_some()).count().saturating_sub(1).min(2)
    }

    /// Adds to `pong` the targets the shown clouds' passes go through that it lacks, for frames of `size` over `depth`.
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
    }

    /// Writes this frame's values: each cloud's own, from `view` into frames of `size`.
    pub fn prepare(&self, queue: &wgpu::Queue, view: &View, size: (u32, u32)) {
        self.prepare_samples(queue, view, size, 1);
    }

    /// Writes `samples` consecutive jittered sample uniforms (1..=ACCUMULATE) per active cloud in one upload each,
    /// allowing every sample to run in a single command encoder and single queue submission.
    pub fn prepare_samples(&self, queue: &wgpu::Queue, view: &View, size: (u32, u32), samples: u32) {
        let count = samples.clamp(1, ACCUMULATE) as usize;
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let view_proj = view.view_proj(aspect) * source_to_scene();
        let inv_view_proj = view_proj.inverse().to_cols_array();
        let axis = |v: Vec3| {
            let d = to_source_dir(view.rotation * v);
            [d.x, d.y, d.z, 0.0]
        };
        let (right, up, back) = (axis(Vec3::X), axis(Vec3::Y), axis(Vec3::Z));
        let eye = to_source_dir(view.eye) / INCH;
        let base = |cloud: Option<(Vec3, Vec3, Vec3)>, frame: Option<SmokeFrame>, has_mask: bool, extra_accum: u32| {
            let (origin, lo, hi) = cloud.unwrap_or((Vec3::ZERO, Vec3::ZERO, Vec3::ZERO));
            let on = frame.is_some() && cloud.is_some() && self.noise.is_some();
            let f = frame.unwrap_or(SmokeFrame { seconds: 0.0, fade: 0.0, accumulated: 0, blasts: [SmokeBlast::default(); MAX_BLASTS], blast_count: 0, mask_key: 0 });
            let l = &self.light;
            let count = f.blast_count.min(MAX_BLASTS as u32);
            let mut blast_pos = [[0.0f32; 4]; MAX_BLASTS];
            let mut blast_params = [[0.0f32; 4]; MAX_BLASTS];
            for i in 0..count as usize {
                let b = f.blasts[i];
                blast_pos[i] = [b.pos[0], b.pos[1], b.pos[2], b.elapsed];
                blast_params[i] = [b.radius, b.feather, b.duration, 0.0];
            }
            SmokeUniform {
                inverse_view_proj: inv_view_proj,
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
                blast_meta: [count as f32, if has_mask { 1.0 } else { 0.0 }, 0.0, 0.0],
                blast_pos,
                blast_params,
            }
        };
        if !self.any() {
            let u = base(None, None, false, 0);
            queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
            return;
        }
        let mut staging = [0u8; SMOKE_STRIDE as usize * ACCUMULATE as usize];
        let u_size = std::mem::size_of::<SmokeUniform>();
        for slot in self.slots.iter().filter(|s| s.frame.is_some()) {
            let has_mask = slot.mask.is_some() && slot.frame.is_some_and(|f| f.mask_key != 0 && f.mask_key == slot.mask_key);
            for k in 0..count {
                let u = base(Some(slot.cloud), slot.frame, has_mask, k as u32);
                let at = k * SMOKE_STRIDE as usize;
                staging[at..at + u_size].copy_from_slice(bytemuck::bytes_of(&u));
            }
            queue.write_buffer(&slot.uniform, 0, &staging[..count * SMOKE_STRIDE as usize]);
        }
    }

    /// Screen-space bounding scissor covering all active clouds' AABBs, or None when any corner is near/behind the
    /// camera so the pass conservatively shades the whole frame.
    fn scissor(&self, shown: &[&Slot], view: &View, size: (u32, u32)) -> Option<[u32; 4]> {
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let vp = view.view_proj(aspect) * source_to_scene();
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for slot in shown {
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

    /// The pass: `scene` (colour and depth) into `target`, averaged in by `1 / (accumulated + 1)`.
    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, scene: &wgpu::BindGroup, pong: &Pong, accumulated: u32, view: &View) {
        self.encode_sample(encoder, target, scene, pong, accumulated, 0, view, (0, 0));
    }

    /// Encodes sample `sample_index` (prepared by [`Composite::prepare_samples`]) into `target` with weight
    /// `1 / (accumulated + 1)`. When `accumulated > 0` and `size.0 > 0`, scissor-clips to the clouds' screen AABB.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_sample(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, scene: &wgpu::BindGroup, pong: &Pong, accumulated: u32, sample_index: u32, view: &View, size: (u32, u32)) {
        let mut shown: Vec<&Slot> = self.slots.iter().filter(|s| s.frame.is_some()).collect();
        if shown.is_empty() || pong.views.len() < self.between() {
            return self.pass(encoder, target, &self.group, 0, scene, accumulated, true, None);
        }
        let offset = (sample_index.min(ACCUMULATE - 1) as u64 * SMOKE_STRIDE) as u32;
        let scissor = (accumulated > 0 && size.0 > 0 && size.1 > 0).then(|| self.scissor(&shown, view, size)).flatten();
        if let Some([_, _, w, h]) = scissor
            && (w == 0 || h == 0)
        {
            return;
        }
        let eye = to_source_dir(view.eye) / INCH;
        let distance = |s: &Slot| ((s.cloud.1 + s.cloud.2) * 0.5).distance(eye);
        shown.sort_by(|a, b| distance(b).total_cmp(&distance(a)));
        let (nearest, farther) = shown.split_last().expect("a cloud shown");
        let mut from = scene;
        for (i, slot) in farther.iter().enumerate() {
            self.pass(encoder, &pong.views[i % 2], &slot.group, offset, from, accumulated, false, None);
            from = &pong.groups[i % 2];
        }
        self.pass(encoder, target, &nearest.group, offset, from, accumulated, true, scissor);
    }

    /// One composite pass: `scene` through `smoke`'s cloud into `target`, averaged in when `average`, else written.
    #[allow(clippy::too_many_arguments)]
    fn pass(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, smoke: &wgpu::BindGroup, offset: u32, scene: &wgpu::BindGroup, accumulated: u32, average: bool, scissor: Option<[u32; 4]>) {
        let accumulated = if average { accumulated } else { 0 };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("composite"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: if accumulated == 0 { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        if let Some([x, y, w, h]) = scissor {
            pass.set_scissor_rect(x, y, w, h);
        }
        let weight = 1.0 / (f64::from(accumulated) + 1.0);
        pass.set_blend_constant(wgpu::Color { r: weight, g: weight, b: weight, a: weight });
        pass.set_pipeline(&self.shared.pipeline);
        pass.set_bind_group(0, smoke, &[offset]);
        pass.set_bind_group(1, scene, &[]);
        pass.draw(0..3, 0..1);
    }
}

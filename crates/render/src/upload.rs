//! Pack texture and geometry upload with per-preset mip-offset slicing, cross-map shared-texture
//! deduplication, zero-copy Metal mapped buffers, and paced background uploads.
//!
//! One pack on disk serves every [`crate::quality::Quality`] preset: material textures exceeding
//! `max_texture_size` start uploading at the first mip that fits (still block-aligned for BC formats),
//! while lightmaps, baked shadows, light probes, cubemaps, and the sky cube keep their full resolution.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use nades_pack::Pack;
use nades_pack::scene::{Chunk, Material, Scene, Semantic, Texture, TextureFormat, TextureStorage};

use crate::map::SharedTextureSource;

/// Staging the Textures section may hold in flight where the GPU cannot read the pack's own pages.
const STAGING: u64 = 256 << 20;
/// A paced upload's submission on Metal, in bytes of copying: about 0.8 ms of the GPU's.
#[cfg(target_os = "macos")]
const PACED_SUBMISSION: u64 = 32 << 20;
/// What one copy costs the GPU beside its bytes, in bytes copied in the same time (2 µs at 43 GB/s).
#[cfg(target_os = "macos")]
const COPY_BYTES: u64 = 86 << 10;
/// A paced upload's submissions on the GPU at once: the one being copied and the next.
const PACED_AHEAD: usize = 2;
/// The Metal upload's first submission, in texture bytes: small, so that the GPU starts copying at once.
#[cfg(target_os = "macos")]
const FIRST_RUN: u64 = 32 << 20;
/// The Metal upload's later submissions: each one is created and recorded while the GPU copies the one before.
#[cfg(target_os = "macos")]
const RUN: u64 = 192 << 20;

/// Returns the first mip index to upload for `t` under `max_material_size`.
pub fn starting_mip(t: &Texture, max_material_size: u32) -> usize {
    let is_material = matches!(t.semantic, Semantic::Color | Semantic::NormalHemiOct | Semantic::NormalRgb | Semantic::Data);
    if !is_material || t.volume || t.layers > 1 || t.mips.len() <= 1 {
        return 0;
    }
    let block = t.format.block_dim();
    let mut start = 0usize;
    while start + 1 < t.mips.len() && t.mips[start].width.max(t.mips[start].height) > max_material_size {
        let next = &t.mips[start + 1];
        if block > 1 && (!next.width.is_multiple_of(block) || !next.height.is_multiple_of(block)) {
            break;
        }
        start += 1;
    }
    start
}

/// Applies baked-shadow level-0 trimming and quality-tier material mip capping.
///
/// The lightmaps' baked shadows (the map's and the 3D skybox's) are sampled at level 0 only
/// (`shadow_bicubic` and the single tap beside it, on the clamp sampler), so their lower mips
/// are dropped unless another user (material, sky, probe, cubemap) shares the texture.
pub fn planned_uploads(scene: &Scene, max_material_size: u32) -> Vec<Cow<'_, Texture>> {
    let lightmaps = || [scene.lightmaps, scene.skybox.as_ref().and_then(|k| k.lightmaps)].into_iter().flatten();
    let shadows: HashSet<u32> = lightmaps().filter_map(|l| l.shadows).collect();
    let others: HashSet<u32> = scene
        .materials
        .iter()
        .flat_map(Material::textures)
        .chain(scene.sky.map(|s| s.texture))
        .chain(scene.env_maps.as_ref().map(|e| e.texture))
        .chain(scene.probes.iter().flat_map(|p| [Some(p.irradiance), p.shadows]).flatten())
        .chain(lightmaps().flat_map(|l| [Some(l.irradiance), l.directional]).flatten())
        .collect();
    let shadow_only = |i: usize| shadows.contains(&(i as u32)) && !others.contains(&(i as u32));

    scene
        .textures
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if shadow_only(i) && t.mips.len() > 1 {
                return Cow::Owned(Texture { mips: t.mips[..1].to_vec(), ..t.clone() });
            }
            let start = starting_mip(t, max_material_size);
            if start > 0 {
                let first = &t.mips[start];
                Cow::Owned(Texture { width: first.width, height: first.height, mips: t.mips[start..].to_vec(), ..t.clone() })
            } else {
                Cow::Borrowed(t)
            }
        })
        .collect()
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

/// A texture's bytes as the GPU stores them: whole blocks, every mip and layer, no row padding.
pub fn texture_bytes(t: &Texture) -> u64 {
    let block = t.format.block_dim();
    t.mips
        .iter()
        .map(|m| u64::from(m.width.div_ceil(block)) * u64::from(m.height.div_ceil(block)) * u64::from(t.format.block_bytes()) * u64::from(m.layers))
        .sum()
}

/// What the GPU allocated for `texture` (Metal says; 4–15% above its blocks), where the backend can say.
pub fn allocated_bytes(texture: &wgpu::Texture) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        use objc2_metal::MTLAllocation as _;
        // SAFETY: only the immutable allocatedSize property is read.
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

/// Uploads every texture of `uploads` with per-preset mip capping (`max_material_size`).
/// `TextureStorage::Shared { key }` entries reuse already-uploaded GPU textures from `shared_cache`
/// (assumed to share the same `max_material_size` within a `SharedPipelines`) with zero GPU copies
/// and zero additional VRAM, or upload once from `shared_source` (`<packs>/shared/textures.pack`)
/// and populate the cache for subsequent resident maps.
///
/// Returns `(textures, gpu_bytes, newly_shared)` where `gpu_bytes` counts only newly allocated VRAM
/// so shared textures are never double-counted across resident maps.
#[allow(clippy::too_many_arguments)]
pub fn upload_textures(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pack: &'static Pack,
    chunks: &[Chunk],
    uploads: &[Cow<'_, Texture>],
    shared_source: Option<&SharedTextureSource>,
    shared_cache: Option<&Mutex<HashMap<[u64; 2], wgpu::Texture>>>,
    paced: bool,
    max_material_size: u32,
) -> (Vec<wgpu::Texture>, u64, HashMap<[u64; 2], wgpu::Texture>) {
    let copy = |encoder: &mut wgpu::CommandEncoder, buffer: &wgpu::Buffer, base: u64, t: &Texture, texture: &wgpu::Texture| {
        for (level, mip) in t.mips.iter().enumerate() {
            let (width, height) = mip.copy_size(t.format);
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer,
                    layout: wgpu::TexelCopyBufferLayout { offset: base + mip.offset, bytes_per_row: Some(mip.bytes_per_row), rows_per_image: Some(mip.rows) },
                },
                wgpu::TexelCopyTextureInfo { texture, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width, height, depth_or_array_layers: mip.layers },
            );
        }
    };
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

    let mut textures: Vec<Option<wgpu::Texture>> = vec![None; uploads.len()];
    let mut owned = vec![false; uploads.len()];
    let mut fallback_bytes = vec![0u64; uploads.len()];
    let mut newly_shared: HashMap<[u64; 2], wgpu::Texture> = HashMap::new();

    // First resolve shared textures that are already resident on the GPU.
    let mut shared_to_upload: Vec<(usize, Texture)> = Vec::new();
    let mut local_to_upload: Vec<usize> = Vec::new();
    {
        let mut cache_guard = shared_cache.map(|m| m.lock().expect("shared textures cache"));
        for (i, t) in uploads.iter().enumerate() {
            match t.storage {
                TextureStorage::Local { .. } => {
                    local_to_upload.push(i);
                    fallback_bytes[i] = texture_bytes(t);
                }
                TextureStorage::Shared { key } => {
                    if let Some(hit) = cache_guard.as_ref().and_then(|c| c.get(&key)).or_else(|| newly_shared.get(&key)) {
                        textures[i] = Some(hit.clone());
                    } else {
                        let src = shared_source.expect("map references shared texture without shared/textures.pack");
                        let &entry_idx = src.index.get(&key).expect("shared texture key present in shared/textures.pack");
                        let orig = &src.table.entries[entry_idx].texture;
                        let start = starting_mip(orig, max_material_size);
                        let sliced = if start > 0 {
                            let first = &orig.mips[start];
                            Texture { width: first.width, height: first.height, mips: orig.mips[start..].to_vec(), ..orig.clone() }
                        } else {
                            orig.clone()
                        };
                        let gpu_tex = create_texture(device, &sliced);
                        if let Some(c) = cache_guard.as_mut() {
                            c.insert(key, gpu_tex.clone());
                        } else {
                            newly_shared.insert(key, gpu_tex.clone());
                        }
                        fallback_bytes[i] = texture_bytes(&sliced);
                        textures[i] = Some(gpu_tex);
                        owned[i] = true;
                        shared_to_upload.push((i, sliced));
                    }
                }
            }
        }
    }

    let tally_bytes = |textures: &[wgpu::Texture], owned: &[bool], fallback: &[u64]| -> u64 {
        textures
            .iter()
            .enumerate()
            .filter(|&(i, _)| owned[i])
            .map(|(i, tex)| allocated_bytes(tex).unwrap_or(fallback[i]))
            .sum()
    };

    // Upload local + newly-allocated shared textures.
    #[cfg(target_os = "macos")]
    {
        let local_buf = if !local_to_upload.is_empty() { metal::no_copy(device, "textures", pack.textures(), wgpu::BufferUsages::COPY_SRC) } else { None };
        let shared_buf = if !shared_to_upload.is_empty() {
            shared_source.and_then(|src| metal::no_copy(device, "shared textures", src.pack.textures(), wgpu::BufferUsages::COPY_SRC))
        } else {
            None
        };
        if (local_to_upload.is_empty() || local_buf.is_some()) && (shared_to_upload.is_empty() || shared_buf.is_some()) {
            let encoder = || device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("textures") });
            let (mut recording, mut recorded, mut run, mut cost) = (encoder(), 0u64, FIRST_RUN, 0u64);
            if let Some(texels) = &local_buf {
                for &i in &local_to_upload {
                    let t = &uploads[i];
                    let chunk = t.local_chunk().expect("local");
                    let texture = create_texture(device, t);
                    copy(&mut recording, texels, chunks[chunk as usize].offset, t, &texture);
                    textures[i] = Some(texture);
                    owned[i] = true;
                    let tb = texture_bytes(t);
                    recorded += tb;
                    cost += tb + COPY_BYTES * t.mips.len() as u64;
                    if if paced { cost >= PACED_SUBMISSION } else { recorded >= run } {
                        submit(std::mem::replace(&mut recording, encoder()));
                        (recorded, run, cost) = (0, RUN, 0);
                    }
                }
            }
            if let (Some(texels), Some(src)) = (&shared_buf, shared_source) {
                for (i, st) in &shared_to_upload {
                    let chunk = st.local_chunk().expect("shared entry local");
                    let texture = textures[*i].as_ref().expect("created");
                    copy(&mut recording, texels, src.table.chunks[chunk as usize].offset, st, texture);
                    let tb = texture_bytes(st);
                    recorded += tb;
                    cost += tb + COPY_BYTES * st.mips.len() as u64;
                    if if paced { cost >= PACED_SUBMISSION } else { recorded >= run } {
                        submit(std::mem::replace(&mut recording, encoder()));
                        (recorded, run, cost) = (0, RUN, 0);
                    }
                }
            }
            submit(recording);
            let textures: Vec<wgpu::Texture> = textures.into_iter().map(|t| t.expect("uploaded")).collect();
            let gpu_bytes = tally_bytes(&textures, &owned, &fallback_bytes);
            return (textures, gpu_bytes, newly_shared);
        }
    }

    // Portable chunked staging path (Linux Vulkan / Windows DX12 / non-page-aligned fallback).
    for &i in &local_to_upload {
        textures[i] = Some(create_texture(device, &uploads[i]));
        owned[i] = true;
    }
    let mut in_flight: std::collections::VecDeque<(wgpu::SubmissionIndex, u64)> = Default::default();
    let mut held = 0u64;
    let mut stage_chunks = |section: &[u8], chunk_list: &[Chunk], items: &[(usize, &Texture)]| {
        for (k, chunk) in chunk_list.iter().enumerate() {
            let mut in_chunk = items.iter().filter(|(_, t)| t.local_chunk() == Some(k as u32)).peekable();
            if in_chunk.peek().is_none() {
                continue;
            }
            let staging = buffer_copy(device, "textures chunk", &section[chunk.range()], wgpu::BufferUsages::COPY_SRC);
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("textures") });
            for &(i, t) in in_chunk {
                copy(&mut encoder, &staging, 0, t, textures[i].as_ref().expect("created"));
            }
            let size = staging.size();
            in_flight.push_back((submit(encoder), size));
            held += size;
            while held > STAGING
                && let Some((index, size)) = in_flight.pop_front()
            {
                let _ = device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
                held -= size;
            }
        }
    };
    let local_items: Vec<(usize, &Texture)> = local_to_upload.iter().map(|&i| (i, uploads[i].as_ref())).collect();
    if !local_items.is_empty() {
        stage_chunks(pack.textures(), chunks, &local_items);
    }
    if let Some(src) = shared_source
        && !shared_to_upload.is_empty()
    {
        let shared_items: Vec<(usize, &Texture)> = shared_to_upload.iter().map(|(i, st)| (*i, st)).collect();
        stage_chunks(src.pack.textures(), &src.table.chunks, &shared_items);
    }
    let textures: Vec<wgpu::Texture> = textures.into_iter().map(|t| t.expect("uploaded")).collect();
    let gpu_bytes = tally_bytes(&textures, &owned, &fallback_bytes);
    (textures, gpu_bytes, newly_shared)
}

#[cfg(test)]
mod tests {
    use nades_pack::scene::{AlphaMode, Lightmaps, Material, Mip, Scene, Semantic, Shading, Skybox, Texture, TextureFormat, TextureSource, TextureStorage};

    use super::{planned_uploads, starting_mip};

    fn sample_tex(semantic: Semantic, format: TextureFormat, sizes: &[(u32, u32)]) -> Texture {
        Texture {
            name: "test".into(),
            format,
            srgb: semantic == Semantic::Color,
            semantic,
            width: sizes[0].0,
            height: sizes[0].1,
            layers: 1,
            volume: false,
            storage: TextureStorage::Local { chunk: 0 },
            mips: sizes
                .iter()
                .map(|&(width, height)| Mip { width, height, offset: 0, bytes_per_row: 256, rows: 1, layers: 1 })
                .collect(),
            source: TextureSource::ExportImage { image: 0 },
        }
    }

    #[test]
    fn material_mips_step_down_to_cap_while_preserving_lightmaps_and_alignment() {
        let color = sample_tex(Semantic::Color, TextureFormat::Bc7, &[(2048, 2048), (1024, 1024), (512, 512), (256, 256)]);
        assert_eq!(starting_mip(&color, 2048), 0);
        assert_eq!(starting_mip(&color, 1024), 1);
        assert_eq!(starting_mip(&color, 512), 2);

        // Lightmaps are never downscaled regardless of material texture cap.
        let lightmap = sample_tex(Semantic::Irradiance, TextureFormat::Bc6h, &[(2048, 2048), (1024, 1024), (512, 512)]);
        assert_eq!(starting_mip(&lightmap, 512), 0);

        // BC textures refuse to step onto a non-block-aligned mip.
        let non_aligned = sample_tex(Semantic::Color, TextureFormat::Bc7, &[(1024, 1024), (510, 510)]);
        assert_eq!(starting_mip(&non_aligned, 512), 0);
    }

    #[test]
    fn only_the_baked_shadows_lose_their_mips() {
        let mip = |size: u32| Mip { width: size, height: size, offset: 0, bytes_per_row: 256, rows: size / 4, layers: 1 };
        let texture = || Texture {
            name: String::new(),
            format: TextureFormat::Bc4,
            srgb: false,
            semantic: Semantic::Shadows,
            width: 16,
            height: 16,
            layers: 1,
            volume: false,
            storage: TextureStorage::Local { chunk: 0 },
            mips: vec![mip(16), mip(8), mip(4)],
            source: TextureSource::ExportImage { image: 0 },
        };
        let lightmaps = |irradiance, shadows| Some(Lightmaps { irradiance, directional: None, shadows: Some(shadows), sun_channel: Some(0) });
        let wall = Material {
            name: "wall".into(),
            shader: String::new(),
            shading: Shading::Generic,
            base_color: Some(3),
            base_color_factor: [1.0; 4],
            normal: None,
            occlusion: None,
            alpha: AlphaMode::Opaque,
            double_sided: false,
        };
        let scene = Scene {
            textures: vec![texture(), texture(), texture(), texture()],
            materials: vec![wall],
            lightmaps: lightmaps(0, 1),
            skybox: Some(Skybox { draws: Vec::new(), lightmaps: lightmaps(3, 2), scale: 16.0, origin: [0.0; 3], reference: [0.0; 3], gradient_fog: None }),
            ..Default::default()
        };
        let mips = |scene: &Scene| planned_uploads(scene, 2048).iter().map(|t| t.mips.len()).collect::<Vec<_>>();
        assert_eq!(mips(&scene), [3, 1, 1, 3]);
        let mut shared = scene.clone();
        shared.skybox.as_mut().unwrap().lightmaps = lightmaps(0, 3);
        assert_eq!(mips(&shared), [3, 1, 3, 3]);
    }
}

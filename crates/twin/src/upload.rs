//! Pack texture upload with per-preset mip-offset slicing.
//!
//! One pack on disk serves every [`crate::quality::Quality`] preset: material textures exceeding
//! `max_texture_size` start uploading at the first mip that fits (still block-aligned for BC formats),
//! while lightmaps, baked shadows, light probes, and the sky cube always keep their full resolution.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use nades_pack::Pack;
use nades_pack::scene::{Chunk, Material, Scene, Semantic, Texture, TextureFormat, TextureStorage};
use nades_render::map::SharedTextureSource;

#[cfg(not(target_os = "macos"))]
const STAGING: u64 = 256 << 20;
#[cfg(target_os = "macos")]
const FIRST_RUN: u64 = 32 << 20;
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

pub fn texture_bytes(t: &Texture) -> u64 {
    let block = t.format.block_dim();
    t.mips
        .iter()
        .map(|m| u64::from(m.width.div_ceil(block)) * u64::from(m.height.div_ceil(block)) * u64::from(t.format.block_bytes()) * u64::from(m.layers))
        .sum()
}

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

/// Uploads all planned textures, returning `(textures, gpu_bytes)`.
pub fn upload_all(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pack: &'static Pack,
    chunks: &[Chunk],
    uploads: &[Cow<'_, Texture>],
    shared_source: Option<&SharedTextureSource>,
    max_material_size: u32,
) -> (Vec<wgpu::Texture>, u64) {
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

    let mut textures: Vec<Option<wgpu::Texture>> = vec![None; uploads.len()];
    let mut local_to_upload: Vec<usize> = Vec::new();
    let mut shared_to_upload: Vec<(usize, Texture)> = Vec::new();
    let mut shared_dedup: HashMap<[u64; 2], wgpu::Texture> = HashMap::new();
    let mut owned = vec![false; uploads.len()];

    for (i, t) in uploads.iter().enumerate() {
        match t.storage {
            TextureStorage::Local { .. } => {
                local_to_upload.push(i);
                owned[i] = true;
            }
            TextureStorage::Shared { key } => {
                if let Some(hit) = shared_dedup.get(&key) {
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
                    shared_dedup.insert(key, gpu_tex.clone());
                    textures[i] = Some(gpu_tex);
                    owned[i] = true;
                    shared_to_upload.push((i, sliced));
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let local_buf = if !local_to_upload.is_empty() {
            Some(nades_render::map::buffer_over(device, "twin textures", pack.textures(), wgpu::BufferUsages::COPY_SRC))
        } else {
            None
        };
        let shared_buf = if !shared_to_upload.is_empty() {
            shared_source.map(|src| nades_render::map::buffer_over(device, "twin shared textures", src.pack.textures(), wgpu::BufferUsages::COPY_SRC))
        } else {
            None
        };
        let encoder = || device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("twin textures") });
        let (mut recording, mut recorded, mut run) = (encoder(), 0u64, FIRST_RUN);
        if let Some(texels) = &local_buf {
            for &i in &local_to_upload {
                let t = &uploads[i];
                let chunk = t.local_chunk().expect("local");
                let texture = create_texture(device, t);
                copy(&mut recording, texels, chunks[chunk as usize].offset, t, &texture);
                textures[i] = Some(texture);
                recorded += texture_bytes(t);
                if recorded >= run {
                    queue.submit([std::mem::replace(&mut recording, encoder()).finish()]);
                    (recorded, run) = (0, RUN);
                }
            }
        }
        if let (Some(texels), Some(src)) = (&shared_buf, shared_source) {
            for (i, st) in &shared_to_upload {
                let chunk = st.local_chunk().expect("shared entry local");
                let texture = textures[*i].as_ref().expect("created");
                copy(&mut recording, texels, src.table.chunks[chunk as usize].offset, st, texture);
                recorded += texture_bytes(st);
                if recorded >= run {
                    queue.submit([std::mem::replace(&mut recording, encoder()).finish()]);
                    (recorded, run) = (0, RUN);
                }
            }
        }
        queue.submit([recording.finish()]);
    }

    #[cfg(not(target_os = "macos"))]
    {
        for &i in &local_to_upload {
            textures[i] = Some(create_texture(device, &uploads[i]));
        }
        let mut in_flight: std::collections::VecDeque<(wgpu::SubmissionIndex, u64)> = Default::default();
        let mut held = 0u64;
        let buffer_copy = |label: &str, bytes: &[u8]| {
            let size = (bytes.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT).max(wgpu::COPY_BUFFER_ALIGNMENT);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: wgpu::BufferUsages::COPY_SRC, mapped_at_creation: true });
            buffer.get_mapped_range_mut(..bytes.len() as u64).expect("mapped").copy_from_slice(bytes);
            buffer.unmap();
            buffer
        };
        let mut stage_chunks = |section: &[u8], chunk_list: &[Chunk], items: &[(usize, &Texture)]| {
            for (k, chunk) in chunk_list.iter().enumerate() {
                let mut in_chunk = items.iter().filter(|(_, t)| t.local_chunk() == Some(k as u32)).peekable();
                if in_chunk.peek().is_none() {
                    continue;
                }
                let staging = buffer_copy("twin textures chunk", &section[chunk.range()]);
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("twin textures") });
                for &(i, t) in in_chunk {
                    copy(&mut encoder, &staging, 0, t, textures[i].as_ref().expect("created"));
                }
                let size = staging.size();
                in_flight.push_back((queue.submit([encoder.finish()]), size));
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
    }

    let textures: Vec<wgpu::Texture> = textures.into_iter().map(|t| t.expect("uploaded")).collect();
    let gpu_bytes = uploads
        .iter()
        .zip(&textures)
        .enumerate()
        .filter(|&(i, _)| owned[i])
        .map(|(_, (t, tex))| allocated_bytes(tex).unwrap_or_else(|| texture_bytes(t)))
        .sum();
    (textures, gpu_bytes)
}

#[cfg(test)]
mod tests {
    use nades_pack::scene::{Mip, Semantic, Texture, TextureFormat, TextureSource, TextureStorage};

    use super::starting_mip;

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
}

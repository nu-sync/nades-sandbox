//! Upgrades Pack Format v3 packs (`<map>.pack`, `shared/effects.pack`, `shared/viewmodel.pack`) to
//! Pack Format v4 directly from existing pack bytes — no Steam re-download or Source 2 Viewer re-export
//! required — applying all v4 optimizations:
//! - compact vertex streams (`unorm16×2` UVs + lightmap UVs, `unorm8×4` paint)
//! - spatial draw clustering for frustum culling (opaque/alpha-test draws and wide instanced draws)
//! - baked-shadow mip 0 trimming and content-hash single-map texture deduplication
//! - cross-map `<packs>/shared/textures.pack` deduplication across upgraded maps

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};
use glam::{Mat4, Vec3};
use memmap2::Mmap;
use nades_pack::scene::{
    AlphaMode, Bounds, Chunk, Draw, Effects, Environment, GradientFog, IndexFormat, Instances, Layer, Layered, LightmapUv, Lightmaps, Material, Mip, Post, Probes, Scene, Semantic, Shading, Skipped,
    Sky, Skybox, Span, Stats, Sun, Texture, TextureFormat, TextureSource, TextureStorage, UvSet, UvSpan, align_up,
};
use nades_pack::shared_textures::texture_key;
use nades_pack::{Contents, MAGIC, SectionKind};
use serde::Deserialize;

use crate::geometry::{CLUSTER_EXTENT, CLUSTER_MAX_TRIS, CLUSTER_MIN_TRIS, Geometry, Group, INST_CLUSTER_EXTENT, INST_CLUSTER_MIN, cluster_instances, cluster_triangles, pack_lightmap_uv, pack_uv};
use crate::textures::{CHUNK_TARGET, assign_chunks};

#[derive(Deserialize)]
struct LightmapUvV3 {
    uv: Span,
    from: UvSet,
}

#[derive(Deserialize)]
struct DrawV3 {
    name: String,
    model: [f32; 16],
    vertex_count: u32,
    positions: Span,
    uv0: Span,
    uv1: Option<Span>,
    lightmap: Option<LightmapUvV3>,
    frames: Span,
    colors: Option<Span>,
    paint: Option<Span>,
    indices: Span,
    index_format: IndexFormat,
    index_count: u32,
    instances: Option<Instances>,
    material: u32,
    bounds: Bounds,
}

#[derive(Deserialize)]
struct TextureV3 {
    name: String,
    format: TextureFormat,
    srgb: bool,
    semantic: Semantic,
    width: u32,
    height: u32,
    layers: u32,
    volume: bool,
    chunk: u32,
    mips: Vec<Mip>,
    source: TextureSource,
}

#[derive(Deserialize)]
struct SkyboxV3 {
    draws: Vec<DrawV3>,
    lightmaps: Option<Lightmaps>,
    scale: f32,
    origin: [f32; 3],
    reference: [f32; 3],
    gradient_fog: Option<GradientFog>,
}

#[derive(Deserialize)]
struct EnvironmentV3 {
    layers: Vec<Layer>,
    new_blending: bool,
    tint: [f32; 3],
    tint_amount: f32,
}

#[derive(Deserialize)]
struct EffectsV3 {
    additive: bool,
    masks: [Option<[f32; 4]>; 3],
    color_boost: f32,
    opacity: f32,
    fade: [f32; 4],
    fresnel: [f32; 4],
    feather: [f32; 2],
}

#[derive(Deserialize)]
enum ShadingV3 {
    Generic,
    Environment(EnvironmentV3),
    Layered(Layered),
    Effects(EffectsV3),
    Unlit { additive: bool },
    Black,
}

#[derive(Deserialize)]
struct MaterialV3 {
    name: String,
    shader: String,
    shading: ShadingV3,
    base_color: Option<u32>,
    base_color_factor: [f32; 4],
    normal: Option<u32>,
    occlusion: Option<u32>,
    alpha: AlphaMode,
    double_sided: bool,
}

impl From<MaterialV3> for Material {
    fn from(m: MaterialV3) -> Self {
        let shading = match m.shading {
            ShadingV3::Generic => Shading::Generic,
            ShadingV3::Environment(e) => Shading::Environment(Environment {
                layers: e.layers,
                new_blending: e.new_blending,
                tint: e.tint,
                tint_amount: e.tint_amount,
                wetness: false,
                wetness_params: None,
            }),
            ShadingV3::Layered(l) => Shading::Layered(l),
            ShadingV3::Effects(e) => Shading::Effects(Effects {
                additive: e.additive,
                masks: e.masks,
                mask_textures: [None; 3],
                color_boost: e.color_boost,
                opacity: e.opacity,
                fade: e.fade,
                fresnel: e.fresnel,
                feather: e.feather,
            }),
            ShadingV3::Unlit { additive } => Shading::Unlit { additive },
            ShadingV3::Black => Shading::Black,
        };
        Material { name: m.name, shader: m.shader, shading, base_color: m.base_color, base_color_factor: m.base_color_factor, normal: m.normal, occlusion: m.occlusion, alpha: m.alpha, double_sided: m.double_sided }
    }
}

#[derive(Deserialize)]
struct StatsV3 {
    images: u32,
    base_color_images: u32,
    by_name: u32,
    by_texture_params: u32,
    by_fallback: u32,
    material_textures_game: u32,
    material_textures_export: u32,
    material_textures_missing: u32,
    draws: u32,
    skybox_draws: u32,
    instanced_draws: u32,
    instances: u32,
    lightmapped_texcoord2: u32,
    lightmapped_texcoord1: u32,
    unlit: u32,
    lightmap_rule_differs_from_web: u32,
    probe_lit_by_game: u32,
    lightmapped_unknown: u32,
    mirrored: u32,
    triangles: u64,
    vertices: u64,
    shading: [u32; 6],
    skipped: Vec<Skipped>,
}

impl From<StatsV3> for Stats {
    fn from(s: StatsV3) -> Self {
        let [a, b, c, d, e, f] = s.shading;
        Stats {
            images: s.images,
            base_color_images: s.base_color_images,
            by_name: s.by_name,
            by_texture_params: s.by_texture_params,
            by_fallback: s.by_fallback,
            material_textures_game: s.material_textures_game,
            material_textures_export: s.material_textures_export,
            material_textures_missing: s.material_textures_missing,
            draws: s.draws,
            skybox_draws: s.skybox_draws,
            instanced_draws: s.instanced_draws,
            instances: s.instances,
            lightmapped_texcoord2: s.lightmapped_texcoord2,
            lightmapped_texcoord1: s.lightmapped_texcoord1,
            unlit: s.unlit,
            lightmap_rule_differs_from_web: s.lightmap_rule_differs_from_web,
            probe_lit_by_game: s.probe_lit_by_game,
            lightmapped_unknown: s.lightmapped_unknown,
            mirrored: s.mirrored,
            triangles: s.triangles,
            vertices: s.vertices,
            shading: [a, b, c, d, e, f, 0, 0],
            skipped: s.skipped,
        }
    }
}

#[derive(Deserialize)]
struct SceneV3 {
    draws: Vec<DrawV3>,
    materials: Vec<MaterialV3>,
    textures: Vec<TextureV3>,
    chunks: Vec<Chunk>,
    lightmaps: Option<Lightmaps>,
    probes: Option<Probes>,
    sun: Option<Sun>,
    sky: Option<Sky>,
    skybox: Option<SkyboxV3>,
    post: Post,
    stats: StatsV3,
}

struct RawPack {
    map: Mmap,
    version: u32,
    contents: Contents,
}

impl RawPack {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        // SAFETY: pack files are immutable once written via atomic rename.
        let map = unsafe { Mmap::map(&file) }.with_context(|| format!("mapping {}", path.display()))?;
        ensure!(map.len() >= 16 && map[0..8] == MAGIC, "{} is not a valid pack", path.display());
        let version = u32::from_le_bytes(map[8..12].try_into().expect("4 bytes"));
        let table_len = u32::from_le_bytes(map[12..16].try_into().expect("4 bytes")) as usize;
        let table = map.get(16..16 + table_len).context("truncated pack table")?;
        let contents: Contents = postcard::from_bytes(table).context("reading pack table")?;
        Ok(Self { map, version, contents })
    }

    fn section(&self, kind: SectionKind) -> Option<&[u8]> {
        let s = self.contents.sections.iter().find(|s| s.kind == kind)?;
        Some(&self.map[s.offset as usize..(s.offset + s.len) as usize])
    }
}

pub struct UpgradeReport {
    pub maps_upgraded: usize,
    pub shared_packs_upgraded: usize,
    pub shared_report: Option<crate::shared_textures::SharedReport>,
    pub total_v3_bytes: u64,
    pub total_v4_bytes: u64,
}

/// Upgrades every v3 pack in `src_dir` into `dst_dir` (which may equal `src_dir` for in-place upgrade)
/// and then runs `--shared-textures` across `dst_dir` to deduplicate textures across all maps.
pub fn upgrade_dir(src_dir: &Path, dst_dir: &Path) -> Result<UpgradeReport> {
    std::fs::create_dir_all(dst_dir).with_context(|| format!("creating {}", dst_dir.display()))?;
    let mut map_files: Vec<_> = std::fs::read_dir(src_dir)
        .with_context(|| format!("listing {}", src_dir.display()))?
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("pack")).then_some(p)
        })
        .collect();
    map_files.sort();

    let mut maps_upgraded = 0usize;
    let mut total_v3_bytes = 0u64;
    let mut game_build = String::from("unknown");

    for src in &map_files {
        let name = src.file_name().expect("file name");
        let dst = dst_dir.join(name);
        let raw = RawPack::open(src)?;
        total_v3_bytes += std::fs::metadata(src)?.len();
        game_build = raw.contents.source.game_build.clone();
        if raw.version == nades_pack::VERSION {
            if src != &dst {
                std::fs::copy(src, &dst)?;
            }
            continue;
        }
        ensure!(raw.version == 3, "{}: expected pack format 3 or {}, found {}", src.display(), nades_pack::VERSION, raw.version);
        upgrade_map_pack(&raw, &dst)?;
        maps_upgraded += 1;
    }

    // Upgrade shared/effects.pack and shared/viewmodel.pack (identical section payloads, version 3 -> 4).
    let mut shared_packs_upgraded = 0usize;
    let shared_src_dir = src_dir.join("shared");
    let shared_dst_dir = dst_dir.join("shared");
    if shared_src_dir.is_dir() {
        std::fs::create_dir_all(&shared_dst_dir)?;
        for file in ["effects.pack", "viewmodel.pack"] {
            let src = shared_src_dir.join(file);
            if !src.is_file() {
                continue;
            }
            let dst = shared_dst_dir.join(file);
            let raw = RawPack::open(&src)?;
            if raw.version == nades_pack::VERSION {
                if src != dst {
                    std::fs::copy(&src, &dst)?;
                }
                continue;
            }
            ensure!(raw.version == 3 || raw.version == 4, "{}: expected format 3 or 4, found {}", src.display(), raw.version);
            let sections: Vec<(SectionKind, &[u8])> = raw
                .contents
                .sections
                .iter()
                .map(|s| (s.kind, &raw.map[s.offset as usize..(s.offset + s.len) as usize]))
                .collect();
            nades_pack::write(&dst, raw.contents.source.clone(), &sections)?;
            // Validate upgraded pack opens cleanly under v4.
            let opened = nades_pack::Pack::open(&dst)?;
            if file == "effects.pack" {
                let _ = opened.effects()?;
            } else {
                let _ = opened.view_models()?;
            }
            shared_packs_upgraded += 1;
        }
    }

    let shared_report = if !map_files.is_empty() {
        Some(crate::shared_textures::build(dst_dir, &game_build)?)
    } else {
        None
    };

    let total_v4_bytes = shared_report.as_ref().map_or(0, |r| r.total_after_bytes);
    Ok(UpgradeReport { maps_upgraded, shared_packs_upgraded, shared_report, total_v3_bytes, total_v4_bytes })
}

fn group_of(m: &Material) -> Group {
    match (&m.shading, m.alpha) {
        (Shading::Effects(_), _) => Group::Effects,
        (Shading::Unlit { additive: true }, _) | (_, AlphaMode::Blend) => Group::Blend,
        (_, AlphaMode::Opaque | AlphaMode::Mask { .. }) => Group::Opaque,
    }
}

fn read_f32s(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().expect("4 bytes"))).collect()
}

fn read_indices(bytes: &[u8], format: IndexFormat) -> Vec<u32> {
    match format {
        IndexFormat::U16 => bytes.chunks_exact(2).map(|c| u32::from(u16::from_le_bytes([c[0], c[1]]))).collect(),
        IndexFormat::U32 => bytes.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes"))).collect(),
    }
}

fn read_pos_local(bytes: &[u8]) -> Vec<Vec3> {
    bytes
        .chunks_exact(8)
        .map(|c| {
            let x = f32::from(i16::from_le_bytes([c[0], c[1]])) / 32767.0;
            let y = f32::from(i16::from_le_bytes([c[2], c[3]])) / 32767.0;
            let z = f32::from(i16::from_le_bytes([c[4], c[5]])) / 32767.0;
            Vec3::new(x, y, z).max(Vec3::splat(-1.0))
        })
        .collect()
}

fn upgrade_map_pack(raw: &RawPack, dst: &Path) -> Result<()> {
    let scene_bytes = raw.section(SectionKind::Scene).context("missing Scene section")?;
    let v3: SceneV3 = postcard::from_bytes(scene_bytes).context("decoding v3 Scene")?;
    let old_geo = raw.section(SectionKind::Geometry).unwrap_or_default();
    let old_tex = raw.section(SectionKind::Textures).unwrap_or_default();

    // 1. Rebuild Geometry with compact v4 vertex streams + spatial draw clustering.
    let mut new_geo = Geometry::default();
    let mut raw_cache: HashMap<Span, Span> = HashMap::new();
    let mut uv_cache: HashMap<Span, UvSpan> = HashMap::new();
    let mut lm_cache: HashMap<Span, Span> = HashMap::new();
    let mut paint_cache: HashMap<Span, Span> = HashMap::new();

    let copy_raw = |s: Span, cache: &mut HashMap<Span, Span>, geo: &mut Geometry| -> Span {
        *cache.entry(s).or_insert_with(|| geo.put(s.of(old_geo)))
    };
    let convert_uv = |s: Span, cache: &mut HashMap<Span, UvSpan>, geo: &mut Geometry| -> UvSpan {
        *cache.entry(s).or_insert_with(|| pack_uv(geo, &read_f32s(s.of(old_geo))))
    };
    let convert_lm = |s: Span, cache: &mut HashMap<Span, Span>, geo: &mut Geometry| -> Span {
        *cache.entry(s).or_insert_with(|| pack_lightmap_uv(geo, &read_f32s(s.of(old_geo))))
    };
    let convert_paint = |s: Span, cache: &mut HashMap<Span, Span>, geo: &mut Geometry| -> Span {
        *cache.entry(s).or_insert_with(|| {
            let bytes: Vec<u8> = read_f32s(s.of(old_geo)).into_iter().map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
            geo.put(&bytes)
        })
    };

    let converted_materials: Vec<Material> = v3.materials.into_iter().map(Material::from).collect();
    let materials = &converted_materials;
    let mut upgrade_draws = |draws: Vec<DrawV3>, cluster: bool| -> Vec<Draw> {
        let mut out = Vec::with_capacity(draws.len());
        for d in draws {
            let positions = copy_raw(d.positions, &mut raw_cache, &mut new_geo);
            let uv0 = convert_uv(d.uv0, &mut uv_cache, &mut new_geo);
            let uv1 = d.uv1.map(|s| convert_uv(s, &mut uv_cache, &mut new_geo));
            let lightmap = d.lightmap.map(|l| LightmapUv { uv: convert_lm(l.uv, &mut lm_cache, &mut new_geo), from: l.from });
            let frames = copy_raw(d.frames, &mut raw_cache, &mut new_geo);
            let colors = d.colors.map(|s| copy_raw(s, &mut raw_cache, &mut new_geo));
            let paint = d.paint.map(|s| convert_paint(s, &mut paint_cache, &mut new_geo));
            let group = group_of(&materials[d.material as usize]);
            let extent = (Vec3::from_array(d.bounds.max) - Vec3::from_array(d.bounds.min)).max_element();
            let tri_count = (d.index_count / 3) as usize;

            if cluster && group == Group::Opaque && d.instances.is_none() && tri_count >= CLUSTER_MIN_TRIS && (extent > CLUSTER_EXTENT || tri_count > CLUSTER_MAX_TRIS) {
                let world = Mat4::from_cols_array(&d.model);
                let pos_local = read_pos_local(d.positions.of(old_geo));
                let idx = read_indices(d.indices.of(old_geo), d.index_format);
                // v3 indices are ALREADY wound counter-clockwise in world space (mirrored=false).
                let clusters = cluster_triangles(world, &pos_local, &idx, false, d.index_format, &mut new_geo);
                for (ci, (indices, index_count, bounds)) in clusters.into_iter().enumerate() {
                    out.push(Draw {
                        name: format!("{}#{ci}", d.name),
                        model: d.model,
                        vertex_count: d.vertex_count,
                        positions,
                        uv0,
                        uv1,
                        lightmap,
                        frames,
                        colors,
                        paint,
                        indices,
                        index_format: d.index_format,
                        index_count,
                        instances: None,
                        material: d.material,
                        bounds,
                    });
                }
                continue;
            }

            let indices = copy_raw(d.indices, &mut raw_cache, &mut new_geo);
            if cluster
                && group == Group::Opaque
                && extent > INST_CLUSTER_EXTENT
                && let Some(inst) = d.instances
                && inst.count as usize > INST_CLUSTER_MIN
            {
                let world = Mat4::from_cols_array(&d.model);
                let pos_local = read_pos_local(d.positions.of(old_geo));
                let (lo, hi) = pos_local.iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(lo, hi), &p| (lo.min(p), hi.max(p)));
                let mats: Vec<Mat4> = inst
                    .transforms
                    .of(old_geo)
                    .chunks_exact(64)
                    .map(|c| {
                        let arr: [f32; 16] = std::array::from_fn(|k| f32::from_le_bytes(c[k * 4..k * 4 + 4].try_into().expect("4 bytes")));
                        Mat4::from_cols_array(&arr)
                    })
                    .collect();
                let clusters = cluster_instances(world, lo, hi, mats, &mut new_geo);
                for (ci, (cinst, bounds)) in clusters.into_iter().enumerate() {
                    out.push(Draw {
                        name: format!("{}#i{ci}", d.name),
                        model: d.model,
                        vertex_count: d.vertex_count,
                        positions,
                        uv0,
                        uv1,
                        lightmap,
                        frames,
                        colors,
                        paint,
                        indices,
                        index_format: d.index_format,
                        index_count: d.index_count,
                        instances: Some(cinst),
                        material: d.material,
                        bounds,
                    });
                }
                continue;
            }

            let instances = d.instances.map(|inst| Instances { count: inst.count, transforms: copy_raw(inst.transforms, &mut raw_cache, &mut new_geo) });
            out.push(Draw {
                name: d.name,
                model: d.model,
                vertex_count: d.vertex_count,
                positions,
                uv0,
                uv1,
                lightmap,
                frames,
                colors,
                paint,
                indices,
                index_format: d.index_format,
                index_count: d.index_count,
                instances,
                material: d.material,
                bounds: d.bounds,
            });
        }
        out
    };

    let map_draws = upgrade_draws(v3.draws, true);
    let skybox = v3.skybox.map(|k| Skybox {
        draws: upgrade_draws(k.draws, false),
        lightmaps: k.lightmaps,
        scale: k.scale,
        origin: k.origin,
        reference: k.reference,
        gradient_fog: k.gradient_fog,
    });
    new_geo.bytes.resize(align_up(new_geo.bytes.len() as u64, nades_pack::ALIGN) as usize, 0);

    // 2. Drop unused baked-shadow mips 1.. (when not sampled by anything else) + exact content-hash dedupe.
    let lightmaps_iter = || [v3.lightmaps, skybox.as_ref().and_then(|k| k.lightmaps)].into_iter().flatten();
    let shadow_set: HashSet<u32> = lightmaps_iter().filter_map(|l| l.shadows).collect();
    let other_set: HashSet<u32> = converted_materials
        .iter()
        .flat_map(Material::textures)
        .chain(v3.sky.map(|s| s.texture))
        .chain(v3.probes.iter().flat_map(|p| [Some(p.irradiance), p.shadows]).flatten())
        .chain(lightmaps_iter().flat_map(|l| [Some(l.irradiance), l.directional]).flatten())
        .collect();

    let mut by_content: HashMap<[u64; 2], u32> = HashMap::new();
    let mut kept_orig: Vec<(usize, Texture)> = Vec::new();
    let mut remap_idx: Vec<u32> = Vec::with_capacity(v3.textures.len());

    for (i, t3) in v3.textures.iter().enumerate() {
        let trim_shadow = shadow_set.contains(&(i as u32)) && !other_set.contains(&(i as u32)) && t3.mips.len() > 1;
        let mips: Vec<Mip> = if trim_shadow { t3.mips[..1].to_vec() } else { t3.mips.clone() };
        let base = v3.chunks[t3.chunk as usize].offset;
        let t = Texture {
            name: t3.name.clone(),
            format: t3.format,
            srgb: t3.srgb,
            semantic: t3.semantic,
            width: t3.width,
            height: t3.height,
            layers: t3.layers,
            volume: t3.volume,
            storage: TextureStorage::Local { chunk: 0 },
            mips,
            source: t3.source.clone(),
        };
        let key = texture_key(
            &t,
            t.mips.iter().map(|m| &old_tex[(base + m.offset) as usize..(base + m.offset + m.len()) as usize]),
        );
        let mapped = *by_content.entry(key).or_insert_with(|| {
            let pos = kept_orig.len() as u32;
            kept_orig.push((i, t));
            pos
        });
        remap_idx.push(mapped);
    }

    // Sort kept textures largest-first for upload order.
    let mut order: Vec<usize> = (0..kept_orig.len()).collect();
    order.sort_by(|&a, &b| kept_orig[b].1.bytes().cmp(&kept_orig[a].1.bytes()).then_with(|| kept_orig[a].1.name.cmp(&kept_orig[b].1.name)));
    let mut sorted_pos = vec![0u32; order.len()];
    for (to, &from) in order.iter().enumerate() {
        sorted_pos[from] = to as u32;
    }
    let final_remap: Vec<u32> = remap_idx.into_iter().map(|i| sorted_pos[i as usize]).collect();

    let mut new_textures: Vec<Texture> = order.iter().map(|&idx| kept_orig[idx].1.clone()).collect();
    let new_chunks = assign_chunks(&mut new_textures, CHUNK_TARGET);
    let new_tex_len = new_chunks.last().map_or(0, |c| c.offset + c.len) as usize;
    let mut new_tex_section = vec![0u8; new_tex_len];

    for (new_i, &k_idx) in order.iter().enumerate() {
        let orig_i = kept_orig[k_idx].0;
        let orig_t = &v3.textures[orig_i];
        let src_base = v3.chunks[orig_t.chunk as usize].offset;
        let dst_t = &new_textures[new_i];
        let dst_base = new_chunks[dst_t.local_chunk().expect("local") as usize].offset;
        for (dm, sm) in dst_t.mips.iter().zip(&orig_t.mips) {
            let d0 = (dst_base + dm.offset) as usize;
            let s0 = (src_base + sm.offset) as usize;
            let n = dm.len() as usize;
            new_tex_section[d0..d0 + n].copy_from_slice(&old_tex[s0..s0 + n]);
        }
    }

    let mut new_materials = converted_materials;
    for m in &mut new_materials {
        m.remap_textures(|i| final_remap[i as usize]);
    }
    let remap_lm = |l: Lightmaps| Lightmaps {
        irradiance: final_remap[l.irradiance as usize],
        directional: l.directional.map(|t| final_remap[t as usize]),
        shadows: l.shadows.map(|t| final_remap[t as usize]),
        ..l
    };
    let lightmaps = v3.lightmaps.map(remap_lm);
    let probes = v3.probes.map(|p| Probes {
        irradiance: final_remap[p.irradiance as usize],
        shadows: p.shadows.map(|t| final_remap[t as usize]),
        ..p
    });
    let sky = v3.sky.map(|s| Sky { texture: final_remap[s.texture as usize], ..s });
    let skybox = skybox.map(|k| Skybox { lightmaps: k.lightmaps.map(remap_lm), ..k });

    // Recompute stats reflecting clustered draws.
    let mut stats = Stats::from(v3.stats);
    stats.draws = map_draws.len() as u32;
    stats.skybox_draws = skybox.as_ref().map_or(0, |k| k.draws.len() as u32);
    let all_draws: Vec<&Draw> = map_draws.iter().chain(skybox.iter().flat_map(|k| k.draws.iter())).collect();
    stats.instanced_draws = all_draws.iter().filter(|d| d.instances.is_some()).count() as u32;
    stats.instances = all_draws.iter().filter_map(|d| d.instances.map(|i| i.count)).sum();
    stats.lightmapped_texcoord2 = all_draws.iter().filter(|d| d.lightmap.is_some_and(|l| l.from == UvSet::Texcoord2)).count() as u32;
    stats.lightmapped_texcoord1 = all_draws.iter().filter(|d| d.lightmap.is_some_and(|l| l.from == UvSet::Texcoord1)).count() as u32;
    stats.unlit = all_draws.iter().filter(|d| d.lightmap.is_none()).count() as u32;
    stats.triangles = all_draws.iter().map(|d| d.triangles()).sum();

    let scene = Scene {
        draws: map_draws,
        materials: new_materials,
        textures: new_textures,
        chunks: new_chunks,
        lightmaps,
        probes,
        env_maps: None,
        lights: Vec::new(),
        sun: v3.sun,
        sky,
        skybox,
        post: v3.post,
        stats,
    };
    if let Err(e) = scene.validate(new_geo.bytes.len() as u64, new_tex_section.len() as u64) {
        bail!("upgraded {} scene invalid: {e}", dst.display());
    }

    let out_scene = scene.to_bytes();
    let mut sections: Vec<(SectionKind, &[u8])> = vec![
        (SectionKind::Scene, &out_scene),
        (SectionKind::Geometry, &new_geo.bytes),
        (SectionKind::Textures, &new_tex_section),
    ];
    if let Some(c) = raw.section(SectionKind::Collider) {
        sections.push((SectionKind::Collider, c));
    }
    if let Some(gc) = raw.section(SectionKind::GrenadeCollider) {
        sections.push((SectionKind::GrenadeCollider, gc));
    }
    nades_pack::write(dst, raw.contents.source.clone(), &sections).with_context(|| format!("writing {}", dst.display()))?;
    Ok(())
}

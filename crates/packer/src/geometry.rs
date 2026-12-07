//! The export's nodes and primitives as the pack's draws, and the Geometry section their spans point into.
//!
//! Each glTF primitive's streams are converted once into the layouts `nades_pack::scene` documents (snorm16 × 4
//! positions with w = 1, f32 × 2 coordinates, snorm8 normals and tangents, unorm8 colours, f32 × 4 vertex paint, the
//! export's own u16 or u32 indices), and every node that draws it points at the same spans. A node's world matrix is
//! its parents' times its own. Mirroring transforms get the primitive's triangles reversed, so every draw's front
//! faces are counter-clockwise.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use anyhow::{Context as _, Result, bail, ensure};
use glam::{Mat4, Vec3};
use nades_pack::scene::{Bounds, Draw, IndexFormat, Instances, LightmapUv, QUANTIZED_UV_MAX_SPAN, SPAN_ALIGN, Span, UvEncoding, UvSet, UvSpan, align_up};

use crate::gltf::{Component, Document, Elements, elements};

/// Where a material's draws go in the order: opaque and alpha-tested, blended, then csgo_effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Opaque,
    Blend,
    Effects,
}

/// The Geometry section as it is built: each span starts on a `SPAN_ALIGN` boundary.
#[derive(Default)]
pub struct Geometry {
    pub bytes: Vec<u8>,
}

impl Geometry {
    pub fn put(&mut self, data: &[u8]) -> Span {
        self.bytes.resize(align_up(self.bytes.len() as u64, SPAN_ALIGN) as usize, 0);
        let span = Span { offset: self.bytes.len() as u64, len: data.len() as u64 };
        self.bytes.extend_from_slice(data);
        span
    }
}

/// Lightmap coordinates lie in the atlas: [0, 1], within the web view's tolerance. A NaN is outside it.
fn outside_atlas(x: f32) -> bool {
    !(-0.001..=1.001).contains(&x)
}

/// The web view's own test, as `mapModel.ts` writes it (a NaN passes there).
#[allow(clippy::manual_range_contains)]
fn web_outside_atlas(x: f32) -> bool {
    x < -0.001 || x > 1.001
}

/// Which attribute holds a primitive's lightmap coordinates, by the web view's rule (show-me-the-nades
/// `mapModel.ts`, `lightmapCoordinates`): TEXCOORD_2 when present, otherwise TEXCOORD_1 when every coordinate lies in
/// the atlas. `texcoord1` is its coordinates, u and v interleaved.
pub fn lightmap_set(has_texcoord2: bool, texcoord1: Option<&[f32]>) -> Option<UvSet> {
    if has_texcoord2 {
        return Some(UvSet::Texcoord2);
    }
    texcoord1.filter(|uv| !uv.iter().copied().any(outside_atlas)).map(|_| UvSet::Texcoord1)
}

/// The web view's own decision, which looks at one vertex in `max(1, floor(count / 256))`: the pack checks every
/// coordinate instead and reports where the two differ.
pub fn web_lightmap_set(has_texcoord2: bool, texcoord1: Option<&[f32]>) -> Option<UvSet> {
    if has_texcoord2 {
        return Some(UvSet::Texcoord2);
    }
    let uv = texcoord1?;
    let count = uv.len() / 2;
    let step = (count / 256).max(1);
    (0..count).step_by(step).all(|i| !web_outside_atlas(uv[2 * i]) && !web_outside_atlas(uv[2 * i + 1])).then_some(UvSet::Texcoord1)
}

/// A primitive's streams in the Geometry section, shared by every node that draws it.
#[derive(Clone)]
struct Streams {
    vertex_count: u32,
    positions: Span,
    uv0: UvSpan,
    uv1: Option<UvSpan>,
    lightmap: Option<LightmapUv>,
    frames: Span,
    colors: Option<Span>,
    paint: Option<Span>,
    indices: Span,
    /// The same triangles wound the other way, made when a mirroring transform first needs them.
    reversed: Option<Span>,
    index_format: IndexFormat,
    index_count: u32,
    /// The positions' box before the node's transform.
    min: Vec3,
    max: Vec3,
    /// Dequantized local positions, kept for spatial draw clustering.
    pos_local: Vec<Vec3>,
    /// The raw indices, kept to reverse or spatially cluster them on demand.
    index_data: Vec<u32>,
    /// A skinned primitive's own placement, its vertices posed by its skin and quantized afresh.
    model: Option<Mat4>,
}

/// The draws, the Geometry section and what was counted on the way.
pub struct Draws {
    pub draws: Vec<Draw>,
    pub skipped: BTreeMap<String, u32>,
    pub texcoord2: u32,
    pub texcoord1: u32,
    pub unlit: u32,
    pub web_differs: u32,
    pub mirrored: u32,
    pub missing_uv0: u32,
    /// Primitives without NORMAL or TANGENT, given an up normal or a tangent across it.
    pub missing_frames: u32,
    /// Primitives the game says are not lightmapped though a UV set would pass for lightmap coordinates, and
    /// primitives of a mesh the game said nothing about.
    pub probe_lit_by_game: u32,
    pub lightmapped_unknown: u32,
    pub texcoord2_outside: u32,
}

/// What the game says of a mesh (by the export's mesh name): lightmapped, lit by probes, or nothing known.
pub type Lightmapped<'a> = &'a dyn Fn(&str) -> Option<bool>;

pub(crate) fn floats_le(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Encodes `uv` (`f32 × 2` interleaved) as quantized `unorm16 × 2` (4 B/vert) when both axes fit
/// within `QUANTIZED_UV_MAX_SPAN`, otherwise falls back to `f32 × 2` (8 B/vert).
pub(crate) fn pack_uv(geometry: &mut Geometry, uv: &[f32]) -> UvSpan {
    let (mut min_u, mut max_u) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_v, mut max_v) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut all_finite = true;
    for pair in uv.chunks_exact(2) {
        let (u, v) = (pair[0], pair[1]);
        if !u.is_finite() || !v.is_finite() {
            all_finite = false;
            break;
        }
        min_u = min_u.min(u);
        max_u = max_u.max(u);
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    let span_u = max_u - min_u;
    let span_v = max_v - min_v;
    if all_finite && !uv.is_empty() && span_u <= QUANTIZED_UV_MAX_SPAN && span_v <= QUANTIZED_UV_MAX_SPAN {
        let inv_u = if span_u > 0.0 { 65535.0 / span_u } else { 0.0 };
        let inv_v = if span_v > 0.0 { 65535.0 / span_v } else { 0.0 };
        let mut bytes = Vec::with_capacity(uv.len() * 2);
        for pair in uv.chunks_exact(2) {
            let qu = ((pair[0] - min_u) * inv_u).round().clamp(0.0, 65535.0) as u16;
            let qv = ((pair[1] - min_v) * inv_v).round().clamp(0.0, 65535.0) as u16;
            bytes.extend_from_slice(&qu.to_le_bytes());
            bytes.extend_from_slice(&qv.to_le_bytes());
        }
        UvSpan { span: geometry.put(&bytes), encoding: UvEncoding::Unorm16 { offset: [min_u, min_v], scale: [span_u, span_v] } }
    } else {
        UvSpan { span: geometry.put(&floats_le(uv)), encoding: UvEncoding::Float32 }
    }
}

/// Encodes lightmap coordinates in `[0, 1]` as `unorm16 × 2` (4 B/vert; 1/8th texel precision at 8192²).
pub(crate) fn pack_lightmap_uv(geometry: &mut Geometry, uv: &[f32]) -> Span {
    let mut bytes = Vec::with_capacity(uv.len() * 2);
    for pair in uv.chunks_exact(2) {
        let qu = (pair[0].clamp(0.0, 1.0) * 65535.0).round() as u16;
        let qv = (pair[1].clamp(0.0, 1.0) * 65535.0).round() as u16;
        bytes.extend_from_slice(&qu.to_le_bytes());
        bytes.extend_from_slice(&qv.to_le_bytes());
    }
    geometry.put(&bytes)
}

/// Encodes vertex paint (`_TEXCOORD_4`) in `[0, 1]` as `unorm8 × 4` (4 B/vert, −75% vs f32×4).
fn pack_paint(geometry: &mut Geometry, e: &Elements) -> Span {
    let bytes: Vec<u8> = match (e.component, e.normalized) {
        (Component::U8, true) => e.bytes.clone(),
        _ => e.floats().iter().map(|&c| (c.clamp(0.0, 1.0) * 255.0).round() as u8).collect(),
    };
    geometry.put(&bytes)
}

fn indices_le(indices: &[u32], format: IndexFormat) -> Vec<u8> {
    match format {
        IndexFormat::U16 => indices.iter().flat_map(|&i| (i as u16).to_le_bytes()).collect(),
        IndexFormat::U32 => indices.iter().flat_map(|&i| i.to_le_bytes()).collect(),
    }
}

/// A float in [-1, 1] as snorm8, the way the GPU reads it back (×127).
fn snorm8(x: f32) -> u8 {
    (x.clamp(-1.0, 1.0) * 127.0).round() as i8 as u8
}

/// A primitive's normals and tangents as snorm8 × 4 each, interleaved: the export's own bytes where it stores them as
/// normalized bytes (it does), converted otherwise; an up normal and a tangent across it where a stream is missing.
fn frames(normals: Option<&Elements>, tangents: Option<&Elements>, count: usize) -> Vec<u8> {
    let bytes_of = |e: Option<&Elements>, components: usize, missing: [f32; 4]| -> Vec<[u8; 4]> {
        match e {
            Some(e) if e.component == Component::I8 && e.normalized => e.bytes.chunks_exact(e.components).map(|c| std::array::from_fn(|k| if k < components { c[k] } else { 0 })).collect(),
            Some(e) => e.floats().chunks_exact(e.components).map(|c| std::array::from_fn(|k| if k < components { snorm8(c[k]) } else { 0 })).collect(),
            None => vec![missing.map(snorm8); count],
        }
    };
    let n = bytes_of(normals, 3, [0.0, 1.0, 0.0, 0.0]);
    let mut t = bytes_of(tangents, 4, [1.0, 0.0, 0.0, 1.0]);
    // the handedness is ±1 exactly: a stored 0 (no tangent) reads as right-handed
    for tangent in &mut t {
        tangent[3] = if (tangent[3] as i8) < 0 { snorm8(-1.0) } else { snorm8(1.0) };
    }
    n.iter().zip(&t).flat_map(|(n, t)| n.iter().chain(t.iter()).copied()).collect()
}

/// What [`streams`] noticed about a primitive besides its streams.
#[derive(Default)]
struct Noticed {
    web_differs: bool,
    missing_uv0: bool,
    missing_frames: bool,
    probe_lit_by_game: bool,
    lightmapped_unknown: bool,
    texcoord2_outside: bool,
}

/// Reads one primitive into the Geometry section, or says why it cannot be represented. Its lightmap coordinates are
/// the web view's choice, unless the game says the mesh is not lightmapped.
fn streams(doc: &Document, buffers: &[Cow<'_, [u8]>], mesh: usize, primitive: usize, geometry: &mut Geometry, lightmapped: Lightmapped, skin: Option<&[Mat4]>) -> Result<Result<(Streams, Noticed), String>> {
    let p = &doc.meshes[mesh].primitives[primitive];
    let mode = p.mode.unwrap_or(4);
    if mode != 4 {
        return Ok(Err(format!("primitive mode {mode} (only triangle lists are drawn)")));
    }
    let position = *p.attributes.get("POSITION").context("a primitive without POSITION")?;
    let positions = elements(doc, buffers, position).with_context(|| format!("mesh {mesh} primitive {primitive} POSITION"))?;
    if positions.component != Component::I16 || !positions.normalized || positions.components != 3 {
        return Ok(Err(format!("POSITION as {:?}×{} (normalized {}): only the export's quantized snorm16 positions are read", positions.component, positions.components, positions.normalized)));
    }
    let count = positions.count;
    let mut shorts = positions.shorts();
    let mut model = None;
    let mut normals = attribute_of(doc, buffers, p, "NORMAL", 3, count).with_context(|| format!("mesh {mesh} primitive {primitive}"))?;
    let mut tangents = attribute_of(doc, buffers, p, "TANGENT", 4, count).with_context(|| format!("mesh {mesh} primitive {primitive}"))?;
    if let Some(joints) = skin {
        let posed = pose(doc, buffers, p, joints, &shorts, normals.as_ref(), tangents.as_ref(), count).with_context(|| format!("mesh {mesh} primitive {primitive} skin"))?;
        shorts = posed.shorts;
        model = Some(posed.model);
        normals = Some(posed.normals);
        tangents = Some(posed.tangents);
    }
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let mut pos_local = Vec::with_capacity(count);
    for v in shorts.chunks_exact(3) {
        let at = (Vec3::new(f32::from(v[0]), f32::from(v[1]), f32::from(v[2])) / 32767.0).max(Vec3::splat(-1.0));
        pos_local.push(at);
        min = min.min(at);
        max = max.max(at);
    }
    let attribute = |name: &str, components: usize| -> Result<Option<Elements>> {
        let Some(&index) = p.attributes.get(name) else { return Ok(None) };
        let e = elements(doc, buffers, index).with_context(|| format!("mesh {mesh} primitive {primitive} {name}"))?;
        ensure!(e.components == components && e.count == count, "mesh {mesh} primitive {primitive}: {name} is not {count} of {components} components");
        Ok(Some(e))
    };
    let coordinates = |name: &str| -> Result<Option<Vec<f32>>> { Ok(attribute(name, 2)?.map(|e| e.floats())) };
    let uv0 = coordinates("TEXCOORD_0")?;
    let missing_uv0 = uv0.is_none();
    let has_texcoord2 = p.attributes.contains_key("TEXCOORD_2");
    let texcoord1 = coordinates("TEXCOORD_1")?;
    let uv0 = uv0.unwrap_or_else(|| vec![0.0; count * 2]);
    let rule = lightmap_set(has_texcoord2, texcoord1.as_deref());
    let game = doc.meshes[mesh].name.as_deref().and_then(lightmapped);
    let set = if game == Some(false) { None } else { rule };
    let noticed = Noticed {
        web_differs: rule != web_lightmap_set(has_texcoord2, texcoord1.as_deref()),
        probe_lit_by_game: game == Some(false) && rule.is_some(),
        lightmapped_unknown: game.is_none(),
        ..Noticed::default()
    };
    let missing_frames = normals.is_none() || tangents.is_none();
    let colors = attribute("COLOR_0", 4)?;
    let paint = attribute("_TEXCOORD_4", 4)?;
    let indices = match p.indices {
        Some(index) => {
            let e = elements(doc, buffers, index).with_context(|| format!("mesh {mesh} primitive {primitive} indices"))?;
            let format = if e.component == Component::U32 { IndexFormat::U32 } else { IndexFormat::U16 };
            (e.integers()?, format)
        }
        None => ((0..count as u32).collect(), if count <= 1 << 16 { IndexFormat::U16 } else { IndexFormat::U32 }),
    };
    let (index_data, index_format) = indices;
    if index_data.is_empty() || index_data.len() % 3 != 0 {
        return Ok(Err(format!("{} indices: not whole triangles", index_data.len())));
    }
    if let Some(&bad) = index_data.iter().find(|&&i| i as usize >= count) {
        return Ok(Err(format!("index {bad} past the primitive's {count} vertices")));
    }

    // snorm16 × 4 with w = 32767, so the attribute reads as (x, y, z, 1)
    let positions = geometry.put(&shorts.chunks_exact(3).flat_map(|v| [v[0], v[1], v[2], i16::MAX]).flat_map(i16::to_le_bytes).collect::<Vec<u8>>());
    let uv0 = pack_uv(geometry, &uv0);
    let uv1 = texcoord1.as_deref().map(|uv| pack_uv(geometry, uv));
    let mut texcoord2_outside = false;
    let lightmap = match set {
        Some(UvSet::Texcoord2) => {
            let tc2 = coordinates("TEXCOORD_2")?.expect("present");
            texcoord2_outside = tc2.iter().copied().any(outside_atlas);
            Some(LightmapUv { uv: pack_lightmap_uv(geometry, &tc2), from: UvSet::Texcoord2 })
        }
        Some(UvSet::Texcoord1) => {
            let tc1 = texcoord1.as_deref().expect("TEXCOORD_1 is present");
            Some(LightmapUv { uv: pack_lightmap_uv(geometry, tc1), from: UvSet::Texcoord1 })
        }
        None => None,
    };
    let frames = geometry.put(&frames(normals.as_ref(), tangents.as_ref(), count));
    let colors = colors.map(|e| {
        let bytes: Vec<u8> = match (e.component, e.normalized) {
            (Component::U8, true) => e.bytes.clone(),
            _ => e.floats().iter().map(|&c| (c.clamp(0.0, 1.0) * 255.0).round() as u8).collect(),
        };
        geometry.put(&bytes)
    });
    let paint = paint.map(|e| pack_paint(geometry, &e));
    let indices = geometry.put(&indices_le(&index_data, index_format));
    let streams = Streams {
        vertex_count: count as u32,
        positions,
        uv0,
        uv1,
        lightmap,
        frames,
        colors,
        paint,
        indices,
        reversed: None,
        index_format,
        index_count: index_data.len() as u32,
        min,
        max,
        pos_local,
        index_data,
        model,
    };
    Ok(Ok((streams, Noticed { missing_uv0, missing_frames, texcoord2_outside, ..noticed })))
}

/// A vertex attribute of `components` components for `count` vertices, or none.
fn attribute_of(doc: &Document, buffers: &[Cow<'_, [u8]>], p: &crate::gltf::Primitive, name: &str, components: usize, count: usize) -> Result<Option<Elements>> {
    let Some(&index) = p.attributes.get(name) else { return Ok(None) };
    let e = elements(doc, buffers, index).with_context(|| name.to_string())?;
    ensure!(e.components == components && e.count == count, "{name} is not {count} of {components} components");
    Ok(Some(e))
}

/// A skinned primitive in its bind pose, quantized afresh.
struct Posed {
    shorts: Vec<i16>,
    model: Mat4,
    normals: Elements,
    tangents: Elements,
}

/// Places a skinned primitive's vertices by its skin (`joints`: each joint's world matrix × its inverse bind matrix),
/// weighted by JOINTS_0 and WEIGHTS_0, as glTF skins them; then quantizes the posed positions into snorm16 again with
/// a model matrix of their own, and turns the normals and tangents with the blended joints.
#[allow(clippy::too_many_arguments)]
fn pose(doc: &Document, buffers: &[Cow<'_, [u8]>], p: &crate::gltf::Primitive, joints: &[Mat4], shorts: &[i16], normals: Option<&Elements>, tangents: Option<&Elements>, count: usize) -> Result<Posed> {
    let indices = attribute_of(doc, buffers, p, "JOINTS_0", 4, count)?.context("a skinned primitive without JOINTS_0")?;
    let weights = attribute_of(doc, buffers, p, "WEIGHTS_0", 4, count)?.context("a skinned primitive without WEIGHTS_0")?.floats();
    let indices = indices.floats();
    let normal_floats = normals.map(Elements::floats);
    let tangent_floats = tangents.map(Elements::floats);
    let mut positions = Vec::with_capacity(count);
    let mut posed_normals = Vec::with_capacity(count * 3);
    let mut posed_tangents = Vec::with_capacity(count * 4);
    for v in 0..count {
        let mut m = Mat4::ZERO;
        for k in 0..4 {
            let w = weights[v * 4 + k];
            if w > 0.0 {
                let j = indices[v * 4 + k] as usize;
                m += *joints.get(j).with_context(|| format!("joint {j} of {}", joints.len()))? * w;
            }
        }
        let at = Vec3::new(f32::from(shorts[v * 3]), f32::from(shorts[v * 3 + 1]), f32::from(shorts[v * 3 + 2])) / 32767.0;
        positions.push(m.transform_point3(at));
        let n = normal_floats.as_ref().map_or(Vec3::Y, |n| Vec3::from_slice(&n[v * 3..v * 3 + 3]));
        posed_normals.extend(m.transform_vector3(n).normalize_or_zero().to_array());
        let t = tangent_floats.as_ref().map_or([1.0, 0.0, 0.0, 1.0], |t| [t[v * 4], t[v * 4 + 1], t[v * 4 + 2], t[v * 4 + 3]]);
        let turned = m.transform_vector3(Vec3::new(t[0], t[1], t[2])).normalize_or_zero();
        posed_tangents.extend([turned.x, turned.y, turned.z, t[3]]);
    }
    let (lo, hi) = positions.iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    let centre = (lo + hi) * 0.5;
    let half = ((hi - lo) * 0.5).max(Vec3::splat(1e-6));
    let shorts = positions.iter().flat_map(|p| (((*p - centre) / half) * 32767.0).round().clamp(Vec3::splat(-32767.0), Vec3::splat(32767.0)).to_array().map(|c| c as i16)).collect();
    let floats = |values: Vec<f32>, components: usize| Elements { bytes: values.iter().flat_map(|f| f.to_le_bytes()).collect(), component: Component::F32, components, normalized: false, count };
    Ok(Posed { shorts, model: Mat4::from_translation(centre) * Mat4::from_scale(half), normals: floats(posed_normals, 3), tangents: floats(posed_tangents, 4) })
}

/// Each joint's world matrix × its inverse bind matrix, for skin `skin`; `worlds` is every node's world matrix.
fn joint_matrices(doc: &Document, buffers: &[Cow<'_, [u8]>], skin: usize, worlds: &HashMap<usize, Mat4>) -> Result<Vec<Mat4>> {
    let s = doc.skins.get(skin).with_context(|| format!("no skin {skin}"))?;
    let inverse: Vec<Mat4> = match s.inverse_bind_matrices {
        Some(a) => elements(doc, buffers, a)?.floats().chunks_exact(16).map(Mat4::from_cols_slice).collect(),
        None => vec![Mat4::IDENTITY; s.joints.len()],
    };
    ensure!(inverse.len() == s.joints.len(), "skin {skin}: {} inverse bind matrices for {} joints", inverse.len(), s.joints.len());
    Ok(s.joints.iter().zip(inverse).map(|(j, ib)| worlds.get(j).copied().unwrap_or(Mat4::IDENTITY) * ib).collect())
}

/// An instanced node's per-instance transforms (translation × rotation × scale), or none.
fn instance_transforms(doc: &Document, buffers: &[Cow<'_, [u8]>], node: usize) -> Result<Option<Vec<Mat4>>> {
    let Some(instancing) = doc.nodes[node].instancing() else { return Ok(None) };
    let read = |name: &str, components: usize| -> Result<Option<Vec<f32>>> {
        let Some(&index) = instancing.attributes.get(name) else { return Ok(None) };
        let e = elements(doc, buffers, index).with_context(|| format!("node {node} instance {name}"))?;
        ensure!(e.components == components, "node {node}: instance {name} has {} components", e.components);
        Ok(Some(e.floats()))
    };
    let (t, r, s) = (read("TRANSLATION", 3)?, read("ROTATION", 4)?, read("SCALE", 3)?);
    let count = [t.as_ref().map(|v| v.len() / 3), r.as_ref().map(|v| v.len() / 4), s.as_ref().map(|v| v.len() / 3)].into_iter().flatten().max().unwrap_or(0);
    for (name, len) in [("TRANSLATION", t.as_ref().map(|v| v.len() / 3)), ("ROTATION", r.as_ref().map(|v| v.len() / 4)), ("SCALE", s.as_ref().map(|v| v.len() / 3))] {
        ensure!(len.is_none_or(|n| n == count), "node {node}: instance {name} has {len:?} entries of {count}");
    }
    Ok(Some(
        (0..count)
            .map(|i| {
                let translation = t.as_ref().map_or(Vec3::ZERO, |t| Vec3::from_slice(&t[i * 3..i * 3 + 3]));
                let rotation = r.as_ref().map_or(glam::Quat::IDENTITY, |r| glam::Quat::from_slice(&r[i * 4..i * 4 + 4]));
                let scale = s.as_ref().map_or(Vec3::ONE, |s| Vec3::from_slice(&s[i * 3..i * 3 + 3]));
                Mat4::from_scale_rotation_translation(scale, rotation, translation)
            })
            .collect(),
    ))
}

/// The box around `min..max` after each of `transforms`.
fn world_bounds(min: Vec3, max: Vec3, transforms: impl Iterator<Item = Mat4>) -> Bounds {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for m in transforms {
        for corner in 0..8 {
            let c = Vec3::new(if corner & 1 == 0 { min.x } else { max.x }, if corner & 2 == 0 { min.y } else { max.y }, if corner & 4 == 0 { min.z } else { max.z });
            let w = m.transform_point3(c);
            lo = lo.min(w);
            hi = hi.max(w);
        }
    }
    Bounds { min: lo.to_array(), max: hi.to_array() }
}

/// Every node in the default scene with its world matrix, parents before children, in the export's order.
pub fn walk(doc: &Document) -> Result<Vec<(usize, Mat4)>> {
    let scene = doc.scenes.get(doc.scene.unwrap_or(0)).context("the glb has no scene")?;
    let mut out = Vec::new();
    let mut stack: Vec<(usize, Mat4, usize)> = scene.nodes.iter().rev().map(|&n| (n, Mat4::IDENTITY, 0)).collect();
    while let Some((node, parent, depth)) = stack.pop() {
        ensure!(depth < 256, "the node hierarchy is deeper than 256 (a cycle?)");
        let n = doc.nodes.get(node).with_context(|| format!("no node {node}"))?;
        let world = parent * n.local();
        out.push((node, world));
        stack.extend(n.children.iter().rev().map(|&c| (c, world, depth + 1)));
    }
    Ok(out)
}

/// World-space spatial extent (metres; 12 m ≈ 472 Hammer units) above which opaque draws are split
/// into spatial clusters for frustum culling and tighter per-slot probe volume overlap.
pub(crate) const CLUSTER_EXTENT: f32 = 12.0;
pub(crate) const CLUSTER_MAX_TRIS: usize = 4096;
pub(crate) const CLUSTER_MIN_TRIS: usize = 384;
const CLUSTER_LEAF_TRIS: usize = 256;
pub(crate) const INST_CLUSTER_EXTENT: f32 = 14.0;
pub(crate) const INST_CLUSTER_MIN: usize = 8;

/// Splits a large non-instanced opaque/alpha-test draw into tight spatial clusters by recursively
/// partitioning its triangles along the longest centroid axis. Every cluster shares the exact same
/// vertex streams (zero vertex duplication) and gets its own tight world-space `Bounds` and index slice.
pub(crate) fn cluster_triangles(
    world: Mat4,
    pos_local: &[Vec3],
    index_data: &[u32],
    mirrored: bool,
    index_format: IndexFormat,
    geometry: &mut Geometry,
) -> Vec<(Span, u32, Bounds)> {
    let tri_count = index_data.len() / 3;
    let world_pos: Vec<Vec3> = pos_local.iter().map(|&p| world.transform_point3(p)).collect();
    let mut tris: Vec<([u32; 3], Vec3)> = Vec::with_capacity(tri_count);
    for t in index_data.chunks_exact(3) {
        let tri = if mirrored { [t[0], t[2], t[1]] } else { [t[0], t[1], t[2]] };
        let c = (world_pos[tri[0] as usize] + world_pos[tri[1] as usize] + world_pos[tri[2] as usize]) * (1.0 / 3.0);
        tris.push((tri, c));
    }

    fn split(slice: &mut [([u32; 3], Vec3)], world_pos: &[Vec3], index_format: IndexFormat, geometry: &mut Geometry, out: &mut Vec<(Span, u32, Bounds)>) {
        let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        let (mut clo, mut chi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for &(tri, c) in slice.iter() {
            clo = clo.min(c);
            chi = chi.max(c);
            for &vi in &tri {
                let p = world_pos[vi as usize];
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
        let extent = (hi - lo).max_element();
        let c_ext = chi - clo;
        if slice.len() <= CLUSTER_LEAF_TRIS || (slice.len() <= CLUSTER_MAX_TRIS && extent <= CLUSTER_EXTENT) || c_ext.max_element() < 1e-4 {
            let mut flat = Vec::with_capacity(slice.len() * 3);
            for &(tri, _) in slice.iter() {
                flat.extend_from_slice(&tri);
            }
            let span = geometry.put(&indices_le(&flat, index_format));
            out.push((span, flat.len() as u32, Bounds { min: lo.to_array(), max: hi.to_array() }));
            return;
        }
        let axis = if c_ext.x >= c_ext.y && c_ext.x >= c_ext.z {
            0
        } else if c_ext.y >= c_ext.z {
            1
        } else {
            2
        };
        let mid = slice.len() / 2;
        slice.select_nth_unstable_by(mid, |a, b| a.1[axis].total_cmp(&b.1[axis]));
        let (left, right) = slice.split_at_mut(mid);
        split(left, world_pos, index_format, geometry, out);
        split(right, world_pos, index_format, geometry, out);
    }

    let mut clusters = Vec::new();
    split(&mut tris, &world_pos, index_format, geometry, &mut clusters);
    clusters
}

/// Splits a wide-spanning instanced opaque draw into spatial instance clusters so distant instances
/// can be frustum-culled without duplicating any mesh geometry.
pub(crate) fn cluster_instances(
    world: Mat4,
    min: Vec3,
    max: Vec3,
    instances: Vec<Mat4>,
    geometry: &mut Geometry,
) -> Vec<(Instances, Bounds)> {
    let center_local = (min + max) * 0.5;
    let mut items: Vec<(Mat4, Vec3)> = instances
        .into_iter()
        .map(|m| {
            let c = (world * m).transform_point3(center_local);
            (m, c)
        })
        .collect();

    fn split(slice: &mut [(Mat4, Vec3)], world: Mat4, min: Vec3, max: Vec3, geometry: &mut Geometry, out: &mut Vec<(Instances, Bounds)>) {
        let bounds = world_bounds(min, max, slice.iter().map(|(m, _)| world * *m));
        let ext = (Vec3::from_array(bounds.max) - Vec3::from_array(bounds.min)).max_element();
        let (mut clo, mut chi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for &(_, c) in slice.iter() {
            clo = clo.min(c);
            chi = chi.max(c);
        }
        let c_ext = chi - clo;
        if slice.len() <= INST_CLUSTER_MIN || ext <= INST_CLUSTER_EXTENT || c_ext.max_element() < 1e-4 {
            let floats: Vec<f32> = slice.iter().flat_map(|(m, _)| m.to_cols_array()).collect();
            let span = geometry.put(&floats_le(&floats));
            out.push((Instances { count: slice.len() as u32, transforms: span }, bounds));
            return;
        }
        let axis = if c_ext.x >= c_ext.y && c_ext.x >= c_ext.z {
            0
        } else if c_ext.y >= c_ext.z {
            1
        } else {
            2
        };
        let mid = slice.len() / 2;
        slice.select_nth_unstable_by(mid, |a, b| a.1[axis].total_cmp(&b.1[axis]));
        let (left, right) = slice.split_at_mut(mid);
        split(left, world, min, max, geometry, out);
        split(right, world, min, max, geometry, out);
    }

    let mut out = Vec::new();
    split(&mut items, world, min, max, geometry, &mut out);
    out
}

/// Every drawn primitive of the default scene as draws, their streams added to `geometry`. `materials` maps the glTF
/// material index to the pack's, `groups` gives each pack material's place in the order; primitives without a
/// material use `default_material`.
pub fn build(doc: &Document, buffers: &[Cow<'_, [u8]>], geometry: &mut Geometry, materials: &[u32], groups: &[Group], default_material: u32, lightmapped: Lightmapped) -> Result<Draws> {
    let mut cache: HashMap<(usize, usize, Option<usize>), Option<Streams>> = HashMap::new();
    let mut out = Draws { draws: Vec::new(), skipped: BTreeMap::new(), texcoord2: 0, texcoord1: 0, unlit: 0, web_differs: 0, mirrored: 0, missing_uv0: 0, missing_frames: 0, probe_lit_by_game: 0, lightmapped_unknown: 0, texcoord2_outside: 0 };
    let mut grouped: Vec<(Group, Draw)> = Vec::new();
    let nodes = walk(doc)?;
    let worlds: HashMap<usize, Mat4> = nodes.iter().copied().collect();
    for (node, world) in nodes {
        let n = &doc.nodes[node];
        let Some(mesh) = n.mesh else { continue };
        ensure!(mesh < doc.meshes.len(), "node {node} names mesh {mesh}");
        let instances = instance_transforms(doc, buffers, node)?;
        // a skinned mesh is placed by its joints alone: posed once per node, its own model matrix in place of the node's
        let skin = n.skin.map(|s| joint_matrices(doc, buffers, s, &worlds)).transpose()?;
        for (primitive, p) in doc.meshes[mesh].primitives.iter().enumerate() {
            let slot = match cache.entry((mesh, primitive, skin.as_ref().map(|_| node))) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => v.insert(match streams(doc, buffers, mesh, primitive, geometry, lightmapped, skin.as_deref())? {
                    Ok((s, noticed)) => {
                        out.web_differs += u32::from(noticed.web_differs);
                        out.missing_uv0 += u32::from(noticed.missing_uv0);
                        out.missing_frames += u32::from(noticed.missing_frames);
                        out.probe_lit_by_game += u32::from(noticed.probe_lit_by_game);
                        out.lightmapped_unknown += u32::from(noticed.lightmapped_unknown);
                        out.texcoord2_outside += u32::from(noticed.texcoord2_outside);
                        Some(s)
                    }
                    Err(reason) => {
                        *out.skipped.entry(reason).or_default() += 1;
                        None
                    }
                }),
            };
            let Some(s) = slot.as_mut() else { continue };
            let world = s.model.unwrap_or(world);
            let material = match p.material {
                Some(m) if m < materials.len() => materials[m],
                Some(m) => bail!("mesh {mesh} primitive {primitive} names material {m} of {}", materials.len()),
                None => default_material,
            };
            let group = groups.get(material as usize).copied().unwrap_or(Group::Opaque);
            // the instances that keep the winding and the ones that mirror it: a draw each
            let parts: Vec<(bool, Option<Vec<Mat4>>)> = match &instances {
                None => vec![(world.determinant() < 0.0, None)],
                Some(all) => {
                    let (mirrored, kept): (Vec<Mat4>, Vec<Mat4>) = all.iter().partition(|m| (world * **m).determinant() < 0.0);
                    [(false, kept), (true, mirrored)].into_iter().filter(|(_, g)| !g.is_empty()).map(|(m, g)| (m, Some(g))).collect()
                }
            };
            for (mirrored, part) in parts {
                let name = n.name.clone().unwrap_or_else(|| format!("node {node}"));
                let bounds = match &part {
                    None => world_bounds(s.min, s.max, std::iter::once(world)),
                    Some(g) => world_bounds(s.min, s.max, g.iter().map(|m| world * *m)),
                };
                let extent = (Vec3::from_array(bounds.max) - Vec3::from_array(bounds.min)).max_element();
                let tri_count = (s.index_count / 3) as usize;

                // Spatial clustering of large opaque/alpha-test draws for frustum culling (Pack v4).
                // Blended and effects draws keep their exact original order without splitting.
                if group == Group::Opaque && part.is_none() && tri_count >= CLUSTER_MIN_TRIS && (extent > CLUSTER_EXTENT || tri_count > CLUSTER_MAX_TRIS) {
                    if mirrored {
                        out.mirrored += 1;
                    }
                    let clusters = cluster_triangles(world, &s.pos_local, &s.index_data, mirrored, s.index_format, geometry);
                    for (ci, (indices, index_count, cbounds)) in clusters.into_iter().enumerate() {
                        match s.lightmap.map(|l| l.from) {
                            Some(UvSet::Texcoord2) => out.texcoord2 += 1,
                            Some(UvSet::Texcoord1) => out.texcoord1 += 1,
                            None => out.unlit += 1,
                        }
                        grouped.push((
                            group,
                            Draw {
                                name: format!("{name}#{ci}"),
                                model: world.to_cols_array(),
                                vertex_count: s.vertex_count,
                                positions: s.positions,
                                uv0: s.uv0,
                                uv1: s.uv1,
                                lightmap: s.lightmap,
                                frames: s.frames,
                                colors: s.colors,
                                paint: s.paint,
                                indices,
                                index_format: s.index_format,
                                index_count,
                                instances: None,
                                material,
                                bounds: cbounds,
                            },
                        ));
                    }
                    continue;
                }

                let indices = if mirrored {
                    if s.reversed.is_none() {
                        let flipped: Vec<u32> = s.index_data.chunks_exact(3).flat_map(|t| [t[0], t[2], t[1]]).collect();
                        s.reversed = Some(geometry.put(&indices_le(&flipped, s.index_format)));
                    }
                    out.mirrored += 1;
                    s.reversed.expect("made above")
                } else {
                    s.indices
                };

                if group == Group::Opaque
                    && extent > INST_CLUSTER_EXTENT
                    && part.as_ref().is_some_and(|g| g.len() > INST_CLUSTER_MIN)
                {
                    let g = part.expect("checked above");
                    let clusters = cluster_instances(world, s.min, s.max, g, geometry);
                    for (ci, (inst, cbounds)) in clusters.into_iter().enumerate() {
                        match s.lightmap.map(|l| l.from) {
                            Some(UvSet::Texcoord2) => out.texcoord2 += 1,
                            Some(UvSet::Texcoord1) => out.texcoord1 += 1,
                            None => out.unlit += 1,
                        }
                        grouped.push((
                            group,
                            Draw {
                                name: format!("{name}#i{ci}"),
                                model: world.to_cols_array(),
                                vertex_count: s.vertex_count,
                                positions: s.positions,
                                uv0: s.uv0,
                                uv1: s.uv1,
                                lightmap: s.lightmap,
                                frames: s.frames,
                                colors: s.colors,
                                paint: s.paint,
                                indices,
                                index_format: s.index_format,
                                index_count: s.index_count,
                                instances: Some(inst),
                                material,
                                bounds: cbounds,
                            },
                        ));
                    }
                    continue;
                }

                let instances = part.map(|g| Instances { count: g.len() as u32, transforms: geometry.put(&floats_le(&g.iter().flat_map(|m| m.to_cols_array()).collect::<Vec<_>>())) });
                match s.lightmap.map(|l| l.from) {
                    Some(UvSet::Texcoord2) => out.texcoord2 += 1,
                    Some(UvSet::Texcoord1) => out.texcoord1 += 1,
                    None => out.unlit += 1,
                }
                let draw = Draw {
                    name,
                    model: world.to_cols_array(),
                    vertex_count: s.vertex_count,
                    positions: s.positions,
                    uv0: s.uv0,
                    uv1: s.uv1,
                    lightmap: s.lightmap,
                    frames: s.frames,
                    colors: s.colors,
                    paint: s.paint,
                    indices,
                    index_format: s.index_format,
                    index_count: s.index_count,
                    instances,
                    material,
                    bounds,
                };
                grouped.push((group, draw));
            }
        }
    }
    // a stable sort keeps the export's node order within each group
    grouped.sort_by_key(|(group, _)| *group);
    out.draws = grouped.into_iter().map(|(_, d)| d).collect();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightmap_coordinates_follow_the_web_views_rule() {
        let inside = [0.0, 0.5, 1.0, 1.0005, -0.0005, 0.25];
        let tiling = [0.0, 0.5, 3.0, 1.0];
        // TEXCOORD_2 wins whatever TEXCOORD_1 holds
        assert_eq!(lightmap_set(true, Some(&tiling)), Some(UvSet::Texcoord2));
        assert_eq!(lightmap_set(true, None), Some(UvSet::Texcoord2));
        // TEXCOORD_1 when every coordinate is in [0, 1] within 0.001
        assert_eq!(lightmap_set(false, Some(&inside)), Some(UvSet::Texcoord1));
        assert_eq!(lightmap_set(false, Some(&tiling)), None);
        assert_eq!(lightmap_set(false, Some(&[0.0, 1.002])), None);
        assert_eq!(lightmap_set(false, Some(&[-0.002, 0.0])), None);
        // a mesh with one UV set is not lightmapped
        assert_eq!(lightmap_set(false, None), None);
    }

    #[test]
    fn the_web_view_samples_where_the_pack_checks_every_coordinate() {
        // 1000 vertices: the web view looks at every third (floor(1000 / 256) = 3), so vertex 1 tiling escapes it
        let mut uv = vec![0.5f32; 2000];
        uv[2] = 4.0;
        assert_eq!(web_lightmap_set(false, Some(&uv)), Some(UvSet::Texcoord1));
        assert_eq!(lightmap_set(false, Some(&uv)), None);
        // ...but not when it is one the web view looks at
        uv[6] = 4.0;
        assert_eq!(web_lightmap_set(false, Some(&uv)), None);
        // with 256 or fewer vertices it looks at all of them
        let few = [0.5, 0.5, 2.0, 0.5];
        assert_eq!(web_lightmap_set(false, Some(&few)), lightmap_set(false, Some(&few)));
    }

    #[test]
    fn spans_start_on_256_byte_boundaries() {
        let mut g = Geometry::default();
        let a = g.put(&[1; 10]);
        let b = g.put(&[2; 300]);
        let c = g.put(&[3; 4]);
        assert_eq!((a.offset, b.offset, c.offset), (0, 256, 768));
        assert_eq!(&g.bytes[256..260], &[2; 4]);
    }

    #[test]
    fn bounds_cover_every_instance() {
        let one = world_bounds(Vec3::splat(-1.0), Vec3::splat(1.0), [Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0)), Mat4::from_scale(Vec3::splat(2.0))].into_iter());
        assert_eq!((one.min, one.max), ([-2.0, -2.0, -2.0], [11.0, 2.0, 2.0]));
    }

    fn elements_of(component: Component, normalized: bool, components: usize, bytes: Vec<u8>) -> Elements {
        let count = bytes.len() / (components * component.size());
        Elements { bytes, component, components, normalized, count }
    }

    #[test]
    fn frames_keep_the_exports_bytes_and_make_the_handedness_whole() {
        // two vertices: the export's snorm8 normals and tangents, one tangent left-handed, one with w = 0
        let normals = elements_of(Component::I8, true, 3, vec![0, 127, 0, 129, 0, 0]);
        let tangents = elements_of(Component::I8, true, 4, vec![127, 0, 0, 129, 0, 0, 127, 0]);
        let f = frames(Some(&normals), Some(&tangents), 2);
        assert_eq!(f, vec![0, 127, 0, 0, 127, 0, 0, 129, 129, 0, 0, 0, 0, 0, 127, 127]);
        // float streams are quantized; missing ones are up and across
        let floats = elements_of(Component::F32, false, 3, [0.0f32, 0.0, -1.0].iter().flat_map(|f| f.to_le_bytes()).collect());
        assert_eq!(frames(Some(&floats), None, 1), vec![0, 0, 129, 0, 127, 0, 0, 127]);
    }
}

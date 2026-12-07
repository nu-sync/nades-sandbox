enable wgpu_binding_array;

// Shared data layouts, vertex-pulling, texture sampling, CS2 material blending,
// octahedral normal packing, and fog shared by prepass, opaque/mask PBR, and transparent passes.

const NONE: u32 = 0xffffffffu;
const PI: f32 = 3.14159265;
const LUMA: vec3<f32> = vec3<f32>(0.2125, 0.7154, 0.0721);

// Frame.quality_flags.x bits (mirrors crates/twin/src/quality.rs)
const Q_AO: u32 = 1u << 0u;
const Q_AO_MULTI_BOUNCE: u32 = 1u << 1u;
const Q_SPECULAR_AO: u32 = 1u << 2u;
const Q_FOLIAGE_SSS: u32 = 1u << 3u;
const Q_WETNESS: u32 = 1u << 4u;
const Q_WATER: u32 = 1u << 5u;
const Q_GLASS: u32 = 1u << 6u;
const Q_A2C: u32 = 1u << 7u;

// Material.info.z flags
const MODEL_TINT_1: u32 = 1u;
const NEW_BLENDING: u32 = 8u;
const UV2_1: u32 = 16u;
const RGB_NORMAL_1: u32 = 128u;
const ADDITIVE: u32 = 1024u;
const MASK_1: u32 = 2048u;
const DOUBLE_SIDED: u32 = 16384u;
const MAT_FOLIAGE: u32 = 32768u;
const MAT_WATER: u32 = 65536u;
const MAT_GLASS: u32 = 131072u;

struct Frame {
    view_proj: mat4x4<f32>,
    inverse_view_proj: mat4x4<f32>,
    view: mat4x4<f32>,
    eye: vec4<f32>,
    sun_dir: vec4<f32>,
    sun_color: vec4<f32>,
    lightmaps: vec4<u32>,
    sky: vec4<f32>,
    sky_info: vec4<f32>,
    fog_gradient: vec4<f32>,
    fog_gradient_exp: vec4<f32>,
    fog_gradient_color: vec4<f32>,
    fog_cube: vec4<f32>,
    fog_cube_height: vec4<f32>,
    fog_cube_color: vec4<f32>,
    screen: vec4<f32>,
    shadow_mask: vec4<f32>,
    probe_info: vec4<f32>,
    // x: quality feature flags, y: debug mode (0=shaded, 1=ao, 2=normals, 3=depth, 4=albedo), z: prepass active (1/0), w: unused
    quality_flags: vec4<u32>,
}

struct ProbeVolume {
    to_local: mat4x4<f32>,
    atlas_scale: vec4<f32>,
    atlas_offset: vec4<f32>,
    border_min: vec4<f32>,
    border_max: vec4<f32>,
    inverse_edge: vec4<f32>,
    bounds_extend: vec4<f32>,
}

struct Slot {
    world: mat4x4<f32>,
    normal_matrix: mat3x3<f32>,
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
    uv0_xform: vec4<f32>,
    uv1_xform: vec4<f32>,
}

struct Material {
    tex0: vec4<u32>,
    tex1: vec4<u32>,
    tex2: vec4<u32>,
    info: vec4<u32>,
    factor: vec4<f32>,
    tint: vec4<f32>,
    tint2: vec4<f32>,
    uv: array<vec4<f32>, 6>,
    adjust: array<vec4<f32>, 9>,
    tint_adjust: array<vec4<f32>, 9>,
    layer_a: array<vec4<f32>, 3>,
    layer_b: array<vec4<f32>, 3>,
    layer_c: array<vec4<f32>, 3>,
    fade: vec4<f32>,
    fresnel: vec4<f32>,
    effects: vec4<f32>,
    masks: array<vec4<f32>, 3>,
    facing: array<vec4<f32>, 2>,
    facing_range: vec4<f32>,
}

@group(0) @binding(0) var<uniform> frame: Frame;
@group(1) @binding(0) var<storage, read> slots: array<Slot>;
@group(1) @binding(1) var<storage, read> geometry: array<u32>;
@group(1) @binding(2) var<storage, read> materials: array<Material>;
@group(1) @binding(3) var textures: binding_array<texture_2d<f32>>;
@group(1) @binding(4) var sky_cube: texture_cube<f32>;
@group(1) @binding(5) var material_sampler: sampler;
@group(1) @binding(6) var clamp_sampler: sampler;
@group(1) @binding(7) var noise: texture_2d<f32>;
@group(1) @binding(8) var probe_irradiance: texture_3d<f32>;
@group(1) @binding(9) var probe_shadows: texture_3d<f32>;
@group(1) @binding(10) var<storage, read> probe_volumes: array<ProbeVolume>;
@group(1) @binding(11) var<storage, read> slot_probes: array<u32>;

struct Varyings {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec4<f32>,
    @location(4) lightmap_uv: vec2<f32>,
    @location(5) color: vec4<f32>,
    @location(6) paint: vec4<f32>,
    @location(7) @interpolate(flat) material: u32,
    @location(8) @interpolate(flat) lit: u32,
    @location(9) @interpolate(flat) probe_range: vec2<u32>,
}

fn pair(word: u32) -> vec2<f32> {
    return vec2<f32>(bitcast<f32>(geometry[word]), bitcast<f32>(geometry[word + 1u]));
}

@vertex
fn vertex(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> Varyings {
    let slot = slots[i];
    let xy = unpack2x16snorm(geometry[slot.positions + 2u * v]);
    let z = unpack2x16snorm(geometry[slot.positions + 2u * v + 1u]).x;
    let world = slot.world * vec4<f32>(xy, z, 1.0);
    var out: Varyings;
    out.clip = frame.view_proj * world;
    out.world = world.xyz;
    let normal = unpack4x8snorm(geometry[slot.frames + 2u * v]);
    let tangent = unpack4x8snorm(geometry[slot.frames + 2u * v + 1u]);
    out.normal = slot.normal_matrix * normal.xyz;
    out.tangent = vec4<f32>((slot.world * vec4<f32>(tangent.xyz, 0.0)).xyz, select(1.0, -1.0, tangent.w < 0.0));
    var uv0: vec2<f32>;
    if (slot.uv_flags & 1u) != 0u {
        uv0 = pair(slot.uv0 + 2u * v);
    } else {
        uv0 = unpack2x16unorm(geometry[slot.uv0 + v]) * slot.uv0_xform.zw + slot.uv0_xform.xy;
    }
    var uv1 = uv0;
    if slot.uv1 != NONE {
        if (slot.uv_flags & 2u) != 0u {
            uv1 = pair(slot.uv1 + 2u * v);
        } else {
            uv1 = unpack2x16unorm(geometry[slot.uv1 + v]) * slot.uv1_xform.zw + slot.uv1_xform.xy;
        }
    }
    out.uv = vec4<f32>(uv0, uv1);
    out.lightmap_uv = vec2<f32>(0.0);
    out.lit = 0u;
    if slot.lightmap != NONE {
        out.lightmap_uv = unpack2x16unorm(geometry[slot.lightmap + v]);
        out.lit = 1u;
    }
    out.color = vec4<f32>(1.0);
    if slot.colors != NONE {
        out.color = unpack4x8unorm(geometry[slot.colors + v]);
    }
    out.paint = vec4<f32>(0.0);
    if slot.paint != NONE {
        out.paint = unpack4x8unorm(geometry[slot.paint + v]);
    }
    out.material = slot.material;
    out.probe_range = vec2<u32>(slot.probe_offset, slot.probe_count);
    return out;
}

struct Uv {
    uv: vec2<f32>,
    dx: vec2<f32>,
    dy: vec2<f32>,
}

fn uvs(in: Varyings) -> array<Uv, 3> {
    return array<Uv, 3>(
        Uv(in.uv.xy, dpdx(in.uv.xy), dpdy(in.uv.xy)),
        Uv(in.uv.zw, dpdx(in.uv.zw), dpdy(in.uv.zw)),
        Uv(in.lightmap_uv, dpdx(in.lightmap_uv), dpdy(in.lightmap_uv)),
    );
}

fn sample_tex(t: u32, at: Uv, default_value: vec4<f32>) -> vec4<f32> {
    if t == NONE {
        return default_value;
    }
    return textureSampleGrad(textures[t], material_sampler, at.uv, at.dx, at.dy);
}

fn layer_uv(mi: u32, layer: u32, set2: bool, uv0: Uv, uv1: Uv) -> Uv {
    var base = uv0;
    if set2 {
        base = uv1;
    }
    let r0 = materials[mi].uv[layer * 2u];
    let r1 = materials[mi].uv[layer * 2u + 1u];
    let linear = mat2x2<f32>(vec2<f32>(r0.x, r1.x), vec2<f32>(r0.y, r1.y));
    return Uv(linear * base.uv + vec2<f32>(r0.z, r1.z), linear * base.dx, linear * base.dy);
}

fn oct_wrap(v: vec2<f32>) -> vec2<f32> {
    let sx = select(-1.0, 1.0, v.x >= 0.0);
    let sy = select(-1.0, 1.0, v.y >= 0.0);
    return (vec2<f32>(1.0) - abs(v.yx)) * vec2<f32>(sx, sy);
}

fn oct_encode(n_in: vec3<f32>) -> vec2<f32> {
    let l1 = abs(n_in.x) + abs(n_in.y) + abs(n_in.z);
    var n = n_in / max(l1, 1e-6);
    var p = n.xy;
    if n.z < 0.0 {
        p = oct_wrap(p);
    }
    return p * 0.5 + 0.5;
}

fn linear_depth_m(rev_depth: f32) -> f32 {
    let near = frame.screen.z;
    let far = frame.screen.w;
    return (near * far) / max(near + rev_depth * (far - near), 1e-6);
}

fn sky_direction(d: vec3<f32>) -> vec3<f32> {
    let source = vec3<f32>(d.z, d.x, d.y);
    let c = frame.probe_info.y;
    let s = frame.probe_info.z;
    return vec3<f32>(c * source.x + s * source.y, -s * source.x + c * source.y, source.z);
}

fn sky_at(d: vec3<f32>, lod: f32) -> vec3<f32> {
    return textureSampleLevel(sky_cube, clamp_sampler, sky_direction(d), lod).rgb * frame.sky.rgb;
}

fn fog(world: vec3<f32>) -> vec4<f32> {
    let rel = world - frame.eye.xyz;
    let dist = length(rel);
    var color = vec3<f32>(0.0);
    var keep = 1.0;
    let g = frame.fog_gradient;
    if frame.fog_gradient_color.a > 0.0 {
        let c = pow(clamp(vec2<f32>(dist, world.y) * g.zw + g.xy, vec2<f32>(0.0001), vec2<f32>(1.0)), frame.fog_gradient_exp.xy);
        let f = c.x * c.y * frame.fog_gradient_color.a;
        color = mix(color, frame.fog_gradient_color.rgb, f);
        keep *= 1.0 - f;
    }
    let cube = frame.fog_cube;
    let height = frame.fog_cube_height;
    if frame.fog_cube_color.y > 0.0 && frame.sky_info.x > 0.5 {
        let x = pow(max(dist * cube.y + cube.x, 0.0001), cube.w);
        let y = pow(max(world.y * height.y + height.x, 0.0001), height.z);
        let blend = clamp(x, 0.0, 1.0) * clamp(y, 0.0, 1.0);
        let lod = clamp(1.0 - blend * cube.z, 0.0, 1.0) * height.w;
        let f = blend * frame.fog_cube_color.y;
        let sky = textureSampleLevel(sky_cube, clamp_sampler, sky_direction(rel / max(dist, 0.0001)), lod).rgb * frame.fog_cube_color.x;
        color = mix(color, sky, f);
        keep *= 1.0 - f;
    }
    if keep >= 1.0 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(color / (1.0 - keep), 1.0 - keep);
}

fn fogged(c: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    let f = fog(world);
    return mix(c, f.rgb, f.a);
}

fn contrast_brightness(value: f32, contrast: f32, brightness: f32) -> f32 {
    return clamp(((value - 0.5) * contrast + 0.5) * brightness, 0.0, 1.0);
}

fn color_matrix_adjust(mi: u32, layer: u32, c: vec3<f32>) -> vec3<f32> {
    let x = vec4<f32>(c, 1.0);
    return vec3<f32>(
        dot(materials[mi].adjust[layer * 3u], x),
        dot(materials[mi].adjust[layer * 3u + 1u], x),
        dot(materials[mi].adjust[layer * 3u + 2u], x),
    );
}

fn color_matrix_tint(mi: u32, layer: u32, c: vec3<f32>) -> vec3<f32> {
    let x = vec4<f32>(c, 1.0);
    return vec3<f32>(
        dot(materials[mi].tint_adjust[layer * 3u], x),
        dot(materials[mi].tint_adjust[layer * 3u + 1u], x),
        dot(materials[mi].tint_adjust[layer * 3u + 2u], x),
    );
}

fn colorize(albedo: vec3<f32>, tint: vec3<f32>, amount: f32) -> vec3<f32> {
    let tint_norm = normalize(max(tint, vec3<f32>(0.001)));
    let luma = dot(albedo, LUMA);
    let tinted = min(luma / dot(tint_norm, LUMA), 3.0 * luma * max(max(tint.r, tint.g), tint.b));
    return clamp(mix(albedo, tint_norm * tinted, amount), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn layer_color(mi: u32, layer: u32, color: vec3<f32>, tint_mask: f32, model_tint: bool) -> vec3<f32> {
    let corrected = color_matrix_adjust(mi, layer, color);
    let tinted = mix(corrected, color_matrix_tint(mi, layer, color), tint_mask);
    let tint = materials[mi].tint;
    return colorize(tinted, tint.rgb, tint.a * tint_mask * select(0.0, 1.0, model_tint));
}

fn hemi_oct(e: vec2<f32>) -> vec3<f32> {
    let t = vec2<f32>(e.x + e.y - 1.003922, e.x - e.y);
    let n = normalize(vec3<f32>(t, 1.0 - abs(t.x) - abs(t.y)));
    return vec3<f32>(n.x, -n.y, n.z);
}

fn decode_normal(texel: vec4<f32>, rgb: bool, contrast: f32) -> vec3<f32> {
    var n: vec3<f32>;
    if rgb {
        n = normalize(texel.xyz * 2.0 - 1.0);
    } else {
        n = hemi_oct(texel.xy);
    }
    return normalize(mix(vec3<f32>(0.0, 0.0, 1.0), n, contrast));
}

fn probe_ambient_cube(coords: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    let offsets = select(vec3<f32>(0.0, 1.0, 2.0), vec3<f32>(3.0, 4.0, 5.0), normal < vec3<f32>(0.0)) / 6.0;
    let squared = normal * normal;
    var sum = textureSampleLevel(probe_irradiance, clamp_sampler, coords + vec3<f32>(0.0, 0.0, offsets.x), 0.0).rgb * squared.x;
    sum += textureSampleLevel(probe_irradiance, clamp_sampler, coords + vec3<f32>(0.0, 0.0, offsets.y), 0.0).rgb * squared.y;
    sum += textureSampleLevel(probe_irradiance, clamp_sampler, coords + vec3<f32>(0.0, 0.0, offsets.z), 0.0).rgb * squared.z;
    return sum;
}

fn min3(v: vec3<f32>) -> f32 {
    return min(v.x, min(v.y, v.z));
}

struct ProbeSample {
    irradiance: vec3<f32>,
    shadows: vec4<f32>,
    coverage: f32,
}

fn sample_probes(world: vec3<f32>, normal: vec3<f32>, range: vec2<u32>) -> ProbeSample {
    var p = ProbeSample(vec3<f32>(0.0), vec4<f32>(0.0), 0.0);
    let n = vec3<f32>(normal.z, normal.x, normal.y);
    let end = range.x + range.y;
    for (var k = range.x; k < end; k++) {
        if p.coverage > 0.99 {
            break;
        }
        let v = probe_volumes[slot_probes[k]];
        let local = (v.to_local * vec4<f32>(world, 1.0)).xyz;
        let from_min = clamp((local + v.bounds_extend.xyz) * v.inverse_edge.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
        let from_max = clamp((1.0 - local + v.bounds_extend.xyz) * v.inverse_edge.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
        let weight = smoothstep(0.0, 1.0, min(min3(from_min), min3(from_max))) * (1.0 - p.coverage);
        if weight <= 0.0 {
            continue;
        }
        var c = local * vec3<f32>(1.0, 1.0, 1.0 / 6.0);
        c = clamp(c, v.border_min.xyz, v.border_max.xyz) * vec3<f32>(1.0, 1.0, 6.0);
        c = (c * v.atlas_scale.xyz + v.atlas_offset.xyz) * vec3<f32>(1.0, 1.0, 1.0 / 6.0);
        p.irradiance += probe_ambient_cube(c, n) * weight;
        let s = clamp(local, vec3<f32>(0.0), vec3<f32>(1.0)) * v.atlas_scale.xyz + v.atlas_offset.xyz;
        p.shadows += textureSampleLevel(probe_shadows, clamp_sampler, s, 0.0) * weight;
        p.coverage += weight;
    }
    return p;
}

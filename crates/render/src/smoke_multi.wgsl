// Joint multi-cloud smoke composite pass: raymarches an overlapping cluster of 2..=4 smoke clouds
// in a single interleaved march along the union AABB, eliminating overlap seams and draw-order pops
// when orbiting around paired/walled smokes (e.g. Nuke Outside smoke walls). Outputs HDR colour to
// @location(0) and combined opaque-front reversed-Z depth to @location(1) for post-smoke fire/X-ray.

struct CloudUniform {
    // xyz the grid's minimum corner, w its size (32 voxels of 20 units)
    origin: vec4<f32>,
    // xyz cloud AABB min, w seconds after detonation
    box_min: vec4<f32>,
    // xyz cloud AABB max, w fade (1 while holding, falling to 0)
    box_max: vec4<f32>,
    // rgb subtle team tint multiplier ([1,1,1] neutral), w unused
    tint: vec4<f32>,
    // x: active HE blast slot count (0..=4), y: 1 when 32³ blast_mask is uploaded
    blast_meta: vec4<f32>,
    // xyz: HE detonation position (Hammer units), w: seconds elapsed since detonation (< 0 inactive)
    blast_pos: array<vec4<f32>, 4>,
    // x: core clear radius, y: edge feather width, z: total break duration (s), w: unused
    blast_params: array<vec4<f32>, 4>,
}

struct MultiSmoke {
    // clip space (reversed depth) back to Hammer units
    inverse_view_proj: mat4x4<f32>,
    // Hammer units into reversed-Z clip space (for smoke opaque-front depth output)
    view_proj: mat4x4<f32>,
    // xyz the eye (Hammer units), w active cloud count (2..=4)
    eye: vec4<f32>,
    // the camera's right, up and back axes in Hammer units
    right: vec4<f32>,
    up: vec4<f32>,
    back: vec4<f32>,
    // union AABB covering every cloud in this cluster
    union_min: vec4<f32>,
    union_max: vec4<f32>,
    // xyz towards the sun, w the frame number (the jitter's sequence)
    sun_dir: vec4<f32>,
    sun_color: vec4<f32>,
    sky_color: vec4<f32>,
    // the target's width and height in pixels
    screen: vec4<f32>,
    clouds: array<CloudUniform, 4>,
}

@group(0) @binding(0) var<uniform> multi: MultiSmoke;
@group(0) @binding(1) var noise: texture_3d<f32>;
@group(0) @binding(2) var clamped: sampler;
@group(0) @binding(3) var repeated: sampler;
@group(0) @binding(4) var vol0: texture_3d<f32>;
@group(0) @binding(5) var vol1: texture_3d<f32>;
@group(0) @binding(6) var vol2: texture_3d<f32>;
@group(0) @binding(7) var vol3: texture_3d<f32>;
@group(0) @binding(8) var mask0: texture_3d<f32>;
@group(0) @binding(9) var mask1: texture_3d<f32>;
@group(0) @binding(10) var mask2: texture_3d<f32>;
@group(0) @binding(11) var mask3: texture_3d<f32>;
@group(1) @binding(0) var scene_color: texture_2d<f32>;
@group(1) @binding(1) var scene_depth: texture_2d<f32>;

const RAY_STEP: f32 = 6.0;
const DENSITY: f32 = 0.85;
const AMBIENT: f32 = 0.6;
const DIRECT: f32 = 0.35;
const INTERIOR_DARKENING: f32 = 0.5;
const RIM_LIGHT: f32 = 0.25;
const AO_DISTANCE: f32 = 16.0;
const AO_STRENGTH: f32 = 0.06;
const BOIL: f32 = -0.3;
const NOISE_SPEED: f32 = 1.5;
const NOISE_SCALE_LOW: f32 = 3.0;
const NOISE_SCALE_HIGH: f32 = 7.0;
const NOISE_STRENGTH_LOW: f32 = 0.5;
const NOISE_STRENGTH_HIGH: f32 = 0.35;
const NOISE_OFFSET: f32 = -0.95;
const NOISE_MAX: f32 = 1.05;
const NOISE_NORMAL: f32 = 0.5;
const NOISE_NORMAL_DIRECT: f32 = 0.5;
const VOLUME_NORMAL_BLEND: f32 = 0.5;
const SMOKE_NOISE: f32 = 0.8;

struct Out {
    @builtin(position) clip: vec4<f32>,
}

struct CompositeOut {
    @location(0) color: vec4<f32>,
    @location(1) smoke_depth: vec4<f32>,
}

@vertex
fn fullscreen(@builtin(vertex_index) v: u32) -> Out {
    let uv = vec2<f32>(f32((v << 1u) & 2u), f32(v & 2u));
    return Out(vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0));
}

fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

fn box_hit(ro: vec3<f32>, rd: vec3<f32>, bmin: vec3<f32>, bmax: vec3<f32>) -> vec2<f32> {
    let inv = 1.0 / rd;
    let a = (bmin - ro) * inv;
    let b = (bmax - ro) * inv;
    let lo = min(a, b);
    let hi = max(a, b);
    return vec2<f32>(max(max(lo.x, lo.y), lo.z), min(min(hi.x, hi.y), hi.z));
}

fn mask_channel(m: vec4<f32>, i: i32) -> f32 {
    if i == 0 {
        return m.x;
    }
    if i == 1 {
        return m.y;
    }
    if i == 2 {
        return m.z;
    }
    return m.w;
}

fn sample_vol(idx: u32, uvw: vec3<f32>) -> vec4<f32> {
    if idx == 0u {
        return textureSampleLevel(vol0, clamped, uvw, 0.0);
    }
    if idx == 1u {
        return textureSampleLevel(vol1, clamped, uvw, 0.0);
    }
    if idx == 2u {
        return textureSampleLevel(vol2, clamped, uvw, 0.0);
    }
    return textureSampleLevel(vol3, clamped, uvw, 0.0);
}

fn sample_mask(idx: u32, uvw: vec3<f32>) -> vec4<f32> {
    if idx == 0u {
        return textureSampleLevel(mask0, clamped, uvw, 0.0);
    }
    if idx == 1u {
        return textureSampleLevel(mask1, clamped, uvw, 0.0);
    }
    if idx == 2u {
        return textureSampleLevel(mask2, clamped, uvw, 0.0);
    }
    return textureSampleLevel(mask3, clamped, uvw, 0.0);
}

fn noise_at(c: vec3<f32>) -> f32 {
    return textureSampleLevel(noise, repeated, c * 0.07, 0.0).r * NOISE_MAX * 4.6;
}

fn saturate1(c: vec3<f32>, k: f32) -> vec3<f32> {
    let hi = max(c.r, max(c.g, c.b));
    let lo = min(c.r, min(c.g, c.b));
    if hi <= 0.0 || hi == lo {
        return c;
    }
    let s = (hi - lo) / hi;
    let s2 = clamp(s * k, 0.0, 1.0);
    return hi - (hi - c) * (s2 / s);
}

fn world_at(ndc: vec2<f32>, depth: f32) -> vec3<f32> {
    let p = multi.inverse_view_proj * vec4<f32>(ndc, depth, 1.0);
    return p.xyz / p.w;
}

fn blast_at_cloud(c: u32, cloud: CloudUniform, p: vec3<f32>, uvw: vec3<f32>) -> vec3<f32> {
    let count = i32(cloud.blast_meta.x + 0.5);
    if count <= 0 {
        return vec3<f32>(1.0, 0.0, 0.0);
    }
    var mask4 = vec4<f32>(1.0);
    if cloud.blast_meta.y > 0.5 {
        mask4 = sample_mask(c, uvw);
    }
    var mult = 1.0;
    var rim = 0.0;
    var flash = 0.0;
    for (var i = 0; i < 4; i++) {
        if i >= count {
            break;
        }
        let bp = cloud.blast_pos[i];
        let dt = bp.w;
        let params = cloud.blast_params[i];
        let duration = params.z;
        if dt < 0.0 || dt >= duration {
            continue;
        }
        let exposure = mask_channel(mask4, i);
        if exposure <= 0.005 {
            continue;
        }
        let r_max = params.x;
        let feather = max(params.y, 1.0);
        let delta = p - bp.xyz;
        let dist = length(delta);
        if dist > r_max + feather + 55.0 {
            continue;
        }
        let open = smoothstep(0.0, 0.10, dt);
        let close_t = clamp((dt - 0.45) / max(duration - 0.45, 0.1), 0.0, 1.0);
        let close_s = smoothstep(0.0, 1.0, close_t);
        let close = select(0.0, pow(close_s, 1.8), close_s > 0.0);
        let r_now = r_max * open * (1.0 - close);

        let flow_dir = delta / max(dist, 1.0);
        let n_coord = p * 0.032 - flow_dir * min(dt, 0.35) * 1.8 + vec3<f32>(0.0, 0.0, -dt * 0.50);
        let n_val = clamp(noise_at(n_coord), 0.0, 1.0);
        let warp = (n_val - 0.5) * mix(46.0, 76.0, close);
        let eff_dist = dist + warp;

        let hole = 1.0 - smoothstep(r_now - feather * 0.35, r_now + feather * 0.65, eff_dist);
        let floor_d = mix(0.02, 1.0, smoothstep(0.75, 1.0, close));
        let carved = mix(1.0, floor_d, hole * exposure);
        mult = min(mult, carved);

        let rim_x = (eff_dist - (r_now + 24.0)) / 28.0;
        let rim_band = exp(-rim_x * rim_x);
        let shock_fade = open * (1.0 - smoothstep(0.12, 0.80, dt));
        rim += rim_band * shock_fade * exposure;

        if dt < 0.45 {
            let ft = 1.0 - smoothstep(0.0, 0.45, dt);
            flash += ft * ft * exp(-dist / 175.0) * exposure;
        }
    }
    return vec3<f32>(mult, rim, flash);
}

fn cloud_at_multi(c: u32, cloud: CloudUniform, p: vec3<f32>, uvw: vec3<f32>) -> f32 {
    let v = sample_vol(c, uvw);
    let arrival = v.g * (255.0 / 40.0);
    let base = v.r * smoothstep(arrival, arrival + 0.5, cloud.box_min.w);
    if base <= 0.001 || cloud.blast_meta.x < 0.5 {
        return base;
    }
    let b = blast_at_cloud(c, cloud, p, uvw);
    return clamp(base * b.x + base * b.y * 0.18, 0.0, 1.0);
}

@fragment
fn composite_multi(in: Out) -> CompositeOut {
    let pixel = vec2<i32>(in.clip.xy);
    var color = textureLoad(scene_color, pixel, 0).rgb;
    let cloud_count = min(u32(multi.eye.w + 0.5), 4u);
    if cloud_count == 0u {
        return CompositeOut(vec4<f32>(color, 1.0), vec4<f32>(0.0));
    }
    let uv = in.clip.xy / multi.screen.xy;
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let ro = multi.eye.xyz;
    let rd = normalize(world_at(ndc, 0.5) - ro);
    let depth_size = vec2<i32>(textureDimensions(scene_depth));
    let depth_px = clamp(pixel, vec2<i32>(0), depth_size - 1);
    let dz = textureLoad(scene_depth, depth_px, 0).r;
    var t_scene = 1e20;
    if dz > 0.0 {
        t_scene = distance(world_at(ndc, dz), ro);
    }
    let union_hit = box_hit(ro, rd, multi.union_min.xyz, multi.union_max.xyz);
    if min(union_hit.y, t_scene) <= max(union_hit.x, 0.0) {
        return CompositeOut(vec4<f32>(color, 1.0), vec4<f32>(0.0));
    }
    // Tighten raymarch bounds to the individual clouds this ray actually intersects so diagonal 3–4 cloud walls
    // skip empty corners of the union AABB and never clip far clouds.
    var t0 = 1e20;
    var t1 = 0.0;
    for (var ci = 0u; ci < 4u; ci++) {
        if ci >= cloud_count {
            break;
        }
        let ch = box_hit(ro, rd, multi.clouds[ci].box_min.xyz, multi.clouds[ci].box_max.xyz);
        let c0 = max(ch.x, 0.0);
        let c1 = min(ch.y, t_scene);
        if c1 > c0 {
            t0 = min(t0, c0);
            t1 = max(t1, c1);
        }
    }
    if t1 <= t0 {
        return CompositeOut(vec4<f32>(color, 1.0), vec4<f32>(0.0));
    }
    let right = normalize(multi.right.xyz);
    let up = normalize(multi.up.xyz);
    let view = mat3x3<f32>(right, up, normalize(multi.back.xyz));
    let forward = -view[2];
    let stride = RAY_STEP * 2.0;
    var t = max(t0, 4.0) + stride * fract(ign(in.clip.xy) + multi.sun_dir.w * 0.61803399) * SMOKE_NOISE;

    var acc = vec4<f32>(0.0);
    var sun_sum = 0.0;
    var ao_sum = 0.0;
    var front_depth = 0.0;

    // 384 steps × 12 u stride = 4608 u max span, exceeding the worst-case 4-cloud diagonal (~4434 u) without
    // changing the per-step density integration relative to single-cloud smoke.wgsl.
    for (var i = 0; i < 384; i++) {
        if t > t1 || acc.a > 0.991 {
            break;
        }
        let p = ro + rd * t;
        var eaten_sum = 0.0;
        var col_sum = vec3<f32>(0.0);
        var lit_sum = 0.0;
        var wt_sum = 0.0;
        var ao_step = 0.0;
        var hit_any = false;

        for (var ci = 0u; ci < 4u; ci++) {
            if ci >= cloud_count {
                break;
            }
            let cloud = multi.clouds[ci];
            if any(p < cloud.box_min.xyz) || any(p > cloud.box_max.xyz) {
                continue;
            }
            let size = cloud.origin.w;
            let uvw = (p - cloud.origin.xyz) / size;
            let base_v = sample_vol(ci, uvw);
            let arrival = base_v.g * (255.0 / 40.0);
            let base_w = base_v.r * smoothstep(arrival, arrival + 0.5, cloud.box_min.w);
            var w = base_w;
            var blast_flash = 0.0;
            if base_w > 0.001 && cloud.blast_meta.x > 0.5 {
                let b = blast_at_cloud(ci, cloud, p, uvw);
                w = clamp(base_w * b.x + base_w * b.y * 0.18, 0.0, 1.0);
                blast_flash = b.z;
            }
            if w <= 0.01 {
                continue;
            }

            let step_w = 0.03 * size;
            let volume_normal = normalize(vec3<f32>(
                w - cloud_at_multi(ci, cloud, p + right * step_w, uvw + right * 0.03),
                cloud_at_multi(ci, cloud, p - up * step_w, uvw - up * 0.03) - w,
                0.06,
            ));

            let seconds = cloud.box_min.w;
            let fade = cloud.box_max.w;
            let time = seconds * NOISE_SPEED;
            let half_time = time * 0.5;
            let scroll = vec3<f32>(2.0, 2.0, 4.5) * time * 0.1;
            let life = clamp(fade, 1e-4, 1.0);
            let inner = smoothstep(0.0, 0.8, life);
            let outer = smoothstep(0.2, 1.0, life);
            let hold = clamp(fade * 8.0, 0.0, 1.0);
            let centre = cloud.origin.xyz + vec3<f32>(size * 0.5);

            let c = uvw - 0.5;
            let q = c * 7.0;
            let swirl = time * 0.04 + (0.2 + (sin(q.z * 5.0) + 0.5) * 0.15) * sin(half_time + 0.5) * sin(time * 0.187 + 0.5) * 0.2;
            let sw = sin(swirl);
            let cw = cos(swirl);
            let xy = vec2<f32>(q.x * cw - q.y * sw, q.x * sw + q.y * cw);
            let wobble = time + sin(half_time) * 0.02;
            let xz = vec2<f32>(xy.x, q.z) + vec2<f32>(sin(wobble + q.z * 2.7), cos(wobble + xy.x * 2.7)) * 0.05;
            let m = vec3<f32>(xz.x, xy.y, xz.y + (sin(xz.x * 3.0 + time * 0.35) + sin(xy.y * 2.84 + time * 0.235)) * 0.05);

            let low = m * NOISE_SCALE_LOW;
            let n_low = noise_at(abs(low) - scroll);
            let low_normal = normalize(vec3<f32>(n_low - noise_at(abs(low + right * 0.2) - scroll), n_low - noise_at(abs(low + up * 0.2) - scroll), 0.8 / NOISE_SCALE_LOW));
            var h = q + view * (low_normal + volume_normal) * pow(max(n_low, 1e-4), 0.1) * BOIL * 0.2 + vec3<f32>(2.0, 2.0, 4.5) * ((n_low - 1.0) * 0.2) * BOIL * c.z;
            h.x += sin(m.z + time * 0.25) * 0.05;
            let high = h * NOISE_SCALE_HIGH;
            let n_high = noise_at(high);
            let high_normal = normalize(vec3<f32>(n_high - noise_at(high + right * 0.2), n_high - noise_at(high + up * 0.2), 0.8 / NOISE_SCALE_HIGH));
            let far = NOISE_STRENGTH_HIGH * dot(rd, forward) * clamp(distance(p, ro) * 0.005, 0.0, 1.0);
            let noise_value = mix(0.95, clamp(n_low, 0.0, 1.0), NOISE_STRENGTH_LOW) + mix(0.95, clamp(n_high, 0.0, 1.0), far) + NOISE_OFFSET;

            var d = clamp((w - 0.01) * 1.0101, 0.0, 1.0);
            d = clamp(d + (1.0 - clamp(distance(ro, p) * 0.1, 0.0, 1.0)) * d, 0.0, 1.0);
            let shape = vec3<f32>(c.xy, c.z * 1.2);
            var d0 = d;
            if life < 1.0 {
                if inner == outer {
                    d0 = d * life;
                } else {
                    d0 = d * (1.0 - smoothstep(outer, inner, clamp(length(shape), 0.0, 1.0)));
                }
            }
            let eaten = mix(d0 - (1.0 - noise_value), d0 + noise_value, d0) * hold;

            let outward = normalize(c + vec3<f32>(0.0, 0.0, 1e-4));
            let detail = vec3<f32>(low_normal.xy * NOISE_STRENGTH_LOW + high_normal.xy * mix(0.5, 1.0, clamp(n_low - 0.5, 0.0, 1.0)) * far, 0.0);
            let n = view * (mix(outward * view, volume_normal, VOLUME_NORMAL_BLEND) + detail * NOISE_NORMAL * mix(1.0, 2.0, clamp((200.0 - distance(p, centre)) * 0.005, 0.0, 1.0)));

            let probe = sample_vol(ci, clamp(mix(c * dot(outward, n), normalize(n + vec3<f32>(0.0, 0.0, 0.5)) * length(c), vec3<f32>(0.2)) + 0.5, vec3<f32>(0.03), vec3<f32>(0.97)));
            let mu = dot(mix(outward, n, NOISE_NORMAL_DIRECT), multi.sun_dir.xyz);
            let lit = (pow(clamp(mu * 0.8 + 0.2, 0.0, 1.0), 1.5) + pow(clamp(mu * 1.4 - 0.5, 0.0, 1.0), 3.0)) * probe.a;
            var ambient = saturate1(mix(0.3, 1.0, probe.b) * (multi.sky_color.rgb + multi.sun_color.rgb * 0.15), 1.1);
            ambient = normalize(ambient + 0.001) * min(length(ambient), 4.0);
            var col = (ambient * clamp(1.0 - min(0.25, eaten), 0.0, 1.0) * clamp(1.0 - (d0 * 2.4 - eaten) * INTERIOR_DARKENING, 0.0, 1.0) * noise_value * (0.75 + lit * 0.25) * (1.0 + n.z * 0.5) * AMBIENT
                + multi.sun_color.rgb * (0.5 * lit) * DIRECT) * cloud.tint.rgb;
            if blast_flash > 0.001 {
                col += vec3<f32>(3.6, 1.35, 0.30) * blast_flash * (0.45 + 0.55 * clamp(1.0 - d0, 0.0, 1.0));
            }
            let ao = smoothstep(0.0, 0.2, eaten + 0.3) * clamp((AO_DISTANCE - max(0.0, t_scene - t)) / AO_DISTANCE, 0.0, 1.0) * d0 * 6.0 * AO_STRENGTH;

            let e_pos = max(eaten, 0.0);
            let wt = e_pos + 1e-4 * w;
            eaten_sum += e_pos;
            col_sum += col * wt;
            lit_sum += lit * wt;
            wt_sum += wt;
            ao_step = max(ao_step, ao);
            hit_any = true;
        }

        if hit_any {
            let col_comb = col_sum / wt_sum;
            let lit_comb = lit_sum / wt_sum;
            let a = smoothstep(0.0, 0.2 / (DENSITY * mix(0.5, 2.0, acc.a)), eaten_sum);
            let layer = vec4<f32>(col_comb * a, a);
            for (var k = 0; k < i32(RAY_STEP * 0.5); k++) {
                acc += layer * (1.0 - acc.a);
                sun_sum += lit_comb;
                ao_sum += ao_step;
            }
            if front_depth == 0.0 && acc.a >= 0.42 {
                let clip = multi.view_proj * vec4<f32>(p, 1.0);
                if clip.w > 0.0 {
                    front_depth = clamp(clip.z / clip.w, 0.0, 1.0);
                }
            }
        }
        t += stride;
    }

    if acc.a > 1e-5 {
        let edge = clamp(ao_sum - acc.a * 0.2, 0.0, 1.0);
        acc = vec4<f32>(acc.rgb * (1.0 - edge), min(1.0, acc.a + edge));
        let along = pow(clamp(dot(rd, multi.sun_dir.xyz), 0.0, 1.0), 4.0) * 0.25;
        let sun2 = multi.sun_color.rgb * multi.sun_color.rgb;
        let lit_smoke = acc.rgb * (1.0 + sun2 * ((along + pow(along, 50.0) * 8.0) * (1.0 - sqrt(acc.a)) * acc.a) * sun_sum * RIM_LIGHT);
        color = color * (1.0 - clamp(acc.a, 0.0, 0.9999)) + lit_smoke;
    }
    return CompositeOut(vec4<f32>(color, 1.0), vec4<f32>(front_depth, 0.0, 0.0, 0.0));
}

// Horizon-Based Ground-Truth Ambient Occlusion (Jimenez et al. 2016 / Intel XeGTAO)
// plus 5x5 edge-aware cross-bilateral denoiser. Modulates indirect lighting only.

const PI: f32 = 3.14159265;
const HALF_PI: f32 = 1.57079633;

struct GtaoParams {
    // xy: full depth dims, zw: ao target dims
    dims: vec4<f32>,
    // x: tan(fov_x/2), y: tan(fov_y/2), z: near (m), w: far (m)
    proj: vec4<f32>,
    // x: radius (m), y: power, z: falloff_start, w: falloff_end
    radius: vec4<f32>,
    // x: slices, y: steps_per_side, z: scale_shift (1 for full-res, 2 for half-res), w: unused
    counts: vec4<u32>,
}

@group(0) @binding(0) var<uniform> params: GtaoParams;
// In gtao_main: resolved_depth (R32Float). In gtao_denoise: ao_raw (Rgba16Float).
@group(0) @binding(1) var src_a: texture_2d<f32>;
// Resolved view-space normals (Rgba16Float: xyz = unit view normal, w = valid).
@group(0) @binding(2) var src_normal: texture_2d<f32>;
@group(0) @binding(3) var dst_ao: texture_storage_2d<rgba16float, write>;

fn linear_z(rev_d: f32) -> f32 {
    let near = params.proj.z;
    let far = params.proj.w;
    return (near * far) / max(near + rev_d * (far - near), 1e-6);
}

fn view_pos(uv: vec2<f32>, z: f32) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    return vec3<f32>(ndc.x * params.proj.x * z, ndc.y * params.proj.y * z, -z);
}

fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

fn fast_acos(x: f32) -> f32 {
    return acos(clamp(x, -1.0, 1.0));
}

fn integrate_arc(h1: f32, h2: f32, n: f32) -> f32 {
    let cos_n = cos(n);
    let sin_n = sin(n);
    let a = -cos(2.0 * h1 - n) + cos_n + 2.0 * h1 * sin_n;
    let b = -cos(2.0 * h2 - n) + cos_n + 2.0 * h2 * sin_n;
    return 0.25 * (a + b);
}

@compute @workgroup_size(8, 8)
fn gtao_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let ao_w = u32(params.dims.z);
    let ao_h = u32(params.dims.w);
    if id.x >= ao_w || id.y >= ao_h {
        return;
    }
    let scale = params.counts.z;
    let full_w = i32(params.dims.x);
    let full_h = i32(params.dims.y);
    let full_p = clamp(vec2<i32>(id.xy * scale + (scale >> 1u)), vec2<i32>(0), vec2<i32>(full_w - 1, full_h - 1));

    let rev_d = textureLoad(src_a, full_p, 0).r;
    let norm_w = textureLoad(src_normal, full_p, 0);
    if rev_d <= 0.0 || norm_w.w < 0.5 {
        textureStore(dst_ao, id.xy, vec4<f32>(1.0, 1e6, 0.0, 1.0));
        return;
    }

    let center_z = linear_z(rev_d);
    let center_uv = (vec2<f32>(full_p) + 0.5) / params.dims.xy;
    let p_v = view_pos(center_uv, center_z);
    let v_dir = normalize(-p_v);
    let n_v = normalize(norm_w.xyz);

    let radius_m = params.radius.x;
    let falloff_start = params.radius.z;
    let falloff_end = params.radius.w;
    let inv_falloff = 1.0 / max(falloff_end - falloff_start, 0.001);

    // Project world-space radius to full-res screen pixels.
    let screen_radius = clamp((radius_m * 0.5 * params.dims.y) / max(center_z * params.proj.y, 0.001), 2.5, 84.0);
    if screen_radius < 2.6 {
        textureStore(dst_ao, id.xy, vec4<f32>(1.0, center_z, 0.0, 1.0));
        return;
    }

    let slices = params.counts.x;
    let steps = params.counts.y;
    let noise_angle = ign(vec2<f32>(id.xy));
    let noise_step = ign(vec2<f32>(id.xy) + vec2<f32>(17.0, 31.0));

    var visibility = 0.0;
    for (var s = 0u; s < slices; s++) {
        let phi = (f32(s) + noise_angle) * (PI / f32(slices));
        let omega = vec2<f32>(cos(phi), sin(phi));
        // Screen +Y goes down while view +Y goes up.
        let dir_v = vec3<f32>(omega.x, -omega.y, 0.0);
        let ortho_dir = dir_v - dot(dir_v, v_dir) * v_dir;
        let axis = normalize(cross(ortho_dir, v_dir));
        let proj_n = n_v - axis * dot(n_v, axis);
        let proj_n_len = length(proj_n);
        if proj_n_len < 1e-4 {
            visibility += 1.0;
            continue;
        }
        let proj_n_unit = proj_n / proj_n_len;
        let sgn = select(-1.0, 1.0, dot(ortho_dir, proj_n_unit) >= 0.0);
        let n_angle = sgn * fast_acos(dot(proj_n_unit, v_dir));

        // Initialize horizon cosines to -1 (180 deg away from V); clamped to tangent plane after search.
        var max_c1 = -1.0;
        var max_c2 = -1.0;

        for (var step = 0u; step < steps; step++) {
            let t = (f32(step) + 0.15 + 0.85 * noise_step) / f32(steps);
            let px_off = max(t * t * screen_radius, 1.5);
            let offset_px = omega * px_off;

            // Positive direction along slice
            let p1 = vec2<i32>(round(vec2<f32>(full_p) + offset_px));
            if p1.x >= 0 && p1.x < full_w && p1.y >= 0 && p1.y < full_h {
                let d1 = textureLoad(src_a, p1, 0).r;
                if d1 > 0.0 {
                    let uv1 = (vec2<f32>(p1) + 0.5) / params.dims.xy;
                    let delta = view_pos(uv1, linear_z(d1)) - p_v;
                    let dist = length(delta);
                    if dist > 0.01 && dist < falloff_end {
                        let weight = clamp((falloff_end - dist) * inv_falloff, 0.0, 1.0);
                        let c = dot(delta / dist, v_dir);
                        max_c1 = max(max_c1, mix(-1.0, c, weight));
                    }
                }
            }

            // Negative direction along slice
            let p2 = vec2<i32>(round(vec2<f32>(full_p) - offset_px));
            if p2.x >= 0 && p2.x < full_w && p2.y >= 0 && p2.y < full_h {
                let d2 = textureLoad(src_a, p2, 0).r;
                if d2 > 0.0 {
                    let uv2 = (vec2<f32>(p2) + 0.5) / params.dims.xy;
                    let delta = view_pos(uv2, linear_z(d2)) - p_v;
                    let dist = length(delta);
                    if dist > 0.01 && dist < falloff_end {
                        let weight = clamp((falloff_end - dist) * inv_falloff, 0.0, 1.0);
                        let c = dot(delta / dist, v_dir);
                        max_c2 = max(max_c2, mix(-1.0, c, weight));
                    }
                }
            }
        }

        let h_pos = clamp(fast_acos(max_c1), n_angle - HALF_PI, n_angle + HALF_PI);
        let h_neg = clamp(-fast_acos(max_c2), n_angle - HALF_PI, n_angle + HALF_PI);
        visibility += proj_n_len * integrate_arc(h_neg, h_pos, n_angle);
    }

    let ao = pow(clamp(visibility / f32(slices), 0.0, 1.0), params.radius.y);
    textureStore(dst_ao, id.xy, vec4<f32>(ao, center_z, 0.0, 1.0));
}

@compute @workgroup_size(8, 8)
fn gtao_denoise(@builtin(global_invocation_id) id: vec3<u32>) {
    let ao_w = i32(params.dims.z);
    let ao_h = i32(params.dims.w);
    if i32(id.x) >= ao_w || i32(id.y) >= ao_h {
        return;
    }
    let scale = i32(params.counts.z);
    let full_w = i32(params.dims.x);
    let full_h = i32(params.dims.y);
    let center = textureLoad(src_a, vec2<i32>(id.xy), 0);
    let center_z = center.g;
    if center_z > 1e5 {
        textureStore(dst_ao, id.xy, vec4<f32>(1.0, center_z, 0.0, 1.0));
        return;
    }
    let full_c = clamp(vec2<i32>(id.xy) * scale + (scale >> 1), vec2<i32>(0), vec2<i32>(full_w - 1, full_h - 1));
    let n_c = textureLoad(src_normal, full_c, 0).xyz;

    var sum = 0.0;
    var w_sum = 0.0;
    let inv_z_sigma = 1.0 / max(center_z * 0.045, 0.02);

    for (var dy = -2; dy <= 2; dy++) {
        for (var dx = -2; dx <= 2; dx++) {
            let sp = clamp(vec2<i32>(id.xy) + vec2<i32>(dx, dy), vec2<i32>(0), vec2<i32>(ao_w - 1, ao_h - 1));
            let s = textureLoad(src_a, sp, 0);
            let fp = clamp(sp * scale + (scale >> 1), vec2<i32>(0), vec2<i32>(full_w - 1, full_h - 1));
            let n_s = textureLoad(src_normal, fp, 0).xyz;
            let spatial = exp(-f32(dx * dx + dy * dy) * 0.22);
            let depth_w = exp(-abs(s.g - center_z) * inv_z_sigma);
            let norm_w = pow(max(dot(n_c, n_s), 0.0), 4.0);
            let w = spatial * depth_w * norm_w;
            sum += s.r * w;
            w_sum += w;
        }
    }
    let ao = select(center.r, sum / w_sum, w_sum > 1e-5);
    textureStore(dst_ao, id.xy, vec4<f32>(clamp(ao, 0.0, 1.0), center_z, 0.0, 1.0));
}

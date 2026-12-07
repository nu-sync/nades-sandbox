// Modular CS2 PBR lighting, parallax-corrected indoor cubemaps (EnvMapArray),
// and indoor direct lights (light_omni2, light_barn, light_rect) with 4-channel baked shadow masks.
// Verified against ValveResourceFormat (Source 2 Viewer) lighting_barn.slang, lighting_common.slang, SceneEnvMap.cs.
// Concatenated after common.wgsl for both map.wgsl and transparent.wgsl.

const DIRECTION_MAX_XY: f32 = 0.99619;

fn shadow_bicubic(t: u32, uv: vec2<f32>, size: f32) -> vec4<f32> {
    let texel = uv * size - 0.5;
    let base = floor(texel);
    let f = texel - base;
    let f2 = f * f;
    let f3 = f2 * f;
    let w0 = (-f3 + 3.0 * f2 - 3.0 * f + 1.0) / 6.0;
    let w1 = (3.0 * f3 - 6.0 * f2 + 4.0) / 6.0;
    let w2 = (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) / 6.0;
    let w3 = f3 / 6.0;
    let weight0 = w0 + w1;
    let weight1 = w2 + w3;
    let uv0 = (base + w1 / weight0 - 1.5) / size;
    let uv1 = (base + w3 / weight1 + 0.5) / size;
    var s = textureSampleLevel(textures[t], clamp_sampler, vec2<f32>(uv0.x, uv0.y), 0.0) * weight0.x * weight0.y;
    s += textureSampleLevel(textures[t], clamp_sampler, vec2<f32>(uv1.x, uv0.y), 0.0) * weight1.x * weight0.y;
    s += textureSampleLevel(textures[t], clamp_sampler, vec2<f32>(uv0.x, uv1.y), 0.0) * weight0.x * weight1.y;
    s += textureSampleLevel(textures[t], clamp_sampler, vec2<f32>(uv1.x, uv1.y), 0.0) * weight1.x * weight1.y;
    return s;
}

fn lightmap_shading(irradiance: vec3<f32>, direction: vec3<f32>, normal_ts: vec3<f32>) -> vec3<f32> {
    var xy = direction.xy * 2.0 - 1.0;
    xy *= DIRECTION_MAX_XY / max(DIRECTION_MAX_XY, length(xy));
    let light = vec3<f32>(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
    let non_directional = irradiance * clamp(direction.z, 0.0, 1.0);
    let n_dot_l = max(dot(light, normal_ts), 0.0);
    return n_dot_l * (irradiance - non_directional) / light.z + non_directional;
}

fn d_ggx(n_dot_h: f32, alpha: f32) -> f32 {
    let a = n_dot_h * alpha;
    let k = min(alpha / (1.0 - n_dot_h * n_dot_h + a * a), 453.5);
    return k * k;
}

fn vis_schlick(n_dot_l: f32, n_dot_v: f32, roughness: f32) -> f32 {
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    return 1.0 / (4.0 * max((n_dot_l * (1.0 - k) + k) * (n_dot_v * (1.0 - k) + k), 0.0001));
}

fn env_brdf(f0: vec3<f32>, roughness: f32, n_dot_v: f32) -> vec3<f32> {
    let c0 = vec4<f32>(-1.0, -0.0275, -0.572, 0.022);
    let c1 = vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let r = roughness * c0 + c1;
    let a004 = min(r.x * r.x, exp2(-9.28 * n_dot_v)) * r.x + r.y;
    let ab = vec2<f32>(-1.04, 1.04) * a004 + r.zw;
    return f0 * ab.x + ab.y;
}

// Jimenez et al. 2016 multi-bounce ambient occlusion approximation: restores warm indirect color in creases.
fn multi_bounce_ao(ao: f32, albedo: vec3<f32>) -> vec3<f32> {
    let a = 2.0404 * albedo - 0.3324;
    let b = -4.7951 * albedo + 0.6417;
    let c = 2.7552 * albedo + 0.6903;
    return max(vec3<f32>(ao), ((ao * a + b) * ao + c) * ao);
}

// Lagarde specular occlusion from normal-view angle, AO, and roughness.
fn specular_occlusion(n_dot_v: f32, ao: f32, roughness: f32) -> f32 {
    return clamp(pow(n_dot_v + ao, exp2(-16.0 * roughness - 1.0)) - 1.0 + ao, 0.0, 1.0);
}

struct EnvSample {
    radiance: vec3<f32>,
    coverage: f32,
}

// Box-projected parallax-corrected indoor cubemap sampling (Source 2 EnvMapArray).
// Evaluates overlapping volumes in priority order (highest indoor_outdoor_level, then smallest volume)
// with smooth edge-fade blending and optional SH radiance normalization.
fn sample_env_maps(world: vec3<f32>, n: vec3<f32>, refl_dir: vec3<f32>, roughness: f32, indirect: vec3<f32>, range: vec2<u32>) -> EnvSample {
    var out = EnvSample(vec3<f32>(0.0), 0.0);
    if (frame.quality_flags.x & Q_INDOOR_CUBEMAPS) == 0u || frame.probe_info.w <= 0.0 || range.y == 0u {
        return out;
    }
    let ind_luma = dot(indirect, LUMA);
    let rough_mip = sqrt(clamp(roughness, 0.0, 1.0));
    let end = range.x + range.y;

    for (var k = range.x; k < end; k++) {
        if out.coverage > 0.99 {
            break;
        }
        let v = env_maps[slot_lists[k]];
        // Scene metres -> entity-local Source Hammer units (rigid transform).
        let local_pos = (v.to_local * vec4<f32>(world, 1.0)).xyz;
        var edge = 0.0;
        if v.env_info.y != 0u {
            // Box projection containment + edge fade (Hammer units).
            let d_min = local_pos - v.box_mins.xyz;
            let d_max = v.box_maxs.xyz - local_pos;
            if min(min3(d_min), min3(d_max)) <= 0.0 {
                continue;
            }
            let f_min = clamp(d_min * v.inv_edge.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
            let f_max = clamp(d_max * v.inv_edge.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
            edge = smoothstep(0.0, 1.0, min(min3(f_min), min3(f_max)));
        } else {
            // Sphere projection containment + radial edge fade (Hammer units).
            let radius = max(v.proj_maxs.w, 1.0);
            let dist_from_center = length(local_pos);
            if dist_from_center >= radius {
                continue;
            }
            edge = smoothstep(0.0, 1.0, clamp((radius - dist_from_center) * v.inv_edge.x, 0.0, 1.0));
        }

        let weight = edge * (1.0 - out.coverage);
        if weight <= 0.0001 {
            continue;
        }

        let local_r = (v.to_local * vec4<f32>(refl_dir, 0.0)).xyz;
        var cube_dir = normalize(local_r);
        if v.env_info.y != 0u {
            // Oriented box parallax intersection in entity-local Source Hammer coordinates.
            // Already in cubemap face frame: NO extra axis swizzle!
            let safe_r = select(local_r, vec3<f32>(1e-6), abs(local_r) < vec3<f32>(1e-6));
            let t0 = (v.proj_mins.xyz - local_pos) / safe_r;
            let t1 = (v.proj_maxs.xyz - local_pos) / safe_r;
            let dist = abs(min3(max(t0, t1)));
            let raw_hit = local_pos + local_r * dist;
            let hit_dir = select(cube_dir, normalize(raw_hit), dot(raw_hit, raw_hit) > 1e-8);
            // Smoothly relax parallax toward local_r on very rough surfaces (matches S2V).
            cube_dir = normalize(mix(hit_dir, cube_dir, roughness * roughness));
        }

        let lod = clamp(rough_mip * v.box_maxs.w, 0.0, v.box_maxs.w);
        var c = textureSampleLevel(env_cube_array, clamp_sampler, cube_dir, v.env_info.x, lod).rgb * v.inv_edge.w;

        // Per-cubemap L0/L1 SH normalization (Source 2 CUBEMAP_RADIANCE_SH) when present.
        if v.box_mins.w > 0.5 {
            let baked_luma = max(dot(vec4<f32>(n, 1.0), v.normalization_sh), 0.002);
            let max_scale = mix(1.0, 1.6, roughness);
            let spec_norm = clamp(ind_luma / baked_luma, 0.15, max_scale);
            c *= spec_norm;
        }

        out.radiance += c * weight;
        out.coverage += weight;
    }
    return out;
}

// Samples blended environment reflection: parallax-corrected indoor cubemaps where covered,
// smoothly falling back to outdoor sky_cube (scaled by indirect ratio) where coverage < 1.
fn sample_environment_reflection(
    world: vec3<f32>,
    n: vec3<f32>,
    r: vec3<f32>,
    roughness: f32,
    indirect: vec3<f32>,
    visibility: f32,
    wetness: f32,
    env_range: vec2<u32>,
    has_sky_ambient: bool,
    sky_ambient_in: vec3<f32>,
) -> vec3<f32> {
    let indoor = sample_env_maps(world, n, r, roughness, indirect, env_range);
    var total = indoor.radiance;

    let rem = clamp(1.0 - indoor.coverage, 0.0, 1.0);
    if rem > 0.001 && frame.sky_info.x > 0.5 {
        let sky_refl = sky_at(r, roughness * frame.sky_info.y);
        var sky_ambient = sky_ambient_in;
        if !has_sky_ambient {
            sky_ambient = sky_at(n, frame.sky_info.z);
        }
        let sky_light = dot(sky_ambient, LUMA) + 0.0001;
        let scale = min(dot(indirect, LUMA) / sky_light, 1.0);
        let sky_open = mix(0.32, 1.0, smoothstep(0.0, 0.35, visibility));
        let wet_scale = mix(1.0, sky_open, wetness);
        total += sky_refl * scale * wet_scale * rem;
    }
    return total;
}

struct DirectResult {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
}

// Evaluates indoor direct lights (light_omni2, light_barn, light_rect; Dynamic & Stationary only)
// overlapping this draw's AABB, modulated by all 4 channels of the baked shadow mask.
fn evaluate_indoor_lights(
    world: vec3<f32>,
    n: vec3<f32>,
    v: vec3<f32>,
    f0: vec3<f32>,
    roughness: f32,
    n_dot_v: f32,
    baked_shadows: vec4<f32>,
    light_range: vec2<u32>,
    allow_specular: bool,
) -> DirectResult {
    var acc = DirectResult(vec3<f32>(0.0), vec3<f32>(0.0));
    if (frame.quality_flags.x & Q_INDOOR_LIGHTS) == 0u || frame.quality_flags.w == 0u || light_range.y == 0u {
        return acc;
    }
    let refl = reflect(-v, n);
    let end = light_range.x + light_range.y;

    for (var k = light_range.x; k < end; k++) {
        let light = indoor_lights[slot_lists[k]];
        let range = max(light.pos_range.w, 0.01);
        let to_center = light.pos_range.xyz - world;
        let center_dist_sq = dot(to_center, to_center);
        if center_dist_sq >= range * range {
            continue;
        }

        // 4-channel baked shadow mask modulation (channels 0..3).
        var vis = 1.0;
        let ch = light.light_info.y;
        if ch < 4u {
            let ch_mask = vec4<f32>(
                select(0.0, 1.0, ch == 0u),
                select(0.0, 1.0, ch == 1u),
                select(0.0, 1.0, ch == 2u),
                select(0.0, 1.0, ch == 3u),
            );
            vis = clamp(1.0 - dot(baked_shadows, ch_mask), 0.0, 1.0);
        }
        if vis <= 0.001 {
            continue;
        }

        let kind = light.light_info.x;
        let lflags = light.light_info.z;
        let fwd = light.dir_param.xyz;
        let right = light.right_param.xyz;
        let up = normalize(cross(fwd, right));
        let eff_rough = clamp(max(roughness, light.extra.x), 0.04, 1.0);
        let alpha = eff_rough * eff_rough;

        var l_diff_vec = to_center;
        var l_spec_vec = to_center;
        var shape_atten = 1.0;
        var dist_atten = 1.0;
        var spec_alpha = alpha;
        var spec_norm = 1.0;

        let skirt = clamp(light.color_skirt.w, 0.001, 0.999);
        let center_dist = sqrt(max(center_dist_sq, 1e-6));
        let range_fade = 1.0 - smoothstep(range * (1.0 - skirt), range, center_dist);

        if kind == 0u {
            // light_omni2: inverse-square from 2.54 m ref distance (pre-multiplied in color_skirt.rgb)
            let inv_d = 1.0 / center_dist;
            let l_dir = to_center * inv_d;
            if (lflags & LIGHT_SPOT_CONE) != 0u {
                let cos_theta = dot(-l_dir, fwd);
                let cone_lo = light.right_param.w;
                let cone_hi = max(light.dir_param.w, cone_lo + 1e-4);
                let spot = smoothstep(cone_lo, cone_hi, cos_theta);
                shape_atten = spot * spot;
            }
            dist_atten = range_fade / max(center_dist_sq, 0.0254 * 0.0254);
            let src_r = light.shape.x;
            if src_r > 0.001 {
                spec_alpha = clamp(alpha + src_r / (2.0 * max(center_dist, 0.1)), alpha, 1.0);
                let ra = alpha / spec_alpha;
                spec_norm = ra * ra;
            }
        } else if kind == 1u {
            // light_barn: Source 2 shaped rectangular/superellipse frustum (perspective or ortho)
            let local_z = dot(-to_center, fwd);
            if local_z <= 0.001 {
                continue;
            }
            let local_x = dot(-to_center, right) - light.extra.z * local_z;
            let local_y = dot(-to_center, up) - light.extra.w * local_z;
            let hw = max(light.shape.x, 0.02);
            let hh = max(light.shape.y, 0.02);
            var u_norm: f32;
            var v_norm: f32;
            if (lflags & LIGHT_BARN_ORTHO) != 0u {
                u_norm = abs(local_x) / hw;
                v_norm = abs(local_y) / hh;
                dist_atten = range_fade;
            } else {
                let near_m = max(light.dir_param.w, 0.01);
                let scale_z = (local_z + near_m) / near_m;
                u_norm = abs(local_x) / (hw * scale_z);
                v_norm = abs(local_y) / (hh * scale_z);
                let falloff_sq = max(light.right_param.w, 0.001);
                let eye_z = local_z + near_m;
                let eye_dist_sq = eye_z * eye_z + local_x * local_x + local_y * local_y;
                dist_atten = range_fade * (falloff_sq / max(eye_dist_sq, falloff_sq));
            }
            let soft_x = clamp(light.shape.z, 0.02, 0.99);
            let soft_y = clamp(light.shape.w, 0.02, 0.99);
            let mx = 1.0 - smoothstep(1.0 - soft_x, 1.0, u_norm);
            let my = 1.0 - smoothstep(1.0 - soft_y, 1.0, v_norm);
            // Blend rectangle (0) vs ellipse (1) via barn shape param
            let ell = 1.0 - smoothstep(1.0 - max(soft_x, soft_y), 1.0, sqrt(u_norm * u_norm + v_norm * v_norm));
            shape_atten = mix(mx * my, ell, clamp(light.extra.y, 0.0, 1.0));
        } else {
            // light_rect: rectangular/disc area light with representative-point specular
            let local_z = dot(-to_center, fwd);
            if local_z <= 0.001 {
                continue;
            }
            let hw = max(light.shape.x, 0.02);
            let hh = max(light.shape.y, 0.02);
            var px = clamp(dot(-to_center, right), -hw, hw);
            var py = clamp(dot(-to_center, up), -hh, hh);
            if light.shape.w > 0.5 {
                // Disc emitter clamp
                let d2 = (px / hw) * (px / hw) + (py / hh) * (py / hh);
                if d2 > 1.0 {
                    let s = inverseSqrt(d2);
                    px *= s;
                    py *= s;
                }
            }
            let closest_diff = light.pos_range.xyz + right * px + up * py;
            l_diff_vec = closest_diff - world;

            let r_dot_f = dot(refl, fwd);
            if r_dot_f < -0.001 {
                let t_plane = dot(to_center, fwd) / r_dot_f;
                let hit_on_plane = (world + refl * max(t_plane, 0.0)) - light.pos_range.xyz;
                let rx = clamp(dot(hit_on_plane, right), -hw, hw);
                let ry = clamp(dot(hit_on_plane, up), -hh, hh);
                l_spec_vec = (light.pos_range.xyz + right * rx + up * ry) - world;
            } else {
                l_spec_vec = l_diff_vec;
            }
            let area_r = sqrt(hw * hh);
            let d_eval_sq = min(center_dist_sq, dot(l_diff_vec, l_diff_vec));
            dist_atten = range_fade / max(d_eval_sq, 0.0254 * 0.0254);
            let d_spec = sqrt(max(dot(l_spec_vec, l_spec_vec), 1e-4));
            spec_alpha = clamp(alpha + area_r / (2.0 * max(d_spec, 0.15)), alpha, 1.0);
            let ra = alpha / spec_alpha;
            spec_norm = ra * ra;
            let emit_cos = clamp(local_z / center_dist, 0.0, 1.0);
            shape_atten = smoothstep(0.0, 0.25, emit_cos);
        }

        if shape_atten <= 0.0005 || dist_atten <= 0.00001 {
            continue;
        }

        let d_diff_sq = dot(l_diff_vec, l_diff_vec);
        let l_diff = l_diff_vec * inverseSqrt(max(d_diff_sq, 1e-6));
        let n_dot_l = max(dot(n, l_diff), 0.0);
        if n_dot_l <= 0.0001 {
            continue;
        }

        let radiance = light.color_skirt.rgb * (vis * shape_atten * dist_atten);
        if (lflags & LIGHT_RENDER_DIFFUSE) != 0u {
            acc.diffuse += radiance * n_dot_l;
        }

        if allow_specular && (lflags & LIGHT_RENDER_SPECULAR) != 0u {
            let l_spec = normalize(l_spec_vec);
            let n_dot_ls = max(dot(n, l_spec), 0.0);
            if n_dot_ls > 0.0001 {
                let h = normalize(v + l_spec);
                let n_dot_h = max(dot(n, h), 0.0);
                let v_dot_h = max(dot(l_spec, h), 0.0);
                let f = mix(f0, vec3<f32>(1.0), pow(1.0 - v_dot_h, 5.0));
                let spec = d_ggx(n_dot_h, spec_alpha) * spec_norm * vis_schlick(n_dot_ls, n_dot_v, eff_rough) * n_dot_ls * f;
                acc.specular += spec * radiance;
            }
        }
    }
    return acc;
}

// Dynamic throw point lights (fire, flash, HE, up to 8): three.js PointLight diffuse Lambert / pi.
fn evaluate_throw_point_light(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let count = min(frame.point_meta.x, 8u);
    if count == 0u {
        return vec3<f32>(0.0);
    }
    var acc = vec3<f32>(0.0);
    for (var i = 0u; i < count; i++) {
        let pt = frame.points[i];
        if pt.w <= 0.0 {
            continue;
        }
        let col = frame.point_colors[i];
        let fall = frame.point_falloffs[i];
        let to_light = pt.xyz - world;
        let dist_m = length(to_light);
        let d = dist_m / fall.y;
        if col.w > 0.0 && d >= col.w {
            continue;
        }
        var falloff = 1.0 / max(pow(d, fall.x), 0.01);
        if col.w > 0.0 {
            let edge = clamp(1.0 - pow(d / col.w, 4.0), 0.0, 1.0);
            falloff *= edge * edge;
        }
        let l_dir = to_light / max(dist_m, 1e-6);
        acc += col.rgb * (pt.w * falloff * max(dot(n, l_dir), 0.0) * 0.318309886);
    }
    return acc;
}

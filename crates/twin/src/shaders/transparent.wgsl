// Post-opaque refractive & transparent pass (concatenated after common.wgsl + lighting.wgsl):
// - csgo_water_fancy.vfx: depth-based Beer-Lambert absorption, dual-layer ripple normals, refracted opaque scene,
//   parallax-corrected indoor cubemap / sky Fresnel reflection, crisp sun & indoor light sparkle, and shoreline foam.
// - csgo_glass.vfx: physical Schlick Fresnel reflection from local cubemap / sky + tinted translucent scene transmission.
// - csgo_effects.vfx: depth-feathered unlit surfaces reading real g_tMask1..3 textures (noise fallback) + resolved depth.

@group(2) @binding(0) var scene_copy: texture_2d<f32>;
@group(2) @binding(1) var resolved_depth: texture_2d<f32>;
@group(2) @binding(2) var ao_tex: texture_2d<f32>;

fn hash21(p_in: vec2<f32>) -> f32 {
    var p = fract(p_in * vec2<f32>(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

fn value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn water_ripple_normal(world_xz: vec2<f32>, t: f32) -> vec3<f32> {
    // Dual-layer animated capillary ripples in world metres.
    let p1 = world_xz * 2.6 + vec2<f32>(t * 0.18, t * 0.11);
    let p2 = world_xz * 5.3 + vec2<f32>(-t * 0.14, t * 0.22);
    let eps = 0.035;
    let h0 = value_noise(p1) * 0.65 + value_noise(p2) * 0.35;
    let hx = value_noise(p1 + vec2<f32>(eps, 0.0)) * 0.65 + value_noise(p2 + vec2<f32>(eps, 0.0)) * 0.35;
    let hz = value_noise(p1 + vec2<f32>(0.0, eps)) * 0.65 + value_noise(p2 + vec2<f32>(0.0, eps)) * 0.35;
    let dx = (hx - h0) / eps;
    let dz = (hz - h0) / eps;
    return normalize(vec3<f32>(-dx * 0.115, 1.0, -dz * 0.115));
}

@fragment
fn water(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(resolved_depth));
    let pixel = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), size - 1);
    let screen_uv = in.clip.xy / max(frame.screen.xy, vec2<f32>(1.0));
    let t = frame.eye.w;
    let probe_range = in.vol_ranges.xy;
    let env_range = in.vol_ranges.zw;
    let light_range = in.draw_meta.zw;

    let bg_rev_d = textureLoad(resolved_depth, pixel, 0).r;
    if in.clip.z < bg_rev_d {
        discard;
    }
    let here_z = linear_depth_m(in.clip.z);
    let bg_z = select(here_z + 1.5, linear_depth_m(bg_rev_d), bg_rev_d > 0.0);
    let ray = in.world - frame.eye.xyz;
    let along = max(length(ray), 0.001);
    let v = -ray / along;
    // True depth along the view ray through the water column (metres).
    let water_depth = max((bg_z - here_z) * along / max(here_z, 0.001), 0.0);

    var n = normalize(in.normal);
    if !front {
        n = -n;
    }
    let ripple = water_ripple_normal(in.world.xz, t);
    n = normalize(mix(n, ripple, 0.88));

    // Local indirect scale + probe shadows for water reflection & indoor light modulation.
    var indirect = vec3<f32>(0.42);
    var indirect_scale = 0.42;
    var baked_shadows = vec4<f32>(0.0);
    var visibility = 1.0;
    if frame.probe_info.x > 0.0 && probe_range.y > 0u {
        let probe = sample_probes(in.world, n, probe_range);
        if probe.coverage > 0.05 {
            indirect = probe.irradiance / probe.coverage;
            baked_shadows = probe.shadows / probe.coverage;
            visibility = clamp(1.0 - dot(baked_shadows, frame.shadow_mask), 0.0, 1.0);
            let sky_luma = dot(sky_at(vec3<f32>(0.0, 1.0, 0.0), frame.sky_info.z), LUMA) + 0.001;
            indirect_scale = clamp(dot(indirect, LUMA) / sky_luma, 0.16, 0.78);
        }
    }

    let n_dot_v = max(dot(n, v), 0.001);
    let fresnel = 0.02 + 0.98 * pow(1.0 - n_dot_v, 5.0);
    let r = reflect(-v, n);

    // Parallax-corrected indoor cubemap where present, smoothly blending to sky outdoors.
    let indoor = sample_env_maps(in.world, n, r, 0.08, indirect, env_range);
    let sky_refl = select(vec3<f32>(0.35, 0.46, 0.56), sky_at(r, 0.8), frame.sky_info.x > 0.5) * indirect_scale;
    let reflection = indoor.radiance + sky_refl * clamp(1.0 - indoor.coverage, 0.0, 1.0);

    // Crisp sun + indoor light specular sparkle on ripples.
    var spec_total = vec3<f32>(0.0);
    if frame.sun_dir.w > 0.5 && visibility > 0.001 {
        let l = frame.sun_dir.xyz;
        let h = normalize(v + l);
        let spec = pow(max(dot(n, h), 0.0), 360.0) * 1.6;
        spec_total += frame.sun_color.rgb * spec * indirect_scale * visibility;
    }
    let indoor_direct = evaluate_indoor_lights(in.world, n, v, vec3<f32>(0.02), 0.08, n_dot_v, baked_shadows, light_range, true);
    spec_total += indoor_direct.specular;

    // Subtle shoreline foam where water meets stone/walls.
    let foam_noise = value_noise(in.world.xz * 9.0 + vec2<f32>(t * 0.3, -t * 0.2));
    let shore = (1.0 - smoothstep(0.0, 0.075, water_depth)) * smoothstep(0.40, 0.82, foam_noise);
    let foam_col = vec3<f32>(0.68, 0.74, 0.76) * max(indirect_scale, 0.32);

    let deep_scatter = vec3<f32>(0.020, 0.080, 0.098) * max(dot(frame.sun_color.rgb, LUMA) * 0.30, 0.30);
    let refl_weight = clamp(fresnel * 0.72, 0.03, 0.78);

    // Low preset fast path: alpha-blended Fresnel water without opaque-copy refraction fetch.
    if (frame.quality_flags.x & Q_WATER) == 0u {
        let alpha = clamp(1.0 - exp(-water_depth * 0.65) * (1.0 - refl_weight), 0.28, 0.92);
        var low_rgb = mix(deep_scatter, reflection, refl_weight) + spec_total;
        low_rgb = mix(low_rgb, foam_col, shore * 0.35);
        return vec4<f32>(fogged(low_rgb, in.world), alpha);
    }

    // Refracted background sample (clamped so foreground obstacles above water never bleed in).
    let refract_scale = 0.020 * clamp(water_depth * 1.1, 0.0, 1.0);
    let refract_uv = clamp(screen_uv + n.xz * refract_scale, vec2<f32>(0.001), vec2<f32>(0.999));
    let refr_px = clamp(vec2<i32>(refract_uv * frame.screen.xy), vec2<i32>(0), size - 1);
    let refr_d = textureLoad(resolved_depth, refr_px, 0).r;
    let use_uv = select(screen_uv, refract_uv, refr_d <= in.clip.z);
    let bg_color = textureSampleLevel(scene_copy, clamp_sampler, use_uv, 0.0).rgb;

    // Beer-Lambert depth absorption: clear stone visible in shallows, rich natural teal-blue with depth.
    let absorb = exp(-water_depth * vec3<f32>(0.62, 0.25, 0.19));
    let refracted = mix(deep_scatter, bg_color, absorb);

    var rgb = mix(refracted, reflection, refl_weight) + spec_total;
    rgb = mix(rgb, foam_col, shore * 0.38);
    rgb = fogged(rgb, in.world);
    return vec4<f32>(rgb, 1.0);
}

@fragment
fn glass(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let all = uvs(in);
    let size = vec2<i32>(textureDimensions(resolved_depth));
    let pixel = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), size - 1);
    let bg_rev_d = textureLoad(resolved_depth, pixel, 0).r;
    if in.clip.z < bg_rev_d {
        discard;
    }
    let mi = in.draw_meta.x;
    let probe_range = in.vol_ranges.xy;
    let env_range = in.vol_ranges.zw;
    let light_range = in.draw_meta.zw;
    let tex0 = materials[mi].tex0;
    let c = sample_tex(tex0.x, all[0], vec4<f32>(0.85, 0.92, 0.95, 0.35)) * materials[mi].factor;
    let n_tex = sample_tex(tex0.y, all[0], vec4<f32>(0.5, 0.5, 1.0, 1.0));
    let flags = materials[mi].info.z;
    let normal_ts = decode_normal(n_tex, (flags & RGB_NORMAL_1) != 0u, 1.0);
    let roughness = clamp(select(0.08, n_tex.b, tex0.y != NONE && (flags & RGB_NORMAL_1) == 0u), 0.04, 0.65);

    var ng = normalize(in.normal);
    if !front {
        ng = -ng;
    }
    let tangent = normalize(in.tangent.xyz);
    let bitangent = cross(ng, tangent) * in.tangent.w;
    let n = normalize(tangent * normal_ts.x + bitangent * normal_ts.y + ng * normal_ts.z);
    let v = normalize(frame.eye.xyz - in.world);
    let n_dot_v = max(dot(n, v), 0.001);

    // Physical dielectric glass Fresnel (IOR ~1.5 => F0 = 0.04).
    let fresnel = 0.04 + 0.96 * pow(1.0 - n_dot_v, 5.0);
    let r = reflect(-v, n);

    var indirect = vec3<f32>(0.45);
    var indirect_scale = 0.45;
    var baked_shadows = vec4<f32>(0.0);
    if frame.probe_info.x > 0.0 && probe_range.y > 0u {
        let probe = sample_probes(in.world, n, probe_range);
        if probe.coverage > 0.05 {
            indirect = probe.irradiance / probe.coverage;
            baked_shadows = probe.shadows / probe.coverage;
            let sky_luma = dot(sky_at(n, frame.sky_info.z), LUMA) + 0.001;
            indirect_scale = clamp(dot(indirect, LUMA) / sky_luma, 0.12, 0.85);
        }
    }

    // Parallax-corrected indoor cubemap where present, smoothly blending to sky outdoors.
    let indoor = sample_env_maps(in.world, n, r, roughness, indirect, env_range);
    let sky_refl = select(vec3<f32>(0.4, 0.45, 0.5), sky_at(r, roughness * frame.sky_info.y), frame.sky_info.x > 0.5) * indirect_scale;
    let env_refl = indoor.radiance + sky_refl * clamp(1.0 - indoor.coverage, 0.0, 1.0);

    if (frame.quality_flags.x & Q_GLASS) == 0u {
        let alpha = clamp(c.a * 0.5 + fresnel * 0.65, 0.12, 0.88);
        let col = mix(c.rgb * indirect_scale, env_refl, clamp(fresnel, 0.08, 0.85));
        return vec4<f32>(fogged(col, in.world), alpha);
    }

    let screen_uv = clamp(in.clip.xy / max(frame.screen.xy, vec2<f32>(1.0)) + normal_ts.xy * 0.006, vec2<f32>(0.001), vec2<f32>(0.999));
    let bg = textureSampleLevel(scene_copy, clamp_sampler, screen_uv, 0.0).rgb;
    let transmitted = bg * mix(vec3<f32>(1.0), c.rgb, clamp(c.a * 0.65 + 0.15, 0.15, 0.75));

    let refl_weight = clamp(fresnel * 0.85 + 0.06, 0.06, 0.90);
    var rgb = mix(transmitted, env_refl, refl_weight);
    if frame.sun_dir.w > 0.5 {
        let h = normalize(v + frame.sun_dir.xyz);
        rgb += frame.sun_color.rgb * pow(max(dot(n, h), 0.0), 160.0) * 0.6 * indirect_scale;
    }
    let indoor_direct = evaluate_indoor_lights(in.world, n, v, vec3<f32>(0.04), roughness, n_dot_v, baked_shadows, light_range, true);
    rgb += indoor_direct.specular;
    return vec4<f32>(fogged(rgb, in.world), 1.0);
}

@fragment
fn effects(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let all = uvs(in);
    let size = vec2<i32>(textureDimensions(resolved_depth));
    let pixel = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), size - 1);
    let bg_rev_d = textureLoad(resolved_depth, pixel, 0).r;
    if in.clip.z < bg_rev_d {
        discard;
    }
    let mi = in.draw_meta.x;
    let info_z = materials[mi].info.z;
    let fx = materials[mi].effects;
    let mask_texs = materials[mi].tex1;
    let c = sample_tex(materials[mi].tex0.x, all[0], vec4<f32>(1.0));
    let tint = in.color * materials[mi].factor;
    var opacity = c.a * tint.a * fx.w;
    let time = frame.eye.w;
    for (var k = 0u; k < 3u; k++) {
        if (info_z & (MASK_1 << k)) != 0u {
            let pan = materials[mi].masks[k];
            let mt = select(select(mask_texs.z, mask_texs.y, k == 1u), mask_texs.x, k == 0u);
            if mt != NONE {
                let muv = all[0].uv * pan.xy + pan.zw * time;
                opacity *= textureSampleGrad(textures[mt], material_sampler, muv, all[0].dx * pan.xy, all[0].dy * pan.xy).r;
            } else {
                let offset = vec2<f32>(0.37, 0.61) * f32(k) + pan.zw * time;
                opacity *= textureSampleGrad(noise, material_sampler, all[0].uv * pan.xy + offset, all[0].dx * pan.xy, all[0].dy * pan.xy).r;
            }
        }
    }
    let ray = in.world - frame.eye.xyz;
    let along = length(ray);
    var n = normalize(in.normal);
    if !front {
        n = -n;
    }
    let fr = materials[mi].fresnel;
    var fresnel = clamp(dot(-ray / max(along, 0.0001), n), 0.0001, 1.0);
    fresnel = clamp(pow(fresnel, fr.x) * fr.y, 0.0, 1.0);
    fresnel = mix(fr.z, fr.w, fresnel);
    let fd = materials[mi].fade;
    var fade = clamp(along / fd.x, 0.0, 1.0);
    fade = mix(fd.z, fd.w, fade);
    fade = pow(max(fade, 0.000001), fd.y);
    var feather = 1.0;
    if fx.x > 0.0 {
        let depth = textureLoad(resolved_depth, pixel, 0).r;
        if depth > 0.0 {
            let scene_distance = linear_depth_m(depth);
            let here = linear_depth_m(in.clip.z);
            let behind = (scene_distance - here) * along / max(here, 0.0001);
            feather = pow(clamp(behind / fx.x, 0.0001, 1.0), fx.y);
        }
    }
    opacity *= fresnel * fade * feather;
    var rgb = c.rgb * tint.rgb * fx.z;
    let f = fog(in.world);
    if (info_z & ADDITIVE) != 0u {
        rgb *= 1.0 - f.a;
    } else {
        rgb = mix(rgb, f.rgb, f.a);
    }
    return vec4<f32>(rgb, clamp(opacity, 0.0, 1.0));
}

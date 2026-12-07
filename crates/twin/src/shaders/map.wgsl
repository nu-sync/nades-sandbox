// Forward PBR map + sky pass (concatenated after common.wgsl).
// Reads denoised XeGTAO into indirect diffuse & Lagarde specular occlusion (never darkening direct sun),
// supports Jimenez multi-bounce AO (Ultra), upward-facing puddle wetness (paint.z), and backlit foliage SSS.

@group(2) @binding(0) var ao_tex: texture_2d<f32>;
@group(2) @binding(1) var resolved_depth: texture_2d<f32>;
@group(2) @binding(2) var resolved_normal: texture_2d<f32>;

const DIRECTION_MAX_XY: f32 = 0.99619;
const FLAT: vec4<f32> = vec4<f32>(0.5, 0.5, 1.0, 1.0);
const NO_HEIGHT: vec4<f32> = vec4<f32>(0.5, 1.0, 1.0, 0.0);

struct Surface {
    albedo: vec3<f32>,
    alpha: f32,
    normal: vec3<f32>,
    roughness: f32,
    metalness: f32,
    occlusion: f32,
    wetness: f32,
}

fn band_weight(difference: f32, bf: f32, raw_height: f32, softness_in: f32, mask_with_height: f32) -> f32 {
    let softness = max(softness_in, 0.0001);
    let quarter = softness * 0.25;
    let edge_denom = 0.02 + quarter;
    var crossfade = clamp(0.5 + difference / (2.0 * softness), 0.0, 1.0);
    let edge_hi = clamp((clamp(bf + difference * 0.1 + 0.2, 0.0, 1.0) - (0.98 - quarter)) / edge_denom, 0.0, 1.0);
    crossfade = mix(crossfade, 1.0, edge_hi);
    let edge_lo = clamp((edge_denom - clamp(bf + difference * 0.05 - 0.05, 0.0, 1.0)) / edge_denom, 0.0, 1.0);
    crossfade = mix(crossfade, 0.0, edge_lo);
    return clamp(crossfade * mix(0.5, raw_height, mask_with_height) * 2.0, 0.0, 1.0);
}

fn blend_layer(below: vec4<f32>, bf: f32, raw_height: f32, zero: f32, scale: f32, softness: f32, underlying: f32, mask_with_height: f32) -> vec4<f32> {
    if bf <= 0.0 {
        return vec4<f32>(0.0, 0.0, 0.0, below.w);
    }
    let signed_factor = 2.0 * bf - 1.0;
    let height_plus_signed = (raw_height - zero) * scale + signed_factor + max(below.y, 0.0);
    let difference = height_plus_signed - mix(below.z, below.w, underlying);
    let weight = band_weight(difference, bf, raw_height, softness, mask_with_height);
    var o = vec4<f32>(weight, signed_factor, 0.0, below.w);
    if weight > 0.05 {
        o.z = signed_factor * weight;
        o.w = mix(below.w, max(below.w, height_plus_signed), weight);
    }
    return o;
}

fn facing_mask(facing: vec4<f32>, band: vec2<f32>, normal: vec3<f32>) -> f32 {
    if facing.w == 0.0 {
        return 1.0;
    }
    return smoothstep(band.x, band.y, dot(facing.xyz, normal) * 0.5 + 0.5);
}

fn blend_weights(height_tex: vec2<f32>, height_scale: vec2<f32>, height_zero: vec2<f32>, blend_factor: f32, blend_softness: f32) -> vec2<f32> {
    let h1 = height_scale.x + blend_softness;
    let height1 = height_tex.x * h1;
    let h2 = height_scale.y + blend_softness;
    let h22 = height_tex.y * (height_scale.y - blend_softness);
    let blend1 = (-height_zero.x * h1 - ((1.0 - height_zero.y) * h2)) - blend_softness;
    let blend2 = (1.0 - height_zero.x) * h1 - ((-height_zero.y) * h2);
    let h2x = h22 + mix(blend1, blend2, blend_factor);
    var weights = max(vec2<f32>(height1, h2x) - vec2<f32>(max(height1, h2x) - blend_softness), vec2<f32>(0.0));
    weights.x += 0.001;
    return weights / (weights.x + weights.y);
}

fn blend_modulation(blend_factor: f32, mask: f32, softness: f32) -> f32 {
    return smoothstep(max(0.0, mask - softness), min(1.0, mask + softness), blend_factor);
}

fn environment(mi: u32, in: Varyings, uv0: Uv, uv1: Uv, alpha_cutoff: f32, skip_binary_discard: bool) -> Surface {
    let info = materials[mi].info;
    let flags = info.z;
    let layers = info.y;
    let tex0 = materials[mi].tex0;
    var s: Surface;
    let at1 = layer_uv(mi, 0u, (flags & UV2_1) != 0u, uv0, uv1);
    let c1 = sample_tex(tex0.x, at1, vec4<f32>(1.0));
    if alpha_cutoff >= 0.0 && !skip_binary_discard && c1.a < alpha_cutoff {
        discard;
    }
    let h1 = sample_tex(tex0.w, at1, NO_HEIGHT);
    let n1 = sample_tex(tex0.y, at1, FLAT);
    let la0 = materials[mi].layer_a[0];
    let lb0 = materials[mi].layer_b[0];
    let lc0 = materials[mi].layer_c[0];
    let tint_mask1 = contrast_brightness(h1.g, la0.x, la0.y);
    var albedo = layer_color(mi, 0u, c1.rgb, tint_mask1, (flags & MODEL_TINT_1) != 0u);
    var normal = decode_normal(n1, (flags & RGB_NORMAL_1) != 0u, lb0.w);
    var roughness = contrast_brightness(select(1.0, n1.b, tex0.y != NONE && (flags & RGB_NORMAL_1) == 0u), lc0.x, lc0.y);
    var metalness = h1.a * lc0.z;
    var occlusion = c1.a;
    var w2 = 0.0;
    var w3 = 0.0;
    var tint_mask2 = 0.0;
    var tint_mask3 = 0.0;
    let surface_normal = normalize(in.normal);
    if layers >= 2u {
        let facing_range = materials[mi].facing_range;
        let paint2 = in.paint.x * facing_mask(materials[mi].facing[0], facing_range.xy, surface_normal);
        let paint3 = in.paint.y * facing_mask(materials[mi].facing[1], facing_range.zw, surface_normal);
        let bf2 = clamp(paint2 * 1.1 - 0.05, 0.0, 1.0);
        let bf3 = clamp(paint3 * 1.1 - 0.05, 0.0, 1.0);
        let lb1 = materials[mi].layer_b[1];
        var base_softness = lb1.x;
        if layers == 3u {
            let lb2x = materials[mi].layer_b[2].x;
            if paint2 < 0.001 {
                base_softness = lb2x;
            }
            base_softness = mix(base_softness, lb2x, in.paint.y);
        }
        let softness = clamp(in.paint.w + base_softness, 0.001, 1.0);
        let new_blend = (flags & NEW_BLENDING) != 0u;
        let la1 = materials[mi].layer_a[1];
        var carry2 = vec4<f32>(0.0, 0.0, 0.0, (h1.r - la0.w) * la0.z);
        var h2r = NO_HEIGHT.r;
        if !new_blend || bf2 > 0.0 {
            let tex1 = materials[mi].tex1;
            let at2 = layer_uv(mi, 1u, (flags & (UV2_1 << 1u)) != 0u, uv0, uv1);
            let c2 = sample_tex(tex1.x, at2, vec4<f32>(1.0));
            let h2 = sample_tex(tex1.z, at2, NO_HEIGHT);
            let n2 = sample_tex(tex1.y, at2, FLAT);
            h2r = h2.r;
            tint_mask2 = contrast_brightness(h2.g, la1.x, la1.y);
            let albedo2 = layer_color(mi, 1u, c2.rgb, tint_mask2, (flags & (MODEL_TINT_1 << 1u)) != 0u);
            if new_blend {
                carry2 = blend_layer(carry2, bf2, h2.r, la1.w, la1.z, softness, lb1.y, lb1.z);
                w2 = carry2.x;
            } else {
                w2 = blend_weights(vec2<f32>(h1.r - la0.w, h2.r - la1.w), vec2<f32>(la0.z, la1.z), vec2<f32>(la0.w, la1.w), paint2, softness).y;
            }
            let lc1 = materials[mi].layer_c[1];
            albedo = mix(albedo, albedo2, w2);
            normal = mix(normal, decode_normal(n2, false, lb1.w), w2);
            roughness = mix(roughness, contrast_brightness(select(1.0, n2.b, tex1.y != NONE), lc1.x, lc1.y), w2);
            metalness = mix(metalness, h2.a * lc1.z, w2);
            occlusion = mix(occlusion, c2.a, w2);
        }
        if layers == 3u && (!new_blend || bf3 > 0.0) {
            let tex1w = materials[mi].tex1.w;
            let tex2 = materials[mi].tex2;
            let la2 = materials[mi].layer_a[2];
            let lb2 = materials[mi].layer_b[2];
            let lc2 = materials[mi].layer_c[2];
            let at3 = layer_uv(mi, 2u, (flags & (UV2_1 << 2u)) != 0u, uv0, uv1);
            let c3 = sample_tex(tex1w, at3, vec4<f32>(1.0));
            let h3 = sample_tex(tex2.y, at3, NO_HEIGHT);
            let n3 = sample_tex(tex2.x, at3, FLAT);
            tint_mask3 = contrast_brightness(h3.g, la2.x, la2.y);
            let albedo3 = layer_color(mi, 2u, c3.rgb, tint_mask3, (flags & (MODEL_TINT_1 << 2u)) != 0u);
            if new_blend {
                w3 = blend_layer(carry2, bf3, h3.r, la2.w, la2.z, softness, lb2.y, lb2.z).x;
            } else {
                let zero = vec2<f32>(max(la0.w, la1.w), la2.w);
                let scale = vec2<f32>(max(la0.z, la1.z), la2.z);
                w3 = blend_weights(vec2<f32>(max(h1.r - la0.w, h2r - la1.w), h3.r - la2.w), scale, zero, bf3, softness).y;
            }
            albedo = mix(albedo, albedo3, w3);
            normal = mix(normal, decode_normal(n3, false, lb2.w), w3);
            roughness = mix(roughness, contrast_brightness(select(1.0, n3.b, tex2.x != NONE), lc2.x, lc2.y), w3);
            metalness = mix(metalness, h3.a * lc2.z, w3);
            occlusion = mix(occlusion, c3.a, w3);
        }
    }
    let share2 = w2 * (1.0 - w3);
    let share1 = clamp(1.0 - share2 - w3, 0.0, 1.0);
    let mode = vec3<f32>(lc0.w, materials[mi].layer_c[1].w, materials[mi].layer_c[2].w);
    let masked = tint_mask1 * share1 + tint_mask2 * share2 + tint_mask3 * w3;
    let unmasked = select(0.0, share1, mode.x != 0.0) + select(0.0, share2, mode.y != 0.0) + select(0.0, w3, mode.z != 0.0);
    let enabled = select(0.0, share1, mode.x != 2.0) + select(0.0, share2, mode.y != 2.0);
    var vertex_mask = clamp(unmasked + masked, 0.0, 1.0) * enabled + select(0.0, w3, mode.z != 2.0);
    if layers == 1u {
        vertex_mask = h1.g;
    }
    let vertex_color = mix(vec3<f32>(1.0), in.color.rgb, in.color.a);
    albedo *= mix(vec3<f32>(1.0), vertex_color, clamp(vertex_mask, 0.0, 1.0));

    // Upward-facing vertex-painted wetness/puddles (paint.z) from CS2's csgo_environment_blend.
    var wet = 0.0;
    if (frame.quality_flags.x & Q_WETNESS) != 0u && in.paint.z > 0.08 && surface_normal.y > 0.75 {
        let up_mask = smoothstep(0.75, 0.94, surface_normal.y);
        // Puddles settle into height valleys first, then dampen the surrounding porous surface.
        let porosity = clamp(roughness * 0.8 + 0.2, 0.2, 1.0);
        let damp = smoothstep(0.08, 0.90, in.paint.z) * up_mask;
        let puddle = smoothstep(0.48, 0.92, damp + (0.5 - h1.r) * 0.38);
        albedo *= mix(1.0, 1.0 - 0.34 * porosity, damp);
        roughness = mix(roughness, 0.22, damp * 0.55);
        roughness = mix(roughness, 0.07, puddle * 0.85);
        normal = normalize(mix(normal, vec3<f32>(0.0, 0.0, 1.0), puddle * 0.85));
        wet = max(damp * 0.4, puddle);
    }

    s.albedo = albedo;
    s.alpha = c1.a;
    s.normal = normal;
    s.roughness = roughness;
    s.metalness = metalness;
    s.occlusion = sqrt(max(occlusion, 0.0));
    s.wetness = wet;
    return s;
}

fn two_layer(mi: u32, in: Varyings, uv0: Uv, alpha_cutoff: f32, skip_binary_discard: bool) -> Surface {
    var s: Surface;
    let tex0 = materials[mi].tex0;
    let factor = materials[mi].factor;
    let c1 = sample_tex(tex0.x, uv0, vec4<f32>(1.0));
    let alpha = c1.a * factor.a;
    if alpha_cutoff >= 0.0 && !skip_binary_discard && alpha < alpha_cutoff {
        discard;
    }
    let uv2_scale = materials[mi].uv[2].xy;
    let at2 = Uv(uv0.uv * uv2_scale, uv0.dx * uv2_scale, uv0.dy * uv2_scale);
    let tint = materials[mi].tint;
    let tint2 = materials[mi].tint2;
    let tex2 = materials[mi].tex2;
    var blend = in.paint.x;
    let fancy = tint2.w;
    if fancy > 0.5 {
        let modulation = sample_tex(tex2.w, at2, vec4<f32>(0.5, 0.5, 0.0, 0.5));
        if fancy > 2.5 {
            blend = blend_modulation(blend, modulation.a, tint.w);
        } else if fancy > 1.5 {
            blend = blend_modulation(blend, modulation.g, tint.w);
        } else {
            blend = blend_modulation(blend, modulation.g, modulation.r);
        }
    }
    var albedo = c1.rgb * tint.rgb;
    if blend > 0.0 {
        let c2 = sample_tex(tex2.z, at2, vec4<f32>(1.0));
        albedo = mix(albedo, c2.rgb * tint2.rgb, blend);
    }
    s.albedo = albedo * factor.rgb;
    s.alpha = alpha;
    let flags = materials[mi].info.z;
    let n = sample_tex(tex0.y, uv0, FLAT);
    s.normal = decode_normal(n, (flags & RGB_NORMAL_1) != 0u, 1.0);
    s.roughness = select(1.0, n.b, tex0.y != NONE && (flags & RGB_NORMAL_1) == 0u);
    s.metalness = 0.0;
    s.occlusion = 1.0;
    s.wetness = 0.0;
    return s;
}

fn generic(mi: u32, in: Varyings, uv0: Uv, alpha_cutoff: f32, skip_binary_discard: bool) -> Surface {
    var s: Surface;
    let tex0 = materials[mi].tex0;
    let c = sample_tex(tex0.x, uv0, vec4<f32>(1.0)) * materials[mi].factor;
    if alpha_cutoff >= 0.0 && !skip_binary_discard && c.a < alpha_cutoff {
        discard;
    }
    s.albedo = c.rgb * in.color.rgb;
    s.alpha = c.a;
    let flags = materials[mi].info.z;
    let n = sample_tex(tex0.y, uv0, FLAT);
    s.normal = decode_normal(n, (flags & RGB_NORMAL_1) != 0u, 1.0);
    s.roughness = select(1.0, n.b, tex0.y != NONE && (flags & RGB_NORMAL_1) == 0u);
    s.metalness = 0.0;
    s.occlusion = sample_tex(tex0.z, uv0, vec4<f32>(1.0)).r;
    s.wetness = 0.0;
    return s;
}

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

fn light(s: Surface, in: Varyings, lightmap: Uv, front: bool, flags: u32, is_mask: bool) -> vec3<f32> {
    let double_sided = (flags & DOUBLE_SIDED) != 0u;
    var ng = normalize(in.normal);
    var tangent = normalize(in.tangent.xyz);
    if double_sided && !front {
        ng = -ng;
    }
    let bitangent = cross(ng, tangent) * in.tangent.w;
    let n = normalize(tangent * s.normal.x + bitangent * s.normal.y + ng * s.normal.z);
    let v = normalize(frame.eye.xyz - in.world);
    let n_dot_v = max(dot(n, v), 0.0);

    var indirect = vec3<f32>(0.0);
    var visibility = 1.0;
    var has_sky_ambient = false;
    var sky_ambient = vec3<f32>(0.0);
    let lm = frame.lightmaps;
    if in.lit != 0u && lm.x != NONE {
        let irradiance = textureSampleGrad(textures[lm.x], clamp_sampler, lightmap.uv, lightmap.dx, lightmap.dy).rgb;
        if lm.y != NONE {
            let direction = textureSampleGrad(textures[lm.y], clamp_sampler, lightmap.uv, lightmap.dx, lightmap.dy).rgb;
            indirect = lightmap_shading(irradiance, direction, s.normal);
        } else {
            indirect = irradiance;
        }
        if lm.z != NONE {
            var shadows: vec4<f32>;
            if lm.w != 0u {
                shadows = shadow_bicubic(lm.z, lightmap.uv, frame.sky_info.w);
            } else {
                shadows = textureSampleLevel(textures[lm.z], clamp_sampler, lightmap.uv, 0.0);
            }
            visibility = clamp(1.0 - dot(shadows, frame.shadow_mask), 0.0, 1.0);
        }
    } else {
        var coverage = 0.0;
        if frame.probe_info.x > 0.0 && in.probe_range.y > 0u {
            let probe = sample_probes(in.world, n, in.probe_range);
            indirect = probe.irradiance;
            coverage = probe.coverage;
            if coverage > 0.0 {
                visibility = clamp(1.0 - dot(probe.shadows, frame.shadow_mask) / coverage, 0.0, 1.0);
            }
        }
        if coverage < 0.99 {
            var fill = vec3<f32>(0.3);
            if frame.sky_info.x > 0.5 {
                sky_ambient = sky_at(n, frame.sky_info.z);
                has_sky_ambient = true;
                fill = sky_ambient * 0.5;
            }
            indirect += fill * (1.0 - coverage);
        }
    }

    // Screen-space XeGTAO: modulates indirect diffuse & environment specular ONLY (never direct sunlight).
    var ssao = 1.0;
    let qflags = frame.quality_flags.x;
    if (qflags & Q_AO) != 0u && frame.quality_flags.z != 0u {
        let screen_uv = in.clip.xy / max(frame.screen.xy, vec2<f32>(1.0));
        ssao = clamp(textureSampleLevel(ao_tex, clamp_sampler, screen_uv, 0.0).r, 0.0, 1.0);
        // Thin alpha-cutout leaves & grass cards self-occlude overly strongly in screen-space depth;
        // attenuate SSAO on foliage/masked geometry so shadowed grass tufts never black out.
        if (flags & MAT_FOLIAGE) != 0u || is_mask {
            ssao = mix(1.0, ssao, 0.30);
        }
    }

    let debug_mode = frame.quality_flags.y;
    if debug_mode == 1u {
        return vec3<f32>(ssao);
    }
    if debug_mode == 2u {
        let px = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), vec2<i32>(frame.screen.xy) - 1);
        return textureLoad(resolved_normal, px, 0).xyz * 0.5 + 0.5;
    }
    if debug_mode == 3u {
        let px = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), vec2<i32>(frame.screen.xy) - 1);
        let z = linear_depth_m(textureLoad(resolved_depth, px, 0).r);
        return vec3<f32>(clamp(1.0 - z / 45.0, 0.0, 1.0));
    }
    if debug_mode == 4u {
        return s.albedo;
    }

    let diffuse_color = s.albedo * (1.0 - s.metalness);
    let f0 = mix(vec3<f32>(0.04), s.albedo, s.metalness);
    let roughness = clamp(s.roughness, 0.03, 1.0);

    var direct = vec3<f32>(0.0);
    var sun_specular = vec3<f32>(0.0);
    if frame.sun_dir.w > 0.5 && visibility > 0.0001 {
        let l = frame.sun_dir.xyz;
        let n_dot_l = max(dot(n, l), 0.0);
        let sun = frame.sun_color.rgb * visibility;
        direct = sun * n_dot_l;
        // Backlit foliage translucency (csgo_foliage.vfx): warm sunlit leaf transmission.
        if (qflags & Q_FOLIAGE_SSS) != 0u && (flags & MAT_FOLIAGE) != 0u {
            let back_scatter = pow(max(dot(v, -l), 0.0), 3.0) * 0.42 + max(dot(-n, l), 0.0) * 0.22;
            direct += sun * back_scatter * vec3<f32>(1.05, 1.15, 0.70);
        }
        let h = normalize(v + l);
        let n_dot_h = max(dot(n, h), 0.0);
        let v_dot_h = max(dot(l, h), 0.0);
        let f = mix(f0, vec3<f32>(1.0), pow(1.0 - v_dot_h, 5.0));
        sun_specular = d_ggx(n_dot_h, max(roughness * roughness, 0.0001)) * vis_schlick(n_dot_l, n_dot_v, roughness) * n_dot_l * f * sun;
    }

    var env_specular = vec3<f32>(0.0);
    if frame.sky_info.x > 0.5 {
        let r = reflect(-v, n);
        let environment_refl = sky_at(r, roughness * frame.sky_info.y);
        if !has_sky_ambient {
            sky_ambient = sky_at(n, frame.sky_info.z);
        }
        let sky_light = dot(sky_ambient, LUMA) + 0.0001;
        let scale = min(dot(indirect, LUMA) / sky_light, 1.0);
        // Prevent covered/shadowed floors from mirroring bright unoccluded open sky through roofs.
        let sky_open = mix(0.32, 1.0, smoothstep(0.0, 0.35, visibility));
        let wet_scale = mix(1.0, sky_open, s.wetness);
        env_specular = environment_refl * scale * wet_scale * env_brdf(f0, roughness, n_dot_v);
    }

    let mat_ao = s.occlusion;
    let combined_ao = mat_ao * ssao;
    let indirect_ao = select(vec3<f32>(combined_ao), multi_bounce_ao(combined_ao, s.albedo), (qflags & Q_AO_MULTI_BOUNCE) != 0u);
    let spec_ao = select(combined_ao, specular_occlusion(n_dot_v, combined_ao, roughness), (qflags & Q_SPECULAR_AO) != 0u);

    return diffuse_color * (direct * mat_ao + indirect * indirect_ao) + sun_specular * mat_ao + env_specular * spec_ao;
}

struct Shaded {
    color: vec3<f32>,
    alpha: f32,
}

fn shade(in: Varyings, front: bool, alpha_cutoff: f32, skip_binary_discard: bool) -> Shaded {
    let all = uvs(in);
    let mi = in.material;
    let info = materials[mi].info;
    let kind = info.x;
    var out: Shaded;
    if kind == 4u {
        let c = sample_tex(materials[mi].tex0.x, all[0], vec4<f32>(1.0)) * materials[mi].factor;
        if alpha_cutoff >= 0.0 && !skip_binary_discard && c.a < alpha_cutoff {
            discard;
        }
        out.color = c.rgb;
        out.alpha = c.a;
        if (info.z & ADDITIVE) != 0u {
            out.color *= 1.0 - fog(in.world).a;
        } else {
            out.color = fogged(out.color, in.world);
        }
        return out;
    }
    if kind == 5u {
        out.color = fogged(vec3<f32>(0.0), in.world);
        out.alpha = 1.0;
        return out;
    }
    var s: Surface;
    if kind == 1u {
        s = environment(mi, in, all[0], all[1], alpha_cutoff, skip_binary_discard);
    } else if kind == 2u {
        s = two_layer(mi, in, all[0], alpha_cutoff, skip_binary_discard);
    } else {
        s = generic(mi, in, all[0], alpha_cutoff, skip_binary_discard);
    }
    out.color = fogged(light(s, in, all[2], front, info.z, alpha_cutoff >= 0.0), in.world);
    out.alpha = s.alpha;
    return out;
}

@fragment
fn opaque(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return vec4<f32>(shade(in, front, -1.0, false).color, 1.0);
}

@fragment
fn mask(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let cutoff = bitcast<f32>(materials[in.material].info.w);
    // When prepass ran with 4x A2C, Equal-Z depth test already masks the exact covered sub-samples.
    let skip_discard = (frame.quality_flags.x & Q_A2C) != 0u && frame.quality_flags.z != 0u;
    return vec4<f32>(shade(in, front, cutoff, skip_discard).color, 1.0);
}

@fragment
fn blend(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let shaded = shade(in, front, -1.0, false);
    return vec4<f32>(shaded.color, clamp(shaded.alpha, 0.0, 1.0));
}

struct SkyOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ndc: vec2<f32>,
}

@vertex
fn sky_vertex(@builtin(vertex_index) v: u32) -> SkyOut {
    let xy = vec2<f32>(f32((v << 1u) & 2u), f32(v & 2u)) * 2.0 - 1.0;
    var out: SkyOut;
    out.clip = vec4<f32>(xy, 0.0, 1.0);
    out.ndc = xy;
    return out;
}

@fragment
fn sky(in: SkyOut) -> @location(0) vec4<f32> {
    let far = frame.inverse_view_proj * vec4<f32>(in.ndc, 0.0, 1.0);
    let near = frame.inverse_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let d = normalize(far.xyz / far.w - near.xyz / near.w);
    if frame.sky_info.x < 0.5 {
        return vec4<f32>(0.66, 0.76, 0.86, 1.0);
    }
    return vec4<f32>(sky_at(d, 0.0), 1.0);
}

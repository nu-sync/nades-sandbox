// Forward PBR map + sky pass (concatenated after common.wgsl + lighting.wgsl).
// Supports:
// - csgo_environment / csgo_environment_blend with exact F_WETNESS gating
// - csgo_complex / csgo_vertexlitgeneric (exact g_tColor.a / g_tMetalness.g metalness, F_SELF_ILLUM HDR + BC4 mono,
//   F_TINT_MASK, F_DETAIL_TEXTURE modes 1..4, F_SPECULAR_DIRECT/INDIRECT, g_flAmbientOcclusionScale)
// - csgo_simple_3layer_parallax (exact Source 2 Viewer 3-layer tangent-space ray-offset interior parallax + emissive + glass)
// - csgo_lightmappedgeneric 2-layer, csgo_foliage backlit SSS, csgo_unlitgeneric, csgo_black_unlit
// - Denoised XeGTAO on indirect lighting only, Jimenez multi-bounce AO, Lagarde specular occlusion
// - Parallax-corrected indoor cubemaps (EnvMapArray) + indoor direct lights with 4-channel shadow masks.

@group(2) @binding(0) var ao_tex: texture_2d<f32>;
@group(2) @binding(1) var resolved_depth: texture_2d<f32>;
@group(2) @binding(2) var resolved_normal: texture_2d<f32>;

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
    emissive: vec3<f32>,
    spec_direct: bool,
    spec_indirect: bool,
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
    return smoothstep(band.x, max(band.y, band.x + 1e-4), dot(facing.xyz, normal) * 0.5 + 0.5);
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
    let lo = max(0.0, mask - max(softness, 0.0));
    let hi = max(min(1.0, mask + max(softness, 0.0)), lo + 1e-4);
    return smoothstep(lo, hi, blend_factor);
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
    var blended_h = h1.r;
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
            blended_h = mix(blended_h, h2.r, w2);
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
            blended_h = mix(blended_h, h3.r, w3);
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

    // Exact F_WETNESS gating (ENV_WETNESS) + Valve Wetness parameters from Pack v5.
    var wet = 0.0;
    if (flags & ENV_WETNESS) != 0u && (frame.quality_flags.x & Q_WETNESS) != 0u && in.paint.z > 0.005 {
        let wp = materials[mi].pbr;          // [puddle_height, puddle_roughness, puddle_softness, puddle_strength]
        let we = materials[mi].emissive;     // [wetness_strength, darken1, darken2, darken3]
        let ws = materials[mi].emissive2;    // [sediment_rgb, sediment_opacity]
        let wx = materials[mi].parallax_blur;// [edge_strength, edge_spread, edge_softness, vertical_puddles]
        let up_mask = select(smoothstep(0.55, 0.90, surface_normal.y), 1.0, wx.w > 0.5);
        let darken_layer = clamp(we.y * share1 + we.z * share2 + we.w * w3, 0.0, 2.0);
        let porosity = clamp(roughness * 0.8 + 0.2, 0.2, 1.0);
        let wet_paint = clamp(in.paint.z, 0.0, 1.0);
        let damp = clamp(smoothstep(0.01, 0.85, wet_paint) * we.x, 0.0, 1.0);
        let puddle_soft = max(wp.z, 0.01);
        let puddle_level = wet_paint * wp.x * 2.0;
        let puddle = clamp(smoothstep(blended_h - puddle_soft, blended_h + puddle_soft, puddle_level) * wp.w * up_mask, 0.0, 1.0);
        // Subtle wet edge darkening around puddles
        let edge_band = clamp(smoothstep(blended_h - puddle_soft - max(wx.y, 0.0), blended_h, puddle_level) * (1.0 - puddle) * wx.x, 0.0, 1.0);
        let total_damp = clamp(max(damp, edge_band), 0.0, 1.0);
        albedo *= mix(1.0, clamp(1.0 - 0.36 * porosity * darken_layer, 0.25, 1.0), total_damp);
        if ws.w > 0.001 && puddle > 0.01 {
            albedo = mix(albedo, ws.rgb, puddle * ws.w * 0.5);
        }
        roughness = mix(roughness, 0.22, total_damp * 0.55);
        roughness = mix(roughness, clamp(wp.y, 0.02, 0.25), puddle * 0.90);
        normal = normalize(mix(normal, vec3<f32>(0.0, 0.0, 1.0), puddle * 0.90));
        wet = max(total_damp * 0.35, puddle);
    }

    s.albedo = albedo;
    s.alpha = c1.a;
    s.normal = normal;
    s.roughness = roughness;
    s.metalness = metalness;
    s.occlusion = sqrt(max(occlusion, 0.0));
    s.wetness = wet;
    s.emissive = vec3<f32>(0.0);
    s.spec_direct = true;
    s.spec_indirect = true;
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
    s.emissive = vec3<f32>(0.0);
    s.spec_direct = true;
    s.spec_indirect = true;
    return s;
}

// csgo_complex.vfx & csgo_vertexlitgeneric.vfx (verified against VRF surface_material.slang & detail_texture_ps.slang):
// - Opaque csgo_complex F_METALNESS_TEXTURE -> g_tColor.a
// - Alpha-test/translucent csgo_complex & csgo_vertexlitgeneric -> g_tMetalness.g (GREEN channel)
// - F_SELF_ILLUM -> (exp2(brightness) * scale) * linear_tint * mask_rgb * mix(1, albedo, albedo_factor)
//   (with BC4 mono splat so ATI1N lamps glow white/tinted instead of pure red!)
// - F_TINT_MASK -> mix(1, base_color_factor.rgb, tint_mask.r) (preserving constant-0 masks)
// - F_DETAIL_TEXTURE modes 1..4 (mod2x, overlay, normal, overlay+normal) + g_tDetailMask
fn complex(mi: u32, in: Varyings, uv0: Uv, uv1: Uv, alpha_cutoff: f32, skip_binary_discard: bool) -> Surface {
    var s: Surface;
    let mat = materials[mi];
    let flags = mat.info.z;
    let at = layer_uv(mi, 0u, false, uv0, uv1);
    let c_raw = sample_tex(mat.tex0.x, at, vec4<f32>(1.0));
    let alpha = c_raw.a * mat.factor.a;
    if alpha_cutoff >= 0.0 && !skip_binary_discard && alpha < alpha_cutoff {
        discard;
    }

    // Tint mask (F_TINT_MASK): base_color_factor ALREADY includes g_vColorTint + modelTint.
    var tint_factor = mat.factor.rgb;
    if (flags & COMPLEX_TINT_MASK) != 0u {
        var tm = mat.parallax_blur.z;
        if mat.tex4.w == 0u {
            let tm_uv = pick_uv(at, uv1, (flags & COMPLEX_UV2_TINT_MASK) != 0u);
            tm = sample_tex(mat.tex3.z, tm_uv, vec4<f32>(1.0)).r;
        }
        tint_factor = mix(vec3<f32>(1.0), mat.factor.rgb, clamp(tm, 0.0, 1.0));
    }
    var albedo = c_raw.rgb * tint_factor * in.color.rgb;

    let n_tex = sample_tex(mat.tex0.y, at, FLAT);
    var normal = decode_normal(n_tex, (flags & RGB_NORMAL_1) != 0u, 1.0);
    let raw_rough = select(1.0, n_tex.b, mat.tex0.y != NONE && (flags & RGB_NORMAL_1) == 0u);
    let roughness = clamp(raw_rough * mat.parallax_blur.x + mat.parallax_blur.y, 0.04, 1.0);

    // Detail texture blending (F_DETAIL_TEXTURE modes 1..4), skipped on Low preset.
    let dmode = mat.tex4.z;
    if (frame.quality_flags.x & Q_DETAIL_TEX) != 0u && dmode > 0u {
        let mask_uv = pick_uv(uv0, uv1, (flags & COMPLEX_UV2_DETAIL_MASK) != 0u);
        let dm = sample_tex(mat.tex4.x, mask_uv, vec4<f32>(1.0)).r;
        let mask = clamp(mat.pbr.z * max(dm, mat.pbr.w), 0.0, 1.0);
        if mask > 0.001 {
            let det_uv = layer_uv(mi, 1u, (flags & COMPLEX_UV2_DETAIL) != 0u, uv0, uv1);
            if dmode == 1u || dmode == 2u || dmode == 4u {
                let det_raw = sample_tex(mat.tex3.w, det_uv, vec4<f32>(0.5, 0.5, 0.5, 1.0));
                let det_rgb = select(det_raw.rgb, vec3<f32>(det_raw.r), (flags & COMPLEX_DETAIL_MONO) != 0u);
                if dmode == 1u {
                    // Mod2X (detail_texture_ps.slang): 1.9922 == 255/128
                    albedo *= mix(vec3<f32>(1.0), det_rgb * 1.9922, mask);
                } else {
                    // Photoshop Overlay in gamma/sRGB space (modes 2 & 4)
                    let base_g = select(
                        pow(max(albedo, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.2)),
                        linear_to_srgb_vec(albedo),
                        (flags & COMPLEX_VLG_SRGB_OVERLAY) != 0u,
                    );
                    let d = det_rgb * 0.9961;
                    let lo = 2.0 * base_g * d;
                    let hi = 1.0 - 2.0 * (1.0 - base_g) * (1.0 - d);
                    let ov_g = clamp(select(hi, lo, base_g < vec3<f32>(0.5)), vec3<f32>(0.0), vec3<f32>(1.0));
                    let ov_lin = select(
                        pow(max(ov_g, vec3<f32>(1e-6)), vec3<f32>(2.2)),
                        srgb_to_linear_vec(ov_g),
                        (flags & COMPLEX_VLG_SRGB_OVERLAY) != 0u,
                    );
                    albedo = mix(albedo, ov_lin, mask);
                }
            }
            if (dmode == 3u || dmode == 4u) && mat.tex4.y != NONE {
                let nd_raw = sample_tex(mat.tex4.y, det_uv, FLAT);
                let dn = mix(vec3<f32>(0.0, 0.0, 1.0), hemi_oct(nd_raw.xy), clamp(mask * mat.emissive2.z, 0.0, 1.0));
                normal = normalize(normal * dn.z + vec3<f32>(normal.z * dn.z * dn.xy, 0.0));
            }
        }
    }

    // Metalness: exact Source 2 channel packing!
    var metalness = clamp(mat.pbr.x, 0.0, 1.0);
    if (flags & COMPLEX_METAL_COLOR_A) != 0u {
        // Opaque csgo_complex with F_METALNESS_TEXTURE == 1: metalness is in g_tColor.a!
        metalness = clamp(c_raw.a, 0.0, 1.0);
    } else if (flags & COMPLEX_METAL_TEX_G) != 0u && mat.tex3.x != NONE {
        // Alpha-test/translucent csgo_complex & csgo_vertexlitgeneric: g_tMetalness.g (GREEN channel)!
        metalness = clamp(sample_tex(mat.tex3.x, at, vec4<f32>(0.0)).g, 0.0, 1.0);
    }

    // Ambient occlusion with optional VLG g_flAmbientOcclusionScale.
    var ao = sample_tex(mat.tex0.z, at, vec4<f32>(1.0)).r;
    if mat.pbr.y > 0.0 {
        ao = min(mix(1.0, 2.0 * ao, mat.pbr.y), 1.0);
    }

    // Emissive / Self-Illumination (F_SELF_ILLUM): HDR output feeding CS2's bloom pass.
    var emissive = vec3<f32>(0.0);
    if (flags & COMPLEX_SELF_ILLUM) != 0u {
        let base_su = pick_uv(at, uv1, (flags & COMPLEX_UV2_SELF_ILLUM) != 0u);
        let su = Uv(base_su.uv + mat.emissive2.xy * frame.eye.w, base_su.dx, base_su.dy);
        let m_raw = sample_tex(mat.tex3.y, su, vec4<f32>(1.0));
        // Critical BC4 mono guard: Bc4RUnorm samples (r, 0, 0, 1) in WebGPU, so splat .rrr (gamma-corrected)!
        let mono_val = select(0.0, pow(max(m_raw.r, 1e-6), 2.2), m_raw.r > 1e-6);
        let mask_rgb = select(m_raw.rgb, vec3<f32>(mono_val), (flags & COMPLEX_SELF_ILLUM_MONO) != 0u);
        emissive = mat.emissive.rgb * mask_rgb * mix(vec3<f32>(1.0), albedo, mat.emissive.w);
    }

    s.albedo = albedo;
    s.alpha = alpha;
    s.normal = normal;
    s.roughness = roughness;
    s.metalness = metalness;
    s.occlusion = ao;
    s.wetness = 0.0;
    s.emissive = emissive;
    s.spec_direct = (flags & COMPLEX_SPEC_DIRECT) != 0u;
    s.spec_indirect = (flags & COMPLEX_SPEC_INDIRECT) != 0u;
    return s;
}

// csgo_simple_3layer_parallax.vfx (exact Source 2 Viewer csgo_simple_3layer_parallax.frag.slang):
// 3-layer tangent-space ray-offset interior parallax (47 Cache windows, 9 Inferno windows)
// with mip-bias roughness blur, layer 1/2 emissive glow, and outer glass Fresnel reflection.
fn parallax_window(mi: u32, in: Varyings, uv0: Uv, uv1: Uv, front: bool, flags: u32) -> Surface {
    var s: Surface;
    let mat = materials[mi];
    let tex_l0 = mat.tex3.x;     // g_tColor (outer frame/grime; .a = metalness if COMPLEX_METAL_COLOR_A)
    let tex_mask = mat.tex3.y;   // g_tLayer0Mask (1 = frame/outer, 0 = window opening)
    let tex_l1 = mat.tex3.z;     // g_tLayer1Color (mid blinds/mullions RGB + A over layer 2)
    let tex_l2 = mat.tex3.w;     // g_tLayer2Color (deep interior backdrop)
    let tex_norm = mat.tex0.y;   // g_tNormal (HemiOct XY + roughness in B)

    let c0 = sample_tex(tex_l0, uv0, vec4<f32>(0.35, 0.37, 0.39, 0.0));
    let mask = sample_tex(tex_mask, uv0, vec4<f32>(0.0)).r;
    let n_tex = sample_tex(tex_norm, uv0, FLAT);
    let normal_ts = decode_normal(n_tex, (flags & RGB_NORMAL_1) != 0u, 1.0);
    let roughness = clamp(select(0.15, n_tex.b, tex_norm != NONE && (flags & RGB_NORMAL_1) == 0u), 0.04, 1.0);

    var tint_factor = mat.factor.rgb;
    if (flags & COMPLEX_TINT_MASK) != 0u {
        var tm = mat.tint2.x;
        if mat.tex4.z == 0u && mat.tex4.x != NONE {
            let tm_uv = pick_uv(uv0, uv1, (flags & COMPLEX_UV2_TINT_MASK) != 0u);
            tm = sample_tex(mat.tex4.x, tm_uv, vec4<f32>(1.0)).r;
        }
        tint_factor = mix(vec3<f32>(1.0), mat.factor.rgb, clamp(tm, 0.0, 1.0));
    }

    let metalness = select(mat.emissive.w, c0.a, (flags & COMPLEX_METAL_COLOR_A) != 0u) * mask;
    let ao = sample_tex(mat.tex0.z, uv0, vec4<f32>(1.0)).r;

    // Low preset fast fallback: flat 2D interior composite without tangent-space ray offset or cubemap fetch.
    if (frame.quality_flags.x & Q_PARALLAX) == 0u {
        let c1 = sample_tex(tex_l1, uv0, vec4<f32>(0.0));
        let c2 = sample_tex(tex_l2, uv0, vec4<f32>(0.18, 0.20, 0.22, 1.0)).rgb;
        let rgb = mix(mix(c2, c1.rgb, c1.a), c0.rgb, mask) * tint_factor;
        let e1 = c1.rgb * mat.emissive.rgb * tint_factor;
        let e2 = c2 * mat.emissive2.rgb * tint_factor;
        s.albedo = rgb;
        s.alpha = 1.0;
        s.normal = normal_ts;
        s.roughness = roughness;
        s.metalness = metalness;
        s.occlusion = ao;
        s.wetness = 0.0;
        s.emissive = mix(e2, e1, c1.a) * (1.0 - mask);
        s.spec_direct = true;
        s.spec_indirect = true;
        return s;
    }

    var ng = normalize(in.normal);
    if (flags & DOUBLE_SIDED) != 0u && !front {
        ng = -ng;
    }
    let tangent = normalize(in.tangent.xyz);
    let bitangent = cross(ng, tangent) * in.tangent.w;
    let v = normalize(frame.eye.xyz - in.world);
    let view_dir_inv = -v;
    let inv_depth = 1.0 / min(dot(view_dir_inv, ng), -1e-4);
    let n_dot_v = clamp(dot(v, ng), 0.0001, 1.0);
    let fresnel = clamp(pow(n_dot_v, 0.7), 0.0, 1.0);
    let view_dir_ts = vec2<f32>(dot(view_dir_inv, tangent), dot(view_dir_inv, bitangent));
    let normal_xy = vec2<f32>(normal_ts.x, -normal_ts.y);
    let parallax_dir = view_dir_ts * (fresnel * inv_depth);

    let uv_l1 = Uv(normal_xy * mat.pbr.z + uv0.uv + parallax_dir * mat.pbr.x, uv0.dx, uv0.dy);
    let uv_l2 = Uv(normal_xy * mat.pbr.w + uv0.uv + parallax_dir * mat.pbr.y, uv0.dx, uv0.dy);
    let blur1 = mix(mat.parallax_blur.x, mat.parallax_blur.y, roughness);
    let blur2 = mix(mat.parallax_blur.z, mat.parallax_blur.w, roughness);

    let c1 = sample_tex_bias(tex_l1, uv_l1, blur1, vec4<f32>(0.0));
    let c2 = sample_tex_bias(tex_l2, uv_l2, blur2, vec4<f32>(0.15, 0.16, 0.18, 1.0)).rgb;

    let rgb = mix(mix(c2, c1.rgb, c1.a), c0.rgb, mask) * tint_factor;
    let e1 = c1.rgb * mat.emissive.rgb * tint_factor;
    let e_fres = clamp(pow(n_dot_v, mat.emissive2.w), 0.0, 1.0);
    var e2_col = c2;
    if mat.tex4.y != NONE {
        // F_SECOND_LAYER_CUBEMAP == 1 (16/41 Cache windows): sample interior cubemap in Source frame.
        let cube_dir = source_direction(view_dir_inv) + vec3<f32>(normal_xy * mat.pbr.w, 0.0);
        e2_col = textureSampleLevel(parallax_cubes[mat.tex4.y], clamp_sampler, cube_dir, blur2).rgb * c2;
    }
    let e2 = e2_col * e_fres * mat.emissive2.rgb * tint_factor;
    var emissive = mix(e2, e1, c1.a) * (1.0 - mask);
    if mat.tex4.w != NONE && frame.sun_dir.w > 0.5 {
        // Optional F_TRANSMISSIVE_BACKFACE_NDOTL sunlit transmission through frosted glass.
        let trans_m = sample_tex(mat.tex4.w, uv0, vec4<f32>(0.0)).r;
        let back_n = max(dot(-ng, frame.sun_dir.xyz), 0.0);
        emissive += rgb * frame.sun_color.rgb * (back_n * trans_m * 0.35);
    }

    s.albedo = rgb;
    s.alpha = 1.0;
    s.normal = normal_ts;
    s.roughness = roughness;
    s.metalness = metalness;
    s.occlusion = ao;
    s.wetness = 0.0;
    s.emissive = emissive;
    s.spec_direct = true;
    s.spec_indirect = true;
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
    s.emissive = vec3<f32>(0.0);
    s.spec_direct = true;
    s.spec_indirect = true;
    return s;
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
    var baked_shadows = vec4<f32>(0.0);
    var visibility = 1.0;
    var has_sky_ambient = false;
    var sky_ambient = vec3<f32>(0.0);
    let lm = frame.lightmaps;
    let probe_range = in.vol_ranges.xy;
    let env_range = in.vol_ranges.zw;
    let light_range = in.draw_meta.zw;

    if in.draw_meta.y != 0u && lm.x != NONE {
        let irradiance = textureSampleGrad(textures[lm.x], clamp_sampler, lightmap.uv, lightmap.dx, lightmap.dy).rgb;
        if lm.y != NONE {
            let direction = textureSampleGrad(textures[lm.y], clamp_sampler, lightmap.uv, lightmap.dx, lightmap.dy).rgb;
            indirect = lightmap_shading(irradiance, direction, s.normal);
        } else {
            indirect = irradiance;
        }
        if lm.z != NONE {
            if lm.w != 0u {
                baked_shadows = shadow_bicubic(lm.z, lightmap.uv, frame.sky_info.w);
            } else {
                baked_shadows = textureSampleLevel(textures[lm.z], clamp_sampler, lightmap.uv, 0.0);
            }
            visibility = clamp(1.0 - dot(baked_shadows, frame.shadow_mask), 0.0, 1.0);
        }
    } else {
        var coverage = 0.0;
        if frame.probe_info.x > 0.0 && probe_range.y > 0u {
            let probe = sample_probes(in.world, n, probe_range);
            indirect = probe.irradiance;
            coverage = probe.coverage;
            if coverage > 0.0 {
                baked_shadows = probe.shadows / coverage;
                visibility = clamp(1.0 - dot(baked_shadows, frame.shadow_mask), 0.0, 1.0);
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

    // Screen-space XeGTAO: modulates indirect diffuse & environment specular ONLY (never direct lights or emissive).
    var ssao = 1.0;
    let qflags = frame.quality_flags.x;
    if (qflags & Q_AO) != 0u && frame.quality_flags.z != 0u {
        let screen_uv = in.clip.xy / max(frame.screen.xy, vec2<f32>(1.0));
        ssao = clamp(textureSampleLevel(ao_tex, clamp_sampler, screen_uv, 0.0).r, 0.0, 1.0);
        if (flags & MAT_FOLIAGE) != 0u || is_mask {
            ssao = mix(1.0, ssao, 0.30);
        }
    }

    let debug_mode = frame.quality_flags.y;
    if debug_mode == 1u {
        return vec3<f32>(ssao);
    }
    if debug_mode == 2u {
        let dims = vec2<i32>(textureDimensions(resolved_normal));
        let px = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), dims - 1);
        return textureLoad(resolved_normal, px, 0).xyz * 0.5 + 0.5;
    }
    if debug_mode == 3u {
        let dims = vec2<i32>(textureDimensions(resolved_depth));
        let px = clamp(vec2<i32>(in.clip.xy), vec2<i32>(0), dims - 1);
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
    var direct_specular = vec3<f32>(0.0);

    // Sun directional light (light_environment)
    if frame.sun_dir.w > 0.5 && visibility > 0.0001 {
        let l = frame.sun_dir.xyz;
        let n_dot_l = max(dot(n, l), 0.0);
        let sun = frame.sun_color.rgb * visibility;
        direct = sun * n_dot_l;
        if (qflags & Q_FOLIAGE_SSS) != 0u && (flags & MAT_FOLIAGE) != 0u {
            let back_scatter = pow(max(dot(v, -l), 0.0), 3.0) * 0.42 + max(dot(-n, l), 0.0) * 0.22;
            direct += sun * back_scatter * vec3<f32>(1.05, 1.15, 0.70);
        }
        if s.spec_direct {
            let h = normalize(v + l);
            let n_dot_h = max(dot(n, h), 0.0);
            let v_dot_h = max(dot(l, h), 0.0);
            let f = mix(f0, vec3<f32>(1.0), pow(1.0 - v_dot_h, 5.0));
            direct_specular = d_ggx(n_dot_h, max(roughness * roughness, 0.0001)) * vis_schlick(n_dot_l, n_dot_v, roughness) * n_dot_l * f * sun;
        }
    }

    // Indoor direct lights (light_omni2, light_barn, light_rect) with 4-channel shadow masks
    let indoor_direct = evaluate_indoor_lights(in.world, n, v, f0, roughness, n_dot_v, baked_shadows, light_range, s.spec_direct);
    direct += indoor_direct.diffuse;
    direct_specular += indoor_direct.specular;

    if debug_mode == 6u {
        return indoor_direct.diffuse + indoor_direct.specular;
    }

    // Dynamic throw point light (fire, flash, HE)
    direct += evaluate_throw_point_light(in.world, n);

    // Environment specular IBL: parallax-corrected indoor cubemaps blended into outdoor sky_cube fallback.
    var env_specular = vec3<f32>(0.0);
    var environment_refl = vec3<f32>(0.0);
    if s.spec_indirect || debug_mode == 5u {
        let r = reflect(-v, n);
        environment_refl = sample_environment_reflection(
            in.world,
            n,
            r,
            roughness,
            indirect,
            visibility,
            s.wetness,
            env_range,
            has_sky_ambient,
            sky_ambient,
        );
        if s.spec_indirect {
            env_specular = environment_refl * env_brdf(f0, roughness, n_dot_v);
        }
    }

    if debug_mode == 5u {
        return environment_refl;
    }

    let mat_ao = s.occlusion;
    let combined_ao = mat_ao * ssao;
    let indirect_ao = select(vec3<f32>(combined_ao), multi_bounce_ao(combined_ao, s.albedo), (qflags & Q_AO_MULTI_BOUNCE) != 0u);
    let spec_ao = select(combined_ao, specular_occlusion(n_dot_v, combined_ao, roughness), (qflags & Q_SPECULAR_AO) != 0u);

    return diffuse_color * (direct * mat_ao + indirect * indirect_ao) + direct_specular * mat_ao + env_specular * spec_ao + s.emissive;
}

struct Shaded {
    color: vec3<f32>,
    alpha: f32,
}

fn shade(in: Varyings, front: bool, alpha_cutoff: f32, skip_binary_discard: bool) -> Shaded {
    let all = uvs(in);
    let mi = in.draw_meta.x;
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
    } else if kind == 6u {
        s = complex(mi, in, all[0], all[1], alpha_cutoff, skip_binary_discard);
    } else if kind == 7u {
        s = parallax_window(mi, in, all[0], all[1], front, info.z);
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
    let cutoff = bitcast<f32>(materials[in.draw_meta.x].info.w);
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

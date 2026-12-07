// Depth + octahedral view-space normal prepass (concatenated after common.wgsl).
// Populates MSAA (or 1x) depth + geometric view normals so XeGTAO runs before forward shading
// and opaque PBR runs with Equal-Z zero overdraw.

fn view_normal_oct(in: Varyings, front: bool, double_sided: bool) -> vec2<f32> {
    var ng = normalize(in.normal);
    if double_sided && !front {
        ng = -ng;
    }
    let vn = normalize((frame.view * vec4<f32>(ng, 0.0)).xyz);
    return oct_encode(vn);
}

@fragment
fn prepass_opaque(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let flags = materials[in.draw_meta.x].info.z;
    let enc = view_normal_oct(in, front, (flags & DOUBLE_SIDED) != 0u);
    return vec4<f32>(enc, 1.0, 1.0);
}

@fragment
fn prepass_mask(in: Varyings, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let all = uvs(in);
    let mi = in.draw_meta.x;
    let info = materials[mi].info;
    let kind = info.x;
    let flags = info.z;
    let cutoff = bitcast<f32>(info.w);
    let tex0 = materials[mi].tex0;

    var alpha: f32;
    if kind == 1u {
        let at1 = layer_uv(mi, 0u, (flags & UV2_1) != 0u, all[0], all[1]);
        alpha = sample_tex(tex0.x, at1, vec4<f32>(1.0)).a;
    } else if kind == 6u {
        let at = layer_uv(mi, 0u, false, all[0], all[1]);
        alpha = sample_tex(tex0.x, at, vec4<f32>(1.0)).a * materials[mi].factor.a;
    } else {
        alpha = sample_tex(tex0.x, all[0], vec4<f32>(1.0)).a * materials[mi].factor.a;
    }

    let enc = view_normal_oct(in, front, (flags & DOUBLE_SIDED) != 0u);
    if (frame.quality_flags.x & Q_A2C) != 0u {
        // Sharpened alpha-to-coverage (Valve/Golus): crisp 4x MSAA sub-pixel edges on fences and foliage.
        let sharp = clamp((alpha - cutoff) / max(fwidth(alpha), 0.0001) + 0.5, 0.0, 1.0);
        if sharp <= 0.001 {
            discard;
        }
        return vec4<f32>(enc, 1.0, sharp);
    }
    if alpha < cutoff {
        discard;
    }
    return vec4<f32>(enc, 1.0, 1.0);
}

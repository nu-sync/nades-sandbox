// Compute resolve from 4x MSAA depth + octahedral normal prepass into single-sample textures
// for XeGTAO, water refraction, and depth-feathered effects (mirroring Source 2 Viewer's compute resolve).

@group(0) @binding(0) var msaa_depth: texture_depth_multisampled_2d;
@group(0) @binding(1) var msaa_normal: texture_multisampled_2d<f32>;
@group(0) @binding(2) var out_depth: texture_storage_2d<r32float, write>;
@group(0) @binding(3) var out_normal: texture_storage_2d<rgba16float, write>;

fn oct_decode(e: vec2<f32>) -> vec3<f32> {
    let f = e * 2.0 - 1.0;
    var n = vec3<f32>(f.x, f.y, 1.0 - abs(f.x) - abs(f.y));
    let t = clamp(-n.z, 0.0, 1.0);
    let sx = select(1.0, -1.0, n.x >= 0.0);
    let sy = select(1.0, -1.0, n.y >= 0.0);
    n.x += sx * t;
    n.y += sy * t;
    return normalize(n);
}

@compute @workgroup_size(8, 8)
fn resolve_msaa4(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(out_depth);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let p = vec2<i32>(id.xy);
    var best_d = -1.0;
    var best_n = vec4<f32>(0.5, 0.5, 0.0, 0.0);
    // Reversed-Z: larger depth is closer. Picking closest sample prevents background bleed on silhouette edges.
    for (var s = 0; s < 4; s++) {
        let d = textureLoad(msaa_depth, p, s);
        if d > best_d {
            best_d = d;
            best_n = textureLoad(msaa_normal, p, s);
        }
    }
    let valid = select(0.0, 1.0, best_d > 0.0 && best_n.z > 0.5);
    let vn = select(vec3<f32>(0.0, 0.0, 1.0), oct_decode(best_n.rg), valid > 0.5);
    textureStore(out_depth, id.xy, vec4<f32>(max(best_d, 0.0), 0.0, 0.0, 1.0));
    textureStore(out_normal, id.xy, vec4<f32>(vn, valid));
}

// Depth-only 4x MSAA resolve used after forward draws that write depth (grenades, viewmodels, flash stars).
@compute @workgroup_size(8, 8)
fn resolve_depth_msaa4(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(out_depth);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let p = vec2<i32>(id.xy);
    var best_d = 0.0;
    for (var s = 0; s < 4; s++) {
        best_d = max(best_d, textureLoad(msaa_depth, p, s));
    }
    textureStore(out_depth, id.xy, vec4<f32>(best_d, 0.0, 0.0, 1.0));
}

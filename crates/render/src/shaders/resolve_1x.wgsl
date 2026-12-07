// Single-sample depth + octahedral normal unpack into the same resolved targets used by XeGTAO & water.

@group(0) @binding(0) var single_depth: texture_depth_2d;
@group(0) @binding(1) var single_normal: texture_2d<f32>;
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
fn resolve_1x(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(out_depth);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let p = vec2<i32>(id.xy);
    let d = textureLoad(single_depth, p, 0);
    let enc = textureLoad(single_normal, p, 0);
    let valid = select(0.0, 1.0, d > 0.0 && enc.z > 0.5);
    let vn = select(vec3<f32>(0.0, 0.0, 1.0), oct_decode(enc.rg), valid > 0.5);
    textureStore(out_depth, id.xy, vec4<f32>(d, 0.0, 0.0, 1.0));
    textureStore(out_normal, id.xy, vec4<f32>(vn, valid));
}

// Depth-only 1x copy used on Low (no prepass/normals allocated) and after forward depth writers on Medium.
@compute @workgroup_size(8, 8)
fn resolve_depth_1x(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(out_depth);
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let d = textureLoad(single_depth, vec2<i32>(id.xy), 0);
    textureStore(out_depth, id.xy, vec4<f32>(d, 0.0, 0.0, 1.0));
}

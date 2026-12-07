// A presented frame as NV12 (yuv.rs): rows 0..height are luma, the rows after them chroma with U and V interleaved,
// written as packed u32s directly into a tightly-aligned 1D storage buffer (4-byte row stride: zero padding at 1080p,
// 720p, 4K). Integers throughout: swscale's own coefficients, shifts and vertical chroma filter, so the bytes are
// FFmpeg's (S51).
//
// Each 8×8 workgroup covers a 32×16 pixel tile (each thread handles 4 horizontal pixels = 1 u32 luma word and 2 chroma
// pairs = 1 u32 UV word) and caches the 22 source rows of 15-bit chroma pairs in workgroup shared memory.

struct Params {
    size: vec2<u32>,
    stride_u32: u32,
    paints: u32,
    // bounding box of all paints: (min_x, min_y, max_x, max_y); workgroups outside skip the loop
    paint_bounds: vec4<i32>,
    rects: array<vec4<i32>, 8>,
    colors: array<vec4<i32>, 8>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var frame: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> out: array<u32>;

// 22 source rows × 8 threads/row: each entry holds (u0, v0, u1, v1) at 15 bits for 4 horizontal pixels.
var<workgroup> ctile: array<vec4<i32>, 176>;

fn load_rgb(x: i32, y: i32, has_paint: bool) -> vec3<i32> {
    let p = vec2<i32>(x, y);
    var value = vec3<i32>(textureLoad(frame, p, 0).rgb * 255.0 + 0.5);
    if has_paint {
        for (var k = 0u; k < params.paints; k++) {
            let r = params.rects[k];
            if p.x >= r.x && p.y >= r.y && p.x < r.z && p.y < r.w {
                value = params.colors[k].rgb;
            }
        }
    }
    return value;
}

fn luma_of(c: vec3<i32>) -> u32 {
    return u32(min(255, (((8414 * c.r + 16519 * c.g + 3208 * c.b + 0x80100) >> 9u) + 32) >> 6u));
}

fn chroma_pair(a: vec3<i32>, b: vec3<i32>) -> vec2<i32> {
    let s = a + b;
    return vec2<i32>(
        ((-4865 * s.r - 9528 * s.g + 14392 * s.b + (0x4001 << 9u)) >> 10u) << 1u,
        ((14392 * s.r - 12061 * s.g - 2332 * s.b + (0x4001 << 9u)) >> 10u) << 1u,
    );
}

@compute @workgroup_size(8, 8)
fn nv12(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(global_invocation_id) gid: vec3<u32>,
) {
    let width = i32(params.size.x);
    let height = i32(params.size.y);
    let base_y = i32(wg.y * 16u);
    let wg_x0 = i32(wg.x * 32u);
    let wg_y0 = base_y - 3;
    // workgroup-uniform check: 99.9% of tiles skip the overlay loop completely
    let has_paint = params.paints > 0u
        && wg_x0 < params.paint_bounds.z
        && wg_x0 + 32 > params.paint_bounds.x
        && wg_y0 < params.paint_bounds.w
        && wg_y0 + 22 > params.paint_bounds.y;

    let x0 = i32(gid.x * 4u);
    let in_x = x0 < width;
    let has_hi = x0 + 2 < width;

    // Load 22 source rows into shared chroma tile while writing the 16 in-tile luma rows directly.
    for (var ry = lid.y; ry < 22u; ry += 8u) {
        if in_x {
            let raw_y = base_y + i32(ry) - 3;
            let sy = clamp(raw_y, 0, height - 1);
            let p0 = load_rgb(x0, sy, has_paint);
            let p1 = load_rgb(x0 + 1, sy, has_paint);
            var p2 = vec3<i32>(0);
            var p3 = vec3<i32>(0);
            if has_hi {
                p2 = load_rgb(x0 + 2, sy, has_paint);
                p3 = load_rgb(x0 + 3, sy, has_paint);
            }
            if ry >= 3u && ry < 19u && raw_y < height {
                let y0 = luma_of(p0);
                let y1 = luma_of(p1);
                let y2 = select(0u, luma_of(p2), has_hi);
                let y3 = select(0u, luma_of(p3), has_hi);
                out[u32(raw_y) * params.stride_u32 + gid.x] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
            }
            let c0 = chroma_pair(p0, p1);
            let c1 = select(vec2<i32>(0), chroma_pair(p2, p3), has_hi);
            ctile[ry * 8u + lid.x] = vec4<i32>(c0, c1);
        }
    }

    workgroupBarrier();

    if in_x && gid.y < params.size.y / 2u {
        var taps = array<i32, 8>(-58, -172, 492, 1786, 1786, 492, -172, -58);
        var sum = vec4<i32>(0);
        let row0 = lid.y * 2u;
        for (var k = 0u; k < 8u; k++) {
            sum += taps[k] * ctile[(row0 + k) * 8u + lid.x];
        }
        let uv = clamp((sum + (64 << 12u)) >> vec4<u32>(19u), vec4<i32>(0), vec4<i32>(255));
        let u0 = u32(uv.x);
        let v0 = u32(uv.y);
        let u1 = select(0u, u32(uv.z), has_hi);
        let v1 = select(0u, u32(uv.w), has_hi);
        out[(params.size.y + gid.y) * params.stride_u32 + gid.x] = u0 | (v0 << 8u) | (u1 << 16u) | (v1 << 24u);
    }
}

// Flat rectangles over a finished frame: the crosshair and what a tracked player holds down. Positions arrive in
// clip space, colours as linear RGB with straight alpha.

struct In {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
}

struct Out {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
}

@vertex
fn vertex(in: In) -> Out {
    return Out(vec4<f32>(in.position, 0.0, 1.0), in.color);
}

@fragment
fn fragment(in: Out) -> @location(0) vec4<f32> {
    return in.color;
}

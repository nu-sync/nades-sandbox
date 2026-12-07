//! Flat rectangles painted over a finished frame, in pixels: a crosshair, the keys a tracked player holds down, a
//! line of text in a 5×7 font. They are drawn on the GPU into the frame's own texture, after the scene is presented
//! and before the frame is read back or converted for an encoder, so stills, RGBA and NV12 frames all carry them.

use bytemuck::{Pod, Zeroable};

/// A rectangle in pixels from the frame's top left (`x0, y0, x1, y1`, the ends exclusive) and its colour: sRGB bytes
/// and an opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub at: [f32; 4],
    pub color: [u8; 3],
    pub alpha: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 2],
    color: [f32; 4],
}

/// The pipeline and the buffer the rectangles go through.
pub struct Hud {
    pipeline: wgpu::RenderPipeline,
    buffer: Option<wgpu::Buffer>,
}

fn linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

impl Hud {
    /// For frames of `format` (sRGB: the colours are blended in linear light and encoded by the target).
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("hud"), source: wgpu::ShaderSource::Wgsl(include_str!("hud.wgsl").into()) });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("hud"), bind_group_layouts: &[], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hud"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4] })],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fragment"), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })] }),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, buffer: None }
    }

    /// Uploads `rects` into the HUD vertex buffer and returns the vertex count to draw inside an existing render pass.
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: (u32, u32), rects: &[Rect]) -> Option<u32> {
        if rects.is_empty() {
            return None;
        }
        let (w, h) = (size.0 as f32, size.1 as f32);
        let mut vertices = Vec::with_capacity(rects.len() * 6);
        for r in rects {
            let color = [linear(r.color[0]), linear(r.color[1]), linear(r.color[2]), r.alpha];
            let [x0, y0, x1, y1] = [r.at[0] / w * 2.0 - 1.0, 1.0 - r.at[1] / h * 2.0, r.at[2] / w * 2.0 - 1.0, 1.0 - r.at[3] / h * 2.0];
            for position in [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]] {
                vertices.push(Vertex { position, color });
            }
        }
        let bytes: &[u8] = bytemuck::cast_slice(&vertices);
        if self.buffer.as_ref().is_none_or(|b| b.size() < bytes.len() as u64) {
            self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor { label: Some("hud"), size: (bytes.len() as u64).next_power_of_two().max(4096), usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }));
        }
        let buffer = self.buffer.as_ref().expect("the hud's buffer");
        queue.write_buffer(buffer, 0, bytes);
        Some(vertices.len() as u32)
    }

    /// Draws the prepared HUD vertices inside an existing render pass (e.g., right after `present`).
    pub fn draw_in_pass<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, vertices: u32) {
        if let Some(buffer) = &self.buffer
            && vertices > 0
        {
            let bytes = u64::from(vertices) * std::mem::size_of::<Vertex>() as u64;
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, buffer.slice(..bytes));
            pass.draw(0..vertices, 0..1);
        }
    }

    /// Paints `rects`, in order, over `target` (a frame `size` pixels across), keeping what it holds.
    pub fn draw(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, size: (u32, u32), rects: &[Rect]) {
        let Some(vertices) = self.prepare(device, queue, size, rects) else { return };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hud"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
            ..Default::default()
        });
        self.draw_in_pass(&mut pass, vertices);
    }
}

/// A character's 5×7 dots, a row a byte from the top, the leftmost dot the 16s bit; a space for what the font lacks.
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 2, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 21, 10],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [31, 2, 4, 2, 1, 17, 14],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 30, 1, 1, 17, 14],
        '6' => [6, 8, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 2, 12],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        ':' => [0, 12, 12, 0, 12, 12, 0],
        ',' => [0, 0, 0, 0, 4, 4, 8],
        '\'' => [4, 4, 8, 0, 0, 0, 0],
        '-' => [0, 0, 0, 31, 0, 0, 0],
        '+' => [0, 4, 4, 31, 4, 4, 0],
        '=' => [0, 0, 31, 0, 31, 0, 0],
        '/' => [1, 1, 2, 4, 8, 16, 16],
        '_' => [0, 0, 0, 0, 0, 0, 31],
        '|' => [4, 4, 4, 4, 4, 4, 4],
        '!' => [4, 4, 4, 4, 4, 0, 4],
        '?' => [14, 17, 1, 2, 4, 0, 4],
        '(' => [2, 4, 8, 8, 8, 4, 2],
        ')' => [8, 4, 2, 2, 2, 4, 8],
        '[' => [14, 8, 8, 8, 8, 8, 14],
        ']' => [14, 2, 2, 2, 2, 2, 14],
        '*' => [0, 4, 21, 14, 21, 4, 0],
        '#' => [10, 10, 31, 10, 31, 10, 10],
        '%' => [25, 25, 2, 4, 8, 19, 19],
        _ => [0; 7],
    }
}

/// How wide `text` is drawn with dots `dot` pixels across: five dots a character and one between.
pub fn text_width(text: &str, dot: f32) -> f32 {
    (text.chars().count() as f32 * 6.0 - 1.0).max(0.0) * dot
}

/// `text` from its top left at `(x, y)`, its dots `dot` pixels across: a rectangle for every run of dots along a row.
pub fn text(out: &mut Vec<Rect>, text: &str, (x, y): (f32, f32), dot: f32, color: [u8; 3], alpha: f32) {
    for (k, c) in text.chars().enumerate() {
        let left = x + k as f32 * 6.0 * dot;
        for (row, bits) in glyph(c).into_iter().enumerate() {
            let mut column = 0;
            while column < 5 {
                let on = |c: usize| bits & (16 >> c) != 0;
                if !on(column) {
                    column += 1;
                    continue;
                }
                let end = (column..5).find(|c| !on(*c)).unwrap_or(5);
                out.push(Rect { at: [left + column as f32 * dot, y + row as f32 * dot, left + end as f32 * dot, y + (row + 1) as f32 * dot], color, alpha });
                column = end;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_a_rectangle_for_every_run_of_dots() {
        let mut rects = Vec::new();
        text(&mut rects, "T", (10.0, 20.0), 2.0, [255; 3], 1.0);
        // the bar across the top, then six dots of the stem
        assert_eq!(rects.len(), 7);
        assert_eq!(rects[0].at, [10.0, 20.0, 20.0, 22.0]);
        assert_eq!(rects[6].at, [14.0, 32.0, 16.0, 34.0]);
        assert_eq!(text_width("AB", 2.0), 22.0);
        rects.clear();
        text(&mut rects, " é", (0.0, 0.0), 1.0, [0; 3], 1.0);
        assert!(rects.is_empty(), "what the font lacks is a space");
    }
}

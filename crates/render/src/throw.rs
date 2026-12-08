//! What the scene's throws add to the map (`throw.wgsl`): flights as tubes with their marks, each grenade flying along
//! its own, a flash's or HE's burst, and a fire's sprites with the film and scorch under its flames, as
//! show-me-the-nades' web view draws them (`render/effects.ts`, `render/fire.ts`).
//!
//! Everything is in Hammer units with z up; the frame's matrices take it to the scene's frame. The arcs are built when
//! they change ([`ThrowLayer::set_arcs`]); what moves (the grenades, the fires' sprites, the bursts) is rewritten for
//! each moment ([`ThrowLayer::set_moment`]).

use std::num::NonZeroU64;
use std::sync::Arc as Shared;

use bytemuck::{Pod, Zeroable};
use glam::{DVec3, Mat4, Vec3};
use nades_scene::fire::{self, FireKind};
use nades_scene::stage::{Stage, nade_color};
use wgpu::util::DeviceExt as _;

use crate::map::DEPTH_FORMAT;
use crate::post::HDR_FORMAT;
use crate::smoke::SMOKE_DEPTH_FORMAT;
use crate::view::{INCH, View};

/// Hammer units (z up) into the scene's frame (glTF: metres, y up): x_scene = y·inch, y_scene = z·inch, z_scene = x·inch.
pub fn source_to_scene() -> Mat4 {
    Mat4::from_cols(glam::Vec4::new(0.0, 0.0, INCH, 0.0), glam::Vec4::new(INCH, 0.0, 0.0, 0.0), glam::Vec4::new(0.0, INCH, 0.0, 0.0), glam::Vec4::W)
}

/// A point in Hammer units in the scene's frame.
pub fn to_scene(p: DVec3) -> Vec3 {
    Vec3::new(p.y as f32, p.z as f32, p.x as f32) * INCH
}

/// A direction in the scene's frame in Hammer units' axes.
pub fn to_source_dir(d: Vec3) -> Vec3 {
    Vec3::new(d.z, d.x, d.y)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct FrameUniform {
    view_proj: [f32; 16],
    view: [f32; 16],
    projection: [f32; 16],
    eye: [f32; 4],
    sun: [f32; 4],
    screen: [f32; 4],
    flip: [f32; 4],
    grid: [f32; 4],
    grid2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default, Debug)]
struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
    color: [f32; 4],
    params: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct GlowInstance {
    centre: [f32; 4],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct SpriteInstance {
    pos: [f32; 4],
    shape: [f32; 4],
    look: [f32; 4],
    colour: [f32; 4],
    tone: [f32; 4],
    book: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct PatchInstance {
    pos: [f32; 4],
    normal: [f32; 4],
    data: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct FlashInstance {
    /// xyz centre (Hammer units), w radius.
    centre_radius: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct VmParams {
    from_eye: [[f32; 4]; 4],
    wide: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SkinnedVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    bones: [u32; 4],
    weights: [f32; 4],
}

/// Static unit-radius flash star + outline meshes on the GPU, built lazily once on the first flash burst.
struct FlashMeshes {
    star: wgpu::Buffer,
    outline: wgpu::Buffer,
    count: u32,
}

fn build_flash_meshes(device: &wgpu::Device) -> FlashMeshes {
    let mut star = Meshes::default();
    let mut outline = Meshes::default();
    star.flash_star(&mut outline, Vec3::ZERO, 1.0);
    let count = star.vertices.len() as u32;
    let star = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("flash star"), contents: bytemuck::cast_slice(&star.vertices), usage: wgpu::BufferUsages::VERTEX });
    let outline = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("flash outline"), contents: bytemuck::cast_slice(&outline.vertices), usage: wgpu::BufferUsages::VERTEX });
    FlashMeshes { star, outline, count }
}

/// A mesh's vertices as triangles, appended to one list.
#[derive(Default)]
struct Meshes {
    vertices: Vec<Vertex>,
}

impl Meshes {
    fn push(&mut self, p: [Vec3; 3], n: [Vec3; 3], color: [f32; 4], params: [f32; 2]) {
        self.push_colored(p, n, [color; 3], params);
    }

    fn push_colored(&mut self, p: [Vec3; 3], n: [Vec3; 3], colors: [[f32; 4]; 3], params: [f32; 2]) {
        for k in 0..3 {
            self.vertices.push(Vertex { position: p[k].into(), normal: n[k].into(), color: colors[k], params });
        }
    }

    /// A tapered, per-ring-radius and per-ring-alpha tube along `samples`, `sides` around, with a rounded comet cap
    /// at the head (`samples.last()`) when its radius and alpha are non-zero.
    fn tapered_tube(&mut self, samples: &[TrailSample], sides: usize, rgb: [f32; 3], radius_scale: f32, alpha_scale: f32, params: [f32; 2]) {
        if samples.len() < 2 || sides < 3 || radius_scale <= 0.0 || alpha_scale <= 0.0 {
            return;
        }
        let centres: Vec<Vec3> = samples.iter().map(|s| v3(s.pos)).collect();
        let frames = transport_frames(&centres);
        let ring = |i: usize| -> (Vec<(Vec3, Vec3)>, [f32; 4]) {
            let (n, b) = frames[i];
            let r = (samples[i].radius * radius_scale).max(0.0);
            let a = (samples[i].alpha * alpha_scale).clamp(0.0, 1.0);
            let pts = (0..=sides)
                .map(|k| {
                    let ang = (k % sides) as f32 / sides as f32 * std::f32::consts::TAU;
                    let normal = n * ang.cos() + b * ang.sin();
                    (centres[i] + normal * r, normal)
                })
                .collect();
            (pts, [rgb[0], rgb[1], rgb[2], a])
        };
        let (mut prev_pts, mut prev_col) = ring(0);
        for i in 1..samples.len() {
            let (next_pts, next_col) = ring(i);
            if prev_col[3] > 1e-4 || next_col[3] > 1e-4 {
                for k in 0..sides {
                    let (a, b, c, d) = (prev_pts[k], prev_pts[k + 1], next_pts[k + 1], next_pts[k]);
                    self.push_colored([a.0, b.0, c.0], [a.1, b.1, c.1], [prev_col, prev_col, next_col], params);
                    self.push_colored([a.0, c.0, d.0], [a.1, c.1, d.1], [prev_col, next_col, next_col], params);
                }
            }
            prev_pts = next_pts;
            prev_col = next_col;
        }
        // Close the leading comet head with a smooth forward tip so it never looks like an open hollow pipe.
        let last = samples.len() - 1;
        let head_r = (samples[last].radius * radius_scale).max(0.0);
        if head_r > 0.05 && prev_col[3] > 1e-4 {
            let fwd = (centres[last] - centres[last - 1]).normalize_or(Vec3::X);
            let tip = centres[last] + fwd * (head_r * 1.25);
            for k in 0..sides {
                let (a, b) = (prev_pts[k], prev_pts[k + 1]);
                self.push_colored([a.0, b.0, tip], [a.1, b.1, fwd], [prev_col; 3], params);
            }
        }
    }

    /// A ring-by-ring tube around `centres` (with their tangents), `sides` around.
    fn tube(&mut self, centres: &[Vec3], radius: f32, sides: usize, color: [f32; 4], params: [f32; 2]) {
        if centres.len() < 2 {
            return;
        }
        let frames = transport_frames(centres);
        let ring = |i: usize| -> Vec<(Vec3, Vec3)> {
            let (n, b) = frames[i];
            (0..=sides)
                .map(|k| {
                    let a = k as f32 / sides as f32 * std::f32::consts::TAU;
                    let normal = n * a.cos() + b * a.sin();
                    (centres[i] + normal * radius, normal)
                })
                .collect()
        };
        let mut previous = ring(0);
        for i in 1..centres.len() {
            let next = ring(i);
            for k in 0..sides {
                let (a, b, c, d) = (previous[k], previous[k + 1], next[k + 1], next[k]);
                self.push([a.0, b.0, c.0], [a.1, b.1, c.1], color, params);
                self.push([a.0, c.0, d.0], [a.1, c.1, d.1], color, params);
            }
            previous = next;
        }
    }

    fn flash_star(&mut self, outline: &mut Meshes, centre: Vec3, radius: f32) {
        let phi = (1.0 + 5.0_f32.sqrt()) * 0.5;
        let directions = [
            Vec3::new(-1.0, phi, 0.0), Vec3::new(1.0, phi, 0.0), Vec3::new(-1.0, -phi, 0.0), Vec3::new(1.0, -phi, 0.0),
            Vec3::new(0.0, -1.0, phi), Vec3::new(0.0, 1.0, phi), Vec3::new(0.0, -1.0, -phi), Vec3::new(0.0, 1.0, -phi),
            Vec3::new(phi, 0.0, -1.0), Vec3::new(phi, 0.0, 1.0), Vec3::new(-phi, 0.0, -1.0), Vec3::new(-phi, 0.0, 1.0),
        ].map(Vec3::normalize);
        let faces = [
            [0, 11, 5], [0, 5, 1], [0, 1, 7], [0, 7, 10], [0, 10, 11],
            [1, 5, 9], [5, 11, 4], [11, 10, 2], [10, 7, 6], [7, 1, 8],
            [3, 9, 4], [3, 4, 2], [3, 2, 6], [3, 6, 8], [3, 8, 9],
            [4, 9, 5], [2, 4, 11], [6, 2, 10], [8, 6, 7], [9, 8, 1],
        ];
        const STEPS: usize = 24;
        for face in faces {
            let [a, b, c] = face.map(|i| directions[i]);
            let point = |i: usize, j: usize| {
                let u = i as f32 / STEPS as f32;
                let v = j as f32 / STEPS as f32;
                let w = 1.0 - u - v;
                let direction = (a * w + b * u + c * v).normalize();
                let peak = w.max(u).max(v);
                direction * (0.46 + 0.54 * peak.powi(4))
            };
            for i in 0..STEPS {
                for j in 0..STEPS - i {
                    let triangles = [[point(i, j), point(i + 1, j), point(i, j + 1)], [point(i + 1, j), point(i + 1, j + 1), point(i, j + 1)]];
                    let count = if i + j + 1 < STEPS { 2 } else { 1 };
                    for mut points in triangles.into_iter().take(count) {
                        let mut normal = (points[1] - points[0]).cross(points[2] - points[0]).normalize();
                        if normal.dot(points[0] + points[1] + points[2]) < 0.0 {
                            points.swap(1, 2);
                            normal = -normal;
                        }
                        for point in points {
                            let smooth_normal = point.normalize();
                            let shade = 0.75 + 0.25 * smooth_normal.dot(Vec3::new(0.3, -0.5, 0.8).normalize()).max(0.0);
                            self.vertices.push(Vertex { position: (centre + point * radius).into(), normal: smooth_normal.into(), color: [shade, shade * 0.82, 0.025, 1.0], params: [0.0, 0.0] });
                        }
                        outline.push(points.map(|p| centre + p * radius * 1.09), [normal; 3], [0.11, 0.028, 0.0, 1.0], [0.0, 0.0]);
                    }
                }
            }
        }
    }

    fn sphere(&mut self, centre: Vec3, radius: f32, color: [f32; 4], params: [f32; 2]) {
        self.ellipsoid(centre, radius, 0.0, Mat4::IDENTITY, color, params);
    }

    /// A sphere, or a capsule when `length` (along its z) is above 0, turned by `turn`.
    fn ellipsoid(&mut self, centre: Vec3, radius: f32, length: f32, turn: Mat4, color: [f32; 4], params: [f32; 2]) {
        let (rings, sides) = (12, 16);
        let point = |i: usize, k: usize| -> (Vec3, Vec3) {
            let polar = i as f32 / rings as f32 * std::f32::consts::PI;
            let a = k as f32 / sides as f32 * std::f32::consts::TAU;
            let normal = Vec3::new(polar.sin() * a.cos(), polar.sin() * a.sin(), polar.cos());
            let stretch = if normal.z >= 0.0 { length * 0.5 } else { -length * 0.5 };
            let local = normal * radius + Vec3::new(0.0, 0.0, stretch);
            (centre + turn.transform_vector3(local), turn.transform_vector3(normal))
        };
        for i in 0..rings {
            for k in 0..sides {
                let (a, b, c, d) = (point(i, k), point(i, k + 1), point(i + 1, k + 1), point(i + 1, k));
                self.push([a.0, c.0, b.0], [a.1, c.1, b.1], color, params);
                self.push([a.0, d.0, c.0], [a.1, d.1, c.1], color, params);
            }
        }
    }

    /// A closed cone from `base` (radius `base_radius`) to `tip`, with outward-facing normals.
    fn cone(&mut self, base: Vec3, tip: Vec3, base_radius: f32, sides: usize, color: [f32; 4], params: [f32; 2]) {
        let axis = tip - base;
        let len = axis.length();
        if len < 1e-4 || sides < 3 {
            return;
        }
        let t = axis / len;
        let least = if t.x.abs() <= t.y.abs() && t.x.abs() <= t.z.abs() {
            Vec3::X
        } else if t.y.abs() <= t.z.abs() {
            Vec3::Y
        } else {
            Vec3::Z
        };
        let n = t.cross(least).normalize_or(Vec3::Y);
        let b = t.cross(n).normalize_or(Vec3::Z);
        let slope = base_radius / len;
        let ring: Vec<(Vec3, Vec3)> = (0..=sides)
            .map(|k| {
                let a = (k % sides) as f32 / sides as f32 * std::f32::consts::TAU;
                let radial = n * a.cos() + b * a.sin();
                (base + radial * base_radius, (radial + t * slope).normalize_or(radial))
            })
            .collect();
        for k in 0..sides {
            let (p0, n0) = ring[k];
            let (p1, n1) = ring[k + 1];
            let nt = (n0 + n1).normalize_or(t);
            self.push([p0, p1, tip], [n0, n1, nt], color, params);
            self.push([base, p1, p0], [-t; 3], color, params);
        }
    }

    /// A closed horizontal or oriented torus ring centered at `centre` with axis `normal`.
    #[allow(clippy::too_many_arguments)]
    fn ring(&mut self, centre: Vec3, normal: Vec3, major_radius: f32, tube_radius: f32, segments: usize, sides: usize, color: [f32; 4], params: [f32; 2]) {
        if segments < 3 || major_radius <= 0.0 || tube_radius <= 0.0 {
            return;
        }
        let axis = normal.normalize_or(Vec3::Z);
        let least = if axis.x.abs() <= axis.y.abs() && axis.x.abs() <= axis.z.abs() {
            Vec3::X
        } else if axis.y.abs() <= axis.z.abs() {
            Vec3::Y
        } else {
            Vec3::Z
        };
        let u = axis.cross(least).normalize_or(Vec3::X);
        let v = axis.cross(u).normalize_or(Vec3::Y);
        let centres: Vec<Vec3> = (0..=segments)
            .map(|i| {
                let a = (i % segments) as f32 / segments as f32 * std::f32::consts::TAU;
                centre + (u * a.cos() + v * a.sin()) * major_radius
            })
            .collect();
        self.tube(&centres, tube_radius, sides, color, params);
    }

    /// An 8-faced vertical diamond/octahedron beacon centered at `centre`.
    fn diamond(&mut self, centre: Vec3, radius: f32, half_height: f32, color: [f32; 4], params: [f32; 2]) {
        let eq = [
            centre + Vec3::new(radius, 0.0, 0.0),
            centre + Vec3::new(0.0, radius, 0.0),
            centre + Vec3::new(-radius, 0.0, 0.0),
            centre + Vec3::new(0.0, -radius, 0.0),
        ];
        let top = centre + Vec3::new(0.0, 0.0, half_height);
        let bot = centre + Vec3::new(0.0, 0.0, -half_height);
        for k in 0..4 {
            let (e0, e1) = (eq[k], eq[(k + 1) % 4]);
            let nt = (e1 - e0).cross(top - e0).normalize_or(Vec3::Z);
            self.push([e0, e1, top], [nt; 3], color, params);
            let nb = (e0 - e1).cross(bot - e1).normalize_or(Vec3::NEG_Z);
            self.push([e1, e0, bot], [nb; 3], color, params);
        }
    }

    /// A flat oriented rectangular bar on the horizontal plane (used for dead-player ground markers).
    #[allow(clippy::too_many_arguments)]
    fn flat_bar(&mut self, centre: Vec3, dir: Vec3, length: f32, width: f32, height: f32, color: [f32; 4], params: [f32; 2]) {
        let u = Vec3::new(dir.x, dir.y, 0.0).normalize_or(Vec3::X);
        let v = Vec3::Z.cross(u).normalize_or(Vec3::Y);
        let w = Vec3::Z;
        let (hl, hw, hh) = (length * 0.5, width * 0.5, height * 0.5);
        let pt = |su: f32, sv: f32, sw: f32| centre + u * (su * hl) + v * (sv * hw) + w * (sw * hh);
        let faces = [
            ([pt(-1.0, -1.0, 1.0), pt(1.0, -1.0, 1.0), pt(1.0, 1.0, 1.0), pt(-1.0, 1.0, 1.0)], w),
            ([pt(-1.0, 1.0, -1.0), pt(1.0, 1.0, -1.0), pt(1.0, -1.0, -1.0), pt(-1.0, -1.0, -1.0)], -w),
            ([pt(1.0, -1.0, -1.0), pt(1.0, 1.0, -1.0), pt(1.0, 1.0, 1.0), pt(1.0, -1.0, 1.0)], u),
            ([pt(-1.0, 1.0, -1.0), pt(-1.0, -1.0, -1.0), pt(-1.0, -1.0, 1.0), pt(-1.0, 1.0, 1.0)], -u),
            ([pt(-1.0, 1.0, -1.0), pt(1.0, 1.0, -1.0), pt(1.0, 1.0, 1.0), pt(-1.0, 1.0, 1.0)], v),
            ([pt(1.0, -1.0, -1.0), pt(-1.0, -1.0, -1.0), pt(-1.0, -1.0, 1.0), pt(1.0, -1.0, 1.0)], -v),
        ];
        for (mut q, n) in faces {
            if (q[1] - q[0]).cross(q[2] - q[0]).dot(n) < 0.0 {
                q.reverse();
            }
            self.push([q[0], q[1], q[2]], [n; 3], color, params);
            self.push([q[0], q[2], q[3]], [n; 3], color, params);
        }
    }

    /// A tapered 3D beam from `start` (`tail_radius`, `tail_color`) to `end` (`head_radius`, `head_color`),
    /// used for short-lived bullet tracers.
    #[allow(clippy::too_many_arguments)]
    fn beam(&mut self, start: Vec3, end: Vec3, tail_radius: f32, head_radius: f32, sides: usize, tail_color: [f32; 4], head_color: [f32; 4], params: [f32; 2]) {
        let axis = end - start;
        let len = axis.length();
        if len < 1e-3 || sides < 3 {
            return;
        }
        let t = axis / len;
        let least = if t.x.abs() <= t.y.abs() && t.x.abs() <= t.z.abs() {
            Vec3::X
        } else if t.y.abs() <= t.z.abs() {
            Vec3::Y
        } else {
            Vec3::Z
        };
        let n = t.cross(least).normalize_or(Vec3::Y);
        let b = t.cross(n).normalize_or(Vec3::Z);
        let ring = |centre: Vec3, r: f32| -> Vec<(Vec3, Vec3)> {
            (0..=sides)
                .map(|k| {
                    let a = (k % sides) as f32 / sides as f32 * std::f32::consts::TAU;
                    let radial = n * a.cos() + b * a.sin();
                    (centre + radial * r, radial)
                })
                .collect()
        };
        let r0 = ring(start, tail_radius);
        let r1 = ring(end, head_radius);
        for k in 0..sides {
            let (a, b_v, c, d) = (r0[k], r0[k + 1], r1[k + 1], r1[k]);
            // Triangle 1: a (tail), b (tail), c (head)
            self.vertices.push(Vertex { position: a.0.into(), normal: a.1.into(), color: tail_color, params });
            self.vertices.push(Vertex { position: b_v.0.into(), normal: b_v.1.into(), color: tail_color, params });
            self.vertices.push(Vertex { position: c.0.into(), normal: c.1.into(), color: head_color, params });
            // Triangle 2: a (tail), c (head), d (head)
            self.vertices.push(Vertex { position: a.0.into(), normal: a.1.into(), color: tail_color, params });
            self.vertices.push(Vertex { position: c.0.into(), normal: c.1.into(), color: head_color, params });
            self.vertices.push(Vertex { position: d.0.into(), normal: d.1.into(), color: head_color, params });
        }
    }
}

/// A normal and binormal along a polyline, carried from point to point without twisting (three's
/// `computeFrenetFrames` does the same).
fn transport_frames(points: &[Vec3]) -> Vec<(Vec3, Vec3)> {
    let tangent = |i: usize| {
        let (a, b) = if i + 1 < points.len() { (points[i], points[i + 1]) } else { (points[i - 1], points[i]) };
        (b - a).normalize_or(Vec3::X)
    };
    let t0 = tangent(0);
    // the axis the tangent leans on least
    let least = if t0.x.abs() <= t0.y.abs() && t0.x.abs() <= t0.z.abs() {
        Vec3::X
    } else if t0.y.abs() <= t0.z.abs() {
        Vec3::Y
    } else {
        Vec3::Z
    };
    let mut normal = t0.cross(least).normalize_or(Vec3::Y);
    let mut frames = Vec::with_capacity(points.len());
    let mut previous = t0;
    for i in 0..points.len() {
        let t = tangent(i);
        let axis = previous.cross(t);
        if axis.length() > 1e-6 {
            let angle = previous.dot(t).clamp(-1.0, 1.0).acos();
            normal = glam::Quat::from_axis_angle(axis.normalize(), angle) * normal;
        }
        let binormal = t.cross(normal).normalize_or(Vec3::Z);
        normal = binormal.cross(t).normalize_or(normal);
        frames.push((normal, binormal));
        previous = t;
    }
    frames
}

/// three.js's centripetal Catmull–Rom curve through `points`, sampled at `segments + 1` points evenly along its length.
fn catmull_rom(points: &[DVec3], segments: usize) -> Vec<Vec3> {
    let l = points.len();
    let at = |t: f64| -> DVec3 {
        let p = (l - 1) as f64 * t;
        let mut i = p.floor() as usize;
        let mut weight = p - i as f64;
        if weight == 0.0 && i == l - 1 {
            i = l - 2;
            weight = 1.0;
        }
        let p0 = if i > 0 { points[i - 1] } else { points[0] - points[1] + points[0] };
        let (p1, p2) = (points[i], points[i + 1]);
        let p3 = if i + 2 < l { points[i + 2] } else { points[l - 1] - points[l - 2] + points[l - 1] };
        let mut dt0 = p0.distance_squared(p1).powf(0.25);
        let mut dt1 = p1.distance_squared(p2).powf(0.25);
        let mut dt2 = p2.distance_squared(p3).powf(0.25);
        if dt1 < 1e-4 {
            dt1 = 1.0;
        }
        if dt0 < 1e-4 {
            dt0 = dt1;
        }
        if dt2 < 1e-4 {
            dt2 = dt1;
        }
        let axis = |x0: f64, x1: f64, x2: f64, x3: f64| {
            let t1 = ((x1 - x0) / dt0 - (x2 - x0) / (dt0 + dt1) + (x2 - x1) / dt1) * dt1;
            let t2 = ((x2 - x1) / dt1 - (x3 - x1) / (dt1 + dt2) + (x3 - x2) / dt2) * dt1;
            let (c0, c1, c2, c3) = (x1, t1, -3.0 * x1 + 3.0 * x2 - 2.0 * t1 - t2, 2.0 * x1 - 2.0 * x2 + t1 + t2);
            c0 + c1 * weight + c2 * weight * weight + c3 * weight * weight * weight
        };
        DVec3::new(axis(p0.x, p1.x, p2.x, p3.x), axis(p0.y, p1.y, p2.y, p3.y), axis(p0.z, p1.z, p2.z, p3.z))
    };
    // evenly along the length, as TubeGeometry's getPointAt places its rings
    let fine = 200.max(segments * 2);
    let samples: Vec<DVec3> = (0..=fine).map(|k| at(k as f64 / fine as f64)).collect();
    let mut lengths = vec![0.0];
    for w in samples.windows(2) {
        lengths.push(lengths.last().copied().unwrap_or(0.0) + w[0].distance(w[1]));
    }
    let total = lengths[fine];
    (0..=segments)
        .map(|k| {
            let target = total * k as f64 / segments as f64;
            let i = lengths.partition_point(|&d| d < target).clamp(1, fine);
            let (a, b) = (lengths[i - 1], lengths[i]);
            let f = if b > a { (target - a) / (b - a) } else { 0.0 };
            let p = samples[i - 1].lerp(samples[i], f);
            Vec3::new(p.x as f32, p.y as f32, p.z as f32)
        })
        .collect()
}

/// The effects pack's name for a grenade's model.
fn model_name(grenade: nades_scene::stage::Grenade) -> &'static str {
    use nades_scene::stage::Grenade;
    match grenade {
        Grenade::Smoke => "smokegrenade",
        Grenade::Flash => "flashbang",
        Grenade::He => "hegrenade",
        Grenade::Molotov => "molotov",
        Grenade::Incendiary => "incendiary",
        Grenade::Decoy => "decoy",
    }
}

fn rgba(rgb: [f64; 3], a: f32) -> [f32; 4] {
    [rgb[0] as f32, rgb[1] as f32, rgb[2] as f32, a]
}

fn srgb_channel(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn srgb(rgb: [f32; 3], a: f32) -> [f32; 4] {
    [srgb_channel(rgb[0]), srgb_channel(rgb[1]), srgb_channel(rgb[2]), a]
}

fn v3(p: DVec3) -> Vec3 {
    Vec3::new(p.x as f32, p.y as f32, p.z as f32)
}

/// Each sequence of a flipbook: its first frame and how many frames it plays.
type Sequences = Vec<(u32, u32)>;

/// One flipbook as decoded: its name, its atlas (RGBA8, its first row the top) and size, its grid, its sequences.
struct Book {
    name: String,
    pixels: Vec<u8>,
    size: (u32, u32),
    grid: (u32, u32),
    sequences: Sequences,
}

/// The fire's flipbooks and the grenades' models, decoded on the CPU: CS2's own, from the shared effects pack.
pub struct Flipbooks {
    books: Vec<Book>,
    grenades: Vec<nades_pack::effects::GrenadeModel>,
}

/// A vertex of a grenade's model: Hammer units, z up.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ModelVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

/// A grenade's model where it is: its transform's columns.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ModelInstance {
    columns: [[f32; 4]; 4],
}

/// A model's part ready to draw in a layer: its vertices, indices, their count, and its texture's bind group.
type ModelPart = (wgpu::Buffer, wgpu::Buffer, u32, wgpu::BindGroup);

/// A grenade's model on the GPU: each part's vertices, indices and base colour.
#[derive(Clone)]
pub struct GpuGrenade {
    name: String,
    parts: Vec<(wgpu::Buffer, wgpu::Buffer, u32, wgpu::TextureView)>,
}

/// The flipbooks on the GPU: one view each, and each one's name, grid and sequences. Made once ([`Flipbooks::upload`])
/// and shared by every map's layer: cloning it clones handles, not textures.
#[derive(Clone)]
pub struct GpuBooks {
    views: Vec<wgpu::TextureView>,
    layout: Vec<(String, (u32, u32), Sequences)>,
    grenades: Vec<GpuGrenade>,
}

impl Flipbooks {
    /// The flipbooks of the shared effects pack (`nades-pack --effects`), their atlases moved out of it, not copied.
    pub fn from_effects(effects: nades_pack::effects::Effects) -> Self {
        let books = effects
            .flipbooks
            .into_iter()
            .map(|f| Book { size: (f.columns * f.cell, f.rows * f.cell), grid: (f.columns, f.rows), name: f.name, pixels: f.rgba, sequences: f.sequences })
            .collect();
        Self { books, grenades: effects.grenades }
    }

    /// The flipbooks on the GPU, with every mip. Every texture's mips are made at once, a thread each: on one thread
    /// they were most of the upload (15-17 ms).
    pub fn upload(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> GpuBooks {
        let parts = self.grenades.iter().flat_map(|g| g.parts.iter().map(move |p| (g.name.as_str(), p.rgba.as_slice(), (p.width, p.height), true)));
        let sources: Vec<Source> = self.books.iter().map(|b| (b.name.as_str(), b.pixels.as_slice(), b.size, false)).chain(parts).collect();
        let below: Vec<Vec<Vec<u8>>> = std::thread::scope(|s| {
            let made: Vec<_> = sources.iter().map(|&(_, pixels, size, repeat)| s.spawn(move || mips_below(pixels, size, repeat))).collect();
            made.into_iter().map(|m| m.join().expect("a texture's mips")).collect()
        });
        let mut textures = sources.iter().zip(&below).map(|(&(label, pixels, size, _), below)| mipmapped(device, queue, label, pixels, size, below).create_view(&Default::default()));
        let views = textures.by_ref().take(self.books.len()).collect();
        let layout = self.books.iter().map(|b| (b.name.clone(), b.grid, b.sequences.clone())).collect();
        let grenades = self
            .grenades
            .iter()
            .map(|g| GpuGrenade {
                name: g.name.clone(),
                parts: g
                    .parts
                    .iter()
                    .map(|p| {
                        let vertices: Vec<ModelVertex> = (0..p.positions.len()).map(|i| ModelVertex { position: p.positions[i], normal: p.normals[i], uv: p.uvs[i] }).collect();
                        let vertex = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(&g.name), contents: bytemuck::cast_slice(&vertices), usage: wgpu::BufferUsages::VERTEX });
                        let index = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(&g.name), contents: bytemuck::cast_slice(&p.indices), usage: wgpu::BufferUsages::INDEX });
                        (vertex, index, p.indices.len() as u32, textures.next().expect("a part's texture"))
                    })
                    .collect(),
            })
            .collect();
        GpuBooks { views, layout, grenades }
    }
}

/// A texture to make with its mips: its label, its first level's texels (RGBA8), its size, whether its edges wrap.
type Source<'a> = (&'a str, &'a [u8], (u32, u32), bool);

/// A texture of `pixels` (RGBA8) with every mip level, `below` its first ([`mips_below`]).
fn mipmapped(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, pixels: &[u8], (width, height): (u32, u32), below: &[Vec<u8>]) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: below.len() as u32 + 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let (mut w, mut h) = (width, height);
    for (mip, level) in std::iter::once(pixels).chain(below.iter().map(Vec::as_slice)).enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: mip as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            level,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
    }
    texture
}

/// The mip levels below `pixels` (RGBA8, `width` × `height`) down to 1×1, each box-filtered from the one above: a texel
/// is the rounded mean of the four over it, an odd side's last one wrapped round (`repeat`) or clamped. Row by row over
/// slices, so the compiler keeps the bounds checks out of the inner loop.
fn mips_below(pixels: &[u8], (width, height): (u32, u32), repeat: bool) -> Vec<Vec<u8>> {
    let levels = 32 - width.max(height).leading_zeros();
    let mut below: Vec<Vec<u8>> = Vec::with_capacity(levels.saturating_sub(1) as usize);
    let (mut w, mut h) = (width as usize, height as usize);
    for _ in 1..levels {
        let level = below.last().map_or(pixels, Vec::as_slice);
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let edge = |v: usize, n: usize| if repeat { v % n } else { v.min(n - 1) };
        let mut next = vec![0u8; nw * nh * 4];
        for (y, row) in next.chunks_exact_mut(nw * 4).enumerate() {
            let line = |yy: usize| &level[yy * w * 4..(yy + 1) * w * 4];
            let (top, bottom) = (line(edge(2 * y, h)), line(edge(2 * y + 1, h)));
            for (x, texel) in row.chunks_exact_mut(4).enumerate() {
                let (left, right) = (edge(2 * x, w) * 4, edge(2 * x + 1, w) * 4);
                for (c, out) in texel.iter_mut().enumerate() {
                    let sum = u32::from(top[left + c]) + u32::from(top[right + c]) + u32::from(bottom[left + c]) + u32::from(bottom[right + c]);
                    *out = ((sum + 2) / 4) as u8;
                }
            }
        }
        below.push(next);
        (w, h) = (nw, nh);
    }
    below
}

/// The arcs on the GPU: the opaque marks, then the tubes, then their faint copies over everything.
struct Arcs {
    meshes: wgpu::Buffer,
    opaque: std::ops::Range<u32>,
    tube: std::ops::Range<u32>,
    overlay: std::ops::Range<u32>,
}

impl Meshes {
}

/// A flight drawn as a tube with its marks (release, bounces, rest), in its grenade's colour.
#[derive(Debug, Clone, PartialEq)]
pub struct Arc {
    pub points: Vec<DVec3>,
    pub marks: Vec<(DVec3, f64)>,
    pub color: [f64; 3],
    /// Drawn thicker and brighter (the selected throw, the throw being aimed).
    pub strong: bool,
}

/// One player drawn as a 3D tactical figure (no `nades-control` dependency).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TacticalPlayer {
    /// Feet position in Hammer units (z up).
    pub feet: DVec3,
    /// Eye height above `feet` (e.g. 64.0 standing, 46.0 crouched).
    pub eye_height: f64,
    /// CS2 look pitch in degrees (positive looking down).
    pub pitch: f64,
    /// CS2 look yaw in degrees (0 = +x, 90 = +y).
    pub yaw: f64,
    /// `true` for CT (crisp blue), `false` for T (warm gold).
    pub is_ct: bool,
    /// `true` draws the 3D standing/crouched figure; `false` draws a subtle ground cross at `feet`.
    pub alive: bool,
    /// Remaining blind seconds (`0..=5`; `> 0.1` draws a pulsing white-yellow halo crown above head).
    pub flashed: f32,
    /// When `true`, emits a faint X-ray silhouette visible through walls and thick smoke walls.
    pub xray: bool,
}

/// The C4 bomb drawn in 3D tactical mode (planted or dropped).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TacticalBomb {
    /// World position in Hammer units (z up).
    pub pos: DVec3,
    /// `true` when planted (larger pulsing ground ring + bright beacon).
    pub planted: bool,
    /// `true` when dropped on the ground (compact pulsing beacon).
    pub dropped: bool,
    /// Animation phase in `0..1` driving the beacon pulse.
    pub pulse: f32,
}

/// One sample along a dynamic grenade flight trail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrailSample {
    /// World position in Hammer units (z up).
    pub pos: DVec3,
    /// Tube radius in Hammer units at this sample (`0.0` at full age).
    pub radius: f32,
    /// Opacity factor in `0.0..=1.0` at this sample (`0.0` at full age).
    pub alpha: f32,
}

/// A time-windowed fading 3D comet trail behind an active grenade.
#[derive(Debug, Clone, PartialEq)]
pub struct FlightTrail {
    /// Ordered samples from oldest tail (`samples[0]`) to newest head (`samples[len - 1]`).
    pub samples: Vec<TrailSample>,
    /// Linear base RGB color (e.g. from `nade_color`).
    pub color: [f64; 3],
    /// Optional throwing side (`Some(true)` = CT cool tint, `Some(false)` = T warm tint, `None` = neutral).
    pub is_ct: Option<bool>,
}

/// A recently detonated flashbang kept visible for `hold_seconds` in tactical stills/videos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TacticalFlash {
    /// Detonation position in Hammer units (z up).
    pub pos: DVec3,
    /// Seconds elapsed since detonation (`0.0..hold_seconds`).
    pub age: f32,
    /// Total hold duration in seconds over which the star and shock-ring fade out.
    pub hold_seconds: f32,
    /// Optional throwing side (`Some(true)` = CT blue tint, `Some(false)` = T gold tint, `None` = neutral).
    pub is_ct: Option<bool>,
}

/// A short-lived translucent 3D bullet tracer line (no `nades-control` dependency).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TacticalTracer {
    /// Muzzle / eye origin in Hammer units (z up).
    pub origin: DVec3,
    /// Impact / ray endpoint in Hammer units (z up).
    pub target: DVec3,
    /// `true` for CT (crisp cyan-blue), `false` for T (warm amber-gold).
    pub is_ct: bool,
    /// Seconds elapsed since the shot was fired (`0.0..lifetime`).
    pub age: f32,
    /// Total tracer lifetime in seconds (~0.12–0.16 s).
    pub lifetime: f32,
    /// `true` for sniper rifles (AWP/Scout/auto-sniper) for a thicker, brighter streak.
    pub heavy: bool,
    /// Emit a subtle X-ray copy when occluded behind walls or smoke.
    pub xray: bool,
}

/// A brief fading X marker on the floor where a player fell (no `nades-control` dependency).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TacticalDeathMarker {
    /// Feet position in Hammer units (z up).
    pub pos: DVec3,
    /// `true` for CT (crisp blue), `false` for T (warm amber-gold).
    pub is_ct: bool,
    /// Seconds elapsed since death (`0.0..hold_seconds`).
    pub age: f32,
    /// Total hold duration in seconds (~4.0 s).
    pub hold_seconds: f32,
    /// Emit a subtle X-ray copy when occluded behind walls or smoke.
    pub xray: bool,
}

/// A lightweight 3D teaching annotation drawn through the tactical mesh path (no `nades-control` dependency).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TacticalAnnotation {
    /// A 3D tube segment from `from` to `to`, optionally tipped with a cone arrowhead.
    Line {
        from: DVec3,
        to: DVec3,
        arrow_head: bool,
        color: [u8; 3],
        /// When `true`, also emits a translucent X-ray copy visible through walls and smoke.
        xray: bool,
    },
    /// A horizontal ground ring centered at `center` with `radius` Hammer units.
    Ring {
        center: DVec3,
        radius: f32,
        color: [u8; 3],
        /// When `true`, also emits a translucent X-ray copy visible through walls and smoke.
        xray: bool,
    },
}

/// Pipelines, layouts, samplers and static textures shared across every resident map's [`ThrowLayer`].
pub struct SharedThrow {
    group_layout: wgpu::BindGroupLayout,
    depth_layout: wgpu::BindGroupLayout,
    model_layout: wgpu::BindGroupLayout,
    vm_layout: wgpu::BindGroupLayout,
    mesh_opaque: wgpu::RenderPipeline,
    flash_opaque: wgpu::RenderPipeline,
    flash_outline: wgpu::RenderPipeline,
    mesh_tube: wgpu::RenderPipeline,
    mesh_overlay: wgpu::RenderPipeline,
    mesh_depth_tested: wgpu::RenderPipeline,
    mesh_xray: wgpu::RenderPipeline,
    glow: wgpu::RenderPipeline,
    sprite: wgpu::RenderPipeline,
    patch: wgpu::RenderPipeline,
    model: wgpu::RenderPipeline,
    view_model: wgpu::RenderPipeline,
    noise: wgpu::TextureView,
    palette: wgpu::TextureView,
    blank: wgpu::TextureView,
    zero_smoke_depth: wgpu::TextureView,
    repeated: wgpu::Sampler,
    clamped: wgpu::Sampler,
}

impl SharedThrow {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, msaa_samples: u32) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("throw"), source: wgpu::ShaderSource::Wgsl(include_str!("throw.wgsl").into()) });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let sampler = |binding| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None };
        let group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("throw"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: NonZeroU64::new(std::mem::size_of::<FrameUniform>() as u64) },
                    count: None,
                },
                texture(1),
                texture(2),
                texture(3),
                texture(4),
                texture(5),
                sampler(6),
                sampler(7),
            ],
        });
        let depth_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("throw depth"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("throw"), bind_group_layouts: &[Some(&group_layout)], immediate_size: 0 });
        let depth_reading = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("throw effects"), bind_group_layouts: &[Some(&group_layout), Some(&depth_layout)], immediate_size: 0 });
        let alpha = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add };
        let over = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha };
        let add = wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add }, alpha };
        let premultiplied = wgpu::BlendState { color: alpha, alpha };
        let mesh_buffers = [Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32x2],
        })];
        let flash_buffers = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32x2],
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<FlashInstance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![4 => Float32x4],
            }),
        ];
        let glow_buffers = [Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<GlowInstance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4] })];
        let sprite_buffers = [Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<SpriteInstance>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4],
        })];
        let patch_buffers = [Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<PatchInstance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4] })];
        let pipeline = |label: &str, layout: &wgpu::PipelineLayout, vertex: &str, fragment: &str, buffers: &[Option<wgpu::VertexBufferLayout>], blend: Option<wgpu::BlendState>, depth: Option<(bool, wgpu::CompareFunction)>, cull: Option<wgpu::Face>, samples: u32| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some(vertex), compilation_options: Default::default(), buffers },
                primitive: wgpu::PrimitiveState { cull_mode: cull, ..Default::default() },
                depth_stencil: depth.map(|(write, compare)| wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(write),
                    depth_compare: Some(compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: samples, mask: !0, alpha_to_coverage_enabled: false },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(fragment), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format: HDR_FORMAT, blend, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None,
                cache: None,
            })
        };
        use wgpu::CompareFunction::{Always, GreaterEqual};
        let model_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("grenade model"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let vm_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view model joints"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: NonZeroU64::new(std::mem::size_of::<VmParams>() as u64) },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: NonZeroU64::new(64) },
                    count: None,
                },
            ],
        });
        let model_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("grenade models"), bind_group_layouts: &[Some(&group_layout), Some(&model_layout)], immediate_size: 0 });
        let vm_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("view model"), bind_group_layouts: &[Some(&group_layout), Some(&model_layout), Some(&vm_layout)], immediate_size: 0 });
        let model_buffers = [
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<ModelVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2] }),
            Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<ModelInstance>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &wgpu::vertex_attr_array![3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4] }),
        ];
        let vm_buffers = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<SkinnedVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Uint32x4, 4 => Float32x4],
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<u32>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![5 => Uint32],
            }),
        ];
        let model = pipeline("grenade models", &model_pipeline_layout, "model_vertex", "model", &model_buffers, None, Some((true, GreaterEqual)), None, msaa_samples);
        let view_model = pipeline("view model", &vm_pipeline_layout, "viewmodel_vertex", "model", &vm_buffers, None, Some((true, GreaterEqual)), None, msaa_samples);
        let mesh_opaque = pipeline("throw meshes", &layout, "mesh_vertex", "mesh", &mesh_buffers, None, Some((true, GreaterEqual)), Some(wgpu::Face::Back), msaa_samples);
        let flash_opaque = pipeline("flash star", &layout, "flash_vertex", "mesh", &flash_buffers, None, Some((true, GreaterEqual)), Some(wgpu::Face::Back), msaa_samples);
        let flash_outline = pipeline("flash outline", &layout, "flash_vertex", "mesh", &flash_buffers, None, Some((true, GreaterEqual)), Some(wgpu::Face::Front), msaa_samples);
        let mesh_tube = pipeline("throw tube", &layout, "mesh_vertex", "mesh", &mesh_buffers, Some(over), Some((false, GreaterEqual)), Some(wgpu::Face::Back), msaa_samples);
        let mesh_overlay = pipeline("throw overlay", &layout, "mesh_vertex", "mesh", &mesh_buffers, Some(over), Some((false, Always)), Some(wgpu::Face::Back), msaa_samples);
        let mesh_depth_tested = pipeline("tactical translucent", &depth_reading, "mesh_vertex", "mesh_depth_tested", &mesh_buffers, Some(over), None, Some(wgpu::Face::Back), 1);
        let mesh_xray = pipeline("tactical xray", &depth_reading, "mesh_vertex", "mesh_xray", &mesh_buffers, Some(over), None, Some(wgpu::Face::Back), 1);
        let glow = pipeline("throw glow", &layout, "glow_vertex", "glow", &glow_buffers, Some(add), Some((false, GreaterEqual)), None, msaa_samples);
        let sprite = pipeline("fire sprites", &depth_reading, "sprite_vertex", "sprite", &sprite_buffers, Some(premultiplied), None, None, 1);
        let patch = pipeline("fire ground", &depth_reading, "patch_vertex", "fire_patch", &patch_buffers, Some(premultiplied), None, None, 1);
        let noise = fire::fire_noise();
        let noise = mipmapped(device, queue, "fire noise", &noise, (128, 128), &mips_below(&noise, (128, 128), true)).create_view(&Default::default());
        let palette = texture_2d(device, queue, "fire palette", &fire::palette(), (fire::PALETTE_WIDTH as u32, 6));
        let blank = texture_2d(device, queue, "no flipbook", &[0; 4], (1, 1));
        let zero_smoke_depth = device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("no smoke depth"),
                    size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: SMOKE_DEPTH_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[0u8; 2],
            )
            .create_view(&Default::default());
        let repeated = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("throw repeat"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let clamped = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("throw clamp"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, mipmap_filter: wgpu::MipmapFilterMode::Linear, ..Default::default() });
        Self { group_layout, depth_layout, model_layout, vm_layout, mesh_opaque, flash_opaque, flash_outline, mesh_tube, mesh_overlay, mesh_depth_tested, mesh_xray, glow, sprite, patch, model, view_model, noise, palette, blank, zero_smoke_depth, repeated, clamped }
    }
}

/// The throws' pipelines, their textures, and what the scene puts on the GPU.
pub struct ThrowLayer {
    shared: Shared<SharedThrow>,
    frame: wgpu::Buffer,
    group: wgpu::BindGroup,
    /// The flipbooks on the GPU, their names and grids, once loaded.
    books: Option<GpuBooks>,
    /// Each grenade's parts on the GPU, and this moment's instances.
    models: Vec<(String, Vec<ModelPart>)>,
    model_instances: Option<(wgpu::Buffer, u32)>,
    /// Each model's range of this moment's instances.
    model_ranges: Vec<(usize, std::ops::Range<u32>)>,
    arcs: Option<Arcs>,
    /// What a player holds, from their eye: static bind-pose vertices uploaded once per part, GPU-skinned from `vm_joints`.
    view_models: Option<Shared<nades_pack::viewmodel::ViewModels>>,
    held: Option<crate::viewmodel::Pose>,
    held_parts: std::collections::HashMap<(u32, u32), ModelPart>,
    /// `(part_key, instance_index)` into `held_bases` for each drawn part this moment.
    held_drawn: Vec<((u32, u32), u32)>,
    vm_params: wgpu::Buffer,
    vm_joints: wgpu::Buffer,
    vm_group: wgpu::BindGroup,
    held_bases: Option<(wgpu::Buffer, u32)>,
    /// Static unit-radius flash star + outline, built lazily on first flash burst, drawn instanced.
    flash_meshes: Option<FlashMeshes>,
    flashes: Option<(wgpu::Buffer, u32)>,
    /// What moves, rewritten for each moment: stand-in grenade capsules, bursts, sprites, patches.
    moving: Option<(wgpu::Buffer, u32)>,
    glows: Option<(wgpu::Buffer, u32)>,
    sprites: Option<(wgpu::Buffer, u32)>,
    patches: Option<(wgpu::Buffer, u32)>,
    /// Towards the map's sun (Hammer units' axes), which lights the grenades in flight.
    pub toward_sun: Vec3,
    /// The incendiaries: their own frame values and flipbooks, beside the molotovs the main group binds.
    second: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    second_sprites: Option<(wgpu::Buffer, u32)>,
    /// Dynamic per-frame fading 3D grenade flight trails (depth-tested against map and smoke).
    trails: Option<(wgpu::Buffer, u32)>,
    /// Tactical game-state geometry (players, flashed crowns, dead crosses, bomb beacon, lingering flash markers),
    /// kept separate from `set_moment`'s buffers so either can be updated independently.
    tactical_opaque: Option<(wgpu::Buffer, u32)>,
    tactical_translucent: Option<(wgpu::Buffer, u32)>,
    tactical_xray: Option<(wgpu::Buffer, u32)>,
    tactical_glows: Option<(wgpu::Buffer, u32)>,
    tactical_flashes: Option<(wgpu::Buffer, u32)>,
}

/// The throw's draws read the scene's depth through this, one per frame size.
pub struct ThrowTargets {
    depth: wgpu::BindGroup,
}

fn texture_2d(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, pixels: &[u8], (width, height): (u32, u32)) -> wgpu::TextureView {
    device
        .create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            pixels,
        )
        .create_view(&Default::default())
}

impl ThrowLayer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, msaa_samples: u32) -> Self {
        Self::with_shared(device, Shared::new(SharedThrow::new(device, queue, msaa_samples)))
    }

    pub fn with_shared(device: &wgpu::Device, shared: Shared<SharedThrow>) -> Self {
        let frame = device.create_buffer(&wgpu::BufferDescriptor { label: Some("throw frame"), size: std::mem::size_of::<FrameUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let group = Self::bind(device, &shared.group_layout, &frame, &shared.noise, &shared.palette, [&shared.blank, &shared.blank, &shared.blank], &shared.repeated, &shared.clamped);
        let vm_params = device.create_buffer(&wgpu::BufferDescriptor { label: Some("view model params"), size: std::mem::size_of::<VmParams>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let vm_joints = device.create_buffer(&wgpu::BufferDescriptor { label: Some("view model joints"), size: 256 * 64, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let vm_group = Self::bind_vm(device, &shared.vm_layout, &vm_params, &vm_joints);
        Self {
            shared,
            frame,
            group,
            books: None,
            models: Vec::new(),
            model_instances: None,
            model_ranges: Vec::new(),
            arcs: None,
            view_models: None,
            held: None,
            held_parts: std::collections::HashMap::new(),
            held_drawn: Vec::new(),
            vm_params,
            vm_joints,
            vm_group,
            held_bases: None,
            flash_meshes: None,
            flashes: None,
            moving: None,
            glows: None,
            sprites: None,
            patches: None,
            toward_sun: Vec3::Z,
            second: None,
            second_sprites: None,
            trails: None,
            tactical_opaque: None,
            tactical_translucent: None,
            tactical_xray: None,
            tactical_glows: None,
            tactical_flashes: None,
        }
    }

    pub fn shared(&self) -> Shared<SharedThrow> {
        self.shared.clone()
    }

    fn bind_vm(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, params: &wgpu::Buffer, joints: &wgpu::Buffer) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view model joints"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: joints.as_entire_binding() },
            ],
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, frame: &wgpu::Buffer, noise: &wgpu::TextureView, palette: &wgpu::TextureView, books: [&wgpu::TextureView; 3], repeated: &wgpu::Sampler, clamped: &wgpu::Sampler) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("throw"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: frame.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(noise) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(palette) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(books[0]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(books[1]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(books[2]) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(repeated) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::Sampler(clamped) },
            ],
        })
    }

    /// The per-size bind group: the scene's depth (plus a 1×1 zero smoke depth placeholder), for when no smoke ran.
    pub fn targets(&self, device: &wgpu::Device, depth: &wgpu::TextureView) -> ThrowTargets {
        self.targets_with_smoke(device, depth, &self.shared.zero_smoke_depth)
    }

    /// The per-size bind group combining `depth` and `smoke_depth` for post-smoke fire and tactical X-ray passes.
    pub fn targets_with_smoke(&self, device: &wgpu::Device, depth: &wgpu::TextureView, smoke_depth: &wgpu::TextureView) -> ThrowTargets {
        ThrowTargets {
            depth: device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("throw depth"),
                layout: &self.shared.depth_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(smoke_depth) },
                ],
            }),
        }
    }

    /// Plays the fire's flipbooks (on the GPU already, [`Flipbooks::upload`]) in the fires shown from now on.
    pub fn set_flipbooks(&mut self, device: &wgpu::Device, books: &GpuBooks) {
        self.books = Some(books.clone());
        self.models = books
            .grenades
            .iter()
            .map(|g| {
                let parts = g
                    .parts
                    .iter()
                    .map(|(vertex, index, count, texture)| {
                        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some(&g.name),
                            layout: &self.shared.model_layout,
                            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(texture) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.shared.repeated) }],
                        });
                        (vertex.clone(), index.clone(), *count, group)
                    })
                    .collect();
                (g.name.clone(), parts)
            })
            .collect();
        self.rebind(device);
    }

    fn sequences_of(books: Option<&GpuBooks>, kind: FireKind) -> Option<[Sequences; 3]> {
        let layout = &books?.layout;
        let names = fire::books(kind);
        let find = |name: &str| layout.iter().find(|(n, _, _)| n == name).map(|(_, _, s)| s.clone());
        Some([find(names[0])?, find(names[1])?, find(names[2])?])
    }

    /// Binds the molotov's three flipbooks (or the blank one) in the main group, the incendiary's in the second.
    fn rebind(&mut self, device: &wgpu::Device) {
        self.group = self.group_for(device, &self.frame, FireKind::Molotov);
        // the incendiaries' group follows the books too
        if let Some((frame, _)) = self.second.take() {
            let group = self.group_for(device, &frame, FireKind::Incendiary);
            self.second = Some((frame, group));
        }
    }

    /// A group over `frame` binding `kind`'s three flipbooks (or the blank one).
    fn group_for(&self, device: &wgpu::Device, frame: &wgpu::Buffer, kind: FireKind) -> wgpu::BindGroup {
        let blank;
        let views: [&wgpu::TextureView; 3] = match &self.books {
            Some(GpuBooks { views, layout, .. }) => {
                let names = fire::books(kind);
                let pick = |k: usize| layout.iter().position(|(n, _, _)| n == names[k]).map_or(&views[0], |i| &views[i]);
                [pick(0), pick(1), pick(2)]
            }
            None => {
                blank = self.shared.palette.clone();
                [&blank, &blank, &blank]
            }
        };
        Self::bind(device, &self.shared.group_layout, frame, &self.shared.noise, &self.shared.palette, views, &self.shared.repeated, &self.shared.clamped)
    }

    /// Builds the arcs' tubes and marks, with a faint copy of each tube drawn where walls hide it so the arc still reads.
    pub fn set_arcs(&mut self, device: &wgpu::Device, arcs: &[Arc]) {
        let mut opaque = Meshes::default();
        let mut tube = Meshes::default();
        let mut overlay = Meshes::default();
        for arc in arcs.iter().filter(|a| a.points.len() > 1) {
            let color = arc.color;
            let (radius, alpha, ghost) = if arc.strong { (1.6, 0.9, 0.22) } else { (1.0, 0.55, 0.1) };
            let curve = catmull_rom(&arc.points, (arc.points.len() * 6).min(600));
            tube.tube(&curve, radius, 8, rgba(color, alpha), [0.0, 1.0]);
            overlay.tube(&curve, radius, 8, rgba(color, ghost), [0.0, 1.0]);
            for (at, size) in &arc.marks {
                opaque.sphere(v3(*at), 4.0 * *size as f32 * radius / 1.6, rgba(color, 1.0), [0.0, 0.0]);
            }
        }
        let opaque_count = opaque.vertices.len() as u32;
        let tube_count = tube.vertices.len() as u32;
        let overlay_count = overlay.vertices.len() as u32;
        let all: Vec<Vertex> = opaque.vertices.into_iter().chain(tube.vertices).chain(overlay.vertices).collect();
        self.arcs = (!all.is_empty()).then(|| Arcs {
            meshes: device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("arcs"), contents: bytemuck::cast_slice(&all), usage: wgpu::BufferUsages::VERTEX }),
            opaque: 0..opaque_count,
            tube: opaque_count..opaque_count + tube_count,
            overlay: opaque_count + tube_count..opaque_count + tube_count + overlay_count,
        });
    }

    /// The game's view models (the shared view-model pack), which [`ThrowLayer::set_held`]'s poses are drawn with.
    pub fn set_view_models(&mut self, models: std::sync::Arc<nades_pack::viewmodel::ViewModels>) {
        self.view_models = Some(models);
    }

    pub fn has_view_models(&self) -> bool {
        self.view_models.is_some()
    }

    /// What the next moments draw in the hands of the player whose eye the view is; nothing with `None`.
    pub fn set_held(&mut self, pose: Option<crate::viewmodel::Pose>) {
        self.held = pose;
    }

    /// This moment's view model: computes only the joint matrix palettes on CPU (~8 KiB) and uploads them once per
    /// frame while each part's static bind-pose vertices stay resident on the GPU.
    fn hold(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, view: &View) {
        self.held_drawn.clear();
        let (Some(models), Some(pose)) = (self.view_models.clone(), self.held.as_ref()) else { return };
        // the eye's space (x right, y up, z back) in Hammer units, and the view model's in it (x ahead, y left, z up)
        let from_eye = (Mat4::from_scale(Vec3::splat(1.0 / INCH)) * view.view() * source_to_scene()).inverse();
        let wide = crate::viewmodel::widening(view.fov_y, pose.fov);
        let posed = crate::viewmodel::pose_matrices(&models, pose);
        if posed.is_empty() {
            return;
        }
        let mut all_joints: Vec<[[f32; 4]; 4]> = Vec::new();
        let mut bases: Vec<u32> = Vec::with_capacity(posed.len());
        let layout = &self.shared.model_layout;
        let sampler = &self.shared.repeated;
        for model in posed {
            let base = all_joints.len() as u32;
            let inst = bases.len() as u32;
            bases.push(base);
            all_joints.extend(model.joints.iter().map(Mat4::to_cols_array_2d));
            for (p, part) in model.parts.iter().enumerate() {
                let key = (model.model_key, p as u32);
                self.held_parts.entry(key).or_insert_with(|| {
                    let vertices: Vec<SkinnedVertex> = (0..part.positions.len())
                        .map(|v| SkinnedVertex {
                            position: part.positions[v],
                            normal: part.normals[v],
                            uv: part.uvs[v],
                            bones: part.bones[v].map(u32::from),
                            weights: part.weights[v],
                        })
                        .collect();
                    let vertex = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("view model"), contents: bytemuck::cast_slice(&vertices), usage: wgpu::BufferUsages::VERTEX });
                    let index = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("view model"), contents: bytemuck::cast_slice(&part.indices), usage: wgpu::BufferUsages::INDEX });
                    let size = (part.width, part.height);
                    let texture = mipmapped(device, queue, "view model", &part.rgba, size, &mips_below(&part.rgba, size, true)).create_view(&Default::default());
                    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("view model"),
                        layout,
                        entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&texture) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) }],
                    });
                    (vertex, index, part.indices.len() as u32, group)
                });
                self.held_drawn.push((key, inst));
            }
        }
        let params = VmParams { from_eye: from_eye.to_cols_array_2d(), wide: [wide, 0.0, 0.0, 0.0] };
        queue.write_buffer(&self.vm_params, 0, bytemuck::bytes_of(&params));
        let joint_bytes: &[u8] = bytemuck::cast_slice(&all_joints);
        if joint_bytes.len() as u64 > self.vm_joints.size() {
            self.vm_joints = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("view model joints"),
                size: (joint_bytes.len() as u64).next_power_of_two(),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.vm_group = Self::bind_vm(device, &self.shared.vm_layout, &self.vm_params, &self.vm_joints);
        }
        if !joint_bytes.is_empty() {
            queue.write_buffer(&self.vm_joints, 0, joint_bytes);
        }
        self.held_bases = upload(device, queue, self.held_bases.take(), "view model bases", &bases);
    }

    /// The frame's values for the throw's shaders, the fire's flipbooks being `kind`'s.
    fn uniform(&self, t: f64, view: &View, size: (u32, u32), kind: Option<FireKind>) -> FrameUniform {
        let toward_sun = self.toward_sun;
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let s2s = source_to_scene();
        // the camera in Hammer units: the scene's view, scaled back to inches
        let view_h = Mat4::from_scale(Vec3::splat(1.0 / INCH)) * view.view() * s2s;
        let projection_h = view.projection(aspect) * Mat4::from_scale(Vec3::splat(INCH));
        let eye = to_source_dir(view.eye) / INCH;
        let books = self.books.as_ref().map(|b| b.layout.as_slice());
        let grid = |k: usize| -> (f32, f32) {
            let (Some(layout), Some(kind)) = (books, kind) else { return (1.0, 1.0) };
            let name = fire::books(kind)[k];
            layout.iter().find(|(n, _, _)| n == name).map_or((1.0, 1.0), |(_, g, _)| (g.0 as f32, g.1 as f32))
        };
        let (g0, g1, g2) = (grid(0), grid(1), grid(2));
        FrameUniform {
            view_proj: (view.view_proj(aspect) * s2s).to_cols_array(),
            view: view_h.to_cols_array(),
            projection: projection_h.to_cols_array(),
            eye: [eye.x, eye.y, eye.z, t as f32],
            sun: [toward_sun.x, toward_sun.y, toward_sun.z, 0.9],
            screen: [size.0 as f32, size.1 as f32, view.near, view.far],
            flip: [if self.books.is_some() && kind.is_some() { 1.0 } else { 0.0 }, fire::Gradient::Film.row(), 0.0, 0.0],
            grid: [g0.0, g0.1, g1.0, g1.1],
            grid2: [g2.0, g2.1, 0.0, 0.0],
        }
    }

    /// A moment of the scene: each throw with its stage's own time (seconds after its detonation, negative before):
    /// the grenade while it flies, its burst, its fire.
    pub fn set_moment(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, moment: &[(&Stage, f64)], view: &View, size: (u32, u32)) {
        queue.write_buffer(&self.frame, 0, bytemuck::bytes_of(&self.uniform(0.0, view, size, Some(FireKind::Molotov))));
        let mut moving = Meshes::default();
        let mut flashes: Vec<FlashInstance> = Vec::new();
        self.hold(device, queue, view);
        let mut instances: Vec<(usize, ModelInstance)> = Vec::new();
        let mut glows = Vec::new();
        let (mut molotov, mut incendiary, mut patches) = (Vec::new(), Vec::new(), Vec::new());
        for (stage, t) in moment {
            let t = *t;
            if t < 0.0
                && let Some((at, spin)) = stage.flight.as_ref().and_then(|f| f.grenade_at(t))
            {
                let turn = Mat4::from_quat(glam::Quat::from_xyzw(spin.x as f32, spin.y as f32, spin.z as f32, spin.w as f32));
                // the game's own model where the effects pack has it, else a capsule its size in its colour
                match self.models.iter().position(|(name, _)| name == model_name(stage.grenade)) {
                    Some(k) => instances.push((k, ModelInstance { columns: (Mat4::from_translation(v3(at)) * turn).to_cols_array_2d() })),
                    None => moving.ellipsoid(v3(at), 1.7 * 1.3, 2.2 * 1.3, turn, rgba(nade_color(stage.grenade), 1.0), [1.0, 0.0]),
                }
            }
            if let Some(burst) = stage.burst {
                let on = burst.on(t) as f32;
                if on > 0.0 {
                    if burst.flash {
                        let growth = (t as f32 / 0.04).clamp(0.0, 1.0);
                        let radius = 65.0 * growth * on.sqrt();
                        flashes.push(FlashInstance { centre_radius: [burst.at.x as f32, burst.at.y as f32, burst.at.z as f32, radius] });
                    } else {
                        let swell = 105.0 + 70.0 * (t as f32 / 0.25).clamp(0.0, 1.0);
                        glows.push(GlowInstance { centre: [burst.at.x as f32, burst.at.y as f32, burst.at.z as f32, swell], color: [20.0, 7.5, 2.0, on.powi(3)] });
                    }
                }
                if !burst.flash && (0.0..fire::HE_BURST_SECONDS).contains(&t) {
                    let sequences = Self::sequences_of(self.books.as_ref(), FireKind::Molotov);
                    let sprites = fire::instances(FireKind::Molotov, &fire::he_burst_sprites(burst.at.to_array(), t), sequences.as_ref())
                        .into_iter()
                        .map(|i| SpriteInstance { pos: [i.pos[0], i.pos[1], i.pos[2], 0.0], shape: i.shape, look: i.look, colour: i.colour, tone: i.tone, book: i.book });
                    molotov.extend(sprites);
                }
            }
            if let Some(f) = &stage.fire {
                let sequences = Self::sequences_of(self.books.as_ref(), f.kind);
                let sprites = fire::instances(f.kind, &f.sprites_at(t), sequences.as_ref())
                    .into_iter()
                    .map(|i| SpriteInstance { pos: [i.pos[0], i.pos[1], i.pos[2], 0.0], shape: i.shape, look: i.look, colour: i.colour, tone: i.tone, book: i.book });
                if f.kind == FireKind::Incendiary { incendiary.extend(sprites) } else { molotov.extend(sprites) }
                patches.extend(f.patches_at(t).into_iter().map(|p| PatchInstance { pos: [p.pos[0] as f32, p.pos[1] as f32, p.pos[2] as f32, 0.0], normal: [p.normal[0] as f32, p.normal[1] as f32, p.normal[2] as f32, 0.0], data: [p.radius as f32, p.glow as f32, p.scorch as f32, p.seed as f32] }));
            }
        }
        if !flashes.is_empty() && self.flash_meshes.is_none() {
            self.flash_meshes = Some(build_flash_meshes(device));
        }
        self.flashes = upload(device, queue, self.flashes.take(), "flash instances", &flashes);
        self.moving = upload(device, queue, self.moving.take(), "grenades", &moving.vertices);
        instances.sort_by_key(|(k, _)| *k);
        self.model_ranges = Vec::new();
        for (i, (k, _)) in instances.iter().enumerate() {
            match self.model_ranges.last_mut() {
                Some((last, range)) if last == k => range.end = i as u32 + 1,
                _ => self.model_ranges.push((*k, i as u32..i as u32 + 1)),
            }
        }
        let instances: Vec<ModelInstance> = instances.into_iter().map(|(_, m)| m).collect();
        self.model_instances = upload(device, queue, self.model_instances.take(), "grenade models", &instances);
        self.glows = upload(device, queue, self.glows.take(), "bursts", &glows);
        self.sprites = upload(device, queue, self.sprites.take(), "fire sprites", &molotov);
        self.patches = upload(device, queue, self.patches.take(), "fire ground", &patches);
        if !incendiary.is_empty() && self.second.is_none() {
            let frame = device.create_buffer(&wgpu::BufferDescriptor { label: Some("throw frame (incendiary)"), size: std::mem::size_of::<FrameUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let group = self.group_for(device, &frame, FireKind::Incendiary);
            self.second = Some((frame, group));
        }
        if let Some((frame, _)) = &self.second {
            queue.write_buffer(frame, 0, bytemuck::bytes_of(&self.uniform(0.0, view, size, Some(FireKind::Incendiary))));
        }
        self.second_sprites = upload(device, queue, self.second_sprites.take(), "fire sprites (incendiary)", &incendiary);
    }

    /// Uploads time-windowed fading 3D grenade flight trails for the current frame.
    /// Passing an empty slice clears any previous trails with zero GPU allocations or draw overhead.
    pub fn set_trails(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, trails: &[FlightTrail]) {
        if trails.is_empty() {
            if let Some((_, n)) = &mut self.trails {
                *n = 0;
            }
            return;
        }
        let mut meshes = Meshes::default();
        build_trail_geometry(trails, &mut meshes);
        self.trails = upload(device, queue, self.trails.take(), "flight trails", &meshes.vertices);
    }

    /// Uploads 3D tactical game-state markers: alive/dead players (with facing cones, flashed crowns, and optional
    /// wall/smoke X-ray silhouettes), planted/dropped bomb beacon, lingering tactical flash stars + shock-rings,
    /// short-lived gunfire bullet tracers, brief fading floor death markers, and 3D teaching annotations
    /// (lines/arrows/rings, with optional X-ray).
    /// Passing empty slices and `None` clears all tactical draws with zero GPU allocations or draw overhead.
    #[allow(clippy::too_many_arguments)]
    pub fn set_tactical(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        players: &[TacticalPlayer],
        bomb: Option<TacticalBomb>,
        flashes: &[TacticalFlash],
        tracers: &[TacticalTracer],
        deaths: &[TacticalDeathMarker],
        annotations: &[TacticalAnnotation],
    ) {
        if players.is_empty() && bomb.is_none() && flashes.is_empty() && tracers.is_empty() && deaths.is_empty() && annotations.is_empty() {
            if let Some((_, n)) = &mut self.tactical_opaque {
                *n = 0;
            }
            if let Some((_, n)) = &mut self.tactical_translucent {
                *n = 0;
            }
            if let Some((_, n)) = &mut self.tactical_xray {
                *n = 0;
            }
            if let Some((_, n)) = &mut self.tactical_glows {
                *n = 0;
            }
            if let Some((_, n)) = &mut self.tactical_flashes {
                *n = 0;
            }
            return;
        }
        let mut opaque = Meshes::default();
        let mut translucent = Meshes::default();
        let mut xray = Meshes::default();
        let mut glows = Vec::new();
        let mut flash_instances = Vec::new();

        build_tactical_geometry(players, bomb, flashes, tracers, deaths, annotations, &mut opaque, &mut translucent, &mut xray, &mut glows, &mut flash_instances);

        if !flash_instances.is_empty() && self.flash_meshes.is_none() {
            self.flash_meshes = Some(build_flash_meshes(device));
        }
        self.tactical_opaque = upload(device, queue, self.tactical_opaque.take(), "tactical opaque", &opaque.vertices);
        self.tactical_translucent = upload(device, queue, self.tactical_translucent.take(), "tactical translucent", &translucent.vertices);
        self.tactical_xray = upload(device, queue, self.tactical_xray.take(), "tactical xray", &xray.vertices);
        self.tactical_glows = upload(device, queue, self.tactical_glows.take(), "tactical glows", &glows);
        self.tactical_flashes = upload(device, queue, self.tactical_flashes.take(), "tactical flashes", &flash_instances);
    }

    /// The draws in the map's pass, over its depth: the arcs' marks, the grenades, the tubes, the bursts, then the tubes'
    /// faint copies over everything.
    pub fn draw_scene(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(0, &self.group, &[]);
        if let Some(arcs) = &self.arcs
            && !arcs.opaque.is_empty()
        {
            pass.set_pipeline(&self.shared.mesh_opaque);
            pass.set_vertex_buffer(0, arcs.meshes.slice(..));
            pass.draw(arcs.opaque.clone(), 0..1);
        }
        // the grenades in flight: the game's models, and stand-ins where there are none
        if let Some((instances, _)) = self.model_instances.as_ref() {
            pass.set_pipeline(&self.shared.model);
            pass.set_vertex_buffer(1, instances.slice(..));
            for (k, range) in &self.model_ranges {
                for (vertex, index, count, group) in &self.models[*k].1 {
                    pass.set_bind_group(1, group, &[]);
                    pass.set_vertex_buffer(0, vertex.slice(..));
                    pass.set_index_buffer(index.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..*count, 0, range.clone());
                }
            }
        }
        // what the player whose eye this is holds (GPU-skinned)
        if !self.held_drawn.is_empty()
            && let Some((bases, _)) = self.held_bases.as_ref()
        {
            pass.set_pipeline(&self.shared.view_model);
            pass.set_bind_group(2, &self.vm_group, &[]);
            pass.set_vertex_buffer(1, bases.slice(..));
            for &(key, inst) in &self.held_drawn {
                if let Some((vertex, index, count, group)) = self.held_parts.get(&key) {
                    pass.set_bind_group(1, group, &[]);
                    pass.set_vertex_buffer(0, vertex.slice(..));
                    pass.set_index_buffer(index.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..*count, 0, inst..inst + 1);
                }
            }
        }
        if let (Some(meshes), Some((instances, count))) = (&self.flash_meshes, self.flashes.as_ref().filter(|(_, n)| *n > 0)) {
            pass.set_vertex_buffer(1, instances.slice(..));
            pass.set_pipeline(&self.shared.flash_outline);
            pass.set_vertex_buffer(0, meshes.outline.slice(..));
            pass.draw(0..meshes.count, 0..*count);
            pass.set_pipeline(&self.shared.flash_opaque);
            pass.set_vertex_buffer(0, meshes.star.slice(..));
            pass.draw(0..meshes.count, 0..*count);
        }
        if let (Some(meshes), Some((instances, count))) = (&self.flash_meshes, self.tactical_flashes.as_ref().filter(|(_, n)| *n > 0)) {
            pass.set_vertex_buffer(1, instances.slice(..));
            pass.set_pipeline(&self.shared.flash_outline);
            pass.set_vertex_buffer(0, meshes.outline.slice(..));
            pass.draw(0..meshes.count, 0..*count);
            pass.set_pipeline(&self.shared.flash_opaque);
            pass.set_vertex_buffer(0, meshes.star.slice(..));
            pass.draw(0..meshes.count, 0..*count);
        }
        if let Some((buffer, count)) = self.moving.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.mesh_opaque);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..*count, 0..1);
        }
        if let Some((buffer, count)) = self.tactical_opaque.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.mesh_opaque);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..*count, 0..1);
        }
        if let Some(arcs) = &self.arcs
            && !arcs.tube.is_empty()
        {
            pass.set_pipeline(&self.shared.mesh_tube);
            pass.set_vertex_buffer(0, arcs.meshes.slice(..));
            pass.draw(arcs.tube.clone(), 0..1);
        }
        if let Some((buffer, count)) = self.glows.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.glow);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..*count);
        }
        if let Some((buffer, count)) = self.tactical_glows.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.glow);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..*count);
        }
        if let Some(arcs) = &self.arcs
            && !arcs.overlay.is_empty()
        {
            pass.set_pipeline(&self.shared.mesh_overlay);
            pass.set_vertex_buffer(0, arcs.meshes.slice(..));
            pass.draw(arcs.overlay.clone(), 0..1);
        }
    }

    /// Whether `draw_scene` writes to the depth buffer this frame (arc marks, grenades, viewmodel, flash stars, or tactical players/bomb).
    pub fn writes_depth(&self) -> bool {
        self.arcs.as_ref().is_some_and(|a| !a.opaque.is_empty())
            || self.model_instances.as_ref().is_some_and(|(_, n)| *n > 0)
            || !self.held_drawn.is_empty()
            || self.flashes.as_ref().is_some_and(|(_, n)| *n > 0)
            || self.tactical_flashes.as_ref().is_some_and(|(_, n)| *n > 0)
            || self.moving.as_ref().is_some_and(|(_, n)| *n > 0)
            || self.tactical_opaque.as_ref().is_some_and(|(_, n)| *n > 0)
    }

    /// Whether the depth-reading effects pass (fire, flight trails, tactical rings, tactical X-ray) has anything to draw.
    pub fn has_effects(&self) -> bool {
        [&self.sprites, &self.patches, &self.second_sprites, &self.trails, &self.tactical_translucent, &self.tactical_xray]
            .iter()
            .any(|b| b.as_ref().is_some_and(|(_, n)| *n > 0))
    }

    /// The draws in the depth-reading effects pass (reading `max(scene_depth, smoke_depth)`): fire ground patches,
    /// fire & HE burst sprites, depth-tested tactical rings, and occluded tactical X-ray silhouettes.
    pub fn draw_effects(&self, pass: &mut wgpu::RenderPass<'_>, targets: &ThrowTargets) {
        pass.set_bind_group(0, &self.group, &[]);
        pass.set_bind_group(1, &targets.depth, &[]);
        if let Some((buffer, count)) = self.patches.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.patch);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..*count);
        }
        if let Some((buffer, count)) = self.sprites.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.sprite);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..*count);
        }
        // the incendiaries, with their own flipbooks
        let mut rebound = false;
        if let (Some((buffer, count)), Some((_, group))) = (self.second_sprites.as_ref().filter(|(_, n)| *n > 0), &self.second) {
            pass.set_bind_group(0, group, &[]);
            pass.set_pipeline(&self.shared.sprite);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..6, 0..*count);
            rebound = true;
        }
        let has_trails = self.trails.as_ref().is_some_and(|(_, n)| *n > 0);
        let has_trans = self.tactical_translucent.as_ref().is_some_and(|(_, n)| *n > 0);
        let has_xray = self.tactical_xray.as_ref().is_some_and(|(_, n)| *n > 0);
        if rebound && (has_trails || has_trans || has_xray) {
            pass.set_bind_group(0, &self.group, &[]);
        }
        if let Some((buffer, count)) = self.trails.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.mesh_depth_tested);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..*count, 0..1);
        }
        if let Some((buffer, count)) = self.tactical_translucent.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.mesh_depth_tested);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..*count, 0..1);
        }
        if let Some((buffer, count)) = self.tactical_xray.as_ref().filter(|(_, n)| *n > 0) {
            pass.set_pipeline(&self.shared.mesh_xray);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..*count, 0..1);
        }
    }
}

/// Populates tapered, high-contrast 3D comet trail meshes for active flying grenades.
/// Each trail draws a subtle dark contrast sheath followed by a luminous grenade-colored core so trails stay crisp
/// against both bright sky/sandstone walls and dark interiors.
fn build_trail_geometry(trails: &[FlightTrail], out: &mut Meshes) {
    const CT_TINT: [f32; 3] = [0.20, 0.60, 1.0];
    const T_TINT: [f32; 3] = [1.0, 0.70, 0.22];

    for trail in trails {
        if trail.samples.len() < 2 {
            continue;
        }
        let base = [trail.color[0] as f32, trail.color[1] as f32, trail.color[2] as f32];
        let chroma = base[0].max(base[1]).max(base[2]) - base[0].min(base[1]).min(base[2]);
        // Stronger team tint on low-chroma smoke/decoy trails; subtle tint on saturated flash/HE/fire trails.
        let tint_weight = if chroma < 0.25 { 0.24 } else { 0.06 };
        let tinted = match trail.is_ct {
            Some(true) => std::array::from_fn(|i| base[i] * (1.0 - tint_weight) + CT_TINT[i] * tint_weight),
            Some(false) => std::array::from_fn(|i| base[i] * (1.0 - tint_weight) + T_TINT[i] * tint_weight),
            None => base,
        };
        let sheath = [tinted[0] * 0.07, tinted[1] * 0.07, tinted[2] * 0.07];
        let core = [tinted[0] * 1.48, tinted[1] * 1.48, tinted[2] * 1.48];
        out.tapered_tube(&trail.samples, 8, sheath, 1.52, 0.64, [0.0, 0.0]);
        out.tapered_tube(&trail.samples, 8, core, 1.0, 0.96, [0.0, 0.0]);
    }
}

/// Populates 3D tactical meshes, glows, and flash instances from tactical players, bomb, recent flashes,
/// gunfire tracers, fading floor death markers, and 3D teaching annotations.
#[allow(clippy::too_many_arguments)]
fn build_tactical_geometry(
    players: &[TacticalPlayer],
    bomb: Option<TacticalBomb>,
    flashes: &[TacticalFlash],
    tracers: &[TacticalTracer],
    deaths: &[TacticalDeathMarker],
    annotations: &[TacticalAnnotation],
    opaque: &mut Meshes,
    translucent: &mut Meshes,
    xray: &mut Meshes,
    glows: &mut Vec<GlowInstance>,
    flash_instances: &mut Vec<FlashInstance>,
) {
    const T_SRGB: [f32; 3] = [0.95, 0.62, 0.14];
    const CT_SRGB: [f32; 3] = [0.22, 0.56, 0.96];
    const T_DEAD_SRGB: [f32; 3] = [0.42, 0.25, 0.08];
    const CT_DEAD_SRGB: [f32; 3] = [0.12, 0.26, 0.46];

    for p in players {
        let feet = v3(p.feet);
        if p.alive {
            let team = if p.is_ct { CT_SRGB } else { T_SRGB };
            let body_col = srgb(team, 1.0);
            let cone_srgb = [0.75 + 0.25 * team[0], 0.75 + 0.25 * team[1], 0.75 + 0.25 * team[2]];
            let cone_col = srgb(cone_srgb, 1.0);

            let eye_h = (p.eye_height as f32).clamp(24.0, 96.0);
            let eye = feet + Vec3::new(0.0, 0.0, eye_h);
            let z_lo = feet.z + 6.0;
            let z_hi = (feet.z + eye_h - 10.0).max(z_lo + 4.0);
            let torso_radius = 9.5;
            let torso_centre = Vec3::new(feet.x, feet.y, (z_lo + z_hi) * 0.5);
            let torso_length = (z_hi - z_lo - 2.0 * torso_radius).max(0.0);

            opaque.ellipsoid(torso_centre, torso_radius, torso_length, Mat4::IDENTITY, body_col, [1.0, 0.0]);
            opaque.sphere(eye, 7.5, body_col, [1.0, 0.0]);

            let (pitch_r, yaw_r) = ((p.pitch as f32).to_radians(), (p.yaw as f32).to_radians());
            let dir = Vec3::new(pitch_r.cos() * yaw_r.cos(), pitch_r.cos() * yaw_r.sin(), -pitch_r.sin()).normalize_or(Vec3::X);
            let cone_base = eye + dir * 6.0;
            let cone_tip = eye + dir * 50.0;
            opaque.cone(cone_base, cone_tip, 2.8, 10, cone_col, [0.0, 0.0]);

            if p.xray {
                let x_body = srgb(team, 0.26);
                let x_cone = srgb(cone_srgb, 0.30);
                xray.ellipsoid(torso_centre, torso_radius, torso_length, Mat4::IDENTITY, x_body, [1.0, 0.0]);
                xray.sphere(eye, 7.5, x_body, [1.0, 0.0]);
                xray.cone(cone_base, cone_tip, 2.8, 10, x_cone, [0.0, 0.0]);
            }

            if p.flashed > 0.1 {
                let strength = (p.flashed / 1.5).clamp(0.25, 1.0);
                let pulse = 0.78 + 0.22 * (p.flashed * 10.0).sin().abs();
                let halo_pos = eye + Vec3::new(0.0, 0.0, 14.0);
                let halo_tube = 1.4 + 0.5 * strength;
                let halo_col = [3.2 * pulse, 2.7 * pulse, 0.7 * pulse, 1.0];
                opaque.ring(halo_pos, Vec3::Z, 10.5, halo_tube, 20, 6, halo_col, [0.0, 0.0]);
                if p.xray {
                    let x_halo = [2.6 * pulse, 2.2 * pulse, 0.6 * pulse, 0.55 * strength];
                    xray.ring(halo_pos, Vec3::Z, 10.5, halo_tube, 20, 6, x_halo, [0.0, 0.0]);
                }
            }
        } else {
            let dead_col = srgb(if p.is_ct { CT_DEAD_SRGB } else { T_DEAD_SRGB }, 1.0);
            let at = feet + Vec3::new(0.0, 0.0, 1.5);
            opaque.flat_bar(at, Vec3::new(1.0, 1.0, 0.0), 22.0, 3.2, 1.2, dead_col, [1.0, 0.0]);
            opaque.flat_bar(at, Vec3::new(1.0, -1.0, 0.0), 22.0, 3.2, 1.2, dead_col, [1.0, 0.0]);
        }
    }

    if let Some(b) = bomb
        && (b.planted || b.dropped)
    {
        let pos = v3(b.pos);
        let phase = b.pulse.rem_euclid(1.0);
        let wave = (phase * std::f32::consts::TAU).sin() * 0.5 + 0.5;
        if b.planted {
            let beacon_pos = pos + Vec3::new(0.0, 0.0, 12.0);
            let core_col = [4.0 + 3.0 * wave, 0.45 + 0.35 * wave, 0.08, 1.0];
            opaque.diamond(beacon_pos, 8.5, 10.0, core_col, [0.0, 0.0]);
            xray.diamond(beacon_pos, 8.5, 10.0, [3.2 + 1.8 * wave, 0.4, 0.08, 0.48], [0.0, 0.0]);
            let ring_r = 14.0 + 28.0 * phase;
            let ring_alpha = (1.0 - phase).powf(1.2) * 0.85;
            if ring_alpha > 0.02 {
                translucent.ring(pos + Vec3::new(0.0, 0.0, 2.5), Vec3::Z, ring_r, 1.6, 28, 6, [4.5, 0.55, 0.10, ring_alpha], [0.0, 0.0]);
            }
            glows.push(GlowInstance {
                centre: [beacon_pos.x, beacon_pos.y, beacon_pos.z, 34.0 + 18.0 * wave],
                color: [10.0, 1.8, 0.3, 0.50 + 0.35 * wave],
            });
        } else {
            let beacon_pos = pos + Vec3::new(0.0, 0.0, 9.0);
            let core_col = [2.8 + 1.4 * wave, 0.75 + 0.35 * wave, 0.12, 1.0];
            opaque.diamond(beacon_pos, 6.0, 7.0, core_col, [0.0, 0.0]);
            xray.diamond(beacon_pos, 6.0, 7.0, [2.4, 0.65, 0.10, 0.36], [0.0, 0.0]);
            translucent.ring(pos + Vec3::new(0.0, 0.0, 2.0), Vec3::Z, 10.0 + 5.0 * wave, 1.2, 24, 6, [3.2, 0.85, 0.15, 0.65], [0.0, 0.0]);
            glows.push(GlowInstance {
                centre: [beacon_pos.x, beacon_pos.y, beacon_pos.z, 22.0 + 8.0 * wave],
                color: [6.5, 1.8, 0.3, 0.35 + 0.25 * wave],
            });
        }
    }

    for f in flashes {
        if f.hold_seconds <= 0.0 || f.age < 0.0 || f.age >= f.hold_seconds {
            continue;
        }
        let u = (f.age / f.hold_seconds).clamp(0.0, 1.0);
        let fade = (1.0 - u).powf(1.35);
        if fade <= 0.02 {
            continue;
        }
        let pos = v3(f.pos);
        let growth = (f.age / 0.05).clamp(0.0, 1.0);
        let star_r = 36.0 * growth * (0.28 + 0.72 * fade);
        if star_r > 1.0 {
            flash_instances.push(FlashInstance { centre_radius: [pos.x, pos.y, pos.z, star_r] });
        }
        let ring_srgb = match f.is_ct {
            Some(true) => [0.68, 0.86, 1.0],
            Some(false) => [1.0, 0.86, 0.56],
            None => [1.0, 0.94, 0.68],
        };
        let ring_lin = srgb(ring_srgb, 1.0);
        let ring_r = 18.0 + 72.0 * u.powf(0.65);
        let ring_tube = (2.2 * (0.45 + 0.55 * fade)).max(0.8);
        let ring_col = [ring_lin[0] * 2.2, ring_lin[1] * 2.2, ring_lin[2] * 2.2, 0.72 * fade];
        translucent.ring(pos, Vec3::Z, ring_r, ring_tube, 28, 6, ring_col, [0.0, 0.0]);
        let xray_ring_col = [ring_lin[0] * 1.8, ring_lin[1] * 1.8, ring_lin[2] * 1.8, 0.22 * fade];
        xray.ring(pos, Vec3::Z, ring_r, ring_tube, 24, 6, xray_ring_col, [0.0, 0.0]);
        glows.push(GlowInstance {
            centre: [pos.x, pos.y, pos.z, 48.0 * (0.5 + 0.5 * fade)],
            color: [8.0, 6.8, 3.2, 0.55 * fade * fade],
        });
    }
    for tr in tracers {
        if tr.lifetime <= 0.0 || tr.age < 0.0 || tr.age >= tr.lifetime {
            continue;
        }
        let orig = v3(tr.origin);
        let tgt = v3(tr.target);
        let delta = tgt - orig;
        let len = delta.length();
        if len < 4.0 {
            continue;
        }
        let u = (tr.age / tr.lifetime).clamp(0.0, 1.0);
        let fade = (1.0 - u).powf(1.15);
        if fade <= 0.02 {
            continue;
        }
        // Fast leading bullet tip + trailing streak sweeping forward across the ~140 ms lifetime.
        let head_frac = (u / 0.16).clamp(0.35, 1.0);
        let tail_frac = ((u - 0.14) / 0.86).clamp(0.0, 0.68);
        if head_frac <= tail_frac + 0.02 {
            continue;
        }
        let seg_start = orig + delta * tail_frac;
        let seg_end = orig + delta * head_frac;
        let (head_rgb, tail_rgb) = if tr.is_ct {
            ([1.8, 3.6, 5.8], [0.55, 1.45, 3.2])
        } else {
            ([5.5, 3.6, 0.85], [3.0, 1.4, 0.25])
        };
        let (tail_r, head_r) = if tr.heavy { (1.45, 2.65) } else { (1.0, 1.85) };
        let head_col = [head_rgb[0], head_rgb[1], head_rgb[2], 0.90 * fade];
        let tail_col = [tail_rgb[0], tail_rgb[1], tail_rgb[2], 0.18 * fade];
        translucent.beam(seg_start, seg_end, tail_r, head_r, 6, tail_col, head_col, [0.0, 0.0]);
        if tr.xray {
            let x_head = [head_rgb[0] * 0.7, head_rgb[1] * 0.7, head_rgb[2] * 0.7, 0.26 * fade];
            let x_tail = [tail_rgb[0] * 0.6, tail_rgb[1] * 0.6, tail_rgb[2] * 0.6, 0.06 * fade];
            xray.beam(seg_start, seg_end, tail_r * 0.9, head_r * 0.9, 6, x_tail, x_head, [0.0, 0.0]);
        }
        // Brief muzzle flash glow right after the shot is fired.
        if tr.age < 0.045 {
            let mf = (1.0 - tr.age / 0.045).clamp(0.0, 1.0);
            let glow_r = if tr.heavy { 28.0 } else { 19.0 };
            glows.push(GlowInstance {
                centre: [orig.x, orig.y, orig.z, glow_r * (0.6 + 0.4 * mf)],
                color: [head_rgb[0] * 1.4, head_rgb[1] * 1.4, head_rgb[2] * 1.2, 0.52 * mf],
            });
        }
    }

    for dm in deaths {
        if dm.hold_seconds <= 0.0 || dm.age < 0.0 || dm.age >= dm.hold_seconds {
            continue;
        }
        let u = (dm.age / dm.hold_seconds).clamp(0.0, 1.0);
        // Stay crisp for the first half of hold_seconds, then ease smoothly out.
        let fade = if u < 0.45 { 1.0 } else { ((1.0 - u) / 0.55).clamp(0.0, 1.0).powf(1.25) };
        if fade <= 0.02 {
            continue;
        }
        let base = v3(dm.pos) + Vec3::new(0.0, 0.0, 2.0);
        let team_lin = srgb(if dm.is_ct { CT_SRGB } else { T_SRGB }, 1.0);
        let dark_col = [0.025, 0.028, 0.035, 0.84 * fade];
        let x_col = [team_lin[0] * 1.55, team_lin[1] * 1.55, team_lin[2] * 1.55, 0.95 * fade];
        // Crisp dark outline backing + vibrant team-colored X on the floor.
        translucent.flat_bar(base, Vec3::new(1.0, 1.0, 0.0), 34.0, 6.8, 0.8, dark_col, [0.0, 0.0]);
        translucent.flat_bar(base, Vec3::new(1.0, -1.0, 0.0), 34.0, 6.8, 0.8, dark_col, [0.0, 0.0]);
        let top = base + Vec3::new(0.0, 0.0, 1.1);
        translucent.flat_bar(top, Vec3::new(1.0, 1.0, 0.0), 29.0, 3.8, 0.9, x_col, [0.0, 0.0]);
        translucent.flat_bar(top, Vec3::new(1.0, -1.0, 0.0), 29.0, 3.8, 0.9, x_col, [0.0, 0.0]);
        // Brief expanding ring right when a player drops to draw attention to the pick.
        if dm.age < 0.55 {
            let ru = (dm.age / 0.55).clamp(0.0, 1.0);
            let rf = (1.0 - ru).powf(1.3);
            let r_col = [team_lin[0] * 2.0, team_lin[1] * 2.0, team_lin[2] * 2.0, 0.72 * rf];
            translucent.ring(top, Vec3::Z, 12.0 + 24.0 * ru, 1.4, 24, 6, r_col, [0.0, 0.0]);
        }
        if dm.xray {
            let xr_col = [team_lin[0] * 1.35, team_lin[1] * 1.35, team_lin[2] * 1.35, 0.36 * fade];
            xray.flat_bar(top, Vec3::new(1.0, 1.0, 0.0), 29.0, 3.8, 0.9, xr_col, [0.0, 0.0]);
            xray.flat_bar(top, Vec3::new(1.0, -1.0, 0.0), 29.0, 3.8, 0.9, xr_col, [0.0, 0.0]);
        }
    }

    for ann in annotations {
        match *ann {
            TacticalAnnotation::Line { from, to, arrow_head, color, xray: use_xray } => {
                let (a, b) = (v3(from), v3(to));
                let delta = b - a;
                let len = delta.length();
                if len < 1e-2 {
                    continue;
                }
                let dir = delta / len;
                let lin = srgb([f32::from(color[0]) / 255.0, f32::from(color[1]) / 255.0, f32::from(color[2]) / 255.0], 1.0);
                let solid = [lin[0] * 1.25, lin[1] * 1.25, lin[2] * 1.25, 1.0];
                let xcol = [lin[0] * 1.35, lin[1] * 1.35, lin[2] * 1.35, 0.50];

                let emit = |mesh: &mut Meshes, col: [f32; 4]| {
                    if arrow_head {
                        let head_len = (len * 0.30).clamp(10.0, 28.0).min(len * 0.65);
                        let head_radius = (head_len * 0.30).clamp(4.2, 7.5);
                        let shaft_end = b - dir * (head_len * 0.85);
                        mesh.tube(&[a, shaft_end], 2.3, 10, col, [0.0, 0.0]);
                        mesh.cone(b - dir * head_len, b, head_radius, 12, col, [0.0, 0.0]);
                        mesh.sphere(a, 3.4, col, [0.0, 0.0]);
                    } else {
                        mesh.tube(&[a, b], 2.1, 10, col, [0.0, 0.0]);
                        mesh.sphere(a, 4.0, col, [0.0, 0.0]);
                        mesh.sphere(b, 4.0, col, [0.0, 0.0]);
                        let tick_axis = if dir.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
                        let tick = tick_axis * 8.0;
                        mesh.tube(&[a - tick, a + tick], 1.5, 8, col, [0.0, 0.0]);
                        mesh.tube(&[b - tick, b + tick], 1.5, 8, col, [0.0, 0.0]);
                    }
                };
                emit(opaque, solid);
                if use_xray {
                    emit(xray, xcol);
                }
            }
            TacticalAnnotation::Ring { center, radius, color, xray: use_xray } => {
                if !radius.is_finite() || radius < 1.0 {
                    continue;
                }
                let c = v3(center) + Vec3::new(0.0, 0.0, 3.0);
                let segments = ((radius * 0.35).round() as usize).clamp(28, 72);
                let tube_r = (radius * 0.025).clamp(2.2, 4.0);
                let lin = srgb([f32::from(color[0]) / 255.0, f32::from(color[1]) / 255.0, f32::from(color[2]) / 255.0], 1.0);
                let solid = [lin[0] * 1.25, lin[1] * 1.25, lin[2] * 1.25, 1.0];
                let xcol = [lin[0] * 1.35, lin[1] * 1.35, lin[2] * 1.35, 0.50];
                opaque.ring(c, Vec3::Z, radius, tube_r, segments, 8, solid, [0.0, 0.0]);
                if use_xray {
                    xray.ring(c, Vec3::Z, radius, tube_r, segments, 8, xcol, [0.0, 0.0]);
                }
            }
        }
    }
}

/// `items` in a vertex buffer, reusing `previous` when it is big enough; None when there are none.
fn upload<T: Pod>(device: &wgpu::Device, queue: &wgpu::Queue, previous: Option<(wgpu::Buffer, u32)>, label: &str, items: &[T]) -> Option<(wgpu::Buffer, u32)> {
    if items.is_empty() {
        // kept for the next moment's items
        return previous.map(|(b, _)| (b, 0));
    }
    let bytes: &[u8] = bytemuck::cast_slice(items);
    let buffer = match previous {
        Some((b, _)) if b.size() >= bytes.len() as u64 => b,
        _ => device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: (bytes.len() as u64).next_power_of_two().max(256), usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }),
    };
    queue.write_buffer(&buffer, 0, bytes);
    Some((buffer, items.len() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hammer_units_turn_into_the_scenes_frame() {
        let p = DVec3::new(100.0, 200.0, 300.0);
        let scene = source_to_scene().transform_point3(Vec3::new(100.0, 200.0, 300.0));
        assert!((scene - to_scene(p)).length() < 1e-5);
        assert!((scene - Vec3::new(200.0, 300.0, 100.0) * INCH).length() < 1e-5);
        assert_eq!(to_source_dir(Vec3::new(1.0, 2.0, 3.0)), Vec3::new(3.0, 1.0, 2.0));
    }

    #[test]
    fn the_curve_passes_through_its_points_and_samples_evenly() {
        let points = [DVec3::ZERO, DVec3::new(100.0, 0.0, 0.0), DVec3::new(200.0, 0.0, 0.0)];
        let curve = catmull_rom(&points, 10);
        assert_eq!(curve.len(), 11);
        assert!(curve[0].length() < 1e-3 && (curve[10] - Vec3::new(200.0, 0.0, 0.0)).length() < 1e-3);
        assert!((curve[5] - Vec3::new(100.0, 0.0, 0.0)).length() < 0.5);
        let mut meshes = Meshes::default();
        meshes.tube(&curve, 1.6, 8, [1.0; 4], [0.0; 2]);
        assert_eq!(meshes.vertices.len(), 10 * 8 * 6);
        // every vertex sits 1.6 from the line
        assert!(meshes.vertices.iter().all(|v| (Vec3::new(0.0, v.position[1], v.position[2]).length() - 1.6).abs() < 1e-3));
    }

    /// The mips as the texel-by-texel loop made them before `mips_below`, every level from `pixels` down.
    fn mips_texel_by_texel(pixels: &[u8], (width, height): (u32, u32), repeat: bool) -> Vec<Vec<u8>> {
        let levels = 32 - width.max(height).leading_zeros();
        let mut level = pixels.to_vec();
        let mut all = Vec::new();
        let (mut w, mut h) = (width, height);
        for _ in 0..levels {
            all.push(level.clone());
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            let mut next = vec![0u8; (nw * nh * 4) as usize];
            for y in 0..nh {
                for x in 0..nw {
                    for c in 0..4 {
                        let at = |xx: u32, yy: u32| {
                            let (xx, yy) = if repeat { (xx % w, yy % h) } else { (xx.min(w - 1), yy.min(h - 1)) };
                            u32::from(level[((yy * w + xx) * 4 + c) as usize])
                        };
                        let sum = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                        next[((y * nw + x) * 4 + c) as usize] = ((sum + 2) / 4) as u8;
                    }
                }
            }
            level = next;
            (w, h) = (nw, nh);
        }
        all
    }

    #[test]
    fn the_mips_are_the_texel_by_texel_loops_on_odd_sides_wrapped_or_clamped() {
        for (width, height) in [(1_u32, 1_u32), (2, 1), (1, 7), (5, 3), (64, 64), (37, 100), (255, 2), (300, 129)] {
            // texels that differ from their neighbours in every channel, so a wrong edge or rounding shows
            let pixels: Vec<u8> = (0..width * height * 4).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
            for repeat in [false, true] {
                let mut fast = vec![pixels.clone()];
                fast.extend(mips_below(&pixels, (width, height), repeat));
                assert_eq!(fast, mips_texel_by_texel(&pixels, (width, height), repeat), "{width}×{height}, repeat {repeat}");
            }
        }
    }

    #[test]
    fn tactical_geometry_populates_players_bomb_and_flashes() {
        let players = [
            TacticalPlayer { feet: DVec3::new(0.0, 0.0, 0.0), eye_height: 64.0, pitch: 0.0, yaw: 45.0, is_ct: true, alive: true, flashed: 2.0, xray: true },
            TacticalPlayer { feet: DVec3::new(200.0, 0.0, 0.0), eye_height: 46.0, pitch: 10.0, yaw: -90.0, is_ct: false, alive: true, flashed: 0.0, xray: false },
            TacticalPlayer { feet: DVec3::new(400.0, 0.0, 0.0), eye_height: 64.0, pitch: 0.0, yaw: 0.0, is_ct: false, alive: false, flashed: 0.0, xray: true },
        ];
        let bomb = Some(TacticalBomb { pos: DVec3::new(100.0, 100.0, 0.0), planted: true, dropped: false, pulse: 0.35 });
        let flashes = [
            TacticalFlash { pos: DVec3::new(50.0, 50.0, 100.0), age: 0.4, hold_seconds: 2.0, is_ct: Some(false) },
            TacticalFlash { pos: DVec3::new(50.0, 50.0, 100.0), age: 2.5, hold_seconds: 2.0, is_ct: None },
        ];
        let tracers = [
            TacticalTracer { origin: DVec3::new(0.0, 0.0, 64.0), target: DVec3::new(400.0, 50.0, 54.0), is_ct: true, age: 0.03, lifetime: 0.14, heavy: false, xray: true },
            TacticalTracer { origin: DVec3::new(0.0, 0.0, 64.0), target: DVec3::new(400.0, 50.0, 54.0), is_ct: false, age: 0.20, lifetime: 0.14, heavy: true, xray: true },
        ];
        let deaths = [
            TacticalDeathMarker { pos: DVec3::new(400.0, 50.0, 0.0), is_ct: false, age: 0.3, hold_seconds: 4.0, xray: true },
            TacticalDeathMarker { pos: DVec3::new(100.0, 0.0, 0.0), is_ct: true, age: 4.5, hold_seconds: 4.0, xray: true },
        ];
        let (mut opaque, mut translucent, mut xray) = (Meshes::default(), Meshes::default(), Meshes::default());
        let (mut glows, mut flash_insts) = (Vec::new(), Vec::new());
        build_tactical_geometry(&players, bomb, &flashes, &tracers, &deaths, &[], &mut opaque, &mut translucent, &mut xray, &mut glows, &mut flash_insts);
        assert!(!opaque.vertices.is_empty(), "alive + dead + flashed halo + bomb");
        assert!(!translucent.vertices.is_empty(), "bomb ring + flash shock ring + tracer + death X");
        assert!(!xray.vertices.is_empty(), "xray player + flashed crown + bomb + flash ring + tracer + death X");
        assert_eq!(glows.len(), 3, "planted bomb + 1 active flash + 1 fresh muzzle glow");
        assert_eq!(flash_insts.len(), 1, "expired flash excluded");

        // Expired tracers and expired death markers emit zero geometry.
        let (mut o2, mut t2, mut x2) = (Meshes::default(), Meshes::default(), Meshes::default());
        let (mut g2, mut f2) = (Vec::new(), Vec::new());
        build_tactical_geometry(&[], None, &[], &tracers[1..], &deaths[1..], &[], &mut o2, &mut t2, &mut x2, &mut g2, &mut f2);
        assert!(o2.vertices.is_empty() && t2.vertices.is_empty() && x2.vertices.is_empty() && g2.is_empty() && f2.is_empty());
    }

    #[test]
    fn tactical_annotations_populate_opaque_and_optional_xray_meshes() {
        let non_xray = [
            TacticalAnnotation::Line { from: DVec3::ZERO, to: DVec3::new(180.0, 0.0, 0.0), arrow_head: false, color: [80, 235, 255], xray: false },
            TacticalAnnotation::Ring { center: DVec3::new(50.0, 50.0, 0.0), radius: 100.0, color: [255, 215, 65], xray: false },
        ];
        let (mut opaque, mut translucent, mut xray) = (Meshes::default(), Meshes::default(), Meshes::default());
        let (mut glows, mut flash_insts) = (Vec::new(), Vec::new());
        build_tactical_geometry(&[], None, &[], &[], &[], &non_xray, &mut opaque, &mut translucent, &mut xray, &mut glows, &mut flash_insts);
        assert!(!opaque.vertices.is_empty(), "line + ring populate depth-tested opaque meshes");
        assert!(xray.vertices.is_empty(), "xray stays empty when xray=false");

        let with_xray = [
            TacticalAnnotation::Line { from: DVec3::ZERO, to: DVec3::new(0.0, 300.0, 0.0), arrow_head: true, color: [255, 75, 75], xray: true },
            TacticalAnnotation::Ring { center: DVec3::ZERO, radius: 64.0, color: [100, 250, 140], xray: true },
        ];
        opaque.vertices.clear();
        build_tactical_geometry(&[], None, &[], &[], &[], &with_xray, &mut opaque, &mut translucent, &mut xray, &mut glows, &mut flash_insts);
        assert!(!opaque.vertices.is_empty());
        assert!(!xray.vertices.is_empty(), "xray=true populates occluded-only xray meshes");
    }

    #[test]
    fn tactical_layer_gpu_state_and_empty_clear() {
        let Ok(gpu) = crate::Gpu::new(crate::instance(), None) else {
            return;
        };
        let mut layer = ThrowLayer::new(&gpu.device, &gpu.queue, 1);
        assert!(!layer.writes_depth());
        assert!(!layer.has_effects());

        let players = [TacticalPlayer { feet: DVec3::ZERO, eye_height: 64.0, pitch: 0.0, yaw: 0.0, is_ct: true, alive: true, flashed: 1.5, xray: true }];
        let flashes = [TacticalFlash { pos: DVec3::new(0.0, 0.0, 90.0), age: 0.2, hold_seconds: 2.0, is_ct: Some(true) }];
        let tracers = [TacticalTracer { origin: DVec3::new(0.0, 0.0, 64.0), target: DVec3::new(300.0, 0.0, 64.0), is_ct: false, age: 0.05, lifetime: 0.14, heavy: true, xray: false }];
        let deaths = [TacticalDeathMarker { pos: DVec3::new(300.0, 0.0, 0.0), is_ct: true, age: 1.0, hold_seconds: 4.0, xray: true }];
        layer.set_tactical(&gpu.device, &gpu.queue, &players, None, &flashes, &tracers, &deaths, &[]);
        assert!(layer.writes_depth());
        assert!(layer.has_effects());

        // Clearing tactical state leaves zero depth writes and zero effects draws
        layer.set_tactical(&gpu.device, &gpu.queue, &[], None, &[], &[], &[], &[]);
        assert!(!layer.writes_depth());
        assert!(!layer.has_effects());

        // Annotations alone trigger depth writes (and effects when xray=true)
        let anns = [TacticalAnnotation::Line { from: DVec3::ZERO, to: DVec3::new(100.0, 0.0, 0.0), arrow_head: true, color: [255, 80, 80], xray: true }];
        layer.set_tactical(&gpu.device, &gpu.queue, &[], None, &[], &[], &[], &anns);
        assert!(layer.writes_depth());
        assert!(layer.has_effects());
        layer.set_tactical(&gpu.device, &gpu.queue, &[], None, &[], &[], &[], &[]);
        assert!(!layer.writes_depth());
        assert!(!layer.has_effects());
    }

    #[test]
    fn tapered_tube_tapers_radius_and_alpha_and_caps_head() {
        let samples = [
            TrailSample { pos: DVec3::new(0.0, 0.0, 0.0), radius: 0.0, alpha: 0.0 },
            TrailSample { pos: DVec3::new(100.0, 0.0, 0.0), radius: 1.5, alpha: 0.5 },
            TrailSample { pos: DVec3::new(200.0, 0.0, 0.0), radius: 3.0, alpha: 1.0 },
        ];
        let mut meshes = Meshes::default();
        meshes.tapered_tube(&samples, 8, [1.0, 0.5, 0.25], 1.0, 0.9, [0.0, 0.0]);
        // 2 segments × 8 sides × 6 verts + 8 head-cap triangles × 3 verts = 96 + 24 = 120
        assert_eq!(meshes.vertices.len(), 120);
        // Tail vertices at x == 0 sit on the centreline (radius 0) with alpha 0
        let tail_verts: Vec<&Vertex> = meshes.vertices.iter().filter(|v| v.position[0].abs() < 1e-4).collect();
        assert!(!tail_verts.is_empty());
        assert!(tail_verts.iter().all(|v| v.position[1].abs() < 1e-4 && v.position[2].abs() < 1e-4 && v.color[3] == 0.0));
        // Head ring vertices at x == 200 sit at radius 3.0 with alpha 0.9
        let head_verts: Vec<&Vertex> = meshes.vertices.iter().filter(|v| (v.position[0] - 200.0).abs() < 1e-4).collect();
        assert!(!head_verts.is_empty());
        assert!(head_verts.iter().all(|v| (Vec3::new(0.0, v.position[1], v.position[2]).length() - 3.0).abs() < 1e-3 && (v.color[3] - 0.9).abs() < 1e-4));
        // Head cap extends slightly ahead of x == 200
        assert!(meshes.vertices.iter().any(|v| v.position[0] > 203.0));

        // build_trail_geometry emits sheath + core and skips single-sample trails
        let mut built = Meshes::default();
        build_trail_geometry(
            &[
                FlightTrail { samples: vec![samples[0]], color: [1.0, 1.0, 1.0], is_ct: None },
                FlightTrail { samples: samples.to_vec(), color: [0.8, 0.2, 0.1], is_ct: Some(true) },
            ],
            &mut built,
        );
        assert_eq!(built.vertices.len(), 240, "sheath + core for the valid trail only");
    }

    #[test]
    fn trail_layer_zero_cost_fast_path_and_clear() {
        let Ok(gpu) = crate::Gpu::new(crate::instance(), None) else {
            return;
        };
        let mut layer = ThrowLayer::new(&gpu.device, &gpu.queue, 1);
        // Empty set_trails allocates no GPU buffer and keeps has_effects false
        layer.set_trails(&gpu.device, &gpu.queue, &[]);
        assert!(layer.trails.is_none());
        assert!(!layer.has_effects());
        assert!(!layer.writes_depth());

        let trail = FlightTrail {
            samples: vec![
                TrailSample { pos: DVec3::new(0.0, 0.0, 50.0), radius: 0.0, alpha: 0.0 },
                TrailSample { pos: DVec3::new(150.0, 0.0, 80.0), radius: 2.6, alpha: 1.0 },
            ],
            color: nade_color(nades_scene::stage::Grenade::Flash),
            is_ct: Some(false),
        };
        layer.set_trails(&gpu.device, &gpu.queue, &[trail]);
        assert!(layer.has_effects());
        assert!(!layer.writes_depth(), "flight trails are depth-tested translucent, never writing depth");

        // Disabling trails clears count to 0 and restores has_effects == false
        layer.set_trails(&gpu.device, &gpu.queue, &[]);
        assert!(!layer.has_effects());
    }
}

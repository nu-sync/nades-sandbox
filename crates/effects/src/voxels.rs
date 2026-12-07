//! The map's geometry on a smoke's 32³ grid, from rays against the collider: a voxel holds geometry where a surface
//! passes within `pad` of it.

use std::sync::atomic::{AtomicU8, Ordering};

use glam::DVec3;
use rayon::prelude::*;
use nades_scene::collider::{self, Collider};
use nades_scene::smoke::{CELLS, GRID, VOXEL, cell};

/// Lines per voxel side along each axis: 8 finds 92–98% of the game's solid voxels at 99% precision (S33).
pub const SAMPLES: usize = 8;

/// How much nearer a restart `travelled` along a line may find a triangle than the line's start did less `travelled`:
/// two distances' rounding, under 1e-10 for the grid's 642-unit lines anywhere on a map, so far under this.
const SLACK: f64 = 1e-6;

/// Per voxel of the grid whose minimum corner is `origin`: 1 where a collider surface passes through the voxel grown
/// by `pad` on every side, found by casting `samples`² lines per voxel face along every axis.
///
/// The voxels are [`surface_by_tree`]'s, bit for bit: each line runs from −pad − 1 to span + pad + 1 and starts again
/// 0.01 past each hit, and each hit is the nearest of the collider's own tests ([`collider::intersect`]). Only where
/// they are looked for differs. A triangle 2 units clear of the box the lines run in is never hit, so the search reads
/// the few thousand near it ([`Collider::triangles_within`]), not the whole map after each hit. A line along an axis
/// keeps its coordinates across the axis at every restart, and the edge test reads only those, so the triangles it
/// passes through ([`collider::crosses`]) are found once a line, a row of lines at a time. A restart then tests only
/// those, in the order of their distances from the line's start: a restart `travelled` along meets each that much
/// nearer, to within [`SLACK`], which is how far it can be sure the rest are behind it, beyond its reach or no nearer
/// than its best.
pub fn surface(origin: DVec3, collider: &Collider, samples: usize, pad: f64) -> Vec<u8> {
    let lines = GRID * samples;
    let span = GRID as f64 * VOXEL;
    let far = span + 2.0 * pad + 2.0;
    let range = |p: f64| -> std::ops::RangeInclusive<usize> {
        let lo = ((p - pad) / VOXEL).floor().max(0.0) as usize;
        let hi = (((p + pad) / VOXEL).floor() as usize).min(GRID - 1);
        lo..=hi
    };
    let at = |i: usize| (i as f64 + 0.5) * VOXEL / samples as f64;
    let (lo, hi) = ((-pad - 1.0).min(0.0) - 2.0, (span + pad + 1.0).max(span) + 2.0);
    let near = collider.triangles_within(origin + DVec3::splat(lo), origin + DVec3::splat(hi));
    // each triangle's lines at each coordinate (first, last; none when first > last): those its box covers, and one
    // more on either side, so rounding never leaves one out
    let step = VOXEL / samples as f64;
    let spans: Vec<[(i32, i32); 3]> = near
        .par_iter()
        .with_min_len(512)
        .map(|t| {
            std::array::from_fn(|a| {
                let (lo, hi) = (f64::from(t[0][a].min(t[1][a]).min(t[2][a])), f64::from(t[0][a].max(t[1][a]).max(t[2][a])));
                let first = (((lo - origin[a]) / step - 0.5).floor() as i64 - 1).max(0);
                let last = (((hi - origin[a]) / step - 0.5).ceil() as i64 + 1).min(lines as i64 - 1);
                (first as i32, last as i32)
            })
        })
        .collect();
    // per axis, each row of lines' triangles (a row: the lines at one coordinate of the axis after next), as offsets
    // into one list
    let rows: Vec<(Vec<u32>, Vec<u32>)> = (0..3)
        .into_par_iter()
        .map(|axis| {
            let (a1, a2) = ((axis + 1) % 3, (axis + 2) % 3);
            let covered = |s: &[(i32, i32); 3]| s[a1].0 <= s[a1].1 && s[a2].0 <= s[a2].1;
            let mut start = vec![0u32; lines + 1];
            for s in spans.iter().filter(|s| covered(s)) {
                for v in s[a2].0..=s[a2].1 {
                    start[v as usize + 1] += 1;
                }
            }
            for v in 1..start.len() {
                start[v] += start[v - 1];
            }
            let mut fill = start.clone();
            let mut items = vec![0u32; start[lines] as usize];
            for (i, s) in spans.iter().enumerate().filter(|(_, s)| covered(s)) {
                for v in s[a2].0..=s[a2].1 {
                    items[fill[v as usize] as usize] = i as u32;
                    fill[v as usize] += 1;
                }
            }
            (start, items)
        })
        .collect();
    let solid: Vec<AtomicU8> = (0..CELLS).map(|_| AtomicU8::new(0)).collect();
    /// A worker's buffers, kept from row to row.
    #[derive(Default)]
    struct Scratch {
        /// The row's lines' starts along `a1`, and full start coordinates.
        from: Vec<DVec3>,
        /// The row's (line, distance from start, triangle) tuples whose line hits ahead of its start.
        pairs: Vec<(u32, f64, u32)>,
        /// Where each line's triangles end in `through`, once they are sorted into it.
        end: Vec<u32>,
        through: Vec<(f64, u32)>,
        /// A line's triangles ahead of its start: their distance from it, and the triangle.
        ahead: Vec<(f64, u32)>,
    }
    (0..3 * lines).into_par_iter().for_each_init(Scratch::default, |scratch, k| {
        let (axis, v) = (k / lines, k % lines);
        let (starts, items) = &rows[axis];
        let row = &items[starts[v] as usize..starts[v + 1] as usize];
        if row.is_empty() {
            return;
        }
        let Scratch { from, pairs, end, through, ahead } = scratch;
        let (a1, a2) = ((axis + 1) % 3, (axis + 2) % 3);
        let mut dir = DVec3::ZERO;
        dir[axis] = 1.0;
        // each line's start, as surface_by_tree places it
        let mut start = [0.0; 3];
        start[a2] = at(v);
        start[axis] = -pad - 1.0;
        let y_line = origin[a2] + start[a2];
        let z_line = origin[axis] + start[axis];
        from.clear();
        from.extend((0..lines).map(|u| {
            let mut start = start;
            start[a1] = at(u);
            origin + DVec3::from_array(start)
        }));
        pairs.clear();
        // Specialized axis-aligned 2D watertight edge test: for dir = +e_axis, (kx, ky, kz) == (a1, a2, axis)
        // and (sx, sy, sz) == (0, 0, 1). y-offsets are constant across the row, eliminating 3 f64 divisions per (u, i)
        // and fusing the initial crossing + distance test into a single pass.
        for &i in row {
            let t = &near[i as usize];
            let (u0, u1) = spans[i as usize][a1];
            let ay = f64::from(t[0][a2]) - y_line;
            let by = f64::from(t[1][a2]) - y_line;
            let cy = f64::from(t[2][a2]) - y_line;
            let az = f64::from(t[0][axis]) - z_line;
            let bz = f64::from(t[1][axis]) - z_line;
            let cz = f64::from(t[2][axis]) - z_line;
            let (t0x, t1x, t2x) = (f64::from(t[0][a1]), f64::from(t[1][a1]), f64::from(t[2][a1]));
            for (u, &line) in (u0 as u32..).zip(&from[u0 as usize..=u1 as usize]) {
                let x_line = line[a1];
                let ax = t0x - x_line;
                let bx = t1x - x_line;
                let cx = t2x - x_line;
                let ue = cx * by - cy * bx;
                let ve = ax * cy - ay * cx;
                let we = bx * ay - by * ax;
                if (ue < 0.0 || ve < 0.0 || we < 0.0) && (ue > 0.0 || ve > 0.0 || we > 0.0) {
                    continue;
                }
                let det = ue + ve + we;
                if det == 0.0 {
                    continue;
                }
                let scaled = ue * az + ve * bz + we * cz;
                if if det > 0.0 { scaled < 0.0 } else { scaled > 0.0 } {
                    continue;
                }
                // bit-exact distance as collider::intersect computes it along +e_axis
                let hit = scaled / det;
                let pz = hit + z_line;
                let d = (z_line - pz).abs();
                pairs.push((u, d, i));
            }
        }
        if pairs.is_empty() {
            return;
        }
        // counted into lines: end[u] counts the pairs before line u, then, once filled, those up to its end
        end.clear();
        end.resize(lines + 1, 0);
        for &(u, _, _) in pairs.iter() {
            end[u as usize + 1] += 1;
        }
        for u in 1..end.len() {
            end[u] += end[u - 1];
        }
        through.resize(pairs.len(), (0.0, 0));
        for &(u, d, i) in pairs.iter() {
            through[end[u as usize] as usize] = (d, i);
            end[u as usize] += 1;
        }
        let mut begin = 0;
        for u in 0..lines {
            let (line, stop) = (from[u], end[u] as usize);
            if stop == begin {
                continue;
            }
            ahead.clear();
            ahead.extend_from_slice(&through[begin..stop]);
            begin = stop;
            ahead.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut first = 0;
            let mut travelled = 0.0;
            while travelled < far {
                let o = line + dir * travelled;
                let limit = far - travelled;
                while first < ahead.len() && ahead[first].0 < travelled - SLACK {
                    first += 1;
                }
                let mut best: Option<f64> = None;
                for &(key, i) in &ahead[first..] {
                    let nearest = key - travelled - SLACK;
                    if nearest > limit || best.is_some_and(|b| nearest > b) {
                        break;
                    }
                    if let Some(d) = collider::intersect(o, dir, &near[i as usize])
                        && d <= limit
                        && best.is_none_or(|b| d < b)
                    {
                        best = Some(d);
                    }
                }
                let Some(d) = best else { break };
                let t = travelled + d + start[axis];
                if t > -pad && t < span + pad {
                    if pad == 0.0 {
                        let mut idx = [0usize; 3];
                        idx[axis] = ((t / VOXEL).floor().max(0.0) as usize).min(GRID - 1);
                        idx[a1] = u / samples;
                        idx[a2] = v / samples;
                        let voxel = &solid[cell(idx[0], idx[1], idx[2])];
                        if voxel.load(Ordering::Relaxed) == 0 {
                            voxel.store(1, Ordering::Relaxed);
                        }
                    } else {
                        for i in range(t) {
                            for j in range(at(u)) {
                                for l in range(at(v)) {
                                    let mut idx = [0usize; 3];
                                    (idx[axis], idx[a1], idx[a2]) = (i, j, l);
                                    // many lines meet a voxel: stored once, so the cores do not fight over its cache line
                                    let voxel = &solid[cell(idx[0], idx[1], idx[2])];
                                    if voxel.load(Ordering::Relaxed) == 0 {
                                        voxel.store(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                    }
                }
                travelled += d + 0.01;
            }
        }
    });
    solid.into_iter().map(AtomicU8::into_inner).collect()
}

/// [`surface`] as S33 wrote it: each line a search of the whole map's tree from each restart. It defines the voxels,
/// and is kept for the tests and `examples/surface_vs_tree.rs` to hold [`surface`] to.
pub fn surface_by_tree(origin: DVec3, collider: &Collider, samples: usize, pad: f64) -> Vec<u8> {
    let lines = GRID * samples;
    let span = GRID as f64 * VOXEL;
    let range = |p: f64| -> std::ops::RangeInclusive<usize> {
        let lo = ((p - pad) / VOXEL).floor().max(0.0) as usize;
        let hi = (((p + pad) / VOXEL).floor() as usize).min(GRID - 1);
        lo..=hi
    };
    let hits: Vec<Vec<usize>> = (0..3 * lines * lines)
        .into_par_iter()
        .map(|k| {
            let (axis, rest) = (k / (lines * lines), k % (lines * lines));
            let (u, v) = (rest % lines, rest / lines);
            let at = |i: usize| (i as f64 + 0.5) * VOXEL / samples as f64;
            let (a1, a2) = ((axis + 1) % 3, (axis + 2) % 3);
            let mut start = [0.0; 3];
            start[a1] = at(u);
            start[a2] = at(v);
            start[axis] = -pad - 1.0;
            let mut dir = DVec3::ZERO;
            dir[axis] = 1.0;
            let from = origin + DVec3::from_array(start);
            let far = span + 2.0 * pad + 2.0;
            let mut out = Vec::new();
            let mut travelled = 0.0;
            while travelled < far {
                let Some(d) = collider.hit_distance(from + dir * travelled, dir, far - travelled) else { break };
                let t = travelled + d + start[axis];
                if t > -pad && t < span + pad {
                    for i in range(t) {
                        for j in range(at(u)) {
                            for l in range(at(v)) {
                                let mut idx = [0usize; 3];
                                (idx[axis], idx[a1], idx[a2]) = (i, j, l);
                                out.push(cell(idx[0], idx[1], idx[2]));
                            }
                        }
                    }
                }
                travelled += d + 0.01;
            }
            out
        })
        .collect();
    let mut solid = vec![0u8; CELLS];
    for c in hits.into_iter().flatten() {
        solid[c] = 1;
    }
    solid
}

/// A collider of the grid's solid voxels (their faces that meet an open voxel or the grid's edge), for checks that
/// cannot carry a map's own collider: the committed fixture and tests.
pub fn collider_of(origin: DVec3, solid: &[u8]) -> Collider {
    let mut triangles = Vec::new();
    let solid_at = |p: [i32; 3]| p.iter().all(|v| (0..GRID as i32).contains(v)) && solid[cell(p[0] as usize, p[1] as usize, p[2] as usize)] == 1;
    for z in 0..GRID as i32 {
        for y in 0..GRID as i32 {
            for x in 0..GRID as i32 {
                if !solid_at([x, y, z]) {
                    continue;
                }
                for axis in 0..3 {
                    for side in [0, 1] {
                        let mut n = [x, y, z];
                        n[axis] += if side == 1 { 1 } else { -1 };
                        if solid_at(n) {
                            continue;
                        }
                        // the face's four corners, on the plane `axis` = its side of the voxel
                        let (a1, a2) = ((axis + 1) % 3, (axis + 2) % 3);
                        let corner = |u: i32, v: i32| -> [f32; 3] {
                            let mut c = [x, y, z];
                            c[axis] += side;
                            c[a1] += u;
                            c[a2] += v;
                            std::array::from_fn(|k| (origin[k] + f64::from(c[k]) * VOXEL) as f32)
                        };
                        let (p00, p10, p11, p01) = (corner(0, 0), corner(1, 0), corner(1, 1), corner(0, 1));
                        triangles.push([p00, p10, p11]);
                        triangles.push([p00, p11, p01]);
                    }
                }
            }
        }
    }
    Collider::new(triangles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_collider_voxelizes_back_to_its_voxels() {
        // a floor and a pillar on it
        let solid: Vec<u8> = (0..CELLS)
            .map(|c| {
                let (x, y, z) = (c % GRID, (c / GRID) % GRID, c / (GRID * GRID));
                u8::from(z < 10 || (12..15).contains(&x) && (12..14).contains(&y) && z < 20)
            })
            .collect();
        let origin = DVec3::new(-320.0, -320.0, -320.0);
        let back = surface(origin, &collider_of(origin, &solid), SAMPLES, 0.0);
        // a face on a voxel boundary marks the voxel on one side of it: the floor's top at every column, nothing
        // above the pillar
        for y in 0..GRID {
            for x in 0..GRID {
                let pillar = (12..15).contains(&x) && (12..14).contains(&y);
                assert!(pillar || back[cell(x, y, 9)] == 1 || back[cell(x, y, 10)] == 1, "{x} {y}");
                assert!((21..GRID).all(|z| back[cell(x, y, z)] == 0), "{x} {y} {:?}", (0..GRID).filter(|&z| back[cell(x, y, z)] == 1).collect::<Vec<_>>());
            }
        }
        assert_eq!(back[cell(13, 12, 15)], 1, "the pillar's side");
        assert_eq!(back[cell(5, 5, 15)], 0, "open air");
    }

    #[test]
    fn the_line_search_finds_the_trees_voxels() {
        struct Random(u64);
        impl Random {
            fn next(&mut self) -> f64 {
                self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (self.0 >> 11) as f64 / (1u64 << 53) as f64
            }
        }
        let mut r = Random(3);
        let span = GRID as f64 * VOXEL;
        // grids on whole units, where lines run exactly along faces, edges and corners, and grids off them
        for (origin, samples, pad) in [(DVec3::splat(-320.0), SAMPLES, 0.0), (DVec3::new(-904.301_576_365_330_1, -153.506_264_759_544_7, -413.968_75), SAMPLES, 0.0), (DVec3::splat(-320.0), 3, 7.5), (DVec3::new(10.3, -7.9, 2.2), 5, 0.0)] {
            let step = VOXEL / samples as f64;
            let point = |r: &mut Random, lo: f64, hi: f64| -> [f32; 3] { std::array::from_fn(|a| (origin[a] + lo + r.next() * (hi - lo)) as f32) };
            let mut triangles: Vec<[[f32; 3]; 3]> = Vec::new();
            // clutter in and around the grid, large triangles across it, and some outside it
            for _ in 0..400 {
                let c = point(&mut r, -40.0, span + 40.0);
                let e = 4.0 + 60.0 * r.next();
                let mut near = || std::array::from_fn(|a| c[a] + ((r.next() - 0.5) * e) as f32);
                triangles.push([c, near(), near()]);
            }
            for _ in 0..30 {
                triangles.push([point(&mut r, -200.0, span + 200.0), point(&mut r, -200.0, span + 200.0), point(&mut r, -200.0, span + 200.0)]);
            }
            for _ in 0..30 {
                triangles.push([point(&mut r, span + 3.0, span + 300.0), point(&mut r, span + 3.0, span + 300.0), point(&mut r, span + 3.0, span + 300.0)]);
            }
            // faces each way on voxel boundaries and on the lines' own coordinates, their edges on lines and between
            // them: lines that run in a face, end on it or pass along its edge; and faces stacked a hair apart, about
            // a restart's 0.01 apart, and twice over, as a map's brushes are
            for k in 0..24 {
                let axis = k % 3;
                let (a1, a2) = ((axis + 1) % 3, (axis + 2) % 3);
                let at = if k < 12 { (r.next() * GRID as f64).floor() * VOXEL } else { ((r.next() * (GRID * samples) as f64).floor() + 0.5) * step };
                let (u0, u1) = ((r.next() * 400.0).floor() * step / 2.0, (r.next() * 400.0 + 40.0).floor() * step / 2.0);
                let gaps: &[f64] = [&[-0.006, 0.0, 0.0, 0.004, 0.0099, 0.0102, 0.021][..], &[0.0], &[-0.0101, 0.0001], &[0.0]][k % 4];
                for gap in gaps {
                    let corner = |u: f64, v: f64| -> [f32; 3] {
                        let mut p = [0.0; 3];
                        (p[axis], p[a1], p[a2]) = (at + gap, u, v);
                        std::array::from_fn(|a| (origin[a] + p[a]) as f32)
                    };
                    triangles.push([corner(u0, u0), corner(u1, u0), corner(u1, u1)]);
                    triangles.push([corner(u0, u0), corner(u1, u1), corner(u0, u1)]);
                }
            }
            // triangles with no area: collinear corners, and one corner three times
            for _ in 0..20 {
                let (a, b) = (point(&mut r, 0.0, span), point(&mut r, 0.0, span));
                triangles.push([a, std::array::from_fn(|k| a[k] + (b[k] - a[k]) * 0.25), b]);
                triangles.push([a, a, a]);
            }
            let collider = Collider::new(triangles);
            let (lines, tree) = (surface(origin, &collider, samples, pad), surface_by_tree(origin, &collider, samples, pad));
            let solid = tree.iter().filter(|&&x| x == 1).count();
            assert!(solid > 1000, "{solid}");
            assert!(lines == tree, "{} of {solid} voxels differ at {origin} ({samples} samples, pad {pad})", lines.iter().zip(&tree).filter(|(a, b)| a != b).count());
        }
        assert_eq!(surface(DVec3::ZERO, &Collider::new(Vec::new()), SAMPLES, 0.0), vec![0; CELLS]);
    }
}

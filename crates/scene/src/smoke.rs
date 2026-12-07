//! A CS2 smoke's cloud, rebuilt from the voxel log its projectile networks, and the volume CS2's smoke shader reads:
//! ports of show-me-the-nades' `web/app/src/scene/smoke.ts` (the cloud) and `render/volumes.ts` (the volume and the
//! light the map lets reach each voxel), number for number. The log is decoded by nades-model's port of the game's
//! encoding (`nades_model::smoke`).
//!
//! Voxels are 20 units on a 32³ grid whose minimum corner is the detonation point minus 320 on every axis. A brick is
//! 4³ voxels; its index is a Morton code over the 8³ brick grid and each mask bit a Morton code inside the brick, x
//! lowest. A set bit is world geometry, not smoke. The cloud spreads from the emitters one voxel per frame through
//! open voxels and cannot enter a brick before the frame that sent it; voxels that still touch a brick the server never
//! sent are the front, not the cloud, and are left out.

use glam::DVec3;
use rayon::prelude::*;
use nades_model::smoke::{Emitter, decode};

use crate::collider::Collider;

pub const GRID: usize = 32;
pub const VOXEL: f64 = 20.0;
pub const HALF_SPAN: f64 = (GRID as f64 * VOXEL) / 2.0;
pub const CELLS: usize = GRID * GRID * GRID;
/// Frames arrive every 7 ticks at 64 tick.
pub const FRAME_SECONDS: f64 = 7.0 / 64.0;
/// Arrival is a frame number; NEVER marks a voxel outside the cloud.
pub const NEVER: u8 = 255;
/// The whole cloud fades over its last seconds.
const FADE_OUT: f64 = 2.5;
/// Maximum simultaneous HE blasts tracked per smoke cloud (one RGBA channel each in [`blast_mask`]).
pub const MAX_BLASTS: usize = 4;
/// Core HE clearing radius in Hammer units (matches CS2's ~200 u core cavity, opening a full sightline through a 288 u smoke).
pub const BLAST_RADIUS: f64 = 195.0;
/// Soft transition width around the carved cavity edge in Hammer units (~200–245 u feather).
pub const BLAST_FEATHER: f64 = 48.0;
/// Bounding cutoff distance (Hammer units) within which an HE can disturb a smoke cloud's padded box.
pub const BLAST_INFLUENCE: f64 = 260.0;
/// Seconds from HE detonation until the carved hole fully refills from the edges inward (~2–3 s clear sightline, sealed by ~4.8 s).
pub const BLAST_DURATION: f64 = 4.8;
/// An HE that went off earlier than this before a smoke popped does not retroactively carve the new cloud.
pub const BLAST_PRE_WINDOW: f64 = 0.15;

/// Row-major voxel index, x fastest: the layout of the 32³ volume texture.
pub fn cell(x: usize, y: usize, z: usize) -> usize {
    x + GRID * (y + GRID * z)
}

fn coords(c: usize) -> (usize, usize, usize) {
    (c % GRID, (c / GRID) % GRID, c / (GRID * GRID))
}

const SIX: [(i32, i32, i32); 6] = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)];

/// The neighbour of `c` one step along `d`, when it is in the grid.
fn step(c: usize, d: (i32, i32, i32)) -> Option<usize> {
    let (x, y, z) = coords(c);
    let (nx, ny, nz) = (x as i32 + d.0, y as i32 + d.1, z as i32 + d.2);
    let inside = |v: i32| (0..GRID as i32).contains(&v);
    (inside(nx) && inside(ny) && inside(nz)).then(|| cell(nx as usize, ny as usize, nz as usize))
}

/// Splits a Morton code into its x, y and z components, x in the lowest bit.
fn deinterleave(code: u32, bits: u32) -> (usize, usize, usize) {
    let (mut x, mut y, mut z) = (0, 0, 0);
    for b in 0..bits {
        x |= ((code >> (3 * b)) & 1) << b;
        y |= ((code >> (3 * b + 1)) & 1) << b;
        z |= ((code >> (3 * b + 2)) & 1) << b;
    }
    (x as usize, y as usize, z as usize)
}

/// What the log's frames say about the grid.
pub struct Grid {
    /// 1 where a sent brick marks world geometry.
    pub solid: Vec<u8>,
    /// 1 inside a brick the server sent.
    pub sent: Vec<u8>,
    /// Per voxel: the frame its brick was sent, or NEVER.
    pub sent_frame: Vec<u8>,
    /// The first frame's emitters, as the simulation starts from them.
    pub emitters: Vec<Emitter>,
    pub frames: usize,
    /// First frame that says the smoke is fading, or the frame count when none does.
    pub fading_from: usize,
}

/// The grid a log describes, or None when it does not decode.
pub fn build_grid(log: &[u8]) -> Option<Grid> {
    let frames = decode(log).ok()?;
    let mut solid = vec![0u8; CELLS];
    let mut sent = vec![0u8; CELLS];
    let mut sent_frame = vec![NEVER; CELLS];
    let mut emitters: Vec<Emitter> = Vec::new();
    let mut fading_from = frames.len();
    for (i, frame) in frames.iter().enumerate() {
        if emitters.is_empty() && !frame.emitters.is_empty() {
            emitters = frame.emitters.clone();
        }
        if frame.fading && fading_from == frames.len() {
            fading_from = i;
        }
        for &(index, mask) in &frame.bricks {
            let (bx, by, bz) = deinterleave(u32::from(index) & 511, 3);
            for bit in 0..64u32 {
                let (vx, vy, vz) = deinterleave(bit, 2);
                let c = cell(bx * 4 + vx, by * 4 + vy, bz * 4 + vz);
                if sent[c] == 0 {
                    sent_frame[c] = (NEVER - 1).min(i.min(255) as u8);
                }
                sent[c] = 1;
                if (mask >> bit) & 1 == 1 {
                    solid[c] = 1;
                }
            }
        }
    }
    Some(Grid { solid, sent, sent_frame, emitters, frames: frames.len(), fading_from })
}

/// A smoke's cloud on its grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Cloud {
    /// World position of the grid's minimum corner.
    pub origin: DVec3,
    /// 1 where world geometry is, as the log's bricks say.
    pub solid: Vec<u8>,
    /// Per voxel: the frame the cloud reached it, counted from the first frame, or NEVER.
    pub arrival: Vec<u8>,
    /// Voxels in the cloud.
    pub count: usize,
    /// Inclusive voxel bounds of the cloud.
    pub bounds: ([usize; 3], [usize; 3]),
    /// Seconds the cloud stays full before it starts to fade.
    pub hold_seconds: f64,
}

/// Spreads from the emitters one voxel per frame through open voxels, never into a brick before the frame that sent
/// it (a bucket queue over frame numbers, since every arrival is a small integer), and stops at its shell: the server sends a brick when its cloud comes within a voxel of it, so
/// the sent bricks are the cloud's shell, not the cloud (S37). The cloud is cut where the bricks within a voxel of it
/// best match the bricks sent (their IoU). Filling every open voxel of them instead made clouds of about 1,850
/// voxels. None when nothing fills.
pub fn fill_cloud(grid: &Grid, detonation: DVec3) -> Option<Cloud> {
    let open = |c: usize| grid.sent[c] == 1 && grid.solid[c] == 0;
    let mut reached = vec![NEVER; CELLS];
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); NEVER as usize];
    let offer = |c: usize, frame: u8, reached: &mut Vec<u8>, buckets: &mut Vec<Vec<usize>>| {
        let at = frame.max(grid.sent_frame[c]);
        if at < reached[c] {
            reached[c] = at;
            if let Some(bucket) = buckets.get_mut(at as usize) {
                bucket.push(c);
            }
        }
    };
    for e in &grid.emitters {
        let [x, y, z] = e.cell.map(usize::from);
        if x < GRID && y < GRID && z < GRID && open(cell(x, y, z)) {
            offer(cell(x, y, z), 0, &mut reached, &mut buckets);
        }
    }
    let mut order: Vec<usize> = Vec::with_capacity(4096);
    for frame in 0..NEVER {
        let bucket = std::mem::take(&mut buckets[frame as usize]);
        for &c in &bucket {
            // a stale entry: it was reached sooner
            if reached[c] != frame {
                continue;
            }
            order.push(c);
            for d in SIX {
                if let Some(n) = step(c, d)
                    && open(n)
                    && frame + 1 < NEVER
                {
                    offer(n, frame + 1, &mut reached, &mut buckets);
                }
            }
        }
    }
    // `order` is already sorted by arrival frame from the bucket BFS; cut after the last frame whose shell bricks
    // best match the sent bricks.
    let mut sent_bricks = [0u64; 8];
    let mut sent_total = 0usize;
    for bz in 0..8 {
        for by in 0..8 {
            for bx in 0..8 {
                let mut any = false;
                'brick: for vz in 0..4 {
                    for vy in 0..4 {
                        let row = cell(bx * 4, by * 4 + vy, bz * 4 + vz);
                        for vx in 0..4 {
                            if grid.sent[row + vx] == 1 {
                                any = true;
                                break 'brick;
                            }
                        }
                    }
                }
                if any {
                    let k = bx + 8 * (by + 8 * bz);
                    sent_bricks[k >> 6] |= 1u64 << (k & 63);
                    sent_total += 1;
                }
            }
        }
    }
    let mut touched = [0u64; 8];
    let (mut hit, mut over) = (0usize, 0usize);
    let mut best = (0.0, 0usize);
    for (n, &c) in order.iter().enumerate() {
        let (x, y, z) = (c % GRID, (c / GRID) % GRID, c / (GRID * GRID));
        let (bx0, bx1) = (x.saturating_sub(1) >> 2, (x + 1).min(GRID - 1) >> 2);
        let (by0, by1) = (y.saturating_sub(1) >> 2, (y + 1).min(GRID - 1) >> 2);
        let (bz0, bz1) = (z.saturating_sub(1) >> 2, (z + 1).min(GRID - 1) >> 2);
        for bz in bz0..=bz1 {
            for by in by0..=by1 {
                for bx in bx0..=bx1 {
                    let k = bx + 8 * (by + 8 * bz);
                    let word = k >> 6;
                    let bit = 1u64 << (k & 63);
                    if (touched[word] & bit) == 0 {
                        touched[word] |= bit;
                        if (sent_bricks[word] & bit) != 0 { hit += 1 } else { over += 1 }
                    }
                }
            }
        }
        // cut only between frames, so the cloud grows evenly
        if order.get(n + 1).is_none_or(|&next| reached[next] != reached[c]) {
            let iou = hit as f64 / (sent_total + over) as f64;
            if iou >= best.0 {
                best = (iou, n + 1);
            }
        }
    }
    let mut arrival = vec![NEVER; CELLS];
    let count = best.1;
    let (mut min, mut max) = ([GRID; 3], [0usize; 3]);
    for &c in &order[..count] {
        arrival[c] = reached[c];
        let p = [c % GRID, (c / GRID) % GRID, c / (GRID * GRID)];
        for a in 0..3 {
            min[a] = min[a].min(p[a]);
            max[a] = max[a].max(p[a]);
        }
    }
    (count > 0).then(|| Cloud {
        origin: DVec3::new(detonation.x - HALF_SPAN, detonation.y - HALF_SPAN, detonation.z - HALF_SPAN),
        solid: grid.solid.clone(),
        arrival,
        count,
        bounds: (min, max),
        hold_seconds: grid.fading_from as f64 * FRAME_SECONDS,
    })
}

/// The cloud a smoke's log describes, or None when the log holds nothing to fill from.
pub fn smoke_cloud(log: &[u8], detonation: DVec3) -> Option<Cloud> {
    let grid = build_grid(log)?;
    if grid.emitters.is_empty() {
        return None;
    }
    fill_cloud(&grid, detonation)
}

impl Cloud {
    /// Voxels the cloud had reached `seconds` after its first frame.
    pub fn count_at(&self, seconds: f64) -> usize {
        let frame = seconds / FRAME_SECONDS;
        self.arrival.iter().filter(|&&a| a != NEVER && f64::from(a) <= frame).count()
    }

    pub fn voxel_center(&self, x: usize, y: usize, z: usize) -> DVec3 {
        DVec3::new(self.origin.x + (x as f64 + 0.5) * VOXEL, self.origin.y + (y as f64 + 0.5) * VOXEL, self.origin.z + (z as f64 + 0.5) * VOXEL)
    }

    /// Centres of the voxels the cloud fills, z slowest.
    pub fn voxels(&self) -> Vec<DVec3> {
        let mut out = Vec::with_capacity(self.count);
        for z in 0..GRID {
            for y in 0..GRID {
                for x in 0..GRID {
                    if self.arrival[cell(x, y, z)] != NEVER {
                        out.push(self.voxel_center(x, y, z));
                    }
                }
            }
        }
        out
    }

    /// Middle of the cloud, a little below its centre of mass, where a camera should look.
    pub fn focus(&self) -> DVec3 {
        let mut sum = DVec3::ZERO;
        let mut zs = Vec::new();
        for z in 0..GRID {
            for y in 0..GRID {
                for x in 0..GRID {
                    if self.arrival[cell(x, y, z)] == NEVER {
                        continue;
                    }
                    sum += self.voxel_center(x, y, z);
                    zs.push(z);
                }
            }
        }
        if zs.is_empty() {
            return self.origin + DVec3::splat(320.0);
        }
        // three's divideScalar multiplies by the reciprocal
        sum *= 1.0 / zs.len() as f64;
        zs.sort_unstable();
        sum.z = self.origin.z + (zs[(zs.len() as f64 * 0.35).floor() as usize] as f64 + 0.5) * VOXEL;
        sum
    }

    /// 1 while the cloud holds, falling to 0 over its last seconds.
    pub fn fade_at(&self, seconds: f64) -> f64 {
        (1.0 - (seconds - self.hold_seconds) / FADE_OUT).clamp(0.0, 1.0)
    }

    /// Seconds after detonation when the cloud has bloomed and before it creeps or fades.
    pub fn settled_seconds(&self) -> f64 {
        (self.hold_seconds - FADE_OUT).clamp(1.5, 4.0)
    }

    /// World-space box around every voxel the cloud ever fills, padded for the blur and the shader's warp.
    pub fn bounding_box(&self) -> (DVec3, DVec3) {
        let (min, max) = self.bounds;
        let pad = 20.0 + 16.0 + 4.0;
        let o = self.origin;
        (
            DVec3::new(o.x + min[0] as f64 * 20.0 - pad, o.y + min[1] as f64 * 20.0 - pad, o.z + min[2] as f64 * 20.0 - pad),
            DVec3::new(o.x + (max[0] + 1) as f64 * 20.0 + pad, o.y + (max[1] + 1) as f64 * 20.0 + pad, o.z + (max[2] + 1) as f64 * 20.0 + pad),
        )
    }

    fn near_cloud(&self, x: usize, y: usize, z: usize) -> bool {
        for dz in -1i32..=1 {
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let (nx, ny, nz) = (x as i32 + dx, y as i32 + dy, z as i32 + dz);
                    let inside = |v: i32| (0..GRID as i32).contains(&v);
                    if inside(nx) && inside(ny) && inside(nz) && self.arrival[cell(nx as usize, ny as usize, nz as usize)] != NEVER {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Per voxel, 0..1: how much open sky it sees, and whether the sun reaches it, past the map's geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct VoxelLight {
    pub sky: Vec<f32>,
    pub sun: Vec<f32>,
}

/// Seven directions into the upper sky: straight up and a ring at 45°.
fn sky_rays() -> [DVec3; 7] {
    let mut rays = [DVec3::Z; 7];
    for (i, ray) in rays.iter_mut().enumerate().skip(1) {
        let a = (i - 1) as f64 * std::f64::consts::PI / 3.0;
        #[expect(clippy::approx_constant, reason = "Preserve the web volumes.ts sky directions exactly.")]
        let v = DVec3::new(a.cos(), a.sin(), std::f64::consts::SQRT_2 / 1.4142);
        // three's normalize: divide by the length (a square root of summed squares)
        let length = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
        *ray = v * (1.0 / length);
    }
    rays
}

/// The light each voxel of the cloud (and a voxel's margin around it) gets from the map: rays from its centre to the
/// sun and into the sky, against the collider, on every core.
pub fn voxel_light(cloud: &Cloud, toward_sun: DVec3, collider: &Collider) -> VoxelLight {
    let rays = sky_rays();
    let (lo, hi) = cloud.bounds;
    let (x0, x1) = (lo[0].saturating_sub(1), (hi[0] + 1).min(GRID - 1));
    let (y0, y1) = (lo[1].saturating_sub(1), (hi[1] + 1).min(GRID - 1));
    let (z0, z1) = (lo[2].saturating_sub(1), (hi[2] + 1).min(GRID - 1));
    let mut active = Vec::with_capacity(cloud.count * 2);
    for z in z0..=z1 {
        for y in y0..=y1 {
            for x in x0..=x1 {
                let c = cell(x, y, z);
                if cloud.arrival[c] != NEVER || cloud.near_cloud(x, y, z) {
                    active.push((c, x, y, z));
                }
            }
        }
    }
    let lit: Vec<(usize, f32, f32)> = active
        .par_iter()
        .map(|&(c, x, y, z)| {
            let p = cloud.voxel_center(x, y, z);
            let sun = if collider.blocked(p, toward_sun, 6000.0) { 0.0 } else { 1.0 };
            let open = rays.iter().filter(|d| !collider.blocked(p, **d, 3000.0)).count();
            // f32, as the Float32Array the web view keeps it in
            (c, (open as f64 / rays.len() as f64) as f32, sun)
        })
        .collect();
    let mut sky = vec![1.0f32; CELLS];
    let mut sun = vec![1.0f32; CELLS];
    for (c, sk, su) in lit {
        sky[c] = sk;
        sun[c] = su;
    }
    VoxelLight { sky, sun }
}

/// How many voxels from open air the cloud reaches full density.
const AIR_RAMP: f64 = 2.5;

/// Each cloud voxel's density from how far it lies from open air, walking through the cloud: 1/AIR_RAMP beside an
/// open voxel (or the grid's edge), full AIR_RAMP voxels in. Walls and floors are not open air.
fn toward_air(cloud: &Cloud, occ: &[f32]) -> Vec<f32> {
    let mut steps = vec![f32::INFINITY; CELLS];
    let mut queue = Vec::with_capacity(cloud.count);
    let (lo, hi) = cloud.bounds;
    for z in lo[2]..=hi[2] {
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let c = cell(x, y, z);
                if occ[c] == 0.0 {
                    continue;
                }
                let open = SIX.iter().any(|&d| match step(c, d) {
                    None => true,
                    Some(n) => occ[n] == 0.0 && cloud.solid[n] == 0,
                });
                if open {
                    steps[c] = 1.0;
                    queue.push(c);
                }
            }
        }
    }
    let mut head = 0;
    while head < queue.len() {
        let c = queue[head];
        head += 1;
        for d in SIX {
            let Some(n) = step(c, d) else { continue };
            if occ[n] == 0.0 || steps[n] <= steps[c] + 1.0 {
                continue;
            }
            steps[n] = steps[c] + 1.0;
            queue.push(n);
        }
    }
    let mut out = vec![0.0f32; CELLS];
    for z in lo[2]..=hi[2] {
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let c = cell(x, y, z);
                if occ[c] != 0.0 {
                    out[c] = (f64::from(steps[c]) / AIR_RAMP).min(1.0) as f32;
                }
            }
        }
    }
    out
}

/// Separable [1,2,1]/4 blur along x, y and z into `dst`, using `tmp` as ping-pong scratch (zero per-pass allocs).
fn blur3_into(src: &[f32], tmp: &mut [f32], dst: &mut [f32]) {
    // pass 1: x (stride 1), src -> dst
    for z in 0..GRID {
        for y in 0..GRID {
            let row = cell(0, y, z);
            for x in 0..GRID {
                let c = row + x;
                let prev = if x > 0 { f64::from(src[c - 1]) } else { 0.0 };
                let next = if x + 1 < GRID { f64::from(src[c + 1]) } else { 0.0 };
                dst[c] = ((f64::from(src[c]) * 2.0 + prev + next) / 4.0) as f32;
            }
        }
    }
    // pass 2: y (stride GRID), dst -> tmp
    for z in 0..GRID {
        for y in 0..GRID {
            let row = cell(0, y, z);
            for x in 0..GRID {
                let c = row + x;
                let prev = if y > 0 { f64::from(dst[c - GRID]) } else { 0.0 };
                let next = if y + 1 < GRID { f64::from(dst[c + GRID]) } else { 0.0 };
                tmp[c] = ((f64::from(dst[c]) * 2.0 + prev + next) / 4.0) as f32;
            }
        }
    }
    // pass 3: z (stride GRID * GRID), tmp -> dst
    let plane = GRID * GRID;
    for z in 0..GRID {
        for y in 0..GRID {
            let row = cell(0, y, z);
            for x in 0..GRID {
                let c = row + x;
                let prev = if z > 0 { f64::from(tmp[c - plane]) } else { 0.0 };
                let next = if z + 1 < GRID { f64::from(tmp[c + plane]) } else { 0.0 };
                dst[c] = ((f64::from(tmp[c]) * 2.0 + prev + next) / 4.0) as f32;
            }
        }
    }
}

/// JavaScript's Math.round for the non-negative numbers the volume holds.
fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// The cloud as one RGBA 32³ volume the smoke shader animates by itself:
/// - R density: full inside, falling over the AIR_RAMP voxels nearest open air, but not where the cloud meets a wall
///   or floor, and carried one voxel into the solid voxels it touches, so trilinear sampling does not thin it against
///   surfaces; then a [1,2,1] blur;
/// - G arrival in 1/40 s after detonation, blurred only among filled voxels so the front is not delayed;
/// - B sky visibility past the map's geometry, when `light` is given;
/// - A sun visibility past the map's geometry.
///
/// Without `light`, roofs come from the log's own bricks and the sun is assumed to reach everywhere.
pub fn smoke_volume(cloud: &Cloud, light: Option<&VoxelLight>) -> Vec<u8> {
    let mut occ = vec![0f32; CELLS];
    let mut arrive = vec![0f32; CELLS];
    for c in 0..CELLS {
        let a = cloud.arrival[c];
        if a == NEVER {
            continue;
        }
        occ[c] = 1.0;
        arrive[c] = (f64::from(a) * FRAME_SECONDS).min(6.3) as f32;
    }
    let mut sky = vec![0f32; CELLS];
    for y in 0..GRID {
        for x in 0..GRID {
            let mut roof = false;
            for z in (0..GRID).rev() {
                let c = cell(x, y, z);
                if cloud.solid[c] != 0 {
                    roof = true;
                }
                sky[c] = match light {
                    Some(l) => l.sky[c],
                    None if roof => 0.35,
                    None => 1.0,
                };
            }
        }
    }
    let mut density = toward_air(cloud, &occ);
    // carried into the solid voxels the cloud touches, with the arrival of the cloud voxel it came from
    let (lo, hi) = cloud.bounds;
    let (x0, x1) = (lo[0].saturating_sub(1), (hi[0] + 1).min(GRID - 1));
    let (y0, y1) = (lo[1].saturating_sub(1), (hi[1] + 1).min(GRID - 1));
    let (z0, z1) = (lo[2].saturating_sub(1), (hi[2] + 1).min(GRID - 1));
    for z in z0..=z1 {
        for y in y0..=y1 {
            for x in x0..=x1 {
                let c = cell(x, y, z);
                if cloud.solid[c] == 0 {
                    continue;
                }
                for d in SIX {
                    let Some(n) = step(c, d) else { continue };
                    if occ[n] == 0.0 || density[n] <= density[c] {
                        continue;
                    }
                    density[c] = density[n];
                    arrive[c] = arrive[n];
                }
            }
        }
    }
    let mut tmp = vec![0f32; CELLS];
    let mut blurred = vec![0f32; CELLS];
    blur3_into(&density, &mut tmp, &mut blurred);
    for c in 0..CELLS {
        arrive[c] = (f64::from(arrive[c]) * f64::from(density[c])) as f32;
    }
    let mut weighted = vec![0f32; CELLS];
    blur3_into(&arrive, &mut tmp, &mut weighted);
    let sun = light.map(|l| {
        let mut s = vec![0f32; CELLS];
        blur3_into(&l.sun, &mut tmp, &mut s);
        s
    });
    let mut out = vec![0u8; CELLS * 4];
    for c in 0..CELLS {
        let d = f64::from(blurred[c]);
        out[c * 4] = round(d.min(1.0) * 255.0) as u8;
        out[c * 4 + 1] = if d > 0.001 { round(f64::from(weighted[c]) / d * 40.0).min(254.0) as u8 } else { 255 };
        out[c * 4 + 2] = round(f64::from(sky[c]).min(1.0) * 255.0) as u8;
        out[c * 4 + 3] = match &sun {
            Some(s) => round(f64::from(s[c]).min(1.0) * 255.0) as u8,
            None => 255,
        };
    }
    out
}

/// One HE detonation placed near a smoke cloud, for building its wall-occlusion mask ([`blast_mask`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlastSource {
    /// Detonation position in Hammer units.
    pub pos: DVec3,
    /// Optional surface normal where it detonated, to lift visibility rays clear of the surface.
    pub normal: Option<DVec3>,
    /// Core clearing radius in Hammer units (default [`BLAST_RADIUS`]).
    pub radius: f64,
}

/// Whether a blast at `pos` lies close enough to `cloud`'s bounding box to affect any voxel in it.
pub fn blast_hits_cloud(cloud: &Cloud, pos: DVec3, influence: f64) -> bool {
    let (lo, hi) = cloud.bounding_box();
    let clamped = DVec3::new(pos.x.clamp(lo.x, hi.x), pos.y.clamp(lo.y, hi.y), pos.z.clamp(lo.z, hi.z));
    clamped.distance_squared(pos) <= influence * influence
}

/// Lifts a blast origin slightly off a floor or wall so visibility rays don't self-hit the resting surface.
fn blast_ray_origin(b: &BlastSource, collider: &Collider) -> DVec3 {
    let lifted = match b.normal {
        Some(n) if n.length_squared() > 1e-6 => b.pos + n.normalize() * 4.0,
        _ if collider.blocked(b.pos, DVec3::NEG_Z, 3.0) => b.pos + DVec3::Z * 4.0,
        _ => b.pos,
    };
    let delta = lifted - b.pos;
    let dist = delta.length();
    if dist > 1e-3 && collider.blocked(b.pos, delta / dist, dist) { b.pos } else { lifted }
}

/// Builds a 32³ RGBA8 wall-occlusion mask for up to [`MAX_BLASTS`] HE blasts touching `cloud` (one channel per blast:
/// 255 = clear line of sight from the detonation, 0 = blocked by map geometry).
///
/// Solid wall voxels separating an exposed room from an occluded room stay 0 so trilinear sampling never leaks a
/// smoke break through a wall; floor/wall voxels whose every open neighbour is exposed carry the exposure so the
/// cloud clears cleanly down to the floor.
pub fn blast_mask(cloud: &Cloud, blasts: &[BlastSource], collider: Option<&Collider>) -> Vec<u8> {
    let mut out = vec![0u8; CELLS * 4];
    let (lo, hi) = cloud.bounds;
    let (x0, x1) = (lo[0].saturating_sub(1), (hi[0] + 1).min(GRID - 1));
    let (y0, y1) = (lo[1].saturating_sub(1), (hi[1] + 1).min(GRID - 1));
    let (z0, z1) = (lo[2].saturating_sub(1), (hi[2] + 1).min(GRID - 1));

    for (slot, blast) in blasts.iter().take(MAX_BLASTS).enumerate() {
        let reach = blast.radius + BLAST_FEATHER + 60.0;
        let reach2 = reach * reach;
        let origin = collider.map_or(blast.pos, |c| blast_ray_origin(blast, c));

        // 1. Evaluate direct LOS on every open voxel within blast reach (in parallel across cores).
        let mut open_cells = Vec::new();
        for z in z0..=z1 {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let c = cell(x, y, z);
                    if cloud.solid[c] != 0 {
                        continue;
                    }
                    let p = cloud.voxel_center(x, y, z);
                    if p.distance_squared(blast.pos) <= reach2 {
                        open_cells.push((c, p));
                    }
                }
            }
        }

        let exposed_open: Vec<(usize, f32)> = open_cells
            .par_iter()
            .map(|&(c, p)| {
                let clear = match collider {
                    Some(col) => {
                        let d = p - origin;
                        let dist = d.length();
                        dist < 1.0 || !col.blocked(origin, d / dist, (dist - 1.0).max(0.0))
                    }
                    None => true,
                };
                (c, if clear { 1.0 } else { 0.0 })
            })
            .collect();

        let mut field = vec![0.0f32; CELLS];
        let mut evaluated = vec![false; CELLS];
        for (c, v) in exposed_open {
            field[c] = v;
            evaluated[c] = true;
        }

        // 2. Smooth 1 pass across open neighbours without crossing any wall (even a thin wall between two open voxels).
        let mut smooth = field.clone();
        for &(c, p) in &open_cells {
            let mut sum = field[c] * 2.0;
            let mut weight = 2.0f32;
            for d in SIX {
                if let Some(n) = step(c, d)
                    && cloud.solid[n] == 0
                    && evaluated[n]
                {
                    let across_wall = if (field[c] - field[n]).abs() > 0.5 {
                        collider.is_some_and(|col| {
                            let step_dir = DVec3::new(f64::from(d.0), f64::from(d.1), f64::from(d.2));
                            col.blocked(p, step_dir, VOXEL)
                        })
                    } else {
                        false
                    };
                    if !across_wall {
                        sum += field[n];
                        weight += 1.0;
                    }
                }
            }
            smooth[c] = sum / weight;
        }

        // 3. Carry exposure into solid voxels (floors/ledges) ONLY if no adjacent open voxel is occluded,
        // so thin walls between an exposed side and a blocked side stay strictly 0 (no leak across walls).
        for z in z0..=z1 {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let c = cell(x, y, z);
                    if cloud.solid[c] == 0 {
                        continue;
                    }
                    let mut max_open = 0.0f32;
                    let mut any_blocked = false;
                    for d in SIX {
                        if let Some(n) = step(c, d)
                            && cloud.solid[n] == 0
                            && evaluated[n]
                        {
                            if field[n] < 0.5 {
                                any_blocked = true;
                            } else {
                                max_open = max_open.max(smooth[n]);
                            }
                        }
                    }
                    if !any_blocked {
                        smooth[c] = max_open;
                    }
                }
            }
        }

        for c in 0..CELLS {
            out[c * 4 + slot] = round(f64::from(smooth[c]).clamp(0.0, 1.0) * 255.0) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(number: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = number.to_le_bytes().to_vec();
        out.extend((payload.len() as u16).to_le_bytes());
        out.extend(payload);
        out
    }

    /// Morton code of a brick (8³ grid) or of a voxel inside one (4³), x lowest.
    fn interleave(x: u32, y: u32, z: u32, bits: u32) -> u32 {
        (0..bits).map(|b| (((x >> b) & 1) << (3 * b)) | (((y >> b) & 1) << (3 * b + 1)) | (((z >> b) & 1) << (3 * b + 2))).sum()
    }

    /// A log whose first frame sends one emitter at (16, 16, 16) and the 2×2×2 bricks around it (voxels 12–19), the
    /// lowest layer of them solid (a floor at z = 12); the second frame sends one more brick in a corner the cloud
    /// cannot reach; the fourth says it is fading.
    fn log() -> Vec<u8> {
        log_from([16, 16, 16])
    }

    /// The same bricks with one emitter at `emitter`.
    fn log_from(emitter: [u8; 3]) -> Vec<u8> {
        let mut bricks = Vec::new();
        for (bx, by, bz) in [(3, 3, 3), (4, 3, 3), (3, 4, 3), (4, 4, 3), (3, 3, 4), (4, 3, 4), (3, 4, 4), (4, 4, 4)] {
            let mut mask = 0u64;
            if bz == 3 {
                for vx in 0..4 {
                    for vy in 0..4 {
                        mask |= 1 << interleave(vx, vy, 0, 2);
                    }
                }
            }
            bricks.push((interleave(bx, by, bz, 3) as u16, mask));
        }
        let payload = |fading: u8, emitters: &[[u8; 3]], bricks: &[(u16, u64)]| {
            let mut p = vec![fading, u8::from(!emitters.is_empty()) | if bricks.is_empty() { 0 } else { 2 }];
            if !emitters.is_empty() {
                p.push(emitters.len() as u8);
                for e in emitters {
                    p.extend([e[0], e[1], e[2], 5]);
                    p.extend(0f32.to_le_bytes());
                }
            }
            if !bricks.is_empty() {
                p.extend((bricks.len() as u16).to_le_bytes());
                for (index, mask) in bricks {
                    p.extend(index.to_le_bytes());
                    p.extend(mask.to_le_bytes());
                }
            }
            p.push(0);
            p
        };
        let mut log = frame(0, &payload(0, &[emitter], &bricks));
        log.extend(frame(1, &payload(0, &[], &[(interleave(0, 0, 0, 3) as u16, 0)])));
        log.extend(frame(2, &payload(0, &[], &[])));
        log.extend(frame(3, &payload(1, &[], &[])));
        log
    }

    #[test]
    fn the_cloud_fills_the_sent_open_voxels_from_its_emitters() {
        let grid = build_grid(&log()).unwrap();
        assert_eq!((grid.frames, grid.fading_from, grid.emitters.len()), (4, 3, 1));
        assert_eq!(grid.solid.iter().filter(|&&s| s == 1).count(), 64);
        let cloud = smoke_cloud(&log(), DVec3::new(1000.0, 2000.0, 100.0)).unwrap();
        assert_eq!(cloud.origin, DVec3::new(680.0, 1680.0, -220.0));
        assert_eq!(cloud.hold_seconds, 3.0 * FRAME_SECONDS);
        // the emitter's voxel at frame 0, a neighbour at 1; the floor is never smoke
        assert_eq!(cloud.arrival[cell(16, 16, 16)], 0);
        assert_eq!(cloud.arrival[cell(17, 16, 16)], 1);
        assert_eq!(cloud.arrival[cell(16, 16, 12)], NEVER);
        // the cloud stops at its shell: no voxel of it lies beside an unsent brick (S37); the corner brick is out of reach
        assert_eq!(cloud.arrival[cell(12, 16, 16)], NEVER);
        assert_eq!(cloud.arrival[cell(1, 1, 1)], NEVER);
        assert_eq!(grid.sent_frame[cell(1, 1, 1)], 1);
        let inside = |v: usize| (12..20).contains(&v);
        for c in (0..CELLS).filter(|&c| cloud.arrival[c] != NEVER) {
            let p = [c % GRID, (c / GRID) % GRID, c / (GRID * GRID)];
            assert!(p.iter().all(|v| inside(v - 1) && inside(v + 1)), "{p:?} lies beside an unsent brick");
        }
        // not every open voxel of the bricks: 6×6×6 of them lie off the floor and the bricks' outer layer
        assert!(cloud.count < 6 * 6 * 6, "{}", cloud.count);
        // an octahedron two voxels out: one more frame and its shell would leave the bricks
        assert_eq!(cloud.count, 25);
        assert_eq!(cloud.count_at(0.0), 1);
        let focus = cloud.focus();
        assert!((focus.x - (680.0 + 16.5 * 20.0)).abs() < 1e-9 && (focus.y - (1680.0 + 16.5 * 20.0)).abs() < 1e-9, "{focus}");
        assert_eq!(cloud.voxels().len(), cloud.count);
    }

    #[test]
    fn a_log_without_emitters_or_that_does_not_decode_has_no_cloud() {
        assert!(smoke_cloud(&frame(0, &[0, 0, 0]), DVec3::ZERO).is_none());
        assert!(smoke_cloud(&frame(0, &[0, 0, 0, 7]), DVec3::ZERO).is_none());
    }

    #[test]
    fn the_volume_ramps_toward_air_and_carries_into_the_floor() {
        // a cloud from the floor
        let cloud = smoke_cloud(&log_from([16, 16, 13]), DVec3::ZERO).unwrap();
        let volume = smoke_volume(&cloud, None);
        let at = |x, y, z, k| volume[cell(x, y, z) * 4 + k];
        // full in the middle, thinner at the edge, carried into the floor below
        assert!(at(16, 16, 13, 0) > at(14, 16, 13, 0));
        assert!(at(16, 16, 12, 0) > 0);
        // arrival in 1/40 s: the emitter's voxel first
        assert!(at(16, 16, 13, 1) < at(17, 16, 14, 1));
        assert_eq!(at(0, 0, 0, 1), 255);
        // no light given: open sky above the floor, a roof's shade under it, the sun everywhere
        assert_eq!((at(16, 16, 20, 2), at(16, 16, 5, 2), at(16, 16, 16, 3)), (255, 89, 255));
        assert_eq!(cloud.fade_at(0.0), 1.0);
        assert_eq!(cloud.settled_seconds(), 1.5);
    }

    #[test]
    fn the_light_is_cast_against_the_collider() {
        let cloud = smoke_cloud(&log(), DVec3::ZERO).unwrap();
        // a roof just above the cloud, over half of it
        let roof = Collider::new(vec![[[-400.0, -400.0, 100.0], [0.0, -400.0, 100.0], [0.0, 400.0, 100.0]], [[-400.0, -400.0, 100.0], [0.0, 400.0, 100.0], [-400.0, 400.0, 100.0]]]);
        let light = voxel_light(&cloud, DVec3::Z, &roof);
        let x_under = (0..GRID).find(|&x| cloud.voxel_center(x, 0, 0).x < -20.0 && cloud.voxel_center(x, 0, 0).x > -100.0).unwrap();
        let under = cell(x_under.max(13), 16, 16);
        let open = cell(18, 16, 16);
        assert!(cloud.voxel_center(18, 16, 16).x > 0.0);
        assert_eq!((light.sun[under], light.sun[open]), (0.0, 1.0));
        assert!(light.sky[under] < light.sky[open]);
        // far from the cloud nothing is cast
        assert_eq!((light.sun[cell(0, 0, 0)], light.sky[cell(0, 0, 0)]), (1.0, 1.0));
    }

    #[test]
    fn blast_mask_clears_open_voxels_and_is_blocked_by_a_solid_wall() {
        let cloud = smoke_cloud(&log(), DVec3::ZERO).unwrap();
        // a vertical wall at x = 0 splitting the cloud into x < 0 (HE side) and x > 0 (blocked side)
        let wall = Collider::new(vec![
            [[0.0, -400.0, -400.0], [0.0, 400.0, -400.0], [0.0, 400.0, 400.0]],
            [[0.0, -400.0, -400.0], [0.0, 400.0, 400.0], [0.0, -400.0, 400.0]],
        ]);
        let he_west = BlastSource { pos: DVec3::new(-40.0, 10.0, 10.0), normal: None, radius: BLAST_RADIUS };
        let he_east = BlastSource { pos: DVec3::new(40.0, 10.0, 10.0), normal: None, radius: BLAST_RADIUS };
        assert!(blast_hits_cloud(&cloud, he_west.pos, BLAST_INFLUENCE));
        assert!(!blast_hits_cloud(&cloud, DVec3::new(2000.0, 0.0, 0.0), BLAST_INFLUENCE));

        let mask = blast_mask(&cloud, &[he_west, he_east], Some(&wall));
        // voxel 15 is at x = -10 (immediately west of wall), voxel 16 is at x = +10 (immediately east of wall)
        let west_adj = cell(15, 16, 16);
        let east_adj = cell(16, 16, 16);
        let west = cell(14, 16, 16);
        let east = cell(17, 16, 16);
        assert!(cloud.voxel_center(15, 16, 16).x < 0.0 && cloud.voxel_center(16, 16, 16).x > 0.0);
        // slot 0 (west HE): west exposed, east blocked even directly adjacent to the thin wall
        assert!(mask[west * 4] > 200 && mask[west_adj * 4] > 200, "west side should be exposed: {}, {}", mask[west * 4], mask[west_adj * 4]);
        assert_eq!((mask[east_adj * 4], mask[east * 4]), (0, 0), "east side behind wall must stay blocked");
        // slot 1 (east HE): east exposed, west blocked even directly adjacent to the thin wall
        assert_eq!((mask[west_adj * 4 + 1], mask[west * 4 + 1]), (0, 0), "west side behind wall must stay blocked");
        assert!(mask[east * 4 + 1] > 200 && mask[east_adj * 4 + 1] > 200, "east side should be exposed: {}, {}", mask[east * 4 + 1], mask[east_adj * 4 + 1]);
    }
}

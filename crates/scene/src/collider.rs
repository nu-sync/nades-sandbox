//! The map's collider: the map's visual occluders in Hammer units, as awpy reduces the map's physics into its collision
//! mesh (the pack's Collider section, which `nades-pack` makes from the map's own physics the same way, byte for byte),
//! and a BVH over it, as the web view uses since its D26 (`render/mapModel.ts` `collisionCollider`, three-mesh-bvh).
//!
//! The answers are the web view's: each triangle is tested with three.js's watertight ray/triangle test
//! (`Ray.intersectTriangle`, both faces) in doubles, a hit's distance is |point − origin| as three-mesh-bvh measures
//! it, and the queries (`clear_between`, `blocked`, `floor_below`) compare those distances as `mapModel.ts` does. The
//! tree only decides which triangles are tested, never what a test says, so it can differ from three-mesh-bvh's.
//!
//! A tree can be kept in a file ([`Collider::write_to`]) and used from its bytes as they are, a mapped file's pages
//! read on demand ([`Collider::from_mapped`]): the sandbox keeps each map's trees beside its pack that way, so a start
//! maps them in place of building them.

use std::sync::Arc;

use glam::DVec3;
use rayon::prelude::*;

/// A node of the tree: its box, and either its first child (the second follows it) or its triangles. 32 bytes, as a
/// tree file holds it.
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Node {
    min: [f32; 3],
    max: [f32; 3],
    /// Interior: the first child's index. Leaf: the first triangle's.
    first: u32,
    /// Triangles in a leaf; 0 for an interior node.
    count: u32,
}

const _: () = assert!(size_of::<Node>() == 32 && align_of::<Node>() == 4);

/// A triangle's three corners.
type Triangle = [[f32; 3]; 3];

/// One BVH over a map's collision triangles. A clone shares the tree.
#[derive(Clone)]
pub struct Collider {
    /// Each triangle's three corners, in the tree's order.
    triangles: Store<Triangle>,
    nodes: Store<Node>,
}

/// Where a tree's nodes or triangles are: built in this process, or in a tree file's bytes.
#[derive(Clone)]
enum Store<T> {
    Owned(Arc<Vec<T>>),
    /// A range of the file's bytes, checked when the file was read to be 4-byte aligned and a whole number of `T`s.
    Mapped(Arc<dyn AsRef<[u8]> + Send + Sync>, std::ops::Range<usize>),
}

impl<T: bytemuck::Pod> std::ops::Deref for Store<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        match self {
            Self::Owned(items) => items,
            Self::Mapped(bytes, range) => bytemuck::cast_slice(&(**bytes).as_ref()[range.clone()]),
        }
    }
}

/// A leaf holds at most this many triangles.
const LEAF: usize = 4;
const BINS: usize = 12;

/// The tree file's format, the builder's included: bumped whenever the builder makes another tree from the same
/// triangles, [`Collider::from_awmh`] reads other triangles from the same mesh, or the file's layout changes, so a tree
/// kept on disk is built again, never misread. The guard test (`the_builder_still_makes_the_same_tree`) says when the
/// builder has.
pub const TREE_VERSION: u32 = 1;

/// What a tree was built from, in the caller's own eight words: a tree file written under another key is refused.
pub type Key = [u64; 8];

/// A tree file: this header, the nodes as they are in memory, then the items (the triangles in leaf order).
const MAGIC: [u8; 8] = *b"NADESBVH";
/// The magic, the version, the byte order, the node and item counts, an item's bytes, the key.
const HEADER: usize = 8 + 4 + 4 + 4 + 4 + 4 + 8 * 8;
/// Written in the writer's byte order, as the nodes and triangles are: a file from a machine of the other is refused.
const BYTE_ORDER: u32 = 0x0102_0304;
/// An item that is a triangle: its nine floats.
const TRIANGLE_BYTES: u32 = size_of::<Triangle>() as u32;

impl Collider {
    /// awpy's mesh: "AWMH", a version, the vertex and triangle counts (u32, little-endian), then the vertices
    /// (3 × f32 each) and the triangles (3 × u32 each).
    pub fn from_awmh(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 16 || &bytes[0..4] != b"AWMH" {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize;
        let (vertices, triangles) = (word(8), word(12));
        let positions = bytes.get(16..16 + vertices * 12)?;
        let indices = bytes.get(16 + vertices * 12..16 + vertices * 12 + triangles * 12)?;
        let vertex = |k: usize| -> Option<[f32; 3]> {
            let at = k.checked_mul(12)?;
            let p = positions.get(at..at + 12)?;
            Some([0, 4, 8].map(|o| f32::from_le_bytes(p[o..o + 4].try_into().expect("four bytes"))))
        };
        let tris: Option<Vec<[[f32; 3]; 3]>> = indices
            .chunks_exact(12)
            .map(|t| {
                let corner = |o: usize| u32::from_le_bytes(t[o..o + 4].try_into().expect("four bytes")) as usize;
                Some([vertex(corner(0))?, vertex(corner(4))?, vertex(corner(8))?])
            })
            .collect();
        Some(Self::new(tris?))
    }

    /// The tree over `triangles` (Hammer units).
    pub fn new(mut triangles: Vec<[[f32; 3]; 3]>) -> Self {
        let mut nodes = vec![Node { min: [0.0; 3], max: [0.0; 3], first: 0, count: 0 }];
        if triangles.is_empty() {
            return Self::owned(triangles, nodes);
        }
        let centroids: Vec<[f32; 3]> = triangles.iter().map(|t| std::array::from_fn(|a| (t[0][a] + t[1][a] + t[2][a]) / 3.0)).collect();
        // each triangle's own box: a node's bounds and its bins' are unions of these, read once a node in place of the
        // corners three times over (S56)
        let boxes: Vec<Box3> = triangles.iter().map(|t| (std::array::from_fn(|a| t[0][a].min(t[1][a]).min(t[2][a])), std::array::from_fn(|a| t[0][a].max(t[1][a]).max(t[2][a])))).collect();
        let mut order: Vec<u32> = (0..triangles.len() as u32).collect();
        let tree = build(&boxes, &centroids, &mut order);
        flatten(&tree, &mut nodes, 0);
        // the triangles in the leaves' order, so a leaf reads one run of them
        triangles = order.iter().map(|&k| triangles[k as usize]).collect();
        Self::owned(triangles, nodes)
    }

    fn owned(triangles: Vec<Triangle>, nodes: Vec<Node>) -> Self {
        Self { triangles: Store::Owned(Arc::new(triangles)), nodes: Store::Owned(Arc::new(nodes)) }
    }

    pub fn triangles(&self) -> usize {
        self.triangles.len()
    }

    /// Every triangle whose own box meets the box `min`..`max` (its faces included): for a caller that casts many rays
    /// inside one small box and tests the triangles near it itself ([`intersect`], [`crosses`]).
    pub fn triangles_within(&self, min: DVec3, max: DVec3) -> Vec<[[f32; 3]; 3]> {
        let mut out = Vec::new();
        if self.triangles.is_empty() {
            return out;
        }
        let meets = |lo: [f32; 3], hi: [f32; 3]| (0..3).all(|a| f64::from(lo[a]) <= max[a] && f64::from(hi[a]) >= min[a]);
        let mut stack = vec![0u32];
        while let Some(n) = stack.pop() {
            let node = self.nodes[n as usize];
            if !meets(node.min, node.max) {
                continue;
            }
            if node.count > 0 {
                for t in &self.triangles[node.first as usize..(node.first + node.count) as usize] {
                    if meets(std::array::from_fn(|a| t[0][a].min(t[1][a]).min(t[2][a])), std::array::from_fn(|a| t[0][a].max(t[1][a]).max(t[2][a]))) {
                        out.push(*t);
                    }
                }
            } else {
                stack.extend([node.first, node.first + 1]);
            }
        }
        out
    }

    /// Whether the tree is a tree file's bytes ([`Collider::from_mapped`]), not one built in this process.
    pub fn mapped(&self) -> bool {
        matches!(self.nodes, Store::Mapped(..))
    }

    /// Writes the tree as a tree file: the header (the magic, [`TREE_VERSION`], the byte order, the counts, `key`), the
    /// nodes, then the triangles in leaf order, each as it is in memory, so [`Collider::from_mapped`] uses the file's
    /// bytes as they are.
    pub fn write_to(&self, out: &mut impl std::io::Write, key: &Key) -> std::io::Result<()> {
        out.write_all(&header(self.nodes.len(), self.triangles.len(), TRIANGLE_BYTES, key))?;
        out.write_all(bytemuck::cast_slice::<Node, u8>(&self.nodes))?;
        out.write_all(bytemuck::cast_slice::<Triangle, u8>(&self.triangles))
    }

    /// The tree a tree file holds ([`Collider::write_to`]), its nodes and triangles left in `bytes` (a mapped file,
    /// whose nodes' pages are read here and its triangles' as the queries reach them): None unless the file is whole, of
    /// this [`TREE_VERSION`] and byte order, written under `key`, and its nodes point only forward and inside it. A file
    /// changed since in its boxes or corners is not caught: its answers would be wrong, not a panic.
    pub fn from_mapped(bytes: Arc<dyn AsRef<[u8]> + Send + Sync>, key: &Key) -> Option<Self> {
        let all: &[u8] = (*bytes).as_ref();
        let nodes = read_header(all, TRIANGLE_BYTES, key)?.0;
        let (nodes, triangles) = (HEADER..HEADER + nodes * size_of::<Node>(), HEADER + nodes * size_of::<Node>()..all.len());
        // the casts check each range's alignment and length once, here, so the queries' casts cannot fail
        let tree = bytemuck::try_cast_slice::<u8, Node>(&all[nodes.clone()]).ok()?;
        let items = bytemuck::try_cast_slice::<u8, Triangle>(&all[triangles.clone()]).ok()?.len();
        // every child after its parent and inside the tree, every leaf's run inside the triangles: a file changed since
        // it was written is refused (and rebuilt) rather than making a query panic or loop
        let whole = tree.iter().enumerate().all(|(i, n)| match n.count {
            0 => (n.first as usize) > i && (n.first as usize) + 1 < tree.len(),
            count => (n.first as usize).checked_add(count as usize).is_some_and(|end| end <= items),
        });
        // an empty tree's one node is never read (the queries look at the triangles first)
        if !whole && items > 0 {
            return None;
        }
        Some(Self { triangles: Store::Mapped(bytes.clone(), triangles), nodes: Store::Mapped(bytes, nodes) })
    }

    /// FNV-1a over the bits of every node and of every triangle in leaf order: two trees with one digest are the same
    /// tree. The guard test and the tree files' checks compare it.
    pub fn digest(&self) -> u64 {
        let words = bytemuck::cast_slice::<Node, u32>(&self.nodes).iter().chain(bytemuck::cast_slice::<Triangle, u32>(&self.triangles));
        words.fold(0xcbf2_9ce4_8422_2325, |h, &w| (h ^ u64::from(w)).wrapping_mul(0x0000_0100_0000_01b3))
    }

    /// The nearest hit along a ray within `far` (`dir` a unit vector): its distance, and the triangle's corners.
    fn first_hit(&self, origin: DVec3, dir: DVec3, far: f64) -> Option<(f64, usize)> {
        let (nodes, triangles) = (&*self.nodes, &*self.triangles);
        if triangles.is_empty() {
            return None;
        }
        let inverse = DVec3::ONE / dir;
        let mut best: Option<(f64, usize)> = None;
        let mut stack = [0u32; 64];
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let node = nodes[stack[depth] as usize];
            let limit = best.map_or(far, |(d, _)| d.min(far));
            if !slab(&node, origin, inverse, limit) {
                continue;
            }
            if node.count > 0 {
                let first = node.first as usize;
                for (k, triangle) in (first..).zip(&triangles[first..first + node.count as usize]) {
                    if let Some(d) = intersect(origin, dir, triangle)
                        && d <= far
                        && best.is_none_or(|(b, _)| d < b)
                    {
                        best = Some((d, k));
                    }
                }
            } else {
                // the nearer child last, so it is visited first
                let (a, b) = (node.first, node.first + 1);
                let axis_near = |n: u32| {
                    let n = &nodes[n as usize];
                    let centre = DVec3::new(f64::from(n.min[0] + n.max[0]), f64::from(n.min[1] + n.max[1]), f64::from(n.min[2] + n.max[2])) * 0.5;
                    (centre - origin).dot(dir)
                };
                let (near, farther) = if axis_near(a) <= axis_near(b) { (a, b) } else { (b, a) };
                stack[depth] = farther;
                stack[depth + 1] = near;
                depth += 2;
            }
        }
        best
    }

    /// How far a ray (`dir` a unit vector) runs before it meets the map, when it does within `far`.
    pub fn hit_distance(&self, origin: DVec3, dir: DVec3, far: f64) -> Option<f64> {
        self.first_hit(origin, dir, far).map(|(d, _)| d)
    }

    /// Whether the map blocks a ray within `far` units (`mapModel.ts` `blocked`: a hit nearer than `far`).
    pub fn blocked(&self, origin: DVec3, dir: DVec3, far: f64) -> bool {
        self.first_hit(origin, dir, far).is_some_and(|(d, _)| d < far)
    }

    /// Whether nothing in the map lies between two points, the last 24 units ignored so a target on a surface counts
    /// (`mapModel.ts` `clearBetween`).
    pub fn clear_between(&self, from: DVec3, to: DVec3) -> bool {
        let dir = to - from;
        // three's Vector3.length: the square root of the summed squares
        let dist = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
        if dist < 1.0 {
            return true;
        }
        let dir = DVec3::new(dir.x / dist, dir.y / dist, dir.z / dist);
        // blocked by the nearest hit at or before dist − 24; anything further is the target's own surface
        self.first_hit(from, dir, dist - 24.0).is_none()
    }

    /// The height of the floor under a point, searching down `depth` units (`mapModel.ts` `floorBelow`).
    pub fn floor_below(&self, at: DVec3, depth: f64) -> Option<f64> {
        self.hit_distance(at, DVec3::NEG_Z, depth).map(|d| at.z - d)
    }

    /// Whether a ray kept inside the box `min`..`max` can meet the map: false when the queries above find nothing for
    /// any ray whose every point up to its `far` lies in the box, so a caller with several rays in one small box asks
    /// once. A query tests a leaf's triangles only once its ray enters the leaf's box, padded by `PAD`, within `far` +
    /// `SLACK` (`slab`); this looks for a leaf whose box meets the box grown by that and a little for rounding, so it
    /// never answers false where a query would hit, whatever the triangles' own tests say.
    pub fn may_hit_in(&self, min: DVec3, max: DVec3) -> bool {
        if self.triangles.is_empty() {
            return false;
        }
        let grow = DVec3::splat(SLACK + PAD + 0.01);
        let (min, max) = (min - grow, max + grow);
        let meets = |n: &Node| (0..3).all(|a| f64::from(n.min[a]) <= max[a] && f64::from(n.max[a]) >= min[a]);
        let mut stack = [0u32; 64];
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let node = &self.nodes[stack[depth] as usize];
            if !meets(node) {
                continue;
            }
            if node.count > 0 {
                return true;
            }
            stack[depth] = node.first;
            stack[depth + 1] = node.first + 1;
            depth += 2;
        }
        false
    }
}

/// How far `slab` pads a node's box, so rounding never hides a triangle that lies on its face.
const PAD: f64 = 1e-3;
/// How far past a query's `far` `slab` still lets a ray enter a box.
const SLACK: f64 = 1.0;

/// Whether a ray (origin, 1/direction) meets a node's box before `far` (and `SLACK` past it). The box is padded by `PAD`.
fn slab(node: &Node, origin: DVec3, inverse: DVec3, far: f64) -> bool {
    let lo = DVec3::new(f64::from(node.min[0]) - PAD, f64::from(node.min[1]) - PAD, f64::from(node.min[2]) - PAD);
    let hi = DVec3::new(f64::from(node.max[0]) + PAD, f64::from(node.max[1]) + PAD, f64::from(node.max[2]) + PAD);
    let a = (lo - origin) * inverse;
    let b = (hi - origin) * inverse;
    // NaN (a zero direction exactly on a face) counts as inside
    let near = a.x.min(b.x).max(a.y.min(b.y)).max(a.z.min(b.z));
    let farthest = a.x.max(b.x).min(a.y.max(b.y)).min(a.z.max(b.z));
    !(farthest < near.max(0.0) || near > far + SLACK)
}

/// three.js's `Ray.intersectTriangle(a, b, c, false)`: Woop, Benthin and Wald's watertight test, then the distance
/// three-mesh-bvh reports, |origin + dir·t − origin|. None when the ray misses. Public for a caller that chooses the
/// triangles itself ([`Collider::triangles_within`]) and must answer as the tree would.
#[inline]
pub fn intersect(origin: DVec3, dir: DVec3, t: &[[f32; 3]; 3]) -> Option<f64> {
    let ([u, v, w], det, [az, bz, cz], sz) = edges(origin, dir, t)?;
    let scaled = sz * (u * az + v * bz + w * cz);
    if if det > 0.0 { scaled < 0.0 } else { scaled > 0.0 } {
        return None;
    }
    // Ray.at, then Vector3.distanceTo
    let t = scaled / det;
    let p = DVec3::new(dir.x * t + origin.x, dir.y * t + origin.y, dir.z * t + origin.z);
    let (ex, ey, ez) = (origin.x - p.x, origin.y - p.y, origin.z - p.z);
    Some((ex * ex + ey * ey + ez * ez).sqrt())
}

/// Whether the ray's line passes through the triangle, as [`intersect`] decides it before it asks how far along: its
/// edge test and its determinant, the same arithmetic. For a ray along an axis (its other components +0.0) the answer
/// reads only the corners' coordinates across the axis, so it holds wherever on the line the origin lies.
#[inline]
pub fn crosses(origin: DVec3, dir: DVec3, t: &[[f32; 3]; 3]) -> bool {
    edges(origin, dir, t).is_some()
}

/// The first half of [`intersect`] and all of [`crosses`]: the watertight test's edge functions (u, v, w) and their sum,
/// then the corners' coordinates along the ray's main axis and its scale. None when the ray's line misses.
#[inline(always)]
fn edges(origin: DVec3, dir: DVec3, t: &[[f32; 3]; 3]) -> Option<([f64; 3], f64, [f64; 3], f64)> {
    let corner = |k: usize| DVec3::new(f64::from(t[k][0]) - origin.x, f64::from(t[k][1]) - origin.y, f64::from(t[k][2]) - origin.z);
    let (ao, bo, co) = (corner(0), corner(1), corner(2));
    let (dx, dy, dz) = (dir.x, dir.y, dir.z);
    let (adx, ady, adz) = (dx.abs(), dy.abs(), dz.abs());
    // the axis the ray runs along most is kz; kx and ky swap when it runs backwards, keeping the winding
    let (dk, ak, bk, ck) = if adx >= ady && adx >= adz {
        if dx >= 0.0 { ((dy, dz, dx), (ao.y, ao.z, ao.x), (bo.y, bo.z, bo.x), (co.y, co.z, co.x)) } else { ((dz, dy, dx), (ao.z, ao.y, ao.x), (bo.z, bo.y, bo.x), (co.z, co.y, co.x)) }
    } else if ady >= adz {
        if dy >= 0.0 { ((dz, dx, dy), (ao.z, ao.x, ao.y), (bo.z, bo.x, bo.y), (co.z, co.x, co.y)) } else { ((dx, dz, dy), (ao.x, ao.z, ao.y), (bo.x, bo.z, bo.y), (co.x, co.z, co.y)) }
    } else if dz >= 0.0 {
        ((dx, dy, dz), (ao.x, ao.y, ao.z), (bo.x, bo.y, bo.z), (co.x, co.y, co.z))
    } else {
        ((dy, dx, dz), (ao.y, ao.x, ao.z), (bo.y, bo.x, bo.z), (co.y, co.x, co.z))
    };
    let (dkx, dky, dkz) = dk;
    if dkz == 0.0 {
        return None;
    }
    let (sx, sy, sz) = (dkx / dkz, dky / dkz, 1.0 / dkz);
    let (ax, ay) = (ak.0 - sx * ak.2, ak.1 - sy * ak.2);
    let (bx, by) = (bk.0 - sx * bk.2, bk.1 - sy * bk.2);
    let (cx, cy) = (ck.0 - sx * ck.2, ck.1 - sy * ck.2);
    let u = cx * by - cy * bx;
    let v = ax * cy - ay * cx;
    let w = bx * ay - by * ax;
    if (u < 0.0 || v < 0.0 || w < 0.0) && (u > 0.0 || v > 0.0 || w > 0.0) {
        return None;
    }
    let det = u + v + w;
    if det == 0.0 {
        return None;
    }
    Some(([u, v, w], det, [ak.2, bk.2, ck.2], sz))
}

/// A tree file's header: `nodes` nodes, then `items` items of `item` bytes each.
fn header(nodes: usize, items: usize, item: u32, key: &Key) -> Vec<u8> {
    let count = |n: usize| u32::try_from(n).expect("a tree's indices are u32s");
    let mut bytes = Vec::with_capacity(HEADER);
    bytes.extend(MAGIC);
    for word in [TREE_VERSION, BYTE_ORDER, count(nodes), count(items), item] {
        bytes.extend(word.to_ne_bytes());
    }
    for word in key {
        bytes.extend(word.to_ne_bytes());
    }
    bytes
}

/// A tree file's node and item counts, when its header is this format's for items of `item` bytes under `key` and the
/// file is exactly as long as they say.
fn read_header(bytes: &[u8], item: u32, key: &Key) -> Option<(usize, usize)> {
    let head = bytes.get(..HEADER)?;
    let word = |k: usize| u32::from_ne_bytes(head[8 + 4 * k..12 + 4 * k].try_into().expect("four bytes"));
    let theirs = (0..8).map(|k| u64::from_ne_bytes(head[28 + 8 * k..36 + 8 * k].try_into().expect("eight bytes")));
    if head[..8] != MAGIC || word(0) != TREE_VERSION || word(1) != BYTE_ORDER || word(4) != item || !theirs.eq(key.iter().copied()) {
        return None;
    }
    let (nodes, items) = (word(2) as usize, word(3) as usize);
    let len = nodes.checked_mul(size_of::<Node>())?.checked_add(items.checked_mul(item as usize)?)?.checked_add(HEADER)?;
    (nodes > 0 && bytes.len() == len).then_some((nodes, items))
}

enum Tree {
    Leaf { start: usize, count: usize, min: [f32; 3], max: [f32; 3] },
    Split { children: Box<(Tree, Tree)>, min: [f32; 3], max: [f32; 3] },
}

/// A box's least and greatest corners.
type Box3 = ([f32; 3], [f32; 3]);

const EMPTY: Box3 = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);

fn grow(acc: &mut Box3, b: &Box3) {
    for a in 0..3 {
        acc.0[a] = acc.0[a].min(b.0[a]);
        acc.1[a] = acc.1[a].max(b.1[a]);
    }
}

fn area(min: [f32; 3], max: [f32; 3]) -> f32 {
    let d = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    if d.iter().any(|x| *x < 0.0) { 0.0 } else { d[0] * d[1] + d[1] * d[2] + d[2] * d[0] }
}

/// A binned surface-area split of `order` (a slice of triangle indices, reordered in place); big halves in parallel.
fn build(boxes: &[Box3], centroids: &[[f32; 3]], order: &mut [u32]) -> Tree {
    build_at(boxes, centroids, order, 0)
}

fn build_at(boxes: &[Box3], centroids: &[[f32; 3]], order: &mut [u32], start: usize) -> Tree {
    // one pass for the node's bounds and its centroids', one for every axis's bins
    let mut bounds = EMPTY;
    let mut cmin = [f32::INFINITY; 3];
    let mut cmax = [f32::NEG_INFINITY; 3];
    for &k in order.iter() {
        grow(&mut bounds, &boxes[k as usize]);
        for a in 0..3 {
            cmin[a] = cmin[a].min(centroids[k as usize][a]);
            cmax[a] = cmax[a].max(centroids[k as usize][a]);
        }
    }
    let (min, max) = bounds;
    if order.len() <= LEAF {
        return Tree::Leaf { start, count: order.len(), min, max };
    }
    let extent: [f32; 3] = std::array::from_fn(|a| cmax[a] - cmin[a]);
    let mut counts = [[0usize; BINS]; 3];
    let mut bins = [[EMPTY; BINS]; 3];
    for &k in order.iter() {
        for axis in 0..3 {
            if extent[axis] > 0.0 {
                let b = (((centroids[k as usize][axis] - cmin[axis]) / extent[axis] * BINS as f32) as usize).min(BINS - 1);
                counts[axis][b] += 1;
                grow(&mut bins[axis][b], &boxes[k as usize]);
            }
        }
    }
    // the cheapest split over every axis's bins
    let mut best: Option<(f32, usize, f32)> = None;
    for axis in 0..3 {
        if extent[axis] <= 0.0 {
            continue;
        }
        let (counts, bins, extent) = (&counts[axis], &bins[axis], extent[axis]);
        let mut left_area = [0.0f32; BINS];
        let mut left_count = [0usize; BINS];
        let mut acc = EMPTY;
        let mut n = 0;
        for b in 0..BINS - 1 {
            grow(&mut acc, &bins[b]);
            n += counts[b];
            left_area[b] = area(acc.0, acc.1);
            left_count[b] = n;
        }
        let mut acc = EMPTY;
        let mut n = 0;
        for b in (1..BINS).rev() {
            grow(&mut acc, &bins[b]);
            n += counts[b];
            let cost = left_area[b - 1] * left_count[b - 1] as f32 + area(acc.0, acc.1) * n as f32;
            if left_count[b - 1] > 0 && n > 0 && best.is_none_or(|(c, _, _)| cost < c) {
                best = Some((cost, axis, cmin[axis] + extent * b as f32 / BINS as f32));
            }
        }
    }
    let mid = match best {
        Some((_, axis, plane)) => partition(order, |k| centroids[k as usize][axis] < plane),
        None => order.len() / 2,
    };
    let mid = if mid == 0 || mid == order.len() { order.len() / 2 } else { mid };
    let (left, right) = order.split_at_mut(mid);
    let children = if left.len() + right.len() > 4096 {
        rayon::join(|| build_at(boxes, centroids, left, start), || build_at(boxes, centroids, right, start + mid))
    } else {
        (build_at(boxes, centroids, left, start), build_at(boxes, centroids, right, start + mid))
    };
    Tree::Split { children: Box::new(children), min, max }
}

/// Moves the indices `keep` accepts to the front; returns how many.
fn partition(order: &mut [u32], keep: impl Fn(u32) -> bool) -> usize {
    let mut at = 0;
    for i in 0..order.len() {
        if keep(order[i]) {
            order.swap(i, at);
            at += 1;
        }
    }
    at
}

/// Writes `tree` into `nodes[slot]`, its children into a pair of slots after it.
fn flatten(tree: &Tree, nodes: &mut Vec<Node>, slot: usize) {
    match tree {
        Tree::Leaf { start, count, min, max } => nodes[slot] = Node { min: *min, max: *max, first: *start as u32, count: *count as u32 },
        Tree::Split { children, min, max } => {
            let first = nodes.len();
            nodes.push(Node { min: [0.0; 3], max: [0.0; 3], first: 0, count: 0 });
            nodes.push(Node { min: [0.0; 3], max: [0.0; 3], first: 0, count: 0 });
            nodes[slot] = Node { min: *min, max: *max, first: first as u32, count: 0 };
            flatten(&children.0, nodes, first);
            flatten(&children.1, nodes, first + 1);
        }
    }
}

/// Runs `f` over `items` on every core, keeping their order.
pub fn par_map<T: Sync, U: Send>(items: &[T], f: impl Fn(&T) -> U + Sync + Send) -> Vec<U> {
    items.par_iter().map(f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A floor at z = 0 from −1000 to 1000 and a wall at x = 100 standing on it.
    fn room() -> Collider {
        let quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| [[a, b, c], [a, c, d]];
        let mut triangles = Vec::new();
        triangles.extend(quad([-1000.0, -1000.0, 0.0], [1000.0, -1000.0, 0.0], [1000.0, 1000.0, 0.0], [-1000.0, 1000.0, 0.0]));
        triangles.extend(quad([100.0, -50.0, 0.0], [100.0, 50.0, 0.0], [100.0, 50.0, 200.0], [100.0, -50.0, 200.0]));
        // clutter, so the tree has depth
        for k in 0..200 {
            let x = -900.0 + k as f32 * 4.0;
            triangles.push([[x, 800.0, 10.0], [x + 2.0, 800.0, 10.0], [x, 802.0, 12.0]]);
        }
        Collider::new(triangles)
    }

    #[test]
    fn rays_find_the_nearest_surface_from_either_side() {
        let c = room();
        assert_eq!(c.triangles(), 204);
        let d = c.hit_distance(DVec3::new(0.0, 0.0, 50.0), DVec3::X, 1e9).unwrap();
        assert!((d - 100.0).abs() < 1e-9, "{d}");
        // the wall's back face counts too
        let d = c.hit_distance(DVec3::new(300.0, 0.0, 50.0), DVec3::NEG_X, 1e9).unwrap();
        assert!((d - 200.0).abs() < 1e-9);
        assert_eq!(c.floor_below(DVec3::new(10.0, 10.0, 60.0), 500.0), Some(0.0));
        assert_eq!(c.floor_below(DVec3::new(10.0, 10.0, 600.0), 500.0), None);
        assert!(c.blocked(DVec3::new(0.0, 0.0, 50.0), DVec3::X, 150.0));
        assert!(!c.blocked(DVec3::new(0.0, 0.0, 50.0), DVec3::X, 90.0));
        assert!(!c.blocked(DVec3::new(0.0, 0.0, 50.0), DVec3::Z, 1e9));
    }

    #[test]
    fn clear_between_ignores_the_targets_own_surface() {
        let c = room();
        assert!(!c.clear_between(DVec3::new(0.0, 0.0, 50.0), DVec3::new(300.0, 0.0, 50.0)));
        // a target 10 units behind the wall's face is on it
        assert!(c.clear_between(DVec3::new(0.0, 0.0, 50.0), DVec3::new(110.0, 0.0, 50.0)));
        assert!(c.clear_between(DVec3::new(0.0, 0.0, 50.0), DVec3::new(0.0, 0.0, 51.0)));
        assert!(c.clear_between(DVec3::new(0.0, 0.0, 250.0), DVec3::new(300.0, 0.0, 250.0)));
    }

    #[test]
    fn the_tree_answers_as_testing_every_triangle_would() {
        let c = room();
        let mut seed = 1u64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for _ in 0..2000 {
            let origin = DVec3::new(random() * 2000.0 - 1000.0, random() * 2000.0 - 1000.0, random() * 300.0 - 20.0);
            let dir = DVec3::new(random() - 0.5, random() - 0.5, random() - 0.5).normalize();
            let brute = c.triangles.iter().filter_map(|t| intersect(origin, dir, t)).fold(None, |best: Option<f64>, d| Some(best.map_or(d, |b| b.min(d))));
            assert_eq!(c.hit_distance(origin, dir, f64::INFINITY), brute);
        }
    }

    #[test]
    fn the_triangles_within_a_box_are_those_whose_box_meets_it() {
        let c = room();
        let meets = |t: &[[f32; 3]; 3], min: DVec3, max: DVec3| (0..3).all(|a| f64::from(t[0][a].min(t[1][a]).min(t[2][a])) <= max[a] && f64::from(t[0][a].max(t[1][a]).max(t[2][a])) >= min[a]);
        let key = |t: &[[f32; 3]; 3]| t.map(|p| p.map(f32::to_bits));
        // the wall and the floor under it, a run of the clutter, nothing, and a box touching one triangle's corner
        for (min, max, n) in [(DVec3::new(90.0, -60.0, 1.0), DVec3::new(110.0, 60.0, 5.0), 2), (DVec3::new(-900.0, 790.0, 0.0), DVec3::new(-800.0, 810.0, 20.0), 28), (DVec3::splat(2000.0), DVec3::splat(3000.0), 0), (DVec3::new(-901.0, 799.0, 9.0), DVec3::new(-900.0, 800.0, 10.0), 1)] {
            let mut within: Vec<_> = c.triangles_within(min, max).iter().map(key).collect();
            let mut every: Vec<_> = c.triangles.iter().filter(|t| meets(t, min, max)).map(key).collect();
            within.sort_unstable();
            every.sort_unstable();
            assert_eq!((within.len(), &within), (n, &every), "{min} {max}");
        }
    }

    #[test]
    fn a_line_along_an_axis_crosses_the_same_triangles_wherever_it_starts() {
        let c = room();
        let mut seed = 5u64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut crossed, mut hit) = (0, 0);
        for k in 0..3000 {
            let origin = DVec3::new(random() * 2000.0 - 1000.0, random() * 2000.0 - 1000.0, random() * 300.0 - 20.0);
            let dir = [DVec3::X, DVec3::Y, DVec3::Z, DVec3::NEG_X, DVec3::NEG_Y, DVec3::NEG_Z][k % 6];
            let further = origin + dir * (random() * 3000.0 - 1000.0);
            for t in c.triangles.iter() {
                let line = crosses(origin, dir, t);
                assert_eq!(line, crosses(further, dir, t), "{origin} {dir} {t:?}");
                assert!(line || intersect(origin, dir, t).is_none());
                crossed += usize::from(line);
                hit += usize::from(intersect(origin, dir, t).is_some());
            }
        }
        assert!(crossed > 1000 && hit > 500, "{crossed} {hit}");
    }

    #[test]
    fn no_ray_kept_in_a_box_nothing_may_be_hit_in_meets_the_map() {
        let c = room();
        let mut seed = 5u64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut open, mut near) = (0, 0);
        for k in 0..20_000 {
            // short rays near the floor, the wall and the clutter, some along the floor's plane and the wall's
            let origin = DVec3::new(random() * 2200.0 - 1100.0, random() * 2200.0 - 1100.0, if k % 7 == 0 { 0.0 } else { random() * 40.0 - 4.0 });
            let dir = match k % 11 {
                0 => DVec3::X,
                1 => DVec3::NEG_Y,
                _ => DVec3::new(random() - 0.5, random() - 0.5, random() - 0.5).normalize(),
            };
            let far = random() * 30.0;
            let (a, b) = (origin, origin + dir * far);
            if c.may_hit_in(a.min(b), a.max(b)) {
                near += 1;
            } else {
                open += 1;
                assert_eq!(c.hit_distance(origin, dir, far), None, "{origin} {dir} {far}");
                assert!(!c.blocked(origin, dir, far));
            }
        }
        assert!(open > 1000 && near > 1000, "{open} open, {near} near");
        assert!(!Collider::new(Vec::new()).may_hit_in(DVec3::splat(-1e9), DVec3::splat(1e9)));
    }

    #[test]
    fn an_awmh_file_reads_back() {
        let mut bytes = b"AWMH".to_vec();
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(3u32.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        for v in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
            for x in v {
                bytes.extend(x.to_le_bytes());
            }
        }
        for i in [0u32, 1, 2] {
            bytes.extend(i.to_le_bytes());
        }
        let c = Collider::from_awmh(&bytes).unwrap();
        assert_eq!(c.floor_below(DVec3::new(1.0, 1.0, 5.0), 10.0), Some(0.0));
        assert!(Collider::from_awmh(&bytes[..20]).is_none());
        assert!(Collider::from_awmh(b"NOPE").is_none());
    }

    /// 30,000 scattered triangles, enough for the parallel top of the tree and its serial subtrees.
    fn scattered() -> Vec<Triangle> {
        let mut seed = 7u64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 40) as f32 / (1u64 << 24) as f32
        };
        (0..30_000)
            .map(|_| {
                let at = [random() * 4000.0 - 2000.0, random() * 4000.0 - 2000.0, random() * 600.0];
                std::array::from_fn(|_| std::array::from_fn(|a| at[a] + random() * 64.0 - 32.0))
            })
            .collect()
    }

    /// A tree file's bytes, 4-byte aligned as a mapping's are.
    struct Aligned(Vec<u32>);

    impl AsRef<[u8]> for Aligned {
        fn as_ref(&self) -> &[u8] {
            bytemuck::cast_slice(&self.0)
        }
    }

    fn file(c: &Collider, key: &Key) -> Vec<u8> {
        let mut bytes = Vec::new();
        c.write_to(&mut bytes, key).unwrap();
        bytes
    }

    fn aligned(bytes: &[u8]) -> Arc<dyn AsRef<[u8]> + Send + Sync> {
        Arc::new(Aligned(bytes.chunks(4).map(|w| u32::from_ne_bytes(std::array::from_fn(|k| w.get(k).copied().unwrap_or(0)))).collect()))
    }

    /// Tree files on disk are read as the tree their version's builder made: a builder that makes another tree from
    /// the same triangles needs [`TREE_VERSION`] bumped, or every kept tree is read as the old one.
    #[test]
    fn the_builder_still_makes_the_same_tree() {
        let c = Collider::new(scattered());
        assert_eq!((c.nodes.len(), c.triangles()), (19_883, 30_000));
        assert_eq!(c.digest(), 0xe539_b2a0_181f_5d3e, "the builder makes another tree: bump TREE_VERSION (kept trees would be read as the old one), then update this digest");
        assert_eq!(room().digest(), 0xa113_d565_e6f0_0797, "the builder makes another tree: bump TREE_VERSION, then update this digest");
    }

    #[test]
    fn a_tree_file_reads_back_as_the_tree_and_answers_alike() {
        let key: Key = std::array::from_fn(|k| k as u64 * 1_000_003);
        for c in [Collider::new(scattered()), room(), Collider::new(Vec::new())] {
            let bytes = file(&c, &key);
            assert_eq!(bytes.len(), HEADER + c.nodes.len() * 32 + c.triangles() * 36);
            let back = Collider::from_mapped(aligned(&bytes), &key).unwrap();
            assert!(back.mapped() && !c.mapped());
            assert_eq!((back.digest(), back.triangles()), (c.digest(), c.triangles()));
            let mut seed = 3u64;
            let mut random = || {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (seed >> 11) as f64 / (1u64 << 53) as f64
            };
            for _ in 0..500 {
                let origin = DVec3::new(random() * 4000.0 - 2000.0, random() * 4000.0 - 2000.0, random() * 600.0);
                let dir = DVec3::new(random() - 0.5, random() - 0.5, random() - 0.5).normalize();
                assert_eq!(back.hit_distance(origin, dir, 1e5), c.hit_distance(origin, dir, 1e5));
            }
        }
    }

    #[test]
    fn a_tree_file_of_another_key_version_or_length_is_refused() {
        let key: Key = [1, 2, 3, 4, 5, 6, 7, 8];
        let c = room();
        let bytes = file(&c, &key);
        assert!(Collider::from_mapped(aligned(&bytes), &key).is_some());
        let mut other = key;
        other[3] += 1;
        assert!(Collider::from_mapped(aligned(&bytes), &other).is_none(), "another key");
        let mut version = bytes.clone();
        version[8] ^= 1;
        assert!(Collider::from_mapped(aligned(&version), &key).is_none(), "another version");
        assert!(Collider::from_mapped(aligned(&bytes[..bytes.len() - 36]), &key).is_none(), "cut short");
        let mut longer = bytes.clone();
        longer.extend([0; 36]);
        assert!(Collider::from_mapped(aligned(&longer), &key).is_none(), "longer");
        assert!(Collider::from_mapped(aligned(&bytes[..40]), &key).is_none(), "a header cut short");
        let mut magic = bytes.clone();
        magic[0] = b'X';
        assert!(Collider::from_mapped(aligned(&magic), &key).is_none(), "not a tree file");
        // a node changed in place: a child outside the tree, a child before its parent, a leaf past the triangles
        let at = |node: usize, field: usize| HEADER + node * 32 + 24 + 4 * field;
        let leaf = (0..c.nodes.len()).find(|&n| c.nodes[n].count > 0).unwrap();
        for (node, field, value, why) in [(0, 0, 0xFFFF_FFF0, "a child outside"), (0, 0, 0, "a child before its parent"), (leaf, 1, 1 << 30, "a leaf past the triangles")] {
            let mut changed = bytes.clone();
            changed[at(node, field)..at(node, field) + 4].copy_from_slice(&u32::to_ne_bytes(value));
            assert!(Collider::from_mapped(aligned(&changed), &key).is_none(), "{why}");
        }
    }
}

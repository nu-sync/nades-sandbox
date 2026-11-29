//! `voxels::surface` against `voxels::surface_by_tree`, the search of the whole map's tree that defines its voxels, on
//! the packs' own colliders: the solid voxels at many smoke positions on each map, compared byte for byte, and how long
//! each takes.
//!
//! ```text
//! cargo run --release -p nades-effects --example surface_vs_tree -- [--points N] [map ...]
//! ```
//!
//! The colliders are the packs' (`~/.cache/nades/packs`, or `NADES_PACKS`); the maps default to all seven, the points to
//! 100 a map, a fixed spread: three in four on a floor (a smoke lying on it), one in four anywhere in the map's box.
//! Each point prints as a JSON line, each map's summary on stderr; it exits with an error if any point differs.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use glam::DVec3;
use nades_effects::voxels;
use nades_scene::collider::Collider;
use nades_scene::smoke::HALF_SPAN;
use serde_json::json;

const MAPS: [&str; 7] = ["de_ancient", "de_anubis", "de_cache", "de_dust2", "de_inferno", "de_mirage", "de_nuke"];

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut points = 100;
    if let Some(k) = args.iter().position(|a| a == "--points") {
        points = args.get(k + 1).context("--points N")?.parse()?;
        args.drain(k..k + 2);
    }
    let maps: Vec<String> = if args.is_empty() { MAPS.iter().map(|m| m.to_string()).collect() } else { args };
    let packs = std::env::var_os("NADES_PACKS").map_or_else(|| Path::new(&std::env::var("HOME").unwrap_or_default()).join(".cache/nades/packs"), PathBuf::from);
    let mut differ = 0;
    for map in &maps {
        let path = packs.join(format!("{map}.pack"));
        let pack = nades_pack::Pack::open(&path).with_context(|| format!("opening {}", path.display()))?;
        let collider = Collider::from_awmh(pack.collider().context("the pack has no Collider section")?).context("unreadable collider")?;
        let (lo, hi) = collider.triangles_within(DVec3::splat(f64::MIN), DVec3::splat(f64::MAX)).iter().flatten().fold((DVec3::INFINITY, DVec3::NEG_INFINITY), |(lo, hi), p| {
            let p = DVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
            (lo.min(p), hi.max(p))
        });
        let mut seed = 7u64;
        let mut random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut times, mut same, mut floors) = ((Vec::new(), Vec::new()), 0, 0);
        let mut k = 0;
        while k < points {
            let p = lo + DVec3::new(random(), random(), random()) * (hi - lo);
            let floor = k % 4 != 3;
            // a smoke at rest lies on its floor, the grenade's half-height and a skin above it
            let at = if floor {
                match collider.floor_below(p, 4000.0) {
                    Some(z) => DVec3::new(p.x, p.y, z + 2.031_25),
                    None => continue,
                }
            } else {
                p
            };
            k += 1;
            floors += usize::from(floor);
            let origin = at - DVec3::splat(HALF_SPAN);
            // the two in turn, which goes first alternating
            let run = |lines: bool| {
                let t = Instant::now();
                let solid = if lines { voxels::surface(origin, &collider, voxels::SAMPLES, 0.0) } else { voxels::surface_by_tree(origin, &collider, voxels::SAMPLES, 0.0) };
                (solid, t.elapsed().as_secs_f64() * 1e3)
            };
            let ((tree, tree_ms), (lines, lines_ms)) = if k % 2 == 0 {
                let a = run(false);
                (a, run(true))
            } else {
                let b = run(true);
                (run(false), b)
            };
            let ok = tree == lines;
            same += usize::from(ok);
            times.0.push(tree_ms);
            times.1.push(lines_ms);
            let solid = tree.iter().filter(|&&x| x == 1).count();
            println!("{}", json!({"map": map, "at": at.to_array(), "floor": floor, "same": ok, "solid": solid, "tree_ms": tree_ms, "lines_ms": lines_ms}));
        }
        differ += points - same;
        let med = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            format!("{:.2} ms ({:.2}–{:.2})", v[v.len() / 2], v[v.len() / 10], v[v.len() * 9 / 10])
        };
        eprintln!("{map}: {} triangles; {same} of {points} points the same ({floors} on a floor); the tree {}, the lines {} (median, p10–p90)", collider.triangles(), med(&mut times.0), med(&mut times.1));
    }
    if differ > 0 {
        bail!("{differ} point(s) differ");
    }
    Ok(())
}

//! Where fires fall off edges (a box, a ledge), the simulated against the recorded (S70).
//!
//! ```text
//! cargo run --release -p nades-effects --example fire_drops -- <cs2-throws export> [fires per map] [--near <map>:<x>:<y>]
//! ```
//!
//! The export and the packs are `effects_check`'s. It prints how far flames step down from the nearest earlier flame,
//! recorded beside simulated, and the coverage scores (`measure::coverage`) over all fires, over those whose recorded
//! flames fell (one or more over 80 units below the first), and over those only the simulated fire fell in. With
//! `--near`, the fires that start within 45 units of a spot instead: how many fell, and how many flames went down.
use anyhow::{Context, Result};
use glam::DVec3;
use nades_effects::measure::coverage;
use nades_scene::collider::Collider;
use nades_scene::fire::{FireKind, Flame};
use rayon::prelude::*;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

const MAPS: [&str; 7] = ["de_ancient", "de_anubis", "de_cache", "de_dust2", "de_inferno", "de_mirage", "de_nuke"];
const FELL: f64 = 80.0;

/// A fire's scores: recorded covered by simulated, the reverse, and the flames that fell in each.
type Row = (f64, f64, usize, usize);

struct Fire {
    kind: FireKind,
    det: DVec3,
    flames: Vec<Flame>,
}

fn fell(f: &[Flame]) -> usize {
    f.first().map_or(0, |a| f.iter().filter(|b| b.pos[2] < a.pos[2] - FELL).count())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let db = Connection::open(args.first().context("usage: fire_drops <export> [per-map]")?)?;
    let per: i64 = args.get(1).filter(|a| !a.starts_with("--")).map_or(Ok(1000), |v| v.parse())?;
    // --near <map>:<x>:<y>: the fires whose first flame lies within 45 units of a spot, each one's fallen flames
    let near: Option<(String, f64, f64)> = args.iter().position(|a| a == "--near").and_then(|i| args.get(i + 1)).map(|s| {
        let p: Vec<&str> = s.split(':').collect();
        (p[0].to_string(), p[1].parse().expect("x"), p[2].parse().expect("y"))
    });
    let packs = std::env::var_os("NADES_PACKS").map_or_else(|| Path::new(&std::env::var("HOME").unwrap_or_default()).join(".cache/nades/packs"), PathBuf::from);
    let mut all: Vec<(Vec<Fire>, Collider)> = Vec::new();
    for map in MAPS {
        let pack = nades_pack::Pack::open(&packs.join(format!("{map}.pack")))?;
        let collider = Collider::from_awmh(pack.collider().context("no collider")?).context("collider")?;
        let mut q = db.prepare(
            "select t.throw, t.grenade, t.det_x, t.det_y, t.det_z, t.detonate_tick from throws t join demos d using (demo)
             where d.map = ?1 and (select count(*) from flames f where f.throw = t.throw) >= 4
               and (select min(last_tick) from flames f where f.throw = t.throw) - t.detonate_tick > 4 * 64
             order by (t.throw * 2654435761) % 1000003 limit ?2",
        )?;
        let heads: Vec<(i64, String, DVec3, i64)> = q.query_map(rusqlite::params![map, per], |r| Ok((r.get(0)?, r.get(1)?, DVec3::new(r.get(2)?, r.get(3)?, r.get(4)?), r.get(5)?)))?.collect::<Result<_, _>>()?;
        let mut f = db.prepare("select x, y, z, first_tick, last_tick from flames where throw = ?1 order by slot")?;
        let mut fires = Vec::new();
        for (throw, grenade, det, tick) in heads {
            let flames: Vec<Flame> = f
                .query_map([throw], |r| Ok(Flame { pos: [r.get(0)?, r.get(1)?, r.get(2)?], normal: [0.0, 0.0, 1.0], start: (r.get::<_, i64>(3)? - tick) as f64 / 64.0, end: (r.get::<_, i64>(4)? - tick) as f64 / 64.0 }))?
                .collect::<Result<_, _>>()?;
            fires.push(Fire { kind: if grenade == "incendiary" { FireKind::Incendiary } else { FireKind::Molotov }, det, flames });
        }
        if let Some((m, x, y)) = &near {
            if m == map {
                let at: Vec<&Fire> = fires.iter().filter(|f| (f.flames[0].pos[0] - x).abs() < 45.0 && (f.flames[0].pos[1] - y).abs() < 45.0).collect();
                let mut counts: Vec<(usize, usize)> = at.iter().map(|f| (fell(&f.flames), fell(&nades_effects::fire_flames_of(f.kind, f.det, &collider)))).collect();
                counts.sort_unstable();
                let median = |v: &[usize]| v.get(v.len() / 2).copied().unwrap_or(0);
                let (mut r, mut s): (Vec<usize>, Vec<usize>) = counts.iter().copied().unzip();
                s.sort_unstable();
                r.sort_unstable();
                println!("{} fires near {map} {x} {y}: fell in {} recorded, {} simulated; flames below, median {} recorded, {} simulated", at.len(), r.iter().filter(|&&n| n > 0).count(), s.iter().filter(|&&n| n > 0).count(), median(&r), median(&s));
                println!("  simulated, a fire each: {s:?}");
            }
            continue;
        }
        all.push((fires, collider));
    }
    if near.is_none() {
        let mut step = [[[0usize; 26]; 2]; 2];
        for (fires, collider) in &all {
            for f in fires.iter() {
                let ki = usize::from(f.kind == FireKind::Incendiary);
                let sim = nades_effects::fire_flames_of(f.kind, f.det, collider);
                for (w, set) in [&f.flames, &sim].into_iter().enumerate() {
                    for k in 1..set.len() {
                        let d2 = |j: usize| (set[j].pos[0] - set[k].pos[0]).powi(2) + (set[j].pos[1] - set[k].pos[1]).powi(2);
                        let j = (0..k).min_by(|&a, &b| d2(a).total_cmp(&d2(b))).unwrap();
                        let d = set[j].pos[2] - set[k].pos[2];
                        if d >= 50.0 {
                            step[ki][w][(((d - 50.0) / 10.0) as usize).min(25)] += 1;
                        }
                    }
                }
            }
        }
        for ki in 0..2 {
            println!("{} step down from nearest earlier, 10-unit bins from 50:\n  rec {:?}\n  sim {:?}", ["molotov", "incendiary"][ki], step[ki][0], step[ki][1]);
        }
    }
    if near.is_some() {
        return Ok(());
    }
    println!("kind  fires  rec/sim all   | rec fell: n  rec/sim  sim also fell | sim fell alone: n  rec/sim | flames fallen rec/sim");
    {
        for kind in [FireKind::Molotov, FireKind::Incendiary] {
            let rows: Vec<Row> = all
                .iter()
                .flat_map(|(fires, collider)| {
                    fires.par_iter().filter(|f| f.kind == kind).map(|f| {
                        let sim = nades_effects::fire_flames_of(f.kind, f.det, collider);
                        (coverage(&f.flames, &sim, None).unwrap_or(0.0), coverage(&sim, &f.flames, None).unwrap_or(0.0), fell(&f.flames), fell(&sim))
                    }).collect::<Vec<_>>()
                })
                .collect();
            let mean = |v: Vec<f64>| if v.is_empty() { f64::NAN } else { v.iter().sum::<f64>() / v.len() as f64 };
            let pick = |keep: &dyn Fn(&Row) -> bool| {
                let s: Vec<_> = rows.iter().filter(|r| keep(r)).collect();
                (s.len(), mean(s.iter().map(|r| r.0).collect()), mean(s.iter().map(|r| r.1).collect()))
            };
            let a = pick(&|_| true);
            let b = pick(&|r| r.2 > 0);
            let both = rows.iter().filter(|r| r.2 > 0 && r.3 > 0).count();
            let c = pick(&|r| r.2 == 0 && r.3 > 0);
            println!(
                "{}  {:5}  {:.3}/{:.3}   | {:4}  {:.3}/{:.3}  {:4} | {:4}  {:.3}/{:.3} | {}/{}",
                if kind == FireKind::Molotov { "molo" } else { "inc " }, a.0, a.1, a.2, b.0, b.1, b.2, both, c.0, c.1, c.2,
                rows.iter().map(|r| r.2).sum::<usize>(), rows.iter().map(|r| r.3).sum::<usize>()
            );
        }
    }
    Ok(())
}

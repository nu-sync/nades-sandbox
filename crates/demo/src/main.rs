//! `nades-demo list <demo.dem>` lists a demo's grenade throws; `nades-demo scene <demo.dem> --throw <n>` writes one as
//! a scene file with its player's track, which `nades-sandbox --scene` and the MCP's video tools play.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use nades_control::scene::{Grenade, Side};
use nades_demo::{Demo, Thrown, scene_text};

const USAGE: &str = "usage:
  nades-demo list <demo.dem> [--player <name>] [--grenade <kind>] [--round <n>] [--json]
  nades-demo scene <demo.dem> --throw <n> [--before <seconds>] [--after <seconds>] [--out <scene.json>]

list prints every grenade thrown: its number, round and time, who threw it, and where it went off.
scene writes throw <n> as a scene file (to standard output without --out): the throw, and its player's track from
--before seconds (5) before the grenade leaves the hand until --after seconds (5) after it goes off.";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(command), Some(demo)) = (args.next(), args.next()) else { bail!("{USAGE}") };
    let (mut player, mut grenade, mut round, mut json, mut throw, mut before, mut after, mut out) = (None, None, None, false, None, 5.0, 5.0, None::<PathBuf>);
    while let Some(flag) = args.next() {
        let mut value = || args.next().with_context(|| format!("{flag} needs a value\n{USAGE}"));
        match flag.as_str() {
            "--player" => player = Some(value()?.to_lowercase()),
            "--grenade" => grenade = Some(Grenade::parse(&value()?).context("--grenade needs smoke, flash, he, molotov, incendiary or decoy")?),
            "--round" => round = Some(value()?.parse::<i32>().context("--round needs a number")?),
            "--json" => json = true,
            "--throw" => throw = Some(value()?.parse::<usize>().context("--throw needs a throw's number from `list`")?),
            "--before" => before = value()?.parse::<f64>().ok().filter(|s| (0.0..=30.0).contains(s)).context("--before needs 0–30 seconds")?,
            "--after" => after = value()?.parse::<f64>().ok().filter(|s| (0.0..=30.0).contains(s)).context("--after needs 0–30 seconds")?,
            "--out" => out = Some(value()?.into()),
            _ => bail!("unknown argument {flag}\n{USAGE}"),
        }
    }
    let demo = Demo::open(demo.as_ref())?;
    match command.as_str() {
        "list" => {
            let wanted = |t: &&Thrown| player.as_ref().is_none_or(|p| t.player.as_ref().is_some_and(|n| n.to_lowercase().contains(p))) && grenade.is_none_or(|g| t.grenade == g) && round.is_none_or(|r| t.round == Some(r));
            if !json {
                println!("{}: {} throws\nthrow  round   time  side  player          grenade    goes off at", demo.map, demo.throws.len());
            }
            for t in demo.throws.iter().filter(wanted) {
                let side = match t.side {
                    Some(Side::T) => "t",
                    Some(Side::Ct) => "ct",
                    None => "",
                };
                if json {
                    println!("{}", serde_json::json!({"throw": t.k, "map": demo.map, "round": t.round, "round_seconds": t.round_seconds, "side": side, "player": t.player, "grenade": t.grenade, "tick": t.tick, "detonation_tick": t.detonation_tick, "detonation": t.detonation}));
                } else {
                    let time = t.round_seconds.map(|s| format!("{}:{:02}", s.max(0.0) as u32 / 60, s.max(0.0) as u32 % 60)).unwrap_or_default();
                    let [x, y, z] = t.detonation;
                    println!("{:>5}  {:>5}  {:>5}  {:<6}{:<16}{:<11}{x:.0} {y:.0} {z:.0}", t.k, t.round.map(|r| r.to_string()).unwrap_or_default(), time, side, t.player.as_deref().unwrap_or("?"), t.grenade.name());
                }
            }
        }
        "scene" => {
            let scene = demo.scene(throw.with_context(|| format!("scene needs --throw <n>\n{USAGE}"))?, before, after)?;
            let (t, text) = (&scene.throws[0], scene_text(&scene));
            let track = t.player.as_ref().expect("a demo's throw has its track");
            let (from, to) = track.span().unwrap_or_default();
            eprintln!(
                "{}: {} on {}, {} samples from {from:.2} s to {to:+.2} s of the release, {:.2} s of flight, {} other throw(s) of the round on the map",
                t.label.as_deref().unwrap_or("throw"),
                t.movement.name(),
                scene.map,
                track.samples.len(),
                track.flight.last().map_or(0.0, |f| f[0]),
                scene.throws.len() - 1
            );
            match out {
                Some(path) => std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?,
                None => print!("{text}"),
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

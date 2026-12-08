//! `nades-demo` reads a CS2 demo's grenade throws and mid-round game states, writing Scene v3 JSON files that
//! `nades-sandbox --scene` and the MCP's video tools play.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use nades_control::scene::{Grenade, Side};
use nades_demo::{Demo, RoundWindow, Thrown, scene_text};

const USAGE: &str = "usage:
  nades-demo list <demo.dem> [--player <name>] [--grenade <kind>] [--round <n>] [--json]
  nades-demo scene <demo.dem> --throw <n> [--before <seconds>] [--after <seconds>] [--out <scene.json>]
  nades-demo rounds <demo.dem> [--json]
  nades-demo round <demo.dem> --round <n> [--at <sec> [--before <sec>] [--after <sec>]] [--from <sec> --to <sec>] [--spectate <player>] [--out <scene.json>]

list prints every grenade thrown: its number, round and time, who threw it, and where it went off.
scene writes throw <n> as a scene file (to standard output without --out): the throw, and its player's track from
--before seconds (5) before the grenade leaves the hand until --after seconds (5) after it goes off.
rounds lists every round's duration, score, winner/reason, utility counts, kills, and bomb plant time.
round writes round <n> (or a time window inside it, in seconds since freeze-end) as a Scene v3 file with all
overlapping throws, all 10 players' tracks (16 Hz, or 64 Hz for --spectate <player>), the bomb timeline, and round metadata.";

fn format_mmss(seconds: f64) -> String {
    let neg = seconds < 0.0;
    let s = seconds.abs().round() as u32;
    if neg { format!("-{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

fn side_str(s: Option<Side>) -> &'static str {
    match s {
        Some(Side::T) => "t",
        Some(Side::Ct) => "ct",
        None => "",
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(command), Some(demo_path)) = (args.next(), args.next()) else { bail!("{USAGE}") };
    let mut player = None;
    let mut grenade = None;
    let mut round = None;
    let mut json = false;
    let mut throw = None;
    let mut before: Option<f64> = None;
    let mut after: Option<f64> = None;
    let mut at: Option<f64> = None;
    let mut from: Option<f64> = None;
    let mut to: Option<f64> = None;
    let mut spectate: Option<String> = None;
    let mut out = None::<PathBuf>;

    while let Some(flag) = args.next() {
        let mut value = || args.next().with_context(|| format!("{flag} needs a value\n{USAGE}"));
        match flag.as_str() {
            "--player" => player = Some(value()?.to_lowercase()),
            "--grenade" => grenade = Some(Grenade::parse(&value()?).context("--grenade needs smoke, flash, he, molotov, incendiary or decoy")?),
            "--round" => round = Some(value()?.parse::<i32>().context("--round needs a number")?),
            "--json" => json = true,
            "--throw" => throw = Some(value()?.parse::<usize>().context("--throw needs a throw's number from `list`")?),
            "--before" => before = Some(value()?.parse::<f64>().ok().filter(|s| s.is_finite() && (0.0..=60.0).contains(s)).context("--before needs 0–60 seconds")?),
            "--after" => after = Some(value()?.parse::<f64>().ok().filter(|s| s.is_finite() && (0.0..=60.0).contains(s)).context("--after needs 0–60 seconds")?),
            "--at" => at = Some(value()?.parse::<f64>().ok().filter(|s| s.is_finite() && (-30.0..=200.0).contains(s)).context("--at needs a round time in seconds (-30 to 200)")?),
            "--from" => from = Some(value()?.parse::<f64>().ok().filter(|s| s.is_finite() && (-30.0..=200.0).contains(s)).context("--from needs a round time in seconds (-30 to 200)")?),
            "--to" => to = Some(value()?.parse::<f64>().ok().filter(|s| s.is_finite() && (-30.0..=200.0).contains(s)).context("--to needs a round time in seconds (-30 to 200)")?),
            "--spectate" => spectate = Some(value()?),
            "--out" => out = Some(value()?.into()),
            _ => bail!("unknown argument {flag}\n{USAGE}"),
        }
    }

    let demo = Demo::open(demo_path.as_ref())?;
    match command.as_str() {
        "list" => {
            let wanted = |t: &&Thrown| {
                player.as_ref().is_none_or(|p| t.player.as_ref().is_some_and(|n| n.to_lowercase().contains(p)))
                    && grenade.is_none_or(|g| t.grenade == g)
                    && round.is_none_or(|r| t.round == Some(r))
            };
            if !json {
                println!("{}: {} throws\nthrow  round   time  side  player          grenade    goes off at", demo.map, demo.throws.len());
            }
            for t in demo.throws.iter().filter(wanted) {
                let s = side_str(t.side);
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "throw": t.k,
                            "map": demo.map,
                            "round": t.round,
                            "round_seconds": t.round_seconds,
                            "side": s,
                            "player": t.player,
                            "grenade": t.grenade,
                            "tick": t.tick,
                            "detonation_tick": t.detonation_tick,
                            "detonation": t.detonation,
                            "effect_duration": t.effect_duration,
                            "ignites": t.ignites,
                        })
                    );
                } else {
                    let time = t.round_seconds.map(format_mmss).unwrap_or_default();
                    let [x, y, z] = t.detonation;
                    println!("{:>5}  {:>5}  {:>5}  {:<6}{:<16}{:<11}{x:.0} {y:.0} {z:.0}", t.k, t.round.map(|r| r.to_string()).unwrap_or_default(), time, s, t.player.as_deref().unwrap_or("?"), t.grenade.name());
                }
            }
        }
        "scene" => {
            let before = before.unwrap_or(5.0);
            let after = after.unwrap_or(5.0);
            if before > 30.0 || after > 30.0 {
                bail!("scene --before and --after take 0–30 seconds");
            }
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
        "rounds" => {
            let summaries = demo.rounds_summary()?;
            if !json {
                let non_knife = summaries.iter().filter(|r| !r.knife).count();
                let teams = summaries
                    .iter()
                    .find_map(|r| Some(format!(" ({} vs {})", r.t_team.as_deref()?, r.ct_team.as_deref()?)))
                    .unwrap_or_default();
                println!("{}: {non_knife} rounds{teams}\nround    dur   score  win  reason           smk fire  fl  he  kills  plant", demo.map);
            }
            for r in &summaries {
                let win = side_str(r.winner);
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "map": demo.map,
                            "round": r.round,
                            "knife": r.knife,
                            "start_tick": r.start_tick,
                            "freeze_end_tick": r.freeze_end_tick,
                            "end_tick": r.end_tick,
                            "duration": r.duration,
                            "winner": win,
                            "reason": r.reason,
                            "t_score": r.t_score,
                            "ct_score": r.ct_score,
                            "t_team": r.t_team,
                            "ct_team": r.ct_team,
                            "smokes": r.smokes,
                            "fires": r.fires,
                            "flashes": r.flashes,
                            "hes": r.hes,
                            "kills": r.kills,
                            "bomb_plant_seconds": r.bomb_plant_seconds,
                            "bomb_site": r.bomb_site,
                        })
                    );
                } else {
                    let rlabel = if r.knife { format!("{}*", r.round) } else { r.round.to_string() };
                    let score = match (r.t_score, r.ct_score) {
                        (Some(t), Some(ct)) => format!("{t:>2}-{ct:<2}"),
                        _ => "  -  ".to_string(),
                    };
                    let plant = match (r.bomb_plant_seconds, r.bomb_site.as_deref()) {
                        (Some(s), Some(site)) => format!("{:.1}s ({site})", s),
                        (Some(s), None) => format!("{:.1}s", s),
                        _ => "-".to_string(),
                    };
                    println!(
                        "{:>5}  {:>5.1}s  {:>5}  {:<3}  {:<16} {:>3} {:>4} {:>3} {:>3} {:>6}  {plant}",
                        rlabel, r.duration, score, win, r.reason, r.smokes, r.fires, r.flashes, r.hes, r.kills
                    );
                }
            }
        }
        "round" => {
            let round_num = round.with_context(|| format!("round needs --round <n>\n{USAGE}"))?;
            if at.is_some() && (from.is_some() || to.is_some()) {
                bail!("use either --at or --from/--to, not both\n{USAGE}");
            }
            let window = match (at, from, to) {
                (Some(at_sec), None, None) => RoundWindow::Around { at: at_sec, before: before.unwrap_or(8.0), after: after.unwrap_or(6.0) },
                (None, Some(s0), Some(s1)) => RoundWindow::Range { from: s0, to: s1 },
                (None, None, None) => RoundWindow::Full,
                _ => bail!("--from and --to must be given together\n{USAGE}"),
            };
            let (scene, report) = demo.round_scene_with_spectate(round_num, window, spectate.as_deref())?;
            let text = scene_text(&scene);
            let meta = scene.round.as_ref();
            let score_info = meta
                .and_then(|m| match (m.t_team.as_deref(), m.t_score, m.ct_score, m.ct_team.as_deref()) {
                    (Some(t), Some(ts), Some(cts), Some(ct)) => Some(format!(" ({t} {ts}-{cts} {ct})")),
                    (_, Some(ts), Some(cts), _) => Some(format!(" (T {ts}-{cts} CT)")),
                    _ => None,
                })
                .unwrap_or_default();
            eprintln!(
                "{} round {}{}: {} throw(s), {} player(s), {} bomb sample(s), {} kill(s), {} shot(s)",
                scene.map,
                report.round,
                score_info,
                scene.throws.len(),
                scene.players.len(),
                scene.bomb.len(),
                scene.kills.len(),
                scene.shots.len()
            );
            if let (Some(name), Some(count)) = (&report.spectate_player, report.spectate_samples) {
                eprintln!("spectate: {name} ({count} samples at high rate)");
            }
            let peak = report.peak_scene_t.map(|p| format!(", peak at scene t={p:.2} s")).unwrap_or_default();
            eprintln!(
                "window: scene t={:.2}..{:.2} s (round {}..{}){}",
                report.window_start_scene_t,
                report.window_end_scene_t,
                format_mmss(report.from_round_seconds),
                format_mmss(report.to_round_seconds),
                peak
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

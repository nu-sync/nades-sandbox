//! A CS2 demo's grenade throws and full mid-round game states as Scene v3 files (S66):
//! - `Demo::scene` writes one throw with its player's high-frequency POV track (eye, hands, held items, inputs, flight).
//! - `Demo::rounds_summary` summarizes every round (duration, winner, score, teams, utility, kills, bomb plant).
//! - `Demo::round_scene` writes a round or time window as a Scene v3 file with all overlapping throws, all 10 players'
//!   world tracks (16 Hz + state transitions), bomb timeline, and round metadata.
//!
//! nades-sandbox plays the scene; it reads no demo itself (S31).
//!
//! A demo records every tick's entities, not the keys: forward, back, left and right are read from which way the
//! player moves against their view, jump from the pawn's last jump, crouch and walk from its movement state, and the
//! mouse buttons from the grenade in the hand (its pin pulled, and its throw strength: 1 left, 0 right, between both).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use awpy::{EventDatasetSelection, Parser};
use nades_control::scene::{
    BombSample, BombState, Click, Grenade, Input, KillEvent, MAX_BOMB_SAMPLES, MAX_EFFECT_DURATION, MAX_KILLS, MAX_PLAYERS, MAX_SAMPLES, MAX_SHOTS, MAX_START, MAX_THROWS, Movement, PlayerSample,
    PlayerTrack, PlayerUtility, RoundMeta, STANDING_EYE, Scene, ScenePlayer, SceneThrow, ShotEvent, Side, ViewModel, WorldPlayerSample,
};

/// One grenade thrown in a demo.
#[derive(Debug, Clone, PartialEq)]
pub struct Thrown {
    /// Its number among the demo's throws, in the order they were thrown.
    pub k: usize,
    pub grenade: Grenade,
    pub player: Option<String>,
    pub steamid: Option<u64>,
    pub side: Option<Side>,
    /// The round it was thrown in, and seconds into it (from the end of the freeze time).
    pub round: Option<i32>,
    pub round_seconds: Option<f64>,
    /// Index into `Demo::rounds`, disambiguating knife rounds that share round number 1.
    round_index: Option<usize>,
    /// The tick the grenade left the hand (its projectile's first), and the tick and place it went off: a smoke's
    /// cloud, a fire's start, a flash's or HE's last tick, where a decoy came to rest.
    pub tick: i32,
    pub detonation_tick: i32,
    pub detonation: [f64; 3],
    /// Recorded effect lifetime after detonation in seconds (fire burn duration or smoke cloud duration), when observed.
    pub effect_duration: Option<f64>,
    /// Whether a molotov/incendiary ignited a ground fire (`Some(false)` when it expired mid-air or hit a smoke).
    pub ignites: Option<bool>,
    /// Where the grenade was at each tick from leaving the hand until it went off.
    flight: Vec<(i32, [f64; 3])>,
}

impl Thrown {
    /// Last tick at which this throw's projectile or effect is still relevant on the map.
    fn effect_end_tick(&self, tick_seconds: f64) -> i32 {
        let extra = if self.ignites == Some(false) {
            0.0
        } else if let Some(dur) = self.effect_duration {
            dur
        } else {
            match self.grenade {
                Grenade::Smoke => SMOKE_LASTS,
                Grenade::Molotov | Grenade::Incendiary => FIRE_LASTS,
                Grenade::He => HE_OVERLAP_SECONDS,
                Grenade::Flash => FLASH_OVERLAP_SECONDS,
                Grenade::Decoy => 1.0,
            }
        };
        self.detonation_tick + (extra / tick_seconds).ceil() as i32
    }
}

/// Networked `m_bIsIncGrenade` flag indexed by `(entity_id, entity_serial)`.
type IncendiaryFlags = HashMap<(i32, u32), bool>;

/// Deduplication key for bomb state transitions during a round entity pass.
#[derive(PartialEq, Eq)]
struct BombStateKey {
    state: BombState,
    carrier: Option<String>,
    site: Option<String>,
    defuser: Option<String>,
    defuse_length_ms: Option<u32>,
}

/// One tick's resolved bomb observation before downsampling into [`BombSample`].
struct BombObservation {
    pos: [f64; 3],
    state: BombState,
    carrier: Option<String>,
    site: Option<String>,
    defuser: Option<String>,
    defuse_length: Option<f64>,
    defuse_remaining: Option<f64>,
}

/// Team score, clan name, and round-time snapshot captured at the start of a round.
#[derive(Debug, Clone, Default)]
struct RoundSnapshot {
    t_score: Option<u32>,
    ct_score: Option<u32>,
    t_team: Option<String>,
    ct_team: Option<String>,
    round_time: Option<f64>,
}

/// Summary of one round in a demo (for `nades-demo rounds`).
#[derive(Debug, Clone, PartialEq)]
pub struct RoundSummary {
    pub round: i32,
    pub knife: bool,
    pub start_tick: Option<i32>,
    pub freeze_end_tick: Option<i32>,
    pub end_tick: i32,
    /// Duration in seconds from freeze-end (falling back to start) to round end.
    pub duration: f64,
    pub winner: Option<Side>,
    pub reason: String,
    pub t_score: Option<u32>,
    pub ct_score: Option<u32>,
    pub t_team: Option<String>,
    pub ct_team: Option<String>,
    pub smokes: usize,
    pub fires: usize,
    pub flashes: usize,
    pub hes: usize,
    pub kills: usize,
    pub bomb_plant_seconds: Option<f64>,
    pub bomb_site: Option<String>,
}

/// Time window selection for [`Demo::round_scene`], in round seconds since freeze-end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RoundWindow {
    /// Full round from freeze-end (`0.0`) to round end.
    Full,
    /// Explicit `[from, to]` window in round seconds.
    Range { from: f64, to: f64 },
    /// Window centered around `at` (`[at - before, at + after]`) in round seconds.
    Around { at: f64, before: f64, after: f64 },
}

/// Timing and metadata report returned alongside a round [`Scene`].
#[derive(Debug, Clone, PartialEq)]
pub struct RoundSceneReport {
    pub round: i32,
    pub window_start_scene_t: f64,
    pub window_end_scene_t: f64,
    pub peak_scene_t: Option<f64>,
    pub from_round_seconds: f64,
    pub to_round_seconds: f64,
    pub at_round_seconds: Option<f64>,
    /// Matched player exported at high frequency (64 Hz) when `--spectate` was requested.
    pub spectate_player: Option<String>,
    /// Sample count emitted for `spectate_player`.
    pub spectate_samples: Option<usize>,
}

/// A demo opened for its throws and rounds.
pub struct Demo {
    parser: Parser,
    pub map: String,
    /// Seconds a tick.
    pub tick_seconds: f64,
    pub rounds: Vec<awpy::Round>,
    round_snapshots: Vec<RoundSnapshot>,
    pub throws: Vec<Thrown>,
}

fn side(name: Option<&str>) -> Option<Side> {
    match name? {
        "terrorist" => Some(Side::T),
        "counter-terrorist" => Some(Side::Ct),
        _ => None,
    }
}

fn team_side(team_num: i64) -> Option<Side> {
    match team_num {
        2 => Some(Side::T),
        3 => Some(Side::Ct),
        _ => None,
    }
}

fn round_dp(v: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (v * scale).round() / scale
}

fn round_f32(v: f32, places: i32) -> f32 {
    let scale = 10f32.powi(places);
    (v * scale).round() / scale
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn round_ref_tick(r: &awpy::Round) -> i32 {
    r.freeze_end_tick.or(r.start_tick).unwrap_or(r.end_tick)
}

fn round_contains_tick(r: &awpy::Round, tick: i32) -> bool {
    let start = r.start_tick.or(r.freeze_end_tick).unwrap_or(i32::MIN);
    match r.official_end_tick {
        Some(off_end) => tick >= start && tick < off_end,
        None => tick >= start && tick <= r.end_tick,
    }
}

fn sq_dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    dx * dx + dy * dy + dz * dz
}

/// Resolve an entity's world coordinates from its `m_vecOrigin` cell/offset keys, returning `None` when the offset is
/// absent (instead of silently falling back to `cell_to_world(0, 0) = -16384`).
fn entity_world_pos(e: &awpy::Entity, cell: [Option<u64>; 3], offset: [Option<u64>; 3]) -> Option<[f64; 3]> {
    if !offset[0].is_some_and(|k| e.fields.contains_key(&k)) {
        return None;
    }
    let p = e.world_position(cell, offset).map(f64::from);
    p.iter().all(|v| v.is_finite() && v.abs() <= 65_536.0).then_some(p)
}

fn origin_keys(ser: Option<&awpy::Serializer>) -> ([Option<u64>; 3], [Option<u64>; 3]) {
    let of = |axis: &str| ser.and_then(|s| s.resolve_field_key(&format!("CBodyComponent.m_skeletonInstance.m_vecOrigin.{axis}")));
    (["m_cellX", "m_cellY", "m_cellZ"].map(of), ["m_vecX", "m_vecY", "m_vecZ"].map(of))
}

/// Stable player identity key across ticks (SteamID for humans, controller name for bots).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PlayerKey {
    Steam(u64),
    Bot(String),
}

impl PlayerKey {
    fn from_parts(steamid: Option<u64>, name: Option<&str>) -> Option<Self> {
        match steamid {
            Some(id) if id != 0 => Some(Self::Steam(id)),
            _ => name.filter(|n| !n.is_empty()).map(|n| Self::Bot(n.to_string())),
        }
    }
}

/// Aligns a projectile's recorded flight samples to end cleanly at `(detonation_tick, detonation)`.
fn align_flight_endpoint(flight: &mut Vec<(i32, [f64; 3])>, detonation_tick: i32, detonation: [f64; 3]) {
    if let Some(&(last_tick, _)) = flight.last() {
        if last_tick < detonation_tick {
            flight.push((detonation_tick, detonation));
        } else if last_tick == detonation_tick
            && let Some((_, pos)) = flight.last_mut()
        {
            *pos = detonation;
        }
    } else {
        flight.push((detonation_tick, detonation));
    }
}

/// Classify a `CMolotovProjectile` using its networked `m_bIsIncGrenade` flag when observed, falling back to side.
fn classify_fire_grenade(is_inc_field: Option<bool>, thrower_side: Option<Side>) -> Grenade {
    match is_inc_field {
        Some(true) => Grenade::Incendiary,
        Some(false) => Grenade::Molotov,
        None => match thrower_side {
            Some(Side::Ct) => Grenade::Incendiary,
            _ => Grenade::Molotov,
        },
    }
}

impl Demo {
    pub fn open(path: &Path) -> Result<Self> {
        let parser = Parser::from_file(path).with_context(|| format!("opening {}", path.display()))?;
        let map = parser.file_header()?.map_name.filter(|m| !m.is_empty()).context("the demo names no map")?;
        let tick_seconds = f64::from(parser.parse_init()?.tick_interval());
        let rounds = parser.rounds()?;
        // Single entity pass for all grenade trajectories, fires, and smokes.
        let proj = parser.projectiles()?;

        // Lightweight pass over just CMolotovProjectile + CCSTeam + CCSGameRulesProxy to read `m_bIsIncGrenade`
        // (distinguishing CT incendiaries from T molotovs accurately, even on picked-up grenades) and per-round
        // live team scores / clan names / round clock duration.
        let (is_incendiary, round_snapshots) = Self::scan_molotov_and_round_meta(&parser, &rounds)?;

        // Group grenade projectile samples by (entity_id, entity_serial, start_tick) in tick order.
        let mut flights: Vec<Vec<&awpy::Grenade>> = Vec::new();
        let mut index: HashMap<(i32, u32, i32), usize> = HashMap::new();
        for s in &proj.grenades {
            let key = (s.entity_id, s.entity_serial, s.start_tick);
            let k = *index.entry(key).or_insert_with(|| {
                flights.push(Vec::new());
                flights.len() - 1
            });
            flights[k].push(s);
        }
        flights.sort_by_key(|f| f[0].start_tick);

        let mut used_fires = vec![false; proj.fires.len()];
        let mut used_smokes = vec![false; proj.smokes.len()];
        let mut throws: Vec<Thrown> = Vec::new();

        for flight in &flights {
            let first = flight[0];
            let thrower_side = side(first.thrower_side.as_deref());
            let Some(raw_grenade) = Grenade::parse(&first.grenade_type) else { continue };
            let grenade = match raw_grenade {
                Grenade::Molotov | Grenade::Incendiary => classify_fire_grenade(is_incendiary.get(&(first.entity_id, first.entity_serial)).copied(), thrower_side),
                other => other,
            };
            let place = |s: &awpy::Grenade| [f64::from(s.x), f64::from(s.y), f64::from(s.z)];
            let key = (first.entity_id, first.entity_serial, first.start_tick);
            let last = *flight.last().expect("a flight has a sample");
            let flight_end = last.end_tick.max(last.tick);

            let (detonation_tick, detonation, effect_duration, ignites) = match grenade {
                Grenade::Smoke => {
                    let matched = proj
                        .smokes
                        .iter()
                        .enumerate()
                        .filter(|(i, s)| !used_smokes[*i] && (s.entity_id, s.entity_serial) == (key.0, key.1) && s.start_tick >= key.2)
                        .min_by_key(|(_, s)| s.start_tick);
                    if let Some((si, s)) = matched {
                        used_smokes[si] = true;
                        let dur = (f64::from((s.end_tick - s.start_tick).max(0)) * tick_seconds).clamp(0.0, MAX_EFFECT_DURATION);
                        let effect_duration = (s.end_tick > s.start_tick).then(|| round_dp(dur, 3));
                        (s.start_tick, [f64::from(s.x), f64::from(s.y), f64::from(s.z)], effect_duration, None)
                    } else {
                        // Smoke never deployed (e.g. round ended mid-flight): suppress phantom cloud.
                        (flight_end, place(last), Some(0.0), None)
                    }
                }
                Grenade::Molotov | Grenade::Incendiary => {
                    let last_pos = place(last);
                    let matched = proj
                        .fires
                        .iter()
                        .enumerate()
                        .filter(|(i, f)| {
                            !used_fires[*i]
                                && ((first.thrower_steamid.is_some() && f.thrower_steamid == first.thrower_steamid)
                                    || (first.thrower_steamid.is_none() && f.thrower_name == first.thrower_name))
                                && (key.2..=flight_end + 24).contains(&f.start_tick)
                        })
                        .min_by(|(_, a), (_, b)| {
                            (a.start_tick - flight_end)
                                .abs()
                                .cmp(&(b.start_tick - flight_end).abs())
                                .then_with(|| sq_dist(last_pos, [f64::from(a.x), f64::from(a.y), f64::from(a.z)]).total_cmp(&sq_dist(last_pos, [f64::from(b.x), f64::from(b.y), f64::from(b.z)])))
                        });
                    if let Some((fi, f)) = matched {
                        used_fires[fi] = true;
                        let dur = (f64::from((f.end_tick - f.start_tick).max(0)) * tick_seconds).clamp(0.0, MAX_EFFECT_DURATION);
                        (f.start_tick, [f64::from(f.x), f64::from(f.y), f64::from(f.z)], Some(round_dp(dur, 3)), None)
                    } else {
                        // Popped mid-air or hit an active smoke: flight renders, no ground fire spawns.
                        (flight_end, last_pos, None, Some(false))
                    }
                }
                // where it stopped moving
                Grenade::Decoy => {
                    let (dt, dp) = flight.iter().rev().take_while(|s| place(s) == place(last)).last().copied().map_or((last.tick, place(last)), |s| (s.tick, place(s)));
                    (dt, dp, None, None)
                }
                Grenade::Flash | Grenade::He => (last.tick, place(last), None, None),
            };

            let mut recorded: Vec<(i32, [f64; 3])> = Vec::with_capacity(flight.len() + 1);
            for s in flight.iter().filter(|s| s.tick <= detonation_tick) {
                if recorded.last().is_none_or(|&(prev_t, _)| s.tick > prev_t) {
                    recorded.push((s.tick, place(s)));
                }
            }
            if matches!(grenade, Grenade::Smoke | Grenade::Molotov | Grenade::Incendiary) {
                align_flight_endpoint(&mut recorded, detonation_tick, detonation);
            }

            let round_entry = rounds.iter().enumerate().find(|(_, r)| round_contains_tick(r, key.2));
            throws.push(Thrown {
                k: 0,
                grenade,
                player: first.thrower_name.clone(),
                steamid: first.thrower_steamid,
                side: thrower_side,
                round: round_entry.map(|(_, r)| r.round_num),
                round_seconds: round_entry.and_then(|(_, r)| r.freeze_end_tick.or(r.start_tick)).map(|f| f64::from(key.2 - f) * tick_seconds),
                round_index: round_entry.map(|(idx, _)| idx),
                tick: key.2,
                detonation_tick,
                detonation,
                effect_duration,
                ignites,
                flight: recorded,
            });
        }
        throws.sort_by_key(|t| t.tick);
        for (k, t) in throws.iter_mut().enumerate() {
            t.k = k;
        }
        Ok(Self { parser, map, tick_seconds, rounds, round_snapshots, throws })
    }

    /// Tiny 3-class pass (`CMolotovProjectile`, `CCSTeam`, `CCSGameRulesProxy`) collecting `m_bIsIncGrenade` per
    /// molotov/incendiary projectile and live score / team clan / round-time snapshots at each round's freeze-end.
    fn scan_molotov_and_round_meta(parser: &Parser, rounds: &[awpy::Round]) -> Result<(IncendiaryFlags, Vec<RoundSnapshot>)> {
        let mut is_incendiary: HashMap<(i32, u32), bool> = HashMap::new();
        let mut snapshots = vec![RoundSnapshot::default(); rounds.len()];
        let mut targets: Vec<(i32, usize)> = rounds.iter().enumerate().map(|(i, r)| (round_ref_tick(r), i)).collect();
        targets.sort_by_key(|&(t, _)| t);
        let mut next_target = 0usize;

        let classes: HashSet<&str> = ["CMolotovProjectile", "CCSTeam", "CCSGameRulesProxy"].into_iter().collect();
        let mut keys_resolved = false;
        let mut inc_key: Option<u64> = None;
        let mut team_num_key: Option<u64> = None;
        let mut team_score_key: Option<u64> = None;
        let mut team_clan_key: Option<u64> = None;
        let mut round_time_key: Option<u64> = None;

        parser.run_to_end_filtered(&classes, |ctx| {
            if !keys_resolved {
                inc_key = ctx.serializers().get("CMolotovProjectile").and_then(|s| s.resolve_field_key("m_bIsIncGrenade"));
                if let Some(ts) = ctx.serializers().get("CCSTeam") {
                    team_num_key = ts.resolve_field_key("m_iTeamNum");
                    team_score_key = ts.resolve_field_key("m_iScore");
                    team_clan_key = ts.resolve_field_key("m_szClanTeamname");
                }
                round_time_key = ctx.serializers().get("CCSGameRulesProxy").and_then(|s| s.resolve_field_key("m_pGameRules.m_iRoundTime"));
                keys_resolved = true;
            }
            let tick = ctx.tick();
            if inc_key.is_some() {
                for (_, e) in ctx.entities().iter() {
                    if e.active && e.class_name.as_ref() == "CMolotovProjectile" {
                        let entry = is_incendiary.entry((e.index, e.serial)).or_insert(false);
                        if e.get_bool(inc_key) {
                            *entry = true;
                        }
                    }
                }
            }
            while next_target < targets.len() && tick >= targets[next_target].0 {
                let r_idx = targets[next_target].1;
                let snap = &mut snapshots[r_idx];
                for (_, e) in ctx.entities().iter() {
                    if !e.active {
                        continue;
                    }
                    match e.class_name.as_ref() {
                        "CCSTeam" => {
                            let team = e.get_i64(team_num_key);
                            let score = u32::try_from(e.get_i64(team_score_key)).ok();
                            let clan = e.get_string(team_clan_key).filter(|c| !c.is_empty()).map(|c| truncate_chars(&c, 64));
                            match team {
                                2 => {
                                    snap.t_score = score;
                                    if clan.is_some() {
                                        snap.t_team = clan;
                                    }
                                }
                                3 => {
                                    snap.ct_score = score;
                                    if clan.is_some() {
                                        snap.ct_team = clan;
                                    }
                                }
                                _ => {}
                            }
                        }
                        "CCSGameRulesProxy" => {
                            let rt = e.get_i64(round_time_key);
                            if (1..=600).contains(&rt) {
                                snap.round_time = Some(rt as f64);
                            }
                        }
                        _ => {}
                    }
                }
                next_target += 1;
            }
        })?;
        Ok((is_incendiary, snapshots))
    }

    /// Decode only the keyframe segment covering `[from_tick, to_tick]` (falling back to a full pass if ticks regress).
    fn run_window_filtered(&self, from_tick: i32, to_tick: i32, classes: &HashSet<&str>, mut on_tick: impl FnMut(&awpy::Context)) -> Result<()> {
        let fps = self.parser.full_packet_offsets()?;
        let monotonic = fps.windows(2).all(|w| w[1].1 >= w[0].1);
        if monotonic {
            let start = fps.iter().rfind(|&&(_, t)| t <= from_tick).map(|&(off, _)| off);
            self.parser.decode_segment(start, to_tick.saturating_add(1), classes, |ctx| {
                let tick = ctx.tick();
                if tick >= from_tick && tick <= to_tick {
                    on_tick(ctx);
                }
            })?;
        } else {
            self.parser.run_to_end_filtered(classes, |ctx| {
                let tick = ctx.tick();
                if tick >= from_tick && tick <= to_tick {
                    on_tick(ctx);
                }
            })?;
        }
        Ok(())
    }

    /// Summarize every round in the demo: duration, winner/reason, scores, team names, utility counts, kills, and bomb plant.
    pub fn rounds_summary(&self) -> Result<Vec<RoundSummary>> {
        let events = self.parser.event_datasets_selected(EventDatasetSelection { kills: true, bomb: true, ..Default::default() })?;
        let mut summaries = Vec::with_capacity(self.rounds.len());
        for (idx, r) in self.rounds.iter().enumerate() {
            let ref_tick = round_ref_tick(r);
            let duration = round_dp((f64::from((r.end_tick - ref_tick).max(0)) * self.tick_seconds).max(0.0), 2);
            let (mut smokes, mut fires, mut flashes, mut hes) = (0, 0, 0, 0);
            for t in self.throws.iter().filter(|t| t.round_index == Some(idx)) {
                match t.grenade {
                    Grenade::Smoke => smokes += 1,
                    Grenade::Molotov | Grenade::Incendiary => fires += 1,
                    Grenade::Flash => flashes += 1,
                    Grenade::He => hes += 1,
                    Grenade::Decoy => {}
                }
            }
            let kills = events.kills.iter().filter(|k| round_contains_tick(r, k.tick)).count();
            let plant = events.bomb.iter().find(|b| b.event == "finish_plant" && round_contains_tick(r, b.tick));
            let bomb_plant_seconds = plant.map(|b| round_dp(f64::from(b.tick - ref_tick) * self.tick_seconds, 2));
            let bomb_site = plant.and_then(|b| b.bombsite.clone());
            let snap = self.round_snapshots.get(idx);
            summaries.push(RoundSummary {
                round: r.round_num,
                knife: r.is_knife_round,
                start_tick: r.start_tick,
                freeze_end_tick: r.freeze_end_tick,
                end_tick: r.end_tick,
                duration,
                winner: side(Some(r.winner_side.as_str())),
                reason: r.reason_name.clone(),
                t_score: snap.and_then(|s| s.t_score),
                ct_score: snap.and_then(|s| s.ct_score),
                t_team: snap.and_then(|s| s.t_team.clone()),
                ct_team: snap.and_then(|s| s.ct_team.clone()),
                smokes,
                fires,
                flashes,
                hes,
                kills,
                bomb_plant_seconds,
                bomb_site,
            });
        }
        Ok(summaries)
    }

    /// Export round `round_num` (or a window inside it) as a Scene v3 file with all overlapping throws, all 10 players'
    /// world tracks (16 Hz + state changes), bomb timeline, and round metadata.
    pub fn round_scene(&self, round_num: i32, window: RoundWindow) -> Result<(Scene, RoundSceneReport)> {
        self.round_scene_with_spectate(round_num, window, None)
    }

    /// Export round `round_num` (or a window inside it) as a Scene v3 file; when `spectate` is `Some(query)`,
    /// exports the matching player's pose track at full tick rate (64 Hz on 64-tick demos, stepping automatically
    /// only if a very long round would exceed [`MAX_SAMPLES`]) while keeping all other players at 16 Hz.
    pub fn round_scene_with_spectate(&self, round_num: i32, window: RoundWindow, spectate: Option<&str>) -> Result<(Scene, RoundSceneReport)> {
        // Prefer non-knife rounds so a knife round numbered 1 never shadows live Round 1.
        let (round_idx, round) = self
            .rounds
            .iter()
            .enumerate()
            .find(|(_, r)| !r.is_knife_round && r.round_num == round_num)
            .or_else(|| self.rounds.iter().enumerate().find(|(_, r)| r.round_num == round_num))
            .with_context(|| format!("the demo has no round {round_num} (available: 1–{})", self.rounds.iter().filter(|r| !r.is_knife_round).count()))?;

        let ticks = |seconds: f64| (seconds / self.tick_seconds).round() as i32;
        let ref_tick = round_ref_tick(round);
        let round_floor_tick = round.start_tick.unwrap_or(ref_tick);
        let round_ceil_tick = round.official_end_tick.map_or(round.end_tick, |o| o.saturating_sub(1).max(round.end_tick));

        let (req_from_sec, req_to_sec, req_at_sec) = match window {
            RoundWindow::Full => {
                let default_end = (round.end_tick + ticks(2.0)).min(round_ceil_tick);
                let dur = (f64::from((default_end - ref_tick).max(1)) * self.tick_seconds).min(MAX_START);
                (0.0, dur, None)
            }
            RoundWindow::Range { from, to } => {
                if !from.is_finite() || !to.is_finite() || to <= from {
                    bail!("--from ({from}) must be less than --to ({to})");
                }
                (from, to, None)
            }
            RoundWindow::Around { at, before, after } => {
                if !at.is_finite() || !before.is_finite() || !after.is_finite() {
                    bail!("--at/--before/--after must be finite seconds");
                }
                ((at - before).max(0.0), at + after, Some(at))
            }
        };

        let mut window_start_tick = (ref_tick + ticks(req_from_sec)).max(round_floor_tick);
        let mut window_end_tick = (ref_tick + ticks(req_to_sec)).min(round_ceil_tick);
        if window_end_tick < window_start_tick {
            window_start_tick = window_start_tick.min(round_ceil_tick);
            window_end_tick = round_ceil_tick;
        }
        let max_span_ticks = (MAX_START / self.tick_seconds).floor() as i32;
        if window_end_tick - window_start_tick > max_span_ticks {
            window_end_tick = window_start_tick + max_span_ticks;
        }

        // All throws of this round that are in flight or whose effect overlaps [window_start_tick, window_end_tick].
        let mut included: Vec<&Thrown> = self
            .throws
            .iter()
            .filter(|t| t.round_index == Some(round_idx) && !t.flight.is_empty() && t.tick <= window_end_tick && t.effect_end_tick(self.tick_seconds) >= window_start_tick)
            .take(MAX_THROWS)
            .collect();

        // Set origin_tick so every included throw has start >= 0.0, while keeping clock_offset >= -30 s and span <= MAX_START.
        let min_clock_origin = ref_tick - ticks(30.0);
        let earliest_throw = included.iter().map(|t| t.tick).min();
        let mut origin_tick = earliest_throw.map_or(window_start_tick, |t| t.min(window_start_tick)).max(min_clock_origin);
        if window_end_tick - origin_tick > max_span_ticks {
            // Keep the requested window intact up to MAX_START by clamping origin_tick if an ancient throw exceeded 200 s.
            origin_tick = (window_end_tick - max_span_ticks).min(window_start_tick);
        }
        included.retain(|t| t.tick >= origin_tick);
        let scene_t = |tick: i32| round_dp(f64::from(tick - origin_tick) * self.tick_seconds, 4);

        // One parallel pass for kills, damages, bomb events, blinds, and gunfire shots.
        let events = self.parser.event_datasets_selected(EventDatasetSelection { kills: true, damages: true, bomb: true, blinds: true, shots: true })?;
        let round_kills: Vec<&awpy::Kill> = events.kills.iter().filter(|k| round_contains_tick(round, k.tick)).collect();
        let round_damages: Vec<&awpy::Damage> = events.damages.iter().filter(|d| round_contains_tick(round, d.tick)).collect();
        let round_shots: Vec<&awpy::Shot> = events.shots.iter().filter(|s| round_contains_tick(round, s.tick)).collect();
        let round_bomb_events: Vec<&awpy::BombEvent> = events.bomb.iter().filter(|b| round_contains_tick(round, b.tick)).collect();

        // Blinds from earlier in the round up through window_end_tick (so players flashed just before origin_tick carry
        // their remaining blind into t=0.0).
        let mut blinds_by_player: HashMap<PlayerKey, Vec<(i32, f32)>> = HashMap::new();
        for b in events.blinds.iter().filter(|b| b.tick >= round_floor_tick && b.tick <= window_end_tick) {
            if let Some(key) = PlayerKey::from_parts(b.victim_steamid, b.victim_name.as_deref()) {
                blinds_by_player.entry(key).or_default().push((b.tick, b.duration));
            }
        }
        // Flash detonation ticks (±1 tick) so we can also catch a shorter re-flash if m_flFlashDuration changes downward.
        let mut flash_det_ticks: HashSet<i32> = HashSet::new();
        for t in self.throws.iter().filter(|t| t.round_index == Some(round_idx) && t.grenade == Grenade::Flash) {
            flash_det_ticks.insert(t.detonation_tick - 1);
            flash_det_ticks.insert(t.detonation_tick);
            flash_det_ticks.insert(t.detonation_tick + 1);
        }

        // Plant / defuse / drop fallback positions from events.
        let plant_event = round_bomb_events.iter().copied().find(|b| b.event == "finish_plant");
        let plant_event_pos = plant_event.and_then(|b| Some([f64::from(b.x?), f64::from(b.y?), f64::from(b.z?)]));
        let plant_event_site = plant_event.and_then(|b| b.bombsite.clone());
        let defuse_event_tick = round_bomb_events.iter().find(|b| b.event == "defuse").map(|b| b.tick);

        // Build players + bomb + round meta in ONE filtered entity pass over [origin_tick, window_end_tick].
        let classes: HashSet<&str> = ["CCSPlayerPawn", "CCSPlayerController", "CCSTeam", "CCSGameRulesProxy", "CC4", "CPlantedC4"]
            .into_iter()
            .chain(HELD)
            .chain(WEAPONS)
            .collect();

        let spectate_query = spectate.map(str::trim).filter(|s| !s.is_empty());
        let spectate_lower = spectate_query.map(str::to_lowercase);
        // Full 64-Hz (stride 1) for any window fitting within MAX_SAMPLES; widen stride minimally for extreme spans.
        let spectate_stride = spectate_stride_for_span(window_end_tick - origin_tick);

        let mut world_keys: Option<WorldKeys> = None;
        let mut weapon_def_keys: HashMap<i32, Option<u64>> = HashMap::new();
        let mut weapon_zoom_keys: HashMap<i32, Option<u64>> = HashMap::new();
        let mut players: HashMap<PlayerKey, WorldPlayerAccum> = HashMap::new();
        let mut seen_controllers: HashMap<PlayerKey, (String, Side)> = HashMap::new();
        let mut bomb_samples: Vec<BombSample> = Vec::new();
        let mut last_bomb_pos: Option<[f64; 3]> = None;
        let mut last_bomb_state: Option<BombStateKey> = None;
        let mut last_bomb_sample_tick: i32 = i32::MIN;
        // Active defuse tracker: (defuser_name, defuse_length, initial_remaining, start_tick)
        let mut active_defuse: Option<(Option<String>, f64, f64, i32)> = None;
        let mut observed_plant_tick: Option<i32> = plant_event.map(|b| b.tick);
        let mut observed_bomb_timer: Option<f64> = None;
        let mut live_snap = self.round_snapshots.get(round_idx).cloned().unwrap_or_default();
        let mut captured_live_team = live_snap.t_score.is_some() && live_snap.ct_score.is_some();

        self.run_window_filtered(origin_tick, window_end_tick, &classes, |ctx| {
            let tick = ctx.tick();
            let t = scene_t(tick);
            if !(0.0..=MAX_START).contains(&t) {
                return;
            }
            let keys = world_keys.get_or_insert_with(|| WorldKeys::resolve(ctx));

            // Capture team scores/clans/round_time on the first tick if not already captured at freeze-end.
            if !captured_live_team || live_snap.round_time.is_none() {
                for (_, e) in ctx.entities().iter() {
                    if !e.active {
                        continue;
                    }
                    if e.class_name.as_ref() == "CCSTeam" && !captured_live_team {
                        let team = e.get_i64(keys.team_num);
                        let score = u32::try_from(e.get_i64(keys.team_score)).ok();
                        let clan = e.get_string(keys.team_clan).filter(|c| !c.is_empty()).map(|c| truncate_chars(&c, 64));
                        match team {
                            2 => {
                                live_snap.t_score = score;
                                if clan.is_some() {
                                    live_snap.t_team = clan;
                                }
                            }
                            3 => {
                                live_snap.ct_score = score;
                                if clan.is_some() {
                                    live_snap.ct_team = clan;
                                }
                            }
                            _ => {}
                        }
                    } else if e.class_name.as_ref() == "CCSGameRulesProxy" && live_snap.round_time.is_none() {
                        let rt = e.get_i64(keys.round_time);
                        if (1..=600).contains(&rt) {
                            live_snap.round_time = Some(rt as f64);
                        }
                    }
                }
                if live_snap.t_score.is_some() && live_snap.ct_score.is_some() {
                    captured_live_team = true;
                }
            }

            // Record every T/CT controller seen so players who died before origin_tick are still represented.
            if tick == origin_tick || seen_controllers.len() < 10 {
                for (_, e) in ctx.entities().iter() {
                    if !e.active || e.class_name.as_ref() != "CCSPlayerController" {
                        continue;
                    }
                    let Some(s) = team_side(e.get_i64(keys.ctrl_team)) else { continue };
                    let name = e.get_string(keys.ctrl_name).unwrap_or_default();
                    let sid = e.get_u64(keys.ctrl_steamid);
                    if let Some(key) = PlayerKey::from_parts(sid, Some(&name)) {
                        seen_controllers.entry(key).or_insert_with(|| (truncate_chars(&name, 64), s));
                    }
                }
            }

            // ── Players ──
            let is_stride = (tick - origin_tick) % WORLD_STRIDE == 0 || tick == origin_tick || tick == window_end_tick;
            let is_spectate_stride = (tick - origin_tick) % spectate_stride == 0 || tick == origin_tick || tick == window_end_tick;
            // (feet, name, alive, has_kit)
            let mut pawn_pos_by_id: HashMap<awpy::EntityId, ([f64; 3], Option<String>, bool, bool)> = HashMap::new();
            let mut defusing_pawn: Option<(String, bool)> = None;

            for (_, pawn) in ctx.entities().iter() {
                if !pawn.active || pawn.class_name.as_ref() != "CCSPlayerPawn" {
                    continue;
                }
                let ctrl = keys.controller(pawn, ctx.entities());
                let Some(ctrl) = ctrl else { continue };
                let Some(player_side) = team_side(pawn.get_i64(keys.pawn_team)).or_else(|| team_side(ctrl.get_i64(keys.ctrl_team))) else {
                    continue;
                };
                let name = ctrl.get_string(keys.ctrl_name).unwrap_or_default();
                let sid = ctrl.get_u64(keys.ctrl_steamid);
                let Some(key) = PlayerKey::from_parts(sid, Some(&name)) else { continue };
                let clean_name = truncate_chars(&name, 64);

                let Some(raw_feet) = entity_world_pos(pawn, keys.cell, keys.offset) else { continue };
                let health_raw = pawn.get_i64(keys.health);
                let life_state = pawn.get_i64(keys.life_state);
                let alive = health_raw > 0 && life_state == 0;
                let health = if alive { health_raw.clamp(0, 100) as u8 } else { 0 };
                let has_kit = alive && pawn.get_bool(keys.has_defuser);
                if alive && pawn.get_bool(keys.is_defusing) {
                    defusing_pawn = Some((clean_name.clone(), has_kit));
                }
                pawn_pos_by_id.insert(pawn.id(), (raw_feet, Some(clean_name.clone()), alive, has_kit));

                let is_spectate_candidate = spectate_lower.as_deref().is_some_and(|q| clean_name.to_lowercase().contains(q));
                let cur_flash_dur = pawn.get_f32(keys.flash_duration);
                let entry = players.entry(key.clone()).or_insert_with(|| WorldPlayerAccum::new(clean_name, player_side, cur_flash_dur));
                entry.side = player_side;

                // Catch any flashbang impact whose m_flFlashDuration changed (even downward on a shorter re-flash).
                if alive && flash_det_ticks.contains(&tick) && cur_flash_dur > 0.1 && (cur_flash_dur - entry.prev_flash_dur).abs() > 0.02 {
                    let list = blinds_by_player.entry(key.clone()).or_default();
                    if !list.iter().any(|&(bt, _)| (bt - tick).abs() <= 2) {
                        list.push((tick, cur_flash_dur));
                    }
                }
                entry.prev_flash_dur = cur_flash_dur;

                let flashed = if alive {
                    blinds_by_player.get(&key).map_or(0.0, |list| {
                        let rem = list
                            .iter()
                            .filter(|&&(bt, _)| bt <= tick)
                            .map(|&(bt, dur)| dur - (tick - bt) as f32 * self.tick_seconds as f32)
                            .fold(0.0f32, f32::max)
                            .clamp(0.0, 10.0);
                        if rem < 0.005 { 0.0 } else { round_f32(rem, 3) }
                    })
                } else {
                    0.0
                };

                let active_weapon = if alive {
                    pawn.get_handle(keys.weapon).and_then(|h| ctx.entities().get_by_handle(h))
                } else {
                    None
                };
                let weapon = active_weapon.and_then(|w| resolve_weapon_name(ctx, w, &mut weapon_def_keys));
                let scoped = alive && pawn.get_bool(keys.is_scoped);
                let fov = if scoped {
                    let cam_fov = pawn.get_i64(keys.camera_fov);
                    let raw_fov = if (5..=85).contains(&cam_fov) { cam_fov } else { pawn.get_i64(keys.camera_fov_start) };
                    let zoom_level = active_weapon.and_then(|w| resolve_weapon_zoom(ctx, w, &mut weapon_zoom_keys));
                    resolve_scope_fov(scoped, weapon, raw_fov, zoom_level)
                } else {
                    None
                };

                let (primary_weapon, utility) = if alive {
                    resolve_player_loadout(ctx, pawn, keys, has_kit, &mut weapon_def_keys)
                } else {
                    (None, PlayerUtility::default())
                };

                // Freeze feet at last alive / death location once dead so dead markers never drift.
                let feet = if alive {
                    entry.last_alive_feet = Some(raw_feet);
                    raw_feet
                } else if entry.prev_alive == Some(true) {
                    // Exact death tick: keep where they died.
                    entry.last_alive_feet = Some(raw_feet);
                    raw_feet
                } else {
                    entry.last_alive_feet.unwrap_or(raw_feet)
                };

                let eye_raw = f64::from(pawn.get_f32(keys.view_offset));
                let eye = if (1.0..=96.0).contains(&eye_raw) { eye_raw } else { 64.0 };
                let angles = pawn.get_qangle(keys.angles);
                let pitch = f64::from(angles[0]).clamp(-90.0, 90.0);
                let yaw = (f64::from(angles[1]) + 180.0).rem_euclid(360.0) - 180.0;

                let state_changed = entry.samples.is_empty()
                    || entry.prev_alive != Some(alive)
                    || entry.prev_health != Some(health)
                    || (flashed > 0.0 && entry.prev_flashed == 0.0)
                    || (flashed == 0.0 && entry.prev_flashed > 0.0)
                    || (flashed > entry.prev_flashed + 0.05)
                    || (alive && entry.prev_weapon != weapon)
                    || (alive && entry.prev_primary_weapon != primary_weapon)
                    || (alive && entry.prev_utility != utility)
                    || (alive && entry.prev_scoped != scoped)
                    || (alive && entry.prev_fov != fov);

                let stride_hit = if is_spectate_candidate { is_spectate_stride } else { is_stride };
                let want_emit = state_changed || (alive && stride_hit) || (!alive && tick == window_end_tick);
                if want_emit && entry.samples.len() < MAX_SAMPLES && entry.samples.last().is_none_or(|s| t > s.t) {
                    entry.samples.push(WorldPlayerSample {
                        t,
                        feet: feet.map(|v| round_dp(v, 2)),
                        eye: round_dp(eye, 2),
                        pitch: round_dp(pitch, 3),
                        yaw: round_dp(yaw, 3),
                        alive,
                        health,
                        flashed,
                        weapon: weapon.map(str::to_string),
                        primary_weapon: primary_weapon.map(str::to_string),
                        utility,
                        scoped,
                        fov,
                    });
                }
                entry.prev_alive = Some(alive);
                entry.prev_health = Some(health);
                entry.prev_flashed = flashed;
                entry.prev_weapon = weapon;
                entry.prev_primary_weapon = primary_weapon;
                entry.prev_utility = utility;
                entry.prev_scoped = scoped;
                entry.prev_fov = fov;
            }

            // ── Bomb ──
            let mut planted_entity: Option<&awpy::Entity> = None;
            let mut c4_entity: Option<&awpy::Entity> = None;
            for (_, e) in ctx.entities().iter() {
                if !e.active {
                    continue;
                }
                match e.class_name.as_ref() {
                    "CPlantedC4" => planted_entity = Some(e),
                    "CC4" => c4_entity = Some(e),
                    _ => {}
                }
            }

            let cur_bomb: Option<BombObservation> = if let Some(pc4) = planted_entity {
                observed_plant_tick.get_or_insert(tick);
                let timer = f64::from(pc4.get_f32(keys.pc4_timer_length));
                if (1.0..=120.0).contains(&timer) {
                    observed_bomb_timer = Some(round_dp(timer, 2));
                }
                let site = match pc4.get_i64(keys.pc4_site) {
                    0 => Some("A".to_string()),
                    1 => Some("B".to_string()),
                    _ => plant_event_site.clone(),
                };
                let state = if pc4.get_bool(keys.pc4_defused) || defuse_event_tick.is_some_and(|dt| tick >= dt) {
                    BombState::Defused
                } else if pc4.get_bool(keys.pc4_exploded) || (round.reason_name == "target_bombed" && tick >= round.end_tick) {
                    BombState::Exploded
                } else {
                    BombState::Planted
                };
                let (defuser, defuse_length, defuse_remaining) = if state == BombState::Planted {
                    let pc4_defusing = pc4.get_bool(keys.pc4_being_defused);
                    let handle_defuser = pc4
                        .get_handle(keys.pc4_defuser)
                        .filter(|&h| h != awpy::INVALID_ENTITY_HANDLE)
                        .and_then(|h| ctx.entities().get_by_handle(h))
                        .and_then(|pawn| {
                            pawn_pos_by_id
                                .get(&pawn.id())
                                .map(|(_, name, _, kit)| (name.clone(), *kit))
                                .or_else(|| {
                                    let name = keys
                                        .controller(pawn, ctx.entities())
                                        .and_then(|c| c.get_string(keys.ctrl_name))
                                        .filter(|n| !n.is_empty())
                                        .map(|n| truncate_chars(&n, 64));
                                    Some((name, pawn.get_bool(keys.has_defuser)))
                                })
                        });
                    let being_defused = pc4_defusing || defusing_pawn.is_some();
                    if being_defused {
                        let (def_name, def_has_kit) = match (handle_defuser, defusing_pawn.as_ref()) {
                            (Some((Some(n), kit)), _) => (Some(n), kit),
                            (_, Some((n, kit))) => (Some(n.clone()), *kit),
                            (Some((None, kit)), None) => (None, kit),
                            (None, None) => (None, false),
                        };
                        let raw_len = f64::from(pc4.get_f32(keys.pc4_defuse_length));
                        let len = if (1.0..=15.0).contains(&raw_len) {
                            round_dp(raw_len, 2)
                        } else if def_has_kit {
                            5.0
                        } else {
                            10.0
                        };
                        let same_attempt = active_defuse.as_ref().is_some_and(|(prev_name, prev_len, _, _)| prev_name == &def_name && (prev_len - len).abs() < 0.25);
                        if !same_attempt {
                            let initial_rem = if tick == origin_tick {
                                // Already defusing when the window started: derive remaining seconds from CPlantedC4 game times.
                                let c4_blow = f64::from(pc4.get_f32(keys.pc4_c4_blow));
                                let def_cd = f64::from(pc4.get_f32(keys.pc4_defuse_countdown));
                                let t_len = observed_bomb_timer.unwrap_or(40.0);
                                observed_plant_tick
                                    .filter(|_| c4_blow > 0.0 && def_cd > 0.0)
                                    .map(|pt| {
                                        let cur_game_t = (c4_blow - t_len) + f64::from(tick - pt) * self.tick_seconds;
                                        (def_cd - cur_game_t).clamp(0.0, len)
                                    })
                                    .unwrap_or(len)
                            } else {
                                len
                            };
                            active_defuse = Some((def_name.clone(), len, initial_rem, tick));
                        }
                        let (_, tracked_len, initial_rem, start_tick) = active_defuse.as_ref().expect("active defuse set");
                        let rem = round_dp((initial_rem - f64::from(tick - start_tick) * self.tick_seconds).clamp(0.0, *tracked_len), 3);
                        (def_name, Some(*tracked_len), Some(rem))
                    } else {
                        active_defuse = None;
                        (None, None, None)
                    }
                } else {
                    active_defuse = None;
                    (None, None, None)
                };
                let pos = plant_event_pos
                    .or(last_bomb_pos)
                    .or_else(|| entity_world_pos(pc4, keys.pc4_cell, keys.pc4_offset).filter(|p| p.iter().all(|v| v.abs() < 12_000.0)));
                pos.map(|pos| BombObservation { pos, state, carrier: None, site, defuser, defuse_length, defuse_remaining })
            } else if let Some(c4) = c4_entity {
                active_defuse = None;
                let owner = c4
                    .get_handle(keys.c4_owner)
                    .filter(|&h| h != awpy::INVALID_ENTITY_HANDLE)
                    .and_then(|h| ctx.entities().get_by_handle(h))
                    .filter(|e| e.class_name.as_ref() == "CCSPlayerPawn");
                if let Some(pawn) = owner {
                    let pos = pawn_pos_by_id
                        .get(&pawn.id())
                        .map(|(p, _, _, _)| *p)
                        .or_else(|| entity_world_pos(pawn, keys.cell, keys.offset))
                        .or(last_bomb_pos);
                    let carrier = pawn_pos_by_id.get(&pawn.id()).and_then(|(_, n, _, _)| n.clone()).or_else(|| {
                        keys.controller(pawn, ctx.entities())
                            .and_then(|c| c.get_string(keys.ctrl_name))
                            .filter(|n| !n.is_empty())
                            .map(|n| truncate_chars(&n, 64))
                    });
                    let arming = c4.get_bool(keys.c4_started_arming);
                    let state = if arming { BombState::Planting } else { BombState::Carried };
                    pos.map(|pos| BombObservation { pos, state, carrier, site: None, defuser: None, defuse_length: None, defuse_remaining: None })
                } else {
                    let drop_pos = round_bomb_events
                        .iter()
                        .rev()
                        .find(|b| b.event == "drop" && b.tick <= tick)
                        .and_then(|b| Some([f64::from(b.x?), f64::from(b.y?), f64::from(b.z?)]));
                    let pos = entity_world_pos(c4, keys.c4_cell, keys.c4_offset)
                        .filter(|p| p.iter().all(|v| v.abs() < 12_000.0))
                        .or(drop_pos)
                        .or(last_bomb_pos);
                    pos.map(|pos| BombObservation { pos, state: BombState::Dropped, carrier: None, site: None, defuser: None, defuse_length: None, defuse_remaining: None })
                }
            } else if let Some(BombStateKey { state: BombState::Planted, ref site, .. }) = last_bomb_state {
                active_defuse = None;
                // Planted C4 disappeared after round ended: carry final Defused / Exploded state.
                let final_state = if defuse_event_tick.is_some_and(|dt| tick >= dt) || round.reason_name == "bomb_defused" {
                    Some(BombState::Defused)
                } else if round.reason_name == "target_bombed" && tick >= round.end_tick {
                    Some(BombState::Exploded)
                } else {
                    None
                };
                final_state.and_then(|state| last_bomb_pos.map(|pos| BombObservation { pos, state, carrier: None, site: site.clone(), defuser: None, defuse_length: None, defuse_remaining: None }))
            } else {
                active_defuse = None;
                None
            };

            if let Some(BombObservation { pos, state, carrier, site, defuser, defuse_length, defuse_remaining }) = cur_bomb {
                let len_ms = defuse_length.map(|l| (l * 1000.0).round() as u32);
                let state_key = BombStateKey { state, carrier: carrier.clone(), site: site.clone(), defuser: defuser.clone(), defuse_length_ms: len_ms };
                let changed = last_bomb_state.as_ref() != Some(&state_key);
                let moved = last_bomb_pos.is_none_or(|prev| sq_dist(prev, pos) > 0.01);
                let moving = matches!(state, BombState::Carried | BombState::Planting) || (state == BombState::Dropped && moved);
                let periodic = moving && (tick - last_bomb_sample_tick >= WORLD_STRIDE || tick == window_end_tick);
                let endpoint = !moving && tick == window_end_tick && last_bomb_sample_tick < tick;
                if (changed || periodic || endpoint) && bomb_samples.len() < MAX_BOMB_SAMPLES && bomb_samples.last().is_none_or(|b| t > b.t) {
                    bomb_samples.push(BombSample {
                        t,
                        pos: pos.map(|v| round_dp(v, 2)),
                        state,
                        carrier,
                        site,
                        defuser,
                        defuse_length,
                        defuse_remaining,
                    });
                    last_bomb_sample_tick = tick;
                }
                last_bomb_pos = Some(pos);
                last_bomb_state = Some(state_key);
            }
        })?;

        // Include any T/CT players who died before origin_tick and had no active pawn during the window.
        for (key, (name, player_side)) in seen_controllers {
            if players.contains_key(&key) {
                continue;
            }
            let death = round_kills.iter().find(|k| PlayerKey::from_parts(k.victim_steamid, k.victim_name.as_deref()).as_ref() == Some(&key));
            if let Some(k) = death
                && let (Some(x), Some(y), Some(z)) = (k.victim_x, k.victim_y, k.victim_z)
            {
                let mut accum = WorldPlayerAccum::new(name, player_side, 0.0);
                let feet = [round_dp(f64::from(x), 2), round_dp(f64::from(y), 2), round_dp(f64::from(z), 2)];
                accum.samples.push(WorldPlayerSample {
                    t: 0.0,
                    feet,
                    eye: 64.0,
                    pitch: 0.0,
                    yaw: 0.0,
                    alive: false,
                    health: 0,
                    flashed: 0.0,
                    weapon: None,
                    primary_weapon: None,
                    utility: PlayerUtility::default(),
                    scoped: false,
                    fov: None,
                });
                players.insert(key, accum);
            }
        }

        let mut scene_players: Vec<ScenePlayer> = players
            .into_values()
            .filter(|p| !p.samples.is_empty())
            .map(|p| ScenePlayer { name: p.name, side: p.side, samples: p.samples })
            .collect();
        scene_players.sort_by(|a, b| {
            let side_ord = |s: Side| match s {
                Side::T => 0u8,
                Side::Ct => 1u8,
            };
            side_ord(a.side).cmp(&side_ord(b.side)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        scene_players.truncate(MAX_PLAYERS);

        // Validate `--spectate` against the exported players by name (exact match wins over substring; downsample any
        // extra substring candidates if an exact match existed so only the one spectated player stays at 64 Hz).
        let (spectate_player, spectate_samples) = if let Some(query) = spectate_query {
            let matched_idx = nades_control::scene::resolve_player_in(
                &scene_players,
                &nades_control::scene::PlayerRef::Name(query.to_string()),
            )
            .map_err(|e| anyhow::anyhow!("--spectate {query:?} in round {round_num}: {}", e.message))?;
            if let Some(q_lower) = spectate_lower.as_deref() {
                for (i, p) in scene_players.iter_mut().enumerate() {
                    if i != matched_idx && p.name.to_lowercase().contains(q_lower) {
                        downsample_world_samples(&mut p.samples, f64::from(WORLD_STRIDE) * self.tick_seconds);
                    }
                }
            }
            (Some(scene_players[matched_idx].name.clone()), Some(scene_players[matched_idx].samples.len()))
        } else {
            (None, None)
        };

        let throws: Vec<SceneThrow> = included.iter().map(|t| self.other(t, origin_tick)).collect();
        let kills = extract_round_kills(&round_kills, origin_tick, window_end_tick, self.tick_seconds);
        let shots = extract_round_shots(&round_shots, &round_kills, &round_damages, &scene_players, origin_tick, window_end_tick, self.tick_seconds);

        let clock_offset = round_dp(f64::from(origin_tick - ref_tick) * self.tick_seconds, 4);
        let bomb_planted_at = observed_plant_tick.map(|pt| round_dp(f64::from(pt - origin_tick) * self.tick_seconds, 4)).filter(|p| p.abs() <= MAX_START);
        let label = match (&live_snap.t_team, &live_snap.ct_team) {
            (Some(t_name), Some(ct_name)) => format!("{t_name} vs {ct_name}, round {round_num}"),
            _ => format!("round {round_num}"),
        };
        let round_meta = RoundMeta {
            number: u32::try_from(round.round_num).ok(),
            clock_offset,
            round_time: live_snap.round_time.unwrap_or(115.0),
            bomb_planted_at,
            bomb_timer: observed_bomb_timer.unwrap_or(40.0),
            t_score: live_snap.t_score,
            ct_score: live_snap.ct_score,
            t_team: live_snap.t_team,
            ct_team: live_snap.ct_team,
            label: Some(truncate_chars(&label, 120)),
        };

        let scene = Scene { throws, players: scene_players, bomb: bomb_samples, round: Some(round_meta), kills, shots, ..Scene::new(&self.map) }
            .validated()
            .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?;

        let report = RoundSceneReport {
            round: round.round_num,
            window_start_scene_t: scene_t(window_start_tick),
            window_end_scene_t: scene_t(window_end_tick),
            peak_scene_t: req_at_sec.map(|a| scene_t((ref_tick + ticks(a)).clamp(window_start_tick, window_end_tick))),
            from_round_seconds: round_dp(f64::from(window_start_tick - ref_tick) * self.tick_seconds, 2),
            to_round_seconds: round_dp(f64::from(window_end_tick - ref_tick) * self.tick_seconds, 2),
            at_round_seconds: req_at_sec,
            spectate_player,
            spectate_samples,
        };
        Ok((scene, report))
    }

    /// Throw `k` as a scene: the throw, with its player's track from `before` seconds before the grenade leaves the
    /// hand until `after` seconds after it goes off (less where the player is not there: before the round, once dead).
    pub fn scene(&self, k: usize, before: f64, after: f64) -> Result<Scene> {
        let thrown = self.throws.get(k).with_context(|| format!("the demo has no throw {k} (it has {})", self.throws.len()))?;
        let steamid = thrown.steamid.context("the demo does not say who threw it")?;
        let ticks = |seconds: f64| (seconds / self.tick_seconds).round() as i32;
        let (from, to) = (thrown.tick - ticks(before), thrown.detonation_tick + ticks(after));
        let mut raw: Vec<Raw> = Vec::new();
        let classes: HashSet<&str> = ["CCSPlayerPawn", "CCSPlayerController"].into_iter().chain(HELD).chain(WEAPONS).collect();
        let (mut gloves, mut view) = (None, None);
        let mut pawn_keys: Option<PawnKeys> = None;
        let mut weapon_def_keys: HashMap<i32, Option<u64>> = HashMap::new();
        let mut cached_pawn: Option<i32> = None;
        self.run_window_filtered(from, to, &classes, |ctx| {
            let tick = ctx.tick();
            let keys = pawn_keys.get_or_insert_with(|| PawnKeys::resolve(ctx));
            let is_thrower = |e: &awpy::Entity| {
                e.class_name.as_ref() == "CCSPlayerPawn"
                    && e.get_handle(keys.controller)
                        .and_then(|h| ctx.entities().get_by_handle(h))
                        .is_some_and(|c| c.get_u64(keys.steamid) == Some(steamid))
            };
            let pawn = cached_pawn
                .and_then(|idx| ctx.entities().get(idx))
                .filter(|e| is_thrower(e))
                .or_else(|| {
                    let (idx, e) = ctx.entities().iter().find(|(_, e)| is_thrower(e))?;
                    cached_pawn = Some(idx);
                    Some(e)
                });
            let Some(pawn) = pawn else {
                return;
            };
            let active_weapon = pawn.get_handle(keys.weapon).and_then(|h| ctx.entities().get_by_handle(h));
            let held = active_weapon.filter(|w| HELD.contains(&w.class_name.as_ref())).and_then(|w| {
                let s = ctx.serializers().get(w.class_name.as_ref())?;
                let flag = |name: &str| matches!(w.get_by_name(name, s), Some(awpy::FieldValue::Bool(true)));
                let strength = match w.get_by_name("m_flThrowStrength", s) {
                    Some(awpy::FieldValue::F32(v)) => f64::from(*v),
                    _ => 1.0,
                };
                Some(Held { pin: flag("m_bPinPulled"), strength, jump_throw: flag("m_bJumpThrow") })
            });
            let item = active_weapon.and_then(|w| resolve_weapon_name(ctx, w, &mut weapon_def_keys));
            if view.is_none() {
                gloves = glove_name(pawn.get_i64(keys.gloves));
                let fov = f64::from(pawn.get_f32(keys.viewmodel_fov));
                view = (fov > 0.0).then(|| ViewModel { fov, offset: keys.viewmodel_offset.map(|k| f64::from(pawn.get_f32(k))) });
            }
            let velocity = keys.velocity.map(|k| f64::from(pawn.get_f32(k)));
            raw.push(Raw {
                item,
                tick,
                alive: pawn.get_i64(keys.health) > 0,
                feet: pawn.world_position(keys.cell, keys.offset).map(f64::from),
                eye: f64::from(pawn.get_f32(keys.view_offset)),
                angles: pawn.get_qangle(keys.angles).map(f64::from),
                velocity,
                airborne: pawn.get_handle(keys.ground).is_none_or(|h| h == awpy::INVALID_ENTITY_HANDLE),
                ducking: pawn.get_bool(keys.desires_duck) || pawn.get_bool(keys.ducked),
                ducked: pawn.get_bool(keys.ducked),
                walking: pawn.get_bool(keys.walking),
                last_jump: pawn.get_i64(keys.last_jump),
                held,
            });
        })?;
        // the track ends when the player dies; a throw from the grave has no track at all
        let died = raw.iter().position(|r| !r.alive).unwrap_or(raw.len());
        raw.truncate(died);
        let Some(release) = raw.iter().rposition(|r| r.tick <= thrown.tick) else { bail!("{} was not alive in the demo when throw {k} left the hand", thrown.player.as_deref().unwrap_or("the thrower")) };
        let seconds = |tick: i32| f64::from(tick - thrown.tick) * self.tick_seconds;
        let mut jumped_until = i32::MIN;
        let samples: Vec<PlayerSample> = raw
            .iter()
            .enumerate()
            .map(|(i, r)| {
                if i > 0 && r.last_jump != raw[i - 1].last_jump {
                    jumped_until = r.tick + ticks(0.2);
                }
                let mut inputs = Vec::new();
                let yaw = r.angles[1].to_radians();
                let (ahead, right) = (r.velocity[0] * yaw.cos() + r.velocity[1] * yaw.sin(), r.velocity[0] * yaw.sin() - r.velocity[1] * yaw.cos());
                // in the air a key moves the player far less than on the ground
                let moving = if r.airborne { MOVING_IN_AIR } else { MOVING };
                for (input, on) in [(Input::Forward, ahead > moving), (Input::Back, ahead < -moving), (Input::Left, right < -moving), (Input::Right, right > moving), (Input::Jump, r.tick <= jumped_until), (Input::Crouch, r.ducking), (Input::Walk, r.walking)] {
                    if on {
                        inputs.push(input);
                    }
                }
                if let Some(h) = r.held.filter(|h| h.pin && r.tick <= thrown.tick) {
                    inputs.extend((h.strength > 0.25).then_some(Input::Attack));
                    inputs.extend((h.strength < 0.75).then_some(Input::Attack2));
                }
                PlayerSample { t: round_dp(seconds(r.tick), 6), feet: r.feet.map(|v| round_dp(v, 2)), eye: round_dp(if r.eye > 0.0 { r.eye } else { 64.0 }, 2), pitch: round_dp(r.angles[0].clamp(-90.0, 90.0), 3), yaw: round_dp(r.angles[1], 3), inputs }
            })
            .collect();
        // what was in the hand, a row a change
        let mut held: Vec<nades_control::scene::Held> = Vec::new();
        for r in &raw {
            if let Some(item) = r.item
                && held.last().is_none_or(|h| h.item != item)
            {
                held.push(nades_control::scene::Held { t: round_dp(seconds(r.tick), 6), item: item.to_string() });
            }
        }
        // the flight a row a tick, without the ticks the demo repeats
        let mut flight: Vec<[f64; 4]> = Vec::new();
        for (tick, [x, y, z]) in &thrown.flight {
            let t = round_dp(seconds(*tick), 6);
            if flight.last().is_none_or(|last| t > last[0]) {
                flight.push([t, round_dp(*x, 2), round_dp(*y, 2), round_dp(*z, 2)]);
            }
        }
        // how it was thrown, as the scene's throw says it: the aim as the grenade leaves the hand, the button from the
        // grenade's strength while its pin was pulled, a jump-throw when the game says so or the player is in the air
        let at = &raw[release];
        let pulled = raw[..=release].iter().rev().find_map(|r| r.held.filter(|h| h.pin));
        let click = match pulled.map_or(1.0, |h| h.strength) {
            s if s > 0.75 => Click::Left,
            s if s < 0.25 => Click::Right,
            _ => Click::Middle,
        };
        let jump = at.airborne || raw[..=release].iter().rev().take(16).any(|r| r.held.is_some_and(|h| h.jump_throw));
        let speed = at.velocity[0].hypot(at.velocity[1]);
        let movement = match (jump, speed) {
            (true, s) if s > 150.0 => Movement::RunJumpthrow,
            (true, _) => Movement::Jumpthrow,
            (false, s) if s > 190.0 => Movement::Run,
            (false, s) if s > 60.0 => Movement::Walk,
            _ => Movement::Stand,
        };
        // the speed along the view goes into the scene when it is not the movement's own: a jump-throw with forward
        // held (W jump-throw) leaves at the air's 30, which carries the grenade further than a plain one (S71)
        let yaw = at.angles[1].to_radians();
        let ahead = at.velocity[0] * yaw.cos() + at.velocity[1] * yaw.sin();
        let forward_jump = movement == Movement::Jumpthrow && ahead > MOVING_IN_AIR && ahead <= MOVING;
        // a jump-throw's feet are where it takes off
        let stood = if jump { raw[..=release].iter().rev().find(|r| !r.airborne).unwrap_or(at) } else { at };
        let release_after = if jump { nades_physics::JUMPTHROW_RELEASE_T } else { 0.0 };
        // what else is on the map while the player is watched: the round's other grenades in the air or with their
        // smoke or fire still there, each on the scene's clock by its own tick
        let (first, last) = (raw[0].tick, raw[raw.len() - 1].tick.max(thrown.detonation_tick));
        let around: Vec<&Thrown> = self
            .throws
            .iter()
            .filter(|t| t.k != k && t.round_index == thrown.round_index && t.flight.len() >= 2 && t.tick <= last && t.effect_end_tick(self.tick_seconds) >= first)
            .take(MAX_THROWS - 1)
            .collect();
        let origin = around.iter().map(|t| t.tick).min().map_or(first, |t| t.min(first));
        let lead = f64::from(first - origin) * self.tick_seconds;
        let label = format!(
            "{}{}{}{}",
            thrown.player.as_deref().map(|p| format!("{p}: ")).unwrap_or_default(),
            thrown.grenade.name(),
            if forward_jump { ", W jump-throw" } else { "" },
            thrown.round.map(|r| format!(", round {r}{}", thrown.round_seconds.map(|s| format!(" at {}:{:02}", s.max(0.0) as u32 / 60, s.max(0.0) as u32 % 60)).unwrap_or_default())).unwrap_or_default()
        );
        let throw = SceneThrow {
            crouch: at.ducked,
            movement,
            click,
            speed: said_speed(movement, ahead),
            // the scene's clock begins with the track, or with the earliest of the others' throws still on the map
            start: round_dp(lead + (-samples[0].t - release_after).max(0.0), 6),
            label: Some(truncate_chars(&label, 120)),
            side: thrown.side,
            effect_duration: thrown.effect_duration,
            ignites: thrown.ignites,
            player: Some(PlayerTrack { name: thrown.player.clone().map(|n| truncate_chars(&n, 64)), side: thrown.side, flight, held, gloves: gloves.map(str::to_string), viewmodel: view, samples }),
            ..SceneThrow::new(thrown.grenade, stood.feet.map(|v| round_dp(v, 2)), round_dp(at.angles[0].clamp(-89.0, 89.0), 3), round_dp(at.angles[1], 3))
        };
        let mut throws = vec![throw];
        throws.extend(around.iter().map(|t| self.other(t, origin)));
        Scene { throws, ..Scene::new(&self.map) }.validated().map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))
    }

    /// Another player's throw as the scene needs it to show what it did: its recorded flight, begun at its own tick
    /// after `origin`, thrown from where the flight begins the way it first goes. Who threw it is not tracked.
    fn other(&self, t: &Thrown, origin: i32) -> SceneThrow {
        let mut flight: Vec<[f64; 4]> = Vec::new();
        for (tick, [x, y, z]) in &t.flight {
            let at = round_dp(f64::from(tick - t.tick) * self.tick_seconds, 6);
            if flight.last().is_none_or(|last| at > last[0]) && at >= 0.0 {
                flight.push([at, round_dp(*x, 2), round_dp(*y, 2), round_dp(*z, 2)]);
            }
        }
        let from = t.flight.first().map_or(t.detonation, |f| f.1);
        let next = t.flight.iter().map(|f| f.1).find(|p| *p != from).unwrap_or(from);
        let way = [next[0] - from[0], next[1] - from[1], next[2] - from[2]];
        let (yaw, pitch) = (way[1].atan2(way[0]).to_degrees(), -way[2].atan2(way[0].hypot(way[1])).to_degrees());
        let (pitch, yaw) = (round_dp(if pitch.is_finite() { pitch.clamp(-89.0, 89.0) } else { 0.0 }, 3), round_dp(if yaw.is_finite() { yaw } else { 0.0 }, 3));
        let feet = [round_dp(from[0], 2), round_dp(from[1], 2), round_dp(from[2] - 64.0, 2)];
        let sample = PlayerSample { t: 0.0, feet, eye: 64.0, pitch, yaw, inputs: Vec::new() };
        let label = format!("{}{}", t.player.as_deref().map(|p| format!("{p}: ")).unwrap_or_default(), t.grenade.name());
        SceneThrow {
            start: round_dp((f64::from(t.tick - origin) * self.tick_seconds).max(0.0), 6),
            label: Some(truncate_chars(&label, 120)),
            side: t.side,
            effect_duration: t.effect_duration,
            ignites: t.ignites,
            player: Some(PlayerTrack { name: t.player.clone().map(|n| truncate_chars(&n, 64)), side: t.side, flight, held: Vec::new(), gloves: None, viewmodel: None, samples: vec![sample] }),
            ..SceneThrow::new(t.grenade, feet, pitch, yaw)
        }
    }
}

/// Resolve an active weapon entity's canonical short item name (matching `item_name`, falling back to `awpy::weapon_info`).
fn resolve_weapon_name(ctx: &awpy::Context, w: &awpy::Entity, cache: &mut HashMap<i32, Option<u64>>) -> Option<&'static str> {
    let key = *cache
        .entry(w.class_id)
        .or_insert_with(|| ctx.serializers().get(w.class_name.as_ref()).and_then(|s| s.resolve_field_key("m_AttributeManager.m_Item.m_iItemDefinitionIndex")));
    item_name(w.get_i64(key)).or_else(|| awpy::weapon_info(&w.class_name).map(|i| i.name))
}

/// Slot priority for choosing the roster strip's displayed firearm: 2 = primary (rifle/SMG/shotgun/sniper/LMG),
/// 1 = secondary pistol, 0 = melee/grenade/C4/equipment.
fn firearm_slot_priority(name: &str) -> u8 {
    match name {
        "ak47" | "m4a1" | "m4a1_silencer" | "awp" | "ssg08" | "galilar" | "famas" | "aug" | "sg556" | "scar20" | "g3sg1" | "mp9" | "mac10" | "mp7" | "mp5sd" | "ump45" | "p90" | "bizon"
        | "xm1014" | "mag7" | "nova" | "sawedoff" | "m249" | "negev" => 2,
        "usp_silencer" | "hkp2000" | "glock" | "deagle" | "p250" | "tec9" | "fiveseven" | "cz75a" | "elite" | "revolver" => 1,
        _ => 0,
    }
}

/// Read an alive player's best carried firearm (`primary_weapon`) and remaining carried utility + defuse kit from
/// `m_pWeaponServices.m_hMyWeapons` and `m_pWeaponServices.m_iAmmo.{13..17}`.
fn resolve_player_loadout(
    ctx: &awpy::Context,
    pawn: &awpy::Entity,
    keys: &WorldKeys,
    has_kit: bool,
    cache: &mut HashMap<i32, Option<u64>>,
) -> (Option<&'static str>, PlayerUtility) {
    let mut best_gun: Option<(&'static str, u8)> = None;
    let mut util = PlayerUtility { has_kit, ..PlayerUtility::default() };
    let count = usize::try_from(pawn.get_i64(keys.weapon_count)).unwrap_or_default().min(keys.my_weapons.len());
    for &wkey in &keys.my_weapons[..count] {
        let Some(w) = pawn.get_handle(wkey).and_then(|h| ctx.entities().get_by_handle(h)) else {
            continue;
        };
        let Some(name) = resolve_weapon_name(ctx, w, cache) else {
            continue;
        };
        let prio = firearm_slot_priority(name);
        if prio > 0 && best_gun.is_none_or(|(_, p)| prio > p) {
            best_gun = Some((name, prio));
        }
        match name {
            "smokegrenade" => util.smokes = util.smokes.saturating_add(1).min(4),
            "flashbang" => util.flashes = util.flashes.saturating_add(1).min(4),
            "hegrenade" => util.hes = util.hes.saturating_add(1).min(4),
            "molotov" | "incgrenade" | "incendiary" => util.mollies = util.mollies.saturating_add(1).min(4),
            "decoy" => util.decoys = util.decoys.saturating_add(1).min(4),
            _ => {}
        }
    }
    // CS2 keeps one weapon entity per grenade type and counts multiple grenades (e.g. 2 flashes) in m_iAmmo slots 13..17.
    let slots = [&mut util.hes, &mut util.flashes, &mut util.smokes, &mut util.mollies, &mut util.decoys];
    for (slot, key) in slots.into_iter().zip(keys.grenade_ammo) {
        if let Some(ammo) = pawn.get_u64(key) {
            *slot = ammo.min(4) as u8;
        }
    }
    (best_gun.map(|(n, _)| n), util)
}

/// Resolve an active weapon entity's networked sniper `m_zoomLevel` (0 unzoomed, 1 single-zoom, 2 double-zoom).
fn resolve_weapon_zoom(ctx: &awpy::Context, w: &awpy::Entity, cache: &mut HashMap<i32, Option<u64>>) -> Option<i64> {
    let key = *cache
        .entry(w.class_id)
        .or_insert_with(|| ctx.serializers().get(w.class_name.as_ref()).and_then(|s| s.resolve_field_key("m_zoomLevel")));
    key.map(|_| w.get_i64(key)).filter(|&z| z > 0)
}

/// Converts CS2's 4:3 horizontal FOV (`m_iFOV`: 90° unzoomed, 40° 1× sniper, 10° AWP / 15° Scout 2×, 45° AUG/SG)
/// into the vertical FOV in degrees used by `nades-sandbox` (`73.74°`, `30.54°`, `7.51°`, `11.28°`, `34.52°`).
pub fn vertical_fov_from_cs2(horiz_4x3_deg: f64) -> f32 {
    let v = 2.0 * ((horiz_4x3_deg.to_radians() * 0.5).tan() * 0.75).atan().to_degrees();
    round_f32(v as f32, 2)
}

/// Resolves an optional zoomed vertical FOV in degrees from CS2's networked `m_bIsScoped`,
/// `m_pCameraServices.m_iFOV` (4:3 horizontal degrees), and active weapon `m_zoomLevel`.
/// Returns `None` when unzoomed so Scene v3 JSON stays compact.
fn resolve_scope_fov(scoped: bool, weapon: Option<&str>, camera_fov: i64, zoom_level: Option<i64>) -> Option<f32> {
    if !scoped {
        return None;
    }
    if (5..=85).contains(&camera_fov) {
        return Some(vertical_fov_from_cs2(camera_fov as f64));
    }
    match zoom_level {
        Some(1) => Some(vertical_fov_from_cs2(if matches!(weapon, Some("aug" | "sg556")) { 45.0 } else { 40.0 })),
        Some(level) if level >= 2 => Some(vertical_fov_from_cs2(if weapon == Some("awp") { 10.0 } else { 15.0 })),
        _ => None,
    }
}

/// Sampling stride for world player & moving bomb tracks: every 4 ticks = 16 Hz at 64-tick (S30).
const WORLD_STRIDE: i32 = 4;
/// Minimum seconds between consecutive non-hit spray bullets from the same shooter (thins high-RPM bursts).
const MIN_BURST_SHOT_INTERVAL: f64 = 0.11;
/// Forward offset (Hammer units) from eye along aim direction so tracers emerge cleanly near the muzzle.
const MUZZLE_FORWARD_OFFSET: f64 = 10.0;

/// Normalize a CS2 event weapon name (strip `weapon_` prefix, lowercase, clamp to 48 chars).
fn normalize_weapon_name(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_prefix("weapon_").unwrap_or(&trimmed);
    let cleaned = stripped.replace(' ', "_");
    let out = truncate_chars(&cleaned, 48);
    if out.is_empty() { "unknown".to_string() } else { out }
}

/// Whether `weapon` is a gunfire weapon (firearm or Zeus) that should emit a 3D bullet tracer.
fn is_firearm_weapon(weapon: &str) -> bool {
    let w = normalize_weapon_name(weapon);
    if matches!(
        w.as_str(),
        "" | "unknown"
            | "c4"
            | "planted_c4"
            | "world"
            | "worldent"
            | "inferno"
            | "smokegrenade"
            | "flashbang"
            | "hegrenade"
            | "molotov"
            | "incgrenade"
            | "decoy"
            | "healthshot"
            | "breachcharge"
            | "bumpmine"
            | "snowball"
            | "zone_repulsor"
            | "tagrenade"
    ) {
        return false;
    }
    !w.starts_with("knife")
        && !w.starts_with("bayonet")
        && !w.starts_with("melee")
        && !w.starts_with("fists")
        && !w.starts_with("axe")
        && !w.starts_with("hammer")
        && !w.starts_with("spanner")
}

/// Default ray projection distance (Hammer units) when a shot has no direct victim hit coordinate.
/// The renderer clips tracer rays against the map collider so missed shots terminate cleanly on walls.
fn default_tracer_range(weapon: &str) -> f64 {
    match weapon {
        "awp" | "ssg08" | "g3sg1" | "scar20" => 2000.0,
        "xm1014" | "mag7" | "nova" | "sawedoff" => 550.0,
        "taser" => 230.0,
        _ => 1200.0,
    }
}

/// Unit aim direction in Hammer coordinates (z up) from CS2 pitch (positive down) and yaw degrees.
fn aim_direction(pitch_deg: f64, yaw_deg: f64) -> [f64; 3] {
    let (p, y) = (pitch_deg.to_radians(), yaw_deg.to_radians());
    [p.cos() * y.cos(), p.cos() * y.sin(), -p.sin()]
}

/// Extract kill events inside `[origin_tick, window_end_tick]` onto the scene clock.
fn extract_round_kills(round_kills: &[&awpy::Kill], origin_tick: i32, window_end_tick: i32, tick_seconds: f64) -> Vec<KillEvent> {
    let mut out = Vec::new();
    for k in round_kills {
        if k.tick < origin_tick || k.tick > window_end_tick {
            continue;
        }
        let t = round_dp(f64::from(k.tick - origin_tick) * tick_seconds, 4);
        if !(0.0..=MAX_START).contains(&t) {
            continue;
        }
        let attacker = k.attacker_name.as_deref().filter(|s| !s.is_empty()).map(|s| truncate_chars(s, 64));
        let victim = k.victim_name.as_deref().filter(|s| !s.is_empty()).map_or_else(|| "?".to_string(), |s| truncate_chars(s, 64));
        out.push(KillEvent {
            t,
            attacker,
            attacker_side: side(k.attacker_side.as_deref()),
            victim,
            victim_side: side(k.victim_side.as_deref()),
            weapon: normalize_weapon_name(&k.weapon),
            headshot: k.headshot,
            thrusmoke: k.thrusmoke,
            assisted_flash: k.assist_flash,
            penetrated: k.penetrated > 0,
        });
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out.truncate(MAX_KILLS);
    out
}

/// Extract gunfire shots inside `[origin_tick, window_end_tick]`, connecting hit/kill shots directly to the victim's
/// body/head position and projecting missed shots along the shooter's aim ray, with graceful burst thinning & capping.
fn extract_round_shots(
    round_shots: &[&awpy::Shot],
    round_kills: &[&awpy::Kill],
    round_damages: &[&awpy::Damage],
    scene_players: &[ScenePlayer],
    origin_tick: i32,
    window_end_tick: i32,
    tick_seconds: f64,
) -> Vec<ShotEvent> {
    let mut raw: Vec<(ShotEvent, bool, Option<PlayerKey>)> = Vec::new();
    let finite_pos = |x: f32, y: f32, z: f32| -> Option<[f64; 3]> {
        let p = [f64::from(x), f64::from(y), f64::from(z)];
        p.iter().all(|v| v.is_finite() && v.abs() <= 65_000.0).then_some(p)
    };
    let same_attacker = |shot_key: &Option<PlayerKey>, steamid: Option<u64>, name: Option<&str>| -> bool {
        let Some(sk) = shot_key else { return false };
        PlayerKey::from_parts(steamid, name).as_ref() == Some(sk)
    };

    for s in round_shots {
        if s.tick < origin_tick || s.tick > window_end_tick {
            continue;
        }
        let weapon = normalize_weapon_name(&s.weapon);
        if !is_firearm_weapon(&weapon) {
            continue;
        }
        let t = round_dp(f64::from(s.tick - origin_tick) * tick_seconds, 4);
        if !(0.0..=MAX_START).contains(&t) {
            continue;
        }
        let (Some(sx), Some(sy), Some(sz)) = (s.x, s.y, s.z) else { continue };
        let Some(feet) = finite_pos(sx, sy, sz) else { continue };
        let shooter_key = PlayerKey::from_parts(s.steamid, s.name.as_deref());
        let matched_player = s.name.as_deref().and_then(|n| scene_players.iter().find(|p| p.name == n));
        let Some(shooter_side) = side(s.side.as_deref()).or_else(|| matched_player.map(|p| p.side)) else {
            continue;
        };
        let eye_h = matched_player.and_then(|p| p.at(t)).map_or(STANDING_EYE, |sample| sample.eye);
        let eye_pos = [feet[0], feet[1], feet[2] + eye_h];

        // Check for a same-tick (±1 tick) kill or damage hit by this shooter to lock onto the true impact point.
        let kill_hit = round_kills
            .iter()
            .find(|k| (k.tick - s.tick).abs() <= 1 && same_attacker(&shooter_key, k.attacker_steamid, k.attacker_name.as_deref()) && is_firearm_weapon(&k.weapon))
            .and_then(|k| Some((finite_pos(k.victim_x?, k.victim_y?, k.victim_z?)?, k.headshot)));
        let dmg_hit = if kill_hit.is_none() {
            round_damages
                .iter()
                .find(|d| (d.tick - s.tick).abs() <= 1 && same_attacker(&shooter_key, d.attacker_steamid, d.attacker_name.as_deref()) && is_firearm_weapon(&d.weapon))
                .and_then(|d| Some((finite_pos(d.victim_x?, d.victim_y?, d.victim_z?)?, d.hitgroup == 1 || d.hitgroup_name.eq_ignore_ascii_case("head"))))
        } else {
            None
        };

        let (origin, target, is_hit) = if let Some((v_feet, is_head)) = kill_hit.or(dmg_hit) {
            let v_pos = [v_feet[0], v_feet[1], v_feet[2] + if is_head { 60.0 } else { 44.0 }];
            let delta = [v_pos[0] - eye_pos[0], v_pos[1] - eye_pos[1], v_pos[2] - eye_pos[2]];
            let len = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
            let orig = if len > MUZZLE_FORWARD_OFFSET * 2.0 {
                let s_off = MUZZLE_FORWARD_OFFSET / len;
                [eye_pos[0] + delta[0] * s_off, eye_pos[1] + delta[1] * s_off, eye_pos[2] + delta[2] * s_off]
            } else {
                eye_pos
            };
            (orig, v_pos, true)
        } else {
            let (Some(pitch), Some(yaw)) = (s.pitch, s.yaw) else { continue };
            if !pitch.is_finite() || !yaw.is_finite() {
                continue;
            }
            let dir = aim_direction(f64::from(pitch), f64::from(yaw));
            let range = default_tracer_range(&weapon);
            let orig = [eye_pos[0] + dir[0] * MUZZLE_FORWARD_OFFSET, eye_pos[1] + dir[1] * MUZZLE_FORWARD_OFFSET, eye_pos[2] + dir[2] * MUZZLE_FORWARD_OFFSET];
            let tgt = [
                (eye_pos[0] + dir[0] * range).clamp(-65_000.0, 65_000.0),
                (eye_pos[1] + dir[1] * range).clamp(-65_000.0, 65_000.0),
                (eye_pos[2] + dir[2] * range).clamp(-65_000.0, 65_000.0),
            ];
            (orig, tgt, false)
        };

        raw.push((
            ShotEvent {
                t,
                origin: origin.map(|v| round_dp(v, 2)),
                target: target.map(|v| round_dp(v, 2)),
                side: shooter_side,
                weapon,
            },
            is_hit,
            shooter_key,
        ));
    }

    sample_and_cap_shots(raw, MAX_SHOTS)
}

/// Thin rapid non-hit automatic bursts per shooter and cap total shots at `cap`, always prioritizing direct hit shots.
fn sample_and_cap_shots(mut raw: Vec<(ShotEvent, bool, Option<PlayerKey>)>, cap: usize) -> Vec<ShotEvent> {
    raw.sort_by(|a, b| a.0.t.total_cmp(&b.0.t));
    let mut last_non_hit: HashMap<PlayerKey, f64> = HashMap::new();
    let mut kept: Vec<(ShotEvent, bool)> = Vec::with_capacity(raw.len().min(cap));
    for (shot, is_hit, key) in raw {
        if is_hit {
            if let Some(k) = key {
                last_non_hit.insert(k, shot.t);
            }
            kept.push((shot, true));
        } else {
            let allow = match &key {
                Some(k) => last_non_hit.get(k).is_none_or(|&prev| shot.t - prev >= MIN_BURST_SHOT_INTERVAL),
                None => true,
            };
            if allow {
                if let Some(k) = key {
                    last_non_hit.insert(k, shot.t);
                }
                kept.push((shot, false));
            }
        }
    }
    if kept.len() <= cap {
        return kept.into_iter().map(|(s, _)| s).collect();
    }
    let (hits, misses): (Vec<_>, Vec<_>) = kept.into_iter().partition(|(_, is_hit)| *is_hit);
    let mut out: Vec<ShotEvent> = hits.into_iter().take(cap).map(|(s, _)| s).collect();
    let remaining = cap.saturating_sub(out.len());
    if remaining > 0 && !misses.is_empty() {
        let total = misses.len();
        for i in 0..remaining {
            let idx = i * total / remaining;
            out.push(misses[idx].0.clone());
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// Tick stride for a `--spectate` player: 1 (full 64 Hz on 64-tick demos) whenever the span fits inside
/// [`MAX_SAMPLES`], widening minimally for extreme spans so the track never silently truncates early.
fn spectate_stride_for_span(span_ticks: i32) -> i32 {
    let span = span_ticks.max(1);
    if span < MAX_SAMPLES as i32 {
        1
    } else {
        (f64::from(span) / (MAX_SAMPLES as f64 - 64.0)).ceil().max(2.0) as i32
    }
}

/// Downsamples a non-selected player track back to `min_dt` spacing while preserving first/last samples
/// and all discrete state transitions (alive, health, weapon, flash onset/clear).
fn downsample_world_samples(samples: &mut Vec<WorldPlayerSample>, min_dt: f64) {
    if samples.len() <= 2 {
        return;
    }
    let last_idx = samples.len() - 1;
    let mut kept: Vec<WorldPlayerSample> = Vec::with_capacity(samples.len() / 4 + 2);
    for (i, s) in samples.iter().enumerate() {
        let keep = if i == 0 || i == last_idx {
            true
        } else if let Some(prev) = kept.last() {
            let state_changed = prev.alive != s.alive
                || prev.health != s.health
                || prev.weapon != s.weapon
                || prev.primary_weapon != s.primary_weapon
                || prev.utility != s.utility
                || prev.scoped != s.scoped
                || prev.fov != s.fov
                || (s.flashed > 0.0 && prev.flashed == 0.0)
                || (s.flashed == 0.0 && prev.flashed > 0.0)
                || (s.flashed > prev.flashed + 0.05);
            state_changed || (s.alive && s.t - prev.t >= min_dt - 1e-4)
        } else {
            true
        };
        if keep {
            kept.push(s.clone());
        }
    }
    *samples = kept;
}

/// How long a smoke stands and a fire burns, seconds, at the longest: a throw whose effect could still be on the map
/// when the player is watched comes into their scene.
const SMOKE_LASTS: f64 = 22.1;
const FIRE_LASTS: f64 = 7.5;
/// Tactical overlap horizon for flashes (extended tactical flash marker + blind) and HEs (smoke-break hole refill ~4.8 s).
const FLASH_OVERLAP_SECONDS: f64 = 3.0;
const HE_OVERLAP_SECONDS: f64 = 5.0;

/// The speed along or across the view, units a second, from which a direction key reads as held.
const MOVING: f64 = 40.0;

/// The same in the air, where a key gives at most 30 from a standstill (`sv_air_max_wishspeed`).
const MOVING_IN_AIR: f64 = 15.0;

/// How far the speed along the view may be from the movement's own, units a second, and still go unsaid.
const OWN_SPEED: f64 = 5.0;

/// The speed along the view a scene's throw says, units a second to a tenth: none when it is the movement's own.
fn said_speed(movement: Movement, ahead: f64) -> Option<f64> {
    let own = match movement {
        Movement::Stand | Movement::Jumpthrow => 0.0,
        Movement::Walk => nades_physics::WALK_SPEED,
        Movement::Run | Movement::RunJumpthrow => nades_physics::RUN_SPEED,
    };
    ((ahead - own).abs() > OWN_SPEED).then(|| (ahead * 10.0).round() / 10.0)
}

/// The grenades in the hand.
const HELD: [&str; 6] = ["CSmokeGrenade", "CFlashbang", "CHEGrenade", "CMolotovGrenade", "CIncendiaryGrenade", "CDecoyGrenade"];

/// `m_pWeaponServices.m_iAmmo` slots that count held grenades: HE, flashbang, smoke, fire (molotov/inc), decoy.
const GRENADE_AMMO_SLOTS: [u16; 5] = [13, 14, 15, 16, 17];
/// Maximum `m_pWeaponServices.m_hMyWeapons` inventory handles scanned per pawn.
const MAX_MY_WEAPONS: usize = 32;

/// Per-player accumulator during a round entity pass.
struct WorldPlayerAccum {
    name: String,
    side: Side,
    samples: Vec<WorldPlayerSample>,
    last_alive_feet: Option<[f64; 3]>,
    prev_alive: Option<bool>,
    prev_health: Option<u8>,
    prev_flashed: f32,
    prev_flash_dur: f32,
    prev_weapon: Option<&'static str>,
    prev_primary_weapon: Option<&'static str>,
    prev_utility: PlayerUtility,
    prev_scoped: bool,
    prev_fov: Option<f32>,
}

impl WorldPlayerAccum {
    fn new(name: String, side: Side, initial_flash_dur: f32) -> Self {
        Self {
            name,
            side,
            samples: Vec::new(),
            last_alive_feet: None,
            prev_alive: None,
            prev_health: None,
            prev_flashed: 0.0,
            prev_flash_dur: initial_flash_dur,
            prev_weapon: None,
            prev_primary_weapon: None,
            prev_utility: PlayerUtility::default(),
            prev_scoped: false,
            prev_fov: None,
        }
    }
}

/// Entity field keys resolved once per round-scene pass.
struct WorldKeys {
    pawn_controller: Option<u64>,
    pawn_orig_controller: Option<u64>,
    pawn_team: Option<u64>,
    health: Option<u64>,
    life_state: Option<u64>,
    cell: [Option<u64>; 3],
    offset: [Option<u64>; 3],
    view_offset: Option<u64>,
    angles: Option<u64>,
    weapon: Option<u64>,
    weapon_count: Option<u64>,
    my_weapons: Vec<Option<u64>>,
    grenade_ammo: [Option<u64>; 5],
    has_defuser: Option<u64>,
    is_defusing: Option<u64>,
    flash_duration: Option<u64>,
    is_scoped: Option<u64>,
    camera_fov: Option<u64>,
    camera_fov_start: Option<u64>,
    ctrl_steamid: Option<u64>,
    ctrl_name: Option<u64>,
    ctrl_team: Option<u64>,
    team_num: Option<u64>,
    team_score: Option<u64>,
    team_clan: Option<u64>,
    round_time: Option<u64>,
    c4_owner: Option<u64>,
    c4_started_arming: Option<u64>,
    c4_cell: [Option<u64>; 3],
    c4_offset: [Option<u64>; 3],
    pc4_site: Option<u64>,
    pc4_timer_length: Option<u64>,
    pc4_c4_blow: Option<u64>,
    pc4_being_defused: Option<u64>,
    pc4_defuse_length: Option<u64>,
    pc4_defuse_countdown: Option<u64>,
    pc4_defuser: Option<u64>,
    pc4_defused: Option<u64>,
    pc4_exploded: Option<u64>,
    pc4_cell: [Option<u64>; 3],
    pc4_offset: [Option<u64>; 3],
}

impl WorldKeys {
    fn resolve(ctx: &awpy::Context) -> Self {
        let of = |class: &str, name: &str| ctx.serializers().get(class).and_then(|s| s.resolve_field_key(name));
        let pawn = |name: &str| of("CCSPlayerPawn", name);
        let (cell, offset) = origin_keys(ctx.serializers().get("CCSPlayerPawn"));
        let (c4_cell, c4_offset) = origin_keys(ctx.serializers().get("CC4"));
        let (pc4_cell, pc4_offset) = origin_keys(ctx.serializers().get("CPlantedC4"));
        Self {
            pawn_controller: pawn("m_hController"),
            pawn_orig_controller: pawn("m_hOriginalController"),
            pawn_team: pawn("m_iTeamNum"),
            health: pawn("m_iHealth"),
            life_state: pawn("m_lifeState"),
            cell,
            offset,
            view_offset: pawn("m_vecViewOffset.m_vecZ"),
            angles: pawn("m_angEyeAngles"),
            weapon: pawn("m_pWeaponServices.m_hActiveWeapon"),
            weapon_count: pawn("m_pWeaponServices.m_hMyWeapons"),
            my_weapons: (0..MAX_MY_WEAPONS).map(|i| pawn(&format!("m_pWeaponServices.m_hMyWeapons.{i}"))).collect(),
            grenade_ammo: GRENADE_AMMO_SLOTS.map(|slot| pawn(&format!("m_pWeaponServices.m_iAmmo.{slot}"))),
            has_defuser: pawn("m_pItemServices.m_bHasDefuser"),
            is_defusing: pawn("m_bIsDefusing"),
            flash_duration: pawn("m_flFlashDuration"),
            is_scoped: pawn("m_bIsScoped"),
            camera_fov: pawn("m_pCameraServices.m_iFOV"),
            camera_fov_start: pawn("m_pCameraServices.m_iFOVStart"),
            ctrl_steamid: of("CCSPlayerController", "m_steamID"),
            ctrl_name: of("CCSPlayerController", "m_iszPlayerName"),
            ctrl_team: of("CCSPlayerController", "m_iTeamNum"),
            team_num: of("CCSTeam", "m_iTeamNum"),
            team_score: of("CCSTeam", "m_iScore"),
            team_clan: of("CCSTeam", "m_szClanTeamname"),
            round_time: of("CCSGameRulesProxy", "m_pGameRules.m_iRoundTime"),
            c4_owner: of("CC4", "m_hOwnerEntity"),
            c4_started_arming: of("CC4", "m_bStartedArming"),
            c4_cell,
            c4_offset,
            pc4_site: of("CPlantedC4", "m_nBombSite"),
            pc4_timer_length: of("CPlantedC4", "m_flTimerLength"),
            pc4_c4_blow: of("CPlantedC4", "m_flC4Blow"),
            pc4_being_defused: of("CPlantedC4", "m_bBeingDefused"),
            pc4_defuse_length: of("CPlantedC4", "m_flDefuseLength"),
            pc4_defuse_countdown: of("CPlantedC4", "m_flDefuseCountDown"),
            pc4_defuser: of("CPlantedC4", "m_hBombDefuser"),
            pc4_defused: of("CPlantedC4", "m_bBombDefused"),
            pc4_exploded: of("CPlantedC4", "m_bHasExploded"),
            pc4_cell,
            pc4_offset,
        }
    }

    fn controller<'a>(&self, pawn: &awpy::Entity, entities: &'a awpy::EntityContainer) -> Option<&'a awpy::Entity> {
        [self.pawn_controller, self.pawn_orig_controller]
            .into_iter()
            .filter_map(|k| pawn.get_handle(k))
            .filter_map(|h| entities.get_by_handle(h))
            .find(|e| e.class_name.as_ref() == "CCSPlayerController")
    }
}

/// A player pawn's fields for high-frequency POV tracking, resolved once.
struct PawnKeys {
    controller: Option<u64>,
    steamid: Option<u64>,
    weapon: Option<u64>,
    health: Option<u64>,
    cell: [Option<u64>; 3],
    offset: [Option<u64>; 3],
    view_offset: Option<u64>,
    angles: Option<u64>,
    velocity: [Option<u64>; 3],
    ground: Option<u64>,
    gloves: Option<u64>,
    viewmodel_fov: Option<u64>,
    viewmodel_offset: [Option<u64>; 3],
    desires_duck: Option<u64>,
    ducked: Option<u64>,
    walking: Option<u64>,
    last_jump: Option<u64>,
}

impl PawnKeys {
    fn resolve(ctx: &awpy::Context) -> Self {
        let of = |class: &str, name: &str| ctx.serializers().get(class).and_then(|s| s.resolve_field_key(name));
        let pawn = |name: &str| of("CCSPlayerPawn", name);
        let (cell, offset) = origin_keys(ctx.serializers().get("CCSPlayerPawn"));
        Self {
            controller: pawn("m_hController"),
            steamid: of("CCSPlayerController", "m_steamID"),
            weapon: pawn("m_pWeaponServices.m_hActiveWeapon"),
            gloves: pawn("m_EconGloves.m_iItemDefinitionIndex"),
            viewmodel_fov: pawn("m_flViewmodelFOV"),
            viewmodel_offset: ["m_flViewmodelOffsetX", "m_flViewmodelOffsetY", "m_flViewmodelOffsetZ"].map(pawn),
            health: pawn("m_iHealth"),
            cell,
            offset,
            view_offset: pawn("m_vecViewOffset.m_vecZ"),
            angles: pawn("m_angEyeAngles"),
            velocity: ["m_vecVelocity.m_vecX", "m_vecVelocity.m_vecY", "m_vecVelocity.m_vecZ"].map(pawn),
            ground: pawn("m_hGroundEntity"),
            desires_duck: pawn("m_pMovementServices.m_bDesiresDuck"),
            ducked: pawn("m_pMovementServices.m_bDucked"),
            walking: pawn("m_bIsWalking"),
            last_jump: pawn("m_pMovementServices.m_nLastJumpTick"),
        }
    }
}

/// The grenade in the hand at a tick.
#[derive(Clone, Copy)]
struct Held {
    pin: bool,
    strength: f64,
    jump_throw: bool,
}

/// The thrower at a tick, as the demo has them.
struct Raw {
    tick: i32,
    alive: bool,
    feet: [f64; 3],
    eye: f64,
    angles: [f64; 3],
    velocity: [f64; 3],
    airborne: bool,
    ducking: bool,
    ducked: bool,
    walking: bool,
    last_jump: i64,
    held: Option<Held>,
    item: Option<&'static str>,
}

/// The classes of everything else a player holds, whose item number says which it is.
const WEAPONS: [&str; 37] = [
    "CAK47", "CDEagle", "CKnife", "CC4", "CWeaponAug", "CWeaponAWP", "CWeaponBizon", "CWeaponElite", "CWeaponFamas", "CWeaponFiveSeven", "CWeaponG3SG1", "CWeaponGalilAR", "CWeaponGlock",
    "CWeaponHKP2000", "CWeaponM249", "CWeaponM4A1", "CWeaponM4A1Silencer", "CWeaponMAC10", "CWeaponMag7", "CWeaponMP5SD", "CWeaponMP7", "CWeaponMP9", "CWeaponNegev", "CWeaponNOVA", "CWeaponP250",
    "CWeaponP90", "CWeaponSawedoff", "CWeaponSCAR20", "CWeaponSG556", "CWeaponSSG08", "CWeaponTaser", "CWeaponTec9", "CWeaponUMP45", "CWeaponUSPSilencer", "CWeaponXM1014", "CWeaponCZ75a", "CWeaponRevolver",
];

/// The game's name for an item (its `items_game.txt`, without `weapon_`) from its definition index.
pub fn item_name(index: i64) -> Option<&'static str> {
    Some(match index {
        1 => "deagle",
        2 => "elite",
        3 => "fiveseven",
        4 => "glock",
        7 => "ak47",
        8 => "aug",
        9 => "awp",
        10 => "famas",
        11 => "g3sg1",
        13 => "galilar",
        14 => "m249",
        16 => "m4a1",
        17 => "mac10",
        19 => "p90",
        23 => "mp5sd",
        24 => "ump45",
        25 => "xm1014",
        26 => "bizon",
        27 => "mag7",
        28 => "negev",
        29 => "sawedoff",
        30 => "tec9",
        31 => "taser",
        32 => "hkp2000",
        33 => "mp7",
        34 => "mp9",
        35 => "nova",
        36 => "p250",
        38 => "scar20",
        39 => "sg556",
        40 => "ssg08",
        42 => "knife",
        43 => "flashbang",
        44 => "hegrenade",
        45 => "smokegrenade",
        46 => "molotov",
        47 => "decoy",
        48 => "incgrenade",
        49 => "c4",
        59 => "knife_t",
        60 => "m4a1_silencer",
        61 => "usp_silencer",
        63 => "cz75a",
        64 => "revolver",
        500 => "bayonet",
        503 => "knife_css",
        505 => "knife_flip",
        506 => "knife_gut",
        507 => "knife_karambit",
        508 => "knife_m9_bayonet",
        509 => "knife_tactical",
        512 => "knife_falchion",
        514 => "knife_survival_bowie",
        515 => "knife_butterfly",
        516 => "knife_push",
        517 => "knife_cord",
        518 => "knife_canis",
        519 => "knife_ursus",
        520 => "knife_gypsy_jackknife",
        521 => "knife_outdoor",
        522 => "knife_stiletto",
        523 => "knife_widowmaker",
        525 => "knife_skeleton",
        526 => "knife_kukri",
        _ => return None,
    })
}

/// The game's name for a pair of gloves from its definition index.
pub fn glove_name(index: i64) -> Option<&'static str> {
    Some(match index {
        4725 => "studded_brokenfang_gloves",
        5027 => "studded_bloodhound_gloves",
        5028 => "t_gloves",
        5029 => "ct_gloves",
        5030 => "sporty_gloves",
        5031 => "slick_gloves",
        5032 => "leather_handwraps",
        5033 => "motorcycle_gloves",
        5034 => "specialist_gloves",
        5035 => "studded_hydra_gloves",
        _ => return None,
    })
}

/// A scene file's text with one sample per line (for throws, POV tracks, world players, and bomb): readable and
/// compact instead of vertically pretty-printing every coordinate on its own line.
pub fn scene_text(scene: &Scene) -> String {
    let raw = serde_json::to_string(scene).expect("a scene serializes");
    let mut out = String::with_capacity(raw.len() + raw.len() / 16 + 1);
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let rest = &raw[i..];
        if !in_string {
            let matched = if rest.starts_with("{\"t\":") {
                Some(("\n  {\"t\":", 5))
            } else if rest.starts_with("\"throws\":[") {
                Some(("\n \"throws\":[", 10))
            } else if rest.starts_with("{\"grenade\":") {
                Some(("\n  {\"grenade\":", 11))
            } else if rest.starts_with("\"player\":{") {
                Some(("\n  \"player\":{", 10))
            } else if rest.starts_with("\"flight\":[") {
                Some(("\n  \"flight\":[", 10))
            } else if rest.starts_with("\"samples\":[") {
                Some(("\n  \"samples\":[", 11))
            } else if rest.starts_with("\"players\":[") {
                Some(("\n \"players\":[", 11))
            } else if rest.starts_with("{\"name\":") {
                Some(("\n  {\"name\":", 8))
            } else if rest.starts_with("\"bomb\":[") {
                Some(("\n \"bomb\":[", 8))
            } else if rest.starts_with("\"round\":{") {
                Some(("\n \"round\":{", 9))
            } else if rest.starts_with("\"kills\":[") {
                Some(("\n \"kills\":[", 9))
            } else if rest.starts_with("\"shots\":[") {
                Some(("\n \"shots\":[", 9))
            } else {
                None
            };
            if let Some((rep, len)) = matched {
                out.push_str(rep);
                i += len;
                continue;
            }
        }
        let ch = rest.chars().next().expect("valid utf8");
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_throw_says_its_speed_when_it_is_not_the_movements_own() {
        // a jump-throw with forward held leaves at the air's 30 (S71); a plain one, and a full run, say nothing
        assert_eq!(said_speed(Movement::Jumpthrow, 29.96), Some(30.0));
        assert_eq!(said_speed(Movement::Jumpthrow, 1.2), None);
        assert_eq!(said_speed(Movement::Jumpthrow, -30.0), Some(-30.0));
        assert_eq!(said_speed(Movement::Run, nades_physics::RUN_SPEED - 3.0), None);
        assert_eq!(said_speed(Movement::Run, 206.34), Some(206.3));
        assert_eq!(said_speed(Movement::Stand, 44.4), Some(44.4));
    }

    #[test]
    fn fire_grenade_classification_prefers_networked_flag_and_falls_back_to_side() {
        assert_eq!(classify_fire_grenade(Some(true), Some(Side::T)), Grenade::Incendiary);
        assert_eq!(classify_fire_grenade(Some(false), Some(Side::Ct)), Grenade::Molotov);
        assert_eq!(classify_fire_grenade(Some(true), Some(Side::Ct)), Grenade::Incendiary);
        assert_eq!(classify_fire_grenade(Some(false), Some(Side::T)), Grenade::Molotov);
        assert_eq!(classify_fire_grenade(None, Some(Side::Ct)), Grenade::Incendiary);
        assert_eq!(classify_fire_grenade(None, Some(Side::T)), Grenade::Molotov);
        assert_eq!(classify_fire_grenade(None, None), Grenade::Molotov);
    }

    #[test]
    fn flight_endpoint_alignment_appends_or_updates_detonation() {
        let mut f = vec![(100, [0.0, 0.0, 10.0]), (105, [50.0, 0.0, 2.0])];
        align_flight_endpoint(&mut f, 106, [52.0, 0.5, 0.0]);
        assert_eq!(f.len(), 3);
        assert_eq!(f[2], (106, [52.0, 0.5, 0.0]));

        align_flight_endpoint(&mut f, 106, [53.0, 1.0, 0.0]);
        assert_eq!(f.len(), 3);
        assert_eq!(f[2], (106, [53.0, 1.0, 0.0]));
    }

    #[test]
    fn scene_text_roundtrips_scene_v3_and_escapes_special_names() {
        let mut throw = SceneThrow::new(Grenade::Incendiary, [100.0, 200.0, -400.0], -10.0, 45.0);
        throw.side = Some(Side::Ct);
        throw.effect_duration = Some(2.766);
        let mut unignited = SceneThrow::new(Grenade::Molotov, [10.0, 20.0, -400.0], -5.0, 90.0);
        unignited.side = Some(Side::T);
        unignited.ignites = Some(false);

        let scene = Scene {
            throws: vec![throw, unignited],
            players: vec![ScenePlayer {
                name: "xertioN {\"t\":1}".into(),
                side: Side::Ct,
                samples: vec![
                    WorldPlayerSample {
                        t: 0.0,
                        feet: [10.0, 20.0, 30.0],
                        eye: 64.0,
                        pitch: 1.0,
                        yaw: -20.0,
                        alive: true,
                        health: 100,
                        flashed: 2.692,
                        weapon: Some("m4a1_silencer".into()),
                        primary_weapon: Some("m4a1_silencer".into()),
                        utility: PlayerUtility { smokes: 1, flashes: 2, hes: 0, mollies: 1, decoys: 0, has_kit: true },
                        scoped: false,
                        fov: None,
                    },
                    WorldPlayerSample {
                        t: 0.0625,
                        feet: [12.0, 21.0, 30.0],
                        eye: 64.0,
                        pitch: 1.5,
                        yaw: -19.0,
                        alive: false,
                        health: 0,
                        flashed: 0.0,
                        weapon: None,
                        primary_weapon: None,
                        utility: PlayerUtility::default(),
                        scoped: false,
                        fov: None,
                    },
                ],
            }],
            bomb: vec![
                BombSample { t: 0.0, pos: [10.0, 20.0, 30.0], state: BombState::Carried, carrier: Some("sh1ro".into()), site: None, defuser: None, defuse_length: None, defuse_remaining: None },
                BombSample {
                    t: 4.5,
                    pos: [733.87, -773.98, -399.97],
                    state: BombState::Planted,
                    carrier: None,
                    site: Some("A".into()),
                    defuser: Some("xertioN".into()),
                    defuse_length: Some(5.0),
                    defuse_remaining: Some(4.2),
                },
            ],
            round: Some(RoundMeta {
                number: Some(2),
                clock_offset: 28.0,
                round_time: 115.0,
                bomb_planted_at: Some(4.5),
                bomb_timer: 40.0,
                t_score: Some(0),
                ct_score: Some(1),
                t_team: Some("Team Spirit".into()),
                ct_team: Some("G2 Esports".into()),
                label: Some("Team Spirit vs G2 Esports, round 2".into()),
            }),
            ..Scene::new("de_nuke")
        }
        .validated()
        .unwrap();

        let text = scene_text(&scene);
        // Each sample sits on its own line, and the string literal inside the player name stays intact.
        assert!(text.contains("\n \"players\":["));
        assert!(text.contains("\n \"bomb\":["));
        assert!(text.contains("\n \"round\":{"));
        assert!(text.contains("\n  {\"t\":0.0,"));
        assert!(text.contains("\"name\":\"xertioN {\\\"t\\\":1}\""));
        let parsed = Scene::parse(&text).unwrap();
        assert_eq!(parsed, scene);
    }

    #[test]
    fn effect_end_tick_respects_extinguished_and_unignited_throws() {
        let dt = 1.0 / 64.0;
        let base = |grenade: Grenade, effect_duration: Option<f64>, ignites: Option<bool>| Thrown {
            k: 0,
            grenade,
            player: None,
            steamid: None,
            side: Some(Side::Ct),
            round: Some(2),
            round_seconds: Some(13.0),
            round_index: Some(1),
            tick: 1000,
            detonation_tick: 1100,
            detonation: [0.0; 3],
            effect_duration,
            ignites,
            flight: Vec::new(),
        };
        assert_eq!(base(Grenade::Incendiary, Some(2.766), None).effect_end_tick(dt), 1100 + 178);
        assert_eq!(base(Grenade::Molotov, None, Some(false)).effect_end_tick(dt), 1100);
        assert_eq!(base(Grenade::He, None, None).effect_end_tick(dt), 1100 + 320);
        assert_eq!(base(Grenade::Flash, None, None).effect_end_tick(dt), 1100 + 192);
    }

    #[test]
    fn round_contains_tick_excludes_next_rounds_start() {
        let r = awpy::Round {
            round_num: 1,
            start_tick: Some(1000),
            freeze_end_tick: Some(2000),
            end_tick: 5000,
            official_end_tick: Some(5400),
            ..Default::default()
        };
        assert!(!round_contains_tick(&r, 999));
        assert!(round_contains_tick(&r, 1000));
        assert!(round_contains_tick(&r, 5399));
        assert!(!round_contains_tick(&r, 5400));
    }

    #[test]
    fn player_key_distinguishes_humans_and_bots() {
        assert_eq!(PlayerKey::from_parts(Some(76561198000000001), Some("donk")), Some(PlayerKey::Steam(76561198000000001)));
        assert_eq!(PlayerKey::from_parts(Some(0), Some("BOT Gabe")), Some(PlayerKey::Bot("BOT Gabe".into())));
        assert_eq!(PlayerKey::from_parts(None, Some("")), None);
    }
    #[test]
    fn weapon_normalization_and_firearm_filtering_exclude_knives_and_grenades() {
        assert_eq!(normalize_weapon_name("weapon_ak47"), "ak47");
        assert_eq!(normalize_weapon_name("WEAPON_M4A1_SILENCER"), "m4a1_silencer");
        assert_eq!(normalize_weapon_name("  "), "unknown");

        assert!(is_firearm_weapon("weapon_ak47"));
        assert!(is_firearm_weapon("awp"));
        assert!(is_firearm_weapon("taser"));
        assert!(!is_firearm_weapon("weapon_knife_karambit"));
        assert!(!is_firearm_weapon("bayonet"));
        assert!(!is_firearm_weapon("weapon_smokegrenade"));
        assert!(!is_firearm_weapon("flashbang"));
        assert!(!is_firearm_weapon("hegrenade"));
        assert!(!is_firearm_weapon("molotov"));
        assert!(!is_firearm_weapon("incgrenade"));
        assert!(!is_firearm_weapon("c4"));
    }

    #[test]
    fn kill_and_shot_extraction_maps_flags_hits_and_burst_caps() {
        let dt = 1.0 / 64.0;
        let kill = awpy::Kill {
            tick: 1128,
            attacker_steamid: Some(101),
            attacker_name: Some("donk".into()),
            attacker_side: Some("terrorist".into()),
            victim_steamid: Some(202),
            victim_name: Some("NiKo".into()),
            victim_side: Some("counter-terrorist".into()),
            victim_x: Some(500.0),
            victim_y: Some(200.0),
            victim_z: Some(0.0),
            weapon: "weapon_ak47".into(),
            headshot: true,
            thrusmoke: true,
            assist_flash: true,
            penetrated: 1,
            ..Default::default()
        };
        let kills = extract_round_kills(&[&kill], 1000, 2000, dt);
        assert_eq!(kills.len(), 1);
        let k = &kills[0];
        assert!((k.t - 2.0).abs() < 1e-4);
        assert_eq!((k.attacker.as_deref(), k.attacker_side, k.victim.as_str(), k.victim_side, k.weapon.as_str()), (Some("donk"), Some(Side::T), "NiKo", Some(Side::Ct), "ak47"));
        assert!((k.headshot, k.thrusmoke, k.assisted_flash, k.penetrated) == (true, true, true, true));

        // Direct kill shot locks onto victim head (+60 u); knife swing is ignored; miss projects along aim ray.
        let hit_shot = awpy::Shot {
            tick: 1128,
            steamid: Some(101),
            name: Some("donk".into()),
            side: Some("terrorist".into()),
            x: Some(100.0),
            y: Some(200.0),
            z: Some(0.0),
            pitch: Some(0.0),
            yaw: Some(0.0),
            weapon: "weapon_ak47".into(),
            ..Default::default()
        };
        let knife_shot = awpy::Shot { tick: 1130, weapon: "weapon_knife_butterfly".into(), ..hit_shot.clone() };
        let miss_shot = awpy::Shot { tick: 1200, pitch: Some(0.0), yaw: Some(90.0), ..hit_shot.clone() };
        let shots = extract_round_shots(&[&hit_shot, &knife_shot, &miss_shot], &[&kill], &[], &[], 1000, 2000, dt);
        assert_eq!(shots.len(), 2, "knife swing filtered out: {shots:?}");
        assert_eq!(shots[0].target, [500.0, 200.0, 60.0], "headshot kill locks onto victim head");
        assert!((shots[1].target[1] - (200.0 + 1200.0)).abs() < 1.0, "miss projects along +Y aim: {:?}", shots[1]);

        // Rapid automatic burst thinning & hard cap preserve hit shots and stay within cap.
        let mk_shot = |t: f64| ShotEvent { t, origin: [0.0, 0.0, 64.0], target: [500.0, 0.0, 64.0], side: Side::T, weapon: "mp9".into() };
        let shooter = Some(PlayerKey::Steam(101));
        let mut burst = Vec::new();
        for i in 0..40 {
            let t = i as f64 * 0.05; // 20 shots/sec
            let is_hit = i == 7 || i == 25;
            burst.push((mk_shot(t), is_hit, shooter.clone()));
        }
        let thinned = sample_and_cap_shots(burst, 10);
        assert!(thinned.len() <= 10);
        assert!(thinned.iter().any(|s| (s.t - 0.35).abs() < 1e-9), "hit shot #7 preserved");
        assert!(thinned.iter().any(|s| (s.t - 1.25).abs() < 1e-9), "hit shot #25 preserved");
        assert!(thinned.windows(2).all(|w| w[1].t >= w[0].t), "time order preserved");
    }

    #[test]
    fn firearm_slot_priority_ranks_primary_above_secondary_above_utility() {
        assert_eq!(firearm_slot_priority("awp"), 2);
        assert_eq!(firearm_slot_priority("ak47"), 2);
        assert_eq!(firearm_slot_priority("m4a1_silencer"), 2);
        assert_eq!(firearm_slot_priority("mp9"), 2);
        assert_eq!(firearm_slot_priority("galilar"), 2);
        assert_eq!(firearm_slot_priority("usp_silencer"), 1);
        assert_eq!(firearm_slot_priority("glock"), 1);
        assert_eq!(firearm_slot_priority("deagle"), 1);
        assert_eq!(firearm_slot_priority("knife_butterfly"), 0);
        assert_eq!(firearm_slot_priority("smokegrenade"), 0);
        assert_eq!(firearm_slot_priority("c4"), 0);
    }

    #[test]
    fn spectate_stride_stays_64hz_within_max_samples_and_downsample_preserves_state_changes() {
        assert_eq!(spectate_stride_for_span(640), 1);
        assert_eq!(spectate_stride_for_span(8000), 1);
        assert_eq!(spectate_stride_for_span(12800), 2);

        let mut samples: Vec<WorldPlayerSample> = (0..=16)
            .map(|i| WorldPlayerSample {
                t: f64::from(i) / 64.0,
                feet: [f64::from(i), 0.0, 0.0],
                eye: 64.0,
                pitch: 0.0,
                yaw: 0.0,
                alive: true,
                health: if i >= 5 { 80 } else { 100 },
                flashed: 0.0,
                weapon: Some(if i >= 10 { "awp" } else { "knife" }.into()),
                primary_weapon: None,
                utility: PlayerUtility::default(),
                scoped: i >= 12,
                fov: (i >= 12).then_some(30.53),
            })
            .collect();
        downsample_world_samples(&mut samples, 4.0 / 64.0);
        // Preserves start (0), health drop (5), weapon switch (10), scope onset (12), and end (16), while thinning intermediate ticks
        let ticks: Vec<i32> = samples.iter().map(|s| (s.t * 64.0).round() as i32).collect();
        assert!(ticks.contains(&0) && ticks.contains(&5) && ticks.contains(&10) && ticks.contains(&12) && ticks.contains(&16), "{ticks:?}");
        assert!(samples.len() <= 9, "thinned from 17 samples to {}", samples.len());
    }

    #[test]
    fn scope_fov_converts_cs2_4x3_and_zoom_levels_accurately() {
        assert!((vertical_fov_from_cs2(90.0) - 73.74).abs() < 0.02);
        assert!((vertical_fov_from_cs2(40.0) - 30.54).abs() < 0.02);
        assert!((vertical_fov_from_cs2(15.0) - 11.28).abs() < 0.02);
        assert!((vertical_fov_from_cs2(10.0) - 7.51).abs() < 0.02);

        // Unscoped always emits None
        assert_eq!(resolve_scope_fov(false, Some("awp"), 40, Some(1)), None);
        // Direct m_iFOV wins when valid (5..=85)
        assert_eq!(resolve_scope_fov(true, Some("awp"), 40, Some(1)), Some(30.54));
        assert_eq!(resolve_scope_fov(true, Some("awp"), 10, Some(2)), Some(7.51));
        assert_eq!(resolve_scope_fov(true, Some("ssg08"), 15, Some(2)), Some(11.28));
        // Falls back to m_zoomLevel when m_iFOV is 0 or 90
        assert_eq!(resolve_scope_fov(true, Some("awp"), 0, Some(1)), Some(30.54));
        assert_eq!(resolve_scope_fov(true, Some("awp"), 90, Some(2)), Some(7.51));
        assert_eq!(resolve_scope_fov(true, Some("ssg08"), 0, Some(2)), Some(11.28));
        assert_eq!(resolve_scope_fov(true, Some("aug"), 0, Some(1)), Some(34.52));
        // Neither m_iFOV nor zoom_level available -> None (renderer uses default single-zoom)
        assert_eq!(resolve_scope_fov(true, Some("awp"), 0, None), None);
    }
}

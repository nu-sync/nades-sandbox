//! A CS2 demo's grenade throws, and one of them as a scene file with its player's track (S66): where the player stood
//! and looked from some seconds before the throw until some seconds after the grenade went off, what they held down,
//! and where the grenade flew, tick by tick. nades-sandbox plays the scene; it reads no demo itself.
//!
//! A demo records every tick's entities, not the keys: forward, back, left and right are read from which way the
//! player moves against their view, jump from the pawn's last jump, crouch and walk from its movement state, and the
//! mouse buttons from the grenade in the hand (its pin pulled, and its throw strength: 1 left, 0 right, between both).

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use awpy::Parser;
use nades_control::scene::{Click, Grenade, Input, Movement, PlayerSample, PlayerTrack, Scene, SceneThrow, Side, ViewModel};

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
    /// The tick the grenade left the hand (its projectile's first), and the tick and place it went off: a smoke's
    /// cloud, a fire's start, a flash's or HE's last tick, where a decoy came to rest.
    pub tick: i32,
    pub detonation_tick: i32,
    pub detonation: [f64; 3],
    /// Where the grenade was at each tick from leaving the hand until it went off.
    flight: Vec<(i32, [f64; 3])>,
}

/// A demo opened for its throws.
pub struct Demo {
    parser: Parser,
    pub map: String,
    /// Seconds a tick.
    pub tick_seconds: f64,
    pub throws: Vec<Thrown>,
}

fn side(name: Option<&str>) -> Option<Side> {
    match name? {
        "terrorist" => Some(Side::T),
        "counter-terrorist" => Some(Side::Ct),
        _ => None,
    }
}

impl Demo {
    pub fn open(path: &Path) -> Result<Self> {
        let parser = Parser::from_file(path).with_context(|| format!("opening {}", path.display()))?;
        let map = parser.file_header()?.map_name.filter(|m| !m.is_empty()).context("the demo names no map")?;
        let tick_seconds = f64::from(parser.parse_init()?.tick_interval());
        let rounds = parser.rounds()?;
        let (smokes, fires) = (parser.smokes()?, parser.fires()?);
        // the projectiles' samples, in tick order: each throw's own, by its entity and first tick
        let samples = parser.grenades()?;
        let mut flights: Vec<Vec<&awpy::Grenade>> = Vec::new();
        let mut index = std::collections::HashMap::new();
        for s in &samples {
            let key = (s.entity_id, s.entity_serial, s.start_tick);
            let k = *index.entry(key).or_insert_with(|| {
                flights.push(Vec::new());
                flights.len() - 1
            });
            flights[k].push(s);
        }
        let mut throws: Vec<Thrown> = Vec::new();
        for flight in &flights {
            let first = flight[0];
            let Some(grenade) = Grenade::parse(&first.grenade_type) else { continue };
            let place = |s: &awpy::Grenade| [f64::from(s.x), f64::from(s.y), f64::from(s.z)];
            let key = (first.entity_id, first.entity_serial, first.start_tick);
            let last = *flight.last().expect("a flight has a sample");
            let (detonation_tick, detonation) = match grenade {
                Grenade::Smoke => smokes.iter().find(|s| (s.entity_id, s.entity_serial) == (key.0, key.1) && s.start_tick >= key.2).map_or((last.tick, place(last)), |s| (s.start_tick, [f64::from(s.x), f64::from(s.y), f64::from(s.z)])),
                Grenade::Molotov | Grenade::Incendiary => fires
                    .iter()
                    .filter(|f| f.thrower_steamid == first.thrower_steamid && (key.2..=last.tick + 16).contains(&f.start_tick))
                    .min_by_key(|f| (f.start_tick - last.tick).abs())
                    .map_or((last.tick, place(last)), |f| (f.start_tick, [f64::from(f.x), f64::from(f.y), f64::from(f.z)])),
                // where it stopped moving
                Grenade::Decoy => flight.iter().rev().take_while(|s| place(s) == place(last)).last().copied().map_or((last.tick, place(last)), |s| (s.tick, place(s))),
                Grenade::Flash | Grenade::He => (last.tick, place(last)),
            };
            let round = rounds.iter().find(|r| r.start_tick.is_some_and(|s| s <= key.2) && key.2 <= r.official_end_tick.unwrap_or(r.end_tick));
            throws.push(Thrown {
                k: 0,
                grenade,
                player: first.thrower_name.clone(),
                steamid: first.thrower_steamid,
                side: side(first.thrower_side.as_deref()),
                round: round.map(|r| r.round_num),
                round_seconds: round.and_then(|r| r.freeze_end_tick).map(|f| f64::from(key.2 - f) * tick_seconds),
                tick: key.2,
                detonation_tick,
                detonation,
                flight: flight.iter().filter(|s| s.tick <= detonation_tick).map(|s| (s.tick, place(s))).collect(),
            });
        }
        throws.sort_by_key(|t| t.tick);
        for (k, t) in throws.iter_mut().enumerate() {
            t.k = k;
        }
        Ok(Self { parser, map, tick_seconds, throws })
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
        let mut weapon_def_keys: std::collections::HashMap<String, Option<u64>> = std::collections::HashMap::new();
        let mut cached_pawn: Option<i32> = None;
        self.parser.run_to_end_filtered(&classes, |ctx| {
            let tick = ctx.tick();
            if tick < from || tick > to {
                return;
            }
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
            let item = active_weapon.and_then(|w| {
                let class = w.class_name.as_ref();
                let key = match weapon_def_keys.get(class) {
                    Some(&k) => k,
                    None => {
                        let k = ctx.serializers().get(class).and_then(|s| s.resolve_field_key("m_AttributeManager.m_Item.m_iItemDefinitionIndex"));
                        weapon_def_keys.insert(class.to_string(), k);
                        k
                    }
                }?;
                item_name(w.get_i64(Some(key)))
            });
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
        let round = |v: f64, places: i32| (v * 10f64.powi(places)).round() / 10f64.powi(places);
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
                PlayerSample { t: round(seconds(r.tick), 6), feet: r.feet.map(|v| round(v, 2)), eye: round(if r.eye > 0.0 { r.eye } else { 64.0 }, 2), pitch: round(r.angles[0].clamp(-90.0, 90.0), 3), yaw: round(r.angles[1], 3), inputs }
            })
            .collect();
        // what was in the hand, a row a change
        let mut held: Vec<nades_control::scene::Held> = Vec::new();
        for r in &raw {
            if let Some(item) = r.item
                && held.last().is_none_or(|h| h.item != item)
            {
                held.push(nades_control::scene::Held { t: round(seconds(r.tick), 6), item: item.to_string() });
            }
        }
        // the flight a row a tick, without the ticks the demo repeats
        let mut flight: Vec<[f64; 4]> = Vec::new();
        for (tick, [x, y, z]) in &thrown.flight {
            let t = round(seconds(*tick), 6);
            if flight.last().is_none_or(|last| t > last[0]) {
                flight.push([t, round(*x, 2), round(*y, 2), round(*z, 2)]);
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
        let lasting = |g: Grenade| match g {
            Grenade::Smoke => SMOKE_LASTS,
            Grenade::Molotov | Grenade::Incendiary => FIRE_LASTS,
            Grenade::He | Grenade::Flash | Grenade::Decoy => 1.0,
        };
        let around: Vec<&Thrown> = self.throws.iter().filter(|t| t.k != k && t.round == thrown.round && t.flight.len() >= 2 && t.tick <= last && t.detonation_tick + ticks(lasting(t.grenade)) >= first).take(nades_control::scene::MAX_THROWS - 1).collect();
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
            start: round(lead + (-samples[0].t - release_after).max(0.0), 6),
            label: Some(label),
            player: Some(PlayerTrack { name: thrown.player.clone(), side: thrown.side, flight, held, gloves: gloves.map(str::to_string), viewmodel: view, samples }),
            ..SceneThrow::new(thrown.grenade, stood.feet.map(|v| round(v, 2)), round(at.angles[0].clamp(-89.0, 89.0), 3), round(at.angles[1], 3))
        };
        let mut throws = vec![throw];
        throws.extend(around.iter().map(|t| self.other(t, origin)));
        Scene { throws, ..Scene::new(&self.map) }.validated().map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))
    }

    /// Another player's throw as the scene needs it to show what it did: its recorded flight, begun at its own tick
    /// after `origin`, thrown from where the flight begins the way it first goes. Who threw it is not tracked.
    fn other(&self, t: &Thrown, origin: i32) -> SceneThrow {
        let round = |v: f64, places: i32| (v * 10f64.powi(places)).round() / 10f64.powi(places);
        let mut flight: Vec<[f64; 4]> = Vec::new();
        for (tick, [x, y, z]) in &t.flight {
            let at = round(f64::from(tick - t.tick) * self.tick_seconds, 6);
            if flight.last().is_none_or(|last| at > last[0]) && at >= 0.0 {
                flight.push([at, round(*x, 2), round(*y, 2), round(*z, 2)]);
            }
        }
        let (from, next) = (t.flight[0].1, t.flight.iter().map(|f| f.1).find(|p| *p != t.flight[0].1).unwrap_or(t.flight[0].1));
        let way = [next[0] - from[0], next[1] - from[1], next[2] - from[2]];
        let (yaw, pitch) = (way[1].atan2(way[0]).to_degrees(), -way[2].atan2(way[0].hypot(way[1])).to_degrees());
        let (pitch, yaw) = (round(if pitch.is_finite() { pitch.clamp(-89.0, 89.0) } else { 0.0 }, 3), round(if yaw.is_finite() { yaw } else { 0.0 }, 3));
        let feet = [round(from[0], 2), round(from[1], 2), round(from[2] - 64.0, 2)];
        let sample = PlayerSample { t: 0.0, feet, eye: 64.0, pitch, yaw, inputs: Vec::new() };
        SceneThrow {
            start: round(f64::from(t.tick - origin) * self.tick_seconds, 6),
            label: Some(format!("{}{}", t.player.as_deref().map(|p| format!("{p}: ")).unwrap_or_default(), t.grenade.name())),
            player: Some(PlayerTrack { name: t.player.clone(), side: t.side, flight, held: Vec::new(), gloves: None, viewmodel: None, samples: vec![sample] }),
            ..SceneThrow::new(t.grenade, feet, pitch, yaw)
        }
    }
}

/// How long a smoke stands and a fire burns, seconds, at the longest: a throw whose effect could still be on the map
/// when the player is watched comes into their scene.
const SMOKE_LASTS: f64 = 22.0;
const FIRE_LASTS: f64 = 7.5;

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

/// A player pawn's fields, resolved once.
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
        let origin = |axis: &str| pawn(&format!("CBodyComponent.m_skeletonInstance.m_vecOrigin.{axis}"));
        Self {
            controller: pawn("m_hController"),
            steamid: of("CCSPlayerController", "m_steamID"),
            weapon: pawn("m_pWeaponServices.m_hActiveWeapon"),
            gloves: pawn("m_EconGloves.m_iItemDefinitionIndex"),
            viewmodel_fov: pawn("m_flViewmodelFOV"),
            viewmodel_offset: ["m_flViewmodelOffsetX", "m_flViewmodelOffsetY", "m_flViewmodelOffsetZ"].map(pawn),
            health: pawn("m_iHealth"),
            cell: ["m_cellX", "m_cellY", "m_cellZ"].map(origin),
            offset: ["m_vecX", "m_vecY", "m_vecZ"].map(origin),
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

/// A scene file's text with a sample a line: a track is a thousand samples, which pretty-printed is a line a number.
pub fn scene_text(scene: &Scene) -> String {
    let raw = serde_json::to_string(scene).expect("a scene serializes");
    let mut out = String::with_capacity(raw.len() + raw.len() / 16 + 1);
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &raw[i..];
        let matched = if rest.starts_with("{\"t\":") {
            Some(("\n  {\"t\":", 5))
        } else if rest.starts_with("\"throws\":[{") {
            Some(("\n \"throws\":[{", 11))
        } else if rest.starts_with("\"player\":{") {
            Some(("\n \"player\":{", 10))
        } else if rest.starts_with("\"flight\":[") {
            Some(("\n \"flight\":[", 10))
        } else if rest.starts_with("\"samples\":[") {
            Some(("\n \"samples\":[", 11))
        } else {
            None
        };
        if let Some((rep, len)) = matched {
            out.push_str(rep);
            i += len;
        } else {
            let ch = rest.chars().next().expect("valid utf8");
            out.push(ch);
            i += ch.len_utf8();
        }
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
}

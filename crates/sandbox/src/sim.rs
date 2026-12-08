//! The simulator: a scene's throw through nades-physics (its release, its flight with the bounces, where and when it
//! goes off) and nades-effects (the smoke's grid, filled by the scene's `fill_cloud`; the fire's flames, drawn by the
//! scene's `build_fire`), made into a stage the renderer draws. A throw is simulated once per spot, angles and
//! technique; its start time only places it on the scene's clock.
//!
//! What a frame of the scene draws is put together here too ([`show`]), for the window, `--render` and videos alike:
//! every throw at its own time (seconds after its detonation), the arcs, the smokes and the strongest light.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

use glam::DVec3;
use nades_control::scene::{Annotation, BombSample, BombState, Click, Grenade, KillEvent, Movement, PlayerSample, Scene, ScenePlayer, SceneThrow, ShotEvent, Side, ViewModel, WorldPlayerSample};
use nades_render::Gpu;
use nades_render::map::{FrameEffects, MAX_THROW_LIGHTS, Map, PointLight};
use nades_render::smoke::{SmokeBlast, SmokeFrame, TINT_CT, TINT_NEUTRAL, TINT_T};
use nades_render::throw::{Arc as ArcMesh, FlightTrail, TacticalAnnotation, TacticalBomb, TacticalDeathMarker, TacticalFlash, TacticalPlayer, TacticalTracer, TrailSample};
use nades_scene::camera::{ShotCamera, View as CsView, angles_to, vertical_fov};
use nades_scene::collider::Collider;

use crate::collider::Colliders;
use nades_scene::smoke::{
    BLAST_DURATION, BLAST_FEATHER, BLAST_INFLUENCE, BLAST_PRE_WINDOW, BLAST_RADIUS, BlastSource, Cloud, MAX_BLASTS, blast_hits_cloud, blast_mask, fill_cloud, smoke_volume, voxel_light,
};
use nades_scene::stage::{Simulated, Stage, build_stage, nade_color};

pub fn grenade(g: Grenade) -> nades_physics::Grenade {
    match g {
        Grenade::Smoke => nades_physics::Grenade::Smoke,
        Grenade::Flash => nades_physics::Grenade::Flash,
        Grenade::He => nades_physics::Grenade::He,
        Grenade::Molotov => nades_physics::Grenade::Molotov,
        Grenade::Incendiary => nades_physics::Grenade::Incendiary,
        Grenade::Decoy => nades_physics::Grenade::Decoy,
    }
}

pub fn drawn(g: Grenade) -> nades_scene::stage::Grenade {
    match g {
        Grenade::Smoke => nades_scene::stage::Grenade::Smoke,
        Grenade::Flash => nades_scene::stage::Grenade::Flash,
        Grenade::He => nades_scene::stage::Grenade::He,
        Grenade::Molotov => nades_scene::stage::Grenade::Molotov,
        Grenade::Incendiary => nades_scene::stage::Grenade::Incendiary,
        Grenade::Decoy => nades_scene::stage::Grenade::Decoy,
    }
}

/// A scene's throw as the physics takes it.
pub fn physics_throw(t: &SceneThrow) -> nades_physics::Throw {
    nades_physics::Throw {
        grenade: grenade(t.grenade),
        feet: t.feet,
        pitch: t.pitch,
        yaw: t.yaw,
        crouch: t.crouch,
        movement: match t.movement {
            Movement::Stand => nades_physics::Movement::Stand,
            Movement::Walk => nades_physics::Movement::Walk,
            Movement::Run => nades_physics::Movement::Run,
            Movement::Jumpthrow => nades_physics::Movement::Jumpthrow,
            Movement::RunJumpthrow => nades_physics::Movement::RunJumpthrow,
        },
        click: match t.click {
            Click::Left => nades_physics::Click::Left,
            Click::Middle => nades_physics::Click::Middle,
            Click::Right => nades_physics::Click::Right,
        },
        speed: t.speed,
    }
}

/// What a throw's simulation depends on: everything but its start and label, hashed into 128 bits with zero heap
/// allocations per frame.
pub fn key(t: &SceneThrow) -> [u64; 2] {
    let mut h1 = 0xcbf2_9ce4_8422_2325u64;
    let mut h2 = 0x9e37_79b9_7f4a_7c15u64;
    let mut feed = |v: u64| {
        h1 = (h1 ^ v).wrapping_mul(0x0000_0100_0000_01b3);
        h2 = (h2 ^ v.rotate_left(29)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    };
    feed(t.grenade as u64);
    for c in t.feet {
        feed(c.to_bits());
    }
    feed(t.pitch.to_bits());
    feed(t.yaw.to_bits());
    feed(u64::from(t.crouch));
    feed(t.movement as u64);
    feed(t.click as u64);
    feed(t.speed.map_or(u64::MAX, f64::to_bits));
    feed(t.side.map_or(u64::MAX, |s| s as u64));
    feed(t.effect_duration.map_or(u64::MAX, f64::to_bits));
    feed(u64::from(t.ignites_ground()));
    if let Some(p) = &t.player {
        feed(1);
        feed(p.flight.len() as u64);
        if let Some(first) = p.flight.first() {
            for c in first {
                feed(c.to_bits());
            }
        }
        if let Some(last) = p.flight.last() {
            for c in last {
                feed(c.to_bits());
            }
        }
        feed(p.samples.len() as u64);
        if let Some((a, b)) = p.span() {
            feed(a.to_bits());
            feed(b.to_bits());
        }
        if let Some(name) = &p.name {
            for b in name.as_bytes() {
                feed(u64::from(*b));
            }
        }
        feed(p.side.map_or(u64::MAX, |s| s as u64));
    } else {
        feed(0);
    }
    [h1, h2]
}

/// The thrower's eye as they set up the throw: their feet, 64 up standing, 46 crouched.
pub fn thrower_eye(t: &SceneThrow) -> CsView {
    let eye = nades_physics::eye(&physics_throw(t));
    CsView { eye, pitch: t.pitch, yaw: t.yaw, fov: vertical_fov() }
}

/// The flight alone, for the throw tool's preview arc: where it flies and where it goes off.
#[cfg(feature = "gui")]
pub fn preview(t: &SceneThrow, colliders: Option<&Colliders>) -> nades_physics::Path {
    let throw = physics_throw(t);
    nades_physics::fly(&nades_physics::release(&throw), throw.grenade, colliders.map(|c| &c.flight))
}

/// One throw simulated: its flight, its stage, its smoke's lit volume, the result shot over what it left.
pub struct Built {
    pub throw: SceneThrow,
    pub path: nades_physics::Path,
    pub stage: Stage,
    /// 32³ RGBA texels, lit against the collider.
    pub volume: Option<Vec<u8>>,
    pub result: ShotCamera,
    /// A number for the throw's smoke on the GPU.
    pub id: u64,
    /// How long the simulation took, flight and effect (ms).
    pub ms: f64,
}

impl Built {
    /// Seconds on the scene's clock when it goes off, for a throw starting at `start`.
    pub fn detonates_at(&self, start: f64) -> f64 {
        start + self.path.detonation.t
    }

    /// Seconds after its detonation at `t` on the scene's clock.
    pub fn local(&self, start: f64, t: f64) -> f64 {
        t - self.detonates_at(start)
    }

    /// When what it leaves is gone, on the scene's clock.
    pub fn ends_at(&self, start: f64) -> f64 {
        self.detonates_at(start) + self.stage.duration
    }

    /// Seconds on the scene's clock when the grenade leaves the hand, for a throw starting at `start`.
    pub fn releases_at(&self, start: f64) -> f64 {
        start + self.path.release.t
    }

    /// The scene's seconds its player's track covers, when it has one.
    pub fn tracked(&self, start: f64) -> Option<(f64, f64)> {
        let (from, to) = self.throw.player.as_ref()?.span()?;
        Some((self.releases_at(start) + from, self.releases_at(start) + to))
    }

    /// Its tracked player at `t` on the scene's clock (before the track, its first sample; after it, its last).
    pub fn player_at(&self, start: f64, t: f64) -> Option<PlayerSample> {
        self.throw.player.as_ref()?.at(t - self.releases_at(start))
    }

    /// How far what it left reaches from where a camera looks at it: its smoke's or fire's farthest point.
    pub fn reach(&self) -> f64 {
        self.stage.body.iter().map(|p| p.distance(self.stage.focus)).fold(0.0, f64::max)
    }

    /// What it did, on the scene's clock for a throw starting at `start`: the throw's `k`-th in its scene.
    pub fn report(&self, k: usize, start: f64) -> nades_control::scene::ThrowReport {
        use nades_control::scene::{FlightPoint, ThrowReport};
        let point = |t: f64, at: DVec3, normal: Option<DVec3>| FlightPoint { t: start + t, at: at.to_array(), normal: normal.map(|n| n.to_array()) };
        let (r, d) = (self.path.release, self.path.detonation);
        let bounces: Vec<FlightPoint> = self.path.bounces.iter().map(|b| point(b.t, b.pos, Some(b.normal))).collect();
        ThrowReport {
            throw: k,
            grenade: self.throw.grenade,
            start,
            release: point(r.t, r.p0, None),
            velocity: r.v0.to_array(),
            landing: self.path.bounces.iter().find(|b| b.normal.z > 0.7).map(|b| point(b.t, b.pos, Some(b.normal))),
            bounces,
            detonation: point(d.t, d.pos, d.normal),
            flight_seconds: d.t - r.t,
            effect_seconds: self.stage.duration,
            effect_focus: self.stage.focus.to_array(),
            smoke_voxels: self.stage.cloud.as_ref().map(|c| c.count),
            fire_flames: self.stage.fire.as_ref().map(|f| f.flames.len()),
            practice: nades_physics::practice_command(&physics_throw(&self.throw)),
            recorded: recorded_flight(&self.throw).is_some(),
            ms: self.ms,
        }
    }

    /// The arc of its flight.
    pub fn arc(&self, strong: bool) -> ArcMesh {
        let flight = self.stage.flight.as_ref();
        // no mark where it leaves the hand: from the thrower's eye that is a disk filling the view
        let marks = flight.map(|f| f.marks().into_iter().skip(1).collect()).unwrap_or_default();
        ArcMesh { points: flight.map(|f| f.points.clone()).unwrap_or_default(), marks, color: nade_color(self.stage.grenade), strong }
    }
}

/// Simulates `t` against the map's `colliders` (without them the grenade flies through walls and leaves no smoke or
/// fire): the flight against the grenade's, the smoke, the fire and the cameras against line of sight; its smoke lit
/// from `toward_sun`.
pub fn simulate(t: &SceneThrow, colliders: Option<&Colliders>, toward_sun: DVec3) -> Built {
    simulate_as(t, colliders, Some(toward_sun))
}

/// [`simulate`] for a report of what the throw did (`--report`, the MCP's throws_simulate), which reads its flight and
/// stage alone: the smoke's lit volume and the result shot looked for through the collider are drawing's business and
/// are not made (1.8–2.8 ms a smoke, 0.1–0.4 ms any other throw). `volume` is None and `result` the stage's overview
/// from the thrower's side.
pub fn simulate_report(t: &SceneThrow, colliders: Option<&Colliders>) -> Built {
    simulate_as(t, colliders, None)
}

/// [`simulate`], or with no `toward_sun` [`simulate_report`].
fn simulate_as(t: &SceneThrow, colliders: Option<&Colliders>, toward_sun: Option<DVec3>) -> Built {
    use std::hash::{Hash, Hasher};
    let started = Instant::now();
    let throw = physics_throw(t);
    let release = nades_physics::release(&throw);
    // a recorded flight is the throw's own, from the moment the technique lets go; else the physics flies it
    let path = match recorded_flight(t) {
        Some(flight) => recorded_path(flight, release.t),
        None => nades_physics::fly(&release, throw.grenade, colliders.map(|c| &c.flight)),
    };
    let collider = colliders.map(|c| &c.sight);
    let det = path.detonation;
    let deploys = t.effect_duration.is_none_or(|d| d > 0.0);
    let mut cloud = if deploys {
        match (t.grenade, collider) {
            (Grenade::Smoke, Some(c)) => fill_cloud(&nades_effects::smoke_grid(det.pos, c), det.pos),
            _ => None,
        }
    } else {
        None
    };
    if let (Some(c), Some(dur)) = (&mut cloud, t.effect_duration) {
        c.hold_seconds = (dur - 2.5).max(0.5);
    }
    let mut flames = if t.ignites_ground() && deploys {
        match (t.grenade, collider) {
            (Grenade::Molotov, Some(c)) => nades_effects::fire_flames_of(nades_scene::fire::FireKind::Molotov, det.pos, c),
            (Grenade::Incendiary, Some(c)) => nades_effects::fire_flames_of(nades_scene::fire::FireKind::Incendiary, det.pos, c),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    if let Some(dur) = t.effect_duration {
        for f in &mut flames {
            f.end = dur;
        }
    }
    let mut stage = build_stage(Simulated { grenade: drawn(t.grenade), thrower: thrower_eye(t), flight: path.points.clone(), release: release.t, detonation: (det.t, det.pos), cloud, flames });
    if !deploys || (!t.ignites_ground() && drawn(t.grenade).is_fire()) {
        stage.duration = 0.0;
    }
    let volume = toward_sun.and_then(|sun| {
        let cloud = stage.cloud.as_ref()?;
        let light = collider.map(|c| voxel_light(cloud, sun, c));
        Some(smoke_volume(cloud, light.as_ref()))
    });
    let result = stage.result_camera(collider.filter(|_| toward_sun.is_some()));
    let mut hasher = std::hash::DefaultHasher::new();
    key(t).hash(&mut hasher);
    Built { throw: t.clone(), path, stage, volume, result, id: hasher.finish(), ms: started.elapsed().as_secs_f64() * 1e3 }
}

/// A throw's recorded flight, when its player's track has one long enough to draw.
fn recorded_flight(t: &SceneThrow) -> Option<&[[f64; 4]]> {
    t.player.as_ref().map(|p| p.flight.as_slice()).filter(|f| f.len() >= 2)
}

/// A recorded flight as the physics' path, let go `released` seconds after the throw starts: its rows as the points,
/// its end as the detonation, and a bounce wherever it turns more sharply than gravity alone turns a grenade.
fn recorded_path(flight: &[[f64; 4]], released: f64) -> nades_physics::Path {
    let points: Vec<(f64, DVec3)> = flight.iter().map(|&[t, x, y, z]| (released + t, DVec3::new(x, y, z))).collect();
    // the velocity over each step, and so each turn between two steps
    let steps: Vec<DVec3> = points.windows(2).map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0)).collect();
    let mut bounces: Vec<nades_physics::Bounce> = Vec::new();
    for (turn, &(t, pos)) in steps.windows(2).zip(&points[1..]) {
        // what gravity adds in a tick is a few units a second; a surface takes tens. One bounce is a turn over two
        // ticks' rows at most: the tick it hits in, and the one it leaves in
        let turned = turn[1] - turn[0];
        let fresh = bounces.last().is_none_or(|b| t - b.t > 0.04);
        if fresh && turned.length() > 60.0 && turn[0].length() > 30.0 {
            bounces.push(nades_physics::Bounce { t, pos, normal: turned.normalize() });
        }
    }
    let (first, last) = (points[0], points[points.len() - 1]);
    // at rest on a floor at the end (a smoke, a decoy, a fire's start), the surface is the last bounce's
    let normal = bounces.last().filter(|b| b.pos.distance(last.1) < 8.0).map(|b| b.normal);
    nades_physics::Path { release: nades_physics::Release { t: first.0, p0: first.1, v0: steps[0] }, points, bounces, detonation: nades_physics::Detonation { t: last.0, pos: last.1, normal } }
}

/// The views of a throw as CS2 cameras, at `t` on the scene's clock.
pub mod views {
    use super::*;
    use crate::views::Orbit;
    use nades_control::scene::ViewName;

    /// The result shot over what the throw left.
    pub fn result(b: &Built) -> CsView {
        CsView { eye: b.result.eye, pitch: b.result.pitch, yaw: b.result.yaw, fov: vertical_fov() }
    }

    /// 80 units behind the grenade while it flies, looking where it goes; once it has gone off, from where it was a moment
    /// before, over what it left. With the collider, the camera stays on the grenade's side of any wall.
    pub fn follow(b: &Built, local: f64, collider: Option<&Collider>) -> CsView {
        let flight = b.stage.flight.as_ref();
        let points = &b.path.points;
        let at = |tau: f64| -> DVec3 {
            let when = b.path.detonation.t + tau;
            let i = points.partition_point(|(s, _)| *s <= when).clamp(1, points.len().max(2) - 1);
            match (points.get(i - 1), points.get(i)) {
                (Some(&(s0, p0)), Some(&(s1, p1))) if s1 > s0 => p0.lerp(p1, ((when - s0) / (s1 - s0)).clamp(0.0, 1.0)),
                (Some(&(_, p)), _) => p,
                _ => b.stage.detonation,
            }
        };
        if flight.is_none() || points.len() < 2 {
            return result(b);
        }
        // the grenade a tenth of a second on, and where it was a third of a second ago: the camera trails it
        let local = local.max(b.stage.release_time);
        let (now, ahead) = (at(local.min(0.0)), at((local + 0.1).min(0.0)));
        let behind = at((local - 0.35).max(b.stage.release_time));
        let mut back = now - behind;
        back.z = back.z.max(-40.0);
        let back = if back.length() < 1.0 { (now - b.stage.thrower.eye).normalize_or(DVec3::X) } else { back.normalize() };
        // once it has gone off, the camera rises over a second and a half until it looks down on what it left (the sky
        // is open more often than the ground behind is)
        let k = (local.max(0.0) / 1.5).min(1.0);
        let away_from = 80.0 + k * 60.0;
        let rise = 18.0 + k * (b.reach() + 120.0);
        let mut eye = now - back * away_from + DVec3::Z * rise;
        if let Some(c) = collider {
            let away = eye - now;
            if let Some(d) = c.hit_distance(now, away.normalize_or_zero(), away.length()) {
                eye = now + away.normalize_or_zero() * (d - 8.0).max(4.0);
            }
        }
        let look = if local < 0.0 { ahead + (ahead - now) * 1.5 } else { b.stage.focus };
        let (pitch, yaw) = angles_to(eye, look);
        CsView { eye, pitch, yaw, fov: vertical_fov() }
    }

    /// A tracked player's eye.
    pub fn eye(p: &PlayerSample) -> CsView {
        CsView { eye: DVec3::from_array(p.feet) + DVec3::Z * p.eye, pitch: p.pitch.clamp(-89.0, 89.0), yaw: p.yaw, fov: vertical_fov() }
    }

    /// A world player's first-person eye camera at `sample`, applying scoped zoom FOV when `apply_scope_fov` is true.
    pub fn world_eye_with_scope(sample: &WorldPlayerSample, apply_scope_fov: bool) -> CsView {
        CsView {
            eye: DVec3::from_array(sample.feet) + DVec3::Z * sample.eye,
            pitch: sample.pitch.clamp(-89.0, 89.0),
            yaw: sample.yaw,
            fov: pov_fov(sample, apply_scope_fov),
        }
    }

    /// A world player's first-person eye camera at `sample` (applies zoomed FOV when scoped).
    #[allow(dead_code)]
    pub fn world_eye(sample: &WorldPlayerSample) -> CsView {
        world_eye_with_scope(sample, true)
    }

    /// First-person spectator camera for `players[idx]` at scene time `t`, optionally applying scoped zoom FOV.
    pub fn spectate_with_scope(players: &[ScenePlayer], idx: usize, t: f64, apply_scope_fov: bool) -> Option<CsView> {
        players.get(idx)?.at(t).map(|s| world_eye_with_scope(&s, apply_scope_fov))
    }

    /// First-person spectator camera for `players[idx]` at scene time `t` (applies zoomed FOV when scoped).
    #[allow(dead_code)]
    pub fn spectate(players: &[ScenePlayer], idx: usize, t: f64) -> Option<CsView> {
        spectate_with_scope(players, idx, t, true)
    }

    /// `view` of `b` at its local time, `orbit` once it moves.
    pub fn camera(view: ViewName, b: &Built, local: f64, orbit: Option<&Orbit>, collider: Option<&Collider>) -> Option<CsView> {
        match view {
            ViewName::Free | ViewName::Spectate => None,
            ViewName::Thrower => Some(b.stage.thrower),
            // the throw's own clock: its detonation less its release is the flight
            ViewName::Player => Some(b.throw.player.as_ref().and_then(|p| p.at(local + b.path.detonation.t - b.path.release.t)).map_or(b.stage.thrower, |p| eye(&p))),
            ViewName::Follow => Some(follow(b, local, collider)),
            ViewName::Orbit => Some(orbit.map_or_else(|| result(b), Orbit::view)),
        }
    }

    /// The orbit around what `b` left, opening on its result shot.
    #[cfg(feature = "gui")]
    pub fn orbit(b: &Built) -> Orbit {
        Orbit::new(b.stage.focus, result(b))
    }
}

/// A throw on the scene's clock: what it built and when it starts.
pub type Placed = (Arc<Built>, f64);

/// Active first-person point-of-view mode for a rendered frame (reused by throw POV,
/// spectator POV, interactive spectate hotkeys, and first-person HUD overlays).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PovTarget {
    /// First-person POV of throw `k`'s recorded [`PlayerTrack`].
    Throw(usize),
    /// First-person spectator POV of [`Scene::players`]`[idx]`.
    Spectate(usize),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameOptions {
    pub accumulated: u32,
    pub lineup_flash: Option<usize>,
    /// Active first-person POV target: draws their held weapon viewmodel and self-culls their 3D figure.
    pub pov: Option<PovTarget>,
    /// Enables mid-round tactical game-state visualization.
    pub tactical: bool,
    /// Seconds to keep recent flash detonations visible as 3D tactical markers (0 = disabled).
    pub flash_hold_seconds: f64,
    /// Draw 3D tactical players from the scene's `players` list.
    pub show_players: bool,
    /// Draw X-ray silhouettes for occluded players behind walls or smoke.
    pub xray_players: bool,
    /// Draw tactical HUD overlays (round pill, killfeed, caption).
    pub show_hud: bool,
    /// Draw short-lived 3D gunfire bullet tracer lines.
    pub show_tracers: bool,
    /// Apply sniper scope FOV & hide hip-fire rifle viewmodel while scoped in POV mode.
    pub pov_scope_overlay: bool,
    /// Duration of fading 3D grenade flight trails in seconds (`0.0` disables with zero overhead).
    pub trail_seconds: f64,
}

/// Lifetime of standard gunfire tracers (seconds).
pub const TRACER_LIFETIME_SECONDS: f64 = 0.14;
/// Lifetime of high-caliber sniper gunfire tracers (seconds).
pub const TRACER_HEAVY_LIFETIME_SECONDS: f64 = 0.16;
/// How long fading floor death X markers stay visible after a player falls (seconds).
pub const DEATH_MARKER_SECONDS: f64 = 4.0;

fn is_heavy_tracer_weapon(weapon: &str) -> bool {
    matches!(weapon, "awp" | "ssg08" | "g3sg1" | "scar20")
}

/// Collects active 3D gunfire tracers at scene time `t`, clipping aim rays against `collider` so missed shots stop
/// cleanly on map surfaces and offsetting POV camera-origin shots forward from the lens.
pub fn active_tracers(shots: &[ShotEvent], t: f64, collider: Option<&Collider>, pov_eye: Option<DVec3>, xray: bool) -> Vec<TacticalTracer> {
    if shots.is_empty() || !t.is_finite() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for s in shots {
        let age = t - s.t;
        let heavy = is_heavy_tracer_weapon(&s.weapon);
        let lifetime = if heavy { TRACER_HEAVY_LIFETIME_SECONDS } else { TRACER_LIFETIME_SECONDS };
        if age < 0.0 || age >= lifetime {
            continue;
        }
        let mut origin = DVec3::from_array(s.origin);
        let raw_target = DVec3::from_array(s.target);
        let delta = raw_target - origin;
        let len = delta.length();
        if len < 4.0 {
            continue;
        }
        let dir = delta / len;
        // Clip against map geometry so missed shots stop cleanly on walls/floors instead of poking through.
        let clipped_len = collider.and_then(|c| c.hit_distance(origin, dir, len)).map_or(len, |d| (d + 1.0).min(len));
        // If this shot originates right at the active POV eye, start slightly forward so it streaks cleanly out of the barrel.
        if pov_eye.is_some_and(|e| e.distance(origin) < 28.0) {
            let push = 28.0_f64.min(clipped_len * 0.4);
            origin += dir * push;
        }
        let target = DVec3::from_array(s.origin) + dir * clipped_len;
        if origin.distance(target) < 4.0 {
            continue;
        }
        out.push(TacticalTracer {
            origin,
            target,
            is_ct: s.side == Side::Ct,
            age: age as f32,
            lifetime: lifetime as f32,
            heavy,
            xray,
        });
    }
    out
}

/// Resolves the scene time at which `player` fell at or before `t`: checks the latest `alive: true -> false`
/// sample transition first, falling back to a matching `KillEvent` if the player is already dead at `t`.
fn player_death_time(player: &ScenePlayer, kills: &[KillEvent], t: f64) -> Option<f64> {
    let mut prev_alive: Option<bool> = None;
    let mut died_at: Option<f64> = None;
    for s in &player.samples {
        if s.t > t {
            break;
        }
        if prev_alive == Some(true) && !s.alive {
            died_at = Some(s.t);
        } else if s.alive {
            died_at = None;
        }
        prev_alive = Some(s.alive);
    }
    if died_at.is_some() {
        return died_at;
    }
    kills
        .iter()
        .rev()
        .find(|k| k.t <= t && k.victim == player.name && k.victim_side.is_none_or(|s| s == player.side))
        .map(|k| k.t)
}

/// Collects brief fading floor X death markers for players who fell within the last [`DEATH_MARKER_SECONDS`].
pub fn active_death_markers(players: &[ScenePlayer], kills: &[KillEvent], t: f64, xray: bool) -> Vec<TacticalDeathMarker> {
    if players.is_empty() || !t.is_finite() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for p in players {
        let Some(sample) = p.at(t) else { continue };
        if sample.alive {
            continue;
        }
        let Some(death_t) = player_death_time(p, kills, t) else { continue };
        let age = t - death_t;
        if (0.0..DEATH_MARKER_SECONDS).contains(&age) {
            out.push(TacticalDeathMarker {
                pos: DVec3::from_array(sample.feet),
                is_ct: p.side == Side::Ct,
                age: age as f32,
                hold_seconds: DEATH_MARKER_SECONDS as f32,
                xray,
            });
        }
    }
    out
}

/// Default single-zoom vertical FOV in degrees for sniper rifles (`awp`, `ssg08`, `g3sg1`, `scar20`)
/// when `WorldPlayerSample.scoped` is true and no explicit `fov` was recorded.
/// Matches CS2's 40° 4:3 horizontal 1× sniper zoom: `2·atan(tan(20°)·3/4) ≈ 30.54°`.
pub const DEFAULT_SNIPER_ZOOM_FOV: f64 = 30.54;

/// Returns whether `weapon` (normalized item ID, `weapon_*`, or CS2 display name) is a scoped sniper rifle
/// (`awp`, `ssg08`, `g3sg1`, `scar20`) that renders CS2's full-screen circular scope mask when scoped.
pub fn is_sniper_rifle(weapon: Option<&str>) -> bool {
    let Some(w) = weapon.and_then(|w| normalize_weapon_item(w, Side::Ct)) else {
        return false;
    };
    matches!(w.as_str(), "awp" | "ssg08" | "g3sg1" | "scar20")
}

/// Returns whether `sample` is alive and scoped with a sniper rifle (`awp`, `ssg08`, `g3sg1`, `scar20`).
pub fn is_sniper_scoped(sample: &WorldPlayerSample) -> bool {
    sample.alive && sample.scoped && is_sniper_rifle(sample.weapon.as_deref())
}

/// Resolves the first-person vertical FOV in degrees for a world player sample:
/// unzoomed `73.74°` unless `scope_enabled` is true and the player is alive and scoped, in which case
/// it uses the recorded `sample.fov` (clamped to `5–120°`) or falls back to [`DEFAULT_SNIPER_ZOOM_FOV`]
/// for sniper rifles.
pub fn pov_fov(sample: &WorldPlayerSample, scope_enabled: bool) -> f64 {
    if !scope_enabled || !sample.alive || !sample.scoped {
        return vertical_fov();
    }
    if let Some(fov) = sample.fov
        && fov.is_finite()
    {
        return f64::from(fov).clamp(5.0, 120.0);
    }
    if is_sniper_rifle(sample.weapon.as_deref()) {
        DEFAULT_SNIPER_ZOOM_FOV
    } else {
        vertical_fov()
    }
}

/// Finds the matching [`WorldPlayerSample`] in `players` at scene time `t` for an active [`PovTarget`]:
/// direct lookup for [`PovTarget::Spectate`], and name/side or eye-proximity match for [`PovTarget::Throw`].
pub fn pov_world_sample<'a>(pov: PovTarget, throws: &[Placed], players: &'a [ScenePlayer], t: f64) -> Option<(usize, &'a ScenePlayer, WorldPlayerSample)> {
    match pov {
        PovTarget::Spectate(idx) => {
            let p = players.get(idx)?;
            Some((idx, p, p.at(t)?))
        }
        PovTarget::Throw(k) => {
            let (b, start) = throws.get(k)?;
            let track = b.throw.player.as_ref()?;
            let pov_eye = b.player_at(*start, t).map(|s| DVec3::from_array(s.feet) + DVec3::Z * s.eye);
            for (idx, player) in players.iter().enumerate() {
                let Some(sample) = player.at(t) else { continue };
                let name_match = track
                    .name
                    .as_deref()
                    .is_some_and(|n| n == player.name && track.side.is_none_or(|s| s == player.side));
                let p_eye = DVec3::from_array(sample.feet) + DVec3::Z * sample.eye;
                let near_eye = pov_eye.is_some_and(|e| e.distance(p_eye) < 16.0);
                if name_match || near_eye {
                    return Some((idx, player, sample));
                }
            }
            None
        }
    }
}

/// Normalizes a `WorldPlayerSample.weapon` string (canonical `viewmodel.pack` item ID, `weapon_*` class name,
/// or CS2 display name such as `"AK-47"` / `"M4A1-S"`) to its canonical `viewmodel.pack` item name.
pub fn normalize_weapon_item(weapon: &str, side: Side) -> Option<String> {
    let trimmed = weapon.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_prefix("weapon_").unwrap_or(&trimmed);
    if stripped.is_empty() {
        return None;
    }
    let mapped = match stripped {
        "ak47" | "ak-47" | "ak 47" => "ak47",
        "m4a4" | "m4a1" => "m4a1",
        "m4a1_silencer" | "m4a1-s" | "m4a1s" | "m4a1_s" => "m4a1_silencer",
        "usp_silencer" | "usp-s" | "usps" | "usp_s" => "usp_silencer",
        "hkp2000" | "p2000" => "hkp2000",
        "glock" | "glock-18" | "glock18" => "glock",
        "deagle" | "desert eagle" => "deagle",
        "elite" | "dual berettas" | "dualies" => "elite",
        "fiveseven" | "five-seven" | "5-7" => "fiveseven",
        "p250" => "p250",
        "cz75a" | "cz75-auto" | "cz75" => "cz75a",
        "tec9" | "tec-9" => "tec9",
        "revolver" | "r8 revolver" | "r8" => "revolver",
        "taser" | "zeus x27" | "zeus" => "taser",
        "awp" => "awp",
        "ssg08" | "ssg 08" | "scout" => "ssg08",
        "scar20" | "scar-20" => "scar20",
        "g3sg1" => "g3sg1",
        "galilar" | "galil ar" | "galil" => "galilar",
        "famas" => "famas",
        "aug" => "aug",
        "sg556" | "sg 553" | "sg553" => "sg556",
        "mac10" | "mac-10" => "mac10",
        "mp9" => "mp9",
        "mp7" => "mp7",
        "mp5sd" | "mp5-sd" | "mp5" => "mp5sd",
        "ump45" | "ump-45" | "ump" => "ump45",
        "p90" => "p90",
        "bizon" | "pp-bizon" => "bizon",
        "nova" => "nova",
        "xm1014" => "xm1014",
        "mag7" | "mag-7" => "mag7",
        "sawedoff" | "sawed-off" => "sawedoff",
        "m249" => "m249",
        "negev" => "negev",
        "smokegrenade" | "smoke" | "smoke grenade" => "smokegrenade",
        "flashbang" | "flash" => "flashbang",
        "hegrenade" | "he" | "he grenade" | "high explosive grenade" => "hegrenade",
        "molotov" | "molly" => "molotov",
        "incgrenade" | "incendiary" | "incendiary grenade" => "incgrenade",
        "decoy" | "decoy grenade" => "decoy",
        "c4" | "c4 explosive" | "bomb" => "c4",
        "knife" => match side {
            Side::T => "knife_t",
            Side::Ct => "knife",
        },
        other => other,
    };
    Some(mapped.to_string())
}

/// Compact uppercase weapon name for HUD display (e.g. `"m4a1_silencer"` -> `"M4A1-S"`).
pub fn weapon_display_name(weapon: &str) -> String {
    let norm = normalize_weapon_item(weapon, Side::Ct).unwrap_or_default();
    match norm.as_str() {
        "ak47" => "AK-47".into(),
        "m4a1" => "M4A4".into(),
        "m4a1_silencer" => "M4A1-S".into(),
        "usp_silencer" => "USP-S".into(),
        "hkp2000" => "P2000".into(),
        "glock" => "GLOCK".into(),
        "deagle" => "DEAGLE".into(),
        "elite" => "DUALIES".into(),
        "fiveseven" => "FIVE-SEVEN".into(),
        "cz75a" => "CZ75".into(),
        "tec9" => "TEC-9".into(),
        "revolver" => "R8".into(),
        "taser" => "ZEUS".into(),
        "ssg08" => "SSG-08".into(),
        "scar20" => "SCAR-20".into(),
        "galilar" => "GALIL".into(),
        "sg556" => "SG-553".into(),
        "mac10" => "MAC-10".into(),
        "mp5sd" => "MP5-SD".into(),
        "ump45" => "UMP-45".into(),
        "mag7" => "MAG-7".into(),
        "sawedoff" => "SAWED-OFF".into(),
        "smokegrenade" => "SMOKE".into(),
        "flashbang" => "FLASH".into(),
        "hegrenade" => "HE".into(),
        "molotov" => "MOLOTOV".into(),
        "incgrenade" => "INCENDIARY".into(),
        "decoy" => "DECOY".into(),
        "c4" => "C4".into(),
        s if s == "bayonet" || s.starts_with("knife") => "KNIFE".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Default side-appropriate gloves in `viewmodel.pack`.
pub fn default_gloves(side: Side) -> &'static str {
    match side {
        Side::T => "t_gloves",
        Side::Ct => "ct_gloves",
    }
}

/// First-person held weapon viewmodel pose for a spectated world player at scene time `t`:
/// returns `None` if the player is dead or has no active weapon; gracefully draws nothing when
/// `viewmodel.pack` is absent or lacks the item.
pub fn spectate_held(player: &ScenePlayer, t: f64) -> Option<nades_render::viewmodel::Pose> {
    use nades_render::viewmodel::{Playing, Pose};
    let sample = player.at(t)?;
    if !sample.alive {
        return None;
    }
    let item = normalize_weapon_item(sample.weapon.as_deref()?, player.side)?;
    let view = ViewModel::default();
    let gloves = Some(default_gloves(player.side).to_string());
    // Detect mid-track weapon switches so freshly equipped weapons play their draw animation before settling to idle.
    let first_t = player.samples.first().map_or(0.0, |s| s.t);
    let k = player.samples.partition_point(|s| s.t <= t);
    let cur_idx = k.saturating_sub(1).min(player.samples.len().saturating_sub(1));
    let mut equip_idx = cur_idx;
    while equip_idx > 0 {
        let prev = &player.samples[equip_idx - 1];
        let prev_item = prev.alive.then(|| prev.weapon.as_deref().and_then(|w| normalize_weapon_item(w, player.side))).flatten();
        if prev_item.as_deref() == Some(item.as_str()) {
            equip_idx -= 1;
        } else {
            break;
        }
    }
    let equip_t = player.samples[equip_idx].t;
    let since = (t - equip_t).max(0.0);
    let switched_mid_track = equip_idx > 0 && equip_t > first_t + 1e-6;
    let (now, before) = if switched_mid_track && since < DRAWN {
        (Playing { clip: "draw".into(), seconds: since as f32, looped: false }, None)
    } else if switched_mid_track && since < DRAWN + BLEND {
        let mix = ((since - DRAWN) / BLEND).clamp(0.0, 1.0) as f32;
        (
            Playing { clip: "idle".into(), seconds: (since - DRAWN) as f32, looped: true },
            Some((Playing { clip: "draw".into(), seconds: DRAWN as f32, looped: false }, mix)),
        )
    } else {
        (Playing { clip: "idle".into(), seconds: t.max(0.0) as f32, looped: true }, None)
    };
    Some(Pose {
        gloves,
        item,
        shown: true,
        now,
        before,
        fov: view.fov as f32,
        offset: view.offset.map(|o| o as f32),
    })
}

/// Resolves the held viewmodel pose for any active [`PovTarget`], hiding the hip-fire rifle viewmodel
/// while the POV player is scoped with a sniper rifle and `pov_scope_overlay` is enabled.
pub fn pov_held_for_frame(pov: PovTarget, throws: &[Placed], players: &[ScenePlayer], t: f64, pov_scope_overlay: bool) -> Option<nades_render::viewmodel::Pose> {
    if pov_scope_overlay && pov_world_sample(pov, throws, players, t).is_some_and(|(_, _, s)| is_sniper_scoped(&s)) {
        return None;
    }
    pov_held(pov, throws, players, t)
}

/// Resolves the held viewmodel pose for any active [`PovTarget`] (throw POV or world-player spectate POV).
pub fn pov_held(pov: PovTarget, throws: &[Placed], players: &[ScenePlayer], t: f64) -> Option<nades_render::viewmodel::Pose> {
    match pov {
        PovTarget::Throw(k) => throws.get(k).and_then(|(b, start)| held(&b.throw, t - b.releases_at(*start))),
        PovTarget::Spectate(idx) => players.get(idx).and_then(|p| spectate_held(p, t)),
    }
}

/// Returns whether `players[player_idx]` should be self-culled from 3D capsules, facing cones, and projected
/// nameplates because the camera is currently inside that player's first-person POV.
/// Self-culled players remain included in `hud::round_pill` alive counts.
pub fn is_self_culled(
    pov: Option<PovTarget>,
    throws: &[Placed],
    player_idx: usize,
    player: &ScenePlayer,
    sample: &WorldPlayerSample,
    t: f64,
) -> bool {
    match pov {
        None => false,
        Some(PovTarget::Spectate(spectated)) => player_idx == spectated,
        Some(PovTarget::Throw(k)) => throws.get(k).is_some_and(|(b, start)| {
            let track = b.throw.player.as_ref();
            let name_match = track
                .and_then(|p| p.name.as_deref())
                .is_some_and(|n| n == player.name && track.and_then(|p| p.side).is_none_or(|s| s == player.side));
            let pov_eye = b.player_at(*start, t).map(|s| DVec3::from_array(s.feet) + DVec3::Z * s.eye);
            let p_eye = DVec3::from_array(sample.feet) + DVec3::Z * sample.eye;
            let near_eye = pov_eye.is_some_and(|e| e.distance(p_eye) < 16.0);
            name_match || near_eye
        }),
    }
}

/// The game's name for a grenade as an item.
fn item_of(grenade: Grenade) -> &'static str {
    match grenade {
        Grenade::Smoke => "smokegrenade",
        Grenade::Flash => "flashbang",
        Grenade::He => "hegrenade",
        Grenade::Molotov => "molotov",
        Grenade::Incendiary => "incgrenade",
        Grenade::Decoy => "decoy",
    }
}

/// Seconds a clip takes to hand over to the next.
const BLEND: f64 = 0.12;
/// Seconds an item takes to come up (the game's draw clips).
const DRAWN: f64 = 1.0;
/// Seconds a grenade's pin takes to come out.
const PULLED: f64 = 0.97;
/// Seconds of the throw's follow-through before the next item comes up.
const FOLLOWED: f64 = 0.45;

/// What a throw's tracked player has in their hands `t` seconds from the grenade leaving them, as the game would
/// play it (S67): an item comes up (`draw`) and is held (`idle`); the thrown grenade's pin is pulled while a mouse
/// button is down (`pullpin`, then `throwcharge_*` by the button), it is thrown when the button comes up
/// (`throw_overhand`, `throw_underhand` for the right button) and leaves the hand at 0; then the next item comes up.
pub fn held(throw: &SceneThrow, t: f64) -> Option<nades_render::viewmodel::Pose> {
    use nades_control::scene::Input;
    use nades_render::viewmodel::{Playing, Pose};
    let track = throw.player.as_ref()?;
    let view = track.viewmodel.unwrap_or_default();
    let playing = |clip: &str, seconds: f64, looped: bool| Playing { clip: clip.into(), seconds: seconds.max(0.0) as f32, looped };
    let pose = |item: &str, shown: bool, now: Playing, before: Option<(Playing, f64)>| Pose {
        gloves: track.gloves.clone(),
        item: item.into(),
        shown,
        now,
        before: before.filter(|(_, mix)| *mix < 1.0).map(|(p, mix)| (p, mix.clamp(0.0, 1.0) as f32)),
        fov: view.fov as f32,
        offset: view.offset.map(|o| o as f32),
    };
    // an item coming up, then held
    let carried = |item: &str, since: f64| match since < DRAWN {
        true => pose(item, true, playing("draw", since, false), None),
        false => pose(item, true, playing("idle", since - DRAWN, true), Some((playing("draw", DRAWN, false), (since - DRAWN) / BLEND))),
    };
    // when the button went down and came up before the grenade left
    let pressed = |s: &PlayerSample| s.inputs.iter().any(|i| matches!(i, Input::Attack | Input::Attack2));
    let before: Vec<&PlayerSample> = track.samples.iter().filter(|s| s.t <= 0.0).collect();
    let (pull, release) = match before.iter().rposition(|s| pressed(s)) {
        Some(up) => (before[before[..=up].iter().rposition(|s| !pressed(s)).map_or(0, |d| d + 1)].t, before.get(up + 1).map_or(0.0, |s| s.t)),
        None => (-0.1, -0.1),
    };
    let (charge, swing) = match throw.click {
        Click::Left => ("throwcharge_high", "throw_overhand"),
        Click::Middle => ("throwcharge_mid", "throw_overhand"),
        Click::Right => ("throwcharge_low", "throw_underhand"),
    };
    // the grenade thrown, and since when it was in the hand: the track's `held` row at the throw, else the whole track
    let first = track.samples.first()?.t;
    let thrown = track.held.iter().rposition(|h| h.t < 0.0);
    // (what is held as the track begins has been up a while: its idle starts with the track)
    let since_before = first - DRAWN;
    let (item, taken) = thrown.map_or((item_of(throw.grenade), since_before), |k| (track.held[k].item.as_str(), if track.held[k].t <= first { since_before } else { track.held[k].t }));
    let earlier = thrown.is_some_and(|k| track.holding(t).is_some_and(|h| h.t < track.held[k].t));
    if earlier {
        let h = track.holding(t)?;
        return Some(carried(&h.item, t - if h.t <= first { since_before } else { h.t }));
    }
    let wound = |held: f64| match held < PULLED {
        true => playing("pullpin", held, false),
        false => playing(charge, held - PULLED, true),
    };
    Some(if t < pull {
        carried(item, t - taken)
    } else if t < release {
        let held = t - pull;
        let from = if held < PULLED { (playing("idle", pull - taken - DRAWN, true), held / BLEND) } else { (playing("pullpin", PULLED, false), (held - PULLED) / BLEND) };
        pose(item, true, wound(held), Some(from))
    } else if t < release + FOLLOWED {
        pose(item, t < 0.0, playing(swing, t - release, false), Some((wound(release - pull), (t - release) / 0.06)))
    } else {
        // what comes up next: the row after the thrown grenade's, once the throw is followed through; the same
        // grenade again where the player has another
        let next = track.holding(t).filter(|h| h.t >= 0.0);
        let since = t - next.map_or(release, |h| h.t).max(release + FOLLOWED);
        carried(next.map_or(item, |h| h.item.as_str()), since)
    })
}

fn flash_marker_time(local: f64) -> f64 {
    if local <= 0.1 { local } else { 0.1 + 0.015 * ((local - 0.1) * 4.0).sin() }
}

/// HE detonations in `throws` that overlap `cloud` (active from `smoke_det` to `smoke_end`) at scene time `t`:
/// returns up to [`MAX_BLASTS`] blast uniforms, their source descriptors (for [`blast_mask`]), and a stable cache key
/// (`0` when no HE is actively carving this cloud at `t`).
fn cloud_blasts(cloud: &Cloud, cloud_id: u64, smoke_det: f64, smoke_end: f64, throws: &[Placed], t: f64, has_collider: bool) -> ([SmokeBlast; MAX_BLASTS], u32, Vec<BlastSource>, u64) {
    use std::hash::{Hash, Hasher};
    let mut hits: Vec<(u64, f64, DVec3, Option<DVec3>)> = throws
        .iter()
        .filter(|(he, _)| he.throw.grenade == Grenade::He)
        .filter_map(|(he, start)| {
            let det_t = he.detonates_at(*start);
            let det = he.path.detonation;
            (det_t >= smoke_det - BLAST_PRE_WINDOW && det_t <= smoke_end && blast_hits_cloud(cloud, det.pos, BLAST_INFLUENCE)).then_some((he.id, det_t, det.pos, det.normal))
        })
        .collect();
    if hits.is_empty() {
        return ([SmokeBlast::default(); MAX_BLASTS], 0, Vec::new(), 0);
    }
    hits.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    if hits.len() > MAX_BLASTS {
        // Keep active blasts at `t` first when more than 4 HEs hit the same cloud across its lifetime.
        hits.sort_by(|a, b| {
            let active = |det_t: f64| (0.0..BLAST_DURATION).contains(&(t - det_t));
            active(b.1).cmp(&active(a.1)).then_with(|| a.1.total_cmp(&b.1)).then_with(|| a.0.cmp(&b.0))
        });
        hits.truncate(MAX_BLASTS);
        hits.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    }
    let any_active = hits.iter().any(|(_, det_t, _, _)| (0.0..BLAST_DURATION).contains(&(t - *det_t)));
    if !any_active {
        return ([SmokeBlast::default(); MAX_BLASTS], 0, Vec::new(), 0);
    }
    let mut blasts = [SmokeBlast::default(); MAX_BLASTS];
    let mut sources = Vec::with_capacity(hits.len());
    let mut hasher = std::hash::DefaultHasher::new();
    cloud_id.hash(&mut hasher);
    has_collider.hash(&mut hasher);
    for (i, &(he_id, det_t, pos, normal)) in hits.iter().enumerate() {
        let elapsed = t - det_t;
        blasts[i] = SmokeBlast {
            pos: [pos.x as f32, pos.y as f32, pos.z as f32],
            elapsed: if (0.0..BLAST_DURATION).contains(&elapsed) { elapsed as f32 } else { -1.0 },
            radius: BLAST_RADIUS as f32,
            feather: BLAST_FEATHER as f32,
            duration: BLAST_DURATION as f32,
        };
        sources.push(BlastSource { pos, normal, radius: BLAST_RADIUS });
        he_id.hash(&mut hasher);
        for c in pos.to_array() {
            c.to_bits().hash(&mut hasher);
        }
    }
    let mask_key = hasher.finish().max(1);
    (blasts, hits.len() as u32, sources, mask_key)
}

/// Distance in Hammer units within which a smoke cloud or detonation extinguishes an overlapping fire.
const SMOKE_EXTINGUISH_RADIUS: f64 = 145.0;

/// Earliest local time (seconds after the fire's detonation) at which an overlapping smoke in `throws` puts out
/// `fire_throw` (detonating at `fire_start + det.t`), or `None` if no smoke extinguishes it. Skips fires that already
/// carry an explicit recorded `effect_duration`.
fn fire_extinguish_local(fire_throw: &Built, fire_start: f64, throws: &[Placed], collider: Option<&Collider>) -> Option<f64> {
    if fire_throw.throw.effect_duration.is_some() {
        return None;
    }
    let fire = fire_throw.stage.fire.as_ref()?;
    let fire_det = fire_throw.detonates_at(fire_start);
    let fire_end_scene = fire_det + fire.end;
    let fire_centre = DVec3::from_array(fire.centre);
    let clear = |a: DVec3, b: DVec3| collider.is_none_or(|c| c.clear_between(a, b));
    let overlaps = |smoke_pos: DVec3, cloud: Option<&Cloud>| -> bool {
        let from = smoke_pos + DVec3::Z * 12.0;
        if smoke_pos.distance(fire_centre) <= SMOKE_EXTINGUISH_RADIUS && clear(from, fire_centre + DVec3::Z * 12.0) {
            return true;
        }
        if fire.flames.iter().any(|f| {
            let fp = DVec3::from_array(f.pos);
            smoke_pos.distance(fp) <= SMOKE_EXTINGUISH_RADIUS && clear(from, fp + DVec3::Z * 12.0)
        }) {
            return true;
        }
        if let Some(cloud) = cloud {
            let focus = cloud.focus();
            if focus.distance(fire_centre) <= SMOKE_EXTINGUISH_RADIUS && clear(focus, fire_centre + DVec3::Z * 12.0) {
                return true;
            }
        }
        false
    };
    let mut earliest: Option<f64> = None;
    for (s, smoke_start) in throws {
        if s.throw.grenade != Grenade::Smoke || s.throw.effect_duration.is_some_and(|d| d <= 0.0) {
            continue;
        }
        let smoke_det = s.detonates_at(*smoke_start);
        let smoke_end = s.ends_at(*smoke_start);
        if smoke_det <= fire_end_scene && smoke_end > fire_det && overlaps(s.path.detonation.pos, s.stage.cloud.as_ref()) {
            let ext = (smoke_det + 0.2 - fire_det).max(0.0);
            if ext < fire.end {
                earliest = Some(earliest.map_or(ext, |prev| prev.min(ext)));
            }
        }
    }
    earliest
}

/// Resolves `b`'s stage against dynamic smoke extinguishment in `throws`: suppresses the fire cleanly when
/// extinguished on impact (`cap_end <= 0.0`), or caps its burn duration otherwise.
fn resolved_stage<'a>(b: &'a Built, start: f64, throws: &[Placed], collider: Option<&Collider>) -> Cow<'a, Stage> {
    match fire_extinguish_local(b, start, throws, collider) {
        Some(cap_end) => {
            let mut s = b.stage.clone();
            if cap_end <= 0.0 {
                s.fire = None;
                s.duration = 0.0;
            } else if let Some(fire) = &s.fire {
                let capped = fire.capped(cap_end);
                s.duration = capped.lasts();
                s.fire = Some(capped);
            }
            Cow::Owned(s)
        }
        None => Cow::Borrowed(&b.stage),
    }
}

/// Default core head radius (Hammer units) for a time-windowed 3D grenade flight trail.
const TRAIL_HEAD_RADIUS: f32 = 3.4;
/// Maximum time step (seconds) between consecutive trail samples before linear subdivision.
const TRAIL_MAX_DT: f64 = 0.025;
/// Minimum world-space distance (Hammer units) between consecutive kept trail samples.
const TRAIL_MIN_STEP: f64 = 0.5;
/// Minimum total trail polyline length (Hammer units) required to emit a trail.
const TRAIL_MIN_LENGTH: f64 = 1.0;

/// Interpolates a position along `points` (ascending throw-local timestamps) at throw-local time `when`.
fn sample_path_at(points: &[(f64, DVec3)], when: f64) -> DVec3 {
    let i = points.partition_point(|(s, _)| *s <= when).clamp(1, points.len() - 1);
    let (s0, p0) = points[i - 1];
    let (s1, p1) = points[i];
    if s1 > s0 {
        p0.lerp(p1, ((when - s0) / (s1 - s0)).clamp(0.0, 1.0))
    } else {
        p0
    }
}

/// Slices throw `b` (starting at scene time `start`) over `[max(release_t, t - trail_seconds), min(det_t, t)]`
/// into a tapered, fading [`FlightTrail`] at scene time `t`.
///
/// Includes a smooth post-detonation decay window: for `det_t < t < det_t + trail_seconds`, `t_start = t - trail_seconds`
/// advances toward `det_t` while every remaining sample's age increases toward `trail_seconds`, shrinking both length
/// and head radius/alpha continuously to zero at the detonation point.
pub(crate) fn slice_flight_trail(b: &Built, start: f64, t: f64, trail_seconds: f64) -> Option<FlightTrail> {
    if !trail_seconds.is_finite() || trail_seconds <= 0.0 || b.path.points.len() < 2 {
        return None;
    }
    let release_t = b.releases_at(start);
    let det_t = b.detonates_at(start);
    let t_start = (t - trail_seconds).max(release_t);
    let t_end = t.min(det_t);
    let span = t_end - t_start;
    if span <= 1e-6 {
        return None;
    }

    let local_start = t_start - start;
    let local_end = t_end - start;
    let pts = &b.path.points;

    let mut raw: Vec<(f64, DVec3)> = Vec::with_capacity(40);
    raw.push((local_start, sample_path_at(pts, local_start)));
    let first_inside = pts.partition_point(|(s, _)| *s <= local_start + 1e-6);
    for &(s, p) in &pts[first_inside..] {
        if s >= local_end - 1e-6 {
            break;
        }
        raw.push((s, p));
    }
    raw.push((local_end, sample_path_at(pts, local_end)));

    // Subdivide coarse intervals (> TRAIL_MAX_DT) so radius and alpha always taper smoothly.
    let mut dense: Vec<(f64, DVec3)> = Vec::with_capacity(raw.len());
    dense.push(raw[0]);
    for w in raw.windows(2) {
        let ((s0, p0), (s1, p1)) = (w[0], w[1]);
        let dt = s1 - s0;
        if dt > TRAIL_MAX_DT {
            let steps = (dt / TRAIL_MAX_DT).ceil() as usize;
            for k in 1..steps {
                let frac = k as f64 / steps as f64;
                dense.push((s0 + dt * frac, p0.lerp(p1, frac)));
            }
        }
        dense.push((s1, p1));
    }

    // Collapse stationary near-duplicate samples (e.g. a smoke resting before pop) while preserving the head timestamp.
    let mut kept: Vec<(f64, DVec3)> = Vec::with_capacity(dense.len());
    let mut total_len = 0.0;
    for (idx, &(s, p)) in dense.iter().enumerate() {
        let is_last = idx + 1 == dense.len();
        if let Some(prev) = kept.last_mut() {
            let d = prev.1.distance(p);
            if d < TRAIL_MIN_STEP {
                if is_last {
                    prev.0 = s;
                    prev.1 = p;
                }
                continue;
            }
            total_len += d;
        }
        kept.push((s, p));
    }
    if kept.len() < 2 || total_len < TRAIL_MIN_LENGTH {
        return None;
    }

    let samples: Vec<TrailSample> = kept
        .into_iter()
        .map(|(s_local, pos)| {
            let s_scene = start + s_local;
            let age = (t - s_scene).clamp(0.0, trail_seconds);
            let freshness = (1.0 - age / trail_seconds).clamp(0.0, 1.0) as f32;
            let u_along = ((s_scene - t_start) / span).clamp(0.0, 1.0) as f32;
            // Smoothly pinch the exact tail tip right after release before the window has filled.
            let tail_taper = (u_along / 0.12).clamp(0.0, 1.0);
            TrailSample {
                pos,
                radius: TRAIL_HEAD_RADIUS * freshness.powf(0.70) * tail_taper,
                alpha: freshness.powf(1.30) * tail_taper,
            }
        })
        .collect();

    Some(FlightTrail {
        samples,
        color: nade_color(b.stage.grenade),
        is_ct: b.throw.effective_side().map(|s| s == Side::Ct),
    })
}

/// What `throws`, `players`, `bomb`, `kills`, `shots` and `annotations` show at `t` on the scene's clock, readied on
/// `map` for a frame from `eye` into targets of `size`: each grenade in flight (with optional fading 3D flight
/// trails), its burst, its fire (dynamically extinguished by overlapping smokes), its team-tinted smoke (with active
/// HE smoke-break cavities), tactical 3D markers (players, fading floor death markers, gunfire bullet tracers, bomb
/// beacon, lingering flashes, 3D teaching annotations), and up to [`MAX_THROW_LIGHTS`] dynamic effect point lights.
#[allow(clippy::too_many_arguments)]
pub fn show(
    gpu: &Gpu,
    map: &mut Map,
    throws: &[Placed],
    players: &[ScenePlayer],
    bomb: &[BombSample],
    kills: &[KillEvent],
    shots: &[ShotEvent],
    annotations: &[Annotation],
    collider: Option<&Collider>,
    t: f64,
    eye: &nades_render::View,
    size: (u32, u32),
    options: FrameOptions,
) -> FrameEffects {
    let accumulated = options.accumulated;
    let stages: Vec<Cow<'_, Stage>> = throws.iter().map(|(b, start)| resolved_stage(b, *start, throws, collider)).collect();
    let moment: Vec<(&Stage, f64)> = throws.iter().zip(&stages).map(|((b, start), stage)| (stage.as_ref(), b.local(*start, t))).collect();
    let marker_moment: Vec<(&Stage, f64)> = moment
        .iter()
        .enumerate()
        .map(|(i, (stage, local))| {
            let marker_time = if options.lineup_flash == Some(i) && stage.burst.is_some_and(|b| b.flash) { flash_marker_time(*local) } else { *local };
            (*stage, marker_time)
        })
        .collect();
    if options.pov.is_some()
        && !map.throw.has_view_models()
        && let Some(models) = crate::assets::view_models()
    {
        map.throw.set_view_models(models);
    }
    map.throw.set_held(options.pov.and_then(|pov| pov_held_for_frame(pov, throws, players, t, options.pov_scope_overlay)));
    map.throw.set_moment(&gpu.device, &gpu.queue, &marker_moment, eye, size);

    if options.trail_seconds > 0.0 {
        let trails: Vec<FlightTrail> = throws
            .iter()
            .enumerate()
            .filter(|(i, _)| options.pov != Some(PovTarget::Throw(*i)))
            .filter_map(|(_, (b, start))| slice_flight_trail(b, *start, t, options.trail_seconds))
            .collect();
        map.throw.set_trails(&gpu.device, &gpu.queue, &trails);
    } else {
        map.throw.set_trails(&gpu.device, &gpu.queue, &[]);
    }

    // 3D tactical players, bomb beacon, and lingering flash markers
    let mut tactical_players = Vec::new();
    if options.show_players && !players.is_empty() {
        for (player_idx, p) in players.iter().enumerate() {
            let Some(sample) = p.at(t) else { continue };
            if !sample.alive {
                // Dead players are rendered as brief fading floor X markers via `active_death_markers`.
                continue;
            }
            if is_self_culled(options.pov, throws, player_idx, p, &sample, t) {
                continue;
            }
            tactical_players.push(TacticalPlayer {
                feet: DVec3::from_array(sample.feet),
                eye_height: sample.eye,
                pitch: sample.pitch,
                yaw: sample.yaw,
                is_ct: p.side == Side::Ct,
                alive: true,
                flashed: sample.flashed,
                xray: options.xray_players,
            });
        }
    }
    let tactical_deaths = if options.show_players && !players.is_empty() {
        active_death_markers(players, kills, t, options.xray_players)
    } else {
        Vec::new()
    };
    let tactical_tracers = if options.show_tracers && !shots.is_empty() {
        let pov_eye = options.pov.and_then(|pov| match pov {
            PovTarget::Throw(k) => throws.get(k).and_then(|(b, start)| b.player_at(*start, t)).map(|p| DVec3::from_array(p.feet) + DVec3::Z * p.eye),
            PovTarget::Spectate(idx) => players.get(idx).and_then(|p| p.at(t)).map(|s| DVec3::from_array(s.feet) + DVec3::Z * s.eye),
        });
        active_tracers(shots, t, collider, pov_eye, options.xray_players)
    } else {
        Vec::new()
    };
    let tactical_bomb = nades_control::scene::bomb_at(bomb, t).and_then(|b| match b.state {
        BombState::Planted | BombState::Planting => Some(TacticalBomb {
            pos: DVec3::from_array(b.pos),
            planted: true,
            dropped: false,
            pulse: (t * 2.5).rem_euclid(1.0) as f32,
        }),
        BombState::Dropped => Some(TacticalBomb {
            pos: DVec3::from_array(b.pos),
            planted: false,
            dropped: true,
            pulse: (t * 2.5).rem_euclid(1.0) as f32,
        }),
        BombState::Carried | BombState::Defused | BombState::Exploded => None,
    });
    let mut tactical_flashes = Vec::new();
    if options.flash_hold_seconds > 0.0 {
        for (i, (b, start)) in throws.iter().enumerate() {
            if options.lineup_flash == Some(i) {
                continue;
            }
            let Some(burst) = b.stage.burst.filter(|burst| burst.flash) else { continue };
            let local = b.local(*start, t);
            if 0.0 <= local && local <= options.flash_hold_seconds {
                tactical_flashes.push(TacticalFlash {
                    pos: burst.at,
                    age: local as f32,
                    hold_seconds: options.flash_hold_seconds as f32,
                    is_ct: b.throw.effective_side().map(|s| s == Side::Ct),
                });
            }
        }
    }
    let tactical_annotations: Vec<TacticalAnnotation> = annotations
        .iter()
        .filter(|a| a.visible_at(t))
        .filter_map(|a| match *a {
            Annotation::Line { from, to, arrow_head, xray, color, .. }
            | Annotation::Arrow { from, to, arrow_head, xray, color, .. } => Some(TacticalAnnotation::Line {
                from: DVec3::from_array(from),
                to: DVec3::from_array(to),
                arrow_head,
                color,
                xray,
            }),
            Annotation::Ring { center, radius, xray, color, .. } => Some(TacticalAnnotation::Ring {
                center: DVec3::from_array(center),
                radius,
                color,
                xray,
            }),
            Annotation::Label { .. } => None,
        })
        .collect();
    map.throw.set_tactical(&gpu.device, &gpu.queue, &tactical_players, tactical_bomb, &tactical_flashes, &tactical_tracers, &tactical_deaths, &tactical_annotations);

    let mut pending_masks: Vec<(u64, u64, &Cloud, Vec<BlastSource>)> = Vec::new();
    let clouds: Vec<(u64, &Cloud, &[u8], Option<SmokeFrame>)> = throws
        .iter()
        .filter_map(|(b, start)| {
            let (cloud, volume) = (b.stage.cloud.as_ref()?, b.volume.as_deref()?);
            let local = b.local(*start, t);
            let frame = (local > 0.0 && local < b.stage.duration).then(|| {
                let (blasts, blast_count, sources, mask_key) = cloud_blasts(cloud, b.id, b.detonates_at(*start), b.ends_at(*start), throws, t, collider.is_some());
                if mask_key != 0 {
                    pending_masks.push((b.id, mask_key, cloud, sources));
                }
                let tint = match b.throw.effective_side() {
                    Some(Side::T) => TINT_T,
                    Some(Side::Ct) => TINT_CT,
                    None => TINT_NEUTRAL,
                };
                SmokeFrame { seconds: local as f32, fade: cloud.fade_at(local) as f32, accumulated, blasts, blast_count, mask_key, tint }
            });
            Some((b.id, cloud, volume, frame))
        })
        .collect();
    map.composite.set_clouds(&gpu.device, &gpu.queue, &clouds);
    for (cloud_id, mask_key, cloud, sources) in pending_masks {
        if !map.composite.has_mask(cloud_id, mask_key) {
            let mask = blast_mask(cloud, &sources, collider);
            map.composite.set_cloud_mask(&gpu.device, &gpu.queue, cloud_id, mask_key, &mask);
        }
    }
    let mut raw_lights: Vec<nades_scene::stage::Light> = moment.iter().filter_map(|(stage, local)| stage.light_at(*local)).collect();
    raw_lights.sort_by(|a, b| b.intensity.total_cmp(&a.intensity));
    raw_lights.truncate(MAX_THROW_LIGHTS);
    let lights: Vec<PointLight> = raw_lights
        .into_iter()
        .map(|l| PointLight {
            at: glam::Vec3::new(l.at.x as f32, l.at.y as f32, l.at.z as f32),
            color: l.color.map(|c| c as f32),
            intensity: l.intensity as f32,
            distance: l.distance as f32,
            decay: l.decay as f32,
        })
        .collect();
    let light = lights.first().copied();
    FrameEffects { light, lights, accumulated }
}

/// Whether a smoke shows at `t`: a still picture of it averages jittered frames.
pub fn smoking(throws: &[Placed], t: f64) -> bool {
    throws.iter().any(|(b, start)| b.stage.cloud.is_some() && (0.0..b.stage.duration).contains(&b.local(*start, t)))
}

/// What shows at `t`, each once: flight, smoke, fire, flash, he.
pub fn active(throws: &[Placed], t: f64) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (b, start) in throws {
        let local = b.local(*start, t);
        let s = &b.stage;
        let on = |name: &str, out: &mut Vec<String>| {
            if !out.iter().any(|o| o == name) {
                out.push(name.into());
            }
        };
        if local < 0.0 && t >= start + b.path.release.t {
            on("flight", &mut out);
        }
        if s.cloud.is_some() && (0.0..s.duration).contains(&local) {
            on("smoke", &mut out);
        }
        if s.fire.as_ref().is_some_and(|f| (0.0..f.lasts()).contains(&local)) {
            on("fire", &mut out);
        }
        if let Some(burst) = s.burst
            && burst.on(local) > 0.0
        {
            on(if burst.flash { "flash" } else { "he" }, &mut out);
        }
    }
    out
}

/// Where the scene's clock runs to: the last effect's end (at least a second).
#[cfg(any(feature = "gui", test))]
pub fn end(throws: &[Placed]) -> f64 {
    throws.iter().map(|(b, start)| b.ends_at(*start)).fold(1.0, f64::max)
}

/// What the frame carries over the picture for throw `k`'s tracked player at `t` on the scene's clock, for a frame
/// `size` pixels across: optional sniper scope mask, optional flash whiteout (when matched in `players`), who they
/// are, what they hold down, and (through their eye) the crosshair.
#[allow(clippy::too_many_arguments)]
pub fn player_hud(
    throws: &[Placed],
    players: &[ScenePlayer],
    k: usize,
    t: f64,
    size: (u32, u32),
    crosshair: bool,
    pov_flash_overlay: bool,
    pov_scope_overlay: bool,
) -> Vec<nades_render::hud::Rect> {
    let Some((b, start)) = throws.get(k) else { return Vec::new() };
    let (Some(track), Some(p)) = (b.throw.player.as_ref(), b.player_at(*start, t)) else { return Vec::new() };
    let matched = pov_world_sample(PovTarget::Throw(k), throws, players, t).map(|(_, _, s)| s);
    let scoped = pov_scope_overlay && matched.as_ref().is_some_and(is_sniper_scoped);
    let mut rects = Vec::new();
    if scoped {
        crate::hud::sniper_scope(&mut rects, size);
    } else if crosshair {
        rects.extend(crate::offscreen::crosshair_paints(size.0, size.1).map(|(at, color)| nades_render::hud::Rect { at: at.map(|v| v as f32), color, alpha: 1.0 }));
    }
    if pov_flash_overlay
        && let Some(sample) = &matched
        && sample.alive
    {
        crate::hud::flash_whiteout(&mut rects, sample.flashed, size);
    }
    rects.extend(crate::hud::keys(&p.inputs, size));
    let since = t - b.releases_at(*start);
    let label = format!("{}{}  {}{:.1}S", track.name.as_deref().map(|n| format!("{n}  ")).unwrap_or_default(), b.throw.grenade.name(), if since < 0.0 { "-" } else { "+" }, since.abs());
    crate::hud::label(&mut rects, &label, size);
    rects
}

/// Projects visible 3D annotation labels at `t` through `eye` into screen-space pills, avoiding `obstacles`.
pub fn annotation_hud(
    out: &mut Vec<nades_render::hud::Rect>,
    annotations: &[Annotation],
    t: f64,
    eye: &nades_render::View,
    size: (u32, u32),
    obstacles: &[[f32; 4]],
) {
    if annotations.is_empty() {
        return;
    }
    let aspect = size.0 as f32 / size.1.max(1) as f32;
    let vp = eye.view_proj(aspect) * nades_render::throw::source_to_scene();
    let (w, h) = (size.0 as f32, size.1 as f32);
    let u = (h / 720.0).max(0.5);
    let margin_x = (12.0 * u).min(w * 0.2);
    let margin_y = (12.0 * u).min(h * 0.2);
    let mut labels = Vec::new();
    for ann in annotations {
        if !ann.visible_at(t) {
            continue;
        }
        let Some((pos, text, color)) = ann.label_anchor() else { continue };
        let world = glam::Vec4::new(pos[0] as f32, pos[1] as f32, pos[2] as f32, 1.0);
        let clip = vp * world;
        if clip.w <= 0.4 {
            continue;
        }
        let ndc = clip.truncate() / clip.w;
        if !(0.0..1.0).contains(&ndc.z) {
            continue;
        }
        let sx = (ndc.x * 0.5 + 0.5) * w;
        let sy = (0.5 - ndc.y * 0.5) * h;
        if sx >= margin_x && sx <= w - margin_x && sy >= margin_y && sy <= h - margin_y {
            labels.push(crate::hud::AnnotationLabel {
                text: text.to_string(),
                color,
                screen_x: sx,
                screen_y: sy,
                depth: clip.w,
            });
        }
    }
    crate::hud::annotation_labels(out, labels, obstacles, size);
}

/// Options controlling what [`tactical_hud`] draws on top of a tactical or spectator POV frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct TacticalHudOptions {
    pub show_players: bool,
    pub show_hud: bool,
    pub xray_players: bool,
    pub show_weapons: bool,
    pub show_roster: bool,
    /// When spectating `scene.players[idx]`, self-culls their own projected nameplate while keeping them
    /// in `round_pill` alive totals, draws a compact POV badge (when `show_hud`), and hides wall-occluded
    /// nameplates when `!xray_players` for honest sightline checks.
    pub spectate_player: Option<usize>,
    /// Draws the centered CS2 crosshair (standard for first-person spectator POV; suppressed while sniper-scoped).
    pub crosshair: bool,
    /// Composites CS2's full-screen flash-blind whiteout overlay in spectator POV (ignored when `spectate_player` is `None`).
    pub pov_flash_overlay: bool,
    /// Draws CS2's 2D black circular sniper scope mask + crosshairs when scoped in spectator POV (ignored when `spectate_player` is `None`).
    pub pov_scope_overlay: bool,
}

/// Tactical mid-round and spectator POV HUD overlay for `scene` at `t` seen through `eye` into a frame
/// `size` pixels across: projected 3D player nameplates (self-culled for the spectated player, with optional
/// weapon tags and `BLIND` badges), projected 3D teaching annotation labels, first-person sniper scope mask
/// or crosshair, flash-blind whiteout fade, and top/side/bottom tactical/spectator chrome (`round_pill`,
/// `defuse_bar`, `killfeed`, `spectate_badge`, `team_rosters`, `caption`) kept legible on top.
pub fn tactical_hud(
    scene: &Scene,
    t: f64,
    eye: &nades_render::View,
    size: (u32, u32),
    collider: Option<&Collider>,
    opts: TacticalHudOptions,
) -> Vec<nades_render::hud::Rect> {
    let mut rects = Vec::new();
    let mut chrome = Vec::new();
    let mut avoid_rects = Vec::new();
    let spectate_sample = opts.spectate_player.and_then(|idx| scene.players.get(idx).and_then(|p| p.at(t).map(|s| (idx, p, s))));
    let spectate_eye = spectate_sample.as_ref().map(|(_, _, s)| DVec3::from_array(s.feet) + DVec3::Z * s.eye);

    // Build Layer 4 broadcast/tactical chrome up front so round pill, defuse bar, roster boxes, and caption
    // inform nameplate and 3D annotation label de-overlap, then append it after POV scope mask & flash whiteout.
    if opts.show_hud && (scene.round.is_some() || !scene.players.is_empty() || !scene.bomb.is_empty())
        && let Some(pill_rect) = crate::hud::round_pill(&mut chrome, scene.round.as_ref(), &scene.players, &scene.bomb, t, size)
    {
        avoid_rects.push(pill_rect);
    }
    if opts.show_hud && !scene.bomb.is_empty()
        && let Some(defuse_rect) = crate::hud::defuse_bar(&mut chrome, scene.round.as_ref(), &scene.bomb, t, size)
    {
        avoid_rects.push(defuse_rect);
    }
    if opts.show_hud && !scene.kills.is_empty() {
        crate::hud::killfeed(&mut chrome, &scene.kills, t, size);
    }
    if opts.show_hud
        && let Some((_, player, sample)) = &spectate_sample
    {
        let weapon = sample.weapon.as_deref().map(weapon_display_name);
        crate::hud::spectate_badge(&mut chrome, &player.name, player.side, sample.alive, sample.health, weapon.as_deref(), sample.flashed, size);
    }
    if opts.show_roster && !scene.players.is_empty() {
        avoid_rects.extend(crate::hud::team_rosters(&mut chrome, &scene.players, t, size));
    }
    if opts.show_hud
        && let Some(label) = scene.round.as_ref().and_then(|r| r.label.as_deref())
        && let Some(cap_rect) = crate::hud::caption(&mut chrome, label, size)
    {
        avoid_rects.push(cap_rect);
    }

    // Layer 1: projected 3D player nameplates (drawn underneath POV scope mask & flash whiteout for honest sightlines).
    if opts.show_players && !scene.players.is_empty() {
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let vp = eye.view_proj(aspect) * nades_render::throw::source_to_scene();
        let (w, h) = (size.0 as f32, size.1 as f32);
        let u = (h / 720.0).max(0.5);
        let margin_x = (16.0 * u).min(w * 0.2);
        let margin_top = (44.0 * u).min(h * 0.2);
        let margin_bottom = (16.0 * u).min(h * 0.2);
        let mut plates = Vec::new();
        for (idx, p) in scene.players.iter().enumerate() {
            if opts.spectate_player == Some(idx) {
                continue;
            }
            let Some(sample) = p.at(t) else { continue };
            if !sample.alive {
                continue;
            }
            // In honest-sightline spectator POV (`!xray_players`), suppress nameplates occluded behind solid map geometry.
            if !opts.xray_players
                && let (Some(cam_eye), Some(c)) = (spectate_eye, collider)
            {
                let target_head = DVec3::from_array(sample.feet) + DVec3::Z * sample.eye;
                let target_chest = DVec3::from_array(sample.feet) + DVec3::Z * (sample.eye * 0.6);
                if !c.clear_between(cam_eye, target_head) && !c.clear_between(cam_eye, target_chest) {
                    continue;
                }
            }
            let head = glam::Vec4::new(sample.feet[0] as f32, sample.feet[1] as f32, (sample.feet[2] + sample.eye + 18.0) as f32, 1.0);
            let clip = vp * head;
            if clip.w <= 0.4 {
                continue;
            }
            let ndc = clip.truncate() / clip.w;
            if !(0.0..1.0).contains(&ndc.z) {
                continue;
            }
            let sx = (ndc.x * 0.5 + 0.5) * w;
            let sy = (0.5 - ndc.y * 0.5) * h;
            if sx >= margin_x && sx <= w - margin_x && sy >= margin_top && sy <= h - margin_bottom {
                plates.push(crate::hud::Nameplate {
                    name: p.name.clone(),
                    health: sample.health,
                    side: p.side,
                    flashed: sample.flashed,
                    weapon: sample.weapon,
                    screen_x: sx,
                    screen_y: sy,
                    depth: clip.w,
                });
            }
        }
        avoid_rects.extend(crate::hud::nameplates(&mut rects, plates, size, opts.show_weapons, &avoid_rects));
    }
    if !scene.annotations.is_empty() {
        annotation_hud(&mut rects, &scene.annotations, t, eye, size, &avoid_rects);
    }

    // Layer 2: first-person optic — sniper scope circular mask + crosshairs, or standard hip-fire crosshair.
    let sniper_scoped = opts.pov_scope_overlay && spectate_sample.as_ref().is_some_and(|(_, _, s)| is_sniper_scoped(s));
    if sniper_scoped {
        crate::hud::sniper_scope(&mut rects, size);
    } else if opts.crosshair && spectate_sample.as_ref().is_none_or(|(_, _, s)| s.alive) {
        rects.extend(crate::offscreen::crosshair_paints(size.0, size.1).map(|(at, color)| nades_render::hud::Rect { at: at.map(|v| v as f32), color, alpha: 1.0 }));
    }

    // Layer 3: first-person flash-blind whiteout (only in active POV; covers world, nameplates, and optics).
    if opts.pov_flash_overlay
        && let Some((_, _, sample)) = &spectate_sample
        && sample.alive
    {
        crate::hud::flash_whiteout(&mut rects, sample.flashed, size);
    }

    // Layer 4: spectator/tactical HUD chrome stays readable on top of scope mask and flash whiteout.
    rects.extend(chrome);
    rects
}

/// The point on the map under the cursor: a ray from `camera` through `(x, y)` of a view `size` points across (0..1
/// each way from its top left), to the first surface the collider has.
#[cfg(any(feature = "gui", test))]
pub fn pick(collider: &Collider, camera: &CsView, (x, y): (f64, f64), aspect: f64) -> Option<DVec3> {
    let forward = nades_scene::camera::forward(camera.pitch, camera.yaw);
    let right = forward.cross(DVec3::Z).normalize_or(DVec3::Y);
    let up = right.cross(forward);
    let half = (camera.fov.to_radians() / 2.0).tan();
    let dir = (forward + right * (2.0 * x - 1.0) * half * aspect + up * (1.0 - 2.0 * y) * half).normalize();
    collider.hit_distance(camera.eye, dir, 20_000.0).map(|d| camera.eye + dir * d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lineup_flash_marker_keeps_pulsing_after_the_real_burst() {
        assert_eq!(flash_marker_time(-0.5), -0.5);
        assert_eq!(flash_marker_time(0.05), 0.05);
        let at_two = flash_marker_time(2.0);
        let at_eight = flash_marker_time(8.0);
        assert!((0.085..=0.115).contains(&at_two));
        assert!((0.085..=0.115).contains(&at_eight));
        assert!((at_two - at_eight).abs() > 0.001);
    }

    #[test]
    fn a_throw_is_simulated_on_its_own_clock_and_placed_on_the_scenes() {
        let smoke = SceneThrow::new(Grenade::He, [0.0, 0.0, 0.0], -10.0, 0.0);
        let b = simulate(&smoke, None, DVec3::Z);
        let det = b.path.detonation.t;
        assert!(det > 0.0 && b.stage.flight.is_some());
        assert_eq!(b.detonates_at(2.0), 2.0 + det);
        assert!((b.local(2.0, 2.0 + det + 0.1) - 0.1).abs() < 1e-9);
        // the same spot, angles and technique are one simulation, whatever the start or label
        let later = SceneThrow { start: 5.0, label: Some("x".into()), ..smoke.clone() };
        assert_eq!(key(&later), key(&smoke));
        assert_ne!(key(&SceneThrow { crouch: true, ..smoke.clone() }), key(&smoke));
        assert_ne!(key(&SceneThrow { speed: Some(30.0), ..smoke.clone() }), key(&smoke));
        let placed = vec![(Arc::new(b), 2.0)];
        assert_eq!(active(&placed, 2.0 + det + 0.01), ["he"]);
        assert!(active(&placed, 2.0 + det - 0.2).contains(&"flight".to_string()));
        assert!(active(&placed, 0.5).is_empty(), "nothing before it is thrown");
        assert!(end(&placed) > 2.0 + det);
        assert!(!smoking(&placed, 3.0));
    }

    #[test]
    fn the_hands_play_the_draw_the_pin_the_throw_and_the_next_item() {
        use nades_control::scene::{Held, Input, PlayerTrack};
        // a knife, the smoke taken 2 s before it leaves the hand, the left button down from −1.5 s to −0.1 s, then the AK
        let sample = |t: f64| PlayerSample { t, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, inputs: if (-1.5..-0.1).contains(&t) { vec![Input::Attack] } else { Vec::new() } };
        let rows = [(-5.0, "knife_karambit"), (-2.0, "smokegrenade"), (0.0, "ak47")].map(|(t, item)| Held { t, item: item.into() }).to_vec();
        let track = PlayerTrack { name: None, side: None, flight: Vec::new(), held: rows, gloves: Some("sporty_gloves".into()), viewmodel: None, samples: (-50..=30).map(|i| sample(f64::from(i) / 10.0)).collect() };
        let throw = SceneThrow { player: Some(track), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) };
        let at = |t: f64| {
            let p = held(&throw, t).unwrap();
            (p.item, p.now.clip, (p.now.seconds * 100.0).round() / 100.0, p.shown)
        };
        let is = |item: &str, clip: &str, seconds: f32, shown: bool| (item.to_string(), clip.to_string(), seconds, shown);
        // held since before the track began: no draw
        assert_eq!(at(-4.0), is("knife_karambit", "idle", 1.0, true));
        assert_eq!(at(-1.8), is("smokegrenade", "draw", 0.2, true));
        assert_eq!(at(-1.2), is("smokegrenade", "pullpin", 0.3, true));
        assert_eq!(at(-0.3), is("smokegrenade", "throwcharge_high", 0.23, true));
        // the button is up at −0.1: the throw, the grenade in the hand until 0
        assert_eq!(at(-0.05), is("smokegrenade", "throw_overhand", 0.05, true));
        assert_eq!(at(0.2), is("smokegrenade", "throw_overhand", 0.3, false));
        // the AK comes up once the throw is followed through, 0.45 s after the button came up
        assert_eq!(at(0.55), is("ak47", "draw", 0.2, true));
        assert_eq!((held(&throw, 0.0).unwrap().gloves.as_deref(), held(&throw, 0.0).unwrap().fov), (Some("sporty_gloves"), 60.0));
        // the right button throws underhand
        assert_eq!(held(&SceneThrow { click: Click::Right, ..throw.clone() }, -0.05).unwrap().now.clip, "throw_underhand");
        assert_eq!(held(&SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0), 0.0), None);
    }

    #[test]
    fn a_recorded_flight_is_the_throws_path_and_its_end_the_detonation() {
        use nades_control::scene::{PlayerSample, PlayerTrack};
        // a row a tick: twenty ticks down onto a floor at z 0, twenty up off it, slower
        let tick = 1.0 / 64.0;
        let down = (0..=20).map(|k| [f64::from(k) * tick, f64::from(k) * 4.0, 0.0, 80.0 - f64::from(k) * 4.0]);
        let up = (1..=20).map(|k| [f64::from(20 + k) * tick, 80.0 + f64::from(k) * 2.0, 0.0, f64::from(k) * 1.5]);
        let flight: Vec<[f64; 4]> = down.chain(up).collect();
        let track = PlayerTrack { name: None, side: None, flight, held: Vec::new(), gloves: None, viewmodel: None, samples: vec![PlayerSample { t: 0.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, inputs: Vec::new() }] };
        let throw = SceneThrow { movement: Movement::Jumpthrow, player: Some(track), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) };
        let b = simulate(&throw, None, DVec3::Z);
        // a jump-throw lets go 0.107 s after it starts, and the recording runs from there
        let released = nades_physics::JUMPTHROW_RELEASE_T;
        assert_eq!((b.path.release.t, b.path.release.p0), (released, DVec3::new(0.0, 0.0, 80.0)));
        assert_eq!((b.path.detonation.t, b.path.detonation.pos), (released + 40.0 * tick, DVec3::new(120.0, 0.0, 30.0)));
        // one bounce, where it turns, off a surface that faces up
        assert_eq!(b.path.bounces.len(), 1, "{:?}", b.path.bounces);
        assert!(b.path.bounces[0].pos == DVec3::new(80.0, 0.0, 0.0) && b.path.bounces[0].normal.z > 0.9, "{:?}", b.path.bounces);
        assert!(b.report(0, 0.0).recorded && !simulate(&SceneThrow { player: None, ..throw.clone() }, None, DVec3::Z).report(0, 0.0).recorded);
        // another recording of the same spot is another simulation
        let mut other = throw.clone();
        other.player.as_mut().unwrap().flight[40][1] = 170.0;
        assert_ne!(key(&other), key(&throw));
    }

    #[test]
    fn a_report_s_simulation_reports_what_a_drawn_one_does() {
        // a floor and a wall beside it, as both colliders
        let room = || {
            let quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| [[a, b, c], [a, c, d]];
            let mut triangles = quad([-3000.0, -3000.0, 0.0], [3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0], [-3000.0, 3000.0, 0.0]).to_vec();
            triangles.extend(quad([600.0, -800.0, 0.0], [600.0, 800.0, 0.0], [600.0, 800.0, 300.0], [600.0, -800.0, 300.0]));
            Collider::new(triangles)
        };
        let colliders = Colliders { sight: room(), flight: room() };
        // what it did, but how long working it out took
        let report = |b: &Built| nades_control::scene::ThrowReport { ms: 0.0, ..b.report(0, 1.5) };
        for grenade in [Grenade::Smoke, Grenade::Flash, Grenade::He, Grenade::Molotov, Grenade::Incendiary, Grenade::Decoy] {
            let t = SceneThrow::new(grenade, [0.0, 0.0, 0.0], 10.0, 0.0);
            let (drawn, reported) = (simulate(&t, Some(&colliders), DVec3::Z), simulate_report(&t, Some(&colliders)));
            assert_eq!(report(&drawn), report(&reported), "{grenade:?}");
            assert!(reported.volume.is_none() && drawn.volume.is_some() == (grenade == Grenade::Smoke), "{grenade:?}");
        }
    }

    #[test]
    fn the_follow_view_trails_the_grenade_and_ends_over_what_it_left() {
        let b = simulate(&SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 90.0), None, DVec3::Z);
        let flying = views::follow(&b, -0.5, None);
        // behind it, so looking roughly the way it was thrown (+y)
        assert!(nades_scene::camera::forward(flying.pitch, flying.yaw).y > 0.5, "{flying:?}");
        let after = views::follow(&b, 1.0, None);
        let towards = (b.stage.focus - after.eye).normalize();
        assert!(nades_scene::camera::forward(after.pitch, after.yaw).dot(towards) > 0.99);
    }

    #[test]
    fn a_ray_through_the_middle_of_the_view_hits_what_the_camera_faces() {
        let floor = Collider::new(vec![[[-1000.0, -1000.0, 0.0], [1000.0, -1000.0, 0.0], [0.0, 1000.0, 0.0]]]);
        let camera = CsView { eye: DVec3::new(0.0, 0.0, 64.0), pitch: 45.0, yaw: 0.0, fov: vertical_fov() };
        let at = pick(&floor, &camera, (0.5, 0.5), 16.0 / 9.0).unwrap();
        assert!(at.distance(DVec3::new(64.0, 0.0, 0.0)) < 1e-6, "{at}");
        // further up the screen is further away
        assert!(pick(&floor, &camera, (0.5, 0.3), 16.0 / 9.0).unwrap().x > 64.0);
    }

    #[test]
    fn cloud_blasts_pairs_nearby_he_only_during_its_break_window() {
        let floor = Collider::new(vec![
            [[-3000.0, -3000.0, 0.0], [3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0]],
            [[-3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0], [-3000.0, 3000.0, 0.0]],
        ]);
        let colliders = Colliders { sight: floor.clone(), flight: floor };
        let smoke = Arc::new(simulate(&SceneThrow::new(Grenade::Smoke, [0.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));
        let he_near = Arc::new(simulate(&SceneThrow::new(Grenade::He, [0.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));
        let he_far = Arc::new(simulate(&SceneThrow::new(Grenade::He, [2000.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));
        let he_early = Arc::new(simulate(&SceneThrow::new(Grenade::He, [0.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));

        // smoke pops around ~2s + start(5.0) => ~7s; he_near detonates at +5s into the smoke; he_early detonates 3s BEFORE the smoke pops
        let smoke_start = 5.0;
        let smoke_det = smoke.detonates_at(smoke_start);
        let smoke_end = smoke.ends_at(smoke_start);
        let near_start = smoke_det + 5.0 - he_near.path.detonation.t;
        let near_det = he_near.detonates_at(near_start);
        let early_start = smoke_det - 3.0 - he_early.path.detonation.t;
        let placed: Vec<Placed> = vec![(smoke.clone(), smoke_start), (he_near.clone(), near_start), (he_far, near_start), (he_early, early_start)];
        let cloud = smoke.stage.cloud.as_ref().expect("smoke cloud");

        // before HE detonates: inactive
        assert_eq!(cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, near_det - 0.1, true).1, 0);
        // right after HE detonates: 1 blast (near only; far and early excluded), stable mask_key across the break
        let (b1, c1, s1, k1) = cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, near_det + 0.25, true);
        let (b2, c2, _, k2) = cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, near_det + 1.5, true);
        assert_eq!((c1, c2, s1.len()), (1, 1, 1));
        assert!(k1 != 0 && k1 == k2, "mask key stays stable across frames");
        assert!((b1[0].elapsed - 0.25).abs() < 1e-4 && (b2[0].elapsed - 1.5).abs() < 1e-4);
        // after BLAST_DURATION: fully refilled, back to 0 active blasts
        assert_eq!(cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, near_det + BLAST_DURATION + 0.1, true).1, 0);
    }

    #[test]
    fn cloud_blasts_handles_staggered_multi_he_and_caps_at_max_blasts() {
        let floor = Collider::new(vec![
            [[-3000.0, -3000.0, 0.0], [3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0]],
            [[-3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0], [-3000.0, 3000.0, 0.0]],
        ]);
        let colliders = Colliders { sight: floor.clone(), flight: floor };
        let smoke = Arc::new(simulate(&SceneThrow::new(Grenade::Smoke, [0.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));
        let cloud = smoke.stage.cloud.as_ref().expect("smoke cloud");
        let smoke_det = smoke.detonates_at(0.0);
        let smoke_end = smoke.ends_at(0.0);

        // Two staggered HEs hitting the same smoke 1.5 s apart keep stable slots & mask_key across the overlap.
        let he_a = Arc::new(simulate(&SceneThrow::new(Grenade::He, [-20.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));
        let he_b = Arc::new(simulate(&SceneThrow::new(Grenade::He, [20.0, 0.0, 0.0], -5.0, 0.0), Some(&colliders), DVec3::Z));
        let start_a = smoke_det + 2.0 - he_a.path.detonation.t;
        let start_b = smoke_det + 3.5 - he_b.path.detonation.t;
        let det_a = he_a.detonates_at(start_a);
        let det_b = he_b.detonates_at(start_b);
        let placed: Vec<Placed> = vec![(smoke.clone(), 0.0), (he_b.clone(), start_b), (he_a.clone(), start_a)];

        // While only A is active, slot 0 is A (elapsed >= 0) and slot 1 is B (inactive, elapsed < 0).
        let (b1, c1, _, k1) = cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, det_a + 0.5, true);
        assert_eq!(c1, 2);
        assert!(b1[0].elapsed > 0.4 && b1[1].elapsed < 0.0);
        // When both A and B overlap, the same mask_key and slot order hold.
        let (b2, c2, _, k2) = cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, det_b + 0.5, true);
        assert_eq!((c2, k2), (2, k1));
        assert!((b2[0].elapsed - 2.0).abs() < 1e-4 && (b2[1].elapsed - 0.5).abs() < 1e-4);
        // After A expires while B is still refilling, slot 0 goes inactive and slot 1 stays active.
        let (b3, c3, _, k3) = cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &placed, det_a + BLAST_DURATION + 0.5, true);
        assert_eq!((c3, k3), (2, k1));
        assert!(b3[0].elapsed < 0.0 && b3[1].elapsed > 0.0);

        // With 6 HEs on one smoke across its lifetime, active blasts at `t` are prioritized within MAX_BLASTS.
        let mut many = vec![(smoke.clone(), 0.0)];
        for i in 0..6 {
            let start = smoke_det + 1.0 + f64::from(i) * 2.0 - he_a.path.detonation.t;
            many.push((he_a.clone(), start));
        }
        let late_t = smoke_det + 11.5; // hits HE #5 (det at +11.0s) and HE #4 (det at +9.0s)
        let (bm, cm, sm, _) = cloud_blasts(cloud, smoke.id, smoke_det, smoke_end, &many, late_t, true);
        assert_eq!((cm as usize, sm.len()), (MAX_BLASTS, MAX_BLASTS));
        assert!(bm.iter().any(|b| (b.elapsed - 0.5).abs() < 1e-3), "latest active HE must be included: {bm:?}");
    }

    #[test]
    fn ignites_false_and_effect_duration_shape_fire_and_smoke_stages() {
        let floor = Collider::new(vec![
            [[-3000.0, -3000.0, 0.0], [3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0]],
            [[-3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0], [-3000.0, 3000.0, 0.0]],
        ]);
        let colliders = Colliders { sight: floor.clone(), flight: floor };

        let airburst = SceneThrow { ignites: Some(false), ..SceneThrow::new(Grenade::Molotov, [0.0, 0.0, 0.0], 15.0, 0.0) };
        let b_air = simulate(&airburst, Some(&colliders), DVec3::Z);
        assert!(b_air.stage.fire.is_none());
        assert_eq!(b_air.report(0, 0.0).fire_flames, None);

        let short_fire = SceneThrow { effect_duration: Some(2.77), ..SceneThrow::new(Grenade::Molotov, [0.0, 0.0, 0.0], 15.0, 0.0) };
        let b_fire = simulate(&short_fire, Some(&colliders), DVec3::Z);
        let fire = b_fire.stage.fire.as_ref().expect("fire ignites");
        assert!((fire.end - 2.77).abs() < 1e-9);
        assert!((b_fire.stage.duration - (2.77 + nades_scene::fire::AFTERMATH)).abs() < 1e-9);
        assert!(fire.flames.iter().all(|f| (f.end - 2.77).abs() < 1e-9));

        let short_smoke = SceneThrow { effect_duration: Some(12.0), ..SceneThrow::new(Grenade::Smoke, [0.0, 0.0, 0.0], 15.0, 0.0) };
        let b_smoke = simulate(&short_smoke, Some(&colliders), DVec3::Z);
        let cloud = b_smoke.stage.cloud.as_ref().expect("smoke cloud");
        assert!((cloud.hold_seconds - 9.5).abs() < 1e-9);
        assert!((b_smoke.stage.duration - 12.0).abs() < 1e-9);
    }

    #[test]
    fn simulated_smoke_dynamically_extinguishes_overlapping_fire_respecting_walls() {
        let quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| [[a, b, c], [a, c, d]];
        let mut tris = quad([-3000.0, -3000.0, 0.0], [3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0], [-3000.0, 3000.0, 0.0]).to_vec();
        // Solid wall at y = 50 dividing y = 0 and y = 100
        tris.extend(quad([-2000.0, 50.0, 0.0], [2000.0, 50.0, 0.0], [2000.0, 50.0, 300.0], [-2000.0, 50.0, 300.0]));
        let collider = Collider::new(tris);
        let colliders = Colliders { sight: collider.clone(), flight: collider.clone() };

        let molly = Arc::new(simulate(&SceneThrow::new(Grenade::Molotov, [0.0, 0.0, 0.0], 25.0, 0.0), Some(&colliders), DVec3::Z));
        let smoke_same = Arc::new(simulate(&SceneThrow::new(Grenade::Smoke, [0.0, 0.0, 0.0], 25.0, 0.0), Some(&colliders), DVec3::Z));
        let smoke_behind_wall = Arc::new(simulate(&SceneThrow::new(Grenade::Smoke, [0.0, 100.0, 0.0], 25.0, 0.0), Some(&colliders), DVec3::Z));

        let fire_det = molly.detonates_at(0.0);
        let smoke_start = (fire_det + 2.0 - smoke_same.path.detonation.t).max(0.0);
        let smoke_det = smoke_same.detonates_at(smoke_start);

        // Open side: smoke extinguishes fire at (smoke_det + 0.2 - fire_det)
        let placed_open: Vec<Placed> = vec![(molly.clone(), 0.0), (smoke_same.clone(), smoke_start)];
        let ext = fire_extinguish_local(&molly, 0.0, &placed_open, Some(&collider)).expect("extinguished");
        assert!((ext - (smoke_det + 0.2 - fire_det)).abs() < 1e-6);

        // Across wall: smoke does NOT extinguish fire
        let wall_start = (fire_det + 2.0 - smoke_behind_wall.path.detonation.t).max(0.0);
        let placed_wall: Vec<Placed> = vec![(molly.clone(), 0.0), (smoke_behind_wall, wall_start)];
        assert!(fire_extinguish_local(&molly, 0.0, &placed_wall, Some(&collider)).is_none());

        // Explicit recorded effect_duration overrides dynamic extinguishment
        let recorded_molly = Arc::new(simulate(&SceneThrow { effect_duration: Some(4.0), ..molly.throw.clone() }, Some(&colliders), DVec3::Z));
        let placed_rec: Vec<Placed> = vec![(recorded_molly.clone(), 0.0), (smoke_same, smoke_start)];
        assert!(fire_extinguish_local(&recorded_molly, 0.0, &placed_rec, Some(&collider)).is_none());
    }

    #[test]
    fn undeployed_smoke_and_zero_duration_fire_suppress_clouds_flames_and_lights() {
        let floor = Collider::new(vec![
            [[-3000.0, -3000.0, 0.0], [3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0]],
            [[-3000.0, -3000.0, 0.0], [3000.0, 3000.0, 0.0], [-3000.0, 3000.0, 0.0]],
        ]);
        let colliders = Colliders { sight: floor.clone(), flight: floor.clone() };

        // Undeployed smoke (effect_duration: 0.0) produces no cloud, no volume, and zero effect duration.
        let undeployed = Arc::new(simulate(&SceneThrow { effect_duration: Some(0.0), ..SceneThrow::new(Grenade::Smoke, [0.0, 0.0, 0.0], 25.0, 0.0) }, Some(&colliders), DVec3::Z));
        assert!(undeployed.stage.cloud.is_none());
        assert!(undeployed.volume.is_none());
        assert_eq!(undeployed.stage.duration, 0.0);
        let rep = undeployed.report(0, 0.0);
        assert_eq!((rep.smoke_voxels, rep.effect_seconds), (None, 0.0));
        let det = undeployed.detonates_at(0.0);
        let placed_smoke: Vec<Placed> = vec![(undeployed.clone(), 0.0)];
        assert!(!smoking(&placed_smoke, det + 0.5));
        assert!(!active(&placed_smoke, det + 0.5).iter().any(|k| k == "smoke"));

        // An undeployed smoke must not dynamically extinguish an overlapping fire.
        let molly = Arc::new(simulate(&SceneThrow::new(Grenade::Molotov, [0.0, 0.0, 0.0], 25.0, 0.0), Some(&colliders), DVec3::Z));
        let placed_with_undeployed: Vec<Placed> = vec![(molly.clone(), 0.0), (undeployed, 0.0)];
        assert!(fire_extinguish_local(&molly, 0.0, &placed_with_undeployed, Some(&floor)).is_none());

        // Extinguished-on-impact fire (effect_duration: 0.0) suppresses fire, flames, and dynamic light completely.
        for g in [Grenade::Molotov, Grenade::Incendiary] {
            let zero_fire = simulate(&SceneThrow { effect_duration: Some(0.0), ..SceneThrow::new(g, [0.0, 0.0, 0.0], 25.0, 0.0) }, Some(&colliders), DVec3::Z);
            assert!(zero_fire.stage.fire.is_none(), "{g:?}");
            assert_eq!(zero_fire.stage.duration, 0.0, "{g:?}");
            assert_eq!(zero_fire.report(0, 0.0).fire_flames, None, "{g:?}");
            for t in [0.0, 0.05, 0.2, 1.0] {
                assert!(zero_fire.stage.light_at(t).is_none(), "{g:?} at {t}");
            }
        }

        // Dynamic extinguishment at t = 0 (already-active smoke where molotov lands) suppresses fire and light cleanly.
        let active_smoke = Arc::new(simulate(&SceneThrow::new(Grenade::Smoke, [0.0, 0.0, 0.0], 25.0, 0.0), Some(&colliders), DVec3::Z));
        let molly_start = active_smoke.detonates_at(0.0) + 3.0;
        let placed_ext0: Vec<Placed> = vec![(active_smoke, 0.0), (molly.clone(), molly_start)];
        assert_eq!(fire_extinguish_local(&molly, molly_start, &placed_ext0, Some(&floor)), Some(0.0));
        let stage = resolved_stage(&molly, molly_start, &placed_ext0, Some(&floor));
        assert!(stage.fire.is_none());
        assert_eq!(stage.duration, 0.0);
        assert!(stage.light_at(0.05).is_none());
    }

    #[test]
    fn active_tracers_and_death_markers_respect_timing_and_collider_clipping() {
        // Wall at x = 200 blocking rays along +X.
        let quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| [[a, b, c], [a, c, d]];
        let wall = Collider::new(quad([200.0, -500.0, -100.0], [200.0, 500.0, -100.0], [200.0, 500.0, 400.0], [200.0, -500.0, 400.0]).to_vec());

        let shots = vec![
            ShotEvent { t: 10.0, origin: [0.0, 0.0, 64.0], target: [1000.0, 0.0, 64.0], side: Side::T, weapon: "ak47".into() },
            ShotEvent { t: 10.02, origin: [0.0, 0.0, 64.0], target: [-800.0, 0.0, 64.0], side: Side::Ct, weapon: "awp".into() },
        ];
        // At t = 10.05: both tracers active; +X shot clipped at x ≈ 201, -X AWP shot unclipped and heavy.
        let tr = active_tracers(&shots, 10.05, Some(&wall), None, true);
        assert_eq!(tr.len(), 2);
        assert!(!tr[0].is_ct && !tr[0].heavy && tr[0].xray);
        assert!((tr[0].target.x - 201.0).abs() < 2.0, "clipped against wall: {:?}", tr[0].target);
        assert!(tr[1].is_ct && tr[1].heavy);
        assert!((tr[1].target.x - (-800.0)).abs() < 1e-3);

        // At t = 10.15: AK47 expired (0.15 >= 0.14), AWP still active (0.13 < 0.16).
        let tr2 = active_tracers(&shots, 10.15, Some(&wall), None, false);
        assert_eq!(tr2.len(), 1);
        assert!(tr2[0].heavy);

        // At t = 10.25: both expired.
        assert!(active_tracers(&shots, 10.25, Some(&wall), None, false).is_empty());

        // Death marker appears at alive->dead transition and expires after DEATH_MARKER_SECONDS (4.0 s).
        use nades_control::scene::{PlayerUtility, WorldPlayerSample};
        let wp = |t: f64, alive: bool| WorldPlayerSample {
            t,
            feet: [100.0, 50.0, 0.0],
            eye: 64.0,
            pitch: 0.0,
            yaw: 0.0,
            alive,
            health: if alive { 100 } else { 0 },
            flashed: 0.0,
            weapon: None,
            primary_weapon: None,
            utility: PlayerUtility::default(),
            scoped: false,
            fov: None,
        };
        let players = vec![
            ScenePlayer { name: "NiKo".into(), side: Side::Ct, samples: vec![wp(9.0, true), wp(10.0, false)] },
            ScenePlayer { name: "old_dead".into(), side: Side::T, samples: vec![wp(0.0, false)] },
        ];
        assert!(active_death_markers(&players, &[], 9.5, true).is_empty(), "still alive");
        let dm = active_death_markers(&players, &[], 11.5, true);
        assert_eq!(dm.len(), 1, "only freshly fallen player emits death marker");
        assert!(dm[0].is_ct && (dm[0].age - 1.5).abs() < 1e-4);
        assert!(active_death_markers(&players, &[], 14.1, true).is_empty(), "expired after 4.0 s");
    }

    #[test]
    fn spectate_helpers_normalize_weapons_pose_held_items_and_self_cull_cleanly() {
        assert_eq!(normalize_weapon_item("AK-47", Side::T).as_deref(), Some("ak47"));
        assert_eq!(normalize_weapon_item("weapon_m4a1_silencer", Side::Ct).as_deref(), Some("m4a1_silencer"));
        assert_eq!(normalize_weapon_item("M4A1-S", Side::Ct).as_deref(), Some("m4a1_silencer"));
        assert_eq!(normalize_weapon_item("knife", Side::T).as_deref(), Some("knife_t"));
        assert_eq!(normalize_weapon_item("knife", Side::Ct).as_deref(), Some("knife"));
        assert_eq!(normalize_weapon_item("knife_butterfly", Side::Ct).as_deref(), Some("knife_butterfly"));
        assert_eq!(normalize_weapon_item("   ", Side::T), None);
        assert_eq!(weapon_display_name("m4a1_silencer"), "M4A1-S");
        assert_eq!(weapon_display_name("knife_butterfly"), "KNIFE");

        use nades_control::scene::PlayerUtility;
        let wp = |t: f64, alive: bool, weapon: Option<&str>| WorldPlayerSample {
            t,
            feet: [100.0, 200.0, 0.0],
            eye: 64.0,
            pitch: -5.0,
            yaw: 90.0,
            alive,
            health: if alive { 100 } else { 0 },
            flashed: 0.0,
            weapon: weapon.map(str::to_string),
            primary_weapon: None,
            utility: PlayerUtility::default(),
            scoped: false,
            fov: None,
        };
        let player = ScenePlayer {
            name: "m0NESY".into(),
            side: Side::Ct,
            samples: vec![
                wp(0.0, true, Some("knife_butterfly")),
                wp(2.0, true, Some("hegrenade")),
                wp(4.0, true, Some("m4a1_silencer")),
                wp(6.0, false, None),
            ],
        };
        let other = ScenePlayer { name: "TeSeS".into(), side: Side::Ct, samples: vec![wp(0.0, true, Some("ak47"))] };

        // Held since start plays idle; mid-track switch plays draw then settles to idle; dead returns None.
        let p0 = spectate_held(&player, 0.5).unwrap();
        assert_eq!((p0.item.as_str(), p0.now.clip.as_str(), p0.gloves.as_deref()), ("knife_butterfly", "idle", Some("ct_gloves")));
        let p_draw = spectate_held(&player, 2.25).unwrap();
        assert_eq!((p_draw.item.as_str(), p_draw.now.clip.as_str()), ("hegrenade", "draw"));
        let p_idle = spectate_held(&player, 3.5).unwrap();
        assert_eq!((p_idle.item.as_str(), p_idle.now.clip.as_str()), ("hegrenade", "idle"));
        let p_m4 = spectate_held(&player, 4.1).unwrap();
        assert_eq!((p_m4.item.as_str(), p_m4.now.clip.as_str()), ("m4a1_silencer", "draw"));
        assert!(spectate_held(&player, 6.5).is_none());

        // Self-culling hides spectated player index only, never teammates.
        let sample = player.at(1.0).unwrap();
        assert!(is_self_culled(Some(PovTarget::Spectate(0)), &[], 0, &player, &sample, 1.0));
        assert!(!is_self_culled(Some(PovTarget::Spectate(0)), &[], 1, &other, &sample, 1.0));
        assert!(!is_self_culled(None, &[], 0, &player, &sample, 1.0));

        // Spectate camera tracks world eye.
        let cam = views::spectate(&[player.clone(), other.clone()], 0, 1.0).unwrap();
        assert_eq!((cam.eye, cam.pitch, cam.yaw), (DVec3::new(100.0, 200.0, 64.0), -5.0, 90.0));

        // Tactical HUD with spectate_player keeps both alive in round_pill while hiding own nameplate and drawing crosshair.
        let mut scene = Scene::new("de_mirage");
        scene.players = vec![player, other];
        let eye = crate::views::of(&cam);
        let hud_spectate = tactical_hud(
            &scene,
            1.0,
            &eye,
            (1280, 720),
            None,
            TacticalHudOptions { show_players: true, show_hud: true, xray_players: false, show_weapons: true, show_roster: false, spectate_player: Some(0), crosshair: true, pov_flash_overlay: true, pov_scope_overlay: true },
        );
        // Green crosshair arms present
        assert!(hud_spectate.iter().any(|r| r.color == [50, 250, 50]));
        // CT accent bar present (round pill + spectate badge)
        assert!(hud_spectate.iter().any(|r| r.color == crate::hud::CT_COLOR));
    }

    #[test]
    fn pov_scope_fov_viewmodel_hiding_and_flash_whiteout_respect_toggles_and_non_pov() {
        assert!(is_sniper_rifle(Some("awp")));
        assert!(is_sniper_rifle(Some("SSG 08")));
        assert!(is_sniper_rifle(Some("weapon_g3sg1")));
        assert!(is_sniper_rifle(Some("SCAR-20")));
        assert!(!is_sniper_rifle(Some("ak47")));
        assert!(!is_sniper_rifle(Some("aug")));
        assert!(!is_sniper_rifle(None));

        use nades_control::scene::PlayerUtility;
        let mk_sample = |t: f64, weapon: &str, scoped: bool, fov: Option<f32>, flashed: f32| WorldPlayerSample {
            t,
            feet: [0.0; 3],
            eye: 64.0,
            pitch: 0.0,
            yaw: 0.0,
            alive: true,
            health: 100,
            flashed,
            weapon: Some(weapon.into()),
            primary_weapon: None,
            utility: PlayerUtility::default(),
            scoped,
            fov,
        };
        let unscoped = mk_sample(0.0, "awp", false, None, 0.0);
        let scoped_default = mk_sample(1.0, "awp", true, None, 0.0);
        let scoped_2x = mk_sample(2.0, "awp", true, Some(7.51), 2.8);
        let scoped_aug = mk_sample(3.0, "aug", true, Some(34.51), 0.0);

        assert!((pov_fov(&unscoped, true) - vertical_fov()).abs() < 1e-6);
        assert!((pov_fov(&scoped_default, true) - DEFAULT_SNIPER_ZOOM_FOV).abs() < 1e-6);
        assert!((pov_fov(&scoped_default, false) - vertical_fov()).abs() < 1e-6);
        assert!((pov_fov(&scoped_2x, true) - 7.51).abs() < 1e-3);
        assert!((pov_fov(&scoped_aug, true) - 34.51).abs() < 1e-3);
        assert!(is_sniper_scoped(&scoped_2x) && !is_sniper_scoped(&scoped_aug));

        let sniper = ScenePlayer { name: "ZywOo".into(), side: Side::Ct, samples: vec![unscoped, scoped_default, scoped_2x] };
        let players = vec![sniper.clone()];
        // Unscoped draws hip-fire AWP viewmodel; scoped hides it when pov_scope_overlay is on, keeps it when off.
        assert!(pov_held_for_frame(PovTarget::Spectate(0), &[], &players, 0.0, true).is_some());
        assert!(pov_held_for_frame(PovTarget::Spectate(0), &[], &players, 1.0, true).is_none());
        assert!(pov_held_for_frame(PovTarget::Spectate(0), &[], &players, 1.0, false).is_some());

        // Spectate camera zooms FOV when scoped and stays unzoomed when disabled.
        let cam_zoom = views::spectate_with_scope(&players, 0, 2.0, true).unwrap();
        let cam_wide = views::spectate_with_scope(&players, 0, 2.0, false).unwrap();
        assert!((cam_zoom.fov - 7.51).abs() < 1e-3);
        assert!((cam_wide.fov - vertical_fov()).abs() < 1e-6);

        // Tactical HUD at t=2.0 (scoped + flashed): draws scope mask, suppresses green hip-fire crosshair, draws full whiteout.
        let mut scene = Scene::new("de_mirage");
        scene.players = players.clone();
        let eye = crate::views::of(&cam_zoom);
        let rects_on = tactical_hud(
            &scene,
            2.0,
            &eye,
            (1280, 720),
            None,
            TacticalHudOptions { show_players: true, show_hud: true, xray_players: false, show_weapons: true, show_roster: false, spectate_player: Some(0), crosshair: true, pov_flash_overlay: true, pov_scope_overlay: true },
        );
        assert!(!rects_on.iter().any(|r| r.color == [50, 250, 50]), "hip-fire crosshair must hide while sniper-scoped");
        assert!(rects_on.iter().any(|r| r.color == [255, 255, 255] && r.alpha >= 0.99 && r.at == [0.0, 0.0, 1280.0, 720.0]));
        assert!(rects_on.iter().any(|r| r.color == [0, 0, 0] && r.alpha >= 0.99 && r.at[0] == 0.0 && r.at[2] > 100.0));

        // Toggles off: hip-fire crosshair returns, no whiteout quad, no scope letterbox.
        let rects_off = tactical_hud(
            &scene,
            2.0,
            &eye,
            (1280, 720),
            None,
            TacticalHudOptions { show_players: true, show_hud: true, xray_players: false, show_weapons: true, show_roster: false, spectate_player: Some(0), crosshair: true, pov_flash_overlay: false, pov_scope_overlay: false },
        );
        assert!(rects_off.iter().any(|r| r.color == [50, 250, 50]));
        assert!(!rects_off.iter().any(|r| r.color == [255, 255, 255] && r.at == [0.0, 0.0, 1280.0, 720.0]));

        // Non-POV (spectate_player: None): NEVER emits flash whiteout or sniper scope even when flags are true.
        let rects_free = tactical_hud(
            &scene,
            2.0,
            &eye,
            (1280, 720),
            None,
            TacticalHudOptions { show_players: true, show_hud: true, xray_players: true, show_weapons: true, show_roster: false, spectate_player: None, crosshair: false, pov_flash_overlay: true, pov_scope_overlay: true },
        );
        assert!(!rects_free.iter().any(|r| r.color == [255, 255, 255] && r.at == [0.0, 0.0, 1280.0, 720.0]));

        // ShotMove::Player (`player_hud`) matches ZywOo in `scene.players` and renders both scope + flash whiteout.
        use nades_control::scene::{PlayerSample, PlayerTrack};
        let track = PlayerTrack {
            name: Some("ZywOo".into()),
            side: Some(Side::Ct),
            flight: Vec::new(),
            held: Vec::new(),
            gloves: None,
            viewmodel: None,
            samples: vec![PlayerSample { t: 0.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, inputs: Vec::new() }],
        };
        let throw = SceneThrow { start: 2.0, player: Some(track), ..SceneThrow::new(Grenade::Flash, [0.0; 3], 0.0, 0.0) };
        let placed = vec![(Arc::new(simulate(&throw, None, DVec3::Z)), 2.0)];
        let phud = player_hud(&placed, &players, 0, 2.0, (1280, 720), true, true, true);
        assert!(phud.iter().any(|r| r.color == [255, 255, 255] && r.alpha >= 0.99 && r.at == [0.0, 0.0, 1280.0, 720.0]));
        assert!(!phud.iter().any(|r| r.color == [50, 250, 50]));
    }

    #[test]
    fn tactical_hud_projects_annotations_only_inside_timing_window() {
        let mut scene = Scene::new("de_mirage");
        scene.annotations = vec![
            Annotation::Label {
                pos: [200.0, 0.0, 64.0],
                text: "Timed Callout".into(),
                start: Some(5.0),
                end: Some(8.0),
                color: [80, 235, 255],
            },
            Annotation::Line {
                from: [200.0, -50.0, 40.0],
                to: [200.0, 50.0, 40.0],
                arrow_head: false,
                label: Some("100 u".into()),
                xray: false,
                start: None,
                end: None,
                color: [255, 215, 65],
            },
        ];
        // Camera at origin looking straight down +X toward the annotations
        let eye = nades_render::View::from_setpos([0.0, 0.0, 64.0], 0.0, 0.0, 0.0);
        let size = (1280, 720);

        let before = tactical_hud(&scene, 4.0, &eye, size, None, TacticalHudOptions::default());
        let during = tactical_hud(&scene, 6.0, &eye, size, None, TacticalHudOptions::default());
        let after = tactical_hud(&scene, 9.0, &eye, size, None, TacticalHudOptions::default());

        // Inside [5, 8], both pills are drawn (more rects than before/after where only the always-on line label shows)
        assert!(!before.is_empty(), "always-on line label should render at t=4");
        assert!(during.len() > before.len(), "timed callout should appear at t=6");
        assert_eq!(before.len(), after.len(), "timed callout should disappear again at t=9");
    }

    #[test]
    fn slice_flight_trail_windows_flight_and_decays_after_detonation() {
        let mut flash = SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 0.0);
        flash.side = Some(Side::T);
        let b = simulate(&flash, None, DVec3::Z);
        let start = 5.0;
        let rel = b.releases_at(start);
        let det = b.detonates_at(start);
        assert!(det - rel > 1.0, "flight should exceed 1 s");

        // Disabled (0.0 s) fast path returns None at any time
        assert!(slice_flight_trail(&b, start, rel + 0.5, 0.0).is_none());
        // Before release returns None
        assert!(slice_flight_trail(&b, start, rel - 0.1, 0.5).is_none());
        assert!(slice_flight_trail(&b, start, rel, 0.5).is_none());

        // Right after release (partial window): tail pinched to 0, head at full radius & alpha
        let early = slice_flight_trail(&b, start, rel + 0.15, 0.5).expect("early flight trail");
        assert_eq!(early.color, nade_color(nades_scene::stage::Grenade::Flash));
        assert_eq!(early.is_ct, Some(false));
        assert!(early.samples.first().unwrap().radius < 1e-4);
        assert!(early.samples.first().unwrap().alpha < 1e-4);
        assert!((early.samples.last().unwrap().radius - TRAIL_HEAD_RADIUS).abs() < 1e-4);
        assert!((early.samples.last().unwrap().alpha - 1.0).abs() < 1e-4);

        // Mid-flight (full 0.5 s window): tail at age==0.5 has 0 radius/alpha, head at age==0 has full radius/alpha
        let mid_t = rel + 0.9;
        let mid = slice_flight_trail(&b, start, mid_t, 0.5).expect("mid-flight trail");
        assert!(mid.samples.len() >= 10);
        let first = mid.samples.first().unwrap();
        let last = mid.samples.last().unwrap();
        assert!(first.radius < 1e-4 && first.alpha < 1e-4);
        assert!((last.radius - TRAIL_HEAD_RADIUS).abs() < 1e-4 && (last.alpha - 1.0).abs() < 1e-4);
        // Radii and alphas increase monotonically from tail to head
        assert!(mid.samples.windows(2).all(|w| w[1].radius + 1e-5 >= w[0].radius && w[1].alpha + 1e-5 >= w[0].alpha));

        // Post-detonation decay: head stays pinned at detonation point while length, radius & alpha shrink smoothly
        let decay_early = slice_flight_trail(&b, start, det + 0.15, 0.5).expect("early post-detonation decay");
        let decay_late = slice_flight_trail(&b, start, det + 0.40, 0.5).expect("late post-detonation decay");
        assert!(decay_early.samples.last().unwrap().pos.distance(b.path.detonation.pos) < 1e-3);
        assert!(decay_late.samples.last().unwrap().pos.distance(b.path.detonation.pos) < 1e-3);
        assert!(decay_early.samples.last().unwrap().alpha < 1.0);
        assert!(decay_late.samples.last().unwrap().alpha < decay_early.samples.last().unwrap().alpha);
        assert!(decay_late.samples.last().unwrap().radius < decay_early.samples.last().unwrap().radius);
        // Tail advances closer to detonation during decay
        let dist_early = decay_early.samples.first().unwrap().pos.distance(b.path.detonation.pos);
        let dist_late = decay_late.samples.first().unwrap().pos.distance(b.path.detonation.pos);
        assert!(dist_late < dist_early, "tail should shrink into detonation point: {dist_late} < {dist_early}");

        // Past decay window returns None
        assert!(slice_flight_trail(&b, start, det + 0.5, 0.5).is_none());
        assert!(slice_flight_trail(&b, start, det + 1.0, 0.5).is_none());
    }

    #[test]
    fn slice_flight_trail_handles_coarse_paths_and_stationary_rest() {
        use nades_control::scene::{PlayerSample, PlayerTrack};
        // Coarse recorded flight: moves 400 units over 0.5 s, then sits completely still for 0.8 s before popping
        let flight = vec![
            [0.0, 0.0, 0.0, 100.0],
            [0.5, 400.0, 0.0, 100.0],
            [1.3, 400.0, 0.0, 100.0],
        ];
        let track = PlayerTrack {
            name: None,
            side: Some(Side::Ct),
            flight,
            held: Vec::new(),
            gloves: None,
            viewmodel: None,
            samples: vec![PlayerSample { t: 0.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, inputs: Vec::new() }],
        };
        let throw = SceneThrow { player: Some(track), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) };
        let b = simulate(&throw, None, DVec3::Z);
        let rel = b.releases_at(0.0);

        // Coarse 0.5 s moving span gets subdivided into smooth interior samples
        let moving = slice_flight_trail(&b, 0.0, rel + 0.5, 0.5).expect("subdivided coarse flight");
        assert!(moving.samples.len() >= 15, "coarse segment should subdivide: {}", moving.samples.len());
        assert_eq!(moving.is_ct, Some(true));

        // While resting for > trail_seconds (at rel + 1.2, window [0.7, 1.2] is completely stationary), returns None
        assert!(slice_flight_trail(&b, 0.0, rel + 1.2, 0.5).is_none());
    }
}

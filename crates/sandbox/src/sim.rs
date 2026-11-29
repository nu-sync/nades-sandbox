//! The simulator: a scene's throw through nades-physics (its release, its flight with the bounces, where and when it
//! goes off) and nades-effects (the smoke's grid, filled by the scene's `fill_cloud`; the fire's flames, drawn by the
//! scene's `build_fire`), made into a stage the renderer draws. A throw is simulated once per spot, angles and
//! technique; its start time only places it on the scene's clock.
//!
//! What a frame of the scene draws is put together here too ([`show`]), for the window, `--render` and videos alike:
//! every throw at its own time (seconds after its detonation), the arcs, the smokes and the strongest light.

use std::sync::Arc;
use std::time::Instant;

use glam::DVec3;
use nades_control::scene::{Click, Grenade, Movement, SceneThrow};
use nades_render::Gpu;
use nades_render::map::{FrameEffects, Map, PointLight};
use nades_render::smoke::SmokeFrame;
use nades_render::throw::Arc as ArcMesh;
use nades_scene::camera::{ShotCamera, View as CsView, angles_to, vertical_fov};
use nades_scene::collider::Collider;

use crate::collider::Colliders;
use nades_scene::smoke::{fill_cloud, smoke_volume, voxel_light};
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

/// What a throw's simulation depends on: everything but its start and label.
pub fn key(t: &SceneThrow) -> String {
    let t = SceneThrow { start: 0.0, label: None, ..t.clone() };
    format!("{:?}", (t.grenade, t.feet.map(f64::to_bits), t.pitch.to_bits(), t.yaw.to_bits(), t.crouch, t.movement, t.click, t.speed.map(f64::to_bits)))
}

/// The thrower's eye as they set up the throw: their feet, 64 up standing, 46 crouched.
pub fn thrower_eye(t: &SceneThrow) -> CsView {
    let eye = nades_physics::eye(&physics_throw(t));
    CsView { eye, pitch: t.pitch, yaw: t.yaw, fov: vertical_fov() }
}

/// The flight alone, for the throw tool's preview arc: where it flies and where it goes off.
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
    let path = nades_physics::fly(&release, throw.grenade, colliders.map(|c| &c.flight));
    let collider = colliders.map(|c| &c.sight);
    let det = path.detonation;
    let cloud = match (t.grenade, collider) {
        (Grenade::Smoke, Some(c)) => fill_cloud(&nades_effects::smoke_grid(det.pos, c), det.pos),
        _ => None,
    };
    let flames = match (t.grenade, collider) {
        (Grenade::Molotov, Some(c)) => nades_effects::fire_flames_of(nades_scene::fire::FireKind::Molotov, det.pos, c),
        (Grenade::Incendiary, Some(c)) => nades_effects::fire_flames_of(nades_scene::fire::FireKind::Incendiary, det.pos, c),
        _ => Vec::new(),
    };
    let stage = build_stage(Simulated { grenade: drawn(t.grenade), thrower: thrower_eye(t), flight: path.points.clone(), release: release.t, detonation: (det.t, det.pos), cloud, flames });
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

    /// `view` of `b` at its local time, `orbit` once it moves.
    pub fn camera(view: ViewName, b: &Built, local: f64, orbit: Option<&Orbit>, collider: Option<&Collider>) -> Option<CsView> {
        match view {
            ViewName::Free => None,
            ViewName::Thrower => Some(b.stage.thrower),
            ViewName::Follow => Some(follow(b, local, collider)),
            ViewName::Orbit => Some(orbit.map_or_else(|| result(b), Orbit::view)),
        }
    }

    /// The orbit around what `b` left, opening on its result shot.
    pub fn orbit(b: &Built) -> Orbit {
        Orbit::new(b.stage.focus, result(b))
    }
}

/// A throw on the scene's clock: what it built and when it starts.
pub type Placed = (Arc<Built>, f64);

#[derive(Default)]
pub struct FrameOptions {
    pub accumulated: u32,
    pub lineup_flash: Option<usize>,
}

fn flash_marker_time(local: f64) -> f64 {
    if local <= 0.1 { local } else { 0.1 + 0.015 * ((local - 0.1) * 4.0).sin() }
}

/// What `throws` show at `t` on the scene's clock, readied on `map` for a frame from `eye` into targets of `size`:
/// each grenade in flight, its burst, its fire, its smoke, and the strongest light on the map.
pub fn show(gpu: &Gpu, map: &mut Map, throws: &[Placed], t: f64, eye: &nades_render::View, size: (u32, u32), options: FrameOptions) -> FrameEffects {
    let accumulated = options.accumulated;
    let moment: Vec<(&Stage, f64)> = throws.iter().map(|(b, start)| (&b.stage, b.local(*start, t))).collect();
    let marker_moment: Vec<(&Stage, f64)> = moment.iter().enumerate().map(|(i, (stage, local))| {
        let marker_time = if options.lineup_flash == Some(i) && stage.burst.is_some_and(|b| b.flash) { flash_marker_time(*local) } else { *local };
        (*stage, marker_time)
    }).collect();
    map.throw.set_moment(&gpu.device, &gpu.queue, &marker_moment, eye, size);
    let clouds: Vec<(u64, &nades_scene::smoke::Cloud, &[u8], Option<SmokeFrame>)> = throws
        .iter()
        .filter_map(|(b, start)| {
            let (cloud, volume) = (b.stage.cloud.as_ref()?, b.volume.as_deref()?);
            let local = b.local(*start, t);
            let frame = (local > 0.0 && local < b.stage.duration).then(|| SmokeFrame { seconds: local as f32, fade: cloud.fade_at(local) as f32, accumulated });
            Some((b.id, cloud, volume, frame))
        })
        .collect();
    map.composite.set_clouds(&gpu.device, &gpu.queue, &clouds);
    let light = moment
        .iter()
        .filter_map(|(stage, local)| stage.light_at(*local))
        .max_by(|a, b| a.intensity.total_cmp(&b.intensity))
        .map(|l| PointLight { at: glam::Vec3::new(l.at.x as f32, l.at.y as f32, l.at.z as f32), color: l.color.map(|c| c as f32), intensity: l.intensity as f32, distance: l.distance as f32, decay: l.decay as f32 });
    FrameEffects { light, accumulated }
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
pub fn end(throws: &[Placed]) -> f64 {
    throws.iter().map(|(b, start)| b.ends_at(*start)).fold(1.0, f64::max)
}

/// The point on the map under the cursor: a ray from `camera` through `(x, y)` of a view `size` points across (0..1
/// each way from its top left), to the first surface the collider has.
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
}

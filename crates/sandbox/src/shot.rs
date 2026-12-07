//! A scripted camera for a video (S34): moves played one after another from the clip's start while the scene's clock
//! runs with them. A follow trails a grenade until it goes off; an orbit circles what a throw left, horizontally, at a
//! radius and height, starting on the bearing the camera already has and easing in from it; the thrower's eye and a
//! fixed camera hold for their seconds.

use glam::DVec3;
use nades_control::scene::ScenePlayer;
use nades_control::video::ShotMove;
use nades_scene::camera::{View as CsView, angles_to, forward, vertical_fov};
use nades_scene::collider::Collider;

use crate::sim::{self, Placed};

/// How long an orbit takes to ease in from the camera before it.
const EASE: f64 = 1.0;

/// One laid-out segment on the clip's timeline: output video range, starting scene clock, scene-clock speed, move, and
/// any precomputed orbit ring.
struct Segment {
    video_from: f64,
    video_to: f64,
    scene_from: f64,
    time_scale: f64,
    shot_move: ShotMove,
    ring: Option<Ring>,
}

/// The moves laid out on the clip's time: each with its output video range, starting scene clock, `time_scale`, and
/// any lineup move's sequence.
pub struct Shot {
    segments: Vec<Segment>,
    sequences: Vec<Option<crate::lineup::Sequence>>,
    /// Resolved player indices in `scene.players` for `Spectate` moves.
    spectated: Vec<Option<usize>>,
    /// Whether scoped POV cameras zoom FOV (enabled by default in POV, disabled by `pov_scope_overlay: false`).
    pov_scope_overlay: bool,
    /// Fallback initial camera when a shot opens with a bare `Freeze` move.
    first_freeze_camera: Option<CsView>,
    /// The camera each move began from, once it has.
    began: Vec<Option<CsView>>,
    last: Option<CsView>,
}

impl Shot {
    /// Lays `moves` out for a clip starting at `clip_start` on the scene's clock: a follow lasts until its throw goes off
    /// (and its `after_seconds`), at least a tenth of a second; per-move `time_scale` (`0.0` freeze or `0.1`–`4.0`)
    /// scales how fast the scene clock advances relative to output video time.
    pub fn new(moves: &[ShotMove], placed: &[Placed], players: &[ScenePlayer], clip_start: f64, collider: Option<&Collider>) -> Self {
        // a shot that opens through a player's eye opens where their track does
        let clip_start = match moves.first() {
            Some(ShotMove::Player { throw, .. }) => placed[*throw].0.tracked(placed[*throw].1).map_or(clip_start, |(from, _)| from.max(clip_start)),
            Some(ShotMove::Spectate { player, .. }) => nades_control::scene::resolve_player_in(players, player)
                .ok()
                .and_then(|idx| players[idx].span())
                .map_or(clip_start, |(from, _)| from.max(clip_start)),
            _ => clip_start,
        };
        let mut video_at = 0.0;
        let mut scene_at = clip_start;
        let mut last_ring: Option<Ring> = None;
        let mut segments = Vec::new();
        let mut sequences = Vec::new();
        let mut spectated = Vec::new();
        let mut first_freeze_camera = None;
        for (i, m) in moves.iter().enumerate() {
            let scale = m.time_scale();
            let sequence = match m {
                ShotMove::Lineup { throw, seconds, after_player } => {
                    let (b, start) = &placed[*throw];
                    let entry = after_player.then(|| b.throw.player.as_ref()).flatten().map(|track| {
                        // the player's eye from the aim to the release, a pose every 1/120 s
                        let lead = aim_lead(track);
                        let n = (lead * 120.0).ceil() as usize;
                        (0..=n).filter_map(|i| track.at(if n == 0 { 0.0 } else { -lead + lead * i as f64 / n as f64 })).map(|p| sim::views::eye(&p)).collect::<Vec<_>>()
                    });
                    let entry = entry.filter(|eyes| !eyes.is_empty()).map(|eyes| crate::lineup::Entry { seconds: b.throw.player.as_ref().map_or(0.0, aim_lead), eyes });
                    Some(crate::lineup::Sequence::new(b, *start, collider, *seconds, entry))
                }
                _ => None,
            };
            let ring = match m {
                ShotMove::Orbit { throw, radius, height, start_degrees, .. } => {
                    let b = &placed[*throw].0;
                    Some(Ring {
                        focus: b.stage.focus,
                        radius: *radius,
                        height: *height,
                        nearest: b.reach() + 60.0,
                        start_degrees: *start_degrees,
                        fov: vertical_fov(),
                        tactical: false,
                    })
                }
                ShotMove::OrbitPoint { focus, radius, height, start_degrees, fov, .. } => Some(Ring {
                    focus: DVec3::from_array(*focus),
                    radius: *radius,
                    height: *height,
                    nearest: (radius * 0.35).clamp(48.0, 180.0),
                    start_degrees: *start_degrees,
                    fov: fov.unwrap_or_else(vertical_fov),
                    tactical: true,
                }),
                ShotMove::Overview { throws, include_players, degrees, start_degrees, height, radius, fov, .. } => {
                    Some(plan_overview(throws, *include_players, *degrees, *start_degrees, *height, *radius, *fov, placed, players, scene_at, collider))
                }
                ShotMove::Freeze { camera, focus, throw, degrees, radius, height, start_degrees, fov, .. } => {
                    if camera.is_some() {
                        None
                    } else if let Some(focus) = focus {
                        let r = radius.unwrap_or(550.0);
                        let h = height.unwrap_or(260.0);
                        Some(Ring {
                            focus: DVec3::from_array(*focus),
                            radius: r,
                            height: h,
                            nearest: (r * 0.35).clamp(48.0, 180.0),
                            start_degrees: *start_degrees,
                            fov: fov.unwrap_or_else(vertical_fov),
                            tactical: true,
                        })
                    } else if let Some(throw) = throw {
                        let b = &placed[*throw].0;
                        let r = radius.unwrap_or(350.0);
                        let h = height.unwrap_or(120.0);
                        Some(Ring {
                            focus: b.stage.focus,
                            radius: r,
                            height: h,
                            nearest: b.reach() + 60.0,
                            start_degrees: *start_degrees,
                            fov: fov.unwrap_or_else(vertical_fov),
                            tactical: false,
                        })
                    } else if degrees.is_some() || radius.is_some() || height.is_some() || start_degrees.is_some() || fov.is_some() {
                        if let Some(mut prev) = last_ring {
                            if let Some(r) = radius {
                                prev.radius = *r;
                            }
                            if let Some(h) = height {
                                prev.height = *h;
                            }
                            if let Some(f) = fov {
                                prev.fov = *f;
                            }
                            prev.start_degrees = *start_degrees;
                            Some(prev)
                        } else {
                            let r = plan_overview(&[], true, degrees.unwrap_or(0.0), *start_degrees, *height, *radius, *fov, placed, players, scene_at, collider);
                            Some(r)
                        }
                    } else {
                        if i == 0 {
                            first_freeze_camera = Some(frame_active_camera(placed, players, scene_at, collider));
                        }
                        None
                    }
                }
                _ => None,
            };
            let spectate_idx = match m {
                ShotMove::Spectate { player, .. } => nades_control::scene::resolve_player_in(players, player).ok(),
                _ => None,
            };
            if ring.is_some() {
                last_ring = ring;
            } else if !matches!(m, ShotMove::Freeze { .. }) {
                last_ring = None;
            }
            let (video_seconds, next_scene_at) = match m {
                ShotMove::Lineup { .. } => {
                    let s = sequence.as_ref().map_or(1.0, crate::lineup::Sequence::seconds);
                    let end_t = sequence.as_ref().map_or(scene_at + s, |seq| seq.scene_time(s));
                    (s, end_t)
                }
                ShotMove::Follow { throw, after_seconds, .. } => {
                    let (b, start) = &placed[*throw];
                    let s = ((b.detonates_at(*start) + after_seconds - scene_at) / scale).max(0.1);
                    (s, scene_at + s * scale)
                }
                ShotMove::Player { throw, until_aim, .. } => {
                    let (b, start) = &placed[*throw];
                    let end = if *until_aim { b.releases_at(*start) - b.throw.player.as_ref().map_or(0.0, aim_lead) } else { b.tracked(*start).map_or(0.0, |(_, to)| to) };
                    let s = ((end - scene_at) / scale).max(0.1);
                    (s, scene_at + s * scale)
                }
                ShotMove::Spectate { seconds: Some(s), .. } => (*s, scene_at + *s * scale),
                ShotMove::Spectate { seconds: None, .. } => {
                    let end = spectate_idx.and_then(|idx| players[idx].span()).map_or(scene_at + 1.0, |(_, to)| to);
                    let s = ((end - scene_at) / scale).max(0.1);
                    (s, scene_at + s * scale)
                }
                other => {
                    let s = other.seconds().unwrap_or(1.0);
                    (s, scene_at + s * scale)
                }
            };
            segments.push(Segment {
                video_from: video_at,
                video_to: video_at + video_seconds,
                scene_from: scene_at,
                time_scale: scale,
                shot_move: m.clone(),
                ring,
            });
            sequences.push(sequence);
            spectated.push(spectate_idx);
            video_at += video_seconds;
            scene_at = next_scene_at;
        }
        Self { began: vec![None; segments.len()], segments, sequences, spectated, pov_scope_overlay: true, first_freeze_camera, last: None }
    }

    /// Configures whether first-person POV moves (`Spectate`, `Player`) apply zoomed FOV while scoped.
    pub fn with_pov_scope_overlay(mut self, enabled: bool) -> Self {
        self.pov_scope_overlay = enabled;
        self
    }

    /// Its lineup moves' frames checked against what the map draws, in the clip's seconds.
    pub fn audit(&self, sight: &Collider, fps: f64) -> crate::lineup::Audit {
        let mut all = crate::lineup::Audit::default();
        for (seg, s) in self.segments.iter().zip(&self.sequences) {
            if let Some(s) = s {
                let a = s.audit(sight, fps);
                all.frames += a.frames;
                all.clipped.extend(a.clipped.iter().map(|v| seg.video_from + v));
                all.hidden.extend(a.hidden.iter().map(|v| seg.video_from + v));
            }
        }
        all
    }

    /// The move playing at `elapsed`, and how far into it.
    fn playing(&self, elapsed: f64) -> (usize, f64) {
        let k = self.segments.iter().position(|seg| elapsed < seg.video_to).unwrap_or(self.segments.len() - 1);
        (k, elapsed - self.segments[k].video_from)
    }

    /// The scene's clock at `elapsed`: respects per-move `time_scale`, freeze holds, and lineup holds.
    pub fn scene_time(&self, elapsed: f64) -> f64 {
        let (k, u) = self.playing(elapsed);
        if let Some(s) = &self.sequences[k] {
            return s.scene_time(u);
        }
        let seg = &self.segments[k];
        let u_clamped = u.clamp(0.0, seg.video_to - seg.video_from);
        seg.scene_from + u_clamped * seg.time_scale
    }

    /// The throw whose flash marker is held for a lineup's result, never for other shot moves.
    pub fn lineup_throw(&self, elapsed: f64) -> Option<usize> {
        let (k, _) = self.playing(elapsed);
        match self.segments[k].shot_move {
            ShotMove::Lineup { throw, .. } => Some(throw),
            _ => None,
        }
    }

    /// The throw whose tracked player the camera looks through at `elapsed`: in a player move, and in a lineup move
    /// that came from one while the player jumps or runs up to the release.
    pub fn player(&self, elapsed: f64) -> Option<usize> {
        let (k, u) = self.playing(elapsed);
        match self.segments[k].shot_move {
            ShotMove::Player { throw, .. } => Some(throw),
            ShotMove::Lineup { throw, .. } if self.sequences[k].as_ref().is_some_and(|s| s.through_eye(u)) => Some(throw),
            _ => None,
        }
    }

    /// The index in `scene.players` being spectated from first person at `elapsed`, if any.
    pub fn spectate(&self, elapsed: f64) -> Option<usize> {
        let (k, _) = self.playing(elapsed);
        self.spectated[k]
    }

    /// Active first-person POV target at `elapsed` (either a throw's player track or a spectated world player).
    pub fn pov(&self, elapsed: f64) -> Option<sim::PovTarget> {
        if let Some(k) = self.player(elapsed) {
            Some(sim::PovTarget::Throw(k))
        } else {
            self.spectate(elapsed).map(sim::PovTarget::Spectate)
        }
    }

    /// Whether the crosshair shows at `elapsed`: in a lineup move, until its grenade leaves the hand.
    pub fn crosshair(&self, elapsed: f64) -> bool {
        let (k, u) = self.playing(elapsed);
        self.sequences[k].as_ref().is_some_and(|s| s.crosshair(u))
    }

    /// Seconds into the clip of a lineup move's moment (the first lineup move's).
    pub fn moment(&self, m: nades_control::video::Moment) -> Option<f64> {
        self.segments.iter().zip(&self.sequences).find_map(|(seg, s)| s.as_ref().map(|s| seg.video_from + s.moment(m)))
    }

    /// Seconds from the clip's start before which no camera depends on the collider the shot was planned against: a
    /// first lineup move's aim, up to its release; else none. Nor do the shot's length, its moments, its scene clock and
    /// its crosshair, ever.
    pub fn sight_free_until(&self) -> f64 {
        match (self.segments.first(), self.sequences.first()) {
            (Some(Segment { video_from, shot_move: ShotMove::Lineup { .. }, .. }), Some(Some(s))) => video_from + s.release(),
            _ => 0.0,
        }
    }

    /// Seconds from the clip's start to the shot's end (output video duration).
    pub fn seconds(&self) -> f64 {
        self.segments.last().map_or(0.0, |seg| seg.video_to)
    }

    /// The camera at `elapsed` seconds into the clip; frames are asked for in order.
    pub fn camera(&mut self, elapsed: f64, placed: &[Placed], players: &[ScenePlayer], collider: Option<&Collider>) -> CsView {
        let t = self.scene_time(elapsed);
        let (k, u) = self.playing(elapsed);
        let m = self.segments[k].shot_move.clone();
        let seg_ring = self.segments[k].ring;
        let spectate_idx = self.spectated[k];
        let first_freeze = self.first_freeze_camera;
        let began = *self.began[k].get_or_insert_with(|| self.last.unwrap_or_else(|| first_camera(&m, seg_ring, spectate_idx, first_freeze, placed, players, t, collider, self.pov_scope_overlay)));
        let smooth_orbit = |ring: Ring, seconds: f64, degrees: f64, last: Option<CsView>| -> CsView {
            let target = ring.at(began, degrees * (u / seconds).clamp(0.0, 1.0), u, collider);
            // a camera that had to rise over a wall settles there over a few frames rather than jumping
            // (unless the way there passes a wall: then it goes straight to the clear spot)
            match last.filter(|_| u > EASE) {
                Some(last) => {
                    let eye = last.eye.lerp(target.eye, 0.25);
                    let clear = collider.is_none_or(|c| if ring.tactical { seen_from_tactical(c, eye, ring.focus, eye.z - ring.focus.z) } else { seen_from(c, eye, ring.focus) });
                    if clear {
                        let (pitch, yaw) = angles_to(eye, ring.focus);
                        CsView { eye, pitch, yaw, fov: target.fov }
                    } else {
                        target
                    }
                }
                None => target,
            }
        };
        let camera = match m {
            ShotMove::Lineup { .. } => self.sequences[k].as_ref().expect("a lineup move's sequence").camera(u),
            ShotMove::Follow { throw, .. } => {
                let (b, start) = &placed[throw];
                sim::views::follow(b, b.local(*start, t), collider)
            }
            ShotMove::Orbit { seconds, degrees, .. }
            | ShotMove::OrbitPoint { seconds, degrees, .. }
            | ShotMove::Overview { seconds, degrees, .. } => {
                let ring = seg_ring.expect("orbit ring planned");
                smooth_orbit(ring, seconds, degrees, self.last)
            }
            ShotMove::Thrower { throw, .. } => placed[throw].0.stage.thrower,
            ShotMove::Player { throw, .. } => {
                let (b, start) = &placed[throw];
                let mut cam = b.player_at(*start, t).map_or(b.stage.thrower, |p| sim::views::eye(&p));
                if self.pov_scope_overlay
                    && let Some((_, _, sample)) = sim::pov_world_sample(sim::PovTarget::Throw(throw), placed, players, t)
                {
                    cam.fov = sim::pov_fov(&sample, true);
                }
                cam
            }
            ShotMove::Spectate { .. } => spectate_idx
                .and_then(|idx| sim::views::spectate_with_scope(players, idx, t, self.pov_scope_overlay))
                .unwrap_or(CsView { eye: DVec3::Z * 64.0, pitch: 0.0, yaw: 0.0, fov: vertical_fov() }),
            ShotMove::Hold { camera, .. } => pose_to_view(&camera),
            ShotMove::Freeze { camera, seconds, degrees, .. } => {
                if let Some(cam) = camera {
                    pose_to_view(&cam)
                } else if let Some(ring) = seg_ring {
                    smooth_orbit(ring, seconds, degrees.unwrap_or(0.0), self.last)
                } else {
                    began
                }
            }
        };
        self.last = Some(camera);
        camera
    }
}

/// Auto-frames active throws at `t` (or all throws if none are active) plus alive players in `players` from an
/// unobstructed elevated tactical vantage.
pub fn frame_active_camera(placed: &[Placed], players: &[ScenePlayer], t: f64, collider: Option<&Collider>) -> CsView {
    let active_throws: Vec<usize> = placed
        .iter()
        .enumerate()
        .filter_map(|(k, (b, start))| {
            let local = b.local(*start, t);
            (t >= b.releases_at(*start) && local <= b.stage.duration).then_some(k)
        })
        .collect();
    let ring = plan_overview(&active_throws, true, 0.0, None, None, None, None, placed, players, t, collider);
    ring.initial(collider)
}

/// How long before the grenade leaves the hand the player lined the throw up: seconds back to the last sample, in
/// the 1.5 s before the release, at which they stood still (under 15 units a second, not in a jump). Nothing for a
/// throw let go standing, or one thrown on the move with no still moment before it.
pub fn aim_lead(track: &nades_control::scene::PlayerTrack) -> f64 {
    const WITHIN: f64 = 1.5;
    const STILL: f64 = 15.0;
    let before: Vec<&nades_control::scene::PlayerSample> = track.samples.iter().filter(|s| s.t <= 0.0 && s.t >= -WITHIN).collect();
    let still = |k: usize| {
        let (a, b) = (before[k - 1], before[k]);
        let moved = DVec3::from_array(b.feet).distance(DVec3::from_array(a.feet));
        moved / (b.t - a.t).max(1e-6) < STILL && !b.inputs.contains(&nades_control::scene::Input::Jump)
    };
    (1..before.len()).rev().find(|&k| still(k)).map_or(0.0, |k| -before[k].t)
}

fn pose_to_view(camera: &nades_control::CameraPose) -> CsView {
    let eye = DVec3::new(camera.position[0].into(), camera.position[1].into(), f64::from(camera.position[2]) + f64::from(camera.eye_height_units));
    CsView { eye, pitch: camera.pitch_degrees.into(), yaw: camera.yaw_degrees.into(), fov: camera.vertical_fov_degrees.into() }
}

/// Where a shot that opens on `m` starts from: an orbit's own start, else its throw's thrower.
#[allow(clippy::too_many_arguments)]
fn first_camera(
    m: &ShotMove,
    ring: Option<Ring>,
    spectate_idx: Option<usize>,
    first_freeze: Option<CsView>,
    placed: &[Placed],
    players: &[ScenePlayer],
    t: f64,
    collider: Option<&Collider>,
    pov_scope_overlay: bool,
) -> CsView {
    match m {
        ShotMove::Hold { camera, .. } => pose_to_view(camera),
        ShotMove::Freeze { camera: Some(camera), .. } => pose_to_view(camera),
        ShotMove::Freeze { .. } => ring.map(|r| r.initial(collider)).or(first_freeze).unwrap_or(CsView { eye: DVec3::Z * 300.0, pitch: 45.0, yaw: 0.0, fov: vertical_fov() }),
        ShotMove::OrbitPoint { .. } | ShotMove::Overview { .. } => ring.map_or(CsView { eye: DVec3::Z * 300.0, pitch: 45.0, yaw: 0.0, fov: vertical_fov() }, |r| r.initial(collider)),
        ShotMove::Spectate { .. } => spectate_idx
            .and_then(|idx| sim::views::spectate_with_scope(players, idx, t, pov_scope_overlay))
            .unwrap_or(CsView { eye: DVec3::Z * 64.0, pitch: 0.0, yaw: 0.0, fov: vertical_fov() }),
        other => placed.get(other.throw().unwrap_or(0)).map_or(CsView { eye: DVec3::Z * 64.0, pitch: 0.0, yaw: 0.0, fov: vertical_fov() }, |(b, _)| b.stage.thrower),
    }
}

/// Plans an unobstructed elevated tactical orbit around `throws` (or all `placed` throws when empty) plus alive
/// `players` at `t` (when `include_players` is true).
#[allow(clippy::too_many_arguments)]
fn plan_overview(
    throws: &[usize],
    include_players: bool,
    degrees: f64,
    start_degrees: Option<f64>,
    height: Option<f64>,
    radius: Option<f64>,
    fov: Option<f64>,
    placed: &[Placed],
    players: &[ScenePlayer],
    t: f64,
    collider: Option<&Collider>,
) -> Ring {
    let mut points: Vec<DVec3> = Vec::new();
    let mut min_reach = 0.0_f64;
    if !throws.is_empty() {
        for &k in throws {
            if let Some((b, _)) = placed.get(k) {
                points.push(b.stage.focus);
                min_reach = min_reach.max(b.reach());
            }
        }
    } else {
        for (b, _) in placed {
            points.push(b.stage.focus);
            min_reach = min_reach.max(b.reach());
        }
    }
    if include_players {
        for p in players {
            if let Some(s) = p.at(t)
                && s.alive
            {
                points.push(DVec3::from_array(s.feet) + DVec3::Z * (s.eye * 0.5));
            }
        }
    }
    if points.is_empty() {
        for p in players {
            if let Some(s) = p.at(t) {
                points.push(DVec3::from_array(s.feet) + DVec3::Z * 32.0);
            }
        }
    }
    let focus = if points.is_empty() { DVec3::ZERO } else { points.iter().copied().sum::<DVec3>() / points.len() as f64 };
    let max_horiz = points.iter().map(|p| (p.x - focus.x).hypot(p.y - focus.y)).fold(0.0_f64, f64::max);
    let base_r = radius.unwrap_or_else(|| (max_horiz * 1.45 + min_reach.max(120.0) + 120.0).clamp(380.0, 1400.0));
    let base_h = height.unwrap_or_else(|| (base_r * 0.52).clamp(200.0, 750.0));

    let (chosen_bearing, chosen_r, chosen_h) = if let Some(c) = collider {
        let bearings: Vec<f64> = match start_degrees {
            Some(deg) => vec![deg],
            None => (0..24).map(|k| f64::from(k) * 15.0).collect(),
        };
        let vantages: Vec<(f64, f64, f64)> = match (radius, height) {
            (Some(_), Some(_)) => vec![(base_r, base_h, 0.3)],
            (None, Some(_)) => vec![(base_r, base_h, 0.3), ((base_r * 0.8).max(200.0), base_h, 0.0)],
            _ => vec![
                (base_r, base_h, 0.3),
                (base_r, (base_h * 0.65).max(120.0), 0.15),
                ((base_r * 0.8).max(240.0), (base_h * 0.45).max(96.0), 0.05),
                (base_r, (base_h + 160.0).min(1200.0), 0.1),
            ],
        };
        let sampled_pts: Vec<DVec3> = if points.len() <= 12 {
            points.clone()
        } else {
            let step = points.len() / 12;
            points.iter().step_by(step.max(1)).take(12).copied().collect()
        };
        let mut best = (f64::NEG_INFINITY, bearings[0], base_r, base_h);
        for &(r, h, bonus) in &vantages {
            for &deg in &bearings {
                let mut score = bonus;
                for &frac in &[0.0, 0.25, 0.5, 0.75, 1.0] {
                    let a = (deg + degrees * frac).to_radians();
                    let eye = focus + DVec3::new(a.cos() * r, a.sin() * r, h);
                    if seen_from_tactical(c, eye, focus, h) {
                        score += 2.0;
                    } else if seen_from_room(c, eye, focus) {
                        score += 1.0;
                    }
                    if (frac == 0.0 || frac == 0.5) && !sampled_pts.is_empty() {
                        let visible = sampled_pts.iter().filter(|&&pt| c.clear_between(eye, pt)).count();
                        score += (visible as f64 / sampled_pts.len() as f64) * 1.5;
                    }
                }
                if score > best.0 {
                    best = (score, deg, r, h);
                }
            }
        }
        (best.1, best.2, best.3)
    } else {
        (start_degrees.unwrap_or(45.0), base_r, base_h)
    };

    Ring {
        focus,
        radius: chosen_r,
        height: chosen_h,
        nearest: (min_reach + 60.0).min(chosen_r * 0.5).max(80.0),
        start_degrees: Some(chosen_bearing),
        fov: fov.unwrap_or_else(vertical_fov),
        tactical: true,
    }
}

/// An orbit's circle: around `focus`, `radius` out and `height` up, never nearer than `nearest` (what the throw left
/// reaches that far).
#[derive(Clone, Copy)]
struct Ring {
    focus: DVec3,
    radius: f64,
    height: f64,
    nearest: f64,
    start_degrees: Option<f64>,
    fov: f64,
    tactical: bool,
}

impl Ring {
    /// Initial camera on the ring at `turned = 0`, keeping clear of `collider`.
    fn initial(&self, collider: Option<&Collider>) -> CsView {
        let bearing = self.start_degrees.unwrap_or(45.0);
        let eye = self.resolve_eye(bearing, collider);
        let (pitch, yaw) = angles_to(eye, self.focus);
        CsView { eye, pitch, yaw, fov: self.fov }
    }

    fn resolve_eye(&self, bearing_deg: f64, collider: Option<&Collider>) -> DVec3 {
        let focus = self.focus;
        let a = bearing_deg.to_radians();
        let radius = self.radius.max(self.nearest);
        let round = DVec3::new(a.cos() * radius, a.sin() * radius, 0.0);
        let eye = focus + round + DVec3::Z * self.height;
        let Some(c) = collider else { return eye };
        if self.tactical {
            let scales = [1.0, 0.85, 0.7, 0.55].into_iter().map(|f| (radius * f).max(self.nearest)).collect::<Vec<_>>();
            let deltas = [0.0, 40.0, -40.0, 80.0, -80.0, 120.0, 160.0, 240.0, 320.0];
            let min_h = if self.height > 24.0 { 24.0 } else { self.height - 80.0 };
            let find = |strict: bool| {
                scales.iter().flat_map(|&r| deltas.iter().map(move |&dh| (r, (self.height + dh).max(min_h)))).find_map(|(r, h)| {
                    let e = focus + round * (r / radius) + DVec3::Z * h;
                    let ok = if strict { seen_from_tactical(c, e, focus, h) } else { seen_from_room(c, e, focus) };
                    ok.then_some(e)
                })
            };
            if let Some(clear) = find(true).or_else(|| find(false)) {
                return clear;
            }
            let out = eye - focus;
            if let Some(d) = c.hit_distance(focus, out.normalize_or_zero(), out.length()) {
                return focus + out.normalize_or_zero() * (d - 24.0).max(self.nearest.min(out.length()));
            }
            return eye;
        }
        // the asked-for circle first, rising over walls; then nearer ones, down to what the throw left
        let scales = [1.0, 0.8, 0.6, 0.45].into_iter().map(|f| (radius * f).max(self.nearest)).collect::<Vec<_>>();
        let candidates = scales.into_iter().flat_map(|r| (0..=12).map(move |k| (r, f64::from(k) * 40.0)));
        match candidates.map(|(r, rise)| focus + round * (r / radius) + DVec3::Z * (self.height + rise)).find(|e| seen_from(c, *e, focus)) {
            Some(clear) => clear,
            None => {
                let out = eye - focus;
                if let Some(d) = c.hit_distance(focus, out.normalize_or_zero(), out.length()) {
                    focus + out.normalize_or_zero() * (d - 16.0).max(self.nearest.min(out.length()))
                } else {
                    eye
                }
            }
        }
    }

    /// The camera `turned` degrees round, the ring having begun from `began`: on `began`'s bearing from the focus (or
    /// `start_degrees`), looking at the focus; easing over its first second from `began`, `u` seconds in (or skipping
    /// the ease when `began` is already aligned with the ring's starting pose so consecutive speed/freeze segments on
    /// the same ring flow without a hitch). Where a wall hides the focus the camera rises over it (up to 480 units
    /// more), else tries nearer circles, else comes in front of the wall, no nearer than `nearest`.
    fn at(&self, began: CsView, turned: f64, u: f64, collider: Option<&Collider>) -> CsView {
        let focus = self.focus;
        let bearing = self.start_degrees.unwrap_or_else(|| {
            let d = began.eye - focus;
            if d.x.hypot(d.y) < 1.0 { began.yaw + 180.0 } else { d.y.atan2(d.x).to_degrees() }
        });
        let start_eye = self.resolve_eye(bearing, collider);
        let already_on_ring = began.eye.distance(start_eye) <= 4.0
            && (began.fov - self.fov).abs() <= 0.1
            && forward(began.pitch, began.yaw).dot((focus - start_eye).normalize_or_zero()) > 0.999;
        let eye = self.resolve_eye(bearing + turned, collider);
        if already_on_ring {
            let (pitch, yaw) = angles_to(eye, focus);
            return CsView { eye, pitch, yaw, fov: self.fov };
        }
        let w = smoothstep((u / EASE).clamp(0.0, 1.0));
        let looked = began.eye + forward(began.pitch, began.yaw) * began.eye.distance(focus).max(1.0);
        let eye = began.eye.lerp(eye, w);
        let (pitch, yaw) = angles_to(eye, looked.lerp(focus, w));
        let fov = began.fov + (self.fov - began.fov) * w;
        CsView { eye, pitch, yaw, fov }
    }
}

/// Whether a camera at `eye` sees `focus` from the open: 24 units of room every way, so no wall fills its near plane,
/// and open sky for 300 units above it, so it is not in a room the players never enter (whose walls the map's physics
/// leaves out) looking through its window.
fn seen_from(c: &Collider, eye: DVec3, focus: DVec3) -> bool {
    const ROOM: f64 = 24.0;
    c.clear_between(eye, focus) && !c.blocked(eye, DVec3::Z, 300.0) && [DVec3::X, DVec3::NEG_X, DVec3::Y, DVec3::NEG_Y, DVec3::NEG_Z].iter().all(|d| !c.blocked(eye, *d, ROOM))
}

/// 6-axis room clearance + clear LOS to `focus` without the 300 u open-sky check (for high tactical cameras or indoor sites).
fn seen_from_room(c: &Collider, eye: DVec3, focus: DVec3) -> bool {
    const ROOM: f64 = 24.0;
    c.clear_between(eye, focus) && [DVec3::X, DVec3::NEG_X, DVec3::Y, DVec3::NEG_Y, DVec3::Z, DVec3::NEG_Z].iter().all(|d| !c.blocked(eye, *d, ROOM))
}

/// Tactical visibility check: skips the 300 u upward open-sky check when `height > 200` so high outdoor cameras near
/// skybox roofs are accepted as long as they have 24 u clearance on all 6 axes and unobstructed LOS to `focus`.
fn seen_from_tactical(c: &Collider, eye: DVec3, focus: DVec3, height: f64) -> bool {
    if height > 200.0 { seen_from_room(c, eye, focus) } else { seen_from(c, eye, focus) }
}

fn smoothstep(x: f64) -> f64 {
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nades_control::scene::{Grenade, SceneThrow};
    use std::sync::Arc;

    fn placed() -> Vec<Placed> {
        vec![(Arc::new(sim::simulate(&SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 0.0), None, DVec3::Z)), 0.5)]
    }

    #[test]
    fn a_player_move_is_the_tracks_eye_until_the_track_ends() {
        use nades_control::scene::{PlayerSample, PlayerTrack};
        let sample = |t: f64, x: f64| PlayerSample { t, feet: [x, 0.0, 0.0], eye: 64.0, pitch: 5.0, yaw: 90.0, inputs: Vec::new() };
        let track = PlayerTrack { name: None, side: None, flight: Vec::new(), held: Vec::new(), gloves: None, viewmodel: None, samples: vec![sample(-2.0, -200.0), sample(0.0, 0.0), sample(4.0, 0.0)] };
        // the throw starts two seconds in, so the track starts with the scene
        let throw = SceneThrow { start: 2.0, player: Some(track), ..SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 90.0) };
        let placed = vec![(Arc::new(sim::simulate(&throw, None, DVec3::Z)), 2.0)];
        let mut shot = Shot::new(&[ShotMove::Player { throw: 0, until_aim: false, time_scale: None }], &placed, &[], 0.0, None);
        assert!((shot.seconds() - 6.0).abs() < 1e-9, "{}", shot.seconds());
        assert_eq!(shot.player(1.0), Some(0));
        let walking = shot.camera(1.0, &placed, &[], None);
        assert!(walking.eye.distance(DVec3::new(-100.0, 0.0, 64.0)) < 1e-9 && walking.yaw == 90.0, "{walking:?}");
    }

    /// A demo's throw as its video plays it: the player's eye up to the release, then the lineup from there on. The
    /// shot opens where the track does though the scene's clock began earlier (another throw's smoke was already
    /// out), the cut keeps the camera and the clock where they were, the clock waits through the close-up, and
    /// nothing of the player is drawn after the cut.
    #[test]
    fn a_player_move_until_the_release_hands_its_eye_and_clock_to_the_lineup() {
        use nades_control::scene::{PlayerSample, PlayerTrack};
        let sample = |t: f64, x: f64| PlayerSample { t, feet: [x, 0.0, 0.0], eye: 60.0, pitch: -12.0, yaw: 90.0, inputs: Vec::new() };
        let flight = (0..=20).map(|i| [f64::from(i) / 10.0, 0.0, f64::from(i) * 30.0, 60.0]).collect();
        // walking up to the release: no still moment, so the aim is the release
        let track = PlayerTrack { name: None, side: None, flight, held: Vec::new(), gloves: None, viewmodel: None, samples: vec![sample(-2.0, -200.0), sample(0.0, 7.0), sample(4.0, 7.0)] };
        assert_eq!(aim_lead(&track), 0.0);
        // thrown 12 s into the scene: the track starts at 10
        let throw = SceneThrow { start: 12.0, player: Some(track), ..SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 90.0) };
        let placed = vec![(Arc::new(sim::simulate(&throw, None, DVec3::Z)), 12.0)];
        let moves = [ShotMove::Player { throw: 0, until_aim: true, time_scale: None }, ShotMove::Lineup { throw: 0, seconds: None, after_player: true }];
        let mut shot = Shot::new(&moves, &placed, &[], 0.0, None);
        assert!((shot.scene_time(0.0) - 10.0).abs() < 1e-9, "{}", shot.scene_time(0.0));
        assert_eq!((shot.player(1.9), shot.player(2.1)), (Some(0), None));
        let before = shot.camera(2.0 - 1e-6, &placed, &[], None);
        let after = shot.camera(2.0, &placed, &[], None);
        // the recorded eye, not the technique's standing one at the throw's feet
        assert!(after.eye.distance(DVec3::new(7.0, 0.0, 60.0)) < 1e-6 && after.pitch == -12.0, "{after:?}");
        assert!(before.eye.distance(after.eye) < 1e-3 && (before.yaw - after.yaw).abs() < 1e-6);
        // the clock waits at the release while the camera closes in on the aim, then runs
        assert!((shot.scene_time(2.0) - 12.0).abs() < 1e-9 && (shot.scene_time(4.0) - 12.0).abs() < 1e-9);
        assert!(shot.camera(4.0, &placed, &[], None).fov < after.fov && shot.crosshair(4.0));
        let end = shot.seconds();
        assert!(shot.scene_time(end) > 14.0 && !shot.crosshair(end - 0.1));
    }

    /// A jump-throw: the player stands, lined up, then jumps and lets go in the air. The close-up is of where they
    /// stood, the clock held there; then their eye again, hands and all, through the jump to the release.
    #[test]
    fn a_jump_throws_close_up_is_before_the_jump() {
        use nades_control::scene::{Input, PlayerSample, PlayerTrack};
        let sample = |t: f64, z: f64, jump: bool| PlayerSample { t, feet: [0.0, 0.0, z], eye: 64.0, pitch: -30.0, yaw: 0.0, inputs: if jump { vec![Input::Jump] } else { Vec::new() } };
        // still until 0.25 s before the release, then rising
        let mut samples: Vec<PlayerSample> = (-64..=-16).map(|i| sample(f64::from(i) / 64.0, 0.0, false)).collect();
        samples.extend((-15..=0).map(|i| sample(f64::from(i) / 64.0, f64::from(i + 16) * 3.0, true)));
        samples.push(sample(3.0, 0.0, false));
        let flight = (0..=20).map(|i| [f64::from(i) / 10.0, f64::from(i) * 30.0, 0.0, 112.0]).collect();
        let track = PlayerTrack { name: None, side: None, flight, held: Vec::new(), gloves: None, viewmodel: None, samples };
        assert!((aim_lead(&track) - 0.25).abs() < 1e-9, "{}", aim_lead(&track));
        let throw = SceneThrow { start: 5.0, player: Some(track), ..SceneThrow::new(Grenade::Molotov, [0.0, 0.0, 0.0], -30.0, 0.0) };
        let placed = vec![(Arc::new(sim::simulate(&throw, None, DVec3::Z)), 5.0)];
        let moves = [ShotMove::Player { throw: 0, until_aim: true, time_scale: None }, ShotMove::Lineup { throw: 0, seconds: None, after_player: true }];
        let mut shot = Shot::new(&moves, &placed, &[], 0.0, None);
        // the track, and so the shot, opens a second before the release; the cut is at the aim
        let cut = 1.0 - 0.25;
        // the close-up: from the ground, the clock held, nothing of the player on the frame
        let close = shot.camera(cut + 2.0, &placed, &[], None);
        assert!((close.eye.z - 64.0).abs() < 1e-9 && close.fov < nades_scene::camera::vertical_fov() && shot.player(cut + 2.0).is_none());
        assert!((shot.scene_time(cut + 2.0) - 4.75).abs() < 1e-9, "{}", shot.scene_time(cut + 2.0));
        // then the jump through their eye until the grenade leaves the hand
        let release = (0..2000).map(|i| cut + f64::from(i) / 100.0).find(|e| (shot.scene_time(*e) - 5.0).abs() < 0.006).expect("the release");
        let jumping = release - 0.1;
        assert_eq!(shot.player(jumping), Some(0));
        let air = shot.camera(jumping, &placed, &[], None);
        assert!(air.eye.z > 64.0 + 20.0 && air.fov == nades_scene::camera::vertical_fov(), "{air:?}");
        assert!(shot.player(release + 0.05).is_none());
    }

    #[test]
    fn only_lineup_moves_hold_their_own_flash_marker() {
        let placed = placed();
        let moves = [ShotMove::Lineup { throw: 0, seconds: None, after_player: false }, ShotMove::Thrower { throw: 0, seconds: 2.0, time_scale: None }];
        let shot = Shot::new(&moves, &placed, &[], 0.0, None);
        assert_eq!(shot.lineup_throw(0.0), Some(0));
        assert_eq!(shot.lineup_throw(shot.seconds() - 1.0), None);
    }

    #[test]
    fn a_follow_lasts_until_the_grenade_goes_off_then_the_orbit_circles_what_it_left() {
        let placed = placed();
        let det = placed[0].0.detonates_at(0.5);
        let moves = [ShotMove::Follow { throw: 0, after_seconds: 0.5, time_scale: None }, ShotMove::Orbit { throw: 0, radius: 300.0, height: 100.0, seconds: 4.0, degrees: 360.0, start_degrees: Some(0.0), time_scale: None }];
        let mut shot = Shot::new(&moves, &placed, &[], 0.0, None);
        assert!((shot.seconds() - (det + 0.5 + 4.0)).abs() < 1e-9);
        let focus = placed[0].0.stage.focus;
        let mut eyes = Vec::new();
        let mut elapsed = 0.0;
        while elapsed < shot.seconds() {
            eyes.push((elapsed, shot.camera(elapsed, &placed, &[], None)));
            elapsed += 1.0 / 30.0;
        }
        // once eased in, the orbit holds its radius and height and looks at the focus, going once round
        let orbiting: Vec<&CsView> = eyes.iter().filter(|(e, _)| *e > det + 0.5 + EASE).map(|(_, c)| c).collect();
        for c in &orbiting {
            let d = c.eye - focus;
            // smoothed from frame to frame, it rides a few units inside the circle
            assert!((d.x.hypot(d.y) - 300.0).abs() < 6.0 && (d.z - 100.0).abs() < 1.0, "{d}");
            assert!(forward(c.pitch, c.yaw).dot((focus - c.eye).normalize()) > 0.9999);
        }
        let bearings: Vec<f64> = orbiting.iter().map(|c| (c.eye.y - focus.y).atan2(c.eye.x - focus.x).to_degrees()).collect();
        let turned: f64 = bearings.windows(2).map(|w| (w[1] - w[0] + 540.0).rem_euclid(360.0) - 180.0).sum();
        assert!(turned > 250.0 && turned < 360.0, "{turned}");
        // the ease starts where the follow left off: no jump between frames
        let jumps = eyes.windows(2).map(|w| w[0].1.eye.distance(w[1].1.eye)).fold(0.0, f64::max);
        assert!(jumps < 60.0, "{jumps}");
    }

    /// A clip's frames are drawn from a shot planned without the sight until the sight's shot is ready, at the latest at
    /// the first lineup's release: up to then every frame, and every one after, comes out as if the shot had been
    /// planned against the sight from the start.
    #[test]
    fn a_shot_planned_against_the_sight_from_the_release_on_frames_the_clip_as_from_the_start() {
        use nades_control::video::Moment;
        // a floor and a wall across the flight, which the chase, the pull and the turn keep clear of
        let quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| [[a, b, c], [a, c, d]];
        let walls = [quad([-4000.0, -4000.0, -80.0], [4000.0, -4000.0, -80.0], [4000.0, 4000.0, -80.0], [-4000.0, 4000.0, -80.0]), quad([260.0, -2000.0, -80.0], [260.0, 2000.0, -80.0], [260.0, 2000.0, 300.0], [260.0, -2000.0, 300.0])];
        let sight = Collider::new(walls.into_iter().flatten().collect());
        let throw = SceneThrow { movement: nades_control::scene::Movement::Jumpthrow, ..SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -10.0, 0.0) };
        let placed = vec![(Arc::new(sim::simulate(&throw, None, DVec3::Z)), 0.5)];
        let moves = [ShotMove::Lineup { throw: 0, seconds: None, after_player: false }, ShotMove::Orbit { throw: 0, radius: 300.0, height: 100.0, seconds: 2.0, degrees: 90.0, start_degrees: None, time_scale: None }];
        let fps = 60.0;
        let plan = |collider: Option<&Collider>| Shot::new(&moves, &placed, &[], 0.0, collider);
        let (free, sighted) = (plan(None), plan(Some(&sight)));
        assert!(free.sight_free_until() > 1.0 && free.sight_free_until() == sighted.sight_free_until());
        assert_eq!(free.seconds(), sighted.seconds());
        for m in [Moment::Spot, Moment::Aim, Moment::AimPoint, Moment::Flight, Moment::Detonation, Moment::Bloom, Moment::Result] {
            assert_eq!(free.moment(m), sighted.moment(m));
        }
        let frames = (sighted.seconds() * fps).ceil() as usize;
        let cameras = |swap: usize| {
            let (mut shot, mut swapped) = (plan(None), false);
            (0..frames)
                .map(|i| {
                    if i == swap && !swapped {
                        (shot, swapped) = (plan(Some(&sight)), true);
                    }
                    let elapsed = i as f64 / fps;
                    (shot.camera(elapsed, &placed, &[], Some(&sight)), shot.scene_time(elapsed), shot.crosshair(elapsed), shot.lineup_throw(elapsed))
                })
                .collect::<Vec<_>>()
        };
        let reference = cameras(0);
        let release = (free.sight_free_until() * fps).ceil() as usize;
        for swap in [1, release / 2, release] {
            assert_eq!(cameras(swap), reference, "swapped at frame {swap}");
        }
        // the sight matters after the release: planned without it the chase or the turn would go elsewhere
        assert_ne!(cameras(frames), reference);
    }

    #[test]
    fn orbit_point_and_overview_work_on_throwless_player_scenes_and_respect_fov() {
        use nades_control::scene::{PlayerUtility, Side, WorldPlayerSample};
        let players = vec![
            ScenePlayer {
                name: "donk".into(),
                side: Side::T,
                samples: vec![WorldPlayerSample {
                    t: 0.0,
                    feet: [200.0, 0.0, 0.0],
                    eye: 64.0,
                    pitch: 0.0,
                    yaw: 0.0,
                    alive: true,
                    health: 100,
                    flashed: 0.0,
                    weapon: None,
                    primary_weapon: None,
                    utility: PlayerUtility::default(),
                    scoped: false,
                    fov: None,
                }],
            },
            ScenePlayer {
                name: "huNter-".into(),
                side: Side::Ct,
                samples: vec![WorldPlayerSample {
                    t: 0.0,
                    feet: [-200.0, 100.0, 0.0],
                    eye: 64.0,
                    pitch: 0.0,
                    yaw: 180.0,
                    alive: true,
                    health: 100,
                    flashed: 0.0,
                    weapon: None,
                    primary_weapon: None,
                    utility: PlayerUtility::default(),
                    scoped: false,
                    fov: None,
                }],
            },
        ];
        let moves = [
            ShotMove::OrbitPoint { focus: [100.0, -50.0, 40.0], radius: 500.0, height: 260.0, seconds: 4.0, degrees: 90.0, start_degrees: Some(0.0), fov: Some(82.0), time_scale: None },
            ShotMove::Overview { throws: Vec::new(), include_players: true, seconds: 4.0, degrees: 60.0, start_degrees: None, height: None, radius: None, fov: Some(66.0), time_scale: None },
        ];
        let mut shot = Shot::new(&moves, &[], &players, 0.0, None);
        assert!((shot.seconds() - 8.0).abs() < 1e-9);
        let c0 = shot.camera(0.0, &[], &players, None);
        assert!((c0.fov - 82.0).abs() < 1e-6);
        assert!((c0.eye - DVec3::new(600.0, -50.0, 300.0)).length() < 1e-3, "{c0:?}");
        let c_mid = shot.camera(6.0, &[], &players, None);
        assert!((c_mid.fov - 66.0).abs() < 1e-6, "overview must honor custom fov: {}", c_mid.fov);
        // Looking roughly toward the players' centroid (0, 50, 32)
        let focus = DVec3::new(0.0, 50.0, 32.0);
        assert!(forward(c_mid.pitch, c_mid.yaw).dot((focus - c_mid.eye).normalize()) > 0.99);
        let auto = frame_active_camera(&[], &players, 0.0, None);
        assert!(forward(auto.pitch, auto.yaw).dot((focus - auto.eye).normalize()) > 0.99);
    }
    #[test]
    fn spectate_move_tracks_world_player_eye_switches_pov_and_respects_span() {
        use nades_control::scene::{PlayerRef, PlayerUtility, Side, WorldPlayerSample};
        let wp = |t: f64, x: f64, yaw: f64| WorldPlayerSample {
            t,
            feet: [x, 0.0, 0.0],
            eye: 64.0,
            pitch: -3.0,
            yaw,
            alive: true,
            health: 100,
            flashed: 0.0,
            weapon: Some("m4a1_silencer".into()),
            primary_weapon: None,
            utility: PlayerUtility::default(),
            scoped: false,
            fov: None,
        };
        let players = vec![
            ScenePlayer {
                name: "m0NESY".into(),
                side: Side::Ct,
                samples: vec![wp(2.0, 0.0, 170.0), wp(4.0, 200.0, -170.0), wp(6.0, 400.0, -150.0)],
            },
            ScenePlayer {
                name: "TeSeS".into(),
                side: Side::Ct,
                samples: vec![wp(2.0, -50.0, 45.0), wp(6.0, -50.0, 45.0), wp(10.0, -50.0, 45.0)],
            },
        ];
        // Opens at player track start (2.0) when clip_start=0.0, runs to track end (6.0) => 4.0 s
        let mut shot = Shot::new(&[ShotMove::Spectate { player: PlayerRef::Name("m0NESY".into()), seconds: None, time_scale: None }], &[], &players, 0.0, None);
        assert!((shot.seconds() - 4.0).abs() < 1e-9, "{}", shot.seconds());
        assert_eq!(shot.spectate(1.0), Some(0));
        assert_eq!(shot.pov(1.0), Some(sim::PovTarget::Spectate(0)));
        assert!((shot.scene_time(1.0) - 3.0).abs() < 1e-9);
        let mid = shot.camera(1.0, &[], &players, None);
        assert!((mid.eye - DVec3::new(100.0, 0.0, 64.0)).length() < 1e-6, "{mid:?}");
        assert!((mid.yaw.abs() - 180.0).abs() < 1e-6, "yaw={}", mid.yaw);

        // Multi-move switch: Spectate(m0NESY, 2s) -> Spectate(1, 3s) -> Overview(2s)
        let moves = [
            ShotMove::Spectate { player: PlayerRef::Name("m0n".into()), seconds: Some(2.0), time_scale: None },
            ShotMove::Spectate { player: PlayerRef::Index(1), seconds: Some(3.0), time_scale: None },
            ShotMove::Overview { throws: vec![], include_players: true, seconds: 2.0, degrees: 30.0, start_degrees: None, height: None, radius: None, fov: None, time_scale: None },
        ];
        let mut multi = Shot::new(&moves, &[], &players, 2.0, None);
        assert!((multi.seconds() - 7.0).abs() < 1e-9);
        assert_eq!(multi.pov(1.0), Some(sim::PovTarget::Spectate(0)));
        assert_eq!(multi.pov(3.0), Some(sim::PovTarget::Spectate(1)));
        assert_eq!(multi.pov(6.0), None);
        let p1 = multi.camera(3.0, &[], &players, None);
        assert!((p1.eye - DVec3::new(-50.0, 0.0, 64.0)).length() < 1e-6);
    }

    #[test]
    fn slow_motion_and_freeze_orbit_preserve_monotonic_scene_clock_and_smooth_camera() {
        use nades_control::scene::RoundMeta;
        let focus = [1013.0, -1820.0, -370.0];
        let moves = [
            ShotMove::OrbitPoint { focus, radius: 440.0, height: 230.0, seconds: 1.2, degrees: 12.0, start_degrees: Some(-165.0), fov: None, time_scale: None },
            ShotMove::OrbitPoint { focus, radius: 440.0, height: 230.0, seconds: 1.4, degrees: 10.0, start_degrees: None, fov: None, time_scale: Some(0.25) },
            ShotMove::Freeze { seconds: 2.4, camera: None, focus: None, throw: None, degrees: Some(36.0), radius: None, height: None, start_degrees: None, fov: None },
            ShotMove::OrbitPoint { focus, radius: 440.0, height: 230.0, seconds: 2.0, degrees: 12.0, start_degrees: None, fov: None, time_scale: Some(0.35) },
            ShotMove::OrbitPoint { focus, radius: 440.0, height: 230.0, seconds: 1.35, degrees: 10.0, start_degrees: None, fov: None, time_scale: Some(1.0) },
        ];
        let mut shot = Shot::new(&moves, &[], &[], 30.8, None);
        assert!((shot.seconds() - 8.35).abs() < 1e-9, "{}", shot.seconds());
        assert!((shot.scene_time(0.0) - 30.8).abs() < 1e-9);
        assert!((shot.scene_time(1.2) - 32.0).abs() < 1e-9);
        assert!((shot.scene_time(2.6) - 32.35).abs() < 1e-9);
        assert!((shot.scene_time(3.8) - 32.35).abs() < 1e-9);
        assert!((shot.scene_time(5.0) - 32.35).abs() < 1e-9);
        assert!((shot.scene_time(7.0) - 33.05).abs() < 1e-9);
        assert!((shot.scene_time(8.35) - 34.40).abs() < 1e-9);

        let fps = 30.0;
        let frames = (shot.seconds() * fps).ceil() as usize;
        let mut prev_t = f64::NEG_INFINITY;
        let mut eyes = Vec::with_capacity(frames);
        let round = RoundMeta { number: Some(2), clock_offset: 15.16, round_time: 115.0, bomb_planted_at: None, bomb_timer: 40.0, t_score: Some(0), ct_score: Some(1), t_team: Some("SPIRIT".into()), ct_team: Some("G2".into()), label: None };
        let mut freeze_hud_ref = None;
        for i in 0..frames {
            let elapsed = i as f64 / fps;
            let t = shot.scene_time(elapsed);
            assert!(t >= prev_t - 1e-12, "scene clock regressed at frame {i}: {prev_t} -> {t}");
            prev_t = t;
            let cam = shot.camera(elapsed, &[], &[], None);
            eyes.push((elapsed, cam));
            if (2.6..5.0).contains(&elapsed) {
                assert!((t - 32.35).abs() < 1e-9, "freeze clock drifted at {elapsed}: {t}");
                let mut rects = Vec::new();
                crate::hud::round_pill(&mut rects, Some(&round), &[], &[], t, (1280, 720));
                if let Some(ref expected) = freeze_hud_ref {
                    assert_eq!(&rects, expected, "HUD changed during freeze at {elapsed}");
                } else {
                    freeze_hud_ref = Some(rects);
                }
            }
        }
        // Camera orbits smoothly during the freeze segment without jumps across any segment boundary
        let max_jump = eyes.windows(2).map(|w| w[0].1.eye.distance(w[1].1.eye)).fold(0.0, f64::max);
        assert!(max_jump < 12.0, "camera jumped {max_jump} units between frames");
        let freeze_start = eyes.iter().find(|(e, _)| *e >= 2.6).unwrap().1.eye;
        let freeze_end = eyes.iter().rfind(|(e, _)| *e < 5.0).unwrap().1.eye;
        assert!(freeze_start.distance(freeze_end) > 200.0, "camera did not orbit during freeze: {}", freeze_start.distance(freeze_end));
    }

    #[test]
    fn slow_motion_follow_and_player_stretch_output_duration_to_hit_scene_targets() {
        use nades_control::scene::{PlayerSample, PlayerTrack};
        let placed = placed();
        let det = placed[0].0.detonates_at(0.5);
        // 0.25x follow should take 4x as much output video time to reach detonation + 0.5 s
        let mut slow_follow = Shot::new(&[ShotMove::Follow { throw: 0, after_seconds: 0.5, time_scale: Some(0.25) }], &placed, &[], 0.0, None);
        assert!((slow_follow.seconds() - (det + 0.5) * 4.0).abs() < 1e-9, "{}", slow_follow.seconds());
        assert!((slow_follow.scene_time(slow_follow.seconds()) - (det + 0.5)).abs() < 1e-9);
        assert!((slow_follow.scene_time(2.0) - 0.5).abs() < 1e-9);
        let _ = slow_follow.camera(2.0, &placed, &[], None);

        // 0.5x player move should take 2x as much output video time and track the slowed eye
        let sample = |t: f64, x: f64| PlayerSample { t, feet: [x, 0.0, 0.0], eye: 64.0, pitch: 5.0, yaw: 90.0, inputs: Vec::new() };
        let track = PlayerTrack { name: None, side: None, flight: Vec::new(), held: Vec::new(), gloves: None, viewmodel: None, samples: vec![sample(-2.0, -200.0), sample(0.0, 0.0), sample(2.0, 200.0)] };
        let throw = SceneThrow { start: 2.0, player: Some(track), ..SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 90.0) };
        let tracked = vec![(Arc::new(sim::simulate(&throw, None, DVec3::Z)), 2.0)];
        let mut slow_player = Shot::new(&[ShotMove::Player { throw: 0, until_aim: false, time_scale: Some(0.5) }], &tracked, &[], 0.0, None);
        assert!((slow_player.seconds() - 8.0).abs() < 1e-9, "{}", slow_player.seconds());
        // At 2.0 s output video => 1.0 s scene time => -1.0 s relative to release => x = -100
        let eye = slow_player.camera(2.0, &tracked, &[], None);
        assert!(eye.eye.distance(DVec3::new(-100.0, 0.0, 64.0)) < 1e-9, "{eye:?}");
    }

    #[test]
    fn static_freeze_and_zero_time_scale_orbit_hold_scene_clock() {
        let cam_a = nades_control::CameraPose { position: [100.0, 200.0, 300.0], pitch_degrees: 15.0, yaw_degrees: 45.0, eye_height_units: 0.0, vertical_fov_degrees: 73.0 };
        let cam_b = nades_control::CameraPose { position: [200.0, 250.0, 320.0], pitch_degrees: 20.0, yaw_degrees: 90.0, eye_height_units: 0.0, vertical_fov_degrees: 73.0 };
        let moves = [
            ShotMove::Hold { camera: cam_a.clone(), seconds: 2.0, time_scale: Some(0.5) },
            ShotMove::Freeze { seconds: 2.0, camera: None, focus: None, throw: None, degrees: None, radius: None, height: None, start_degrees: None, fov: None },
            ShotMove::Freeze { seconds: 1.5, camera: Some(cam_b), focus: None, throw: None, degrees: None, radius: None, height: None, start_degrees: None, fov: None },
            ShotMove::OrbitPoint { focus: [0.0, 0.0, 0.0], radius: 400.0, height: 200.0, seconds: 2.0, degrees: 90.0, start_degrees: Some(0.0), fov: None, time_scale: Some(0.0) },
        ];
        let mut shot = Shot::new(&moves, &[], &[], 5.0, None);
        assert!((shot.seconds() - 7.5).abs() < 1e-9);
        // After 2 s @ 0.5x from 5.0 => 6.0 s, then frozen at 6.0 s across all three remaining segments!
        assert!((shot.scene_time(1.0) - 5.5).abs() < 1e-9);
        assert!((shot.scene_time(2.0) - 6.0).abs() < 1e-9);
        assert!((shot.scene_time(3.5) - 6.0).abs() < 1e-9);
        assert!((shot.scene_time(5.0) - 6.0).abs() < 1e-9);
        assert!((shot.scene_time(7.5) - 6.0).abs() < 1e-9);
        let c_hold = shot.camera(1.5, &[], &[], None);
        let c_freeze_still = shot.camera(3.0, &[], &[], None);
        assert_eq!(c_hold, c_freeze_still);
        let c_freeze_cam = shot.camera(4.5, &[], &[], None);
        assert!(c_freeze_cam.eye.distance(DVec3::new(200.0, 250.0, 320.0)) < 1e-6);
        let mut orbit_eyes = Vec::new();
        for frame in 0..=60 {
            let elapsed = 5.5 + f64::from(frame) / 30.0;
            assert!((shot.scene_time(elapsed) - 6.0).abs() < 1e-9);
            orbit_eyes.push(shot.camera(elapsed, &[], &[], None).eye);
        }
        assert!(orbit_eyes.first().unwrap().distance(*orbit_eyes.last().unwrap()) > 200.0);
    }
}

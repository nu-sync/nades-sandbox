//! A lineup's video as jumpthrow.pro's lineup videos play it (S34): where to stand, the aim, a close-up of what the
//! crosshair lines up with, the aim again and the throw, the camera after the grenade through the air down to where it
//! lands, the effect blooming, then one slow turn around it. Their phases and holds, but where theirs cut ours moves:
//! every change eases in and out of rest, the zoom at an even rate, the eye rises with a jump-throw's jump, and the
//! camera carries its speed from one move into the next, so nothing jumps from one frame to the next. After it goes
//! off the camera pulls out of the effect rather than staying on the grenade (theirs does, into the walls). The
//! crosshair shows until the grenade leaves the hand.
//!
//! The chase and the turn are ports of show-me-the-nades' Orbit view (`web/app/src/scene/flight.ts`, its D29): the chase
//! rides the grenade's own path a little behind and above it, easing back before it goes off; the turn circles the
//! effect clockwise at a distance that frames it and outside the effect, rising over walls, lingering where the effect
//! shows and hurrying where it does not. Every pose is a function of the time into the video.

use glam::DVec3;
use nades_scene::camera::{AIM_FOV, View as CsView, angles_to, forward, vertical_fov};
use nades_scene::collider::Collider;

use crate::sim::Built;

/// The phases' lengths before scaling, seconds: the spot (level), the aim, the aim point (zoomed), and the aim again up
/// to the release, the throw at its end.
const SPOT: f64 = 0.5;
const AIM: f64 = 0.8;
const ZOOM: f64 = 3.0;
const THROW: f64 = 1.2;
/// The moves that begin the aim, the aim point and the aim again: the turn from level to the setang, the zoom in and
/// the zoom out. Each phase holds still for the rest of its length (the aim point two seconds); a phase shorter than
/// its move hurries the move.
const TURN_DOWN: f64 = 0.8;
const ZOOM_IN: f64 = 1.0;
const ZOOM_OUT: f64 = 0.8;
/// How long the eye takes to leave the thrower's view and fall in behind the grenade.
const LEAVE: f64 = 0.8;
/// How long before the release a jump-throw's eye starts to rise.
const RISE: f64 = 0.3;
/// How far behind the grenade the chase rides its path, and above it; over the last SETTLE seconds it eases back to
/// SETTLED_LAG so it is not inside what blooms where the grenade lies.
const LAG: f64 = 70.0;
const SETTLED_LAG: f64 = 150.0;
const SETTLE: f64 = 0.6;
const LIFT: f64 = 12.0;
/// The chase's smoothing, σ in seconds, of the eye and of where it looks.
const SMOOTH_EYE: f64 = 0.08;
const SMOOTH_LOOK: f64 = 0.14;
const RATE: f64 = 120.0;
/// Once it goes off: how long the eye takes to pull out to where it watches the bloom, and to turn to the effect.
const PULL: f64 = 1.0;
const TURN_TO: f64 = 0.9;
/// The share of the turn spent speeding up, and again slowing down.
const RAMP: f64 = 0.2;
const BEARINGS: usize = 72;
const CLEARANCE: f64 = 24.0;

/// How a kind of grenade's result is framed: the turn's radius, how clear of the effect's points it keeps, how long
/// the bloom is watched before the turn (a second, the pull-out's length) and the turn takes.
struct Framing {
    radius: f64,
    clear: f64,
    bloom: f64,
    turn: f64,
}

fn framing(b: &Built) -> Framing {
    let s = &b.stage;
    if s.cloud.is_some() {
        Framing { radius: 400.0, clear: 100.0, bloom: 1.0, turn: 8.0 }
    } else if let Some(fire) = &s.fire {
        // a fire burns about seven seconds: the turn ends a second before it dies
        let lasts = fire.lasts();
        Framing { radius: 320.0, clear: 40.0, bloom: 1.0, turn: (lasts - 2.0).clamp(4.0, 8.0) }
    } else {
        Framing { radius: 360.0, clear: 0.0, bloom: 1.0, turn: 5.0 }
    }
}

/// The whole video's moves, laid out.
pub struct Sequence {
    thrower: CsView,
    /// Video seconds where each phase ends: spot, aim, aim point, release, detonation, bloom, turn (the end).
    spot: f64,
    aim: f64,
    zoom: f64,
    release: f64,
    detonate: f64,
    bloom: f64,
    end: f64,
    /// The throw's own clock: seconds from its start to the release, and to its detonation.
    released_at: f64,
    /// A jump-throw's jump: how far the eye has moved at the release, and its upward speed at take-off.
    jumped: DVec3,
    takeoff: f64,
    start: f64,
    air: f64,
    chase_eyes: Vec<DVec3>,
    chase_looks: Vec<DVec3>,
    raw_looks: Vec<DVec3>,
    focus: DVec3,
    /// Points that show the effect ([`effect_marks`]).
    marks: Vec<DVec3>,
    circle: Circle,
    /// The turn, or none when nowhere round the effect is clear: the camera stays where the chase ended.
    sweep: Option<Sweep>,
    pull: Option<Pull>,
    turn: f64,
    /// From the release on, RATE a second: how far each pose moves off what its near plane would cut.
    shifts: Vec<DVec3>,
    /// It begins at a player's own eye at their aim (a shot's player move before it): no spot, no turn down to the
    /// aim and no jump of its own; the scene's clock held at the aim through the close-up, then the player's eye
    /// again until the release.
    entered: Option<Entry>,
    /// Video seconds where an entered video's close-up ends and the player's run-up to the release begins.
    out: f64,
}

/// A player's eye from their aim to the release ([`crate::shot::aim_lead`]): `seconds` long (0 for a throw let go
/// where it was aimed), a pose at even steps, the first at the aim and the last at the release.
pub struct Entry {
    pub seconds: f64,
    pub eyes: Vec<CsView>,
}

impl Entry {
    fn at(&self, since: f64) -> CsView {
        let n = self.eyes.len() - 1;
        if n == 0 || self.seconds <= 0.0 {
            return self.eyes[n];
        }
        let f = (since / self.seconds).clamp(0.0, 1.0) * n as f64;
        let i = (f.floor() as usize).min(n - 1);
        let (a, b, w) = (self.eyes[i], self.eyes[i + 1], f - i as f64);
        let turn = (b.yaw - a.yaw + 540.0).rem_euclid(360.0) - 180.0;
        CsView { eye: a.eye.lerp(b.eye, w), pitch: lerp(a.pitch, b.pitch, w), yaw: a.yaw + turn * w, fov: a.fov }
    }
}

impl Sequence {
    /// The video of `b` (a throw starting at `start` on the scene's clock), framed against the map's `collider`;
    /// `length` stretches or shrinks every phase but the flight to make the video that long.
    /// `entry` is a player's eye from their aim to the release, for the video from the aim on (the close-up first).
    pub fn new(b: &Built, start: f64, collider: Option<&Collider>, length: Option<f64>, entry: Option<Entry>) -> Self {
        let f = framing(b);
        let air = (b.path.detonation.t - b.path.release.t).max(0.2);
        let lead = if entry.is_some() { 0.0 } else { SPOT + AIM };
        let base = lead + ZOOM + THROW + f.bloom + f.turn;
        let k = length.map_or(1.0, |l| ((l - air) / base).clamp(0.3, 3.0));
        let (spot, aim) = if entry.is_some() { (0.0, 0.0) } else { (SPOT * k, (SPOT + AIM) * k) };
        // the close-up ends where a thrower's video lets go; a player's then runs up to their own release
        let (zoom, out) = (aim + ZOOM * k, aim + (ZOOM + THROW) * k);
        let release = out + entry.as_ref().map_or(0.0, |e| e.seconds.max(0.0));
        let detonate = release + air;
        let bloom = detonate + f.bloom * k;
        let turn = f.turn * k;
        let thrower = entry.as_ref().map_or(b.stage.thrower, |e| e.eyes[e.eyes.len() - 1]);
        // the jump moves the hand by what it moves the eye: the release against a standing one's
        let standing = nades_physics::Throw { movement: nades_physics::Movement::Stand, ..crate::sim::physics_throw(&b.throw) };
        let jumped = if b.path.release.t > 0.0 { b.path.release.p0 - nades_physics::release(&standing).p0 } else { DVec3::ZERO };
        let fall = if b.throw.crouch { nades_physics::CROUCH_JUMPTHROW_VZ } else { nades_physics::JUMPTHROW_VZ };
        let takeoff = fall + nades_physics::PLAYER_GRAVITY * b.path.release.t;

        // the chase, sampled from release to detonation and smoothed (in parallel over samples)
        use rayon::prelude::*;
        let points = &b.path.points;
        let track = Track::new(points);
        let n = ((air * RATE).ceil() as usize + 1).max(2);
        let (eyes, looks): (Vec<DVec3>, Vec<DVec3>) = (0..n)
            .into_par_iter()
            .map(|i| {
                let t = b.path.release.t + i as f64 / (n - 1) as f64 * air;
                let to_go = b.path.detonation.t - t;
                let lag = lerp(LAG, SETTLED_LAG, smoothstep((SETTLE - to_go) / SETTLE));
                let grenade = track.at(t);
                let eye_at = |lag: f64| {
                    let behind = track.point_at((track.arc_at(t) - lag).max(0.0));
                    let up = collider.and_then(|c| c.hit_distance(behind, DVec3::Z, LIFT + CLEARANCE));
                    let lift = up.map_or(LIFT, |u| (u - CLEARANCE).clamp(0.0, LIFT));
                    behind + DVec3::Z * lift
                };
                // round a corner the eye closes in on the grenade until it sees it again
                let eye = CLOSER.iter().map(|k| eye_at(lag * k)).find(|e| collider.is_none_or(|c| chase_fits(c, *e, grenade))).unwrap_or_else(|| collider.map_or(eye_at(lag), |c| nudge(c, eye_at(lag))));
                (eye, grenade)
            })
            .unzip();
        let mut chase_eyes = smooth(&eyes, SMOOTH_EYE * RATE);
        // where the smoothing cuts a corner into the map, the eye keeps to the grenade's own path
        if let Some(c) = collider {
            chase_eyes = (0..n)
                .into_par_iter()
                .map(|i| {
                    if !chase_fits(c, chase_eyes[i], looks[i]) {
                        if chase_fits(c, eyes[i], looks[i]) { eyes[i] } else { nudge(c, chase_eyes[i]) }
                    } else {
                        chase_eyes[i]
                    }
                })
                .collect();
        }
        let chase_looks = smooth(&looks, SMOOTH_LOOK * RATE);
        let raw_looks = looks;

        let focus = b.stage.focus;
        let body: Vec<DVec3> = b.stage.body.clone();
        let marks = effect_marks(focus, &body);
        let (circle, circle_shows) = Circle::new(focus, f.radius, collider, &marks, &body, f.clear);
        let end_eye = chase_eyes[chase_eyes.len() - 1];
        let away = end_eye - focus;
        let chased = if away.x.hypot(away.y) > 32.0 { away.y.atan2(away.x) } else { (thrower.eye.y - focus.y).atan2(thrower.eye.x - focus.x) };
        let chased = (chased / std::f64::consts::TAU * BEARINGS as f64).rem_euclid(BEARINGS as f64);
        let seen = |k: f64| collider.is_none_or(|c| pull_clear(c, end_eye, circle.at(k)));
        // once round, clockwise, from the bearing nearest the chase's end that it can reach in a straight line
        // (and where the bloom shows from), so the bloom is watched from where it shows; reuses Circle's visibility mask.
        let shows = |k: f64| circle_shows[(k.rem_euclid(BEARINGS as f64).round() as usize) % BEARINGS];
        let near = || (0..=BEARINGS / 2).flat_map(|d| [chased.round() - d as f64, chased.round() + d as f64]);
        let from = near().find(|&k| seen(k) && shows(k)).or_else(|| near().find(|&k| shows(k))).or_else(|| near().find(|&k| seen(k))).unwrap_or(chased.round());
        let sweep = Some(Sweep { from, steps: -(BEARINGS as f64) });
        let pull = sweep.as_ref().map(|s| circle.at(s.at(0.0))).map(|to| collider.map_or(Pull::Straight(to), |c| Pull::plan(c, end_eye, to)));
        let mut sequence = Self { thrower, spot, aim, zoom, release, detonate, bloom, end: bloom + turn, released_at: b.path.release.t, jumped, takeoff, start, air, chase_eyes, chase_looks, raw_looks, focus, marks, circle, sweep, pull, turn, shifts: Vec::new(), entered: entry, out };
        // last, every pose of the chase and the pull moved off the surfaces its near plane would cut, eased
        if let Some(c) = collider {
            let n = ((bloom - release) * RATE).ceil() as usize + 1;
            let shifts: Vec<DVec3> = (0..n)
                .into_par_iter()
                .map(|i| {
                    let (view, _) = sequence.pose(release + i as f64 / RATE);
                    clear_of_near(c, &view) - view.eye
                })
                .collect();
            let eased = smooth(&shifts, 0.04 * RATE);
            // easing must not weaken a shift: each keeps the larger of the two
            sequence.shifts = shifts.iter().zip(&eased).map(|(a, b)| if a.length() > b.length() { *a } else { *b }).collect();
        }
        sequence
    }

    /// Seconds the video lasts.
    pub fn seconds(&self) -> f64 {
        self.end
    }

    /// Seconds into the video of the release. Before it the camera is the thrower's own and reads no collider: the
    /// shifts off what the near plane cuts, the chase and the turn all come after it.
    pub fn release(&self) -> f64 {
        self.release
    }

    /// The scene's clock at `v` seconds into the video: held at the throw's start until it is thrown, then running.
    pub fn scene_time(&self, v: f64) -> f64 {
        match &self.entered {
            // held at the player's aim through the close-up, then running up to the release and on
            Some(e) => self.start + self.released_at - e.seconds.max(0.0) + (v - self.out).max(0.0),
            None => self.start + (v - (self.release - self.released_at)).max(0.0),
        }
    }

    /// Seconds into the video of one of its moments.
    pub fn moment(&self, m: nades_control::video::Moment) -> f64 {
        use nades_control::video::Moment;
        match m {
            Moment::Spot => self.spot * 0.6,
            Moment::Aim => self.aim,
            Moment::AimPoint => self.zoom - 0.3,
            Moment::Flight => self.release + self.air / 2.0,
            Moment::Detonation => self.detonate,
            Moment::Bloom => self.bloom - 0.2,
            Moment::Result => self.bloom + self.turn / 2.0,
        }
    }

    /// Whether the crosshair shows: until the grenade leaves the hand (a player's run-up carries its own).
    pub fn crosshair(&self, v: f64) -> bool {
        v < self.release && !self.through_eye(v)
    }

    /// Whether the camera is a player's own eye, as they jump or run up to the release after the close-up: what they
    /// hold and press is drawn as in a player move.
    pub fn through_eye(&self, v: f64) -> bool {
        self.entered.is_some() && v >= self.out && v < self.release
    }

    /// The camera `v` seconds into the video.
    pub fn camera(&self, v: f64) -> CsView {
        self.shot(v).0
    }

    /// The camera and its look target, moved off the surfaces its near plane would cut.
    fn shot(&self, v: f64) -> (CsView, Option<DVec3>) {
        let (mut view, target) = self.pose(v);
        if v >= self.release && v < self.bloom && !self.shifts.is_empty() {
            let f = ((v - self.release) * RATE).clamp(0.0, (self.shifts.len() - 1) as f64);
            let i = (f.floor() as usize).min(self.shifts.len().saturating_sub(2));
            // easing out over the pull's last half second into the turn, which is let be
            let shift = self.shifts[i].lerp(self.shifts[(i + 1).min(self.shifts.len() - 1)], f - i as f64) * smoothstep((self.bloom - v) / 0.5);
            if shift != DVec3::ZERO {
                let look = view.eye + forward(view.pitch, view.yaw) * 100.0;
                view.eye += shift;
                (view.pitch, view.yaw) = angles_to(view.eye, look);
            }
        }
        (view, target)
    }

    /// The camera `v` seconds into the video, and what it looks at once the grenade is thrown.
    fn pose(&self, v: f64) -> (CsView, Option<DVec3>) {
        // a player's close-up is of where they aimed from; their release may be a jump later
        let t = self.entered.as_ref().map_or(self.thrower, |e| e.eyes[0]);
        let aim = |fov: f64| CsView { fov, ..t };
        if v < self.spot {
            // where to stand: level, along the throw's way
            return (CsView { pitch: 0.0, ..aim(vertical_fov()) }, None);
        }
        if v < self.aim {
            return (CsView { pitch: lerp(0.0, t.pitch, smootherstep((v - self.spot) / TURN_DOWN.min(self.aim - self.spot))), ..aim(vertical_fov()) }, None);
        }
        if v < self.zoom {
            return (aim(zoom(vertical_fov(), AIM_FOV, smootherstep((v - self.aim) / ZOOM_IN.min(self.zoom - self.aim)))), None);
        }
        if let Some(e) = self.entered.as_ref().filter(|_| v < self.release) {
            if v >= self.out {
                return (e.at(v - self.out), None);
            }
            return (aim(zoom(AIM_FOV, vertical_fov(), smootherstep((v - self.zoom) / ZOOM_OUT.min(self.out - self.zoom)))), None);
        }
        if v < self.release {
            let fov = zoom(AIM_FOV, vertical_fov(), smootherstep((v - self.zoom) / ZOOM_OUT.min(self.release - self.zoom)));
            return (CsView { eye: self.jump(self.release - v).0, ..aim(fov) }, None);
        }
        if v < self.detonate {
            let (eye, look) = self.chase(v - self.release);
            let (pitch, yaw) = angles_to(eye, look);
            return (CsView { eye, pitch, yaw, fov: vertical_fov() }, Some(self.grenade(v - self.release)));
        }
        let (end_eye, end_look) = self.chase(self.air);
        // the chase's last speed, eye and look, carried into the pull-out and dying away
        let (before_eye, before_look) = self.chase(self.air - 1.0 / RATE);
        let (eye_speed, look_speed) = ((end_eye - before_eye) * RATE, (end_look - before_look) * RATE);
        let since = v - self.detonate;
        // the pull-out ends where the turn begins
        let (pull_for, turn_to) = (PULL.min(self.bloom - self.detonate), TURN_TO.min(self.bloom - self.detonate));
        let look = end_look.lerp(self.focus, smoothstep(since / turn_to)) + carry(look_speed, turn_to, since);
        let (eye, look) = match (&self.sweep, &self.pull) {
            (Some(sweep), Some(pull)) if v >= self.bloom => {
                let u = ((v - self.bloom) / self.turn).clamp(0.0, 1.0);
                (self.circle.at(sweep.at(turn_ease(u))), self.focus)
            }
            // close on the effect as it grows: out to where the turn begins, turning to the effect
            (Some(_), Some(pull)) => (pull.at(end_eye, smoothstep(since / pull_for)) + carry(eye_speed, pull_for, since), look),
            _ => (end_eye + carry(eye_speed, pull_for, since), look),
        };
        let (pitch, yaw) = angles_to(eye, look);
        (CsView { eye, pitch, yaw, fov: vertical_fov() }, Some(self.focus))
    }

    /// The chase's and the pull's frames, at `fps`, checked against what the map draws (`sight`): the video seconds
    /// where the near plane cuts into a surface, and where a surface stands between the eye and the grenade or the
    /// effect. Before the release the eye is the player's own; the turn may pass through walls (S36).
    pub fn audit(&self, sight: &Collider, fps: f64) -> Audit {
        use rayon::prelude::*;
        let first = (self.release * fps).ceil() as usize;
        let frames = (self.bloom * fps).ceil() as usize;
        let checked: Vec<(f64, bool, bool)> = (first..frames)
            .into_par_iter()
            .map(|i| {
                let v = i as f64 / fps;
                let (view, target) = self.shot(v);
                let clipped = near_plane_cut(sight, &view);
                let seen = match target {
                    Some(at) if at == self.focus => sees_effect(sight, &self.marks, view.eye),
                    Some(at) => sight.clear_between(view.eye, at),
                    None => true,
                };
                (v, clipped, !seen)
            })
            .collect();
        let mut audit = Audit { frames: frames - first.min(frames), ..Audit::default() };
        for (v, clipped, hidden) in checked {
            if clipped {
                audit.clipped.push(v);
            }
            if hidden {
                audit.hidden.push(v);
            }
        }
        audit
    }

    /// Where the grenade is `since` seconds after the release.
    fn grenade(&self, since: f64) -> DVec3 {
        let n = self.chase_looks.len();
        self.raw_looks[((since / self.air * (n - 1) as f64).round() as usize).min(n - 1)]
    }

    /// The thrower's eye `before` seconds before the release, and how fast it moves: still, or rising with a
    /// jump-throw's jump to where it lets go at the speed it lets go with. The game's take-off is a kick from rest;
    /// this one begins RISE early and gathers speed instead.
    fn jump(&self, before: f64) -> (DVec3, DVec3) {
        if self.entered.is_some() || self.released_at <= 0.0 || before >= RISE {
            return (self.thrower.eye, DVec3::ZERO);
        }
        let t = self.released_at;
        let flat = DVec3::new(self.jumped.x, self.jumped.y, 0.0);
        let end_speed = flat / t + DVec3::Z * (self.takeoff - nades_physics::PLAYER_GRAVITY * t);
        // a cubic from rest at RISE before to the release's place and speed
        let u = (1.0 - before.max(0.0) / RISE).clamp(0.0, 1.0);
        let at = self.jumped * (3.0 * u * u - 2.0 * u * u * u) + end_speed * RISE * (u * u * u - u * u);
        let speed = self.jumped * (6.0 * u - 6.0 * u * u) / RISE + end_speed * (3.0 * u * u - 2.0 * u);
        (self.thrower.eye + at, speed)
    }

    /// The chase `since` seconds after the release: out of the thrower's eye onto the grenade's path, keeping the
    /// jump's speed as it goes, turning from the aim to the grenade.
    fn chase(&self, since: f64) -> (DVec3, DVec3) {
        let n = self.chase_eyes.len();
        let f = (since / self.air * (n - 1) as f64).clamp(0.0, (n - 1) as f64);
        let i = (f.floor() as usize).min(n - 2);
        let eye = self.chase_eyes[i].lerp(self.chase_eyes[i + 1], f - i as f64);
        let look = self.chase_looks[i].lerp(self.chase_looks[i + 1], f - i as f64);
        let w = smootherstep(since / LEAVE);
        let (leaving, speed) = self.jump(0.0);
        let from = leaving.lerp(eye, w) + carry(speed, LEAVE, since);
        let toward = look - from;
        let dist = toward.length().max(1.0);
        let dir = forward(self.thrower.pitch, self.thrower.yaw).lerp(toward / dist, w).normalize_or(DVec3::X);
        (from, from + dir * dist)
    }
}

/// How the eye goes from the chase's end to where the turn begins: straight, up and then across, or a cut.
enum Pull {
    Straight(DVec3),
    Rising(DVec3, DVec3),
    Cut(DVec3),
}

impl Pull {
    fn plan(c: &Collider, from: DVec3, to: DVec3) -> Self {
        if pull_clear(c, from, to) {
            return Self::Straight(to);
        }
        let up = DVec3::new(from.x, from.y, from.z.max(to.z));
        if pull_clear(c, from, up) && pull_clear(c, up, to) { Self::Rising(up, to) } else { Self::Cut(to) }
    }

    /// The eye `w` (0–1) of the way from `from`.
    fn at(&self, from: DVec3, w: f64) -> DVec3 {
        match *self {
            Self::Straight(to) => from.lerp(to, w),
            Self::Rising(up, to) => {
                let (a, b) = (from.distance(up), up.distance(to));
                let s = w * (a + b);
                if s < a { from.lerp(up, s / a.max(1e-9)) } else { up.lerp(to, ((s - a) / b.max(1e-9)).min(1.0)) }
            }
            Self::Cut(to) => to,
        }
    }
}

/// Whether the eye can move from `a` to `b` without its near plane meeting what the map draws: nothing within
/// CLEARANCE / 2 of the line between them (the line itself and four offset alongside it).
fn pull_clear(c: &Collider, a: DVec3, b: DVec3) -> bool {
    let d = b - a;
    let len = d.length();
    if len < 1.0 {
        return true;
    }
    let dir = d / len;
    let side = dir.cross(DVec3::Z).normalize_or(DVec3::X);
    let up = side.cross(dir);
    let r = CLEARANCE / 2.0;
    [DVec3::ZERO, side * r, -side * r, up * r, -up * r].iter().all(|o| !c.blocked(a + *o, dir, len))
}

/// Fourteen directions round a point: the axes and the corners of a cube.
const AROUND: [[f64; 3]; 14] = [
    [1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0],
    [0.577, 0.577, 0.577], [0.577, 0.577, -0.577], [0.577, -0.577, 0.577], [0.577, -0.577, -0.577],
    [-0.577, 0.577, 0.577], [-0.577, 0.577, -0.577], [-0.577, -0.577, 0.577], [-0.577, -0.577, -0.577],
];

/// The shares of the chase's lag it tries, nearest last, to keep the grenade in sight round a corner.
const CLOSER: [f64; 6] = [1.0, 0.7, 0.5, 0.35, 0.25, 0.15];
/// How far from every surface the chase's eye keeps: more than the near plane's corners reach.
const NEAR_ROOM: f64 = 10.0;

/// Whether the chase's eye at `eye` is clear of the map by NEAR_ROOM and sees the grenade at `grenade`.
fn chase_fits(c: &Collider, eye: DVec3, grenade: DVec3) -> bool {
    let clear = !c.may_hit_in(eye - DVec3::splat(NEAR_ROOM), eye + DVec3::splat(NEAR_ROOM))
        || AROUND.iter().all(|d| !c.blocked(eye, DVec3::from_array(*d), NEAR_ROOM));
    clear && c.clear_between(eye, grenade)
}

/// `eye` moved away from the surfaces within NEAR_ROOM of it, where the grenade's path runs that close to a wall.
fn nudge(c: &Collider, mut eye: DVec3) -> DVec3 {
    for _ in 0..6 {
        if !c.may_hit_in(eye - DVec3::splat(NEAR_ROOM), eye + DVec3::splat(NEAR_ROOM)) {
            break;
        }
        let push: DVec3 = AROUND
            .iter()
            .map(|d| DVec3::from_array(*d))
            .filter_map(|d| c.hit_distance(eye, d, NEAR_ROOM).map(|h| -d * (NEAR_ROOM - h)))
            .sum();
        if push.length() < 0.5 {
            break;
        }
        eye += push * 0.5;
    }
    eye
}

/// The eye of `view` moved off every surface its near plane or NEAR_ROOM round it would meet: unchanged where nothing
/// is that near.
fn clear_of_near(c: &Collider, view: &CsView) -> DVec3 {
    let mut eye = view.eye;
    let corners = near_corners(view);
    let reach = NEAR_ROOM.max(corners.iter().map(|corner| corner.length() * 1.5).fold(0.0, f64::max));
    for _ in 0..8 {
        if !c.may_hit_in(eye - DVec3::splat(reach), eye + DVec3::splat(reach)) {
            break;
        }
        let push: DVec3 = AROUND
            .iter()
            .map(|d| DVec3::from_array(*d) * NEAR_ROOM)
            .chain(corners.iter().map(|corner| *corner * 1.5))
            .filter_map(|ray| {
                let len = ray.length();
                c.hit_distance(eye, ray / len, len).map(|h| -ray / len * (len - h + 0.5))
            })
            .sum();
        if push.length() < 0.25 {
            break;
        }
        eye += push * 0.5;
    }
    eye
}

/// The near plane's middle and corners from the eye of `view` (16:9).
fn near_corners(view: &CsView) -> [DVec3; 5] {
    let f = forward(view.pitch, view.yaw);
    let right = f.cross(DVec3::Z).normalize_or(DVec3::Y);
    let up = right.cross(f);
    let h = NEAR * (view.fov.to_radians() / 2.0).tan();
    let w = h * 16.0 / 9.0;
    [(0.0, 0.0), (-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)].map(|(x, y)| f * NEAR + right * (w * x) + up * (h * y))
}

/// A video's frames checked against what the map draws.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Audit {
    pub frames: usize,
    /// Video seconds where the near plane cuts into a surface: the camera is in a wall.
    pub clipped: Vec<f64>,
    /// Video seconds where a surface hides the grenade or the effect from the eye.
    pub hidden: Vec<f64>,
}

/// The renderer's near plane, units.
const NEAR: f64 = 4.0;

/// Whether the near plane of `view` (16:9) cuts into a surface: a ray from the eye to its middle or a corner meets one.
fn near_plane_cut(c: &Collider, view: &CsView) -> bool {
    near_corners(view).iter().any(|corner| {
        let d = corner.length();
        c.blocked(view.eye, *corner / d, d)
    })
}

/// The flight by its clock and by its own length.
struct Track {
    times: Vec<f64>,
    points: Vec<DVec3>,
    arc: Vec<f64>,
}

impl Track {
    fn new(samples: &[(f64, DVec3)]) -> Self {
        let times: Vec<f64> = samples.iter().map(|(t, _)| *t).collect();
        let points: Vec<DVec3> = samples.iter().map(|(_, p)| *p).collect();
        let mut arc = vec![0.0];
        for i in 1..points.len() {
            arc.push(arc[i - 1] + points[i].distance(points[i - 1]));
        }
        Self { times, points, arc }
    }

    fn along(&self, keys: &[f64], v: f64) -> DVec3 {
        if self.points.is_empty() {
            return DVec3::ZERO;
        }
        let i = below(keys, v);
        if i >= self.points.len() - 1 {
            return self.points[self.points.len() - 1];
        }
        let span = keys[i + 1] - keys[i];
        self.points[i].lerp(self.points[i + 1], if span > 0.0 { ((v - keys[i]) / span).clamp(0.0, 1.0) } else { 0.0 })
    }

    fn at(&self, t: f64) -> DVec3 {
        self.along(&self.times, t)
    }

    fn point_at(&self, s: f64) -> DVec3 {
        self.along(&self.arc, s)
    }

    fn arc_at(&self, t: f64) -> f64 {
        let i = below(&self.times, t);
        if i >= self.points.len().saturating_sub(1) {
            return self.arc.last().copied().unwrap_or(0.0);
        }
        let span = self.times[i + 1] - self.times[i];
        let f = if span > 0.0 { ((t - self.times[i]) / span).clamp(0.0, 1.0) } else { 0.0 };
        lerp(self.arc[i], self.arc[i + 1], f)
    }
}

/// The turn: one level circle round the effect at the frame's radius, the same height all the way round, so it turns
/// smoothly; the walls it passes through are let be (the user's call, S36). Its height is the lowest up to 42° at
/// which most bearings see the effect from a clear place ([`eye_fits`]).
struct Circle {
    focus: DVec3,
    radius: f64,
    height: f64,
}

/// The heights a turn may take, as elevations at the frame's radius, degrees.
const HEIGHTS: [f64; 6] = [10.0, 16.0, 22.0, 28.0, 35.0, 42.0];

impl Circle {
    fn new(focus: DVec3, radius: f64, map: Option<&Collider>, marks: &[DVec3], body: &[DVec3], clear: f64) -> (Self, [bool; BEARINGS]) {
        use rayon::prelude::*;
        let heights: Vec<f64> = HEIGHTS.iter().map(|e| radius * e.to_radians().tan()).collect();
        let Some(c) = map else { return (Self { focus, radius, height: heights[2] }, [true; BEARINGS]) };
        let masks: Vec<[bool; BEARINGS]> = heights
            .iter()
            .map(|&h| {
                let circle = Self { focus, radius, height: h };
                let fit: Vec<bool> = (0..BEARINGS).into_par_iter().map(|k| eye_fits(c, focus, marks, body, clear, circle.at(k as f64))).collect();
                std::array::from_fn(|k| fit[k])
            })
            .collect();
        let counts: Vec<usize> = masks.iter().map(|m| m.iter().filter(|&&ok| ok).count()).collect();
        let most = counts.iter().copied().max().unwrap_or(0);
        // the lowest within a few bearings of the best
        let pick = counts.iter().position(|&n| n + 4 >= most).unwrap_or(2);
        (Self { focus, radius, height: heights[pick] }, masks[pick])
    }

    /// The eye at a bearing counted in steps (0 to BEARINGS round the circle).
    fn at(&self, k: f64) -> DVec3 {
        let a = k / BEARINGS as f64 * std::f64::consts::TAU;
        self.focus + DVec3::new(self.radius * a.cos(), self.radius * a.sin(), self.height)
    }
}

/// Points that show the effect: its middle, and for a cloud or a fire its points furthest out each way and its top.
fn effect_marks(focus: DVec3, body: &[DVec3]) -> Vec<DVec3> {
    let mut marks = vec![focus];
    for d in [DVec3::X, DVec3::NEG_X, DVec3::Y, DVec3::NEG_Y, DVec3::Z, DVec3::new(1.0, 1.0, 0.0), DVec3::new(1.0, -1.0, 0.0), DVec3::new(-1.0, 1.0, 0.0), DVec3::new(-1.0, -1.0, 0.0)] {
        if let Some(p) = body.iter().max_by(|a, b| (**a - focus).dot(d).total_cmp(&(**b - focus).dot(d))) {
            // a little inside the edge, so it is the effect seen and not the wall it touches
            marks.push(focus.lerp(*p, 0.7));
        }
    }
    marks
}

/// Whether the effect shows from `eye`: its middle, or two of its marks, with nothing the map draws in between.
fn sees_effect(c: &Collider, marks: &[DVec3], eye: DVec3) -> bool {
    c.clear_between(eye, marks[0]) || marks[1..].iter().filter(|m| c.clear_between(eye, **m)).take(2).count() == 2
}

/// Whether an eye at `eye` is a place to watch the effect from: the map under it, the effect in sight
/// ([`sees_effect`]), CLEARANCE from every surface, and `clear` of each of the effect's points.
fn eye_fits(c: &Collider, _focus: DVec3, marks: &[DVec3], body: &[DVec3], clear: f64, eye: DVec3) -> bool {
    body.iter().all(|p| p.distance_squared(eye) >= clear * clear)
        && AROUND.iter().all(|d| !c.blocked(eye, DVec3::from_array(*d), CLEARANCE))
        && sees_effect(c, marks, eye)
        && c.floor_below(eye, 4000.0).is_some()
}

/// The turn: from its first eye along the circle's steps, `steps` of them, forwards or backwards, at an even pace.
struct Sweep {
    from: f64,
    steps: f64,
}

impl Sweep {
    /// The step `share` (0–1) of the way through the turn.
    fn at(&self, share: f64) -> f64 {
        self.from + self.steps * share.clamp(0.0, 1.0)
    }
}


/// How far through the turn it is at `u`: speeding up over the first RAMP of it, steady, then slowing.
fn turn_ease(u: f64) -> f64 {
    let t = u.clamp(0.0, 1.0);
    let v = 1.0 / (1.0 - RAMP);
    if t < RAMP {
        v * t * t / (2.0 * RAMP)
    } else if t > 1.0 - RAMP {
        1.0 - v * (1.0 - t).powi(2) / (2.0 * RAMP)
    } else {
        v * (t - RAMP / 2.0)
    }
}

/// The last index of a sorted list whose value is at most `v`, or 0.
fn below(sorted: &[f64], v: f64) -> usize {
    sorted.partition_point(|x| *x <= v).saturating_sub(1)
}

/// A track smoothed by a Gaussian of `sigma` samples, its ends held.
fn smooth(track: &[DVec3], sigma: f64) -> Vec<DVec3> {
    let r = (sigma * 3.0).ceil() as i64;
    let weights: Vec<f64> = (-r..=r).map(|j| (-((j * j) as f64) / (2.0 * sigma * sigma)).exp()).collect();
    (0..track.len())
        .map(|k| {
            let (mut sum, mut total) = (DVec3::ZERO, 0.0);
            for j in -r..=r {
                let p = track[(k as i64 + j).clamp(0, track.len() as i64 - 1) as usize];
                let w = weights[(j + r) as usize];
                sum += p * w;
                total += w;
            }
            sum / total
        })
        .collect()
}



fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn smoothstep(x: f64) -> f64 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// From rest to rest with no jolt at either end: its speed and its acceleration are nought at both.
fn smootherstep(x: f64) -> f64 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (6.0 * t - 15.0) + 10.0)
}

/// A field of view `w` of the way from `a` to `b`, degrees, at an even rate of magnification.
fn zoom(a: f64, b: f64, w: f64) -> f64 {
    let (ta, tb) = ((a.to_radians() / 2.0).tan(), (b.to_radians() / 2.0).tan());
    (2.0 * (ta * (tb / ta).powf(w)).atan()).to_degrees()
}

/// What a move carries over of the speed `speed` the one before it ended with, `since` seconds into its `over`
/// seconds: that speed at its start, dying away to nothing, still, at its end.
fn carry(speed: DVec3, over: f64, since: f64) -> DVec3 {
    let u = (since / over).clamp(0.0, 1.0);
    speed * over * u * (1.0 - u) * (1.0 - u)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim;
    use nades_control::scene::{Grenade, SceneThrow};

    /// Lineups on packed maps, every frame checked against what the map draws: `cargo test --release -p nades-sandbox
    /// lineup_probe -- --ignored --nocapture`. `NADES_PROBE_CASES` names a JSON-lines file of other cases
    /// (`{"map", "grenade", "line", "movement", "speed"}`).
    #[test]
    #[ignore = "needs the packs"]
    fn lineup_probe() {
        use nades_control::scene::{Movement, parse_console};
        let cases = [
            ("de_mirage", Grenade::Smoke, "setpos 1296.00 32.00 -167.97; setang -28.89 -166.00 0", Movement::Jumpthrow, Some(30.0)),
            ("de_inferno", Grenade::Smoke, "setpos 457.29 1833.34 136.03; setang -0.79 85.07 0", Movement::Jumpthrow, None),
            ("de_inferno", Grenade::Flash, "setpos 1322.07 221.88 138.03; setang -8.35 -23.14 0", Movement::Stand, None),
            ("de_inferno", Grenade::He, "setpos 152.83 851.23 80.49; setang 0.12 90.10 0", Movement::Stand, None),
            ("de_inferno", Grenade::Molotov, "setpos 479.05 2016.97 136.03; setang -41.02 90.36 0", Movement::Stand, None),
            ("de_inferno", Grenade::Incendiary, "setpos 1947.66 -187.86 260.03; setang 12.99 -147.77 0", Movement::Stand, None),
            ("de_inferno", Grenade::Decoy, "setpos 782.64 2124.34 136.03; setang 12.85 -155.33 0", Movement::Stand, None),
        ];
        let mut cases: Vec<(String, Grenade, String, Movement, Option<f64>)> = cases.iter().map(|(m, g, l, mv, sp)| (m.to_string(), *g, l.to_string(), *mv, *sp)).collect();
        if let Some(file) = std::env::var_os("NADES_PROBE_CASES") {
            cases = std::fs::read_to_string(file)
                .unwrap()
                .lines()
                .map(|l| {
                    let v: serde_json::Value = serde_json::from_str(l).unwrap();
                    let movement = serde_json::from_value(v["movement"].clone()).unwrap();
                    (v["map"].as_str().unwrap().to_string(), Grenade::parse(v["grenade"].as_str().unwrap()).unwrap(), v["line"].as_str().unwrap().to_string(), movement, v["speed"].as_f64())
                })
                .collect();
        }
        let (mut frames, mut bad, mut turned, mut lineups) = (0, 0, 0.0, 0);
        let spans = |v: &[f64]| {
            v.iter().fold(Vec::<(f64, f64)>::new(), |mut acc, &x| {
                match acc.last_mut() {
                    Some(l) if x - l.1 < 0.05 => l.1 = x,
                    _ => acc.push((x, x)),
                }
                acc
            })
        };
        let mut maps = std::collections::HashMap::new();
        for (map, grenade, line, movement, speed) in cases {
            let (physics, sight) = maps.entry(map.clone()).or_insert_with(|| (crate::assets::colliders(&map).unwrap(), crate::assets::sight(&map).unwrap()));
            let (feet, pitch, yaw) = parse_console(&line).unwrap();
            let t = SceneThrow { movement, speed, ..SceneThrow::new(grenade, feet, pitch, yaw) };
            let b = sim::simulate(&t, Some(physics), DVec3::Z);
            let started = std::time::Instant::now();
            let s = Sequence::new(&b, 0.0, Some(sight), None, None);
            let planned = started.elapsed().as_secs_f64() * 1e3;
            let a = s.audit(sight, 60.0);
            lineups += 1;
            frames += a.frames;
            bad += a.clipped.len() + a.hidden.len();
            turned += s.sweep.as_ref().map_or(0.0, |w| w.steps.abs() * 5.0);
            let turn = s.sweep.as_ref().map_or("none".to_string(), |w| format!("{:.0}° from {:.0}", w.steps.abs() * 5.0, w.from * 5.0));
            let pull = match s.pull { Some(Pull::Straight(_)) => "straight", Some(Pull::Rising(..)) => "rising", Some(Pull::Cut(_)) => "cut", None => "none" };
            println!(
                "{map} {grenade:?}: planned {planned:.0} ms, turn {turn}, height {:.0}, radius {:.0}, pull {pull}; {} frames: clipped {} hidden {} (detonate {:.2} bloom {:.2})",
                s.circle.height,
                s.circle.radius,
                a.frames,
                a.clipped.len(),
                a.hidden.len(),
                s.detonate,
                s.bloom
            );
            for &v in a.clipped.iter().take(3) {
                let (view, target) = s.shot(v);
                let near: Vec<String> = AROUND.iter().map(|d| sight.hit_distance(view.eye, DVec3::from_array(*d), 30.0).map_or("-".into(), |h| format!("{h:.0}"))).collect();
                let i = ((v - s.release) / s.air * (s.chase_eyes.len() - 1) as f64).round() as usize;
                println!("  at {v:.2}: eye {:.0?} pitch {:.0} grenade {:.0?} room {near:?} chase sample fits {}", view.eye, view.pitch, target, s.chase_eyes.get(i).is_some_and(|e| chase_fits(sight, *e, s.raw_looks[i])));
            }
            if !a.clipped.is_empty() || !a.hidden.is_empty() {
                println!("  clipped {:?}\n  hidden {:?}", spans(&a.clipped), spans(&a.hidden));
            }
        }
        println!("{lineups} lineups, {frames} frames: {bad} clipped or hidden; the turn {:.0}° on average", turned / lineups as f64);
    }

    #[test]
    fn the_video_shows_the_spot_the_aim_the_flight_and_the_result_with_the_crosshair_until_the_release() {
        let b = sim::simulate(&SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -20.0, 90.0), None, DVec3::Z);
        let s = Sequence::new(&b, 0.0, None, None, None);
        let air = b.path.detonation.t - b.path.release.t;
        assert!((s.seconds() - (SPOT + AIM + ZOOM + THROW + air + 1.0 + 5.0)).abs() < 1e-9);
        // the spot level, the aim on the setang, the aim point zoomed, the release the thrower's own view
        assert_eq!(s.camera(SPOT / 2.0).pitch, 0.0);
        assert!((s.camera(SPOT + AIM).pitch - b.stage.thrower.pitch).abs() < 1e-9);
        assert!((s.camera(SPOT + AIM + ZOOM - 0.1).fov - AIM_FOV).abs() < 1e-9);
        let at_release = s.camera(s.release - 1e-6);
        assert!(at_release.eye.distance(b.stage.thrower.eye) < 1e-9 && (at_release.fov - vertical_fov()).abs() < 1e-9);
        assert!(s.crosshair(s.release - 0.01) && !s.crosshair(s.release + 0.01));
        // the scene's clock waits for the throw, then runs: the grenade leaves the hand at the release
        assert_eq!(s.scene_time(1.0), 0.0);
        assert!((s.scene_time(s.release) - b.path.release.t).abs() < 1e-9);
        // the chase trails the grenade; at the end the camera looks at what it left
        let mid = s.camera(s.release + air / 2.0);
        let grenade = Track::new(&b.path.points).at(b.path.release.t + air / 2.0);
        assert!(mid.eye.distance(grenade) < 160.0, "{}", mid.eye.distance(grenade));
        let last = s.camera(s.seconds());
        assert!(forward(last.pitch, last.yaw).dot((b.stage.focus - last.eye).normalize()) > 0.999);
        // nothing jumps from one frame to the next at 120 a second, and nothing starts or stops dead
        smooth_throughout(&s);
        let jumping = sim::simulate(&SceneThrow { movement: nades_control::scene::Movement::Jumpthrow, ..SceneThrow::new(Grenade::Flash, [0.0, 0.0, 0.0], -30.0, 90.0) }, None, DVec3::Z);
        let j = Sequence::new(&jumping, 0.0, None, None, None);
        smooth_throughout(&j);
        // a jump-throw's eye rises with the jump, from the thrower's eye to where it lets go
        assert!((j.camera(j.release - 1e-6).eye - b_eye_at_release(&jumping)).length() < 0.01);
        // a longer video stretches the phases, not the flight
        let long = Sequence::new(&b, 0.0, None, Some(30.0), None);
        assert!((long.seconds() - 30.0).abs() < 1e-6 && (long.detonate - long.release - air).abs() < 1e-9);
    }

    /// The thrower's eye at the release: where the hand lets go, back by the hand's reach from a standing eye.
    fn b_eye_at_release(b: &Built) -> DVec3 {
        let standing = nades_physics::Throw { movement: nades_physics::Movement::Stand, ..sim::physics_throw(&b.throw) };
        b.stage.thrower.eye + b.path.release.p0 - nades_physics::release(&standing).p0
    }

    /// Frame to frame at 120 a second: the eye moves less than the grenade could, the view turns and zooms by less
    /// than a few degrees, and the eye's speed changes by less than a jolt would.
    fn smooth_throughout(s: &Sequence) {
        let dt = 1.0 / 120.0;
        let frames = (s.seconds() / dt) as usize;
        let views: Vec<CsView> = (0..=frames).map(|i| s.camera(i as f64 * dt)).collect();
        for (i, w) in views.windows(3).enumerate() {
            let v = (i + 1) as f64 * dt;
            let (a, b, c) = (w[0], w[1], w[2]);
            let turned = forward(a.pitch, a.yaw).angle_between(forward(b.pitch, b.yaw)).to_degrees();
            assert!(b.eye.distance(a.eye) < 12.0, "the eye jumps {:.1} at {v:.3}", b.eye.distance(a.eye));
            assert!(turned < 3.0, "the view turns {turned:.1}° at {v:.3}");
            assert!((b.fov - a.fov).abs() < 1.0, "the zoom jumps at {v:.3}");
            let jolt = ((c.eye - b.eye) - (b.eye - a.eye)).length() / (dt * dt);
            assert!(jolt < 6000.0, "the eye's speed jumps ({jolt:.0} u/s²) at {v:.3}");
        }
    }
}

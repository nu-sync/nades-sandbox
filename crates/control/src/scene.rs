//! The scene file: a map and the throws placed on it, each with its start time, as JSON. It is the simulator's one
//! generic port: the app saves and opens it, its MCP tools read and write it, and other applications (a lineup
//! library, show-me-the-nades) can write one to show their throws here.
//!
//! ```json
//! {"format": "nades-sandbox-scene", "version": 1, "map": "de_mirage",
//!  "throws": [{"grenade": "smoke", "feet": [-1216.0, -1048.0, -167.97], "pitch": -24.5, "yaw": 132.0,
//!              "crouch": false, "movement": "jumpthrow", "click": "left", "start": 0.0}]}
//! ```
//!
//! Positions are the player's feet in Hammer units (z up); angles are degrees as CS2's `setang` takes them (pitch
//! positive looking down); `start` is seconds on the scene's clock when the throw begins. `crouch`, `movement`, `click`
//! and `start` may be left out (standing, left click, at 0); `speed` is the player's speed along the view as they let
//! go, when it is not the movement's own (a jump-throw with forward held drifts at 30); `label` is the author's name
//! for a throw. A reader takes
//! any version it knows and refuses a newer one: a change of meaning is a new version.
//!
//! Version 2 adds `player` to a throw: a player's track around it ([`PlayerTrack`]), which another application writes
//! (`nades-demo` reads one out of a demo). The app follows the track with the `player` view: the player's eye, with
//! the game's hands and what the track says they `held`, and what they held down; with the track's `flight` the grenade is drawn where it was recorded
//! flying and goes off where it did, instead of being simulated. A version 1 file reads as before.
//!
//! Version 3 adds mid-round game state: top-level `players` ([`ScenePlayer`]), `bomb` ([`BombSample`]), `round`
//! ([`RoundMeta`]), `kills` ([`KillEvent`]), `shots` ([`ShotEvent`]) and optional 3D teaching `annotations`
//! ([`Annotation`]), plus per-throw `side`, `effect_duration` and `ignites`, and extends the round clock limit to
//! 200 s and tracks to 8192 samples. Version 1 and 2 files read as before.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ControlError, validate_map_id};

pub const FORMAT: &str = "nades-sandbox-scene";
pub const VERSION: u32 = 3;
/// The most throws a scene holds.
pub const MAX_THROWS: usize = 64;
/// The most samples a player's track holds (8192: covers full 200 s rounds at 16–32 Hz with headroom, or 128 s at 64 Hz).
pub const MAX_SAMPLES: usize = 8192;
/// The most world players a scene holds.
pub const MAX_PLAYERS: usize = 16;
/// The most bomb samples a scene holds.
pub const MAX_BOMB_SAMPLES: usize = 4096;
/// The most kill events a scene holds.
pub const MAX_KILLS: usize = 64;
/// The most gunfire shot events a scene holds.
pub const MAX_SHOTS: usize = 2048;
/// The most 3D teaching annotations a scene holds.
pub const MAX_ANNOTATIONS: usize = 64;
/// Default sRGB color for a 3D teaching annotation when `color` is omitted.
pub const DEFAULT_ANNOTATION_COLOR: [u8; 3] = [255, 215, 65];
/// Minimum valid radius for a ring annotation, in Hammer units.
pub const MIN_ANNOTATION_RADIUS: f32 = 1.0;
/// Maximum valid radius for a ring annotation, in Hammer units.
pub const MAX_ANNOTATION_RADIUS: f32 = 4096.0;
/// A standing player's eye above their feet, units (46 crouched).
pub const STANDING_EYE: f64 = 64.0;
/// The latest start a throw (or scene sample) may have, in seconds (covers full CS2 rounds with bomb plant).
pub const MAX_START: f64 = 200.0;
/// The longest optional effect duration override on a throw, in seconds.
pub const MAX_EFFECT_DURATION: f64 = 60.0;
/// The fastest a player moves along the view as they let go, units a second (a run is 245).
pub const MAX_SPEED: f64 = 260.0;
/// A jump-throw from a standstill with forward held: CS2's air speed cap, `sv_air_max_wishspeed` (S35).
pub const AIR_FORWARD: f64 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Grenade {
    Smoke,
    Flash,
    He,
    Molotov,
    Incendiary,
    Decoy,
}

impl Grenade {
    pub const ALL: [Grenade; 6] = [Grenade::Smoke, Grenade::Flash, Grenade::He, Grenade::Molotov, Grenade::Incendiary, Grenade::Decoy];

    pub fn name(self) -> &'static str {
        match self {
            Grenade::Smoke => "smoke",
            Grenade::Flash => "flash",
            Grenade::He => "HE",
            Grenade::Molotov => "molotov",
            Grenade::Incendiary => "incendiary",
            Grenade::Decoy => "decoy",
        }
    }
}

/// How the player moves as they let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Movement {
    #[default]
    Stand,
    Walk,
    Run,
    Jumpthrow,
    RunJumpthrow,
}

impl Movement {
    pub const ALL: [Movement; 5] = [Movement::Stand, Movement::Walk, Movement::Run, Movement::Jumpthrow, Movement::RunJumpthrow];

    pub fn name(self) -> &'static str {
        match self {
            Movement::Stand => "stand",
            Movement::Walk => "walk",
            Movement::Run => "run",
            Movement::Jumpthrow => "jump-throw",
            Movement::RunJumpthrow => "run jump-throw",
        }
    }
}

/// Left is a full throw, middle (both buttons) a medium one, right an underhand lob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum Click {
    #[default]
    Left,
    Middle,
    Right,
}

impl Click {
    pub const ALL: [Click; 3] = [Click::Left, Click::Middle, Click::Right];

    pub fn name(self) -> &'static str {
        match self {
            Click::Left => "left",
            Click::Middle => "middle",
            Click::Right => "right",
        }
    }
}

/// The side a tracked player is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    T,
    Ct,
}

/// Something a player holds down. A demo records no keys: `nades-demo` reads forward, back, left and right from which
/// way the player moves against their view, and the rest from the player's and the grenade's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Forward,
    Back,
    Left,
    Right,
    Jump,
    Crouch,
    Walk,
    /// The left button: a full throw's.
    Attack,
    /// The right button: an underhand lob's (both for a medium throw).
    Attack2,
}

/// A player at one moment of their track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayerSample {
    /// Seconds from the moment the grenade leaves the hand: negative before it, within ±200.
    pub t: f64,
    /// The player's feet in Hammer units.
    pub feet: [f64; 3],
    /// The eye above the feet, units: 64 standing, 46 crouched, between on the way.
    #[serde(default = "standing_eye", skip_serializing_if = "is_standing_eye")]
    pub eye: f64,
    /// Degrees, positive looking down.
    pub pitch: f64,
    pub yaw: f64,
    /// What they hold down.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<Input>,
}

fn standing_eye() -> f64 {
    STANDING_EYE
}

fn is_standing_eye(eye: &f64) -> bool {
    (*eye - STANDING_EYE).abs() < 1e-9
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_health() -> u8 {
    100
}

fn is_full_health(v: &u8) -> bool {
    *v == 100
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

fn is_zero_f32(v: &f32) -> bool {
    *v == 0.0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

fn default_round_time() -> f64 {
    115.0
}

fn is_default_round_time(v: &f64) -> bool {
    (*v - 115.0).abs() < 1e-9
}

fn default_bomb_timer() -> f64 {
    40.0
}

fn is_default_bomb_timer(v: &f64) -> bool {
    (*v - 40.0).abs() < 1e-9
}

fn default_annotation_color() -> [u8; 3] {
    DEFAULT_ANNOTATION_COLOR
}

fn is_default_annotation_color(v: &[u8; 3]) -> bool {
    *v == DEFAULT_ANNOTATION_COLOR
}

fn is_teleport(a: [f64; 3], b: [f64; 3], dt: f64) -> bool {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    let limit = 512.0 + 1000.0 * dt.max(0.0);
    dx * dx + dy * dy + dz * dz > limit * limit
}

/// Carried grenades and defuse kit snapshot for a player at one moment (version 3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayerUtility {
    /// Smoke grenades carried (0–4).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub smokes: u8,
    /// Flashbangs carried (0–4).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub flashes: u8,
    /// HE grenades carried (0–4).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub hes: u8,
    /// Molotovs or incendiaries carried (0–4).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub mollies: u8,
    /// Decoy grenades carried (0–4).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub decoys: u8,
    /// Whether the player carries a defuse kit.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_kit: bool,
}

impl PlayerUtility {
    pub fn is_empty(&self) -> bool {
        self.smokes == 0 && self.flashes == 0 && self.hes == 0 && self.mollies == 0 && self.decoys == 0 && !self.has_kit
    }

    fn valid(&self) -> bool {
        self.smokes <= 4 && self.flashes <= 4 && self.hes <= 4 && self.mollies <= 4 && self.decoys <= 4
    }
}

/// One player's world state at a moment on the scene clock (version 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorldPlayerSample {
    /// Seconds on the scene's clock, 0–200.
    pub t: f64,
    /// The player's feet in Hammer units (z up).
    pub feet: [f64; 3],
    /// The eye above the feet, units: 64 standing, 46 crouched.
    #[serde(default = "standing_eye", skip_serializing_if = "is_standing_eye")]
    pub eye: f64,
    /// Degrees, positive looking down.
    pub pitch: f64,
    pub yaw: f64,
    /// Whether the player is alive at this moment (default true).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub alive: bool,
    /// Health points (0–100, default 100).
    #[serde(default = "default_health", skip_serializing_if = "is_full_health")]
    pub health: u8,
    /// Remaining flash blind seconds (0.0–10.0, default 0.0).
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub flashed: f32,
    /// Active weapon name, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon: Option<String>,
    /// Best carried firearm (primary rifle/SMG/sniper/heavy, else secondary pistol) for roster strips, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_weapon: Option<String>,
    /// Carried grenades and defuse kit snapshot, omitted when empty/default.
    #[serde(default, skip_serializing_if = "PlayerUtility::is_empty")]
    pub utility: PlayerUtility,
    /// Whether the player is scoped in (`m_bIsScoped`, default false).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scoped: bool,
    /// Recorded camera vertical FOV in degrees (5.0–120.0) when zoomed or overridden; `None` uses CS2's default 73.74°.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fov: Option<f32>,
}

/// A player tracked on the map across the scene (version 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScenePlayer {
    pub name: String,
    pub side: Side,
    /// In strictly increasing time order, at most 8192 samples.
    #[serde(default)]
    pub samples: Vec<WorldPlayerSample>,
}

impl ScenePlayer {
    /// The scene-clock seconds the player's samples cover.
    pub fn span(&self) -> Option<(f64, f64)> {
        Some((self.samples.first()?.t, self.samples.last()?.t))
    }

    /// The player's state at scene time `t`: linearly interpolates `feet`, `eye`, `pitch`, and short-way `yaw`
    /// while both bounding samples are alive within a 2 s non-teleport interval, snapping `alive`, `health`, `flashed`
    /// and `weapon` to the earlier sample. Clamps to the first/last sample outside the track's span; returns `None`
    /// when `samples` is empty or `t` is not finite.
    pub fn at(&self, t: f64) -> Option<WorldPlayerSample> {
        if self.samples.is_empty() || !t.is_finite() {
            return None;
        }
        let k = self.samples.partition_point(|s| s.t <= t);
        let (Some(a), Some(b)) = (self.samples.get(k.wrapping_sub(1)), self.samples.get(k)) else {
            return self.samples.get(k.saturating_sub(1).min(self.samples.len() - 1)).cloned();
        };
        let dt = b.t - a.t;
        if !a.alive || !b.alive || dt > 2.0 || is_teleport(a.feet, b.feet, dt) {
            return Some(WorldPlayerSample { t, ..a.clone() });
        }
        let w = ((t - a.t) / dt.max(1e-9)).clamp(0.0, 1.0);
        let mix = |x: f64, y: f64| x + (y - x) * w;
        let turn = (b.yaw - a.yaw + 540.0).rem_euclid(360.0) - 180.0;
        let yaw = (a.yaw + turn * w + 180.0).rem_euclid(360.0) - 180.0;
        let flashed = if a.flashed > 0.0 && b.flashed <= a.flashed {
            (a.flashed - (t - a.t) as f32).max(b.flashed).max(0.0)
        } else {
            a.flashed
        };
        Some(WorldPlayerSample {
            t,
            feet: std::array::from_fn(|i| mix(a.feet[i], b.feet[i])),
            eye: mix(a.eye, b.eye),
            pitch: mix(a.pitch, b.pitch),
            yaw,
            alive: a.alive,
            health: a.health,
            flashed,
            weapon: a.weapon.clone(),
            primary_weapon: a.primary_weapon.clone(),
            utility: a.utility,
            scoped: a.scoped,
            fov: a.fov,
        })
    }

    fn validated(self) -> Result<Self, ControlError> {
        let invalid = |message: &str| ControlError::new("invalid_scene", message, false);
        if self.name.chars().count() > 64 {
            return Err(invalid("A scene player's name holds at most 64 characters."));
        }
        if self.samples.len() > MAX_SAMPLES {
            return Err(invalid("A scene player holds at most 8192 samples."));
        }
        let sample_ok = |s: &WorldPlayerSample| {
            s.feet.iter().chain([&s.t, &s.eye, &s.pitch, &s.yaw]).all(|v| v.is_finite())
                && (0.0..=MAX_START).contains(&s.t)
                && s.feet.iter().all(|v| v.abs() <= 65_536.0)
                && (0.0..=96.0).contains(&s.eye)
                && s.pitch.abs() <= 90.0
                && s.flashed.is_finite()
                && (0.0..=10.0).contains(&s.flashed)
                && s.weapon.as_ref().is_none_or(|w| w.chars().count() <= 64)
                && s.primary_weapon.as_ref().is_none_or(|w| w.chars().count() <= 64)
                && s.utility.valid()
                && s.fov.is_none_or(|f| f.is_finite() && (5.0..=120.0).contains(&f))
        };
        if !self.samples.iter().all(sample_ok) {
            return Err(invalid(
                "A scene player's samples are finite: t in 0–200 s, feet within ±65536, eye 0–96, pitch within ±90°, flashed 0–10 s, weapon/primary_weapon at most 64 characters, carried grenade counts 0–4, fov 5–120°.",
            ));
        }
        if self.samples.windows(2).any(|w| w[1].t <= w[0].t) {
            return Err(invalid("A scene player's samples are in strictly increasing time order."));
        }
        Ok(self)
    }
}

/// The bomb's state in a round (version 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BombState {
    Carried,
    Dropped,
    Planting,
    Planted,
    Defused,
    Exploded,
}

/// The bomb's position and state at one moment on the scene clock (version 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BombSample {
    /// Seconds on the scene's clock, 0–200.
    pub t: f64,
    /// Position in Hammer units (z up).
    pub pos: [f64; 3],
    pub state: BombState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Name of the CT actively defusing the bomb at this sample, when a defuse is in progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defuser: Option<String>,
    /// Total duration of the active defuse attempt in seconds (5.0 with kit, 10.0 without).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defuse_length: Option<f64>,
    /// Remaining seconds until the active defuse completes at this sample's time `t` (0–15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defuse_remaining: Option<f64>,
}

impl BombSample {
    /// Whether a CT is actively defusing the planted bomb at this sample.
    pub fn is_defusing(&self) -> bool {
        self.state == BombState::Planted && (self.defuse_remaining.is_some() || self.defuse_length.is_some() || self.defuser.is_some())
    }
}

/// The bomb's state at scene time `t`: interpolates `pos` while `Carried` (same carrier) or `Dropped` across intervals
/// of at most 2 s without teleports, otherwise snaps to the earlier sample and advances any active `defuse_remaining`
/// countdown smoothly with elapsed time. Clamps to the first/last sample outside the recorded span; returns `None` when
/// `samples` is empty or `t` is not finite.
pub fn bomb_at(samples: &[BombSample], t: f64) -> Option<BombSample> {
    if samples.is_empty() || !t.is_finite() {
        return None;
    }
    let advance_defuse = |mut sample: BombSample, query_t: f64| -> BombSample {
        if sample.state == BombState::Planted
            && query_t > sample.t
            && let Some(rem) = sample.defuse_remaining
        {
            sample.defuse_remaining = Some((rem - (query_t - sample.t)).max(0.0));
        }
        sample
    };
    let k = samples.partition_point(|s| s.t <= t);
    let (Some(a), Some(b)) = (samples.get(k.wrapping_sub(1)), samples.get(k)) else {
        let clamped = samples.get(k.saturating_sub(1).min(samples.len() - 1))?.clone();
        return Some(advance_defuse(clamped, t));
    };
    let dt = b.t - a.t;
    let continuous = a.state == b.state
        && matches!(a.state, BombState::Carried | BombState::Dropped)
        && a.carrier == b.carrier
        && dt <= 2.0
        && !is_teleport(a.pos, b.pos, dt);
    if !continuous {
        let mut out = advance_defuse(a.clone(), t);
        out.t = t;
        return Some(out);
    }
    let w = ((t - a.t) / dt.max(1e-9)).clamp(0.0, 1.0);
    let mix = |x: f64, y: f64| x + (y - x) * w;
    Some(BombSample {
        t,
        pos: std::array::from_fn(|i| mix(a.pos[i], b.pos[i])),
        state: a.state,
        carrier: a.carrier.clone(),
        site: a.site.clone(),
        defuser: None,
        defuse_length: None,
        defuse_remaining: None,
    })
}

fn validate_bomb(samples: &[BombSample]) -> Result<(), ControlError> {
    let invalid = |message: &str| ControlError::new("invalid_scene", message, false);
    if samples.len() > MAX_BOMB_SAMPLES {
        return Err(invalid("A scene holds at most 4096 bomb samples."));
    }
    let ok = |s: &BombSample| {
        s.t.is_finite()
            && (0.0..=MAX_START).contains(&s.t)
            && s.pos.iter().all(|v| v.is_finite() && v.abs() <= 65_536.0)
            && s.carrier.as_ref().is_none_or(|c| c.chars().count() <= 64)
            && s.site.as_ref().is_none_or(|site| site.chars().count() <= 32)
            && s.defuser.as_ref().is_none_or(|d| d.chars().count() <= 64)
            && s.defuse_length.is_none_or(|len| len.is_finite() && (1.0..=15.0).contains(&len))
            && s.defuse_remaining.is_none_or(|rem| rem.is_finite() && (0.0..=15.0).contains(&rem) && s.defuse_length.is_none_or(|len| rem <= len + 0.5))
    };
    if !samples.iter().all(ok) {
        return Err(invalid(
            "Bomb samples are finite: t in 0–200 s, pos within ±65536, carrier/defuser at most 64 characters, site at most 32 characters, defuse_length 1–15 s, defuse_remaining 0–15 s.",
        ));
    }
    if samples.windows(2).any(|w| w[1].t <= w[0].t) {
        return Err(invalid("Bomb samples are in strictly increasing time order."));
    }
    Ok(())
}

/// Round clock, scores, team names and bomb timer metadata (version 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoundMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    /// Round elapsed seconds at scene `t = 0.0` (default 0.0).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub clock_offset: f64,
    /// Total round clock duration in seconds (default 115.0).
    #[serde(default = "default_round_time", skip_serializing_if = "is_default_round_time")]
    pub round_time: f64,
    /// Scene clock seconds when the bomb was planted (may be negative if planted before scene `t = 0.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bomb_planted_at: Option<f64>,
    /// Bomb detonation timer in seconds (default 40.0).
    #[serde(default = "default_bomb_timer", skip_serializing_if = "is_default_bomb_timer")]
    pub bomb_timer: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_score: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ct_score: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ct_team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Default for RoundMeta {
    fn default() -> Self {
        Self {
            number: None,
            clock_offset: 0.0,
            round_time: default_round_time(),
            bomb_planted_at: None,
            bomb_timer: default_bomb_timer(),
            t_score: None,
            ct_score: None,
            t_team: None,
            ct_team: None,
            label: None,
        }
    }
}

impl RoundMeta {
    /// Seconds remaining on the round clock at scene time `t` (clamped at 0).
    pub fn round_remaining(&self, t: f64) -> f64 {
        (self.round_time - (self.clock_offset + t)).max(0.0)
    }

    /// Seconds remaining on the bomb timer at scene time `t`, once planted.
    pub fn bomb_remaining(&self, t: f64) -> Option<f64> {
        self.bomb_planted_at.filter(|&p| t >= p).map(|p| (self.bomb_timer - (t - p)).max(0.0))
    }

    fn validated(self) -> Result<Self, ControlError> {
        let invalid = |message: &str| ControlError::new("invalid_scene", message, false);
        if !self.clock_offset.is_finite() || !(-30.0..=MAX_START).contains(&self.clock_offset) {
            return Err(invalid("round.clock_offset must be finite and within -30–200 seconds."));
        }
        if !self.round_time.is_finite() || !(1.0..=600.0).contains(&self.round_time) {
            return Err(invalid("round.round_time must be finite and 1–600 seconds."));
        }
        if self.bomb_planted_at.is_some_and(|p| !p.is_finite() || p.abs() > MAX_START) {
            return Err(invalid("round.bomb_planted_at must be finite and within ±200 seconds."));
        }
        if !self.bomb_timer.is_finite() || !(1.0..=120.0).contains(&self.bomb_timer) {
            return Err(invalid("round.bomb_timer must be finite and 1–120 seconds."));
        }
        if self.t_team.as_ref().is_some_and(|s| s.chars().count() > 64)
            || self.ct_team.as_ref().is_some_and(|s| s.chars().count() > 64)
            || self.label.as_ref().is_some_and(|s| s.chars().count() > 120)
        {
            return Err(invalid("round team names hold at most 64 characters and round.label at most 120."));
        }
        Ok(self)
    }
}

/// A player kill recorded on the scene clock (version 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KillEvent {
    /// Seconds on the scene's clock, 0–200.
    pub t: f64,
    /// Killer's name, omitted on world/suicide/C4 deaths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacker: Option<String>,
    /// Killer's team, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacker_side: Option<Side>,
    /// Victim's name.
    pub victim: String,
    /// Victim's team, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim_side: Option<Side>,
    /// Short weapon name without `weapon_` prefix (e.g. `ak47`, `awp`, `m4a1_silencer`, `hegrenade`).
    pub weapon: String,
    /// Headshot kill flag.
    #[serde(default, skip_serializing_if = "is_false")]
    pub headshot: bool,
    /// Killed through smoke flag.
    #[serde(default, skip_serializing_if = "is_false")]
    pub thrusmoke: bool,
    /// Victim was flash-assisted by a teammate.
    #[serde(default, skip_serializing_if = "is_false")]
    pub assisted_flash: bool,
    /// Wallbang / surface penetration kill flag.
    #[serde(default, skip_serializing_if = "is_false")]
    pub penetrated: bool,
}

fn validate_kills(kills: &[KillEvent]) -> Result<(), ControlError> {
    let invalid = |message: &str| ControlError::new("invalid_scene", message, false);
    if kills.len() > MAX_KILLS {
        return Err(invalid("A scene holds at most 64 kill events."));
    }
    let ok = |k: &KillEvent| {
        k.t.is_finite()
            && (0.0..=MAX_START).contains(&k.t)
            && k.attacker.as_ref().is_none_or(|a| a.chars().count() <= 64)
            && !k.victim.is_empty()
            && k.victim.chars().count() <= 64
            && !k.weapon.is_empty()
            && k.weapon.chars().count() <= 48
    };
    if !kills.iter().all(ok) {
        return Err(invalid(
            "Kill events must be finite: t in 0–200 s, attacker at most 64 chars, victim 1–64 chars, weapon 1–48 chars.",
        ));
    }
    if kills.windows(2).any(|w| w[1].t < w[0].t) {
        return Err(invalid("Kill events must be in non-decreasing time order."));
    }
    Ok(())
}

/// A gunfire shot recorded for 3D bullet tracer visualization (version 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShotEvent {
    /// Seconds on the scene's clock, 0–200.
    pub t: f64,
    /// Eye / muzzle origin in Hammer units (z up).
    pub origin: [f64; 3],
    /// Impact point or aim-ray endpoint in Hammer units (z up).
    pub target: [f64; 3],
    /// Shooter's team (`t` or `ct`).
    pub side: Side,
    /// Short weapon name without `weapon_` prefix (e.g. `ak47`, `awp`, `m4a1_silencer`).
    pub weapon: String,
}

fn validate_shots(shots: &[ShotEvent]) -> Result<(), ControlError> {
    let invalid = |message: &str| ControlError::new("invalid_scene", message, false);
    if shots.len() > MAX_SHOTS {
        return Err(invalid("A scene holds at most 2048 shot events."));
    }
    let ok = |s: &ShotEvent| {
        s.t.is_finite()
            && (0.0..=MAX_START).contains(&s.t)
            && s.origin.iter().chain(&s.target).all(|v| v.is_finite() && v.abs() <= 65_536.0)
            && !s.weapon.is_empty()
            && s.weapon.chars().count() <= 48
    };
    if !shots.iter().all(ok) {
        return Err(invalid(
            "Shot events must be finite: t in 0–200 s, origin/target within ±65536, weapon 1–48 chars.",
        ));
    }
    if shots.windows(2).any(|w| w[1].t < w[0].t) {
        return Err(invalid("Shot events must be in non-decreasing time order."));
    }
    Ok(())
}

/// A lightweight 3D teaching annotation placed in a Scene v3 world (version 3).
///
/// Coordinates are Hammer units (z up); optional `start` / `end` define an inclusive scene-clock visibility window in
/// seconds (0–200). RGB `color` defaults to coaching gold (`[255, 215, 65]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Annotation {
    /// A 3D ruler or segment between `from` and `to`, with optional arrowhead, midpoint label, and wall/smoke X-ray.
    Line {
        from: [f64; 3],
        to: [f64; 3],
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        arrow_head: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        xray: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<f64>,
        #[serde(default = "default_annotation_color", skip_serializing_if = "is_default_annotation_color")]
        color: [u8; 3],
    },
    /// A 3D directional arrow from `from` to `to` (`arrow_head` defaults to `true`), with optional label and X-ray.
    Arrow {
        from: [f64; 3],
        to: [f64; 3],
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        arrow_head: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        xray: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<f64>,
        #[serde(default = "default_annotation_color", skip_serializing_if = "is_default_annotation_color")]
        color: [u8; 3],
    },
    /// A horizontal ground ring centered at `center` with `radius` Hammer units, optional label, and optional X-ray.
    Ring {
        center: [f64; 3],
        radius: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        xray: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<f64>,
        #[serde(default = "default_annotation_color", skip_serializing_if = "is_default_annotation_color")]
        color: [u8; 3],
    },
    /// A floating world-space callout pill projected onto the HUD at `pos`.
    Label {
        pos: [f64; 3],
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<f64>,
        #[serde(default = "default_annotation_color", skip_serializing_if = "is_default_annotation_color")]
        color: [u8; 3],
    },
}

impl Annotation {
    /// The optional `[start, end]` visibility window on the scene clock, in seconds.
    pub fn window(&self) -> (Option<f64>, Option<f64>) {
        match *self {
            Annotation::Line { start, end, .. }
            | Annotation::Arrow { start, end, .. }
            | Annotation::Ring { start, end, .. }
            | Annotation::Label { start, end, .. } => (start, end),
        }
    }

    /// Whether this annotation is visible at scene time `t` (inclusive bounds; always `false` for non-finite `t`).
    pub fn visible_at(&self, t: f64) -> bool {
        if !t.is_finite() {
            return false;
        }
        let (start, end) = self.window();
        start.is_none_or(|s| t >= s) && end.is_none_or(|e| t <= e)
    }

    /// The annotation's sRGB color.
    pub fn color(&self) -> [u8; 3] {
        match *self {
            Annotation::Line { color, .. }
            | Annotation::Arrow { color, .. }
            | Annotation::Ring { color, .. }
            | Annotation::Label { color, .. } => color,
        }
    }

    /// World-space anchor point, non-empty text, and color for HUD label projection, when this annotation carries text.
    pub fn label_anchor(&self) -> Option<([f64; 3], &str, [u8; 3])> {
        match self {
            Annotation::Line { from, to, label: Some(text), color, .. }
            | Annotation::Arrow { from, to, label: Some(text), color, .. }
                if !text.trim().is_empty() =>
            {
                let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5, (from[2] + to[2]) * 0.5 + 10.0];
                Some((mid, text.as_str(), *color))
            }
            Annotation::Ring { center, label: Some(text), color, .. } if !text.trim().is_empty() => {
                Some(([center[0], center[1], center[2] + 14.0], text.as_str(), *color))
            }
            Annotation::Label { pos, text, color, .. } if !text.trim().is_empty() => Some((*pos, text.as_str(), *color)),
            _ => None,
        }
    }

    pub fn validated(self) -> Result<Self, ControlError> {
        let invalid = |message: &str| ControlError::new("invalid_scene", message, false);
        let pos_ok = |p: [f64; 3]| p.iter().all(|v| v.is_finite() && v.abs() <= 65_536.0);
        let (start, end) = self.window();
        if start.is_some_and(|s| !s.is_finite() || !(0.0..=MAX_START).contains(&s))
            || end.is_some_and(|e| !e.is_finite() || !(0.0..=MAX_START).contains(&e))
        {
            return Err(invalid("An annotation's start and end must be finite and within 0–200 seconds."));
        }
        if let (Some(s), Some(e)) = (start, end)
            && e < s
        {
            return Err(invalid("An annotation's end must be greater than or equal to its start."));
        }
        match &self {
            Annotation::Line { from, to, label, .. } | Annotation::Arrow { from, to, label, .. } => {
                if !pos_ok(*from) || !pos_ok(*to) {
                    return Err(invalid("Annotation line/arrow endpoints must be finite and within ±65536 units."));
                }
                let dx = to[0] - from[0];
                let dy = to[1] - from[1];
                let dz = to[2] - from[2];
                if dx * dx + dy * dy + dz * dz < 1e-4 {
                    return Err(invalid("Annotation line/arrow endpoints must be distinct."));
                }
                if label.as_ref().is_some_and(|l| l.chars().count() > 120) {
                    return Err(invalid("An annotation label holds at most 120 characters."));
                }
            }
            Annotation::Ring { center, radius, label, .. } => {
                if !pos_ok(*center) {
                    return Err(invalid("Annotation ring center must be finite and within ±65536 units."));
                }
                if !radius.is_finite() || !(MIN_ANNOTATION_RADIUS..=MAX_ANNOTATION_RADIUS).contains(radius) {
                    return Err(invalid("Annotation ring radius must be finite and 1–4096 units."));
                }
                if label.as_ref().is_some_and(|l| l.chars().count() > 120) {
                    return Err(invalid("An annotation label holds at most 120 characters."));
                }
            }
            Annotation::Label { pos, text, .. } => {
                if !pos_ok(*pos) {
                    return Err(invalid("Annotation label pos must be finite and within ±65536 units."));
                }
                if text.trim().is_empty() || text.chars().count() > 120 {
                    return Err(invalid("Annotation label text must be non-empty and at most 120 characters."));
                }
            }
        }
        Ok(self)
    }
}

/// A player around a throw, as another application recorded them: where they stood and looked from some seconds before
/// the throw until some seconds after the grenade went off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlayerTrack {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// The grenade's recorded flight, a row a moment: `[t, x, y, z]`, seconds from leaving the hand and where it was,
    /// in time order from 0, ending where it went off. With two rows or more the grenade is drawn along it and what it
    /// leaves grows from its end; without, the throw is simulated from its technique.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flight: Vec<[f64; 4]>,
    /// What the player has in the hand, a row a change, in time order: from `t` (seconds from the grenade leaving the
    /// hand) on, the item of that name. The first-person view draws it in the player's hands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<Held>,
    /// The player's gloves, by the game's name for them (`sporty_gloves`, `slick_gloves`, …); the side's own without.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gloves: Option<String>,
    /// How the player has the game draw their hands (`viewmodel_fov`, `viewmodel_offset_x/y/z`); the game's defaults
    /// without.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewmodel: Option<ViewModel>,
    /// In time order, at most 8192.
    pub samples: Vec<PlayerSample>,
}

/// What a player has in the hand from a moment on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Held {
    /// Seconds from the grenade leaving the hand.
    pub t: f64,
    /// The game's name for the item, without `weapon_`: `smokegrenade`, `flashbang`, `hegrenade`, `molotov`,
    /// `incgrenade`, `decoy`, `ak47`, `m4a1_silencer`, `usp_silencer`, `knife`, `knife_t`, `knife_karambit`, `c4`, …
    pub item: String,
}

/// A player's view model settings, as the game's console has them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewModel {
    /// `viewmodel_fov`: 54–68.
    pub fov: f64,
    /// `viewmodel_offset_x`, `_y`, `_z`.
    pub offset: [f64; 3],
}

impl Default for ViewModel {
    /// The game's own.
    fn default() -> Self {
        Self { fov: 60.0, offset: [1.0, 1.0, -1.0] }
    }
}

impl PlayerTrack {
    /// What the player has in the hand `t` seconds from the grenade leaving it.
    pub fn holding(&self, t: f64) -> Option<&Held> {
        self.held.iter().rev().find(|h| h.t <= t).or(self.held.first())
    }

    /// The seconds the track covers, from the grenade leaving the hand: its first and last samples'.
    pub fn span(&self) -> Option<(f64, f64)> {
        Some((self.samples.first()?.t, self.samples.last()?.t))
    }

    /// The player `t` seconds from the grenade leaving the hand: between two samples, on the line between them (the yaw
    /// the short way round), holding what the earlier one holds; before the first or after the last, that one.
    pub fn at(&self, t: f64) -> Option<PlayerSample> {
        let k = self.samples.partition_point(|s| s.t <= t);
        let (Some(a), Some(b)) = (self.samples.get(k.wrapping_sub(1)), self.samples.get(k)) else {
            return self.samples.get(k.saturating_sub(1).min(self.samples.len().saturating_sub(1))).cloned();
        };
        let w = ((t - a.t) / (b.t - a.t).max(1e-9)).clamp(0.0, 1.0);
        let mix = |x: f64, y: f64| x + (y - x) * w;
        let turn = (b.yaw - a.yaw + 540.0).rem_euclid(360.0) - 180.0;
        Some(PlayerSample { t, feet: std::array::from_fn(|i| mix(a.feet[i], b.feet[i])), eye: mix(a.eye, b.eye), pitch: mix(a.pitch, b.pitch), yaw: a.yaw + turn * w, inputs: a.inputs.clone() })
    }

    fn validated(self) -> Result<Self, ControlError> {
        let invalid = |message: &str| ControlError::new("invalid_throw", message, false);
        if self.samples.is_empty() || self.samples.len() > MAX_SAMPLES {
            return Err(invalid("A player's track holds 1 to 8192 samples."));
        }
        let finite = |s: &PlayerSample| s.feet.iter().chain([&s.t, &s.eye, &s.pitch, &s.yaw]).all(|v| v.is_finite());
        if !self.samples.iter().all(|s| finite(s) && s.t.abs() <= MAX_START && s.feet.iter().all(|v| v.abs() <= 65_536.0) && (0.0..=96.0).contains(&s.eye) && s.pitch.abs() <= 90.0) {
            return Err(invalid("A track's samples are finite: t within ±200 s, feet within ±65536, the eye 0–96 above them, pitch within ±90°."));
        }
        if self.samples.windows(2).any(|w| w[1].t <= w[0].t) {
            return Err(invalid("A track's samples are in time order."));
        }
        if self.flight.len() > MAX_SAMPLES || self.flight.iter().flatten().any(|v| !v.is_finite() || v.abs() > 65_536.0) || self.flight.first().is_some_and(|f| f[0] < 0.0) || self.flight.iter().any(|f| f[0] > MAX_START) || self.flight.windows(2).any(|w| w[1][0] <= w[0][0]) {
            return Err(invalid("A track's flight is at most 8192 rows of [t, x, y, z], finite, in time order from 0 to at most 200 s."));
        }
        let named = |s: &str| !s.is_empty() && s.len() <= 48 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if self.held.len() > 256 || !self.held.iter().all(|h| h.t.is_finite() && h.t.abs() <= MAX_START && named(&h.item)) || self.held.windows(2).any(|w| w[1].t <= w[0].t) || self.gloves.as_deref().is_some_and(|g| !named(g)) {
            return Err(invalid("A track's held items are at most 256 rows in time order, each item (and the gloves) a name of a-z, 0-9 and _."));
        }
        if self.viewmodel.is_some_and(|v| !(40.0..=90.0).contains(&v.fov) || v.offset.iter().any(|o| !o.is_finite() || o.abs() > 10.0)) {
            return Err(invalid("A view model's fov is 40–90 and its offsets within ±10."));
        }
        if self.name.as_ref().is_some_and(|n| n.chars().count() > 64) {
            return Err(invalid("A player's name holds at most 64 characters."));
        }
        Ok(self)
    }
}

/// One throw placed in a scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneThrow {
    pub grenade: Grenade,
    /// The player's feet in Hammer units (z up); for a jump-throw, where they take off.
    pub feet: [f64; 3],
    /// Degrees, positive looking down; within ±89.
    pub pitch: f64,
    /// Degrees.
    pub yaw: f64,
    #[serde(default)]
    pub crouch: bool,
    #[serde(default)]
    pub movement: Movement,
    #[serde(default)]
    pub click: Click,
    /// The player's horizontal speed along the view as they let go, units a second (negative backwards), when it is not
    /// the movement's own (0 standing and for a jump-throw, 127.4 walking, 245 running). A jump-throw with forward
    /// held is 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// Seconds on the scene's clock when the throw begins, 0–200.
    #[serde(default)]
    pub start: f64,
    /// The author's name for the throw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The player around the throw, as recorded (version 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerTrack>,
    /// The throwing team (`t` or `ct`), for CS2-style T/CT smoke tinting even without a `player` track (version 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Optional override for how long the smoke or fire effect lasts in seconds after detonation, 0–60 (version 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_duration: Option<f64>,
    /// Whether a molotov/incendiary ignites a ground fire on detonation; defaults to true when omitted (version 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignites: Option<bool>,
}

impl SceneThrow {
    pub fn new(grenade: Grenade, feet: [f64; 3], pitch: f64, yaw: f64) -> Self {
        Self {
            grenade,
            feet,
            pitch,
            yaw,
            crouch: false,
            movement: Movement::Stand,
            click: Click::Left,
            speed: None,
            start: 0.0,
            label: None,
            player: None,
            side: None,
            effect_duration: None,
            ignites: None,
        }
    }

    /// The throwing side, preferring `self.side` and falling back to `self.player.side`.
    pub fn effective_side(&self) -> Option<Side> {
        self.side.or_else(|| self.player.as_ref().and_then(|p| p.side))
    }

    /// Whether a molotov/incendiary ignites a ground fire (defaults to `true` when `ignites` is `None`).
    pub fn ignites_ground(&self) -> bool {
        self.ignites.unwrap_or(true)
    }

    /// The throw with its yaw in [-180, 180), or why it cannot be thrown.
    pub fn validated(mut self) -> Result<Self, ControlError> {
        let invalid = |message: &str| ControlError::new("invalid_throw", message, false);
        if !self.feet.iter().chain([&self.pitch, &self.yaw, &self.start]).all(|v| v.is_finite()) {
            return Err(invalid("Throw values must be finite numbers."));
        }
        if self.feet.iter().any(|v| v.abs() > 65_536.0) {
            return Err(invalid("Feet must be within ±65536 units."));
        }
        if !(-89.0..=89.0).contains(&self.pitch) {
            return Err(invalid("Pitch must be within ±89°."));
        }
        if self.speed.is_some_and(|s| !s.is_finite() || s.abs() > MAX_SPEED) {
            return Err(invalid("Speed must be a number of units a second within ±260."));
        }
        if !(0.0..=MAX_START).contains(&self.start) {
            return Err(invalid("Start must be 0–200 seconds."));
        }
        if self.effect_duration.is_some_and(|d| !d.is_finite() || !(0.0..=MAX_EFFECT_DURATION).contains(&d)) {
            return Err(invalid("effect_duration must be finite and 0–60 seconds."));
        }
        if self.label.as_ref().is_some_and(|l| l.chars().count() > 120) {
            return Err(invalid("A label holds at most 120 characters."));
        }
        self.yaw = (self.yaw + 180.0).rem_euclid(360.0) - 180.0;
        self.player = self.player.map(PlayerTrack::validated).transpose()?;
        Ok(self)
    }
}

/// The spot and view a CS2 console string puts a player in: `setpos x y z; setang pitch yaw roll`, as `getpos` prints
/// it and lineup sites post it: either order, with or without the roll, with or without semicolons, `setpos_exact` too,
/// other words around it ignored.
pub fn parse_console(text: &str) -> Result<([f64; 3], f64, f64), ControlError> {
    let invalid = |message: String| ControlError::new("invalid_console", message, false);
    let words: Vec<String> = text.split(|c: char| c.is_whitespace() || c == ';' || c == ',' || c == '"').filter(|w| !w.is_empty()).map(str::to_ascii_lowercase).collect();
    let numbers_after = |k: usize| -> Vec<f64> { words[k + 1..].iter().map_while(|w| w.parse::<f64>().ok()).collect() };
    let (mut feet, mut angles) = (None, None);
    for (k, word) in words.iter().enumerate() {
        let numbers = numbers_after(k);
        match word.as_str() {
            "setpos" | "setpos_exact" => match numbers.as_slice() {
                [x, y, z, ..] => feet = Some([*x, *y, *z]),
                _ => return Err(invalid(format!("`{word}` needs three numbers (x y z), in {text:?}."))),
            },
            "setang" | "setang_exact" => match numbers.as_slice() {
                [pitch, yaw, ..] => angles = Some((*pitch, *yaw)),
                _ => return Err(invalid(format!("`{word}` needs two numbers (pitch yaw), in {text:?}."))),
            },
            _ => {}
        }
    }
    match (feet, angles) {
        (Some(feet), Some((pitch, yaw))) => Ok((feet, pitch, yaw)),
        _ => Err(invalid(format!("A lineup needs both `setpos x y z` and `setang pitch yaw`; found {}{} in {text:?}.", if feet.is_some() { "setpos" } else { "no setpos" }, if angles.is_some() { " and setang" } else { " and no setang" }))),
    }
}

impl Grenade {
    /// A grenade as people name it: smoke, flash(bang), he / frag / hegrenade, molotov / molly, incendiary / inc,
    /// decoy, in any case.
    pub fn parse(name: &str) -> Option<Self> {
        let n: String = name.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        Some(match n.as_str() {
            "smoke" | "smokegrenade" | "smokes" => Grenade::Smoke,
            "flash" | "flashbang" | "flashes" | "popflash" => Grenade::Flash,
            "he" | "hegrenade" | "frag" | "grenade" | "nade" => Grenade::He,
            "molotov" | "molly" | "molo" | "molotovs" | "mollies" => Grenade::Molotov,
            "incendiary" | "inc" | "incgrenade" | "incendiarygrenade" | "incen" => Grenade::Incendiary,
            "decoy" | "decoygrenade" => Grenade::Decoy,
            _ => return None,
        })
    }
}

/// How a lineup is thrown, read from the words people use: "jumpthrow", "jump throw", "run jumpthrow", "running
/// jump throw", "walk", "run", "standing", "crouch" / "duck", "left click" / "lmb", "right click" / "rmb", "middle",
/// "both" / "lmb+rmb". "W" or "forward" with a jump-throw and no run is a jump-throw from a standstill with forward
/// held: it drifts at the air's 30 units a second (S35). Words it does not know are left alone; what it found is said
/// in `understood`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Technique {
    pub movement: Movement,
    pub click: Click,
    pub crouch: bool,
    /// The speed along the view the words give, when it is not the movement's own.
    pub speed: Option<f64>,
    /// The words it read, in order.
    pub understood: Vec<String>,
}

impl Technique {
    pub fn parse(text: &str) -> Self {
        let t = text.to_ascii_lowercase().replace(['-', '_', '+', '/', '(', ')', ',', ';', '.'], " ");
        let words: Vec<&str> = t.split_whitespace().collect();
        let has = |w: &[&str]| words.iter().any(|x| w.contains(x));
        let joined = words.join(" ");
        let jump = has(&["jumpthrow", "jumpthrown", "jt", "jumpbind"]) || joined.contains("jump throw") || has(&["jump"]);
        let forward = has(&["w", "forward", "moving"]);
        let run = has(&["run", "running", "runthrow", "runjumpthrow"]) || joined.contains("run jump") || (forward && !jump);
        let walk = has(&["walk", "walking", "shift"]);
        let mut understood = Vec::new();
        let movement = match (jump || has(&["runjumpthrow"]), run || has(&["runjumpthrow"]), walk) {
            (true, true, _) => Movement::RunJumpthrow,
            (true, false, _) => Movement::Jumpthrow,
            (false, true, _) => Movement::Run,
            (false, false, true) => Movement::Walk,
            _ => Movement::Stand,
        };
        if movement != Movement::Stand || has(&["stand", "standing", "still"]) {
            understood.push(movement.name().to_string());
        }
        let speed = (movement == Movement::Jumpthrow && forward).then_some(AIR_FORWARD);
        if speed.is_some() {
            understood.push("forward held (30 u/s)".into());
        }
        let left = has(&["left", "lmb", "m1", "mouse1", "attack", "full", "long"]);
        let right = has(&["right", "rmb", "m2", "mouse2", "attack2", "underhand", "lob", "short"]);
        let click = if has(&["middle", "both", "medium", "mid"]) || (left && right) {
            Click::Middle
        } else if right {
            Click::Right
        } else {
            Click::Left
        };
        if left || right || has(&["middle", "both", "medium", "mid"]) {
            understood.push(format!("{} click", click.name()));
        }
        let crouch = has(&["crouch", "crouched", "crouching", "duck", "ducked", "ducking", "ctrl"]);
        if crouch {
            understood.push("crouch".into());
        }
        Self { movement, click, crouch, speed, understood }
    }
}

/// A lineup as people post it online, for one call: the map, the grenade, the console line (`setpos …; setang …`),
/// and how it is thrown, in words or as fields (fields win over words).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LineupInput {
    /// The map: de_mirage, or just mirage.
    pub map: String,
    /// smoke, flash, he, molotov (molly), incendiary (inc), decoy.
    pub grenade: String,
    /// The lineup's console line, as posted: `setpos 1296.00 32.00 -167.97; setang -28.89 -166.00 0` (semicolons,
    /// roll and `_exact` optional; other words around it are ignored, and technique words in it are read too).
    pub lineup: String,
    /// How it is thrown, in words: "jumpthrow", "run jumpthrow", "walk", "crouch", "right click", "middle click",
    /// "jumpthrow + left click"… Standing, left click, not crouched when nothing says otherwise.
    #[serde(default)]
    pub technique: Option<String>,
    #[serde(default)]
    pub movement: Option<Movement>,
    #[serde(default)]
    pub click: Option<Click>,
    #[serde(default)]
    pub crouch: Option<bool>,
    /// The player's speed along the view as they let go, units a second, when it is not the movement's own.
    #[serde(default)]
    pub speed: Option<f64>,
}

impl LineupInput {
    /// The map's ID and the throw, with the technique as it was read.
    pub fn throw(&self) -> Result<(String, SceneThrow, Technique), ControlError> {
        let map = if self.map.starts_with("de_") || self.map.starts_with("cs_") || self.map.starts_with("ar_") { self.map.to_ascii_lowercase() } else { format!("de_{}", self.map.to_ascii_lowercase()) };
        validate_map_id(&map)?;
        let grenade = Grenade::parse(&self.grenade).ok_or_else(|| ControlError::new("invalid_grenade", format!("Not a grenade: {:?}. Use smoke, flash, he, molotov, incendiary or decoy.", self.grenade), false))?;
        let (feet, pitch, yaw) = parse_console(&self.lineup)?;
        let mut technique = Technique::parse(&format!("{} {}", self.technique.as_deref().unwrap_or_default(), strip_console(&self.lineup)));
        if let Some(m) = self.movement {
            technique.movement = m;
        }
        if let Some(c) = self.click {
            technique.click = c;
        }
        if let Some(c) = self.crouch {
            technique.crouch = c;
        }
        if self.movement.is_some_and(|m| m != Movement::Jumpthrow) {
            technique.speed = None;
        }
        if let Some(s) = self.speed {
            technique.speed = Some(s);
        }
        let throw = SceneThrow {
            crouch: technique.crouch,
            movement: technique.movement,
            click: technique.click,
            speed: technique.speed,
            ..SceneThrow::new(grenade, feet, pitch, yaw)
        }
        .validated()?;
        Ok((map, throw, technique))
    }
}

/// A lineup line without its commands and numbers, for its technique words.
fn strip_console(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c == ';').filter(|w| !w.is_empty() && w.parse::<f64>().is_err() && !w.to_ascii_lowercase().starts_with("set")).collect::<Vec<_>>().join(" ")
}

/// A throw as an agent or another application gives it: the grenade, the spot and view either as a CS2 console string
/// (`setpos …; setang …`) or as feet, pitch and yaw, and how it is thrown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThrowInput {
    pub grenade: Grenade,
    /// `setpos x y z; setang pitch yaw 0`, as CS2's console takes it: the player's feet and view. Give this, or feet,
    /// pitch and yaw.
    #[serde(default)]
    pub console: Option<String>,
    /// The player's feet in Hammer units (Z up), as `setpos` takes them.
    #[serde(default)]
    pub feet: Option<[f64; 3]>,
    /// Degrees, positive looking down, as `setang` takes it.
    #[serde(default)]
    pub pitch: Option<f64>,
    #[serde(default)]
    pub yaw: Option<f64>,
    /// Crouched as it is thrown.
    #[serde(default)]
    pub crouch: bool,
    /// stand (default), walk, run, jumpthrow, run_jumpthrow.
    #[serde(default)]
    pub movement: Movement,
    /// left (default: a full throw), middle (both buttons: medium), right (an underhand lob).
    #[serde(default)]
    pub click: Click,
    /// The player's horizontal speed along the view as they let go (units a second), when it is not the movement's own.
    /// Leave it out for a still jump-throw; 30 for a jump-throw with forward (W) held as they jump.
    #[serde(default)]
    pub speed: Option<f64>,
    /// Seconds on the scene's clock when the throw begins (0–200, default 0).
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub label: Option<String>,
    /// The player around the throw, as another application recorded them (a scene file's `player`).
    #[serde(default)]
    pub player: Option<PlayerTrack>,
    /// The throwing team (`t` or `ct`), for team-tinted smokes even without a `player` track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Optional override for how long the smoke or fire effect lasts in seconds after detonation (0–60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_duration: Option<f64>,
    /// Whether a molotov/incendiary ignites a ground fire on detonation (default true when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignites: Option<bool>,
}

impl ThrowInput {
    /// The scene's throw, or why it cannot be one.
    pub fn throw(self) -> Result<SceneThrow, ControlError> {
        let (feet, pitch, yaw) = match (&self.console, self.feet, self.pitch, self.yaw) {
            (Some(text), None, None, None) => parse_console(text)?,
            (None, Some(feet), Some(pitch), Some(yaw)) => (feet, pitch, yaw),
            _ => return Err(ControlError::new("invalid_throw", "Give the spot as `console` (setpos …; setang …) or as feet, pitch and yaw, not both.", false)),
        };
        SceneThrow {
            grenade: self.grenade,
            feet,
            pitch,
            yaw,
            crouch: self.crouch,
            movement: self.movement,
            click: self.click,
            speed: self.speed,
            start: self.start,
            label: self.label,
            player: self.player,
            side: self.side,
            effect_duration: self.effect_duration,
            ignites: self.ignites,
        }
        .validated()
    }
}

impl From<SceneThrow> for ThrowInput {
    fn from(t: SceneThrow) -> Self {
        Self {
            grenade: t.grenade,
            console: None,
            feet: Some(t.feet),
            pitch: Some(t.pitch),
            yaw: Some(t.yaw),
            crouch: t.crouch,
            movement: t.movement,
            click: t.click,
            speed: t.speed,
            start: t.start,
            label: t.label,
            player: t.player,
            side: t.side,
            effect_duration: t.effect_duration,
            ignites: t.ignites,
        }
    }
}

/// A scene as an agent gives it: a map and throws, each a [`ThrowInput`] (a scene file reads as one too).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneInput {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub version: Option<u32>,
    /// A map ID such as de_mirage.
    pub map: String,
    #[serde(default)]
    pub throws: Vec<ThrowInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<ScenePlayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bomb: Vec<BombSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<RoundMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kills: Vec<KillEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shots: Vec<ShotEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<Annotation>,
}

impl SceneInput {
    pub fn scene(self) -> Result<Scene, ControlError> {
        let throws = self.throws.into_iter().map(ThrowInput::throw).collect::<Result<Vec<_>, _>>()?;
        Scene {
            format: self.format.unwrap_or_else(format),
            version: self.version.unwrap_or(VERSION),
            map: self.map,
            throws,
            players: self.players,
            bomb: self.bomb,
            round: self.round,
            kills: self.kills,
            shots: self.shots,
            annotations: self.annotations,
        }
        .validated()
    }
}

/// A point of a flight: seconds on the scene's clock, and where.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlightPoint {
    pub t: f64,
    pub at: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<[f64; 3]>,
}

/// What a throw did, as the simulator worked it out. Times are seconds on the scene's clock; positions Hammer units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThrowReport {
    /// The throw's index in the scene.
    pub throw: usize,
    pub grenade: Grenade,
    pub start: f64,
    /// When and where it leaves the hand, and its velocity then (units a second).
    pub release: FlightPoint,
    pub velocity: [f64; 3],
    /// Every time it hits something, with the surface's normal.
    pub bounces: Vec<FlightPoint>,
    /// Where it first comes down on a floor (a surface facing up), if it does before it goes off.
    pub landing: Option<FlightPoint>,
    /// When and where it goes off (a flash or HE in the air has no surface).
    pub detonation: FlightPoint,
    /// Seconds from the release to the detonation.
    pub flight_seconds: f64,
    /// How long what it leaves lasts after it goes off, and where a camera should look at it.
    pub effect_seconds: f64,
    pub effect_focus: [f64; 3],
    pub smoke_voxels: Option<usize>,
    pub fire_flames: Option<usize>,
    /// The console commands that put a player in this throw's spot and view.
    pub practice: String,
    /// The flight is its player track's recorded one, not simulated (its bounces are read off the recording's turns).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recorded: bool,
    /// How long the simulation took (ms).
    pub ms: f64,
}

/// A map and the throws placed on it (plus optional mid-round players, bomb, and round metadata).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    /// Always "nades-sandbox-scene".
    #[serde(default = "format")]
    pub format: String,
    /// The format's version: 3 (1 has no player tracks; 2 has no world players/bomb/round).
    #[serde(default = "version")]
    pub version: u32,
    /// A map ID such as de_mirage.
    pub map: String,
    #[serde(default)]
    pub throws: Vec<SceneThrow>,
    /// World players tracked across the scene (version 3, at most 16).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<ScenePlayer>,
    /// Bomb position and state samples (version 3, at most 4096).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bomb: Vec<BombSample>,
    /// Round clock, scores, team names and bomb timer metadata (version 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<RoundMeta>,
    /// Player kills recorded in the scene (version 3, at most 64).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kills: Vec<KillEvent>,
    /// Gunfire shots for 3D bullet tracer visualization (version 3, at most 2048).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shots: Vec<ShotEvent>,
    /// Optional 3D tactical teaching annotations (version 3, at most 64).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<Annotation>,
}

fn format() -> String {
    FORMAT.into()
}

fn version() -> u32 {
    VERSION
}

impl Scene {
    pub fn new(map: &str) -> Self {
        Self {
            format: FORMAT.into(),
            version: VERSION,
            map: map.into(),
            throws: Vec::new(),
            players: Vec::new(),
            bomb: Vec::new(),
            round: None,
            kills: Vec::new(),
            shots: Vec::new(),
            annotations: Vec::new(),
        }
    }

    /// The scene with every throw, player, bomb sample, kill, shot, round metadata and annotation checked, or why it cannot be shown.
    pub fn validated(mut self) -> Result<Self, ControlError> {
        let invalid = |message: String| ControlError::new("invalid_scene", message, false);
        if self.format != FORMAT {
            return Err(invalid(format!("Not a scene file: format is {:?}, not {FORMAT:?}.", self.format)));
        }
        if self.version == 0 || self.version > VERSION {
            return Err(invalid(format!("Scene version {} is not one this build reads (1 to {VERSION}).", self.version)));
        }
        validate_map_id(&self.map)?;
        if self.throws.len() > MAX_THROWS {
            return Err(invalid(format!("A scene holds at most {MAX_THROWS} throws.")));
        }
        if self.players.len() > MAX_PLAYERS {
            return Err(invalid(format!("A scene holds at most {MAX_PLAYERS} players.")));
        }
        if self.annotations.len() > MAX_ANNOTATIONS {
            return Err(invalid(format!("A scene holds at most {MAX_ANNOTATIONS} annotations.")));
        }
        self.throws = self.throws.into_iter().map(SceneThrow::validated).collect::<Result<_, _>>()?;
        self.players = self.players.into_iter().map(ScenePlayer::validated).collect::<Result<_, _>>()?;
        validate_bomb(&self.bomb)?;
        validate_kills(&self.kills)?;
        validate_shots(&self.shots)?;
        self.round = self.round.map(RoundMeta::validated).transpose()?;
        self.annotations = self.annotations.into_iter().map(Annotation::validated).collect::<Result<_, _>>()?;
        self.version = VERSION;
        Ok(self)
    }

    /// Reads a scene file's text.
    pub fn parse(text: &str) -> Result<Self, ControlError> {
        let scene: Scene = serde_json::from_str(text).map_err(|e| ControlError::new("invalid_scene", format!("Not a scene file: {e}"), false))?;
        scene.validated()
    }

    /// The scene file's text.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a scene serializes")
    }

    /// When the scene's last throw begins.
    pub fn last_start(&self) -> f64 {
        self.throws.iter().map(|t| t.start).fold(0.0, f64::max)
    }

    /// Resolves `target` (zero-based index or player name) to an index in [`Scene::players`].
    pub fn resolve_player(&self, target: &PlayerRef) -> Result<usize, ControlError> {
        resolve_player_in(&self.players, target)
    }

    /// Resolves a CLI / user-facing player string (`<name|idx>`) to an index in [`Scene::players`].
    /// Checks exact name match (including numeric names like `"910"`) before numeric index parsing,
    /// then falls back to unique case-insensitive substring match.
    pub fn resolve_player_str(&self, raw: &str) -> Result<usize, ControlError> {
        resolve_player_str_in(&self.players, raw)
    }

    /// Convenience lookup returning `Some(idx)` when `target` resolves cleanly in [`Scene::players`].
    pub fn find_player(&self, target: &PlayerRef) -> Option<usize> {
        self.resolve_player(target).ok()
    }
}

/// Identifies a player in [`Scene::players`] either by zero-based index or by player name
/// (exact match, case-insensitive exact match, or unique case-insensitive substring match).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PlayerRef {
    Index(usize),
    Name(String),
}

impl std::fmt::Display for PlayerRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlayerRef::Index(i) => write!(f, "{i}"),
            PlayerRef::Name(s) => f.write_str(s),
        }
    }
}

fn format_available_players(players: &[ScenePlayer]) -> String {
    if players.is_empty() {
        return "none".to_string();
    }
    players
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{i}:{}", p.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolves `target` against `players` to a zero-based index.
pub fn resolve_player_in(players: &[ScenePlayer], target: &PlayerRef) -> Result<usize, ControlError> {
    let invalid = |message: String| ControlError::new("invalid_player", message, false);
    if players.is_empty() {
        return Err(invalid("The scene has no `players` to spectate.".into()));
    }
    match target {
        PlayerRef::Index(idx) => {
            if *idx < players.len() {
                Ok(*idx)
            } else {
                Err(invalid(format!(
                    "Player index {idx} is out of range (scene has {} players: {}).",
                    players.len(),
                    format_available_players(players)
                )))
            }
        }
        PlayerRef::Name(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 64 {
                return Err(invalid("A spectated player's name must be 1–64 non-whitespace characters.".into()));
            }
            if let Some(idx) = players.iter().position(|p| p.name == trimmed) {
                return Ok(idx);
            }
            let exact_ci: Vec<usize> = players
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.name.eq_ignore_ascii_case(trimmed).then_some(i))
                .collect();
            if exact_ci.len() == 1 {
                return Ok(exact_ci[0]);
            }
            let needle = trimmed.to_lowercase();
            let substr: Vec<usize> = players
                .iter()
                .enumerate()
                .filter_map(|(i, p)| p.name.to_lowercase().contains(&needle).then_some(i))
                .collect();
            match substr.as_slice() {
                [only] => Ok(*only),
                [] => Err(invalid(format!(
                    "No player matching {trimmed:?} in scene (available: {}).",
                    format_available_players(players)
                ))),
                many => {
                    let names: Vec<&str> = many.iter().map(|&i| players[i].name.as_str()).collect();
                    Err(invalid(format!(
                        "Player {trimmed:?} is ambiguous (matches: {}); use a more specific name or index.",
                        names.join(", ")
                    )))
                }
            }
        }
    }
}

/// Resolves a CLI string (`<name|idx>`) against `players`: checks exact name match first (supporting
/// numeric player tags such as `"910"`), then numeric index parsing (so `"1"` does not accidentally
/// substring-match `"s1mple"`), then unique case-insensitive substring match.
pub fn resolve_player_str_in(players: &[ScenePlayer], raw: &str) -> Result<usize, ControlError> {
    let invalid = |message: String| ControlError::new("invalid_player", message, false);
    if players.is_empty() {
        return Err(invalid("The scene has no `players` to spectate.".into()));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid("A spectated player's name or index cannot be empty.".into()));
    }
    if let Some(idx) = players.iter().position(|p| p.name == trimmed) {
        return Ok(idx);
    }
    let exact_ci: Vec<usize> = players
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.name.eq_ignore_ascii_case(trimmed).then_some(i))
        .collect();
    if exact_ci.len() == 1 {
        return Ok(exact_ci[0]);
    }
    if let Ok(idx) = trimmed.parse::<usize>() {
        return resolve_player_in(players, &PlayerRef::Index(idx));
    }
    resolve_player_in(players, &PlayerRef::Name(trimmed.to_string()))
}

/// The views of a throw or player the app can show, beside the free camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum ViewName {
    /// The fly camera.
    #[default]
    Free,
    /// The thrower's eye as they let go.
    Thrower,
    /// Behind the grenade in flight, then over what it left.
    Follow,
    /// Around what the throw left; it opens on a result shot that sees it.
    Orbit,
    /// The tracked player's eye, moving as they did; the thrower's where the throw has no track.
    Player,
    /// First-person spectator POV of a world player in `scene.players`.
    Spectate,
}

impl ViewName {
    pub const ALL: [ViewName; 6] = [ViewName::Free, ViewName::Thrower, ViewName::Follow, ViewName::Orbit, ViewName::Player, ViewName::Spectate];

    pub fn name(self) -> &'static str {
        match self {
            ViewName::Free => "free",
            ViewName::Thrower => "thrower",
            ViewName::Follow => "follow",
            ViewName::Orbit => "orbit",
            ViewName::Player => "player",
            ViewName::Spectate => "spectate",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.name().eq_ignore_ascii_case(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_players_track_reads_back_and_is_followed_between_its_samples() {
        let sample = |t: f64, x: f64, yaw: f64, inputs: Vec<Input>| PlayerSample { t, feet: [x, 0.0, 0.0], eye: 64.0, pitch: 0.0, yaw, inputs };
        let track = PlayerTrack { name: Some("someone".into()), side: Some(Side::Ct), flight: vec![[0.0, 1.0, 2.0, 3.0], [0.5, 40.0, 2.0, 9.0]], held: vec![Held { t: -1.0, item: "ak47".into() }, Held { t: -0.4, item: "smokegrenade".into() }], gloves: Some("sporty_gloves".into()), viewmodel: Some(ViewModel { fov: 68.0, offset: [2.5, 0.0, -1.5] }), samples: vec![sample(-1.0, 0.0, 170.0, vec![Input::Forward]), sample(0.0, 100.0, -170.0, vec![Input::Attack]), sample(2.0, 100.0, -170.0, vec![])] };
        let mut scene = Scene::new("de_mirage");
        scene.throws.push(SceneThrow { player: Some(track.clone()), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) });
        let text = scene.to_json();
        assert!(text.contains("\"version\": 3") && text.contains("\"side\": \"ct\"") && text.contains("\"forward\""));
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        // version 1 and 2 files read as before and upgrade to version 3
        let v1 = Scene::parse(r#"{"version":1,"map":"de_cache","throws":[{"grenade":"he","feet":[0,0,0],"pitch":0,"yaw":0}]}"#).unwrap();
        assert_eq!((v1.version, v1.throws[0].player.is_none(), v1.players.is_empty(), v1.bomb.is_empty(), v1.round.is_none()), (3, true, true, true, true));
        let v2 = Scene::parse(r#"{"version":2,"map":"de_nuke","throws":[{"grenade":"smoke","feet":[1,2,3],"pitch":-10,"yaw":90}]}"#).unwrap();
        assert_eq!((v2.version, v2.throws[0].side, v2.throws[0].effect_duration, v2.throws[0].ignites), (3, None, None, None));
        // halfway between two samples: halfway along, the yaw across ±180 the short way, the earlier one's inputs
        let half = track.at(-0.5).unwrap();
        assert_eq!((half.feet[0], half.inputs.as_slice()), (50.0, [Input::Forward].as_slice()));
        assert!((half.yaw - 180.0).abs() < 1e-9, "{}", half.yaw);
        assert_eq!((track.at(-9.0).unwrap().feet[0], track.at(9.0).unwrap().feet[0], track.span()), (0.0, 100.0, Some((-1.0, 2.0))));
        // what is in the hand: the latest change at or before the moment
        assert_eq!((track.holding(-0.5).unwrap().item.as_str(), track.holding(0.3).unwrap().item.as_str()), ("ak47", "smokegrenade"));
        // out of order, or empty, is refused
        let bad = |samples: Vec<PlayerSample>| Scene { throws: vec![SceneThrow { player: Some(PlayerTrack { samples, ..track.clone() }), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) }], ..Scene::new("de_mirage") }.validated().unwrap_err().code;
        assert_eq!(bad(vec![sample(1.0, 0.0, 0.0, vec![]), sample(0.5, 0.0, 0.0, vec![])]), "invalid_throw");
        assert_eq!(bad(vec![]), "invalid_throw");
        let backwards = PlayerTrack { flight: vec![[0.5, 0.0, 0.0, 0.0], [0.25, 1.0, 0.0, 0.0]], ..track.clone() };
        assert_eq!(SceneThrow { player: Some(backwards), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) }.validated().unwrap_err().code, "invalid_throw");
        assert_eq!(ViewName::parse("player"), Some(ViewName::Player));
    }

    #[test]
    fn a_scene_reads_back_as_written_and_fills_its_defaults() {
        let mut scene = Scene::new("de_mirage");
        let mut smoke = SceneThrow::new(Grenade::Smoke, [-1216.0, -1048.0, -167.97], -24.5, 132.0);
        smoke.movement = Movement::Jumpthrow;
        scene.throws.push(smoke);
        scene.throws.push(SceneThrow { start: 2.5, label: Some("window".into()), ..SceneThrow::new(Grenade::Molotov, [1.0, 2.0, 3.0], 10.0, -90.0) });
        let text = scene.to_json();
        assert!(text.contains("\"format\": \"nades-sandbox-scene\"") && text.contains("\"movement\": \"jumpthrow\""));
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        let short = Scene::parse(r#"{"map":"de_cache","throws":[{"grenade":"he","feet":[0,0,0],"pitch":0,"yaw":270}]}"#).unwrap();
        let t = &short.throws[0];
        assert_eq!((t.movement, t.click, t.crouch, t.start, t.yaw), (Movement::Stand, Click::Left, false, 0.0, -90.0));
        assert_eq!(short.version, VERSION);
        assert_eq!(scene.last_start(), 2.5);
    }

    #[test]
    fn a_scene_says_what_is_wrong_with_it() {
        let code = |text: &str| Scene::parse(text).unwrap_err();
        assert!(code(r#"{"format":"other","map":"de_cache"}"#).message.contains("format"));
        assert!(code(r#"{"version":0,"map":"de_cache"}"#).message.contains("version 0"));
        assert!(code(r#"{"version":4,"map":"de_cache"}"#).message.contains("version 4"));
        assert_eq!(code(r#"{"map":"../x"}"#).code, "invalid_map");
        assert_eq!(code(r#"{"map":"de_cache","throws":[{"grenade":"smoke","feet":[0,0,0],"pitch":95,"yaw":0}]}"#).code, "invalid_throw");
        assert_eq!(code(r#"{"map":"de_cache","throws":[{"grenade":"smoke","feet":[0,0,0],"pitch":0,"yaw":0,"start":-1}]}"#).code, "invalid_throw");
        assert_eq!(code(r#"{"map":"de_cache","throws":[{"grenade":"rock","feet":[0,0,0],"pitch":0,"yaw":0}]}"#).code, "invalid_scene");
        assert_eq!(code("not json").code, "invalid_scene");
        assert_eq!(ViewName::parse("Orbit"), Some(ViewName::Orbit));
    }

    #[test]
    fn a_console_string_is_a_throws_spot_and_view() {
        let input = |json: &str| serde_json::from_str::<ThrowInput>(json).unwrap().throw();
        let t = input(r#"{"grenade":"smoke","console":"setpos 1296.00 32.00 -167.97; setang -28.89 -166.00 0","movement":"jumpthrow"}"#).unwrap();
        assert_eq!((t.feet, t.pitch, t.yaw, t.movement, t.click, t.crouch), ([1296.0, 32.0, -167.97], -28.89, -166.0, Movement::Jumpthrow, Click::Left, false));
        assert_eq!(parse_console("setang 10 20;setpos_exact 1 2 3").unwrap(), ([1.0, 2.0, 3.0], 10.0, 20.0));
        assert_eq!(input(r#"{"grenade":"he","feet":[0,0,0],"pitch":0,"yaw":90}"#).unwrap().yaw, 90.0);
        assert_eq!(input(r#"{"grenade":"he","console":"setpos 1 2 3"}"#).unwrap_err().code, "invalid_console");
        assert_eq!(input(r#"{"grenade":"he","console":"setpos 1 2 3; setang 0 0","feet":[0,0,0]}"#).unwrap_err().code, "invalid_throw");
        assert_eq!(input(r#"{"grenade":"he","console":"noclip"}"#).unwrap_err().code, "invalid_console");
        // as lineup sites post them: no semicolon, no roll, extra spaces, quotes
        assert_eq!(parse_console("setpos  -1.5 2 3   setang 10 20").unwrap(), ([-1.5, 2.0, 3.0], 10.0, 20.0));
        assert_eq!(parse_console("\"setpos_exact 1 2 3;setang_exact 4 5 0.000000\"").unwrap(), ([1.0, 2.0, 3.0], 4.0, 5.0));
        assert!(parse_console("setpos 1 2; setang 4 5").unwrap_err().message.contains("three numbers"));
        let scene: SceneInput = serde_json::from_str(r#"{"map":"de_mirage","throws":[{"grenade":"flash","console":"setpos 1 2 3; setang 0 0 0"}]}"#).unwrap();
        assert_eq!(scene.scene().unwrap().throws[0].feet, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn a_lineup_as_posted_online_is_one_throw() {
        let lineup = |json: &str| serde_json::from_str::<LineupInput>(json).unwrap().throw();
        let (map, t, how) = lineup(r#"{"map":"mirage","grenade":"Smoke","lineup":"setpos 1296.00 32.00 -167.97; setang -28.89 -166.00 0","technique":"jumpthrow, left click"}"#).unwrap();
        assert_eq!((map.as_str(), t.grenade, t.movement, t.click, t.crouch), ("de_mirage", Grenade::Smoke, Movement::Jumpthrow, Click::Left, false));
        assert_eq!(how.understood, ["jump-throw", "left click"]);
        // the technique may sit in the lineup line itself, and fields win over words
        let (_, t, _) = lineup(r#"{"map":"de_inferno","grenade":"molly","lineup":"setpos 1 2 3; setang 4 5 0 (run jumpthrow, crouch)"}"#).unwrap();
        assert_eq!((t.grenade, t.movement, t.crouch), (Grenade::Molotov, Movement::RunJumpthrow, true));
        let (_, t, _) = lineup(r#"{"map":"nuke","grenade":"flashbang","lineup":"setpos 1 2 3 setang 4 5","technique":"RMB","click":"middle"}"#).unwrap();
        assert_eq!((t.grenade, t.click, t.movement), (Grenade::Flash, Click::Middle, Movement::Stand));
        assert_eq!(Technique::parse("right click lob").click, Click::Right);
        assert_eq!(Technique::parse("LMB+RMB").click, Click::Middle);
        assert_eq!(Technique::parse("walk").movement, Movement::Walk);
        // forward held with a jump-throw drifts 30 along the view; a run is a run
        let w = Technique::parse("W + jumpthrow");
        assert_eq!((w.movement, w.speed, w.understood.as_slice()), (Movement::Jumpthrow, Some(30.0), ["jump-throw".to_string(), "forward held (30 u/s)".into()].as_slice()));
        assert_eq!((Technique::parse("run + jumpthrow").movement, Technique::parse("run + jumpthrow").speed), (Movement::RunJumpthrow, None));
        assert_eq!((Technique::parse("W").movement, Technique::parse("jumpthrow").speed), (Movement::Run, None));
        let (_, t, _) = lineup(r#"{"map":"mirage","grenade":"smoke","lineup":"setpos 1 2 3; setang 4 5","technique":"jumpthrow","speed":30}"#).unwrap();
        assert_eq!((t.movement, t.speed), (Movement::Jumpthrow, Some(30.0)));
        let (_, t, _) = lineup(r#"{"map":"mirage","grenade":"smoke","lineup":"setpos 1 2 3; setang 4 5","technique":"W jumpthrow","movement":"stand"}"#).unwrap();
        assert_eq!(t.speed, None);
        assert_eq!(lineup(r#"{"map":"mirage","grenade":"smoke","lineup":"setpos 1 2 3; setang 4 5","speed":900}"#).unwrap_err().code, "invalid_throw");
        // a scene file written before speed reads as before, and one without it writes no speed
        let t = SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0);
        assert!(!serde_json::to_string(&t).unwrap().contains("speed"));
        assert_eq!(lineup(r#"{"map":"mirage","grenade":"rock","lineup":"setpos 1 2 3; setang 4 5"}"#).unwrap_err().code, "invalid_grenade");
    }

    #[test]
    fn scene_v3_throw_overrides_and_extended_round_limits() {
        let mut scene = Scene::new("de_nuke");
        let mut molly = SceneThrow::new(Grenade::Molotov, [400.0, -900.0, -415.0], -15.0, 45.0);
        molly.start = 156.5;
        molly.side = Some(Side::T);
        molly.effect_duration = Some(2.77);
        molly.ignites = Some(false);
        scene.throws.push(molly.clone());
        let smoke = SceneThrow { start: MAX_START, side: Some(Side::Ct), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) };
        scene.throws.push(smoke);

        let text = scene.to_json();
        assert!(text.contains("\"version\": 3"));
        assert!(text.contains("\"effect_duration\": 2.77"));
        assert!(text.contains("\"ignites\": false"));
        assert_eq!(Scene::parse(&text).unwrap(), scene);

        // SceneInput parses the exact same v3 JSON, and ThrowInput::from preserves all v3 fields
        let via_input: SceneInput = serde_json::from_str(&text).unwrap();
        assert_eq!(via_input.scene().unwrap(), scene);
        let roundtrip_throw = ThrowInput::from(molly.clone()).throw().unwrap();
        assert_eq!(roundtrip_throw, molly);
        assert_eq!((molly.effective_side(), molly.ignites_ground()), (Some(Side::T), false));

        // Omitting defaults keeps JSON compact
        let plain = SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0);
        let plain_json = serde_json::to_string(&plain).unwrap();
        assert!(!plain_json.contains("side") && !plain_json.contains("effect_duration") && !plain_json.contains("ignites"));
        assert!(plain.ignites_ground());

        // Extended MAX_SAMPLES (up to 8192) and MAX_START (200.0) on PlayerTrack
        let samples: Vec<PlayerSample> = (0..5000)
            .map(|i| PlayerSample { t: -100.0 + f64::from(i) * 0.05, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, inputs: vec![] })
            .collect();
        let track = PlayerTrack { name: None, side: Some(Side::Ct), flight: vec![], held: vec![], gloves: None, viewmodel: None, samples };
        let with_track = SceneThrow { player: Some(track), ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) };
        assert_eq!(with_track.effective_side(), Some(Side::Ct));
        assert!(with_track.validated().is_ok());

        // Out-of-bounds start and effect_duration are rejected
        assert_eq!(SceneThrow { start: 200.1, ..SceneThrow::new(Grenade::Smoke, [0.0; 3], 0.0, 0.0) }.validated().unwrap_err().code, "invalid_throw");
        assert_eq!(SceneThrow { effect_duration: Some(-0.1), ..SceneThrow::new(Grenade::Molotov, [0.0; 3], 0.0, 0.0) }.validated().unwrap_err().code, "invalid_throw");
        assert_eq!(SceneThrow { effect_duration: Some(60.1), ..SceneThrow::new(Grenade::Molotov, [0.0; 3], 0.0, 0.0) }.validated().unwrap_err().code, "invalid_throw");
        assert_eq!(SceneThrow { effect_duration: Some(f64::NAN), ..SceneThrow::new(Grenade::Molotov, [0.0; 3], 0.0, 0.0) }.validated().unwrap_err().code, "invalid_throw");
    }

    #[test]
    fn scene_v3_world_players_interpolate_and_respect_death_and_gaps() {
        let wp = |t: f64, x: f64, yaw: f64, alive: bool, hp: u8, flashed: f32, weapon: Option<&str>| WorldPlayerSample {
            t,
            feet: [x, 10.0, 0.0],
            eye: if alive { 64.0 } else { 46.0 },
            pitch: 5.0,
            yaw,
            alive,
            health: hp,
            flashed,
            weapon: weapon.map(str::to_string),
            primary_weapon: None,
            utility: PlayerUtility::default(),
            scoped: false,
            fov: None,
        };
        let player = ScenePlayer {
            name: "donk".into(),
            side: Side::T,
            samples: vec![
                wp(1.0, 0.0, 170.0, true, 100, 0.0, Some("AK-47")),
                wp(2.0, 100.0, -170.0, true, 82, 2.5, Some("M4A1-S")),
                wp(2.5, 150.0, -160.0, false, 0, 0.0, None),
                wp(6.0, 300.0, 0.0, true, 100, 0.0, Some("ak47")),
                wp(9.5, 400.0, 90.0, true, 100, 0.0, Some("ak47")),
                wp(9.6, 2500.0, 90.0, true, 100, 0.0, Some("ak47")),
            ],
        };

        // Clamping at boundaries and NaN
        assert!(player.at(f64::NAN).is_none());
        assert_eq!(player.span(), Some((1.0, 9.6)));
        assert_eq!(player.at(0.0).unwrap().feet[0], 0.0);
        assert_eq!(player.at(20.0).unwrap().feet[0], 2500.0);

        // Smooth interpolation while alive, short-way yaw across ±180, discrete fields snapped to earlier sample
        let mid = player.at(1.5).unwrap();
        assert!((mid.feet[0] - 50.0).abs() < 1e-9);
        assert!((mid.yaw.abs() - 180.0).abs() < 1e-9, "got {}", mid.yaw);
        assert_eq!((mid.alive, mid.health, mid.flashed, mid.weapon.as_deref()), (true, 100, 0.0, Some("AK-47")));
        let three_quarter = player.at(1.75).unwrap();
        assert!((three_quarter.yaw - (-175.0)).abs() < 1e-9, "got {}", three_quarter.yaw);

        // No interpolation across death (2.0 alive -> 2.5 dead): snaps to earlier alive sample
        let before_death = player.at(2.25).unwrap();
        assert_eq!((before_death.feet[0], before_death.alive, before_death.health, before_death.flashed), (100.0, true, 82, 2.5));
        // No interpolation while dead (2.5 dead -> 6.0 alive): stays at dead sample
        let dead = player.at(3.0).unwrap();
        assert_eq!((dead.feet[0], dead.alive, dead.health), (150.0, false, 0));
        // No interpolation across > 2 s gap (6.0 -> 9.5, dt = 3.5 s): snaps to 6.0
        let gap = player.at(7.5).unwrap();
        assert_eq!((gap.feet[0], gap.yaw), (300.0, 0.0));
        // No interpolation across teleport (9.5 -> 9.6, jump of 2100 u in 0.1 s): snaps to 9.5
        let tp = player.at(9.55).unwrap();
        assert_eq!(tp.feet[0], 400.0);

        // Empty samples returns None
        let empty = ScenePlayer { name: "ghost".into(), side: Side::Ct, samples: vec![] };
        assert!(empty.at(1.0).is_none());

        // Round-trip serialization omits default fields (standing eye, alive=true, health=100, flashed=0)
        let mut scene = Scene::new("de_mirage");
        scene.players.push(player);
        let text = scene.to_json();
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        // Validation rejects > 16 players, out-of-order samples, flashed > 10, t > 200
        let mut too_many = Scene::new("de_mirage");
        too_many.players = (0..17).map(|i| ScenePlayer { name: format!("p{i}"), side: Side::T, samples: vec![] }).collect();
        assert_eq!(too_many.validated().unwrap_err().code, "invalid_scene");

        let bad_order = Scene {
            players: vec![ScenePlayer { name: "x".into(), side: Side::T, samples: vec![wp(2.0, 0.0, 0.0, true, 100, 0.0, None), wp(2.0, 1.0, 0.0, true, 100, 0.0, None)] }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_order.validated().unwrap_err().code, "invalid_scene");

        let bad_flash = Scene {
            players: vec![ScenePlayer { name: "x".into(), side: Side::T, samples: vec![wp(1.0, 0.0, 0.0, true, 100, 10.5, None)] }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_flash.validated().unwrap_err().code, "invalid_scene");

        let bad_time = Scene {
            players: vec![ScenePlayer { name: "x".into(), side: Side::T, samples: vec![wp(201.0, 0.0, 0.0, true, 100, 0.0, None)] }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_time.validated().unwrap_err().code, "invalid_scene");
    }

    #[test]
    fn scene_v3_bomb_and_round_meta_validate_and_query() {
        let bomb = vec![
            BombSample { t: 0.0, pos: [0.0, 0.0, 0.0], state: BombState::Carried, carrier: Some("chopper".into()), site: None, defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 2.0, pos: [200.0, 0.0, 0.0], state: BombState::Carried, carrier: Some("chopper".into()), site: None, defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 3.0, pos: [250.0, 50.0, 0.0], state: BombState::Dropped, carrier: None, site: None, defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 4.0, pos: [270.0, 50.0, 0.0], state: BombState::Dropped, carrier: None, site: None, defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 5.0, pos: [300.0, 50.0, 0.0], state: BombState::Planting, carrier: Some("magixx".into()), site: Some("B".into()), defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 8.2, pos: [300.0, 50.0, 0.0], state: BombState::Planted, carrier: None, site: Some("B".into()), defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 20.0, pos: [300.0, 50.0, 0.0], state: BombState::Defused, carrier: None, site: Some("B".into()), defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample { t: 48.2, pos: [300.0, 50.0, 0.0], state: BombState::Exploded, carrier: None, site: Some("B".into()), defuser: None, defuse_length: None, defuse_remaining: None },
        ];
        assert!(bomb_at(&[], 1.0).is_none());
        assert!(bomb_at(&bomb, f64::NAN).is_none());
        // Carried by same carrier within 2 s interpolates smoothly
        let carried = bomb_at(&bomb, 1.0).unwrap();
        assert_eq!((carried.pos[0], carried.state, carried.carrier.as_deref()), (100.0, BombState::Carried, Some("chopper")));
        // State transition (Carried -> Dropped) snaps to earlier sample
        let before_drop = bomb_at(&bomb, 2.5).unwrap();
        assert_eq!((before_drop.pos[0], before_drop.state), (200.0, BombState::Carried));
        // Dropped -> Dropped interpolates
        let sliding = bomb_at(&bomb, 3.5).unwrap();
        assert_eq!((sliding.pos[0], sliding.state), (260.0, BombState::Dropped));
        // Planted snaps and clamps after end
        let planted = bomb_at(&bomb, 12.0).unwrap();
        assert_eq!((planted.state, planted.site.as_deref()), (BombState::Planted, Some("B")));
        assert_eq!(bomb_at(&bomb, 99.0).unwrap().state, BombState::Exploded);

        let round = RoundMeta {
            number: Some(3),
            clock_offset: 30.0,
            round_time: 115.0,
            bomb_planted_at: Some(8.2),
            bomb_timer: 40.0,
            t_score: Some(2),
            ct_score: Some(0),
            t_team: Some("Spirit".into()),
            ct_team: Some("G2".into()),
            label: Some("Outside smoke wall + Secret molly".into()),
        };
        assert!((round.round_remaining(10.0) - 75.0).abs() < 1e-9);
        assert_eq!(round.bomb_remaining(5.0), None);
        assert!((round.bomb_remaining(18.2).unwrap() - 30.0).abs() < 1e-9);
        assert_eq!(round.bomb_remaining(90.0), Some(0.0));

        // RoundMeta defaults deserialize from empty object
        let default_round: RoundMeta = serde_json::from_str("{}").unwrap();
        assert_eq!(default_round, RoundMeta::default());
        assert_eq!(serde_json::to_string(&default_round).unwrap(), "{}");

        // Full v3 scene round-trip and JSON schema generation
        let mut scene = Scene::new("de_nuke");
        scene.bomb = bomb;
        scene.round = Some(round);
        let text = scene.to_json();
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        let via_input: SceneInput = serde_json::from_str(&text).unwrap();
        assert_eq!(via_input.scene().unwrap(), scene);
        let _ = schemars::schema_for!(Scene);
        let _ = schemars::schema_for!(SceneInput);

        // Invalid bomb order and invalid round metadata are refused
        let bad_bomb = Scene {
            bomb: vec![
                BombSample { t: 5.0, pos: [0.0; 3], state: BombState::Dropped, carrier: None, site: None, defuser: None, defuse_length: None, defuse_remaining: None },
                BombSample { t: 4.0, pos: [0.0; 3], state: BombState::Dropped, carrier: None, site: None, defuser: None, defuse_length: None, defuse_remaining: None },
            ],
            ..Scene::new("de_nuke")
        };
        assert_eq!(bad_bomb.validated().unwrap_err().code, "invalid_scene");

        let bad_round = Scene {
            round: Some(RoundMeta { bomb_timer: 0.0, ..RoundMeta::default() }),
            ..Scene::new("de_nuke")
        };
        assert_eq!(bad_round.validated().unwrap_err().code, "invalid_scene");
    }
    #[test]
    fn scene_v3_kills_and_shots_validate_and_roundtrip() {
        let mut scene = Scene::new("de_mirage");
        scene.kills = vec![
            KillEvent {
                t: 12.5,
                attacker: Some("donk".into()),
                attacker_side: Some(Side::T),
                victim: "NiKo".into(),
                victim_side: Some(Side::Ct),
                weapon: "ak47".into(),
                headshot: true,
                thrusmoke: true,
                assisted_flash: false,
                penetrated: false,
            },
            KillEvent {
                t: 12.5, // same-tick collateral / simultaneous kill is allowed
                attacker: Some("m0NESY".into()),
                attacker_side: Some(Side::Ct),
                victim: "chopper".into(),
                victim_side: Some(Side::T),
                weapon: "awp".into(),
                headshot: false,
                thrusmoke: false,
                assisted_flash: true,
                penetrated: true,
            },
            KillEvent {
                t: 14.0,
                attacker: None,
                attacker_side: None,
                victim: "magixx".into(),
                victim_side: Some(Side::T),
                weapon: "planted_c4".into(),
                headshot: false,
                thrusmoke: false,
                assisted_flash: false,
                penetrated: false,
            },
        ];
        scene.shots = vec![
            ShotEvent { t: 12.48, origin: [100.0, -200.0, 64.0], target: [800.0, -150.0, 52.0], side: Side::T, weapon: "ak47".into() },
            ShotEvent { t: 12.48, origin: [800.0, -150.0, 64.0], target: [100.0, -200.0, 48.0], side: Side::Ct, weapon: "awp".into() },
        ];
        let text = scene.to_json();
        assert!(text.contains("\"kills\"") && text.contains("\"shots\"") && text.contains("\"thrusmoke\": true") && text.contains("\"assisted_flash\": true"));
        assert!(!text.contains("\"headshot\": false"), "false flags are omitted for compact JSON");
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        let via_input: SceneInput = serde_json::from_str(&text).unwrap();
        assert_eq!(via_input.scene().unwrap(), scene);

        // Empty kills/shots are omitted from JSON and older v3 scenes without them parse cleanly
        let empty = Scene::new("de_mirage");
        let empty_json = empty.to_json();
        assert!(!empty_json.contains("kills") && !empty_json.contains("shots"));
        assert_eq!(Scene::parse(&empty_json).unwrap(), empty);

        // Unknown fields on kill/shot are rejected (deny_unknown_fields)
        assert_eq!(
            Scene::parse(r#"{"map":"de_mirage","kills":[{"t":1.0,"victim":"a","weapon":"ak47","extra":1}]}"#).unwrap_err().code,
            "invalid_scene"
        );
        assert_eq!(
            Scene::parse(r#"{"map":"de_mirage","shots":[{"t":1.0,"origin":[0,0,0],"target":[1,0,0],"side":"t","weapon":"ak47","extra":1}]}"#).unwrap_err().code,
            "invalid_scene"
        );

        // Validation catches out-of-order, empty victim/weapon, out-of-bounds time/coords, and cap overflow
        let bad_kill_order = Scene {
            kills: vec![
                KillEvent { t: 5.0, attacker: None, attacker_side: None, victim: "a".into(), victim_side: None, weapon: "ak47".into(), headshot: false, thrusmoke: false, assisted_flash: false, penetrated: false },
                KillEvent { t: 4.9, attacker: None, attacker_side: None, victim: "b".into(), victim_side: None, weapon: "ak47".into(), headshot: false, thrusmoke: false, assisted_flash: false, penetrated: false },
            ],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_kill_order.validated().unwrap_err().code, "invalid_scene");

        let bad_kill_empty_victim = Scene {
            kills: vec![KillEvent { t: 1.0, attacker: None, attacker_side: None, victim: String::new(), victim_side: None, weapon: "ak47".into(), headshot: false, thrusmoke: false, assisted_flash: false, penetrated: false }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_kill_empty_victim.validated().unwrap_err().code, "invalid_scene");

        let bad_shot_order = Scene {
            shots: vec![
                ShotEvent { t: 2.0, origin: [0.0; 3], target: [10.0, 0.0, 0.0], side: Side::T, weapon: "ak47".into() },
                ShotEvent { t: 1.5, origin: [0.0; 3], target: [10.0, 0.0, 0.0], side: Side::T, weapon: "ak47".into() },
            ],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_shot_order.validated().unwrap_err().code, "invalid_scene");

        let bad_shot_nan = Scene {
            shots: vec![ShotEvent { t: 1.0, origin: [f64::NAN, 0.0, 0.0], target: [10.0, 0.0, 0.0], side: Side::Ct, weapon: "awp".into() }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(bad_shot_nan.validated().unwrap_err().code, "invalid_scene");

        let too_many_kills = Scene {
            kills: (0..=MAX_KILLS)
                .map(|i| KillEvent { t: i as f64 * 0.1, attacker: None, attacker_side: None, victim: "x".into(), victim_side: None, weapon: "ak47".into(), headshot: false, thrusmoke: false, assisted_flash: false, penetrated: false })
                .collect(),
            ..Scene::new("de_mirage")
        };
        assert_eq!(too_many_kills.validated().unwrap_err().code, "invalid_scene");

        let too_many_shots = Scene {
            shots: (0..=MAX_SHOTS)
                .map(|i| ShotEvent { t: i as f64 * 0.05, origin: [0.0; 3], target: [10.0, 0.0, 0.0], side: Side::T, weapon: "ak47".into() })
                .collect(),
            ..Scene::new("de_mirage")
        };
        assert_eq!(too_many_shots.validated().unwrap_err().code, "invalid_scene");
    }

    #[test]
    fn scene_v3_loadout_utility_and_defuse_countdown_validate_and_roundtrip() {
        // Default/empty utility and absent primary_weapon omit cleanly from JSON.
        let bare = WorldPlayerSample {
            t: 0.0,
            feet: [0.0; 3],
            eye: 64.0,
            pitch: 0.0,
            yaw: 0.0,
            alive: true,
            health: 100,
            flashed: 0.0,
            weapon: Some("ak47".into()),
            primary_weapon: None,
            utility: PlayerUtility::default(),
            scoped: false,
            fov: None,
        };
        let bare_json = serde_json::to_string(&bare).unwrap();
        assert!(!bare_json.contains("utility") && !bare_json.contains("primary_weapon"), "empty fields omitted: {bare_json}");

        let loaded = WorldPlayerSample {
            t: 1.0,
            feet: [100.0, 0.0, 0.0],
            eye: 64.0,
            pitch: 0.0,
            yaw: 90.0,
            alive: true,
            health: 84,
            flashed: 0.0,
            weapon: Some("knife_butterfly".into()),
            primary_weapon: Some("m4a1_silencer".into()),
            utility: PlayerUtility { smokes: 1, flashes: 2, hes: 1, mollies: 1, decoys: 0, has_kit: true },
            scoped: false,
            fov: None,
        };
        let loaded_json = serde_json::to_string(&loaded).unwrap();
        assert!(loaded_json.contains("\"primary_weapon\":\"m4a1_silencer\""));
        assert!(loaded_json.contains("\"has_kit\":true") && !loaded_json.contains("\"decoys\""));

        let player = ScenePlayer { name: "NertZ".into(), side: Side::Ct, samples: vec![bare, loaded] };
        // Interpolation preserves discrete loadout/utility from the earlier sample.
        let at_half = player.at(0.5).unwrap();
        assert_eq!(at_half.utility, PlayerUtility::default());
        let at_end = player.at(2.0).unwrap();
        assert_eq!(at_end.primary_weapon.as_deref(), Some("m4a1_silencer"));
        assert!(at_end.utility.has_kit && at_end.utility.flashes == 2);

        // Bomb defuse countdown advances smoothly across planted span and clears on abort or completion.
        let bomb = vec![
            BombSample { t: 5.0, pos: [200.0, 100.0, 0.0], state: BombState::Planted, carrier: None, site: Some("A".into()), defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample {
                t: 10.0,
                pos: [200.0, 100.0, 0.0],
                state: BombState::Planted,
                carrier: None,
                site: Some("A".into()),
                defuser: Some("NertZ".into()),
                defuse_length: Some(5.0),
                defuse_remaining: Some(5.0),
            },
            BombSample { t: 12.0, pos: [200.0, 100.0, 0.0], state: BombState::Planted, carrier: None, site: Some("A".into()), defuser: None, defuse_length: None, defuse_remaining: None },
            BombSample {
                t: 14.0,
                pos: [200.0, 100.0, 0.0],
                state: BombState::Planted,
                carrier: None,
                site: Some("A".into()),
                defuser: Some("MATYS".into()),
                defuse_length: Some(10.0),
                defuse_remaining: Some(10.0),
            },
            BombSample { t: 24.0, pos: [200.0, 100.0, 0.0], state: BombState::Defused, carrier: None, site: Some("A".into()), defuser: None, defuse_length: None, defuse_remaining: None },
        ];
        assert!(!bomb_at(&bomb, 7.0).unwrap().is_defusing());
        let mid_kit = bomb_at(&bomb, 11.4).unwrap();
        assert!(mid_kit.is_defusing());
        assert_eq!(mid_kit.defuser.as_deref(), Some("NertZ"));
        assert!((mid_kit.defuse_remaining.unwrap() - 3.6).abs() < 1e-9);
        assert!(!bomb_at(&bomb, 13.0).unwrap().is_defusing(), "aborted fake defuse clears active defuse state");
        let mid_nokit = bomb_at(&bomb, 19.5).unwrap();
        assert!(mid_nokit.is_defusing());
        assert_eq!((mid_nokit.defuser.as_deref(), mid_nokit.defuse_length), (Some("MATYS"), Some(10.0)));
        assert!((mid_nokit.defuse_remaining.unwrap() - 4.5).abs() < 1e-9);
        assert!(!bomb_at(&bomb, 24.5).unwrap().is_defusing());

        // Full scene roundtrip.
        let scene = Scene { players: vec![player], bomb, ..Scene::new("de_inferno") }.validated().unwrap();
        assert_eq!(Scene::parse(&scene.to_json()).unwrap(), scene);

        // deny_unknown_fields rejects typos inside utility.
        assert!(serde_json::from_str::<PlayerUtility>(r#"{"smokes":1,"bogus":true}"#).is_err());

        // Validation catches out-of-range grenade count, defuse_length, and defuse_remaining > defuse_length.
        let bad_util = Scene {
            players: vec![ScenePlayer {
                name: "x".into(),
                side: Side::T,
                samples: vec![WorldPlayerSample {
                    t: 0.0,
                    feet: [0.0; 3],
                    eye: 64.0,
                    pitch: 0.0,
                    yaw: 0.0,
                    alive: true,
                    health: 100,
                    flashed: 0.0,
                    weapon: None,
                    primary_weapon: None,
                    utility: PlayerUtility { flashes: 9, ..PlayerUtility::default() },
                    scoped: false,
                    fov: None,
                }],
            }],
            ..Scene::new("de_inferno")
        };
        assert_eq!(bad_util.validated().unwrap_err().code, "invalid_scene");

        let bad_defuse_len = Scene {
            bomb: vec![BombSample {
                t: 1.0,
                pos: [0.0; 3],
                state: BombState::Planted,
                carrier: None,
                site: Some("A".into()),
                defuser: Some("NertZ".into()),
                defuse_length: Some(0.2),
                defuse_remaining: Some(0.2),
            }],
            ..Scene::new("de_inferno")
        };
        assert_eq!(bad_defuse_len.validated().unwrap_err().code, "invalid_scene");

        let bad_defuse_rem = Scene {
            bomb: vec![BombSample {
                t: 1.0,
                pos: [0.0; 3],
                state: BombState::Planted,
                carrier: None,
                site: Some("A".into()),
                defuser: Some("NertZ".into()),
                defuse_length: Some(5.0),
                defuse_remaining: Some(9.0),
            }],
            ..Scene::new("de_inferno")
        };
        assert_eq!(bad_defuse_rem.validated().unwrap_err().code, "invalid_scene");
    }

    #[test]
    fn player_ref_resolves_by_index_exact_name_numeric_tag_and_substring() {
        let mk = |name: &str, side: Side| ScenePlayer {
            name: name.into(),
            side,
            samples: vec![WorldPlayerSample { t: 0.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, alive: true, health: 100, flashed: 0.0, weapon: None, primary_weapon: None, utility: PlayerUtility::default(), scoped: false, fov: None }],
        };
        let scene = Scene {
            players: vec![
                mk("s1mple", Side::T),
                mk("donk", Side::T),
                mk("910", Side::Ct),
                mk("m0NESY", Side::Ct),
                mk("NiKo", Side::Ct),
                mk("niKolas", Side::T),
            ],
            ..Scene::new("de_mirage")
        };
        // Serde untagged round-trip for Index and Name
        assert_eq!(serde_json::from_str::<PlayerRef>("2").unwrap(), PlayerRef::Index(2));
        assert_eq!(serde_json::from_str::<PlayerRef>("\"m0NESY\"").unwrap(), PlayerRef::Name("m0NESY".into()));
        assert_eq!(serde_json::from_str::<PlayerRef>("\"910\"").unwrap(), PlayerRef::Name("910".into()));
        assert_eq!(ViewName::parse("spectate"), Some(ViewName::Spectate));
        assert_eq!(ViewName::Spectate.name(), "spectate");

        // PlayerRef resolution
        assert_eq!(scene.resolve_player(&PlayerRef::Index(3)).unwrap(), 3);
        assert_eq!(scene.resolve_player(&PlayerRef::Name("m0NESY".into())).unwrap(), 3);
        assert_eq!(scene.resolve_player(&PlayerRef::Name("m0nesy".into())).unwrap(), 3);
        assert_eq!(scene.resolve_player(&PlayerRef::Name("nesy".into())).unwrap(), 3);
        assert_eq!(scene.resolve_player(&PlayerRef::Name("910".into())).unwrap(), 2);
        // Exact case-insensitive match wins over longer substring ("NiKo" vs "niKolas")
        assert_eq!(scene.resolve_player(&PlayerRef::Name("niko".into())).unwrap(), 4);
        // Ambiguous substring fails cleanly
        assert_eq!(scene.resolve_player(&PlayerRef::Name("nik".into())).unwrap_err().code, "invalid_player");
        assert_eq!(scene.resolve_player(&PlayerRef::Index(9)).unwrap_err().code, "invalid_player");
        assert_eq!(scene.resolve_player(&PlayerRef::Name("nobody".into())).unwrap_err().code, "invalid_player");

        // CLI string resolution: "1" picks index 1 (donk), NOT substring "s1mple"; "910" picks player "910"
        assert_eq!(scene.resolve_player_str("1").unwrap(), 1);
        assert_eq!(scene.resolve_player_str("910").unwrap(), 2);
        assert_eq!(scene.resolve_player_str("m0n").unwrap(), 3);
        assert_eq!(scene.resolve_player_str("99").unwrap_err().code, "invalid_player");
        assert_eq!(Scene::new("de_mirage").resolve_player_str("0").unwrap_err().code, "invalid_player");
    }

    #[test]
    fn world_player_scoped_fov_and_flash_decay_validate_and_roundtrip() {
        // Legacy Scene v3 JSON without `scoped` or `fov` parses cleanly with defaults.
        let legacy = Scene::parse(
            r#"{"format":"nades-sandbox-scene","version":3,"map":"de_mirage","players":[{"name":"ZywOo","side":"ct","samples":[{"t":1.0,"feet":[0,0,0],"pitch":0,"yaw":0,"weapon":"awp"}]}]}"#,
        )
        .unwrap();
        let s0 = &legacy.players[0].samples[0];
        assert!(!s0.scoped && s0.fov.is_none());
        // Default `scoped: false` and `fov: None` are omitted on serialization.
        let json_default = legacy.to_json();
        assert!(!json_default.contains("\"scoped\"") && !json_default.contains("\"fov\""));

        // Scoped sniper samples round-trip with `scoped` and `fov`, and `at()` decays `flashed` smoothly
        // without pre-flashing before onset while snapping discrete `scoped`/`fov`.
        let scoped_scene = Scene {
            players: vec![ScenePlayer {
                name: "ZywOo".into(),
                side: Side::Ct,
                samples: vec![
                    WorldPlayerSample { t: 0.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, alive: true, health: 100, flashed: 0.0, weapon: Some("awp".into()), primary_weapon: None, utility: PlayerUtility::default(), scoped: false, fov: None },
                    WorldPlayerSample { t: 1.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, alive: true, health: 100, flashed: 3.0, weapon: Some("awp".into()), primary_weapon: None, utility: PlayerUtility::default(), scoped: true, fov: Some(30.53) },
                    WorldPlayerSample { t: 2.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, alive: true, health: 100, flashed: 2.0, weapon: Some("awp".into()), primary_weapon: None, utility: PlayerUtility::default(), scoped: true, fov: Some(7.51) },
                ],
            }],
            ..Scene::new("de_mirage")
        }
        .validated()
        .unwrap();
        let roundtrip = Scene::parse(&scoped_scene.to_json()).unwrap();
        assert_eq!(roundtrip, scoped_scene);
        // Before flash onset (0.0 -> 1.0): stays 0.0, unzoomed
        let pre = roundtrip.players[0].at(0.5).unwrap();
        assert_eq!((pre.flashed, pre.scoped, pre.fov), (0.0, false, None));
        // During decay (1.0 -> 2.0): flashed smoothly decays from 3.0 to 2.5 at t=1.5; scoped/fov snap to t=1.0
        let mid = roundtrip.players[0].at(1.5).unwrap();
        assert!((mid.flashed - 2.5).abs() < 1e-4, "flashed={}", mid.flashed);
        assert_eq!((mid.scoped, mid.fov), (true, Some(30.53)));
        // Double-zoom at t=2.0
        let dbl = roundtrip.players[0].at(2.0).unwrap();
        assert_eq!((dbl.scoped, dbl.fov), (true, Some(7.51)));

        // Out-of-bounds or non-finite `fov` and unknown fields are rejected.
        for bad_fov in [Some(4.9), Some(120.1), Some(f32::NAN), Some(f32::INFINITY)] {
            let bad = Scene {
                players: vec![ScenePlayer {
                    name: "ZywOo".into(),
                    side: Side::Ct,
                    samples: vec![WorldPlayerSample { t: 0.0, feet: [0.0; 3], eye: 64.0, pitch: 0.0, yaw: 0.0, alive: true, health: 100, flashed: 0.0, weapon: Some("awp".into()), primary_weapon: None, utility: PlayerUtility::default(), scoped: true, fov: bad_fov }],
                }],
                ..Scene::new("de_mirage")
            };
            assert_eq!(bad.validated().unwrap_err().code, "invalid_scene", "fov={bad_fov:?}");
        }
        assert_eq!(
            Scene::parse(r#"{"format":"nades-sandbox-scene","version":3,"map":"de_mirage","players":[{"name":"ZywOo","side":"ct","samples":[{"t":0.0,"feet":[0,0,0],"pitch":0,"yaw":0,"unknown_field":1}]}]}"#).unwrap_err().code,
            "invalid_scene"
        );
    }

    #[test]
    fn scene_v3_annotations_roundtrip_timing_and_validation() {
        let mut scene = Scene::new("de_mirage");
        scene.annotations = vec![
            Annotation::Line {
                from: [-744.0, -1487.0, -120.0],
                to: [-522.0, -1461.0, -12.0],
                arrow_head: false,
                label: Some("248 u spacing".into()),
                xray: false,
                start: Some(5.0),
                end: Some(9.5),
                color: [80, 235, 255],
            },
            Annotation::Arrow {
                from: [-1131.0, -503.0, -104.0],
                to: [-744.0, -1487.0, -104.0],
                arrow_head: true,
                label: Some("AWP sightline".into()),
                xray: true,
                start: Some(4.0),
                end: None,
                color: [255, 75, 75],
            },
            Annotation::Ring {
                center: [-590.0, -1620.0, -168.0],
                radius: 120.0,
                label: Some("Stairs choke".into()),
                xray: false,
                start: None,
                end: Some(12.0),
                color: DEFAULT_ANNOTATION_COLOR,
            },
            Annotation::Label {
                pos: [-990.0, -1415.0, -40.0],
                text: "Jungle smoke gap".into(),
                start: None,
                end: None,
                color: [110, 245, 140],
            },
        ];

        // Round-trip through Scene and SceneInput, omitting default fields cleanly
        let text = scene.to_json();
        assert!(text.contains("\"annotations\"") && text.contains("\"kind\": \"line\"") && text.contains("\"kind\": \"arrow\"") && text.contains("\"kind\": \"ring\"") && text.contains("\"kind\": \"label\""));
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        let via_input: SceneInput = serde_json::from_str(&text).unwrap();
        assert_eq!(via_input.scene().unwrap(), scene);
        // Empty annotations field is omitted from JSON (backwards compatible)
        assert!(!Scene::new("de_mirage").to_json().contains("annotations"));
        // Minimal JSON defaults deserialize cleanly (arrow defaults arrow_head=true, color=DEFAULT_ANNOTATION_COLOR)
        let minimal = Scene::parse(
            r#"{"map":"de_mirage","annotations":[
                {"kind":"line","from":[0,0,0],"to":[100,0,0]},
                {"kind":"arrow","from":[0,0,0],"to":[0,100,0]},
                {"kind":"ring","center":[10,20,30],"radius":80},
                {"kind":"label","pos":[1,2,3],"text":"Callout"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(minimal.annotations.len(), 4);
        assert!(matches!(minimal.annotations[0], Annotation::Line { arrow_head: false, xray: false, color, .. } if color == DEFAULT_ANNOTATION_COLOR));
        assert!(matches!(minimal.annotations[1], Annotation::Arrow { arrow_head: true, xray: false, color, .. } if color == DEFAULT_ANNOTATION_COLOR));
        assert_eq!(minimal.annotations[0].label_anchor(), None);

        // Visibility windows (inclusive bounds, half-open unbounded, NaN rejected)
        assert!(!scene.annotations[0].visible_at(4.99));
        assert!(scene.annotations[0].visible_at(5.0));
        assert!(scene.annotations[0].visible_at(7.5));
        assert!(scene.annotations[0].visible_at(9.5));
        assert!(!scene.annotations[0].visible_at(9.51));
        assert!(!scene.annotations[0].visible_at(f64::NAN));
        assert!(!scene.annotations[1].visible_at(3.9));
        assert!(scene.annotations[1].visible_at(4.0));
        assert!(scene.annotations[1].visible_at(199.0));
        assert!(scene.annotations[2].visible_at(0.0));
        assert!(scene.annotations[2].visible_at(12.0));
        assert!(!scene.annotations[2].visible_at(12.1));
        assert!(scene.annotations[3].visible_at(0.0));
        assert!(scene.annotations[3].visible_at(150.0));

        // Label anchors project line/arrow midpoint (+10 z), ring center (+14 z), and label pos
        let (mid, txt, col) = scene.annotations[0].label_anchor().unwrap();
        assert_eq!((mid, txt, col), ([-633.0, -1474.0, -56.0], "248 u spacing", [80, 235, 255]));
        let (rc, rtxt, _) = scene.annotations[2].label_anchor().unwrap();
        assert_eq!((rc, rtxt), ([-590.0, -1620.0, -154.0], "Stairs choke"));
        let (lp, ltxt, _) = scene.annotations[3].label_anchor().unwrap();
        assert_eq!((lp, ltxt), ([-990.0, -1415.0, -40.0], "Jungle smoke gap"));

        // Schema generation succeeds
        let _ = schemars::schema_for!(Scene);
        let _ = schemars::schema_for!(SceneInput);

        // Strict validation: unknown fields, max count, bounds, degenerate geometry, bad timing, empty/long text
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"label","pos":[0,0,0],"text":"ok","bogus":1}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"line","from":[1,2,3],"to":[1,2,3]}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"arrow","from":[0,0,0],"to":[70000,0,0]}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"ring","center":[0,0,0],"radius":0}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"ring","center":[0,0,0],"radius":5000}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"label","pos":[0,0,0],"text":"   "}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"label","pos":[0,0,0],"text":"ok","start":10,"end":5}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"label","pos":[0,0,0],"text":"ok","start":-1}]}"#).unwrap_err().code, "invalid_scene");
        assert_eq!(Scene::parse(r#"{"map":"de_mirage","annotations":[{"kind":"label","pos":[0,0,0],"text":"ok","end":201}]}"#).unwrap_err().code, "invalid_scene");

        let too_many = Scene {
            annotations: (0..=MAX_ANNOTATIONS).map(|i| Annotation::Label { pos: [i as f64, 0.0, 0.0], text: format!("a{i}"), start: None, end: None, color: DEFAULT_ANNOTATION_COLOR }).collect(),
            ..Scene::new("de_mirage")
        };
        assert_eq!(too_many.validated().unwrap_err().code, "invalid_scene");

        let nan_ring = Scene {
            annotations: vec![Annotation::Ring { center: [0.0; 3], radius: f32::NAN, label: None, xray: false, start: None, end: None, color: DEFAULT_ANNOTATION_COLOR }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(nan_ring.validated().unwrap_err().code, "invalid_scene");

        let long_label = Scene {
            annotations: vec![Annotation::Label { pos: [0.0; 3], text: "x".repeat(121), start: None, end: None, color: DEFAULT_ANNOTATION_COLOR }],
            ..Scene::new("de_mirage")
        };
        assert_eq!(long_label.validated().unwrap_err().code, "invalid_scene");
    }
}

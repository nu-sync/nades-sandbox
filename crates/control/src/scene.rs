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

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ControlError, validate_map_id};

pub const FORMAT: &str = "nades-sandbox-scene";
pub const VERSION: u32 = 2;
/// The most throws a scene holds.
pub const MAX_THROWS: usize = 64;
/// The most samples a player's track holds (64 seconds at CS2's 64 ticks a second).
pub const MAX_SAMPLES: usize = 4096;
/// A standing player's eye above their feet, units (46 crouched).
pub const STANDING_EYE: f64 = 64.0;
/// The latest start a throw may have, in seconds.
pub const MAX_START: f64 = 120.0;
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
    /// Seconds from the moment the grenade leaves the hand: negative before it, within ±120.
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
    /// In time order, at most 4096.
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
            return Err(invalid("A player's track holds 1 to 4096 samples."));
        }
        let finite = |s: &PlayerSample| s.feet.iter().chain([&s.t, &s.eye, &s.pitch, &s.yaw]).all(|v| v.is_finite());
        if !self.samples.iter().all(|s| finite(s) && s.t.abs() <= MAX_START && s.feet.iter().all(|v| v.abs() <= 65_536.0) && (0.0..=96.0).contains(&s.eye) && s.pitch.abs() <= 90.0) {
            return Err(invalid("A track's samples are finite: t within ±120 s, feet within ±65536, the eye 0–96 above them, pitch within ±90°."));
        }
        if self.samples.windows(2).any(|w| w[1].t <= w[0].t) {
            return Err(invalid("A track's samples are in time order."));
        }
        if self.flight.len() > MAX_SAMPLES || self.flight.iter().flatten().any(|v| !v.is_finite() || v.abs() > 65_536.0) || self.flight.first().is_some_and(|f| f[0] < 0.0) || self.flight.iter().any(|f| f[0] > MAX_START) || self.flight.windows(2).any(|w| w[1][0] <= w[0][0]) {
            return Err(invalid("A track's flight is at most 4096 rows of [t, x, y, z], finite, in time order from 0 to at most 120 s."));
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
    /// Seconds on the scene's clock when the throw begins, 0–120.
    #[serde(default)]
    pub start: f64,
    /// The author's name for the throw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The player around the throw, as recorded (version 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerTrack>,
}

impl SceneThrow {
    pub fn new(grenade: Grenade, feet: [f64; 3], pitch: f64, yaw: f64) -> Self {
        Self { grenade, feet, pitch, yaw, crouch: false, movement: Movement::Stand, click: Click::Left, speed: None, start: 0.0, label: None, player: None }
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
            return Err(invalid("Start must be 0–120 seconds."));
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
        let throw = SceneThrow { grenade, feet, pitch, yaw, crouch: technique.crouch, movement: technique.movement, click: technique.click, speed: technique.speed, start: 0.0, label: None, player: None }.validated()?;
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
    /// Seconds on the scene's clock when the throw begins (0–120, default 0).
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub label: Option<String>,
    /// The player around the throw, as another application recorded them (a scene file's `player`).
    #[serde(default)]
    pub player: Option<PlayerTrack>,
}

impl ThrowInput {
    /// The scene's throw, or why it cannot be one.
    pub fn throw(self) -> Result<SceneThrow, ControlError> {
        let (feet, pitch, yaw) = match (&self.console, self.feet, self.pitch, self.yaw) {
            (Some(text), None, None, None) => parse_console(text)?,
            (None, Some(feet), Some(pitch), Some(yaw)) => (feet, pitch, yaw),
            _ => return Err(ControlError::new("invalid_throw", "Give the spot as `console` (setpos …; setang …) or as feet, pitch and yaw, not both.", false)),
        };
        SceneThrow { grenade: self.grenade, feet, pitch, yaw, crouch: self.crouch, movement: self.movement, click: self.click, speed: self.speed, start: self.start, label: self.label, player: self.player }.validated()
    }
}

impl From<SceneThrow> for ThrowInput {
    fn from(t: SceneThrow) -> Self {
        Self { grenade: t.grenade, console: None, feet: Some(t.feet), pitch: Some(t.pitch), yaw: Some(t.yaw), crouch: t.crouch, movement: t.movement, click: t.click, speed: t.speed, start: t.start, label: t.label, player: t.player }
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
}

impl SceneInput {
    pub fn scene(self) -> Result<Scene, ControlError> {
        let throws = self.throws.into_iter().map(ThrowInput::throw).collect::<Result<Vec<_>, _>>()?;
        Scene { format: self.format.unwrap_or_else(format), version: self.version.unwrap_or(VERSION), map: self.map, throws }.validated()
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

/// A map and the throws placed on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    /// Always "nades-sandbox-scene".
    #[serde(default = "format")]
    pub format: String,
    /// The format's version: 2 (1 has no player tracks).
    #[serde(default = "version")]
    pub version: u32,
    /// A map ID such as de_mirage.
    pub map: String,
    #[serde(default)]
    pub throws: Vec<SceneThrow>,
}

fn format() -> String {
    FORMAT.into()
}

fn version() -> u32 {
    VERSION
}

impl Scene {
    pub fn new(map: &str) -> Self {
        Self { format: FORMAT.into(), version: VERSION, map: map.into(), throws: Vec::new() }
    }

    /// The scene with every throw checked, or why it cannot be shown.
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
        self.throws = self.throws.into_iter().map(SceneThrow::validated).collect::<Result<_, _>>()?;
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
}

/// The views of a throw the app can show, beside the free camera.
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
}

impl ViewName {
    pub const ALL: [ViewName; 5] = [ViewName::Free, ViewName::Thrower, ViewName::Follow, ViewName::Orbit, ViewName::Player];

    pub fn name(self) -> &'static str {
        match self {
            ViewName::Free => "free",
            ViewName::Thrower => "thrower",
            ViewName::Follow => "follow",
            ViewName::Orbit => "orbit",
            ViewName::Player => "player",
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
        assert!(text.contains("\"version\": 2") && text.contains("\"side\": \"ct\"") && text.contains("\"forward\""));
        assert_eq!(Scene::parse(&text).unwrap(), scene);
        // a version 1 file has no player and reads as version 2 does
        assert_eq!(Scene::parse(r#"{"version":1,"map":"de_cache","throws":[{"grenade":"he","feet":[0,0,0],"pitch":0,"yaw":0}]}"#).unwrap().throws[0].player, None);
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
        assert!(code(r#"{"version":3,"map":"de_cache"}"#).message.contains("version 3"));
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
}

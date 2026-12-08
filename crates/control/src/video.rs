use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::scene::{PlayerRef, Scene, ViewName};
use crate::{CameraPose, ControlError};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraKeyframe {
    /// Seconds from the beginning of the clip.
    pub at_seconds: f64,
    pub camera: CameraPose,
}

/// Which video encoder FFmpeg uses to compress the stream into MP4.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    /// Platform hardware encoder (default: macOS HEVC VideoToolbox `hvc1`; Linux `h264_nvenc` or `h264_vaapi`;
    /// Windows `h264_nvenc`), falling back automatically to `x264` when unavailable on the host.
    #[default]
    Hardware,
    /// Software H.264 via libx264 (quality-pinned across all platforms).
    X264,
}

impl VideoEncoder {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VideoRequest {
    /// The scene to play: its map and throws.
    pub scene: Scene,
    /// Seconds on the scene's clock where the clip starts (each throw begins at its own start; default 0).
    #[serde(default)]
    pub start_seconds: f64,
    /// Where it ends; with a `shot`, omit it to end with the shot.
    #[serde(default)]
    pub end_seconds: Option<f64>,
    /// Scene-clock speed multiplier (`0.1`–`4.0`, default `1.0`) for non-shot clips (`camera`, `camera_keyframes`, or
    /// `view`). Output video duration is `(end_seconds - start_seconds) / time_scale`. For scripted `shot` clips, set
    /// `time_scale` on individual moves (or use `{"move": "freeze"}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_scale: Option<f64>,
    #[serde(default = "width")]
    pub width: u32,
    #[serde(default = "height")]
    pub height: u32,
    #[serde(default = "fps")]
    pub fps: u32,
    /// A fixed camera; omit to follow `view` of `throw`.
    #[serde(default)]
    pub camera: Option<CameraPose>,
    /// Ordered poses for a moving camera; mutually exclusive with camera.
    #[serde(default)]
    pub camera_keyframes: Vec<CameraKeyframe>,
    /// Without a camera: thrower, follow (the default), orbit, player or spectate.
    #[serde(default)]
    pub view: Option<ViewName>,
    /// The throw the view is of (its index; the first by default).
    #[serde(default)]
    pub throw: Option<usize>,
    /// The player in `scene.players` to spectate from first person (by index or name), when not using `shot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectate: Option<PlayerRef>,
    /// A scripted camera: moves played one after another from the clip's start, the scene's clock running with them
    /// (e.g. follow the throw to its detonation, then orbit 360° around what it left). Exclusive of camera, keyframes
    /// and view. With none of them, the clip is the lineup video of the first throw (`{"move": "lineup"}`).
    #[serde(default)]
    pub shot: Vec<ShotMove>,
    /// Draw the throws' flight paths (off by default: the camera follows the grenade itself).
    #[serde(default)]
    pub arcs: bool,
    /// Jittered frames each smoke frame averages (1–16, default 4; a still averages 16).
    #[serde(default)]
    pub samples: Option<u32>,
    /// Frames to keep as PNGs as well, each at a named moment of a lineup video or seconds into the clip.
    #[serde(default)]
    pub stills: Vec<Still>,
    /// The most the MP4 may weigh, megabytes (1–500, default 25: under the 30 MB many chat apps take); the encoder's
    /// bitrate is capped to fit it.
    #[serde(default)]
    pub max_megabytes: Option<f64>,
    /// Video encoder tier: `hardware` (default: VideoToolbox HEVC / NVENC or VAAPI H.264, falling back to `x264`) or `x264` (software H.264).
    #[serde(default, skip_serializing_if = "VideoEncoder::is_default")]
    pub encoder: VideoEncoder,
    /// Optional rendering quality preset (`low`, `medium`, `high`, `ultra`); defaults to `ultra`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<crate::Quality>,
    /// Enables mid-round tactical game-state mode (extended flash markers, 3D players, X-ray outlines, round HUD).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tactical: bool,
    /// How long flash detonation markers stay visible in seconds (0–10; defaults to 2.0 s when `tactical` is true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_hold_seconds: Option<f64>,
    /// Whether to draw 3D scene players (defaults to true when `scene.players` is non-empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_players: Option<bool>,
    /// Whether to draw X-ray outlines/silhouettes for players through walls (defaults to `tactical`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xray_players: Option<bool>,
    /// Whether to draw the round clock / score / bomb HUD overlay (defaults to `tactical || scene.round.is_some() || !scene.kills.is_empty()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_hud: Option<bool>,
    /// Whether to draw short-lived 3D gunfire bullet tracer lines (defaults to `tactical || !scene.shots.is_empty()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_tracers: Option<bool>,
    /// Whether to display compact short weapon tags on projected player nameplates (defaults to true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_weapons: Option<bool>,
    /// Whether to draw the left/right team roster strips with HP, weapon, utility dots, and defuse kit (defaults to `show_hud`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_roster: Option<bool>,
    /// Whether to composite the first-person flash-blind whiteout overlay in POV views (default true in POV; disabled in non-POV).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pov_flash_overlay: Option<bool>,
    /// Whether to apply sniper scope zoom FOV and circular scope mask in POV views (default true in POV; disabled in non-POV).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pov_scope_overlay: Option<bool>,
    /// Duration of fading 3D grenade flight trails in seconds (0–3; defaults to 0.5 s when `tactical` is true, 0.0 otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail_seconds: Option<f64>,
}

/// Default flash marker linger duration when `tactical` is true and `flash_hold_seconds` is omitted.
pub const TACTICAL_FLASH_HOLD_SECONDS: f64 = 2.0;

/// Minimum positive `time_scale` multiplier (10× slow-motion).
pub const MIN_TIME_SCALE: f64 = 0.1;

/// Maximum `time_scale` multiplier (4× fast-forward).
pub const MAX_TIME_SCALE: f64 = 4.0;

/// Default fading 3D grenade flight trail window when `tactical` is true and `trail_seconds` is omitted.
pub const TACTICAL_TRAIL_SECONDS: f64 = 0.5;

/// Maximum permitted fading flight trail duration, in seconds.
pub const MAX_TRAIL_SECONDS: f64 = 3.0;
/// The size an MP4 keeps under when none is asked for, megabytes.
pub const DEFAULT_MAX_MEGABYTES: f64 = 25.0;

/// The fewest rows a frame has for the renderer to hand the encoder NV12 (S51): under it FFmpeg's chroma filter, eight
/// rows deep, treats the frame's edges unlike the renderer's conversion, so such a clip goes as RGBA for FFmpeg to convert.
pub const NV12_MIN_HEIGHT: u32 = 12;

/// A lineup video's camera checked frame by frame against what the map draws (S36): the chase and the pull-out (the
/// thrower's view is the lineup's own, and the turn may pass through walls).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CameraAudit {
    /// Frames checked.
    pub frames: usize,
    /// Seconds into the video where the near plane cuts into a surface (the camera in a wall).
    pub clipped: Vec<f64>,
    /// Seconds into the video where a surface hides the grenade or the effect from the camera.
    pub hidden: Vec<f64>,
}

/// Where a video's render time went (S38): the job's wall clock, the renderer's setup and each frame's stages.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VideoTimings {
    /// Seconds from launching the renderer until it planned the clip (the map loaded, the throws simulated, the shot
    /// planned and audited), as the MCP saw it.
    #[serde(default)]
    pub startup_seconds: f64,
    /// Seconds from the plan until the renderer's last frame left its pipe.
    #[serde(default)]
    pub frames_seconds: f64,
    /// Seconds the encoder ran after the last frame reached it.
    #[serde(default)]
    pub encode_tail_seconds: f64,
    /// Seconds from launching the renderer until the MP4 was finished.
    #[serde(default)]
    pub total_seconds: f64,
    /// The renderer's setup before its first frame, in order.
    pub setup: Vec<StageTime>,
    pub frame: FrameTimings,
    /// What the renderer used, as it measured itself.
    #[serde(default)]
    pub renderer: ProcessUse,
    /// What the encoder used: the CPU time of the processes the MCP reaped during the job, less the renderer's.
    #[serde(default)]
    pub encoder: ProcessUse,
}

/// A process's CPU time (user and system, every thread) and its largest physical footprint; null where unmeasured.
/// CPU seconds over a stage's wall seconds is how many cores it kept busy.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessUse {
    pub cpu_seconds: Option<f64>,
    pub peak_footprint_bytes: Option<u64>,
}

/// One setup stage, milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StageTime {
    pub stage: String,
    pub ms: f64,
}

/// Each frame's stages across the clip. CPU stages are wall time on the renderer's thread.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FrameTimings {
    pub frames: u32,
    /// Frames actually rendered on the GPU (excluding static-hold cache hits).
    #[serde(default)]
    pub rendered_frames: u32,
    /// Static-hold frames served from the previous frame's encoded bytes without GPU work.
    #[serde(default)]
    pub cached_frames: u32,
    /// The camera for the frame (a shot's moves, its keeping clear of walls).
    pub camera: Spread,
    /// Recording and submitting the frame's draws (each smoke sample) and its present and copy, over `rendered_frames`.
    pub record: Spread,
    /// Blocked until the frame was readable on the CPU: the GPU finishing it and its copy, over `rendered_frames`.
    /// The next frame is drawn first, so this is the part of the GPU's time the CPU could not hide.
    pub wait: Spread,
    /// The frame made ready for the encoder, over `rendered_frames`: nothing for most, which go as the mapped rows;
    /// a copy for the crosshair, a still or padded rows (S38).
    pub convert: Spread,
    /// Handing the frame's stills to the threads that write them as PNGs, over `rendered_frames`.
    pub stills: Spread,
    /// Blocked writing the frame into the encoder's pipe, over all `frames`.
    pub write: Spread,
}

/// A stage's milliseconds over the frames.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Spread {
    pub total_ms: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

impl Spread {
    pub fn of(ms: &[f64]) -> Self {
        let mut sorted = ms.to_vec();
        sorted.sort_by(f64::total_cmp);
        let at = |q: f64| sorted.get(((sorted.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
        Self { total_ms: sorted.iter().sum(), median_ms: at(0.5), p95_ms: at(0.95), max_ms: at(1.0) }
    }
}

/// A frame of the clip kept as a PNG at `path` (absolute, ending in .png).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Still {
    pub at: StillAt,
    pub path: String,
}

/// When a still is taken: a moment of a lineup video, or seconds into the clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum StillAt {
    Moment(Moment),
    Seconds(f64),
}

/// The moments of a lineup video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Moment {
    /// Where to stand, wide.
    Spot,
    /// The aim, with the crosshair.
    Aim,
    /// The close-up of what the crosshair lines up with.
    AimPoint,
    /// Halfway through the flight.
    Flight,
    /// As it goes off.
    Detonation,
    /// The effect grown, before the turn.
    Bloom,
    /// Halfway round the turn.
    Result,
}

impl Moment {
    pub const ALL: [Moment; 7] = [Moment::Spot, Moment::Aim, Moment::AimPoint, Moment::Flight, Moment::Detonation, Moment::Bloom, Moment::Result];

    pub fn name(self) -> &'static str {
        match self {
            Moment::Spot => "spot",
            Moment::Aim => "aim",
            Moment::AimPoint => "aim_point",
            Moment::Flight => "flight",
            Moment::Detonation => "detonation",
            Moment::Bloom => "bloom",
            Moment::Result => "result",
        }
    }
}

/// One move of a scripted camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "move", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShotMove {
    /// The lineup video of `throw`, as jumpthrow.pro's play: where to stand, the aim with the crosshair, a close-up of
    /// what it lines up with, the throw, the camera after the grenade through the air to where it lands, the effect
    /// blooming, one slow turn round it. Its phases scale with the flight and the effect; `seconds` makes the whole
    /// video that long instead. The scene's clock waits for the throw.
    ///
    /// `after_player` is the lineup video from the player's aim on, for a shot whose move before it is the throw's
    /// `player` move with `until_aim`: it begins at the player's own eye as recorded at the aim, the scene's clock
    /// held there, with the close-up of what they lined up; then their eye again through the jump or the run-up
    /// until the grenade leaves the hand, and on as above. The throw needs a `player` track.
    Lineup {
        throw: usize,
        #[serde(default)]
        seconds: Option<f64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        after_player: bool,
    },
    /// Behind `throw`'s grenade from now until it goes off (and `after_seconds` more, looking at what it left).
    /// Optional `time_scale` (`0.1`–`4.0`, default `1.0`) slows down or speeds up the scene clock during the follow.
    Follow {
        throw: usize,
        #[serde(default)]
        after_seconds: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// A horizontal circle around what `throw` left (its smoke's middle, its fire, where it went off): `radius` units
    /// out, `height` units above that point, turning `degrees` (360 by default; negative turns clockwise) in `seconds`,
    /// always looking at it. It starts on the bearing the camera already has, unless `start_degrees` (0 = east, +x;
    /// 90 = north, +y) is given, and eases in from the previous camera over its first second. A wall between the point
    /// and the camera brings the camera in front of the wall. Optional `time_scale` (`0.0` freeze or `0.1`–`4.0`,
    /// default `1.0`) scales the scene clock while the orbit runs for `seconds` of output video.
    Orbit {
        throw: usize,
        #[serde(default = "radius")]
        radius: f64,
        #[serde(default = "orbit_height")]
        height: f64,
        #[serde(default = "orbit_seconds")]
        seconds: f64,
        #[serde(default = "full_turn")]
        degrees: f64,
        #[serde(default)]
        start_degrees: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// A horizontal circle around a fixed world point (for framing a multi-throw tactical zone, not tied to a single
    /// throw): `radius` units out, `height` units above `focus`, turning `degrees` (90 by default) in `seconds`,
    /// always looking at `focus`. Optional `time_scale` (`0.0` freeze or `0.1`–`4.0`, default `1.0`) scales the scene
    /// clock while the orbit runs for `seconds` of output video.
    OrbitPoint {
        focus: [f64; 3],
        #[serde(default = "orbit_point_radius")]
        radius: f64,
        #[serde(default = "orbit_point_height")]
        height: f64,
        #[serde(default = "orbit_seconds")]
        seconds: f64,
        #[serde(default = "orbit_point_degrees")]
        degrees: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_degrees: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fov: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// An elevated tactical orbit that auto-frames a group of throws (or all throws plus active players when `throws`
    /// is empty). Optional `time_scale` (`0.0` freeze or `0.1`–`4.0`, default `1.0`) scales the scene clock while the
    /// overview runs for `seconds` of output video.
    Overview {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        throws: Vec<usize>,
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        include_players: bool,
        #[serde(default = "orbit_seconds")]
        seconds: f64,
        #[serde(default = "overview_degrees")]
        degrees: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_degrees: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fov: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// The thrower's eye as `throw` leaves the hand, for `seconds` of output video (`time_scale`: `0.0` or `0.1`–`4.0`,
    /// default `1.0`).
    Thrower {
        throw: usize,
        #[serde(default = "hold_seconds")]
        seconds: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// A fixed camera for `seconds` of output video (`time_scale`: `0.0` or `0.1`–`4.0`, default `1.0`).
    Hold {
        camera: CameraPose,
        seconds: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// Holds the scene simulation clock frozen (`time_scale = 0.0`) for `seconds` of output video while the camera
    /// either stays still (on the previous move's pose, or `camera`) or smoothly orbits around `focus`, `throw`, the
    /// previous move's orbit ring, or auto-framed active throws/players.
    Freeze {
        #[serde(default = "hold_seconds")]
        seconds: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        camera: Option<CameraPose>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus: Option<[f64; 3]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        throw: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        degrees: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_degrees: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fov: Option<f64>,
    },
    /// `throw`'s tracked player from now until their track ends, through their eye as the game shows it: what they
    /// hold in their hands, the crosshair, and what they hold down on the frame. The throw needs a `player` track.
    /// With `until_aim` it ends at the aim: the last moment in the 1.5 s before the grenade leaves the hand when the
    /// player stood still, before a jump-throw's jump or a run-up's first step; the release itself when they never
    /// did (a throw on the run) or still do (a standing throw). A player move that opens the shot starts the
    /// scene's clock where the track starts, when that is after the clip's start: what other throws left before then
    /// is there as the player saw it. Optional `time_scale` (`0.1`–`4.0`, default `1.0`) scales the scene clock.
    Player {
        throw: usize,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        until_aim: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
    /// First-person spectator POV attached to a world player in `scene.players` (by zero-based index or player name),
    /// with automatic self-culling, crosshair, and held weapon viewmodel. Lasts `seconds` when given, else until the
    /// player's track ends. Optional `time_scale` (`0.0` or `0.1`–`4.0` when `seconds` is given, else `0.1`–`4.0`,
    /// default `1.0`) scales the scene clock.
    Spectate {
        player: PlayerRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seconds: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time_scale: Option<f64>,
    },
}

fn radius() -> f64 {
    350.0
}
fn orbit_height() -> f64 {
    120.0
}
fn orbit_point_radius() -> f64 {
    550.0
}
fn orbit_point_height() -> f64 {
    260.0
}
fn orbit_point_degrees() -> f64 {
    90.0
}
fn overview_degrees() -> f64 {
    60.0
}
fn orbit_seconds() -> f64 {
    8.0
}
fn full_turn() -> f64 {
    360.0
}
fn hold_seconds() -> f64 {
    2.0
}
fn default_true() -> bool {
    true
}
fn is_true(v: &bool) -> bool {
    *v
}

fn is_valid_positive_time_scale(s: f64) -> bool {
    s.is_finite() && (MIN_TIME_SCALE..=MAX_TIME_SCALE).contains(&s)
}

fn is_valid_move_time_scale(s: f64) -> bool {
    s == 0.0 || is_valid_positive_time_scale(s)
}

fn normalize_zero(s: &mut Option<f64>) {
    if let Some(v) = s
        && *v == 0.0
    {
        *v = 0.0;
    }
}

impl ShotMove {
    /// The throw it is about, if any.
    pub fn throw(&self) -> Option<usize> {
        match self {
            ShotMove::Lineup { throw, .. }
            | ShotMove::Follow { throw, .. }
            | ShotMove::Orbit { throw, .. }
            | ShotMove::Thrower { throw, .. }
            | ShotMove::Player { throw, .. } => Some(*throw),
            ShotMove::Freeze { throw, .. } => *throw,
            ShotMove::OrbitPoint { .. } | ShotMove::Overview { .. } | ShotMove::Hold { .. } | ShotMove::Spectate { .. } => None,
        }
    }

    /// Its output video length when it has one of its own (a follow or player move lasts until its scene target).
    pub fn seconds(&self) -> Option<f64> {
        match self {
            ShotMove::Follow { .. } | ShotMove::Player { .. } => None,
            ShotMove::Lineup { seconds, .. } | ShotMove::Spectate { seconds, .. } => *seconds,
            ShotMove::Orbit { seconds, .. }
            | ShotMove::OrbitPoint { seconds, .. }
            | ShotMove::Overview { seconds, .. }
            | ShotMove::Thrower { seconds, .. }
            | ShotMove::Hold { seconds, .. }
            | ShotMove::Freeze { seconds, .. } => Some(*seconds),
        }
    }

    /// Effective scene-clock multiplier for this move (`0.0` = frozen, `1.0` = real time).
    pub fn time_scale(&self) -> f64 {
        match self {
            ShotMove::Lineup { .. } => 1.0,
            ShotMove::Freeze { .. } => 0.0,
            ShotMove::Follow { time_scale, .. }
            | ShotMove::Orbit { time_scale, .. }
            | ShotMove::OrbitPoint { time_scale, .. }
            | ShotMove::Overview { time_scale, .. }
            | ShotMove::Thrower { time_scale, .. }
            | ShotMove::Hold { time_scale, .. }
            | ShotMove::Player { time_scale, .. }
            | ShotMove::Spectate { time_scale, .. } => time_scale.unwrap_or(1.0),
        }
    }

    fn time_scale_mut(&mut self) -> Option<&mut Option<f64>> {
        match self {
            ShotMove::Lineup { .. } | ShotMove::Freeze { .. } => None,
            ShotMove::Follow { time_scale, .. }
            | ShotMove::Orbit { time_scale, .. }
            | ShotMove::OrbitPoint { time_scale, .. }
            | ShotMove::Overview { time_scale, .. }
            | ShotMove::Thrower { time_scale, .. }
            | ShotMove::Hold { time_scale, .. }
            | ShotMove::Player { time_scale, .. }
            | ShotMove::Spectate { time_scale, .. } => Some(time_scale),
        }
    }
}
fn width() -> u32 {
    1280
}
fn height() -> u32 {
    720
}
fn fps() -> u32 {
    30
}

impl VideoRequest {
    /// Resolved flash marker linger duration (`flash_hold_seconds`, or 2.0 s when `tactical` is true, else 0.0).
    pub fn effective_flash_hold_seconds(&self) -> f64 {
        self.flash_hold_seconds
            .unwrap_or(if self.tactical { TACTICAL_FLASH_HOLD_SECONDS } else { 0.0 })
    }

    /// Whether 3D scene players should be rendered (defaults to true when `scene.players` is non-empty).
    pub fn show_players_enabled(&self) -> bool {
        self.show_players.unwrap_or(!self.scene.players.is_empty())
    }

    /// Whether every camera move in this request is a first-person spectator POV.
    pub fn is_spectate_only(&self) -> bool {
        self.view == Some(ViewName::Spectate)
            || self.spectate.is_some()
            || (!self.shot.is_empty() && self.shot.iter().all(|m| matches!(m, ShotMove::Spectate { .. })))
    }

    /// Whether X-ray player outlines should be drawn for a given frame (`xray_players` if explicitly set,
    /// else `false` while spectating for honest sightline checks, otherwise `tactical`).
    pub fn xray_for_spectate(&self, spectating: bool) -> bool {
        self.xray_players.unwrap_or(self.tactical && !spectating)
    }

    /// Whether X-ray player outlines should be drawn (defaults to `false` for pure spectator POV requests,
    /// otherwise `tactical`).
    pub fn xray_players_enabled(&self) -> bool {
        self.xray_for_spectate(self.is_spectate_only())
    }

    /// Whether the round HUD overlay should be drawn (defaults to `tactical || scene.round.is_some() || !scene.kills.is_empty()`).
    pub fn show_hud_enabled(&self) -> bool {
        self.show_hud.unwrap_or(self.tactical || self.scene.round.is_some() || !self.scene.kills.is_empty())
    }

    /// Whether 3D bullet tracer lines should be drawn (defaults to `tactical || !scene.shots.is_empty()`).
    pub fn show_tracers_enabled(&self) -> bool {
        self.show_tracers.unwrap_or(self.tactical || !self.scene.shots.is_empty())
    }

    /// Whether short weapon tags should be drawn on projected player nameplates (defaults to true).
    pub fn show_weapons_enabled(&self) -> bool {
        self.show_weapons.unwrap_or(true)
    }

    /// Whether broadcast-style left/right team roster strips should be drawn (defaults to `show_hud_enabled()`).
    pub fn show_roster_enabled(&self) -> bool {
        self.show_roster.unwrap_or_else(|| self.show_hud_enabled())
    }

    /// Whether the first-person flash-blind whiteout overlay is enabled in POV views (default true).
    pub fn pov_flash_overlay_enabled(&self) -> bool {
        self.pov_flash_overlay.unwrap_or(true)
    }

    /// Whether sniper scope zoom FOV and circular scope mask are enabled in POV views (default true).
    pub fn pov_scope_overlay_enabled(&self) -> bool {
        self.pov_scope_overlay.unwrap_or(true)
    }

    /// Resolved grenade flight trail duration (`trail_seconds`, or 0.5 s when `tactical` is true, else 0.0).
    pub fn effective_trail_seconds(&self) -> f64 {
        self.trail_seconds
            .unwrap_or(if self.tactical { TACTICAL_TRAIL_SECONDS } else { 0.0 })
    }

    pub fn validated(mut self) -> Result<Self, ControlError> {
        let invalid = |message: &str| ControlError::new("invalid_video", message, false);
        self.scene = self.scene.validated()?;
        let spectate_mode = self.spectate.is_some() || self.view == Some(ViewName::Spectate);
        if self.throw.is_some_and(|k| k >= self.scene.throws.len())
            || (self.camera.is_none()
                && self.camera_keyframes.is_empty()
                && self.shot.is_empty()
                && !spectate_mode
                && self.scene.throws.is_empty())
        {
            return Err(invalid("Name a throw of the scene for the view, or give a camera."));
        }
        if !self.shot.is_empty() {
            if self.camera.is_some() || !self.camera_keyframes.is_empty() || self.view.is_some() || self.spectate.is_some() {
                return Err(invalid("A shot is the whole camera: leave camera, camera_keyframes, view and spectate out."));
            }
            if self.time_scale.is_some() {
                return Err(invalid("Set time_scale on individual shot moves instead of the top-level request."));
            }
            for (i, m) in self.shot.iter_mut().enumerate() {
                if let Some(ts) = m.time_scale_mut() {
                    normalize_zero(ts);
                }
                if m.throw().is_some_and(|k| k >= self.scene.throws.len()) {
                    return Err(invalid("A shot's move names a throw the scene does not have."));
                }
                if m.seconds().is_some_and(|s| !s.is_finite() || s <= 0.0 || s > 60.0) {
                    return Err(invalid("A move lasts more than 0 and at most 60 seconds."));
                }
                match m {
                    ShotMove::Follow { after_seconds, time_scale, .. } => {
                        if !after_seconds.is_finite() || !(0.0..=30.0).contains(after_seconds) {
                            return Err(invalid("after_seconds is 0–30."));
                        }
                        if time_scale.is_some_and(|s| !is_valid_positive_time_scale(s)) {
                            return Err(invalid("time_scale on follow and player moves is 0.1–4.0 (use freeze or a fixed-duration move for 0.0)."));
                        }
                    }
                    ShotMove::Orbit { radius, height, degrees, start_degrees, time_scale, .. } => {
                        if ![*radius, *height, *degrees, start_degrees.unwrap_or(0.0)].iter().all(|v| v.is_finite()) || !(16.0..=4000.0).contains(radius) || height.abs() > 2000.0 || degrees.abs() > 3600.0 {
                            return Err(invalid("An orbit's radius is 16–4000 units, its height within ±2000, its turn within ±3600°."));
                        }
                        if time_scale.is_some_and(|s| !is_valid_move_time_scale(s)) {
                            return Err(invalid("time_scale is 0.0 (freeze) or 0.1–4.0."));
                        }
                    }
                    ShotMove::OrbitPoint { focus, radius, height, degrees, start_degrees, fov, time_scale, .. } => {
                        if ![focus[0], focus[1], focus[2], *radius, *height, *degrees].iter().all(|v| v.is_finite())
                            || focus.iter().any(|v| v.abs() > 65_536.0)
                            || start_degrees.is_some_and(|d| !d.is_finite())
                            || !(16.0..=4000.0).contains(radius)
                            || !(-2000.0..=2500.0).contains(height)
                            || degrees.abs() > 3600.0
                            || fov.is_some_and(|f| !f.is_finite() || !(20.0..=110.0).contains(&f))
                        {
                            return Err(invalid(
                                "An orbit_point's focus is within ±65536, radius 16–4000, height -2000–2500, turn within ±3600°, and fov 20–110°.",
                            ));
                        }
                        if time_scale.is_some_and(|s| !is_valid_move_time_scale(s)) {
                            return Err(invalid("time_scale is 0.0 (freeze) or 0.1–4.0."));
                        }
                    }
                    ShotMove::Overview { throws, include_players, degrees, start_degrees, height, radius, fov, time_scale, .. } => {
                        if throws.iter().any(|&k| k >= self.scene.throws.len()) {
                            return Err(invalid("An overview move names a throw the scene does not have."));
                        }
                        if throws.is_empty()
                            && self.scene.throws.is_empty()
                            && (!*include_players || self.scene.players.is_empty())
                        {
                            return Err(invalid("An overview move needs at least one throw or player in the scene."));
                        }
                        if !degrees.is_finite()
                            || degrees.abs() > 3600.0
                            || start_degrees.is_some_and(|d| !d.is_finite())
                            || height.is_some_and(|h| !h.is_finite() || !(-2000.0..=2500.0).contains(&h))
                            || radius.is_some_and(|r| !r.is_finite() || !(16.0..=4000.0).contains(&r))
                            || fov.is_some_and(|f| !f.is_finite() || !(20.0..=110.0).contains(&f))
                        {
                            return Err(invalid(
                                "An overview's radius is 16–4000, height -2000–2500, turn within ±3600°, and fov 20–110°.",
                            ));
                        }
                        if time_scale.is_some_and(|s| !is_valid_move_time_scale(s)) {
                            return Err(invalid("time_scale is 0.0 (freeze) or 0.1–4.0."));
                        }
                    }
                    ShotMove::Thrower { time_scale, .. } if time_scale.is_some_and(|s| !is_valid_move_time_scale(s)) => {
                        return Err(invalid("time_scale is 0.0 (freeze) or 0.1–4.0."));
                    }
                    ShotMove::Hold { camera, time_scale, .. } => {
                        *camera = camera.clone().validated()?;
                        if time_scale.is_some_and(|s| !is_valid_move_time_scale(s)) {
                            return Err(invalid("time_scale is 0.0 (freeze) or 0.1–4.0."));
                        }
                    }
                    ShotMove::Freeze { camera, focus, throw, degrees, radius, height, start_degrees, fov, .. } => {
                        let has_orbit = focus.is_some()
                            || throw.is_some()
                            || degrees.is_some()
                            || radius.is_some()
                            || height.is_some()
                            || start_degrees.is_some()
                            || fov.is_some();
                        if let Some(cam) = camera {
                            if has_orbit {
                                return Err(invalid("A freeze move takes either a fixed camera or orbit parameters, not both."));
                            }
                            *cam = cam.clone().validated()?;
                        } else {
                            if focus.is_some() && throw.is_some() {
                                return Err(invalid("A freeze move orbits either a world focus or a throw, not both."));
                            }
                            if i == 0
                                && focus.is_none()
                                && throw.is_none()
                                && self.scene.throws.is_empty()
                                && self.scene.players.is_empty()
                            {
                                return Err(invalid("A freeze move starting a shot needs a camera, a focus, or at least one throw or player in the scene."));
                            }
                            if focus.is_some_and(|f| !f.iter().all(|v| v.is_finite() && v.abs() <= 65_536.0))
                                || degrees.is_some_and(|d| !d.is_finite() || d.abs() > 3600.0)
                                || start_degrees.is_some_and(|d| !d.is_finite())
                                || radius.is_some_and(|r| !r.is_finite() || !(16.0..=4000.0).contains(&r))
                                || height.is_some_and(|h| !h.is_finite() || !(-2000.0..=2500.0).contains(&h))
                                || fov.is_some_and(|f| !f.is_finite() || !(20.0..=110.0).contains(&f))
                            {
                                return Err(invalid(
                                    "A freeze orbit's focus is within ±65536, radius 16–4000, height -2000–2500, turn within ±3600°, and fov 20–110°.",
                                ));
                            }
                        }
                    }
                    ShotMove::Player { throw, time_scale, .. } => {
                        if self.scene.throws[*throw].player.is_none() {
                            return Err(invalid("A player move needs a throw with a `player` track."));
                        }
                        if time_scale.is_some_and(|s| !is_valid_positive_time_scale(s)) {
                            return Err(invalid("time_scale on follow and player moves is 0.1–4.0 (use freeze or a fixed-duration move for 0.0)."));
                        }
                    }
                    ShotMove::Lineup { throw, after_player: true, .. } if self.scene.throws[*throw].player.is_none() => {
                        return Err(invalid("A lineup move after a player needs a throw with a `player` track."));
                    }
                    ShotMove::Spectate { player, seconds, time_scale } => {
                        let idx = self.scene.resolve_player(player).map_err(|e| invalid(&e.message))?;
                        if self.scene.players[idx].samples.is_empty() {
                            return Err(invalid("A spectate move needs a player with at least one sample."));
                        }
                        if let Some(s) = *time_scale {
                            let ok = if seconds.is_some() { is_valid_move_time_scale(s) } else { is_valid_positive_time_scale(s) };
                            if !ok {
                                return Err(invalid("time_scale is 0.0 (freeze, with explicit seconds) or 0.1–4.0."));
                            }
                        }
                    }
                    _ => {}
                }
            }
            let fixed_shot_seconds: f64 = self.shot.iter().filter_map(ShotMove::seconds).sum();
            if fixed_shot_seconds > 60.0 {
                return Err(invalid("A shot lasts at most 60 seconds."));
            }
            if (1..=60).contains(&self.fps) && (fixed_shot_seconds * f64::from(self.fps)).ceil() > 1800.0 {
                return Err(invalid("Use even dimensions up to 1920×1080, 1–60 fps, and at most 1800 frames."));
            }
        } else if spectate_mode {
            if self.camera.is_some() || !self.camera_keyframes.is_empty() {
                return Err(invalid("Choose spectate or a fixed/keyframed camera, not both."));
            }
            if self.view.is_some_and(|v| v != ViewName::Spectate) {
                return Err(invalid("`spectate` can only be combined with `view: \"spectate\"` (or omit `view`)."));
            }
            if self.time_scale.is_some_and(|s| !is_valid_positive_time_scale(s)) {
                return Err(invalid("Top-level time_scale is 0.1–4.0 (use a shot with freeze or time_scale: 0.0 for freeze frames)."));
            }
            let target = self.spectate.clone().unwrap_or(PlayerRef::Index(0));
            let idx = self.scene.resolve_player(&target).map_err(|e| invalid(&e.message))?;
            if self.scene.players[idx].samples.is_empty() {
                return Err(invalid("Spectate needs a player with at least one sample."));
            }
            self.spectate = Some(target);
            self.view = Some(ViewName::Spectate);
            if self.end_seconds.is_none() {
                let time_scale = self.time_scale.take();
                self.shot = vec![ShotMove::Spectate { player: PlayerRef::Index(idx), seconds: None, time_scale }];
                self.view = None;
                self.spectate = None;
            }
        } else if self.camera.is_none() && self.camera_keyframes.is_empty() && self.view.is_none() && !self.scene.throws.is_empty() {
            if self.time_scale.is_some() {
                return Err(invalid("Set time_scale on individual shot moves instead of the top-level request."));
            }
            self.shot = vec![ShotMove::Lineup { throw: self.throw.unwrap_or(0), seconds: None, after_player: false }];
        } else {
            if self.end_seconds.is_none() {
                return Err(invalid("Give end_seconds, or a shot the clip ends with."));
            }
            if self.time_scale.is_some_and(|s| !is_valid_positive_time_scale(s)) {
                return Err(invalid("Top-level time_scale is 0.1–4.0 (use a shot with freeze or time_scale: 0.0 for freeze frames)."));
            }
        }
        if self.samples.is_some_and(|n| !(1..=16).contains(&n)) {
            return Err(invalid("samples is 1–16."));
        }
        if self.max_megabytes.is_some_and(|m| !m.is_finite() || !(1.0..=500.0).contains(&m)) {
            return Err(invalid("max_megabytes is 1–500."));
        }
        if self.flash_hold_seconds.is_some_and(|s| !s.is_finite() || !(0.0..=10.0).contains(&s)) {
            return Err(invalid("flash_hold_seconds is 0–10."));
        }
        if self.trail_seconds.is_some_and(|s| !s.is_finite() || !(0.0..=MAX_TRAIL_SECONDS).contains(&s)) {
            return Err(invalid("trail_seconds is 0–3."));
        }
        for still in &self.stills {
            let path = std::path::Path::new(&still.path);
            let ext_ok = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("webp")
            });
            if !path.is_absolute() || !ext_ok || matches!(still.at, StillAt::Seconds(s) if !s.is_finite() || s < 0.0) {
                return Err(invalid("A still's path is absolute and ends in .png or .webp; its seconds are 0 or more."));
            }
        }
        let duration = match self.end_seconds {
            Some(end) => {
                if !self.start_seconds.is_finite() || self.start_seconds < 0.0 || !end.is_finite() {
                    return Err(invalid(
                        "Start at 0 s or later; the clip's duration must be positive and no more than 60 seconds.",
                    ));
                }
                let span = end - self.start_seconds;
                let output_duration = if self.shot.is_empty() {
                    span / self.time_scale.unwrap_or(1.0)
                } else {
                    span
                };
                if !output_duration.is_finite() || output_duration <= 0.0 || output_duration > 60.0 {
                    return Err(invalid(
                        "Start at 0 s or later; the clip's duration must be positive and no more than 60 seconds.",
                    ));
                }
                output_duration
            }
            None => {
                if !self.start_seconds.is_finite() || self.start_seconds < 0.0 {
                    return Err(invalid(
                        "Start at 0 s or later; the clip's duration must be positive and no more than 60 seconds.",
                    ));
                }
                1.0
            }
        };
        if self.width == 0
            || self.height == 0
            || self.width > 1920
            || self.height > 1080
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
            || !(1..=60).contains(&self.fps)
            || (duration * f64::from(self.fps)).ceil() > 1800.0
        {
            return Err(invalid(
                "Use even dimensions up to 1920×1080, 1–60 fps, and at most 1800 frames.",
            ));
        }
        if let Some(camera) = self.camera.take() {
            if !self.camera_keyframes.is_empty() {
                return Err(invalid(
                    "Choose a fixed camera or camera keyframes, not both.",
                ));
            }
            self.camera_keyframes.push(CameraKeyframe {
                at_seconds: 0.0,
                camera,
            });
        }
        if self.camera_keyframes.len() > 64 {
            return Err(invalid("Provide at most 64 camera keyframes."));
        }
        let mut previous = -1.0;
        for frame in &mut self.camera_keyframes {
            if !frame.at_seconds.is_finite()
                || frame.at_seconds < 0.0
                || frame.at_seconds > duration
                || frame.at_seconds <= previous
            {
                return Err(invalid(
                    "Camera keyframe times must be increasing and within the clip.",
                ));
            }
            frame.camera = frame.camera.clone().validated()?;
            previous = frame.at_seconds;
        }
        if self
            .camera_keyframes
            .first()
            .is_some_and(|frame| frame.at_seconds != 0.0)
        {
            return Err(invalid("The first camera keyframe must start at zero."));
        }
        Ok(self)
    }

    /// Output video duration in seconds when `end_seconds` is given (`None` for a shot whose end comes from simulation).
    pub fn output_duration_seconds(&self) -> Option<f64> {
        self.end_seconds.map(|end| {
            let span = end - self.start_seconds;
            if self.shot.is_empty() {
                span / self.time_scale.unwrap_or(1.0)
            } else {
                span
            }
        })
    }

    /// Output frames for an output video duration in seconds.
    pub fn frames_for_duration(&self, output_seconds: f64) -> u32 {
        (output_seconds * f64::from(self.fps)).ceil().max(1.0) as u32
    }

    /// Frames from the start to `end` (the request's end, or the end its shot resolves to).
    pub fn frames_until(&self, end: f64) -> u32 {
        let span = end - self.start_seconds;
        let output_seconds = if self.shot.is_empty() {
            span / self.time_scale.unwrap_or(1.0)
        } else {
            span
        };
        self.frames_for_duration(output_seconds)
    }

    /// Its frames, when its end is given.
    pub fn frame_count(&self) -> Option<u32> {
        self.output_duration_seconds().map(|d| self.frames_for_duration(d))
    }

    /// Scene clock timestamp at `elapsed` seconds into the output clip (for non-shot requests).
    pub fn scene_time_at(&self, elapsed: f64) -> f64 {
        let scale = self.time_scale.unwrap_or(1.0);
        let t = self.start_seconds + elapsed.max(0.0) * scale;
        match self.end_seconds {
            Some(end) if self.shot.is_empty() => t.min(end),
            _ => t,
        }
    }

    pub fn camera_at(&self, seconds: f64) -> Option<CameraPose> {
        let frames = &self.camera_keyframes;
        if frames.is_empty() {
            return None;
        }
        let Some(next) = frames.iter().position(|frame| frame.at_seconds > seconds) else {
            return frames.last().map(|frame| frame.camera.clone());
        };
        if next == 0 {
            return Some(frames[0].camera.clone());
        }
        let a = &frames[next - 1];
        let b = &frames[next];
        let t = ((seconds - a.at_seconds) / (b.at_seconds - a.at_seconds)) as f32;
        let lerp = |x: f32, y: f32| x + (y - x) * t;
        let yaw_delta =
            (b.camera.yaw_degrees - a.camera.yaw_degrees + 180.0).rem_euclid(360.0) - 180.0;
        Some(CameraPose {
            position: std::array::from_fn(|i| lerp(a.camera.position[i], b.camera.position[i])),
            pitch_degrees: lerp(a.camera.pitch_degrees, b.camera.pitch_degrees),
            yaw_degrees: (a.camera.yaw_degrees + yaw_delta * t + 180.0).rem_euclid(360.0) - 180.0,
            eye_height_units: lerp(a.camera.eye_height_units, b.camera.eye_height_units),
            vertical_fov_degrees: lerp(
                a.camera.vertical_fov_degrees,
                b.camera.vertical_fov_degrees,
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_spread_sums_and_ranks_its_samples() {
        let spread = Spread::of(&[4.0, 1.0, 3.0, 2.0, 10.0]);
        assert_eq!(spread, Spread { total_ms: 20.0, median_ms: 3.0, p95_ms: 10.0, max_ms: 10.0 });
        assert_eq!(Spread::of(&[]), Spread::default());
    }
    #[test]
    fn moving_camera_crosses_the_yaw_seam_on_the_short_path() {
        let pose = |yaw| CameraPose {
            position: [0.0, 0.0, 0.0],
            pitch_degrees: 0.0,
            yaw_degrees: yaw,
            eye_height_units: 0.0,
            vertical_fov_degrees: 73.0,
        };
        let request = VideoRequest {
            scene: Scene::new("de_dust2"),
            start_seconds: 1.0,
            end_seconds: Some(3.0),
            time_scale: None,
            width: 1280,
            height: 720,
            fps: 30,
            camera: None,
            camera_keyframes: vec![
                CameraKeyframe {
                    at_seconds: 0.0,
                    camera: pose(170.0),
                },
                CameraKeyframe {
                    at_seconds: 2.0,
                    camera: pose(-170.0),
                },
            ],
            view: None,
            throw: None,
            spectate: None,
            shot: Vec::new(),
            arcs: false,
            samples: None,
            stills: Vec::new(),
            max_megabytes: None,
            encoder: VideoEncoder::default(),
            quality: None,
            tactical: false,
            flash_hold_seconds: None,
            show_players: None,
            xray_players: None,
            show_hud: None,
            show_tracers: None,
            show_weapons: None,
            show_roster: None,
            pov_flash_overlay: None,
            pov_scope_overlay: None,
            trail_seconds: None,
        }
        .validated()
        .unwrap();
        assert_eq!(request.frame_count(), Some(60));
        assert_eq!(request.camera_at(1.0).unwrap().yaw_degrees, -180.0);
    }
    #[test]
    fn rejects_invalid_clip_sizes_and_ambiguous_camera_inputs() {
        let json = serde_json::json!({"scene":{"map":"de_dust2","throws":[{"grenade":"smoke","feet":[0,0,0],"pitch":0,"yaw":0}]},"start_seconds":0.0,"end_seconds":2.0,"width":1279});
        let error = serde_json::from_value::<VideoRequest>(json)
            .unwrap()
            .validated()
            .unwrap_err();
        assert_eq!(error.code, "invalid_video");
        let json = serde_json::json!({"scene":{"map":"de_dust2","throws":[{"grenade":"smoke","feet":[0,0,0],"pitch":0,"yaw":0}]},"start_seconds":0.0,"end_seconds":2.0,"camera":{"position":[0,0,0],"pitch_degrees":0,"yaw_degrees":0},"camera_keyframes":[{"at_seconds":0,"camera":{"position":[1,0,0],"pitch_degrees":0,"yaw_degrees":0}}]});
        let error = serde_json::from_value::<VideoRequest>(json)
            .unwrap()
            .validated()
            .unwrap_err();
        assert_eq!(error.code, "invalid_video");
    }

    #[test]
    fn absent_camera_follows_a_throw_of_the_scene() {
        let json = serde_json::json!({"scene":{"map":"de_dust2","throws":[{"grenade":"smoke","feet":[0,0,0],"pitch":0,"yaw":0}]},"start_seconds":0.0,"end_seconds":2.0});
        let request = serde_json::from_value::<VideoRequest>(json)
            .unwrap()
            .validated()
            .unwrap();
        assert_eq!(
            (
                request.width,
                request.height,
                request.fps,
                request.frame_count()
            ),
            (1280, 720, 30, Some(60))
        );
        assert!(request.camera_at(0.5).is_none());
        // a view needs a throw to be of, and one the scene has
        let json = serde_json::json!({"scene":{"map":"de_dust2"},"start_seconds":0.0,"end_seconds":2.0});
        assert_eq!(serde_json::from_value::<VideoRequest>(json).unwrap().validated().unwrap_err().code, "invalid_video");
        let json = serde_json::json!({"scene":{"map":"de_dust2","throws":[{"grenade":"he","feet":[0,0,0],"pitch":0,"yaw":0}]},"start_seconds":0.0,"end_seconds":2.0,"throw":1});
        assert_eq!(serde_json::from_value::<VideoRequest>(json).unwrap().validated().unwrap_err().code, "invalid_video");
    }

    #[test]
    fn a_shot_follows_then_orbits_and_ends_the_clip() {
        let scene = serde_json::json!({"map":"de_mirage","throws":[{"grenade":"smoke","feet":[0,0,0],"pitch":0,"yaw":0}]});
        let json = serde_json::json!({"scene":scene,"shot":[{"move":"follow","throw":0,"after_seconds":1},{"move":"orbit","throw":0}]});
        let request = serde_json::from_value::<VideoRequest>(json).unwrap().validated().unwrap();
        assert_eq!(request.shot[1], ShotMove::Orbit { throw: 0, radius: 350.0, height: 120.0, seconds: 8.0, degrees: 360.0, start_degrees: None, time_scale: None });
        assert_eq!(request.frame_count(), None, "a shot's end is resolved against the simulation");
        assert_eq!(request.frames_until(10.0), 300);
        let bad = |shot: serde_json::Value| serde_json::from_value::<VideoRequest>(serde_json::json!({"scene":scene,"shot":shot})).unwrap().validated().unwrap_err().code;
        assert_eq!(bad(serde_json::json!([{"move":"orbit","throw":1}])), "invalid_video");
        assert_eq!(bad(serde_json::json!([{"move":"orbit","throw":0,"radius":5}])), "invalid_video");
        assert_eq!(bad(serde_json::json!([{"move":"orbit","throw":0,"seconds":61}])), "invalid_video");
        let both = serde_json::json!({"scene":scene,"view":"orbit","shot":[{"move":"follow","throw":0}]});
        assert_eq!(serde_json::from_value::<VideoRequest>(both).unwrap().validated().unwrap_err().code, "invalid_video");
        // with no camera at all, a throw's lineup video
        let plain = serde_json::from_value::<VideoRequest>(serde_json::json!({"scene":scene})).unwrap().validated().unwrap();
        assert_eq!(plain.shot, [ShotMove::Lineup { throw: 0, seconds: None, after_player: false }]);
        let stills = serde_json::json!({"scene":scene,"stills":[{"at":"aim_point","path":"/tmp/a.png"},{"at":2.5,"path":"/tmp/b.webp"}]});
        let stills = serde_json::from_value::<VideoRequest>(stills).unwrap().validated().unwrap().stills;
        assert_eq!((stills[0].at, stills[1].at), (StillAt::Moment(Moment::AimPoint), StillAt::Seconds(2.5)));
        let relative = serde_json::json!({"scene":scene,"stills":[{"at":"aim","path":"a.png"}]});
        assert_eq!(serde_json::from_value::<VideoRequest>(relative).unwrap().validated().unwrap_err().code, "invalid_video");
    }

    #[test]
    fn orbit_point_and_overview_shots_and_tactical_options_validate() {
        let scene = serde_json::json!({
            "map": "de_nuke",
            "throws": [
                {"grenade": "smoke", "feet": [100, -900, -415], "pitch": -20, "yaw": 45, "side": "t"},
                {"grenade": "molotov", "feet": [200, -850, -415], "pitch": -10, "yaw": 90, "side": "t", "effect_duration": 2.77}
            ],
            "players": [
                {"name": "donk", "side": "t", "samples": [{"t": 0.0, "feet": [100, -900, -415], "pitch": 0, "yaw": 45}]}
            ],
            "round": {"number": 3, "clock_offset": 30.0}
        });

        // OrbitPoint defaults + Overview defaults
        let req = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [
                {"move": "orbit_point", "focus": [400, -1100, -380]},
                {"move": "overview"}
            ],
            "tactical": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(
            req.shot[0],
            ShotMove::OrbitPoint {
                focus: [400.0, -1100.0, -380.0],
                radius: 550.0,
                height: 260.0,
                seconds: 8.0,
                degrees: 90.0,
                start_degrees: None,
                fov: None,
                time_scale: None,
            }
        );
        assert_eq!(
            req.shot[1],
            ShotMove::Overview {
                throws: vec![],
                include_players: true,
                seconds: 8.0,
                degrees: 60.0,
                start_degrees: None,
                height: None,
                radius: None,
                fov: None,
                time_scale: None,
            }
        );
        assert_eq!((req.shot[0].throw(), req.shot[0].seconds()), (None, Some(8.0)));
        assert_eq!((req.shot[1].throw(), req.shot[1].seconds()), (None, Some(8.0)));
        assert_eq!(req.effective_flash_hold_seconds(), TACTICAL_FLASH_HOLD_SECONDS);
        assert_eq!(req.effective_trail_seconds(), TACTICAL_TRAIL_SECONDS);
        assert!(req.show_players_enabled());
        assert!(req.xray_players_enabled());
        assert!(req.show_hud_enabled());
        assert!(req.show_tracers_enabled());
        assert!(req.show_weapons_enabled());
        assert!(req.show_roster_enabled());

        // Custom OrbitPoint (height up to 2500, fov 20..=110) on a throw-less scene
        let empty_scene = serde_json::json!({"map": "de_mirage"});
        let custom_orbit = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": empty_scene,
            "shot": [{"move": "orbit_point", "focus": [0, 0, 0], "radius": 900, "height": 2500, "seconds": 12, "degrees": -45, "start_degrees": 135, "fov": 60}]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(custom_orbit.effective_flash_hold_seconds(), 0.0);
        assert_eq!(custom_orbit.effective_trail_seconds(), 0.0);
        assert!(!custom_orbit.show_players_enabled());
        assert!(!custom_orbit.xray_players_enabled());
        assert!(!custom_orbit.show_hud_enabled());
        assert!(!custom_orbit.show_tracers_enabled());
        assert!(custom_orbit.show_weapons_enabled());
        assert!(!custom_orbit.show_roster_enabled());
        let plain_json = serde_json::to_string(&custom_orbit).unwrap();
        assert!(
            !plain_json.contains("tactical")
                && !plain_json.contains("flash_hold_seconds")
                && !plain_json.contains("trail_seconds")
                && !plain_json.contains("show_players")
                && !plain_json.contains("xray_players")
                && !plain_json.contains("show_hud")
                && !plain_json.contains("show_tracers")
                && !plain_json.contains("show_weapons")
                && !plain_json.contains("show_roster")
        );

        // Overview works on a throw-less scene when players exist and include_players is true
        let players_only = serde_json::json!({
            "map": "de_mirage",
            "players": [{"name": "a", "side": "ct", "samples": [{"t": 0.0, "feet": [0, 0, 0], "pitch": 0, "yaw": 0}]}]
        });
        let ov_players = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": players_only,
            "shot": [{"move": "overview", "height": 400, "radius": 700, "start_degrees": 20, "fov": 68}]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert!(ov_players.show_players_enabled());
        assert!(!ov_players.show_hud_enabled());
        assert!(matches!(ov_players.shot[0], ShotMove::Overview { fov: Some(f), .. } if (f - 68.0).abs() < 1e-9));

        // Explicit tactical overrides take precedence
        let overridden = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [{"move": "overview", "throws": [0, 1], "include_players": false}],
            "tactical": true,
            "flash_hold_seconds": 3.5,
            "trail_seconds": 0.0,
            "show_players": false,
            "xray_players": false,
            "show_hud": false,
            "show_tracers": false,
            "show_weapons": false,
            "show_roster": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(overridden.effective_flash_hold_seconds(), 3.5);
        assert_eq!(overridden.effective_trail_seconds(), 0.0);
        assert!(!overridden.show_players_enabled());
        assert!(!overridden.xray_players_enabled());
        assert!(!overridden.show_hud_enabled());
        assert!(!overridden.show_tracers_enabled());
        assert!(!overridden.show_weapons_enabled());
        assert!(overridden.show_roster_enabled());

        // Non-tactical request with explicit trail_seconds up to MAX_TRAIL_SECONDS
        let explicit_trail = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [{"move": "overview"}],
            "trail_seconds": 3.0
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(explicit_trail.effective_trail_seconds(), 3.0);

        // Non-tactical scene with round still enables HUD by default
        let with_round = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [{"move": "overview"}]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert!(with_round.show_hud_enabled());
        assert!(!with_round.xray_players_enabled());

        // Validation rejections
        let bad = |val: serde_json::Value| serde_json::from_value::<VideoRequest>(val).unwrap().validated().unwrap_err().code;
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "orbit_point", "focus": [0,0,0], "fov": 15}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "orbit_point", "focus": [0,0,0], "fov": 120}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "orbit_point", "focus": [0,0,0], "height": 2600}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "orbit_point", "focus": [0,0,0], "radius": 10}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview", "throws": [5]}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview", "fov": 15}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview", "fov": 120}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": empty_scene, "shot": [{"move": "overview"}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": players_only, "shot": [{"move": "overview", "include_players": false}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview"}], "flash_hold_seconds": 10.5})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview"}], "flash_hold_seconds": -0.1})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview"}], "trail_seconds": 3.1})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview"}], "trail_seconds": -0.01})), "invalid_video");
        let nan_req = VideoRequest { trail_seconds: Some(f64::NAN), ..explicit_trail.clone() };
        assert_eq!(nan_req.validated().unwrap_err().code, "invalid_video");
        let inf_req = VideoRequest { trail_seconds: Some(f64::INFINITY), ..explicit_trail };
        assert_eq!(inf_req.validated().unwrap_err().code, "invalid_video");

        let _ = schemars::schema_for!(VideoRequest);
    }
    #[test]
    fn spectate_shot_and_view_validate_and_default_xray_off() {
        let scene = serde_json::json!({
            "map": "de_mirage",
            "players": [
                {"name": "m0NESY", "side": "ct", "samples": [
                    {"t": 0.0, "feet": [0, 0, 0], "pitch": 0, "yaw": 0, "weapon": "awp"},
                    {"t": 8.0, "feet": [100, 0, 0], "pitch": 0, "yaw": 45, "weapon": "awp"}
                ]},
                {"name": "empty", "side": "t", "samples": []}
            ],
            "round": {"number": 17, "clock_offset": 60.0}
        });

        // ShotMove::Spectate by name, tactical=true defaults xray to false for honest sightlines
        let by_name = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [{"move": "spectate", "player": "m0NESY", "seconds": 6.0}],
            "tactical": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(by_name.shot[0], ShotMove::Spectate { player: PlayerRef::Name("m0NESY".into()), seconds: Some(6.0), time_scale: None });
        assert!(by_name.is_spectate_only());
        assert!(!by_name.xray_players_enabled());
        assert!(by_name.show_players_enabled());
        assert!(by_name.show_hud_enabled());

        // Explicit xray_players: true overrides default
        let with_xray = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [{"move": "spectate", "player": 0}],
            "tactical": true,
            "xray_players": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(with_xray.shot[0], ShotMove::Spectate { player: PlayerRef::Index(0), seconds: None, time_scale: None });
        assert!(with_xray.xray_players_enabled());
        assert!(with_xray.xray_for_spectate(true));

        // Mixed Overview + Spectate keeps overview xray on and spectate xray off when xray_players is omitted
        let mixed = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [{"move": "overview", "seconds": 4.0}, {"move": "spectate", "player": "m0n", "seconds": 4.0}],
            "tactical": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert!(!mixed.is_spectate_only());
        assert!(mixed.xray_for_spectate(false));
        assert!(!mixed.xray_for_spectate(true));

        // Top-level `spectate` field works without `end_seconds` (promoted to ShotMove::Spectate) and with `end_seconds`
        let top_auto = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "spectate": "m0NESY",
            "tactical": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(top_auto.shot, [ShotMove::Spectate { player: PlayerRef::Index(0), seconds: None, time_scale: None }]);
        assert!(!top_auto.xray_players_enabled());

        let top_timed = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "spectate": "m0NESY",
            "start_seconds": 1.0,
            "end_seconds": 5.0,
            "tactical": true
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(top_timed.view, Some(ViewName::Spectate));
        assert_eq!(top_timed.spectate, Some(PlayerRef::Name("m0NESY".into())));
        assert!(!top_timed.xray_players_enabled());

        // Validation rejections: unknown player, empty samples, negative/excess seconds, ambiguous camera+spectate
        let bad = |val: serde_json::Value| serde_json::from_value::<VideoRequest>(val).unwrap().validated().unwrap_err().code;
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "spectate", "player": "nobody"}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "spectate", "player": 1}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "spectate", "player": 0, "seconds": 0.0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "spectate", "player": 0, "seconds": 61.0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "spectate": 0, "view": "orbit", "end_seconds": 4.0})), "invalid_video");
    }

    #[test]
    fn time_scale_and_freeze_validation_and_backwards_compatibility() {
        let scene = serde_json::json!({
            "map": "de_nuke",
            "throws": [
                {"grenade": "smoke", "feet": [100, -900, -415], "pitch": -20, "yaw": 45},
                {
                    "grenade": "flash",
                    "feet": [120, -880, -415],
                    "pitch": -15,
                    "yaw": 60,
                    "player": {
                        "samples": [
                            {"t": -1.0, "feet": [120, -880, -415], "pitch": -15, "yaw": 60},
                            {"t": 0.0, "feet": [120, -880, -415], "pitch": -15, "yaw": 60}
                        ]
                    }
                }
            ]
        });

        // Omitting time_scale preserves 1.0x and omits the field from serialized JSON
        let plain = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "shot": [
                {"move": "follow", "throw": 0},
                {"move": "orbit_point", "focus": [400, -1100, -380], "seconds": 4.0},
                {"move": "overview", "seconds": 4.0}
            ]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(plain.shot.iter().map(ShotMove::time_scale).collect::<Vec<_>>(), vec![1.0, 1.0, 1.0]);
        assert!(!serde_json::to_string(&plain).unwrap().contains("time_scale"));

        // Per-move slow-mo, fast-forward, 0.0 freeze, and dedicated Freeze variants
        let timed = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "start_seconds": 10.0,
            "shot": [
                {"move": "follow", "throw": 0, "time_scale": 0.5},
                {"move": "orbit_point", "focus": [400, -1100, -380], "seconds": 4.0, "time_scale": 0.25},
                {"move": "freeze", "seconds": 2.5, "degrees": 40.0},
                {"move": "freeze", "seconds": 1.5},
                {"move": "freeze", "seconds": 2.0, "camera": {"position": [0, 0, 100], "pitch_degrees": 10, "yaw_degrees": 0}},
                {"move": "freeze", "seconds": 2.0, "focus": [400, -1100, -380], "radius": 450, "height": 220, "degrees": 30, "fov": 75},
                {"move": "freeze", "seconds": 2.0, "throw": 0, "degrees": 45},
                {"move": "overview", "seconds": 3.0, "time_scale": -0.0},
                {"move": "hold", "camera": {"position": [0, 0, 100], "pitch_degrees": 0, "yaw_degrees": 0}, "seconds": 2.0, "time_scale": 4.0},
                {"move": "thrower", "throw": 0, "seconds": 1.0, "time_scale": 0.1},
                {"move": "player", "throw": 1, "time_scale": 0.25}
            ]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(timed.shot[0].time_scale(), 0.5);
        assert_eq!(timed.shot[1].time_scale(), 0.25);
        assert_eq!(timed.shot[2].time_scale(), 0.0);
        assert_eq!(timed.shot[7].time_scale(), 0.0);
        assert!(!timed.shot[7].time_scale().is_sign_negative());
        assert_eq!(timed.shot[8].time_scale(), 4.0);
        assert_eq!(timed.shot[9].time_scale(), 0.1);
        assert_eq!(timed.shot[10].time_scale(), 0.25);

        // Validation rejections
        let bad = |val: serde_json::Value| serde_json::from_value::<VideoRequest>(val).unwrap().validated().unwrap_err().code;
        // Out-of-range time_scale values
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview", "seconds": 4.0, "time_scale": -0.5}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview", "seconds": 4.0, "time_scale": 0.05}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "overview", "seconds": 4.0, "time_scale": 4.5}]})), "invalid_video");
        // Follow and Player cannot freeze (0.0)
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "follow", "throw": 0, "time_scale": 0.0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "player", "throw": 1, "time_scale": 0.0}]})), "invalid_video");
        // Freeze mutual exclusions & bounds
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 2.0, "camera": {"position": [0,0,0], "pitch_degrees": 0, "yaw_degrees": 0}, "degrees": 30}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 2.0, "focus": [0,0,0], "throw": 0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 2.0, "throw": 9}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 0.0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 61.0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 2.0, "focus": [0,0,0], "fov": 10}]})), "invalid_video");
        // Bare Freeze starting an empty scene has nothing to frame
        let empty_scene = serde_json::json!({"map": "de_nuke"});
        assert_eq!(bad(serde_json::json!({"scene": empty_scene, "shot": [{"move": "freeze", "seconds": 2.0}]})), "invalid_video");
        // deny_unknown_fields remains enforced
        assert!(serde_json::from_value::<VideoRequest>(serde_json::json!({"scene": scene, "shot": [{"move": "freeze", "seconds": 2.0, "bogus": 1}]})).is_err());
        assert!(serde_json::from_value::<VideoRequest>(serde_json::json!({"scene": scene, "unknown_key": true})).is_err());
    }

    #[test]
    fn output_duration_and_frame_limits_apply_to_output_video_not_scene_span() {
        let scene = serde_json::json!({
            "map": "de_mirage",
            "throws": [{"grenade": "smoke", "feet": [0, 0, 0], "pitch": 0, "yaw": 0}]
        });
        let cam = serde_json::json!({"position": [0, 0, 100], "pitch_degrees": 10, "yaw_degrees": 0});

        // 120 s scene span at 4.0x => 30 s output (900 frames at 30 fps) — valid!
        let fast = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "start_seconds": 0.0,
            "end_seconds": 120.0,
            "time_scale": 4.0,
            "fps": 30,
            "camera_keyframes": [
                {"at_seconds": 0.0, "camera": cam},
                {"at_seconds": 15.0, "camera": cam},
                {"at_seconds": 30.0, "camera": cam}
            ]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(fast.output_duration_seconds(), Some(30.0));
        assert_eq!(fast.frame_count(), Some(900));
        assert_eq!(fast.scene_time_at(0.0), 0.0);
        assert_eq!(fast.scene_time_at(15.0), 60.0);
        assert_eq!(fast.scene_time_at(30.0), 120.0);

        // 2 s scene span at 0.25x => 8 s output (240 frames at 30 fps), keyframes span 0..=8 s!
        let slow = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "start_seconds": 10.0,
            "end_seconds": 12.0,
            "time_scale": 0.25,
            "fps": 30,
            "camera_keyframes": [
                {"at_seconds": 0.0, "camera": cam},
                {"at_seconds": 4.0, "camera": cam},
                {"at_seconds": 8.0, "camera": cam}
            ]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(slow.output_duration_seconds(), Some(8.0));
        assert_eq!(slow.frame_count(), Some(240));
        assert_eq!(slow.scene_time_at(0.0), 10.0);
        assert_eq!(slow.scene_time_at(4.0), 11.0);
        assert_eq!(slow.scene_time_at(8.0), 12.0);
        assert_eq!(slow.scene_time_at(9.0), 12.0);

        // Shot with 100 s scene span (25 s output @ 4.0x) is valid because output duration <= 60 s and frames <= 1800
        let fast_shot = serde_json::from_value::<VideoRequest>(serde_json::json!({
            "scene": scene,
            "fps": 30,
            "shot": [{"move": "overview", "seconds": 25.0, "time_scale": 4.0}]
        }))
        .unwrap()
        .validated()
        .unwrap();
        assert_eq!(fast_shot.shot[0].time_scale(), 4.0);

        // Rejections against output duration / frame limits
        let bad = |val: serde_json::Value| serde_json::from_value::<VideoRequest>(val).unwrap().validated().unwrap_err().code;
        // 20 s scene span at 0.25x => 80 s output (> 60 s)
        assert_eq!(bad(serde_json::json!({"scene": scene, "start_seconds": 0.0, "end_seconds": 20.0, "time_scale": 0.25, "camera": cam})), "invalid_video");
        // 10 s scene span at 0.25x @ 60 fps => 40 s output, 2400 frames (> 1800)
        assert_eq!(bad(serde_json::json!({"scene": scene, "start_seconds": 0.0, "end_seconds": 10.0, "time_scale": 0.25, "fps": 60, "camera": cam})), "invalid_video");
        // Keyframe past output duration (30 s) even though within scene span (120 s)
        assert_eq!(bad(serde_json::json!({"scene": scene, "start_seconds": 0.0, "end_seconds": 120.0, "time_scale": 4.0, "camera_keyframes": [{"at_seconds": 0.0, "camera": cam}, {"at_seconds": 35.0, "camera": cam}]})), "invalid_video");
        // Top-level time_scale = 0.0 rejected for non-shot clips
        assert_eq!(bad(serde_json::json!({"scene": scene, "start_seconds": 0.0, "end_seconds": 2.0, "time_scale": 0.0, "camera": cam})), "invalid_video");
        // Top-level time_scale rejected alongside shot or default lineup
        assert_eq!(bad(serde_json::json!({"scene": scene, "time_scale": 0.5, "shot": [{"move": "overview", "seconds": 4.0}]})), "invalid_video");
        assert_eq!(bad(serde_json::json!({"scene": scene, "time_scale": 0.5})), "invalid_video");
        // Fixed-duration shot exceeding 1800 frames at 60 fps rejected early
        assert_eq!(bad(serde_json::json!({"scene": scene, "fps": 60, "shot": [{"move": "overview", "seconds": 35.0}]})), "invalid_video");

        // JSON schema exports time_scale and freeze
        let schema = serde_json::to_string(&schemars::schema_for!(VideoRequest)).unwrap();
        assert!(schema.contains("\"time_scale\"") && schema.contains("\"freeze\""));
    }

    #[test]
    fn frame_timings_backward_compat_and_spread() {
        // Older payloads without rendered_frames / cached_frames still deserialize cleanly
        let legacy = serde_json::json!({
            "frames": 100,
            "camera": { "total_ms": 1.0, "median_ms": 0.01, "p95_ms": 0.02, "max_ms": 0.05 },
            "record": { "total_ms": 50.0, "median_ms": 0.5, "p95_ms": 1.0, "max_ms": 2.0 },
            "wait": { "total_ms": 200.0, "median_ms": 2.0, "p95_ms": 4.0, "max_ms": 8.0 },
            "convert": { "total_ms": 0.0, "median_ms": 0.0, "p95_ms": 0.0, "max_ms": 0.0 },
            "stills": { "total_ms": 0.0, "median_ms": 0.0, "p95_ms": 0.0, "max_ms": 0.0 },
            "write": { "total_ms": 10.0, "median_ms": 0.1, "p95_ms": 0.2, "max_ms": 0.5 }
        });
        let parsed: FrameTimings = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.frames, 100);
        assert_eq!(parsed.rendered_frames, 0);
        assert_eq!(parsed.cached_frames, 0);

        let empty = Spread::of(&[]);
        assert_eq!(empty, Spread::default());

        let s = Spread::of(&[4.0, 1.0, 2.0, 3.0, 10.0]);
        assert!((s.total_ms - 20.0).abs() < 1e-9);
        assert_eq!(s.median_ms, 3.0);
        assert_eq!(s.max_ms, 10.0);
    }
}

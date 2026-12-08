//! The simulator's state and what it asks of the threads: the maps (the shown one, the ones kept on the GPU beside it,
//! one being opened), the game's effect files, the camera each map was last shown from, and the scene (scene.rs) with
//! its simulations. The window (main.rs) draws it and feeds it input.

use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::DVec3;
use nades_control::SceneSummary;
use nades_control::scene::{Scene, ViewName};
use nades_render::Gpu;
use nades_render::map::{FrameEffects, Map};
use nades_scene::camera::View as CsView;

use crate::collider::SharedCollider;
use crate::resident::{self, Resident};
use crate::scene::SceneState;
use crate::shell::{self, Action};
use crate::{sim, state};

pub use crate::assets::packed_maps;

pub fn cs_view((eye, pitch, yaw, fov): state::Camera) -> CsView {
    CsView { eye: DVec3::from_array(eye), pitch, yaw, fov }
}

pub fn camera_of(v: &CsView) -> state::Camera {
    ([v.eye.x, v.eye.y, v.eye.z], v.pitch, v.yaw, v.fov)
}

/// The 3D view's size in pixels for a window of `window` points at `scale`: the whole window, or the window less the
/// shell's panels when the shell shows.
pub fn view_size(window: (f64, f64), scale: f64) -> (u32, u32) {
    let (panels_x, panels_y) = if shell::shown() { (f64::from(shell::LEFT + shell::RIGHT), f64::from(shell::TOP + shell::BOTTOM)) } else { (0.0, 0.0) };
    let w = (window.0 - panels_x).max(64.0);
    let h = (window.1 - panels_y).max(64.0);
    ((w * scale).round() as u32, (h * scale).round() as u32)
}

/// The light the map lends a smoke: towards its sun, in Hammer units' axes.
pub fn toward_sun(map: &Map) -> DVec3 {
    let s = map.toward_sun();
    DVec3::new(s.x.into(), s.y.into(), s.z.into())
}

/// A CS2 camera as app control's pose: the eye itself (no eye height), its angles and field of view.
pub fn pose_of(v: &CsView) -> nades_control::CameraPose {
    nades_control::CameraPose { position: [v.eye.x as f32, v.eye.y as f32, v.eye.z as f32], pitch_degrees: v.pitch as f32, yaw_degrees: v.yaw as f32, eye_height_units: 0.0, vertical_fov_degrees: v.fov as f32 }
}

/// A map being loaded for the map selector: its name, and the thread's answer.
type MapLoad = (String, std::sync::mpsc::Receiver<anyhow::Result<Map>>);

/// Interactive tactical visualization flags for the live window (plumbed from CLI flags and toggled via
/// keyboard hotkeys or the `--ui` developer shell).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TacticalOptions {
    /// Mid-round tactical mode (enables lingering flash markers and suppresses throw-tool preview clutter).
    pub tactical: bool,
    /// Seconds to keep recent flash detonations visible as 3D tactical markers (0 = disabled).
    pub flash_hold_seconds: f64,
    /// Duration of fading 3D grenade flight trails in seconds (`0.0` disables with zero overhead).
    pub trail_seconds: f64,
    /// Draw 3D tactical players from `scene.players`.
    pub show_players: bool,
    /// Draw occluded-only X-ray silhouettes behind walls and smoke (`X` hotkey).
    pub xray_players: bool,
    /// Draw tactical HUD overlays: round pill, projected nameplates, spectate badge, and caption (`H` hotkey).
    pub show_hud: bool,
    /// Draw short-lived 3D gunfire bullet tracer lines.
    pub show_tracers: bool,
    /// Display short weapon tags on projected player nameplates.
    pub show_weapons: bool,
    /// Draw left/right team roster strips when HUD is visible.
    pub show_roster: bool,
    /// Composite first-person flash-blind whiteout overlay in POV views.
    pub pov_flash_overlay: bool,
    /// Apply sniper scope zoom FOV and circular scope mask in POV views.
    pub pov_scope_overlay: bool,
}

/// CLI options applied when opening a scene file in the interactive window.
#[derive(Debug, Clone, Default)]
pub struct SceneLaunchOptions {
    pub time: Option<f64>,
    pub view: Option<ViewName>,
    pub throw: Option<usize>,
    pub spectate: Option<usize>,
    pub arcs: bool,
    pub tactical: bool,
    pub flash_hold_seconds: Option<f64>,
    pub trail_seconds: Option<f64>,
    pub show_players: Option<bool>,
    pub xray_players: Option<bool>,
    pub show_hud: Option<bool>,
    pub show_tracers: Option<bool>,
    pub show_weapons: Option<bool>,
    pub show_roster: Option<bool>,
    pub pov_flash_overlay: Option<bool>,
    pub pov_scope_overlay: Option<bool>,
    pub frame_active: bool,
    pub setpos: Option<([f32; 3], [f32; 2], f32)>,
    pub fov: Option<f32>,
}

/// What the window adds to the map: the maps kept on the GPU, a map being loaded, the game's effect files, the shell's
/// state, and the 3D view's place between the shell's panels.
pub struct Sandbox {
    pub map: String,
    pub maps: Vec<String>,
    /// Active rendering quality preset (`low`, `medium`, `high`, `ultra`).
    pub quality: nades_render::Quality,
    /// True while `loading` is reloading the current map for a quality preset switch.
    reloading_quality: bool,
    /// The 3D view's rectangle in points.
    pub rect: egui::Rect,
    actions: Vec<Action>,
    /// The game's smoke noise and fire flipbooks on the GPU, made once and given to every map.
    effects: Option<(wgpu::Texture, Option<nades_render::throw::GpuBooks>)>,
    effects_files: Option<std::sync::mpsc::Receiver<(Option<nades_render::throw::Flipbooks>, Vec<u8>)>>,
    /// The other maps on the GPU, and the one being opened in the background (resident.rs).
    pub resident: Resident,
    /// Whether the other maps are still to be opened in the background, once the first frame is on screen (not in
    /// benches of one map).
    pub preload: bool,
    /// What the shown map holds on the GPU.
    pub shown_bytes: u64,
    /// A map picked while it was being opened in the background: shown when it arrives.
    picked: Option<String>,
    /// A map picked that was not on the GPU, loaded for the pick.
    loading: Option<MapLoad>,
    /// Where the last frame's time went on the window's thread (ms by part), for the maps bench.
    pub frame_parts: Vec<(&'static str, f64)>,
    /// The shown map's collider, built after the first frame.
    pub collider: SharedCollider,
    pub toward_sun: DVec3,
    /// Each map's last camera, as remembered (state.rs).
    pub cameras: std::collections::BTreeMap<String, state::Camera>,
    /// The camera the window draws from, until the person or a view moves it.
    pub remembered: Option<CsView>,
    pub notice: Option<String>,
    pub first_frame_ms: Option<f64>,
    /// Bench and screenshot runs draw from the bench camera, as M2's did.
    pub bench: bool,
    /// The camera was taken by hand (the fly keys) or by app control.
    pub free: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    copied_at: Option<Instant>,
    /// The scene on the shown map, and the other maps' kept.
    pub scene: SceneState,
    /// Active tactical visualization options (default all off until `--tactical`, `--spectate`, or a toggle turns them on).
    pub tactical: TacticalOptions,
    /// True when `--frame-active` (or the shell `Frame` button) is waiting for the collider and throws to finish before positioning the tactical vantage.
    pub pending_frame_active: bool,
    /// A camera to jump to once (standing on a picked spot).
    jump: Option<CsView>,
    /// The cursor over the window (points), and the orbit's drag from where.
    cursor: Option<egui::Pos2>,
    dragging: Option<egui::Pos2>,
    /// What the arcs on the GPU were built for.
    arcs_key: Option<crate::scene::ArcsKey>,
    /// What the last frame showed, and how many jittered frames of it are averaged.
    last_key: Option<[u64; 4]>,
    pub accumulated: u32,
}

impl Sandbox {
    pub fn new(map: &str, quality: nades_render::Quality, remembered: Option<state::Remembered>, bench: bool, rect: egui::Rect) -> Self {
        let camera = remembered.as_ref().and_then(|r| r.camera_on(map)).map(cs_view);
        let scenes = remembered.as_ref().map(|r| r.scenes.clone()).unwrap_or_default();
        let cameras = remembered.map(|r| r.cameras).unwrap_or_default();
        let mut resident = Resident::new(0);
        resident.quality = quality.config();
        Self {
            map: map.to_string(),
            maps: packed_maps(),
            quality,
            reloading_quality: false,
            rect,
            actions: Vec::new(),
            effects: None,
            effects_files: None,
            resident,
            preload: !bench,
            shown_bytes: 0,
            picked: None,
            loading: None,
            frame_parts: Vec::new(),
            collider: SharedCollider::default(),
            toward_sun: DVec3::Z,
            cameras,
            remembered: camera,
            notice: None,
            first_frame_ms: None,
            bench,
            free: camera.is_none(),
            wake: None,
            copied_at: None,
            scene: SceneState::new(map, scenes),
            tactical: TacticalOptions::default(),
            pending_frame_active: false,
            jump: None,
            cursor: None,
            dragging: None,
            arcs_key: None,
            last_key: None,
            accumulated: 0,
        }
    }

    /// After the first frame: the map's collider, and the game's flipbooks and smoke noise, on threads of their own.
    pub fn after_first_frame(&mut self, map: &Map, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake.clone());
        self.shown_bytes = map.gpu_bytes;
        self.resident.shared = Some(map.shared());
        self.build_collider();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("effects".into())
            .spawn(move || {
                let (noise, _, books) = crate::assets::effects();
                let _ = send.send((books, noise));
                wake();
            })
            .expect("an effects thread");
        self.effects_files = Some(receive);
    }

    /// Once the first frame is on screen (presented, and the window shown): the other packed maps, opened in the
    /// background one at a time, the ones looked at before first. Once only, and not in runs that time one map.
    pub fn open_other_maps(&mut self, gpu: &Gpu, name: &str) {
        if !self.preload || self.wake.is_none() {
            return;
        }
        self.preload = false;
        self.resident.cameras = self.cameras.clone();
        let looked_at: Vec<String> = self.cameras.keys().cloned().collect();
        self.resident.preload(looked_at.into_iter().chain(self.maps.iter().cloned()).filter(|m| m != name));
        self.resident.next(gpu, name, self.shown_bytes, self.wake.clone());
    }

    fn build_collider(&mut self) {
        let wake = self.wake.clone();
        self.collider = SharedCollider::build(self.map.clone(), move || {
            if let Some(wake) = &wake {
                wake();
            }
        });
    }

    /// Takes what the threads have finished; true when the picture may change.
    pub fn receive(&mut self, gpu: &Gpu, map: &mut Map, name: &mut String) -> bool {
        let mut changed = self.scene.receive();
        if let Some(files) = &self.effects_files
            && let Ok((books, noise)) = files.try_recv()
        {
            self.effects_files = None;
            let noise = nades_render::smoke::noise_texture(&gpu.device, &gpu.queue, &noise);
            self.effects = Some((noise, books.map(|b| b.upload(&gpu.device, &gpu.queue))));
            self.install_effects(gpu, map);
            changed = true;
        }
        if let Some((loading, answer)) = &self.loading
            && let Ok(result) = answer.try_recv()
        {
            let loading = loading.clone();
            let for_quality = std::mem::take(&mut self.reloading_quality);
            self.loading = None;
            match result {
                Ok(new) if for_quality => {
                    *map = new;
                    self.resident.shared = Some(map.shared());
                    self.install_effects(gpu, map);
                    self.shown_bytes = map.gpu_bytes;
                    self.arcs_key = None;
                    self.last_key = None;
                    if !self.bench {
                        self.preload = true;
                        self.open_other_maps(gpu, name);
                    }
                }
                Ok(new) => {
                    let old = std::mem::replace(map, new);
                    let from = std::mem::replace(name, loading);
                    self.keep(from, old, map.gpu_bytes);
                    self.switch_to(gpu, map, name);
                }
                Err(e) => self.notice = Some(format!("{loading}: {e:#}")),
            }
            changed = true;
        }
        // a map opened in the background: kept on the GPU; then the next one
        if let Some((opened, result, ms)) = self.resident.arrived() {
            match result {
                Ok(new) => {
                    eprintln!("resident: {opened} on the GPU in {ms:.0} ms, {:.0} MB", nades_render::memory::mb(new.gpu_bytes));
                    self.keep(opened.clone(), new, map.gpu_bytes);
                    if self.picked.as_deref() == Some(opened.as_str()) {
                        self.picked = None;
                        self.switch_resident(gpu, map, name, &opened);
                    }
                }
                Err(e) => {
                    eprintln!("resident: {opened}: {e:#}");
                    if self.picked.as_deref() == Some(opened.as_str()) {
                        self.picked = None;
                        self.notice = Some(format!("{opened}: {e:#}"));
                    }
                }
            }
            self.resident.next(gpu, name, map.gpu_bytes, self.wake.clone());
            changed = true;
        }
        changed
    }

    /// Keeps a map no longer shown on the GPU.
    fn keep(&mut self, name: String, map: Map, shown: u64) {
        self.resident.keep(name, map, shown);
    }

    /// Shows `to`, kept on the GPU: a swap of maps, drawn in the frame that asked for it. False when `to` is not kept.
    pub fn switch_resident(&mut self, gpu: &Gpu, map: &mut Map, name: &mut String, to: &str) -> bool {
        let Some(new) = self.resident.take(to) else { return false };
        let old = std::mem::replace(map, new);
        let from = std::mem::replace(name, to.to_string());
        // a pick of another map, still on its way, is passed over
        self.loading = None;
        self.keep(from, old, map.gpu_bytes);
        self.switch_to(gpu, map, name);
        true
    }

    /// Gives `map` the game's effects, on the GPU once for every map.
    fn install_effects(&self, gpu: &Gpu, map: &mut Map) {
        if let Some((noise, books)) = &self.effects {
            map.composite.set_noise(&gpu.device, noise);
            if let Some(books) = books {
                map.throw.set_flipbooks(&gpu.device, books);
            }
        }

    }

    /// Picks `name`: shown in this frame when it is on the GPU; else shown when its background open arrives, or loaded
    /// on a thread for the pick, the map shown staying until it is ready.
    fn pick_map(&mut self, gpu: &Gpu, map: &mut Map, shown: &mut String, name: String) {
        if self.switch_resident(gpu, map, shown, &name) {
            return;
        }
        if self.resident.loading() == Some(name.as_str()) {
            self.picked = Some(name);
            return;
        }
        if self.loading.as_ref().is_some_and(|(n, _)| *n == name) {
            return;
        }
        // room for it first, so the maps on the GPU stay within the budget while it loads
        self.reloading_quality = false;
        let path = crate::pack_path(Some(&name));
        self.resident.make_room(resident::expected_bytes(&path), map.gpu_bytes);
        let shared = self.resident.shared.get_or_insert_with(|| map.shared()).clone();
        let receive = resident::load(&gpu.device, &gpu.queue, path, self.cameras.get(&name).copied(), Some(shared), self.quality.config(), self.wake.clone());
        self.loading = Some((name, receive));
    }

    /// Switches quality preset: drops cached maps built for the old preset and reloads the active map without losing
    /// camera or scene state.
    fn pick_quality(&mut self, gpu: &Gpu, shown: &str, quality: nades_render::Quality) {
        self.quality = quality;
        self.picked = None;
        self.resident.set_quality(quality.config());
        let path = crate::pack_path(Some(shown));
        let camera = self.remembered.map(|c| camera_of(&c)).or_else(|| self.cameras.get(shown).copied());
        let receive = resident::load(&gpu.device, &gpu.queue, path, camera, None, quality.config(), self.wake.clone());
        self.loading = Some((shown.to_string(), receive));
        self.reloading_quality = true;
    }

    /// The new map is on the GPU: the game's effects, its collider, and the camera it was last shown from.
    fn switch_to(&mut self, gpu: &Gpu, map: &mut Map, name: &str) {
        self.install_effects(gpu, map);
        self.shown_bytes = map.gpu_bytes;
        self.note_camera_of(&self.map.clone());
        self.map = name.to_string();
        self.toward_sun = toward_sun(map);
        self.remembered = self.cameras.get(name).copied().map(cs_view);
        self.free = true;
        self.jump = self.remembered;
        self.build_collider();
        self.scene.switch_map(name);
        self.pending_frame_active = false;
        self.tactical.show_players = self.tactical.tactical || !self.scene.scene.players.is_empty();
        self.arcs_key = None;
    }

    /// Notes the camera shown on `map`, for the next time it opens.
    fn note_camera_of(&mut self, map: &str) {
        if let Some(c) = self.remembered {
            self.cameras.insert(map.to_string(), camera_of(&c));
        }
    }

    /// The camera the person moved by hand, noted as this map's.
    pub fn moved(&mut self, camera: CsView) {
        self.remembered = Some(camera);
    }

    /// Writes what to reopen on.
    pub fn remember(&mut self) {
        self.note_camera_of(&self.map.clone());
        state::save(&state::Remembered {
            map: self.map.clone(),
            camera: self.remembered.map(|c| camera_of(&c)),
            cameras: self.cameras.clone(),
            scenes: self.scene.all(),
            quality: Some(crate::control_quality(self.quality)),
        });
    }

    /// What the app-control layer reports of the scene.
    pub fn summary(&self) -> SceneSummary {
        let s = &self.scene;
        let placed = s.placed();
        SceneSummary {
            camera_mode: if self.free { "free".into() } else { s.view.name().into() },
            loading: self.switching() || !s.ready(),
            notice: self.notice.clone().or_else(|| s.notice.clone()),
            throws: s.scene.throws.len(),
            selected_throw: s.selected,
            timeline_seconds: s.time,
            timeline_end_seconds: s.end(),
            playing: s.playing,
            active_effects: sim::active(&placed, s.time),
        }
    }

    /// The scene shown, as a scene file has it.
    pub fn scene(&self) -> Scene {
        self.scene.scene.clone()
    }

    /// What each simulated throw of the scene did.
    pub fn reports(&self) -> Vec<nades_control::scene::ThrowReport> {
        self.scene.scene.throws.iter().enumerate().filter_map(|(k, t)| Some(self.scene.built(t)?.report(k, t.start))).collect()
    }

    /// Shows `scene`: on this map at once, on another once that map is up (picked as the map selector picks it).
    pub fn set_scene(&mut self, scene: Scene) {
        let map = scene.map.clone();
        self.scene.set(scene);
        self.pending_frame_active = false;
        if map == self.map {
            self.tactical.show_players = self.tactical.tactical || !self.scene.scene.players.is_empty();
            if self.scene.view == ViewName::Free {
                self.free = true;
            }
        } else {
            self.actions.push(Action::Map(map));
        }
    }

    /// Applies interactive CLI options for a scene opened with `--scene`.
    pub fn apply_launch_options(&mut self, opts: &SceneLaunchOptions) {
        self.scene.arcs = opts.arcs;
        let has_players = !self.scene.scene.players.is_empty();
        let show_hud = opts.show_hud.unwrap_or(opts.tactical || opts.spectate.is_some());
        self.tactical = TacticalOptions {
            tactical: opts.tactical,
            flash_hold_seconds: opts.flash_hold_seconds.unwrap_or(if opts.tactical { nades_control::video::TACTICAL_FLASH_HOLD_SECONDS } else { 0.0 }),
            trail_seconds: opts.trail_seconds.unwrap_or(if opts.tactical { nades_control::video::TACTICAL_TRAIL_SECONDS } else { 0.0 }),
            show_players: opts.show_players.unwrap_or(opts.tactical || has_players),
            // Honest sightlines by default when launching straight into `--spectate` (`--xray` still overrides).
            xray_players: opts.xray_players.unwrap_or(opts.tactical && opts.spectate.is_none()),
            show_hud,
            show_tracers: opts.show_tracers.unwrap_or(opts.tactical || !self.scene.scene.shots.is_empty()),
            show_weapons: opts.show_weapons.unwrap_or(true),
            show_roster: opts.show_roster.unwrap_or(show_hud && opts.spectate.is_none()),
            pov_flash_overlay: opts.pov_flash_overlay.unwrap_or(true),
            pov_scope_overlay: opts.pov_scope_overlay.unwrap_or(true),
        };
        if let Some(t) = opts.time {
            self.set_time(Some(t), Some(false));
        }
        if let Some((pos, [pitch, yaw], eye_h)) = opts.setpos {
            let mut cam = CsView {
                eye: DVec3::new(f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]) + f64::from(eye_h)),
                pitch: f64::from(pitch).clamp(-89.0, 89.0),
                yaw: f64::from(yaw),
                fov: opts.fov.map_or_else(nades_scene::camera::vertical_fov, f64::from),
            };
            if let Some(fov) = opts.fov {
                cam.fov = f64::from(fov);
            }
            self.jump = Some(cam);
            self.remembered = Some(cam);
            self.free = true;
            self.pending_frame_active = false;
        } else if let Some(idx) = opts.spectate {
            self.spectate_player(idx);
        } else if opts.frame_active {
            self.free = true;
            self.pending_frame_active = true;
            if has_players {
                let mut cam = crate::shot::frame_active_camera(&[], &self.scene.scene.players, self.scene.time, None);
                if let Some(fov) = opts.fov {
                    cam.fov = f64::from(fov);
                }
                self.jump = Some(cam);
                self.remembered = Some(cam);
            }
        } else if let Some(view) = opts.view {
            self.set_view(view, opts.throw);
        } else if let Some(k) = opts.throw
            && k < self.scene.scene.throws.len()
        {
            self.scene.selected = Some(k);
        }
    }

    /// Jumps into first-person spectate POV for `scene.players[idx]`, preserving the current timeline clock.
    pub fn spectate_player(&mut self, idx: usize) -> bool {
        if self.scene.show_spectate(idx) {
            self.free = false;
            self.pending_frame_active = false;
            true
        } else {
            false
        }
    }

    /// Returns to free-cam from spectate or throw views, keeping the current camera pose.
    pub fn exit_to_free(&mut self) {
        self.scene.view = ViewName::Free;
        self.scene.spectate = None;
        self.scene.orbit = None;
        self.free = true;
        self.pending_frame_active = false;
    }

    /// Toggles tactical mode from the `--ui` shell, updating its dependent defaults cohesively.
    pub fn toggle_tactical(&mut self, on: bool) {
        self.tactical.tactical = on;
        if on {
            if self.tactical.flash_hold_seconds <= 0.0 {
                self.tactical.flash_hold_seconds = nades_control::video::TACTICAL_FLASH_HOLD_SECONDS;
            }
            if self.tactical.trail_seconds <= 0.0 {
                self.tactical.trail_seconds = nades_control::video::TACTICAL_TRAIL_SECONDS;
            }
            self.tactical.show_players = true;
            self.tactical.show_hud = true;
            if self.free || self.scene.view != ViewName::Spectate {
                self.tactical.xray_players = true;
            }
        } else {
            self.tactical.flash_hold_seconds = 0.0;
            self.tactical.trail_seconds = 0.0;
            self.tactical.xray_players = false;
            self.tactical.show_hud = false;
        }
    }

    /// Auto-frames active throws and alive players now (or defers until the collider and throws finish simulating).
    pub fn frame_active_now(&mut self) {
        self.exit_to_free();
        if self.collider.built() && self.scene.ready() {
            let placed = self.scene.placed();
            let colliders = self.collider.get();
            let sight = colliders.as_deref().map(|c| &c.sight);
            let cam = crate::shot::frame_active_camera(&placed, &self.scene.scene.players, self.scene.time, sight);
            self.jump = Some(cam);
            self.remembered = Some(cam);
        } else {
            self.pending_frame_active = true;
            if !self.scene.scene.players.is_empty() {
                let cam = crate::shot::frame_active_camera(&[], &self.scene.scene.players, self.scene.time, None);
                self.jump = Some(cam);
                self.remembered = Some(cam);
            }
        }
    }

    /// Handles interactive keyboard hotkeys for Scene v3 rounds (works with or without `--ui`).
    /// Returns `true` when the key was handled and the window should redraw.
    pub fn handle_key(&mut self, code: winit::keyboard::KeyCode, repeat: bool, shift: bool) -> bool {
        use winit::keyboard::KeyCode;
        if !self.scene.is_round() {
            return false;
        }
        match code {
            KeyCode::Space if !repeat => {
                self.scene.play(!self.scene.playing);
                true
            }
            KeyCode::ArrowLeft => {
                self.scene.step(if shift { -5.0 } else { -1.0 });
                true
            }
            KeyCode::ArrowRight => {
                self.scene.step(if shift { 5.0 } else { 1.0 });
                true
            }
            KeyCode::Comma => {
                self.scene.step(if shift { -0.05 } else { -0.25 });
                true
            }
            KeyCode::Period => {
                self.scene.step(if shift { 0.05 } else { 0.25 });
                true
            }
            KeyCode::KeyX if !repeat => {
                self.tactical.xray_players = !self.tactical.xray_players;
                true
            }
            KeyCode::KeyH if !repeat => {
                self.tactical.show_hud = !self.tactical.show_hud;
                true
            }
            KeyCode::KeyF | KeyCode::Escape if !repeat => {
                self.exit_to_free();
                true
            }
            KeyCode::Digit1
            | KeyCode::Digit2
            | KeyCode::Digit3
            | KeyCode::Digit4
            | KeyCode::Digit5
            | KeyCode::Digit6
            | KeyCode::Digit7
            | KeyCode::Digit8
            | KeyCode::Digit9
                if !repeat && !self.scene.scene.players.is_empty() =>
            {
                let idx = match code {
                    KeyCode::Digit1 => 0,
                    KeyCode::Digit2 => 1,
                    KeyCode::Digit3 => 2,
                    KeyCode::Digit4 => 3,
                    KeyCode::Digit5 => 4,
                    KeyCode::Digit6 => 5,
                    KeyCode::Digit7 => 6,
                    KeyCode::Digit8 => 7,
                    KeyCode::Digit9 => 8,
                    _ => unreachable!(),
                };
                if idx < self.scene.scene.players.len() {
                    self.spectate_player(idx)
                } else {
                    false
                }
            }
            KeyCode::Digit0 if !repeat && !self.scene.scene.players.is_empty() => {
                let on_tenth = !self.free && self.scene.view == ViewName::Spectate && self.scene.spectate == Some(9);
                if self.scene.scene.players.len() >= 10 && !on_tenth {
                    self.spectate_player(9)
                } else {
                    self.exit_to_free();
                    true
                }
            }
            _ => false,
        }
    }

    /// Moves the scene's clock, and plays or pauses it.
    pub fn set_time(&mut self, seconds: Option<f64>, playing: Option<bool>) {
        if let Some(t) = seconds {
            self.scene.time = t.clamp(0.0, self.scene.end().max(t.min(nades_control::scene::MAX_START + 60.0)));
        }
        if let Some(on) = playing {
            self.scene.play(on);
        } else if seconds.is_some() {
            self.scene.playing = false;
        }
    }

    /// Shows a view of a throw, a spectated player, or the free camera.
    pub fn set_view(&mut self, view: ViewName, throw: Option<usize>) {
        if view == ViewName::Free {
            self.exit_to_free();
        } else if view == ViewName::Spectate {
            let idx = throw.or(self.scene.spectate).unwrap_or(0);
            self.spectate_player(idx);
        } else {
            self.scene.show_view(view, throw);
            self.free = false;
            self.pending_frame_active = false;
        }
    }

    /// Opens the scene file at `path` (dropped on the window).
    pub fn open_file(&mut self, path: &std::path::Path) {
        if let Some(scene) = self.scene.read(Some(path)) {
            self.set_scene(scene);
        }
    }

    /// The shell, laid out over `ui`; what it asks for is applied by [`Sandbox::update`].
    pub fn ui(&mut self, ui: &mut egui::Ui, timings: String) {
        if !shell::shown() {
            self.rect = ui.max_rect();
            return;
        }
        let loading = self.loading.as_ref().map(|(n, _)| n.clone()).or_else(|| self.picked.clone());
        let practice = self.scene.selected.and_then(|k| self.scene.scene.throws.get(k)).map(|t| nades_physics::practice_command(&sim::physics_throw(t)));
        let status = shell::Status {
            map: &self.map,
            maps: &self.maps,
            quality: self.quality,
            notice: self.notice.as_deref(),
            timings,
            loading_map: loading.as_deref(),
            copied: self.copied_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)),
            scene: Some(&mut self.scene),
            practice,
            free: self.free,
            tactical: self.tactical,
        };
        let (actions, rect) = shell::show(ui, status);
        self.actions.extend(actions);
        self.rect = rect;
    }

    /// Applies the shell's actions (a map on the GPU is shown in this frame), asks for the throws not simulated yet,
    /// follows the aim with the preview arc, and plays the clock on by `dt`.
    pub fn update(&mut self, gpu: &Gpu, map: &mut Map, name: &mut String, ctx: &egui::Context, dt: f64) {
        for action in std::mem::take(&mut self.actions) {
            let camera = self.remembered;
            let s = &mut self.scene;
            match action {
                Action::Map(to) if to == *name => {}
                Action::Map(to) => self.pick_map(gpu, map, name, to),
                Action::Quality(q) if q == self.quality => {}
                Action::Quality(q) => self.pick_quality(gpu, name, q),
                Action::Copy(text) => {
                    self.copied_at = Some(Instant::now());
                    ctx.copy_text(text);
                }
                Action::Tool(tool) => s.tool = tool,
                Action::Throw => {
                    if let Some(camera) = camera.filter(|_| self.free) {
                        let t = s.tool.throw_from(&camera);
                        s.add(t);
                    } else {
                        s.notice = Some("Throw from the free camera: press 1 or Free first.".into());
                    }
                }
                Action::Select(k) => {
                    s.selected = Some(k);
                    if s.view != ViewName::Free && !self.free {
                        s.show_view(s.view, Some(k));
                    }
                }
                Action::Edit(k, t) => s.edit(k, *t),
                Action::Reaim(k) => {
                    if let (Some(camera), Some(old)) = (camera.filter(|_| self.free), s.scene.throws.get(k).cloned()) {
                        let mut t = s.tool.throw_from(&camera);
                        (t.grenade, t.movement, t.click, t.crouch, t.start, t.label) = (old.grenade, old.movement, old.click, old.crouch, old.start, old.label);
                        let height = if t.crouch { nades_scene::camera::EYE_CROUCHED } else { nades_scene::camera::EYE_STANDING };
                        t.feet = (camera.eye - DVec3::Z * height).to_array();
                        s.edit(k, t);
                    } else {
                        s.notice = Some("Re-aim from the free camera: press 1 or Free first.".into());
                    }
                }
                Action::Duplicate(k) => s.duplicate(k),
                Action::Delete(k) => s.delete(k),
                Action::View(view) => self.set_view(view, None),
                Action::Time(t) => self.set_time(Some(t), None),
                Action::StepTime(delta) => s.step(delta),
                Action::Play(on) => s.play(on),
                Action::Arcs(on) => s.arcs = on,
                Action::Tactical(on) => self.toggle_tactical(on),
                Action::ShowPlayers(on) => self.tactical.show_players = on,
                Action::XrayPlayers(on) => self.tactical.xray_players = on,
                Action::ShowHud(on) => self.tactical.show_hud = on,
                Action::Spectate(Some(idx)) => {
                    self.spectate_player(idx);
                }
                Action::Spectate(None) => self.exit_to_free(),
                Action::FrameActive => self.frame_active_now(),
                Action::Save => s.save(),
                Action::Open => {
                    if let Some(scene) = s.read(None) {
                        self.set_scene(scene);
                    }
                }
                Action::Clear => {
                    let map = s.scene.map.clone();
                    s.set(Scene::new(&map));
                }
            }
        }
        if self.free && self.scene.view != ViewName::Free {
            self.scene.view = ViewName::Free;
            self.scene.spectate = None;
            self.scene.orbit = None;
        }
        if self.wake.is_some() {
            self.scene.simulate(&self.collider, self.toward_sun, self.wake.clone());
        }
        if self.pending_frame_active && self.collider.built() && self.scene.ready() {
            let placed = self.scene.placed();
            let colliders = self.collider.get();
            let sight = colliders.as_deref().map(|c| &c.sight);
            let cam = crate::shot::frame_active_camera(&placed, &self.scene.scene.players, self.scene.time, sight);
            self.jump = Some(cam);
            self.remembered = Some(cam);
            self.free = true;
            self.pending_frame_active = false;
        }
        // the throw tool is the shell's: without it (or in tactical replay mode) nothing is being aimed
        if let Some(camera) = self.remembered.filter(|_| self.free && shell::shown() && !self.tactical.tactical) {
            self.scene.aim(&camera, &self.collider);
        } else {
            self.scene.preview = None;
        }
        self.scene.advance(dt);
    }

    /// Picks `to` as the map selector does (for the maps bench and app control).
    pub fn ask_map(&mut self, to: String) {
        self.actions.push(Action::Map(to));
    }

    /// The camera this frame draws from: a spot just picked to stand on, the view of a throw; none when the person or
    /// app control has the camera.
    pub fn camera(&mut self) -> Option<CsView> {
        if let Some(jump) = self.jump.take() {
            return Some(jump);
        }
        if self.bench || self.free {
            return None;
        }
        let colliders = self.collider.get();
        self.scene.camera(colliders.as_deref().map(|c| &c.sight)).or(self.remembered)
    }

    /// Readies what the frame from `eye` into targets of `size` draws of the scene; None when the picture is already
    /// final (every jittered smoke frame averaged in) and nothing needs drawing.
    pub fn frame(&mut self, gpu: &Gpu, map: &mut Map, eye: &nades_render::View, size: (u32, u32), force: bool) -> Option<FrameEffects> {
        let key = self.scene.arcs_key();
        if self.arcs_key.as_ref() != Some(&key) {
            map.throw.set_arcs(&gpu.device, &self.scene.arcs());
            self.arcs_key = Some(key);
        }
        let placed = self.scene.placed();
        let t = self.scene.time;
        let pov = if self.free {
            None
        } else {
            match self.scene.view {
                ViewName::Player => Some(sim::PovTarget::Throw(self.scene.selected.unwrap_or(0))),
                ViewName::Spectate => self.scene.spectate.map(sim::PovTarget::Spectate),
                _ => None,
            }
        };
        let tactical_bits = u64::from(self.tactical.tactical)
            | (u64::from(self.tactical.show_players) << 1)
            | (u64::from(self.tactical.xray_players) << 2)
            | (u64::from(self.tactical.show_hud) << 3)
            | (u64::from(self.tactical.flash_hold_seconds > 0.0) << 4)
            | (u64::from(self.tactical.trail_seconds > 0.0) << 5)
            | match pov {
                None => 0u64,
                Some(sim::PovTarget::Throw(k)) => (1u64 << 8) | (((k as u64) & 0xff) << 10),
                Some(sim::PovTarget::Spectate(idx)) => (2u64 << 8) | (((idx as u64) & 0xff) << 10),
            };
        // a still picture averages its smokes' jittered frames; anything that moves or toggles starts it over
        let q = eye.rotation;
        let camera = [eye.eye.x, eye.eye.y, eye.eye.z, q.x, q.y, q.z, eye.fov_y].iter().fold(0u64, |h, v| h.rotate_left(7) ^ u64::from(v.to_bits()));
        let shown = [camera, t.to_bits(), u64::from(size.0) << 32 | u64::from(size.1), self.scene.revision ^ (tactical_bits << 24) ^ ((placed.len() as u64) << 48) ^ (map.id << 56)];
        self.accumulated = if self.last_key == Some(shown) { (self.accumulated + 1).min(nades_render::smoke::ACCUMULATE) } else { 0 };
        self.last_key = Some(shown);
        if !force && self.accumulated >= nades_render::smoke::ACCUMULATE && sim::smoking(&placed, t) {
            return None;
        }
        let colliders = self.collider.get();
        let sight = colliders.as_deref().map(|c| &c.sight);
        Some(sim::show(
            gpu,
            map,
            &placed,
            &self.scene.scene.players,
            &self.scene.scene.bomb,
            &self.scene.scene.kills,
            &self.scene.scene.shots,
            &self.scene.scene.annotations,
            sight,
            t,
            eye,
            size,
            sim::FrameOptions {
                accumulated: self.accumulated,
                lineup_flash: None,
                pov,
                tactical: self.tactical.tactical,
                flash_hold_seconds: self.tactical.flash_hold_seconds,
                trail_seconds: self.tactical.trail_seconds,
                show_players: self.tactical.show_players,
                xray_players: self.tactical.xray_players,
                show_hud: self.tactical.show_hud,
                show_tracers: self.tactical.show_tracers,
                pov_scope_overlay: self.tactical.pov_scope_overlay,
            },
        ))
    }

    /// 2D HUD rectangles (tactical round pill, projected nameplates, spectate POV badge, crosshair, or throw input keys)
    /// to paint over the 3D scene viewport of `size` pixels. Returns empty when no HUD overlay is active.
    pub fn hud_rects(&self, eye: &nades_render::View, size: (u32, u32)) -> Vec<nades_render::hud::Rect> {
        let t = self.scene.time;
        let colliders = self.collider.get();
        let sight = colliders.as_deref().map(|c| &c.sight);
        if !self.free && self.scene.view == ViewName::Player {
            let placed = self.scene.placed();
            let mut r = sim::player_hud(
                &placed,
                &self.scene.scene.players,
                self.scene.selected.unwrap_or(0),
                t,
                size,
                true,
                self.tactical.pov_flash_overlay,
                self.tactical.pov_scope_overlay,
            );
            if self.tactical.show_hud && !self.scene.scene.kills.is_empty() {
                crate::hud::killfeed(&mut r, &self.scene.scene.kills, t, size);
            }
            if !self.scene.scene.annotations.is_empty() {
                sim::annotation_hud(&mut r, &self.scene.scene.annotations, t, eye, size, &[]);
            }
            return r;
        }
        if !self.free
            && self.scene.view == ViewName::Spectate
            && let Some(idx) = self.scene.spectate
        {
            return sim::tactical_hud(
                &self.scene.scene,
                t,
                eye,
                size,
                sight,
                sim::TacticalHudOptions {
                    show_players: self.tactical.show_players && self.tactical.show_hud,
                    show_hud: self.tactical.show_hud,
                    xray_players: self.tactical.xray_players,
                    show_weapons: self.tactical.show_weapons,
                    show_roster: self.tactical.show_hud && self.tactical.show_roster,
                    spectate_player: Some(idx),
                    crosshair: true,
                    pov_flash_overlay: self.tactical.pov_flash_overlay,
                    pov_scope_overlay: self.tactical.pov_scope_overlay,
                },
            );
        }
        if (self.tactical.show_hud && (self.scene.scene.round.is_some() || !self.scene.scene.players.is_empty() || !self.scene.scene.kills.is_empty())) || !self.scene.scene.annotations.is_empty() {
            return sim::tactical_hud(
                &self.scene.scene,
                t,
                eye,
                size,
                sight,
                sim::TacticalHudOptions {
                    show_players: self.tactical.show_hud && self.tactical.show_players,
                    show_hud: self.tactical.show_hud,
                    xray_players: self.tactical.xray_players,
                    show_weapons: self.tactical.show_weapons,
                    show_roster: self.tactical.show_hud && self.tactical.show_roster,
                    spectate_player: None,
                    crosshair: false,
                    pov_flash_overlay: false,
                    pov_scope_overlay: false,
                },
            );
        }
        Vec::new()
    }

    /// Whether frames must keep coming: the clock playing, a smoke still averaging, throws being simulated, a copy note
    /// fading, a map loading.
    pub fn animating(&self) -> bool {
        let smoke = sim::smoking(&self.scene.placed(), self.scene.time) && self.accumulated < nades_render::smoke::ACCUMULATE;
        self.scene.playing || smoke || self.copied_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) || self.loading.is_some() || self.picked.is_some()
    }

    /// Whether a map is on its way to being shown.
    pub fn switching(&self) -> bool {
        self.loading.is_some() || self.picked.is_some()
    }

    /// True while reloading the current map for a quality preset change (keeps the current view visible until ready).
    pub fn reloading_quality(&self) -> bool {
        self.reloading_quality
    }

    /// Takes a window event before the camera does: a click on the map to stand there, the orbit's drag and wheel;
    /// true when it took it.
    pub fn input(&mut self, event: &winit::event::WindowEvent, over_shell: bool, scale: f64) -> bool {
        use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
        let orbiting = !self.free && self.scene.view == ViewName::Orbit && self.scene.orbit.is_some();
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let at = egui::pos2((position.x / scale) as f32, (position.y / scale) as f32);
                self.cursor = Some(at);
                let Some(from) = self.dragging else { return false };
                self.dragging = Some(at);
                if let Some(orbit) = &mut self.scene.orbit {
                    orbit.drag(f64::from(at.x - from.x), f64::from(at.y - from.y), f64::from(self.rect.height()));
                    self.scene.playing = false;
                }
                true
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } if self.scene.tool.picking && !over_shell => {
                self.stand_at_cursor();
                true
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } if orbiting || self.dragging.is_some() => {
                self.dragging = (*state == ElementState::Pressed && !over_shell).then_some(self.cursor).flatten();
                self.dragging.is_some()
            }
            WindowEvent::MouseWheel { delta, .. } if orbiting && !over_shell => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(*y),
                    MouseScrollDelta::PixelDelta(p) => p.y / 20.0,
                };
                if let Some(orbit) = &mut self.scene.orbit {
                    orbit.zoom(steps);
                }
                true
            }
            WindowEvent::Focused(false) => {
                self.dragging = None;
                false
            }
            _ => false,
        }
    }

    /// Stands the camera on the point of the map under the cursor (its floor, when it is a wall), looking as it looked.
    fn stand_at_cursor(&mut self) {
        let (Some(cursor), Some(camera), Some(colliders)) = (self.cursor, self.remembered, self.collider.get()) else {
            self.scene.notice = Some("The map's collider is not built yet.".into());
            return;
        };
        let r = self.rect;
        let at = ((f64::from(cursor.x - r.min.x) / f64::from(r.width())), (f64::from(cursor.y - r.min.y) / f64::from(r.height())));
        let collider = &colliders.sight;
        let Some(hit) = sim::pick(collider, &camera, at, f64::from(r.width() / r.height())) else { return };
        let floor = collider.floor_below(hit + DVec3::Z * 8.0, 400.0).unwrap_or(hit.z);
        let height = if self.scene.tool.crouch { nades_scene::camera::EYE_CROUCHED } else { nades_scene::camera::EYE_STANDING };
        let eye = DVec3::new(hit.x, hit.y, floor + height);
        self.jump = Some(CsView { eye, ..camera });
        self.remembered = self.jump;
        self.free = true;
        self.scene.tool.picking = false;
    }

    /// The shell's line of timings: the first frame, the maps on the GPU.
    pub fn timings(&self) -> String {
        let mut parts = Vec::new();
        parts.push(self.quality.name().to_string());
        if let Some(ms) = self.first_frame_ms {
            parts.push(format!("first frame {ms:.0} ms"));
        }
        let held = self.resident.held() + self.shown_bytes;
        let maps = self.resident.names().len() + 1;
        let (ready, all) = (self.scene.placed().len(), self.scene.scene.throws.len());
        if ready < all {
            parts.push(format!("simulating {}/{all}", all - ready));
        }
        if !self.collider.built() && self.wake.is_some() {
            parts.push("building the collider".into());
        }
        parts.push(format!("{maps} map{} on the GPU, {:.1} of {:.1} GB", if maps == 1 { "" } else { "s" }, held as f64 / 1e9, self.resident.budget as f64 / 1e9));
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nades_control::scene::{PlayerUtility, RoundMeta, ScenePlayer, Side, WorldPlayerSample};
    use winit::keyboard::KeyCode;

    fn sample_round(player_count: usize) -> Scene {
        let mut scene = Scene::new("de_mirage");
        scene.round = Some(RoundMeta {
            number: Some(5),
            t_score: Some(0),
            ct_score: Some(4),
            t_team: Some("The One".into()),
            ct_team: Some("Team Falcons".into()),
            label: Some("Mirage R5".into()),
            ..RoundMeta::default()
        });
        scene.players = (0..player_count)
            .map(|i| ScenePlayer {
                name: format!("player_{i}"),
                side: if i < 5 { Side::T } else { Side::Ct },
                samples: (0..=20)
                    .map(|sec| WorldPlayerSample {
                        t: sec as f64,
                        feet: [i as f64 * 100.0 + sec as f64 * 5.0, 200.0, 0.0],
                        eye: 64.0,
                        pitch: -5.0,
                        yaw: 45.0,
                        alive: true,
                        health: 100,
                        flashed: 0.0,
                        weapon: Some(if i < 5 { "ak47" } else { "awp" }.into()),
                        primary_weapon: None,
                        utility: PlayerUtility::default(),
                        scoped: false,
                        fov: None,
                    })
                    .collect(),
            })
            .collect();
        scene
    }

    #[test]
    fn default_sandbox_keeps_tactical_off_and_ignores_round_hotkeys() {
        let mut sb = Sandbox::new("de_mirage", nades_render::Quality::default(), None, false, egui::Rect::NOTHING);
        assert_eq!(sb.tactical, TacticalOptions::default());
        assert!(!sb.pending_frame_active);
        assert!(!sb.handle_key(KeyCode::Space, false, false));
        assert!(!sb.handle_key(KeyCode::KeyX, false, false));
        assert!(!sb.handle_key(KeyCode::KeyH, false, false));
        assert!(!sb.handle_key(KeyCode::Digit1, false, false));
        let eye = crate::views::of(&CsView { eye: DVec3::new(0.0, 0.0, 64.0), pitch: 0.0, yaw: 0.0, fov: 73.7 });
        assert!(sb.hud_rects(&eye, (1280, 720)).is_empty());
    }

    #[test]
    fn launch_options_plumb_tactical_flags_frame_active_and_spectate_defaults() {
        let mut sb = Sandbox::new("de_mirage", nades_render::Quality::default(), None, false, egui::Rect::NOTHING);
        sb.set_scene(sample_round(10));
        sb.apply_launch_options(&SceneLaunchOptions {
            time: Some(8.0),
            tactical: true,
            frame_active: true,
            ..SceneLaunchOptions::default()
        });
        assert!(sb.tactical.tactical);
        assert!(sb.tactical.show_players);
        assert!(sb.tactical.xray_players);
        assert!(sb.tactical.show_hud);
        assert!((sb.tactical.flash_hold_seconds - nades_control::video::TACTICAL_FLASH_HOLD_SECONDS).abs() < 1e-9);
        assert_eq!(sb.scene.time, 8.0);
        assert!(sb.pending_frame_active);
        assert!(sb.camera().is_some(), "initial frame_active jump positioned over players");

        // Explicit --no-xray / --no-hud / --no-players / --flash-hold overrides
        sb.apply_launch_options(&SceneLaunchOptions {
            tactical: true,
            flash_hold_seconds: Some(3.0),
            show_players: Some(false),
            xray_players: Some(false),
            show_hud: Some(false),
            ..SceneLaunchOptions::default()
        });
        assert_eq!(sb.tactical.flash_hold_seconds, 3.0);
        assert!(!sb.tactical.show_players);
        assert!(!sb.tactical.xray_players);
        assert!(!sb.tactical.show_hud);

        // Launching directly into --spectate defaults to honest sightlines (xray off) and HUD on
        sb.apply_launch_options(&SceneLaunchOptions {
            time: Some(5.0),
            tactical: true,
            spectate: Some(7),
            ..SceneLaunchOptions::default()
        });
        assert!(!sb.free);
        assert_eq!((sb.scene.view, sb.scene.spectate), (ViewName::Spectate, Some(7)));
        assert!(!sb.tactical.xray_players, "honest sightlines by default in --spectate");
        assert!(sb.tactical.show_hud);
        assert!(!sb.pending_frame_active);
        let cam = sb.camera().expect("spectate eye");
        assert!((cam.eye.x - 725.0).abs() < 1e-6);

        // Explicit --xray overrides honest-sightline default in --spectate
        sb.apply_launch_options(&SceneLaunchOptions {
            tactical: true,
            spectate: Some(7),
            xray_players: Some(true),
            ..SceneLaunchOptions::default()
        });
        assert!(sb.tactical.xray_players);
    }

    #[test]
    fn interactive_round_hotkeys_control_playback_toggles_spectate_and_hud() {
        let mut sb = Sandbox::new("de_mirage", nades_render::Quality::default(), None, false, egui::Rect::NOTHING);
        sb.set_scene(sample_round(10));
        sb.apply_launch_options(&SceneLaunchOptions { time: Some(10.0), tactical: true, ..SceneLaunchOptions::default() });

        // Space toggles play/pause (repeats ignored)
        assert!(sb.handle_key(KeyCode::Space, false, false));
        assert!(sb.scene.playing);
        assert!(!sb.handle_key(KeyCode::Space, true, false));
        assert!(sb.scene.playing);
        assert!(sb.handle_key(KeyCode::Space, false, false));
        assert!(!sb.scene.playing);

        // Arrow & ,/. stepping pauses and clamps cleanly
        assert!(sb.handle_key(KeyCode::ArrowRight, false, false));
        assert!((sb.scene.time - 11.0).abs() < 1e-9);
        assert!(sb.handle_key(KeyCode::ArrowLeft, true, true));
        assert!((sb.scene.time - 6.0).abs() < 1e-9);
        assert!(sb.handle_key(KeyCode::Period, false, false));
        assert!((sb.scene.time - 6.25).abs() < 1e-9);
        assert!(sb.handle_key(KeyCode::Comma, false, true));
        assert!((sb.scene.time - 6.20).abs() < 1e-9);

        // X and H toggle X-ray and HUD overlays
        assert!(sb.tactical.xray_players && sb.tactical.show_hud);
        assert!(sb.handle_key(KeyCode::KeyX, false, false));
        assert!(!sb.tactical.xray_players);
        assert!(sb.handle_key(KeyCode::KeyH, false, false));
        assert!(!sb.tactical.show_hud);
        let overview_eye = crate::views::of(&CsView { eye: DVec3::new(0.0, 0.0, 300.0), pitch: 30.0, yaw: 0.0, fov: 73.7 });
        assert!(sb.hud_rects(&overview_eye, (1280, 720)).is_empty(), "H off hides overview HUD");
        assert!(sb.handle_key(KeyCode::KeyH, false, false));
        assert!(!sb.hud_rects(&overview_eye, (1280, 720)).is_empty(), "H on restores overview HUD");

        // 1..9 spectate players 0..8, 0 spectates player 10 (idx 9) then exits on second press
        assert!(sb.handle_key(KeyCode::Digit8, false, false));
        assert!(!sb.free && sb.scene.view == ViewName::Spectate && sb.scene.spectate == Some(7));
        let pov_eye = crate::views::of(&sb.camera().unwrap());
        let pov_hud = sb.hud_rects(&pov_eye, (1280, 720));
        assert!(pov_hud.iter().any(|r| r.color == [50, 250, 50]), "spectate draws crosshair");
        assert!(pov_hud.iter().any(|r| r.color == crate::hud::CT_COLOR), "spectate draws HUD pill/badge");

        // H off while spectating keeps crosshair visible while hiding HUD pills
        assert!(sb.handle_key(KeyCode::KeyH, false, false));
        let hud_off_pov = sb.hud_rects(&pov_eye, (1280, 720));
        assert!(hud_off_pov.iter().any(|r| r.color == [50, 250, 50]), "crosshair stays visible");
        assert!(!hud_off_pov.iter().any(|r| r.color == crate::hud::CT_COLOR), "pills hidden when H is off");

        // 0 switches to player 10 (idx 9), pressing 0 again exits to free-cam
        assert!(sb.handle_key(KeyCode::Digit0, false, false));
        assert!(!sb.free && sb.scene.spectate == Some(9));
        assert!(sb.handle_key(KeyCode::Digit0, false, false));
        assert!(sb.free && sb.scene.view == ViewName::Free && sb.scene.spectate.is_none());

        // F and Escape return to free-cam from any spectated player
        assert!(sb.handle_key(KeyCode::Digit2, false, false));
        assert!(!sb.free && sb.scene.spectate == Some(1));
        assert!(sb.handle_key(KeyCode::KeyF, false, false));
        assert!(sb.free && sb.scene.view == ViewName::Free && sb.scene.spectate.is_none());

        assert!(sb.handle_key(KeyCode::Digit3, false, false));
        assert!(sb.handle_key(KeyCode::Escape, false, false));
        assert!(sb.free && sb.scene.view == ViewName::Free && sb.scene.spectate.is_none());

        // On rounds with < 10 players, 0 directly returns to free-cam
        sb.set_scene(sample_round(6));
        assert!(sb.handle_key(KeyCode::Digit1, false, false));
        assert!(!sb.free && sb.scene.spectate == Some(0));
        assert!(sb.handle_key(KeyCode::Digit0, false, false));
        assert!(sb.free && sb.scene.view == ViewName::Free && sb.scene.spectate.is_none());
    }
}

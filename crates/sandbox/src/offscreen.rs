//! A scene without a window: `--scene file.json --time s --render out.png` draws one moment of it, and
//! `--render-video request.json` a clip (PNG frames on stdout, for the MCP server's encoder). Both read the pack, the
//! collider and the game's effects at once, simulate every throw on every core, and print what each throw did as JSON
//! lines on stdout (`--render`) or stderr (videos), for checks to read.

use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use nades_control::scene::{Scene, ViewName};
use nades_render::map::{Map, Targets};
use nades_render::{Gpu, View as Eye};
use rayon::prelude::*;

use crate::sim::{self, Placed};
use crate::{resident, views};

/// A scene's map on the GPU with the game's effects, and its throws simulated.
pub struct Staged {
    pub gpu: Gpu,
    pub map: Map,
    pub targets: Targets,
    pub placed: Vec<Placed>,
    pub players: Vec<nades_control::scene::ScenePlayer>,
    pub bomb: Vec<nades_control::scene::BombSample>,
    pub kills: Vec<nades_control::scene::KillEvent>,
    pub shots: Vec<nades_control::scene::ShotEvent>,
    pub annotations: Vec<nades_control::scene::Annotation>,
    pub collider: Option<nades_scene::collider::Collider>,
    /// Active first-person POV target for the next frames (throw's tracked player or spectated world player).
    pub pov: Option<sim::PovTarget>,
    /// Tactical rendering options applied to each frame.
    pub frame_options: sim::FrameOptions,
}

/// Puts `scene`'s map on the GPU for frames of `size`, and simulates its throws against the map's collider.
pub fn stage(scene: &Scene, size: (u32, u32), arcs: Option<Option<usize>>, quality: nades_render::Quality) -> Result<Staged> {
    stage_timed(scene, size, arcs, quality).map(|(staged, _)| staged)
}

/// Like [`stage`], also returning per-thread and critical-path setup timings.
pub fn stage_timed(scene: &Scene, (width, height): (u32, u32), arcs: Option<Option<usize>>, quality: nades_render::Quality) -> Result<(Staged, Vec<nades_control::video::StageTime>)> {
    use nades_control::video::StageTime;
    use std::time::Instant;
    let ms = |since: Instant| since.elapsed().as_secs_f64() * 1e3;
    let mut stages = Vec::with_capacity(8);

    // the colliders' trees and the throws' simulation against them are most of a start: both on one thread beside the
    // map going to the GPU, as a clip's sight collider is (S48), not after it (S55). The smoke is lit from the pack's
    // sun, which is the one the map's composite keeps (`app::toward_sun` reads it from there), sent once the pack is open
    let (sun, lit) = std::sync::mpsc::channel::<glam::DVec3>();
    let simulated = {
        let (map, throws) = (scene.map.clone(), scene.throws.clone());
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let colliders = crate::assets::colliders(&map).map_err(|e| eprintln!("collider: {e:#} (grenades fly through walls, no smoke or fire)")).ok();
            crate::trace::span("stage", "colliders_load", t0, t0.elapsed());
            let colliders_ms = ms(t0);
            // no sun: the pack did not open, and the staging has failed already
            let (built, sim_ms) = match lit.recv() {
                Ok(sun) => {
                    let t1 = Instant::now();
                    let built: Vec<sim::Built> = throws.par_iter().map(|t| sim::simulate(t, colliders.as_ref(), sun)).collect();
                    crate::trace::span("stage", "throws_simulate", t1, t1.elapsed());
                    (built, ms(t1))
                }
                Err(_) => (Vec::new(), 0.0),
            };
            (colliders, built, colliders_ms, sim_ms)
        })
    };
    // the effects pack on a thread of its own too: its read (27-35 ms of decoding), then, once there is a device, the
    // noise's upload and the flipbooks' mips and uploads beside the map's
    let (device, devised) = std::sync::mpsc::channel::<(wgpu::Device, wgpu::Queue)>();
    let effects = std::thread::spawn(move || {
        let t0 = Instant::now();
        let (noise, _, books) = crate::assets::effects();
        crate::trace::span("stage", "effects_load", t0, t0.elapsed());
        let load_ms = ms(t0);
        let (device, queue) = devised.recv().ok()?;
        let t1 = Instant::now();
        let uploaded = (nades_render::smoke::noise_texture(&device, &queue, &noise), books.map(|b| b.upload(&device, &queue)));
        crate::trace::span("stage", "effects_upload", t1, t1.elapsed());
        let upload_ms = ms(t1);
        Some((uploaded, load_ms, upload_ms))
    });
    let t_pack = Instant::now();
    let (pack, data) = resident::open_cached(&crate::pack_path(Some(&scene.map)))?;
    let _ = sun.send(nades_render::smoke::SmokeLight::of(data.sun.as_ref()).toward_sun.as_dvec3());
    crate::trace::span("stage", "pack_open", t_pack, t_pack.elapsed());
    stages.push(StageTime { stage: "stage:pack_open".into(), ms: ms(t_pack) });

    let t_gpu = Instant::now();
    let gpu = Gpu::new(nades_render::instance(), None)?;
    gpu.check_render_capabilities()?;
    if width > gpu.device.limits().max_texture_dimension_2d || height > gpu.device.limits().max_texture_dimension_2d {
        bail!("{width}×{height} is more than the GPU draws");
    }
    let _ = device.send((gpu.device.clone(), gpu.queue.clone()));
    crate::trace::span("stage", "gpu_init", t_gpu, t_gpu.elapsed());
    stages.push(StageTime { stage: "stage:gpu_init".into(), ms: ms(t_gpu) });

    let t_map = Instant::now();
    let shared_tex = crate::assets::shared_textures();
    if data.has_shared_textures() && shared_tex.is_none() {
        bail!("{} uses shared textures, but {} is missing (run `nades-pack --shared-textures`)", scene.map, nades_config::shared_textures_pack(crate::assets::packs()).display());
    }
    let mut map = Map::new_with_quality(&gpu.device, &gpu.queue, pack, &data, shared_tex, crate::OFFSCREEN_FORMAT, quality.config(), &|_| {});
    let targets = map.targets(&gpu.device, &gpu.queue, width, height);
    crate::trace::span("stage", "map_upload", t_map, t_map.elapsed());
    stages.push(StageTime { stage: "stage:map_upload".into(), ms: ms(t_map) });

    let t_wait_fx = Instant::now();
    let ((noise, books), fx_load_ms, fx_upload_ms) = effects.join().map_err(|_| anyhow!("the effects' thread panicked"))?.context("the effects' thread had no device")?;
    crate::trace::span("stage", "wait_effects", t_wait_fx, t_wait_fx.elapsed());
    stages.push(StageTime { stage: "stage:wait_effects".into(), ms: ms(t_wait_fx) });
    stages.push(StageTime { stage: "stage:effects_load (bg)".into(), ms: fx_load_ms });
    stages.push(StageTime { stage: "stage:effects_upload (bg)".into(), ms: fx_upload_ms });
    map.composite.set_noise(&gpu.device, &noise);
    if let Some(books) = books {
        map.throw.set_flipbooks(&gpu.device, &books);
    }

    let t_wait_sim = Instant::now();
    let (colliders, built, colliders_ms, sim_ms) = simulated.join().map_err(|_| anyhow!("the colliders' thread panicked"))?;
    crate::trace::span("stage", "wait_sim", t_wait_sim, t_wait_sim.elapsed());
    stages.push(StageTime { stage: "stage:wait_sim".into(), ms: ms(t_wait_sim) });
    stages.push(StageTime { stage: "stage:colliders_load (bg)".into(), ms: colliders_ms });
    stages.push(StageTime { stage: "stage:throws_simulate (bg)".into(), ms: sim_ms });
    let placed: Vec<Placed> = built.into_iter().zip(&scene.throws).map(|(b, t)| (Arc::new(b), t.start)).collect();
    let collider = colliders.map(|c| c.sight);
    if let Some(strong) = arcs {
        let arcs: Vec<_> = placed.iter().enumerate().map(|(k, (b, _))| b.arc(strong == Some(k))).collect();
        map.throw.set_arcs(&gpu.device, &arcs);
    }
    Ok((
        Staged {
            gpu,
            map,
            targets,
            placed,
            players: scene.players.clone(),
            bomb: scene.bomb.clone(),
            kills: scene.kills.clone(),
            shots: scene.shots.clone(),
            annotations: scene.annotations.clone(),
            collider,
            pov: None,
            frame_options: sim::FrameOptions::default(),
        },
        stages,
    ))
}

/// What a throw did, as one JSON line.
pub fn report(k: usize, b: &sim::Built, start: f64) -> String {
    serde_json::to_string(&b.report(k, start)).expect("a report serializes")
}

/// Simulates a scene file's throws against its map's collider, with no GPU, and prints what each did, one JSON line
/// each (`--scene f.json --report`).
pub fn simulate(path: &Path) -> Result<()> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let scene = Scene::parse(&text).map_err(|e| anyhow!("{}: {}", path.display(), e.message))?;
    let colliders = crate::assets::colliders(&scene.map).map_err(|e| eprintln!("collider: {e:#} (grenades fly through walls, no smoke or fire)")).ok();
    // the smoke's light and the result shot are drawing's business: the report reads the flight and the stage
    let built: Vec<_> = scene.throws.par_iter().map(|t| sim::simulate_report(t, colliders.as_ref())).collect();
    for (k, (b, t)) in built.iter().zip(&scene.throws).enumerate() {
        println!("{}", report(k, b, t.start));
    }
    Ok(())
}

/// The camera `view` of throw `k` shows at `t` on the scene's clock.
fn view_camera(s: &Staged, view: ViewName, k: usize, t: f64) -> Result<Eye> {
    let (b, start) = s.placed.get(k).with_context(|| format!("the scene has no throw {k} (it has {})", s.placed.len()))?;
    let camera = sim::views::camera(view, b, b.local(*start, t), None, s.collider.as_ref()).context("the free view needs --setpos and --setang")?;
    Ok(views::of(&camera))
}

#[cfg(test)]
fn draw(s: &mut Staged, eye: &Eye, t: f64, material_seconds: f32) {
    let mut encoder = draw_into(s, eye, t, material_seconds, nades_render::smoke::ACCUMULATE, None);
    for _ in 0..WARM_UP {
        s.map.render_post(&mut encoder, &s.targets);
    }
    s.gpu.queue.submit([encoder.finish()]);
}

/// Draws `t` from `eye`, a smoke averaged over `samples` jittered frames.
fn draw_with(s: &mut Staged, eye: &Eye, t: f64, material_seconds: f32, samples: u32, lineup_flash: Option<usize>) {
    let encoder = draw_into(s, eye, t, material_seconds, samples, lineup_flash);
    s.gpu.queue.submit([encoder.finish()]);
}

/// Records `t` from `eye`, a smoke averaged over `samples` jittered frames, and returns the commands unsubmitted, for
/// the caller's own passes to follow in the same submission. All smoke samples use dynamic uniform offsets so the
/// entire frame (scene + all samples + exposure/bloom) goes in one command encoder and one submission.
fn draw_into(s: &mut Staged, eye: &Eye, t: f64, material_seconds: f32, samples: u32, lineup_flash: Option<usize>) -> wgpu::CommandEncoder {
    let size = s.targets.size();
    let samples = if sim::smoking(&s.placed, t) { samples.max(1) } else { 1 };
    let options = sim::FrameOptions { accumulated: 0, lineup_flash, pov: s.pov, ..s.frame_options };
    let effects = sim::show(&s.gpu, &mut s.map, &s.placed, &s.players, &s.bomb, &s.kills, &s.shots, &s.annotations, s.collider.as_ref(), t, eye, size, options);
    s.map.ready_clouds(&s.gpu.device, &mut s.targets);
    let mut encoder = s.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("scene") });
    s.map.render_scene(&s.gpu.queue, &mut encoder, &s.targets, eye, material_seconds, &effects);
    s.map.render_composite_samples(&s.gpu.queue, &mut encoder, &s.targets, eye, 0, samples);
    s.map.render_post(&mut encoder, &s.targets);
    encoder
}

/// What `--scene` asks for.
pub struct Shot<'a> {
    pub scene: &'a Path,
    pub time: f64,
    pub view: Option<ViewName>,
    pub throw: Option<usize>,
    /// Player name or zero-based index in `scene.players` to spectate from first person (`--spectate <name|idx>`).
    pub spectate: Option<&'a str>,
    /// A CS2 console position and angles (and eye height), in place of a view.
    pub setpos: Option<([f32; 3], [f32; 2], f32)>,
    pub fov: Option<f32>,
    pub arcs: bool,
    pub size: (u32, u32),
    pub quality: nades_render::Quality,
    /// Jittered smoke samples per still (1–16; defaults to 16 on hardware GPUs, 1 on software adapters).
    pub samples: Option<u32>,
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
    pub out: &'a Path,
}

/// Resolves an optional CLI `--spectate` / `--view spectate` request against `scene.players`.
pub(crate) fn resolve_cli_spectate(scene: &Scene, view: Option<ViewName>, spectate: Option<&str>) -> Result<Option<usize>> {
    if let Some(raw) = spectate {
        if view.is_some_and(|v| v != ViewName::Spectate) {
            bail!("--spectate cannot be combined with --view {}", view.unwrap().name());
        }
        let idx = scene.resolve_player_str(raw).map_err(|e| anyhow!("{}: {}", e.code, e.message))?;
        if scene.players[idx].samples.is_empty() {
            bail!("player {} has no samples to spectate", scene.players[idx].name);
        }
        return Ok(Some(idx));
    }
    if view == Some(ViewName::Spectate) {
        let idx = scene.resolve_player(&nades_control::scene::PlayerRef::Index(0)).map_err(|e| anyhow!("{}: {}", e.code, e.message))?;
        if scene.players[idx].samples.is_empty() {
            bail!("player {} has no samples to spectate", scene.players[idx].name);
        }
        return Ok(Some(idx));
    }
    Ok(None)
}

/// One moment of a scene file, offscreen, written as a PNG; what each throw did, one JSON line each, on stdout.
pub fn render(shot: Shot<'_>) -> Result<()> {
    let text = std::fs::read_to_string(shot.scene).with_context(|| format!("reading {}", shot.scene.display()))?;
    let scene = Scene::parse(&text).map_err(|e| anyhow!("{}: {}", shot.scene.display(), e.message))?;
    let spectate_idx = resolve_cli_spectate(&scene, shot.view, shot.spectate)?;
    let k = shot.throw.unwrap_or(0);
    let mut s = stage(&scene, shot.size, shot.arcs.then_some(shot.throw), shot.quality)?;
    let flash_hold_seconds = shot.flash_hold_seconds.unwrap_or(if shot.tactical { nades_control::video::TACTICAL_FLASH_HOLD_SECONDS } else { 0.0 });
    let trail_seconds = shot.trail_seconds.unwrap_or(if shot.tactical { nades_control::video::TACTICAL_TRAIL_SECONDS } else { 0.0 });
    let show_players = shot.show_players.unwrap_or(shot.tactical || !scene.players.is_empty());
    // Honest sightlines by default when spectating (`--xray` still overrides explicitly).
    let xray_players = shot.xray_players.unwrap_or(shot.tactical && spectate_idx.is_none());
    let show_hud = shot.show_hud.unwrap_or(shot.tactical || scene.round.is_some() || !scene.kills.is_empty());
    let show_tracers = shot.show_tracers.unwrap_or(shot.tactical || !scene.shots.is_empty());
    let show_weapons = shot.show_weapons.unwrap_or(true);
    let show_roster = shot.show_roster.unwrap_or(show_hud && spectate_idx.is_none());
    let pov_flash_overlay = shot.pov_flash_overlay.unwrap_or(true);
    let pov_scope_overlay = shot.pov_scope_overlay.unwrap_or(true);
    s.frame_options = sim::FrameOptions {
        accumulated: 0,
        lineup_flash: None,
        pov: None,
        tactical: shot.tactical,
        flash_hold_seconds,
        show_players,
        xray_players,
        show_hud,
        show_tracers,
        pov_scope_overlay,
        trail_seconds,
    };
    for (i, (b, start)) in s.placed.iter().enumerate() {
        println!("{}", report(i, b, *start));
    }
    let mut eye = match shot.setpos {
        Some((setpos, [pitch, yaw], height)) => Eye::from_setpos(setpos, pitch, yaw, height),
        None if spectate_idx.is_some() => {
            let idx = spectate_idx.expect("spectate index");
            let cam = sim::views::spectate_with_scope(&scene.players, idx, shot.time, pov_scope_overlay).context("spectated player has no samples at this time")?;
            views::of(&cam)
        }
        None if shot.frame_active || (s.placed.is_empty() && !scene.players.is_empty()) => {
            views::of(&crate::shot::frame_active_camera(&s.placed, &scene.players, shot.time, s.collider.as_ref()))
        }
        None => view_camera(&s, shot.view.unwrap_or(ViewName::Orbit), k, shot.time)?,
    };
    // through a tracked player's eye (throw POV) or a spectated world player's eye
    let through_throw = (shot.setpos.is_none() && shot.view == Some(ViewName::Player))
        .then_some(k)
        .filter(|k| s.placed.get(*k).is_some_and(|(b, _)| b.throw.player.is_some()));
    let through_spectate = (shot.setpos.is_none()).then_some(spectate_idx).flatten();
    if pov_scope_overlay
        && shot.fov.is_none()
        && let Some(throw_idx) = through_throw
        && let Some((_, _, sample)) = sim::pov_world_sample(sim::PovTarget::Throw(throw_idx), &s.placed, &scene.players, shot.time)
    {
        eye.fov_y = (sim::pov_fov(&sample, true) as f32).to_radians();
    }
    if let Some(fov) = shot.fov {
        eye.fov_y = fov.to_radians();
    }
    s.pov = through_throw.map(sim::PovTarget::Throw).or_else(|| through_spectate.map(sim::PovTarget::Spectate));
    // warm up post-processing on a fresh device (S41), then render final scene + all smoke samples + present + HUD in one submission
    let samples = shot.samples.unwrap_or(if s.gpu.capabilities.software { 1 } else { nades_render::smoke::ACCUMULATE });
    let mut encoder = draw_into(&mut s, &eye, shot.time, 0.0, samples, None);
    for _ in 0..WARM_UP {
        s.map.render_post(&mut encoder, &s.targets);
    }
    let active = sim::active(&s.placed, shot.time);
    let rects = if let Some(k) = through_throw {
        let mut r = sim::player_hud(&s.placed, &scene.players, k, shot.time, shot.size, true, pov_flash_overlay, pov_scope_overlay);
        if show_hud && !scene.kills.is_empty() {
            crate::hud::killfeed(&mut r, &scene.kills, shot.time, shot.size);
        }
        if !scene.annotations.is_empty() {
            sim::annotation_hud(&mut r, &scene.annotations, shot.time, &eye, shot.size, &[]);
        }
        r
    } else if let Some(idx) = through_spectate {
        sim::tactical_hud(
            &scene,
            shot.time,
            &eye,
            shot.size,
            s.collider.as_ref(),
            sim::TacticalHudOptions {
                show_players,
                show_hud,
                xray_players,
                show_weapons,
                show_roster,
                spectate_player: Some(idx),
                crosshair: true,
                pov_flash_overlay,
                pov_scope_overlay,
            },
        )
    } else if show_hud || show_roster || (show_players && !scene.players.is_empty()) || !scene.annotations.is_empty() {
        sim::tactical_hud(
            &scene,
            shot.time,
            &eye,
            shot.size,
            s.collider.as_ref(),
            sim::TacticalHudOptions {
                show_players,
                show_hud,
                xray_players,
                show_weapons,
                show_roster,
                spectate_player: None,
                crosshair: false,
                pov_flash_overlay: false,
                pov_scope_overlay: false,
            },
        )
    } else {
        Vec::new()
    };
    let mut hud = (!rects.is_empty()).then(|| nades_render::hud::Hud::new(&s.gpu.device, crate::OFFSCREEN_FORMAT));
    let hud_verts = hud.as_mut().and_then(|h| h.prepare(&s.gpu.device, &s.gpu.queue, shot.size, &rects));
    let hud_draw = hud.as_ref().zip(hud_verts);
    crate::write_frame_into(&s.gpu, &s.map, &s.targets, encoder, shot.size, shot.out, hud_draw)?;
    eprintln!("{}: {} at {:.2} s, {} throws, showing {}", shot.out.display(), scene.map, shot.time, s.placed.len(), if active.is_empty() { "no effect".into() } else { active.join(", ") });
    // the file is written and the process ends when this returns (main): tearing the device, the map and the
    // colliders down took 10 ms more of every still
    std::mem::forget(s);
    Ok(())
}

/// A scene's steady frame offscreen (`--scene f.json --time s --bench-offscreen n`): `frames` frames of the moment `shot`
/// names at its size, as the window draws a moving view (one sample of a smoke a frame, the present pass included), each
/// finished on the GPU before the next, so a frame's time is its whole cost. One JSON line: the median and the 95th
/// percentile after the warm-up, and what showed.
pub fn bench(shot: Shot<'_>, frames: usize, warm_up: usize, gpu_timings: bool) -> Result<()> {
    let text = std::fs::read_to_string(shot.scene).with_context(|| format!("reading {}", shot.scene.display()))?;
    let scene = Scene::parse(&text).map_err(|e| anyhow!("{}: {}", shot.scene.display(), e.message))?;
    let spectate_idx = resolve_cli_spectate(&scene, shot.view, shot.spectate)?;
    let (width, height) = shot.size;
    let mut s = stage(&scene, shot.size, None, shot.quality)?;
    let flash_hold_seconds = shot.flash_hold_seconds.unwrap_or(if shot.tactical { nades_control::video::TACTICAL_FLASH_HOLD_SECONDS } else { 0.0 });
    let trail_seconds = shot.trail_seconds.unwrap_or(if shot.tactical { nades_control::video::TACTICAL_TRAIL_SECONDS } else { 0.0 });
    let show_players = shot.show_players.unwrap_or(shot.tactical || !scene.players.is_empty());
    let xray_players = shot.xray_players.unwrap_or(shot.tactical && spectate_idx.is_none());
    let show_hud = shot.show_hud.unwrap_or(shot.tactical || scene.round.is_some() || !scene.kills.is_empty());
    let show_tracers = shot.show_tracers.unwrap_or(shot.tactical || !scene.shots.is_empty());
    let pov_scope_overlay = shot.pov_scope_overlay.unwrap_or(true);
    s.frame_options = sim::FrameOptions {
        accumulated: 0,
        lineup_flash: None,
        pov: None,
        tactical: shot.tactical,
        flash_hold_seconds,
        show_players,
        xray_players,
        show_hud,
        show_tracers,
        pov_scope_overlay,
        trail_seconds,
    };
    let mut eye = match shot.setpos {
        Some((setpos, [pitch, yaw], height)) => Eye::from_setpos(setpos, pitch, yaw, height),
        None if spectate_idx.is_some() => {
            let idx = spectate_idx.expect("spectate index");
            let cam = sim::views::spectate_with_scope(&scene.players, idx, shot.time, pov_scope_overlay).context("spectated player has no samples at this time")?;
            views::of(&cam)
        }
        None if shot.frame_active || (s.placed.is_empty() && !scene.players.is_empty()) => {
            views::of(&crate::shot::frame_active_camera(&s.placed, &scene.players, shot.time, s.collider.as_ref()))
        }
        None => view_camera(&s, shot.view.unwrap_or(ViewName::Orbit), shot.throw.unwrap_or(0), shot.time)?,
    };
    if shot.setpos.is_none() {
        s.pov = spectate_idx.map(sim::PovTarget::Spectate);
    }
    if let Some(fov) = shot.fov {
        eye.fov_y = fov.to_radians();
    }
    let output = s.gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("bench"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: crate::OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let output = output.create_view(&Default::default());
    let mut ms = Vec::with_capacity(frames);
    for k in 0..frames {
        let started = std::time::Instant::now();
        // a little motion, as the frame bench has: nothing is cached between frames
        let mut moved = eye;
        moved.eye.x += (k % 2) as f32 * 0.01;
        let mut encoder = draw_into(&mut s, &moved, shot.time, k as f32 / 60.0, 1, None);
        s.map.present(
            &mut encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &output, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(crate::CLEAR), store: wgpu::StoreOp::Store } })],
                ..Default::default()
            }),
            &s.targets,
        );
        s.gpu.queue.submit([encoder.finish()]);
        s.gpu.wait_idle();
        ms.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let mut ms = ms.split_off(warm_up.min(frames.saturating_sub(1)));
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
    let stats = s.map.last_frame_stats();
    let mut out = serde_json::json!({
        "frames": frames,
        "width": width,
        "height": height,
        "time": shot.time,
        "showing": sim::active(&s.placed, shot.time),
        "median_ms": at(0.5),
        "p95_ms": at(0.95),
        "max_ms": at(1.0),
        "render_stats": {
            "submitted_draws": stats.submitted_draws,
            "submitted_triangles": stats.submitted_triangles,
            "culled_draws": stats.culled_draws,
            "prepass_draws": stats.prepass_draws,
            "smoke_samples": stats.smoke_samples,
        }
    });
    if gpu_timings {
        let options = sim::FrameOptions { accumulated: 0, lineup_flash: None, pov: s.pov, ..s.frame_options };
        let effects = sim::show(&s.gpu, &mut s.map, &s.placed, &s.players, &s.bomb, &s.kills, &s.shots, &s.annotations, s.collider.as_ref(), shot.time, &eye, (width, height), options);
        s.map.ready_clouds(&s.gpu.device, &mut s.targets);
        let smoke_samples = u32::from(sim::smoking(&s.placed, shot.time));
        let (method, stages) = crate::measure_gpu_stages(&s.gpu, &s.map, &s.targets, &output, &eye, 0.0, &effects, smoke_samples);
        out["gpu_timing_method"] = serde_json::json!(method);
        out["gpu_stages_ms"] = stages;
    }
    println!("{out}");
    Ok(())
}

/// CS2's crosshair, four green arms with a dark outline round the middle, as rectangles for a `width` × `height`
/// frame in painting order (the outlines, then the arms over them): `x0, y0, x1, y1` with the ends exclusive, and each
/// one's colour. They may reach past the frame.
pub fn crosshair_paints(width: u32, height: u32) -> [nades_render::yuv::Paint; 8] {
    let unit = (f64::from(height) / 720.0).max(0.5);
    let (gap, length, thick) = ((4.0 * unit).round() as i32, (9.0 * unit).round() as i32, (1.5 * unit).round().max(1.0) as i32);
    let (cx, cy) = (width as i32 / 2, height as i32 / 2);
    let arms = |o: i32| {
        [
            [cx + gap - o, cy - thick / 2 - o, cx + gap + length + o, cy + (thick + 1) / 2 + o],
            [cx - gap - length - o, cy - thick / 2 - o, cx - gap + o, cy + (thick + 1) / 2 + o],
            [cx - thick / 2 - o, cy + gap - o, cx + (thick + 1) / 2 + o, cy + gap + length + o],
            [cx - thick / 2 - o, cy - gap - length - o, cx + (thick + 1) / 2 + o, cy - gap + o],
        ]
    };
    let outline = (unit.round() as i32).max(1);
    let (dark, green) = (arms(outline), arms(0));
    std::array::from_fn(|k| if k < 4 { (dark[k], [0, 0, 0]) } else { (green[k - 4], [50, 250, 50]) })
}

/// Paints the crosshair on packed pixels of `channels` bytes each (RGB first).
pub fn crosshair(pixels: &mut [u8], width: u32, height: u32, channels: usize) {
    for ([x0, y0, x1, y1], color) in crosshair_paints(width, height) {
        for y in y0.max(0)..y1.min(height as i32) {
            for x in x0.max(0)..x1.min(width as i32) {
                let i = (y as usize * width as usize + x as usize) * channels;
                pixels[i..i + 3].copy_from_slice(&color);
            }
        }
    }
}

/// The process's CPU time so far, user and system, every thread.
#[cfg(unix)]
fn cpu_seconds() -> Option<f64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage fills the rusage it is given and reports failure with -1
    let usage = (unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0).then(|| unsafe { usage.assume_init() })?;
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some(seconds(usage.ru_utime) + seconds(usage.ru_stime))
}

#[cfg(target_os = "windows")]
fn cpu_seconds() -> Option<f64> {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn ticks(self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn GetProcessTimes(process: *mut core::ffi::c_void, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
    // SAFETY: valid out pointers for kernel32 GetProcessTimes
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &raw mut creation, &raw mut exit, &raw mut kernel, &raw mut user) };
    if ok == 0 {
        return None;
    }
    // FILETIME is in 100-nanosecond intervals
    Some((kernel.ticks() + user.ticks()) as f64 / 1e7)
}

#[cfg(not(any(unix, target_os = "windows")))]
fn cpu_seconds() -> Option<f64> {
    None
}

/// Packed RGBA, `width` texels a row, as packed RGB.
fn rgb_of_rgba(rgba: &[u8], width: u32) -> Vec<u8> {
    crate::rgb_rows(rgba, width as usize * 4, width as usize, [0, 1, 2])
}

/// How many frames the video loop keeps in flight, drawn and waiting for the CPU to read them: three or four were no
/// faster and held 230-480 MB more (S41).
const AHEAD: usize = 2;

/// How many times the first frame is drawn before the one kept (S41).
const WARM_UP: u32 = 3;

/// How a clip's frames leave on stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frames {
    /// One PNG after another.
    Png,
    /// Packed RGBA, 4 bytes a pixel.
    Rgba,
    /// NV12 as FFmpeg would make it of the RGBA, converted on the GPU: 1.5 bytes a pixel, the encoder's own layout (S51).
    Nv12,
}

/// Standard output as a file, for a clip's frames: Rust's stdout is a LineWriter, which looks through every frame
/// for a newline before it writes it (0.1 ms of the render thread a 1920×1080 NV12 frame, which never holds one). The
/// same bytes go out either way, and nothing else writes stdout while a clip renders (its reports go to stderr).
fn stdout_file() -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    let owned = std::os::fd::AsFd::as_fd(&std::io::stdout()).try_clone_to_owned()?;
    #[cfg(windows)]
    let owned = std::os::windows::io::AsHandle::as_handle(&std::io::stdout()).try_clone_to_owned()?;
    Ok(owned.into())
}

/// The rows of a readback without their padding: `row` bytes each, of which the first `packed` are the picture's.
fn unpadded(rows: &[u8], row: usize, packed: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(rows.len() / row * packed);
    for line in rows.chunks_exact(row) {
        bytes.extend_from_slice(&line[..packed]);
    }
    bytes
}

/// A scene's clip as a stream of frames on stdout (PNGs, packed RGBA or NV12: [`Frames`]), with JSON progress on
/// stderr; stills, when asked for, written as PNGs.
pub fn render_video(path: &Path, format: Frames, default_quality: nades_render::Quality, default_samples: Option<u32>) -> Result<()> {
    use nades_control::video::{FrameTimings, ProcessUse, Spread, StageTime, VideoRequest, VideoTimings};
    use std::time::Instant;
    let ms = |since: Instant| since.elapsed().as_secs_f64() * 1e3;
    let request: VideoRequest = serde_json::from_slice(&std::fs::read(path)?)?;
    let request = request.validated().map_err(|e| anyhow!("{}: {}", e.code, e.message))?;
    let quality = request.quality.map(crate::render_quality).unwrap_or(default_quality);
    let (width, height) = (request.width, request.height);
    if format == Frames::Nv12 && height < nades_control::video::NV12_MIN_HEIGHT {
        bail!("NV12 frames need at least {} rows: ask for RGBA", nades_control::video::NV12_MIN_HEIGHT);
    }
    let strong = request.throw.or_else(|| request.shot.first().and_then(nades_control::video::ShotMove::throw));
    let mut setup = Vec::new();
    let mut lap = Instant::now();
    let mut mark = |stage: &str, setup: &mut Vec<StageTime>| {
        setup.push(StageTime { stage: stage.into(), ms: ms(lap) });
        lap = Instant::now();
    };
    // what the map draws, as a collider, is two thirds of the setup: built beside the staging, not after it (S48), and
    // only for a lineup move, whose chase, pull and turn keep clear of it and are audited against it; the other moves
    // keep clear of the map's physics alone
    let lineup = request.shot.iter().any(|m| matches!(m, nades_control::video::ShotMove::Lineup { .. }));
    let sight = lineup.then(|| {
        let map = request.scene.map.clone();
        std::thread::spawn(move || crate::assets::sight(&map))
    });
    let (mut s, stage_sub) = stage_timed(&request.scene, (width, height), request.arcs.then_some(strong), quality)?;
    let flash_hold_seconds = request.effective_flash_hold_seconds();
    let trail_seconds = request.effective_trail_seconds();
    let show_players = request.show_players_enabled();
    let xray_players = request.xray_players_enabled();
    let show_hud = request.show_hud_enabled();
    let show_tracers = request.show_tracers_enabled();
    let show_weapons = request.show_weapons_enabled();
    let show_roster = request.show_roster_enabled();
    let pov_flash_overlay = request.pov_flash_overlay_enabled();
    let pov_scope_overlay = request.pov_scope_overlay_enabled();
    s.frame_options = sim::FrameOptions {
        accumulated: 0,
        lineup_flash: None,
        pov: None,
        tactical: request.tactical,
        flash_hold_seconds,
        show_players,
        xray_players,
        show_hud,
        show_tracers,
        pov_scope_overlay,
        trail_seconds,
    };
    mark("stage: the map on the GPU, the throws simulated", &mut setup);
    setup.extend(stage_sub);
    for (i, (b, start)) in s.placed.iter().enumerate() {
        eprintln!("{}", report(i, b, *start));
    }
    // the shot's length, its moments and its cameras up to a first lineup's release read no collider
    // (`Shot::sight_free_until`): planned without one, the clip's plan goes out and its first frames are drawn while the
    // sight's tree is still building (it ends about 50 ms after the staging, S55). The sight's thread then plans the
    // shot against it and audits it, and the frames take that plan once it is ready, at the latest from the release on
    let initial_collider = (!lineup).then_some(s.collider.as_ref()).flatten();
    let mut shot = (!request.shot.is_empty()).then(|| crate::shot::Shot::new(&request.shot, &s.placed, &request.scene.players, request.start_seconds, initial_collider).with_pov_scope_overlay(pov_scope_overlay));
    let mut sighting = sight.map(|sight| {
        let (moves, placed, players, start, fps) = (request.shot.clone(), s.placed.clone(), request.scene.players.clone(), request.start_seconds, f64::from(request.fps));
        std::thread::spawn(move || -> Sighted {
            let sight = sight.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)).map_err(|e| eprintln!("sight: {e:#} (the shot keeps clear of the map's physics only)")).ok();
            let planned = sight.as_ref().map(|sight| crate::shot::Shot::new(&moves, &placed, &players, start, Some(sight)).with_pov_scope_overlay(pov_scope_overlay));
            let audit = planned.as_ref().zip(sight.as_ref()).map(|(shot, sight)| shot.audit(sight, fps));
            (planned, audit)
        })
    });
    let sight_free_until = shot.as_ref().map_or(0.0, crate::shot::Shot::sight_free_until);
    mark("shot: the moves planned, without the sight (the aim needs none)", &mut setup);
    // a shot of no lineup has nothing to audit, which its status says as it always has
    if shot.is_some() && !lineup {
        print_audit(&crate::lineup::Audit::default());
    }
    // each still's frame
    let stills: Vec<(u32, &str)> = request
        .stills
        .iter()
        .map(|still| {
            let seconds = match still.at {
                nades_control::video::StillAt::Seconds(at) => at,
                nades_control::video::StillAt::Moment(m) => shot.as_ref().and_then(|shot| shot.moment(m)).unwrap_or(0.0),
            };
            ((seconds * f64::from(request.fps)).round() as u32, still.path.as_str())
        })
        .collect();
    let samples = request.samples.or(default_samples).unwrap_or(if s.gpu.capabilities.software { 1 } else { 4 });
    let output_duration = request
        .output_duration_seconds()
        .unwrap_or_else(|| shot.as_ref().map_or(1.0, crate::shot::Shot::seconds));
    let frames = request.frames_for_duration(output_duration);
    if output_duration > 60.0 || frames > 1800 {
        bail!("the clip would last {:.1} s, {frames} frames: at most 60 s and 1800 frames", output_duration);
    }
    // its length, before the first frame: the encoder's bitrate follows from it
    eprintln!("{}", serde_json::json!({"event": "video_plan", "total": frames}));
    let output = s.gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("video frame"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: crate::OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | nades_render::yuv::Nv12::SOURCE_USAGE,
        view_formats: nades_render::yuv::Nv12::SOURCE_VIEW_FORMATS,
    });
    // as NV12 the frame is converted on the GPU, the crosshair painted there; a still's frame is read as RGBA besides
    let nv12 = (format == Frames::Nv12).then(|| nades_render::yuv::Nv12::new(&s.gpu.device, &output, &crosshair_paints(width, height)));
    let (row, packed) = (crate::row_bytes(width) as usize, width as usize * 4);
    let (stream_row, stream_rows, stream_packed) = nv12.as_ref().map_or((row, height as usize, packed), |nv12| (nv12.rows().0 as usize, nv12.rows().1 as usize, width as usize));
    // readbacks for the frames drawn ahead: the GPU draws the next ones while this one goes to the encoder
    let readback = |label: &str, bytes: usize| {
        let buffer = s.gpu.device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: bytes as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let (sender, receiver) = std::sync::mpsc::channel();
        (buffer, sender, receiver)
    };
    let readbacks: Vec<_> = (0..AHEAD).map(|_| readback("video readback", stream_row * stream_rows)).collect();
    let still_readbacks: Vec<_> = (0..if nv12.is_some() && !stills.is_empty() { AHEAD } else { 0 }).map(|_| readback("still readback", row * height as usize)).collect();
    let still_at = |frame: u32| stills.iter().any(|(at, _)| (*at).min(frames - 1) == frame);
    let mut times: [Vec<f64>; 6] = Default::default();
    let [camera_ms, record_ms, wait_ms, convert_ms, stills_ms, write_ms] = &mut times;
    let mut stream = stdout_file().context("standard output")?;
    let view = request.view.unwrap_or(ViewName::Follow);
    let top_spectate = request
        .spectate
        .as_ref()
        .and_then(|p| request.scene.find_player(p))
        .or_else(|| (view == ViewName::Spectate && !request.scene.players.is_empty()).then_some(0));
    let has_spectate = top_spectate.is_some() || request.shot.iter().any(|m| matches!(m, nades_control::video::ShotMove::Spectate { .. }));
    let needs_hud = s.placed.iter().any(|(b, _)| b.throw.player.is_some()) || has_spectate || show_hud || show_roster || (show_players && !request.scene.players.is_empty()) || !request.scene.annotations.is_empty();
    let mut hud = needs_hud.then(|| nades_render::hud::Hud::new(&s.gpu.device, crate::OFFSCREEN_FORMAT));
    // the frames drawn and waiting to be read, oldest first: number, readback, submission, whether it shows the crosshair
    let mut pending: std::collections::VecDeque<(u32, usize, wgpu::SubmissionIndex, bool)> = Default::default();
    let mut writing_stills = Vec::new();
    // Static-hold frame memoization: consecutive identical non-smoke frames (Spot, Aim, AimPoint, Throw holds) reuse
    // the already-encoded bytes of the previous frame with zero GPU render, NV12 compute or readback.
    #[derive(PartialEq, Eq)]
    struct FrameKey {
        eye: [u32; 3],
        rot: [u32; 4],
        fov: u32,
        t: u64,
        aiming: bool,
        lineup_flash: Option<usize>,
        pov: Option<sim::PovTarget>,
        xray_players: bool,
        rects_hash: u64,
    }
    let mut last_key: Option<FrameKey> = None;
    let mut cached_bytes: Vec<u8> = Vec::new();
    let mut next_slot: usize = 0;
    let mut rendered_frames: u32 = 0;
    let mut cached_frames: u32 = 0;
    let drain_one = |device: &wgpu::Device,
                     item: (u32, usize, wgpu::SubmissionIndex, bool),
                     save_cache: bool,
                     cached_bytes: &mut Vec<u8>,
                     stream: &mut std::fs::File,
                     writing_stills: &mut Vec<std::thread::JoinHandle<Result<()>>>,
                     wait_ms: &mut Vec<f64>,
                     convert_ms: &mut Vec<f64>,
                     stills_ms: &mut Vec<f64>,
                     write_ms: &mut Vec<f64>|
     -> Result<()> {
        let (done, slot, submitted, aiming) = item;
        let (buffer, _, mapped) = &readbacks[slot];
        let waiting = Instant::now();
        device.poll(wgpu::PollType::Wait { submission_index: Some(submitted), timeout: Some(std::time::Duration::from_secs(10)) })?;
        mapped.recv_timeout(std::time::Duration::from_secs(1)).context("frame mapping timed out")??;
        let here: Vec<&str> = stills.iter().filter(|(at, _)| (*at).min(frames - 1) == done).map(|(_, path)| *path).collect();
        let still = still_readbacks.get(slot).filter(|_| !here.is_empty());
        if let Some((_, _, mapped)) = still {
            mapped.recv_timeout(std::time::Duration::from_secs(1)).context("still mapping timed out")??;
        }
        crate::trace::span("video", "wait", waiting, waiting.elapsed());
        wait_ms.push(ms(waiting));
        let converting = Instant::now();
        let rows = buffer.slice(..).get_mapped_range()?;
        // the frame as RGBA with its crosshair: what a still shows, and the stream when it is not NV12
        let rgba_of = |rows: &[u8]| {
            let mut rgba = unpadded(rows, row, packed);
            if aiming {
                crosshair(&mut rgba, width, height, 4);
            }
            rgba
        };
        // the rows go to the encoder as they are; a copy only for the crosshair, a still or padded rows
        let (copy, still_rgba) = match (&nv12, still) {
            (Some(_), still) => {
                let still_rgba = still
                    .map(|(buffer, _, _)| -> Result<_> {
                        let rgba = rgba_of(&buffer.slice(..).get_mapped_range()?);
                        buffer.unmap();
                        Ok(rgba)
                    })
                    .transpose()?;
                ((stream_row != stream_packed).then(|| unpadded(&rows, stream_row, stream_packed)), still_rgba)
            }
            (None, _) => ((aiming || !here.is_empty() || format == Frames::Png || row != packed).then(|| rgba_of(&rows)), None),
        };
        let bytes: &[u8] = copy.as_deref().unwrap_or(&rows);
        crate::trace::span("video", "convert", converting, converting.elapsed());
        convert_ms.push(ms(converting));
        let stilling = Instant::now();
        // PNG encoding is a third of a second a still: off this thread, so the frames keep flowing
        let mut still_rgba = still_rgba;
        let n_here = here.len();
        for (idx, still) in here.into_iter().enumerate() {
            let rgba = if nv12.is_some() {
                if idx + 1 == n_here {
                    still_rgba.take().context("a still's frame was not read")?
                } else {
                    still_rgba.clone().context("a still's frame was not read")?
                }
            } else {
                bytes.to_vec()
            };
            let still = still.to_string();
            writing_stills.push(std::thread::spawn(move || -> Result<()> {
                let bytes = crate::image_of(&rgb_of_rgba(&rgba, width), width, height, Path::new(&still))?;
                std::fs::write(&still, bytes).with_context(|| format!("writing {still}"))
            }));
        }
        crate::trace::span("video", "stills", stilling, stilling.elapsed());
        stills_ms.push(ms(stilling));
        let writing = Instant::now();
        if format == Frames::Png {
            let png = crate::png_of(&rgb_of_rgba(bytes, width), width, height)?;
            stream.write_all(&png)?;
            if save_cache {
                *cached_bytes = png;
            }
        } else {
            stream.write_all(bytes)?;
            if save_cache {
                cached_bytes.clear();
                cached_bytes.extend_from_slice(bytes);
            }
        }
        crate::trace::span("video", "write", writing, writing.elapsed());
        write_ms.push(ms(writing));
        drop(rows);
        buffer.unmap();
        eprintln!("{}", serde_json::json!({"event":"video_progress", "frames":done + 1, "total":frames}));
        Ok(())
    };
    for frame in 0..frames {
        let elapsed = f64::from(frame) / f64::from(request.fps);
        if sighting.as_ref().is_some_and(|thread| thread.is_finished() || elapsed >= sight_free_until) {
            let waiting = Instant::now();
            sighted(sighting.take().expect("the sight's thread"), &s, &mut shot, &request)?;
            setup.push(StageTime { stage: "sight: the wait for the shot planned against what the map draws, and audited (on its own thread from the stage on)".into(), ms: ms(waiting) });
        }
        let began = Instant::now();
        let t = shot.as_ref().map_or_else(|| request.scene_time_at(elapsed), |shot| shot.scene_time(elapsed));
        let aiming = shot.as_ref().is_some_and(|shot| shot.crosshair(elapsed));
        let lineup_flash = shot.as_ref().and_then(|shot| shot.lineup_throw(elapsed));
        let eye = match (&mut shot, request.camera_at(elapsed)) {
            (Some(shot), _) => views::of(&shot.camera(elapsed, &s.placed, &request.scene.players, s.collider.as_ref())),
            (None, Some(camera)) => {
                let mut eye = Eye::from_setpos(camera.position, camera.pitch_degrees, camera.yaw_degrees, camera.eye_height_units);
                eye.fov_y = camera.vertical_fov_degrees.to_radians();
                eye
            }
            (None, None) if top_spectate.is_some() => {
                let idx = top_spectate.expect("spectate index");
                let cam = sim::views::spectate_with_scope(&request.scene.players, idx, t, pov_scope_overlay).context("spectated player has no samples at this time")?;
                views::of(&cam)
            }
            (None, None) => {
                let throw_idx = request.throw.unwrap_or(0);
                let mut eye = view_camera(&s, view, throw_idx, t)?;
                if view == ViewName::Player
                    && pov_scope_overlay
                    && let Some((_, _, sample)) = sim::pov_world_sample(sim::PovTarget::Throw(throw_idx), &s.placed, &request.scene.players, t)
                {
                    eye.fov_y = (sim::pov_fov(&sample, true) as f32).to_radians();
                }
                eye
            }
        };
        // through a tracked player's eye (throw POV) or a spectated world player's eye;
        // spectate POV defaults xray_players to false unless explicitly enabled on the request
        s.pov = match &shot {
            Some(shot) => shot.pov(elapsed),
            None => {
                if request.camera_keyframes.is_empty() {
                    if let Some(idx) = top_spectate {
                        Some(sim::PovTarget::Spectate(idx))
                    } else if view == ViewName::Player && !s.placed.is_empty() {
                        Some(sim::PovTarget::Throw(request.throw.unwrap_or(0)))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        };
        let frame_xray = request.xray_for_spectate(matches!(s.pov, Some(sim::PovTarget::Spectate(_))));
        let frame_roster = request.show_roster.unwrap_or(show_hud && !matches!(s.pov, Some(sim::PovTarget::Spectate(_))));
        s.frame_options.xray_players = frame_xray;
        let rects = match s.pov {
            Some(sim::PovTarget::Throw(k)) => {
                let mut r = sim::player_hud(&s.placed, &request.scene.players, k, t, (width, height), true, pov_flash_overlay, pov_scope_overlay);
                if show_hud && !request.scene.kills.is_empty() {
                    crate::hud::killfeed(&mut r, &request.scene.kills, t, (width, height));
                }
                if !request.scene.annotations.is_empty() {
                    sim::annotation_hud(&mut r, &request.scene.annotations, t, &eye, (width, height), &[]);
                }
                r
            }
            Some(sim::PovTarget::Spectate(idx)) => sim::tactical_hud(
                &request.scene,
                t,
                &eye,
                (width, height),
                s.collider.as_ref(),
                sim::TacticalHudOptions {
                    show_players,
                    show_hud,
                    xray_players: frame_xray,
                    show_weapons,
                    show_roster: frame_roster,
                    spectate_player: Some(idx),
                    crosshair: true,
                    pov_flash_overlay,
                    pov_scope_overlay,
                },
            ),
            None if show_hud || frame_roster || (show_players && !request.scene.players.is_empty()) || !request.scene.annotations.is_empty() => sim::tactical_hud(
                &request.scene,
                t,
                &eye,
                (width, height),
                s.collider.as_ref(),
                sim::TacticalHudOptions {
                    show_players,
                    show_hud,
                    xray_players: frame_xray,
                    show_weapons,
                    show_roster: frame_roster,
                    spectate_player: None,
                    crosshair: false,
                    pov_flash_overlay: false,
                    pov_scope_overlay: false,
                },
            ),
            None => Vec::new(),
        };
        camera_ms.push(ms(began));
        let rects_hash = rects.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, r| {
            [
                u64::from(r.at[0].to_bits()),
                u64::from(r.at[1].to_bits()),
                u64::from(r.at[2].to_bits()),
                u64::from(r.at[3].to_bits()),
                u64::from(r.color[0]),
                u64::from(r.color[1]),
                u64::from(r.color[2]),
                u64::from(r.alpha.to_bits()),
            ]
            .into_iter()
            .fold(h, |acc, v| (acc ^ v).wrapping_mul(0x0000_0100_0000_01b3))
        });
        let smoke_active = s.placed.iter().any(|(b, start)| b.stage.cloud.is_some() && t >= b.detonates_at(*start));
        let key = FrameKey {
            eye: eye.eye.to_array().map(f32::to_bits),
            rot: eye.rotation.to_array().map(f32::to_bits),
            fov: eye.fov_y.to_bits(),
            t: t.to_bits(),
            aiming,
            lineup_flash,
            pov: s.pov,
            xray_players: frame_xray,
            rects_hash,
        };
        if !smoke_active && !still_at(frame) && last_key.as_ref() == Some(&key) {
            while let Some(item) = pending.pop_front() {
                let save = pending.is_empty();
                drain_one(&s.gpu.device, item, save, &mut cached_bytes, &mut stream, &mut writing_stills, wait_ms, convert_ms, stills_ms, write_ms)?;
            }
            cached_frames += 1;
            crate::trace::instant("video", "frame:cached", Instant::now());
            let writing = Instant::now();
            stream.write_all(&cached_bytes)?;
            crate::trace::span("video", "write_cached", writing, writing.elapsed());
            write_ms.push(ms(writing));
            eprintln!("{}", serde_json::json!({"event":"video_progress", "frames":frame + 1, "total":frames}));
            continue;
        }
        cached_bytes.clear();
        last_key = Some(key);
        rendered_frames += 1;
        // a device's first two draws bloom a little unlike every later one (up to 28 levels in 0.5% of the pixels, S41):
        // warm up with 1 sample before the first kept frame, timed as a setup stage rather than inflating frame 0's record
        let mat_seconds = t as f32;
        if frame == 0 {
            let warming = Instant::now();
            for _ in 0..WARM_UP {
                draw_with(&mut s, &eye, t, mat_seconds, 1, lineup_flash);
            }
            crate::trace::span("video", "warmup", warming, warming.elapsed());
            setup.push(StageTime { stage: "warmup: GPU pipeline warm-up draws".into(), ms: ms(warming) });
        }
        let recording = Instant::now();
        let mut encoder = draw_into(&mut s, &eye, t, mat_seconds, samples, lineup_flash);
        let slot = next_slot % AHEAD;
        next_slot += 1;
        let (buffer, _, _) = &readbacks[slot];
        let hud_verts = hud.as_mut().and_then(|h| h.prepare(&s.gpu.device, &s.gpu.queue, (width, height), &rects));
        {
            let target = output.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &target, resolve_target: None, depth_slice: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(crate::CLEAR), store: wgpu::StoreOp::Store } })],
                ..Default::default()
            });
            s.map.present(&mut pass, &s.targets);
            if let (Some(hud), Some(verts)) = (&hud, hud_verts) {
                hud.draw_in_pass(&mut pass, verts);
            }
        }
        let rgba_into = |encoder: &mut wgpu::CommandEncoder, buffer: &wgpu::Buffer| {
            encoder.copy_texture_to_buffer(output.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(height) } }, wgpu::Extent3d { width, height, depth_or_array_layers: 1 });
        };
        let still = still_readbacks.get(slot).filter(|_| still_at(frame));
        match &nv12 {
            Some(nv12) => {
                nv12.encode(&mut encoder, buffer, aiming);
                if let Some((buffer, _, _)) = still {
                    rgba_into(&mut encoder, buffer);
                }
            }
            None => rgba_into(&mut encoder, buffer),
        }
        let submitted = s.gpu.queue.submit([encoder.finish()]);
        for (buffer, mapped, _) in std::iter::once(&readbacks[slot]).chain(still) {
            let mapped = mapped.clone();
            buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| { let _ = mapped.send(result); });
        }
        crate::trace::span("video", "record", recording, recording.elapsed());
        record_ms.push(ms(recording));
        pending.push_back((frame, slot, submitted, aiming));
        if pending.len() >= AHEAD
            && let Some(item) = pending.pop_front()
        {
            drain_one(&s.gpu.device, item, false, &mut cached_bytes, &mut stream, &mut writing_stills, wait_ms, convert_ms, stills_ms, write_ms)?;
        }
    }
    while let Some(item) = pending.pop_front() {
        drain_one(&s.gpu.device, item, false, &mut cached_bytes, &mut stream, &mut writing_stills, wait_ms, convert_ms, stills_ms, write_ms)?;
    }
    stream.flush()?;
    // a clip that ends before the release still reports its camera's audit
    if let Some(thread) = sighting.take() {
        sighted(thread, &s, &mut shot, &request)?;
    }
    for still in writing_stills {
        still.join().map_err(|_| anyhow!("a still's writer panicked"))??;
    }
    let frame = FrameTimings {
        frames,
        rendered_frames,
        cached_frames,
        camera: Spread::of(camera_ms),
        record: Spread::of(record_ms),
        wait: Spread::of(wait_ms),
        convert: Spread::of(convert_ms),
        stills: Spread::of(stills_ms),
        write: Spread::of(write_ms),
    };
    let renderer = ProcessUse { cpu_seconds: cpu_seconds(), peak_footprint_bytes: nades_render::memory::footprint().map(|f| f.peak) };
    let timings = VideoTimings { setup, frame, renderer, ..Default::default() };
    let mut event = serde_json::to_value(&timings)?;
    event["event"] = "video_timings".into();
    eprintln!("{event}");
    // the frames are out, the stills written, and the process ends when this returns (main): the GPU is not torn down
    std::mem::forget((s, output, nv12, readbacks, still_readbacks));
    Ok(())
}

/// What a clip's sight thread makes: the shot planned against what the map draws, and its audit (the sight collider
/// itself is dropped as soon as planning and audit finish, freeing ~200+ MB before the frame loop).
type Sighted = (Option<crate::shot::Shot>, Option<crate::lineup::Audit>);

/// Takes the sight's thread's work into the clip: the shot planned against it (or without a sight against the
/// map's physics, as before), and the audit, a JSON line on stderr for the MCP.
fn sighted(thread: std::thread::JoinHandle<Sighted>, s: &Staged, shot: &mut Option<crate::shot::Shot>, request: &nades_control::video::VideoRequest) -> Result<()> {
    let (planned, audit) = thread.join().map_err(|_| anyhow!("the sight collider's thread panicked"))?;
    *shot = Some(planned.unwrap_or_else(|| {
        crate::shot::Shot::new(&request.shot, &s.placed, &request.scene.players, request.start_seconds, s.collider.as_ref()).with_pov_scope_overlay(request.pov_scope_overlay_enabled())
    }));
    if let Some(audit) = audit {
        print_audit(&audit);
    }
    Ok(())
}

/// A shot's audit as the JSON line on stderr the MCP reads into a video's status.
fn print_audit(audit: &crate::lineup::Audit) {
    eprintln!("{}", serde_json::json!({"event": "camera_audit", "frames": audit.frames, "clipped": audit.clipped, "hidden": audit.hidden}));
}

#[cfg(test)]
mod tests {
    use super::*;
    use nades_control::scene::{Grenade, Movement, SceneThrow};

    /// The throws simulated beside the staging, lit from the pack's sun, are the ones simulated after it against the
    /// map's own (as they were before): every grenade kind's flight, stage, lit volume and result shot.
    #[test]
    #[ignore = "needs the packs built and a GPU"]
    fn throws_simulated_beside_the_staging_are_the_ones_simulated_after_it() {
        for (map, feet, pitch, yaw) in [("de_anubis", [837.97, -763.97, -11.97], -13.82, 151.83), ("de_mirage", [1296.0, 32.0, -167.97], -28.89, -166.0)] {
            let mut scene = Scene::new(map);
            scene.throws = [Grenade::Smoke, Grenade::Molotov, Grenade::Flash, Grenade::He].into_iter().map(|g| SceneThrow { movement: Movement::Jumpthrow, ..SceneThrow::new(g, feet, pitch, yaw) }).collect();
            let s = stage(&scene, (64, 36), None, nades_render::Quality::High).unwrap();
            let colliders = crate::assets::colliders(map).ok();
            assert!(colliders.is_some(), "{map} has no colliders");
            let sun = s.map.toward_sun().as_dvec3();
            let of = |b: &sim::Built| format!("{:?}", (&b.path, &b.stage, &b.volume, &b.result, b.id));
            for ((b, start), t) in s.placed.iter().zip(&scene.throws) {
                assert_eq!(*start, t.start);
                assert_eq!(of(b), of(&sim::simulate(t, colliders.as_ref(), sun)), "{map}'s {:?}", t.grenade);
            }
            assert!(s.placed.iter().any(|(b, _)| b.volume.is_some()), "{map}: no smoke to compare");
        }
    }

    /// Two smokes on Mirage, both up at 10 s: the nearer one's pass reads the farther one's through a target between.
    const TWO_SMOKES: &str = r#"{"format": "nades-sandbox-scene", "version": 1, "map": "de_mirage", "throws": [
        {"grenade": "smoke", "feet": [1296.0, 32.0, -167.97], "pitch": -28.89, "yaw": -166.0, "crouch": false, "movement": "jumpthrow", "click": "left", "start": 0.0},
        {"grenade": "smoke", "feet": [1296.0, 32.0, -167.97], "pitch": -20.0, "yaw": -176.0, "crouch": false, "movement": "jumpthrow", "click": "left", "start": 0.0}]}"#;

    /// A kept map shown again gets new targets (the window makes them when the map it draws changes), and its nearer
    /// smoke then meets that frame's depth, not the depth its last visit drew: the same picture as the same frames on
    /// the targets it had. `cargo test --release -p nades-sandbox second_smoke -- --ignored`
    #[test]
    #[ignore = "needs the packs"]
    fn a_second_smoke_meets_its_own_frames_depth_on_new_targets() {
        let scene = Scene::parse(TWO_SMOKES).unwrap();
        let (size, t) = ((480, 270), 10.0);
        let dir = std::env::temp_dir().join(format!("nades-two-smokes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // the map drawn from above, then (after new targets, as a kept map shown again gets) from the orbit
        let shown = |again: bool| -> Vec<u8> {
            let mut s = stage(&scene, size, None, nades_render::Quality::High).unwrap();
            draw(&mut s, &Eye::from_setpos([0.0, 0.0, 6000.0], 89.0, 0.0, 64.0), t, 0.0);
            if again {
                s.targets = s.map.targets(&s.gpu.device, &s.gpu.queue, size.0, size.1);
            }
            let orbit = view_camera(&s, ViewName::Orbit, 0, t).unwrap();
            draw(&mut s, &orbit, t, 0.0);
            let path = dir.join(if again { "again.png" } else { "kept.png" });
            crate::write_frame(&s.gpu, &s.map, &s.targets, size, &path).unwrap();
            let mut png = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap())).read_info().unwrap();
            let mut rgb = vec![0; png.output_buffer_size().unwrap()];
            png.next_frame(&mut rgb).unwrap();
            rgb
        };
        // the process's first device draws its first frames unlike the ones after it (the driver's tiled-vertex buffer
        // starts small and splits passes): one round before the two compared
        shown(false);
        let (kept, again) = (shown(false), shown(true));
        let _ = std::fs::remove_dir_all(&dir);
        // the old depth moved 22,170 values (5.7%), the smoke's foot and side; the driver's speckles on triangle edges,
        // which vary from run to run, 0-2,451
        let differing = kept.iter().zip(&again).filter(|(a, b)| a != b).count();
        assert!(differing * 100 < kept.len(), "{differing} of {} values differ", kept.len());
    }
}

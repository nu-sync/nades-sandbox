//! Clean-room digital twin map renderer (`nades-twin`) delegating to the unified Phase 3
//! Forward+ renderer in [`nades_render`].

use std::sync::Arc;

use nades_pack::Pack;
use nades_pack::scene::Scene;
use nades_render::View;
use nades_render::map::{FrameEffects, Map, SharedTextureSource, Targets};

pub use nades_render::map::DebugView;
pub use nades_render::{AoMode, Quality, QualityConfig};

/// Per-size offscreen render targets for [`TwinMap`].
pub type TwinTargets = Targets;

/// Thin wrapper around [`nades_render::map::Map`] preserving the `nades-twin` API surface.
pub struct TwinMap {
    map: Map,
    pub quality: QualityConfig,
    pub gpu_bytes: u64,
    pub water_draws: usize,
    pub glass_draws: usize,
    pub env_map_count: usize,
    pub indoor_light_count: usize,
}

impl TwinMap {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &'static Pack,
        scene: &Scene,
        shared_source: Option<Arc<SharedTextureSource>>,
        output: wgpu::TextureFormat,
        quality: QualityConfig,
    ) -> Self {
        let map = Map::new_with_quality(device, queue, pack, scene, shared_source, output, quality, &|_| {});
        let gpu_bytes = map.gpu_bytes;
        let water_draws = map.water_draws;
        let glass_draws = map.glass_draws;
        let env_map_count = map.env_map_count;
        let indoor_light_count = map.indoor_light_count;
        Self { map, quality, gpu_bytes, water_draws, glass_draws, env_map_count, indoor_light_count }
    }

    pub fn targets(&self, device: &wgpu::Device, queue: &wgpu::Queue, width: u32, height: u32) -> TwinTargets {
        self.map.targets(device, queue, width, height)
    }

    pub fn render(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, targets: &TwinTargets, view: &View, time: f32, debug: DebugView) {
        self.map.render_debug(queue, encoder, targets, view, time, &FrameEffects::default(), debug);
    }

    pub fn present<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, targets: &'a TwinTargets) {
        self.map.present(pass, targets);
    }
}

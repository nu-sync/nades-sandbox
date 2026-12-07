//! First-class rendering quality presets (`Low`, `Medium`, `High`, `Ultra`) governing MSAA, XeGTAO,
//! texture mip upload ceiling, anisotropic filtering, and CS2 surface shader features.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Named quality tier selectable via `--quality low|medium|high|ultra`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Low,
    Medium,
    High,
    #[default]
    Ultra,
}

/// Screen-space ambient occlusion execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AoMode {
    Off,
    HalfRes,
    FullRes,
    Ultra,
}

/// Resolved rendering knobs for one [`Quality`] preset.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QualityConfig {
    pub preset: Quality,
    /// WebGPU-guaranteed MSAA sample count (1 or 4).
    pub msaa_samples: u32,
    /// Sharpened alpha-to-coverage on alpha-tested foliage, fences, and grates (active when `msaa_samples > 1`).
    pub alpha_to_coverage: bool,
    pub ao: AoMode,
    /// Horizon slices per pixel for XeGTAO.
    pub ao_slices: u32,
    /// Steps marched per side along each slice.
    pub ao_steps: u32,
    /// World-space occlusion search radius in metres.
    pub ao_radius_m: f32,
    /// Artistic AO contrast exponent applied to indirect lighting only.
    pub ao_power: f32,
    /// Jimenez multi-bounce color approximation in crevices.
    pub ao_multi_bounce: bool,
    /// Anisotropic filtering clamp for material textures (4, 8, or 16).
    pub anisotropy: u16,
    /// Maximum material texture dimension uploaded to VRAM (skips finer mips on lower tiers; lightmaps/sky unaffected).
    pub max_texture_size: u32,
    /// Lagarde specular occlusion from material + screen-space AO.
    pub specular_occlusion: bool,
    /// Depth-based water absorption, refraction, dual ripples, and Fresnel reflection for `csgo_water_fancy.vfx`.
    pub water_refraction: bool,
    /// Physical Schlick Fresnel + translucent scene background for `csgo_glass.vfx`.
    pub glass_fresnel: bool,
    /// Backlit sunlit subsurface scattering for `csgo_foliage.vfx`.
    pub foliage_subsurface: bool,
    /// Vertex-painted puddle wetness (`paint.z`) on `F_WETNESS` `csgo_environment_blend` surfaces.
    pub wetness_puddles: bool,
    /// 3-layer tangent-space interior parallax for `csgo_simple_3layer_parallax.vfx` windows.
    pub parallax_windows: bool,
    /// Parallax-corrected indoor cubemaps (`EnvMapArray` / box-projected IBL) with edge-fade blending.
    pub indoor_cubemaps: bool,
    /// Indoor direct lights (`light_omni2`, `light_barn`, `light_rect`) with 4-channel baked shadow masks.
    pub indoor_lights: bool,
    /// Detail texture blending on `csgo_complex.vfx` and `csgo_vertexlitgeneric.vfx`.
    pub detail_textures: bool,
}

impl Quality {
    pub const ALL: [Quality; 4] = [Quality::Low, Quality::Medium, Quality::High, Quality::Ultra];

    pub fn name(self) -> &'static str {
        match self {
            Quality::Low => "low",
            Quality::Medium => "medium",
            Quality::High => "high",
            Quality::Ultra => "ultra",
        }
    }

    pub fn config(self) -> QualityConfig {
        match self {
            Quality::Low => QualityConfig {
                preset: self,
                msaa_samples: 1,
                alpha_to_coverage: false,
                ao: AoMode::Off,
                ao_slices: 0,
                ao_steps: 0,
                ao_radius_m: 0.0,
                ao_power: 1.0,
                ao_multi_bounce: false,
                anisotropy: 4,
                max_texture_size: 512,
                specular_occlusion: false,
                water_refraction: false,
                glass_fresnel: false,
                foliage_subsurface: false,
                wetness_puddles: false,
                parallax_windows: false,
                indoor_cubemaps: false,
                indoor_lights: false,
                detail_textures: false,
            },
            Quality::Medium => QualityConfig {
                preset: self,
                msaa_samples: 1,
                alpha_to_coverage: false,
                ao: AoMode::HalfRes,
                ao_slices: 2,
                ao_steps: 4,
                ao_radius_m: 1.15,
                ao_power: 1.15,
                ao_multi_bounce: false,
                anisotropy: 8,
                max_texture_size: 1024,
                specular_occlusion: true,
                water_refraction: true,
                glass_fresnel: true,
                foliage_subsurface: true,
                wetness_puddles: true,
                parallax_windows: true,
                indoor_cubemaps: true,
                indoor_lights: false,
                detail_textures: true,
            },
            Quality::High => QualityConfig {
                preset: self,
                msaa_samples: 4,
                alpha_to_coverage: true,
                ao: AoMode::FullRes,
                ao_slices: 3,
                ao_steps: 5,
                ao_radius_m: 1.25,
                ao_power: 1.25,
                ao_multi_bounce: false,
                anisotropy: 16,
                max_texture_size: 1024,
                specular_occlusion: true,
                water_refraction: true,
                glass_fresnel: true,
                foliage_subsurface: true,
                wetness_puddles: true,
                parallax_windows: true,
                indoor_cubemaps: true,
                indoor_lights: true,
                detail_textures: true,
            },
            Quality::Ultra => QualityConfig {
                preset: self,
                msaa_samples: 4,
                alpha_to_coverage: true,
                ao: AoMode::Ultra,
                ao_slices: 4,
                ao_steps: 6,
                ao_radius_m: 1.45,
                ao_power: 1.35,
                ao_multi_bounce: true,
                anisotropy: 16,
                max_texture_size: 2048,
                specular_occlusion: true,
                water_refraction: true,
                glass_fresnel: true,
                foliage_subsurface: true,
                wetness_puddles: true,
                parallax_windows: true,
                indoor_cubemaps: true,
                indoor_lights: true,
                detail_textures: true,
            },
        }
    }
}

impl QualityConfig {
    /// Whether this preset runs the Depth+Normal prepass and XeGTAO compute pass.
    pub fn uses_ao(self) -> bool {
        self.ao != AoMode::Off
    }

    /// Dimensions of the XeGTAO target for a full frame of `(width, height)`.
    pub fn ao_size(self, width: u32, height: u32) -> (u32, u32) {
        match self.ao {
            AoMode::HalfRes => ((width / 2).max(1), (height / 2).max(1)),
            AoMode::Off | AoMode::FullRes | AoMode::Ultra => (width.max(1), height.max(1)),
        }
    }

    /// Packed feature flags passed into `FrameUniform.quality_flags`.
    pub fn shader_flags(self) -> u32 {
        let mut f = 0u32;
        if self.uses_ao() {
            f |= 1 << 0;
        }
        if self.ao_multi_bounce {
            f |= 1 << 1;
        }
        if self.specular_occlusion {
            f |= 1 << 2;
        }
        if self.foliage_subsurface {
            f |= 1 << 3;
        }
        if self.wetness_puddles {
            f |= 1 << 4;
        }
        if self.water_refraction {
            f |= 1 << 5;
        }
        if self.glass_fresnel {
            f |= 1 << 6;
        }
        if self.alpha_to_coverage && self.msaa_samples > 1 {
            f |= 1 << 7;
        }
        if self.parallax_windows {
            f |= 1 << 8;
        }
        if self.indoor_cubemaps {
            f |= 1 << 9;
        }
        if self.indoor_lights {
            f |= 1 << 10;
        }
        if self.detail_textures {
            f |= 1 << 11;
        }
        f
    }
}

impl fmt::Display for Quality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Quality {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Quality::Low),
            "medium" | "med" => Ok(Quality::Medium),
            "high" => Ok(Quality::High),
            "ultra" => Ok(Quality::Ultra),
            other => Err(format!("unknown quality preset '{other}' (expected low, medium, high, or ultra)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_parse_and_use_valid_webgpu_sample_counts() {
        for q in Quality::ALL {
            assert_eq!(q.name().parse::<Quality>().unwrap(), q);
            let cfg = q.config();
            assert!(matches!(cfg.msaa_samples, 1 | 4), "{q}: invalid MSAA {}", cfg.msaa_samples);
            assert!(matches!(cfg.anisotropy, 4 | 8 | 16));
        }
        assert!(!Quality::Low.config().uses_ao());
        assert!(!Quality::Low.config().indoor_cubemaps);
        assert!(!Quality::Low.config().indoor_lights);
        assert!(!Quality::Low.config().parallax_windows);
        assert_eq!(Quality::Medium.config().ao_size(1280, 720), (640, 360));
        assert!(Quality::Medium.config().indoor_cubemaps);
        assert!(Quality::Medium.config().parallax_windows);
        assert!(!Quality::Medium.config().indoor_lights);
        assert_eq!(Quality::default(), Quality::Ultra);
        assert_eq!(Quality::High.config().ao_size(1280, 720), (1280, 720));
        assert!(Quality::High.config().indoor_cubemaps);
        assert!(Quality::High.config().indoor_lights);
        assert_eq!(Quality::High.config().max_texture_size, 1024);
        assert!(Quality::Ultra.config().ao_multi_bounce);
        assert!(Quality::Ultra.config().indoor_cubemaps);
        assert!(Quality::Ultra.config().indoor_lights);
        assert_eq!(Quality::Ultra.config().max_texture_size, 2048);
    }
}

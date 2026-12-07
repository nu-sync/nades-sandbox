//! The map's entities, from the entity lump Source 2 Viewer's CLI decompiles from the map's VPK ([`crate::lump`],
//! `maps/<map>/entities/default_ents.vents`): blocks of `key value` lines between `====N====` lines. The packer reads the sun's baked shadow channel and the light probe volumes from them.

use std::collections::HashMap;

use glam::{Mat4, Vec3};
use nades_pack::scene::{Bounds, EnvMapVolume, Light, LightKind, ProbeVolume};

use crate::materials::{INCH, srgb_to_linear};

/// One entity: its keys and values (quotes and `resource_name:` prefixes taken off).
pub type Entity = HashMap<String, String>;

/// Every entity of a lump's text.
pub fn parse(text: &str) -> Vec<Entity> {
    text.split("\n====")
        .map(|block| {
            block
                .lines()
                .filter_map(|line| {
                    let mut words = line.trim().splitn(2, char::is_whitespace);
                    let key = words.next()?.trim();
                    if key.is_empty() || key.starts_with("====") {
                        return None;
                    }
                    let value = words.next().unwrap_or("").trim();
                    let value = value.strip_prefix("resource_name:").unwrap_or(value).trim_matches('"');
                    Some((key.to_string(), value.to_string()))
                })
                .collect::<Entity>()
        })
        .filter(|e: &Entity| e.contains_key("classname"))
        .collect()
}

fn numbers(value: Option<&String>) -> Vec<f32> {
    value.map_or_else(Vec::new, |v| v.trim_matches(|c| c == '[' || c == ']').split([' ', ',']).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect())
}

fn vector(e: &Entity, key: &str) -> Option<Vec3> {
    let n = numbers(e.get(key));
    (n.len() >= 3).then(|| Vec3::new(n[0], n[1], n[2]))
}

fn number(e: &Entity, key: &str) -> Option<f32> {
    e.get(key)?.trim().parse().ok()
}

fn int(e: &Entity, key: &str) -> Option<i32> {
    e.get(key)?.trim().parse::<i32>().ok().or_else(|| number(e, key).map(|f| f as i32))
}

fn is_enabled(e: &Entity) -> bool {
    e.get("startdisabled").map(String::as_str) != Some("true") && e.get("enabled").map(String::as_str) != Some("false")
}

/// Converts a colour temperature in Kelvin (e.g. 1000..40000 K) to linear RGB (Tanner Helland sRGB approximation, linearized).
pub fn kelvin_to_linear_rgb(kelvin: f32) -> [f32; 3] {
    let temp = (kelvin.clamp(1000.0, 40000.0)) / 100.0;
    let r = if temp <= 66.0 {
        1.0
    } else {
        (329.698_73 * (temp - 60.0).powf(-0.133_204_76) / 255.0).clamp(0.0, 1.0)
    };
    let g = if temp <= 66.0 {
        ((99.470_8 * temp.ln() - 161.119_57) / 255.0).clamp(0.0, 1.0)
    } else {
        (288.122_16 * (temp - 60.0).powf(-0.075_514_85) / 255.0).clamp(0.0, 1.0)
    };
    let b = if temp >= 66.0 {
        1.0
    } else if temp <= 19.0 {
        0.0
    } else {
        ((138.517_73 * (temp - 10.0).ln() - 305.044_8) / 255.0).clamp(0.0, 1.0)
    };
    [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b)]
}

fn swizzle_source_to_scene(v: Vec3) -> [f32; 3] {
    [v.y, v.z, v.x]
}

fn compiled_path(path: &str) -> String {
    let norm = path.replace('\\', "/");
    if norm.ends_with("_c") { norm } else { format!("{norm}_c") }
}

/// Primary baked cubemap array VPK entry named by the map's cubemap entities (e.g. `maps/<map>/cubemaps/env_cubemap_array.vtex_c`).
pub fn env_map_texture(entities: &[Entity]) -> Option<String> {
    for e in entities {
        let class = e.get("classname").map(String::as_str);
        if !matches!(class, Some("env_combined_light_probe_volume" | "env_cubemap_box" | "env_cubemap")) {
            continue;
        }
        if e.get("customcubemaptexture").is_some_and(|s| !s.is_empty()) {
            continue;
        }
        if let Some(tex) = e.get("cubemaptexture").filter(|s| !s.is_empty()) {
            return Some(compiled_path(tex));
        }
    }
    None
}

/// Folds L0/L1 `CUBEMAP_RADIANCE_SH` (27 floats: 9 R, 9 G, 9 B) into a glTF world-space luminance vector
/// `[sh_x, sh_y, sh_z, sh_dc]` so `baked_luma = dot(vec4(world_N, 1.0), normalization_sh)`.
fn normalization_sh(coeffs: &[f32; 27], rot_source: Mat4) -> Option<[f32; 4]> {
    let luma = |i: usize| 0.2126 * coeffs[i] + 0.7152 * coeffs[9 + i] + 0.0722 * coeffs[18 + i];
    // Standard cosine-convolved Lambertian SH (/ pi):
    // L0: Y00 = 0.28209479; L1: (2/3) * sqrt(3/(4*pi)) = 0.32573501 with Valve/DX basis (-y, +z, -x)
    const C0: f32 = 0.282_094_8;
    const C1: f32 = 0.325_735;
    let dc = luma(0) * C0;
    if !(dc.is_finite() && dc > 1e-6) {
        return None;
    }
    let dir_local = Vec3::new(-luma(3) * C1, -luma(1) * C1, luma(2) * C1);
    let dir_world_source = rot_source.transform_vector3(dir_local);
    let [sx, sy, sz] = swizzle_source_to_scene(dir_world_source);
    (sx.is_finite() && sy.is_finite() && sz.is_finite()).then_some([sx, sy, sz, dc])
}

/// Baked indoor cubemap volumes referencing `primary_texture`, sorted highest priority -> smallest volume -> lowest array index.
pub fn env_map_volumes(entities: &[Entity], primary_texture: &str, sh: &[[f32; 27]], cube_count: u32) -> Vec<EnvMapVolume> {
    let mut volumes: Vec<(i32, f32, u32, EnvMapVolume)> = Vec::new();
    for e in entities {
        let class = e.get("classname").map(String::as_str);
        if !matches!(class, Some("env_combined_light_probe_volume" | "env_cubemap_box" | "env_cubemap")) {
            continue;
        }
        if e.get("customcubemaptexture").is_some_and(|s| !s.is_empty()) {
            continue;
        }
        let Some(tex) = e.get("cubemaptexture").filter(|s| !s.is_empty()) else { continue };
        if !compiled_path(tex).eq_ignore_ascii_case(primary_texture) {
            continue;
        }
        let array_index = int(e, "array_index").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        if array_index >= cube_count {
            continue;
        }
        let origin = vector(e, "origin").unwrap_or(Vec3::ZERO);
        let angles = vector(e, "angles").unwrap_or(Vec3::ZERO);
        let rot = rotation(angles);
        let to_entity = (Mat4::from_translation(origin) * rot).inverse();
        let to_local = to_entity * source_from_scene();
        let to_scene = to_local.inverse();
        let (projection, box_mins, box_maxs, proj_mins, proj_maxs, fade, volume_measure) = if class == Some("env_cubemap") {
            let r = number(e, "influenceradius").unwrap_or(512.0).max(1.0);
            let fade_d = number(e, "edge_fade_dist").unwrap_or(0.0);
            (
                0u8,
                Vec3::splat(-r - 0.1),
                Vec3::splat(r + 0.1),
                Vec3::splat(-r),
                Vec3::splat(r),
                Vec3::splat(fade_d),
                (4.0 / 3.0) * std::f32::consts::PI * r * r * r,
            )
        } else {
            let (Some(raw_min), Some(raw_max)) = (vector(e, "box_mins"), vector(e, "box_maxs")) else { continue };
            let size = (raw_max - raw_min).max(Vec3::splat(1e-3));
            let proj_min = vector(e, "boxproject_mins").unwrap_or(raw_min);
            let proj_max = vector(e, "boxproject_maxs").unwrap_or(raw_max);
            let fade = vector(e, "edge_fade_dists").unwrap_or(Vec3::ZERO);
            (1u8, raw_min - Vec3::splat(0.1), raw_max + Vec3::splat(0.1), proj_min, proj_max, fade, size.x * size.y * size.z)
        };
        let inv = |d: f32| if d > 0.0 { 1.0 / d } else { f32::MAX };
        let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for k in 0..8 {
            let c = Vec3::new(
                if k & 1 == 0 { box_mins.x } else { box_maxs.x },
                if k & 2 == 0 { box_mins.y } else { box_maxs.y },
                if k & 4 == 0 { box_mins.z } else { box_maxs.z },
            );
            let s = to_scene.transform_point3(c);
            lo = lo.min(s);
            hi = hi.max(s);
        }
        let priority = int(e, "indoor_outdoor_level").unwrap_or(0);
        let norm_sh = sh.get(array_index as usize).and_then(|c| normalization_sh(c, rot));
        volumes.push((
            priority,
            volume_measure,
            array_index,
            EnvMapVolume {
                to_local: to_local.to_cols_array(),
                box_mins: box_mins.to_array(),
                box_maxs: box_maxs.to_array(),
                proj_mins: proj_mins.to_array(),
                proj_maxs: proj_maxs.to_array(),
                inv_edge: [inv(fade.x), inv(fade.y), inv(fade.z)],
                array_index,
                projection,
                priority,
                normalization_sh: norm_sh,
                bounds: Bounds { min: lo.to_array(), max: hi.to_array() },
            },
        ));
    }
    volumes.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)));
    volumes.into_iter().map(|(_, _, _, v)| v).collect()
}

/// Non-sun dynamic (`directlight == 2`) and stationary (`directlight == 3`) indoor direct lights
/// (`light_omni2`, `light_barn`, `light_rect`). Excludes disabled and static-only (`directlight == 0 | 1`) lights.
pub fn indoor_lights(entities: &[Entity], max_shadow_channels: u8) -> Vec<Light> {
    let mut lights = Vec::new();
    for e in entities {
        let Some(class) = e.get("classname").map(String::as_str) else { continue };
        if !matches!(class, "light_omni2" | "light_barn" | "light_rect") || !is_enabled(e) {
            continue;
        }
        // Only Dynamic (2) and Stationary (3) emit runtime direct light; Static (1) is already baked into irradiance.
        let direct_light = int(e, "directlight").unwrap_or(2);
        if direct_light != 2 && direct_light != 3 {
            continue;
        }
        let render_diffuse = e.get("renderdiffuse").map(String::as_str).is_none_or(|v| v != "false" && v != "0");
        let render_specular = int(e, "renderspecular").unwrap_or(1) != 0;
        if !render_diffuse && !render_specular {
            continue;
        }
        let base_color = if int(e, "colormode").unwrap_or(0) != 0 {
            kelvin_to_linear_rgb(number(e, "colortemperature").unwrap_or(6600.0))
        } else {
            let c = vector(e, "color").unwrap_or(Vec3::splat(255.0));
            [srgb_to_linear((c.x / 255.0).clamp(0.0, 1.0)), srgb_to_linear((c.y / 255.0).clamp(0.0, 1.0)), srgb_to_linear((c.z / 255.0).clamp(0.0, 1.0))]
        };
        let brightness = number(e, "brightness").unwrap_or(0.0);
        let brightness_scale = number(e, "brightnessscale").unwrap_or(1.0);
        let linear_brightness = brightness.exp2() * brightness_scale;
        if !(linear_brightness.is_finite() && linear_brightness > 1e-6) {
            continue;
        }
        let color = base_color.map(|c| c * linear_brightness);
        if color.iter().all(|&c| c <= 1e-7) {
            continue;
        }
        let origin = vector(e, "origin").unwrap_or(Vec3::ZERO);
        let position = swizzle_source_to_scene(origin * INCH);
        let angles = vector(e, "angles").unwrap_or(Vec3::ZERO);
        let rot = rotation(angles);
        let direction = swizzle_source_to_scene(rot.transform_vector3(Vec3::X).normalize());
        let right = swizzle_source_to_scene(rot.transform_vector3(Vec3::Y).normalize());
        let up = swizzle_source_to_scene(rot.transform_vector3(Vec3::Z).normalize());
        let range = number(e, "range").unwrap_or(512.0).max(1.0) * INCH;
        let skirt = number(e, "skirt").unwrap_or(0.1).clamp(0.0, 1.0);
        let min_roughness = number(e, "minroughness").unwrap_or(0.04).max(0.04);
        let raw_shadow = int(e, "bakedshadowindex").or_else(|| int(e, "bakelightindex")).unwrap_or(-1);
        let shadow_channel = u8::try_from(raw_shadow).ok().filter(|&c| c < max_shadow_channels && c < 4);
        let sp = numbers(e.get("size_params"));
        let (kind, extra_pad) = match class {
            "light_omni2" => {
                let inner_deg = number(e, "inner_angle").unwrap_or(0.0).clamp(0.0, 180.0);
                let outer_deg = number(e, "outer_angle").unwrap_or(180.0).clamp(inner_deg, 180.0);
                let raw_shape = int(e, "shape").unwrap_or(0);
                let shape = if (0..=3).contains(&raw_shape) { raw_shape as u8 } else { 3 };
                let lum_size = number(e, "luminaire_size").unwrap_or(0.0).max(0.0) * INCH;
                let size_params = [sp.first().copied().unwrap_or(0.0).max(0.0) * INCH, sp.get(1).copied().unwrap_or(0.0).max(0.0) * INCH];
                (LightKind::Omni { inner_cos: inner_deg.to_radians().cos(), outer_cos: outer_deg.to_radians().cos(), shape, luminaire_size: lum_size, size_params }, lum_size.max(size_params[0]))
            }
            "light_barn" => {
                let half_size = [sp.first().copied().unwrap_or(16.0).max(0.0) * INCH, sp.get(1).copied().unwrap_or(16.0).max(0.0) * INCH];
                let inv_near = sp.get(2).copied().unwrap_or(0.0) / INCH;
                let softness = [number(e, "soft_x").unwrap_or(0.25).clamp(0.0, 1.0), number(e, "soft_y").unwrap_or(0.25).clamp(0.0, 1.0)];
                let skirt_near = number(e, "skirt_near").unwrap_or(0.05).clamp(0.0, 1.0);
                let shape = number(e, "shape").unwrap_or(0.0).clamp(0.0, 1.0);
                let sh_v = numbers(e.get("shear"));
                let shear = [sh_v.first().copied().unwrap_or(0.0), sh_v.get(1).copied().unwrap_or(0.0)];
                let lum_size = number(e, "luminaire_size").unwrap_or(4.0).max(0.0) * INCH;
                let lum_shape = int(e, "luminaire_shape").unwrap_or(0).clamp(0, 2) as u8;
                (LightKind::Barn { half_size, inv_near, softness, skirt_near, shape, shear, luminaire_size: lum_size, luminaire_shape: lum_shape }, half_size[0].max(half_size[1]))
            }
            "light_rect" => {
                let half_size = [sp.first().copied().unwrap_or(16.0).max(0.0) * INCH, sp.get(1).copied().unwrap_or(16.0).max(0.0) * INCH];
                let shape = int(e, "shape").unwrap_or(0).clamp(0, 1) as u8;
                (LightKind::Rect { half_size, shape }, half_size[0].max(half_size[1]))
            }
            _ => unreachable!(),
        };
        let bounds = if e.get("precomputedfieldsvalid").is_some_and(|v| v == "true" || v == "1")
            && let (Some(bmin), Some(bmax)) = (vector(e, "precomputedboundsmins"), vector(e, "precomputedboundsmaxs"))
        {
            let a = Vec3::from_array(swizzle_source_to_scene(bmin * INCH));
            let b = Vec3::from_array(swizzle_source_to_scene(bmax * INCH));
            Bounds { min: a.min(b).to_array(), max: a.max(b).to_array() }
        } else {
            let p = Vec3::from_array(position);
            let r = Vec3::splat(range + extra_pad);
            Bounds { min: (p - r).to_array(), max: (p + r).to_array() }
        };
        lights.push(Light { kind, position, direction, right, up, color, range, skirt, min_roughness, render_diffuse, render_specular, shadow_channel, bounds });
    }
    lights
}

/// The sun's channel in the baked shadow mask: its light_environment's `bakedshadowindex` (0 when unset). None when
/// there is no light_environment.
pub fn sun_shadow_index(entities: &[Entity]) -> Option<i32> {
    let sun = entities.iter().find(|e| e.get("classname").map(String::as_str) == Some("light_environment"))?;
    Some(sun.get("bakedshadowindex").and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Source's angles (pitch, yaw, roll, degrees) as a rotation: yaw about z, then pitch about y, then roll about x.
fn rotation(angles: Vec3) -> Mat4 {
    let [pitch, yaw, roll] = angles.to_array().map(f32::to_radians);
    Mat4::from_rotation_z(yaw) * Mat4::from_rotation_y(pitch) * Mat4::from_rotation_x(roll)
}

/// Source (Hammer units, z up) from the scene's frame (metres, y up): source = (z, x, y) / 0.0254.
fn source_from_scene() -> Mat4 {
    Mat4::from_cols_array(&[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]) * Mat4::from_scale(Vec3::splat(1.0 / INCH))
}

/// The light probe volumes (env_combined_light_probe_volume, env_light_probe_volume) that sample the atlas whose
/// probe grid is `atlas` probes (width, height, depth of one slab), by priority. Each is placed as Source 2 Viewer's
/// `SceneLightProbe.CalculateGpuProbeData` places it.
pub fn probe_volumes(entities: &[Entity], atlas: Vec3) -> Vec<ProbeVolume> {
    let mut volumes: Vec<(i32, f32, ProbeVolume)> = Vec::new();
    for e in entities {
        let class = e.get("classname").map(String::as_str);
        if !matches!(class, Some("env_combined_light_probe_volume" | "env_light_probe_volume")) || e.get("lightprobetexture").is_none_or(String::is_empty) {
            continue;
        }
        let (Some(min), Some(max)) = (vector(e, "box_mins"), vector(e, "box_maxs")) else { continue };
        let size = (max - min).max(Vec3::splat(1e-3));
        let origin = vector(e, "origin").unwrap_or(Vec3::ZERO);
        let angles = vector(e, "angles").unwrap_or(Vec3::ZERO);
        let probes = Vec3::new(number(e, "light_probe_size_x").unwrap_or(1.0), number(e, "light_probe_size_y").unwrap_or(1.0), number(e, "light_probe_size_z").unwrap_or(1.0)).max(Vec3::ONE);
        let offset = Vec3::new(number(e, "light_probe_atlas_x").unwrap_or(0.0), number(e, "light_probe_atlas_y").unwrap_or(0.0), number(e, "light_probe_atlas_z").unwrap_or(0.0));
        let fade = vector(e, "edge_fade_dists").unwrap_or(Vec3::ZERO);
        let priority = number(e, "indoor_outdoor_level").map_or(0, |p| p as i32);
        // world (Source) → the entity's frame → the box normalized to [0, 1]³
        let to_entity = (Mat4::from_translation(origin) * rotation(angles)).inverse();
        let to_box = Mat4::from_scale(size.recip()) * Mat4::from_translation(-min);
        let to_local = to_box * to_entity * source_from_scene();
        let depth = Vec3::new(1.0, 1.0, 1.0 / 6.0);
        let inverse = |d: f32| if d > 0.0 { 1.0 / d } else { f32::MAX };
        let edge = fade / size;
        // the box's corners in the scene's frame, for its bounds
        let to_scene = (to_entity * source_from_scene()).inverse();
        let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
        for k in 0..8 {
            let c = Vec3::new(if k & 1 == 0 { min.x } else { max.x }, if k & 2 == 0 { min.y } else { max.y }, if k & 4 == 0 { min.z } else { max.z });
            let s = to_scene.transform_point3(c);
            lo = lo.min(s);
            hi = hi.max(s);
        }
        let volume = ProbeVolume {
            to_local: to_local.to_cols_array(),
            atlas_scale: (probes / atlas).to_array(),
            atlas_offset: (offset / atlas).to_array(),
            border_min: (Vec3::splat(0.5) * depth / probes).to_array(),
            border_max: ((probes - 0.5) * depth / probes).to_array(),
            inverse_edge: [inverse(edge.x), inverse(edge.y), inverse(edge.z)],
            bounds_extend: (Vec3::splat(0.1) / size).to_array(),
            priority,
            bounds: Bounds { min: lo.to_array(), max: hi.to_array() },
        };
        volumes.push((priority, size.x * size.y * size.z, volume));
    }
    // a higher indoor_outdoor_level first, then a smaller volume
    volumes.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.total_cmp(&b.1)));
    volumes.into_iter().map(|(_, _, v)| v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LUMP: &str = "====1====\nclassname                      \"env_wind\"\nangles [ 0.0, 0.0, 0.0 ]\n====2====\nbakedshadowindex               \"2\"\nbrightness 1.9\nclassname                      \"light_environment\"\n====3====\nlightprobetexture              resource_name:\"maps/x/lightmaps/env_light_probe_volume_atlas.vtex\"\nedge_fade_dists                [ 32.0, 32.0, 0.0 ]\nindoor_outdoor_level           -1\nbox_maxs                       [ 100.0, 50.0, 40.0 ]\nbox_mins                       [ -100.0, -50.0, 0.0 ]\nclassname                      \"env_combined_light_probe_volume\"\norigin                         [ 1000.0, 0.0, 100.0 ]\nangles                         [ 0.0, 0.0, 0.0 ]\nlight_probe_size_x             20\nlight_probe_size_y             10\nlight_probe_size_z             4\nlight_probe_atlas_x            5\nlight_probe_atlas_y            0\nlight_probe_atlas_z            2\n";

    #[test]
    fn the_suns_shadow_channel_is_its_light_environments_baked_shadow_index() {
        assert_eq!(sun_shadow_index(&parse(LUMP)), Some(2));
        assert_eq!(sun_shadow_index(&parse("====1====\nclassname \"light_environment\"\n")), Some(0), "unset: the first baked light");
        assert_eq!(sun_shadow_index(&parse("====1====\nclassname \"env_sky\"\n")), None);
    }

    #[test]
    fn a_probe_volume_maps_its_box_onto_the_unit_cube_and_its_probes_into_the_atlas() {
        let entities = parse(LUMP);
        let volumes = probe_volumes(&entities, Vec3::new(100.0, 50.0, 10.0));
        assert_eq!(volumes.len(), 1);
        let v = &volumes[0];
        let to_local = Mat4::from_cols_array(&v.to_local);
        // the box's minimum corner, Source (900, -50, 100), is the scene's (-50, 100, 900) × 0.0254
        let corner = Vec3::new(-50.0, 100.0, 900.0) * INCH;
        assert!(to_local.transform_point3(corner).length() < 1e-4, "{}", to_local.transform_point3(corner));
        let far = Vec3::new(50.0, 140.0, 1100.0) * INCH;
        assert!((to_local.transform_point3(far) - Vec3::ONE).length() < 1e-4);
        assert_eq!(v.atlas_scale, [0.2, 0.2, 0.4]);
        assert_eq!(v.atlas_offset, [0.05, 0.0, 0.2]);
        assert!((v.border_min[2] - 0.5 / 6.0 / 4.0).abs() < 1e-6);
        assert_eq!(v.inverse_edge[2], f32::MAX, "no fade along z");
        assert_eq!(v.priority, -1);
        assert!((v.bounds.min[1] - 100.0 * INCH).abs() < 1e-4 && (v.bounds.max[2] - 1100.0 * INCH).abs() < 1e-3);
    }

    #[test]
    fn env_maps_sort_by_priority_volume_and_index_and_transform_into_entity_hammer_units() {
        let lump = "====1====\nclassname \"env_combined_light_probe_volume\"\ncubemaptexture resource_name:\"maps/x/cubemaps/env_cubemap_array.vtex\"\narray_index 2\nindoor_outdoor_level 0\norigin [ 100.0, 200.0, 50.0 ]\nangles [ 0.0, 0.0, 0.0 ]\nbox_mins [ -200.0, -200.0, -100.0 ]\nbox_maxs [ 200.0, 200.0, 100.0 ]\nedge_fade_dists [ 32.0, 32.0, 0.0 ]\n====2====\nclassname \"env_cubemap_box\"\ncubemaptexture resource_name:\"maps/x/cubemaps/env_cubemap_array.vtex\"\narray_index 1\nindoor_outdoor_level 1\norigin [ 0.0, 0.0, 0.0 ]\nangles [ 0.0, 0.0, 0.0 ]\nbox_mins [ -50.0, -50.0, -50.0 ]\nbox_maxs [ 50.0, 50.0, 50.0 ]\nboxproject_mins [ -40.0, -40.0, -40.0 ]\nboxproject_maxs [ 40.0, 40.0, 40.0 ]\nedge_fade_dists [ 16.0, 16.0, 16.0 ]\n====3====\nclassname \"env_cubemap\"\ncubemaptexture resource_name:\"maps/x/cubemaps/env_cubemap_array.vtex\"\narray_index 0\nindoor_outdoor_level 0\norigin [ 0.0, 0.0, 0.0 ]\ninfluenceradius 64.0\nedge_fade_dist 8.0\n";
        let ents = parse(lump);
        let tex = env_map_texture(&ents).unwrap();
        assert_eq!(tex, "maps/x/cubemaps/env_cubemap_array.vtex_c");
        let mut sh = vec![[0.0f32; 27]; 3];
        sh[1][0] = 1.0;
        sh[1][9] = 1.0;
        sh[1][18] = 1.0;
        let vols = env_map_volumes(&ents, &tex, &sh, 3);
        assert_eq!(vols.len(), 3);
        // Priority 1 first, then priority 0 smallest (sphere r=64 < box 400x400x200)
        assert_eq!(vols.iter().map(|v| (v.array_index, v.projection, v.priority)).collect::<Vec<_>>(), vec![(1, 1, 1), (0, 0, 0), (2, 1, 0)]);
        assert_eq!(vols[0].proj_mins, [-40.0; 3]);
        assert!((vols[0].box_mins[0] - (-50.1)).abs() < 1e-4);
        assert!(vols[0].normalization_sh.is_some());
        // World point matching entity 2 origin (Source 100, 200, 50 -> glTF 200, 50, 100 * INCH) maps to local (0,0,0)
        let p_scene = Vec3::new(200.0, 50.0, 100.0) * INCH;
        let local = Mat4::from_cols_array(&vols[2].to_local).transform_point3(p_scene);
        assert!(local.length() < 1e-4, "{local}");
        assert_eq!(vols[2].inv_edge[2], f32::MAX);
    }

    #[test]
    fn indoor_lights_filter_static_and_disabled_and_convert_units() {
        let lump = "====1====\nclassname \"light_omni2\"\ndirectlight 1\nbrightness 2.0\norigin [ 0, 0, 0 ]\n====2====\nclassname \"light_omni2\"\ndirectlight 2\nstartdisabled true\nbrightness 2.0\n====3====\nclassname \"light_omni2\"\ndirectlight 3\nbrightness 2.0\ncolor [ 255, 255, 255 ]\norigin [ 100.0, 200.0, 300.0 ]\nrange 400.0\ninner_angle 30.0\nouter_angle 60.0\nbakedshadowindex 2\n====4====\nclassname \"light_barn\"\ndirectlight 2\ncolormode 1\ncolortemperature 4000.0\nbrightness 1.0\nsize_params [ 32.0, 16.0, 0.05 ]\nsoft_x 0.3\nsoft_y 0.2\nshape 0.5\nprecomputedfieldsvalid true\nprecomputedboundsmins [ -100, -100, 0 ]\nprecomputedboundsmaxs [ 100, 100, 200 ]\n====5====\nclassname \"light_rect\"\ndirectlight 3\nbrightness 0.0\nsize_params [ 20.0, 10.0, 0.0 ]\nshape 1\nbakedshadowindex 3\n";
        let lights = indoor_lights(&parse(lump), 4);
        assert_eq!(lights.len(), 3, "static and disabled lights must be excluded");
        // Omni stationary
        assert_eq!(lights[0].shadow_channel, Some(2));
        assert!((lights[0].color[0] - 4.0).abs() < 1e-4, "EV 2 -> exp2(2) = 4");
        assert!((lights[0].range - 400.0 * INCH).abs() < 1e-4);
        assert!(matches!(lights[0].kind, LightKind::Omni { .. }));
        // Barn dynamic with Kelvin color + precomputed bounds
        assert_eq!(lights[1].shadow_channel, None);
        assert!(lights[1].color[0] > lights[1].color[2], "4000K is warm");
        assert!((lights[1].bounds.max[1] - 200.0 * INCH).abs() < 1e-4);
        assert!(matches!(lights[1].kind, LightKind::Barn { inv_near, .. } if (inv_near - 0.05 / INCH).abs() < 1e-3));
        // Rect stationary
        assert_eq!(lights[2].shadow_channel, Some(3));
        assert!(matches!(lights[2].kind, LightKind::Rect { shape: 1, .. }));
    }
}

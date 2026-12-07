//! The shared view-model pack (S67): the game's first-person arms, gloves, held items and the clips played on them,
//! from `pak01`. Each model is exported by Source 2 Viewer's CLI as a `.glb` with its skin (as [`crate::grenades`]
//! exports the grenades' world models), and each clip (`animation/anims/viewmodel/…`, a `.vnmclip_c`) is decompiled
//! by it to the DMX it was made from, whose channels are sampled here a frame at a time.
//!
//! Spaces: a glb is in metres with glTF's axes (x, y, z the game's y, z, x); the pack is in Hammer units with the
//! game's. A joint keeps its own axes, so with `C` the change of space and `S` the change of unit, a vertex is stored
//! as `C v` and a joint's inverse bind as `S · IBM · C⁻¹`. A clip's DMX is in the game's space and units already.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use glam::{Mat4, Quat, Vec3};
use nades_pack::viewmodel::{Clip, Item, Joint, Part, Skinned, VERSION, ViewModels};
use serde_json::Value;

use crate::dmx;
use crate::grenades::{base_color_within, floats, integers, local_matrix};

/// The arms every view model is posed on, with the gloves they come with.
pub const ARMS: &str = "weapons/models/shared/arms/weapon_arms.vmdl_c";

/// Each pair of gloves: the game's name for the item, and its model.
pub const GLOVES: [(&str, &str); 10] = [
    ("t_gloves", "glove_fingerless"),
    ("ct_gloves", "glove_hardknuckle"),
    ("studded_bloodhound_gloves", "glove_bloodhound"),
    ("studded_brokenfang_gloves", "glove_brokenfang"),
    ("studded_hydra_gloves", "glove_hydra"),
    ("sporty_gloves", "glove_sporty"),
    ("slick_gloves", "glove_slick"),
    ("leather_handwraps", "glove_handwrap"),
    ("motorcycle_gloves", "glove_motorcycle"),
    ("specialist_gloves", "glove_specialist"),
];

/// Each held item: the game's name for it, its model under `weapons/models/`, and its clips' folder under
/// `animation/anims/viewmodel/`.
pub const ITEMS: [(&str, &str, &str); 64] = [
    ("smokegrenade", "grenade/smokegrenade/weapon_smokegrenade", "grenade/grenade_smokegrenade"),
    ("flashbang", "grenade/flashbang/weapon_flashbang", "grenade/grenade_flashbang"),
    ("hegrenade", "grenade/hegrenade/weapon_hegrenade", "grenade/grenade_hegrenade"),
    ("molotov", "grenade/molotov/weapon_molotov", "grenade/grenade_molotov"),
    ("incgrenade", "grenade/incendiary/weapon_incendiarygrenade", "grenade/grenade_incendiary"),
    ("decoy", "grenade/decoy/weapon_decoy", "grenade/_default_grenade"),
    ("deagle", "deagle/weapon_pist_deagle", "pistol/pistol_deagle"),
    ("elite", "elite/weapon_pist_elite", "pistol/pistol_elite"),
    ("fiveseven", "fiveseven/weapon_pist_fiveseven", "pistol/pistol_fiveseven"),
    ("glock", "glock18/weapon_pist_glock18", "pistol/pistol_glock18"),
    ("hkp2000", "hkp2000/weapon_pist_hkp2000", "pistol/pistol_hkp2000"),
    ("usp_silencer", "usp_silencer/weapon_pist_usp_silencer", "pistol/pistol_hkp2000"),
    ("p250", "p250/weapon_pist_p250", "pistol/pistol_p250"),
    ("cz75a", "cz75a/weapon_pist_cz75a", "pistol/pistol_cz75a"),
    ("tec9", "tec9/weapon_pist_tec9", "pistol/pistol_tec9"),
    ("revolver", "revolver/weapon_pist_revolver", "pistol/pistol_revolver"),
    ("taser", "taser/weapon_pist_taser", "pistol/pistol_taser"),
    ("ak47", "ak47/weapon_rif_ak47", "rifle/rifle_ak"),
    ("aug", "aug/weapon_rif_aug", "rifle/rifle_aug"),
    ("awp", "awp/weapon_snip_awp", "rifle/rifle_awp"),
    ("bizon", "bizon/weapon_smg_bizon", "rifle/rifle_bizon"),
    ("famas", "famas/weapon_rif_famas", "rifle/rifle_famas"),
    ("g3sg1", "g3sg1/weapon_snip_g3sg1", "rifle/rifle_g3sg1"),
    ("galilar", "galilar/weapon_rif_galilar", "rifle/rifle_galilar"),
    ("m249", "m249/weapon_mach_m249", "rifle/rifle_m249"),
    ("m4a1", "m4a4/weapon_rif_m4a4", "rifle/rifle_m4a4"),
    ("m4a1_silencer", "m4a1_silencer/weapon_rif_m4a1_silencer", "rifle/rifle_m4a4"),
    ("mac10", "mac10/weapon_smg_mac10", "rifle/rifle_mac10"),
    ("mag7", "mag7/weapon_shot_mag7", "rifle/rifle_mag7"),
    ("mp5sd", "mp5sd/weapon_smg_mp5sd", "rifle/rifle_mp5sd"),
    ("mp7", "mp7/weapon_smg_mp7", "rifle/rifle_mp7"),
    ("mp9", "mp9/weapon_smg_mp9", "rifle/rifle_mp9"),
    ("negev", "negev/weapon_mach_negev", "rifle/rifle_negev"),
    ("nova", "nova/weapon_shot_nova", "rifle/rifle_nova"),
    ("p90", "p90/weapon_smg_p90", "rifle/rifle_p90"),
    ("sawedoff", "sawedoff/weapon_shot_sawedoff", "rifle/rifle_sawedoff"),
    ("scar20", "scar20/weapon_snip_scar20", "rifle/rifle_scar20"),
    ("sg556", "sg556/weapon_rif_sg556", "rifle/rifle_sg556"),
    ("ssg08", "ssg08/weapon_snip_ssg08", "rifle/rifle_ssg08"),
    ("ump45", "ump45/weapon_smg_ump45", "rifle/rifle_ump45"),
    ("xm1014", "xm1014/weapon_shot_xm1014", "rifle/rifle_xm1014"),
    ("c4", "c4/weapon_c4", "equipment/c4"),
    ("knife", "knife/knife_default_ct/weapon_knife_default_ct", "knife/_default_knife"),
    ("knife_t", "knife/knife_default_t/weapon_knife_default_t", "knife/knife_default_t"),
    ("bayonet", "knife/knife_bayonet/weapon_knife_bayonet", "knife/knife_bayonet"),
    ("knife_css", "knife/knife_css/weapon_knife_css", "knife/knife_css"),
    ("knife_flip", "knife/knife_flip/weapon_knife_flip", "knife/knife_flip"),
    ("knife_gut", "knife/knife_gut/weapon_knife_gut", "knife/knife_gut"),
    ("knife_karambit", "knife/knife_karambit/weapon_knife_karambit", "knife/knife_karambit"),
    ("knife_m9_bayonet", "knife/knife_m9/weapon_knife_m9", "knife/knife_m9"),
    ("knife_tactical", "knife/knife_tactical/weapon_knife_tactical", "knife/knife_tactical"),
    ("knife_falchion", "knife/knife_falchion/weapon_knife_falchion", "knife/knife_falchion"),
    ("knife_survival_bowie", "knife/knife_bowie/weapon_knife_bowie", "knife/knife_bowie"),
    ("knife_butterfly", "knife/knife_butterfly/weapon_knife_butterfly", "knife/knife_butterfly"),
    ("knife_push", "knife/knife_push/weapon_knife_push", "knife/knife_push"),
    ("knife_cord", "knife/knife_cord/weapon_knife_cord", "knife/knife_cord"),
    ("knife_canis", "knife/knife_canis/weapon_knife_canis", "knife/knife_canis"),
    ("knife_ursus", "knife/knife_ursus/weapon_knife_ursus", "knife/knife_ursus"),
    ("knife_gypsy_jackknife", "knife/knife_navaja/weapon_knife_navaja", "knife/knife_navaja"),
    ("knife_outdoor", "knife/knife_outdoor/weapon_knife_outdoor", "knife/knife_outdoor"),
    ("knife_stiletto", "knife/knife_stiletto/weapon_knife_stiletto", "knife/knife_stiletto"),
    ("knife_widowmaker", "knife/knife_talon/weapon_knife_talon", "knife/knife_talon"),
    ("knife_skeleton", "knife/knife_skeleton/weapon_knife_skeleton", "knife/knife_skeleton"),
    ("knife_kukri", "knife/knife_kukri/weapon_knife_kukri", "knife/knife_kukri"),
];

/// The clips kept: what the player view plays (S67). Inspections and attacks are left out.
const KEPT: [&str; 4] = ["draw", "idle", "pullpin", "throw"];

/// Texels a texture keeps a side: the hands fill a third of the frame.
pub const TEXELS: usize = 512;
const INCH: f32 = 0.0254;

fn cli_run(cli: &Path, pak: &Path, work: &Path, args: &[&str]) -> Result<()> {
    std::fs::create_dir_all(work)?;
    let output = Command::new(cli).arg("-i").arg(pak).args(args).current_dir(work).output().with_context(|| format!("running {}", cli.display()))?;
    ensure!(output.status.success(), "{} exited {}: {}", cli.display(), output.status, String::from_utf8_lossy(&output.stderr).trim());
    Ok(())
}

fn export(cli: &Path, pak: &Path, work: &Path, entry: &str) -> Result<Skinned> {
    let glb = work.join("model.glb");
    cli_run(cli, pak, work, &["-f", entry, "-d", "--gltf_export_format", "glb", "--gltf_export_materials", "--gltf_textures_adapt", "-o", &glb.to_string_lossy()])?;
    let bytes = std::fs::read(&glb).with_context(|| format!("{entry} exported nothing"))?;
    let lacked = lacked_archives(&bytes, work, pak);
    ensure!(lacked.is_empty(), "{entry}'s textures are in {}, which the game folder lacks or holds damaged", lacked.into_iter().collect::<Vec<_>>().join(", "));
    let model = read(&bytes, work)?;
    ensure!(!model.parts.is_empty(), "{entry} exported no skinned mesh");
    Ok(model)
}

/// The `pak01` archives behind the textures the export named and did not write: those the game folder lacks, and
/// those it holds whose bytes for the texture read wrong (holes from a download cut short). The CLI passes over
/// such a texture without a word, and the part would be drawn grey. The image's file name is the texture entry's
/// (`<name>.png` from `…/<name>.vtex_c`), which the index places in an archive; a texture that reads right and
/// still was not written is the CLI's own doing, and stays grey.
fn lacked_archives(glb: &[u8], images: &Path, pak: &Path) -> std::collections::BTreeSet<String> {
    let json = glb.get(12..16).map(|h| u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize).and_then(|n| glb.get(20..20 + n));
    let Some(doc) = json.and_then(|j| serde_json::from_slice::<Value>(j).ok()) else { return Default::default() };
    let unwritten: Vec<String> = doc["images"].as_array().into_iter().flatten().filter_map(|i| i["uri"].as_str()).filter(|uri| !images.join(uri).is_file()).filter_map(|uri| Some(format!("/{}.vtex_c", uri.strip_suffix(".png")?))).collect();
    if unwritten.is_empty() {
        return Default::default();
    }
    let Ok(index) = nades_source2::vpk::Vpk::open(pak) else { return Default::default() };
    index
        .entries()
        .iter()
        .filter(|e| e.archive != nades_source2::vpk::IN_DIRECTORY && unwritten.iter().any(|u| e.path.ends_with(u.as_str())))
        .filter(|e| !index.archive_path(e.archive).is_file() || index.read_checked(&e.path).is_err())
        .filter_map(|e| Some(index.archive_path(e.archive).file_name()?.to_string_lossy().into_owned()))
        .collect()
}

/// The view models being made, a piece at a time: a piece that exported is kept, so that a round after more of the
/// game's archives are fetched ([`crate::setup::viewmodel`]) exports only what failed before.
pub struct Builder<'a> {
    pub cli: &'a Path,
    pub pak: &'a Path,
    dir: std::path::PathBuf,
    /// The items wanted, of [`ITEMS`].
    wanted: &'a [(&'a str, &'a str, &'a str)],
    arms: Option<Skinned>,
    gloves: Vec<Option<Skinned>>,
    items: Vec<Option<Item>>,
}

impl<'a> Builder<'a> {
    pub fn new(cli: &'a Path, pak: &'a Path, dir: &Path, wanted: &'a [(&'a str, &'a str, &'a str)]) -> Self {
        Self { cli, pak, dir: dir.join(format!("nades-viewmodel-{}", std::process::id())), wanted, arms: None, gloves: vec![None; GLOVES.len()], items: vec![None; wanted.len()] }
    }

    /// Exports every piece not made yet (in parallel across gloves and items); returns what could not be made.
    pub fn round(&mut self) -> Vec<(String, String)> {
        use rayon::prelude::*;
        let mut failed = Vec::new();
        let (cli, pak, dir) = (self.cli, self.pak, &self.dir);
        if self.arms.is_none() {
            match export(cli, pak, &dir.join("arms"), ARMS) {
                Ok(m) => self.arms = Some(m),
                Err(e) => failed.push(("arms".to_string(), format!("{e:#}"))),
            }
        }
        let pending_gloves: Vec<(usize, &str, &str)> = GLOVES.iter().enumerate().filter(|(k, _)| self.gloves[*k].is_none()).map(|(k, &(n, m))| (k, n, m)).collect();
        let glove_results: Vec<(usize, &str, Result<Skinned>)> = pending_gloves
            .into_par_iter()
            .map(|(k, name, model)| (k, name, export(cli, pak, &dir.join(model), &format!("agents/models/shared/arms/{model}/{model}.vmdl_c"))))
            .collect();
        for (k, name, res) in glove_results {
            match res {
                Ok(m) => self.gloves[k] = Some(m),
                Err(e) => failed.push((name.to_string(), format!("{e:#}"))),
            }
        }
        let pending_items: Vec<(usize, &str, &str, &str)> = self.wanted.iter().enumerate().filter(|(k, _)| self.items[*k].is_none()).map(|(k, &(n, m, f))| (k, n, m, f)).collect();
        let item_results: Vec<(usize, &str, Result<Item>)> = pending_items
            .into_par_iter()
            .map(|(k, name, model, folder)| {
                let made = export(cli, pak, &dir.join(name), &format!("weapons/models/{model}.vmdl_c"))
                    .and_then(|model| Ok(Item { name: name.into(), model, clips: clips(cli, pak, &dir.join(format!("{name}-clips")), folder)? }));
                (k, name, made)
            })
            .collect();
        for (k, name, res) in item_results {
            match res {
                Ok(item) => self.items[k] = Some(item),
                Err(e) => failed.push((name.to_string(), format!("{e:#}"))),
            }
        }
        failed
    }

    /// What was made: the arms are needed; gloves and items that never exported are left out.
    pub fn finish(mut self) -> Result<ViewModels> {
        let gloves = GLOVES.iter().zip(std::mem::take(&mut self.gloves)).filter_map(|((name, _), m)| Some((name.to_string(), m?))).collect();
        Ok(ViewModels { version: VERSION, arms: self.arms.take().context("the first-person arms did not export")?, gloves, items: std::mem::take(&mut self.items).into_iter().flatten().collect() })
    }
}

impl Drop for Builder<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Everything `cli` can export from `pak`, in scratch folders under `dir`; a pair of gloves or an item it cannot is
/// left out, said on stderr.
pub fn build(cli: &Path, pak: &Path, dir: &Path) -> Result<ViewModels> {
    let mut builder = Builder::new(cli, pak, dir, &ITEMS);
    for (name, why) in builder.round() {
        eprintln!("viewmodel: {name}: {why} ({})", if name == "arms" { "nothing can be drawn without them" } else { "left out: the hands are empty or wear the arms' own gloves" });
    }
    builder.finish()
}

/// The `pak01` entries the view models are made from, as far as their names say: the models, each item's clips and
/// the skeletons. Their textures are named by the models' materials, which only an export finds.
pub fn entries(pak: &nades_source2::vpk::Vpk, wanted: &[(&str, &str, &str)]) -> Vec<String> {
    let mut exact: Vec<String> = vec![ARMS.to_string()];
    exact.extend(GLOVES.iter().map(|(_, model)| format!("agents/models/shared/arms/{model}/{model}.vmdl_c")));
    exact.extend(wanted.iter().map(|(_, model, _)| format!("weapons/models/{model}.vmdl_c")));
    let mut under: Vec<String> = vec!["animation/skeletons/".to_string()];
    under.extend(wanted.iter().map(|(_, _, folder)| format!("animation/anims/viewmodel/{folder}/")));
    pak.entries().iter().map(|e| &e.path).filter(|p| exact.iter().any(|x| x == *p) || under.iter().any(|u| p.starts_with(u.as_str()))).cloned().collect()
}

/// Writes the pack, whole or not at all (a `.partial` beside it, then renamed), and returns its size.
pub fn write(out: &Path, models: &ViewModels, game: &Path) -> Result<u64> {
    models.validate().map_err(anyhow::Error::msg)?;
    let bytes = models.to_bytes();
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let source = nades_pack::Source { map: "viewmodel".into(), game_build: crate::game_build(game), export_hash: format!("{:016x}", crate::fnv1a(&bytes)) };
    nades_pack::write(out, source, &[(nades_pack::SectionKind::ViewModels, &bytes)]).with_context(|| format!("writing {}", out.display()))?;
    Ok(std::fs::metadata(out)?.len())
}

/// One line a piece of what a pack holds.
pub fn describe(models: &ViewModels) -> Vec<String> {
    let size = |m: &Skinned| format!("{} parts, {} vertices, {} joints", m.parts.len(), m.parts.iter().map(|p| p.positions.len()).sum::<usize>(), m.joints.len());
    let mut lines = vec![format!("arms: {}", size(&models.arms)), format!("gloves: {}", models.gloves.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "))];
    lines.extend(models.items.iter().map(|item| format!("{}: {}; clips {}", item.name, size(&item.model), item.clips.iter().map(|c| format!("{} {:.2} s", c.name, c.seconds())).collect::<Vec<_>>().join(", "))));
    lines
}

/// A skinned model from a `.glb` whose images are files in `images`: the meshes named `….viewmodel` where the model
/// has them (a pair of gloves has its world model beside), else every skinned mesh.
pub fn read(glb: &[u8], images: &Path) -> Result<Skinned> {
    ensure!(glb.len() > 20 && &glb[0..4] == b"glTF", "not a glb");
    let json_length = u32::from_le_bytes(glb[12..16].try_into()?) as usize;
    let doc: Value = serde_json::from_slice(&glb[20..20 + json_length])?;
    let binary = glb.get(20 + json_length + 8..).unwrap_or_default();
    let nodes = doc["nodes"].as_array().cloned().unwrap_or_default();
    let mut above = vec![None; nodes.len()];
    for (n, node) in nodes.iter().enumerate() {
        for child in node["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            above[child as usize] = Some(n);
        }
    }
    let mesh_name = |node: &Value| node["mesh"].as_u64().and_then(|m| doc["meshes"][m as usize]["name"].as_str()).unwrap_or_default().to_string();
    let skinned: Vec<&Value> = nodes.iter().filter(|n| n["mesh"].is_u64() && n["skin"].is_u64()).collect();
    let first_person = skinned.iter().any(|n| mesh_name(n).ends_with(".viewmodel"));
    // glTF's metres and axes into Hammer units: x = z, y = x, z = y
    let turn = Mat4::from_cols_array(&[0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0]).transpose();
    let (to_source, to_units) = (turn * Mat4::from_scale(Vec3::splat(1.0 / INCH)), Mat4::from_scale(Vec3::splat(1.0 / INCH)));
    let mut joints: Vec<Joint> = Vec::new();
    let mut joint_nodes: Vec<usize> = Vec::new();
    let mut parts = Vec::new();
    for node in skinned.into_iter().filter(|n| !first_person || mesh_name(n).ends_with(".viewmodel")) {
        let skin = &doc["skins"][node["skin"].as_u64().unwrap_or(0) as usize];
        let skin_nodes: Vec<usize> = skin["joints"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(|j| j as usize).collect();
        let inverse = floats(&doc, binary, skin["inverseBindMatrices"].as_u64().context("a skin without its inverse bind matrices")? as usize, 16)?;
        // this skin's joints by their place in the model's
        let mut place = Vec::with_capacity(skin_nodes.len());
        for (k, &n) in skin_nodes.iter().enumerate() {
            let name = nodes[n]["name"].as_str().unwrap_or_default();
            place.push(match joints.iter().position(|j| j.name == name) {
                Some(at) => at as u16,
                None => {
                    let ibm = Mat4::from_cols_slice(&inverse[k * 16..k * 16 + 16]);
                    joints.push(Joint { name: name.into(), parent: None, inverse_bind: (to_units * ibm * to_source.inverse()).to_cols_array() });
                    joint_nodes.push(n);
                    joints.len() as u16 - 1
                }
            });
        }
        for primitive in doc["meshes"][node["mesh"].as_u64().unwrap_or(0) as usize]["primitives"].as_array().into_iter().flatten() {
            if primitive["mode"].as_u64().is_some_and(|mode| mode != 4) {
                continue;
            }
            let attributes = &primitive["attributes"];
            let vectors = |key: &str, n: usize| -> Result<Option<Vec<f32>>> { attributes[key].as_u64().map(|a| floats(&doc, binary, a as usize, n)).transpose() };
            let positions: Vec<[f32; 3]> = vectors("POSITION", 3)?.context("a primitive without positions")?.chunks_exact(3).map(|p| to_source.transform_point3(Vec3::new(p[0], p[1], p[2])).to_array()).collect();
            let count = positions.len();
            let normals = vectors("NORMAL", 3)?.map_or_else(|| vec![[0.0, 0.0, 1.0]; count], |v| v.chunks_exact(3).map(|v| turn.transform_vector3(Vec3::new(v[0], v[1], v[2])).normalize_or_zero().to_array()).collect());
            let uvs = vectors("TEXCOORD_0", 2)?.map_or_else(|| vec![[0.0; 2]; count], |v| v.chunks_exact(2).map(|v| [v[0], v[1]]).collect());
            let (Some(bones), Some(weights)) = (vectors("JOINTS_0", 4)?, vectors("WEIGHTS_0", 4)?) else { continue };
            let bones: Vec<[u16; 4]> = bones.chunks_exact(4).map(|b| [0, 1, 2, 3].map(|c| place.get(b[c] as usize).copied().unwrap_or(0))).collect();
            let weights: Vec<[f32; 4]> = weights
                .chunks_exact(4)
                .map(|w| {
                    let sum: f32 = w.iter().sum();
                    if sum > 1e-6 { [w[0] / sum, w[1] / sum, w[2] / sum, w[3] / sum] } else { [1.0, 0.0, 0.0, 0.0] }
                })
                .collect();
            let indices = match primitive["indices"].as_u64() {
                Some(a) => integers(&doc, binary, a as usize)?,
                None => (0..count as u32).collect(),
            };
            // a texture the CLI did not write leaves the part a plain grey, not the hands empty
            let (width, height, rgba) = base_color_within(&doc, primitive["material"].as_u64(), binary, images, TEXELS).unwrap_or_else(|e| {
                eprintln!("viewmodel: {e:#} (the part is drawn grey)");
                (1, 1, vec![150, 150, 150, 255])
            });
            parts.push(Part { positions, normals, uvs, bones, weights, indices, width, height, rgba });
        }
    }
    // each joint's parent: the nearest node above it that is a joint; then parents before their children
    let parent_of = |k: usize| std::iter::successors(above[joint_nodes[k]], |&n| above[n]).find_map(|n| joint_nodes.iter().position(|&j| j == n));
    let parents: Vec<Option<usize>> = (0..joints.len()).map(parent_of).collect();
    let depth = |mut k: usize| {
        let mut d = 0;
        while let Some(p) = parents[k] {
            (k, d) = (p, d + 1);
        }
        d
    };
    let mut order: Vec<usize> = (0..joints.len()).collect();
    order.sort_by_key(|&k| depth(k));
    let mut moved = vec![0u16; joints.len()];
    for (new, &old) in order.iter().enumerate() {
        moved[old] = new as u16;
    }
    let joints = order.iter().map(|&old| Joint { parent: parents[old].map(|p| moved[p]), ..joints[old].clone() }).collect();
    for part in &mut parts {
        for b in part.bones.iter_mut().flatten() {
            *b = moved[*b as usize];
        }
    }
    // a model's nodes may sit under a transform; a skinned mesh ignores it, as glTF says
    let _ = local_matrix;
    Ok(Skinned { joints, parts })
}

/// The clips in `folder` (under `animation/anims/viewmodel/`) that [`KEPT`] names, each named by its file.
fn clips(cli: &Path, pak: &Path, work: &Path, folder: &str) -> Result<Vec<Clip>> {
    let source = format!("animation/anims/viewmodel/{folder}/");
    cli_run(cli, pak, work, &["-f", &source, "-d", "-o", &work.to_string_lossy()])?;
    let mut out = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(work.join(&source)).with_context(|| format!("{source} decompiled nothing"))?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "vnmclip")).collect();
    files.sort();
    for file in files {
        let name = file.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        if !KEPT.iter().any(|k| name.contains(k)) || name.contains("lookat") || name.contains("inspect") {
            continue;
        }
        // the document names the DMX it was compiled from, which the CLI writes beside
        let text = std::fs::read_to_string(&file)?;
        let dmx_path = text.lines().find_map(|l| l.trim().strip_prefix("m_sourceFilename = \"")?.strip_suffix('"')).with_context(|| format!("{name}: no source file named"))?;
        let bytes = std::fs::read(work.join(dmx_path)).with_context(|| format!("{name}: {dmx_path} was not decompiled"))?;
        out.push(clip(&name, &dmx::parse(&bytes).with_context(|| name.clone())?).with_context(|| name.clone())?);
    }
    ensure!(!out.is_empty(), "{source} holds no clip");
    Ok(out)
}

/// A value of a log at `t`: between its keys, on the line between them.
fn sample<const N: usize>(times: &[f32], values: &[[f32; N]], t: f32) -> Option<[f32; N]> {
    let last = times.len().min(values.len()).checked_sub(1)?;
    let after = times[..=last].partition_point(|&k| k <= t);
    if after == 0 {
        return Some(values[0]);
    }
    if after > last {
        return Some(values[last]);
    }
    let (a, b) = (after - 1, after);
    let f = ((t - times[a]) / (times[b] - times[a]).max(1e-6)).clamp(0.0, 1.0);
    if N == 4 {
        let q = |v: &[f32; N]| Quat::from_xyzw(v[0], v[1], v[2], v[3]);
        let mixed = q(&values[a]).slerp(q(&values[b]), f);
        let mut out = [0.0; N];
        out.copy_from_slice(&mixed.to_array());
        return Some(out);
    }
    let mut out = values[a];
    for (o, v) in out.iter_mut().zip(values[b]) {
        *o += (v - *o) * f;
    }
    Some(out)
}

/// A clip from its DMX: the model's joints in the file's order, and each one's channels sampled a frame at a time.
pub fn clip(name: &str, elements: &[dmx::Element]) -> Result<Clip> {
    let root = elements.first().context("an empty DMX")?;
    let model = &elements[root.element("skeleton").context("no skeleton")?];
    let list = model.elements("jointList");
    ensure!(!list.is_empty() && list.len() < 4096, "{} joints", list.len());
    let mut parents = vec![None; list.len()];
    for (k, &joint) in list.iter().enumerate() {
        for child in elements[joint].elements("children") {
            if let Some(c) = list.iter().position(|&j| j == child) {
                ensure!(c > k, "a joint before its parent");
                parents[c] = Some(k as u16);
            }
        }
    }
    let animation = &elements[*elements[root.element("animationList").context("no animation")?].elements("animations").first().context("no animation")?];
    let fps = animation.float("frameRate").filter(|f| *f > 1.0).unwrap_or(30.0);
    let duration = animation.element("timeFrame").and_then(|t| elements[t].float("duration")).unwrap_or(0.0);
    let frames = (duration * fps).round() as usize + 1;
    // each joint's transform element, rest pose, and pre-converted position/orientation logs (hoisted out of the
    // per-frame loop to avoid allocating ~10,000+ temporary Vecs per clip)
    let transforms: Vec<Option<usize>> = list.iter().map(|&j| elements[j].element("transform")).collect();
    let mut pos_logs: HashMap<usize, (Vec<f32>, Vec<[f32; 3]>)> = HashMap::new();
    let mut rot_logs: HashMap<usize, (Vec<f32>, Vec<[f32; 4]>)> = HashMap::new();
    for channel in animation.elements("channels") {
        let c = &elements[channel];
        let (Some(to), Some(log)) = (c.element("toElement"), c.element("log")) else { continue };
        let Some(&layer) = elements[log].elements("layers").first() else { continue };
        let times: Vec<f32> = elements[layer].array("times").iter().filter_map(|v| if let dmx::Value::Time(t) = v { Some(*t) } else { None }).collect();
        let raw_values = elements[layer].array("values");
        if c.text("toAttribute") == Some("orientation") {
            let values: Vec<[f32; 4]> = raw_values.iter().filter_map(|v| if let dmx::Value::Quaternion(q) = v { Some(*q) } else { None }).collect();
            rot_logs.insert(to, (times, values));
        } else {
            let values: Vec<[f32; 3]> = raw_values.iter().filter_map(|v| if let dmx::Value::Vector3(p) = v { Some(*p) } else { None }).collect();
            pos_logs.insert(to, (times, values));
        }
    }
    let rest_poses: Vec<([f32; 3], [f32; 4])> = transforms
        .iter()
        .map(|transform| {
            let rest = transform.map(|t| &elements[t]);
            let position = match rest.and_then(|r| r.attributes.get("position")) {
                Some(dmx::Value::Vector3(p)) => *p,
                _ => [0.0; 3],
            };
            let rotation = match rest.and_then(|r| r.attributes.get("orientation")) {
                Some(dmx::Value::Quaternion(q)) => *q,
                _ => [0.0, 0.0, 0.0, 1.0],
            };
            (position, rotation)
        })
        .collect();
    let mut locals = Vec::with_capacity(frames * list.len());
    for frame in 0..frames {
        let t = frame as f32 / fps;
        for (idx, transform) in transforms.iter().enumerate() {
            let (mut position, mut rotation) = rest_poses[idx];
            if let Some((times, values)) = transform.and_then(|id| pos_logs.get(&id)) {
                position = sample(times, values, t).unwrap_or(position);
            }
            if let Some((times, values)) = transform.and_then(|id| rot_logs.get(&id)) {
                rotation = sample(times, values, t).unwrap_or(rotation);
            }
            locals.push([position[0], position[1], position[2], rotation[0], rotation[1], rotation[2], rotation[3]]);
        }
    }
    Ok(Clip { name: name.into(), fps, bones: list.iter().map(|&j| elements[j].name.clone()).collect(), parents, locals })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_is_read_between_its_keys_and_held_past_its_ends() {
        let (times, values) = ([0.0, 1.0, 3.0], [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 4.0, 0.0]]);
        assert_eq!(sample(&times, &values, -1.0), Some([0.0, 0.0, 0.0]));
        assert_eq!(sample(&times, &values, 0.5), Some([1.0, 0.0, 0.0]));
        assert_eq!(sample(&times, &values, 2.0), Some([2.0, 2.0, 0.0]));
        assert_eq!(sample(&times, &values, 9.0), Some([2.0, 4.0, 0.0]));
        assert_eq!(sample::<3>(&[], &[], 0.0), None);
    }

    #[test]
    #[ignore = "needs the game's files and Source 2 Viewer's CLI (nades-config)"]
    fn the_view_models_export_from_the_game() {
        let game = nades_config::asset(nades_config::Asset::Game, None).unwrap().unwrap().path;
        let cli = nades_config::asset(nades_config::Asset::S2v, None).unwrap().unwrap().path;
        let models = build(&cli, &game.join("game/csgo/pak01_dir.vpk"), &std::env::temp_dir()).unwrap();
        models.validate().unwrap();
        assert!(models.arms.joints.iter().any(|j| j.name == "wpn") && models.gloves.len() == GLOVES.len() && models.items.len() == ITEMS.len());
        // everything comes up and is held; a grenade's pin is pulled and it is thrown
        for (k, item) in models.items.iter().enumerate() {
            let wanted: &[&str] = if k < 6 { &["draw", "idle", "pullpin", "throw_overhand", "throw_underhand"] } else { &["draw", "idle"] };
            for wanted in wanted {
                assert!(item.clips.iter().any(|c| c.name.contains(wanted) && c.frames() > 0), "{}: no {wanted}", item.name);
            }
        }
    }
}

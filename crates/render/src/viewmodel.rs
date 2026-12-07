//! What a player holds, as the game draws it from their eye (S67): the first-person arms, their gloves and the item
//! in the hands, posed by the game's own clips. Everything here is on the CPU: a clip's bones at a moment, each
//! model's joints from them, and the models' vertices bound to those joints, in the view model's space (the eye at the
//! origin, x ahead, y left, z up, Hammer units). [`crate::throw::ThrowLayer`] draws the result over the map.

use std::collections::HashMap;

use glam::{Mat4, Quat, Vec3};
use nades_pack::viewmodel::{Clip, Item, Skinned, ViewModels};

/// A clip at a moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Playing {
    /// How the clip's name begins: `draw`, `idle`, `pullpin`, `throwcharge_high`, `throw_overhand`, …
    pub clip: String,
    pub seconds: f32,
    /// Round again past its end; else held on its last frame.
    pub looped: bool,
}

/// What is in a player's hands at a moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    /// The gloves by the game's name for them; the arms' own without, or where the pack has none of that name.
    pub gloves: Option<String>,
    /// The item by the game's name for it.
    pub item: String,
    /// Whether the item is still in the hand (a thrown grenade is not).
    pub shown: bool,
    pub now: Playing,
    /// The clip being left, and how far into `now` the hands are (0 to 1).
    pub before: Option<(Playing, f32)>,
    /// `viewmodel_fov`, degrees across a 4:3 frame.
    pub fov: f32,
    /// `viewmodel_offset_x`, `_y`, `_z`: right, ahead, up.
    pub offset: [f32; 3],
}

/// One posed model's joint matrices (ready for GPU skinning) and its parts.
pub struct Posed<'a> {
    /// Which model (0 the arms, then the gloves, then the items).
    pub model_key: u32,
    pub parts: &'a [nades_pack::viewmodel::Part],
    pub joints: Vec<Mat4>,
}

/// One part of a model bound to this moment's pose (CPU-skinned; kept for unit tests).
pub struct Bound<'a> {
    /// Which model (0 the arms, then the gloves, then the items) and which of its parts.
    pub key: (u32, u32),
    pub part: &'a nades_pack::viewmodel::Part,
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
}

fn find<'a>(item: &'a Item, playing: &Playing) -> Option<&'a Clip> {
    // a grenade's clips begin with what they are (`draw_smoke`); a gun's may end with it
    let named = |begins: bool| item.clips.iter().find(|c| c.frames() > 0 && if begins { c.name.starts_with(&playing.clip) } else { c.name.contains(&playing.clip) });
    named(true).or_else(|| named(false))
}

/// Each of a clip's bones under its parent at a moment.
fn locals(clip: &Clip, playing: &Playing) -> Vec<(Vec3, Quat)> {
    let (bones, last) = (clip.bones.len(), clip.frames() - 1);
    let frame = (playing.seconds.max(0.0) * clip.fps).min(if playing.looped { f32::MAX } else { last as f32 });
    let frame = if playing.looped && last > 0 { frame % last as f32 } else { frame.min(last as f32) };
    let (a, f) = ((frame.floor() as usize).min(last), frame.fract());
    let b = (a + 1).min(last);
    let read = |row: &[f32; 7]| (Vec3::new(row[0], row[1], row[2]), Quat::from_xyzw(row[3], row[4], row[5], row[6]).normalize());
    (0..bones)
        .map(|k| {
            let ((p0, q0), (p1, q1)) = (read(&clip.locals[a * bones + k]), read(&clip.locals[b * bones + k]));
            (p0.lerp(p1, f), q0.slerp(q1, f))
        })
        .collect()
}

/// Each of a clip's bones in the view model's space: a bone without a parent other than the first hangs from the
/// arms' `wpn`, as the game attaches an item's skeleton.
fn worlds(clip: &Clip, locals: &[(Vec3, Quat)]) -> Vec<Mat4> {
    let wpn = clip.bones.iter().position(|b| b == "wpn");
    let mut out: Vec<Mat4> = Vec::with_capacity(locals.len());
    for (k, (p, q)) in locals.iter().enumerate() {
        let local = Mat4::from_rotation_translation(*q, *p);
        let parent = clip.parents[k].map(usize::from).or(wpn.filter(|&w| k > w));
        out.push(parent.map_or(local, |p| out[p] * local));
    }
    out
}

/// Each joint's matrix from the bind pose to this moment's: a joint the clip moves is where the clip has it; one it
/// does not keeps its place under the joint above it; one with nothing above it stays where it was bound.
fn skin(model: &Skinned, bone_map: &HashMap<&str, usize>, bones: &[Mat4]) -> Vec<Mat4> {
    let mut world: Vec<Mat4> = Vec::with_capacity(model.joints.len());
    for joint in &model.joints {
        let moved = bone_map.get(joint.name.as_str()).map(|&b| bones[b]);
        world.push(moved.unwrap_or_else(|| {
            let bind = Mat4::from_cols_array(&joint.inverse_bind).inverse();
            match joint.parent {
                Some(p) => world[p as usize] * Mat4::from_cols_array(&model.joints[p as usize].inverse_bind) * bind,
                None => bind,
            }
        }));
    }
    world.iter().zip(&model.joints).map(|(w, j)| *w * Mat4::from_cols_array(&j.inverse_bind)).collect()
}

/// Computes each posed model's joint matrix palette (arms/gloves and optionally the held item) without CPU vertex
/// skinning; the GPU skins static bind-pose vertex buffers directly from these matrices.
pub fn pose_matrices<'a>(models: &'a ViewModels, pose: &Pose) -> Vec<Posed<'a>> {
    let Some((i, item)) = models.items.iter().enumerate().find(|(_, item)| item.name == pose.item) else { return Vec::new() };
    let Some(clip) = find(item, &pose.now) else { return Vec::new() };
    let mut at = locals(clip, &pose.now);
    if let Some((before, mix)) = &pose.before
        && let Some(from) = find(item, before).filter(|c| c.bones.len() == clip.bones.len())
    {
        for (now, was) in at.iter_mut().zip(locals(from, before)) {
            *now = (was.0.lerp(now.0, mix.clamp(0.0, 1.0)), was.1.slerp(now.1, mix.clamp(0.0, 1.0)));
        }
    }
    let bones = worlds(clip, &at);
    let bone_map: HashMap<&str, usize> = clip.bones.iter().enumerate().map(|(idx, b)| (b.as_str(), idx)).collect();
    let gloves = pose.gloves.as_ref().and_then(|name| models.gloves.iter().position(|(n, _)| n == name));
    let (arms_key, arms) = match gloves {
        Some(g) => (1 + g as u32, &models.gloves[g].1),
        None => (0, &models.arms),
    };
    // the offsets move the whole view model: right, ahead, up
    let moved = Mat4::from_translation(Vec3::new(pose.offset[1], -pose.offset[0], pose.offset[2]));
    let mut out = Vec::with_capacity(2);
    for (model_key, model) in [(arms_key, arms)].into_iter().chain(pose.shown.then_some((1 + models.gloves.len() as u32 + i as u32, &item.model))) {
        let joints: Vec<Mat4> = skin(model, &bone_map, &bones).into_iter().map(|m| moved * m).collect();
        out.push(Posed { model_key, parts: &model.parts, joints });
    }
    out
}

/// The models a pose draws, bound to it; nothing where the pack has no such item or clip.
pub fn bind<'a>(models: &'a ViewModels, pose: &Pose) -> Vec<Bound<'a>> {
    let mut out = Vec::new();
    for posed in pose_matrices(models, pose) {
        for (p, part) in posed.parts.iter().enumerate() {
            let mut positions = Vec::with_capacity(part.positions.len());
            let mut normals = Vec::with_capacity(part.positions.len());
            for v in 0..part.positions.len() {
                let (b, w) = (part.bones[v], part.weights[v]);
                let m = posed.joints[b[0] as usize] * w[0] + posed.joints[b[1] as usize] * w[1] + posed.joints[b[2] as usize] * w[2] + posed.joints[b[3] as usize] * w[3];
                positions.push(m.transform_point3(Vec3::from_array(part.positions[v])));
                normals.push(m.transform_vector3(Vec3::from_array(part.normals[v])).normalize_or_zero());
            }
            out.push(Bound { key: (posed.model_key, p as u32), part, positions, normals });
        }
    }
    out
}

/// How much wider the view model is drawn than the map: the map's vertical field of view against the view model's
/// (`fov` degrees across a 4:3 frame).
pub fn widening(map_fov_y: f32, fov: f32) -> f32 {
    (map_fov_y / 2.0).tan() / ((fov.to_radians() / 2.0).tan() * 0.75)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nades_pack::viewmodel::{Joint, Part, VERSION};

    fn models() -> ViewModels {
        let identity = Mat4::IDENTITY.to_cols_array();
        let joint = |name: &str, parent| Joint { name: name.into(), parent, inverse_bind: identity };
        let part = Part { positions: vec![[1.0, 0.0, 0.0]], normals: vec![[0.0, 0.0, 1.0]], uvs: vec![[0.0; 2]], bones: vec![[0, 0, 0, 0]], weights: vec![[1.0, 0.0, 0.0, 0.0]], indices: vec![0, 0, 0], width: 1, height: 1, rgba: vec![255; 4] };
        let arms = Skinned { joints: vec![joint("hand_R", None), joint("twist", Some(0))], parts: vec![Part { bones: vec![[1, 0, 0, 0]], ..part.clone() }] };
        let still = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        // two frames a second apart: the hand goes 10 ahead, the item sits 2 above the wpn bone 5 ahead
        let rows = vec![still, [5.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0], still, [0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0], still, [5.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [10.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0]];
        let clip = Clip { name: "idle_test".into(), fps: 1.0, bones: vec!["root_motion".into(), "wpn".into(), "hand_R".into(), "weapon".into()], parents: vec![None, Some(0), Some(0), None], locals: rows };
        let item = Item { name: "smokegrenade".into(), model: Skinned { joints: vec![joint("weapon", None)], parts: vec![part] }, clips: vec![clip] };
        ViewModels { version: VERSION, arms, gloves: Vec::new(), items: vec![item] }
    }

    #[test]
    fn a_pose_moves_the_arms_with_their_bones_and_hangs_the_item_from_the_weapon_bone() {
        let models = models();
        let pose = |seconds, shown| Pose { gloves: None, item: "smokegrenade".into(), shown, now: Playing { clip: "idle".into(), seconds, looped: false }, before: None, fov: 68.0, offset: [0.0; 3] };
        let bound = bind(&models, &pose(0.5, true));
        // the arm's vertex follows a joint the clip does not move, under the hand, which is halfway to 10 ahead
        assert_eq!((bound.len(), bound[0].key, bound[0].positions[0]), (2, (0, 0), Vec3::new(6.0, 0.0, 0.0)));
        // the item: 5 ahead with the wpn bone and 2 above it
        assert_eq!((bound[1].key, bound[1].positions[0]), ((1, 0), Vec3::new(6.0, 0.0, 2.0)));
        // past the clip's end it holds its last frame; a thrown grenade is not drawn; an item the pack lacks draws nothing
        assert_eq!(bind(&models, &pose(9.0, false)).iter().map(|b| b.positions[0]).collect::<Vec<_>>(), [Vec3::new(11.0, 0.0, 0.0)]);
        assert!(bind(&models, &Pose { item: "ak47".into(), ..pose(0.0, true) }).is_empty());
        // the offsets: 2.5 right is 2.5 less to the left
        assert_eq!(bind(&models, &Pose { offset: [2.5, 1.0, -1.5], ..pose(0.0, true) })[1].positions[0], Vec3::new(7.0, -2.5, 0.5));
    }

    #[test]
    fn the_view_model_is_drawn_wider_than_the_map() {
        // the map at 90° across 4:3 (73.74° up and down) and the hands at 68°
        let k = widening(73.74f32.to_radians(), 68.0);
        assert!((k - 1.4826).abs() < 1e-3, "{k}");
        assert!((widening(73.74f32.to_radians(), 90.0) - 1.0).abs() < 1e-3);
    }
}

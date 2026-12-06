//! The shared view-model pack (`<packs>/shared/viewmodel.pack`, S67): what the game draws in a player's hands, from
//! the game's files, for the player view. The first-person arms and each pair of gloves, each item a player holds
//! (grenades, guns, knives) and the clips the game plays on them (draw, idle, pulling the pin, the throw). Everything
//! is in Hammer units in the view model's own space: the eye at the origin, x ahead, y left, z up.

use serde::{Deserialize, Serialize};

/// What [`ViewModels::version`] is; a reader refuses another.
pub const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewModels {
    pub version: u32,
    /// The arms with the gloves they come with, drawn when a player's gloves are not in `gloves`.
    pub arms: Skinned,
    /// Each pair of gloves with its arms, by the game's name for the item (`sporty_gloves`, …).
    pub gloves: Vec<(String, Skinned)>,
    pub items: Vec<Item>,
}

/// Something held: its model and the clips played with it in the hands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// The game's name for the item, without `weapon_` (`smokegrenade`, `ak47`, `knife_karambit`).
    pub name: String,
    pub model: Skinned,
    pub clips: Vec<Clip>,
}

/// A model bound to bones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skinned {
    pub joints: Vec<Joint>,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Joint {
    pub name: String,
    /// The joint above it in `joints`, if one.
    pub parent: Option<u16>,
    /// Model space to the joint's own in the bind pose, column-major.
    pub inverse_bind: [f32; 16],
}

/// One mesh of a model in its bind pose, and its texture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// Up to four joints a vertex, by their place in the model's `joints`, and how much of each.
    pub bones: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    /// The base colour, RGBA8 sRGB, `width` × `height`, the first row the top.
    pub width: u32,
    pub height: u32,
    #[serde(with = "crate::effects::bytes")]
    pub rgba: Vec<u8>,
}

/// A clip: every bone's place under its parent, a row a frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    /// `draw`, `idle`, `pullpin`, `throwcharge_high`, `throw_overhand`, `throw_underhand`, …
    pub name: String,
    pub fps: f32,
    pub bones: Vec<String>,
    /// Each bone's parent in `bones`; an item's root bone has none and hangs from the arms' `wpn`.
    pub parents: Vec<Option<u16>>,
    /// `frames × bones` rows of a translation and a rotation (x, y, z, w).
    pub locals: Vec<[f32; 7]>,
}

impl Clip {
    pub fn frames(&self) -> usize {
        if self.bones.is_empty() { 0 } else { self.locals.len() / self.bones.len() }
    }

    pub fn seconds(&self) -> f32 {
        self.frames().saturating_sub(1) as f32 / self.fps
    }
}

impl ViewModels {
    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("view models always serialize")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let models: Self = postcard::from_bytes(bytes).map_err(|e| e.to_string())?;
        if models.version != VERSION {
            return Err(format!("a view-model pack of version {}, not {VERSION}: rebuild it with nades-pack --viewmodel", models.version));
        }
        models.validate()?;
        Ok(models)
    }

    pub fn validate(&self) -> Result<(), String> {
        let skinned = |name: &str, m: &Skinned| {
            for p in &m.parts {
                let n = p.positions.len();
                let agree = p.normals.len() == n && p.uvs.len() == n && p.bones.len() == n && p.weights.len() == n && p.indices.len().is_multiple_of(3);
                if !agree || p.indices.iter().any(|&i| i as usize >= n) || p.bones.iter().flatten().any(|&b| b as usize >= m.joints.len()) || p.rgba.len() != (p.width * p.height * 4) as usize {
                    return Err(format!("{name}: a part's vertices, bones, indices or texture do not agree"));
                }
            }
            match m.joints.iter().enumerate().any(|(i, j)| j.parent.is_some_and(|p| p as usize >= i)) {
                true => Err(format!("{name}: a joint before its parent")),
                false => Ok(()),
            }
        };
        skinned("arms", &self.arms)?;
        self.gloves.iter().try_for_each(|(name, m)| skinned(name, m))?;
        for item in &self.items {
            skinned(&item.name, &item.model)?;
            for c in &item.clips {
                if c.bones.is_empty() || c.parents.len() != c.bones.len() || !c.locals.len().is_multiple_of(c.bones.len()) || c.fps <= 0.0 || c.parents.iter().enumerate().any(|(i, p)| p.is_some_and(|p| p as usize >= i)) {
                    return Err(format!("{}: the clip {} does not agree with its bones", item.name, c.name));
                }
            }
        }
        Ok(())
    }
}

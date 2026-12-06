//! The shared effects pack (`<packs>/shared/effects.pack`, `nades-pack --effects`): what CS2 draws its smoke and fire
//! with, the same on every map, read from the game's `pak01` once. One section, Effects: an [`Effects`] (postcard).

use serde::{Deserialize, Serialize};

/// The smoke noise's texels a side.
pub const NOISE_SIZE: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Effects {
    /// `materials/dev/noise/worley_perlin` (the smoke material's `g_tSmokeNoiseTex`, 128³ RGBA8) as one channel of
    /// R + 0.95 G, the only mix the smoke shader reads, x fastest: 128³ bytes.
    #[serde(with = "bytes")]
    pub noise: Vec<u8>,
    /// The fire's flipbooks.
    pub flipbooks: Vec<Flipbook>,
    /// The grenades' world models, which the game draws a thrown grenade with (empty in a pack from before them).
    pub grenades: Vec<GrenadeModel>,
}

/// A grenade's world model in Hammer units, z up, its long axis along z as held: its parts, each with its base colour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrenadeModel {
    /// hegrenade, flashbang, smokegrenade, molotov, incendiary or decoy.
    pub name: String,
    pub parts: Vec<GrenadePart>,
}

/// One mesh of a model and its texture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrenadePart {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    /// The base colour, RGBA8 sRGB, `width` × `height`, the first row the top.
    pub width: u32,
    pub height: u32,
    #[serde(with = "bytes")]
    pub rgba: Vec<u8>,
}

/// An effects pack from before the grenades.
#[derive(Deserialize)]
struct EffectsV1 {
    #[serde(with = "bytes")]
    noise: Vec<u8>,
    flipbooks: Vec<Flipbook>,
}

/// One flipbook as an atlas of `cell`-texel frames, `columns` × `rows`, in sequence order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flipbook {
    /// e.g. `fire_small_sim_a`.
    pub name: String,
    pub cell: u32,
    pub columns: u32,
    pub rows: u32,
    /// Each sequence's first frame and its frame count.
    pub sequences: Vec<(u32, u32)>,
    /// RGBA8, straight alpha, the first row the top: (columns × cell) × (rows × cell) texels.
    #[serde(with = "bytes")]
    pub rgba: Vec<u8>,
}

/// A byte vector as serde's bytes, which postcard writes exactly as it writes a sequence of `u8` (the length as a
/// varint, then the bytes), so the pack's file is the same; but it reads them in one copy rather than one call a byte.
/// The effects pack's 36 MB took a still 24-26 ms to read byte by byte, 9-10 ms this way.
pub(crate) mod bytes {
    pub fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct Bytes;
        impl<'de> serde::de::Visitor<'de> for Bytes {
            type Value = Vec<u8>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bytes")
            }

            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }

            fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                Ok(v)
            }

            // a format that writes bytes as a sequence (JSON, say)
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                let mut v = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(b) = seq.next_element()? {
                    v.push(b);
                }
                Ok(v)
            }
        }
        d.deserialize_byte_buf(Bytes)
    }
}

impl Effects {
    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("effects always serialize")
    }

    /// The effects, from this build's layout or the one before the grenades (then with none).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, postcard::Error> {
        match postcard::from_bytes::<Self>(bytes) {
            Ok(effects) => Ok(effects),
            Err(e) => postcard::from_bytes::<EffectsV1>(bytes).map(|v1| Self { noise: v1.noise, flipbooks: v1.flipbooks, grenades: Vec::new() }).map_err(|_| e),
        }
    }

    /// Whether every part has the size it says.
    pub fn validate(&self) -> Result<(), String> {
        if self.noise.len() != NOISE_SIZE * NOISE_SIZE * NOISE_SIZE {
            return Err(format!("the noise holds {} bytes, not 128³", self.noise.len()));
        }
        for f in &self.flipbooks {
            let want = (f.columns * f.cell) as usize * (f.rows * f.cell) as usize * 4;
            if f.rgba.len() != want {
                return Err(format!("{}: {} bytes, {want} expected", f.name, f.rgba.len()));
            }
            if f.sequences.iter().any(|&(first, count)| first + count > f.columns * f.rows) {
                return Err(format!("{}: a sequence runs past its atlas", f.name));
            }
        }
        for g in &self.grenades {
            for p in &g.parts {
                let n = p.positions.len();
                if p.normals.len() != n || p.uvs.len() != n || p.indices.len() % 3 != 0 || p.indices.iter().any(|&i| i as usize >= n) || p.rgba.len() != (p.width * p.height * 4) as usize {
                    return Err(format!("{}: a part's vertices, indices or texture do not agree", g.name));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flipbook() -> Flipbook {
        Flipbook { name: "f".into(), cell: 1, columns: 1, rows: 1, sequences: vec![(0, 1)], rgba: vec![1, 2, 3, 4] }
    }

    #[test]
    fn packs_with_and_without_the_grenades_read_both_ways() {
        let part = GrenadePart { positions: vec![[0.0; 3]; 3], normals: vec![[0.0, 0.0, 1.0]; 3], uvs: vec![[0.0; 2]; 3], indices: vec![0, 1, 2], width: 1, height: 1, rgba: vec![9; 4] };
        let new = Effects { noise: vec![7; 8], flipbooks: vec![flipbook()], grenades: vec![GrenadeModel { name: "smokegrenade".into(), parts: vec![part] }] };
        assert_eq!(Effects::from_bytes(&new.to_bytes()).unwrap(), new);
        // a pack from before the grenades reads with none
        #[derive(Serialize)]
        struct Old {
            noise: Vec<u8>,
            flipbooks: Vec<Flipbook>,
        }
        let old = postcard::to_allocvec(&Old { noise: vec![7; 8], flipbooks: vec![flipbook()] }).unwrap();
        assert_eq!(Effects::from_bytes(&old).unwrap().grenades, []);
        // and a build from before them reads a new pack, the grenades left over at its end
        let read: EffectsV1 = postcard::from_bytes(&new.to_bytes()).unwrap();
        assert_eq!((read.noise.len(), read.flipbooks.len()), (8, 1));
    }

    /// The effects as they were written before their byte vectors were serde's bytes: each a sequence of `u8`.
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Plain {
        noise: Vec<u8>,
        flipbooks: Vec<PlainBook>,
        grenades: Vec<(String, Vec<PlainPart>)>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct PlainBook {
        name: String,
        cell: u32,
        columns: u32,
        rows: u32,
        sequences: Vec<(u32, u32)>,
        rgba: Vec<u8>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct PlainPart {
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        uvs: Vec<[f32; 2]>,
        indices: Vec<u32>,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    }

    fn plain(e: &Effects) -> Plain {
        Plain {
            noise: e.noise.clone(),
            flipbooks: e.flipbooks.iter().map(|f| PlainBook { name: f.name.clone(), cell: f.cell, columns: f.columns, rows: f.rows, sequences: f.sequences.clone(), rgba: f.rgba.clone() }).collect(),
            grenades: e
                .grenades
                .iter()
                .map(|g| (g.name.clone(), g.parts.iter().map(|p| PlainPart { positions: p.positions.clone(), normals: p.normals.clone(), uvs: p.uvs.clone(), indices: p.indices.clone(), width: p.width, height: p.height, rgba: p.rgba.clone() }).collect()))
                .collect(),
        }
    }

    /// Bytes and a sequence of `u8` are the same file: each writes what the other reads, byte for byte.
    fn same_as_plain(effects: &Effects, file: &[u8]) {
        assert!(effects.to_bytes() == file, "the effects written again differ from the file");
        assert!(postcard::to_allocvec(&plain(effects)).unwrap() == file, "the plain effects write another file");
        assert!(postcard::from_bytes::<Plain>(file).unwrap() == plain(effects), "the file read as plain differs");
    }

    #[test]
    fn byte_vectors_write_the_file_a_sequence_of_bytes_does() {
        let part = GrenadePart { positions: vec![[1.0, 2.0, 3.0]; 3], normals: vec![[0.0, 0.0, 1.0]; 3], uvs: vec![[0.5; 2]; 3], indices: vec![0, 1, 2], width: 2, height: 1, rgba: (0..8).collect() };
        // a length past one varint byte, and every byte value
        let book = Flipbook { name: "fire".into(), cell: 1, columns: 1, rows: 1, sequences: vec![(0, 1)], rgba: (0..=255).cycle().take(300).collect() };
        let effects = Effects { noise: (0..=255).rev().cycle().take(70_000).collect(), flipbooks: vec![book, flipbook()], grenades: vec![GrenadeModel { name: "flashbang".into(), parts: vec![part] }] };
        let file = postcard::to_allocvec(&plain(&effects)).unwrap();
        assert_eq!(Effects::from_bytes(&file).unwrap(), effects);
        same_as_plain(&effects, &file);
        // an empty vector too
        let empty = Effects { noise: Vec::new(), flipbooks: Vec::new(), grenades: Vec::new() };
        same_as_plain(&empty, &postcard::to_allocvec(&plain(&empty)).unwrap());
    }

    /// The local effects pack reads as it did byte by byte and writes its own section again.
    #[test]
    #[ignore = "reads the effects pack (nades-pack --effects)"]
    fn the_effects_pack_reads_as_it_did_byte_by_byte() {
        let path = nades_config::effects_pack(&nades_config::packs(None).unwrap().path);
        let pack = crate::Pack::open(&path).unwrap_or_else(|e| panic!("{}: {e} (nades-pack --effects builds it)", path.display()));
        let file = pack.section(crate::SectionKind::Effects).unwrap();
        let started = std::time::Instant::now();
        let effects = Effects::from_bytes(file).unwrap();
        let bytes_ms = started.elapsed().as_secs_f64() * 1e3;
        let started = std::time::Instant::now();
        let read = postcard::from_bytes::<Plain>(file).unwrap();
        let plain_ms = started.elapsed().as_secs_f64() * 1e3;
        assert!(read == plain(&effects));
        same_as_plain(&effects, file);
        eprintln!("{} bytes: read as bytes in {bytes_ms:.1} ms, byte by byte in {plain_ms:.1} ms", file.len());
    }
}

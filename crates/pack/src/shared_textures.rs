//! Cross-map shared texture pack: `<packs>/shared/textures.pack`.
//!
//! Textures that appear in multiple maps are stored once here (in the pack's `Textures` section,
//! using the exact same 16 KiB chunks and 256 B aligned mip layout as a map pack) and indexed by a
//! 128-bit content+descriptor key (`[u64; 2]`) in the `SharedTextures` section. A map pack's
//! `Texture` with `TextureStorage::Shared { key }` resolves against this pack at upload time and
//! shares a single GPU texture across every resident map.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::scene::{CHUNK_ALIGN, Chunk, Invalid, ROW_ALIGN, Texture, TextureStorage};

/// One deduplicated texture stored inside `<packs>/shared/textures.pack`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedEntry {
    /// 128-bit canonical content + descriptor hash ([`texture_key`]).
    pub key: [u64; 2],
    /// Texture metadata; `storage` is always `TextureStorage::Local { chunk }` into [`SharedTextures::chunks`].
    pub texture: Texture,
}

/// The `SectionKind::SharedTextures` index of `<packs>/shared/textures.pack`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SharedTextures {
    pub entries: Vec<SharedEntry>,
    pub chunks: Vec<Chunk>,
}

impl SharedTextures {
    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("shared textures always serialize")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }

    /// Builds a lookup table from 128-bit key to entry index.
    pub fn index(&self) -> HashMap<[u64; 2], usize> {
        self.entries.iter().enumerate().map(|(i, e)| (e.key, i)).collect()
    }

    /// Checks chunk alignment, bounds, and every entry's mip layout against the `Textures` section length.
    pub fn validate(&self, textures_len: u64) -> Result<(), Invalid> {
        let fail = |what: String| Err(Invalid(what));
        let mut end = 0u64;
        for (i, c) in self.chunks.iter().enumerate() {
            if !c.offset.is_multiple_of(CHUNK_ALIGN) || !c.len.is_multiple_of(CHUNK_ALIGN) || c.offset < end {
                return fail(format!("shared chunk {i} at {}+{} is not on {CHUNK_ALIGN}-byte pages after the one before", c.offset, c.len));
            }
            end = c.offset + c.len;
            if end > textures_len {
                return fail(format!("shared chunk {i} ends past the Textures section ({textures_len} bytes)"));
            }
        }
        let mut prev_chunk = 0u32;
        for (i, e) in self.entries.iter().enumerate() {
            let t = &e.texture;
            let what = |field: String| format!("shared texture {i} ({}) {field}", t.name);
            let TextureStorage::Local { chunk: chunk_idx } = t.storage else {
                return fail(what("must use Local storage inside shared/textures.pack".into()));
            };
            let Some(chunk) = self.chunks.get(chunk_idx as usize) else {
                return fail(what(format!("names chunk {chunk_idx} of {}", self.chunks.len())));
            };
            if i > 0 && chunk_idx < prev_chunk {
                return fail(what(format!("is in chunk {chunk_idx}, before the texture ahead of it")));
            }
            prev_chunk = chunk_idx;
            if t.srgb && !t.format.has_srgb() {
                return fail(what(format!("is sRGB in {:?}, which has no sRGB form", t.format)));
            }
            let block = t.format.block_dim();
            if t.width == 0 || t.height == 0 || !t.width.is_multiple_of(block) || !t.height.is_multiple_of(block) {
                return fail(what(format!("is {}x{}: not whole {block}x{block} blocks", t.width, t.height)));
            }
            if t.mips.is_empty() || t.mips.len() as u32 > 32 - t.width.max(t.height).leading_zeros() {
                return fail(what(format!("has {} mips", t.mips.len())));
            }
            for (level, m) in t.mips.iter().enumerate() {
                let (w, h) = ((t.width >> level).max(1), (t.height >> level).max(1));
                let row = w.div_ceil(block) * t.format.block_bytes();
                if (m.width, m.height, m.layers) != (w, h, t.layers) || m.rows != h.div_ceil(block) {
                    return fail(what(format!("mip {level} is {}x{}x{} in {} rows, not {w}x{h}x{}", m.width, m.height, m.layers, m.rows, t.layers)));
                }
                if !m.bytes_per_row.is_multiple_of(ROW_ALIGN) || m.bytes_per_row < row || !m.offset.is_multiple_of(u64::from(ROW_ALIGN)) {
                    return fail(what(format!("mip {level} rows are {} bytes at {} ({row} needed, {ROW_ALIGN}-aligned)", m.bytes_per_row, m.offset)));
                }
                if m.offset + m.len() > chunk.len {
                    return fail(what(format!("mip {level} ends past chunk {chunk_idx}")));
                }
            }
        }
        Ok(())
    }
}

/// Computes a deterministic 128-bit content+descriptor key for a texture and its padded mip slices.
/// Two textures with the same GPU format, sRGB mode, dimensions, layers, volume flag, mip layout,
/// and exact mip bytes produce the same key.
pub fn texture_key<'a>(t: &Texture, mips: impl IntoIterator<Item = &'a [u8]>) -> [u64; 2] {
    let mut h0: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h1: u64 = 0x8422_2325_cbf2_9ce4 ^ 0x9e37_79b9_7f4a_7c15;
    let mix = |h0: &mut u64, h1: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h0 = (*h0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            *h1 = (*h1 ^ u64::from(b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            *h1 = h1.rotate_left(13);
        }
    };
    mix(&mut h0, &mut h1, &[t.format as u8, u8::from(t.srgb), u8::from(t.volume)]);
    mix(&mut h0, &mut h1, &t.width.to_le_bytes());
    mix(&mut h0, &mut h1, &t.height.to_le_bytes());
    mix(&mut h0, &mut h1, &t.layers.to_le_bytes());
    mix(&mut h0, &mut h1, &(t.mips.len() as u32).to_le_bytes());
    for (m, data) in t.mips.iter().zip(mips) {
        mix(&mut h0, &mut h1, &m.width.to_le_bytes());
        mix(&mut h0, &mut h1, &m.height.to_le_bytes());
        mix(&mut h0, &mut h1, &m.bytes_per_row.to_le_bytes());
        mix(&mut h0, &mut h1, &m.rows.to_le_bytes());
        // Process 8-byte chunks for speed on multi-megabyte textures.
        let mut chunks = data.chunks_exact(8);
        for c in &mut chunks {
            let w = u64::from_le_bytes(c.try_into().expect("8 bytes"));
            h0 = (h0 ^ w).wrapping_mul(0x0100_0000_01b3);
            h1 = (h1 ^ w.rotate_left(7)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h1 = h1.rotate_left(17);
        }
        mix(&mut h0, &mut h1, chunks.remainder());
    }
    [h0, h1]
}

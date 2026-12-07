//! Cross-map texture deduplication: scans all `<packs>/*.pack` files, moves textures shared by
//! two or more maps into `<packs>/shared/textures.pack`, and rewrites each affected map pack to
//! reference them via `TextureStorage::Shared { key }`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use nades_pack::scene::{Scene, Texture, TextureStorage};
use nades_pack::shared_textures::{SharedEntry, SharedTextures, texture_key};
use nades_pack::{Pack, SectionKind, Source};

use crate::textures::{CHUNK_TARGET, assign_chunks};

pub struct SharedReport {
    pub maps_scanned: usize,
    pub maps_rewritten: usize,
    pub shared_textures: usize,
    pub shared_pack_bytes: u64,
    pub total_before_bytes: u64,
    pub total_after_bytes: u64,
}

/// Scans all `<map>.pack` files in `packs_dir`, writes `<packs_dir>/shared/textures.pack` holding
/// every texture referenced by at least 2 distinct maps, and compacts each affected map pack.
/// Idempotent: re-running when maps already reference `shared/textures.pack` preserves shared entries.
pub fn build(packs_dir: &Path, game_build: &str) -> Result<SharedReport> {
    let mut map_paths: Vec<PathBuf> = std::fs::read_dir(packs_dir)
        .with_context(|| format!("listing {}", packs_dir.display()))?
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("pack")).then_some(p)
        })
        .collect();
    map_paths.sort();

    let shared_path = nades_config::shared_textures_pack(packs_dir);
    let existing_shared: Option<(Pack, SharedTextures, HashMap<[u64; 2], usize>)> = if shared_path.is_file() {
        match Pack::open(&shared_path) {
            Ok(pack) => {
                let st = pack.shared_textures().with_context(|| format!("reading {}", shared_path.display()))?;
                let idx = st.index();
                Some((pack, st, idx))
            }
            // A stale older-format shared/textures.pack is ignored so a full repack can rebuild it from scratch.
            Err(nades_pack::PackError::Version { .. }) => None,
            Err(e) => return Err(e).with_context(|| format!("opening {}", shared_path.display())),
        }
    } else {
        None
    };

    let mut total_before_bytes = if shared_path.is_file() { std::fs::metadata(&shared_path)?.len() } else { 0 };
    let mut packs: Vec<(PathBuf, Pack, Scene)> = Vec::with_capacity(map_paths.len());
    for path in map_paths {
        total_before_bytes += std::fs::metadata(&path)?.len();
        let pack = Pack::open(&path).with_context(|| format!("opening {}", path.display()))?;
        let scene = pack.scene().with_context(|| format!("reading {}", path.display()))?;
        packs.push((path, pack, scene));
    }

    // Track which maps use each 128-bit texture key, and where one authoritative copy of its bytes lives.
    enum Origin {
        Map { map_idx: usize, tex_idx: usize },
        ExistingShared { entry_idx: usize },
    }
    let mut users: HashMap<[u64; 2], HashSet<usize>> = HashMap::new();
    let mut origin: HashMap<[u64; 2], Origin> = HashMap::new();
    let mut map_keys: Vec<Vec<[u64; 2]>> = Vec::with_capacity(packs.len());

    for (mi, (_, pack, scene)) in packs.iter().enumerate() {
        let tex_bytes = pack.textures();
        let mut keys = Vec::with_capacity(scene.textures.len());
        for (ti, t) in scene.textures.iter().enumerate() {
            let key = match t.storage {
                TextureStorage::Local { chunk } => {
                    let base = scene.chunks[chunk as usize].offset;
                    let k = texture_key(
                        t,
                        t.mips.iter().map(|m| &tex_bytes[(base + m.offset) as usize..(base + m.offset + m.len()) as usize]),
                    );
                    origin.entry(k).or_insert(Origin::Map { map_idx: mi, tex_idx: ti });
                    k
                }
                TextureStorage::Shared { key } => {
                    let (_, _, idx) = existing_shared
                        .as_ref()
                        .with_context(|| format!("map {} references shared texture {key:016x?} without {}", pack.contents().source.map, shared_path.display()))?;
                    let &entry_idx = idx
                        .get(&key)
                        .with_context(|| format!("map {} references missing shared texture {key:016x?}", pack.contents().source.map))?;
                    origin.entry(key).or_insert(Origin::ExistingShared { entry_idx });
                    key
                }
            };
            users.entry(key).or_default().insert(mi);
            keys.push(key);
        }
        map_keys.push(keys);
    }

    // Collect every texture used by >= 2 distinct maps.
    let shared_keys: HashSet<[u64; 2]> = users.iter().filter(|(_, set)| set.len() >= 2).map(|(&k, _)| k).collect();

    // Assemble SharedTextures entries sorted largest-first for optimal upload ordering.
    let mut shared_items: Vec<([u64; 2], Texture)> = Vec::with_capacity(shared_keys.len());
    for &key in &shared_keys {
        let proto = match &origin[&key] {
            Origin::Map { map_idx, tex_idx } => packs[*map_idx].2.textures[*tex_idx].clone(),
            Origin::ExistingShared { entry_idx } => existing_shared.as_ref().expect("exists").1.entries[*entry_idx].texture.clone(),
        };
        let mut t = proto;
        t.storage = TextureStorage::Local { chunk: 0 };
        shared_items.push((key, t));
    }
    shared_items.sort_by(|a, b| b.1.bytes().cmp(&a.1.bytes()).then_with(|| a.1.name.cmp(&b.1.name)));

    let mut shared_tex_records: Vec<Texture> = shared_items.iter().map(|(_, t)| t.clone()).collect();
    let shared_chunks = assign_chunks(&mut shared_tex_records, CHUNK_TARGET);
    let shared_section_len = shared_chunks.last().map_or(0, |c| c.offset + c.len) as usize;
    let mut shared_section = vec![0u8; shared_section_len];
    let mut entries = Vec::with_capacity(shared_items.len());

    for ((key, _), t) in shared_items.into_iter().zip(shared_tex_records) {
        let dst_chunk = t.local_chunk().expect("assigned local");
        let dst_base = shared_chunks[dst_chunk as usize].offset;
        match &origin[&key] {
            Origin::Map { map_idx, tex_idx } => {
                let (_, src_pack, src_scene) = &packs[*map_idx];
                let src_t = &src_scene.textures[*tex_idx];
                let src_base = src_scene.chunks[src_t.local_chunk().expect("local") as usize].offset;
                let src_bytes = src_pack.textures();
                copy_mips(&mut shared_section, dst_base, &t, src_bytes, src_base, src_t)?;
            }
            Origin::ExistingShared { entry_idx } => {
                let (src_pack, src_st, _) = existing_shared.as_ref().expect("exists");
                let src_t = &src_st.entries[*entry_idx].texture;
                let src_base = src_st.chunks[src_t.local_chunk().expect("local") as usize].offset;
                let src_bytes = src_pack.textures();
                copy_mips(&mut shared_section, dst_base, &t, src_bytes, src_base, src_t)?;
            }
        }
        entries.push(SharedEntry { key, texture: t });
    }

    let shared_table = SharedTextures { entries, chunks: shared_chunks };
    shared_table.validate(shared_section.len() as u64).map_err(|e| anyhow::anyhow!("shared textures invalid: {e}"))?;
    let shared_table_bytes = shared_table.to_bytes();
    let shared_count = shared_table.entries.len();

    if let Some(dir) = shared_path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let shared_source = Source {
        map: "textures".into(),
        game_build: game_build.to_string(),
        export_hash: format!("{:016x}", crate::fnv1a(&shared_table_bytes)),
    };
    let shared_pack_bytes = if shared_count > 0 {
        nades_pack::write(
            &shared_path,
            shared_source,
            &[(SectionKind::SharedTextures, &shared_table_bytes), (SectionKind::Textures, &shared_section)],
        )
        .with_context(|| format!("writing {}", shared_path.display()))?;
        std::fs::metadata(&shared_path)?.len()
    } else {
        if shared_path.is_file() {
            let _ = std::fs::remove_file(&shared_path);
        }
        0
    };

    // Rewrite any map pack whose local/shared assignment changed.
    let mut maps_rewritten = 0usize;
    let mut total_after_bytes = shared_pack_bytes;
    let mut new_shared_index: Option<HashMap<[u64; 2], usize>> = None;

    for (mi, (path, pack, scene)) in packs.iter().enumerate() {
        let keys = &map_keys[mi];
        let needs_rewrite = scene.textures.iter().zip(keys).any(|(t, key)| {
            let should_share = shared_keys.contains(key);
            should_share != t.shared_key().is_some()
        });
        if !needs_rewrite {
            total_after_bytes += std::fs::metadata(path)?.len();
            continue;
        }

        let mut new_scene = scene.clone();
        for (t, &key) in new_scene.textures.iter_mut().zip(keys) {
            if shared_keys.contains(&key) {
                // Rebase mip offsets from 0 for clean metadata; bytes live in shared/textures.pack.
                let base = t.mips.first().map_or(0, |m| m.offset);
                for m in &mut t.mips {
                    m.offset -= base;
                }
                t.storage = TextureStorage::Shared { key };
            } else {
                t.storage = TextureStorage::Local { chunk: 0 };
            }
        }
        new_scene.chunks = assign_chunks(&mut new_scene.textures, CHUNK_TARGET);
        let new_tex_len = new_scene.chunks.last().map_or(0, |c| c.offset + c.len) as usize;
        let mut new_tex_section = vec![0u8; new_tex_len];

        for (ti, t) in new_scene.textures.iter().enumerate() {
            let Some(dst_chunk) = t.local_chunk() else { continue };
            let dst_base = new_scene.chunks[dst_chunk as usize].offset;
            let orig_t = &scene.textures[ti];
            match orig_t.storage {
                TextureStorage::Local { chunk } => {
                    let src_base = scene.chunks[chunk as usize].offset;
                    copy_mips(&mut new_tex_section, dst_base, t, pack.textures(), src_base, orig_t)?;
                }
                TextureStorage::Shared { key } => {
                    let idx = new_shared_index.get_or_insert_with(|| existing_shared.as_ref().expect("exists").1.index());
                    let (src_pack, src_st, _) = existing_shared.as_ref().expect("exists");
                    let src_t = &src_st.entries[idx[&key]].texture;
                    let src_base = src_st.chunks[src_t.local_chunk().expect("local") as usize].offset;
                    copy_mips(&mut new_tex_section, dst_base, t, src_pack.textures(), src_base, src_t)?;
                }
            }
        }

        let geometry = pack.geometry();
        new_scene
            .validate(geometry.len() as u64, new_tex_section.len() as u64)
            .map_err(|e| anyhow::anyhow!("rewritten {} scene invalid: {e}", path.display()))?;
        let scene_bytes = new_scene.to_bytes();
        let mut sections: Vec<(SectionKind, &[u8])> = vec![
            (SectionKind::Scene, &scene_bytes),
            (SectionKind::Geometry, geometry),
            (SectionKind::Textures, &new_tex_section),
        ];
        if let Some(c) = pack.collider() {
            sections.push((SectionKind::Collider, c));
        }
        if let Some(gc) = pack.grenade_collider() {
            sections.push((SectionKind::GrenadeCollider, gc));
        }
        nades_pack::write(path, pack.contents().source.clone(), &sections)
            .with_context(|| format!("rewriting {}", path.display()))?;
        maps_rewritten += 1;
        total_after_bytes += std::fs::metadata(path)?.len();
    }

    Ok(SharedReport {
        maps_scanned: packs.len(),
        maps_rewritten,
        shared_textures: shared_count,
        shared_pack_bytes,
        total_before_bytes,
        total_after_bytes,
    })
}

fn copy_mips(dst: &mut [u8], dst_base: u64, dst_t: &Texture, src: &[u8], src_base: u64, src_t: &Texture) -> Result<()> {
    ensure!(dst_t.mips.len() == src_t.mips.len(), "mip count mismatch copying {}", dst_t.name);
    for (dm, sm) in dst_t.mips.iter().zip(&src_t.mips) {
        ensure!(dm.len() == sm.len(), "mip length mismatch copying {}", dst_t.name);
        let d0 = (dst_base + dm.offset) as usize;
        let s0 = (src_base + sm.offset) as usize;
        let n = dm.len() as usize;
        dst[d0..d0 + n].copy_from_slice(&src[s0..s0 + n]);
    }
    Ok(())
}

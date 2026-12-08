//! The packs and what the app reads from them besides the map: the map's collider (its pack's Collider section, made
//! from the map's own physics) and the game's smoke noise and fire flipbooks (the shared effects pack,
//! `<packs>/shared/effects.pack`). Both are built by `nades-pack` from the game's files; without them the result shot
//! has no line of sight and the smoke and fire draw the web view's stand-ins.
//!
//! The packs folder (docs/standalone-api.md §8): `--packs <dir>`, else `NADES_SANDBOX_PACKS`, else `[assets] packs` in
//! the config file, else `packs/` in the platform's cache folder (nades-config). `NADES_PACK` names one map's pack.
//!
//! The colliders' trees are kept on disk beside the packs, in `<packs>/trees/`, and mapped by the next start in place
//! of being built again ([`cached`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context as _, Result};
use nades_pack::{Pack, SectionKind};
use nades_scene::collider::{Collider, Key, TREE_VERSION};

static PACKS: OnceLock<PathBuf> = OnceLock::new();

/// Settles the packs folder for this run from `--packs`; the first call wins.
pub fn set_packs(flag: Option<&Path>) -> Result<()> {
    let setting = nades_config::packs(flag)?;
    let _ = PACKS.set(setting.path);
    Ok(())
}

/// The packs folder.
pub fn packs() -> &'static Path {
    PACKS.get_or_init(|| match nades_config::packs(None) {
        Ok(setting) => setting.path,
        Err(e) => {
            eprintln!("packs: {e:#}");
            PathBuf::from("packs")
        }
    })
}

/// The pack to draw: `NADES_PACK`, else `<packs>/<map>.pack`.
pub fn pack_path(map: Option<&str>) -> PathBuf {
    if let Some(path) = std::env::var_os("NADES_PACK") {
        return PathBuf::from(path);
    }
    packs().join(format!("{}.pack", map.unwrap_or("de_cache")))
}

/// The maps with packs in the packs folder.
#[cfg(any(feature = "gui", test))]
pub fn packed_maps() -> Vec<String> {
    let mut maps: Vec<String> = std::fs::read_dir(packs())
        .map(|dir| dir.filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".pack").map(str::to_string)).collect())
        .unwrap_or_default();
    maps.sort();
    maps
}

/// `map`'s two colliders, from its pack's Collider and GrenadeCollider sections: their trees kept on disk, or built
/// side by side.
pub fn colliders(map: &str) -> Result<crate::collider::Colliders> {
    colliders_in(map, trees().as_deref())
}

fn colliders_in(map: &str, trees: Option<&Path>) -> Result<crate::collider::Colliders> {
    let path = pack_path(Some(map));
    let pack = Pack::open(&path).with_context(|| format!("opening {}", path.display()))?;
    let no = |what: &str| format!("{} has no {what}: rebuild it with nades-pack {map} (it needs Source 2 Viewer's CLI)", path.display());
    let (sight, flight) = (pack.collider().with_context(|| no("collider"))?, pack.grenade_collider().with_context(|| no("grenade collider"))?);
    let not_a_mesh = |section: &str| format!("{}'s {section} section is not a triangle mesh", path.display());
    let (sight, flight) = rayon::join(
        || cached(&pack, Tree::Sight, trees, || Collider::from_awmh(sight).with_context(|| not_a_mesh("Collider"))),
        || cached(&pack, Tree::Flight, trees, || Collider::from_awmh(flight).with_context(|| not_a_mesh("GrenadeCollider"))),
    );
    Ok(crate::collider::Colliders { sight: sight?, flight: flight? })
}

/// What the camera sees of `map`, as a collider: every opaque or cut-out triangle its pack draws (not the 3D skybox),
/// in Hammer units. The map's physics leaves out props, trims and the walls of places players never reach, so a camera
/// kept clear of it alone still passes through what is drawn (S36). Its tree is kept on disk, or built.
pub fn sight(map: &str) -> Result<Collider> {
    sight_in(map, trees().as_deref())
}

fn sight_in(map: &str, trees: Option<&Path>) -> Result<Collider> {
    let path = pack_path(Some(map));
    let pack = Pack::open(&path).with_context(|| format!("opening {}", path.display()))?;
    cached(&pack, Tree::Drawn, trees, || {
        let scene = pack.scene().with_context(|| format!("reading {}'s scene", path.display()))?;
        Ok(Collider::new(drawn_triangles(&scene, pack.geometry())))
    })
}

/// The trees a map's pack makes.
#[derive(Debug, Clone, Copy)]
enum Tree {
    /// The Collider section's.
    Sight,
    /// The GrenadeCollider section's.
    Flight,
    /// What the pack draws ([`sight`]).
    Drawn,
}

impl Tree {
    fn name(self) -> &'static str {
        match self {
            Self::Sight => "sight",
            Self::Flight => "flight",
            Self::Drawn => "drawn",
        }
    }

    /// The section its triangles come from.
    fn section(self) -> SectionKind {
        match self {
            Self::Sight => SectionKind::Collider,
            Self::Flight => SectionKind::GrenadeCollider,
            Self::Drawn => SectionKind::Geometry,
        }
    }

    /// How its triangles are read from the pack, beside [`TREE_VERSION`] (which covers `Collider::from_awmh`).
    fn reading(self) -> u64 {
        match self {
            Self::Sight | Self::Flight => 0,
            Self::Drawn => DRAWN_VERSION,
        }
    }
}

/// [`drawn_triangles`]' rules (what is left out, the scale, the axes): bumped whenever they change, so the drawn trees
/// kept on disk are built again. The ignored test `every_packed_maps_trees_read_back_as_built` fails on a kept tree
/// that a change made stale.
const DRAWN_VERSION: u64 = 1;

/// The tree cache's folder, `<packs>/trees/`, unless `NADES_TREE_CACHE` is `off`.
fn trees() -> Option<PathBuf> {
    std::env::var_os("NADES_TREE_CACHE").is_none_or(|v| v != "off").then(|| packs().join("trees"))
}

/// `tree` of `pack`, kept on disk: mapped from the tree cache's folder `trees` when it holds it, else built by `build`
/// and written there on a thread of its own, for the next start ([`finish_writes`] waits for it). A start then maps a
/// map's trees in about a millisecond in place of building them (7–770 ms a tree, the drawn ones the longest).
///
/// Each file is one tree (`Collider::write_to`), named `<map>.<pack>.<tree>.<TREE_VERSION>-<reading>.bvh`, where
/// `<pack>` hashes the pack file's identity (`Pack::identity`: its device, inode, size and modification time, taken
/// from the mapped file itself); its header holds the whole key (that identity, the section's offset and length, the
/// reading and the tree), which must match for the tree to be used. Packs are written once to a temporary name and
/// renamed into place, so a file of one identity always holds the same bytes, and a pack rebuilt by `nades-pack` gets
/// new trees on its next use, which removes the old ones. Trees of another format (another build of the app) are left
/// for that build. Any error reading or writing keeps the tree built. The files are derived from Valve's assets, so they
/// stay on this machine like the packs (`*.bvh` is ignored by git).
///
/// `NADES_TREE_CACHE=off` builds every tree and keeps none. To clear the cache, delete the folder: `rm -r
/// ~/.cache/nades/packs/trees` (or `<packs>/trees` for another packs folder); each map's next use writes it again.
fn cached(pack: &Pack, tree: Tree, trees: Option<&Path>, build: impl FnOnce() -> Result<Collider>) -> Result<Collider> {
    let map = &pack.contents().source.map;
    let named = !map.is_empty() && map.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let section = pack.contents().sections.iter().find(|s| s.kind == tree.section());
    let (Some(dir), Some(section), true) = (trees, section, named) else { return build() };
    let identity = pack.identity();
    let key: Key = [identity[0], identity[1], identity[2], identity[3], section.offset, section.len, tree.reading(), tree as u64];
    let name = format!("{map}.{:016x}.{}.{TREE_VERSION}-{}.bvh", fnv(&identity), tree.name(), tree.reading());
    if let Some(kept) = read(&dir.join(&name), &key) {
        return Ok(kept);
    }
    let built = build()?;
    write_later(dir.to_path_buf(), name, format!("{map}.{:016x}", fnv(&identity)), built.clone(), key);
    Ok(built)
}

/// FNV-1a over words.
fn fnv(words: &[u64]) -> u64 {
    words.iter().flat_map(|w| w.to_le_bytes()).fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// The tree `file` keeps, mapped, when it was written under `key`.
fn read(file: &Path, key: &Key) -> Option<Collider> {
    let file = std::fs::File::open(file).ok()?;
    // SAFETY: tree files are written to a temporary name and renamed into place, never written in place, so the
    // mapping does not change under the reader (as a pack's, nades_pack::Pack::open)
    let bytes = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Collider::from_mapped(Arc::new(bytes), key)
}

/// The threads writing trees to disk.
static WRITES: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Writes `tree` to `dir/name` on a thread of its own, then removes the trees of the map's other packs (those not named
/// `<prefix>.…`).
fn write_later(dir: PathBuf, name: String, prefix: String, tree: Collider, key: Key) {
    let thread = std::thread::Builder::new().name("tree cache".into()).spawn(move || {
        if let Err(e) = write(&dir, &name, &tree, &key) {
            eprintln!("trees: {} not kept ({e}): it is built again next time", dir.join(&name).display());
        }
        clean(&dir, &prefix);
    });
    if let Ok(thread) = thread {
        WRITES.lock().expect("tree writes").push(thread);
    }
}

/// Waits for the trees being written to disk: called before the process exits, so a short run (a report, a still)
/// keeps what it built.
pub fn finish_writes() {
    let writes = std::mem::take(&mut *WRITES.lock().expect("tree writes"));
    for thread in writes {
        let _ = thread.join();
    }
}

/// `tree` as `dir/name`: written to a temporary name in the same folder, synced, then renamed into place, so a reader
/// maps a whole tree or none, and processes writing the same tree at once each rename identical bytes.
fn write(dir: &Path, name: &str, tree: &Collider, key: &Key) -> std::io::Result<()> {
    static WRITTEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    std::fs::create_dir_all(dir)?;
    let partial = dir.join(format!("{name}.partial.{}.{}", std::process::id(), WRITTEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let written = (|| {
        let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&partial)?);
        tree.write_to(&mut out, key)?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&partial, dir.join(name))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// Best effort: removes the trees in `dir` of the map's other packs (named `<map>.<another pack>.…`: a pack rebuilt
/// since, or another copy), and the temporary files of writes that stopped more than ten minutes ago. A file another
/// process has mapped stays readable to it.
fn clean(dir: &Path, prefix: &str) {
    let Some((map, ours)) = prefix.split_once('.') else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((pack, _)) = name.strip_prefix(map).and_then(|rest| rest.strip_prefix('.')).and_then(|rest| rest.split_once('.')) else { continue };
        if pack.len() != 16 || !pack.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let stale = if name.contains(".partial.") {
            entry.metadata().and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age > std::time::Duration::from_secs(600)))
        } else {
            pack != ours && name.ends_with(".bvh")
        };
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The scene's opaque and cut-out triangles in Hammer units (glTF metres, y up → Source, z up). A change to what it
/// returns needs [`DRAWN_VERSION`] bumped.
pub(crate) fn drawn_triangles(scene: &nades_pack::scene::Scene, geometry: &[u8]) -> Vec<[[f32; 3]; 3]> {
    use nades_pack::scene::{AlphaMode, IndexFormat};
    use rayon::prelude::*;
    let inch = 1.0 / 0.0254_f32;
    scene
        .draws
        .par_iter()
        .filter(|d| scene.materials.get(d.material as usize).is_none_or(|m| m.alpha != AlphaMode::Blend))
        .flat_map_iter(|d| {
            let positions: Vec<glam::Vec3> = d
                .positions
                .of(geometry)
                .chunks_exact(8)
                .map(|v| {
                    let c = |k: usize| f32::from(i16::from_le_bytes([v[k], v[k + 1]])) / 32767.0;
                    glam::Vec3::new(c(0), c(2), c(4))
                })
                .collect();
            let bytes = d.indices.of(geometry);
            let indices: Vec<usize> = match d.index_format {
                IndexFormat::U16 => bytes.chunks_exact(2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]]))).collect(),
                IndexFormat::U32 => bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).collect(),
            };
            let transforms = d.world_transforms(geometry);
            let mut world = Vec::with_capacity(positions.len());
            let mut out = Vec::with_capacity(transforms.len() * (indices.len() / 3));
            for m in transforms {
                let m = glam::Mat4::from_cols_array(&m);
                world.clear();
                world.extend(positions.iter().map(|p| {
                    let g = m.transform_point3(*p);
                    [g.z * inch, g.x * inch, g.y * inch]
                }));
                for t in indices.chunks_exact(3) {
                    if let (Some(&a), Some(&b), Some(&c)) = (world.get(t[0]), world.get(t[1]), world.get(t[2])) {
                        out.push([a, b, c]);
                    }
                }
            }
            out
        })
        .collect()
}

/// The game's smoke noise (or the stand-in, and false) and fire flipbooks (or none), from the effects pack.
pub fn effects() -> (Vec<u8>, bool, Option<nades_render::throw::Flipbooks>) {
    let path = nades_config::effects_pack(packs());
    let read = nades_pack::Pack::open(&path).map_err(anyhow::Error::from).and_then(|pack| Ok(pack.effects()?));
    match read {
        Ok(mut effects) => {
            let noise = std::mem::take(&mut effects.noise);
            (noise, true, Some(nades_render::throw::Flipbooks::from_effects(effects)))
        }
        Err(e) => {
            eprintln!("effects: {} ({e:#}; nades-pack --effects builds it): the stand-in noise, no flipbooks", path.display());
            (nades_scene::noise::stand_in(nades_scene::noise::SIZE, 7), false, None)
        }
    }
}

/// The cross-map shared textures pack (`<packs>/shared/textures.pack`), mapped once per process when present.
pub fn shared_textures() -> Option<std::sync::Arc<nades_render::map::SharedTextureSource>> {
    static SHARED: OnceLock<Option<std::sync::Arc<nades_render::map::SharedTextureSource>>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let path = nades_config::shared_textures_pack(packs());
            if !path.is_file() {
                return None;
            }
            match nades_pack::Pack::open(&path)
                .and_then(|pack| nades_render::map::SharedTextureSource::open(Box::leak(Box::new(pack))))
            {
                Ok(src) => Some(src),
                Err(e) => {
                    eprintln!("shared textures: {} ({e:#}; `nades-pack --shared-textures` builds it)", path.display());
                    None
                }
            }
        })
        .clone()
}

/// The game's view models from the shared view-model pack, for the player view; none (said once on stderr) where the
/// pack is not built, and the player view then shows no hands.
pub fn view_models() -> Option<std::sync::Arc<nades_pack::viewmodel::ViewModels>> {
    // read when a player's view is first shown, once: no other view needs them
    static MODELS: std::sync::OnceLock<Option<std::sync::Arc<nades_pack::viewmodel::ViewModels>>> = std::sync::OnceLock::new();
    MODELS
        .get_or_init(|| {
            let path = nades_config::viewmodel_pack(packs());
            match nades_pack::Pack::open(&path).map_err(anyhow::Error::from).and_then(|pack| Ok(pack.view_models()?)) {
                Ok(models) => Some(std::sync::Arc::new(models)),
                Err(e) => {
                    eprintln!("view models: {} ({e:#}; `nades-pack setup viewmodel` fetches and builds it): the player view shows no hands", path.display());
                    None
                }
            }
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The local packs: every packed map's collider builds, and the effects pack reads.
    #[test]
    #[ignore = "needs the packs built (nades-pack <map>, nades-pack --effects)"]
    fn every_packed_maps_collider_and_the_effects_read() {
        let maps = packed_maps();
        assert!(!maps.is_empty(), "no packs in {}", packs().display());
        for map in maps {
            let started = std::time::Instant::now();
            let c = colliders_in(&map, None).unwrap();
            eprintln!("{map}: {} triangles, the grenade's {}, built in {:.1} ms", c.sight.triangles(), c.flight.triangles(), started.elapsed().as_secs_f64() * 1e3);
            assert!(c.sight.triangles() > 50_000 && c.flight.triangles() > c.sight.triangles());
        }
        let (noise, game, books) = effects();
        assert!(game && books.is_some() && noise.len() == nades_scene::noise::SIZE.pow(3));
    }

    /// The local packs: each map's three trees as the tree cache keeps them are the trees built (one digest), both as
    /// the first use with the cache gets them (read, or built and written) and read back from the file written. A kept
    /// tree that differs from the built one is stale: the builder or the triangles' reading changed without
    /// `TREE_VERSION` or [`DRAWN_VERSION`].
    #[test]
    #[ignore = "needs the packs built (nades-pack <map>); writes <packs>/trees"]
    fn every_packed_maps_trees_read_back_as_built() {
        let dir = trees().expect("NADES_TREE_CACHE is off");
        let maps = packed_maps();
        assert!(!maps.is_empty(), "no packs in {}", packs().display());
        let ms = |since: std::time::Instant| since.elapsed().as_secs_f64() * 1e3;
        for map in maps {
            let all = |trees: Option<&Path>| {
                let c = colliders_in(&map, trees).unwrap();
                [c.sight, c.flight, sight_in(&map, trees).unwrap()]
            };
            let started = std::time::Instant::now();
            let built = all(None);
            let build_ms = ms(started);
            let started = std::time::Instant::now();
            let first = all(Some(&dir));
            let first_ms = ms(started);
            finish_writes();
            let started = std::time::Instant::now();
            let read = all(Some(&dir));
            let read_ms = ms(started);
            for (kind, ((built, first), read)) in ["sight", "flight", "drawn"].into_iter().zip(built.iter().zip(&first).zip(&read)) {
                println!("{map} {kind} triangles {} digest {:016x} first {}", built.triangles(), built.digest(), if first.mapped() { "read" } else { "built" });
                assert!(read.mapped(), "{map} {kind}: not read from {}", dir.display());
                assert_eq!([first.digest(), read.digest()], [built.digest(); 2], "{map} {kind}: a kept tree is not the tree built (bump TREE_VERSION or DRAWN_VERSION)");
            }
            println!("{map}: built in {build_ms:.0} ms, first use {first_ms:.0} ms, read in {read_ms:.1} ms");
        }
    }
}

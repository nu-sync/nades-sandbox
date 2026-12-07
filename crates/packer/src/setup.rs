//! `nades-pack setup <map>`: fetches what a map's pack needs from Steam's CS2 depot into the game folder, with
//! DepotDownloader (anonymous; app 730, depot 2347770 "cs2 content"), the way show-me-the-nades' `export_map.py`
//! fetched it:
//!
//! 1. the base files: both `gameinfo.gi`, `pak01_dir.vpk`, the core archives and the map's VPK, then the 3D skybox
//!    prefab's VPK its entity lump names;
//! 2. rounds of the geometry export from a staged folder without `pak01` mounted (a `pak01` archive the folder lacks
//!    is passed over in silence when it is mounted, but named, `Failed to load`, when it is not): each round fetches
//!    the archives that hold what the CLI could not load and unpacks those files into the staged folder, until it
//!    loads everything (at most 8 rounds, as export_map.py);
//! 3. the archives of the layer textures, the sky's material and texture, the post-processing resource and the effects.
//!
//! The depot's manifest is pinned to the one the game folder already holds, so that what is fetched comes from the same
//! game build as what is there; a fresh folder takes the current one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use nades_source2::vpk::Vpk;

use crate::export::{self, Exporter};
use crate::{Inputs, lump};

pub const APP: &str = "730";
pub const DEPOT: &str = "2347770";
const ROUNDS: usize = 8;
/// In the game folder: the lines of a fetch that has begun and not finished ([`Fetcher::fetch`]).
pub const JOURNAL: &str = ".nades-fetching";

/// The manifest the game folder holds (`.DepotDownloader/<depot>_<manifest>.manifest`), if one.
pub fn manifest(game: &Path) -> Option<String> {
    let mut found: Vec<String> = std::fs::read_dir(game.join(".DepotDownloader"))
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix(&format!("{DEPOT}_"))?.strip_suffix(".manifest").map(str::to_string))
        .collect();
    found.sort();
    found.pop()
}

/// DepotDownloader on a file list.
pub struct Fetcher<'a> {
    pub tool: &'a Path,
    pub game: &'a Path,
    pub manifest: Option<String>,
    pub scratch: PathBuf,
    /// Lines fetched, for the report.
    pub fetched: Vec<String>,
}

impl Fetcher<'_> {
    /// The lines a fetch began and did not finish, from the game folder's journal.
    pub fn unfinished(&self) -> BTreeSet<String> {
        std::fs::read_to_string(self.game.join(JOURNAL)).map(|t| t.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default()
    }

    /// Fetches `lines`, and with them whatever an earlier fetch began and did not finish. A download that is killed
    /// leaves its files on disk at full size with holes in them, which nothing later can tell from whole ones by
    /// looking; so the lines are written to the journal before the downloader starts and struck from it when it
    /// succeeds, and a file that is fetched though it is there is checked against the manifest (`-validate`).
    pub fn fetch(&mut self, lines: &[String]) -> Result<()> {
        let left = self.unfinished();
        if lines.is_empty() && left.is_empty() {
            return Ok(());
        }
        let validate = !left.is_empty() || lines.iter().any(|l| self.game.join(l).is_file());
        let all: Vec<String> = left.iter().cloned().chain(lines.iter().filter(|l| !left.contains(*l)).cloned()).collect();
        let lines = &all[..];
        std::fs::create_dir_all(self.game).with_context(|| format!("creating {}", self.game.display()))?;
        std::fs::write(self.game.join(JOURNAL), lines.join("\n") + "\n")?;
        std::fs::create_dir_all(&self.scratch)?;
        let list = self.scratch.join("filelist.txt");
        std::fs::write(&list, lines.join("\n") + "\n")?;
        eprintln!(
            "setup: fetching {} file(s) from the CS2 depot{}{}",
            lines.len(),
            self.manifest.as_ref().map(|m| format!(" (manifest {m})")).unwrap_or_default(),
            if left.is_empty() { String::new() } else { format!(", {} of them left unfinished by an earlier run", left.len()) }
        );
        let mut command = Command::new(self.tool);
        command.args(["-app", APP, "-depot", DEPOT]);
        if let Some(m) = &self.manifest {
            command.args(["-manifest", m]);
        }
        if validate {
            command.arg("-validate");
        }
        let output = command
            .arg("-filelist")
            .arg(&list)
            .arg("-dir")
            .arg(self.game)
            .args(["-max-downloads", "24"])
            .current_dir(&self.scratch)
            .output()
            .with_context(|| format!("running {}", self.tool.display()))?;
        ensure!(output.status.success(), "{} exited {}: {}", self.tool.display(), output.status, String::from_utf8_lossy(&output.stdout).lines().rev().take(5).collect::<Vec<_>>().join(" / "));
        std::fs::remove_file(self.game.join(JOURNAL))?;
        self.fetched.extend(lines.iter().cloned());
        Ok(())
    }

    /// The `pak01` archives holding `entries` that the game folder lacks.
    pub fn archives(&mut self, pak: &Vpk, entries: &[String]) -> Result<usize> {
        let parts: BTreeSet<u16> = entries.iter().filter_map(|e| pak.entry(e)).filter(|e| e.length > 0 && e.archive != nades_source2::vpk::IN_DIRECTORY).map(|e| e.archive).filter(|&a| !pak.archive_path(a).is_file()).collect();
        let lines: Vec<String> = parts.iter().map(|p| format!("game/csgo/pak01_{p:03}.vpk")).collect();
        self.fetch(&lines)?;
        Ok(lines.len())
    }
}

/// What setup did.
#[derive(Debug, Default)]
pub struct Setup {
    pub fetched: Vec<String>,
    /// Per export round: files the CLI could not load, and of those how many `pak01` holds.
    pub rounds: Vec<(String, usize, usize)>,
}

fn compiled(path: &str) -> String {
    if path.ends_with("_c") { path.to_string() } else { format!("{path}_c") }
}

/// Fetches what `inputs.map` needs.
pub fn run(inputs: &Inputs, tool: &Path) -> Result<Setup> {
    let cli = inputs.cli().with_context(|| crate::no_cli(inputs))?;
    let bunx = inputs.bunx.as_deref().filter(|b| b.is_file()).context("setup runs the geometry export, which needs Bun's bunx (--bunx, NADES_SANDBOX_BUNX or [tools] bunx)")?;
    let scratch = inputs.work.join(format!(".setup-{}", inputs.map));
    let mut fetcher = Fetcher { tool, game: &inputs.game, manifest: manifest(&inputs.game), scratch: scratch.clone(), fetched: Vec::new() };
    let map = &inputs.map;
    let base: Vec<String> = ["game/csgo/gameinfo.gi", "game/core/gameinfo.gi", "game/csgo/pak01_dir.vpk"].iter().map(|s| s.to_string()).chain([format!("game/csgo/maps/{map}.vpk"), r"regex:^game/core/pak01_.*\.vpk$".to_string()]).collect();
    let missing_base: Vec<String> = base.iter().filter(|l| l.starts_with("regex:") || !inputs.game.join(l.as_str()).is_file()).cloned().collect();
    // the core archives' regex makes DepotDownloader check them; skip the call when everything else is there
    if missing_base.iter().any(|l| !l.starts_with("regex:")) {
        fetcher.fetch(&missing_base)?;
    }
    ensure!(inputs.vpk().is_file(), "{} is not in the depot's manifest", inputs.vpk().display());
    let pak = Vpk::open(&inputs.pak()).with_context(|| inputs.pak().display().to_string())?;
    // the 3D skybox's prefab, from the entity lump (pak: None so we don't try decompiling un-fetched sky/vpost assets yet)
    let read_lump = |pak: Option<&Vpk>| -> Result<lump::Lump> {
        let mut d = lump::Decompiler::new(cli, &std::env::temp_dir(), &format!("setup-{map}"))?;
        lump::read(&mut d, &lump::Game { maps: inputs.csgo().join("maps"), pak, pak_path: inputs.pak() }, map)
    };
    let first = read_lump(None)?;
    let prefab = match &first.entities {
        text if !text.is_empty() => {
            let blocks = lump::blocks(text);
            lump::classes(&blocks, "skybox_reference").into_iter().next().and_then(|r| lump::keyvalue(r, "targetmapname")).and_then(|v| v.trim_matches('"').strip_prefix("maps/")?.strip_suffix(".vmap").map(str::to_string))
        }
        _ => None,
    };
    if let Some(p) = &prefab
        && !inputs.map_vpk(p).is_file()
    {
        fetcher.fetch(&[format!("game/csgo/maps/{p}.vpk")])?;
    }
    let mut maps = vec![map.clone()];
    maps.extend(prefab.filter(|p| inputs.map_vpk(p).is_file()));
    // the export's rounds, pak01 unmounted
    let stage_dir = scratch.join("stage");
    let names: Vec<&str> = maps.iter().map(String::as_str).collect();
    let gameinfo = export::stage_with(&inputs.game, &stage_dir, &names, false)?;
    let staged_csgo = gameinfo.parent().expect("csgo").to_path_buf();
    let exporter = Exporter { cli, bunx, game: &inputs.game, work: scratch.join("work") };
    let mut done = Setup::default();
    let mut unpacked: BTreeSet<String> = BTreeSet::new();
    let mut layer_wanted = Vec::new();
    for (k, name) in maps.iter().enumerate() {
        let label = if k == 0 { map.clone() } else { format!("{map}.skybox") };
        for _ in 0..ROUNDS {
            let log = exporter.export(&gameinfo, name, &label)?;
            let missing = export::failed_to_load(&log);
            let wanted: Vec<String> = missing.iter().map(|p| compiled(p)).filter(|p| pak.entry(p).is_some() && !unpacked.contains(p)).collect();
            done.rounds.push((label.clone(), missing.len(), wanted.len()));
            if wanted.is_empty() {
                break;
            }
            fetcher.archives(&pak, &wanted)?;
            for entry in &wanted {
                let bytes = pak.read_checked(entry).with_context(|| format!("{entry} in pak01"))?;
                let target = staged_csgo.join(entry);
                std::fs::create_dir_all(target.parent().expect("a folder"))?;
                std::fs::write(&target, &bytes)?;
                unpacked.insert(entry.clone());
            }
        }
        layer_wanted.extend(export::layer_entries(&exporter.work.join(&label).join(format!("{label}.gltf")), &pak)?);
    }
    fetcher.archives(&pak, &layer_wanted)?;
    // the sky, the post-processing, the fog's sky and the effects
    let mut more: Vec<String> = crate::effects::FLIPBOOKS.iter().map(|n| format!("{}/{n}.vtex_c", crate::effects::FLIPBOOK_DIR)).chain([crate::effects::NOISE.to_string()]).collect();
    // the materials of the sky the game draws (the prefab's or the map's) and of the fog's sky, by name
    // plus any textures those materials name in their DATA block (s2v-CLI loads referenced textures when decompiling a .vmat_c)
    let mut sky_materials: Vec<String> = Vec::new();
    for material in [first.post.get("sky").and_then(|s| s.get("material")), first.post.get("fog").and_then(|f| f.get("sky")).and_then(|s| s.get("material"))].into_iter().flatten() {
        if let Some(m) = material.as_str() {
            let c = compiled(m);
            more.push(c.clone());
            sky_materials.push(c);
            if let Some(tex) = lump::sky_texture(None, m, &pak) {
                more.push(compiled(&tex));
            }
        }
    }
    let blocks = lump::blocks(&first.entities);
    for b in lump::classes(&blocks, "post_processing_volume") {
        more.extend(lump::keyvalue(b, "postprocessing").and_then(|v| lump::resource(v, ".vpost")).map(|r| compiled(&r)));
    }
    fetcher.archives(&pak, &more)?;
    // inspect each sky material's DATA block (no external dependency resolution) to fetch any cross-named sky texture
    let mut sky_deps = Vec::new();
    for mat in &sky_materials {
        if let Ok(out) = Command::new(cli).arg("-i").arg(inputs.pak()).args(["-f", mat, "-b", "DATA"]).current_dir(&scratch).output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut rest = text.as_ref();
            while let Some(at) = rest.find("resource:\"") {
                rest = &rest[at + "resource:\"".len()..];
                if let Some(end) = rest.find('"') {
                    let res = &rest[..end];
                    if res.ends_with(".vtex") {
                        sky_deps.push(compiled(res));
                    }
                    rest = &rest[end + 1..];
                }
            }
        }
    }
    fetcher.archives(&pak, &sky_deps)?;
    // the sky's texture, which its material names
    let second = read_lump(Some(&pak))?;
    if let Some(material) = second.post.get("sky").and_then(|s| s.get("material")).and_then(|m| m.as_str())
        && let Some(texture) = lump::sky_texture(second.sky_vmat.as_deref(), material, &pak)
    {
        fetcher.archives(&pak, &[compiled(&texture)])?;
    }
    done.fetched = fetcher.fetched;
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(done)
}

/// What the view models' setup did.
#[derive(Debug, Default)]
pub struct ViewModelSetup {
    /// The pack was whole already: nothing was fetched or built.
    pub already: bool,
    pub fetched: Vec<String>,
    /// Per export round: the pieces that did not export, and the archives their errors named.
    pub rounds: Vec<(usize, usize)>,
    pub size: u64,
    pub lines: Vec<String>,
}

/// Whether the pack at `out` reads and holds the arms, every pair of gloves and every item of `wanted`.
pub fn holds(out: &Path, wanted: &[(&str, &str, &str)]) -> bool {
    let Ok(models) = nades_pack::Pack::open(out).map_err(anyhow::Error::from).and_then(|p| Ok(p.view_models()?)) else { return false };
    crate::viewmodel::GLOVES.iter().all(|(name, _)| models.gloves.iter().any(|(n, _)| n == name)) && wanted.iter().all(|(name, _, _)| models.items.iter().any(|i| i.name == *name))
}

/// The `pak01_NNN.vpk` archives `text` names.
pub fn archives_named(text: &str) -> BTreeSet<String> {
    text.match_indices("pak01_").filter_map(|(at, _)| text.get(at..at + 13)).filter(|n| n[6..9].bytes().all(|b| b.is_ascii_digit()) && n.ends_with(".vpk")).map(str::to_string).collect()
}

/// The `pak01` archives in the game folder that do not hold what the index says: some entry's bytes fail its
/// CRC-32. An archive with holes, from a download that something cut short outside the journal's sight.
pub fn archives_damaged(pak: &Vpk) -> BTreeSet<String> {
    let mut whole: std::collections::BTreeMap<u16, bool> = std::collections::BTreeMap::new();
    for entry in pak.entries().iter().filter(|e| e.length > 0 && e.archive != nades_source2::vpk::IN_DIRECTORY) {
        let ok = whole.entry(entry.archive).or_insert_with(|| pak.archive_path(entry.archive).is_file());
        // an archive that is not there is not damaged, and one found damaged is not read further
        if *ok && pak.archive_path(entry.archive).is_file() {
            *ok = pak.read_checked(&entry.path).is_ok();
        }
    }
    whole.into_iter().filter(|&(a, ok)| !ok && pak.archive_path(a).is_file()).filter_map(|(a, _)| Some(pak.archive_path(a).file_name()?.to_string_lossy().into_owned())).collect()
}

/// `nades-pack setup viewmodel`: fetches what the first-person view models of `wanted` are made from and builds their
/// pack at `out`; `say` hears each step. Run again, it does what is left: nothing when the pack is whole, and after
/// a run that was killed, the fetch it was in ([`Fetcher::fetch`]'s journal) and then the rest.
///
/// 1. the game's index, `pak01_dir.vpk`;
/// 2. the archives holding the entries the index names for the models, the clips and the skeletons;
/// 3. rounds of the export (at most 8): the textures are named by the models' materials, which only an export
///    reads, and an export that lacks an archive names it; those are fetched and the pieces that failed tried again
///    (where an export fails and names none, every archive is checked against the index's checksums, and one
///    that reads wrong is fetched again);
/// 4. the pack, written beside itself and renamed, so it is there whole or not at all.
///
/// `docs/models/ViewmodelSetup.tla` is this as a state machine, checked: with the journal a run killed anywhere ends
/// in a whole pack when run again; without it, an archive killed mid-download fails every later export.
pub fn viewmodel(game: &Path, cli: &Path, tool: &Path, out: &Path, wanted: &[(&str, &str, &str)], say: &mut dyn FnMut(usize, String)) -> Result<ViewModelSetup> {
    let mut done = ViewModelSetup::default();
    if holds(out, wanted) {
        done.already = true;
        return Ok(done);
    }
    let scratch = std::env::temp_dir().join(format!("nades-setup-viewmodel-{}", std::process::id()));
    let mut fetcher = Fetcher { tool, game, manifest: manifest(game), scratch: scratch.clone(), fetched: Vec::new() };
    let index = "game/csgo/pak01_dir.vpk";
    let pak_path = game.join(index);
    let left = fetcher.unfinished().len();
    let there = pak_path.is_file();
    fetcher.fetch(&if there { vec![] } else { vec![index.to_string()] })?;
    ensure!(pak_path.is_file(), "{} is not in the depot's manifest", pak_path.display());
    say(1, match (there, left) {
        (true, 0) => "there".into(),
        (true, n) => format!("there; finished {n} file(s) an earlier run left half fetched"),
        (false, _) => "fetched".into(),
    });
    let pak = Vpk::open(&pak_path).with_context(|| pak_path.display().to_string())?;
    let entries = crate::viewmodel::entries(&pak, wanted);
    ensure!(!entries.is_empty(), "{} names none of the view models' files", pak_path.display());
    let fetched = fetcher.archives(&pak, &entries)?;
    say(2, format!("{} entries; {}", entries.len(), if fetched == 0 { "their archives are there".into() } else { format!("{fetched} archive(s) fetched") }));
    let mut builder = crate::viewmodel::Builder::new(cli, &pak_path, &std::env::temp_dir(), wanted);
    let pieces = 1 + crate::viewmodel::GLOVES.len() + wanted.len();
    let mut failed = Vec::new();
    for round in 1..=ROUNDS {
        failed = builder.round();
        // an export that lacks an archive names it; one that fails naming none may have read an archive with holes,
        // so every archive is checked against the index, and those that fail are fetched again
        let mut named: BTreeSet<String> = failed.iter().flat_map(|(_, why)| archives_named(why)).collect();
        let mut checked = false;
        if !failed.is_empty() && named.is_empty() {
            named = archives_damaged(&pak);
            checked = true;
        }
        done.rounds.push((failed.len(), named.len()));
        if failed.is_empty() {
            say(3, format!("round {round}: all {pieces} pieces exported"));
            break;
        }
        let next = if checked { format!("{} archive(s) read wrong and are fetched again", named.len()) } else { format!("the rest name {} archive(s) to fetch", named.len()) };
        say(3, format!("round {round}: {} of {pieces} pieces exported; {next}", pieces - failed.len()));
        if named.is_empty() {
            break;
        }
        fetcher.fetch(&named.iter().map(|n| format!("game/csgo/{n}")).collect::<Vec<_>>())?;
    }
    let _ = std::fs::remove_dir_all(&scratch);
    done.fetched = std::mem::take(&mut fetcher.fetched);
    if !failed.is_empty() {
        let list: Vec<String> = failed.iter().map(|(name, why)| format!("  {name}: {}", why.lines().take(3).collect::<Vec<_>>().join(" / "))).collect();
        anyhow::bail!("{} piece(s) did not export, so no pack was written (`nades-pack --viewmodel` builds one from what does export):\n{}", failed.len(), list.join("\n"));
    }
    let models = builder.finish()?;
    done.size = crate::viewmodel::write(out, &models, game)?;
    done.lines = crate::viewmodel::describe(&models);
    say(4, format!("{} ({:.0} MB)", out.display(), done.size as f64 / 1e6));
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exports_error_names_the_archives_it_lacks() {
        let text = "Failed to load materials/a.vmat_c: Could not find file '/g/game/csgo/pak01_043.vpk'. also pak01_dir.vpk, pak01_12.vpk and /g/pak01_107.vpk";
        assert_eq!(archives_named(text).into_iter().collect::<Vec<_>>(), ["pak01_043.vpk", "pak01_107.vpk"]);
    }

    /// A stand-in downloader: a script that writes each listed file, and fails while `fail` exists.
    #[cfg(unix)]
    #[test]
    fn a_fetch_that_failed_is_fetched_again_with_the_next_and_checked() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("nades-fetch-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = dir.join("game");
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("downloader");
        // args: -app A -depot D [-validate] -filelist F -dir G ...
        std::fs::write(&tool, format!("#!/bin/sh\necho \"$@\" >> {0}/calls\n[ -e {0}/fail ] && exit 1\nwhile [ \"$1\" != -filelist ]; do shift; done\nwhile read l; do mkdir -p \"$4/$(dirname $l)\"; echo whole > \"$4/$l\"; done < \"$2\"\n", dir.display())).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut fetcher = Fetcher { tool: &tool, game: &game, manifest: None, scratch: dir.join("scratch"), fetched: Vec::new() };
        std::fs::write(dir.join("fail"), "").unwrap();
        assert!(fetcher.fetch(&["a/one.vpk".to_string()]).is_err());
        assert_eq!(fetcher.unfinished().into_iter().collect::<Vec<_>>(), ["a/one.vpk"], "the journal keeps what the failed fetch began");
        std::fs::remove_file(dir.join("fail")).unwrap();
        // nothing new asked for: what was left is still fetched
        fetcher.fetch(&[]).unwrap();
        assert!(fetcher.unfinished().is_empty() && game.join("a/one.vpk").is_file());
        fetcher.fetch(&["a/two.vpk".to_string()]).unwrap();
        fetcher.fetch(&[]).unwrap();
        let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
        let calls: Vec<&str> = calls.lines().collect();
        assert_eq!(calls.len(), 3, "an empty fetch with an empty journal runs nothing: {calls:?}");
        assert!(!calls[0].contains("-validate") && calls[1].contains("-validate") && !calls[2].contains("-validate"), "{calls:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

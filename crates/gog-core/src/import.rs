//! Taking over games installed by the Windows GOG Galaxy client running
//! under Wine/Proton (e.g. set up on a Steam Deck with NonSteamLaunchers).
//!
//! Galaxy records each install in the prefix's registry
//! (`HKLM\Software\Wow6432Node\GOG.com\Games\<id>`: path, build id, version,
//! language). Importing a game leaves it where it is and makes it a
//! galaxy-rs install: it gets galaxy-rs's install record (so it can be
//! updated, verified and uninstalled), and it keeps running in Galaxy's
//! prefix with the same Proton, so its local saves, settings and installed
//! runtimes carry over and cloud saves sync from the same files.
//!
//! After importing, the Windows client shouldn't manage those games any
//! more: both would update the same files.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;
use crate::install::{self, InstallRecord, MARKER};
use crate::installed::{self, InstallSource, InstalledGame};
use crate::proton::{self, Runner, RunnerSettings};

/// A game the Windows Galaxy client installed in a prefix.
#[derive(Debug, Clone, Serialize)]
pub struct GalaxyGame {
    pub id: u64,
    pub name: String,
    /// The game's folder on this system.
    pub dir: PathBuf,
    pub build_id: String,
    pub version: String,
    /// `en-US`, …
    pub language: String,
    /// The Proton prefix (`compatdata/<appid>`; the Wine prefix is its `pfx`).
    pub compat_data: PathBuf,
    /// The Proton build the prefix was made with, if known.
    pub proton: Option<String>,
    /// Its folder is there (it may be on an SD card that isn't inserted).
    pub available: bool,
    /// Already taken over by galaxy-rs.
    pub imported: bool,
}

/// One `[Software\\Wow6432Node\\GOG.com\\Games\\<id>]` section.
#[derive(Debug, Default, PartialEq)]
struct RegGame {
    id: u64,
    name: String,
    path: String,
    build_id: String,
    version: String,
    lang_code: String,
}

/// Registry string values escape `\` and `"`.
fn unescape(v: &str) -> String {
    let mut out = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Galaxy's game entries in a Wine `system.reg`.
fn parse_registry(text: &str) -> Vec<RegGame> {
    const KEY: &str = "[Software\\\\Wow6432Node\\\\GOG.com\\\\Games\\\\";
    let mut games = Vec::new();
    let mut current: Option<RegGame> = None;
    for line in text.lines() {
        if line.starts_with('[') {
            if let Some(g) = current.take().filter(|g| !g.path.is_empty()) {
                games.push(g);
            }
            let id = line.strip_prefix(KEY).and_then(|r| r.split(']').next()).and_then(|id| id.parse().ok());
            current = id.map(|id| RegGame { id, ..Default::default() });
            continue;
        }
        let Some(game) = current.as_mut() else { continue };
        let Some((key, value)) = line.split_once("\"=\"") else { continue };
        // Older installers write the same values in upper case.
        let key = key.trim_start_matches('"').to_ascii_lowercase();
        let value = unescape(value.strip_suffix('"').unwrap_or(value));
        match key.as_str() {
            "gamename" => game.name = value,
            "path" => game.path = value,
            "buildid" => game.build_id = value,
            "ver" => game.version = value,
            "lang_code" => game.lang_code = value,
            _ => {}
        }
    }
    if let Some(g) = current.filter(|g| !g.path.is_empty()) {
        games.push(g);
    }
    games
}

/// `C:\Program Files (x86)\GOG Galaxy\Games\X` inside a prefix, through its
/// drive mappings (`dosdevices/c:` → `drive_c`, `d:` → an SD card…).
fn windows_path(pfx: &Path, path: &str) -> Option<PathBuf> {
    let (drive, rest) = path.split_once(':')?;
    let mut out = pfx.join("dosdevices").join(format!("{}:", drive.to_ascii_lowercase()));
    for part in rest.split(['\\', '/']).filter(|p| !p.is_empty() && *p != "." && *p != "..") {
        out.push(part);
    }
    Some(out)
}

/// Every Proton prefix Steam has made, across all Steam libraries.
fn compat_data_dirs() -> Vec<PathBuf> {
    let mut libs: Vec<PathBuf> = Vec::new();
    for root in proton::steam_roots() {
        libs.push(root.join("steamapps"));
        if let Ok(vdf) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            for line in vdf.lines() {
                let parts: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
                if let ["path", p] = parts.as_slice() {
                    libs.push(Path::new(p).join("steamapps"));
                }
            }
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for lib in libs {
        for entry in std::fs::read_dir(lib.join("compatdata")).into_iter().flatten().flatten() {
            // NonSteamLaunchers links a named folder to the numbered one.
            if let Ok(dir) = entry.path().canonicalize() {
                if dir.join("pfx/system.reg").is_file() && !out.contains(&dir) {
                    out.push(dir);
                }
            }
        }
    }
    out
}

/// Games installed by Windows Galaxy in any Proton prefix on this system.
pub async fn find_galaxy_games() -> Result<Vec<GalaxyGame>> {
    let taken: BTreeSet<PathBuf> = store_installs().await;
    let mut found: Vec<GalaxyGame> = Vec::new();
    for compat in compat_data_dirs() {
        let pfx = compat.join("pfx");
        let Ok(reg) = std::fs::read_to_string(pfx.join("system.reg")) else { continue };
        let proton = std::fs::read_to_string(compat.join("version")).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        for entry in parse_registry(&reg) {
            let Some(dir) = windows_path(&pfx, &entry.path) else { continue };
            // Show `…/pfx/drive_c/…`, not the `dosdevices/c:` link it goes through.
            let dir = dir.canonicalize().unwrap_or(dir);
            // DLC have their own entries; only base games (and each once).
            let installed = installed::read_install(&dir, InstallSource::Manual);
            let available = dir.is_dir();
            if installed.as_ref().is_some_and(|g| g.id != entry.id) || (available && installed.is_none()) {
                continue;
            }
            if found.iter().any(|g| g.id == entry.id) {
                continue;
            }
            let imported = taken.contains(&dir)
                || install::read_record(&dir).is_some_and(|r| r.product_id == entry.id);
            found.push(GalaxyGame {
                id: entry.id,
                name: installed.map(|g| g.name).unwrap_or(entry.name),
                dir,
                build_id: entry.build_id,
                version: entry.version,
                language: if entry.lang_code.is_empty() { "en-US".into() } else { entry.lang_code },
                compat_data: compat.clone(),
                proton: proton.clone(),
                available,
                imported,
            });
        }
    }
    found.sort_by_key(|g| g.name.to_lowercase());
    Ok(found)
}

async fn store_installs() -> BTreeSet<PathBuf> {
    crate::store::load_manual_installs().await.unwrap_or_default().into_iter().collect()
}

/// Take over a game installed by Windows Galaxy (see the module docs).
pub async fn import(http: &reqwest::Client, game: &GalaxyGame) -> Result<InstalledGame> {
    if !game.available {
        return Err(crate::Error::NotConnected(game.name.clone(), game.dir.clone()));
    }
    // The build, for its redistributables (already installed by Galaxy, so
    // they aren't run again). Older installers record only a version name,
    // which identifies the build too. Offline, this is looked up later.
    let wanted = if game.build_id.is_empty() { &game.version } else { &game.build_id };
    let plan = install::plan_for_build(http, game.id, wanted, &Default::default(), &game.language).await.ok();
    let dependencies = plan.as_ref().map(|p| p.dependencies.clone());
    // Unknown build: the next update brings it to the newest one, checking
    // what's on disk like a repair.
    let build_id = match (&plan, game.build_id.is_empty()) {
        (Some(p), true) => p.build_id.clone(),
        _ => game.build_id.clone(),
    };
    let record = InstallRecord {
        product_id: game.id,
        build_id,
        version: if game.version.is_empty() { game.build_id.clone() } else { game.version.clone() },
        language: game.language.clone(),
        installed_at: chrono::Utc::now(),
        dependencies: dependencies.clone(),
        dlc: Vec::new(),
        imported: true,
    };
    tokio::fs::write(game.dir.join(MARKER), serde_json::to_vec_pretty(&record)?).await?;

    // Keep running it in Galaxy's prefix, with the Proton that made it.
    let mut settings = RunnerSettings::load().await?;
    settings.prefixes.insert(game.id, game.compat_data.clone());
    let runner = game
        .proton
        .as_ref()
        .filter(|name| proton::find_protons().iter().any(|p| &p.name == *name))
        .map(|name| Runner::Proton { name: name.clone() });
    settings.set_game(game.id, runner);
    settings.save().await?;

    if let Some(deps) = dependencies {
        crate::redist::mark_installed(&game.compat_data, &deps).await?;
    }
    installed::add_manual_install(&game.dir)
        .await?
        .ok_or_else(|| crate::Error::NoGameInfo(game.dir.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REG: &str = r#"WINE REGISTRY Version 2

[Software\\Wow6432Node\\GOG.com\\Games\\1207659037] 1743476895
#time=1dba2b34f9a9ef8
"BUILDID"="58459452021155541"
"gameName"="Alan Wake"
"lang_code"="en-US"
"path"="C:\\Program Files (x86)\\GOG Galaxy\\Games\\Alan Wake"
"ver"="1.1_music_lang_fix"

[Software\\Wow6432Node\\GOG.com\\Games\\5] 1
"GAMENAME"="Say \"Hi\""
"PATH"="D:\\Games\\Hi"
"VER"="2.0.0.2"

[Software\\Wow6432Node\\GOG.com] 1
"something"="else"
"#;

    #[test]
    fn reads_galaxy_registry_entries() {
        let games = parse_registry(REG);
        assert_eq!(games.len(), 2);
        assert_eq!(
            games[0],
            RegGame {
                id: 1207659037,
                name: "Alan Wake".into(),
                path: r"C:\Program Files (x86)\GOG Galaxy\Games\Alan Wake".into(),
                build_id: "58459452021155541".into(),
                version: "1.1_music_lang_fix".into(),
                lang_code: "en-US".into(),
            }
        );
        assert_eq!(games[1].name, r#"Say "Hi""#);
        assert_eq!(games[1].version, "2.0.0.2");
    }

    #[test]
    fn maps_windows_paths_through_drives() {
        let pfx = Path::new("/c/pfx");
        assert_eq!(
            windows_path(pfx, r"C:\Program Files (x86)\GOG Galaxy\Games\X").unwrap(),
            Path::new("/c/pfx/dosdevices/c:/Program Files (x86)/GOG Galaxy/Games/X")
        );
        assert_eq!(windows_path(pfx, r"D:\Games\..\Hi").unwrap(), Path::new("/c/pfx/dosdevices/d:/Games/Hi"));
        assert!(windows_path(pfx, "no drive").is_none());
    }
}

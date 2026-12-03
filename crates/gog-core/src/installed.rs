//! Locally installed games.
//!
//! Every GOG install contains a `goggame-<id>.info` JSON file with the game's
//! Galaxy client id and launch tasks. We find installs from:
//! - the Windows registry (games installed by GOG Galaxy or offline installers),
//! - folders the user added by hand (the only source on Linux for now).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::store;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledGame {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    /// Galaxy client id; identifies the game's cloud-save storage.
    pub client_id: Option<String>,
    pub play_tasks: Vec<PlayTask>,
    pub source: InstallSource,
    /// Installed by galaxy-rs (so it can be uninstalled from here).
    #[serde(default)]
    pub managed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallSource {
    Registry,
    Manual,
    /// Found in one of the game locations.
    Library,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayTask {
    pub name: String,
    /// Relative to the install folder.
    pub path: String,
    pub arguments: Option<String>,
    pub working_dir: Option<String>,
    pub is_primary: bool,
}

impl InstalledGame {
    pub fn primary_task(&self) -> Option<&PlayTask> {
        self.play_tasks
            .iter()
            .find(|t| t.is_primary)
            .or_else(|| self.play_tasks.first())
    }

    /// Whether the primary task is a Windows program (needs Wine/Proton on Linux).
    pub fn is_windows_build(&self) -> bool {
        self.primary_task().is_some_and(|t| {
            let p = t.path.to_ascii_lowercase();
            p.ends_with(".exe") || p.ends_with(".bat") || p.ends_with(".lnk")
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InfoFile {
    game_id: String,
    #[serde(default)]
    root_game_id: Option<String>,
    name: String,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    play_tasks: Vec<RawTask>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTask {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    working_dir: Option<String>,
    #[serde(default)]
    is_primary: bool,
    #[serde(default)]
    is_hidden: bool,
}

/// Read the base game's info file from an install folder. DLC info files are skipped.
pub fn read_install(dir: &Path, source: InstallSource) -> Option<InstalledGame> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if !(file_name.starts_with("goggame-") && file_name.ends_with(".info")) {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else { continue };
        // Some info files start with a UTF-8 BOM.
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let Ok(info) = serde_json::from_slice::<InfoFile>(bytes) else { continue };
        if info.root_game_id.as_deref().is_some_and(|root| root != info.game_id) {
            continue;
        }
        let Ok(id) = info.game_id.parse() else { continue };
        let play_tasks = info
            .play_tasks
            .into_iter()
            .filter(|t| t.kind == "FileTask" && !t.is_hidden)
            .filter_map(|t| {
                Some(PlayTask {
                    name: t.name,
                    path: t.path?,
                    arguments: t.arguments,
                    working_dir: t.working_dir,
                    is_primary: t.is_primary,
                })
            })
            .collect();
        return Some(InstalledGame {
            id,
            name: info.name,
            path: dir.to_path_buf(),
            client_id: info.client_id,
            play_tasks,
            source,
            managed: dir.join(crate::install::MARKER).is_file(),
        });
    }
    None
}

/// All installed games we can find, deduplicated by product id.
pub async fn installed_games() -> Result<Vec<InstalledGame>> {
    let mut games: Vec<InstalledGame> = Vec::new();
    let mut add = |g: InstalledGame| {
        if !games.iter().any(|x| x.id == g.id) {
            games.push(g);
        }
    };
    for dir in registry_install_dirs() {
        if let Some(g) = read_install(&dir, InstallSource::Registry) {
            add(g);
        }
    }
    for dir in store::load_manual_installs().await? {
        if let Some(g) = read_install(&dir, InstallSource::Manual) {
            add(g);
        }
    }
    // Games in any location, e.g. already on an SD card.
    for lib in crate::libraries::libraries().await?.into_iter().filter(|l| l.available) {
        for dir in crate::libraries::scan(&lib.path) {
            if let Some(g) = read_install(&dir, InstallSource::Library) {
                add(g);
            }
        }
    }
    games.sort_by_key(|g| g.name.to_lowercase());
    // Remember names, to list games whose card or drive is later missing.
    let seen: Vec<(PathBuf, u64, String)> = games
        .iter()
        .filter(|g| g.source != InstallSource::Registry)
        .map(|g| (g.path.clone(), g.id, g.name.clone()))
        .collect();
    let _ = crate::libraries::remember(&seen).await;
    Ok(games)
}

pub async fn find_installed(id: u64) -> Result<Option<InstalledGame>> {
    Ok(installed_games().await?.into_iter().find(|g| g.id == id))
}

/// Register a folder that contains a GOG game. Returns the game found there.
pub async fn add_manual_install(dir: &Path) -> Result<Option<InstalledGame>> {
    let Some(game) = read_install(dir, InstallSource::Manual) else {
        return Ok(None);
    };
    let mut dirs = store::load_manual_installs().await?;
    if !dirs.iter().any(|d| crate::libraries::same_path(d, dir)) {
        dirs.push(dir.to_path_buf());
        store::save_manual_installs(&dirs).await?;
    }
    Ok(Some(game))
}

/// Forget a folder added with [`add_manual_install`].
pub async fn remove_manual_install(dir: &Path) -> Result<()> {
    let mut dirs = store::load_manual_installs().await?;
    dirs.retain(|d| !crate::libraries::same_path(d, dir));
    store::save_manual_installs(&dirs).await
}

#[cfg(windows)]
fn registry_install_dirs() -> Vec<PathBuf> {
    use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};

    let Ok(games) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\WOW6432Node\GOG.com\Games") else {
        return Vec::new();
    };
    games
        .enum_keys()
        .flatten()
        .filter_map(|k| games.open_subkey(k).ok())
        .filter_map(|k| k.get_value::<String, _>("path").ok())
        .map(PathBuf::from)
        .collect()
}

#[cfg(not(windows))]
fn registry_install_dirs() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_info_file_and_skips_dlc() {
        let dir = std::env::temp_dir().join(format!("galaxy-rs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("goggame-2.info"),
            r#"{"gameId":"2","rootGameId":"1","name":"Some DLC","playTasks":[]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("goggame-1.info"),
            "\u{feff}".to_owned()
                + r#"{"gameId":"1","rootGameId":"1","name":"Game","clientId":"42",
                "playTasks":[
                  {"type":"FileTask","path":"launcher.exe","isPrimary":true,"name":"Game"},
                  {"type":"FileTask","path":"game.exe","isHidden":true,"name":"Game"},
                  {"type":"URLTask","link":"http://x","name":"Support"}]}"#,
        )
        .unwrap();
        let game = read_install(&dir, InstallSource::Manual).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(game.id, 1);
        assert_eq!(game.client_id.as_deref(), Some("42"));
        assert_eq!(game.play_tasks.len(), 1);
        assert_eq!(game.primary_task().unwrap().path, "launcher.exe");
    }
}

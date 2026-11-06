//! On-disk persistence (config dir, e.g. `%APPDATA%\galaxy-rs` or `~/.config/galaxy-rs`).

use std::path::PathBuf;

use crate::auth::Tokens;
use crate::error::{Error, Result};

pub fn config_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir().ok_or(Error::NoConfigDir)?.join("galaxy-rs"))
}

/// Larger per-user data (e.g. `~/.local/share/galaxy-rs`): Wine/Proton prefixes.
pub fn data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir().ok_or(Error::NoConfigDir)?.join("galaxy-rs"))
}

fn tokens_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("auth.json"))
}

pub async fn load_tokens() -> Result<Option<Tokens>> {
    read_json(&tokens_path()?).await
}

pub async fn save_tokens(tokens: &Tokens) -> Result<()> {
    write_json(&tokens_path()?, tokens).await
}

async fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<Option<T>> {
    match tokio::fs::read(path).await {
        // Tolerate a UTF-8 BOM in case the file was edited by hand (e.g. PowerShell 5).
        Ok(bytes) => Ok(Some(serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn write_json<T: serde::Serialize>(path: &std::path::Path, value: &T) -> Result<()> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    tokio::fs::write(path, serde_json::to_vec_pretty(value)?).await?;
    Ok(())
}

pub async fn load_manual_installs() -> Result<Vec<PathBuf>> {
    Ok(read_json(&config_dir()?.join("installs.json")).await?.unwrap_or_default())
}

pub async fn save_manual_installs(dirs: &[PathBuf]) -> Result<()> {
    write_json(&config_dir()?.join("installs.json"), &dirs).await
}

/// General app settings.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    /// Where new games are installed (default `~/Games/GOG`).
    #[serde(default)]
    pub install_root: Option<PathBuf>,
    /// Update games by themselves (default) rather than only telling the user.
    #[serde(default)]
    pub auto_update: Option<bool>,
    /// Desktop notifications about game updates (default on).
    #[serde(default)]
    pub notifications: Option<bool>,
    /// Other game locations besides `install_root` (SD cards, other drives).
    #[serde(default)]
    pub libraries: Vec<PathBuf>,
}

pub async fn load_settings() -> Result<Settings> {
    Ok(read_json(&config_dir()?.join("settings.json")).await?.unwrap_or_default())
}

pub async fn save_settings(settings: &Settings) -> Result<()> {
    write_json(&config_dir()?.join("settings.json"), settings).await
}

pub async fn load_runner_settings() -> Result<Option<crate::proton::RunnerSettings>> {
    read_json(&config_dir()?.join("runners.json")).await
}

pub async fn save_runner_settings(settings: &crate::proton::RunnerSettings) -> Result<()> {
    write_json(&config_dir()?.join("runners.json"), settings).await
}

/// Game folders seen, with their id and name (see `libraries::missing_games`).
pub async fn load_known_games() -> Result<Option<std::collections::BTreeMap<PathBuf, crate::libraries::KnownGame>>> {
    read_json(&config_dir()?.join("known-games.json")).await
}

pub async fn save_known_games(known: &std::collections::BTreeMap<PathBuf, crate::libraries::KnownGame>) -> Result<()> {
    write_json(&config_dir()?.join("known-games.json"), known).await
}

/// GOG product id -> umu database id (None: not in the database).
pub async fn load_umu_cache() -> Result<Option<std::collections::HashMap<u64, Option<String>>>> {
    read_json(&config_dir()?.join("umu.json")).await
}

pub async fn save_umu_cache(cache: &std::collections::HashMap<u64, Option<String>>) -> Result<()> {
    write_json(&config_dir()?.join("umu.json"), cache).await
}

fn sync_state_path(product_id: u64) -> Result<PathBuf> {
    Ok(config_dir()?.join("saves").join(format!("{product_id}.json")))
}

pub async fn load_sync_state(product_id: u64) -> Result<crate::saves::SyncState> {
    Ok(read_json(&sync_state_path(product_id)?).await?.unwrap_or_default())
}

pub async fn save_sync_state(product_id: u64, state: &crate::saves::SyncState) -> Result<()> {
    write_json(&sync_state_path(product_id)?, state).await
}

/// Forget a game's save-sync snapshot (its next sync is a first sync).
pub async fn clear_sync_state(product_id: u64) -> Result<()> {
    match tokio::fs::remove_file(sync_state_path(product_id)?).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Where local save files are copied before being overwritten or deleted.
pub fn save_backup_dir(product_id: u64) -> Result<PathBuf> {
    Ok(config_dir()?.join("saves").join("backups").join(product_id.to_string()))
}

pub async fn clear_tokens() -> Result<()> {
    match tokio::fs::remove_file(tokens_path()?).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

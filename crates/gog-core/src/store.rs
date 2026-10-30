//! On-disk persistence (config dir, e.g. `%APPDATA%\galaxy-rs` or `~/.config/galaxy-rs`).

use std::path::PathBuf;

use crate::auth::Tokens;
use crate::error::{Error, Result};

pub fn config_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir().ok_or(Error::NoConfigDir)?.join("galaxy-rs"))
}

fn tokens_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("auth.json"))
}

pub async fn load_tokens() -> Result<Option<Tokens>> {
    match tokio::fs::read(tokens_path()?).await {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub async fn save_tokens(tokens: &Tokens) -> Result<()> {
    let path = tokens_path()?;
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    tokio::fs::write(&path, serde_json::to_vec_pretty(tokens)?).await?;
    Ok(())
}

pub async fn clear_tokens() -> Result<()> {
    match tokio::fs::remove_file(tokens_path()?).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

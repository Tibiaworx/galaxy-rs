//! Downloading GE-Proton, for systems with no Proton (no Steam) or Wine.
//!
//! Releases come from GitHub (GloriousEggroll/proton-ge-custom): a
//! `GE-ProtonX-Y.tar.gz` and its `.sha512sum`. The archive is checked against
//! that sum, unpacked next to its final place and moved in, so a failed or
//! cancelled download never leaves a half-unpacked Proton behind. If Steam is
//! installed, the build is also linked into Steam's `compatibilitytools.d`,
//! so Steam can use it too.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use tokio::io::AsyncWriteExt;

use crate::error::{check, Error, Result};
use crate::install::Progress;
use crate::proton::{self, managed_dir, ProtonVersion};

const LATEST: &str = "https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases/latest";

#[derive(Debug, Clone, Serialize)]
pub struct Release {
    /// e.g. `GE-Proton10-25`.
    pub name: String,
    pub size: u64,
    pub published: String,
    #[serde(skip)]
    archive_url: String,
    #[serde(skip)]
    sum_url: Option<String>,
    #[serde(skip)]
    file_name: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    published_at: String,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// The newest GE-Proton release.
pub async fn latest(http: &reqwest::Client) -> Result<Release> {
    let rel: GhRelease = check(http.get(LATEST).header("Accept", "application/vnd.github+json").send().await?)
        .await?
        .json()
        .await?;
    let archive = pick_archive(&rel.assets, std::env::consts::ARCH)
        .ok_or_else(|| Error::Api { status: 404, body: format!("no {} archive in release {}", std::env::consts::ARCH, rel.tag_name) })?;
    // The checksum file named after that archive.
    let sum_name = format!("{}.sha512sum", archive.name.trim_end_matches(".tar.gz"));
    let sum = rel.assets.iter().find(|a| a.name == sum_name);
    Ok(Release {
        name: rel.tag_name.clone(),
        size: archive.size,
        published: rel.published_at,
        archive_url: archive.browser_download_url.clone(),
        sum_url: sum.map(|a| a.browser_download_url.clone()),
        file_name: archive.name.clone(),
    })
}

/// The archive for this machine: releases also carry ARM builds
/// (`GE-ProtonX-Y-aarch64.tar.gz`) next to the x86_64 one (`GE-ProtonX-Y.tar.gz`).
fn pick_archive<'a>(assets: &'a [GhAsset], arch: &str) -> Option<&'a GhAsset> {
    let archives = assets.iter().filter(|a| a.name.ends_with(".tar.gz"));
    let mut candidates = archives.filter(|a| {
        let arm = a.name.contains("aarch64") || a.name.contains("arm64");
        if arch == "aarch64" { arm } else { !arm }
    });
    candidates.next()
}

/// Download, check and unpack a release into galaxy-rs's Proton folder.
/// `progress` gets bytes downloaded; `cancel` stops it (nothing is kept).
pub async fn install(
    http: &reqwest::Client,
    release: &Release,
    progress: impl Fn(Progress) + Send + Sync,
    cancel: Arc<AtomicBool>,
) -> Result<ProtonVersion> {
    let dir = managed_dir()?;
    tokio::fs::create_dir_all(&dir).await?;
    let work = dir.join(format!(".download-{}", release.name));
    let _ = tokio::fs::remove_dir_all(&work).await;
    tokio::fs::create_dir_all(&work).await?;
    let result = download_and_unpack(http, release, &dir, &work, &progress, &cancel).await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    let path = result?;
    link_into_steam(&path, &release.name);
    proton::find_protons()
        .into_iter()
        .find(|p| p.path == path)
        .ok_or_else(|| Error::ProtonNotFound(release.name.clone()))
}

async fn download_and_unpack(
    http: &reqwest::Client,
    release: &Release,
    dir: &Path,
    work: &Path,
    progress: &(impl Fn(Progress) + Send + Sync),
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let expected = match &release.sum_url {
        Some(url) => {
            let text = check(http.get(url).send().await?).await?.text().await?;
            Some(text.split_whitespace().next().unwrap_or_default().to_ascii_lowercase())
        }
        None => None,
    };

    let archive = work.join(&release.file_name);
    let resp = check(http.get(&release.archive_url).send().await?).await?;
    let total = resp.content_length().unwrap_or(release.size);
    let mut out = tokio::fs::File::create(&archive).await?;
    let mut hash = Sha512::new();
    let mut done = 0u64;
    let mut last = Instant::now() - Duration::from_secs(1);
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let chunk = chunk?;
        hash.update(&chunk);
        out.write_all(&chunk).await?;
        done += chunk.len() as u64;
        if last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            progress(Progress { done, total, files_done: 0, files_total: 1 });
        }
    }
    out.flush().await?;
    drop(out);
    progress(Progress { done, total, files_done: 1, files_total: 1 });

    if let Some(expected) = expected {
        let got = format!("{:x}", hash.finalize());
        if got != expected {
            return Err(Error::Corrupt(release.file_name.clone()));
        }
    }

    // Unpack beside the final place, then move the one top-level folder in.
    let unpacked = work.join("unpacked");
    let (a, u) = (archive.clone(), unpacked.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        std::fs::create_dir_all(&u)?;
        let file = std::fs::File::open(&a)?;
        // `unpack` refuses entries that would land outside the folder.
        tar::Archive::new(flate2::read::GzDecoder::new(file)).unpack(&u)?;
        Ok(())
    })
    .await
    .map_err(|e| Error::Io(std::io::Error::other(e)))??;
    let mut tops = std::fs::read_dir(&unpacked)?.flatten().map(|e| e.path()).filter(|p| p.is_dir());
    let top = tops.next().filter(|t| t.join("proton").is_file()).ok_or_else(|| Error::Corrupt(release.file_name.clone()))?;
    let name = top.file_name().map(|n| n.to_owned()).unwrap_or_else(|| release.name.clone().into());
    let target = dir.join(&name);
    if target.exists() {
        tokio::fs::remove_dir_all(&target).await?;
    }
    tokio::fs::rename(&top, &target).await?;
    Ok(target)
}

/// Steam's folder for extra compatibility tools, if Steam is installed.
fn steam_tools_dir() -> Option<PathBuf> {
    proton::steam_roots().into_iter().next().map(|r| r.join("compatibilitytools.d"))
}

/// Let Steam see a downloaded build too (best effort).
fn link_into_steam(path: &Path, name: &str) {
    #[cfg(unix)]
    if let Some(tools) = steam_tools_dir() {
        let link = tools.join(name);
        if !link.exists() && std::fs::create_dir_all(&tools).is_ok() {
            let _ = std::os::unix::fs::symlink(path, link);
        }
    }
    #[cfg(not(unix))]
    let _ = (path, name);
}

/// Delete a Proton build galaxy-rs downloaded (and its link in Steam).
pub async fn remove(name: &str) -> Result<()> {
    let version = proton::find_protons()
        .into_iter()
        .find(|p| p.name == name && p.managed)
        .ok_or_else(|| Error::ProtonNotFound(name.to_owned()))?;
    if let Some(link) = steam_tools_dir().map(|t| t.join(name)) {
        if std::fs::read_link(&link).is_ok_and(|t| t == version.path) {
            let _ = std::fs::remove_file(link);
        }
    }
    tokio::fs::remove_dir_all(&version.path).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_github_releases() {
        let json = r#"{"tag_name":"GE-Proton10-25","published_at":"2026-10-01T00:00:00Z","assets":[
            {"name":"GE-Proton10-25.sha512sum","size":150,"browser_download_url":"https://x/s"},
            {"name":"GE-Proton10-25-aarch64.tar.gz","size":480000000,"browser_download_url":"https://x/arm"},
            {"name":"GE-Proton10-25-aarch64.sha512sum","size":150,"browser_download_url":"https://x/arms"},
            {"name":"GE-Proton10-25.tar.gz","size":500000000,"browser_download_url":"https://x/a"}]}"#;
        let rel: GhRelease = serde_json::from_str(json).unwrap();
        let archive = pick_archive(&rel.assets, "x86_64").unwrap();
        assert_eq!(archive.name, "GE-Proton10-25.tar.gz");
        assert_eq!(archive.size, 500_000_000);
        assert_eq!(pick_archive(&rel.assets, "aarch64").unwrap().name, "GE-Proton10-25-aarch64.tar.gz");
    }
}

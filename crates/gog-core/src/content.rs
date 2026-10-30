//! GOG content system (builds and their manifests).

use std::io::Read;

use serde::Deserialize;

use crate::error::{check, Error, Result};

const CONTENT_SYSTEM: &str = "https://content-system.gog.com";

/// A game's own OAuth client. Its tokens are what cloud storage accepts.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameCredentials {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize)]
struct BuildList {
    items: Vec<Build>,
}

#[derive(Deserialize)]
struct Build {
    link: String,
}

/// Read the client id/secret from the newest Windows v2 build manifest.
/// (Cloud saves only exist for Windows/macOS builds; on Linux we run the Windows build.)
pub async fn game_credentials(http: &reqwest::Client, product_id: u64) -> Result<GameCredentials> {
    let url = format!("{CONTENT_SYSTEM}/products/{product_id}/os/windows/builds?generation=2");
    let builds: BuildList = check(http.get(url).send().await?).await?.json().await?;
    let build = builds.items.into_iter().next().ok_or(Error::NoBuild(product_id))?;

    let compressed = check(http.get(&build.link).send().await?).await?.bytes().await?;
    // v2 manifests are zlib-compressed JSON.
    let mut json = Vec::new();
    flate2::read::ZlibDecoder::new(&compressed[..]).read_to_end(&mut json)?;
    Ok(serde_json::from_slice(&json)?)
}

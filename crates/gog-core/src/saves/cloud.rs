//! GOG cloud storage (cloudstorage.gog.com).
//!
//! Files live at `/v1/<user id>/<game client id>/<location name>/<relative path>`.
//! Galaxy uploads them gzip-compressed (`Content-Encoding: gzip`); the listed
//! `hash` is the MD5 of the stored (compressed) bytes.

use std::io::{Read, Write};

use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::header::{ACCEPT, CONTENT_ENCODING, USER_AGENT};
use serde::Deserialize;
use url::Url;

use crate::error::{check, Result};

const CLOUD_STORAGE: &str = "https://cloudstorage.gog.com/v1";
/// Cloud storage expects requests to come from Galaxy's communication service.
const GALAXY_AGENT: &str =
    "GOGGalaxyCommunicationService/2.0.13.27 (Windows_32bit) dont_sync_marker/true installation_source/gog";
const LOCAL_MODIFIED: &str = "X-Object-Meta-LocalLastModified";

#[derive(Debug, Clone, Deserialize)]
pub struct CloudFile {
    pub name: String,
    pub hash: String,
    #[serde(default)]
    pub last_modified: Option<String>,
}

#[derive(Clone)]
pub struct CloudStorage {
    http: reqwest::Client,
    base: Url,
    token: String,
}

/// A downloaded file, already decompressed.
pub struct Downloaded {
    pub data: Vec<u8>,
    pub modified: Option<DateTime<Utc>>,
}

impl CloudStorage {
    pub fn new(http: reqwest::Client, user_id: &str, client_id: &str, token: String) -> Self {
        let mut base = Url::parse(CLOUD_STORAGE).expect("static URL is valid");
        base.path_segments_mut().expect("https URL").push(user_id).push(client_id);
        Self { http, base, token }
    }

    fn file_url(&self, name: &str) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut().expect("https URL").extend(name.split('/'));
        url
    }

    fn request(&self, method: reqwest::Method, url: Url) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .bearer_auth(&self.token)
            .header(USER_AGENT, GALAXY_AGENT)
            .header("X-Object-Meta-User-Agent", GALAXY_AGENT)
    }

    pub async fn list(&self) -> Result<Vec<CloudFile>> {
        let resp = self
            .request(reqwest::Method::GET, self.base.clone())
            .header(ACCEPT, "application/json")
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        Ok(check(resp).await?.json().await?)
    }

    pub async fn download(&self, name: &str) -> Result<Downloaded> {
        let resp = check(self.request(reqwest::Method::GET, self.file_url(name)).send().await?).await?;
        let gzipped = resp
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let modified = resp
            .headers()
            .get(LOCAL_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_time);
        let body = resp.bytes().await?;
        let data = if gzipped { gunzip(&body)? } else { body.to_vec() };
        Ok(Downloaded { data, modified })
    }

    /// Upload `data` (uncompressed). Returns the cloud hash of the stored object.
    pub async fn upload(&self, name: &str, data: &[u8], modified: DateTime<Utc>) -> Result<String> {
        let compressed = gzip(data)?;
        let hash = format!("{:x}", md5::compute(&compressed));
        let resp = self
            .request(reqwest::Method::PUT, self.file_url(name))
            .header(CONTENT_ENCODING, "gzip")
            .header("Etag", &hash)
            .header(LOCAL_MODIFIED, modified.to_rfc3339_opts(SecondsFormat::Secs, false))
            .body(compressed)
            .send()
            .await?;
        check(resp).await?;
        Ok(hash)
    }

    pub async fn delete(&self, name: &str) -> Result<()> {
        let resp = self.request(reqwest::Method::DELETE, self.file_url(name)).send().await?;
        if resp.status() != reqwest::StatusCode::NOT_FOUND {
            check(resp).await?;
        }
        Ok(())
    }
}

pub(crate) fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

fn gzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut enc = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::new(6));
    enc.write_all(data)?;
    enc.finish()
}

fn gunzip(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_round_trip() {
        let data = b"save data ".repeat(100);
        assert_eq!(gunzip(&gzip(&data).unwrap()).unwrap(), data);
    }

    #[test]
    fn encodes_object_paths() {
        let http = reqwest::Client::new();
        let cloud = CloudStorage::new(http, "1", "2", String::new());
        assert_eq!(
            cloud.file_url("saves/My Save #1.sav").as_str(),
            "https://cloudstorage.gog.com/v1/1/2/saves/My%20Save%20%231.sav"
        );
    }
}

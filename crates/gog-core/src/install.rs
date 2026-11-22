//! Downloading and installing games from GOG's content system (v2 builds),
//! the way Galaxy does it.
//!
//! 1. `content-system.gog.com/products/<id>/os/windows/builds?generation=2`
//!    lists builds, newest first. We take the newest one not on a beta branch.
//! 2. Its manifest (zlib JSON) lists depots: one per product (base game, DLCs)
//!    and language, plus small "GOG depots" holding the `goggame-<id>.info`
//!    file that says how to launch the game.
//! 3. Each depot manifest lists files, each made of chunks of up to 10 MiB.
//!    Chunks are stored zlib-compressed on GOG's CDN under their compressed
//!    MD5; a `secure_link` request (with the user's token) gives the signed
//!    CDN URL templates for a product.
//!
//! On Linux we always install the Windows build and run it with Proton.
//! Files are written to `<name>.part` and renamed when complete, so running
//! an install again resumes it, skipping files that are already there.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::error::{check, Error, Result};
use crate::installed::{self, InstalledGame};
use crate::store;

const CONTENT_SYSTEM: &str = "https://content-system.gog.com";
const META_CDN: &str = "https://gog-cdn-fastly.gog.com/content-system/v2/meta";
const PARALLEL_FILES: usize = 4;
const PARALLEL_CHUNKS: usize = 4;
const RETRIES: u32 = 4;
/// Secure links are valid for a while; refresh well before they run out.
const LINK_TTL: Duration = Duration::from_secs(15 * 60);
/// Already-present files up to this size are checked by MD5 before being kept.
const VERIFY_BELOW: u64 = 1 << 20;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Written into every folder galaxy-rs installed, so we know it's ours to
/// uninstall (and which build it is).
pub const MARKER: &str = ".galaxy-rs-install.json";

/// Returns a valid GOG access token (refreshing it if needed). Installs can
/// outlive a token, so it's asked for whenever download links are renewed.
pub type TokenSource = Arc<dyn Fn() -> BoxFuture<'static, Result<String>> + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
pub struct InstallPlan {
    pub product_id: u64,
    pub name: String,
    pub build_id: String,
    pub version: String,
    /// Folder name inside the install root.
    pub install_directory: String,
    pub language: String,
    /// Languages the game can be installed in (`en-US`, …).
    pub languages: Vec<String>,
    pub depots: Vec<DepotRef>,
    /// Redistributables the build asks for (`MSVC2019`, `DirectX`, …).
    pub dependencies: Vec<String>,
    /// Owned DLC included in this install: (product id, name).
    pub dlc: Vec<(u64, String)>,
    /// Bytes to download (compressed) and to write to disk.
    pub download_size: u64,
    pub disk_size: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    /// Bytes written to disk (uncompressed), including files already present.
    pub done: u64,
    pub total: u64,
    pub files_done: u64,
    pub files_total: u64,
}

/// What [`MARKER`] contains.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRecord {
    pub product_id: u64,
    pub build_id: String,
    pub version: String,
    pub language: String,
    pub installed_at: DateTime<Utc>,
    /// Redistributables the build needs (missing in records from before 0.6).
    #[serde(default)]
    pub dependencies: Option<Vec<String>>,
    /// DLC product ids installed.
    #[serde(default)]
    pub dlc: Vec<u64>,
    /// Taken over from another client (Windows Galaxy) and not updated by
    /// galaxy-rs yet: its updates wait for the user instead of running by themselves.
    #[serde(default)]
    pub imported: bool,
}

#[derive(Deserialize)]
struct BuildList {
    items: Vec<Build>,
}

#[derive(Clone, Deserialize)]
struct Build {
    build_id: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    version_name: String,
    link: String,
    #[serde(default)]
    generation: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildManifest {
    base_product_id: String,
    install_directory: String,
    depots: Vec<DepotRef>,
    #[serde(default)]
    products: Vec<ManifestProduct>,
    #[serde(default)]
    dependencies: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestProduct {
    name: String,
    product_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepotRef {
    manifest: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    compressed_size: u64,
    product_id: String,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    os_bitness: Vec<String>,
    #[serde(default)]
    is_gog_depot: bool,
}

impl DepotRef {
    /// Whether this depot belongs to a DLC rather than the base game.
    pub fn is_dlc(&self, base_product_id: u64) -> bool {
        self.product_id != base_product_id.to_string()
    }
}

#[derive(Deserialize)]
struct DepotManifest {
    depot: Depot,
}

#[derive(Deserialize)]
struct Depot {
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Item {
    DepotFile {
        path: String,
        #[serde(default)]
        chunks: Vec<Chunk>,
    },
    DepotDirectory {
        path: String,
    },
    DepotLink {
        path: String,
        target: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    md5: String,
    size: u64,
    compressed_md5: String,
}

#[derive(Debug, Clone, Deserialize)]
struct SecureLinks {
    urls: Vec<Endpoint>,
}

#[derive(Debug, Clone, Deserialize)]
struct Endpoint {
    url_format: String,
    parameters: HashMap<String, serde_json::Value>,
    #[serde(default)]
    priority: i64,
}

pub(crate) async fn get_zlib_json<T: serde::de::DeserializeOwned>(http: &reqwest::Client, url: &str) -> Result<T> {
    let bytes = check(http.get(url).send().await?).await?.bytes().await?;
    // Manifests are zlib-compressed JSON, but a few are served plain.
    let mut json = Vec::new();
    if flate2::read::ZlibDecoder::new(&bytes[..]).read_to_end(&mut json).is_err() {
        json = bytes.to_vec();
    }
    Ok(serde_json::from_slice(&json)?)
}

fn meta_url(hash: &str) -> String {
    format!("{META_CDN}/{}", galaxy_path(hash))
}

/// `abcdef…` → `ab/cd/abcdef…`, how the CDN shards files.
pub(crate) fn galaxy_path(hash: &str) -> String {
    if hash.len() < 4 {
        return hash.to_owned();
    }
    format!("{}/{}/{hash}", &hash[0..2], &hash[2..4])
}

fn primary_lang(l: &str) -> String {
    l.split(['-', '_']).next().unwrap_or(l).to_ascii_lowercase()
}

fn lang_matches(langs: &[String], want: &str) -> bool {
    let want = primary_lang(want);
    langs.iter().any(|l| {
        l == "*" || primary_lang(l) == want || (want == "en" && l.eq_ignore_ascii_case("english"))
    })
}

/// Pick the depots to install: the base game and any DLC the user owns, in
/// `language` (or the first language the game offers if it lacks that one),
/// 64-bit where there's a choice.
fn choose_depots(depots: &[DepotRef], base: &str, owned: &HashSet<u64>, language: &str) -> (Vec<DepotRef>, String) {
    let ours: Vec<&DepotRef> = depots
        .iter()
        .filter(|d| d.product_id == base || d.product_id.parse().is_ok_and(|id| owned.contains(&id)))
        .collect();
    let mut language = language.to_owned();
    let content = |lang: &str| ours.iter().filter(|d| !d.is_gog_depot && lang_matches(&d.languages, lang)).count();
    if content(&language) == 0 {
        if let Some(l) = ours.iter().filter(|d| !d.is_gog_depot).flat_map(|d| &d.languages).find(|l| *l != "*") {
            language = l.clone();
        }
    }
    let mut chosen: Vec<DepotRef> = ours
        .iter()
        .filter(|d| !d.is_gog_depot && lang_matches(&d.languages, &language))
        .map(|d| (*d).clone())
        .collect();
    // GOG depots hold `goggame-<id>.info` and come one per language, all with
    // the same file names: take only the ones for our language (else the
    // language-neutral ones, else the first), per product.
    let mut products: Vec<&str> = ours.iter().filter(|d| d.is_gog_depot).map(|d| d.product_id.as_str()).collect();
    products.dedup();
    for product in products {
        let gog: Vec<&&DepotRef> = ours.iter().filter(|d| d.is_gog_depot && d.product_id == product).collect();
        let neutral = |d: &&&DepotRef| d.languages.is_empty() || d.languages.iter().any(|l| l == "*");
        let pick: Vec<&&DepotRef> = match gog.iter().filter(|d| lang_matches(&d.languages, &language)).count() {
            0 if gog.iter().any(neutral) => gog.iter().copied().filter(neutral).collect(),
            0 => gog.into_iter().take(1).collect(),
            _ => gog.into_iter().filter(|d| lang_matches(&d.languages, &language)).collect(),
        };
        chosen.extend(pick.into_iter().map(|d| (*d).clone()));
    }
    if chosen.iter().any(|d| d.os_bitness.iter().any(|b| b == "64")) {
        chosen.retain(|d| d.os_bitness.is_empty() || d.os_bitness.iter().any(|b| b == "64"));
    }
    (chosen, language)
}

async fn builds(http: &reqwest::Client, product_id: u64) -> Result<Vec<Build>> {
    let url = format!("{CONTENT_SYSTEM}/products/{product_id}/os/windows/builds?generation=2");
    Ok(check(http.get(url).send().await?).await?.json::<BuildList>().await?.items)
}

/// The newest public (non-beta) v2 build; the list is newest first.
fn newest(builds: Vec<Build>, product_id: u64) -> Result<Build> {
    builds
        .into_iter()
        .find(|b| b.branch.is_none() && b.generation == 2)
        .ok_or(Error::NoBuild(product_id))
}

/// Work out what installing a game involves (no login needed).
/// `owned` is the user's owned product ids, to include their DLC.
pub async fn plan(http: &reqwest::Client, product_id: u64, owned: &HashSet<u64>, language: &str) -> Result<InstallPlan> {
    let build = newest(builds(http, product_id).await?, product_id)?;
    plan_build(http, product_id, build, owned, language).await
}

/// Like [`plan`], for a specific build (e.g. to go back to an older version).
pub async fn plan_for_build(
    http: &reqwest::Client,
    product_id: u64,
    build_id: &str,
    owned: &HashSet<u64>,
    language: &str,
) -> Result<InstallPlan> {
    let build = builds(http, product_id)
        .await?
        .into_iter()
        .find(|b| b.build_id == build_id || b.version_name == build_id)
        .ok_or(Error::NoBuild(product_id))?;
    plan_build(http, product_id, build, owned, language).await
}

async fn plan_build(
    http: &reqwest::Client,
    product_id: u64,
    build: Build,
    owned: &HashSet<u64>,
    language: &str,
) -> Result<InstallPlan> {
    let manifest: BuildManifest = get_zlib_json(http, &build.link).await?;
    let (depots, language) = choose_depots(&manifest.depots, &manifest.base_product_id, owned, language);
    if depots.iter().all(|d| d.is_gog_depot) {
        return Err(Error::NoBuild(product_id));
    }
    let name = manifest
        .products
        .iter()
        .find(|p| p.product_id == manifest.base_product_id)
        .map(|p| p.name.clone())
        .unwrap_or_else(|| manifest.install_directory.clone());
    // Languages the base game's content comes in.
    let mut languages: Vec<String> = manifest
        .depots
        .iter()
        .filter(|d| !d.is_gog_depot && d.product_id == manifest.base_product_id)
        .flat_map(|d| d.languages.iter().cloned())
        .filter(|l| l != "*")
        .collect();
    languages.sort();
    languages.dedup();
    let mut dlc: Vec<(u64, String)> = Vec::new();
    for d in depots.iter().filter(|d| d.product_id != manifest.base_product_id) {
        let Ok(id) = d.product_id.parse() else { continue };
        if !dlc.iter().any(|(x, _)| *x == id) {
            let name = manifest.products.iter().find(|p| p.product_id == d.product_id).map(|p| p.name.clone());
            dlc.push((id, name.unwrap_or_else(|| d.product_id.clone())));
        }
    }
    Ok(InstallPlan {
        product_id,
        name,
        build_id: build.build_id,
        version: build.version_name,
        install_directory: manifest.install_directory,
        language,
        languages,
        download_size: depots.iter().map(|d| d.compressed_size).sum(),
        disk_size: depots.iter().map(|d| d.size).sum(),
        depots,
        dependencies: manifest.dependencies,
        dlc,
    })
}

/// Turn a manifest path (`Data\\Sub\\file`) into safe relative components.
fn rel_parts(path: &str) -> Vec<&str> {
    path.split(['\\', '/']).filter(|p| !p.is_empty() && *p != "." && *p != "..").collect()
}

/// Folder name for the install; never a path.
fn folder_name(plan: &InstallPlan) -> String {
    let name: String = rel_parts(&plan.install_directory).join(" ");
    if name.trim().is_empty() {
        plan.product_id.to_string()
    } else {
        name
    }
}

/// Where a game would be installed under `root`.
pub fn install_dir(plan: &InstallPlan, root: &Path) -> PathBuf {
    root.join(folder_name(plan))
}

/// Windows paths are case-insensitive and manifests aren't always consistent
/// (`Data\a` and `data\b`), so folders are matched ignoring case, keeping the
/// first spelling seen.
struct CaseFolder {
    dirs: HashMap<String, PathBuf>,
}

impl CaseFolder {
    fn path(&mut self, root: &Path, manifest_path: &str) -> Option<PathBuf> {
        let parts = rel_parts(manifest_path);
        let (file, dirs) = parts.split_last()?;
        let mut current = root.to_path_buf();
        let mut key = String::new();
        for d in dirs {
            key.push('/');
            key.push_str(&d.to_lowercase());
            let next = current.join(d);
            current = self.dirs.entry(key.clone()).or_insert(next).clone();
        }
        Some(current.join(file))
    }
}

struct FileJob {
    path: PathBuf,
    product_id: String,
    chunks: Vec<Chunk>,
    size: u64,
    /// Updating, and the file is the same as in the installed build.
    unchanged: bool,
}

struct Downloader {
    http: reqwest::Client,
    token: Option<TokenSource>,
    links: Mutex<HashMap<String, (Vec<Endpoint>, Instant)>>,
    cancel: Arc<AtomicBool>,
    done: AtomicU64,
    files_done: AtomicU64,
    total: u64,
    files_total: u64,
    last_report: StdMutex<Instant>,
    progress: Box<dyn Fn(Progress) + Send + Sync>,
}

impl Downloader {
    fn report(&self, force: bool) {
        {
            let mut last = self.last_report.lock().unwrap();
            if !force && last.elapsed() < PROGRESS_EVERY {
                return;
            }
            *last = Instant::now();
        }
        (self.progress)(Progress {
            done: self.done.load(Ordering::Relaxed),
            total: self.total,
            files_done: self.files_done.load(Ordering::Relaxed),
            files_total: self.files_total,
        });
    }

    fn check_cancel(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    async fn endpoints(&self, product_id: &str, refresh: bool) -> Result<Vec<Endpoint>> {
        let mut links = self.links.lock().await;
        if let Some((eps, at)) = links.get(product_id) {
            if !refresh && at.elapsed() < LINK_TTL {
                return Ok(eps.clone());
            }
        }
        let resp = if product_id == DEPENDENCIES {
            let url = format!("{CONTENT_SYSTEM}/open_link?_version=2&generation=2&path=/dependencies/store/");
            self.http.get(url).send().await?
        } else {
            let token_source = self.token.as_ref().ok_or(Error::NotLoggedIn)?;
            let token = token_source().await?;
            let url = format!("{CONTENT_SYSTEM}/products/{product_id}/secure_link?_version=2&generation=2&path=/");
            self.http.get(url).bearer_auth(token).send().await?
        };
        let mut eps = check(resp).await?.json::<SecureLinks>().await?.urls;
        eps.sort_by_key(|e| std::cmp::Reverse(e.priority));
        links.insert(product_id.to_owned(), (eps.clone(), Instant::now()));
        Ok(eps)
    }

    async fn chunk(&self, product_id: &str, chunk: &Chunk) -> Result<Vec<u8>> {
        let mut last_err = None;
        for attempt in 0..RETRIES {
            self.check_cancel()?;
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
            let eps = match self.endpoints(product_id, attempt > 0).await {
                Ok(e) => e,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            for ep in &eps {
                match self.try_chunk(ep, chunk).await {
                    Ok(data) => return Ok(data),
                    Err(e) => last_err = Some(e),
                }
            }
        }
        Err(last_err.unwrap_or(Error::Corrupt(chunk.compressed_md5.clone())))
    }

    async fn try_chunk(&self, ep: &Endpoint, chunk: &Chunk) -> Result<Vec<u8>> {
        let compressed = check(self.http.get(chunk_url(ep, &chunk.compressed_md5)).send().await?)
            .await?
            .bytes()
            .await?;
        let expected = chunk.md5.clone();
        let size = chunk.size;
        // Decompressing and hashing 10 MiB is CPU work; keep it off the runtime.
        tokio::task::spawn_blocking(move || {
            let mut data = Vec::with_capacity(size as usize);
            flate2::read::ZlibDecoder::new(&compressed[..]).read_to_end(&mut data)?;
            if format!("{:x}", md5::compute(&data)) != expected {
                return Err(Error::Corrupt(expected));
            }
            Ok(data)
        })
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
    }

    async fn file(self: Arc<Self>, job: FileJob) -> Result<()> {
        self.check_cancel()?;
        if let Some(dir) = job.path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let mut part = job.path.clone().into_os_string();
        part.push(".part");
        let part = PathBuf::from(part);
        let mut out = tokio::fs::File::create(&part).await?;
        // Each chunk future owns what it needs, so the whole install stays `Send`.
        let mut chunks = stream::iter(job.chunks)
            .map(|c| {
                let (dl, product_id) = (self.clone(), job.product_id.clone());
                async move { dl.chunk(&product_id, &c).await }
            })
            .buffered(PARALLEL_CHUNKS);
        while let Some(data) = chunks.next().await {
            let data = data?;
            out.write_all(&data).await?;
            self.done.fetch_add(data.len() as u64, Ordering::Relaxed);
            self.report(false);
        }
        out.flush().await?;
        drop(out);
        tokio::fs::rename(&part, &job.path).await?;
        self.files_done.fetch_add(1, Ordering::Relaxed);
        self.report(false);
        Ok(())
    }
}

fn chunk_url(ep: &Endpoint, hash: &str) -> String {
    // Open links (dependencies) have no parameters: the chunk path is appended.
    if !ep.parameters.contains_key("path") {
        return format!("{}/{}", ep.url_format.trim_end_matches('/'), galaxy_path(hash));
    }
    let mut url = ep.url_format.clone();
    for (key, value) in &ep.parameters {
        let mut value = match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        if key == "path" {
            value = format!("{value}/{}", galaxy_path(hash));
        }
        url = url.replace(&format!("{{{key}}}"), &value);
    }
    url
}

/// Download and install a planned game into `root/<folder>`, then register it
/// as installed. Cancelling (via `cancel`) leaves finished files in place, so
/// installing again picks up where it stopped.
pub async fn install(
    http: &reqwest::Client,
    plan: &InstallPlan,
    root: &Path,
    token: TokenSource,
    progress: impl Fn(Progress) + Send + Sync + 'static,
    cancel: Arc<AtomicBool>,
) -> Result<InstalledGame> {
    install_into(http, plan, &install_dir(plan, root), None, token, progress, cancel).await
}

/// Each file of a build (lower-cased relative path) and its chunks' MD5s.
type FileHashes = HashMap<String, Vec<String>>;

fn file_key(manifest_path: &str) -> String {
    rel_parts(manifest_path).join("/").to_lowercase()
}

/// Every file in a plan's depots, as [`FileHashes`].
async fn file_hashes(http: &reqwest::Client, plan: &InstallPlan) -> Result<FileHashes> {
    let mut files = HashMap::new();
    for depot in &plan.depots {
        let manifest: DepotManifest = get_zlib_json(http, &meta_url(&depot.manifest)).await?;
        for item in manifest.depot.items {
            if let Item::DepotFile { path, chunks } = item {
                files.insert(file_key(&path), chunks.into_iter().map(|c| c.md5).collect());
            }
        }
    }
    Ok(files)
}

/// Install `plan` into `dir`. With `previous` (the build already there), it's
/// an update: unchanged files are kept without reading them, changed ones are
/// downloaded, and files the new build no longer has are deleted.
async fn install_into(
    http: &reqwest::Client,
    plan: &InstallPlan,
    dir: &Path,
    previous: Option<FileHashes>,
    token: TokenSource,
    progress: impl Fn(Progress) + Send + Sync + 'static,
    cancel: Arc<AtomicBool>,
) -> Result<InstalledGame> {
    let sources: Vec<DepotSource> = plan
        .depots
        .iter()
        .map(|d| DepotSource { meta_url: meta_url(&d.manifest), product_id: d.product_id.clone() })
        .collect();
    fetch_depots(http, dir, &sources, previous, Some(token), progress, cancel).await?;

    let installed_dlc: Vec<u64> = plan
        .depots
        .iter()
        .filter(|d| d.is_dlc(plan.product_id))
        .filter_map(|d| d.product_id.parse().ok())
        .collect::<std::collections::BTreeSet<u64>>()
        .into_iter()
        .collect();
    let record = InstallRecord {
        product_id: plan.product_id,
        build_id: plan.build_id.clone(),
        version: plan.version.clone(),
        language: plan.language.clone(),
        installed_at: Utc::now(),
        dependencies: Some(plan.dependencies.clone()),
        dlc: installed_dlc,
        imported: false,
    };
    let dir = dir.to_path_buf();
    tokio::fs::write(dir.join(MARKER), serde_json::to_vec_pretty(&record)?).await?;
    installed::add_manual_install(&dir).await?.ok_or(Error::NoGameInfo(dir))
}

/// A depot to download: where its manifest is and which product's CDN
/// links (or, for [`DEPENDENCIES`], the open dependency CDN) serve it.
pub(crate) struct DepotSource {
    pub meta_url: String,
    pub product_id: String,
}

/// `DepotSource::product_id` for redistributables, which need no login.
pub(crate) const DEPENDENCIES: &str = "dependencies";

/// Download depots' files into `dir` (see [`install_into`] for `previous`).
/// `token` is only needed for game depots.
pub(crate) async fn fetch_depots(
    http: &reqwest::Client,
    dir: &Path,
    sources: &[DepotSource],
    previous: Option<FileHashes>,
    token: Option<TokenSource>,
    progress: impl Fn(Progress) + Send + Sync + 'static,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let dir = dir.to_path_buf();
    tokio::fs::create_dir_all(&dir).await?;
    let mut current: HashSet<String> = HashSet::new();

    // Collect every file from every depot; later depots win on duplicates.
    let mut folders = CaseFolder { dirs: HashMap::new() };
    let mut files: Vec<FileJob> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    let mut links: Vec<(PathBuf, String)> = Vec::new();
    let mut empty_dirs: Vec<PathBuf> = Vec::new();
    for depot in sources {
        let manifest: DepotManifest = get_zlib_json(http, &depot.meta_url).await?;
        for item in manifest.depot.items {
            match item {
                Item::DepotFile { path, chunks } => {
                    let key = file_key(&path);
                    let unchanged = previous
                        .as_ref()
                        .and_then(|p| p.get(&key))
                        .is_some_and(|old| old.iter().eq(chunks.iter().map(|c| &c.md5)));
                    current.insert(key);
                    let Some(path) = folders.path(&dir, &path) else { continue };
                    let job = FileJob {
                        size: chunks.iter().map(|c| c.size).sum(),
                        path: path.clone(),
                        product_id: depot.product_id.clone(),
                        chunks,
                        unchanged,
                    };
                    match index.get(&path) {
                        Some(&i) => files[i] = job,
                        None => {
                            index.insert(path, files.len());
                            files.push(job);
                        }
                    }
                }
                Item::DepotDirectory { path } => {
                    // Resolve a dummy file inside to apply the same case folding.
                    if let Some(p) = folders.path(&dir, &format!("{path}\\.")) {
                        empty_dirs.extend(p.parent().map(Path::to_path_buf));
                    }
                }
                Item::DepotLink { path, target } => {
                    if let Some(p) = folders.path(&dir, &path) {
                        links.push((p, rel_parts(&target).join("/")));
                    }
                }
                Item::Other => {}
            }
        }
    }

    // Files already complete from an earlier, interrupted install are kept.
    // Size alone can't tell apart small files that differ (e.g. another
    // language's goggame-*.info), so those are compared by MD5 too.
    let total = files.iter().map(|f| f.size).sum();
    let files_total = files.len() as u64;
    let mut done = 0;
    let mut files_done = 0;
    let mut todo = Vec::new();
    for f in files {
        let existing = tokio::fs::metadata(&f.path).await.ok();
        let present = existing.is_some_and(|m| m.is_file() && m.len() == f.size);
        // When updating, a file that changed must be downloaded even if its
        // size didn't; one that didn't change is kept as is.
        let keep = match &previous {
            Some(_) => present && (f.unchanged || matches_chunks(&f).await),
            None => present && same_small_file(&f).await,
        };
        if keep {
            done += f.size;
            files_done += 1;
        } else {
            todo.push(f);
        }
    }

    let dl = Arc::new(Downloader {
        http: http.clone(),
        token,
        links: Mutex::new(HashMap::new()),
        cancel,
        done: AtomicU64::new(done),
        files_done: AtomicU64::new(files_done),
        total,
        files_total,
        last_report: StdMutex::new(Instant::now() - PROGRESS_EVERY),
        progress: Box::new(progress),
    });
    dl.report(true);
    stream::iter(todo)
        .map(|job| dl.clone().file(job))
        .buffer_unordered(PARALLEL_FILES)
        .try_collect::<Vec<()>>()
        .await?;

    for d in empty_dirs {
        tokio::fs::create_dir_all(d).await?;
    }
    // Files the old build had and the new one doesn't. Only paths from the old
    // manifest are touched, so saves or mods in the folder are left alone.
    for gone in previous.iter().flat_map(|p| p.keys()).filter(|k| !current.contains(*k)) {
        if let Some(path) = folders.path(&dir, gone) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
    #[cfg(unix)]
    for (path, target) in links {
        let _ = tokio::fs::remove_file(&path).await;
        tokio::fs::symlink(target, &path).await?;
    }
    #[cfg(not(unix))]
    let _ = links;
    dl.report(true);
    Ok(())
}

/// For files of one chunk up to [`VERIFY_BELOW`], whether the file on disk
/// has the chunk's MD5 (the whole file's). Larger files are trusted by size.
async fn same_small_file(f: &FileJob) -> bool {
    match f.chunks.as_slice() {
        [chunk] if f.size <= VERIFY_BELOW => tokio::fs::read(&f.path)
            .await
            .is_ok_and(|data| format!("{:x}", md5::compute(&data)) == chunk.md5),
        _ => true,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub id: u64,
    pub current_version: String,
    pub new_version: String,
    /// Owned DLC that isn't installed yet (names); installed by updating.
    pub new_dlc: Vec<String>,
    /// Imported from another client and not updated by galaxy-rs yet: only
    /// update when the user says so.
    pub imported: bool,
    /// The installed build isn't known (old-style installer): "updating"
    /// checks every file against the newest build, like a repair, and may
    /// download a lot. Only when the user says so.
    pub unknown_build: bool,
}

/// DLC product ids installed in a folder: from galaxy-rs's record, plus any
/// `goggame-<id>.info` other than the base game's.
fn installed_dlc(dir: &Path, base: u64, record: &InstallRecord) -> HashSet<u64> {
    let mut ids: HashSet<u64> = record.dlc.iter().copied().collect();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(id) = name.strip_prefix("goggame-").and_then(|n| n.strip_suffix(".info")).and_then(|n| n.parse().ok()) {
            if id != base {
                ids.insert(id);
            }
        }
    }
    ids
}

/// Whether a game galaxy-rs installed has a newer public build, or owned DLC
/// that isn't installed. `None` if neither (or it wasn't installed by galaxy-rs).
pub async fn check_update(http: &reqwest::Client, game: &InstalledGame, owned: &HashSet<u64>) -> Result<Option<UpdateInfo>> {
    let Some(record) = read_record(&game.path).filter(|r| r.product_id == game.id) else {
        return Ok(None);
    };
    let latest = newest(builds(http, game.id).await?, game.id)?;
    let unknown_build = record.build_id.is_empty();
    let new_build = unknown_build || latest.build_id != record.build_id;
    let new_version = latest.version_name.clone();
    let have = installed_dlc(&game.path, game.id, &record);
    let new_dlc: Vec<String> = if owned.is_empty() {
        Vec::new()
    } else {
        plan_build(http, game.id, latest, owned, &record.language)
            .await?
            .dlc
            .into_iter()
            .filter(|(id, _)| !have.contains(id))
            .map(|(_, name)| name)
            .collect()
    };
    Ok((new_build || !new_dlc.is_empty()).then_some(UpdateInfo {
        id: game.id,
        current_version: record.version,
        new_version,
        new_dlc,
        imported: record.imported,
        unknown_build,
    }))
}

/// Update a game galaxy-rs installed to the newest build, downloading only
/// what changed. Like installing, it can be cancelled and run again.
pub async fn update(
    http: &reqwest::Client,
    game: &InstalledGame,
    owned: &HashSet<u64>,
    token: TokenSource,
    progress: impl Fn(Progress) + Send + Sync + 'static,
    cancel: Arc<AtomicBool>,
) -> Result<InstalledGame> {
    let record = read_record(&game.path)
        .filter(|r| r.product_id == game.id)
        .ok_or_else(|| Error::NotManaged(game.name.clone()))?;
    let all = builds(http, game.id).await?;
    let installed = all.iter().find(|b| b.build_id == record.build_id).cloned();
    let plan = plan_build(http, game.id, newest(all, game.id)?, owned, &record.language).await?;
    // Compare against the installed build's files. If GOG no longer lists it,
    // fall back to checking what's on disk, as a repair would.
    let previous = match installed {
        Some(b) => Some(file_hashes(http, &plan_build(http, game.id, b, owned, &record.language).await?).await?),
        None => None,
    };
    install_into(http, &plan, &game.path, previous, token, progress, cancel).await
}

/// Whether the file on disk already has exactly the new chunks (e.g. an
/// update that was interrupted after writing it). Reads the whole file, so
/// it's only used for files that changed.
async fn matches_chunks(f: &FileJob) -> bool {
    let path = f.path.clone();
    let chunks: Vec<(u64, String)> = f.chunks.iter().map(|c| (c.size, c.md5.clone())).collect();
    tokio::task::spawn_blocking(move || {
        let Ok(mut file) = std::fs::File::open(path) else { return false };
        chunks.iter().all(|(size, md5)| {
            let mut buf = vec![0; *size as usize];
            file.read_exact(&mut buf).is_ok() && format!("{:x}", md5::compute(&buf)) == *md5
        })
    })
    .await
    .unwrap_or(false)
}

/// Check every file of a galaxy-rs install against its build's manifest.
/// Returns the files that are missing or differ (relative paths).
pub async fn verify(http: &reqwest::Client, game: &InstalledGame, owned: &HashSet<u64>) -> Result<Vec<String>> {
    let record = read_record(&game.path)
        .filter(|r| r.product_id == game.id)
        .ok_or_else(|| Error::NotManaged(game.name.clone()))?;
    let plan = plan_for_build(http, game.id, &record.build_id, owned, &record.language).await?;
    let mut folders = CaseFolder { dirs: HashMap::new() };
    let mut bad = Vec::new();
    for depot in &plan.depots {
        let manifest: DepotManifest = get_zlib_json(http, &meta_url(&depot.manifest)).await?;
        for item in manifest.depot.items {
            let Item::DepotFile { path: rel, chunks } = item else { continue };
            let Some(path) = folders.path(&game.path, &rel) else { continue };
            let size = chunks.iter().map(|c| c.size).sum();
            let job = FileJob { path, product_id: String::new(), chunks, size, unchanged: false };
            if !matches_chunks(&job).await {
                bad.push(rel_parts(&rel).join("/"));
            }
        }
    }
    Ok(bad)
}

pub fn read_record(dir: &Path) -> Option<InstallRecord> {
    serde_json::from_slice(&std::fs::read(dir.join(MARKER)).ok()?).ok()
}

/// Delete a game galaxy-rs installed. Games installed some other way are
/// never deleted. With `delete_prefix`, its Proton prefix (local saves,
/// settings, installed runtimes) goes too, along with its save-sync
/// snapshot, so a reinstall starts by downloading the cloud saves.
pub async fn uninstall(game: &InstalledGame, delete_prefix: bool) -> Result<()> {
    if read_record(&game.path).is_none_or(|r| r.product_id != game.id) {
        return Err(Error::NotManaged(game.name.clone()));
    }
    tokio::fs::remove_dir_all(&game.path).await?;
    crate::libraries::forget(&game.path).await?;
    crate::desktop::remove_all(game.id);
    // A prefix shared with other games (e.g. Windows Galaxy's) is never deleted.
    let shared = crate::proton::shared_prefix(game.id).is_some();
    let mut runners = crate::proton::RunnerSettings::load().await?;
    if runners.prefixes.remove(&game.id).is_some() | runners.games.remove(&game.id).is_some() {
        runners.save().await?;
    }
    if delete_prefix && !shared {
        let prefix = crate::proton::compat_data_dir(game.id)?;
        match tokio::fs::remove_dir_all(&prefix).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        store::clear_sync_state(game.id).await?;
    }
    Ok(())
}

/// Bytes used by a folder and everything in it (0 if it doesn't exist).
pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(t) if t.is_file() => total += entry.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}

/// Where new games go: the saved choice, else `~/Games/GOG`.
pub async fn install_root() -> Result<PathBuf> {
    crate::libraries::default_library().await
}

/// Make `root` the default location (adding it if it's new).
pub async fn set_install_root(root: PathBuf) -> Result<()> {
    crate::libraries::add_library(&root, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depot(pid: &str, langs: &[&str], bits: &[&str], gog: bool) -> DepotRef {
        DepotRef {
            manifest: format!("{pid}-{}", langs.join(",")),
            size: 10,
            compressed_size: 5,
            product_id: pid.into(),
            languages: langs.iter().map(|s| s.to_string()).collect(),
            os_bitness: bits.iter().map(|s| s.to_string()).collect(),
            is_gog_depot: gog,
        }
    }

    #[test]
    fn chooses_language_bitness_and_owned_dlc() {
        let depots = vec![
            depot("1", &["en-US"], &["64"], false),
            depot("1", &["en-US"], &["32"], false),
            depot("1", &["de-DE"], &["64"], false),
            depot("1", &["*"], &[], false),
            depot("1", &["en-US"], &["64"], true),
            depot("2", &["English"], &[], false),
            depot("3", &["en-US"], &[], false),
        ];
        let owned: HashSet<u64> = [2].into();
        let (chosen, lang) = choose_depots(&depots, "1", &owned, "en-US");
        let ids: Vec<&str> = chosen.iter().map(|d| d.manifest.as_str()).collect();
        assert_eq!(ids, ["1-en-US", "1-*", "2-English", "1-en-US"]);
        assert_eq!(lang, "en-US");
    }

    #[test]
    fn takes_one_language_of_gog_depots() {
        let depots = vec![
            depot("1", &["cs-CZ", "en-US", "ko-KR"], &[], false),
            depot("1", &["en-US"], &[], true),
            depot("1", &["ko-KR"], &[], true),
        ];
        let (chosen, _) = choose_depots(&depots, "1", &HashSet::new(), "en-US");
        let ids: Vec<&str> = chosen.iter().map(|d| d.manifest.as_str()).collect();
        assert_eq!(ids, ["1-cs-CZ,en-US,ko-KR", "1-en-US"]);
        let (chosen, _) = choose_depots(&depots, "1", &HashSet::new(), "fr-FR");
        assert_eq!(chosen.iter().filter(|d| d.is_gog_depot).count(), 1);
    }

    #[test]
    fn finds_installed_dlc() {
        let dir = std::env::temp_dir().join(format!("galaxy-rs-dlc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["goggame-1.info", "goggame-2.info", "goggame-1.hashdb", "goggame-x.info"] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let record = InstallRecord {
            product_id: 1,
            build_id: "b".into(),
            version: "v".into(),
            language: "en-US".into(),
            installed_at: Utc::now(),
            dependencies: None,
            dlc: vec![3],
            imported: false,
        };
        let found = installed_dlc(&dir, 1, &record);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, [2, 3].into());
    }

    #[test]
    fn reads_records_from_older_versions() {
        let old = r#"{"product_id":1,"build_id":"b","version":"v","language":"en-US","installed_at":"2026-10-30T00:00:00Z"}"#;
        let r: InstallRecord = serde_json::from_str(old).unwrap();
        assert!(r.dependencies.is_none() && r.dlc.is_empty() && !r.imported);
    }

    #[test]
    fn falls_back_to_available_language() {
        let depots = vec![depot("1", &["de-DE"], &[], false), depot("1", &["fr-FR"], &[], false)];
        let (chosen, lang) = choose_depots(&depots, "1", &HashSet::new(), "en-US");
        assert_eq!(lang, "de-DE");
        assert_eq!(chosen.len(), 1);
    }

    #[test]
    fn builds_chunk_urls() {
        let ep: Endpoint = serde_json::from_str(
            r#"{"url_format":"{base_url}/token=nva={expires_at}~token={token}{path}",
                "parameters":{"base_url":"https://cdn","path":"/content-system/v2/store/1","token":"t","expires_at":5},
                "priority":10}"#,
        )
        .unwrap();
        assert_eq!(
            chunk_url(&ep, "abcdef0123"),
            "https://cdn/token=nva=5~token=t/content-system/v2/store/1/ab/cd/abcdef0123"
        );
    }

    /// Apps run installs on a multi-threaded runtime, so the future must be `Send`.
    #[allow(dead_code)]
    fn install_future_is_send(plan: &InstallPlan, token: TokenSource) {
        fn assert_send<T: Send>(_: T) {}
        assert_send(install(&reqwest::Client::new(), plan, Path::new("/"), token, |_| {}, Arc::default()));
    }

    #[test]
    fn folds_folder_case_and_blocks_traversal() {
        let mut f = CaseFolder { dirs: HashMap::new() };
        let root = Path::new("/g");
        assert_eq!(f.path(root, r"Data\a.txt").unwrap(), Path::new("/g/Data/a.txt"));
        assert_eq!(f.path(root, r"DATA\sub\b.txt").unwrap(), Path::new("/g/Data/sub/b.txt"));
        assert_eq!(f.path(root, r"..\..\etc\passwd").unwrap(), Path::new("/g/etc/passwd"));
    }
}

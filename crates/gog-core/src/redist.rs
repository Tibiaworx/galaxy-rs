//! Redistributables (Visual C++ runtimes, PhysX, OpenAL, …) that games need.
//!
//! A build lists them by id (`MSVC2019`, `PHYSX`, …) in its manifest. GOG's
//! dependency repository says where each one's files are and how to run its
//! installer silently. Like Galaxy, we download each one once (to
//! `~/.local/share/galaxy-rs/redist`, open CDN, no login needed) and run the
//! installers a game needs in its Wine/Proton prefix before its first
//! launch. Each prefix remembers what was installed in
//! `galaxy-rs-redist.json`, so it happens once per prefix.
//!
//! Games can also ship install scripts (`goggame-<id>.script`) that Galaxy
//! runs after installing, with GOG's script interpreter: they set the registry
//! keys games look for (Fallout 3's launcher won't start without its install
//! path), among other things. We run them the same way, once per build in
//! each prefix. Games imported from Galaxy already had theirs run.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::Deserialize;

use crate::error::{check, Result};
use crate::install::{self, DepotSource, DEPENDENCIES};
use crate::installed::InstalledGame;
use crate::proton::Resolved;
use crate::store;

const REPOSITORY: &str = "https://content-system.gog.com/dependencies/repository?generation=2";
const META: &str = "https://gog-cdn-fastly.gog.com/content-system/v2/dependencies/meta";
/// GOG's script interpreter, in the dependency repository.
const SCRIPT_INTERPRETER: &str = "ISI";

/// Not installed into prefixes: Proton already provides DirectX's DLLs, and
/// wine-mono stands in for the .NET Framework (whose installers rarely work
/// under Wine). Galaxy's own "internal" tools are skipped too.
const SKIP: &[&str] =
    &["DirectX", "dotNet35", "dotNet35C", "dotNet4", "dotNet4C", "dotNet45", "dotNet46", "dotNet47", "dotNet472"];

#[derive(Deserialize)]
struct RepositoryLink {
    repository_manifest: String,
}

#[derive(Deserialize)]
struct Repository {
    depots: Vec<Dependency>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dependency {
    dependency_id: String,
    #[serde(default)]
    executable: Executable,
    #[serde(default)]
    internal: bool,
    manifest: String,
    #[serde(default)]
    readable_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Executable {
    #[serde(default)]
    path: String,
    #[serde(default)]
    arguments: String,
}

/// Where downloaded redistributables are kept (shared by all games).
pub fn cache_dir() -> Result<PathBuf> {
    Ok(store::data_dir()?.join("redist"))
}

/// The redistributables a game galaxy-rs installed asks for. Installs from
/// before this was recorded are looked up in their build once and recorded.
pub async fn needed(http: &reqwest::Client, game: &InstalledGame) -> Result<Vec<String>> {
    let Some(mut record) = install::read_record(&game.path).filter(|r| r.product_id == game.id) else {
        return Ok(Vec::new());
    };
    if let Some(deps) = &record.dependencies {
        return Ok(deps.clone());
    }
    let plan = install::plan_for_build(http, game.id, &record.build_id, &Default::default(), &record.language).await?;
    record.dependencies = Some(plan.dependencies.clone());
    let _ = tokio::fs::write(game.path.join(install::MARKER), serde_json::to_vec_pretty(&record)?).await;
    Ok(plan.dependencies)
}

/// The Wine prefix a runner uses and where its record of installed
/// redistributables lives. `None` for native games.
fn prefix_record(resolved: &Resolved) -> Option<PathBuf> {
    match resolved {
        Resolved::Native => None,
        Resolved::Wine => {
            let prefix = std::env::var_os("WINEPREFIX")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".wine")))?;
            Some(prefix.join("galaxy-rs-redist.json"))
        }
        Resolved::Proton { compat_data, .. } => Some(compat_data.join("galaxy-rs-redist.json")),
    }
}

fn read_done(record: &Path) -> BTreeSet<String> {
    std::fs::read(record).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

/// Record redistributables as already installed in a Proton prefix (e.g.
/// installed there by Windows Galaxy), so they aren't run again.
pub async fn mark_installed(compat_data: &Path, ids: &[String]) -> Result<()> {
    let record = compat_data.join("galaxy-rs-redist.json");
    let mut done = read_done(&record);
    done.extend(ids.iter().cloned());
    tokio::fs::write(&record, serde_json::to_vec_pretty(&done)?).await?;
    Ok(())
}

/// Product ids of the install scripts in a game's folder (base game and DLC).
fn script_products(dir: &Path) -> Vec<u64> {
    let mut ids: Vec<u64> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            name.to_string_lossy().strip_prefix("goggame-")?.strip_suffix(".script")?.parse().ok()
        })
        .collect();
    ids.sort_unstable();
    ids
}

/// The language name the script interpreter takes, from `en-US`, `de`, …
fn language_name(code: &str) -> &'static str {
    match code.split(['-', '_']).next().unwrap_or(code).to_ascii_lowercase().as_str() {
        "de" => "German",
        "fr" => "French",
        "es" => "Spanish",
        "it" => "Italian",
        "pl" => "Polish",
        "ru" => "Russian",
        "pt" => "Portuguese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh" => "Chinese",
        "cs" => "Czech",
        "tr" => "Turkish",
        _ => "English",
    }
}

/// A Linux path as Wine sees it (`Z:` is the whole filesystem).
fn windows_path(path: &Path) -> String {
    format!("Z:{}", path.to_string_lossy().replace('/', "\\"))
}

/// Download one dependency's files to the cache; returns its executable.
async fn fetch_dependency(http: &reqwest::Client, dep: &Dependency, cache: &Path) -> Result<PathBuf> {
    let source = DepotSource {
        meta_url: format!("{META}/{}", install::galaxy_path(&dep.manifest)),
        product_id: DEPENDENCIES.into(),
    };
    install::fetch_depots(http, cache, &[source], None, None, |_| {}, Arc::new(AtomicBool::new(false))).await?;
    Ok(dep.executable.path.split(['\\', '/']).fold(cache.to_path_buf(), |p, part| p.join(part)))
}

/// Split a Windows-style argument string on spaces outside double quotes.
fn split_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for ch in args.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Install the redistributables `game` needs into the prefix `resolved` runs
/// it in, if they aren't there yet. `status` gets a line per step. Returns
/// the names of what was installed. An installer that fails isn't retried
/// on every launch (it's recorded either way); the game usually still runs.
pub async fn prepare(
    http: &reqwest::Client,
    game: &InstalledGame,
    resolved: &Resolved,
    status: impl Fn(String),
) -> Result<Vec<String>> {
    let Some(record) = prefix_record(resolved) else { return Ok(Vec::new()) };
    let mut done = read_done(&record);
    let wanted: Vec<String> = needed(http, game)
        .await?
        .into_iter()
        .filter(|d| !SKIP.contains(&d.as_str()) && !done.contains(d))
        .collect();
    // Install scripts to run: once per build, and not for imported games.
    let installed_record = install::read_record(&game.path).filter(|r| r.product_id == game.id && !r.imported);
    let scripts: Vec<(u64, String)> = match &installed_record {
        Some(r) => script_products(&game.path)
            .into_iter()
            .map(|id| (id, format!("script:{id}:{}", r.build_id)))
            .filter(|(_, key)| !done.contains(key))
            .collect(),
        None => Vec::new(),
    };
    if wanted.is_empty() && scripts.is_empty() {
        return Ok(Vec::new());
    }

    let link: RepositoryLink = check(http.get(REPOSITORY).send().await?).await?.json().await?;
    let repo: Repository = install::get_zlib_json(http, &link.repository_manifest).await?;
    let cache = cache_dir()?;
    if let Resolved::Proton { compat_data, .. } = resolved {
        tokio::fs::create_dir_all(compat_data).await?;
    }
    let mut installed = Vec::new();
    for id in wanted {
        let dep = repo.depots.iter().find(|d| d.dependency_id == id);
        let Some(dep) = dep.filter(|d| !d.internal && !d.executable.path.is_empty()) else {
            // Unknown, or one of Galaxy's internal tools: nothing to run.
            done.insert(id);
            continue;
        };
        let name = if dep.readable_name.is_empty() { id.clone() } else { dep.readable_name.clone() };
        status(format!("Downloading {name}…"));
        let exe = fetch_dependency(http, dep, &cache).await?;

        status(format!("Installing {name}…"));
        // The 2005 installers' listed arguments nest quotes that can't survive
        // being passed through Proton; their plain silent switch does the same.
        let mut args = if id.starts_with("MSVC2005") { vec!["/q".to_owned()] } else { split_args(&dep.executable.arguments) };
        let program = if exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("msi")) {
            args.splice(0..0, ["/i".to_owned(), exe.to_string_lossy().into_owned()]);
            "msiexec".to_owned()
        } else {
            exe.to_string_lossy().into_owned()
        };
        let (r, g) = (resolved.clone(), game.clone());
        let ran = tokio::task::spawn_blocking(move || crate::proton::run_in_prefix(&r, &g, &program, &args)).await;
        if !matches!(ran, Ok(Ok(()))) {
            status(format!("{name} didn't install; starting the game anyway"));
        }
        done.insert(id);
        installed.push(name);
        // Record as we go, so an interrupted setup doesn't redo finished ones.
        tokio::fs::write(&record, serde_json::to_vec_pretty(&done)?).await?;
    }
    tokio::fs::write(&record, serde_json::to_vec_pretty(&done)?).await?;

    if let (Some(info), false) = (installed_record, scripts.is_empty()) {
        let isi = repo.depots.iter().find(|d| d.dependency_id == SCRIPT_INTERPRETER);
        if let Some(isi) = isi.filter(|d| !d.executable.path.is_empty()) {
            status(format!("Setting up {}…", game.name));
            let exe = fetch_dependency(http, isi, &cache).await?;
            let language = language_name(&info.language);
            for (id, key) in scripts {
                // The same command line Galaxy uses.
                let args = vec![
                    "/VERYSILENT".to_owned(),
                    format!("/DIR={}", windows_path(&game.path)),
                    format!("/Language={language}"),
                    format!("/LANG={language}"),
                    format!("/ProductId={id}"),
                    "/galaxyclient".to_owned(),
                    format!("/buildId={}", info.build_id),
                    format!("/versionName={}", info.version),
                    "/nodesktopshortcut".to_owned(),
                ];
                let (r, g, program) = (resolved.clone(), game.clone(), exe.to_string_lossy().into_owned());
                let ran = tokio::task::spawn_blocking(move || crate::proton::run_in_prefix(&r, &g, &program, &args)).await;
                if !matches!(ran, Ok(Ok(()))) {
                    status(format!("Setting up {} didn't finish; starting the game anyway", game.name));
                }
                done.insert(key);
                tokio::fs::write(&record, serde_json::to_vec_pretty(&done)?).await?;
            }
            installed.push(format!("{} setup", game.name));
        }
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_install_scripts_and_names() {
        let dir = std::env::temp_dir().join(format!("galaxy-rs-script-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["goggame-2.script", "goggame-1.script", "goggame-1.info", "goggame-x.script"] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let found = script_products(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, [1, 2]);
        assert_eq!(language_name("de-DE"), "German");
        assert_eq!(language_name("en"), "English");
        assert_eq!(windows_path(Path::new("/home/deck/Games/Fallout 3")), r"Z:\home\deck\Games\Fallout 3");
    }

    #[test]
    fn splits_windows_arguments() {
        assert_eq!(split_args("/install /quiet /norestart"), ["/install", "/quiet", "/norestart"]);
        assert_eq!(split_args(r#"/q:a /c:"msiexec /i x.msi""#), ["/q:a", "/c:msiexec /i x.msi"]);
        assert_eq!(split_args(r#"-s "" x"#), ["-s", "", "x"]);
        assert!(split_args("").is_empty());
    }
}

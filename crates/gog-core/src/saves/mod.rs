//! Cloud save sync, matching GOG Galaxy's behaviour:
//! sync before a game starts and after it exits; if both the local and the cloud
//! copy changed since the last sync, stop and let the user pick a side.
//!
//! Change detection compares each file against a snapshot taken at the last
//! successful sync (local MD5 + cloud hash). Unlike timestamps, this also notices
//! deletions and isn't fooled by clock differences between machines.

pub mod cloud;
pub mod locations;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::installed::InstalledGame;
use crate::{store, Session};
use cloud::{CloudFile, CloudStorage};
pub use locations::{PathContext, SaveConfig, SaveLocation};

/// How many timestamped backup folders to keep per game.
const KEEP_BACKUPS: usize = 10;
/// Concurrent cloud requests; each has high latency, so this matters a lot.
const PARALLEL_TRANSFERS: usize = 8;

/// Persisted per game: what every file looked like after the last sync.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncState {
    pub locations: BTreeMap<String, LocationState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocationState {
    pub last_sync: Option<DateTime<Utc>>,
    /// Folder the snapshot was taken in. If the game now saves elsewhere (a
    /// different Wine/Proton prefix), the snapshot doesn't describe that folder,
    /// and using it would make every file look deleted locally.
    #[serde(default)]
    pub dir: Option<PathBuf>,
    pub files: BTreeMap<String, FileState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    pub local_md5: String,
    pub cloud_hash: String,
}

/// What to do when both sides changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Change nothing and report the conflict (Galaxy's dialog).
    #[default]
    Ask,
    KeepLocal,
    KeepCloud,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Upload,
    Download,
    DeleteCloud,
    DeleteLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    /// The game has no cloud saves.
    Disabled,
    Synced,
    /// Nothing was changed; the user must choose a side.
    Conflict,
    /// `dry_run`: the plan was computed but not applied.
    Planned,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChange {
    pub location: String,
    pub path: String,
    pub action: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conflict {
    pub location: String,
    pub path: String,
    pub local_modified: Option<DateTime<Utc>>,
    pub cloud_modified: Option<DateTime<Utc>>,
    pub local_exists: bool,
    pub cloud_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedLocation {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub status: SyncStatus,
    pub locations: Vec<ResolvedLocation>,
    pub changes: Vec<FileChange>,
    pub conflicts: Vec<Conflict>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SyncOptions {
    pub resolution: Resolution,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalFile {
    pub abs: PathBuf,
    pub md5: String,
    pub modified: DateTime<Utc>,
}

/// Per-file decision before conflicts are resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Act(Action),
    /// Both sides changed and both exist: compare contents before calling it a conflict.
    CompareContents,
    Conflict,
    /// Unchanged on both sides.
    Keep,
    /// Gone on both sides; drop from the snapshot.
    Forget,
}

fn decide(local: Option<&LocalFile>, cloud: Option<&CloudFile>, snap: Option<&FileState>) -> Decision {
    let local_changed = local.map(|l| &l.md5) != snap.map(|s| &s.local_md5);
    let cloud_changed = cloud.map(|c| &c.hash) != snap.map(|s| &s.cloud_hash);
    match (local_changed, cloud_changed, local.is_some(), cloud.is_some()) {
        (_, _, false, false) => Decision::Forget,
        (false, false, _, _) => Decision::Keep,
        (true, false, true, _) => Decision::Act(Action::Upload),
        (true, false, false, _) => Decision::Act(Action::DeleteCloud),
        (false, true, _, true) => Decision::Act(Action::Download),
        (false, true, _, false) => Decision::Act(Action::DeleteLocal),
        (true, true, true, true) => Decision::CompareContents,
        (true, true, _, _) => Decision::Conflict,
    }
}

/// Look up the game's save folders without syncing.
pub async fn save_locations(
    session: &mut Session,
    game: &InstalledGame,
    ctx: &PathContext,
) -> Result<(String, SaveConfig, Vec<ResolvedLocation>)> {
    let client_id = match &game.client_id {
        Some(id) => id.clone(),
        None => session.game_credentials(game.id).await?.client_id,
    };
    let config = locations::fetch_save_config(session.http(), &client_id).await?;
    let mut resolved = Vec::new();
    for loc in &config.locations {
        let path = if loc.name == locations::DEFAULT_LOCATION && loc.template.is_empty() {
            ctx.default_location(&client_id)?
        } else {
            ctx.resolve(&loc.template, &game.path)?
        };
        resolved.push(ResolvedLocation { name: loc.name.clone(), path });
    }
    Ok((client_id, config, resolved))
}

pub async fn sync_game(
    session: &mut Session,
    game: &InstalledGame,
    ctx: &PathContext,
    opts: SyncOptions,
) -> Result<SyncReport> {
    let (_, config, resolved) = save_locations(session, game, ctx).await?;
    let mut report = SyncReport {
        status: SyncStatus::Disabled,
        locations: resolved.clone(),
        changes: Vec::new(),
        conflicts: Vec::new(),
    };
    if !config.enabled || resolved.is_empty() {
        return Ok(report);
    }

    let creds = session.game_credentials(game.id).await?;
    let token = session.game_token(&creds).await?;
    let user_id = session.tokens().user_id.clone();
    let cloud = CloudStorage::new(session.http().clone(), &user_id, &creds.client_id, token);

    let all_cloud = cloud.list().await?;
    let mut state = store::load_sync_state(game.id).await?;

    // Plan every location first so a conflict anywhere blocks the whole sync.
    struct Planned {
        name: String,
        dir: PathBuf,
        local: BTreeMap<String, LocalFile>,
        remote: BTreeMap<String, CloudFile>,
        decisions: Vec<(String, Decision)>,
    }
    let mut plans = Vec::new();
    for loc in &resolved {
        let local = scan_dir(&loc.path)?;
        let prefix = format!("{}/", loc.name);
        let remote: BTreeMap<String, CloudFile> = all_cloud
            .iter()
            .filter_map(|f| Some((f.name.strip_prefix(&prefix)?.to_owned(), f.clone())))
            .filter(|(rel, _)| !rel.is_empty())
            .collect();
        // An empty (or missing) folder whose snapshot had files is far more
        // likely a new or deleted prefix than a player deleting every save,
        // so treat it as a first sync: download, never delete from the cloud.
        let snap = state
            .locations
            .get(&loc.name)
            .filter(|s| s.dir.as_ref().is_none_or(|d| *d == loc.path))
            .filter(|s| !(local.is_empty() && !s.files.is_empty()))
            .map(|s| &s.files);
        let keys: BTreeSet<&String> = local
            .keys()
            .chain(remote.keys())
            .chain(snap.into_iter().flat_map(|s| s.keys()))
            .collect();
        let decisions = keys
            .into_iter()
            .map(|rel| {
                let d = decide(local.get(rel), remote.get(rel), snap.and_then(|s| s.get(rel)));
                (rel.clone(), d)
            })
            .collect();
        plans.push(Planned { name: loc.name.clone(), dir: loc.path.clone(), local, remote, decisions });
    }

    // Both sides changed: only a real conflict if the contents differ.
    // Downloads are kept and reused if the file ends up being downloaded.
    let to_compare: Vec<(String, String)> = plans
        .iter()
        .flat_map(|p| {
            p.decisions
                .iter()
                .filter(|(_, d)| *d == Decision::CompareContents)
                .map(|(rel, _)| (p.name.clone(), rel.clone()))
        })
        .collect();
    let mut fetched = download_all(&cloud, to_compare).await?;
    for plan in &mut plans {
        for (rel, d) in &mut plan.decisions {
            if *d == Decision::CompareContents {
                let dl = &fetched[&(plan.name.clone(), rel.clone())];
                let same = format!("{:x}", md5::compute(&dl.data)) == plan.local[rel.as_str()].md5;
                *d = if same { Decision::Keep } else { Decision::Conflict };
            }
            if *d == Decision::Conflict {
                let (l, c) = (plan.local.get(rel), plan.remote.get(rel));
                report.conflicts.push(Conflict {
                    location: plan.name.clone(),
                    path: rel.clone(),
                    local_modified: l.map(|l| l.modified),
                    cloud_modified: c.and_then(|c| c.last_modified.as_deref()).and_then(cloud::parse_time),
                    local_exists: l.is_some(),
                    cloud_exists: c.is_some(),
                });
            }
        }
    }

    // Turn conflicts into actions according to the user's choice.
    for plan in &mut plans {
        for (rel, d) in &mut plan.decisions {
            if *d != Decision::Conflict {
                continue;
            }
            let (l, c) = (plan.local.contains_key(rel), plan.remote.contains_key(rel));
            *d = match opts.resolution {
                Resolution::Ask => continue,
                Resolution::KeepLocal if l => Decision::Act(Action::Upload),
                Resolution::KeepLocal => Decision::Act(Action::DeleteCloud),
                Resolution::KeepCloud if c => Decision::Act(Action::Download),
                Resolution::KeepCloud => Decision::Act(Action::DeleteLocal),
            };
        }
        for (rel, d) in &plan.decisions {
            if let Decision::Act(action) = d {
                report.changes.push(FileChange { location: plan.name.clone(), path: rel.clone(), action: *action });
            }
        }
    }

    if !report.conflicts.is_empty() && opts.resolution == Resolution::Ask {
        report.status = SyncStatus::Conflict;
        report.changes.clear();
        return Ok(report);
    }
    if opts.dry_run {
        report.status = SyncStatus::Planned;
        return Ok(report);
    }

    // Network work first, in parallel: downloads, uploads, cloud deletes.
    let to_download: Vec<(String, String)> = plans
        .iter()
        .flat_map(|p| {
            p.decisions
                .iter()
                .filter(|(rel, d)| {
                    *d == Decision::Act(Action::Download) && !fetched.contains_key(&(p.name.clone(), rel.clone()))
                })
                .map(|(rel, _)| (p.name.clone(), rel.clone()))
        })
        .collect();
    fetched.extend(download_all(&cloud, to_download).await?);

    let cloud_ops: Vec<(String, String, Action, Option<LocalFile>)> = plans
        .iter()
        .flat_map(|p| {
            p.decisions.iter().filter_map(|(rel, d)| match d {
                Decision::Act(a @ (Action::Upload | Action::DeleteCloud)) => {
                    Some((p.name.clone(), rel.clone(), *a, p.local.get(rel).cloned()))
                }
                _ => None,
            })
        })
        .collect();
    let mut uploaded: BTreeMap<(String, String), String> = BTreeMap::new();
    let results: Vec<Result<Option<((String, String), String)>>> = stream::iter(cloud_ops)
        .map(|(loc, rel, action, local)| {
            let cloud = cloud.clone();
            async move {
                let name = format!("{loc}/{rel}");
                if action == Action::DeleteCloud {
                    cloud.delete(&name).await?;
                    return Ok(None);
                }
                let l = local.expect("upload only planned for existing files");
                let data = tokio::fs::read(&l.abs).await?;
                let hash = cloud.upload(&name, &data, l.modified).await?;
                Ok(Some(((loc, rel), hash)))
            }
        })
        .buffer_unordered(PARALLEL_TRANSFERS)
        .collect()
        .await;
    for r in results {
        if let Some((key, hash)) = r? {
            uploaded.insert(key, hash);
        }
    }

    // Then local file changes and the new snapshot.
    let backup = Backup::new(game.id)?;
    let now = Utc::now();
    for plan in plans {
        let loc_state = state.locations.entry(plan.name.clone()).or_default();
        if loc_state.dir.as_ref().is_some_and(|d| *d != plan.dir) {
            loc_state.files.clear();
        }
        loc_state.dir = Some(plan.dir.clone());
        for (rel, d) in plan.decisions {
            let key = (plan.name.clone(), rel.clone());
            let local = plan.local.get(&rel);
            let remote = plan.remote.get(&rel);
            match d {
                Decision::Keep => {
                    if let (Some(l), Some(c)) = (local, remote) {
                        loc_state.files.insert(rel, FileState { local_md5: l.md5.clone(), cloud_hash: c.hash.clone() });
                    }
                }
                Decision::Forget | Decision::Act(Action::DeleteCloud) => {
                    loc_state.files.remove(&rel);
                }
                Decision::Act(Action::DeleteLocal) => {
                    let l = local.expect("delete-local only planned for existing files");
                    backup.save(&plan.name, &rel, &l.abs)?;
                    std::fs::remove_file(&l.abs)?;
                    loc_state.files.remove(&rel);
                }
                Decision::Act(Action::Upload) => {
                    let l = local.expect("upload only planned for existing files");
                    let hash = uploaded.remove(&key).expect("uploaded above");
                    loc_state.files.insert(rel, FileState { local_md5: l.md5.clone(), cloud_hash: hash });
                }
                Decision::Act(Action::Download) => {
                    let c = remote.expect("download only planned for existing cloud files");
                    let dl = fetched.remove(&key).expect("downloaded above");
                    let abs = rel_to_path(&plan.dir, &rel);
                    if abs.exists() {
                        backup.save(&plan.name, &rel, &abs)?;
                    }
                    if let Some(parent) = abs.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&abs, &dl.data)?;
                    let mtime = dl
                        .modified
                        .or_else(|| c.last_modified.as_deref().and_then(cloud::parse_time))
                        .unwrap_or(now);
                    let _ = filetime::set_file_mtime(&abs, filetime::FileTime::from_unix_time(mtime.timestamp(), 0));
                    loc_state.files.insert(
                        rel,
                        FileState { local_md5: format!("{:x}", md5::compute(&dl.data)), cloud_hash: c.hash.clone() },
                    );
                }
                Decision::Conflict | Decision::CompareContents => unreachable!("resolved above"),
            }
        }
        loc_state.last_sync = Some(now);
    }
    store::save_sync_state(game.id, &state).await?;
    backup.prune();
    report.status = SyncStatus::Synced;
    Ok(report)
}

/// Download many cloud files concurrently, keyed by (location, relative path).
async fn download_all(
    cloud: &CloudStorage,
    files: Vec<(String, String)>,
) -> Result<BTreeMap<(String, String), cloud::Downloaded>> {
    stream::iter(files)
        .map(|(loc, rel)| {
            let cloud = cloud.clone();
            async move {
                let dl = cloud.download(&format!("{loc}/{rel}")).await?;
                Ok(((loc, rel), dl))
            }
        })
        .buffer_unordered(PARALLEL_TRANSFERS)
        .collect::<Vec<Result<_>>>()
        .await
        .into_iter()
        .collect()
}

/// All files under `dir`, keyed by `/`-separated relative path.
fn scan_dir(dir: &Path) -> Result<BTreeMap<String, LocalFile>> {
    let mut out = BTreeMap::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            let path = entry.path();
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                let rel = path
                    .strip_prefix(dir)
                    .expect("walked from dir")
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let data = std::fs::read(&path)?;
                let modified = entry.metadata()?.modified().map(DateTime::<Utc>::from).unwrap_or_else(|_| Utc::now());
                out.insert(rel, LocalFile { abs: path, md5: format!("{:x}", md5::compute(&data)), modified });
            }
        }
    }
    Ok(out)
}

fn rel_to_path(dir: &Path, rel: &str) -> PathBuf {
    let mut p = dir.to_path_buf();
    for part in rel.split('/').filter(|p| !p.is_empty() && *p != "." && *p != "..") {
        p.push(part);
    }
    p
}

/// Copies of local files taken before they are overwritten or deleted.
struct Backup {
    root: PathBuf,
    dir: PathBuf,
}

impl Backup {
    fn new(product_id: u64) -> Result<Self> {
        let root = store::save_backup_dir(product_id)?;
        let dir = root.join(Utc::now().format("%Y%m%d-%H%M%S").to_string());
        Ok(Self { root, dir })
    }

    fn save(&self, location: &str, rel: &str, src: &Path) -> Result<()> {
        let dest = rel_to_path(&self.dir.join(location), rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dest)?;
        Ok(())
    }

    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.root) else { return };
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        let excess = dirs.len().saturating_sub(KEEP_BACKUPS);
        for d in &dirs[..excess] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(md5: &str) -> LocalFile {
        LocalFile { abs: PathBuf::new(), md5: md5.into(), modified: Utc::now() }
    }
    fn remote(hash: &str) -> CloudFile {
        CloudFile { name: String::new(), hash: hash.into(), last_modified: None }
    }
    fn snap(l: &str, c: &str) -> FileState {
        FileState { local_md5: l.into(), cloud_hash: c.into() }
    }

    #[test]
    fn first_sync() {
        assert_eq!(decide(Some(&local("a")), None, None), Decision::Act(Action::Upload));
        assert_eq!(decide(None, Some(&remote("x")), None), Decision::Act(Action::Download));
        assert_eq!(decide(Some(&local("a")), Some(&remote("x")), None), Decision::CompareContents);
    }

    #[test]
    fn one_side_changed() {
        let s = snap("a", "x");
        assert_eq!(decide(Some(&local("a")), Some(&remote("x")), Some(&s)), Decision::Keep);
        assert_eq!(decide(Some(&local("b")), Some(&remote("x")), Some(&s)), Decision::Act(Action::Upload));
        assert_eq!(decide(Some(&local("a")), Some(&remote("y")), Some(&s)), Decision::Act(Action::Download));
        assert_eq!(decide(None, Some(&remote("x")), Some(&s)), Decision::Act(Action::DeleteCloud));
        assert_eq!(decide(Some(&local("a")), None, Some(&s)), Decision::Act(Action::DeleteLocal));
    }

    #[test]
    fn both_sides_changed() {
        let s = snap("a", "x");
        assert_eq!(decide(Some(&local("b")), Some(&remote("y")), Some(&s)), Decision::CompareContents);
        assert_eq!(decide(None, Some(&remote("y")), Some(&s)), Decision::Conflict);
        assert_eq!(decide(Some(&local("b")), None, Some(&s)), Decision::Conflict);
        assert_eq!(decide(None, None, Some(&s)), Decision::Forget);
    }
}

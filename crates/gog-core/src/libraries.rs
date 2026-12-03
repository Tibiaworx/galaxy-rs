//! Game locations ("libraries"): folders games are installed into, like
//! Steam's library folders. One is the default for new installs
//! (`~/Games/GOG` unless changed); others can be on an SD card or another
//! drive. Every location is scanned for GOG games, so games already on a
//! card show up, and games whose card or drive is missing are remembered
//! (with their names) so they can be shown as "not connected".

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::store;

#[derive(Debug, Clone, Serialize)]
pub struct Library {
    pub path: PathBuf,
    /// New games go here unless another location is picked.
    pub default: bool,
    /// The folder (or the drive it's on) is there right now.
    pub available: bool,
    /// Free bytes on its drive, if known.
    pub free: Option<u64>,
    /// "SD card", the drive's name, or "Internal".
    pub label: String,
}

/// A mounted SD card or external drive that could hold games.
#[derive(Debug, Clone, Serialize)]
pub struct Drive {
    pub mount: PathBuf,
    pub label: String,
    pub free: Option<u64>,
    /// Where a location on it would go (`<drive>/Games/GOG`).
    pub suggested: PathBuf,
}

/// A game galaxy-rs knows about whose folder isn't there (card removed…).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MissingGame {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
}

/// A path with its links resolved, so two spellings of one folder compare
/// equal (on Fedora Atomic systems such as Bazzite, `/home` is a link to
/// `/var/home`). Works for paths that don't exist (yet, or any more): the
/// deepest existing folder is resolved and the rest appended.
pub fn real_path(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    for base in path.ancestors() {
        if let Ok(real) = base.canonicalize() {
            return match path.strip_prefix(base) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path
}

/// Whether two paths are the same folder.
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || real_path(a) == real_path(b)
}

fn home_default() -> Result<PathBuf> {
    Ok(dirs::home_dir().ok_or(Error::MissingFolder("home"))?.join("Games").join("GOG"))
}

/// The default location for new installs.
pub async fn default_library() -> Result<PathBuf> {
    match store::load_settings().await?.install_root {
        Some(root) => Ok(root),
        None => home_default(),
    }
}

/// All locations, default first.
pub async fn libraries() -> Result<Vec<Library>> {
    let settings = store::load_settings().await?;
    let default = match &settings.install_root {
        Some(root) => root.clone(),
        None => home_default()?,
    };
    let mounts = mounts();
    let mut paths = vec![default.clone()];
    for p in settings.libraries {
        if !paths.iter().any(|x| same_path(x, &p)) {
            paths.push(p);
        }
    }
    Ok(paths
        .into_iter()
        .map(|path| {
            let mount = mounts.iter().filter(|m| path.starts_with(&m.mount)).max_by_key(|m| m.mount.as_os_str().len());
            // On removable media a location is there only while its drive is
            // mounted; internal ones are created when first needed.
            let available = if path_on_removable_root(&path) { mount.is_some() } else { true };
            Library {
                default: same_path(&path, &default),
                free: free_space(&path),
                label: mount.map(|m| m.label.clone()).unwrap_or_else(|| "Internal".into()),
                available,
                path,
            }
        })
        .collect())
}

/// Under a removable-media root (`/run/media`, `/media`), where the folder
/// only exists while the drive is mounted.
fn path_on_removable_root(path: &Path) -> bool {
    ["/run/media", "/media"].iter().any(|r| path.starts_with(r))
}

/// Add a location (created if needed). Optionally make it the default.
pub async fn add_library(path: &Path, make_default: bool) -> Result<()> {
    tokio::fs::create_dir_all(path).await?;
    // Kept as given (e.g. `/home/…`), compared by where it really is.
    let path = std::path::absolute(path)?;
    let mut settings = store::load_settings().await?;
    let default = match &settings.install_root {
        Some(p) => p.clone(),
        None => home_default()?,
    };
    let known = same_path(&default, &path) || settings.libraries.iter().any(|p| same_path(p, &path));
    if !known {
        settings.libraries.push(path.clone());
    }
    if make_default {
        set_default_in(&mut settings, path)?;
    }
    store::save_settings(&settings).await
}

fn set_default_in(settings: &mut store::Settings, path: PathBuf) -> Result<()> {
    // The old default stays as a normal location.
    let old = match settings.install_root.take() {
        Some(p) => p,
        None => home_default()?,
    };
    if !same_path(&old, &path) && !settings.libraries.iter().any(|p| same_path(p, &old)) {
        settings.libraries.insert(0, old);
    }
    settings.libraries.retain(|p| !same_path(p, &path));
    settings.install_root = Some(path);
    Ok(())
}

pub async fn set_default_library(path: &Path) -> Result<()> {
    let mut settings = store::load_settings().await?;
    set_default_in(&mut settings, path.to_path_buf())?;
    store::save_settings(&settings).await
}

/// Stop using a location. Its games are left on disk (and still listed if
/// galaxy-rs installed them). The default can't be removed.
pub async fn remove_library(path: &Path) -> Result<()> {
    let mut settings = store::load_settings().await?;
    let default = match &settings.install_root {
        Some(p) => p.clone(),
        None => home_default()?,
    };
    if same_path(&default, path) {
        return Err(Error::DefaultLibrary);
    }
    settings.libraries.retain(|p| !same_path(p, path));
    store::save_settings(&settings).await
}

/// Free bytes on the drive holding `dir` (or its nearest existing parent).
pub fn free_space(dir: &Path) -> Option<u64> {
    let existing = dir.ancestors().find(|d| d.exists())?;
    let mut cmd = std::process::Command::new("df");
    cmd.args(["-B1", "--output=avail"]).arg(existing);
    crate::host_env::apply(&mut cmd);
    let out = cmd.output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().nth(1)?.trim().parse().ok()
}

struct Mount {
    mount: PathBuf,
    label: String,
}

/// `/proc/mounts` escapes spaces and the like as `\040`.
fn unescape_mount(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let code: String = chars.by_ref().take(3).collect();
            if let Ok(n) = u8::from_str_radix(&code, 8) {
                out.push(n as char);
                continue;
            }
            out.push('\\');
            out.push_str(&code);
        } else {
            out.push(c);
        }
    }
    out
}

/// Removable media mounts: SD cards and USB/external drives, as desktop
/// environments and SteamOS mount them (`/run/media/…`, `/media/…`).
fn mounts() -> Vec<Mount> {
    let text = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    parse_mounts(&text)
}

fn parse_mounts(text: &str) -> Vec<Mount> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(device), Some(mount)) = (parts.next(), parts.next()) else { continue };
        let mount = PathBuf::from(unescape_mount(mount));
        if !device.starts_with("/dev/") || !path_on_removable_root(&mount) {
            continue;
        }
        let name = mount.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let label = if device.starts_with("/dev/mmcblk") {
            "SD card".to_owned()
        } else if name.is_empty() {
            device.to_owned()
        } else {
            name
        };
        out.push(Mount { mount, label });
    }
    out
}

/// Mounted SD cards and drives games could go on.
pub fn drives() -> Vec<Drive> {
    let mut out: Vec<Drive> = Vec::new();
    for m in mounts() {
        if out.iter().any(|d| d.mount == m.mount) {
            continue;
        }
        out.push(Drive {
            free: free_space(&m.mount),
            suggested: m.mount.join("Games").join("GOG"),
            mount: m.mount,
            label: m.label,
        });
    }
    out
}

/// Game folders directly inside a location (each with a `goggame-*.info`).
pub fn scan(library: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(library) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            std::fs::read_dir(p).into_iter().flatten().flatten().any(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.starts_with("goggame-") && n.ends_with(".info")
            })
        })
        .collect();
    dirs.sort();
    dirs
}

/// Remember a game's folder and name, so it can be listed when its drive
/// isn't connected.
pub(crate) async fn remember(found: &[(PathBuf, u64, String)]) -> Result<()> {
    let mut known = load_known().await?;
    let mut changed = false;
    for (path, id, name) in found {
        let entry = KnownGame { id: *id, name: name.clone() };
        if known.get(path) != Some(&entry) {
            known.insert(path.clone(), entry);
            changed = true;
        }
    }
    if changed {
        store::save_known_games(&known).await?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownGame {
    pub id: u64,
    pub name: String,
}

async fn load_known() -> Result<BTreeMap<PathBuf, KnownGame>> {
    Ok(store::load_known_games().await?.unwrap_or_default())
}

/// Games galaxy-rs knows about whose folders aren't there: added or
/// installed ones (or found in a location) on a drive that isn't connected.
pub async fn missing_games() -> Result<Vec<MissingGame>> {
    let known = load_known().await?;
    let manual = store::load_manual_installs().await?;
    let libs = libraries().await?;
    let mut out = Vec::new();
    for (path, game) in known {
        if path.exists() {
            continue;
        }
        let referenced = manual.iter().any(|m| same_path(m, &path))
            || libs.iter().any(|l| path.parent().is_some_and(|parent| same_path(parent, &l.path)));
        if referenced {
            out.push(MissingGame { id: game.id, name: game.name, path });
        }
    }
    out.sort_by_key(|g| g.name.to_lowercase());
    Ok(out)
}

/// Stop listing a missing game (it stays wherever it is).
pub async fn forget(path: &Path) -> Result<()> {
    let mut known = load_known().await?;
    known.retain(|p, _| !same_path(p, path));
    store::save_known_games(&known).await?;
    crate::installed::remove_manual_install(path).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sd_cards_and_drives() {
        let text = "\
/dev/nvme0n1p2 / ext4 rw 0 0
/dev/mmcblk0p1 /run/media/deck/Games\\040Card ext4 rw 0 0
/dev/sdb1 /media/me/USB ext4 rw 0 0
tmpfs /run/media tmpfs rw 0 0
/dev/sda1 /home ext4 rw 0 0";
        let m = parse_mounts(text);
        let found: Vec<(&str, &str)> = m.iter().map(|m| (m.mount.to_str().unwrap(), m.label.as_str())).collect();
        assert_eq!(found, [("/run/media/deck/Games Card", "SD card"), ("/media/me/USB", "USB")]);
    }

    #[test]
    fn unescapes_mount_points() {
        assert_eq!(unescape_mount(r"/run/media/a\040b\134c"), r"/run/media/a b\c");
    }

    #[cfg(unix)]
    #[test]
    fn compares_paths_through_links() {
        let root = std::env::temp_dir().join(format!("galaxy-rs-real-{}", std::process::id()));
        std::fs::create_dir_all(root.join("var/home/me/Games")).unwrap();
        std::os::unix::fs::symlink(root.join("var/home"), root.join("home")).unwrap();
        let via_link = root.join("home/me/Games");
        let real = root.join("var/home/me/Games");
        assert!(same_path(&via_link, &real));
        // Folders that don't exist (yet) too.
        assert!(same_path(&via_link.join("GOG/New Game"), &real.join("GOG/New Game")));
        assert!(!same_path(&via_link, &root.join("var/home/me/Other")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scans_for_game_folders() {
        let root = std::env::temp_dir().join(format!("galaxy-rs-lib-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Game A")).unwrap();
        std::fs::create_dir_all(root.join("Not a game")).unwrap();
        std::fs::write(root.join("Game A/goggame-1.info"), "{}").unwrap();
        let found = scan(&root);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [root.join("Game A")]);
    }
}

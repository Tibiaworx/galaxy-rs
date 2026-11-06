//! Adding games to Steam as non-Steam shortcuts (for the Steam Deck).
//!
//! Steam keeps non-Steam games in `userdata/<account>/config/shortcuts.vdf`,
//! a binary KeyValues file, and custom artwork in `config/grid/`. The
//! shortcut runs a small script, `~/.local/share/galaxy-rs/steam/<id>.sh`,
//! which starts galaxy-rs in play mode: sync GOG cloud saves, play with
//! Proton, sync again (so saves made on the Deck end up in GOG's cloud).
//!
//! Steam only reads shortcuts.vdf when it starts, and writes its own copy
//! when they change, so it must be closed while we edit the file.

use std::path::{Path, PathBuf};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

use crate::error::{Error, Result};
use crate::installed::InstalledGame;
use crate::proton::steam_roots;
use crate::store;

/// A binary KeyValues node. Strings are kept as bytes so files round-trip exactly.
#[derive(Debug, Clone, PartialEq)]
pub enum Vdf {
    Map(Vec<(Vec<u8>, Vdf)>),
    Str(Vec<u8>),
    Int(u32),
    Float(f32),
    U64(u64),
}

const MAP: u8 = 0x00;
const STR: u8 = 0x01;
const INT: u8 = 0x02;
const FLOAT: u8 = 0x03;
const U64: u8 = 0x07;
const END: u8 = 0x08;

impl Vdf {
    /// Parse a whole binary VDF file (an implicit top-level map).
    pub fn parse(data: &[u8]) -> Result<Vdf> {
        let mut pos = 0;
        let map = parse_map(data, &mut pos)?;
        Ok(Vdf::Map(map))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if let Vdf::Map(entries) = self {
            write_map(entries, &mut out);
        }
        out
    }

    pub fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Map(entries) => entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(key.as_bytes())).map(|(_, v)| v),
            _ => None,
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Vdf> {
        match self {
            Vdf::Map(entries) => {
                entries.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key.as_bytes())).map(|(_, v)| v)
            }
            _ => None,
        }
    }

    /// Set a key, replacing it in place or appending it.
    fn set(&mut self, key: &str, value: Vdf) {
        if let Some(v) = self.get_mut(key) {
            *v = value;
        } else if let Vdf::Map(entries) = self {
            entries.push((key.as_bytes().to_vec(), value));
        }
    }

    fn str(&self) -> Option<&[u8]> {
        match self {
            Vdf::Str(s) => Some(s),
            _ => None,
        }
    }
}

fn bad(msg: &str) -> Error {
    Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("shortcuts.vdf: {msg}")))
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<Vec<u8>> {
    let end = data[*pos..].iter().position(|&b| b == 0).ok_or_else(|| bad("unterminated string"))?;
    let s = data[*pos..*pos + end].to_vec();
    *pos += end + 1;
    Ok(s)
}

fn take<const N: usize>(data: &[u8], pos: &mut usize) -> Result<[u8; N]> {
    let bytes = data.get(*pos..*pos + N).ok_or_else(|| bad("truncated"))?;
    *pos += N;
    Ok(bytes.try_into().expect("length checked"))
}

fn parse_map(data: &[u8], pos: &mut usize) -> Result<Vec<(Vec<u8>, Vdf)>> {
    let mut entries = Vec::new();
    loop {
        let Some(&kind) = data.get(*pos) else {
            // Tolerate a missing final end marker.
            return Ok(entries);
        };
        *pos += 1;
        if kind == END {
            return Ok(entries);
        }
        let key = read_cstr(data, pos)?;
        let value = match kind {
            MAP => Vdf::Map(parse_map(data, pos)?),
            STR => Vdf::Str(read_cstr(data, pos)?),
            INT => Vdf::Int(u32::from_le_bytes(take(data, pos)?)),
            FLOAT => Vdf::Float(f32::from_le_bytes(take(data, pos)?)),
            U64 => Vdf::U64(u64::from_le_bytes(take(data, pos)?)),
            other => return Err(bad(&format!("unknown type {other:#x}"))),
        };
        entries.push((key, value));
    }
}

fn write_map(entries: &[(Vec<u8>, Vdf)], out: &mut Vec<u8>) {
    for (key, value) in entries {
        let kind = match value {
            Vdf::Map(_) => MAP,
            Vdf::Str(_) => STR,
            Vdf::Int(_) => INT,
            Vdf::Float(_) => FLOAT,
            Vdf::U64(_) => U64,
        };
        out.push(kind);
        out.extend_from_slice(key);
        out.push(0);
        match value {
            Vdf::Map(m) => write_map(m, out),
            Vdf::Str(s) => {
                out.extend_from_slice(s);
                out.push(0);
            }
            Vdf::Int(i) => out.extend_from_slice(&i.to_le_bytes()),
            Vdf::Float(f) => out.extend_from_slice(&f.to_le_bytes()),
            Vdf::U64(u) => out.extend_from_slice(&u.to_le_bytes()),
        }
    }
    out.push(END);
}

/// The id Steam gives a non-Steam shortcut: CRC32 of its target and name,
/// with the top bit set. Artwork in `grid/` is named after it.
pub fn shortcut_appid(exe: &str, name: &str) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(exe.as_bytes());
    crc.update(name.as_bytes());
    crc.sum() | 0x8000_0000
}

/// `userdata/<account>/config` folders to add shortcuts to: the most recently
/// logged-in account if Steam says which, else every account found.
pub fn user_config_dirs() -> Vec<PathBuf> {
    let mut all = Vec::new();
    let mut recent = Vec::new();
    for root in steam_roots() {
        let Ok(entries) = std::fs::read_dir(root.join("userdata")) else { continue };
        let most_recent = most_recent_account(&root);
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // "0" and "anonymous" aren't real accounts.
            if name == "0" || !name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let config = e.path().join("config");
            if most_recent.as_deref() == Some(name.as_str()) {
                recent.push(config.clone());
            }
            if !all.contains(&config) {
                all.push(config);
            }
        }
    }
    if recent.is_empty() {
        all
    } else {
        recent
    }
}

/// Account id (SteamID64 minus the base) of the `MostRecent` login.
fn most_recent_account(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("config/loginusers.vdf")).ok()?;
    let mut current: Option<u64> = None;
    for line in text.lines() {
        let parts: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
        match parts.as_slice() {
            [id] if id.len() == 17 => current = id.parse().ok(),
            [key, value] if key.eq_ignore_ascii_case("MostRecent") && *value == "1" => {
                return current.map(|id| (id - 76_561_197_960_265_728).to_string());
            }
            _ => {}
        }
    }
    None
}

/// Whether the Steam client is running (it would overwrite our changes).
pub fn steam_running() -> bool {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    sys.processes().values().any(|p| {
        let name = p.name().to_string_lossy();
        name == "steam" || name == "steam.sh"
    })
}

/// Ask Steam to quit (`steam -shutdown`) and wait up to `timeout` for it to
/// exit. Returns whether it has.
pub async fn shutdown_steam(timeout: std::time::Duration) -> Result<bool> {
    if !steam_running() {
        return Ok(true);
    }
    let mut cmd = std::process::Command::new("steam");
    cmd.arg("-shutdown").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::host_env::apply(&mut cmd);
    let _ = cmd.spawn()?.wait();
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if !steam_running() {
            // Give it a moment to finish writing its files.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Start Steam again, detached from us.
pub fn start_steam() -> Result<()> {
    let mut cmd = std::process::Command::new("steam");
    crate::host_env::apply(&mut cmd);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()?;
    Ok(())
}

/// Artwork for Steam's library, as image URLs.
#[derive(Debug, Clone, Default)]
pub struct Artwork {
    /// Vertical cover (library grid).
    pub portrait: Option<String>,
    /// Wide capsule (recent games, Big Picture).
    pub header: Option<String>,
    /// Banner at the top of the game's page.
    pub hero: Option<String>,
    /// Logo shown over the hero.
    pub logo: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AddedShortcut {
    pub appid: u32,
    pub script: PathBuf,
    /// shortcuts.vdf files written (one per Steam account).
    pub files: Vec<PathBuf>,
}

/// Single-quote for `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The launch script for a game's Steam shortcut.
pub fn script_path(product_id: u64) -> Result<PathBuf> {
    Ok(store::data_dir()?.join("steam").join(format!("{product_id}.sh")))
}

/// Whether galaxy-rs added this game to Steam (its launch script exists).
pub fn has_shortcut(product_id: u64) -> bool {
    script_path(product_id).is_ok_and(|p| p.is_file())
}

/// Remove a game's Steam shortcut, its artwork and its launch script.
/// Steam must not be running. Returns how many shortcuts were removed.
pub fn remove_shortcut(product_id: u64) -> Result<usize> {
    if steam_running() {
        return Err(Error::SteamRunning);
    }
    remove_shortcut_in(&user_config_dirs(), product_id)
}

/// [`remove_shortcut`] in the given `userdata/<account>/config` folders.
pub fn remove_shortcut_in(configs: &[PathBuf], product_id: u64) -> Result<usize> {
    let script = script_path(product_id)?;
    let exe = format!("\"{}\"", script.display());
    let mut removed = 0;
    for config in configs {
        let path = config.join("shortcuts.vdf");
        let Ok(data) = std::fs::read(&path) else { continue };
        let mut root = Vdf::parse(&data)?;
        let Some(Vdf::Map(list)) = root.get_mut("shortcuts") else { continue };
        let before = list.len();
        let mut appids = Vec::new();
        list.retain(|(_, s)| {
            let ours = s.get("Exe").and_then(Vdf::str) == Some(exe.as_bytes());
            if ours {
                if let Some(Vdf::Int(id)) = s.get("appid") {
                    appids.push(*id);
                }
            }
            !ours
        });
        if list.len() == before {
            continue;
        }
        removed += before - list.len();
        // Entries are keyed "0", "1", …; keep them in sequence.
        for (i, (key, _)) in list.iter_mut().enumerate() {
            *key = i.to_string().into_bytes();
        }
        std::fs::write(config.join("shortcuts.vdf.galaxy-rs.bak"), &data)?;
        let tmp = config.join("shortcuts.vdf.galaxy-rs.tmp");
        std::fs::write(&tmp, root.to_bytes())?;
        std::fs::rename(&tmp, &path)?;
        for id in appids {
            for name in [format!("{id}p.jpg"), format!("{id}.jpg"), format!("{id}_hero.jpg"), format!("{id}_logo.png")] {
                let _ = std::fs::remove_file(config.join("grid").join(name));
            }
        }
    }
    match std::fs::remove_file(&script) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    Ok(removed)
}

/// Write the launch script Steam runs. `launcher` is the command that plays
/// a game, e.g. `["/path/galaxy-rs.AppImage", "--play"]`; the id is appended.
pub fn write_script(game: &InstalledGame, launcher: &[String]) -> Result<PathBuf> {
    let path = script_path(game.id)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let command: Vec<String> = launcher.iter().map(|a| sh_quote(a)).collect();
    let script = format!(
        "#!/bin/sh\n\
         # {name}, added to Steam by galaxy-rs.\n\
         # Syncs GOG cloud saves, plays the game with Proton, then syncs the saves back to GOG.\n\
         # WebKit's DMA-BUF renderer can leave the window blank under gamescope (Game Mode).\n\
         export WEBKIT_DISABLE_DMABUF_RENDERER=1\n\
         exec {command} {id} \"$@\"\n",
        name = game.name.replace('\n', " "),
        command = command.join(" "),
        id = game.id,
    );
    std::fs::write(&path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(path)
}

/// Add (or update) a game's Steam shortcut and artwork. Steam must not be
/// running. Existing shortcuts are kept; a backup of each file is written
/// next to it first.
pub async fn add_shortcut(
    http: &reqwest::Client,
    game: &InstalledGame,
    launcher: &[String],
    art: &Artwork,
) -> Result<AddedShortcut> {
    if steam_running() {
        return Err(Error::SteamRunning);
    }
    let configs = user_config_dirs();
    if configs.is_empty() {
        return Err(Error::NoSteam);
    }
    add_shortcut_in(&configs, http, game, launcher, art).await
}

/// [`add_shortcut`] into the given `userdata/<account>/config` folders.
pub async fn add_shortcut_in(
    configs: &[PathBuf],
    http: &reqwest::Client,
    game: &InstalledGame,
    launcher: &[String],
    art: &Artwork,
) -> Result<AddedShortcut> {
    let script = write_script(game, launcher)?;
    let exe = format!("\"{}\"", script.display());
    let appid = shortcut_appid(&exe, &game.name);
    let icon = std::fs::read_dir(&game.path)
        .ok()
        .and_then(|d| {
            d.flatten()
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ico")) && p.to_string_lossy().contains("goggame-"))
        })
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    let mut files = Vec::new();
    for config in configs {
        let path = config.join("shortcuts.vdf");
        let mut root = match std::fs::read(&path) {
            Ok(data) => {
                std::fs::write(config.join("shortcuts.vdf.galaxy-rs.bak"), &data)?;
                Vdf::parse(&data)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vdf::Map(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        if root.get("shortcuts").is_none() {
            root.set("shortcuts", Vdf::Map(Vec::new()));
        }
        let Some(Vdf::Map(list)) = root.get_mut("shortcuts") else { return Err(bad("shortcuts is not a map")) };

        // Ours is the one whose target is this game's script.
        let existing = list
            .iter_mut()
            .find(|(_, s)| s.get("Exe").and_then(Vdf::str) == Some(exe.as_bytes()))
            .map(|(_, s)| s);
        let entry = match existing {
            Some(e) => e,
            None => {
                let index = list.len().to_string().into_bytes();
                list.push((index, new_shortcut()));
                &mut list.last_mut().expect("just pushed").1
            }
        };
        entry.set("appid", Vdf::Int(appid));
        entry.set("AppName", Vdf::Str(game.name.clone().into_bytes()));
        entry.set("Exe", Vdf::Str(exe.clone().into_bytes()));
        entry.set("StartDir", Vdf::Str(format!("\"{}\"", game.path.display()).into_bytes()));
        entry.set("icon", Vdf::Str(icon.clone().into_bytes()));
        entry.set("LaunchOptions", Vdf::Str(Vec::new()));
        entry.set("tags", Vdf::Map(vec![(b"0".to_vec(), Vdf::Str(b"GOG".to_vec()))]));

        std::fs::create_dir_all(config)?;
        let tmp = config.join("shortcuts.vdf.galaxy-rs.tmp");
        std::fs::write(&tmp, root.to_bytes())?;
        std::fs::rename(&tmp, &path)?;
        files.push(path);

        save_artwork(http, &config.join("grid"), appid, art).await;
    }
    Ok(AddedShortcut { appid, script, files })
}

fn new_shortcut() -> Vdf {
    let s = |v: &str| Vdf::Str(v.as_bytes().to_vec());
    let k = |k: &str| k.as_bytes().to_vec();
    Vdf::Map(vec![
        (k("appid"), Vdf::Int(0)),
        (k("AppName"), s("")),
        (k("Exe"), s("")),
        (k("StartDir"), s("")),
        (k("icon"), s("")),
        (k("ShortcutPath"), s("")),
        (k("LaunchOptions"), s("")),
        (k("IsHidden"), Vdf::Int(0)),
        (k("AllowDesktopConfig"), Vdf::Int(1)),
        (k("AllowOverlay"), Vdf::Int(1)),
        (k("OpenVR"), Vdf::Int(0)),
        (k("Devkit"), Vdf::Int(0)),
        (k("DevkitGameID"), s("")),
        (k("DevkitOverrideAppID"), Vdf::Int(0)),
        (k("LastPlayTime"), Vdf::Int(0)),
        (k("FlatpakAppID"), s("")),
        (k("tags"), Vdf::Map(Vec::new())),
    ])
}

/// Download artwork into `grid/` (best effort: missing art isn't an error).
async fn save_artwork(http: &reqwest::Client, grid: &Path, appid: u32, art: &Artwork) {
    let _ = tokio::fs::create_dir_all(grid).await;
    let targets = [
        (&art.portrait, format!("{appid}p")),
        (&art.header, format!("{appid}")),
        (&art.hero, format!("{appid}_hero")),
        (&art.logo, format!("{appid}_logo")),
    ];
    for (url, stem) in targets {
        let Some(url) = url else { continue };
        let ext = if url.ends_with(".png") { "png" } else { "jpg" };
        let Ok(resp) = http.get(url).send().await else { continue };
        let Ok(bytes) = resp.error_for_status().map(|r| r.bytes()) else { continue };
        if let Ok(bytes) = bytes.await {
            let _ = tokio::fs::write(grid.join(format!("{stem}.{ext}")), &bytes).await;
        }
    }
}

/// Artwork URLs for a game from GOG's images: `library_image` is the owned
/// game's image (`…_392.jpg`), plus the product's background and logo.
pub fn artwork(library_image: Option<&str>, background: Option<String>, logo: Option<String>) -> Artwork {
    let base = library_image.map(|i| i.trim_end_matches("_392.jpg").to_owned());
    Artwork {
        portrait: base.as_ref().map(|b| format!("{b}_glx_vertical_cover.jpg")),
        header: base.as_ref().map(|b| format!("{b}_product_card_v2_mobile_slider_639.jpg")),
        hero: background.or_else(|| base.as_ref().map(|b| format!("{b}_bg_crop_1366x655.jpg"))),
        logo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shortcuts.vdf as written by Steam (one entry).
    fn sample() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(b"\x00shortcuts\x00\x000\x00");
        v.extend(b"\x02appid\x00\x32\xba\x9d\xf1");
        v.extend(b"\x01AppName\x00setup.exe\x00");
        v.extend(b"\x01Exe\x00\"/home/me/sd/setup.exe\"\x00");
        v.extend(b"\x02LastPlayTime\x00\x06\xeb\xef\x67");
        v.extend(b"\x00tags\x00\x08");
        v.extend(b"\x08\x08\x08");
        v
    }

    #[test]
    fn round_trips_binary_vdf() {
        let data = sample();
        let vdf = Vdf::parse(&data).unwrap();
        assert_eq!(vdf.to_bytes(), data);
        let entry = vdf.get("shortcuts").unwrap().get("0").unwrap();
        assert_eq!(entry.get("AppName").unwrap().str().unwrap(), b"setup.exe");
        assert_eq!(entry.get("appid"), Some(&Vdf::Int(0xf19dba32)));
    }

    #[test]
    fn computes_shortcut_ids_like_steam() {
        // The top bit is always set, so the id never clashes with a Steam app.
        let id = shortcut_appid("\"/x/1.sh\"", "Game");
        assert!(id & 0x8000_0000 != 0);
        assert_eq!(id, shortcut_appid("\"/x/1.sh\"", "Game"));
        assert_ne!(id, shortcut_appid("\"/x/2.sh\"", "Game"));
    }

    #[tokio::test]
    async fn adding_then_removing_leaves_shortcuts_as_they_were() {
        let config = std::env::temp_dir().join(format!("galaxy-rs-steam-{}", std::process::id()));
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("shortcuts.vdf"), sample()).unwrap();
        let game = InstalledGame {
            id: 999_999_001,
            name: "Test Game".into(),
            path: "/games/test".into(),
            client_id: None,
            play_tasks: Vec::new(),
            source: crate::installed::InstallSource::Manual,
            managed: true,
        };
        let configs = [config.clone()];
        let http = reqwest::Client::new();
        let added = add_shortcut_in(&configs, &http, &game, &["/bin/galaxy".into(), "--play".into()], &Artwork::default())
            .await
            .unwrap();
        // Adding again updates the same entry.
        add_shortcut_in(&configs, &http, &game, &["/bin/galaxy".into(), "--play".into()], &Artwork::default()).await.unwrap();
        let vdf = Vdf::parse(&std::fs::read(config.join("shortcuts.vdf")).unwrap()).unwrap();
        let Some(Vdf::Map(list)) = vdf.get("shortcuts") else { panic!("no shortcuts") };
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].1.get("appid"), Some(&Vdf::Int(added.appid)));
        assert!(added.script.is_file());

        assert_eq!(remove_shortcut_in(&configs, game.id).unwrap(), 1);
        let after = std::fs::read(config.join("shortcuts.vdf")).unwrap();
        std::fs::remove_dir_all(&config).unwrap();
        assert_eq!(after, sample());
        assert!(!added.script.exists());
    }

    #[test]
    fn quotes_for_sh() {
        assert_eq!(sh_quote("/a b/it's"), r"'/a b/it'\''s'");
    }

    #[test]
    fn builds_artwork_urls() {
        let a = artwork(Some("https://i/abc_392.jpg"), None, Some("https://i/l.png".into()));
        assert_eq!(a.portrait.as_deref(), Some("https://i/abc_glx_vertical_cover.jpg"));
        assert_eq!(a.hero.as_deref(), Some("https://i/abc_bg_crop_1366x655.jpg"));
        assert_eq!(a.logo.as_deref(), Some("https://i/l.png"));
    }
}

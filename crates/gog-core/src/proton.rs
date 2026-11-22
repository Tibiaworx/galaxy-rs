//! Running Windows games on Linux through Proton (or plain Wine).
//!
//! Proton builds are found in Steam's install (`steamapps/common/Proton*`, in
//! every Steam library) and in `compatibilitytools.d` (GE-Proton and friends).
//! Each game gets its own prefix under `~/.local/share/galaxy-rs/prefixes/<id>`,
//! laid out like Steam's `compatdata/<appid>`, so the Wine prefix itself is
//! `<that>/pfx` and the Windows user is `steamuser`.
//!
//! Proton 5.13+ expects to run inside the Steam Linux Runtime container
//! (`require_tool_appid` in its `toolmanifest.vdf`); when that runtime is
//! installed we start Proton through it, the same way Steam does.
//!
//! Proton's per-game fixes are keyed by game. Like Heroic and Lutris, we look
//! the GOG product up in the umu database (umu.openwinecomponents.org): an id
//! like `umu-108710` means Steam app 108710, so we pass that as the Steam app
//! id; GE-Proton's protonfixes and Valve Proton's own game settings then
//! apply. Auto prefers GE-Proton, since Valve's Proton has no fixes for
//! games bought outside Steam.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::installed::InstalledGame;
use crate::saves::PathContext;
use crate::store;

/// User the Windows side runs as in a Proton prefix.
const PROTON_USER: &str = "steamuser";
/// Steam app ids of the Linux runtimes Proton may ask for.
const RUNTIMES: &[(&str, &str)] = &[
    ("1628350", "SteamLinuxRuntime_sniper"),
    ("1391110", "SteamLinuxRuntime_soldier"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtonVersion {
    /// Folder name, e.g. `GE-Proton9-10` or `Proton - Experimental`.
    pub name: String,
    pub path: PathBuf,
    /// Contents of the `version` file (build time + version string).
    pub version: String,
    /// The Steam Linux Runtime folder Proton should run in, if it needs one
    /// and it's installed.
    pub runtime: Option<PathBuf>,
    /// Ships protonfixes (GE-Proton), which fix many non-Steam games on launch.
    pub has_fixes: bool,
    /// Downloaded by galaxy-rs (so it can also remove it).
    #[serde(default)]
    pub managed: bool,
}

impl ProtonVersion {
    fn build_time(&self) -> u64 {
        self.version.split_whitespace().next().and_then(|t| t.parse().ok()).unwrap_or(0)
    }
}

/// How a game is started. Saved per game, with a default for all games.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Runner {
    /// Native builds run directly; Windows builds use the newest Proton, or
    /// Wine if no Proton is installed.
    #[default]
    Auto,
    Proton { name: String },
    /// System Wine, using `$WINEPREFIX` (default `~/.wine`).
    Wine,
    /// Run the launch task as is.
    Native,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunnerSettings {
    #[serde(default)]
    pub default: Runner,
    #[serde(default)]
    pub games: HashMap<u64, Runner>,
    /// Games that run in an existing prefix (`compatdata/<appid>`) instead of
    /// their own, e.g. ones taken over from Windows Galaxy, which share its prefix.
    #[serde(default)]
    pub prefixes: HashMap<u64, PathBuf>,
}

impl RunnerSettings {
    pub async fn load() -> Result<Self> {
        Ok(store::load_runner_settings().await?.unwrap_or_default())
    }

    pub async fn save(&self) -> Result<()> {
        store::save_runner_settings(self).await
    }

    pub fn for_game(&self, id: u64) -> &Runner {
        self.games.get(&id).unwrap_or(&self.default)
    }

    /// Set a game's runner; `None` goes back to the default.
    pub fn set_game(&mut self, id: u64, runner: Option<Runner>) {
        match runner {
            Some(r) => self.games.insert(id, r),
            None => self.games.remove(&id),
        };
    }
}

/// A runner with everything needed to start something with it.
#[derive(Debug, Clone)]
pub enum Resolved {
    Native,
    Wine,
    Proton {
        proton: ProtonVersion,
        /// `STEAM_COMPAT_DATA_PATH`; the Wine prefix is its `pfx` folder.
        compat_data: PathBuf,
        steam_root: PathBuf,
        /// The game's id in the umu database, if it has one.
        umu_id: Option<String>,
        product_id: u64,
    },
}

impl Resolved {
    /// How save path templates map to folders for games run this way.
    pub fn path_context(&self) -> PathContext {
        match self {
            Resolved::Proton { compat_data, .. } => PathContext::Wine {
                prefix: compat_data.join("pfx"),
                user: PROTON_USER.into(),
            },
            _ => PathContext::native(),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Resolved::Native => "native".into(),
            Resolved::Wine => "wine".into(),
            Resolved::Proton { proton, .. } => proton.name.clone(),
        }
    }

    /// A command that runs `exe` (a Windows program, or a Wine builtin such as
    /// `winecfg`) with this runner. With Proton the command only returns once
    /// everything started in the prefix has exited.
    pub fn command(&self, exe: &Path, args: &[String], install_dir: &Path) -> Command {
        let mut cmd = self.command_inner(exe, args, install_dir);
        crate::host_env::apply(&mut cmd);
        cmd
    }

    fn command_inner(&self, exe: &Path, args: &[String], install_dir: &Path) -> Command {
        match self {
            Resolved::Native => {
                let mut c = Command::new(exe);
                c.args(args);
                c
            }
            Resolved::Wine => {
                let mut c = Command::new("wine");
                c.arg(exe).args(args);
                c
            }
            Resolved::Proton { proton, compat_data, steam_root, umu_id, product_id } => {
                let script = proton.path.join("proton");
                let mut c = match &proton.runtime {
                    Some(rt) => {
                        let mut c = Command::new(rt.join("_v2-entry-point"));
                        c.arg("--verb=waitforexitandrun").arg("--").arg(&script);
                        c
                    }
                    None => Command::new(&script),
                };
                c.arg("waitforexitandrun").arg(exe).args(args);
                c.env("STEAM_COMPAT_DATA_PATH", compat_data)
                    .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam_root)
                    // Lets the runtime container see games installed outside $HOME.
                    .env("STEAM_COMPAT_INSTALL_PATH", install_dir)
                    .env("STEAM_COMPAT_LIBRARY_PATHS", install_dir)
                    .env("STORE", "gog")
                    .env_remove("WINEPREFIX");
                // Started from a Steam shortcut (e.g. Game Mode on the Deck):
                // gamescope finds the game's window by Steam's SteamGameId, so
                // it must be passed through untouched. protonfixes read
                // SteamAppId first, so that alone carries the game's id.
                let from_steam = std::env::var("SteamGameId").is_ok_and(|v| !v.is_empty() && v != "0");
                let mut ids = |app: &str| {
                    c.env("SteamAppId", app);
                    if !from_steam {
                        c.env("SteamGameId", app);
                    }
                };
                match game_ids(umu_id.as_deref(), *product_id) {
                    GameIds::Steam(app) => {
                        ids(&app);
                        c.env("STEAM_COMPAT_APP_ID", &app);
                    }
                    GameIds::Umu(id) => {
                        ids("0");
                        c.env("UMU_ID", id);
                    }
                    GameIds::None => ids("0"),
                }
                c
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GameIds<'a> {
    /// The game is on Steam under this app id.
    Steam(String),
    /// Known to umu only (fixes are keyed by this id and the store).
    Umu(&'a str),
    None,
}

/// umu ids are `umu-<Steam app id>` for games that are also on Steam; ids of
/// non-Steam games are other numbers (often the GOG id) or names.
fn game_ids(umu_id: Option<&str>, product_id: u64) -> GameIds<'_> {
    let Some(id) = umu_id else { return GameIds::None };
    match id.strip_prefix("umu-") {
        Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && n != product_id.to_string() => {
            GameIds::Steam(n.to_owned())
        }
        _ => GameIds::Umu(id),
    }
}

const UMU_API: &str = "https://umu.openwinecomponents.org/umu_api.php";

#[derive(Deserialize)]
struct UmuEntry {
    umu_id: String,
}

/// The game's umu id, looked up once and cached in `umu.json` (including
/// "none"). A failed lookup isn't cached, so it's retried next launch.
pub async fn umu_id(product_id: u64) -> Option<String> {
    let mut cache: HashMap<u64, Option<String>> = store::load_umu_cache().await.ok().flatten().unwrap_or_default();
    if let Some(hit) = cache.get(&product_id) {
        return hit.clone();
    }
    let lookup = async {
        let resp = crate::http_client()
            .get(UMU_API)
            .query(&[("store", "gog"), ("codename", &product_id.to_string())])
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .ok()?;
        let entries: Vec<UmuEntry> = resp.error_for_status().ok()?.json().await.ok()?;
        Some(entries.into_iter().next().map(|e| e.umu_id))
    };
    let found = lookup.await?;
    cache.insert(product_id, found.clone());
    let _ = store::save_umu_cache(&cache).await;
    found
}

/// Folder holding a game's Proton prefix: its own, or the shared one it was
/// imported with.
pub fn compat_data_dir(product_id: u64) -> Result<PathBuf> {
    if let Some(shared) = shared_prefix(product_id) {
        return Ok(shared);
    }
    Ok(store::data_dir()?.join("prefixes").join(product_id.to_string()))
}

/// The existing prefix a game runs in, if it doesn't have its own.
/// (Read synchronously: the settings file is tiny.)
pub fn shared_prefix(product_id: u64) -> Option<PathBuf> {
    let data = std::fs::read(store::config_dir().ok()?.join("runners.json")).ok()?;
    serde_json::from_slice::<RunnerSettings>(&data).ok()?.prefixes.get(&product_id).cloned()
}

/// Work out how a game will be run, from its saved setting.
pub async fn resolve_for_game(game: &InstalledGame) -> Result<Resolved> {
    let settings = RunnerSettings::load().await?;
    let mut resolved = resolve(settings.for_game(game.id), game)?;
    if let Resolved::Proton { umu_id: id, .. } = &mut resolved {
        *id = umu_id(game.id).await;
    }
    Ok(resolved)
}

pub fn resolve(runner: &Runner, game: &InstalledGame) -> Result<Resolved> {
    if cfg!(windows) {
        return Ok(Resolved::Native);
    }
    let proton = |p: ProtonVersion| -> Result<Resolved> {
        // Without Steam, Proton still wants a Steam client folder; an empty
        // one does (games then just can't talk to a Steam client, as with GOG).
        let steam_root = match steam_roots().into_iter().next() {
            Some(root) => root,
            None => {
                let stand_in = store::data_dir()?.join("steam-client");
                std::fs::create_dir_all(&stand_in)?;
                stand_in
            }
        };
        Ok(Resolved::Proton {
            proton: p,
            compat_data: compat_data_dir(game.id)?,
            steam_root,
            umu_id: None,
            product_id: game.id,
        })
    };
    match runner {
        Runner::Native => Ok(Resolved::Native),
        Runner::Wine if wine_installed() => Ok(Resolved::Wine),
        Runner::Wine => Err(Error::NoRunner),
        Runner::Proton { name } => {
            let p = find_protons().into_iter().find(|p| &p.name == name);
            proton(p.ok_or_else(|| Error::ProtonNotFound(name.clone()))?)
        }
        Runner::Auto => {
            if !game.is_windows_build() {
                return Ok(Resolved::Native);
            }
            match auto_proton() {
                Some(p) => proton(p),
                None if wine_installed() => Ok(Resolved::Wine),
                None => Err(Error::NoRunner),
            }
        }
    }
}

/// Whether system Wine is installed (`wine` on `PATH`).
pub fn wine_installed() -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join("wine").is_file()))
        .unwrap_or(false)
}

/// Where galaxy-rs keeps the Proton builds it downloads.
pub fn managed_dir() -> Result<PathBuf> {
    Ok(store::data_dir()?.join("compatibilitytools.d"))
}

/// What Auto uses: the newest GE-Proton (or other build with protonfixes),
/// else the newest Proton.
pub fn auto_proton() -> Option<ProtonVersion> {
    let protons = find_protons();
    let fixes = protons.iter().position(|p| p.has_fixes);
    protons.into_iter().nth(fixes.unwrap_or(0))
}

/// Steam install folders, most likely first, without duplicates.
pub fn steam_roots() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else { return Vec::new() };
    let candidates = [
        home.join(".steam/root"),
        home.join(".steam/steam"),
        home.join(".local/share/Steam"),
        home.join(".steam/debian-installation"),
    ];
    let mut roots: Vec<PathBuf> = Vec::new();
    for c in candidates {
        if let Ok(p) = c.canonicalize() {
            if p.join("steamapps").is_dir() && !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    roots
}

/// Every `steamapps/common` folder across all Steam libraries.
fn steam_common_dirs(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut libs: Vec<PathBuf> = roots.to_vec();
    for root in roots {
        let Ok(vdf) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) else { continue };
        libs.extend(vdf_values(&vdf, "path").map(PathBuf::from));
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for lib in libs {
        if let Ok(p) = lib.join("steamapps/common").canonicalize() {
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

/// Values of `"key" "value"` lines in a Valve KeyValues file.
fn vdf_values<'a>(vdf: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    vdf.lines().filter_map(move |line| {
        let mut parts = line.split('"').skip(1).step_by(2);
        if parts.next()? != key {
            return None;
        }
        parts.next().map(|v| v.replace("\\\\", "\\"))
    })
}

/// All installed Proton builds, newest first.
pub fn find_protons() -> Vec<ProtonVersion> {
    let roots = steam_roots();
    let common = steam_common_dirs(&roots);

    // galaxy-rs's own downloads first (they're marked as managed).
    let managed = managed_dir().ok();
    let mut search: Vec<PathBuf> = managed.iter().cloned().collect();
    search.extend(common.iter().cloned());
    for root in &roots {
        search.push(root.join("compatibilitytools.d"));
    }
    if let Some(home) = dirs::home_dir() {
        search.push(home.join(".steam/root/compatibilitytools.d"));
    }
    if let Some(extra) = std::env::var_os("STEAM_EXTRA_COMPAT_TOOLS_PATHS") {
        search.extend(std::env::split_paths(&extra));
    }
    search.push("/usr/share/steam/compatibilitytools.d".into());
    search.push("/usr/local/share/steam/compatibilitytools.d".into());

    let mut found: Vec<ProtonVersion> = Vec::new();
    for dir in search {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(path) = entry.path().canonicalize() else { continue };
            if !path.join("proton").is_file() || found.iter().any(|f| f.path == path) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let version = std::fs::read_to_string(path.join("version")).unwrap_or_default().trim().to_owned();
            let runtime = required_runtime(&path, &common);
            let has_fixes = path.join("protonfixes").is_dir();
            let is_managed = managed.as_ref().is_some_and(|m| Some(m.as_path()) == entry.path().parent());
            found.push(ProtonVersion { name, path, version, runtime, has_fixes, managed: is_managed });
        }
    }
    found.sort_by(|a, b| b.build_time().cmp(&a.build_time()).then_with(|| a.name.cmp(&b.name)));
    found
}

/// The runtime a Proton build asks for in its `toolmanifest.vdf`, if installed.
fn required_runtime(proton: &Path, common: &[PathBuf]) -> Option<PathBuf> {
    let manifest = std::fs::read_to_string(proton.join("toolmanifest.vdf")).ok()?;
    let appid = vdf_values(&manifest, "require_tool_appid").next()?;
    let (_, folder) = RUNTIMES.iter().find(|(id, _)| *id == appid)?;
    common
        .iter()
        .map(|c| c.join(folder))
        .find(|p| p.join("_v2-entry-point").is_file())
}

/// Run a program (e.g. `winecfg`, `winetricks`-style tools, an installer) in
/// a game's prefix and wait for it.
pub fn run_in_prefix(resolved: &Resolved, game: &InstalledGame, program: &str, args: &[String]) -> Result<()> {
    if matches!(resolved, Resolved::Native) {
        return Err(Error::NotWine(game.name.clone()));
    }
    if let Resolved::Proton { compat_data, .. } = resolved {
        std::fs::create_dir_all(compat_data)?;
    }
    let program: OsString = program.into();
    resolved.command(Path::new(&program), args, &game.path).current_dir(&game.path).spawn()?.wait()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_vdf_values() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"/home/me/.steam\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"/mnt/games\"\n\t\t\"label\"\t\t\"\"\n\t}\n}";
        assert_eq!(vdf_values(vdf, "path").collect::<Vec<_>>(), ["/home/me/.steam", "/mnt/games"]);
        let manifest = "\"manifest\"\n{\n  \"version\" \"2\"\n  \"require_tool_appid\" \"1628350\"\n}";
        assert_eq!(vdf_values(manifest, "require_tool_appid").next().as_deref(), Some("1628350"));
    }

    #[test]
    fn runner_settings_round_trip() {
        let mut s = RunnerSettings::default();
        s.set_game(7, Some(Runner::Proton { name: "GE-Proton9-10".into() }));
        let json = serde_json::to_string(&s).unwrap();
        let back: RunnerSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.for_game(7), &Runner::Proton { name: "GE-Proton9-10".into() });
        assert_eq!(back.for_game(8), &Runner::Auto);
    }

    #[test]
    fn maps_umu_ids() {
        assert_eq!(game_ids(Some("umu-108710"), 1207659037), GameIds::Steam("108710".into()));
        assert_eq!(game_ids(Some("umu-1228964594"), 1228964594), GameIds::Umu("umu-1228964594"));
        assert_eq!(game_ids(Some("umu-somegame"), 5), GameIds::Umu("umu-somegame"));
        assert_eq!(game_ids(None, 5), GameIds::None);
    }

    #[test]
    fn proton_prefix_uses_steamuser() {
        let r = Resolved::Proton {
            proton: ProtonVersion {
                name: "P".into(),
                path: "/p".into(),
                version: String::new(),
                runtime: None,
                has_fixes: false,
                managed: false,
            },
            compat_data: "/data/1".into(),
            steam_root: "/steam".into(),
            umu_id: None,
            product_id: 1,
        };
        match r.path_context() {
            PathContext::Wine { prefix, user } => {
                assert_eq!(prefix, Path::new("/data/1/pfx"));
                assert_eq!(user, "steamuser");
            }
            PathContext::Windows => panic!("expected a Wine context"),
        }
    }
}

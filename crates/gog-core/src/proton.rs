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
            Resolved::Proton { proton, compat_data, steam_root } => {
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
                    .env("SteamAppId", "0")
                    .env("SteamGameId", "0")
                    // GE-Proton's protonfixes look games up by store.
                    .env("STORE", "gog")
                    .env_remove("WINEPREFIX");
                c
            }
        }
    }
}

/// Folder holding a game's Proton prefix.
pub fn compat_data_dir(product_id: u64) -> Result<PathBuf> {
    Ok(store::data_dir()?.join("prefixes").join(product_id.to_string()))
}

/// Work out how a game will be run, from its saved setting.
pub async fn resolve_for_game(game: &InstalledGame) -> Result<Resolved> {
    let settings = RunnerSettings::load().await?;
    resolve(settings.for_game(game.id), game)
}

pub fn resolve(runner: &Runner, game: &InstalledGame) -> Result<Resolved> {
    if cfg!(windows) {
        return Ok(Resolved::Native);
    }
    let proton = |p: ProtonVersion| -> Result<Resolved> {
        let steam_root = steam_roots().into_iter().next().ok_or(Error::NoSteam)?;
        Ok(Resolved::Proton { proton: p, compat_data: compat_data_dir(game.id)?, steam_root })
    };
    match runner {
        Runner::Native => Ok(Resolved::Native),
        Runner::Wine => Ok(Resolved::Wine),
        Runner::Proton { name } => {
            let p = find_protons().into_iter().find(|p| &p.name == name);
            proton(p.ok_or_else(|| Error::ProtonNotFound(name.clone()))?)
        }
        Runner::Auto => {
            if !game.is_windows_build() {
                return Ok(Resolved::Native);
            }
            match find_protons().into_iter().next() {
                Some(p) => proton(p),
                None => Ok(Resolved::Wine),
            }
        }
    }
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

    let mut search: Vec<PathBuf> = common.clone();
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
            found.push(ProtonVersion { name, path, version, runtime });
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
    fn proton_prefix_uses_steamuser() {
        let r = Resolved::Proton {
            proton: ProtonVersion { name: "P".into(), path: "/p".into(), version: String::new(), runtime: None },
            compat_data: "/data/1".into(),
            steam_root: "/steam".into(),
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

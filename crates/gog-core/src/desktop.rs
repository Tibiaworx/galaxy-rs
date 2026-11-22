//! Desktop and app-menu shortcuts for games (freedesktop `.desktop` files).
//!
//! Like the Steam shortcut, they start galaxy-rs in play mode: sync GOG cloud
//! saves, play, sync again. Menu entries go in `~/.local/share/applications`,
//! desktop ones in the desktop folder, both named `galaxy-rs-<id>.desktop`.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{Error, Result};
use crate::installed::InstalledGame;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// The application menu / launcher.
    Menu,
    /// The desktop.
    Desktop,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Shortcuts {
    pub menu: bool,
    pub desktop: bool,
}

fn dir(place: Place) -> Result<PathBuf> {
    match place {
        Place::Menu => Ok(dirs::data_dir().ok_or(Error::MissingFolder("applications"))?.join("applications")),
        // The XDG desktop folder, else ~/Desktop where there's no user-dirs config.
        Place::Desktop => dirs::desktop_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Desktop")).filter(|d| d.is_dir()))
            .ok_or(Error::MissingFolder("Desktop")),
    }
}

fn file(place: Place, product_id: u64) -> Result<PathBuf> {
    Ok(dir(place)?.join(format!("galaxy-rs-{product_id}.desktop")))
}

pub fn shortcuts(product_id: u64) -> Shortcuts {
    let has = |p| file(p, product_id).is_ok_and(|f| f.is_file());
    Shortcuts { menu: has(Place::Menu), desktop: has(Place::Desktop) }
}

/// Quote one argument for a desktop entry's `Exec` line.
fn exec_arg(arg: &str) -> String {
    let plain = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@".contains(c));
    let arg = arg.replace('%', "%%");
    if plain {
        return arg;
    }
    let mut out = String::from('"');
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Desktop entry values can't contain line breaks.
fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

/// The game's own icon (`goggame-<id>.ico`, shipped with most GOG games).
fn icon(game: &InstalledGame) -> Option<PathBuf> {
    let ico = game.path.join(format!("goggame-{}.ico", game.id));
    ico.is_file().then_some(ico)
}

fn entry(game: &InstalledGame, launcher: &[String]) -> String {
    let mut exec: Vec<String> = launcher.iter().map(|a| exec_arg(a)).collect();
    exec.push(game.id.to_string());
    let mut text = format!(
        "[Desktop Entry]\nType=Application\nName={}\nComment=Play with galaxy-rs (syncs GOG cloud saves before and after)\nExec={}\nCategories=Game;\nTerminal=false\nX-GalaxyRs-ProductId={}\n",
        one_line(&game.name),
        exec.join(" "),
        game.id
    );
    if let Some(icon) = icon(game) {
        text.push_str(&format!("Icon={}\n", one_line(&icon.to_string_lossy())));
    }
    text
}

/// Add a game to the app menu or the desktop. `launcher` is the command that
/// plays a game, given its id (e.g. `["/path/galaxy-rs.AppImage", "--play"]`).
pub fn add(game: &InstalledGame, launcher: &[String], place: Place) -> Result<PathBuf> {
    let path = file(place, game.id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, entry(game, launcher))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    if place == Place::Desktop {
        mark_trusted(&path);
    }
    Ok(path)
}

/// GNOME only runs desktop launchers marked as trusted (best effort).
fn mark_trusted(path: &Path) {
    let mut cmd = std::process::Command::new("gio");
    cmd.args(["set", "-t", "string"]).arg(path).args(["metadata::trusted", "true"]);
    cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::host_env::apply(&mut cmd);
    let _ = cmd.status();
}

pub fn remove(product_id: u64, place: Place) -> Result<()> {
    match std::fs::remove_file(file(place, product_id)?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Remove both shortcuts (when the game is uninstalled).
pub fn remove_all(product_id: u64) {
    let _ = remove(product_id, Place::Menu);
    let _ = remove(product_id, Place::Desktop);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_desktop_entries() {
        let game = InstalledGame {
            id: 42,
            name: "Some\nGame".into(),
            path: "/nonexistent".into(),
            client_id: None,
            play_tasks: Vec::new(),
            source: crate::installed::InstallSource::Manual,
            managed: true,
        };
        let text = entry(&game, &["/home/me/Apps/galaxy rs.AppImage".into(), "--play".into()]);
        assert!(text.contains("Name=Some Game\n"));
        assert!(text.contains("Exec=\"/home/me/Apps/galaxy rs.AppImage\" --play 42\n"));
        assert!(!text.contains("Icon="));
    }

    #[test]
    fn quotes_exec_arguments() {
        assert_eq!(exec_arg("/usr/bin/galaxy-app"), "/usr/bin/galaxy-app");
        assert_eq!(exec_arg("a b$c\"d"), r#""a b\$c\"d""#);
        assert_eq!(exec_arg("100%"), "\"100%%\"");
    }
}

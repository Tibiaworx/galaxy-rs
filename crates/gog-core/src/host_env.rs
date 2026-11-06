//! The environment for programs galaxy-rs starts (Proton, Wine, Steam, games).
//!
//! Run as an AppImage, galaxy-rs gets an environment that points at the
//! AppImage's own bundled libraries and tools (`LD_LIBRARY_PATH`,
//! `PYTHONHOME`, `PATH`, GTK settings…). Other programs must not inherit
//! that: Proton is a Python script and fails with the AppImage's Python, and
//! games would load the AppImage's libraries. So everything that points into
//! the AppImage is taken out again.

use std::process::Command;

#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

/// Set only for (and by) the AppImage itself.
#[cfg(unix)]
const APPIMAGE_ONLY: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD", "APPIMAGE_GTK_THEME", "GTK_THEME"];

/// What to change in the inherited environment: `None` removes the variable.
#[cfg(unix)]
fn changes<'a>(vars: impl Iterator<Item = (OsString, OsString)>, appdir: &'a [u8]) -> Vec<(OsString, Option<OsString>)> {
    let mut out = Vec::new();
    for (key, value) in vars {
        if APPIMAGE_ONLY.iter().any(|k| key == OsStr::new(k)) {
            out.push((key, None));
            continue;
        }
        let bytes = value.as_bytes();
        if !bytes.windows(appdir.len()).any(|w| w == appdir) {
            continue;
        }
        // Path lists: keep the system's entries, drop the AppImage's.
        let kept: Vec<&[u8]> = bytes.split(|&b| b == b':').filter(|p| !p.is_empty() && !p.starts_with(appdir)).collect();
        if kept.is_empty() {
            out.push((key, None));
        } else {
            out.push((key, Some(OsStr::from_bytes(&kept.join(&b':')).to_owned())));
        }
    }
    out
}

/// Give `cmd` the system's environment instead of the AppImage's (no-op
/// when galaxy-rs isn't running as an AppImage).
#[cfg(not(unix))]
pub fn apply(_cmd: &mut Command) {}

/// Give `cmd` the system's environment instead of the AppImage's (no-op
/// when galaxy-rs isn't running as an AppImage).
#[cfg(unix)]
pub fn apply(cmd: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR").filter(|d| d.len() > 1) else { return };
    for (key, value) in changes(std::env::vars_os(), appdir.as_bytes()) {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn strips_the_appimage_out_of_the_environment() {
        let vars = [
            ("APPDIR", "/tmp/.mount_x"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib/:/tmp/.mount_x/usr/lib32/"),
            ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin:/bin"),
            ("PYTHONHOME", "/tmp/.mount_x/usr/"),
            ("XDG_DATA_DIRS", "/tmp/.mount_x/usr/share:/usr/share:/home/me/.local/share"),
            ("GTK_THEME", "Adwaita:light"),
            ("HOME", "/home/me"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let mut got = changes(vars.into_iter(), b"/tmp/.mount_x");
        got.sort();
        let s = |v: &str| Some(OsString::from(v));
        assert_eq!(
            got,
            [
                ("APPDIR".into(), None),
                ("GTK_THEME".into(), None),
                ("LD_LIBRARY_PATH".into(), None),
                ("PATH".into(), s("/usr/bin:/bin")),
                ("PYTHONHOME".into(), None),
                ("XDG_DATA_DIRS".into(), s("/usr/share:/home/me/.local/share")),
            ]
        );
    }
}

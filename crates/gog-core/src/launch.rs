//! Starting a game and waiting until it has really exited.
//!
//! Many games start through a launcher that spawns the real game and quits, so
//! like Galaxy we keep waiting while any process running from the install
//! folder is alive.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::{Error, Result};
use crate::installed::InstalledGame;

const POLL: Duration = Duration::from_secs(2);

/// Launch the game's primary task and block until it and its children exit.
/// Call from a blocking thread (e.g. `tokio::task::spawn_blocking`).
pub fn run_and_wait(game: &InstalledGame) -> Result<()> {
    let task = game.primary_task().ok_or(Error::NoPlayTask)?;
    let exe = join_rel(&game.path, &task.path);
    let work_dir = match &task.working_dir {
        Some(w) if !w.is_empty() => join_rel(&game.path, w),
        _ => exe.parent().map(Path::to_path_buf).unwrap_or_else(|| game.path.clone()),
    };
    let args: Vec<String> = task
        .arguments
        .as_deref()
        .map(|a| a.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();

    let is_windows_exe = exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    let mut cmd = if cfg!(windows) || !is_windows_exe {
        Command::new(&exe)
    } else {
        // Linux: run Windows builds through Wine (uses $WINEPREFIX if set).
        let mut c = Command::new("wine");
        c.arg(&exe);
        c
    };
    cmd.args(&args).current_dir(&work_dir);
    cmd.spawn()?.wait()?;

    let mut sys = System::new();
    let install = normalize(&game.path);
    loop {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
        let running = sys
            .processes()
            .values()
            .filter_map(|p| p.exe())
            .any(|exe| normalize(exe).starts_with(&install));
        if !running {
            return Ok(());
        }
        std::thread::sleep(POLL);
    }
}

fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for part in rel.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".") {
        p.push(part);
    }
    p
}

/// Lower-cased, `/`-separated path with a trailing slash, for prefix checks
/// (Windows paths are case-insensitive).
fn normalize(p: &Path) -> String {
    let mut s = p.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

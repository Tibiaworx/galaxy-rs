use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use gog_core::catalog::{self, CatalogQuery, Sort};
use gog_core::saves::{self, PathContext, Resolution, SyncOptions, SyncReport, SyncStatus};
use gog_core::proton::{self, Runner, RunnerSettings};
use gog_core::{auth, installed, store, AuthClient, InstalledGame, Session};

#[derive(Parser)]
#[command(name = "galaxy-rs", about = "Open-source GOG client (CLI)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Log in to GOG through the browser.
    Login {
        /// Authorization code or the full redirect URL, to skip the prompt.
        #[arg(long)]
        code: Option<String>,
    },
    /// Forget the saved login.
    Logout,
    /// List owned games.
    Library {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        #[arg(long, value_enum, default_value = "title")]
        sort: LibrarySort,
    },
    /// Download and install a game (the Windows build, run with Proton on Linux).
    Install {
        id: u64,
        /// Folder to install into (a subfolder is created); default from `install-dir`.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Preferred language, e.g. en-US, de-DE.
        #[arg(long, default_value = "en-US")]
        lang: String,
        /// Only show what would be downloaded.
        #[arg(long)]
        dry_run: bool,
        /// Install this build id or version instead of the newest.
        #[arg(long)]
        build: Option<String>,
    },
    /// List installed games with updates available.
    Updates,
    /// Update a game galaxy-rs installed (downloads only what changed).
    Update { id: u64 },
    /// Check a galaxy-rs install's files against its build.
    Verify { id: u64 },
    /// Install the redistributables (VC++ runtimes, PhysX, …) a game needs into
    /// its prefix now (normally done on first launch). `--force` redoes them.
    Redist {
        id: u64,
        #[arg(long)]
        force: bool,
    },
    /// Add an installed game to Steam as a non-Steam game (Steam must be closed).
    /// Steam then starts it through galaxy-rs, which syncs GOG cloud saves
    /// before and after playing.
    SteamAdd {
        id: u64,
        /// Command that plays a game, given the id after it
        /// (default: the galaxy-rs app with `--play`, else this CLI with `play`).
        #[arg(long, num_args = 1.., allow_hyphen_values = true)]
        launcher: Option<Vec<String>>,
        /// Write to this Steam `userdata/<account>/config` folder instead (for testing).
        #[arg(long, hide = true)]
        config_dir: Option<PathBuf>,
    },
    /// Delete a game installed by galaxy-rs, and its Steam shortcut if it has one.
    Uninstall {
        id: u64,
        /// Also delete its Proton prefix (local saves, settings, runtimes).
        #[arg(long)]
        delete_prefix: bool,
    },
    /// Remove a game's Steam shortcut (Steam must be closed).
    SteamRemove { id: u64 },
    /// Take over games installed by the Windows GOG Galaxy client under Proton
    /// (they stay where they are and keep their prefix). Lists them without arguments.
    Import {
        /// Product ids to import.
        ids: Vec<u64>,
        /// Import all of them.
        #[arg(long)]
        all: bool,
    },
    /// Show or set the folder new games are installed into.
    InstallDir { dir: Option<PathBuf> },
    /// List game locations (folders games go in, e.g. on an SD card), or change them.
    Locations {
        #[command(subcommand)]
        action: Option<LocationAction>,
    },
    /// List installed games.
    Installed,
    /// Register a folder containing a GOG game (one with a goggame-*.info file).
    AddInstall { dir: PathBuf },
    /// Show a game's save folders and its cloud files.
    SaveInfo { id: u64 },
    /// Sync a game's cloud saves.
    Sync {
        id: u64,
        /// Show what would change without changing anything.
        #[arg(long)]
        dry_run: bool,
        /// How to resolve conflicts (default: stop and report them).
        #[arg(long, value_enum)]
        keep: Option<Keep>,
    },
    /// Sync saves, play the game, then sync again (like Galaxy).
    Play { id: u64 },
    /// List installed Proton versions, or download/remove GE-Proton.
    Proton {
        #[command(subcommand)]
        action: Option<ProtonAction>,
    },
    /// Add a game to the app menu or the desktop (sync saves, play, sync).
    Shortcut {
        id: u64,
        #[arg(value_enum)]
        place: ShortcutPlace,
        /// Remove it instead.
        #[arg(long)]
        remove: bool,
    },
    /// Show or set how a game (or, with `default`, every game) is run on Linux.
    Runner {
        /// Product id, or `default`.
        target: String,
        /// `auto`, `wine`, `native`, `proton` (newest) or `proton:<name>`;
        /// `reset` makes a game follow the default again. Omit to show.
        runner: Option<String>,
    },
    /// Run a program in a game's Wine/Proton prefix, e.g. `winecfg` or an installer.
    PrefixRun {
        id: u64,
        program: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Browse or search the GOG store.
    Store {
        /// Search text (omit to browse).
        search: Option<String>,
        #[arg(long, value_enum, default_value = "trending")]
        sort: StoreSort,
        #[arg(long, default_value_t = 1)]
        page: u32,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Show a store product page.
    Product {
        id: u64,
        /// Print JSON instead of a summary.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum StoreSort {
    Trending,
    Bestselling,
    New,
    Discounted,
}

#[derive(Subcommand)]
enum ProtonAction {
    /// Download the latest GE-Proton into galaxy-rs's folder.
    Install,
    /// Remove a Proton build galaxy-rs downloaded.
    Remove { name: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum ShortcutPlace {
    Menu,
    Desktop,
}

#[derive(Subcommand)]
enum LocationAction {
    /// Add a location (created if needed).
    Add {
        path: PathBuf,
        /// Also make it the default for new installs.
        #[arg(long)]
        default: bool,
    },
    /// Stop using a location (its games stay on disk).
    Remove { path: PathBuf },
    /// Make a location the default for new installs.
    Default { path: PathBuf },
    /// List SD cards and drives that could hold games.
    Drives,
}

#[derive(Clone, Copy, ValueEnum)]
enum LibrarySort {
    Title,
    /// Most recently purchased first.
    Purchased,
    /// Newest release first.
    Released,
    Rating,
}

#[derive(Clone, Copy, ValueEnum)]
enum Keep {
    Local,
    Cloud,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Login { code } => login(code).await,
        Command::Logout => {
            store::clear_tokens().await?;
            println!("Logged out.");
            Ok(())
        }
        Command::Library { json, sort } => library(json, sort).await,
        Command::Install { id, dir, lang, dry_run, build } => install(id, dir, &lang, dry_run, build).await,
        Command::Updates => {
            let http = gog_core::http_client();
            let owned = session().await?.library().await?.into_iter().map(|g| g.id).collect();
            let mut any = false;
            for g in installed::installed_games().await? {
                if let Some(u) = gog_core::install::check_update(&http, &g, &owned).await? {
                    let dlc = if u.new_dlc.is_empty() { String::new() } else { format!("  + DLC: {}", u.new_dlc.join(", ")) };
                    let note = if u.unknown_build {
                        "  (installed build unknown: updating repairs against the newest build)"
                    } else if u.imported {
                        "  (imported: not updated automatically)"
                    } else {
                        ""
                    };
                    println!("{:>12}  {}  {} -> {}{dlc}{note}", g.id, g.name, u.current_version, u.new_version);
                    any = true;
                }
            }
            if !any {
                println!("Everything is up to date.");
            }
            Ok(())
        }
        Command::Update { id } => update(id).await,
        Command::Redist { id, force } => {
            let game = installed_game(id).await?;
            let runner = proton::resolve_for_game(&game).await?;
            if force {
                if let proton::Resolved::Proton { compat_data, .. } = &runner {
                    let _ = std::fs::remove_file(compat_data.join("galaxy-rs-redist.json"));
                }
            }
            let http = gog_core::http_client();
            println!("{} needs: {}", game.name, gog_core::redist::needed(&http, &game).await?.join(", "));
            let done = gog_core::redist::prepare(&http, &game, &runner, |s| println!("  {s}")).await?;
            println!("{}", if done.is_empty() { "Nothing to install.".to_owned() } else { format!("Installed: {}", done.join(", ")) });
            Ok(())
        }
        Command::SteamAdd { id, launcher, config_dir } => steam_add(id, launcher, config_dir).await,
        Command::Verify { id } => {
            let game = installed_game(id).await?;
            let owned = session().await?.library().await?.into_iter().map(|g| g.id).collect();
            let bad = gog_core::install::verify(&gog_core::http_client(), &game, &owned).await?;
            if bad.is_empty() {
                println!("All files of {} are intact.", game.name);
            } else {
                for f in &bad {
                    println!("  differs: {f}");
                }
                bail!("{} file(s) missing or changed; run `galaxy-rs install {id}` to repair", bad.len());
            }
            Ok(())
        }
        Command::Uninstall { id, delete_prefix } => {
            let game = installed_game(id).await?;
            if gog_core::steam::has_shortcut(id) {
                match gog_core::steam::remove_shortcut(id) {
                    Ok(_) => println!("Removed {} from Steam.", game.name),
                    Err(gog_core::Error::SteamRunning) => {
                        println!("Steam is running, so its shortcut was kept: close Steam and run `galaxy-rs steam-remove {id}`.")
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            gog_core::install::uninstall(&game, delete_prefix).await?;
            println!("Uninstalled {} (deleted {}).", game.name, game.path.display());
            if delete_prefix {
                println!("Deleted its Proton prefix.");
            }
            Ok(())
        }
        Command::Import { ids, all } => import_galaxy(ids, all).await,
        Command::SteamRemove { id } => {
            let n = gog_core::steam::remove_shortcut(id)?;
            println!("Removed {n} shortcut(s).");
            Ok(())
        }
        Command::InstallDir { dir } => {
            if let Some(dir) = dir {
                std::fs::create_dir_all(&dir)?;
                gog_core::install::set_install_root(dir.canonicalize()?).await?;
            }
            println!("{}", gog_core::install::install_root().await?.display());
            Ok(())
        }
        Command::Installed => {
            for g in installed::installed_games().await? {
                let cloud = if g.client_id.is_some() { "" } else { " (no client id)" };
                println!("{:>12}  {}  [{}]{}", g.id, g.name, g.path.display(), cloud);
            }
            let missing = gog_core::libraries::missing_games().await?;
            if !missing.is_empty() {
                println!("\nNot connected (SD card or drive removed?):");
                for m in missing {
                    println!("{:>12}  {}  [{}]", m.id, m.name, m.path.display());
                }
            }
            Ok(())
        }
        Command::Locations { action } => locations(action).await,
        Command::AddInstall { dir } => {
            let dir = dir.canonicalize().with_context(|| format!("{} not found", dir.display()))?;
            match installed::add_manual_install(&dir).await? {
                Some(g) => println!("Added {} ({}).", g.name, g.id),
                None => bail!("no goggame-*.info file in {}", dir.display()),
            }
            Ok(())
        }
        Command::SaveInfo { id } => save_info(id).await,
        Command::Sync { id, dry_run, keep } => {
            let resolution = match keep {
                None => Resolution::Ask,
                Some(Keep::Local) => Resolution::KeepLocal,
                Some(Keep::Cloud) => Resolution::KeepCloud,
            };
            let mut session = session().await?;
            let game = installed_game(id).await?;
            sync(&mut session, &game, SyncOptions { resolution, dry_run }).await?;
            Ok(())
        }
        Command::Play { id } => play(id).await,
        Command::Proton { action: None } => list_protons().await,
        Command::Proton { action: Some(ProtonAction::Install) } => {
            let http = gog_core::http_client();
            let rel = gog_core::ge_proton::latest(&http).await?;
            println!("Downloading {} ({})...", rel.name, gib(rel.size));
            let cancel = Arc::new(AtomicBool::new(false));
            let c = cancel.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    c.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
            let p = gog_core::ge_proton::install(
                &http,
                &rel,
                |p| {
                    print!("\r  {} / {}   ", gib(p.done), gib(p.total));
                    let _ = io::stdout().flush();
                },
                cancel,
            )
            .await;
            println!();
            let p = p?;
            println!("Installed {} in {}.", p.name, p.path.display());
            Ok(())
        }
        Command::Proton { action: Some(ProtonAction::Remove { name }) } => {
            gog_core::ge_proton::remove(&name).await?;
            println!("Removed {name}.");
            Ok(())
        }
        Command::Shortcut { id, place, remove } => {
            use gog_core::desktop::{self, Place};
            let place = match place {
                ShortcutPlace::Menu => Place::Menu,
                ShortcutPlace::Desktop => Place::Desktop,
            };
            if remove {
                desktop::remove(id, place)?;
                println!("Removed.");
            } else {
                let game = installed_game(id).await?;
                let path = desktop::add(&game, &default_launcher()?, place)?;
                println!("Added {} ({}).", game.name, path.display());
            }
            Ok(())
        }
        Command::Runner { target, runner } => set_runner(&target, runner.as_deref()).await,
        Command::PrefixRun { id, program, args } => {
            let game = installed_game(id).await?;
            let resolved = proton::resolve_for_game(&game).await?;
            println!("Running {program} with {}...", resolved.describe());
            tokio::task::spawn_blocking(move || proton::run_in_prefix(&resolved, &game, &program, &args)).await??;
            Ok(())
        }
        Command::Store { search, sort, page, json } => {
            let sort = match sort {
                StoreSort::Trending => Sort::Trending,
                StoreSort::Bestselling => Sort::Bestselling,
                StoreSort::New => Sort::New,
                StoreSort::Discounted => Sort::Discounted,
            };
            store_page(CatalogQuery { search, sort, page }, json).await
        }
        Command::Product { id, json } => product(id, json).await,
    }
}

async fn session() -> Result<Session> {
    Session::load()
        .await?
        .ok_or(gog_core::Error::NotLoggedIn)
        .context("run `galaxy-rs login` first")
}

async fn installed_game(id: u64) -> Result<InstalledGame> {
    if let Some(game) = installed::find_installed(id).await? {
        return Ok(game);
    }
    if let Some(m) = gog_core::libraries::missing_games().await?.into_iter().find(|m| m.id == id) {
        return Err(gog_core::Error::NotConnected(m.name, m.path).into());
    }
    Err(gog_core::Error::NotInstalled(id).into())
}

async fn login(code: Option<String>) -> Result<()> {
    let input = match code {
        Some(c) => c,
        None => {
            println!("Open this URL and log in:\n\n  {}\n", auth::login_url());
            println!("You'll land on a mostly blank page. Copy its full URL (it contains `code=`) and paste it here.");
            print!("> ");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            line
        }
    };
    let code = auth::extract_code(&input)?;
    let tokens = AuthClient::default()
        .exchange_code(&code)
        .await
        .context("exchanging login code")?;
    store::save_tokens(&tokens).await?;
    println!("Logged in as user {}.", tokens.user_id);
    Ok(())
}

async fn library(json: bool, sort: LibrarySort) -> Result<()> {
    let mut games = session().await?.library().await?;
    match sort {
        LibrarySort::Title => {}
        LibrarySort::Purchased => games.sort_by_key(|g| g.purchase_order),
        LibrarySort::Released => games.sort_by(|a, b| b.release_date.cmp(&a.release_date)),
        LibrarySort::Rating => games.sort_by_key(|g| std::cmp::Reverse(g.rating)),
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&games)?);
        return Ok(());
    }
    for g in &games {
        let p = &g.platforms;
        let os: String = [(p.windows, 'W'), (p.mac, 'M'), (p.linux, 'L')]
            .iter()
            .map(|&(on, c)| if on { c } else { '-' })
            .collect();
        println!("{:>12}  {}  {}", g.id, os, g.title);
    }
    println!("\n{} games", games.len());
    Ok(())
}

async fn import_galaxy(ids: Vec<u64>, all: bool) -> Result<()> {
    let games = gog_core::import::find_galaxy_games().await?;
    if ids.is_empty() && !all {
        if games.is_empty() {
            println!("No games from the Windows GOG Galaxy client found in Proton prefixes.");
        }
        for g in &games {
            let state = match (g.imported, g.available) {
                (true, _) => "imported",
                (false, false) => "not connected",
                (false, true) => "",
            };
            println!("{:>12}  {:<40} {:<14} {state}", g.id, g.name, g.version);
        }
        if games.iter().any(|g| !g.imported && g.available) {
            println!("\nImport with `galaxy-rs import ID...` or `galaxy-rs import --all`.");
        }
        return Ok(());
    }
    let http = gog_core::http_client();
    for g in games.iter().filter(|g| !g.imported && g.available && (all || ids.contains(&g.id))) {
        match gog_core::import::import(&http, g).await {
            Ok(_) => println!("Imported {} ({}).", g.name, g.dir.display()),
            Err(e) => println!("Couldn't import {}: {e}", g.name),
        }
    }
    Ok(())
}

async fn locations(action: Option<LocationAction>) -> Result<()> {
    use gog_core::libraries;
    match action {
        Some(LocationAction::Add { path, default }) => libraries::add_library(&path, default).await?,
        Some(LocationAction::Remove { path }) => libraries::remove_library(&path).await?,
        Some(LocationAction::Default { path }) => libraries::set_default_library(&path).await?,
        Some(LocationAction::Drives) => {
            let drives = libraries::drives();
            if drives.is_empty() {
                println!("No SD cards or external drives are mounted.");
            }
            for d in drives {
                let free = d.free.map(gib).unwrap_or_else(|| "?".into());
                println!("  {:<10} {}  ({free} free)  -> add with: galaxy-rs locations add {:?}", d.label, d.mount.display(), d.suggested);
            }
            return Ok(());
        }
        None => {}
    }
    for l in libraries::libraries().await? {
        let free = l.free.map(gib).unwrap_or_else(|| "?".into());
        let state = if !l.available { "  NOT CONNECTED" } else { "" };
        let default = if l.default { "*" } else { " " };
        println!("{default} {}  [{}, {free} free]{state}", l.path.display(), l.label);
    }
    println!("(* = default for new installs)");
    Ok(())
}

fn gib(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64)
}

/// Token source, Ctrl-C cancel flag and progress printer for downloads.
fn download_tools(
    session: Session,
) -> (gog_core::install::TokenSource, Arc<AtomicBool>, impl Fn(gog_core::install::Progress) + Send + Sync + 'static) {
    let session = Arc::new(tokio::sync::Mutex::new(session));
    let token: gog_core::install::TokenSource = Arc::new(move || {
        let session = session.clone();
        Box::pin(async move { session.lock().await.access_token().await })
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let progress = |p: gog_core::install::Progress| {
        let pct = if p.total > 0 { p.done as f64 * 100.0 / p.total as f64 } else { 100.0 };
        print!("\r  {pct:5.1}%  {} / {}  ({}/{} files)   ", gib(p.done), gib(p.total), p.files_done, p.files_total);
        let _ = io::stdout().flush();
    };
    (token, cancel, progress)
}

/// How Steam should start games: the desktop app's play mode if it's
/// installed (it can ask about save conflicts), else this CLI.
fn default_launcher() -> Result<Vec<String>> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Ok(vec![appimage.to_string_lossy().into_owned(), "--play".into()]);
    }
    for app in ["/usr/bin/galaxy-app", "/usr/local/bin/galaxy-app"] {
        if std::path::Path::new(app).is_file() {
            return Ok(vec![app.into(), "--play".into()]);
        }
    }
    Ok(vec![std::env::current_exe()?.to_string_lossy().into_owned(), "play".into()])
}

async fn steam_add(id: u64, launcher: Option<Vec<String>>, config_dir: Option<PathBuf>) -> Result<()> {
    use gog_core::steam;

    let game = installed_game(id).await?;
    let launcher = match launcher {
        Some(l) => l,
        None => default_launcher()?,
    };
    let http = gog_core::http_client();
    let image = match Session::load().await? {
        Some(mut s) => s.library().await.ok().and_then(|l| l.into_iter().find(|g| g.id == id)).map(|g| g.image),
        None => None,
    };
    let product = catalog::product(&http, id).await.ok();
    let art = steam::artwork(
        image.as_deref(),
        product.as_ref().and_then(|p| p.background.clone()),
        product.and_then(|p| p.logo),
    );
    let added = match config_dir {
        Some(dir) => steam::add_shortcut_in(&[dir], &http, &game, &launcher, &art).await?,
        None => steam::add_shortcut(&http, &game, &launcher, &art).await?,
    };
    println!("Added {} to Steam (shortcut {}).", game.name, added.appid);
    println!("  launch script: {}", added.script.display());
    for f in &added.files {
        println!("  {}", f.display());
    }
    println!("Start Steam: it's in your library under Non-Steam games.");
    Ok(())
}

async fn update(id: u64) -> Result<()> {
    let game = installed_game(id).await?;
    let http = gog_core::http_client();
    let mut session = session().await?;
    let owned = session.library().await?.into_iter().map(|g| g.id).collect();
    let Some(info) = gog_core::install::check_update(&http, &game, &owned).await? else {
        println!("{} is up to date (or wasn't installed by galaxy-rs).", game.name);
        return Ok(());
    };
    println!("Updating {} from {} to {}...", game.name, info.current_version, info.new_version);
    if !info.new_dlc.is_empty() {
        println!("  adding DLC: {}", info.new_dlc.join(", "));
    }
    let (token, cancel, progress) = download_tools(session);
    let result = gog_core::install::update(&http, &game, &owned, token, progress, cancel).await;
    println!();
    match result {
        Ok(_) => {
            println!("{} is now on {}.", game.name, info.new_version);
            Ok(())
        }
        Err(gog_core::Error::Cancelled) => bail!("cancelled; run the same command again to resume"),
        Err(e) => Err(e.into()),
    }
}

async fn install(id: u64, dir: Option<PathBuf>, lang: &str, dry_run: bool, build: Option<String>) -> Result<()> {
    let mut session = session().await?;
    let owned = session.library().await?.into_iter().map(|g| g.id).collect();
    let http = gog_core::http_client();
    let plan = match &build {
        Some(b) => gog_core::install::plan_for_build(&http, id, b, &owned, lang).await?,
        None => gog_core::install::plan(&http, id, &owned, lang).await?,
    };
    let root = match dir {
        Some(d) => d,
        None => gog_core::install::install_root().await?,
    };
    let target = gog_core::install::install_dir(&plan, &root);
    let dlc = match plan.dlc.len() {
        0 => "no DLC".to_owned(),
        n => format!("{n} DLC"),
    };
    println!(
        "{} (build {}, {} of {}, {})\n  download {}, on disk {}\n  into {}",
        plan.name,
        plan.version,
        plan.language,
        plan.languages.join(" "),
        dlc,
        gib(plan.download_size),
        gib(plan.disk_size),
        target.display()
    );
    if dry_run {
        return Ok(());
    }

    let (token, cancel, progress) = download_tools(session);
    let started = std::time::Instant::now();
    let result = gog_core::install::install(&http, &plan, &root, token, progress, cancel).await;
    println!();
    match result {
        Ok(game) => {
            println!("Installed {} in {:.0?}.", game.name, started.elapsed());
            let runner = proton::resolve_for_game(&game).await?;
            println!("It will run with {}. Play it with `galaxy-rs play {id}`.", runner.describe());
            Ok(())
        }
        Err(gog_core::Error::Cancelled) => bail!("cancelled; run the same command again to resume"),
        Err(e) => Err(e.into()),
    }
}

async fn save_info(id: u64) -> Result<()> {
    let mut session = session().await?;
    let game = installed_game(id).await?;
    let ctx = proton::resolve_for_game(&game).await?.path_context();
    let (client_id, config, locations) = saves::save_locations(&mut session, &game, &ctx).await?;
    println!("{} (client {client_id})", game.name);
    if !config.enabled {
        println!("Cloud saves are not supported for this game.");
        return Ok(());
    }
    for loc in &locations {
        println!("  {:<12} {}", loc.name, loc.path.display());
    }
    let creds = session.game_credentials(id).await?;
    let token = session.game_token(&creds).await?;
    let user_id = session.tokens().user_id.clone();
    let files = saves::cloud::CloudStorage::new(session.http().clone(), &user_id, &creds.client_id, token)
        .list()
        .await?;
    println!("\n{} file(s) in the cloud:", files.len());
    for f in files {
        println!("  {}  {}  {}", f.last_modified.as_deref().unwrap_or("?"), f.hash, f.name);
    }
    Ok(())
}

async fn sync(session: &mut Session, game: &InstalledGame, opts: SyncOptions) -> Result<SyncReport> {
    let ctx: PathContext = proton::resolve_for_game(game).await?.path_context();
    let report = saves::sync_game(session, game, &ctx, opts).await?;
    print_report(&report);
    Ok(report)
}

fn print_report(report: &SyncReport) {
    match report.status {
        SyncStatus::Disabled => println!("This game has no cloud saves."),
        SyncStatus::Conflict => {
            println!("Save conflict: these files changed both here and in the cloud since the last sync:");
            for c in &report.conflicts {
                let when = |t: Option<chrono::DateTime<chrono::Utc>>, exists| match (exists, t) {
                    (false, _) => "deleted".to_owned(),
                    (true, Some(t)) => t.format("%Y-%m-%d %H:%M UTC").to_string(),
                    (true, None) => "?".to_owned(),
                };
                println!(
                    "  {}/{}  local: {}  cloud: {}",
                    c.location,
                    c.path,
                    when(c.local_modified, c.local_exists),
                    when(c.cloud_modified, c.cloud_exists)
                );
            }
            println!("Nothing was changed. Re-run with --keep local or --keep cloud.");
        }
        SyncStatus::Synced | SyncStatus::Planned => {
            let verb = if report.status == SyncStatus::Planned { "Would" } else { "Did" };
            if report.changes.is_empty() {
                println!("Saves are up to date.");
            }
            for c in &report.changes {
                println!("  {verb} {:?}: {}/{}", c.action, c.location, c.path);
            }
        }
    }
}

async fn play(id: u64) -> Result<()> {
    let mut session = session().await?;
    let game = installed_game(id).await?;

    println!("Syncing saves before launch...");
    if sync(&mut session, &game, SyncOptions::default()).await?.status == SyncStatus::Conflict {
        bail!("resolve the conflict with `galaxy-rs sync {id} --keep local|cloud` first");
    }

    let runner = proton::resolve_for_game(&game).await?;
    let setup = gog_core::redist::prepare(&gog_core::http_client(), &game, &runner, |s| println!("{s}")).await;
    if let Err(e) = setup {
        println!("Couldn't set up redistributables ({e}); starting anyway.");
    }
    println!("Starting {} ({})...", game.name, runner.describe());
    let g = game.clone();
    tokio::task::spawn_blocking(move || gog_core::launch::run_and_wait(&g, &runner)).await??;

    println!("Game exited. Syncing saves...");
    sync(&mut session, &game, SyncOptions::default()).await?;
    Ok(())
}

async fn list_protons() -> Result<()> {
    let protons = proton::find_protons();
    if protons.is_empty() {
        println!("No Proton found. Download GE-Proton with `galaxy-rs proton install`, or install it through Steam.");
    }
    for p in &protons {
        let rt = match &p.runtime {
            Some(rt) => format!(" (in {})", rt.file_name().unwrap_or_default().to_string_lossy()),
            None => String::new(),
        };
        let managed = if p.managed { " [downloaded by galaxy-rs]" } else { "" };
        println!("  {:<28} {}{rt}{managed}\n  {:<28} {}", p.name, p.version, "", p.path.display());
    }
    if !proton::wine_installed() {
        println!("\nSystem Wine: not installed");
    }
    let settings = RunnerSettings::load().await?;
    println!("\nDefault runner: {}", runner_text(&settings.default));
    Ok(())
}

fn runner_text(r: &Runner) -> String {
    match r {
        Runner::Auto => "auto (native, else GE-Proton, else newest Proton, else wine)".into(),
        Runner::Proton { name } => format!("proton:{name}"),
        Runner::Wine => "wine".into(),
        Runner::Native => "native".into(),
    }
}

fn parse_runner(s: &str) -> Result<Option<Runner>> {
    Ok(Some(match s {
        "reset" => return Ok(None),
        "auto" => Runner::Auto,
        "wine" => Runner::Wine,
        "native" => Runner::Native,
        "proton" => Runner::Proton {
            name: proton::find_protons().into_iter().next().context("no Proton installed")?.name,
        },
        other => {
            let name = other.strip_prefix("proton:").with_context(|| format!("unknown runner `{other}`"))?;
            if !proton::find_protons().iter().any(|p| p.name == name) {
                bail!("Proton `{name}` is not installed (see `galaxy-rs proton`)");
            }
            Runner::Proton { name: name.to_owned() }
        }
    }))
}

async fn set_runner(target: &str, runner: Option<&str>) -> Result<()> {
    let mut settings = RunnerSettings::load().await?;
    let id = match target {
        "default" => None,
        id => Some(id.parse::<u64>().with_context(|| format!("`{id}` is not a product id or `default`"))?),
    };
    if let Some(r) = runner {
        let r = parse_runner(r)?;
        match id {
            Some(id) => settings.set_game(id, r),
            None => settings.default = r.context("`reset` only applies to a game")?,
        }
        settings.save().await?;
    }
    match id {
        None => println!("Default runner: {}", runner_text(&settings.default)),
        Some(id) => {
            let set = settings.games.get(&id).map(runner_text).unwrap_or_else(|| "default".into());
            print!("Game {id} runner: {set}");
            if let Some(game) = installed::find_installed(id).await? {
                let resolved = proton::resolve_for_game(&game).await?;
                print!(" -> {}", resolved.describe());
                if let proton::Resolved::Proton { compat_data, .. } = &resolved {
                    print!("\n  prefix: {}", compat_data.join("pfx").display());
                }
            }
            println!();
        }
    }
    Ok(())
}

async fn region() -> Result<catalog::Region> {
    let http = gog_core::http_client();
    let token = match Session::load().await? {
        Some(mut s) => Some(s.access_token().await?),
        None => None,
    };
    Ok(catalog::region(&http, token.as_deref()).await.unwrap_or_default())
}

async fn store_page(query: CatalogQuery, json: bool) -> Result<()> {
    let region = region().await?;
    let page = catalog::catalog(&gog_core::http_client(), &region, &query).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(());
    }
    for p in &page.products {
        let price = match (&p.price, p.coming_soon) {
            (_, true) => "soon".to_owned(),
            (Some(pr), _) if pr.free => "free".to_owned(),
            (Some(pr), _) => format!("{} {}", pr.final_price, pr.discount.as_deref().unwrap_or("")),
            (None, _) => "-".to_owned(),
        };
        println!("{:>12}  {:<14}  {}", p.id, price.trim_end(), p.title);
    }
    println!("
page {} of {} ({} products, {})", query.page, page.pages, page.total, region.country);
    Ok(())
}

async fn product(id: u64, json: bool) -> Result<()> {
    let p = catalog::product(&gog_core::http_client(), id).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&p)?);
        return Ok(());
    }
    println!("{} ({})", p.title, p.id);
    println!("  released:   {}", p.release_date.as_deref().unwrap_or("?"));
    println!("  developer:  {}", p.developers.join(", "));
    println!("  publisher:  {}", p.publisher.as_deref().unwrap_or("?"));
    println!("  for sale:   {}", p.available_for_sale);
    println!("  tags:       {}", p.tags.join(", "));
    println!("  features:   {}", p.features.join(", "));
    println!("  systems:    {}", p.systems.iter().map(|s| s.os.as_str()).collect::<Vec<_>>().join(", "));
    println!("  languages:  {}", p.languages.len());
    println!("  media:      {} screenshots, {} videos", p.screenshots.len(), p.videos.len());
    println!("  store:      {}", p.store_link.as_deref().unwrap_or("?"));
    Ok(())
}

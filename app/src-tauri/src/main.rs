// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use gog_core::catalog::{self, CatalogPage, CatalogQuery, ProductDetails, Region};
use gog_core::install::{self, InstallPlan, Progress, TokenSource};
use gog_core::libraries;
use gog_core::proton::{self, Runner, RunnerSettings};
use gog_core::saves::{self, PathContext, Resolution, SyncOptions, SyncReport};
use gog_core::{auth, installed, store, AuthClient, Game, InstalledGame, Session};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{oneshot, Mutex};

#[derive(Default)]
struct AppState {
    session: Mutex<Option<Session>>,
    /// Product ids of games currently running.
    running: StdMutex<HashSet<u64>>,
    /// Store country/currency, looked up once per login state.
    region: Mutex<Option<Region>>,
    /// Owned product ids from the last library load (to include owned DLC in installs).
    owned: StdMutex<HashSet<u64>>,
    /// Running installs and updates, with the flag that cancels each one.
    installs: StdMutex<HashMap<u64, Arc<AtomicBool>>>,
    /// A GE-Proton download in progress, with the flag that cancels it.
    proton_download: StdMutex<Option<Arc<AtomicBool>>>,
    /// `--play <id>`: the app was started (e.g. by a Steam shortcut) just to
    /// sync, play and sync one game, then quit.
    play_request: Option<u64>,
}

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The logged-in user's id, if a saved session exists.
#[tauri::command]
async fn session_status(state: State<'_, AppState>) -> CmdResult<Option<String>> {
    let mut guard = state.session.lock().await;
    if guard.is_none() {
        *guard = Session::load().await.map_err(err)?;
    }
    Ok(guard.as_ref().map(|s| s.tokens().user_id.clone()))
}

/// Open GOG's login page in its own window and wait for the redirect.
#[tauri::command]
async fn login(app: AppHandle, state: State<'_, AppState>) -> CmdResult<String> {
    if let Some(win) = app.get_webview_window("login") {
        let _ = win.set_focus();
        return Err("login already in progress".into());
    }

    // Fired once: Some(code) on redirect, None if the user closes the window.
    let (tx, rx) = oneshot::channel::<Option<String>>();
    let tx = Arc::new(StdMutex::new(Some(tx)));
    let send = move |value: Option<String>| {
        if let Some(tx) = tx.lock().unwrap().take() {
            let _ = tx.send(value);
        }
    };

    let on_nav = send.clone();
    let win = WebviewWindowBuilder::new(&app, "login", WebviewUrl::External(auth::login_url()))
        .title("Log in to GOG")
        .inner_size(500.0, 700.0)
        .on_navigation(move |url| {
            if auth::is_redirect(url) {
                on_nav(auth::extract_code(url.as_str()).ok());
                return false;
            }
            true
        })
        .build()
        .map_err(err)?;
    win.on_window_event(move |e| {
        if matches!(e, WindowEvent::Destroyed) {
            send(None);
        }
    });

    let code = rx.await.ok().flatten();
    let _ = win.close();
    let code = code.ok_or("login cancelled")?;

    let tokens = AuthClient::default().exchange_code(&code).await.map_err(err)?;
    store::save_tokens(&tokens).await.map_err(err)?;
    let user_id = tokens.user_id.clone();
    *state.session.lock().await = Some(Session::new(tokens));
    *state.region.lock().await = None;
    Ok(user_id)
}

#[tauri::command]
async fn logout(state: State<'_, AppState>) -> CmdResult<()> {
    store::clear_tokens().await.map_err(err)?;
    *state.session.lock().await = None;
    *state.region.lock().await = None;
    Ok(())
}

#[tauri::command]
async fn library(state: State<'_, AppState>) -> CmdResult<Vec<Game>> {
    let mut guard = state.session.lock().await;
    let session = guard.as_mut().ok_or("not logged in")?;
    let games = session.library().await.map_err(err)?;
    *state.owned.lock().unwrap() = games.iter().map(|g| g.id).collect();
    Ok(games)
}

#[derive(Serialize)]
struct InstallInfo {
    plan: InstallPlan,
    /// Folder the game will be installed into.
    target: PathBuf,
    /// The location it goes in.
    root: PathBuf,
    /// Free space there, if known.
    free: Option<u64>,
    /// Every location, to choose from.
    locations: Vec<libraries::Library>,
}

async fn plan_install(id: u64, language: Option<String>, state: &AppState) -> CmdResult<InstallPlan> {
    let owned = state.owned.lock().unwrap().clone();
    let language = language.unwrap_or_else(|| "en-US".into());
    install::plan(&gog_core::http_client(), id, &owned, &language).await.map_err(err)
}

/// What installing a game would download, and where to. `language` defaults
/// to English (or the game's first language).
#[tauri::command]
async fn install_info(
    id: u64,
    language: Option<String>,
    root: Option<PathBuf>,
    state: State<'_, AppState>,
) -> CmdResult<InstallInfo> {
    let plan = plan_install(id, language, &state).await?;
    let root = match root {
        Some(r) => r,
        None => install::install_root().await.map_err(err)?,
    };
    Ok(InstallInfo {
        target: install::install_dir(&plan, &root),
        free: libraries::free_space(&root),
        locations: libraries::libraries().await.map_err(err)?,
        root,
        plan,
    })
}

/// All game locations (default first).
#[tauri::command]
async fn game_locations() -> CmdResult<Vec<libraries::Library>> {
    libraries::libraries().await.map_err(err)
}

/// Mounted SD cards and drives that could hold games.
#[tauri::command]
fn drives() -> Vec<libraries::Drive> {
    libraries::drives()
}

/// Let the user pick a folder for a new game location.
#[tauri::command]
async fn pick_location(app: AppHandle) -> CmdResult<Option<PathBuf>> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose a folder for games")
        .pick_folder(move |path| {
            let _ = tx.send(path);
        });
    match rx.await.map_err(err)? {
        Some(path) => Ok(Some(path.into_path().map_err(err)?)),
        None => Ok(None),
    }
}

#[tauri::command]
async fn add_location(path: PathBuf, make_default: bool) -> CmdResult<()> {
    libraries::add_library(&path, make_default).await.map_err(err)
}

#[tauri::command]
async fn remove_location(path: PathBuf) -> CmdResult<()> {
    libraries::remove_library(&path).await.map_err(err)
}

#[tauri::command]
async fn set_default_location(path: PathBuf) -> CmdResult<()> {
    libraries::set_default_library(&path).await.map_err(err)
}

/// Games installed by the Windows GOG Galaxy client in Proton prefixes.
#[tauri::command]
async fn galaxy_imports() -> CmdResult<Vec<gog_core::import::GalaxyGame>> {
    gog_core::import::find_galaxy_games().await.map_err(err)
}

#[derive(Serialize)]
struct ImportResult {
    id: u64,
    name: String,
    error: Option<String>,
}

/// Take over the given Windows Galaxy games (see `gog_core::import`).
#[tauri::command]
async fn import_galaxy_games(ids: Vec<u64>) -> CmdResult<Vec<ImportResult>> {
    let http = gog_core::http_client();
    let games = gog_core::import::find_galaxy_games().await.map_err(err)?;
    let mut results = Vec::new();
    for g in games.iter().filter(|g| ids.contains(&g.id) && !g.imported) {
        let error = gog_core::import::import(&http, g).await.err().map(|e| e.to_string());
        results.push(ImportResult { id: g.id, name: g.name.clone(), error });
    }
    Ok(results)
}

/// Known games whose card or drive isn't connected.
#[tauri::command]
async fn missing_games() -> CmdResult<Vec<libraries::MissingGame>> {
    libraries::missing_games().await.map_err(err)
}

/// Stop listing a missing game.
#[tauri::command]
async fn forget_game(path: PathBuf) -> CmdResult<()> {
    libraries::forget(&path).await.map_err(err)
}

#[derive(Clone, Serialize)]
struct InstallEvent {
    id: u64,
    #[serde(flatten)]
    progress: Progress,
}

/// Download and install a game. Progress arrives as `install-progress` events;
/// resolves with the installed game when done.
#[tauri::command]
async fn install_game(
    id: u64,
    language: Option<String>,
    root: Option<PathBuf>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> CmdResult<InstalledGame> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut installs = state.installs.lock().unwrap();
        if installs.contains_key(&id) {
            return Err("already installing".into());
        }
        installs.insert(id, cancel.clone());
    }
    let result = async {
        let plan = plan_install(id, language, &state).await?;
        let root = match root {
            Some(r) => r,
            None => install::install_root().await.map_err(err)?,
        };
        let token = token_source(&app);
        let emitter = app.clone();
        let progress = move |progress: Progress| {
            let _ = emitter.emit("install-progress", InstallEvent { id, progress });
        };
        install::install(&gog_core::http_client(), &plan, &root, token, progress, cancel)
            .await
            .map_err(err)
    }
    .await;
    state.installs.lock().unwrap().remove(&id);
    result
}

#[tauri::command]
fn cancel_install(id: u64, state: State<'_, AppState>) {
    if let Some(flag) = state.installs.lock().unwrap().get(&id) {
        flag.store(true, Ordering::Relaxed);
    }
}

/// Token source for long downloads; asks the shared session each time.
fn token_source(app: &AppHandle) -> TokenSource {
    let handle = app.clone();
    Arc::new(move || {
        let app = handle.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            let mut guard = state.session.lock().await;
            guard.as_mut().ok_or(gog_core::Error::NotLoggedIn)?.access_token().await
        })
    })
}

#[derive(Serialize)]
struct AppSettings {
    auto_update: bool,
    notifications: bool,
}

#[tauri::command]
async fn app_settings() -> CmdResult<AppSettings> {
    let s = store::load_settings().await.map_err(err)?;
    Ok(AppSettings { auto_update: s.auto_update.unwrap_or(true), notifications: s.notifications.unwrap_or(true) })
}

#[tauri::command]
async fn set_app_settings(auto_update: bool, notifications: bool) -> CmdResult<()> {
    let mut s = store::load_settings().await.map_err(err)?;
    s.auto_update = Some(auto_update);
    s.notifications = Some(notifications);
    store::save_settings(&s).await.map_err(err)
}

/// Show a desktop notification (if the user hasn't turned them off).
#[tauri::command]
async fn notify(title: String, body: String, app: AppHandle) -> CmdResult<()> {
    if store::load_settings().await.map_err(err)?.notifications == Some(false) {
        return Ok(());
    }
    app.notification().builder().title(title).body(body).show().map_err(err)
}

/// Owned product ids, loading the library if it hasn't been yet (needed to
/// spot newly bought DLC). Empty if not logged in or offline.
async fn owned_ids(state: &AppState) -> HashSet<u64> {
    let known = state.owned.lock().unwrap().clone();
    if !known.is_empty() {
        return known;
    }
    let mut guard = state.session.lock().await;
    let Some(session) = guard.as_mut() else { return known };
    let ids: HashSet<u64> = session.library().await.map(|l| l.into_iter().map(|g| g.id).collect()).unwrap_or_default();
    *state.owned.lock().unwrap() = ids.clone();
    ids
}

/// Whether one game has an update (or new DLC). `None` if not, or if it
/// can't be checked (e.g. offline).
#[tauri::command]
async fn check_update(id: u64, state: State<'_, AppState>) -> CmdResult<Option<install::UpdateInfo>> {
    let game = find_game(id).await?;
    if !game.managed {
        return Ok(None);
    }
    let owned = owned_ids(&state).await;
    Ok(install::check_update(&gog_core::http_client(), &game, &owned).await.ok().flatten())
}

/// Games galaxy-rs installed that have a newer build.
#[tauri::command]
async fn check_updates(state: State<'_, AppState>) -> CmdResult<Vec<install::UpdateInfo>> {
    let http = gog_core::http_client();
    let owned = owned_ids(&state).await;
    let mut updates = Vec::new();
    for game in installed::installed_games().await.map_err(err)?.iter().filter(|g| g.managed) {
        // One game's failure (e.g. delisted) shouldn't hide the others.
        if let Ok(Some(u)) = install::check_update(&http, game, &owned).await {
            updates.push(u);
        }
    }
    Ok(updates)
}

/// Update a game to its newest build. Progress arrives as `install-progress`
/// events, and `cancel_install` cancels it.
#[tauri::command]
async fn update_game(id: u64, app: AppHandle, state: State<'_, AppState>) -> CmdResult<InstalledGame> {
    let game = find_game(id).await?;
    if state.running.lock().unwrap().contains(&id) {
        return Err(format!("{} is running", game.name));
    }
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut installs = state.installs.lock().unwrap();
        if installs.contains_key(&id) {
            return Err("already downloading".into());
        }
        installs.insert(id, cancel.clone());
    }
    let owned = state.owned.lock().unwrap().clone();
    let emitter = app.clone();
    let progress = move |progress: Progress| {
        let _ = emitter.emit("install-progress", InstallEvent { id, progress });
    };
    let result = install::update(&gog_core::http_client(), &game, &owned, token_source(&app), progress, cancel)
        .await
        .map_err(err);
    state.installs.lock().unwrap().remove(&id);
    result
}

/// The command Steam should run to play a game: this AppImage or binary in
/// play mode (the id is added after it).
fn play_launcher() -> CmdResult<Vec<String>> {
    let exe = match std::env::var_os("APPIMAGE") {
        Some(a) => PathBuf::from(a),
        None => std::env::current_exe().map_err(err)?,
    };
    Ok(vec![exe.to_string_lossy().into_owned(), "--play".into()])
}

#[derive(Serialize)]
struct SteamAdded {
    #[serde(flatten)]
    shortcut: gog_core::steam::AddedShortcut,
    /// Steam was restarted to pick the game up.
    restarted: bool,
}

/// Add an installed game to Steam as a non-Steam game. Steam only reads its
/// shortcuts when it starts: if it's running, this fails with
/// "steam-running" unless `restart_steam`, in which case Steam is closed,
/// the game added, and Steam started again.
#[tauri::command]
async fn add_to_steam(id: u64, restart_steam: bool, state: State<'_, AppState>) -> CmdResult<SteamAdded> {
    use gog_core::steam;

    let game = find_game(id).await?;
    let restarted = steam::steam_running();
    if restarted {
        if !restart_steam {
            return Err("steam-running".into());
        }
        if !steam::shutdown_steam(std::time::Duration::from_secs(45)).await.map_err(err)? {
            return Err("Steam didn't close. Exit it from its menu (Steam > Exit) and try again.".into());
        }
    }
    let http = gog_core::http_client();
    let image = {
        let mut guard = state.session.lock().await;
        match guard.as_mut() {
            Some(s) => s.library().await.ok().and_then(|l| l.into_iter().find(|g| g.id == id)).map(|g| g.image),
            None => None,
        }
    };
    let product = catalog::product(&http, id).await.ok();
    let art = gog_core::steam::artwork(
        image.as_deref(),
        product.as_ref().and_then(|p| p.background.clone()),
        product.and_then(|p| p.logo),
    );
    let result = steam::add_shortcut(&http, &game, &play_launcher()?, &art).await.map_err(err);
    if restarted {
        // Bring Steam back even if adding failed.
        let _ = steam::start_steam();
    }
    Ok(SteamAdded { shortcut: result?, restarted })
}

/// The game id from `--play`, if the app was started in play mode.
#[tauri::command]
fn launch_request(state: State<'_, AppState>) -> Option<u64> {
    state.play_request
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

#[derive(Serialize)]
struct UninstallInfo {
    /// The game's Proton prefix, if it has one.
    prefix: Option<PathBuf>,
    prefix_size: u64,
    /// galaxy-rs added it to Steam.
    in_steam: bool,
}

/// What uninstalling a game could also remove.
#[tauri::command]
async fn uninstall_info(id: u64) -> CmdResult<UninstallInfo> {
    let prefix = proton::compat_data_dir(id).map_err(err)?;
    // A shared prefix (e.g. Windows Galaxy's) isn't offered for deletion.
    let (prefix, prefix_size) = if prefix.is_dir() && proton::shared_prefix(id).is_none() {
        let p = prefix.clone();
        let size = tokio::task::spawn_blocking(move || install::dir_size(&p)).await.map_err(err)?;
        (Some(prefix), size)
    } else {
        (None, 0)
    };
    Ok(UninstallInfo { prefix, prefix_size, in_steam: gog_core::steam::has_shortcut(id) })
}

/// Delete a game galaxy-rs installed; optionally its Proton prefix (local
/// saves and settings) and its Steam shortcut. Removing the shortcut needs
/// Steam closed: if it's running this fails with "steam-running" unless
/// `restart_steam`.
#[tauri::command]
async fn uninstall_game(
    id: u64,
    delete_prefix: bool,
    remove_from_steam: bool,
    restart_steam: bool,
    state: State<'_, AppState>,
) -> CmdResult<()> {
    use gog_core::steam;

    let game = find_game(id).await?;
    if state.running.lock().unwrap().contains(&id) {
        return Err(format!("{} is running", game.name));
    }
    let mut restarted = false;
    if remove_from_steam && steam::has_shortcut(id) {
        if steam::steam_running() {
            if !restart_steam {
                return Err("steam-running".into());
            }
            if !steam::shutdown_steam(std::time::Duration::from_secs(45)).await.map_err(err)? {
                return Err("Steam didn't close. Exit it from its menu (Steam > Exit) and try again.".into());
            }
            restarted = true;
        }
        let removed = steam::remove_shortcut(id).map_err(err);
        if restarted {
            let _ = steam::start_steam();
        }
        removed?;
    }
    install::uninstall(&game, delete_prefix).await.map_err(err)
}

#[tauri::command]
async fn installed_games() -> CmdResult<Vec<InstalledGame>> {
    installed::installed_games().await.map_err(err)
}

/// Let the user pick a game folder and remember it.
#[tauri::command]
async fn add_install(app: AppHandle) -> CmdResult<Option<InstalledGame>> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose a GOG game folder")
        .pick_folder(move |path| {
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(err)? else {
        return Ok(None);
    };
    let dir = path.into_path().map_err(err)?;
    match installed::add_manual_install(&dir).await.map_err(err)? {
        Some(game) => Ok(Some(game)),
        None => Err(format!("No GOG game found in {} (no goggame-*.info file).", dir.display())),
    }
}

async fn find_game(id: u64) -> CmdResult<InstalledGame> {
    if let Some(game) = installed::find_installed(id).await.map_err(err)? {
        return Ok(game);
    }
    // Installed on a card or drive that's been removed?
    if let Some(m) = libraries::missing_games().await.unwrap_or_default().into_iter().find(|m| m.id == id) {
        return Err(gog_core::Error::NotConnected(m.name, m.path).to_string());
    }
    Err(format!("game {id} is not installed"))
}

/// Save folders depend on which prefix the game runs in.
async fn path_context(game: &InstalledGame) -> CmdResult<PathContext> {
    Ok(proton::resolve_for_game(game).await.map_err(err)?.path_context())
}

#[derive(Serialize)]
struct RunnerOptions {
    /// Wine/Proton choices only matter on Linux.
    linux: bool,
    /// Installed Proton versions, newest first.
    protons: Vec<String>,
    /// System Wine is installed.
    wine: bool,
    settings: RunnerSettings,
}

#[tauri::command]
async fn runner_options() -> CmdResult<RunnerOptions> {
    Ok(RunnerOptions {
        linux: cfg!(target_os = "linux"),
        protons: proton::find_protons().into_iter().map(|p| p.name).collect(),
        wine: proton::wine_installed(),
        settings: RunnerSettings::load().await.map_err(err)?,
    })
}

/// Choose how a game runs; `None` follows the default.
#[tauri::command]
async fn set_runner(id: u64, runner: Option<Runner>, state: State<'_, AppState>) -> CmdResult<()> {
    if state.running.lock().unwrap().contains(&id) {
        return Err("can't change this while the game is running".into());
    }
    let mut settings = RunnerSettings::load().await.map_err(err)?;
    settings.set_game(id, runner);
    settings.save().await.map_err(err)
}

/// Every Proton build found (downloaded ones are `managed`).
#[tauri::command]
fn proton_versions() -> Vec<proton::ProtonVersion> {
    proton::find_protons()
}

/// The newest GE-Proton release (name, size).
#[tauri::command]
async fn ge_proton_latest() -> CmdResult<gog_core::ge_proton::Release> {
    gog_core::ge_proton::latest(&gog_core::http_client()).await.map_err(err)
}

/// Download the newest GE-Proton. Progress arrives as `proton-progress` events.
#[tauri::command]
async fn install_ge_proton(app: AppHandle, state: State<'_, AppState>) -> CmdResult<proton::ProtonVersion> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut slot = state.proton_download.lock().unwrap();
        if slot.is_some() {
            return Err("already downloading".into());
        }
        *slot = Some(cancel.clone());
    }
    let result = async {
        let http = gog_core::http_client();
        let release = gog_core::ge_proton::latest(&http).await.map_err(err)?;
        let progress = move |p: Progress| {
            let _ = app.emit("proton-progress", p);
        };
        gog_core::ge_proton::install(&http, &release, progress, cancel).await.map_err(err)
    }
    .await;
    *state.proton_download.lock().unwrap() = None;
    result
}

#[tauri::command]
fn cancel_ge_proton(state: State<'_, AppState>) {
    if let Some(flag) = state.proton_download.lock().unwrap().as_ref() {
        flag.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
async fn remove_proton(name: String) -> CmdResult<()> {
    gog_core::ge_proton::remove(&name).await.map_err(err)
}

/// Whether a game can be started: "no-runner" if it needs Proton or Wine
/// and neither is installed.
#[tauri::command]
async fn runner_ready(id: u64) -> CmdResult<()> {
    let game = find_game(id).await?;
    match proton::resolve_for_game(&game).await {
        Err(gog_core::Error::NoRunner) => Err("no-runner".into()),
        Err(e) => Err(err(e)),
        Ok(_) => Ok(()),
    }
}

/// Whether a game is in the app menu / on the desktop.
#[tauri::command]
fn game_shortcuts(id: u64) -> gog_core::desktop::Shortcuts {
    gog_core::desktop::shortcuts(id)
}

/// Add (or with `on: false`, remove) a game's app-menu or desktop shortcut.
#[tauri::command]
async fn set_shortcut(id: u64, place: gog_core::desktop::Place, on: bool) -> CmdResult<()> {
    if on {
        let game = find_game(id).await?;
        gog_core::desktop::add(&game, &play_launcher()?, place).map(|_| ()).map_err(err)
    } else {
        gog_core::desktop::remove(id, place).map_err(err)
    }
}

/// Open winecfg in the game's prefix.
#[tauri::command]
async fn open_winecfg(id: u64) -> CmdResult<()> {
    let game = find_game(id).await?;
    let resolved = proton::resolve_for_game(&game).await.map_err(err)?;
    tokio::task::spawn_blocking(move || proton::run_in_prefix(&resolved, &game, "winecfg", &[]))
        .await
        .map_err(err)?
        .map_err(err)
}

#[derive(Serialize)]
struct SaveInfo {
    enabled: bool,
    locations: Vec<saves::ResolvedLocation>,
}

#[tauri::command]
async fn save_info(id: u64, state: State<'_, AppState>) -> CmdResult<SaveInfo> {
    let game = find_game(id).await?;
    let mut guard = state.session.lock().await;
    let session = guard.as_mut().ok_or("not logged in")?;
    let ctx = path_context(&game).await?;
    let (_, config, locations) = saves::save_locations(session, &game, &ctx)
        .await
        .map_err(err)?;
    Ok(SaveInfo { enabled: config.enabled, locations })
}

#[tauri::command]
async fn sync_saves(id: u64, resolution: Resolution, state: State<'_, AppState>) -> CmdResult<SyncReport> {
    let game = find_game(id).await?;
    let ctx = path_context(&game).await?;
    let mut guard = state.session.lock().await;
    let session = guard.as_mut().ok_or("not logged in")?;
    let opts = SyncOptions { resolution, dry_run: false };
    saves::sync_game(session, &game, &ctx, opts)
        .await
        .map_err(err)
}

#[derive(Clone, Serialize)]
struct PrepareEvent {
    id: u64,
    text: String,
}

/// Before a launch: install the redistributables the game needs into its
/// prefix (once). Steps arrive as `prepare-status` events. Never fails the
/// launch: problems are returned as a message and the game can still start.
#[tauri::command]
async fn prepare_game(id: u64, app: AppHandle) -> CmdResult<Option<String>> {
    let game = find_game(id).await?;
    let resolved = proton::resolve_for_game(&game).await.map_err(err)?;
    let emit = move |text: String| {
        let _ = app.emit("prepare-status", PrepareEvent { id, text });
    };
    match gog_core::redist::prepare(&gog_core::http_client(), &game, &resolved, emit).await {
        Ok(_) => Ok(None),
        Err(e) => Ok(Some(format!("Couldn't set up redistributables: {e}"))),
    }
}

/// Start the game; resolves once it (and anything it spawned) has exited.
#[tauri::command]
async fn play_game(id: u64, state: State<'_, AppState>) -> CmdResult<()> {
    let game = find_game(id).await?;
    let runner = proton::resolve_for_game(&game).await.map_err(err)?;
    if !state.running.lock().unwrap().insert(id) {
        return Err(format!("{} is already running", game.name));
    }
    let result = tokio::task::spawn_blocking(move || gog_core::launch::run_and_wait(&game, &runner)).await;
    state.running.lock().unwrap().remove(&id);
    result.map_err(err)?.map_err(err)
}

async fn region(state: &AppState) -> Region {
    let mut cached = state.region.lock().await;
    if let Some(r) = cached.as_ref() {
        return r.clone();
    }
    let token = match state.session.lock().await.as_mut() {
        Some(s) => s.access_token().await.ok(),
        None => None,
    };
    let http = gog_core::http_client();
    // Fall back to US prices rather than failing the whole store.
    let r = catalog::region(&http, token.as_deref()).await.unwrap_or_default();
    *cached = Some(r.clone());
    r
}

#[tauri::command]
async fn store_catalog(query: CatalogQuery, state: State<'_, AppState>) -> CmdResult<CatalogPage> {
    let region = region(&state).await;
    catalog::catalog(&gog_core::http_client(), &region, &query).await.map_err(err)
}

#[tauri::command]
async fn store_product(id: u64) -> CmdResult<ProductDetails> {
    catalog::product(&gog_core::http_client(), id).await.map_err(err)
}

/// Open a GOG or YouTube page in the system browser. Anything else is refused,
/// since links can come from store descriptions.
#[tauri::command]
fn open_external(url: String, app: AppHandle) -> CmdResult<()> {
    let parsed = url::Url::parse(&url).map_err(err)?;
    let host = parsed.host_str().unwrap_or_default();
    let allowed = ["gog.com", "youtube.com"]
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")));
    if !matches!(parsed.scheme(), "https" | "http") || !allowed {
        return Err(format!("not opening {url}"));
    }
    app.opener().open_url(parsed.as_str(), None::<&str>).map_err(err)
}

/// Read controllers (e.g. a Steam Deck's, through Steam Input in Game Mode)
/// and send presses to the UI as `gamepad` events ("up", "down", "left",
/// "right", "a", "b"), which it uses to move between and press buttons.
fn spawn_gamepad_reader(app: AppHandle) {
    std::thread::spawn(move || {
        use gilrs::{Axis, Button, EventType};
        let Ok(mut gilrs) = gilrs::Gilrs::new() else { return };
        // The stick sends one press per push, like the D-pad.
        let (mut x_held, mut y_held) = (false, false);
        loop {
            let Some(event) = gilrs.next_event_blocking(Some(std::time::Duration::from_millis(500))) else {
                continue;
            };
            let press = match event.event {
                EventType::ButtonPressed(button, _) => match button {
                    Button::DPadUp => Some("up"),
                    Button::DPadDown => Some("down"),
                    Button::DPadLeft => Some("left"),
                    Button::DPadRight => Some("right"),
                    Button::South => Some("a"),
                    Button::East => Some("b"),
                    _ => None,
                },
                EventType::AxisChanged(Axis::LeftStickX, v, _) => {
                    let pushed = v.abs() > 0.6;
                    let fire = pushed && !x_held;
                    x_held = pushed || (x_held && v.abs() > 0.3);
                    fire.then_some(if v > 0.0 { "right" } else { "left" })
                }
                EventType::AxisChanged(Axis::LeftStickY, v, _) => {
                    let pushed = v.abs() > 0.6;
                    let fire = pushed && !y_held;
                    y_held = pushed || (y_held && v.abs() > 0.3);
                    fire.then_some(if v > 0.0 { "up" } else { "down" })
                }
                _ => None,
            };
            if let Some(p) = press {
                let _ = app.emit("gamepad", p);
            }
        }
    });
}

/// `--play <id>` from the command line (how Steam shortcuts start games).
fn play_arg() -> Option<u64> {
    let args: Vec<String> = std::env::args().collect();
    let i = args.iter().position(|a| a == "--play")?;
    args.get(i + 1)?.parse().ok()
}

fn main() {
    let play_request = play_arg();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .manage(AppState { play_request, ..Default::default() })
        .setup(move |app| {
            spawn_gamepad_reader(app.handle().clone());
            if play_request.is_some() {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.set_size(tauri::LogicalSize::new(720.0, 420.0));
                    let _ = win.center();
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            session_status,
            login,
            logout,
            library,
            installed_games,
            add_install,
            save_info,
            sync_saves,
            play_game,
            runner_options,
            install_info,
            game_locations,
            drives,
            pick_location,
            add_location,
            remove_location,
            set_default_location,
            missing_games,
            galaxy_imports,
            proton_versions,
            ge_proton_latest,
            install_ge_proton,
            cancel_ge_proton,
            remove_proton,
            runner_ready,
            game_shortcuts,
            set_shortcut,
            import_galaxy_games,
            forget_game,
            install_game,
            cancel_install,
            uninstall_game,
            uninstall_info,
            check_updates,
            check_update,
            app_settings,
            set_app_settings,
            notify,
            prepare_game,
            update_game,
            add_to_steam,
            launch_request,
            quit,
            set_runner,
            open_winecfg,
            store_catalog,
            store_product,
            open_external
        ])
        .run(tauri::generate_context!())
        .expect("error while running galaxy-rs");
}

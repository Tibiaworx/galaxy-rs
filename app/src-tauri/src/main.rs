// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::sync::{Arc, Mutex as StdMutex};

use gog_core::catalog::{self, CatalogPage, CatalogQuery, ProductDetails, Region};
use gog_core::proton::{self, Runner, RunnerSettings};
use gog_core::saves::{self, PathContext, Resolution, SyncOptions, SyncReport};
use gog_core::{auth, installed, store, AuthClient, Game, InstalledGame, Session};
use serde::Serialize;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{oneshot, Mutex};

#[derive(Default)]
struct AppState {
    session: Mutex<Option<Session>>,
    /// Product ids of games currently running.
    running: StdMutex<HashSet<u64>>,
    /// Store country/currency, looked up once per login state.
    region: Mutex<Option<Region>>,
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
    session.library().await.map_err(err)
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
    installed::find_installed(id)
        .await
        .map_err(err)?
        .ok_or_else(|| format!("game {id} is not installed"))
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
    settings: RunnerSettings,
}

#[tauri::command]
async fn runner_options() -> CmdResult<RunnerOptions> {
    Ok(RunnerOptions {
        linux: cfg!(target_os = "linux"),
        protons: proton::find_protons().into_iter().map(|p| p.name).collect(),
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

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::default())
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
            set_runner,
            open_winecfg,
            store_catalog,
            store_product,
            open_external
        ])
        .run(tauri::generate_context!())
        .expect("error while running galaxy-rs");
}

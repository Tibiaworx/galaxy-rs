// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex as StdMutex};

use gog_core::{auth, store, AuthClient, Game, Session};
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::sync::{oneshot, Mutex};

#[derive(Default)]
struct AppState {
    session: Mutex<Option<Session>>,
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
    Ok(user_id)
}

#[tauri::command]
async fn logout(state: State<'_, AppState>) -> CmdResult<()> {
    store::clear_tokens().await.map_err(err)?;
    *state.session.lock().await = None;
    Ok(())
}

#[tauri::command]
async fn library(state: State<'_, AppState>) -> CmdResult<Vec<Game>> {
    let mut guard = state.session.lock().await;
    let session = guard.as_mut().ok_or("not logged in")?;
    session.library().await.map_err(err)
}

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![session_status, login, logout, library])
        .run(tauri::generate_context!())
        .expect("error while running galaxy-rs");
}

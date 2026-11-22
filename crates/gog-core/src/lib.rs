//! Core GOG client logic shared by the CLI and the Tauri app.
//!
//! Everything here talks to GOG's public web APIs; nothing is derived from
//! the official Galaxy client's code.

pub mod auth;
pub mod catalog;
pub mod content;
pub mod desktop;
pub mod error;
pub mod ge_proton;
pub mod host_env;
pub mod import;
pub mod install;
pub mod installed;
pub mod libraries;
pub mod launch;
pub mod library;
pub mod proton;
pub mod redist;
pub mod saves;
pub mod steam;
pub mod store;

use std::collections::HashMap;

pub use auth::{AuthClient, Tokens};
pub use content::GameCredentials;
pub use error::{Error, Result};
pub use installed::{InstalledGame, PlayTask};
pub use library::{Game, Library, Platforms};

/// A logged-in session: holds tokens and refreshes them when they expire.
pub struct Session {
    http: reqwest::Client,
    auth: AuthClient,
    tokens: Tokens,
    /// Per-game credentials and tokens, keyed by product id / client id.
    game_creds: HashMap<u64, GameCredentials>,
    game_tokens: HashMap<String, Tokens>,
}

impl Session {
    pub fn new(tokens: Tokens) -> Self {
        let http = http_client();
        Self {
            auth: AuthClient::with_client(http.clone()),
            http,
            tokens,
            game_creds: HashMap::new(),
            game_tokens: HashMap::new(),
        }
    }

    /// Load the saved session from disk, if any.
    pub async fn load() -> Result<Option<Self>> {
        Ok(store::load_tokens().await?.map(Self::new))
    }

    pub fn tokens(&self) -> &Tokens {
        &self.tokens
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Return a valid access token, refreshing (and persisting) it if needed.
    pub async fn access_token(&mut self) -> Result<String> {
        if self.tokens.is_expired() {
            self.tokens = self.auth.refresh(&self.tokens.refresh_token).await?;
            store::save_tokens(&self.tokens).await?;
        }
        Ok(self.tokens.access_token.clone())
    }

    pub async fn library(&mut self) -> Result<Vec<Game>> {
        let token = self.access_token().await?;
        Library::new(&self.http, &token).owned_games().await
    }

    pub async fn game_credentials(&mut self, product_id: u64) -> Result<GameCredentials> {
        if let Some(c) = self.game_creds.get(&product_id) {
            return Ok(c.clone());
        }
        let creds = content::game_credentials(&self.http, product_id).await?;
        self.game_creds.insert(product_id, creds.clone());
        Ok(creds)
    }

    /// Access token for a game's own client (cloud storage), cached until expiry.
    pub async fn game_token(&mut self, creds: &GameCredentials) -> Result<String> {
        if let Some(t) = self.game_tokens.get(&creds.client_id).filter(|t| !t.is_expired()) {
            return Ok(t.access_token.clone());
        }
        // Make sure our own refresh token is current first.
        self.access_token().await?;
        let tokens = self.auth.game_token(creds, &self.tokens.refresh_token).await?;
        let access = tokens.access_token.clone();
        self.game_tokens.insert(creds.client_id.clone(), tokens);
        Ok(access)
    }
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("galaxy-rs/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build HTTP client")
}

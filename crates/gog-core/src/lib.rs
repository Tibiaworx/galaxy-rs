//! Core GOG client logic shared by the CLI and the Tauri app.
//!
//! Everything here talks to GOG's public web APIs; nothing is derived from
//! the official Galaxy client's code.

pub mod auth;
pub mod error;
pub mod library;
pub mod store;

pub use auth::{AuthClient, Tokens};
pub use error::{Error, Result};
pub use library::{Game, Library, Platforms};

/// A logged-in session: holds tokens and refreshes them when they expire.
pub struct Session {
    http: reqwest::Client,
    auth: AuthClient,
    tokens: Tokens,
}

impl Session {
    pub fn new(tokens: Tokens) -> Self {
        let http = http_client();
        Self {
            auth: AuthClient::with_client(http.clone()),
            http,
            tokens,
        }
    }

    /// Load the saved session from disk, if any.
    pub async fn load() -> Result<Option<Self>> {
        Ok(store::load_tokens().await?.map(Self::new))
    }

    pub fn tokens(&self) -> &Tokens {
        &self.tokens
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
}

pub(crate) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("galaxy-rs/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("failed to build HTTP client")
}

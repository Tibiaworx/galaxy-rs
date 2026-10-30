//! OAuth2 login against auth.gog.com.
//!
//! GOG only accepts the Galaxy client's id/secret pair with this redirect URI.
//! These values are public and used by every third-party GOG client
//! (lgogdownloader, Minigalaxy, Heroic, ...).

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{check, Error, Result};

pub const CLIENT_ID: &str = "46899977096215655";
pub const CLIENT_SECRET: &str = "9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9";
pub const REDIRECT_URI: &str = "https://embed.gog.com/on_login_success?origin=client";

const AUTH_URL: &str = "https://auth.gog.com/auth";
const TOKEN_URL: &str = "https://auth.gog.com/token";

/// Refresh this many seconds before the token actually expires.
const EXPIRY_MARGIN_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub user_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Unix time the token was issued; filled in locally.
    #[serde(default)]
    pub obtained_at: u64,
}

impl Tokens {
    pub fn is_expired(&self) -> bool {
        now() + EXPIRY_MARGIN_SECS >= self.obtained_at + self.expires_in
    }
}

/// The page the user logs in on. After login GOG redirects to
/// `REDIRECT_URI&code=...`.
pub fn login_url() -> Url {
    Url::parse_with_params(
        AUTH_URL,
        &[
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("response_type", "code"),
            ("layout", "client2"),
        ],
    )
    .expect("static URL is valid")
}

/// Is this the URL GOG redirects to once login has finished?
pub fn is_redirect(url: &Url) -> bool {
    url.host_str() == Some("embed.gog.com") && url.path() == "/on_login_success"
}

/// Pull the authorization code out of the redirect URL. Also accepts a bare code.
pub fn extract_code(input: &str) -> Result<String> {
    let input = input.trim();
    match Url::parse(input) {
        Ok(url) => url
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
            .ok_or_else(|| Error::MissingCode(input.to_owned())),
        Err(_) if !input.is_empty() && !input.contains(char::is_whitespace) => Ok(input.to_owned()),
        Err(_) => Err(Error::MissingCode(input.to_owned())),
    }
}

pub struct AuthClient {
    http: reqwest::Client,
}

impl Default for AuthClient {
    fn default() -> Self {
        Self::with_client(crate::http_client())
    }
}

impl AuthClient {
    pub fn with_client(http: reqwest::Client) -> Self {
        Self { http }
    }

    /// Exchange the authorization code from the redirect for tokens.
    pub async fn exchange_code(&self, code: &str) -> Result<Tokens> {
        self.token_request(
            CLIENT_ID,
            CLIENT_SECRET,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", REDIRECT_URI),
            ],
        )
        .await
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        self.token_request(
            CLIENT_ID,
            CLIENT_SECRET,
            &[("grant_type", "refresh_token"), ("refresh_token", refresh_token)],
        )
        .await
    }

    /// Get a token for a specific game's client (needed for its cloud storage),
    /// using the user's main refresh token.
    pub async fn game_token(
        &self,
        game: &crate::content::GameCredentials,
        refresh_token: &str,
    ) -> Result<Tokens> {
        self.token_request(
            &game.client_id,
            &game.client_secret,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("without_new_session", "1"),
            ],
        )
        .await
    }

    async fn token_request(&self, client_id: &str, client_secret: &str, params: &[(&str, &str)]) -> Result<Tokens> {
        let resp = self
            .http
            .get(TOKEN_URL)
            .query(&[("client_id", client_id), ("client_secret", client_secret)])
            .query(params)
            .send()
            .await?;
        let mut tokens: Tokens = check(resp).await?.json().await?;
        tokens.obtained_at = now();
        Ok(tokens)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_code_from_redirect() {
        let url = "https://embed.gog.com/on_login_success?origin=client&code=abc123";
        assert_eq!(extract_code(url).unwrap(), "abc123");
        assert!(is_redirect(&Url::parse(url).unwrap()));
    }

    #[test]
    fn accepts_bare_code() {
        assert_eq!(extract_code("  abc123 \n").unwrap(), "abc123");
    }

    #[test]
    fn rejects_url_without_code() {
        assert!(extract_code("https://embed.gog.com/on_login_success?origin=client").is_err());
    }

    #[test]
    fn expiry() {
        let mut t = Tokens {
            access_token: String::new(),
            refresh_token: String::new(),
            expires_in: 3600,
            user_id: String::new(),
            session_id: None,
            obtained_at: now(),
        };
        assert!(!t.is_expired());
        t.obtained_at -= 3600;
        assert!(t.is_expired());
    }
}

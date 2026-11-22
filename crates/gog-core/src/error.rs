use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("GOG API returned {status}: {body}")]
    Api { status: u16, body: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("no login code found in {0}")]
    MissingCode(String),

    #[error("not logged in")]
    NotLoggedIn,

    #[error("could not determine a config directory for this platform")]
    NoConfigDir,

    #[error("game {0} has no Galaxy (v2) Windows build")]
    NoBuild(u64),

    #[error("game {0} is not installed")]
    NotInstalled(u64),

    #[error("game has no launch task")]
    NoPlayTask,

    #[error("unknown save path variable <?{0}?>")]
    UnknownPathVariable(String),

    #[error("could not find the {0} folder")]
    MissingFolder(&'static str),

    #[error("no Steam install found")]
    NoSteam,

    #[error("No Proton or Wine is installed to run Windows games. Download GE-Proton in Settings, or install Wine.")]
    NoRunner,

    #[error("Proton version \"{0}\" is not installed")]
    ProtonNotFound(String),

    #[error("{0} runs natively, not in a Wine prefix")]
    NotWine(String),

    #[error("cancelled")]
    Cancelled,

    #[error("that's the default location for new games; make another one the default first")]
    DefaultLibrary,

    #[error("{0} is on a drive that isn't connected ({1}). Insert the SD card or connect the drive, then try again.")]
    NotConnected(String, std::path::PathBuf),

    #[error("Steam is running. Close Steam completely (Steam menu > Exit), then try again.")]
    SteamRunning,

    #[error("download of chunk {0} failed or was corrupt")]
    Corrupt(String),

    #[error("installed into {0}, but no goggame-*.info file was found there")]
    NoGameInfo(std::path::PathBuf),

    #[error("{0} wasn't installed by galaxy-rs, so it won't be deleted")]
    NotManaged(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Turn a non-2xx response into `Error::Api` with the body attached.
pub(crate) async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        Ok(resp)
    } else {
        let body = resp.text().await.unwrap_or_default();
        Err(Error::Api { status: status.as_u16(), body })
    }
}

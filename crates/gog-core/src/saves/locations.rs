//! Where a game keeps its saves.
//!
//! GOG publishes each game's save folders in its Galaxy remote config, as
//! templates like `<?DOCUMENTS?>\The Witcher 3`. Games that use the Galaxy SDK's
//! storage instead have cloud saves enabled with no locations; they save to
//! the `__default` folder under Galaxy's application data.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{check, Error, Result};

const REMOTE_CONFIG: &str = "https://remote-config.gog.com/components/galaxy_client/clients";
pub const DEFAULT_LOCATION: &str = "__default";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveConfig {
    pub enabled: bool,
    /// Bytes; 0 or missing means no stated limit.
    pub quota: Option<u64>,
    pub locations: Vec<SaveLocation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveLocation {
    /// Also the folder prefix used in cloud storage.
    pub name: String,
    #[serde(rename = "location")]
    pub template: String,
}

/// How to turn path templates into real folders.
#[derive(Debug, Clone)]
pub enum PathContext {
    /// Running on Windows: use the user's real known folders.
    Windows,
    /// Running a Windows game in a Wine prefix (Linux).
    Wine { prefix: PathBuf, user: String },
}

impl PathContext {
    pub fn native() -> Self {
        if cfg!(windows) {
            PathContext::Windows
        } else {
            let home = dirs::home_dir().unwrap_or_default();
            PathContext::Wine {
                prefix: std::env::var_os("WINEPREFIX").map(PathBuf::from).unwrap_or(home.join(".wine")),
                user: std::env::var("USER").unwrap_or_else(|_| "steamuser".into()),
            }
        }
    }

    fn user_dir(&self) -> Result<PathBuf> {
        match self {
            PathContext::Windows => dirs::home_dir().ok_or(Error::MissingFolder("user profile")),
            PathContext::Wine { prefix, user } => Ok(prefix.join("drive_c").join("users").join(user)),
        }
    }

    fn known_folder(&self, var: &str, install_dir: &Path) -> Result<PathBuf> {
        let windows = matches!(self, PathContext::Windows);
        let user = self.user_dir()?;
        Ok(match var {
            "INSTALL" => install_dir.to_path_buf(),
            "DOCUMENTS" if windows => dirs::document_dir().ok_or(Error::MissingFolder("Documents"))?,
            "DOCUMENTS" => user.join("Documents"),
            "SAVED_GAMES" => user.join("Saved Games"),
            "APPLICATION_DATA_LOCAL" if windows => dirs::data_local_dir().ok_or(Error::MissingFolder("AppData\\Local"))?,
            "APPLICATION_DATA_LOCAL" => user.join("AppData").join("Local"),
            "APPLICATION_DATA_LOCAL_LOW" => user.join("AppData").join("LocalLow"),
            "APPLICATION_DATA_ROAMING" if windows => dirs::data_dir().ok_or(Error::MissingFolder("AppData\\Roaming"))?,
            "APPLICATION_DATA_ROAMING" => user.join("AppData").join("Roaming"),
            other => return Err(Error::UnknownPathVariable(other.to_owned())),
        })
    }

    /// Resolve a location template to an absolute folder.
    pub fn resolve(&self, template: &str, install_dir: &Path) -> Result<PathBuf> {
        let (mut path, rest) = match template.strip_prefix("<?").and_then(|t| t.split_once("?>")) {
            Some((var, rest)) => (self.known_folder(var, install_dir)?, rest),
            None => (install_dir.to_path_buf(), template),
        };
        // Templates use `\`, sometimes doubled; split on either separator.
        for part in rest.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                path.pop();
            } else {
                path.push(part);
            }
        }
        Ok(path)
    }

    /// Galaxy SDK storage for games without explicit locations.
    pub fn default_location(&self, client_id: &str) -> Result<PathBuf> {
        let local = self.known_folder("APPLICATION_DATA_LOCAL", Path::new(""))?;
        Ok(local
            .join("GOG.com")
            .join("Galaxy")
            .join("Applications")
            .join(client_id)
            .join("Storage")
            .join("Shared")
            .join("Files"))
    }
}

#[derive(Deserialize)]
struct RemoteConfig {
    content: RemoteContent,
}

#[derive(Deserialize)]
struct RemoteContent {
    #[serde(rename = "Windows")]
    windows: Option<PlatformConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlatformConfig {
    cloud_storage: Option<SaveConfig>,
}

pub async fn fetch_save_config(http: &reqwest::Client, client_id: &str) -> Result<SaveConfig> {
    let url = format!("{REMOTE_CONFIG}/{client_id}?component_version=2.0.45");
    let config: RemoteConfig = check(http.get(url).send().await?).await?.json().await?;
    let mut saves = config
        .content
        .windows
        .and_then(|w| w.cloud_storage)
        .unwrap_or_default();
    if saves.enabled && saves.locations.is_empty() {
        saves.locations.push(SaveLocation {
            name: DEFAULT_LOCATION.into(),
            template: String::new(),
        });
    }
    Ok(saves)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wine() -> PathContext {
        PathContext::Wine { prefix: "/pfx".into(), user: "me".into() }
    }

    #[test]
    fn resolves_templates_in_wine_prefix() {
        let install = Path::new("/games/w3");
        let user = Path::new("/pfx/drive_c/users/me");
        assert_eq!(
            wine().resolve(r"<?DOCUMENTS?>\\The Witcher 3", install).unwrap(),
            user.join("Documents").join("The Witcher 3")
        );
        assert_eq!(
            wine().resolve("<?APPLICATION_DATA_LOCAL_LOW?>/Dev/Game", install).unwrap(),
            user.join("AppData").join("LocalLow").join("Dev").join("Game")
        );
        assert_eq!(
            wine().resolve(r"<?INSTALL?>\saves\..\save", install).unwrap(),
            install.join("save")
        );
    }

    #[test]
    fn rejects_unknown_variables() {
        assert!(wine().resolve("<?NOPE?>/x", Path::new("/g")).is_err());
    }

    #[test]
    fn parses_remote_config() {
        let json = r#"{"content":{"Windows":{"cloudStorage":{"enabled":true,"locations":[]}}}}"#;
        let cfg: RemoteConfig = serde_json::from_str(json).unwrap();
        let saves = cfg.content.windows.unwrap().cloud_storage.unwrap();
        assert!(saves.enabled && saves.locations.is_empty());
    }
}

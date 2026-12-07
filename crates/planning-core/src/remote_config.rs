//! Machine-local remote storage configuration.
//!
//! The bearer token and device identity never enter D1. The file is written
//! atomically with `0600` permissions so a crash cannot leave a partial config.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MODE_LOCAL: &str = "local";
pub const MODE_REMOTE: &str = "remote";
/// Central `planning-server` mode. Ordinary Research is server-owned while
/// Automations stay in the device-local `automations.sqlite3`.
pub const MODE_SERVER: &str = "server";

fn default_id_epoch_ms() -> u64 {
    crate::domain::REMOTE_ID_EPOCH_MS
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub api_base_url: String,
    #[serde(default)]
    pub auth_token: String,
    #[serde(default = "default_storage_mode")]
    pub storage_mode: String,
    #[serde(default)]
    pub local_workspace_dir: String,
    #[serde(default)]
    pub device_id: u32,
    #[serde(default)]
    pub device_name: String,
    #[serde(default = "default_id_epoch_ms")]
    pub id_epoch_ms: u64,
}

fn default_storage_mode() -> String {
    MODE_LOCAL.into()
}

impl RemoteConfig {
    pub fn path() -> Result<PathBuf, String> {
        let home = std::env::var_os("HOME").ok_or("HOME is unavailable")?;
        Ok(PathBuf::from(home)
            .join("Library/Application Support/What the hell are you planning/remote-config.json"))
    }

    pub fn load() -> Result<Option<Self>, String> {
        let path = Self::path()?;
        let payload = match std::fs::read(&path) {
            Ok(payload) => payload,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "Cannot read remote configuration {}: {error}",
                    path.display()
                ));
            }
        };
        let config: Self = serde_json::from_slice(&payload)
            .map_err(|error| format!("Invalid remote configuration: {error}"))?;
        config.validate()?;
        Ok(Some(config))
    }

    pub fn load_remote() -> Result<Option<Self>, String> {
        Ok(Self::load()?.filter(|config| config.is_remote()))
    }

    pub fn load_server() -> Result<Option<Self>, String> {
        Ok(Self::load()?.filter(|config| config.is_server()))
    }

    pub fn validate(&self) -> Result<(), String> {
        reqwest::Url::parse(self.api_base_url.trim())
            .map_err(|error| format!("Invalid api_base_url in remote configuration: {error}"))?;
        match self.storage_mode.as_str() {
            MODE_LOCAL => {}
            MODE_REMOTE => {
                if self.auth_token.trim().is_empty() {
                    return Err("Remote storage requires auth_token in remote-config.json.".into());
                }
                if self.local_workspace_dir.trim().is_empty()
                    || !Path::new(self.local_workspace_dir.trim()).is_absolute()
                {
                    return Err(
                        "Remote storage requires an absolute local_workspace_dir in remote-config.json."
                            .into(),
                    );
                }
            }
            MODE_SERVER => {
                if self.auth_token.trim().is_empty() {
                    return Err(
                        "Central server mode requires auth_token in remote-config.json.".into(),
                    );
                }
                if self.local_workspace_dir.trim().is_empty()
                    || !Path::new(self.local_workspace_dir.trim()).is_absolute()
                {
                    return Err(
                        "Central server mode requires an absolute local_workspace_dir in remote-config.json."
                            .into(),
                    );
                }
            }
            other => {
                return Err(format!(
                    "Unsupported storage_mode {other:?}; expected \"local\", \"remote\", or \"server\"."
                ));
            }
        }
        Ok(())
    }

    pub fn is_remote(&self) -> bool {
        self.storage_mode == MODE_REMOTE
    }

    pub fn is_server(&self) -> bool {
        self.storage_mode == MODE_SERVER
    }

    pub fn data_dir(&self) -> PathBuf {
        Path::new(self.local_workspace_dir.trim()).join("workspace")
    }

    pub fn save(&self) -> Result<(), String> {
        self.validate()?;
        let path = Self::path()?;
        let parent = path
            .parent()
            .ok_or("Remote configuration path has no parent")?;
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Cannot create remote configuration directory {}: {error}",
                parent.display()
            )
        })?;
        let payload = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("Cannot encode remote configuration: {error}"))?;
        let temporary = path.with_extension("json.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|error| format!("Cannot create {}: {error}", temporary.display()))?;
        file.write_all(&payload)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("Cannot write {}: {error}", temporary.display()))?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
                .map_err(|error| format!("Cannot protect {}: {error}", temporary.display()))?;
        }
        std::fs::rename(&temporary, &path)
            .map_err(|error| format!("Cannot install {}: {error}", path.display()))?;
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    }
}

pub fn default_device_name() -> String {
    let user = std::env::var("USER").unwrap_or_else(|_| "macOS".into());
    format!("{user}'s Mac")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_mode_requires_token_and_absolute_workspace() {
        let mut config = RemoteConfig {
            api_base_url: "https://sync.example.com".into(),
            auth_token: String::new(),
            storage_mode: MODE_REMOTE.into(),
            local_workspace_dir: "/tmp/workspace".into(),
            device_id: 0,
            device_name: "test".into(),
            id_epoch_ms: default_id_epoch_ms(),
        };
        assert!(config.validate().is_err());
        config.auth_token = "secret".into();
        assert!(config.validate().is_ok());
        config.local_workspace_dir = "relative".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn server_mode_requires_token_and_absolute_local_workspace() {
        let mut config = RemoteConfig {
            api_base_url: "https://planning.example.com".into(),
            auth_token: String::new(),
            storage_mode: MODE_SERVER.into(),
            local_workspace_dir: "/tmp/workspace".into(),
            device_id: 0,
            device_name: "test".into(),
            id_epoch_ms: default_id_epoch_ms(),
        };
        assert!(config.is_server());
        assert!(config.validate().is_err());
        config.auth_token = "secret".into();
        assert!(config.validate().is_ok());
        config.local_workspace_dir = "relative".into();
        assert!(config.validate().is_err());
    }
}

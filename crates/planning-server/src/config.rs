//! Server configuration loaded from an optional TOML file plus defaults.

use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:8787";
pub const DEFAULT_AUTH_TOKEN_ENV: &str = "PLANNING_SERVER_TOKEN";
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 3;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub listen_addr: String,
    pub data_dir: PathBuf,
    pub auth_token_env: String,
    /// Always false on the server. Kept for the health/capability contract.
    pub browser_enabled: bool,
    pub opencode_path: String,
    pub codex_path: String,
    pub max_concurrent_runs: usize,
    /// Optional seed settings applied only when the workspace still uses the
    /// built-in defaults. Editing settings through the API always wins.
    pub default_model: Option<String>,
    pub default_agent: Option<String>,
    /// Programmatic/embedded token override. The binary always resolves the
    /// bearer token from `auth_token_env`; tests and embedders can inject one
    /// without mutating process-wide environment variables.
    pub auth_token_value: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: DEFAULT_LISTEN_ADDR.into(),
            data_dir: default_data_dir(),
            auth_token_env: DEFAULT_AUTH_TOKEN_ENV.into(),
            browser_enabled: false,
            opencode_path: default_opencode_path(),
            codex_path: planning_core::codex::detect_executable(),
            max_concurrent_runs: DEFAULT_MAX_CONCURRENT_RUNS,
            default_model: None,
            default_agent: None,
            auth_token_value: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    listen_addr: Option<String>,
    data_dir: Option<String>,
    auth_token_env: Option<String>,
    browser_enabled: Option<bool>,
    opencode_path: Option<String>,
    codex_path: Option<String>,
    max_concurrent_runs: Option<usize>,
    default_model: Option<String>,
    default_agent: Option<String>,
}

impl ServerConfig {
    /// Load configuration for the binary: explicit `--config <path>` (or
    /// `PLANNING_SERVER_CONFIG`) then environment overrides over defaults.
    pub fn load_from_process() -> Result<Self, String> {
        Self::load_with_explicit_path(cli_config_path())
    }

    pub fn load_with_explicit_path(path: Option<PathBuf>) -> Result<Self, String> {
        let mut config = Self::default();
        if let Some(path) = path {
            let body = fs::read_to_string(&path)
                .map_err(|error| format!("cannot read config {}: {error}", path.display()))?;
            let file: FileConfig =
                toml::from_str(&body).map_err(|error| format!("invalid config TOML: {error}"))?;
            config.apply_file(file);
            // Relative data directories resolve next to the config file.
            if config.data_dir.is_relative()
                && let Some(parent) = path.parent()
            {
                config.data_dir = parent.join(&config.data_dir);
            }
        }
        config.apply_env();
        config.normalize()?;
        Ok(config)
    }

    fn apply_file(&mut self, file: FileConfig) {
        if let Some(value) = file.listen_addr {
            self.listen_addr = value;
        }
        if let Some(value) = file.data_dir {
            self.data_dir = PathBuf::from(value);
        }
        if let Some(value) = file.auth_token_env {
            self.auth_token_env = value;
        }
        if let Some(value) = file.browser_enabled {
            self.browser_enabled = value;
        }
        if let Some(value) = file.opencode_path {
            self.opencode_path = value;
        }
        if let Some(value) = file.codex_path {
            self.codex_path = value;
        }
        if let Some(value) = file.max_concurrent_runs {
            self.max_concurrent_runs = value;
        }
        if file.default_model.is_some() {
            self.default_model = file.default_model;
        }
        if file.default_agent.is_some() {
            self.default_agent = file.default_agent;
        }
    }

    fn apply_env(&mut self) {
        if let Ok(value) = env::var("PLANNING_SERVER_LISTEN") {
            self.listen_addr = value;
        }
        if let Ok(value) = env::var("PLANNING_DATA_DIR") {
            self.data_dir = PathBuf::from(value);
        }
        if let Ok(value) = env::var("PLANNING_SERVER_TOKEN_ENV") {
            self.auth_token_env = value;
        }
        if let Ok(value) = env::var("PLANNING_OPENCODE_PATH") {
            self.opencode_path = value;
        }
        if let Ok(value) = env::var("PLANNING_CODEX_PATH") {
            self.codex_path = value;
        }
    }

    fn normalize(&mut self) -> Result<(), String> {
        // The central server never runs ego(lite); research uses model-native
        // search or the optional remote search gateway.
        self.browser_enabled = false;
        self.max_concurrent_runs = self
            .max_concurrent_runs
            .clamp(1, planning_core::scheduler::MAX_CONCURRENT_RUNS);
        if self.listen_addr.trim().is_empty() {
            return Err("listen_addr must not be empty".into());
        }
        if self.auth_token_env.trim().is_empty() {
            return Err("auth_token_env must not be empty".into());
        }
        if self.data_dir.as_os_str().is_empty() {
            return Err("data_dir must not be empty".into());
        }
        if self.data_dir.is_relative() {
            self.data_dir = env::current_dir()
                .map_err(|error| format!("cannot resolve working directory: {error}"))?
                .join(&self.data_dir);
        }
        Ok(())
    }

    /// Resolve the bearer token from the configured environment variable.
    pub fn auth_token(&self) -> Result<String, String> {
        if let Some(token) = self
            .auth_token_value
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
        {
            return Ok(token.to_string());
        }
        let token = env::var(&self.auth_token_env)
            .map_err(|_| format!("{} is not set", self.auth_token_env))?;
        if token.trim().is_empty() {
            return Err(format!("{} is empty", self.auth_token_env));
        }
        Ok(token)
    }

    pub fn listen_addr(&self) -> Result<std::net::SocketAddr, String> {
        self.listen_addr
            .parse()
            .map_err(|error| format!("invalid listen_addr {}: {error}", self.listen_addr))
    }

    pub fn workspaces_dir(&self) -> PathBuf {
        self.data_dir.join("workspaces")
    }

    pub fn attachments_dir(&self) -> PathBuf {
        self.data_dir.join("attachments")
    }

    pub fn report_git_dir(&self) -> PathBuf {
        self.data_dir.join("report-git")
    }

    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("workspace.sqlite3")
    }

    /// Server-managed project directory. Only paths produced by this function
    /// are eligible for cleanup when a project is deleted.
    pub fn project_directory(&self, project_id: u64) -> PathBuf {
        self.workspaces_dir().join(format!("project-{project_id}"))
    }

    pub fn is_server_managed_project_dir(&self, path: &Path, project_id: u64) -> bool {
        let expected = self.project_directory(project_id);
        let normalize = |value: &Path| value.canonicalize().unwrap_or_else(|_| value.to_path_buf());
        normalize(path) == normalize(&expected)
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == format!("project-{project_id}"))
    }
}

fn cli_config_path() -> Option<PathBuf> {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            return args.next().map(PathBuf::from);
        }
        if let Some(value) = arg.strip_prefix("--config=") {
            return Some(PathBuf::from(value));
        }
    }
    env::var_os("PLANNING_SERVER_CONFIG").map(PathBuf::from)
}

fn default_data_dir() -> PathBuf {
    env::var_os("PLANNING_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("planning-data"))
}

fn default_opencode_path() -> String {
    let mut paths: Vec<PathBuf> = env::var_os("PATH")
        .map(|value| {
            env::split_paths(&value)
                .map(|dir| dir.join("opencode"))
                .collect()
        })
        .unwrap_or_default();
    paths.extend([
        PathBuf::from("/opt/homebrew/bin/opencode"),
        PathBuf::from("/usr/local/bin/opencode"),
    ]);
    paths
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "opencode".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_config_forces_browser_off_and_resolves_relative_data_dir() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server.toml");
        std::fs::write(
            &path,
            r#"
listen_addr = "127.0.0.1:9911"
data_dir = "state"
auth_token_env = "PLANNING_TEST_CONFIG_TOKEN"
browser_enabled = true
opencode_path = "/usr/local/bin/opencode"
codex_path = "/usr/local/bin/codex"
max_concurrent_runs = 99
default_model = "fixture/model"
"#,
        )
        .unwrap();
        let config = ServerConfig::load_with_explicit_path(Some(path)).unwrap();
        assert_eq!(config.listen_addr, "127.0.0.1:9911");
        assert_eq!(config.data_dir, directory.path().join("state"));
        assert!(!config.browser_enabled);
        assert_eq!(
            config.max_concurrent_runs,
            planning_core::scheduler::MAX_CONCURRENT_RUNS
        );
        assert_eq!(config.default_model.as_deref(), Some("fixture/model"));
    }
}

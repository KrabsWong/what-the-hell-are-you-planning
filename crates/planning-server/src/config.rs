//! Server configuration loaded from an optional TOML file plus defaults.

use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:8787";
pub const DEFAULT_AUTH_TOKEN_ENV: &str = "PLANNING_SERVER_TOKEN";
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 3;
pub const DEFAULT_TELEGRAM_API_BASE_URL: &str = "https://api.telegram.org";
pub const DEFAULT_TELEGRAM_BOT_TOKEN_ENV: &str = "TELEGRAM_BOT_TOKEN";
pub const DEFAULT_TELEGRAM_WEBHOOK_SECRET_ENV: &str = "TELEGRAM_WEBHOOK_SECRET";
pub const DEFAULT_TELEGRAM_PROJECT_NAME: &str = "Telegram Research";
pub const DEFAULT_CLOUDFLARE_AUTH_TOKEN_ENV: &str = "CLOUDFLARE_SYNC_TOKEN";
pub const DEFAULT_CLOUDFLARE_DEVICE_ID: u32 = 1;
pub const DEFAULT_CLOUDFLARE_DEVICE_NAME: &str = "planning-server";

/// Durable storage target for Ordinary Research.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageBackend {
    /// Authoritative SQLite v4 database under `<data_dir>/workspace.sqlite3`.
    #[default]
    Sqlite,
    /// Cloudflare D1 + R2 through the remote-sync Worker. The server becomes a
    /// stateless/bounded-cache compute node.
    Cloudflare,
}

impl StorageBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Cloudflare => "cloudflare",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sqlite" => Ok(Self::Sqlite),
            "cloudflare" => Ok(Self::Cloudflare),
            other => Err(format!(
                "storage_backend must be \"sqlite\" or \"cloudflare\", not {other:?}"
            )),
        }
    }
}

/// Cloudflare D1 + R2 connection settings used when
/// `storage_backend = "cloudflare"`.
#[derive(Clone, Debug)]
pub struct CloudflareConfig {
    /// Base URL of the remote-sync Worker, for example `https://sync.example.com`.
    pub api_base_url: String,
    /// Environment variable holding the Worker bearer token.
    pub auth_token_env: String,
    /// Device bucket used for remote ID allocation.
    pub device_id: u32,
    pub device_name: String,
    /// Programmatic token override for tests and embedders.
    pub auth_token_value: Option<String>,
}

impl Default for CloudflareConfig {
    fn default() -> Self {
        Self {
            api_base_url: String::new(),
            auth_token_env: DEFAULT_CLOUDFLARE_AUTH_TOKEN_ENV.into(),
            device_id: DEFAULT_CLOUDFLARE_DEVICE_ID,
            device_name: DEFAULT_CLOUDFLARE_DEVICE_NAME.into(),
            auth_token_value: None,
        }
    }
}

impl CloudflareConfig {
    pub fn auth_token(&self) -> Result<String, String> {
        resolve_secret(self.auth_token_value.as_deref(), &self.auth_token_env)
    }

    pub fn validate(&self) -> Result<(), String> {
        let base = self.api_base_url.trim();
        if base.is_empty() {
            return Err("cloudflare.api_base_url must not be empty.".into());
        }
        reqwest::Url::parse(base)
            .map_err(|error| format!("Invalid cloudflare.api_base_url {base:?}: {error}"))?;
        if self.device_id == 0 {
            return Err("cloudflare.device_id must be greater than zero.".into());
        }
        if self.device_name.trim().is_empty() {
            return Err("cloudflare.device_name must not be empty.".into());
        }
        self.auth_token()?;
        Ok(())
    }
}

/// How the Telegram adapter receives updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TelegramMode {
    /// Long polling via `getUpdates`; requires no inbound port.
    #[default]
    Polling,
    /// Secret-verified `POST /v1/telegram/webhook`.
    Webhook,
}

impl TelegramMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Polling => "polling",
            Self::Webhook => "webhook",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "polling" => Ok(Self::Polling),
            "webhook" => Ok(Self::Webhook),
            other => Err(format!(
                "telegram.mode must be \"polling\" or \"webhook\", not {other:?}"
            )),
        }
    }
}

/// Telegram Bot integration. Disabled by default so existing deployments keep
/// running unchanged until an operator opts in.
#[derive(Clone, Debug)]
pub struct TelegramConfig {
    pub enabled: bool,
    pub mode: TelegramMode,
    pub bot_token_env: String,
    pub webhook_secret_env: String,
    /// Strict operator allowlist. Every incoming chat must match one entry.
    pub allowed_chat_ids: Vec<i64>,
    /// Project created on demand for chat-first research.
    pub default_project_name: String,
    /// Push milestones for desktop-initiated topics to every allowed chat.
    pub notify_all_topics: bool,
    /// Overridable for local mock servers and tests.
    pub api_base_url: String,
    /// Programmatic secret overrides used by tests and embedders.
    pub bot_token_value: Option<String>,
    pub webhook_secret_value: Option<String>,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TelegramMode::Polling,
            bot_token_env: DEFAULT_TELEGRAM_BOT_TOKEN_ENV.into(),
            webhook_secret_env: DEFAULT_TELEGRAM_WEBHOOK_SECRET_ENV.into(),
            allowed_chat_ids: vec![],
            default_project_name: DEFAULT_TELEGRAM_PROJECT_NAME.into(),
            notify_all_topics: false,
            api_base_url: DEFAULT_TELEGRAM_API_BASE_URL.into(),
            bot_token_value: None,
            webhook_secret_value: None,
        }
    }
}

impl TelegramConfig {
    pub fn bot_token(&self) -> Result<String, String> {
        resolve_secret(self.bot_token_value.as_deref(), &self.bot_token_env)
    }

    pub fn webhook_secret(&self) -> Result<String, String> {
        resolve_secret(
            self.webhook_secret_value.as_deref(),
            &self.webhook_secret_env,
        )
    }

    /// Reject configurations that would run an open or unusable bot.
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.allowed_chat_ids.is_empty() {
            return Err(
                "telegram.allowed_chat_ids must list at least one chat when telegram is enabled."
                    .into(),
            );
        }
        if self.default_project_name.trim().is_empty() {
            return Err("telegram.default_project_name must not be empty.".into());
        }
        if self.api_base_url.trim().is_empty() {
            return Err("telegram.api_base_url must not be empty.".into());
        }
        self.bot_token()?;
        if self.mode == TelegramMode::Webhook {
            self.webhook_secret()?;
        }
        Ok(())
    }
}

fn resolve_secret(value: Option<&str>, env_name: &str) -> Result<String, String> {
    if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
        return Ok(value.to_string());
    }
    let value = env::var(env_name).map_err(|_| format!("{env_name} is not set"))?;
    if value.trim().is_empty() {
        return Err(format!("{env_name} is empty"));
    }
    Ok(value)
}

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
    pub telegram: TelegramConfig,
    /// Durable Ordinary Research storage target.
    pub storage_backend: StorageBackend,
    /// Optional byte cap for the local attachment cache in `cloudflare` mode.
    /// `None` keeps every cached blob (matching authoritative SQLite semantics).
    pub attachment_cache_max_bytes: Option<u64>,
    pub cloudflare: CloudflareConfig,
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
            telegram: TelegramConfig::default(),
            storage_backend: StorageBackend::default(),
            attachment_cache_max_bytes: None,
            cloudflare: CloudflareConfig::default(),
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
    telegram: Option<FileTelegramConfig>,
    storage_backend: Option<StorageBackend>,
    attachment_cache_max_bytes: Option<u64>,
    cloudflare: Option<FileCloudflareConfig>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct FileCloudflareConfig {
    api_base_url: Option<String>,
    auth_token_env: Option<String>,
    device_id: Option<u32>,
    device_name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct FileTelegramConfig {
    enabled: Option<bool>,
    mode: Option<TelegramMode>,
    bot_token_env: Option<String>,
    webhook_secret_env: Option<String>,
    allowed_chat_ids: Option<Vec<i64>>,
    default_project_name: Option<String>,
    notify_all_topics: Option<bool>,
    api_base_url: Option<String>,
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
        config.apply_env()?;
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
        if let Some(value) = file.storage_backend {
            self.storage_backend = value;
        }
        if let Some(value) = file.attachment_cache_max_bytes {
            self.attachment_cache_max_bytes = Some(value);
        }
        if let Some(cloudflare) = file.cloudflare {
            if let Some(value) = cloudflare.api_base_url {
                self.cloudflare.api_base_url = value;
            }
            if let Some(value) = cloudflare.auth_token_env {
                self.cloudflare.auth_token_env = value;
            }
            if let Some(value) = cloudflare.device_id {
                self.cloudflare.device_id = value;
            }
            if let Some(value) = cloudflare.device_name {
                self.cloudflare.device_name = value;
            }
        }
        if let Some(telegram) = file.telegram {
            if let Some(value) = telegram.enabled {
                self.telegram.enabled = value;
            }
            if let Some(value) = telegram.mode {
                self.telegram.mode = value;
            }
            if let Some(value) = telegram.bot_token_env {
                self.telegram.bot_token_env = value;
            }
            if let Some(value) = telegram.webhook_secret_env {
                self.telegram.webhook_secret_env = value;
            }
            if let Some(value) = telegram.allowed_chat_ids {
                self.telegram.allowed_chat_ids = value;
            }
            if let Some(value) = telegram.default_project_name {
                self.telegram.default_project_name = value;
            }
            if let Some(value) = telegram.notify_all_topics {
                self.telegram.notify_all_topics = value;
            }
            if let Some(value) = telegram.api_base_url {
                self.telegram.api_base_url = value;
            }
        }
    }

    fn apply_env(&mut self) -> Result<(), String> {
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
        if let Ok(value) = env::var("PLANNING_TELEGRAM_ENABLED") {
            self.telegram.enabled = parse_bool("PLANNING_TELEGRAM_ENABLED", &value)?;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_MODE") {
            self.telegram.mode = TelegramMode::parse(&value)?;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_BOT_TOKEN_ENV") {
            self.telegram.bot_token_env = value;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_WEBHOOK_SECRET_ENV") {
            self.telegram.webhook_secret_env = value;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_ALLOWED_CHAT_IDS") {
            self.telegram.allowed_chat_ids = parse_chat_ids(&value)?;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_DEFAULT_PROJECT_NAME") {
            self.telegram.default_project_name = value;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_NOTIFY_ALL_TOPICS") {
            self.telegram.notify_all_topics =
                parse_bool("PLANNING_TELEGRAM_NOTIFY_ALL_TOPICS", &value)?;
        }
        if let Ok(value) = env::var("PLANNING_TELEGRAM_API_BASE_URL") {
            self.telegram.api_base_url = value;
        }
        if let Ok(value) = env::var("PLANNING_STORAGE_BACKEND") {
            self.storage_backend = StorageBackend::parse(&value)?;
        }
        if let Ok(value) = env::var("PLANNING_ATTACHMENT_CACHE_MAX_BYTES") {
            self.attachment_cache_max_bytes =
                Some(parse_u64("PLANNING_ATTACHMENT_CACHE_MAX_BYTES", &value)?);
        }
        if let Ok(value) = env::var("PLANNING_CLOUDFLARE_API_BASE_URL") {
            self.cloudflare.api_base_url = value;
        }
        if let Ok(value) = env::var("PLANNING_CLOUDFLARE_AUTH_TOKEN_ENV") {
            self.cloudflare.auth_token_env = value;
        }
        if let Ok(value) = env::var("PLANNING_CLOUDFLARE_DEVICE_ID") {
            self.cloudflare.device_id = parse_u32("PLANNING_CLOUDFLARE_DEVICE_ID", &value)?;
        }
        if let Ok(value) = env::var("PLANNING_CLOUDFLARE_DEVICE_NAME") {
            self.cloudflare.device_name = value;
        }
        Ok(())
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
        self.telegram.api_base_url = self.telegram.api_base_url.trim_end_matches('/').to_string();
        self.telegram.allowed_chat_ids.sort_unstable();
        self.telegram.allowed_chat_ids.dedup();
        self.telegram.validate()?;
        self.cloudflare.api_base_url =
            self.cloudflare.api_base_url.trim_end_matches('/').to_string();
        if self.storage_backend == StorageBackend::Cloudflare {
            self.cloudflare.validate()?;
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

    pub fn telegram_state_path(&self) -> PathBuf {
        self.data_dir.join("telegram-state.json")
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

fn parse_bool(name: &str, value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!("{name} must be true or false, not {other:?}")),
    }
}

fn parse_u64(name: &str, value: &str) -> Result<u64, String> {
    value
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{name} must be a non-negative integer, not {value:?}"))
}

fn parse_u32(name: &str, value: &str) -> Result<u32, String> {
    value
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("{name} must be a positive integer, not {value:?}"))
}

fn parse_chat_ids(value: &str) -> Result<Vec<i64>, String> {
    let mut ids = Vec::new();
    for item in value.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        ids.push(
            item.parse::<i64>()
                .map_err(|_| format!("invalid Telegram chat id {item:?}"))?,
        );
    }
    Ok(ids)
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
        assert!(!config.telegram.enabled);
    }

    #[test]
    fn toml_telegram_section_maps_every_field() {
        let file: FileConfig = toml::from_str(
            r#"
[telegram]
enabled = true
mode = "webhook"
bot_token_env = "CUSTOM_BOT_TOKEN"
webhook_secret_env = "CUSTOM_WEBHOOK_SECRET"
allowed_chat_ids = [42, -100123]
default_project_name = "Chat Research"
notify_all_topics = true
api_base_url = "http://127.0.0.1:9/"
"#,
        )
        .unwrap();
        let mut config = ServerConfig::default();
        config.telegram.bot_token_value = Some("fixture-token".into());
        config.telegram.webhook_secret_value = Some("fixture-secret".into());
        config.apply_file(file);
        assert!(config.telegram.enabled);
        assert_eq!(config.telegram.mode, TelegramMode::Webhook);
        assert_eq!(config.telegram.bot_token_env, "CUSTOM_BOT_TOKEN");
        assert_eq!(config.telegram.webhook_secret_env, "CUSTOM_WEBHOOK_SECRET");
        assert_eq!(config.telegram.allowed_chat_ids, vec![42, -100123]);
        assert_eq!(config.telegram.default_project_name, "Chat Research");
        assert!(config.telegram.notify_all_topics);
        assert_eq!(config.telegram.api_base_url, "http://127.0.0.1:9/");
        config.telegram.validate().unwrap();
    }

    #[test]
    fn telegram_validation_rejects_open_or_unusable_bots() {
        let mut config = TelegramConfig {
            enabled: true,
            ..TelegramConfig::default()
        };
        assert!(config.validate().unwrap_err().contains("allowed_chat_ids"));

        config.allowed_chat_ids = vec![42];
        config.bot_token_env = "PLANNING_TEST_MISSING_BOT_TOKEN".into();
        assert!(config.validate().unwrap_err().contains("BOT_TOKEN"));

        config.bot_token_value = Some("fixture-token".into());
        config.mode = TelegramMode::Webhook;
        config.webhook_secret_env = "PLANNING_TEST_MISSING_WEBHOOK_SECRET".into();
        assert!(config.validate().unwrap_err().contains("WEBHOOK_SECRET"));

        config.webhook_secret_value = Some("fixture-secret".into());
        config.validate().unwrap();

        let disabled = TelegramConfig::default();
        disabled.validate().unwrap();
    }

    #[test]
    fn toml_cloudflare_section_maps_backend_and_cache_cap() {
        let file: FileConfig = toml::from_str(
            r#"
storage_backend = "cloudflare"
attachment_cache_max_bytes = 2147483648
[cloudflare]
api_base_url = "https://sync.example.com/"
auth_token_env = "CUSTOM_SYNC_TOKEN"
device_id = 7
device_name = "lighthouse-server"
"#,
        )
        .unwrap();
        let mut config = ServerConfig::default();
        config.cloudflare.auth_token_value = Some("fixture-token".into());
        config.apply_file(file);
        assert_eq!(config.storage_backend, StorageBackend::Cloudflare);
        assert_eq!(
            config.attachment_cache_max_bytes,
            Some(2_147_483_648)
        );
        assert_eq!(config.cloudflare.api_base_url, "https://sync.example.com/");
        assert_eq!(config.cloudflare.auth_token_env, "CUSTOM_SYNC_TOKEN");
        assert_eq!(config.cloudflare.device_id, 7);
        assert_eq!(config.cloudflare.device_name, "lighthouse-server");
        config.cloudflare.api_base_url = "https://sync.example.com".into();
        config.cloudflare.validate().unwrap();
    }

    #[test]
    fn cloudflare_validation_requires_url_token_and_device() {
        let mut config = CloudflareConfig {
            auth_token_value: Some("fixture-token".into()),
            ..CloudflareConfig::default()
        };
        assert!(config.validate().unwrap_err().contains("api_base_url"));

        config.api_base_url = "not a url".into();
        assert!(config.validate().unwrap_err().contains("api_base_url"));

        config.api_base_url = "https://sync.example.com".into();
        config.auth_token_value = None;
        config.auth_token_env = "PLANNING_TEST_MISSING_SYNC_TOKEN".into();
        assert!(config.validate().unwrap_err().contains("SYNC_TOKEN"));

        config.auth_token_value = Some("fixture-token".into());
        config.device_id = 0;
        assert!(config.validate().unwrap_err().contains("device_id"));

        config.device_id = 1;
        config.device_name.clear();
        assert!(config.validate().unwrap_err().contains("device_name"));
    }

    #[test]
    fn storage_backend_and_numeric_parsers_are_strict() {
        assert_eq!(
            StorageBackend::parse("Cloudflare").unwrap(),
            StorageBackend::Cloudflare
        );
        assert_eq!(StorageBackend::parse("sqlite").unwrap(), StorageBackend::Sqlite);
        assert!(StorageBackend::parse("d1").is_err());
        assert_eq!(
            parse_u64("CACHE", "2048").unwrap(),
            2048
        );
        assert!(parse_u64("CACHE", "2GiB").is_err());
        assert_eq!(parse_u32("DEVICE", "12").unwrap(), 12);
        assert!(parse_u32("DEVICE", "0x1").is_err());
    }

    #[test]
    fn telegram_env_parsers_are_strict() {
        assert!(parse_bool("TEST", "YES").unwrap());
        assert!(!parse_bool("TEST", "0").unwrap());
        assert!(parse_bool("TEST", "sometimes").is_err());
        assert_eq!(
            parse_chat_ids("42, -100123 ,,7").unwrap(),
            vec![42, -100123, 7]
        );
        assert!(parse_chat_ids("not-a-number").is_err());
        assert_eq!(
            TelegramMode::parse("POLLING").unwrap(),
            TelegramMode::Polling
        );
        assert!(TelegramMode::parse("carrier-pigeon").is_err());
    }
}

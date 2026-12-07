//! Shared transport DTOs between `planning-server` and the macOS thin client.
//!
//! These types are deliberately transport-only: they do not open sockets and do
//! not depend on the UI toolkit. Authentication and HTTP routing live in the
//! server crate; event delivery is expressed by [`ServerEvent`].

use crate::persistence_journal::{EntityKey, EntityPayload, MetadataDelta};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Liveness probe returned by `GET /v1/health`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub server_rev: u64,
    pub browser_enabled: bool,
    pub active_runs: usize,
}

/// Capabilities the server can offer connected clients.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    pub browser_enabled: bool,
    pub opencode_available: bool,
    pub codex_available: bool,
    pub search_gateway_configured: bool,
    pub publishing_configured: bool,
    pub notifications_configured: bool,
    #[serde(default)]
    pub telegram_enabled: bool,
}

/// Response to `GET /v1/bootstrap`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub server_rev: u64,
    /// Table projection using the same shape as the SQLite v4 bootstrap.
    pub snapshot: Value,
    pub server_capabilities: ServerCapabilities,
}

/// Response to `GET /v1/runs/{id}/body`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunBodyResponse {
    pub run_id: u64,
    pub output: Option<String>,
}

/// One revision of authoritative state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StorePatched {
    pub server_rev: u64,
    pub upserts: Vec<EntityPayload>,
    pub deletions: Vec<EntityKey>,
    pub meta: Vec<MetadataDelta>,
}

/// Streaming tokens for the active run viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTextDelta {
    pub run_id: u64,
    pub task_id: u64,
    pub seq: u64,
    pub chunk: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunDiagnostic {
    pub run_id: u64,
    pub line: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentDiscovery {
    pub opencode: DiscoveryResult,
    pub codex: DiscoveryResult,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryResult {
    pub available: bool,
    pub version: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heartbeat {
    pub server_rev: u64,
    pub ts_ms: i64,
}

/// Event envelope streamed by `GET /v1/events`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// The client's `since_rev` is outside the retained ring; reload bootstrap.
    SnapshotRequired {
        server_rev: u64,
        reason: String,
    },
    StorePatched(StorePatched),
    RunTextDelta(RunTextDelta),
    RunDiagnostic(RunDiagnostic),
    AgentDiscoveryUpdated(AgentDiscovery),
    Heartbeat(Heartbeat),
}

/// Generic command envelope returned by mutating endpoints.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandResponse {
    pub server_rev: u64,
    pub result: Value,
}

/// Machine-readable error body returned with `401`, `409`, and `422`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
    pub code: String,
}

/// Settings accepted by `PUT /v1/settings`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsUpdate {
    #[serde(default)]
    pub research_config: Option<crate::research::ResearchConfig>,
    #[serde(default)]
    pub model_profiles: Option<Vec<crate::model_profiles::ModelProfile>>,
    #[serde(default)]
    pub active_model_profile: Option<Option<String>>,
    #[serde(default)]
    pub report_publishing: Option<crate::report_publish::PublishingConfig>,
    #[serde(default)]
    pub notification_config: Option<crate::notification::NotificationConfig>,
    #[serde(default)]
    pub max_concurrent_runs: Option<usize>,
}

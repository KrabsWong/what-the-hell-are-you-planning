//! Thin Research client for a central `planning-server`.
//!
//! The desktop never mutates ordinary Research locally in `storage_mode:
//! "server"`. Commands are sent over HTTPS with an `Idempotency-Key`, state
//! arrives over the WebSocket event stream, and device-local Automations keep
//! using `automations.sqlite3` through `planning_core::server_storage`.
//!
//! Automation modules must not depend on this file: it is Research transport
//! only.

use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{InteractiveElement, IntoElement, ParentElement, Styled, px};
use planning_core::{
    domain::Store,
    remote_config::RemoteConfig,
    server_protocol::{
        AgentDiscovery, BootstrapResponse, CommandResponse, ErrorResponse, ServerCapabilities,
        ServerEvent, SettingsUpdate,
    },
    server_storage::ServerLocalSession,
    sqlite_v4::SqliteV4,
};
use serde::de::DeserializeOwned;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
/// The first startup bootstrap must fail promptly so the desktop can show a
/// retry state instead of blocking on a cold or unreachable server.
const STARTUP_BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(15);
/// Keep the transient stream bounded; the durable result replaces it on finish.
const SERVER_RUN_TEXT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct ServerError {
    pub status: Option<u16>,
    pub code: String,
    pub message: String,
}

impl ServerError {
    pub fn is_conflict(&self) -> bool {
        matches!(self.status, Some(409 | 422))
    }

    fn offline(message: impl Into<String>) -> Self {
        Self {
            status: None,
            code: "offline".into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Content-addressed attachment transport for `planning-server`.
#[derive(Clone)]
struct ServerAttachmentTransport {
    client: ServerClient,
}

impl planning_core::remote_storage::AttachmentTransport for ServerAttachmentTransport {
    fn head(&self, sha256: &str) -> Result<bool, String> {
        self.client.attachment_head(sha256).map_err(|e| e.message)
    }

    fn get(&self, sha256: &str) -> Result<Vec<u8>, String> {
        self.client
            .attachment_get(sha256)
            .map_err(|error| error.message)
    }

    fn put(
        &self,
        sha256: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), String> {
        self.client
            .attachment_put(sha256, bytes, media_type, extension)
            .map_err(|error| error.message)
    }
}

#[derive(Clone)]
pub struct ServerClient {
    client: reqwest::blocking::Client,
    base: String,
    token: String,
}

impl ServerClient {
    pub fn new(config: &RemoteConfig) -> Result<Self, String> {
        let base = config.api_base_url.trim().trim_end_matches('/').to_owned();
        reqwest::Url::parse(&base).map_err(|error| format!("Invalid server URL: {error}"))?;
        let token = config.auth_token.trim().to_owned();
        if token.is_empty() {
            return Err("Central server mode requires auth_token.".into());
        }
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .gzip(true)
            .user_agent("what-the-hell-are-you-planning")
            .build()
            .map_err(|error| format!("Cannot build server HTTP client: {error}"))?;
        Ok(Self {
            client,
            base,
            token,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn request(
        &self,
        request: reqwest::blocking::RequestBuilder,
        idempotency: bool,
    ) -> Result<reqwest::blocking::Response, ServerError> {
        let request = request.bearer_auth(&self.token);
        let request = if idempotency {
            request.header("Idempotency-Key", next_idempotency_key())
        } else {
            request
        };
        let response = request.send().map_err(|error| {
            ServerError::offline(format!(
                "Cannot reach the central server. Check the connection and retry: {error}"
            ))
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let code = status.as_u16();
        let text = response.text().unwrap_or_default();
        Err(server_error_from_http(code, &text))
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ServerError> {
        self.get_json_with_timeout(path, REQUEST_TIMEOUT)
    }

    fn get_json_with_timeout<T: DeserializeOwned>(
        &self,
        path: &str,
        timeout: Duration,
    ) -> Result<T, ServerError> {
        let response = self.request(self.client.get(self.url(path)).timeout(timeout), false)?;
        response.json::<T>().map_err(|error| ServerError {
            status: None,
            code: "decode".into(),
            message: format!("Invalid server response for {path}: {error}"),
        })
    }

    fn send_json<T: DeserializeOwned>(
        &self,
        builder: reqwest::blocking::RequestBuilder,
        path: &str,
    ) -> Result<T, ServerError> {
        let response = self.request(builder, true)?;
        response.json::<T>().map_err(|error| ServerError {
            status: None,
            code: "decode".into(),
            message: format!("Invalid server response for {path}: {error}"),
        })
    }

    pub fn bootstrap(&self) -> Result<BootstrapResponse, ServerError> {
        self.get_json("/v1/bootstrap")
    }

    pub fn bootstrap_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<BootstrapResponse, ServerError> {
        self.get_json_with_timeout("/v1/bootstrap", timeout)
    }

    pub fn bootstrap_for_startup(&self) -> Result<BootstrapResponse, ServerError> {
        self.bootstrap_with_timeout(STARTUP_BOOTSTRAP_TIMEOUT)
    }

    pub fn run_body(&self, run_id: u64) -> Result<Option<String>, ServerError> {
        let value = self.get_json::<serde_json::Value>(&format!("/v1/runs/{run_id}/body"))?;
        Ok(value
            .get("output")
            .and_then(|value| value.as_str())
            .map(str::to_owned))
    }

    pub fn create_project(&self, name: &str) -> Result<CommandResponse, ServerError> {
        self.send_json(
            self.client
                .post(self.url("/v1/projects"))
                .json(&serde_json::json!({ "name": name })),
            "/v1/projects",
        )
    }

    pub fn patch_project(
        &self,
        id: u64,
        body: serde_json::Value,
    ) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/projects/{id}");
        self.send_json(self.client.patch(self.url(&path)).json(&body), &path)
    }

    pub fn delete_project(&self, id: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/projects/{id}");
        self.send_json(self.client.delete(self.url(&path)), &path)
    }

    pub fn create_topic(&self, project: u64, name: &str) -> Result<CommandResponse, ServerError> {
        self.send_json(
            self.client
                .post(self.url("/v1/topics"))
                .json(&serde_json::json!({ "project_id": project, "name": name })),
            "/v1/topics",
        )
    }

    pub fn patch_topic(
        &self,
        id: u64,
        body: serde_json::Value,
    ) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{id}");
        self.send_json(self.client.patch(self.url(&path)).json(&body), &path)
    }

    pub fn copy_topic(&self, id: u64, name: Option<&str>) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{id}/copy");
        self.send_json(
            self.client
                .post(self.url(&path))
                .json(&serde_json::json!({ "name": name })),
            &path,
        )
    }

    pub fn delete_topic(&self, id: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{id}");
        self.send_json(self.client.delete(self.url(&path)), &path)
    }

    pub fn understand(
        &self,
        topic: u64,
        input: Option<&str>,
    ) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{topic}/understand");
        let body = input
            .map(|input| serde_json::json!({ "input": input }))
            .unwrap_or_else(|| serde_json::json!({}));
        self.send_json(self.client.post(self.url(&path)).json(&body), &path)
    }

    pub fn refine(&self, topic: u64, feedback: &str) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{topic}/refine");
        self.send_json(
            self.client
                .post(self.url(&path))
                .json(&serde_json::json!({ "feedback": feedback })),
            &path,
        )
    }

    pub fn confirm_plan(&self, topic: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{topic}/confirm-plan");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn approve_goals(&self, topic: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{topic}/approve-goals");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn start_task(&self, task: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/tasks/{task}/start");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn cancel_task(&self, task: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/tasks/{task}/cancel");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn cancel_run(&self, run: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/runs/{run}/cancel");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn retry_task(&self, task: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/tasks/{task}/retry");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn regenerate_report(
        &self,
        task: u64,
        run_id: Option<u64>,
        style: Option<&str>,
    ) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/tasks/{task}/regenerate-report");
        self.send_json(
            self.client
                .post(self.url(&path))
                .json(&serde_json::json!({ "run_id": run_id, "style": style })),
            &path,
        )
    }

    pub fn add_task_materials(
        &self,
        task: u64,
        attachments: &[planning_core::attachments::Attachment],
    ) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/tasks/{task}/materials/add");
        self.send_json(
            self.client
                .post(self.url(&path))
                .json(&serde_json::json!({ "attachments": attachments })),
            &path,
        )
    }

    pub fn remove_task_material(
        &self,
        task: u64,
        index: usize,
    ) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/tasks/{task}/materials/remove");
        self.send_json(
            self.client
                .post(self.url(&path))
                .json(&serde_json::json!({ "index": index })),
            &path,
        )
    }

    fn goal_action(&self, goal: u64, action: &str) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/goals/{goal}/{action}");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn goal_start(&self, goal: u64) -> Result<CommandResponse, ServerError> {
        self.goal_action(goal, "start")
    }

    pub fn goal_pause(&self, goal: u64) -> Result<CommandResponse, ServerError> {
        self.goal_action(goal, "pause")
    }

    pub fn goal_stop(&self, goal: u64) -> Result<CommandResponse, ServerError> {
        self.goal_action(goal, "stop")
    }

    pub fn goal_archive(&self, goal: u64) -> Result<CommandResponse, ServerError> {
        self.goal_action(goal, "archive")
    }

    pub fn publish(&self, publication: &str) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/publications/{publication}/publish");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn publish_topic(&self, topic: u64) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/topics/{topic}/publish");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn retry_notification(&self, notification: &str) -> Result<CommandResponse, ServerError> {
        let path = format!("/v1/notifications/{notification}/retry");
        self.send_json(self.client.post(self.url(&path)), &path)
    }

    pub fn put_settings(&self, update: &SettingsUpdate) -> Result<CommandResponse, ServerError> {
        self.send_json(
            self.client.put(self.url("/v1/settings")).json(update),
            "/v1/settings",
        )
    }

    pub fn discover_agents(&self) -> Result<AgentDiscovery, ServerError> {
        let response = self.send_json::<CommandResponse>(
            self.client.post(self.url("/v1/agents/discover")),
            "/v1/agents/discover",
        )?;
        serde_json::from_value(response.result).map_err(|error| ServerError {
            status: None,
            code: "decode".into(),
            message: format!("Invalid discovery response: {error}"),
        })
    }

    fn attachment_head(&self, sha256: &str) -> Result<bool, ServerError> {
        let response = self.request(
            self.client
                .head(self.url(&format!("/v1/attachments/{sha256}")))
                .timeout(Duration::from_secs(20)),
            false,
        );
        match response {
            Ok(_) => Ok(true),
            Err(error) if error.status == Some(404) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn attachment_get(&self, sha256: &str) -> Result<Vec<u8>, ServerError> {
        let response = self.request(
            self.client
                .get(self.url(&format!("/v1/attachments/{sha256}")))
                .timeout(Duration::from_secs(180)),
            false,
        )?;
        response
            .bytes()
            .map(|bytes| bytes.to_vec())
            .map_err(|error| {
                ServerError::offline(format!("Cannot read server attachment: {error}"))
            })
    }

    pub fn attachment_put(
        &self,
        sha256: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), ServerError> {
        self.request(
            self.client
                .put(self.url(&format!("/v1/attachments/{sha256}")))
                .header("Content-Type", media_type)
                .header("X-Attachment-Ext", extension)
                .body(bytes.to_vec()),
            true,
        )
        .map(|_| ())
    }
}

impl planning_core::history_reader::RemoteBodySource for ServerClient {
    fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        self.run_body(run_id).map_err(|error| error.message)
    }
}

/// Decode an unsuccessful HTTP response into a `ServerError`.
///
/// The wire body is read by reference so the machine-readable `code` survives
/// after the human-readable `error` message has been extracted.
fn server_error_from_http(status: u16, text: &str) -> ServerError {
    let parsed = serde_json::from_str::<ErrorResponse>(text.trim()).ok();
    let parsed_message = parsed
        .as_ref()
        .map(|error| error.error.clone())
        .filter(|message| !message.trim().is_empty());
    let parsed_code = parsed
        .as_ref()
        .map(|error| error.code.clone())
        .unwrap_or_default();
    let message = match status {
        401 => "Central server authentication failed; check auth_token in remote-config.json."
            .to_owned(),
        409 | 422 => parsed_message.unwrap_or_else(|| "The server rejected this change.".into()),
        _ => parsed_message.unwrap_or_else(|| {
            if text.trim().is_empty() {
                format!("Central server request failed with HTTP {status}.")
            } else {
                format!(
                    "Central server request failed with HTTP {status}: {}",
                    text.trim()
                )
            }
        }),
    };
    ServerError {
        status: Some(status),
        code: parsed_code,
        message,
    }
}

fn topic_name(input: &str) -> String {
    let line = input
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Research");
    let mut name: String = line.chars().take(80).collect();
    if name.trim().is_empty() {
        name = "Research".into();
    }
    name
}

fn next_idempotency_key() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos:x}-{sequence}", std::process::id())
}

// ---------------------------------------------------------------------------
// Command worker
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum ServerFollowUp {
    None,
    ProjectCreated(u64),
    TopicCreated(u64),
    TopicCopied(u64),
    RunStarted { task: u64, run: u64, joined: bool },
    GoalStarted { goal: u64, joined: bool },
}

#[derive(Clone, Debug)]
pub enum ServerCommand {
    CreateProject {
        name: String,
    },
    PatchProject {
        id: u64,
        body: serde_json::Value,
    },
    DeleteProject {
        id: u64,
    },
    CreateTopic {
        project: u64,
        name: String,
    },
    PatchTopic {
        id: u64,
        body: serde_json::Value,
    },
    CopyTopic {
        id: u64,
        name: Option<String>,
    },
    DeleteTopic {
        id: u64,
    },
    Understand {
        topic: u64,
        input: Option<String>,
    },
    /// Create a topic when needed and enqueue its understanding run in one
    /// ordered server command.
    StartResearch {
        project: Option<u64>,
        topic: Option<u64>,
        input: String,
    },
    Refine {
        topic: u64,
        feedback: String,
    },
    ConfirmPlan {
        topic: u64,
    },
    ApproveGoals {
        topic: u64,
    },
    StartTask {
        task: u64,
    },
    CancelTask {
        task: u64,
    },
    /// Cancel a live run directly. Planning and understanding runs have no task
    /// row, so their task id cannot address the server run.
    CancelRun {
        run: u64,
    },
    RetryTask {
        task: u64,
    },
    RegenerateReport {
        task: u64,
        run_id: Option<u64>,
        style: Option<String>,
    },
    AddTaskMaterials {
        task: u64,
        attachments: Vec<planning_core::attachments::Attachment>,
        local_data_dir: PathBuf,
    },
    RemoveTaskMaterial {
        task: u64,
        index: usize,
    },
    GoalStart {
        goal: u64,
    },
    GoalPause {
        goal: u64,
    },
    GoalStop {
        goal: u64,
    },
    GoalArchive {
        goal: u64,
    },
    Publish {
        publication: String,
    },
    /// Publish a topic directly when the server has not created a
    /// `Publication` row for it yet.
    PublishTopic {
        topic: u64,
    },
    RetryNotification {
        notification: String,
    },
    PutSettings {
        update: SettingsUpdate,
    },
    DiscoverAgents,
}

#[derive(Clone, Debug)]
pub struct ServerCommandJob {
    pub label: String,
    pub command: ServerCommand,
}

#[derive(Debug)]
pub struct ServerCommandOutcome {
    pub label: String,
    pub follow_up: ServerFollowUp,
    pub result: Result<CommandResponse, ServerError>,
    pub discovery: Option<AgentDiscovery>,
}

fn command_follow_up_run(
    task: u64,
    result: &Result<CommandResponse, ServerError>,
) -> ServerFollowUp {
    match result {
        Ok(response) => ServerFollowUp::RunStarted {
            task,
            run: response
                .result
                .get("run_id")
                .and_then(|value| value.as_u64())
                .unwrap_or(0),
            joined: response
                .result
                .get("joined_existing")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Err(_) => ServerFollowUp::None,
    }
}

fn run_command(
    client: &ServerClient,
    command: ServerCommand,
) -> (
    Result<CommandResponse, ServerError>,
    ServerFollowUp,
    Option<AgentDiscovery>,
) {
    match command {
        ServerCommand::CreateProject { name } => {
            let result = client.create_project(&name);
            let id = result
                .as_ref()
                .ok()
                .and_then(|response| response.result.get("project_id"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            (result, ServerFollowUp::ProjectCreated(id), None)
        }
        ServerCommand::PatchProject { id, body } => {
            (client.patch_project(id, body), ServerFollowUp::None, None)
        }
        ServerCommand::DeleteProject { id } => {
            (client.delete_project(id), ServerFollowUp::None, None)
        }
        ServerCommand::CreateTopic { project, name } => {
            let result = client.create_topic(project, &name);
            let id = result
                .as_ref()
                .ok()
                .and_then(|response| response.result.get("topic_id"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            (result, ServerFollowUp::TopicCreated(id), None)
        }
        ServerCommand::PatchTopic { id, body } => {
            (client.patch_topic(id, body), ServerFollowUp::None, None)
        }
        ServerCommand::CopyTopic { id, name } => {
            let result = client.copy_topic(id, name.as_deref());
            let id = result
                .as_ref()
                .ok()
                .and_then(|response| response.result.get("topic_id"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            (result, ServerFollowUp::TopicCopied(id), None)
        }
        ServerCommand::DeleteTopic { id } => (client.delete_topic(id), ServerFollowUp::None, None),
        ServerCommand::Understand { topic, input } => (
            client.understand(topic, input.as_deref()),
            ServerFollowUp::None,
            None,
        ),
        ServerCommand::StartResearch {
            project,
            topic,
            input,
        } => {
            let topic = match topic {
                Some(topic) => Some(topic),
                None => {
                    let Some(project) = project else {
                        return (
                            Err(ServerError {
                                status: Some(422),
                                code: "missing_project".into(),
                                message: "Choose a project before starting research.".into(),
                            }),
                            ServerFollowUp::None,
                            None,
                        );
                    };
                    let name = topic_name(&input);
                    match client.create_topic(project, &name) {
                        Ok(response) => response
                            .result
                            .get("topic_id")
                            .and_then(|value| value.as_u64()),
                        Err(error) => return (Err(error), ServerFollowUp::None, None),
                    }
                }
            };
            let Some(topic) = topic else {
                return (
                    Err(ServerError {
                        status: None,
                        code: "decode".into(),
                        message: "The server did not return a topic id.".into(),
                    }),
                    ServerFollowUp::None,
                    None,
                );
            };
            (
                client.understand(topic, Some(&input)),
                ServerFollowUp::TopicCreated(topic),
                None,
            )
        }
        ServerCommand::Refine { topic, feedback } => {
            (client.refine(topic, &feedback), ServerFollowUp::None, None)
        }
        ServerCommand::ConfirmPlan { topic } => {
            (client.confirm_plan(topic), ServerFollowUp::None, None)
        }
        ServerCommand::ApproveGoals { topic } => {
            (client.approve_goals(topic), ServerFollowUp::None, None)
        }
        ServerCommand::StartTask { task } => {
            let result = client.start_task(task);
            let follow_up = command_follow_up_run(task, &result);
            (result, follow_up, None)
        }
        ServerCommand::CancelTask { task } => {
            (client.cancel_task(task), ServerFollowUp::None, None)
        }
        ServerCommand::CancelRun { run } => (client.cancel_run(run), ServerFollowUp::None, None),
        ServerCommand::RetryTask { task } => {
            let result = client.retry_task(task);
            let follow_up = command_follow_up_run(task, &result);
            (result, follow_up, None)
        }
        ServerCommand::RegenerateReport {
            task,
            run_id,
            style,
        } => (
            client.regenerate_report(task, run_id, style.as_deref()),
            ServerFollowUp::None,
            None,
        ),
        ServerCommand::AddTaskMaterials {
            task,
            attachments,
            local_data_dir,
        } => {
            let result = (|| -> Result<CommandResponse, ServerError> {
                for attachment in &attachments {
                    if attachment.content_sha256.len() == 64 {
                        let exists = client.attachment_head(&attachment.content_sha256)?;
                        if !exists {
                            let local_path = local_data_dir.join(&attachment.relative_path);
                            let bytes = std::fs::read(&local_path).map_err(|error| {
                                ServerError::offline(format!(
                                    "Cannot read attachment {}: {error}",
                                    local_path.display()
                                ))
                            })?;
                            let ext = std::path::Path::new(&attachment.relative_path)
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("bin");
                            client.attachment_put(
                                &attachment.content_sha256,
                                &bytes,
                                &attachment.media_type,
                                ext,
                            )?;
                        }
                    }
                }
                client.add_task_materials(task, &attachments)
            })();
            (result, ServerFollowUp::None, None)
        }
        ServerCommand::RemoveTaskMaterial { task, index } => (
            client.remove_task_material(task, index),
            ServerFollowUp::None,
            None,
        ),
        ServerCommand::GoalStart { goal } => {
            let result = client.goal_start(goal);
            let follow_up = match &result {
                Ok(response) => ServerFollowUp::GoalStarted {
                    goal,
                    joined: response
                        .result
                        .get("joined_existing")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                },
                Err(_) => ServerFollowUp::None,
            };
            (result, follow_up, None)
        }
        ServerCommand::GoalPause { goal } => (client.goal_pause(goal), ServerFollowUp::None, None),
        ServerCommand::GoalStop { goal } => (client.goal_stop(goal), ServerFollowUp::None, None),
        ServerCommand::GoalArchive { goal } => {
            (client.goal_archive(goal), ServerFollowUp::None, None)
        }
        ServerCommand::Publish { publication } => {
            (client.publish(&publication), ServerFollowUp::None, None)
        }
        ServerCommand::PublishTopic { topic } => {
            (client.publish_topic(topic), ServerFollowUp::None, None)
        }
        ServerCommand::RetryNotification { notification } => (
            client.retry_notification(&notification),
            ServerFollowUp::None,
            None,
        ),
        ServerCommand::PutSettings { update } => {
            (client.put_settings(&update), ServerFollowUp::None, None)
        }
        ServerCommand::DiscoverAgents => match client.discover_agents() {
            Ok(discovery) => (
                Ok(CommandResponse {
                    server_rev: 0,
                    result: serde_json::Value::Null,
                }),
                ServerFollowUp::None,
                Some(discovery),
            ),
            Err(error) => (Err(error), ServerFollowUp::None, None),
        },
    }
}

// ---------------------------------------------------------------------------
// WebSocket event stream
// ---------------------------------------------------------------------------

/// Authoritative owner of Ordinary Research for the current window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResearchBackend {
    Local,
    RemoteD1,
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerConnectionStatus {
    Connected,
    Reconnecting { delay_secs: u64 },
    Offline,
}

impl Default for ServerConnectionStatus {
    fn default() -> Self {
        Self::Offline
    }
}

#[derive(Clone, Debug)]
pub enum ServerStreamEvent {
    Connected {
        server_rev: u64,
    },
    Reconnecting {
        attempt: u32,
        delay_secs: u64,
        reason: String,
    },
    Event(ServerEvent),
}

pub struct ServerEventStream {
    stop: Arc<AtomicBool>,
    events: Receiver<ServerStreamEvent>,
}

impl ServerEventStream {
    pub fn start(client: ServerClient, rev: Arc<AtomicU64>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (sender, events) = mpsc::channel();
        std::thread::Builder::new()
            .name("server-events".into())
            .spawn(move || event_loop(client, rev, thread_stop, sender))
            .map_err(|error| format!("Cannot start the server event stream: {error}"))?;
        Ok(Self { stop, events })
    }

    pub fn try_recv(&self) -> Option<ServerStreamEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for ServerEventStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn event_loop(
    client: ServerClient,
    rev: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    sender: mpsc::Sender<ServerStreamEvent>,
) {
    use tungstenite::{Message, client::IntoClientRequest};

    let mut attempt = 0u32;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let ws_base = if let Some(rest) = client.base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = client.base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            if !sleep_backoff_countdown(
                &stop,
                30,
                &sender,
                attempt,
                "Central server URL must use https:// or http://.",
            ) {
                return;
            }
            continue;
        };
        let url = format!(
            "{ws_base}/v1/events?since_rev={}",
            rev.load(Ordering::Relaxed)
        );
        let connect = (|| -> Result<_, String> {
            let mut request = url
                .into_client_request()
                .map_err(|error| format!("Invalid event stream URL: {error}"))?;
            let header = format!("Bearer {}", client.token);
            request.headers_mut().insert(
                "Authorization",
                header
                    .parse()
                    .map_err(|error| format!("Invalid bearer header: {error}"))?,
            );
            tungstenite::connect(request).map_err(|error| error.to_string())
        })();
        let disconnect_reason = match connect {
            Ok((mut socket, _response)) => {
                attempt = 0;
                let _ = sender.send(ServerStreamEvent::Connected {
                    server_rev: rev.load(Ordering::Relaxed),
                });
                loop {
                    if stop.load(Ordering::Relaxed) {
                        let _ = socket.close(None);
                        return;
                    }
                    match socket.read() {
                        Ok(Message::Text(text)) => match serde_json::from_str::<ServerEvent>(&text)
                        {
                            Ok(ServerEvent::StorePatched(patch)) => {
                                rev.fetch_max(patch.server_rev, Ordering::Relaxed);
                                let _ = sender.send(ServerStreamEvent::Event(
                                    ServerEvent::StorePatched(patch),
                                ));
                            }
                            Ok(event) => {
                                if let ServerEvent::SnapshotRequired { server_rev, .. } = &event {
                                    rev.fetch_max(*server_rev, Ordering::Relaxed);
                                }
                                let _ = sender.send(ServerStreamEvent::Event(event));
                            }
                            Err(error) => {
                                break format!("Invalid server event: {error}");
                            }
                        },
                        Ok(Message::Close(_)) => break "Server closed event stream".to_owned(),
                        Ok(_) => {}
                        Err(error) => {
                            break error.to_string();
                        }
                    }
                }
            }
            Err(reason) => reason,
        };
        let delay = backoff_secs(attempt);
        if !sleep_backoff_countdown(&stop, delay, &sender, attempt, &disconnect_reason) {
            return;
        }
        attempt = attempt.saturating_add(1);
    }
}

fn backoff_secs(attempt: u32) -> u64 {
    1u64.checked_shl(attempt.min(5)).unwrap_or(30).min(30)
}

/// Sleeps for `seconds` while emitting per-second countdown updates so the UI
/// shows a live `retrying in Ns` indicator instead of a static delay.
fn sleep_backoff_countdown(
    stop: &AtomicBool,
    seconds: u64,
    sender: &mpsc::Sender<ServerStreamEvent>,
    attempt: u32,
    reason: &str,
) -> bool {
    sleep_backoff_countdown_with_step(
        stop,
        seconds,
        sender,
        attempt,
        reason,
        Duration::from_secs(1),
    )
}

fn sleep_backoff_countdown_with_step(
    stop: &AtomicBool,
    seconds: u64,
    sender: &mpsc::Sender<ServerStreamEvent>,
    attempt: u32,
    reason: &str,
    step: Duration,
) -> bool {
    for remaining in (1..=seconds).rev() {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let _ = sender.send(ServerStreamEvent::Reconnecting {
            attempt,
            delay_secs: remaining,
            reason: reason.to_owned(),
        });
        std::thread::sleep(step);
    }
    !stop.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

pub struct ServerSession {
    pub client: ServerClient,
    pub config: RemoteConfig,
    pub data_dir: PathBuf,
    pub workspace: u64,
    pub rev: Arc<AtomicU64>,
    pub local_automations_db: PathBuf,
    pub local_automations_incarnation: u64,
    pub local_session: ServerLocalSession,
    pub capabilities: ServerCapabilities,
    commands: SyncSender<ServerCommandJob>,
    outcomes: Receiver<ServerCommandOutcome>,
    discovery: Arc<Mutex<Option<AgentDiscovery>>>,
}

impl ServerSession {
    pub fn open(config: RemoteConfig) -> Result<(Self, Store), String> {
        Self::open_with_bootstrap_timeout(config, STARTUP_BOOTSTRAP_TIMEOUT)
    }

    pub fn open_with_bootstrap_timeout(
        config: RemoteConfig,
        bootstrap_timeout: Duration,
    ) -> Result<(Self, Store), String> {
        config.validate()?;
        let client = ServerClient::new(&config)?;
        let bootstrap = client
            .bootstrap_with_timeout(bootstrap_timeout)
            .map_err(|error| format!("Cannot load the central workspace: {error}"))?;
        let data_dir = config.data_dir();
        std::fs::create_dir_all(data_dir.join("cache"))
            .map_err(|error| format!("Cannot create server workspace cache: {error}"))?;
        let mut server_store =
            planning_core::sqlite_v4::store_from_bootstrap_json(&bootstrap.snapshot)?;
        server_store.strip_automation_data();
        planning_core::persistence_live::normalize_loaded(&mut server_store)?;
        let server_store = server_store.into_durably_saved();

        let local_db_path = data_dir.join("automations.sqlite3");
        let (local_db, local_incarnation) =
            SqliteV4::open_or_create_local_automations(&local_db_path, &data_dir)?;
        let local_store = local_db.load_store_lazy()?;
        drop(local_db);
        let mut store = Store::merge_local_automations(server_store, &local_store)?;
        planning_core::persistence_live::normalize_loaded(&mut store)?;
        let mut store = store.into_durably_saved();
        let device_id = config.device_id.max(1);
        store.set_remote_device_id(device_id, config.id_epoch_ms);
        store.set_appearance(local_store.appearance());
        store.set_liquid_glass(local_store.liquid_glass());
        store.set_interface_language(local_store.interface_language());
        store.set_last_active_project(local_store.last_active_project());
        if !local_store.opencode_path().is_empty() {
            store.set_opencode_path(local_store.opencode_path().clone());
        }
        let workspace = synthetic_workspace();
        let cache_dir = data_dir.join("cache/attachments");
        planning_core::remote_storage::configure_attachment_transport(
            Arc::new(ServerAttachmentTransport {
                client: client.clone(),
            }),
            cache_dir,
        )?;
        let local_session = ServerLocalSession {
            data_dir: data_dir.clone(),
            workspace,
            local_automations_db: local_db_path.clone(),
            local_automations_incarnation: local_incarnation,
            local_store: local_store.clone(),
        };
        let rev = Arc::new(AtomicU64::new(bootstrap.server_rev));
        let discovery = Arc::new(Mutex::new(None));
        let (commands, jobs) = mpsc::sync_channel::<ServerCommandJob>(32);
        let (outcomes_tx, outcomes) = mpsc::channel();
        {
            let client = client.clone();
            let discovery = discovery.clone();
            std::thread::Builder::new()
                .name("server-commands".into())
                .spawn(move || {
                    while let Ok(job) = jobs.recv() {
                        let (result, follow_up, discovered) = run_command(&client, job.command);
                        if let Some(discovered) = &discovered
                            && let Ok(mut slot) = discovery.lock()
                        {
                            *slot = Some(discovered.clone());
                        }
                        let _ = outcomes_tx.send(ServerCommandOutcome {
                            label: job.label,
                            follow_up,
                            result,
                            discovery: discovered,
                        });
                    }
                })
                .map_err(|error| format!("Cannot start the server command worker: {error}"))?;
        }
        Ok((
            Self {
                client,
                config,
                data_dir,
                workspace,
                rev,
                local_automations_db: local_db_path,
                local_automations_incarnation: local_incarnation,
                local_session,
                capabilities: bootstrap.server_capabilities,
                commands,
                outcomes,
                discovery,
            },
            store,
        ))
    }

    pub fn submit(&self, label: impl Into<String>, command: ServerCommand) -> Result<(), String> {
        self.commands
            .try_send(ServerCommandJob {
                label: label.into(),
                command,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    "The server command queue is busy; retry shortly.".to_string()
                }
                mpsc::TrySendError::Disconnected(_) => {
                    "The server command worker is unavailable.".to_string()
                }
            })
    }

    pub fn try_outcome(&self) -> Option<ServerCommandOutcome> {
        self.outcomes.try_recv().ok()
    }

    pub fn discovery(&self) -> Option<AgentDiscovery> {
        self.discovery.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn set_rev(&self, rev: u64) {
        self.rev.fetch_max(rev, Ordering::Relaxed);
    }

    pub fn fetch_server_store(&self) -> Result<(u64, Store, ServerCapabilities), String> {
        fetch_server_store(
            &self.client,
            &self.data_dir,
            self.rev.load(Ordering::Relaxed),
        )
    }

    pub fn latest_automation_store(&self) -> Result<Store, String> {
        let database = SqliteV4::open(
            &self.local_automations_db,
            &self.data_dir,
            self.local_automations_incarnation,
        )?;
        database.load_store_lazy()
    }
}

pub fn fetch_server_store(
    client: &ServerClient,
    data_dir: &std::path::Path,
    revision: u64,
) -> Result<(u64, Store, ServerCapabilities), String> {
    let bootstrap = client
        .bootstrap()
        .map_err(|error| format!("Cannot refresh the central workspace: {error}"))?;
    let temporary = data_dir.join(format!(
        "cache/server-refresh-{}-{revision}.sqlite3",
        std::process::id()
    ));
    let _ = data_dir;
    let mut store = planning_core::sqlite_v4::store_from_bootstrap_json(&bootstrap.snapshot)?;
    store.strip_automation_data();
    planning_core::persistence_live::normalize_loaded(&mut store)?;
    Ok((
        bootstrap.server_rev,
        store.into_durably_saved(),
        bootstrap.server_capabilities,
    ))
}

pub fn apply_server_patch(store: &mut Store, patch: &planning_core::server_protocol::StorePatched) {
    use planning_core::persistence_journal::EntityChange;
    for payload in &patch.upserts {
        store.apply_entity_change(&EntityChange::Upsert(payload.clone()));
    }
    for key in &patch.deletions {
        store.apply_entity_change(&EntityChange::Delete(*key));
    }
    for delta in &patch.meta {
        store.apply_loaded_metadata(delta.clone());
    }
}

/// Drop leading bytes until the transient stream fits, keeping UTF-8 valid.
fn trim_to_char_boundary(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let mut cut = text.len() - limit;
    while cut < text.len() && !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
}

fn synthetic_workspace() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos() as u64)
        .unwrap_or(1);
    (nanos ^ (u64::from(std::process::id()) << 32) ^ 0xA5A5_5A5A_1234_5678) & (i64::MAX as u64)
}

/// Preserve machine-local preferences when replacing the Research view with a
/// fresh server snapshot. Loaded metadata must not mark the local store dirty;
/// only real user edits enter the local write queue.
pub fn preserve_machine_preferences(store: &mut Store, previous: &Store) {
    use planning_core::persistence_journal::MetadataDelta;
    store.apply_loaded_metadata(MetadataDelta::Appearance(previous.appearance()));
    store.apply_loaded_metadata(MetadataDelta::LiquidGlass(previous.liquid_glass()));
    store.apply_loaded_metadata(MetadataDelta::InterfaceLanguage(
        previous.interface_language(),
    ));
    store.apply_loaded_metadata(MetadataDelta::LastActiveProject(
        previous.last_active_project(),
    ));
    if !previous.opencode_path().is_empty() {
        store.apply_loaded_metadata(MetadataDelta::OpenCodePath(
            previous.opencode_path().clone(),
        ));
    }
}

/// Merge a fresh server Research snapshot with the device-local Automations
/// half while preserving unsaved local Automation edits.
///
/// `Store::merge_local_automations` consumes a durably-saved copy and therefore
/// clears tracking. Any pending Automation changes that were still queued in the
/// live store are replayed onto the merged copy so an incoming server patch can
/// never silently drop them from the next local save.
pub(crate) fn merge_server_research_store(
    server_store: Store,
    previous: &Store,
) -> Result<Store, String> {
    let local = previous.extract_automation_store();
    let mut merged = Store::merge_local_automations(server_store, &local)?;
    replay_local_automation_tracking(&mut merged, previous, &local);
    Ok(merged)
}

fn replay_local_automation_tracking(merged: &mut Store, previous: &Store, local: &Store) {
    use planning_core::persistence_journal::{
        EntityChange, EntityKey, EntityPayload, MetadataDelta,
    };
    let is_local_publication = |id: &str| {
        local
            .publications()
            .iter()
            .any(|publication| publication.id == id)
    };
    let is_local_topic = |id: u64| local.topic(id).is_some();
    let is_local_request = |id: u64| {
        local
            .research_requests()
            .iter()
            .any(|request| request.id == id)
    };
    let is_local_task = |id: u64| local.task(id).is_some();
    let is_local_run = |id: u64| local.runs().iter().any(|run| run.id == id);
    let is_local_key = |key: &EntityKey| match key {
        EntityKey::Project(id) => local
            .project(*id)
            .is_some_and(|project| project.kind == planning_core::domain::ProjectKind::Automation),
        EntityKey::Topic(id) => is_local_topic(*id),
        EntityKey::ResearchRequest(id) => is_local_request(*id),
        EntityKey::Task(id) => is_local_task(*id),
        EntityKey::Run(id) => is_local_run(*id),
        EntityKey::Automation(_) | EntityKey::Occurrence(_) => true,
        EntityKey::Policy(_) => false,
    };
    if let Ok(changes) = previous.pending_entity_changes() {
        for change in changes {
            let keep = match &change {
                EntityChange::Delete(key) => is_local_key(key),
                EntityChange::Upsert(EntityPayload::Project(project)) => {
                    project.kind == planning_core::domain::ProjectKind::Automation
                }
                EntityChange::Upsert(EntityPayload::Topic(topic)) => is_local_topic(topic.id),
                EntityChange::Upsert(EntityPayload::ResearchRequest(request))
                | EntityChange::EnsureResearchRequest(request) => is_local_request(request.id),
                EntityChange::Upsert(EntityPayload::Task(task)) => is_local_task(task.id),
                EntityChange::Upsert(EntityPayload::Run(run)) => is_local_run(run.id),
                EntityChange::Upsert(EntityPayload::Automation(_))
                | EntityChange::Upsert(EntityPayload::Occurrence(_)) => true,
                EntityChange::Upsert(EntityPayload::Policy(_)) => false,
                EntityChange::PlanRequestMapping { request_id, .. } => {
                    is_local_request(*request_id)
                }
            };
            if keep {
                merged.apply_entity_change(&change);
            }
        }
    }
    for delta in previous.pending_metadata_deltas() {
        match delta {
            MetadataDelta::NextId(_)
            | MetadataDelta::RunIdFloor(_)
            | MetadataDelta::AutomationSchemaVersion(_)
            | MetadataDelta::MaxConcurrentAutomations(_)
            | MetadataDelta::OpenCodePath(_)
            | MetadataDelta::Appearance(_)
            | MetadataDelta::LiquidGlass(_)
            | MetadataDelta::InterfaceLanguage(_)
            | MetadataDelta::LastActiveProject(_)
            | MetadataDelta::RecoverySnapshot(_) => {
                merged.apply_live_metadata_delta(delta);
            }
            MetadataDelta::Publications(publications) => {
                let local_publications: Vec<_> = publications
                    .into_iter()
                    .filter(|publication| is_local_publication(&publication.id))
                    .collect();
                if !local_publications.is_empty() {
                    // Replace only the local entries; the merged copy still owns
                    // the fresh server Research publications.
                    let mut combined = merged.publications().to_vec();
                    for publication in local_publications {
                        match combined
                            .iter_mut()
                            .find(|existing| existing.id == publication.id)
                        {
                            Some(existing) => *existing = publication,
                            None => combined.push(publication),
                        }
                    }
                    merged.apply_live_metadata_delta(MetadataDelta::Publications(combined));
                }
            }
            MetadataDelta::NotificationJobs(jobs) => {
                let local_jobs: Vec<_> = jobs
                    .into_iter()
                    .filter(|job| job.occurrence.is_some() || is_local_topic(job.topic))
                    .collect();
                if !local_jobs.is_empty() {
                    let mut combined = merged.notification_jobs().to_vec();
                    for job in local_jobs {
                        match combined.iter_mut().find(|existing| existing.id == job.id) {
                            Some(existing) => *existing = job,
                            None => combined.push(job),
                        }
                    }
                    merged.apply_live_metadata_delta(MetadataDelta::NotificationJobs(combined));
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// TaskApp integration (Research only)
// ---------------------------------------------------------------------------

impl crate::app::TaskApp {
    pub(crate) fn research_backend(&self) -> ResearchBackend {
        if self.server_attach.is_some() || self.server_mode {
            ResearchBackend::Server
        } else if self.remote_attach.is_some() {
            ResearchBackend::RemoteD1
        } else {
            ResearchBackend::Local
        }
    }

    /// True when ordinary Research is owned by a central server. Automations
    /// remain local and must not be routed through this client.
    pub(crate) fn server_research_mode(&self) -> bool {
        matches!(self.research_backend(), ResearchBackend::Server)
    }

    /// True while the app is configured for server mode (even before the first
    /// bootstrap succeeds). Used by startup/settings UI.
    pub(crate) fn server_configured(&self) -> bool {
        self.server_attach.is_some() || self.server_mode
    }

    pub(crate) fn server_connection_ready(&self) -> bool {
        !self.server_research_mode() || self.server_status == ServerConnectionStatus::Connected
    }

    pub(crate) fn server_guard_research(&self) -> Result<(), String> {
        if self.server_research_mode() && self.server_status != ServerConnectionStatus::Connected {
            return Err(
                "Reconnecting to the central server. Research changes are paused; local Automations stay available."
                    .into(),
            );
        }
        Ok(())
    }

    pub(crate) fn submit_server_command(
        &mut self,
        label: impl Into<String>,
        command: ServerCommand,
        cx: &mut gpui_kit::Context<Self>,
    ) -> Result<(), String> {
        self.server_guard_research()?;
        let Some(session) = self.server_attach.as_ref() else {
            return Err("Central server mode is not active.".into());
        };
        match session.submit(label, command) {
            Ok(()) => {
                self.error.clear();
                self.toast = "Sending the change to the central server…".into();
                cx.notify();
                Ok(())
            }
            Err(error) => {
                self.error = error.clone();
                cx.notify();
                Err(error)
            }
        }
    }

    pub(crate) fn submit_server_settings(
        &mut self,
        update: SettingsUpdate,
        cx: &mut gpui_kit::Context<Self>,
    ) -> Result<(), String> {
        self.submit_server_command(
            "Settings saved on the central server",
            ServerCommand::PutSettings { update },
            cx,
        )
    }

    pub(crate) fn discover_server_agents(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if let Err(error) = self.submit_server_command(
            "Discovering server agents and models…",
            ServerCommand::DiscoverAgents,
            cx,
        ) {
            self.error = error;
            cx.notify();
        }
    }

    pub(crate) fn attach_loaded_server(
        &mut self,
        storage: crate::persistence::Storage,
        lock: std::fs::File,
        store: Option<Store>,
        session: ServerSession,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        self.reset_live_state();
        self._storage_lock = Some(lock);
        self.hydrate_loaded_store(store, true, window, cx);
        self.live_required = true;
        self.live_attach = None;
        self.live_recovery_path = None;
        self.remote_attach = None;
        self.server_mode = true;
        self.server_status = ServerConnectionStatus::Reconnecting { delay_secs: 1 };
        self.server_status_reason = Some("Opening the live Research event stream.".into());
        self.server_applied_rev = session.rev.load(std::sync::atomic::Ordering::Relaxed);
        self.server_snapshot_pending = false;
        self.server_snapshot_inflight = false;
        self.server_snapshot_backoff_secs = 0;
        self.server_snapshot_retry_at = None;
        let intent_path = session.data_dir.join("dispatch-intents.json");
        match self.attach_dispatch_admission_server(&session, intent_path) {
            Ok(()) => {
                self.live_save_enabled = true;
                self.live_workspace = Some(session.workspace);
                self.start_history_reader_server(&session);
                self.storage_error.clear();
                self.start_pump(cx);
            }
            Err(error) => {
                self.live_save_enabled = false;
                self.storage_error = format!(
                    "Local Automations persistence could not start. Research remains read-only until the worker reattaches: {error}"
                );
                self.toast = "Automations are not being saved".into();
            }
        }
        let client = session.client.clone();
        let rev = session.rev.clone();
        match ServerEventStream::start(client, rev) {
            Ok(stream) => {
                self.server_stream = Some(stream);
                self.start_server_event_pump(cx);
            }
            Err(error) => {
                self.server_status = ServerConnectionStatus::Offline;
                self.server_status_reason = Some(error.clone());
                self.storage_error = error;
            }
        }
        self.server_attach = Some(session);
        self.storage = Some(storage);
        // The bootstrap is an authoritative server snapshot, not unsaved local
        // work. Only later Automation edits may enter the local write queue.
        self.last_saved = self.store.clone();
        let stop_ready = self.prepare_stop_recovery(cx);
        if stop_ready {
            self.recover_automations(cx);
        } else {
            self.cancel_automation_timer();
        }
    }

    fn start_server_event_pump(&mut self, cx: &mut gpui_kit::Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        this.poll_server_events(cx);
                        this.server_stream.is_some()
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn poll_server_events(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(stream) = self.server_stream.as_ref() else {
            return;
        };
        let mut events = Vec::new();
        while let Some(event) = stream.try_recv() {
            events.push(event);
        }
        let had_events = !events.is_empty();
        let mut snapshot_required = false;
        for event in events {
            match event {
                ServerStreamEvent::Connected { .. } => {
                    self.server_status = ServerConnectionStatus::Connected;
                    self.server_status_reason = None;
                    self.error.clear();
                }
                ServerStreamEvent::Reconnecting {
                    delay_secs, reason, ..
                } => {
                    self.server_status = ServerConnectionStatus::Reconnecting { delay_secs };
                    self.server_status_reason = Some(reason);
                }
                ServerStreamEvent::Event(ServerEvent::StorePatched(patch)) => {
                    self.apply_server_patch(patch, cx);
                }
                ServerStreamEvent::Event(ServerEvent::SnapshotRequired { server_rev, reason }) => {
                    if let Some(session) = self.server_attach.as_ref() {
                        session.set_rev(server_rev);
                    }
                    self.server_status_reason = Some(reason);
                    snapshot_required = true;
                }
                ServerStreamEvent::Event(ServerEvent::RunTextDelta(delta)) => {
                    let entry = self.server_run_text.entry(delta.run_id).or_default();
                    entry.push_str(&delta.chunk);
                    trim_to_char_boundary(entry, SERVER_RUN_TEXT_LIMIT);
                }
                ServerStreamEvent::Event(ServerEvent::RunDiagnostic(diagnostic)) => {
                    let logs = self.server_run_logs.entry(diagnostic.run_id).or_default();
                    if logs.last() != Some(&diagnostic.line) {
                        crate::app::push_slim_run_log(logs, diagnostic.line);
                    }
                }
                ServerStreamEvent::Event(ServerEvent::AgentDiscoveryUpdated(discovery)) => {
                    self.apply_server_discovery(discovery);
                }
                ServerStreamEvent::Event(ServerEvent::Heartbeat(_)) => {
                    if self.server_status != ServerConnectionStatus::Connected {
                        self.server_status = ServerConnectionStatus::Connected;
                        self.server_status_reason = None;
                    }
                }
            }
        }
        // Command outcomes must be drained even while the event stream is quiet:
        // a command can complete without producing any server event.
        let had_outcomes = self.poll_server_command_outcomes(cx);
        if had_events || had_outcomes {
            cx.notify();
        }
        if snapshot_required {
            self.server_snapshot_pending = true;
            self.server_snapshot_retry_at = Some(std::time::Instant::now());
        }
        self.maybe_refresh_server_snapshot(cx);
    }

    fn apply_server_discovery(&mut self, discovery: AgentDiscovery) {
        if discovery.opencode.available {
            self.opencode_version = Some((
                self.store.opencode_path().clone(),
                discovery.opencode.version.clone(),
            ));
            self.available_models = discovery.opencode.models.clone();
            self.connection_status = format!("Managed by server · {}", discovery.opencode.status);
        } else {
            self.available_models.clear();
            self.connection_status = format!("Managed by server · {}", discovery.opencode.status);
        }
        self.codex_version = discovery
            .codex
            .available
            .then(|| discovery.codex.version.clone());
        self.codex_models = discovery.codex.models.clone();
        self.codex_status = format!("Managed by server · {}", discovery.codex.status);
    }

    fn visible_live_run_for_task(&self, task: u64) -> Option<u64> {
        self.store
            .runs()
            .iter()
            .rev()
            .find(|run| {
                run.project_plan.is_none()
                    && run.task_id == task
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .map(|run| run.id)
    }

    fn visible_live_run_for_goal(&self, goal: u64) -> Option<u64> {
        self.store
            .runs()
            .iter()
            .rev()
            .find(|run| {
                run.project_plan.is_none()
                    && (run.task_id == goal
                        || self.store.owning_research_goal(run.task_id) == Some(goal))
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .map(|run| run.id)
    }

    fn poll_server_command_outcomes(&mut self, _cx: &mut gpui_kit::Context<Self>) -> bool {
        let Some(session) = self.server_attach.as_ref() else {
            return false;
        };
        let mut outcomes = Vec::new();
        while let Some(outcome) = session.try_outcome() {
            outcomes.push(outcome);
        }
        let had_outcomes = !outcomes.is_empty();
        for outcome in outcomes {
            match outcome.result {
                Ok(_) => {
                    self.error.clear();
                    self.toast = outcome.label;
                    if let Some(discovery) = outcome.discovery {
                        self.apply_server_discovery(discovery);
                    }
                    match outcome.follow_up {
                        ServerFollowUp::ProjectCreated(_)
                        | ServerFollowUp::TopicCreated(_)
                        | ServerFollowUp::TopicCopied(_)
                        | ServerFollowUp::None => {}
                        ServerFollowUp::RunStarted { task, run, joined } => {
                            if joined {
                                self.toast = "Joined the active run on the central server.".into();
                                let run = self
                                    .visible_live_run_for_task(task)
                                    .or((run != 0).then_some(run));
                                self.show_run_result = true;
                                self.set_result_selection(Some(task), run);
                                self.reveal_selected_run();
                            }
                        }
                        ServerFollowUp::GoalStarted { goal, joined } => {
                            if joined {
                                self.toast = "Joined the active run on the central server.".into();
                                let run = self.visible_live_run_for_goal(goal);
                                self.show_run_result = true;
                                self.set_result_selection(Some(goal), run);
                                self.reveal_selected_run();
                            }
                        }
                    }
                }
                Err(error) => {
                    self.toast = error.message.clone();
                    self.error = error.message;
                }
            }
        }
        had_outcomes
    }

    fn apply_server_patch(
        &mut self,
        patch: planning_core::server_protocol::StorePatched,
        _cx: &mut gpui_kit::Context<Self>,
    ) {
        if patch.server_rev <= self.server_applied_rev {
            return;
        }
        let had_unsaved = self.store.has_tracked_changes();
        let previous = self.store.clone();
        let mut next = previous.clone();
        apply_server_patch(&mut next, &patch);
        let touched_runs: Vec<u64> = patch
            .upserts
            .iter()
            .filter_map(|payload| match payload {
                planning_core::persistence_journal::EntityPayload::Run(run) => Some(run.id),
                _ => None,
            })
            .chain(patch.deletions.iter().filter_map(|key| match key {
                planning_core::persistence_journal::EntityKey::Run(id) => Some(*id),
                _ => None,
            }))
            .collect();
        let mut merged = match merge_server_research_store(next, &previous) {
            Ok(merged) => merged,
            Err(error) => {
                self.error = error;
                return;
            }
        };
        preserve_machine_preferences(&mut merged, &previous);
        self.server_applied_rev = patch.server_rev;
        self.store = merged;
        let live_runs: std::collections::BTreeSet<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| matches!(run.status.as_str(), "Queued" | "Running"))
            .map(|run| run.id)
            .collect();
        self.server_run_text
            .retain(|run_id, _| live_runs.contains(run_id));
        self.server_run_logs
            .retain(|run_id, _| live_runs.contains(run_id));
        if !had_unsaved {
            self.last_saved = self.store.clone();
        }
        self.automation_ui.clear_store_caches();
        // A finished or updated run changes task/step projections, collection
        // rows and lazily loaded result bodies. Drop them immediately so the
        // next frame reflects the server state without a restart.
        self.collection_cache.borrow_mut().take();
        self.render_statuses.borrow_mut().clear();
        self.render_executions.borrow_mut().clear();
        self.render_status_epoch.set(self.store.dirty_epoch());
        for run_id in touched_runs {
            self.run_body_state.remove(&run_id);
        }
        self.reconcile_nav_after_store_change();
        if !self.automation_timer_armed {
            self.arm_automation_timer(_cx);
        }
    }

    fn maybe_refresh_server_snapshot(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if !self.server_snapshot_pending || self.server_snapshot_inflight {
            return;
        }
        let due = self
            .server_snapshot_retry_at
            .is_none_or(|at| std::time::Instant::now() >= at);
        if !due {
            return;
        }
        self.server_snapshot_pending = false;
        self.refresh_server_snapshot(cx);
    }

    fn refresh_server_snapshot(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(session) = self.server_attach.as_ref() else {
            return;
        };
        let client = session.client.clone();
        let data_dir = session.data_dir.clone();
        let revision = session.rev.load(std::sync::atomic::Ordering::Relaxed);
        self.server_snapshot_inflight = true;
        self.toast = "Resynchronizing the Research workspace…".into();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fetch_server_store(&client, &data_dir, revision) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.server_snapshot_inflight = false;
                match result {
                    Ok((rev, server_store, capabilities)) => {
                        let had_unsaved = this.store.has_tracked_changes();
                        let previous = this.store.clone();
                        let mut merged = match merge_server_research_store(server_store, &previous)
                        {
                            Ok(merged) => merged,
                            Err(error) => {
                                this.error = error.clone();
                                this.server_status_reason = Some(error);
                                this.server_snapshot_pending = true;
                                this.schedule_server_snapshot_retry();
                                cx.notify();
                                return;
                            }
                        };
                        preserve_machine_preferences(&mut merged, &previous);
                        this.server_applied_rev = rev;
                        if let Some(session) = this.server_attach.as_mut() {
                            session.rev.store(rev, std::sync::atomic::Ordering::Relaxed);
                            session.capabilities = capabilities;
                        }
                        this.store = merged;
                        if !had_unsaved {
                            this.last_saved = this.store.clone();
                        }
                        if !this.automation_timer_armed {
                            this.arm_automation_timer(cx);
                        }
                        this.automation_ui.clear_store_caches();
                        this.collection_cache.borrow_mut().take();
                        this.run_body_state.clear();
                        this.render_statuses.borrow_mut().clear();
                        this.render_executions.borrow_mut().clear();
                        this.render_status_epoch.set(this.store.dirty_epoch());
                        this.reconcile_nav_after_store_change();
                        this.server_status_reason = None;
                        this.error.clear();
                        this.server_snapshot_pending = false;
                        this.server_snapshot_backoff_secs = 0;
                        this.server_snapshot_retry_at = None;
                        this.toast = "Research workspace resynchronized".into();
                    }
                    Err(error) => {
                        this.error = error.clone();
                        this.server_status_reason = Some(error);
                        this.server_snapshot_pending = true;
                        this.schedule_server_snapshot_retry();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_server_snapshot_retry(&mut self) {
        let next = if self.server_snapshot_backoff_secs == 0 {
            1
        } else {
            self.server_snapshot_backoff_secs.saturating_mul(2).min(30)
        };
        self.server_snapshot_backoff_secs = next;
        self.server_snapshot_retry_at = Some(std::time::Instant::now() + Duration::from_secs(next));
    }
}

impl crate::app::TaskApp {
    /// Compact live connection banner shown above the Research workspace.
    pub(crate) fn server_connection_banner(
        &self,
        cx: &mut gpui_kit::Context<Self>,
    ) -> gpui_kit::AnyElement {
        if !self.server_research_mode() {
            return gpui_kit::div().into_any_element();
        }
        let colors = crate::appearance::palette(cx);
        let (icon, tone, text) = match &self.server_status {
            ServerConnectionStatus::Connected => (
                crate::assets::IconName::Check,
                colors.success,
                "Connected to the central research server".to_owned(),
            ),
            ServerConnectionStatus::Reconnecting { delay_secs } => (
                crate::assets::IconName::Loader,
                colors.warning,
                format!("Reconnecting to server… retrying in {delay_secs}s"),
            ),
            ServerConnectionStatus::Offline => (
                crate::assets::IconName::CircleAlert,
                colors.danger,
                "Central server offline · local Automations remain available".to_owned(),
            ),
        };
        gpui_kit::div()
            .id("server-connection-banner")
            .h(px(24.))
            .flex_shrink_0()
            .max_w(px(420.))
            .overflow_hidden()
            .px_2p5()
            .gap_1p5()
            .flex()
            .items_center()
            .rounded(px(999.))
            .bg(gpui_kit::rgb(colors.tag_surface))
            .border_1()
            .border_color(gpui_kit::rgb(colors.subtle_line))
            .child(
                gpui_kit::component::Icon::new(icon)
                    .size_3p5()
                    .flex_shrink_0()
                    .text_color(gpui_kit::rgb(tone)),
            )
            .child(
                gpui_kit::div()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(gpui_kit::rgb(colors.muted))
                    .child(crate::views::selectable(text)),
            )
            .when_some(self.server_status_reason.as_ref(), |row, reason| {
                row.child(
                    gpui_kit::div()
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(gpui_kit::rgb(colors.muted))
                        .child(crate::views::selectable(format!("· {reason}"))),
                )
            })
            .into_any_element()
    }

    /// Settings → Agent & models panel for central server mode.
    pub(crate) fn server_agent_panel(&self, cx: &mut gpui_kit::Context<Self>) -> gpui_kit::Div {
        let colors = crate::appearance::palette(cx);
        let (status_icon, status_tone, status_text) = match &self.server_status {
            ServerConnectionStatus::Connected => (
                crate::assets::IconName::Check,
                colors.success,
                "Connected · managed by server",
            ),
            ServerConnectionStatus::Reconnecting { .. } => (
                crate::assets::IconName::Loader,
                colors.warning,
                "Reconnecting to server…",
            ),
            ServerConnectionStatus::Offline => (
                crate::assets::IconName::CircleAlert,
                colors.danger,
                "Offline",
            ),
        };
        let capabilities = self
            .server_attach
            .as_ref()
            .map(|session| &session.capabilities);
        let opencode = capabilities
            .map(|capabilities| capabilities.opencode_available)
            .unwrap_or(false);
        let codex = capabilities
            .map(|capabilities| capabilities.codex_available)
            .unwrap_or(false);
        let mut panel = gpui_kit::div()
            .w_full()
            .p_4()
            .gap_2()
            .rounded(px(crate::appearance::GROUP_RADIUS))
            .border_1()
            .border_color(gpui_kit::rgb(colors.subtle_line))
            .bg(gpui_kit::rgb(colors.panel))
            .child(
                gpui_kit::div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        gpui_kit::div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(crate::views::selectable("Research runtime")),
                    )
                    .child(
                        gpui_kit::div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                gpui_kit::component::Icon::new(status_icon)
                                    .size_4()
                                    .text_color(gpui_kit::rgb(status_tone)),
                            )
                            .child(
                                gpui_kit::div()
                                    .text_xs()
                                    .text_color(gpui_kit::rgb(status_tone))
                                    .child(crate::views::selectable(status_text)),
                            ),
                    ),
            )
            .child(crate::views::label(
                "Research runs, models, publishing and notifications are executed on the central server. This Mac never starts a Research agent process.",
                cx,
            ))
            .child(
                gpui_kit::div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(crate::views::label(
                        format!("OpenCode · {}", if opencode { "Ready" } else { "Unavailable" }),
                        cx,
                    ))
                    .child(crate::views::label(
                        format!("Codex · {}", if codex { "Ready" } else { "Unavailable" }),
                        cx,
                    )),
            )
            .child(
                gpui_kit::div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(crate::views::label(
                        "Discover installed agents and model catalogs on the server.",
                        cx,
                    ))
                    .child(
                        crate::controls::button("server-discover-agents", "Refresh server models")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.discover_server_agents(cx)
                            })),
                    ),
            );
        if let Some(discovery) = self.server_attach.as_ref().and_then(|s| s.discovery()) {
            panel = panel
                .child(
                    gpui_kit::div()
                        .text_xs()
                        .text_color(gpui_kit::rgb(colors.muted))
                        .child(crate::views::selectable(format!(
                            "OpenCode models: {}{}",
                            if discovery.opencode.models.is_empty() {
                                "none reported"
                            } else {
                                ""
                            },
                            discovery.opencode.models.join(", ")
                        ))),
                )
                .child(
                    gpui_kit::div()
                        .text_xs()
                        .text_color(gpui_kit::rgb(colors.muted))
                        .child(crate::views::selectable(format!(
                            "Codex models: {}{}",
                            if discovery.codex.models.is_empty() {
                                "none reported"
                            } else {
                                ""
                            },
                            discovery.codex.models.join(", ")
                        ))),
                );
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_is_exponential_and_bounded() {
        assert_eq!(backoff_secs(0), 1);
        assert_eq!(backoff_secs(1), 2);
        assert_eq!(backoff_secs(2), 4);
        assert_eq!(backoff_secs(3), 8);
        assert_eq!(backoff_secs(4), 16);
        assert_eq!(backoff_secs(5), 30);
        assert_eq!(backoff_secs(60), 30);
    }

    #[test]
    fn reconnect_countdown_emits_descending_seconds() {
        let stop = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let completed = sleep_backoff_countdown_with_step(
            &stop,
            3,
            &tx,
            2,
            "Connection reset",
            Duration::from_millis(1),
        );
        assert!(completed);
        let delays: Vec<u64> = rx
            .try_iter()
            .filter_map(|event| match event {
                ServerStreamEvent::Reconnecting { delay_secs, .. } => Some(delay_secs),
                _ => None,
            })
            .collect();
        assert_eq!(delays, vec![3, 2, 1]);
    }

    #[test]
    fn start_research_topic_name_uses_the_first_meaningful_line() {
        assert_eq!(topic_name("  \nMarket thesis\nmore"), "Market thesis");
        assert_eq!(topic_name("   "), "Research");
        assert_eq!(topic_name(&"x".repeat(120)).chars().count(), 80);
    }

    #[test]
    fn server_patch_updates_finished_run_and_step_state() {
        use crate::domain::{Stage, Store};
        use crate::goal_steps::StepState;
        use planning_core::persistence_journal::EntityPayload;
        use planning_core::server_protocol::StorePatched;

        let mut store = Store::empty();
        store.set_default_model("fixture/model".into());
        store.project_at_mut(0).unwrap().directory = std::env::temp_dir().to_string_lossy().into();
        let goal = store
            .create_research_goal("Review".into(), "Analyze earnings".into(), 1)
            .unwrap();
        let steps = store
            .apply_research_plan(
                goal,
                r#"{"tasks":[{"title":"Collect","instructions":"Find filings","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Compare evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Summarize","kind":"advise","depends_on":[1]}]}"#,
            )
            .unwrap();
        let step = steps[0];
        let mut run = store.prepare_run(step).unwrap();
        run.status = "Running".into();
        let run_id = run.id;
        store.push_run(run);
        assert_eq!(store.step_state(step), StepState::Running);

        let mut finished = store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .cloned()
            .unwrap();
        finished.status = "Succeeded".into();
        finished.output = "Verified evidence".into();
        let mut task = store.task(step).cloned().unwrap();
        task.stage = Stage::Done;
        let patch = StorePatched {
            server_rev: 2,
            upserts: vec![EntityPayload::Run(finished), EntityPayload::Task(task)],
            deletions: vec![],
            meta: vec![],
        };

        apply_server_patch(&mut store, &patch);

        assert_eq!(
            store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .unwrap()
                .status,
            "Succeeded"
        );
        assert_eq!(store.step_state(step), StepState::Done);
        assert!(store.research_result(step).is_some());
    }

    #[test]
    fn server_error_keeps_machine_readable_code() {
        let error = server_error_from_http(
            409,
            r#"{"error":"Revision conflict","code":"rev_conflict"}"#,
        );
        assert_eq!(error.status, Some(409));
        assert_eq!(error.code, "rev_conflict");
        assert_eq!(error.message, "Revision conflict");
        assert!(error.is_conflict());
    }

    #[test]
    fn quiet_event_stream_still_exposes_command_outcomes() {
        use planning_core::server_protocol::{CommandResponse, ServerCapabilities};

        let data_dir = std::env::temp_dir().join(format!(
            "wthayp-server-outcome-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = RemoteConfig {
            api_base_url: "http://127.0.0.1:1".into(),
            auth_token: "test-token".into(),
            storage_mode: planning_core::remote_config::MODE_SERVER.into(),
            local_workspace_dir: data_dir.to_string_lossy().into_owned(),
            device_id: 1,
            device_name: "test".into(),
            id_epoch_ms: 1,
        };
        let client = ServerClient::new(&config).unwrap();
        let (commands, _jobs) = mpsc::sync_channel(1);
        let (outcomes_tx, outcomes) = mpsc::channel();
        let local_store = Store::empty().into_durably_saved();
        let session = ServerSession {
            client,
            config,
            data_dir: data_dir.clone(),
            workspace: 7,
            rev: Arc::new(AtomicU64::new(3)),
            local_automations_db: data_dir.join("automations.sqlite3"),
            local_automations_incarnation: 0,
            local_session: ServerLocalSession {
                data_dir,
                workspace: 7,
                local_automations_db: std::path::PathBuf::new(),
                local_automations_incarnation: 0,
                local_store,
            },
            capabilities: ServerCapabilities {
                browser_enabled: false,
                opencode_available: false,
                codex_available: false,
                search_gateway_configured: false,
                publishing_configured: false,
                notifications_configured: false,
                telegram_enabled: false,
            },
            commands,
            outcomes,
            discovery: Arc::new(Mutex::new(None)),
        };
        outcomes_tx
            .send(ServerCommandOutcome {
                label: "quiet outcome".into(),
                follow_up: ServerFollowUp::None,
                result: Ok(CommandResponse {
                    server_rev: 4,
                    result: serde_json::Value::Null,
                }),
                discovery: None,
            })
            .unwrap();
        // No stream event was queued; the outcome must still be available for the
        // polling loop that now drains outcomes before checking events.
        let outcome = session.try_outcome().expect("outcome without an event");
        assert_eq!(outcome.label, "quiet outcome");
        assert!(session.try_outcome().is_none());
    }

    #[test]
    fn merging_a_server_patch_preserves_unsaved_local_automation_edits() {
        use crate::domain::{ProjectKind, Store};
        use planning_core::persistence_journal::{EntityChange, EntityPayload};

        let mut previous = Store::empty();
        let directory = std::env::temp_dir().to_string_lossy().into_owned();
        let project = previous
            .ensure_automation_project(directory)
            .expect("automation project");
        let topic = previous
            .create_topic(project, "Unsaved automation topic")
            .expect("automation topic");
        assert!(previous.has_tracked_changes());

        let server_store = Store::empty().into_durably_saved();
        let merged = merge_server_research_store(server_store, &previous).expect("merge");

        assert_eq!(
            merged.project(project).unwrap().kind,
            ProjectKind::Automation
        );
        assert!(merged.topic(topic).is_some());
        assert!(
            merged.has_tracked_changes(),
            "unsaved local automation edits must stay in the save queue"
        );
        assert!(merged.pending_entity_changes().unwrap().iter().any(|change| {
            matches!(change, EntityChange::Upsert(EntityPayload::Topic(value)) if value.id == topic)
        }));
    }

    #[test]
    fn preserving_machine_preferences_does_not_dirty_loaded_metadata() {
        use crate::domain::Store;

        let mut previous = Store::empty();
        previous.set_appearance(crate::appearance::Appearance::Dark);
        previous.set_liquid_glass(true);
        previous.set_interface_language(crate::i18n::InterfaceLanguage::SimplifiedChinese);
        previous.set_last_active_project(Some(9));

        let mut store = Store::empty().into_durably_saved();
        preserve_machine_preferences(&mut store, &previous);

        assert_eq!(store.appearance(), crate::appearance::Appearance::Dark);
        assert!(store.liquid_glass());
        assert_eq!(
            store.interface_language(),
            crate::i18n::InterfaceLanguage::SimplifiedChinese
        );
        assert_eq!(store.last_active_project(), Some(9));
        assert!(
            !store.has_tracked_changes(),
            "loaded machine preferences must not become local writes"
        );
    }
}

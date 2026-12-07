//! Telegram Bot adapter for the central `planning-server`.
//!
//! The bot is a thin transport over the authoritative [`Engine`]: every command
//! and inline callback runs the same domain guards as the HTTP routes, and every
//! milestone is derived from [`EventsHub`] revisions so connected macOS clients
//! stay in sync. Network calls always happen outside the engine lock.

use crate::{
    attachments::{self, AttachmentBackend},
    config::{TelegramConfig, TelegramMode},
    engine::Engine,
    error::ApiError,
    events::EventsHub,
};
use agent_runtime::report_publish::current_publication_index;
use planning_core::{
    domain::{ProjectKind, Stage, Store, Topic},
    research::ResearchKind,
    server_protocol::ServerEvent,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::broadcast;

/// Telegram caps message text at 4,096 characters. Leave headroom for the
/// formatting helpers and UTF-8 boundaries.
pub const MAX_MESSAGE_CHARS: usize = 3_800;
const STATE_FILE: &str = "telegram-state.json";
const POLL_TIMEOUT_SECONDS: u64 = 30;
const MAX_TRACKED_MESSAGES: usize = 512;
const MAX_TRACKED_MILESTONES: usize = 8_192;

/// Drill-down listings keep the message under [`MAX_MESSAGE_CHARS`] without
/// dropping whole projects, so each project gets a bounded block of lines.
const MAX_TOPICS_PER_PROJECT_TEXT: usize = 8;
const MAX_TOPICS_PER_PROJECT_BUTTONS: usize = 6;
const MAX_PROJECT_BUTTONS: usize = 12;
const MAX_REPORTS_PER_TOPIC: usize = 8;
/// Telegram rejects button labels above 64 bytes; stay well below that.
const MAX_BUTTON_LABEL_CHARS: usize = 40;
const MAX_LIST_NAME_CHARS: usize = 64;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------
// Bot API transport types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramUpdate {
    #[serde(default)]
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<TelegramMessage>,
    #[serde(default)]
    pub callback_query: Option<TelegramCallbackQuery>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramChat {
    pub id: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramUser {
    pub id: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramFile {
    pub file_id: String,
    #[serde(default)]
    pub file_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramPhotoSize {
    pub file_id: String,
    #[serde(default)]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub width: u64,
    #[serde(default)]
    pub height: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramMessage {
    pub message_id: i64,
    pub chat: TelegramChat,
    #[serde(default)]
    pub from: Option<TelegramUser>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub document: Option<TelegramFile>,
    #[serde(default)]
    pub photo: Vec<TelegramPhotoSize>,
    #[serde(default)]
    pub reply_to_message: Option<Box<TelegramMessage>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelegramCallbackQuery {
    pub id: String,
    #[serde(default)]
    pub from: Option<TelegramUser>,
    #[serde(default)]
    pub message: Option<Box<TelegramMessage>>,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct InlineButton {
    pub text: String,
    pub callback_data: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct InlineKeyboardMarkup {
    pub inline_keyboard: Vec<Vec<InlineButton>>,
}

impl InlineKeyboardMarkup {
    pub fn rows(rows: Vec<Vec<InlineButton>>) -> Self {
        Self {
            inline_keyboard: rows,
        }
    }
}

pub fn button(text: impl Into<String>, callback_data: impl Into<String>) -> InlineButton {
    InlineButton {
        text: text.into(),
        callback_data: callback_data.into(),
    }
}

/// Transport abstraction so integration tests can drive the worker without a
/// real Telegram account or network access.
pub trait TelegramApi: Send + Sync {
    fn get_updates<'a>(
        &'a self,
        offset: i64,
        timeout_seconds: u64,
    ) -> BoxFuture<'a, Result<Vec<TelegramUpdate>, String>>;

    fn send_message<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        keyboard: Option<InlineKeyboardMarkup>,
        reply_to: Option<i64>,
    ) -> BoxFuture<'a, Result<TelegramMessage, String>>;

    fn edit_message_text<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        text: &'a str,
        keyboard: Option<InlineKeyboardMarkup>,
    ) -> BoxFuture<'a, Result<(), String>>;

    fn answer_callback_query<'a>(
        &'a self,
        callback_id: &'a str,
        text: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>>;

    fn send_document<'a>(
        &'a self,
        chat_id: i64,
        file_name: &'a str,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<TelegramMessage, String>>;

    fn get_file<'a>(&'a self, file_id: &'a str) -> BoxFuture<'a, Result<String, String>>;

    fn download_file<'a>(&'a self, file_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, String>>;
}

/// Production Bot API client.
pub struct ReqwestTelegramApi {
    client: reqwest::Client,
    base_url: String,
    token: String,
}

impl ReqwestTelegramApi {
    pub fn new(config: &TelegramConfig) -> Result<Self, String> {
        let token = config.bot_token()?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| format!("Cannot create Telegram HTTP client: {error}"))?;
        Ok(Self {
            client,
            base_url: config.api_base_url.trim_end_matches('/').to_string(),
            token,
        })
    }

    fn method_url(&self, method: &str) -> String {
        format!("{}/bot{}/{}", self.base_url, self.token, method)
    }

    fn file_url(&self, file_path: &str) -> String {
        format!(
            "{}/file/bot{}/{}",
            self.base_url,
            self.token,
            file_path.trim_start_matches('/')
        )
    }

    async fn call_json<T: DeserializeOwned>(&self, method: &str, body: Value) -> Result<T, String> {
        let response = self
            .client
            .post(self.method_url(method))
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("Telegram {method} request failed: {error}"))?;
        parse_api_response(response).await
    }
}

async fn parse_api_response<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, String> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| format!("Telegram response could not be read: {error}"))?;
    let envelope: Value = serde_json::from_str(&text)
        .map_err(|error| format!("Telegram returned an invalid response ({status}): {error}"))?;
    if !envelope.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Err(envelope
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Telegram request failed with {status}")));
    }
    let result = envelope
        .get("result")
        .cloned()
        .ok_or_else(|| "Telegram returned no result.".to_string())?;
    serde_json::from_value(result)
        .map_err(|error| format!("Telegram returned an unexpected result: {error}"))
}

impl TelegramApi for ReqwestTelegramApi {
    fn get_updates<'a>(
        &'a self,
        offset: i64,
        timeout_seconds: u64,
    ) -> BoxFuture<'a, Result<Vec<TelegramUpdate>, String>> {
        Box::pin(async move {
            let body = json!({
                "offset": offset,
                "timeout": timeout_seconds,
                "allowed_updates": ["message", "callback_query"],
            });
            let response = self
                .client
                .post(self.method_url("getUpdates"))
                .timeout(Duration::from_secs(timeout_seconds + 15))
                .json(&body)
                .send()
                .await
                .map_err(|error| format!("Telegram getUpdates request failed: {error}"))?;
            parse_api_response(response).await
        })
    }

    fn send_message<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        keyboard: Option<InlineKeyboardMarkup>,
        reply_to: Option<i64>,
    ) -> BoxFuture<'a, Result<TelegramMessage, String>> {
        Box::pin(async move {
            let mut body = json!({
                "chat_id": chat_id,
                "text": text,
                "disable_web_page_preview": true,
            });
            if let Some(keyboard) = keyboard {
                body["reply_markup"] = serde_json::to_value(keyboard)
                    .map_err(|error| format!("Cannot encode Telegram keyboard: {error}"))?;
            }
            if let Some(message_id) = reply_to {
                body["reply_parameters"] = json!({
                    "message_id": message_id,
                    "allow_sending_without_reply": true,
                });
            }
            self.call_json("sendMessage", body).await
        })
    }

    fn edit_message_text<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        text: &'a str,
        keyboard: Option<InlineKeyboardMarkup>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut body = json!({
                "chat_id": chat_id,
                "message_id": message_id,
                "text": text,
                "disable_web_page_preview": true,
            });
            if let Some(keyboard) = keyboard {
                body["reply_markup"] = serde_json::to_value(keyboard)
                    .map_err(|error| format!("Cannot encode Telegram keyboard: {error}"))?;
            }
            let _: Value = self.call_json("editMessageText", body).await?;
            Ok(())
        })
    }

    fn answer_callback_query<'a>(
        &'a self,
        callback_id: &'a str,
        text: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut body = json!({ "callback_query_id": callback_id });
            if let Some(text) = text {
                body["text"] = Value::String(text.to_string());
            }
            let _: bool = self.call_json("answerCallbackQuery", body).await?;
            Ok(())
        })
    }

    fn send_document<'a>(
        &'a self,
        chat_id: i64,
        file_name: &'a str,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<TelegramMessage, String>> {
        Box::pin(async move {
            let part = reqwest::multipart::Part::bytes(bytes)
                .file_name(file_name.to_string())
                .mime_str("text/markdown")
                .map_err(|error| format!("Cannot prepare Telegram document: {error}"))?;
            let form = reqwest::multipart::Form::new()
                .text("chat_id", chat_id.to_string())
                .part("document", part);
            let response = self
                .client
                .post(self.method_url("sendDocument"))
                .multipart(form)
                .send()
                .await
                .map_err(|error| format!("Telegram sendDocument request failed: {error}"))?;
            parse_api_response(response).await
        })
    }

    fn get_file<'a>(&'a self, file_id: &'a str) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let value: Value = self
                .call_json("getFile", json!({ "file_id": file_id }))
                .await?;
            value
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| "Telegram did not return a file path.".to_string())
        })
    }

    fn download_file<'a>(&'a self, file_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let response = self
                .client
                .get(self.file_url(file_path))
                .send()
                .await
                .map_err(|error| format!("Telegram file download failed: {error}"))?;
            if !response.status().is_success() {
                return Err(format!(
                    "Telegram file download returned {}.",
                    response.status()
                ));
            }
            if response
                .content_length()
                .is_some_and(|length| length > attachments::MAX_BYTES)
            {
                return Err("Attachment exceeds the 25 MiB limit.".into());
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|error| format!("Telegram file download could not complete: {error}"))?;
            if bytes.len() as u64 > attachments::MAX_BYTES {
                return Err("Attachment exceeds the 25 MiB limit.".into());
            }
            Ok(bytes.to_vec())
        })
    }
}

// ---------------------------------------------------------------------------
// Persisted chat context
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TelegramState {
    pub active_projects: BTreeMap<i64, u64>,
    pub active_topics: BTreeMap<i64, u64>,
    /// Chats whose next plain-text message should refine a topic.
    pub pending_clarifications: BTreeMap<i64, u64>,
    /// Bot message id -> topic, so replying to a clarification routes correctly.
    pub message_topics: BTreeMap<i64, u64>,
    /// Chats that receive milestone pushes for each topic.
    pub topic_chats: BTreeMap<u64, BTreeSet<i64>>,
    /// Milestone keys already delivered, so restarts do not replay history.
    pub last_notified: BTreeSet<String>,
    pub last_update_id: i64,
}

impl TelegramState {
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(body) => serde_json::from_str(&body).unwrap_or_else(|error| {
                tracing::warn!(%error, "telegram-state.json is invalid; starting fresh");
                Self::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                tracing::warn!(%error, "cannot read telegram-state.json; starting fresh");
                Self::default()
            }
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("Cannot encode Telegram state: {error}"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Cannot create Telegram state directory: {error}"))?;
        }
        let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&temporary)
                .map_err(|error| format!("Cannot write Telegram state: {error}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            file.write_all(&body)
                .map_err(|error| format!("Cannot write Telegram state: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("Cannot flush Telegram state: {error}"))?;
        }
        std::fs::rename(&temporary, path)
            .map_err(|error| format!("Cannot publish Telegram state: {error}"))
    }

    fn bind_topic(&mut self, chat_id: i64, project_id: u64, topic_id: u64) {
        self.active_projects.insert(chat_id, project_id);
        self.active_topics.insert(chat_id, topic_id);
        self.topic_chats
            .entry(topic_id)
            .or_default()
            .insert(chat_id);
        self.pending_clarifications.remove(&chat_id);
    }

    fn trim(&mut self) {
        while self.message_topics.len() > MAX_TRACKED_MESSAGES {
            let Some(oldest) = self.message_topics.keys().next().copied() else {
                break;
            };
            self.message_topics.remove(&oldest);
        }
        while self.last_notified.len() > MAX_TRACKED_MILESTONES {
            let Some(oldest) = self.last_notified.iter().next().cloned() else {
                break;
            };
            self.last_notified.remove(&oldest);
        }
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Milestone {
    Understanding {
        key: String,
        topic: u64,
        topic_name: String,
        summary: String,
        questions: Vec<String>,
    },
    Plan {
        key: String,
        topic: u64,
        topic_name: String,
        goals: Vec<String>,
    },
    Run {
        key: String,
        topic: u64,
        task_id: u64,
        run_id: u64,
        title: String,
        status: String,
        has_report: bool,
        retryable: bool,
    },
    Publication {
        key: String,
        topic: u64,
        url: String,
    },
}

impl Milestone {
    fn key(&self) -> &str {
        match self {
            Self::Understanding { key, .. }
            | Self::Plan { key, .. }
            | Self::Run { key, .. }
            | Self::Publication { key, .. } => key,
        }
    }

    fn topic(&self) -> u64 {
        match self {
            Self::Understanding { topic, .. }
            | Self::Plan { topic, .. }
            | Self::Run { topic, .. }
            | Self::Publication { topic, .. } => *topic,
        }
    }
}

/// Publication metadata rendered in browse and report replies.
#[derive(Clone, Debug)]
struct PublicationView {
    title: String,
    status: String,
    url: String,
}

/// A succeeded run the operator can request as a report.
#[derive(Clone, Debug)]
struct ReportView {
    run_id: u64,
    title: String,
}

/// Everything the bot needs to describe one topic: its latest publication,
/// completed reports, and the latest run status when no report exists yet.
#[derive(Clone, Debug)]
struct TopicView {
    id: u64,
    name: String,
    publication: Option<PublicationView>,
    reports: Vec<ReportView>,
    latest_status: Option<String>,
}

impl TopicView {
    fn status_label(&self) -> String {
        if let Some(publication) = &self.publication {
            format!("published · {}", publication.status)
        } else if !self.reports.is_empty() {
            format!("{} report(s) ready", self.reports.len())
        } else if let Some(status) = &self.latest_status {
            format!("latest run {status} · no report yet")
        } else {
            "no runs yet".into()
        }
    }
}

fn publication_view(store: &Store, topic: u64) -> Option<PublicationView> {
    let index = current_publication_index(store.publications(), topic)?;
    let publication = &store.publications()[index];
    Some(PublicationView {
        title: publication.title.clone(),
        status: publication.status.clone(),
        url: publication.url(),
    })
}

fn topic_view(store: &Store, topic: &Topic) -> TopicView {
    let mut reports: Vec<ReportView> = store
        .runs()
        .iter()
        .rev()
        .filter(|run| run.status == "Succeeded" && run.project_plan.is_none())
        .filter(|run| {
            store
                .task_topic(run.task_id)
                .is_some_and(|task_topic| task_topic.id == topic.id)
        })
        .map(|run| ReportView {
            run_id: run.id,
            title: if run.task_title.trim().is_empty() {
                store
                    .task(run.task_id)
                    .map(|task| task.title.clone())
                    .unwrap_or_else(|| format!("Run #{}", run.id))
            } else {
                run.task_title.clone()
            },
        })
        .collect();
    reports.truncate(MAX_REPORTS_PER_TOPIC);
    let latest_status = store
        .runs()
        .iter()
        .rev()
        .filter(|run| run.project_plan.is_none())
        .find(|run| {
            store
                .task_topic(run.task_id)
                .is_some_and(|task_topic| task_topic.id == topic.id)
        })
        .map(|run| run.status.clone());
    TopicView {
        id: topic.id,
        name: topic.display_name(),
        publication: publication_view(store, topic.id),
        reports,
        latest_status,
    }
}

pub struct TelegramBot {
    api: Arc<dyn TelegramApi>,
    config: Arc<TelegramConfig>,
    engine: Arc<Mutex<Engine>>,
    hub: Arc<EventsHub>,
    state: Mutex<TelegramState>,
    state_path: PathBuf,
    attachments: Arc<AttachmentBackend>,
    allowed_chat_ids: HashSet<i64>,
}

impl TelegramBot {
    pub fn new(
        api: Arc<dyn TelegramApi>,
        config: TelegramConfig,
        engine: Arc<Mutex<Engine>>,
        hub: Arc<EventsHub>,
        data_dir: PathBuf,
        attachments: Arc<AttachmentBackend>,
    ) -> Result<Self, String> {
        config.validate()?;
        let state_path = data_dir.join(STATE_FILE);
        let state = TelegramState::load(&state_path);
        let allowed_chat_ids = config.allowed_chat_ids.iter().copied().collect();
        Ok(Self {
            api,
            config: Arc::new(config),
            engine,
            hub,
            state: Mutex::new(state),
            state_path,
            attachments,
            allowed_chat_ids,
        })
    }

    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    pub fn api(&self) -> Arc<dyn TelegramApi> {
        self.api.clone()
    }

    pub fn poll_offset(&self) -> i64 {
        self.lock_state().last_update_id.saturating_add(1).max(0)
    }

    /// Record every milestone that already exists at boot without sending it.
    /// This prevents a restart from replaying days of terminal runs.
    pub fn seed_baseline(&self) {
        let Ok(milestones) = self.snapshot_milestones() else {
            return;
        };
        let mut state = self.lock_state();
        for milestone in milestones {
            state.last_notified.insert(milestone.key().to_string());
        }
        state.trim();
        let _ = state.save(&self.state_path);
    }

    // -- locking helpers ---------------------------------------------------

    fn lock_state(&self) -> std::sync::MutexGuard<'_, TelegramState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_engine(&self) -> Result<std::sync::MutexGuard<'_, Engine>, String> {
        self.engine
            .lock()
            .map_err(|_| "Server state is unavailable.".to_string())
    }

    /// Run one short, synchronous engine action. Never hold the returned guard
    /// across an `.await`: callers format and send after this returns.
    fn engine_action<T>(
        &self,
        action: impl FnOnce(&mut Engine) -> Result<T, ApiError>,
    ) -> Result<T, String> {
        let mut engine = self.lock_engine()?;
        action(&mut engine).map_err(|error| error.error)
    }

    fn allowed(&self, chat_id: i64) -> bool {
        self.allowed_chat_ids.contains(&chat_id)
    }

    fn active_project(&self, chat_id: i64) -> Option<u64> {
        self.lock_state().active_projects.get(&chat_id).copied()
    }

    fn active_topic(&self, chat_id: i64) -> Option<u64> {
        self.lock_state().active_topics.get(&chat_id).copied()
    }

    fn bind_topic(&self, chat_id: i64, project_id: u64, topic_id: u64) {
        let mut state = self.lock_state();
        state.bind_topic(chat_id, project_id, topic_id);
        state.trim();
        let _ = state.save(&self.state_path);
    }

    fn set_pending_clarification(&self, chat_id: i64, topic_id: u64) {
        let mut state = self.lock_state();
        state.pending_clarifications.insert(chat_id, topic_id);
        state.trim();
        let _ = state.save(&self.state_path);
    }

    fn clear_pending_clarification(&self, chat_id: i64) {
        let mut state = self.lock_state();
        state.pending_clarifications.remove(&chat_id);
        let _ = state.save(&self.state_path);
    }

    fn record_understanding_delivery(&self, chat_id: i64, topic_id: u64, message_ids: &[i64]) {
        let mut state = self.lock_state();
        state.pending_clarifications.insert(chat_id, topic_id);
        for message_id in message_ids {
            state.message_topics.insert(*message_id, topic_id);
        }
        state.trim();
        let _ = state.save(&self.state_path);
    }

    fn resolve_topic(&self, chat_id: i64, reply_to: Option<i64>) -> Option<u64> {
        let state = self.lock_state();
        if let Some(reply_to) = reply_to
            && let Some(topic) = state.message_topics.get(&reply_to)
        {
            return Some(*topic);
        }
        if let Some(topic) = state.pending_clarifications.get(&chat_id) {
            return Some(*topic);
        }
        state.active_topics.get(&chat_id).copied()
    }

    // -- inbound updates ---------------------------------------------------

    pub async fn handle_update(&self, update: TelegramUpdate) {
        let update_id = update.update_id;
        if let Some(callback) = update.callback_query {
            self.handle_callback(callback).await;
        } else if let Some(message) = update.message {
            self.handle_message(message).await;
        }
        // Persist the offset only after the update was handled, so a crash
        // mid-handler lets Telegram redeliver it after restart.
        let mut state = self.lock_state();
        if update_id > state.last_update_id {
            state.last_update_id = update_id;
        }
        if let Err(error) = state.save(&self.state_path) {
            tracing::warn!(%error, "cannot persist Telegram state");
        }
    }

    async fn handle_message(&self, message: TelegramMessage) {
        let chat_id = message.chat.id;
        if !self.allowed(chat_id) {
            tracing::warn!(chat_id, "rejected unauthorized Telegram message");
            return;
        }
        let reply_to = message
            .reply_to_message
            .as_ref()
            .map(|parent| parent.message_id);

        let original_text = message
            .text
            .clone()
            .or_else(|| message.caption.clone())
            .unwrap_or_default();
        let mut text = original_text.clone();

        if let Some((file_id, name)) = attachment_file(&message) {
            match self.store_attachment(chat_id, &file_id, &name).await {
                Ok(sha) => {
                    if !original_text.trim().is_empty() {
                        text = format!(
                            "{}\n\n[Attachment stored on the server: {name} sha256:{sha}]",
                            original_text.trim()
                        );
                    }
                    let _ = self
                        .send_text(
                            chat_id,
                            &format!("Attachment stored: {name} (sha256 {sha})."),
                            None,
                            reply_to,
                        )
                        .await;
                }
                Err(error) => {
                    let _ = self
                        .send_text(
                            chat_id,
                            &format!("Could not store the attachment: {error}"),
                            None,
                            reply_to,
                        )
                        .await;
                }
            }
        }

        if original_text.trim().is_empty() && attachment_file(&message).is_some() {
            return;
        }

        let text = text.trim();
        if text.is_empty() {
            let _ = self
                .send_text(
                    chat_id,
                    "Send /research <question> to start, or /help for the command list.",
                    None,
                    reply_to,
                )
                .await;
            return;
        }
        if text.starts_with('/') {
            self.handle_command(chat_id, text, reply_to).await;
        } else {
            self.handle_plain_text(chat_id, text, reply_to).await;
        }
    }

    async fn handle_command(&self, chat_id: i64, text: &str, reply_to: Option<i64>) {
        let (head, argument) = split_command(text);
        match head.as_str() {
            "/start" | "/help" => {
                let message = self.help_text(chat_id);
                let _ = self.send_text(chat_id, &message, None, None).await;
            }
            "/projects" => self.send_projects(chat_id, None).await,
            "/project" => match parse_id(argument) {
                Some(id) => match self.select_project(chat_id, id) {
                    Ok(_) => self.send_project_topics(chat_id, id, None).await,
                    Err(error) => {
                        let _ = self
                            .send_text(
                                chat_id,
                                &format!("Cannot switch project: {error}"),
                                None,
                                None,
                            )
                            .await;
                    }
                },
                None => {
                    let _ = self
                        .send_text(chat_id, "Usage: /project <project_id>", None, None)
                        .await;
                }
            },
            "/topics" => self.send_topics(chat_id, None).await,
            "/topic" => match parse_id(argument) {
                Some(id) => match self.select_topic(chat_id, id) {
                    Ok(_) => self.send_topic_overview(chat_id, id, None).await,
                    Err(error) => {
                        let _ = self
                            .send_text(
                                chat_id,
                                &format!("Cannot switch topic: {error}"),
                                None,
                                None,
                            )
                            .await;
                    }
                },
                None => {
                    let _ = self
                        .send_text(chat_id, "Usage: /topic <topic_id>", None, None)
                        .await;
                }
            },
            "/research" => {
                if argument.is_empty() {
                    let _ = self
                        .send_text(chat_id, "Usage: /research <question>", None, None)
                        .await;
                    return;
                }
                self.start_research(chat_id, argument).await;
            }
            "/refine" => {
                let Some(topic) = self.resolve_topic(chat_id, reply_to) else {
                    let _ = self
                        .send_text(
                            chat_id,
                            "Choose a topic with /topic <id>, then send /refine <feedback>.",
                            None,
                            None,
                        )
                        .await;
                    return;
                };
                if argument.is_empty() {
                    let _ = self
                        .send_text(chat_id, "Usage: /refine <feedback>", None, None)
                        .await;
                    return;
                }
                self.refine(chat_id, topic, argument).await;
            }
            "/confirm" => {
                let Some(topic) = self.resolve_topic(chat_id, reply_to) else {
                    let _ = self
                        .send_text(
                            chat_id,
                            "Choose a topic with /topic <id> first.",
                            None,
                            None,
                        )
                        .await;
                    return;
                };
                let _ = self.confirm(chat_id, topic).await;
            }
            "/approve" => {
                let Some(topic) = self.resolve_topic(chat_id, reply_to) else {
                    let _ = self
                        .send_text(
                            chat_id,
                            "Choose a topic with /topic <id> first.",
                            None,
                            None,
                        )
                        .await;
                    return;
                };
                let _ = self.approve(chat_id, topic).await;
            }
            "/start_goals" => {
                let Some(topic) = self.resolve_topic(chat_id, reply_to) else {
                    let _ = self
                        .send_text(
                            chat_id,
                            "Choose a topic with /topic <id> first.",
                            None,
                            None,
                        )
                        .await;
                    return;
                };
                let _ = self.start_goals(chat_id, topic).await;
            }
            "/status" => {
                let status = self.status_text(chat_id);
                let _ = self.send_text(chat_id, &status, None, None).await;
            }
            "/cancel" => match parse_id(argument) {
                Some(task_id) => {
                    match self.engine_action(|engine| engine.cancel_task(&self.hub, task_id)) {
                        Ok(()) => {
                            let _ = self
                                .send_text(
                                    chat_id,
                                    &format!("Cancellation requested for task #{task_id}."),
                                    None,
                                    None,
                                )
                                .await;
                        }
                        Err(error) => {
                            let _ = self
                                .send_text(chat_id, &format!("Cannot cancel: {error}"), None, None)
                                .await;
                        }
                    }
                }
                None => {
                    let _ = self
                        .send_text(chat_id, "Usage: /cancel <task_id>", None, None)
                        .await;
                }
            },
            "/retry" => match parse_id(argument) {
                Some(task_id) => {
                    match self.engine_action(|engine| engine.retry_task(&self.hub, task_id)) {
                        Ok(run_id) => {
                            let _ = self
                                .send_text(
                                    chat_id,
                                    &format!("Retrying task #{task_id} as run #{run_id}."),
                                    None,
                                    None,
                                )
                                .await;
                        }
                        Err(error) => {
                            let _ = self
                                .send_text(chat_id, &format!("Cannot retry: {error}"), None, None)
                                .await;
                        }
                    }
                }
                None => {
                    let _ = self
                        .send_text(chat_id, "Usage: /retry <task_id>", None, None)
                        .await;
                }
            },
            "/report" => {
                let requested = parse_id(argument);
                self.send_report(chat_id, requested).await;
            }
            other => {
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Unknown command {other}. Send /help for the command list."),
                        None,
                        None,
                    )
                    .await;
            }
        }
    }

    async fn handle_plain_text(&self, chat_id: i64, text: &str, reply_to: Option<i64>) {
        let state_topic = {
            let state = self.lock_state();
            reply_to
                .and_then(|message_id| state.message_topics.get(&message_id).copied())
                .or_else(|| state.pending_clarifications.get(&chat_id).copied())
        };
        if let Some(topic) = state_topic {
            self.refine(chat_id, topic, text).await;
        } else {
            self.start_research(chat_id, text).await;
        }
    }

    async fn handle_callback(&self, callback: TelegramCallbackQuery) {
        let callback_id = callback.id.clone();
        let Some(message) = callback.message.as_ref() else {
            let _ = self
                .api
                .answer_callback_query(&callback_id, Some("This action is no longer available."))
                .await;
            return;
        };
        let chat_id = message.chat.id;
        if !self.allowed(chat_id) {
            tracing::warn!(chat_id, "rejected unauthorized Telegram callback");
            return;
        }
        let data = callback.data.clone().unwrap_or_default();
        let (action, value) = data.split_once(':').unwrap_or((data.as_str(), ""));
        let result: Result<String, String> = match action {
            "nav" => {
                let (target, argument) = value.split_once(':').unwrap_or((value, ""));
                match target {
                    "projects" => {
                        self.send_projects(chat_id, Some(message.message_id)).await;
                        Ok("Projects.".into())
                    }
                    "topics" => match parse_id(argument) {
                        Some(project_id) => match self.select_project(chat_id, project_id) {
                            Ok(_) => {
                                self.send_project_topics(
                                    chat_id,
                                    project_id,
                                    Some(message.message_id),
                                )
                                .await;
                                Ok(format!("Project #{project_id}."))
                            }
                            Err(error) => Err(error),
                        },
                        None => Err("Invalid project.".into()),
                    },
                    _ => Err("Unknown action.".into()),
                }
            }
            "project" => match parse_id(value) {
                Some(id) => match self.select_project(chat_id, id) {
                    Ok(_) => {
                        self.send_project_topics(chat_id, id, Some(message.message_id))
                            .await;
                        Ok(format!("Project #{id}."))
                    }
                    Err(error) => Err(error),
                },
                None => Err("Invalid project.".into()),
            },
            "topic" => match parse_id(value) {
                Some(id) => match self.select_topic(chat_id, id) {
                    Ok(_) => {
                        self.send_topic_overview(chat_id, id, Some(message.message_id))
                            .await;
                        Ok(format!("Topic #{id}."))
                    }
                    Err(error) => Err(error),
                },
                None => Err("Invalid topic.".into()),
            },
            "confirm" => match parse_id(value) {
                Some(topic) => self.confirm(chat_id, topic).await,
                None => Err("Invalid topic.".into()),
            },
            "approve" => match parse_id(value) {
                Some(topic) => self.approve(chat_id, topic).await,
                None => Err("Invalid topic.".into()),
            },
            "approve_start" => match parse_id(value) {
                Some(topic) => self.approve_start(chat_id, topic).await,
                None => Err("Invalid topic.".into()),
            },
            "start" => match parse_id(value) {
                Some(topic) => self.start_goals(chat_id, topic).await,
                None => Err("Invalid topic.".into()),
            },
            "report" => match parse_id(value) {
                Some(run_id) => self.report_run(chat_id, run_id).await,
                None => Err("Invalid run.".into()),
            },
            "retry" => match parse_id(value) {
                Some(task_id) => self.retry_task(chat_id, task_id).await,
                None => Err("Invalid task.".into()),
            },
            _ => Err("Unknown action.".into()),
        };
        let answer = match &result {
            Ok(_) => "Done".to_string(),
            Err(error) => error.clone(),
        };
        let _ = self
            .api
            .answer_callback_query(&callback_id, Some(&answer))
            .await;
    }

    // -- Research lifecycle -------------------------------------------------

    fn ensure_project(&self, chat_id: i64) -> Result<u64, String> {
        let preferred = self.active_project(chat_id);
        let default_name = self.config.default_project_name.clone();
        // Check and create under one engine lock so two webhook deliveries
        // cannot create duplicate default projects.
        let id =
            self.engine_action(|engine| {
                let store = engine.store();
                if let Some(id) = preferred
                    && store
                        .project(id)
                        .is_some_and(|project| project.kind == ProjectKind::User)
                {
                    return Ok(id);
                }
                if let Some(project) = store.projects().iter().find(|project| {
                    project.kind == ProjectKind::User && project.name == default_name
                }) {
                    return Ok(project.id);
                }
                engine
                    .create_project(&self.hub, default_name.clone(), None)
                    .map(|(id, _)| id)
            })?;
        let mut state = self.lock_state();
        state.active_projects.insert(chat_id, id);
        let _ = state.save(&self.state_path);
        Ok(id)
    }

    async fn start_research(&self, chat_id: i64, prompt: &str) {
        let project_id = match self.ensure_project(chat_id) {
            Ok(id) => id,
            Err(error) => {
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Cannot open a project: {error}"),
                        None,
                        None,
                    )
                    .await;
                return;
            }
        };
        let name = topic_name(prompt);
        let topic_id = match self
            .engine_action(|engine| engine.create_topic(&self.hub, project_id, name.clone()))
        {
            Ok(topic_id) => topic_id,
            Err(error) => {
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Cannot create the topic: {error}"),
                        None,
                        None,
                    )
                    .await;
                return;
            }
        };
        // Bind before the understanding run can emit its first patch, so the
        // milestone subscriber always sees a recipient chat.
        self.bind_topic(chat_id, project_id, topic_id);
        self.set_pending_clarification(chat_id, topic_id);
        let run_id = match self.engine_action(|engine| {
            engine.understand_topic(&self.hub, topic_id, Some(prompt.to_string()))
        }) {
            Ok(run_id) => run_id,
            Err(error) => {
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Cannot start research: {error}"),
                        None,
                        None,
                    )
                    .await;
                return;
            }
        };
        let _ = self
            .send_text(
                chat_id,
                &format!(
                    "Started understanding for topic #{topic_id} ({name}) as run #{run_id}. I will post the questions here."
                ),
                None,
                None,
            )
            .await;
    }

    async fn refine(&self, chat_id: i64, topic: u64, feedback: &str) {
        match self
            .engine_action(|engine| engine.refine_topic(&self.hub, topic, feedback.to_string()))
        {
            Ok(run_id) => {
                self.set_pending_clarification(chat_id, topic);
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Refining topic #{topic} as run #{run_id}."),
                        None,
                        None,
                    )
                    .await;
            }
            Err(error) => {
                let _ = self
                    .send_text(chat_id, &format!("Cannot refine: {error}"), None, None)
                    .await;
            }
        }
    }

    async fn confirm(&self, chat_id: i64, topic: u64) -> Result<String, String> {
        let run_id = self.engine_action(|engine| engine.confirm_plan(&self.hub, topic))?;
        self.clear_pending_clarification(chat_id);
        let message =
            format!("Confirmed the plan for topic #{topic}. Generating goals (run #{run_id}).");
        let _ = self.send_text(chat_id, &message, None, None).await;
        Ok(message)
    }

    async fn approve(&self, chat_id: i64, topic: u64) -> Result<String, String> {
        let goals = self.engine_action(|engine| engine.approve_goals(&self.hub, topic))?;
        let message = if goals.is_empty() {
            format!("Topic #{topic} has no generated goals awaiting approval.")
        } else {
            format!(
                "Approved {} goal(s) in topic #{topic}: {}.",
                goals.len(),
                join_ids(&goals)
            )
        };
        let _ = self.send_text(chat_id, &message, None, None).await;
        Ok(message)
    }

    async fn approve_start(&self, chat_id: i64, topic: u64) -> Result<String, String> {
        let outcome = self.engine_action(|engine| {
            let approved = engine.approve_goals(&self.hub, topic).unwrap_or_default();
            let goal_ids: Vec<u64> = engine
                .store()
                .tasks()
                .iter()
                .filter(|task| {
                    task.topic_id == Some(topic)
                        && !task.archived
                        && task
                            .research
                            .as_ref()
                            .is_some_and(|research| research.kind == ResearchKind::Goal)
                        && !task.stage.is_closed()
                })
                .map(|task| task.id)
                .collect();
            let mut started = 0usize;
            let mut errors = Vec::new();
            for goal in goal_ids {
                match engine.start_goal(&self.hub, goal) {
                    Ok(()) => started += 1,
                    Err(error) => errors.push(error.error),
                }
            }
            Ok((approved.len(), started, errors))
        })?;
        let message = if outcome.1 == 0 {
            let detail = outcome
                .2
                .first()
                .cloned()
                .unwrap_or_else(|| "There are no generated goals to start.".into());
            format!("No goal started in topic #{topic}: {detail}")
        } else {
            format!(
                "Approved {} goal(s) and started {} in topic #{topic}.",
                outcome.0, outcome.1
            )
        };
        let _ = self.send_text(chat_id, &message, None, None).await;
        Ok(message)
    }

    async fn start_goals(&self, chat_id: i64, topic: u64) -> Result<String, String> {
        let outcome = self.engine_action(|engine| {
            let goal_ids: Vec<u64> = engine
                .store()
                .tasks()
                .iter()
                .filter(|task| {
                    task.topic_id == Some(topic)
                        && !task.archived
                        && task
                            .research
                            .as_ref()
                            .is_some_and(|research| research.kind == ResearchKind::Goal)
                        && !task.stage.is_closed()
                })
                .map(|task| task.id)
                .collect();
            let mut started = 0usize;
            let mut errors = Vec::new();
            for goal in goal_ids {
                match engine.start_goal(&self.hub, goal) {
                    Ok(()) => started += 1,
                    Err(error) => errors.push(error.error),
                }
            }
            Ok((started, errors))
        })?;
        let message = if outcome.0 == 0 {
            let detail = outcome
                .1
                .first()
                .cloned()
                .unwrap_or_else(|| "There are no goals to start.".into());
            format!("No goal started in topic #{topic}: {detail}")
        } else {
            format!("Started {} goal(s) in topic #{topic}.", outcome.0)
        };
        let _ = self.send_text(chat_id, &message, None, None).await;
        Ok(message)
    }

    async fn retry_task(&self, chat_id: i64, task_id: u64) -> Result<String, String> {
        let run_id = self.engine_action(|engine| engine.retry_task(&self.hub, task_id))?;
        let message = format!("Retrying task #{task_id} as run #{run_id}.");
        let _ = self.send_text(chat_id, &message, None, None).await;
        Ok(message)
    }

    // -- Reporting and status ----------------------------------------------

    async fn send_report(&self, chat_id: i64, requested: Option<u64>) {
        let active_topic = self.active_topic(chat_id);
        match self.resolve_report(requested, active_topic) {
            Ok((run_id, body)) => {
                let topic = self.run_topic(run_id).ok().flatten().or(active_topic);
                let publication = topic.and_then(|topic| self.publication_for_topic(topic));
                self.deliver_report(chat_id, run_id, &body, topic, publication.as_ref())
                    .await;
            }
            Err(error) => {
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Cannot send a report: {error}"),
                        None,
                        None,
                    )
                    .await;
            }
        }
    }

    async fn report_run(&self, chat_id: i64, run_id: u64) -> Result<String, String> {
        let (run_id, body) = self.resolve_report(Some(run_id), None)?;
        let topic = self.run_topic(run_id).ok().flatten();
        let publication = topic.and_then(|topic| self.publication_for_topic(topic));
        self.deliver_report(chat_id, run_id, &body, topic, publication.as_ref())
            .await;
        Ok("Report sent.".into())
    }

    /// Resolve the topic that owns a run through its planning request first and
    /// then through its task, so reports opened by id still carry the right
    /// publication URL.
    fn run_topic(&self, run_id: u64) -> Result<Option<u64>, String> {
        self.engine_action(|engine| {
            let store = engine.store();
            let run = store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .ok_or_else(|| ApiError::not_found(format!("Run #{run_id} not found.")))?;
            if let Some(owner) = &run.planning_owner
                && let Some(request) = store
                    .research_requests()
                    .iter()
                    .find(|request| request.id == owner.request_id)
            {
                return Ok(request.topic_id);
            }
            Ok(store.task_topic(run.task_id).map(|topic| topic.id))
        })
    }

    fn publication_for_topic(&self, topic: u64) -> Option<PublicationView> {
        self.engine_action(|engine| Ok(publication_view(engine.store(), topic)))
            .ok()
            .flatten()
    }

    fn resolve_report(
        &self,
        requested: Option<u64>,
        topic: Option<u64>,
    ) -> Result<(u64, String), String> {
        let run_id = self.resolve_report_run(requested, topic)?;
        let body = self.resolve_report_body(run_id)?;
        Ok((run_id, body))
    }

    fn resolve_report_run(
        &self,
        requested: Option<u64>,
        topic: Option<u64>,
    ) -> Result<u64, String> {
        self.engine_action(|engine| {
            if let Some(id) = requested {
                return Ok(id);
            }
            let store = engine.store();
            let succeeded = |run: &&planning_core::domain::AgentRun| {
                run.status == "Succeeded"
                    && run.project_plan.is_none()
                    && topic.is_none_or(|topic| {
                        store
                            .task_topic(run.task_id)
                            .is_some_and(|task_topic| task_topic.id == topic)
                    })
            };
            let candidate = store
                .runs()
                .iter()
                .rev()
                .find(|run| succeeded(run) && run.research_kind == Some(ResearchKind::Advise))
                .or_else(|| store.runs().iter().rev().find(succeeded));
            match (candidate, topic) {
                (Some(run), _) => Ok(run.id),
                (None, Some(topic)) => Err(ApiError::not_found(format!(
                    "Topic #{topic} has no completed report yet."
                ))),
                (None, None) => store
                    .latest_ordinary_result_run()
                    .filter(|run| run.status == "Succeeded")
                    .map(|run| run.id)
                    .ok_or_else(|| ApiError::not_found("There is no completed report yet.")),
            }
        })
    }

    fn resolve_report_body(&self, run_id: u64) -> Result<String, String> {
        let local = self.engine_action(|engine| engine.local_run_body(run_id))?;
        if let Some(output) = local.output {
            return Ok(output);
        }
        // Fetch outside the engine lock: Cloudflare reads are network requests.
        match self.attachments.remote_run_body(run_id) {
            Some(Ok(Some(body))) => Ok(body),
            Some(Ok(None)) | None => Ok(String::new()),
            Some(Err(error)) => Err(error),
        }
    }

    async fn deliver_report(
        &self,
        chat_id: i64,
        run_id: u64,
        body: &str,
        topic: Option<u64>,
        publication: Option<&PublicationView>,
    ) {
        let mut header = match topic {
            Some(topic) => format!("Report for run #{run_id} · topic #{topic}"),
            None => format!("Report for run #{run_id}"),
        };
        match publication {
            Some(publication) => header.push_str(&format!(
                "\nPublication: {} — {}\n{}",
                publication.title, publication.status, publication.url
            )),
            None if topic.is_some() => header.push_str("\nThis report is not published yet."),
            None => {}
        }
        let back_keyboard = topic.map(|topic_id| {
            InlineKeyboardMarkup::rows(vec![vec![button(
                "« Back to Topic",
                format!("topic:{topic_id}"),
            )]])
        });
        if body.trim().is_empty() {
            header.push_str(&format!("\nRun #{run_id} has no report body yet."));
            let _ = self.send_text(chat_id, &header, back_keyboard, None).await;
            return;
        }
        if let Err(error) = self.send_text(chat_id, &header, back_keyboard, None).await {
            tracing::warn!(%error, "cannot send Telegram report header");
        }
        if body.chars().count() > MAX_MESSAGE_CHARS {
            if let Err(error) = self
                .send_text(
                    chat_id,
                    &format!("Full report for run #{run_id} attached as Markdown."),
                    None,
                    None,
                )
                .await
            {
                tracing::warn!(%error, "cannot send Telegram report preamble");
            }
            let file_name = format!("report-{run_id}.md");
            if let Err(error) = self
                .api
                .send_document(chat_id, &file_name, body.as_bytes().to_vec())
                .await
            {
                tracing::warn!(%error, "cannot send Telegram report document");
                let _ = self
                    .send_text(
                        chat_id,
                        &format!("Could not upload the report document: {error}"),
                        None,
                        None,
                    )
                    .await;
            }
        } else if let Err(error) = self.send_text(chat_id, body, None, None).await {
            tracing::warn!(%error, "cannot send Telegram report text");
        }
    }

    fn status_text(&self, chat_id: i64) -> String {
        let project = self.active_project(chat_id);
        let topic = self.active_topic(chat_id);
        match self.engine_action(|engine| {
            let store = engine.store();
            let topic_name = topic
                .and_then(|id| store.topic(id))
                .map(|topic| format!("#{} {}", topic.id, topic.display_name()))
                .unwrap_or_else(|| "none".into());
            let project_name = project
                .and_then(|id| store.project(id))
                .map(|project| format!("#{} {}", project.id, project.name))
                .unwrap_or_else(|| "none".into());
            let goals: Vec<_> = store
                .tasks()
                .iter()
                .filter(|task| {
                    topic.is_none_or(|topic| task.topic_id == Some(topic))
                        && task
                            .research
                            .as_ref()
                            .is_some_and(|research| research.kind == ResearchKind::Goal)
                        && !task.archived
                })
                .collect();
            let done = goals.iter().filter(|task| task.stage == Stage::Done).count();
            let in_progress = goals
                .iter()
                .filter(|task| task.stage == Stage::InProgress)
                .count();
            let live: Vec<String> = store
                .runs()
                .iter()
                .filter(|run| matches!(run.status.as_str(), "Queued" | "Running" | "Cancelling"))
                .filter(|run| {
                    topic.is_none_or(|topic| {
                        store
                            .task_topic(run.task_id)
                            .is_some_and(|task_topic| task_topic.id == topic)
                    })
                })
                .take(8)
                .map(|run| format!("#{} {} ({})", run.id, run.task_title, run.status))
                .collect();
            let mut message = format!(
                "Status\nProject: {project_name}\nTopic: {topic_name}\nGoals: {} total, {done} done, {in_progress} in progress",
                goals.len()
            );
            if live.is_empty() {
                message.push_str("\nActive runs: none");
            } else {
                message.push_str("\nActive runs:");
                for line in live {
                    message.push_str("\n- ");
                    message.push_str(&line);
                }
            }
            Ok(message)
        }) {
            Ok(message) => message,
            Err(error) => format!("Status is unavailable: {error}"),
        }
    }

    // -- Menus --------------------------------------------------------------

    fn help_text(&self, chat_id: i64) -> String {
        let project = self
            .active_project(chat_id)
            .map(|id| format!("#{id}"))
            .unwrap_or_else(|| "none".into());
        let topic = self
            .active_topic(chat_id)
            .map(|id| format!("#{id}"))
            .unwrap_or_else(|| "none".into());
        format!(
            "Planning Research bot\n\nActive project: {project}\nActive topic: {topic}\n\nCommands\n/research <question> — start a new Research topic\n/refine <feedback> — refine the active topic understanding\n/confirm — confirm the plan and generate goals\n/approve — approve generated goals\n/start_goals — start the goals in the active topic\n/status — project, topic and run summary\n/projects — switch project\n/topics — switch topic\n/topic <id> — bind this chat to a topic\n/report [run_id] — send the latest report\n/cancel <task_id> — cancel queued or running work\n/retry <task_id> — retry a failed task\n\nPlain text replies refine a topic while its clarification is open; otherwise they start a new topic."
        )
    }

    /// Top-level menu: only `ProjectKind::User` projects, no topics. Each row
    /// opens `project:<id>`, and callback navigation edits this message in place.
    async fn send_projects(&self, chat_id: i64, message_id: Option<i64>) {
        let projects = self.engine_action(|engine| {
            Ok(engine
                .store()
                .projects()
                .iter()
                .filter(|project| project.kind == ProjectKind::User)
                .map(|project| (project.id, project.name.clone()))
                .collect::<Vec<_>>())
        });
        let projects = match projects {
            Ok(projects) => projects,
            Err(error) => {
                self.replace_menu(
                    chat_id,
                    message_id,
                    &format!("Cannot list projects: {error}"),
                    None,
                )
                .await;
                return;
            }
        };
        if projects.is_empty() {
            self.replace_menu(
                chat_id,
                message_id,
                "No projects yet. Send /research <question> to create one.",
                None,
            )
            .await;
            return;
        }
        let mut text = String::from("Projects\nTap a project to open its topics.");
        for (id, name) in projects.iter().take(MAX_PROJECT_BUTTONS) {
            let line = format!("\n• #{id} {}", truncate_chars(name, MAX_LIST_NAME_CHARS));
            if !push_bounded(&mut text, &line, MAX_MESSAGE_CHARS) {
                push_bounded(
                    &mut text,
                    "\n… remaining projects are hidden for length.",
                    MAX_MESSAGE_CHARS,
                );
                break;
            }
        }
        let rows: Vec<Vec<InlineButton>> = projects
            .iter()
            .take(MAX_PROJECT_BUTTONS)
            .map(|(id, name)| {
                vec![button(
                    button_label(&format!("#{id} {name}")),
                    format!("project:{id}"),
                )]
            })
            .collect();
        self.replace_menu(
            chat_id,
            message_id,
            &text,
            Some(InlineKeyboardMarkup::rows(rows)),
        )
        .await;
    }

    /// List one project's topics with status and quick-open buttons. Both
    /// `/project <id>` and the `project:<id>` callback land here so switching
    /// context always reveals the next drill-down step.
    async fn send_project_topics(&self, chat_id: i64, project_id: u64, message_id: Option<i64>) {
        let data = self.engine_action(|engine| {
            let store = engine.store();
            let project = store
                .project(project_id)
                .filter(|project| project.kind == ProjectKind::User)
                .ok_or_else(|| ApiError::not_found("Project not found."))?;
            let topics = store
                .topics()
                .iter()
                .filter(|topic| topic.project_id == project_id && !topic.archived)
                .map(|topic| topic_view(store, topic))
                .collect::<Vec<_>>();
            Ok((project.name.clone(), topics))
        });
        let (name, topics) = match data {
            Ok(data) => data,
            Err(error) => {
                self.replace_menu(
                    chat_id,
                    message_id,
                    &format!("Cannot list topics: {error}"),
                    None,
                )
                .await;
                return;
            }
        };
        let mut text = format!(
            "Active project: #{project_id} {}",
            truncate_chars(&name, MAX_LIST_NAME_CHARS)
        );
        if topics.is_empty() {
            text.push_str("\n\nNo topics yet. Send /research <question> to start one.");
        } else {
            text.push_str("\n\nTopics");
            for (index, topic) in topics.iter().enumerate() {
                if index == MAX_TOPICS_PER_PROJECT_TEXT {
                    let more = topics.len() - index;
                    text.push_str(&format!("\n… {more} more topic(s)."));
                    break;
                }
                text.push_str(&format!(
                    "\n  • #{} {} — {}",
                    topic.id,
                    truncate_chars(&topic.name, MAX_LIST_NAME_CHARS),
                    topic.status_label()
                ));
            }
        }
        let mut rows = Vec::new();
        for topic in topics.iter().take(MAX_TOPICS_PER_PROJECT_BUTTONS) {
            rows.push(vec![button(
                button_label(&format!("#{} {}", topic.id, topic.name)),
                format!("topic:{}", topic.id),
            )]);
        }
        rows.push(vec![button("« Back to Projects", "nav:projects")]);
        self.replace_menu(
            chat_id,
            message_id,
            &text,
            Some(InlineKeyboardMarkup::rows(rows)),
        )
        .await;
    }

    /// Bind the chat to a topic and immediately show its status, publication,
    /// completed reports, and navigation buttons.
    async fn send_topic_overview(&self, chat_id: i64, topic_id: u64, message_id: Option<i64>) {
        let data = self.engine_action(|engine| {
            let store = engine.store();
            let topic = store
                .topic(topic_id)
                .ok_or_else(|| ApiError::not_found("Topic not found."))?;
            let project_name = store
                .project(topic.project_id)
                .map(|project| project.name.clone())
                .unwrap_or_default();
            Ok((topic.project_id, project_name, topic_view(store, topic)))
        });
        let (project_id, project_name, view) = match data {
            Ok(data) => data,
            Err(error) => {
                self.replace_menu(
                    chat_id,
                    message_id,
                    &format!("Cannot open the topic: {error}"),
                    None,
                )
                .await;
                return;
            }
        };
        let mut text = format!(
            "Active topic: #{} {}\nProject: #{project_id} {}\nStatus: {}",
            view.id,
            truncate_chars(&view.name, MAX_LIST_NAME_CHARS),
            truncate_chars(&project_name, MAX_LIST_NAME_CHARS),
            view.status_label()
        );
        text.push_str("\n\nPublication");
        match &view.publication {
            Some(publication) => {
                text.push_str(&format!(
                    "\n- {} — {}",
                    truncate_chars(&publication.title, MAX_LIST_NAME_CHARS),
                    publication.status
                ));
                text.push_str(&format!("\n  {}", publication.url));
            }
            None => text.push_str("\n- Not published yet."),
        }
        text.push_str("\n\nCompleted reports");
        if view.reports.is_empty() {
            text.push_str("\n- None yet.");
            if let Some(status) = &view.latest_status {
                text.push_str(&format!("\nLatest run status: {status}."));
            }
        } else {
            for report in &view.reports {
                text.push_str(&format!(
                    "\n- #{} {}",
                    report.run_id,
                    truncate_chars(&report.title, MAX_LIST_NAME_CHARS)
                ));
            }
            text.push_str("\n\nTap a report button to receive the full report.");
        }
        let mut rows: Vec<Vec<InlineButton>> = view
            .reports
            .iter()
            .map(|report| {
                vec![button(
                    format!("Report #{}", report.run_id),
                    format!("report:{}", report.run_id),
                )]
            })
            .collect();
        rows.push(vec![button(
            "« Back to Topics",
            format!("nav:topics:{project_id}"),
        )]);
        rows.push(vec![button("« Back to Projects", "nav:projects")]);
        self.replace_menu(
            chat_id,
            message_id,
            &text,
            Some(InlineKeyboardMarkup::rows(rows)),
        )
        .await;
    }

    async fn send_topics(&self, chat_id: i64, message_id: Option<i64>) {
        let Some(project) = self.active_project(chat_id) else {
            self.replace_menu(
                chat_id,
                message_id,
                "Choose a project with /projects or /project <id> first.",
                None,
            )
            .await;
            return;
        };
        self.send_project_topics(chat_id, project, message_id).await;
    }

    fn select_project(&self, chat_id: i64, id: u64) -> Result<String, String> {
        let name = self.engine_action(|engine| {
            let project = engine
                .store()
                .project(id)
                .filter(|project| project.kind == ProjectKind::User)
                .ok_or_else(|| ApiError::not_found("Project not found."))?;
            Ok(project.name.clone())
        })?;
        let topic_in_project = {
            let topic = self.active_topic(chat_id);
            let engine = self.lock_engine()?;
            topic.is_none_or(|topic| {
                engine
                    .store()
                    .topic(topic)
                    .is_some_and(|topic| topic.project_id == id)
            })
        };
        let mut state = self.lock_state();
        state.active_projects.insert(chat_id, id);
        if !topic_in_project {
            state.active_topics.remove(&chat_id);
        }
        state.trim();
        let _ = state.save(&self.state_path);
        Ok(name)
    }

    fn select_topic(&self, chat_id: i64, id: u64) -> Result<(u64, String), String> {
        let (project, name) = self.engine_action(|engine| {
            let topic = engine
                .store()
                .topic(id)
                .ok_or_else(|| ApiError::not_found("Topic not found."))?;
            Ok((topic.project_id, topic.display_name()))
        })?;
        self.bind_topic(chat_id, project, id);
        Ok((id, name))
    }

    // -- Milestone delivery -------------------------------------------------

    /// Compare current store state against the last delivered milestone keys
    /// and push only real transitions to bound chats.
    pub async fn notify_milestones(&self) {
        let milestones = match self.snapshot_milestones() {
            Ok(milestones) => milestones,
            Err(error) => {
                tracing::warn!(%error, "cannot scan Telegram milestones");
                return;
            }
        };
        for milestone in milestones {
            if !self.mark_notified(milestone.key()) {
                continue;
            }
            let chats = self.recipient_chats(milestone.topic());
            if chats.is_empty() {
                continue;
            }
            match &milestone {
                Milestone::Understanding {
                    topic,
                    topic_name,
                    summary,
                    questions,
                    ..
                } => {
                    let text = format_understanding(*topic, topic_name, summary, questions);
                    let keyboard = InlineKeyboardMarkup::rows(vec![vec![button(
                        "Confirm Plan",
                        format!("confirm:{topic}"),
                    )]]);
                    for chat_id in chats {
                        match self
                            .send_text_with_keyboard(chat_id, &text, Some(keyboard.clone()))
                            .await
                        {
                            Ok(message_ids) => {
                                self.record_understanding_delivery(chat_id, *topic, &message_ids);
                            }
                            Err(error) => {
                                tracing::warn!(%error, "cannot send Telegram understanding");
                            }
                        }
                    }
                }
                Milestone::Plan {
                    topic,
                    topic_name,
                    goals,
                    ..
                } => {
                    let text = format_plan(*topic, topic_name, goals);
                    let keyboard = InlineKeyboardMarkup::rows(vec![
                        vec![
                            button("Approve & Start", format!("approve_start:{topic}")),
                            button("Approve Only", format!("approve:{topic}")),
                        ],
                        vec![button("Start Goals", format!("start:{topic}"))],
                    ]);
                    for chat_id in chats {
                        let _ = self
                            .send_text_with_keyboard(chat_id, &text, Some(keyboard.clone()))
                            .await;
                        self.clear_pending_clarification(chat_id);
                    }
                }
                Milestone::Run {
                    topic,
                    task_id,
                    run_id,
                    title,
                    status,
                    has_report,
                    retryable,
                    ..
                } => {
                    let text = format_run(*topic, *run_id, title, status, *has_report, *retryable);
                    let mut rows = Vec::new();
                    if *has_report {
                        rows.push(vec![button("Get Report", format!("report:{run_id}"))]);
                    }
                    if *retryable {
                        rows.push(vec![button("Retry", format!("retry:{task_id}"))]);
                    }
                    let keyboard = if rows.is_empty() {
                        None
                    } else {
                        Some(InlineKeyboardMarkup::rows(rows))
                    };
                    for chat_id in chats {
                        let _ = self
                            .send_text_with_keyboard(chat_id, &text, keyboard.clone())
                            .await;
                    }
                }
                Milestone::Publication { topic, url, .. } => {
                    let text = format!("Report published for topic #{topic}:\n{url}");
                    for chat_id in chats {
                        let _ = self.send_text(chat_id, &text, None, None).await;
                    }
                }
            }
        }
    }

    fn mark_notified(&self, key: &str) -> bool {
        let mut state = self.lock_state();
        let inserted = state.last_notified.insert(key.to_string());
        if inserted {
            state.trim();
            let _ = state.save(&self.state_path);
        }
        inserted
    }

    fn recipient_chats(&self, topic: u64) -> Vec<i64> {
        if self.config.notify_all_topics {
            let mut chats: Vec<i64> = self.allowed_chat_ids.iter().copied().collect();
            chats.sort_unstable();
            return chats;
        }
        self.lock_state()
            .topic_chats
            .get(&topic)
            .map(|chats| chats.iter().copied().collect())
            .unwrap_or_default()
    }

    fn snapshot_milestones(&self) -> Result<Vec<Milestone>, String> {
        let engine = self.lock_engine()?;
        Ok(snapshot_milestones(engine.store()))
    }

    // -- Attachments --------------------------------------------------------

    async fn store_attachment(
        &self,
        chat_id: i64,
        file_id: &str,
        name: &str,
    ) -> Result<String, String> {
        let file_path = self
            .api
            .get_file(file_id)
            .await
            .map_err(|error| format!("Telegram getFile failed: {error}"))?;
        let bytes = self
            .api
            .download_file(&file_path)
            .await
            .map_err(|error| format!("Telegram download failed: {error}"))?;
        if bytes.len() as u64 > attachments::MAX_BYTES {
            return Err("Attachment exceeds the 25 MiB limit.".into());
        }
        let sha = attachments::digest(&bytes);
        let (media_type, extension) = attachments::sniff_media_type(&bytes);
        self.attachments
            .write(&sha, &bytes, media_type, extension)
            .map_err(|error| error.error)?;
        tracing::info!(chat_id, name, sha, "stored Telegram attachment");
        Ok(sha)
    }

    // -- Text delivery ------------------------------------------------------

    /// Replace the menu message that triggered a callback in place, falling back
    /// to a fresh message when there is no source message or Telegram rejects
    /// the edit (for example when the content is unchanged or too old).
    async fn replace_menu(
        &self,
        chat_id: i64,
        message_id: Option<i64>,
        text: &str,
        keyboard: Option<InlineKeyboardMarkup>,
    ) {
        if let Some(message_id) = message_id {
            match self
                .api
                .edit_message_text(chat_id, message_id, text, keyboard.clone())
                .await
            {
                Ok(()) => return,
                // Telegram reports this when the menu already shows the target
                // content; there is nothing left to replace.
                Err(error) if error.contains("message is not modified") => return,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        message_id,
                        "cannot edit Telegram menu message; sending a new one"
                    );
                }
            }
        }
        let _ = self.send_text_with_keyboard(chat_id, text, keyboard).await;
    }

    async fn send_text(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: Option<InlineKeyboardMarkup>,
        reply_to: Option<i64>,
    ) -> Result<Vec<i64>, String> {
        let chunks = chunk_text(text, MAX_MESSAGE_CHARS);
        let mut message_ids = Vec::new();
        let count = chunks.len();
        for (index, chunk) in chunks.iter().enumerate() {
            let markup = if index + 1 == count {
                keyboard.clone()
            } else {
                None
            };
            let reply = if index == 0 { reply_to } else { None };
            let message = self.api.send_message(chat_id, chunk, markup, reply).await?;
            message_ids.push(message.message_id);
        }
        Ok(message_ids)
    }

    async fn send_text_with_keyboard(
        &self,
        chat_id: i64,
        text: &str,
        keyboard: Option<InlineKeyboardMarkup>,
    ) -> Result<Vec<i64>, String> {
        self.send_text(chat_id, text, keyboard, None).await
    }
}

fn split_command(text: &str) -> (String, &str) {
    let trimmed = text.trim();
    let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let head = &trimmed[..end];
    let argument = trimmed[end..].trim();
    let head = head.split('@').next().unwrap_or(head).to_ascii_lowercase();
    (head, argument)
}

fn parse_id(value: &str) -> Option<u64> {
    value.trim().parse::<u64>().ok()
}

fn topic_name(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Telegram research");
    let mut name: String = line.chars().take(72).collect();
    if name.is_empty() {
        name = "Telegram research".into();
    }
    name
}

fn join_ids(ids: &[u64]) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let mut truncated: String = value.chars().take(limit).collect();
    truncated.push('…');
    truncated
}

fn button_label(value: &str) -> String {
    truncate_chars(value.trim(), MAX_BUTTON_LABEL_CHARS)
}

/// Append a line only when the final message still fits Telegram's limit. The
/// caller decides how to summarize whatever was clipped.
fn push_bounded(text: &mut String, line: &str, limit: usize) -> bool {
    if text.chars().count() + line.chars().count() > limit {
        return false;
    }
    text.push_str(line);
    true
}

fn attachment_file(message: &TelegramMessage) -> Option<(String, String)> {
    if let Some(document) = &message.document {
        let name = document
            .file_name
            .clone()
            .unwrap_or_else(|| format!("telegram-file-{}", message.message_id));
        return Some((document.file_id.clone(), name));
    }
    message
        .photo
        .iter()
        .max_by_key(|photo| (photo.width * photo.height, photo.file_size.unwrap_or(0)))
        .map(|photo| {
            (
                photo.file_id.clone(),
                format!("photo-{}.jpg", message.message_id),
            )
        })
}

fn snapshot_milestones(store: &Store) -> Vec<Milestone> {
    let mut milestones = Vec::new();
    for topic in store.topics().iter().filter(|topic| !topic.archived) {
        let latest = store
            .research_requests()
            .iter()
            .filter(|request| request.topic_id == Some(topic.id))
            .max_by_key(|request| (request.revision, request.id));
        let Some(request) = latest else {
            continue;
        };
        if let Some(understanding) = request.understanding.as_ref()
            && !request.understanding_confirmed
            && !understanding.summary.trim().is_empty()
        {
            milestones.push(Milestone::Understanding {
                key: format!(
                    "understanding:{}:{}:{}:{}",
                    request.id,
                    request.revision,
                    request.understanding_turns.len(),
                    request.understanding_source_signature
                ),
                topic: topic.id,
                topic_name: topic.display_name(),
                summary: understanding.summary.clone(),
                questions: understanding.questions.clone(),
            });
        }
        if !request.goal_ids.is_empty() {
            let pending = request.goal_ids.iter().any(|id| {
                store
                    .task(*id)
                    .is_some_and(|task| !task.archived && task.stage == Stage::Backlog)
            });
            if pending {
                let goals: Vec<String> = request
                    .goal_ids
                    .iter()
                    .filter_map(|id| {
                        store
                            .task(*id)
                            .filter(|task| !task.archived)
                            .map(|task| task.title.clone())
                    })
                    .collect();
                milestones.push(Milestone::Plan {
                    key: format!(
                        "plan:{}:{}:{}",
                        request.id,
                        request.revision,
                        request.goal_ids.len()
                    ),
                    topic: topic.id,
                    topic_name: topic.display_name(),
                    goals,
                });
            }
        }
    }

    for run in store.runs() {
        if run.planning_owner.is_some() || run.project_plan.is_some() {
            continue;
        }
        if !matches!(
            run.status.as_str(),
            "Succeeded" | "Failed" | "Cancelled" | "Blocked" | "Interrupted" | "Stale"
        ) {
            continue;
        }
        let Some(task) = store.task(run.task_id) else {
            continue;
        };
        if task
            .research
            .as_ref()
            .is_some_and(|research| research.kind == ResearchKind::Goal)
        {
            continue;
        }
        let Some(topic) = store.task_topic(run.task_id) else {
            continue;
        };
        if topic.archived {
            continue;
        }
        let has_report = run.status == "Succeeded" && !run.output.trim().is_empty();
        milestones.push(Milestone::Run {
            key: format!("run:{}:{}", run.id, run.status),
            topic: topic.id,
            task_id: run.task_id,
            run_id: run.id,
            title: if run.task_title.trim().is_empty() {
                task.title.clone()
            } else {
                run.task_title.clone()
            },
            status: run.status.clone(),
            has_report,
            retryable: matches!(
                run.status.as_str(),
                "Failed" | "Blocked" | "Interrupted" | "Stale" | "Cancelled"
            ),
        });
    }

    for publication in store
        .publications()
        .iter()
        .filter(|publication| publication.status == "Online")
    {
        if store
            .topic(publication.topic)
            .is_none_or(|topic| topic.archived)
        {
            continue;
        }
        let url = publication.url();
        if url.trim().is_empty() {
            continue;
        }
        milestones.push(Milestone::Publication {
            key: format!("publication:{}:{}", publication.id, publication.status),
            topic: publication.topic,
            url,
        });
    }
    milestones
}

fn format_understanding(
    topic: u64,
    topic_name: &str,
    summary: &str,
    questions: &[String],
) -> String {
    let mut text = format!("Understanding ready for topic #{topic} — {topic_name}\n\n{summary}");
    if !questions.is_empty() {
        text.push_str("\n\nQuestions:");
        for (index, question) in questions.iter().enumerate() {
            text.push_str(&format!("\n{}. {question}", index + 1));
        }
    }
    text.push_str("\n\nReply with refinements, or tap Confirm Plan when the scope is right.");
    text
}

fn format_plan(topic: u64, topic_name: &str, goals: &[String]) -> String {
    let mut text = format!("Plan ready for topic #{topic} — {topic_name}\n\nGoals:");
    if goals.is_empty() {
        text.push_str("\n- The planner returned no goal titles.");
    } else {
        for (index, goal) in goals.iter().enumerate() {
            text.push_str(&format!("\n{}. {goal}", index + 1));
        }
    }
    text.push_str(
        "\n\nTap Approve & Start to approve and run the goals, or Approve Only to keep them in the backlog.",
    );
    text
}

fn format_run(
    topic: u64,
    run_id: u64,
    title: &str,
    status: &str,
    has_report: bool,
    retryable: bool,
) -> String {
    let heading = if status == "Succeeded" {
        format!("Run succeeded: #{run_id} · {title}")
    } else {
        format!("Run needs attention: #{run_id} · {title}")
    };
    let mut text = format!("{heading}\nTopic #{topic} · status: {status}");
    if has_report {
        text.push_str("\n\nTap Get Report to receive the full output.");
    }
    if retryable {
        text.push_str("\nTap Retry to run this task again.");
    }
    text
}

/// Split on line boundaries where possible so Telegram never rejects a message
/// for exceeding its length cap or cutting through a UTF-8 code point.
pub fn chunk_text(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(1);
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if rest.chars().count() <= limit {
            chunks.push(rest.to_string());
            break;
        }
        let mut end = rest.len().min(limit * 4);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        while rest[..end].chars().count() > limit {
            end -= 1;
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
        }
        if let Some(newline) = rest[..end].rfind('\n') {
            end = newline + 1;
        }
        if end == 0 {
            end = rest.len().min(limit);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
        }
        chunks.push(rest[..end].trim_end().to_string());
        rest = &rest[end..];
    }
    chunks
}

/// Constant-time comparison for the webhook secret.
pub fn secrets_match(expected: &str, provided: &str) -> bool {
    let expected = expected.as_bytes();
    let provided = provided.as_bytes();
    if expected.len() != provided.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in expected.iter().zip(provided) {
        difference |= left ^ right;
    }
    difference == 0
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// Owns the polling and milestone tasks. Dropping it stops both cleanly.
pub struct TelegramWorker {
    stop: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl TelegramWorker {
    pub fn start(bot: Arc<TelegramBot>, mode: TelegramMode) -> Result<Self, String> {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            "Telegram needs a Tokio runtime; start the server inside #[tokio::main].".to_string()
        })?;
        bot.seed_baseline();
        let stop = Arc::new(AtomicBool::new(false));
        let mut tasks = vec![handle.spawn(milestone_loop(bot.clone(), stop.clone()))];
        if mode == TelegramMode::Polling {
            tasks.push(handle.spawn(poll_loop(bot, stop.clone())));
        }
        Ok(Self { stop, tasks })
    }
}

impl Drop for TelegramWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }
}

async fn poll_loop(bot: Arc<TelegramBot>, stop: Arc<AtomicBool>) {
    let mut offset = bot.poll_offset();
    let mut backoff = 1u64;
    while !stop.load(Ordering::SeqCst) {
        match bot.api().get_updates(offset, POLL_TIMEOUT_SECONDS).await {
            Ok(updates) => {
                backoff = 1;
                if updates.is_empty() {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    continue;
                }
                for update in updates {
                    offset = offset.max(update.update_id.saturating_add(1));
                    bot.handle_update(update).await;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Telegram long polling failed");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

async fn milestone_loop(bot: Arc<TelegramBot>, stop: Arc<AtomicBool>) {
    let mut receiver: broadcast::Receiver<ServerEvent> = bot.hub.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
            }
            event = receiver.recv() => {
                match event {
                    Ok(ServerEvent::StorePatched(_)) => bot.notify_milestones().await,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "Telegram milestone stream lagged");
                        bot.notify_milestones().await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_text_respects_the_character_limit() {
        let text = "Line one of the report.\n".repeat(900);
        let chunks = chunk_text(&text, 3_800);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 3_800));
        let rejoined = chunks.join("\n");
        assert_eq!(
            rejoined.replace('\n', ""),
            text.trim_end().replace('\n', "")
        );
    }

    #[test]
    fn chunk_text_never_splits_utf8() {
        let text = "汉".repeat(2_000);
        let chunks = chunk_text(&text, 100);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 100));
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn secrets_compare_without_length_fallback() {
        assert!(secrets_match("fixture-secret", "fixture-secret"));
        assert!(!secrets_match("fixture-secret", "fixture-secret "));
        assert!(!secrets_match("fixture-secret", "fixture-secreT"));
        assert!(!secrets_match("", "anything"));
    }
}

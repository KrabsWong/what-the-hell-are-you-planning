//! End-to-end Telegram Bot flow against the real engine, scheduler, and SQLite.
//!
//! The transport is a deterministic in-memory Bot API mock, so the test never
//! touches the network but still exercises polling, callbacks, milestone pushes,
//! persistence, and report documents.

mod common;
use common::MockCloudflare;
use futures_util::Future;
use planning_server::{
    InlineKeyboardMarkup, ServerConfig, ServerRuntime, TelegramApi, TelegramCallbackQuery,
    TelegramChat, TelegramFile, TelegramMessage, TelegramPhotoSize, TelegramUpdate, TelegramUser,
    config::{TelegramConfig, TelegramMode},
    telegram::BoxFuture,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

const ALLOWED_CHAT: i64 = 42;
const BLOCKED_CHAT: i64 = 999;

const FAKE_AGENT: &str = r####"#!/usr/bin/env python3
import json
import sys

args = sys.argv[1:]
if "--version" in args:
    print("fixture-opencode 1.0")
    sys.exit(0)
if args[:2] == ["models", "--standalone"] or "models" in args:
    print("fixture/model")
    sys.exit(0)
if "login" in args:
    print("Logged in")
    sys.exit(0)

prompt = args[-1] if args else ""
if "clarifying ONE saved research request" in prompt:
    if "Focus only on H100" in prompt:
        payload = {
            "summary": "Scope limited to H100 and B200 spot pricing.",
            "questions": [],
        }
    else:
        payload = {
            "summary": "Clarify the pricing scope before planning the research.",
            "questions": ["Should the research cover H100 and B200 spot rates only?"],
        }
elif '"topic_name"' in prompt:
    payload = {
        "topic_name": "Telegram fixture research",
        "brief": {
            "objective": "Answer the Telegram fixture question",
            "deliverable": "A sourced report",
            "scope": "Fixture scope",
            "assumptions": ["Fixture assumption"],
            "facts_to_verify": ["Fixture fact"],
        },
        "goals": [{
            "title": "Telegram fixture goal",
            "brief": "Collect, analyze and report.",
            "tasks": [
                {"title": "Collect evidence", "instructions": "Collect one source.", "kind": "collect", "depends_on": []},
                {"title": "Analyze evidence", "instructions": "Analyze the source.", "kind": "analyze", "depends_on": [0]},
                {"title": "Write final report", "instructions": "Write the final report.", "kind": "advise", "depends_on": [1]},
            ],
        }],
    }
else:
    report = "## Findings\n\n" + ("Fixture telegram evidence supports the requested answer. " * 180)
    payload = {
        "status": "complete",
        "blocker": None,
        "report": report,
        "sources": [{
            "title": "Fixture source",
            "url": "https://example.com/telegram-fixture",
            "published_at": "unknown",
        }],
    }

print(json.dumps({
    "sessionID": "ses_fixture",
    "type": "text",
    "part": {"text": json.dumps(payload)},
}))
sys.stdout.flush()
"####;

#[derive(Clone, Debug)]
struct SentMessage {
    message_id: i64,
    chat_id: i64,
    text: String,
    keyboard: Option<Value>,
}

#[derive(Clone, Debug)]
struct EditedMessage {
    chat_id: i64,
    message_id: i64,
    text: String,
    keyboard: Option<Value>,
}

#[derive(Clone, Debug)]
struct SentDocument {
    chat_id: i64,
    file_name: String,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct MockTelegramApi {
    updates: Mutex<VecDeque<TelegramUpdate>>,
    sent: Mutex<Vec<SentMessage>>,
    documents: Mutex<Vec<SentDocument>>,
    edits: Mutex<Vec<EditedMessage>>,
    answered: Mutex<Vec<String>>,
    next_message_id: AtomicI64,
    next_update_id: AtomicI64,
}

impl MockTelegramApi {
    fn push_text(&self, chat_id: i64, text: &str) {
        let update_id = self.next_update_id.fetch_add(1, Ordering::SeqCst) + 1;
        self.updates.lock().unwrap().push_back(TelegramUpdate {
            update_id,
            message: Some(TelegramMessage {
                message_id: update_id,
                chat: TelegramChat { id: chat_id },
                from: Some(TelegramUser { id: chat_id }),
                text: Some(text.to_string()),
                caption: None,
                document: None,
                photo: vec![],
                reply_to_message: None,
            }),
            callback_query: None,
        });
    }

    fn push_callback(&self, chat_id: i64, data: &str) -> i64 {
        let update_id = self.next_update_id.fetch_add(1, Ordering::SeqCst) + 1;
        let message_id = update_id;
        self.updates.lock().unwrap().push_back(TelegramUpdate {
            update_id,
            message: None,
            callback_query: Some(TelegramCallbackQuery {
                id: format!("callback-{update_id}"),
                from: Some(TelegramUser { id: chat_id }),
                message: Some(Box::new(TelegramMessage {
                    message_id,
                    chat: TelegramChat { id: chat_id },
                    from: None,
                    text: None,
                    caption: None,
                    document: None,
                    photo: vec![],
                    reply_to_message: None,
                })),
                data: Some(data.to_string()),
            }),
        });
        message_id
    }

    fn sent(&self) -> Vec<SentMessage> {
        self.sent.lock().unwrap().clone()
    }

    fn edits(&self) -> Vec<EditedMessage> {
        self.edits.lock().unwrap().clone()
    }

    fn documents(&self) -> Vec<SentDocument> {
        self.documents.lock().unwrap().clone()
    }
}

fn boxed<'a, T: Send + 'a>(future: impl Future<Output = T> + Send + 'a) -> BoxFuture<'a, T> {
    Pin::from(Box::new(future))
}

impl TelegramApi for MockTelegramApi {
    fn get_updates<'a>(
        &'a self,
        _offset: i64,
        _timeout_seconds: u64,
    ) -> BoxFuture<'a, Result<Vec<TelegramUpdate>, String>> {
        boxed(async move {
            let mut updates = self.updates.lock().unwrap();
            Ok(updates.drain(..).collect())
        })
    }

    fn send_message<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        keyboard: Option<InlineKeyboardMarkup>,
        _reply_to: Option<i64>,
    ) -> BoxFuture<'a, Result<TelegramMessage, String>> {
        boxed(async move {
            let message_id = self.next_message_id.fetch_add(1, Ordering::SeqCst) + 1;
            self.sent.lock().unwrap().push(SentMessage {
                message_id,
                chat_id,
                text: text.to_string(),
                keyboard: keyboard
                    .as_ref()
                    .map(|keyboard| serde_json::to_value(keyboard).unwrap()),
            });
            Ok(TelegramMessage {
                message_id,
                chat: TelegramChat { id: chat_id },
                from: None,
                text: Some(text.to_string()),
                caption: None,
                document: None,
                photo: vec![],
                reply_to_message: None,
            })
        })
    }

    fn edit_message_text<'a>(
        &'a self,
        chat_id: i64,
        message_id: i64,
        text: &'a str,
        keyboard: Option<InlineKeyboardMarkup>,
    ) -> BoxFuture<'a, Result<(), String>> {
        boxed(async move {
            self.edits.lock().unwrap().push(EditedMessage {
                chat_id,
                message_id,
                text: text.to_string(),
                keyboard: keyboard
                    .as_ref()
                    .map(|keyboard| serde_json::to_value(keyboard).unwrap()),
            });
            Ok(())
        })
    }

    fn answer_callback_query<'a>(
        &'a self,
        callback_id: &'a str,
        text: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), String>> {
        boxed(async move {
            self.answered
                .lock()
                .unwrap()
                .push(format!("{callback_id}:{}", text.unwrap_or_default()));
            Ok(())
        })
    }

    fn send_document<'a>(
        &'a self,
        chat_id: i64,
        file_name: &'a str,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<TelegramMessage, String>> {
        boxed(async move {
            self.documents.lock().unwrap().push(SentDocument {
                chat_id,
                file_name: file_name.to_string(),
                bytes,
            });
            let message_id = self.next_message_id.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(TelegramMessage {
                message_id,
                chat: TelegramChat { id: chat_id },
                from: None,
                text: None,
                caption: None,
                document: Some(TelegramFile {
                    file_id: "fixture-doc".into(),
                    file_name: Some(file_name.to_string()),
                }),
                photo: vec![],
                reply_to_message: None,
            })
        })
    }

    fn get_file<'a>(&'a self, _file_id: &'a str) -> BoxFuture<'a, Result<String, String>> {
        boxed(async move { Ok("files/fixture.txt".into()) })
    }

    fn download_file<'a>(&'a self, _file_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        boxed(async move { Ok(b"fixture telegram attachment".to_vec()) })
    }
}

struct Harness {
    _dir: TempDir,
    _worker: MockCloudflare,
    config: ServerConfig,
    token: String,
    client: reqwest::Client,
    mock: Arc<MockTelegramApi>,
    runtime: Option<ServerRuntime>,
    server: Option<tokio::task::JoinHandle<()>>,
    address: Option<std::net::SocketAddr>,
}

impl Harness {
    fn new(mock: Arc<MockTelegramApi>) -> Self {
        Self::with_mode(mock, TelegramMode::Polling)
    }

    fn with_mode(mock: Arc<MockTelegramApi>, mode: TelegramMode) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-opencode");
        std::fs::write(&script, FAKE_AGENT).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let worker = MockCloudflare::start();
        let cloudflare = worker.cloudflare_config();
        let token = format!("fixture-token-{}", unique_sequence());
        let config = ServerConfig {
            listen_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().join("data"),
            auth_token_env: "PLANNING_TEST_TOKEN_UNUSED".into(),
            browser_enabled: false,
            opencode_path: script.to_string_lossy().into_owned(),
            codex_path: script.to_string_lossy().into_owned(),
            max_concurrent_runs: 1,
            default_model: Some("fixture/model".into()),
            default_agent: Some("OpenCode".into()),
            auth_token_value: Some(token.clone()),
            telegram: TelegramConfig {
                enabled: true,
                mode,
                bot_token_env: "PLANNING_TEST_TELEGRAM_TOKEN".into(),
                webhook_secret_env: "PLANNING_TEST_TELEGRAM_SECRET".into(),
                allowed_chat_ids: vec![ALLOWED_CHAT],
                default_project_name: "Telegram Research".into(),
                notify_all_topics: false,
                api_base_url: "http://127.0.0.1:9".into(),
                bot_token_value: Some("fixture-bot-token".into()),
                webhook_secret_value: Some("fixture-webhook-secret".into()),
            },
            attachment_cache_max_bytes: None,
            cloudflare,
        };
        Self {
            _dir: dir,
            _worker: worker,
            config,
            token,
            client: reqwest::Client::new(),
            mock,
            runtime: None,
            server: None,
            address: None,
        }
    }

    async fn start(&mut self) {
        let runtime =
            ServerRuntime::boot_with_telegram_api(self.config.clone(), Some(self.mock.clone()))
                .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = runtime.router();
        self.server = Some(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }));
        self.runtime = Some(runtime);
        self.address = Some(address);
    }

    async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        self.runtime.take();
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.address.unwrap(), path)
    }

    fn state_path(&self) -> PathBuf {
        self.config.data_dir.join("telegram-state.json")
    }

    async fn bootstrap(&self) -> Value {
        let response = self
            .client
            .get(self.url("/v1/bootstrap"))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        response.json().await.unwrap()
    }

    async fn wait_for_message<F>(&self, label: &str, mut ready: F) -> SentMessage
    where
        F: FnMut(&SentMessage) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(message) = self.mock.sent().into_iter().find(|message| ready(message)) {
                return message;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {label}; messages: {:?}",
                    self.mock.sent()
                );
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    async fn wait_for_document<F>(&self, label: &str, mut ready: F) -> SentDocument
    where
        F: FnMut(&SentDocument) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(document) = self
                .mock
                .documents()
                .into_iter()
                .find(|document| ready(document))
            {
                return document;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {label}; documents: {:?}",
                    self.mock.documents()
                );
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    async fn wait_for_edit<F>(&self, label: &str, mut ready: F) -> EditedMessage
    where
        F: FnMut(&EditedMessage) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(edit) = self.mock.edits().into_iter().find(|edit| ready(edit)) {
                return edit;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {label}; edits: {:?}",
                    self.mock.edits()
                );
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }

    async fn wait_for_document_count(&self, label: &str, minimum: usize) -> Vec<SentDocument> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let documents = self.mock.documents();
            if documents.len() >= minimum {
                return documents;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("timed out waiting for {label}; documents: {documents:?}");
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
}

fn unique_sequence() -> u64 {
    use std::sync::atomic::AtomicU64;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    nanos ^ NEXT.fetch_add(1, Ordering::Relaxed)
}

fn table_rows<'a>(snapshot: &'a Value, table: &str) -> &'a [Value] {
    snapshot
        .get("snapshot")
        .unwrap_or(snapshot)
        .get(table)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn callback_for(message: &SentMessage, prefix: &str) -> Option<String> {
    callbacks(message)
        .into_iter()
        .find(|data| data.starts_with(prefix))
}

fn callbacks(message: &SentMessage) -> Vec<String> {
    keyboard_callbacks(&message.keyboard)
}

fn edit_callbacks(edit: &EditedMessage) -> Vec<String> {
    keyboard_callbacks(&edit.keyboard)
}

fn keyboard_callbacks(keyboard: &Option<Value>) -> Vec<String> {
    keyboard
        .as_ref()
        .and_then(|keyboard| keyboard["inline_keyboard"].as_array())
        .map(|rows| {
            rows.iter()
                .flat_map(|row| row.as_array().into_iter().flatten())
                .filter_map(|button| button["callback_data"].as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn seed_publication(harness: &Harness, topic_id: u64) -> String {
    let runtime = harness.runtime.as_ref().unwrap();
    let publication = planning_core::report_publish::Publication {
        id: "fixture-telegram-report".into(),
        topic: topic_id,
        fingerprint: "fixture-fingerprint".into(),
        config: planning_core::report_publish::PublishingConfig {
            repository: "fixture/reports".into(),
            branch: "main".into(),
            base_url: "https://report.example.test".into(),
            automatic: false,
        },
        title: "Telegram fixture report".into(),
        markdown: "# Telegram fixture report".into(),
        status: "Online".into(),
        commit: Some("fixture-commit".into()),
        message: String::new(),
        path_prefix: String::new(),
    };
    let url = publication.url();
    runtime
        .state
        .engine
        .lock()
        .unwrap()
        .seed_publication(&runtime.state.hub, publication)
        .unwrap();
    url
}

#[tokio::test]
async fn telegram_bot_drives_research_and_survives_restart() {
    let mock = Arc::new(MockTelegramApi::default());
    let mut harness = Harness::new(mock.clone());
    harness.start().await;

    // 1. Strict allowlist: an unknown chat never touches the store.
    let before = harness.bootstrap().await;
    assert_eq!(before["server_capabilities"]["telegram_enabled"], true);
    let projects_before = table_rows(&before, "projects").len();
    let topics_before = table_rows(&before, "topics").len();
    mock.push_text(BLOCKED_CHAT, "/research Analyze restricted pricing");
    // Queue an allowed update behind it: processing order proves the blocked
    // update was already handled when the help reply arrives.
    mock.push_text(ALLOWED_CHAT, "/help");
    harness
        .wait_for_message("allowlisted help reply", |message| {
            message.chat_id == ALLOWED_CHAT && message.text.contains("Planning Research bot")
        })
        .await;
    assert!(
        mock.sent()
            .iter()
            .all(|message| message.chat_id != BLOCKED_CHAT),
        "blocked chat must receive no reply"
    );
    let after_blocked = harness.bootstrap().await;
    assert_eq!(
        table_rows(&after_blocked, "projects").len(),
        projects_before
    );
    assert_eq!(table_rows(&after_blocked, "topics").len(), topics_before);

    // 2. Start research from chat-first text.
    mock.push_text(ALLOWED_CHAT, "/research Analyze Q4 cloud GPU spot pricing");
    let understanding = harness
        .wait_for_message("understanding milestone", |message| {
            message.text.contains("Understanding ready")
        })
        .await;
    let confirm_callback = callback_for(&understanding, "confirm:")
        .expect("understanding message carries a Confirm Plan button");
    let topic_id = confirm_callback
        .strip_prefix("confirm:")
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(understanding.text.contains("H100 and B200"));
    assert!(
        harness
            .wait_for_message("start acknowledgement", |message| {
                message.text.contains("Started understanding for topic")
            })
            .await
            .text
            .contains(&format!("#{topic_id}"))
    );

    // 3. Plain text while a clarification is open routes to refine_topic.
    mock.push_text(ALLOWED_CHAT, "Focus only on H100 and B200 spot rates.");
    harness
        .wait_for_message("refine acknowledgement", |message| {
            message.text.contains("Refining topic")
        })
        .await;
    harness
        .wait_for_message("refined understanding", |message| {
            message.text.contains("Understanding ready")
                && message.message_id > understanding.message_id
        })
        .await;

    // 4. Inline callback confirms the plan and generates approved goals.
    mock.push_callback(ALLOWED_CHAT, &confirm_callback);
    let plan = harness
        .wait_for_message("plan milestone", |message| {
            message.text.contains("Plan ready")
        })
        .await;
    let start_callback = callback_for(&plan, "approve_start:")
        .expect("plan message carries an Approve & Start button");
    assert!(plan.text.contains("Telegram fixture goal"));

    // 5. Approve & Start drives the scheduler to completion.
    mock.push_callback(ALLOWED_CHAT, &start_callback);
    let completion = harness
        .wait_for_message("advisor completion", |message| {
            message.text.contains("Run succeeded") && message.text.contains("Write final report")
        })
        .await;
    let report_callback =
        callback_for(&completion, "report:").expect("completion carries a Get Report button");
    let report_run = report_callback
        .strip_prefix("report:")
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(mock.answered.lock().unwrap().iter().any(|entry| {
        entry == "Done"
            || entry.starts_with("callback-")
                && (entry.ends_with(":Done") || entry.ends_with(":Report sent."))
    }));

    // 6. /report with the run id uploads the long Markdown report.
    mock.push_text(ALLOWED_CHAT, &format!("/report {report_run}"));
    let document = harness
        .wait_for_document("report document", |document| {
            document.file_name == format!("report-{report_run}.md")
        })
        .await;
    assert_eq!(document.chat_id, ALLOWED_CHAT);
    assert!(String::from_utf8_lossy(&document.bytes).contains("Fixture telegram evidence"));

    // 7. `/projects` lists only projects: no topics inline, project buttons only.
    let publication_url = seed_publication(&harness, topic_id);
    mock.push_text(ALLOWED_CHAT, "/projects");
    let projects = harness
        .wait_for_message("projects listing", |message| {
            message.text.contains("Projects")
                && callbacks(message)
                    .iter()
                    .any(|data| data.starts_with("project:"))
        })
        .await;
    let snapshot = harness.bootstrap().await;
    let project_id = table_rows(&snapshot, "topics")
        .iter()
        .find(|row| row["id"].as_u64() == Some(topic_id))
        .and_then(|row| row["project_id"].as_u64())
        .expect("the topic belongs to a project");
    let project_callback = format!("project:{project_id}");
    assert!(
        callbacks(&projects).contains(&project_callback),
        "projects message is missing the topic's project button: {projects:?}"
    );
    assert!(
        !projects.text.contains("Analyze Q4 cloud GPU spot pricing"),
        "topics must not be listed in /projects: {projects:?}"
    );
    assert!(
        !callbacks(&projects)
            .iter()
            .any(|data| data.starts_with("topic:")),
        "/projects must only expose project buttons: {projects:?}"
    );

    // 8. Tapping a project edits the menu in place to show its topics.
    let project_message_id = mock.push_callback(ALLOWED_CHAT, &project_callback);
    let project_edit = harness
        .wait_for_edit("project topics edit", |edit| {
            edit.message_id == project_message_id
        })
        .await;
    assert_eq!(project_edit.chat_id, ALLOWED_CHAT);
    assert!(
        project_edit.text.contains("Telegram Research"),
        "project name missing from {project_edit:?}"
    );
    let project_keyboard = serde_json::to_string(&project_edit.keyboard).unwrap();
    assert!(
        project_keyboard.contains("Analyze Q4 cloud GPU spo"),
        "topic title missing from project buttons: {project_edit:?}"
    );
    let project_buttons = edit_callbacks(&project_edit);
    assert!(
        project_buttons
            .iter()
            .any(|data| data == &format!("topic:{topic_id}")),
        "topic button missing from {project_edit:?}"
    );
    assert!(
        project_buttons.iter().any(|data| data == "nav:projects"),
        "back-to-projects button missing from {project_edit:?}"
    );

    // 9. Tapping a topic edits the menu in place to show reports and both back buttons.
    let topic_message_id = mock.push_callback(ALLOWED_CHAT, &format!("topic:{topic_id}"));
    let overview = harness
        .wait_for_edit("topic overview edit", |edit| {
            edit.message_id == topic_message_id
        })
        .await;
    assert!(overview.text.contains("Analyze Q4 cloud GPU spot pricing"));
    assert!(overview.text.contains("Online"));
    assert!(overview.text.contains(&publication_url));
    let overview_keyboard = serde_json::to_string(&overview.keyboard).unwrap();
    assert!(
        overview_keyboard.contains(&format!("#{report_run} ")),
        "titled report button missing from {overview:?}"
    );
    let overview_buttons = edit_callbacks(&overview);
    assert!(
        overview_buttons
            .iter()
            .any(|data| data == &format!("report:{report_run}")),
        "report button missing from {overview:?}"
    );
    assert!(
        overview_buttons
            .iter()
            .any(|data| data == &format!("nav:topics:{project_id}")),
        "back-to-topics button missing from {overview:?}"
    );
    assert!(
        overview_buttons.iter().any(|data| data == "nav:projects"),
        "back-to-projects button missing from {overview:?}"
    );

    // 10. `nav:topics` edits back to the topics list, then `nav:projects` back to projects.
    let back_topics_id = mock.push_callback(ALLOWED_CHAT, &format!("nav:topics:{project_id}"));
    let back_topics = harness
        .wait_for_edit("back to topics edit", |edit| {
            edit.message_id == back_topics_id
        })
        .await;
    assert!(back_topics.text.contains("Tap a topic below:"));
    assert!(
        edit_callbacks(&back_topics)
            .iter()
            .any(|data| data == &format!("topic:{topic_id}")),
        "topic button missing after back-to-topics: {back_topics:?}"
    );
    assert!(
        edit_callbacks(&back_topics)
            .iter()
            .any(|data| data == "nav:projects"),
        "back-to-projects button missing after back-to-topics: {back_topics:?}"
    );

    let back_projects_id = mock.push_callback(ALLOWED_CHAT, "nav:projects");
    let back_projects = harness
        .wait_for_edit("back to projects edit", |edit| {
            edit.message_id == back_projects_id
        })
        .await;
    assert!(back_projects.text.contains("Projects"));
    assert!(
        !back_projects
            .text
            .contains("Analyze Q4 cloud GPU spot pricing")
    );
    assert!(
        edit_callbacks(&back_projects)
            .iter()
            .any(|data| data == &format!("project:{project_id}")),
        "project button missing after back-to-projects: {back_projects:?}"
    );
    assert!(
        !edit_callbacks(&back_projects)
            .iter()
            .any(|data| data.starts_with("topic:")),
        "projects menu must not expose topic buttons: {back_projects:?}"
    );

    // 11. Opening the report sends the delivery URL and a back-to-topic button.
    let documents_before = mock.documents().len();
    mock.push_callback(ALLOWED_CHAT, &format!("report:{report_run}"));
    let delivery = harness
        .wait_for_message("report delivery header", |message| {
            message.text.contains("Publication:") && message.text.contains(&publication_url)
        })
        .await;
    assert!(
        delivery
            .text
            .contains(&format!("Report for run #{report_run}"))
    );
    assert!(delivery.text.contains("Telegram fixture report"));
    assert!(
        callbacks(&delivery)
            .iter()
            .any(|data| data == &format!("topic:{topic_id}")),
        "report delivery is missing a back-to-topic button: {delivery:?}"
    );
    let documents = harness
        .wait_for_document_count("report document after callback", documents_before + 1)
        .await;
    let last_document = documents.last().expect("report document");
    assert_eq!(last_document.file_name, format!("report-{report_run}.md"));
    assert!(String::from_utf8_lossy(&last_document.bytes).contains("Fixture telegram evidence"));

    // 12. Chat-to-topic bindings survive a restart.
    let before_restart = harness.bootstrap().await;
    assert!(
        table_rows(&before_restart, "topics")
            .iter()
            .any(|row| row["id"].as_u64() == Some(topic_id))
    );
    harness.stop().await;

    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(harness.state_path()).unwrap()).unwrap();
    assert_eq!(state["active_topics"][ALLOWED_CHAT.to_string()], topic_id);
    assert!(
        state["topic_chats"][topic_id.to_string()]
            .as_array()
            .unwrap()
            .contains(&Value::from(ALLOWED_CHAT))
    );

    let restarted_mock = Arc::new(MockTelegramApi::default());
    harness.mock = restarted_mock.clone();
    harness.start().await;
    restarted_mock.push_text(ALLOWED_CHAT, "/status");
    let status = harness
        .wait_for_message("post-restart status", |message| {
            message.text.starts_with("Status")
        })
        .await;
    assert!(
        status.text.contains(&format!("Topic: #{topic_id}")),
        "restored active topic missing from {status:?}"
    );
}

#[tokio::test]
async fn telegram_webhook_requires_the_secret_and_dispatches_updates() {
    let mock = Arc::new(MockTelegramApi::default());
    let mut harness = Harness::with_mode(mock.clone(), TelegramMode::Webhook);
    harness.start().await;

    let update = serde_json::json!({
        "update_id": 1,
        "message": {
            "message_id": 1,
            "chat": { "id": ALLOWED_CHAT },
            "from": { "id": ALLOWED_CHAT },
            "text": "/research Webhook fixture check",
        }
    });
    let webhook = harness.url("/v1/telegram/webhook");

    let missing = harness
        .client
        .post(&webhook)
        .json(&update)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::UNAUTHORIZED);

    let wrong = harness
        .client
        .post(&webhook)
        .header("X-Telegram-Bot-Api-Secret-Token", "wrong-secret")
        .json(&update)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);

    let accepted = harness
        .client
        .post(&webhook)
        .header("X-Telegram-Bot-Api-Secret-Token", "fixture-webhook-secret")
        .json(&update)
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), reqwest::StatusCode::OK);
    let body: Value = accepted.json().await.unwrap();
    assert_eq!(body["ok"], true);

    harness
        .wait_for_message("webhook understanding milestone", |message| {
            message.text.contains("Understanding ready")
        })
        .await;
    harness.stop().await;
}

#[tokio::test]
async fn telegram_attachment_is_stored_without_creating_a_topic() {
    let mock = Arc::new(MockTelegramApi::default());
    let mut harness = Harness::new(mock.clone());
    harness.start().await;

    // Store a document without a caption; it is acknowledged but creates no topic.
    mock.updates.lock().unwrap().push_back(TelegramUpdate {
        update_id: 1,
        message: Some(TelegramMessage {
            message_id: 1,
            chat: TelegramChat { id: ALLOWED_CHAT },
            from: Some(TelegramUser { id: ALLOWED_CHAT }),
            text: None,
            caption: None,
            document: Some(TelegramFile {
                file_id: "fixture-file".into(),
                file_name: Some("evidence.txt".into()),
            }),
            photo: vec![
                TelegramPhotoSize {
                    file_id: "small".into(),
                    file_size: Some(10),
                    width: 10,
                    height: 10,
                },
                TelegramPhotoSize {
                    file_id: "large".into(),
                    file_size: Some(100),
                    width: 100,
                    height: 100,
                },
            ],
            reply_to_message: None,
        }),
        callback_query: None,
    });
    harness
        .wait_for_message("attachment acknowledgement", |message| {
            message.text.contains("Attachment stored: evidence.txt")
        })
        .await;
    let sha = planning_server::attachments::digest(b"fixture telegram attachment");
    assert!(
        harness
            .config
            .data_dir
            .join("attachments")
            .join(sha)
            .is_file()
    );
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(harness.state_path()).unwrap()).unwrap();
    assert!(state["topic_chats"].as_object().unwrap().is_empty());
    harness.stop().await;
}

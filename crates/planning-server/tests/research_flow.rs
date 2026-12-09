//! End-to-end Research flow against the real router, scheduler, and SQLite v4.

mod common;
use common::MockCloudflare;
use futures_util::{SinkExt, StreamExt};
use planning_server::{ServerConfig, ServerRuntime};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const FAKE_AGENT: &str = r####"#!/usr/bin/env python3
import json
import os
import pathlib
import sys
import time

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

marker = pathlib.Path(__file__).with_name("slow.flag")
if marker.exists():
    time.sleep(60)

prompt = args[-1] if args else ""
if "clarifying ONE saved research request" in prompt:
    payload = {
        "summary": "Answer the question with primary evidence within the stated scope.",
        "questions": [],
    }
elif '"topic_name"' in prompt:
    payload = {
        "topic_name": "Fixture research",
        "brief": {
            "objective": "Answer the fixture question",
            "deliverable": "A short sourced report",
            "scope": "Fixture scope",
            "assumptions": ["Fixture assumption"],
            "facts_to_verify": ["Fixture fact"],
        },
        "goals": [{
            "title": "Fixture goal",
            "brief": "Collect, analyze and report.",
            "tasks": [
                {"title": "Collect evidence", "instructions": "Collect one source.", "kind": "collect", "depends_on": []},
                {"title": "Analyze evidence", "instructions": "Analyze the source.", "kind": "analyze", "depends_on": [0]},
                {"title": "Write final report", "instructions": "Write the final report.", "kind": "advise", "depends_on": [1]},
            ],
        }],
    }
elif "FINAL RESPONSE CONTRACT" in prompt:
    payload = {
        "status": "complete",
        "blocker": None,
        "report": "## Findings\n\nFixture evidence supports the requested answer.",
        "sources": [{
            "title": "Fixture source",
            "url": "https://example.com/fixture",
            "published_at": "unknown",
        }],
    }
else:
    payload = {
        "status": "complete",
        "blocker": None,
        "report": "## Fixture\n\nDone.",
        "sources": [{
            "title": "Fixture source",
            "url": "https://example.com/fixture",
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

struct Harness {
    _dir: TempDir,
    _worker: MockCloudflare,
    config: ServerConfig,
    token: String,
    client: reqwest::Client,
    runtime: Option<ServerRuntime>,
    server: Option<tokio::task::JoinHandle<()>>,
    address: Option<SocketAddr>,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-opencode");
        std::fs::write(&script, FAKE_AGENT).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let token_env = format!(
            "PLANNING_TEST_TOKEN_{}_{}",
            std::process::id(),
            unique_sequence()
        );
        let worker = MockCloudflare::start();
        let cloudflare = worker.cloudflare_config();
        let token = format!("fixture-token-{}", unique_sequence());
        let config = ServerConfig {
            listen_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().join("data"),
            auth_token_env: token_env,
            browser_enabled: false,
            opencode_path: script.to_string_lossy().into_owned(),
            codex_path: script.to_string_lossy().into_owned(),
            max_concurrent_runs: 1,
            default_model: Some("fixture/model".into()),
            default_agent: Some("OpenCode".into()),
            auth_token_value: Some(token.clone()),
            telegram: Default::default(),
            attachment_cache_max_bytes: None,
            cloudflare,
        };
        Self {
            _dir: dir,
            _worker: worker,
            config,
            token,
            client: reqwest::Client::new(),
            runtime: None,
            server: None,
            address: None,
        }
    }

    async fn start(&mut self) {
        let runtime = ServerRuntime::boot(self.config.clone()).unwrap();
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

    fn slow_marker(&self) -> PathBuf {
        self._dir.path().join("slow.flag")
    }

    fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{}", self.address.unwrap(), path)
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.client
            .get(self.url(path))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
    }

    async fn get_json(&self, path: &str) -> Value {
        let response = self.get(path).await;
        assert!(
            response.status().is_success(),
            "GET {path} failed: {}",
            response.status()
        );
        response.json().await.unwrap()
    }

    async fn post_json(&self, path: &str, body: Value) -> Value {
        self.post_json_with_key(path, body, None).await
    }

    async fn post_json_with_key(&self, path: &str, body: Value, key: Option<&str>) -> Value {
        let mut request = self
            .client
            .post(self.url(path))
            .bearer_auth(&self.token)
            .json(&body);
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        let response = request.send().await.unwrap();
        assert!(
            response.status().is_success(),
            "POST {path} failed: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        );
        response.json().await.unwrap()
    }

    async fn bootstrap(&self) -> Value {
        self.get_json("/v1/bootstrap").await
    }

    async fn wait_for<F>(&self, label: &str, mut ready: F) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        loop {
            let snapshot = self.bootstrap().await;
            if ready(&snapshot) {
                return snapshot;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("timed out waiting for {label}: {snapshot}");
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
}

fn unique_sequence() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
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

fn payload(row: &Value) -> Value {
    row.get("payload")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null)
}

fn find_request(snapshot: &Value) -> Option<Value> {
    table_rows(snapshot, "research_requests")
        .iter()
        .find(|row| payload(row).get("understanding").is_some())
        .map(payload)
}

fn find_goal(snapshot: &Value) -> Option<Value> {
    table_rows(snapshot, "tasks")
        .iter()
        .map(payload)
        .find(|task| task["research"]["kind"] == "goal")
}

fn find_step(snapshot: &Value, kind: &str) -> Option<Value> {
    table_rows(snapshot, "tasks")
        .iter()
        .map(payload)
        .find(|task| task["research"]["kind"] == kind)
}

#[tokio::test]
async fn research_flow_streams_persists_and_survives_restart() {
    let mut harness = Harness::new();
    harness.start().await;

    let health = harness
        .client
        .get(harness.url("/v1/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let health: Value = health.json().await.unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["browser_enabled"], false);

    let unauthorized = harness
        .client
        .get(harness.url("/v1/bootstrap"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let unauthorized: Value = unauthorized.json().await.unwrap();
    assert!(unauthorized.get("error").is_some());
    assert!(unauthorized.get("code").is_some());

    let bootstrap = harness.bootstrap().await;
    let initial_rev = bootstrap["server_rev"].as_u64().unwrap();

    // Guard failures use the machine-readable error envelope.
    let invalid_project = harness
        .client
        .post(harness.url("/v1/projects"))
        .bearer_auth(&harness.token)
        .json(&json!({"name": "  "}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_project.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let invalid_body: Value = invalid_project.json().await.unwrap();
    assert_eq!(invalid_body["code"], "validation_failed");

    // Full project/topic CRUD on a throwaway server-managed project.
    let scratch = harness
        .post_json("/v1/projects", json!({"name": "Scratch project"}))
        .await;
    let scratch_id = scratch["result"]["project_id"].as_u64().unwrap();
    let scratch_dir = scratch["result"]["directory"].as_str().unwrap().to_string();
    let patched = harness
        .client
        .patch(harness.url(&format!("/v1/projects/{scratch_id}")))
        .bearer_auth(&harness.token)
        .json(&json!({"name": "Scratch renamed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), StatusCode::OK);
    let scratch_topic = harness
        .post_json(
            "/v1/topics",
            json!({"project_id": scratch_id, "name": "Scratch topic"}),
        )
        .await;
    let scratch_topic_id = scratch_topic["result"]["topic_id"].as_u64().unwrap();
    let copied = harness
        .post_json(&format!("/v1/topics/{scratch_topic_id}/copy"), json!({}))
        .await;
    let copied_id = copied["result"]["topic_id"].as_u64().unwrap();
    assert_ne!(copied_id, scratch_topic_id);
    for topic in [copied_id, scratch_topic_id] {
        let deleted = harness
            .client
            .delete(harness.url(&format!("/v1/topics/{topic}")))
            .bearer_auth(&harness.token)
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::OK);
    }
    let deleted = harness
        .client
        .delete(harness.url(&format!("/v1/projects/{scratch_id}")))
        .bearer_auth(&harness.token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    assert!(!PathBuf::from(&scratch_dir).exists());

    // Live WebSocket subscription before any command.
    let mut request = harness
        .ws_url(&format!("/v1/events?since_rev={initial_rev}"))
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", harness.token).parse().unwrap(),
    );
    let (socket, _) = connect_async(request).await.unwrap();
    let (mut socket_tx, mut socket_rx) = socket.split();
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![]));
    let event_sink = events.clone();
    tokio::spawn(async move {
        while let Some(Ok(message)) = socket_rx.next().await {
            if let Message::Text(text) = message
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                event_sink.lock().unwrap().push(value);
            }
        }
    });

    // Project + topic creation with idempotent replay.
    let project = harness
        .post_json("/v1/projects", json!({"name": "Fixture project"}))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let directory = project["result"]["directory"].as_str().unwrap().to_string();
    assert!(PathBuf::from(&directory).is_dir());

    let topic = harness
        .post_json_with_key(
            "/v1/topics",
            json!({"project_id": project_id, "name": "Fixture topic"}),
            Some("fixture-topic-key"),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
    let replay = harness
        .post_json_with_key(
            "/v1/topics",
            json!({"project_id": project_id, "name": "Fixture topic"}),
            Some("fixture-topic-key"),
        )
        .await;
    assert_eq!(replay["result"]["topic_id"].as_u64().unwrap(), topic_id);

    // The idempotency cache sits behind bearer authentication: replaying a
    // known key without credentials must fail instead of returning the cached
    // mutating response.
    let unauthenticated_replay = harness
        .client
        .post(harness.url("/v1/topics"))
        .header("Idempotency-Key", "fixture-topic-key")
        .json(&json!({"project_id": project_id, "name": "Fixture topic"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated_replay.status(), StatusCode::UNAUTHORIZED);

    let no_goals = harness
        .client
        .post(harness.url(&format!("/v1/topics/{topic_id}/approve-goals")))
        .bearer_auth(&harness.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_goals.status(), StatusCode::CONFLICT);
    let no_goals: Value = no_goals.json().await.unwrap();
    assert_eq!(no_goals["code"], "conflict");

    // Understanding.
    harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({"input": "What does the fixture evidence show?"}),
        )
        .await;
    harness
        .wait_for("research understanding", |snapshot| {
            find_request(snapshot)
                .and_then(|request| request.get("understanding").cloned())
                .is_some_and(|understanding| !understanding.is_null())
        })
        .await;

    // Confirmed plan generation.
    harness
        .post_json(&format!("/v1/topics/{topic_id}/confirm-plan"), json!({}))
        .await;
    let planned = harness
        .wait_for("generated goal plan", |snapshot| {
            find_goal(snapshot).is_some() && find_step(snapshot, "collect").is_some()
        })
        .await;
    let goal = find_goal(&planned).unwrap();
    let goal_id = goal["id"].as_u64().unwrap();
    let collect = find_step(&planned, "collect").unwrap();
    let collect_id = collect["id"].as_u64().unwrap();

    // Approval makes generated goals eligible.
    let approved = harness
        .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
        .await;
    assert_eq!(approved["result"]["goal_ids"][0].as_u64().unwrap(), goal_id);

    // Start one task explicitly.
    let started = harness
        .post_json(&format!("/v1/tasks/{collect_id}/start"), json!({}))
        .await;
    let collect_run = started["result"]["run_id"].as_u64().unwrap();
    let body = wait_for_body(&harness, collect_run).await;
    assert!(body["output"].as_str().unwrap().contains("Findings"));

    // Goal start drives the remaining steps through the live scheduler.
    harness
        .post_json(&format!("/v1/goals/{goal_id}/start"), json!({}))
        .await;
    let completed = harness
        .wait_for("completed goal", |snapshot| {
            find_goal(snapshot).is_some_and(|goal| goal["stage"] == "Done")
        })
        .await;
    let advise = find_step(&completed, "advise").unwrap();
    let advise_task = advise["id"].as_u64().unwrap();
    let advise_run = table_rows(&completed, "runs")
        .iter()
        .filter(|row| row["task_id"].as_u64() == Some(advise_task))
        .filter_map(|row| row["id"].as_u64())
        .max()
        .unwrap();
    let final_body = wait_for_body(&harness, advise_run).await;
    assert!(
        final_body["output"]
            .as_str()
            .unwrap()
            .contains("Fixture evidence supports")
    );

    // Streaming events reached the client.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let captured = events.lock().unwrap().clone();
    assert!(
        captured
            .iter()
            .any(|event| event["type"] == "run_text_delta"),
        "expected run_text_delta, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|event| event["type"] == "store_patched"),
        "expected store_patched, got {captured:?}"
    );
    let _ = socket_tx.send(Message::Close(None)).await;

    // Content-addressed attachments.
    let bytes = b"fixture attachment bytes";
    let sha = format!("{:x}", Sha256::digest(bytes));
    let upload = harness
        .client
        .put(harness.url(&format!("/v1/attachments/{sha}")))
        .bearer_auth(&harness.token)
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::OK);
    let head = harness
        .client
        .head(harness.url(&format!("/v1/attachments/{sha}")))
        .bearer_auth(&harness.token)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    let download = harness
        .client
        .get(harness.url(&format!("/v1/attachments/{sha}")))
        .bearer_auth(&harness.token)
        .send()
        .await
        .unwrap();
    assert_eq!(download.bytes().await.unwrap().as_ref(), bytes);
    let wrong = format!("{:x}", Sha256::digest(b"different"));
    let rejected = harness
        .client
        .put(harness.url(&format!("/v1/attachments/{wrong}")))
        .bearer_auth(&harness.token)
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Shared settings and server-side agent discovery.
    let settings = harness
        .client
        .put(harness.url("/v1/settings"))
        .bearer_auth(&harness.token)
        .json(&json!({"max_concurrent_runs": 2}))
        .send()
        .await
        .unwrap();
    assert_eq!(settings.status(), StatusCode::OK);
    let settings: Value = settings.json().await.unwrap();
    assert_eq!(settings["result"]["max_concurrent_runs"], 2);

    let discovery = harness.post_json("/v1/agents/discover", json!({})).await;
    assert_eq!(discovery["result"]["opencode"]["available"], true);
    assert_eq!(
        discovery["result"]["opencode"]["models"][0],
        "fixture/model"
    );

    let before_restart = harness.bootstrap().await;
    let restarted_rev = before_restart["server_rev"].as_u64().unwrap();
    harness.stop().await;

    // Restart recovery: the durable revision, completed state, and report body survive.
    harness.start().await;
    let health = harness
        .client
        .get(harness.url("/v1/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let health: Value = health.json().await.unwrap();
    assert_eq!(health["active_runs"], 0);
    let after_restart = harness.bootstrap().await;
    assert!(after_restart["server_rev"].as_u64().unwrap() >= restarted_rev);
    let body_after = harness
        .get_json(&format!("/v1/runs/{advise_run}/body"))
        .await;
    assert!(
        body_after["output"]
            .as_str()
            .unwrap()
            .contains("Fixture evidence supports")
    );
    assert!(
        table_rows(&after_restart, "runs")
            .iter()
            .all(|row| row["status"] != "running" && row["status"] != "queued")
    );
}

async fn wait_for_body(harness: &Harness, run_id: u64) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        let body = harness.get_json(&format!("/v1/runs/{run_id}/body")).await;
        if body.get("output").and_then(Value::as_str).is_some() {
            return body;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for run {run_id} body");
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

#[tokio::test]
async fn restart_marks_interrupted_runs_and_requests_a_snapshot() {
    let mut harness = Harness::new();
    harness.start().await;
    let project = harness
        .post_json("/v1/projects", json!({"name": "Restart project"}))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({"project_id": project_id, "name": "Restart topic"}),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
    harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({"input": "Which fixture evidence survives restarts?"}),
        )
        .await;
    harness
        .wait_for("understanding", |snapshot| {
            find_request(snapshot)
                .and_then(|request| request.get("understanding").cloned())
                .is_some_and(|understanding| !understanding.is_null())
        })
        .await;
    harness
        .post_json(&format!("/v1/topics/{topic_id}/confirm-plan"), json!({}))
        .await;
    let planned = harness
        .wait_for("planned goal", |snapshot| {
            find_goal(snapshot).is_some() && find_step(snapshot, "collect").is_some()
        })
        .await;
    let collect = find_step(&planned, "collect").unwrap();
    let collect_id = collect["id"].as_u64().unwrap();
    harness
        .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
        .await;

    std::fs::write(harness.slow_marker(), b"slow").unwrap();
    harness
        .post_json(&format!("/v1/tasks/{collect_id}/start"), json!({}))
        .await;
    let pending = harness
        .wait_for("in-flight run", |snapshot| {
            table_rows(snapshot, "runs")
                .iter()
                .any(|row| matches!(row["status"].as_str(), Some("Queued" | "Running")))
        })
        .await;
    let run_id = table_rows(&pending, "runs")
        .iter()
        .filter(|row| matches!(row["status"].as_str(), Some("Queued" | "Running")))
        .filter_map(|row| row["id"].as_u64())
        .max()
        .unwrap();

    harness.stop().await;
    let _ = std::fs::remove_file(harness.slow_marker());
    harness.start().await;

    let recovered = harness.bootstrap().await;
    let recovered_run = table_rows(&recovered, "runs")
        .iter()
        .find(|row| row["id"].as_u64() == Some(run_id))
        .cloned()
        .expect("interrupted run row");
    assert_eq!(recovered_run["status"], "Interrupted");
    assert!(
        table_rows(&recovered, "runs")
            .iter()
            .all(|row| !matches!(row["status"].as_str(), Some("Queued" | "Running")))
    );

    // The delta ring is empty after a restart, so a stale cursor asks for a bootstrap.
    let events = harness
        .client
        .get(harness.url("/v1/events?since_rev=0"))
        .bearer_auth(&harness.token)
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), StatusCode::OK);
    assert!(
        events
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
    );
    let mut stream = events.bytes_stream();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let next = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
        let Ok(Some(Ok(chunk))) = next else {
            continue;
        };
        text.push_str(&String::from_utf8_lossy(&chunk));
        if text.contains("snapshot_required") {
            break;
        }
    }
    assert!(
        text.contains("snapshot_required"),
        "expected snapshot_required SSE event, got {text:?}"
    );
}

#[tokio::test]
async fn launching_a_queued_run_reports_running_before_completion() {
    let mut harness = Harness::new();
    harness.start().await;
    let project = harness
        .post_json("/v1/projects", json!({"name": "Running state project"}))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({"project_id": project_id, "name": "Running state topic"}),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
    harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({"input": "Which fixture evidence marks a running attempt?"}),
        )
        .await;
    harness
        .wait_for("understanding", |snapshot| {
            find_request(snapshot)
                .and_then(|request| request.get("understanding").cloned())
                .is_some_and(|understanding| !understanding.is_null())
        })
        .await;
    harness
        .post_json(&format!("/v1/topics/{topic_id}/confirm-plan"), json!({}))
        .await;
    let planned = harness
        .wait_for("planned goal", |snapshot| {
            find_goal(snapshot).is_some() && find_step(snapshot, "collect").is_some()
        })
        .await;
    let collect = find_step(&planned, "collect").unwrap();
    let collect_id = collect["id"].as_u64().unwrap();
    harness
        .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
        .await;

    // The fixture agent stalls while the marker exists, so the attempt stays
    // running long enough to observe the scheduler's own transition.
    std::fs::write(harness.slow_marker(), b"slow").unwrap();
    harness
        .post_json(&format!("/v1/tasks/{collect_id}/start"), json!({}))
        .await;
    let running = harness
        .wait_for("running attempt", |snapshot| {
            table_rows(snapshot, "runs").iter().any(|row| {
                row["task_id"].as_u64() == Some(collect_id) && row["status"] == "Running"
            })
        })
        .await;
    let run = table_rows(&running, "runs")
        .iter()
        .find(|row| row["task_id"].as_u64() == Some(collect_id))
        .cloned()
        .expect("running attempt row");
    let payload = payload(&run);
    assert_eq!(payload["status"], "Running");
    assert_eq!(payload["ended_at"], Value::Null);
    assert!(
        payload["started_at"]
            .as_str()
            .is_some_and(|started_at| !started_at.trim().is_empty()),
        "expected a start timestamp while the process is alive: {payload}"
    );

    harness.stop().await;
    let _ = std::fs::remove_file(harness.slow_marker());
}

#[tokio::test]
async fn cancelling_a_planning_run_by_id_and_manual_publish_contract() {
    let mut harness = Harness::new();
    harness.start().await;
    let project = harness
        .post_json("/v1/projects", json!({"name": "Cancel project"}))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({"project_id": project_id, "name": "Cancel topic"}),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();

    // A planning run has task_id 0, so cancellation must target the run id.
    std::fs::write(harness.slow_marker(), b"slow").unwrap();
    let started = harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({"input": "Which fixture evidence can be cancelled?"}),
        )
        .await;
    let run_id = started["result"]["run_id"].as_u64().unwrap();
    harness
        .wait_for("planning run", |snapshot| {
            table_rows(snapshot, "runs")
                .iter()
                .any(|row| row["id"].as_u64() == Some(run_id) && row["status"] == "Running")
        })
        .await;

    let cancelled = harness
        .post_json(&format!("/v1/runs/{run_id}/cancel"), json!({}))
        .await;
    assert_eq!(cancelled["result"]["run_id"].as_u64(), Some(run_id));
    harness
        .wait_for("cancelled planning run", |snapshot| {
            table_rows(snapshot, "runs").iter().any(|row| {
                row["id"].as_u64() == Some(run_id)
                    && matches!(row["status"].as_str(), Some("Cancelling" | "Cancelled"))
            })
        })
        .await;

    // Manual topic publication is wired but rejects unconfigured publishing.
    let publish = harness
        .client
        .post(harness.url(&format!("/v1/topics/{topic_id}/publish")))
        .bearer_auth(&harness.token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(publish.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = publish.json().await.unwrap();
    assert_eq!(body["code"], "validation_failed");

    harness.stop().await;
    let _ = std::fs::remove_file(harness.slow_marker());
}

//! End-to-end verification of `storage_backend = "cloudflare"`.
//!
//! A mock remote-sync Worker (D1 + R2 surface) runs in-process on its own OS
//! thread so the blocking `RemoteApi` client used by `planning-server` never
//! deadlocks the async test runtime. The test boots a real server, produces
//! Research state, wipes the entire local data directory, boots a fresh server
//! against the same Worker, and asserts the state and attachments come back.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use planning_server::{ServerConfig, ServerRuntime, config::CloudflareConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

const WORKER_TOKEN: &str = "fixture-worker-token";
const SERVER_TOKEN: &str = "fixture-server-token";

const FAKE_AGENT: &str = r####"#!/usr/bin/env python3
import json
import sys

args = sys.argv[1:]
if "--version" in args:
    print("fixture-opencode 1.0")
    sys.exit(0)
if "models" in args:
    print("fixture/model")
    sys.exit(0)
if "login" in args:
    print("Logged in")
    sys.exit(0)

prompt = args[-1] if args else ""
if "clarifying ONE saved research request" in prompt:
    payload = {
        "summary": "Answer the question with primary evidence within the stated scope.",
        "questions": [],
    }
elif '"topic_name"' in prompt:
    payload = {
        "topic_name": "Cloudflare research",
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
else:
    payload = {
        "status": "complete",
        "blocker": None,
        "report": "## Findings\n\nFixture evidence survived the Cloudflare reboot.",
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

// ---------------------------------------------------------------------------
// Mock remote-sync Worker
// ---------------------------------------------------------------------------

const TABLES: [&str; 10] = [
    "projects",
    "topics",
    "research_requests",
    "tasks",
    "policies",
    "automations",
    "occurrence_snapshots",
    "automation_occurrences",
    "runs",
    "publications",
];

#[derive(Default)]
struct Inner {
    rev: u64,
    commits: HashMap<(u32, u64), u64>,
    tables: HashMap<String, BTreeMap<String, Value>>,
    meta: BTreeMap<String, String>,
    attachments: HashMap<String, Vec<u8>>,
    run_bodies: BTreeMap<u64, String>,
    bootstrap_calls: u64,
    changes_calls: u64,
}

#[derive(Clone)]
struct MockState {
    inner: Arc<Mutex<Inner>>,
    token: Arc<String>,
}

impl MockState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct MockCloudflare {
    address: SocketAddr,
    state: MockState,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockCloudflare {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let state = MockState {
            inner: Arc::new(Mutex::new(Inner::default())),
            token: Arc::new(WORKER_TOKEN.into()),
        };
        let router = mock_router(state.clone());
        let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = TcpListener::from_std(listener).unwrap();
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(async {
                        let _ = stop.await;
                    })
                    .await;
            });
        });
        Self {
            address,
            state,
            shutdown: Some(shutdown),
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}

impl Drop for MockCloudflare {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn mock_router(state: MockState) -> Router {
    Router::new()
        .route("/v1/bootstrap", get(mock_bootstrap))
        .route("/v1/changes", get(mock_changes))
        .route("/v1/commit", post(mock_commit))
        .route("/v1/runs/{id}/body", get(mock_run_body))
        .route(
            "/v1/attachments/{sha256}",
            get(mock_attachment_get)
                .put(mock_attachment_put)
                .head(mock_attachment_head),
        )
        .layer(middleware::from_fn_with_state(state.clone(), mock_auth))
        .with_state(state)
}

async fn mock_auth(
    State(state): State<MockState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Result<Response, StatusCode> {
    let expected = format!("Bearer {}", state.token);
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if provided != expected {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

async fn mock_bootstrap(State(state): State<MockState>) -> Json<Value> {
    let mut inner = state.lock();
    inner.bootstrap_calls += 1;
    let mut body = serde_json::Map::new();
    body.insert("server_rev".into(), json!(inner.rev));
    let meta: Vec<Value> = inner
        .meta
        .iter()
        .map(|(key, payload)| json!({ "key": key, "payload": payload, "rev": 0 }))
        .collect();
    body.insert("meta".into(), Value::Array(meta));
    for table in TABLES {
        let mut rows: Vec<Value> = inner
            .tables
            .get(table)
            .map(|rows| rows.values().cloned().collect())
            .unwrap_or_default();
        rows.sort_by_key(|row| row.get("position").and_then(Value::as_u64).unwrap_or(0));
        body.insert(table.into(), Value::Array(rows));
    }
    Json(Value::Object(body))
}

/// Return every stored row as an upsert. Idempotent enough for a warm cache
/// replay, and it exercises the same merge path as a real incremental feed.
async fn mock_changes(State(state): State<MockState>) -> Json<Value> {
    let mut inner = state.lock();
    inner.changes_calls += 1;
    let mut entities: Vec<Value> = inner
        .meta
        .iter()
        .map(|(key, payload)| {
            json!({
                "table": "meta",
                "row": { "key": key, "payload": payload, "rev": 0 },
            })
        })
        .collect();
    for table in TABLES {
        if let Some(rows) = inner.tables.get(table) {
            for row in rows.values() {
                entities.push(json!({ "table": table, "row": row }));
            }
        }
    }
    for (run_id, body) in &inner.run_bodies {
        entities.push(json!({
            "table": "run_bodies",
            "row": { "run_id": run_id, "body": body },
        }));
    }
    Json(json!({
        "server_rev": inner.rev,
        "full_refresh": false,
        "commits": [],
        "entities": entities,
        "deleted_keys": [],
    }))
}

async fn mock_commit(State(state): State<MockState>, Json(body): Json<Value>) -> Response {
    let device_id = body
        .get("device_id")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0);
    let client_gen = body.get("client_gen").and_then(Value::as_u64);
    let expected_rev = body.get("expected_rev").and_then(Value::as_u64);
    let (Some(device_id), Some(client_gen), Some(expected_rev)) =
        (device_id, client_gen, expected_rev)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid commit" })),
        )
            .into_response();
    };
    let mut inner = state.lock();
    if let Some(rev) = inner.commits.get(&(device_id, client_gen)) {
        return Json(json!({ "server_rev": rev, "already_durable": true })).into_response();
    }
    if inner.rev != expected_rev {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Stale expected_rev",
                "server_rev": inner.rev,
                "expected_rev": expected_rev,
            })),
        )
            .into_response();
    }
    let next_rev = inner.rev + 1;
    for change in body
        .get("changes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let table = change
            .get("table")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(row) = change.get("row").cloned() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "missing row" })),
            )
                .into_response();
        };
        let Some(key) = primary_key(table, &row) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("missing primary key for {table}") })),
            )
                .into_response();
        };
        if table == "run_bodies" {
            let run_id = row.get("run_id").and_then(Value::as_u64).unwrap_or(0);
            let text = row
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            inner.run_bodies.insert(run_id, text);
            continue;
        }
        inner
            .tables
            .entry(table.to_owned())
            .or_default()
            .insert(key, row);
    }
    for deletion in body
        .get("deletions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let table = deletion
            .get("table")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let key = deletion_key(deletion.get("key").unwrap_or(&Value::Null));
        if table == "run_bodies" {
            if let Ok(run_id) = key.parse::<u64>() {
                inner.run_bodies.remove(&run_id);
            }
            continue;
        }
        if let Some(rows) = inner.tables.get_mut(table) {
            rows.remove(&key);
        }
    }
    for entry in body
        .get("metadata")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let key = entry.get("key").and_then(Value::as_str).unwrap_or_default();
        let payload = entry
            .get("payload")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if key.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid metadata" })),
            )
                .into_response();
        }
        inner.meta.insert(key.to_owned(), payload.to_owned());
    }
    inner.rev = next_rev;
    inner.commits.insert((device_id, client_gen), next_rev);
    Json(json!({ "server_rev": next_rev, "already_durable": false })).into_response()
}

fn primary_key(table: &str, row: &Value) -> Option<String> {
    match table {
        "policies" => row
            .get("stage")
            .and_then(Value::as_u64)
            .map(|value| value.to_string()),
        "occurrence_snapshots" => row.get("hash").and_then(Value::as_str).map(str::to_owned),
        "run_bodies" => row
            .get("run_id")
            .and_then(Value::as_u64)
            .map(|value| value.to_string()),
        "publications" => row.get("id").and_then(Value::as_str).map(str::to_owned),
        _ => row
            .get("id")
            .and_then(Value::as_u64)
            .map(|value| value.to_string()),
    }
}

fn deletion_key(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

async fn mock_run_body(State(state): State<MockState>, Path(id): Path<u64>) -> Response {
    let inner = state.lock();
    match inner.run_bodies.get(&id) {
        Some(body) => Json(json!({ "run_id": id, "body": body, "rev": inner.rev })).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Run body not found" })),
        )
            .into_response(),
    }
}

async fn mock_attachment_head(
    State(state): State<MockState>,
    Path(sha): Path<String>,
) -> StatusCode {
    if state.lock().attachments.contains_key(&sha) {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn mock_attachment_put(
    State(state): State<MockState>,
    Path(sha): Path<String>,
    body: Bytes,
) -> Json<Value> {
    state.lock().attachments.insert(sha.clone(), body.to_vec());
    Json(json!({ "sha256": sha, "size": body.len() }))
}

async fn mock_attachment_get(State(state): State<MockState>, Path(sha): Path<String>) -> Response {
    match state.lock().attachments.get(&sha).cloned() {
        Some(bytes) => {
            let mut response = Response::new(axum::body::Body::from(bytes));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/octet-stream"),
            );
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// ---------------------------------------------------------------------------
// planning-server harness
// ---------------------------------------------------------------------------

struct Harness {
    _tmp: TempDir,
    data_dir: PathBuf,
    config: ServerConfig,
    token: String,
    client: reqwest::Client,
    runtime: Option<ServerRuntime>,
    server: Option<tokio::task::JoinHandle<()>>,
    address: Option<SocketAddr>,
}

impl Harness {
    fn new(worker_url: &str, cache_max_bytes: Option<u64>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-opencode");
        std::fs::write(&script, FAKE_AGENT).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let config = ServerConfig {
            listen_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().join("data"),
            auth_token_env: "PLANNING_TEST_UNUSED_SERVER_TOKEN".into(),
            browser_enabled: false,
            opencode_path: script.to_string_lossy().into_owned(),
            codex_path: script.to_string_lossy().into_owned(),
            max_concurrent_runs: 1,
            default_model: Some("fixture/model".into()),
            default_agent: Some("OpenCode".into()),
            auth_token_value: Some(SERVER_TOKEN.into()),
            telegram: Default::default(),
            attachment_cache_max_bytes: cache_max_bytes,
            cloudflare: CloudflareConfig {
                api_base_url: worker_url.into(),
                auth_token_env: "PLANNING_TEST_UNUSED_WORKER_TOKEN".into(),
                auth_token_value: Some(WORKER_TOKEN.into()),
                device_id: 1,
                device_name: "fixture-server".into(),
            },
        };
        Self {
            data_dir: config.data_dir.clone(),
            _tmp: dir,
            config,
            token: SERVER_TOKEN.into(),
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
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    /// Remove every byte of local state, then boot again against the Worker.
    async fn wipe_and_restart(&mut self) {
        self.stop().await;
        std::fs::remove_dir_all(&self.data_dir).unwrap();
        self.start().await;
    }

    /// Stop and boot again while keeping the local warm snapshot.
    async fn restart(&mut self) {
        self.stop().await;
        self.start().await;
    }

    fn snapshot_path(&self) -> PathBuf {
        self.data_dir
            .canonicalize()
            .unwrap_or_else(|_| self.data_dir.clone())
            .join("cache/server-snapshot.json")
    }

    fn cache_dir(&self) -> PathBuf {
        self.data_dir
            .canonicalize()
            .unwrap_or_else(|_| self.data_dir.clone())
            .join("attachments")
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.address.unwrap(), path)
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
        let response = self
            .client
            .post(self.url(path))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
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
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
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

    async fn put_attachment(&self, sha: &str, bytes: &[u8]) -> reqwest::StatusCode {
        self.client
            .put(self.url(&format!("/v1/attachments/{sha}")))
            .bearer_auth(&self.token)
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn get_attachment(&self, sha: &str) -> reqwest::Response {
        self.client
            .get(self.url(&format!("/v1/attachments/{sha}")))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
    }
}

// ---------------------------------------------------------------------------
// Helpers over the bootstrap snapshot
// ---------------------------------------------------------------------------

fn rows<'a>(snapshot: &'a Value, table: &str) -> &'a [Value] {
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

fn find_goal(snapshot: &Value) -> Option<Value> {
    rows(snapshot, "tasks")
        .iter()
        .map(payload)
        .find(|task| task["research"]["kind"] == "goal")
}

fn find_advise_run(snapshot: &Value) -> Option<u64> {
    rows(snapshot, "runs")
        .iter()
        .find(|row| {
            let value = payload(row);
            value["research_kind"] == "advise" && value["status"] == "Succeeded"
        })
        .and_then(|row| row["id"].as_u64())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cloudflare_backend_survives_a_total_local_wipe() {
    let worker = MockCloudflare::start();
    let mut harness = Harness::new(&worker.url(), None);
    harness.start().await;

    let project = harness
        .post_json("/v1/projects", json!({ "name": "Cloudflare project" }))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({ "project_id": project_id, "name": "Cloudflare topic" }),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();

    // Attachment upload, probe, and download through the Worker.
    let attachment = b"%PDF-1.7 fixture attachment survives a local wipe".to_vec();
    let sha = format!("{:x}", Sha256::digest(&attachment));
    assert_eq!(
        harness.put_attachment(&sha, &attachment).await,
        StatusCode::OK
    );
    let head = harness
        .client
        .head(harness.url(&format!("/v1/attachments/{sha}")))
        .bearer_auth(&harness.token)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    let download = harness.get_attachment(&sha).await;
    assert_eq!(download.bytes().await.unwrap().as_ref(), attachment);

    // Understanding -> plan -> approve -> run the whole goal.
    harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({ "input": "Which evidence survives a Cloudflare reboot?" }),
        )
        .await;
    harness
        .wait_for("understanding", |snapshot| {
            rows(snapshot, "research_requests")
                .iter()
                .map(payload)
                .any(|request| !request["understanding"].is_null())
        })
        .await;
    harness
        .post_json(&format!("/v1/topics/{topic_id}/confirm-plan"), json!({}))
        .await;
    let planned = harness
        .wait_for("planned goal", |snapshot| {
            find_goal(snapshot).is_some()
                && rows(snapshot, "tasks")
                    .iter()
                    .map(payload)
                    .any(|task| task["research"]["kind"] == "collect")
        })
        .await;
    let goal_id = find_goal(&planned).unwrap()["id"].as_u64().unwrap();
    harness
        .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
        .await;
    harness
        .post_json(&format!("/v1/goals/{goal_id}/start"), json!({}))
        .await;
    let completed = harness
        .wait_for("advise run", |snapshot| find_advise_run(snapshot).is_some())
        .await;
    let advise_run = find_advise_run(&completed).unwrap();
    let body = harness
        .get_json(&format!("/v1/runs/{advise_run}/body"))
        .await;
    assert!(
        body["output"]
            .as_str()
            .is_some_and(|text| text.contains("Fixture evidence survived")),
        "unexpected run body: {body}"
    );

    // The Cloudflare backend never creates an authoritative local database.
    assert!(!harness.data_dir.join("workspace.sqlite3").exists());
    assert!(worker.state.lock().rev > 0);
    assert!(worker.state.lock().attachments.contains_key(&sha));

    // Wipe everything local and boot a brand-new process against the Worker.
    harness.wipe_and_restart().await;

    assert!(!harness.data_dir.join("workspace.sqlite3").exists());
    assert!(
        !harness.cache_dir().join(&sha).exists(),
        "attachment cache survived the wipe"
    );

    let restored = harness.bootstrap().await;
    let project_row = rows(&restored, "projects")
        .iter()
        .find(|row| row["id"].as_u64() == Some(project_id))
        .cloned()
        .expect("restored project row");
    assert_eq!(payload(&project_row)["name"], "Cloudflare project");
    assert!(
        rows(&restored, "topics")
            .iter()
            .any(|row| row["id"].as_u64() == Some(topic_id)),
        "restored topic missing"
    );
    assert!(
        rows(&restored, "runs")
            .iter()
            .any(|row| row["id"].as_u64() == Some(advise_run)),
        "restored run missing"
    );
    assert!(rows(&restored, "automations").is_empty());

    let restored_body = harness
        .get_json(&format!("/v1/runs/{advise_run}/body"))
        .await;
    assert!(
        restored_body["output"]
            .as_str()
            .is_some_and(|text| text.contains("Fixture evidence survived")),
        "restored run body missing: {restored_body}"
    );

    let head = harness
        .client
        .head(harness.url(&format!("/v1/attachments/{sha}")))
        .bearer_auth(&harness.token)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    let restored_attachment = harness.get_attachment(&sha).await;
    assert_eq!(
        restored_attachment.bytes().await.unwrap().as_ref(),
        attachment
    );
    assert!(harness.cache_dir().join(&sha).is_file());
}

#[tokio::test]
async fn warm_snapshot_restart_replays_changes_without_full_bootstrap() {
    let worker = MockCloudflare::start();
    let mut harness = Harness::new(&worker.url(), None);
    harness.start().await;

    let project = harness
        .post_json("/v1/projects", json!({ "name": "Warm project" }))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({ "project_id": project_id, "name": "Warm topic" }),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
    assert!(harness.snapshot_path().is_file(), "warm snapshot missing");

    let (bootstrap_before, changes_before) = {
        let inner = worker.state.lock();
        (inner.bootstrap_calls, inner.changes_calls)
    };

    harness.restart().await;

    let inner = worker.state.lock();
    assert!(
        inner.changes_calls > changes_before,
        "warm restart did not replay /v1/changes"
    );
    assert_eq!(
        inner.bootstrap_calls, bootstrap_before,
        "warm restart fell back to a full bootstrap"
    );
    drop(inner);

    let restored = harness.bootstrap().await;
    assert!(
        rows(&restored, "projects")
            .iter()
            .any(|row| row["id"].as_u64() == Some(project_id)),
        "warm-restored project missing"
    );
    assert!(
        rows(&restored, "topics")
            .iter()
            .any(|row| row["id"].as_u64() == Some(topic_id)),
        "warm-restored topic missing"
    );
}

#[tokio::test]
async fn attachment_cache_evicts_oldest_files_under_the_byte_cap() {
    const CAP: u64 = 64;
    let worker = MockCloudflare::start();
    let mut harness = Harness::new(&worker.url(), Some(CAP));
    harness.start().await;

    let mut shas = Vec::new();
    for index in 0u8..3 {
        let mut bytes = vec![b'x'; 40];
        bytes[0] = index;
        let sha = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(harness.put_attachment(&sha, &bytes).await, StatusCode::OK);
        shas.push(sha);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    for sha in &shas {
        let response = harness.get_attachment(sha).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.bytes().await.unwrap().len(), 40);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let cache_dir = harness.cache_dir();
    let mut files = Vec::new();
    let mut total = 0u64;
    for entry in std::fs::read_dir(&cache_dir).unwrap() {
        let entry = entry.unwrap();
        let metadata = entry.metadata().unwrap();
        if metadata.is_file() {
            total += metadata.len();
            files.push((entry.path(), metadata.len()));
        }
    }
    assert!(
        total <= CAP,
        "attachment cache grew past its cap: {total} > {CAP}"
    );
    assert!(
        files.len() <= 1,
        "expected at most one cached blob, found {files:?}"
    );
    assert!(
        cache_dir.join(shas.last().unwrap()).is_file(),
        "most recently used attachment was evicted"
    );
}

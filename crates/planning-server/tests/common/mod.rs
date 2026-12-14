//! In-process mock Cloudflare remote-sync Worker (D1 + R2) for server tests.
//!
//! Runs on its own OS thread so the blocking `RemoteApi` client never deadlocks
//! the async Tokio test runtime.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use planning_server::config::CloudflareConfig;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

pub const WORKER_TOKEN: &str = "fixture-worker-token";

const TABLES: [&str; 7] = [
    "projects",
    "topics",
    "research_requests",
    "tasks",
    "policies",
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

pub struct MockCloudflare {
    pub address: SocketAddr,
    /// Locked counters shared with the worker thread. Read only by the e2e
    /// matrix binary; other test binaries compile this fixture without it.
    #[allow(dead_code)]
    inner: Arc<Mutex<Inner>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockCloudflare {
    pub fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let inner = Arc::new(Mutex::new(Inner::default()));
        let state = MockState {
            inner: inner.clone(),
            token: Arc::new(WORKER_TOKEN.into()),
        };
        let router = mock_router(state);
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
            inner,
            shutdown: Some(shutdown),
            thread: Some(thread),
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// How many full `/v1/bootstrap` hydrations the server requested.
    ///
    /// Read by the e2e matrix binary; every other test binary compiles this
    /// shared fixture without using it.
    #[allow(dead_code)]
    pub fn bootstrap_calls(&self) -> u64 {
        self.lock().bootstrap_calls
    }

    /// How many incremental `/v1/changes` hydrations the server requested.
    ///
    /// Read by the e2e matrix binary; every other test binary compiles this
    /// shared fixture without using it.
    #[allow(dead_code)]
    pub fn changes_calls(&self) -> u64 {
        self.lock().changes_calls
    }

    /// Shared fixture handle for counter assertions in the e2e matrix binary.
    #[allow(dead_code)]
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn cloudflare_config(&self) -> CloudflareConfig {
        CloudflareConfig {
            api_base_url: self.url(),
            auth_token_env: "PLANNING_TEST_UNUSED_WORKER_TOKEN".into(),
            auth_token_value: Some(WORKER_TOKEN.into()),
            device_id: 1,
            device_name: "fixture-server".into(),
        }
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

/// Incremental hydration source. The fixture Worker keeps no delta log, so it
/// replays the full row set as one change group; clients only use this path to
/// prove a restart resumes from the warm snapshot instead of a full bootstrap.
async fn mock_changes(
    State(state): State<MockState>,
    axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let since = query
        .get("since")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let mut inner = state.lock();
    inner.changes_calls += 1;
    let server_rev = inner.rev;
    let full_refresh = since > server_rev;
    let mut entities = Vec::new();
    if full_refresh || since < server_rev {
        for (key, payload) in &inner.meta {
            entities.push(json!({
                "table": "meta",
                "row": { "key": key, "payload": payload, "rev": server_rev },
            }));
        }
        for table in TABLES {
            if let Some(rows) = inner.tables.get(table) {
                for row in rows.values() {
                    entities.push(json!({ "table": table, "row": row }));
                }
            }
        }
    }
    Json(json!({
        "server_rev": server_rev,
        "full_refresh": full_refresh,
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
        let key = entry
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default();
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
        Some(body) => {
            Json(json!({ "run_id": id, "body": body, "rev": inner.rev })).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Run body not found" })),
        )
            .into_response(),
    }
}

async fn mock_attachment_head(State(state): State<MockState>, Path(sha): Path<String>) -> StatusCode {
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

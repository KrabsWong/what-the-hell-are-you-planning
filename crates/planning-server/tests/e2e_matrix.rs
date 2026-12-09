//! Six-journey end-to-end regression matrix.
//!
//! Each journey exercises the real router, scheduler, warm snapshot, and the
//! mock Cloudflare D1/R2 Worker. Together they cover planning, execution and
//! multi-device coordination, materials, publishing/archiving, restart
//! hydration, and live streaming.

mod common;

use common::MockCloudflare;
use futures_util::{SinkExt, StreamExt};
use planning_server::{ServerConfig, ServerRuntime};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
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

/// Fixture agent. Two progress chunks precede the durable payload so the live
/// stream emits more than one `RunTextDelta`; only the last text event survives
/// as the run output.
const FAKE_AGENT: &str = r####"#!/usr/bin/env python3
import json
import pathlib
import sys
import time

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

marker = pathlib.Path(__file__).with_name("slow.flag")
if marker.exists():
    time.sleep(60)

prompt = args[-1] if args else ""

def emit(text):
    print(json.dumps({"sessionID": "ses_e2e", "type": "text", "part": {"text": text}}))
    sys.stdout.flush()

emit("Preparing fixture response.")
emit("Validating fixture evidence.")

if "clarifying ONE saved research request" in prompt:
    payload = {
        "summary": "Answer the question with primary evidence within the stated scope.",
        "questions": [],
    }
elif '"topic_name"' in prompt:
    payload = {
        "topic_name": "E2E research",
        "brief": {
            "objective": "Answer the fixture question",
            "deliverable": "A short sourced report",
            "scope": "Fixture scope",
            "assumptions": ["Fixture assumption"],
            "facts_to_verify": ["Fixture fact"],
        },
        "goals": [{
            "title": "E2E goal",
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

emit(json.dumps(payload))
"####;

struct Harness {
    _dir: TempDir,
    worker: MockCloudflare,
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
            "PLANNING_E2E_TOKEN_{}_{}",
            std::process::id(),
            unique_sequence()
        );
        let worker = MockCloudflare::start();
        let cloudflare = worker.cloudflare_config();
        let token = format!("e2e-token-{}", unique_sequence());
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
            worker,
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
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.address.unwrap(), path)
    }

    fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{}", self.address.unwrap(), path)
    }

    fn slow_marker(&self) -> PathBuf {
        self._dir.path().join("slow.flag")
    }

    fn clear_slow_marker(&self) {
        let _ = std::fs::remove_file(self.slow_marker());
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

    async fn post_status(&self, path: &str, body: Value) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn patch_json(&self, path: &str, body: Value) -> Value {
        let response = self
            .client
            .patch(self.url(path))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "PATCH {path} failed: {}",
            response.status()
        );
        response.json().await.unwrap()
    }

    async fn bootstrap(&self) -> Value {
        self.get_json("/v1/bootstrap").await
    }

    async fn run_body(&self, run_id: u64) -> Value {
        self.get_json(&format!("/v1/runs/{run_id}/body")).await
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

    /// Create project + topic and drive planning up to an approved goal.
    async fn planned_goal(&self, name: &str) -> PlannedGoal {
        let project = self
            .post_json("/v1/projects", json!({ "name": format!("{name} project") }))
            .await;
        let project_id = project["result"]["project_id"].as_u64().unwrap();
        let topic = self
            .post_json(
                "/v1/topics",
                json!({ "project_id": project_id, "name": format!("{name} topic") }),
            )
            .await;
        let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
        self.post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({ "input": format!("What does the {name} fixture evidence show?") }),
        )
        .await;
        wait_for_understanding(self).await;
        self.post_json(&format!("/v1/topics/{topic_id}/confirm-plan"), json!({}))
            .await;
        let planned = wait_for_plan(self).await;
        let goal_id = find_goal(&planned).unwrap()["id"].as_u64().unwrap();
        let collect_id = find_step(&planned, "collect").unwrap()["id"]
            .as_u64()
            .unwrap();
        let analyze_id = find_step(&planned, "analyze").unwrap()["id"]
            .as_u64()
            .unwrap();
        let approved = self
            .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
            .await;
        assert_eq!(approved["result"]["goal_ids"][0].as_u64(), Some(goal_id));
        PlannedGoal {
            project_id,
            topic_id,
            goal_id,
            collect_id,
            analyze_id,
        }
    }
}

struct PlannedGoal {
    project_id: u64,
    topic_id: u64,
    goal_id: u64,
    collect_id: u64,
    analyze_id: u64,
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

async fn wait_for_understanding(harness: &Harness) -> Value {
    harness
        .wait_for("research understanding", |snapshot| {
            find_request(snapshot)
                .and_then(|request| request.get("understanding").cloned())
                .is_some_and(|understanding| !understanding.is_null())
        })
        .await
}

async fn wait_for_plan(harness: &Harness) -> Value {
    harness
        .wait_for("generated goal plan", |snapshot| {
            find_goal(snapshot).is_some() && find_step(snapshot, "collect").is_some()
        })
        .await
}

async fn wait_for_run_status(harness: &Harness, run_id: u64, label: &str, status: &str) -> Value {
    harness
        .wait_for(label, |snapshot| {
            table_rows(snapshot, "runs")
                .iter()
                .any(|row| row["id"].as_u64() == Some(run_id) && row["status"] == status)
        })
        .await
}

// ----------------------------------------------------------------------
// Journey A — planning lifecycle
// ----------------------------------------------------------------------

#[tokio::test]
async fn journey_a_planning_lifecycle() {
    let mut harness = Harness::new();
    harness.start().await;

    let project = harness
        .post_json("/v1/projects", json!({ "name": "Lifecycle project" }))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    assert!(
        PathBuf::from(project["result"]["directory"].as_str().unwrap()).is_dir(),
        "server-managed project directory must exist"
    );

    let topic = harness
        .post_json(
            "/v1/topics",
            json!({ "project_id": project_id, "name": "Lifecycle topic" }),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();

    // Understand
    harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({ "input": "What does the lifecycle fixture evidence show?" }),
        )
        .await;
    let understood = wait_for_understanding(&harness).await;
    let first_summary = find_request(&understood).unwrap()["understanding"]["summary"]
        .as_str()
        .unwrap()
        .to_string();

    // Refine resets the understanding, then regenerates it from feedback.
    harness
        .post_json(
            &format!("/v1/topics/{topic_id}/refine"),
            json!({ "feedback": "Narrow the scope to primary evidence only." }),
        )
        .await;
    let refined = harness
        .wait_for("refined understanding", |snapshot| {
            find_request(snapshot).is_some_and(|request| {
                request["understanding"]
                    .as_object()
                    .is_some_and(|understanding| !understanding.is_empty())
                    && request["understanding_feedback"]
                        .as_str()
                        .is_some_and(|value| value.contains("primary evidence"))
            })
        })
        .await;
    assert_eq!(
        find_request(&refined).unwrap()["understanding"]["summary"]
            .as_str()
            .unwrap(),
        first_summary
    );

    // Plan
    harness
        .post_json(&format!("/v1/topics/{topic_id}/confirm-plan"), json!({}))
        .await;
    let planned = wait_for_plan(&harness).await;
    let goal = find_goal(&planned).unwrap();
    let goal_id = goal["id"].as_u64().unwrap();
    let collect_id = find_step(&planned, "collect").unwrap()["id"]
        .as_u64()
        .unwrap();

    // Idempotent approval: the second call returns the same approved goals.
    let first = harness
        .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
        .await;
    let second = harness
        .post_json(&format!("/v1/topics/{topic_id}/approve-goals"), json!({}))
        .await;
    assert_eq!(first["result"]["goal_ids"], json!([goal_id]));
    assert_eq!(second["result"]["goal_ids"], json!([goal_id]));

    // Start a single ready step and wait for its durable report.
    let started = harness
        .post_json(&format!("/v1/tasks/{collect_id}/start"), json!({}))
        .await;
    assert_eq!(started["result"]["joined_existing"].as_bool(), Some(false));
    let run_id = started["result"]["run_id"].as_u64().unwrap();
    wait_for_run_status(&harness, run_id, "succeeded collect", "Succeeded").await;
    let body = harness.run_body(run_id).await;
    assert!(
        body["output"].as_str().unwrap().contains("Findings"),
        "durable run body missing report: {body}"
    );

    harness.stop().await;
}

// ----------------------------------------------------------------------
// Journey B — execution and multi-device coordination
// ----------------------------------------------------------------------

#[tokio::test]
async fn journey_b_execution_and_multi_device_coordination() {
    let mut harness = Harness::new();
    harness.start().await;
    let plan = harness.planned_goal("Coordination").await;

    // Hold the attempt in Running so the coordination window stays open.
    std::fs::write(harness.slow_marker(), b"slow").unwrap();
    let started = harness
        .post_json(&format!("/v1/tasks/{}/start", plan.collect_id), json!({}))
        .await;
    let run_id = started["result"]["run_id"].as_u64().unwrap();
    let running = harness
        .wait_for("running attempt", |snapshot| {
            table_rows(snapshot, "runs").iter().any(|row| {
                row["id"].as_u64() == Some(run_id)
                    && row["status"] == "Running"
                    && payload(row)["started_at"]
                        .as_str()
                        .is_some_and(|value| !value.trim().is_empty())
            })
        })
        .await;
    let run = table_rows(&running, "runs")
        .iter()
        .find(|row| row["id"].as_u64() == Some(run_id))
        .map(payload)
        .unwrap();
    assert_eq!(run["status"], "Running");
    assert_eq!(run["ended_at"], Value::Null);

    // A second device joins instead of receiving a conflict.
    let join_start = harness
        .post_json(&format!("/v1/tasks/{}/start", plan.collect_id), json!({}))
        .await;
    assert_eq!(join_start["result"]["joined_existing"].as_bool(), Some(true));
    assert_eq!(join_start["result"]["run_id"].as_u64(), Some(run_id));

    let join_retry = harness
        .post_json(&format!("/v1/tasks/{}/retry", plan.collect_id), json!({}))
        .await;
    assert_eq!(join_retry["result"]["joined_existing"].as_bool(), Some(true));
    assert_eq!(join_retry["result"]["run_id"].as_u64(), Some(run_id));

    // Cancel, then retry to a fresh attempt that succeeds.
    harness
        .post_json(&format!("/v1/runs/{run_id}/cancel"), json!({}))
        .await;
    wait_for_run_status(&harness, run_id, "cancelled attempt", "Cancelled").await;

    harness.clear_slow_marker();
    let retried = harness
        .post_json(&format!("/v1/tasks/{}/retry", plan.collect_id), json!({}))
        .await;
    let retry_run = retried["result"]["run_id"].as_u64().unwrap();
    assert_ne!(retry_run, run_id);
    assert_eq!(retried["result"]["joined_existing"].as_bool(), Some(false));
    let succeeded = wait_for_run_status(&harness, retry_run, "retried attempt", "Succeeded").await;
    let stored = table_rows(&succeeded, "runs")
        .iter()
        .find(|row| row["id"].as_u64() == Some(retry_run))
        .map(payload)
        .unwrap();
    assert!(stored["started_at"].as_str().is_some_and(|v| !v.is_empty()));
    assert!(stored["ended_at"].as_str().is_some_and(|v| !v.is_empty()));

    harness.stop().await;
}

// ----------------------------------------------------------------------
// Journey C — materials and attachments
// ----------------------------------------------------------------------

#[tokio::test]
async fn journey_c_materials_and_attachments() {
    let mut harness = Harness::new();
    harness.start().await;
    let plan = harness.planned_goal("Materials").await;

    let bytes = b"e2e material payload".to_vec();
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let upload = harness
        .client
        .put(harness.url(&format!("/v1/attachments/{sha}")))
        .bearer_auth(&harness.token)
        .body(bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::OK);

    let attachment = json!({
        "name": "evidence.txt",
        "relative_path": format!("attachments/{sha}"),
        "media_type": "text/plain",
        "size": bytes.len(),
        "content_sha256": sha,
    });
    let added = harness
        .post_json(
            &format!("/v1/tasks/{}/materials/add", plan.collect_id),
            json!({ "attachments": [attachment.clone()] }),
        )
        .await;
    assert_eq!(
        added["result"]["task_id"].as_u64(),
        Some(plan.collect_id)
    );

    let after_add = harness.bootstrap().await;
    let stored = table_rows(&after_add, "tasks")
        .iter()
        .map(payload)
        .find(|task| task["id"].as_u64() == Some(plan.collect_id))
        .unwrap();
    assert_eq!(stored["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(stored["attachments"][0]["content_sha256"], json!(sha));

    // Download returns the exact content-addressed bytes.
    let download = harness.get(&format!("/v1/attachments/{sha}")).await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(download.bytes().await.unwrap().as_ref(), bytes.as_slice());

    // A valid SHA that the R2 Worker never stored maps to HTTP 404.
    let missing = "0".repeat(64);
    let absent = harness.get(&format!("/v1/attachments/{missing}")).await;
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);
    let absent_body: Value = absent.json().await.unwrap();
    assert_eq!(absent_body["code"], "not_found");

    // Removing the material clears the task attachment again.
    harness
        .post_json(
            &format!("/v1/tasks/{}/materials/remove", plan.collect_id),
            json!({ "index": 0 }),
        )
        .await;
    let after_remove = harness.bootstrap().await;
    let cleared = table_rows(&after_remove, "tasks")
        .iter()
        .map(payload)
        .find(|task| task["id"].as_u64() == Some(plan.collect_id))
        .unwrap();
    assert!(cleared["attachments"].as_array().unwrap().is_empty());

    harness.stop().await;
}

// ----------------------------------------------------------------------
// Journey D — publishing and archiving
// ----------------------------------------------------------------------

#[tokio::test]
async fn journey_d_publishing_and_archiving() {
    let mut harness = Harness::new();
    harness.start().await;
    let plan = harness.planned_goal("Publishing").await;

    // A completed run body is retrievable by id.
    let started = harness
        .post_json(&format!("/v1/tasks/{}/start", plan.collect_id), json!({}))
        .await;
    let collect_run = started["result"]["run_id"].as_u64().unwrap();
    wait_for_run_status(&harness, collect_run, "collect run", "Succeeded").await;
    let body = harness.run_body(collect_run).await;
    assert_eq!(body["run_id"].as_u64(), Some(collect_run));
    assert!(body["output"].as_str().unwrap().contains("Findings"));

    // Manual publication is wired but rejects an unconfigured repository.
    let publish = harness
        .post_status(&format!("/v1/topics/{}/publish", plan.topic_id), json!({}))
        .await;
    assert_eq!(publish.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let publish_body: Value = publish.json().await.unwrap();
    assert_eq!(publish_body["code"], "validation_failed");

    // Archiving a goal stops its active run.
    std::fs::write(harness.slow_marker(), b"slow").unwrap();
    let analyze = harness
        .post_json(&format!("/v1/tasks/{}/start", plan.analyze_id), json!({}))
        .await;
    let analyze_run = analyze["result"]["run_id"].as_u64().unwrap();
    wait_for_run_status(&harness, analyze_run, "running analyze", "Running").await;
    harness
        .post_json(&format!("/v1/goals/{}/archive", plan.goal_id), json!({}))
        .await;
    wait_for_run_status(&harness, analyze_run, "canceled analyze", "Cancelled").await;
    let archived = harness.bootstrap().await;
    let goal = table_rows(&archived, "tasks")
        .iter()
        .map(payload)
        .find(|task| task["id"].as_u64() == Some(plan.goal_id))
        .unwrap();
    assert_eq!(goal["archived"], true);

    // Archiving a topic stops a planning run that belongs to it.
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({ "project_id": plan.project_id, "name": "Archive topic" }),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
    let understand = harness
        .post_json(
            &format!("/v1/topics/{topic_id}/understand"),
            json!({ "input": "Which fixture run is stopped by archiving?" }),
        )
        .await;
    let understand_run = understand["result"]["run_id"].as_u64().unwrap();
    wait_for_run_status(&harness, understand_run, "running understanding", "Running").await;
    harness
        .patch_json(&format!("/v1/topics/{topic_id}"), json!({ "archived": true }))
        .await;
    wait_for_run_status(&harness, understand_run, "canceled understanding", "Cancelled").await;
    let archived = harness.bootstrap().await;
    assert!(
        table_rows(&archived, "topics")
            .iter()
            .map(payload)
            .any(|topic| topic["id"].as_u64() == Some(topic_id) && topic["archived"] == true),
        "topic archive flag missing"
    );

    harness.stop().await;
    harness.clear_slow_marker();
}

// ----------------------------------------------------------------------
// Journey E — warm-snapshot restart
// ----------------------------------------------------------------------

#[tokio::test]
async fn journey_e_warm_snapshot_restart_hydrates_incrementally() {
    let mut harness = Harness::new();
    harness.start().await;

    let project = harness
        .post_json("/v1/projects", json!({ "name": "Warm restart project" }))
        .await;
    let project_id = project["result"]["project_id"].as_u64().unwrap();
    let topic = harness
        .post_json(
            "/v1/topics",
            json!({ "project_id": project_id, "name": "Warm restart topic" }),
        )
        .await;
    let topic_id = topic["result"]["topic_id"].as_u64().unwrap();
    let before = harness.bootstrap().await;
    let durable_rev = before["server_rev"].as_u64().unwrap();
    assert!(durable_rev >= 1);

    let bootstrap_before = harness.worker.bootstrap_calls();
    let changes_before = harness.worker.changes_calls();
    harness.stop().await;

    harness.start().await;
    assert_eq!(
        harness.worker.bootstrap_calls(),
        bootstrap_before,
        "restart must resume from the warm snapshot instead of a full bootstrap"
    );
    assert!(
        harness.worker.changes_calls() > changes_before,
        "restart must request /v1/changes"
    );

    let after = harness.bootstrap().await;
    assert!(after["server_rev"].as_u64().unwrap() >= durable_rev);
    assert!(
        table_rows(&after, "topics")
            .iter()
            .map(payload)
            .any(|stored| stored["id"].as_u64() == Some(topic_id)),
        "warm snapshot lost the topic"
    );

    harness.stop().await;
}

// ----------------------------------------------------------------------
// Journey F — live WebSocket stream
// ----------------------------------------------------------------------

#[tokio::test]
async fn journey_f_live_stream_patches_and_monotonic_text() {
    let mut harness = Harness::new();
    harness.start().await;
    let initial_rev = harness.bootstrap().await["server_rev"].as_u64().unwrap();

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
    let sink = events.clone();
    tokio::spawn(async move {
        while let Some(Ok(message)) = socket_rx.next().await {
            if let Message::Text(text) = message
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                sink.lock().unwrap().push(value);
            }
        }
    });

    let plan = harness.planned_goal("Streaming").await;
    let started = harness
        .post_json(&format!("/v1/tasks/{}/start", plan.collect_id), json!({}))
        .await;
    let run_id = started["result"]["run_id"].as_u64().unwrap();
    wait_for_run_status(&harness, run_id, "streamed run", "Succeeded").await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let captured = events.lock().unwrap().clone();
    assert!(
        captured.iter().any(|event| event["type"] == "store_patched"),
        "expected store_patched, got {captured:?}"
    );

    let mut sequences: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for event in &captured {
        if event["type"] == "run_text_delta"
            && let (Some(run), Some(seq)) = (
                event["run_id"].as_u64(),
                event["seq"].as_u64(),
            )
        {
            sequences.entry(run).or_default().push(seq);
        }
    }
    assert!(
        !sequences.is_empty(),
        "expected run_text_delta events, got {captured:?}"
    );
    for (run, seqs) in &sequences {
        assert!(
            seqs.windows(2).all(|pair| pair[0] < pair[1]),
            "run {run} sequence numbers are not strictly increasing: {seqs:?}"
        );
    }
    assert!(
        sequences.values().any(|seqs| seqs.len() >= 2),
        "expected at least two text deltas to prove monotonic sequencing: {sequences:?}"
    );

    let _ = socket_tx.send(Message::Close(None)).await;
    harness.stop().await;
}

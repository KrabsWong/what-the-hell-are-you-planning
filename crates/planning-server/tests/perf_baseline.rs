//! Full-stack server + Cloudflare sync + Store performance baseline benchmark.
//!
//! Run with:
//!   cargo test --release -p planning-server --test perf_baseline -- --nocapture --ignored

mod common;

use common::MockCloudflare;
use planning_core::{
    domain::{AgentRun, Project, ProjectKind, Stage, Store, Task, Topic},
    remote_api::RemoteApi,
    remote_config::{MODE_SERVER, RemoteConfig},
    remote_storage::RemoteRuntime,
};
use planning_server::{ServerConfig, ServerRuntime, bootstrap, router};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::net::TcpListener;

const SERVER_TOKEN: &str = "perf-server-token";

fn build_realistic_store(
    projects: usize,
    topics_per_project: usize,
    tasks_per_topic: usize,
    runs_per_task: usize,
    body_bytes: usize,
) -> Store {
    let mut store = Store::empty();
    let sample_body = "Findings: ".to_owned() + &"x".repeat(body_bytes.saturating_sub(10));
    let mut next_topic_id = 100u64;
    let mut next_task_id = 10_000u64;
    let mut next_run_id = 100_000u64;

    for p in 1..=projects {
        let project_id = p as u64;
        store.push_project(Project {
            id: project_id,
            name: format!("Research Project {p}"),
            key: format!("PRJ{p}"),
            directory: format!("/tmp/project-{p}"),
            research_brief: format!("Brief for project {p}"),
            kind: ProjectKind::User,
        });
        for t in 0..topics_per_project {
            next_topic_id += 1;
            let topic_id = next_topic_id;
            store.push_topic(Topic {
                replanned_from: None,
                automation_id: None,
                id: topic_id,
                project_id,
                name: format!("Topic {p}-{t}: Deep dive on market dynamics"),
                archived: false,
            });
            for k in 0..tasks_per_topic {
                next_task_id += 1;
                let task_id = next_task_id;
                store.push_task(Task {
                    id: task_id,
                    created_at: "2026-12-01T00:00:00Z".into(),
                    automation_id: None,
                    title: format!("Task {k} for topic {topic_id}"),
                    description: "Analyze primary filings and synthesize findings.".into(),
                    project_id,
                    topic_id: Some(topic_id),
                    approved_plan: Some("Approved plan".into()),
                    stage: Stage::Done,
                    labels: vec!["research".into()],
                    due_date: String::new(),
                    parent_id: None,
                    comments: vec![],
                    activity: vec!["Completed".into()],
                    archived: false,
                    attachments: vec![],
                    research: None,
                });
                for r in 0..runs_per_task {
                    next_run_id += 1;
                    let run_id = next_run_id;
                    let run = AgentRun {
                        automation_occurrence_id: None,
                        planning_owner: None,
                        deadline_at: None,
                        auto_retry_attempt: 0,
                        retry_not_before: None,
                        project_plan: None,
                        id: run_id,
                        task_title: format!("Task {k}"),
                        directory: format!("/tmp/project-{p}"),
                        prompt: String::new(),
                        started_at: "2026-12-01T00:00:00Z".into(),
                        queued_at: "2026-12-01T00:00:00Z".into(),
                        workspace_source: None,
                        ended_at: Some("2026-12-01T00:05:00Z".into()),
                        session_id: None,
                        exit_code: Some(0),
                        task_id,
                        agent: "OpenCode".into(),
                        model: "deepseek/deepseek-v4-pro".into(),
                        stage: Stage::Done,
                        status: "Succeeded".into(),
                        logs: vec![],
                        output: if r == runs_per_task - 1 {
                            sample_body.clone()
                        } else {
                            "Intermediate run output".into()
                        },
                        attachments: vec![],
                        research_kind: None,
                        sources: vec![],
                        input_signature: String::new(),
                    };
                    store.push_run(run);
                }
            }
        }
    }
    store.into_durably_saved()
}

#[tokio::test]
#[ignore]
async fn perf_baseline_full_stack() {
    let projects = 10;
    let topics_per_project = 6;
    let tasks_per_topic = 10; // 600 tasks
    let runs_per_task = 2; // 1,200 runs
    let body_bytes = 16 * 1024; // 16 KiB

    let t0 = Instant::now();
    let store = build_realistic_store(
        projects,
        topics_per_project,
        tasks_per_topic,
        runs_per_task,
        body_bytes,
    );
    eprintln!(
        "[baseline] build_store(600 tasks, 1200 runs): {:?}",
        t0.elapsed()
    );

    // 1. Store::clone + lookups
    let t_clone = Instant::now();
    let mut cloned = store.clone();
    let clone_elapsed = t_clone.elapsed();
    let t_lookup = Instant::now();
    let mut found = 0usize;
    for i in 0..1000u64 {
        let tid = 10_001 + (i % 600);
        if cloned.task(tid).is_some() {
            found += 1;
        }
        let rid = 100_001 + (i % 1200);
        if cloned.run(rid).is_some() {
            found += 1;
        }
    }
    let lookup_elapsed = t_lookup.elapsed();
    eprintln!(
        "[baseline] Store::clone: {:?}, 2000x task/run lookups (found={found}): {:?}",
        clone_elapsed, lookup_elapsed
    );

    // 2. Store::merge_local_automations
    let local_auto = Store::empty();
    let t_merge = Instant::now();
    let _merged = Store::merge_local_automations(cloned, &local_auto).unwrap();
    eprintln!(
        "[baseline] Store::merge_local_automations: {:?}",
        t_merge.elapsed()
    );
    cloned = store.clone();

    // 3. Server bootstrap::snapshot_json serialization
    let t_snap = Instant::now();
    let snap = bootstrap::snapshot_json(&cloned);
    let snap_bytes = serde_json::to_vec(&snap).unwrap();
    let snap_elapsed = t_snap.elapsed();
    eprintln!(
        "[baseline] bootstrap::snapshot_json + encode: {:?} ({} bytes)",
        snap_elapsed,
        snap_bytes.len()
    );

    // 4. Seed MockCloudflare and boot planning-server
    let worker = MockCloudflare::start();
    let worker_client = reqwest::Client::new();
    let mut changes = Vec::new();
    for p in cloned.projects() {
        changes.push(json!({
            "table": "projects",
            "row": { "id": p.id, "position": 0, "kind": "user", "payload": serde_json::to_string(p).unwrap() }
        }));
    }
    for (i, t) in cloned.topics().iter().enumerate() {
        changes.push(json!({
            "table": "topics",
            "row": { "id": t.id, "position": i, "project_id": t.project_id, "payload": serde_json::to_string(t).unwrap() }
        }));
    }
    for (i, task) in cloned.tasks().iter().enumerate() {
        changes.push(json!({
            "table": "tasks",
            "row": { "id": task.id, "position": i, "project_id": task.project_id, "topic_id": task.topic_id, "stage": task.stage.key(), "archived": task.archived, "automation_id": task.automation_id, "payload": serde_json::to_string(task).unwrap() }
        }));
    }
    for (i, run) in cloned.runs().iter().enumerate() {
        let mut val = run.storage_value().unwrap();
        let output = val.as_object_mut().and_then(|o| o.remove("output")).and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        changes.push(json!({
            "table": "runs",
            "row": { "id": run.id, "position": i, "task_id": run.task_id, "occurrence_id": run.automation_occurrence_id, "status": run.status, "research_kind": run.research_kind.map(|k| k.label()), "has_body": !output.is_empty(), "body_bytes": output.len(), "payload": val.to_string() }
        }));
        if !output.is_empty() {
            changes.push(json!({
                "table": "run_bodies",
                "row": { "run_id": run.id, "body": output }
            }));
        }
    }
    for (idx, chunk) in changes.chunks(100).enumerate() {
        let resp = worker_client
            .post(format!("{}/v1/commit", worker.url()))
            .bearer_auth(common::WORKER_TOKEN)
            .json(&json!({
                "device_id": 99,
                "client_gen": (idx as u64) + 1,
                "expected_rev": idx as u64,
                "changes": chunk,
                "deletions": [],
                "metadata": [],
            }))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success(), "seed failed: {:?}", resp.text().await);
    }

    // 5. Measure RemoteRuntime::hydrate_from_server
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(data_dir.join("cache")).unwrap();
    let remote_cfg = RemoteConfig {
        api_base_url: worker.url(),
        auth_token: common::WORKER_TOKEN.into(),
        storage_mode: MODE_SERVER.into(),
        local_workspace_dir: data_dir.to_string_lossy().into_owned(),
        device_id: 2,
        device_name: "bench".into(),
        id_epoch_ms: planning_core::domain::REMOTE_ID_EPOCH_MS,
    };
    let api = tokio::task::spawn_blocking({
        let url = worker.url();
        move || RemoteApi::new(&url, common::WORKER_TOKEN).unwrap()
    })
    .await
    .unwrap();
    let rt = RemoteRuntime::for_server(remote_cfg, api, data_dir.clone(), 1);
    let t_hydrate = Instant::now();
    let (_rev, hydrated, _meta) = tokio::task::spawn_blocking(move || rt.hydrate_from_server().unwrap())
        .await
        .unwrap();
    eprintln!(
        "[baseline] RemoteRuntime::hydrate_from_server (600 tasks, 1200 runs): {:?} (tasks={})",
        t_hydrate.elapsed(),
        hydrated.tasks().len()
    );

    // 6. Boot real planning-server and measure GET /v1/bootstrap + POST /v1/projects + POST /v1/topics
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".into(),
        data_dir: tmp.path().join("srv"),
        auth_token_env: "PLANNING_PERF_UNUSED".into(),
        browser_enabled: false,
        opencode_path: "/bin/echo".into(),
        codex_path: "/bin/echo".into(),
        max_concurrent_runs: 1,
        default_model: Some("fixture/model".into()),
        default_agent: Some("OpenCode".into()),
        auth_token_value: Some(SERVER_TOKEN.into()),
        telegram: Default::default(),
        attachment_cache_max_bytes: None,
        cloudflare: worker.cloudflare_config(),
    };
    let t_boot = Instant::now();
    let server_rt = ServerRuntime::boot(config).unwrap();
    eprintln!("[baseline] ServerRuntime::boot: {:?}", t_boot.elapsed());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(server_rt.state.clone());
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Warmup + measure GET /v1/bootstrap (10 iterations)
    let mut boot_times = Vec::new();
    for i in 0..10 {
        let t = Instant::now();
        let res = client
            .get(format!("{base}/v1/bootstrap"))
            .bearer_auth(SERVER_TOKEN)
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success());
        let bytes = res.bytes().await.unwrap();
        let elapsed = t.elapsed();
        if i >= 2 {
            boot_times.push(elapsed);
        }
        if i == 0 {
            eprintln!("[baseline] GET /v1/bootstrap payload: {} bytes", bytes.len());
        }
    }
    boot_times.sort();
    eprintln!(
        "[baseline] GET /v1/bootstrap (p50={:?}, max={:?})",
        boot_times[boot_times.len() / 2],
        boot_times.last().unwrap()
    );

    // Measure POST /v1/projects (20 sequential commands)
    let mut cmd_times = Vec::new();
    for i in 0..20 {
        let t = Instant::now();
        let res = client
            .post(format!("{base}/v1/projects"))
            .bearer_auth(SERVER_TOKEN)
            .header("Idempotency-Key", format!("perf-proj-{i}"))
            .json(&json!({ "name": format!("Perf Project {i}") }))
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success(), "post project failed: {}", res.status());
        let _body: Value = res.json().await.unwrap();
        cmd_times.push(t.elapsed());
    }
    cmd_times.sort();
    eprintln!(
        "[baseline] POST /v1/projects + Cloudflare commit (p50={:?}, p95={:?}, max={:?})",
        cmd_times[cmd_times.len() / 2],
        cmd_times[(cmd_times.len() * 95) / 100],
        cmd_times.last().unwrap()
    );

    server_handle.abort();
    drop(server_rt);
    let _ = Duration::from_secs(0);
    let _ = PathBuf::new();
}

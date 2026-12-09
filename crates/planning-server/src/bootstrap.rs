//! SQLite-v4-compatible bootstrap projection for thin clients.
//!
//! Payload columns are JSON strings, matching `sqlite_v4::store_from_remote_bootstrap`.
//! Run bodies are deliberately excluded; clients fetch them lazily.

use bytes::Bytes;
use planning_core::{domain::{ProjectKind, Store}, server_protocol::ServerCapabilities};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
struct BootstrapEnvelope<'a> {
    server_rev: u64,
    snapshot: BootstrapSnapshot<'a>,
    server_capabilities: &'a ServerCapabilities,
}

#[derive(Serialize)]
struct BootstrapSnapshot<'a> {
    meta: Vec<MetaRow>,
    projects: Vec<ProjectRow>,
    topics: Vec<TopicRow>,
    research_requests: Vec<RequestRow>,
    tasks: Vec<TaskRow<'a>>,
    runs: Vec<RunRow<'a>>,
    policies: Vec<PolicyRow>,
    publications: Vec<PublicationRow<'a>>,
    notification_jobs: Vec<NotificationRow<'a>>,
}

#[derive(Serialize)]
struct MetaRow {
    key: &'static str,
    payload: String,
}

#[derive(Serialize)]
struct ProjectRow {
    position: u64,
    id: u64,
    kind: &'static str,
    payload: String,
}

#[derive(Serialize)]
struct TopicRow {
    position: u64,
    id: u64,
    project_id: u64,
    payload: String,
}

#[derive(Serialize)]
struct RequestRow {
    position: u64,
    id: u64,
    project_id: u64,
    topic_id: Option<u64>,
    payload: String,
}

#[derive(Serialize)]
struct TaskRow<'a> {
    position: u64,
    id: u64,
    project_id: u64,
    topic_id: Option<u64>,
    stage: &'a str,
    archived: bool,
    automation_id: Option<u64>,
    payload: String,
}

#[derive(Serialize)]
struct PolicyRow {
    position: u64,
    stage: u8,
    payload: String,
}

#[derive(Serialize)]
struct RunRow<'a> {
    position: u64,
    id: u64,
    task_id: u64,
    occurrence_id: Option<u64>,
    status: &'a str,
    research_kind: Option<&'static str>,
    has_body: bool,
    body_bytes: usize,
    payload: String,
}

#[derive(Serialize)]
struct PublicationRow<'a> {
    position: u64,
    id: &'a str,
    topic: u64,
    payload: String,
}

#[derive(Serialize)]
struct NotificationRow<'a> {
    position: u64,
    id: &'a str,
    payload: String,
}

pub fn response_bytes(
    store: &Store,
    server_rev: u64,
    capabilities: &ServerCapabilities,
) -> Bytes {
    let meta = vec![
        MetaRow { key: "next_id", payload: serde_json::to_string(&store.next_id()).unwrap_or_default() },
        MetaRow { key: "run_id_floor", payload: serde_json::to_string(&store.run_id_floor()).unwrap_or_default() },
        MetaRow { key: "opencode_path", payload: serde_json::to_string(store.opencode_path()).unwrap_or_default() },
        MetaRow { key: "default_model", payload: serde_json::to_string(store.default_model()).unwrap_or_default() },
        MetaRow { key: "model_profiles", payload: serde_json::to_string(store.model_profiles()).unwrap_or_default() },
        MetaRow { key: "active_model_profile", payload: serde_json::to_string(store.active_model_profile()).unwrap_or_default() },
        MetaRow { key: "max_concurrent_runs", payload: serde_json::to_string(&store.max_concurrent_runs()).unwrap_or_default() },
        MetaRow { key: "max_concurrent_automations", payload: serde_json::to_string(&store.max_concurrent_automations()).unwrap_or_default() },
        MetaRow { key: "research_config", payload: serde_json::to_string(store.research_config()).unwrap_or_default() },
        MetaRow { key: "appearance", payload: serde_json::to_string(&store.appearance()).unwrap_or_default() },
        MetaRow { key: "liquid_glass", payload: serde_json::to_string(&store.liquid_glass()).unwrap_or_default() },
        MetaRow { key: "interface_language", payload: serde_json::to_string(&store.interface_language()).unwrap_or_default() },
        MetaRow { key: "last_active_project", payload: serde_json::to_string(&store.last_active_project()).unwrap_or_default() },
        MetaRow { key: "automation_schema_version", payload: serde_json::to_string(&store.automation_schema_version()).unwrap_or_default() },
        MetaRow { key: "report_publishing", payload: serde_json::to_string(store.report_publishing()).unwrap_or_default() },
        MetaRow { key: "recovery_snapshot", payload: serde_json::to_string(store.recovery_snapshot()).unwrap_or_default() },
        MetaRow { key: "notification_config", payload: serde_json::to_string(store.notification_config()).unwrap_or_default() },
        MetaRow { key: "notification_jobs", payload: serde_json::to_string(store.notification_jobs()).unwrap_or_default() },
        MetaRow { key: "execution_state_version", payload: "3".into() },
    ];
    let projects = store
        .projects()
        .iter()
        .enumerate()
        .filter(|(_, project)| project.kind == ProjectKind::User)
        .map(|(position, project)| ProjectRow {
            position: position as u64,
            id: project.id,
            kind: "user",
            payload: serde_json::to_string(project).unwrap_or_default(),
        })
        .collect();
    let topics = store
        .topics()
        .iter()
        .enumerate()
        .map(|(position, topic)| TopicRow {
            position: position as u64,
            id: topic.id,
            project_id: topic.project_id,
            payload: serde_json::to_string(topic).unwrap_or_default(),
        })
        .collect();
    let research_requests = store
        .research_requests()
        .iter()
        .enumerate()
        .map(|(position, request)| RequestRow {
            position: position as u64,
            id: request.id,
            project_id: request.project_id,
            topic_id: request.topic_id,
            payload: serde_json::to_string(request).unwrap_or_default(),
        })
        .collect();
    let tasks = store
        .tasks()
        .iter()
        .enumerate()
        .map(|(position, task)| TaskRow {
            position: position as u64,
            id: task.id,
            project_id: task.project_id,
            topic_id: task.topic_id,
            stage: task.stage.key(),
            archived: task.archived,
            automation_id: task.automation_id,
            payload: serde_json::to_string(task).unwrap_or_default(),
        })
        .collect();
    let policies = store
        .policies()
        .iter()
        .enumerate()
        .map(|(position, policy)| PolicyRow {
            position: position as u64,
            stage: policy.stage as u8,
            payload: serde_json::to_string(policy).unwrap_or_default(),
        })
        .collect();
    let runs = store
        .runs()
        .iter()
        .enumerate()
        .map(|(position, run)| {
            // Serialize a borrowed view without output to avoid allocating a Value DOM.
            let has_body = !run.output.is_empty();
            let body_bytes = run.output.len();
            let mut payload = run.storage_value().unwrap_or_else(|_| json!({}));
            if let Some(object) = payload.as_object_mut() {
                object.remove("output");
            }
            RunRow {
                position: position as u64,
                id: run.id,
                task_id: run.task_id,
                occurrence_id: run.automation_occurrence_id,
                status: &run.status,
                research_kind: run.research_kind.map(|kind| kind.label()),
                has_body,
                body_bytes,
                payload: payload.to_string(),
            }
        })
        .collect();
    let publications = store
        .publications()
        .iter()
        .enumerate()
        .map(|(position, publication)| PublicationRow {
            position: position as u64,
            id: &publication.id,
            topic: publication.topic,
            payload: serde_json::to_string(publication).unwrap_or_default(),
        })
        .collect();
    let notification_jobs = store
        .notification_jobs()
        .iter()
        .enumerate()
        .map(|(position, job)| NotificationRow {
            position: position as u64,
            id: &job.id,
            payload: serde_json::to_string(job).unwrap_or_default(),
        })
        .collect();

    let envelope = BootstrapEnvelope {
        server_rev,
        snapshot: BootstrapSnapshot {
            meta,
            projects,
            topics,
            research_requests,
            tasks,
            runs,
            policies,
            publications,
            notification_jobs,
        },
        server_capabilities: capabilities,
    };
    let bytes = serde_json::to_vec(&envelope).unwrap_or_else(|_| b"{}".to_vec());
    Bytes::from(bytes)
}

pub fn snapshot_json(store: &Store) -> Value {
    json!({
        "meta": meta_rows(store),
        "projects": project_rows(store),
        "topics": topic_rows(store),
        "research_requests": request_rows(store),
        "tasks": task_rows(store),
        "runs": run_rows(store),
        "policies": policy_rows(store),
        "publications": publication_rows(store),
        "notification_jobs": notification_rows(store),
    })
}

fn meta_rows(store: &Store) -> Vec<Value> {
    let values = vec![
        ("next_id", json!(store.next_id())),
        ("run_id_floor", json!(store.run_id_floor())),
        ("opencode_path", json!(store.opencode_path())),
        ("default_model", json!(store.default_model())),
        ("model_profiles", json!(store.model_profiles())),
        ("active_model_profile", json!(store.active_model_profile())),
        ("max_concurrent_runs", json!(store.max_concurrent_runs())),
        (
            "max_concurrent_automations",
            json!(store.max_concurrent_automations()),
        ),
        ("research_config", json!(store.research_config())),
        ("appearance", json!(store.appearance())),
        ("liquid_glass", json!(store.liquid_glass())),
        ("interface_language", json!(store.interface_language())),
        ("last_active_project", json!(store.last_active_project())),
        (
            "automation_schema_version",
            json!(store.automation_schema_version()),
        ),
        ("report_publishing", json!(store.report_publishing())),
        ("recovery_snapshot", json!(store.recovery_snapshot())),
        ("notification_config", json!(store.notification_config())),
        ("notification_jobs", json!(store.notification_jobs())),
        (
            "execution_state_version",
            json!(3u64),
        ),
    ];
    values
        .into_iter()
        .map(|(key, value)| {
            json!({
                "key": key,
                "payload": value.to_string(),
            })
        })
        .collect()
}

fn project_rows(store: &Store) -> Vec<Value> {
    store
        .projects()
        .iter()
        .enumerate()
        .filter(|(_, project)| project.kind == ProjectKind::User)
        .map(|(position, project)| {
            json!({
                "position": position as u64,
                "id": project.id,
                "kind": "user",
                "payload": serde_json::to_string(project).unwrap_or_default(),
            })
        })
        .collect()
}

fn topic_rows(store: &Store) -> Vec<Value> {
    store
        .topics()
        .iter()
        .enumerate()
        .map(|(position, topic)| {
            json!({
                "position": position as u64,
                "id": topic.id,
                "project_id": topic.project_id,
                "payload": serde_json::to_string(topic).unwrap_or_default(),
            })
        })
        .collect()
}

fn request_rows(store: &Store) -> Vec<Value> {
    store
        .research_requests()
        .iter()
        .enumerate()
        .map(|(position, request)| {
            json!({
                "position": position as u64,
                "id": request.id,
                "project_id": request.project_id,
                "topic_id": request.topic_id,
                "payload": serde_json::to_string(request).unwrap_or_default(),
            })
        })
        .collect()
}

fn task_rows(store: &Store) -> Vec<Value> {
    store
        .tasks()
        .iter()
        .enumerate()
        .map(|(position, task)| {
            json!({
                "position": position as u64,
                "id": task.id,
                "project_id": task.project_id,
                "topic_id": task.topic_id,
                "stage": task.stage.key(),
                "archived": task.archived,
                "automation_id": task.automation_id,
                "payload": serde_json::to_string(task).unwrap_or_default(),
            })
        })
        .collect()
}

fn policy_rows(store: &Store) -> Vec<Value> {
    store
        .policies()
        .iter()
        .enumerate()
        .map(|(position, policy)| {
            json!({
                "position": position as u64,
                "stage": policy.stage as u8,
                "payload": serde_json::to_string(policy).unwrap_or_default(),
            })
        })
        .collect()
}

fn run_rows(store: &Store) -> Vec<Value> {
    store
        .runs()
        .iter()
        .enumerate()
        .map(|(position, run)| {
            let mut payload = run.storage_value().unwrap_or_else(|_| json!({}));
            let output = payload
                .as_object_mut()
                .and_then(|object| object.remove("output"))
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            json!({
                "position": position as u64,
                "id": run.id,
                "task_id": run.task_id,
                "occurrence_id": run.automation_occurrence_id,
                "status": run.status,
                "research_kind": run.research_kind.map(|kind| kind.label()),
                "has_body": !output.is_empty(),
                "body_bytes": output.len(),
                "payload": payload.to_string(),
            })
        })
        .collect()
}

fn publication_rows(store: &Store) -> Vec<Value> {
    store
        .publications()
        .iter()
        .enumerate()
        .map(|(position, publication)| {
            json!({
                "position": position as u64,
                "id": publication.id,
                "topic": publication.topic,
                "payload": serde_json::to_string(publication).unwrap_or_default(),
            })
        })
        .collect()
}

fn notification_rows(store: &Store) -> Vec<Value> {
    store
        .notification_jobs()
        .iter()
        .enumerate()
        .map(|(position, job)| {
            json!({
                "position": position as u64,
                "id": job.id,
                "payload": serde_json::to_string(job).unwrap_or_default(),
            })
        })
        .collect()
}

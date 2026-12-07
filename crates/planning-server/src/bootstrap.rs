//! SQLite-v4-compatible bootstrap projection for thin clients.
//!
//! Payload columns are JSON strings, matching `sqlite_v4::store_from_remote_bootstrap`.
//! Run bodies are deliberately excluded; clients fetch them lazily.

use planning_core::domain::{ProjectKind, Store};
use serde_json::{Value, json};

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
        ("publications", json!(store.publications())),
        ("notification_config", json!(store.notification_config())),
        ("notification_jobs", json!(store.notification_jobs())),
        ("topics", json!(store.topics())),
        ("research_requests", json!(store.research_requests())),
        (
            planning_core::legacy_execution_migration::EXECUTION_STATE_VERSION_META_KEY,
            json!(planning_core::legacy_execution_migration::CURRENT_EXECUTION_STATE_VERSION),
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

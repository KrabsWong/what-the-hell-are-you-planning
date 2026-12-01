//! Cloud-primary storage adapter.
//!
//! `RemoteStorage` implements the same `CommitSink` contract as the local
//! SQLite backend. The ordered journal, UI receipts and optimistic store stay
//! unchanged; only the durable target changes.

use crate::automation::AutomationOccurrence;
use crate::automation_activity::occurrence_activity;
use crate::domain::Store;
use crate::persistence_journal::{
    CommitSink, EntityChange, EntityKey, EntityPayload, MetadataDelta, StagedGroup,
};
use crate::remote_api::{CommitResponse, RemoteApi, RemoteError};
use crate::remote_config::RemoteConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

const LEASE_TTL_SEC: u64 = 3600;

pub(crate) struct RemoteSession {
    pub runtime: RemoteRuntime,
    pub store: Store,
}

#[derive(Clone)]
pub(crate) struct RemoteRuntime {
    pub config: RemoteConfig,
    pub api: RemoteApi,
    rev: Arc<AtomicU64>,
    pub meta_cache: BTreeMap<String, Value>,
    pub data_dir: PathBuf,
    pub workspace: u64,
}

impl RemoteRuntime {
    pub(crate) fn rev(&self) -> u64 {
        self.rev.load(Ordering::Relaxed)
    }

    pub(crate) fn set_rev(&self, rev: u64) {
        self.rev.fetch_max(rev, Ordering::Relaxed);
    }

    /// Fetch a complete snapshot and decode it into a clean in-memory store.
    /// Used by idle cross-device refresh; the disposable SQLite file is removed
    /// before returning.
    pub(crate) fn hydrate_from_server(
        &self,
    ) -> Result<(u64, Store, BTreeMap<String, Value>), String> {
        let mut bootstrap = self
            .api
            .bootstrap()
            .map_err(|error| format!("Cannot refresh remote workspace: {error}"))?;
        let temporary = refresh_database_path(&self.data_dir);
        let (rev, mut store, meta_cache) =
            decode_remote_bootstrap(&self.data_dir, &temporary, &mut bootstrap)?;
        store.set_remote_device_id(self.config.device_id, self.config.id_epoch_ms);
        Ok((rev, store, meta_cache))
    }
}

fn decode_remote_bootstrap(
    data_dir: &Path,
    temporary: &Path,
    bootstrap: &mut Value,
) -> Result<(u64, Store, BTreeMap<String, Value>), String> {
    let rev = bootstrap
        .get("server_rev")
        .and_then(Value::as_u64)
        .ok_or("Remote bootstrap did not include server_rev.")?;
    merge_local_settings(bootstrap, data_dir);
    let meta_cache = bootstrap_meta(bootstrap);
    let mut store =
        crate::sqlite_v4::store_from_remote_bootstrap(data_dir, temporary, bootstrap)?;
    crate::persistence_live::normalize_loaded(&mut store)?;
    Ok((rev, store, meta_cache))
}

pub(crate) fn open_session(mut config: RemoteConfig) -> Result<RemoteSession, String> {
    let api = RemoteApi::new(&config.api_base_url, &config.auth_token)?;
    ensure_device(&api, &mut config)?;
    let mut bootstrap = api
        .bootstrap()
        .map_err(|error| format!("Cannot hydrate remote workspace: {error}"))?;
    let data_dir = config.data_dir();
    std::fs::create_dir_all(data_dir.join("cache"))
        .map_err(|error| format!("Cannot create remote workspace cache: {error}"))?;
    let temporary = data_dir.join("cache/remote-bootstrap.sqlite3");
    let (expected_rev, mut store, meta_cache) =
        decode_remote_bootstrap(&data_dir, &temporary, &mut bootstrap)?;
    store.set_remote_device_id(config.device_id, config.id_epoch_ms);
    let workspace = synthetic_workspace();
    configure_attachments(api.clone(), data_dir.join("cache/attachments"))?;
    let rev = Arc::new(AtomicU64::new(expected_rev));
    Ok(RemoteSession {
        runtime: RemoteRuntime {
            config,
            api,
            rev,
            meta_cache,
            data_dir,
            workspace,
        },
        store,
    })
}

fn refresh_database_path(data_dir: &Path) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    data_dir.join("cache").join(format!(
        "remote-refresh-{}-{sequence}.sqlite3",
        std::process::id()
    ))
}

/// Preserve machine-local preferences from an existing v4 workspace when the
/// same Mac switches to cloud-primary mode. Migration deliberately strips
/// these fields from D1.
fn merge_local_settings(bootstrap: &mut Value, data_dir: &Path) {
    let Some(rows) = bootstrap.get_mut("meta").and_then(Value::as_array_mut) else {
        return;
    };
    let path = data_dir.join("workspace.sqlite3");
    if path.is_file()
        && let Ok(connection) =
            rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    {
        for key in [
            "opencode_path",
            "appearance",
            "liquid_glass",
            "interface_language",
            "last_active_project",
        ] {
            if let Ok(payload) =
                connection.query_row("SELECT payload FROM meta WHERE key=?1", [key], |row| {
                    row.get::<_, String>(0)
                })
            {
                set_bootstrap_meta(rows, key, payload);
            }
        }
    }
    let sidecar = machine_local_path(data_dir);
    let Ok(payload) = std::fs::read(sidecar) else {
        return;
    };
    let Ok(values) = serde_json::from_slice::<BTreeMap<String, Value>>(&payload) else {
        return;
    };
    for (key, value) in values {
        set_bootstrap_meta(rows, &key, value.to_string());
    }
}

fn set_bootstrap_meta(rows: &mut Vec<Value>, key: &str, payload: String) {
    if let Some(row) = rows
        .iter_mut()
        .find(|row| row.get("key").and_then(Value::as_str) == Some(key))
    {
        row["payload"] = Value::String(payload);
    } else {
        rows.push(json!({ "key": key, "payload": payload, "rev": 0 }));
    }
}

fn machine_local_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cache/machine-local.json")
}

fn is_machine_local(field: &str) -> bool {
    matches!(
        field,
        "opencode_path"
            | "appearance"
            | "liquid_glass"
            | "interface_language"
            | "last_active_project"
    )
}

fn record_machine_local(root: &Path, key: &str, value: &Value) -> Result<(), String> {
    let path = machine_local_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Cannot create machine-local settings folder: {error}"))?;
    }
    let mut values = std::fs::read(&path)
        .ok()
        .and_then(|payload| serde_json::from_slice::<BTreeMap<String, Value>>(&payload).ok())
        .unwrap_or_default();
    values.insert(key.to_owned(), value.clone());
    let payload = serde_json::to_vec_pretty(&values)
        .map_err(|error| format!("Cannot encode machine-local settings: {error}"))?;
    let temporary = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|error| format!("Cannot write machine-local settings: {error}"))?;
    use std::io::Write;
    file.write_all(&payload)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("Cannot write machine-local settings: {error}"))?;
    drop(file);
    std::fs::rename(&temporary, &path)
        .map_err(|error| format!("Cannot install machine-local settings: {error}"))?;
    Ok(())
}

fn ensure_device(api: &RemoteApi, config: &mut RemoteConfig) -> Result<(), String> {
    if config.device_id != 0 {
        return Ok(());
    }
    let name = if config.device_name.trim().is_empty() {
        crate::remote_config::default_device_name()
    } else {
        config.device_name.trim().to_owned()
    };
    let response = api
        .register_device(&name, "macos")
        .map_err(|error| format!("Cannot register this device: {error}"))?;
    let device_id = response
        .get("device_id")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or("Device registration returned no usable device_id.")?;
    if let Some(id_epoch_ms) = response.get("id_epoch_ms").and_then(Value::as_u64) {
        config.id_epoch_ms = id_epoch_ms;
    }
    config.device_id = device_id;
    config.device_name = name;
    config.save()?;
    Ok(())
}

fn bootstrap_meta(bootstrap: &Value) -> BTreeMap<String, Value> {
    let mut meta = BTreeMap::new();
    if let Some(rows) = bootstrap.get("meta").and_then(Value::as_array) {
        for row in rows {
            let Some(key) = row.get("key").and_then(Value::as_str) else {
                continue;
            };
            let payload = row.get("payload").and_then(Value::as_str).unwrap_or("null");
            if let Ok(value) = serde_json::from_str(payload) {
                meta.insert(key.to_owned(), value);
            }
        }
    }
    // Requests are stored in a table, but `EnsureResearchRequest` needs the
    // complete revision history to decide whether an older dispatch may
    // overwrite a newer request. Seed that cache from the table because the
    // migration intentionally removes the meta copy.
    if let Some(values) = bootstrap_table_values(bootstrap, "research_requests") {
        meta.insert("research_requests".into(), Value::Array(values));
    }
    // Publications are table-backed on the remote side. Keep the revision
    // cache aligned with the table so a stale migration-era meta copy can
    // never drive deletion detection.
    if let Some(values) = bootstrap_table_values(bootstrap, "publications") {
        meta.insert("publications".into(), Value::Array(values));
    }
    meta
}

fn bootstrap_table_values(bootstrap: &Value, table: &str) -> Option<Vec<Value>> {
    let rows = bootstrap.get(table)?.as_array()?;
    let mut rows = rows.iter().collect::<Vec<_>>();
    rows.sort_by_key(|row| row.get("position").and_then(Value::as_u64).unwrap_or(0));
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let payload = row.get("payload")?.as_str()?;
        let value = serde_json::from_str(payload).ok()?;
        values.push(value);
    }
    Some(values)
}

fn synthetic_workspace() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos() as u64)
        .unwrap_or(1);
    (nanos ^ (u64::from(std::process::id()) << 32) ^ 0xA5A5_5A5A_1234_5678) & (i64::MAX as u64)
}

pub(crate) struct RemoteStorage {
    api: Box<dyn CommitTransport + Send>,
    root: PathBuf,
    device_id: u32,
    expected_rev: u64,
    rev: Arc<AtomicU64>,
    meta_cache: BTreeMap<String, Value>,
    workspace: u64,
    client_seq: u64,
    client_nonce: u64,
    client_generations: BTreeMap<u64, u64>,
}

trait CommitTransport {
    fn bootstrap(&self) -> Result<Value, RemoteError>;
    fn commit(&self, body: &Value) -> Result<CommitResponse, RemoteError>;
}

impl CommitTransport for RemoteApi {
    fn bootstrap(&self) -> Result<Value, RemoteError> {
        RemoteApi::bootstrap(self)
    }

    fn commit(&self, body: &Value) -> Result<CommitResponse, RemoteError> {
        RemoteApi::commit(self, body)
    }
}

impl RemoteStorage {
    pub(crate) fn new(session: &RemoteRuntime) -> Self {
        let client_nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| u64::from(value.subsec_nanos()))
            .unwrap_or(1)
            ^ (u64::from(std::process::id()) << 20);
        Self {
            api: Box::new(session.api.clone()),
            root: session.data_dir.clone(),
            device_id: session.config.device_id,
            expected_rev: session.rev(),
            rev: session.rev.clone(),
            meta_cache: session.meta_cache.clone(),
            workspace: session.workspace,
            client_seq: 0,
            client_nonce,
            client_generations: BTreeMap::new(),
        }
    }

    fn client_generation(&mut self, generation: u64) -> u64 {
        if let Some(value) = self.client_generations.get(&generation) {
            return *value;
        }
        self.client_seq = self.client_seq.wrapping_add(1);
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(1);
        let value = (seconds << 20) | ((self.client_seq ^ self.client_nonce) & 0xF_FFFF);
        self.client_generations.insert(generation, value);
        if self.client_generations.len() > 256 {
            let oldest = self
                .client_generations
                .keys()
                .next()
                .copied()
                .unwrap_or(generation);
            self.client_generations.remove(&oldest);
        }
        value
    }

    fn refresh_from_server(&mut self) -> Result<(), RemoteError> {
        let bootstrap = self.api.bootstrap()?;
        let latest = bootstrap
            .get("server_rev")
            .and_then(Value::as_u64)
            .ok_or_else(|| RemoteError {
                status: None,
                message: "Remote bootstrap did not include server_rev.".into(),
            })?;
        self.expected_rev = latest;
        self.rev.fetch_max(latest, Ordering::Relaxed);
        self.meta_cache = bootstrap_meta(&bootstrap);
        Ok(())
    }

    pub(crate) fn sync_remote_state(
        &mut self,
        server_rev: u64,
        meta_cache: BTreeMap<String, Value>,
    ) {
        if server_rev >= self.expected_rev {
            self.expected_rev = server_rev;
            self.rev.fetch_max(server_rev, Ordering::Relaxed);
            self.meta_cache = meta_cache;
        }
    }

    fn commit_payload(
        &mut self,
        changes: &[Value],
        deletions: &[Value],
        metadata: &[Value],
        client_gen: u64,
    ) -> Result<CommitResponse, RemoteError> {
        let body = json!({
            "device_id": self.device_id,
            "client_gen": client_gen,
            "expected_rev": self.expected_rev,
            "changes": changes,
            "deletions": deletions,
            "metadata": metadata,
        });
        self.api.commit(&body)
    }
}

impl CommitSink for RemoteStorage {
    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        if group.workspace() != self.workspace {
            return Err("remote storage workspace identity changed".into());
        }
        // Build the payload exactly once. Rebuilding it after a 409 would
        // recompute collection deletions against the peer's refreshed state
        // and could delete rows another device just created.
        let mut cache = self.meta_cache.clone();
        let (mut changes, deletions, metadata) =
            group_payload(group, &self.root, &mut cache, self.expected_rev + 1)?;
        let client_gen = self.client_generation(group.generation());
        let mut conflicted = false;
        loop {
            match self.commit_payload(&changes, &deletions, &metadata, client_gen) {
                Ok(response) => {
                    self.expected_rev = response.server_rev;
                    self.rev.store(response.server_rev, Ordering::Relaxed);
                    if conflicted {
                        // The retry payload was based on our pre-conflict
                        // cache. Reload so the next group starts from the
                        // server's merged state rather than our stale view.
                        self.refresh_from_server()
                            .map_err(|error| error.to_string())?;
                    } else {
                        self.meta_cache = cache;
                    }
                    return Ok(());
                }
                Err(error) if error.is_conflict() && !conflicted => {
                    self.refresh_from_server()
                        .map_err(|error| error.to_string())?;
                    // The retry lands at a new revision; keep occurrence
                    // activity watermarks consistent with it.
                    for change in &mut changes {
                        if change.get("table").and_then(Value::as_str)
                            == Some("automation_occurrences")
                        {
                            if let Some(row) = change.get_mut("row") {
                                row["activity_seq"] = json!(self.expected_rev + 1);
                            }
                        }
                    }
                    conflicted = true;
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
}

fn group_payload(
    group: &StagedGroup,
    root: &Path,
    meta_cache: &mut BTreeMap<String, Value>,
    activity_seq: u64,
) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>), String> {
    let mut changes = Vec::new();
    let mut deletions = Vec::new();
    let mut metadata = Vec::new();
    for change in group.changes() {
        match change {
            EntityChange::Upsert(payload) => {
                if let EntityPayload::ResearchRequest(request) = payload {
                    upsert_cached_research_request(meta_cache, request)?;
                }
                push_upsert(payload, root, activity_seq, &mut changes, &mut deletions)?;
            }
            EntityChange::Delete(key) => {
                if let EntityKey::ResearchRequest(id) = key {
                    remove_cached_research_request(meta_cache, *id);
                }
                if matches!(key, EntityKey::Run(_)) {
                    if let EntityKey::Run(id) = key {
                        deletions.push(json!({ "table": "run_bodies", "key": id }));
                    }
                }
                deletions.push(json!({ "table": key_table(*key), "key": key_value(*key) }));
            }
            EntityChange::PlanRequestMapping {
                request_id,
                revision,
                run_id,
            } => {
                let key = format!("request_plan:{request_id}:{revision}");
                if meta_cache
                    .get(&key)
                    .and_then(Value::as_u64)
                    .is_some_and(|current| current > *run_id)
                {
                    continue;
                }
                let value = json!(*run_id);
                meta_cache.insert(key.clone(), value.clone());
                metadata.push(json!({ "key": key, "payload": value.to_string() }));
            }
            EntityChange::EnsureResearchRequest(request) => {
                let replace = should_replace_cached_research_request(meta_cache, request);
                if replace {
                    upsert_cached_research_request(meta_cache, request)?;
                    // Requests are table-backed on the remote side. Keep the
                    // table row authoritative instead of writing a partial
                    // meta collection that later readers would have to merge.
                    changes.push(research_request_row(request)?);
                }
            }
        }
    }
    for delta in group.metadata() {
        let value = crate::sqlite_v4::metadata_value(delta)?;
        if let MetadataDelta::Publications(publications) = delta {
            let previous = meta_cache
                .get("publications")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let current = publications
                .iter()
                .map(|publication| publication.id.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            for (position, publication) in publications.iter().enumerate() {
                let payload =
                    serde_json::to_string(publication).map_err(|error| error.to_string())?;
                changes.push(json!({
                    "table": "publications",
                    "row": {
                        "position": position,
                        "id": publication.id,
                        "payload": payload,
                    }
                }));
            }
            for old in previous {
                if let Some(id) = old.get("id").and_then(Value::as_str) {
                    if !current.contains(id) {
                        deletions.push(json!({ "table": "publications", "key": id }));
                    }
                }
            }
            meta_cache.insert("publications".into(), value);
            continue;
        }
        meta_cache.insert(delta.field().to_owned(), value.clone());
        if is_machine_local(delta.field()) {
            record_machine_local(root, delta.field(), &value)?;
            continue;
        }
        metadata.push(json!({ "key": delta.field(), "payload": value.to_string() }));
    }
    Ok((changes, deletions, metadata))
}

fn should_replace_cached_research_request(
    meta_cache: &BTreeMap<String, Value>,
    request: &crate::request_planning::ResearchRequest,
) -> bool {
    let Some(values) = meta_cache.get("research_requests").and_then(Value::as_array) else {
        return true;
    };
    let Some(existing) = values
        .iter()
        .find(|value| value.get("id").and_then(Value::as_u64) == Some(request.id))
    else {
        return true;
    };
    existing
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        < u64::from(request.revision)
}

fn upsert_cached_research_request(
    meta_cache: &mut BTreeMap<String, Value>,
    request: &crate::request_planning::ResearchRequest,
) -> Result<(), String> {
    let mut values = meta_cache
        .get("research_requests")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let value = serde_json::to_value(request).map_err(|error| error.to_string())?;
    if let Some(existing) = values
        .iter_mut()
        .find(|item| item.get("id").and_then(Value::as_u64) == Some(request.id))
    {
        *existing = value;
    } else {
        values.push(value);
    }
    meta_cache.insert("research_requests".into(), Value::Array(values));
    Ok(())
}

fn remove_cached_research_request(meta_cache: &mut BTreeMap<String, Value>, id: u64) {
    let Some(values) = meta_cache
        .get_mut("research_requests")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    values.retain(|item| item.get("id").and_then(Value::as_u64) != Some(id));
}

fn push_upsert(
    payload: &EntityPayload,
    root: &Path,
    activity_seq: u64,
    changes: &mut Vec<Value>,
    deletions: &mut Vec<Value>,
) -> Result<(), String> {
    match payload {
        EntityPayload::Task(task) => {
            let value = serde_json::to_value(task).map_err(|error| error.to_string())?;
            changes.push(row(
                "tasks",
                json!({
                    "position": task.id,
                    "id": task.id,
                    "project_id": task.project_id,
                    "topic_id": task.topic_id,
                    "stage": task.stage.key(),
                    "archived": task.archived,
                    "automation_id": task.automation_id,
                    "payload": value.to_string(),
                }),
            ));
        }
        EntityPayload::Project(project) => {
            let mut value = serde_json::to_value(project).map_err(|error| error.to_string())?;
            crate::sqlite_v4::transform_entity_paths(
                &mut value,
                crate::persistence_journal::WorkTable::Projects,
                root,
                true,
            )?;
            changes.push(row(
                "projects",
                json!({
                    "position": project.id,
                    "id": project.id,
                    "kind": match project.kind {
                        crate::domain::ProjectKind::User => "user",
                        crate::domain::ProjectKind::Automation => "automation",
                    },
                    "payload": value.to_string(),
                }),
            ));
        }
        EntityPayload::Topic(topic) => {
            let value = serde_json::to_value(topic).map_err(|error| error.to_string())?;
            changes.push(row(
                "topics",
                json!({
                    "position": topic.id,
                    "id": topic.id,
                    "project_id": topic.project_id,
                    "payload": value.to_string(),
                }),
            ));
        }
        EntityPayload::ResearchRequest(request) => {
            changes.push(research_request_row(request)?);
        }
        EntityPayload::Run(run) => {
            let mut value = run.storage_value()?;
            let output = value
                .as_object_mut()
                .and_then(|object| object.remove("output"))
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            crate::sqlite_v4::transform_entity_paths(
                &mut value,
                crate::persistence_journal::WorkTable::Runs,
                root,
                true,
            )?;
            changes.push(row(
                "runs",
                json!({
                    "position": run.id,
                    "id": run.id,
                    "task_id": run.task_id,
                    "occurrence_id": run.automation_occurrence_id,
                    "status": run.status.as_str(),
                    "research_kind": run.research_kind.map(|kind| kind.label()),
                    "has_body": !output.is_empty(),
                    "body_bytes": output.len(),
                    "payload": value.to_string(),
                }),
            ));
            if output.is_empty() {
                deletions.push(json!({ "table": "run_bodies", "key": run.id }));
            } else {
                changes.push(row(
                    "run_bodies",
                    json!({ "run_id": run.id, "body": output }),
                ));
            }
        }
        EntityPayload::Policy(policy) => {
            let value = serde_json::to_value(policy).map_err(|error| error.to_string())?;
            changes.push(row(
                "policies",
                json!({
                    "position": policy.stage as u8,
                    "stage": policy.stage as u8,
                    "payload": value.to_string(),
                }),
            ));
        }
        EntityPayload::Automation(automation) => {
            let mut value = serde_json::to_value(automation).map_err(|error| error.to_string())?;
            crate::sqlite_v4::transform_entity_paths(
                &mut value,
                crate::persistence_journal::WorkTable::Automations,
                root,
                true,
            )?;
            changes.push(row(
                "automations",
                json!({
                    "position": automation.id,
                    "id": automation.id,
                    "project_id": automation.project_id,
                    "status": automation.status.label(),
                    "updated_at": automation.updated_at,
                    "payload": value.to_string(),
                }),
            ));
        }
        EntityPayload::Occurrence(occurrence) => {
            let (snapshot_hash, snapshot) = occurrence_snapshot(occurrence)?;
            changes.push(row(
                "occurrence_snapshots",
                json!({ "hash": snapshot_hash, "payload": snapshot.to_string() }),
            ));
            let mut value = serde_json::to_value(occurrence).map_err(|error| error.to_string())?;
            if let Some(object) = value.as_object_mut() {
                object.remove("snapshot");
            }
            let activity = occurrence_activity(occurrence);
            changes.push(row(
                "automation_occurrences",
                json!({
                    "position": occurrence.id,
                    "id": occurrence.id,
                    "automation_id": occurrence.automation_id,
                    "status": occurrence.status.label(),
                    "unread": occurrence.unread,
                    "activity_utc": activity.utc,
                    "activity_rank": activity.kind as u8,
                    "activity_seq": activity_seq,
                    "reference_time": occurrence.reference_time,
                    "trigger_key": occurrence.trigger_key,
                    "snapshot_hash": snapshot_hash,
                    "payload": value.to_string(),
                }),
            ));
        }
    }
    Ok(())
}

fn occurrence_snapshot(occurrence: &AutomationOccurrence) -> Result<(String, Value), String> {
    let mut value = serde_json::to_value(occurrence).map_err(|error| error.to_string())?;
    let snapshot = value
        .as_object_mut()
        .and_then(|object| object.remove("snapshot"))
        .ok_or_else(|| format!("occurrence {} has no snapshot", occurrence.id))?;
    let hash = crate::sqlite_v4::canonical_hash(&snapshot)?;
    Ok((hash, snapshot))
}

fn research_request_row(
    request: &crate::request_planning::ResearchRequest,
) -> Result<Value, String> {
    let value = serde_json::to_value(request).map_err(|error| error.to_string())?;
    Ok(row(
        "research_requests",
        json!({
            "position": request.id,
            "id": request.id,
            "owner_key": format!("project:{}", request.project_id),
            "payload": value.to_string(),
        }),
    ))
}

fn row(table: &str, row: Value) -> Value {
    json!({ "table": table, "row": row })
}

fn key_table(key: EntityKey) -> &'static str {
    match key {
        EntityKey::Task(_) => "tasks",
        EntityKey::Project(_) => "projects",
        EntityKey::Topic(_) => "topics",
        EntityKey::ResearchRequest(_) => "research_requests",
        EntityKey::Run(_) => "runs",
        EntityKey::Policy(_) => "policies",
        EntityKey::Automation(_) => "automations",
        EntityKey::Occurrence(_) => "automation_occurrences",
    }
}

fn key_value(key: EntityKey) -> Value {
    match key {
        EntityKey::Task(id)
        | EntityKey::Project(id)
        | EntityKey::Topic(id)
        | EntityKey::ResearchRequest(id)
        | EntityKey::Run(id)
        | EntityKey::Automation(id)
        | EntityKey::Occurrence(id) => json!(id),
        EntityKey::Policy(stage) => json!(stage),
    }
}

pub(crate) fn acquire_scheduled_lease(
    api: &RemoteApi,
    device_id: u32,
    automation_id: u64,
    trigger_key: &str,
) -> Result<bool, String> {
    let response = api
        .acquire_lease(automation_id, trigger_key, device_id, LEASE_TTL_SEC)
        .map_err(|error| error.to_string())?;
    Ok(response
        .get("acquired")
        .and_then(Value::as_bool)
        .unwrap_or(false))
}

pub(crate) fn renew_scheduled_lease(
    api: &RemoteApi,
    device_id: u32,
    automation_id: u64,
    trigger_key: &str,
) -> Result<bool, String> {
    let response = api
        .renew_lease(automation_id, trigger_key, device_id, LEASE_TTL_SEC)
        .map_err(|error| error.to_string())?;
    Ok(response
        .get("renewed")
        .and_then(Value::as_bool)
        .unwrap_or(false))
}

pub(crate) fn release_scheduled_lease(
    api: &RemoteApi,
    device_id: u32,
    automation_id: u64,
    trigger_key: &str,
) {
    let _ = api.release_lease(automation_id, trigger_key, device_id);
}

#[derive(Clone)]
struct AttachmentSource {
    api: RemoteApi,
    cache_dir: PathBuf,
}

static ATTACHMENTS: OnceLock<RwLock<Option<AttachmentSource>>> = OnceLock::new();

fn attachments() -> &'static RwLock<Option<AttachmentSource>> {
    ATTACHMENTS.get_or_init(|| RwLock::new(None))
}

fn configure_attachments(api: RemoteApi, cache_dir: PathBuf) -> Result<(), String> {
    std::fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("Cannot create remote attachment cache: {error}"))?;
    let mut slot = attachments()
        .write()
        .unwrap_or_else(|error| error.into_inner());
    *slot = Some(AttachmentSource { api, cache_dir });
    Ok(())
}

pub(crate) fn clear_attachments() {
    let mut slot = attachments()
        .write()
        .unwrap_or_else(|error| error.into_inner());
    *slot = None;
}

fn attachment_source() -> Option<AttachmentSource> {
    attachments()
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub(crate) fn upload_imported_attachment(
    attachment: &crate::attachments::Attachment,
    bytes: &[u8],
) -> Result<(), String> {
    let Some(source) = attachment_source() else {
        return Ok(());
    };
    let sha = format!("{:x}", Sha256::digest(bytes));
    if !attachment.content_sha256.is_empty() && attachment.content_sha256 != sha {
        return Err("Attachment content changed before upload.".into());
    }
    if matches!(source.api.attachment_head(&sha), Ok(true)) {
        return Ok(());
    }
    let extension = Path::new(&attachment.relative_path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("bin");
    source
        .api
        .attachment_put(&sha, bytes, &attachment.media_type, extension)
        .map_err(|error| format!("Cannot upload attachment: {error}"))
}

fn install_attachment_bytes(
    root: &Path,
    name: &str,
    destination: &Path,
    bytes: &[u8],
) -> Result<(), String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("Cannot create attachment folder: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
    }
    let temporary = root.join(format!(".{name}.remote-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|error| format!("Cannot create attachment cache file: {error}"))?;
    use std::io::Write;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("Cannot write attachment cache file: {error}"))?;
    drop(file);
    std::fs::rename(&temporary, destination)
        .map_err(|error| format!("Cannot install attachment cache file: {error}"))
}

fn cache_path_for(data_dir: &Path, attachment: &crate::attachments::Attachment, name: &str) -> PathBuf {
    if let Some(source) = attachment_source() {
        source.cache_dir.join(format!(
            "{}.{}",
            attachment.content_sha256,
            extension_for(name)
        ))
    } else {
        data_dir
            .join("cache/attachments")
            .join(format!("{}.{}", attachment.content_sha256, extension_for(name)))
    }
}

/// Populate `attachments/<name>` from the local content-addressed SHA-256
/// cache if present, without making any network requests.
pub(crate) fn ensure_cached_attachment_locally(
    data_dir: &Path,
    attachment: &crate::attachments::Attachment,
) -> Result<bool, String> {
    if attachment.content_sha256.len() != 64 {
        return Ok(false);
    }
    let relative = Path::new(&attachment.relative_path);
    let Some(name) = relative.file_name().and_then(|value| value.to_str()) else {
        return Ok(false);
    };
    let root = data_dir.join("attachments");
    let destination = root.join(name);
    if std::fs::metadata(&destination).is_ok_and(|meta| meta.len() == attachment.size) {
        return Ok(true);
    }
    let cached = cache_path_for(data_dir, attachment, name);
    if !cached.is_file() {
        return Ok(false);
    }
    let Ok(bytes) = std::fs::read(&cached) else {
        return Ok(false);
    };
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != attachment.content_sha256 || bytes.len() as u64 != attachment.size {
        let _ = std::fs::remove_file(&cached);
        return Ok(false);
    }
    install_attachment_bytes(&root, name, &destination, &bytes)?;
    Ok(true)
}

pub(crate) fn ensure_remote_attachment(
    data_dir: &Path,
    attachment: &crate::attachments::Attachment,
) -> Result<bool, String> {
    if ensure_cached_attachment_locally(data_dir, attachment)? {
        return Ok(true);
    }
    let Some(source) = attachment_source() else {
        return Ok(false);
    };
    if attachment.content_sha256.len() != 64 {
        return Ok(false);
    }
    let relative = Path::new(&attachment.relative_path);
    let Some(name) = relative.file_name().and_then(|value| value.to_str()) else {
        return Ok(false);
    };
    let root = data_dir.join("attachments");
    let destination = root.join(name);
    let bytes = source
        .api
        .attachment_get(&attachment.content_sha256)
        .map_err(|error| format!("Cannot download attachment: {error}"))?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != attachment.content_sha256 || bytes.len() as u64 != attachment.size {
        return Err("Downloaded attachment failed its content check.".into());
    }
    install_attachment_bytes(&root, name, &destination, &bytes)?;
    // Keep the shared cache addressed by content for diagnostics and dedupe.
    let cached = source.cache_dir.join(format!(
        "{}.{}",
        attachment.content_sha256,
        extension_for(name)
    ));
    if cached != destination {
        let _ = std::fs::create_dir_all(&source.cache_dir);
        let _ = std::fs::copy(&destination, &cached);
    }
    Ok(true)
}

fn extension_for(name: &str) -> &str {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("bin")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence_journal::ChangeJournal;

    #[test]
    fn group_payload_maps_rows_metadata_and_client_activity_watermark() {
        let store = Store::mock();
        let task = store.tasks().first().cloned().expect("mock task");
        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage_with_metadata(
                vec![EntityChange::Upsert(EntityPayload::Task(task.clone()))],
                vec![MetadataDelta::NextId(99)],
                vec![],
            )
            .unwrap();
        let mut meta = BTreeMap::new();
        let (changes, deletions, metadata) =
            group_payload(&group, Path::new("/tmp/workspace"), &mut meta, 12).unwrap();
        assert!(deletions.is_empty());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["table"], "tasks");
        assert_eq!(changes[0]["row"]["id"], task.id);
        assert_eq!(changes[0]["row"]["position"], task.id);
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0]["key"], "next_id");
        assert_eq!(metadata[0]["payload"], "99");
        assert_eq!(meta.get("next_id"), Some(&serde_json::json!(99)));
    }

    #[test]
    fn ensure_research_request_writes_the_table_not_a_partial_meta_list() {
        let request = crate::request_planning::ResearchRequest {
            id: 21,
            project_id: 3,
            topic_id: None,
            automation_id: None,
            expected_result: None,
            revision: 2,
            provisional_topic_name: None,
            input: "New request".into(),
            submitted_at: "2026-12-01T00:00:00Z".into(),
            planning_run_id: None,
            goal_ids: Vec::new(),
            brief: None,
            understanding_required: false,
            understanding: None,
            understanding_confirmed: false,
            understanding_feedback: String::new(),
            understanding_source_signature: String::new(),
            understanding_turns: Vec::new(),
            understanding_draft: String::new(),
        };
        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage(vec![EntityChange::EnsureResearchRequest(request.clone())])
            .unwrap();
        let mut meta = BTreeMap::new();
        let (changes, deletions, metadata) =
            group_payload(&group, Path::new("/tmp/workspace"), &mut meta, 12).unwrap();
        assert!(deletions.is_empty());
        assert!(metadata.is_empty());
        let row = changes
            .iter()
            .find(|change| change["table"] == "research_requests")
            .expect("research request row");
        assert_eq!(row["row"]["id"], request.id);
        assert_eq!(row["row"]["owner_key"], "project:3");
        assert_eq!(
            meta.get("research_requests")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn bootstrap_meta_seeds_request_revisions_from_the_table() {
        let request = crate::request_planning::ResearchRequest {
            id: 22,
            project_id: 1,
            topic_id: None,
            automation_id: None,
            expected_result: None,
            revision: 4,
            provisional_topic_name: None,
            input: "Existing request".into(),
            submitted_at: "2026-12-01T00:00:00Z".into(),
            planning_run_id: None,
            goal_ids: Vec::new(),
            brief: None,
            understanding_required: false,
            understanding: None,
            understanding_confirmed: false,
            understanding_feedback: String::new(),
            understanding_source_signature: String::new(),
            understanding_turns: Vec::new(),
            understanding_draft: String::new(),
        };
        let bootstrap = json!({
            "meta": [],
            "research_requests": [{
                "position": 1,
                "id": 22,
                "owner_key": "project:1",
                "payload": serde_json::to_string(&request).unwrap()
            }]
        });
        let meta = bootstrap_meta(&bootstrap);
        assert_eq!(
            meta.get("research_requests")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("revision"))
                .and_then(Value::as_u64),
            Some(4)
        );
    }

    #[test]
    fn group_payload_writes_publications_to_the_table_and_deletes_removed_ids() {
        let publication = crate::report_publish::Publication {
            id: "report-1".into(),
            topic: 3,
            fingerprint: "fingerprint".into(),
            config: Default::default(),
            title: "Report".into(),
            markdown: "# Report".into(),
            status: "Pushed".into(),
            commit: None,
            message: String::new(),
            path_prefix: String::new(),
        };
        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage_with_metadata(
                vec![],
                vec![MetadataDelta::Publications(vec![publication.clone()])],
                vec![],
            )
            .unwrap();
        let mut meta = BTreeMap::from([(
            "publications".to_owned(),
            serde_json::json!([
                { "id": "report-1" },
                { "id": "removed-report" }
            ]),
        )]);
        let (changes, deletions, metadata) =
            group_payload(&group, Path::new("/tmp/workspace"), &mut meta, 12).unwrap();
        assert!(metadata.is_empty());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["table"], "publications");
        assert_eq!(changes[0]["row"]["id"], "report-1");
        assert_eq!(changes[0]["row"]["position"], 0);
        assert_eq!(
            serde_json::from_str::<crate::report_publish::Publication>(
                changes[0]["row"]["payload"].as_str().unwrap()
            )
            .unwrap(),
            publication
        );
        assert_eq!(
            deletions,
            vec![serde_json::json!({ "table": "publications", "key": "removed-report" })]
        );
        assert_eq!(
            meta.get("publications")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[derive(Default)]
    struct FakeState {
        commits: Vec<Value>,
        bootstraps: Vec<Value>,
        responses: std::collections::VecDeque<Result<CommitResponse, RemoteError>>,
    }

    struct FakeTransport(Arc<std::sync::Mutex<FakeState>>);

    impl CommitTransport for FakeTransport {
        fn bootstrap(&self) -> Result<Value, RemoteError> {
            let mut state = self.0.lock().unwrap();
            if state.bootstraps.len() > 1 {
                Ok(state.bootstraps.remove(0))
            } else {
                Ok(state.bootstraps.first().cloned().unwrap_or(Value::Null))
            }
        }

        fn commit(&self, body: &Value) -> Result<CommitResponse, RemoteError> {
            let mut state = self.0.lock().unwrap();
            state.commits.push(body.clone());
            state.responses.pop_front().unwrap_or(Ok(CommitResponse {
                server_rev: 2,
                already_durable: false,
            }))
        }
    }

    fn publication(id: &str) -> crate::report_publish::Publication {
        crate::report_publish::Publication {
            id: id.into(),
            topic: 3,
            fingerprint: format!("fingerprint-{id}"),
            config: Default::default(),
            title: format!("Report {id}"),
            markdown: format!("# Report {id}"),
            status: "Pushed".into(),
            commit: None,
            message: String::new(),
            path_prefix: String::new(),
        }
    }

    fn fake_storage(
        state: Arc<std::sync::Mutex<FakeState>>,
        expected_rev: u64,
        meta: BTreeMap<String, Value>,
    ) -> RemoteStorage {
        RemoteStorage {
            api: Box::new(FakeTransport(state)),
            root: PathBuf::from("/tmp/workspace"),
            device_id: 1,
            expected_rev,
            rev: Arc::new(AtomicU64::new(expected_rev)),
            meta_cache: meta,
            workspace: 7,
            client_seq: 0,
            client_nonce: 1,
            client_generations: BTreeMap::new(),
        }
    }

    #[test]
    fn conflict_retry_reuses_payload_and_does_not_delete_peer_publications() {
        let own = publication("P1");
        let peer = publication("P2");
        let state = Arc::new(std::sync::Mutex::new(FakeState::default()));
        {
            let mut state = state.lock().unwrap();
            state.responses.push_back(Err(RemoteError {
                status: Some(409),
                message: "stale".into(),
            }));
            state.responses.push_back(Ok(CommitResponse {
                server_rev: 6,
                already_durable: false,
            }));
            state.bootstraps.push(serde_json::json!({
                "server_rev": 6,
                "meta": [],
                "publications": [
                    {
                        "position": 0,
                        "id": "P1",
                        "payload": serde_json::to_string(&own).unwrap()
                    },
                    {
                        "position": 1,
                        "id": "P2",
                        "payload": serde_json::to_string(&peer).unwrap()
                    }
                ]
            }));
        }
        let meta = BTreeMap::from([(
            "publications".to_owned(),
            serde_json::json!([{ "id": "P1" }]),
        )]);
        let mut storage = fake_storage(state.clone(), 4, meta);
        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage_with_metadata(
                vec![],
                vec![MetadataDelta::Publications(vec![own])],
                vec![],
            )
            .unwrap();
        storage.commit(&group).expect("commit after conflict");

        let state = state.lock().unwrap();
        assert_eq!(state.commits.len(), 2);
        for attempt in &state.commits {
            assert_eq!(attempt["deletions"], serde_json::json!([]));
        }
        assert_eq!(storage.expected_rev, 6);
        assert_eq!(
            storage.meta_cache["publications"].as_array().map(Vec::len),
            Some(2)
        );
    }

    #[test]
    fn failed_commit_retry_repeats_requests_and_publication_deletions() {
        let kept = publication("P2");
        let request = crate::request_planning::ResearchRequest {
            id: 31,
            project_id: 1,
            topic_id: None,
            automation_id: None,
            expected_result: None,
            revision: 1,
            provisional_topic_name: None,
            input: "Retry request".into(),
            submitted_at: "2026-12-01T00:00:00Z".into(),
            planning_run_id: None,
            goal_ids: Vec::new(),
            brief: None,
            understanding_required: false,
            understanding: None,
            understanding_confirmed: false,
            understanding_feedback: String::new(),
            understanding_source_signature: String::new(),
            understanding_turns: Vec::new(),
            understanding_draft: String::new(),
        };
        let state = Arc::new(std::sync::Mutex::new(FakeState::default()));
        {
            let mut state = state.lock().unwrap();
            state.responses.push_back(Err(RemoteError {
                status: Some(503),
                message: "unavailable".into(),
            }));
            state.responses.push_back(Ok(CommitResponse {
                server_rev: 5,
                already_durable: false,
            }));
        }
        let meta = BTreeMap::from([(
            "publications".to_owned(),
            serde_json::json!([{ "id": "P1" }, { "id": "P2" }, { "id": "P3" }]),
        )]);
        let mut storage = fake_storage(state.clone(), 4, meta);
        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage_with_metadata(
                vec![EntityChange::EnsureResearchRequest(request)],
                vec![MetadataDelta::Publications(vec![kept])],
                vec![],
            )
            .unwrap();
        assert!(storage.commit(&group).is_err());
        storage.commit(&group).expect("commit after transport failure");

        let state = state.lock().unwrap();
        assert_eq!(state.commits.len(), 2);
        for attempt in &state.commits {
            assert_eq!(
                attempt["deletions"],
                serde_json::json!([
                    { "table": "publications", "key": "P1" },
                    { "table": "publications", "key": "P3" }
                ])
            );
            assert!(attempt["changes"].as_array().unwrap().iter().any(|change| {
                change["table"] == "research_requests" && change["row"]["id"] == 31
            }));
        }
        assert_eq!(
            storage.meta_cache["publications"].as_array().map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn group_payload_deletes_run_body_when_output_is_empty() {
        let mut store = Store::mock();
        store.simulate_run(1).expect("fixture run");
        let run = store.runs().first().cloned().expect("fixture run");
        assert!(run.output.is_empty());
        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage(vec![EntityChange::Upsert(EntityPayload::Run(run.clone()))])
            .unwrap();
        let mut meta = BTreeMap::new();
        let (changes, deletions, _) =
            group_payload(&group, Path::new("/tmp/workspace"), &mut meta, 12).unwrap();
        assert!(changes.iter().any(|change| change["table"] == "runs"));
        assert!(changes.iter().all(|change| change["table"] != "run_bodies"));
        assert!(deletions.iter().any(|deletion| {
            deletion["table"] == "run_bodies" && deletion["key"] == serde_json::json!(run.id)
        }));
    }

    #[test]
    fn group_payload_compacts_terminal_non_advise_prompts() {
        let mut store = Store::mock();
        store.simulate_run(1).expect("fixture run");
        let mut analyze = store.runs().first().cloned().expect("fixture run");
        analyze.status = "Succeeded".into();
        analyze.research_kind = Some(crate::research::ResearchKind::Analyze);
        analyze.prompt = "full analyze prompt".into();
        analyze.output = "analysis body".into();
        let mut advise = analyze.clone();
        advise.id += 1_000;
        advise.research_kind = Some(crate::research::ResearchKind::Advise);
        advise.prompt = "full report prompt".into();
        advise.output = "report body".into();

        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage(vec![
                EntityChange::Upsert(EntityPayload::Run(analyze.clone())),
                EntityChange::Upsert(EntityPayload::Run(advise.clone())),
            ])
            .unwrap();
        let mut meta = BTreeMap::new();
        let (changes, _, _) =
            group_payload(&group, Path::new("/tmp/workspace"), &mut meta, 12).unwrap();
        let row = |id: u64| {
            changes
                .iter()
                .find(|change| change["table"] == "runs" && change["row"]["id"] == id)
                .expect("run row")
        };
        let analyze_payload: serde_json::Value =
            serde_json::from_str(row(analyze.id)["row"]["payload"].as_str().unwrap()).unwrap();
        let advise_payload: serde_json::Value =
            serde_json::from_str(row(advise.id)["row"]["payload"].as_str().unwrap()).unwrap();
        assert_eq!(analyze_payload["prompt"], "");
        assert_eq!(advise_payload["prompt"], "full report prompt");
        assert!(changes.iter().any(|change| {
            change["table"] == "run_bodies"
                && change["row"]["run_id"] == analyze.id
                && change["row"]["body"] == "analysis body"
        }));
    }

    #[test]
    #[ignore = "requires the private production remote-config.json"]
    fn live_remote_bootstrap_hydrates_the_production_workspace() {
        let config = crate::remote_config::RemoteConfig::load()
            .unwrap()
            .expect("remote-config.json");
        let session = open_session(config).unwrap();
        assert!(session.runtime.rev() >= 1);
        assert!(!session.store.projects().is_empty());
        assert!(!session.store.tasks().is_empty());
        let bootstrap = session.runtime.api.bootstrap().unwrap();
        let table_len = |key: &str| {
            bootstrap
                .get(key)
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0)
        };
        assert_eq!(session.store.topics().len(), table_len("topics"));
        assert_eq!(
            session.store.research_requests().len(),
            table_len("research_requests")
        );
        assert_eq!(
            session.store.publications().len(),
            table_len("publications")
        );
        println!(
            "remote bootstrap: rev={} projects={} topics={} requests={} publications={} tasks={} runs={} automations={}",
            session.runtime.rev(),
            session.store.projects().len(),
            session.store.topics().len(),
            session.store.research_requests().len(),
            session.store.publications().len(),
            session.store.tasks().len(),
            session.store.runs().len(),
            session.store.automations().len()
        );
    }

    #[test]
    #[ignore = "downloads the production snapshot through the idle refresh path"]
    fn live_remote_refresh_hydrates_the_production_workspace() {
        let config = crate::remote_config::RemoteConfig::load()
            .unwrap()
            .expect("remote-config.json");
        let session = open_session(config).unwrap();
        let known_rev = session.runtime.rev();
        let (server_rev, store, _) = session.runtime.hydrate_from_server().unwrap();
        assert!(server_rev >= known_rev);
        assert_eq!(store.projects().len(), session.store.projects().len());
        assert_eq!(store.tasks().len(), session.store.tasks().len());
        assert_eq!(store.runs().len(), session.store.runs().len());
        assert_eq!(store.automations().len(), session.store.automations().len());
        println!("remote refresh: rev {known_rev} -> {server_rev}");
    }

    #[test]
    #[ignore = "writes one existing task back to the production remote workspace"]
    fn live_remote_commit_round_trip() {
        let config = crate::remote_config::RemoteConfig::load()
            .unwrap()
            .expect("remote-config.json");
        let session = open_session(config).unwrap();
        let before = session.runtime.rev();
        let task = session.store.tasks().first().cloned().expect("task");
        let mut journal = ChangeJournal::resume(session.runtime.workspace, 0);
        let group = journal
            .stage(vec![EntityChange::Upsert(EntityPayload::Task(
                task.clone(),
            ))])
            .unwrap();
        let mut sink = RemoteStorage::new(&session.runtime);
        sink.commit(&group).unwrap();
        let bootstrap = session.runtime.api.bootstrap().unwrap();
        let after = bootstrap["server_rev"].as_u64().unwrap();
        assert!(after > before);
        let tasks = bootstrap["tasks"].as_array().unwrap();
        let row = tasks
            .iter()
            .find(|row| row["id"].as_u64() == Some(task.id))
            .expect("task row");
        let payload: Value = serde_json::from_str(row["payload"].as_str().unwrap()).unwrap();
        assert_eq!(payload["title"], task.title);
        println!("remote commit: rev {} -> {}", before, after);
    }

    #[test]
    fn merge_local_settings_applies_sidecar_without_local_sqlite() {
        let dir = std::env::temp_dir().join(format!(
            "remote-storage-sidecar-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        std::fs::write(
            dir.join("cache/machine-local.json"),
            serde_json::to_vec(&serde_json::json!({
                "opencode_path": "/opt/homebrew/bin/opencode",
                "appearance": "Dark",
                "last_active_project": 42
            }))
            .unwrap(),
        )
        .unwrap();
        let mut bootstrap = serde_json::json!({
            "meta": [
                { "key": "appearance", "payload": "\"Light\"" }
            ]
        });
        merge_local_settings(&mut bootstrap, &dir);
        let meta = bootstrap["meta"].as_array().unwrap();
        let find_payload = |key: &str| {
            meta.iter()
                .find(|row| row["key"] == key)
                .and_then(|row| row["payload"].as_str())
                .map(str::to_owned)
        };
        assert_eq!(
            find_payload("opencode_path").as_deref(),
            Some("\"/opt/homebrew/bin/opencode\"")
        );
        assert_eq!(find_payload("appearance").as_deref(), Some("\"Dark\""));
        assert_eq!(find_payload("last_active_project").as_deref(), Some("42"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_cached_attachment_locally_hydrates_from_sha256_cache() {
        let dir = std::env::temp_dir().join(format!(
            "remote-storage-cache-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("cache/attachments")).unwrap();
        let bytes = b"hello attachment bytes";
        let sha = format!("{:x}", Sha256::digest(bytes));
        std::fs::write(dir.join("cache/attachments").join(format!("{sha}.png")), bytes).unwrap();
        let attachment = crate::attachments::Attachment {
            name: "chart.png".into(),
            relative_path: "attachments/1-chart.png".into(),
            media_type: "image/png".into(),
            size: bytes.len() as u64,
            content_sha256: sha,
        };
        assert!(ensure_cached_attachment_locally(&dir, &attachment).unwrap());
        assert_eq!(
            std::fs::read(dir.join("attachments/1-chart.png")).unwrap(),
            bytes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_remote_state_tracks_peer_publication_so_delete_emits_deletion() {
        let state = Arc::new(std::sync::Mutex::new(FakeState::default()));
        let mut storage = fake_storage(state, 1, BTreeMap::new());
        let peer_pub = publication("pub-peer");
        let mut refreshed_meta = BTreeMap::new();
        refreshed_meta.insert(
            "publications".into(),
            serde_json::to_value(vec![&peer_pub]).unwrap(),
        );
        storage.sync_remote_state(2, refreshed_meta);
        assert_eq!(storage.expected_rev, 2);

        let mut journal = ChangeJournal::resume(7, 0);
        let group = journal
            .stage_with_metadata(
                vec![],
                vec![MetadataDelta::Publications(Vec::new())],
                vec![],
            )
            .unwrap();
        let mut cache = storage.meta_cache.clone();
        let (_changes, deletions, _metadata) =
            group_payload(&group, &storage.root, &mut cache, 3).unwrap();
        assert_eq!(
            deletions,
            vec![json!({ "table": "publications", "key": "pub-peer" })]
        );
    }

    #[test]
    fn decode_remote_bootstrap_preserves_peer_active_runs_and_occurrences() {
        use crate::automation::{
            AutomationDefinition, AutomationOccurrence, AutomationOccurrenceSnapshot,
            AutomationPolicy, AutomationShape, DefinitionStatus, OccurrenceStatus, TimeWindow,
            TriggerSource,
        };
        use crate::automation_execution::build_template;
        use crate::automation_schedule::{Schedule, ScheduleSpec};
        let dir = std::env::temp_dir().join(format!(
            "remote-storage-peer-active-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        let mut seed = Store::empty();
        let project_id = seed.projects()[0].id;
        let task_id = seed
            .create_task("T", project_id, crate::domain::Stage::InProgress, None)
            .unwrap();
        let run_id = 10;
        seed.push_run(crate::domain::AgentRun {
            automation_occurrence_id: Some(77),
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: run_id,
            task_title: "T".into(),
            directory: dir.display().to_string(),
            prompt: "p".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: Some("sess-a".into()),
            exit_code: None,
            task_id,
            agent: "opencode".into(),
            model: "m".into(),
            stage: crate::domain::Stage::InProgress,
            status: "Running".into(),
            logs: Vec::new(),
            output: String::new(),
            attachments: Vec::new(),
            research_kind: Some(crate::research::ResearchKind::Collect),
            sources: Vec::new(),
            input_signature: String::new(),
        });
        let template = build_template("Track topic", "A sourced note").unwrap();
        let definition = AutomationDefinition {
            id: 5,
            version: 1,
            project_id,
            shape: AutomationShape::Research,
            name: "Daily".into(),
            objective: "Track topic".into(),
            expected_result: "A sourced note".into(),
            schedule: Schedule {
                spec: ScheduleSpec::Daily {
                    hour: 8,
                    minute: 30,
                },
                timezone: "Asia/Shanghai".into(),
            },
            status: DefinitionStatus::Enabled,
            template: Some(template.clone()),
            plan_binding: None,
            approval: None,
            policy: AutomationPolicy::default(),
            cursor: None,
            anchor: None,
            consecutive_failures: 0,
            attention_reason: None,
            created_at: 100,
            updated_at: 100,
        };
        let temp_occ = AutomationOccurrence {
            id: 77,
            automation_id: 5,
            definition_version: 1,
            source: TriggerSource::Scheduled,
            trigger_key: "5:100".into(),
            scheduled_for: Some(100),
            requested_at: None,
            actual_started_at: Some(100),
            timezone: "Asia/Shanghai".into(),
            reference_time: 100,
            data_window: TimeWindow::unresolved("test"),
            snapshot: AutomationOccurrenceSnapshot {
                objective: "Track topic".into(),
                expected_result: "A sourced note".into(),
                shape: Some(AutomationShape::Research),
                template,
                models: std::array::from_fn(|_| "m".to_string()),
                agents: Default::default(),
                materials: Vec::new(),
                policy: AutomationPolicy::default(),
                approval_version: 1,
                approval_signature: "sig".into(),
            },
            status: OccurrenceStatus::Running,
            reason: None,
            research_goal_id: Some(task_id),
            research_goal_ids: vec![task_id],
            research_topic_id: None,
            run_ids: vec![run_id],
            final_run_id: None,
            unread: true,
            skipped_count: 0,
            skipped_from: None,
            skipped_to: None,
            created_at: 100,
            deadline_at: None,
            retry_requested_at: None,
        };
        let mut bootstrap = json!({
            "server_rev": 3,
            "meta": [],
            "projects": [{
                "position": 0,
                "id": project_id,
                "kind": "user",
                "payload": serde_json::to_string(&seed.projects()[0]).unwrap(),
            }],
            "topics": [{
                "position": 0,
                "id": seed.topics()[0].id,
                "project_id": project_id,
                "payload": serde_json::to_string(&seed.topics()[0]).unwrap(),
            }],
            "research_requests": [],
            "tasks": [{
                "position": 0,
                "id": task_id,
                "project_id": project_id,
                "topic_id": null,
                "stage": "InProgress",
                "archived": 0,
                "automation_id": null,
                "payload": serde_json::to_string(&seed.tasks()[0]).unwrap(),
            }],
            "policies": [],
            "automations": [{
                "position": 0,
                "id": definition.id,
                "project_id": project_id,
                "status": "enabled",
                "updated_at": 100,
                "payload": serde_json::to_string(&definition).unwrap(),
            }],
            "occurrence_snapshots": [{
                "hash": "h77",
                "payload": serde_json::to_string(&temp_occ.snapshot).unwrap(),
                "refs": 1,
            }],
            "automation_occurrences": [{
                "position": 0,
                "id": 77,
                "automation_id": 5,
                "status": "Running",
                "unread": 1,
                "activity_utc": 100,
                "activity_rank": 1,
                "activity_seq": 1,
                "reference_time": 100,
                "trigger_key": "5:100",
                "snapshot_hash": "h77",
                "payload": serde_json::to_string(&temp_occ).unwrap(),
            }],
            "runs": [{
                "position": 0,
                "id": run_id,
                "task_id": task_id,
                "occurrence_id": 77,
                "status": "Running",
                "research_kind": "Execute",
                "has_body": 0,
                "body_bytes": 0,
                "payload": serde_json::to_string(&seed.runs()[0]).unwrap(),
            }],
            "publications": [],
        });
        let temp_db = dir.join("cache/remote-bootstrap.sqlite3");
        let (rev, decoded, _) = decode_remote_bootstrap(&dir, &temp_db, &mut bootstrap).unwrap();
        assert_eq!(rev, 3);
        assert_eq!(decoded.runs()[0].status, "Running");
        assert_eq!(
            decoded.occurrence(77).unwrap().status,
            OccurrenceStatus::Running
        );
        assert!(!decoded.has_tracked_changes());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

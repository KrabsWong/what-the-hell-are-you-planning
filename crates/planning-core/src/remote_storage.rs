//! Cloud-primary storage adapter.
//!
//! `RemoteStorage` implements the same `CommitSink` contract as the local
//! SQLite backend. The ordered journal, UI receipts and optimistic store stay
//! unchanged; only the durable target changes.

use crate::automation::AutomationOccurrence;
use crate::automation_activity::occurrence_activity;
use crate::domain::{ProjectKind, Store};
use crate::persistence_journal::{
    CommitSink, EntityChange, EntityKey, EntityPayload, MetadataDelta, StagedGroup,
};
use crate::remote_api::{CommitResponse, RemoteApi, RemoteError};
use crate::remote_config::RemoteConfig;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct RemoteSession {
    pub runtime: RemoteRuntime,
    pub store: Store,
}

#[derive(Clone)]
pub struct RemoteRuntime {
    pub config: RemoteConfig,
    pub api: RemoteApi,
    rev: Arc<AtomicU64>,
    pub meta_cache: BTreeMap<String, Value>,
    pub data_dir: PathBuf,
    pub workspace: u64,
    pub local_automations_db: PathBuf,
    pub local_automations_incarnation: u64,
}

impl RemoteRuntime {
    /// Build a headless server runtime. The central `planning-server` owns no
    /// local automations database and installs attachment transport explicitly,
    /// so this constructor keeps those process-global concerns out of the way.
    pub fn for_server(
        config: RemoteConfig,
        api: RemoteApi,
        data_dir: PathBuf,
        workspace: u64,
    ) -> Self {
        Self {
            config,
            api,
            rev: Arc::new(AtomicU64::new(0)),
            meta_cache: BTreeMap::new(),
            data_dir,
            workspace,
            local_automations_db: PathBuf::new(),
            local_automations_incarnation: 0,
        }
    }

    pub fn rev(&self) -> u64 {
        self.rev.load(Ordering::Relaxed)
    }

    pub fn set_rev(&self, rev: u64) {
        self.rev.fetch_max(rev, Ordering::Relaxed);
    }

    /// Fetch a complete snapshot and decode it into a clean in-memory store
    /// containing only remote ordinary research.
    pub fn hydrate_from_server(&self) -> Result<(u64, Store, BTreeMap<String, Value>), String> {
        let wire = self
            .api
            .bootstrap_wire()
            .map_err(|error| format!("Cannot refresh remote workspace: {error}"))?;
        let rev = wire.server_rev;
        let (mut store, meta) =
            crate::sqlite_v4::store_from_bootstrap_wire(&wire, &self.data_dir)?;
        store.strip_automation_data();
        crate::persistence_live::normalize_loaded(&mut store)?;
        let mut store = store.into_durably_saved();
        store.set_remote_device_id(self.config.device_id, self.config.id_epoch_ms);
        let meta_cache = meta
            .into_iter()
            .filter(|(key, _)| {
                !matches!(
                    key.as_str(),
                    "topics"
                        | "research_requests"
                        | "publications"
                        | "appearance"
                        | "liquid_glass"
                        | "interface_language"
                        | "last_active_project"
                )
            })
            .collect();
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
    let meta_cache = filter_bootstrap_meta(bootstrap, bootstrap_meta(bootstrap));
    let _ = temporary;
    let mut store = crate::sqlite_v4::store_from_bootstrap_json(bootstrap)?;
    store.strip_automation_data();
    crate::persistence_live::normalize_loaded(&mut store)?;
    let store = store.into_durably_saved();
    Ok((rev, store, meta_cache))
}

pub fn open_session(mut config: RemoteConfig) -> Result<RemoteSession, String> {
    let api = RemoteApi::new(&config.api_base_url, &config.auth_token)?;
    ensure_device(&api, &mut config)?;
    let mut bootstrap = api
        .bootstrap()
        .map_err(|error| format!("Cannot hydrate remote workspace: {error}"))?;
    let data_dir = config.data_dir();
    std::fs::create_dir_all(data_dir.join("cache"))
        .map_err(|error| format!("Cannot create remote workspace cache: {error}"))?;
    let temporary = data_dir.join("cache/remote-bootstrap.sqlite3");
    let (expected_rev, remote_store, meta_cache) =
        decode_remote_bootstrap(&data_dir, &temporary, &mut bootstrap)?;
    let local_db_path = data_dir.join("automations.sqlite3");
    let (local_db, local_incarnation) =
        crate::sqlite_v4::SqliteV4::open_or_create_local_automations(&local_db_path, &data_dir)?;
    let local_store = local_db.load_store_lazy()?;
    drop(local_db);
    let mut store = Store::merge_local_automations(remote_store, &local_store)?;
    crate::persistence_live::normalize_loaded(&mut store)?;
    let mut store = store.into_durably_saved();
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
            local_automations_db: local_db_path,
            local_automations_incarnation: local_incarnation,
        },
        store,
    })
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

fn filter_bootstrap_meta(
    bootstrap: &Value,
    mut meta: BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut auto_projects = BTreeSet::new();
    if let Some(rows) = bootstrap.get("projects").and_then(Value::as_array) {
        for row in rows {
            let id = row.get("id").and_then(Value::as_u64);
            let is_auto = row.get("kind").and_then(Value::as_str) == Some("automation")
                || row
                    .get("payload")
                    .and_then(Value::as_str)
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .and_then(|val| val.get("kind").and_then(Value::as_str).map(str::to_owned))
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("automation"));
            if is_auto && let Some(id) = id {
                auto_projects.insert(id);
            }
        }
    }
    let mut auto_topics = BTreeSet::new();
    if let Some(rows) = bootstrap.get("topics").and_then(Value::as_array) {
        for row in rows {
            let Some(payload) = row
                .get("payload")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            else {
                continue;
            };
            let is_auto = payload
                .get("automation_id")
                .is_some_and(|value| !value.is_null())
                || payload
                    .get("project_id")
                    .and_then(Value::as_u64)
                    .is_some_and(|pid| auto_projects.contains(&pid));
            if is_auto && let Some(id) = payload.get("id").and_then(Value::as_u64) {
                auto_topics.insert(id);
            }
        }
    }
    if let Some(Value::Array(items)) = meta.get_mut("research_requests") {
        items.retain(|item| {
            let has_auto = item
                .get("automation_id")
                .is_some_and(|value| !value.is_null());
            let in_auto_project = item
                .get("project_id")
                .and_then(Value::as_u64)
                .is_some_and(|pid| auto_projects.contains(&pid));
            !has_auto && !in_auto_project
        });
    }
    if let Some(Value::Array(items)) = meta.get_mut("publications") {
        items.retain(|item| {
            !item
                .get("topic")
                .and_then(Value::as_u64)
                .is_some_and(|tid| auto_topics.contains(&tid))
        });
    }
    if let Some(Value::Array(items)) = meta.get_mut("notification_jobs") {
        items.retain(|item| {
            let has_occ = item.get("occurrence").is_some_and(|value| !value.is_null());
            let in_auto_topic = item
                .get("topic")
                .and_then(Value::as_u64)
                .is_some_and(|tid| auto_topics.contains(&tid));
            !has_occ && !in_auto_topic
        });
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

pub struct RemoteStorage {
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
    local_db: Option<crate::sqlite_v4::SqliteV4>,
    local_keys: BTreeSet<EntityKey>,
    local_automation_projects: BTreeSet<u64>,
    local_automation_topics: BTreeSet<u64>,
    local_automation_requests: BTreeSet<u64>,
    local_automation_tasks: BTreeSet<u64>,
    local_publications: Option<Value>,
    local_notification_jobs: Option<Value>,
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
    pub fn new(session: &RemoteRuntime) -> Self {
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
            local_db: None,
            local_keys: BTreeSet::new(),
            local_automation_projects: BTreeSet::new(),
            local_automation_topics: BTreeSet::new(),
            local_automation_requests: BTreeSet::new(),
            local_automation_tasks: BTreeSet::new(),
            local_publications: None,
            local_notification_jobs: None,
        }
    }

    /// The authoritative remote revision last accepted by the Worker.
    pub fn server_rev(&self) -> u64 {
        self.rev.load(Ordering::Relaxed)
    }

    pub fn attach_local_automations(
        &mut self,
        database: crate::sqlite_v4::SqliteV4,
    ) -> Result<(), String> {
        let local = database.load_store_lazy()?;
        self.local_keys.clear();
        self.local_automation_projects.clear();
        self.local_automation_topics.clear();
        self.local_automation_requests.clear();
        self.local_automation_tasks.clear();
        for project in local.projects() {
            if project.kind == ProjectKind::Automation {
                self.local_automation_projects.insert(project.id);
                self.local_keys.insert(EntityKey::Project(project.id));
            }
        }
        for topic in local.topics() {
            if local.topic_is_automation_owned(topic) {
                self.local_automation_topics.insert(topic.id);
                self.local_keys.insert(EntityKey::Topic(topic.id));
            }
        }
        for request in local.research_requests() {
            if local.request_is_automation_owned(request) {
                self.local_automation_requests.insert(request.id);
                self.local_keys
                    .insert(EntityKey::ResearchRequest(request.id));
            }
        }
        for task in local.tasks() {
            if local.task_is_automation_owned(task) {
                self.local_automation_tasks.insert(task.id);
                self.local_keys.insert(EntityKey::Task(task.id));
            }
        }
        for run in local.runs() {
            if local.run_is_automation_owned(run) {
                self.local_keys.insert(EntityKey::Run(run.id));
            }
        }
        for automation in local.automations() {
            self.local_keys.insert(EntityKey::Automation(automation.id));
        }
        for occurrence in local.all_occurrences() {
            self.local_keys.insert(EntityKey::Occurrence(occurrence.id));
        }
        self.local_publications =
            Some(serde_json::to_value(local.publications()).map_err(|e| e.to_string())?);
        self.local_notification_jobs =
            Some(serde_json::to_value(local.notification_jobs()).map_err(|e| e.to_string())?);
        self.local_db = Some(database);
        Ok(())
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
        self.meta_cache = filter_bootstrap_meta(&bootstrap, bootstrap_meta(&bootstrap));
        Ok(())
    }

    pub fn sync_remote_state(&mut self, server_rev: u64, meta_cache: BTreeMap<String, Value>) {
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

struct HybridPartition {
    remote_changes: Vec<EntityChange>,
    remote_metadata: Vec<MetadataDelta>,
    local_changes: Vec<EntityChange>,
    local_metadata: Vec<MetadataDelta>,
    next_keys: BTreeSet<EntityKey>,
    next_projects: BTreeSet<u64>,
    next_topics: BTreeSet<u64>,
    next_requests: BTreeSet<u64>,
    next_tasks: BTreeSet<u64>,
    next_local_publications: Option<Value>,
    next_local_notification_jobs: Option<Value>,
}

impl RemoteStorage {
    fn partition_group(&self, group: &StagedGroup) -> Result<HybridPartition, String> {
        let mut next_keys = self.local_keys.clone();
        let mut next_projects = self.local_automation_projects.clone();
        let mut next_topics = self.local_automation_topics.clone();
        let mut next_requests = self.local_automation_requests.clone();
        let mut next_tasks = self.local_automation_tasks.clone();

        // Pass 1A: discover automation projects before dependent rows because
        // `pending_entity_changes` emits tasks prior to projects/topics.
        for change in group.changes() {
            if let EntityChange::Upsert(EntityPayload::Project(project)) = change
                && project.kind == ProjectKind::Automation
            {
                next_projects.insert(project.id);
                next_keys.insert(EntityKey::Project(project.id));
            }
        }
        // Pass 1B: register automation-owned topics, requests, and tasks.
        for change in group.changes() {
            if let EntityChange::Upsert(EntityPayload::Topic(topic)) = change
                && (topic.automation_id.is_some() || next_projects.contains(&topic.project_id))
            {
                next_topics.insert(topic.id);
                next_keys.insert(EntityKey::Topic(topic.id));
            }
        }
        for change in group.changes() {
            match change {
                EntityChange::Upsert(EntityPayload::ResearchRequest(request))
                | EntityChange::EnsureResearchRequest(request) => {
                    if request.automation_id.is_some()
                        || next_projects.contains(&request.project_id)
                        || request
                            .topic_id
                            .is_some_and(|tid| next_topics.contains(&tid))
                    {
                        next_requests.insert(request.id);
                        next_keys.insert(EntityKey::ResearchRequest(request.id));
                    }
                }
                EntityChange::Upsert(EntityPayload::Task(task)) => {
                    if task.automation_id.is_some()
                        || next_projects.contains(&task.project_id)
                        || task.topic_id.is_some_and(|tid| next_topics.contains(&tid))
                    {
                        next_tasks.insert(task.id);
                        next_keys.insert(EntityKey::Task(task.id));
                    }
                }
                EntityChange::Upsert(EntityPayload::Run(run)) => {
                    if let Some(owner) = run.planning_owner.as_ref()
                        && (owner.automation_id.is_some()
                            || run
                                .project_plan
                                .is_some_and(|pid| next_projects.contains(&pid)))
                    {
                        next_requests.insert(owner.request_id);
                        next_keys.insert(EntityKey::ResearchRequest(owner.request_id));
                    }
                }
                _ => {}
            }
        }

        // Partition metadata using pre-deletion `next_topics` so any publication
        // or notification job tied to a topic deleted in the same group still
        // stays scoped to local automations.
        let mut remote_metadata = Vec::new();
        let mut local_metadata = Vec::new();
        let mut next_local_publications = self.local_publications.clone();
        let mut next_local_notification_jobs = self.local_notification_jobs.clone();
        for delta in group.metadata() {
            match delta {
                MetadataDelta::Publications(all_pubs) => {
                    let local_pubs: Vec<_> = all_pubs
                        .iter()
                        .filter(|publication| next_topics.contains(&publication.topic))
                        .cloned()
                        .collect();
                    let remote_pubs: Vec<_> = all_pubs
                        .iter()
                        .filter(|publication| !next_topics.contains(&publication.topic))
                        .cloned()
                        .collect();
                    let local_val = serde_json::to_value(&local_pubs).map_err(|e| e.to_string())?;
                    let empty_array = json!([]);
                    if self.local_publications.as_ref().unwrap_or(&empty_array) != &local_val {
                        next_local_publications = Some(local_val);
                        local_metadata.push(MetadataDelta::Publications(local_pubs));
                    }
                    let remote_val =
                        serde_json::to_value(&remote_pubs).map_err(|e| e.to_string())?;
                    if self.meta_cache.get("publications").unwrap_or(&empty_array) != &remote_val {
                        remote_metadata.push(MetadataDelta::Publications(remote_pubs));
                    }
                }
                MetadataDelta::NotificationJobs(all_jobs) => {
                    let local_jobs: Vec<_> = all_jobs
                        .iter()
                        .filter(|job| job.occurrence.is_some() || next_topics.contains(&job.topic))
                        .cloned()
                        .collect();
                    let remote_jobs: Vec<_> = all_jobs
                        .iter()
                        .filter(|job| job.occurrence.is_none() && !next_topics.contains(&job.topic))
                        .cloned()
                        .collect();
                    let local_val = serde_json::to_value(&local_jobs).map_err(|e| e.to_string())?;
                    let empty_array = json!([]);
                    if self
                        .local_notification_jobs
                        .as_ref()
                        .unwrap_or(&empty_array)
                        != &local_val
                    {
                        next_local_notification_jobs = Some(local_val);
                        local_metadata.push(MetadataDelta::NotificationJobs(local_jobs));
                    }
                    let remote_val =
                        serde_json::to_value(&remote_jobs).map_err(|e| e.to_string())?;
                    if self
                        .meta_cache
                        .get("notification_jobs")
                        .unwrap_or(&empty_array)
                        != &remote_val
                    {
                        remote_metadata.push(MetadataDelta::NotificationJobs(remote_jobs));
                    }
                }
                MetadataDelta::AutomationSchemaVersion(_)
                | MetadataDelta::MaxConcurrentAutomations(_)
                | MetadataDelta::RecoverySnapshot(_)
                | MetadataDelta::NextId(_)
                | MetadataDelta::RunIdFloor(_) => {
                    local_metadata.push(delta.clone());
                }
                _ => {
                    remote_metadata.push(delta.clone());
                }
            }
        }

        // Pass 2: route entity changes and record deletions after metadata split.
        let mut remote_changes = Vec::new();
        let mut local_changes = Vec::new();
        let mut deleted_keys = Vec::new();
        for change in group.changes() {
            match change {
                EntityChange::Upsert(EntityPayload::Automation(definition)) => {
                    next_keys.insert(EntityKey::Automation(definition.id));
                    local_changes.push(change.clone());
                }
                EntityChange::Upsert(EntityPayload::Occurrence(occurrence)) => {
                    next_keys.insert(EntityKey::Occurrence(occurrence.id));
                    local_changes.push(change.clone());
                }
                EntityChange::Upsert(EntityPayload::Project(project)) => {
                    if project.kind == ProjectKind::Automation {
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
                EntityChange::Upsert(EntityPayload::Topic(topic)) => {
                    if next_topics.contains(&topic.id) {
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
                EntityChange::Upsert(EntityPayload::ResearchRequest(request))
                | EntityChange::EnsureResearchRequest(request) => {
                    if next_requests.contains(&request.id) {
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
                EntityChange::Upsert(EntityPayload::Task(task)) => {
                    if next_tasks.contains(&task.id) {
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
                EntityChange::Upsert(EntityPayload::Run(run)) => {
                    let is_local = run.automation_occurrence_id.is_some()
                        || run.planning_owner.as_ref().is_some_and(|owner| {
                            owner.automation_id.is_some()
                                || next_requests.contains(&owner.request_id)
                        })
                        || run
                            .project_plan
                            .is_some_and(|pid| next_projects.contains(&pid))
                        || next_tasks.contains(&run.task_id);
                    if is_local {
                        next_keys.insert(EntityKey::Run(run.id));
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
                EntityChange::Upsert(EntityPayload::Policy(_)) => {
                    remote_changes.push(change.clone());
                }
                EntityChange::PlanRequestMapping { request_id, .. } => {
                    if next_requests.contains(request_id) {
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
                EntityChange::Delete(key) => {
                    if next_keys.contains(key)
                        || matches!(key, EntityKey::Automation(_) | EntityKey::Occurrence(_))
                    {
                        deleted_keys.push(*key);
                        local_changes.push(change.clone());
                    } else {
                        remote_changes.push(change.clone());
                    }
                }
            }
        }
        for key in deleted_keys {
            next_keys.remove(&key);
            match key {
                EntityKey::Project(id) => {
                    next_projects.remove(&id);
                }
                EntityKey::Topic(id) => {
                    next_topics.remove(&id);
                }
                EntityKey::ResearchRequest(id) => {
                    next_requests.remove(&id);
                }
                EntityKey::Task(id) => {
                    next_tasks.remove(&id);
                }
                _ => {}
            }
        }

        Ok(HybridPartition {
            remote_changes,
            remote_metadata,
            local_changes,
            local_metadata,
            next_keys,
            next_projects,
            next_topics,
            next_requests,
            next_tasks,
            next_local_publications,
            next_local_notification_jobs,
        })
    }

    fn commit_remote_payload(
        &mut self,
        group: &StagedGroup,
        remote_changes: &[EntityChange],
        remote_metadata: &[MetadataDelta],
    ) -> Result<(), String> {
        // Build the payload exactly once. Rebuilding it after a 409 would
        // recompute collection deletions against the peer's refreshed state
        // and could delete rows another device just created.
        let mut cache = self.meta_cache.clone();
        let (mut changes, deletions, metadata) = group_payload_parts(
            remote_changes,
            remote_metadata,
            &self.root,
            &mut cache,
            self.expected_rev + 1,
        )?;
        if changes.is_empty() && deletions.is_empty() && metadata.is_empty() {
            self.meta_cache = cache;
            return Ok(());
        }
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

impl CommitSink for RemoteStorage {
    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        if group.workspace() != self.workspace {
            return Err("remote storage workspace identity changed".into());
        }
        if self.local_db.is_none() {
            return self.commit_remote_payload(group, group.changes(), group.metadata());
        }
        let partition = self.partition_group(group)?;
        self.commit_remote_payload(group, &partition.remote_changes, &partition.remote_metadata)?;
        if !partition.local_changes.is_empty() || !partition.local_metadata.is_empty() {
            let dedup_key = format!(
                "hybrid:{}:{}:{}",
                group.workspace(),
                group.generation(),
                crate::sqlite_v4::SqliteV4::group_intent_hash(group)?
            );
            let local_db = self.local_db.as_mut().expect("checked local_db is present");
            local_db.commit_hybrid_local(
                &partition.local_changes,
                &partition.local_metadata,
                &dedup_key,
            )?;
        }
        self.local_keys = partition.next_keys;
        self.local_automation_projects = partition.next_projects;
        self.local_automation_topics = partition.next_topics;
        self.local_automation_requests = partition.next_requests;
        self.local_automation_tasks = partition.next_tasks;
        self.local_publications = partition.next_local_publications;
        self.local_notification_jobs = partition.next_local_notification_jobs;
        Ok(())
    }
}

fn group_payload_parts(
    changes_in: &[EntityChange],
    metadata_in: &[MetadataDelta],
    root: &Path,
    meta_cache: &mut BTreeMap<String, Value>,
    activity_seq: u64,
) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>), String> {
    let mut changes = Vec::new();
    let mut deletions = Vec::new();
    let mut metadata = Vec::new();
    for change in changes_in {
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
    for delta in metadata_in {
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
    let Some(values) = meta_cache
        .get("research_requests")
        .and_then(Value::as_array)
    else {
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

/// Content-addressed attachment transport shared by cloud-primary and central
/// server storage. The UI imports files through [`crate::attachments`], which
/// delegates deduplicated uploads and on-demand downloads to this transport.
pub trait AttachmentTransport: Send + Sync {
    fn head(&self, sha256: &str) -> Result<bool, String>;
    fn get(&self, sha256: &str) -> Result<Vec<u8>, String>;
    fn put(
        &self,
        sha256: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), String>;
}

struct RemoteAttachmentTransport {
    api: RemoteApi,
}

impl AttachmentTransport for RemoteAttachmentTransport {
    fn head(&self, sha256: &str) -> Result<bool, String> {
        self.api
            .attachment_head(sha256)
            .map_err(|error| error.to_string())
    }

    fn get(&self, sha256: &str) -> Result<Vec<u8>, String> {
        self.api
            .attachment_get(sha256)
            .map_err(|error| error.to_string())
    }

    fn put(
        &self,
        sha256: &str,
        bytes: &[u8],
        media_type: &str,
        extension: &str,
    ) -> Result<(), String> {
        self.api
            .attachment_put(sha256, bytes, media_type, extension)
            .map_err(|error| error.to_string())
    }
}

#[derive(Clone)]
struct AttachmentSource {
    transport: Arc<dyn AttachmentTransport>,
    cache_dir: PathBuf,
}

static ATTACHMENTS: OnceLock<RwLock<Option<AttachmentSource>>> = OnceLock::new();

fn attachments() -> &'static RwLock<Option<AttachmentSource>> {
    ATTACHMENTS.get_or_init(|| RwLock::new(None))
}

fn configure_attachments(api: RemoteApi, cache_dir: PathBuf) -> Result<(), String> {
    configure_attachment_transport(Arc::new(RemoteAttachmentTransport { api }), cache_dir)
}

/// Install the attachment transport used by ordinary Research material import
/// and lazy attachment reads. Passing `None` is equivalent to
/// [`clear_attachments`].
pub fn configure_attachment_transport(
    transport: Arc<dyn AttachmentTransport>,
    cache_dir: PathBuf,
) -> Result<(), String> {
    std::fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("Cannot create attachment cache: {error}"))?;
    let mut slot = attachments()
        .write()
        .unwrap_or_else(|error| error.into_inner());
    *slot = Some(AttachmentSource {
        transport,
        cache_dir,
    });
    Ok(())
}

pub fn clear_attachments() {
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

pub fn upload_imported_attachment(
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
    if matches!(source.transport.head(&sha), Ok(true)) {
        return Ok(());
    }
    let extension = Path::new(&attachment.relative_path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("bin");
    source
        .transport
        .put(&sha, bytes, &attachment.media_type, extension)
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

fn cache_path_for(
    data_dir: &Path,
    attachment: &crate::attachments::Attachment,
    name: &str,
) -> PathBuf {
    if let Some(source) = attachment_source() {
        source.cache_dir.join(format!(
            "{}.{}",
            attachment.content_sha256,
            extension_for(name)
        ))
    } else {
        data_dir.join("cache/attachments").join(format!(
            "{}.{}",
            attachment.content_sha256,
            extension_for(name)
        ))
    }
}

/// Populate `attachments/<name>` from the local content-addressed SHA-256
/// cache if present, without making any network requests.
pub fn ensure_cached_attachment_locally(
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

pub fn ensure_remote_attachment(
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
        .transport
        .get(&attachment.content_sha256)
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
            attachments: Vec::new(),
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
            attachments: Vec::new(),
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

    fn group_payload(
        group: &StagedGroup,
        root: &Path,
        meta_cache: &mut BTreeMap<String, Value>,
        activity_seq: u64,
    ) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>), String> {
        group_payload_parts(
            group.changes(),
            group.metadata(),
            root,
            meta_cache,
            activity_seq,
        )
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
            local_db: None,
            local_keys: BTreeSet::new(),
            local_automation_projects: BTreeSet::new(),
            local_automation_topics: BTreeSet::new(),
            local_automation_requests: BTreeSet::new(),
            local_automation_tasks: BTreeSet::new(),
            local_publications: None,
            local_notification_jobs: None,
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
            .stage_with_metadata(vec![], vec![MetadataDelta::Publications(vec![own])], vec![])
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
            attachments: Vec::new(),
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
        storage
            .commit(&group)
            .expect("commit after transport failure");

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
        let filtered_meta = filter_bootstrap_meta(&bootstrap, bootstrap_meta(&bootstrap));
        let non_auto_topics = session
            .store
            .topics()
            .iter()
            .filter(|topic| !session.store.topic_is_automation_owned(topic))
            .count();
        let non_auto_requests = session
            .store
            .research_requests()
            .iter()
            .filter(|request| !session.store.request_is_automation_owned(request))
            .count();
        let non_auto_pubs = session
            .store
            .publications()
            .iter()
            .filter(|publication| !session.store.publication_is_automation_owned(publication))
            .count();
        assert!(
            non_auto_topics
                <= bootstrap
                    .get("topics")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0)
        );
        assert_eq!(
            non_auto_requests,
            filtered_meta
                .get("research_requests")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0)
        );
        assert_eq!(
            non_auto_pubs,
            filtered_meta
                .get("publications")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0)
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
        assert!(store.automations().is_empty());
        assert_eq!(
            store.projects().len(),
            session
                .store
                .projects()
                .iter()
                .filter(|project| project.kind != ProjectKind::Automation)
                .count()
        );
        assert_eq!(
            store.tasks().len(),
            session
                .store
                .tasks()
                .iter()
                .filter(|task| !session.store.task_is_automation_owned(task))
                .count()
        );
        assert_eq!(
            store.runs().len(),
            session
                .store
                .runs()
                .iter()
                .filter(|run| !session.store.run_is_automation_owned(run))
                .count()
        );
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
        let task = session
            .store
            .tasks()
            .iter()
            .find(|task| !session.store.task_is_automation_owned(task))
            .cloned()
            .expect("ordinary task");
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
        std::fs::write(
            dir.join("cache/attachments").join(format!("{sha}.png")),
            bytes,
        )
        .unwrap();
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
    fn decode_remote_bootstrap_strips_automations_and_preserves_peer_active_research_runs() {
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
        let auto_project_id = seed
            .ensure_automation_project(dir.join("automations").display().to_string())
            .unwrap();
        let research_task_id = seed
            .create_task(
                "Research Task",
                project_id,
                crate::domain::Stage::InProgress,
                None,
            )
            .unwrap();
        let auto_task_id = seed
            .create_task(
                "Auto Task",
                auto_project_id,
                crate::domain::Stage::InProgress,
                None,
            )
            .unwrap();
        seed.task_mut(auto_task_id).unwrap().automation_id = Some(5);
        let research_run_id = 10;
        let auto_run_id = 11;
        seed.push_run(crate::domain::AgentRun {
            automation_occurrence_id: None,
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: research_run_id,
            task_title: "Research Task".into(),
            directory: dir.display().to_string(),
            prompt: "p".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: Some("sess-a".into()),
            exit_code: None,
            task_id: research_task_id,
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
        seed.push_run(crate::domain::AgentRun {
            automation_occurrence_id: Some(77),
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: auto_run_id,
            task_title: "Auto Task".into(),
            directory: dir.display().to_string(),
            prompt: "p".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: Some("sess-b".into()),
            exit_code: None,
            task_id: auto_task_id,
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
            project_id: auto_project_id,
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
            research_goal_id: Some(auto_task_id),
            research_goal_ids: vec![auto_task_id],
            research_topic_id: None,
            run_ids: vec![auto_run_id],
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
            "projects": [
                {
                    "position": 0,
                    "id": project_id,
                    "kind": "user",
                    "payload": serde_json::to_string(&seed.projects()[0]).unwrap(),
                },
                {
                    "position": 1,
                    "id": auto_project_id,
                    "kind": "automation",
                    "payload": serde_json::to_string(&seed.projects()[1]).unwrap(),
                }
            ],
            "topics": [{
                "position": 0,
                "id": seed.topics()[0].id,
                "project_id": project_id,
                "payload": serde_json::to_string(&seed.topics()[0]).unwrap(),
            }],
            "research_requests": [],
            "tasks": [
                {
                    "position": 0,
                    "id": research_task_id,
                    "project_id": project_id,
                    "topic_id": null,
                    "stage": "InProgress",
                    "archived": 0,
                    "automation_id": null,
                    "payload": serde_json::to_string(seed.task(research_task_id).unwrap()).unwrap(),
                },
                {
                    "position": 1,
                    "id": auto_task_id,
                    "project_id": auto_project_id,
                    "topic_id": null,
                    "stage": "InProgress",
                    "archived": 0,
                    "automation_id": 5,
                    "payload": serde_json::to_string(seed.task(auto_task_id).unwrap()).unwrap(),
                }
            ],
            "policies": [],
            "automations": [{
                "position": 0,
                "id": definition.id,
                "project_id": auto_project_id,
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
            "runs": [
                {
                    "position": 0,
                    "id": research_run_id,
                    "task_id": research_task_id,
                    "occurrence_id": null,
                    "status": "Running",
                    "research_kind": "Collect",
                    "has_body": 0,
                    "body_bytes": 0,
                    "payload": serde_json::to_string(&seed.runs()[0]).unwrap(),
                },
                {
                    "position": 1,
                    "id": auto_run_id,
                    "task_id": auto_task_id,
                    "occurrence_id": 77,
                    "status": "Running",
                    "research_kind": "Collect",
                    "has_body": 0,
                    "body_bytes": 0,
                    "payload": serde_json::to_string(&seed.runs()[1]).unwrap(),
                }
            ],
            "publications": [],
        });
        let temp_db = dir.join("cache/remote-bootstrap.sqlite3");
        let (rev, decoded, _) = decode_remote_bootstrap(&dir, &temp_db, &mut bootstrap).unwrap();
        assert_eq!(rev, 3);
        assert_eq!(decoded.runs().len(), 1);
        assert_eq!(decoded.runs()[0].id, research_run_id);
        assert_eq!(decoded.runs()[0].status, "Running");
        assert!(decoded.automations().is_empty());
        assert!(decoded.all_occurrences().is_empty());
        assert!(decoded.automation_project().is_none());
        assert!(!decoded.has_tracked_changes());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hybrid_storage_routes_automations_locally_and_research_remotely() {
        use crate::automation::{
            AutomationDefinition, AutomationOccurrence, AutomationOccurrenceSnapshot,
            AutomationPolicy, AutomationShape, DefinitionStatus, OccurrenceStatus, TimeWindow,
            TriggerSource,
        };
        use crate::automation_execution::build_template;
        use crate::automation_schedule::{Schedule, ScheduleSpec};
        use crate::domain::{AgentRun, PlanningOwner, Project, Stage, Task, Topic};
        use crate::persistence_journal::ChangeJournal;
        use crate::request_planning::ResearchRequest;

        let dir = std::env::temp_dir().join(format!(
            "remote-storage-hybrid-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("automations.sqlite3");
        let (local_db, local_incarnation) =
            crate::sqlite_v4::SqliteV4::open_or_create_local_automations(&db_path, &dir).unwrap();

        let state = Arc::new(std::sync::Mutex::new(FakeState::default()));
        {
            let mut guard = state.lock().unwrap();
            for rev in 2..=10 {
                guard.responses.push_back(Ok(CommitResponse {
                    server_rev: rev,
                    already_durable: false,
                }));
            }
        }
        let mut storage = fake_storage(state.clone(), 1, BTreeMap::new());
        storage.root = dir.clone();
        storage.attach_local_automations(local_db).unwrap();

        let mut journal = ChangeJournal::resume(7, 0);

        // 1) Pure automation commit: automation project, definition, topic, task,
        //    occurrence, run with body, local publication, notification job, and
        //    NextId/RunIdFloor metadata -> ZERO remote commits!
        let auto_proj = Project {
            id: 500,
            name: "Automations".into(),
            key: "AUTO500".into(),
            directory: dir.join("automations").display().to_string(),
            research_brief: String::new(),
            kind: ProjectKind::Automation,
        };
        let auto_topic = Topic {
            id: 501,
            project_id: 500,
            name: "Daily Topic".into(),
            archived: false,
            replanned_from: None,
            automation_id: Some(600),
        };
        let template = build_template("Check feed", "Summary").unwrap();
        let auto_def = AutomationDefinition {
            id: 600,
            version: 1,
            project_id: 500,
            shape: AutomationShape::Research,
            name: "Local Feed".into(),
            objective: "Check feed".into(),
            expected_result: "Summary".into(),
            schedule: Schedule {
                spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
                timezone: "UTC".into(),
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
        let auto_task = Task {
            id: 502,
            created_at: String::new(),
            title: "Auto Goal".into(),
            description: String::new(),
            project_id: 500,
            topic_id: Some(501),
            parent_id: None,
            stage: Stage::Done,
            labels: Vec::new(),
            due_date: String::new(),
            comments: Vec::new(),
            attachments: Vec::new(),
            activity: Vec::new(),
            research: None,
            approved_plan: None,
            archived: false,
            automation_id: Some(600),
        };
        let auto_req = ResearchRequest {
            id: 503,
            project_id: 500,
            topic_id: Some(501),
            automation_id: Some(600),
            expected_result: None,
            revision: 1,
            provisional_topic_name: None,
            input: "Plan".into(),
            submitted_at: "2026-12-01T00:00:00Z".into(),
            planning_run_id: Some(506),
            goal_ids: vec![502],
            brief: None,
            understanding_required: false,
            understanding: None,
            understanding_confirmed: true,
            understanding_feedback: String::new(),
            understanding_source_signature: String::new(),
            understanding_turns: Vec::new(),
            understanding_draft: String::new(),
            attachments: Vec::new(),
        };
        let auto_occ = AutomationOccurrence {
            id: 504,
            automation_id: 600,
            definition_version: 1,
            source: TriggerSource::Scheduled,
            trigger_key: "scheduled:600:100".into(),
            scheduled_for: Some(100),
            requested_at: None,
            actual_started_at: Some(100),
            timezone: "UTC".into(),
            reference_time: 100,
            data_window: TimeWindow::unresolved("test"),
            snapshot: AutomationOccurrenceSnapshot {
                objective: "Check feed".into(),
                expected_result: "Summary".into(),
                shape: Some(AutomationShape::Research),
                template,
                models: std::array::from_fn(|_| "m".to_string()),
                agents: Default::default(),
                materials: Vec::new(),
                policy: AutomationPolicy::default(),
                approval_version: 1,
                approval_signature: "sig".into(),
            },
            status: OccurrenceStatus::Succeeded,
            reason: None,
            research_goal_id: Some(502),
            research_goal_ids: vec![502],
            research_topic_id: Some(501),
            run_ids: vec![505],
            final_run_id: Some(505),
            unread: true,
            skipped_count: 0,
            skipped_from: None,
            skipped_to: None,
            created_at: 100,
            deadline_at: None,
            retry_requested_at: None,
        };
        let auto_run = AgentRun {
            automation_occurrence_id: Some(504),
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: 505,
            task_title: "Auto Goal".into(),
            directory: dir.join("automations").display().to_string(),
            prompt: String::new(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: Some("2026-12-01T00:01:00Z".into()),
            session_id: None,
            exit_code: Some(0),
            task_id: 502,
            agent: "opencode".into(),
            model: "m".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: Vec::new(),
            output: "Local automation body".into(),
            attachments: Vec::new(),
            research_kind: Some(crate::research::ResearchKind::Advise),
            sources: Vec::new(),
            input_signature: String::new(),
        };
        let auto_plan_run = AgentRun {
            automation_occurrence_id: None,
            planning_owner: Some(PlanningOwner {
                request_id: 503,
                revision: 1,
                automation_id: Some(600),
            }),
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: Some(500),
            id: 506,
            task_title: "Plan".into(),
            directory: dir.join("automations").display().to_string(),
            prompt: "Plan prompt".into(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: Some("2026-12-01T00:00:10Z".into()),
            session_id: None,
            exit_code: Some(0),
            task_id: 0,
            agent: "opencode".into(),
            model: "m".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: Vec::new(),
            output: "Plan output".into(),
            attachments: Vec::new(),
            research_kind: Some(crate::research::ResearchKind::Goal),
            sources: Vec::new(),
            input_signature: String::new(),
        };
        let mut auto_pub = publication("pub-auto");
        auto_pub.topic = 501;
        let auto_job = crate::notification::NotificationJob {
            id: "job-auto".into(),
            topic: 501,
            occurrence: Some(504),
            status: "pending".into(),
            title: "Auto done".into(),
            summary: String::new(),
            fingerprint: "fp-a".into(),
            url: String::new(),
            destination: String::new(),
            attempts: 0,
            sent_chunks: 0,
            last_error: String::new(),
            created_at: 100,
            updated_at: 100,
        };
        let group1 = journal
            .stage_with_metadata(
                vec![
                    EntityChange::Upsert(EntityPayload::Task(auto_task)),
                    EntityChange::Upsert(EntityPayload::Project(auto_proj)),
                    EntityChange::Upsert(EntityPayload::Topic(auto_topic)),
                    EntityChange::EnsureResearchRequest(auto_req),
                    EntityChange::Upsert(EntityPayload::Run(auto_run)),
                    EntityChange::Upsert(EntityPayload::Automation(auto_def)),
                    EntityChange::Upsert(EntityPayload::Occurrence(auto_occ)),
                ],
                vec![
                    MetadataDelta::NextId(900),
                    MetadataDelta::RunIdFloor(901),
                    MetadataDelta::MaxConcurrentAutomations(3),
                    MetadataDelta::Publications(vec![auto_pub.clone()]),
                    MetadataDelta::NotificationJobs(vec![auto_job.clone()]),
                ],
                vec![],
            )
            .unwrap();
        storage.commit(&group1).unwrap();
        assert_eq!(state.lock().unwrap().commits.len(), 0);
        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 1);
        let loaded_local = reader_db.load_store().unwrap();
        assert_eq!(loaded_local.automations().len(), 1);
        assert_eq!(loaded_local.all_occurrences().len(), 1);
        assert_eq!(loaded_local.research_requests().len(), 1);
        assert_eq!(loaded_local.research_requests()[0].id, 503);
        assert_eq!(loaded_local.publications().len(), 1);
        assert_eq!(loaded_local.notification_jobs().len(), 1);
        assert_eq!(
            loaded_local
                .runs()
                .iter()
                .find(|r| r.id == 505)
                .unwrap()
                .output,
            "Local automation body"
        );
        drop(reader_db);

        // 1b) Automation planning runs & `PlanRequestMapping` (both for an
        //     already-known automation request and for a request only identified
        //     by its planning run in the same group) -> STILL ZERO remote commits!
        let mut auto_plan_run_2 = auto_plan_run.clone();
        auto_plan_run_2.id = 507;
        auto_plan_run_2.planning_owner = Some(PlanningOwner {
            request_id: 508,
            revision: 1,
            automation_id: Some(600),
        });
        let group1b = journal
            .stage(vec![
                EntityChange::PlanRequestMapping {
                    request_id: 503,
                    revision: 1,
                    run_id: 506,
                },
                EntityChange::Upsert(EntityPayload::Run(auto_plan_run)),
                EntityChange::PlanRequestMapping {
                    request_id: 508,
                    revision: 1,
                    run_id: 507,
                },
                EntityChange::Upsert(EntityPayload::Run(auto_plan_run_2)),
            ])
            .unwrap();
        storage.commit(&group1b).unwrap();
        assert_eq!(state.lock().unwrap().commits.len(), 0);
        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 2);
        drop(reader_db);

        // 2) Pure ordinary Research commit: remote only, ZERO local SQLite commits!
        let user_proj = Project {
            id: 1,
            name: "Research".into(),
            key: "RES1".into(),
            directory: dir.join("projects/project-1").display().to_string(),
            research_brief: String::new(),
            kind: ProjectKind::User,
        };
        let user_topic = Topic {
            id: 2,
            project_id: 1,
            name: "Topic".into(),
            archived: false,
            replanned_from: None,
            automation_id: None,
        };
        let user_task = Task {
            id: 3,
            created_at: String::new(),
            title: "Research Goal".into(),
            description: String::new(),
            project_id: 1,
            topic_id: Some(2),
            parent_id: None,
            stage: Stage::Done,
            labels: Vec::new(),
            due_date: String::new(),
            comments: Vec::new(),
            attachments: Vec::new(),
            activity: Vec::new(),
            research: None,
            approved_plan: None,
            archived: false,
            automation_id: None,
        };
        let user_req = ResearchRequest {
            id: 4,
            project_id: 1,
            topic_id: Some(2),
            automation_id: None,
            expected_result: None,
            revision: 1,
            provisional_topic_name: None,
            input: "Research plan".into(),
            submitted_at: "2026-12-01T00:00:00Z".into(),
            planning_run_id: Some(5),
            goal_ids: vec![3],
            brief: None,
            understanding_required: false,
            understanding: None,
            understanding_confirmed: true,
            understanding_feedback: String::new(),
            understanding_source_signature: String::new(),
            understanding_turns: Vec::new(),
            understanding_draft: String::new(),
            attachments: Vec::new(),
        };
        let user_run = AgentRun {
            automation_occurrence_id: None,
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: 6,
            task_title: "Research Goal".into(),
            directory: dir.join("projects/project-1").display().to_string(),
            prompt: String::new(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: Some("2026-12-01T00:01:00Z".into()),
            session_id: None,
            exit_code: Some(0),
            task_id: 3,
            agent: "opencode".into(),
            model: "m".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: Vec::new(),
            output: "Remote research body".into(),
            attachments: Vec::new(),
            research_kind: Some(crate::research::ResearchKind::Advise),
            sources: Vec::new(),
            input_signature: String::new(),
        };
        let mut user_pub = publication("pub-research");
        user_pub.topic = 2;
        let user_job = crate::notification::NotificationJob {
            id: "job-research".into(),
            topic: 2,
            occurrence: None,
            status: "pending".into(),
            title: "Research done".into(),
            summary: String::new(),
            fingerprint: "fp-r".into(),
            url: String::new(),
            destination: String::new(),
            attempts: 0,
            sent_chunks: 0,
            last_error: String::new(),
            created_at: 100,
            updated_at: 100,
        };
        let group2 = journal
            .stage_with_metadata(
                vec![
                    EntityChange::Upsert(EntityPayload::Project(user_proj)),
                    EntityChange::Upsert(EntityPayload::Topic(user_topic)),
                    EntityChange::EnsureResearchRequest(user_req),
                    EntityChange::Upsert(EntityPayload::Task(user_task)),
                    EntityChange::Upsert(EntityPayload::Run(user_run)),
                ],
                vec![
                    MetadataDelta::Publications(vec![auto_pub.clone(), user_pub.clone()]),
                    MetadataDelta::NotificationJobs(vec![auto_job.clone(), user_job.clone()]),
                ],
                vec![],
            )
            .unwrap();
        storage.commit(&group2).unwrap();
        assert_eq!(state.lock().unwrap().commits.len(), 1);
        {
            let guard = state.lock().unwrap();
            let remote_commit = &guard.commits[0];
            let remote_tables: Vec<&str> = remote_commit["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|c| c["table"].as_str())
                .collect();
            assert!(remote_tables.contains(&"projects"));
            assert!(remote_tables.contains(&"research_requests"));
            assert!(remote_tables.contains(&"publications"));
            assert!(!remote_tables.contains(&"automations"));
            // Only the research publication went to remote, not the local automation publication.
            let pub_rows: Vec<&str> = remote_commit["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| c["table"] == "publications")
                .filter_map(|c| c["row"]["id"].as_str())
                .collect();
            assert_eq!(pub_rows, vec!["pub-research"]);
        }
        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 2);
        drop(reader_db);

        // 2b) Ordinary research `PlanRequestMapping` goes to remote metadata only.
        let group2b = journal
            .stage(vec![EntityChange::PlanRequestMapping {
                request_id: 4,
                revision: 1,
                run_id: 5,
            }])
            .unwrap();
        storage.commit(&group2b).unwrap();
        assert_eq!(state.lock().unwrap().commits.len(), 2);
        {
            let guard = state.lock().unwrap();
            let meta_keys: Vec<&str> = guard.commits[1]["metadata"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["key"].as_str())
                .collect();
            assert!(meta_keys.contains(&"request_plan:4:1"));
        }
        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 2);
        drop(reader_db);

        // 3) Mixed group with deletions + retry idempotency:
        //    delete automation run 505 locally + delete research run 6 remotely.
        //    First attempt returns transient 503 -> no local write yet; retry succeeds once.
        state.lock().unwrap().responses.push_front(Err(RemoteError {
            status: Some(503),
            message: "unavailable".into(),
        }));
        let group3 = journal
            .stage(vec![
                EntityChange::Delete(EntityKey::Run(505)),
                EntityChange::Delete(EntityKey::Run(6)),
            ])
            .unwrap();
        assert!(storage.commit(&group3).is_err());
        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 2);
        drop(reader_db);

        storage.commit(&group3).unwrap();
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.commits.len(), 4);
            assert_eq!(
                guard.commits[2]["client_gen"],
                guard.commits[3]["client_gen"]
            );
            for attempt in [&guard.commits[2], &guard.commits[3]] {
                let remote_dels: Vec<(&str, u64)> = attempt["deletions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|d| Some((d["table"].as_str()?, d["key"].as_u64()?)))
                    .collect();
                assert!(remote_dels.contains(&("runs", 6)));
                assert!(!remote_dels.contains(&("runs", 505)));
            }
        }

        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 3);
        let after_del = reader_db.load_store().unwrap();
        assert!(after_del.runs().iter().all(|r| r.id != 505));
        assert!(after_del.runs().iter().any(|r| r.id == 506));
        drop(reader_db);

        // 4) Deleting remaining local automation task/topic/request produces ZERO remote commits.
        let before_remote_commits = state.lock().unwrap().commits.len();
        let group4 = journal
            .stage(vec![
                EntityChange::Delete(EntityKey::Task(502)),
                EntityChange::Delete(EntityKey::Topic(501)),
                EntityChange::Delete(EntityKey::ResearchRequest(503)),
            ])
            .unwrap();
        storage.commit(&group4).unwrap();
        assert_eq!(state.lock().unwrap().commits.len(), before_remote_commits);
        let reader_db =
            crate::sqlite_v4::SqliteV4::open(&db_path, &dir, local_incarnation).unwrap();
        assert_eq!(reader_db.durable_generation().unwrap(), 4);
        let final_local = reader_db.load_store().unwrap();
        assert!(final_local.tasks().is_empty());
        assert!(final_local.topics().is_empty());
        assert!(final_local.research_requests().is_empty());
        drop(reader_db);

        // 5) Direct idempotency check on `SqliteV4::commit_hybrid_local`.
        drop(storage);
        let (mut reopened_local, _) =
            crate::sqlite_v4::SqliteV4::open_or_create_local_automations(&db_path, &dir).unwrap();
        let gen_a = reopened_local
            .commit_hybrid_local(&[], &[MetadataDelta::NextId(1234)], "hybrid:dedup:test")
            .unwrap();
        let gen_b = reopened_local
            .commit_hybrid_local(&[], &[MetadataDelta::NextId(1234)], "hybrid:dedup:test")
            .unwrap();
        assert_eq!(gen_a, 5);
        assert_eq!(gen_b, 5);
        assert_eq!(reopened_local.durable_generation().unwrap(), 5);
        assert_eq!(reopened_local.load_store().unwrap().next_id(), 1234);
        drop(reopened_local);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

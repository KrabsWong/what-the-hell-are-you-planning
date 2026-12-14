//! Durable persistence backend for the authoritative Research store.
//!
//! Hydrates the store from Cloudflare D1 and commits every atomic change group
//! back through [`RemoteStorage`], so the server process is a stateless compute
//! node with a bounded local attachment cache.

use crate::{bootstrap, config::ServerConfig};
use planning_core::{
    domain::{REMOTE_ID_EPOCH_MS, Store},
    persistence_journal::{CommitSink, StagedGroup},
    remote_api::RemoteApi,
    remote_config::{MODE_SERVER, RemoteConfig},
    remote_storage::{RemoteRuntime, RemoteStorage},
    sqlite_v4::store_from_bootstrap_json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Number of extra attempts after the first failed Cloudflare commit. The
/// remote-sync Worker deduplicates by `(device_id, client_gen)`, so replaying
/// the same group after an ambiguous network failure is safe.
const CLOUDFLARE_COMMIT_ATTEMPTS: u32 = 3;

/// Local warm snapshot written after hydration and every successful commit so a
/// restarted server can replay incremental changes instead of refetching the
/// whole workspace.
const SNAPSHOT_FILE: &str = "server-snapshot.json";

#[derive(Serialize, Deserialize)]
struct ServerSnapshot {
    server_rev: u64,
    store: Store,
}

pub fn snapshot_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join(SNAPSHOT_FILE)
}

/// Load the persisted warm snapshot, if it exists and deserializes cleanly.
/// Removed entities from an older release are stripped before decoding.
pub fn read_server_snapshot(data_dir: &Path) -> Option<(u64, Store)> {
    let path = snapshot_path(data_dir);
    let bytes = std::fs::read(&path).ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    planning_core::sqlite_v4::sanitize_removed_entities(&mut value);
    let snapshot: ServerSnapshot = serde_json::from_value(value).ok()?;
    Some((snapshot.server_rev, snapshot.store))
}

/// Atomically persist the warm snapshot through a temporary file and rename.
pub fn write_server_snapshot(
    data_dir: &Path,
    server_rev: u64,
    store: &Store,
) -> Result<(), String> {
    let cache = data_dir.join("cache");
    std::fs::create_dir_all(&cache)
        .map_err(|error| format!("Cannot create snapshot directory: {error}"))?;
    let target = snapshot_path(data_dir);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(1);
    let temporary = cache.join(format!(
        ".{SNAPSHOT_FILE}.{}.{nonce}.tmp",
        std::process::id()
    ));
    let snapshot = ServerSnapshot {
        server_rev,
        store: store.clone(),
    };
    let payload = serde_json::to_vec(&snapshot)
        .map_err(|error| format!("Cannot encode server snapshot: {error}"))?;
    if let Err(error) = std::fs::write(&temporary, &payload) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Cannot write server snapshot: {error}"));
    }
    if let Err(error) = std::fs::rename(&temporary, &target) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Cannot install server snapshot: {error}"));
    }
    Ok(())
}

/// Run a blocking remote-sync call on a plain OS thread when the caller is
/// inside a Tokio runtime. `reqwest::blocking` builds a temporary shell runtime
/// (in debug builds) and cannot do that from an async context, so routing the
/// call through a scoped thread keeps both axum handlers and the scheduler
/// worker safe. Outside a runtime the closure runs directly.
pub fn run_blocking<T: Send>(call: impl FnOnce() -> T + Send) -> T {
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(call)
                .join()
                .expect("blocking Cloudflare worker panicked")
        })
    } else {
        call()
    }
}

pub struct BootedStorage {
    pub persistence: Persistence,
    pub store: Store,
    /// Last durable revision visible at boot.
    pub rev: u64,
    /// Workspace identity used by the change journal.
    pub workspace: u64,
}

pub struct Persistence(CloudflarePersistence);

enum WorkerTask {
    Commit {
        group: StagedGroup,
        reply: mpsc::SyncSender<Result<u64, String>>,
    },
    Body {
        run_id: u64,
        reply: mpsc::SyncSender<Result<Option<String>, String>>,
    },
}

pub struct CloudflarePersistence {
    tx: mpsc::SyncSender<WorkerTask>,
    _worker: Option<JoinHandle<()>>,
    durable_rev: u64,
}

impl Persistence {
    /// Commit one atomic group and return the authoritative Cloudflare D1
    /// revision assigned by the remote-sync Worker.
    pub fn commit(&mut self, group: &StagedGroup) -> Result<u64, String> {
        self.0.commit(group)
    }

    pub fn durable_rev(&self) -> u64 {
        self.0.durable_rev
    }

    /// Read a lazily persisted run body.
    pub fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        self.0.body(run_id)
    }
}

impl CloudflarePersistence {
    fn new(mut storage: RemoteStorage, api: RemoteApi, durable_rev: u64) -> Self {
        let (tx, rx) = mpsc::sync_channel::<WorkerTask>(64);
        let worker = thread::Builder::new()
            .name("cloudflare-persistence".into())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    match task {
                        WorkerTask::Commit { group, reply } => {
                            let result = commit_with_retry(&mut storage, &group);
                            let _ = reply.send(result);
                        }
                        WorkerTask::Body { run_id, reply } => {
                            let result = match api.run_body(run_id) {
                                Ok(value) => Ok(run_body_value(&value)),
                                Err(error) if error.status == Some(404) => Ok(None),
                                Err(error) => {
                                    Err(format!("Cannot read Cloudflare run body: {error}"))
                                }
                            };
                            let _ = reply.send(result);
                        }
                    }
                }
            })
            .expect("spawn cloudflare persistence worker");
        Self {
            tx,
            _worker: Some(worker),
            durable_rev,
        }
    }

    fn commit(&mut self, group: &StagedGroup) -> Result<u64, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(WorkerTask::Commit {
                group: group.clone(),
                reply: reply_tx,
            })
            .map_err(|_| "Cloudflare persistence worker stopped".to_string())?;
        let result = reply_rx
            .recv()
            .map_err(|_| "Cloudflare persistence worker dropped reply".to_string())?;
        if let Ok(server_rev) = result {
            self.durable_rev = server_rev;
        }
        result
    }

    fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(WorkerTask::Body {
                run_id,
                reply: reply_tx,
            })
            .map_err(|_| "Cloudflare persistence worker stopped".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "Cloudflare persistence worker dropped reply".to_string())?
    }
}

fn commit_with_retry(storage: &mut RemoteStorage, group: &StagedGroup) -> Result<u64, String> {
    let mut attempt = 1u32;
    loop {
        match storage.commit(group) {
            Ok(()) => return Ok(storage.server_rev()),
            Err(error) if attempt < CLOUDFLARE_COMMIT_ATTEMPTS => {
                tracing::warn!(
                    attempt,
                    generation = group.generation(),
                    error = %error,
                    "cloudflare commit failed; retrying"
                );
                std::thread::sleep(Duration::from_millis(250 * u64::from(attempt)));
                attempt += 1;
            }
            Err(error) => {
                return Err(format!(
                    "Cloudflare commit failed for generation {}: {error}",
                    group.generation()
                ));
            }
        }
    }
}

fn run_body_value(value: &Value) -> Option<String> {
    value
        .get("body")
        .and_then(Value::as_str)
        .or_else(|| value.get("output").and_then(Value::as_str))
        .map(str::to_owned)
}

/// Open the Cloudflare persistence backend and return the hydrated store.
pub fn boot(config: &ServerConfig, data_dir: &Path) -> Result<BootedStorage, String> {
    boot_cloudflare(config, data_dir)
}

fn boot_cloudflare(config: &ServerConfig, data_dir: &Path) -> Result<BootedStorage, String> {
    config.cloudflare.validate()?;
    run_blocking(|| boot_cloudflare_remote(config, data_dir))
}

fn boot_cloudflare_remote(config: &ServerConfig, data_dir: &Path) -> Result<BootedStorage, String> {
    let remote_config = RemoteConfig {
        api_base_url: config.cloudflare.api_base_url.clone(),
        auth_token: config.cloudflare.auth_token()?,
        storage_mode: MODE_SERVER.into(),
        local_workspace_dir: data_dir.to_string_lossy().into_owned(),
        device_id: config.cloudflare.device_id,
        device_name: config.cloudflare.device_name.clone(),
        id_epoch_ms: REMOTE_ID_EPOCH_MS,
    };
    let api = RemoteApi::new(&remote_config.api_base_url, &remote_config.auth_token)?;
    std::fs::create_dir_all(data_dir.join("cache"))
        .map_err(|error| format!("Cannot create Cloudflare cache directory: {error}"))?;
    let mut runtime = RemoteRuntime::for_server(
        remote_config,
        api.clone(),
        data_dir.to_path_buf(),
        random_incarnation(),
    );
    let (rev, store, meta_cache) = match hydrate_warm_snapshot(
        data_dir,
        &api,
        config.cloudflare.device_id,
        REMOTE_ID_EPOCH_MS,
    ) {
        Some(hydrated) => hydrated,
        None => hydrate_full_bootstrap(&api, config.cloudflare.device_id, REMOTE_ID_EPOCH_MS)?,
    };
    runtime.meta_cache = meta_cache;
    runtime.set_rev(rev);
    if let Err(error) = write_server_snapshot(data_dir, rev, &store) {
        tracing::warn!(%error, "cannot write warm server snapshot");
    }
    let workspace = runtime.workspace;
    let storage = RemoteStorage::new(&runtime);
    Ok(BootedStorage {
        persistence: Persistence(CloudflarePersistence::new(storage, api, rev)),
        store,
        rev,
        workspace,
    })
}

/// Fetch a complete bootstrap payload, strip removed entities, and decode it
/// with the same bootstrap decoder used by incremental hydration.
fn hydrate_full_bootstrap(
    api: &RemoteApi,
    device_id: u32,
    id_epoch_ms: u64,
) -> Result<(u64, Store, BTreeMap<String, Value>), String> {
    let mut bootstrap = api
        .bootstrap()
        .map_err(|error| format!("Cannot hydrate Cloudflare workspace: {error}"))?;
    planning_core::sqlite_v4::sanitize_removed_entities(&mut bootstrap);
    let rev = bootstrap
        .get("server_rev")
        .and_then(Value::as_u64)
        .ok_or("Remote bootstrap did not include server_rev.")?;
    let mut store = store_from_bootstrap_json(&bootstrap)?;
    planning_core::persistence_live::normalize_loaded(&mut store)?;
    let mut store = store.into_durably_saved();
    store.set_remote_device_id(device_id, id_epoch_ms);
    Ok((rev, store, meta_cache_from_snapshot(&bootstrap)))
}

/// Reuse the warm snapshot and replay `/v1/changes` from its revision. Returns
/// `None` whenever the cache is missing, unreadable, or the Worker asks for a
/// full refresh, so the caller falls back to a complete bootstrap.
fn hydrate_warm_snapshot(
    data_dir: &Path,
    api: &RemoteApi,
    device_id: u32,
    id_epoch_ms: u64,
) -> Option<(u64, Store, BTreeMap<String, Value>)> {
    let (cached_rev, store) = read_server_snapshot(data_dir)?;
    let changes = match api.changes(cached_rev) {
        Ok(changes) => changes,
        Err(error) => {
            tracing::warn!(cached_rev, %error, "warm snapshot changes request failed; refreshing");
            return None;
        }
    };
    if changes
        .get("full_refresh")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let server_rev = changes.get("server_rev").and_then(Value::as_u64)?;
    if server_rev < cached_rev {
        return None;
    }
    match apply_incremental_changes(&store, &changes, device_id, id_epoch_ms) {
        Ok((store, meta_cache)) => Some((server_rev, store, meta_cache)),
        Err(error) => {
            tracing::warn!(%error, "cannot apply incremental changes; refreshing");
            None
        }
    }
}

/// Merge `/v1/changes` entities and deletions into the cached store projection.
/// The projection is decoded through the same bootstrap decoder used by a full
/// hydrate, so both paths produce identical domain state.
fn apply_incremental_changes(
    store: &Store,
    changes: &Value,
    device_id: u32,
    id_epoch_ms: u64,
) -> Result<(Store, BTreeMap<String, Value>), String> {
    let mut snapshot = bootstrap::snapshot_json(store);
    let mut bodies = Vec::new();
    for entity in changes
        .get("entities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let table = entity
            .get("table")
            .and_then(Value::as_str)
            .ok_or("remote change entity is missing a table")?;
        let row = entity
            .get("row")
            .cloned()
            .ok_or("remote change entity is missing a row")?;
        match table {
            "run_bodies" => bodies.push(row),
            _ => merge_snapshot_row(&mut snapshot, table, row)?,
        }
    }
    for deletion in changes
        .get("deleted_keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let table = deletion
            .get("table")
            .and_then(Value::as_str)
            .ok_or("remote change deletion is missing a table")?;
        let key = deletion
            .get("key")
            .ok_or("remote change deletion is missing a key")?;
        remove_snapshot_row(&mut snapshot, table, key)?;
    }

    let preserved_outputs: BTreeMap<u64, String> = store
        .runs()
        .iter()
        .filter(|run| !run.output.is_empty())
        .map(|run| (run.id, run.output.clone()))
        .collect();

    planning_core::sqlite_v4::sanitize_removed_entities(&mut snapshot);
    let mut store = store_from_bootstrap_json(&snapshot)?;
    planning_core::persistence_live::normalize_loaded(&mut store)?;
    let mut store = store.into_durably_saved();
    store.set_remote_device_id(device_id, id_epoch_ms);
    for (run_id, output) in preserved_outputs {
        if let Some(run) = store.run_mut(run_id) {
            run.output = output;
        }
    }
    for row in bodies {
        let Some(run_id) = row.get("run_id").and_then(Value::as_u64) else {
            continue;
        };
        let Some(body) = row.get("body").and_then(Value::as_str) else {
            continue;
        };
        if let Some(run) = store.run_mut(run_id) {
            run.output = body.to_owned();
        }
    }
    let meta_cache = meta_cache_from_snapshot(&snapshot);
    Ok((store, meta_cache))
}

fn snapshot_rows_mut<'a>(
    snapshot: &'a mut Value,
    table: &str,
) -> Result<&'a mut Vec<Value>, String> {
    let object = snapshot
        .as_object_mut()
        .ok_or("cached server snapshot is not an object")?;
    let entry = object
        .entry(table.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    entry
        .as_array_mut()
        .ok_or_else(|| format!("cached server snapshot table {table} is not an array"))
}

fn row_token(table: &str, row: &Value) -> Option<String> {
    match table {
        "meta" => row.get("key").and_then(Value::as_str).map(str::to_owned),
        "policies" => row
            .get("stage")
            .and_then(Value::as_u64)
            .map(|v| v.to_string()),
        "publications" => row.get("id").and_then(Value::as_str).map(str::to_owned),
        "notification_jobs" => row.get("id").and_then(Value::as_str).map(str::to_owned),
        _ => row.get("id").and_then(Value::as_u64).map(|v| v.to_string()),
    }
}

fn deletion_token(table: &str, key: &Value) -> Option<String> {
    match table {
        "meta" | "publications" | "notification_jobs" => key.as_str().map(str::to_owned),
        _ => key.as_u64().map(|v| v.to_string()),
    }
}

fn merge_snapshot_row(snapshot: &mut Value, table: &str, mut row: Value) -> Result<(), String> {
    let token =
        row_token(table, &row).ok_or_else(|| format!("{table} change has no primary key"))?;
    let rows = snapshot_rows_mut(snapshot, table)?;
    if let Some(existing) = rows
        .iter_mut()
        .find(|candidate| row_token(table, candidate).as_deref() == Some(token.as_str()))
    {
        if row.get("position").is_none()
            && let Some(position) = existing.get("position")
        {
            row["position"] = position.clone();
        }
        *existing = row;
        return Ok(());
    }
    if row.get("position").is_none() {
        let next = rows
            .iter()
            .filter_map(|candidate| candidate.get("position").and_then(Value::as_u64))
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        row["position"] = Value::from(next);
    }
    rows.push(row);
    Ok(())
}

fn remove_snapshot_row(snapshot: &mut Value, table: &str, key: &Value) -> Result<(), String> {
    if matches!(table, "run_bodies" | "server_meta") {
        return Ok(());
    }
    let Some(token) = deletion_token(table, key) else {
        return Ok(());
    };
    let rows = snapshot_rows_mut(snapshot, table)?;
    rows.retain(|candidate| row_token(table, candidate).as_deref() != Some(token.as_str()));
    Ok(())
}

fn meta_cache_from_snapshot(snapshot: &Value) -> BTreeMap<String, Value> {
    let mut cache = BTreeMap::new();
    let Some(rows) = snapshot.get("meta").and_then(Value::as_array) else {
        return cache;
    };
    for row in rows {
        let Some(key) = row.get("key").and_then(Value::as_str) else {
            continue;
        };
        if matches!(
            key,
            "topics"
                | "research_requests"
                | "publications"
                | "appearance"
                | "liquid_glass"
                | "interface_language"
                | "last_active_project"
        ) {
            continue;
        }
        let Some(payload) = row.get("payload").and_then(Value::as_str) else {
            continue;
        };
        if let Ok(value) = serde_json::from_str(payload) {
            cache.insert(key.to_owned(), value);
        }
    }
    cache
}

fn random_incarnation() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(1);
    ((nanos ^ (u64::from(std::process::id()) << 32) ^ 0x43_4C_4F_55_44) & (i64::MAX as u64)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use planning_core::domain::{Project, ProjectKind};
    use serde_json::json;

    #[test]
    fn run_body_value_accepts_worker_and_legacy_shapes() {
        assert_eq!(
            run_body_value(&json!({ "run_id": 3, "body": "report" })),
            Some("report".into())
        );
        assert_eq!(
            run_body_value(&json!({ "run_id": 3, "output": "report" })),
            Some("report".into())
        );
        assert_eq!(run_body_value(&json!({ "run_id": 3 })), None);
    }

    #[test]
    fn random_incarnation_is_never_zero() {
        assert_ne!(random_incarnation(), 0);
    }

    #[test]
    fn warm_snapshot_round_trips_revision_and_store() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::empty();
        store.set_default_model("fixture/model".into());
        write_server_snapshot(directory.path(), 42, &store).unwrap();

        let (rev, loaded) = read_server_snapshot(directory.path()).expect("warm snapshot");
        assert_eq!(rev, 42);
        assert_eq!(loaded.default_model(), "fixture/model");
        assert!(!loaded.has_tracked_changes());
    }

    fn project_row(id: u64) -> Value {
        let project = Project {
            id,
            name: format!("Project {id}"),
            key: "RESEARCH".into(),
            directory: format!("/tmp/project-{id}"),
            research_brief: String::new(),
            kind: ProjectKind::User,
        };
        json!({
            "position": id,
            "id": id,
            "kind": "user",
            "payload": serde_json::to_string(&project).unwrap(),
        })
    }

    #[test]
    fn incremental_changes_merge_and_delete_entities() {
        let store = Store::empty();
        let changes = json!({
            "server_rev": 9,
            "full_refresh": false,
            "entities": [{
                "table": "projects",
                "row": project_row(7),
            }],
            "deleted_keys": [],
        });
        let (loaded, _) =
            apply_incremental_changes(&store, &changes, 1, REMOTE_ID_EPOCH_MS).unwrap();
        assert!(loaded.project(7).is_some());

        let deletion = json!({
            "server_rev": 10,
            "full_refresh": false,
            "entities": [],
            "deleted_keys": [{ "table": "projects", "key": 7 }],
        });
        let (loaded, _) =
            apply_incremental_changes(&loaded, &deletion, 1, REMOTE_ID_EPOCH_MS).unwrap();
        assert!(loaded.project(7).is_none());
    }
}

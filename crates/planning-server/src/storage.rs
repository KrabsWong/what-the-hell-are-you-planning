//! Durable persistence backend for the authoritative Research store.
//!
//! Hydrates the store from Cloudflare D1 and commits every atomic change group
//! back through [`RemoteStorage`], so the server process is a stateless compute
//! node with a bounded local attachment cache.

use crate::config::ServerConfig;
use planning_core::{
    domain::{Store, REMOTE_ID_EPOCH_MS},
    persistence_journal::{CommitSink, StagedGroup},
    remote_api::RemoteApi,
    remote_config::{MODE_SERVER, RemoteConfig},
    remote_storage::{RemoteRuntime, RemoteStorage},
};
use serde_json::Value;
use std::{
    path::Path,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Number of extra attempts after the first failed Cloudflare commit. The
/// remote-sync Worker deduplicates by `(device_id, client_gen)`, so replaying
/// the same group after an ambiguous network failure is safe.
const CLOUDFLARE_COMMIT_ATTEMPTS: u32 = 3;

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
        reply: mpsc::SyncSender<Result<(), String>>,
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
    /// Commit one atomic group. Returns the local journal generation only for
    /// diagnostics; [`crate::engine::Engine`] owns the broadcast revision.
    pub fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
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
                                Err(error) => Err(format!("Cannot read Cloudflare run body: {error}")),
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

    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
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
        if result.is_ok() {
            self.durable_rev = group.generation();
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

fn commit_with_retry(storage: &mut RemoteStorage, group: &StagedGroup) -> Result<(), String> {
    let mut attempt = 1u32;
    loop {
        match storage.commit(group) {
            Ok(()) => return Ok(()),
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

fn boot_cloudflare_remote(
    config: &ServerConfig,
    data_dir: &Path,
) -> Result<BootedStorage, String> {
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
    let (rev, store, meta_cache) = runtime
        .hydrate_from_server()
        .map_err(|error| format!("Cannot hydrate Cloudflare workspace: {error}"))?;
    runtime.meta_cache = meta_cache;
    runtime.set_rev(rev);
    let workspace = runtime.workspace;
    let storage = RemoteStorage::new(&runtime);
    Ok(BootedStorage {
        persistence: Persistence(CloudflarePersistence::new(storage, api, rev)),
        store,
        rev,
        workspace,
    })
}

fn random_incarnation() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(1);
    ((nanos ^ (u64::from(std::process::id()) << 32) ^ 0x43_4C_4F_55_44) & (i64::MAX as u64))
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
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
}

//! Durable persistence backends for the authoritative Research store.
//!
//! `storage_backend = "sqlite"` keeps the existing local SQLite v4 behavior
//! byte-for-byte. `storage_backend = "cloudflare"` hydrates the store from
//! Cloudflare D1 and commits every atomic change group back through
//! [`RemoteStorage`], so the server process is a stateless compute node with a
//! bounded local attachment cache.

use crate::config::{ServerConfig, StorageBackend};
use planning_core::{
    domain::{Store, REMOTE_ID_EPOCH_MS},
    persistence_journal::{CommitSink, StagedGroup},
    remote_api::RemoteApi,
    remote_config::{MODE_REMOTE, RemoteConfig},
    remote_storage::{RemoteRuntime, RemoteStorage},
    sqlite_v4::SqliteV4,
};
use serde_json::Value;
use std::{
    path::Path,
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

pub enum Persistence {
    Sqlite(SqliteV4),
    Cloudflare(CloudflarePersistence),
}

pub struct CloudflarePersistence {
    storage: RemoteStorage,
    api: RemoteApi,
    durable_rev: u64,
}

impl Persistence {
    pub fn backend_kind(&self) -> StorageBackend {
        match self {
            Self::Sqlite(_) => StorageBackend::Sqlite,
            Self::Cloudflare(_) => StorageBackend::Cloudflare,
        }
    }

    /// Commit one atomic group. Returns the local journal generation only for
    /// diagnostics; [`crate::engine::Engine`] owns the broadcast revision.
    pub fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        match self {
            Self::Sqlite(database) => database
                .commit_group(group)
                .map(|_| ())
                .map_err(|error| format!("{error:?}")),
            Self::Cloudflare(cloudflare) => cloudflare.commit(group),
        }
    }

    pub fn durable_rev(&self) -> u64 {
        match self {
            Self::Sqlite(database) => database.durable_generation().unwrap_or(0),
            Self::Cloudflare(cloudflare) => cloudflare.durable_rev,
        }
    }

    /// Read a lazily persisted run body.
    pub fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        match self {
            Self::Sqlite(database) => database.body(run_id),
            Self::Cloudflare(cloudflare) => cloudflare.body(run_id),
        }
    }
}

impl CloudflarePersistence {
    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        let storage = &mut self.storage;
        let result = run_blocking(move || {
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
        });
        if result.is_ok() {
            self.durable_rev = group.generation();
        }
        result
    }

    fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        let api = &self.api;
        match run_blocking(move || api.run_body(run_id)) {
            Ok(value) => Ok(run_body_value(&value)),
            Err(error) if error.status == Some(404) => Ok(None),
            Err(error) => Err(format!("Cannot read Cloudflare run body: {error}")),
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

/// Open the configured persistence backend and return the hydrated store.
pub fn boot(config: &ServerConfig, data_dir: &Path) -> Result<BootedStorage, String> {
    match config.storage_backend {
        StorageBackend::Sqlite => boot_sqlite(config, data_dir),
        StorageBackend::Cloudflare => boot_cloudflare(config, data_dir),
    }
}

fn boot_sqlite(config: &ServerConfig, data_dir: &Path) -> Result<BootedStorage, String> {
    let path = config.database_path();
    let (database, workspace) = if path.is_file() {
        let incarnation = SqliteV4::read_incarnation(&path)?;
        (
            SqliteV4::open(&path, data_dir, incarnation)?,
            incarnation,
        )
    } else {
        let incarnation = random_incarnation();
        (
            SqliteV4::create_seeded(&path, data_dir, incarnation, &Store::empty())?,
            incarnation,
        )
    };
    let rev = database.durable_generation()?;
    let store = database.load_store()?;
    Ok(BootedStorage {
        persistence: Persistence::Sqlite(database),
        store,
        rev,
        workspace,
    })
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
        storage_mode: MODE_REMOTE.into(),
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
        persistence: Persistence::Cloudflare(CloudflarePersistence {
            storage,
            api,
            durable_rev: rev,
        }),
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

    #[test]
    fn sqlite_backend_preserves_local_revision() {
        let dir = tempfile::tempdir().unwrap();
        let config = ServerConfig {
            data_dir: dir.path().to_path_buf(),
            ..ServerConfig::default()
        };
        let booted = boot(&config, dir.path()).unwrap();
        assert_eq!(booted.rev, 0);
        assert!(matches!(booted.persistence, Persistence::Sqlite(_)));
    }
}

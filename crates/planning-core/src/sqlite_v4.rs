//! Isolated schema-v4 SQLite backend for T14/T15.
//!
//! This module is intentionally not wired into `TaskApp` or `Storage`. It
//! implements the real transaction, migration, indexed page and lazy-body
//! contracts on disposable test databases only. Live activation, worker
//! attachment and `Store` mutation tracking remain later slices.
//!
//! Ownership: entity payloads and metadata deltas come from
//! `persistence_journal`; this module only maps them to rows.

use crate::domain::{AgentRun, Project, StagePolicy, Store, Task};
use crate::persistence_journal::{
    CommitSink, EntityChange, EntityKey, EntityPayload, MetadataDelta, StagedGroup, WorkTable,
};
#[cfg(test)]
use crate::research::ResearchKind;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA_VERSION: i64 = 5;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const SCHEMA_SQL: &str = r#"
CREATE TABLE database_identity (
    id INTEGER PRIMARY KEY CHECK(id=1),
    incarnation INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);
CREATE TABLE commits (
    generation INTEGER PRIMARY KEY,
    workspace INTEGER NOT NULL,
    base INTEGER NOT NULL,
    intent_hash TEXT NOT NULL,
    effects TEXT NOT NULL,
    committed_at INTEGER NOT NULL
);
CREATE TABLE tasks (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    project_id INTEGER NOT NULL,
    topic_id INTEGER,
    stage TEXT NOT NULL,
    archived INTEGER NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX idx_tasks_project ON tasks(project_id, stage, archived);
CREATE TABLE projects (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE TABLE policies (
    position INTEGER PRIMARY KEY,
    stage INTEGER NOT NULL UNIQUE,
    payload TEXT NOT NULL
);
CREATE TABLE runs (
    position INTEGER PRIMARY KEY,
    id INTEGER NOT NULL UNIQUE,
    task_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    research_kind TEXT,
    has_body INTEGER NOT NULL,
    body_bytes INTEGER NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX idx_runs_task ON runs(task_id, status);
CREATE TABLE run_bodies (
    run_id INTEGER PRIMARY KEY,
    body TEXT NOT NULL
);
"#;

/// One isolated schema-v4 database. All writes are explicit API calls.
pub struct SqliteV4 {
    connection: Connection,
    root: PathBuf,
    incarnation: u64,
    body_reads: Cell<u64>,
}

#[derive(Debug, PartialEq)]
pub enum CommitOutcome {
    Committed { generation: u64 },
    AlreadyDurable { generation: u64, effects: Vec<u64> },
}

#[derive(Debug, PartialEq)]
pub enum CommitError {
    WrongIncarnation { expected: u64, found: u64 },
    GenerationGap { expected: u64, found: u64 },
    BaseMismatch { expected: u64, found: u64 },
    IntentConflict { generation: u64 },
    OutOfRange { field: &'static str, value: u64 },
    Storage(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    MidGroup,
    BeforeCommit,
    AfterCommit,
    /// Test-only hard abort after applying the first change, before commit.
    CrashMidGroup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MigrationFault {
    None,
    AfterBackup,
    AfterTemp,
    AfterCheckpoint,
    CrashAfterCheckpoint,
}

impl SqliteV4 {
    /// Create a new v4 database. The caller owns the path and must use a
    /// disposable/test location until root authorizes production activation.
    pub fn create_new(path: &Path, root: &Path, incarnation: u64) -> Result<Self, String> {
        let incarnation_sql = sql_i64(incarnation, "incarnation")?;
        if path.exists() {
            return Err(format!("refusing to overwrite existing {}", path.display()));
        }
        ensure_absolute(root)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        drop(
            options
                .open(path)
                .map_err(|error| format!("cannot create {}: {error}", path.display()))?,
        );
        let connection = Connection::open(path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        configure_connection(&connection)?;
        connection
            .execute_batch(SCHEMA_SQL)
            .map_err(|error| format!("cannot create schema: {error}"))?;
        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(|error| format!("cannot set schema version: {error}"))?;
        connection
            .execute(
                "INSERT INTO database_identity(id,incarnation,created_at) VALUES(1,?1,?2)",
                params![incarnation_sql, now()],
            )
            .map_err(|error| format!("cannot write identity: {error}"))?;
        // Keep schema and identity in the main file so a read-only immutable
        // preflight can validate a WAL database without creating sidecars.
        connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|error| format!("cannot checkpoint new database: {error}"))?;
        Ok(Self {
            connection,
            root: root.to_path_buf(),
            incarnation,
            body_reads: Cell::new(0),
        })
    }

    /// Create and seed a v4 database from an in-memory store. This is a
    /// migration/test helper, not the live commit path.
    pub fn create_seeded(
        path: &Path,
        root: &Path,
        incarnation: u64,
        store: &Store,
    ) -> Result<Self, String> {
        let expected = store.storage_projection();
        let mut database = Self::create_new(path, root, incarnation)?;
        database.seed_store(&expected)?;
        if database.load_store()? != expected {
            return Err("seeded v4 database did not round-trip its store".into());
        }
        Ok(database)
    }

    pub fn open(path: &Path, root: &Path, incarnation: u64) -> Result<Self, String> {
        ensure_absolute(root)?;
        if !path.is_file() {
            return Err(format!(
                "workspace database does not exist: {}",
                path.display()
            ));
        }
        // Preflight read-only and immutable: no database is created, no WAL/shm
        // sidecar is written, and unsupported/foreign databases are rejected
        // before any journal-mode change. Version and identity are checkpointed
        // into the main file when the schema is created.
        let probe = Connection::open_with_flags(
            immutable_uri(path),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        probe
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let version: i64 = probe
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|error| format!("cannot read schema version: {error}"))?;
        if version != SCHEMA_VERSION && version != 4 {
            return Err(format!(
                "unsupported SQLite schema version {version} (expected {SCHEMA_VERSION})"
            ));
        }
        let stored: i64 = probe
            .query_row(
                "SELECT incarnation FROM database_identity WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(|error| format!("cannot read database identity: {error}"))?;
        if stored as u64 != incarnation {
            return Err(format!(
                "workspace incarnation mismatch: database {stored}, expected {incarnation}"
            ));
        }
        drop(probe);
        let mut connection = Connection::open(path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        configure_connection(&connection)?;
        if version == 4 {
            migrate_v4_schema_to_current(&mut connection, path, root)?;
        }
        Ok(Self {
            connection,
            root: root.to_path_buf(),
            incarnation,
            body_reads: Cell::new(0),
        })
    }

    pub fn read_incarnation(path: &Path) -> Result<u64, String> {
        let probe = Connection::open_with_flags(
            immutable_uri(path),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        probe
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let version: i64 = probe
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|error| format!("cannot read schema version: {error}"))?;
        if version != SCHEMA_VERSION && version != 4 {
            return Err(format!(
                "unsupported SQLite schema version {version} (expected {SCHEMA_VERSION})"
            ));
        }
        let stored: i64 = probe
            .query_row(
                "SELECT incarnation FROM database_identity WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(|error| format!("cannot read database identity: {error}"))?;
        u64::try_from(stored)
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(|| format!("invalid database incarnation {stored}"))
    }

    pub fn durable_generation(&self) -> Result<u64, String> {
        let value: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(generation),0) FROM commits",
                [],
                |row| row.get(0),
            )
            .map_err(|error| format!("cannot read durable generation: {error}"))?;
        u64::try_from(value).map_err(|_| format!("negative durable generation {value}"))
    }

    pub fn receipt(&self, generation: u64) -> Result<Option<Vec<u64>>, String> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT effects FROM commits WHERE generation=?1",
                [sql_i64(generation, "receipt generation")?],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("cannot read receipt: {error}"))?;
        match payload {
            None => Ok(None),
            Some(payload) => serde_json::from_str(&payload)
                .map(Some)
                .map_err(|error| format!("invalid stored effects: {error}")),
        }
    }

    /// Intent hash of a group, exposed for crash-recovery receipts.
    pub fn group_intent_hash(group: &StagedGroup) -> Result<String, String> {
        intent_hash(group).map_err(|error| format!("{error:?}"))
    }

    /// Whether a durable generation exists with the exact same payload intent.
    pub fn commit_matches(&self, generation: u64, hash: &str) -> Result<bool, String> {
        let stored: Option<String> = self
            .connection
            .query_row(
                "SELECT intent_hash FROM commits WHERE generation=?1",
                [sql_i64(generation, "commit generation")?],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| format!("cannot read commit {generation}: {error}"))?;
        Ok(stored.as_deref() == Some(hash))
    }

    pub fn commit_group(&mut self, group: &StagedGroup) -> Result<CommitOutcome, CommitError> {
        self.commit_inner(group, Fault::None)
    }

    #[cfg(any(test, feature = "qa"))]
    pub fn commit_group_with_fault(
        &mut self,
        group: &StagedGroup,
        fault: Fault,
    ) -> Result<CommitOutcome, CommitError> {
        self.commit_inner(group, fault)
    }

    fn commit_inner(
        &mut self,
        group: &StagedGroup,
        fault: Fault,
    ) -> Result<CommitOutcome, CommitError> {
        if group.workspace() != self.incarnation {
            return Err(CommitError::WrongIncarnation {
                expected: self.incarnation,
                found: group.workspace(),
            });
        }
        let intent_hash = intent_hash(group)?;
        let generation_sql =
            sql_i64(group.generation(), "generation").map_err(|_| CommitError::OutOfRange {
                field: "generation",
                value: group.generation(),
            })?;
        let base_sql = sql_i64(group.base(), "base").map_err(|_| CommitError::OutOfRange {
            field: "base",
            value: group.base(),
        })?;
        let incarnation_sql =
            sql_i64(self.incarnation, "incarnation").map_err(|_| CommitError::OutOfRange {
                field: "incarnation",
                value: self.incarnation,
            })?;
        // All generation/base/receipt checks are inside the write transaction so
        // two handles cannot both pass a pre-transaction check.
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| CommitError::Storage(error.to_string()))?;
        let existing: Option<(i64, String, String)> = transaction
            .query_row(
                "SELECT workspace,intent_hash,effects FROM commits WHERE generation=?1",
                [generation_sql],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|error| CommitError::Storage(error.to_string()))?;
        if let Some((workspace, stored_hash, effects)) = existing {
            if workspace as u64 != self.incarnation {
                drop(transaction);
                return Err(CommitError::WrongIncarnation {
                    expected: self.incarnation,
                    found: workspace as u64,
                });
            }
            if stored_hash != intent_hash {
                drop(transaction);
                return Err(CommitError::IntentConflict {
                    generation: group.generation(),
                });
            }
            let effects: Vec<u64> = serde_json::from_str(&effects)
                .map_err(|error| CommitError::Storage(error.to_string()))?;
            drop(transaction);
            return Ok(CommitOutcome::AlreadyDurable {
                generation: group.generation(),
                effects,
            });
        }
        let durable: i64 = transaction
            .query_row(
                "SELECT COALESCE(MAX(generation),0) FROM commits",
                [],
                |row| row.get(0),
            )
            .map_err(|error| CommitError::Storage(error.to_string()))?;
        let durable = durable as u64;
        if group.generation() != durable + 1 {
            drop(transaction);
            return Err(CommitError::GenerationGap {
                expected: durable + 1,
                found: group.generation(),
            });
        }
        if group.base() != durable {
            drop(transaction);
            return Err(CommitError::BaseMismatch {
                expected: durable,
                found: group.base(),
            });
        }
        for (index, change) in group.changes().iter().enumerate() {
            apply_change(&transaction, change, &self.root, generation_sql)
                .map_err(CommitError::Storage)?;
            if index == 0 && fault == Fault::CrashMidGroup {
                if let Ok(marker) = std::env::var("T14_CRASH_MARKER") {
                    let _ = fs::write(marker, b"mid-group-reached");
                }
                std::process::abort();
            }
            if fault == Fault::MidGroup && index == 0 {
                return Err(CommitError::Storage("injected mid-group failure".into()));
            }
        }
        for delta in group.metadata() {
            apply_metadata(&transaction, delta).map_err(CommitError::Storage)?;
        }
        transaction
            .execute(
                "INSERT INTO commits(generation,workspace,base,intent_hash,effects,committed_at) VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    generation_sql,
                    incarnation_sql,
                    base_sql,
                    intent_hash,
                    serde_json::to_string(group.effects()).map_err(|error| CommitError::Storage(error.to_string()))?,
                    now(),
                ],
            )
            .map_err(|error| CommitError::Storage(error.to_string()))?;
        if fault == Fault::BeforeCommit {
            return Err(CommitError::Storage(
                "injected before-commit failure".into(),
            ));
        }
        transaction
            .commit()
            .map_err(|error| CommitError::Storage(error.to_string()))?;
        if fault == Fault::AfterCommit {
            return Err(CommitError::Storage(
                "injected after-commit uncertainty".into(),
            ));
        }
        Ok(CommitOutcome::Committed {
            generation: group.generation(),
        })
    }

    fn seed_store(&mut self, store: &Store) -> Result<(), String> {
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| format!("cannot begin seed transaction: {error}"))?;
        for task in store.tasks() {
            apply_change(
                &transaction,
                &EntityChange::Upsert(EntityPayload::Task(task.clone())),
                &self.root,
                0,
            )?;
        }
        for project in store.projects() {
            apply_change(
                &transaction,
                &EntityChange::Upsert(EntityPayload::Project(project.clone())),
                &self.root,
                0,
            )?;
        }
        for policy in store.policies() {
            apply_change(
                &transaction,
                &EntityChange::Upsert(EntityPayload::Policy(policy.clone())),
                &self.root,
                0,
            )?;
        }
        for run in store.runs() {
            apply_change(
                &transaction,
                &EntityChange::Upsert(EntityPayload::Run(run.clone())),
                &self.root,
                0,
            )?;
        }
        seed_metadata(&transaction, store)?;
        transaction
            .commit()
            .map_err(|error| format!("cannot commit seed: {error}"))?;
        Ok(())
    }

    pub fn load_store(&self) -> Result<Store, String> {
        self.load_store_impl(true)
    }

    /// Startup hydration without report bodies. Bodies are read one at a time
    /// through `body(run_id)` when a result is displayed, so opening the first
    /// history page never deserializes every historical report.
    pub fn load_store_lazy(&self) -> Result<Store, String> {
        self.load_store_impl(false)
    }

    fn load_store_impl(&self, include_bodies: bool) -> Result<Store, String> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(|error| format!("cannot start read transaction: {error}"))?;
        let mut store = Store::begin_load();
        let mut meta = BTreeMap::new();
        {
            let mut statement = transaction
                .prepare("SELECT key,payload FROM meta")
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| error.to_string())?;
            for row in rows {
                let (key, payload) = row.map_err(|error| error.to_string())?;
                let value: Value =
                    serde_json::from_str(&payload).map_err(|error| error.to_string())?;
                meta.insert(key, value);
            }
        }
        store.set_metadata(MetadataDelta::NextId(parse_meta(&meta, "next_id")?));
        // Databases created before reservation tracking have no run_id_floor
        // key. Their reserved range starts at zero, which is the domain default.
        store.set_metadata(MetadataDelta::RunIdFloor(parse_meta_or(
            &meta,
            "run_id_floor",
            0u64,
        )?));
        store.set_metadata(MetadataDelta::OpenCodePath(parse_meta(
            &meta,
            "opencode_path",
        )?));
        store.set_metadata(MetadataDelta::DefaultModel(parse_meta(
            &meta,
            "default_model",
        )?));
        store.set_metadata(MetadataDelta::ModelProfiles(parse_meta(
            &meta,
            "model_profiles",
        )?));
        store.set_metadata(MetadataDelta::ActiveModelProfile(parse_meta(
            &meta,
            "active_model_profile",
        )?));
        store.set_metadata(MetadataDelta::MaxConcurrentRuns(parse_meta(
            &meta,
            "max_concurrent_runs",
        )?));
        store.set_metadata(MetadataDelta::ResearchConfig(parse_meta(
            &meta,
            "research_config",
        )?));
        store.set_metadata(MetadataDelta::Appearance(parse_meta(&meta, "appearance")?));
        store.set_metadata(MetadataDelta::LiquidGlass(parse_meta_or(
            &meta,
            "liquid_glass",
            false,
        )?));
        store.set_metadata(MetadataDelta::InterfaceLanguage(parse_meta_or(
            &meta,
            "interface_language",
            crate::i18n::InterfaceLanguage::English,
        )?));
        store.set_metadata(MetadataDelta::LastActiveProject(parse_meta(
            &meta,
            "last_active_project",
        )?));
        store.set_metadata(MetadataDelta::PublishingConfig(parse_meta(
            &meta,
            "report_publishing",
        )?));
        store.set_metadata(MetadataDelta::RecoverySnapshot(parse_meta_or(
            &meta,
            "recovery_snapshot",
            String::new(),
        )?));
        store.set_metadata(MetadataDelta::Publications(parse_meta(
            &meta,
            "publications",
        )?));
        store.set_metadata(MetadataDelta::NotificationConfig(parse_meta_or(
            &meta,
            "notification_config",
            crate::notification::NotificationConfig::default(),
        )?));
        store.set_metadata(MetadataDelta::NotificationJobs(parse_meta_or(
            &meta,
            "notification_jobs",
            Vec::new(),
        )?));
        store.set_metadata(MetadataDelta::Topics(parse_meta(&meta, "topics")?));
        // Planning links are validated after runs load. Only rows with a
        // marker or a valid immutable owner are projected; unmarked legacy
        // request mappings stay exactly as stored.
        let mut planning_markers = std::collections::BTreeMap::new();
        for (key, value) in &meta {
            let Some(rest) = key.strip_prefix("request_plan:") else {
                continue;
            };
            let Some((id, revision)) = rest.split_once(':') else {
                continue;
            };
            let (Ok(id), Ok(revision), Ok(run_id)) = (
                id.parse::<u64>(),
                revision.parse::<u32>(),
                serde_json::from_value::<u64>(value.clone()),
            ) else {
                continue;
            };
            planning_markers.insert((id, revision), run_id);
        }
        store.set_metadata(MetadataDelta::ResearchRequests(parse_meta(
            &meta,
            "research_requests",
        )?));

        store.tasks(load_rows(
            &transaction,
            "tasks",
            &self.root,
            WorkTable::Tasks,
        )?)?;
        store.projects(load_rows(
            &transaction,
            "projects",
            &self.root,
            WorkTable::Projects,
        )?)?;
        let (runs, lazy_bodies) = load_runs(&transaction, &self.root, include_bodies)?;
        store.policies(load_policies(&transaction)?)?;
        store.runs(runs)?;
        let mut store = store.finish();
        store.resolve_loaded_planning_links(&planning_markers);
        for run_id in lazy_bodies {
            store.mark_lazy_body(run_id);
        }
        transaction
            .commit()
            .map_err(|error| format!("cannot finish read transaction: {error}"))?;
        Ok(store)
    }

    /// Fetch one report body on demand. This is the only API that reads
    /// `run_bodies`; page queries never join it.
    pub fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        self.body_reads.set(self.body_reads.get() + 1);
        self.connection
            .query_row(
                "SELECT body FROM run_bodies WHERE run_id=?1",
                [sql_i64(run_id, "run id")?],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())
    }

    /// Cheap startup validation: structure and page consistency without loading
    /// every historical row/body. Use `load_store` only at the single normal
    /// startup hydration point.
    pub fn verify_integrity(&self) -> Result<(), String> {
        let result: String = self
            .connection
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_err(|error| format!("cannot verify database integrity: {error}"))?;
        if result != "ok" {
            return Err(format!("workspace integrity check failed: {result}"));
        }
        let tables: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('tasks','projects','runs','meta')",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        if tables != 4 {
            return Err("workspace schema is incomplete".into());
        }
        Ok(())
    }

    pub fn checkpoint(&self) -> Result<(), String> {
        self.connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|_| ())
            .map_err(|error| format!("cannot checkpoint WAL: {error}"))
    }
}

/// Build a clean in-memory-shaped store from a `/v1/bootstrap` snapshot.
///
/// The snapshot is first materialized into a disposable SQLite file so hydration
/// reuses the exact row decoders, path codecs and validation used by the local
/// backend. The file is not the source of truth and is removed before returning.
fn resolve_bootstrap_path(text: &mut String, root: &Path) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let original = Path::new(text.as_str());
    if !original.is_absolute() {
        if !root.is_absolute() {
            return Err("Workspace storage root must be absolute".into());
        }
        if text.contains('\\')
            || original.components().any(|c| {
                !matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            })
        {
            return Err("Invalid relative workspace path".into());
        }
        let resolved = if text == "." {
            root.to_path_buf()
        } else {
            root.join(original)
        };
        *text = resolved.to_string_lossy().into_owned();
    }
    Ok(())
}

/// Decode a typed [`crate::remote_api::BootstrapWire`] payload directly into an
/// in-memory `Store` without creating a `serde_json::Value` DOM tree or SQLite DB.
pub fn store_from_bootstrap_wire(
    wire: &crate::remote_api::BootstrapWire,
    root: &Path,
) -> Result<(Store, BTreeMap<String, Value>), String> {
    let mut loader = Store::begin_load();
    let mut meta: BTreeMap<String, Value> = BTreeMap::new();
    for row in &wire.meta {
        if row.key.is_empty() {
            return Err("remote meta row is missing key".into());
        }
        let value: Value = serde_json::from_str(&row.payload)
            .map_err(|error| format!("invalid remote meta {}: {error}", row.key))?;
        meta.insert(row.key.clone(), value);
    }

    fn sorted_wire_rows<'a>(
        rows: &'a [crate::remote_api::BootstrapWireRow],
    ) -> Vec<&'a crate::remote_api::BootstrapWireRow> {
        let mut refs: Vec<&crate::remote_api::BootstrapWireRow> = rows.iter().collect();
        refs.sort_by_key(|row| row.position);
        refs
    }

    let mut topics = Vec::with_capacity(wire.topics.len());
    for row in sorted_wire_rows(&wire.topics) {
        topics.push(
            serde_json::from_str::<crate::domain::Topic>(&row.payload)
                .map_err(|e| e.to_string())?,
        );
    }
    let mut requests = Vec::with_capacity(wire.research_requests.len());
    for row in sorted_wire_rows(&wire.research_requests) {
        requests.push(
            serde_json::from_str::<crate::request_planning::ResearchRequest>(&row.payload)
                .map_err(|e| e.to_string())?,
        );
    }
    let mut publications = Vec::with_capacity(wire.publications.len());
    for row in sorted_wire_rows(&wire.publications) {
        publications.push(
            serde_json::from_str::<crate::report_publish::Publication>(&row.payload)
                .map_err(|e| e.to_string())?,
        );
    }

    let defaults = Store::empty();
    loader.set_metadata(MetadataDelta::NextId(parse_meta_or(
        &meta,
        "next_id",
        defaults.next_id(),
    )?));
    loader.set_metadata(MetadataDelta::RunIdFloor(parse_meta_or(
        &meta,
        "run_id_floor",
        0u64,
    )?));
    loader.set_metadata(MetadataDelta::OpenCodePath(parse_meta_or(
        &meta,
        "opencode_path",
        defaults.opencode_path().to_owned(),
    )?));
    loader.set_metadata(MetadataDelta::DefaultModel(parse_meta_or(
        &meta,
        "default_model",
        defaults.default_model().to_owned(),
    )?));
    loader.set_metadata(MetadataDelta::ModelProfiles(parse_meta_or(
        &meta,
        "model_profiles",
        defaults.model_profiles().to_vec(),
    )?));
    loader.set_metadata(MetadataDelta::ActiveModelProfile(parse_meta_or(
        &meta,
        "active_model_profile",
        defaults.active_model_profile().clone(),
    )?));
    loader.set_metadata(MetadataDelta::MaxConcurrentRuns(parse_meta_or(
        &meta,
        "max_concurrent_runs",
        defaults.max_concurrent_runs(),
    )?));
    loader.set_metadata(MetadataDelta::ResearchConfig(parse_meta_or(
        &meta,
        "research_config",
        defaults.research_config().clone(),
    )?));
    loader.set_metadata(MetadataDelta::Appearance(parse_meta_or(
        &meta,
        "appearance",
        defaults.appearance().clone(),
    )?));
    loader.set_metadata(MetadataDelta::LiquidGlass(parse_meta_or(
        &meta,
        "liquid_glass",
        defaults.liquid_glass(),
    )?));
    loader.set_metadata(MetadataDelta::InterfaceLanguage(parse_meta_or(
        &meta,
        "interface_language",
        crate::i18n::InterfaceLanguage::English,
    )?));
    loader.set_metadata(MetadataDelta::LastActiveProject(parse_meta_or(
        &meta,
        "last_active_project",
        defaults.last_active_project(),
    )?));
    loader.set_metadata(MetadataDelta::PublishingConfig(parse_meta_or(
        &meta,
        "report_publishing",
        defaults.report_publishing().clone(),
    )?));
    loader.set_metadata(MetadataDelta::RecoverySnapshot(parse_meta_or(
        &meta,
        "recovery_snapshot",
        String::new(),
    )?));
    loader.set_metadata(MetadataDelta::Publications(
        if !wire.publications.is_empty() {
            publications
        } else {
            parse_meta_or(&meta, "publications", defaults.publications().to_vec())?
        },
    ));
    loader.set_metadata(MetadataDelta::NotificationConfig(parse_meta_or(
        &meta,
        "notification_config",
        crate::notification::NotificationConfig::default(),
    )?));
    loader.set_metadata(MetadataDelta::NotificationJobs(parse_meta_or(
        &meta,
        "notification_jobs",
        Vec::new(),
    )?));
    loader.set_metadata(MetadataDelta::Topics(if !wire.topics.is_empty() {
        topics
    } else {
        parse_meta_or(&meta, "topics", defaults.topics().to_vec())?
    }));
    let mut planning_markers = BTreeMap::new();
    for (key, value) in &meta {
        let Some(rest) = key.strip_prefix("request_plan:") else {
            continue;
        };
        let Some((id, revision)) = rest.split_once(':') else {
            continue;
        };
        let (Ok(id), Ok(revision), Ok(run_id)) = (
            id.parse::<u64>(),
            revision.parse::<u32>(),
            serde_json::from_value::<u64>(value.clone()),
        ) else {
            continue;
        };
        planning_markers.insert((id, revision), run_id);
    }
    loader.set_metadata(MetadataDelta::ResearchRequests(
        if !wire.research_requests.is_empty() {
            requests
        } else {
            parse_meta_or(
                &meta,
                "research_requests",
                defaults.research_requests().to_vec(),
            )?
        },
    ));

    let mut tasks = Vec::with_capacity(wire.tasks.len());
    for row in sorted_wire_rows(&wire.tasks) {
        if let Ok(task) = serde_json::from_str::<Task>(&row.payload) {
            tasks.push(task);
        } else {
            let mut value: Value = serde_json::from_str(&row.payload).map_err(|e| e.to_string())?;
            crate::domain::normalize_legacy_stage_value(&mut value);
            tasks.push(serde_json::from_value(value).map_err(|e| e.to_string())?);
        }
    }
    loader.tasks(tasks)?;

    let mut projects = Vec::with_capacity(wire.projects.len());
    for row in sorted_wire_rows(&wire.projects) {
        let mut project =
            serde_json::from_str::<Project>(&row.payload).map_err(|e| e.to_string())?;
        resolve_bootstrap_path(&mut project.directory, root)?;
        projects.push(project);
    }
    loader.projects(projects)?;

    let mut policies = Vec::with_capacity(wire.policies.len());
    for row in sorted_wire_rows(&wire.policies) {
        if let Ok(policy) = serde_json::from_str::<StagePolicy>(&row.payload) {
            policies.push(policy);
        } else {
            let mut value: Value = serde_json::from_str(&row.payload).map_err(|e| e.to_string())?;
            crate::domain::normalize_legacy_stage_value(&mut value);
            policies.push(serde_json::from_value(value).map_err(|e| e.to_string())?);
        }
    }
    loader.policies(policies)?;

    let mut runs = Vec::with_capacity(wire.runs.len());
    let mut lazy_bodies = Vec::new();
    for row in sorted_wire_rows(&wire.runs) {
        let mut run: AgentRun = serde_json::from_str(&row.payload).map_err(|e| e.to_string())?;
        run.output.clear();
        resolve_bootstrap_path(&mut run.directory, root)?;
        if let Some(source) = run.workspace_source.as_mut() {
            resolve_bootstrap_path(source, root)?;
        }
        if (run.project_plan.is_some() || run.research_kind.is_some())
            && !run.input_signature.is_empty()
        {
            run.input_signature = crate::sqlite_storage::decode_run_signature_path(
                &run.input_signature,
                root,
                run.project_plan.is_some(),
            )?;
        }
        let has_body = row
            .has_body
            .as_ref()
            .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
            .unwrap_or(false);
        if has_body {
            lazy_bodies.push(run.id);
        }
        runs.push(run);
    }
    loader.runs(runs)?;
    let mut store = loader.finish();
    store.resolve_loaded_planning_links(&planning_markers);
    for run_id in lazy_bodies {
        store.mark_lazy_body(run_id);
    }
    Ok((store, meta))
}

/// Decode a `/v1/bootstrap` JSON payload directly into an in-memory `Store`
/// without creating a temporary SQLite database on disk.
pub fn store_from_bootstrap_json(bootstrap: &Value) -> Result<Store, String> {
    let mut loader = Store::begin_load();
    let mut meta: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(rows) = bootstrap.get("meta").and_then(Value::as_array) {
        for row in rows {
            let key = row
                .get("key")
                .and_then(Value::as_str)
                .ok_or("remote meta row is missing key")?;
            let payload = row
                .get("payload")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("remote meta row {key} is missing payload"))?;
            let value: Value = serde_json::from_str(payload)
                .map_err(|error| format!("invalid remote meta {key}: {error}"))?;
            meta.insert(key.to_owned(), value);
        }
    }
    for key in ["topics", "research_requests", "publications"] {
        if bootstrap.get(key).is_some() {
            let values = remote_collection_values(bootstrap, key)?;
            meta.insert(key.to_owned(), Value::Array(values));
        }
    }

    let defaults = Store::empty();
    loader.set_metadata(MetadataDelta::NextId(parse_meta_or(
        &meta,
        "next_id",
        defaults.next_id(),
    )?));
    loader.set_metadata(MetadataDelta::RunIdFloor(parse_meta_or(
        &meta,
        "run_id_floor",
        0u64,
    )?));
    loader.set_metadata(MetadataDelta::OpenCodePath(parse_meta_or(
        &meta,
        "opencode_path",
        defaults.opencode_path().to_owned(),
    )?));
    loader.set_metadata(MetadataDelta::DefaultModel(parse_meta_or(
        &meta,
        "default_model",
        defaults.default_model().to_owned(),
    )?));
    loader.set_metadata(MetadataDelta::ModelProfiles(parse_meta_or(
        &meta,
        "model_profiles",
        defaults.model_profiles().to_vec(),
    )?));
    loader.set_metadata(MetadataDelta::ActiveModelProfile(parse_meta_or(
        &meta,
        "active_model_profile",
        defaults.active_model_profile().clone(),
    )?));
    loader.set_metadata(MetadataDelta::MaxConcurrentRuns(parse_meta_or(
        &meta,
        "max_concurrent_runs",
        defaults.max_concurrent_runs(),
    )?));
    loader.set_metadata(MetadataDelta::ResearchConfig(parse_meta_or(
        &meta,
        "research_config",
        defaults.research_config().clone(),
    )?));
    loader.set_metadata(MetadataDelta::Appearance(parse_meta_or(
        &meta,
        "appearance",
        defaults.appearance().clone(),
    )?));
    loader.set_metadata(MetadataDelta::LiquidGlass(parse_meta_or(
        &meta,
        "liquid_glass",
        defaults.liquid_glass(),
    )?));
    loader.set_metadata(MetadataDelta::InterfaceLanguage(parse_meta_or(
        &meta,
        "interface_language",
        crate::i18n::InterfaceLanguage::English,
    )?));
    loader.set_metadata(MetadataDelta::LastActiveProject(parse_meta_or(
        &meta,
        "last_active_project",
        defaults.last_active_project(),
    )?));
    loader.set_metadata(MetadataDelta::PublishingConfig(parse_meta_or(
        &meta,
        "report_publishing",
        defaults.report_publishing().clone(),
    )?));
    loader.set_metadata(MetadataDelta::RecoverySnapshot(parse_meta_or(
        &meta,
        "recovery_snapshot",
        String::new(),
    )?));
    loader.set_metadata(MetadataDelta::Publications(parse_meta_or(
        &meta,
        "publications",
        defaults.publications().to_vec(),
    )?));
    loader.set_metadata(MetadataDelta::NotificationConfig(parse_meta_or(
        &meta,
        "notification_config",
        crate::notification::NotificationConfig::default(),
    )?));
    loader.set_metadata(MetadataDelta::NotificationJobs(parse_meta_or(
        &meta,
        "notification_jobs",
        Vec::new(),
    )?));
    loader.set_metadata(MetadataDelta::Topics(parse_meta_or(
        &meta,
        "topics",
        defaults.topics().to_vec(),
    )?));
    let mut planning_markers = BTreeMap::new();
    for (key, value) in &meta {
        let Some(rest) = key.strip_prefix("request_plan:") else {
            continue;
        };
        let Some((id, revision)) = rest.split_once(':') else {
            continue;
        };
        let (Ok(id), Ok(revision), Ok(run_id)) = (
            id.parse::<u64>(),
            revision.parse::<u32>(),
            serde_json::from_value::<u64>(value.clone()),
        ) else {
            continue;
        };
        planning_markers.insert((id, revision), run_id);
    }
    loader.set_metadata(MetadataDelta::ResearchRequests(parse_meta_or(
        &meta,
        "research_requests",
        defaults.research_requests().to_vec(),
    )?));

    fn sorted_payloads<'a>(bootstrap: &'a Value, table: &str) -> Result<Vec<&'a Value>, String> {
        let Some(rows) = bootstrap.get(table).and_then(Value::as_array) else {
            return Ok(Vec::new());
        };
        let mut refs: Vec<&Value> = rows.iter().collect();
        refs.sort_by_key(|row| row.get("position").and_then(Value::as_u64).unwrap_or(0));
        Ok(refs)
    }

    let mut tasks = Vec::new();
    for row in sorted_payloads(bootstrap, "tasks")? {
        let payload = row
            .get("payload")
            .and_then(Value::as_str)
            .ok_or("remote tasks row is missing payload")?;
        if let Ok(task) = serde_json::from_str::<Task>(payload) {
            tasks.push(task);
        } else {
            let mut value: Value = serde_json::from_str(payload).map_err(|e| e.to_string())?;
            crate::domain::normalize_legacy_stage_value(&mut value);
            tasks.push(serde_json::from_value(value).map_err(|e| e.to_string())?);
        }
    }
    loader.tasks(tasks)?;

    let mut projects = Vec::new();
    for row in sorted_payloads(bootstrap, "projects")? {
        let payload = row
            .get("payload")
            .and_then(Value::as_str)
            .ok_or("remote projects row is missing payload")?;
        projects.push(serde_json::from_str::<Project>(payload).map_err(|e| e.to_string())?);
    }
    loader.projects(projects)?;

    let mut policies = Vec::new();
    for row in sorted_payloads(bootstrap, "policies")? {
        let payload = row
            .get("payload")
            .and_then(Value::as_str)
            .ok_or("remote policies row is missing payload")?;
        if let Ok(policy) = serde_json::from_str::<StagePolicy>(payload) {
            policies.push(policy);
        } else {
            let mut value: Value = serde_json::from_str(payload).map_err(|e| e.to_string())?;
            crate::domain::normalize_legacy_stage_value(&mut value);
            policies.push(serde_json::from_value(value).map_err(|e| e.to_string())?);
        }
    }
    loader.policies(policies)?;

    let mut runs = Vec::new();
    let mut lazy_bodies = Vec::new();
    for row in sorted_payloads(bootstrap, "runs")? {
        let payload = row
            .get("payload")
            .and_then(Value::as_str)
            .ok_or("remote runs row is missing payload")?;
        let mut run: AgentRun = serde_json::from_str(payload).map_err(|e| e.to_string())?;
        run.output.clear();
        let has_body = row
            .get("has_body")
            .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
            .unwrap_or(false);
        if has_body {
            lazy_bodies.push(run.id);
        }
        runs.push(run);
    }
    loader.runs(runs)?;
    let mut store = loader.finish();
    store.resolve_loaded_planning_links(&planning_markers);
    for run_id in lazy_bodies {
        store.mark_lazy_body(run_id);
    }
    Ok(store)
}

/// Legacy removed entities no longer belong to the domain model. Bootstrap
/// and warm-snapshot payloads from an older release may still mention removed
/// project containers, rows or columns; strip them before hydration so they
/// never reach the live store.
pub fn sanitize_removed_entities(payload: &mut Value) {
    if payload.get("store").is_some() {
        if let Some(store) = payload.get_mut("store") {
            sanitize_removed_tables(store);
        }
        return;
    }
    sanitize_removed_tables(payload);
    if let Some(rows) = payload.get_mut("meta").and_then(Value::as_array_mut) {
        rows.retain(|row| {
            !row.get("key")
                .and_then(Value::as_str)
                .is_some_and(is_removed_meta_key)
        });
    }
}

fn is_removed_meta_key(key: &str) -> bool {
    matches!(
        key,
        "automations"
            | "automation_occurrences"
            | "occurrence_snapshots"
            | "automation_schema_version"
            | "max_concurrent_automations"
    )
}

fn sanitize_removed_tables(root: &mut Value) {
    let Some(object) = root.as_object_mut() else {
        return;
    };
    for table in [
        "automations",
        "automation_occurrences",
        "occurrence_snapshots",
    ] {
        object.remove(table);
    }

    let removed_projects = matching_ids(object.get("projects"), |entry| {
        entry_string(entry, "kind").is_some_and(|kind| {
            kind.eq_ignore_ascii_case("automation") || kind.eq_ignore_ascii_case("automations")
        })
    });
    retain_rows(object, "projects", |entry| {
        entry_id(entry).is_none_or(|id| !removed_projects.contains(&id))
    });

    let removed_topics = matching_ids(object.get("topics"), |entry| {
        entry_field(entry, "automation_id").is_some()
            || entry_u64(entry, "project_id").is_some_and(|id| removed_projects.contains(&id))
    });
    retain_rows(object, "topics", |entry| {
        entry_id(entry).is_none_or(|id| !removed_topics.contains(&id))
    });
    strip_rows(object, "topics", &["automation_id"]);

    let removed_tasks = matching_ids(object.get("tasks"), |entry| {
        entry_field(entry, "automation_id").is_some()
            || entry_u64(entry, "project_id").is_some_and(|id| removed_projects.contains(&id))
    });
    retain_rows(object, "tasks", |entry| {
        entry_id(entry).is_none_or(|id| !removed_tasks.contains(&id))
    });
    strip_rows(object, "tasks", &["automation_id"]);

    retain_rows(object, "runs", |entry| {
        !(entry_field(entry, "occurrence_id").is_some()
            || entry_field(entry, "automation_occurrence_id").is_some()
            || entry_u64(entry, "task_id").is_some_and(|id| removed_tasks.contains(&id))
            || entry_u64(entry, "project_plan").is_some_and(|id| removed_projects.contains(&id)))
    });
    strip_rows(
        object,
        "runs",
        &["occurrence_id", "automation_occurrence_id"],
    );

    retain_rows(object, "research_requests", |entry| {
        !(entry_field(entry, "automation_id").is_some()
            || entry_u64(entry, "project_id").is_some_and(|id| removed_projects.contains(&id))
            || entry_u64(entry, "topic_id").is_some_and(|id| removed_topics.contains(&id)))
    });
    strip_rows(object, "research_requests", &["automation_id"]);

    for table in ["publications", "notification_jobs"] {
        retain_rows(object, table, |entry| {
            !(entry_field(entry, "occurrence").is_some()
                || entry_u64(entry, "topic").is_some_and(|id| removed_topics.contains(&id)))
        });
        strip_rows(object, table, &["occurrence"]);
    }
}

fn matching_ids(
    rows: Option<&Value>,
    predicate: impl Fn(&Value) -> bool,
) -> std::collections::BTreeSet<u64> {
    rows.and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter(|entry| predicate(entry))
                .filter_map(entry_id)
                .collect()
        })
        .unwrap_or_default()
}

fn retain_rows(
    object: &mut serde_json::Map<String, Value>,
    table: &str,
    predicate: impl Fn(&Value) -> bool,
) {
    if let Some(rows) = object.get_mut(table).and_then(Value::as_array_mut) {
        rows.retain(|entry| predicate(entry));
    }
}

fn strip_rows(object: &mut serde_json::Map<String, Value>, table: &str, fields: &[&str]) {
    if let Some(rows) = object.get_mut(table).and_then(Value::as_array_mut) {
        for entry in rows {
            strip_entry_fields(entry, fields);
        }
    }
}

/// Read a row-level field, falling back to the JSON payload used by the
/// bootstrap projection. Missing and null values both return `None`.
fn entry_field(entry: &Value, field: &str) -> Option<Value> {
    if let Some(value) = entry.get(field) {
        if !value.is_null() {
            return Some(value.clone());
        }
    }
    let payload: Value = serde_json::from_str(entry.get("payload")?.as_str()?).ok()?;
    let value = payload.get(field)?;
    (!value.is_null()).then(|| value.clone())
}

fn entry_id(entry: &Value) -> Option<u64> {
    entry_field(entry, "id")?.as_u64()
}

fn entry_u64(entry: &Value, field: &str) -> Option<u64> {
    entry_field(entry, field)?.as_u64()
}

fn entry_string(entry: &Value, field: &str) -> Option<String> {
    entry_field(entry, field)?.as_str().map(str::to_owned)
}

fn strip_entry_fields(entry: &mut Value, fields: &[&str]) {
    let Some(object) = entry.as_object_mut() else {
        return;
    };
    for field in fields {
        object.remove(*field);
    }
    let Some(payload) = object.get("payload").and_then(Value::as_str) else {
        return;
    };
    let Ok(mut payload_value) = serde_json::from_str::<Value>(payload) else {
        return;
    };
    if let Some(payload_object) = payload_value.as_object_mut() {
        for field in fields {
            payload_object.remove(*field);
        }
        object.insert("payload".into(), Value::String(payload_value.to_string()));
    }
}

pub fn store_from_remote_bootstrap(
    root: &Path,
    temporary: &Path,
    bootstrap: &Value,
) -> Result<Store, String> {
    remove_sqlite_files(temporary);
    let database = SqliteV4::create_new(temporary, root, 1)?;
    let insert = |table: &str, columns: &[&str], rows: Option<&Value>| -> Result<(), String> {
        let Some(rows) = rows.and_then(Value::as_array) else {
            return Ok(());
        };
        let placeholders = (1..=columns.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "INSERT OR REPLACE INTO {table} ({}) VALUES ({placeholders})",
            columns.join(",")
        );
        for row in rows {
            let object = row
                .as_object()
                .ok_or_else(|| format!("remote {table} row is not an object"))?;
            let values = columns
                .iter()
                .map(|column| json_sql_value(object.get(*column).unwrap_or(&Value::Null)))
                .collect::<Vec<_>>();
            database
                .connection
                .execute(&sql, rusqlite::params_from_iter(values.iter()))
                .map_err(|error| format!("cannot hydrate remote {table} row: {error}"))?;
        }
        Ok(())
    };

    seed_metadata(&database.connection, &Store::empty())?;
    insert("meta", &["key", "payload"], bootstrap.get("meta"))?;
    // The local v4 representation keeps topics, requests and publications in
    // meta collections, while the remote schema stores them as tables. Fold
    // table rows back into meta before loading so a remote snapshot hydrates
    // the same Store shape as a local database.
    let mut collection_meta = Vec::new();
    for key in ["topics", "research_requests"] {
        if bootstrap.get(key).is_some() {
            let values = remote_collection_values(bootstrap, key)?;
            collection_meta.push(json!({
                "key": key,
                "payload": Value::Array(values).to_string(),
            }));
        }
    }
    // Publications are table-backed on the remote side; the meta copy is only
    // a migration-era artifact. Always prefer the table when it is present.
    if bootstrap.get("publications").is_some() {
        let values = remote_collection_values(bootstrap, "publications")?;
        collection_meta.push(json!({
            "key": "publications",
            "payload": Value::Array(values).to_string(),
        }));
    }
    if !collection_meta.is_empty() {
        insert(
            "meta",
            &["key", "payload"],
            Some(&Value::Array(collection_meta)),
        )?;
    }
    insert(
        "projects",
        &["position", "id", "kind", "payload"],
        bootstrap.get("projects"),
    )?;
    insert(
        "tasks",
        &[
            "position",
            "id",
            "project_id",
            "topic_id",
            "stage",
            "archived",
            "payload",
        ],
        bootstrap.get("tasks"),
    )?;
    insert(
        "policies",
        &["position", "stage", "payload"],
        bootstrap.get("policies"),
    )?;
    insert(
        "runs",
        &[
            "position",
            "id",
            "task_id",
            "status",
            "research_kind",
            "has_body",
            "body_bytes",
            "payload",
        ],
        bootstrap.get("runs"),
    )?;

    let store = database.load_store_lazy()?;
    drop(database);
    remove_sqlite_files(temporary);
    Ok(store)
}

fn remote_collection_values(bootstrap: &Value, table: &str) -> Result<Vec<Value>, String> {
    let Some(rows) = bootstrap.get(table).and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut rows = rows.iter().collect::<Vec<_>>();
    rows.sort_by_key(|row| row.get("position").and_then(Value::as_u64).unwrap_or(0));
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let payload = row
            .get("payload")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("remote {table} row is missing payload"))?;
        let value = serde_json::from_str(payload)
            .map_err(|error| format!("remote {table} payload is invalid: {error}"))?;
        values.push(value);
    }
    Ok(values)
}

fn remove_sqlite_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(sidecar));
    }
}

fn json_sql_value(value: &Value) -> rusqlite::types::Value {
    match value {
        Value::Null => rusqlite::types::Value::Null,
        Value::Bool(value) => rusqlite::types::Value::Integer(i64::from(*value)),
        Value::Number(value) => value
            .as_i64()
            .map(rusqlite::types::Value::Integer)
            .or_else(|| value.as_f64().map(rusqlite::types::Value::Real))
            .unwrap_or(rusqlite::types::Value::Null),
        Value::String(value) => rusqlite::types::Value::Text(value.clone()),
        Value::Array(_) | Value::Object(_) => rusqlite::types::Value::Text(value.to_string()),
    }
}

impl CommitSink for SqliteV4 {
    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        match self.commit_group(group) {
            Ok(_) => Ok(()),
            Err(error) => Err(format!("{error:?}")),
        }
    }
}

fn configure_connection(connection: &Connection) -> Result<(), String> {
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|error| format!("cannot enable WAL: {error}"))?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|error| format!("cannot set synchronous=FULL: {error}"))?;
    Ok(())
}

fn ensure_absolute(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "workspace root must be absolute, got {}",
            path.display()
        ));
    }
    Ok(())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Entity and metadata row application
// ---------------------------------------------------------------------------

fn apply_change(
    transaction: &rusqlite::Transaction<'_>,
    change: &EntityChange,
    root: &Path,
    activity_seq: i64,
) -> Result<(), String> {
    match change {
        EntityChange::Delete(key) => delete_entity(transaction, key),
        EntityChange::Upsert(payload) => upsert_payload(transaction, payload, root, activity_seq),
        EntityChange::PlanRequestMapping {
            request_id,
            revision,
            run_id,
        } => {
            // A dedicated meta row survives whole `research_requests` rewrites.
            // Never regress a newer attempt replayed after an older admission.
            let key = format!("request_plan:{request_id}:{revision}");
            let existing: Option<String> = transaction
                .query_row("SELECT payload FROM meta WHERE key=?1", [&key], |row| {
                    row.get(0)
                })
                .optional()
                .map_err(|error| format!("cannot read planning request link: {error}"))?;
            if let Some(payload) = existing
                && let Ok(current) = serde_json::from_str::<u64>(&payload)
                && current > *run_id
            {
                return Ok(());
            }
            let value = serde_json::to_value(run_id).map_err(|error| error.to_string())?;
            transaction
                .execute(
                    "INSERT INTO meta(key,payload) VALUES(?1,?2) \
                     ON CONFLICT(key) DO UPDATE SET payload=excluded.payload",
                    params![key, value.to_string()],
                )
                .map_err(|error| format!("cannot write planning request link: {error}"))?;
            Ok(())
        }
        EntityChange::EnsureResearchRequest(request) => {
            // Insert the full immutable revision when absent, or replace an
            // existing older revision with the accepted newer one. A newer
            // durable revision is never discarded by this dispatch snapshot.
            let mut values = read_meta_collection(transaction, "research_requests")?;
            let existing = values
                .iter()
                .position(|value| value.get("id").and_then(Value::as_u64) == Some(request.id));
            match existing {
                None => {
                    values.push(serde_json::to_value(request).map_err(|error| error.to_string())?);
                    write_meta_collection(transaction, "research_requests", &values)?;
                }
                Some(index) => {
                    let current_revision = values[index]
                        .get("revision")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if current_revision < u64::from(request.revision) {
                        values[index] =
                            serde_json::to_value(request).map_err(|error| error.to_string())?;
                        write_meta_collection(transaction, "research_requests", &values)?;
                    }
                }
            }
            Ok(())
        }
    }
}

fn upsert_payload(
    transaction: &rusqlite::Transaction<'_>,
    payload: &EntityPayload,
    root: &Path,
    _activity_seq: i64,
) -> Result<(), String> {
    match payload {
        EntityPayload::Task(task) => upsert_task(transaction, task),
        EntityPayload::Project(project) => upsert_project(transaction, project, root),
        EntityPayload::Topic(topic) => upsert_meta_entity(transaction, "topics", topic.id, topic),
        EntityPayload::ResearchRequest(request) => {
            upsert_meta_entity(transaction, "research_requests", request.id, request)
        }
        EntityPayload::Policy(policy) => upsert_policy(transaction, policy),
        EntityPayload::Run(run) => upsert_run(transaction, run, root),
    }
}

fn upsert_task(transaction: &rusqlite::Transaction<'_>, task: &Task) -> Result<(), String> {
    let value = serde_json::to_value(task).map_err(|error| error.to_string())?;
    let id = sql_i64(task.id, "task id")?;
    let position = position_for(transaction, "tasks", "id", id)?;
    transaction
        .execute(
            "INSERT INTO tasks(position,id,project_id,topic_id,stage,archived,payload) \
             VALUES(?1,?2,?3,?4,?5,?6,?7) \
             ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id,topic_id=excluded.topic_id,stage=excluded.stage,archived=excluded.archived,payload=excluded.payload",
            params![
                position,
                id,
                sql_i64(task.project_id, "task project id")?,
                sql_opt_i64(task.topic_id, "task topic id")?,
                task.stage.key(),
                task.archived as i64,
                value.to_string(),
            ],
        )
        .map_err(|error| format!("cannot write task {}: {error}", task.id))?;
    Ok(())
}

fn upsert_project(
    transaction: &rusqlite::Transaction<'_>,
    project: &Project,
    root: &Path,
) -> Result<(), String> {
    let mut value = serde_json::to_value(project).map_err(|error| error.to_string())?;
    transform_entity_paths(&mut value, WorkTable::Projects, root, true)?;
    let id = sql_i64(project.id, "project id")?;
    let position = position_for(transaction, "projects", "id", id)?;
    let kind = "user";
    transaction
        .execute(
            "INSERT INTO projects(position,id,kind,payload) VALUES(?1,?2,?3,?4) \
             ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,payload=excluded.payload",
            params![position, id, kind, value.to_string()],
        )
        .map_err(|error| format!("cannot write project {}: {error}", project.id))?;
    Ok(())
}

fn upsert_policy(
    transaction: &rusqlite::Transaction<'_>,
    policy: &StagePolicy,
) -> Result<(), String> {
    let value = serde_json::to_value(policy).map_err(|error| error.to_string())?;
    let stage = policy.stage as i64;
    let position = position_for(transaction, "policies", "stage", stage)?;
    transaction
        .execute(
            "INSERT INTO policies(position,stage,payload) VALUES(?1,?2,?3) \
             ON CONFLICT(stage) DO UPDATE SET payload=excluded.payload",
            params![position, stage, value.to_string()],
        )
        .map_err(|error| format!("cannot write policy {stage}: {error}"))?;
    Ok(())
}

fn upsert_run(
    transaction: &rusqlite::Transaction<'_>,
    run: &AgentRun,
    root: &Path,
) -> Result<(), String> {
    let mut value = run.storage_value()?;
    let output = value
        .as_object_mut()
        .and_then(|object| object.remove("output"))
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    transform_entity_paths(&mut value, WorkTable::Runs, root, true)?;
    let id = sql_i64(run.id, "run id")?;
    let position = position_for(transaction, "runs", "id", id)?;
    let kind = run.research_kind.map(|kind| kind.label());
    transaction
        .execute(
            "INSERT INTO runs(position,id,task_id,status,research_kind,has_body,body_bytes,payload) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8) \
             ON CONFLICT(id) DO UPDATE SET task_id=excluded.task_id,status=excluded.status,research_kind=excluded.research_kind,has_body=excluded.has_body,body_bytes=excluded.body_bytes,payload=excluded.payload",
            params![
                position,
                id,
                sql_i64(run.task_id, "run task id")?,
                run.status.as_str(),
                kind,
                (!output.is_empty()) as i64,
                i64::try_from(output.len()).map_err(|_| "run body length exceeds SQLite INTEGER range".to_string())?,
                value.to_string(),
            ],
        )
        .map_err(|error| format!("cannot write run {}: {error}", run.id))?;
    if output.is_empty() {
        transaction
            .execute("DELETE FROM run_bodies WHERE run_id=?1", [id])
            .map_err(|error| format!("cannot clear run body {}: {error}", run.id))?;
    } else {
        transaction
            .execute(
                "INSERT INTO run_bodies(run_id,body) VALUES(?1,?2) \
                 ON CONFLICT(run_id) DO UPDATE SET body=excluded.body",
                params![id, output],
            )
            .map_err(|error| format!("cannot write run body {}: {error}", run.id))?;
    }
    Ok(())
}

fn delete_entity(transaction: &rusqlite::Transaction<'_>, key: &EntityKey) -> Result<(), String> {
    match key {
        EntityKey::Task(id) => {
            transaction
                .execute("DELETE FROM tasks WHERE id=?1", [sql_i64(*id, "task id")?])
                .map_err(|error| error.to_string())?;
        }
        EntityKey::Project(id) => {
            transaction
                .execute(
                    "DELETE FROM projects WHERE id=?1",
                    [sql_i64(*id, "project id")?],
                )
                .map_err(|error| error.to_string())?;
        }
        EntityKey::Topic(id) => delete_meta_entity(transaction, "topics", *id)?,
        EntityKey::ResearchRequest(id) => {
            delete_meta_entity(transaction, "research_requests", *id)?
        }
        EntityKey::Run(id) => {
            transaction
                .execute(
                    "DELETE FROM run_bodies WHERE run_id=?1",
                    [sql_i64(*id, "run id")?],
                )
                .map_err(|error| error.to_string())?;
            transaction
                .execute("DELETE FROM runs WHERE id=?1", [sql_i64(*id, "run id")?])
                .map_err(|error| error.to_string())?;
        }
        EntityKey::Policy(stage) => {
            transaction
                .execute("DELETE FROM policies WHERE stage=?1", [*stage as i64])
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Topics and research requests live in one metadata JSON array today. An
/// incremental change still updates exactly one element and preserves order.
fn read_meta_collection(
    transaction: &rusqlite::Transaction<'_>,
    field: &str,
) -> Result<Vec<Value>, String> {
    let payload: Option<String> = transaction
        .query_row("SELECT payload FROM meta WHERE key=?1", [field], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|error| error.to_string())?;
    match payload {
        Some(payload) => serde_json::from_str(&payload)
            .map_err(|error| format!("cannot read metadata collection {field}: {error}")),
        None => Ok(Vec::new()),
    }
}

fn write_meta_collection(
    transaction: &rusqlite::Transaction<'_>,
    field: &str,
    values: &[Value],
) -> Result<(), String> {
    transaction
        .execute(
            "INSERT INTO meta(key,payload) VALUES(?1,?2) \
             ON CONFLICT(key) DO UPDATE SET payload=excluded.payload",
            params![field, Value::Array(values.to_vec()).to_string()],
        )
        .map_err(|error| format!("cannot write metadata collection {field}: {error}"))?;
    Ok(())
}

fn upsert_meta_entity<T: serde::Serialize>(
    transaction: &rusqlite::Transaction<'_>,
    field: &str,
    id: u64,
    entity: &T,
) -> Result<(), String> {
    let mut values = read_meta_collection(transaction, field)?;
    let value = serde_json::to_value(entity).map_err(|error| error.to_string())?;
    let index = values
        .iter()
        .position(|candidate| candidate.get("id").and_then(Value::as_u64) == Some(id));
    match index {
        Some(index) => values[index] = value,
        None => values.push(value),
    }
    write_meta_collection(transaction, field, &values)
}

fn delete_meta_entity(
    transaction: &rusqlite::Transaction<'_>,
    field: &str,
    id: u64,
) -> Result<(), String> {
    let mut values = read_meta_collection(transaction, field)?;
    let before = values.len();
    values.retain(|candidate| candidate.get("id").and_then(Value::as_u64) != Some(id));
    if values.len() != before {
        write_meta_collection(transaction, field, &values)?;
    }
    Ok(())
}

fn apply_metadata(
    transaction: &rusqlite::Transaction<'_>,
    delta: &MetadataDelta,
) -> Result<(), String> {
    let value = metadata_value(delta)?;
    transaction
        .execute(
            "INSERT INTO meta(key,payload) VALUES(?1,?2) \
             ON CONFLICT(key) DO UPDATE SET payload=excluded.payload",
            params![delta.field(), value.to_string()],
        )
        .map_err(|error| format!("cannot write metadata {}: {error}", delta.field()))?;
    Ok(())
}

pub fn metadata_value(delta: &MetadataDelta) -> Result<Value, String> {
    match delta {
        MetadataDelta::NextId(value) => serde_json::to_value(value),
        MetadataDelta::RunIdFloor(value) => serde_json::to_value(value),
        MetadataDelta::DefaultModel(value) => serde_json::to_value(value),
        MetadataDelta::OpenCodePath(value) => serde_json::to_value(value),
        MetadataDelta::Appearance(value) => serde_json::to_value(value),
        MetadataDelta::LiquidGlass(value) => serde_json::to_value(value),
        MetadataDelta::InterfaceLanguage(value) => serde_json::to_value(value),
        MetadataDelta::LastActiveProject(value) => serde_json::to_value(value),
        MetadataDelta::MaxConcurrentRuns(value) => serde_json::to_value(value),
        MetadataDelta::ResearchConfig(value) => serde_json::to_value(value),
        MetadataDelta::ModelProfiles(value) => serde_json::to_value(value),
        MetadataDelta::ActiveModelProfile(value) => serde_json::to_value(value),
        MetadataDelta::Topics(value) => serde_json::to_value(value),
        MetadataDelta::ResearchRequests(value) => serde_json::to_value(value),
        MetadataDelta::Publications(value) => serde_json::to_value(value),
        MetadataDelta::PublishingConfig(value) => serde_json::to_value(value),
        MetadataDelta::NotificationConfig(value) => serde_json::to_value(value),
        MetadataDelta::NotificationJobs(value) => serde_json::to_value(value),
        MetadataDelta::RecoverySnapshot(value) => serde_json::to_value(value),
    }
    .map_err(|error| error.to_string())
}

fn seed_metadata(connection: &Connection, store: &Store) -> Result<(), String> {
    let values = [
        ("next_id", serde_json::to_value(&store.next_id())),
        ("run_id_floor", serde_json::to_value(&store.run_id_floor())),
        (
            "opencode_path",
            serde_json::to_value(&store.opencode_path()),
        ),
        (
            "default_model",
            serde_json::to_value(&store.default_model()),
        ),
        (
            "model_profiles",
            serde_json::to_value(&store.model_profiles()),
        ),
        (
            "active_model_profile",
            serde_json::to_value(&store.active_model_profile()),
        ),
        (
            "max_concurrent_runs",
            serde_json::to_value(store.max_concurrent_runs()),
        ),
        (
            "research_config",
            serde_json::to_value(&store.research_config()),
        ),
        ("appearance", serde_json::to_value(store.appearance())),
        ("liquid_glass", serde_json::to_value(store.liquid_glass())),
        (
            "interface_language",
            serde_json::to_value(store.interface_language()),
        ),
        (
            "last_active_project",
            serde_json::to_value(store.last_active_project()),
        ),
        ("execution_state_version", serde_json::to_value(3u64)),
        (
            "report_publishing",
            serde_json::to_value(&store.report_publishing()),
        ),
        (
            "recovery_snapshot",
            serde_json::to_value(store.recovery_snapshot()),
        ),
        ("publications", serde_json::to_value(&store.publications())),
        (
            "notification_config",
            serde_json::to_value(&store.notification_config()),
        ),
        (
            "notification_jobs",
            serde_json::to_value(&store.notification_jobs()),
        ),
        ("topics", serde_json::to_value(&store.topics())),
        (
            "research_requests",
            serde_json::to_value(&store.research_requests()),
        ),
    ];
    for (key, value) in values {
        let value = value.map_err(|error| error.to_string())?;
        connection
            .execute(
                "INSERT INTO meta(key,payload) VALUES(?1,?2) \
                 ON CONFLICT(key) DO UPDATE SET payload=excluded.payload",
                params![key, value.to_string()],
            )
            .map_err(|error| format!("cannot write metadata {key}: {error}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

fn parse_meta<T: DeserializeOwned>(meta: &BTreeMap<String, Value>, key: &str) -> Result<T, String> {
    let value = meta
        .get(key)
        .ok_or_else(|| format!("missing metadata field {key}"))?;
    serde_json::from_value(value.clone())
        .map_err(|error| format!("invalid metadata {key}: {error}"))
}

/// Older v4 databases predate a metadata field. A missing value uses the
/// current domain default instead of rejecting the whole workspace.
fn parse_meta_or<T: DeserializeOwned>(
    meta: &BTreeMap<String, Value>,
    key: &str,
    default: T,
) -> Result<T, String> {
    match meta.get(key) {
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid metadata {key}: {error}")),
        None => Ok(default),
    }
}

pub fn transform_entity_paths(
    value: &mut Value,
    table: WorkTable,
    root: &Path,
    encode: bool,
) -> Result<(), String> {
    let key = match table {
        WorkTable::Projects => "projects",
        WorkTable::Runs => "runs",
        _ => return Ok(()),
    };
    let mut wrapper = json!({ key: [value.clone()] });
    crate::sqlite_storage::transform_paths(&mut wrapper, root, encode)?;
    *value = wrapper[key]
        .as_array_mut()
        .and_then(|items| items.pop())
        .ok_or_else(|| format!("path codec lost the {key} payload"))?;
    Ok(())
}

fn position_for(
    transaction: &rusqlite::Transaction<'_>,
    table: &str,
    id_column: &str,
    id: i64,
) -> Result<i64, String> {
    let existing: Option<i64> = transaction
        .query_row(
            &format!("SELECT position FROM {table} WHERE {id_column}=?1"),
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    if let Some(position) = existing {
        return Ok(position);
    }
    transaction
        .query_row(
            &format!("SELECT COALESCE(MAX(position),0)+1 FROM {table}"),
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())
}

pub fn canonical_hash(value: &Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Serialize)]
struct IntentView<'a> {
    workspace: u64,
    generation: u64,
    base: u64,
    changes: &'a [EntityChange],
    metadata: &'a [MetadataDelta],
    effects: &'a [u64],
}

fn intent_hash(group: &StagedGroup) -> Result<String, CommitError> {
    let view = IntentView {
        workspace: group.workspace(),
        generation: group.generation(),
        base: group.base(),
        changes: group.changes(),
        metadata: group.metadata(),
        effects: group.effects(),
    };
    let bytes = serde_json::to_vec(&view)
        .map_err(|error| CommitError::Storage(format!("cannot hash intent: {error}")))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn immutable_uri(path: &Path) -> String {
    let encoded = path
        .to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
        .replace(' ', "%20");
    format!("file:{encoded}?immutable=1")
}

fn sql_i64(value: u64, label: &str) -> Result<i64, String> {
    i64::try_from(value).map_err(|_| format!("{label} {value} exceeds SQLite INTEGER range"))
}

fn sql_opt_i64(value: Option<u64>, label: &str) -> Result<Option<i64>, String> {
    value.map(|value| sql_i64(value, label)).transpose()
}

fn load_rows<T: DeserializeOwned>(
    connection: &Connection,
    table: &str,
    root: &Path,
    work_table: WorkTable,
) -> Result<Vec<T>, String> {
    let mut statement = connection
        .prepare(&format!("SELECT payload FROM {table} ORDER BY position"))
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?;
    let mut values = Vec::new();
    for row in rows {
        let payload = row.map_err(|error| error.to_string())?;
        let mut value: Value = serde_json::from_str(&payload).map_err(|error| error.to_string())?;
        transform_entity_paths(&mut value, work_table, root, false)?;
        crate::domain::normalize_legacy_stage_value(&mut value);
        values.push(serde_json::from_value(value).map_err(|error| error.to_string())?);
    }
    Ok(values)
}

fn load_policies(connection: &Connection) -> Result<Vec<StagePolicy>, String> {
    let mut statement = connection
        .prepare("SELECT payload FROM policies ORDER BY position")
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?;
    let mut values = Vec::new();
    for row in rows {
        let payload = row.map_err(|error| error.to_string())?;
        let mut value: Value = serde_json::from_str(&payload).map_err(|error| error.to_string())?;
        crate::domain::normalize_legacy_stage_value(&mut value);
        values.push(serde_json::from_value(value).map_err(|error| error.to_string())?);
    }
    Ok(values)
}

fn load_runs(
    connection: &Connection,
    root: &Path,
    include_bodies: bool,
) -> Result<(Vec<AgentRun>, Vec<u64>), String> {
    let mut statement = connection
        .prepare(if include_bodies {
            "SELECT r.payload,r.has_body,b.body FROM runs r LEFT JOIN run_bodies b ON b.run_id=r.id ORDER BY r.position"
        } else {
            "SELECT r.payload,r.has_body,NULL FROM runs r ORDER BY r.position"
        })
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)? != 0,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|error| error.to_string())?;
    let mut values = Vec::new();
    let mut lazy_bodies = Vec::new();
    for row in rows {
        let (payload, has_body, body) = row.map_err(|error| error.to_string())?;
        let mut value: Value = serde_json::from_str(&payload).map_err(|error| error.to_string())?;
        let id = value.get("id").and_then(Value::as_u64).unwrap_or(0);
        value["output"] = Value::String(body.unwrap_or_default());
        transform_entity_paths(&mut value, WorkTable::Runs, root, false)?;
        values.push(serde_json::from_value(value).map_err(|error| error.to_string())?);
        if !include_bodies && has_body {
            lazy_bodies.push(id);
        }
    }
    Ok((values, lazy_bodies))
}

// ---------------------------------------------------------------------------
// Explicit v3 -> v4 migration
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum MigrationOutcome {
    Migrated { backup: PathBuf },
    AlreadyCurrent,
}

pub fn migrate_v3_to_v4(
    path: &Path,
    root: &Path,
    incarnation: u64,
) -> Result<MigrationOutcome, String> {
    migrate_inner(path, root, incarnation, MigrationFault::None, false)
}

/// Same migration while the caller already owns the workspace lock. Startup
/// uses this after `Storage::acquire_lock`; re-locking the same file would fail.
pub fn migrate_v3_to_v4_locked(
    path: &Path,
    root: &Path,
    incarnation: u64,
) -> Result<MigrationOutcome, String> {
    migrate_inner(path, root, incarnation, MigrationFault::None, true)
}

pub fn schema_version(path: &Path) -> Result<u32, String> {
    let version = read_user_version(path)?;
    u32::try_from(version).map_err(|_| format!("invalid schema version {version}"))
}

/// Read the immutable identity of an existing v4 database.
pub fn read_incarnation(path: &Path) -> Result<u64, String> {
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let value: i64 = connection
        .query_row(
            "SELECT incarnation FROM database_identity WHERE id=1",
            [],
            |row| row.get(0),
        )
        .map_err(|error| format!("cannot read workspace incarnation: {error}"))?;
    u64::try_from(value).map_err(|_| "workspace incarnation is out of range".to_string())
}

fn migrate_inner(
    path: &Path,
    root: &Path,
    incarnation: u64,
    fault: MigrationFault,
    already_locked: bool,
) -> Result<MigrationOutcome, String> {
    ensure_absolute(root)?;
    if !path.is_file() {
        return Err(format!(
            "workspace database does not exist: {}",
            path.display()
        ));
    }
    // Exclusive ownership for the whole read/backup/replace sequence. The lock
    // is the same workspace lock the live app uses, so a running app or another
    // cooperative migrator prevents replacement instead of racing it.
    let _lock = if already_locked {
        None
    } else {
        Some(crate::persistence::Storage::new(path.to_path_buf()).acquire_lock()?)
    };
    let version = read_user_version(path)?;
    if version == SCHEMA_VERSION {
        let current = SqliteV4::open(path, root, incarnation)?;
        current.load_store()?;
        return Ok(MigrationOutcome::AlreadyCurrent);
    }
    if version > SCHEMA_VERSION {
        return Err(format!(
            "unsupported future SQLite schema version {version}; the file was left unchanged"
        ));
    }
    if version < 3 {
        return Err(format!(
            "schema version {version} must first use the existing v1/v2 path-upgrade route; no file was changed"
        ));
    }
    let store = crate::sqlite_storage::load(path, root)?.ok_or("v3 workspace returned no store")?;
    validate_store(&store)?;
    let backup = unique_sibling(path, "before-schema-v4", "sqlite3");
    vacuum_backup(path, &backup)?;
    let backup_store = crate::sqlite_storage::load(&backup, root)?
        .ok_or("migration backup could not be reloaded")?;
    if backup_store != store {
        return Err("migration backup does not match the original logical state".into());
    }
    if fault == MigrationFault::AfterBackup {
        return Err("injected failure after verified backup".into());
    }
    // The verified backup already includes committed WAL data. Under the
    // exclusive workspace lock, checkpoint the original so its main file is
    // self-contained before sidecar cleanup or replacement. A busy checkpoint
    // means no replacement is attempted; a partial checkpoint may already have
    // occurred, but the original logical state remains readable and the verified
    // backup remains valid.
    checkpoint_original(path)?;
    let temporary = unique_sibling(path, "v4-migrating", "sqlite3");
    let result = (|| -> Result<(), String> {
        let database = SqliteV4::create_seeded(&temporary, root, incarnation, &store)?;
        database.checkpoint()?;
        drop(database);
        let _ = fs::remove_file(temporary.with_extension("sqlite3-wal"));
        let _ = fs::remove_file(temporary.with_extension("sqlite3-shm"));
        fsync_file(&temporary)?;
        if let Some(parent) = temporary.parent() {
            fsync_dir(parent)?;
        }
        if fault == MigrationFault::AfterTemp {
            return Err("injected failure after verified v4 temporary write".into());
        }
        // Old v3 WAL/SHM sidecars must never be replayed against the new main
        // file. Move them aside only after the v4 temporary is verified, and
        // restore them if the main-file rename fails.
        let mut moved_sidecars: Vec<(PathBuf, PathBuf)> = Vec::new();
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
            if sidecar.exists() {
                let preserved = unique_sibling(path, &format!("old{suffix}"), "sidecar");
                if let Err(error) = fs::rename(&sidecar, &preserved) {
                    for (original, preserved) in moved_sidecars.drain(..).rev() {
                        let _ = fs::rename(preserved, original);
                    }
                    return Err(format!("cannot preserve old database sidecar: {error}"));
                }
                moved_sidecars.push((sidecar, preserved));
            }
        }
        if fault == MigrationFault::CrashAfterCheckpoint {
            if let Ok(marker) = std::env::var("T14_CRASH_MARKER") {
                let _ = fs::write(marker, b"migration-checkpoint-reached");
            }
            std::process::abort();
        }
        if fault == MigrationFault::AfterCheckpoint {
            return Err("injected failure after checkpoint/sidecar handling".into());
        }
        if let Err(error) = fs::rename(&temporary, path) {
            for (original, preserved) in moved_sidecars.drain(..).rev() {
                let _ = fs::rename(preserved, original);
            }
            return Err(format!("cannot install v4 database: {error}"));
        }
        if let Some(parent) = path.parent() {
            fsync_dir(parent)?;
        }
        let reopened = SqliteV4::open(path, root, incarnation)?;
        if reopened.load_store()? != store.storage_projection() {
            return Err("installed v4 database did not round-trip the storage projection".into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    Ok(MigrationOutcome::Migrated { backup })
}

fn migrate_v4_schema_to_current(
    connection: &mut Connection,
    path: &Path,
    root: &Path,
) -> Result<(), String> {
    let backup = unique_sibling(path, "before-schema-v5", "sqlite3");
    vacuum_backup(path, &backup)?;
    let transaction = connection
        .transaction()
        .map_err(|error| format!("cannot begin schema-v5 migration: {error}"))?;
    let removed_projects: std::collections::BTreeSet<u64> = {
        let mut statement = transaction
            .prepare(
                "SELECT id FROM projects WHERE kind='automation' \
                 OR json_extract(payload,'$.kind')='automation'",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| row.get::<_, i64>(0))
            .map_err(|error| error.to_string())?;
        let mut ids = std::collections::BTreeSet::new();
        for row in rows {
            let id = row.map_err(|error| error.to_string())?;
            ids.insert(u64::try_from(id).map_err(|_| "invalid project id".to_string())?);
        }
        ids
    };
    transaction
        .execute_batch(
            "DELETE FROM run_bodies WHERE run_id IN (\
                 SELECT id FROM runs WHERE occurrence_id IS NOT NULL OR task_id IN (\
                     SELECT id FROM tasks WHERE automation_id IS NOT NULL OR project_id IN (\
                         SELECT id FROM projects WHERE kind='automation' \
                         OR json_extract(payload,'$.kind')='automation'\
                     )\
                 )\
             );\
             DELETE FROM runs WHERE occurrence_id IS NOT NULL OR task_id IN (\
                 SELECT id FROM tasks WHERE automation_id IS NOT NULL OR project_id IN (\
                     SELECT id FROM projects WHERE kind='automation' \
                     OR json_extract(payload,'$.kind')='automation'\
                 )\
             );\
             DELETE FROM tasks WHERE automation_id IS NOT NULL OR project_id IN (\
                 SELECT id FROM projects WHERE kind='automation' \
                 OR json_extract(payload,'$.kind')='automation'\
             );\
             DELETE FROM projects WHERE kind='automation' \
                 OR json_extract(payload,'$.kind')='automation';\
             DELETE FROM run_bodies WHERE run_id NOT IN (SELECT id FROM runs);\
             DROP INDEX IF EXISTS idx_runs_occurrence;\
             ALTER TABLE tasks DROP COLUMN automation_id;\
             ALTER TABLE runs DROP COLUMN occurrence_id;\
             DROP TABLE IF EXISTS automations;\
             DROP TABLE IF EXISTS automation_occurrences;\
             DROP TABLE IF EXISTS occurrence_snapshots;",
        )
        .map_err(|error| format!("cannot clean schema-v4 rows: {error}"))?;

    let mut removed_topic_ids = std::collections::BTreeSet::new();
    let mut meta_rows: Vec<(String, String)> = {
        let mut statement = transaction
            .prepare("SELECT key,payload FROM meta")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| error.to_string())?;
        let mut values = Vec::new();
        for row in rows {
            values.push(row.map_err(|error| error.to_string())?);
        }
        values
    };
    // Topic ownership must be known before requests, publications and jobs are
    // filtered against the removed topic ids.
    meta_rows.sort_by_key(|(key, _)| key != "topics");
    for (key, payload) in meta_rows {
        if matches!(
            key.as_str(),
            "automation_schema_version" | "max_concurrent_automations"
        ) || key == "automations"
            || key == "automation_occurrences"
        {
            transaction
                .execute("DELETE FROM meta WHERE key=?1", params![key])
                .map_err(|error| error.to_string())?;
            continue;
        }
        if !matches!(
            key.as_str(),
            "topics" | "research_requests" | "publications" | "notification_jobs"
        ) {
            continue;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(&payload) else {
            continue;
        };
        let Some(items) = value.as_array_mut() else {
            continue;
        };
        items.retain(|item| {
            let project = item.get("project_id").and_then(Value::as_u64);
            let topic = item.get("topic").and_then(Value::as_u64);
            let topic_id = item.get("id").and_then(Value::as_u64);
            let owned = match key.as_str() {
                "topics" => {
                    let removed = item
                        .get("automation_id")
                        .is_some_and(|value| !value.is_null())
                        || project.is_some_and(|id| removed_projects.contains(&id));
                    if removed && let Some(id) = topic_id {
                        removed_topic_ids.insert(id);
                    }
                    removed
                }
                "research_requests" => {
                    item.get("automation_id")
                        .is_some_and(|value| !value.is_null())
                        || project.is_some_and(|id| removed_projects.contains(&id))
                        || topic.is_some_and(|id| removed_topic_ids.contains(&id))
                }
                "publications" => topic.is_some_and(|id| removed_topic_ids.contains(&id)),
                _ => {
                    item.get("occurrence").is_some_and(|value| !value.is_null())
                        || topic.is_some_and(|id| removed_topic_ids.contains(&id))
                }
            };
            !owned
        });
        transaction
            .execute(
                "UPDATE meta SET payload=?1 WHERE key=?2",
                params![value.to_string(), key],
            )
            .map_err(|error| error.to_string())?;
    }
    transaction
        .pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(|error| format!("cannot set schema version: {error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("cannot commit schema-v5 migration: {error}"))?;
    let verification = SqliteV4 {
        connection: Connection::open(path)
            .map_err(|error| format!("cannot open migrated database: {error}"))?,
        root: root.to_path_buf(),
        incarnation: 0,
        body_reads: Cell::new(0),
    };
    configure_connection(&verification.connection)?;
    verification.load_store()?;
    Ok(())
}

fn checkpoint_original(path: &Path) -> Result<(), String> {
    let connection = Connection::open(path)
        .map_err(|error| format!("cannot open source for checkpoint: {error}"))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    let busy: i64 = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(|error| format!("cannot checkpoint source WAL: {error}"))?;
    if busy != 0 {
        return Err(format!(
            "source WAL checkpoint is busy (busy={busy}); no replacement was attempted"
        ));
    }
    Ok(())
}

fn read_user_version(path: &Path) -> Result<i64, String> {
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|error| format!("cannot read schema version: {error}"))
}

fn validate_store(store: &Store) -> Result<(), String> {
    let mut ids = HashSet::new();
    for task in store.tasks() {
        if !ids.insert(("task", task.id)) {
            return Err(format!("duplicate task id {} before migration", task.id));
        }
    }
    let mut ids = HashSet::new();
    for project in store.projects() {
        if !ids.insert(project.id) {
            return Err(format!(
                "duplicate project id {} before migration",
                project.id
            ));
        }
    }
    let mut ids = HashSet::new();
    for run in store.runs() {
        if !ids.insert(run.id) {
            return Err(format!("duplicate run id {} before migration", run.id));
        }
    }
    Ok(())
}

fn vacuum_backup(source: &Path, destination: &Path) -> Result<(), String> {
    if destination.exists() {
        return Err(format!(
            "backup target already exists: {}",
            destination.display()
        ));
    }
    // Read-only source: SQLite reads committed WAL content for VACUUM INTO
    // without checkpointing or otherwise mutating the source database.
    let connection =
        Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| format!("cannot open source for backup: {error}"))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    drop(
        options
            .open(destination)
            .map_err(|error| format!("cannot create backup: {error}"))?,
    );
    connection
        .execute(
            "VACUUM INTO ?1",
            [destination.to_str().ok_or("backup path must be UTF-8")?],
        )
        .map_err(|error| format!("cannot write backup: {error}"))?;
    let backup =
        Connection::open_with_flags(destination, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| format!("cannot verify backup: {error}"))?;
    let checks: Vec<String> = {
        let mut statement = backup
            .prepare("PRAGMA integrity_check")
            .map_err(|error| error.to_string())?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|error| error.to_string())?
    };
    if checks != ["ok"] {
        return Err("migration backup failed its integrity check".into());
    }
    fsync_file(destination)?;
    if let Some(parent) = destination.parent() {
        fsync_dir(parent)?;
    }
    Ok(())
}

pub fn backup_v4_verified(
    source: &Path,
    destination: &Path,
    root: &Path,
    incarnation: u64,
) -> Result<(), String> {
    let source_db = SqliteV4::open(source, root, incarnation)?;
    let expected = source_db.load_store()?;
    vacuum_backup(source, destination)?;
    let backup_db = SqliteV4::open(destination, root, incarnation)?;
    if backup_db.load_store()? != expected {
        return Err("v4 backup logical state differs from the source".into());
    }
    Ok(())
}

fn unique_sibling(path: &Path, tag: &str, extension: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(
        "{tag}-{nanos}-{}-{}.{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        extension
    ))
}

fn fsync_file(path: &Path) -> Result<(), String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("cannot open {} for fsync: {error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("cannot fsync {}: {error}", path.display()))
}

fn fsync_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let directory = fs::File::open(path)
            .map_err(|error| format!("cannot open {} for fsync: {error}", path.display()))?;
        directory
            .sync_all()
            .map_err(|error| format!("cannot fsync directory {}: {error}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Stage, Store};
    use crate::research::Source;
    use std::sync::atomic::{AtomicU64, Ordering};

    const INCARNATION: u64 = 11;
    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "t14-v5-{name}-{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn make_run(id: u64, task: u64, body: &str) -> AgentRun {
        AgentRun {
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id,
            task_title: format!("Step {id}"),
            directory: String::new(),
            prompt: "prompt".into(),
            started_at: "2026-11-08T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: Some("2026-11-08T00:01:00Z".into()),
            session_id: Some(format!("session-{id}")),
            exit_code: Some(0),
            task_id: task,
            agent: "OpenCode".into(),
            model: "qa/model".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: vec!["[log] representative line".into()],
            output: body.into(),
            attachments: Vec::new(),
            research_kind: Some(ResearchKind::Advise),
            sources: vec![Source {
                title: "Source".into(),
                url: format!("https://example.com/{id}"),
                published_at: "unknown".into(),
            }],
            input_signature: "[\"signature\"]".into(),
        }
    }

    fn ordinary_fixture(root: &Path) -> Store {
        let mut store = Store::mock();
        let project_directory = root.join("project");
        fs::create_dir_all(&project_directory).unwrap();
        store.project_at_mut(0).unwrap().directory =
            project_directory.to_string_lossy().into_owned();
        store.set_default_model("qa/model".into());
        store.research_config_mut().models = std::array::from_fn(|_| "qa/model".into());
        let body = "Representative report body. ".repeat(80);
        let goal = store
            .create_research_goal(
                "Ordinary research".into(),
                "Preserve ordinary research across storage changes.".into(),
                1,
            )
            .unwrap();
        let step = store
            .create_task("Collect", 1, Stage::Done, Some(goal))
            .unwrap();
        store.push_run(make_run(1, step, &body));
        store
    }

    #[test]
    fn ordinary_store_round_trips_with_lazy_body() {
        let root = temp_root("roundtrip");
        let store = ordinary_fixture(&root);
        let path = root.join("workspace.sqlite3");
        let database = SqliteV4::create_seeded(&path, &root, INCARNATION, &store).unwrap();
        assert_eq!(database.load_store().unwrap(), store);
        let lazy = database.load_store_lazy().unwrap();
        assert!(lazy.runs()[0].output.is_empty());
        assert!(lazy.run_body_is_lazy(1));
        assert_eq!(database.body(1).unwrap().unwrap(), store.runs()[0].output);
        assert_eq!(database.load_store().unwrap(), store);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn version_four_database_with_removed_data_migrates_cleanly() {
        let root = temp_root("migration");
        let store = ordinary_fixture(&root);
        let path = root.join("workspace.sqlite3");
        let database = SqliteV4::create_seeded(&path, &root, INCARNATION, &store).unwrap();
        database.checkpoint().unwrap();
        drop(database);

        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "ALTER TABLE tasks ADD COLUMN automation_id INTEGER;\
                 ALTER TABLE runs ADD COLUMN occurrence_id INTEGER;\
                 CREATE INDEX idx_runs_occurrence ON runs(occurrence_id);\
                 CREATE TABLE automations (position INTEGER PRIMARY KEY,id INTEGER NOT NULL UNIQUE,project_id INTEGER NOT NULL,status TEXT NOT NULL,updated_at INTEGER NOT NULL,payload TEXT NOT NULL);\
                 CREATE TABLE occurrence_snapshots (hash TEXT PRIMARY KEY,payload TEXT NOT NULL,refs INTEGER NOT NULL);\
                 CREATE TABLE automation_occurrences (position INTEGER PRIMARY KEY,id INTEGER NOT NULL UNIQUE,automation_id INTEGER NOT NULL,status TEXT NOT NULL,unread INTEGER NOT NULL,activity_utc INTEGER NOT NULL,activity_rank INTEGER NOT NULL,activity_seq INTEGER NOT NULL,reference_time INTEGER NOT NULL,trigger_key TEXT NOT NULL,snapshot_hash TEXT NOT NULL,payload TEXT NOT NULL);\
                 PRAGMA user_version=4;",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO projects(position,id,kind,payload) VALUES(999,9009,'automation',?1)",
                params![
                    json!({
                        "id": 9009, "name": "Automations", "key": "AUTO9009",
                        "directory": root.join("automations").display().to_string(),
                        "research_brief": "", "kind": "automation"
                    })
                    .to_string()
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO tasks(position,id,project_id,topic_id,stage,archived,automation_id,payload) \
                 VALUES(999,9009,9009,NULL,'Backlog',0,5,?1)",
                params![json!({
                    "id": 9009, "created_at": "", "title": "Removed", "description": "",
                    "project_id": 9009, "topic_id": null, "approved_plan": null,
                    "stage": "Backlog", "labels": [], "due_date": "", "parent_id": null,
                    "comments": [], "activity": [], "archived": false,
                    "attachments": [], "research": null
                })
                .to_string()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO runs(position,id,task_id,occurrence_id,status,research_kind,has_body,body_bytes,payload) \
                 VALUES(999,9009,9009,5,'Succeeded','advise',1,7,?1)",
                params![make_run(9009, 9009, "removed").storage_value().unwrap().to_string()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO run_bodies(run_id,body) VALUES(9,'removed')",
                [],
            )
            .unwrap();
        let mut topics: Value = connection
            .query_row("SELECT payload FROM meta WHERE key='topics'", [], |row| {
                row.get::<_, String>(0)
            })
            .map(|raw| serde_json::from_str(&raw).unwrap())
            .unwrap();
        topics.as_array_mut().unwrap().push(json!({
            "id": 9009, "project_id": 9009, "name": "Removed topic", "archived": false,
            "automation_id": 5
        }));
        connection
            .execute(
                "UPDATE meta SET payload=?1 WHERE key='topics'",
                [topics.to_string()],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO meta(key,payload) VALUES('automation_schema_version','1')",
                [],
            )
            .unwrap();
        drop(connection);

        let migrated = SqliteV4::open(&path, &root, INCARNATION).unwrap();
        let version: i64 = migrated
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 5);
        let tables: i64 = migrated
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('automations','automation_occurrences','occurrence_snapshots')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0, "removed tables must be dropped");
        let task_columns: Vec<String> = migrated
            .connection
            .prepare("PRAGMA table_info(tasks)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!task_columns.iter().any(|column| column == "automation_id"));
        let run_columns: Vec<String> = migrated
            .connection
            .prepare("PRAGMA table_info(runs)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!run_columns.iter().any(|column| column == "occurrence_id"));

        let loaded = migrated.load_store().unwrap();
        assert!(loaded.projects().iter().all(|project| project.id != 9009));
        assert!(loaded.tasks().iter().all(|task| task.id != 9009));
        assert!(loaded.runs().iter().all(|run| run.id != 9009));
        assert!(loaded.topics().iter().all(|topic| topic.id != 9009));
        assert_eq!(loaded.projects(), store.projects());
        assert_eq!(loaded.tasks(), store.tasks());
        assert_eq!(loaded.runs(), store.runs());
        assert_eq!(migrated.body(9009).unwrap(), None);
        assert_eq!(
            migrated.body(1).unwrap(),
            Some(store.runs()[0].output.clone())
        );
        let _ = fs::remove_dir_all(root);
    }
}

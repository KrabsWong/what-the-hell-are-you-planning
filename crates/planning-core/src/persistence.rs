//! Versioned local workspace storage. Writes replace the old file only after a complete flush.
use crate::domain::Store;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const VERSION: u32 = 5;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn parse_lock_pid(raw: &str, self_pid: u32) -> Option<u32> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0 && *pid != self_pid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

#[derive(Debug)]
pub struct Storage {
    path: PathBuf,
    workspace_root: PathBuf,
    /// Last successfully read or written file identity. Avoids re-reading a large
    /// store before every save while still refusing to overwrite externally changed
    /// or damaged data.
    validated: std::sync::Mutex<Option<FileStamp>>,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

#[derive(Serialize, Deserialize)]
struct WorkspaceFile {
    version: u32,
    workspace: Store,
}

impl Storage {
    pub fn new(path: PathBuf) -> Self {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let workspace_root = std::path::absolute(parent).unwrap_or_else(|_| parent.to_path_buf());
        Self {
            path,
            workspace_root,
            validated: std::sync::Mutex::new(None),
        }
    }

    /// Staged installation resolves paths against the final workspace location.
    pub fn with_workspace_root(mut self, root: PathBuf) -> Self {
        self.workspace_root = root;
        self
    }

    #[cfg(feature = "qa")]
    pub fn default_path() -> Result<PathBuf, String> {
        for variable in ["WTHAYP_DATA_DIR", "TASK_MANAGER_DATA_DIR"] {
            if let Some(directory) = std::env::var_os(variable) {
                if directory.is_empty() {
                    return Err(format!("{variable} must name a directory."));
                }
                return Ok(PathBuf::from(directory).join("workspace.sqlite3"));
            }
        }
        crate::workspace::configured()?
            .map(|root| root.join("workspace/workspace.sqlite3"))
            .ok_or_else(|| "Choose a workspace in the app before continuing.".into())
    }

    /// Upgrade existing SQLite data before attachment or transfer. Caller holds the workspace lock.
    /// Returns the retained old-format backup, or None when no upgrade is needed.
    ///
    /// Every workspace open runs this step before any data is read, so it also
    /// retires storage owned by removed features. See
    /// [`Storage::purge_legacy_automation_artifacts`].
    pub fn upgrade_paths(
        &self,
        progress: impl FnMut(&'static str),
    ) -> Result<Option<PathBuf>, String> {
        self.purge_legacy_automation_artifacts()?;
        if self
            .path
            .extension()
            .is_some_and(|extension| extension == "sqlite3")
        {
            if self.path.is_file() && matches!(crate::sqlite_v4::schema_version(&self.path)?, 4 | 5)
            {
                // Incremental v4 is migrated/validated by persistence_live after
                // the workspace lock is held; the v1/v2 path writer must not run.
                return Ok(None);
            }
            crate::sqlite_storage::upgrade_paths(&self.path, &self.workspace_root, progress)
        } else {
            Ok(None)
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Keep the returned file alive for the application's lifetime. Never unlink the lock file:
    /// other instances must lock the same inode even after the current holder exits.
    pub fn acquire_lock(&self) -> Result<fs::File, String> {
        let path = self.ensure_parent()?.join("workspace.lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&path)
            .map_err(|error| format!("Cannot open workspace lock {}: {error}", path.display()))?;
        file.try_lock().map_err(|error| {
            format!(
                "Cannot lock {}. Another app instance may already have this workspace open: {error}",
                path.display()
            )
        })?;
        // Record the lock holder's PID while holding the flock so a second launch
        // can bring the existing window to the foreground instead of hitting an error.
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = write!(file, "{}", std::process::id());
        let _ = file.flush();
        Ok(file)
    }

    /// Return the PID of another instance currently holding `workspace.lock`,
    /// or `None` if no lock exists or no external instance holds it.
    pub fn active_lock_holder_pid(&self) -> Option<u32> {
        let path = self.path.parent()?.join("workspace.lock");
        let mut file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
        if file.try_lock().is_ok() {
            return None;
        }
        let mut raw = String::new();
        let _ = file.read_to_string(&mut raw);
        parse_lock_pid(&raw, std::process::id())
    }

    /// A missing file is a new workspace; invalid files are never treated as empty data.
    pub fn load(&self) -> Result<Option<Store>, String> {
        let _span = crate::persistence_metrics::Span::start("load.total");
        let result = self.load_uncached();
        if result.is_ok() {
            *self.validated.lock().unwrap_or_else(|e| e.into_inner()) = file_stamp(&self.path);
        }
        result
    }

    fn load_uncached(&self) -> Result<Option<Store>, String> {
        if self
            .path
            .extension()
            .is_some_and(|extension| extension == "sqlite3")
        {
            if self.path.exists() {
                let mut loaded = {
                    let _span = crate::persistence_metrics::Span::start("load.sqlite_read");
                    crate::sqlite_storage::load(&self.path, &self.workspace_root)?
                };
                if let Some(store) = &mut loaded {
                    let _span = crate::persistence_metrics::Span::start("load.normalize");
                    store.normalize_topics();
                    store.normalize_planning_ownership();
                }
                return Ok(loaded);
            }
            let legacy = Storage::new(self.path.with_file_name("workspace.json"));
            let Some(mut store) = legacy.load()? else {
                return Ok(None);
            };
            store.normalize_planning_ownership();
            let parent = self.ensure_parent()?;
            let temporary = parent.join(format!(
                ".migration-{}-{}.sqlite3",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let migrated = (|| {
                crate::sqlite_storage::save(&temporary, &self.workspace_root, &store)?;
                if crate::sqlite_storage::load(&temporary, &self.workspace_root)?
                    != Some(store.clone())
                {
                    return Err("SQLite migration verification failed".into());
                }
                fs::rename(&temporary, &self.path)
                    .map_err(|e| format!("Cannot install migrated workspace: {e}"))?;
                Ok(Some(store))
            })();
            if migrated.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            return migrated;
        }
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!("Cannot read {}: {error}", self.path.display()));
            }
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid workspace file {}: {error}", self.path.display()))?;
        let version = value.get("version").and_then(serde_json::Value::as_u64);
        if !version.is_some_and(|v| (1..=u64::from(VERSION)).contains(&v)) {
            return Err(format!(
                "Unsupported workspace version in {} (expected {VERSION}, found {}). The file was left unchanged.",
                self.path.display(),
                version
                    .map(|version| version.to_string())
                    .unwrap_or_else(|| "missing or invalid".into())
            ));
        }
        let value = normalize_removed_entities(value);
        let mut file: WorkspaceFile = serde_json::from_value(value).map_err(|error| {
            format!("Invalid workspace data in {}: {error}", self.path.display())
        })?;
        if file.version < 4 && file.workspace.default_model().is_empty() {
            let common = &file.workspace.research_config().models[0];
            if crate::opencode::valid_model(common)
                && file
                    .workspace
                    .research_config()
                    .models
                    .iter()
                    .all(|m| m == common)
            {
                let common = common.clone();
                file.workspace.set_default_model(common.clone());
                file.workspace.research_config_mut().models = Default::default();
                for stage in crate::domain::Stage::ALL {
                    if let Some(policy) = file.workspace.policy_mut(stage)
                        && policy.agent == "OpenCode"
                        && policy.model == common
                    {
                        policy.model.clear();
                    }
                }
            }
        }
        file.workspace.normalize_topics();
        file.workspace.normalize_planning_ownership();
        Ok(Some(file.workspace))
    }

    pub fn save(&self, workspace: &Store) -> Result<(), String> {
        let _span = crate::persistence_metrics::Span::start("save.total");
        // Refuse to overwrite damaged data or a file written by a newer application.
        // A store this instance already read or wrote is revalidated only if the file
        // changed underneath us.
        let (current, known, legacy_pending) = {
            let _span = crate::persistence_metrics::Span::start("save.stamp_check");
            let current = file_stamp(&self.path);
            let known = *self.validated.lock().unwrap_or_else(|e| e.into_inner());
            let legacy_pending = current.is_none()
                && self
                    .path
                    .extension()
                    .is_some_and(|extension| extension == "sqlite3")
                && self.path.with_file_name("workspace.json").exists();
            (current, known, legacy_pending)
        };
        if known != current || legacy_pending {
            let _span = crate::persistence_metrics::Span::start("save.reload");
            self.load()?;
        }
        if self
            .path
            .extension()
            .is_some_and(|extension| extension == "sqlite3")
        {
            self.ensure_parent()?;
            let result = {
                let _span = crate::persistence_metrics::Span::start("save.sqlite");
                crate::sqlite_storage::save(&self.path, &self.workspace_root, workspace)
            };
            if result.is_ok() {
                *self.validated.lock().unwrap_or_else(|e| e.into_inner()) = file_stamp(&self.path);
            }
            return result;
        }
        let mut bytes = serde_json::to_vec_pretty(&WorkspaceFile {
            version: VERSION,
            workspace: workspace.clone(),
        })
        .map_err(|error| format!("Cannot serialize workspace: {error}"))?;
        bytes.push(b'\n');
        let parent = self.ensure_parent()?;
        let file_name = self
            .path
            .file_name()
            .ok_or("Workspace path must name a file.")?;
        let temporary = parent.join(format!(
            ".{}.{}.{}.tmp",
            file_name.to_string_lossy(),
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|error| format!("Cannot create workspace temporary file: {error}"))?;
        let result = (|| -> std::io::Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)?;
            #[cfg(unix)]
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Cannot save workspace to {}: {error}",
                self.path.display()
            ));
        }
        *self.validated.lock().unwrap_or_else(|e| e.into_inner()) = file_stamp(&self.path);
        Ok(())
    }

    /// One-time, explicitly reviewed cleanup. The caller must own the workspace lock.
    /// Never infer demonstration ownership from an ID or title in normal startup.
    #[cfg(any(test, feature = "qa"))]
    pub fn remove_reviewed_demo(
        &self,
        workspace: &mut Store,
        reviewed_ids: &[u64],
    ) -> Result<Option<PathBuf>, String> {
        let seed = Store::mock();
        let ids: Vec<_> = reviewed_ids
            .iter()
            .copied()
            .filter(|id| workspace.task(*id).is_some())
            .collect();
        if ids.is_empty() {
            return Ok(None);
        }
        for id in &ids {
            let task = workspace.task(*id).unwrap();
            if seed.task(*id).is_none_or(|original| {
                original.title != task.title
                    || original.description != task.description
                    || original.comments != task.comments
            }) || task.research.is_some()
                || !task.attachments.is_empty()
                || workspace.runs().iter().any(|run| run.task_id == *id)
            {
                return Err(format!(
                    "Task {id} contains real or unrecognized data; it was not removed."
                ));
            }
        }
        if workspace.tasks().iter().any(|task| {
            !ids.contains(&task.id)
                && (task.parent_id.is_some_and(|parent| ids.contains(&parent))
                    || task.research.as_ref().is_some_and(|research| {
                        ids.contains(&research.goal_id)
                            || research.depends_on.iter().any(|id| ids.contains(id))
                    }))
        }) {
            return Err(
                "A retained task references the reviewed sample tasks; nothing was removed.".into(),
            );
        }
        let bytes = fs::read(&self.path).map_err(|e| format!("Cannot back up workspace: {e}"))?;
        let parent = self.ensure_parent()?;
        let backup = parent.join(format!(
            "workspace.before-demo-removal.{}-{}.json",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&backup)
            .map_err(|e| format!("Cannot create backup: {e}"))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("Cannot save backup: {e}"))?;
        let mut cleaned = workspace.clone();
        cleaned.retain_tasks(|task| !ids.contains(&task.id));
        let seed_projects = seed.projects().to_vec();
        let task_projects: Vec<u64> = cleaned.tasks().iter().map(|task| task.project_id).collect();
        cleaned.retain_projects(|project| {
            !seed_projects.contains(project) || task_projects.contains(&project.id)
        });
        if cleaned.projects().is_empty() {
            cleaned.replace_projects(Store::empty().projects().to_vec());
        }
        // Keep next_id monotonic and preserve configured policies, real runs and settings.
        self.save(&cleaned)?;
        *workspace = cleaned;
        Ok(Some(backup))
    }

    /// Retire everything an older release wrote for the removed Automation
    /// feature. Opening a workspace owns this cleanup so stale device-local
    /// automation data can never be re-imported, replayed or resurrected:
    /// - `automations.sqlite3` plus `-wal` / `-shm` / `-journal` and its own
    ///   recovery sidecar,
    /// - the `automations/` project folder,
    /// - automation entries inside `workspace.live-recovery.json`.
    ///
    /// Ordinary projects and research files are left untouched.
    pub fn purge_legacy_automation_artifacts(&self) -> Result<(), String> {
        let root = &self.workspace_root;
        for name in [
            "automations.sqlite3",
            "automations.sqlite3-wal",
            "automations.sqlite3-shm",
            "automations.sqlite3-journal",
            "automations.live-recovery.json",
        ] {
            remove_legacy_artifact(&root.join(name))?;
        }
        remove_legacy_artifact(&root.join("automations"))?;
        self.purge_legacy_recovery()
    }

    /// Drop automation-owned entries from the live recovery sidecar. The plan
    /// is rewritten atomically when ordinary entries remain and removed when
    /// nothing recoverable is left.
    fn purge_legacy_recovery(&self) -> Result<(), String> {
        let path = crate::persistence_live::recovery_path(&self.path);
        let payload = match fs::read(&path) {
            Ok(payload) => payload,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!("Cannot read {}: {error}", path.display()));
            }
        };
        let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&payload) else {
            // Unknown or damaged content is not ours to rewrite; recovery
            // replay reports it through its own validation.
            return Ok(());
        };
        if !sanitize_legacy_recovery(&mut value) {
            return Ok(());
        }
        if legacy_recovery_is_empty(&value) {
            return remove_legacy_artifact(&path);
        }
        let encoded = serde_json::to_vec(&value)
            .map_err(|error| format!("Cannot encode {}: {error}", path.display()))?;
        let temporary = path.with_extension("json.purge-tmp");
        fs::write(&temporary, encoded)
            .map_err(|error| format!("Cannot write {}: {error}", temporary.display()))?;
        fs::rename(&temporary, &path)
            .map_err(|error| format!("Cannot install {}: {error}", path.display()))?;
        if let Some(parent) = path.parent() {
            let _ = fs::File::open(parent).map(|directory| directory.sync_all());
        }
        Ok(())
    }

    fn ensure_parent(&self) -> Result<&Path, String> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut directory = fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(parent).map_err(|error| {
            format!(
                "Cannot create workspace directory {}: {error}",
                parent.display()
            )
        })?;
        Ok(parent)
    }
}

/// Drop legacy entities and fields that no longer exist. Old JSON snapshots may
/// still contain removed project containers, owned research entities and
/// collection keys; those are discarded before deserialization so the file
/// loads cleanly.
pub(crate) fn normalize_removed_entities(mut value: serde_json::Value) -> serde_json::Value {
    let Some(workspace) = value
        .get_mut("workspace")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return value;
    };
    for removed in [
        "automations",
        "automation_occurrences",
        "automation_schema_version",
        "max_concurrent_automations",
    ] {
        workspace.remove(removed);
    }
    let removed_projects: std::collections::BTreeSet<u64> = workspace
        .get("projects")
        .and_then(serde_json::Value::as_array)
        .map(|projects| {
            projects
                .iter()
                .filter(|project| {
                    project
                        .get("kind")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("automation"))
                })
                .filter_map(|project| project.get("id").and_then(serde_json::Value::as_u64))
                .collect()
        })
        .unwrap_or_default();
    if let Some(projects) = workspace
        .get_mut("projects")
        .and_then(serde_json::Value::as_array_mut)
    {
        projects.retain(|project| {
            !project
                .get("id")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|id| removed_projects.contains(&id))
        });
    }
    if let Some(tasks) = workspace
        .get_mut("tasks")
        .and_then(serde_json::Value::as_array_mut)
    {
        tasks.retain(|task| {
            !task.get("automation_id").is_some_and(|id| !id.is_null())
                && !task
                    .get("project_id")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|id| removed_projects.contains(&id))
        });
        for task in tasks {
            crate::domain::normalize_legacy_stage_value(task);
            if let Some(object) = task.as_object_mut() {
                object.remove("automation_id");
            }
        }
    }
    let mut removed_topics = std::collections::BTreeSet::new();
    if let Some(topics) = workspace
        .get_mut("topics")
        .and_then(serde_json::Value::as_array_mut)
    {
        topics.retain(|topic| {
            let owned = topic.get("automation_id").is_some_and(|id| !id.is_null())
                || topic
                    .get("project_id")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|id| removed_projects.contains(&id));
            if owned && let Some(id) = topic.get("id").and_then(serde_json::Value::as_u64) {
                removed_topics.insert(id);
            }
            !owned
        });
        for topic in topics {
            if let Some(object) = topic.as_object_mut() {
                object.remove("automation_id");
            }
        }
    }
    if let Some(requests) = workspace
        .get_mut("research_requests")
        .and_then(serde_json::Value::as_array_mut)
    {
        requests.retain(|request| {
            !request.get("automation_id").is_some_and(|id| !id.is_null())
                && !request
                    .get("project_id")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|id| removed_projects.contains(&id))
                && !request
                    .get("topic_id")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|id| removed_topics.contains(&id))
        });
        for request in requests {
            if let Some(object) = request.as_object_mut() {
                object.remove("automation_id");
            }
        }
    }
    if let Some(runs) = workspace
        .get_mut("runs")
        .and_then(serde_json::Value::as_array_mut)
    {
        runs.retain(|run| {
            let occurrence_owned = run
                .get("automation_occurrence_id")
                .is_some_and(|id| !id.is_null())
                || run.get("occurrence_id").is_some_and(|id| !id.is_null());
            let project_owned = run
                .get("project_plan")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|id| removed_projects.contains(&id));
            !occurrence_owned && !project_owned
        });
        for run in runs {
            if let Some(object) = run.as_object_mut() {
                object.remove("automation_occurrence_id");
                object.remove("occurrence_id");
            }
        }
    }
    for collection in ["publications", "notification_jobs"] {
        if let Some(items) = workspace
            .get_mut(collection)
            .and_then(serde_json::Value::as_array_mut)
        {
            items.retain(|item| {
                !item
                    .get("topic")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|id| removed_topics.contains(&id))
                    && !item.get("occurrence").is_some_and(|value| !value.is_null())
            });
        }
    }
    value
}

/// Remove one legacy path. Directories are deleted recursively, symbolic
/// links are unlinked without following them, and a missing path is a no-op.
fn remove_legacy_artifact(path: &Path) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!("Cannot inspect {}: {error}", path.display()));
        }
    };
    let result = if metadata.file_type().is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|error| {
        format!(
            "Cannot remove legacy automation data {}: {error}",
            path.display()
        )
    })?;
    if let Some(parent) = path.parent() {
        let _ = fs::File::open(parent).map(|directory| directory.sync_all());
    }
    Ok(())
}

/// Metadata fields that belonged to the removed Automation feature. Names are
/// compared after dropping separators and lowercasing so both the durable
/// snake_case form and the serialized variant form are recognized.
fn is_removed_automation_field(field: &str) -> bool {
    let normalized: String = field
        .chars()
        .filter(|character| *character != '_')
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        normalized.as_str(),
        "automations"
            | "automationoccurrences"
            | "occurrencesnapshots"
            | "automationschemaversion"
            | "maxconcurrentautomations"
    )
}

fn is_automation_project(entity: &serde_json::Value) -> bool {
    entity
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|kind| {
            kind.eq_ignore_ascii_case("automation") || kind.eq_ignore_ascii_case("automations")
        })
}

fn references_removed_project(
    entity: &serde_json::Value,
    removed_projects: &std::collections::BTreeSet<u64>,
) -> bool {
    ["project_id", "project_plan"].iter().any(|field| {
        entity
            .get(*field)
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|id| removed_projects.contains(&id))
    })
}

fn is_automation_owned(
    entity: &serde_json::Value,
    removed_projects: &std::collections::BTreeSet<u64>,
) -> bool {
    ["automation_id", "automation_occurrence_id", "occurrence_id"]
        .iter()
        .any(|field| entity.get(*field).is_some_and(|value| !value.is_null()))
        || references_removed_project(entity, removed_projects)
}

fn collect_removed_automation_projects(
    groups: &[serde_json::Value],
) -> std::collections::BTreeSet<u64> {
    let mut ids = std::collections::BTreeSet::new();
    for group in groups {
        let Some(changes) = group.get("changes").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for change in changes {
            let Some(project) = change
                .get("Upsert")
                .and_then(|payload| payload.get("Project"))
            else {
                continue;
            };
            if is_automation_project(project)
                && let Some(id) = project.get("id").and_then(serde_json::Value::as_u64)
            {
                ids.insert(id);
            }
        }
    }
    ids
}

fn is_automation_change(
    change: &serde_json::Value,
    removed_projects: &std::collections::BTreeSet<u64>,
) -> bool {
    if let Some(payload) = change.get("Upsert").and_then(serde_json::Value::as_object) {
        return payload.iter().any(|(table, entity)| {
            (table == "Project" && is_automation_project(entity))
                || is_automation_owned(entity, removed_projects)
        });
    }
    change
        .get("Delete")
        .and_then(|key| key.get("Project"))
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|id| removed_projects.contains(&id))
}

/// Strip automation entries from one metadata delta array. Returns whether
/// anything was removed or rewritten.
fn sanitize_recovery_metadata(
    entries: &mut Vec<serde_json::Value>,
    removed_projects: &std::collections::BTreeSet<u64>,
) -> bool {
    let mut changed = false;
    entries.retain_mut(|entry| {
        let Some(object) = entry.as_object_mut() else {
            return true;
        };
        let Some((field, value)) = object.iter_mut().next() else {
            return true;
        };
        if is_removed_automation_field(field) {
            changed = true;
            return false;
        }
        if let Some(items) = value.as_array_mut() {
            let before = items.len();
            items.retain(|item| !is_automation_owned(item, removed_projects));
            changed |= items.len() != before;
        } else if field == "LastActiveProject"
            && value
                .as_u64()
                .is_some_and(|id| removed_projects.contains(&id))
        {
            *value = serde_json::Value::Null;
            changed = true;
        }
        true
    });
    changed
}

/// Sanitize an emergency recovery plan in place. Returns whether automation
/// data was found and removed.
fn sanitize_legacy_recovery(value: &mut serde_json::Value) -> bool {
    let Some(groups) = value
        .get_mut("groups")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return false;
    };
    let removed_projects = collect_removed_automation_projects(groups.as_slice());
    let mut changed = false;
    for group in groups.iter_mut() {
        let Some(object) = group.as_object_mut() else {
            continue;
        };
        if let Some(changes) = object
            .get_mut("changes")
            .and_then(serde_json::Value::as_array_mut)
        {
            let before = changes.len();
            changes.retain(|change| !is_automation_change(change, &removed_projects));
            changed |= changes.len() != before;
        }
        if let Some(metadata) = object
            .get_mut("metadata")
            .and_then(serde_json::Value::as_array_mut)
        {
            changed |= sanitize_recovery_metadata(metadata, &removed_projects);
        }
    }
    changed
}

fn legacy_recovery_is_empty(value: &serde_json::Value) -> bool {
    value
        .get("groups")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|groups| {
            groups.iter().all(|group| {
                ["changes", "metadata"].iter().all(|field| {
                    group
                        .get(*field)
                        .and_then(serde_json::Value::as_array)
                        .is_none_or(|items| items.is_empty())
                })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Stage;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "task-manager-storage-{}-{}",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&directory).unwrap();
            Self(directory)
        }
        fn storage(&self) -> Storage {
            Storage::new(self.0.join("data/workspace.json"))
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sqlite_migrates_legacy_without_modifying_backup_and_reopens() {
        let directory = TestDirectory::new();
        let legacy = directory.storage();
        let mut original = Store::mock();
        original.simulate_run(1).unwrap();
        original.add_comment(1, "migration survives").unwrap();
        legacy.save(&original).unwrap();
        let backup = fs::read(legacy.path()).unwrap();
        let database = Storage::new(legacy.path().with_extension("sqlite3"));
        assert_eq!(database.load().unwrap(), Some(original.clone()));
        assert_eq!(fs::read(legacy.path()).unwrap(), backup);
        original.set_stage(1, Stage::Done).unwrap();
        database.save(&original).unwrap();
        assert_eq!(
            Storage::new(database.path().into()).load().unwrap(),
            Some(original)
        );
        assert_eq!(fs::read(legacy.path()).unwrap(), backup);
        let db = rusqlite::Connection::open(database.path()).unwrap();
        assert_eq!(
            db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    #[test]
    fn sqlite_topics_open_legacy_schema_and_roundtrip_membership() {
        let directory = TestDirectory::new();
        let database = Storage::new(directory.0.join("workspace.sqlite3"));
        let mut original = Store::empty();
        let goal = original
            .create_research_goal("Quarterly review".into(), "Analyze earnings".into(), 1)
            .unwrap();
        original.normalize_topics();
        database.save(&original).unwrap();
        let db = rusqlite::Connection::open(database.path()).unwrap();
        db.execute(
            "UPDATE workspace SET payload=json_remove(payload, '$.topics')",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE tasks SET payload=json_remove(payload, '$.topic_id')",
            [],
        )
        .unwrap();
        drop(db);
        let mut loaded = database.load().unwrap().unwrap();
        assert_eq!(loaded, original);
        let topic = loaded.create_topic(1, "Company research").unwrap();
        loaded.set_goal_topic(goal, Some(topic)).unwrap();
        loaded.set_topic_archived(topic, true).unwrap();
        database.save(&loaded).unwrap();
        assert_eq!(database.load().unwrap(), Some(loaded));
    }

    #[test]
    fn sqlite_failed_write_rolls_back_all_tables() {
        let directory = TestDirectory::new();
        let database = Storage::new(directory.0.join("workspace.sqlite3"));
        let original = Store::mock();
        database.save(&original).unwrap();
        let db = rusqlite::Connection::open(database.path()).unwrap();
        db.execute_batch("CREATE TRIGGER reject_projects BEFORE INSERT ON projects BEGIN SELECT RAISE(ABORT, 'test failure'); END;").unwrap();
        drop(db);
        let mut changed = original.clone();
        changed.task_mut(1).unwrap().title = "must not persist".into();
        assert!(database.save(&changed).is_err());
        assert_eq!(database.load().unwrap(), Some(original));
    }

    #[test]
    fn sqlite_rejects_corrupt_legacy_and_future_database_without_overwriting() {
        let directory = TestDirectory::new();
        let legacy = directory.storage();
        fs::create_dir_all(legacy.path().parent().unwrap()).unwrap();
        fs::write(legacy.path(), "broken json").unwrap();
        let database = Storage::new(legacy.path().with_extension("sqlite3"));
        assert!(database.load().is_err());
        assert!(!database.path().exists());
        fs::remove_file(legacy.path()).unwrap();
        database.save(&Store::empty()).unwrap();
        let db = rusqlite::Connection::open(database.path()).unwrap();
        db.pragma_update(None, "user_version", 999).unwrap();
        drop(db);
        let before = fs::read(database.path()).unwrap();
        assert!(database.load().is_err());
        assert!(database.save(&Store::empty()).is_err());
        assert_eq!(fs::read(database.path()).unwrap(), before);
    }

    #[test]
    fn round_trip_preserves_tasks_stage_policies_and_run_history() {
        let directory = TestDirectory::new();
        let storage = directory.storage();
        let mut workspace = Store::mock();
        workspace.set_default_model("test/global".into());
        workspace.task_mut(1).unwrap().title = "持久化任务".into();
        let policy = workspace.policy_mut(Stage::Review).unwrap();
        policy.agent = "OpenCode".into();
        policy.model = "provider/review-model".into();
        workspace.set_stage(1, Stage::Review).unwrap();
        workspace.simulate_run(1).unwrap();
        storage.save(&workspace).unwrap();
        assert_eq!(
            Storage::new(storage.path().into()).load().unwrap(),
            Some(workspace.clone())
        );
        workspace.add_comment(1, "Saved after reopening").unwrap();
        storage.save(&workspace).unwrap();
        assert_eq!(storage.load().unwrap(), Some(workspace));
        assert_eq!(
            fs::read_dir(storage.path().parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }

    fn write_legacy_workspace(storage: &Storage, store: &Store, version: u32) {
        let mut data = serde_json::json!({"version": version, "workspace": store});
        data["workspace"]
            .as_object_mut()
            .unwrap()
            .remove("default_model");
        fs::create_dir_all(storage.path().parent().unwrap()).unwrap();
        fs::write(storage.path(), serde_json::to_vec(&data).unwrap()).unwrap();
    }

    #[test]
    fn uniform_legacy_models_migrate_without_changing_requests_or_manual_overrides() {
        let directory = TestDirectory::new();
        let storage = directory.storage();
        let mut old = Store::mock();
        let common = "tencent-token-plan/deepseek/deepseek-flash";
        old.research_config_mut().models = std::array::from_fn(|_| common.into());
        old.policy_mut(Stage::ALL[0]).unwrap().agent = "OpenCode".into();
        old.policy_mut(Stage::ALL[0]).unwrap().model = common.into();
        old.policy_mut(Stage::ALL[1]).unwrap().agent = "OpenCode".into();
        old.policy_mut(Stage::ALL[1]).unwrap().model = "test/intentional-override".into();
        old.policy_mut(Stage::ALL[2]).unwrap().agent = "Manual".into();
        old.policy_mut(Stage::ALL[2]).unwrap().model = common.into();
        old.project_at_mut(0).unwrap().directory = "/tmp".into();
        let stage0 = old.policies()[0].stage;
        old.set_stage(1, stage0).unwrap();
        old.simulate_run(1).unwrap();
        write_legacy_workspace(&storage, &old, 3);
        let before_bytes = fs::read(storage.path()).unwrap();
        let restored = storage.load().unwrap().unwrap();
        let mut expected = old.clone();
        expected.set_default_model(common.into());
        expected.research_config_mut().models = Default::default();
        expected.policy_mut(Stage::ALL[0]).unwrap().model.clear();
        assert_eq!(restored, expected);
        assert!(restored.prepare_run(1).is_err());
        assert_eq!(restored.tasks(), old.tasks());
        assert_eq!(restored.runs(), old.runs());
        assert_eq!(fs::read(storage.path()).unwrap(), before_bytes);
        assert_eq!(storage.load().unwrap(), Some(expected.clone()));
        storage.save(&restored).unwrap();
        assert_eq!(storage.load().unwrap(), Some(expected));
        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        assert_eq!(data["version"], 5);
    }

    #[test]
    fn mixed_invalid_and_current_model_settings_remain_explicit() {
        let directory = TestDirectory::new();
        let storage = directory.storage();
        for models in [
            ["test/a", "test/b", "test/a", "test/a"],
            ["test/a", "", "test/a", "test/a"],
            ["invalid"; 4],
            [""; 4],
        ] {
            let mut old = Store::mock();
            old.research_config_mut().models = models.map(String::from);
            write_legacy_workspace(&storage, &old, 3);
            assert_eq!(storage.load().unwrap(), Some(old));
        }
        let mut current = Store::mock();
        current.research_config_mut().models = std::array::from_fn(|_| "test/explicit".into());
        storage.save(&current).unwrap();
        assert_eq!(storage.load().unwrap(), Some(current));
    }

    #[test]
    fn missing_file_is_new_workspace_without_creating_a_file() {
        let directory = TestDirectory::new();
        let storage = directory.storage();
        assert_eq!(storage.load().unwrap(), None);
        assert!(!storage.path().exists());
    }

    #[test]
    fn reviewed_demo_cleanup_backs_up_exact_bytes_and_keeps_real_data() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let _lock = storage.acquire_lock().unwrap();
        let mut store = Store::mock();
        store.push_project(crate::domain::Project {
            id: 3,
            name: "Real research".into(),
            key: "RES".into(),
            directory: "/tmp/research".into(),
            research_brief: String::new(),
            kind: crate::domain::ProjectKind::User,
        });
        let real_id = store
            .create_research_goal("Research".into(), "Real goal".into(), 3)
            .unwrap();
        store.policy_mut(Stage::ALL[0]).unwrap().model = "user/configured-model".into();
        storage.save(&store).unwrap();
        let original_bytes = fs::read(storage.path()).unwrap();
        let real_task = store.task(real_id).unwrap().clone();
        let next_id = store.next_id();
        let backup = storage
            .remove_reviewed_demo(&mut store, &(1..=22).collect::<Vec<_>>())
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(backup).unwrap(), original_bytes);
        assert_eq!(store.tasks(), &[real_task][..]);
        assert_eq!(store.projects().len(), 1);
        assert_eq!(store.project_at_mut(0).unwrap().id, 3);
        assert_eq!(store.next_id(), next_id);
        assert_eq!(store.policies()[0].model, "user/configured-model");
        // Loading upgrades approval metadata, while cleanup itself preserves the real task exactly.
        let mut expected_loaded = store.clone();
        expected_loaded.normalize_topics();
        let loaded = storage.load().unwrap().unwrap();
        assert_eq!(loaded, expected_loaded);
        assert_eq!(
            loaded.task(real_id).unwrap().stage,
            store.task(real_id).unwrap().stage
        );
        assert!(loaded.goal_execution_approved(real_id));
        assert_eq!(
            storage
                .remove_reviewed_demo(&mut store, &(1..=22).collect::<Vec<_>>())
                .unwrap(),
            None
        );
    }

    #[test]
    fn reviewed_demo_cleanup_rejects_real_runs_and_retained_dependencies_atomically() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let _lock = storage.acquire_lock().unwrap();
        let mut store = Store::mock();
        storage.save(&store).unwrap();
        let original = store.clone();
        assert!(storage.remove_reviewed_demo(&mut store, &[1]).is_err());
        assert_eq!(store, original);
        store.simulate_run(10).unwrap();
        let before = store.clone();
        assert!(storage.remove_reviewed_demo(&mut store, &[10]).is_err());
        assert_eq!(store, before);
        store.task_mut(12).unwrap().title = "User edited title".into();
        let before = store.clone();
        assert!(storage.remove_reviewed_demo(&mut store, &[12]).is_err());
        assert_eq!(store, before);
        assert_eq!(storage.load().unwrap(), Some(original));
    }

    #[test]
    fn version_four_workspaces_drop_removed_data_and_are_rewritten_as_five() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let store = Store::mock();
        storage.save(&store).unwrap();
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        data["version"] = serde_json::json!(4);
        let workspace = data["workspace"].as_object_mut().unwrap();
        workspace.insert(
            "automations".into(),
            serde_json::json!([{ "id": 900, "project_id": 900, "name": "Old" }]),
        );
        workspace.insert(
            "automation_occurrences".into(),
            serde_json::json!([{ "id": 901, "automation_id": 900 }]),
        );
        workspace.insert("automation_schema_version".into(), serde_json::json!(1));
        workspace.insert("max_concurrent_automations".into(), serde_json::json!(2));
        workspace["projects"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": 900, "name": "Automations", "key": "AUTO900",
                "directory": "/tmp/automations", "research_brief": "", "kind": "automation"
            }));
        workspace["tasks"].as_array_mut().unwrap().push(serde_json::json!({
            "id": 902, "created_at": "", "automation_id": 900, "title": "removed",
            "description": "", "project_id": 900, "topic_id": null, "approved_plan": null,
            "stage": "Backlog", "labels": [], "due_date": "", "parent_id": null,
            "comments": [], "activity": [], "archived": false, "attachments": [], "research": null
        }));
        workspace["runs"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": 903, "task_id": 902, "automation_occurrence_id": 901,
                "task_title": "removed", "directory": "", "prompt": "", "started_at": "",
                "queued_at": "", "status": "Succeeded", "agent": "OpenCode",
                "model": "fixture/model", "stage": "InProgress", "logs": [], "output": ""
            }));
        fs::write(storage.path(), serde_json::to_vec(&data).unwrap()).unwrap();
        let loaded = storage.load().unwrap().unwrap();
        assert!(loaded.projects().iter().all(|project| project.id != 900));
        assert!(loaded.tasks().iter().all(|task| task.id != 902));
        assert!(loaded.runs().iter().all(|run| run.id != 903));
        assert_eq!(loaded.tasks().len(), store.tasks().len());
        assert_eq!(loaded.runs().len(), store.runs().len());
        storage.save(&loaded).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        assert_eq!(saved["version"], 5);
        assert!(saved["workspace"].get("automations").is_none());
        assert!(
            saved["workspace"]["projects"]
                .as_array()
                .unwrap()
                .iter()
                .all(|project| project["kind"] != "automation")
        );
        // Unknown newer file versions are refused without rewriting.
        let mut future = saved;
        future["version"] = serde_json::json!(6);
        fs::write(storage.path(), serde_json::to_vec(&future).unwrap()).unwrap();
        let bytes = fs::read(storage.path()).unwrap();
        assert!(storage.load().is_err());
        assert!(storage.save(&loaded).is_err());
        assert_eq!(fs::read(storage.path()).unwrap(), bytes);
    }

    #[test]
    fn opening_a_workspace_removes_legacy_automation_artifacts() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let root = storage.workspace_root().to_path_buf();
        fs::create_dir_all(root.join("automations/automation-project")).unwrap();
        fs::create_dir_all(root.join("projects/project-1")).unwrap();
        fs::write(
            root.join("automations/automation-project/report.md"),
            "stale automation report",
        )
        .unwrap();
        fs::write(root.join("projects/project-1/research.md"), "kept research").unwrap();
        for name in [
            "automations.sqlite3",
            "automations.sqlite3-wal",
            "automations.sqlite3-shm",
        ] {
            fs::write(root.join(name), "stale automation database").unwrap();
        }

        let recovery = crate::persistence_live::recovery_path(storage.path());
        let plan = serde_json::json!({
            "snapshot_id": "snapshot-1",
            "incarnation": 7,
            "durable_generation": 2,
            "groups": [{
                "generation": 2,
                "intent_hash": "intent-2",
                "changes": [
                    {"Upsert": {"Project": {
                        "id": 900, "name": "Automations", "key": "AUTO900",
                        "directory": "/tmp/automations", "kind": "automation"
                    }}},
                    {"Upsert": {"Project": {
                        "id": 1, "name": "Research", "key": "RES1",
                        "directory": "/tmp/research", "kind": "user"
                    }}},
                    {"Upsert": {"Task": {"id": 5, "project_id": 1, "title": "Keep me"}}},
                    {"Upsert": {"Task": {"id": 6, "project_id": 900, "title": "Remove me"}}}
                ],
                "metadata": [
                    {"MaxConcurrentAutomations": 2},
                    {"NextId": 12}
                ],
                "effects": []
            }]
        });
        fs::write(&recovery, serde_json::to_vec(&plan).unwrap()).unwrap();

        // Opening a workspace acquires the lock and runs the upgrade/open
        // preparation that startup performs before any data is read.
        let _lock = storage.acquire_lock().unwrap();
        storage.upgrade_paths(|_| {}).unwrap();

        for path in [
            root.join("automations.sqlite3"),
            root.join("automations.sqlite3-wal"),
            root.join("automations.sqlite3-shm"),
            root.join("automations"),
        ] {
            assert!(!path.exists(), "{} survived workspace open", path.display());
        }
        assert_eq!(
            fs::read_to_string(root.join("projects/project-1/research.md")).unwrap(),
            "kept research"
        );

        let sanitized: serde_json::Value =
            serde_json::from_slice(&fs::read(&recovery).unwrap()).unwrap();
        let groups = sanitized["groups"].as_array().unwrap();
        let changes = groups[0]["changes"].as_array().unwrap();
        assert_eq!(changes.len(), 2);
        assert!(
            changes
                .iter()
                .all(|change| change["Upsert"]["Task"]["project_id"] != 900)
        );
        assert!(
            !serde_json::Value::Array(changes.clone())
                .to_string()
                .contains("automation")
        );
        let metadata = groups[0]["metadata"].as_array().unwrap();
        assert_eq!(metadata, &[serde_json::json!({"NextId": 12})]);

        // A recovery plan that only held automation data is retired entirely.
        fs::write(
            &recovery,
            serde_json::to_vec(&serde_json::json!({
                "snapshot_id": "snapshot-2",
                "incarnation": 7,
                "durable_generation": 2,
                "groups": [{
                    "generation": 3,
                    "intent_hash": "intent-3",
                    "changes": [{"Upsert": {"Project": {
                        "id": 901, "name": "Automations", "key": "AUTO901",
                        "directory": "/tmp/automations", "kind": "automation"
                    }}}],
                    "metadata": [{"Automations": []}],
                    "effects": []
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        storage.purge_legacy_automation_artifacts().unwrap();
        assert!(!recovery.exists());
    }

    #[test]
    fn older_workspaces_default_to_light_without_losing_configuration() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let store = Store::empty();
        storage.save(&store).unwrap();
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        data["workspace"]
            .as_object_mut()
            .unwrap()
            .remove("appearance");
        fs::write(storage.path(), serde_json::to_vec(&data).unwrap()).unwrap();
        assert_eq!(storage.load().unwrap(), Some(store));
    }

    #[test]
    fn liquid_glass_round_trips_and_older_workspaces_default_off() {
        let directory = TestDirectory::new();
        let storage = directory.storage();
        let mut store = Store::empty();
        store.set_liquid_glass(true);
        storage.save(&store).unwrap();
        assert!(storage.load().unwrap().unwrap().liquid_glass());
        let mut data: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        data["workspace"]
            .as_object_mut()
            .unwrap()
            .remove("liquid_glass");
        fs::write(storage.path(), serde_json::to_vec(&data).unwrap()).unwrap();
        assert!(!storage.load().unwrap().unwrap().liquid_glass());
    }

    #[test]
    fn workspace_lock_excludes_a_second_instance_until_released() {
        let directory = TestDirectory::new();
        let first = directory.storage();
        let second = directory.storage();
        let lock = first.acquire_lock().unwrap();
        let lock_path = first.path().parent().unwrap().join("workspace.lock");
        assert_eq!(
            fs::read_to_string(&lock_path).unwrap().trim(),
            std::process::id().to_string()
        );
        assert_eq!(parse_lock_pid("4242\n", std::process::id()), Some(4242));
        assert_eq!(
            parse_lock_pid(&std::process::id().to_string(), std::process::id()),
            None
        );
        let error = second.acquire_lock().unwrap_err();
        assert!(error.contains("Another app instance"));
        drop(lock);
        assert_eq!(second.active_lock_holder_pid(), None);
        // Concurrent process tests may briefly inherit descriptors between fork and exec.
        // The close-on-exec descriptor is released before the spawned program runs.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let _next_lock = loop {
            match second.acquire_lock() {
                Ok(lock) => break lock,
                Err(error) => {
                    assert!(std::time::Instant::now() < deadline, "{error}");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        };
        assert!(
            first
                .path()
                .parent()
                .unwrap()
                .join("workspace.lock")
                .is_file()
        );
        assert!(!first.path().exists());
    }

    #[test]
    fn corrupted_and_unknown_version_files_are_preserved() {
        let directory = TestDirectory::new();
        let storage = directory.storage();
        fs::create_dir_all(storage.path().parent().unwrap()).unwrap();
        for bytes in [
            b"not valid JSON".as_slice(),
            br#"{"version":99,"workspace":{}}"#,
            br#"{"version":1,"workspace":{}}"#,
            br#"{"workspace":{}}"#,
        ] {
            fs::write(storage.path(), bytes).unwrap();
            assert!(storage.load().is_err());
            assert!(storage.save(&Store::mock()).is_err());
            assert_eq!(fs::read(storage.path()).unwrap(), bytes);
        }
    }

    #[cfg(unix)]
    #[test]
    fn workspace_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let directory = TestDirectory::new();
        let storage = directory.storage();
        let _lock = storage.acquire_lock().unwrap();
        storage.save(&Store::mock()).unwrap();
        assert_eq!(
            fs::metadata(storage.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(storage.path().parent().unwrap().join("workspace.lock"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[test]
    fn upgrades_v1_without_losing_tasks_and_defaults_new_research_fields() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let original = Store::mock();
        storage.save(&original).unwrap();
        let mut file: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        file["version"] = serde_json::json!(1);
        file["workspace"]
            .as_object_mut()
            .unwrap()
            .remove("research_config");
        for task in file["workspace"]["tasks"].as_array_mut().unwrap() {
            task.as_object_mut().unwrap().remove("research");
            task.as_object_mut().unwrap().remove("attachments");
        }
        fs::write(storage.path(), serde_json::to_vec(&file).unwrap()).unwrap();
        let loaded = storage.load().unwrap().unwrap();
        assert_eq!(loaded, original);
        storage.save(&loaded).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        assert_eq!(saved["version"], 5);
    }
    #[test]
    fn upgrades_v2_with_existing_research_approved_and_project_fields_defaulted() {
        let dir = TestDirectory::new();
        let storage = dir.storage();
        let mut original = Store::empty();
        let goal = original
            .create_research_goal("Existing research".into(), "Scope".into(), 1)
            .unwrap();
        let mut file = serde_json::json!({"version":2,"workspace":original});
        file["workspace"]["projects"][0]
            .as_object_mut()
            .unwrap()
            .remove("research_brief");
        file["workspace"]["tasks"][0]["research"]
            .as_object_mut()
            .unwrap()
            .remove("requires_approval");
        file["workspace"]["tasks"][0]
            .as_object_mut()
            .unwrap()
            .remove("approved_plan");
        fs::create_dir_all(storage.path().parent().unwrap()).unwrap();
        let original_bytes = serde_json::to_vec(&file).unwrap();
        fs::write(storage.path(), &original_bytes).unwrap();
        let loaded = storage.load().unwrap().unwrap();
        original.normalize_topics();
        assert_eq!(loaded, original);
        assert_eq!(
            fs::read(storage.path()).unwrap(),
            original_bytes,
            "Loading must not rewrite the legacy source"
        );
        assert!(
            loaded
                .task(goal)
                .unwrap()
                .research
                .as_ref()
                .unwrap()
                .requires_approval
        );
        assert!(loaded.task(goal).unwrap().approved_plan.is_some());
        assert!(!loaded.research_pending_approval(goal));
        storage.save(&loaded).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(storage.path()).unwrap()).unwrap();
        assert_eq!(
            saved["version"], 5,
            "Older binaries must refuse to drop approval gates and the global model"
        );
    }
}

//! Authoritative in-memory Research store, SQLite v4 writer, and live scheduler.

use crate::{
    attachments::AttachmentBackend,
    bootstrap,
    config::ServerConfig,
    error::ApiError,
    events::EventsHub,
    storage::{self, Persistence},
};
use agent_runtime::{
    notification as notification_runtime, opencode, report_publish as publish_runtime,
    research_runtime::{ActiveRun, ResearchRuntime, ResearchSink},
    search,
};
use planning_core::{
    domain::{AgentRun, Project, ProjectKind, REMOTE_ID_EPOCH_MS, Stage, Store},
    persistence_journal::{ChangeJournal, EntityChange, EntityPayload, JournalError},
    report_publish::Publication,
    request_planning::is_understanding_run,
    research::{self, GoalExecutionState, GoalPauseReason, ResearchKind},
    research_prompt::{CollectionRuntime, ResearchPromptContext, append_collection_prompt},
    scheduler::MAX_CONCURRENT_RUNS,
    server_protocol::{
        CommandResponse, HealthResponse, RunBodyResponse, ServerCapabilities, SettingsUpdate,
        StorePatched,
    },
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const PUBLISHING_STATES: [&str; 7] = [
    "Publishing",
    "Generating HTML",
    "Fetching repository",
    "Preparing report commit",
    "Checking outgoing history",
    "Pushing to GitHub",
    "Pushed · verifying live page",
];

/// Deferred side effect. The server worker releases the engine lock before
/// running git publishing or notification delivery.
#[derive(Clone, Debug)]
pub enum SideEffect {
    Publish(Publication),
    Notify(String),
}

#[derive(Clone, Debug)]
pub struct ProjectMutation {
    pub name: Option<String>,
    pub directory: Option<String>,
    pub research_brief: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TopicMutation {
    pub name: Option<String>,
    pub archived: Option<bool>,
}

pub struct Engine {
    store: Store,
    persistence: Persistence,
    journal: ChangeJournal,
    workspace: u64,
    server_rev: u64,
    config: ServerConfig,
    attachments: Arc<AttachmentBackend>,
    active_runs: Vec<ActiveRun>,
    queued_runs: Vec<(u64, Vec<PathBuf>)>,
    run_tasks: HashMap<u64, u64>,
    publication_scan: bool,
    /// Bootstrap bytes cached by `(server_rev, capabilities)` so a capability
    /// change that does not move the revision (for example installing an agent
    /// or enabling publishing) is reflected on the next bootstrap request.
    bootstrap_cache: Option<(u64, ServerCapabilities, bytes::Bytes, bytes::Bytes)>,
}

struct ServerSink<'a> {
    hub: &'a EventsHub,
    tasks: &'a HashMap<u64, u64>,
}

impl ResearchSink for ServerSink<'_> {
    fn run_completed(&mut self, _run_id: u64) {}
    fn browser_paused(&mut self, message: &str) {
        tracing::warn!(message, "research browser paused");
    }
    fn run_text(&mut self, run_id: u64, chunk: &str) {
        let task_id = self.tasks.get(&run_id).copied().unwrap_or(0);
        self.hub.stream_text(run_id, task_id, chunk);
    }
    fn run_diagnostic(&mut self, run_id: u64, line: &str) {
        self.hub.diagnostic(run_id, line);
    }
}

impl Engine {
    pub fn boot(
        config: ServerConfig,
        hub: &EventsHub,
        attachments: Arc<AttachmentBackend>,
    ) -> Result<Self, ApiError> {
        fs::create_dir_all(&config.data_dir).map_err(|error| {
            ApiError::internal(format!("Cannot create data directory: {error}"))
        })?;
        let data_dir = config.data_dir.canonicalize().map_err(|error| {
            ApiError::internal(format!("Cannot resolve data directory: {error}"))
        })?;
        let mut config = config;
        config.data_dir = data_dir.clone();
        for directory in [
            config.attachments_dir(),
            config.workspaces_dir(),
            config.report_git_dir(),
            data_dir.join("session-leases"),
            data_dir.join("run-events"),
        ] {
            fs::create_dir_all(&directory).map_err(|error| {
                ApiError::internal(format!("Cannot create {}: {error}", directory.display()))
            })?;
        }

        let booted = storage::boot(&config, &data_dir).map_err(ApiError::internal)?;
        let mut store = booted.store;
        store.strip_automation_data();
        planning_core::persistence_live::normalize_loaded(&mut store)
            .map_err(ApiError::internal)?;
        store.set_remote_device_id(config.cloudflare.device_id, REMOTE_ID_EPOCH_MS);
        apply_server_settings(&mut store, &config);
        ensure_project_directories(&mut store, &config);
        // A replacement server starts with an empty local disk. Recreate
        // only directories the server itself manages; user-supplied
        // external paths are never created here.
        restore_managed_project_directories(&store, &config);

        let now = chrono::Utc::now().timestamp();
        store.recover_interrupted_runs();
        store.settle_active_goals_on_startup();
        store.reconcile_goal_approvals();
        recover_publications(&mut store);
        store.recover_notification_jobs(now);

        let workspace = booted.workspace;
        let durable = booted.rev;
        let mut engine = Self {
            store,
            persistence: booted.persistence,
            journal: ChangeJournal::resume(workspace, durable),
            workspace,
            server_rev: durable,
            config,
            attachments,
            active_runs: vec![],
            queued_runs: vec![],
            run_tasks: HashMap::new(),
            publication_scan: true,
            bootstrap_cache: None,
        };
        engine.commit(hub)?;
        if let Err(error) = storage::write_server_snapshot(
            &engine.config.data_dir,
            engine.server_rev,
            &engine.store,
        ) {
            tracing::warn!(%error, "cannot write startup server snapshot");
        }
        hub.set_revision(engine.server_rev);
        Ok(engine)
    }

    pub fn current_rev(&self) -> u64 {
        self.server_rev
    }

    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn health(&self) -> HealthResponse {
        HealthResponse {
            ok: true,
            version: env!("CARGO_PKG_VERSION").into(),
            server_rev: self.server_rev,
            browser_enabled: false,
            active_runs: self.active_runs.len(),
        }
    }

    pub fn capabilities(&self) -> ServerCapabilities {
        ServerCapabilities {
            browser_enabled: false,
            opencode_available: is_executable(&self.config.opencode_path),
            codex_available: is_executable(&self.config.codex_path),
            search_gateway_configured: search::gateway_ready(),
            publishing_configured: publish_runtime::validate_config(self.store.report_publishing())
                .is_ok()
                && !self.store.report_publishing().repository.trim().is_empty(),
            notifications_configured: notification_runtime::load_credentials().is_ok(),
            telegram_enabled: self.config.telegram.enabled,
        }
    }

    pub fn bootstrap_bytes(&mut self, accept_gzip: bool) -> (bytes::Bytes, bool) {
        let mut capabilities = self.capabilities();
        capabilities.browser_enabled = false;
        if let Some((rev, cached_capabilities, raw, gz)) = &self.bootstrap_cache
            && *rev == self.server_rev
            && *cached_capabilities == capabilities
        {
            if accept_gzip && !gz.is_empty() {
                return (gz.clone(), true);
            }
            return (raw.clone(), false);
        }
        let raw = bootstrap::response_bytes(&self.store, self.server_rev, &capabilities);
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::with_capacity(raw.len() / 4), flate2::Compression::fast());
        let gz = if std::io::Write::write_all(&mut encoder, &raw).is_ok()
            && let Ok(compressed) = encoder.finish()
        {
            bytes::Bytes::from(compressed)
        } else {
            bytes::Bytes::new()
        };
        let out = if accept_gzip && !gz.is_empty() {
            (gz.clone(), true)
        } else {
            (raw.clone(), false)
        };
        self.bootstrap_cache = Some((self.server_rev, capabilities, raw, gz));
        out
    }

    pub fn bootstrap_result(&self) -> planning_core::server_protocol::BootstrapResponse {
        let mut capabilities = self.capabilities();
        capabilities.browser_enabled = false;
        planning_core::server_protocol::BootstrapResponse {
            server_rev: self.server_rev,
            snapshot: bootstrap::snapshot_json(&self.store),
            server_capabilities: capabilities,
        }
    }

    pub fn run_body(&self, run_id: u64) -> Result<RunBodyResponse, ApiError> {
        let local = self.local_run_body(run_id)?;
        if local.output.is_some() {
            return Ok(local);
        }
        let output = self.persistence.body(run_id).map_err(ApiError::internal)?;
        Ok(RunBodyResponse { run_id, output })
    }

    /// Read whatever is already in memory without touching Cloudflare. The HTTP
    /// route uses this to release the engine lock before a remote body fetch.
    pub fn local_run_body(&self, run_id: u64) -> Result<RunBodyResponse, ApiError> {
        let run = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .ok_or_else(|| ApiError::not_found("Run not found."))?;
        let output = (!run.output.trim().is_empty()).then(|| run.output.clone());
        Ok(RunBodyResponse { run_id, output })
    }

    // ------------------------------------------------------------------
    // Persistence
    // ------------------------------------------------------------------

    fn commit(&mut self, hub: &EventsHub) -> Result<u64, ApiError> {
        if !self.store.has_tracked_changes() {
            return Ok(self.server_rev);
        }
        let delta = self.store.drain_store_delta().map_err(ApiError::internal)?;
        let group = match self.journal.stage_with_metadata(
            delta.changes.clone(),
            delta.metadata.clone(),
            vec![],
        ) {
            Ok(group) => group,
            Err(JournalError::EmptyGroup) => return Ok(self.server_rev),
            Err(error) => {
                return Err(ApiError::internal(format!(
                    "Cannot stage commit: {error:?}"
                )));
            }
        };
        let revision = group.generation();
        let server_rev = match self.persistence.commit(&group) {
            Ok(server_rev) => server_rev,
            Err(error) => {
                let durable = self.persistence.durable_rev();
                self.journal = ChangeJournal::resume(self.workspace, durable);
                self.server_rev = durable;
                return Err(ApiError::internal(format!(
                    "Cannot commit workspace revision {revision}: {error}"
                )));
            }
        };
        self.store.retire_store_delta(&delta);
        // D1 assigns the authoritative revision. Adopt it so Engine, the
        // event ring, and bootstrap never trail the durable Cloudflare state.
        self.server_rev = server_rev;
        self.journal = ChangeJournal::resume(self.workspace, server_rev);

        let mut upserts = Vec::new();
        let mut deletions = Vec::new();
        for change in &delta.changes {
            match change {
                EntityChange::Upsert(payload) => upserts.push(payload.clone()),
                EntityChange::Delete(key) => deletions.push(*key),
                EntityChange::EnsureResearchRequest(request) => {
                    upserts.push(EntityPayload::ResearchRequest(request.clone()))
                }
                EntityChange::PlanRequestMapping { request_id, .. } => {
                    if let Some(request) = self
                        .store
                        .research_requests()
                        .iter()
                        .find(|request| request.id == *request_id)
                    {
                        upserts.push(EntityPayload::ResearchRequest(request.clone()));
                    }
                }
            }
        }
        if let Err(error) =
            storage::write_server_snapshot(&self.config.data_dir, self.server_rev, &self.store)
        {
            tracing::warn!(%error, "cannot refresh warm server snapshot");
        }
        hub.publish_patch(StorePatched {
            server_rev: self.server_rev,
            upserts,
            deletions,
            meta: delta.metadata,
        });
        Ok(self.server_rev)
    }

    fn transactional<T>(
        &mut self,
        hub: &EventsHub,
        apply: impl FnOnce(&mut Store) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let backup = self.store.clone();
        let value = match apply(&mut self.store) {
            Ok(value) => value,
            Err(error) => {
                self.store = backup;
                self.bootstrap_cache = None;
                return Err(error);
            }
        };
        match self.commit(hub) {
            Ok(_) => Ok(value),
            Err(error) => {
                self.store = backup;
                self.bootstrap_cache = None;
                Err(error)
            }
        }
    }

    fn push_run_transactional(
        &mut self,
        hub: &EventsHub,
        run: AgentRun,
        mutate: impl FnOnce(&mut Store),
    ) -> Result<u64, ApiError> {
        let run_id = run.id;
        let backup = self.store.clone();
        self.store.push_run(run);
        mutate(&mut self.store);
        match self.commit(hub) {
            Ok(_) => Ok(run_id),
            Err(error) => {
                self.store = backup;
                self.bootstrap_cache = None;
                Err(error)
            }
        }
    }

    // ------------------------------------------------------------------
    // Projects and topics
    // ------------------------------------------------------------------

    pub fn create_project(
        &mut self,
        hub: &EventsHub,
        name: String,
        directory: Option<String>,
    ) -> Result<(u64, String), ApiError> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(ApiError::invalid("Enter a project name."));
        }
        let id = self
            .store
            .allocate_project_id()
            .map_err(ApiError::internal)?;
        let directory = match directory.map(|value| value.trim().to_string()) {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(&value);
                if !path.is_absolute() {
                    return Err(ApiError::invalid("Project directory must be absolute."));
                }
                fs::create_dir_all(&path).map_err(|error| {
                    ApiError::invalid(format!("Cannot create project directory: {error}"))
                })?;
                path
            }
            _ => self.config.project_directory(id),
        };
        fs::create_dir_all(&directory).map_err(|error| {
            ApiError::internal(format!("Cannot create project directory: {error}"))
        })?;
        let text = directory.to_string_lossy().into_owned();
        self.transactional(hub, |store| {
            store.push_project(Project {
                id,
                name,
                key: "RESEARCH".into(),
                directory: text.clone(),
                research_brief: String::new(),
                kind: ProjectKind::User,
            });
            Ok(())
        })?;
        Ok((id, text))
    }

    pub fn patch_project(
        &mut self,
        hub: &EventsHub,
        id: u64,
        change: ProjectMutation,
    ) -> Result<(), ApiError> {
        self.transactional(hub, |store| {
            let project = store
                .project(id)
                .ok_or_else(|| ApiError::not_found("Project not found."))?;
            if project.kind != ProjectKind::User {
                return Err(ApiError::conflict(
                    "Automation projects are not managed here.",
                ));
            }
            if let Some(name) = change.name {
                let name = name.trim();
                if name.is_empty() {
                    return Err(ApiError::invalid("Enter a project name."));
                }
                store.project_mut(id).unwrap().name = name.to_string();
            }
            if let Some(directory) = change.directory {
                let directory = directory.trim();
                if directory.is_empty() {
                    return Err(ApiError::invalid("Enter a project directory."));
                }
                let path = PathBuf::from(directory);
                if !path.is_absolute() {
                    return Err(ApiError::invalid("Project directory must be absolute."));
                }
                fs::create_dir_all(&path).map_err(|error| {
                    ApiError::invalid(format!("Cannot create project directory: {error}"))
                })?;
                store.project_mut(id).unwrap().directory = directory.to_string();
            }
            if let Some(brief) = change.research_brief {
                store.project_mut(id).unwrap().research_brief = brief;
            }
            Ok(())
        })
    }

    pub fn delete_project(&mut self, hub: &EventsHub, id: u64) -> Result<(), ApiError> {
        let project = self
            .store
            .project(id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Project not found."))?;
        if project.kind != ProjectKind::User {
            return Err(ApiError::conflict(
                "Automation projects are not managed here.",
            ));
        }
        let task_ids: HashSet<u64> = self
            .store
            .tasks()
            .iter()
            .filter(|task| task.project_id == id)
            .map(|task| task.id)
            .collect();
        let request_ids: HashSet<u64> = self
            .store
            .research_requests()
            .iter()
            .filter(|request| request.project_id == id)
            .map(|request| request.id)
            .collect();
        self.ensure_entities_idle(&task_ids, &request_ids)?;
        let request_ids: Vec<u64> = request_ids.into_iter().collect();
        let run_ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                task_ids.contains(&run.task_id)
                    || run.project_plan == Some(id)
                    || self
                        .store
                        .request_for_run(run.id)
                        .is_some_and(|request| request.project_id == id)
            })
            .map(|run| run.id)
            .collect();
        let topic_ids: Vec<u64> = self
            .store
            .topics()
            .iter()
            .filter(|topic| topic.project_id == id)
            .map(|topic| topic.id)
            .collect();
        self.transactional(hub, |store| {
            for run in &run_ids {
                store.remove_run(*run);
            }
            for request in &request_ids {
                store.remove_request(*request);
            }
            for task in &task_ids {
                store.remove_task(*task);
            }
            for topic in &topic_ids {
                store.remove_topic(*topic);
            }
            store.retain_publications(|publication| !topic_ids.contains(&publication.topic));
            let jobs: Vec<_> = store
                .notification_jobs()
                .iter()
                .filter(|job| !topic_ids.contains(&job.topic))
                .cloned()
                .collect();
            store.replace_notification_jobs(jobs);
            store.remove_project(id);
            Ok(())
        })?;
        if self
            .config
            .is_server_managed_project_dir(Path::new(&project.directory), id)
        {
            remove_managed_directory(Path::new(&project.directory))?;
        }
        Ok(())
    }

    pub fn create_topic(
        &mut self,
        hub: &EventsHub,
        project_id: u64,
        name: String,
    ) -> Result<u64, ApiError> {
        self.transactional(hub, |store| {
            store
                .create_topic(project_id, name)
                .map_err(ApiError::invalid)
        })
    }

    pub fn patch_topic(
        &mut self,
        hub: &EventsHub,
        id: u64,
        change: TopicMutation,
    ) -> Result<(), ApiError> {
        let stop_runs = change.archived == Some(true);
        if self.store.topic(id).is_none() {
            return Err(ApiError::not_found("Topic not found."));
        }
        let run_ids = if stop_runs {
            self.topic_live_run_ids(id)
        } else {
            Vec::new()
        };
        self.transactional(hub, |store| {
            if let Some(name) = change.name {
                store.rename_topic(id, name).map_err(ApiError::invalid)?;
            }
            if let Some(archived) = change.archived {
                store
                    .set_topic_archived(id, archived)
                    .map_err(ApiError::invalid)?;
            }
            Ok(())
        })?;
        if !run_ids.is_empty() {
            for run_id in run_ids {
                let _ = self.cancel_run_id(run_id);
            }
            self.commit(hub)?;
        }
        Ok(())
    }

    /// Live attempts owned by a topic, including planning runs whose legacy
    /// `task_id` is zero and only carry a planning owner.
    fn topic_live_run_ids(&self, topic_id: u64) -> Vec<u64> {
        let task_ids: HashSet<u64> = self
            .store
            .tasks()
            .iter()
            .filter(|task| {
                self.store
                    .task_topic(task.id)
                    .is_some_and(|topic| topic.id == topic_id)
            })
            .map(|task| task.id)
            .collect();
        let request_ids: HashSet<u64> = self
            .store
            .research_requests()
            .iter()
            .filter(|request| request.topic_id == Some(topic_id))
            .map(|request| request.id)
            .collect();
        let mut ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                task_ids.contains(&run.task_id)
                    || run.planning_owner.as_ref().is_some_and(|owner| {
                        request_ids.contains(&owner.request_id)
                            || self
                                .store
                                .request_for_run(run.id)
                                .is_some_and(|request| request.topic_id == Some(topic_id))
                    })
            })
            .filter(|run| {
                matches!(
                    run.status.as_str(),
                    "Queued" | "Running" | "Cancelling" | "Recovering"
                )
            })
            .map(|run| run.id)
            .collect();
        ids.extend(self.active_runs.iter().filter_map(|active| {
            task_ids
                .contains(&self.task_of(active.id))
                .then_some(active.id)
        }));
        ids.extend(
            self.queued_runs
                .iter()
                .filter_map(|(id, _)| task_ids.contains(&self.task_of(*id)).then_some(*id)),
        );
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    pub fn copy_topic(
        &mut self,
        hub: &EventsHub,
        id: u64,
        name: Option<String>,
    ) -> Result<u64, ApiError> {
        let topic = self
            .store
            .topic(id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Topic not found."))?;
        let name = name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| format!("{} copy", topic.display_name()));
        self.transactional(hub, |store| {
            let copy = store
                .create_topic(topic.project_id, name)
                .map_err(ApiError::invalid)?;
            Ok(copy)
        })
    }

    pub fn delete_topic(&mut self, hub: &EventsHub, id: u64) -> Result<(), ApiError> {
        if self.store.topic(id).is_none() {
            return Err(ApiError::not_found("Topic not found."));
        }
        let task_ids: HashSet<u64> = self
            .store
            .tasks()
            .iter()
            .filter(|task| {
                self.store
                    .task_topic(task.id)
                    .is_some_and(|topic| topic.id == id)
            })
            .map(|task| task.id)
            .collect();
        let request_ids: HashSet<u64> = self
            .store
            .research_requests()
            .iter()
            .filter(|request| request.topic_id == Some(id))
            .map(|request| request.id)
            .collect();
        self.ensure_entities_idle(&task_ids, &request_ids)?;
        let request_ids: Vec<u64> = request_ids.into_iter().collect();
        let run_ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                task_ids.contains(&run.task_id)
                    || self
                        .store
                        .request_for_run(run.id)
                        .is_some_and(|request| request.topic_id == Some(id))
            })
            .map(|run| run.id)
            .collect();
        self.transactional(hub, |store| {
            for run in &run_ids {
                store.remove_run(*run);
            }
            for request in &request_ids {
                store.remove_request(*request);
            }
            for task in &task_ids {
                store.remove_task(*task);
            }
            store.retain_publications(|publication| publication.topic != id);
            let jobs: Vec<_> = store
                .notification_jobs()
                .iter()
                .filter(|job| job.topic != id)
                .cloned()
                .collect();
            store.replace_notification_jobs(jobs);
            store.remove_topic(id);
            let copies: Vec<u64> = store
                .topics()
                .iter()
                .filter(|topic| topic.replanned_from == Some(id))
                .map(|topic| topic.id)
                .collect();
            for copy in copies {
                if let Some(topic) = store.topic_mut(copy) {
                    topic.replanned_from = None;
                }
            }
            Ok(())
        })
    }

    fn ensure_entities_idle(
        &self,
        tasks: &HashSet<u64>,
        requests: &HashSet<u64>,
    ) -> Result<(), ApiError> {
        let live = |run: &AgentRun| {
            tasks.contains(&run.task_id)
                || run
                    .planning_owner
                    .as_ref()
                    .is_some_and(|owner| requests.contains(&owner.request_id))
        };
        for run in self.store.runs() {
            if live(run)
                && matches!(
                    run.status.as_str(),
                    "Queued" | "Running" | "Cancelling" | "Recovering"
                )
            {
                return Err(ApiError::conflict(
                    "Related work is still running. Stop it before deleting.",
                ));
            }
        }
        if self.active_runs.iter().any(|active| {
            self.store
                .runs()
                .iter()
                .find(|run| run.id == active.id)
                .is_some_and(live)
        }) || self.queued_runs.iter().any(|(id, _)| {
            self.store
                .runs()
                .iter()
                .find(|run| run.id == *id)
                .is_some_and(live)
        }) {
            return Err(ApiError::conflict(
                "Related work is still running. Stop it before deleting.",
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Research planning
    // ------------------------------------------------------------------

    pub fn understand_topic(
        &mut self,
        hub: &EventsHub,
        topic_id: u64,
        input: Option<String>,
    ) -> Result<u64, ApiError> {
        let topic = self
            .store
            .topic(topic_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Topic not found."))?;
        if topic.archived {
            return Err(ApiError::conflict("Restore the archived topic first."));
        }
        let request_id = match input.map(|value| value.trim().to_string()) {
            Some(input) if !input.is_empty() => self.transactional(hub, |store| {
                store
                    .create_research_request(topic.project_id, Some(topic_id), input)
                    .map_err(ApiError::invalid)
            })?,
            _ => self
                .store
                .research_requests()
                .iter()
                .filter(|request| request.topic_id == Some(topic_id))
                .max_by_key(|request| (request.revision, request.id))
                .map(|request| request.id)
                .ok_or_else(|| {
                    ApiError::invalid(
                        "Send the research question before generating an understanding.",
                    )
                })?,
        };
        self.dispatch_request_plan(hub, request_id)
    }

    pub fn refine_topic(
        &mut self,
        hub: &EventsHub,
        topic_id: u64,
        feedback: String,
    ) -> Result<u64, ApiError> {
        let request_id = self.latest_request_for_topic(topic_id)?;
        self.transactional(hub, |store| {
            store
                .revise_request_understanding(request_id, feedback.clone())
                .map_err(ApiError::invalid)
        })?;
        self.dispatch_request_plan(hub, request_id)
    }

    pub fn confirm_plan(&mut self, hub: &EventsHub, topic_id: u64) -> Result<u64, ApiError> {
        let request_id = self.latest_request_for_topic(topic_id)?;
        if !self.store.request_understanding_ready(request_id) {
            return Err(ApiError::conflict(
                "Wait for the research understanding before confirming the plan.",
            ));
        }
        self.transactional(hub, |store| {
            store
                .confirm_request_understanding(request_id)
                .map_err(ApiError::invalid)
        })?;
        self.dispatch_request_plan(hub, request_id)
    }

    pub fn approve_goals(&mut self, hub: &EventsHub, topic_id: u64) -> Result<Vec<u64>, ApiError> {
        if self.store.topic(topic_id).is_none() {
            return Err(ApiError::not_found("Topic not found."));
        }
        let goals: Vec<u64> = self
            .store
            .tasks()
            .iter()
            .filter(|task| {
                task.topic_id == Some(topic_id)
                    && !task.archived
                    && task
                        .research
                        .as_ref()
                        .is_some_and(|research| research.kind == ResearchKind::Goal)
                    && task.stage == Stage::Backlog
            })
            .map(|task| task.id)
            .collect();
        if goals.is_empty() {
            let already_approved: Vec<u64> = self
                .store
                .tasks()
                .iter()
                .filter(|task| {
                    task.topic_id == Some(topic_id)
                        && !task.archived
                        && task.approved_plan.is_some()
                        && task
                            .research
                            .as_ref()
                            .is_some_and(|research| research.kind == ResearchKind::Goal)
                })
                .map(|task| task.id)
                .collect();
            if !already_approved.is_empty() {
                return Ok(already_approved);
            }
            return Err(ApiError::conflict(
                "There are no generated goals awaiting approval in this topic.",
            ));
        }
        self.transactional(hub, |store| {
            let mut approved = Vec::new();
            for goal in &goals {
                if store.approve_goal_plan(*goal).is_none() {
                    continue;
                }
                if store
                    .task(*goal)
                    .is_some_and(|task| task.stage == Stage::Backlog)
                {
                    store
                        .set_stage(*goal, Stage::InProgress)
                        .map_err(ApiError::invalid)?;
                }
                approved.push(*goal);
            }
            if approved.is_empty() {
                return Err(ApiError::invalid(
                    "Review each goal plan before approving it.",
                ));
            }
            Ok(approved)
        })
    }

    fn latest_request_for_topic(&self, topic_id: u64) -> Result<u64, ApiError> {
        self.store
            .research_requests()
            .iter()
            .filter(|request| request.topic_id == Some(topic_id))
            .max_by_key(|request| (request.revision, request.id))
            .map(|request| request.id)
            .ok_or_else(|| ApiError::not_found("No research request exists for this topic."))
    }

    fn dispatch_request_plan(&mut self, hub: &EventsHub, request_id: u64) -> Result<u64, ApiError> {
        let already_active = self.store.runs().iter().any(|run| {
            matches!(
                run.status.as_str(),
                "Queued" | "Running" | "Cancelling" | "Recovering"
            ) && run
                .planning_owner
                .as_ref()
                .is_some_and(|owner| owner.request_id == request_id)
        }) || self.queued_runs.iter().any(|(id, _)| {
            self.store
                .runs()
                .iter()
                .find(|run| run.id == *id)
                .is_some_and(|run| {
                    run.planning_owner
                        .as_ref()
                        .is_some_and(|owner| owner.request_id == request_id)
                })
        });
        if already_active {
            return Err(ApiError::conflict(
                "This research request is already being planned.",
            ));
        }
        let mut run = self
            .store
            .prepare_request_plan(request_id)
            .map_err(ApiError::invalid)?;
        assign_run_id(&mut self.store, &mut run)?;
        prepare_planning_dispatch(&self.store, Path::new(&self.config.opencode_path), &mut run)?;
        let id = run.id;
        self.push_run_transactional(hub, run, |store| {
            if let Some(request) = store.request_mut(request_id) {
                request.planning_run_id = Some(id);
            }
        })?;
        self.queued_runs.push((id, vec![]));
        self.run_tasks.insert(id, 0);
        Ok(id)
    }

    // ------------------------------------------------------------------
    // Tasks, goals, and runs
    // ------------------------------------------------------------------

    pub fn start_task(&mut self, hub: &EventsHub, task_id: u64) -> Result<u64, ApiError> {
        let task = self
            .store
            .task(task_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Task not found."))?;
        if task.archived {
            return Err(ApiError::conflict(
                "Restore the archived task before running.",
            ));
        }
        if task
            .research
            .as_ref()
            .is_some_and(|research| research.kind == ResearchKind::Goal)
            && self.store.has_research_plan(task_id)
        {
            if !self.store.goal_execution_approved(task_id) {
                return Err(ApiError::conflict(
                    "Approve this research goal before running its steps.",
                ));
            }
            let ready = self
                .store
                .ready_research_tasks(task_id)
                .map_err(ApiError::invalid)?;
            // Multi-device start: if a ready step is already queued or running,
            // attach to that live attempt instead of rejecting the click.
            if let Some(step) = ready
                .iter()
                .copied()
                .find(|step| self.live_run_for_task(*step).is_none())
            {
                return self.dispatch_task_run(hub, step);
            }
            if let Some(run_id) = ready
                .iter()
                .find_map(|step| self.live_run_for_task(*step))
                .or_else(|| self.live_run_for_goal(task_id))
            {
                return Ok(run_id);
            }
            return Err(ApiError::conflict(
                "No research step is ready. Finish its dependencies first.",
            ));
        }
        self.dispatch_task_run(hub, task_id)
    }

    pub fn cancel_task(&mut self, hub: &EventsHub, task_id: u64) -> Result<(), ApiError> {
        if self.store.task(task_id).is_none() {
            return Err(ApiError::not_found("Task not found."));
        }
        let ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| run.task_id == task_id && self.run_is_live(run.id))
            .map(|run| run.id)
            .collect();
        if ids.is_empty() {
            return Err(ApiError::conflict(
                "This task has no queued or running work.",
            ));
        }
        let backup = self.store.clone();
        for id in ids {
            if let Err(error) = self.cancel_run_id(id) {
                self.store = backup;
                self.bootstrap_cache = None;
                return Err(error);
            }
        }
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    /// Cancel a single run by id, including planning and understanding attempts
    /// whose legacy `task_id` is zero.
    pub fn cancel_run(&mut self, hub: &EventsHub, run_id: u64) -> Result<(), ApiError> {
        let backup = self.store.clone();
        if let Err(error) = self.cancel_run_id(run_id) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    pub fn retry_task(&mut self, hub: &EventsHub, task_id: u64) -> Result<u64, ApiError> {
        // A second device asking to retry a task that is already queued or
        // running joins the live attempt. This makes Start/Retry idempotent
        // across devices instead of surfacing a conflict toast.
        if let Some(run_id) = self.live_run_for_task(task_id) {
            return Ok(run_id);
        }
        let latest = self
            .store
            .runs()
            .iter()
            .filter(|run| run.task_id == task_id)
            .max_by_key(|run| run.id)
            .cloned()
            .ok_or_else(|| ApiError::conflict("There is no previous attempt to retry."))?;
        if let Some(owner) = latest.planning_owner {
            return self.dispatch_request_plan(hub, owner.request_id);
        }
        if latest.project_plan.is_some() {
            return Err(ApiError::conflict(
                "Project planning runs are retried from their request.",
            ));
        }
        if !matches!(
            latest.status.as_str(),
            "Failed" | "Cancelled" | "Interrupted" | "Stale" | "Blocked"
        ) {
            return Err(ApiError::conflict(
                "Only a finished unsuccessful attempt can be retried.",
            ));
        }
        self.dispatch_task_run(hub, task_id)
    }

    pub fn regenerate_report(
        &mut self,
        hub: &EventsHub,
        task_id: u64,
        run_id: Option<u64>,
        style: Option<String>,
    ) -> Result<u64, ApiError> {
        let source_id = match run_id {
            Some(id) => id,
            None => self
                .store
                .runs()
                .iter()
                .rev()
                .find(|run| {
                    run.task_id == task_id
                        && run.research_kind == Some(ResearchKind::Advise)
                        && run.status == "Succeeded"
                })
                .map(|run| run.id)
                .ok_or_else(|| {
                    ApiError::not_found("Choose a completed final report to regenerate.")
                })?,
        };
        if self
            .store
            .runs()
            .iter()
            .find(|run| run.id == source_id)
            .is_none_or(|run| run.task_id != task_id)
        {
            return Err(ApiError::invalid(
                "The selected report does not belong to this task.",
            ));
        }
        let mut run = research::prepare_report_regeneration(
            &self.store,
            source_id,
            style.as_deref().unwrap_or(""),
        )
        .map_err(ApiError::invalid)?;
        assign_run_id(&mut self.store, &mut run)?;
        prepare_execution_dispatch(&self.store, Path::new(&self.config.opencode_path), &mut run)?;
        let files = prepare_materials(&self.store, &mut run, &self.attachments)?;
        let id = run.id;
        self.push_run_transactional(hub, run, |_| {})?;
        self.queued_runs.push((id, files));
        self.run_tasks.insert(id, task_id);
        Ok(id)
    }

    pub fn add_task_materials(
        &mut self,
        hub: &EventsHub,
        task_id: u64,
        attachments: Vec<planning_core::attachments::Attachment>,
    ) -> Result<(), ApiError> {
        let mut imported = Vec::with_capacity(attachments.len());
        for attachment in &attachments {
            if attachment.content_sha256.len() == 64 {
                self.attachments
                    .resolve(attachment)
                    .map_err(ApiError::invalid)?;
            }
            imported.push(
                planning_core::scoped_material::imported_copy(
                    &self.config.data_dir,
                    task_id,
                    attachment,
                )
                .map_err(ApiError::invalid)?,
            );
        }
        let plan = planning_core::scoped_material::prepare_material_add(
            &self.store,
            &self.config.data_dir,
            task_id,
            attachments,
            imported,
        )
        .map_err(scoped_edit_api_error)?;
        let rollback = self.store.clone();
        if let Err(error) = planning_core::scoped_material::apply_material_add(
            &mut self.store,
            &self.config.data_dir,
            &plan,
        ) {
            self.store = rollback;
            return Err(scoped_edit_api_error(error));
        }
        if let Err(error) = self.commit(hub) {
            self.store = rollback;
            return Err(error);
        }
        Ok(())
    }

    pub fn remove_task_material(
        &mut self,
        hub: &EventsHub,
        task_id: u64,
        index: usize,
    ) -> Result<(), ApiError> {
        let plan = planning_core::scoped_material::prepare_material_remove(
            &self.store,
            &self.config.data_dir,
            task_id,
            index,
        )
        .map_err(scoped_edit_api_error)?;
        let rollback = self.store.clone();
        if let Err(error) = planning_core::scoped_material::apply_material_remove(
            &mut self.store,
            &self.config.data_dir,
            &plan,
        ) {
            self.store = rollback;
            return Err(scoped_edit_api_error(error));
        }
        if let Err(error) = self.commit(hub) {
            self.store = rollback;
            return Err(error);
        }
        Ok(())
    }

    pub fn start_goal(&mut self, hub: &EventsHub, goal_id: u64) -> Result<(), ApiError> {
        let goal = self
            .store
            .task(goal_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Research goal not found."))?;
        if goal.archived {
            return Err(ApiError::conflict(
                "Restore the archived goal before running.",
            ));
        }
        if !goal
            .research
            .as_ref()
            .is_some_and(|research| research.kind == ResearchKind::Goal)
        {
            return Err(ApiError::invalid("This task is not a research goal."));
        }
        self.store
            .ready_research_tasks(goal_id)
            .map_err(ApiError::invalid)?;
        // Multi-device start: when this goal is already active with live work,
        // attach to the running execution instead of resetting its queue slot.
        if matches!(
            self.store.goal_execution_state(goal_id),
            GoalExecutionState::Active { .. }
        ) && self.goal_busy(goal_id)
        {
            return Ok(());
        }
        if !self.store.has_research_plan(goal_id) {
            return self.dispatch_task_run(hub, goal_id).map(|_| ());
        }
        let seq = self
            .store
            .goal_execution_state(goal_id)
            .queue_seq()
            .unwrap_or_else(|| self.store.next_goal_queue_seq());
        self.transactional(hub, |store| {
            store.set_goal_execution_state(goal_id, GoalExecutionState::Active { queue_seq: seq });
            Ok(())
        })?;
        self.advance_goal(goal_id, hub)?;
        Ok(())
    }

    pub fn pause_goal(&mut self, hub: &EventsHub, goal_id: u64) -> Result<(), ApiError> {
        self.require_goal(goal_id)?;
        self.transactional(hub, |store| {
            store.set_goal_execution_state(
                goal_id,
                GoalExecutionState::Paused {
                    reason: GoalPauseReason::User,
                },
            );
            Ok(())
        })
    }

    pub fn stop_goal(&mut self, hub: &EventsHub, goal_id: u64) -> Result<(), ApiError> {
        self.require_goal(goal_id)?;
        let backup = self.store.clone();
        let mut ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| self.belongs_to_goal(run.task_id, goal_id) && self.run_is_live(run.id))
            .map(|run| run.id)
            .collect();
        ids.extend(self.active_runs.iter().filter_map(|active| {
            self.belongs_to_goal(self.task_of(active.id), goal_id)
                .then_some(active.id)
        }));
        ids.extend(self.queued_runs.iter().filter_map(|(id, _)| {
            self.belongs_to_goal(self.task_of(*id), goal_id)
                .then_some(*id)
        }));
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            let _ = self.cancel_run_id(id);
        }
        if let Err(error) = self.transactional(hub, |store| {
            store.set_goal_execution_state(goal_id, GoalExecutionState::Idle);
            Ok(())
        }) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    pub fn archive_goal(&mut self, hub: &EventsHub, goal_id: u64) -> Result<(), ApiError> {
        self.require_goal(goal_id)?;
        self.stop_goal(hub, goal_id)?;
        let children = self.store.research_children(goal_id);
        self.transactional(hub, |store| {
            for id in children.into_iter().chain([goal_id]) {
                store.archive(id).map_err(ApiError::invalid)?;
            }
            Ok(())
        })
    }

    fn require_goal(&self, goal_id: u64) -> Result<(), ApiError> {
        self.store
            .task(goal_id)
            .filter(|task| {
                task.research
                    .as_ref()
                    .is_some_and(|research| research.kind == ResearchKind::Goal)
            })
            .map(|_| ())
            .ok_or_else(|| ApiError::not_found("Research goal not found."))
    }

    fn dispatch_task_run(&mut self, hub: &EventsHub, task_id: u64) -> Result<u64, ApiError> {
        if let Some(run_id) = self.live_run_for_task(task_id) {
            return Ok(run_id);
        }
        let mut run = self.store.prepare_run(task_id).map_err(ApiError::invalid)?;
        assign_run_id(&mut self.store, &mut run)?;
        prepare_execution_dispatch(&self.store, Path::new(&self.config.opencode_path), &mut run)?;
        let files = prepare_materials(&self.store, &mut run, &self.attachments)?;
        let id = run.id;
        self.push_run_transactional(hub, run, |_| {})?;
        self.queued_runs.push((id, files));
        self.run_tasks.insert(id, task_id);
        Ok(id)
    }

    fn cancel_run_id(&mut self, run_id: u64) -> Result<(), ApiError> {
        if let Some(active) = self.active_runs.iter().find(|active| active.id == run_id) {
            active.handle.cancel();
            if let Some(run) = self.store.run_mut(run_id) {
                run.status = "Cancelling".into();
                run.logs.push("[run] Cancellation requested".into());
            }
            return Ok(());
        }
        if let Some(index) = self.queued_runs.iter().position(|(id, _)| *id == run_id) {
            self.queued_runs.remove(index);
            if let Some(run) = self.store.run_mut(run_id) {
                run.status = "Cancelled".into();
                run.ended_at = Some(opencode::timestamp());
                run.logs.push("[run] Cancelled before start".into());
            }
            self.store.restore_research_stage(run_id);
            return Ok(());
        }
        if let Some(run) = self.store.run_mut(run_id).filter(|run| {
            matches!(
                run.status.as_str(),
                "Queued" | "Running" | "Cancelling" | "Recovering"
            )
        }) {
            run.status = "Cancelled".into();
            run.ended_at = Some(opencode::timestamp());
            run.logs.push("[run] Cancelled".into());
            self.store.restore_research_stage(run_id);
            return Ok(());
        }
        Err(ApiError::conflict("This run is not queued or running."))
    }

    fn run_is_live(&self, run_id: u64) -> bool {
        self.active_runs.iter().any(|active| active.id == run_id)
            || self.queued_runs.iter().any(|(id, _)| *id == run_id)
            || self
                .store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .is_some_and(|run| {
                    matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
                })
    }

    /// The newest live (queued or running) attempt for one task. Multi-device
    /// commands use this to attach to an in-flight run instead of starting a
    /// duplicate attempt.
    pub fn live_run_for_task(&self, task_id: u64) -> Option<u64> {
        let stored = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                run.task_id == task_id
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .max_by_key(|run| run.id)
            .map(|run| run.id);
        stored
            .or_else(|| {
                self.active_runs
                    .iter()
                    .rev()
                    .find(|active| self.task_of(active.id) == task_id)
                    .map(|active| active.id)
            })
            .or_else(|| {
                self.queued_runs
                    .iter()
                    .rev()
                    .find(|(id, _)| self.task_of(*id) == task_id)
                    .map(|(id, _)| *id)
            })
    }

    /// The newest live attempt owned by a research goal, including its steps.
    pub fn live_run_for_goal(&self, goal_id: u64) -> Option<u64> {
        self.store
            .runs()
            .iter()
            .filter(|run| {
                self.belongs_to_goal(run.task_id, goal_id)
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .max_by_key(|run| run.id)
            .map(|run| run.id)
    }

    fn run_pending_for_task(&self, task_id: u64) -> bool {
        self.active_runs
            .iter()
            .any(|active| self.task_of(active.id) == task_id)
            || self
                .queued_runs
                .iter()
                .any(|(id, _)| self.task_of(*id) == task_id)
            || self.store.runs().iter().any(|run| {
                run.task_id == task_id
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
    }

    fn task_of(&self, run_id: u64) -> u64 {
        self.store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .map(|run| run.task_id)
            .or_else(|| self.run_tasks.get(&run_id).copied())
            .unwrap_or(0)
    }

    fn belongs_to_goal(&self, task_id: u64, goal_id: u64) -> bool {
        task_id == goal_id || self.store.owning_research_goal(task_id) == Some(goal_id)
    }

    fn goal_busy(&self, goal_id: u64) -> bool {
        self.active_runs
            .iter()
            .any(|active| self.belongs_to_goal(self.task_of(active.id), goal_id))
            || self
                .queued_runs
                .iter()
                .any(|(id, _)| self.belongs_to_goal(self.task_of(*id), goal_id))
            || self.store.runs().iter().any(|run| {
                self.belongs_to_goal(run.task_id, goal_id)
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
    }

    // ------------------------------------------------------------------
    // Scheduler
    // ------------------------------------------------------------------

    pub fn tick(&mut self, hub: &EventsHub) -> Result<Vec<SideEffect>, ApiError> {
        let now = chrono::Utc::now().timestamp();
        self.expire_deadlines(hub, now)?;
        let tasks = self.run_tasks.clone();
        let outcome = {
            let mut sink = ServerSink { hub, tasks: &tasks };
            let mut runtime = ResearchRuntime::new(&mut self.active_runs, &mut self.queued_runs);
            runtime.drain_events(&mut self.store, &mut sink)
        };
        for id in outcome.completed {
            self.run_tasks.remove(&id);
            hub.flush_run_text(id);
            self.complete_run(hub, id, now)?;
            hub.finish_run_text(id);
        }
        hub.flush_text();
        self.advance_goals(hub, now)?;
        self.fill_slots(hub, now)?;
        let mut effects = self.pending_publications(hub)?;
        effects.extend(self.pending_notifications(hub)?);
        let backup = self.store.clone();
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(effects)
    }

    /// Cancel and fail active attempts whose deadline has elapsed.
    fn expire_deadlines(&mut self, hub: &EventsHub, now: i64) -> Result<(), ApiError> {
        let expired: Vec<u64> = self
            .active_runs
            .iter()
            .filter(|active| {
                self.store
                    .runs()
                    .iter()
                    .find(|run| run.id == active.id)
                    .and_then(|run| run.deadline_at)
                    .is_some_and(|deadline| deadline <= now)
            })
            .map(|active| active.id)
            .collect();
        for run_id in expired {
            if let Some(active) = self.active_runs.iter().find(|active| active.id == run_id) {
                active.handle.cancel();
            }
            self.active_runs.retain(|active| active.id != run_id);
            if let Some(run) = self.store.run_mut(run_id) {
                run.status = "Failed".into();
                run.ended_at = Some(opencode::timestamp());
                run.logs
                    .push("[run] Deadline exceeded; the attempt was cancelled.".into());
            }
            self.run_tasks.remove(&run_id);
            self.complete_run(hub, run_id, now)?;
            hub.finish_run_text(run_id);
        }
        Ok(())
    }

    fn advance_goals(&mut self, hub: &EventsHub, now: i64) -> Result<(), ApiError> {
        let _ = now;
        let backup = self.store.clone();
        let heads = self.store.active_goal_topic_heads();
        for goal in heads {
            if self.store.goal_tasks_complete(goal) {
                self.store.sync_goal_progress(goal);
                self.store
                    .set_goal_execution_state(goal, GoalExecutionState::Idle);
                continue;
            }
            if let Some((failed_step, reason)) = self.store.goal_has_terminal_failure(goal) {
                if !self.goal_busy(goal) {
                    self.store.set_goal_execution_state(
                        goal,
                        GoalExecutionState::Attention {
                            failed_step: Some(failed_step),
                            reason,
                        },
                    );
                }
                continue;
            }
            if self.goal_busy(goal) {
                continue;
            }
            let ready = match self.store.ready_research_tasks(goal) {
                Ok(ready) => ready,
                Err(_) => continue,
            };
            for step in ready {
                if self.run_pending_for_task(step) {
                    continue;
                }
                if let Err(error) = self.dispatch_task_run(hub, step) {
                    self.store.set_goal_execution_state(
                        goal,
                        GoalExecutionState::Paused {
                            reason: GoalPauseReason::Storage(error.error),
                        },
                    );
                    break;
                }
            }
        }
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    fn advance_goal(&mut self, goal: u64, hub: &EventsHub) -> Result<(), ApiError> {
        if self.goal_busy(goal) {
            return Ok(());
        }
        let backup = self.store.clone();
        let ready = match self.store.ready_research_tasks(goal) {
            Ok(ready) => ready,
            Err(_) => return Ok(()),
        };
        for step in ready {
            if self.run_pending_for_task(step) {
                continue;
            }
            if let Err(error) = self.dispatch_task_run(hub, step) {
                self.store.set_goal_execution_state(
                    goal,
                    GoalExecutionState::Paused {
                        reason: GoalPauseReason::Storage(error.error),
                    },
                );
                break;
            }
        }
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    fn fill_slots(&mut self, hub: &EventsHub, now: i64) -> Result<(), ApiError> {
        let limit = self.store.concurrency_limit().clamp(1, MAX_CONCURRENT_RUNS);
        let backup = self.store.clone();
        loop {
            let used = ResearchRuntime::new(&mut self.active_runs, &mut self.queued_runs)
                .research_slots_used(&self.store);
            if used >= limit {
                break;
            }
            let Some(index) = self.queued_runs.iter().position(|(id, _)| {
                self.store
                    .runs()
                    .iter()
                    .find(|run| run.id == *id)
                    .is_some_and(|run| {
                        run.status == "Queued" && run.retry_delay_remaining(now) == 0
                    })
            }) else {
                break;
            };
            let (run_id, files) = self.queued_runs.remove(index);
            let run = match self
                .store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .cloned()
            {
                Some(run) => run,
                None => continue,
            };
            let request = {
                let mut no_active: Vec<ActiveRun> = vec![];
                let mut no_queued: Vec<(u64, Vec<PathBuf>)> = vec![];
                ResearchRuntime::new(&mut no_active, &mut no_queued).build_request(
                    &self.store,
                    &run,
                    files,
                    false,
                )
            };
            let started = match run.agent.as_str() {
                "Codex" => agent_runtime::codex::start_with_runtime(
                    request,
                    Some(run_runtime_paths(&self.config.data_dir, run_id)),
                ),
                "OpenCode" => opencode::start_with_runtime(
                    request,
                    false,
                    Some(run_runtime_paths(&self.config.data_dir, run_id)),
                ),
                other => Err(format!("Unsupported agent: {other}")),
            };
            match started {
                Ok(handle) => {
                    // The process is live now. Publish `Running` with a start
                    // timestamp in the same commit that registers the handle so
                    // connected clients stop showing this attempt as queued.
                    if let Some(stored) = self.store.run_mut(run_id) {
                        stored.status = "Running".into();
                        if stored.started_at.trim().is_empty() {
                            stored.started_at = opencode::timestamp();
                        }
                    }
                    self.store.mark_research_running(run_id);
                    self.run_tasks.insert(run_id, run.task_id);
                    self.active_runs.push(ActiveRun {
                        id: run_id,
                        handle,
                        had_error: false,
                    });
                }
                Err(error) => {
                    if let Some(run) = self.store.run_mut(run_id) {
                        run.status = "Failed".into();
                        run.ended_at = Some(opencode::timestamp());
                        run.logs.push(format!("[error] {error}"));
                    }
                    self.complete_run(hub, run_id, now)?;
                }
            }
        }
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    fn complete_run(&mut self, hub: &EventsHub, run_id: u64, now: i64) -> Result<(), ApiError> {
        opencode::cleanup_run_event_files(&self.config.data_dir.join("run-events"), run_id);
        let backup = self.store.clone();
        let run = match self
            .store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .cloned()
        {
            Some(run) => run,
            None => return Ok(()),
        };
        if run.planning_owner.is_some() {
            self.finalize_planning_run(run_id);
        } else if let Some(kind) = run.research_kind {
            if run.status == "Succeeded" {
                self.finalize_research_run(run_id, kind);
            }
        }
        self.store.restore_research_stage(run_id);
        if let Some(goal) = self.store.owning_research_goal(run.task_id) {
            self.store.sync_goal_progress(goal);
        }

        let status = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .map(|run| run.status.clone())
            .unwrap_or_default();
        if status == "Failed" && run.planning_owner.is_none() {
            if let Some(mut retry) = self.store.prepare_auto_retry(run_id, now) {
                assign_run_id(&mut self.store, &mut retry)?;
                let files = retry
                    .attachments
                    .iter()
                    .filter_map(|attachment| self.attachments.resolve(attachment).ok())
                    .collect::<Vec<_>>();
                let retry_id = retry.id;
                let retry_task = retry.task_id;
                self.push_run_transactional(hub, retry, |_| {})?;
                self.queued_runs.push((retry_id, files));
                self.run_tasks.insert(retry_id, retry_task);
            }
        }

        if status == "Succeeded"
            && run.research_kind.is_some()
            && run.research_kind != Some(ResearchKind::Goal)
            && let Some(topic) = self
                .store
                .task(run.task_id)
                .and_then(|task| self.store.task_topic(task.id))
                .map(|topic| topic.id)
        {
            self.enqueue_completion(topic, now);
            self.publication_scan = true;
        }
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        Ok(())
    }

    fn finalize_research_run(&mut self, run_id: u64, kind: ResearchKind) {
        let Some(run) = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .cloned()
        else {
            return;
        };
        if self.store.research_signature(run.task_id).as_ref() != Some(&run.input_signature) {
            self.mark_run_failed(
                run_id,
                "[research] Task materials, context or dependencies changed during execution. Run again with the latest inputs.",
            );
            if let Some(stored) = self.store.run_mut(run_id) {
                stored.status = "Stale".into();
            }
            return;
        }
        if kind == ResearchKind::Goal {
            if let Err(error) = self.store.apply_research_plan(run.task_id, &run.output) {
                self.mark_run_failed(run_id, &format!("[research] {error}"));
            }
            return;
        }
        let files = run
            .attachments
            .iter()
            .filter_map(|attachment| self.attachments.resolve(attachment).ok())
            .collect::<Vec<_>>();
        let report = research::parse_report_in_dir(
            &run.output,
            kind,
            &files,
            Some(Path::new(&run.directory)),
        )
        .and_then(|report| {
            research::validate_material_citations(&report, &run.attachments)?;
            Ok(report)
        });
        match report {
            Ok(report) => {
                if let Some(stored) = self.store.run_mut(run_id) {
                    if report.blocker == Some(research::Blocker::BrowserHandoff) {
                        stored.logs.push(research::BROWSER_HANDOFF_LOG.into());
                    }
                    stored.output = if report.status == "partial" {
                        format!("{}\n\n{}", research::EVIDENCE_GAP_NOTE, report.report)
                    } else {
                        report.report
                    };
                    stored.sources = report.sources;
                    if report.status == "blocked" {
                        stored.status = "Blocked".into();
                        stored.logs.push(
                            "[research] Blocked · research incomplete; dependent steps paused."
                                .into(),
                        );
                    } else {
                        stored.logs.push(
                            if report.status == "partial" {
                                "[research] Completed with evidence gaps · downstream steps may continue"
                            } else {
                                "[research] Complete · result validated"
                            }
                            .into(),
                        );
                    }
                }
                if report.status != "blocked" {
                    let _ = self.store.set_stage(run.task_id, Stage::Done);
                }
            }
            Err(error) => {
                self.mark_run_failed(run_id, &format!("[error] [validation] {error}"));
            }
        }
    }

    fn finalize_planning_run(&mut self, run_id: u64) {
        let Some(run) = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .cloned()
        else {
            return;
        };
        if run.status != "Succeeded" {
            return;
        }
        let Some(request) = self.store.request_for_run(run_id).cloned() else {
            self.mark_run_failed(
                run_id,
                "[project planning] The planning request no longer exists.",
            );
            return;
        };
        if !self.store.planning_attempt_is_current(run_id) {
            if let Some(stored) = self.store.run_mut(run_id) {
                stored.status = "Stale".into();
                stored.logs.push("[project planning] A newer planning attempt is current; this output was kept as history.".into());
            }
            return;
        }
        let result = if is_understanding_run(&run) {
            self.store
                .apply_request_understanding(request.id, &run.output)
                .map(|_| Vec::new())
        } else if request.goal_ids.is_empty() {
            self.store.apply_request_plan(request.id, &run.output)
        } else {
            self.store.regenerate_request_plan(request.id, &run.output)
        };
        if let Err(error) = result {
            self.mark_run_failed(run_id, &format!("[project planning] {error}"));
        }
    }

    fn mark_run_failed(&mut self, run_id: u64, line: &str) {
        if let Some(stored) = self.store.run_mut(run_id) {
            if stored.status != "Stale" {
                stored.status = "Failed".into();
            }
            stored.logs.push(line.into());
        }
    }

    fn enqueue_completion(&mut self, topic: u64, now: i64) {
        let Some((title, markdown)) = self.store.topic_share_content_with_mode(topic, false) else {
            return;
        };
        let fingerprint =
            publish_runtime::fingerprint(self.store.report_publishing(), &title, &markdown);
        let summary = notification_runtime::publication_summary(&markdown);
        self.store
            .enqueue_notification_job(topic, None, title, summary, fingerprint.clone(), now);
        let publishing = self.store.report_publishing().clone();
        let will_publish = publishing.automatic
            && !publishing.repository.trim().is_empty()
            && publish_runtime::validate_config(&publishing).is_ok();
        if !will_publish {
            let ids: Vec<String> = self
                .store
                .notification_jobs()
                .iter()
                .filter(|job| {
                    job.topic == topic
                        && job.fingerprint == fingerprint
                        && job.status == planning_core::notification::JOB_WAITING
                })
                .map(|job| job.id.clone())
                .collect();
            for id in ids {
                if let Some(job) = self.store.notification_job_mut(&id) {
                    job.status = planning_core::notification::JOB_PENDING.into();
                    job.url.clear();
                    job.updated_at = now;
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Publishing and notifications
    // ------------------------------------------------------------------

    fn pending_publications(&mut self, hub: &EventsHub) -> Result<Vec<SideEffect>, ApiError> {
        if !self.publication_scan {
            return Ok(vec![]);
        }
        let backup = self.store.clone();
        let config = self.store.report_publishing().clone();
        if !config.automatic || config.repository.trim().is_empty() {
            self.publication_scan = false;
            return Ok(vec![]);
        }
        if publish_runtime::validate_config(&config).is_err() {
            self.publication_scan = false;
            return Ok(vec![]);
        }
        let topics: Vec<u64> = self.store.topics().iter().map(|topic| topic.id).collect();
        for topic in topics {
            if self
                .store
                .topic_publication_blocker_with_mode(topic, false)
                .is_some()
            {
                continue;
            }
            let Some((title, markdown)) = self.store.topic_share_content_with_mode(topic, false)
            else {
                continue;
            };
            let fingerprint = publish_runtime::fingerprint(&config, &title, &markdown);
            if let Some(index) =
                publish_runtime::current_publication_index(self.store.publications(), topic)
            {
                let current = &self.store.publications()[index];
                if PUBLISHING_STATES.contains(&current.status.as_str()) {
                    continue;
                }
                if current.fingerprint == fingerprint && current.commit.is_some() {
                    continue;
                }
            }
            let id = publish_runtime::claim_publication(
                &mut self.store,
                topic,
                config.clone(),
                title,
                markdown,
                fingerprint,
            )
            .map_err(ApiError::internal)?;
            let publication = {
                let publication = self
                    .store
                    .publication_mut(&id)
                    .ok_or_else(|| ApiError::internal("Publication claim disappeared."))?;
                publication.status = "Publishing".into();
                publication.message.clear();
                publication.clone()
            };
            if let Err(error) = self.commit(hub) {
                self.store = backup;
                self.bootstrap_cache = None;
                return Err(error);
            }
            return Ok(vec![SideEffect::Publish(publication)]);
        }
        self.publication_scan = false;
        Ok(vec![])
    }

    /// Manually claim a topic publication even when no `Publication` record
    /// exists yet, then let the route run the publisher off the engine lock.
    pub fn publish_topic(
        &mut self,
        hub: &EventsHub,
        topic_id: u64,
    ) -> Result<Publication, ApiError> {
        let topic = self
            .store
            .topic(topic_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Topic not found."))?;
        if topic.archived {
            return Err(ApiError::conflict(
                "Restore the archived topic before publishing.",
            ));
        }
        let config = self.store.report_publishing().clone();
        if config.repository.trim().is_empty() {
            return Err(ApiError::invalid("Publishing is not configured."));
        }
        publish_runtime::validate_config(&config)
            .map_err(|error| ApiError::invalid(format!("Publishing is not configured: {error}")))?;
        if let Some(current) =
            publish_runtime::current_publication_index(self.store.publications(), topic_id)
        {
            let status = self.store.publications()[current].status.clone();
            if PUBLISHING_STATES.contains(&status.as_str()) {
                return Err(ApiError::conflict("This publication is already running."));
            }
        }
        if let Some(reason) = self
            .store
            .topic_publication_blocker_with_mode(topic_id, false)
        {
            return Err(ApiError::conflict(reason));
        }
        let (title, markdown) = self
            .store
            .topic_share_content_with_mode(topic_id, false)
            .ok_or_else(|| ApiError::invalid("This topic has no report to publish."))?;
        let fingerprint = publish_runtime::fingerprint(&config, &title, &markdown);
        let backup = self.store.clone();
        let id = match publish_runtime::claim_publication(
            &mut self.store,
            topic_id,
            config,
            title,
            markdown,
            fingerprint,
        ) {
            Ok(id) => id,
            Err(error) => {
                self.store = backup;
                self.bootstrap_cache = None;
                return Err(ApiError::internal(error));
            }
        };
        let publication = {
            let publication = self
                .store
                .publication_mut(&id)
                .ok_or_else(|| ApiError::internal("Publication claim disappeared."))?;
            publication.status = "Publishing".into();
            publication.message.clear();
            publication.clone()
        };
        if let Err(error) = self.commit(hub) {
            self.store = backup;
            self.bootstrap_cache = None;
            return Err(error);
        }
        self.publication_scan = true;
        Ok(publication)
    }

    pub fn publication_for_retry(
        &mut self,
        hub: &EventsHub,
        id: &str,
    ) -> Result<Publication, ApiError> {
        let publication = self
            .store
            .publications()
            .iter()
            .find(|publication| publication.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Publication not found."))?;
        if publication.status == "Publishing" {
            return Err(ApiError::conflict("This publication is already running."));
        }
        publish_runtime::validate_config(&publication.config)
            .map_err(|error| ApiError::invalid(format!("Publishing is not configured: {error}")))?;
        self.transactional(hub, |store| {
            let publication = store
                .publication_mut(id)
                .ok_or_else(|| ApiError::not_found("Publication not found."))?;
            publication.status = "Publishing".into();
            publication.message.clear();
            Ok(publication.clone())
        })
    }

    pub fn finish_publication(
        &mut self,
        hub: &EventsHub,
        id: &str,
        outcome: publish_runtime::PublishOutcome,
    ) -> Result<(), ApiError> {
        let now = chrono::Utc::now().timestamp();
        self.transactional(hub, |store| {
            let publication = store
                .publication_mut(id)
                .ok_or_else(|| ApiError::not_found("Publication not found."))?;
            publication.commit = outcome
                .commit
                .clone()
                .or_else(|| publication.commit.clone());
            let (status, message) = match outcome.page {
                Some(publish_runtime::PageCheck::Online) => ("Online", String::new()),
                Some(publish_runtime::PageCheck::Awaiting(message)) => {
                    ("Pushed · awaiting deployment", message)
                }
                Some(publish_runtime::PageCheck::AccessError(message)) => {
                    ("Pushed · site access error", message)
                }
                None if publication.commit.is_some() => (
                    "Pushed · site access error",
                    "Report pushed to GitHub successfully. Page verification stopped.".to_string(),
                ),
                None => ("Failed", outcome.error.unwrap_or_default()),
            };
            publication.status = status.into();
            publication.message = message;
            if publication.status == "Online" {
                let publication = publication.clone();
                store.activate_notification_jobs(&publication, now);
            }
            Ok(())
        })
    }

    /// Insert a publication record without a publisher round-trip. This is a
    /// deterministic seam for integration tests that verify report delivery URLs.
    #[doc(hidden)]
    pub fn seed_publication(
        &mut self,
        hub: &EventsHub,
        publication: Publication,
    ) -> Result<(), ApiError> {
        self.transactional(hub, |store| {
            store.push_publication(publication);
            Ok(())
        })
    }

    fn pending_notifications(&mut self, hub: &EventsHub) -> Result<Vec<SideEffect>, ApiError> {
        if notification_runtime::load_credentials().is_err() {
            return Ok(vec![]);
        }
        let mut effects = Vec::new();
        let ids: Vec<String> = self
            .store
            .notification_jobs()
            .iter()
            .filter(|job| {
                job.status == planning_core::notification::JOB_PENDING && job.attempts < 4
            })
            .take(2)
            .map(|job| job.id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(effects);
        }
        let now = chrono::Utc::now().timestamp();
        self.transactional(hub, |store| {
            for id in &ids {
                if let Some(job) = store.notification_job_mut(id) {
                    job.status = planning_core::notification::JOB_SENDING.into();
                    job.attempts = job.attempts.saturating_add(1);
                    job.last_error.clear();
                    job.updated_at = now;
                }
            }
            Ok(())
        })?;
        effects.extend(ids.into_iter().map(SideEffect::Notify));
        Ok(effects)
    }

    pub fn notification_for_retry(
        &mut self,
        hub: &EventsHub,
        id: &str,
    ) -> Result<String, ApiError> {
        let job = self
            .store
            .notification_jobs()
            .iter()
            .find(|job| job.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Notification job not found."))?;
        if job.status == planning_core::notification::JOB_SENDING {
            return Err(ApiError::conflict("This notification is already sending."));
        }
        self.transactional(hub, |store| {
            if let Some(job) = store.notification_job_mut(id) {
                job.status = planning_core::notification::JOB_PENDING.into();
                job.attempts = 0;
                job.last_error.clear();
            }
            Ok(())
        })?;
        Ok(id.to_string())
    }

    pub fn notification_snapshot(
        &self,
        id: &str,
    ) -> Result<
        (
            planning_core::notification::NotificationJob,
            planning_core::notification::NotificationConfig,
        ),
        ApiError,
    > {
        let job = self
            .store
            .notification_jobs()
            .iter()
            .find(|job| job.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Notification job not found."))?;
        Ok((job, self.store.notification_config().clone()))
    }

    pub fn finish_notification(
        &mut self,
        hub: &EventsHub,
        id: &str,
        outcome: Result<notification_runtime::NotificationOutcome, String>,
    ) -> Result<(), ApiError> {
        let now = chrono::Utc::now().timestamp();
        self.transactional(hub, |store| {
            if let Some(job) = store.notification_job_mut(id) {
                match outcome {
                    Ok(outcome) => {
                        job.status = outcome.status;
                        job.sent_chunks = job.sent_chunks.saturating_add(outcome.sent_chunks);
                        job.last_error = outcome.error;
                    }
                    Err(error) => {
                        job.status = planning_core::notification::JOB_FAILED.into();
                        job.last_error = error;
                    }
                }
                job.updated_at = now;
            }
            Ok(())
        })
    }

    // ------------------------------------------------------------------
    // Settings and discovery
    // ------------------------------------------------------------------

    pub fn apply_settings(
        &mut self,
        hub: &EventsHub,
        update: SettingsUpdate,
    ) -> Result<Value, ApiError> {
        let result = self.transactional(hub, |store| {
            if let Some(config) = update.research_config {
                store.set_research_config(config);
            }
            if let Some(profiles) = update.model_profiles {
                store.replace_model_profiles(profiles);
            }
            if let Some(active) = update.active_model_profile {
                match active {
                    Some(name) => {
                        if !store
                            .model_profiles()
                            .iter()
                            .any(|profile| profile.name == name)
                        {
                            return Err(ApiError::invalid("Unknown model profile."));
                        }
                        store.apply_model_profile(&name);
                    }
                    None => store.set_active_model_profile(None),
                }
            }
            if let Some(publishing) = update.report_publishing {
                if !publishing.repository.trim().is_empty() {
                    publish_runtime::validate_config(&publishing).map_err(ApiError::invalid)?;
                }
                store.set_report_publishing(publishing);
            }
            if let Some(config) = update.notification_config {
                store.set_notification_config(config);
            }
            if let Some(limit) = update.max_concurrent_runs {
                store.set_max_concurrent_runs(limit.clamp(1, MAX_CONCURRENT_RUNS));
            }
            store.research_config_mut().ego_lite_enabled = false;
            Ok(json!({
                "max_concurrent_runs": store.max_concurrent_runs(),
                "active_model_profile": store.active_model_profile(),
            }))
        })?;
        self.publication_scan = true;
        Ok(result)
    }

    pub fn discovery_paths(&self) -> (String, String, PathBuf) {
        (
            self.config.opencode_path.clone(),
            self.config.codex_path.clone(),
            self.config.data_dir.clone(),
        )
    }

    pub fn command_response(&self, result: Value) -> CommandResponse {
        CommandResponse {
            server_rev: self.server_rev,
            result,
        }
    }
}

fn run_runtime_paths(data_dir: &Path, run_id: u64) -> opencode::RunRuntimePaths {
    opencode::RunRuntimePaths {
        run_id,
        lease_dir: data_dir.join("session-leases"),
        event_dir: data_dir.join("run-events"),
    }
}

fn assign_run_id(store: &mut Store, run: &mut AgentRun) -> Result<(), ApiError> {
    let id = store
        .allocate_run_id()
        .ok_or_else(|| ApiError::internal("No run identifiers remain."))?;
    run.id = id;
    Ok(())
}

fn prepare_planning_dispatch(
    store: &Store,
    opencode_path: &Path,
    run: &mut AgentRun,
) -> Result<(), ApiError> {
    if let Some(previous) = store.resume_candidate(run) {
        run.session_id = previous.session_id.clone();
        run.prompt = format!(
            "Continue this planning attempt in the existing session. The previous attempt did not finish. Reuse verified context and return the complete required result.\n\n{}",
            run.prompt
        );
    } else if run.agent == "OpenCode" && opencode::supports_standalone(opencode_path) {
        run.session_id = Some(opencode::new_session_id());
    }
    run.queued_at = opencode::timestamp();
    run.started_at.clear();
    run.status = "Queued".into();
    Ok(())
}

fn prepare_execution_dispatch(
    store: &Store,
    opencode_path: &Path,
    run: &mut AgentRun,
) -> Result<(), ApiError> {
    if run.project_plan.is_none() && run.planning_owner.is_none() {
        let target = store
            .execution_directory(run.task_id)
            .map_err(ApiError::invalid)?;
        let source = store
            .workspace_source(run.task_id)
            .map_err(ApiError::invalid)?;
        if !target.exists() {
            fs::create_dir_all(&target).map_err(|error| {
                ApiError::internal(format!("Cannot create task working folder: {error}"))
            })?;
        }
        let directory = target.canonicalize().unwrap_or(target);
        let directory_text = directory.to_string_lossy().into_owned();
        let previous_directory = run.directory.clone();
        if previous_directory != directory_text {
            run.prompt = run.prompt.replace(
                &format!("Project directory: {previous_directory}\n"),
                &format!("Project directory: {directory_text}\n"),
            );
        }
        run.directory = directory_text;
        run.workspace_source = source;
    }
    if let Some(previous) = store.resume_candidate(run) {
        run.session_id = previous.session_id.clone();
        run.prompt = format!(
            "Continue this task in the existing session. The previous attempt did not finish. Inspect existing work and reuse verified evidence; do not repeat completed external actions unnecessarily.\n\n{}",
            run.prompt
        );
    } else if run.agent == "OpenCode" && opencode::supports_standalone(opencode_path) {
        run.session_id = Some(opencode::new_session_id());
    }
    run.queued_at = opencode::timestamp();
    run.started_at.clear();
    run.status = "Queued".into();
    Ok(())
}

fn prepare_materials(
    store: &Store,
    run: &mut AgentRun,
    attachment_backend: &AttachmentBackend,
) -> Result<Vec<PathBuf>, ApiError> {
    if run.research_kind == Some(ResearchKind::Collect) && run.planning_owner.is_none() {
        let allow_external_actions = store.research_config().allow_external_actions;
        let runtime = if search::gateway_ready() {
            CollectionRuntime::Search
        } else {
            CollectionRuntime::Unavailable
        };
        let instructions = search::instructions(&run.agent);
        append_collection_prompt(
            &mut run.prompt,
            runtime,
            &ResearchPromptContext {
                agent: &run.agent,
                allow_browser: false,
                allow_model_native_search: true,
                allow_external_actions,
                search_instructions: Some(&instructions),
                browser_instructions: None,
            },
        )
        .map_err(ApiError::internal)?;
    }
    let mut materials = vec![];
    let mut pending = vec![run.task_id];
    let mut visited = vec![];
    while let Some(id) = pending.pop() {
        if visited.contains(&id) {
            continue;
        }
        visited.push(id);
        let Some(task) = store.task(id) else {
            return Err(ApiError::invalid(
                "A material dependency is missing. Restore the task before running.",
            ));
        };
        materials.extend(task.attachments.clone());
        pending.extend(task.parent_id);
        if let Some(research) = &task.research {
            pending.extend(&research.depends_on);
        }
    }
    materials.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    materials.dedup_by(|left, right| left.relative_path == right.relative_path);
    if materials.len() > 24 {
        return Err(ApiError::invalid(
            "A run can carry at most 24 materials. Reduce the dependency chain.",
        ));
    }
    let mut files = Vec::with_capacity(materials.len());
    for material in &materials {
        files.push(
            attachment_backend
                .resolve(material)
                .map_err(|error| ApiError::invalid(format!("Attachment unavailable: {error}")))?,
        );
    }
    run.attachments = materials;
    research::write_dependency_files(store, run).map_err(ApiError::internal)?;
    if run.prompt.len() > 240_000 {
        return Err(ApiError::invalid(
            "Run context is too large. Reduce the research scope or prior reports.",
        ));
    }
    Ok(files)
}

fn apply_server_settings(store: &mut Store, config: &ServerConfig) {
    if store.opencode_path() != &config.opencode_path {
        store.set_opencode_path(config.opencode_path.clone());
    }
    if store.research_config().codex_path != config.codex_path {
        store.research_config_mut().codex_path = config.codex_path.clone();
    }
    if store.research_config().ego_lite_enabled {
        store.research_config_mut().ego_lite_enabled = false;
    }
    if store.max_concurrent_runs() != config.max_concurrent_runs {
        store.set_max_concurrent_runs(config.max_concurrent_runs);
    }
    if store.default_model().is_empty() {
        let model = config
            .default_model
            .clone()
            .unwrap_or_else(|| "opencode/default".into());
        store.set_default_model(model);
    }
    if let Some(agent) = config.default_agent.clone() {
        store.research_config_mut().default_agent = agent;
    }
}

fn ensure_project_directories(store: &mut Store, config: &ServerConfig) {
    let projects: Vec<(u64, String)> = store
        .projects()
        .iter()
        .filter(|project| project.kind == ProjectKind::User && project.directory.trim().is_empty())
        .map(|project| {
            (
                project.id,
                config
                    .project_directory(project.id)
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    for (id, directory) in projects {
        if fs::create_dir_all(&directory).is_ok()
            && let Some(project) = store.project_mut(id)
        {
            project.directory = directory;
        }
    }
}

fn restore_managed_project_directories(store: &Store, config: &ServerConfig) {
    for project in store.projects() {
        if project.kind != ProjectKind::User || project.directory.trim().is_empty() {
            continue;
        }
        let path = Path::new(&project.directory);
        if config.is_server_managed_project_dir(path, project.id) && !path.exists() {
            if let Err(error) = fs::create_dir_all(path) {
                tracing::warn!(
                    project = project.id,
                    directory = %path.display(),
                    %error,
                    "cannot recreate managed project directory"
                );
            }
        }
    }
}

fn recover_publications(store: &mut Store) {
    let ids: Vec<String> = store
        .publications()
        .iter()
        .filter(|publication| PUBLISHING_STATES.contains(&publication.status.as_str()))
        .map(|publication| publication.id.clone())
        .collect();
    for id in ids {
        if let Some(publication) = store.publication_mut(&id) {
            publication.status = if publication.commit.is_some() {
                "Pushed · site access error"
            } else {
                "Interrupted"
            }
            .into();
            publication.message = if publication.commit.is_some() {
                "Publishing was interrupted after GitHub accepted the report. Verify the page before retrying.".into()
            } else {
                "Publishing was interrupted. Retry safely using the same report URL.".into()
            };
        }
    }
}

fn remove_managed_directory(path: &Path) -> Result<(), ApiError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            fs::remove_dir_all(path).map_err(|error| {
                ApiError::internal(format!("Cannot remove managed project directory: {error}"))
            })
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ApiError::internal(format!(
            "Cannot inspect project directory: {error}"
        ))),
    }
}

fn scoped_edit_api_error(error: planning_core::scoped_edit::ScopedEditError) -> ApiError {
    match error {
        planning_core::scoped_edit::ScopedEditError::Rejected(message) => {
            ApiError::invalid(message)
        }
        planning_core::scoped_edit::ScopedEditError::Conflict(message) => {
            ApiError::conflict(message)
        }
    }
}

/// A configured agent path may be a bare command name. Resolve it through
/// `PATH` and, on Unix, require an executable permission bit so a stale or
/// non-executable download is not advertised as available.
fn is_executable(path: &str) -> bool {
    let path = path.trim();
    if path.is_empty() {
        return false;
    }
    let configured = Path::new(path);
    let resolved = if configured.is_absolute() || configured.components().count() > 1 {
        Some(configured.to_path_buf())
    } else {
        std::env::var_os("PATH").and_then(|value| {
            std::env::split_paths(&value)
                .map(|directory| directory.join(path))
                .find(|candidate| candidate.is_file())
        })
    };
    let Some(resolved) = resolved else {
        return false;
    };
    if !resolved.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        resolved
            .metadata()
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::is_executable;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn executable_check_requires_the_unix_exec_bit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("opencode");
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable(&path.to_string_lossy()));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable(&path.to_string_lossy()));
    }

    #[test]
    fn executable_check_rejects_missing_and_empty_paths() {
        assert!(!is_executable(""));
        assert!(!is_executable("   "));
        assert!(!is_executable("/nonexistent/opencode-binary"));
    }
}

use super::*;

impl TaskApp {
    pub(crate) fn session_lease_dir(&self) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|root| root.join("session-leases"))
    }
    pub(crate) fn run_event_dir(&self) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|root| root.join("run-events"))
    }
    pub(crate) fn run_runtime_paths(&self, run_id: u64) -> Option<opencode::RunRuntimePaths> {
        let root = self.workspace_root.as_ref()?;
        Some(opencode::RunRuntimePaths {
            run_id,
            lease_dir: root.join("session-leases"),
            event_dir: root.join("run-events"),
        })
    }
    pub(crate) fn cleanup_run_event_files(&self, run_id: u64) {
        if let Some(dir) = self.run_event_dir() {
            opencode::cleanup_run_event_files(&dir, run_id);
        }
    }
    pub fn discovering_codex_models(&self) -> bool {
        self.codex_discovery.is_some()
    }
    pub fn discover_codex_models(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            self.discover_server_agents(cx);
            return;
        }
        if self.codex_discovery.is_some() {
            return;
        }
        let executable = PathBuf::from(&self.store.research_config().codex_path);
        let (tx, rx) = mpsc::channel();
        self.codex_discovery = Some(rx);
        self.codex_status = "Checking Codex…".into();
        std::thread::spawn(move || {
            let _ = tx.send(crate::codex::discover(&executable));
        });
        self.start_pump(cx);
        cx.notify();
    }
    #[cfg(feature = "qa")]
    pub(crate) fn complete_discovery_for_qa(
        &mut self,
        rx: mpsc::Receiver<(PathBuf, Discovery)>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.discovery = Some(rx);
        self.poll_runtime(cx)
    }
    pub fn discover_models(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            self.discover_server_agents(cx);
            return;
        }
        if self.discovery.is_some() {
            return;
        }
        let executable = PathBuf::from(self.executable_input.read(cx).value().trim());
        if executable.as_os_str().is_empty() {
            self.error = "Set the path to your OpenCode executable.".into();
            cx.notify();
            return;
        }
        self.store
            .set_opencode_path(executable.to_string_lossy().into_owned());
        let directory = self
            .store
            .projects()
            .iter()
            .find(|p| p.id == self.connection_project)
            .map(|p| PathBuf::from(&p.directory))
            .filter(|p| p.is_dir())
            .or_else(|| self.workspace_root.as_ref().map(|p| p.join("workspace")))
            .unwrap_or_else(|| std::env::temp_dir());
        let (tx, rx) = mpsc::channel();
        self.discovery = Some(rx);
        self.connection_status = "Connecting to OpenCode…".into();
        std::thread::spawn(move || {
            let result = opencode::discover(&executable, &directory);
            let _ = tx.send((executable, result));
        });
        self.start_pump(cx);
        cx.notify();
    }
    pub(crate) fn ready_to_run(&mut self, cx: &mut Context<Self>) -> bool {
        if self.workspace_required {
            self.error = "Set up your workspace first.".into();
            cx.notify();
            return false;
        }
        if self.attachment_import.is_some() {
            self.error = "Wait for materials to finish importing before running.".into();
            cx.notify();
            return false;
        }
        if self.planning_attachment_import.is_some() {
            self.error = "Wait for plan materials to finish importing before running.".into();
            cx.notify();
            return false;
        }

        if self.storage.is_none() || !self.storage_error.is_empty() {
            self.error = "Local storage must be available before starting a real run.".into();
            cx.notify();
            return false;
        }
        true
    }
    pub fn start_run(&mut self, id: u64, cx: &mut Context<Self>) {
        let _ = self.start_run_with_navigation(id, true, cx);
    }

    /// Batch callers need to distinguish a durably queued run from an accepted
    /// admission whose run record is intentionally not inserted until ACK.
    pub(crate) fn start_run_background_submission(
        &mut self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> RunSubmission {
        self.start_run_with_navigation(id, false, cx)
    }

    fn start_run_with_navigation(
        &mut self,
        id: u64,
        navigate: bool,
        cx: &mut Context<Self>,
    ) -> RunSubmission {
        let inflight_before: std::collections::BTreeSet<u64> = self
            .dispatch_inflight
            .values()
            .map(|entry| entry.id.run_id)
            .collect();
        if self.server_research_mode() {
            if let Err(error) = self.submit_server_command(
                "Starting the research step on the central server",
                crate::server_client::ServerCommand::StartTask { task: id },
                cx,
            ) {
                self.error = error;
                cx.notify();
            }
            return RunSubmission::Rejected;
        }
        self.store.reconcile_goal_approvals();
        self.error.clear();
        self.task_start_feedback = None;
        if self.store.task_is_archived(id) {
            self.error = "Restore the archived topic or goal before executing.".into();
        } else if self.recovery_blocks_task(id) {
            self.error =
                "Check this task’s previous session in the topic or goal before starting again."
                    .into();
        } else if self.task_running(id) {
            self.error =
                "This task is already running or queued. Open View progress to follow it.".into();
        } else if let Some(dispatch) = self.start_run_inner(id, cx) {
            if navigate {
                self.open_run_progress(dispatch);
            }
            return RunSubmission::Dispatched(dispatch);
        }
        if !self.error.is_empty() {
            self.task_start_feedback = Some((id, self.error.clone()));
            cx.notify();
            return RunSubmission::Rejected;
        }
        // A live admission was accepted into the multi-entry inflight map but
        // has not written the run record yet.
        if let Some(accepted) = self
            .dispatch_inflight
            .values()
            .find(|entry| !inflight_before.contains(&entry.id.run_id))
        {
            let submission = RunSubmission::PendingAdmission {
                run_id: accepted.id.run_id,
            };
            cx.notify();
            return submission;
        }
        // A retained intent is not a failed task. Keep the caller waiting so a
        // topic queue does not pause and no "could not start" warning is shown.
        if self.dispatch_waiting.is_some() {
            let run_id = self
                .pending_dispatch_reserved
                .as_ref()
                .map(|(_, run, _)| run.id)
                .unwrap_or(0);
            if run_id != 0 {
                let submission = RunSubmission::PendingAdmission { run_id };
                cx.notify();
                return submission;
            }
        }
        cx.notify();
        RunSubmission::Rejected
    }
    fn start_run_inner(&mut self, id: u64, cx: &mut Context<Self>) -> Option<RunDispatch> {
        if !self.ready_to_run(cx) || self.task_running(id) {
            return None;
        }
        let mut run = match self.store.prepare_run(id) {
            Ok(run) => run,
            Err(e) => {
                self.error = e;
                cx.notify();
                return None;
            }
        };
        let files = match self.prepare_run_materials(id, &mut run) {
            Ok(files) => files,
            Err(e) => {
                self.error = e;
                cx.notify();
                return None;
            }
        };
        self.launch_run(run, files, cx)
    }

    /// Open the progress surface requested by an explicit user command. Only
    /// callers that handled a user action use this; dispatch itself never routes.
    pub(crate) fn open_run_progress(&mut self, dispatch: RunDispatch) {
        self.show_run_result = true;
        if let Some(run) = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == dispatch.run_id)
        {
            let task = run.task_id;
            self.set_result_selection(Some(task), Some(dispatch.run_id));
            self.reveal_selected_run();
        }
    }

    /// Validate and prepare a run without changing the store, queue, undo or
    /// feedback. The existing launch checks live here; the durable dispatch
    /// commit and queue effect happen separately.
    pub(crate) fn prepare_run_dispatch(
        &mut self,
        mut run: AgentRun,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Option<PreparedRunDispatch> {
        if self.store.run_is_archived(&run) {
            self.error = "Restore the archived topic or goal before executing.".into();
            cx.notify();
            return None;
        }
        if self.recovery_blocks_run(&run) {
            self.error =
                "Check the previous session in the topic or goal before starting again.".into();
            cx.notify();
            return None;
        }
        if let Err(error) = self.check_workspace_directory(std::path::Path::new(&run.directory)) {
            self.error = error.clone();
            self.task_start_feedback = Some((run.task_id, error));
            cx.notify();
            return None;
        }
        let request_id = run.planning_owner.as_ref().map(|owner| owner.request_id);
        if self.dispatch_inflight.values().any(|entry| {
            entry.task_id == run.task_id
                && entry.project_plan == run.project_plan
                && (run.project_plan.is_none() || entry.request_id == request_id)
        }) {
            return None;
        }
        if self.store.runs().iter().any(|r| {
            r.task_id == run.task_id
                && r.project_plan == run.project_plan
                && (run.project_plan.is_none()
                    || self.store.request_for_run(r.id).map(|q| q.id)
                        == self.store.request_for_run(run.id).map(|q| q.id))
                && matches!(r.status.as_str(), "Queued" | "Running" | "Cancelling")
        }) {
            return None;
        }
        let inflight_max = self
            .dispatch_inflight
            .values()
            .map(|entry| entry.id.run_id)
            .max()
            .unwrap_or(0);
        if run.id <= inflight_max {
            run.id = inflight_max.saturating_add(1);
        }
        if run.project_plan.is_none() {
            run.workspace_source = match self.store.workspace_source(run.task_id) {
                Ok(source) => source,
                Err(error) => {
                    self.error = error;
                    cx.notify();
                    return None;
                }
            };
            match self.store.execution_directory(run.task_id) {
                Ok(path) => {
                    if let Err(error) = self.check_workspace_directory(&path) {
                        self.error = error;
                        cx.notify();
                        return None;
                    }
                    if let Err(e) = if run.workspace_source.is_none() {
                        std::fs::create_dir_all(&path)
                    } else {
                        Ok(())
                    } {
                        self.error = format!("Cannot create task working folder: {e}");
                        cx.notify();
                        return None;
                    }
                    let directory = path
                        .canonicalize()
                        .unwrap_or(path)
                        .to_string_lossy()
                        .into_owned();
                    run.prompt = run.prompt.replace(
                        &format!("Project directory: {}\n", run.directory),
                        &format!("Project directory: {directory}\n"),
                    );
                    run.directory = directory;
                }
                Err(e) => {
                    self.error = e;
                    cx.notify();
                    return None;
                }
            }
        }
        if let Some(previous) = self.store.resume_candidate(&run) {
            run.session_id = previous.session_id.clone();
            run.prompt = format!(
                "Continue this task in the existing session. The previous attempt did not finish. Inspect existing work and reuse verified evidence; do not repeat completed external actions unnecessarily. The current instructions and inputs below supersede earlier ones. Return the complete required result, not just a delta.\n\n{}",
                run.prompt
            );
            run.logs.push(format!(
                "[session] Will resume session from run {} when dispatched",
                previous.id
            ));
        } else if run.agent == "OpenCode" {
            run.session_id = Some(opencode::new_session_id());
        }
        let legacy_source = run.workspace_source.clone().or_else(|| {
            crate::scheduler::migrated_workspace_source(std::path::Path::new(&run.directory))
        });
        if let Some(source) = &legacy_source {
            run.prompt = format!(
                "Workspace migration: prior files have been copied from {source} to {}. Your current working directory is {}. Continue the existing session here. Treat old absolute paths in conversation history as legacy references: use the corresponding copied files in the current directory. Do not write to the legacy folder or other goals' folders.\n\n{}",
                run.directory, run.directory, run.prompt
            );
        }
        if self.workspace_root.is_some() {
            run.prompt = format!(
                "Workspace rule: the approved working directory is {}. Store all generated files here. Previous absolute paths in session history may refer to the old workspace; use the copied files in this directory. Do not write outputs outside this workspace.\n\n{}",
                run.directory, run.prompt
            );
        }
        run.queued_at = opencode::timestamp();
        run.started_at.clear();
        run.status = "Queued".into();
        Some(PreparedRunDispatch { run, files })
    }

    pub(crate) fn launch_intent_for(&self, run: &AgentRun) -> LaunchIntent {
        if let Some(owner) = &run.planning_owner {
            return LaunchIntent::RequestPlan {
                request_id: owner.request_id,
            };
        }
        if let Some(project) = run.project_plan {
            return LaunchIntent::ProjectPlan {
                project_id: project,
            };
        }
        LaunchIntent::Task(run.task_id)
    }

    pub(crate) fn launch_run(
        &mut self,
        run: AgentRun,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Option<RunDispatch> {
        let intent = self.launch_intent_for(&run);
        self.launch_run_with_intent(run, files, intent, cx)
    }

    pub(crate) fn launch_run_with_intent(
        &mut self,
        run: AgentRun,
        files: Vec<PathBuf>,
        intent: LaunchIntent,
        cx: &mut Context<Self>,
    ) -> Option<RunDispatch> {
        let prepared = self.prepare_run_dispatch(run, files, cx)?;
        self.commit_prepared_dispatch(prepared, intent, cx)
    }

    /// Commit the run in one staged store, then let the existing scheduler queue
    /// effect start. No run record is written by the effect itself.
    pub(crate) fn commit_prepared_dispatch(
        &mut self,
        prepared: PreparedRunDispatch,
        intent: LaunchIntent,
        cx: &mut Context<Self>,
    ) -> Option<RunDispatch> {
        // Resolve an earlier user command before preparing this dispatch. If it
        // still cannot save, preserve that pending intent and do not replace it
        // with a dispatch failure.
        if self.pending_commit.is_some()
            || self.pending_stop.is_some()
            || self.pending_dispatch.is_some()
        {
            self.retry_pending_saves(cx);
            if self.pending_commit.is_some()
                || self.pending_stop.is_some()
                || self.pending_dispatch.is_some()
            {
                let deferred = PendingDispatch {
                    intent: intent.clone(),
                    files: prepared.files.clone(),
                };
                if !self.deferred_dispatches.contains(&deferred) {
                    self.deferred_dispatches.push(deferred);
                }
                self.error = "Queued behind the previous pending change. This retry will start when that change is saved or discarded.".into();
                cx.notify();
                return None;
            }
        }
        let run_id = prepared.run.id;
        let task_id = prepared.run.task_id;
        let command = match &intent {
            LaunchIntent::RequestPlan { request_id } => {
                crate::domain_command::Command::DispatchRequestPlan {
                    request_id: *request_id,
                    run: prepared.run,
                }
            }
            LaunchIntent::ReportRegeneration { source_id, style } => {
                crate::domain_command::Command::DispatchRegeneration {
                    source_id: *source_id,
                    style: style.clone(),
                    run: prepared.run,
                }
            }
            LaunchIntent::Task(_) | LaunchIntent::ProjectPlan { .. } => {
                crate::domain_command::Command::DispatchRun { run: prepared.run }
            }
        };
        if self.dispatch_admission.is_some() {
            return self.admit_prepared_dispatch(command, intent, prepared.files, cx);
        }
        match self.execute_command(command, cx) {
            Ok(_) => {
                if let Some(entry) = self.queued_runs.iter_mut().find(|(id, _)| *id == run_id) {
                    entry.1 = prepared.files;
                }
                self.error.clear();
                self.toast = "Task queued · waiting for a research execution slot".into();
                self.start_pump(cx);
                cx.notify();
                Some(RunDispatch { run_id })
            }
            Err(error) => {
                // Retain only the typed intent. The next attempt rebuilds the
                // run/ids from the current authoritative request/source.
                self.pending_commit = None;
                self.pending_dispatch = Some(PendingDispatch {
                    intent,
                    files: prepared.files,
                });
                self.error = error.clone();
                self.task_start_feedback = Some((task_id, error));
                cx.notify();
                None
            }
        }
    }
    /// Research occupancy, computed by the shared runtime loop.
    pub(crate) fn research_slots_used(&self) -> usize {
        agent_runtime::research_runtime::research_slots_used(&self.active_runs, &self.store)
    }

    fn dispatch_runs(&mut self, cx: &mut Context<Self>) {
        // Admission QA records launches at the queue-effect boundary. Runtime
        // polling must not turn those fake launches into real agent processes.
        #[cfg(feature = "qa")]
        if self.qa_dispatch_fake.is_some() {
            return;
        }
        if !self.storage_error.is_empty() {
            return;
        }
        loop {
            let admission =
                agent_runtime::research_runtime::slot_admission(&self.active_runs, &self.store);
            if admission.research_full {
                break;
            }
            let next = self.queued_runs.iter().position(|(id, _)| {
                let candidate = self.store.runs().iter().find(|r| r.id == *id).unwrap();
                if admission.research_full {
                    return false;
                }
                // Research pool policy: cross-Topic concurrency with intra-Topic FIFO
                // for standalone persisted Active goals (not scheduled by TodoBatch).
                // Independent steps inside the same Goal may fan out concurrently.
                if candidate.project_plan.is_none() {
                    let candidate_goal = self
                        .store
                        .owning_research_goal(candidate.task_id)
                        .unwrap_or(candidate.task_id);
                    let owned_by_batch = self.todo_batch.as_ref().is_some_and(|batch| {
                        batch.state != crate::batch::BatchState::Finished
                            && batch.contains_pending(candidate_goal)
                    });
                    if !owned_by_batch
                        && self.store.goal_execution_state(candidate_goal).is_active()
                    {
                        let topic = self.store.execution_topic(candidate.task_id);
                        if !self.store.goal_is_active_topic_head(candidate_goal)
                            || self
                                .active_runs
                                .iter()
                                .filter_map(|active| {
                                    self.store.runs().iter().find(|run| run.id == active.id)
                                })
                                .chain(self.store.runs().iter().filter(|run| {
                                    run.status == "Recovering"
                                        && self.store.is_recovery_candidate(run)
                                }))
                                .any(|run| {
                                    let run_goal = self
                                        .store
                                        .owning_research_goal(run.task_id)
                                        .unwrap_or(run.task_id);
                                    run.project_plan.is_none()
                                        && self.store.execution_topic(run.task_id) == topic
                                        && run_goal != candidate_goal
                                        && self.store.goal_execution_state(run_goal).is_active()
                                })
                        {
                            return false;
                        }
                    }
                }
                if candidate.auto_retry_attempt > 0 {
                    if candidate.retry_delay_remaining(chrono::Utc::now().timestamp()) > 0 {
                        return false;
                    }
                    if self.todo_batch.as_ref().is_some_and(|batch| {
                        batch.run_ids.contains_key(id)
                            && batch.state != crate::batch::BatchState::Running
                    }) {
                        return false;
                    }
                }
                !self
                    .store
                    .runs()
                    .iter()
                    .filter(|r| {
                        self.store.is_recovery_candidate(r)
                            && !matches!(
                                self.recovery.checks.get(&r.id),
                                Some(crate::recovery::SessionCheck::Stopped)
                            )
                    })
                    .any(|running| self.store.run_conflicts(candidate, running))
                    && !self.active_runs.iter().any(|a| {
                        self.store
                            .runs()
                            .iter()
                            .find(|r| r.id == a.id)
                            .is_some_and(|running| self.store.run_conflicts(candidate, running))
                    })
            });
            let Some(index) = next else {
                break;
            };
            let (id, files) = self.queued_runs.remove(index);
            let Some(index) = self.store.runs().iter().position(|r| r.id == id) else {
                continue;
            };
            let run = self.store.runs()[index].clone();
            // Queued requests are snapshots. Never execute stale approvals or evidence.
            let historical_report_regeneration =
                crate::research::is_historical_report_regeneration(&run);
            let valid = if let Some(request) = self.store.request_for_run(run.id) {
                    self.store.request_plan_signature(request.id).ok().as_ref()
                        == Some(&run.input_signature)
                } else if let Some(project) = run.project_plan {
                    self.store.project_plan_signature(project).ok().as_ref()
                        == Some(&run.input_signature)
                } else if run.research_kind.is_some() {
                    if historical_report_regeneration {
                        self.store
                            .task(run.task_id)
                            .is_some_and(|task| !task.archived)
                    } else {
                        self.store.research_signature(run.task_id).as_ref()
                            == Some(&run.input_signature)
                            && !self.store.research_pending_approval(run.task_id)
                            && self.store.task(run.task_id).is_some_and(|t| {
                                !t.archived && !matches!(t.stage, Stage::Backlog | Stage::Cancelled)
                            })
                    }
                } else {
                    false
                };
            if !valid || self.store.run_is_archived(&run) {
                {
                    let run = self.store.run_at_mut(index).unwrap();
                    run.status = "Stale".into();
                    run.ended_at = Some(opencode::timestamp());
                    run.logs.push(
                        "[queue] Inputs or approval changed before execution; review and start again."
                            .into(),
                    );
                }
                self.complete_research_run(id, cx);
                continue;
            }
            let now = chrono::Utc::now().timestamp();
            if run.deadline_at.is_some_and(|deadline| now >= deadline) {
                {
                    let run = self.store.run_at_mut(index).unwrap();
                    run.status = "Stale".into();
                    run.ended_at = Some(opencode::timestamp());
                    run.logs.push(
                        "[run] Execution time limit reached before this attempt started.".into(),
                    );
                }
                self.complete_research_run(id, cx);
                continue;
            }
            if let Err(error) = self.check_workspace_directory(std::path::Path::new(&run.directory))
            {
                {
                    let run = self.store.run_at_mut(index).unwrap();
                    run.status = "Blocked".into();
                    run.ended_at = Some(opencode::timestamp());
                    run.logs.push(format!("[workspace] {error}"));
                    self.task_start_feedback = Some((run.task_id, error.clone()));
                }
                self.complete_research_run(id, cx);
                continue;
            }
            if let Some(source) = run.workspace_source.clone() {
                let (migration_result, log_line) = if !std::path::Path::new(&source).is_dir() {
                    (
                        std::fs::create_dir_all(&run.directory)
                            .map_err(|e| format!("Cannot create task working folder: {e}")),
                        "[workspace] Legacy research folder no longer exists; starting in the isolated task folder.",
                    )
                } else {
                    (
                        crate::scheduler::migrate_workspace(&source, &run.directory),
                        "[workspace] Legacy research files copied to the isolated goal folder; original files preserved.",
                    )
                };
                if let Err(error) = migration_result {
                    {
                        let run = self.store.run_at_mut(index).unwrap();
                        run.status = "Blocked".into();
                        run.ended_at = Some(opencode::timestamp());
                        run.logs.push(format!("[workspace] {error}"));
                        self.task_start_feedback = Some((run.task_id, error.clone()));
                    }
                    self.error = error.clone();
                    self.persist_if_changed(true);
                    self.complete_research_run(id, cx);
                    continue;
                }
                let run = self.store.run_at_mut(index).unwrap();
                run.workspace_source = None;
                run.logs.push(log_line.into());
            }
            if let Err(error) =
                crate::research::write_dependency_files(&self.store, &self.store.runs()[index])
            {
                {
                    let run = self.store.run_at_mut(index).unwrap();
                    run.status = "Blocked".into();
                    run.ended_at = Some(opencode::timestamp());
                    run.logs.push(format!("[workspace] {error}"));
                    self.task_start_feedback = Some((run.task_id, error.clone()));
                }
                self.persist_if_changed(true);
                self.complete_research_run(id, cx);
                continue;
            }
            self.store.refresh_queued_browser_control(index);
            let run = self.store.runs()[index].clone();
            let request = agent_runtime::research_runtime::ResearchRuntime::new(
                &mut self.active_runs,
                &mut self.queued_runs,
            )
            .build_request(&self.store, &run, files, true);
            self.store.run_at_mut(index).unwrap().status = "Running".into();
            self.store.run_at_mut(index).unwrap().started_at = opencode::timestamp();
            {
                let hard_deadline = now.saturating_add(crate::domain::RUN_TIMEOUT_SECONDS);
                let stored = self.store.run_at_mut(index).unwrap();
                stored.deadline_at = Some(
                    stored
                        .deadline_at
                        .map_or(hard_deadline, |deadline| deadline.min(hard_deadline)),
                );
            }
            self.persist_if_changed(true);
            if !self.storage_error.is_empty() {
                if let Some(stored) = self.store.run_at_mut(index) {
                    stored.status = "Queued".into();
                    stored.started_at.clear();
                    stored.deadline_at = run.deadline_at;
                }
                self.queued_runs.insert(0, (id, request.files));
                break;
            }
            let runtime = self.run_runtime_paths(id);
            let started = match self.store.runs()[index].agent.as_str() {
                "Codex" => crate::codex::start_with_runtime(request, runtime),
                "OpenCode" => opencode::start_with_runtime(request, false, runtime),
                agent => Err(format!("Unsupported agent: {agent}")),
            };
            match started {
                Ok(handle) => {
                    self.store.mark_research_running(id);
                    self.active_runs.push(ActiveRun {
                        id,
                        handle,
                        had_error: false,
                    });
                    self.toast = format!(
                        "{} research running · {} queued",
                        self.research_slots_used(),
                        self.queued_runs.len()
                    );
                }
                Err(e) => {
                    {
                        let run = self.store.run_at_mut(index).unwrap();
                        run.status = "Failed".into();
                        run.ended_at = Some(opencode::timestamp());
                        run.logs.push(format!("[error] {e}"));
                    }
                    self.error = e;
                    self.complete_research_run(id, cx);
                }
            }
            self.persist_if_changed(true);
        }
    }
    pub fn cancel_run_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.server_research_mode()
            && let Some(run) = self.store.runs().iter().find(|run| run.id == id)
        {
            let command = if run.task_id == 0 || run.planning_owner.is_some() {
                crate::server_client::ServerCommand::CancelRun { run: run.id }
            } else {
                crate::server_client::ServerCommand::CancelTask { task: run.task_id }
            };
            if let Err(error) = self.submit_server_command(
                "Stopping the research step on the central server",
                command,
                cx,
            ) {
                self.error = error;
                cx.notify();
            }
            return;
        }
        // A run can be durable but still between its receipt and the launch
        // claim/queue effect. It is in neither `active_runs` nor `queued_runs`,
        // so cancel it through the admission path; otherwise the later claim
        // would launch after Stop.
        let already_scheduled = self.active_runs.iter().any(|active| active.id == id)
            || self.queued_runs.iter().any(|(queued, _)| *queued == id);
        if !already_scheduled && self.cancel_pending_dispatch(id, cx) {
            return;
        }
        if let Some((reserved_intent, reserved_run, _)) = self
            .pending_dispatch_reserved
            .as_ref()
            .filter(|(_, run, _)| run.id == id)
            .cloned()
        {
            self.pending_dispatch_reserved = None;
            if self
                .pending_dispatch
                .as_ref()
                .is_some_and(|pending| pending.intent == reserved_intent)
            {
                self.pending_dispatch = None;
            }
            if let Some(goal) = self.store.owning_research_goal(reserved_run.task_id) {
                self.research_sequences.remove(&goal);
            }
            self.persist_if_changed(true);
            cx.notify();
            return;
        }
        if let Some(goal) = self.run_goal(id) {
            self.research_sequences.remove(&goal);
        }
        if let Some(active) = self.active_runs.iter().find(|a| a.id == id) {
            active.handle.cancel();
            if let Some(run) = self.store.run_mut(id) {
                run.status = "Cancelling".into();
                run.logs.push("[run] Cancellation requested".into());
            }
        } else if let Some(recovering_run) = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == id && run.status == "Recovering")
            .cloned()
        {
            let executable = PathBuf::from(self.store.agent_path(&recovering_run.agent));
            let lease_dir = self.session_lease_dir();
            let event_dir = self.run_event_dir();
            std::thread::spawn(move || {
                let _ = opencode::terminate_detached_session(
                    &executable,
                    &recovering_run,
                    lease_dir.as_deref(),
                    event_dir.as_deref(),
                );
            });
            if let Some(run) = self.store.run_mut(id) {
                run.status = "Cancelled".into();
                run.ended_at = Some(opencode::timestamp());
                run.logs.push(
                    "[run] Stop requested for a recovered session; terminating the detached process group."
                        .into(),
                );
            }
            self.recovery.checks.remove(&id);
        } else if let Some(index) = self.queued_runs.iter().position(|(run, _)| *run == id) {
            self.queued_runs.remove(index);
            if let Some(run) = self.store.run_mut(id) {
                run.status = "Cancelled".into();
                run.ended_at = Some(opencode::timestamp());
            }
            self.complete_research_run(id, cx);
        }
        self.persist_if_changed(true);
        cx.notify();
    }
    pub fn cancel_run(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.displayed_run_id() {
            self.cancel_run_id(id, cx);
        }
    }
    /// Stop any active, queued, or recovering run whose deadline has passed.
    pub(crate) fn enforce_active_run_deadlines(&mut self, now: i64, cx: &mut Context<Self>) {
        let mut ids: Vec<u64> = self.active_runs.iter().map(|run| run.id).collect();
        ids.extend(self.queued_runs.iter().map(|(id, _)| *id));
        ids.extend(self.recovery.checks.keys().copied().filter(|id| {
            self.store
                .runs()
                .iter()
                .find(|run| run.id == *id)
                .is_some_and(|run| run.status == "Recovering")
        }));
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            let Some(run) = self.store.runs().iter().find(|run| run.id == id).cloned() else {
                continue;
            };
            if !run.deadline_at.is_some_and(|deadline| now >= deadline) {
                continue;
            }
            let stopped_log = "[run] Execution time limit reached; stopping this attempt.";
            if run.status == "Recovering" || run.status == "Interrupted" {
                if let Some(value) = self.store.run_mut(id) {
                    value.status = "Cancelled".into();
                    value.ended_at = Some(crate::opencode::timestamp());
                    if !value.logs.iter().any(|line| line.contains("time limit")) {
                        value.logs.push(stopped_log.into());
                    }
                }
                self.recovery.checks.remove(&id);
                self.persist_if_changed(true);
            } else {
                if let Some(value) = self.store.run_mut(id)
                    && !value.logs.iter().any(|line| line.contains("time limit"))
                {
                    value.logs.push(stopped_log.into());
                }
                self.cancel_run_id(id, cx);
            }
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn runtime_pump_active(&self) -> bool {
        self.pumping
    }
    pub(crate) fn start_pump(&mut self, cx: &mut Context<Self>) {
        if self.pumping {
            return;
        }
        self.pumping = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let keep = this
                    .update(cx, |this, cx| this.poll_runtime(cx))
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }
    pub fn poll_runtime(&mut self, cx: &mut Context<Self>) -> bool {
        if self.startup.workspace_pending.is_some() {
            cx.notify();
        }
        self.poll_startup(cx);
        self.poll_pending_workspace_switch(cx);
        self.poll_dispatch_admissions(cx);
        self.poll_live_retry();
        self.poll_history_io(cx);
        self.drain_live_deferred_runtime(cx);
        self.finish_live_quit_drain(cx);
        self.enforce_active_run_deadlines(chrono::Utc::now().timestamp(), cx);
        self.poll_research_io(cx);
        self.poll_planning_attachments(cx);
        self.poll_material_jobs(cx);
        self.reconcile_orphaned_running(cx);
        self.poll_recovery(cx);
        if let Some(rx) = self.codex_discovery.as_ref() {
            match rx.try_recv() {
                Ok(result) => {
                    self.codex_discovery = None;
                    match result {
                        Ok(result) => {
                            self.codex_version = Some(result.version);
                            self.codex_models = result.models;
                            self.codex_status = result.status;
                        }
                        Err(error) => {
                            self.codex_status = error;
                            self.codex_models.clear();
                        }
                    }
                    cx.notify();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.codex_discovery = None;
                    self.codex_status = "Codex model discovery stopped unexpectedly.".into();
                    self.codex_models.clear();
                    cx.notify();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = self.discovery.as_ref() {
            match rx.try_recv() {
                Ok((executable, result)) => {
                    self.discovery = None;
                    match result {
                        Ok((version, models)) => {
                            self.opencode_version =
                                Some((executable.to_string_lossy().into_owned(), version));
                            self.connection_status =
                                format!("{} local models available", models.len());
                            self.available_models = models;
                            self.error.clear();
                        }
                        Err(e) => {
                            self.connection_status = e;
                            self.available_models.clear();
                        }
                    }
                    cx.notify();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.discovery = None;
                    self.connection_status = "Model discovery stopped unexpectedly.".into();
                    self.available_models.clear();
                    cx.notify();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let drained = agent_runtime::research_runtime::drain_collect(
            &mut self.active_runs,
            &mut self.queued_runs,
            &mut self.store,
        );
        let changed = drained.changed;
        if let Some(toast) = drained.toast {
            self.toast = toast;
        }
        for id in drained.completed {
            self.complete_research_run(id, cx);
        }
        self.advance_todo_batch(cx);
        self.advance_active_goals(cx);
        self.dispatch_runs(cx);
        self.poll_report_publishing(cx);
        self.poll_notifications(cx);
        if self.queued_runs.iter().any(|(id, _)| {
            self.store
                .runs()
                .iter()
                .any(|run| run.id == *id && run.auto_retry_attempt > 0)
        }) {
            cx.notify();
        }
        if changed {
            cx.notify();
        }
        if self.persist_if_changed(false) {
            cx.notify();
        }
        let queued_runtime_work = !self.queued_runs.is_empty();
        #[cfg(feature = "qa")]
        let queued_runtime_work = queued_runtime_work && self.qa_dispatch_fake.is_none();
        let keep = !self.active_runs.is_empty()
            || queued_runtime_work
            || self.startup.pending.is_some()
            || self.startup.workspace_pending.is_some()
            || self.discovery.is_some()
            || self.codex_discovery.is_some()
            || self.ego_probe.is_some()
            || self.attachment_import.is_some()
            || self.publishing_job.is_some()
            || self.notification_job.is_some()
            // Material verification/cleanup is active external work. Human
            // approval (`pending_material_edit`) is intentionally excluded.
            || self.pending_material_job.is_some()
            || self.recovery_pending()
            || self.quit_requested
            || self.window_close_requested
            || self.dispatch_pump_pending()
            || self.live_needs_pump();
        if !keep {
            self.pumping = false;
        }
        keep
    }
}

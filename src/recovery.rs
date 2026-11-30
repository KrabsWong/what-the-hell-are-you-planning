//! Read-only startup reconciliation and explicit resumption of previously started goals.
use crate::{
    app::{Scope, TaskApp},
    batch::BatchState,
    controls::*,
    domain::{AgentRun, Stage, Store},
    opencode,
    research::ResearchKind,
    views::*,
};
use gpui_kit::{
    component::{
        Disableable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};

fn recovery_title(id: impl Into<ElementId>, text: String, cx: &App) -> Button {
    let colors = crate::appearance::palette(cx);
    Button::new(id)
        .ghost()
        .custom(
            ButtonCustomVariant::new(cx)
                .color(rgba(0).into())
                .foreground(rgb(colors.accent).into())
                .hover(rgb(colors.hover).into())
                .active(rgb(colors.accent_surface).into()),
        )
        .h_auto()
        .min_h(px(28.))
        .px_1()
        .py_1()
        .self_start()
        .max_w_full()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_left()
                .whitespace_normal()
                .child(text),
        )
}

use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SessionCheck {
    Checking,
    Running,
    Stopped,
    Complete(String),
    Unknown(String),
}
#[derive(Default)]
pub(crate) struct Recovery {
    pub checks: BTreeMap<u64, SessionCheck>,
    receiver: Option<mpsc::Receiver<(u64, SessionCheck)>>,
    next_check: Option<Instant>,
    queue: Vec<(u64, Vec<u64>)>,
}

// OpenCode 2.2 can store the CLI argument as a quoted string, twice. Match
// only exact encodings of this request; never accept substrings or unrelated turns.
fn request_matches(text: &str, prompt: &str) -> bool {
    if text == prompt {
        return true;
    }
    let quoted = format!("\"{}\"", prompt.replace('"', "\\\""));
    text == quoted || text == format!("{quoted} {quoted}")
}

// A session can contain several attempts. Never import a previous attempt's result.
fn parse_transcript(value: &Value, prompt: &str) -> Result<SessionCheck, String> {
    let value = value.get("data").unwrap_or(value);
    let messages = value
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("Unsupported session transcript")?;
    let Some(start) = messages.iter().rposition(|m| {
        m["type"] == "user"
            && m["text"]
                .as_str()
                .is_some_and(|text| request_matches(text, prompt))
    }) else {
        return Err(
            "The saved request was not found in this session. Review before retrying.".into(),
        );
    };
    if messages[start + 1..].iter().any(|m| m["type"] == "user") {
        return Err("This session contains a newer request. Review before retrying.".into());
    }
    let tail = &messages[start + 1..];
    let Some(idle) = tail.last().filter(|m| m["type"] == "idle") else {
        return Ok(SessionCheck::Stopped);
    };
    if idle["outcome"] != "succeeded" {
        return Ok(SessionCheck::Stopped);
    }
    let output = tail
        .iter()
        .rev()
        .find(|m| m["type"] == "assistant")
        .and_then(|m| m["content"].as_array())
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.trim().is_empty())
        .ok_or("Completed session has no final text")?;
    Ok(SessionCheck::Complete(output))
}
fn inspect(executable: &Path, run: &AgentRun) -> SessionCheck {
    inspect_in(executable, run, None, None)
}

pub(crate) fn inspect_in(
    executable: &Path,
    run: &AgentRun,
    lease_dir: Option<&Path>,
    event_dir: Option<&Path>,
) -> SessionCheck {
    if run.agent == "Codex" {
        return inspect_codex_in(run, lease_dir);
    }
    let Some(session) = &run.session_id else {
        return SessionCheck::Stopped;
    };
    let has_runtime_meta = event_dir
        .and_then(|dir| opencode::read_run_meta(dir, run.id))
        .is_some();
    // Queued work has no admitted prompt to reconcile unless a detached process
    // already wrote runtime metadata before the crash.
    if run.started_at.is_empty() && !has_runtime_meta {
        return SessionCheck::Stopped;
    }
    let directory = Path::new(&run.directory);
    let result = (|| -> Result<SessionCheck, String> {
        let canonical = directory.canonicalize().map_err(|e| e.to_string())?;
        let request = opencode::Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: executable.into(),
            directory: canonical,
            model: String::new(),
            prompt: String::new(),
            title: String::new(),
            files: vec![],
            session_id: Some(session.clone()),
        };
        // Check both the workspace lease and the legacy /tmp lease first.
        // The child inherits the lease even when its original UI process crashes.
        #[cfg(unix)]
        let mut _leases = Vec::new();
        #[cfg(unix)]
        for dir in [lease_dir, None] {
            if dir.is_none() && lease_dir.is_none() {
                // Avoid double-checking None when lease_dir is None.
                if !_leases.is_empty() {
                    continue;
                }
            }
            match opencode::lock_session_in(&request, dir) {
                Ok(lease) => _leases.push(lease),
                Err(error) if error.starts_with("This OpenCode session is still running") => {
                    return Ok(SessionCheck::Running);
                }
                Err(error) => return Err(error),
            }
        }
        // Fast path: if the detached child finished writing a complete direct
        // file-backed event log, import it directly without calling the CLI.
        if let Some(output) =
            event_dir.and_then(|dir| opencode::parse_event_log_output(dir, run.id, false))
        {
            return Ok(SessionCheck::Complete(output));
        }
        let active: Value = serde_json::from_str(&opencode::capture(
            executable,
            directory,
            &["api", "session.active"],
        )?)
        .map_err(|e| e.to_string())?;
        let active = active["data"]
            .as_object()
            .ok_or("Unsupported session activity response")?;
        if active.contains_key(session) {
            return Ok(SessionCheck::Running);
        }
        let raw = opencode::capture(executable, directory, &["session", "export", session])?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        parse_transcript(&value, &run.prompt)
    })();
    result.unwrap_or_else(SessionCheck::Unknown)
}
// Every Codex child inherits an attempt lease, including before thread.started.
// Recovery deliberately avoids reading Codex's private rollout schema. Once stopped,
// the saved thread ID can be resumed explicitly by the normal dispatcher.
pub(crate) fn inspect_codex(run: &AgentRun) -> SessionCheck {
    inspect_codex_in(run, None)
}

pub(crate) fn inspect_codex_in(run: &AgentRun, lease_dir: Option<&Path>) -> SessionCheck {
    if run.started_at.is_empty() {
        return SessionCheck::Stopped;
    }
    let directory = match Path::new(&run.directory).canonicalize() {
        Ok(path) => path,
        Err(error) => {
            return SessionCheck::Unknown(format!(
                "Cannot inspect Codex working directory: {error}"
            ));
        }
    };
    let request = opencode::Request {
        agent: None,
        browser_executable: None,
        gateway_url: None,
        executable: Default::default(),
        directory,
        model: run.model.clone(),
        prompt: run.prompt.clone(),
        title: run.task_title.clone(),
        files: vec![],
        session_id: run.session_id.clone(),
    };
    #[cfg(unix)]
    {
        for dir in [lease_dir, None] {
            match crate::codex::lock_attempt_in(&request, dir) {
                Ok(_lease) => {}
                Err(error) if error.contains("session is still running") => {
                    return SessionCheck::Running;
                }
                Err(error) => return SessionCheck::Unknown(error),
            }
            if lease_dir.is_none() {
                break;
            }
        }
        SessionCheck::Stopped
    }
    #[cfg(not(unix))]
    {
        let _ = (request, lease_dir);
        SessionCheck::Stopped
    }
}

impl Store {
    // Superseded attempts are history, not live resource owners.
    pub(crate) fn is_recovery_candidate(&self, run: &AgentRun) -> bool {
        matches!(run.status.as_str(), "Interrupted" | "Recovering")
            && !self
                .runs()
                .iter()
                .any(|newer| newer.id > run.id && crate::scheduler::same_task(newer, run))
    }
    pub(crate) fn paused_project_goals(&self) -> Vec<(u64, Vec<u64>)> {
        let mut projects: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for task in self.tasks() {
            if self.task_is_archived(task.id)
                || task.automation_id.is_some()
                || task.stage.is_closed()
                || task.parent_id.is_some()
                || !task
                    .research
                    .as_ref()
                    .is_some_and(|r| r.kind == ResearchKind::Goal)
            {
                continue;
            }
            let interrupted = self
                .tasks()
                .iter()
                .filter(|t| t.research.as_ref().is_some_and(|r| r.goal_id == task.id))
                .any(|t| {
                    self.runs()
                        .iter()
                        .rev()
                        .find(|r| r.task_id == t.id && r.project_plan.is_none())
                        .is_some_and(|r| matches!(r.status.as_str(), "Interrupted" | "Recovering"))
                });
            if interrupted && !self.goal_tasks_complete(task.id) {
                projects.entry(task.project_id).or_default().push(task.id);
            }
        }
        projects.into_iter().collect()
    }

    /// Only the current interrupted planning attempt belongs in recovery. A
    /// request that already produced goals, or whose newer attempt superseded an
    /// older interruption, is history rather than paused work.
    pub(crate) fn paused_planning_attempts(&self) -> Vec<&AgentRun> {
        self.runs()
            .iter()
            .filter(|run| {
                run.project_plan.is_some()
                    && !self.run_is_automation_owned(run)
                    && !self.run_is_archived(run)
                    && matches!(run.status.as_str(), "Interrupted" | "Recovering")
                    && self.planning_attempt_is_current(run.id)
                    && self.request_for_run(run.id).is_some_and(|request| {
                        request.goal_ids.is_empty() && !self.request_is_archived(request)
                    })
            })
            .collect()
    }
}

/// Running rows with no live child process are stale after a lost completion
/// event. They must become recovery candidates instead of occupying a task and
/// blocking a fresh attempt with a duplicate run ID.
fn orphaned_running_ids(store: &Store, active: &[u64], queued: &[u64]) -> Vec<u64> {
    store
        .runs()
        .iter()
        .filter(|run| {
            run.status == "Running" && !active.contains(&run.id) && !queued.contains(&run.id)
        })
        .map(|run| run.id)
        .collect()
}

impl TaskApp {
    pub(crate) fn reconcile_orphaned_running(&mut self, cx: &mut Context<Self>) {
        if self.storage.is_none() || self.startup.workspace_pending.is_some() {
            return;
        }
        let active: Vec<u64> = self.active_runs.iter().map(|run| run.id).collect();
        let queued: Vec<u64> = self.queued_runs.iter().map(|(id, _)| *id).collect();
        let stale = orphaned_running_ids(&self.store, &active, &queued);
        if stale.is_empty() {
            return;
        }
        for id in stale {
            if let Some(run) = self.store.run_mut(id) {
                run.status = "Interrupted".into();
                run.ended_at = Some(crate::opencode::timestamp());
                let message = "[interrupted] The run process is no longer active. Inspect the working folder before retrying.";
                if !run.logs.iter().any(|line| line == message) {
                    run.logs.push(message.into());
                }
            }
        }
        self.persist_if_changed(true);
        self.check_interrupted_sessions(cx);
        cx.notify();
    }
}
impl TaskApp {
    pub(crate) fn resume_request_understanding(&mut self, id: u64, cx: &mut Context<Self>) {
        let eligible = self.store.latest_request_attempt(id).filter(|run| {
            run.status == "Interrupted"
                && crate::request_planning::is_understanding_run(run)
                && self.store.request_needs_understanding(id)
                && self.store.planning_attempt_is_current(run.id)
        });
        let Some(previous) = eligible else {
            self.error = "This understanding attempt is no longer available to resume. Review the current research request.".into();
            cx.notify();
            return;
        };
        if !matches!(
            self.recovery.checks.get(&previous.id),
            Some(SessionCheck::Stopped)
        ) {
            self.error = "Check the previous session before resuming the understanding.".into();
            self.check_interrupted_sessions(cx);
            cx.notify();
            return;
        }
        match self.store.prepare_request_plan(id) {
            Ok(run) => {
                let restarting = self.store.resume_candidate(&run).is_none();
                self.retry_research_request_without_navigation(id, cx);
                if restarting && self.error.is_empty() {
                    self.toast = "Restarting interrupted understanding from saved context".into();
                }
            }
            Err(error) => {
                self.error = error;
                cx.notify();
            }
        }
    }

    pub(crate) fn check_interrupted_sessions(&mut self, cx: &mut Context<Self>) {
        if self.recovery.receiver.is_some() {
            return;
        }
        let runs: Vec<_> = self
            .store
            .runs()
            .iter()
            .filter(|run| self.store.is_recovery_candidate(run))
            .cloned()
            .collect();
        if runs.is_empty() {
            self.recovery.next_check = None;
            return;
        }
        let executables: Vec<_> = runs
            .iter()
            .map(|run| self.store.agent_path(&run.agent).to_owned())
            .collect();
        let lease_dir = self.session_lease_dir();
        let event_dir = self.run_event_dir();
        let (tx, rx) = mpsc::channel();
        for run in &runs {
            self.recovery.checks.insert(run.id, SessionCheck::Checking);
        }
        self.recovery.receiver = Some(rx);
        self.recovery.next_check = None;
        std::thread::spawn(move || {
            for (run, executable) in runs.into_iter().zip(executables) {
                let check = inspect_in(
                    Path::new(&executable),
                    &run,
                    lease_dir.as_deref(),
                    event_dir.as_deref(),
                );
                if tx.send((run.id, check)).is_err() {
                    break;
                }
            }
        });
        self.start_pump(cx);
        cx.notify();
    }
    pub(crate) fn recovery_blocks_run(&self, run: &AgentRun) -> bool {
        self.store
            .runs()
            .iter()
            .rev()
            .find(|r| crate::scheduler::same_task(r, run))
            .is_some_and(|r| {
                matches!(r.status.as_str(), "Interrupted" | "Recovering")
                    && !matches!(self.recovery.checks.get(&r.id), Some(SessionCheck::Stopped))
            })
    }
    pub(crate) fn recovery_blocks_task(&self, task: u64) -> bool {
        self.store
            .runs()
            .iter()
            .rev()
            .find(|r| r.task_id == task && r.project_plan.is_none())
            .is_some_and(|r| {
                matches!(r.status.as_str(), "Interrupted" | "Recovering")
                    && !matches!(self.recovery.checks.get(&r.id), Some(SessionCheck::Stopped))
            })
    }
    pub(crate) fn recovery_pending(&self) -> bool {
        self.recovery.receiver.is_some()
            || self.recovery.next_check.is_some()
            || !self.recovery.queue.is_empty()
    }
    #[cfg(feature = "qa")]
    pub(crate) fn recovery_check_in_flight(&self) -> bool {
        self.recovery.receiver.is_some() || self.recovery.next_check.is_some()
    }
    pub(crate) fn poll_recovery(&mut self, cx: &mut Context<Self>) {
        let mut updates = vec![];
        let mut disconnected = false;
        if let Some(rx) = &self.recovery.receiver {
            loop {
                match rx.try_recv() {
                    Ok(update) => updates.push(update),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.recovery.receiver = None;
        }
        for (id, check) in updates {
            let current = self
                .store
                .runs()
                .iter()
                .find(|r| r.id == id)
                .is_some_and(|r| matches!(r.status.as_str(), "Interrupted" | "Recovering"));
            if !current {
                continue;
            }
            let expired_regeneration = self
                .store
                .runs()
                .iter()
                .find(|run| run.id == id)
                .is_some_and(|run| {
                    crate::automation_runtime::expired_regeneration(
                        &self.store,
                        run,
                        Self::automation_now(),
                    )
                });
            if expired_regeneration {
                if let Some(run) = self.store.run_mut(id) {
                    run.status = "Cancelled".into();
                    run.ended_at = Some(opencode::timestamp());
                    if !run.logs.iter().any(|line| line.contains("time limit")) {
                        run.logs.push(
                            "[automation] Recovered report regeneration exceeded its own time limit; the previous successful report is preserved."
                                .into(),
                        );
                    }
                }
                self.recovery.checks.remove(&id);
                self.persist_if_changed(true);
                cx.notify();
                continue;
            }
            if let SessionCheck::Complete(output) = &check {
                {
                    let run = self.store.run_mut(id).unwrap();
                    run.output = output.clone();
                    run.status = "Succeeded".into();
                    run.ended_at = Some(opencode::timestamp());
                    run.logs.push("[recovery] Imported completed session output; validating against the saved inputs.".into());
                }
                self.finalize_research_run(id, cx);
                self.publishing_scan_requested = true;
                self.persist_if_changed(true);
                if self.storage_error.is_empty() {
                    self.cleanup_run_event_files(id);
                }
                self.auto_open_completed_task_result(id, cx);
            }
            if !matches!(check, SessionCheck::Complete(_)) {
                let run = self.store.run_mut(id).unwrap();
                run.status = if check == SessionCheck::Running {
                    "Recovering"
                } else {
                    "Interrupted"
                }
                .into();
                if check == SessionCheck::Running {
                    run.ended_at = None;
                }
                let message = match &check {
                    SessionCheck::Running => format!("[recovery] Previous session is still running in {}. Monitoring without starting another run.", run.agent),
                    SessionCheck::Stopped => "[recovery] Previous session has stopped. Resume explicitly from Paused projects.".to_string(),
                    SessionCheck::Unknown(error) => format!("[recovery] Session check could not complete: {error}"),
                    _ => String::new(),
                };
                if !message.is_empty() && !run.logs.iter().any(|line| line == &message) {
                    run.logs.push(message);
                }
            }
            let automation_check = check.clone();
            self.recovery.checks.insert(id, check);
            self.apply_automation_recovery(id, &automation_check, cx);
            cx.notify();
        }
        if disconnected
            && self
                .recovery
                .checks
                .values()
                .any(|c| *c == SessionCheck::Running)
        {
            self.recovery.next_check = Some(Instant::now() + Duration::from_secs(10));
        }
        if self
            .recovery
            .next_check
            .is_some_and(|at| Instant::now() >= at)
        {
            self.check_interrupted_sessions(cx);
        }
        if !self.recovery.queue.is_empty()
            && self.active_runs.is_empty()
            && self.queued_runs.is_empty()
            && self
                .todo_batch
                .as_ref()
                .is_none_or(|b| b.state != BatchState::Running)
        {
            let (project, goals) = self.recovery.queue.remove(0);
            let goals: Vec<_> = goals
                .into_iter()
                .filter(|id| self.recoverable_goal(*id))
                .collect();
            if !goals.is_empty() {
                self.begin_goal_batch(project, goals, cx);
            }
            cx.notify();
        }
    }
    /// Session verification must advance the owning automation, not only update the
    /// research step. Unknown stays blocked unless an explicit retry already exists.
    fn apply_automation_recovery(
        &mut self,
        run_id: u64,
        check: &SessionCheck,
        cx: &mut Context<Self>,
    ) {
        let Some(occurrence) = self
            .store
            .runs()
            .iter()
            .find(|run| run.id == run_id)
            .and_then(|run| run.automation_occurrence_id)
        else {
            return;
        };
        let now = Self::automation_now();
        match check {
            SessionCheck::Complete(_) => {
                if let Err(error) = crate::automation_runtime::confirm_complete_recovery(
                    &mut self.store,
                    occurrence,
                ) {
                    self.error = format!("Automation recovery could not advance: {error}");
                    self.store.mark_automation_attention(
                        self.store
                            .occurrence(occurrence)
                            .map(|value| value.automation_id)
                            .unwrap_or_default(),
                        self.error.clone(),
                    );
                    self.persist_if_changed(true);
                    cx.notify();
                    return;
                }
                self.automation_after_run(occurrence, run_id, cx);
            }
            SessionCheck::Running => {
                // A terminal period must never be reopened by a leftover session:
                // it already ended (for example at its total time limit) and the
                // session cannot extend it. Keep monitoring the run so the UI can
                // report that it is still shutting down, but leave the period alone.
                if self
                    .store
                    .occurrence(occurrence)
                    .is_some_and(|value| value.status.is_terminal())
                {
                    if let Some(run) = self.store.run_mut(run_id) {
                        let note = "[automation] The period already ended; its background session is still running and cannot extend the period.";
                        if !run.logs.iter().any(|line| line == note) {
                            run.logs.push(note.into());
                        }
                    }
                    self.persist_if_changed(true);
                    cx.notify();
                    return;
                }
                if let Some(value) = self.store.occurrence_mut(occurrence)
                    && value.status != crate::automation::OccurrenceStatus::Running
                {
                    let _ = value.transition(
                        crate::automation::OccurrenceStatus::Running,
                        Some(crate::automation::OccurrenceReason::new(
                            crate::automation::SkipCode::VerificationRequired,
                            "The original session is still running; monitoring without starting another run.",
                        )),
                    );
                }
                self.persist_if_changed(true);
            }
            SessionCheck::Stopped => {
                let retry = crate::automation_runtime::reconcile_occurrence(
                    &mut self.store,
                    occurrence,
                    crate::automation_runtime::SessionState::Stopped,
                    now,
                );
                if let Ok(commit) = retry {
                    self.persist_if_changed(true);
                    if self.storage_error.is_empty() {
                        for id in commit.retry {
                            self.enqueue_automation_occurrence(id, cx);
                        }
                    }
                }
            }
            SessionCheck::Checking => {}
            SessionCheck::Unknown(_) => {
                let retry = crate::automation_runtime::reconcile_occurrence(
                    &mut self.store,
                    occurrence,
                    crate::automation_runtime::SessionState::Unknown,
                    now,
                );
                if let Ok(commit) = retry {
                    self.persist_if_changed(true);
                    if self.storage_error.is_empty() {
                        for id in commit.retry {
                            self.enqueue_automation_occurrence(id, cx);
                        }
                    }
                }
            }
        }
    }

    fn recoverable_goal(&self, goal: u64) -> bool {
        self.store.task(goal).is_some_and(|t| {
            !self.store.task_is_archived(t.id)
                && t.automation_id.is_none()
                && t.stage == Stage::InProgress
        }) && self.store.goal_execution_approved(goal)
            && !self.store.goal_tasks_complete(goal)
            && !self.goal_busy(goal)
            && !self.store.tasks().iter().any(|t| {
                t.research.as_ref().is_some_and(|r| r.goal_id == goal)
                    && self.recovery_blocks_task(t.id)
            })
    }
    pub(crate) fn resume_projects(&mut self, project: Option<u64>, cx: &mut Context<Self>) {
        if !self.ready_to_run(cx) || self.recovery.receiver.is_some() {
            return;
        }
        if self
            .todo_batch
            .as_ref()
            .is_some_and(|b| b.state == BatchState::Running)
            || !self.recovery.queue.is_empty()
        {
            self.error = "Pause the current batch before resuming projects.".into();
            cx.notify();
            return;
        }
        self.recovery.queue = self
            .store
            .paused_project_goals()
            .into_iter()
            .filter(|(id, _)| project.is_none_or(|p| p == *id))
            .map(|(id, goals)| {
                (
                    id,
                    goals
                        .into_iter()
                        .filter(|g| self.recoverable_goal(*g))
                        .collect::<Vec<_>>(),
                )
            })
            .filter(|(_, goals)| !goals.is_empty())
            .collect();
        self.toast = format!(
            "{} projects queued for recovery · completed results will be reused",
            self.recovery.queue.len()
        );
        self.poll_recovery(cx);
        self.start_pump(cx);
        cx.notify();
    }
    pub(crate) fn prune_archived_recovery_queue(&mut self) {
        for (_, goals) in &mut self.recovery.queue {
            goals.retain(|id| !self.store.task_is_archived(*id));
        }
        self.recovery.queue.retain(|(_, goals)| !goals.is_empty());
    }
    pub(crate) fn stop_recovery_queue(&mut self) {
        self.cancel_recovery_checks();
        self.recovery.queue.clear();
    }

    /// Drop an in-flight session check. The sender belongs to the spawned
    /// inspection thread; dropping the receiver makes its next send fail and
    /// ends the check without importing later results.
    pub(crate) fn cancel_recovery_checks(&mut self) {
        self.recovery.receiver = None;
        self.recovery.next_check = None;
        self.recovery
            .checks
            .retain(|_, check| matches!(check, SessionCheck::Stopped));
    }

    /// Stop one paused goal without requiring its background session to report
    /// back. The durable cancellation is explicit; an external session may
    /// still finish separately and will no longer be monitored.
    pub(crate) fn cancel_paused_goal(&mut self, goal: u64, cx: &mut Context<Self>) {
        let children = self.store.research_children(goal);
        let runs: Vec<AgentRun> = self
            .store
            .runs()
            .iter()
            .filter(|run| children.contains(&run.task_id))
            .cloned()
            .collect();
        let live: Vec<u64> = runs
            .iter()
            .filter(|run| matches!(run.status.as_str(), "Queued" | "Running" | "Cancelling"))
            .map(|run| run.id)
            .collect();
        let recovering: Vec<u64> = runs
            .iter()
            .filter(|run| {
                matches!(run.status.as_str(), "Recovering" | "Interrupted")
                    && self.store.is_recovery_candidate(run)
            })
            .map(|run| run.id)
            .collect();
        for id in live {
            self.cancel_run_id(id, cx);
        }
        for id in recovering {
            if let Some(recovering_run) = self
                .store
                .runs()
                .iter()
                .find(|r| r.id == id && r.status == "Recovering")
                .cloned()
            {
                let executable = std::path::PathBuf::from(self.store.agent_path(&recovering_run.agent));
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
            }
            if let Some(run) = self.store.run_mut(id) {
                run.status = "Cancelled".into();
                run.ended_at = Some(opencode::timestamp());
                run.logs.push(
                    "[run] Stop requested for a recovered session; terminating the detached process group."
                        .into(),
                );
            }
            self.recovery.checks.remove(&id);
        }
        self.store
            .set_goal_execution_state(goal, crate::research::GoalExecutionState::Idle);
        let command =
            crate::domain_command::Command::Edit(crate::domain_command::EditCommand::TaskStage {
                id: goal,
                stage: Stage::Cancelled,
            });
        match self.execute_command(command, cx) {
            Ok(_) => {
                self.error.clear();
                self.toast = "Goal cancelled · its external session is no longer monitored".into();
            }
            Err(error) => {
                self.error = error.clone();
                self.task_start_feedback = Some((goal, error));
            }
        }
        self.persist_if_changed(true);
        cx.notify();
    }

    fn cancel_paused_project(&mut self, project: u64, cx: &mut Context<Self>) {
        let goals: Vec<u64> = self
            .store
            .paused_project_goals()
            .into_iter()
            .filter(|(id, _)| *id == project)
            .flat_map(|(_, goals)| goals)
            .collect();
        for goal in goals {
            self.cancel_paused_goal(goal, cx);
        }
    }
    pub(crate) fn recovery_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut projects = self.store.paused_project_goals();
        let planning = self.store.paused_planning_attempts();
        for run in &planning {
            let project = run.project_plan.unwrap();
            if !projects.iter().any(|(id, _)| *id == project) {
                projects.push((project, vec![]));
            }
        }
        let checking = self.recovery.receiver.is_some();
        let can_resume = projects
            .iter()
            .any(|(_, goals)| goals.iter().any(|g| self.recoverable_goal(*g)))
            && !checking
            && self.recovery.queue.is_empty()
            && self
                .todo_batch
                .as_ref()
                .is_none_or(|b| b.state != BatchState::Running);
        let mut view = col().flex_shrink_0().p_6().gap_2()
            .child(row().justify_between().child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(selectable("Paused projects")))
                .child(row().gap_2().child(button("refresh-recovery", if checking { "Checking sessions…" } else { "Check progress" }).disabled(checking)
                    .on_click(cx.listener(|a, _, _, cx| a.check_interrupted_sessions(cx))))
                    .child(primary_button("resume-all-projects", "Resume all").disabled(!can_resume)
                    .on_click(cx.listener(|a, _, _, cx| a.resume_projects(None, cx))))))
            .child(label("Previously started goals only. Background sessions are checked before resuming. Completed results are reused; approvals and dependencies still apply.", cx))
            .child(self.todo_batch_bar(None, cx));
        if projects.is_empty() {
            view = view.child(label("No paused projects", cx));
        }
        for (project, goals) in projects {
            let name = self
                .store
                .projects()
                .iter()
                .find(|p| p.id == project)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let ready = goals.iter().any(|g| self.recoverable_goal(*g));
            view = view.child(
                row()
                    .flex_wrap()
                    .gap_3()
                    .pt_3()
                    .child(
                        recovery_title(("recovery-project", project), name, cx)
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .on_click(cx.listener(move |a, _, w, cx| {
                                a.navigate(Scope::Project(project), w, cx)
                            })),
                    )
                    .when(!goals.is_empty(), |d| {
                        d.child(
                            button(("resume-project", project), "Resume project")
                                .icon(assets::IconName::Play)
                                .disabled(!ready || !can_resume)
                                .tooltip(crate::i18n::tr("Resume approved, stopped goals. Running or unverified sessions cannot be restarted."))
                                .on_click(cx.listener(move |a, _, _, cx| {
                                    a.resume_projects(Some(project), cx)
                                })),
                        )
                        .child(
                            danger_button(("cancel-paused-project", project), "Cancel project")
                                .tooltip(crate::i18n::tr("Cancel every paused goal in this project. Saved results are kept; external sessions are no longer monitored."))
                                .on_click(cx.listener(move |a, _, _, cx| {
                                    a.cancel_paused_project(project, cx)
                                })),
                        )
                    }),
            );
            let mut topics: BTreeMap<Option<u64>, Vec<u64>> = BTreeMap::new();
            for goal in goals {
                topics
                    .entry(self.store.task_topic(goal).map(|t| t.id))
                    .or_default()
                    .push(goal);
            }
            for (topic_id, goals) in topics {
                let title = topic_id
                    .and_then(|id| self.store.topics().iter().find(|t| t.id == id))
                    .map(|t| t.display_name())
                    .unwrap_or_else(|| "Topic unavailable".into());
                view = view.child(
                    row().pl_4().child(
                        recovery_title(
                            format!("recovery-topic-{}", topic_id.unwrap_or(0)),
                            title,
                            cx,
                        )
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .disabled(topic_id.is_none())
                        .on_click(cx.listener(move |a, _, w, cx| {
                            if let Some(id) = topic_id {
                                a.navigate(Scope::Topic(id), w, cx);
                            }
                        })),
                    ),
                );
                for goal in goals {
                    let task = self.store.task(goal).unwrap();
                    let mut status = if self.store.goal_execution_approved(goal) {
                        "Paused · ready to resume".to_string()
                    } else {
                        "Needs review · approval changed".to_string()
                    };
                    for run in self.store.runs().iter().filter(|r| {
                        self.run_goal(r.id) == Some(goal) && self.store.is_recovery_candidate(r)
                    }) {
                        match self.recovery.checks.get(&run.id) {
                            Some(SessionCheck::Unknown(error)) => {
                                status = format!("Check failed · {error}");
                                break;
                            }
                            Some(SessionCheck::Running) => {
                                status = format!("Still running in {} · monitoring", run.agent)
                            }
                            Some(SessionCheck::Checking) | None => {
                                status = "Checking previous session…".into()
                            }
                            _ => {}
                        }
                    }
                    if self
                        .active_runs
                        .iter()
                        .any(|r| self.run_goal(r.id) == Some(goal))
                        || self
                            .queued_runs
                            .iter()
                            .any(|(id, _)| self.run_goal(*id) == Some(goal))
                    {
                        status = "Running in this app".into();
                    }
                    let children = self.store.research_children(goal);
                    let mut group = col()
                        .pl_8()
                        .gap_1()
                        .pb_2()
                        .child(
                            recovery_title(
                                ("recovery-goal", goal),
                                format!("{} · {}", self.store.identifier(task), task.title),
                                cx,
                            )
                            .w_full()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .on_click(cx.listener(move |a, _, w, cx| a.open_task(goal, w, cx))),
                        )
                        .child(label(status, cx).pl_1());
                    group = group.child(
                        danger_button(("cancel-recovery-goal", goal), "Stop goal")
                            .self_start()
                            .tooltip(crate::i18n::tr("Cancel this paused goal and stop monitoring its previous session. Saved results are kept."))
                            .on_click(cx.listener(move |a, _, _, cx| {
                                a.cancel_paused_goal(goal, cx)
                            })),
                    );
                    for child in children {
                        let task = self.store.task(child).unwrap();
                        let state = self.store.execution_status(child, self.todo_batch.as_ref());
                        let title = format!("{} · {}", self.store.identifier(task), task.title);
                        let row_label =
                            format!("{title} · {}", crate::i18n::tr_string(state.label()));
                        let hint = self
                            .store
                            .step_block_reason(child)
                            .unwrap_or_else(|| title.clone());
                        group = group.child(
                            row()
                                .pl_4()
                                .gap_2()
                                .min_h(px(28.))
                                .id(format!("recovery-step-row-{child}"))
                                .aria_label(crate::i18n::tr(row_label))
                                .child(state.icon_view(format!("recovery-step-icon-{child}"), cx))
                                .child(
                                    recovery_title(("recovery-step", child), title, cx)
                                        .text_sm()
                                        .min_w_0()
                                        .tooltip(crate::i18n::tr(hint))
                                        .on_click(cx.listener(move |a, _, w, cx| {
                                            a.open_task(child, w, cx)
                                        })),
                                ),
                        );
                    }
                    view = view.child(group);
                }
            }
            let requests: Vec<_> = planning
                .iter()
                .filter(|r| {
                    r.project_plan == Some(project) && !self.store.run_is_automation_owned(r)
                })
                .collect();
            if !requests.is_empty() {
                view = view.child(
                    div()
                        .pl_4()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(selectable("Planning requests · no plan generated yet")),
                );
            }
            for run in requests {
                let run_id = run.id;
                let request = self.store.request_for_run(run_id);
                let request_id = request.map(|request| request.id);
                let topic_id = request.and_then(|request| request.topic_id);
                let needs_understanding = request.is_some_and(|request| {
                    request.understanding_required
                        && !self.store.request_understanding_confirmed(request.id)
                });
                let session_stopped = matches!(
                    self.recovery.checks.get(&run_id),
                    Some(SessionCheck::Stopped)
                );
                let retry_disabled = checking || run.status == "Recovering";
                let destination = topic_id
                    .filter(|topic| {
                        self.store
                            .topics()
                            .iter()
                            .any(|candidate| candidate.id == *topic && !candidate.archived)
                    })
                    .map(|topic| ("Open topic", Scope::Topic(topic)))
                    .or_else(|| request.map(|_| ("Open project", Scope::Project(project))));
                let title = request
                    .map(|r| format!("Request {} · {}", r.id, r.input))
                    .unwrap_or_else(|| run.task_title.clone());
                let status = if run.status == "Recovering" {
                    "Planning in background"
                } else {
                    "Planning interrupted"
                };
                let detail = request
                    .map(|r| {
                        let date = crate::time_display::timestamp(&r.submitted_at);
                        format!("{date} · {}", crate::i18n::tr_string(&status))
                    })
                    .unwrap_or_else(|| status.into());
                view = view.child(
                    col()
                        .pl_8()
                        .gap_1()
                        .pb_2()
                        .child(
                            row()
                                .gap_3()
                                .flex_wrap()
                                .child(div().flex_1().min_w_0().whitespace_normal().child(selectable(title)))
                                .when_some(request_id, |row, request_id| {
                                    row.child(
                                        primary_button(
                                            ("recovery-request-plan", run_id),
                                            if checking {
                                                "Checking…"
                                            } else if !session_stopped {
                                                "Check progress"
                                            } else if needs_understanding {
                                                "Continue understanding"
                                            } else {
                                                "Retry planning"
                                            },
                                        )
                                        .icon(assets::IconName::Play)
                                        .disabled(retry_disabled)
                                        .tooltip(crate::i18n::tr(if checking {
                                            "Checking whether the previous planning session is still running."
                                        } else if retry_disabled {
                                            "The previous planning session is still being verified."
                                        } else if !session_stopped {
                                            "Check whether the previous planning session is still running before retrying."
                                        } else if needs_understanding {
                                            "Continue the current research understanding before goals are generated."
                                        } else {
                                            "Retry this saved request. Goals are not created until a valid plan is reviewed."
                                        }))
                                        .on_click(cx.listener(move |a, _, _, cx| {
                                            if !session_stopped {
                                                a.check_interrupted_sessions(cx);
                                            } else if needs_understanding {
                                                a.resume_request_understanding(request_id, cx);
                                            } else {
                                                a.retry_research_request(request_id, cx);
                                            }
                                        })),
                                    )
                                })
                                .when_some(destination, |row, (label, scope)| {
                                    row.child(
                                        quiet_button(
                                            ("recovery-request-destination", run_id),
                                            label,
                                        )
                                        .icon(assets::IconName::ArrowRight)
                                        .tooltip(crate::i18n::tr("Open the owning research area to review, replan, or archive this request."))
                                        .on_click(cx.listener(move |a, _, w, cx| {
                                            a.navigate(scope.clone(), w, cx)
                                        })),
                                    )
                                }),
                        )
                        .child(label(detail, cx)),
                );
            }
        }
        col()
            .id("recovery-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .child(view)
            .map(observed)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{SessionCheck, orphaned_running_ids, parse_transcript, request_matches};
    use crate::automation::{AutomationPolicy, AutomationShape};
    use crate::automation_schedule::{Schedule, ScheduleSpec};
    use crate::domain::{Stage, Store};
    use serde_json::json;
    #[test]
    fn recovery_checks_independent_requests_in_the_same_project() {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.set_default_model("fixture/model".into());
        let first = store
            .create_research_request(1, None, "Compare storage engines")
            .unwrap();
        let second = store
            .create_research_request(1, None, "Compare network protocols")
            .unwrap();
        let mut first_run = store.prepare_request_plan(first).unwrap();
        first_run.status = "Interrupted".into();
        store.push_run(first_run.clone());
        let mut second_run = store.prepare_request_plan(second).unwrap();
        second_run.status = "Interrupted".into();
        store.push_run(second_run.clone());
        assert!(store.is_recovery_candidate(&first_run));
        assert!(store.is_recovery_candidate(&second_run));
        let mut replacement = store.prepare_request_plan(first).unwrap();
        replacement.status = "Succeeded".into();
        store.push_run(replacement);
        assert!(!store.is_recovery_candidate(&first_run));
        assert!(store.is_recovery_candidate(&second_run));
    }

    #[test]
    fn paused_planning_only_lists_current_unplanned_requests() {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.set_default_model("fixture/model".into());
        let request = store
            .create_research_request(1, None, "Compare storage engines")
            .unwrap();

        let mut first = store.prepare_request_plan(request).unwrap();
        first.status = "Interrupted".into();
        let first_id = first.id;
        store.push_run(first);
        store.request_mut(request).unwrap().planning_run_id = Some(first_id);
        assert_eq!(
            store
                .paused_planning_attempts()
                .into_iter()
                .map(|run| run.id)
                .collect::<Vec<_>>(),
            vec![first_id]
        );

        let mut replacement = store.prepare_request_plan(request).unwrap();
        replacement.status = "Succeeded".into();
        let replacement_id = replacement.id;
        store.push_run(replacement);
        store.request_mut(request).unwrap().planning_run_id = Some(replacement_id);
        assert!(
            store.paused_planning_attempts().is_empty(),
            "a later attempt supersedes the interrupted history row"
        );

        let mut current_with_goals = store.prepare_request_plan(request).unwrap();
        current_with_goals.status = "Interrupted".into();
        let current_id = current_with_goals.id;
        store.push_run(current_with_goals);
        store.request_mut(request).unwrap().planning_run_id = Some(current_id);
        store.request_mut(request).unwrap().goal_ids.push(1);
        assert!(
            store.paused_planning_attempts().is_empty(),
            "a request that already produced goals is no longer paused planning"
        );

        let automation = store
            .create_automation_draft(
                1,
                AutomationShape::Research,
                "Filings".into(),
                "Track filings".into(),
                "A cited note".into(),
                Schedule {
                    spec: ScheduleSpec::Interval { minutes: 60 },
                    timezone: "UTC".into(),
                },
                AutomationPolicy::default(),
                None,
                1,
            )
            .unwrap();
        let automation_request = store
            .create_automation_request(automation, 1, "Track filings", "A cited note")
            .unwrap();
        let mut automation_run = store.prepare_request_plan(automation_request).unwrap();
        automation_run.status = "Interrupted".into();
        let automation_run_id = automation_run.id;
        store.push_run(automation_run);
        store
            .request_mut(automation_request)
            .unwrap()
            .planning_run_id = Some(automation_run_id);
        assert!(
            store.paused_planning_attempts().is_empty(),
            "automation planning belongs under Automations, not Paused projects"
        );
    }

    #[test]
    fn codex_recovery_uses_attempt_lease_even_before_session_event() {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.set_default_model("test/model".into());
        let goal = store
            .create_research_goal("Recovery".into(), "Scope".into(), 1)
            .unwrap();
        let mut run = store.prepare_run(goal).unwrap();
        run.agent = "Codex".into();
        run.prompt = crate::opencode::new_session_id();
        run.session_id = None;
        let request = crate::opencode::Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: Default::default(),
            directory: run.directory.clone().into(),
            model: run.model.clone(),
            prompt: run.prompt.clone(),
            title: run.task_title.clone(),
            files: vec![],
            session_id: None,
        };
        let lease = crate::codex::lock_attempt(&request).unwrap();
        let nonexistent = std::path::Path::new("/nonexistent/opencode-must-not-run");
        assert_eq!(super::inspect(nonexistent, &run), SessionCheck::Running);
        drop(lease);
        // Concurrent process tests can briefly inherit a lock descriptor between fork
        // and exec. Retry the release check for a bounded period (same pattern as the
        // workspace lock test) rather than treating that window as a leaked lease.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match super::inspect(nonexistent, &run) {
                SessionCheck::Stopped => break,
                other => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "Codex attempt lease was not released: {other:?}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        run.session_id = Some("codex-thread".into());
        assert_eq!(super::inspect(nonexistent, &run), SessionCheck::Stopped);
    }

    #[test]
    fn transcript_recovery_requires_matching_request_and_successful_end() {
        let transcript = json!({"messages":[{"type":"user","text":"old"},{"type":"assistant","content":[{"type":"text","text":"old output"}]},{"type":"idle","outcome":"succeeded"},{"type":"user","text":"current"}]});
        assert_eq!(
            parse_transcript(&transcript, "current").unwrap(),
            SessionCheck::Stopped
        );
        assert!(parse_transcript(&transcript, "old").is_err());
        assert!(parse_transcript(&transcript, "missing").is_err());
        let mut complete = transcript.clone();
        complete["messages"].as_array_mut().unwrap().extend([
            json!({"type":"assistant","content":[{"type":"text","text":"new output"}]}),
            json!({"type":"idle","outcome":"succeeded"}),
        ]);
        assert_eq!(
            parse_transcript(&complete, "current").unwrap(),
            SessionCheck::Complete("new output".into())
        );
        complete["messages"][5]["outcome"] = json!("interrupted");
        assert_eq!(
            parse_transcript(&complete, "current").unwrap(),
            SessionCheck::Stopped
        );
    }
    #[test]
    fn opencode_quoted_duplicate_request_is_recovered_without_accepting_other_requests() {
        let prompt = "Research\nSources: [{\"title\":\"Example\"}]\nReturn a report.";
        let quoted = format!("\"{}\"", prompt.replace('"', "\\\""));
        for text in [
            prompt.to_string(),
            quoted.clone(),
            format!("{quoted} {quoted}"),
        ] {
            assert!(request_matches(&text, prompt));
            let transcript = json!({"messages":[{"type":"user","text":text},{"type":"assistant","content":[{"type":"text","text":"completed report"}]},{"type":"idle","outcome":"succeeded"}]});
            assert_eq!(
                parse_transcript(&transcript, prompt).unwrap(),
                SessionCheck::Complete("completed report".into())
            );
        }
        assert!(!request_matches(&format!("prefix {prompt}"), prompt));
        assert!(!request_matches(&format!("{quoted} changed"), prompt));
    }
    #[test]
    fn recovery_excludes_unstarted_todo_archived_and_cancelled_goals() {
        let mut s = Store::empty();
        s.set_default_model("fixture/model".into());
        s.research_config_mut().models = std::array::from_fn(|_| "fixture/model".into());
        s.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        let a = s
            .create_research_goal("Started".into(), "Research".into(), 1)
            .unwrap();
        let b = s
            .create_research_goal("Backlog only".into(), "Research".into(), 1)
            .unwrap();
        s.task_mut(a).unwrap().stage = Stage::InProgress;
        s.extend_runs([{
            let mut run = crate::research::prepare_run(&s, a).unwrap();
            run.status = "Interrupted".into();
            run
        }]);
        s.task_mut(b).unwrap().stage = Stage::Backlog;
        assert_eq!(s.paused_project_goals(), vec![(1, vec![a])]);
        let topic = s.task_topic(a).unwrap().id;
        s.set_topic_archived(topic, true).unwrap();
        assert!(s.paused_project_goals().is_empty());
        assert!(s.task_is_archived(a));
        assert!(!s.task(a).unwrap().archived);
        assert!(!s.todo_batch_items(1).contains(&a));
        assert!(s.ready_research_tasks(a).is_err());
        assert!(s.prepare_run(a).is_err());
        s.set_topic_archived(topic, false).unwrap();
        assert_eq!(s.paused_project_goals(), vec![(1, vec![a])]);
        s.task_mut(a).unwrap().archived = true;
        assert!(s.paused_project_goals().is_empty());
        s.task_mut(a).unwrap().archived = false;
        s.task_mut(a).unwrap().stage = Stage::Cancelled;
        assert!(s.paused_project_goals().is_empty());
    }

    #[test]
    fn running_rows_without_a_child_process_are_orphaned() {
        let mut s = Store::empty();
        s.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        s.set_default_model("fixture/model".into());
        let goal = s
            .create_research_goal("Started".into(), "Research".into(), 1)
            .unwrap();
        let mut first_run = s.prepare_run(goal).unwrap();
        let first = first_run.id;
        first_run.status = "Running".into();
        s.push_run(first_run);
        let mut second_run = s.prepare_run(goal).unwrap();
        let second = second_run.id;
        second_run.status = "Running".into();
        s.push_run(second_run);
        for id in [first, second] {
            s.run_mut(id).unwrap().status = "Running".into();
        }

        assert_eq!(orphaned_running_ids(&s, &[first], &[]), vec![second]);
        assert_eq!(
            orphaned_running_ids(&s, &[first], &[second]),
            Vec::<u64>::new()
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_lease_and_file_backed_event_log_drive_detached_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "task-manager-recovery-file-{}",
            crate::opencode::new_session_id()
        ));
        let lease_dir = dir.join("session-leases");
        let event_dir = dir.join("run-events");
        std::fs::create_dir_all(&event_dir).unwrap();
        let canonical = dir.canonicalize().unwrap();

        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory = canonical.to_string_lossy().into_owned();
        store.set_default_model("test/model".into());
        let goal = store
            .create_research_goal("Detached recovery".into(), "Scope".into(), 1)
            .unwrap();
        let mut run = store.prepare_run(goal).unwrap();
        run.agent = "OpenCode".into();
        run.directory = canonical.to_string_lossy().into_owned();
        run.session_id = Some(crate::opencode::new_session_id());
        // Even if the app crashed before persisting started_at, meta.json proves launch.
        run.started_at.clear();
        let meta = crate::opencode::RunMeta {
            run_id: run.id,
            session_id: run.session_id.clone(),
            pid: std::process::id(),
            process_started_at: chrono::Utc::now().timestamp(),
            directory: run.directory.clone(),
        };
        std::fs::write(
            crate::opencode::meta_path(&event_dir, run.id),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();

        let probe = crate::opencode::Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: Default::default(),
            directory: canonical.clone(),
            model: run.model.clone(),
            prompt: run.prompt.clone(),
            title: run.task_title.clone(),
            files: vec![],
            session_id: run.session_id.clone(),
        };
        let lease = crate::opencode::lock_session_in(&probe, Some(&lease_dir)).unwrap();
        let nonexistent = std::path::Path::new("/nonexistent/opencode-must-not-run");

        // While the detached child holds the workspace lease, inspect_in must report Running.
        assert_eq!(
            super::inspect_in(nonexistent, &run, Some(&lease_dir), Some(&event_dir)),
            SessionCheck::Running
        );

        // Simulate the detached child finishing its JSONL event log and exiting.
        std::fs::write(
            crate::opencode::event_log_path(&event_dir, run.id),
            "{\"type\":\"text\",\"part\":{\"text\":\"recovered from file\"}}\n{\"type\":\"step_finish\",\"part\":{\"reason\":\"stop\"}}\n",
        )
        .unwrap();
        drop(lease);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match super::inspect_in(nonexistent, &run, Some(&lease_dir), Some(&event_dir)) {
                SessionCheck::Complete(text) => {
                    assert_eq!(text, "recovered from file");
                    break;
                }
                other => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "expected Complete from event log, got {other:?}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

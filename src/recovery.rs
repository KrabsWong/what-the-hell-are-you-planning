//! Desktop recovery glue. Pure reconciliation lives in `agent-runtime`.
pub use agent_runtime::recovery::*;
pub use planning_core::recovery_state::SessionCheck;

use crate::app::TaskApp;
use crate::batch::BatchState;
use crate::domain::{AgentRun, Stage, Store};
use crate::opencode;
use crate::research::ResearchKind;
use gpui_kit::*;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

impl TaskApp {
    pub(crate) fn reconcile_orphaned_running(&mut self, cx: &mut Context<Self>) {
        if self.storage.is_none() || self.startup.workspace_pending.is_some() {
            return;
        }
        let active: Vec<u64> = self.active_runs.iter().map(|run| run.id).collect();
        let queued: Vec<u64> = self.queued_runs.iter().map(|(id, _)| *id).collect();
        let stale: Vec<u64> = orphaned_running_ids(&self.store, &active, &queued)
            .into_iter()
            .filter(|id| {
                !self.server_research_mode()
                    || self
                        .store
                        .runs()
                        .iter()
                        .find(|run| run.id == *id)
                        .is_some_and(|run| self.store.run_is_automation_owned(run))
            })
            .collect();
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
        if !self.server_research_mode() {
            self.check_interrupted_sessions(cx);
        }
        cx.notify();
    }
}
impl TaskApp {
    pub(crate) fn resume_request_understanding(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.server_research_mode()
            && self.store.research_requests().iter().any(|request| {
                request.id == id && !self.store.request_is_automation_owned(request)
            })
        {
            if let Some(topic) = self
                .store
                .research_requests()
                .iter()
                .find(|request| request.id == id)
                .and_then(|request| request.topic_id)
            {
                if let Err(error) = self.submit_server_command(
                    "Resuming understanding on the central server",
                    crate::server_client::ServerCommand::Understand {
                        topic,
                        input: None,
                    },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                }
            }
            return;
        }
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
            .filter(|run| {
                !self.server_research_mode() || self.store.run_is_automation_owned(run)
            })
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
                if let Some(run) = self.store.run_mut(id) {
                    run.output = output.clone();
                    run.status = "Succeeded".into();
                    run.ended_at = Some(opencode::timestamp());
                    run.logs.push("[recovery] Imported completed session output; validating against the saved inputs.".into());
                } else {
                    self.recovery.checks.remove(&id);
                    continue;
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
                let Some(run) = self.store.run_mut(id) else {
                    self.recovery.checks.remove(&id);
                    continue;
                };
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
                    SessionCheck::Stopped => "[recovery] Previous session has stopped. Resume explicitly from the topic or goal.".to_string(),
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

//! Research-only execution loop shared by the desktop app and `planning-server`.
//!
//! The runtime owns the in-flight child processes and the queued run ids. It has
//! no UI types: callers supply the `Store`, a sink for completion/toast signals,
//! and the browser policy. Slot accounting, event draining, step completion
//! detection, request construction, and auto-retry decisions live here so the
//! server can run the same loop headlessly.

use crate::opencode;
use planning_core::domain::{AgentRun, Store};
use planning_core::research::ResearchKind;
use std::path::PathBuf;

pub struct ActiveRun {
    pub id: u64,
    pub handle: opencode::Running,
    pub had_error: bool,
}

/// One bounded drain of child output.
pub struct DrainOutcome {
    pub changed: bool,
    pub completed: Vec<u64>,
    pub toast: Option<String>,
    pub browser_paused: bool,
}

/// Callback seam for the host application. The desktop forwards completions to
/// its result pipeline; the server persists and broadcasts.
pub trait ResearchSink {
    fn run_completed(&mut self, run_id: u64);
    fn browser_paused(&mut self, message: &str);

    /// Transient assistant text as it arrives. Hosts that stream (the central
    /// server) forward it to connected clients; local callers ignore it.
    fn run_text(&mut self, _run_id: u64, _chunk: &str) {}

    /// One diagnostic/lifecycle log line. Hosts may stream it; the durable run
    /// row still records the slim log.
    fn run_diagnostic(&mut self, _run_id: u64, _line: &str) {}
}

/// A no-op sink for tests and callers that only need the drained outcome.
#[derive(Default)]
pub struct NullSink;

impl ResearchSink for NullSink {
    fn run_completed(&mut self, _run_id: u64) {}
    fn browser_paused(&mut self, _message: &str) {}
}

#[derive(Default)]
struct CollectingSink {
    completed: Vec<u64>,
    toast: Option<String>,
}

impl ResearchSink for CollectingSink {
    fn run_completed(&mut self, run_id: u64) {
        self.completed.push(run_id);
    }

    fn browser_paused(&mut self, message: &str) {
        self.toast = Some(message.to_string());
    }
}

/// Borrowed view over the host's run queue state.
pub struct ResearchRuntime<'a> {
    pub active_runs: &'a mut Vec<ActiveRun>,
    pub queued_runs: &'a mut Vec<(u64, Vec<PathBuf>)>,
}

impl<'a> ResearchRuntime<'a> {
    pub fn new(
        active_runs: &'a mut Vec<ActiveRun>,
        queued_runs: &'a mut Vec<(u64, Vec<PathBuf>)>,
    ) -> Self {
        Self {
            active_runs,
            queued_runs,
        }
    }

    /// Research occupancy. Automation steps keep only their own automation pool
    /// busy, even though both kinds share the same physical queue and resources.
    pub fn research_slots_used(&self, store: &Store) -> usize {
        research_slots_used(self.active_runs, store)
    }

    /// Automation occupancy: running periods plus any automation process still
    /// recovering. Queued periods and periods waiting for a retry do not consume
    /// a slot. Count once per occurrence so a period that is between steps still
    /// holds the slot it already owns.
    pub fn automation_slots_used(&self, store: &Store) -> usize {
        automation_slots_used(self.active_runs, store)
    }

    /// Drain up to 128 events per active child. A browser block cancels the
    /// child and asks research to continue with evidence gaps.
    pub fn drain_events(
        &mut self,
        store: &mut Store,
        sink: &mut impl ResearchSink,
    ) -> DrainOutcome {
        let mut outcome = DrainOutcome {
            changed: false,
            completed: vec![],
            toast: None,
            browser_paused: false,
        };
        let mut completed = vec![];
        for active in self.active_runs.iter_mut() {
            let events: Vec<_> = active.handle.events.try_iter().take(128).collect();
            if events.is_empty() {
                continue;
            }
            outcome.changed = true;
            if let Some(message) = events.iter().find_map(|event| match event {
                opencode::Event::BrowserBlocked(message) => Some(message.clone()),
                _ => None,
            }) {
                active.handle.cancel();
                outcome.browser_paused = true;
                outcome.toast = Some(format!(
                    "Browser paused; research will continue with evidence gaps. {message}"
                ));
                sink.browser_paused(&message);
            }
            for event in &events {
                match event {
                    opencode::Event::Text(text) => sink.run_text(active.id, text),
                    opencode::Event::Log(line) => sink.run_diagnostic(active.id, line),
                    _ => {}
                }
            }
            if let Some(run) = store.run_mut(active.id)
                && record_events(run, &mut active.had_error, events)
            {
                completed.push(active.id);
            }
        }
        self.active_runs.retain(|run| !completed.contains(&run.id));
        for id in completed {
            sink.run_completed(id);
            outcome.completed.push(id);
        }
        outcome
    }

    /// Build the agent request from the authoritative run row.
    pub fn build_request(
        &self,
        store: &Store,
        run: &AgentRun,
        files: Vec<PathBuf>,
        allow_browser: bool,
    ) -> opencode::Request {
        let browser_executable = (allow_browser
            && run.agent == "Codex"
            && run.research_kind == Some(ResearchKind::Collect)
            && store.research_config().ego_lite_enabled
            && crate::ego::executable(&store.research_config().ego_path).is_ok()
            && !store
                .owning_research_goal(run.task_id)
                .is_some_and(|goal| store.research_browser_handed_off(goal)))
        .then(|| PathBuf::from(&store.research_config().ego_path));
        opencode::Request {
            agent: None,
            browser_executable,
            gateway_url: crate::search::gateway_credentials().map(|(url, _)| url),
            files,
            session_id: run.session_id.clone(),
            executable: PathBuf::from(store.agent_path(&run.agent)),
            directory: PathBuf::from(&run.directory),
            model: run.model.clone(),
            prompt: run.prompt.clone(),
            title: run.task_title.clone(),
        }
    }

    /// Whether a finished attempt should be retried automatically.
    pub fn prepare_auto_retry(store: &mut Store, run_id: u64, now: i64) -> Option<AgentRun> {
        store.prepare_auto_retry(run_id, now)
    }

    pub fn has_active_work(&self) -> bool {
        !self.active_runs.is_empty() || !self.queued_runs.is_empty()
    }

    pub fn active(&self) -> &[ActiveRun] {
        self.active_runs
    }
}

/// Current pool occupancy against the configured concurrency limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotAdmission {
    pub research_full: bool,
    pub automation_full: bool,
}

/// Whether the shared runtime can admit a run into either pool.
pub fn slot_admission(active: &[ActiveRun], store: &Store) -> SlotAdmission {
    SlotAdmission {
        research_full: research_slots_used(active, store) >= store.concurrency_limit(),
        automation_full: automation_slots_used(active, store)
            >= store.automation_concurrency_limit(),
    }
}

/// No work can be admitted while both pools are full.
pub fn any_slot_available(active: &[ActiveRun], store: &Store) -> bool {
    let admission = slot_admission(active, store);
    !admission.research_full || !admission.automation_full
}

pub fn research_slots_used(active: &[ActiveRun], store: &Store) -> usize {
    let is_automation = |id: u64| {
        store
            .runs()
            .iter()
            .find(|run| run.id == id)
            .is_some_and(|run| store.run_is_automation_owned(run))
    };
    active
        .iter()
        .filter(|active| !is_automation(active.id))
        .count()
        + store
            .runs()
            .iter()
            .filter(|run| {
                run.automation_occurrence_id.is_none()
                    && run.status == "Recovering"
                    && store.is_recovery_candidate(run)
            })
            .count()
}

pub fn automation_slots_used(active: &[ActiveRun], store: &Store) -> usize {
    let mut occupied = std::collections::BTreeSet::new();
    for occurrence in store.all_occurrences() {
        if occurrence.status == planning_core::automation::OccurrenceStatus::Running {
            occupied.insert(occurrence.id);
        }
    }
    for run in active.iter() {
        if let Some(occurrence) = store
            .runs()
            .iter()
            .find(|candidate| candidate.id == run.id)
            .and_then(|run| run.automation_occurrence_id)
        {
            occupied.insert(occurrence);
        }
    }
    for run in store.runs() {
        if run.status == "Recovering"
            && store.is_recovery_candidate(run)
            && let Some(occurrence) = run.automation_occurrence_id
        {
            occupied.insert(occurrence);
        }
    }
    occupied.len()
}

/// Convenience wrapper for hosts that do not need the drained details.
pub fn drain_silent(
    active: &mut Vec<ActiveRun>,
    queued: &mut Vec<(u64, Vec<PathBuf>)>,
    store: &mut Store,
) -> bool {
    ResearchRuntime::new(active, queued)
        .drain_events(store, &mut NullSink)
        .changed
}

/// Drain active runs and return the outcome without a host callback.
pub fn drain_collect(
    active: &mut Vec<ActiveRun>,
    queued: &mut Vec<(u64, Vec<PathBuf>)>,
    store: &mut Store,
) -> DrainOutcome {
    let mut runtime = ResearchRuntime::new(active, queued);
    let mut sink = CollectingSink::default();
    let mut outcome = runtime.drain_events(store, &mut sink);
    outcome.completed = sink.completed;
    if sink.toast.is_some() {
        outcome.toast = sink.toast;
    }
    outcome
}

pub const MAX_RUN_LOGS: usize = 16;

const ALLOWED_RUN_LOG_PREFIXES: [&str; 14] = [
    "[error]",
    "[stream error]",
    "[stderr]",
    "[retry]",
    "[fallback]",
    "[browser]",
    "[browser-handoff]",
    "[research]",
    "[automation]",
    "[process]",
    "[interrupted]",
    "[recovery]",
    "[workspace]",
    "[run]",
];

fn is_protected_run_log(line: &str) -> bool {
    line == planning_core::research::BROWSER_HANDOFF_LOG
        || line.starts_with("[research] Regenerating report from run #")
        || line.starts_with("[error] [validation] ")
        || planning_core::run_errors::model_unavailable(line)
}

/// Append a lifecycle or diagnostic log line while enforcing the slim cap and
/// preserving domain signals required by retries, browser handoff, and recovery.
pub fn push_slim_run_log(logs: &mut Vec<String>, line: String) {
    let trimmed = line.trim();
    if !ALLOWED_RUN_LOG_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return;
    }
    logs.push(opencode::clip(trimmed, opencode::MAX_LOG_CHARS));
    while logs.len() > MAX_RUN_LOGS {
        if let Some(evict) = logs.iter().position(|entry| !is_protected_run_log(entry)) {
            logs.remove(evict);
        } else {
            logs.remove(0);
        }
    }
}

pub fn record_events(
    run: &mut AgentRun,
    had_error: &mut bool,
    events: Vec<opencode::Event>,
) -> bool {
    let mut finished = false;
    for event in events {
        match event {
            opencode::Event::Log(text) => {
                if text.starts_with("[error]") || text.starts_with("[stream error]") {
                    *had_error = true;
                }
                push_slim_run_log(&mut run.logs, text);
            }
            opencode::Event::Text(text) => {
                run.output = text;
            }
            opencode::Event::Session(id) => run.session_id = Some(id),
            opencode::Event::BrowserBlocked(message) => {
                run.status = "Blocked".into();
                push_slim_run_log(
                    &mut run.logs,
                    format!("[browser] Access paused · {message}"),
                );
                push_slim_run_log(
                    &mut run.logs,
                    planning_core::research::BROWSER_HANDOFF_LOG.into(),
                );
            }
            opencode::Event::Finished {
                code,
                cancelled,
                error,
            } => {
                run.exit_code = code;
                run.ended_at = Some(planning_core::opencode::timestamp());
                run.status = if run.status == "Blocked" {
                    "Blocked"
                } else if cancelled || run.status == "Cancelling" {
                    "Cancelled"
                } else if code == Some(0) && error.is_none() && !*had_error {
                    "Succeeded"
                } else {
                    "Failed"
                }
                .into();
                if let Some(e) = error {
                    push_slim_run_log(&mut run.logs, format!("[error] {e}"));
                }
                let process_line = format!(
                    "[process] {} · exit {}",
                    if run.status == "Succeeded" {
                        "Exited normally (process only)"
                    } else if run.status == "Blocked"
                        && run
                            .logs
                            .iter()
                            .any(|line| line == planning_core::research::BROWSER_HANDOFF_LOG)
                    {
                        "Stopped for browser handoff (research result pending)"
                    } else {
                        &run.status
                    },
                    code.map(|c| c.to_string())
                        .unwrap_or("signal / unavailable".into())
                );
                push_slim_run_log(&mut run.logs, process_line);
                finished = true;
            }
        }
    }
    finished
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> AgentRun {
        AgentRun {
            automation_occurrence_id: None,
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: 7,
            task_title: "Task".into(),
            directory: String::new(),
            prompt: String::new(),
            started_at: String::new(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: None,
            exit_code: None,
            task_id: 7,
            agent: "OpenCode".into(),
            model: "fixture/model".into(),
            stage: planning_core::domain::Stage::InProgress,
            status: "Running".into(),
            logs: vec![],
            output: String::new(),
            attachments: vec![],
            research_kind: None,
            sources: vec![],
            input_signature: String::new(),
        }
    }

    #[test]
    fn finished_event_records_exit_and_completes_the_attempt() {
        let mut run = run();
        let mut had_error = false;
        let finished = record_events(
            &mut run,
            &mut had_error,
            vec![
                opencode::Event::Log("[research] started".into()),
                opencode::Event::Text("partial".into()),
                opencode::Event::Session("ses_1".into()),
                opencode::Event::Finished {
                    code: Some(0),
                    cancelled: false,
                    error: None,
                },
            ],
        );
        assert!(finished);
        assert_eq!(run.status, "Succeeded");
        assert_eq!(run.output, "partial");
        assert_eq!(run.session_id.as_deref(), Some("ses_1"));
        assert!(run.ended_at.is_some());
    }

    #[test]
    fn failed_finished_event_records_the_error() {
        let mut run = run();
        let mut had_error = false;
        let finished = record_events(
            &mut run,
            &mut had_error,
            vec![opencode::Event::Finished {
                code: Some(1),
                cancelled: false,
                error: Some("boom".into()),
            }],
        );
        assert!(finished);
        assert_eq!(run.status, "Failed");
        assert!(run.logs.iter().any(|line| line.contains("boom")));
    }

    #[test]
    fn browser_block_marks_the_run_and_adds_handoff_log() {
        let mut run = run();
        let mut had_error = false;
        record_events(
            &mut run,
            &mut had_error,
            vec![opencode::Event::BrowserBlocked("sign in".into())],
        );
        assert_eq!(run.status, "Blocked");
        assert!(
            run.logs
                .iter()
                .any(|line| line == planning_core::research::BROWSER_HANDOFF_LOG)
        );
    }
}

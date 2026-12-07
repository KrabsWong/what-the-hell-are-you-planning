//! Goal-local execution state shared by task surfaces and recovery.

use crate::domain::{AgentRun, Stage, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Waiting,
    Running,
    Blocked,
    Done,
}

/// Extract the most useful diagnostic from a saved attempt without exposing
/// the whole log. Agent logs do not consistently use an `[error]` prefix, so a
/// generic failure used to hide the real cause from step status surfaces.
pub fn run_failure_detail(run: &AgentRun) -> String {
    const LIMIT: usize = 240;

    fn clean(line: &str) -> Option<String> {
        let mut value = line.trim();
        if value.is_empty() {
            return None;
        }
        for prefix in [
            "[error] ",
            "[workspace] ",
            "[browser] ",
            "[automation] ",
            "[recovery] ",
            "[research] ",
            "[process] ",
        ] {
            if let Some(rest) = value.strip_prefix(prefix) {
                value = rest.trim();
                break;
            }
        }
        if value.is_empty() {
            return None;
        }
        let mut chars = value.chars();
        let kept: String = chars.by_ref().take(LIMIT).collect();
        if chars.next().is_some() {
            Some(format!("{kept}..."))
        } else {
            Some(kept)
        }
    }

    if let Some(detail) = run
        .logs
        .iter()
        .rev()
        .find_map(|line| line.strip_prefix("[error] ").and_then(|_| clean(line)))
    {
        return detail;
    }

    const DIAGNOSTIC_MARKERS: [&str; 14] = [
        "error",
        "fail",
        "timeout",
        "timed out",
        "exceeded",
        "denied",
        "unavailable",
        "could not",
        "cannot",
        "invalid",
        "blocked",
        "rejected",
        "quota",
        "rate limit",
    ];
    if let Some(detail) = run.logs.iter().rev().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        DIAGNOSTIC_MARKERS
            .iter()
            .any(|marker| lower.contains(marker))
            .then(|| clean(line))
            .flatten()
    }) {
        return detail;
    }

    run.output
        .lines()
        .rev()
        .find_map(clean)
        .unwrap_or_else(|| "No detailed error was saved for this attempt.".into())
}

impl Store {
    pub fn step_state(&self, id: u64) -> StepState {
        let Some(task) = self.task(id) else {
            return StepState::Blocked;
        };
        let latest = self
            .runs()
            .iter()
            .rev()
            .find(|r| r.task_id == id && r.project_plan.is_none());
        if latest
            .is_some_and(|r| matches!(r.status.as_str(), "Running" | "Cancelling" | "Recovering"))
        {
            return StepState::Running;
        }
        if task.stage == Stage::Done
            && (task.research.is_none() || self.research_result_available_or_pending(id))
        {
            return StepState::Done;
        }
        if latest.is_some_and(|r| r.status == "Queued") {
            return StepState::Waiting;
        }
        if task.stage == Stage::Cancelled
            || latest.is_some_and(|r| {
                matches!(
                    r.status.as_str(),
                    "Failed" | "Blocked" | "Cancelled" | "Interrupted"
                )
            })
        {
            return StepState::Blocked;
        }
        // Only a step that actually failed (or was cancelled) is Blocked. A step
        // whose prerequisite failed has not run yet, so it stays Waiting: this
        // keeps the evidence → analysis → report order legible instead of marking
        // every downstream step as another failure.
        StepState::Waiting
    }
    pub fn step_block_reason(&self, id: u64) -> Option<String> {
        if self.step_state(id) != StepState::Blocked {
            return None;
        }
        let task = self.task(id)?;
        if task.stage == Stage::Cancelled {
            return Some("Cancelled · restore this step before continuing".into());
        }
        if let Some(run) = self
            .runs()
            .iter()
            .rev()
            .find(|r| r.task_id == id && r.project_plan.is_none())
        {
            let detail = run_failure_detail(run);
            if run.status == "Failed" && run.auto_retry_attempt >= crate::retries::MAX_AUTO_RETRIES
            {
                return Some(format!(
                    "This step still failed after 3 automatic retries: {detail} Review the attempt details before retrying manually."
                ));
            }
            let reason = match run.status.as_str() {
                "Interrupted" => Some(format!("Run interrupted: {detail}")),
                "Failed" => Some(format!(
                    "Last attempt failed: {detail} Review the attempt details and retry this step."
                )),
                "Blocked" => Some(format!(
                    "Execution blocked: {detail} Review the attempt details before retrying."
                )),
                "Cancelled" => Some(format!(
                    "Run cancelled: {detail} Retry this step to continue."
                )),
                _ => None,
            };
            if let Some(reason) = reason {
                return Some(reason);
            }
        }
        Some("This step needs attention. Open it to review the attempt.".into())
    }
}

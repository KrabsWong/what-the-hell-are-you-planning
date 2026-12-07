//! Pure Store predicates used by startup recovery and archive safety.

use crate::domain::{AgentRun, Store};
use crate::research::ResearchKind;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum SessionCheck {
    Checking,
    Running,
    Stopped,
    Complete(String),
    Unknown(String),
}

impl Store {
    /// Superseded attempts are history, not live resource owners.
    pub fn is_recovery_candidate(&self, run: &AgentRun) -> bool {
        matches!(run.status.as_str(), "Interrupted" | "Recovering")
            && !self
                .runs()
                .iter()
                .any(|newer| newer.id > run.id && crate::scheduler::same_task(newer, run))
    }

    pub fn paused_project_goals(&self) -> Vec<(u64, Vec<u64>)> {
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
    pub fn paused_planning_attempts(&self) -> Vec<&AgentRun> {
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

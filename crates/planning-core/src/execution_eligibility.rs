//! Pure execution eligibility shared by dispatch and status presentation.
//!
//! The result contains facts only: owner, current attempt, approval, unmet
//! dependencies. Rendering decisions and dispatch decisions are derived from the
//! same value.

use crate::{
    domain::{Stage, Store},
    execution_status::ExecutionStatus,
    research::ResearchKind,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EligibilityOwner {
    OrdinaryResearch { goal: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveAttempt {
    None,
    Queued,
    Running,
    Retrying { attempt: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    Open,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EligibilityDecision {
    Done,
    Blocked,
    Approval,
    Running,
    Retrying,
    Queued,
    Waiting,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionEligibility {
    pub owner: EligibilityOwner,
    pub active_attempt: ActiveAttempt,
    pub approval_pending: bool,
    pub outcome: StepOutcome,
    pub unmet_dependencies: Vec<u64>,
}

impl ExecutionEligibility {
    pub fn decision(&self) -> EligibilityDecision {
        if self.outcome == StepOutcome::Cancelled {
            return EligibilityDecision::Blocked;
        }
        if self.outcome == StepOutcome::Done {
            return EligibilityDecision::Done;
        }
        match self.active_attempt {
            ActiveAttempt::Running => return EligibilityDecision::Running,
            ActiveAttempt::Retrying { .. } => return EligibilityDecision::Retrying,
            ActiveAttempt::Queued => return EligibilityDecision::Queued,
            ActiveAttempt::None => {}
        }
        if self.outcome == StepOutcome::Failed {
            return EligibilityDecision::Blocked;
        }
        if self.approval_pending {
            return EligibilityDecision::Approval;
        }
        if !self.unmet_dependencies.is_empty() {
            return EligibilityDecision::Waiting;
        }
        EligibilityDecision::Ready
    }

    pub fn execution_status(&self) -> ExecutionStatus {
        match self.decision() {
            EligibilityDecision::Done => ExecutionStatus::Done,
            EligibilityDecision::Blocked => ExecutionStatus::Blocked,
            EligibilityDecision::Approval => ExecutionStatus::Approval,
            EligibilityDecision::Running => ExecutionStatus::Running,
            EligibilityDecision::Retrying => ExecutionStatus::Retrying,
            EligibilityDecision::Queued => ExecutionStatus::Queued,
            EligibilityDecision::Waiting => ExecutionStatus::Waiting,
            EligibilityDecision::Ready => ExecutionStatus::Ready,
        }
    }

    /// Exact short phrase for list rows. `None` keeps the ordinary
    /// phase/execution label.
    pub fn label_override(&self) -> Option<String> {
        None
    }

    pub fn reason(&self, store: &Store, id: u64) -> String {
        match self.decision() {
            EligibilityDecision::Done => "Completed result is available.".into(),
            EligibilityDecision::Blocked => store.step_block_reason(id).unwrap_or_else(|| {
                "The last attempt needs attention. Open the step for details.".into()
            }),
            EligibilityDecision::Approval => {
                "Review and approve the plan before this step can run.".into()
            }
            EligibilityDecision::Running => "This step is running.".into(),
            EligibilityDecision::Retrying => {
                let attempt = match self.active_attempt {
                    ActiveAttempt::Retrying { attempt } => attempt,
                    _ => 0,
                };
                format!(
                    "Retry {attempt}/{} is scheduled for this step.",
                    crate::retries::MAX_AUTO_RETRIES
                )
            }
            EligibilityDecision::Queued => {
                "Queued to start as soon as its earlier step finishes.".into()
            }
            EligibilityDecision::Waiting => self.waiting_reason(store),
            EligibilityDecision::Ready => "Ready to run. Run the goal to continue.".into(),
        }
    }

    fn waiting_reason(&self, store: &Store) -> String {
        if !self.unmet_dependencies.is_empty() {
            return format!(
                "Waiting for prerequisite results: {}.",
                dependency_titles(store, &self.unmet_dependencies)
            );
        }
        "Waiting for this step to become runnable.".into()
    }
}

fn step_title(store: &Store, id: u64) -> String {
    store
        .task(id)
        .map(|task| task.title.clone())
        .unwrap_or_else(|| format!("Missing step {id}"))
}

fn dependency_titles(store: &Store, ids: &[u64]) -> String {
    ids.iter()
        .map(|id| step_title(store, *id))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Store {
    pub fn execution_eligibility(&self, id: u64) -> ExecutionEligibility {
        let goal = self.owning_research_goal(id).unwrap_or(id);
        let owner = EligibilityOwner::OrdinaryResearch { goal };
        let Some(task) = self.task(id) else {
            return ExecutionEligibility {
                owner,
                active_attempt: ActiveAttempt::None,
                approval_pending: false,
                outcome: StepOutcome::Cancelled,
                unmet_dependencies: vec![],
            };
        };
        let latest_run = self
            .runs()
            .iter()
            .rev()
            .find(|run| run.task_id == id && run.project_plan.is_none());
        let active_attempt = match latest_run.map(|run| run.status.as_str()) {
            Some("Running" | "Cancelling" | "Recovering") => ActiveAttempt::Running,
            Some("Queued") => match latest_run {
                Some(run) if run.auto_retry_attempt > 0 => ActiveAttempt::Retrying {
                    attempt: run.auto_retry_attempt,
                },
                _ => ActiveAttempt::Queued,
            },
            _ => ActiveAttempt::None,
        };
        let outcome = if task.stage == Stage::Cancelled {
            StepOutcome::Cancelled
        } else if self.task_is_archived(id) {
            StepOutcome::Cancelled
        } else if self.research_result(id).is_some() {
            StepOutcome::Done
        } else if latest_run.is_some_and(|run| {
            matches!(
                run.status.as_str(),
                "Failed" | "Blocked" | "Interrupted" | "Cancelled"
            )
        }) {
            StepOutcome::Failed
        } else {
            StepOutcome::Open
        };
        let approval_pending = self.research_pending_approval(id);
        let unmet_dependencies = task
            .research
            .as_ref()
            .map(|research| {
                research
                    .depends_on
                    .iter()
                    .copied()
                    .filter(|dep| {
                        self.task(*dep).is_none_or(|dependency| {
                            dependency.archived
                                || dependency.stage != Stage::Done
                                || dependency
                                    .research
                                    .as_ref()
                                    .is_none_or(|value| value.goal_id != goal)
                                || self.research_result(*dep).is_none()
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        ExecutionEligibility {
            owner,
            active_attempt,
            approval_pending,
            outcome,
            unmet_dependencies,
        }
    }

    pub fn next_eligible_goal_step(&self, goal: u64) -> Option<u64> {
        let children = self.research_children(goal);
        for phase in [
            ResearchKind::Collect,
            ResearchKind::Analyze,
            ResearchKind::Advise,
        ] {
            let unfinished = children.iter().any(|id| {
                self.task(*id).is_some_and(|task| {
                    task.stage != Stage::Cancelled
                        && self.research_result(*id).is_none()
                        && task
                            .research
                            .as_ref()
                            .is_some_and(|research| research.kind == phase)
                })
            });
            if !unfinished {
                continue;
            }
            return children.iter().copied().find(|id| {
                self.task(*id)
                    .and_then(|task| task.research.as_ref())
                    .is_some_and(|research| research.kind == phase)
                    && self.execution_eligibility(*id).decision() == EligibilityDecision::Ready
            });
        }
        children
            .into_iter()
            .find(|id| self.execution_eligibility(*id).decision() == EligibilityDecision::Ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_step_with_unmet_dependency_waits() {
        let mut store = Store::empty();
        store.set_default_model("fixture/model".into());
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        let topic = store.create_topic(1, "Ordinary topic").unwrap();
        let goal = store
            .create_research_goal_in_topic("Goal".into(), "Brief".into(), 1, Some(topic))
            .unwrap();
        let plan = r#"{"tasks":[{"title":"Collect","instructions":"Collect.","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze.","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report.","kind":"advise","depends_on":[1]}]}"#;
        let ids = store.apply_research_plan(goal, plan).unwrap();
        let eligibility = store.execution_eligibility(ids[1]);
        assert_eq!(eligibility.decision(), EligibilityDecision::Waiting);
        assert_eq!(eligibility.unmet_dependencies, vec![ids[0]]);
    }

    #[test]
    fn completed_step_reports_done() {
        let mut store = Store::empty();
        store.set_default_model("fixture/model".into());
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        let topic = store.create_topic(1, "Ordinary topic").unwrap();
        let goal = store
            .create_research_goal_in_topic("Goal".into(), "Brief".into(), 1, Some(topic))
            .unwrap();
        let plan = r#"{"tasks":[{"title":"Collect","instructions":"Collect.","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze.","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report.","kind":"advise","depends_on":[1]}]}"#;
        let ids = store.apply_research_plan(goal, plan).unwrap();
        let mut run = store.prepare_run(ids[0]).unwrap();
        run.status = "Succeeded".into();
        run.output = "Result".into();
        store.push_run(run);
        store.set_stage(ids[0], Stage::Done).unwrap();
        assert_eq!(
            store.execution_eligibility(ids[0]).decision(),
            EligibilityDecision::Done
        );
    }
}

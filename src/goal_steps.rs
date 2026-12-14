//! Goal-local execution state and actions shared by task surfaces.
pub use planning_core::goal_steps::StepState;
#[cfg(test)]
pub use planning_core::goal_steps::run_failure_detail;

use crate::app::TaskApp;
use crate::domain::Stage;
use crate::execution_status::ExecutionStatus;
use crate::research::ResearchKind;
use crate::views::*;
use gpui_kit::{component::Disableable, *};

impl TaskApp {
    pub(crate) fn goal_run_state(&self, goal: u64) -> (&'static str, bool, &'static str) {
        if self.store.task_is_archived(goal) {
            return (
                "Archived",
                true,
                "Restore the topic or goal before continuing.",
            );
        }
        if let Some(batch) = self
            .todo_batch
            .as_ref()
            .filter(|b| b.contains_pending(goal))
        {
            if matches!(batch.state, crate::batch::BatchState::Paused(_)) {
                return ("Resume queue", false, "Continue the paused topic queue.");
            }
            if !batch.current_items(&self.store).contains(&goal) {
                return (
                    "Queued",
                    true,
                    "This topic will start automatically after the current topic finishes.",
                );
            }
        }
        if self.goal_busy(goal) {
            if self.server_research_mode() {
                return (
                    "Running live…",
                    false,
                    "This goal is running on the central server. Open the live run to follow progress.",
                );
            }
            return (
                "Running…",
                true,
                "Steps are running or queued. Review the progress below or retry a blocked step individually.",
            );
        }
        match self.store.goal_execution_state(goal) {
            crate::research::GoalExecutionState::Active { .. } => {
                if !self.store.goal_is_active_topic_head(goal) {
                    if self.server_research_mode() {
                        return (
                            "Queued live…",
                            false,
                            "Queued behind an earlier active goal on the central server.",
                        );
                    }
                    return (
                        "Queued",
                        true,
                        "Queued behind an earlier active goal in this topic.",
                    );
                }
            }
            crate::research::GoalExecutionState::Paused { reason } => {
                let hint = match reason {
                    crate::research::GoalPauseReason::Restarted => {
                        "Paused after app restart. Resume to continue unfinished steps."
                    }
                    crate::research::GoalPauseReason::User => {
                        "Paused by user. Resume to continue unfinished steps."
                    }
                    crate::research::GoalPauseReason::Storage(_) => {
                        "Paused after a local storage error. Resume once storage is healthy."
                    }
                };
                return ("Resume goal", false, hint);
            }
            crate::research::GoalExecutionState::Attention { .. } => {
                return (
                    "Resume goal",
                    false,
                    "A step needs attention. Review the failed step or resume to continue.",
                );
            }
            crate::research::GoalExecutionState::Idle => {}
        }
        if self.store.goal_tasks_complete(goal) || self.store.goal_tasks_present(goal) {
            return (
                "Completed",
                true,
                "All steps have current, completed results.",
            );
        }
        if self.todo_batch.as_ref().is_some_and(|b| {
            b.state != crate::batch::BatchState::Finished && !b.contains_pending(goal)
        }) {
            return (
                "Add to queue",
                false,
                "Add this approved goal to the topic queue. No execution slot is needed to queue it.",
            );
        }
        let started = self.store.runs().iter().any(|r| {
            r.project_plan.is_none() && self.store.owning_research_goal(r.task_id) == Some(goal)
        });
        if !self.store.goal_execution_approved(goal) {
            return if started {
                (
                    "Resume goal",
                    false,
                    "Approve the current plan and continue unfinished steps in dependency order.",
                )
            } else {
                (
                    "Run goal",
                    false,
                    "Review the current plan, approve it and start the research steps.",
                )
            };
        }
        if started {
            (
                "Resume goal",
                false,
                "Continue unfinished steps in dependency order; reuse completed results.",
            )
        } else {
            (
                "Run goal",
                false,
                "Start approved steps in dependency order.",
            )
        }
    }
    pub(crate) fn goal_run_button(
        &self,
        goal: u64,
        element: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::component::button::Button {
        let (title, disabled, hint) = self.goal_run_state(goal);
        let watch_live = self.goal_watch_live(goal);
        button(element, title)
            .disabled(disabled)
            .tooltip(crate::i18n::tr_string(hint))
            .on_click(cx.listener(move |a, _, _, cx| {
                if watch_live {
                    a.watch_live_goal(goal, cx);
                } else {
                    a.approve_and_run_research_topic(goal, cx);
                }
            }))
    }

    /// True when the goal already has live server work, so the primary action
    /// should open the live run instead of submitting another start command.
    pub(crate) fn goal_watch_live(&self, goal: u64) -> bool {
        if !self.server_research_mode() {
            return false;
        }
        if self.goal_busy(goal) {
            return true;
        }
        !self.store.goal_is_active_topic_head(goal)
            && matches!(
                self.store.goal_execution_state(goal),
                crate::research::GoalExecutionState::Active { .. }
            )
    }

    /// Select and reveal the newest live run for a goal. The primary action
    /// stays useful while another device owns execution instead of being a dead
    /// disabled button.
    pub(crate) fn watch_live_goal(&mut self, goal: u64, cx: &mut Context<Self>) {
        let run = self
            .store
            .runs()
            .iter()
            .rev()
            .find(|run| {
                run.project_plan.is_none()
                    && (run.task_id == goal
                        || self.store.owning_research_goal(run.task_id) == Some(goal))
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .map(|run| run.id);
        self.show_run_result = true;
        self.set_result_selection(Some(goal), run);
        self.reveal_selected_run();
        cx.notify();
    }

    pub(crate) fn watch_live_step(&mut self, task: u64, cx: &mut Context<Self>) {
        let run = self
            .store
            .runs()
            .iter()
            .rev()
            .find(|run| {
                run.project_plan.is_none()
                    && run.task_id == task
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .map(|run| run.id);
        self.show_run_result = true;
        self.set_result_selection(Some(task), run);
        self.reveal_selected_run();
        cx.notify();
    }
    pub(crate) fn step_run_button(
        &self,
        id: u64,
        element: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::component::button::Button {
        let Some(task) = self.store.task(id) else {
            return button(element, "Run step").disabled(true);
        };
        let Some(research) = task
            .research
            .as_ref()
            .filter(|r| r.kind != ResearchKind::Goal)
        else {
            return button(element, "Run step").disabled(true);
        };
        let state = self.display_task_status(id).execution;
        let archived = self.store.task_is_archived(id);
        let pending = self.store.research_pending_approval(id);
        let checking = self.recovery_blocks_task(id);
        let active = self.task_running(id);
        let watch_live = active && self.server_research_mode();
        let cancelled = task.stage == Stage::Cancelled;
        let mut missing_dependencies = Vec::new();
        let mut pending_body_runs = Vec::new();
        for dep in research.depends_on.iter().copied() {
            if archived {
                if crate::archive_presentation::validated_history_result(&self.store, dep)
                    .is_none()
                {
                    missing_dependencies.push(dep);
                }
            } else if self.store.research_result(dep).is_none() {
                if let Some(run_id) = self.store.research_result_body_pending(dep) {
                    pending_body_runs.push(run_id);
                } else {
                    missing_dependencies.push(dep);
                }
            }
        }
        let pending_body_failed = pending_body_runs.iter().any(|run_id| {
            matches!(
                self.run_body_state.get(run_id),
                Some(
                    crate::history_reader::BodyLoad::Failed { .. }
                        | crate::history_reader::BodyLoad::Absent
                )
            )
        });
        let latest = self
            .store
            .runs()
            .iter()
            .rev()
            .find(|r| r.task_id == id && r.project_plan.is_none());
        let disabled = archived
            || pending
            || checking
            || (active && !watch_live)
            || cancelled
            || !missing_dependencies.is_empty()
            || !pending_body_runs.is_empty()
            || !self.storage_error.is_empty();
        let label = if watch_live {
            "Watch live run"
        } else if state == ExecutionStatus::Done {
            "Run again"
        } else if latest.is_some() {
            "Retry step"
        } else {
            "Run step"
        };
        let tooltip = if archived {
            "Restore the archived topic or goal before running this step."
        } else if pending {
            "Approve this goal's plan before running this step."
        } else if checking {
            "Confirm the previous session before starting a duplicate run."
        } else if cancelled {
            "Reopen this step before running it again."
        } else if watch_live {
            "This step is running on the central server. Open the live run output."
        } else if active {
            "This step is already running or queued."
        } else if !missing_dependencies.is_empty() {
            "Finish the upstream steps before running this one."
        } else if pending_body_failed {
            "A prerequisite result failed to load. Open it to retry."
        } else if !pending_body_runs.is_empty() {
            "Loading prerequisite results…"
        } else if !self.storage_error.is_empty() {
            "Local storage must recover before dispatch."
        } else {
            "Run only this step; completed prerequisite results are reused."
        };
        let action = primary_button(element, label);
        action
            .disabled(disabled)
            .tooltip(crate::i18n::tr(tooltip))
            .on_click(cx.listener(move |a, _, _, cx| {
                if watch_live {
                    a.watch_live_step(id, cx);
                } else {
                    a.start_run(id, cx);
                }
            }))
    }

    pub(crate) fn step_recovery_actions(&self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        let Some(task) = self.store.task(id) else {
            return div().into_any_element();
        };
        let Some(research) = task
            .research
            .as_ref()
            .filter(|r| r.kind != ResearchKind::Goal)
        else {
            return div().into_any_element();
        };
        let archived = self.store.task_is_archived(id);
        let checking = self.recovery_blocks_task(id);
        let cancelled = task.stage == Stage::Cancelled;
        let mut actions = col().w_full().min_w_0().gap_1();
        if checking {
            actions = actions.child(
                button("step-check-session", "Check previous session").on_click(cx.listener(
                    |a, _, _, cx| a.check_interrupted_sessions(cx),
                )),
            );
        }
        if cancelled && !archived {
            actions = actions.child(button("step-reopen", "Reopen step").on_click(cx.listener(
                move |a, _, _, cx| {
                    a.apply_task_stage(
                        id,
                        Stage::InProgress,
                        crate::scoped_edit::StageIntent::Reopen,
                        cx,
                    );
                },
            )));
        }
        let mut loading_prerequisite = false;
        for dep in research
            .depends_on
            .iter()
            .copied()
            .filter(|dep| self.store.research_result(*dep).is_none())
        {
            if let Some(run_id) = self.store.research_result_body_pending(dep) {
                let failed = matches!(
                    self.run_body_state.get(&run_id),
                    Some(
                        crate::history_reader::BodyLoad::Failed { .. }
                            | crate::history_reader::BodyLoad::Absent
                    )
                );
                if !failed {
                    loading_prerequisite = true;
                    continue;
                }
            }
            let Some(task) = self.store.task(dep) else {
                continue;
            };
            let title = format!(
                "{} · {}",
                crate::views::compact_identifier(&self.store.identifier(task)),
                task.title
            );
            actions = actions.child(
                link_text(format!("step-prerequisite-{dep}"), title, cx).on_click(
                    cx.listener(move |a, _, w, cx| a.open_task(dep, w, cx)),
                ),
            );
        }
        if loading_prerequisite {
            actions = actions.child(muted("Loading prerequisite results…", cx));
        }
        let has_start_feedback = self
            .task_start_feedback
            .as_ref()
            .is_some_and(|(task_id, _)| *task_id == id);
        let blocked_detail = (!has_start_feedback
            && self.display_task_status(id).execution == ExecutionStatus::Blocked)
            .then(|| {
                let log_detail = self
                    .store
                    .runs()
                    .iter()
                    .rev()
                    .find(|r| r.task_id == id && r.project_plan.is_none())
                    .and_then(|run| {
                        run.logs.iter().rev().find(|line| {
                            crate::run_errors::is_browser_handoff(line)
                                || ["[error]", "[interrupted]", "[workspace]", "[stream error]"]
                                    .iter()
                                    .any(|prefix| line.starts_with(prefix))
                        })
                    })
                    .map(|line| crate::run_errors::user_message(line).to_owned());
                log_detail.or_else(|| self.store.step_block_reason(id))
            })
            .flatten();
        if let Some(detail) = blocked_detail {
            actions = actions.child(crate::views::notice(
                crate::views::NoticeTone::Danger,
                detail,
                cx,
            ));
        }
        actions.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{StepState, run_failure_detail};
    use crate::domain::{Stage, Store};
    #[test]
    fn states_follow_runs_dependencies_and_valid_results() {
        let mut s = Store::empty();
        s.set_default_model("fixture/model".into());
        s.project_at_mut(0).unwrap().directory = std::env::temp_dir().to_string_lossy().into();
        let goal = s
            .create_research_goal("Review".into(), "Analyze earnings".into(), 1)
            .unwrap();
        let ids = s.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Find filings","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Compare evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Summarize","kind":"advise","depends_on":[1]}]}"#).unwrap();
        assert_eq!(s.step_state(ids[0]), StepState::Waiting);
        let mut run = s.prepare_run(ids[0]).unwrap();
        run.status = "Running".into();
        s.push_run(run);
        assert_eq!(s.step_state(ids[0]), StepState::Running);
        assert_eq!(s.step_state(ids[1]), StepState::Waiting);
        s.last_run_mut().unwrap().status = "Failed".into();
        assert_eq!(s.step_state(ids[0]), StepState::Blocked);
        assert_eq!(
            s.step_state(ids[1]),
            StepState::Waiting,
            "a dependent step has not run yet and must not be marked as failed"
        );
        assert_eq!(s.step_state(ids[2]), StepState::Waiting);
        s.last_run_mut().unwrap().status = "Queued".into();
        assert_eq!(s.step_state(ids[2]), StepState::Waiting);
        s.last_run_mut().unwrap().status = "Succeeded".into();
        s.last_run_mut().unwrap().output = "Verified evidence".into();
        s.task_mut(ids[0]).unwrap().stage = Stage::Done;
        assert_eq!(s.step_state(ids[0]), StepState::Done);
        s.task_mut(ids[0])
            .unwrap()
            .description
            .push_str(" changed inputs");
        assert_eq!(s.step_state(ids[0]), StepState::Waiting);
        assert_eq!(s.research_children(goal), ids);
    }

    #[test]
    fn blocked_step_reason_uses_the_saved_diagnostic() {
        let mut s = Store::empty();
        s.set_default_model("fixture/model".into());
        s.project_at_mut(0).unwrap().directory = std::env::temp_dir().to_string_lossy().into();
        let goal = s
            .create_research_goal("Review".into(), "Analyze earnings".into(), 1)
            .unwrap();
        let ids = s
            .apply_research_plan(
                goal,
                r#"{"tasks":[{"title":"Collect","instructions":"Find filings","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Compare filings","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Summarize","kind":"advise","depends_on":[1]}]}"#,
            )
            .unwrap();
        let mut run = s.prepare_run(ids[0]).unwrap();
        run.status = "Failed".into();
        run.logs = vec![
            "[step] start".into(),
            "[workspace] Provider returned 429 rate limit".into(),
        ];
        s.push_run(run);

        assert!(run_failure_detail(s.runs().last().unwrap()).contains("429 rate limit"));
        let reason = s.step_block_reason(ids[0]).unwrap();
        assert!(
            reason.contains("Provider returned 429 rate limit"),
            "the step status must expose the actual failure, not a generic hint"
        );
    }
}

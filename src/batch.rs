//! A user-started, in-memory queue. Saved runs remain the source of research progress.
use crate::{
    domain::{Stage, Store},
    research::{GoalExecutionState, GoalPauseReason, ResearchKind},
};

#[derive(Clone, Debug, PartialEq)]
pub enum BatchState {
    Running,
    Paused(String),
    Finished,
}

pub struct TodoBatch {
    pub project_id: u64,
    pub items: Vec<u64>,
    pub completed: usize,
    pub runs_completed: usize,
    pub state: BatchState,
    pub run_ids: std::collections::BTreeMap<u64, u64>,
    pub done_items: Vec<u64>,
    pub failed_items: Vec<u64>,
    pub failed_tasks: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionTopic {
    Topic(u64),
    Task(u64),
}

impl Store {
    pub fn execution_topic(&self, task: u64) -> ExecutionTopic {
        self.task_topic(task)
            .map(|topic| ExecutionTopic::Topic(topic.id))
            .unwrap_or_else(|| {
                ExecutionTopic::Task(self.owning_research_goal(task).unwrap_or(task))
            })
    }

    pub fn goal_execution_state(&self, goal: u64) -> GoalExecutionState {
        self.task(goal)
            .and_then(|task| task.research.as_ref())
            .filter(|r| r.kind == ResearchKind::Goal)
            .map(|r| r.goal_execution.clone())
            .unwrap_or(GoalExecutionState::Idle)
    }

    pub fn set_goal_execution_state(&mut self, goal: u64, state: GoalExecutionState) {
        if let Some(task) = self.task_mut(goal)
            && let Some(research) = task.research.as_mut()
            && research.kind == ResearchKind::Goal
            && research.goal_execution != state
        {
            research.goal_execution = state;
        }
    }

    pub fn next_goal_queue_seq(&self) -> u64 {
        self.tasks()
            .iter()
            .filter_map(|task| {
                task.research
                    .as_ref()
                    .filter(|r| r.kind == ResearchKind::Goal)
                    .and_then(|r| r.goal_execution.queue_seq())
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Return the single FIFO head goal (`smallest queue_seq`) for each Topic
    /// that has at least one `Active`, approved, non-archived ordinary goal.
    /// Different Topics run concurrently; goals inside the same Topic serialize.
    pub fn active_goal_topic_heads(&self) -> Vec<u64> {
        let mut active: Vec<(u64, u64, ExecutionTopic)> = self
            .tasks()
            .iter()
            .filter(|task| {
                !self.task_is_archived(task.id)
                    && task.automation_id.is_none()
                    && !matches!(task.stage, Stage::Backlog | Stage::Cancelled)
                    && task
                        .research
                        .as_ref()
                        .is_some_and(|r| r.kind == ResearchKind::Goal && r.goal_execution.is_active())
                    && self.goal_execution_approved(task.id)
            })
            .filter_map(|task| {
                let seq = task.research.as_ref()?.goal_execution.queue_seq()?;
                Some((seq, task.id, self.execution_topic(task.id)))
            })
            .collect();
        active.sort_by_key(|(seq, id, _)| (*seq, *id));
        let mut seen_topics: Vec<ExecutionTopic> = Vec::new();
        let mut heads = Vec::new();
        for (_, id, topic) in active {
            if !seen_topics.contains(&topic) {
                seen_topics.push(topic);
                heads.push(id);
            }
        }
        heads
    }

    pub fn goal_is_active_topic_head(&self, goal: u64) -> bool {
        self.active_goal_topic_heads().contains(&goal)
    }

    /// Return the first child step whose latest non-plan attempt failed
    /// terminally (no queued auto-retry). Used by Option A failure isolation.
    pub fn goal_has_terminal_failure(&self, goal: u64) -> Option<(u64, String)> {
        for step in self.research_children(goal) {
            if self.task(step).is_some_and(|t| t.stage == Stage::Done)
                && self.research_result_available_or_pending(step)
            {
                continue;
            }
            if let Some(latest) = self
                .runs()
                .iter()
                .rev()
                .find(|r| r.task_id == step && r.project_plan.is_none())
                && matches!(
                    latest.status.as_str(),
                    "Failed" | "Blocked" | "Cancelled"
                )
            {
                return Some((step, crate::goal_steps::run_failure_detail(latest)));
            }
        }
        None
    }

    /// On startup, settle any previously `Active` ordinary research goals into
    /// `Paused { reason: Restarted }` so they wait for explicit user resumption.
    pub fn settle_active_goals_on_startup(&mut self) -> usize {
        let active_goals: Vec<u64> = self
            .tasks()
            .iter()
            .filter(|task| {
                !task.archived
                    && task.automation_id.is_none()
                    && task
                        .research
                        .as_ref()
                        .is_some_and(|r| r.kind == ResearchKind::Goal && r.goal_execution.is_active())
            })
            .map(|task| task.id)
            .collect();
        let count = active_goals.len();
        for goal in active_goals {
            self.set_goal_execution_state(
                goal,
                GoalExecutionState::Paused {
                    reason: GoalPauseReason::Restarted,
                },
            );
        }
        count
    }
}

impl TodoBatch {
    pub fn pending_topics(&self, store: &Store) -> Vec<ExecutionTopic> {
        let mut topics = vec![];
        for item in &self.items {
            let topic = store.execution_topic(*item);
            if !topics.contains(&topic)
                && self
                    .items
                    .iter()
                    .any(|id| self.contains_pending(*id) && store.execution_topic(*id) == topic)
            {
                topics.push(topic);
            }
        }
        topics
    }

    pub fn current_items(&self, store: &Store) -> Vec<u64> {
        let Some(topic) = self.pending_topics(store).first().copied() else {
            return vec![];
        };
        self.items
            .iter()
            .copied()
            .filter(|item| {
                !self.done_items.contains(item)
                    && !self.failed_items.contains(item)
                    && store.execution_topic(*item) == topic
            })
            .collect()
    }

    pub fn contains_pending(&self, goal: u64) -> bool {
        self.items.contains(&goal)
            && !self.done_items.contains(&goal)
            && !self.failed_items.contains(&goal)
    }
}

impl Store {
    pub fn todo_batch_items(&self, project: u64) -> Vec<u64> {
        self.tasks()
            .iter()
            .filter(|task| {
                task.project_id == project
                    && !self.task_is_archived(task.id)
                    && task.automation_id.is_none()
                    && task
                        .research
                        .as_ref()
                        .is_some_and(|r| r.kind == ResearchKind::Goal)
                    && matches!(task.stage, Stage::Backlog | Stage::InProgress)
                    && self.goal_execution_approved(task.id)
                    && (!self.has_research_plan(task.id)
                        || self.next_research_task(task.id) != Ok(None))
            })
            .map(|task| task.id)
            .collect()
    }

    pub fn goal_tasks_complete(&self, goal: u64) -> bool {
        let children = self.research_children(goal);
        self.has_research_plan(goal)
            && children
                .iter()
                .all(|id| self.task(*id).is_some_and(|t| t.stage == Stage::Done))
            && self.research_results_current(&children)
    }

    /// Internal steps inherit approval from their goal; they are never queue items themselves.
    pub fn ready_research_tasks(&self, goal: u64) -> Result<Vec<u64>, String> {
        if self.task_is_archived(goal) {
            return Err("Restore the archived topic or goal before executing.".into());
        }
        if !self.goal_execution_approved(goal) {
            return Err("Review and run the research goal from its detail page.".into());
        }
        let children = self.research_children(goal);
        if children.is_empty() {
            return Ok(vec![goal]);
        }
        Ok(children
            .into_iter()
            .filter(|id| {
                let task = self.task(*id).unwrap();
                task.stage != Stage::Cancelled
                    && !self.research_result_available_or_pending(*id)
                    && task
                        .research
                        .as_ref()
                        .unwrap()
                        .depends_on
                        .iter()
                        .all(|dep| {
                            self.task(*dep).is_some_and(|t| {
                                !t.archived
                                    && t.stage == Stage::Done
                                    && t.research.as_ref().is_some_and(|r| r.goal_id == goal)
                            }) && self.research_result(*dep).is_some()
                        })
            })
            .collect())
    }

    pub fn next_todo_batch_task(&self, project: u64, item: u64) -> Result<Option<u64>, String> {
        let task = self.task(item).ok_or("A queued goal was removed.")?;
        if self.task_is_archived(item) || task.project_id != project {
            return Err("The queued goal is no longer available in this project.".into());
        }
        if self.goal_tasks_complete(item) {
            return Ok(None);
        }
        if !matches!(task.stage, Stage::Backlog | Stage::InProgress) {
            return Err("Review this goal before continuing.".into());
        }
        self.ready_research_tasks(item)?
            .first()
            .copied()
            .map(Some)
            .ok_or_else(|| {
                "Waiting for research dependencies or a blocked step. Review the goal's progress."
                    .into()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queue_groups_goals_by_topic_in_first_submission_order() {
        let mut store = Store::empty();
        let a = store.create_topic(1, "Topic A").unwrap();
        let b = store.create_topic(1, "Topic B").unwrap();
        let a1 = store
            .create_research_goal_in_topic("A1".into(), "Scope".into(), 1, Some(a))
            .unwrap();
        let b1 = store
            .create_research_goal_in_topic("B1".into(), "Scope".into(), 1, Some(b))
            .unwrap();
        let a2 = store
            .create_research_goal_in_topic("A2".into(), "Scope".into(), 1, Some(a))
            .unwrap();
        let mut batch = TodoBatch {
            project_id: 1,
            items: vec![a1, b1, a2],
            completed: 0,
            runs_completed: 0,
            state: BatchState::Running,
            run_ids: Default::default(),
            done_items: vec![],
            failed_items: vec![],
            failed_tasks: vec![],
        };
        assert_eq!(
            batch.pending_topics(&store),
            vec![ExecutionTopic::Topic(a), ExecutionTopic::Topic(b)]
        );
        assert_eq!(batch.current_items(&store), vec![a1, a2]);
        batch.done_items.push(a1);
        assert_eq!(batch.current_items(&store), vec![a2]);
        batch.failed_items.push(a2);
        assert_eq!(batch.current_items(&store), vec![b1]);
        assert!(!batch.contains_pending(a1));
        assert!(!batch.contains_pending(a2));
        assert!(batch.contains_pending(b1));
        batch.done_items.push(b1);
        assert!(batch.pending_topics(&store).is_empty());
    }
    const PLAN: &str = r#"{"tasks":[{"title":"Collect","instructions":"Find sources","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Write report","kind":"advise","depends_on":[1]}]}"#;
    fn setup() -> (Store, u64, u64) {
        let mut store = Store::empty();
        let project = store.projects()[0].id;
        store.project_at_mut(0).unwrap().directory = "/tmp".into();
        store.set_default_model("fixture/model".into());
        let goal = store
            .create_research_goal("Goal".into(), "Research scope".into(), project)
            .unwrap();
        (store, project, goal)
    }
    fn complete(store: &mut Store, id: u64) {
        let mut run = store.prepare_run(id).unwrap();
        run.status = "Succeeded".into();
        run.output = "Saved evidence".into();
        store.push_run(run);
        store.set_stage(id, Stage::Done).unwrap();
    }
    #[test]
    fn project_snapshot_excludes_backlog_and_deduplicates_steps() {
        let (mut s, p, goal) = setup();
        let steps = s.apply_research_plan(goal, PLAN).unwrap();
        let ordinary = s
            .create_task("Ordinary", p, Stage::InProgress, None)
            .unwrap();
        let backlog = s
            .create_research_goal("Backlog".into(), "Scope".into(), p)
            .unwrap();
        s.task_mut(backlog).unwrap().stage = Stage::Backlog;
        let other = s
            .create_research_goal("Other".into(), "Scope".into(), p)
            .unwrap();
        s.task_mut(other).unwrap().project_id = p + 1;
        let automation = s
            .create_research_goal("Automation period".into(), "Scope".into(), p)
            .unwrap();
        s.task_mut(automation).unwrap().automation_id = Some(1);
        s.task_mut(automation).unwrap().stage = Stage::InProgress;
        assert_eq!(s.todo_batch_items(p), vec![goal]);
        assert!(s.next_todo_batch_task(p, ordinary).is_err());
        assert_eq!(s.next_todo_batch_task(p, goal), Ok(Some(steps[0])));
    }
    #[test]
    fn completed_chains_are_reused_and_changed_inputs_are_refreshed() {
        let (mut s, p, goal) = setup();
        assert_eq!(s.next_todo_batch_task(p, goal), Ok(Some(goal)));
        let ids = s.apply_research_plan(goal, PLAN).unwrap();
        let legacy = s
            .create_task("Legacy subtask", p, Stage::InProgress, Some(goal))
            .unwrap();
        for id in &ids {
            complete(&mut s, *id);
        }
        s.sync_goal_progress(goal);
        assert_eq!(s.task(goal).unwrap().stage, Stage::Done);
        assert_eq!(s.task(legacy).unwrap().stage, Stage::InProgress);
        assert!(s.todo_batch_items(p).is_empty());
        assert_eq!(s.next_todo_batch_task(p, goal), Ok(None));
        s.set_stage(goal, Stage::InProgress).unwrap();
        s.add_comment(ids[1], "New information").unwrap();
        assert_eq!(s.todo_batch_items(p), vec![goal]);
        assert_eq!(s.next_todo_batch_task(p, goal), Ok(Some(ids[1])));
        assert!(s.research_result(ids[0]).is_some());
    }
    #[test]
    fn withdrawal_or_backlog_dependency_stops_execution() {
        let (mut s, p, goal) = setup();
        let ids = s.apply_research_plan(goal, PLAN).unwrap();
        s.task_mut(ids[0]).unwrap().stage = Stage::Backlog;
        assert_eq!(s.next_todo_batch_task(p, goal), Ok(Some(ids[0])));
        s.task_mut(goal).unwrap().stage = Stage::Backlog;
        assert!(s.next_todo_batch_task(p, goal).is_err());
        s.task_mut(goal).unwrap().stage = Stage::InProgress;
        s.task_mut(goal).unwrap().archived = true;
        assert!(s.next_todo_batch_task(p, goal).is_err());
    }
    #[test]
    fn internal_steps_never_become_independent_todo_items() {
        let (mut s, p, goal) = setup();
        let ids = s.apply_research_plan(goal, PLAN).unwrap();
        s.task_mut(goal).unwrap().stage = Stage::InProgress;
        assert_eq!(s.todo_batch_items(p), vec![goal]);
        assert!(s.next_todo_batch_task(p, ids[0]).is_err());
        s.task_mut(goal).unwrap().stage = Stage::InProgress;
        assert_eq!(s.todo_batch_items(p), vec![goal]);
        assert_eq!(s.ready_research_tasks(goal).unwrap(), vec![ids[0]]);
        complete(&mut s, ids[0]);
        assert_eq!(s.ready_research_tasks(goal).unwrap(), vec![ids[1]]);
    }
    #[test]
    fn interrupted_goal_remains_resumable_but_unvalidated_output_cannot_release_dependents() {
        let (mut s, p, goal) = setup();
        let ids = s.apply_research_plan(goal, PLAN).unwrap();
        s.set_stage(goal, Stage::InProgress).unwrap();
        assert_eq!(s.todo_batch_items(p), vec![goal]);
        let mut run = s.prepare_run(ids[0]).unwrap();
        run.status = "Succeeded".into();
        run.output = "Unparsed output awaiting validation".into();
        s.push_run(run);
        s.set_stage(ids[0], Stage::InProgress).unwrap();
        assert!(s.ready_research_tasks(goal).unwrap().is_empty());
        assert!(!s.goal_tasks_complete(goal));
        s.set_stage(ids[0], Stage::Done).unwrap();
        assert_eq!(s.ready_research_tasks(goal).unwrap(), vec![ids[1]]);
        s.set_stage(goal, Stage::Backlog).unwrap();
        assert!(s.todo_batch_items(p).is_empty());
    }

    #[test]
    fn independent_sources_are_ready_together_but_analysis_waits() {
        let (mut s, _, goal) = setup();
        let ids = s.apply_research_plan(goal, r#"{"tasks":[{"title":"Official","instructions":"Official filings","kind":"collect","depends_on":[]},{"title":"Market","instructions":"Market evidence","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Compare","kind":"analyze","depends_on":[0,1]},{"title":"Report","instructions":"Conclude","kind":"advise","depends_on":[2]}]}"#).unwrap();
        assert_eq!(s.ready_research_tasks(goal).unwrap(), ids[..2]);
        complete(&mut s, ids[0]);
        assert_eq!(s.ready_research_tasks(goal).unwrap(), vec![ids[1]]);
        complete(&mut s, ids[1]);
        assert_eq!(s.ready_research_tasks(goal).unwrap(), vec![ids[2]]);
        s.task_mut(goal).unwrap().stage = Stage::Backlog;
        assert!(s.ready_research_tasks(goal).is_err());
    }

    #[test]
    fn persisted_goal_execution_supports_cross_topic_concurrency_and_intra_topic_fifo() {
        let mut s = Store::empty();
        s.project_at_mut(0).unwrap().directory = "/tmp".into();
        s.set_default_model("fixture/model".into());
        let topic_a = s.create_topic(1, "Topic A").unwrap();
        let topic_b = s.create_topic(1, "Topic B").unwrap();
        let a1 = s
            .create_research_goal_in_topic("A1".into(), "Scope".into(), 1, Some(topic_a))
            .unwrap();
        let a2 = s
            .create_research_goal_in_topic("A2".into(), "Scope".into(), 1, Some(topic_a))
            .unwrap();
        let b1 = s
            .create_research_goal_in_topic("B1".into(), "Scope".into(), 1, Some(topic_b))
            .unwrap();
        for g in [a1, a2, b1] {
            s.approve_goal_plan(g);
            s.set_stage(g, Stage::InProgress).unwrap();
            let seq = s.next_goal_queue_seq();
            s.set_goal_execution_state(g, GoalExecutionState::Active { queue_seq: seq });
        }
        // Topic A head (a1) and Topic B head (b1) are both eligible concurrently;
        // a2 waits behind a1 in Topic A FIFO order.
        assert_eq!(s.active_goal_topic_heads(), vec![a1, b1]);
        assert!(s.goal_is_active_topic_head(a1));
        assert!(s.goal_is_active_topic_head(b1));
        assert!(!s.goal_is_active_topic_head(a2));

        // Pausing a1 releases Topic A's head to a2 without affecting b1.
        s.set_goal_execution_state(
            a1,
            GoalExecutionState::Paused {
                reason: GoalPauseReason::User,
            },
        );
        assert_eq!(s.active_goal_topic_heads(), vec![a2, b1]);

        // Startup settlement moves remaining Active goals to Paused(Restarted).
        assert_eq!(s.settle_active_goals_on_startup(), 2);
        assert_eq!(
            s.goal_execution_state(a2),
            GoalExecutionState::Paused {
                reason: GoalPauseReason::Restarted
            }
        );
        assert_eq!(
            s.goal_execution_state(b1),
            GoalExecutionState::Paused {
                reason: GoalPauseReason::Restarted
            }
        );
        assert!(s.active_goal_topic_heads().is_empty());

        // A previously Done goal whose execution state is Active (e.g. retrying
        // or refreshing a step) must still be an eligible topic head.
        s.set_stage(b1, Stage::Done).unwrap();
        let seq = s.next_goal_queue_seq();
        s.set_goal_execution_state(b1, GoalExecutionState::Active { queue_seq: seq });
        assert_eq!(s.active_goal_topic_heads(), vec![b1]);
        assert!(s.goal_is_active_topic_head(b1));
    }
}

use crate::{
    app::TaskApp,
    batch::{BatchState, TodoBatch},
    controls::*,
    research::ResearchKind,
    views::{col, label, row},
};
use gpui_kit::{component::Disableable, prelude::FluentBuilder, *};

impl TaskApp {
    pub(crate) fn batch_result_bodies_pending(&self) -> Vec<u64> {
        self.todo_batch
            .as_ref()
            .map(|batch| {
                batch
                    .current_items(&self.store)
                    .into_iter()
                    .flat_map(|goal| self.store.research_children(goal))
                    .filter_map(|step| self.store.research_result_body_pending(step))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn start_todo_batch(&mut self, project: u64, cx: &mut Context<Self>) {
        if !self.ready_to_run(cx) {
            return;
        }
        let items = self.store.todo_batch_items(project);
        if items.is_empty() {
            self.toast = "No approved unfinished research goals in this project".into();
            cx.notify();
            return;
        }
        if self.server_research_mode()
            && self
                .store
                .project(project)
                .is_some_and(|project| project.kind != crate::domain::ProjectKind::Automation)
        {
            for goal in items {
                let _ = self.submit_server_command(
                    "Starting research goals on the central server",
                    crate::server_client::ServerCommand::GoalStart { goal },
                    cx,
                );
            }
            return;
        }
        self.begin_goal_batch(project, items, cx);
    }

    pub fn start_goal_batch(&mut self, goal: u64, cx: &mut Context<Self>) {
        if self.route_automation_goal(goal, cx) {
            return;
        }
        if self.server_research_mode()
            && self
                .store
                .task(goal)
                .is_some_and(|task| !self.store.task_is_automation_owned(task))
        {
            if let Err(error) = self.submit_server_command(
                "Starting the research goal on the central server",
                crate::server_client::ServerCommand::GoalStart { goal },
                cx,
            ) {
                self.error = error.clone();
                self.task_start_feedback = Some((goal, error));
                cx.notify();
            }
            return;
        }
        if self.store.task_is_archived(goal) {
            self.error = "Restore the archived topic or goal before executing.".into();
            self.task_start_feedback = Some((goal, self.error.clone()));
            cx.notify();
            return;
        }
        if self
            .todo_batch
            .as_ref()
            .is_some_and(|b| b.contains_pending(goal) && matches!(b.state, BatchState::Paused(_)))
        {
            self.resume_todo_batch(cx);
            return;
        }
        if !self.ready_to_run(cx) {
            return;
        }
        let Some(task) = self.store.task(goal) else {
            return;
        };
        let project = task.project_id;
        if let Err(error) = self.store.ready_research_tasks(goal) {
            self.error = error.clone();
            self.task_start_feedback = Some((goal, error));
            cx.notify();
            return;
        }
        self.begin_goal_batch(project, vec![goal], cx);
    }

    pub(crate) fn begin_goal_batch(
        &mut self,
        project: u64,
        items: Vec<u64>,
        cx: &mut Context<Self>,
    ) {
        // An automation-owned goal can never enter the ordinary batch path, even
        // when it appears in a mixed list. Route it to its occurrence and keep only
        // normal research goals for the batch machinery.
        let items: Vec<u64> = items
            .into_iter()
            .filter(|goal| !self.route_automation_goal(*goal, cx))
            .collect();
        if items.is_empty() {
            return;
        }
        // Appending is an explicit Run action; approval alone never queues work.
        for id in &items {
            if self.store.task_is_archived(*id) || self.store.task(*id).is_none() {
                self.error = "Restore the selected research before queueing it.".into();
                cx.notify();
                return;
            }
            if !self.store.goal_execution_approved(*id) {
                self.error = "Review and run the research goal from its detail page.".into();
                cx.notify();
                return;
            }
        }
        if self
            .todo_batch
            .as_ref()
            .is_none_or(|b| b.state == BatchState::Finished)
        {
            self.batch_generation_seq = self.batch_generation_seq.wrapping_add(1);
            self.todo_batch = Some(TodoBatch {
                project_id: project,
                items: vec![],
                completed: 0,
                runs_completed: 0,
                state: BatchState::Running,
                run_ids: Default::default(),
                done_items: vec![],
                failed_items: vec![],
                failed_tasks: vec![],
            });
            // A replaced batch cannot own any in-flight admission receipt.
            self.batch_pending_runs.clear();
            self.batch_stop_waiting.clear();
        }
        let batch = self.todo_batch.as_mut().unwrap();
        let mut added = 0;
        for id in items {
            // Persist per-goal Active control intent with monotonic queue_seq
            // so execution survives independent pause/resume across topics.
            if !self.store.goal_execution_state(id).is_active() {
                let seq = self.store.next_goal_queue_seq();
                self.store.set_goal_execution_state(
                    id,
                    crate::research::GoalExecutionState::Active { queue_seq: seq },
                );
            }
            if batch.contains_pending(id) {
                continue;
            }
            if batch.done_items.contains(&id) && self.store.goal_tasks_complete(id) {
                continue;
            }
            let topic = self.store.execution_topic(id);
            if !batch.pending_topics(&self.store).contains(&topic) {
                // Re-submitting a finished/failed topic appends it behind pending topics.
                let previous: Vec<_> = batch
                    .items
                    .iter()
                    .copied()
                    .filter(|item| self.store.execution_topic(*item) == topic)
                    .collect();
                batch.items.retain(|item| !previous.contains(item));
                batch.items.extend(previous);
            }
            batch.items.retain(|item| *item != id);
            batch.done_items.retain(|item| *item != id);
            batch.failed_items.retain(|item| *item != id);
            batch
                .failed_tasks
                .retain(|task| *task != id && self.store.owning_research_goal(*task) != Some(id));
            batch.items.push(id);
            added += 1;
        }
        batch.completed = batch.done_items.len();
        self.error.clear();
        self.advance_todo_batch(cx);
        self.toast = if added > 0 {
            format!("Added {added} goals to the topic queue")
        } else {
            "Selected goals are already queued or completed".into()
        };
        self.start_pump(cx);
        cx.notify();
    }

    pub fn start_topic_batch(&mut self, topic: u64, cx: &mut Context<Self>) {
        let Some(project) = self
            .store
            .topics()
            .iter()
            .find(|t| t.id == topic && !t.archived)
            .map(|t| t.project_id)
        else {
            return;
        };
        if !self.ready_to_run(cx) {
            return;
        }
        let items = self
            .store
            .todo_batch_items(project)
            .into_iter()
            .filter(|id| self.store.task_topic(*id).is_some_and(|t| t.id == topic))
            .collect::<Vec<_>>();
        if items.is_empty() {
            self.toast = "No approved unfinished goals in this topic".into();
            cx.notify();
            return;
        }
        if self.server_research_mode()
            && self
                .store
                .project(project)
                .is_some_and(|project| project.kind != crate::domain::ProjectKind::Automation)
        {
            let needs_approval = self.store.tasks().iter().any(|task| {
                task.topic_id == Some(topic)
                    && task.stage == crate::domain::Stage::Backlog
                    && task.automation_id.is_none()
                    && task
                        .research
                        .as_ref()
                        .is_some_and(|research| research.kind == ResearchKind::Goal)
                    && !self.store.goal_execution_approved(task.id)
            });
            if needs_approval
                && let Err(error) = self.submit_server_command(
                    "Approving research goals on the central server",
                    crate::server_client::ServerCommand::ApproveGoals { topic },
                    cx,
                )
            {
                self.error = error;
                cx.notify();
                return;
            }
            for goal in items {
                if let Err(error) = self.submit_server_command(
                    "Starting research goals on the central server",
                    crate::server_client::ServerCommand::GoalStart { goal },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                    return;
                }
            }
            return;
        }
        self.begin_goal_batch(project, items, cx);
    }

    pub fn pause_todo_batch(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            let goals: Vec<u64> = self
                .store
                .tasks()
                .iter()
                .filter(|task| !task.archived && !self.store.task_is_automation_owned(task))
                .filter(|task| self.store.goal_execution_state(task.id).is_active())
                .map(|task| task.id)
                .collect();
            for goal in goals {
                if let Err(error) = self.submit_server_command(
                    "Pausing the research goal on the central server",
                    crate::server_client::ServerCommand::GoalPause { goal },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                    return;
                }
            }
            return;
        }
        if let Some(batch) = &mut self.todo_batch {
            if batch.state == BatchState::Running {
                let pending_goals: Vec<u64> = batch
                    .items
                    .iter()
                    .copied()
                    .filter(|id| batch.contains_pending(*id))
                    .collect();
                batch.state = BatchState::Paused(
                    "Paused. Already submitted tasks will finish; no new steps will start.".into(),
                );
                for goal in pending_goals {
                    self.store.set_goal_execution_state(
                        goal,
                        crate::research::GoalExecutionState::Paused {
                            reason: crate::research::GoalPauseReason::User,
                        },
                    );
                }
            }
        }
        cx.notify();
    }

    /// Gracefully pause a single research goal without affecting other
    /// concurrent topics or goals. Running steps finish and keep their results.
    pub fn pause_goal(&mut self, goal: u64, cx: &mut Context<Self>) {
        if self.store.task(goal).is_none() || self.store.task_is_archived(goal) {
            return;
        }
        if self.server_research_mode()
            && self
                .store
                .task(goal)
                .is_some_and(|task| !self.store.task_is_automation_owned(task))
        {
            if let Err(error) = self.submit_server_command(
                "Pausing the research goal on the central server",
                crate::server_client::ServerCommand::GoalPause { goal },
                cx,
            ) {
                self.error = error;
                cx.notify();
            }
            return;
        }
        self.store.set_goal_execution_state(
            goal,
            crate::research::GoalExecutionState::Paused {
                reason: crate::research::GoalPauseReason::User,
            },
        );
        self.toast = "Goal paused · running steps will finish; no new steps will start".into();
        self.persist_if_changed(true);
        cx.notify();
    }

    /// Stop a single research goal by cancelling its active, queued, inflight,
    /// and recovering runs while leaving unrelated concurrent goals untouched.
    pub fn stop_goal(&mut self, goal: u64, cx: &mut Context<Self>) {
        if self.server_research_mode()
            && self
                .store
                .task(goal)
                .is_some_and(|task| !self.store.task_is_automation_owned(task))
        {
            if let Err(error) = self.submit_server_command(
                "Stopping the research goal on the central server",
                crate::server_client::ServerCommand::GoalStop { goal },
                cx,
            ) {
                self.error = error;
                cx.notify();
            }
            return;
        }
        let children = self.store.research_children(goal);
        let run_ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                run.project_plan.is_none()
                    && (run.task_id == goal || children.contains(&run.task_id))
                    && matches!(
                        run.status.as_str(),
                        "Queued" | "Running" | "Cancelling" | "Recovering"
                    )
            })
            .map(|run| run.id)
            .collect();
        let inflight_ids: Vec<u64> = self
            .dispatch_inflight
            .values()
            .filter(|entry| {
                entry.project_plan.is_none()
                    && (entry.task_id == goal || children.contains(&entry.task_id))
            })
            .map(|entry| entry.id.run_id)
            .collect();
        self.store
            .set_goal_execution_state(goal, crate::research::GoalExecutionState::Idle);
        for id in run_ids.into_iter().chain(inflight_ids) {
            self.cancel_run_id(id, cx);
        }
        self.persist_if_changed(true);
        cx.notify();
    }
    pub fn resume_todo_batch(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            let goals: Vec<u64> = self
                .store
                .tasks()
                .iter()
                .filter(|task| !task.archived && !self.store.task_is_automation_owned(task))
                .filter(|task| self.store.goal_execution_state(task.id).is_paused())
                .map(|task| task.id)
                .collect();
            for goal in goals {
                if let Err(error) = self.submit_server_command(
                    "Resuming the research goal on the central server",
                    crate::server_client::ServerCommand::GoalStart { goal },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                    return;
                }
            }
            return;
        }
        self.persist_if_changed(true);
        if !self.ready_to_run(cx) {
            return;
        }
        for run_id in self.batch_result_bodies_pending() {
            if matches!(
                self.run_body_state.get(&run_id),
                Some(crate::history_reader::BodyLoad::Failed { .. })
            ) {
                self.run_body_state.remove(&run_id);
            }
        }
        // Settle already completed work after durable saving, without executing it again.
        let completed: Vec<_> = self
            .todo_batch
            .as_ref()
            .map(|b| {
                b.run_ids
                    .keys()
                    .copied()
                    .filter(|id| {
                        self.store.runs().iter().any(|r| {
                            r.id == *id
                                && !matches!(r.status.as_str(), "Queued" | "Running" | "Cancelling")
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut invalidated = false;
        for id in completed {
            invalidated |= self
                .store
                .runs()
                .iter()
                .find(|r| r.id == id)
                .is_some_and(|r| {
                    r.status == "Succeeded"
                        && r.research_kind.is_some_and(|k| k != ResearchKind::Goal)
                        && self.store.research_result(r.task_id).is_none()
                });
            self.complete_todo_batch_run(id, cx);
        }
        if invalidated {
            if let Some(batch) = &mut self.todo_batch {
                batch.state = BatchState::Paused("Research inputs changed while saving. Review the task, then continue to rerun.".into());
            }
            cx.notify();
            return;
        }
        if let Some(batch) = &mut self.todo_batch {
            if !matches!(batch.state, BatchState::Paused(_)) {
                return;
            }
            let pending_goals: Vec<u64> = batch
                .items
                .iter()
                .copied()
                .filter(|id| batch.contains_pending(*id))
                .collect();
            batch.state = BatchState::Running;
            for goal in pending_goals {
                if !self.store.goal_execution_state(goal).is_active() {
                    let seq = self.store.next_goal_queue_seq();
                    self.store.set_goal_execution_state(
                        goal,
                        crate::research::GoalExecutionState::Active { queue_seq: seq },
                    );
                }
            }
        }
        self.advance_todo_batch(cx);
        self.advance_active_goals(cx);
        self.start_pump(cx);
    }
    pub fn cancel_todo_batch(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            let goals: Vec<u64> = self
                .store
                .tasks()
                .iter()
                .filter(|task| !task.archived && !self.store.task_is_automation_owned(task))
                .filter(|task| self.store.goal_execution_state(task.id).is_active())
                .map(|task| task.id)
                .collect();
            for goal in goals {
                if let Err(error) = self.submit_server_command(
                    "Stopping the research goal on the central server",
                    crate::server_client::ServerCommand::GoalStop { goal },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                    return;
                }
            }
            return;
        }
        // Detach first: cancellation callbacks must not schedule replacement work.
        let pending_runs: Vec<u64> = self
            .batch_pending_runs
            .iter()
            .map(|pending| pending.run_id)
            .collect();
        let waiting: Vec<u64> = pending_runs
            .iter()
            .copied()
            .chain(
                self.todo_batch
                    .as_ref()
                    .into_iter()
                    .flat_map(|batch| batch.run_ids.keys().copied()),
            )
            .filter(|id| self.active_runs.iter().any(|active| active.id == *id))
            .collect();
        if let Some(batch) = self.todo_batch.take() {
            for goal in &batch.items {
                if self.store.goal_execution_state(*goal).is_active() {
                    self.store
                        .set_goal_execution_state(*goal, crate::research::GoalExecutionState::Idle);
                }
            }
            for id in batch.run_ids.keys() {
                self.cancel_run_id(*id, cx);
            }
        }
        // A run accepted for admission but absent from `run_ids` still owns a
        // durable intent; cancel the pending dispatch itself, not just ownership.
        for run_id in pending_runs {
            if !self.cancel_pending_dispatch(run_id, cx)
                && self.store.runs().iter().any(|run| run.id == run_id)
            {
                self.cancel_run_id(run_id, cx);
            }
        }
        // Admission receipts still in flight no longer belong to any batch.
        self.batch_pending_runs.clear();
        self.batch_generation_seq = self.batch_generation_seq.wrapping_add(1);
        self.batch_stop_waiting = waiting.clone();
        self.toast = if !waiting.is_empty() {
            format!(
                "Stop requested · {} task(s) still finishing · saved results kept",
                waiting.len()
            )
        } else if self.storage_error.is_empty() {
            "Topic queue stopped · saved results kept".into()
        } else {
            "Stop requested · cancellation not saved · see the footer".into()
        };
        cx.notify();
    }

    /// Called when a cancelled topic-queue run reaches its terminal event.
    /// The success toast is only promoted after every active process is gone.
    pub(crate) fn finish_batch_stop_run(&mut self, run_id: u64) {
        let Some(index) = self
            .batch_stop_waiting
            .iter()
            .position(|waiting| *waiting == run_id)
        else {
            return;
        };
        self.batch_stop_waiting.remove(index);
        if self.batch_stop_waiting.is_empty() && self.toast.starts_with("Stop requested ·") {
            self.toast = "Topic queue stopped · saved results kept".into();
        }
    }
    pub(crate) fn advance_todo_batch(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            return;
        }
        if self
            .todo_batch
            .as_ref()
            .is_none_or(|b| b.state != BatchState::Running)
        {
            return;
        }
        if !self.storage_error.is_empty() {
            self.todo_batch.as_mut().unwrap().state = BatchState::Paused(
                "Save failed. Restore local storage before continuing the topic queue.".into(),
            );
            cx.notify();
            return;
        }
        loop {
            let items = self.todo_batch.as_ref().unwrap().current_items(&self.store);
            if items.is_empty() {
                break;
            }
            // Saved results survive restart without their bodies in memory.
            // Hydrate the current topic before strict dependency/admission checks.
            let bodies = self.batch_result_bodies_pending();
            if !bodies.is_empty() {
                let mut sent = 0;
                for run_id in bodies {
                    if let Some(crate::history_reader::BodyLoad::Failed { error, .. }) =
                        self.run_body_state.get(&run_id)
                    {
                        self.todo_batch.as_mut().unwrap().state = BatchState::Paused(format!(
                            "Could not load a saved research result: {error}. Continue to retry."
                        ));
                        cx.notify();
                        return;
                    }
                    if self.request_run_body(run_id) {
                        sent += 1;
                        if sent >= 32 {
                            break;
                        }
                    }
                }
                return;
            }
            'items: for item in &items {
                let item = *item;
                let Some(task) = self.store.task(item).filter(|task| {
                    !self.store.task_is_archived(task.id)
                        && matches!(
                            task.stage,
                            crate::domain::Stage::InProgress | crate::domain::Stage::Done
                        )
                }) else {
                    self.todo_batch.as_mut().unwrap().failed_items.push(item);
                    continue;
                };
                let stage = task.stage;
                let candidates = match self.store.ready_research_tasks(item) {
                    Ok(ids) => ids,
                    Err(error) => {
                        self.error = error;
                        self.todo_batch.as_mut().unwrap().failed_items.push(item);
                        continue;
                    }
                };
                if self.store.goal_tasks_complete(item) {
                    self.store.sync_goal_progress(item);
                    self.store
                        .set_goal_execution_state(item, crate::research::GoalExecutionState::Idle);
                    let batch = self.todo_batch.as_mut().unwrap();
                    batch.done_items.push(item);
                    batch.completed = batch.done_items.len();
                    continue;
                }
                if self.store.goal_execution_state(item).is_paused() {
                    continue;
                }
                if stage == crate::domain::Stage::InProgress {
                    if let Err(error) = self.store.set_stage(item, crate::domain::Stage::InProgress)
                    {
                        self.error = error;
                        self.todo_batch.as_mut().unwrap().failed_items.push(item);
                        continue;
                    }
                }
                for id in candidates {
                    let batch = self.todo_batch.as_ref().unwrap();
                    // Multiple workers can finish in one poll. Their terminal events
                    // must all be finalized before a new attempt is admitted.
                    if self.task_running(id)
                        || batch.failed_tasks.contains(&id)
                        || batch.run_ids.keys().any(|run_id| {
                            self.store
                                .runs()
                                .iter()
                                .any(|run| run.id == *run_id && run.task_id == id)
                        })
                        || self.batch_pending_runs.iter().any(|pending| {
                            pending.step == id
                                && pending.goal == item
                                && pending.batch_generation == self.batch_generation_seq
                        })
                    {
                        continue;
                    }
                    match self.start_run_background_submission(id, cx) {
                        crate::app::RunSubmission::Dispatched(dispatch) => {
                            self.todo_batch
                                .as_mut()
                                .unwrap()
                                .run_ids
                                .insert(dispatch.run_id, item);
                        }
                        crate::app::RunSubmission::PendingAdmission { run_id, .. } => {
                            // The run record appears only after the exact durable
                            // admission. Do not pause the batch or claim a launch;
                            // bind membership when that receipt is applied. One
                            // admission occupies the slot, so defer every remaining
                            // candidate instead of submitting and being rejected.
                            let generation = self.batch_generation_seq;
                            self.batch_pending_runs.push(crate::app::PendingBatchRun {
                                run_id,
                                goal: item,
                                step: id,
                                batch_generation: generation,
                            });
                            break 'items;
                        }
                        crate::app::RunSubmission::Rejected => {
                            // No attempt was accepted, so this is not an exhausted task.
                            // Preserve the topic and the reason instead of silently skipping it.
                            let reason = if self.error.is_empty() {
                                "The task could not be queued. Review this task and continue."
                                    .to_string()
                            } else {
                                self.error.clone()
                            };
                            self.todo_batch.as_mut().unwrap().state =
                                BatchState::Paused(format!("Could not start task {id}: {reason}"));
                            self.task_start_feedback = Some((id, reason.clone()));
                            if let Some(goal) = self.store.task_mut(item) {
                                goal.activity.push(crate::domain::activity_event(&format!(
                                    "Topic queue paused at task {id}: {reason}"
                                )));
                            }
                            self.persist_if_changed(true);
                            cx.notify();
                            return;
                        }
                    }
                }
            }
            // Keep the entire topic active through dependency stages and retry delays.
            let busy =
                self.todo_batch
                    .as_ref()
                    .unwrap()
                    .run_ids
                    .values()
                    .any(|item| items.contains(item))
                    || self.batch_pending_runs.iter().any(|pending| {
                        items.contains(&pending.goal) || items.contains(&pending.step)
                    })
                    || items
                        .iter()
                        .any(|item| self.goal_busy(*item) || self.task_running(*item));
            if busy {
                break;
            }
            let has_failed_step = self
                .todo_batch
                .as_ref()
                .unwrap()
                .failed_tasks
                .iter()
                .any(|id| {
                    items.contains(id)
                        || self
                            .store
                            .owning_research_goal(*id)
                            .is_some_and(|goal| items.contains(&goal))
                });
            if !has_failed_step
                && items
                    .iter()
                    .any(|id| self.todo_batch.as_ref().unwrap().contains_pending(*id))
            {
                self.todo_batch.as_mut().unwrap().state = BatchState::Paused(
                    "This topic is unfinished but has no runnable steps. Review its dependencies, then continue.".into());
                cx.notify();
                return;
            }
            let batch = self.todo_batch.as_mut().unwrap();
            for item in items {
                if !batch.done_items.contains(&item) && !batch.failed_items.contains(&item) {
                    batch.failed_items.push(item);
                }
            }
            // Exhausted or blocked goals remain failed; independent later topics continue.
        }
        if let Some(batch) = &mut self.todo_batch {
            if batch.pending_topics(&self.store).is_empty() && batch.run_ids.is_empty() {
                batch.state = BatchState::Finished;
                self.toast = if batch.failed_items.is_empty() {
                    "Research completed · final reports saved locally".into()
                } else {
                    format!(
                        "Queue finished · {} goals completed · {} need attention",
                        batch.completed,
                        batch.failed_items.len()
                    )
                };
            }
        }
        cx.notify();
    }
    pub(crate) fn complete_todo_batch_run(&mut self, run_id: u64, cx: &mut Context<Self>) -> bool {
        if !self.storage_error.is_empty() {
            if let Some(batch) = &mut self.todo_batch {
                batch.state = BatchState::Paused("Save failed. Restore local storage, then continue; completed work will not be repeated.".into());
                return batch.run_ids.contains_key(&run_id);
            }
        }
        let item = self
            .todo_batch
            .as_mut()
            .and_then(|b| b.run_ids.remove(&run_id));
        let Some(item) = item else {
            // Completion of manually started work may release a batch dependency/resource.
            self.advance_todo_batch(cx);
            return false;
        };
        let run = self.store.runs().iter().find(|r| r.id == run_id).unwrap();
        let successful = run.status == "Succeeded"
            && self.storage_error.is_empty()
            && (run.research_kind == Some(ResearchKind::Goal)
                || self.store.research_result(run.task_id).is_some());
        let batch = self.todo_batch.as_mut().unwrap();
        if successful {
            batch.runs_completed += 1;
            if self.store.next_todo_batch_task(
                self.store
                    .task(item)
                    .map(|task| task.project_id)
                    .unwrap_or(batch.project_id),
                item,
            ) == Ok(None)
            {
                if !batch.done_items.contains(&item) {
                    batch.done_items.push(item);
                }
                batch.completed = batch.done_items.len();
            }
        } else {
            batch.failed_tasks.push(run.task_id);
        }
        self.advance_todo_batch(cx);
        self.advance_active_goals(cx);
        true
    }

    /// Persisted per-goal scheduler: drives all `Active` Topic Heads
    /// concurrently across Topics (FIFO within each Topic), enforces Option A
    /// steady failure isolation (drain running siblings before entering
    /// `Attention`), and isolates errors to the owning goal without pausing
    /// unrelated concurrent goals.
    pub(crate) fn advance_active_goals(&mut self, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            return;
        }
        if !self.storage_error.is_empty() {
            return;
        }
        let heads = self.store.active_goal_topic_heads();
        for goal in heads {
            // If `todo_batch` is actively driving this exact goal right now,
            // let `advance_todo_batch` handle its submission to avoid duplicate
            // tracking, while still driving all other concurrent Topic Heads.
            let owned_by_batch = self.todo_batch.as_ref().is_some_and(|batch| {
                batch.state != BatchState::Finished && batch.contains_pending(goal)
            });
            if self.store.goal_tasks_complete(goal) {
                self.store.sync_goal_progress(goal);
                self.store
                    .set_goal_execution_state(goal, crate::research::GoalExecutionState::Idle);
                continue;
            }
            // Option A steady failure isolation: if any step failed terminally,
            // stop admitting new steps for this goal; once running siblings
            // drain, transition this goal to Attention.
            if let Some((failed_step, reason)) = self.store.goal_has_terminal_failure(goal) {
                let has_inflight_sibling = self.dispatch_inflight.values().any(|entry| {
                    entry.project_plan.is_none()
                        && self.store.owning_research_goal(entry.task_id) == Some(goal)
                });
                if !self.goal_busy(goal) && !has_inflight_sibling {
                    self.store.set_goal_execution_state(
                        goal,
                        crate::research::GoalExecutionState::Attention {
                            failed_step: Some(failed_step),
                            reason,
                        },
                    );
                }
                continue;
            }
            if owned_by_batch {
                continue;
            }
            // Hydrate lazy dependency bodies before strict admission checks.
            let pending_bodies: Vec<u64> = self
                .store
                .research_children(goal)
                .into_iter()
                .filter_map(|step| self.store.research_result_body_pending(step))
                .collect();
            if !pending_bodies.is_empty() {
                for run_id in pending_bodies {
                    let _ = self.request_run_body(run_id);
                }
                continue;
            }
            let Ok(candidates) = self.store.ready_research_tasks(goal) else {
                continue;
            };
            for step_id in candidates {
                let already_inflight = self
                    .dispatch_inflight
                    .values()
                    .any(|entry| entry.project_plan.is_none() && entry.task_id == step_id);
                if self.task_running(step_id) || already_inflight {
                    continue;
                }
                match self.start_run_background_submission(step_id, cx) {
                    crate::app::RunSubmission::Dispatched(_)
                    | crate::app::RunSubmission::PendingAdmission { .. } => {}
                    crate::app::RunSubmission::Rejected => {
                        let reason = if self.error.is_empty() {
                            "The step could not be queued. Review this step and continue."
                                .to_string()
                        } else {
                            self.error.clone()
                        };
                        // Pause only this goal, never unrelated concurrent goals.
                        self.store.set_goal_execution_state(
                            goal,
                            crate::research::GoalExecutionState::Paused {
                                reason: crate::research::GoalPauseReason::Storage(reason.clone()),
                            },
                        );
                        self.task_start_feedback = Some((step_id, reason));
                        break;
                    }
                }
            }
        }
    }

    pub fn todo_batch_action(&self, project: u64, cx: &mut Context<Self>) -> AnyElement {
        let count = self
            .store
            .todo_batch_items(project)
            .into_iter()
            .filter(|id| {
                self.todo_batch
                    .as_ref()
                    .is_none_or(|b| !b.contains_pending(*id))
            })
            .count();
        let busy = self
            .todo_batch
            .as_ref()
            .is_some_and(|b| b.state != BatchState::Finished);
        button("run-project-todo", format!("{} ({count})", if busy { "Add to queue" } else { "Run / resume" }))
            .icon(assets::IconName::Play)
            .disabled(count == 0 || !self.storage_error.is_empty())
            .tooltip(crate::i18n::tr(format!("Queue approved goals. Topics run in order, with up to {} concurrent steps within the current topic.", self.store.concurrency_limit())))
            .on_click(cx.listener(move |this, _, _, cx| this.start_todo_batch(project, cx)))
            .into_any_element()
    }

    pub fn todo_batch_bar(&self, project: Option<u64>, cx: &mut Context<Self>) -> AnyElement {
        let Some(batch) = self.todo_batch.as_ref().filter(|b| {
            project.is_none_or(|p| {
                b.items
                    .iter()
                    .any(|id| self.store.task(*id).is_some_and(|t| t.project_id == p))
            })
        }) else {
            return div().into_any_element();
        };
        let colors = crate::appearance::palette(cx);
        let project_name = "Topic queue";
        let state = match batch.state {
            BatchState::Running => "Running",
            BatchState::Paused(_) => "Paused",
            BatchState::Finished if !batch.failed_items.is_empty() => "Finished with failures",
            BatchState::Finished => "Completed",
        };
        let mut actions = row().gap_1().flex_shrink_0();
        match batch.state {
            BatchState::Running => {
                actions = actions.child(
                    quiet_button("pause-todo-batch", "Pause after task")
                        .icon(assets::IconName::Pause)
                        .on_click(cx.listener(|this, _, _, cx| this.pause_todo_batch(cx))),
                )
            }
            BatchState::Paused(_) => {
                actions = actions.child(
                    primary_button("resume-todo-batch", "Continue")
                        .icon(assets::IconName::Play)
                        .on_click(cx.listener(|this, _, _, cx| this.resume_todo_batch(cx))),
                )
            }
            BatchState::Finished => {}
        }
        actions = actions.child(
            if batch.state == BatchState::Finished {
                tool_icon(
                    "clear-todo-batch",
                    assets::IconName::Close,
                    "Dismiss completed batch",
                )
            } else {
                danger_button("clear-todo-batch", "Stop topic queue")
                    .tooltip(crate::i18n::tr("Stop queued work and cancel running steps. Saved results are kept; paused goals remain available to resume."))
            }
            .on_click(cx.listener(|this, _, _, cx| this.cancel_todo_batch(cx))),
        );
        col()
            .id("todo-batch-status")
            .px_6()
            .py_2()
            .gap_1()
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(colors.line))
            .child(
                row()
                    .gap_3()
                    .justify_between()
                    .child(
                        label(
                            format!(
                                "{project_name} · {state} · {}/{} complete",
                                batch.completed,
                                batch.items.len()
                            ),
                            cx,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(actions),
            )
            .when(matches!(batch.state, BatchState::Paused(_)), |d| {
                if let BatchState::Paused(reason) = &batch.state {
                    d.child(label(reason.clone(), cx).text_color(rgb(colors.warning)))
                } else {
                    d
                }
            })
            .children(
                batch
                    .pending_topics(&self.store)
                    .into_iter()
                    .take(5)
                    .enumerate()
                    .map(|(position, topic)| {
                        let name = match topic {
                            crate::batch::ExecutionTopic::Topic(id) => self
                                .store
                                .topics()
                                .iter()
                                .find(|t| t.id == id)
                                .map(|t| t.display_name())
                                .unwrap_or_else(|| "Missing topic".into()),
                            crate::batch::ExecutionTopic::Task(id) => self
                                .store
                                .task(id)
                                .map(|t| t.title.clone())
                                .unwrap_or_else(|| "Missing goal".into()),
                        };
                        label(
                            format!(
                                "{} · {} · {}",
                                position + 1,
                                if position == 0 { "Current" } else { "Queued" },
                                name
                            ),
                            cx,
                        )
                    }),
            )
            .when(batch.pending_topics(&self.store).len() > 5, |d| {
                d.child(label(
                    format!(
                        "{} more topics queued",
                        batch.pending_topics(&self.store).len() - 5
                    ),
                    cx,
                ))
            })
            .when(!batch.failed_items.is_empty(), |d| {
                d.child(
                    label(
                        format!(
                            "{} goals need attention; later topics continue automatically.",
                            batch.failed_items.len()
                        ),
                        cx,
                    )
                    .text_color(rgb(colors.warning)),
                )
            })
            .into_any_element()
    }
}

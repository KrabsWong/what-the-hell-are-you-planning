//! Structural navigation helpers. User drill-down Back restores the typed
//! return frame first; breadcrumb structure is the fallback and explicit parent
//! navigation path.
use crate::app::{Scope, TaskApp};
use crate::domain::Store;
use gpui_kit::*;
pub use planning_core::navigation_state::{NeighborTarget, TaskNeighbor};

#[derive(Clone)]
pub(crate) enum CrumbTarget {
    View(Scope),
    Task(u64),
}
pub(crate) struct PendingResultNavigation {
    pub run_id: u64,
    pub context: Option<u64>,
    pub open_task: bool,
    pub project: Option<u64>,
}

impl TaskApp {
    pub(crate) fn defer_result_navigation(
        &mut self,
        run_id: u64,
        context: Option<u64>,
        open_task: bool,
        project: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.pending_result_navigation = None;
        if self.history_reader.is_none() || !self.store.run_body_is_lazy(run_id) {
            return false;
        }
        if self
            .store
            .runs()
            .iter()
            .any(|run| run.id == run_id && !run.output.is_empty())
        {
            return false;
        }
        if self.remote_attach.is_some() {
            // Remote body reads cross the network; switch to the task/result
            // immediately with a loading placeholder instead of freezing the UI.
            self.request_run_body(run_id);
            self.start_pump(cx);
            cx.notify();
            return false;
        }
        self.pending_result_navigation = Some(PendingResultNavigation {
            run_id,
            context,
            open_task,
            project,
        });
        self.request_run_body(run_id);
        self.start_pump(cx);
        cx.notify();
        true
    }

    pub(crate) fn apply_pending_result_navigation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = &self.pending_result_navigation else {
            return;
        };
        if !self.store.runs().iter().any(|run| run.id == pending.run_id)
            || pending
                .context
                .is_some_and(|task| self.store.task(task).is_none())
        {
            self.pending_result_navigation = None;
            return;
        }
        let failed = matches!(
            self.run_body_state.get(&pending.run_id),
            Some(crate::history_reader::BodyLoad::Failed { .. })
        );
        if self.store.run_body_is_lazy(pending.run_id) && !failed {
            return;
        }
        let pending = self.pending_result_navigation.take().unwrap();
        if let Some(project) = pending.project {
            self.structural_navigation();
            self.navigate(Scope::Project(project), window, cx);
        }
        if pending.open_task {
            if let Some(task) = pending.context {
                self.open_task(task, window, cx);
            }
        }
        // Commit the whole destination only after the read ends. Do not defer
        // again on failure: its report-specific retry must remain reachable.
        self.show_run_result = true;
        if let Some(task) = pending.context {
            self.navigation
                .recent_surfaces
                .insert(task, crate::navigation_context::RecentSurface::Result);
        }
        if pending.context.is_some() {
            self.set_result_selection(pending.context, Some(pending.run_id));
        } else {
            self.navigation.selected_attempt = Some(pending.run_id);
        }
        self.reveal_selected_run();
        cx.notify();
    }

    pub(crate) fn open_sidebar_task(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = if self.task_running(id) || self.goal_busy(id) {
            None
        } else {
            self.store.completed_sidebar_result(id)
        };
        if let Some(run) = result {
            if self.defer_result_navigation(run, Some(id), true, None, cx) {
                return;
            }
        }
        self.open_task(id, window, cx);
        if let Some(run) = result {
            self.show_task_result(run, cx);
        }
    }

    /// Ordinary research neighbors open the sidebar's completed result when one
    /// exists and fall back to the task detail otherwise.
    pub(crate) fn open_navigation_target(
        &mut self,
        target: &NeighborTarget,
        _open_result: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let NeighborTarget::Task(id) = target;
        self.open_sidebar_task(*id, window, cx);
    }

    pub(crate) fn open_task_neighbor(
        &mut self,
        neighbor: &TaskNeighbor,
        open_result: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = neighbor.resolved(&self.store) else {
            return;
        };
        self.open_navigation_target(&target, open_result, window, cx);
    }

    pub(crate) fn displayed_run_id(&self) -> Option<u64> {
        resolved_result_run_id(&self.store, self.task_result_context(), self.selected_run())
    }

    pub(crate) fn clear_navigation_overlays(&mut self) {
        self.save_feedback = None;
        self.draft = None;
        self.task_detail_modal = None;
        self.task_detail_modal_opener = None;
        let _ = self.close_task_editor_overlay();
        self.navigation.task_edit_baseline = None;
        self.new_project = None;
        self.topic_editor = None;
        self.project_rename = None;
        self.topic_move = None;
        self.planning_project = None;
        self.planning_replan_source = None;
        self.planning_topic = None;
        if self.planning_destination.is_some() {
            self.bump_planning_form_epoch();
        }
        self.planning_destination = None;
        self.planning_destination_error = None;
        self.planning_opener_focus = None;
        self.directory_project = None;
        self.clear_typed_overlays();
        self.error.clear();
    }

    pub(crate) fn go_back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_return_frames() {
            match self.back_frame() {
                Ok(crate::navigation_route::NavEffect::Back { restored }) => {
                    self.apply_return_frame(restored.frame, w, cx);
                    if let Some(notice) = restored.notice {
                        self.toast = notice;
                    }
                    cx.notify();
                }
                Ok(_) => {}
                Err(_) => {}
            }
            return;
        }
        let (parents, _) = self.navigation_path();
        if let Some((_, _, target)) = parents.last() {
            match target {
                CrumbTarget::View(scope) => self.navigate(scope.clone(), w, cx),
                CrumbTarget::Task(id) => {
                    if !self.task_running(*id)
                        && !self.goal_busy(*id)
                        && self.store.completed_sidebar_result(*id).is_some()
                    {
                        self.view_task_result(*id, cx);
                    } else {
                        self.open_task(*id, w, cx);
                    }
                }
            }
        }
    }
}

/// One resolved result selection for the reader, breadcrumbs, history and typed
/// routes. Task context may select only runs owned by that task; the global
/// results page may select only ordinary, non-archived runs. A missing or
/// cross-context selection never falls back to an arbitrary global run.
pub(crate) fn resolved_result_run_id(
    store: &Store,
    context_task: Option<u64>,
    selected_run: Option<u64>,
) -> Option<u64> {
    if let Some(task_id) = context_task {
        if store.task(task_id).is_none() {
            return None;
        }
        let belongs = |run: &crate::domain::AgentRun| {
            run.task_id == task_id || store.owning_research_goal(run.task_id) == Some(task_id)
        };
        if let Some(id) = selected_run
            && let Some(run) = store.runs().iter().find(|run| run.id == id)
            && belongs(run)
        {
            return Some(run.id);
        }
        return store
            .runs()
            .iter()
            .rev()
            .find(|run| belongs(run))
            .map(|run| run.id);
    }
    if let Some(id) = selected_run
        && let Some(run) = store.runs().iter().find(|run| run.id == id)
        && store.run_is_ordinary_result(run)
    {
        return Some(run.id);
    }
    store.latest_ordinary_result_run().map(|run| run.id)
}

#[cfg(test)]
mod tests {
    use super::NeighborTarget;
    use crate::domain::{Stage, Store};
    use planning_core::navigation_state::TaskNavigationContext;

    #[test]
    fn completed_navigation_accepts_lazy_current_results_after_restart() {
        let root = std::env::temp_dir().join(format!(
            "planning-navigation-lazy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into_owned();
        store.set_default_model("test/model".into());
        let goal = store
            .create_research_goal("Completed goal".into(), "Navigation fixture".into(), 1)
            .unwrap();
        let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Collect evidence","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Write report","kind":"advise","depends_on":[1]}]}"#).unwrap();
        let mut runs = Vec::new();
        for step in &steps {
            let mut run = store.prepare_run(*step).unwrap();
            run.status = "Succeeded".into();
            run.output = format!("Completed result for {step}");
            runs.push(run.id);
            store.push_run(run);
            store.set_stage(*step, Stage::Done).unwrap();
        }
        store.task_mut(goal).unwrap().stage = Stage::Done;
        let database = crate::sqlite_v4::SqliteV4::create_seeded(
            &root.join("workspace.sqlite3"),
            &root,
            1,
            &store,
        )
        .unwrap();
        let lazy = database.load_store_lazy().unwrap();
        for (step, run) in steps.iter().zip(&runs) {
            assert!(lazy.run_body_is_lazy(*run));
            assert!(lazy.research_result(*step).is_none());
            assert_eq!(lazy.completed_sidebar_result(*step), Some(*run));
        }
        assert!(!lazy.goal_tasks_complete(goal));
        assert_eq!(lazy.completed_sidebar_result(goal), runs.last().copied());

        let mut stale = lazy.clone();
        stale
            .task_mut(steps[0])
            .unwrap()
            .description
            .push_str(" Changed input.");
        assert_eq!(stale.completed_sidebar_result(steps[0]), None);
        assert_eq!(stale.completed_sidebar_result(goal), None);
        let mut failed = lazy.clone();
        failed.last_run_mut().unwrap().status = "Failed".into();
        assert_eq!(
            failed.completed_sidebar_result(*steps.last().unwrap()),
            None
        );
        assert_eq!(failed.completed_sidebar_result(goal), None);
        drop(database);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sidebar_requires_completion_and_a_successful_latest_result() {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory =
            std::env::temp_dir().to_string_lossy().into_owned();
        store.set_default_model("test/model".into());
        let id = store
            .create_task("Task", 1, Stage::InProgress, None)
            .unwrap();
        store.replace_policies(Store::mock().policies().to_vec());
        store.simulate_run(id).unwrap();
        let run_id = {
            let run = store.last_run_mut().unwrap();
            run.status = "Succeeded".into();
            run.output = "Final result".into();
            run.id
        };
        for stage in [
            Stage::Backlog,
            Stage::InProgress,
            Stage::InProgress,
            Stage::Review,
            Stage::Cancelled,
        ] {
            store.task_mut(id).unwrap().stage = stage;
            assert_eq!(store.completed_sidebar_result(id), None);
        }
        store.task_mut(id).unwrap().stage = Stage::Done;
        assert_eq!(store.completed_sidebar_result(id), Some(run_id));
        for status in [
            "Failed",
            "Blocked",
            "Interrupted",
            "Cancelled",
            "Queued",
            "Running",
        ] {
            store.last_run_mut().unwrap().status = status.into();
            assert_eq!(store.completed_sidebar_result(id), None);
        }
        store.last_run_mut().unwrap().status = "Succeeded".into();
        store.last_run_mut().unwrap().output.clear();
        assert_eq!(store.completed_sidebar_result(id), None);
    }

    #[test]
    fn detail_navigation_includes_completed_steps_and_wraps_across_topics() {
        let mut store = Store::empty();
        let topic_a = store.create_topic(1, "A").unwrap();
        let topic_b = store.create_topic(1, "B").unwrap();
        let a = store
            .create_research_goal_in_topic("A goal".into(), "Scope".into(), 1, Some(topic_a))
            .unwrap();
        // Create B before A's children: navigation must still follow the hierarchy.
        let b = store
            .create_research_goal_in_topic("B goal".into(), "Scope".into(), 1, Some(topic_b))
            .unwrap();
        let steps = store.apply_research_plan(a, r#"{"tasks":[{"title":"Evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analysis","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#).unwrap();
        store.task_mut(steps[0]).unwrap().stage = Stage::Done;
        store.task_mut(steps[1]).unwrap().stage = Stage::InProgress;
        store.task_mut(steps[2]).unwrap().stage = Stage::Cancelled;
        assert_eq!(store.detail_task_neighbors(steps[0]), (a, steps[1]));
        assert_eq!(store.detail_task_neighbors(steps[1]), (steps[0], steps[2]));
        assert_eq!(store.detail_task_neighbors(steps[2]), (steps[1], b));
        assert_eq!(store.detail_task_neighbors(b), (steps[2], a));
        assert_eq!(store.detail_task_neighbors(a), (b, steps[0]));
        let navigation = store.task_navigation(steps[2]);
        assert_eq!(navigation.context, TaskNavigationContext::ResearchTree);
        assert_eq!(
            navigation.previous.target,
            Some(NeighborTarget::Task(steps[1]))
        );
        assert_eq!(navigation.next.target, Some(NeighborTarget::Task(b)));
        assert!(navigation.overview.is_none());
        assert!(navigation.next.tooltip.contains("Next task"));
    }

    #[test]
    fn single_task_navigation_stays_on_current_task() {
        let mut store = Store::empty();
        let id = store
            .create_research_goal("Only goal".into(), "Scope".into(), 1)
            .unwrap();
        assert_eq!(store.detail_task_neighbors(id), (id, id));
    }

    fn run_for(task: u64, id: u64, status: &str) -> crate::domain::AgentRun {
        crate::domain::AgentRun {
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id,
            task_title: format!("Task {task}"),
            directory: String::new(),
            prompt: String::new(),
            started_at: String::new(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: None,
            exit_code: None,
            task_id: task,
            agent: "test".into(),
            model: "test/model".into(),
            stage: Stage::Done,
            status: status.into(),
            logs: vec![],
            output: "result".into(),
            attachments: vec![],
            research_kind: None,
            sources: vec![],
            input_signature: String::new(),
        }
    }

    #[test]
    fn result_selection_stays_inside_the_task_context() {
        let mut store = Store::mock();
        store.push_run(run_for(1, 10, "Succeeded"));
        store.push_run(run_for(2, 11, "Succeeded"));
        // A selected run from another task must not win over the task context.
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), Some(11)),
            Some(10)
        );
        // A deleted selection falls back to a run in the same task only.
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), Some(999)),
            Some(10)
        );
        // No run for the context is an explicit empty selection, never a global run.
        assert_eq!(super::resolved_result_run_id(&store, Some(4), None), None);
    }

    #[test]
    fn archived_task_context_keeps_its_history_readable() {
        let mut store = Store::mock();
        store.push_run(run_for(1, 10, "Succeeded"));
        store.task_mut(1).unwrap().archived = true;
        // Global results exclude archived history...
        assert_eq!(super::resolved_result_run_id(&store, None, None), None);
        // ...but an explicit archived task context still resolves its own run.
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), None),
            Some(10)
        );
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), Some(10)),
            Some(10)
        );
    }

    #[test]
    fn goal_context_includes_its_child_step_report() {
        let mut store = Store::mock();
        let child = 4;
        store.push_run(run_for(child, 30, "Succeeded"));
        store.push_run(run_for(2, 31, "Succeeded"));
        store.task_mut(child).unwrap().research = Some(crate::research::ResearchTask {
            requires_approval: false,
            kind: crate::research::ResearchKind::Advise,
            goal_id: 1,
            depends_on: vec![],
            space_name: String::new(),
            goal_execution: crate::research::GoalExecutionState::Idle,
        });
        // The goal context resolves its child step's report.
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), Some(30)),
            Some(30)
        );
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), None),
            Some(30)
        );
        // An unrelated goal's run never wins.
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), Some(31)),
            Some(30)
        );
        // Archived goal keeps the same child report readable.
        store.task_mut(1).unwrap().archived = true;
        assert_eq!(
            super::resolved_result_run_id(&store, Some(1), None),
            Some(30)
        );
        // Global results exclude the archived goal and its child tree.
        assert_eq!(super::resolved_result_run_id(&store, None, None), None);
    }
}

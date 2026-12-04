use super::*;

impl TaskApp {
    pub fn open_automations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Scope::Automations, window, cx);
        self.automation_ui.scroll.set_offset(point(px(0.), px(0.)));
    }

    pub fn open_automation(&mut self, id: u64, _window: &mut Window, cx: &mut Context<Self>) {
        if self.store.automation(id).is_none() {
            return;
        }
        self.install_route(crate::navigation_route::Route::automation_detail(id));
        self.automation_ui.selected = Some(id);
        self.automation_ui.creating = false;
        let _ = self.close_settings_overlay();
        // Results stay closed by default; the newest period is still first in
        // the history, and a row opens its result in a dialog.
        let _ = self.close_period_overlay();
        self.automation_ui.show_completed_steps = false;
        self.automation_ui.expanded_sources.clear();
        self.automation_ui.expanded_appendices.clear();
        self.automation_ui.feedback = None;
        self.automation_ui.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub fn open_automation_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.automation_ui.selected.is_none() {
            return;
        }
        self.remember_dialog_opener(window, cx);
        let _ = self.open_settings_overlay();
        let _ = self.close_period_overlay();
        self.automation_ui.cleanup_reviewed = false;
        self.automation_ui.cleanup_occurrences = 0;
        self.automation_ui.cleanup_preview.clear();
        self.automation_ui.feedback = None;
        window.focus(&self.modal_focus, cx);
        cx.notify();
    }

    pub fn close_automation_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.close_settings_overlay();
        if self.automation_ui.settings_return_to_list {
            self.automation_ui.settings_return_to_list = false;
            self.automation_ui.selected = None;
            self.install_route(crate::navigation_route::Route::AutomationList);
        }
        self.restore_dialog_opener(window, cx);
        cx.notify();
    }

    pub fn open_occurrence_result(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.occurrence(id).is_none() {
            return;
        }
        self.automation_ui.pending_period = None;
        self.pending_result_navigation = None;
        if self.history_reader.is_some() && !self.pending_period_bodies(id).is_empty() {
            self.automation_ui.pending_period = Some(id);
            self.poll_history_io(cx);
            self.start_pump(cx);
            cx.notify();
            return;
        }
        self.remember_dialog_opener(window, cx);
        let _ = self.push_period_overlay(id);
        let _ = self.close_settings_overlay();
        self.automation_ui.show_completed_steps = false;
        self.automation_ui.selected_result_doc = None;
        self.automation_ui.show_result_evidence = false;
        self.automation_ui.expanded_sources.clear();
        self.automation_ui.expanded_appendices.clear();
        self.automation_ui.feedback = None;
        if self
            .store
            .occurrence(id)
            .is_some_and(|occurrence| occurrence.unread)
        {
            self.store.mark_occurrence_read(id);
            self.persist_if_changed(true);
        }
        window.focus(&self.dialog_first_focus, cx);
        cx.notify();
    }

    /// Prepare only this period's retained results before revealing its dialog.
    pub(crate) fn pending_period_bodies(&self, id: u64) -> Vec<u64> {
        let Some(occurrence) = self.store.occurrence(id) else {
            return vec![];
        };
        let mut runs: Vec<_> = occurrence
            .final_run_id
            .or_else(|| occurrence.run_ids.last().copied())
            .into_iter()
            .collect();
        let goals = if occurrence.research_goal_ids.is_empty() {
            occurrence.research_goal_id.into_iter().collect()
        } else {
            occurrence.research_goal_ids.clone()
        };
        for goal in goals {
            for task in self.store.research_children(goal) {
                if let Some(run) = self.store.research_result_body_pending(task) {
                    runs.push(run);
                }
            }
        }
        // Include earlier attempts: a historical report may be the chosen fallback.
        runs.extend(
            self.store
                .runs()
                .iter()
                .filter(|run| run.automation_occurrence_id == Some(id))
                .map(|run| run.id),
        );
        runs.sort_unstable();
        runs.dedup();
        runs.retain(|id| {
            self.store.run_body_is_lazy(*id)
                && self
                    .store
                    .runs()
                    .iter()
                    .any(|run| run.id == *id && run.output.is_empty())
                && !matches!(
                    self.run_body_state.get(id),
                    Some(
                        crate::history_reader::BodyLoad::Failed { .. }
                            | crate::history_reader::BodyLoad::Absent
                            | crate::history_reader::BodyLoad::Loaded
                    )
                )
        });
        runs
    }

    pub(crate) fn apply_pending_period(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.automation_ui.pending_period else {
            return;
        };
        if self.store.occurrence(id).is_none() {
            self.automation_ui.pending_period = None;
        } else if self.pending_period_bodies(id).is_empty() {
            self.automation_ui.pending_period = None;
            self.open_occurrence_result(id, window, cx);
        }
    }

    /// Explicit progress action for an automation-owned step: open the period
    /// that owns it, not generic task result readers.
    pub(crate) fn open_automation_progress_for_goal(
        &mut self,
        goal: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let owned = |occurrence: &&AutomationOccurrence| {
            occurrence.research_goal_id == Some(goal)
                || occurrence.research_goal_ids.contains(&goal)
        };
        let occurrence = self
            .store
            .all_occurrences()
            .iter()
            .rev()
            .find(|occurrence| occurrence.status.is_active() && owned(occurrence))
            .or_else(|| self.store.all_occurrences().iter().rev().find(owned))
            .cloned();
        let Some(occurrence) = occurrence else {
            return false;
        };
        self.open_automation(occurrence.automation_id, window, cx);
        self.open_occurrence_result(occurrence.id, window, cx);
        true
    }

    pub fn close_occurrence_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.automation_ui.pending_period = None;
        let _ = self.close_period_overlay();
        self.automation_ui.show_completed_steps = false;
        self.automation_ui.selected_result_doc = None;
        self.automation_ui.show_result_evidence = false;
        self.automation_ui.expanded_sources.clear();
        self.automation_ui.expanded_appendices.clear();
        self.restore_dialog_opener(window, cx);
        cx.notify();
    }

    pub fn open_planning_attempt(
        &mut self,
        run_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.store.runs().iter().any(|run| run.id == run_id) {
            return;
        }
        self.automation_ui.planning_attempt_return_run = Some(run_id);
        if !self.push_planning_attempt_overlay(run_id) {
            self.automation_ui.planning_attempt_return_run = None;
            return;
        }
        window.focus(&self.modal_focus, cx);
        cx.notify();
    }

    pub fn close_planning_attempt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.close_planning_attempt_overlay();
        if self.automation_ui.planning_attempt_origin_settings {
            let _ = self.open_settings_overlay();
        }
        self.automation_ui.planning_attempt_origin_settings = false;
        let opener = self
            .automation_ui
            .planning_attempt_return_run
            .take()
            .and_then(|run_id| self.automation_ui.planning_opener_focus_for(run_id));
        if let Some(opener) = opener {
            window.focus(&opener, cx);
        } else if self.settings_overlay() {
            window.focus(&self.modal_focus, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub fn start_automation_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.install_route(crate::navigation_route::Route::automation_editor(None));
        self.automation_ui.form_epoch = self.automation_ui.form_epoch.wrapping_add(1);
        self.automation_ui.selected = None;
        self.automation_ui.creating = true;
        self.automation_ui.editing = None;
        self.automation_ui.step = 1;
        self.automation_ui.scroll.set_offset(point(px(0.), px(0.)));
        self.automation_ui.planning_automation = None;
        self.automation_ui.planning_run = None;
        self.automation_ui.pending_planning = None;
        self.automation_ui.planning_save_inflight = None;
        self.automation_ui.show_advanced = false;
        self.automation_ui.preview.clear();
        self.automation_ui.preview_error.clear();
        self.automation_ui.feedback = None;
        match self.ensure_automation_project() {
            Ok(project) => self.automation_ui.project = project,
            Err(error) => {
                self.automation_ui.creating = false;
                self.automation_ui.feedback = Some(Err(error));
                cx.notify();
                return;
            }
        }
        let draft = AutomationDraft::new(&AutomationDraftDefaults::system());
        self.automation_ui.apply_draft(&draft, cx, window);
        self.set_automation_baseline(cx);
        cx.notify();
    }

    /// Open the wizard with the frozen plan cleared so continuing generates a new
    /// plan version. Nothing changes until the new plan is reviewed and enabled.
    pub fn replan_automation(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .store
            .automation(id)
            .is_some_and(|definition| definition.shape == AutomationShape::Research)
        {
            return;
        }
        self.edit_automation(id, window, cx);
        self.automation_ui.plan = None;
        self.automation_ui.planning_automation = None;
        self.set_automation_baseline(cx);
        self.automation_ui.feedback = Some(Ok(
            "Replanning starts a new version. Adjust the request, continue, then approve the new plan."
                .into(),
        ));
        cx.notify();
    }

    /// Reopen the wizard on the planning step after the user leaves it. The
    /// in-flight planner keeps its identity so its result lands in this review.
    pub fn review_automation_planning(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.store.automation(id).is_none() {
            return;
        }
        let state = self.effective_planning_state(id);
        self.edit_automation(id, window, cx);
        self.automation_ui.step = 3;
        let planning = matches!(
            state,
            crate::automation_planning_state::AutomationPlanningState::Planning
                | crate::automation_planning_state::AutomationPlanningState::Understanding
        );
        self.automation_ui.planning_automation = planning.then_some(id);
        // Restore the in-flight attempt token only while planning is actually
        // active; a terminal or needs-review request must show the retry path,
        // not a fake planning spinner.
        self.automation_ui.planning_run = if planning {
            self.store
                .latest_planning_request(id)
                .and_then(|request| self.store.latest_request_attempt(request.id))
                .map(|run| run.id)
        } else {
            None
        };
        self.automation_ui.preview_error.clear();
        cx.notify();
    }

    pub fn edit_automation(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(definition) = self.store.automation(id).cloned() else {
            return;
        };
        self.install_route(crate::navigation_route::Route::automation_editor(Some(id)));
        self.automation_ui.form_epoch = self.automation_ui.form_epoch.wrapping_add(1);
        self.automation_ui.selected = Some(id);
        self.automation_ui.creating = true;
        self.automation_ui.editing = Some(id);
        self.automation_ui.step = 1;
        self.automation_ui.planning_automation = None;
        self.automation_ui.planning_run = None;
        self.automation_ui.pending_planning = None;
        self.automation_ui.planning_save_inflight = None;
        self.automation_ui.show_advanced = false;
        self.automation_ui.preview.clear();
        self.automation_ui.preview_error.clear();
        self.automation_ui.feedback = None;
        self.automation_ui.project = self
            .ensure_automation_project()
            .unwrap_or(definition.project_id);
        let draft =
            AutomationDraft::from_definition(&definition, &AutomationDraftDefaults::system());
        self.automation_ui.apply_draft(&draft, cx, window);
        self.set_automation_baseline(cx);
        cx.notify();
    }

    /// Switching shape discards any plan generated for the previous shape and
    /// ignores completion of an in-flight planning attempt, so an incompatible
    /// plan can never be approved silently. The saved planning run is left
    /// intact. Existing definitions are re-versioned on save, which also clears
    /// their stored approval.
    pub fn select_automation_shape(&mut self, shape: AutomationShape, cx: &mut Context<Self>) {
        if self.automation_ui.shape == shape {
            return;
        }
        self.automation_ui.shape = shape;
        self.automation_ui.plan = None;
        self.automation_ui.planning_automation = None;
        self.automation_ui.planning_run = None;
        self.automation_ui.pending_planning = None;
        self.automation_ui.planning_save_inflight = None;
        self.automation_ui.preview.clear();
        self.automation_ui.preview_error.clear();
        self.automation_ui.feedback = None;
        cx.notify();
    }

    fn automation_validate_step_one(&mut self, cx: &App) -> Result<(), String> {
        let objective = self
            .automation_ui
            .objective
            .read(cx)
            .value()
            .trim()
            .to_string();
        let expected = self
            .automation_ui
            .expected
            .read(cx)
            .value()
            .trim()
            .to_string();
        crate::automation_policy::validate_automation_fields(&objective, &expected, false)?;
        let name = self.automation_ui.name.read(cx).value().trim().to_string();
        if name.chars().count() > 160 {
            return Err("Automation names must be at most 160 characters.".into());
        }
        if !self
            .store
            .automation_project()
            .is_some_and(|project| project.id == self.automation_ui.project)
        {
            return Err("The automation workspace is not ready yet. Try again.".into());
        }
        Ok(())
    }

    /// Quick tasks are saved without any plan step; this fills the fields the
    /// domain requires while keeping the single visible input authoritative.
    fn quick_task_text(&self, cx: &App) -> (String, String) {
        let objective = self
            .automation_ui
            .objective
            .read(cx)
            .value()
            .trim()
            .to_string();
        let expected = self
            .automation_ui
            .expected
            .read(cx)
            .value()
            .trim()
            .to_string();
        let expected = if expected.is_empty() {
            "A concise answer with dates, sources and any evidence gaps.".to_string()
        } else {
            expected
        };
        (objective, expected)
    }

    fn quick_task_name(&self, objective: &str, cx: &App) -> String {
        let name = self.automation_ui.name.read(cx).value().trim().to_string();
        if !name.is_empty() {
            return name;
        }
        objective.chars().take(60).collect::<String>()
    }

    pub fn automation_wizard_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.automation_ui.feedback = None;
        if self.automation_ui.shape == AutomationShape::Research
            && self.automation_ui.plan.is_some()
        {
            let current = self
                .automation_ui
                .editing
                .and_then(|id| self.store.automation(id))
                .is_some_and(|definition| {
                    definition.objective.trim()
                        == self.automation_ui.objective.read(cx).value().trim()
                        && definition.expected_result.trim()
                            == self.automation_ui.expected.read(cx).value().trim()
                });
            if !current {
                self.automation_ui.plan = None;
            }
        }
        match self.automation_ui.step {
            1 => {
                if let Err(error) = self.automation_validate_step_one(cx) {
                    self.automation_ui.feedback = Some(Err(error));
                    cx.notify();
                    return;
                }
                self.automation_ui.step = 2;
            }
            2 => {
                let schedule = match self.automation_ui.schedule(cx) {
                    Ok(value) => value,
                    Err(error) => {
                        self.automation_ui.preview_error = error;
                        cx.notify();
                        return;
                    }
                };
                if let Err(error) = self.automation_ui.policy(cx) {
                    self.automation_ui.preview_error = error;
                    cx.notify();
                    return;
                }
                let now = Self::automation_now();
                match schedule.preview(now, now, 3) {
                    Ok(values) => self.automation_ui.preview = values,
                    Err(error) => {
                        self.automation_ui.preview_error = error;
                        cx.notify();
                        return;
                    }
                }
                if self.automation_ui.shape.is_quick() {
                    let (objective, expected) = self.quick_task_text(cx);
                    match build_quick_template(&objective, &expected) {
                        Ok(template) => {
                            self.automation_ui.plan = Some(template);
                            self.automation_ui.preview_error.clear();
                            self.automation_ui.step = 3;
                        }
                        Err(error) => self.automation_ui.preview_error = error,
                    }
                } else if self.automation_ui.plan.is_some() {
                    self.automation_ui.preview_error.clear();
                    self.automation_ui.step = 3;
                } else if self.automation_ui.planning_automation.is_some() {
                    // A changed objective/expected result is a new immutable
                    // revision; never let the in-flight plan stand in for it.
                    let changed = self.automation_ui.planning_run.is_some_and(|run_id| {
                        let objective = self
                            .automation_ui
                            .objective
                            .read(cx)
                            .value()
                            .trim()
                            .to_string();
                        let expected = self
                            .automation_ui
                            .expected
                            .read(cx)
                            .value()
                            .trim()
                            .to_string();
                        self.store
                            .runs()
                            .iter()
                            .find(|run| run.id == run_id)
                            .and_then(|run| run.planning_owner.as_ref())
                            .and_then(|owner| {
                                self.store
                                    .research_requests()
                                    .iter()
                                    .find(|request| request.id == owner.request_id)
                            })
                            .is_some_and(|request| {
                                request.input.trim() != objective
                                    || request
                                        .expected_result
                                        .as_deref()
                                        .unwrap_or_default()
                                        .trim()
                                        != expected
                            })
                    });
                    if changed {
                        match self.start_automation_planning(cx) {
                            Ok(AutomationPlanningStart::Started(automation)) => {
                                self.automation_ui.planning_automation = Some(automation);
                                self.automation_ui.preview_error.clear();
                                self.automation_ui.step = 3;
                            }
                            Ok(AutomationPlanningStart::WaitingForDraft) => {
                                self.automation_ui.preview_error.clear();
                                self.automation_ui.step = 3;
                                self.automation_ui.feedback = Some(Ok(
                                    "Saving… research preparation starts after the draft is durable."
                                        .into(),
                                ));
                            }
                            Err(error) => self.automation_ui.preview_error = error,
                        }
                    } else {
                        // The planner is already running; keep the same request instead
                        // of starting a duplicate planning run.
                        self.automation_ui.step = 3;
                    }
                } else {
                    // Research automations are planned once, here. Periods never plan.
                    match self.start_automation_planning(cx) {
                        Ok(AutomationPlanningStart::Started(automation)) => {
                            self.automation_ui.planning_automation = Some(automation);
                            self.automation_ui.preview_error.clear();
                            self.automation_ui.step = 3;
                        }
                        Ok(AutomationPlanningStart::WaitingForDraft) => {
                            self.automation_ui.preview_error.clear();
                            self.automation_ui.step = 3;
                            self.automation_ui.feedback = Some(Ok(
                                "Saving… research preparation starts after the draft is durable."
                                    .into(),
                            ));
                        }
                        Err(error) => self.automation_ui.preview_error = error,
                    }
                }
            }
            _ => {}
        }
        let _ = window;
        cx.notify();
    }

    pub fn automation_wizard_back(&mut self, cx: &mut Context<Self>) {
        if self.automation_ui.pending_planning.is_some() {
            self.automation_ui.pending_planning = None;
        }
        if self.automation_ui.step > 1 {
            self.automation_ui.step -= 1;
        }
        self.automation_ui.feedback = None;
        cx.notify();
    }

    /// Run the research planning chain once for this automation and freeze the
    /// reviewed result into a template. Later periods instantiate it directly.
    pub(super) fn start_automation_planning(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<AutomationPlanningStart, String> {
        let current_input = self.automation_draft_input(cx).ok();
        if let Some(pending) = self.automation_ui.pending_planning.as_ref() {
            let same_review = pending.form_epoch == self.automation_ui.form_epoch
                && current_input.as_ref() == Some(&pending.input);
            if same_review && self.live_has_pending_receipts() {
                // The reviewed SaveDraft is still in flight or retained for
                // Retry. Its exact durable receipt owns the one planner start.
                return Ok(AutomationPlanningStart::WaitingForDraft);
            }
            if same_review {
                // A failed save left no in-flight obligation. Drop the stale
                // intent and submit the reviewed form again.
                self.automation_ui.pending_planning = None;
            }
        }
        self.automation_ui.pending_planning = None;
        match self.save_automation_draft_outcome(cx) {
            AutomationSaveOutcome::Saved => {
                let id = self
                    .automation_ui
                    .selected
                    .or(self.automation_ui.editing)
                    .ok_or("The saved draft did not return an automation id.")?;
                // A synchronous/no-op SaveDraft normally closes the wizard.
                // Generate plan still owns the wizard while it starts planning.
                self.automation_ui.creating = true;
                self.automation_ui.editing = Some(id);
                self.automation_ui.selected = Some(id);
                self.begin_automation_planning(id, cx)?;
                self.automation_ui.feedback =
                    Some(Ok("Research request submitted. Confirm its understanding before goals are generated.".into()));
                self.toast = "Research preparation requested".into();
                Ok(AutomationPlanningStart::Started(id))
            }
            AutomationSaveOutcome::Saving {
                input,
                subject,
                form_epoch,
            } => {
                self.automation_ui.planning_save_inflight = Some(PlanningSaveIdentity {
                    input: input.clone(),
                    form_epoch,
                });
                self.automation_ui.pending_planning = Some(PendingAutomationPlanning {
                    input,
                    form_epoch,
                    automation: subject.or(self.automation_ui.editing),
                });
                Ok(AutomationPlanningStart::WaitingForDraft)
            }
            AutomationSaveOutcome::Rejected(error) => {
                self.automation_ui.planning_save_inflight = None;
                Err(error)
            }
        }
    }

    /// Create the immutable planning request and its single planner run after
    /// the reviewed draft is durable.
    fn begin_automation_planning(
        &mut self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        let objective = self
            .automation_ui
            .objective
            .read(cx)
            .value()
            .trim()
            .to_string();
        let expected = self
            .automation_ui
            .expected
            .read(cx)
            .value()
            .trim()
            .to_string();
        let project = self
            .store
            .automation(id)
            .map(|definition| definition.project_id)
            .ok_or("Automation not found.")?;
        let request = self
            .store
            .create_automation_request(id, project, &objective, &expected)?;
        // Returning to an already prepared understanding must not start another
        // model run or skip the user's confirmation.
        if self.store.request_needs_understanding(request)
            && self.store.request_understanding_ready(request)
        {
            self.automation_ui.planning_automation = None;
            self.automation_ui.planning_run = None;
            return Ok(id);
        }
        let run = self.store.prepare_request_plan(request)?;
        let run_id = run.id;
        // The typed request-plan dispatch commits the request mapping and the
        // queued run in one staged store. Planning is part of creating this
        // automation, so the wizard stays visible instead of following the run.
        self.launch_run_with_intent(
            run,
            vec![],
            crate::app::LaunchIntent::RequestPlan {
                request_id: request,
            },
            cx,
        );
        // Live admission returns before its run is merged into Store. The
        // exact reserved run identity keeps this wizard attached to that ACK.
        let accepted = self
            .store
            .runs()
            .iter()
            .any(|candidate| candidate.id == run_id)
            || self.has_inflight_admission(run_id);
        if !accepted {
            return Err(if self.error.is_empty() {
                "The plan could not start. Retry after resolving the pending change.".into()
            } else {
                self.error.clone()
            });
        }
        self.automation_ui.planning_automation = Some(id);
        self.automation_ui.planning_run = Some(run_id);
        Ok(id)
    }

    /// Resume the reviewed planning intent after the exact durable SaveDraft
    /// receipt. A newer form or a different receipt cannot consume it.
    pub(crate) fn resume_automation_planning_after_save(
        &mut self,
        subject: Option<u64>,
        receipt: &crate::live_save_app::AutomationSaveReceipt,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.automation_ui.pending_planning.clone() else {
            return;
        };
        if pending.form_epoch != receipt.form_epoch || pending.input != receipt.input {
            self.automation_ui.pending_planning = None;
            return;
        }
        if self.automation_ui.form_epoch != receipt.form_epoch
            || !self.automation_ui.creating
            || self.automation_ui.step != 3
        {
            // Back, Cancel, a newer form or a route change owns the surface;
            // never launch planning from a stale waiting intent.
            self.automation_ui.pending_planning = None;
            return;
        }
        self.automation_ui.pending_planning = None;
        let Some(id) = subject
            .or(pending.automation)
            .or(self.automation_ui.editing)
        else {
            self.automation_ui.feedback = Some(Err(
                "The durable draft did not identify an automation for planning.".into(),
            ));
            cx.notify();
            return;
        };
        self.automation_ui.editing = Some(id);
        self.automation_ui.selected = Some(id);
        match self.begin_automation_planning(id, cx) {
            Ok(_) => {
                self.automation_ui.preview_error.clear();
                self.automation_ui.step = 3;
                self.automation_ui.feedback =
                    Some(Ok("Research request submitted. Confirm its understanding before goals are generated.".into()));
                self.toast = "Research preparation requested".into();
                cx.notify();
            }
            Err(error) => {
                self.automation_ui.preview_error = error.clone();
                self.automation_ui.feedback = Some(Err(error));
            }
        }
    }

    pub(crate) fn clear_pending_automation_planning(&mut self) {
        self.automation_ui.pending_planning = None;
    }

    pub(crate) fn clear_planning_save_inflight(&mut self) {
        self.automation_ui.planning_save_inflight = None;
    }

    /// A lifecycle command must not overlap a planning/draft receipt. The
    /// receipts share the ordered primary slot; allowing both would let one
    /// completion consume the other's identity.
    pub(crate) fn automation_command_busy(&self) -> bool {
        self.navigation.pending_automation_save.is_some()
            || self.automation_ui.planning_save_inflight.is_some()
            || self.automation_ui.pending_planning.is_some()
            || self.automation_ui.automation_command_inflight.is_some()
    }

    /// Settle the exact enable/pause/resume UI after its durable receipt.
    pub(crate) fn finish_automation_command(
        &mut self,
        subject: Option<u64>,
        receipt: AutomationCommandReceipt,
        cx: &mut Context<Self>,
    ) {
        if self.automation_ui.automation_command_inflight.as_ref() == Some(&receipt) {
            self.automation_ui.automation_command_inflight = None;
        }
        match receipt {
            AutomationCommandReceipt::Enable(enable) => {
                if self.automation_ui.form_epoch != enable.form_epoch {
                    return;
                }
                match enable.id {
                    Some(id) if self.automation_ui.editing != Some(id) => return,
                    None if !self.automation_ui.creating => return,
                    _ => {}
                }
                // Same-form edits after the click are not part of the saved
                // input; keep the wizard and its dirty state.
                let same_input =
                    self.automation_draft_input(cx).ok().as_ref() == Some(&enable.input);
                if !same_input {
                    // A new Quick creation has just become durable. Keep the
                    // same open form and adopt the created identity so the next
                    // Save/Enable updates that definition instead of creating a
                    // second one. Never clear newer fields or the dirty baseline.
                    if enable.id.is_none()
                        && self.automation_ui.creating
                        && self.automation_ui.editing.is_none()
                        && let Some(id) = subject
                    {
                        self.automation_ui.editing = Some(id);
                        self.automation_ui.selected = Some(id);
                    }
                    self.automation_ui.feedback = Some(Ok(
                        "Enabled the saved version; newer edits remain unsaved.".into(),
                    ));
                    self.toast = "Automation enabled · newer edits remain unsaved".into();
                    return;
                }
                if subject.or(enable.id).is_none() {
                    return;
                }
                self.automation_ui.creating = false;
                self.automation_ui.editing = None;
                // Enabling closes the wizard onto the list. The inline feedback
                // and footer toast confirm the result; an empty detail page
                // would only repeat boilerplate before any period has run.
                self.automation_ui.selected = None;
                self.install_route(crate::navigation_route::Route::AutomationList);
                self.automation_ui.step = 1;
                self.navigation.automation_baseline = None;
                self.automation_ui.pending_planning = None;
                self.automation_ui.planning_save_inflight = None;
                self.automation_ui.feedback =
                    Some(Ok("Enabled. The first run starts after this moment.".into()));
                self.toast = "Automation enabled".into();
                self.start_pump(cx);
            }
            AutomationCommandReceipt::Pause {
                id,
                form_epoch,
                creating,
            } => {
                let matches = self.automation_ui.form_epoch == form_epoch
                    && self.automation_ui.creating == creating
                    && if creating {
                        self.automation_ui.editing == Some(id)
                    } else {
                        self.automation_ui.selected == Some(id)
                    };
                if matches {
                    self.automation_ui.feedback = Some(Ok(
                        "Paused. Future triggers stopped and unstarted requests were cancelled. A running period can finish."
                            .into(),
                    ));
                }
                self.toast = "Automation paused".into();
                self.start_pump(cx);
            }
            AutomationCommandReceipt::Resume {
                id,
                form_epoch,
                creating,
            } => {
                let matches = self.automation_ui.form_epoch == form_epoch
                    && self.automation_ui.creating == creating
                    && if creating {
                        self.automation_ui.editing == Some(id)
                    } else {
                        self.automation_ui.selected == Some(id)
                    };
                if matches {
                    self.automation_ui.feedback = Some(Ok(
                        "Enabled again. The next trigger is computed from now; time spent paused is not backfilled."
                            .into(),
                    ));
                }
                self.toast = "Automation enabled".into();
                self.start_pump(cx);
                self.arm_automation_timer(cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn automation_planning_pending(&self) -> bool {
        self.automation_ui.pending_planning.is_some()
    }

    pub(crate) fn automation_understanding_ready(
        &mut self,
        automation: u64,
        run_id: u64,
        cx: &App,
    ) {
        if self.automation_ui.planning_run == Some(run_id)
            && self.automation_ui.planning_automation == Some(automation)
            && self.automation_ui.shape == AutomationShape::Research
        {
            self.automation_ui.planning_automation = None;
            self.automation_ui.planning_run = None;
            self.automation_ui.feedback = None;
        }
        let _ = cx;
    }

    /// Called when the planner run finishes so the review step shows the frozen
    /// plan. Only the attempt that started this wizard may update it; a stale
    /// completion is left in durable state but cannot repopulate a discarded
    /// plan, move the wizard, or revive a previous shape.
    pub(crate) fn automation_plan_ready(&mut self, automation: u64, run_id: u64, cx: &App) {
        let accepted = self.automation_ui.planning_run == Some(run_id)
            && self.automation_ui.planning_automation == Some(automation)
            && self.automation_ui.shape == AutomationShape::Research;
        if accepted {
            let request_matches = self
                .store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .and_then(|run| run.planning_owner.as_ref())
                .and_then(|owner| {
                    self.store
                        .research_requests()
                        .iter()
                        .find(|request| request.id == owner.request_id)
                        .map(|request| (request, owner))
                })
                .is_some_and(|(request, owner)| {
                    let objective = self
                        .automation_ui
                        .objective
                        .read(cx)
                        .value()
                        .trim()
                        .to_string();
                    let expected = self
                        .automation_ui
                        .expected
                        .read(cx)
                        .value()
                        .trim()
                        .to_string();
                    owner.automation_id == Some(automation)
                        && request.automation_id == Some(automation)
                        && request.input.trim() == objective
                        && request
                            .expected_result
                            .as_deref()
                            .unwrap_or_default()
                            .trim()
                            == expected
                });
            self.automation_ui.planning_automation = None;
            self.automation_ui.planning_run = None;
            if !request_matches {
                self.automation_ui.plan = None;
                self.automation_ui.feedback = Some(Err(
                    "The plan that finished belongs to earlier planning text. The saved draft is unchanged; continue to replan against the current objective and expected result."
                        .into(),
                ));
                self.toast = "Plan kept as history · replan the edited request".into();
                self.persist_if_changed(true);
                return;
            }
            let template = self
                .store
                .automation(automation)
                .and_then(|definition| definition.template.clone());
            self.automation_ui.plan = template;
            if let Some(baseline) = self.navigation.automation_baseline.as_mut() {
                baseline.plan = self.automation_ui.plan.clone();
            }
            self.automation_ui.feedback = Some(Ok(
                "Plan generated · review the goals and steps before enabling.".into(),
            ));
            self.toast = "Automation plan generated · review and approve".into();
        }
        self.persist_if_changed(true);
    }

    /// Read the validated form into the domain command input. All schedule,
    /// policy, template and approval rules remain in their existing owners.
    pub(crate) fn automation_draft_input(
        &mut self,
        cx: &App,
    ) -> Result<crate::domain_command::AutomationDraftInput, String> {
        self.automation_validate_step_one(cx)?;
        let schedule = self.automation_ui.schedule(cx)?;
        let policy = self.automation_ui.policy(cx)?;
        let shape = self.automation_ui.shape;
        let (objective, expected) = self.quick_task_text(cx);
        let name = self.quick_task_name(&objective, cx);
        let template = if shape.is_quick() {
            Some(build_quick_template(&objective, &expected)?)
        } else {
            self.automation_ui.plan.clone()
        };
        Ok(crate::domain_command::AutomationDraftInput {
            project: self.automation_ui.project,
            shape,
            name,
            objective,
            expected_result: expected,
            schedule,
            policy,
            template,
        })
    }

    pub fn save_automation_draft(&mut self, cx: &mut Context<Self>) -> bool {
        matches!(
            self.save_automation_draft_outcome(cx),
            AutomationSaveOutcome::Saved
        )
    }

    /// Distinguishes a genuine in-flight durable save from a rejection. The
    /// dirty-exit decision keeps its modal open and waits for the exact ACK.
    pub(crate) fn save_automation_draft_outcome(
        &mut self,
        cx: &mut Context<Self>,
    ) -> AutomationSaveOutcome {
        self.automation_ui.feedback = None;
        let input = match self.automation_draft_input(cx) {
            Ok(input) => input,
            Err(error) => {
                self.automation_ui.feedback = Some(Err(error.clone()));
                cx.notify();
                return AutomationSaveOutcome::Rejected(error);
            }
        };
        let command = crate::domain_command::Command::SaveDraft {
            id: self.automation_ui.editing,
            input: input.clone(),
            now: Self::automation_now(),
        };
        self.navigation.pending_automation_save =
            Some(crate::live_save_app::AutomationSaveReceipt {
                input: input.clone(),
                form_epoch: self.automation_ui.form_epoch,
            });
        let outcome = match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { subject }) => {
                if let Some(id) = subject {
                    self.automation_ui.editing = Some(id);
                    self.automation_ui.selected = Some(id);
                }
                self.automation_ui.feedback = Some(Ok(
                    "Saving… the draft becomes durable after acknowledgement.".into(),
                ));
                AutomationSaveOutcome::Saving {
                    input,
                    subject,
                    form_epoch: self.automation_ui.form_epoch,
                }
            }
            Ok(crate::command_app::CommandRun::Durable(receipt)) => {
                let id = receipt.subject.expect("save draft returns a definition id");
                self.automation_ui.creating = false;
                self.automation_ui.selected = Some(id);
                let status = self
                    .store
                    .automation(id)
                    .map(|definition| definition.status)
                    .unwrap_or(DefinitionStatus::Draft);
                let message = match status {
                    DefinitionStatus::Enabled => "Saved. The enabled version remains approved.",
                    DefinitionStatus::Paused => "Saved. The automation remains paused.",
                    DefinitionStatus::NeedsAttention => {
                        "No changes. Resolve the listed problem before it can run."
                    }
                    _ => "Draft saved. Nothing will run until you enable it.",
                };
                self.automation_ui.feedback = Some(Ok(message.into()));
                self.toast = "Automation saved locally".into();
                AutomationSaveOutcome::Saved
            }
            Err(error) => {
                self.automation_ui.feedback = Some(Err(error.clone()));
                AutomationSaveOutcome::Rejected(error)
            }
        };
        // A rejected/preparation failure or legacy synchronous save never takes
        // the handoff. Never let a later unrelated command consume it.
        self.navigation.pending_automation_save = None;
        cx.notify();
        outcome
    }

    pub fn enable_automation(&mut self, cx: &mut Context<Self>) {
        self.automation_ui.feedback = None;
        if self.automation_command_busy() {
            self.automation_ui.feedback = Some(Err(
                "Wait for the pending save or planning receipt before enabling this automation."
                    .into(),
            ));
            cx.notify();
            return;
        }
        // A research plan is bound to the request it was generated from. Editing the
        // wording without replanning would silently approve a different task.
        if self.automation_ui.shape == AutomationShape::Research
            && let Some(id) = self.automation_ui.editing
            && let Some(definition) = self.store.automation(id)
            && definition.template.is_some()
            && let Some(request) = self.store.latest_planning_request(id)
        {
            let objective = self
                .automation_ui
                .objective
                .read(cx)
                .value()
                .trim()
                .to_string();
            let expected = self
                .automation_ui
                .expected
                .read(cx)
                .value()
                .trim()
                .to_string();
            if request.input.trim() != objective
                || request
                    .expected_result
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    != expected
            {
                self.automation_ui.feedback = Some(Err(
                    "The research request or expected result changed after planning. Use Replan to generate and review a new plan before enabling."
                        .into(),
                ));
                cx.notify();
                return;
            }
            if let Some(problem) = self.store.plan_binding_problem(definition) {
                self.automation_ui.feedback = Some(Err(problem));
                cx.notify();
                return;
            }
        }
        let input = match self.automation_draft_input(cx) {
            Ok(input) => input,
            Err(error) => {
                self.automation_ui.feedback = Some(Err(error));
                cx.notify();
                return;
            }
        };
        let enable_input = input.clone();
        let command = crate::domain_command::Command::Enable {
            id: self.automation_ui.editing,
            input,
            materials: vec![],
            now: Self::automation_now(),
        };
        let enable_id = self.automation_ui.editing;
        let enable_epoch = self.automation_ui.form_epoch;
        let receipt = AutomationCommandReceipt::Enable(AutomationEnableReceipt {
            id: enable_id,
            form_epoch: enable_epoch,
            input: enable_input,
        });
        self.automation_ui.pending_command = Some(receipt.clone());
        self.automation_ui.automation_command_inflight = Some(receipt.clone());
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback = Some(Ok(
                    "Saving… enabling finishes after the durable receipt.".into(),
                ));
            }
            Ok(crate::command_app::CommandRun::Durable(receipt_subject)) => {
                let id = receipt_subject
                    .subject
                    .expect("enable returns a definition id");
                self.automation_ui.pending_command = None;
                if self.automation_ui.automation_command_inflight.is_some() {
                    self.automation_ui.automation_command_inflight = None;
                    self.finish_automation_command(Some(id), receipt, cx);
                }
            }
            Err(error) => {
                self.automation_ui.pending_command = None;
                self.automation_ui.automation_command_inflight = None;
                self.automation_ui.feedback = Some(Err(error));
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_unstarted_automation_work(&mut self, occurrences: &[u64]) {
        let runs: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                run.status == "Queued"
                    && run
                        .automation_occurrence_id
                        .is_some_and(|id| occurrences.contains(&id))
            })
            .map(|run| run.id)
            .collect();
        self.queued_runs.retain(|(run, _)| !runs.contains(run));
        let ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|r| runs.contains(&r.id))
            .map(|r| r.id)
            .collect();
        for run_id in ids {
            let Some(run) = self.store.run_mut(run_id) else {
                continue;
            };
            run.status = "Cancelled".into();
            run.ended_at = Some(crate::opencode::timestamp());
            run.logs.push(
                "[automation] Cancelled before starting because its request was replaced, paused or archived."
                    .into(),
            );
        }
    }

    pub fn pause_automation_ui(&mut self, id: u64, cx: &mut Context<Self>) {
        let on_detail = self.automation_ui.selected == Some(id) && !self.automation_ui.creating;
        if self.automation_command_busy() {
            let message =
                "Wait for the pending save or planning receipt before pausing this automation.";
            if on_detail {
                self.automation_ui.feedback = Some(Err(message.into()));
            } else {
                self.toast = message.into();
            }
            cx.notify();
            return;
        }
        let command = crate::domain_command::Command::AutomationPause {
            id,
            now: Self::automation_now(),
        };
        let receipt = AutomationCommandReceipt::Pause {
            id,
            form_epoch: self.automation_ui.form_epoch,
            creating: self.automation_ui.creating,
        };
        self.automation_ui.pending_command = Some(receipt.clone());
        self.automation_ui.automation_command_inflight = Some(receipt.clone());
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                let message = "Saving… the pause applies after the durable receipt.";
                if on_detail {
                    self.automation_ui.feedback = Some(Ok(message.into()));
                } else {
                    self.toast = message.into();
                }
            }
            Ok(crate::command_app::CommandRun::Durable(_)) => {
                self.automation_ui.pending_command = None;
                if self.automation_ui.automation_command_inflight.is_some() {
                    self.automation_ui.automation_command_inflight = None;
                    self.finish_automation_command(Some(id), receipt, cx);
                }
            }
            Err(error) => {
                self.automation_ui.pending_command = None;
                self.automation_ui.automation_command_inflight = None;
                if on_detail {
                    self.automation_ui.feedback = Some(Err(error));
                } else {
                    self.toast = error.into();
                }
            }
        }
        cx.notify();
    }

    pub fn resume_automation_schedule(&mut self, id: u64, cx: &mut Context<Self>) {
        let on_detail = self.automation_ui.selected == Some(id) && !self.automation_ui.creating;
        if self.automation_command_busy() {
            let message =
                "Wait for the pending save or planning receipt before resuming this automation.";
            if on_detail {
                self.automation_ui.feedback = Some(Err(message.into()));
            } else {
                self.toast = message.into();
            }
            cx.notify();
            return;
        }
        let command = crate::domain_command::Command::ResumeSchedule {
            id,
            now: Self::automation_now(),
        };
        let receipt = AutomationCommandReceipt::Resume {
            id,
            form_epoch: self.automation_ui.form_epoch,
            creating: self.automation_ui.creating,
        };
        self.automation_ui.pending_command = Some(receipt.clone());
        self.automation_ui.automation_command_inflight = Some(receipt.clone());
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                let message = "Saving… the schedule resumes after the durable receipt.";
                if on_detail {
                    self.automation_ui.feedback = Some(Ok(message.into()));
                } else {
                    self.toast = message.into();
                }
            }
            Ok(crate::command_app::CommandRun::Durable(_)) => {
                self.automation_ui.pending_command = None;
                if self.automation_ui.automation_command_inflight.is_some() {
                    self.automation_ui.automation_command_inflight = None;
                    self.finish_automation_command(Some(id), receipt, cx);
                }
            }
            Err(error) => {
                self.automation_ui.pending_command = None;
                self.automation_ui.automation_command_inflight = None;
                if on_detail {
                    self.automation_ui.feedback = Some(Err(error));
                } else {
                    self.toast = error.into();
                }
            }
        }
        cx.notify();
    }

    /// Retry one period in place. This is a period command: it never enables a
    /// paused schedule, never moves the cursor and never changes the definition.
    /// A terminal period reopens against its original approved snapshot; finished
    /// steps keep their results and the original reference time.
    pub fn retry_automation_occurrence(&mut self, occurrence: u64, cx: &mut Context<Self>) {
        let Some(occurrence) = self.store.occurrence(occurrence).cloned() else {
            return;
        };
        if let Some(blocker) = self
            .store
            .occurrence_retry_blocker(&occurrence)
            .or_else(|| self.occurrence_recovery_blocker(&occurrence))
        {
            self.automation_ui.feedback = Some(Err(blocker));
            cx.notify();
            return;
        }
        if occurrence.status.is_active() {
            match self.enqueue_automation_occurrence(occurrence.id, cx) {
                crate::automation_runtime::AutomationEnqueueOutcome::Queued
                | crate::automation_runtime::AutomationEnqueueOutcome::Requeued => {
                    self.toast = "Resuming this period's unfinished steps.".into();
                }
                crate::automation_runtime::AutomationEnqueueOutcome::Pending => {
                    self.toast =
                        "Saving the period retry · unfinished steps resume after the receipt."
                            .into();
                }
                crate::automation_runtime::AutomationEnqueueOutcome::AlreadyActive => {
                    self.toast =
                        "This period already has an active run; nothing new was queued.".into();
                }
                crate::automation_runtime::AutomationEnqueueOutcome::Skipped(reason) => {
                    self.automation_ui.feedback = Some(Err(reason));
                }
                crate::automation_runtime::AutomationEnqueueOutcome::Failed(error) => {
                    self.automation_ui.feedback = Some(Err(error));
                }
            }
            cx.notify();
            return;
        }
        let command = crate::domain_command::Command::RetryOccurrence {
            occurrence: occurrence.id,
            now: Self::automation_now(),
        };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.toast = "Saving… the period retry applies after the durable receipt.".into();
            }
            Ok(crate::command_app::CommandRun::Durable(_)) => {
                self.toast = format!(
                    "Retrying period {} in place · approved version v{} · finished steps keep their results.",
                    occurrence.id, occurrence.definition_version
                );
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    pub fn run_automation_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let command = crate::domain_command::Command::RunNow {
            automation: id,
            request_id: crate::opencode::new_session_id(),
            now: Self::automation_now(),
        };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback = Some(Ok(
                    "Saving… the manual run queues after the durable receipt.".into(),
                ));
            }
            Ok(crate::command_app::CommandRun::Durable(_)) => {
                self.automation_ui.feedback = Some(Ok(
                    "Manual run queued. It uses the same approval and automation queue; the schedule did not move."
                        .into(),
                ));
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    pub fn stop_automation_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let occurrence = self.store.automation_active(id).map(|o| o.id);
        let Some(occurrence) = occurrence else {
            self.automation_ui.feedback = Some(Err("There is no active run to stop.".into()));
            cx.notify();
            return;
        };
        let outcome = self.stop_automation_safely(occurrence, cx);
        self.automation_ui.feedback = Some(stop_outcome_feedback(&outcome));
        cx.notify();
    }

    /// Cancel one active period (including one waiting for its retry) from the
    /// results list or its result dialog. The automation keeps its schedule.
    pub fn cancel_automation_occurrence_ui(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(occurrence) = self.store.occurrence(id) else {
            return;
        };
        if !occurrence.status.is_active() {
            self.toast = "This period is no longer active.".into();
            cx.notify();
            return;
        }
        let outcome = self.stop_automation_safely(id, cx);
        self.toast = match &outcome {
            crate::domain_command::StopOutcome::Stopped { .. } => {
                "Period cancelled · its scheduled retry was stopped".into()
            }
            crate::domain_command::StopOutcome::StopRequestedNotDurable { .. }
            | crate::domain_command::StopOutcome::StopRequestFailed { .. }
            | crate::domain_command::StopOutcome::AlreadyEnded { durable: false } => {
                "Stop requested · cancellation not saved · see the footer".into()
            }
            crate::domain_command::StopOutcome::AlreadyEnded { durable: true } => {
                "This period already ended · no restart will be attempted".into()
            }
        };
        cx.notify();
    }

    /// Kept for the list-level workflow that will own Copy and Archive; both
    /// actions are intentionally absent from the detail page for now.
    #[allow(dead_code)]
    pub fn copy_automation_ui(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let command = crate::domain_command::Command::Copy {
            id,
            now: Self::automation_now(),
        };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback = Some(Ok(
                    "Saving… the copy is created after the durable receipt.".into(),
                ));
            }
            Ok(crate::command_app::CommandRun::Durable(receipt)) => {
                if let Some(copy) = receipt.subject {
                    self.open_automation(copy, window, cx);
                }
                self.automation_ui.feedback = Some(Ok(
                    "Copied as an unapproved draft. History was not copied.".into(),
                ));
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    #[allow(dead_code)]
    pub fn archive_automation_ui(&mut self, id: u64, cx: &mut Context<Self>) {
        let command = crate::domain_command::Command::Archive {
            id,
            now: Self::automation_now(),
        };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback = Some(Ok(
                    "Saving… the archive applies after the durable receipt.".into(),
                ));
            }
            Ok(crate::command_app::CommandRun::Durable(_)) => {
                self.automation_ui.selected = None;
                self.automation_ui.creating = false;
                self.toast = "Automation archived · history kept".into();
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    pub fn toggle_automation_read(&mut self, occurrence: u64, cx: &mut Context<Self>) {
        let unread = self.store.occurrence(occurrence).is_some_and(|o| o.unread);
        let command = crate::domain_command::Command::SetRead {
            occurrence,
            unread: !unread,
        };
        if let Err(error) = self.execute_command(command, cx) {
            self.automation_ui.feedback = Some(Err(error));
        }
        cx.notify();
    }

    pub fn set_automation_notification(&mut self, id: u64, enabled: bool, cx: &mut Context<Self>) {
        let command = crate::domain_command::Command::SetAutomationNotification { id, enabled };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback =
                    Some(Ok("Saving… completion notification preference.".into()));
            }
            Ok(crate::command_app::CommandRun::Durable(receipt)) => {
                self.automation_ui.feedback = receipt
                    .feedback
                    .map(|feedback| Ok(format!("{} · {}", feedback.title, feedback.detail)));
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    pub fn set_automation_publish(&mut self, id: u64, enabled: bool, cx: &mut Context<Self>) {
        let command = crate::domain_command::Command::SetAutomationPublish { id, enabled };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback = Some(Ok("Saving… GitHub sync preference.".into()));
            }
            Ok(crate::command_app::CommandRun::Durable(receipt)) => {
                self.automation_ui.feedback = receipt
                    .feedback
                    .map(|feedback| Ok(format!("{} · {}", feedback.title, feedback.detail)));
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    pub fn set_automation_external_actions(
        &mut self,
        id: u64,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let command =
            crate::domain_command::Command::SetAutomationExternalActions { id, enabled };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.feedback =
                    Some(Ok("Saving… external-action preference.".into()));
            }
            Ok(crate::command_app::CommandRun::Durable(receipt)) => {
                self.automation_ui.feedback = receipt
                    .feedback
                    .map(|feedback| Ok(format!("{} · {}", feedback.title, feedback.detail)));
            }
            Err(error) => self.automation_ui.feedback = Some(Err(error)),
        }
        cx.notify();
    }

    pub fn automation_cleanup_preview(&mut self, id: u64, cx: &mut Context<Self>) {
        match self
            .store
            .automation_log_cleanup(id, Self::automation_now(), false)
        {
            Ok((occurrences, bytes, _)) => {
                self.automation_ui.cleanup_occurrences = occurrences;
                self.automation_ui.cleanup_preview = if occurrences == 0 {
                    "No old detailed logs to clear.".into()
                } else {
                    format!(
                        "{occurrences} completed period(s), {:.1} KB of detailed logs. Reports, sources, materials and recovery records are kept.",
                        bytes as f64 / 1024.
                    )
                };
            }
            Err(error) => {
                self.automation_ui.cleanup_occurrences = 0;
                self.automation_ui.cleanup_preview = error;
            }
        }
        self.automation_ui.cleanup_reviewed = true;
        cx.notify();
    }

    pub fn automation_cleanup_apply(&mut self, id: u64, cx: &mut Context<Self>) {
        self.automation_ui.cleanup_reviewed = false;
        self.automation_ui.cleanup_occurrences = 0;
        let command = crate::domain_command::Command::CleanupLogs {
            id,
            now: Self::automation_now(),
            apply: true,
        };
        match self.execute_command(command, cx) {
            Ok(crate::command_app::CommandRun::Saving { .. }) => {
                self.automation_ui.cleanup_preview =
                    "Saving… cleanup completes after the durable receipt.".into();
            }
            Ok(crate::command_app::CommandRun::Durable(receipt)) => {
                if let Some(feedback) = receipt.feedback {
                    self.automation_ui.cleanup_preview = format!(
                        "{} · {}. Results and recovery records remain.",
                        feedback.title, feedback.detail
                    );
                }
                self.automation_ui.feedback = Some(Ok("Log cleanup completed.".into()));
            }
            Err(error) => self.automation_ui.cleanup_preview = error,
        }
        cx.notify();
    }
}

pub(super) fn set_input(
    cx: &mut Context<TaskApp>,
    input: &Entity<InputState>,
    value: &str,
    window: &mut Window,
) {
    let value = value.to_string();
    input.update(cx, |state, cx| state.set_value(value, window, cx));
}
pub(super) fn set_textarea(
    cx: &mut Context<TaskApp>,
    input: &Entity<TextareaState>,
    value: &str,
    window: &mut Window,
) {
    let value = value.to_string();
    input.update(cx, |state, cx| state.set_value(value, window, cx));
}

/// Small read-only presentation helpers used by the views below.
pub fn latest_occurrence<'a>(
    store: &'a Store,
    automation: u64,
) -> Option<&'a AutomationOccurrence> {
    crate::automation_activity::newest(
        store
            .all_occurrences()
            .iter()
            .filter(|o| o.automation_id == automation),
    )
}

pub fn occurrence_report<'a>(
    store: &'a Store,
    occurrence: &AutomationOccurrence,
) -> Option<&'a crate::domain::AgentRun> {
    crate::result_presentation::occurrence_report(store, occurrence)
}

pub fn occurrence_status_color(
    status: OccurrenceStatus,
    palette: &crate::appearance::Palette,
) -> u32 {
    match status {
        OccurrenceStatus::Succeeded => palette.success,
        OccurrenceStatus::Failed => palette.danger,
        OccurrenceStatus::Running | OccurrenceStatus::WaitingRetry => palette.accent,
        OccurrenceStatus::Verifying => palette.warning,
        OccurrenceStatus::Skipped | OccurrenceStatus::Cancelled | OccurrenceStatus::Interrupted => {
            palette.muted
        }
        OccurrenceStatus::Queued => palette.secondary,
    }
}

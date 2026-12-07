//! Local automation scheduling glue. Pure domain logic lives in `planning-core`.
pub use planning_core::automation_runtime::*;

use crate::app::TaskApp;
use crate::automation::*;

impl TaskApp {
    pub fn automation_now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// Wake at the nearest due time, bounded to 30 seconds so wall-clock changes
    /// and system wake are noticed without an execution-pump poll loop.
    pub(crate) fn arm_automation_timer(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.automation_timer_armed {
            return;
        }
        let Some(next_due) = self.store.next_automation_due() else {
            self.automation_timer_armed = false;
            return;
        };
        self.automation_timer_armed = true;
        self.automation_generation = self.automation_generation.wrapping_add(1);
        let generation = self.automation_generation;
        let now = Self::automation_now();
        let mut delay = (next_due - now).max(0).clamp(0, 30) as u64;
        if let Some(until) = self.automation_backoff_until {
            let now_instant = std::time::Instant::now();
            let remaining = until.saturating_duration_since(now_instant);
            delay = delay.max(remaining.as_secs() + (remaining.subsec_nanos() > 0) as u64);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(delay * 1000 + 10))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.automation_generation == generation {
                    this.automation_timer_armed = false;
                    this.poll_automations(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn cancel_automation_timer(&mut self) {
        self.automation_generation = self.automation_generation.wrapping_add(1);
        self.automation_timer_armed = false;
        self.automation_backoff_until = None;
        self.automation_started.clear();
    }

    pub fn poll_automations(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.stop_journal_error.is_some() {
            return;
        }
        if self.workspace_required || self.storage.is_none() || !self.storage_error.is_empty() {
            return;
        }
        let now = Self::automation_now();
        let plans = self.store.plan_automation_ticks(now);
        if !plans.is_empty() {
            if let Err(error) = self.live_reserve_auxiliary(4096 + 16 * plans.len()) {
                self.error = error;
                self.automation_backoff_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                self.automation_timer_armed = false;
                self.arm_automation_timer(cx);
                cx.notify();
                return;
            }
            // Live mode keeps the optimistic cursor and writes the typed group;
            // a failed write blocks dispatch instead of cloning/restoring the
            // whole history on the UI thread.
            let rollback = (!self.live_persistence_active()).then(|| self.store.clone());
            let mut commits = vec![];
            let mut failure = None;
            for plan in &plans {
                let automation = plan.automation_id;
                match self.store.commit_automation_tick(plan, now) {
                    Ok(commit) => {
                        if self
                            .store
                            .automation(automation)
                            .is_some_and(|a| a.status == DefinitionStatus::NeedsAttention)
                            && self
                                .store
                                .automation(automation)
                                .and_then(|a| a.attention_reason.clone())
                                .is_some_and(|r| r.starts_with("Paused after"))
                        { /* expected threshold state */
                        }
                        commits.push(commit)
                    }
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            if failure.is_none() && !commits.is_empty() {
                let mut queued = Vec::new();
                let mut superseded = Vec::new();
                for commit in &commits {
                    queued.extend(commit.queued.iter().copied());
                    superseded.extend(commit.superseded.iter().copied());
                }
                // Dispatch effects run only after this cursor/occurrence group
                // is durable. The completion is retained by epoch in the bounded
                // follow-up queue.
                let completion = crate::live_save_app::LiveCompletion::AutomationTicks {
                    queued,
                    superseded,
                    notice: None,
                };
                if let Err(error) = self.save_current_store_durably(completion, cx) {
                    failure = Some(error);
                }
            }
            if let Some(error) = failure {
                // Nothing may be dispatched and no in-memory cursor may survive
                // a failed synchronous write.
                if let Some(rollback) = rollback {
                    self.store = rollback;
                }
                self.error = format!("Automation schedule was not saved: {error}");
                self.automation_backoff_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                self.automation_timer_armed = false;
                self.arm_automation_timer(cx);
                cx.notify();
                return;
            }
            self.automation_backoff_until = None;
        }
        self.enforce_automation_timeouts(now, cx);
        self.enforce_regeneration_deadlines(now, cx);
        if self.persist_if_changed(true) {
            cx.notify();
        }
        self.automation_timer_armed = false;
        self.arm_automation_timer(cx);
    }

    fn active_automation_occurrence_for_goal(&self, goal: u64) -> Option<u64> {
        self.store
            .unique_active_occurrence_for_goal(goal)
            .map(|occurrence| occurrence.id)
    }

    /// All normal start entry points route automation-owned steps back to their
    /// occurrence. Returns true when the caller must not continue the normal path.
    pub(crate) fn route_automation_task(
        &mut self,
        task_id: u64,
        cx: &mut gpui_kit::Context<Self>,
    ) -> bool {
        let Some(task) = self.store.task(task_id) else {
            return false;
        };
        if task.automation_id.is_none() {
            return false;
        }
        let Some(goal) = self.store.owning_research_goal(task_id) else {
            return true;
        };
        let Some(occurrence) = self.active_automation_occurrence_for_goal(goal) else {
            let error = "This step belongs to an automation period that is not active. Use Run manually on the automation or open its history to retry the period.";
            self.error = error.into();
            self.task_start_feedback = Some((task_id, error.into()));
            cx.notify();
            return true;
        };
        let selected = task_id;
        let next = match self.store.occurrence(occurrence) {
            Some(value) => self.store.next_occurrence_step(value),
            None => Err("This automation period is no longer available.".into()),
        };
        let admitted = matches!(&next, Ok(Some(id)) if *id == selected);
        if !admitted {
            let detail = self
                .store
                .execution_eligibility(selected)
                .reason(&self.store, selected);
            let error = match next {
                Ok(Some(next)) => format!(
                    "This step is not next in its automation period. {detail} The next eligible step is {}.",
                    self.store
                        .task(next)
                        .map(|task| task.title.clone())
                        .unwrap_or_else(|| format!("step {next}"))
                ),
                Ok(None) => format!("This step is not runnable yet. {detail}"),
                Err(error) => format!("{error} {detail}"),
            };
            self.error = error.clone();
            self.task_start_feedback = Some((selected, error));
            cx.notify();
            return true;
        }
        self.enqueue_automation_occurrence(occurrence, cx);
        true
    }

    pub(crate) fn route_automation_goal(
        &mut self,
        goal: u64,
        cx: &mut gpui_kit::Context<Self>,
    ) -> bool {
        if self
            .store
            .task(goal)
            .is_none_or(|task| task.automation_id.is_none())
        {
            return false;
        }
        let Some(occurrence) = self.active_automation_occurrence_for_goal(goal) else {
            let error = "This automation period is not active. Use Run manually on the automation or open its history to retry the period.";
            self.error = error.into();
            self.task_start_feedback = Some((goal, error.into()));
            cx.notify();
            return true;
        };
        self.enqueue_automation_occurrence(occurrence, cx);
        true
    }

    pub(crate) fn occurrence_recovery_blocker(
        &self,
        occurrence: &crate::automation::AutomationOccurrence,
    ) -> Option<String> {
        occurrence_recovery_blocker_for(&self.store, occurrence, &self.recovery.checks, true)
    }

    /// Load a queued occurrence into the app queue. The scheduler admits it only
    /// through the automation concurrency pool; the occurrence stays Queued until
    /// the queue actually starts the process.
    pub(crate) fn enqueue_automation_occurrence(
        &mut self,
        occurrence_id: u64,
        cx: &mut gpui_kit::Context<Self>,
    ) -> crate::automation_runtime::AutomationEnqueueOutcome {
        if self.stop_journal_error.is_some() {
            return AutomationEnqueueOutcome::Failed(
                "Resolve the stop journal before resuming this period.".into(),
            );
        }
        // Per-occurrence admission guard. This is independent of transient
        // storage_error/pending state, so a later successful save cannot replay
        // a period whose stop intent is still unresolved.
        if self
            .stop_intents
            .iter()
            .any(|intent| intent.occurrence == occurrence_id)
        {
            return AutomationEnqueueOutcome::Skipped(
                "A stop request is still recorded for this period.".into(),
            );
        }
        if self.storage.is_none() || !self.storage_error.is_empty() {
            return AutomationEnqueueOutcome::Failed(if self.storage_error.is_empty() {
                "Local storage is unavailable.".into()
            } else {
                self.storage_error.clone()
            });
        }
        let now = Self::automation_now();
        let Some(occurrence) = self.store.occurrence(occurrence_id).cloned() else {
            return AutomationEnqueueOutcome::Failed(
                "This automation period is no longer available.".into(),
            );
        };
        if occurrence.status == OccurrenceStatus::Verifying {
            self.error =
                "This automation period is checking a previous session; confirm recovery before dispatching."
                    .into();
            return AutomationEnqueueOutcome::Skipped(self.error.clone());
        }
        if !matches!(
            occurrence.status,
            OccurrenceStatus::Queued | OccurrenceStatus::Running | OccurrenceStatus::WaitingRetry
        ) {
            return AutomationEnqueueOutcome::Skipped(
                "This period is not queued, running or waiting to retry.".into(),
            );
        }
        if let Some(reason) =
            occurrence_recovery_blocker_for(&self.store, &occurrence, &self.recovery.checks, false)
        {
            if let Some(value) = self.store.occurrence_mut(occurrence_id) {
                let _ = value.transition(
                    OccurrenceStatus::Verifying,
                    Some(OccurrenceReason::new(
                        SkipCode::VerificationRequired,
                        reason.clone(),
                    )),
                );
            }
            self.store
                .mark_automation_attention(occurrence.automation_id, reason.clone());
            self.error = reason.clone();
            self.persist_if_changed(true);
            cx.notify();
            return AutomationEnqueueOutcome::Skipped(reason.clone());
        }
        // A durable Queued run that is not in the in-memory queue is a lost
        // queue effect, not an active process. Distinguish it from a running or
        // already-queued attempt.
        let lost_effect = self
            .store
            .runs()
            .iter()
            .find(|run| {
                run.automation_occurrence_id == Some(occurrence_id)
                    && occurrence.run_ids.contains(&run.id)
                    && run.status == "Queued"
                    && run.started_at.is_empty()
            })
            .map(|run| run.id)
            .filter(|run_id| !self.queued_runs.iter().any(|(id, _)| id == run_id));
        if self.store.runs().iter().any(|run| {
            run.automation_occurrence_id == Some(occurrence_id)
                && (matches!(run.status.as_str(), "Running" | "Cancelling" | "Recovering")
                    || (run.status == "Queued" && Some(run.id) != lost_effect))
        }) {
            return AutomationEnqueueOutcome::AlreadyActive;
        }
        // Expiry/deadline win over exact-intent recovery. A committed run
        // recovered after its allowed delay must not execute expired work.
        if occurrence.first_start_expired(now) {
            self.expire_occurrence(occurrence_id, now, cx);
            return AutomationEnqueueOutcome::Skipped(
                "This period passed its start delay and was not queued.".into(),
            );
        }
        if let Some(deadline) = occurrence.deadline_at
            && now >= deadline
        {
            self.timeout_occurrence(occurrence_id, now, cx);
            return AutomationEnqueueOutcome::Skipped(
                "This period passed its deadline and was not queued.".into(),
            );
        }
        // Exact-intent recovery: a run committed before its queue effect but
        // never started is requeued by id, not replaced with a new run.
        if lost_effect.is_some()
            || self.store.runs().iter().any(|run| {
                run.automation_occurrence_id == Some(occurrence_id)
                    && occurrence.run_ids.contains(&run.id)
                    && run.started_at.is_empty()
                    && run.status == "Interrupted"
            })
        {
            let run_id = lost_effect.or_else(|| {
                self.store
                    .runs()
                    .iter()
                    .find(|run| {
                        run.automation_occurrence_id == Some(occurrence_id)
                            && occurrence.run_ids.contains(&run.id)
                            && run.started_at.is_empty()
                            && run.status == "Interrupted"
                    })
                    .map(|run| run.id)
            });
            if let Some(run_id) = run_id {
                let command = crate::domain_command::Command::RequeueRun {
                    run_id,
                    occurrence: occurrence_id,
                    now,
                };
                match self.execute_command(command, cx) {
                    Ok(crate::command_app::CommandRun::Durable(_)) => {
                        return AutomationEnqueueOutcome::Requeued;
                    }
                    Ok(crate::command_app::CommandRun::Saving { .. }) => {
                        return AutomationEnqueueOutcome::Pending;
                    }
                    Err(error) => {
                        self.error = format!("Automation run could not be requeued: {error}");
                        self.automation_backoff_until =
                            Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                        return AutomationEnqueueOutcome::Failed(self.error.clone());
                    }
                }
            }
        }
        if self.automation_fake_mode {
            self.run_fake_automation(occurrence, now, cx);
            return AutomationEnqueueOutcome::Queued;
        }
        let run = match self.store.prepare_occurrence_run(&occurrence, now) {
            Ok(run) => run,
            Err(error) => {
                let terminal =
                    error.contains("no research goal") || error.contains("No runnable step");
                if terminal {
                    let _ = self
                        .store
                        .fail_occurrence(occurrence_id, error.clone(), now);
                } else {
                    if let Some(value) = self.store.occurrence_mut(occurrence_id) {
                        let _ = value.transition(
                            OccurrenceStatus::Verifying,
                            Some(OccurrenceReason::new(
                                SkipCode::DefinitionChanged,
                                error.clone(),
                            )),
                        );
                    }
                    self.store
                        .mark_automation_attention(occurrence.automation_id, error.clone());
                }
                self.error = format!("Automation did not start: {error}");
                self.persist_if_changed(true);
                cx.notify();
                return AutomationEnqueueOutcome::Failed(self.error.clone());
            }
        };
        let Some(prepared) = self.prepare_run_dispatch(run, vec![], cx) else {
            return AutomationEnqueueOutcome::Failed(self.error.clone());
        };
        match self.commit_prepared_dispatch(
            prepared,
            crate::app::LaunchIntent::Occurrence(occurrence_id),
            cx,
        ) {
            Some(_) => {
                self.automation_backoff_until = None;
                cx.notify();
                AutomationEnqueueOutcome::Queued
            }
            None => {
                // The durable run+link commit failed or conflicted. No queue
                // effect ran; the typed intent is retained for reprepare.
                self.automation_backoff_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                cx.notify();
                AutomationEnqueueOutcome::Failed(self.error.clone())
            }
        }
    }

    fn run_fake_automation(
        &mut self,
        occurrence: AutomationOccurrence,
        now: i64,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let runner = self
            .automation_fake
            .get_or_insert_with(FakeAutomationRunner::default);
        let _ = runner.start(&occurrence);
        if let Some(value) = self.store.occurrence_mut(occurrence.id) {
            let _ = value.mark_running(now);
        }
        self.persist_if_changed(true);
        if !self.storage_error.is_empty() {
            self.error = "Fake automation state was not saved.".into();
            return;
        }
        if self.automation_fake_hold {
            cx.notify();
            return;
        }
        let result =
            self.automation_fake
                .as_mut()
                .unwrap()
                .complete(&mut self.store, occurrence.id, now);
        if let Err(error) = result {
            self.error = format!("Fake automation failed: {error}");
        }
        self.persist_if_changed(true);
        cx.notify();
    }

    fn expire_occurrence(
        &mut self,
        occurrence_id: u64,
        now: i64,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(occurrence) = self.store.occurrence(occurrence_id).cloned() else {
            return;
        };
        if occurrence.status == OccurrenceStatus::Queued {
            if let Err(error) = self.live_can_accept_auxiliary() {
                self.error = error;
                cx.notify();
                return;
            }
            let rollback = (!self.live_persistence_active()).then(|| self.store.clone());
            if let Some(value) = self.store.occurrence_mut(occurrence_id) {
                let _ = value.transition(
                    OccurrenceStatus::Skipped,
                    Some(OccurrenceReason::new(
                        SkipCode::Expired,
                        "The request was still queued after its allowed delay.",
                    )),
                );
            }
            match self.save_current_store_durably(crate::live_save_app::LiveCompletion::None, cx) {
                Ok(_) => {}
                Err(error) => {
                    if let Some(rollback) = rollback {
                        self.store = rollback;
                    }
                    self.error = format!("Expired automation state was not saved: {error}");
                }
            }
        }
        let _ = now;
        cx.notify();
    }

    fn timeout_occurrence(
        &mut self,
        occurrence_id: u64,
        now: i64,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(occurrence) = self.store.occurrence(occurrence_id).cloned() else {
            return;
        };
        if occurrence.status.is_terminal() {
            self.automation_started.remove(&occurrence_id);
            return;
        }
        if let Err(error) = self.live_can_accept_auxiliary() {
            self.error = error;
            cx.notify();
            return;
        }
        for run in &occurrence.run_ids {
            if self
                .store
                .runs()
                .iter()
                .any(|r| r.id == *run && matches!(r.status.as_str(), "Queued" | "Running"))
            {
                self.cancel_run_id(*run, cx);
            }
        }
        let run_ids: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|r| r.automation_occurrence_id == Some(occurrence_id) && r.status == "Queued")
            .map(|r| r.id)
            .collect();
        for run_id in run_ids {
            let Some(run) = self.store.run_mut(run_id) else {
                continue;
            };
            run.status = "Cancelled".into();
            run.ended_at = Some(crate::opencode::timestamp());
            run.logs.push(
                "[automation] Cancelled because the occurrence time limit was reached.".into(),
            );
        }
        let rollback = (!self.live_persistence_active()).then(|| self.store.clone());
        let mut notice = None;
        if !self
            .store
            .occurrence(occurrence_id)
            .is_some_and(|o| o.status.is_terminal())
        {
            let _ = self.store.occurrence_mut(occurrence_id).map(|value| {
                value.transition(
                    OccurrenceStatus::Failed,
                    Some(OccurrenceReason::new(
                        SkipCode::TimedOut,
                        "The automation's total time limit was reached.",
                    )),
                )
            });
            notice = self
                .store
                .note_automation_failure(occurrence.automation_id, now);
            self.error = "Automation stopped at its time limit.".into();
        }
        let completion = match notice {
            Some(notice) => crate::live_save_app::LiveCompletion::Status(notice),
            None => crate::live_save_app::LiveCompletion::None,
        };
        match self.save_current_store_durably(completion, cx) {
            Ok(_) => {}
            Err(error) => {
                if let Some(rollback) = rollback {
                    self.store = rollback;
                }
                self.error = format!("Automation timeout state was not saved: {error}");
            }
        }
        cx.notify();
    }

    fn enforce_automation_timeouts(&mut self, now: i64, cx: &mut gpui_kit::Context<Self>) {
        let timed_out: Vec<u64> = self
            .store
            .all_occurrences()
            .iter()
            .filter(|o| o.status.is_active())
            .filter(|o| {
                o.deadline_at.is_some_and(|deadline| now >= deadline)
                    || self.automation_started.get(&o.id).is_some_and(|start| {
                        start.elapsed().as_secs() as i64
                            >= o.snapshot.policy.effective_timeout_seconds()
                    })
            })
            .map(|o| o.id)
            .collect();
        for id in timed_out {
            self.timeout_occurrence(id, now, cx);
        }
    }

    /// Runs from the normal UI pump so a hung report regeneration is stopped even
    /// when the automation clock is waiting for a distant next trigger.
    pub(crate) fn enforce_active_run_deadlines(
        &mut self,
        now: i64,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let mut ids: Vec<u64> = self.active_runs.iter().map(|run| run.id).collect();
        ids.extend(self.queued_runs.iter().map(|(id, _)| *id));
        ids.extend(self.recovery.checks.keys().copied().filter(|id| {
            self.store
                .runs()
                .iter()
                .find(|run| run.id == *id)
                .is_some_and(|run| run.status == "Recovering")
        }));
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            let run = self.store.runs().iter().find(|run| run.id == id).cloned();
            let Some(run) = run else { continue };
            if !run.deadline_at.is_some_and(|deadline| now >= deadline) {
                continue;
            }
            let regeneration = expired_regeneration(&self.store, &run, now);
            let stopped_log = if regeneration {
                "[automation] Recovered report regeneration exceeded its own time limit; the previous successful report is preserved."
            } else {
                "[run] Execution time limit reached; stopping this attempt."
            };
            if run.status == "Recovering" || run.status == "Interrupted" {
                if let Some(value) = self.store.run_mut(id) {
                    value.status = "Cancelled".into();
                    value.ended_at = Some(crate::opencode::timestamp());
                    if !value.logs.iter().any(|line| line.contains("time limit")) {
                        value.logs.push(stopped_log.into());
                    }
                }
                self.recovery.checks.remove(&id);
                self.persist_if_changed(true);
            } else {
                if let Some(value) = self.store.run_mut(id)
                    && !value.logs.iter().any(|line| line.contains("time limit"))
                {
                    value.logs.push(stopped_log.into());
                }
                self.cancel_run_id(id, cx);
            }
        }
    }

    fn enforce_regeneration_deadlines(&mut self, now: i64, cx: &mut gpui_kit::Context<Self>) {
        let expired: Vec<u64> = self
            .store
            .runs()
            .iter()
            .filter(|run| {
                matches!(run.status.as_str(), "Queued" | "Running" | "Recovering")
                    && expired_regeneration(&self.store, run, now)
            })
            .map(|run| run.id)
            .collect();
        for id in expired {
            if let Some(run) = self.store.run_mut(id) {
                if !run.logs.iter().any(|line| line.contains("time limit")) {
                    run.logs.push(
                        "[automation] Report regeneration exceeded its own time limit; the previous successful report is preserved."
                            .into(),
                    );
                }
            }
            if self
                .store
                .runs()
                .iter()
                .find(|run| run.id == id)
                .is_some_and(|run| run.status == "Recovering")
            {
                if let Some(value) = self.store.run_mut(id) {
                    value.status = "Cancelled".into();
                    value.ended_at = Some(crate::opencode::timestamp());
                }
                self.recovery.checks.remove(&id);
                self.persist_if_changed(true);
            } else {
                self.cancel_run_id(id, cx);
            }
        }
    }

    /// Called after a run belonging to an occurrence is finalized.
    pub(crate) fn automation_after_run(
        &mut self,
        occurrence_id: u64,
        run_id: u64,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let now = Self::automation_now();
        let Some(occurrence) = self.store.occurrence(occurrence_id).cloned() else {
            return;
        };
        let Some(run) = self.store.runs().iter().find(|r| r.id == run_id).cloned() else {
            return;
        };
        if self.live_can_accept_auxiliary().is_err() {
            // One-shot run completion: retain the stable identity and replay it
            // from the pump after acknowledgements free continuation capacity.
            self.defer_after_run(occurrence_id, run_id);
            self.start_pump(cx);
            cx.notify();
            return;
        }
        let rollback = (!self.live_persistence_active()).then(|| self.store.clone());
        let mut next_enqueue = None;
        let mut notice = None;
        if occurrence.status.is_terminal() {
            // A report regeneration is a new attempt for the same finished period.
            if occurrence.status == OccurrenceStatus::Succeeded
                && run.status == "Succeeded"
                && run.research_kind == Some(crate::research::ResearchKind::Advise)
                && !run.output.trim().is_empty()
                && !expired_regeneration(&self.store, &run, now)
                && occurrence.final_run_id != Some(run_id)
                && let Some(value) = self.store.occurrence_mut(occurrence_id)
            {
                value.final_run_id = Some(run_id);
                value.unread = true;
            }
            let completion = match notice.clone() {
                Some(notice) => crate::live_save_app::LiveCompletion::Status(notice),
                None => crate::live_save_app::LiveCompletion::None,
            };
            if let Err(error) = self.save_current_store_durably(completion, cx) {
                if let Some(rollback) = rollback {
                    self.store = rollback;
                }
                self.error = format!("Automation result was not saved: {error}");
                self.automation_backoff_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
                cx.notify();
                return;
            }
            self.automation_started.remove(&occurrence_id);
            cx.notify();
            return;
        }
        let definition = occurrence.automation_id;
        // Timeout wins even if a late success arrives.
        if occurrence
            .deadline_at
            .is_some_and(|deadline| now >= deadline)
        {
            self.timeout_occurrence(occurrence_id, now, cx);
            return;
        }
        match run.status.as_str() {
            "Succeeded" => {
                let goals_done = self.store.occurrence_goals_complete(&occurrence);
                if goals_done
                    && self
                        .store
                        .complete_occurrence(occurrence_id, run_id, now)
                        .unwrap_or(false)
                {
                    if let Some(topic) = occurrence.research_topic_id {
                        self.enqueue_topic_notification(topic, Some(occurrence_id));
                    } else if self.store.automation_notification_enabled(definition) {
                        let report = self
                            .store
                            .occurrence(occurrence_id)
                            .and_then(|completed| completed.final_run_id)
                            .and_then(|final_run| {
                                self.store
                                    .runs()
                                    .iter()
                                    .find(|report| report.id == final_run)
                                    .cloned()
                            });
                        if let Some(report) = report {
                            let title = self
                                .store
                                .automation(definition)
                                .map(|definition| {
                                    format!("Automation complete: {}", definition.name)
                                })
                                .unwrap_or_else(|| "Automation complete".into());
                            let summary = crate::notification::publication_summary(&report.output);
                            let fingerprint = crate::notification::direct_fingerprint(
                                occurrence_id,
                                report.id,
                                &summary,
                            );
                            self.store.enqueue_direct_notification_job(
                                occurrence_id,
                                report.id,
                                title,
                                summary,
                                fingerprint,
                                now,
                            );
                        }
                    }
                    let resumed = self.store.resume_after_verified_recovery(definition, now);
                    notice = Some(if resumed {
                        "Automation recovered · future triggers resumed".into()
                    } else {
                        "Automation run completed · result is unread".into()
                    });
                } else if goals_done {
                    let _ = self.store.fail_occurrence(
                        occurrence_id,
                        "The final report did not pass validation.",
                        now,
                    );
                    self.store.mark_automation_attention(
                        definition,
                        "The final report did not pass validation. Review the run.",
                    );
                } else {
                    // Continue after the outcome itself is durable.
                    next_enqueue = Some(occurrence_id);
                }
            }
            "Failed" | "Blocked" | "Interrupted" | "Cancelled" | "Stale" => {
                let scheduled_retry = self.store.runs().iter().any(|other| {
                    other.id != run_id
                        && other.automation_occurrence_id == Some(occurrence_id)
                        && other.status == "Queued"
                });
                if scheduled_retry {
                    let _ = self.store.wait_for_retry(
                        occurrence_id,
                        "Waiting for the approved step retry; the period, inputs and time window are unchanged.",
                    );
                } else if run.status == "Failed" {
                    notice = self
                        .store
                        .fail_occurrence(
                            occurrence_id,
                            crate::goal_steps::run_failure_detail(&run),
                            now,
                        )
                        .unwrap_or(None);
                } else if matches!(run.status.as_str(), "Blocked" | "Stale") {
                    if let Some(value) = self.store.occurrence_mut(occurrence_id) {
                        let _ = value.transition(
                            OccurrenceStatus::Verifying,
                            Some(OccurrenceReason::new(
                                SkipCode::DefinitionChanged,
                                "This run needs attention. Review its message before continuing.",
                            )),
                        );
                    }
                    self.store.mark_automation_attention(
                        definition,
                        crate::goal_steps::run_failure_detail(&run),
                    );
                } else if let Some(value) = self.store.occurrence_mut(occurrence_id) {
                    let _ = value.transition(
                        OccurrenceStatus::Cancelled,
                        Some(OccurrenceReason::new(
                            SkipCode::Paused,
                            "The run was cancelled.",
                        )),
                    );
                }
            }
            _ => {}
        }
        let completion = if let Some(id) = next_enqueue {
            crate::live_save_app::LiveCompletion::AutomationTicks {
                queued: vec![id],
                superseded: Vec::new(),
                notice,
            }
        } else {
            match notice {
                Some(notice) => crate::live_save_app::LiveCompletion::Status(notice),
                None => crate::live_save_app::LiveCompletion::None,
            }
        };
        if let Err(error) = self.save_current_store_durably(completion, cx) {
            if let Some(rollback) = rollback {
                self.store = rollback;
            }
            self.error = format!("Automation result was not saved: {error}");
            self.automation_backoff_until =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
            cx.notify();
            return;
        }
        if self
            .store
            .occurrence(occurrence_id)
            .is_some_and(|occurrence| occurrence.status.is_terminal())
        {
            self.automation_started.remove(&occurrence_id);
        }
        cx.notify();
    }

    /// Startup reconciliation. Unknown session state never triggers a replay.
    pub(crate) fn recover_automations(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.stop_journal_error.is_some() {
            return;
        }
        let now = Self::automation_now();
        if self.live_can_accept_auxiliary().is_err() {
            self.live_deferred_recovery = true;
            self.start_pump(cx);
            cx.notify();
            return;
        }
        let rollback = (!self.live_persistence_active()).then(|| self.store.clone());
        let active: Vec<u64> = self
            .store
            .all_occurrences()
            .iter()
            .filter(|o| o.status.is_active())
            .map(|o| o.id)
            .collect();
        let mut retry = vec![];
        let mut attention = false;
        for id in active {
            let occurrence = self.store.occurrence(id).cloned().unwrap();
            let runs: Vec<_> = self
                .store
                .runs()
                .iter()
                .filter(|r| r.automation_occurrence_id == Some(id))
                .collect();
            let latest = runs.iter().max_by_key(|r| r.id);
            let state = match latest {
                None if occurrence.status == OccurrenceStatus::Queued => {
                    // The commit happened before dispatch: safe to queue the saved intent.
                    retry.push(id);
                    continue;
                }
                None => SessionState::Unknown,
                Some(run) if run.status == "Succeeded" => SessionState::Completed,
                Some(run)
                    if run.status == "Interrupted"
                        && (run.started_at.is_empty()
                            || run.logs.iter().any(|line| {
                                line.contains("Application closed before a final result")
                            })) =>
                {
                    SessionState::Stopped
                }
                Some(_) => SessionState::Unknown,
            };
            match reconcile_occurrence(&mut self.store, id, state, now) {
                Ok(commit) => {
                    retry.extend(commit.retry);
                    attention |= !commit.attention.is_empty();
                }
                Err(error) => {
                    self.error = format!("Automation recovery needs attention: {error}");
                    attention = true;
                }
            }
        }
        let notice = self
            .store
            .automations()
            .iter()
            .filter(|definition| definition.status == DefinitionStatus::Enabled)
            .find_map(|definition| self.store.automation_blocker(definition))
            .map(|reason| format!("An automation needs attention: {reason}"));
        let completion = crate::live_save_app::LiveCompletion::AutomationTicks {
            queued: retry,
            superseded: Vec::new(),
            notice,
        };
        if let Err(error) = self.save_current_store_durably(completion, cx) {
            if let Some(rollback) = rollback {
                self.store = rollback;
            }
            self.error = format!("Automation recovery was not saved: {error}");
            self.automation_backoff_until =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
            cx.notify();
            return;
        }
        if attention {
            self.publishing_scan_requested = true;
        }
        self.arm_automation_timer(cx);
        cx.notify();
    }
}

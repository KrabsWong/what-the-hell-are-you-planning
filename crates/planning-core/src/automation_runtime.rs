//! Due scanning, atomic occurrence accounting and recovery coordination.
//!
//! Storage transactions live in the app layer: callers clone the store, apply a
//! `TickPlan`, save it through the single Storage writer, and only then enqueue work.
use crate::{
    automation::{
        AutomationDefinition, AutomationOccurrence, AutomationOccurrenceSnapshot, DefinitionStatus,
        OccurrenceReason, OccurrenceStatus, SkipCode, TriggerSource, manual_trigger_key,
        scheduled_trigger_key,
    },
    automation_schedule::{CatchUp, DueDecision, decide},
    domain::Store,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedRange {
    pub count: u64,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

/// Result of moving a queued automation period into the run queue. UI callers
/// use this to distinguish a real enqueue from a guard that intentionally did
/// nothing; internal callers may ignore it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutomationEnqueueOutcome {
    Queued,
    Requeued,
    Pending,
    AlreadyActive,
    Skipped(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TickAction {
    /// Create and queue the newest due occurrence.
    Run {
        decision: DueDecision,
        supersede: Option<u64>,
    },
    /// Record one skipped occurrence and advance the cursor.
    Skip {
        trigger: i64,
        next_cursor: i64,
        skipped: SkippedRange,
        code: SkipCode,
        detail: String,
    },
    /// Stop automatic dispatch until the user resolves a problem.
    Attention { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickPlan {
    pub automation_id: u64,
    pub definition_version: u32,
    pub action: TickAction,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TickCommit {
    pub queued: Vec<u64>,
    pub skipped: Vec<u64>,
    pub superseded: Vec<u64>,
    pub attention: Vec<(u64, String)>,
}

impl Store {
    /// Read-only due scan. No queue, process or storage side effects.
    pub fn plan_automation_ticks(&self, now: i64) -> Vec<TickPlan> {
        let mut plans = vec![];
        for definition in self.automations() {
            if !definition.status.is_active() {
                continue;
            }
            if let Some(reason) = self.automation_blocker(definition) {
                plans.push(TickPlan {
                    automation_id: definition.id,
                    definition_version: definition.version,
                    action: TickAction::Attention { reason },
                });
                continue;
            }
            let Some(cursor) = definition.cursor else {
                continue;
            };
            if cursor > now {
                continue;
            }
            let anchor = definition.anchor.unwrap_or(cursor);
            let decision = match decide(
                &definition.schedule,
                anchor,
                cursor,
                now,
                definition.policy.allowed_delay_seconds,
                definition.policy.catch_up,
            ) {
                Ok(Some(decision)) => decision,
                Ok(None) => continue,
                Err(reason) => {
                    plans.push(TickPlan {
                        automation_id: definition.id,
                        definition_version: definition.version,
                        action: TickAction::Attention { reason },
                    });
                    continue;
                }
            };
            let pending = self
                .all_occurrences()
                .iter()
                .find(|o| o.automation_id == definition.id && o.status == OccurrenceStatus::Queued);
            // An already queued manual request is never replaced by a schedule.
            if let Some(pending) = pending
                && pending.source == TriggerSource::Manual
                && decision.trigger != pending.scheduled_for.unwrap_or(i64::MIN)
            {
                plans.push(TickPlan {
                    automation_id: definition.id,
                    definition_version: definition.version,
                    action: TickAction::Skip {
                        trigger: decision.trigger,
                        next_cursor: decision.next_cursor,
                        skipped: SkippedRange {
                            count: 1 + decision.skipped_count,
                            from: Some(cursor),
                            to: Some(decision.trigger),
                        },
                        code: SkipCode::ManualPending,
                        detail:
                            "A queued manual run keeps its place; the scheduled occurrence was skipped."
                                .into(),
                    },
                });
                continue;
            }
            // Supersede only an older unstarted scheduled occurrence.
            let supersede = pending
                .filter(|o| o.source == TriggerSource::Scheduled)
                .filter(|o| {
                    o.scheduled_for
                        .is_some_and(|value| value < decision.trigger)
                })
                .map(|o| o.id);
            if decision.expired {
                plans.push(TickPlan {
                    automation_id: definition.id,
                    definition_version: definition.version,
                    action: TickAction::Skip {
                        trigger: decision.trigger,
                        next_cursor: decision.next_cursor,
                        skipped: SkippedRange {
                            count: 1 + decision.skipped_count,
                            from: Some(cursor),
                            to: Some(decision.trigger),
                        },
                        code: SkipCode::Expired,
                        detail: format!(
                            "The newest trigger was more than {} minutes old when it became runnable.",
                            definition.policy.allowed_delay_seconds / 60
                        ),
                    },
                });
                continue;
            }
            if definition.policy.catch_up == CatchUp::SkipAll && decision.skipped_count > 0 {
                plans.push(TickPlan {
                    automation_id: definition.id,
                    definition_version: definition.version,
                    action: TickAction::Skip {
                        trigger: decision.trigger,
                        next_cursor: decision.next_cursor,
                        skipped: SkippedRange {
                            count: decision.skipped_count,
                            from: decision.skipped_from,
                            to: decision.skipped_to,
                        },
                        code: SkipCode::CatchUpSkipped,
                        detail: "Catch-up is set to skip missed periods.".into(),
                    },
                });
                continue;
            }
            plans.push(TickPlan {
                automation_id: definition.id,
                definition_version: definition.version,
                action: TickAction::Run {
                    decision,
                    supersede,
                },
            });
        }
        plans
    }

    /// Blockers that must stop unattended dispatch rather than retrying forever.
    pub fn automation_blocker(&self, definition: &AutomationDefinition) -> Option<String> {
        if !self
            .projects()
            .iter()
            .any(|p| p.id == definition.project_id)
        {
            return Some(
                "The automation's project was removed or is unavailable. Choose another project."
                    .into(),
            );
        }
        if !definition.approval_current() {
            return Some(
                "This version is not approved, or its plan, schedule, models or materials changed. Review and enable it again."
                    .into(),
            );
        }
        if definition.consecutive_failures >= definition.policy.max_consecutive_failures {
            return Some(format!(
                "Paused after {} consecutive failed runs. Resolve the cause, then resume.",
                definition.consecutive_failures
            ));
        }
        None
    }

    /// Apply one due plan inside the caller's transaction. The definition version,
    /// cursor and occurrence are updated together.
    pub fn commit_automation_tick(
        &mut self,
        plan: &TickPlan,
        now: i64,
    ) -> Result<TickCommit, String> {
        let mut commit = TickCommit::default();
        let definition = self
            .automation(plan.automation_id)
            .ok_or("Automation not found.")?
            .clone();
        if definition.version != plan.definition_version {
            return Err("The automation changed while its schedule was being evaluated.".into());
        }
        if definition.status != DefinitionStatus::Enabled {
            return Err("The automation is no longer enabled.".into());
        }
        match &plan.action {
            TickAction::Attention { reason } => {
                self.mark_automation_attention(definition.id, reason.clone());
                commit.attention.push((definition.id, reason.clone()));
            }
            TickAction::Skip {
                trigger,
                next_cursor,
                skipped,
                code,
                detail,
            } => {
                let mut occurrence =
                    build_occurrence(&definition, TriggerSource::Scheduled, *trigger, now)?;
                occurrence.status = OccurrenceStatus::Skipped;
                occurrence.reason = Some(OccurrenceReason::new(*code, detail.clone()));
                occurrence.skipped_count = skipped.count;
                occurrence.skipped_from = skipped.from;
                occurrence.skipped_to = skipped.to;
                let id = self.record_occurrence_without_research(occurrence)?;
                self.automation_mut(definition.id).unwrap().cursor = Some(*next_cursor);
                self.automation_mut(definition.id).unwrap().updated_at = now;
                commit.skipped.push(id);
            }
            TickAction::Run {
                decision,
                supersede,
            } => {
                if let Some(id) = supersede {
                    if let Some(pending) = self.occurrence_mut(*id) {
                        if pending.status == OccurrenceStatus::Queued {
                            pending.transition(
                                OccurrenceStatus::Skipped,
                                Some(OccurrenceReason::new(
                                    SkipCode::SupersededByNewer,
                                    "A newer scheduled occurrence replaced this unstarted request.",
                                )),
                            )?;
                            commit.superseded.push(*id);
                        }
                    }
                }
                let mut occurrence =
                    build_occurrence(&definition, TriggerSource::Scheduled, decision.trigger, now)?;
                occurrence.skipped_count = decision.skipped_count;
                occurrence.skipped_from = decision.skipped_from;
                occurrence.skipped_to = decision.skipped_to;
                let occurrence = self.materialize_occurrence(occurrence)?;
                let definition = self.automation_mut(definition.id).unwrap();
                definition.cursor = Some(decision.next_cursor);
                definition.updated_at = now;
                commit.queued.push(occurrence.id);
            }
        }
        Ok(commit)
    }

    /// Manual runs use a separate request key and never move the schedule cursor.
    pub fn request_manual_occurrence(
        &mut self,
        automation: u64,
        request_id: &str,
        now: i64,
    ) -> Result<AutomationOccurrence, String> {
        let key = manual_trigger_key(automation, request_id)?;
        if let Some(existing) = self.automation_occurrence_by_key(&key) {
            return Ok(existing.clone());
        }
        let definition = self
            .automation(automation)
            .ok_or("Automation not found.")?
            .clone();
        if definition.status == DefinitionStatus::Archived {
            return Err("Restore the archived automation before running it.".into());
        }
        if !definition.approval_current() {
            return Err("Review and enable this automation version before running it.".into());
        }
        if let Some(reason) = self.automation_blocker(&definition) {
            return Err(reason);
        }
        if self
            .all_occurrences()
            .iter()
            .any(|o| o.automation_id == automation && o.status == OccurrenceStatus::Queued)
        {
            return Err(
                "This automation already has an unstarted request. Wait for it to start or stop it first."
                    .into(),
            );
        }
        let mut occurrence = build_occurrence(&definition, TriggerSource::Manual, now, now)?;
        occurrence.scheduled_for = None;
        occurrence.requested_at = Some(now);
        occurrence.reference_time = now;
        occurrence.trigger_key = key;
        occurrence.data_window = crate::automation_execution::window_for(
            &occurrence.snapshot.template,
            now,
            &occurrence.timezone,
        )?;
        self.materialize_occurrence(occurrence)
    }

    pub fn record_occurrence_without_research(
        &mut self,
        mut occurrence: AutomationOccurrence,
    ) -> Result<u64, String> {
        if occurrence.id == 0 {
            occurrence.id = self.next_occurrence_id()?;
        }
        if self
            .automation_occurrence_by_key(&occurrence.trigger_key)
            .is_some()
        {
            return Err("This trigger already has an occurrence.".into());
        }
        let id = occurrence.id;
        self.push_occurrence(occurrence);
        Ok(id)
    }

    /// Cancel every unstarted occurrence, e.g. on pause/edit/archive. Returns the
    /// occurrence ids so the app can remove their queue entries.
    pub fn cancel_unstarted_occurrences(
        &mut self,
        automation: u64,
        code: SkipCode,
        detail: &str,
    ) -> Vec<u64> {
        let mut cancelled = vec![];
        let ids: Vec<u64> = self
            .all_occurrences()
            .iter()
            .filter(|o| o.automation_id == automation && o.status == OccurrenceStatus::Queued)
            .map(|o| o.id)
            .collect();
        for id in ids {
            let Some(occurrence) = self.occurrence_mut(id) else {
                continue;
            };
            if occurrence
                .transition(
                    OccurrenceStatus::Skipped,
                    Some(OccurrenceReason::new(code, detail)),
                )
                .is_ok()
            {
                cancelled.push(occurrence.id);
            }
        }
        cancelled
    }

    /// Stop one occurrence and its retries. The app cancels the active process first.
    pub fn stop_occurrence(&mut self, id: u64, now: i64) -> Result<Vec<u64>, String> {
        let occurrence = self.occurrence(id).ok_or("Automation run not found.")?;
        let automation = occurrence.automation_id;
        let mut runs = vec![];
        if occurrence.status.is_active() {
            let occurrence = self.occurrence_mut(id).unwrap();
            if occurrence.status == OccurrenceStatus::Queued {
                occurrence.transition(
                    OccurrenceStatus::Cancelled,
                    Some(OccurrenceReason::new(
                        SkipCode::Paused,
                        "Stopped before execution started.",
                    )),
                )?;
            } else {
                occurrence.transition(
                    OccurrenceStatus::Cancelled,
                    Some(OccurrenceReason::new(
                        SkipCode::Paused,
                        "Stopped by the user.",
                    )),
                )?;
            }
            runs = occurrence.run_ids.clone();
        }
        if let Some(definition) = self.automation_mut(automation) {
            definition.updated_at = now;
        }
        Ok(runs)
    }

    /// Final success requires every goal, every step and the final report, never
    /// exit code alone.
    pub fn complete_occurrence(
        &mut self,
        id: u64,
        final_run_id: u64,
        now: i64,
    ) -> Result<bool, String> {
        let occurrence = self
            .occurrence(id)
            .ok_or("Automation run not found.")?
            .clone();
        let goals: Vec<u64> = if occurrence.research_goal_ids.is_empty() {
            occurrence.research_goal_id.into_iter().collect()
        } else {
            occurrence.research_goal_ids.clone()
        };
        let Some(first_goal) = goals.first().copied() else {
            return Err("The occurrence has no research goal.".into());
        };
        let _ = first_goal;
        if goals.iter().any(|goal| !self.goal_tasks_complete(*goal)) {
            return Ok(false);
        }
        let mut latest_report: Option<(u64, String, String)> = None;
        for goal in &goals {
            let report = self
                .research_children(*goal)
                .into_iter()
                .filter(|task| {
                    self.task(*task)
                        .and_then(|t| t.research.as_ref())
                        .is_some_and(|r| r.kind == crate::research::ResearchKind::Advise)
                })
                .filter_map(|task| self.research_result(task))
                .max_by_key(|run| run.id)
                .map(|run| (run.id, run.status.clone(), run.output.clone()));
            // Every approved goal must produce its own final report.
            let Some(report) = report else {
                return Ok(false);
            };
            if report.1 != "Succeeded" || report.2.trim().is_empty() {
                return Ok(false);
            }
            if latest_report
                .as_ref()
                .is_none_or(|current| report.0 > current.0)
            {
                latest_report = Some(report);
            }
        }
        let report_id = latest_report.ok_or("The period has no final report.")?.0;
        let automation = {
            let occurrence = self.occurrence_mut(id).unwrap();
            occurrence.final_run_id = Some(report_id.max(final_run_id));
            occurrence.unread = true;
            occurrence.transition(OccurrenceStatus::Succeeded, None)?;
            occurrence.automation_id
        };
        self.note_automation_success(automation);
        let definition = self.automation_mut(automation).unwrap();
        definition.updated_at = now;
        Ok(true)
    }

    pub fn fail_occurrence(
        &mut self,
        id: u64,
        reason: impl Into<String>,
        now: i64,
    ) -> Result<Option<String>, String> {
        let occurrence = self
            .occurrence(id)
            .ok_or("Automation run not found.")?
            .clone();
        let automation = occurrence.automation_id;
        if occurrence.status.is_terminal() {
            return Ok(None);
        }
        let reason = reason.into();
        self.occurrence_mut(id).unwrap().transition(
            OccurrenceStatus::Failed,
            Some(OccurrenceReason::new(
                SkipCode::ExecutionFailed,
                reason.clone(),
            )),
        )?;
        Ok(self.note_automation_failure(automation, now))
    }

    /// Why this period cannot be retried or continued. The check uses the
    /// occurrence's immutable approved snapshot and owner, never the current
    /// definition's approval, version or shape. The UI and the command share it.
    pub fn occurrence_retry_blocker(&self, occurrence: &AutomationOccurrence) -> Option<String> {
        let Some(definition) = self.automation(occurrence.automation_id) else {
            return Some("The automation for this period is no longer available.".into());
        };
        if definition.status == DefinitionStatus::Archived {
            return Some("Restore the archived automation before retrying this period.".into());
        }
        if !self
            .projects()
            .iter()
            .any(|project| project.id == definition.project_id)
        {
            return Some("The automation's project is unavailable.".into());
        }
        let snapshot = &occurrence.snapshot;
        if occurrence.definition_version == 0
            || snapshot.approval_version != occurrence.definition_version
            || snapshot.approval_signature.trim().is_empty()
        {
            return Some(
                "This period has no complete approved snapshot and cannot be retried.".into(),
            );
        }
        if let Err(error) = snapshot.template.validate(snapshot.approved_shape()) {
            return Some(format!(
                "This period's approved snapshot is not valid: {error}"
            ));
        }
        let goals: Vec<u64> = if occurrence.research_goal_ids.is_empty() {
            occurrence.research_goal_id.into_iter().collect()
        } else {
            occurrence.research_goal_ids.clone()
        };
        if goals.is_empty() {
            return Some("This period has no retained research steps to retry.".into());
        }
        for goal in goals {
            let Some(task) = self.task(goal) else {
                return Some("This period's research steps are no longer available.".into());
            };
            if task.automation_id != Some(definition.id) {
                return Some("This period no longer belongs to this automation.".into());
            }
            if task
                .research
                .as_ref()
                .is_none_or(|research| research.kind != crate::research::ResearchKind::Goal)
            {
                return Some("This period's research ownership is incomplete.".into());
            }
        }
        None
    }

    /// Retry a failed or cancelled period in place. This is the explicit
    /// `RetryOccurrence` command: it never resumes the schedule. A terminal
    /// period reopens against the approved snapshot stored on the occurrence, so
    /// a later definition edit cannot silently substitute a new template.
    pub fn retry_occurrence(&mut self, id: u64, now: i64) -> Result<(), String> {
        let occurrence = self
            .occurrence(id)
            .ok_or("Automation run not found.")?
            .clone();
        if !matches!(
            occurrence.status,
            OccurrenceStatus::Failed | OccurrenceStatus::Cancelled | OccurrenceStatus::Interrupted
        ) {
            return Err("Only a failed or cancelled period can be retried in place.".into());
        }
        if let Some(blocker) = self.occurrence_retry_blocker(&occurrence) {
            return Err(blocker);
        }
        let timeout = occurrence.snapshot.policy.effective_timeout_seconds();
        let occurrence = self.occurrence_mut(id).unwrap();
        // An explicit user retry is the only way a terminal period reopens.
        occurrence.status = OccurrenceStatus::Queued;
        occurrence.reason = None;
        // Keep the original reference time and identity. The retry gets its own
        // total execution window and is exempt from the original catch-up delay.
        occurrence.retry_requested_at = Some(now);
        occurrence.deadline_at = Some(now.saturating_add(timeout));
        Ok(())
    }

    pub fn wait_for_retry(&mut self, id: u64, detail: impl Into<String>) -> Result<(), String> {
        let occurrence = self.occurrence_mut(id).ok_or("Automation run not found.")?;
        occurrence.transition(
            OccurrenceStatus::WaitingRetry,
            Some(OccurrenceReason::new(SkipCode::RetryScheduled, detail)),
        )
    }

    pub fn mark_occurrence_read(&mut self, id: u64) {
        if let Some(occurrence) = self.occurrence_mut(id) {
            occurrence.unread = false;
        }
    }

    pub fn next_automation_due(&self) -> Option<i64> {
        self.automations()
            .iter()
            .filter(|a| a.status == DefinitionStatus::Enabled)
            .filter_map(|a| a.cursor)
            .min()
    }
}

fn build_occurrence(
    definition: &AutomationDefinition,
    source: TriggerSource,
    reference: i64,
    now: i64,
) -> Result<AutomationOccurrence, String> {
    let approval = definition
        .approval
        .clone()
        .ok_or("The automation has no approved snapshot.")?;
    if !definition.approval_current() {
        return Err("The automation approval is stale. Review and enable it again.".into());
    }
    let template = definition
        .template
        .clone()
        .ok_or("The automation has no approved plan.")?;
    let key = match source {
        TriggerSource::Scheduled => scheduled_trigger_key(definition.id, reference),
        TriggerSource::Manual => "manual:pending".into(),
    };
    let data_window = crate::automation_execution::window_for(
        &template,
        reference,
        &definition.schedule.timezone,
    )?;
    Ok(AutomationOccurrence {
        id: 0, // assigned by materialize/record helpers below
        automation_id: definition.id,
        definition_version: definition.version,
        source,
        trigger_key: key,
        scheduled_for: Some(reference),
        requested_at: None,
        actual_started_at: None,
        timezone: definition.schedule.timezone.clone(),
        reference_time: reference,
        data_window,
        snapshot: AutomationOccurrenceSnapshot {
            objective: definition.objective.clone(),
            expected_result: definition.expected_result.clone(),
            shape: Some(definition.shape),
            template,
            models: approval.models.clone(),
            agents: approval.agents.clone(),
            materials: approval.materials.clone(),
            policy: definition.policy.clone(),
            approval_version: approval.version,
            approval_signature: crate::automation::hash_json(
                &serde_json::to_value(&approval).unwrap_or_default(),
            ),
        },
        status: OccurrenceStatus::Queued,
        reason: None,
        research_goal_id: None,
        research_goal_ids: vec![],
        research_topic_id: None,
        run_ids: vec![],
        final_run_id: None,
        unread: false,
        skipped_count: 0,
        skipped_from: None,
        skipped_to: None,
        created_at: now,
        deadline_at: None,
        retry_requested_at: None,
    })
}

/// Recovery classification supplied by an explicit session check.
#[allow(dead_code)] // `Running` is exercised by recovery tests and the verified-running path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Running,
    Completed,
    Stopped,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RecoveryCommit {
    pub running: Vec<u64>,
    pub completed: Vec<u64>,
    pub retry: Vec<u64>,
    pub blocked: Vec<u64>,
    pub attention: Vec<(u64, String)>,
}

/// A session check that imported a validated result is confirmed evidence that
/// the period is still advancing. Clear the fail-closed Verifying state only for
/// that confirmed path; unknown sessions stay Verifying.
pub fn confirm_complete_recovery(store: &mut Store, id: u64) -> Result<(), String> {
    let Some(occurrence) = store.occurrence(id) else {
        return Err("Automation run not found.".into());
    };
    if occurrence.status == OccurrenceStatus::Verifying {
        store
            .occurrence_mut(id)
            .ok_or("Automation run not found.")?
            .transition(OccurrenceStatus::Running, None)?;
    }
    Ok(())
}

/// Reconcile active occurrences after a restart. No external process is started
/// here; the app imports results and enqueues only confirmed safe retries.
pub fn reconcile_occurrence(
    store: &mut Store,
    id: u64,
    state: SessionState,
    now: i64,
) -> Result<RecoveryCommit, String> {
    let mut commit = RecoveryCommit::default();
    let occurrence = store
        .occurrence(id)
        .ok_or("Automation run not found.")?
        .clone();
    if !occurrence.status.is_active() {
        return Ok(commit);
    }
    let automation = occurrence.automation_id;
    let approval_current = store
        .automation(automation)
        .is_some_and(|definition| definition.approval_current());
    match state {
        SessionState::Running => {
            store.occurrence_mut(id).unwrap().status = OccurrenceStatus::Running;
            commit.running.push(id);
        }
        SessionState::Completed => {
            if occurrence.status == OccurrenceStatus::Queued {
                commit.retry.push(id);
                return Ok(commit);
            }
            // An intermediate step may be complete while later steps remain.
            if !store.complete_occurrence(id, 0, now)? {
                store.occurrence_mut(id).unwrap().transition(
                    OccurrenceStatus::Queued,
                    Some(OccurrenceReason::new(
                        SkipCode::DefinitionChanged,
                        "A completed step will continue with the next step of the same period.",
                    )),
                )?;
                commit.retry.push(id);
            } else {
                commit.completed.push(id);
            }
        }
        SessionState::Stopped => {
            if approval_current {
                let automation = occurrence.automation_id;
                if occurrence.status == OccurrenceStatus::Queued {
                    commit.retry.push(id);
                    return Ok(commit);
                }
                store.occurrence_mut(id).unwrap().transition(
                    OccurrenceStatus::Queued,
                    Some(OccurrenceReason::new(
                        SkipCode::DefinitionChanged,
                        "The previous attempt stopped. It will resume with the same approved period and inputs.",
                    )),
                )?;
                store.automation_mut(automation).unwrap().updated_at = now;
                commit.retry.push(id);
            } else {
                store.occurrence_mut(id).unwrap().status = OccurrenceStatus::Verifying;
                store.mark_automation_attention(
                    automation,
                    "The automation's approval changed while an occurrence was interrupted. Review it before continuing.",
                );
                commit.blocked.push(id);
                commit
                    .attention
                    .push((automation, "Approval changed during recovery".into()));
            }
        }
        SessionState::Unknown => {
            // An explicit user retry is a durable choice to start a fresh attempt
            // without resuming the unconfirmed session. It must survive a restart.
            if occurrence.retry_pending() {
                if occurrence.status != OccurrenceStatus::Queued {
                    store.occurrence_mut(id).unwrap().transition(
                        OccurrenceStatus::Queued,
                        Some(OccurrenceReason::new(
                            SkipCode::VerificationRequired,
                            "The explicit retry will start a fresh attempt; the previous session is not resumed.",
                        )),
                    )?;
                }
                commit.retry.push(id);
                return Ok(commit);
            }
            if store
                .occurrence(id)
                .is_some_and(|occurrence| occurrence.status != OccurrenceStatus::Verifying)
            {
                store.occurrence_mut(id).unwrap().transition(
                    OccurrenceStatus::Verifying,
                    Some(OccurrenceReason::new(
                        SkipCode::DefinitionChanged,
                        "The previous session's state cannot be confirmed; no work was replayed.",
                    )),
                )?;
            }
            // A user pause already blocks future triggers. Do not overwrite it with
            // NeedsAttention, or a later verified recovery would lose the pause intent.
            if !store.automation(automation).is_some_and(|definition| {
                matches!(
                    definition.status,
                    DefinitionStatus::Paused | DefinitionStatus::Archived | DefinitionStatus::Draft
                )
            }) {
                store.mark_automation_attention(
                    automation,
                    "The previous session's state cannot be confirmed. Check the result before continuing; no work was replayed.",
                );
            }
            commit.blocked.push(id);
            commit
                .attention
                .push((automation, "Session state unknown".into()));
        }
    }
    Ok(commit)
}

/// Observable fake runner. Never starts a process; used by `--qa-automation`.
#[derive(Clone, Debug, Default)]
pub struct FakeAutomationRunner {
    pub starts: Vec<FakeStart>,
    pub cancels: Vec<u64>,
    /// occurrence id → successful or failed
    pub outcomes: std::collections::HashMap<u64, bool>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeStart {
    pub occurrence_id: u64,
    pub automation_id: u64,
    pub trigger_key: String,
    pub model: String,
    pub reference_time: i64,
    pub window_resolved: bool,
    pub snapshot_signature: String,
}
impl FakeAutomationRunner {
    pub fn start(&mut self, occurrence: &AutomationOccurrence) -> u64 {
        self.starts.push(FakeStart {
            occurrence_id: occurrence.id,
            automation_id: occurrence.automation_id,
            trigger_key: occurrence.trigger_key.clone(),
            model: occurrence.snapshot.models[1].clone(),
            reference_time: occurrence.reference_time,
            window_resolved: occurrence.data_window.is_resolved(),
            snapshot_signature: occurrence.snapshot.approval_signature.clone(),
        });
        occurrence.id
    }
    pub fn cancel(&mut self, occurrence: u64) {
        self.cancels.push(occurrence);
    }
    pub fn complete(&mut self, store: &mut Store, occurrence: u64, now: i64) -> Result<(), String> {
        let success = self.outcomes.get(&occurrence).copied().unwrap_or(true);
        if store
            .occurrence(occurrence)
            .is_some_and(|o| o.status == OccurrenceStatus::Queued)
        {
            store
                .occurrence_mut(occurrence)
                .unwrap()
                .mark_running(now)?;
        }
        if self.outcomes.remove(&occurrence).is_none() && success {
            // Default: synthesize complete research results so the state machine advances.
            if let Some(goal) = store
                .occurrence(occurrence)
                .and_then(|o| o.research_goal_id)
            {
                for task in store
                    .tasks()
                    .iter()
                    .filter(|t| {
                        t.research.as_ref().is_some_and(|r| {
                            r.goal_id == goal && r.kind != crate::research::ResearchKind::Goal
                        })
                    })
                    .map(|t| t.id)
                    .collect::<Vec<_>>()
                {
                    if store.research_result(task).is_none() {
                        let mut run = store.prepare_run(task)?;
                        run.automation_occurrence_id = Some(occurrence);
                        run.status = "Succeeded".into();
                        run.output = "Fake automation report".into();
                        run.sources = vec![crate::research::Source {
                            title: "Fake source".into(),
                            url: "https://example.com/fake-automation".into(),
                            published_at: "unknown".into(),
                        }];
                        store.push_run(run);
                    }
                    let _ = store.set_stage(task, crate::domain::Stage::Done);
                }
                store.sync_goal_progress(goal);
            }
        }
        if success {
            store.complete_occurrence(occurrence, 0, now)?;
        } else {
            store.fail_occurrence(occurrence, "Fake runner failure", now)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{AutomationApproval, AutomationPolicy, TimeWindowState};
    use crate::automation_execution::build_template;
    use crate::automation_schedule::{Schedule, ScheduleSpec};
    use crate::domain::{Stage, Store};
    use crate::research::ResearchKind;

    const DAY: i64 = 86_400;

    fn schedule(minutes: u32) -> Schedule {
        Schedule {
            spec: ScheduleSpec::Interval { minutes },
            timezone: "UTC".into(),
        }
    }

    #[test]
    fn unconfirmed_interrupted_session_blocks_period_retry() {
        let (mut store, automation) = store_with(true);
        let occurrence = store
            .request_manual_occurrence(automation, "unknown-session", 1_000)
            .unwrap();
        let mut run = store.prepare_occurrence_run(&occurrence, 1_000).unwrap();
        run.status = "Interrupted".into();
        run.started_at = "2026-11-12 10:00:00".into();
        let run_id = run.id;
        store.push_run(run);
        let mut value = store.occurrence(occurrence.id).unwrap().clone();
        value.status = OccurrenceStatus::Interrupted;
        value.run_ids.push(run_id);
        *store.occurrence_mut(occurrence.id).unwrap() = value.clone();

        let mut checks = std::collections::BTreeMap::from([(
            run_id,
            crate::recovery_state::SessionCheck::Unknown("session not found".into()),
        )]);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, true).is_none());
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_some());
        value.retry_requested_at = Some(2_000);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_some());
        value.status = OccurrenceStatus::Queued;
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_none());
        checks.insert(run_id, crate::recovery_state::SessionCheck::Running);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, true).is_some());
        checks.insert(run_id, crate::recovery_state::SessionCheck::Stopped);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_none());
        checks.insert(
            run_id,
            crate::recovery_state::SessionCheck::Unknown("later interruption".into()),
        );
        value.status = OccurrenceStatus::Running;
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_some());
    }

    fn store_with(automation: bool) -> (Store, u64) {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory = std::env::temp_dir().to_string_lossy().into();
        store.set_default_model("test/model".into());
        let id = 1;
        if automation {
            let template = build_template("Track yesterday's topic", "A note").unwrap();
            store.push_automation(AutomationDefinition {
                id,
                version: 1,
                project_id: 1,
                shape: crate::automation::AutomationShape::Research,
                name: "Five-minute check".into(),
                objective: "Track yesterday's topic".into(),
                expected_result: "A note".into(),
                schedule: schedule(5),
                status: DefinitionStatus::Draft,
                template: Some(template),
                plan_binding: None,
                approval: None,
                policy: AutomationPolicy::default(),
                cursor: None,
                anchor: None,
                consecutive_failures: 0,
                attention_reason: None,
                created_at: 0,
                updated_at: 0,
            });
            store.approve_and_enable(id, vec![], 0).unwrap();
            // Freeze the approval to interval minutes for predictable ids.
            store.automation_mut(id).unwrap().anchor = Some(0);
            store.automation_mut(id).unwrap().cursor = Some(300);
        }
        (store, id)
    }

    #[test]
    fn due_tick_queues_once_and_advances_cursor() {
        let (mut store, id) = store_with(true);
        let plans = store.plan_automation_ticks(300);
        assert_eq!(plans.len(), 1);
        let commit = store.commit_automation_tick(&plans[0], 300).unwrap();
        assert_eq!(commit.queued.len(), 1);
        assert_eq!(store.automation(id).unwrap().cursor, Some(600));
        let occurrence_id = commit.queued[0];
        {
            let occurrence = store.occurrence(occurrence_id).unwrap();
            assert_eq!(occurrence.status, OccurrenceStatus::Queued);
            assert_eq!(occurrence.reference_time, 300);
            assert!(occurrence.research_goal_id.is_some());
            assert!(occurrence.data_window.is_resolved());
        }
        // Repeating the tick does not start another occurrence.
        assert!(store.plan_automation_ticks(300).is_empty());
        // A second tick after the period creates a pending replacement candidate only
        // when a slot is free; here the first is still unstarted and is superseded.
        let plans = store.plan_automation_ticks(600);
        assert_eq!(plans.len(), 1);
        let commit = store.commit_automation_tick(&plans[0], 600).unwrap();
        assert_eq!(commit.superseded.len(), 1);
        assert_eq!(
            store.occurrence(occurrence_id).unwrap().status,
            OccurrenceStatus::Skipped
        );
        assert_eq!(
            store
                .occurrence(occurrence_id)
                .unwrap()
                .reason
                .as_ref()
                .unwrap()
                .code,
            SkipCode::SupersededByNewer
        );
        let live: Vec<_> = store
            .all_occurrences()
            .iter()
            .filter(|o| o.status == OccurrenceStatus::Queued)
            .collect();
        assert_eq!(live.len(), 1);
    }

    #[test]
    fn two_automations_due_at_the_same_instant_do_not_collide() {
        let (mut store, first) = store_with(true);
        let mut second = store.automation(first).unwrap().clone();
        second.id = 2;
        second.name = "Second five-minute check".into();
        store.push_automation(second);
        let plans = store.plan_automation_ticks(300);
        assert_eq!(plans.len(), 2);
        let mut queued = vec![];
        for plan in &plans {
            let commit = store.commit_automation_tick(plan, 300).unwrap();
            queued.extend(commit.queued);
        }
        assert_eq!(queued.len(), 2);
        let keys: std::collections::HashSet<_> = store
            .all_occurrences()
            .iter()
            .map(|occurrence| occurrence.trigger_key.clone())
            .collect();
        assert_eq!(keys.len(), 2);
        assert_eq!(store.all_occurrences().len(), 2);
    }

    #[test]
    fn missed_periods_are_summarized_and_expiry_skips_without_entities_per_minute() {
        let (mut store, id) = store_with(true);
        store
            .automation_mut(id)
            .unwrap()
            .policy
            .allowed_delay_seconds = 3600;
        // 10 missed minutes; only the latest is represented.
        let plans = store.plan_automation_ticks(600 + 300);
        assert_eq!(plans.len(), 1);
        let commit = store.commit_automation_tick(&plans[0], 600 + 300).unwrap();
        let occurrence = store.occurrence(commit.queued[0]).unwrap();
        assert_eq!(occurrence.skipped_count, 2);
        assert_eq!(occurrence.reference_time, 900);
        assert_eq!(store.all_occurrences().len(), 1);
        // A long gap is one skipped occurrence, not thousands.
        store.automation_mut(id).unwrap().cursor = Some(1200);
        store
            .automation_mut(id)
            .unwrap()
            .policy
            .allowed_delay_seconds = 60;
        let late = 1200 + 30 * DAY + 120;
        let plans = store.plan_automation_ticks(late);
        let commit = store.commit_automation_tick(&plans[0], late).unwrap();
        assert!(commit.queued.is_empty());
        let skipped = store.occurrence(commit.skipped[0]).unwrap();
        assert_eq!(skipped.status, OccurrenceStatus::Skipped);
        assert_eq!(skipped.reason.as_ref().unwrap().code, SkipCode::Expired);
        assert!(skipped.skipped_count > 8_000);
        assert_eq!(store.all_occurrences().len(), 2);
    }

    #[test]
    fn catch_up_skip_all_records_one_skipped_occurrence() {
        let (mut store, id) = store_with(true);
        store.automation_mut(id).unwrap().policy.catch_up = CatchUp::SkipAll;
        let plans = store.plan_automation_ticks(1800);
        let commit = store.commit_automation_tick(&plans[0], 1800).unwrap();
        assert!(commit.queued.is_empty());
        let skipped = store.occurrence(commit.skipped[0]).unwrap();
        assert_eq!(
            skipped.reason.as_ref().unwrap().code,
            SkipCode::CatchUpSkipped
        );
        assert_eq!(store.automation(id).unwrap().cursor, Some(2100));
    }

    #[test]
    fn manual_run_deduplicates_requests_and_never_moves_the_cursor() {
        let (mut store, id) = store_with(true);
        let cursor = store.automation(id).unwrap().cursor;
        let first = store
            .request_manual_occurrence(id, "request-1", 1000)
            .unwrap();
        assert_eq!(first.source, TriggerSource::Manual);
        assert_eq!(first.scheduled_for, None);
        assert_eq!(first.requested_at, Some(1000));
        assert_eq!(store.automation(id).unwrap().cursor, cursor);
        // The same request is idempotent.
        let again = store
            .request_manual_occurrence(id, "request-1", 2000)
            .unwrap();
        assert_eq!(again.id, first.id);
        // A different manual request is refused while one is unstarted.
        assert!(
            store
                .request_manual_occurrence(id, "request-2", 1000)
                .is_err()
        );
        // A scheduled occurrence does not replace a pending manual request.
        let plans = store.plan_automation_ticks(1800);
        let commit = store.commit_automation_tick(&plans[0], 1800).unwrap();
        assert!(commit.queued.is_empty());
        assert_eq!(
            store.occurrence(first.id).unwrap().status,
            OccurrenceStatus::Queued
        );
        let skipped = store.occurrence(commit.skipped[0]).unwrap();
        assert_eq!(
            skipped.reason.as_ref().unwrap().code,
            SkipCode::ManualPending
        );
    }

    #[test]
    fn pause_edit_archive_and_project_removal_cancel_unstarted_work() {
        let (mut store, id) = store_with(true);
        let plans = store.plan_automation_ticks(300);
        store.commit_automation_tick(&plans[0], 300).unwrap();
        let occurrence = store
            .all_occurrences()
            .iter()
            .find(|occurrence| occurrence.status == OccurrenceStatus::Queued)
            .unwrap()
            .id;
        let cancelled = store.cancel_unstarted_occurrences(id, SkipCode::Paused, "paused");
        assert_eq!(cancelled, vec![occurrence]);
        assert_eq!(
            store.occurrence(occurrence).unwrap().status,
            OccurrenceStatus::Skipped
        );
        store.pause_automation(id, 400).unwrap();
        assert_eq!(store.automation(id).unwrap().cursor, None);
        assert!(store.plan_automation_ticks(10_000).is_empty());
        // Resuming re-anchors and does not backfill.
        store.resume_schedule(id, 10_000).unwrap();
        let cursor = store.automation(id).unwrap().cursor.unwrap();
        assert!(cursor > 10_000);
        store.clear_projects();
        let plans = store.plan_automation_ticks(cursor);
        assert!(matches!(plans[0].action, TickAction::Attention { .. }));
        let commit = store.commit_automation_tick(&plans[0], cursor).unwrap();
        assert_eq!(
            store.automation(id).unwrap().status,
            DefinitionStatus::NeedsAttention
        );
        assert_eq!(commit.attention.len(), 1);
    }

    #[test]
    fn failed_period_reopens_in_place_and_keeps_finished_steps() {
        let (mut store, id) = store_with(true);
        let occurrence = store.request_manual_occurrence(id, "retry", 1_000).unwrap();
        let _goal = occurrence.research_goal_id.unwrap();
        // Finish the first step, then fail the analysis step.
        let mut first = store.prepare_occurrence_run(&occurrence, 1_000).unwrap();
        assert_eq!(first.research_kind, Some(ResearchKind::Collect));
        first.automation_occurrence_id = Some(occurrence.id);
        first.status = "Succeeded".into();
        first.output = "Collected evidence".into();
        let collect = first.task_id;
        store.push_run(first);
        store.set_stage(collect, Stage::Done).unwrap();
        let mut second = store.prepare_occurrence_run(&occurrence, 1_010).unwrap();
        assert_eq!(second.research_kind, Some(ResearchKind::Analyze));
        let analyze = second.task_id;
        second.status = "Failed".into();
        store.push_run(second);
        store
            .fail_occurrence(occurrence.id, "step failed", 1_020)
            .unwrap();
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Failed
        );
        let tasks = store.tasks().len();
        let occurrences = store.all_occurrences().len();
        store.retry_occurrence(occurrence.id, 2_000).unwrap();
        let reopened = store.occurrence(occurrence.id).unwrap();
        assert_eq!(reopened.status, OccurrenceStatus::Queued);
        assert!(reopened.reason.is_none());
        assert!(
            reopened
                .deadline_at
                .is_some_and(|deadline| deadline > 2_000)
        );
        assert_eq!(
            store.tasks().len(),
            tasks,
            "retry must not duplicate plan steps"
        );
        assert_eq!(
            store.all_occurrences().len(),
            occurrences,
            "retry must reuse the same period"
        );
        assert_eq!(store.task(collect).unwrap().stage, Stage::Done);
        let retry = store.prepare_occurrence_run(reopened, 2_010).unwrap();
        assert_eq!(retry.task_id, analyze, "only unfinished work runs again");
    }

    /// Create a period with a completed collection step and a failed analysis
    /// step. Returns (occurrence, goal, completed step).
    fn failed_period(store: &mut Store, id: u64, key: &str) -> (u64, u64, u64) {
        let occurrence = store.request_manual_occurrence(id, key, 1_000).unwrap();
        let goal = occurrence.research_goal_id.unwrap();
        let mut first = store.prepare_occurrence_run(&occurrence, 1_000).unwrap();
        assert_eq!(first.research_kind, Some(ResearchKind::Collect));
        first.automation_occurrence_id = Some(occurrence.id);
        first.status = "Succeeded".into();
        first.output = "Collected evidence".into();
        let collect = first.task_id;
        store.push_run(first);
        store.set_stage(collect, Stage::Done).unwrap();
        let mut second = store.prepare_occurrence_run(&occurrence, 1_010).unwrap();
        assert_eq!(second.research_kind, Some(ResearchKind::Analyze));
        second.status = "Failed".into();
        store.push_run(second);
        store
            .fail_occurrence(occurrence.id, "step failed", 1_020)
            .unwrap();
        (occurrence.id, goal, collect)
    }

    #[test]
    fn retrying_a_paused_period_keeps_the_schedule_and_finished_steps() {
        let (mut store, id) = store_with(true);
        let (occurrence, goal, collect) = failed_period(&mut store, id, "paused-retry");
        store.pause_automation(id, 1_500).unwrap();
        let definition = store.automation(id).unwrap().clone();
        assert_eq!(definition.status, DefinitionStatus::Paused);
        assert_eq!(definition.cursor, None);
        let before = store.occurrence(occurrence).unwrap().clone();
        let tasks = store.tasks().len();

        store.retry_occurrence(occurrence, 2_000).unwrap();
        let reopened = store.occurrence(occurrence).unwrap().clone();
        assert_eq!(reopened.id, before.id);
        assert_eq!(reopened.status, OccurrenceStatus::Queued);
        assert_eq!(reopened.reference_time, before.reference_time);
        assert_eq!(reopened.snapshot, before.snapshot);
        assert_eq!(reopened.retry_requested_at, Some(2_000));
        assert!(
            reopened
                .deadline_at
                .is_some_and(|deadline| deadline > 2_000)
        );
        assert_eq!(
            store.automation(id),
            Some(&definition),
            "retrying a period must not resume or otherwise change the schedule"
        );
        assert_eq!(
            store.tasks().len(),
            tasks,
            "retry must not duplicate plan steps"
        );
        assert_eq!(store.task(collect).unwrap().stage, Stage::Done);
        // The original catch-up delay no longer applies to an explicit retry.
        assert!(!reopened.first_start_expired(
            before.reference_time + before.snapshot.policy.allowed_delay_seconds + 60
        ));
        // A queued retry cannot be retried a second time.
        assert!(store.retry_occurrence(occurrence, 2_100).is_err());
        assert_eq!(
            store.occurrence(occurrence).unwrap().retry_requested_at,
            Some(2_000)
        );
        let retry = store
            .prepare_occurrence_run(store.occurrence(occurrence).unwrap(), 2_010)
            .unwrap();
        let analyze = store
            .research_children(goal)
            .into_iter()
            .find(|task| {
                store
                    .task(*task)
                    .and_then(|task| task.research.as_ref())
                    .is_some_and(|research| research.kind == ResearchKind::Analyze)
            })
            .unwrap();
        assert_eq!(retry.task_id, analyze, "only unfinished work runs again");
    }

    #[test]
    fn retrying_a_needs_attention_period_does_not_resume_the_schedule() {
        let (mut store, id) = store_with(true);
        store
            .automation_mut(id)
            .unwrap()
            .policy
            .max_consecutive_failures = 1;
        let (occurrence, _goal, _collect) = failed_period(&mut store, id, "attention-retry");
        let definition = store.automation(id).unwrap().clone();
        assert_eq!(definition.status, DefinitionStatus::NeedsAttention);
        assert_eq!(definition.cursor, None);

        store.retry_occurrence(occurrence, 2_000).unwrap();
        assert_eq!(
            store.occurrence(occurrence).unwrap().status,
            OccurrenceStatus::Queued
        );
        assert_eq!(
            store.automation(id),
            Some(&definition),
            "a period retry must leave NeedsAttention and its cursor untouched"
        );
    }

    #[test]
    fn retrying_after_a_definition_edit_uses_the_original_snapshot() {
        let (mut store, id) = store_with(true);
        let (occurrence, goal, _collect) = failed_period(&mut store, id, "version-retry");
        let old_tasks = store.research_children(goal);
        let old_titles: Vec<_> = old_tasks
            .iter()
            .map(|task| store.task(*task).unwrap().title.clone())
            .collect();
        store.occurrence_mut(occurrence).unwrap().snapshot.models =
            ["old/plan", "old/collect", "old/analyze", "old/advise"].map(String::from);
        let revised_template = build_template("New objective", "A different result").unwrap();
        store
            .revise_automation(
                id,
                1,
                "Changed automation".into(),
                "New objective".into(),
                "A different result".into(),
                schedule(10),
                AutomationPolicy::default(),
                Some(revised_template),
                1_500,
            )
            .unwrap();
        assert_eq!(store.automation(id).unwrap().version, 2);
        assert_eq!(
            store.automation(id).unwrap().status,
            DefinitionStatus::Draft
        );
        assert_eq!(store.automation(id).unwrap().cursor, None);

        store.retry_occurrence(occurrence, 2_000).unwrap();
        let reopened = store.occurrence(occurrence).unwrap().clone();
        assert_eq!(reopened.definition_version, 1);
        assert_eq!(reopened.snapshot.approval_version, 1);
        assert_eq!(
            store.research_children(goal),
            old_tasks,
            "retry keeps the original period steps"
        );
        let retry = store.prepare_occurrence_run(&reopened, 2_010).unwrap();
        assert_eq!(
            retry.model, "old/analyze",
            "the retry must use the occurrence's original approved snapshot"
        );
        let current_titles: Vec<_> = old_tasks
            .iter()
            .map(|task| store.task(*task).unwrap().title.clone())
            .collect();
        assert_eq!(current_titles, old_titles);
        assert_eq!(
            store.automation(id).unwrap().status,
            DefinitionStatus::Draft,
            "retrying history must not enable the edited definition"
        );
    }

    #[test]
    fn retrying_an_archived_definition_fails_without_mutation() {
        let (mut store, id) = store_with(true);
        let (occurrence, _goal, _collect) = failed_period(&mut store, id, "archived-retry");
        store.archive_automation(id, 1_500).unwrap();
        let definition = store.automation(id).unwrap().clone();
        let before = store.occurrence(occurrence).unwrap().clone();

        let error = store.retry_occurrence(occurrence, 2_000).unwrap_err();
        assert!(error.contains("archived"), "{error}");
        assert_eq!(store.automation(id), Some(&definition));
        assert_eq!(store.occurrence(occurrence), Some(&before));
    }

    #[test]
    fn retrying_rejects_a_period_that_no_longer_belongs_to_the_automation() {
        let (mut store, id) = store_with(true);
        let (occurrence, _goal, _collect) = failed_period(&mut store, id, "foreign-retry");
        let foreign = store
            .create_research_goal("Foreign".to_string(), "Not this automation".into(), 1)
            .unwrap();
        store.occurrence_mut(occurrence).unwrap().research_goal_ids = vec![foreign];
        let before = store.occurrence(occurrence).unwrap().clone();

        let error = store.retry_occurrence(occurrence, 2_000).unwrap_err();
        assert!(error.contains("belongs"), "{error}");
        assert_eq!(store.occurrence(occurrence), Some(&before));
    }

    #[test]
    fn resuming_the_schedule_does_not_retry_history() {
        let (mut store, id) = store_with(true);
        let (occurrence, _goal, _collect) = failed_period(&mut store, id, "resume-only");
        store.pause_automation(id, 1_500).unwrap();
        let before = store.occurrence(occurrence).unwrap().clone();

        store.resume_schedule(id, 5_000).unwrap();
        assert_eq!(
            store.occurrence(occurrence),
            Some(&before),
            "resuming the schedule must not reopen or requeue old periods"
        );
        assert!(
            store
                .all_occurrences()
                .iter()
                .all(|occurrence| occurrence.status != OccurrenceStatus::Queued)
        );
        let cursor = store.automation(id).unwrap().cursor.unwrap();
        assert!(cursor > 5_000, "resume schedules only future work");
        let plans = store.plan_automation_ticks(cursor);
        assert_eq!(plans.len(), 1);
        assert!(matches!(plans[0].action, TickAction::Run { .. }));
    }

    #[test]
    fn retrying_ignores_a_later_shape_mutation() {
        let (mut store, id) = store_with(true);
        let (occurrence, goal, _collect) = failed_period(&mut store, id, "shape-retry");
        assert_eq!(
            occurrence_shape(&store, occurrence),
            crate::automation::AutomationShape::Research
        );
        // Shape is not editable through the user command, but a later store
        // mutation must not make the original approved snapshot unretryable.
        store.automation_mut(id).unwrap().shape = crate::automation::AutomationShape::Quick;
        store.retry_occurrence(occurrence, 2_000).unwrap();
        let reopened = store.occurrence(occurrence).unwrap().clone();
        assert_eq!(
            reopened.snapshot.approved_shape(),
            crate::automation::AutomationShape::Research,
            "the period keeps its original approved shape"
        );
        let retry = store.prepare_occurrence_run(&reopened, 2_010).unwrap();
        let analyze = store
            .research_children(goal)
            .into_iter()
            .find(|task| {
                store
                    .task(*task)
                    .and_then(|task| task.research.as_ref())
                    .is_some_and(|research| research.kind == ResearchKind::Analyze)
            })
            .unwrap();
        assert_eq!(retry.task_id, analyze);
    }

    fn occurrence_shape(store: &Store, occurrence: u64) -> crate::automation::AutomationShape {
        store
            .occurrence(occurrence)
            .unwrap()
            .snapshot
            .approved_shape()
    }

    #[test]
    fn legacy_snapshots_without_shape_infer_their_approved_form() {
        let (mut store, _id) = store_with(true);
        let occurrence = store
            .materialize_occurrence(
                build_occurrence(
                    store.automation(1).unwrap(),
                    TriggerSource::Manual,
                    300,
                    300,
                )
                .unwrap(),
            )
            .unwrap();
        let mut value = serde_json::to_value(&occurrence.snapshot).unwrap();
        value.as_object_mut().unwrap().remove("shape");
        let legacy: crate::automation::AutomationOccurrenceSnapshot =
            serde_json::from_value(value).unwrap();
        assert_eq!(
            legacy.approved_shape(),
            crate::automation::AutomationShape::Research
        );

        let quick = crate::automation_execution::build_quick_template("Check", "A result").unwrap();
        let mut quick_snapshot = legacy.clone();
        quick_snapshot.shape = Default::default();
        quick_snapshot.template = quick;
        assert_eq!(
            quick_snapshot.approved_shape(),
            crate::automation::AutomationShape::Quick
        );
    }

    #[test]
    fn explicitly_stored_shape_stays_authoritative_and_mismatch_is_rejected() {
        let (mut store, id) = store_with(true);
        let (occurrence, _goal, _collect) = failed_period(&mut store, id, "shape-authority");
        let quick = crate::automation_execution::build_quick_template("Check", "A result").unwrap();
        {
            let stored = store.occurrence_mut(occurrence).unwrap();
            stored.snapshot.template = quick;
            stored.snapshot.shape = Some(crate::automation::AutomationShape::Research);
        }
        let before = store.occurrence(occurrence).unwrap().clone();
        assert_eq!(
            before.snapshot.approved_shape(),
            crate::automation::AutomationShape::Research,
            "an explicitly stored shape is never re-guessed from the step count"
        );
        let error = store.retry_occurrence(occurrence, 2_000).unwrap_err();
        assert!(error.contains("not valid"), "{error}");
        assert_eq!(store.occurrence(occurrence), Some(&before));
    }

    #[test]
    fn failure_threshold_pauses_and_success_clears_counter() {
        let (mut store, id) = store_with(true);
        store
            .automation_mut(id)
            .unwrap()
            .policy
            .max_consecutive_failures = 2;
        let occurrence = store.request_manual_occurrence(id, "r1", 1000).unwrap();
        assert!(
            store
                .fail_occurrence(occurrence.id, "network", 1000)
                .unwrap()
                .is_none()
        );
        assert_eq!(store.automation(id).unwrap().consecutive_failures, 1);
        // Skipped and cancelled runs do not count.
        let skipped = store.request_manual_occurrence(id, "r2", 1100).unwrap();
        store.stop_occurrence(skipped.id, 1100).unwrap();
        assert_eq!(store.automation(id).unwrap().consecutive_failures, 1);
        let second = store.request_manual_occurrence(id, "r3", 1200).unwrap();
        let reason = store
            .fail_occurrence(second.id, "network", 1200)
            .unwrap()
            .unwrap();
        assert!(reason.contains("consecutive"));
        assert_eq!(
            store.automation(id).unwrap().status,
            DefinitionStatus::NeedsAttention
        );
        store.note_automation_success(id);
        store.resume_schedule(id, 2000).unwrap();
        assert_eq!(store.automation(id).unwrap().consecutive_failures, 0);
    }

    #[test]
    fn success_requires_final_report_not_process_exit() {
        let (mut store, id) = store_with(true);
        let occurrence = store
            .materialize_occurrence(
                build_occurrence(
                    store.automation(id).unwrap(),
                    TriggerSource::Scheduled,
                    300,
                    300,
                )
                .unwrap(),
            )
            .unwrap();
        let goal = occurrence.research_goal_id.unwrap();
        store
            .occurrence_mut(occurrence.id)
            .unwrap()
            .mark_running(300)
            .unwrap();
        // Mark every task done but provide no result: not success.
        let ids: Vec<u64> = store
            .tasks()
            .iter()
            .filter(|t| t.research.as_ref().is_some_and(|r| r.goal_id == goal))
            .map(|t| t.id)
            .collect();
        for id in ids {
            store.task_mut(id).unwrap().stage = Stage::Done;
        }
        assert!(!store.complete_occurrence(occurrence.id, 1, 300).unwrap());
        // A validated final report is required.
        for task in store.research_children(goal) {
            if store.research_result(task).is_none() {
                let mut run = store.prepare_run(task).unwrap();
                run.status = "Succeeded".into();
                run.output = "Report body".into();
                run.sources = vec![crate::research::Source {
                    title: "s".into(),
                    url: "https://example.com".into(),
                    published_at: "unknown".into(),
                }];
                run.research_kind = Some(ResearchKind::Advise);
                store.push_run(run);
            }
            let _ = store.set_stage(task, Stage::Done);
        }
        // All result signatures are now valid and the advise exists.
        assert!(store.complete_occurrence(occurrence.id, 9, 300).unwrap());
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Succeeded
        );
        assert!(store.occurrence(occurrence.id).unwrap().unread);
    }

    #[test]
    fn recovery_covers_running_completed_stopped_and_unknown() {
        for (state, expected) in [
            (SessionState::Running, OccurrenceStatus::Running),
            (SessionState::Unknown, OccurrenceStatus::Verifying),
        ] {
            let (mut store, id) = store_with(true);
            let occurrence = store.request_manual_occurrence(id, "r", 1000).unwrap();
            let commit = reconcile_occurrence(&mut store, occurrence.id, state, 2000).unwrap();
            assert_eq!(store.occurrence(occurrence.id).unwrap().status, expected);
            if state == SessionState::Unknown {
                assert_eq!(commit.blocked, vec![occurrence.id]);
                assert_eq!(
                    store.automation(id).unwrap().status,
                    DefinitionStatus::NeedsAttention
                );
            }
        }
        let (mut store, id) = store_with(true);
        let occurrence = store
            .request_manual_occurrence(id, "explicit-retry", 1000)
            .unwrap();
        store
            .occurrence_mut(occurrence.id)
            .unwrap()
            .retry_requested_at = Some(1500);
        let commit =
            reconcile_occurrence(&mut store, occurrence.id, SessionState::Unknown, 2000).unwrap();
        assert_eq!(commit.retry, vec![occurrence.id]);
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Queued
        );
        let (mut store, id) = store_with(true);
        let occurrence = store.request_manual_occurrence(id, "r", 1000).unwrap();
        let commit =
            reconcile_occurrence(&mut store, occurrence.id, SessionState::Stopped, 2000).unwrap();
        assert_eq!(commit.retry, vec![occurrence.id]);
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Queued
        );
        // Completed without final entities remains queued for the next step.
        let (mut store, id) = store_with(true);
        let occurrence = store.request_manual_occurrence(id, "r", 1000).unwrap();
        let commit =
            reconcile_occurrence(&mut store, occurrence.id, SessionState::Completed, 2000).unwrap();
        assert_eq!(commit.retry.len(), 1);
    }

    #[test]
    fn confirmed_complete_recovery_advances_while_unknown_stays_verifying() {
        let (mut store, id) = store_with(true);
        let occurrence = store
            .request_manual_occurrence(id, "confirmed-recovery", 1_000)
            .unwrap();
        let mut first = store.prepare_occurrence_run(&occurrence, 1_010).unwrap();
        assert_eq!(first.research_kind, Some(ResearchKind::Collect));
        first.status = "Succeeded".into();
        first.output = "Recovered automation evidence".into();
        first.automation_occurrence_id = Some(occurrence.id);
        let collect = first.task_id;
        store.push_run(first);
        store.set_stage(collect, Stage::Done).unwrap();
        store.occurrence_mut(occurrence.id).unwrap().status = OccurrenceStatus::Verifying;

        // Unknown sessions stay fail-closed and cannot select a new attempt.
        assert!(
            store
                .next_occurrence_step(store.occurrence(occurrence.id).unwrap())
                .is_err()
        );
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Verifying
        );

        confirm_complete_recovery(&mut store, occurrence.id).unwrap();
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Running
        );
        let next = store
            .next_occurrence_step(store.occurrence(occurrence.id).unwrap())
            .unwrap()
            .expect("the recovered period continues with its next step");
        assert_ne!(next, collect);
        assert_eq!(
            store.runs().last().unwrap().status,
            "Succeeded",
            "confirmed recovery must not rewrite the imported attempt"
        );
    }

    #[test]
    fn fake_runner_records_observable_start_and_cancel_events() {
        let (mut store, id) = store_with(true);
        let occurrence = store.request_manual_occurrence(id, "r", 1000).unwrap();
        let mut runner = FakeAutomationRunner::default();
        runner.start(&occurrence);
        assert_eq!(runner.starts.len(), 1);
        assert_eq!(runner.starts[0].reference_time, 1000);
        assert!(runner.starts[0].window_resolved);
        runner.cancel(occurrence.id);
        assert_eq!(runner.cancels, vec![occurrence.id]);
        runner.outcomes.insert(occurrence.id, false);
        runner.complete(&mut store, occurrence.id, 2000).unwrap();
        assert_eq!(
            store.occurrence(occurrence.id).unwrap().status,
            OccurrenceStatus::Failed
        );
    }

    #[test]
    fn time_window_stays_unresolved_when_business_calendar_is_not_verified() {
        let (mut store, id) = store_with(false);
        store.push_automation(AutomationDefinition {
            id,
            version: 1,
            project_id: 1,
            shape: crate::automation::AutomationShape::Research,
            name: "Manual".into(),
            objective: "Track".into(),
            expected_result: "Note".into(),
            schedule: schedule(60),
            status: DefinitionStatus::Draft,
            template: Some(build_template("Track", "Note").unwrap()),
            plan_binding: None,
            approval: Some(AutomationApproval {
                version: 1,
                approved_at: 0,
                template_signature: build_template("Track", "Note").unwrap().signature(),
                schedule_signature: schedule(60).signature(),
                plan_request_id: None,
                plan_revision: None,
                models: std::array::from_fn(|_| "test/model".into()),
                agents: Default::default(),
                materials: vec![],
            }),
            policy: AutomationPolicy::default(),
            cursor: None,
            anchor: None,
            consecutive_failures: 0,
            attention_reason: None,
            created_at: 0,
            updated_at: 0,
        });
        let occurrence = store.request_manual_occurrence(id, "r", 1000).unwrap();
        match occurrence.data_window.state {
            TimeWindowState::Resolved { .. } => {
                panic!("a task without an explicit previous-day range must stay unresolved")
            }
            TimeWindowState::Unresolved { .. } => {}
        }
    }
}

/// A post-period report regeneration whose own deadline has passed. Its late result
/// must never replace the period's previous successful report.
pub fn expired_regeneration(store: &Store, run: &crate::domain::AgentRun, now: i64) -> bool {
    run.deadline_at.is_some_and(|deadline| now >= deadline)
        && run.research_kind == Some(crate::research::ResearchKind::Advise)
        && run.automation_occurrence_id.is_some_and(|id| {
            store
                .occurrence(id)
                .is_some_and(|occurrence| occurrence.status.is_terminal())
        })
}

pub fn occurrence_recovery_blocker_for(
    store: &Store,
    occurrence: &crate::automation::AutomationOccurrence,
    checks: &std::collections::BTreeMap<u64, crate::recovery_state::SessionCheck>,
    allow_unknown_retry: bool,
) -> Option<String> {
    let mut latest_by_task = std::collections::BTreeSet::new();
    for run in occurrence
        .run_ids
        .iter()
        .rev()
        .filter_map(|id| store.runs().iter().find(|run| run.id == *id))
    {
        if !latest_by_task.insert(run.task_id) {
            continue;
        }
        if !matches!(run.status.as_str(), "Interrupted" | "Recovering") {
            continue;
        }
        match checks.get(&run.id) {
            Some(crate::recovery_state::SessionCheck::Stopped) => {}
            Some(crate::recovery_state::SessionCheck::Unknown(_))
                if allow_unknown_retry || occurrence.retry_pending() => {}
            Some(crate::recovery_state::SessionCheck::Running)
            | Some(crate::recovery_state::SessionCheck::Complete(_)) => {
                return Some(
                    "The previous session is still running. Stop it before retrying this period."
                        .into(),
                );
            }
            Some(crate::recovery_state::SessionCheck::Checking) | None => {
                return Some("Checking the previous session before retrying this period.".into());
            }
            Some(crate::recovery_state::SessionCheck::Unknown(_)) => {
                return Some(
                    "The previous session could not be confirmed. Review its result, then retry the period explicitly."
                        .into(),
                );
            }
        }
    }
    None
}

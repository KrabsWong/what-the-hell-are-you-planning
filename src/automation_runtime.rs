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
pub(crate) enum AutomationEnqueueOutcome {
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
            crate::recovery::SessionCheck::Unknown("session not found".into()),
        )]);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, true).is_none());
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_some());
        value.retry_requested_at = Some(2_000);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_some());
        value.status = OccurrenceStatus::Queued;
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_none());
        checks.insert(run_id, crate::recovery::SessionCheck::Running);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, true).is_some());
        checks.insert(run_id, crate::recovery::SessionCheck::Stopped);
        assert!(occurrence_recovery_blocker_for(&store, &value, &checks, false).is_none());
        checks.insert(
            run_id,
            crate::recovery::SessionCheck::Unknown("later interruption".into()),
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
pub(crate) fn expired_regeneration(store: &Store, run: &crate::domain::AgentRun, now: i64) -> bool {
    run.deadline_at.is_some_and(|deadline| now >= deadline)
        && run.research_kind == Some(crate::research::ResearchKind::Advise)
        && run.automation_occurrence_id.is_some_and(|id| {
            store
                .occurrence(id)
                .is_some_and(|occurrence| occurrence.status.is_terminal())
        })
}

fn occurrence_recovery_blocker_for(
    store: &Store,
    occurrence: &crate::automation::AutomationOccurrence,
    checks: &std::collections::BTreeMap<u64, crate::recovery::SessionCheck>,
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
            Some(crate::recovery::SessionCheck::Stopped) => {}
            Some(crate::recovery::SessionCheck::Unknown(_))
                if allow_unknown_retry || occurrence.retry_pending() => {}
            Some(crate::recovery::SessionCheck::Running)
            | Some(crate::recovery::SessionCheck::Complete(_)) => {
                return Some(
                    "The previous session is still running. Stop it before retrying this period."
                        .into(),
                );
            }
            Some(crate::recovery::SessionCheck::Checking) | None => {
                return Some("Checking the previous session before retrying this period.".into());
            }
            Some(crate::recovery::SessionCheck::Unknown(_)) => {
                return Some(
                    "The previous session could not be confirmed. Review its result, then retry the period explicitly."
                        .into(),
                );
            }
        }
    }
    None
}

/// Application glue: due scan, transactional cursor advances, queue hand-off and
/// per-occurrence timeout enforcement. No other module writes automation state.
use crate::app::TaskApp;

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
        let next_due = self.store.next_automation_due();
        let now_instant = std::time::Instant::now();
        let next_lease_renew = self
            .remote_leases
            .values()
            .map(|(_, renew_at)| {
                let remaining = renew_at.saturating_duration_since(now_instant);
                remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
            })
            .min();
        if next_due.is_none() && next_lease_renew.is_none() {
            self.automation_timer_armed = false;
            return;
        }
        self.automation_timer_armed = true;
        self.automation_generation = self.automation_generation.wrapping_add(1);
        let generation = self.automation_generation;
        let now = Self::automation_now();
        let mut delay = next_due
            .map(|due| (due - now).max(0) as u64)
            .unwrap_or(600)
            .clamp(0, 30);
        if let Some(lease_delay) = next_lease_renew {
            delay = if next_due.is_some() {
                delay.min(lease_delay.clamp(1, 600))
            } else {
                lease_delay.clamp(1, 600)
            };
        }
        if let Some(until) = self.automation_backoff_until {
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
        self.maintain_remote_leases(cx);
        let now = Self::automation_now();
        let now_instant = std::time::Instant::now();
        self.remote_lease_yielded
            .retain(|_, until| *until > now_instant);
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
            let mut acquired_leases: Vec<(String, u64)> = Vec::new();
            let remote = self
                .remote_attach
                .as_ref()
                .map(|runtime| (runtime.api.clone(), runtime.config.device_id));
            for plan in &plans {
                let automation = plan.automation_id;
                if let (Some((api, device_id)), TickAction::Run { decision, .. }) =
                    (&remote, &plan.action)
                {
                    let key = scheduled_trigger_key(automation, decision.trigger);
                    if let Some((ready_automation, lease_result)) =
                        self.remote_lease_ready.remove(&key)
                        && ready_automation == automation
                    {
                        match lease_result {
                            Ok(true) => acquired_leases.push((key, automation)),
                            Ok(false) => {
                                // Peer holds this period's lease: do not commit a
                                // local `automation` mutation that could overwrite
                                // the peer's cursor on 409 retry; wake refresh.
                                self.remote_lease_yielded.insert(
                                    key,
                                    std::time::Instant::now() + std::time::Duration::from_secs(60),
                                );
                                if let Some(refresh) = &self.remote_refresh {
                                    refresh.wake_now();
                                }
                                continue;
                            }
                            Err(error) => {
                                failure = Some(format!(
                                    "The cross-device automation lease could not be claimed: {error}"
                                ));
                                break;
                            }
                        }
                    } else {
                        if !self.remote_lease_acquiring.contains(&key)
                            && !self.remote_lease_yielded.contains_key(&key)
                        {
                            self.remote_lease_acquiring.insert(key.clone());
                            let api = api.clone();
                            let device_id = *device_id;
                            let lease_key = key.clone();
                            cx.spawn(async move |this, cx| {
                                let result = cx
                                    .background_executor()
                                    .spawn(async move {
                                        crate::remote_storage::acquire_scheduled_lease(
                                            &api,
                                            device_id,
                                            automation,
                                            &lease_key,
                                        )
                                    })
                                    .await;
                                let _ = this.update(cx, |this, cx| {
                                    this.remote_lease_acquiring.remove(&key);
                                    this.remote_lease_ready.insert(key, (automation, result));
                                    this.poll_automations(cx);
                                });
                            })
                            .detach();
                        }
                        continue;
                    }
                }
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
                if let Some((api, device_id)) = remote.as_ref() {
                    for (key, automation) in &acquired_leases {
                        let api = api.clone();
                        let device_id = *device_id;
                        let automation = *automation;
                        let key = key.clone();
                        cx.background_executor()
                            .spawn(async move {
                                crate::remote_storage::release_scheduled_lease(
                                    &api,
                                    device_id,
                                    automation,
                                    &key,
                                );
                            })
                            .detach();
                    }
                }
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
            let renew_at = std::time::Instant::now() + std::time::Duration::from_secs(600);
            for (key, automation) in acquired_leases {
                self.remote_leases.insert(key, (automation, renew_at));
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

    fn maintain_remote_leases(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(runtime) = self.remote_attach.clone() else {
            return;
        };
        let keys = self
            .remote_leases
            .iter()
            .map(|(key, (automation, _))| (key.clone(), *automation))
            .collect::<Vec<_>>();
        for (key, automation) in keys {
            let status = self
                .store
                .automation_occurrence_by_key(&key)
                .map(|occurrence| occurrence.status);
            let should_release = match status {
                None => true,
                Some(status) => status.is_terminal() || status == OccurrenceStatus::Interrupted,
            };
            if should_release {
                self.remote_leases.remove(&key);
                self.remote_lease_renewing.remove(&key);
                let api = runtime.api.clone();
                let device_id = runtime.config.device_id;
                cx.background_executor()
                    .spawn(async move {
                        crate::remote_storage::release_scheduled_lease(
                            &api,
                            device_id,
                            automation,
                            &key,
                        );
                    })
                    .detach();
                continue;
            }
            let due = self
                .remote_leases
                .get(&key)
                .is_some_and(|(_, renew_at)| std::time::Instant::now() >= *renew_at);
            if due && !self.remote_lease_renewing.contains(&key) {
                self.remote_lease_renewing.insert(key.clone());
                let api = runtime.api.clone();
                let device_id = runtime.config.device_id;
                let lease_key = key.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            crate::remote_storage::renew_scheduled_lease(
                                &api,
                                device_id,
                                automation,
                                &lease_key,
                            )
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.remote_lease_renewing.remove(&key);
                        match result {
                            Ok(true) => {
                                if let Some((_, renew_at)) = this.remote_leases.get_mut(&key) {
                                    *renew_at = std::time::Instant::now()
                                        + std::time::Duration::from_secs(600);
                                }
                            }
                            Ok(false) => {
                                this.remote_leases.remove(&key);
                                if this
                                    .store
                                    .automation_occurrence_by_key(&key)
                                    .is_some_and(|occurrence| occurrence.status.is_active())
                                {
                                    this.toast =
                                        "Cross-device automation lease was lost or superseded."
                                            .into();
                                    cx.notify();
                                }
                            }
                            Err(_) => {
                                if let Some((_, renew_at)) = this.remote_leases.get_mut(&key) {
                                    *renew_at = std::time::Instant::now()
                                        + std::time::Duration::from_secs(15);
                                }
                            }
                        }
                    });
                })
                .detach();
            }
        }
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
        if self.remote_attach.is_some() {
            // Another device may hold active leases for in-flight occurrences.
            self.arm_automation_timer(cx);
            cx.notify();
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

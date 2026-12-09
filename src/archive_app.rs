//! Archiving closes execution admission before cancelling associated work.
use crate::{app::TaskApp, opencode};
use gpui_kit::*;

pub use planning_core::archive_delete::ArchiveTarget;
impl TaskApp {
    fn deletion_ready(&self) -> Result<(), String> {
        self.live_can_accept_primary()?;
        if !self.storage_error.is_empty() {
            return Err(self.storage_error.clone());
        }
        if self.live_has_pending_receipts()
            || self.pending_dispatch.is_some()
            || self.pending_dispatch_reserved.is_some()
            || !self.dispatch_inflight.is_empty()
            || self.dispatch_awaiting.is_some()
            || self.pending_material_job.is_some()
            || self.pending_material_edit.is_some()
            || self.publishing_job.is_some()
        {
            return Err("Wait for pending saves, submissions, material changes and publishing to finish before deleting.".into());
        }
        Ok(())
    }

    pub(crate) fn request_delete_archived(
        &mut self,
        target: ArchiveTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reviewed = match self
            .deletion_ready()
            .and_then(|_| self.store.archive_deletion(target))
        {
            Ok(reviewed) => reviewed,
            Err(error) => {
                self.show_save_error(error, cx);
                return;
            }
        };
        if w.has_active_prompt() {
            return;
        }
        let topic_note = if reviewed.empty_topics.is_empty() {
            String::new()
        } else if reviewed.empty_topics.len() == 1 {
            crate::i18n::tr_string(
                " The archived topic left empty by this deletion is removed as well.",
            )
        } else {
            crate::i18n::tr_string(
                " The archived topics left empty by this deletion are removed as well.",
            )
        };
        let detail = crate::i18n::tr_string(format!(
            "{}\nPermanently delete {} tasks, {} planning requests and {} runs, including saved results and local publication snapshots. This cannot be undone. Exported files, original materials and remote pages are not removed.{}",
            reviewed.name,
            reviewed.tasks.len(),
            reviewed.requests.len(),
            reviewed.runs.len(),
            topic_note
        ));
        let cancel = crate::i18n::tr_string("Cancel");
        let delete = crate::i18n::tr_string("Delete permanently");
        let answers = [cancel.as_str(), delete.as_str()];
        let answer = w.prompt(
            PromptLevel::Warning,
            &crate::i18n::tr_string("Permanently delete archived research?"),
            Some(&detail),
            &answers,
            cx,
        );
        let workspace = self.live_workspace;
        let path = self
            .storage
            .as_ref()
            .map(|storage| storage.path().to_path_buf());
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |a, cx| {
                    if a.live_workspace != workspace
                        || a.storage
                            .as_ref()
                            .map(|storage| storage.path().to_path_buf())
                            != path
                    {
                        a.show_save_error("The workspace changed. Review the deletion again.", cx);
                        return;
                    }
                    a.confirm_delete_archived(target, reviewed, cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn confirm_delete_archived(
        &mut self,
        target: ArchiveTarget,
        reviewed: crate::archive_delete::ArchiveDeletion,
        cx: &mut Context<Self>,
    ) {
        if self.server_research_mode() {
            match target {
                ArchiveTarget::Task(id) => {
                    let automation_owned = self
                        .store
                        .task(id)
                        .is_some_and(|task| self.store.task_is_automation_owned(task));
                    if !automation_owned {
                        self.show_save_error(
                            "Deleting an archived Research goal is managed by the central server.",
                            cx,
                        );
                        return;
                    }
                }
                ArchiveTarget::Topic(id) => {
                    let automation_owned = self
                        .store
                        .topic(id)
                        .is_some_and(|topic| self.store.topic_is_automation_owned(topic));
                    if !automation_owned {
                        if let Err(error) = self.submit_server_command(
                            "Deleting the archived topic on the central server",
                            crate::server_client::ServerCommand::DeleteTopic { id },
                            cx,
                        ) {
                            self.show_save_error(error, cx);
                        }
                        return;
                    }
                }
            }
        }
        if let Err(error) = self.deletion_ready() {
            self.show_save_error(error, cx);
            return;
        }
        let mut staged = self.store.clone();
        if let Err(error) = staged.delete_archived(target, &reviewed) {
            self.show_save_error(error, cx);
            return;
        }
        let acceptance = match self.save_staged_store(
            &staged,
            crate::live_save_app::LiveCompletion::ArchiveDeleted,
            cx,
        ) {
            Ok(acceptance) => acceptance,
            Err(error) => {
                self.show_save_error(error, cx);
                return;
            }
        };
        if !self.live_persistence_active() {
            self.adopt_saved_store(staged);
        }
        self.research_sequences
            .retain(|id| !reviewed.tasks.contains(id));
        if let Some(batch) = &mut self.todo_batch {
            batch.items.retain(|id| !reviewed.tasks.contains(id));
            batch.done_items.retain(|id| !reviewed.tasks.contains(id));
            batch.failed_items.retain(|id| !reviewed.tasks.contains(id));
            batch.failed_tasks.retain(|id| !reviewed.tasks.contains(id));
            batch.completed = batch.done_items.len();
        }
        self.run_body_state
            .retain(|id, _| !reviewed.runs.contains(id));
        self.pending_result_navigation = None;
        self.set_scope_identity(crate::app::Scope::Archive);
        if !acceptance.is_durable() {
            self.toast = "Deleting archived research…".into();
        }
        cx.notify();
    }

    pub(crate) fn restore_archived(&mut self, id: u64, cx: &mut Context<Self>) {
        self.apply_domain_command_undoable(
            crate::scoped_domain::DomainCommand::RestoreArchived { task: id },
            "Restored · retained results are available again",
            cx,
        );
    }
    pub(crate) fn request_archive(
        &mut self,
        target: ArchiveTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Automation periods and their steps are owned by the automation, not by
        // Research. They are archived with their automation, never individually.
        if let ArchiveTarget::Task(id) = target
            && self
                .store
                .task(id)
                .is_some_and(|task| task.automation_id.is_some())
        {
            self.toast = "Automation steps are archived with their automation.".into();
            cx.notify();
            return;
        }
        let runs = target.runs(&self.store);
        if runs.is_empty() {
            self.confirm_archive(target, cx);
            return;
        }
        if w.has_active_prompt() {
            return;
        }
        let name = match target {
            ArchiveTarget::Topic(id) => self
                .store
                .topics()
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.display_name()),
            ArchiveTarget::Task(id) => self.store.task(id).map(|t| t.title.clone()),
        }
        .unwrap_or_default();
        let detail = crate::i18n::tr_string(format!(
            "{name}\n{} running, queued or interrupted attempts will be stopped. Pending steps will not start. Saved results will be retained.",
            runs.len()
        ));
        let cancel = crate::i18n::tr_string("Cancel");
        let stop = crate::i18n::tr_string("Stop and archive");
        let answers = [cancel.as_str(), stop.as_str()];
        let answer = w.prompt(
            PromptLevel::Warning,
            &crate::i18n::tr_string("Stop related work and archive?"),
            Some(&detail),
            &answers,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |a, cx| a.confirm_archive(target, cx));
            }
        })
        .detach();
    }
    pub(crate) fn confirm_archive(&mut self, target: ArchiveTarget, cx: &mut Context<Self>) {
        // In central server mode ordinary Research is server-owned. Send the
        // archive decision before touching the local store or any local agent
        // session so the local projection can never diverge from the server.
        if self.server_research_mode() {
            match target {
                ArchiveTarget::Task(goal) => {
                    let automation_owned = self
                        .store
                        .task(goal)
                        .is_some_and(|task| self.store.task_is_automation_owned(task));
                    if !automation_owned {
                        if let Err(error) = self.submit_server_command(
                            "Archiving the research goal on the central server",
                            crate::server_client::ServerCommand::GoalArchive { goal },
                            cx,
                        ) {
                            self.error = error;
                            cx.notify();
                        }
                        return;
                    }
                }
                ArchiveTarget::Topic(topic) => {
                    let automation_owned = self
                        .store
                        .topic(topic)
                        .is_some_and(|topic| self.store.topic_is_automation_owned(topic));
                    if !automation_owned {
                        if let Err(error) = self.submit_server_command(
                            "Archiving the topic on the central server",
                            crate::server_client::ServerCommand::PatchTopic {
                                id: topic,
                                body: serde_json::json!({ "archived": true }),
                            },
                            cx,
                        ) {
                            self.error = error;
                            cx.notify();
                        }
                        return;
                    }
                }
            }
        }
        if let Err(error) = self.live_can_accept_auxiliary() {
            self.storage_error = error;
            cx.notify();
            return;
        }
        // Re-evaluate after confirmation: execution may have advanced while the dialog was open.
        let runs = target.runs(&self.store);
        let message = "Archived · related work stopped or stopping; results retained";
        let command = match target {
            ArchiveTarget::Topic(topic) => crate::scoped_domain::DomainCommand::TopicArchive {
                topic,
                archived: true,
            },
            ArchiveTarget::Task(task) => crate::scoped_domain::DomainCommand::TaskArchive {
                task,
                archived: true,
            },
        };
        let outcome = if runs.is_empty() {
            self.apply_domain_command_undoable(command, message, cx)
        } else {
            // Stopping work cannot be reversed safely, so no inverse is stored.
            self.apply_domain_command_non_undoable(command, message, cx)
        };
        if outcome.is_none() {
            return;
        }
        self.research_sequences
            .retain(|g| !target.contains(&self.store, *g));
        if let Some(batch) = &mut self.todo_batch {
            batch.items.retain(|g| !target.contains(&self.store, *g));
            batch.run_ids.retain(|id, _| !runs.contains(id));
            batch.done_items.retain(|g| batch.items.contains(g));
            batch.failed_items.retain(|g| batch.items.contains(g));
            batch
                .failed_tasks
                .retain(|id| !target.contains(&self.store, *id));
            batch.completed = batch.done_items.len();
            if batch.items.is_empty() {
                batch.state = crate::batch::BatchState::Finished;
            }
        }
        // Remove all queued entries before callbacks can admit a dependent step.
        self.queued_runs.retain(|(id, _)| !runs.contains(id));
        let mut remote = vec![];
        for id in runs {
            let owned = self.active_runs.iter().any(|a| a.id == id);
            if owned {
                self.cancel_run_id(id, cx);
            }
            let Some(run) = self.store.run_mut(id) else {
                continue;
            };
            if !run.started_at.is_empty()
                && (run.session_id.is_some() || run.agent == "Codex")
                && !(owned && run.agent == "Codex")
            {
                remote.push(run.clone());
            }
            run.status = if owned || remote.last().is_some_and(|r| r.id == id) {
                "Cancelling"
            } else {
                "Cancelled"
            }
            .into();
            if run.status == "Cancelled" {
                run.ended_at = Some(opencode::timestamp());
            }
            run.logs
                .push("[archive] Stop requested; queued and subsequent work disabled.".into());
        }
        // Persist the stop intents together with the durable archive decision.
        // Stopping a live process remains a safety action even while the write
        // is pending; it never claims that the archive decision is saved.
        if let Err(error) =
            self.save_current_store_durably(crate::live_save_app::LiveCompletion::None, cx)
        {
            self.storage_error = error;
            cx.notify();
        }
        if remote.is_empty() {
            return;
        }
        let executable = std::path::PathBuf::from(&self.store.opencode_path());
        let work = cx.background_executor().spawn(async move {
            remote.into_iter().map(|run| {
                let result = if run.agent == "Codex" {
                    match crate::recovery::inspect_codex(&run) {
                        crate::recovery::SessionCheck::Stopped => Ok(()),
                        crate::recovery::SessionCheck::Unknown(error) => Err(error),
                        _ => Err("Codex is still running from an earlier app instance. Wait for that process to finish before resuming this work.".into()),
                    }
                } else {
                    opencode::interrupt_session(&executable, &run)
                };
                (run.id, result)
            }).collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let results = work.await;
            let _ = this.update(cx, |a, cx| {
                for (id, result) in results {
                    let owned = a.active_runs.iter().any(|r| r.id == id);
                    if let Some(run) = a.store.run_mut(id) {
                        match result {
                            Ok(()) => {
                                if !owned { run.status = "Cancelled".into(); run.ended_at = Some(opencode::timestamp()); }
                                run.logs.push("[archive] Background session interrupted.".into());
                            }
                            Err(error) => {
                                run.logs.push(format!("[archive] Could not confirm session stopped: {error}"));
                                a.error = format!("Archived, but run {id}'s background session could not be stopped: {error}. Check your local agent session before retrying.");
                            }
                        }
                    }
                }
                a.persist_if_changed(true);
                cx.notify();
            });
        }).detach();
    }
}

#[cfg(test)]
mod tests {
    use super::ArchiveTarget;
    use crate::domain::Store;
    #[test]
    fn archive_scope_includes_descendants_and_planning_but_not_other_topics() {
        let mut store = Store::empty();
        let goal = store
            .create_research_goal("Goal".into(), "Brief".into(), 1)
            .unwrap();
        let topic = store.task_topic(goal).unwrap().id;
        let child = store
            .create_task("Child", 1, crate::domain::Stage::InProgress, Some(goal))
            .unwrap();
        let nested = store
            .create_task("Nested", 1, crate::domain::Stage::InProgress, Some(child))
            .unwrap();
        let other = store
            .create_research_goal("Other".into(), "Brief".into(), 1)
            .unwrap();
        assert!(ArchiveTarget::Task(goal).contains(&store, nested));
        assert!(ArchiveTarget::Topic(topic).contains(&store, nested));
        assert!(!ArchiveTarget::Topic(topic).contains(&store, other));
        let request = store
            .create_research_request(1, Some(topic), "Research this topic")
            .unwrap();
        store.set_topic_archived(topic, true).unwrap();
        assert!(
            store
                .prepare_request_plan(request)
                .unwrap_err()
                .contains("archived")
        );
        assert!(store.prepare_run(nested).is_err());
        assert!(store.ready_research_tasks(goal).is_err());
        store.set_topic_archived(topic, false).unwrap();
        assert!(store.goal_execution_approved(goal));
    }
}

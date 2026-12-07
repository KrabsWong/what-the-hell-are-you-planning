//! Publication UI glue. Snapshot and sync logic lives in `agent-runtime`.
pub use agent_runtime::report_publish::*;
pub use planning_core::report_publish::{Publication, PublishingConfig};

use crate::app::TaskApp;
use crate::domain::Store;
use crate::views::*;
use gpui_kit::{
    component::{Disableable, input::Input, switch::Switch},
    prelude::FluentBuilder,
    *,
};
use std::sync::mpsc;

impl TaskApp {
    pub(crate) fn enqueue_topic_notification(&mut self, topic: u64, occurrence: Option<u64>) {
        if !self.store.notification_config().enabled {
            return;
        }
        if let Some(occurrence) = occurrence {
            let automation = self
                .store
                .occurrence(occurrence)
                .map(|value| value.automation_id)
                .unwrap_or_default();
            if !self.store.automation_notification_enabled(automation) {
                return;
            }
        }
        let allow_automation = self
            .store
            .topic(topic)
            .is_some_and(|topic| topic.automation_id.is_some());
        if let Some(occurrence) = occurrence {
            let automation = self
                .store
                .occurrence(occurrence)
                .map(|value| value.automation_id)
                .unwrap_or_default();
            if !self.store.automation_publish_enabled(automation) {
                // Without a publication there is no online URL to wait for, so
                // send the answer-first summary directly instead of stranding
                // the notification job in the waiting state.
                let Some((title, markdown)) = self
                    .store
                    .topic_share_content_with_mode(topic, allow_automation)
                else {
                    return;
                };
                let summary = crate::notification::publication_summary(&markdown);
                let fingerprint = fingerprint(&self.store.report_publishing(), &title, &markdown);
                self.store.enqueue_direct_topic_notification_job(
                    topic,
                    occurrence,
                    title,
                    summary,
                    fingerprint,
                    chrono::Utc::now().timestamp(),
                );
                return;
            }
        }
        if self
            .store
            .topic_publication_blocker_with_mode(topic, allow_automation)
            .is_some()
        {
            return;
        }
        let Some((title, markdown)) = self
            .store
            .topic_share_content_with_mode(topic, allow_automation)
        else {
            return;
        };
        let fingerprint = fingerprint(&self.store.report_publishing(), &title, &markdown);
        let summary = crate::notification::publication_summary(&markdown);
        self.store.enqueue_notification_job(
            topic,
            occurrence,
            title,
            summary,
            fingerprint,
            chrono::Utc::now().timestamp(),
        );
    }

    pub(crate) fn recover_publications(&mut self) {
        self.recover_publications_filtered(false);
    }

    pub(crate) fn recover_automation_publications(&mut self) {
        self.recover_publications_filtered(true);
    }

    fn recover_publications_filtered(&mut self, automation_only: bool) {
        self.publishing_scan_requested = true;
        let ids: Vec<String> = self
            .store
            .publications()
            .iter()
            .filter(|publication| {
                (!automation_only || self.store.publication_is_automation_owned(publication))
                    && matches!(
                        publication.status.as_str(),
                        "Publishing"
                            | "Generating HTML"
                            | "Fetching repository"
                            | "Preparing report commit"
                            | "Checking outgoing history"
                            | "Pushing to GitHub"
                            | "Pushed · verifying live page"
                    )
            })
            .map(|publication| publication.id.clone())
            .collect();
        for id in ids {
            let Some(publication) = self.store.publication_mut(&id) else {
                continue;
            };
            publication.status = if publication.commit.is_some() {
                "Pushed · site access error"
            } else {
                "Interrupted"
            }
            .into();
            publication.message = if publication.commit.is_some() { "Report pushed to GitHub successfully. Page verification was interrupted. Use Check status; no new push is needed." } else { "Publishing was interrupted. Retry safely using the same report URL." }.into();
        }
    }
    pub(crate) fn refresh_publishing_inputs(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let config = &self.store.report_publishing();
        for (input, value) in self.publishing_inputs.iter().zip([
            config.repository.clone(),
            config.branch.clone(),
            config.base_url.clone(),
        ]) {
            input.update(cx, |s, cx| s.set_value(value, w, cx));
        }
        let destination = self.store.notification_config().destination.clone();
        self.notification_destination_input
            .update(cx, |s, cx| s.set_value(destination, w, cx));
    }
    fn save_publishing_settings(&mut self, cx: &mut Context<Self>) {
        let config = PublishingConfig {
            repository: self.publishing_inputs[0].read(cx).value().trim().into(),
            branch: self.publishing_inputs[1].read(cx).value().trim().into(),
            base_url: self.publishing_inputs[2]
                .read(cx)
                .value()
                .trim()
                .trim_end_matches('/')
                .into(),
            automatic: self.store.report_publishing().automatic,
        };
        if let Err(error) = validate_config(&config) {
            self.show_save_error(error, cx);
            return;
        }
        let destination = self
            .notification_destination_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if !destination.is_empty()
            && !destination
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            self.show_save_error(
                "Notification destination must use letters, digits, underscore or hyphen.",
                cx,
            );
            return;
        }
        if destination.len() > 64 {
            self.show_save_error(
                "Notification destination must be 64 characters or fewer.",
                cx,
            );
            return;
        }
        if self
            .apply_domain_command_undoable(
                crate::scoped_domain::DomainCommand::Publishing { config },
                "Report publishing settings saved",
                cx,
            )
            .is_none()
        {
            return;
        }
        let notification = crate::notification::NotificationConfig {
            enabled: self.store.notification_config().enabled,
            destination,
        };
        if self.store.notification_config() != &notification
            && self
                .apply_domain_command_undoable(
                    crate::scoped_domain::DomainCommand::Notification {
                        config: notification,
                    },
                    "Completion notification settings saved",
                    cx,
                )
                .is_none()
        {
            return;
        }
        self.publishing_scan_requested = true;
        self.start_pump(cx);
        cx.notify();
    }
    pub(crate) fn request_topic_publication(&mut self, topic: u64, cx: &mut Context<Self>) {
        if self.server_research_mode()
            && self
                .store
                .topic(topic)
                .is_some_and(|topic| !self.store.topic_is_automation_owned(topic))
        {
            let id = current_publication_index(&self.store.publications(), topic)
                .map(|index| self.store.publications()[index].id.clone());
            if let Some(id) = id {
                if let Err(error) = self.submit_server_command(
                    "Publishing the report on the central server",
                    crate::server_client::ServerCommand::Publish { publication: id },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                }
            } else {
                self.show_action_error(
                    "Publishing is managed by the central server and starts automatically when a report is ready.",
                    cx,
                );
            }
            return;
        }
        if self.publishing_job.is_some() {
            return;
        }
        let config = self.store.report_publishing().clone();
        if let Err(error) = validate_config(&config) {
            self.show_action_error(error, cx);
            return;
        }
        if let Err(error) = self.prepare_topic_publication_bodies(topic, true) {
            self.show_action_error(error, cx);
            return;
        }
        let allow_automation = self
            .store
            .topic(topic)
            .is_some_and(|topic| topic.automation_id.is_some());
        if let Some(blocker) = self
            .store
            .topic_publication_blocker_with_mode(topic, allow_automation)
        {
            self.show_action_error(blocker, cx);
            return;
        }
        let Some((title, markdown)) = self
            .store
            .topic_share_content_with_mode(topic, allow_automation)
        else {
            self.show_action_error(
                "Could not prepare the report for this period.".to_string(),
                cx,
            );
            return;
        };
        let fingerprint = fingerprint(&config, &title, &markdown);
        if let Some(index) = current_publication_index(&self.store.publications(), topic) {
            let current = self.store.publications()[index].clone();
            if current.fingerprint == fingerprint {
                if current.status == "Online" {
                    self.toast = "Published report is already current".into();
                    self.error.clear();
                    cx.notify();
                } else if current.commit.is_some() {
                    self.start_publication_mode(&current.id, true, cx);
                } else {
                    self.start_publication(&current.id, cx);
                }
                return;
            }
        }
        let id =
            match claim_publication(&mut self.store, topic, config, title, markdown, fingerprint) {
                Ok(id) => id,
                Err(error) => {
                    self.show_save_error(error, cx);
                    return;
                }
            };
        self.start_publication(&id, cx);
    }

    /// Shared by the Topic page and the automation period result dialog so a
    /// manual publish always gives visible feedback and respects state.
    pub(crate) fn perform_publication_action(
        &mut self,
        topic: u64,
        action: PublicationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PublicationAction::Publish(_) => {
                if self.publishing_job.is_some() {
                    self.toast = "A report is already being published.".into();
                    let _ = window;
                } else {
                    self.toast = "Publishing report…".into();
                    self.request_topic_publication(topic, cx);
                }
            }
            PublicationAction::Retry(id) => {
                if self.publishing_job.is_some() {
                    self.toast = "A report is already being published.".into();
                } else {
                    self.toast = "Publishing report…".into();
                    self.start_publication(&id, cx);
                }
            }
            PublicationAction::Verify(id) => {
                self.toast = "Checking the published report…".into();
                self.start_publication_mode(&id, true, cx);
            }
            PublicationAction::Open(url) => cx.open_url(&url),
        }
    }

    fn hydrate_publication_run_body(&mut self, run_id: u64, body: Option<String>) -> Result<(), String> {
        let Some(body) = body else {
            return Err(format!(
                "The saved result body for run {run_id} is missing from durable storage. Open that result to verify it, or rerun the step."
            ));
        };
        if !self.store.hydrate_run_body(run_id, body) {
            return Err(
                "The saved final report changed while it was loading. Try publishing again."
                    .into(),
            );
        }
        self.run_body_state
            .insert(run_id, crate::history_reader::BodyLoad::Loaded);
        Ok(())
    }

    fn prepare_topic_publication_bodies(
        &mut self,
        topic: u64,
        allow_remote_network: bool,
    ) -> Result<(), String> {
        let targets = self
            .store
            .topic_publication_result_run_ids(topic)
            .into_iter()
            .filter(|run_id| {
                self.store
                    .runs()
                    .iter()
                    .find(|run| run.id == *run_id)
                    .is_some_and(|run| run.output.is_empty())
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Ok(());
        }
        if let Some((path, root, incarnation)) = self.live_attach.clone() {
            let database = crate::sqlite_v4::SqliteV4::open(&path, &root, incarnation)
                .map_err(|error| format!("Could not open saved report content: {error}"))?;
            for run_id in targets {
                let body = database.body(run_id).map_err(|error| {
                    format!("Could not load saved research result {run_id}: {error}")
                })?;
                self.hydrate_publication_run_body(run_id, body)?;
            }
            return Ok(());
        }
        let Some(runtime) = self.remote_attach.clone() else {
            return Err(
                "Saved final report content is not loaded. Reopen the workspace and try again."
                    .into(),
            );
        };
        let mut local_db: Option<crate::sqlite_v4::SqliteV4> = None;
        for run_id in targets {
            let is_local_automation = self
                .store
                .runs()
                .iter()
                .find(|run| run.id == run_id)
                .is_some_and(|run| self.store.run_is_automation_owned(run));
            let body = if is_local_automation {
                let db = match local_db.as_ref() {
                    Some(db) => db,
                    None => {
                        let opened = crate::sqlite_v4::SqliteV4::open(
                            &runtime.local_automations_db,
                            &runtime.data_dir,
                            runtime.local_automations_incarnation,
                        )
                        .map_err(|error| format!("Could not open saved report content: {error}"))?;
                        local_db = Some(opened);
                        local_db.as_ref().expect("local automation db")
                    }
                };
                db.body(run_id).map_err(|error| {
                    format!("Could not load saved research result {run_id}: {error}")
                })?
            } else if allow_remote_network {
                crate::history_reader::remote_body(&runtime.api, run_id).map_err(|error| {
                    format!("Could not load saved research result {run_id}: {error}")
                })?
            } else {
                return Err(
                    "Remote report content is not loaded yet. Open the report to load it."
                        .into(),
                );
            };
            self.hydrate_publication_run_body(run_id, body)?;
        }
        Ok(())
    }
    fn start_publication(&mut self, id: &str, cx: &mut Context<Self>) {
        self.start_publication_mode(id, false, cx);
    }
    fn start_publication_mode(&mut self, id: &str, verify_only: bool, cx: &mut Context<Self>) {
        if self.server_research_mode() {
            let topic = self
                .store
                .publications()
                .iter()
                .find(|publication| publication.id == id)
                .map(|publication| publication.topic);
            if topic.is_none_or(|topic| {
                self.store
                    .topic(topic)
                    .is_some_and(|topic| !self.store.topic_is_automation_owned(topic))
            }) {
                if let Err(error) = self.submit_server_command(
                    "Publishing the report on the central server",
                    crate::server_client::ServerCommand::Publish {
                        publication: id.to_string(),
                    },
                    cx,
                ) {
                    self.error = error;
                    cx.notify();
                }
                return;
            }
        }
        if self.publishing_job.is_some() {
            return;
        }
        let Some(root) = self.workspace_root.clone() else {
            self.show_save_error("Choose a persistent workspace before publishing.", cx);
            return;
        };
        if self.storage.is_none() {
            self.show_save_error(
                "Workspace storage is unavailable. Reopen your workspace before publishing.",
                cx,
            );
            return;
        }
        let Some(p) = self.store.publication_mut(id) else {
            return;
        };
        p.status = if verify_only {
            "Pushed · verifying live page"
        } else {
            "Generating HTML"
        }
        .into();
        p.message.clear();
        let publication = p.clone();
        self.persist_if_changed(true);
        if !self.storage_error.is_empty() {
            self.show_save_error(self.storage_error.clone(), cx);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.publishing_job = Some((id.into(), rx));
        self.toast = if verify_only {
            "Checking report availability…"
        } else {
            "Publishing report · generating HTML"
        }
        .into();
        std::thread::spawn(move || {
            let outcome = if verify_only {
                verify_page(&publication, publication.commit.clone().unwrap_or_default())
            } else {
                publish(root.join("workspace/report-publishing"), publication, &tx)
            };
            let _ = tx.send(PublishEvent::Complete(outcome));
        });
        self.start_pump(cx);
        cx.notify();
    }
    pub(crate) fn poll_report_publishing(&mut self, cx: &mut Context<Self>) {
        let event = self
            .publishing_job
            .as_ref()
            .and_then(|(id, rx)| match rx.try_recv() {
                Ok(event) => Some((id.clone(), event)),
                Err(mpsc::TryRecvError::Disconnected) => Some((
                    id.clone(),
                    PublishEvent::Complete(PublishOutcome {
                        commit: None,
                        page: None,
                        error: Some("Publishing worker stopped.".into()),
                    }),
                )),
                Err(mpsc::TryRecvError::Empty) => None,
            });
        if let Some((id, event)) = event {
            if matches!(event, PublishEvent::Complete(_)) {
                self.publishing_job = None;
                self.publishing_scan_requested = true;
            }
            let mut online_publication = None;
            if let Some(p) = self.store.publication_mut(&id) {
                match event {
                    PublishEvent::Progress(stage, commit) => {
                        p.status = stage;
                        if commit.is_some() {
                            p.commit = commit;
                        }
                        p.message = if p.commit.is_some() {
                            "GitHub has received the report. Waiting for EdgeOne and checking the public page.".into()
                        } else {
                            String::new()
                        };
                    }
                    PublishEvent::Complete(outcome) => {
                        p.commit = outcome.commit.or(p.commit.take());
                        let (status, message) = match outcome.page {
                            Some(PageCheck::Online) => ("Online", String::new()),
                            Some(PageCheck::Awaiting(message)) => {
                                ("Pushed · awaiting deployment", message)
                            }
                            Some(PageCheck::AccessError(message)) => {
                                ("Pushed · site access error", message)
                            }
                            None if p.commit.is_some() => {
                                (
                                    "Pushed · site access error",
                                    format!(
                                        "Report pushed to GitHub successfully. {} Use Check status; no new push is needed.",
                                        crate::i18n::tr_string(outcome.error.unwrap_or_else(
                                            || "Page verification stopped.".into()
                                        ))
                                    ),
                                )
                            }
                            None => ("Failed", outcome.error.unwrap_or_default()),
                        };
                        p.status = status.into();
                        p.message = message;
                        if p.status == "Online" {
                            online_publication = Some(p.clone());
                        }
                    }
                }
                let status_line = format!("Report publication · {}", p.status);
                let title = p.title.trim();
                self.toast = if title.is_empty() {
                    status_line
                } else {
                    format!("{title}\n{status_line}")
                };
            }
            if let Some(publication) = online_publication {
                self.store
                    .activate_notification_jobs(&publication, chrono::Utc::now().timestamp());
            }
            self.persist_if_changed(true);
            cx.notify();
        }
        if !self.publishing_scan_requested
            || self.publishing_job.is_some()
            || !self.store.report_publishing().automatic
            || self.store.report_publishing().repository.is_empty()
            || self.workspace_root.is_none()
            || self.storage.is_none()
            || !self.storage_error.is_empty()
        {
            return;
        }
        self.publishing_scan_requested = false;
        let topics: Vec<u64> = self.store.topics().iter().map(|topic| topic.id).collect();
        for topic in topics {
            let allow_automation = self
                .store
                .topic(topic)
                .is_some_and(|topic| topic.automation_id.is_some());
            if self
                .store
                .topic_publication_blocker_with_mode(topic, allow_automation)
                .is_some()
            {
                continue;
            }
            if self.prepare_topic_publication_bodies(topic, false).is_err() {
                continue;
            }
            let Some((title, markdown)) = self
                .store
                .topic_share_content_with_mode(topic, allow_automation)
            else {
                continue;
            };
            let fingerprint = fingerprint(&self.store.report_publishing(), &title, &markdown);
            let current = current_publication_index(&self.store.publications(), topic)
                .map(|index| &self.store.publications()[index]);
            if current.is_none_or(|p| p.fingerprint != fingerprint) {
                self.request_topic_publication(topic, cx);
                return;
            }
        }
    }
    pub(crate) fn publishing_settings_panel(&self, cx: &mut Context<Self>) -> Div {
        col().gap_3()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Report publishing")))
            .child(label("Publish finished reports to a dedicated GitHub repository connected to EdgeOne.", cx))
            .child(div().font_weight(FontWeight::MEDIUM).child(selectable("Repository")))
            .child(label("GitHub repository", cx)).child(Input::new(&self.publishing_inputs[0]).id("publishing-repository"))
            .child(label("Target branch", cx)).child(Input::new(&self.publishing_inputs[1]).id("publishing-branch"))
            .child(label("Public site URL", cx)).child(Input::new(&self.publishing_inputs[2]).id("publishing-url"))
            .child(row().child(button("save-publishing", "Save publishing settings")
                .disabled(self.publishing_job.is_some())
                .on_click(cx.listener(|a, _, _, cx| a.save_publishing_settings(cx)))))
            .child(row().items_center().justify_between().gap_2().w_full().pr_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Publish completed Topics automatically")))
                .child(
                    Switch::new("automatic-publishing")
                        .checked(self.store.report_publishing().automatic)
                        .accessibility_label(crate::i18n::tr("Publish completed Topics automatically"))
                        .disabled(self.publishing_job.is_some())
                        .on_click(cx.listener(|a, enabled, _, cx| {
                            if *enabled && let Err(error) = validate_config(a.store.report_publishing()) {
                                a.show_save_error(error, cx);
                                return;
                            }
                            if a
                                .apply_domain_command_undoable(
                                    crate::scoped_domain::DomainCommand::PublishingAutomatic {
                                        automatic: *enabled,
                                    },
                                    "Automatic publishing preference saved",
                                    cx,
                                )
                                .is_none()
                            {
                                return;
                            }
                            a.publishing_scan_requested = true; a.start_pump(cx); cx.notify();
                        }))
                )
            )
            .child(label("New reports are grouped under research/ and automations/. Existing report URLs stay unchanged.", cx))
            .child(label("Keep the repository private. EdgeOne must deploy this branch.", cx))
            .child(row().items_center().justify_between().gap_2().w_full().pr_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Completion notifications")))
                .child(
                    Switch::new("completion-notifications")
                        .checked(self.store.notification_config().enabled)
                        .accessibility_label(crate::i18n::tr("Notify when a report is online"))
                        .on_click(cx.listener(|a, enabled, _, cx| {
                            let config = crate::notification::NotificationConfig {
                                enabled: *enabled,
                                destination: a.store.notification_config().destination.clone(),
                            };
                            let _ = a.apply_domain_command_undoable(
                                crate::scoped_domain::DomainCommand::Notification { config },
                                "Completion notification preference saved",
                                cx,
                            );
                            cx.notify();
                        }))
                )
            )
            .child(label("Destination override", cx)).child(Input::new(&self.notification_destination_input).id("notification-destination"))
            .child(label("Keys come from YOOOOO_NOTIFY_URL / YOOOOO_NOTIFY_HMAC_KEY or the shared client config.", cx))
            .child({
                let jobs = self.store.notification_jobs();
                let pending = jobs.iter().filter(|job| job.status == crate::notification::JOB_PENDING
                    || job.status == crate::notification::JOB_WAITING).count();
                let delivered = jobs.iter().filter(|job| job.status == crate::notification::JOB_DELIVERED).count();
                let attention = jobs.iter().filter(|job| job.status == crate::notification::JOB_FAILED
                    || job.status == crate::notification::JOB_NEEDS_REVIEW).count();
                row().items_center().justify_between().gap_2().w_full()
                    .child(label(format!("{pending} pending · {delivered} delivered · {attention} need attention"), cx))
                    .child(button("retry-notifications", "Retry failed notifications")
                        .disabled(attention == 0 || self.notification_job.is_some())
                        .on_click(cx.listener(|a, _, _, cx| {
                            let count = a.retry_failed_notifications(cx);
                            a.toast = format!("{count} notifications queued for retry");
                            cx.notify();
                        })))
            })
    }
    pub(crate) fn topic_publish_button(
        &self,
        topic: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let blocker = self.store.topic_publication_blocker(topic);
        let ready = blocker.is_none();
        let publication = current_publication_index(&self.store.publications(), topic)
            .map(|index| &self.store.publications()[index]);
        let busy = self
            .publishing_job
            .as_ref()
            .is_some_and(|(id, _)| publication.is_some_and(|p| &p.id == id));
        let body_pending = self
            .store
            .topic_publication_result_run_ids(topic)
            .iter()
            .any(|run_id| {
                self.store
                    .runs()
                    .iter()
                    .find(|run| run.id == *run_id)
                    .is_some_and(|run| run.output.is_empty())
            });
        let changed = !busy
            && ready
            && publication.is_some_and(|p| {
                body_pending
                    || self
                        .store
                        .topic_share_content(topic)
                        .is_some_and(|(title, markdown)| {
                            fingerprint(&self.store.report_publishing(), &title, &markdown)
                                != p.fingerprint
                        })
            });
        let action = publication_action(publication, changed);
        let text = if busy {
            if publication.is_some_and(|p| p.status == "Pushed · verifying live page") {
                "Checking…"
            } else {
                "Publishing…"
            }
        } else {
            action.label()
        };
        let disabled = match &action {
            PublicationAction::Open(_) => false,
            PublicationAction::Publish(_) => self.publishing_job.is_some() || !ready,
            PublicationAction::Retry(_) | PublicationAction::Verify(_) => {
                self.publishing_job.is_some()
            }
        };
        let tooltip = if !busy && self.publishing_job.is_some() && disabled {
            "Another report is currently being published.".to_string()
        } else {
            blocker.unwrap_or_else(|| action.help().into())
        };
        let control = if !busy
            && ready
            && matches!(action, PublicationAction::Publish(_) | PublicationAction::Retry(_))
        {
            primary_button("publish-topic-report", text)
        } else {
            button("publish-topic-report", text)
        };
        control
            .h(px(32.))
            .when(busy, |b| b.icon(assets::IconName::Loader))
            .loading_icon(assets::IconName::Loader)
            .loading(busy)
            .disabled(disabled)
            .tooltip(crate::i18n::tr(tooltip))
            .on_click(cx.listener(move |a, _, _, cx| match &action {
                PublicationAction::Publish(_) => a.request_topic_publication(topic, cx),
                PublicationAction::Retry(id) => a.start_publication(id, cx),
                PublicationAction::Verify(id) => a.start_publication_mode(id, true, cx),
                PublicationAction::Open(url) => cx.open_url(url),
            }))
    }

    pub(crate) fn topic_publication_panel(&self, topic: u64, cx: &mut Context<Self>) -> Div {
        let colors = crate::appearance::palette(cx);
        let mut panel = col().px_6().gap_2();
        let current = current_publication_index(&self.store.publications(), topic)
            .map(|index| self.store.publications()[index].id.clone());
        let mut history: Vec<_> = self
            .store
            .publications()
            .iter()
            .filter(|p| p.topic == topic)
            .collect();
        // The Topic's permanent URL comes first; records from the earlier
        // per-version behavior follow as history.
        history.sort_by_key(|p| Some(&p.id) != current.as_ref());
        for p in history.into_iter().take(5) {
            let url = p.url();
            let open_url = url.clone();
            let busy = self
                .publishing_job
                .as_ref()
                .is_some_and(|(id, _)| id == &p.id);
            let (status, description) = p.presentation();
            let color = if p.status == "Pushed · awaiting deployment" {
                colors.warning
            } else if busy {
                colors.accent
            } else if p.status == "Online" {
                colors.success
            } else if matches!(
                p.status.as_str(),
                "Failed" | "Interrupted" | "Pushed · site access error"
            ) {
                colors.danger
            } else {
                colors.warning
            };
            panel = panel.child(
                col()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .rounded(px(crate::appearance::GROUP_RADIUS))
                    .bg(rgb(colors.side))
                    .border_1()
                    .border_color(rgb(colors.subtle_line))
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .px_2()
                                    .py_1()
                                    .rounded(px(crate::appearance::CONTROL_RADIUS))
                                    .text_color(rgb(color))
                                    .bg(rgba((color << 8) | 20))
                                    .child(selectable(crate::i18n::tr(status.to_string()))),
                            )
                            .child(
                                row()
                                    .min_w_0()
                                    .max_w_full()
                                    .child(
                                        link_button(format!("open-report-{}", p.id), "")
                                            .icon(assets::IconName::ExternalLink)
                                            .min_w_0()
                                            .flex_1()
                                            .accessibility_label(crate::i18n::tr(format!(
                                                "Open report: {url}"
                                            )))
                                            .tooltip(url.clone())
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .underline()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .child(selectable(url.clone())),
                                            )
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.open_url(&open_url)
                                            })),
                                    )
                                    .child(
                                        crate::controls::tool_icon(
                                            format!("copy-report-{}", p.id),
                                            assets::IconName::Copy,
                                            "Copy report link",
                                        )
                                        .on_click(
                                            cx.listener(move |a, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    url.clone(),
                                                ));
                                                a.toast = "Report link copied".into();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id(format!("report-description-{}", p.id))
                            .min_h(px(20.))
                            .child(label(description.to_string(), cx))
                            .map(observed),
                    ),
            );
        }
        panel
    }
}

#[cfg(test)]
fn claim_publication_in_vec(
    publications: &mut Vec<Publication>,
    topic: u64,
    config: PublishingConfig,
    title: String,
    markdown: String,
    fingerprint: String,
) -> Result<String, String> {
    let mut store = Store::empty();
    for publication in publications.drain(..) {
        store.push_publication(publication);
    }
    let result = claim_publication(&mut store, topic, config, title, markdown, fingerprint);
    *publications = store.publications().to_vec();
    result
}

#[cfg(test)]
mod tests {
    use super::validate_config;
    use super::{PublishingConfig, fingerprint};
    use crate::domain::{Stage, Store};
    #[test]
    fn page_checks_distinguish_deployment_from_access_errors() {
        use super::{PageCheck, classify_page};
        let marker = "<!-- report-version:snapshot -->";
        assert_eq!(
            classify_page(Some(0), format!("{marker}\n200").as_bytes(), marker),
            PageCheck::Online
        );
        assert!(
            matches!(classify_page(Some(0), b"older report\n200", marker), PageCheck::Awaiting(message) if message.contains("HTTP 200") && message.contains("version"))
        );
        for code in [404, 423] {
            assert!(
                matches!(classify_page(Some(0), format!("not ready\n{code}").as_bytes(), marker), PageCheck::Awaiting(message) if message.contains(&format!("HTTP {code}")))
            );
        }
        for code in [403, 500, 545] {
            assert!(
                matches!(classify_page(Some(0), format!("{marker} private error details\n{code}").as_bytes(), marker), PageCheck::AccessError(message) if message.contains(&format!("HTTP {code}")) && message.contains("GitHub successfully") && !message.contains("private error details"))
            );
        }
        for (code, reason) in [(6, "hostname"), (28, "timed out"), (60, "certificate")] {
            assert!(
                matches!(classify_page(Some(code), format!("{marker}\n200").as_bytes(), marker), PageCheck::AccessError(message) if message.contains(reason) && message.contains(&format!("curl {code}")))
            );
        }
    }
    #[test]
    fn deployment_presentation_keeps_push_success_and_specific_error_visible() {
        use super::{Publication, PublicationAction, publication_action};
        let mut p = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "snapshot".into(),
            config: Default::default(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "Report".into(),
            status: "Pushed · awaiting deployment".into(),
            commit: Some("commit".into()),
            message: String::new(),
        };
        assert!(p.presentation().0.contains("GitHub synced"));
        assert!(p.presentation().1.contains("pushed to GitHub successfully"));
        p.status = "Pushed · site access error".into();
        p.message =
            "Report pushed to GitHub successfully. HTTP 545: EdgeOne execution error.".into();
        assert!(p.presentation().0.contains("site access error"));
        assert_eq!(p.presentation().1, p.message);
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Verify(p.id.clone())
        );
        p.status = "Pushed · verifying live page".into();
        p.message.clear();
        assert!(p.presentation().0.contains("checking page"));
        assert!(p.presentation().1.contains("no new push"));
    }
    #[test]
    fn header_action_matches_publication_state_and_current_content() {
        use super::{Publication, PublicationAction, publication_action};
        let mut p = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "snapshot".into(),
            config: Default::default(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "Report".into(),
            status: "Failed".into(),
            commit: None,
            message: String::new(),
        };
        assert_eq!(
            publication_action(None, false),
            PublicationAction::Publish(false)
        );
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Retry(p.id.clone())
        );
        p.status = "Pushed · awaiting deployment".into();
        p.commit = Some("commit".into());
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Verify(p.id.clone())
        );
        p.status = "Online".into();
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Open(p.url())
        );
        assert_eq!(
            publication_action(Some(&p), true),
            PublicationAction::Publish(true)
        );
        p.status = "Failed".into();
        assert_eq!(
            publication_action(Some(&p), false),
            PublicationAction::Verify(p.id.clone())
        );
    }
    #[test]
    fn new_content_overwrites_the_topic_url_instead_of_creating_a_new_one() {
        use super::{Publication, current_publication_index};
        let config = PublishingConfig::default();
        let first = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "first".into(),
            config: config.clone(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "First report".into(),
            status: "Online".into(),
            commit: Some("first-commit".into()),
            message: String::new(),
        };
        let mut stale = first.clone();
        stale.id = "b".repeat(32);
        stale.fingerprint = "second".into();
        stale.markdown = "Second report".into();
        let mut other_topic = first.clone();
        other_topic.id = "c".repeat(32);
        other_topic.topic = 2;
        let mut publications = vec![first.clone(), stale, other_topic];

        let id = super::claim_publication_in_vec(
            &mut publications,
            1,
            config.clone(),
            "Topic".into(),
            "Third report".into(),
            "third".into(),
        )
        .unwrap();
        assert_eq!(id, first.id);
        let current = publications.iter().find(|p| p.topic == 1).unwrap();
        assert_eq!(current.id, first.id);
        assert_eq!(current.markdown, "Third report");
        assert_eq!(current.fingerprint, "third");
        assert_eq!(current.status, "Pending");
        assert_eq!(current.commit, None);
        // Duplicate records from the old per-version URL behavior are removed;
        // other Topics keep their own publication.
        assert_eq!(publications.iter().filter(|p| p.topic == 1).count(), 1);
        assert_eq!(publications.iter().filter(|p| p.topic == 2).count(), 1);
        assert_eq!(
            current_publication_index(&publications, 1),
            Some(publications.len() - 1)
        );

        // Republishing the identical snapshot keeps the URL and its live state.
        let mut same = current.clone();
        same.status = "Online".into();
        same.commit = Some("third-commit".into());
        *publications.last_mut().unwrap() = same;
        let id = super::claim_publication_in_vec(
            &mut publications,
            1,
            config,
            "Topic".into(),
            "Third report".into(),
            "third".into(),
        )
        .unwrap();
        assert_eq!(id, first.id);
        assert_eq!(publications.last().unwrap().status, "Online");
        assert_eq!(
            publications.last().unwrap().commit.as_deref(),
            Some("third-commit")
        );
    }

    #[test]
    fn an_unpushed_earlier_record_does_not_steal_the_shared_url() {
        use super::{Publication, current_publication_index};
        let config = PublishingConfig::default();
        let failed = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "failed".into(),
            config: config.clone(),
            path_prefix: String::new(),
            title: "Topic".into(),
            markdown: "Never pushed".into(),
            status: "Failed".into(),
            commit: None,
            message: String::new(),
        };
        let mut pushed = failed.clone();
        pushed.id = "b".repeat(32);
        pushed.status = "Online".into();
        pushed.commit = Some("commit".into());
        let mut publications = vec![failed.clone(), pushed.clone()];
        assert_eq!(current_publication_index(&publications, 1), Some(1));
        let id = super::claim_publication_in_vec(
            &mut publications,
            1,
            config,
            "Topic".into(),
            "Updated".into(),
            "updated".into(),
        )
        .unwrap();
        assert_eq!(id, pushed.id);
        assert_eq!(publications.len(), 1);
        assert_ne!(publications[0].id, failed.id);
    }
    #[test]
    fn settings_reject_credentials_and_non_github_remotes() {
        for repository in [
            "https://token@github.com/a/b",
            "https://evil.com/a/b",
            "git@github.com:a/../b",
            "https://github.com/a/b?token=x",
        ] {
            assert!(
                validate_config(&PublishingConfig {
                    repository: repository.into(),
                    ..Default::default()
                })
                .is_err()
            );
        }
        assert!(
            validate_config(&PublishingConfig {
                repository: "git@github.com:owner/reports.git".into(),
                ..Default::default()
            })
            .is_ok()
        );
    }
    #[test]
    fn snapshot_identity_tracks_content_and_destination_not_toggle() {
        let mut config = PublishingConfig::default();
        let original = fingerprint(&config, "Title", "Report");
        config.automatic = true;
        assert_eq!(original, fingerprint(&config, "Title", "Report"));
        config.branch = "publish".into();
        assert_ne!(original, fingerprint(&config, "Title", "Report"));
        assert_ne!(
            original,
            fingerprint(&PublishingConfig::default(), "Title", "Updated report")
        );
    }
    #[test]
    fn empty_or_pending_topics_cannot_publish() {
        let mut store = Store::empty();
        let topic = store.create_topic(1, "Topic").unwrap();
        assert!(store.topic_share_content(topic).is_none());
        store
            .create_research_goal_in_topic("Goal".into(), "Brief".into(), 1, Some(topic))
            .unwrap();
        assert!(store.topic_share_content(topic).is_none());
    }

    #[test]
    fn only_current_complete_topic_reports_are_shared_and_snapshots_persist() {
        let mut store = Store::empty();
        store.project_at_mut(0).unwrap().directory = "/tmp".into();
        store.set_default_model("test/model".into());
        let topic = store.create_topic(1, "Research").unwrap();
        let goal = store
            .create_research_goal_in_topic("Goal".into(), "Scope".into(), 1, Some(topic))
            .unwrap();
        let ids = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analysis","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#).unwrap();
        for id in &ids {
            let mut run = store.prepare_run(*id).unwrap();
            run.status = "Succeeded".into();
            run.output = if *id == ids[2] {
                "Public final report"
            } else {
                "PRIVATE_WORKING_NOTES"
            }
            .into();
            store.push_run(run);
            store.task_mut(*id).unwrap().stage = Stage::Done;
        }
        store.sync_goal_progress(goal);
        let (title, markdown) = store.topic_share_content(topic).unwrap();
        assert!(markdown.contains("Public final report"));
        assert!(!markdown.contains("PRIVATE_WORKING_NOTES"));
        let bodies: Vec<_> = store
            .runs()
            .iter()
            .map(|run| (run.id, run.output.clone()))
            .collect();
        for (run_id, _) in &bodies {
            store.run_mut(*run_id).unwrap().output.clear();
        }
        for (run_id, _) in &bodies {
            store.mark_lazy_body(*run_id);
        }
        assert!(store.topic_publication_blocker(topic).is_none());
        assert_eq!(
            store.topic_publication_result_run_ids(topic).len(),
            bodies.len()
        );
        assert!(store.topic_share_content(topic).is_none());
        for (run_id, body) in bodies {
            assert!(store.hydrate_run_body(run_id, body));
        }
        assert!(store.topic_share_content(topic).is_some());
        store.task_mut(ids[2]).unwrap().stage = Stage::InProgress;
        store.last_run_mut().unwrap().status = "Running".into();
        assert_eq!(store.task(goal).unwrap().stage, Stage::Done);
        let blocker = store.topic_publication_blocker(topic).unwrap();
        assert!(blocker.contains("Wait for the research step"));
        assert!(blocker.contains("Current status: In progress"));
        store.task_mut(ids[2]).unwrap().stage = Stage::Done;
        store.last_run_mut().unwrap().status = "Succeeded".into();
        let config = PublishingConfig::default();
        store.push_publication(super::Publication {
            id: "a".repeat(32),
            topic,
            path_prefix: String::new(),
            fingerprint: fingerprint(&config, &title, &markdown),
            config,
            title,
            markdown,
            status: "Interrupted".into(),
            commit: None,
            message: "Retry".into(),
        });
        let restored: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert_eq!(restored.publications(), store.publications());
        store
            .task_mut(ids[0])
            .unwrap()
            .description
            .push_str(" Changed evidence");
        assert!(store.topic_share_content(topic).is_none());
        assert!(restored.topic_share_content(topic).is_some());
        let mut store = restored;
        store
            .create_research_goal_in_topic(
                "Unfinished second goal".into(),
                "Scope".into(),
                1,
                Some(topic),
            )
            .unwrap();
        assert!(store.topic_share_content(topic).is_none());
    }

    #[test]
    fn publication_urls_and_paths_follow_the_namespace_prefix() {
        use super::Publication;
        let mut publication = Publication {
            id: "a".repeat(32),
            topic: 1,
            fingerprint: "snapshot".into(),
            config: PublishingConfig::default(),
            title: "Topic".into(),
            markdown: "Report".into(),
            status: "Pending".into(),
            commit: None,
            message: String::new(),
            path_prefix: String::new(),
        };
        assert_eq!(publication.remote_dir(), publication.id);
        assert_eq!(
            publication.url(),
            format!("https://report.krabs.wang/{}/", publication.id)
        );
        publication.path_prefix = "research".into();
        assert_eq!(
            publication.remote_dir(),
            format!("research/{}", publication.id)
        );
        assert_eq!(
            publication.url(),
            format!("https://report.krabs.wang/research/{}/", publication.id)
        );
        publication.path_prefix = "automations/7/12".into();
        assert_eq!(
            publication.remote_dir(),
            format!("automations/7/12/{}", publication.id)
        );
        assert_eq!(
            publication.url(),
            format!(
                "https://report.krabs.wang/automations/7/12/{}/",
                publication.id
            )
        );
    }

    #[test]
    fn new_publications_are_grouped_by_origin_and_legacy_ones_keep_their_root() {
        use super::{claim_publication, fingerprint};
        let config = PublishingConfig::default();
        let mut store = Store::empty();
        let topic = store.create_topic(1, "Topic").unwrap();
        let title = "Topic".to_string();
        let markdown = "Report".to_string();
        let snapshot = fingerprint(&config, &title, &markdown);
        claim_publication(
            &mut store,
            topic,
            config.clone(),
            title.clone(),
            markdown.clone(),
            snapshot.clone(),
        )
        .unwrap();
        assert_eq!(store.publications()[0].path_prefix, "research");

        let next = fingerprint(&config, &title, &"Updated".to_string());
        claim_publication(
            &mut store,
            topic,
            config.clone(),
            title,
            "Updated".into(),
            next,
        )
        .unwrap();
        assert_eq!(store.publications()[0].path_prefix, "research");
        assert_eq!(
            store.publications()[0].url(),
            format!(
                "https://report.krabs.wang/research/{}/",
                store.publications()[0].id
            )
        );

        let automation_topic = store.create_topic(1, "Automation").unwrap();
        store.topic_mut(automation_topic).unwrap().automation_id = Some(42);
        claim_publication(
            &mut store,
            automation_topic,
            config,
            "Automation".into(),
            "Report".into(),
            "automation-snapshot".into(),
        )
        .unwrap();
        let automation = store
            .publications()
            .iter()
            .find(|p| p.topic == automation_topic)
            .unwrap();
        assert_eq!(automation.path_prefix, "automations/42");
        assert_eq!(
            automation.remote_dir(),
            format!("automations/42/{}", automation.id)
        );
    }
}

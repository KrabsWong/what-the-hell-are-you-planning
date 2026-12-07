//! Notification delivery glue. Shared records live in `planning-core`.
pub use agent_runtime::notification::*;
pub use planning_core::notification::{NotificationConfig, NotificationJob};
pub use planning_core::report_publish::Publication;

use crate::app::TaskApp;
use gpui_kit::Context;
use std::sync::mpsc;

impl TaskApp {
    pub(crate) fn recover_notifications(&mut self) {
        self.store
            .recover_notification_jobs(chrono::Utc::now().timestamp());
    }

    pub(crate) fn recover_automation_notifications(&mut self) {
        self.store
            .recover_automation_notification_jobs(chrono::Utc::now().timestamp());
    }

    pub(crate) fn retry_failed_notifications(&mut self, cx: &mut Context<Self>) -> usize {
        let now = chrono::Utc::now().timestamp();
        let mut retried = 0usize;
        if self.server_research_mode() {
            let research_jobs: Vec<String> = self
                .store
                .notification_jobs()
                .iter()
                .filter(|job| {
                    job.occurrence.is_none()
                        && self
                            .store
                            .topic(job.topic)
                            .is_some_and(|topic| !self.store.topic_is_automation_owned(topic))
                })
                .filter(|job| matches!(job.status.as_str(), JOB_FAILED | JOB_NEEDS_REVIEW))
                .map(|job| job.id.clone())
                .collect();
            for id in research_jobs {
                if self
                    .submit_server_command(
                        "Retrying the notification on the central server",
                        crate::server_client::ServerCommand::RetryNotification {
                            notification: id,
                        },
                        cx,
                    )
                    .is_ok()
                {
                    retried += 1;
                }
            }
        }
        for index in 0..self.store.notification_jobs().len() {
            if !matches!(
                self.store.notification_jobs()[index].status.as_str(),
                JOB_FAILED | JOB_NEEDS_REVIEW
            ) {
                continue;
            }
            if self.server_research_mode() {
                let job = &self.store.notification_jobs()[index];
                if job.occurrence.is_none()
                    && self
                        .store
                        .topic(job.topic)
                        .is_some_and(|topic| !self.store.topic_is_automation_owned(topic))
                {
                    continue;
                }
            }
            let job = self
                .store
                .notification_jobs
                .index_mut(index)
                .expect("notification job index");
            job.status = JOB_PENDING.into();
            job.last_error.clear();
            job.updated_at = now;
            retried += 1;
        }
        if retried > 0 {
            self.start_pump(cx);
        }
        retried
    }

    pub(crate) fn poll_notifications(&mut self, cx: &mut Context<Self>) {
        let event = self
            .notification_job
            .as_ref()
            .and_then(|(id, rx)| match rx.try_recv() {
                Ok(event) => Some((id.clone(), event)),
                Err(mpsc::TryRecvError::Disconnected) => Some((
                    id.clone(),
                    NotificationEvent::Complete(NotificationOutcome::failed(
                        "Notification worker stopped.",
                        0,
                    )),
                )),
                Err(mpsc::TryRecvError::Empty) => None,
            });
        if let Some((id, NotificationEvent::Complete(outcome))) = event {
            self.notification_job = None;
            if let Some(job) = self.store.notification_job_mut(&id) {
                job.attempts = job.attempts.saturating_add(1);
                job.updated_at = chrono::Utc::now().timestamp();
                job.sent_chunks = outcome.sent_chunks;
                if outcome.status == JOB_DELIVERED {
                    job.status = JOB_DELIVERED.into();
                    job.last_error.clear();
                    self.toast = format!("Notification delivered · {}", job.title);
                } else {
                    let retryable = outcome.sent_chunks == 0
                        && outcome.error.contains("HTTP 503")
                        && job.attempts < 3;
                    job.status = if retryable {
                        JOB_PENDING
                    } else if outcome.sent_chunks > 0 {
                        JOB_NEEDS_REVIEW
                    } else {
                        JOB_FAILED
                    }
                    .into();
                    job.last_error = outcome.error;
                    self.toast = format!("Notification not delivered · {}", job.status);
                }
            }
            self.persist_if_changed(true);
            cx.notify();
        }
        if self.notification_job.is_some()
            || !self.store.notification_config().enabled
            || self.live_can_accept_auxiliary().is_err()
        {
            return;
        }
        let Some(job) = self
            .store
            .notification_jobs()
            .iter()
            .find(|job| job.status == JOB_PENDING)
            .cloned()
        else {
            return;
        };
        let id = job.id.clone();
        let config = self.store.notification_config().clone();
        {
            let Some(active) = self.store.notification_job_mut(&id) else {
                return;
            };
            active.status = JOB_SENDING.into();
            active.updated_at = chrono::Utc::now().timestamp();
        }
        self.persist_if_changed(true);
        if !self.storage_error.is_empty() {
            if let Some(active) = self.store.notification_job_mut(&id) {
                active.status = JOB_PENDING.into();
            }
            cx.notify();
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.notification_job = Some((id, rx));
        std::thread::spawn(move || {
            let outcome =
                send(&job, &config).unwrap_or_else(|error| NotificationOutcome::failed(error, 0));
            let _ = tx.send(NotificationEvent::Complete(outcome));
        });
        self.start_pump(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::Store;
    use super::*;
    use crate::automation::{AutomationPolicy, AutomationShape};
    use crate::automation_schedule::{Schedule, ScheduleSpec};

    #[test]
    fn signature_matches_canonical_hmac_contract() {
        let body = b"{\"schema_version\":1}";
        assert_eq!(
            signature(
                "0123456789abcdef0123456789abcdef",
                "planning-app",
                1_700_000_000,
                "abcdef0123456789",
                body
            ),
            "8c19e0bb036cb2c54843035886d5fd35cf473bc19858c54b2a9d15466fe5571d"
        );
    }

    #[test]
    fn summary_keeps_answer_lines_and_skips_headings() {
        let markdown = "# Topic\n\n## Goal\nDirect answer.\n\nSecond line.\n\n### Sources\n\n- Source <https://example.com>";
        assert_eq!(
            publication_summary(markdown),
            "Direct answer.\nSecond line.\n- Source <https://example.com>"
        );
    }

    #[test]
    fn telegram_body_flattens_tables_and_keeps_urls() {
        let summary = "Answer first.\n| 标号 | 深圳 | 杭州 |\n|---|---|---|\n| 89号 | 7.79 | — |\n| 92号 | 8.39 | 8.34 |";
        let body = telegram_message_body(summary, "https://report.example.com/abc/");
        assert!(body.contains("Answer first."));
        assert!(body.contains("- 89号；深圳 7.79"));
        assert!(body.contains("\n- 89号；深圳 7.79\n- "));
        assert!(!body.contains('|'));
        assert!(body.contains("Online report: https://report.example.com/abc/"));
    }

    #[test]
    fn payload_does_not_repeat_title_in_body() {
        let job = NotificationJob {
            id: "job".into(),
            topic: 0,
            occurrence: Some(1),
            status: JOB_PENDING.into(),
            title: "Automation complete: Fuel".into(),
            summary: "Short answer".into(),
            fingerprint: "f".repeat(64),
            url: String::new(),
            destination: String::new(),
            attempts: 0,
            sent_chunks: 0,
            last_error: String::new(),
            created_at: 1,
            updated_at: 1,
        };
        let payload = notification_payload(&job, "telegram_default").unwrap();
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        let params = value.get("params").unwrap();
        assert_eq!(
            params.get("title").unwrap().as_str(),
            Some("✅ **Automation complete: Fuel**")
        );
        assert_eq!(params.get("body").unwrap().as_str(), Some("Short answer"));
    }

    #[test]
    fn sync_opt_out_jobs_are_sent_directly_without_a_publication() {
        let mut store = Store::empty();
        store.enqueue_direct_topic_notification_job(
            7,
            3,
            "Report".into(),
            "Answer".into(),
            "a".repeat(64),
            100,
        );
        assert_eq!(store.notification_jobs().len(), 1);
        assert_eq!(store.notification_jobs()[0].status, JOB_PENDING);
        assert_eq!(store.notification_jobs()[0].url, "");
        assert_eq!(store.notification_jobs()[0].topic, 7);
        store.enqueue_direct_topic_notification_job(
            7,
            3,
            "Report".into(),
            "Answer".into(),
            "a".repeat(64),
            101,
        );
        assert_eq!(store.notification_jobs().len(), 1);
    }

    #[test]
    fn turning_sync_off_promotes_already_waiting_summaries() {
        let mut store = Store::empty();
        store.enqueue_notification_job(
            7,
            Some(3),
            "Report".into(),
            "Answer".into(),
            "a".repeat(64),
            100,
        );
        assert_eq!(store.notification_jobs()[0].status, JOB_WAITING);
        store.promote_waiting_topic_notifications(&[7]);
        assert_eq!(store.notification_jobs()[0].status, JOB_PENDING);
        assert_eq!(store.notification_jobs()[0].url, "");
    }

    #[test]
    fn jobs_dedupe_and_activate_only_after_online() {
        let mut store = Store::empty();
        store.enqueue_notification_job(
            7,
            Some(3),
            "Report".into(),
            "Answer".into(),
            "a".repeat(64),
            100,
        );
        store.enqueue_notification_job(
            7,
            Some(3),
            "Report".into(),
            "Answer".into(),
            "a".repeat(64),
            100,
        );
        assert_eq!(store.notification_jobs().len(), 1);
        let mut publication = Publication {
            path_prefix: String::new(),
            id: "p".into(),
            topic: 7,
            fingerprint: "b".repeat(64),
            config: crate::report_publish::PublishingConfig::default(),
            title: "Report".into(),
            markdown: String::new(),
            status: "Online".into(),
            commit: Some("c".into()),
            message: String::new(),
        };
        store.activate_notification_jobs(&publication, 101);
        assert_eq!(store.notification_jobs()[0].status, JOB_WAITING);
        publication.fingerprint = "a".repeat(64);
        store.activate_notification_jobs(&publication, 102);
        assert_eq!(store.notification_jobs()[0].status, JOB_PENDING);
        assert_eq!(
            store.notification_jobs()[0].url,
            "https://report.krabs.wang/p/"
        );
    }

    #[test]
    fn direct_automation_jobs_are_pending_without_publication() {
        let mut store = Store::empty();
        let fingerprint = direct_fingerprint(12, 34, "Short answer");
        store.enqueue_direct_notification_job(
            12,
            34,
            "Automation complete: Daily check".into(),
            "Short answer".into(),
            fingerprint.clone(),
            100,
        );
        store.enqueue_direct_notification_job(
            12,
            34,
            "Automation complete: Daily check".into(),
            "Short answer".into(),
            fingerprint,
            100,
        );
        assert_eq!(store.notification_jobs().len(), 1);
        let job = &store.notification_jobs()[0];
        assert_eq!(job.topic, 0);
        assert_eq!(job.occurrence, Some(12));
        assert_eq!(job.status, JOB_PENDING);
        assert!(job.url.is_empty());
    }

    #[test]
    fn automation_notification_requires_both_switches() {
        let mut store = Store::empty();
        let project = store.projects()[0].id;
        let id = store
            .create_automation_draft(
                project,
                AutomationShape::Quick,
                "Daily check".into(),
                "Check a value".into(),
                "One answer".into(),
                Schedule {
                    spec: ScheduleSpec::Daily {
                        hour: 8,
                        minute: 30,
                    },
                    timezone: "UTC".into(),
                },
                AutomationPolicy::default(),
                None,
                100,
            )
            .unwrap();

        assert!(store.notification_config().enabled);
        assert!(!store.automation_notification_enabled(id));

        store
            .automation_mut(id)
            .unwrap()
            .policy
            .notify_on_completion = true;
        assert!(store.automation_notification_enabled(id));

        store.set_notification_config(NotificationConfig {
            enabled: false,
            destination: String::new(),
        });
        assert!(!store.automation_notification_enabled(id));
    }
}

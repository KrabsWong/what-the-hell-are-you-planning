//! Durable completion-notification records shared by the domain and delivery code.

use serde::{Deserialize, Serialize};

pub const JOB_WAITING: &str = "Waiting for publication";
pub const JOB_PENDING: &str = "Pending";
pub const JOB_SENDING: &str = "Sending";
pub const JOB_DELIVERED: &str = "Delivered";
pub const JOB_FAILED: &str = "Failed";
pub const JOB_NEEDS_REVIEW: &str = "Needs review";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotificationConfig {
    pub enabled: bool,
    #[serde(default)]
    pub destination: String,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            destination: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotificationJob {
    pub id: String,
    pub topic: u64,
    #[serde(default)]
    pub occurrence: Option<u64>,
    pub status: String,
    pub title: String,
    pub summary: String,
    pub fingerprint: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub destination: String,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub sent_chunks: u32,
    #[serde(default)]
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
}

use crate::domain::Store;
use crate::report_publish::Publication;

impl Store {
    pub fn notification_config(&self) -> &NotificationConfig {
        self.notification_config_value.get()
    }

    /// Completion messages require both the global service switch and an
    /// explicit opt-in on the automation that produced the period.
    pub fn automation_notification_enabled(&self, automation: u64) -> bool {
        self.notification_config().enabled
            && self
                .automation(automation)
                .is_some_and(|definition| definition.policy.notify_on_completion)
    }

    pub fn notification_jobs(&self) -> &[NotificationJob] {
        &self.notification_jobs
    }

    pub fn notification_job_mut(&mut self, id: &str) -> Option<&mut NotificationJob> {
        let index = self.notification_jobs.iter().position(|job| job.id == id)?;
        self.notification_jobs.index_mut(index)
    }

    pub fn replace_notification_jobs(&mut self, jobs: Vec<NotificationJob>) {
        self.notification_jobs.replace_tracked(jobs);
    }

    pub fn enqueue_notification_job(
        &mut self,
        topic: u64,
        occurrence: Option<u64>,
        title: String,
        summary: String,
        fingerprint: String,
        now: i64,
    ) {
        if !self.notification_config().enabled || summary.trim().is_empty() {
            return;
        }
        let id = format!(
            "topic-{}-{}",
            topic,
            &fingerprint[..fingerprint.len().min(16)]
        );
        if self.notification_jobs.iter().any(|job| job.id == id) {
            return;
        }
        self.notification_jobs.retain_tracked(|job| {
            job.topic != topic
                || job.fingerprint == fingerprint
                || !matches!(job.status.as_str(), JOB_WAITING | JOB_PENDING)
        });
        let cleaned_title = title.replace(['\n', '\r'], " ").trim().to_string();
        if cleaned_title.is_empty() {
            return;
        }
        self.notification_jobs.push_tracked(NotificationJob {
            id,
            topic,
            occurrence,
            status: JOB_WAITING.into(),
            title: cleaned_title,
            summary,
            fingerprint,
            url: String::new(),
            destination: self.notification_config().destination.trim().to_string(),
            attempts: 0,
            sent_chunks: 0,
            last_error: String::new(),
            created_at: now,
            updated_at: now,
        });
    }

    /// A Research automation period that opted out of GitHub sync still gets
    /// its completion summary, but has no public URL to wait for.
    pub fn enqueue_direct_topic_notification_job(
        &mut self,
        topic: u64,
        occurrence: u64,
        title: String,
        summary: String,
        fingerprint: String,
        now: i64,
    ) {
        if !self.notification_config().enabled || summary.trim().is_empty() {
            return;
        }
        let id = format!(
            "topic-direct-{topic}-{}",
            &fingerprint[..fingerprint.len().min(16)]
        );
        if self.notification_jobs.iter().any(|job| job.id == id) {
            return;
        }
        self.notification_jobs.retain_tracked(|job| {
            job.topic != topic || !matches!(job.status.as_str(), JOB_WAITING | JOB_PENDING)
        });
        let cleaned_title = title.replace(['\n', '\r'], " ").trim().to_string();
        if cleaned_title.is_empty() {
            return;
        }
        self.notification_jobs.push_tracked(NotificationJob {
            id,
            topic,
            occurrence: Some(occurrence),
            status: JOB_PENDING.into(),
            title: cleaned_title,
            summary,
            fingerprint,
            url: String::new(),
            destination: self.notification_config().destination.trim().to_string(),
            attempts: 0,
            sent_chunks: 0,
            last_error: String::new(),
            created_at: now,
            updated_at: now,
        });
    }

    /// Promote jobs that are waiting for a publication that will now never
    /// exist, so turning sync off does not strand already-enqueued summaries.
    pub fn promote_waiting_topic_notifications(&mut self, topics: &[u64]) {
        if topics.is_empty() {
            return;
        }
        for index in 0..self.notification_jobs.len() {
            let promote = {
                let job = &self.notification_jobs[index];
                topics.contains(&job.topic) && job.status == JOB_WAITING
            };
            if promote {
                let job = self
                    .notification_jobs
                    .index_mut(index)
                    .expect("notification job index was just read");
                job.status = JOB_PENDING.into();
                job.url.clear();
            }
        }
    }

    pub fn enqueue_direct_notification_job(
        &mut self,
        occurrence: u64,
        _final_run: u64,
        title: String,
        summary: String,
        fingerprint: String,
        now: i64,
    ) {
        if !self.notification_config().enabled || summary.trim().is_empty() {
            return;
        }
        let id = format!(
            "automation-{}-{}",
            occurrence,
            &fingerprint[..fingerprint.len().min(16)]
        );
        if self.notification_jobs.iter().any(|job| job.id == id) {
            return;
        }
        self.notification_jobs.retain_tracked(|job| {
            job.occurrence != Some(occurrence)
                || job.topic != 0
                || job.fingerprint == fingerprint
                || !matches!(job.status.as_str(), JOB_WAITING | JOB_PENDING)
        });
        let cleaned_title = title.replace(['\n', '\r'], " ").trim().to_string();
        if cleaned_title.is_empty() {
            return;
        }
        self.notification_jobs.push_tracked(NotificationJob {
            id,
            topic: 0,
            occurrence: Some(occurrence),
            status: JOB_PENDING.into(),
            title: cleaned_title,
            summary,
            fingerprint,
            url: String::new(),
            destination: self.notification_config().destination.trim().to_string(),
            attempts: 0,
            sent_chunks: 0,
            last_error: String::new(),
            created_at: now,
            updated_at: now,
        });
    }

    pub fn activate_notification_jobs(&mut self, publication: &Publication, now: i64) {
        if publication.status != "Online" {
            return;
        }
        for index in 0..self.notification_jobs.len() {
            let matches = {
                let job = &self.notification_jobs[index];
                job.topic == publication.topic
                    && job.fingerprint == publication.fingerprint
                    && job.status == JOB_WAITING
            };
            if matches {
                let job = self
                    .notification_jobs
                    .index_mut(index)
                    .expect("notification job index");
                job.status = JOB_PENDING.into();
                job.url = publication.url();
                job.last_error.clear();
                job.updated_at = now;
            }
        }
    }

    pub fn recover_notification_jobs(&mut self, now: i64) {
        self.recover_notification_jobs_filtered(now, false);
    }

    pub fn recover_automation_notification_jobs(&mut self, now: i64) {
        self.recover_notification_jobs_filtered(now, true);
    }

    fn recover_notification_jobs_filtered(&mut self, now: i64, automation_only: bool) {
        for index in 0..self.notification_jobs.len() {
            if automation_only
                && !self.notification_job_is_automation_owned(&self.notification_jobs[index])
            {
                continue;
            }
            if self.notification_jobs[index].status != JOB_SENDING {
                continue;
            }
            let job = self
                .notification_jobs
                .index_mut(index)
                .expect("notification job index");
            job.status = JOB_NEEDS_REVIEW.into();
            job.last_error = "The app stopped before delivery was confirmed. Review and send this notification again.".into();
            job.updated_at = now;
        }
    }
}

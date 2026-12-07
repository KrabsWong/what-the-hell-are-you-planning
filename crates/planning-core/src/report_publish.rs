//! Durable Topic publication records. Publishing itself never changes research status.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublishingConfig {
    pub repository: String,
    pub branch: String,
    pub base_url: String,
    pub automatic: bool,
}

impl Default for PublishingConfig {
    fn default() -> Self {
        Self {
            repository: String::new(),
            branch: "main".into(),
            base_url: "https://report.krabs.wang".into(),
            automatic: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Publication {
    pub id: String,
    pub topic: u64,
    pub fingerprint: String,
    pub config: PublishingConfig,
    pub title: String,
    pub markdown: String,
    pub status: String,
    pub commit: Option<String>,
    pub message: String,
    /// Repository-relative directory containing this report. Empty for legacy
    /// publications that still live at the repository root and keep their URL.
    #[serde(default)]
    pub path_prefix: String,
}

impl Publication {
    /// The single source of truth for both the written file path and the
    /// verified public URL. Keeping them derived from one function avoids a
    /// mismatch where the page is pushed to one location and checked at another.
    pub fn remote_dir(&self) -> String {
        if self.path_prefix.is_empty() {
            self.id.clone()
        } else {
            format!("{}/{}", self.path_prefix, self.id)
        }
    }

    pub fn url(&self) -> String {
        format!("{}/{}/", self.config.base_url, self.remote_dir())
    }

    pub fn presentation(&self) -> (&str, &str) {
        match self.status.as_str() {
            "Pushed · verifying live page" => (
                "GitHub synced · checking page",
                "Report pushed to GitHub successfully. Checking the public page; no new push is needed.",
            ),
            "Pushed · awaiting deployment" => (
                "GitHub synced · awaiting deployment",
                if self.message.is_empty() {
                    "Report pushed to GitHub successfully. Waiting for the public page to serve this version."
                } else {
                    &self.message
                },
            ),
            "Pushed · site access error" => (
                "GitHub synced · site access error",
                if self.message.is_empty() {
                    "Report pushed to GitHub successfully, but the public page could not be verified. Use Check status to retry without pushing again."
                } else {
                    &self.message
                },
            ),
            "Online" => ("Online", "Report is live and ready to share."),
            "Failed" | "Interrupted" => (
                &self.status,
                if self.message.is_empty() {
                    "Publishing stopped. You can retry from the button above."
                } else {
                    &self.message
                },
            ),
            _ => (
                &self.status,
                "Preparing and publishing the report. Your research results are saved.",
            ),
        }
    }
}

use crate::domain::Store;
use crate::research::ResearchKind;

impl Store {
    pub fn topic_share_content(&self, topic: u64) -> Option<(String, String)> {
        self.topic_publication_content(topic).ok()
    }

    pub fn topic_share_content_with_mode(
        &self,
        topic: u64,
        allow_automation: bool,
    ) -> Option<(String, String)> {
        self.topic_publication_content_with_mode(topic, allow_automation)
            .ok()
    }

    pub fn topic_publication_blocker(&self, topic_id: u64) -> Option<String> {
        self.topic_publication_blocker_with_mode(topic_id, false)
    }

    pub fn topic_publication_blocker_with_mode(
        &self,
        topic_id: u64,
        allow_automation: bool,
    ) -> Option<String> {
        let Some(topic) = self.topics().iter().find(|topic| topic.id == topic_id) else {
            return Some("Choose an active research topic before publishing.".into());
        };
        if topic.archived {
            return Some("Restore this topic before publishing.".into());
        }
        if topic.automation_id.is_some() && !allow_automation {
            return Some("Automation topics cannot be published from Research.".into());
        }
        if allow_automation {
            if let Some(automation) = topic.automation_id {
                if !self.automation_publish_enabled(automation) {
                    return Some("GitHub sync is off for this automation. Enable it in the automation's Settings.".into());
                }
            }
        }
        if let Some(status) = self.topic_planning_status(topic.id) {
            return Some(format!(
                "Finish topic planning before publishing. Current planning status: {status}."
            ));
        }
        let goals: Vec<_> = self
            .tasks()
            .iter()
            .filter(|task| {
                task.topic_id == Some(topic.id)
                    && task
                        .research
                        .as_ref()
                        .is_some_and(|research| research.kind == ResearchKind::Goal)
                    && !self.task_is_archived(task.id)
            })
            .collect();
        if goals.is_empty() {
            return Some("Add at least one research goal before publishing.".into());
        }
        for goal in goals {
            if goal.stage != crate::domain::Stage::Done {
                return Some(format!(
                    "Complete the research goal \"{}\" before publishing. Current status: {}.",
                    goal.title.replace(['\n', '\r'], " "),
                    goal.stage.label()
                ));
            }
            if let Some(blocker) = self.goal_publication_blocker(goal.id) {
                return Some(blocker);
            }
            let reports: Vec<_> = self
                .research_children(goal.id)
                .into_iter()
                .filter(|id| {
                    self.task(*id)
                        .and_then(|task| task.research.as_ref())
                        .is_some_and(|research| research.kind == ResearchKind::Advise)
                })
                .collect();
            if reports.is_empty() {
                return Some(format!(
                    "The research goal \"{}\" has no final report step.",
                    goal.title.replace(['\n', '\r'], " ")
                ));
            }
            for report in reports {
                if !self.publication_result_available_or_loadable(report) {
                    return Some(format!(
                        "The final report \"{}\" does not have a current saved result. Wait for its rerun to finish, or rerun the report after its inputs change.",
                        self.task(report)
                            .map(|task| task.title.replace(['\n', '\r'], " "))
                            .unwrap_or_else(|| "Final report".into())
                    ));
                }
            }
        }
        None
    }

    fn goal_publication_blocker(&self, goal_id: u64) -> Option<String> {
        let goal_title = self
            .task(goal_id)
            .map(|task| task.title.replace(['\n', '\r'], " "))
            .unwrap_or_else(|| "Research goal".into());
        if !self.has_research_plan(goal_id) {
            return Some(format!(
                "Generate and approve a research plan for \"{goal_title}\" before publishing."
            ));
        }
        for step in self.research_children(goal_id) {
            let Some(task) = self.task(step) else {
                continue;
            };
            if task.stage != crate::domain::Stage::Done {
                return Some(format!(
                    "Wait for the research step \"{}\" to finish before publishing. Current status: {}.",
                    task.title.replace(['\n', '\r'], " "),
                    task.stage.label()
                ));
            }
            if !self.publication_result_available_or_loadable(step) {
                return Some(format!(
                    "The research step \"{}\" does not have a current saved result. Rerun it after its inputs change, then publish.",
                    task.title.replace(['\n', '\r'], " ")
                ));
            }
        }
        None
    }

    fn publication_result_available_or_loadable(&self, task_id: u64) -> bool {
        self.research_result_available_or_pending(task_id)
            || self
                .runs()
                .iter()
                .rev()
                .find(|run| run.task_id == task_id && run.status != "Simulated")
                .is_some_and(|run| run.status == "Succeeded" && run.output.is_empty())
    }

    pub fn topic_publication_result_run_ids(&self, topic_id: u64) -> Vec<u64> {
        let Some(topic) = self.topics().iter().find(|topic| topic.id == topic_id) else {
            return vec![];
        };
        let mut ids = std::collections::BTreeSet::new();
        let goals = self.tasks().iter().filter(|task| {
            task.topic_id == Some(topic.id)
                && task
                    .research
                    .as_ref()
                    .is_some_and(|research| research.kind == ResearchKind::Goal)
                && !self.task_is_archived(task.id)
        });
        for goal in goals {
            for step in self.research_children(goal.id) {
                if let Some(run) = self
                    .runs()
                    .iter()
                    .rev()
                    .find(|run| run.task_id == step && run.status != "Simulated")
                    && run.status == "Succeeded"
                {
                    ids.insert(run.id);
                }
            }
        }
        ids.into_iter().collect()
    }

    pub fn topic_publication_content(&self, topic_id: u64) -> Result<(String, String), String> {
        self.topic_publication_content_with_mode(topic_id, false)
    }

    pub fn topic_publication_content_with_mode(
        &self,
        topic_id: u64,
        allow_automation: bool,
    ) -> Result<(String, String), String> {
        if let Some(blocker) = self.topic_publication_blocker_with_mode(topic_id, allow_automation)
        {
            return Err(blocker);
        }
        let topic = self
            .topics()
            .iter()
            .find(|t| t.id == topic_id)
            .ok_or("Choose an active research topic before publishing.")?;
        let goals: Vec<_> = self
            .tasks()
            .iter()
            .filter(|t| {
                t.topic_id == Some(topic.id)
                    && t.research
                        .as_ref()
                        .is_some_and(|r| r.kind == ResearchKind::Goal)
                    && !self.task_is_archived(t.id)
            })
            .collect();
        let mut markdown = String::new();
        for goal in goals {
            let reports: Vec<_> = self
                .research_children(goal.id)
                .into_iter()
                .filter(|id| {
                    self.task(*id)
                        .and_then(|t| t.research.as_ref())
                        .is_some_and(|r| r.kind == ResearchKind::Advise)
                })
                .collect();
            markdown.push_str(&format!("## {}\n\n", goal.title.replace(['\n', '\r'], " ")));
            for report in reports {
                let run = self.research_result(report).ok_or_else(|| {
                    format!(
                        "The final report \"{}\" does not have a current saved result.",
                        self.task(report)
                            .map(|task| task.title.replace(['\n', '\r'], " "))
                            .unwrap_or_else(|| "Final report".into())
                    )
                })?;
                markdown.push_str(&run.output);
                markdown.push_str(&format!(
                    "\n\n### {}\n\n",
                    crate::i18n::tr_string("Sources")
                ));
                for source in &run.sources {
                    // Titles are text, never raw HTML; the renderer handles URL policy.
                    markdown.push_str(&format!(
                        "- {}: <{}> ({})\n",
                        source.title.replace(['\n', '\r'], " "),
                        source.url,
                        source.published_at
                    ));
                }
                markdown.push('\n');
            }
        }
        Ok((topic.name.clone(), markdown))
    }
}

impl Store {
    /// GitHub sync is an explicit per-automation opt-in for Research periods.
    /// Quick periods have no Topic or report, so the shape check is defensive.
    pub fn automation_publish_enabled(&self, automation: u64) -> bool {
        self.automation(automation).is_some_and(|definition| {
            !definition.shape.is_quick() && definition.policy.sync_final_report
        })
    }
}

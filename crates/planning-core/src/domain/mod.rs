//! Persisted workspace model; subprocess execution lives in the OpenCode adapter.
use serde::{Deserialize, Serialize};

pub fn activity_event(message: &str) -> String {
    format!("{message} · {}", crate::opencode::timestamp())
}

/// Hard wall-clock limit for a single agent attempt across ordinary research,
/// automation steps, planning and report regeneration.
pub const RUN_TIMEOUT_SECONDS: i64 = 60 * 60;

/// Old versions stored a relative label without recording an event time.
/// Only creation events can recover their time from the task itself.
pub fn activity_display(event: &str, created_at: &str) -> String {
    if let Some(message) = event
        .strip_suffix(" · Just now")
        .or_else(|| event.strip_suffix(" · just now"))
    {
        let time = if message == "Task created" && !created_at.is_empty() {
            created_at
        } else {
            "Time not recorded"
        };
        return format!(
            "{} · {}",
            crate::i18n::tr_string(message),
            crate::time_display::timestamp(time)
        );
    }
    if let Some((message, time)) = event.rsplit_once(" · ") {
        return format!(
            "{} · {}",
            crate::i18n::tr_string(message),
            crate::time_display::timestamp(time)
        );
    }
    event.to_string()
}

#[path = "../fixtures.rs"]
mod fixtures;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Backlog,
    #[serde(alias = "Planned", alias = "Todo")]
    InProgress,
    Review,
    Done,
    Cancelled,
}
impl Stage {
    /// Workflow progression from planning through completion and cancellation.
    pub const WORKFLOW_ORDER: [Self; 5] = [
        Self::Backlog,
        Self::InProgress,
        Self::Review,
        Self::Cancelled,
        Self::Done,
    ];
    pub const ALL: [Self; 5] = [
        Self::Backlog,
        Self::InProgress,
        Self::Review,
        Self::Done,
        Self::Cancelled,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Backlog => "Backlog",
            Self::InProgress => "In progress",
            Self::Review => "In review",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::InProgress => "in-progress",
            Self::Review => "review",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
    fn matches(self, value: &str) -> bool {
        let value = value.to_lowercase().replace([' ', '_'], "-");
        self.key() == value
            || self.label().to_lowercase().replace(' ', "-") == value
            || matches!(
                (self, value.as_str()),
                (Self::InProgress, "doing")
                    | (Self::InProgress, "inprogress")
                    | (Self::Review, "in-review")
                    | (Self::Cancelled, "canceled")
            )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub author: String,
    pub body: String,
    pub created_at: String,
}
const LEGACY_APPROVAL_MARKER: &str = "legacy-approval-needs-migration";

/// Older workspaces used `Planned` for the approved stage now called
/// `InProgress`, and could carry removed task fields. Keep this conversion in
/// one place so JSON and SQLite readers agree on legacy history.
pub fn normalize_legacy_stage_value(value: &mut serde_json::Value) {
    if let Some(object) = value.as_object_mut() {
        if matches!(
            object.get("stage").and_then(serde_json::Value::as_str),
            Some("Planned" | "Todo")
        ) {
            object.insert("stage".into(), serde_json::Value::from("InProgress"));
        }
        object.remove("priority");
        object.remove("cycle");
        object.remove("bucket");
    }
}

fn legacy_approved_plan() -> Option<String> {
    Some(LEGACY_APPROVAL_MARKER.into())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: u64,
    #[serde(default)]
    pub created_at: String,
    /// Internal research entity owned by an automation occurrence, never a normal task.
    #[serde(default)]
    pub automation_id: Option<u64>,
    pub title: String,
    pub description: String,
    pub project_id: u64,
    #[serde(default)]
    pub topic_id: Option<u64>,
    #[serde(default = "legacy_approved_plan")]
    pub approved_plan: Option<String>,
    pub stage: Stage,
    pub labels: Vec<String>,
    pub due_date: String,
    pub parent_id: Option<u64>,
    pub comments: Vec<Comment>,
    pub activity: Vec<String>,
    pub archived: bool,
    #[serde(default)]
    pub attachments: Vec<crate::attachments::Attachment>,
    #[serde(default)]
    pub research: Option<crate::research::ResearchTask>,
}
/// User projects are the only ones shown in navigation. The automation project is
/// a generated container for automation output and is never offered as a choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    #[default]
    User,
    Automation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: u64,
    pub name: String,
    pub key: String,
    #[serde(default)]
    pub directory: String,
    #[serde(default)]
    pub research_brief: String,
    #[serde(default)]
    pub kind: ProjectKind,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Topic {
    #[serde(default)]
    pub replanned_from: Option<u64>,
    /// Result topics created for automations are excluded from normal research views.
    #[serde(default)]
    pub automation_id: Option<u64>,
    pub id: u64,
    pub project_id: u64,
    pub name: String,
    pub archived: bool,
}
impl Topic {
    pub fn display_name(&self) -> String {
        self.name.trim_start_matches('#').to_string()
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StagePolicy {
    pub stage: Stage,
    pub agent: String,
    pub model: String,
    pub prompt: String,
    pub auto_start: bool,
}
/// Immutable owner of a planning attempt. The request revision is fixed when the
/// run is prepared; a request's latest `planning_run_id` is only a display cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanningOwner {
    pub request_id: u64,
    pub revision: u32,
    #[serde(default)]
    pub automation_id: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRun {
    /// Automation occurrence that owns this run, when it is not a normal research run.
    #[serde(default)]
    pub automation_occurrence_id: Option<u64>,
    /// Immutable request/revision owner for planning attempts.
    #[serde(default)]
    pub planning_owner: Option<PlanningOwner>,
    /// Independent deadline for a post-period report regeneration attempt.
    #[serde(default)]
    pub deadline_at: Option<i64>,
    /// Automatic retries in this user-started attempt chain (initial run is zero).
    #[serde(default)]
    pub auto_retry_attempt: u8,
    #[serde(default)]
    pub retry_not_before: Option<i64>,
    /// Project planning is not a task run; legacy task_id is unused (zero) in this case.
    #[serde(default)]
    pub project_plan: Option<u64>,
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub task_title: String,
    #[serde(default)]
    pub directory: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub queued_at: String,
    /// Legacy workspace to snapshot before dispatch; cleared only after successful migration.
    #[serde(default)]
    pub workspace_source: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub task_id: u64,
    pub agent: String,
    pub model: String,
    pub stage: Stage,
    pub status: String,
    pub logs: Vec<String>,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub attachments: Vec<crate::attachments::Attachment>,
    #[serde(default)]
    pub research_kind: Option<crate::research::ResearchKind>,
    #[serde(default)]
    pub sources: Vec<crate::research::Source>,
    #[serde(default)]
    pub input_signature: String,
}
impl AgentRun {
    /// Prompt is the exact agent input, but only in-flight, retryable, resumable
    /// and report-regeneration attempts need to carry it into storage.
    pub fn retains_prompt(&self) -> bool {
        match self.status.as_str() {
            "Succeeded" => self.research_kind == Some(crate::research::ResearchKind::Advise),
            // Auto-retry clones the failed run, prompt included, but only from
            // the latest attempt and only while retries remain. Planning runs
            // are retried manually, which rebuilds their prompt.
            "Failed" => {
                self.project_plan.is_none()
                    && self.auto_retry_attempt < crate::retries::MAX_AUTO_RETRIES
            }
            "Cancelled" | "Stale" | "Blocked" | "Simulated" => false,
            _ => true,
        }
    }

    /// Storage projection shared by local SQLite and remote D1. The live
    /// in-memory run keeps its prompt until it is no longer needed.
    pub fn storage_value(&self) -> Result<serde_json::Value, String> {
        let mut value = serde_json::to_value(self).map_err(|error| error.to_string())?;
        if !self.retains_prompt()
            && let Some(object) = value.as_object_mut()
        {
            object.insert("prompt".into(), serde_json::Value::String(String::new()));
        }
        Ok(value)
    }
}
#[path = "../domain_tracked.rs"]
pub mod tracked;
pub use tracked::{TrackedList, TrackedScalar, TrackedVec};

fn automation_tracked() -> TrackedVec<crate::automation::AutomationDefinition> {
    tracked::automation_new()
}

fn occurrence_tracked() -> TrackedVec<crate::automation::AutomationOccurrence> {
    tracked::occurrence_new()
}

fn run_tracked() -> TrackedVec<AgentRun> {
    tracked::run_new()
}

fn task_tracked() -> TrackedVec<Task> {
    tracked::task_new()
}

fn project_tracked() -> TrackedVec<Project> {
    tracked::project_new()
}

fn topic_tracked() -> TrackedVec<Topic> {
    tracked::topic_new()
}

fn request_tracked() -> TrackedVec<crate::request_planning::ResearchRequest> {
    tracked::request_new()
}

fn policy_tracked() -> TrackedVec<StagePolicy> {
    tracked::policy_new()
}

fn publication_tracked() -> TrackedList<crate::report_publish::Publication> {
    TrackedList::new()
}

fn notification_job_tracked() -> TrackedList<crate::notification::NotificationJob> {
    TrackedList::new()
}

fn model_profile_tracked() -> TrackedList<crate::model_profiles::ModelProfile> {
    TrackedList::new()
}

fn default_automation_schema_version() -> TrackedScalar<u32> {
    TrackedScalar::new(crate::automation::AUTOMATION_SCHEMA_VERSION)
}

fn default_concurrent_runs() -> TrackedScalar<usize> {
    TrackedScalar::new(crate::scheduler::default_concurrent_runs())
}

fn default_concurrent_automations() -> TrackedScalar<usize> {
    TrackedScalar::new(crate::scheduler::default_concurrent_automations())
}

fn deserialize_tasks<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<Task>, D::Error> {
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let items = values
        .into_iter()
        .map(|mut value| {
            normalize_legacy_stage_value(&mut value);
            serde_json::from_value(value).map_err(serde::de::Error::custom)
        })
        .collect::<Result<Vec<Task>, D::Error>>()?;
    tracked::task_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_projects<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<Project>, D::Error> {
    let items = Vec::<Project>::deserialize(deserializer)?;
    tracked::project_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_topics<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<Topic>, D::Error> {
    let items = Vec::<Topic>::deserialize(deserializer)?;
    tracked::topic_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_requests<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<crate::request_planning::ResearchRequest>, D::Error> {
    let items = Vec::<crate::request_planning::ResearchRequest>::deserialize(deserializer)?;
    tracked::request_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_policies<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<StagePolicy>, D::Error> {
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let items = values
        .into_iter()
        .map(|mut value| {
            normalize_legacy_stage_value(&mut value);
            serde_json::from_value(value).map_err(serde::de::Error::custom)
        })
        .collect::<Result<Vec<StagePolicy>, D::Error>>()?;
    tracked::policy_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_publications<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedList<crate::report_publish::Publication>, D::Error> {
    let items = Vec::<crate::report_publish::Publication>::deserialize(deserializer)?;
    Ok(TrackedList::from_vec(items))
}

fn deserialize_notification_jobs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedList<crate::notification::NotificationJob>, D::Error> {
    let items = Vec::<crate::notification::NotificationJob>::deserialize(deserializer)?;
    Ok(TrackedList::from_vec(items))
}

fn deserialize_model_profiles<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedList<crate::model_profiles::ModelProfile>, D::Error> {
    let items = Vec::<crate::model_profiles::ModelProfile>::deserialize(deserializer)?;
    Ok(TrackedList::from_vec(items))
}

fn deserialize_automations<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<crate::automation::AutomationDefinition>, D::Error> {
    let items = Vec::<crate::automation::AutomationDefinition>::deserialize(deserializer)?;
    tracked::automation_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_occurrences<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<crate::automation::AutomationOccurrence>, D::Error> {
    let items = Vec::<crate::automation::AutomationOccurrence>::deserialize(deserializer)?;
    tracked::occurrence_from(items).map_err(serde::de::Error::custom)
}

fn deserialize_runs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<TrackedVec<AgentRun>, D::Error> {
    let values = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let items = values
        .into_iter()
        .map(|mut value| {
            normalize_legacy_stage_value(&mut value);
            serde_json::from_value(value).map_err(serde::de::Error::custom)
        })
        .collect::<Result<Vec<AgentRun>, D::Error>>()?;
    tracked::run_from(items).map_err(serde::de::Error::custom)
}

pub const REMOTE_ID_EPOCH_MS: u64 = 1_767_225_600_000;

/// Monotonic 52-bit JS-safe ID allocator for multi-device remote storage:
/// `(elapsed_sec_32 << 20) | (device_id_10 << 10) | seq_10`.
#[derive(Debug)]
pub struct RemoteIdAllocator {
    device_id: u32,
    epoch_ms: u64,
    last_slot: std::sync::atomic::AtomicU64,
}

impl PartialEq for RemoteIdAllocator {
    fn eq(&self, other: &Self) -> bool {
        self.device_id == other.device_id
            && self.epoch_ms == other.epoch_ms
            && self.last_slot.load(std::sync::atomic::Ordering::Relaxed)
                == other.last_slot.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl RemoteIdAllocator {
    fn new(device_id: u32, epoch_ms: u64, seed_slot: u64) -> Self {
        Self {
            device_id: device_id & 0x3FF,
            epoch_ms,
            last_slot: std::sync::atomic::AtomicU64::new(seed_slot),
        }
    }

    fn allocate(&self) -> Option<u64> {
        use std::sync::atomic::Ordering;
        use std::time::{SystemTime, UNIX_EPOCH};
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(self.epoch_ms);
        let elapsed_sec = (now_ms.saturating_sub(self.epoch_ms) / 1000).clamp(1, 0xFFFF_FFFF);
        let floor_slot = elapsed_sec << 10;
        loop {
            let prev = self.last_slot.load(Ordering::Relaxed);
            let next_slot = if floor_slot > prev {
                floor_slot
            } else {
                prev.checked_add(1)?
            };
            let sec = next_slot >> 10;
            if sec > 0xFFFF_FFFF {
                return None;
            }
            if self
                .last_slot
                .compare_exchange_weak(prev, next_slot, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let seq = next_slot & 0x3FF;
                let dev = u64::from(self.device_id) & 0x3FF;
                return Some((sec << 20) | (dev << 10) | seq);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Store {
    #[serde(default = "default_automation_schema_version")]
    automation_schema_version: TrackedScalar<u32>,
    #[serde(
        default = "automation_tracked",
        deserialize_with = "deserialize_automations"
    )]
    automations: TrackedVec<crate::automation::AutomationDefinition>,
    #[serde(
        default = "occurrence_tracked",
        deserialize_with = "deserialize_occurrences"
    )]
    automation_occurrences: TrackedVec<crate::automation::AutomationOccurrence>,
    #[serde(default)]
    report_publishing: TrackedScalar<crate::report_publish::PublishingConfig>,
    #[serde(default)]
    recovery_snapshot: TrackedScalar<String>,
    /// Runs whose report body exists on disk but was not hydrated at startup.
    /// This is process-local read state, never a persisted domain change.
    #[serde(skip)]
    lazy_bodies: std::collections::BTreeSet<u64>,
    #[serde(
        default = "publication_tracked",
        deserialize_with = "deserialize_publications"
    )]
    publications: TrackedList<crate::report_publish::Publication>,
    #[serde(default)]
    pub notification_config_value: TrackedScalar<crate::notification::NotificationConfig>,
    #[serde(
        default = "notification_job_tracked",
        deserialize_with = "deserialize_notification_jobs"
    )]
    pub notification_jobs: TrackedList<crate::notification::NotificationJob>,
    #[serde(default = "task_tracked", deserialize_with = "deserialize_tasks")]
    tasks: TrackedVec<Task>,
    #[serde(default = "project_tracked", deserialize_with = "deserialize_projects")]
    projects: TrackedVec<Project>,
    #[serde(default = "topic_tracked", deserialize_with = "deserialize_topics")]
    topics: TrackedVec<Topic>,
    #[serde(default = "request_tracked", deserialize_with = "deserialize_requests")]
    research_requests: TrackedVec<crate::request_planning::ResearchRequest>,
    #[serde(default = "policy_tracked", deserialize_with = "deserialize_policies")]
    policies: TrackedVec<StagePolicy>,
    #[serde(default = "run_tracked", deserialize_with = "deserialize_runs")]
    runs: TrackedVec<AgentRun>,
    next_id: TrackedScalar<u64>,
    /// Next unreserved run id. Resolution may reserve an id asynchronously.
    #[serde(default)]
    run_id_floor: TrackedScalar<u64>,
    #[serde(default)]
    opencode_path: TrackedScalar<String>,
    #[serde(default)]
    default_model: TrackedScalar<String>,
    #[serde(
        default = "model_profile_tracked",
        deserialize_with = "deserialize_model_profiles"
    )]
    model_profiles: TrackedList<crate::model_profiles::ModelProfile>,
    #[serde(default)]
    active_model_profile: TrackedScalar<Option<String>>,
    #[serde(default = "default_concurrent_runs")]
    max_concurrent_runs: TrackedScalar<usize>,
    /// Independent pool for running automation periods. Research tasks never
    /// consume these slots and automation periods never consume research slots.
    #[serde(default = "default_concurrent_automations")]
    max_concurrent_automations: TrackedScalar<usize>,
    #[serde(default)]
    research_config: TrackedScalar<crate::research::ResearchConfig>,
    #[serde(default)]
    appearance: TrackedScalar<crate::appearance::Appearance>,
    #[serde(default)]
    liquid_glass: TrackedScalar<bool>,
    #[serde(default)]
    interface_language: TrackedScalar<crate::i18n::InterfaceLanguage>,
    #[serde(default)]
    last_active_project: TrackedScalar<Option<u64>>,
    #[serde(skip)]
    remote_id_allocator: Option<std::sync::Arc<RemoteIdAllocator>>,
}

pub use crate::request_planning::ResearchRequest;

/// One staged save group and the exact dirty epoch it was drained at.
/// Retiring the group only clears tracking when no newer write arrived.
pub struct StoreDelta {
    pub changes: Vec<crate::persistence_journal::EntityChange>,
    pub metadata: Vec<crate::persistence_journal::MetadataDelta>,
    pub epoch: u64,
}

impl Store {
    // ---- Read-only access. Persistent fields are private: mutations must go
    // through the tracked methods below or a typed setter. Clean hydration is
    // restricted to `load_*`, serde and the explicit empty constructor.
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }
    /// Storage projection used by seed/migration helpers. Live runs keep their
    /// prompt; persisted terminal runs that no longer need it are compacted.
    pub fn storage_projection(&self) -> Self {
        let mut projected = self.clone();
        let mut latest_runs = std::collections::BTreeMap::new();
        for run in projected.runs() {
            if run.project_plan.is_none() {
                let latest = latest_runs.entry(run.task_id).or_insert(run.id);
                *latest = (*latest).max(run.id);
            }
        }
        let runs = projected
            .runs()
            .iter()
            .map(|run| {
                let mut run = run.clone();
                // A manual retry rebuilds the prompt from the task, and
                // auto-retry refuses anything but the latest attempt, so a
                // superseded failure has no remaining prompt reader.
                let superseded_failure = run.status == "Failed"
                    && run.project_plan.is_none()
                    && latest_runs.get(&run.task_id) != Some(&run.id);
                if superseded_failure || !run.retains_prompt() {
                    run.prompt.clear();
                }
                run
            })
            .collect();
        projected.runs.replace_tracked(runs);
        projected
    }
    pub fn topics(&self) -> &[Topic] {
        &self.topics
    }
    pub fn research_requests(&self) -> &[crate::request_planning::ResearchRequest] {
        &self.research_requests
    }
    pub fn policies(&self) -> &[StagePolicy] {
        &self.policies
    }
    pub fn publications(&self) -> &[crate::report_publish::Publication] {
        &self.publications
    }
    pub fn model_profiles(&self) -> &[crate::model_profiles::ModelProfile] {
        &self.model_profiles
    }
    pub fn next_id(&self) -> u64 {
        *self.next_id.get()
    }
    pub fn run_id_floor(&self) -> u64 {
        *self.run_id_floor.get()
    }
    pub fn opencode_path(&self) -> &String {
        self.opencode_path.get()
    }
    pub fn default_model(&self) -> &String {
        self.default_model.get()
    }
    pub fn active_model_profile(&self) -> &Option<String> {
        self.active_model_profile.get()
    }
    pub fn max_concurrent_runs(&self) -> usize {
        *self.max_concurrent_runs.get()
    }
    pub fn max_concurrent_automations(&self) -> usize {
        *self.max_concurrent_automations.get()
    }
    pub fn research_config(&self) -> &crate::research::ResearchConfig {
        self.research_config.get()
    }
    pub fn liquid_glass(&self) -> bool {
        *self.liquid_glass.get()
    }

    pub fn interface_language(&self) -> crate::i18n::InterfaceLanguage {
        *self.interface_language.get()
    }

    pub fn appearance(&self) -> crate::appearance::Appearance {
        *self.appearance.get()
    }
    pub fn last_active_project(&self) -> Option<u64> {
        *self.last_active_project.get()
    }
    pub fn automation_schema_version(&self) -> u32 {
        *self.automation_schema_version.get()
    }
    pub fn report_publishing(&self) -> &crate::report_publish::PublishingConfig {
        self.report_publishing.get()
    }
    pub fn recovery_snapshot(&self) -> &String {
        self.recovery_snapshot.get()
    }
    pub fn set_recovery_snapshot(&mut self, value: String) {
        self.recovery_snapshot.set(value);
    }

    /// Every human-facing project picker and navigation list uses this view.
    pub fn visible_projects(&self) -> impl Iterator<Item = &Project> {
        self.projects
            .iter()
            .filter(|project| project.kind == ProjectKind::User)
    }
    pub fn automation_project(&self) -> Option<&Project> {
        self.projects
            .iter()
            .find(|project| project.kind == ProjectKind::Automation)
    }

    /// Install the reserved server bucket allocator (device id 0). The central
    /// server is the only writer for Ordinary Research, so its IDs live in the
    /// dedicated `device_id = 0` bucket instead of a per-client device bucket.
    pub fn use_server_id_allocator(&mut self, epoch_ms: u64) {
        self.remote_id_allocator =
            Some(std::sync::Arc::new(RemoteIdAllocator::new(0, epoch_ms, 0)));
    }

    /// Automation output is stored under one generated project so it never mixes
    /// with manually created projects and topics.
    pub fn set_remote_device_id(&mut self, device_id: u32, epoch_ms: u64) {
        if device_id == 0 {
            self.remote_id_allocator = None;
            return;
        }
        let dev = u64::from(device_id & 0x3FF);
        let mut max_slot = 0u64;
        let scan_ids = self
            .projects
            .iter()
            .map(|p| p.id)
            .chain(self.topics.iter().map(|t| t.id))
            .chain(self.research_requests.iter().map(|r| r.id))
            .chain(self.tasks.iter().map(|t| t.id))
            .chain(self.automations.iter().map(|a| a.id))
            .chain(self.automation_occurrences.iter().map(|o| o.id))
            .chain(self.runs.iter().map(|r| r.id))
            .chain([self.next_id(), self.run_id_floor()]);
        for id in scan_ids {
            if ((id >> 10) & 0x3FF) == dev {
                let sec = id >> 20;
                if sec <= 0xFFFF_FFFF {
                    let slot = (sec << 10) | (id & 0x3FF);
                    max_slot = max_slot.max(slot);
                }
            }
        }
        self.remote_id_allocator = Some(std::sync::Arc::new(RemoteIdAllocator::new(
            device_id, epoch_ms, max_slot,
        )));
    }

    pub fn allocate_remote_id(&self) -> Option<u64> {
        self.remote_id_allocator.as_ref()?.allocate()
    }

    pub fn allocate_project_id(&self) -> Result<u64, String> {
        if let Some(id) = self.allocate_remote_id() {
            return Ok(id);
        }
        self.projects
            .iter()
            .map(|project| project.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| "No project identifiers remain.".into())
    }

    pub fn allocate_topic_id(&self) -> Result<u64, String> {
        if let Some(id) = self.allocate_remote_id() {
            return Ok(id);
        }
        self.topics
            .iter()
            .map(|topic| topic.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| "No topic identifiers remain.".into())
    }

    pub fn allocate_request_id(&self) -> Result<u64, String> {
        if let Some(id) = self.allocate_remote_id() {
            return Ok(id);
        }
        self.research_requests
            .iter()
            .map(|request| request.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| "No research request identifiers remain.".into())
    }

    pub fn next_run_id(&self) -> u64 {
        if let Some(id) = self.allocate_remote_id() {
            return id;
        }
        std::cmp::max(
            self.runs.iter().map(|run| run.id).max().unwrap_or(0) + 1,
            *self.run_id_floor.get(),
        )
    }

    pub fn ensure_automation_project(&mut self, directory: String) -> Result<u64, String> {
        if let Some(project) = self.automation_project() {
            return Ok(project.id);
        }
        let id = self.allocate_project_id()?;
        self.push_project(Project {
            id,
            name: "Automations".into(),
            key: format!("AUTO{id}"),
            directory,
            research_brief: String::new(),
            kind: ProjectKind::Automation,
        });
        Ok(id)
    }
    /// A non-empty stage override takes precedence over the workspace default.
    pub fn effective_model<'a>(&'a self, stage_override: &'a str) -> &'a str {
        if stage_override.is_empty() {
            self.default_model()
        } else {
            stage_override
        }
    }
    pub fn research_model(&self, kind: crate::research::ResearchKind) -> &str {
        let model = &self.research_config().models[kind.index()];
        if model.is_empty() && self.research_agent(kind) != self.research_config().default_agent {
            ""
        } else {
            self.effective_model(model)
        }
    }
    pub fn fallback_agent(&self) -> &str {
        &self.research_config().fallback_agent
    }
    pub fn fallback_model(&self) -> &str {
        &self.research_config().fallback_model
    }
    pub fn valid_fallback_model(&self) -> bool {
        self.valid_agent_model(self.fallback_agent(), self.fallback_model())
    }
    pub fn valid_agent_model(&self, agent: &str, model: &str) -> bool {
        match agent {
            "Codex" => crate::codex::valid_model(model),
            "OpenCode" => crate::opencode::valid_model(model),
            _ => false,
        }
    }
    pub fn research_agent(&self, kind: crate::research::ResearchKind) -> &str {
        self.research_config().agents[kind.index()]
            .as_deref()
            .unwrap_or(&self.research_config().default_agent)
    }
    pub fn agent_path(&self, agent: &str) -> &str {
        if agent == "Codex" {
            &self.research_config().codex_path
        } else {
            self.opencode_path()
        }
    }
    pub fn valid_research_model(&self, kind: crate::research::ResearchKind) -> bool {
        match self.research_agent(kind) {
            "Codex" => crate::codex::valid_model(self.research_model(kind)),
            "OpenCode" => crate::opencode::valid_model(self.research_model(kind)),
            _ => false,
        }
    }
    /// A new workspace contains configuration, never demonstration tasks or runs.
    pub fn empty() -> Self {
        let mut store = Self {
            automation_schema_version: TrackedScalar::new(
                crate::automation::AUTOMATION_SCHEMA_VERSION,
            ),
            automations: automation_tracked(),
            automation_occurrences: occurrence_tracked(),
            report_publishing: TrackedScalar::new(Default::default()),
            recovery_snapshot: TrackedScalar::new(String::new()),
            lazy_bodies: std::collections::BTreeSet::new(),
            publications: publication_tracked(),
            notification_config_value: TrackedScalar::new(Default::default()),
            notification_jobs: notification_job_tracked(),
            tasks: task_tracked(),
            projects: project_tracked(),
            topics: topic_tracked(),
            research_requests: request_tracked(),
            policies: policy_tracked(),
            runs: run_tracked(),
            next_id: TrackedScalar::new(1),
            run_id_floor: TrackedScalar::new(0),
            opencode_path: TrackedScalar::new(String::new()),
            default_model: TrackedScalar::new(String::new()),
            model_profiles: model_profile_tracked(),
            active_model_profile: TrackedScalar::new(None),
            max_concurrent_runs: TrackedScalar::new(crate::scheduler::DEFAULT_CONCURRENT_RUNS),
            max_concurrent_automations: TrackedScalar::new(
                crate::scheduler::DEFAULT_CONCURRENT_AUTOMATIONS,
            ),
            research_config: TrackedScalar::new(Default::default()),
            appearance: TrackedScalar::new(Default::default()),
            liquid_glass: TrackedScalar::new(false),
            interface_language: TrackedScalar::new(Default::default()),
            last_active_project: TrackedScalar::new(None),
            remote_id_allocator: None,
        };
        store.projects.push_tracked(Project {
            id: 1,
            name: "Workspace".into(),
            key: "TASK".into(),
            directory: String::new(),
            research_brief: String::new(),
            kind: ProjectKind::User,
        });
        store.projects.clear_dirty();
        store
    }
    /// Older workspaces acquire a topic without rewriting research content or results.
    pub fn normalize_topics(&mut self) {
        let roots: Vec<_> = self
            .tasks
            .iter()
            .filter(|t| {
                t.parent_id.is_none() && !(t.automation_id.is_some() && t.topic_id.is_none())
            })
            .map(|t| (t.id, t.project_id, t.topic_id))
            .collect();
        for (id, project, topic) in roots {
            if !self
                .topics
                .iter()
                .any(|t| Some(t.id) == topic && t.project_id == project)
            {
                if let Ok(topic) = self.create_topic(project, self.task(id).unwrap().title.clone())
                {
                    self.task_mut(id).unwrap().topic_id = Some(topic);
                }
            }
        }
        // Remove only unreferenced legacy placeholders. Never drop a populated topic.
        self.topics.retain_tracked(|topic| {
            !matches!(topic.name.as_str(), "待归类" | "未归类")
                || self.tasks.iter().any(|t| t.topic_id == Some(topic.id))
                || self
                    .research_requests
                    .iter()
                    .any(|r| r.topic_id == Some(topic.id))
        });
        // Missing fields in old files differ from explicit None in a current, unapproved plan.
        // Only migration from the old format or an unmanaged legacy Goal can establish approval.
        let goals: Vec<_> = self
            .tasks
            .iter()
            .filter_map(|t| {
                t.research
                    .as_ref()
                    .filter(|r| r.kind == crate::research::ResearchKind::Goal)
                    .map(|r| {
                        (
                            t.id,
                            !r.requires_approval,
                            t.approved_plan.as_deref() == Some(LEGACY_APPROVAL_MARKER),
                        )
                    })
            })
            .collect();
        for (id, unmanaged, legacy) in goals {
            self.task_mut(id)
                .unwrap()
                .research
                .as_mut()
                .unwrap()
                .requires_approval = true;
            if (unmanaged || legacy)
                && !matches!(
                    self.task(id).unwrap().stage,
                    Stage::Backlog | Stage::Cancelled
                )
            {
                let signature = self.goal_plan_signature(id);
                self.task_mut(id).unwrap().approved_plan = signature;
            } else if legacy {
                self.task_mut(id).unwrap().approved_plan = None;
            }
        }
        let legacy_tasks: Vec<u64> = self
            .tasks
            .iter()
            .filter(|task| task.approved_plan.as_deref() == Some(LEGACY_APPROVAL_MARKER))
            .map(|task| task.id)
            .collect();
        for id in legacy_tasks {
            if let Some(task) = self.task_mut(id) {
                task.approved_plan = None;
            }
        }
    }
    pub fn create_topic(&mut self, project: u64, name: impl Into<String>) -> Result<u64, String> {
        let name = name.into().trim().to_string();
        if name.is_empty() {
            return Err("Enter a topic name.".into());
        }
        if !self.projects.iter().any(|p| p.id == project) {
            return Err("Choose an existing project.".into());
        }
        let id = self.allocate_topic_id()?;
        self.push_topic(Topic {
            replanned_from: None,
            automation_id: None,
            id,
            project_id: project,
            name,
            archived: false,
        });
        Ok(id)
    }
    pub fn rename_topic(&mut self, id: u64, name: impl Into<String>) -> Result<(), String> {
        let name = name.into().trim().to_string();
        if name.is_empty() {
            return Err("Enter a topic name.".into());
        }
        let topic = self.topic_mut(id).ok_or("Topic not found.")?;
        topic.name = name;
        Ok(())
    }
    pub fn set_topic_archived(&mut self, id: u64, archived: bool) -> Result<(), String> {
        let topic = self.topic_mut(id).ok_or("Topic not found.")?;
        topic.archived = archived;
        Ok(())
    }
    pub fn set_goal_topic(&mut self, goal: u64, topic_id: Option<u64>) -> Result<(), String> {
        let task = self.task(goal).ok_or("Research goal not found.")?;
        if task
            .research
            .as_ref()
            .is_none_or(|r| r.kind != crate::research::ResearchKind::Goal)
        {
            return Err("Only research goals can belong to a topic.".into());
        }
        if task.archived {
            return Err("Restore the archived goal before changing its topic.".into());
        }
        if topic_id.is_none() {
            return Err("Choose a topic for this goal.".into());
        }
        if task.topic_id == topic_id {
            return Ok(());
        }
        if let Some(id) = topic_id {
            let topic = self
                .topics
                .iter()
                .find(|t| t.id == id)
                .ok_or("Topic not found.")?;
            if topic.archived || topic.project_id != task.project_id {
                return Err("Choose an active topic in the same project.".into());
            }
        }
        let task = self.task_mut(goal).unwrap();
        task.topic_id = topic_id;
        task.activity.push(activity_event("Topic changed"));
        Ok(())
    }
    pub fn set_root_topic(&mut self, id: u64, topic: u64) -> Result<(), String> {
        let task = self.task(id).ok_or("Task not found.")?;
        if task.parent_id.is_some() || task.archived {
            return Err("Choose an active root goal or task.".into());
        }
        if !self
            .topics
            .iter()
            .any(|t| t.id == topic && t.project_id == task.project_id && !t.archived)
        {
            return Err("Choose an active topic in the same project.".into());
        }
        self.task_mut(id).unwrap().topic_id = Some(topic);
        Ok(())
    }
    /// Research steps and ordinary descendants inherit their goal's topic.
    pub fn task_topic(&self, id: u64) -> Option<&Topic> {
        let mut task = self.task(id)?;
        let project = task.project_id;
        let mut visited = Vec::new();
        loop {
            if task.project_id != project || visited.contains(&task.id) {
                return None;
            }
            visited.push(task.id);
            if let Some(research) = &task.research {
                if research.kind == crate::research::ResearchKind::Goal {
                    return self.topics.iter().find(|topic| {
                        Some(topic.id) == task.topic_id && topic.project_id == project
                    });
                }
                task = self.task(research.goal_id)?;
            } else if let Some(parent) = task.parent_id {
                task = self.task(parent)?;
            } else {
                return self
                    .topics
                    .iter()
                    .find(|t| Some(t.id) == task.topic_id && t.project_id == project);
            }
        }
    }
    /// Archive visibility is inherited without changing descendants' saved flags.
    pub fn task_is_archived(&self, id: u64) -> bool {
        if self.task_topic(id).is_some_and(|topic| topic.archived) {
            return true;
        }
        let mut current = Some(id);
        let mut visited = Vec::new();
        while let Some(id) = current {
            if visited.contains(&id) {
                break;
            }
            visited.push(id);
            let Some(task) = self.task(id) else {
                break;
            };
            if task.archived {
                return true;
            }
            current = task.parent_id.or_else(|| {
                task.research
                    .as_ref()
                    .filter(|r| r.goal_id != id)
                    .map(|r| r.goal_id)
            });
        }
        false
    }
    pub fn request_is_archived(&self, request: &crate::request_planning::ResearchRequest) -> bool {
        self.topics
            .iter()
            .any(|t| Some(t.id) == request.topic_id && t.archived)
            || (!request.goal_ids.is_empty()
                && request.goal_ids.iter().all(|id| self.task_is_archived(*id)))
    }
    pub fn run_is_archived(&self, run: &AgentRun) -> bool {
        if run.project_plan.is_some() {
            self.request_for_run(run.id)
                .is_some_and(|r| self.request_is_archived(r))
        } else {
            self.task_is_archived(run.task_id)
        }
    }
    pub fn is_automation_project_id(&self, project_id: u64) -> bool {
        self.projects
            .iter()
            .any(|project| project.id == project_id && project.kind == ProjectKind::Automation)
    }
    pub fn topic_is_automation_owned(&self, topic: &Topic) -> bool {
        topic.automation_id.is_some() || self.is_automation_project_id(topic.project_id)
    }
    pub fn request_is_automation_owned(
        &self,
        request: &crate::request_planning::ResearchRequest,
    ) -> bool {
        request.automation_id.is_some() || self.is_automation_project_id(request.project_id)
    }
    pub fn task_is_automation_owned(&self, task: &Task) -> bool {
        task.automation_id.is_some() || self.is_automation_project_id(task.project_id)
    }
    pub fn publication_is_automation_owned(
        &self,
        publication: &crate::report_publish::Publication,
    ) -> bool {
        self.topics
            .iter()
            .any(|topic| topic.id == publication.topic && self.topic_is_automation_owned(topic))
    }
    pub fn notification_job_is_automation_owned(
        &self,
        job: &crate::notification::NotificationJob,
    ) -> bool {
        job.occurrence.is_some()
            || self
                .topics
                .iter()
                .any(|topic| topic.id == job.topic && self.topic_is_automation_owned(topic))
    }
    /// One ownership predicate for every result-selection surface. Automation
    /// planning attempts belong to their automation; ambiguous legacy attempts
    /// never become ordinary task results by accident.
    pub fn run_is_automation_owned(&self, run: &AgentRun) -> bool {
        if run.automation_occurrence_id.is_some() {
            return true;
        }
        if run
            .planning_owner
            .as_ref()
            .is_some_and(|owner| owner.automation_id.is_some())
        {
            return true;
        }
        if self
            .request_for_run_record(run)
            .is_some_and(|request| self.request_is_automation_owned(request))
        {
            return true;
        }
        if run
            .project_plan
            .is_some_and(|id| self.is_automation_project_id(id))
        {
            return true;
        }
        run.project_plan.is_none()
            && self
                .task(run.task_id)
                .is_some_and(|task| self.task_is_automation_owned(task))
    }
    pub fn run_is_ordinary_result(&self, run: &AgentRun) -> bool {
        !self.run_is_automation_owned(run) && !self.run_is_archived(run)
    }
    pub fn latest_ordinary_result_run(&self) -> Option<&AgentRun> {
        self.runs
            .iter()
            .rev()
            .find(|run| self.run_is_ordinary_result(run))
    }
    /// Count tasks, not attempts: current work and saved completed results.
    pub fn progress_result_task_count(&self) -> usize {
        // Preserve the original semantics exactly: a task counts when its
        // newest qualifying run is in progress OR any qualifying run has a
        // validated non-empty output. Ownership/archive lookups no longer rescan
        // the whole run history, so the same 43,200-run task stays cheap.
        let mut latest = std::collections::HashSet::new();
        let mut included = std::collections::HashSet::new();
        let mut archived_by_task = std::collections::HashMap::new();
        for run in self.runs.iter().rev().filter(|run| {
            run.project_plan.is_none()
                && !self.run_is_automation_owned(run)
                && run.research_kind != Some(crate::research::ResearchKind::Goal)
                && self.task(run.task_id).is_some()
                && !*archived_by_task
                    .entry(run.task_id)
                    .or_insert_with(|| self.task_is_archived(run.task_id))
        }) {
            let is_latest = latest.insert(run.task_id);
            let in_progress = is_latest
                && matches!(
                    run.status.as_str(),
                    "Queued" | "Running" | "Recovering" | "Cancelling"
                );
            let has_result = run.status == "Succeeded" && !run.output.trim().is_empty();
            if in_progress || has_result {
                included.insert(run.task_id);
            }
        }
        included.len()
    }
    pub fn task(&self, id: u64) -> Option<&Task> {
        self.tasks
            .get_by_key(crate::persistence_journal::EntityKey::Task(id))
    }
    pub fn task_mut(&mut self, id: u64) -> Option<&mut Task> {
        self.tasks
            .tracked_mut(crate::persistence_journal::EntityKey::Task(id))
    }

    /// O(1) task mutation for bounded commands that already built an id→index
    /// map in one pass. Used by scoped Undo so K deltas never rescan T tasks.
    pub fn task_at_index_mut(&mut self, index: usize) -> Option<&mut Task> {
        let id = self.tasks.get(index)?.id;
        self.tasks
            .tracked_mut_index(index, crate::persistence_journal::EntityKey::Task(id))
    }
    pub fn task_at_mut(&mut self, index: usize) -> Option<&mut Task> {
        let id = self.tasks.get(index)?.id;
        self.task_mut(id)
    }
    pub fn project_at_mut(&mut self, index: usize) -> Option<&mut Project> {
        let id = self.projects.get(index)?.id;
        self.project_mut(id)
    }
    pub fn request_at_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut crate::request_planning::ResearchRequest> {
        let id = self.research_requests.get(index)?.id;
        self.request_mut(id)
    }
    pub fn clear_projects(&mut self) {
        self.projects.clear_tracked();
    }
    pub fn clear_topics(&mut self) {
        self.topics.clear_tracked();
    }
    pub fn retain_tasks(&mut self, keep: impl FnMut(&Task) -> bool) {
        self.tasks.retain_tracked(keep);
    }
    pub fn reverse_tasks(&mut self) {
        self.tasks.reverse_tracked();
    }
    pub fn swap_tasks(&mut self, first: usize, second: usize) -> bool {
        self.tasks.swap_tracked(first, second)
    }
    pub fn push_task(&mut self, task: Task) {
        self.tasks.push_tracked(task);
    }
    pub fn remove_task(&mut self, id: u64) -> Option<Task> {
        self.tasks
            .remove_tracked(crate::persistence_journal::EntityKey::Task(id))
    }
    pub fn replace_tasks(&mut self, tasks: Vec<Task>) {
        self.tasks.replace_tracked(tasks);
    }
    pub fn load_tasks(&mut self, tasks: Vec<Task>) -> Result<(), String> {
        self.tasks = tracked::task_from(tasks)?;
        Ok(())
    }

    pub fn project(&self, id: u64) -> Option<&Project> {
        self.projects
            .get_by_key(crate::persistence_journal::EntityKey::Project(id))
    }
    pub fn project_mut(&mut self, id: u64) -> Option<&mut Project> {
        self.projects
            .tracked_mut(crate::persistence_journal::EntityKey::Project(id))
    }

    pub fn project_at_index_mut(&mut self, index: usize) -> Option<&mut Project> {
        let id = self.projects.get(index)?.id;
        self.projects
            .tracked_mut_index(index, crate::persistence_journal::EntityKey::Project(id))
    }
    pub fn push_project(&mut self, project: Project) {
        self.projects.push_tracked(project);
    }
    pub fn remove_project(&mut self, id: u64) -> Option<Project> {
        self.projects
            .remove_tracked(crate::persistence_journal::EntityKey::Project(id))
    }
    pub fn retain_projects(&mut self, keep: impl FnMut(&Project) -> bool) {
        self.projects.retain_tracked(keep);
    }
    pub fn replace_projects(&mut self, projects: Vec<Project>) {
        self.projects.replace_tracked(projects);
    }
    pub fn load_projects(&mut self, projects: Vec<Project>) -> Result<(), String> {
        self.projects = tracked::project_from(projects)?;
        Ok(())
    }

    pub fn topic(&self, id: u64) -> Option<&Topic> {
        self.topics
            .get_by_key(crate::persistence_journal::EntityKey::Topic(id))
    }

    pub fn run(&self, id: u64) -> Option<&AgentRun> {
        self.runs
            .get_by_key(crate::persistence_journal::EntityKey::Run(id))
    }
    pub fn topic_mut(&mut self, id: u64) -> Option<&mut Topic> {
        self.topics
            .tracked_mut(crate::persistence_journal::EntityKey::Topic(id))
    }

    pub fn topic_at_index_mut(&mut self, index: usize) -> Option<&mut Topic> {
        let id = self.topics.get(index)?.id;
        self.topics
            .tracked_mut_index(index, crate::persistence_journal::EntityKey::Topic(id))
    }
    pub fn push_topic(&mut self, topic: Topic) {
        self.topics.push_tracked(topic);
    }
    pub fn remove_topic(&mut self, id: u64) -> Option<Topic> {
        self.topics
            .remove_tracked(crate::persistence_journal::EntityKey::Topic(id))
    }
    pub fn replace_topics(&mut self, topics: Vec<Topic>) {
        self.topics.replace_tracked(topics);
    }

    pub fn request_mut(
        &mut self,
        id: u64,
    ) -> Option<&mut crate::request_planning::ResearchRequest> {
        self.research_requests
            .tracked_mut(crate::persistence_journal::EntityKey::ResearchRequest(id))
    }

    pub fn request_at_index_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut crate::request_planning::ResearchRequest> {
        let id = self.research_requests.get(index)?.id;
        self.research_requests.tracked_mut_index(
            index,
            crate::persistence_journal::EntityKey::ResearchRequest(id),
        )
    }
    pub fn push_request(&mut self, request: crate::request_planning::ResearchRequest) {
        self.research_requests.push_tracked(request);
    }
    pub fn remove_request(&mut self, id: u64) -> Option<crate::request_planning::ResearchRequest> {
        self.research_requests
            .remove_tracked(crate::persistence_journal::EntityKey::ResearchRequest(id))
    }
    pub fn retain_requests(
        &mut self,
        keep: impl FnMut(&crate::request_planning::ResearchRequest) -> bool,
    ) {
        self.research_requests.retain_tracked(keep);
    }
    pub fn replace_requests(&mut self, requests: Vec<crate::request_planning::ResearchRequest>) {
        self.research_requests.replace_tracked(requests);
    }

    pub fn policy(&self, stage: Stage) -> Option<&StagePolicy> {
        self.policies.iter().find(|policy| policy.stage == stage)
    }
    pub fn replace_policy(&mut self, policy: StagePolicy) {
        if let Some(slot) = self.policy_mut(policy.stage) {
            *slot = policy;
        } else {
            self.push_policy(policy);
        }
    }
    pub fn policy_mut(&mut self, stage: Stage) -> Option<&mut StagePolicy> {
        self.policies
            .tracked_mut(crate::persistence_journal::EntityKey::policy(stage))
    }
    pub fn push_policy(&mut self, policy: StagePolicy) {
        self.policies.push_tracked(policy);
    }
    pub fn replace_policies(&mut self, policies: Vec<StagePolicy>) {
        self.policies.replace_tracked(policies);
    }
    pub fn load_policies(&mut self, policies: Vec<StagePolicy>) -> Result<(), String> {
        let mut merged: Vec<StagePolicy> = Vec::new();
        for policy in policies {
            if let Some(existing) = merged.iter_mut().find(|item| item.stage == policy.stage) {
                if existing.model.is_empty() && !policy.model.is_empty() {
                    existing.model = policy.model;
                }
                if existing.prompt.is_empty() && !policy.prompt.is_empty() {
                    existing.prompt = policy.prompt;
                }
                existing.agent = policy.agent;
                existing.auto_start |= policy.auto_start;
                continue;
            }
            merged.push(policy);
        }
        self.policies = tracked::policy_from(merged)?;
        Ok(())
    }

    pub fn occurrence(&self, id: u64) -> Option<&crate::automation::AutomationOccurrence> {
        self.automation_occurrences
            .iter()
            .find(|occurrence| occurrence.id == id)
    }

    pub fn automation_mut(
        &mut self,
        id: u64,
    ) -> Option<&mut crate::automation::AutomationDefinition> {
        self.automations
            .tracked_mut(crate::persistence_journal::EntityKey::Automation(id))
    }

    pub fn occurrence_mut(
        &mut self,
        id: u64,
    ) -> Option<&mut crate::automation::AutomationOccurrence> {
        self.automation_occurrences
            .tracked_mut(crate::persistence_journal::EntityKey::Occurrence(id))
    }

    pub fn push_automation(&mut self, definition: crate::automation::AutomationDefinition) {
        self.automations.push_tracked(definition);
    }

    pub fn push_occurrence(&mut self, occurrence: crate::automation::AutomationOccurrence) {
        self.automation_occurrences.push_tracked(occurrence);
    }

    pub fn pop_occurrence(&mut self) -> Option<crate::automation::AutomationOccurrence> {
        self.automation_occurrences.pop_tracked()
    }

    pub fn run_at_mut(&mut self, index: usize) -> Option<&mut AgentRun> {
        let id = self.runs.get(index)?.id;
        self.runs
            .tracked_mut(crate::persistence_journal::EntityKey::Run(id))
    }

    /// O(1) run mutation when the caller already holds an id→index map built in
    /// a single history pass. Used by bounded topic/project commands so the
    /// main thread does not rescan a large run history per affected run.
    pub fn run_at_index_mut(&mut self, index: usize) -> Option<&mut AgentRun> {
        let id = self.runs.get(index)?.id;
        self.runs
            .tracked_mut_index(index, crate::persistence_journal::EntityKey::Run(id))
    }

    pub fn automation_at_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut crate::automation::AutomationDefinition> {
        let id = self.automations.get(index)?.id;
        self.automations
            .tracked_mut(crate::persistence_journal::EntityKey::Automation(id))
    }

    pub fn occurrence_at_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut crate::automation::AutomationOccurrence> {
        let id = self.automation_occurrences.get(index)?.id;
        self.automation_occurrences
            .tracked_mut(crate::persistence_journal::EntityKey::Occurrence(id))
    }

    pub fn extend_runs(&mut self, runs: impl IntoIterator<Item = AgentRun>) {
        for run in runs {
            self.push_run(run);
        }
    }

    pub fn insert_run(&mut self, index: usize, run: AgentRun) {
        self.runs.insert_tracked(index, run);
    }

    pub fn push_run(&mut self, run: AgentRun) {
        // Retrying a failed attempt is only possible while it is the latest
        // non-planning run for the task. Once a newer attempt exists, the old
        // prompt has no reader: manual retries rebuild it and auto-retry
        // rejects superseded runs.
        if run.project_plan.is_none() {
            let superseded: Vec<u64> = self
                .runs
                .iter()
                .filter(|existing| {
                    existing.task_id == run.task_id
                        && existing.id < run.id
                        && existing.project_plan.is_none()
                        && existing.status == "Failed"
                        && !existing.prompt.is_empty()
                })
                .map(|existing| existing.id)
                .collect();
            for id in superseded {
                if let Some(existing) = self.run_mut(id) {
                    existing.prompt.clear();
                }
            }
        }
        self.runs.push_tracked(run);
    }

    pub fn pop_run(&mut self) -> Option<AgentRun> {
        self.runs.pop_tracked()
    }

    pub fn last_run_mut(&mut self) -> Option<&mut AgentRun> {
        let index = self.runs.len().checked_sub(1)?;
        self.run_at_mut(index)
    }

    pub fn run_mut(&mut self, id: u64) -> Option<&mut AgentRun> {
        self.runs
            .tracked_mut(crate::persistence_journal::EntityKey::Run(id))
    }

    /// Reserve one run id for an asynchronous admission. The reservation is
    /// persisted with the workspace so a concurrent create/run cannot reuse it.
    pub fn allocate_run_id(&mut self) -> Option<u64> {
        if let Some(id) = self.allocate_remote_id() {
            self.set_run_id_floor(self.run_id_floor().max(id.checked_add(1)?));
            return Some(id);
        }
        let max = self.runs.iter().map(|run| run.id).max().unwrap_or(0);
        let next = max.checked_add(1)?.max(*self.run_id_floor.get());
        self.set_run_id_floor(next.checked_add(1)?);
        Some(next)
    }

    pub fn remove_automation(
        &mut self,
        id: u64,
    ) -> Option<crate::automation::AutomationDefinition> {
        self.automations
            .remove_tracked(crate::persistence_journal::EntityKey::Automation(id))
    }

    pub fn remove_occurrence(
        &mut self,
        id: u64,
    ) -> Option<crate::automation::AutomationOccurrence> {
        self.automation_occurrences
            .remove_tracked(crate::persistence_journal::EntityKey::Occurrence(id))
    }

    pub fn remove_run(&mut self, id: u64) -> Option<AgentRun> {
        self.lazy_bodies.remove(&id);
        self.runs
            .remove_tracked(crate::persistence_journal::EntityKey::Run(id))
    }

    pub fn retain_automations(
        &mut self,
        keep: impl FnMut(&crate::automation::AutomationDefinition) -> bool,
    ) {
        self.automations.retain_tracked(keep);
    }

    pub fn retain_occurrences(
        &mut self,
        keep: impl FnMut(&crate::automation::AutomationOccurrence) -> bool,
    ) {
        self.automation_occurrences.retain_tracked(keep);
    }

    pub fn retain_runs(&mut self, keep: impl FnMut(&AgentRun) -> bool) {
        self.runs.retain_tracked(keep);
    }

    pub fn clear_occurrences(&mut self) {
        self.automation_occurrences.clear_tracked();
    }

    pub fn clear_runs(&mut self) {
        self.runs.clear_tracked();
    }

    pub fn has_tracked_changes(&self) -> bool {
        self.automations.is_dirty()
            || self.automation_occurrences.is_dirty()
            || self.runs.is_dirty()
            || self.tasks.is_dirty()
            || self.projects.is_dirty()
            || self.topics.is_dirty()
            || self.research_requests.is_dirty()
            || self.policies.is_dirty()
            || self.publications.is_dirty()
            || self.model_profiles.is_dirty()
            || self.has_metadata_changes()
    }

    /// Read-only per-collection snapshot for diagnostics and tests. It never
    /// clears pending intent, so a failed later collection cannot hide or drop
    /// earlier payloads.
    pub fn pending_tracked_snapshot(
        &self,
    ) -> [Result<Vec<crate::persistence_journal::EntityChange>, String>; 3] {
        [
            self.automations.pending_changes(),
            self.automation_occurrences.pending_changes(),
            self.runs.pending_changes(),
        ]
    }

    /// Every pending entity change, in stable collection order. Building this
    /// never clears intent and never clones a whole collection.
    pub fn pending_entity_changes(
        &self,
    ) -> Result<Vec<crate::persistence_journal::EntityChange>, String> {
        let mut changes = Vec::new();
        changes.extend(self.tasks.pending_changes()?);
        changes.extend(self.projects.pending_changes()?);
        changes.extend(self.topics.pending_changes()?);
        changes.extend(self.research_requests.pending_changes()?);
        changes.extend(self.policies.pending_changes()?);
        changes.extend(self.runs.pending_changes()?);
        changes.extend(self.automations.pending_changes()?);
        changes.extend(self.automation_occurrences.pending_changes()?);
        Ok(changes)
    }

    /// Test-only convenience drain. Production uses `drain_store_delta` plus
    /// epoch retirement so a newer write is never cleared by an older ack.
    #[cfg(test)]
    pub fn drain_tracked_changes(
        &mut self,
    ) -> Result<Vec<crate::persistence_journal::EntityChange>, String> {
        let changes = self.pending_entity_changes()?;
        self.tasks.clear_dirty();
        self.projects.clear_dirty();
        self.topics.clear_dirty();
        self.research_requests.clear_dirty();
        self.policies.clear_dirty();
        self.runs.clear_dirty();
        self.automations.clear_dirty();
        self.automation_occurrences.clear_dirty();
        Ok(changes)
    }

    /// Pending typed metadata deltas for every tracked scalar/config field.
    /// The caller stages them in the same ordered group as entity changes.
    pub fn pending_metadata_deltas(&self) -> Vec<crate::persistence_journal::MetadataDelta> {
        use crate::persistence_journal::MetadataDelta;
        let mut deltas = Vec::new();
        if self.next_id.is_dirty() {
            deltas.push(MetadataDelta::NextId(*self.next_id.get()));
        }
        if self.run_id_floor.is_dirty() {
            deltas.push(MetadataDelta::RunIdFloor(*self.run_id_floor.get()));
        }
        if self.default_model.is_dirty() {
            deltas.push(MetadataDelta::DefaultModel(
                self.default_model.get().clone(),
            ));
        }
        if self.opencode_path.is_dirty() {
            deltas.push(MetadataDelta::OpenCodePath(
                self.opencode_path.get().clone(),
            ));
        }
        if self.liquid_glass.is_dirty() {
            deltas.push(MetadataDelta::LiquidGlass(*self.liquid_glass.get()));
        }
        if self.interface_language.is_dirty() {
            deltas.push(MetadataDelta::InterfaceLanguage(
                *self.interface_language.get(),
            ));
        }
        if self.appearance.is_dirty() {
            deltas.push(MetadataDelta::Appearance(*self.appearance.get()));
        }
        if self.last_active_project.is_dirty() {
            deltas.push(MetadataDelta::LastActiveProject(
                *self.last_active_project.get(),
            ));
        }
        if self.automation_schema_version.is_dirty() {
            deltas.push(MetadataDelta::AutomationSchemaVersion(
                *self.automation_schema_version.get(),
            ));
        }
        if self.max_concurrent_runs.is_dirty() {
            deltas.push(MetadataDelta::MaxConcurrentRuns(
                *self.max_concurrent_runs.get(),
            ));
        }
        if self.max_concurrent_automations.is_dirty() {
            deltas.push(MetadataDelta::MaxConcurrentAutomations(
                *self.max_concurrent_automations.get(),
            ));
        }
        if self.research_config.is_dirty() {
            deltas.push(MetadataDelta::ResearchConfig(
                self.research_config.get().clone(),
            ));
        }
        if self.model_profiles.is_dirty() {
            deltas.push(MetadataDelta::ModelProfiles(self.model_profiles.to_vec()));
        }
        if self.active_model_profile.is_dirty() {
            deltas.push(MetadataDelta::ActiveModelProfile(
                self.active_model_profile.get().clone(),
            ));
        }
        if self.publications.is_dirty() {
            deltas.push(MetadataDelta::Publications(self.publications.to_vec()));
        }
        if self.notification_config_value.is_dirty() {
            deltas.push(MetadataDelta::NotificationConfig(
                self.notification_config_value.get().clone(),
            ));
        }
        if self.notification_jobs.is_dirty() {
            deltas.push(MetadataDelta::NotificationJobs(
                self.notification_jobs.to_vec(),
            ));
        }
        if self.report_publishing.is_dirty() {
            deltas.push(MetadataDelta::PublishingConfig(
                self.report_publishing.get().clone(),
            ));
        }
        if self.recovery_snapshot.is_dirty() {
            deltas.push(MetadataDelta::RecoverySnapshot(
                self.recovery_snapshot.get().clone(),
            ));
        }
        deltas
    }

    /// Apply one typed journal change to a durable-base replica. Used by the
    /// persistence worker; never for UI dirty discovery.
    pub fn apply_entity_change(&mut self, change: &crate::persistence_journal::EntityChange) {
        use crate::persistence_journal::{EntityChange, EntityKey, EntityPayload};
        match change {
            EntityChange::Delete(key) => match key {
                EntityKey::Task(id) => {
                    self.remove_task(*id);
                }
                EntityKey::Project(id) => {
                    self.remove_project(*id);
                }
                EntityKey::Topic(id) => {
                    self.remove_topic(*id);
                }
                EntityKey::ResearchRequest(id) => {
                    self.remove_request(*id);
                }
                EntityKey::Run(id) => {
                    self.remove_run(*id);
                }
                EntityKey::Policy(stage) => {
                    self.policies
                        .remove_tracked(crate::persistence_journal::EntityKey::Policy(*stage));
                }
                EntityKey::Automation(id) => {
                    self.remove_automation(*id);
                }
                EntityKey::Occurrence(id) => {
                    self.remove_occurrence(*id);
                }
            },
            EntityChange::PlanRequestMapping {
                request_id,
                revision,
                run_id,
            } => {
                let owner_valid = self.runs().iter().any(|run| {
                    run.id == *run_id
                        && run.planning_owner.as_ref().is_some_and(|owner| {
                            owner.request_id == *request_id && owner.revision == *revision
                        })
                });
                if owner_valid
                    && let Some(request) = self.request_mut(*request_id)
                    && request.revision == *revision
                    && request
                        .planning_run_id
                        .is_none_or(|current| *run_id >= current)
                {
                    request.planning_run_id = Some(*run_id);
                }
            }
            EntityChange::EnsureResearchRequest(request) => {
                match self
                    .research_requests()
                    .iter()
                    .find(|existing| existing.id == request.id)
                {
                    None => self.push_request(request.clone()),
                    Some(existing) if existing.revision < request.revision => {
                        if let Some(slot) = self.request_mut(request.id) {
                            *slot = request.clone();
                        }
                    }
                    Some(_) => {}
                }
            }
            EntityChange::Upsert(payload) => match payload {
                EntityPayload::Task(value) => {
                    if let Some(slot) = self.task_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_task(value.clone());
                    }
                }
                EntityPayload::Project(value) => {
                    if let Some(slot) = self.project_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_project(value.clone());
                    }
                }
                EntityPayload::Topic(value) => {
                    if let Some(slot) = self.topic_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_topic(value.clone());
                    }
                }
                EntityPayload::ResearchRequest(value) => {
                    if let Some(slot) = self.request_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_request(value.clone());
                    }
                }
                EntityPayload::Run(value) => {
                    if let Some(slot) = self.run_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_run(value.clone());
                    }
                }
                EntityPayload::Policy(value) => {
                    if self.policy(value.stage).is_some() {
                        self.replace_policy(value.clone());
                    } else {
                        self.push_policy(value.clone());
                    }
                }
                EntityPayload::Automation(value) => {
                    if let Some(slot) = self.automation_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_automation(value.clone());
                    }
                }
                EntityPayload::Occurrence(value) => {
                    if let Some(slot) = self.occurrence_mut(value.id) {
                        *slot = value.clone();
                    } else {
                        self.push_occurrence(value.clone());
                    }
                }
            },
        }
    }

    /// Merge one journal group into the live store while preserving mutation
    /// tracking. The form/command path applies the exact typed delta it already
    /// validated, then drains the live dirty set and submits that snapshot. An
    /// acknowledgement retires only the drained epoch, so a later edit in the
    /// same field is never cleared by this write.
    pub fn apply_live_journal_group(
        &mut self,
        changes: &[crate::persistence_journal::EntityChange],
        metadata: &[crate::persistence_journal::MetadataDelta],
    ) {
        for change in changes {
            self.apply_entity_change(change);
        }
        for delta in metadata {
            self.apply_live_metadata_delta(delta.clone());
        }
    }

    /// Tracked metadata write. Unlike `apply_loaded_metadata`, this marks the
    /// field dirty so the merged value is part of the next staged group.
    pub fn apply_live_metadata_delta(&mut self, delta: crate::persistence_journal::MetadataDelta) {
        use crate::persistence_journal::MetadataDelta;
        match delta {
            MetadataDelta::NextId(value) => self.set_next_id(value),
            MetadataDelta::RunIdFloor(value) => self.set_run_id_floor(value),
            MetadataDelta::DefaultModel(value) => self.set_default_model(value),
            MetadataDelta::OpenCodePath(value) => self.set_opencode_path(value),
            MetadataDelta::Appearance(value) => self.set_appearance(value),
            MetadataDelta::LiquidGlass(value) => self.set_liquid_glass(value),
            MetadataDelta::InterfaceLanguage(value) => self.set_interface_language(value),
            MetadataDelta::LastActiveProject(value) => self.set_last_active_project(value),
            MetadataDelta::AutomationSchemaVersion(value) => {
                self.set_automation_schema_version(value)
            }
            MetadataDelta::MaxConcurrentRuns(value) => self.set_max_concurrent_runs(value),
            MetadataDelta::MaxConcurrentAutomations(value) => {
                self.set_max_concurrent_automations(value)
            }
            MetadataDelta::ResearchConfig(value) => self.set_research_config(value),
            MetadataDelta::ModelProfiles(value) => self.model_profiles.replace_tracked(value),
            MetadataDelta::ActiveModelProfile(value) => self.set_active_model_profile(value),
            MetadataDelta::Topics(value) => self.replace_topics(value),
            MetadataDelta::ResearchRequests(value) => self.replace_requests(value),
            MetadataDelta::Publications(value) => self.replace_publications(value),
            MetadataDelta::NotificationConfig(value) => self.set_notification_config(value),
            MetadataDelta::NotificationJobs(value) => self.replace_notification_jobs(value),
            MetadataDelta::PublishingConfig(value) => self.set_report_publishing(value),
            MetadataDelta::RecoverySnapshot(value) => self.set_recovery_snapshot(value),
        }
    }

    pub fn dirty_epoch(&self) -> u64 {
        let mut epoch = self
            .automations
            .epoch()
            .saturating_add(self.automation_occurrences.epoch())
            .saturating_add(self.runs.epoch())
            .saturating_add(self.tasks.epoch())
            .saturating_add(self.projects.epoch())
            .saturating_add(self.topics.epoch())
            .saturating_add(self.research_requests.epoch())
            .saturating_add(self.policies.epoch())
            .saturating_add(self.publications.epoch())
            .saturating_add(self.notification_jobs.epoch())
            .saturating_add(self.model_profiles.epoch());
        for scalar in [
            self.next_id.epoch(),
            self.run_id_floor.epoch(),
            self.default_model.epoch(),
            self.opencode_path.epoch(),
            self.appearance.epoch(),
            self.liquid_glass.epoch(),
            self.interface_language.epoch(),
            self.last_active_project.epoch(),
            self.automation_schema_version.epoch(),
            self.max_concurrent_runs.epoch(),
            self.max_concurrent_automations.epoch(),
            self.research_config.epoch(),
            self.active_model_profile.epoch(),
            self.report_publishing.epoch(),
            self.notification_config_value.epoch(),
            self.recovery_snapshot.epoch(),
        ] {
            epoch = epoch.saturating_add(scalar);
        }
        epoch
    }

    /// Snapshot the next staged group without clearing tracking. The caller
    /// resolves the returned group through the ordered journal; retirement is a
    /// separate step so a newer write is never discarded by an older ack.
    /// Consume a store whose exact snapshot was just written durably. Only the
    /// consumed copy loses its tracking, so a caller cannot clear unrelated
    /// pending changes on a different live store.
    pub fn into_durably_saved(mut self) -> Store {
        self.clear_all_tracking();
        self
    }

    pub fn drain_store_delta(&self) -> Result<StoreDelta, String> {
        Ok(StoreDelta {
            changes: self.pending_entity_changes()?,
            metadata: self.pending_metadata_deltas(),
            epoch: self.dirty_epoch(),
        })
    }

    /// Retire exactly the drained generation. If any newer mutation happened,
    /// nothing is cleared and the newer group is saved later.
    pub fn retire_store_delta(&mut self, delta: &StoreDelta) {
        self.retire_epoch(delta.epoch);
    }

    /// Retire tracking only when no newer write arrived after `epoch`.
    pub fn retire_epoch(&mut self, epoch: u64) {
        if self.dirty_epoch() == epoch {
            self.clear_all_tracking();
        }
    }

    /// Install a report body fetched from durable storage without creating a
    /// dirty write. The body already exists on disk; only the UI copy was lazy.
    pub fn mark_lazy_body(&mut self, run_id: u64) {
        self.lazy_bodies.insert(run_id);
    }

    /// True while a Succeeded run is known to have a durable body that has not
    /// been fetched into this UI copy yet.
    pub fn run_body_is_lazy(&self, run_id: u64) -> bool {
        self.lazy_bodies.contains(&run_id)
    }

    pub fn clear_lazy_body(&mut self, run_id: u64) {
        self.lazy_bodies.remove(&run_id);
    }

    pub fn hydrate_run_body(&mut self, run_id: u64, body: String) -> bool {
        let Some(index) = self.runs().iter().position(|run| run.id == run_id) else {
            return false;
        };
        self.lazy_bodies.remove(&run_id);
        self.runs.set_clean(index, |run| run.output = body)
    }

    pub fn has_metadata_changes(&self) -> bool {
        self.next_id.is_dirty()
            || self.run_id_floor.is_dirty()
            || self.default_model.is_dirty()
            || self.opencode_path.is_dirty()
            || self.appearance.is_dirty()
            || self.liquid_glass.is_dirty()
            || self.interface_language.is_dirty()
            || self.last_active_project.is_dirty()
            || self.automation_schema_version.is_dirty()
            || self.max_concurrent_runs.is_dirty()
            || self.max_concurrent_automations.is_dirty()
            || self.research_config.is_dirty()
            || self.model_profiles.is_dirty()
            || self.active_model_profile.is_dirty()
            || self.publications.is_dirty()
            || self.notification_config_value.is_dirty()
            || self.notification_jobs.is_dirty()
            || self.report_publishing.is_dirty()
            || self.recovery_snapshot.is_dirty()
    }

    pub fn clear_metadata_dirty(&mut self) {
        self.next_id.clear_dirty();
        self.run_id_floor.clear_dirty();
        self.default_model.clear_dirty();
        self.opencode_path.clear_dirty();
        self.appearance.clear_dirty();
        self.liquid_glass.clear_dirty();
        self.interface_language.clear_dirty();
        self.last_active_project.clear_dirty();
        self.automation_schema_version.clear_dirty();
        self.max_concurrent_runs.clear_dirty();
        self.max_concurrent_automations.clear_dirty();
        self.research_config.clear_dirty();
        self.model_profiles.clear_dirty();
        self.active_model_profile.clear_dirty();
        self.publications.clear_dirty();
        self.notification_config_value.clear_dirty();
        self.notification_jobs.clear_dirty();
        self.report_publishing.clear_dirty();
        self.recovery_snapshot.clear_dirty();
    }

    /// Acknowledged durable write: every pending entity and metadata change is
    /// now part of the durable baseline.
    pub fn clear_all_tracking(&mut self) {
        self.tasks.clear_dirty();
        self.projects.clear_dirty();
        self.topics.clear_dirty();
        self.research_requests.clear_dirty();
        self.policies.clear_dirty();
        self.runs.clear_dirty();
        self.automations.clear_dirty();
        self.automation_occurrences.clear_dirty();
        self.clear_metadata_dirty();
    }

    // ---- Typed scalar setters. These are the only production write paths. ----

    pub fn set_automation_schema_version(&mut self, value: u32) {
        self.automation_schema_version.set(value);
    }
    pub fn set_next_id(&mut self, value: u64) {
        self.next_id.set(value);
    }
    pub fn set_run_id_floor(&mut self, value: u64) {
        self.run_id_floor.set(value);
    }
    pub fn set_opencode_path(&mut self, value: String) {
        self.opencode_path.set(value);
    }
    pub fn set_default_model(&mut self, value: String) {
        self.default_model.set(value);
    }
    pub fn set_active_model_profile(&mut self, value: Option<String>) {
        self.active_model_profile.set(value);
    }
    pub fn set_max_concurrent_runs(&mut self, value: usize) {
        self.max_concurrent_runs.set(value);
    }
    pub fn set_max_concurrent_automations(&mut self, value: usize) {
        self.max_concurrent_automations.set(value);
    }
    pub fn set_research_config(&mut self, value: crate::research::ResearchConfig) {
        self.research_config.set(value);
    }
    pub fn set_liquid_glass(&mut self, value: bool) {
        self.liquid_glass.set(value);
    }

    pub fn set_interface_language(&mut self, value: crate::i18n::InterfaceLanguage) {
        self.interface_language.set(value);
    }

    pub fn set_appearance(&mut self, value: crate::appearance::Appearance) {
        self.appearance.set(value);
    }
    pub fn set_last_active_project(&mut self, value: Option<u64>) {
        self.last_active_project.set(value);
    }
    pub fn set_report_publishing(&mut self, value: crate::report_publish::PublishingConfig) {
        self.report_publishing.set(value);
    }

    pub fn set_notification_config(&mut self, value: crate::notification::NotificationConfig) {
        self.notification_config_value.set(value);
    }

    pub fn research_config_mut(&mut self) -> &mut crate::research::ResearchConfig {
        &mut self.research_config
    }

    pub fn set_ego_lite_enabled(&mut self, enabled: bool) {
        self.research_config_mut().ego_lite_enabled = enabled;
    }

    pub fn set_allow_external_actions(&mut self, enabled: bool) {
        self.research_config_mut().allow_external_actions = enabled;
    }
    pub fn report_publishing_mut(&mut self) -> &mut crate::report_publish::PublishingConfig {
        &mut self.report_publishing
    }

    pub fn push_publication(&mut self, publication: crate::report_publish::Publication) {
        self.publications.push_tracked(publication);
    }
    pub fn publication_mut(&mut self, id: &str) -> Option<&mut crate::report_publish::Publication> {
        let index = self
            .publications
            .iter()
            .position(|publication| publication.id == id)?;
        self.publications.index_mut(index)
    }
    pub fn remove_publication(&mut self, id: &str) -> Option<crate::report_publish::Publication> {
        let index = self
            .publications
            .iter()
            .position(|publication| publication.id == id)?;
        self.publications.remove_tracked(index)
    }
    pub fn retain_publications(
        &mut self,
        keep: impl FnMut(&crate::report_publish::Publication) -> bool,
    ) {
        self.publications.retain_tracked(keep);
    }
    pub fn replace_publications(&mut self, publications: Vec<crate::report_publish::Publication>) {
        self.publications.replace_tracked(publications);
    }

    pub fn push_model_profile(&mut self, profile: crate::model_profiles::ModelProfile) {
        self.model_profiles.push_tracked(profile);
    }
    pub fn model_profile_mut(
        &mut self,
        name: &str,
    ) -> Option<&mut crate::model_profiles::ModelProfile> {
        let index = self
            .model_profiles
            .iter()
            .position(|profile| profile.name == name)?;
        self.model_profiles.index_mut(index)
    }
    pub fn retain_model_profiles(
        &mut self,
        keep: impl FnMut(&crate::model_profiles::ModelProfile) -> bool,
    ) {
        self.model_profiles.retain_tracked(keep);
    }
    pub fn replace_model_profiles(&mut self, profiles: Vec<crate::model_profiles::ModelProfile>) {
        self.model_profiles.replace_tracked(profiles);
    }

    pub fn automations(&self) -> &[crate::automation::AutomationDefinition] {
        self.automations.as_slice()
    }

    pub fn all_occurrences(&self) -> &[crate::automation::AutomationOccurrence] {
        self.automation_occurrences.as_slice()
    }

    pub fn runs(&self) -> &[AgentRun] {
        self.runs.as_slice()
    }

    /// Finish loading a fresh store. Only a pristine builder is accepted, so a
    /// populated or dirty live store cannot silently reset tracked state. The
    /// store is returned with the error so the caller keeps ownership.
    /// Capability for clean hydration. The loader owns a brand-new empty store
    /// and cannot be pointed at live state, so ordinary command paths cannot use
    /// it to replace populated collections without dirty tracking.
    pub fn begin_load() -> StoreLoader {
        StoreLoader {
            store: Store::empty(),
        }
    }

    pub fn apply_loaded_metadata(&mut self, delta: crate::persistence_journal::MetadataDelta) {
        use crate::persistence_journal::MetadataDelta;
        match delta {
            MetadataDelta::NextId(value) => self.next_id.load(value),
            MetadataDelta::RunIdFloor(value) => self.run_id_floor.load(value),
            MetadataDelta::DefaultModel(value) => self.default_model.load(value),
            MetadataDelta::OpenCodePath(value) => self.opencode_path.load(value),
            MetadataDelta::Appearance(value) => self.appearance.load(value),
            MetadataDelta::LiquidGlass(value) => self.liquid_glass.load(value),
            MetadataDelta::InterfaceLanguage(value) => self.interface_language.load(value),
            MetadataDelta::LastActiveProject(value) => self.last_active_project.load(value),
            MetadataDelta::AutomationSchemaVersion(value) => {
                self.automation_schema_version.load(value)
            }
            MetadataDelta::MaxConcurrentRuns(value) => self.max_concurrent_runs.load(value),
            MetadataDelta::MaxConcurrentAutomations(value) => {
                self.max_concurrent_automations.load(value)
            }
            MetadataDelta::ResearchConfig(value) => self.research_config.load(value),
            MetadataDelta::ModelProfiles(value) => {
                self.model_profiles.load(value);
            }
            MetadataDelta::ActiveModelProfile(value) => self.active_model_profile.load(value),
            MetadataDelta::Topics(value) => {
                self.topics = tracked::topic_from(value).expect("validated loaded topics")
            }
            MetadataDelta::ResearchRequests(value) => {
                self.research_requests =
                    tracked::request_from(value).expect("validated loaded requests")
            }
            MetadataDelta::Publications(value) => self.publications.load(value),
            MetadataDelta::NotificationConfig(value) => self.notification_config_value.load(value),
            MetadataDelta::NotificationJobs(value) => self.notification_jobs.load(value),
            MetadataDelta::PublishingConfig(value) => self.report_publishing.load(value),
            MetadataDelta::RecoverySnapshot(value) => self.recovery_snapshot.load(value),
        }
    }

    pub fn with_loaded_tracked(
        mut self,
        runs: Vec<AgentRun>,
        automations: Vec<crate::automation::AutomationDefinition>,
        occurrences: Vec<crate::automation::AutomationOccurrence>,
    ) -> Result<Self, (Self, String)> {
        if !self.runs.is_pristine()
            || !self.automations.is_pristine()
            || !self.automation_occurrences.is_pristine()
        {
            return Err((
                self,
                "clean load requires a fresh empty store with no tracked changes".into(),
            ));
        }
        self.runs = match tracked::run_from(runs) {
            Ok(value) => value,
            Err(error) => return Err((self, error)),
        };
        self.automations = match tracked::automation_from(automations) {
            Ok(value) => value,
            Err(error) => return Err((self, error)),
        };
        self.automation_occurrences = match tracked::occurrence_from(occurrences) {
            Ok(value) => value,
            Err(error) => return Err((self, error)),
        };
        Ok(self)
    }

    pub fn empty_without_default_project() -> Self {
        let mut store = Self::empty();
        store.projects = project_tracked();
        store
    }

    /// Remove all automation-owned entities and collections while keeping
    /// ordinary research and shared settings untouched.
    pub fn has_automation_data(&self) -> bool {
        !self.automations.is_empty()
            || !self.automation_occurrences.is_empty()
            || self
                .projects
                .iter()
                .any(|project| project.kind == ProjectKind::Automation)
            || self
                .topics
                .iter()
                .any(|topic| self.topic_is_automation_owned(topic))
            || self
                .research_requests
                .iter()
                .any(|request| self.request_is_automation_owned(request))
            || self
                .tasks
                .iter()
                .any(|task| self.task_is_automation_owned(task))
            || self
                .runs
                .iter()
                .any(|run| self.run_is_automation_owned(run))
            || self
                .publications
                .iter()
                .any(|publication| self.publication_is_automation_owned(publication))
            || self
                .notification_jobs
                .iter()
                .any(|job| self.notification_job_is_automation_owned(job))
    }

    pub fn strip_automation_data(&mut self) {
        if !self.has_automation_data() {
            self.clear_all_tracking();
            return;
        }
        let projects: Vec<_> = self
            .projects
            .iter()
            .filter(|project| project.kind != ProjectKind::Automation)
            .cloned()
            .collect();
        let topics: Vec<_> = self
            .topics
            .iter()
            .filter(|topic| !self.topic_is_automation_owned(topic))
            .cloned()
            .collect();
        let requests: Vec<_> = self
            .research_requests
            .iter()
            .filter(|request| !self.request_is_automation_owned(request))
            .cloned()
            .collect();
        let tasks: Vec<_> = self
            .tasks
            .iter()
            .filter(|task| !self.task_is_automation_owned(task))
            .cloned()
            .collect();
        let runs: Vec<_> = self
            .runs
            .iter()
            .filter(|run| !self.run_is_automation_owned(run))
            .cloned()
            .collect();
        let kept_run_ids: std::collections::BTreeSet<u64> = runs.iter().map(|run| run.id).collect();
        let publications: Vec<_> = self
            .publications
            .iter()
            .filter(|publication| !self.publication_is_automation_owned(publication))
            .cloned()
            .collect();
        let notification_jobs: Vec<_> = self
            .notification_jobs
            .iter()
            .filter(|job| !self.notification_job_is_automation_owned(job))
            .cloned()
            .collect();

        self.projects = tracked::project_from(projects).expect("unique remaining project ids");
        self.topics = tracked::topic_from(topics).expect("unique remaining topic ids");
        self.research_requests =
            tracked::request_from(requests).expect("unique remaining request ids");
        self.tasks = tracked::task_from(tasks).expect("unique remaining task ids");
        self.runs = tracked::run_from(runs).expect("unique remaining run ids");
        self.automations = automation_tracked();
        self.automation_occurrences = occurrence_tracked();
        self.publications = TrackedList::from_vec(publications);
        self.notification_jobs = TrackedList::from_vec(notification_jobs);
        self.lazy_bodies.retain(|id| kept_run_ids.contains(id));
        self.clear_all_tracking();
    }

    /// Extract only the automation-owned subset of this store into a clean
    /// standalone `Store` for device-local SQLite persistence and hybrid merging.
    pub fn extract_automation_store(&self) -> Self {
        let mut extracted = Self::empty_without_default_project();
        let projects: Vec<_> = self
            .projects
            .iter()
            .filter(|project| project.kind == ProjectKind::Automation)
            .cloned()
            .collect();
        let topics: Vec<_> = self
            .topics
            .iter()
            .filter(|topic| self.topic_is_automation_owned(topic))
            .cloned()
            .collect();
        let requests: Vec<_> = self
            .research_requests
            .iter()
            .filter(|request| self.request_is_automation_owned(request))
            .cloned()
            .collect();
        let tasks: Vec<_> = self
            .tasks
            .iter()
            .filter(|task| self.task_is_automation_owned(task))
            .cloned()
            .collect();
        let runs: Vec<_> = self
            .runs
            .iter()
            .filter(|run| self.run_is_automation_owned(run))
            .cloned()
            .collect();
        let run_ids: std::collections::BTreeSet<u64> = runs.iter().map(|run| run.id).collect();
        let publications: Vec<_> = self
            .publications
            .iter()
            .filter(|publication| self.publication_is_automation_owned(publication))
            .cloned()
            .collect();
        let notification_jobs: Vec<_> = self
            .notification_jobs
            .iter()
            .filter(|job| self.notification_job_is_automation_owned(job))
            .cloned()
            .collect();

        extracted.projects =
            tracked::project_from(projects).expect("unique automation project ids");
        extracted.topics = tracked::topic_from(topics).expect("unique automation topic ids");
        extracted.research_requests =
            tracked::request_from(requests).expect("unique automation request ids");
        extracted.tasks = tracked::task_from(tasks).expect("unique automation task ids");
        extracted.runs = tracked::run_from(runs).expect("unique automation run ids");
        extracted.automations =
            tracked::automation_from(self.automations.to_vec()).expect("unique automation ids");
        extracted.automation_occurrences =
            tracked::occurrence_from(self.automation_occurrences.to_vec())
                .expect("unique occurrence ids");
        extracted.publications = TrackedList::from_vec(publications);
        extracted.notification_jobs = TrackedList::from_vec(notification_jobs);
        extracted.lazy_bodies = self
            .lazy_bodies
            .iter()
            .copied()
            .filter(|id| run_ids.contains(id))
            .collect();
        extracted
            .automation_schema_version
            .load(*self.automation_schema_version.get());
        extracted
            .max_concurrent_automations
            .load(*self.max_concurrent_automations.get());
        extracted.next_id.load(*self.next_id.get());
        extracted.run_id_floor.load(*self.run_id_floor.get());
        extracted
            .recovery_snapshot
            .load(self.recovery_snapshot.get().clone());
        extracted.into_durably_saved()
    }

    /// Merge remote ordinary research with device-local automations, rejecting
    /// any ID collision before combining collections.
    pub fn merge_local_automations(
        mut remote_research: Store,
        local_automations: &Store,
    ) -> Result<Store, String> {
        remote_research.strip_automation_data();
        if !local_automations.has_automation_data() {
            return Ok(remote_research);
        }
        let local = local_automations.extract_automation_store();

        fn check_u64_collision<A, B>(
            kind: &str,
            remote: &[A],
            local: &[B],
            remote_id: impl Fn(&A) -> u64,
            local_id: impl Fn(&B) -> u64,
        ) -> Result<(), String> {
            if local.is_empty() || remote.is_empty() {
                return Ok(());
            }
            let remote_ids: std::collections::HashSet<u64> =
                remote.iter().map(remote_id).collect();
            for item in local {
                let id = local_id(item);
                if remote_ids.contains(&id) {
                    return Err(format!(
                        "Local automation {kind} #{id} collides with remote research {kind} #{id}. Export or remap local automations before opening in hybrid mode."
                    ));
                }
            }
            Ok(())
        }

        fn check_str_collision<A, B>(
            kind: &str,
            remote: &[A],
            local: &[B],
            remote_id: impl Fn(&A) -> &str,
            local_id: impl Fn(&B) -> &str,
        ) -> Result<(), String> {
            if local.is_empty() || remote.is_empty() {
                return Ok(());
            }
            let remote_ids: std::collections::HashSet<&str> =
                remote.iter().map(&remote_id).collect();
            for item in local {
                let id = local_id(item);
                if remote_ids.contains(id) {
                    return Err(format!(
                        "Local automation {kind} #{id} collides with remote research {kind} #{id}. Export or remap local automations before opening in hybrid mode."
                    ));
                }
            }
            Ok(())
        }

        check_u64_collision(
            "project",
            remote_research.projects(),
            local.projects(),
            |p| p.id,
            |p| p.id,
        )?;
        check_u64_collision(
            "topic",
            remote_research.topics(),
            local.topics(),
            |t| t.id,
            |t| t.id,
        )?;
        check_u64_collision(
            "request",
            remote_research.research_requests(),
            local.research_requests(),
            |r| r.id,
            |r| r.id,
        )?;
        check_u64_collision(
            "task",
            remote_research.tasks(),
            local.tasks(),
            |t| t.id,
            |t| t.id,
        )?;
        check_u64_collision(
            "run",
            remote_research.runs(),
            local.runs(),
            |r| r.id,
            |r| r.id,
        )?;
        check_str_collision(
            "publication",
            remote_research.publications(),
            local.publications(),
            |p| p.id.as_str(),
            |p| p.id.as_str(),
        )?;
        check_str_collision(
            "notification",
            remote_research.notification_jobs(),
            local.notification_jobs(),
            |j| j.id.as_str(),
            |j| j.id.as_str(),
        )?;

        let mut projects = remote_research.projects.to_vec();
        projects.extend(local.projects.iter().cloned());
        remote_research.projects = tracked::project_from(projects)?;

        let mut topics = remote_research.topics.to_vec();
        topics.extend(local.topics.iter().cloned());
        remote_research.topics = tracked::topic_from(topics)?;

        let mut requests = remote_research.research_requests.to_vec();
        requests.extend(local.research_requests.iter().cloned());
        remote_research.research_requests = tracked::request_from(requests)?;

        let mut tasks = remote_research.tasks.to_vec();
        tasks.extend(local.tasks.iter().cloned());
        remote_research.tasks = tracked::task_from(tasks)?;

        let mut runs = remote_research.runs.to_vec();
        runs.extend(local.runs.iter().cloned());
        remote_research.runs = tracked::run_from(runs)?;

        remote_research.automations = tracked::automation_from(local.automations.to_vec())?;
        remote_research.automation_occurrences =
            tracked::occurrence_from(local.automation_occurrences.to_vec())?;

        let mut publications = remote_research.publications.to_vec();
        publications.extend(local.publications.iter().cloned());
        remote_research.publications = TrackedList::from_vec(publications);

        let mut notification_jobs = remote_research.notification_jobs.to_vec();
        notification_jobs.extend(local.notification_jobs.iter().cloned());
        remote_research.notification_jobs = TrackedList::from_vec(notification_jobs);

        remote_research
            .lazy_bodies
            .extend(local.lazy_bodies.iter().copied());
        if local.automation_schema_version() > 0 {
            remote_research
                .automation_schema_version
                .load(local.automation_schema_version());
        }
        if local.max_concurrent_automations() > 0 {
            remote_research
                .max_concurrent_automations
                .load(local.max_concurrent_automations());
        }
        let next_id = (*remote_research.next_id.get()).max(*local.next_id.get());
        remote_research.next_id.load(next_id);
        let floor = (*remote_research.run_id_floor.get()).max(*local.run_id_floor.get());
        remote_research.run_id_floor.load(floor);
        if !local.recovery_snapshot.get().is_empty() {
            remote_research
                .recovery_snapshot
                .load(local.recovery_snapshot.get().clone());
        }
        Ok(remote_research.into_durably_saved())
    }
}

mod operations;
#[cfg(test)]
mod tests;

pub use operations::StoreLoader;
#[cfg(test)]
pub use operations::matches_query;

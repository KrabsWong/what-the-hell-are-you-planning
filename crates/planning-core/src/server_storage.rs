//! Device-local Automations persistence for central `planning-server` mode.
//!
//! Ordinary Research is owned by the server, so this sink deliberately drops
//! Research entity changes and shared Research settings. Automations continue
//! to use the existing local `automations.sqlite3` boundary exactly like the
//! hybrid cloud-primary mode.

use crate::domain::{ProjectKind, Store};
use crate::persistence_journal::{
    CommitSink, EntityChange, EntityKey, EntityPayload, MetadataDelta, StagedGroup,
};
use crate::sqlite_v4::SqliteV4;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Paths and identity for the local Automations half of a server session.
#[derive(Clone, Debug)]
pub struct ServerLocalSession {
    pub data_dir: PathBuf,
    pub workspace: u64,
    pub local_automations_db: PathBuf,
    pub local_automations_incarnation: u64,
    pub local_store: Store,
}

pub struct ServerStorage {
    database: SqliteV4,
    workspace: u64,
    automation_projects: BTreeSet<u64>,
    automation_topics: BTreeSet<u64>,
    automation_requests: BTreeSet<u64>,
    automation_tasks: BTreeSet<u64>,
    keys: BTreeSet<EntityKey>,
}

impl ServerStorage {
    pub fn new(session: &ServerLocalSession) -> Result<Self, String> {
        let database = SqliteV4::open(
            &session.local_automations_db,
            &session.data_dir,
            session.local_automations_incarnation,
        )?;
        let local = &session.local_store;
        let mut automation_projects = BTreeSet::new();
        let mut automation_topics = BTreeSet::new();
        let mut automation_requests = BTreeSet::new();
        let mut automation_tasks = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for project in local.projects() {
            if project.kind == ProjectKind::Automation {
                automation_projects.insert(project.id);
                keys.insert(EntityKey::Project(project.id));
            }
        }
        for topic in local.topics() {
            if local.topic_is_automation_owned(topic) {
                automation_topics.insert(topic.id);
                keys.insert(EntityKey::Topic(topic.id));
            }
        }
        for request in local.research_requests() {
            if local.request_is_automation_owned(request) {
                automation_requests.insert(request.id);
                keys.insert(EntityKey::ResearchRequest(request.id));
            }
        }
        for task in local.tasks() {
            if local.task_is_automation_owned(task) {
                automation_tasks.insert(task.id);
                keys.insert(EntityKey::Task(task.id));
            }
        }
        for run in local.runs() {
            if local.run_is_automation_owned(run) {
                keys.insert(EntityKey::Run(run.id));
            }
        }
        for automation in local.automations() {
            keys.insert(EntityKey::Automation(automation.id));
        }
        for occurrence in local.all_occurrences() {
            keys.insert(EntityKey::Occurrence(occurrence.id));
        }
        Ok(Self {
            database,
            workspace: session.workspace,
            automation_projects,
            automation_topics,
            automation_requests,
            automation_tasks,
            keys,
        })
    }

    fn partition(
        &self,
        group: &StagedGroup,
    ) -> (
        Vec<EntityChange>,
        Vec<MetadataDelta>,
        BTreeSet<u64>,
        BTreeSet<u64>,
        BTreeSet<u64>,
        BTreeSet<u64>,
        BTreeSet<EntityKey>,
    ) {
        let mut projects = self.automation_projects.clone();
        let mut topics = self.automation_topics.clone();
        let mut requests = self.automation_requests.clone();
        let mut tasks = self.automation_tasks.clone();
        let mut keys = self.keys.clone();

        for change in group.changes() {
            match change {
                EntityChange::Upsert(EntityPayload::Project(project))
                    if project.kind == ProjectKind::Automation =>
                {
                    projects.insert(project.id);
                    keys.insert(EntityKey::Project(project.id));
                }
                EntityChange::Upsert(EntityPayload::Topic(topic))
                    if topic.automation_id.is_some() || projects.contains(&topic.project_id) =>
                {
                    topics.insert(topic.id);
                    keys.insert(EntityKey::Topic(topic.id));
                }
                EntityChange::Upsert(EntityPayload::ResearchRequest(request))
                | EntityChange::EnsureResearchRequest(request)
                    if request.automation_id.is_some()
                        || projects.contains(&request.project_id)
                        || request.topic_id.is_some_and(|id| topics.contains(&id)) =>
                {
                    requests.insert(request.id);
                    keys.insert(EntityKey::ResearchRequest(request.id));
                }
                EntityChange::Upsert(EntityPayload::Task(task))
                    if task.automation_id.is_some()
                        || projects.contains(&task.project_id)
                        || task.topic_id.is_some_and(|id| topics.contains(&id)) =>
                {
                    tasks.insert(task.id);
                    keys.insert(EntityKey::Task(task.id));
                }
                EntityChange::Upsert(EntityPayload::Run(run))
                    if run.automation_occurrence_id.is_some()
                        || run.planning_owner.as_ref().is_some_and(|owner| {
                            owner.automation_id.is_some() || requests.contains(&owner.request_id)
                        })
                        || run
                            .project_plan
                            .is_some_and(|project| projects.contains(&project))
                        || tasks.contains(&run.task_id) =>
                {
                    keys.insert(EntityKey::Run(run.id));
                }
                _ => {}
            }
        }

        let mut changes = Vec::new();
        for change in group.changes() {
            let keep = match change {
                EntityChange::Upsert(EntityPayload::Automation(_))
                | EntityChange::Upsert(EntityPayload::Occurrence(_)) => true,
                EntityChange::Upsert(EntityPayload::Project(project)) => {
                    project.kind == ProjectKind::Automation
                }
                EntityChange::Upsert(EntityPayload::Topic(topic)) => topics.contains(&topic.id),
                EntityChange::Upsert(EntityPayload::ResearchRequest(request))
                | EntityChange::EnsureResearchRequest(request) => requests.contains(&request.id),
                EntityChange::Upsert(EntityPayload::Task(task)) => tasks.contains(&task.id),
                EntityChange::Upsert(EntityPayload::Run(run)) => {
                    run.automation_occurrence_id.is_some()
                        || run.planning_owner.as_ref().is_some_and(|owner| {
                            owner.automation_id.is_some() || requests.contains(&owner.request_id)
                        })
                        || run
                            .project_plan
                            .is_some_and(|project| projects.contains(&project))
                        || tasks.contains(&run.task_id)
                }
                EntityChange::Upsert(EntityPayload::Policy(_)) => false,
                EntityChange::PlanRequestMapping { request_id, .. } => {
                    requests.contains(request_id)
                }
                EntityChange::Delete(key) => {
                    keys.contains(key)
                        || matches!(key, EntityKey::Automation(_) | EntityKey::Occurrence(_))
                }
            };
            if keep {
                changes.push(change.clone());
            }
        }

        let mut metadata = Vec::new();
        for delta in group.metadata() {
            let keep = match delta {
                MetadataDelta::NextId(_)
                | MetadataDelta::RunIdFloor(_)
                | MetadataDelta::AutomationSchemaVersion(_)
                | MetadataDelta::MaxConcurrentAutomations(_)
                | MetadataDelta::OpenCodePath(_)
                | MetadataDelta::Appearance(_)
                | MetadataDelta::LiquidGlass(_)
                | MetadataDelta::InterfaceLanguage(_)
                | MetadataDelta::LastActiveProject(_)
                | MetadataDelta::RecoverySnapshot(_) => true,
                MetadataDelta::Publications(publications) => {
                    let local: Vec<_> = publications
                        .iter()
                        .filter(|publication| topics.contains(&publication.topic))
                        .cloned()
                        .collect();
                    // Always replace the local collection, including an empty
                    // result, so pure-automation writes are never dropped just
                    // because no server-owned publication was filtered out.
                    metadata.push(MetadataDelta::Publications(local));
                    continue;
                }
                MetadataDelta::NotificationJobs(jobs) => {
                    let local: Vec<_> = jobs
                        .iter()
                        .filter(|job| job.occurrence.is_some() || topics.contains(&job.topic))
                        .cloned()
                        .collect();
                    metadata.push(MetadataDelta::NotificationJobs(local));
                    continue;
                }
                // Shared Research settings and ordinary Research collections
                // are server-owned and must never be written to the local
                // Automations database.
                MetadataDelta::DefaultModel(_)
                | MetadataDelta::MaxConcurrentRuns(_)
                | MetadataDelta::ResearchConfig(_)
                | MetadataDelta::ModelProfiles(_)
                | MetadataDelta::ActiveModelProfile(_)
                | MetadataDelta::Topics(_)
                | MetadataDelta::ResearchRequests(_)
                | MetadataDelta::PublishingConfig(_)
                | MetadataDelta::NotificationConfig(_) => false,
            };
            if keep {
                metadata.push(delta.clone());
            }
        }

        for change in &changes {
            if let EntityChange::Delete(key) = change {
                keys.remove(key);
                match key {
                    EntityKey::Project(id) => {
                        projects.remove(id);
                    }
                    EntityKey::Topic(id) => {
                        topics.remove(id);
                    }
                    EntityKey::ResearchRequest(id) => {
                        requests.remove(id);
                    }
                    EntityKey::Task(id) => {
                        tasks.remove(id);
                    }
                    _ => {}
                }
            }
        }
        (changes, metadata, projects, topics, requests, tasks, keys)
    }
}

impl CommitSink for ServerStorage {
    fn commit(&mut self, group: &StagedGroup) -> Result<(), String> {
        if group.workspace() != self.workspace {
            return Err("server storage workspace identity changed".into());
        }
        let (changes, metadata, projects, topics, requests, tasks, keys) = self.partition(group);
        if changes.is_empty() && metadata.is_empty() {
            self.automation_projects = projects;
            self.automation_topics = topics;
            self.automation_requests = requests;
            self.automation_tasks = tasks;
            self.keys = keys;
            return Ok(());
        }
        let dedup_key = format!(
            "server:{}:{}:{}",
            group.workspace(),
            group.generation(),
            SqliteV4::group_intent_hash(group)?
        );
        self.database
            .commit_hybrid_local(&changes, &metadata, &dedup_key)?;
        self.automation_projects = projects;
        self.automation_topics = topics;
        self.automation_requests = requests;
        self.automation_tasks = tasks;
        self.keys = keys;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Store;
    use crate::persistence_journal::ChangeJournal;
    use crate::report_publish::{Publication, PublishingConfig};

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "wthayp-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn publications_for_automation_topics_survive_equal_length_partition() {
        let data_dir = temp_dir("server-storage-publications");
        std::fs::create_dir_all(&data_dir).unwrap();
        let database_path = data_dir.join("automations.sqlite3");
        let (database, incarnation) =
            SqliteV4::open_or_create_local_automations(&database_path, &data_dir).unwrap();
        drop(database);

        let mut local_store = Store::empty();
        let project = local_store
            .ensure_automation_project(data_dir.to_string_lossy().into_owned())
            .unwrap();
        let topic = local_store
            .create_topic(project, "Automation period")
            .unwrap();
        let session = ServerLocalSession {
            data_dir,
            workspace: 42,
            local_automations_db: database_path,
            local_automations_incarnation: incarnation,
            local_store,
        };
        let storage = ServerStorage::new(&session).unwrap();

        let publication = Publication {
            id: "automation-publication".into(),
            topic,
            fingerprint: "fixture".into(),
            config: PublishingConfig::default(),
            title: "Report".into(),
            markdown: "Body".into(),
            status: "Online".into(),
            commit: None,
            message: String::new(),
            path_prefix: String::new(),
        };
        let mut journal = ChangeJournal::new(42);
        let group = journal
            .stage_with_metadata(
                Vec::new(),
                vec![MetadataDelta::Publications(vec![publication])],
                Vec::new(),
            )
            .unwrap();

        let (_, metadata, ..) = storage.partition(&group);
        let published = metadata
            .iter()
            .find_map(|delta| match delta {
                MetadataDelta::Publications(values) => Some(values),
                _ => None,
            })
            .expect("publication metadata must not be dropped");
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].id, "automation-publication");
    }
}

//! T15: off-thread indexed history/body reader.
//!
//! Owns a separate read-only `SqliteV4` connection. Pages use indexed keyset
//! queries pinned to a commit watermark; report bodies are read one at a time
//! only when a result is displayed. Requests/responses use bounded channels and
//! carry a caller request id so a stale response can never clear or replace a
//! newer request's UI state.

use crate::remote_api::RemoteApi;
use crate::sqlite_v4::{ActivityCursor, HistoryPage, HistoryRow, SqliteV4};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};

pub const REQUEST_CAPACITY: usize = 16;
pub const RESPONSE_CAPACITY: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyTarget {
    Local,
    Remote,
}

/// Lazy report-body transport for Research runs owned by a remote backend.
/// The desktop implements this over `planning-server`; the Cloudflare D1 path
/// implements it over `RemoteApi`.
pub trait RemoteBodySource: Send + Sync {
    fn body(&self, run_id: u64) -> Result<Option<String>, String>;
}

impl RemoteBodySource for RemoteApi {
    fn body(&self, run_id: u64) -> Result<Option<String>, String> {
        remote_body(self, run_id)
    }
}

pub enum ReaderRequest {
    Page {
        request_id: u64,
        automation: u64,
        cursor: Option<ActivityCursor>,
        watermark: Option<u64>,
        limit: usize,
    },
    Body {
        request_id: u64,
        run_id: u64,
        target: BodyTarget,
    },
    Shutdown,
}

pub enum ReaderResponse {
    Page {
        request_id: u64,
        automation: u64,
        result: Result<HistoryPage, String>,
    },
    Body {
        request_id: u64,
        run_id: u64,
        result: Result<Option<String>, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryLoad {
    NotRequested,
    Loading {
        request_id: u64,
    },
    Loaded,
    LoadedEmpty,
    Failed {
        error: String,
        retry_at: std::time::Instant,
    },
}

impl Default for HistoryLoad {
    fn default() -> Self {
        Self::NotRequested
    }
}

/// Snapshot of the fields that identify the report body revision. A delayed
/// disk reply may only hydrate when this is still exactly current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunBodyRevision {
    pub status: String,
    pub ended_at: Option<String>,
    pub session_id: Option<String>,
    pub exit_code: Option<i32>,
    pub output_len: usize,
    pub sources: usize,
    pub logs: usize,
}

/// True only when this run still has the exact unloaded-body revision captured
/// at request time. Newer streaming output, a cleared/regenerated output or a
/// changed status makes the disk reply stale.
pub fn body_reply_is_current(run: &crate::domain::AgentRun, expected: &RunBodyRevision) -> bool {
    run.output.is_empty() && RunBodyRevision::capture(run) == *expected
}

impl RunBodyRevision {
    pub fn capture(run: &crate::domain::AgentRun) -> Self {
        Self {
            status: run.status.clone(),
            ended_at: run.ended_at.clone(),
            session_id: run.session_id.clone(),
            exit_code: run.exit_code,
            output_len: run.output.len(),
            sources: run.sources.len(),
            logs: run.logs.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyLoad {
    NotRequested,
    Loading {
        request_id: u64,
        expected: RunBodyRevision,
    },
    Loaded,
    Absent,
    Failed {
        error: String,
        retry_at: std::time::Instant,
    },
}

impl Default for BodyLoad {
    fn default() -> Self {
        Self::NotRequested
    }
}

/// UI-owned accumulated page state for one automation. Rows are keyed by
/// occurrence id and stay ordered newest-first.
#[derive(Default)]
pub struct HistoryCache {
    pub rows: Vec<HistoryRow>,
    pub next: Option<ActivityCursor>,
    pub watermark: Option<u64>,
    pub total: usize,
    pub state: HistoryLoad,
    /// True while a first/reset page is being loaded; additional pages append.
    pub reset: bool,
}

pub struct HistoryReader {
    requests: SyncSender<ReaderRequest>,
    responses: Receiver<ReaderResponse>,
    join: Option<JoinHandle<()>>,
}

impl HistoryReader {
    pub fn start(database: &Path, root: &Path, incarnation: u64) -> Result<Self, String> {
        Self::start_backend(Backend::Local {
            database: database.to_path_buf(),
            root: root.to_path_buf(),
            incarnation,
        })
    }

    pub fn start_hybrid(
        api: RemoteApi,
        database: &Path,
        root: &Path,
        incarnation: u64,
    ) -> Result<Self, String> {
        Self::start_backend(Backend::Remote {
            source: Arc::new(api),
            database: database.to_path_buf(),
            root: root.to_path_buf(),
            incarnation,
        })
    }

    /// Central server mode: indexed automation history stays local, while
    /// ordinary Research report bodies are fetched lazily from
    /// `GET /v1/runs/{id}/body`.
    pub fn start_server(
        source: Arc<dyn RemoteBodySource>,
        database: &Path,
        root: &Path,
        incarnation: u64,
    ) -> Result<Self, String> {
        Self::start_backend(Backend::Remote {
            source,
            database: database.to_path_buf(),
            root: root.to_path_buf(),
            incarnation,
        })
    }

    fn start_backend(backend: Backend) -> Result<Self, String> {
        let (request_tx, request_rx) = mpsc::sync_channel(REQUEST_CAPACITY);
        let (response_tx, response_rx) = mpsc::sync_channel(RESPONSE_CAPACITY);
        let join = thread::Builder::new()
            .name("t15-history-reader".into())
            .spawn(move || {
                match backend {
                    Backend::Local {
                        database,
                        root,
                        incarnation,
                    } => match SqliteV4::open(&database, &root, incarnation) {
                        Ok(database) => {
                            for request in request_rx {
                                match request {
                                    ReaderRequest::Page {
                                        request_id,
                                        automation,
                                        cursor,
                                        watermark,
                                        limit,
                                    } => {
                                        let result = database.page(&crate::sqlite_v4::PageQuery {
                                            automation: Some(automation),
                                            cursor,
                                            watermark,
                                            limit,
                                        });
                                        if response_tx
                                            .send(ReaderResponse::Page {
                                                request_id,
                                                automation,
                                                result,
                                            })
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    ReaderRequest::Body {
                                        request_id,
                                        run_id,
                                        target: _,
                                    } => {
                                        let result = database.body(run_id);
                                        if response_tx
                                            .send(ReaderResponse::Body {
                                                request_id,
                                                run_id,
                                                result,
                                            })
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    ReaderRequest::Shutdown => return,
                                }
                            }
                        }
                        Err(error) => {
                            // Report the open failure on every queued request instead
                            // of hanging the UI request state.
                            for request in request_rx {
                                match request {
                                    ReaderRequest::Page {
                                        request_id,
                                        automation,
                                        ..
                                    } => {
                                        let _ = response_tx.send(ReaderResponse::Page {
                                            request_id,
                                            automation,
                                            result: Err(error.clone()),
                                        });
                                    }
                                    ReaderRequest::Body {
                                        request_id, run_id, ..
                                    } => {
                                        let _ = response_tx.send(ReaderResponse::Body {
                                            request_id,
                                            run_id,
                                            result: Err(error.clone()),
                                        });
                                    }
                                    ReaderRequest::Shutdown => return,
                                }
                            }
                        }
                    },
                    Backend::Remote {
                        source,
                        database,
                        root,
                        incarnation,
                    } => {
                        use std::collections::VecDeque;
                        use std::sync::{Arc, Condvar, Mutex};

                        struct RemoteQueue {
                            items: VecDeque<(u64, u64)>,
                            closed: bool,
                        }

                        let local_db = SqliteV4::open(&database, &root, incarnation);
                        let shared = Arc::new((
                            Mutex::new(RemoteQueue {
                                items: VecDeque::new(),
                                closed: false,
                            }),
                            Condvar::new(),
                        ));
                        std::thread::scope(|scope| {
                            for worker_idx in 0..4 {
                                let shared = Arc::clone(&shared);
                                let source = Arc::clone(&source);
                                let response_tx = response_tx.clone();
                                let _ = thread::Builder::new()
                                    .name(format!("t15-history-remote-{worker_idx}"))
                                    .spawn_scoped(scope, move || {
                                        loop {
                                            let (request_id, run_id) = {
                                                let (lock, cvar) = &*shared;
                                                let mut guard = lock.lock().unwrap();
                                                while guard.items.is_empty() && !guard.closed {
                                                    guard = cvar.wait(guard).unwrap();
                                                }
                                                // LIFO prioritizes the user's most recent navigation.
                                                match guard.items.pop_back() {
                                                    Some(req) => req,
                                                    None => return,
                                                }
                                            };
                                            let result = source.body(run_id);
                                            if response_tx
                                                .send(ReaderResponse::Body {
                                                    request_id,
                                                    run_id,
                                                    result,
                                                })
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                    });
                            }

                            for request in request_rx {
                                match request {
                                    ReaderRequest::Page {
                                        request_id,
                                        automation,
                                        cursor,
                                        watermark,
                                        limit,
                                    } => {
                                        let result = match &local_db {
                                            Ok(db) => db.page(&crate::sqlite_v4::PageQuery {
                                                automation: Some(automation),
                                                cursor,
                                                watermark,
                                                limit,
                                            }),
                                            Err(error) => Err(error.clone()),
                                        };
                                        if response_tx
                                            .send(ReaderResponse::Page {
                                                request_id,
                                                automation,
                                                result,
                                            })
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                    ReaderRequest::Body {
                                        request_id,
                                        run_id,
                                        target: BodyTarget::Local,
                                    } => {
                                        let result = match &local_db {
                                            Ok(db) => db.body(run_id),
                                            Err(error) => Err(error.clone()),
                                        };
                                        if response_tx
                                            .send(ReaderResponse::Body {
                                                request_id,
                                                run_id,
                                                result,
                                            })
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                    ReaderRequest::Body {
                                        request_id,
                                        run_id,
                                        target: BodyTarget::Remote,
                                    } => {
                                        let (lock, cvar) = &*shared;
                                        let mut guard = lock.lock().unwrap();
                                        guard.items.push_back((request_id, run_id));
                                        cvar.notify_one();
                                    }
                                    ReaderRequest::Shutdown => break,
                                }
                            }
                            let (lock, cvar) = &*shared;
                            let mut guard = lock.lock().unwrap();
                            guard.closed = true;
                            cvar.notify_all();
                        });
                    }
                }
            })
            .map_err(|error| format!("cannot start history reader: {error}"))?;
        Ok(Self {
            requests: request_tx,
            responses: response_rx,
            join: Some(join),
        })
    }

    pub fn request_page(
        &self,
        request_id: u64,
        automation: u64,
        cursor: Option<ActivityCursor>,
        watermark: Option<u64>,
        limit: usize,
    ) -> Result<(), String> {
        self.requests
            .try_send(ReaderRequest::Page {
                request_id,
                automation,
                cursor,
                watermark,
                limit,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => "history reader is busy; retry shortly".to_string(),
                TrySendError::Disconnected(_) => "history reader is unavailable".to_string(),
            })
    }

    pub fn request_body(
        &self,
        request_id: u64,
        run_id: u64,
        target: BodyTarget,
    ) -> Result<(), String> {
        self.requests
            .try_send(ReaderRequest::Body {
                request_id,
                run_id,
                target,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => "history reader is busy; retry shortly".to_string(),
                TrySendError::Disconnected(_) => "history reader is unavailable".to_string(),
            })
    }

    /// Bounded drain so a busy reader cannot starve the frame.
    pub fn poll(&mut self, limit: usize) -> Vec<ReaderResponse> {
        let mut responses = Vec::new();
        for _ in 0..limit {
            match self.responses.try_recv() {
                Ok(response) => responses.push(response),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        responses
    }
}

enum Backend {
    Local {
        database: PathBuf,
        root: PathBuf,
        incarnation: u64,
    },
    Remote {
        source: Arc<dyn RemoteBodySource>,
        database: PathBuf,
        root: PathBuf,
        incarnation: u64,
    },
}

pub fn remote_body(api: &RemoteApi, run_id: u64) -> Result<Option<String>, String> {
    match api.run_body(run_id) {
        Ok(value) => Ok(value
            .get("body")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)),
        Err(error) if error.status == Some(404) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

impl Drop for HistoryReader {
    fn drop(&mut self) {
        // Never join on the UI thread: a slow disk read may still be running.
        let _ = self.requests.try_send(ReaderRequest::Shutdown);
        let _ = self.join.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{AgentRun, Stage, Store};

    fn fixture() -> (Store, AgentRun) {
        let mut store = Store::mock();
        let run = AgentRun {
            automation_occurrence_id: None,
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: 1,
            task_title: "QA body".into(),
            directory: String::new(),
            prompt: String::new(),
            queued_at: String::new(),
            workspace_source: None,
            started_at: String::new(),
            ended_at: Some("2026-11-09T00:00:00Z".into()),
            session_id: None,
            exit_code: Some(0),
            task_id: 1,
            agent: "OpenCode".into(),
            model: "qa/body".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: Vec::new(),
            output: String::new(),
            attachments: Vec::new(),
            research_kind: None,
            sources: Vec::new(),
            input_signature: String::new(),
        };
        store.push_run(run.clone());
        (store, run)
    }

    #[test]
    fn delayed_body_reply_does_not_override_newer_runtime_output() {
        let (mut store, run) = fixture();
        let expected = RunBodyRevision::capture(&run);
        // A streaming/runtime update lands while the disk read is in flight.
        {
            let live = store.run_mut(run.id).unwrap();
            live.output = "newer streaming output".into();
            live.status = "Running".into();
        }
        let live = store
            .runs()
            .iter()
            .find(|value| value.id == run.id)
            .unwrap();
        assert!(!body_reply_is_current(live, &expected));
    }

    #[test]
    fn delayed_body_reply_hydrates_only_the_unchanged_unloaded_run() {
        let (mut store, run) = fixture();
        let expected = RunBodyRevision::capture(&run);
        {
            let live = store.run_mut(run.id).unwrap();
            live.output.clear();
        }
        let live = store
            .runs()
            .iter()
            .find(|value| value.id == run.id)
            .unwrap();
        assert!(body_reply_is_current(live, &expected));
    }

    #[test]
    fn cleared_output_is_not_refilled_by_a_stale_disk_body() {
        let (mut store, run) = fixture();
        let expected = RunBodyRevision::capture(&run);
        {
            let live = store.run_mut(run.id).unwrap();
            live.output.clear();
            live.logs.push("[research] Regenerating".into());
        }
        let live = store
            .runs()
            .iter()
            .find(|value| value.id == run.id)
            .unwrap();
        assert!(!body_reply_is_current(live, &expected));
    }

    #[test]
    fn hybrid_reader_serves_automation_pages_and_local_bodies_without_network() {
        use crate::automation::{
            AutomationDefinition, AutomationOccurrence, AutomationOccurrenceSnapshot,
            AutomationPolicy, AutomationShape, DefinitionStatus, OccurrenceStatus, TimeWindow,
            TriggerSource,
        };
        use crate::automation_execution::build_template;
        use crate::automation_schedule::{Schedule, ScheduleSpec};
        use crate::domain::{AgentRun, Project, ProjectKind, Stage, Task};
        use crate::persistence_journal::{EntityChange, EntityPayload};

        let dir =
            std::env::temp_dir().join(format!("history-reader-hybrid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("automations.sqlite3");
        let (mut db, incarnation) =
            SqliteV4::open_or_create_local_automations(&db_path, &dir).unwrap();

        let template = build_template("Check", "Value").unwrap();
        let definition = AutomationDefinition {
            id: 7,
            version: 1,
            project_id: 2,
            shape: AutomationShape::Quick,
            name: "Local Check".into(),
            objective: "Check".into(),
            expected_result: "Value".into(),
            schedule: Schedule {
                spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
                timezone: "UTC".into(),
            },
            status: DefinitionStatus::Enabled,
            template: Some(template.clone()),
            plan_binding: None,
            approval: None,
            policy: AutomationPolicy::default(),
            cursor: None,
            anchor: None,
            consecutive_failures: 0,
            attention_reason: None,
            created_at: 100,
            updated_at: 100,
        };
        let occurrence = AutomationOccurrence {
            id: 11,
            automation_id: 7,
            definition_version: 1,
            source: TriggerSource::Scheduled,
            trigger_key: "scheduled:7:100".into(),
            scheduled_for: Some(100),
            requested_at: None,
            actual_started_at: Some(100),
            timezone: "UTC".into(),
            reference_time: 100,
            data_window: TimeWindow::unresolved("test"),
            snapshot: AutomationOccurrenceSnapshot {
                objective: "Check".into(),
                expected_result: "Value".into(),
                shape: Some(AutomationShape::Quick),
                template,
                models: std::array::from_fn(|_| "m".to_string()),
                agents: Default::default(),
                materials: Vec::new(),
                policy: AutomationPolicy::default(),
                approval_version: 1,
                approval_signature: "sig".into(),
            },
            status: OccurrenceStatus::Succeeded,
            reason: None,
            research_goal_id: Some(9),
            research_goal_ids: vec![9],
            research_topic_id: None,
            run_ids: vec![21],
            final_run_id: Some(21),
            unread: true,
            skipped_count: 0,
            skipped_from: None,
            skipped_to: None,
            created_at: 100,
            deadline_at: None,
            retry_requested_at: None,
        };
        let mut run = AgentRun {
            automation_occurrence_id: Some(11),
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
            id: 21,
            task_title: "Check".into(),
            directory: dir.display().to_string(),
            prompt: String::new(),
            started_at: "2026-12-01T00:00:00Z".into(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: Some("2026-12-01T00:01:00Z".into()),
            session_id: None,
            exit_code: Some(0),
            task_id: 9,
            agent: "opencode".into(),
            model: "m".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: Vec::new(),
            output: "Local SQLite body".into(),
            attachments: Vec::new(),
            research_kind: Some(crate::research::ResearchKind::Advise),
            sources: Vec::new(),
            input_signature: String::new(),
        };
        run.output = "Local SQLite body".into();
        let changes = vec![
            EntityChange::Upsert(EntityPayload::Project(Project {
                id: 2,
                name: "Automations".into(),
                key: "AUTO2".into(),
                directory: dir.join("automations").display().to_string(),
                research_brief: String::new(),
                kind: ProjectKind::Automation,
            })),
            EntityChange::Upsert(EntityPayload::Task(Task {
                id: 9,
                created_at: String::new(),
                title: "Check".into(),
                description: String::new(),
                project_id: 2,
                topic_id: None,
                parent_id: None,
                stage: Stage::Done,
                labels: Vec::new(),
                due_date: String::new(),
                comments: Vec::new(),
                attachments: Vec::new(),
                activity: Vec::new(),
                research: None,
                approved_plan: None,
                archived: false,
                automation_id: Some(7),
            })),
            EntityChange::Upsert(EntityPayload::Automation(definition)),
            EntityChange::Upsert(EntityPayload::Occurrence(occurrence)),
            EntityChange::Upsert(EntityPayload::Run(run)),
        ];
        db.commit_hybrid_local(&changes, &[], "test-seed").unwrap();
        drop(db);

        let api = RemoteApi::new("http://127.0.0.1:1", "tok").unwrap();
        let mut reader = HistoryReader::start_hybrid(api, &db_path, &dir, incarnation).unwrap();
        reader.request_page(1, 7, None, None, 10).unwrap();
        reader.request_body(2, 21, BodyTarget::Local).unwrap();

        let mut page_resp = None;
        let mut body_resp = None;
        for _ in 0..50 {
            for resp in reader.poll(8) {
                match resp {
                    ReaderResponse::Page {
                        request_id: 1,
                        result,
                        ..
                    } => page_resp = Some(result),
                    ReaderResponse::Body {
                        request_id: 2,
                        result,
                        ..
                    } => body_resp = Some(result),
                    _ => {}
                }
            }
            if page_resp.is_some() && body_resp.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let page = page_resp.expect("page response").expect("ok page");
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].id, 11);
        assert!(matches!(
            page.contract,
            crate::sqlite_v4::PageContract::Stable { watermark: 1 }
        ));
        assert_eq!(
            body_resp.expect("body response").expect("ok body"),
            Some("Local SQLite body".to_string())
        );

        drop(reader);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

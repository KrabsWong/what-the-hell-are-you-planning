//! Off-thread lazy report-body reader.
//!
//! Owns a separate read-only `SqliteV4` connection. Report bodies are read one
//! at a time only when a result is displayed. Requests/responses use bounded
//! channels and carry a caller request id so a stale response can never clear or
//! replace a newer request's UI state.

use crate::remote_api::RemoteApi;
use crate::sqlite_v4::SqliteV4;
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
    Body {
        request_id: u64,
        run_id: u64,
        target: BodyTarget,
    },
    Shutdown,
}

pub enum ReaderResponse {
    Body {
        request_id: u64,
        run_id: u64,
        result: Result<Option<String>, String>,
    },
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

    /// Central server mode: ordinary Research report bodies are fetched lazily
    /// from `GET /v1/runs/{id}/body`.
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
            .spawn(move || match backend {
                Backend::Local {
                    database,
                    root,
                    incarnation,
                } => {
                    let local_db = SqliteV4::open(&database, &root, incarnation);
                    for request in request_rx {
                        match request {
                            ReaderRequest::Body {
                                request_id,
                                run_id,
                                target: _,
                            } => {
                                let result = match &local_db {
                                    Ok(database) => database.body(run_id),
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
                                    return;
                                }
                            }
                            ReaderRequest::Shutdown => return,
                        }
                    }
                }
                Backend::Remote {
                    source,
                    database,
                    root,
                    incarnation,
                } => {
                    use std::collections::VecDeque;
                    use std::sync::{Condvar, Mutex};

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
                    thread::scope(|scope| {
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
            })
            .map_err(|error| format!("cannot start history reader: {error}"))?;
        Ok(Self {
            requests: request_tx,
            responses: response_rx,
            join: Some(join),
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
}

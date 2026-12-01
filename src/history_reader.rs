//! T15: off-thread indexed history/body reader.
//!
//! Owns a separate read-only `SqliteV4` connection. Pages use indexed keyset
//! queries pinned to a commit watermark; report bodies are read one at a time
//! only when a result is displayed. Requests/responses use bounded channels and
//! carry a caller request id so a stale response can never clear or replace a
//! newer request's UI state.

use crate::remote_api::RemoteApi;
use crate::sqlite_v4::{
    ActivityCursor, HistoryPage, HistoryRow, PageContract, PageMetrics, SqliteV4,
};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};

pub(crate) const REQUEST_CAPACITY: usize = 16;
pub(crate) const RESPONSE_CAPACITY: usize = 32;

pub(crate) enum ReaderRequest {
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
    },
    Shutdown,
}

pub(crate) enum ReaderResponse {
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
pub(crate) enum HistoryLoad {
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
pub(crate) struct RunBodyRevision {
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
pub(crate) fn body_reply_is_current(
    run: &crate::domain::AgentRun,
    expected: &RunBodyRevision,
) -> bool {
    run.output.is_empty() && RunBodyRevision::capture(run) == *expected
}

impl RunBodyRevision {
    pub(crate) fn capture(run: &crate::domain::AgentRun) -> Self {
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
pub(crate) enum BodyLoad {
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
pub(crate) struct HistoryCache {
    pub rows: Vec<HistoryRow>,
    pub next: Option<ActivityCursor>,
    pub watermark: Option<u64>,
    pub total: usize,
    pub state: HistoryLoad,
    /// True while a first/reset page is being loaded; additional pages append.
    pub reset: bool,
}

pub(crate) struct HistoryReader {
    requests: SyncSender<ReaderRequest>,
    responses: Receiver<ReaderResponse>,
    join: Option<JoinHandle<()>>,
}

impl HistoryReader {
    pub(crate) fn start(database: &Path, root: &Path, incarnation: u64) -> Result<Self, String> {
        Self::start_backend(Backend::Local {
            database: database.to_path_buf(),
            root: root.to_path_buf(),
            incarnation,
        })
    }

    pub(crate) fn start_remote(api: RemoteApi) -> Result<Self, String> {
        Self::start_backend(Backend::Remote(api))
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
                                    ReaderRequest::Body { request_id, run_id } => {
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
                                    ReaderRequest::Body { request_id, run_id } => {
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
                    Backend::Remote(api) => {
                        use std::collections::VecDeque;
                        use std::sync::{Arc, Condvar, Mutex};

                        struct RemoteQueue {
                            items: VecDeque<ReaderRequest>,
                            closed: bool,
                        }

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
                                let api = api.clone();
                                let response_tx = response_tx.clone();
                                let _ = thread::Builder::new()
                                    .name(format!("t15-history-remote-{worker_idx}"))
                                    .spawn_scoped(scope, move || loop {
                                        let request = {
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
                                        match request {
                                            ReaderRequest::Page {
                                                request_id,
                                                automation,
                                                cursor,
                                                watermark,
                                                limit,
                                            } => {
                                                let result = remote_page(
                                                    &api, automation, cursor, watermark, limit,
                                                );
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
                                            ReaderRequest::Body { request_id, run_id } => {
                                                let result = remote_body(&api, run_id);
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
                                    });
                            }

                            for request in request_rx {
                                let (lock, cvar) = &*shared;
                                let mut guard = lock.lock().unwrap();
                                if matches!(request, ReaderRequest::Shutdown) {
                                    guard.closed = true;
                                    cvar.notify_all();
                                    break;
                                }
                                guard.items.push_back(request);
                                cvar.notify_one();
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

    pub(crate) fn request_page(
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

    pub(crate) fn request_body(&self, request_id: u64, run_id: u64) -> Result<(), String> {
        self.requests
            .try_send(ReaderRequest::Body { request_id, run_id })
            .map_err(|error| match error {
                TrySendError::Full(_) => "history reader is busy; retry shortly".to_string(),
                TrySendError::Disconnected(_) => "history reader is unavailable".to_string(),
            })
    }

    /// Bounded drain so a busy reader cannot starve the frame.
    pub(crate) fn poll(&mut self, limit: usize) -> Vec<ReaderResponse> {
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
        database: std::path::PathBuf,
        root: std::path::PathBuf,
        incarnation: u64,
    },
    Remote(RemoteApi),
}

fn remote_page(
    api: &RemoteApi,
    automation: u64,
    cursor: Option<ActivityCursor>,
    watermark: Option<u64>,
    limit: usize,
) -> Result<HistoryPage, String> {
    let mut path = format!(
        "/v1/automations/{automation}/activity?limit={}",
        limit.clamp(1, 1000)
    );
    if let Some(watermark) = watermark {
        path.push_str(&format!("&watermark={watermark}"));
    }
    if let Some(cursor) = cursor {
        path.push_str(&format!(
            "&cursor_utc={}&cursor_rank={}&cursor_id={}",
            cursor.activity_utc, cursor.activity_rank, cursor.id
        ));
    }
    let value = api
        .automation_activity(&path)
        .map_err(|error| error.to_string())?;
    let contract = match value.get("contract").and_then(|value| value.get("kind")) {
        Some(serde_json::Value::String(kind)) if kind == "invalidated" => {
            let watermark = value
                .get("contract")
                .and_then(|value| value.get("watermark"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let latest = value
                .get("contract")
                .and_then(|value| value.get("latest"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(watermark);
            PageContract::Invalidated { watermark, latest }
        }
        _ => {
            let watermark = value
                .get("contract")
                .and_then(|value| value.get("watermark"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            PageContract::Stable { watermark }
        }
    };
    let rows = value
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(HistoryRow {
                        id: row.get("id")?.as_u64()?,
                        automation_id: row.get("automation_id")?.as_u64()?,
                        status: row.get("status")?.as_str()?.to_owned(),
                        unread: row.get("unread")?.as_bool()?,
                        activity_utc: row.get("activity_utc")?.as_i64()?,
                        activity_rank: u8::try_from(row.get("activity_rank")?.as_u64()?).ok()?,
                        activity_seq: row.get("activity_seq")?.as_u64()?,
                        reference_time: row.get("reference_time")?.as_i64()?,
                        run_ids: row
                            .get("run_ids")
                            .and_then(serde_json::Value::as_array)
                            .map(|ids| ids.iter().filter_map(serde_json::Value::as_u64).collect())
                            .unwrap_or_default(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let next = value.get("next").and_then(|next| {
        Some(ActivityCursor {
            activity_utc: next.get("activity_utc")?.as_i64()?,
            activity_rank: u8::try_from(next.get("activity_rank")?.as_u64()?).ok()?,
            id: next.get("id")?.as_u64()?,
        })
    });
    let metrics = value.get("metrics");
    let metric = |name: &str| {
        metrics
            .and_then(|value| value.get(name))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize
    };
    Ok(HistoryPage {
        contract,
        rows,
        next,
        total: value
            .get("total")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize,
        unread: value
            .get("unread")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as usize,
        metrics: PageMetrics {
            occurrence_rows: metric("occurrence_rows"),
            run_rows: metric("run_rows"),
            fullscan_steps: metric("fullscan_steps"),
            page_vm_steps: metric("page_vm_steps"),
            total_count_vm_steps: metric("total_count_vm_steps"),
            unread_count_vm_steps: metric("unread_count_vm_steps"),
            body_reads: metric("body_reads") as u64,
        },
    })
}

fn remote_body(api: &RemoteApi, run_id: u64) -> Result<Option<String>, String> {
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
}

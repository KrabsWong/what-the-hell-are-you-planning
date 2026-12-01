//! Idle cross-device refresh for cloud-primary storage.
//!
//! The background thread makes one cheap `/v1/changes` call per interval and
//! downloads a full snapshot only when another device committed something.
//! The UI replaces the in-memory store only while the workspace is idle.

use crate::domain::Store;
use crate::remote_storage::RemoteRuntime;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

const REFRESH_INTERVAL_SEC: u64 = 30;

pub(crate) enum RemoteRefreshEvent {
    Refreshed {
        base_rev: u64,
        server_rev: u64,
        store: Store,
        meta_cache: BTreeMap<String, Value>,
    },
    Failed {
        message: String,
    },
}

pub(crate) struct RemoteRefresh {
    active: AtomicBool,
    idle: Arc<AtomicBool>,
    wake: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    events: Receiver<RemoteRefreshEvent>,
}

impl RemoteRefresh {
    pub(crate) fn start(runtime: RemoteRuntime) -> Result<Self, String> {
        let idle = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, events) = mpsc::channel();
        let thread_idle = idle.clone();
        let thread_wake = wake.clone();
        let thread_stop = stop.clone();
        thread::Builder::new()
            .name("remote-refresh".into())
            .spawn(move || {
                loop {
                    let mut waited = 0;
                    while waited < REFRESH_INTERVAL_SEC {
                        thread::sleep(Duration::from_secs(1));
                        if thread_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if thread_wake.swap(false, Ordering::Relaxed) {
                            break;
                        }
                        waited += 1;
                    }
                    if thread_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    if !thread_idle.load(Ordering::Relaxed) {
                        continue;
                    }
                    match refresh(&runtime) {
                        Ok(Some((base_rev, server_rev, store, meta_cache))) => {
                            if sender
                                .send(RemoteRefreshEvent::Refreshed {
                                    base_rev,
                                    server_rev,
                                    store,
                                    meta_cache,
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Ok(None) => {}
                        Err(message) => {
                            if sender.send(RemoteRefreshEvent::Failed { message }).is_err() {
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|error| format!("Cannot start cloud refresh: {error}"))?;
        Ok(Self {
            active: AtomicBool::new(false),
            idle,
            wake,
            stop,
            events,
        })
    }

    pub(crate) fn set_active(&self, active: bool) {
        let was_active = self.active.swap(active, Ordering::Relaxed);
        if active && !was_active {
            self.wake.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn wake_now(&self) {
        self.wake.store(true, Ordering::Relaxed);
    }

    pub(crate) fn set_idle(&self, idle: bool) {
        self.idle.store(idle, Ordering::Relaxed);
    }

    pub(crate) fn try_recv(&self) -> Option<RemoteRefreshEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for RemoteRefresh {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn refresh(
    runtime: &RemoteRuntime,
) -> Result<Option<(u64, u64, Store, BTreeMap<String, Value>)>, String> {
    let since = runtime.rev();
    let changes = runtime
        .api
        .changes(since)
        .map_err(|error| format!("Cannot check for remote changes: {error}"))?;
    match decide(&changes, since, runtime.config.device_id)? {
        Decision::UpToDate => Ok(None),
        Decision::OwnOnly { server_rev } => {
            runtime.set_rev(server_rev);
            Ok(None)
        }
        Decision::Refresh => {
            let (server_rev, store, meta_cache) = runtime.hydrate_from_server()?;
            Ok(Some((since, server_rev, store, meta_cache)))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    UpToDate,
    OwnOnly { server_rev: u64 },
    Refresh,
}

fn decide(changes: &Value, since: u64, device_id: u32) -> Result<Decision, String> {
    let server_rev = changes
        .get("server_rev")
        .and_then(Value::as_u64)
        .ok_or("Remote changes response did not include server_rev.")?;
    if server_rev <= since {
        return Ok(Decision::UpToDate);
    }
    if changes
        .get("full_refresh")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(Decision::Refresh);
    }
    if only_own_commits(changes, device_id) {
        return Ok(Decision::OwnOnly { server_rev });
    }
    Ok(Decision::Refresh)
}

fn only_own_commits(changes: &Value, device_id: u32) -> bool {
    let Some(commits) = changes.get("commits").and_then(Value::as_array) else {
        return false;
    };
    !commits.is_empty()
        && commits.iter().all(|commit| {
            commit.get("device_id").and_then(Value::as_u64) == Some(u64::from(device_id))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unchanged_revision_needs_no_download() {
        let changes = json!({ "server_rev": 4, "commits": [] });
        assert_eq!(decide(&changes, 4, 1).unwrap(), Decision::UpToDate);
    }

    #[test]
    fn own_commits_advance_without_downloading_a_snapshot() {
        let changes = json!({
            "server_rev": 6,
            "full_refresh": false,
            "commits": [
                { "server_rev": 5, "device_id": 1 },
                { "server_rev": 6, "device_id": 1 }
            ]
        });
        assert_eq!(
            decide(&changes, 4, 1).unwrap(),
            Decision::OwnOnly { server_rev: 6 }
        );
    }

    #[test]
    fn peer_commit_requires_a_snapshot() {
        let changes = json!({
            "server_rev": 6,
            "full_refresh": false,
            "commits": [
                { "server_rev": 5, "device_id": 1 },
                { "server_rev": 6, "device_id": 2 }
            ]
        });
        assert_eq!(decide(&changes, 4, 1).unwrap(), Decision::Refresh);
    }

    #[test]
    fn truncated_history_requires_a_snapshot() {
        let changes = json!({
            "server_rev": 40,
            "full_refresh": true,
            "commits": []
        });
        assert_eq!(decide(&changes, 2, 1).unwrap(), Decision::Refresh);
    }

    #[test]
    fn missing_commit_list_requires_a_snapshot() {
        let changes = json!({ "server_rev": 8, "full_refresh": false });
        assert_eq!(decide(&changes, 4, 1).unwrap(), Decision::Refresh);
    }
}

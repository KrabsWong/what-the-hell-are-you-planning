//! Read-only startup reconciliation and explicit resumption of previously started goals.
use crate::opencode;
use planning_core::domain::{AgentRun, Store};

use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::mpsc,
    time::Instant,
};

pub use planning_core::recovery_state::SessionCheck;
#[derive(Default)]
pub struct Recovery {
    pub checks: BTreeMap<u64, SessionCheck>,
    pub receiver: Option<mpsc::Receiver<(u64, SessionCheck)>>,
    pub next_check: Option<Instant>,
    pub queue: Vec<(u64, Vec<u64>)>,
}

// OpenCode 2.2 can store the CLI argument as a quoted string, twice. Match
// only exact encodings of this request; never accept substrings or unrelated turns.
pub fn request_matches(text: &str, prompt: &str) -> bool {
    if text == prompt {
        return true;
    }
    let quoted = format!("\"{}\"", prompt.replace('"', "\\\""));
    text == quoted || text == format!("{quoted} {quoted}")
}

// A session can contain several attempts. Never import a previous attempt's result.
pub fn parse_transcript(value: &Value, prompt: &str) -> Result<SessionCheck, String> {
    let value = value.get("data").unwrap_or(value);
    let messages = value
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("Unsupported session transcript")?;
    let Some(start) = messages.iter().rposition(|m| {
        m["type"] == "user"
            && m["text"]
                .as_str()
                .is_some_and(|text| request_matches(text, prompt))
    }) else {
        return Err(
            "The saved request was not found in this session. Review before retrying.".into(),
        );
    };
    if messages[start + 1..].iter().any(|m| m["type"] == "user") {
        return Err("This session contains a newer request. Review before retrying.".into());
    }
    let tail = &messages[start + 1..];
    let Some(idle) = tail.last().filter(|m| m["type"] == "idle") else {
        return Ok(SessionCheck::Stopped);
    };
    if idle["outcome"] != "succeeded" {
        return Ok(SessionCheck::Stopped);
    }
    let output = tail
        .iter()
        .rev()
        .find(|m| m["type"] == "assistant")
        .and_then(|m| m["content"].as_array())
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.trim().is_empty())
        .ok_or("Completed session has no final text")?;
    Ok(SessionCheck::Complete(output))
}
pub fn inspect(executable: &Path, run: &AgentRun) -> SessionCheck {
    inspect_in(executable, run, None, None)
}

pub fn inspect_in(
    executable: &Path,
    run: &AgentRun,
    lease_dir: Option<&Path>,
    event_dir: Option<&Path>,
) -> SessionCheck {
    if run.agent == "Codex" {
        return inspect_codex_in(run, lease_dir);
    }
    let Some(session) = &run.session_id else {
        return SessionCheck::Stopped;
    };
    let has_runtime_meta = event_dir
        .and_then(|dir| opencode::read_run_meta(dir, run.id))
        .is_some();
    // Queued work has no admitted prompt to reconcile unless a detached process
    // already wrote runtime metadata before the crash.
    if run.started_at.is_empty() && !has_runtime_meta {
        return SessionCheck::Stopped;
    }
    let directory = Path::new(&run.directory);
    let result = (|| -> Result<SessionCheck, String> {
        let canonical = directory.canonicalize().map_err(|e| e.to_string())?;
        let request = opencode::Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: executable.into(),
            directory: canonical,
            model: String::new(),
            prompt: String::new(),
            title: String::new(),
            files: vec![],
            session_id: Some(session.clone()),
        };
        // Check both the workspace lease and the legacy /tmp lease first.
        // The child inherits the lease even when its original UI process crashes.
        #[cfg(unix)]
        let mut _leases = Vec::new();
        #[cfg(unix)]
        for dir in [lease_dir, None] {
            if dir.is_none() && lease_dir.is_none() {
                // Avoid double-checking None when lease_dir is None.
                if !_leases.is_empty() {
                    continue;
                }
            }
            match opencode::lock_session_in(&request, dir) {
                Ok(lease) => _leases.push(lease),
                Err(error) if error.starts_with("This OpenCode session is still running") => {
                    return Ok(SessionCheck::Running);
                }
                Err(error) => return Err(error),
            }
        }
        // Fast path: if the detached child finished writing a complete direct
        // file-backed event log, import it directly without calling the CLI.
        if let Some(output) =
            event_dir.and_then(|dir| opencode::parse_event_log_output(dir, run.id, false))
        {
            return Ok(SessionCheck::Complete(output));
        }
        let active: Value = serde_json::from_str(&opencode::capture(
            executable,
            directory,
            &["api", "session.active"],
        )?)
        .map_err(|e| e.to_string())?;
        let active = active["data"]
            .as_object()
            .ok_or("Unsupported session activity response")?;
        if active.contains_key(session) {
            return Ok(SessionCheck::Running);
        }
        let raw = opencode::capture(executable, directory, &["session", "export", session])?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        parse_transcript(&value, &run.prompt)
    })();
    result.unwrap_or_else(SessionCheck::Unknown)
}
// Every Codex child inherits an attempt lease, including before thread.started.
// Recovery deliberately avoids reading Codex's private rollout schema. Once stopped,
// the saved thread ID can be resumed explicitly by the normal dispatcher.
pub fn inspect_codex(run: &AgentRun) -> SessionCheck {
    inspect_codex_in(run, None)
}

pub fn inspect_codex_in(run: &AgentRun, lease_dir: Option<&Path>) -> SessionCheck {
    if run.started_at.is_empty() {
        return SessionCheck::Stopped;
    }
    let directory = match Path::new(&run.directory).canonicalize() {
        Ok(path) => path,
        Err(error) => {
            return SessionCheck::Unknown(format!(
                "Cannot inspect Codex working directory: {error}"
            ));
        }
    };
    let request = opencode::Request {
        agent: None,
        browser_executable: None,
        gateway_url: None,
        executable: Default::default(),
        directory,
        model: run.model.clone(),
        prompt: run.prompt.clone(),
        title: run.task_title.clone(),
        files: vec![],
        session_id: run.session_id.clone(),
    };
    #[cfg(unix)]
    {
        for dir in [lease_dir, None] {
            match crate::codex::lock_attempt_in(&request, dir) {
                Ok(_lease) => {}
                Err(error) if error.contains("session is still running") => {
                    return SessionCheck::Running;
                }
                Err(error) => return SessionCheck::Unknown(error),
            }
            if lease_dir.is_none() {
                break;
            }
        }
        SessionCheck::Stopped
    }
    #[cfg(not(unix))]
    {
        let _ = (request, lease_dir);
        SessionCheck::Stopped
    }
}

/// Running rows with no live child process are stale after a lost completion
/// event. They must become recovery candidates instead of occupying a task and
/// blocking a fresh attempt with a duplicate run ID.
pub fn orphaned_running_ids(store: &Store, active: &[u64], queued: &[u64]) -> Vec<u64> {
    store
        .runs()
        .iter()
        .filter(|run| {
            run.status == "Running" && !active.contains(&run.id) && !queued.contains(&run.id)
        })
        .map(|run| run.id)
        .collect()
}

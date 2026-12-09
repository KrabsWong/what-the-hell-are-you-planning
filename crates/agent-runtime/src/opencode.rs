//! Local CLI worker and OpenCode adapter. GPUI only drains typed events.
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

pub const MAX_LOG_CHARS: usize = 500;

#[derive(Debug)]
pub enum Event {
    Log(String),
    Text(String),
    Session(String),
    BrowserBlocked(String),
    Finished {
        code: Option<i32>,
        cancelled: bool,
        error: Option<String>,
    },
}
#[derive(Clone, Debug)]
pub struct Request {
    /// Optional CLI agent name. The application currently leaves this empty so
    /// the CLI uses its configured default. This is not a read-only or
    /// tool-permission policy.
    pub agent: Option<String>,
    pub browser_executable: Option<PathBuf>,
    pub gateway_url: Option<String>,
    pub executable: PathBuf,
    pub directory: PathBuf,
    pub model: String,
    pub prompt: String,
    pub title: String,
    pub files: Vec<PathBuf>,
    pub session_id: Option<String>,
}
pub struct Running {
    pub events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    pid: Arc<AtomicU32>,
    done: Receiver<()>,
}
impl Running {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        kill_group(self.pid.load(Ordering::SeqCst));
    }
    pub fn stop_and_wait(&self, timeout: Duration) -> (bool, Vec<Event>) {
        self.cancel();
        let deadline = Instant::now() + timeout;
        let mut pending = vec![];
        loop {
            // Prevent a full UI event queue from blocking child cleanup during app exit.
            pending.extend(self.events.try_iter());
            match self.done.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => {
                    pending.extend(self.events.try_iter());
                    return (true, pending);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if Instant::now() >= deadline {
                kill_group(self.pid.load(Ordering::SeqCst));
                return (false, pending);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub use planning_core::opencode::{new_session_id, timestamp, valid_model};
pub fn detect_executable() -> String {
    let mut paths: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("opencode"))
                .collect()
        })
        .unwrap_or_default();
    paths.extend([
        PathBuf::from("/opt/homebrew/bin/opencode"),
        PathBuf::from("/usr/local/bin/opencode"),
    ]);
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".opencode/bin/opencode"));
    }
    paths
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "opencode".into())
}

#[derive(Clone, Debug)]
pub struct RunRuntimePaths {
    pub run_id: u64,
    pub lease_dir: PathBuf,
    pub event_dir: PathBuf,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RunMeta {
    pub run_id: u64,
    pub session_id: Option<String>,
    pub pid: u32,
    pub process_started_at: i64,
    pub directory: String,
}

pub fn event_log_path(event_dir: &Path, run_id: u64) -> PathBuf {
    event_dir.join(format!("{run_id}.jsonl"))
}

pub fn stderr_log_path(event_dir: &Path, run_id: u64) -> PathBuf {
    event_dir.join(format!("{run_id}.stderr.log"))
}

pub fn meta_path(event_dir: &Path, run_id: u64) -> PathBuf {
    event_dir.join(format!("{run_id}.meta.json"))
}

pub fn read_run_meta(event_dir: &Path, run_id: u64) -> Option<RunMeta> {
    let raw = std::fs::read_to_string(meta_path(event_dir, run_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn cleanup_run_event_files(event_dir: &Path, run_id: u64) {
    for path in [
        event_log_path(event_dir, run_id),
        stderr_log_path(event_dir, run_id),
        meta_path(event_dir, run_id),
    ] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
pub fn lock_session(request: &Request) -> Result<Option<std::fs::File>, String> {
    lock_session_in(request, None)
}

#[cfg(unix)]
pub fn lock_session_in(
    request: &Request,
    lease_dir: Option<&Path>,
) -> Result<Option<std::fs::File>, String> {
    planning_core::session_lock::lock(&request.directory, request.session_id.as_deref(), lease_dir)
}

pub fn start(request: Request) -> Result<Running, String> {
    start_adapter(request, false, None)
}

pub fn start_codex(request: Request) -> Result<Running, String> {
    start_adapter(request, true, None)
}

pub fn start_with_runtime(
    request: Request,
    codex: bool,
    runtime: Option<RunRuntimePaths>,
) -> Result<Running, String> {
    start_adapter(request, codex, runtime)
}

fn start_adapter(
    mut request: Request,
    codex: bool,
    runtime: Option<RunRuntimePaths>,
) -> Result<Running, String> {
    if !request.directory.is_absolute() || !request.directory.is_dir() {
        return Err("Choose an existing absolute project folder before running.".into());
    }
    request.directory = request
        .directory
        .canonicalize()
        .map_err(|e| format!("Cannot resolve project folder: {e}"))?;
    if !(if codex {
        crate::codex::valid_model(&request.model)
    } else {
        valid_model(&request.model)
    }) {
        return Err("Choose a valid model for the selected agent.".into());
    }
    #[cfg(unix)]
    let lease_dir = runtime.as_ref().map(|paths| paths.lease_dir.as_path());
    #[cfg(unix)]
    let session_lock = if codex {
        crate::codex::lock_attempt_in(&request, lease_dir)?
    } else {
        lock_session_in(&request, lease_dir)?
    };
    let (tx, rx) = mpsc::sync_channel(128);
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let pid = Arc::new(AtomicU32::new(0));
    let worker_pid = pid.clone();
    let (done_tx, done) = mpsc::channel();
    thread::Builder::new()
        .name(if codex { "codex-run" } else { "opencode-run" }.into())
        .spawn(move || {
            run_worker(
                request,
                codex,
                runtime,
                worker_cancel,
                worker_pid,
                tx,
                #[cfg(unix)]
                session_lock,
            );
            let _ = done_tx.send(());
        })
        .map_err(|e| format!("Cannot start worker: {e}"))?;
    Ok(Running {
        events: rx,
        cancel,
        pid,
        done,
    })
}
fn command(executable: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}
fn kill_group(pid: u32) {
    #[cfg(unix)]
    if pid > 0 {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}
fn terminate(child: &mut Child) {
    kill_group(child.id());
    let _ = child.kill();
}
fn finish_reader<T>(reader: thread::JoinHandle<T>) -> Option<T> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !reader.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if reader.is_finished() {
        reader.join().ok()
    } else {
        None
    }
}
#[cfg(unix)]
fn inherit_session_lock(cmd: &mut Command, file: &std::fs::File) {
    use std::os::unix::{io::AsRawFd, process::CommandExt};
    let fd = file.as_raw_fd();
    // The CLI keeps the lease after a force-quit. A new app cannot resume the same
    // session while the orphan is still working. Normal group cleanup releases it.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn create_private_stream_file(path: &Path) -> Result<std::fs::File, String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .map_err(|e| format!("Cannot create run stream file {}: {e}", path.display()))
}

fn write_run_meta(event_dir: &Path, meta: &RunMeta) {
    let target = meta_path(event_dir, meta.run_id);
    let tmp = event_dir.join(format!("{}.meta.json.tmp", meta.run_id));
    if let Ok(json) = serde_json::to_vec_pretty(meta)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &target);
    }
}

fn run_worker(
    request: Request,
    codex: bool,
    runtime: Option<RunRuntimePaths>,
    cancel: Arc<AtomicBool>,
    pid: Arc<AtomicU32>,
    tx: SyncSender<Event>,
    #[cfg(unix)] session_lock: Option<std::fs::File>,
) {
    if cancel.load(Ordering::SeqCst) {
        let _ = tx.send(Event::Finished {
            code: None,
            cancelled: true,
            error: None,
        });
        return;
    }
    let mut cmd = command(&request.executable);
    cmd.current_dir(&request.directory)
        .env("PWD", &request.directory);
    // Both CLIs inherit this into their MCP children. Settings may hold the
    // gateway credentials outside the workspace; env overrides still win.
    if let Some((url, token)) = crate::search::gateway_credentials() {
        cmd.env(crate::search::GATEWAY_URL_ENV, url);
        cmd.env(crate::search::GATEWAY_TOKEN_ENV, token);
    }
    let agent = if codex { "Codex" } else { "OpenCode" };
    // Codex reads the prompt from stdin and takes the positional "-" last, so
    // `--output-last-message` must be appended before that positional argument.
    let final_output = if codex {
        match crate::codex::FinalOutput::create() {
            Ok(output) => {
                crate::codex::configure_command_with_output(
                    &mut cmd,
                    &request,
                    Some(output.0.as_path()),
                );
                Some(output)
            }
            Err(error) => {
                let _ = tx.send(Event::Finished {
                    code: None,
                    cancelled: false,
                    error: Some(error),
                });
                return;
            }
        }
    } else {
        if supports_standalone(&request.executable) {
            cmd.arg("--standalone");
        }
        cmd.args([
            "run",
            "--format",
            "json",
            "--model",
            &request.model,
            "--agent",
            request.agent.as_deref().unwrap_or("build"),
            "--title",
            &request.title,
        ]);
        if let Some(session) = &request.session_id
            && (supports_standalone(&request.executable) || !session.starts_with("ses_tm"))
        {
            cmd.arg("--session").arg(session);
        }
        for file in &request.files {
            cmd.arg("--file").arg(file);
        }
        cmd.arg("--").arg(&request.prompt);
        None
    };
    #[cfg(unix)]
    if let Some(file) = &session_lock {
        inherit_session_lock(&mut cmd, file);
    }
    let file_streams = if let Some(paths) = &runtime {
        if let Err(e) = std::fs::create_dir_all(&paths.event_dir) {
            let _ = tx.send(Event::Finished {
                code: None,
                cancelled: false,
                error: Some(format!("Cannot create run event directory: {e}")),
            });
            return;
        }
        let out_path = event_log_path(&paths.event_dir, paths.run_id);
        let err_path = stderr_log_path(&paths.event_dir, paths.run_id);
        let out_file = match create_private_stream_file(&out_path) {
            Ok(file) => file,
            Err(error) => {
                let _ = tx.send(Event::Finished {
                    code: None,
                    cancelled: false,
                    error: Some(error),
                });
                return;
            }
        };
        let err_file = match create_private_stream_file(&err_path) {
            Ok(file) => file,
            Err(error) => {
                let _ = tx.send(Event::Finished {
                    code: None,
                    cancelled: false,
                    error: Some(error),
                });
                return;
            }
        };
        // Redirecting directly to regular files guarantees the child never receives
        // SIGPIPE if the app exits unexpectedly, and preserves the full event log
        // on disk for crash recovery.
        cmd.stdout(Stdio::from(out_file));
        cmd.stderr(Stdio::from(err_file));
        Some((paths.event_dir.clone(), paths.run_id, out_path, err_path))
    } else {
        None
    };
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = tx.send(Event::Finished {
                code: None,
                cancelled: false,
                error: Some(format!("Cannot start {agent}: {e}")),
            });
            return;
        }
    };
    let child_pid = child.id();
    pid.store(child_pid, Ordering::SeqCst);
    if let Some((event_dir, run_id, _, _)) = &file_streams {
        write_run_meta(
            event_dir,
            &RunMeta {
                run_id: *run_id,
                session_id: request.session_id.clone(),
                pid: child_pid,
                process_started_at: chrono::Utc::now().timestamp(),
                directory: request.directory.to_string_lossy().into_owned(),
            },
        );
    }
    let prompt_writer = if codex {
        let mut stdin = child.stdin.take().unwrap();
        let prompt = crate::codex::input_prompt(&request);
        Some(thread::spawn(move || stdin.write_all(prompt.as_bytes())))
    } else {
        None
    };
    let failed = Arc::new(AtomicBool::new(false));
    let out_failed = failed.clone();
    let err_failed = failed.clone();
    let child_exited = Arc::new(AtomicBool::new(false));
    let (out, err) = if let Some((_, _, out_path, err_path)) = file_streams {
        let out_tx = tx.clone();
        let err_tx = tx.clone();
        let out_cancel = cancel.clone();
        let out_pid = pid.clone();
        let out_done = child_exited.clone();
        let out = thread::spawn(move || {
            tail_events_file(
                &out_path, false, out_tx, out_cancel, out_pid, codex, out_failed, out_done,
            )
        });
        let err_cancel = cancel.clone();
        let err_pid = pid.clone();
        let err_done = child_exited.clone();
        let err = thread::spawn(move || {
            tail_events_file(
                &err_path, true, err_tx, err_cancel, err_pid, codex, err_failed, err_done,
            )
        });
        (out, err)
    } else {
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out_tx = tx.clone();
        let err_tx = tx.clone();
        let out_cancel = cancel.clone();
        let out_pid = pid.clone();
        let out = thread::spawn(move || {
            read_events(
                stdout, false, out_tx, out_cancel, out_pid, codex, out_failed,
            )
        });
        let err_cancel = cancel.clone();
        let err_pid = pid.clone();
        let err = thread::spawn(move || {
            read_events(stderr, true, err_tx, err_cancel, err_pid, codex, err_failed)
        });
        (out, err)
    };
    let (status, cancelled) = loop {
        if cancel.load(Ordering::SeqCst) {
            terminate(&mut child);
            break (child.wait(), true);
        }
        match child.try_wait() {
            Ok(Some(status)) => break (Ok(status), false),
            Ok(None) => thread::sleep(Duration::from_millis(40)),
            Err(e) => {
                terminate(&mut child);
                let _ = child.wait();
                break (Err(e), false);
            }
        }
    };
    // A tool can leave descendants holding pipes after the CLI exits. Clean this owned group
    // and bound stream teardown so neither normal completion nor cancellation can hang the UI.
    kill_group(child.id());
    child_exited.store(true, Ordering::SeqCst);
    let streams_closed = finish_reader(out).is_some() & finish_reader(err).is_some();
    pid.store(0, Ordering::SeqCst);
    let (code, mut error) = match status {
        Ok(status) => (status.code(), None),
        Err(e) => (None, Some(e.to_string())),
    };
    if let Some(writer) = prompt_writer {
        let delivered = matches!(finish_reader(writer), Some(Ok(())));
        // A broken stdin pipe only explains the failure when the CLI itself
        // exited cleanly and reported nothing else. A failed turn stays primary.
        if !delivered && !cancelled && code == Some(0) && error.is_none() {
            error = Some("Could not deliver the complete prompt to Codex.".into());
        }
    }
    if failed.load(Ordering::SeqCst) && error.is_none() {
        error = Some(format!("{agent} reported a failed turn; see run logs."));
    }
    if !streams_closed {
        error = Some(format!(
            "{agent} output pipes did not close; stream cleanup timed out."
        ));
    }
    if let Some(output) = final_output {
        match output.read() {
            Ok(text) if !text.trim().is_empty() => {
                let _ = tx.send(Event::Text(text));
            }
            Ok(_) if !cancelled && error.is_none() && code == Some(0) => {
                error = Some("Codex completed without a final response.".into());
            }
            Err(read_error) if !cancelled && error.is_none() => {
                error = Some(read_error);
            }
            _ => {}
        }
    }
    let _ = tx.send(Event::Finished {
        code,
        cancelled,
        error,
    });
}
fn dispatch_event_line(
    line: &str,
    stderr: bool,
    tx: &SyncSender<Event>,
    cancel: &Arc<AtomicBool>,
    pid: &Arc<AtomicU32>,
    codex: bool,
    failed: &Arc<AtomicBool>,
) -> bool {
    if stderr {
        if !line.trim().is_empty()
            && tx
                .send(Event::Log(format!(
                    "[stderr] {}",
                    clip(line.trim(), MAX_LOG_CHARS)
                )))
                .is_err()
        {
            return false;
        }
        return true;
    }
    let events = if codex {
        if crate::codex::is_failure(line) {
            failed.store(true, Ordering::SeqCst);
        }
        crate::codex::parse_event(line)
    } else {
        parse_event(line)
    };
    if events.iter().any(|e| matches!(e, Event::BrowserBlocked(_))) {
        // Stop before waiting for the UI to drain its event queue.
        cancel.store(true, Ordering::SeqCst);
        kill_group(pid.load(Ordering::SeqCst));
    }
    for event in events {
        // Codex may emit commentary agent messages. Only --output-last-message
        // supplies the final structured response consumed by the workflow.
        if codex && matches!(event, Event::Text(_)) {
            continue;
        }
        if tx.send(event).is_err() {
            return false;
        }
    }
    true
}

fn read_events(
    input: impl Read,
    stderr: bool,
    tx: SyncSender<Event>,
    cancel: Arc<AtomicBool>,
    pid: Arc<AtomicU32>,
    codex: bool,
    failed: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(input);
    loop {
        // Bound a single diagnostic/event, including output produced by tools.
        let mut bytes = Vec::new();
        match reader
            .by_ref()
            .take(1024 * 1024)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&bytes);
                if !dispatch_event_line(&line, stderr, &tx, &cancel, &pid, codex, &failed) {
                    break;
                }
            }
            Err(e) => {
                let _ = tx.send(Event::Log(format!("[stream error] {e}")));
                break;
            }
        }
    }
}

fn tail_events_file(
    path: &Path,
    stderr: bool,
    tx: SyncSender<Event>,
    cancel: Arc<AtomicBool>,
    pid: Arc<AtomicU32>,
    codex: bool,
    failed: Arc<AtomicBool>,
    child_exited: Arc<AtomicBool>,
) {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) => {
            let _ = tx.send(Event::Log(format!("[stream error] {e}")));
            return;
        }
    };
    let mut reader = BufReader::new(file);
    let mut pending = Vec::new();
    let mut offset: u64 = 0;
    loop {
        let mut chunk = Vec::new();
        match reader
            .by_ref()
            .take(1024 * 1024)
            .read_until(b'\n', &mut chunk)
        {
            Ok(0) => {
                if child_exited.load(Ordering::SeqCst) {
                    if !pending.is_empty() {
                        let line = String::from_utf8_lossy(&pending);
                        let _ =
                            dispatch_event_line(&line, stderr, &tx, &cancel, &pid, codex, &failed);
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(25));
                let _ = reader.seek(SeekFrom::Start(offset));
            }
            Ok(n) => {
                offset = offset.saturating_add(n as u64);
                let ends_newline = chunk.ends_with(b"\n");
                pending.extend_from_slice(&chunk);
                if ends_newline || pending.len() >= 1024 * 1024 {
                    let line = String::from_utf8_lossy(&pending);
                    let keep_going =
                        dispatch_event_line(&line, stderr, &tx, &cancel, &pid, codex, &failed);
                    pending.clear();
                    if !keep_going {
                        break;
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(Event::Log(format!("[stream error] {e}")));
                break;
            }
        }
    }
}

/// Extract completed OpenCode output from a direct file-backed event log when the
/// stream contains a clean terminal finish marker and non-empty assistant text.
/// Returns `None` if the file is missing, incomplete, or recorded an error so
/// recovery can fall back to `opencode session export` or report `Stopped`.
pub fn parse_event_log_output(event_dir: &Path, run_id: u64, codex: bool) -> Option<String> {
    if codex {
        return None;
    }
    const MAX_LOG_BYTES: u64 = 32 * 1024 * 1024;
    let path = event_log_path(event_dir, run_id);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_LOG_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    let mut output = String::new();
    let mut clean_finish = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "error" {
            return None;
        }
        if kind == "step_finish" {
            let reason = value["part"]["reason"].as_str().unwrap_or("");
            if matches!(reason, "stop" | "end_turn" | "finished" | "completed") {
                clean_finish = true;
            } else if matches!(reason, "tool-calls" | "tool_calls") {
                clean_finish = false;
            } else if matches!(reason, "error" | "cancelled" | "aborted") {
                return None;
            }
        }
        for event in parse_event(trimmed) {
            match event {
                Event::BrowserBlocked(_) => return None,
                Event::Text(text) => {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(&text);
                }
                _ => {}
            }
        }
    }
    if clean_finish && !output.trim().is_empty() {
        Some(output)
    } else {
        None
    }
}
pub fn parse_event(line: &str) -> Vec<Event> {
    let line = line.trim();
    if line.is_empty() {
        return vec![];
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    let mut events = vec![];
    if let Some(session) = value.get("sessionID").and_then(Value::as_str) {
        events.push(Event::Session(session.into()));
    }
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("event");
    let part = &value["part"];
    if matches!(kind, "tool_use" | "tool")
        && matches!(part["tool"].as_str(), Some("shell" | "bash"))
    {
        let command = part["state"]["input"]["command"].as_str().unwrap_or("");
        let args: Vec<_> = command.split_whitespace().collect();
        let ego_execution = args.windows(2).any(|args| {
            let executable = args[0].trim_matches(['\'', '"']);
            (executable == "ego-browser" || executable.ends_with("/ego-browser"))
                && args[1].trim_matches(['\'', '"']) == "nodejs"
        });
        let output = part["state"]["output"]
            .as_str()
            .or_else(|| part["state"]["error"].as_str())
            .unwrap_or("");
        // A browser-owned permission prompt is an explicit handoff, not a retryable fetch error.
        if ego_execution
            && output.trim_start().starts_with("Error: ")
            && output.contains(": A browser permission prompt")
            && output.contains("The user now controls this task space")
        {
            events.push(Event::BrowserBlocked(
                "ego(lite) needs your attention. Handle its browser permission prompt, then confirm before resuming the same research Space.".into(),
            ));
        }
    }
    if kind == "error" {
        events.push(Event::Log(clip(
            &format!("[error] {}", value.get("error").unwrap_or(&value)),
            MAX_LOG_CHARS,
        )));
    }
    if kind == "text"
        && let Some(text) = value["part"]["text"].as_str()
    {
        events.push(Event::Text(clip(text, 128_000)));
    }
    events
}
pub fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        format!(
            "{}\n… [truncated]",
            text.chars().take(limit).collect::<String>()
        )
    } else {
        text.into()
    }
}

fn is_native_binary(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    use std::io::Read;
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    magic == *b"\x7fELF"
        || matches!(
            magic,
            [0xfe, 0xed, 0xfa, 0xce | 0xcf]
                | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe]
        )
}

/// Resolve a configured executable, expanding a bare PATH name to its first
/// matching entry. Resolution keeps cache keys and canonicalization stable when
/// the setting is only a command name such as `opencode`.
fn resolve_executable(executable: &Path) -> Option<PathBuf> {
    if executable.as_os_str().is_empty() {
        return None;
    }
    let direct = executable.is_absolute() || executable.components().count() > 1;
    let candidates: Vec<PathBuf> = if direct {
        vec![executable.to_path_buf()]
    } else {
        std::env::var_os("PATH")
            .map(|value| {
                std::env::split_paths(&value)
                    .map(|directory| directory.join(executable))
                    .collect()
            })
            .unwrap_or_default()
    };
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn modified_marker(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

/// Fixture launchers written by tests are tiny shell stubs. Executing them with
/// `--help` would run the stubbed agent body instead of a CLI help screen, so
/// they are trusted without a probe. Real binaries and wrapper scripts are
/// still probed.
fn is_obvious_test_stub(path: &Path) -> bool {
    if is_native_binary(path) {
        return false;
    }
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if metadata.len() > 4096 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    if !matches!(Read::read_exact(&mut file, &mut magic), Ok(())) {
        return false;
    }
    magic == *b"#!"
}

/// Probe `--help` with a bounded timeout so a hung or interactive binary cannot
/// block discovery or run startup.
fn probe_standalone_support(executable: &Path) -> Option<String> {
    const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
    const PROBE_OUTPUT_LIMIT: u64 = 256 * 1024;
    let mut child = Command::new(executable)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let out_reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(stdout)
            .take(PROBE_OUTPUT_LIMIT)
            .read_to_string(&mut text);
        text
    });
    let err_reader = thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(stderr)
            .take(PROBE_OUTPUT_LIMIT)
            .read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let stdout = finish_reader(out_reader)?;
    let stderr = finish_reader(err_reader).unwrap_or_default();
    Some(format!("{stdout}\n{stderr}"))
}

/// OpenCode v2+ requires `--standalone` to bypass its background service,
/// whereas v1.x exits with `--help` when passed that unknown flag. Results are
/// cached by resolved path and modification time so an in-place CLI upgrade
/// re-probes instead of reusing a stale answer.
pub fn supports_standalone(executable: &Path) -> bool {
    type Cache = std::sync::Mutex<std::collections::HashMap<(PathBuf, u128), bool>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let Some(resolved) = resolve_executable(executable) else {
        return true;
    };
    // Canonical paths make the cache key stable across symlinked installations.
    let resolved = resolved.canonicalize().unwrap_or(resolved);
    let key = (resolved.clone(), modified_marker(&resolved));
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(&cached) = guard.get(&key)
    {
        return cached;
    }
    let supported = if is_obvious_test_stub(&resolved) {
        true
    } else {
        match probe_standalone_support(&resolved) {
            Some(help) if help.trim().is_empty() => true,
            Some(help) => help.contains("--standalone"),
            // A probe that cannot run or times out must not disable modern
            // defaults; the run path then behaves as it did before probing.
            None => true,
        }
    };
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, supported);
    }
    supported
}

pub fn discover(executable: &Path, directory: &Path) -> Result<(String, Vec<String>), String> {
    let version = capture(executable, directory, &["--version"])?;
    let raw = if supports_standalone(executable) {
        capture(executable, directory, &["--standalone", "models"])?
    } else {
        capture(executable, directory, &["models"])?
    };
    let mut models: Vec<_> = raw
        .lines()
        .map(str::trim)
        .filter(|line| valid_model(line))
        .map(str::to_owned)
        .collect();
    models.sort();
    models.dedup();
    if models.is_empty() {
        return Err("OpenCode returned no models. Configure a provider with opencode auth login, then refresh.".into());
    }
    Ok((version.trim().into(), models))
}
pub fn capture(executable: &Path, directory: &Path, args: &[&str]) -> Result<String, String> {
    capture_local(executable, directory, args, false)
}

pub fn capture_diagnostics(
    executable: &Path,
    directory: &Path,
    args: &[&str],
) -> Result<String, String> {
    capture_local(executable, directory, args, true)
}

fn capture_local(
    executable: &Path,
    directory: &Path,
    args: &[&str],
    include_diagnostics: bool,
) -> Result<String, String> {
    // OpenCode can exit before flushing large piped exports. A regular file
    // makes stdout writes synchronous; unlink it immediately to keep transcripts private.
    use std::os::unix::fs::OpenOptionsExt;
    let path = std::env::temp_dir().join(format!("task-manager-capture-{}", new_session_id()));
    let mut out = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("Cannot capture OpenCode output: {e}"))?;
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    let mut child = command(executable)
        .current_dir(directory)
        .env("PWD", directory)
        .args(args)
        .stdout(Stdio::from(out.try_clone().map_err(|e| e.to_string())?))
        .spawn()
        .map_err(|e| format!("Cannot start OpenCode: {e}"))?;
    let mut err = child.stderr.take().unwrap();
    let stderr = thread::spawn(move || {
        let mut text = String::new();
        let _ = Read::by_ref(&mut err)
            .take(256 * 1024)
            .read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                terminate(&mut child);
                let _ = child.wait();
                break Err("Local command timed out after 30 seconds.".to_string());
            }
            Err(e) => {
                terminate(&mut child);
                let _ = child.wait();
                break Err(e.to_string());
            }
        }
    };
    kill_group(child.id());
    let err = finish_reader(stderr).ok_or("Local command diagnostics did not close.")?;
    let status = result?;
    if !status.success() {
        return Err(format!("Local command failed: {}", clip(err.trim(), 1000)));
    }
    const MAX_OUTPUT: u64 = 32 * 1024 * 1024;
    if out.metadata().map_err(|e| e.to_string())?.len() > MAX_OUTPUT {
        return Err("Local command output exceeds the 32 MiB capture limit.".into());
    }
    out.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut text = String::new();
    out.take(MAX_OUTPUT + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("Cannot read OpenCode output: {e}"))?;
    if text.len() as u64 > MAX_OUTPUT {
        return Err("Local command output exceeds the 32 MiB capture limit.".into());
    }
    if include_diagnostics {
        text.push_str(&err);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_preserves_large_unicode_json_using_file_stdout() {
        let output = capture(
            Path::new("/bin/sh"),
            &std::env::temp_dir(),
            &["-c", r#"test -f /dev/stdout || exit 9; printf '{"text":"'; awk 'BEGIN { for (i=0; i<100000; i++) printf "研究结果" }'; printf '"}'"#],
        ).unwrap();
        let value: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(value["text"].as_str().unwrap(), "研究结果".repeat(100000));
        assert!(
            capture(
                Path::new("/bin/sh"),
                &std::env::temp_dir(),
                &["-c", "printf 'export failed' >&2; exit 3"]
            )
            .unwrap_err()
            .contains("export failed")
        );
    }

    #[test]
    fn browser_permission_handoff_is_detected_only_in_tool_results() {
        let message = "Error: task.listTabs: A browser permission prompt for location access has appeared.\nThe user now controls this task space. Wait for the user to handle the prompt.";
        let tool = serde_json::json!({"type":"tool_use","part":{"tool":"shell","state":{"status":"completed","input":{"command":"cd /tmp && /Users/test/.local/bin/ego-browser nodejs < /tmp/task.mjs 2>&1 | head -60"},"output":message}}});
        assert!(
            parse_event(&tool.to_string())
                .iter()
                .any(|e| matches!(e, Event::BrowserBlocked(_)))
        );
        let text = serde_json::json!({"type":"text","part":{"text":message}});
        assert!(
            !parse_event(&text.to_string())
                .iter()
                .any(|e| matches!(e, Event::BrowserBlocked(_)))
        );
        let guide = serde_json::json!({"type":"tool_use","part":{"tool":"shell","state":{"input":{"command":message},"output":"Read the guide and stop when a permission prompt appears."}}});
        assert!(
            !parse_event(&guide.to_string())
                .iter()
                .any(|e| matches!(e, Event::BrowserBlocked(_)))
        );
        for (name, command) in [("read", ""), ("shell", "cat /tmp/old-browser-error.log")] {
            let historical = serde_json::json!({"type":"tool_use","part":{"tool":name,"state":{"input":{"command":command},"output":message}}});
            assert!(
                !parse_event(&historical.to_string())
                    .iter()
                    .any(|e| matches!(e, Event::BrowserBlocked(_)))
            );
        }
    }

    #[cfg(unix)]
    fn fake_script(body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "task-manager-runner-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("opencode");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        (dir, path)
    }
    #[cfg(unix)]
    #[test]
    fn codex_worker_streams_stdin_and_reports_failed_turn_even_with_zero_exit() {
        let (dir, executable) = fake_script(
            r#"cat > prompt.txt
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--output-last-message" ]; then shift; printf 'result' > "$1"; break; fi
  shift
done
printf '%s\n' '{"type":"thread.started","thread_id":"codex-thread"}' '{"type":"item.completed","item":{"type":"agent_message","text":"intermediate commentary"}}' '{"type":"turn.failed","error":{"message":"quota"}}'
"#,
        );
        let request = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test-model".into(),
            prompt: "研究\n".repeat(40_000),
            title: "Test".into(),
            files: vec![],
            session_id: None,
        };
        let worker = start_codex(request.clone()).unwrap();
        let mut session = None;
        let mut output = String::new();
        loop {
            match worker.events.recv_timeout(Duration::from_secs(5)).unwrap() {
                Event::Session(id) => session = Some(id),
                Event::Text(text) => output.push_str(&text),
                Event::Finished {
                    code,
                    error,
                    cancelled,
                } => {
                    assert_eq!(code, Some(0));
                    assert!(error.unwrap().contains("failed turn"));
                    assert!(!cancelled);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(session.as_deref(), Some("codex-thread"));
        assert_eq!(output, "result");
        assert_eq!(
            std::fs::read_to_string(dir.join("prompt.txt")).unwrap(),
            request.prompt
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn codex_first_attempt_is_leased_and_cancelled_without_session_id() {
        let (dir, executable) = fake_script("cat >/dev/null\necho ready >&2\nsleep 20");
        let request = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test-model".into(),
            prompt: "first attempt".into(),
            title: "Test".into(),
            files: vec![],
            session_id: None,
        };
        let worker = start_codex(request.clone()).unwrap();
        assert!(matches!(
            worker.events.recv_timeout(Duration::from_secs(3)).unwrap(),
            Event::Log(line) if line == "[stderr] ready"
        ));
        assert!(crate::codex::lock_attempt(&request).is_err());
        let (stopped, events) = worker.stop_and_wait(Duration::from_secs(5));
        assert!(stopped);
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Finished {
                cancelled: true,
                ..
            }
        )));
        assert!(crate::codex::lock_attempt(&request).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn explicit_sessions_resume_without_fork_and_exclude_duplicate_workers() {
        let (dir, executable) = fake_script(
            "printf '%s\\n' \"$@\" > args.txt\nprintf '%s\\n' '{\"type\":\"text\",\"part\":{\"text\":\"ready\"}}'\nsleep 20",
        );
        let session = new_session_id();
        let request = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test/model".into(),
            prompt: "resume from persisted context".into(),
            title: "Test".into(),
            files: vec![],
            session_id: Some(session.clone()),
        };
        let first = start(request.clone()).unwrap();
        assert!(matches!(
            first.events.recv_timeout(Duration::from_secs(3)).unwrap(),
            Event::Text(text) if text == "ready"
        ));
        let args = std::fs::read_to_string(dir.join("args.txt")).unwrap();
        assert!(args.contains(&format!("--session\n{session}\n")));
        assert!(!args.contains("--continue"));
        assert!(!args.contains("--fork"));
        assert!(
            start(request.clone())
                .err()
                .unwrap()
                .contains("still running")
        );
        let mut independent = request.clone();
        independent.session_id = Some(new_session_id());
        let second = start(independent).unwrap();
        assert!(matches!(
            second.events.recv_timeout(Duration::from_secs(3)).unwrap(),
            Event::Text(text) if text == "ready"
        ));
        assert!(first.stop_and_wait(Duration::from_secs(3)).0);
        let resumed = start(request).unwrap();
        assert!(resumed.stop_and_wait(Duration::from_secs(3)).0);
        assert!(second.stop_and_wait(Duration::from_secs(3)).0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn child_retains_session_lock_when_parent_lease_is_dropped() {
        let (dir, executable) = fake_script("sleep 20 &\necho ready\nwait");
        let request = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: executable.clone(),
            directory: dir.canonicalize().unwrap(),
            model: "test/model".into(),
            prompt: "test".into(),
            title: "test".into(),
            files: vec![],
            session_id: Some(new_session_id()),
        };
        let lease = lock_session(&request).unwrap().unwrap();
        let mut cmd = command(&executable);
        inherit_session_lock(&mut cmd, &lease);
        let mut child = cmd.spawn().unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        drop(lease);
        assert!(lock_session(&request).is_err());
        terminate(&mut child);
        child.wait().unwrap();
        // Descendants inherit the same lease; process group termination closes them too.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if lock_session(&request).is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "session lease remained after process cleanup"
            );
            thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn generated_session_ids_are_unique_and_have_opencode_prefix() {
        let a = new_session_id();
        let b = new_session_id();
        assert!(a.starts_with("ses_"));
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        assert_ne!(a, b);
    }

    #[cfg(unix)]
    #[test]
    fn streams_before_exit_and_cancels_its_process_group() {
        let (dir, executable) = fake_script(
            "printf '%s\\n' '{\"type\":\"text\",\"part\":{\"text\":\"live output\"}}'\nsleep 20",
        );
        let running = start(Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test/model".into(),
            prompt: "$(must-not-run)".into(),
            title: "Test".into(),
            files: vec![],
            session_id: None,
        })
        .unwrap();
        let event = running.events.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(event, Event::Text(text) if text == "live output"));
        running.cancel();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Event::Finished { cancelled, .. } = running
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                assert!(cancelled);
                break;
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn reports_failed_process_exit() {
        let (dir, executable) = fake_script("echo 'provider unavailable' >&2\nexit 7");
        let running = start(Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test/model".into(),
            prompt: "Test".into(),
            title: "Test".into(),
            files: vec![],
            session_id: None,
        })
        .unwrap();
        loop {
            if let Event::Finished {
                code, cancelled, ..
            } = running.events.recv_timeout(Duration::from_secs(3)).unwrap()
            {
                assert_eq!(code, Some(7));
                assert!(!cancelled);
                break;
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn inherited_output_pipes_do_not_keep_a_run_alive() {
        let (dir, executable) = fake_script(
            "test \"$PWD\" = \"$(pwd -P)\" || exit 9\nsleep 20 &\necho 'finished parent'\nexit 0",
        );
        let running = start(Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test/model".into(),
            prompt: "test".into(),
            title: "test".into(),
            files: vec![],
            session_id: None,
        })
        .unwrap();
        loop {
            if let Event::Finished { code, .. } =
                running.events.recv_timeout(Duration::from_secs(3)).unwrap()
            {
                assert_eq!(code, Some(0));
                break;
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn shutdown_waits_for_cleanup_even_when_log_queue_is_full() {
        let (dir, executable) = fake_script("while :; do echo busy; done");
        let running = start(Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable,
            directory: dir.clone(),
            model: "test/model".into(),
            prompt: "test".into(),
            title: "test".into(),
            files: vec![],
            session_id: None,
        })
        .unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(running.stop_and_wait(Duration::from_secs(3)).0);
        assert_eq!(running.pid.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn parses_native_events_and_filters_verbose_logs() {
        let events = parse_event(r#"{"type":"text","sessionID":"ses_123","part":{"text":"你好"}}"#);
        assert!(matches!(&events[0], Event::Session(id) if id == "ses_123"));
        assert!(matches!(&events[1], Event::Text(text) if text == "你好"));
        assert!(!events.iter().any(|e| matches!(e, Event::Log(_))));
        assert!(parse_event("plain diagnostic").is_empty());
        assert!(parse_event(r#"{"type":"reasoning","part":{"text":"thinking"}}"#).is_empty());
        assert!(parse_event(r#"{"type":"step_start"}"#).is_empty());
        assert!(parse_event(r#"{"type":"step_finish","part":{"reason":"stop"}}"#).is_empty());
        assert!(
            parse_event(
                r#"{"type":"tool_use","part":{"tool":"read","state":{"status":"completed"}}}"#
            )
            .is_empty()
        );
        assert!(matches!(
            &parse_event(r#"{"type":"error","error":{"message":"bad model"}}"#)[0],
            Event::Log(text) if text.starts_with("[error]") && text.contains("bad model")
        ));
    }
    #[test]
    fn models_require_an_explicit_provider() {
        assert!(!valid_model("Choose a model"));
        assert!(!valid_model("/model"));
        assert!(valid_model("provider/model#high"));
    }
    #[test]
    fn truncation_preserves_unicode() {
        assert_eq!(clip("测试完成", 2), "测试\n… [truncated]");
    }

    #[cfg(unix)]
    #[test]
    fn file_backed_runtime_streams_live_and_recovers_detached_completion() {
        let (dir, executable) = fake_script(
            r#"printf '%s\n' '{"type":"text","sessionID":"ses_file_1","part":{"text":"partial chunk"}}'
printf '%s\n' '{"type":"step_finish","part":{"reason":"stop"}}'
exit 0"#,
        );
        let lease_dir = dir.join("session-leases");
        let event_dir = dir.join("run-events");
        let runtime = RunRuntimePaths {
            run_id: 42,
            lease_dir: lease_dir.clone(),
            event_dir: event_dir.clone(),
        };
        let running = start_with_runtime(
            Request {
                agent: None,
                browser_executable: None,
                gateway_url: None,
                executable,
                directory: dir.clone(),
                model: "test/model".into(),
                prompt: "test".into(),
                title: "Test".into(),
                files: vec![],
                session_id: Some("ses_file_1".into()),
            },
            false,
            Some(runtime),
        )
        .unwrap();
        let mut saw_text = false;
        let mut finished_code = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match running
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Event::Text(text) if text == "partial chunk" => saw_text = true,
                Event::Finished {
                    code, cancelled, ..
                } => {
                    assert!(!cancelled);
                    finished_code = code;
                    break;
                }
                _ => {}
            }
        }
        assert!(
            saw_text,
            "expected live Event::Text from file-backed tailer"
        );
        assert_eq!(finished_code, Some(0));
        let meta = read_run_meta(&event_dir, 42).expect("meta.json written");
        assert_eq!(meta.run_id, 42);
        assert_eq!(meta.session_id.as_deref(), Some("ses_file_1"));
        assert!(meta.pid > 0);
        assert_eq!(
            parse_event_log_output(&event_dir, 42, false).as_deref(),
            Some("partial chunk")
        );
        cleanup_run_event_files(&event_dir, 42);
        assert!(read_run_meta(&event_dir, 42).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn terminate_detached_session_stops_live_process_group_holding_workspace_lease() {
        let (dir, executable) = fake_script("sleep 30");
        let lease_dir = dir.join("session-leases");
        let event_dir = dir.join("run-events");
        std::fs::create_dir_all(&event_dir).unwrap();
        let session_id = new_session_id();
        let request = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: executable.clone(),
            directory: dir.canonicalize().unwrap(),
            model: "test/model".into(),
            prompt: "test".into(),
            title: "Test".into(),
            files: vec![],
            session_id: Some(session_id.clone()),
        };
        let lease = lock_session_in(&request, Some(&lease_dir))
            .unwrap()
            .unwrap();
        let mut cmd = command(&executable);
        inherit_session_lock(&mut cmd, &lease);
        let mut child = cmd.spawn().unwrap();
        let child_pid = child.id();
        drop(lease);
        write_run_meta(
            &event_dir,
            &RunMeta {
                run_id: 77,
                session_id: Some(session_id.clone()),
                pid: child_pid,
                process_started_at: chrono::Utc::now().timestamp(),
                directory: request.directory.to_string_lossy().into_owned(),
            },
        );
        // Confirm lease is currently held by the detached child.
        assert!(lock_session_in(&request, Some(&lease_dir)).is_err());

        let mut store = planning_core::domain::Store::empty();
        store.project_at_mut(0).unwrap().directory =
            request.directory.to_string_lossy().into_owned();
        store.set_default_model("test/model".into());
        let goal = store
            .create_research_goal("Detached".into(), "Scope".into(), 1)
            .unwrap();
        let mut run = store.prepare_run(goal).unwrap();
        run.id = 77;
        run.agent = "OpenCode".into();
        run.directory = request.directory.to_string_lossy().into_owned();
        run.session_id = Some(session_id);

        terminate_detached_session(
            Path::new("/nonexistent/opencode"),
            &run,
            Some(&lease_dir),
            Some(&event_dir),
        )
        .unwrap();
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if lock_session_in(&request, Some(&lease_dir)).is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "detached session lease was not released after terminate_detached_session"
            );
            thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Stop only the associated session, including work surviving the app process.
pub fn interrupt_session(
    executable: &Path,
    run: &planning_core::domain::AgentRun,
) -> Result<(), String> {
    let session = run.session_id.as_ref().ok_or("Run has no session")?;
    let response = capture(
        executable,
        Path::new(&run.directory),
        &[
            "api",
            "session.interrupt",
            "--param",
            &format!("sessionID={session}"),
            "--param",
            "resume=false",
        ],
    )?;
    let value: serde_json::Value = serde_json::from_str(&response).map_err(|e| e.to_string())?;
    let data = value.get("data").unwrap_or(&value);
    let interrupted = data
        .get("interrupted")
        .and_then(|v| v.as_bool())
        .ok_or("OpenCode did not acknowledge interruption")?;
    if !interrupted {
        // An idle server does not prove a detached CLI process has stopped.
        let request = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: executable.into(),
            directory: Path::new(&run.directory)
                .canonicalize()
                .map_err(|e| e.to_string())?,
            model: String::new(),
            prompt: String::new(),
            title: String::new(),
            files: vec![],
            session_id: Some(session.clone()),
        };
        let _lease = lock_session(&request)?;
    }
    Ok(())
}

/// Stop a detached OpenCode or Codex session that survived an earlier app exit.
/// First requests a graceful session interrupt for OpenCode; if the session lease
/// is still held, sends SIGTERM then SIGKILL to the recorded process group.
pub fn terminate_detached_session(
    executable: &Path,
    run: &planning_core::domain::AgentRun,
    lease_dir: Option<&Path>,
    event_dir: Option<&Path>,
) -> Result<(), String> {
    if run.agent == "OpenCode" && run.session_id.is_some() {
        let _ = interrupt_session(executable, run);
    }
    #[cfg(unix)]
    {
        let canonical_dir = Path::new(&run.directory)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(&run.directory));
        let probe = Request {
            agent: None,
            browser_executable: None,
            gateway_url: None,
            executable: executable.into(),
            directory: canonical_dir,
            model: run.model.clone(),
            prompt: run.prompt.clone(),
            title: run.task_title.clone(),
            files: vec![],
            session_id: run.session_id.clone(),
        };
        let lease_held = |dir: Option<&Path>| -> bool {
            let res = if run.agent == "Codex" {
                crate::codex::lock_attempt_in(&probe, dir)
            } else {
                lock_session_in(&probe, dir)
            };
            matches!(res, Err(ref e) if e.contains("session is still running"))
        };
        let is_held = || lease_dir.is_some_and(|d| lease_held(Some(d))) || lease_held(None);
        if !is_held() {
            return Ok(());
        }
        if let Some(meta) = event_dir.and_then(|dir| read_run_meta(dir, run.id))
            && meta.run_id == run.id
            && meta.pid > 0
        {
            unsafe {
                libc::kill(-(meta.pid as i32), libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < deadline {
                if !is_held() {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(50));
            }
            unsafe {
                libc::kill(-(meta.pid as i32), libc::SIGKILL);
            }
        }
    }
    Ok(())
}

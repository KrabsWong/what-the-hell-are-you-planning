//! Isolated live-persistence QA.
//!
//! Every fixture lives under `.local/live-persistence-qa/<pid>/` and is opened
//! through a real v4 workspace, the ordered worker and the real `TaskApp` live
//! path. The suite never falls back to legacy `attach_storage`: a fixture that
//! is not `live_required` and `live_persistence_active` fails immediately.

use crate::app::TaskApp;
use crate::domain::{AgentRun, Stage, Store};
use crate::persistence::Storage;
use crate::persistence_live;
use gpui_kit::{test::TestWindowExt, *};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const INCARNATION: u64 = 0x51_7E_2A_11;

type Fixture = (HeadlessAppContext, AnyWindowHandle, Entity<TaskApp>);

fn run_root() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".local/live-persistence-qa")
        .join(std::process::id().to_string())
}

const CASE_ENV: &str = "LIVE_PERSISTENCE_QA_CASE";
const ROOT_ENV: &str = "LIVE_PERSISTENCE_QA_ROOT";
const SEQUENTIAL_ENV: &str = "LIVE_PERSISTENCE_QA_SEQUENTIAL";
const CASES: [&str; 21] = [
    "core",
    "reopen",
    "pending-quit",
    "window-reopen",
    "startup-retry",
    "write-failure-retry",
    "reopened-identical-form",
    "dirty-exit-task",
    "dirty-exit-task-reopen-identical",
    "dirty-exit-planning",
    "dirty-exit-planning-cancel",
    "settings-save",
    "editor-small",
    "editor-43200",
    "lazy-research-queue",
    "lazy-dependency-view",
    "lazy-dependency-done-retry",
    "archive-permanent-delete",
    "lazy-research-queue-retry",
    "lazy-research-queue-pause",
    "t15-incremental-sql-audit",
];

fn run_case(case: &str) -> Result<(), String> {
    let root = std::env::var_os(ROOT_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(run_root);
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    match case {
        "core" => core_save_and_ack(&root.join("core")),
        "reopen" => reopen_after_quit(&root.join("core")),
        "pending-quit" => pending_quit_drain(&root.join("quit")),
        "window-reopen" => window_reopen(&root.join("window-reopen")),
        "startup-retry" => startup_self_lock_retry(&root.join("startup-retry")),
        "write-failure-retry" => write_failure_retry(&root.join("write-failure-retry")),
        "reopened-identical-form" => reopened_identical_form(&root.join("reopened-identical-form")),
        "dirty-exit-task" => dirty_exit_task_editor(&root.join("dirty-exit-task")),
        "dirty-exit-task-reopen-identical" => {
            dirty_exit_task_reopen_identical(&root.join("dirty-exit-task-reopen"))
        }
        "dirty-exit-planning" => dirty_exit_planning(&root.join("dirty-exit-planning"), false),
        "dirty-exit-planning-cancel" => {
            dirty_exit_planning(&root.join("dirty-exit-planning-cancel"), true)
        }
        "settings-save" => {
            let (ui, total) = measure_settings_save(&root, "settings-small")?;
            println!("LIVE_PERF settings_save_ui_us={ui} settings_save_total_us={total}");
            Ok(())
        }
        "editor-small" => {
            let (ui, total) = measure_editor_save(&root, "small", 0)?;
            println!("LIVE_PERF editor_save_small_ui_us={ui} editor_save_small_total_us={total}");
            Ok(())
        }
        "editor-43200" => {
            let (ui, total) = measure_editor_save(&root, "large-43200-empty-runs", 43_200)?;
            println!(
                "LIVE_PERF editor_save_43200_empty_runs_ui_us={ui} editor_save_total_us={total}"
            );
            if ui >= 50_000 {
                return Err(format!(
                    "editor save UI blocking {ui}us at 43,200 empty-run history (>=50ms)"
                ));
            }
            Ok(())
        }
        "archive-permanent-delete" => {
            archive_permanent_delete(&root.join("archive-permanent-delete"))
        }
        "lazy-dependency-view" => lazy_dependency_view(&root.join("lazy-dependency-view")),
        "lazy-dependency-done-retry" => {
            lazy_dependency_done_retry(&root.join("lazy-dependency-done-retry"))
        }
        "lazy-research-queue" => lazy_research_queue(&root.join("lazy-research-queue"), "normal"),
        "lazy-research-queue-retry" => {
            lazy_research_queue(&root.join("lazy-research-queue-retry"), "retry")
        }
        "lazy-research-queue-pause" => {
            lazy_research_queue(&root.join("lazy-research-queue-pause"), "pause")
        }
        "t15-incremental-sql-audit" => t15_incremental_sql_audit(&root.join("t15-sql-audit")),
        other => Err(format!("unknown live persistence QA case {other}")),
    }
}

/// Default: one child process per case so QA lifecycle teardown cannot overlap
/// the next fixture's worker/reader start-up. This is QA isolation only; the
/// r108 production hang is a T19 SQLite/lifecycle defect and is NOT proved
/// fixed by process isolation. Set LIVE_PERSISTENCE_QA_SEQUENTIAL=1 to run the
/// same cases sequentially in one process (external bounded timeout required)
/// to reproduce that lifecycle after the dependency upgrade.
pub fn run() {
    if let Ok(case) = std::env::var(CASE_ENV) {
        match run_case(&case) {
            Ok(()) => println!("LIVE_PERSISTENCE_QA case={case} status=ok"),
            Err(error) => {
                eprintln!("LIVE_PERSISTENCE_QA case={case} status=failed error={error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let root = run_root();
    let _ = std::fs::remove_dir_all(&root);
    if let Err(error) = std::fs::create_dir_all(&root) {
        eprintln!("LIVE_PERSISTENCE_QA status=failed root error={error}");
        std::process::exit(1);
    }
    if std::env::var_os(SEQUENTIAL_ENV).is_some() {
        let mut failures = Vec::new();
        for case in CASES {
            if let Err(error) = run_case(case) {
                eprintln!("LIVE_SCENARIO_FAILED {case}: {error}");
                failures.push(format!("{case}: {error}"));
            }
        }
        if failures.is_empty() {
            println!(
                "LIVE_PERSISTENCE_QA status=ok sequential=1 root={}",
                root.display()
            );
        } else {
            eprintln!(
                "LIVE_PERSISTENCE_QA status=failed sequential=1 error={}",
                failures.join(" | ")
            );
            std::process::exit(1);
        }
        return;
    }
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("LIVE_PERSISTENCE_QA status=failed current_exe error={error}");
            std::process::exit(1);
        }
    };
    let mut failures = Vec::new();
    for case in CASES {
        let status = std::process::Command::new(&executable)
            .arg("--qa-live-persistence")
            .env(CASE_ENV, case)
            .env(ROOT_ENV, &root)
            .status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!("LIVE_SCENARIO_FAILED {case}: exit {status}");
                failures.push(format!("{case}: exit {status}"));
            }
            Err(error) => failures.push(format!("{case}: spawn {error}")),
        }
    }
    if failures.is_empty() {
        println!("LIVE_PERSISTENCE_QA status=ok root={}", root.display());
    } else {
        eprintln!(
            "LIVE_PERSISTENCE_QA status=failed error={}",
            failures.join(" | ")
        );
        std::process::exit(1);
    }
}

fn seed_store(root: &Path, store: &Store) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let path = root.join("workspace.sqlite3");
    if path.exists() {
        std::fs::remove_file(&path).map_err(|error| error.to_string())?;
    }
    crate::sqlite_v4::SqliteV4::create_seeded(&path, root, INCARNATION, store)
        .map_err(|error| error.to_string())?;
    Ok(path)
}

fn read_v4_store(root: &Path, path: &Path) -> Result<Store, String> {
    let incarnation = crate::sqlite_v4::read_incarnation(path)?;
    crate::sqlite_v4::SqliteV4::open(path, root, incarnation)?.load_store()
}

fn open_live(_root: &Path, path: &Path) -> Result<Fixture, String> {
    let storage = Storage::new(path.to_path_buf());
    let _ = storage.upgrade_paths(|_| {});
    let lock = storage.acquire_lock()?;
    let mut live = persistence_live::select_existing(&storage)?
        .ok_or("v4 startup did not select the seeded workspace")?;
    let store = live.migrated_store.take();
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(init);
    let mut app = None;
    let window = cx
        .open_window(size(px(1400.), px(900.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_loaded_storage_live(storage, Ok((lock, store)), Some(live.clone()), w, cx);
                assert!(
                    a.live_required,
                    "live QA fixture must require the incremental backend"
                );
                assert!(
                    a.live_persistence_active(),
                    "live QA fixture must attach the ordered worker"
                );
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .map_err(|error| format!("open window failed: {error:?}"))?;
    let app = app.ok_or("live app was not created")?;
    let mut cx = cx;
    cx.update_window(window.into(), |_, _w, cx| {
        app.update(cx, |a, cx| a.poll_runtime(cx))
    })
    .map_err(|error| format!("initial pump failed: {error:?}"))?;
    Ok((cx, window.into(), app))
}

fn pump_until(
    cx: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    app: &Entity<TaskApp>,
    label: &str,
    predicate: impl Fn(&TaskApp) -> bool,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let done = cx
            .update_window(handle, |_, _, cx| {
                app.update(cx, |a, cx| a.poll_runtime(cx));
                predicate(app.read(cx))
            })
            .map_err(|error| format!("pump failed: {error:?}"))?;
        if done {
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(60) {
            return Err(format!("timed out waiting for {label}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn advance_until(
    cx: &mut HeadlessAppContext,
    app: &Entity<TaskApp>,
    label: &str,
    predicate: impl Fn(&TaskApp) -> bool,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        if cx.update(|cx| predicate(app.read(cx))) {
            return Ok(());
        }
        if started.elapsed() > Duration::from_secs(30) {
            return Err(format!("timed out advancing async pump for {label}"));
        }
        cx.advance_clock(Duration::from_millis(100));
    }
}

fn startup_gate_clear(app: &TaskApp) -> bool {
    app.startup.workspace_pending.is_none()
        && !app.workspace_required
        && app.storage_error.is_empty()
        && app.live_required
        && app.live_persistence_active()
        && !app.live_has_pending_receipts()
        && app.live_clean_for_quit()
}

fn open_via_startup(root: &Path, path: &Path) -> Result<Fixture, String> {
    let storage = Storage::new(path.to_path_buf());
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(init);
    let mut app = None;
    let window = cx
        .open_window(size(px(1400.), px(900.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| a.begin_workspace_open(storage, cx));
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .map_err(|error| format!("startup window failed: {error:?}"))?;
    let app = app.ok_or("startup app missing")?;
    let handle: AnyWindowHandle = window.into();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let active = cx
            .update_window(handle, |_, w, cx| {
                app.update(cx, |a, cx| {
                    a.poll_workspace_open(w, cx);
                    a.poll_runtime(cx);
                });
                startup_gate_clear(app.read(cx))
            })
            .map_err(|error| format!("startup poll failed: {error:?}"))?;
        if active {
            return Ok((cx, handle, app));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(format!(
        "startup open timed out at {}: {}",
        root.display(),
        cx.update(|cx| app.read(cx).storage_error.clone())
    ))
}

/// The same PID already owns the lock when the preparation retry runs. The
/// retry must reuse that lock, not dead-lock against its own lock file.
fn startup_self_lock_retry(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let _ = updated_task(&mut store);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_via_startup(root, &path)?;
    if !cx.update(|cx| startup_gate_clear(app.read(cx))) {
        return Err("initial startup gate did not clear".into());
    }
    cx.update(|cx| {
        app.update(cx, |a, _| {
            a.workspace_required = true;
            a.storage_error = "Synthetic preparation failure".into();
        })
    });
    let storages = Storage::new(path.clone());
    cx.update(|cx| app.update(cx, |a, cx| a.begin_workspace_open(storages, cx)));
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let done = cx
            .update_window(handle, |_, w, cx| {
                app.update(cx, |a, cx| {
                    a.poll_workspace_open(w, cx);
                    a.poll_runtime(cx);
                });
                startup_gate_clear(app.read(cx))
            })
            .map_err(|error| format!("retry poll failed: {error:?}"))?;
        if done {
            let _ = cx.update_window(handle, |_, w, _| w.remove_window());
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(format!(
        "workspace retry did not attach: {}",
        cx.update(|cx| app.read(cx).storage_error.clone())
    ))
}

fn core_save_and_ack(root: &Path) -> Result<(), String> {
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let task = store
        .create_task("Live task", 1, Stage::InProgress, None)
        .map_err(|error| error.to_string())?;
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;

    // A pending primary must not claim saved state or push Undo before its
    // durable receipt.
    let undo_before = cx.update(|cx| app.read(cx).undo.len());
    let outcome = cx
        .update_window(handle, |_, _, cx| {
            app.update(cx, |a, cx| {
                a.apply_domain_command_undoable(
                    crate::scoped_domain::DomainCommand::TaskTitle {
                        task,
                        title: "Durable edit".into(),
                    },
                    "Task renamed",
                    cx,
                )
            })
        })
        .map_err(|error| format!("pending save failed: {error:?}"))?;
    if outcome.is_none() {
        return Err("live primary save was rejected unexpectedly".into());
    }
    let (toast, undo_now, primary) = cx.update(|cx| {
        let app = app.read(cx);
        (
            app.toast.clone(),
            app.undo.len(),
            app.live_primary.is_some(),
        )
    });
    if primary {
        assert_eq!(undo_now, undo_before, "pending save must not push Undo yet");
        if !toast.contains("Saving") {
            return Err(format!("pending save toast was not truthful: {toast:?}"));
        }
    }
    pump_until(&mut cx, handle, &app, "first durable receipt", |a| {
        !a.live_has_pending_receipts()
    })?;
    let (title, toast, undo_after) = cx.update(|cx| {
        let app = app.read(cx);
        (
            app.store.task(task).map(|task| task.title.clone()),
            app.toast.clone(),
            app.undo.len(),
        )
    });
    if title.as_deref() != Some("Durable edit") {
        return Err(format!("durable edit not visible in live store: {title:?}"));
    }
    if undo_after != undo_before + 1 {
        return Err(format!(
            "durable edit must push exactly one Undo: before={undo_before} after={undo_after}"
        ));
    }
    if !toast.contains("Task renamed") {
        return Err(format!("durable toast not truthful: {toast:?}"));
    }

    // A second primary form save is rejected while the first is pending, with
    // no second mutation and no duplicate continuation.
    let (base, first_limit, second_limit) = cx.update(|cx| {
        let base = app.read(cx).store.max_concurrent_runs();
        let first = if base < 10 { base + 1 } else { base - 1 };
        let second = if first < 10 { first + 1 } else { first - 1 };
        (base, first, second)
    });
    let first = cx
        .update_window(handle, |_, _, cx| {
            app.update(cx, |a, cx| {
                a.apply_scoped_settings(
                    crate::scoped_settings::SettingsChange::ExecutionConcurrency(first_limit),
                    cx,
                )
            })
        })
        .map_err(|error| format!("settings save failed: {error:?}"))?;
    if !first {
        return Err("first live settings save was rejected".into());
    }
    if !cx.update(|cx| app.read(cx).live_primary.is_some()) {
        return Err("first live settings save did not hold a primary barrier".into());
    }
    // Editor and comment saves must be rejected before they mutate owned fields
    // while a primary receipt is still in flight.
    let (title_before, approval_before, comments_before) = cx.update(|cx| {
        let task = app.read(cx).store.task(task).unwrap();
        (
            task.title.clone(),
            task.approved_plan.clone(),
            task.comments.len(),
        )
    });
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let input = a.draft.as_ref().unwrap().title.clone();
            input.update(cx, |state, cx| state.set_value("Overlap editor", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("overlap editor open failed: {error:?}"))?;
    let editor_accepted = cx
        .update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| a.request_save_draft(w, cx))
        })
        .map_err(|error| format!("overlap editor save failed: {error:?}"))?;
    let comment_accepted = cx
        .update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| {
                a.request_task_comment(task, "Overlap comment", w, cx)
            })
        })
        .map_err(|error| format!("overlap comment failed: {error:?}"))?;
    let (title_after, approval_after, comments_after) = cx.update(|cx| {
        let task = app.read(cx).store.task(task).unwrap();
        (
            task.title.clone(),
            task.approved_plan.clone(),
            task.comments.len(),
        )
    });
    if editor_accepted || comment_accepted {
        return Err("editor/comment save was accepted during a pending primary".into());
    }
    if title_after != title_before
        || approval_after != approval_before
        || comments_after != comments_before
    {
        return Err(format!(
            "rejected editor/comment overlap mutated owned state: title {title_before:?}->{title_after:?} approval_changed={} comments {comments_before}->{comments_after}",
            approval_after != approval_before
        ));
    }
    cx.update(|cx| app.update(cx, |a, _| a.draft = None));

    let second = cx
        .update_window(handle, |_, _, cx| {
            app.update(cx, |a, cx| {
                a.apply_scoped_settings(
                    crate::scoped_settings::SettingsChange::ExecutionConcurrency(second_limit),
                    cx,
                )
            })
        })
        .map_err(|error| format!("settings overlap probe failed: {error:?}"))?;
    let during = cx.update(|cx| app.read(cx).store.max_concurrent_runs());
    if second {
        return Err("second primary settings save was accepted".into());
    }
    if during != first_limit {
        return Err(format!(
            "rejected secondary save mutated the limit: expected {first_limit}, got {during}"
        ));
    }
    pump_until(&mut cx, handle, &app, "settings durable receipt", |a| {
        !a.live_has_pending_receipts()
    })?;
    let after = cx.update(|cx| app.read(cx).store.max_concurrent_runs());
    if after != first_limit {
        return Err(format!(
            "durable settings receipt lost the accepted value: expected {first_limit}, got {after}"
        ));
    }
    let _ = base;

    // A newer draft value survives a delayed task-edit ACK.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let input = a.draft.as_ref().unwrap().title.clone();
            input.update(cx, |state, cx| state.set_value("Saved draft", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("open draft failed: {error:?}"))?;
    let saved = cx
        .update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| a.request_save_draft(w, cx))
        })
        .map_err(|error| format!("draft save failed: {error:?}"))?;
    if saved {
        return Err("live draft save unexpectedly reported durable immediately".into());
    }
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            let input = a.draft.as_ref().unwrap().title.clone();
            input.update(cx, |state, cx| state.set_value("Newer draft", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("newer draft failed: {error:?}"))?;
    pump_until(&mut cx, handle, &app, "delayed task-edit ACK", |a| {
        !a.live_has_pending_receipts()
    })?;
    let (draft_open, newer, disk) = cx.update(|cx| {
        let app = app.read(cx);
        (
            app.draft.is_some(),
            app.draft
                .as_ref()
                .map(|draft| draft.title.read(cx).value().to_string()),
            read_v4_store(root, &path).ok(),
        )
    });
    if !draft_open || newer.as_deref() != Some("Newer draft") {
        return Err(format!(
            "delayed ACK clobbered the newer draft: open={draft_open} value={newer:?}"
        ));
    }
    let disk_title = disk.and_then(|store| store.task(task).map(|task| task.title.clone()));
    if disk_title.as_deref() != Some("Saved draft") {
        let (pending, primary, error) = cx.update(|cx| {
            let app = app.read(cx);
            (
                app.pending_task_edit.is_some(),
                app.live_primary.is_some(),
                app.error.clone(),
            )
        });
        return Err(format!(
            "delayed task-edit ACK did not persist the saved value: disk={disk_title:?} draft={newer:?} pending_edit={pending} primary={primary} error={error:?}"
        ));
    }

    if !cx.update(|cx| app.read(cx).live_clean_for_quit()) {
        return Err("live workspace was not clean after durable receipts".into());
    }
    Ok(())
}

fn reopen_after_quit(root: &Path) -> Result<(), String> {
    let path = root.join("workspace.sqlite3");
    let (mut cx, handle, app) = open_live(root, &path)?;
    let title = cx.update(|cx| {
        app.read(cx)
            .store
            .tasks()
            .iter()
            .find(|task| task.title == "Saved draft" || task.title == "Pending A")
            .map(|task| task.title.clone())
    });
    if title.is_none() {
        return Err("reopened live workspace lost the durable task title".into());
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn updated_task(store: &mut Store) -> u64 {
    store
        .create_task("Perf task", 1, Stage::InProgress, None)
        .expect("perf task")
}

fn empty_history_runs(task: u64, history: usize) -> Vec<AgentRun> {
    (0..history)
        .map(|index| AgentRun {
            id: index as u64 + 1,
            task_id: task,
            task_title: "History".into(),
            directory: String::new(),
            prompt: String::new(),
            started_at: String::new(),
            queued_at: String::new(),
            workspace_source: None,
            ended_at: None,
            session_id: None,
            exit_code: None,
            agent: "test".into(),
            model: "test".into(),
            stage: Stage::Done,
            status: "Succeeded".into(),
            logs: Vec::new(),
            output: String::new(),
            attachments: Vec::new(),
            research_kind: None,
            sources: Vec::new(),
            input_signature: String::new(),
            planning_owner: None,
            deadline_at: None,
            auto_retry_attempt: 0,
            retry_not_before: None,
            project_plan: None,
        })
        .collect()
}

fn write_failure_retry(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let task = updated_task(&mut store);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    let undo_before = cx.update(|cx| app.read(cx).undo.len());
    let fault_set = cx.update(|cx| {
        app.update(cx, |a, _| {
            a.dispatch_admission
                .as_mut()
                .ok_or("missing dispatch admission")?
                .set_fault(crate::sqlite_v4::Fault::BeforeCommit)
        })
    });
    if let Err(error) = fault_set {
        return Err(format!("set write fault failed: {error:?}"));
    }
    let outcome = cx
        .update_window(handle, |_, _, cx| {
            app.update(cx, |a, cx| {
                a.apply_domain_command_undoable(
                    crate::scoped_domain::DomainCommand::TaskTitle {
                        task,
                        title: "Retry value".into(),
                    },
                    "Task renamed",
                    cx,
                )
            })
        })
        .map_err(|error| format!("faulted save failed: {error:?}"))?;
    if outcome.is_none() {
        return Err("faulted save was rejected before submitting".into());
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut failed = false;
    while Instant::now() < deadline {
        failed = cx
            .update_window(handle, |_, _, cx| {
                app.update(cx, |a, cx| a.poll_runtime(cx));
                app.read(cx).live_failure.is_some()
            })
            .map_err(|error| format!("failure poll failed: {error:?}"))?;
        if failed {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if !failed {
        return Err("injected write failure was not reported".into());
    }
    let (undo_failed, disk_failed, error_failed) = cx.update(|cx| {
        (
            app.read(cx).undo.len(),
            read_v4_store(root, &path).ok(),
            app.read(cx).storage_error.clone(),
        )
    });
    if undo_failed != undo_before {
        return Err("failed write pushed Undo before a durable receipt".into());
    }
    if disk_failed
        .as_ref()
        .and_then(|store| store.task(task).map(|task| task.title.as_str()))
        == Some("Retry value")
    {
        return Err("injected failure still produced a durable write".into());
    }
    if error_failed.is_empty() {
        return Err("failed write did not surface a retryable error".into());
    }
    let cleared = cx.update(|cx| {
        app.update(cx, |a, cx| {
            if let Some(adapter) = a.dispatch_admission.as_mut()
                && let Err(error) = adapter.set_fault(crate::sqlite_v4::Fault::None)
            {
                return Err(error);
            }
            a.retry_live_persistence(cx);
            Ok(())
        })
    });
    if let Err(error) = cleared {
        return Err(format!("clear write fault failed: {error:?}"));
    }
    pump_until(&mut cx, handle, &app, "retry durable receipt", |a| {
        !a.live_has_pending_receipts() && a.live_failure.is_none()
    })?;
    let (undo_after, disk_after) =
        cx.update(|cx| (app.read(cx).undo.len(), read_v4_store(root, &path).ok()));
    if undo_after != undo_before + 1 {
        return Err(format!(
            "retry did not apply exactly one Undo: before={undo_before} after={undo_after}"
        ));
    }
    if disk_after
        .and_then(|store| store.task(task).map(|task| task.title.clone()))
        .as_deref()
        != Some("Retry value")
    {
        return Err("retry did not persist the accepted value".into());
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn reopened_identical_form(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let task = updated_task(&mut store);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let title = a.draft.as_ref().unwrap().title.clone();
            title.update(cx, |state, cx| state.set_value("Same value", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("identical form open failed: {error:?}"))?;
    let saved = cx
        .update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| a.request_save_draft(w, cx))
        })
        .map_err(|error| format!("identical form save failed: {error:?}"))?;
    if saved {
        return Err("identical form save unexpectedly reported durable".into());
    }
    // Reopen the same task with the exact same value before the first ACK.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.draft = None;
            a.navigation.task_edit_baseline = None;
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let title = a.draft.as_ref().unwrap().title.clone();
            title.update(cx, |state, cx| state.set_value("Same value", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("identical form reopen failed: {error:?}"))?;
    pump_until(&mut cx, handle, &app, "identical form ACK", |a| {
        !a.live_has_pending_receipts()
    })?;
    let (open, value, disk) = cx.update(|cx| {
        let a = app.read(cx);
        (
            a.draft.is_some(),
            a.draft
                .as_ref()
                .map(|draft| draft.title.read(cx).value().to_string()),
            read_v4_store(root, &path).ok(),
        )
    });
    if !open || value.as_deref() != Some("Same value") {
        return Err(format!(
            "stale ACK closed or changed a newer identical form: open={open} value={value:?}"
        ));
    }
    if disk
        .and_then(|store| store.task(task).map(|task| task.title.clone()))
        .as_deref()
        != Some("Same value")
    {
        return Err("identical form ACK did not persist the saved value".into());
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn exit_target() -> crate::draft_exit::ExitTarget {
    crate::draft_exit::ExitTarget::Navigate(crate::navigation_context::NavigationTarget::Research {
        scope: crate::app::Scope::All,
    })
}

fn dirty_exit_task_editor(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let task = updated_task(&mut store);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let input = a.draft.as_ref().unwrap().title.clone();
            input.update(cx, |state, cx| state.set_value("Exit saved", w, cx));
            assert!(!a.request_exit(exit_target(), w, cx));
            assert!(a.navigation.pending_exit.is_some());
            a.decide_exit(crate::draft_exit::ExitDecision::Save, w, cx);
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("dirty task exit failed: {error:?}"))?;
    let (pending, error, after) = cx.update(|cx| {
        let a = app.read(cx);
        (
            a.navigation.pending_exit.is_some(),
            a.navigation
                .pending_exit
                .as_ref()
                .and_then(|pending| pending.error.clone()),
            a.navigation.after_save_target.is_some(),
        )
    });
    if error.is_some() {
        return Err(format!(
            "live pending task exit was reported as failure before its receipt: {error:?}"
        ));
    }
    if !pending && !after {
        return Err("live pending task exit lost its decision".into());
    }
    pump_until(&mut cx, handle, &app, "dirty task exit receipt", |a| {
        !a.live_has_pending_receipts() && a.navigation.pending_exit.is_none()
    })?;
    let (scope, draft, saved) = cx.update(|cx| {
        let a = app.read(cx);
        (
            a.scope(),
            a.draft.is_some(),
            a.store.task(task).map(|task| task.title.clone()),
        )
    });
    if scope != crate::app::Scope::All {
        return Err(format!(
            "task exit did not proceed after ACK: scope={scope:?}"
        ));
    }
    if draft {
        return Err("task exit left the saved editor open after ACK".into());
    }
    if saved.as_deref() != Some("Exit saved") {
        return Err(format!("task exit did not persist: {saved:?}"));
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn dirty_exit_task_reopen_identical(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let task = updated_task(&mut store);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let title = a.draft.as_ref().unwrap().title.clone();
            title.update(cx, |state, cx| state.set_value("Identical exit", w, cx));
            assert!(!a.request_exit(exit_target(), w, cx));
            a.decide_exit(crate::draft_exit::ExitDecision::Save, w, cx);
            // A different surface and a fresh generation with the same values
            // exist before the first ACK. The stale ACK must not navigate or
            // close this editor.
            a.navigate(crate::app::Scope::Project(1), w, cx);
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let title = a.draft.as_ref().unwrap().title.clone();
            title.update(cx, |state, cx| state.set_value("Identical exit", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("reopen task exit failed: {error:?}"))?;
    pump_until(&mut cx, handle, &app, "reopen task ACK", |a| {
        !a.live_has_pending_receipts() && a.navigation.pending_saved_exit.is_none()
    })?;
    let (scope, draft, value, count) = cx.update(|cx| {
        let a = app.read(cx);
        (
            a.scope(),
            a.draft.is_some(),
            a.draft
                .as_ref()
                .map(|draft| draft.title.read(cx).value().to_string()),
            read_v4_store(root, &path)
                .ok()
                .map(|store| store.research_requests().len())
                .unwrap_or(0),
        )
    });
    if scope != crate::app::Scope::Project(1)
        || !draft
        || value.as_deref() != Some("Identical exit")
    {
        return Err(format!(
            "stale task ACK navigated/closed a newer identical editor: scope={scope:?} open={draft} value={value:?}"
        ));
    }
    let _ = count;
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn dirty_exit_planning(root: &Path, cancel: bool) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let _ = updated_task(&mut store);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    let before = cx.update(|cx| app.read(cx).store.research_requests().len());
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            // Start from an explicit route different from the requested exit
            // target, so remaining on it proves the pending receipt withheld
            // navigation.
            a.navigate(crate::app::Scope::Project(1), w, cx);
            a.open_project_plan(1, w, cx);
            a.project_brief.update(cx, |state, cx| {
                state.set_value("Live planning request", w, cx);
            });
            let target = if cancel {
                crate::draft_exit::ExitTarget::CancelPlanning
            } else {
                exit_target()
            };
            assert!(!a.request_exit(target, w, cx));
            assert!(a.navigation.pending_exit.is_some());
            a.decide_exit(crate::draft_exit::ExitDecision::Save, w, cx);
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("dirty planning exit failed: {error:?}"))?;
    let (scope, composer, composer_text, pending, after, error) = cx.update(|cx| {
        let a = app.read(cx);
        (
            a.scope(),
            a.planning_destination.is_some(),
            a.project_brief.read(cx).value().to_string(),
            a.navigation.pending_exit.is_some(),
            a.navigation.after_save_target.is_some(),
            a.navigation
                .pending_exit
                .as_ref()
                .and_then(|pending| pending.error.clone()),
        )
    });
    if scope != crate::app::Scope::Project(1) {
        return Err(format!(
            "planning request exit proceeded before its durable receipt: scope={scope:?}"
        ));
    }
    if !composer || composer_text != "Live planning request" {
        return Err(format!(
            "planning composer was not retained pending ACK: open={composer} text={composer_text:?}"
        ));
    }
    if error.is_some() {
        return Err(format!(
            "live pending planning request was reported as failure: {error:?}"
        ));
    }
    if !pending && !after {
        return Err("planning request exit lost its intended destination".into());
    }
    pump_until(&mut cx, handle, &app, "planning request ACK", |a| {
        !a.live_has_pending_receipts() && a.navigation.pending_exit.is_none()
    })?;
    let (scope, composer, count, disk) = cx.update(|cx| {
        let a = app.read(cx);
        (
            a.scope(),
            a.planning_destination.is_some(),
            a.store.research_requests().len(),
            read_v4_store(root, &path).ok(),
        )
    });
    // CancelPlanning is an in-place close that preserves the current route;
    // the structural exit target must reach All exactly once.
    let expected_scope = if cancel {
        crate::app::Scope::Project(1)
    } else {
        crate::app::Scope::All
    };
    if scope != expected_scope {
        return Err(format!(
            "planning request exit reached the wrong destination after ACK: expected {expected_scope:?} got {scope:?}"
        ));
    }
    if composer {
        return Err("planning composer stayed open after its ACK".into());
    }
    if count != before + 1 {
        return Err(format!(
            "planning request was not committed exactly once: before={before} after={count}"
        ));
    }
    let disk_count = disk
        .map(|store| store.research_requests().len())
        .unwrap_or(0);
    if disk_count != before + 1 {
        return Err(format!(
            "planning request was not durable after ACK: disk={disk_count}"
        ));
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn finish_pending(
    cx: &mut HeadlessAppContext,
    handle: AnyWindowHandle,
    app: &Entity<TaskApp>,
    label: &str,
) -> Result<(), String> {
    pump_until(cx, handle, app, label, |a| !a.live_has_pending_receipts())
}

fn body_bytes_audit(path: &Path) -> Result<(usize, String), String> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())?;
    sql_hash(&conn, "SELECT run_id,body FROM run_bodies ORDER BY run_id")
}

fn assert_history_seeded(path: &Path) -> Result<(), String> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())?;
    for (table, sql) in [
        ("runs", "SELECT COUNT(*) FROM runs"),
        (
            "run_bodies",
            "SELECT COUNT(*) FROM run_bodies WHERE length(body)>0",
        ),
        ("tasks", "SELECT COUNT(*) FROM tasks"),
    ] {
        let count: i64 = conn
            .query_row(sql, [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        if count == 0 {
            return Err(format!("T15 fixture seeded no {table} rows to audit"));
        }
    }
    Ok(())
}

fn sql_hash(conn: &rusqlite::Connection, sql: &str) -> Result<(usize, String), String> {
    use sha2::{Digest, Sha256};
    let mut statement = conn.prepare(sql).map_err(|error| error.to_string())?;
    let column_count = statement.column_count();
    let mut rows = statement.query([]).map_err(|error| error.to_string())?;
    let mut hash = Sha256::new();
    let mut count = 0usize;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        count += 1;
        for index in 0..column_count {
            let value: rusqlite::types::Value =
                row.get(index).map_err(|error| error.to_string())?;
            hash.update(format!("{value:?}\x1f"));
        }
        hash.update(b"\n");
    }
    Ok((count, format!("{:x}", hash.finalize())))
}

fn seed_live_workspace_with_history(root: &Path) -> Result<(PathBuf, u64), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    store.research_config_mut().models = [
        "fixture/planner",
        "fixture/collector",
        "fixture/analyst",
        "fixture/adviser",
    ]
    .map(String::from);
    let task = updated_task(&mut store);
    for index in 0..3 {
        store
            .create_task(format!("History task {index}"), 1, Stage::Backlog, None)
            .map_err(|error| error.to_string())?;
    }
    store.push_run(AgentRun {
        id: 1,
        task_id: task,
        task_title: "Historic run".into(),
        directory: root.to_string_lossy().into_owned(),
        prompt: "Historic seeded body".into(),
        started_at: String::new(),
        queued_at: String::new(),
        workspace_source: None,
        ended_at: None,
        session_id: None,
        exit_code: None,
        agent: "test".into(),
        model: "test".into(),
        stage: Stage::Done,
        status: "Succeeded".into(),
        logs: Vec::new(),
        output: "Historic report body".into(),
        attachments: Vec::new(),
        research_kind: None,
        sources: Vec::new(),
        input_signature: String::new(),
        planning_owner: None,
        deadline_at: None,
        auto_retry_attempt: 0,
        retry_not_before: None,
        project_plan: None,
    });
    let path = seed_store(root, &store)?;
    Ok((path, task))
}

fn install_write_audit(path: &Path) -> Result<(), String> {
    let conn = rusqlite::Connection::open(path).map_err(|error| error.to_string())?;
    let mut sql = String::from(
        "CREATE TABLE qa_write_audit (seq INTEGER PRIMARY KEY AUTOINCREMENT, table_name TEXT NOT NULL, op TEXT NOT NULL, row_id TEXT);",
    );
    let specs = [
        ("runs", "id", "NEW.id", "OLD.id"),
        ("run_bodies", "run_id", "NEW.run_id", "OLD.run_id"),
        ("tasks", "id", "NEW.id", "OLD.id"),
        ("meta", "key", "NEW.key", "OLD.key"),
    ];
    for (table, _column, new_id, old_id) in specs {
        sql.push_str(&format!(
            "CREATE TRIGGER qa_{table}_ins AFTER INSERT ON {table} BEGIN INSERT INTO qa_write_audit(table_name,op,row_id) VALUES('{table}','INSERT',{new_id}); END;\n"
        ));
        sql.push_str(&format!(
            "CREATE TRIGGER qa_{table}_upd AFTER UPDATE ON {table} BEGIN INSERT INTO qa_write_audit(table_name,op,row_id) VALUES('{table}','UPDATE',{new_id}); END;\n"
        ));
        sql.push_str(&format!(
            "CREATE TRIGGER qa_{table}_del AFTER DELETE ON {table} BEGIN INSERT INTO qa_write_audit(table_name,op,row_id) VALUES('{table}','DELETE',{old_id}); END;\n"
        ));
    }
    conn.execute_batch(&sql).map_err(|error| error.to_string())
}

fn audit_marker(path: &Path) -> Result<i64, String> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())?;
    conn.query_row(
        "SELECT COALESCE(MAX(seq),0) FROM qa_write_audit",
        [],
        |row| row.get(0),
    )
    .map_err(|error| error.to_string())
}

fn audit_since(path: &Path, marker: i64) -> Result<Vec<(String, String, String)>, String> {
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())?;
    let mut statement = conn
        .prepare("SELECT table_name,op,row_id FROM qa_write_audit WHERE seq>?1 ORDER BY seq")
        .map_err(|error| error.to_string())?;
    let mut rows = statement
        .query([marker])
        .map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        out.push((
            row.get(0).map_err(|e| e.to_string())?,
            row.get(1).map_err(|e| e.to_string())?,
            row.get(2).map_err(|e| e.to_string())?,
        ));
    }
    Ok(out)
}

fn assert_exact_writes(
    writes: &[(String, String, String)],
    expected: &[(&str, &str, u64)],
    label: &str,
) -> Result<(), String> {
    if writes.len() != expected.len() {
        return Err(format!(
            "{label} wrote {} rows, expected {}: {:?}",
            writes.len(),
            expected.len(),
            writes
        ));
    }
    for ((table, op, row), (want_table, want_op, want_row)) in writes.iter().zip(expected) {
        if table != want_table || op != want_op || row != &want_row.to_string() {
            return Err(format!(
                "{label} wrote {table}/{op}/{row}, expected {want_table}/{want_op}/{want_row}"
            ));
        }
    }
    Ok(())
}

fn audit_summary(writes: &[(String, String, String)]) -> String {
    let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (table, _, _) in writes {
        *counts.entry(table.as_str()).or_default() += 1;
    }
    if counts.is_empty() {
        return "none".into();
    }
    counts
        .iter()
        .map(|(table, count)| format!("{table}:{count}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn assert_no_history_writes(
    writes: &[(String, String, String)],
    label: &str,
) -> Result<(), String> {
    for (table, op, row) in writes {
        if matches!(table.as_str(), "runs" | "run_bodies") {
            return Err(format!(
                "{label} rewrote historical {table} row {row} via {op}"
            ));
        }
    }
    Ok(())
}

fn t15_incremental_sql_audit(root: &Path) -> Result<(), String> {
    let (path, task) = seed_live_workspace_with_history(root)?;
    install_write_audit(&path)?;
    assert_history_seeded(&path)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    let original = cx.update(|cx| {
        let task = app.read(cx).store.task(task).unwrap();
        (
            task.title.clone(),
            task.stage,
            task.labels.clone(),
            task.approved_plan.clone(),
        )
    });
    let marker = audit_marker(&path)?;
    cx.update_window(handle, |_, _, cx| {
        app.update(cx, |a, cx| {
            a.apply_domain_command_undoable(
                crate::scoped_domain::DomainCommand::TaskTitle {
                    task,
                    title: "T15 undo audit".into(),
                },
                "Task renamed",
                cx,
            );
        });
    })
    .map_err(|error| format!("scoped edit for audit failed: {error:?}"))?;
    finish_pending(&mut cx, handle, &app, "audit edit durable")?;
    let edit_writes = audit_since(&path, marker)?;
    println!("LIVE_AUDIT t15 edit writes={}", audit_summary(&edit_writes));
    assert_no_history_writes(&edit_writes, "scoped task edit")?;
    assert_exact_writes(
        &edit_writes,
        &[("tasks", "UPDATE", task)],
        "scoped task edit",
    )?;

    let marker = audit_marker(&path)?;
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.undo_change(w, cx));
    })
    .map_err(|error| format!("scoped undo for audit failed: {error:?}"))?;
    finish_pending(&mut cx, handle, &app, "audit undo durable")?;
    let undo_writes = audit_since(&path, marker)?;
    println!("LIVE_AUDIT t15 undo writes={}", audit_summary(&undo_writes));
    assert_no_history_writes(&undo_writes, "scoped Undo")?;
    assert_exact_writes(&undo_writes, &[("tasks", "UPDATE", task)], "scoped Undo")?;
    let after = cx.update(|cx| {
        let task = app.read(cx).store.task(task).unwrap();
        (
            task.title.clone(),
            task.stage,
            task.labels.clone(),
            task.approved_plan.clone(),
        )
    });
    if after != original {
        return Err(format!(
            "scoped Undo did not restore owned task fields: before={original:?} after={after:?}"
        ));
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn measure_editor_save(root: &Path, label: &str, history: usize) -> Result<(u128, u128), String> {
    let dir = root.join(label);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = dir.to_string_lossy().into_owned();
    let task = updated_task(&mut store);
    if history > 0 {
        store = store
            .with_loaded_tracked(empty_history_runs(task, history))
            .map_err(|(_, error)| error)?;
    }
    let path = seed_store(&dir, &store)?;
    let (mut cx, handle, app) = open_live(&dir, &path)?;
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let input = a.draft.as_ref().unwrap().title.clone();
            input.update(cx, |state, cx| state.set_value("Perf edit", w, cx));
        });
        w.render_frame(cx);
    })
    .map_err(|error| format!("perf editor open failed: {error:?}"))?;
    let started = Instant::now();
    let mut inner_us = 0u128;
    let saved = cx
        .update_window(handle, |_, w, cx| {
            let inner = Instant::now();
            let saved = app.update(cx, |a, cx| a.request_save_draft(w, cx));
            inner_us = inner.elapsed().as_micros();
            saved
        })
        .map_err(|error| format!("perf editor save failed: {error:?}"))?;
    let ui = started.elapsed().as_micros();
    eprintln!("LIVE_EDITOR_SAVE label={label} inner_us={inner_us} update_window_us={ui}");
    if !saved {
        pump_until(&mut cx, handle, &app, "perf editor durable", |a| {
            !a.live_has_pending_receipts()
        })?;
    }
    let total = started.elapsed().as_micros();
    let disk = read_v4_store(&dir, &path)?;
    if disk.task(task).map(|task| task.title.as_str()) != Some("Perf edit") {
        return Err(format!("{label}: editor save was not durable"));
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok((ui, total))
}

fn measure_settings_save(root: &Path, label: &str) -> Result<(u128, u128), String> {
    let dir = root.join(label);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = dir.to_string_lossy().into_owned();
    let _ = updated_task(&mut store);
    let base = store.max_concurrent_runs();
    let target = if base < 10 { base + 1 } else { base - 1 };
    let path = seed_store(&dir, &store)?;
    let (mut cx, handle, app) = open_live(&dir, &path)?;
    let started = Instant::now();
    let accepted = cx
        .update_window(handle, |_, _, cx| {
            app.update(cx, |a, cx| {
                a.apply_scoped_settings(
                    crate::scoped_settings::SettingsChange::ExecutionConcurrency(target),
                    cx,
                )
            })
        })
        .map_err(|error| format!("settings save failed: {error:?}"))?;
    let ui = started.elapsed().as_micros();
    if accepted {
        pump_until(&mut cx, handle, &app, "settings durable", |a| {
            !a.live_has_pending_receipts()
        })?;
    }
    let total = started.elapsed().as_micros();
    let disk = read_v4_store(&dir, &path)?;
    if disk.max_concurrent_runs() != target {
        return Err(format!("{label}: settings save was not durable"));
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok((ui, total))
}

/// Exercise real macOS hide/activate APIs; the headless platform cannot hide.
fn window_reopen(_root: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    // NSApplication termination exits the process, so this native case cannot
    // share the sequential suite's process with the remaining headless cases.
    if std::env::var_os(SEQUENTIAL_ENV).is_some() {
        let status =
            std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
                .arg("--qa-live-persistence")
                .env(CASE_ENV, "window-reopen")
                .env_remove(SEQUENTIAL_ENV)
                .status()
                .map_err(|e| e.to_string())?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("native window QA failed: {status}"))
        };
    }
    application()
        .with_assets(crate::ui_assets::AppAssets)
        .run(|cx| {
            init(cx);
            let (handle, app) = open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1000.), px(680.)),
                        cx,
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Window reopen QA — isolated fixture".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |w, cx| cx.new(|cx| TaskApp::new_mock(w, cx)),
            )
            .unwrap();
            cx.spawn(async move |cx| {
                for deferred in [false, true, false] {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    cx.update_window(handle.into(), |_, w, cx| {
                        app.update(cx, |a, cx| {
                            assert!(a.can_close_window(cx));
                            if deferred {
                                a.window_close_ready = true;
                                cx.notify();
                            }
                        });
                        if !deferred {
                            crate::close_workspace_window(w, cx);
                        }
                    })
                    .expect("close must retain the window");
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    cx.update(|cx| {
                        crate::reopen_application(cx);
                        assert_eq!(cx.windows().len(), 1, "reopen must not duplicate windows");
                    });
                    cx.update_window(handle.into(), |_, _, cx| {
                        assert!(
                            !app.read(cx).window_close_ready,
                            "deferred close must finish"
                        );
                    })
                    .expect("reopen must retain the original workspace");
                }
                println!("WINDOW_REOPEN_QA native close/reopen cycles passed");
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    Ok(())
}

/// A pending accepted write must drain before the window closes. This proves
/// pending shutdown, not ordinary idle quit.
fn pending_quit_drain(root: &Path) -> Result<(), String> {
    let dir = root.to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.project_mut(1).unwrap().directory = dir.to_string_lossy().into_owned();
    let task = updated_task(&mut store);
    let path = seed_store(&dir, &store)?;
    let (mut cx, handle, app) = open_live(&dir, &path)?;
    let outcome = cx
        .update_window(handle, |_, _, cx| {
            app.update(cx, |a, cx| {
                a.apply_domain_command_undoable(
                    crate::scoped_domain::DomainCommand::TaskTitle {
                        task,
                        title: "Quit drain".into(),
                    },
                    "Task renamed",
                    cx,
                )
            })
        })
        .map_err(|error| format!("quit drain save failed: {error:?}"))?;
    if outcome.is_none() {
        return Err("quit drain save was rejected".into());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    cx.update(|cx| app.update(cx, |a, cx| a.begin_graceful_quit(tx, cx)));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut clean = false;
    while Instant::now() < deadline {
        if matches!(rx.try_recv(), Ok(value) if value) {
            clean = true;
            break;
        }
        let _ = cx.update(|cx| {
            app.update(cx, |a, cx| {
                a.poll_runtime(cx);
            })
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    if !clean {
        return Err("pending shutdown did not drain the accepted write".into());
    }
    let disk = read_v4_store(&dir, &path)?;
    if disk.task(task).map(|task| task.title.as_str()) != Some("Quit drain") {
        return Err("pending shutdown lost the accepted write".into());
    }
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn lazy_research_queue(root: &Path, mode: &str) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.set_default_model("fixture/model".into());
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let goal = store.create_research_goal("Lazy queue".into(), "Reuse saved evidence".into(), 1)?;
    let plan = r#"{"tasks":[{"title":"Collect","instructions":"Find evidence","kind":"collect","depends_on":[]},{"title":"Collect more","instructions":"Extend evidence","kind":"collect","depends_on":[0]},{"title":"Analyze","instructions":"Use both results","kind":"analyze","depends_on":[0,1]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[2]}]}"#;
    let steps = store.apply_research_plan(goal, plan)?;
    let mut saved = Vec::new();
    for step in &steps[..2] {
        let mut run = store.prepare_run(*step)?;
        run.status = "Succeeded".into();
        run.output = format!("Saved evidence for step {step}");
        saved.push((run.id, run.output.clone()));
        store.push_run(run);
        store.set_stage(*step, Stage::Done)?;
    }
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    cx.update(|cx| app.update(cx, |a, cx| {
        a.qa_dispatch_fake = Some(crate::dispatch_admission::FakeDispatchRunner::default());
        assert!(saved.iter().all(|(id, _)| a.store.run_body_is_lazy(*id)));
        assert!(a.store.ready_research_tasks(goal).unwrap().is_empty());
        if mode == "retry" {
            a.run_body_state.insert(saved[0].0, crate::history_reader::BodyLoad::Failed {
                error: "Fixture read failure".into(),
                retry_at: Instant::now() + Duration::from_secs(60),
            });
        }
        a.start_goal_batch(goal, cx);
        if mode == "retry" {
            assert!(matches!(&a.todo_batch.as_ref().unwrap().state,
                crate::batch::BatchState::Paused(reason) if reason.contains("Fixture read failure")));
            assert_eq!(a.store.runs().len(), saved.len());
            a.resume_todo_batch(cx);
        }
        assert_eq!(a.todo_batch.as_ref().unwrap().state, crate::batch::BatchState::Running);
        assert_eq!(a.store.runs().len(), saved.len(), "no launch before hydration");
        assert!(a.history_needs_pump(), "body loading must keep the runtime alive");
    }));
    if mode == "pause" {
        cx.update(|cx| app.update(cx, |a, cx| a.pause_todo_batch(cx)));
        pump_until(&mut cx, handle, &app, "paused body reads", |a| {
            saved.iter().all(|(id, _)| !a.store.run_body_is_lazy(*id))
        })?;
        cx.update(|cx| {
            app.update(cx, |a, cx| {
                assert!(matches!(
                    a.todo_batch.as_ref().unwrap().state,
                    crate::batch::BatchState::Paused(_)
                ));
                assert_eq!(
                    a.store.runs().len(),
                    saved.len(),
                    "hydration must respect pause"
                );
                a.resume_todo_batch(cx);
            })
        });
    }
    advance_until(&mut cx, &app, "lazy research admission", |a| {
        a.qa_dispatch_fake
            .as_ref()
            .is_some_and(|fake| !fake.starts.is_empty())
    })?;
    cx.update(|cx| {
        let a = app.read(cx);
        assert_eq!(a.qa_dispatch_fake.as_ref().unwrap().starts.len(), 1);
        assert_eq!(
            a.store.runs().len(),
            saved.len() + 1,
            "completed steps must not rerun"
        );
        let run = a.store.runs().last().unwrap();
        assert_eq!(run.task_id, steps[2]);
        for (id, body) in &saved {
            assert!(!a.store.run_body_is_lazy(*id));
            assert!(
                run.prompt.contains(body),
                "dependent prompt must include saved evidence"
            );
        }
        assert_eq!(
            a.todo_batch.as_ref().unwrap().state,
            crate::batch::BatchState::Running
        );
    });
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn lazy_dependency_view(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.set_default_model("fixture/model".into());
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let goal =
        store.create_research_goal("Lazy dependency".into(), "Reuse saved evidence".into(), 1)?;
    let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Find evidence","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Use evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#)?;
    let mut run = store.prepare_run(steps[0])?;
    run.status = "Succeeded".into();
    run.output = "Saved prerequisite evidence".into();
    let run_id = run.id;
    store.push_run(run);
    store.set_stage(steps[0], Stage::Done)?;
    // A newer ordinary result supersedes the lazy prerequisite as the startup
    // hydration target, matching a workspace whose latest attempt has no body.
    let other = store.create_research_goal(
        "Newer attempt".into(),
        "Keep startup target off the prerequisite".into(),
        1,
    )?;
    let other_steps = store.apply_research_plan(other, r#"{"tasks":[{"title":"Collect","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#)?;
    let mut newer = store.prepare_run(other_steps[0])?;
    newer.status = "Succeeded".into();
    assert!(newer.output.is_empty());
    store.push_run(newer);
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    pump_until(
        &mut cx,
        handle,
        &app,
        "startup before dependency view",
        |a| !a.live_has_pending_receipts() && startup_gate_clear(a),
    )?;
    cx.update(|cx| {
        let a = app.read(cx);
        assert!(a.store.run_body_is_lazy(run_id));
        assert!(a.store.research_result(steps[0]).is_none());
        assert!(a.store.ready_research_tasks(goal).unwrap().is_empty());
    });
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.open_task(steps[1], w, cx));
    })
    .map_err(|error| error.to_string())?;
    cx.update(|cx| assert!(
        app.read(cx).history_needs_pump(),
        "opening a dependent step must keep the runtime pump alive while the prerequisite body loads"
    ));
    advance_until(&mut cx, &app, "dependency body hydration", |a| {
        !a.store.run_body_is_lazy(run_id) && a.store.research_result(steps[0]).is_some()
    })?;
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        assert!(
            w.find("step-run").disabled().is_none(),
            "retry must unlock after the prerequisite body loads"
        );
    })
    .map_err(|error| error.to_string())?;
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn lazy_dependency_done_retry(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.set_default_model("fixture/model".into());
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let goal = store.create_research_goal(
        "Done step retry".into(),
        "Hydrate lazy prerequisite for failed retry of a Done step".into(),
        1,
    )?;
    let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Find evidence","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Use evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#)?;
    let mut collect_run = store.prepare_run(steps[0])?;
    collect_run.status = "Succeeded".into();
    collect_run.output = "Saved prerequisite evidence".into();
    let collect_run_id = collect_run.id;
    store.push_run(collect_run);
    store.set_stage(steps[0], Stage::Done)?;

    let mut prior_analyze = store.prepare_run(steps[1])?;
    prior_analyze.status = "Succeeded".into();
    prior_analyze.output = "Prior analysis".into();
    store.push_run(prior_analyze);
    store.set_stage(steps[1], Stage::Done)?;

    // A subsequent retry failed without an [error] log prefix while stage remained Done.
    let mut failed_retry = store.prepare_run(steps[1])?;
    failed_retry.status = "Failed".into();
    failed_retry.output = "Upstream rate limit".into();
    store.push_run(failed_retry);

    // Keep startup hydration off the prerequisite so it remains lazy until steps[1] is opened.
    let other = store.create_research_goal(
        "Newer attempt".into(),
        "Keep startup target off the prerequisite".into(),
        1,
    )?;
    let other_steps = store.apply_research_plan(other, r#"{"tasks":[{"title":"Collect","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#)?;
    let mut newer = store.prepare_run(other_steps[0])?;
    newer.status = "Succeeded".into();
    assert!(newer.output.is_empty());
    store.push_run(newer);

    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    pump_until(
        &mut cx,
        handle,
        &app,
        "startup before done-step retry view",
        |a| !a.live_has_pending_receipts() && startup_gate_clear(a),
    )?;
    cx.update(|cx| {
        let a = app.read(cx);
        assert!(a.store.run_body_is_lazy(collect_run_id));
        assert!(a.store.research_result(steps[0]).is_none());
    });
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.open_task(steps[1], w, cx));
    })
    .map_err(|error| error.to_string())?;
    cx.update(|cx| {
        assert!(
            app.read(cx).history_needs_pump(),
            "opening a failed retry of a Done step must hydrate its lazy prerequisite"
        )
    });
    advance_until(&mut cx, &app, "done-step retry dependency hydration", |a| {
        !a.store.run_body_is_lazy(collect_run_id) && a.store.research_result(steps[0]).is_some()
    })?;
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        assert!(
            w.find("step-run").disabled().is_none(),
            "Retry step must unlock after the prerequisite body loads"
        );
        assert!(
            w.try_find(format!("step-prerequisite-{}", steps[0]))
                .is_none(),
            "hydrated prerequisite must not appear as unfinished"
        );
    })
    .map_err(|error| error.to_string())?;
    cx.update(|cx| {
        let reason = app
            .read(cx)
            .store
            .step_block_reason(steps[1])
            .expect("blocked step must expose failure detail");
        assert!(
            reason.contains("Last attempt failed"),
            "unexpected block reason: {reason}"
        );
    });
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

fn archive_permanent_delete(root: &Path) -> Result<(), String> {
    use crate::archive_app::ArchiveTarget;
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store = Store::empty();
    store.set_default_model("fixture/model".into());
    store.project_mut(1).unwrap().directory = root.to_string_lossy().into_owned();
    let topic = store.create_topic(1, "Delete fixture topic")?;
    let goal = store.create_research_goal_in_topic(
        "Delete fixture".into(),
        "Scope".into(),
        1,
        Some(topic),
    )?;
    let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect","instructions":"Find evidence","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#)?;
    let mut run = store.prepare_run(steps[0])?;
    run.status = "Succeeded".into();
    run.output = "Saved evidence to delete".into();
    let run_id = run.id;
    store.push_run(run);
    store.set_stage(steps[0], Stage::Done)?;
    store.set_topic_archived(topic, true)?;
    let other = store.create_task("Unrelated", 1, Stage::InProgress, None)?;
    let path = seed_store(root, &store)?;
    let (mut cx, handle, app) = open_live(root, &path)?;
    pump_until(
        &mut cx,
        handle,
        &app,
        "startup receipts before deletion",
        |a| !a.live_has_pending_receipts() && startup_gate_clear(a),
    )?;
    cx.update(|cx| {
        app.update(cx, |a, cx| {
            assert!(a.store.run_body_is_lazy(run_id));
            let target = ArchiveTarget::Task(goal);
            let reviewed = a.store.archive_deletion(target).unwrap();
            a.confirm_delete_archived(target, reviewed, cx);
            assert!(a.error.is_empty(), "{}", a.error);
            assert!(a.store.task(goal).is_none(), "deletion must be accepted");
            assert_ne!(
                a.toast, "Archived research permanently deleted",
                "wait for durable receipt"
            );
        })
    });
    advance_until(&mut cx, &app, "durable archived deletion", |a| {
        !a.live_has_pending_receipts() && a.toast == "Archived research permanently deleted"
    })?;
    let disk = read_v4_store(root, &path)?;
    assert!(disk.task(goal).is_none());
    assert!(steps.iter().all(|id| disk.task(*id).is_none()));
    assert!(!disk.runs().iter().any(|run| run.id == run_id));
    assert!(disk.task(other).is_some());
    assert!(
        disk.topic(topic).is_none(),
        "the emptied archived topic is removed with its last goal"
    );
    let database = crate::sqlite_v4::SqliteV4::open(&path, root, INCARNATION)?;
    assert!(
        database.body(run_id)?.is_none(),
        "delete saved body, not just its index"
    );
    cx.update(|cx| assert!(app.read(cx).undo.is_empty()));
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
    Ok(())
}

//! T13 S1 isolated executor QA: persistence failure and pending retry through
//! the real `TaskApp` storage path. No model or external process is started;
//! fake/headless execution only.

use crate::app::{Scope, TaskApp};
use crate::domain::{Stage, Store};
use crate::persistence::Storage;
use crate::research::ResearchKind;
use gpui_kit::{test::TestWindowExt, *};
use std::{path::Path, sync::Arc, time::Duration};

pub fn run() {
    let root = std::env::current_dir()
        .unwrap()
        .join(format!(".local/command-qa/{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    typed_intent_checks(&root);
    println!("Command QA passed · {}", root.display());
}

fn base_store(directory: &Path) -> Store {
    let mut store = Store::empty();
    let project_directory = directory.join("workspace/projects/project-1");
    std::fs::create_dir_all(&project_directory).unwrap();
    store.project_at_mut(0).unwrap().directory = project_directory.to_string_lossy().into_owned();
    store.set_default_model("qa/model".into());
    store.research_config_mut().models = [
        "qa/model".into(),
        "qa/model".into(),
        "qa/model".into(),
        "qa/model".into(),
    ];
    store
}

fn request_plan_fixture(directory: &Path) -> (Store, u64) {
    let mut store = base_store(directory);
    let request = store
        .create_research_request(1, None, "Compare two public sources and cite both.")
        .unwrap();
    (store, request)
}

fn regeneration_fixture(
    directory: &Path,
    material: bool,
) -> (Store, u64, Option<std::path::PathBuf>) {
    let mut store = base_store(directory);
    let topic = store.create_topic(1, "Regeneration topic").unwrap();
    let goal = store
        .create_research_goal_in_topic(
            "Regeneration goal".into(),
            "Regenerate a report.".into(),
            1,
            Some(topic),
        )
        .unwrap();
    store.apply_research_plan(goal, PLAN).unwrap();
    let advise = store
        .tasks()
        .iter()
        .find(|task| {
            task.research
                .as_ref()
                .is_some_and(|research| research.kind == ResearchKind::Advise)
        })
        .map(|task| task.id)
        .unwrap();
    let goal_id = store
        .task(advise)
        .and_then(|task| task.research.as_ref())
        .map(|research| research.goal_id)
        .unwrap();
    // Create genuine completed prerequisite runs in phase/dependency order.
    let mut prerequisites: Vec<u64> = store
        .tasks()
        .iter()
        .filter(|task| {
            task.research.as_ref().is_some_and(|research| {
                research.goal_id == goal_id
                    && research.kind != ResearchKind::Advise
                    && research.kind != ResearchKind::Goal
            })
        })
        .map(|task| task.id)
        .collect();
    prerequisites.sort_by_key(|id| {
        let kind = store
            .task(*id)
            .and_then(|task| task.research.as_ref())
            .map(|research| research.kind)
            .unwrap_or(ResearchKind::Collect);
        ResearchKind::ALL
            .iter()
            .position(|candidate| *candidate == kind)
            .unwrap_or(0)
    });
    for id in prerequisites {
        let mut completed = store.prepare_run(id).unwrap();
        completed.status = "Succeeded".into();
        completed.output = format!(
            "Completed {} evidence with a retained source.",
            completed
                .research_kind
                .map(|kind| kind.label())
                .unwrap_or("research")
        );
        completed.input_signature = store.research_signature(id).unwrap();
        store.push_run(completed);
        store.set_stage(id, Stage::Done).unwrap();
    }
    let material_path = material.then(|| install_material(&mut store, directory, advise));
    let mut source = store.prepare_run(advise).unwrap();
    source.id = 100;
    source.status = "Succeeded".into();
    source.output = serde_json::json!({
        "status": "complete",
        "report": "Prior validated report body with source-linked evidence.",
        "blocker": null,
        "sources": [{
            "title": "Example source",
            "url": "https://example.com/source",
            "published_at": "unknown"
        }]
    })
    .to_string();
    source.input_signature = store.research_signature(advise).unwrap();
    store.push_run(source);
    (store, 100, material_path)
}

const PLAN: &str = r#"{"tasks":[
    {"title":"Collect one","instructions":"Collect one.","kind":"collect","depends_on":[]},
    {"title":"Analyze","instructions":"Analyze.","kind":"analyze","depends_on":[0]},
    {"title":"Report","instructions":"Report.","kind":"advise","depends_on":[1]}
]}"#;

fn app_for(
    path: &Path,
    workspace_root: &Path,
) -> (HeadlessAppContext, AnyWindowHandle, Entity<TaskApp>) {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(init);
    let mut app = None;
    let window = cx
        .open_window(size(px(1000.), px(680.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.workspace_root = Some(workspace_root.to_path_buf());
                a.attach_storage(Storage::new(path.to_path_buf()), w, cx);
                a.set_scope_identity(Scope::All);
                cx.notify();
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    (cx, window.into(), app.unwrap())
}

fn install_material(store: &mut Store, directory: &Path, task_id: u64) -> std::path::PathBuf {
    // A real 1x1 PNG, not only a magic-byte prefix.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let attachment = crate::attachments::import_bytes(directory, "evidence.png", PNG).unwrap();
    let path = crate::attachments::resolve(directory, &attachment).unwrap();
    store
        .task_mut(task_id)
        .unwrap()
        .attachments
        .push(attachment);
    path
}

fn typed_intent_checks(root: &Path) {
    // Request-plan failure/retry preserves revision ownership and atomic mapping.
    let directory = root.join("request-plan");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("workspace.sqlite3");
    let (store, request) = request_plan_fixture(&directory);
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle, app) = app_for(&path, &directory);
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_runs BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT, 'qa request failure'); END;",
    )
    .unwrap();
    drop(db);
    let (pending, run_id) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            let run = a.store.prepare_request_plan(request).unwrap();
            let run_id = run.id;
            let prepared = a.prepare_run_dispatch(run, vec![], cx).unwrap();
            assert!(
                a.commit_prepared_dispatch(
                    prepared,
                    crate::app::LaunchIntent::RequestPlan {
                        request_id: request
                    },
                    cx,
                )
                .is_none()
            );
            (a.pending_dispatch.is_some(), run_id)
        })
    });
    assert!(pending);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TRIGGER reject_runs;").unwrap();
    drop(db);
    let (mapping, pending) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            a.retry_pending_saves(cx);
            (
                a.store
                    .research_requests()
                    .iter()
                    .find(|value| value.id == request)
                    .and_then(|value| value.planning_run_id),
                a.pending_dispatch.is_some(),
            )
        })
    });
    assert_eq!(mapping, Some(run_id));
    assert!(!pending);
    cx.update(|cx| app.update(cx, |a, _| a.queued_runs.clear()));

    // Stale request input after preparation is rejected before any run/mapping.
    let directory = root.join("request-stale");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("workspace.sqlite3");
    let (store, request) = request_plan_fixture(&directory);
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle, app) = app_for(&path, &directory);
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    let (rejected, runs, pending) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            let run = a.store.prepare_request_plan(request).unwrap();
            let prepared = a.prepare_run_dispatch(run, vec![], cx).unwrap();
            if let Some(value) = a.store.request_mut(request) {
                value.input = "A different request after preparation.".into();
            }
            let rejected = a
                .commit_prepared_dispatch(
                    prepared,
                    crate::app::LaunchIntent::RequestPlan {
                        request_id: request,
                    },
                    cx,
                )
                .is_none();
            (rejected, a.store.runs().len(), a.pending_dispatch.is_some())
        })
    });
    assert!(rejected);
    assert_eq!(runs, 0);
    assert!(pending);
    let discarded = cx.update(|cx| app.update(cx, |a, cx| a.discard_pending_dispatch(cx)));
    assert!(discarded);
    assert!(!cx.update(|cx| app.read(cx).pending_dispatch.is_some()));

    // Ordinary report regeneration: failure/retry must stay research-owned.
    let directory = root.join("report-regeneration");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("workspace.sqlite3");
    let (store, source_id, _) = regeneration_fixture(&directory, false);
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle, app) = app_for(&path, &directory);
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_runs BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT, 'qa regeneration failure'); END;",
    )
    .unwrap();
    drop(db);
    let pending = cx.update(|cx| {
        app.update(cx, |a, cx| {
            let run = crate::research::prepare_report_regeneration(&a.store, source_id, "shorter")
                .unwrap();
            let prepared = a.prepare_run_dispatch(run, vec![], cx).unwrap();
            assert!(
                a.commit_prepared_dispatch(
                    prepared,
                    crate::app::LaunchIntent::ReportRegeneration {
                        source_id,
                        style: "shorter".into(),
                    },
                    cx,
                )
                .is_none()
            );
            a.pending_dispatch.is_some()
        })
    });
    assert!(pending);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TRIGGER reject_runs;").unwrap();
    drop(db);
    let (fresh, toast, pending) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            a.retry_pending_saves(cx);
            (
                a.store
                    .runs()
                    .iter()
                    .find(|run| {
                        run.research_kind == Some(ResearchKind::Advise) && run.id != source_id
                    })
                    .map(|run| run.id),
                a.toast.clone(),
                a.pending_dispatch.is_some(),
            )
        })
    });
    assert!(
        fresh.is_some(),
        "the retry must create one fresh report run"
    );
    assert!(toast.contains("research execution slot"));
    assert!(!pending);
    cx.update(|cx| app.update(cx, |a, _| a.queued_runs.clear()));

    // Retry re-runs the original material/browser preparation on the fresh run.
    let directory = root.join("regeneration-materials");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("workspace.sqlite3");
    let (mut store, source_id, _) = regeneration_fixture(&directory, true);
    store
        .run_mut(source_id)
        .unwrap()
        .logs
        .push(crate::research::BROWSER_HANDOFF_LOG.into());
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle, app) = app_for(&path, &directory);
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_runs BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT, 'qa material retry'); END;",
    )
    .unwrap();
    drop(db);
    let pending = cx.update(|cx| {
        app.update(cx, |a, cx| {
            let run = crate::research::prepare_report_regeneration(&a.store, source_id, "shorter")
                .unwrap();
            let prepared = a.prepare_run_dispatch(run, vec![], cx).unwrap();
            assert!(
                a.commit_prepared_dispatch(
                    prepared,
                    crate::app::LaunchIntent::ReportRegeneration {
                        source_id,
                        style: "shorter".into(),
                    },
                    cx,
                )
                .is_none()
            );
            a.pending_dispatch.is_some()
        })
    });
    assert!(pending);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TRIGGER reject_runs;").unwrap();
    drop(db);
    let (attachments, prompt, queued_files, pending) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            a.retry_pending_saves(cx);
            let run = a
                .store
                .runs()
                .iter()
                .find(|run| run.research_kind == Some(ResearchKind::Advise) && run.id != source_id)
                .unwrap();
            (
                run.attachments.len(),
                (
                    run.prompt.matches("Attached material").count(),
                    run.prompt.matches("BROWSER CONTROL").count(),
                ),
                a.queued_runs
                    .iter()
                    .find(|(id, _)| *id == run.id)
                    .map(|(_, files)| files.len()),
                a.pending_dispatch.is_some(),
            )
        })
    });
    assert_eq!(attachments, 1);
    assert_eq!(prompt, (1, 1), "material and browser context appended once");
    assert_eq!(queued_files, Some(1));
    assert!(!pending);
    cx.update(|cx| app.update(cx, |a, _| a.queued_runs.clear()));

    // Missing/changed material is rejected on retry, not silently omitted.
    let directory = root.join("regeneration-material-missing");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("workspace.sqlite3");
    let (store, source_id, material_path) = regeneration_fixture(&directory, true);
    let baseline_runs = store.runs().len();
    let attachment_path = material_path.expect("material fixture path");
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle, app) = app_for(&path, &directory);
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_runs BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT, 'qa material missing'); END;",
    )
    .unwrap();
    drop(db);
    let pending = cx.update(|cx| {
        app.update(cx, |a, cx| {
            let run = crate::research::prepare_report_regeneration(&a.store, source_id, "shorter")
                .unwrap();
            let prepared = a.prepare_run_dispatch(run, vec![], cx).unwrap();
            assert!(
                a.commit_prepared_dispatch(
                    prepared,
                    crate::app::LaunchIntent::ReportRegeneration {
                        source_id,
                        style: "shorter".into(),
                    },
                    cx,
                )
                .is_none()
            );
            a.pending_dispatch.is_some()
        })
    });
    assert!(pending);
    std::fs::write(&attachment_path, b"changed material bytes").unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("DROP TRIGGER reject_runs;").unwrap();
    drop(db);
    let (runs, pending, queued) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            a.retry_pending_saves(cx);
            (
                a.store.runs().len(),
                a.pending_dispatch.is_some(),
                a.queued_runs.len(),
            )
        })
    });
    assert_eq!(
        runs, baseline_runs,
        "changed material must not add a run or drop prerequisite history"
    );
    assert!(!pending, "stale material intent is explicitly resolved");
    assert_eq!(queued, 0);

    // Stale regeneration source is rejected, then the pending intent is discardable.
    let directory = root.join("regeneration-stale");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("workspace.sqlite3");
    let (store, source_id, _) = regeneration_fixture(&directory, false);
    let baseline_runs = store.runs().len();
    let source_task = store
        .runs()
        .iter()
        .find(|run| run.id == source_id)
        .unwrap()
        .task_id;
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle, app) = app_for(&path, &directory);
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    let (rejected, runs, pending) = cx.update(|cx| {
        app.update(cx, |a, cx| {
            let run = crate::research::prepare_report_regeneration(&a.store, source_id, "shorter")
                .unwrap();
            let prepared = a.prepare_run_dispatch(run, vec![], cx).unwrap();
            a.store.task_mut(source_task).unwrap().description =
                "Changed after regeneration was prepared.".into();
            let rejected = a
                .commit_prepared_dispatch(
                    prepared,
                    crate::app::LaunchIntent::ReportRegeneration {
                        source_id,
                        style: "shorter".into(),
                    },
                    cx,
                )
                .is_none();
            (rejected, a.store.runs().len(), a.pending_dispatch.is_some())
        })
    });
    assert!(rejected);
    assert_eq!(
        runs, baseline_runs,
        "only the original prerequisite/source runs remain"
    );
    assert!(pending);
    assert!(cx.update(|cx| app.update(cx, |a, cx| a.discard_pending_dispatch(cx))));
}

fn screenshot(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, directory: &Path, name: &str) {
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(40));
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.capture_screenshot(handle)
        .unwrap()
        .save(directory.join(name))
        .unwrap();
}

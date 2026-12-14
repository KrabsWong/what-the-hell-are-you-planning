//! Focused offline acceptance for typed result presentation. No model or browser runs.
use crate::{
    app::{Scope, TaskApp},
    appearance::Appearance,
    domain::{Stage, Store},
    persistence::Storage,
    research::{self, ResearchKind, Source},
    result_presentation::{EvidenceQuality, ResultKind, present_run},
};
use gpui_kit::{test::TestWindowExt, *};
use std::{path::Path, sync::Arc, time::Duration};

const PLAN: &str = r#"{"tasks":[{"title":"Collect evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analyze findings","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Write report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#;

#[derive(Clone, Copy, Debug)]
enum OrdinaryState {
    Complete,
    Partial,
    Running,
    Stale,
    Failed,
    Cancelled,
    Regenerating,
}

pub fn run() {
    let root = std::env::current_dir().unwrap().join(format!(
        ".local/result-presentation-qa/{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    if std::env::var("PLANNING_REFRESH_PREVIEW").as_deref() == Ok("1") {
        refresh_preview(&root);
        return;
    }
    if std::env::var("PLANNING_TECHNICAL_QA").as_deref() == Ok("1") {
        atomic_reader_navigation_check(&root);
        return;
    }
    pure_checks();
    lazy_reader_check(&root);
    atomic_reader_navigation_check(&root);
    render_matrix(&root);
    copy_result_check(&root);
    println!("Result presentation QA passed · {}", root.display());
}

fn workspace(directory: &Path) -> Store {
    let mut store = Store::mock();
    store.project_at_mut(0).unwrap().directory = directory.to_string_lossy().into();
    store.set_default_model("qa/result-presentation".into());
    store.research_config_mut().models =
        ["qa/plan", "qa/collect", "qa/analyze", "qa/advise"].map(String::from);
    store
}

fn add_run(store: &mut Store, task: u64, status: &str, output: &str) -> u64 {
    let mut run = store.prepare_run(task).unwrap();
    run.status = status.into();
    run.output = output.into();
    run.sources = vec![Source {
        title: "Isolated QA source".into(),
        url: "https://example.com/result-presentation".into(),
        published_at: "2026-11-08 QA".into(),
    }];
    run.ended_at = Some(crate::opencode::timestamp());
    run.exit_code = Some(0);
    let id = run.id;
    store.push_run(run);
    id
}

fn ordinary_fixture(directory: &Path, state: OrdinaryState) -> (Store, u64, u64) {
    let mut store = workspace(directory);
    let goal = store
        .create_research_goal(
            "Ordinary research result QA".into(),
            "Three steps used to exercise ordinary result presentation.".into(),
            1,
        )
        .unwrap();
    let steps = store.apply_research_plan(goal, PLAN).unwrap();
    add_run(&mut store, steps[0], "Succeeded", "Collected evidence body");
    add_run(&mut store, steps[1], "Succeeded", "Analyzed findings body");
    let report_status = match state {
        OrdinaryState::Running => "Running",
        OrdinaryState::Failed => "Failed",
        OrdinaryState::Cancelled => "Cancelled",
        _ => "Succeeded",
    };
    let output = match state {
        OrdinaryState::Partial => {
            format!(
                "{}\n\nOrdinary partial report body",
                research::EVIDENCE_GAP_NOTE
            )
        }
        OrdinaryState::Running => "Writing the report from collected evidence".into(),
        OrdinaryState::Failed => {
            r#"{"status":"complete","report":"unvalidated raw envelope"#.into()
        }
        OrdinaryState::Cancelled => {
            r#"{"status":"partial","report":"cancelled raw envelope"#.into()
        }
        _ => "Ordinary complete report body".into(),
    };
    let report = add_run(&mut store, steps[2], report_status, &output);
    if matches!(
        state,
        OrdinaryState::Complete
            | OrdinaryState::Partial
            | OrdinaryState::Stale
            | OrdinaryState::Regenerating
    ) {
        for task in &steps {
            store.set_stage(*task, Stage::Done).unwrap();
        }
    }
    if matches!(state, OrdinaryState::Regenerating) {
        let mut active = store
            .runs()
            .iter()
            .find(|run| run.id == report)
            .unwrap()
            .clone();
        active.id = store.runs().iter().map(|run| run.id).max().unwrap_or(0) + 1;
        active.status = "Running".into();
        active.output = "Regenerating the ordinary report".into();
        active.session_id = Some("ses_qa_ordinary_regeneration".into());
        store.push_run(active);
    }
    if matches!(state, OrdinaryState::Stale) {
        store
            .task_mut(steps[2])
            .unwrap()
            .description
            .push_str(" changed after completion");
    }
    (store, steps[2], report)
}

fn pure_checks() {
    let directory =
        std::env::temp_dir().join(format!("result-presentation-pure-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();

    for state in [
        OrdinaryState::Complete,
        OrdinaryState::Partial,
        OrdinaryState::Running,
        OrdinaryState::Stale,
        OrdinaryState::Failed,
        OrdinaryState::Cancelled,
        OrdinaryState::Regenerating,
    ] {
        let (store, _task, run_id) = ordinary_fixture(&directory, state);
        let run = store.runs().iter().find(|run| run.id == run_id).unwrap();
        let presentation = present_run(&store, run);
        match state {
            OrdinaryState::Complete => {
                assert_eq!(presentation.kind, ResultKind::FinalReport);
                assert_eq!(presentation.quality, EvidenceQuality::Complete);
                assert!(presentation.has_final_report);
            }
            OrdinaryState::Partial => {
                assert_eq!(presentation.quality, EvidenceQuality::Partial);
                assert!(presentation.notice.is_some());
                assert!(presentation.reader_text().contains("Evidence gaps:"));
            }
            OrdinaryState::Running => {
                assert_eq!(presentation.kind, ResultKind::LiveProgress);
                assert!(presentation.reader_markdown.is_empty());
            }
            OrdinaryState::Stale => {
                assert!(presentation.freshness.stale_input);
                assert!(!presentation.has_final_report);
                assert!(!presentation.reader_markdown.is_empty());
            }
            OrdinaryState::Failed | OrdinaryState::Cancelled => {
                assert_eq!(presentation.quality, EvidenceQuality::NotValidated);
                assert!(presentation.reader_markdown.is_empty());
                assert!(!presentation.reader_text().contains("raw envelope"));
            }
            OrdinaryState::Regenerating => {
                assert!(presentation.freshness.regenerating);
                assert!(presentation.has_final_report);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&directory);
}

fn render_matrix(root: &Path) {
    for (width, height) in [(1440., 920.), (1000., 680.)] {
        for mode in [Appearance::Light, Appearance::Dark] {
            let directory = root.join(format!("{mode:?}-{width}"));
            std::fs::create_dir_all(&directory).unwrap();
            for (state, name) in [
                (OrdinaryState::Complete, "ordinary-complete"),
                (OrdinaryState::Partial, "ordinary-partial"),
                (OrdinaryState::Running, "ordinary-running"),
                (OrdinaryState::Stale, "ordinary-stale"),
                (OrdinaryState::Failed, "ordinary-failed"),
                (OrdinaryState::Cancelled, "ordinary-cancelled"),
                (OrdinaryState::Regenerating, "ordinary-regenerating"),
            ] {
                let (mut store, task, run) = ordinary_fixture(&directory, state);
                store.set_appearance(mode);
                let path = directory.join(format!("{name}.sqlite3"));
                Storage::new(path.clone()).save(&store).unwrap();
                screenshot_ordinary(
                    store,
                    &path,
                    task,
                    run,
                    &directory,
                    &format!("{name}.png"),
                    width,
                    height,
                );
            }
        }
    }
}

fn with_app<F>(
    store: Store,
    path: &Path,
    width: f32,
    height: f32,
    configure: F,
) -> (HeadlessAppContext, AnyWindowHandle)
where
    F: FnOnce(&mut TaskApp, &mut Window, &mut Context<TaskApp>),
{
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(init);
    let handle = cx
        .open_window(size(px(width), px(height)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(path.to_path_buf()), w, cx);
                assert!(a.storage_error.is_empty(), "{}", a.storage_error);
                let appearance = store.appearance();
                a.store = store;
                a.set_appearance(appearance, w, cx);
                configure(a, w, cx);
                cx.notify();
            });
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap()
        .into();
    (cx, handle)
}

fn screenshot_ordinary(
    store: Store,
    path: &Path,
    task: u64,
    run: u64,
    directory: &Path,
    name: &str,
    width: f32,
    height: f32,
) {
    let (mut cx, handle) = with_app(store, path, width, height, |a, _, _| {
        a.set_result_selection(Some(task), Some(run));
        a.show_run_result = true;
    });
    screenshot(&mut cx, handle, directory, name);
    cx.update_window(handle, |_, w, _| {
        let gap_tag = w.try_find("run-evidence-gap");
        assert_eq!(gap_tag.is_some(), name == "ordinary-partial.png");
        if let Some(tag) = gap_tag {
            assert_eq!(tag.label(), Some("Evidence gaps"));
        }
    })
    .unwrap();
}

fn screenshot(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, directory: &Path, name: &str) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    cx.capture_screenshot(handle)
        .unwrap()
        .save(directory.join(name))
        .unwrap();
}

fn refresh_preview(root: &Path) {
    let (store, report_task, _) = ordinary_fixture(root, OrdinaryState::Complete);
    let goal = store.owning_research_goal(report_task).unwrap();
    let path = root.join("workspace.sqlite3");
    let database =
        crate::sqlite_v4::SqliteV4::create_seeded(&path, root, 0x52_45_46, &store).unwrap();
    let lazy = database.load_store_lazy().unwrap();
    let reader = crate::history_reader::HistoryReader::start(&path, root, 0x52_45_46).unwrap();
    application()
        .with_assets(crate::ui_assets::AppAssets)
        .run(move |cx| {
            init(cx);
            open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1440.), px(920.)),
                        cx,
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Needs refresh fix — isolated test".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                |w, cx| {
                    let app = cx.new(|cx| TaskApp::new_mock(w, cx));
                    app.update(cx, |a, cx| {
                        a.store = lazy;
                        a.history_reader = Some(reader);
                        a.set_appearance(Appearance::Dark, w, cx);
                        a.open_task(goal, w, cx);
                    });
                    app
                },
            )
            .unwrap();
            cx.activate(true);
        });
}

fn lazy_reader_check(root: &Path) {
    let directory = root.join("lazy-reader");
    std::fs::create_dir_all(&directory).unwrap();
    let (mut store, report_task, report_run) =
        ordinary_fixture(&directory, OrdinaryState::Complete);
    let goal = store.owning_research_goal(report_task).unwrap();
    let steps = store.research_children(goal);
    let first = store
        .runs()
        .iter()
        .find(|run| {
            run.research_kind == Some(ResearchKind::Collect)
                && store.owning_research_goal(run.task_id)
                    == store.owning_research_goal(report_task)
        })
        .unwrap();
    let (first_task, first_run, first_body) = (first.task_id, first.id, first.output.clone());
    let report_body = store
        .runs()
        .iter()
        .find(|run| run.id == report_run)
        .unwrap()
        .output
        .clone();
    for id in [first_run, report_run] {
        store.run_mut(id).unwrap().output.clear();
        store.mark_lazy_body(id);
    }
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
                // No reader worker: hold each loading transition deterministically.
                a.store = store;
                a.open_task(goal, w, cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle: AnyWindowHandle = window.into();
    cx.update_window(handle, |_, w, cx| {
        for mode in [Appearance::Light, Appearance::Dark] {
            app.update(cx, |a, cx| a.set_appearance(mode, w, cx));
            w.render_frame(cx);
            for step in &steps {
                w.find(format!("subtask-{step}"));
                assert!(
                    w.try_find(format!("subtask-refresh-{step}")).is_none(),
                    "current lazy results and dependencies must not need refresh"
                );
            }
        }
        app.update(cx, |a, _| a.store.clear_lazy_body(first_run));
        w.render_frame(cx);
        for step in &steps {
            w.find(format!("subtask-refresh-{step}"));
        }
        app.update(cx, |a, _| {
            a.store.mark_lazy_body(first_run);
            a.store
                .run_mut(first_run)
                .unwrap()
                .input_signature
                .push_str(" changed");
        });
        w.render_frame(cx);
        for step in &steps {
            w.find(format!("subtask-refresh-{step}"));
        }
        app.update(cx, |a, cx| {
            let signature = &mut a.store.run_mut(first_run).unwrap().input_signature;
            signature.truncate(signature.len() - " changed".len());
            a.open_task(first_task, w, cx);
            a.show_task_result(first_run, cx);
        });
        w.render_frame(cx);
        assert_eq!(
            w.find("run-result-kind").label(),
            Some("Loading saved report…")
        );
        assert!(w.find("research-result-scroll").visible());
        app.update(cx, |a, cx| {
            a.open_task(report_task, w, cx);
            a.show_task_result(report_run, cx);
            a.store.hydrate_run_body(first_run, first_body);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(
            app.read(cx).selected_run(),
            Some(report_run),
            "an older body's arrival must not change selection"
        );
        assert_eq!(
            w.find("run-result-kind").label(),
            Some("Loading saved report…")
        );
        app.update(cx, |a, cx| {
            a.run_body_state.insert(
                report_run,
                crate::history_reader::BodyLoad::Failed {
                    error: "Isolated read failure".into(),
                    retry_at: std::time::Instant::now() + Duration::from_secs(60),
                },
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(
            w.find("run-result-kind").label(),
            Some("Report unavailable")
        );
        assert!(w.find("retry-result-body").visible());
        app.update(cx, |a, cx| {
            a.run_body_state.remove(&report_run);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(
            w.find("run-result-kind").label(),
            Some("Loading saved report…")
        );
        app.update(cx, |a, cx| {
            a.store.hydrate_run_body(report_run, report_body);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(w.find("run-result-kind").label(), Some("Final report"));
        assert!(w.try_find("retry-result-body").is_none());
        assert_eq!(app.read(cx).selected_run(), Some(report_run));
    })
    .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(directory.join("hydrated-report.png"))
        .unwrap();
    cx.update_window(handle, |_, w, _| w.remove_window())
        .unwrap();
    println!(
        "Lazy reader distinguishes loading, read failure and hydrated content without changing selection"
    );
}

fn atomic_reader_navigation_check(root: &Path) {
    let directory = root.join("atomic-reader-navigation");
    std::fs::create_dir_all(&directory).unwrap();
    let (store, report_task, report_run) = ordinary_fixture(&directory, OrdinaryState::Complete);
    let goal = store.owning_research_goal(report_task).unwrap();
    let steps = store.research_children(goal);
    let first_task = steps[0];
    let analysis_task = steps[1];
    let run_for = |task| {
        store
            .runs()
            .iter()
            .rev()
            .find(|run| run.task_id == task)
            .unwrap()
            .id
    };
    let first_run = run_for(first_task);
    let analysis_run = run_for(analysis_task);
    let path = directory.join("workspace.sqlite3");
    let incarnation = 0x41_54_4f_4d;
    let database =
        crate::sqlite_v4::SqliteV4::create_seeded(&path, &directory, incarnation, &store).unwrap();
    let mut lazy = database.load_store_lazy().unwrap();
    lazy.hydrate_run_body(first_run, database.body(first_run).unwrap().unwrap());
    let reader =
        crate::history_reader::HistoryReader::start(&path, &directory, incarnation).unwrap();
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
                a.store = lazy;
                a.history_reader = Some(reader);
                a.open_sidebar_task(first_task, w, cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle: AnyWindowHandle = window.into();
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        assert_eq!(app.read(cx).selected_run(), Some(first_run));
        app.update(cx, |a, cx| {
            a.request_sidebar_task(1, report_task, w, cx);
            assert_eq!(
                a.pending_result_navigation
                    .as_ref()
                    .map(|pending| pending.run_id),
                Some(report_run)
            );
            assert_eq!(
                a.selected_run(),
                Some(first_run),
                "retain the old reader while preparing the destination"
            );
            a.request_sidebar_task(1, analysis_task, w, cx);
            assert_eq!(
                a.pending_result_navigation
                    .as_ref()
                    .map(|pending| pending.run_id),
                Some(analysis_run)
            );
            assert_eq!(
                a.selected_run(),
                Some(first_run),
                "a newer click replaces only the pending destination"
            );
        });
        w.render_frame(cx);
        assert_eq!(
            w.find("run-result-kind").label(),
            Some("Intermediate evidence")
        );
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| a.poll_history_io(cx));
            w.render_frame(cx);
            assert_ne!(
                app.read(cx).selected_run(),
                Some(report_run),
                "the obsolete destination must never take over"
            );
            assert_eq!(
                w.find("run-result-kind").label(),
                Some("Intermediate evidence")
            );
        })
        .unwrap();
        if cx.update(|cx| app.read(cx).selected_run() == Some(analysis_run)) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "prepared result did not open"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.store.run_mut(report_run).unwrap().output.clear();
            a.store.mark_lazy_body(report_run);
            a.run_body_state.remove(&report_run);
            a.request_sidebar_task(1, report_task, w, cx);
            assert!(a.pending_result_navigation.is_some());
            a.navigate(Scope::Settings, w, cx);
            assert!(a.pending_result_navigation.is_none());
        });
        w.render_frame(cx);
    })
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| a.poll_history_io(cx));
            w.render_frame(cx);
            assert_eq!(
                app.read(cx).scope(),
                Scope::Settings,
                "late body replies must not reopen a cancelled destination"
            );
        })
        .unwrap();
        if cx.update(|cx| !app.read(cx).store.run_body_is_lazy(report_run)) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cancelled read did not finish"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.update_window(handle, |_, w, _| w.remove_window())
        .unwrap();
    println!(
        "Prepared result navigation retains the reader, chooses the latest click and cancels on navigation"
    );
}

fn copy_result_check(root: &Path) {
    let directory = root.join("copy-result");
    std::fs::create_dir_all(&directory).unwrap();
    let (mut store, task, run) = ordinary_fixture(&directory, OrdinaryState::Partial);
    store.set_appearance(Appearance::Light);
    let expected = present_run(
        &store,
        store.runs().iter().find(|value| value.id == run).unwrap(),
    )
    .reader_text();
    let path = directory.join("copy.sqlite3");
    Storage::new(path.clone()).save(&store).unwrap();
    let (mut cx, handle) = with_app(store, &path, 1000., 680., |a, _, _| {
        a.set_result_selection(Some(task), Some(run));
        a.show_run_result = true;
    });
    let previous = cx.update(|cx| cx.read_from_clipboard());
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.click("run-actions-menu", cx);
        w.render_frame(cx);
        let item = w
            .within("popup-menu")
            .find_by_label("Copy result")
            .path()
            .last()
            .cloned()
            .unwrap();
        w.within("popup-menu").click(item, cx);
    })
    .unwrap();
    cx.run_until_parked();
    let copied = cx
        .update(|cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
        .map(|text| text.to_string())
        .unwrap_or_default();
    cx.update(|cx| {
        cx.write_to_clipboard(previous.unwrap_or_else(|| ClipboardItem::new_string(String::new())))
    });
    assert_eq!(copied, expected);
    assert!(copied.contains("Ordinary partial report body"));
    assert!(copied.contains("Evidence gaps:"));
    assert!(!copied.contains(research::EVIDENCE_GAP_NOTE));
    println!("Copy result matches reader body and notice");
}

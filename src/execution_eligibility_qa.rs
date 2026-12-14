//! Isolated T05 presentation check: ordinary research progress labels are
//! visible at the supported window sizes and both themes. No model or network
//! is invoked.
use crate::{app::TaskApp, appearance::Appearance, domain::Store, persistence::Storage};
use gpui_kit::{test::TestWindowExt, *};
use std::{path::Path, sync::Arc, time::Duration};

pub fn run() {
    let root = std::env::current_dir().unwrap().join(format!(
        ".local/execution-eligibility-qa/{}",
        std::process::id()
    ));
    ordinary_progress_matrix(&root);
    println!(
        "T05 execution-eligibility QA passed: ordinary progress labels at 1440x920 and 1000x680, light and dark. Evidence: {}",
        root.display()
    );
}

fn ordinary_progress_matrix(root: &Path) {
    for (width, height) in [(1440., 920.), (1000., 680.)] {
        for mode in [Appearance::Light, Appearance::Dark] {
            let name = if mode == Appearance::Light {
                "light"
            } else {
                "dark"
            };
            let directory = root.join(format!("ordinary-{name}-{width}"));
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join("workspace.sqlite3");
            let mut store = Store::empty();
            store.set_appearance(mode);
            store.set_default_model("fixture/model".into());
            store.project_at_mut(0).unwrap().directory = directory.to_string_lossy().into();
            store.research_config_mut().models = [
                "fixture/plan",
                "fixture/collect",
                "fixture/analyze",
                "fixture/report",
            ]
            .map(String::from);
            let goal = store
                .create_research_goal("Ordinary goal".into(), "Check ordinary progress.".into(), 1)
                .unwrap();
            let steps = store
                .apply_research_plan(
                    goal,
                    r#"{"tasks":[{"title":"Collect","instructions":"Collect.","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"Analyze.","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report.","kind":"advise","depends_on":[1]}]}"#,
                )
                .unwrap();
            let mut active = store.prepare_run(steps[0]).unwrap();
            active.status = "Running".into();
            active.logs.push("[fixture] Ordinary running step".into());
            let running_run = active.id;
            store.push_run(active);
            Storage::new(path.clone()).save(&store).unwrap();

            let mut cx = HeadlessAppContext::with_platform(
                platform::current_platform(true).text_system(),
                Arc::new(crate::ui_assets::AppAssets),
                platform::current_headless_renderer,
            );
            cx.update(init);
            let mut app = None;
            let window = cx
                .open_window(size(px(width), px(height)), |w, cx| {
                    let view = cx.new(|cx| TaskApp::new_mock(w, cx));
                    view.update(cx, |a, cx| {
                        a.attach_storage(Storage::new(path.clone()), w, cx);
                        assert!(a.storage_error.is_empty(), "{}", a.storage_error);
                        if let Some(run) = a.store.run_mut(running_run) {
                            run.status = "Running".into();
                            run.ended_at = None;
                        }
                        a.open_run_progress(crate::app::RunDispatch {
                            run_id: running_run,
                        });
                        cx.notify();
                    });
                    app = Some(view.clone());
                    cx.new(|cx| base::Root::new(view, w, cx))
                })
                .unwrap();
            let app = app.unwrap();
            let handle: AnyWindowHandle = window.into();
            let analysis = steps[1];
            cx.update_window(handle, |_, w, cx| {
                w.render_frame(cx);
                let collect_row = w
                    .try_find(format!("progress-task-{}", steps[0]))
                    .unwrap_or_else(|| {
                        panic!("missing ordinary progress row for the running step")
                    });
                assert!(
                    collect_row.label().unwrap_or_default().contains("Running"),
                    "ordinary progress must show the active step, got {:?}",
                    collect_row.label()
                );
                let analysis_row = w
                    .try_find(format!("progress-task-{analysis}"))
                    .unwrap_or_else(|| panic!("missing ordinary progress row for analysis"));
                assert!(
                    analysis_row.label().unwrap_or_default().contains("Waiting"),
                    "ordinary progress must keep dependency waiting, got {:?}",
                    analysis_row.label()
                );
            })
            .unwrap();
            assert_eq!(
                cx.update(|cx| app.read(cx).store.task_status(analysis, None).label())
                    .contains("Waiting"),
                true,
                "ordinary eligibility remains dependency-only"
            );
            screenshot(
                &mut cx,
                handle,
                &directory,
                "ordinary-progress-status-label.png",
            );
        }
    }
}

fn screenshot(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, root: &Path, name: &str) {
    for _ in 0..6 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
        std::thread::sleep(Duration::from_millis(25));
    }
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join(name))
        .unwrap();
}

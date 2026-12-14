//! Sidebar navigation opens completed research results and keeps step
//! neighbors inside the goal.
//!
//! The existing `--qa-sidebar` entry calls this after its startup checks, so the
//! suite exercises real Previous/Next/Back controls without adding a new
//! dispatch flag.
use crate::{
    app::{Scope, TaskApp},
    domain::{Stage, Store},
    persistence::Storage,
};
use gpui_kit::{
    component::{Theme, ThemeMode},
    prelude::*,
    test::TestWindowExt,
    *,
};
use std::{path::Path, sync::Arc, time::Duration};

struct Fixture {
    research_goal: u64,
    research_steps: Vec<u64>,
    research_runs: Vec<u64>,
}

fn store() -> Store {
    let mut store = Store::empty();
    store.project_at_mut(0).unwrap().directory =
        std::env::temp_dir().to_string_lossy().into_owned();
    store.set_default_model("fixture/navigation".into());
    store.research_config_mut().models = [
        "fixture/plan",
        "fixture/collect",
        "fixture/analyze",
        "fixture/advise",
    ]
    .map(String::from);
    store
}

fn fixture() -> (Store, Fixture) {
    let mut store = store();
    let research_goal = store
        .create_research_goal(
            "Completed ordinary research".into(),
            "Verify result-first navigation.".into(),
            1,
        )
        .unwrap();
    let research_steps = store.apply_research_plan(research_goal,
        r#"{"tasks":[{"title":"Collect evidence","instructions":"Collect sources.","kind":"collect","depends_on":[]},{"title":"Analyze evidence","instructions":"Analyze sources.","kind":"analyze","depends_on":[0]},{"title":"Write report","instructions":"Write the report.","kind":"advise","depends_on":[1]}]}"#,
    ).unwrap();
    let mut research_runs = Vec::new();
    for step in &research_steps {
        let mut run = store.prepare_run(*step).unwrap();
        run.status = "Succeeded".into();
        run.output = format!("# Ordinary research report {step}\n\nCompleted navigation fixture.");
        research_runs.push(run.id);
        store.push_run(run);
        store.set_stage(*step, Stage::Done).unwrap();
    }
    store.task_mut(research_goal).unwrap().stage = Stage::Done;
    (
        store,
        Fixture {
            research_goal,
            research_steps,
            research_runs,
        },
    )
}

fn verify_structural_paths(
    cx: &mut HeadlessAppContext,
    app: &Entity<TaskApp>,
    handle: AnyWindowHandle,
) {
    // The workspace-menu Settings action preserves the calling list filter.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.structural_navigation();
            a.navigate(crate::app::Scope::All, w, cx);
            a.set_query("Row".into());
            cx.notify();
        });
    })
    .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.click("workspace-menu", cx);
        w.render_frame(cx);
        w.within("popup-menu").click(3usize, cx);
        w.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, w, cx| {
        let a = app.read(cx);
        assert!(a.settings_page(), "workspace menu opens Settings");
        let (links, current) = a.navigation_path();
        assert!(links.is_empty(), "Settings is not a Research child");
        assert_eq!(current, "Settings");
        assert!(
            w.try_find("navigation-back").is_some(),
            "workspace-menu Settings captures its caller"
        );
    })
    .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click("navigation-back", cx);
        w.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, _, cx| {
        let a = app.read(cx);
        assert_eq!(a.scope(), crate::app::Scope::All);
        assert_eq!(a.query(), "Row", "Settings Back preserves the list filter");
    })
    .unwrap();
}

pub fn run() {
    let root = std::env::temp_dir().join(format!("planning-navigation-qa-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let (store, fixture) = fixture();
    let path = root.join("workspace.sqlite3");
    Storage::new(path.clone()).save(&store).unwrap();

    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| {
        init(cx);
        Theme::change(ThemeMode::Light, None, cx);
    });
    let mut app = None;
    let window = cx
        .open_window(size(px(1440.), px(920.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(path.clone()), w, cx);
                a.store = store.clone();
                a.open_task(fixture.research_steps[0], w, cx);
                cx.notify();
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle: AnyWindowHandle = window.into();

    exercise_completed_research(&mut cx, &app, handle, &fixture, "light");
    verify_structural_paths(&mut cx, &app, handle);
    screenshot(&mut cx, handle, &root, "navigation-light.png");
    cx.update_window(handle, |_, w, cx| {
        Theme::change(ThemeMode::Dark, Some(w), cx);
        w.render_frame(cx);
    })
    .unwrap();
    exercise_completed_research(&mut cx, &app, handle, &fixture, "dark");
    verify_structural_paths(&mut cx, &app, handle);
    screenshot(&mut cx, handle, &root, "navigation-dark.png");
    println!("Sidebar navigation QA passed · {}", root.display());
}

fn exercise_completed_research(
    cx: &mut HeadlessAppContext,
    app: &Entity<TaskApp>,
    handle: AnyWindowHandle,
    fixture: &Fixture,
    theme: &str,
) {
    let goal = fixture.research_goal;
    let steps = &fixture.research_steps;
    let runs = &fixture.research_runs;
    let final_run = *runs.last().unwrap();
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.structural_navigation();
            a.navigate(Scope::Project(1), w, cx);
            a.expanded_sidebar_projects = vec![1];
            a.collapsed_sidebar_goals.retain(|id| *id != goal);
            a.collapsed_sidebar_topics.clear();
            a.sidebar_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        });
        w.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    for (task, run) in
        std::iter::once((goal, final_run)).chain(steps.iter().copied().zip(runs.iter().copied()))
    {
        cx.update_window(handle, |_, w, cx| {
            w.render_frame(cx);
            w.click(format!("sidebar-task-{task}"), cx);
            w.render_frame(cx);
            let a = app.read(cx);
            assert_eq!(
                a.task_result_context(),
                Some(task),
                "{theme}: sidebar opens the completed task's result context"
            );
            assert_eq!(
                a.selected_run(),
                Some(run),
                "{theme}: a goal opens its final report and a step opens its own report"
            );
            assert!(
                w.find("research-result-scroll").visible(),
                "{theme}: completed sidebar targets show the report reader"
            );
        })
        .unwrap();
    }
    for from_result in [false, true] {
        for (origin, control, target, run) in [
            (steps[0], "previous-task", goal, final_run),
            (steps[0], "next-task", steps[1], runs[1]),
            (steps[1], "previous-task", steps[0], runs[0]),
            (steps[1], "next-task", steps[2], runs[2]),
        ] {
            cx.update_window(handle, |_, w, cx| {
                app.update(cx, |a, cx| {
                    a.open_task(origin, w, cx);
                    if from_result {
                        a.view_task_result(origin, cx);
                    }
                });
                w.render_frame(cx);
                if !from_result {
                    assert_eq!(
                        app.read(cx).selected(),
                        Some(origin),
                        "{theme}: regression starts on explicit task detail"
                    );
                }
                w.click(control, cx);
                w.render_frame(cx);
                let a = app.read(cx);
                assert_eq!(
                    a.task_result_context(),
                    Some(target),
                    "{theme}: {control} prefers completed results from detail and reader"
                );
                assert_eq!(
                    a.selected_run(),
                    Some(run),
                    "{theme}: {control} opens the target's report, not the prior report"
                );
                assert!(w.find("research-result-scroll").visible());
            })
            .unwrap();
        }
    }
}

fn screenshot(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, directory: &Path, name: &str) {
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(30));
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.capture_screenshot(handle)
        .unwrap()
        .save(directory.join(name))
        .unwrap();
}

//! Isolated Topic navigation, editing and persistence acceptance.
use crate::execution_status::ExecutionStatusUi;
use crate::{
    app::{Scope, TaskApp},
    domain::Store,
    persistence::Storage,
};
use gpui_kit::{
    component::{Theme, ThemeMode},
    test::TestWindowExt,
    *,
};
use std::sync::Arc;

pub fn run() {
    let root = std::env::temp_dir().join(format!("planning-topic-qa-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let mut store = Store::empty();
    store.project_at_mut(0).unwrap().name = "Investment research".into();
    let goal = store
        .create_research_goal(
            "NVIDIA quarterly results and fundamentals".into(),
            "Analyze growth and risks".into(),
            1,
        )
        .unwrap();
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
        .open_window(size(px(1000.), px(720.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(path.clone()), w, cx);
                a.navigate(Scope::Project(1), w, cx);
                crate::appearance::apply(crate::appearance::Appearance::Light, Some(w), cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle = window.into();
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.click("new-project", cx);
        w.render_frame(cx);
        w.click("project-name", cx);
        w.input("earnings", cx);
        w.click("create-project", cx);
        let project = app.read(cx).store.projects().last().unwrap().id;
        assert_eq!(app.read(cx).scope(), Scope::Project(project));
        assert!(
            app.read(cx).planning_project.is_none(),
            "Creating a project must not launch research intake"
        );
        assert!(
            !app.read(cx)
                .store
                .tasks()
                .iter()
                .any(|t| t.project_id == project)
        );
        assert!(app.read(cx).store.research_requests().is_empty());
        app.update(cx, |a, cx| a.navigate(Scope::Project(1), w, cx));
    })
    .unwrap();
    let topic = cx
        .update_window(handle, |_, w, cx| {
            // Seed the grouping fixture; new topics are created through research intake.
            let id = app.update(cx, |a, _| {
                a.store.create_topic(1, "NVIDIA").unwrap()
            });
            app.update(cx, |a, cx| {
                a.open_task(goal, w, cx);
                cx.notify();
            });
            w.render_frame(cx);
            w.click("goal-topic", cx);
            w.within("popup-menu").click(1usize, cx);
            assert_eq!(app.read(cx).store.task(goal).unwrap().topic_id, Some(id));
            app.update(cx, |a, cx| {
                a.store.apply_research_plan(goal, r#"{"tasks":[{"title":"Collect results","instructions":"Collect primary filings","kind":"collect","depends_on":[]},{"title":"Analyze fundamentals","instructions":"Analyze results","kind":"analyze","depends_on":[0]},{"title":"Research report","instructions":"Summarize findings","kind":"advise","depends_on":[1]}]}"#).unwrap();
                let child = a.store.create_task("Follow-up verification", 1, crate::domain::Stage::InProgress, Some(goal)).unwrap();
                assert_eq!(a.store.task_topic(child).unwrap().id, id);
                a.change_stage(child, crate::domain::Stage::Done, cx);
                assert_eq!(a.store.task(child).unwrap().stage, crate::domain::Stage::Done, "Ordinary subtasks retain manual completion");
                for title in [
                    "Memory cycle: DRAM, NAND and HBM supply, inventory and pricing",
                    "Leading-edge foundry and advanced packaging: capacity, capex and pricing",
                    "Semiconductor equipment, components and materials: capex, export controls and localization",
                    "Mature nodes, analog, power and automotive/industrial chips: demand and China capacity",
                    "Semiconductor valuation and cycle map across A-shares, Hong Kong and US markets",
                ] {
                    let extra = a.store.create_research_goal(title.into(), "Research industry trends".into(), 1).unwrap();
                    a.store.set_goal_topic(extra, Some(id)).unwrap();
                }
                a.navigate(Scope::Topic(id), w, cx);
            });
            w.render_frame(cx);
            w.click(format!("topic-toggle-{id}"), cx);
            assert!(app.read(cx).collapsed_sidebar_topics.contains(&id));
            w.render_frame(cx);
            w.click(format!("topic-toggle-{id}"), cx);
            assert!(!app.read(cx).collapsed_sidebar_topics.contains(&id));
            id
        })
        .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("topic-light.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click(format!("topic-goal-{goal}"), cx);
        assert_eq!(app.read(cx).selected(), Some(goal));
        let (crumbs, _) = app.read(cx).navigation_path();
        assert!(crumbs.iter().any(|(_, name, _)| name == "#NVIDIA"));
        w.render_frame(cx);
    })
    .unwrap();
    // Isolated display fixtures, no scheduler or external processes are started.
    let mut fixture = cx.update(|cx| app.read(cx).store.clone());
    fixture.set_default_model("fixture/model".into());
    fixture.project_at_mut(0).unwrap().directory = root.to_string_lossy().into_owned();
    fixture
        .set_stage(goal, crate::domain::Stage::InProgress)
        .unwrap();
    let children = fixture.research_children(goal);
    let mut running = fixture.prepare_run(children[0]).unwrap();
    running.id = 1;
    running.status = "Running".into();
    let mut failed = running.clone();
    failed.id = 2;
    failed.task_id = children[1];
    failed.status = "Failed".into();
    fixture.extend_runs([running, failed]);
    fixture.task_mut(children[0]).unwrap().title =
        "Collect official filings and earnings calls: verify revenue, margin, cash flow and guidance with full sources".into();
    fixture
        .create_task(
            "Waiting for manual material",
            1,
            crate::domain::Stage::InProgress,
            Some(goal),
        )
        .unwrap();
    let completed = children[0];
    let approval = fixture.goal_plan_signature(goal);
    fixture.task_mut(goal).unwrap().approved_plan = approval;
    fixture.task_mut(goal).unwrap().stage = crate::domain::Stage::InProgress;
    let mut result = fixture.prepare_run(completed).unwrap();
    result.id = 3;
    result.status = "Succeeded".into();
    result.output = "# Completed research summary".into();
    fixture.push_run(result);
    fixture.task_mut(completed).unwrap().stage = crate::domain::Stage::Done;
    assert_eq!(
        fixture.task_status(completed, None).execution,
        crate::execution_status::ExecutionStatus::Done
    );
    steps_screenshot(
        &fixture,
        goal,
        1720.,
        false,
        &root.join("steps-all-colors-light.png"),
    );
    steps_screenshot(
        &fixture,
        goal,
        1720.,
        true,
        &root.join("steps-all-colors-dark.png"),
    );
    steps_screenshot(
        &fixture,
        goal,
        900.,
        false,
        &root.join("steps-list-narrow.png"),
    );
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("topic-property.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.store
                .set_default_model("tencent-token-plan/deepseek/deepseek-flash".into());
            a.detail_scroll.set_offset(point(px(0.), px(-560.)));
            cx.notify();
        });
        w.render_frame(cx);
    })
    .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("task-execution-settings.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click("navigation-back", cx);
        // Open steps was invoked from All above; Back restores that
        // initiating caller, not the structural Topic parent.
        assert_eq!(app.read(cx).scope(), Scope::All);
        w.render_frame(cx);
        app.update(cx, |a, cx| {
            a.navigate(Scope::Topic(topic), w, cx);
        });
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), Scope::Topic(topic));
        w.click("topic-actions-menu", cx);
        w.render_frame(cx);
        w.within("popup-menu").click(1usize, cx); // Rename topic
        w.render_frame(cx);
        app.read(cx)
            .topic_editor
            .as_ref()
            .unwrap()
            .2
            .clone()
            .update(cx, |s, cx| s.set_value("NVIDIA long-term research", w, cx));
        w.click("save-topic", cx);
        assert_eq!(
            app.read(cx)
                .store
                .topics()
                .iter()
                .find(|t| t.id == topic)
                .unwrap()
                .name,
            "NVIDIA long-term research"
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.click("topic-actions-menu", cx);
        w.render_frame(cx);
        assert_eq!(
            w.within("popup-menu").find(3usize).label(),
            Some("Archive topic")
        );
        w.within("popup-menu").click(3usize, cx); // Archive topic
        assert!(
            app.read(cx)
                .store
                .topics()
                .iter()
                .find(|t| t.id == topic)
                .unwrap()
                .archived
        );
        assert!(!app.read(cx).store.task(goal).unwrap().archived);
        app.update(cx, |a, cx| {
            a.set_scope_identity(Scope::All);
            assert!(!a.visible_tasks().iter().any(|t| t.id == goal));
            a.set_scope_identity(Scope::Archive);
            assert!(a.visible_tasks().iter().any(|t| t.id == goal));
            cx.notify();
        });
        w.render_frame(cx);
        w.click(SharedString::from(format!("topic-link-{topic}")), cx);
        assert_eq!(app.read(cx).scope(), Scope::Topic(topic));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.click("topic-actions-menu", cx);
        w.render_frame(cx);
        assert_eq!(
            w.within("popup-menu").find(3usize).label(),
            Some("Restore topic")
        );
        w.within("popup-menu").click(3usize, cx); // Restore topic
        assert!(
            !app.read(cx)
                .store
                .topics()
                .iter()
                .find(|t| t.id == topic)
                .unwrap()
                .archived
        );
        w.render_frame(cx);
        app.update(cx, |a, _cx| {
            let source = a
                .store
                .topics()
                .iter()
                .find(|value| value.id == topic)
                .unwrap()
                .clone();
            let mut copy = source.clone();
            let copy_id = a.store.topics().iter().map(|value| value.id).max().unwrap() + 1;
            copy.id = copy_id;
            copy.replanned_from = Some(topic);
            a.store.push_topic(copy);
            a.store
                .create_research_request(
                    source.project_id,
                    Some(copy_id),
                    String::from("Next-quarter earnings, check results"),
                )
                .unwrap();
        });
        app.update(cx, |a, cx| {
            a.persist_if_changed(true);
            assert!(a.storage_error.is_empty());
            a.navigate(Scope::Topic(topic), w, cx);
        });
        w.render_frame(cx);
        w.press("cmd-k", cx);
        // Opening Search is an overlay: it must not rewrite the caller's page.
        assert_eq!(app.read(cx).scope(), Scope::Topic(topic));
        assert!(app.read(cx).global_search_ui.open);
        app.update(cx, |a, cx| a.navigate(Scope::Topic(topic), w, cx));
        Theme::change(ThemeMode::Dark, Some(w), cx);
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("topic-dark.png"))
        .unwrap();
    let saved = Storage::new(path).load().unwrap().unwrap();
    assert_eq!(
        saved.topics().iter().find(|t| t.id == topic).unwrap().name,
        "NVIDIA long-term research"
    );
    assert_eq!(saved.task(goal).unwrap().topic_id, Some(topic));
    topic_directory(&mut cx, &root);
    topic_intake_badges(&mut cx, &root);
    println!("Topic QA passed; screenshots: {}", root.display());
}

fn steps_screenshot(store: &Store, goal: u64, width: f32, dark: bool, path: &std::path::Path) {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| {
        init(cx);
    });
    let mut app = None;
    let window = cx
        .open_window(size(px(width), px(800.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.store = store.clone();
                a.open_task(goal, w, cx);
                crate::appearance::apply(
                    if dark {
                        crate::appearance::Appearance::Dark
                    } else {
                        crate::appearance::Appearance::Light
                    },
                    Some(w),
                    cx,
                );
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let handle = window.into();
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    let app = app.unwrap();
    app.update(&mut cx, |a, cx| {
        a.store = store.clone();
        cx.notify();
    });
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle).unwrap().save(path).unwrap();
}

/// Startup expansion and last-project persistence, independent of execution workflows.
pub fn sidebar() {
    let root = std::env::temp_dir().join(format!("planning-sidebar-qa-{}", std::process::id()));
    let mut store = Store::mock();
    let topic = store.create_topic(1, "Startup topic").unwrap();
    let goal = store
        .create_research_goal_in_topic(
            "Startup goal".into(),
            "Check navigation".into(),
            1,
            Some(topic),
        )
        .unwrap();
    let path = root.join("workspace.sqlite3");
    Storage::new(path.clone()).save(&store).unwrap();
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| init(cx));
    let mut app = None;
    let window = cx
        .open_window(size(px(1000.), px(720.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(path.clone()), w, cx);
                assert!(a.expanded_sidebar_projects.is_empty());
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle = window.into();
    // Navigation survives a storage reload, while expansion is reset to one project.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            let other = a.store.projects().last().unwrap().id;
            a.navigate(Scope::Project(other), w, cx);
            assert_eq!(a.store.last_active_project(), Some(other));
            a.navigate(Scope::Topic(topic), w, cx);
            assert_eq!(a.store.last_active_project(), Some(1));
            a.navigate(Scope::All, w, cx);
            assert_eq!(a.store.last_active_project(), Some(1));
            a.persist_if_changed(true);
            let loaded = Storage::new(path.clone()).load().unwrap().unwrap();
            assert_eq!(loaded.last_active_project(), Some(1));
            a.expanded_sidebar_projects = a.store.projects().iter().map(|p| p.id).collect();
            a.collapsed_sidebar_topics.clear();
            a.collapsed_sidebar_goals.clear();
            // Open a persisted copy to exercise startup without sharing the live lock.
            let reopened = Storage::new(root.join("reopened/workspace.sqlite3"));
            reopened.save(&loaded).unwrap();
            a.attach_storage(reopened, w, cx);
            assert_eq!(a.expanded_sidebar_projects, vec![1]);
            assert!(
                a.store
                    .topics()
                    .iter()
                    .all(|t| a.collapsed_sidebar_topics.contains(&t.id))
            );
            assert!(a.collapsed_sidebar_goals.contains(&goal));
            a.open_task(goal, w, cx);
            assert!(!a.collapsed_sidebar_topics.contains(&topic));
            a.store.set_last_active_project(Some(u64::MAX));
            a.restore_sidebar();
            assert!(a.expanded_sidebar_projects.is_empty());
            a.store.set_last_active_project(None);
            a.restore_sidebar();
            assert!(a.expanded_sidebar_projects.is_empty());
            a.open_task(goal, w, cx);
            assert_eq!(a.store.last_active_project(), Some(1));
        });
    })
    .unwrap();
    println!("Sidebar startup QA passed");
    drop(cx);
    sidebar_topic_dot_alignment(&root);
    // T07: exercise real period-scoped neighbor controls while this existing
    // sidebar entry is already selected; no separate dispatch flag is added.
    crate::navigation_qa::run();
}

fn sidebar_topic_dot_alignment(root: &std::path::Path) {
    std::fs::create_dir_all(root).unwrap();
    let mut store = Store::empty();
    store.project_at_mut(0).unwrap().directory =
        std::env::temp_dir().to_string_lossy().into_owned();
    store.set_default_model("test/model".into());
    let project = store.projects().first().unwrap().id;

    let done_topic = store.create_topic(project, "Completed topic").unwrap();
    let done_goal = store
        .create_research_goal_in_topic(
            "Done goal".into(),
            "Done".into(),
            project,
            Some(done_topic),
        )
        .unwrap();
    let done_steps = store
        .apply_research_plan(
            done_goal,
            r#"{"tasks":[{"title":"Collect","instructions":"C","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"A","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"R","kind":"advise","depends_on":[1]}]}"#,
        )
        .unwrap();
    for (idx, step) in done_steps.iter().enumerate() {
        let mut run = store.prepare_run(*step).unwrap();
        run.status = "Succeeded".into();
        run.output = if idx == 2 {
            "Final report ready".into()
        } else {
            "Done".into()
        };
        store.push_run(run);
        store.task_mut(*step).unwrap().stage = crate::domain::Stage::Done;
    }
    store.task_mut(done_goal).unwrap().stage = crate::domain::Stage::Done;
    assert!(store.topic_has_final_report(done_topic));

    let pending_topic = store.create_topic(project, "No report topic").unwrap();
    let _pending_goal = store
        .create_research_goal_in_topic(
            "Pending goal".into(),
            "Pending".into(),
            project,
            Some(pending_topic),
        )
        .unwrap();

    let running_topic = store.create_topic(project, "Running topic").unwrap();
    let running_goal = store
        .create_research_goal_in_topic(
            "Running goal".into(),
            "Running".into(),
            project,
            Some(running_topic),
        )
        .unwrap();
    let running_steps = store
        .apply_research_plan(
            running_goal,
            r#"{"tasks":[{"title":"Collect evidence","instructions":"C","kind":"collect","depends_on":[]},{"title":"Analyze","instructions":"A","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"R","kind":"advise","depends_on":[1]}]}"#,
        )
        .unwrap();
    let mut running_run = store.prepare_run(running_steps[0]).unwrap();
    running_run.status = "Running".into();
    store.push_run(running_run);

    let path = root.join("dots-workspace.sqlite3");
    Storage::new(path.clone()).save(&store).unwrap();
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| init(cx));
    let mut app = None;
    let window = cx
        .open_window(size(px(1000.), px(720.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(path.clone()), w, cx);
                a.expanded_sidebar_projects = vec![project];
                a.collapsed_sidebar_topics = vec![done_topic, pending_topic];
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let _app = app.unwrap();
    let handle = window.into();
    for (mode, label) in [
        (component::ThemeMode::Light, "light"),
        (component::ThemeMode::Dark, "dark"),
    ] {
        cx.update(|cx| component::Theme::change(mode, None, cx));
        cx.update_window(handle, |_, w, cx| {
            w.render_frame(cx);
            let done_title = w.find(format!("topic-name-{done_topic}")).bounds();
            let pending_title = w.find(format!("topic-name-{pending_topic}")).bounds();
            let running_title = w.find(format!("topic-name-{running_topic}")).bounds();
            assert_eq!(done_title.left(), pending_title.left());
            assert_eq!(pending_title.left(), running_title.left());

            let pending_dot = w.find(format!("topic-no-report-{pending_topic}")).bounds();
            let running_row = w.find(format!("topic-{running_topic}")).bounds();
            let running_slot = w
                .find(format!("topic-indicator-slot-{running_topic}"))
                .bounds();
            let pending_center = pending_dot.left() + pending_dot.size.width / 2.;
            let running_center = running_slot.left() + running_slot.size.width / 2.;
            assert!(
                (pending_center - running_center).abs() < px(1.),
                "pending center {pending_center:?} != running center {running_center:?}"
            );
            assert!(
                running_slot.left() >= running_row.left(),
                "running slot must not clip on the left: {running_slot:?} vs {running_row:?}"
            );
            assert!(
                running_slot.right() <= running_title.left(),
                "running slot must not overlap topic title: {running_slot:?} vs {running_title:?}"
            );
            assert!(
                running_slot.top() >= running_row.top()
                    && running_slot.bottom() <= running_row.bottom(),
                "running slot must fit vertically inside the topic row"
            );

            let active_step_title = w
                .find(format!("sidebar-task-title-{}", running_steps[0]))
                .bounds();
            let idle_step_title = w
                .find(format!("sidebar-task-title-{}", running_steps[1]))
                .bounds();
            assert_eq!(active_step_title.left(), idle_step_title.left());
            let step_row = w.find(format!("sidebar-task-{}", running_steps[0])).bounds();
            let step_slot = w
                .find(format!("task-indicator-slot-{}", running_steps[0]))
                .bounds();
            assert!(
                step_slot.left() >= step_row.left() && step_slot.right() <= active_step_title.left(),
                "step dot slot must stay inside row and left of title"
            );
            assert!(
                step_slot.top() >= step_row.top() && step_slot.bottom() <= step_row.bottom(),
                "step dot slot must fit vertically inside the task row"
            );
        })
        .unwrap();
        let shot = root.join(format!("sidebar-topic-dots-{label}.png"));
        cx.capture_screenshot(handle).unwrap().save(&shot).unwrap();
        println!("Saved {}", shot.display());
    }
    println!("Sidebar topic dot alignment QA passed");
}

/// Isolated migration checks do not depend on unrelated workflow fixtures.
pub fn run_migration() {
    let root = std::env::temp_dir().join(format!("planning-migration-qa-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let mut store = Store::empty();
    let goal = store
        .create_task(
            "Semiconductor research",
            1,
            crate::domain::Stage::InProgress,
            None,
        )
        .unwrap();
    store
        .create_task(
            "Review earnings sources",
            1,
            crate::domain::Stage::InProgress,
            Some(goal),
        )
        .unwrap();
    let topic = store.task_topic(goal).unwrap().id;
    // The rename flow now commits through the durable scoped command path, so
    // the fixture must provide a real workspace instead of an in-memory store.
    let workspace = root.join("workspace.sqlite3");
    Storage::new(workspace.clone()).save(&store).unwrap();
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
        .open_window(size(px(1440.), px(900.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(workspace.clone()), w, cx);
                a.navigate(Scope::Topic(topic), w, cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle = window.into();
    // Rename uses the same application modal surface and never mutates on cancel/error.
    cx.update_window(handle, |_, w, cx| {
        let before = app.read(cx).store.clone();
        app.update(cx, |a, cx| {
            a.navigate(Scope::Project(1), w, cx);
        });
        w.render_frame(cx);
        w.click("project-actions", cx);
        w.render_frame(cx);
        w.within("popup-menu").click(0usize, cx);
        assert!(app.read(cx).project_rename.is_some());
        assert!(!w.has_active_prompt());
        w.render_frame(cx);
        w.click("cancel-project-rename", cx);
        assert_eq!(app.read(cx).store, before);
        app.update(cx, |a, cx| {
            a.open_project_rename(1, w, cx);
            let input = a.project_rename.as_ref().unwrap().1.clone();
            input.update(cx, |s, cx| s.set_value("  ", w, cx));
        });
        w.render_frame(cx);
        w.click("save-project-rename", cx);
        assert!(app.read(cx).project_rename.is_some());
        assert_eq!(app.read(cx).store, before);
        app.update(cx, |a, cx| {
            let input = a.project_rename.as_ref().unwrap().1.clone();
            input.update(cx, |s, cx| s.set_value("Renamed research project", w, cx));
        });
        w.render_frame(cx);
    })
    .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("project-rename.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click("save-project-rename", cx);
        assert!(app.read(cx).project_rename.is_none());
        assert_eq!(
            app.read(cx).store.projects()[0].name,
            "Renamed research project"
        );
        app.update(cx, |a, cx| a.navigate(Scope::Topic(topic), w, cx));
    })
    .unwrap();
    // Exercise the in-app migration modal with enough projects to require search.
    let before_move = cx
        .update_window(handle, |_, w, cx| {
            let before = app.read(cx).store.clone();
            app.update(cx, |a, cx| {
                for id in 100..200 {
                    a.store.push_project(crate::domain::Project {
                        id,
                        name: format!("Destination {id}"),
                        key: format!("P{id}"),
                        directory: String::new(),
                        research_brief: String::new(),
                        kind: crate::domain::ProjectKind::User,
                    });
                }
                a.request_topic_move(topic, w, cx);
            });
            w.render_frame(cx);
            assert!(app.read(cx).topic_move.is_some());
            assert!(!w.has_active_prompt());
            before
        })
        .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("topic-move-dialog.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click("topic-move-project", cx);
        w.render_frame(cx);
    })
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("topic-move-project-list.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        // Close the popup before clicking the footer, which it overlays.
        w.press("escape", cx);
        w.render_frame(cx);
        if app.read(cx).topic_move.is_some() {
            w.click("cancel-topic-move", cx);
        }
        assert!(app.read(cx).topic_move.is_none());
        assert_eq!(app.read(cx).store.topics(), before_move.topics());
        app.update(cx, |a, cx| {
            a.request_topic_move(topic, w, cx);
            let select = a.topic_move.as_ref().unwrap().projects.clone();
            select.update(cx, |s, cx| s.set_selected_value(&199, w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("confirm-topic-move", cx);
        assert!(app.read(cx).topic_move.is_none());
        assert_eq!(app.read(cx).store.task(goal).unwrap().project_id, 199);
        app.update(cx, |a, cx| {
            a.store = before_move.clone();
            a.todo_batch = Some(crate::batch::TodoBatch {
                project_id: 1,
                items: vec![goal],
                completed: 0,
                runs_completed: 0,
                state: crate::batch::BatchState::Paused("Paused for QA".into()),
                run_ids: Default::default(),
                done_items: vec![],
                failed_items: vec![],
                failed_tasks: vec![],
            });
            a.request_topic_move(topic, w, cx);
        });
        w.render_frame(cx);
        assert!(!w.has_active_prompt());
    })
    .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("topic-move-blocked.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click("cancel-topic-move", cx);
        app.update(cx, |a, cx| {
            a.store = before_move;
            a.navigate(Scope::Topic(topic), w, cx);
        });
    })
    .unwrap();
    let (moved_topic, moved_goal) = cx
        .update_window(handle, |_, w, cx| {
            let ids = app.update(cx, |a, cx| {
                a.todo_batch = None;
                let mut project = a.store.projects()[0].clone();
                project.id = 2;
                project.name = "Source project".into();
                a.store.push_project(project);
                let moved_topic = a
                    .store
                    .create_topic(
                        2,
                        "Moved market research topic with a long descriptive title",
                    )
                    .unwrap();
                let moved_goal = a
                    .store
                    .create_task_in_topic(
                        "Moved goal one",
                        2,
                        crate::domain::Stage::InProgress,
                        None,
                        Some(moved_topic),
                    )
                    .unwrap();
                a.store
                    .create_task_in_topic(
                        "Moved goal two",
                        2,
                        crate::domain::Stage::InProgress,
                        None,
                        Some(moved_topic),
                    )
                    .unwrap();
                // A newer goal in the older topic must not split the moved topic's group.
                a.store
                    .create_task_in_topic(
                        "New goal in original topic",
                        1,
                        crate::domain::Stage::InProgress,
                        None,
                        Some(topic),
                    )
                    .unwrap();
                a.store.move_topic_project(moved_topic, 1).unwrap();
                a.navigate(Scope::Project(1), w, cx);
                (moved_topic, moved_goal)
            });
            w.render_frame(cx);
            let moved_header = w.find(format!("collection-topic-{}", ids.0));
            let original_header = w.find(format!("collection-topic-{topic}"));
            assert!(moved_header.label().unwrap().contains("2 goals"));
            assert!(original_header.label().unwrap().contains("2 goals"));
            assert!(
                moved_header.bounds().top() < w.find(format!("task-row-{}", ids.1)).bounds().top()
            );
            assert!(
                w.find(format!("task-row-{}", ids.1)).bounds().top()
                    < original_header.bounds().top()
            );
            assert!(
                original_header.bounds().top() < w.find(format!("task-row-{goal}")).bounds().top()
            );
            assert!(w.try_find(format!("topic-link-{topic}")).is_none());
            ids
        })
        .unwrap();
    cx.capture_screenshot(handle)
        .unwrap()
        .save(root.join("project-topic-groups.png"))
        .unwrap();
    cx.update_window(handle, |_, w, cx| {
        w.click(format!("collection-topic-{moved_topic}"), cx);
        assert_eq!(app.read(cx).scope(), Scope::Topic(moved_topic));
        app.update(cx, |a, cx| {
            a.navigate(Scope::Project(1), w, cx);
            a.set_query("Moved goal one".into());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(
            w.find(format!("collection-topic-{moved_topic}"))
                .label()
                .unwrap()
                .contains("1 goals")
        );
        assert!(w.find(format!("task-row-{moved_goal}")).visible());
        assert!(w.try_find(format!("collection-topic-{topic}")).is_none());
    })
    .unwrap();
    println!("Migration modal QA passed: {}", root.display());
}

/// The Topic shortcut must match the report task’s View final report action.
pub fn goal_actions() {
    let mut store = Store::empty();
    store.project_at_mut(0).unwrap().directory =
        std::env::temp_dir().to_string_lossy().into_owned();
    store.set_default_model("test/model".into());
    let goal = store
        .create_research_goal("Completed research".into(), "Scope".into(), 1)
        .unwrap();
    let steps = store.apply_research_plan(goal, r#"{"tasks":[{"title":"Evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analysis","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#).unwrap();
    for id in &steps {
        let mut run = store.prepare_run(*id).unwrap();
        run.status = "Succeeded".into();
        run.output = "# Completed result".into();
        store.push_run(run);
        store.task_mut(*id).unwrap().stage = crate::domain::Stage::Done;
    }
    store.sync_goal_progress(goal);
    let topic = store.task(goal).unwrap().topic_id.unwrap();
    let report = *steps.last().unwrap();
    let unfinished = store
        .create_research_goal_in_topic("Unfinished goal".into(), "Scope".into(), 1, Some(topic))
        .unwrap();
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(crate::ui_assets::AppAssets),
        platform::current_headless_renderer,
    );
    cx.update(init);
    let mut app = None;
    let window = cx
        .open_window(size(px(1000.), px(720.)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.store = store.clone();
                a.navigate(Scope::Topic(topic), w, cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle = window.into();
    cx.update_window(handle, |_, w, cx| {
        w.render_frame(cx);
        w.click(format!("topic-goal-{unfinished}"), cx);
        assert_eq!(app.read(cx).selected(), Some(unfinished));
        assert_eq!(app.read(cx).task_result_context(), None);
        app.update(cx, |a, cx| a.navigate(Scope::Topic(topic), w, cx));
        w.render_frame(cx);
        w.click(format!("topic-goal-{goal}"), cx);
        assert_eq!(app.read(cx).task_result_context(), Some(goal));
        assert!(app.read(cx).show_run_result);
        w.render_frame(cx);
        assert!(w.find("previous-task").visible());
        assert!(w.find("next-task").visible());
        w.click("next-task", cx);
        assert_eq!(app.read(cx).task_result_context(), Some(steps[0]));
        w.render_frame(cx);
        w.click("next-task", cx);
        assert_eq!(app.read(cx).task_result_context(), Some(steps[1]));
        w.render_frame(cx);
        w.click("previous-task", cx);
        assert_eq!(app.read(cx).task_result_context(), Some(steps[0]));
        app.update(cx, |a, cx| a.open_sidebar_task(report, w, cx));
        w.render_frame(cx);
        w.click("next-task", cx);
        assert_eq!(app.read(cx).selected(), Some(unfinished));
        assert_eq!(app.read(cx).task_result_context(), None);
        app.update(cx, |a, cx| a.open_task(report, w, cx));
        w.render_frame(cx);
        w.click("task-view-result", cx);
        let expected = {
            let a = app.read(cx);
            (
                a.scope(),
                a.selected(),
                a.selected_run(),
                a.task_result_context(),
                a.show_run_result,
            )
        };
        app.update(cx, |a, cx| a.navigate(Scope::Topic(topic), w, cx));
        w.render_frame(cx);
        w.click(format!("topic-report-{goal}"), cx);
        let a = app.read(cx);
        assert_eq!(
            (
                a.scope(),
                a.selected(),
                a.selected_run(),
                a.task_result_context(),
                a.show_run_result
            ),
            expected
        );
        assert!(a.show_run_result);
        assert_eq!(a.task_result_context(), Some(report));
        w.render_frame(cx);
        w.click(format!("sidebar-task-{goal}"), cx);
        assert_eq!(app.read(cx).selected(), None);
        assert_eq!(app.read(cx).task_result_context(), Some(goal));
        assert_eq!(app.read(cx).selected_run(), expected.2);
        w.render_frame(cx);
        w.click("run-actions-menu", cx);
        w.render_frame(cx);
        let item = w
            .within("popup-menu")
            .find_by_label("View original goal")
            .path()
            .last()
            .cloned()
            .unwrap();
        w.within("popup-menu").click(item, cx);
        assert_eq!(app.read(cx).selected(), Some(goal));
        assert_eq!(app.read(cx).task_result_context(), None);
        w.render_frame(cx);
        w.click(format!("sidebar-task-{report}"), cx);
        assert_eq!(app.read(cx).task_result_context(), Some(report));
        w.render_frame(cx);
        w.click("run-actions-menu", cx);
        w.render_frame(cx);
        let item = w
            .within("popup-menu")
            .find_by_label("View original task")
            .path()
            .last()
            .cloned()
            .unwrap();
        w.within("popup-menu").click(item, cx);
        assert_eq!(app.read(cx).selected(), Some(report));
        // An old successful report is insufficient when the latest attempt failed.
        app.update(cx, |a, cx| {
            {
                let index = a.store.runs().len() - 1;
                a.store.run_at_mut(index).unwrap().status = "Failed".into();
            }
            cx.notify();
        });
        w.render_frame(cx);
        w.click(format!("sidebar-task-{report}"), cx);
        assert_eq!(app.read(cx).selected(), Some(report));
        assert_eq!(app.read(cx).task_result_context(), None);
        w.render_frame(cx);
        w.click(format!("sidebar-task-{goal}"), cx);
        assert_eq!(app.read(cx).selected(), Some(goal));
        assert_eq!(app.read(cx).task_result_context(), None);
        app.update(cx, |a, cx| {
            a.navigate(Scope::Topic(topic), w, cx);
            a.store.clear_runs();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(format!("topic-report-{goal}")).is_none());
    })
    .unwrap();
    // A long tree must reveal arrow destinations without moving already visible rows.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.store = store.clone();
            for index in 0..35 {
                a.store
                    .create_research_goal_in_topic(
                        format!("Extra goal {index}"),
                        "Scope".into(),
                        1,
                        Some(topic),
                    )
                    .unwrap();
            }
            a.open_sidebar_task(goal, w, cx);
        });
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.update_window(handle, |_, w, cx| {
        let bounds = w.find(format!("sidebar-task-{goal}")).bounds();
        let viewport = app.read(cx).sidebar_scroll.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "row={bounds:?} viewport={viewport:?} offset={:?} pending={:?}",
            app.read(cx).sidebar_scroll.offset(),
            app.read(cx).sidebar_reveal
        );
        // Simulate manually scrolling away, then navigating from the result panel.
        app.update(cx, |a, cx| {
            a.sidebar_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("next-task", cx);
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    cx.update_window(handle, |_, w, cx| {
        assert_eq!(app.read(cx).task_result_context(), Some(steps[0]));
        let bounds = w.find(format!("sidebar-task-{}", steps[0])).bounds();
        let viewport = app.read(cx).sidebar_scroll.bounds();
        assert!(
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
            "row={bounds:?} viewport={viewport:?} offset={:?} pending={:?}",
            app.read(cx).sidebar_scroll.offset(),
            app.read(cx).sidebar_reveal
        );
        w.click("previous-task", cx);
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    let offset = cx.update(|cx| app.read(cx).sidebar_scroll.offset());
    cx.update_window(handle, |_, w, cx| {
        assert_eq!(app.read(cx).task_result_context(), Some(goal));
        app.update(cx, |a, cx| a.open_sidebar_task(goal, w, cx));
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| w.render_frame(cx))
            .unwrap();
    }
    assert_eq!(cx.update(|cx| app.read(cx).sidebar_scroll.offset()), offset);
    let neighbor = cx.update(|cx| app.read(cx).store.detail_task_neighbors(report).1);
    for from_result in [true, false] {
        cx.update_window(handle, |_, w, cx| {
            app.update(cx, |a, cx| {
                a.collapsed_sidebar_goals.push(goal);
                if from_result {
                    a.open_sidebar_task(report, w, cx);
                } else {
                    a.open_task(report, w, cx);
                }
                a.sidebar_scroll
                    .set_offset(point(px(0.), -a.sidebar_scroll.max_offset().y));
            });
            w.render_frame(cx);
            w.click("next-task", cx);
        })
        .unwrap();
        for _ in 0..4 {
            cx.run_until_parked();
            cx.update_window(handle, |_, w, cx| w.render_frame(cx))
                .unwrap();
        }
        cx.update_window(handle, |_, w, cx| {
            assert_eq!(app.read(cx).selected(), Some(neighbor));
            let bounds = w.find(format!("sidebar-task-{neighbor}")).bounds();
            let viewport = app.read(cx).sidebar_scroll.bounds();
            assert!(bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom());
        })
        .unwrap();
    }
    println!("Topic report navigation passed");
}

/// Long topic names must remain readable in the project list's topic directory.
pub fn topic_directory(cx: &mut HeadlessAppContext, root: &std::path::Path) {
    for (width, dark) in [(1000., false), (1440., true)] {
        let mut entity = None;
        let mut topics = Vec::new();
        let handle: AnyWindowHandle = cx.open_window(size(px(width), px(900.)), |w, cx| {
            let app = cx.new(|cx| TaskApp::new_mock(w, cx));
            app.update(cx, |a, cx| {
                a.store = Store::empty();
                a.store.set_default_model("qa/model".into());
                a.store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into();
                for title in [
                    "Anthropic IPO and the AI capex cycle: fundamentals, debate and scenarios",
                    "Bond, FX and equity primary/secondary market instruments, mechanics and global share",
                    "HSBC and Tencent Hong Kong holdings: hold or exit in current markets",
                    "Why Alphabet and Intel Q3 results missed and what banks concluded",
                    "Causes and outlook of sharp US semiconductor volatility",
                ] {
                    let goal = a.store.create_research_goal(title.into(), "Research industry trends".into(), 1).unwrap();
                    topics.push(a.store.task_topic(goal).unwrap().id);
                }
                a.store.topic_mut(topics[4]).unwrap().replanned_from = Some(topics[0]);
                a.navigate(Scope::Project(1), w, cx);
                crate::appearance::apply(
                    if dark { crate::appearance::Appearance::Dark } else { crate::appearance::Appearance::Light },
                    Some(w),
                    cx,
                );
            });
            entity = Some(app.clone());
            cx.new(|cx| base::Root::new(app, w, cx))
        }).unwrap().into();
        let app = entity.unwrap();
        cx.update_window(handle, |_, w, cx| {
            w.render_frame(cx);
            assert!(
                w.try_find("topic-directory-scroll").is_none(),
                "Project list must not duplicate its topic groups"
            );
            assert!(
                w.find(format!("collection-topic-{}", topics[4]))
                    .bounds()
                    .top()
                    < px(250.)
            );
            assert!(
                w.try_find(format!("collection-topic-{}", topics[4]))
                    .is_some()
            );
        })
        .unwrap();
        cx.capture_screenshot(handle)
            .unwrap()
            .save(root.join(format!("topic-directory-{width}-{dark}.png")))
            .unwrap();
        cx.update_window(handle, |_, w, cx| {
            w.click(format!("collection-topic-{}", topics[4]), cx);
            assert_eq!(app.read(cx).scope(), Scope::Topic(topics[4]));
            app.update(cx, |a, cx| {
                a.expanded_sidebar_projects.push(1);
                cx.notify();
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| {
            w.render_frame(cx);
            assert_eq!(
                w.find(format!("topic-{}", topics[4])).label(),
                Some(
                    format!(
                        "Copy · {}",
                        app.read(cx)
                            .store
                            .topics()
                            .iter()
                            .find(|t| t.id == topics[4])
                            .unwrap()
                            .display_name()
                    )
                    .as_str()
                )
            );
        })
        .unwrap();
        cx.update_window(handle, |_, w, cx| {
            assert!(
                w.try_find("replan-topic").is_none(),
                "Todo goals must hide Replan"
            );
            assert!(w.try_find("regenerate-topic-plan").is_none());
            app.update(cx, |a, cx| {
                let request = a
                    .store
                    .create_research_request(1, Some(topics[4]), "Review this research plan")
                    .unwrap();
                let ids: Vec<u64> = a
                    .store
                    .tasks()
                    .iter()
                    .filter(|t| t.topic_id == Some(topics[4]) && t.parent_id.is_none())
                    .map(|t| t.id)
                    .collect();
                let mut goals = Vec::new();
                for id in ids {
                    let goal = a.store.task_mut(id).unwrap();
                    goal.stage = crate::domain::Stage::Backlog;
                    goal.approved_plan = None;
                    goals.push(goal.id);
                }
                a.store.request_mut(request).unwrap().goal_ids = goals;
                cx.notify();
            });
            w.render_frame(cx);
            assert_eq!(w.find("regenerate-topic-plan").label(), Some("Regenerate"));
            assert!(w.try_find("replan-topic").is_none());
            app.update(cx, |a, cx| {
                let ids: Vec<u64> = a
                    .store
                    .tasks()
                    .iter()
                    .filter(|t| t.topic_id == Some(topics[4]) && t.parent_id.is_none())
                    .map(|t| t.id)
                    .collect();
                for id in ids {
                    a.store.task_mut(id).unwrap().stage = crate::domain::Stage::Done;
                }
                cx.notify();
            });
            w.render_frame(cx);
            assert_eq!(w.find("replan-topic").label(), Some("Replan"));
            assert!(w.try_find("regenerate-topic-plan").is_none());
        })
        .unwrap();
        cx.capture_screenshot(handle)
            .unwrap()
            .save(root.join(format!("topic-plan-transitions-{width}-{dark}.png")))
            .unwrap();
    }
}

fn topic_intake_badges(cx: &mut HeadlessAppContext, root: &std::path::Path) {
    for (width, height) in [(1000., 680.), (1440., 920.)] {
        let mut topics = Vec::new();
        let handle: AnyWindowHandle = cx.open_window(size(px(width), px(height)), |w, cx| {
            let app = cx.new(|cx| TaskApp::new_mock(w, cx));
            app.update(cx, |a, cx| {
                a.store = Store::empty();
                a.store.set_default_model("qa/model".into());
                a.store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into();
                let source = a.store.create_topic(1, "Original research").unwrap();
                for (index, state) in ["Draft", "Understanding", "Needs review", "Planning", "Needs attention", "Interrupted"].into_iter().enumerate() {
                    let request = a.store.create_research_request(1, None,
                        &format!("{state}: a long research topic title whose status must remain readable")).unwrap();
                    let topic = a.store.research_requests().iter().find(|r| r.id == request).unwrap().topic_id.unwrap();
                    if index == 0 { a.store.topic_mut(topic).unwrap().replanned_from = Some(source); }
                    if state == "Needs review" || state == "Planning" {
                        a.store.apply_request_understanding(request,
                            r#"{"summary":"Compare approaches using reliable evidence.","questions":[]}"#).unwrap();
                    }
                    if state == "Planning" { a.store.confirm_request_understanding(request).unwrap(); }
                    if matches!(state, "Understanding" | "Planning" | "Needs attention" | "Interrupted") {
                        let mut run = a.store.prepare_request_plan(request).unwrap();
                        run.status = match state { "Needs attention" => "Failed", "Interrupted" => "Interrupted", _ => "Running" }.into();
                        let run_id = run.id;
                        a.store.push_run(run);
                        a.store.request_mut(request).unwrap().planning_run_id = Some(run_id);
                    }
                    topics.push((topic, state));
                    a.collapsed_sidebar_topics.push(topic);
                }
                a.expanded_sidebar_projects.push(1);
                a.navigate(Scope::Topic(topics[0].0), w, cx);
            });
            cx.new(|cx| base::Root::new(app, w, cx))
        }).unwrap().into();
        for (mode, name, glass) in [
            (component::ThemeMode::Light, "light", false),
            (component::ThemeMode::Dark, "dark", false),
            (component::ThemeMode::Light, "glass-light", true),
            (component::ThemeMode::Dark, "glass-dark", true),
        ] {
            cx.update(|cx| {
                component::Theme::change(mode, None, cx);
                #[cfg(target_os = "macos")]
                cx.set_global(crate::native_glass::GlassPalette(glass));
                let _ = glass;
            });
            cx.update_window(handle, |_, w, cx| {
                w.render_frame(cx);
                let copy = w.find(format!("topic-copy-{}", topics[0].0)).bounds();
                let title = w.find(format!("topic-name-{}", topics[0].0)).bounds();
                assert!(
                    copy.right()
                        <= w.find(format!("topic-intake-{}", topics[0].0))
                            .bounds()
                            .left(),
                    "Copy and status tags must form a leading group"
                );
                assert!(
                    copy.right() <= title.left(),
                    "Copy tag must precede the topic title"
                );
                for (topic, state) in &topics {
                    let row = w.find(format!("topic-{topic}")).bounds();
                    let title = w.find(format!("topic-name-{topic}")).bounds();
                    let status = w.find(format!("topic-intake-{topic}"));
                    assert_eq!(status.label(), Some(*state));
                    let tag = status.bounds();
                    assert!(tag.right() <= title.left(), "Status must precede the title");
                    assert!(
                        tag.top() < title.bottom() && tag.bottom() > title.top(),
                        "Status must share the title line"
                    );
                    assert_eq!(
                        row.size.height,
                        px(32.),
                        "Topic rows must keep a uniform compact height"
                    );
                    assert!(
                        title.size.width >= px(40.),
                        "The title must retain readable space"
                    );
                    assert!(
                        tag.left() >= row.left() && tag.right() <= row.right(),
                        "Status must fit the sidebar row"
                    );
                    assert!(
                        tag.bottom() <= row.bottom(),
                        "Status must not overlap the next topic"
                    );
                }
                assert!(w.find("topic-copy-indicator").visible());
                assert_eq!(w.find("topic-intake-status").label(), Some("Draft"));
            })
            .unwrap();
            cx.capture_screenshot(handle)
                .unwrap()
                .save(root.join(format!("topic-intake-{width}-{name}.png")))
                .unwrap();
        }
    }
}

//! T10 S6: real-control return context, scroll and dirty exits.
//!
//! Runs at 1440x920 and 1000x680. It uses the actual list/topic rows,
//! period steps, footer/header commands and the shared Save/Discard/Stay dialog.

use crate::app::{AllStatus, Scope, TaskApp};
use crate::domain::{Stage, Store};
use crate::persistence::Storage;
use gpui_kit::{
    component::{Theme, ThemeMode},
    prelude::*,
    test::TestWindowExt,
    *,
};
use std::{path::Path, sync::Arc};

const PLAN: &str = r#"{"tasks":[{"title":"Evidence","instructions":"Collect evidence","kind":"collect","depends_on":[]},{"title":"Analysis","instructions":"Analyze evidence","kind":"analyze","depends_on":[0]},{"title":"Report","instructions":"Write report","kind":"advise","depends_on":[1]}]}"#;

struct Fixture {
    topic: u64,
    goal: u64,
    tasks: Vec<u64>,
}

fn store(root: &Path) -> Store {
    let mut store = Store::empty();
    store.project_at_mut(0).unwrap().directory = root.to_string_lossy().into();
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

fn fixture(root: &Path) -> (Store, Fixture) {
    let mut store = store(root);
    store.push_project(crate::domain::Project {
        id: 2,
        name: "Second".into(),
        key: "P2".into(),
        directory: root.to_string_lossy().into(),
        research_brief: String::new(),
        kind: crate::domain::ProjectKind::User,
    });
    let topic = store.create_topic(1, "Topic").unwrap();
    let goal = store
        .create_research_goal_in_topic("Research goal".into(), "Scope".into(), 1, Some(topic))
        .unwrap();
    let steps = store.apply_research_plan(goal, PLAN).unwrap();
    for step in &steps {
        let mut run = store.prepare_run(*step).unwrap();
        run.status = "Succeeded".into();
        run.output = "Completed research report".into();
        store.push_run(run);
        store.set_stage(*step, Stage::Done).unwrap();
    }
    for index in 0..30 {
        store
            .create_task_in_topic(
                format!("Topic row {index:02}"),
                1,
                Stage::Backlog,
                None,
                Some(topic),
            )
            .unwrap();
    }
    for index in 0..30 {
        store
            .create_task(format!("Row {index:02}"), 1, Stage::Backlog, None)
            .unwrap();
    }
    let tasks = store
        .tasks()
        .iter()
        .filter(|task| task.parent_id.is_none() && task.id != goal)
        .map(|task| task.id)
        .collect::<Vec<_>>();
    (store, Fixture { topic, goal, tasks })
}

fn list_offset(app: &crate::app::TaskApp) -> f32 {
    app.navigation
        .task_list_scroll
        .0
        .borrow()
        .base_handle
        .offset()
        .y
        .as_f32()
}

fn scroll_over(w: &mut Window, id: ElementId, dy: f32, cx: &mut App) {
    scroll_xy_over(w, id, 0.0, dy, cx)
}

fn scroll_xy_over(w: &mut Window, id: ElementId, dx: f32, dy: f32, cx: &mut App) {
    w.scroll(id, ScrollDelta::Pixels(point(px(dx), px(dy))), cx);
}

/// Bring `target` inside the window using the real scroll container, with
/// bounded increments. Returns false when the row is not reachable.
fn scroll_into_view(w: &mut Window, cx: &mut App, container: &str, target: &str, dy: f32) -> bool {
    let target = ElementId::Name(target.into());
    for _ in 0..60 {
        w.render_frame(cx);
        let visible = w.try_find(target.clone()).is_some_and(|snapshot| {
            let bounds = snapshot.bounds();
            let viewport = w.viewport_size();
            snapshot.visible()
                && bounds.top() >= px(0.)
                && bounds.bottom() <= viewport.height
                && bounds.left() >= px(0.)
                && bounds.right() <= viewport.width
        });
        if visible {
            return true;
        }
        w.scroll(
            container.to_string(),
            ScrollDelta::Pixels(point(px(0.), px(dy))),
            cx,
        );
    }
    false
}

fn open_task_editor(w: &mut Window, cx: &mut App, id: u64) {
    if w.try_find(format!("task-row-{id}")).is_none() {
        // The previous editor may have closed on top of the task detail page.
        w.click("navigation-back", cx);
        w.render_frame(cx);
    }
    assert!(
        w.try_find(format!("task-row-{id}")).is_some(),
        "the task row {id} must exist before opening its editor"
    );
    w.click(format!("task-row-{id}"), cx);
    w.render_frame(cx);
    w.click("task-actions-menu", cx);
    w.render_frame(cx);
    let item = w
        .within("popup-menu")
        .find_by_label("Edit task")
        .path()
        .last()
        .cloned()
        .unwrap();
    w.within("popup-menu").click(item, cx);
    w.render_frame(cx);
}

pub fn run() {
    let root = std::env::temp_dir().join(format!(
        "planning-navigation-context-qa-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let (store, fixture) = fixture(&root);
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
                a.navigate(Scope::All, w, cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle: AnyWindowHandle = window.into();

    // 1. List filter + nonzero scroll survives a row drill-down.
    cx.update_window(handle, |_, w, cx| {
        w.click("task-search", cx);
        w.input("Row", cx);
        w.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, w, cx| {
        assert_eq!(
            app.read(cx).query(),
            "Row",
            "typing must settle into the filter"
        );
        let first = app.read(cx).visible_tasks()[0].id;
        scroll_over(
            w,
            ElementId::Name(format!("task-row-{first}").into()),
            -20.0,
            cx,
        );
        w.render_frame(cx);
        assert!(
            list_offset(app.read(cx)) < -10.0,
            "precondition: list is scrolled"
        );
        let id = app.read(cx).visible_tasks()[1].id;
        w.click(format!("task-row-{id}"), cx);
        w.render_frame(cx);
        assert_eq!(
            app.read(cx).selected(),
            Some(id),
            "row click did not open the task; pending={:?} returns={}",
            app.read(cx).navigation.pending_exit,
            app.read(cx).return_frames().len()
        );
        assert_eq!(
            app.read(cx).return_frames().len(),
            1,
            "clicking a row must record one return frame"
        );
        if let Some(crate::navigation_route::Route::ResearchList(page)) = app
            .read(cx)
            .return_frames()
            .last()
            .map(|frame| &frame.route)
        {
            assert_eq!(
                page.query(),
                "Row",
                "captured return frame must include the filter"
            );
        } else {
            panic!("row drill-down captured the wrong return frame");
        }
        w.click("navigation-back", cx);
        w.render_frame(cx);
        assert!(
            app.read(cx).navigation.pending_exit.is_none(),
            "Back unexpectedly asked to save: {:?}",
            app.read(cx).navigation.pending_exit
        );
        assert_eq!(app.read(cx).query(), "Row", "list query must survive Back");
        assert!(
            list_offset(app.read(cx)) < -10.0,
            "list scroll must be restored"
        );
    })
    .unwrap();

    // 2. Topic list scroll survives opening a goal.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| {
            a.navigate(Scope::Topic(fixture.topic), w, cx);
        });
        w.render_frame(cx);
        let goal_row = ElementId::Name(format!("topic-goal-{}", fixture.goal).into());
        scroll_over(w, goal_row, -40.0, cx);
        w.render_frame(cx);
        assert!(
            app.read(cx).navigation.topic_scroll.offset().y < px(-10.),
            "precondition: topic list scrolled"
        );
        let row_id = app
            .read(cx)
            .store
            .tasks()
            .iter()
            .filter(|task| task.topic_id == Some(fixture.topic))
            .nth(4)
            .unwrap()
            .id;
        w.click(format!("topic-goal-{row_id}"), cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).selected(), Some(row_id));
        w.click("navigation-back", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), Scope::Topic(fixture.topic));
        assert!(app.read(cx).navigation.topic_scroll.offset().y < px(-10.));
    })
    .unwrap();

    // 3. Dirty task edit: Stay keeps text; Discard reverts; Save persists + leaves.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
        let id = app.read(cx).visible_tasks()[0].id;
        w.click(format!("task-row-{id}"), cx);
        w.render_frame(cx);
        w.click("task-actions-menu", cx);
        w.render_frame(cx);
        let item = w
            .within("popup-menu")
            .find_by_label("Edit task")
            .path()
            .last()
            .cloned()
            .unwrap();
        w.within("popup-menu").click(item, cx);
        w.render_frame(cx);
        w.click("draft-title", cx);
        w.input(" changed", cx);
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(
            w.try_find("dirty-exit-stay").is_some(),
            "dirty navigation must ask"
        );
        w.click("dirty-exit-stay", cx);
        w.render_frame(cx);
        assert!(app.read(cx).draft.is_some(), "Stay keeps the draft");
        assert!(
            app.read(cx).draft.as_ref().is_some_and(|draft| draft
                .title
                .read(cx)
                .value()
                .contains(" changed")),
            "Stay keeps the typed input"
        );
        w.press("escape", cx);
        w.render_frame(cx);
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
        assert!(app.read(cx).draft.is_none());
        w.click("navigation-back", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), Scope::All);
        // Save path on the same cleanly reopened task.
        let id = app.read(cx).visible_tasks()[0].id;
        w.click(format!("task-row-{id}"), cx);
        w.render_frame(cx);
        w.click("task-actions-menu", cx);
        w.render_frame(cx);
        let item = w
            .within("popup-menu")
            .find_by_label("Edit task")
            .path()
            .last()
            .cloned()
            .unwrap();
        w.within("popup-menu").click(item, cx);
        w.render_frame(cx);
        w.click("draft-title", cx);
        w.input(" saved", cx);
        w.press("escape", cx);
        w.render_frame(cx);
        w.click("dirty-exit-save", cx);
        w.render_frame(cx);
        assert!(app.read(cx).draft.is_none());
        assert!(
            app.read(cx)
                .store
                .task(id)
                .is_some_and(|task| task.title.contains(" saved")),
            "Save persists the edited title"
        );
    })
    .unwrap();

    // 5. The planning composer is a modal surface: background mouse routes are
    // unavailable, while Cancel/Close and platform shortcuts raise the shared
    // decision. Stay keeps the text; Discard restores the origin project.
    cx.update_window(handle, |_, w, cx| {
        w.click("project-1", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), Scope::Project(1));
        app.update(cx, |a, cx| a.open_project_plan(1, w, cx));
        w.render_frame(cx);
        let before = app.read(cx).scope().clone();
        assert!(w.try_find("planning-destination").is_some());
        app.update(cx, |a, cx| {
            a.retarget_planning_destination(2, w, cx);
        });
        w.render_frame(cx);
        assert_eq!(
            app.read(cx).planning_project,
            Some(2),
            "destination changed"
        );
        assert_eq!(app.read(cx).planning_destination.unwrap().project(), 2);
        w.click("project-plan-brief", cx);
        w.input("Dirty planning text", cx);
        let location = app.read(cx).scope().clone();
        for blocked in ["navigation-back", "all", "location-all"] {
            if w.try_find(blocked).is_none() {
                continue;
            }
            w.click(blocked, cx);
            w.render_frame(cx);
            assert!(
                app.read(cx).planning_destination.is_some(),
                "{blocked} behind the planning dialog must not drop the request"
            );
            assert!(
                app.read(cx)
                    .project_brief
                    .read(cx)
                    .value()
                    .contains("Dirty planning text"),
                "{blocked} behind the planning dialog must not clear the text"
            );
            assert!(
                app.read(cx).navigation.pending_exit.is_none(),
                "{blocked} behind the planning dialog must not dispatch a decision"
            );
            assert_eq!(
                app.read(cx).scope(),
                location,
                "{blocked} behind the planning dialog must not activate the page underneath"
            );
        }
        let check = |w: &mut Window, cx: &mut App, label: &str| {
            assert!(
                w.try_find("dirty-exit-stay").is_some(),
                "{label} must ask before dropping a dirty planning request"
            );
            w.click("dirty-exit-stay", cx);
            w.render_frame(cx);
            assert!(
                app.read(cx).planning_destination.is_some(),
                "{label} Stay must keep planning open"
            );
            assert!(
                app.read(cx)
                    .project_brief
                    .read(cx)
                    .value()
                    .contains("Dirty planning text"),
                "{label} Stay must keep the planning text"
            );
            assert!(app.read(cx).navigation.pending_exit.is_none());
        };
        w.press("cmd-[", cx);
        w.render_frame(cx);
        check(w, cx, "Command-[");
        w.click("planning-cancel", cx);
        w.render_frame(cx);
        check(w, cx, "Cancel");
        w.click("close-project-plan", cx);
        w.render_frame(cx);
        check(w, cx, "Close");
        // Escape on the open decision is Stay: dismiss and keep editing.
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(w.try_find("dirty-exit-discard").is_some());
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(app.read(cx).planning_destination.is_some());
        assert!(app.read(cx).navigation.pending_exit.is_none());
        w.click("planning-cancel", cx);
        w.render_frame(cx);
        assert!(w.try_find("dirty-exit-discard").is_some());
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), before);
        assert!(app.read(cx).planning_destination.is_none());
        app.update(cx, |a, cx| {
            a.search.update(cx, |s, cx| s.set_value("", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
    })
    .unwrap();

    // 7. Save failure leaves the composer and retry saves exactly once.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
        app.update(cx, |a, cx| a.open_project_plan(1, w, cx));
        w.render_frame(cx);
        w.click("project-plan-brief", cx);
        w.input("One saved request", cx);
        let before = app.read(cx).store.research_requests().len();
        app.update(cx, |a, _| a.storage = None);
        w.click("save-project-context", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).store.research_requests().len(), before);
        assert!(app.read(cx).planning_destination.is_some());
        app.update(cx, |a, _| a.storage = Some(Storage::new(path.clone())));
        w.click("save-project-context", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).store.research_requests().len(), before + 1);
    })
    .unwrap();

    // 8. Search from empty results returns to the same empty results page.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
        w.click("footer-search", cx);
        w.render_frame(cx);
        w.click("global-search-input", cx);
        w.input("Research goal", cx);
        w.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, w, cx| {
        let id = format!("global-search-result-research-{}", fixture.goal);
        assert!(
            w.try_find(id.clone()).is_some(),
            "the searched goal must be visible before activation"
        );
        w.click(id, cx);
        w.render_frame(cx);
        w.click("navigation-back", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), Scope::All);
        assert!(app.read(cx).selected().is_none());
        assert!(app.read(cx).task_result_context().is_none());
    })
    .unwrap();

    // 9. Every task-edit field participates in the same dirty decision, and
    // Discard never persists it.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
        let id = app.read(cx).visible_tasks()[0].id;

        // TITLE is covered in section 3. DESCRIPTION/DUE/CYCLE are part of the
        // same pure baseline (draft_exit unit test); here the remaining exposed
        // controls get a real edit/Stay/Discard pass.

        // STAGE
        open_task_editor(w, cx, id);
        w.click("draft-stage-todo", cx);
        w.render_frame(cx);
        w.click("cancel-draft", cx);
        w.render_frame(cx);
        assert!(
            w.try_find("dirty-exit-stay").is_some(),
            "a stage edit marks the draft dirty"
        );
        w.click("dirty-exit-stay", cx);
        w.render_frame(cx);
        assert_eq!(
            app.read(cx).draft.as_ref().map(|draft| draft.stage),
            Some(Stage::InProgress)
        );
        w.click("cancel-draft", cx);
        w.render_frame(cx);
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).store.task(id).unwrap().stage, Stage::Backlog);

        // PROJECT
        open_task_editor(w, cx, id);
        w.click("draft-project-2", cx);
        w.render_frame(cx);
        w.click("cancel-draft", cx);
        w.render_frame(cx);
        assert!(
            w.try_find("dirty-exit-stay").is_some(),
            "a project edit marks the draft dirty"
        );
        w.click("dirty-exit-stay", cx);
        w.render_frame(cx);
        assert_eq!(
            app.read(cx).draft.as_ref().map(|draft| draft.project),
            Some(2)
        );
        w.click("cancel-draft", cx);
        w.render_frame(cx);
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).store.task(id).unwrap().project_id, 1);
    })
    .unwrap();

    // 10. The modal task editor blocks background mouse routes by design; they
    // must do nothing rather than drop or activate anything underneath. Visible
    // Cancel and the supported platform shortcuts raise the shared decision.
    cx.update_window(handle, |_, w, cx| {
        let id = app.read(cx).visible_tasks()[0].id;
        open_task_editor(w, cx, id);
        w.click("draft-title", cx);
        w.input(" routed", cx);
        w.render_frame(cx);
        let location = app.read(cx).scope().clone();
        let selected = app.read(cx).selected();
        for blocked in ["navigation-back", "all"] {
            w.click(blocked, cx);
            w.render_frame(cx);
            assert!(
                app.read(cx).draft.is_some(),
                "{blocked} behind the editor must not drop the draft"
            );
            assert!(
                app.read(cx).navigation.pending_exit.is_none(),
                "{blocked} behind the editor must not dispatch a decision"
            );
            assert_eq!(
                app.read(cx).scope(),
                location,
                "{blocked} behind the editor must not activate the page underneath"
            );
            assert_eq!(
                app.read(cx).selected(),
                selected,
                "{blocked} behind the editor must not change the selection"
            );
        }
        let check = |w: &mut Window, cx: &mut App, label: &str| {
            assert!(
                w.try_find("dirty-exit-stay").is_some(),
                "{label} must ask before dropping a dirty task edit"
            );
            w.click("dirty-exit-stay", cx);
            w.render_frame(cx);
            assert!(
                app.read(cx).draft.is_some(),
                "{label} Stay must keep the editor open"
            );
            assert!(
                app.read(cx).navigation.pending_exit.is_none(),
                "{label} Stay must dismiss the decision"
            );
        };
        w.press("cmd-[", cx);
        w.render_frame(cx);
        check(w, cx, "Command-[");
        w.click("cancel-draft", cx);
        w.render_frame(cx);
        check(w, cx, "Cancel");
        // Escape on the open decision means Stay: it dismisses the dialog and
        // keeps the dirty editor and its text.
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(w.try_find("dirty-exit-discard").is_some());
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(
            w.try_find("dirty-exit-stay").is_none(),
            "Escape on the decision must dismiss it"
        );
        assert!(app.read(cx).draft.is_some());
        assert!(app.read(cx).navigation.pending_exit.is_none());
        // The final visible Cancel + Discard is the only way this editor closes.
        w.click("cancel-draft", cx);
        w.render_frame(cx);
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
        assert!(app.read(cx).draft.is_none());
    })
    .unwrap();

    // 11. The Market research composer is preserved, not treated as an
    // unsaved structural edit.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
        let id = app.read(cx).visible_tasks()[0].id;
        w.click(format!("task-row-{id}"), cx);
        w.render_frame(cx);
        w.click("all", cx);
        w.render_frame(cx);
        assert!(
            w.try_find("dirty-exit-stay").is_none(),
            "opening a task without a form needs no decision"
        );
        w.click(format!("task-row-{id}"), cx);
        w.render_frame(cx);

        app.update(cx, |a, cx| a.navigate(Scope::Research, w, cx));
        w.render_frame(cx);
        w.click("research-title", cx);
        w.input("Parked title", cx);
        w.click("research-brief", cx);
        w.input("Parked brief", cx);
        w.click("all", cx);
        w.render_frame(cx);
        assert!(
            w.try_find("dirty-exit-stay").is_none(),
            "the Market composer parks without a decision"
        );
        app.update(cx, |a, cx| a.navigate(Scope::Research, w, cx));
        w.render_frame(cx);
        assert!(
            app.read(cx)
                .research_title
                .read(cx)
                .value()
                .contains("Parked title")
                && app
                    .read(cx)
                    .research_brief
                    .read(cx)
                    .value()
                    .contains("Parked brief"),
            "the Market composer draft returns with its destination"
        );
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
    })
    .unwrap();

    screenshot(&mut cx, handle, &root, "navigation-context.png");
    for (width, height, theme) in [
        (1000.0, 680.0, ThemeMode::Dark),
        (1000.0, 680.0, ThemeMode::Light),
        (1440.0, 920.0, ThemeMode::Dark),
        (1440.0, 920.0, ThemeMode::Light),
    ] {
        size_theme_pass(
            &mut cx, &store, &path, &root, &fixture, width, height, theme,
        );
    }
    println!("Navigation context QA passed · {}", root.display());
}

fn size_theme_pass(
    cx: &mut HeadlessAppContext,
    store: &Store,
    _path: &Path,
    root: &Path,
    fixture: &Fixture,
    width: f32,
    height: f32,
    theme: ThemeMode,
) {
    // Each live window owns a distinct workspace lock and save baseline.
    let pass_root = root.join(format!("size-{width}x{height}-{theme:?}"));
    std::fs::create_dir_all(&pass_root).unwrap();
    let path = pass_root.join("workspace.sqlite3");
    Storage::new(path.clone()).save(store).unwrap();
    let mut app = None;
    let window = cx
        .open_window(size(px(width), px(height)), |w, cx| {
            let view = cx.new(|cx| TaskApp::new_mock(w, cx));
            view.update(cx, |a, cx| {
                a.attach_storage(Storage::new(path.clone()), w, cx);
                assert!(
                    a.storage_error.is_empty(),
                    "fixture storage: {}",
                    a.storage_error
                );
                a.store = store.clone();
                Theme::change(theme, Some(w), cx);
                a.navigate(Scope::All, w, cx);
            });
            app = Some(view.clone());
            cx.new(|cx| base::Root::new(view, w, cx))
        })
        .unwrap();
    let app = app.unwrap();
    let handle: AnyWindowHandle = window.into();

    // Dirty dialog fits and keeps the draft; capture it for visual review.
    cx.update_window(handle, |_, w, cx| {
        let id = app.read(cx).visible_tasks()[0].id;
        w.click(format!("task-row-{id}"), cx);
        w.render_frame(cx);
        w.click("task-actions-menu", cx);
        w.render_frame(cx);
        let item = w
            .within("popup-menu")
            .find_by_label("Edit task")
            .path()
            .last()
            .cloned()
            .unwrap();
        w.within("popup-menu").click(item, cx);
        w.render_frame(cx);
        w.click("draft-title", cx);
        w.input(" narrow", cx);
        w.press("escape", cx);
        w.render_frame(cx);
        for id in ["dirty-exit-save", "dirty-exit-discard", "dirty-exit-stay"] {
            let bounds = w.find(id).bounds();
            assert!(bounds.right() <= px(width) && bounds.bottom() <= px(height));
            assert!(bounds.size.width > px(20.));
        }
    })
    .unwrap();
    screenshot(
        cx,
        handle,
        root,
        &format!("dirty-dialog-{width}x{height}-{theme:?}.png"),
    );
    cx.update_window(handle, |_, w, cx| {
        w.click("dirty-exit-stay", cx);
        w.render_frame(cx);
        assert!(app.read(cx).draft.is_some());
        w.press("escape", cx);
        w.render_frame(cx);
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
    })
    .unwrap();

    // Creation target selector exists at this size and Cancel is exact.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.open_project_plan(1, w, cx));
        w.render_frame(cx);
        let before = app.read(cx).scope().clone();
        let destination = w.find("planning-destination");
        assert!(destination.visible());
        assert!(destination.bounds().right() <= px(width));
        assert!(destination.bounds().bottom() <= px(height));
        app.update(cx, |a, cx| a.retarget_planning_destination(2, w, cx));
        w.render_frame(cx);
        assert_eq!(app.read(cx).planning_project, Some(2));
        w.click("planning-cancel", cx);
        w.render_frame(cx);
        assert_eq!(app.read(cx).scope(), before);
        assert!(app.read(cx).planning_destination.is_none());
    })
    .unwrap();
    // Matching goals make scroll restoration observable in every collection.
    // Keep unrelated fixture rows so the query is a real filter.
    let mut matching_goals = vec![fixture.goal];
    cx.update_window(handle, |_, _, cx| {
        app.update(cx, |a, _| {
            for index in 0..30 {
                let goal = a
                    .store
                    .create_research_goal_in_topic(
                        format!("Research goal filler {index:02}"),
                        "Scope".into(),
                        1,
                        Some(fixture.topic),
                    )
                    .unwrap();
                let steps = a.store.apply_research_plan(goal, PLAN).unwrap();
                for step in steps {
                    let mut run = a.store.prepare_run(step).unwrap();
                    run.status = "Succeeded".into();
                    run.output = "Completed research report".into();
                    a.store.push_run(run);
                    a.store.set_stage(step, Stage::Done).unwrap();
                }
                matching_goals.push(goal);
            }
        });
    })
    .unwrap();
    // Goals-only collections: the step-count control navigates to the goal's
    // Steps instead of pretending to disclose inline children.
    // Project uses a topic directory and Topic uses goal cards, covered above;
    // the shared task-row count appears in All research and Archive.
    for scope in [Scope::All, Scope::Archive] {
        cx.update_window(handle, |_, w, cx| {
            if scope == Scope::Archive {
                app.update(cx, |a, _| {
                    for goal in &matching_goals {
                        a.store.archive(*goal).unwrap();
                    }
                });
            }
            let stage = app.read(cx).display_task_status(fixture.goal).phase;
            app.update(cx, |a, cx| {
                a.navigate(scope.clone(), w, cx);
                a.show_done = true;
                a.all_status = AllStatus::Stage(stage);
                a.set_query("Research goal".into());
                a.search
                    .update(cx, |s, cx| s.set_value("Research goal", w, cx));
            });
            w.render_frame(cx);
            let control = format!("task-row-{}", fixture.goal);
            w.scroll(
                "collection-table-scroll",
                ScrollDelta::Pixels(point(px(0.), px(-160.))),
                cx,
            );
            w.render_frame(cx);
            assert!(
                scroll_into_view(w, cx, "collection-table-scroll", &control, -180.),
                "{scope:?}: goal row must be reachable"
            );
            assert!(
                list_offset(app.read(cx)) < -10.0,
                "{scope:?}: source list must start scrolled"
            );
            let before = (
                app.read(cx).scope(),
                app.read(cx).query(),
                app.read(cx).all_status,
                list_offset(app.read(cx)),
            );
            w.click(control, cx);
            w.render_frame(cx);
            assert_eq!(app.read(cx).selected(), Some(fixture.goal));
            w.click("navigation-back", cx);
            w.render_frame(cx);
            assert_eq!(
                app.read(cx).scope(),
                before.0,
                "{scope:?}: Back restores scope"
            );
            assert_eq!(
                app.read(cx).query(),
                before.1,
                "{scope:?}: Back restores filter"
            );
            assert_eq!(
                app.read(cx).all_status,
                before.2,
                "{scope:?}: Back restores status filter"
            );
            assert_eq!(
                list_offset(app.read(cx)),
                before.3,
                "{scope:?}: Back restores collection scroll"
            );
        })
        .unwrap();
        screenshot(
            cx,
            handle,
            root,
            &format!("goal-count-{scope:?}-{width}x{height}-{theme:?}.png"),
        );
    }
    // Dirty editor: Stay keeps the draft and does not change the route; Discard
    // and Save replay the typed goal detail destination.
    cx.update_window(handle, |_, w, cx| {
        app.update(cx, |a, cx| a.navigate(Scope::All, w, cx));
        w.render_frame(cx);
        let task = fixture.tasks[0];
        let dirty = |a: &mut crate::app::TaskApp, w: &mut Window, cx: &mut Context<_>| {
            a.open_task(task, w, cx);
            a.begin_draft(task, w, cx);
            let title = a.draft.as_ref().unwrap().title.clone();
            title.update(cx, |state, cx| state.set_value("dirty steps", w, cx));
        };
        app.update(cx, |a, cx| dirty(a, w, cx));
        app.update(cx, |a, cx| a.open_task(fixture.goal, w, cx));
        w.render_frame(cx);
        assert!(w.try_find("dirty-exit-stay").is_some());
        w.click("dirty-exit-stay", cx);
        w.render_frame(cx);
        assert_ne!(app.read(cx).selected(), Some(fixture.goal));
        app.update(cx, |a, _| {
            a.draft = None;
        });

        app.update(cx, |a, cx| dirty(a, w, cx));
        app.update(cx, |a, cx| a.open_task(fixture.goal, w, cx));
        w.render_frame(cx);
        w.click("dirty-exit-discard", cx);
        w.render_frame(cx);
        assert_eq!(
            app.read(cx).selected(),
            Some(fixture.goal),
            "Discard replays the typed goal destination"
        );
        w.click("navigation-back", cx);
        w.render_frame(cx);

        app.update(cx, |a, cx| dirty(a, w, cx));
        app.update(cx, |a, cx| a.open_task(fixture.goal, w, cx));
        w.render_frame(cx);
        w.click("dirty-exit-save", cx);
        w.render_frame(cx);
        assert!(
            app.read(cx).draft.is_none(),
            "Save finishes the dirty editor: error={} impact={} primary={}",
            app.read(cx).error,
            app.read(cx).research_save_impact.is_some(),
            app.read(cx).live_primary.is_some()
        );
        assert_eq!(
            app.read(cx).selected(),
            Some(fixture.goal),
            "Save replays the typed goal destination"
        );
        w.click("navigation-back", cx);
        w.render_frame(cx);
    })
    .unwrap();
    screenshot(
        cx,
        handle,
        root,
        &format!("navigation-context-{width}x{height}-{theme:?}.png"),
    );
    let _ = cx.update_window(handle, |_, w, _| w.remove_window());
}

fn screenshot(cx: &mut HeadlessAppContext, handle: AnyWindowHandle, root: &Path, name: &str) {
    cx.update_window(handle, |_, w, cx| w.render_frame(cx))
        .unwrap();
    if let Ok(image) = cx.capture_screenshot(handle) {
        let _ = image.save(root.join(name));
    }
}

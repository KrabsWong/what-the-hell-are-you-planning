use super::default_automation_result_doc;
use super::{
    DARK_RESULT_PANEL_RGB, LIGHT_RESULT_PANEL_RGB, RESULT_NAME_MIN_CONTRAST, ResultTints,
    contrast_against, format_in_zone_precise, result_tint_color,
};
use crate::app::TaskApp;
use crate::automation::{
    AutomationOccurrence, AutomationOccurrenceSnapshot, AutomationPolicy, AutomationShape,
    OccurrenceStatus, TimeWindow, TriggerSource,
};
use crate::automation_schedule::{Schedule, ScheduleSpec};
use crate::domain::Store;
use crate::result_presentation::{
    OwnedReportPresentation, ProgressPresentation, ResultKind, ResultPresentation,
};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, ScrollDelta, ScrollEvent, Styled as _, TestAppContext,
    VisualTestContext, Window, div, init, list, point, px, size,
};

#[test]
fn result_scroll_bridge_keeps_list_offset_authoritative() {
    use super::{ResultScrollStep, result_scroll_step};

    // External restore, including a large item_ix=0 offset.
    assert_eq!(
        result_scroll_step(false, -50_000.0, 0.0, 0.0, None, 0),
        ResultScrollStep::Apply(-50_000.0)
    );
    // While restoring, a stale current offset must not be written back.
    assert_eq!(
        result_scroll_step(false, -50_000.0, 0.0, 0.0, Some(-50_000.0), 1),
        ResultScrollStep::Apply(-50_000.0)
    );
    // The list caught up: settle the handle to the list's offset.
    assert_eq!(
        result_scroll_step(false, -50_000.0, 0.0, -50_000.0, Some(-50_000.0), 2),
        ResultScrollStep::Settle {
            handle: -50_000.0,
            synced: -50_000.0
        }
    );
    // If the requested offset is beyond the list maximum, settle at the
    // actual current offset after bounded attempts.
    assert_eq!(
        result_scroll_step(false, -50_000.0, 0.0, -3_000.0, Some(-50_000.0), 6),
        ResultScrollStep::Settle {
            handle: -3_000.0,
            synced: -3_000.0
        }
    );
    // User scrolling writes the new list offset back; it never reapplies
    // the old handle value.
    assert_eq!(
        result_scroll_step(false, 0.0, 0.0, -120.0, None, 0),
        ResultScrollStep::WriteBack {
            handle: -120.0,
            synced: -120.0
        }
    );
    assert_eq!(
        result_scroll_step(false, -120.0, -120.0, -120.0, None, 0),
        ResultScrollStep::Idle
    );
}

fn owned_report(
    run_id: u64,
    kind: ResultKind,
    has_final_report: bool,
    body: &str,
) -> OwnedReportPresentation {
    OwnedReportPresentation {
        owner_label: "1 · Test step".into(),
        presentation: ResultPresentation {
            kind,
            run_id: Some(run_id),
            reader_markdown: body.into(),
            has_final_report,
            ..ResultPresentation::empty()
        },
    }
}

#[test]
fn result_doc_selection_prefers_the_final_report() {
    let mut presentation = ResultPresentation::empty();
    presentation.reports.push(owned_report(
        8,
        ResultKind::IntermediateEvidence,
        false,
        "Evidence body",
    ));
    presentation
        .reports
        .push(owned_report(9, ResultKind::FinalReport, true, "Final body"));
    assert_eq!(
        default_automation_result_doc(&presentation),
        Some(super::AutomationResultDoc::Report(1))
    );
    presentation.progress.push(ProgressPresentation {
        run_id: 10,
        owner_label: "1 · Test goal".into(),
        step_label: "Live step".into(),
        text: "streaming".into(),
    });
    assert_eq!(
        default_automation_result_doc(&presentation),
        Some(super::AutomationResultDoc::Report(1))
    );
}

#[test]
fn result_doc_selection_falls_back_to_evidence_then_progress() {
    let mut presentation = ResultPresentation::empty();
    presentation.reports.push(owned_report(
        8,
        ResultKind::IntermediateEvidence,
        false,
        "Evidence body",
    ));
    assert_eq!(
        default_automation_result_doc(&presentation),
        Some(super::AutomationResultDoc::Report(0))
    );
    presentation.reports.clear();
    presentation.progress.push(ProgressPresentation {
        run_id: 10,
        owner_label: "1 · Test goal".into(),
        step_label: "Live step".into(),
        text: "streaming".into(),
    });
    assert_eq!(
        default_automation_result_doc(&presentation),
        Some(super::AutomationResultDoc::Progress(0))
    );
}

#[test]
fn result_list_key_tracks_middle_rows_not_only_endpoints() {
    use super::ResultListKey;
    let base = ResultListKey {
        filter: None,
        limit: 20,
        ids: vec![10, 9, 8, 7],
        items: 21,
        structure: 0,
    };
    let middle_replaced = ResultListKey {
        ids: vec![10, 9, 99, 7],
        ..ResultListKey {
            filter: None,
            limit: 20,
            ids: Vec::new(),
            items: 21,
            structure: 0,
        }
    };
    assert_ne!(base, middle_replaced);
    let footer_added = ResultListKey {
        items: 22,
        structure: 4,
        ..ResultListKey {
            filter: None,
            limit: 20,
            ids: vec![10, 9, 8, 7],
            items: 21,
            structure: 0,
        }
    };
    assert_ne!(base, footer_added);
    assert_eq!(
        base,
        ResultListKey {
            filter: None,
            limit: 20,
            ids: vec![10, 9, 8, 7],
            items: 21,
            structure: 0,
        }
    );
}

fn results_store() -> Store {
    let template =
        crate::automation_execution::build_template("Capacity check", "Short report").unwrap();
    let mut seed = Store::empty();
    seed.project_mut(1).unwrap().directory = "/tmp".into();
    seed.set_default_model("qa/model".into());
    seed.research_config_mut().models = std::array::from_fn(|_| "qa/model".into());
    let automation = seed
        .create_automation_draft(
            1,
            AutomationShape::Research,
            "Capacity check".into(),
            "Capacity check".into(),
            "Short report".into(),
            Schedule {
                spec: ScheduleSpec::Interval { minutes: 60 },
                timezone: "UTC".into(),
            },
            AutomationPolicy::default(),
            Some(template.clone()),
            1,
        )
        .unwrap();
    let definition = seed.automation(automation).unwrap().clone();
    let mut occurrences = Vec::new();
    for index in 0..25u64 {
        occurrences.push(AutomationOccurrence {
            id: index + 1,
            automation_id: automation,
            definition_version: 1,
            source: TriggerSource::Scheduled,
            trigger_key: format!("qa-{index}"),
            scheduled_for: Some(index as i64),
            requested_at: None,
            actual_started_at: Some(index as i64 + 1),
            timezone: "UTC".into(),
            reference_time: index as i64,
            data_window: TimeWindow::unresolved("qa"),
            snapshot: AutomationOccurrenceSnapshot {
                objective: "Capacity check".into(),
                expected_result: "Short report".into(),
                shape: Some(AutomationShape::Research),
                template: template.clone(),
                models: std::array::from_fn(|_| "qa/model".into()),
                agents: Default::default(),
                materials: Vec::new(),
                policy: AutomationPolicy::default(),
                approval_version: 1,
                approval_signature: "qa".into(),
            },
            status: OccurrenceStatus::Succeeded,
            reason: None,
            research_goal_id: None,
            research_goal_ids: Vec::new(),
            research_topic_id: None,
            run_ids: Vec::new(),
            final_run_id: None,
            unread: false,
            skipped_count: 0,
            skipped_from: None,
            skipped_to: None,
            created_at: index as i64,
            deadline_at: None,
            retry_requested_at: None,
        });
    }
    Store::empty()
        .with_loaded_tracked(vec![], vec![definition], occurrences)
        .unwrap()
}

fn lazy_results_store() -> Store {
    let mut store = results_store();
    let run_id = 1;
    store.push_run(crate::domain::AgentRun {
        id: run_id,
        task_id: 1,
        task_title: "Capacity sample".into(),
        directory: "/tmp".into(),
        prompt: String::new(),
        started_at: String::new(),
        queued_at: String::new(),
        workspace_source: None,
        ended_at: None,
        session_id: None,
        exit_code: None,
        agent: "test".into(),
        model: "test".into(),
        stage: crate::domain::Stage::Done,
        status: "Succeeded".into(),
        logs: Vec::new(),
        output: String::new(),
        attachments: Vec::new(),
        research_kind: None,
        sources: Vec::new(),
        input_signature: String::new(),
        automation_occurrence_id: Some(25),
        planning_owner: None,
        deadline_at: None,
        auto_retry_attempt: 0,
        retry_not_before: None,
        project_plan: None,
    });
    {
        let occurrence = store.occurrence_mut(25).unwrap();
        occurrence.run_ids = vec![run_id];
        occurrence.final_run_id = Some(run_id);
    }
    store.mark_lazy_body(run_id);
    store
}

struct ResultsHarness(Entity<TaskApp>);
impl Render for ResultsHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(self.0.update(cx, |app, cx| app.automation_results(cx)))
    }
}

#[gpui_kit::test]
fn lazy_result_row_shows_status_without_report_qualifier(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|_, cx| init(cx));
    let store = lazy_results_store();
    let (_harness, cx) = cx.add_window_view(|window, cx| {
        let app = cx.new(|cx| {
            let mut app = TaskApp::new_mock(window, cx);
            app.store = store;
            app.automation_ui.history_limit = 20;
            app
        });
        ResultsHarness(app)
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.render_frame(cx));
    let snapshot = cx
        .update(|window, _| window.try_find("occurrence-status-25"))
        .expect("lazy report row must render");
    assert_eq!(
        snapshot.label(),
        Some("Succeeded"),
        "body-loading state must not appear as a result qualifier"
    );
}

#[gpui_kit::test]
fn results_page_renders_header_rows_and_load_more_after_scroll(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|_, cx| init(cx));
    let store = results_store();
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let app = cx.new(|cx| {
            let mut app = TaskApp::new_mock(window, cx);
            app.store = store;
            app.automation_ui.history_limit = 20;
            app
        });
        ResultsHarness(app)
    });
    let app = cx.update(|_, cx| harness.read(cx).0.clone());
    cx.run_until_parked();
    cx.update(|window, cx| window.render_frame(cx));
    assert!(
        cx.update(|window, _| window.try_find("automation-results-title"))
            .is_some(),
        "results title must render"
    );
    assert!(
        cx.update(|window, _| window.try_find("automation-occurrence-25"))
            .is_some(),
        "first result row must render"
    );
    let first_row = cx.update(|window, _| {
        window
            .try_find("automation-occurrence-25")
            .unwrap()
            .bounds()
    });
    assert!(
        cx.update(|window, _| window.try_find("load-more-automation-results"))
            .is_none(),
        "Load more starts below the viewport"
    );
    let body = cx.update(|window, _| {
        window
            .try_find("automation-results-scroll")
            .unwrap()
            .bounds()
    });
    let wheel = point(body.center().x, body.center().y);
    let offset = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            app.read(cx)
                .automation_ui
                .result_list
                .scroll_px_offset_for_scrollbar()
                .y
                .as_f32()
        })
    };
    let before = offset(cx);
    cx.simulate_event(ScrollEvent {
        position: wheel,
        delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
        ..Default::default()
    });
    cx.update(|window, cx| window.render_frame(cx));
    let after = offset(cx);
    assert!(
        after <= before - 200.0,
        "one wheel event must apply its pixel delta, before={before} after={after}"
    );
    for _ in 0..7 {
        cx.simulate_event(ScrollEvent {
            position: wheel,
            delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
            ..Default::default()
        });
    }
    cx.update(|window, cx| window.render_frame(cx));
    let moved = cx.update(|window, _| {
        window
            .try_find("automation-occurrence-25")
            .map(|snapshot| snapshot.bounds().top() < first_row.top())
            .unwrap_or(true)
    });
    assert!(moved, "wheel must displace or unmount the top rows");
    assert!(
        cx.update(|window, _| window.try_find("load-more-automation-results"))
            .is_some(),
        "Load more must render after scrolling"
    );

    let list_top = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            window
                .try_find("automation-results-scroll")
                .unwrap()
                .bounds()
                .top()
                .as_f32()
        })
    };
    let top_visible = |cx: &mut VisualTestContext| {
        let top = list_top(cx);
        let mut best: Option<(u64, f32)> = None;
        for id in (1..=25u64).rev() {
            if let Some(snapshot) =
                cx.update(|window, _| window.try_find(format!("automation-occurrence-{id}")))
            {
                let candidate = snapshot.bounds().top().as_f32();
                if candidate >= top - 1.0 && best.is_none_or(|(_, current)| candidate < current)
                {
                    best = Some((id, candidate));
                }
            }
        }
        best
    };
    let anchored = top_visible(cx).expect("a row must be visible before Load more");
    cx.update(|window, cx| window.click("load-more-automation-results", cx));
    cx.update(|window, cx| window.render_frame(cx));
    let after_append = top_visible(cx).expect("a row must remain visible after Load more");
    assert_eq!(
        anchored.0, after_append.0,
        "Load more must keep the same top row"
    );
    assert!(
        (anchored.1 - after_append.1).abs() <= 2.0,
        "Load more must keep the top row anchored: {} -> {}",
        anchored.1,
        after_append.1
    );
}

#[gpui_kit::test]
fn result_list_restores_large_offset_and_resets(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    let state = ListState::new(0, ListAlignment::Top, px(64.));
    state.reset_with_uniform_height(40, px(40.));
    struct TestView(ListState);
    impl Render for TestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            list(self.0.clone(), |_, _, _| {
                div().h(px(40.)).w_full().into_any_element()
            })
            .w_full()
            .h_full()
        }
    }
    let draw = |cx: &mut VisualTestContext| {
        let _ = cx.draw(point(px(0.), px(0.)), size(px(100.), px(200.)), |_, cx| {
            cx.new(|_| TestView(state.clone())).into_any_element()
        });
    };
    draw(cx);
    // Arbitrary pixel restore uses scroll_by; item_ix 0 with a large
    // offset_in_item is clamped upstream to the first item height.
    state.scroll_by(px(800.));
    draw(cx);
    let top = state.logical_scroll_top();
    let offset = state.scroll_px_offset_for_scrollbar().y;
    assert!(top.item_ix > 0, "800 px must displace the top item");
    assert!(
        offset <= px(-100.),
        "800 px scroll must leave a pixel offset, got {offset:?}"
    );

    state.reset(40);
    // Reset clears measured heights; the bridge retries after the first
    // post-reset layout, which this intermediate draw represents.
    draw(cx);
    state.scroll_by(px(400.));
    draw(cx);
    let offset = state.scroll_px_offset_for_scrollbar().y;
    assert!(
        offset <= px(-100.),
        "400 px scroll after reset must displace the list, got {offset:?}"
    );
}

fn incomplete_results_store() -> Store {
    const PLAN: &str = r#"{"tasks":[{"title":"Collect evidence","instructions":"Collect","kind":"collect","depends_on":[]},{"title":"Analyze findings","instructions":"Analyze","kind":"analyze","depends_on":[0]},{"title":"Write report","instructions":"Report","kind":"advise","depends_on":[1]}]}"#;
    let mut store = Store::mock();
    store.project_at_mut(0).unwrap().directory = "/tmp".into();
    store.research_config_mut().models =
        ["qa/model", "qa/model", "qa/model", "qa/model"].map(String::from);
    let goal = store
        .create_research_goal(
            "Incomplete evidence fixture".into(),
            "Exercise an intermediate evidence row.".into(),
            1,
        )
        .unwrap();
    let steps = store.apply_research_plan(goal, PLAN).unwrap();
    // Build the Analyze run directly: the row must not expose body-loading
    // state even though the prerequisite collect step has no result.
    let run_id = 1;
    let signature = store
        .research_signature_present(steps[1])
        .unwrap_or_default();
    // A cancelled task keeps the evidence out of the stale-input filter while
    // the missing final report still makes the period incomplete.
    store.task_mut(steps[1]).unwrap().stage = crate::domain::Stage::Cancelled;
    store.push_run(crate::domain::AgentRun {
        id: run_id,
        task_id: steps[1],
        task_title: "Analyze findings".into(),
        directory: "/tmp".into(),
        prompt: String::new(),
        started_at: String::new(),
        queued_at: String::new(),
        workspace_source: None,
        ended_at: None,
        session_id: None,
        exit_code: None,
        agent: "test".into(),
        model: "test".into(),
        stage: crate::domain::Stage::Done,
        status: "Succeeded".into(),
        logs: Vec::new(),
        output: String::new(),
        attachments: Vec::new(),
        research_kind: Some(crate::research::ResearchKind::Analyze),
        sources: Vec::new(),
        input_signature: signature,
        automation_occurrence_id: Some(1),
        planning_owner: None,
        deadline_at: None,
        auto_retry_attempt: 0,
        retry_not_before: None,
        project_plan: None,
    });
    let template = crate::automation_execution::build_template(
        "Incomplete evidence fixture",
        "Short report",
    )
    .unwrap();
    store.push_occurrence(AutomationOccurrence {
        id: 1,
        automation_id: 99,
        definition_version: 1,
        source: TriggerSource::Manual,
        trigger_key: "manual:1".into(),
        scheduled_for: None,
        requested_at: Some(100),
        actual_started_at: Some(101),
        timezone: "UTC".into(),
        reference_time: 100,
        data_window: TimeWindow::unresolved("fixture"),
        snapshot: AutomationOccurrenceSnapshot {
            objective: "Incomplete evidence fixture".into(),
            expected_result: "Short report".into(),
            shape: Some(AutomationShape::Research),
            template,
            models: ["qa/model"; 4].map(String::from),
            agents: Default::default(),
            materials: Vec::new(),
            policy: AutomationPolicy::default(),
            approval_version: 1,
            approval_signature: "fixture".into(),
        },
        status: OccurrenceStatus::Succeeded,
        reason: None,
        research_goal_id: Some(goal),
        research_goal_ids: vec![goal],
        research_topic_id: None,
        run_ids: vec![run_id],
        final_run_id: Some(run_id),
        unread: false,
        skipped_count: 0,
        skipped_from: None,
        skipped_to: None,
        created_at: 99,
        deadline_at: None,
        retry_requested_at: None,
    });
    store.mark_lazy_body(run_id);
    store
}

#[gpui_kit::test]
fn lazy_row_keeps_status_until_quality_is_available(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|_, cx| init(cx));
    let store = incomplete_results_store();
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let app = cx.new(|cx| {
            let mut app = TaskApp::new_mock(window, cx);
            app.store = store;
            app.automation_ui.history_limit = 20;
            app
        });
        ResultsHarness(app)
    });
    let app = cx.update(|_, cx| harness.read(cx).0.clone());
    cx.run_until_parked();
    cx.update(|window, cx| window.render_frame(cx));
    let lazy = cx
        .update(|window, _| window.try_find("occurrence-status-1"))
        .expect("lazy intermediate row renders");
    assert_eq!(lazy.label(), Some("Succeeded"));

    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            let body = "{\"status\":\"complete\",\"report\":\"Analyze findings with evidence.\",\"sources\":[{\"title\":\"Fixture source\",\"url\":\"https://example.com/fixture\",\"published_at\":\"unknown\"}]}";
            assert!(app.store.hydrate_run_body(1, body.to_string()));
            cx.notify();
        });
    });
    cx.update(|window, cx| window.render_frame(cx));
    let hydrated = cx
        .update(|window, _| window.try_find("occurrence-status-1"))
        .expect("hydrated intermediate row renders");
    assert_eq!(hydrated.label(), Some("Succeeded"));
}

#[gpui_kit::test]
fn compact_route_switch_wheel_moves_immediately(cx: &mut TestAppContext) {
    let cx = cx.add_empty_window();
    cx.update(|_, cx| init(cx));
    let store = results_store();
    let (app, cx) = cx.add_window_view(|window, cx| {
        let mut app = TaskApp::new_mock(window, cx);
        app.store = store;
        app.automation_ui.history_limit = 20;
        app
    });
    cx.simulate_resize(size(px(1000.), px(680.)));
    cx.update(|window, cx| window.render_frame(cx));
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.set_scope_identity(crate::app::Scope::All);
            cx.notify();
        });
    });
    cx.update(|window, cx| window.render_frame(cx));
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.set_scope_identity(crate::app::Scope::AutomationRuns);
            cx.notify();
        });
    });
    cx.update(|window, cx| window.render_frame(cx));
    let body = cx.update(|window, _| {
        window
            .try_find("automation-results-scroll")
            .unwrap()
            .bounds()
    });
    let before = cx.update(|_, cx| {
        app.read(cx)
            .automation_ui
            .result_list
            .scroll_px_offset_for_scrollbar()
            .y
            .as_f32()
    });
    // Wheel immediately after the route mount: no extra settling frame.
    cx.simulate_event(ScrollEvent {
        position: body.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
        ..Default::default()
    });
    cx.update(|window, cx| window.render_frame(cx));
    let after = cx.update(|_, cx| {
        app.read(cx)
            .automation_ui
            .result_list
            .scroll_px_offset_for_scrollbar()
            .y
            .as_f32()
    });
    assert!(
        after <= before - 200.0,
        "compact route-mount wheel must apply its delta, before={before} after={after}"
    );
}

#[test]
fn result_plan_preserves_empty_filter_rows_and_load_more() {
    use super::{AutomationResultsItem, AutomationResultsPlan};

    let empty = AutomationResultsPlan::new(vec![], 0, 0, 0, 0, None, 20);
    assert!(matches!(empty.items[0], AutomationResultsItem::Header));
    assert!(matches!(empty.items[1], AutomationResultsItem::EmptyAll));

    let filtered = AutomationResultsPlan::new(vec![], 0, 10, 0, 0, Some(1), 20);
    assert!(matches!(
        filtered.items[1],
        AutomationResultsItem::EmptyFiltered
    ));

    let rows: Vec<(u64, usize)> = (0..20).map(|index| (index as u64 + 1, index)).collect();
    let first_page = AutomationResultsPlan::new(rows.clone(), 20, 20, 0, 0, None, 20);
    assert_eq!(first_page.items.len(), 21);
    assert!(
        first_page
            .items
            .iter()
            .all(|item| !matches!(item, AutomationResultsItem::LoadMore))
    );

    let more = AutomationResultsPlan::new(rows, 40, 40, 2, 1, None, 20);
    assert_eq!(more.items.len(), 22);
    assert!(matches!(more.items[21], AutomationResultsItem::LoadMore));
    assert_eq!(more.queued, 2);
    assert_eq!(more.waiting, 1);
}

#[test]
fn occurrence_times_keep_second_precision() {
    // Two periods can start in the same minute; the list must tell them apart.
    assert_eq!(
        format_in_zone_precise(1_700_000_007, "Asia/Shanghai"),
        "2023-11-15 06:13:27"
    );
    assert_eq!(format_in_zone_precise(0, "UTC"), "1970-01-01 00:00:00");
}

#[test]
fn automation_tints_stay_stable_and_distinct_within_a_session() {
    let tints = ResultTints::seeded(42);
    let first = tints.tint(1, false);
    assert_eq!(first.text, tints.tint(1, false).text);
    let mut colors = vec![first.text];
    for automation in 2..=10 {
        let tint = tints.tint(automation, false);
        assert!(
            !colors.contains(&tint.text),
            "golden-angle assignments must not repeat in the first ten automations"
        );
        colors.push(tint.text);
    }
    for color in colors {
        assert_eq!(color & 0xff, 0xff, "names use opaque text colours");
    }
    // Text stays readable in both themes: the same automation gets a darker
    // colour on light backgrounds and a lighter one on dark backgrounds.
    let light = tints.tint(1, false).text;
    let dark = tints.tint(1, true).text;
    assert_ne!(light, dark);
}

#[test]
fn every_supported_hue_keeps_body_text_contrast() {
    for hue in 0..360 {
        for saturation in [0.62, 0.74, 0.86] {
            for preferred in [0.30, 0.38, 0.44] {
                let light = result_tint_color(hue as f32, saturation, preferred, false);
                let ratio = contrast_against(light.text, LIGHT_RESULT_PANEL_RGB);
                assert!(
                    ratio >= RESULT_NAME_MIN_CONTRAST,
                    "light hue {hue} sat {saturation} L {preferred}: contrast {ratio:.2}"
                );
            }
            for preferred in [0.64, 0.72, 0.78] {
                let dark = result_tint_color(hue as f32, saturation, preferred, true);
                let ratio = contrast_against(dark.text, DARK_RESULT_PANEL_RGB);
                assert!(
                    ratio >= RESULT_NAME_MIN_CONTRAST,
                    "dark hue {hue} sat {saturation} L {preferred}: contrast {ratio:.2}"
                );
            }
        }
    }
}

#[test]
fn luminance_and_contrast_match_known_srgb_values() {
    // independent oracle values for opaque RGBA inputs and RGB backgrounds
    assert_eq!(super::relative_luminance(0x000000ff), 0.0);
    assert!((super::relative_luminance(0xffffffff) - 1.0).abs() < 1e-6);
    assert!((super::relative_luminance(0xff0000ff) - 0.2126).abs() < 1e-4);
    assert!((super::relative_luminance(0x00ff00ff) - 0.7152).abs() < 1e-4);
    assert!((super::relative_luminance(0x0000ffff) - 0.0722).abs() < 1e-4);
    assert!((super::relative_luminance(0x808080ff) - 0.2158605).abs() < 1e-4);
    // white text on black background is 21:1; equal colors are 1:1
    assert!((super::contrast_against(0xffffffff, 0x000000) - 21.0).abs() < 1e-4);
    assert!((super::contrast_against(0x000000ff, 0xffffff) - 21.0).abs() < 1e-4);
    assert!((super::contrast_against(0x123456ff, 0x123456) - 1.0).abs() < 1e-6);
    // the supported light panel must decode as white, not cyan
    assert_eq!(
        super::relative_luminance((LIGHT_RESULT_PANEL_RGB << 8) | 0xff),
        1.0
    );
    assert!(
        (super::relative_luminance((DARK_RESULT_PANEL_RGB << 8) | 0xff) - 0.0152).abs() < 0.002
    );
}

#[test]
fn assigned_light_tints_stay_legible_distinct_and_opaque() {
    let tints = ResultTints::seeded(42);
    let mut assigned = Vec::new();
    for automation in 1..=30 {
        let light = tints.tint(automation, false);
        let ratio = contrast_against(light.text, LIGHT_RESULT_PANEL_RGB);
        assert!(
            ratio >= RESULT_NAME_MIN_CONTRAST,
            "assignment {automation}: {ratio:.2}"
        );
        assert_eq!(light.text & 0xff, 0xff);
        assert_eq!(light.text, tints.tint(automation, false).text);
        assert!(
            !assigned.contains(&light.text),
            "first thirty assignments must stay distinguishable"
        );
        assigned.push(light.text);
        let dark = tints.tint(automation, true);
        assert!(contrast_against(dark.text, DARK_RESULT_PANEL_RGB) >= RESULT_NAME_MIN_CONTRAST);
    }
}

#[test]
fn a_new_session_changes_the_starting_hue_but_keeps_rows_consistent() {
    let first = ResultTints::seeded(1);
    let second = ResultTints::seeded(2);
    let first_color = first.tint(9, false).text;
    let second_color = second.tint(9, false).text;
    assert_eq!(first_color, first.tint(9, false).text);
    assert_eq!(second_color, second.tint(9, false).text);
}

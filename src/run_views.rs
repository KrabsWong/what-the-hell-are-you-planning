use crate::app::Scope;
use crate::execution_status::ExecutionStatusUi;
use crate::{app::*, appearance::palette, domain::AgentRun, research::ResearchKind, views::*};
use gpui_kit::{
    component::{Disableable, menu::DropdownMenu},
    prelude::FluentBuilder,
    *,
};

// Keep the Lucide status icon in fixed bounds while its opacity pulses.
fn running_indicator(id: &'static str, color: u32) -> AnyElement {
    div()
        .id(id)
        .size(px(16.))
        .flex_shrink_0()
        .child(
            gpui_kit::component::Icon::new(assets::IconName::CircleDot)
                .size_4()
                .text_color(rgb(color)),
        )
        .with_animation(
            "breath",
            Animation::new(std::time::Duration::from_millis(1800)).repeat(),
            |icon, phase| icon.opacity(0.75 + 0.25 * (phase * std::f32::consts::TAU).cos()),
        )
        .into_any_element()
}

fn status_label(status: &str) -> &str {
    match status {
        "Succeeded" => "Done",
        "Blocked" => "Needs your attention",
        "Stale" => "Needs updating",
        "Cancelling" => "Stopping…",
        "Recovering" => "Running in background",
        "Cancelled" => "Stopped",
        other => other,
    }
}

fn attempt_indicator(run: &AgentRun, cx: &App) -> AnyElement {
    use crate::execution_status::ExecutionStatus as Status;
    let status = match run.status.as_str() {
        "Succeeded" => Status::Done,
        "Running" | "Recovering" | "Cancelling" => Status::Running,
        "Queued" if run.auto_retry_attempt > 0 => Status::Retrying,
        "Queued" => Status::Queued,
        _ => Status::Blocked,
    };
    let tooltip = format!(
        "This attempt: {}{}",
        crate::i18n::tr_string(status_label(&run.status)),
        if run.auto_retry_attempt > 0 {
            format!(" · Retry {}/3", run.auto_retry_attempt)
        } else {
            String::new()
        }
    );
    // Completed attempts show no dot. Reserving an empty 24 px slot would push
    // the first metadata label away from the left edge, so render nothing.
    if !status.shows_dot() {
        return div().into_any_element();
    }
    // This is a status, not a button. An empty button label still reserves layout
    // space and clips the custom icon inside its narrow content container.
    div()
        .id(format!("attempt-status-{}", run.id))
        .size(px(24.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .aria_label(crate::i18n::tr(format!(
            "Attempt: {}",
            crate::i18n::tr_string(status_label(&run.status))
        )))
        .child(status.icon_view(format!("attempt-status-icon-{}", run.id), cx))
        .tooltip(move |w, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(w, cx)
        })
        .into_any_element()
}

fn activity_label(run: &AgentRun) -> &'static str {
    if run.project_plan.is_some() {
        return "Planning research topics";
    }
    match run.research_kind {
        Some(ResearchKind::Goal) => "Planning research steps",
        Some(ResearchKind::Collect) => "Collecting evidence",
        Some(ResearchKind::Analyze) => "Analyzing findings",
        Some(ResearchKind::Advise) => "Writing the report",
        None => "Working on the task",
    }
}

/// Elapsed time since a run's start timestamp, using the stored local offset.
fn elapsed_since(started_at: &str) -> Option<String> {
    let started = chrono::DateTime::parse_from_rfc3339(started_at)
        .or_else(|_| chrono::DateTime::parse_from_str(started_at, "%Y-%m-%d %H:%M:%S %:z"))
        .ok()?;
    let seconds = chrono::Utc::now()
        .signed_duration_since(started.with_timezone(&chrono::Utc))
        .num_seconds();
    if seconds < 0 {
        return None;
    }
    Some(match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60),
    })
}

/// Keep the newest characters of a stream so rendering stays bounded.
fn tail(text: &str, limit: usize) -> String {
    let mut tail: String = text.chars().rev().take(limit).collect();
    tail = tail.chars().rev().collect();
    tail
}

// Group by stable identities. A moved task follows its current project; missing tasks
impl TaskApp {
    pub fn reveal_selected_run(&mut self) {
        if let Some(project) = self
            .displayed_run_id()
            .and_then(|id| self.store.runs().iter().find(|run| run.id == id))
            .and_then(|run| self.store.task(run.task_id))
            .map(|task| task.project_id)
        {
            self.remember_active_project(project);
        }
        self.result_scroll.set_offset(point(px(0.), px(0.)));
        self.expanded_run_sources = None;
        self.expanded_run_appendix = None;
    }

    pub(crate) fn runs(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self
            .displayed_run_id()
            .and_then(|id| self.store.runs().iter().find(|run| run.id == id));
        if let Some(run) = selected {
            return self.run_content(run, cx);
        }
        self.empty_result_reader(cx)
    }

    fn empty_result_reader(&self, cx: &mut Context<Self>) -> AnyElement {
        col()
            .id("empty-result-reader")
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_2xl().child(selectable("No result selected")))
            .child(muted(
                "Open a task or goal result from its details page.",
                cx,
            ))
            .child(
                primary_button("empty-result-to-tasks", "Go to tasks").on_click(
                    cx.listener(|app, _, window, cx| app.navigate(Scope::All, window, cx)),
                ),
            )
            .into_any_element()
    }

    fn run_version_picker(&self, run: &AgentRun, cx: &mut Context<Self>) -> AnyElement {
        let caption = crate::time_display::timestamp(if run.started_at.is_empty() {
            &run.queued_at
        } else {
            &run.started_at
        });
        // The result header only states when this report was produced.
        label(caption, cx).into_any_element()
    }

    /// Live activity for an attempt that is already running: elapsed time,
    /// recent diagnostics, and unvalidated streamed text. The durable result
    /// replaces this panel once the attempt finishes.
    fn run_live_activity(&self, run: &AgentRun, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let mut logs = run.logs.clone();
        if let Some(streamed) = self.server_run_logs.get(&run.id) {
            for line in streamed {
                if !logs.iter().any(|known| known == line) {
                    logs.push(line.clone());
                }
            }
        }
        let recent: Vec<String> = logs
            .into_iter()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let stream = self
            .server_run_text
            .get(&run.id)
            .map(|text| tail(text, 600))
            .filter(|text| !text.trim().is_empty());
        let mut meta: Vec<String> = Vec::new();
        if let Some(elapsed) = elapsed_since(&run.started_at) {
            meta.push(format!("Running for {elapsed}"));
        }
        if !run.started_at.trim().is_empty() {
            meta.push(format!(
                "Started {}",
                crate::time_display::timestamp(&run.started_at)
            ));
        }
        let meta = meta.join(" · ");
        let mut panel = col()
            .id("run-live-activity")
            .w_full()
            .gap_1()
            .p_3()
            .rounded(px(crate::appearance::GROUP_RADIUS))
            .border_1()
            .border_color(rgb(colors.line))
            .child(
                row()
                    .gap_2()
                    .child(running_indicator("run-live-indicator", colors.accent))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(selectable("Live activity")),
                    )
                    .when(!meta.is_empty(), |d| d.child(label(meta.clone(), cx))),
            );
        if recent.is_empty() && stream.is_none() {
            panel = panel.child(label("Waiting for the first live output…".to_string(), cx));
        }
        for line in recent {
            panel = panel.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .text_color(rgb(colors.muted))
                    .child(selectable_raw(line)),
            );
        }
        if let Some(stream) = stream {
            panel = panel.child(label(
                "Live output · not a validated answer".to_string(),
                cx,
            ));
            panel = panel.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .text_color(rgb(colors.text))
                    .child(selectable_raw(stream)),
            );
        }
        panel.into_any_element()
    }

    fn run_content(&self, run: &AgentRun, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let result_presentation = crate::result_presentation::present_run(&self.store, run);
        let automation_owned = run.automation_occurrence_id.is_some();
        let active = self.active_runs.iter().any(|a| a.id == run.id)
            || self.queued_runs.iter().any(|(id, _)| *id == run.id);
        let admission_pending = self.has_inflight_admission(run.id)
            || self
                .pending_dispatch_reserved
                .as_ref()
                .is_some_and(|(_, reserved, _)| reserved.id == run.id)
            || self
                .batch_pending_runs
                .iter()
                .any(|pending| pending.run_id == run.id);
        let stoppable = active
            || admission_pending
            || run.status == "Recovering"
            || (self.server_research_mode()
                && !automation_owned
                && matches!(run.status.as_str(), "Queued" | "Running" | "Cancelling"));
        // Recovered OpenCode sessions have no local worker/queue entry, but still
        // need the same progress outline as runs launched by this app instance.
        let ongoing = active
            || matches!(
                run.status.as_str(),
                "Running" | "Queued" | "Recovering" | "Cancelling"
            );
        let run_goal = self.run_goal(run.id);
        let id = run.task_id;
        let attempt_id = run.id;
        let project_plan = run.project_plan;
        let project_id = project_plan.or_else(|| self.store.task(id).map(|t| t.project_id));
        let can_open =
            project_id.is_some() && (project_plan.is_some() || self.store.task(id).is_some());
        let browser_blocked = run
            .logs
            .iter()
            .any(|line| crate::run_errors::is_browser_handoff(line));
        let planning = project_plan.is_some() || run.research_kind == Some(ResearchKind::Goal);
        // Research streams contain a JSON protocol until the lifecycle validates the result.
        let readable = !planning
            && (run.status == "Succeeded" || (run.status == "Blocked" && !browser_blocked));
        let (headline, explanation) = match run.status.as_str() {
            "Queued" => (
                "Waiting to start",
                "This task will start when a worker and its working folder/browser are available.",
            ),
            "Running" => (
                activity_label(run),
                "You can leave this page. The result will appear here when this step finishes.",
            ),
            "Recovering" => (
                "Previous session is still running",
                "OpenCode is continuing this task in the background. The app checks its status and imports the result when it finishes; no duplicate run is started.",
            ),
            "Checking" => (
                "Launch outcome needs checking",
                "A durable launch claim exists, but the process start was not confirmed. Review the working folder, then explicitly rerun as a new attempt or mark this attempt failed. It will not be relaunched automatically.",
            ),
            "Interrupted" => (
                "No completed result for this attempt",
                "The previous attempt was interrupted. Open the task to check its session and retry; completed prerequisite results will be reused.",
            ),
            "Cancelling" => (
                "Stopping this task",
                "Waiting for the current process to stop.",
            ),
            "Succeeded" if crate::request_planning::is_understanding_run(run) => (
                "Research understanding saved",
                "Review the understanding above before generating goals and tasks.",
            ),
            "Succeeded" if planning => (
                "Your research tasks are ready",
                "Open the project or task to review the proposed work and choose what to start.",
            ),
            "Succeeded" => (
                "Result ready",
                "Read the result below and check its sources before using the conclusions.",
            ),
            "Blocked" if browser_blocked => (
                "The browser needs your attention",
                "The research browser needs your attention. Switch to it and handle its prompt; return to the task when you are ready to continue.",
            ),
            "Blocked" => (
                "More information is needed",
                "Review the explanation below, then open the task to add the missing information.",
            ),
            "Stale" => (
                "The task has changed",
                "Materials or earlier results changed during this run. Open the task and run it again to update the result.",
            ),
            "Cancelled" => (
                "This task was stopped",
                "Open the task when you want to start it again. Previous completed results are kept.",
            ),
            _ => (
                "This attempt did not finish",
                "Open the task to check its setup and try again.",
            ),
        };
        let headline = if run.status == "Queued" && run.auto_retry_attempt > 0 {
            "Waiting to retry"
        } else if run.status == "Queued" && automation_owned {
            "Waiting for an automation slot"
        } else {
            headline
        };
        let queue_explanation = if run.status == "Queued" && run.auto_retry_attempt > 0 {
            if self.todo_batch.as_ref().is_some_and(|batch| {
                batch.run_ids.contains_key(&run.id)
                    && batch.state != crate::batch::BatchState::Running
            }) {
                format!(
                    "Retry {}/3 is paused. Continue the batch to resume, or Stop task to cancel.",
                    run.auto_retry_attempt
                )
            } else {
                let seconds = run.retry_delay_remaining(chrono::Utc::now().timestamp());
                if seconds > 0 {
                    format!(
                        "This attempt failed. Automatic retry {}/3 starts in {seconds} seconds. Stop task cancels the retry.",
                        run.auto_retry_attempt
                    )
                } else {
                    format!(
                        "Automatic retry {}/3 is waiting for an execution slot or shared resource. Stop task cancels the retry.",
                        run.auto_retry_attempt
                    )
                }
            }
        } else if run.status == "Queued" {
            let conflicts: Vec<_> = self
                .active_runs
                .iter()
                .filter_map(|active| {
                    self.store
                        .runs()
                        .iter()
                        .find(|r| r.id == active.id)
                        .filter(|r| self.store.run_conflicts(run, r))
                        .map(|r| {
                            format!(
                                "{} · {} ({})",
                                self.store
                                    .task(r.task_id)
                                    .map(|t| crate::views::compact_identifier(
                                        &self.store.identifier(t)
                                    ))
                                    .unwrap_or_default(),
                                r.task_title,
                                self.store
                                    .run_conflict_reason(run, r)
                                    .unwrap_or("resource busy")
                            )
                        })
                })
                .collect();
            if !self.storage_error.is_empty() {
                format!("Waiting for local storage: {}", self.storage_error)
            } else if !conflicts.is_empty() {
                format!(
                    "Queued behind: {}. Starts automatically when this resource is free.",
                    conflicts.join("; ")
                )
            } else if automation_owned
                && self.automation_slots_used() >= self.store.automation_concurrency_limit()
            {
                format!(
                    "All {} automation slots are busy. This period is queued and will start automatically when an automation slot is free; research tasks continue independently.",
                    self.store.automation_concurrency_limit()
                )
            } else if automation_owned {
                "Waiting for this automation's previous period to finish. Research tasks are not affected.".into()
            } else if !automation_owned
                && self.research_slots_used() >= self.store.concurrency_limit()
            {
                format!(
                    "All {} research execution slots are busy. This task is queued and will start automatically when a research slot is free.",
                    self.store.concurrency_limit()
                )
            } else {
                "Queued · preparing to start automatically.".into()
            }
        } else if run.status == "Failed"
            && run.auto_retry_attempt >= crate::retries::MAX_AUTO_RETRIES
        {
            "This task still failed after 3 automatic retries. Review the attempt details and fix any setup issues before retrying manually.".into()
        } else if let Some(crate::recovery::SessionCheck::Unknown(error)) =
            self.recovery.checks.get(&run.id)
        {
            format!(
                "Session check failed: {error}. Check the session status in the topic or goal to retry."
            )
        } else {
            explanation.to_string()
        };
        let context_task = self.task_result_context();
        let inline_task_actions =
            ongoing && !readable && !planning && run_goal.is_some() && run.research_kind.is_some();
        let is_topic_level = context_task
            .and_then(|id| self.store.task(id))
            .and_then(|t| t.research.as_ref())
            .is_some_and(|r| r.kind == ResearchKind::Goal);
        let origin_label = if project_plan.is_some() {
            "Project details"
        } else if is_topic_level {
            "View original goal"
        } else {
            "View original task"
        };
        let mut actions = row().flex_shrink_0().gap_2();
        let is_final_report = run.research_kind == Some(ResearchKind::Advise)
            && run.status == "Succeeded"
            && !self.store.task_is_archived(run.task_id);
        let result_topic_info = (!planning && run.automation_occurrence_id.is_none())
            .then(|| {
                self.store
                    .task_topic(run.task_id)
                    .map(|t| (t.id, t.project_id))
            })
            .flatten();
        let result_topic = result_topic_info.map(|(id, _)| id);
        if is_final_report {
            let source_id = run.id;
            let regeneration_notice =
                crate::research::report_regeneration_input_notice(&self.store, source_id);
            let regeneration_tooltip = regeneration_notice.unwrap_or_else(|| {
                "Rewrite this report using existing evidence and analysis".into()
            });
            actions = actions.child(
                quiet_button("regenerate-report", "Regenerate")
                    .h(px(32.))
                    .disabled(self.task_running(id))
                    .tooltip(crate::i18n::tr(regeneration_tooltip))
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.report_regeneration = Some((
                            source_id,
                            cx.new(|cx| {
                                gpui_kit::component::input::TextareaState::new(w, cx)
                                    .placeholder(crate::i18n::tr(
                                        "Optional: tone, audience or length…",
                                    ))
                                    .rows(3)
                            }),
                        ));
                        cx.notify();
                    })),
            );
            if let Some(topic_id) = result_topic {
                actions = actions.child(self.topic_publish_button(topic_id, cx));
            }
        }
        if readable && !planning && self.store.task(context_task.unwrap_or(id)).is_some() {
            let navigation = self.store.task_navigation(context_task.unwrap_or(id));
            let previous_enabled = navigation.previous.resolved(&self.store).is_some();
            let next_enabled = navigation.next.resolved(&self.store).is_some();
            let previous = navigation.previous.clone();
            let next = navigation.next.clone();
            let overview = navigation.overview.clone();
            if let Some(overview) = overview {
                actions = actions.child(
                    quiet_button("period-overview", "Overview")
                        .h(px(32.))
                        .tooltip(crate::i18n::tr(overview.tooltip.clone()))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.open_task_neighbor(&overview, true, w, cx);
                        })),
                );
            }
            actions = actions
                .child(
                    crate::controls::tool_icon(
                        "previous-task",
                        assets::IconName::ArrowUp,
                        "Previous task",
                    )
                    .h(px(32.))
                    .w(px(32.))
                    .disabled(!previous_enabled)
                    .tooltip(crate::i18n::tr(previous.tooltip.clone()))
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.open_task_neighbor(&previous, true, w, cx);
                    })),
                )
                .child(
                    crate::controls::tool_icon(
                        "next-task",
                        assets::IconName::ArrowDown,
                        "Next task",
                    )
                    .h(px(32.))
                    .w(px(32.))
                    .disabled(!next_enabled)
                    .tooltip(crate::i18n::tr(next.tooltip.clone()))
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.open_task_neighbor(&next, true, w, cx);
                    })),
                );
        }
        if stoppable {
            // Server mode owns auto-advance, so the pause control must render
            // for a live goal-owned run even though this client never added the
            // goal to its local sequence set.
            let can_pause_after_step = run_goal.is_some_and(|goal| {
                self.research_sequences.contains(&goal)
                    || (self.server_research_mode()
                        && self.store.task(goal).is_some_and(|task| {
                            !self.store.task_is_automation_owned(task)
                        }))
            });
            if can_pause_after_step {
                actions = actions.child(
                    quiet_button("pause-research", "Pause after this step").on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(goal) = run_goal {
                                if this.server_research_mode()
                                    && this.store.task(goal).is_some_and(|task| {
                                        !this.store.task_is_automation_owned(task)
                                    })
                                {
                                    // The server owns auto-advance, so the pause
                                    // must be requested there rather than only
                                    // dropped from this client's sequence set.
                                    if let Err(error) = this.submit_server_command(
                                        "Pausing the research goal on the central server",
                                        crate::server_client::ServerCommand::GoalPause { goal },
                                        cx,
                                    ) {
                                        this.error = error;
                                        cx.notify();
                                        return;
                                    }
                                } else {
                                    this.research_sequences.remove(&goal);
                                }
                            }
                            this.toast = "Research will pause after this step".into();
                            cx.notify();
                        },
                    )),
                );
            }
            actions = actions.child(
                danger_button("cancel-run", "Stop task")
                    .disabled(run.status == "Cancelling")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_run(cx))),
            );
        }
        if !inline_task_actions {
            let entity = cx.entity().downgrade();
            let copy = result_presentation.reader_text();
            let origin_task_id = context_task.unwrap_or(id);
            let topic_editing_disabled = self.store.task_is_archived(origin_task_id)
                || self.task_running(origin_task_id)
                || self.goal_busy(origin_task_id)
                || self.task_running(id);
            let version_task =
                if is_topic_level && !planning && run.automation_occurrence_id.is_none() {
                    if !self.previous_version_entries(origin_task_id).is_empty() {
                        Some(origin_task_id)
                    } else if origin_task_id != id && !self.previous_version_entries(id).is_empty()
                    {
                        Some(id)
                    } else {
                        None
                    }
                } else {
                    None
                };
            let regenerate_request = result_topic.and_then(|topic_id| {
                self.store
                    .research_requests()
                    .iter()
                    .find(|r| {
                        r.topic_id == Some(topic_id) && self.store.can_regenerate_request_plan(r.id)
                    })
                    .map(|r| r.id)
            });
            let plan_running = result_topic.is_some_and(|topic_id| {
                self.store
                    .research_requests()
                    .iter()
                    .filter(|r| r.topic_id == Some(topic_id))
                    .any(|r| {
                        r.planning_run_id.is_some_and(|rid| {
                            self.store.runs().iter().any(|run| {
                                run.id == rid
                                    && matches!(
                                        run.status.as_str(),
                                        "Queued" | "Running" | "Cancelling"
                                    )
                            })
                        })
                    })
            });
            actions = actions.child(
                crate::controls::tool_icon(
                    "run-actions-menu",
                    assets::IconName::Ellipsis,
                    "More result actions",
                )
                .h(px(32.))
                .w(px(32.))
                .dropdown_menu_with_anchor(
                    Anchor::TopRight,
                    move |mut menu, _, _| {
                        let entity = entity.clone();
                        let has_copy = readable && !copy.is_empty();
                        if has_copy || version_task.is_some() {
                            if has_copy {
                                let copy = copy.clone();
                                menu = menu.item(
                                    gpui_kit::component::menu::PopupMenuItem::new(crate::i18n::tr(
                                        "Copy result",
                                    ))
                                    .icon(assets::IconName::Copy)
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                        },
                                    ),
                                );
                            }
                            if let Some(v_task) = version_task {
                                let versions_entity = entity.clone();
                                menu = menu.item(
                                    gpui_kit::component::menu::PopupMenuItem::new(crate::i18n::tr(
                                        "Version history",
                                    ))
                                    .icon(assets::IconName::Clock)
                                    .on_click(
                                        move |_, w, cx| {
                                            let _ = versions_entity.update(cx, |a, cx| {
                                                a.open_previous_versions(v_task, w, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            menu = menu.separator();
                        }
                        let origin_entity = entity.clone();
                        menu = menu.item(
                            gpui_kit::component::menu::PopupMenuItem::new(crate::i18n::tr(
                                origin_label,
                            ))
                            .icon(assets::IconName::FileText)
                            .disabled(!can_open)
                            .on_click(move |_, w, cx| {
                                let _ = origin_entity.update(cx, |a, cx| {
                                    if let Some(pid) = project_plan {
                                        a.structural_navigation();
                                        a.navigate(Scope::Project(pid), w, cx);
                                    } else {
                                        a.open_task_detail_modal(origin_task_id, w, cx);
                                    }
                                });
                            }),
                        );
                        if is_topic_level && let Some((topic_id, topic_project)) = result_topic_info
                        {
                            if let Some(req_id) = regenerate_request {
                                let regen_entity = entity.clone();
                                menu = menu.item(
                                    gpui_kit::component::menu::PopupMenuItem::new(crate::i18n::tr(
                                        "Regenerate plan",
                                    ))
                                    .icon(assets::IconName::RefreshCw)
                                    .disabled(plan_running)
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = regen_entity.update(cx, |a, cx| {
                                                a.retry_research_request(req_id, cx);
                                            });
                                        },
                                    ),
                                );
                            }
                            let rename_entity = entity.clone();
                            let move_entity = entity.clone();
                            menu = menu
                                .item(
                                    gpui_kit::component::menu::PopupMenuItem::new(crate::i18n::tr(
                                        "Rename topic",
                                    ))
                                    .icon(assets::IconName::Pencil)
                                    .on_click(
                                        move |_, w, cx| {
                                            let _ = rename_entity.update(cx, |a, cx| {
                                                a.open_topic_editor(
                                                    topic_project,
                                                    Some(topic_id),
                                                    w,
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                )
                                .item(
                                    gpui_kit::component::menu::PopupMenuItem::new(crate::i18n::tr(
                                        "Move to project…",
                                    ))
                                    .icon(assets::IconName::Folder)
                                    .disabled(topic_editing_disabled)
                                    .on_click(
                                        move |_, w, cx| {
                                            let _ = move_entity.update(cx, |a, cx| {
                                                a.request_topic_move(topic_id, w, cx);
                                            });
                                        },
                                    ),
                                );
                        }
                        menu
                    },
                ),
            );
        }
        let mut progress = col()
            .id("run-progress")
            .gap_2()
            .flex_shrink_0()
            .child(
                row()
                    .id("run-title-bar")
                    .w_full()
                    .min_w_0()
                    .h(px(32.))
                    .child(
                        div()
                            .id("run-title")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .tooltip({
                                let title = run.task_title.clone();
                                move |w, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(title.clone())
                                        .build(w, cx)
                                }
                            })
                            .child(selectable(run.task_title.clone()))
                            .map(observed),
                    )
                    .child(actions)
                    .map(observed),
            )
            .child(
                row()
                    .id("run-metadata")
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_3()
                    .child(attempt_indicator(run, cx))
                    .when(run.research_kind.is_some() && !planning, |d| {
                        let mut kind = if self.report_body_error(run).is_some() {
                            crate::i18n::tr_string("Report unavailable")
                        } else {
                            crate::i18n::tr_string(result_presentation.kind.label())
                        }
                        .to_string();
                        if let Some(suffix) = result_presentation.status_suffix() {
                            kind.push_str(&format!(" · {suffix}"));
                        }
                        let freshness = result_presentation.freshness.labels();
                        if !freshness.is_empty() {
                            kind.push_str(" · ");
                            kind.push_str(&freshness.join(" · "));
                        }
                        d.child(
                            label(kind.clone(), cx)
                                .id("run-result-kind")
                                .aria_label(crate::i18n::tr(kind))
                                .map(observed),
                        )
                    })
                    .when(result_presentation.notice.is_some(), |d| {
                        d.child(evidence_gap_tag(
                            "run-evidence-gap",
                            crate::i18n::tr_result_gap_summary(),
                            cx,
                        ))
                    })
                    .child(execution_metadata(
                        String::new(),
                        run.agent.to_string(),
                        if run.model.is_empty() {
                            "Not recorded"
                        } else {
                            run.model.as_str()
                        },
                        cx,
                    ))
                    .child(self.run_version_picker(run, cx))
                    .when(readable, |d| {
                        d.child(label(
                            format!(
                                "{} sources · {} materials",
                                run.sources.len(),
                                run.attachments.len()
                            ),
                            cx,
                        ))
                    })
                    .map(observed),
            )
            .when((run.status != "Succeeded" || planning) && readable, |d| {
                d.child(label(queue_explanation.clone(), cx))
            })
            .map(observed);
        let understanding_review = self
            .store
            .request_for_run_record(run)
            .is_some_and(|request| {
                request.understanding_required
                    && request.goal_ids.is_empty()
                    && self.store.request_understanding_ready(request.id)
            });
        if let Some(request) = self.store.request_for_run_record(run)
            && request.understanding_required
            && request.goal_ids.is_empty()
        {
            progress = col()
                .gap_3()
                .flex_shrink_0()
                .child(progress)
                .child(self.research_understanding_view(request.id, cx))
                .into_any_element();
        }
        if let Some((source_id, input)) = &self.report_regeneration {
            if *source_id == run.id {
                let source_id = *source_id;
                let input = input.clone();
                let preferences = input.clone();
                let regeneration_notice =
                    crate::research::report_regeneration_input_notice(&self.store, source_id);
                let regeneration_tooltip = regeneration_notice.clone().unwrap_or_else(|| {
                    "Rewrite only the report text; upstream research stays unchanged".into()
                });
                progress = col().gap_2().child(progress).child(col().gap_2()
                    .child(label("Rewrite only the final report. Existing evidence, analysis and earlier report versions are kept.", cx))
                    .when_some(regeneration_notice, |panel, reason| {
                        panel.child(
                            crate::views::notice(crate::views::NoticeTone::Warning, reason, cx)
                                .id("report-regeneration-history-notice"),
                        )
                    })
                    .child(gpui_kit::component::input::Textarea::new(&input))
                    .child(row().gap_2()
                        .child(primary_button("confirm-regenerate-report", "Regenerate report")
                            .disabled(self.task_running(id))
                            .tooltip(crate::i18n::tr(regeneration_tooltip))
                            .on_click(cx.listener(move |a, _, _, cx| {
                                let style = preferences.read(cx).value().to_string();
                                a.regenerate_report(source_id, &style, cx);
                            })))
                        .child(quiet_button("cancel-regenerate-report", "Cancel")
                            .on_click(cx.listener(|a, _, _, cx| {
                                a.report_regeneration = None;
                                cx.notify();
                            }))))).into_any_element();
            }
        }
        let goal = self
            .store
            .task(id)
            .and_then(|t| t.research.as_ref())
            .map(|r| r.goal_id);
        let mut children = goal
            .map(|goal| self.store.research_children(goal))
            .unwrap_or_default();
        children.sort_by(|a, b| {
            let (Some(left), Some(right)) = (self.store.task(*a), self.store.task(*b)) else {
                return a.cmp(b);
            };
            crate::display_order::siblings_in_display_order(left, right)
        });
        let mut stages = col().gap_2();
        for (kind, name) in [
            (ResearchKind::Collect, "Gather evidence"),
            (ResearchKind::Analyze, "Analyze findings"),
            (ResearchKind::Advise, "Write report"),
        ] {
            let tasks: Vec<_> = children
                .iter()
                .filter(|id| {
                    self.store
                        .task(**id)
                        .is_some_and(|t| t.research.as_ref().is_some_and(|r| r.kind == kind))
                })
                .collect();
            if tasks.is_empty() {
                continue;
            }
            let completed = tasks
                .iter()
                .filter(|id| self.store.research_result_available_or_pending(***id))
                .count();
            stages = stages.child(
                row()
                    .justify_between()
                    .child(
                        row()
                            .gap_1()
                            .text_sm()
                            .child(
                                if completed != tasks.len()
                                    && ongoing
                                    && matches!(run.status.as_str(), "Running" | "Recovering")
                                    && run.research_kind == Some(kind)
                                {
                                    running_indicator(
                                        "research-stage-pulse",
                                        run_color(&run.status, cx),
                                    )
                                } else {
                                    div()
                                        .w(px(16.))
                                        .flex_shrink_0()
                                        .child(
                                            gpui_kit::component::Icon::new(
                                                if completed == tasks.len() {
                                                    assets::IconName::Check
                                                } else {
                                                    assets::IconName::Circle
                                                },
                                            )
                                            .size_4(),
                                        )
                                        .into_any_element()
                                },
                            )
                            .child(name),
                    )
                    .child(label(format!("{completed} / {} complete", tasks.len()), cx)),
            );
            // Only mounted in the active, non-result view below. Completed attempts
            // continue to open their report without an extra progress outline.
            let mut entries = col()
                .id(format!("stage-tasks-{}", kind.label()))
                .ml_2()
                .pl_3()
                .gap_0p5()
                .border_l_1()
                .border_color(rgb(colors.line));
            for task_id in tasks {
                let task_id = *task_id;
                let Some(task) = self.store.task(task_id) else {
                    continue;
                };
                use crate::execution_status::{ExecutionStatus, ExecutionStatusUi};
                let status = self.display_task_status(task_id);
                let result_run = (status.execution == ExecutionStatus::Done)
                    .then(|| self.store.research_result(task_id).map(|r| r.id))
                    .flatten();
                let current = task_id == run.task_id;
                let status_label = crate::i18n::tr_string(status.label());
                let row_label = format!("{} · {status_label}", task.title);
                let row_tooltip = format!("{}\n{}", task.title, status_label);
                entries = entries.child(
                    row()
                        .id(format!("progress-task-{task_id}"))
                        .min_w_0()
                        .gap_2()
                        .px_2()
                        .h(px(32.))
                        .rounded(px(crate::appearance::CONTROL_RADIUS))
                        .when(current, |d| d.bg(rgb(colors.accent_surface)))
                        .aria_label(crate::i18n::tr(row_label))
                        .tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(row_tooltip.clone())
                                .build(w, cx)
                        })
                        .child(
                            status
                                .execution
                                .icon_view(format!("progress-task-icon-{task_id}"), cx),
                        )
                        .child(
                            row_button(format!("progress-task-title-{task_id}"), "")
                                .flex_1()
                                .min_w_0()
                                .h(px(28.))
                                .px_1()
                                .accessibility_label(crate::i18n::tr(task.title.clone()))
                                .tooltip(crate::i18n::tr(if result_run.is_some() {
                                    "Open result"
                                } else {
                                    "Open task details"
                                }))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_sm()
                                        .text_left()
                                        .truncate()
                                        .text_color(rgb(colors.text))
                                        .child(selectable(task.title.clone())),
                                )
                                .child(
                                    div().flex_shrink_0().child(
                                        row()
                                            .gap_1()
                                            .child(label(
                                                if result_run.is_some() {
                                                    "View result"
                                                } else {
                                                    "Open task"
                                                },
                                                cx,
                                            ))
                                            .child(
                                                gpui_kit::component::Icon::new(
                                                    assets::IconName::ChevronRight,
                                                )
                                                .size_4(),
                                            ),
                                    ),
                                )
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    if let Some(run_id) = result_run {
                                        a.record_origin();
                                        a.show_task_result(run_id, cx);
                                    } else {
                                        a.open_task_detail_modal(task_id, w, cx);
                                    }
                                })),
                        )
                        .map(observed),
                );
            }
            stages = stages.child(entries.map(observed));
        }
        col()
            .id("run-content")
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .when(understanding_review, |d| d.min_h_0().overflow_y_scroll())
            .gap_1()
            .px_4()
            .py_2()
            .child(progress)
            .when(readable, |d| d.child(self.run_result_panel(run, cx)))
            .when(
                !readable && !(understanding_review && run.status == "Succeeded"),
                |d| {
                    d.child(
                        col()
                            .id("run-waiting")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pt_4()
                            .gap_3()
                            .border_t_1()
                            .border_color(rgb(colors.line))
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(selectable(headline)),
                            )
                            .child(label(queue_explanation.clone(), cx))
                            .when(run.status == "Running", |d| {
                                d.child(self.run_live_activity(run, cx))
                            })
                            .when(run.status == "Checking", |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            primary_button(
                                                "run-launch-rerun",
                                                "Rerun as new attempt",
                                            )
                                            .on_click(
                                                cx.listener(move |a, _, _, cx| {
                                                    let _ = a.resolve_launch_ambiguity(
                                                        attempt_id, true, cx,
                                                    );
                                                }),
                                            ),
                                        )
                                        .child(
                                            danger_button(
                                                "run-launch-failed",
                                                "Mark attempt failed",
                                            )
                                            .on_click(
                                                cx.listener(move |a, _, _, cx| {
                                                    let _ = a.resolve_launch_ambiguity(
                                                        attempt_id, false, cx,
                                                    );
                                                }),
                                            ),
                                        ),
                                )
                            })
                            .when(!ongoing && can_open && project_plan.is_none(), |d| {
                                d.child(
                                    primary_button("run-resolve-task", "Open task & resolve")
                                        .self_start()
                                        .on_click(cx.listener(move |a, _, w, cx| {
                                            a.open_task_detail_modal(id, w, cx);
                                        })),
                                )
                            })
                            .when(ongoing, |d| d.child(stages))
                            .when(ongoing, |d| {
                                d.child(label(
                                    "You can keep working elsewhere while this task runs.",
                                    cx,
                                ))
                            })
                            .map(observed),
                    )
                },
            )
            .map(observed)
    }
}

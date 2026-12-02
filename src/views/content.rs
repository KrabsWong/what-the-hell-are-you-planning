use super::*;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct CachedTaskRow {
    id: u64,
    identifier: String,
    title: String,
    stage: Stage,
    has_parent: bool,
    archived: bool,
    child_count: usize,
    done_count: usize,
    due_label: String,
    due_overdue: bool,
    created_label: String,
}

#[derive(Clone)]
pub(crate) enum CachedCollectionRow {
    Task(CachedTaskRow),
    Topic(Option<u64>, String, usize),
    Project(u64, String, usize),
}

pub(crate) struct CollectionRowsCache {
    epoch: u64,
    batch_key: Option<(usize, usize, usize)>,
    scope: Scope,
    all_status: AllStatus,
    query: String,
    show_done: bool,
    collapsed: Vec<u64>,
    task_count: usize,
    rows: Arc<Vec<CachedCollectionRow>>,
}

impl TaskApp {
    pub(crate) fn main_content(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.task_result_context().is_some() {
            return self.runs(cx);
        }
        if let Some(id) = self.selected() {
            self.detail(id, cx)
        } else {
            match self.scope() {
                Scope::Topic(id) => self.topic_view(id, cx),
                Scope::Recovery => self.recovery_view(cx),
                Scope::Research => self.research_view(cx),
                Scope::Automations => self.automations(cx),
                Scope::AutomationRuns => self.automation_results(cx),
                Scope::Settings => self.model_settings(cx),
                _ => self.collection(cx),
            }
        }
    }
    fn cached_collection_rows(&self) -> (usize, Arc<Vec<CachedCollectionRow>>) {
        let epoch = self.store.dirty_epoch();
        let batch_key = self
            .todo_batch
            .as_ref()
            .map(|b| (b.items.len(), b.completed, b.failed_items.len()));
        let scope = self.scope().clone();
        let all_status = self.all_status;
        let query = self.query();
        let show_done = self.show_done;
        if let Some(cached) = self.collection_cache.borrow().as_ref()
            && cached.epoch == epoch
            && cached.batch_key == batch_key
            && cached.scope == scope
            && cached.all_status == all_status
            && cached.query == query
            && cached.show_done == show_done
            && cached.collapsed == self.collapsed
        {
            return (cached.task_count, cached.rows.clone());
        }

        let tasks = self.visible_tasks();
        let task_count = tasks.len();
        let ordered = self.order_visible_tasks(&tasks);
        let grouped = !matches!(scope, Scope::Project(_));
        let mut topic_counts: HashMap<Option<u64>, usize> = HashMap::new();
        let mut project_counts: HashMap<u64, usize> = HashMap::new();
        for t in &tasks {
            if !grouped && t.parent_id.is_none() {
                let tid = self.store.task_topic(t.id).map(|topic| topic.id);
                *topic_counts.entry(tid).or_insert(0) += 1;
            }
            if grouped {
                *project_counts.entry(t.project_id).or_insert(0) += 1;
            }
        }
        let mut child_stats: HashMap<u64, (usize, usize)> = HashMap::new();
        for c in self.store.tasks() {
            if let Some(pid) = c.parent_id
                && !c.archived
            {
                let entry = child_stats.entry(pid).or_insert((0, 0));
                entry.0 += 1;
                if self.display_task_status(c.id).phase == Stage::Done {
                    entry.1 += 1;
                }
            }
        }
        let today = chrono::Local::now().date_naive().to_string();
        let mut rows = Vec::with_capacity(ordered.len() + 8);
        let mut last_project = None;
        let mut last_topic = None;
        for task in ordered {
            if !grouped {
                let topic = self.store.task_topic(task.id);
                let topic_id = topic.map(|t| t.id);
                if last_topic != Some(topic_id) {
                    let count = topic_counts.get(&topic_id).copied().unwrap_or(0);
                    rows.push(CachedCollectionRow::Topic(
                        topic_id,
                        topic
                            .map(|t| t.display_name())
                            .unwrap_or_else(|| "Unassigned topic".into()),
                        count,
                    ));
                    last_topic = Some(topic_id);
                }
            }
            if grouped && last_project != Some(task.project_id) {
                let name = self
                    .store
                    .projects()
                    .iter()
                    .find(|p| p.id == task.project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Unassigned project".into());
                let count = project_counts.get(&task.project_id).copied().unwrap_or(0);
                rows.push(CachedCollectionRow::Project(task.project_id, name, count));
                last_project = Some(task.project_id);
            }
            let (child_count, done_count) = child_stats.get(&task.id).copied().unwrap_or((0, 0));
            let due_overdue =
                !task.due_date.is_empty() && task.due_date.as_str() < today.as_str();
            let due_label = if task.due_date.is_empty() {
                String::new()
            } else {
                task.due_date[5..].to_string()
            };
            let created_label = if task.created_at.is_empty() {
                "Not recorded".to_string()
            } else {
                crate::time_display::timestamp(&task.created_at)
            };
            rows.push(CachedCollectionRow::Task(CachedTaskRow {
                id: task.id,
                identifier: self.store.identifier(&task),
                title: task.title,
                stage: task.stage,
                has_parent: task.parent_id.is_some(),
                archived: self.store.task_is_archived(task.id),
                child_count,
                done_count,
                due_label,
                due_overdue,
                created_label,
            }));
        }
        let rows = Arc::new(rows);
        *self.collection_cache.borrow_mut() = Some(CollectionRowsCache {
            epoch,
            batch_key,
            scope,
            all_status,
            query,
            show_done,
            collapsed: self.collapsed.clone(),
            task_count,
            rows: rows.clone(),
        });
        (task_count, rows)
    }

    fn collection(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (task_count, rows) = self.cached_collection_rows();
        let mut main = col()
            .size_full()
            .child(self.toolbar(task_count, cx))
            .child(
                row()
                    .px_6()
                    .pb_4()
                    .gap_3()
                    .when(self.scope() == Scope::All, |d| {
                        d.child(self.all_status_control(cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search).id("task-search")),
                    )
                    .child(
                        tool_icon("display", assets::IconName::Settings2, "Display options")
                            .selected(self.show_display)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_display = !this.show_display;
                                cx.notify();
                            })),
                    ),
            );
        if self.scope() == Scope::Archive {
            main = main.child(self.topic_directory(None, cx));
        }
        if let Scope::Project(id) = self.scope() {
            let pending = self
                .store
                .research_requests()
                .iter()
                .filter(|r| {
                    r.project_id == id
                        && r.goal_ids.is_empty()
                        && !self.store.request_is_archived(r)
                })
                .count();
            if pending > 0 {
                main = main.child(
                    row()
                        .px_6()
                        .pb_2()
                        .child(label(
                            format!("{pending} saved requests awaiting a plan"),
                            cx,
                        ))
                        .child(button("saved-requests", "Open requests").on_click(
                            cx.listener(|a, _, w, cx| a.navigate(Scope::Research, w, cx)),
                        )),
                );
            }
            main = main.child(self.todo_batch_bar(Some(id), cx));
        }
        if self.query().ends_with("status:") || self.query().ends_with("stage:") {
            main = main.child(
                row()
                    .px_6()
                    .pb_3()
                    .children(Stage::ALL.into_iter().map(|stage| {
                        button(
                            format!("suggest-{}", stage.key()),
                            crate::i18n::tr(stage.label()),
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let q = format!("{}{}", this.query(), stage.key());
                            this.search.update(cx, |s, cx| s.set_value(q, w, cx));
                        }))
                    })),
            );
        }
        if self.show_display {
            main = main.child(
                row()
                    .px_6()
                    .pb_4()
                    .gap_5()
                    .when(self.scope() != Scope::All, |d| {
                        d.child(
                            Switch::new("show-done")
                                .label(crate::i18n::tr("Show completed"))
                                .checked(self.show_done)
                                .on_click(cx.listener(|this, v, _, cx| {
                                    this.show_done = *v;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Switch::new("compact")
                            .label(crate::i18n::tr("Compact rows"))
                            .checked(self.compact)
                            .on_click(cx.listener(|this, v, _, cx| {
                                this.compact = *v;
                                cx.notify();
                            })),
                    ),
            );
        }
        if task_count == 0 {
            return main
                .child(
                    col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .child(div().text_xl().child(selectable("No tasks here")))
                        .child(muted("Try another filter, or create your first task.", cx))
                        .child(
                            button("clear-filters", "Reset filters").on_click(cx.listener(
                                |this, _, w, cx| {
                                    this.search.update(cx, |s, cx| s.set_value("", w, cx));
                                    this.show_done = true;
                                    if this.scope() == Scope::All {
                                        this.all_status = AllStatus::All;
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                )
                .into_any_element();
        }
        let row_height = if self.scope() == Scope::Archive {
            72.
        } else if self.compact {
            32.
        } else {
            38.
        };
        let archive = self.scope() == Scope::Archive;
        main.child(
            div().id("collection-table-scroll").flex_1().min_h_0().min_w_0()
                .overflow_x_scroll().restrict_scroll_to_axis()
                .child(col().w_full().min_w(px(if archive { 0. } else { 1100. })).h_full().child(
            row()
                .px_6()
                .pb_2()
                .gap_3()
                .text_xs()
                .text_color(rgb(colors.muted))
                .child(div().w(px(if archive { 96. } else { 112. })).flex_shrink_0().child(selectable("ID")))
                .child(div().flex_1().min_w_0().child(selectable("TASK")))
                .child(div().w(px(128.)).flex_shrink_0().child(selectable("STATUS")))
                .when(archive, |d| d.child(div().w(px(176.)).flex_shrink_0()))
                .when(!archive, |d| d
                    .child(div().w_16().flex_shrink_0().child(selectable("DUE")))
                    .child(div().w(px(156.)).flex_shrink_0().child(selectable("CREATED")))),
        )
        .child(
            uniform_list(
                "task-list",
                rows.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|i| match &rows[i] {
                            CachedCollectionRow::Task(task) => this.task_row(task, row_height, cx),
                            CachedCollectionRow::Topic(id, name, count) => {
                                let id = *id;
                                let key = id.map(|id| id.to_string()).unwrap_or_else(|| "unassigned".into());
                                row_button(format!("collection-topic-{key}"), "")
                                    .h(px(row_height)).w_full().px_6().rounded(px(CONTROL_RADIUS))
                                    .bg(rgb(palette(cx).side))
                                    .tooltip(crate::i18n::tr(name.clone()))
                                    .accessibility_label(crate::i18n::tr(format!("{name} · {count} goals · Open topic")))
                                    .child(row().w_full().min_w_0().gap_3()
                                        .child(gpui_kit::component::Icon::new(assets::IconName::Folder).size_4().flex_shrink_0())
                                        .child(single_line_text(format!("collection-topic-title-{key}"), name.clone()).flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD))
                                        .child(label(format!("{count} goals"), cx).flex_shrink_0())
                                        .child(gpui_kit::component::Icon::new(assets::IconName::ChevronRight).size_4().flex_shrink_0()))
                                    .on_click(cx.listener(move |a, _, w, cx| {
                                        if let Some(id) = id {
                                            let is_archive = a.scope() == Scope::Archive;
                                            if let Some(goal_id) = a
                                                .store
                                                .tasks()
                                                .iter()
                                                .find(|t| {
                                                    t.parent_id.is_none()
                                                        && t.topic_id == Some(id)
                                                        && t.archived == is_archive
                                                })
                                                .map(|t| t.id)
                                            {
                                                a.request_task_result_first(goal_id, w, cx);
                                            } else {
                                                a.request_scope(Scope::Topic(id), w, cx);
                                            }
                                        }
                                    })).into_any_element()
                            }
                            CachedCollectionRow::Project(id, name, count) => {
                                let id = *id;
                                row_button(format!("collection-project-{id}"), "")
                                    .h(px(row_height))
                                    .w_full()
                                    .px_6()
                                    .rounded(px(CONTROL_RADIUS))
                                    .bg(rgb(palette(cx).side))
                                    .accessibility_label(crate::i18n::tr(format!("Open project {name}")))
                                    .child(
                                        row()
                                            .w_full()
                                            .min_w_0()
                                            .gap_2()
                                            .child(
                                                gpui_kit::component::Icon::new(
                                                    assets::IconName::Folder,
                                                )
                                                .size_4(),
                                            )
                                            .child(
                                                single_line_text(
                                                    format!("collection-project-title-{id}"),
                                                    name.clone(),
                                                )
                                                .font_weight(FontWeight::SEMIBOLD),
                                            )
                                            .child(label(format!("{count} goals"), cx)),
                                    )
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        this.open_collection_project(id, w, cx)
                                    }))
                                    .into_any_element()
                            }
                        })
                        .map(|item| div().py(px(2.)).child(item).into_any_element())
                        .collect()
                }),
            )
            .track_scroll(&self.navigation.task_list_scroll)
            .h_full()
            .flex_1(),
        )
        ).map(observed))
        .into_any_element()
    }
    pub fn ordered_visible_tasks(&self) -> Vec<Task> {
        self.order_visible_tasks(&self.visible_tasks())
    }
    fn order_visible_tasks(&self, tasks: &[Task]) -> Vec<Task> {
        let ids: Vec<_> = tasks.iter().map(|t| t.id).collect();
        let mut ordered = vec![];
        for t in tasks
            .iter()
            .filter(|t| t.parent_id.is_none() || !ids.contains(&t.parent_id.unwrap()))
        {
            ordered.push(t.clone());
            if !self.collapsed.contains(&t.id) {
                append_children(tasks, t.id, &self.collapsed, &mut ordered);
            }
        }
        if !matches!(self.scope(), Scope::Project(_)) {
            ordered.sort_by_key(|t| crate::display_order::newest_id(t.project_id));
        }
        ordered
    }
    fn task_row(&self, t: &CachedTaskRow, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let id = t.id;
        let archived = t.archived;
        let status = self.display_task_status(id);
        let full_status_label = crate::i18n::tr_string(status.label());
        let status_label = status
            .display_label
            .clone()
            .unwrap_or_else(|| crate::i18n::tr_string(status.execution.label()));
        let child_count = t.child_count;
        let done = t.done_count;
        row()
            .id(format!("task-row-{id}"))
            .w_full()
            .h(px(height))
            .px_6()
            .gap_3()
            .cursor_pointer()
            .hover(|d| d.bg(rgb(colors.hover)).rounded(px(CONTROL_RADIUS)))
            .on_click(cx.listener(move |this, _, w, cx| this.request_task_result_first(id, w, cx)))
            .child(
                div()
                    .w(px(if archived { 96. } else { 112. }))
                    .flex_shrink_0()
                    .id(format!("task-id-{id}"))
                    .text_xs()
                    .text_color(rgb(colors.muted))
                    .child(t.identifier.clone()),
            )
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .when(archived, |d| d.flex_col().items_start().gap_1())
                    .when(t.has_parent, |d| d.pl_5())
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .when(archived, |d| d.w_full())
                            .id(format!("task-title-container-{id}"))
                            .child(
                                single_line_text(format!("task-title-{id}"), t.title.clone())
                                    .when(matches!(t.stage, Stage::Done | Stage::Cancelled), |d| {
                                        d.text_color(rgb(colors.muted))
                                    })
                                    .when(child_count > 0, |d| d.font_weight(FontWeight::MEDIUM)),
                            )
                            .map(observed),
                    )
                    .when(child_count > 0, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.muted))
                                .flex_shrink_0()
                                .child(format!("{done}/{child_count} steps")),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(128.))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(status.execution.color(cx)))
                    .id(format!("task-status-{id}"))
                    .aria_label(crate::i18n::tr(full_status_label.clone()))
                    .tooltip(move |window, cx| {
                        component::tooltip::Tooltip::new(full_status_label.clone())
                            .build(window, cx)
                    })
                    .child(status_label)
                    .map(observed),
            )
            .when(archived, |d| {
                d.child(
                    quiet_button(format!("restore-archived-{id}"), "Restore")
                        .icon(assets::IconName::RotateCw)
                        .h(px(28.))
                        .px_2()
                        .flex_shrink_0()
                        .tooltip(crate::i18n::tr(
                            "Restore this archived research and its retained results",
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.restore_archived(id, cx);
                        })),
                )
                .child(
                    danger_button(format!("delete-archived-{id}"), "Delete…")
                        .h(px(28.))
                        .px_2()
                        .flex_shrink_0()
                        .tooltip(crate::i18n::tr(
                            "Permanently delete this archived research and its saved history",
                        ))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            this.request_delete_archived(
                                crate::archive_app::ArchiveTarget::Task(id),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .when(!archived, |d| {
                d.child(
                    div()
                        .w_16()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(if t.due_overdue {
                            colors.danger
                        } else {
                            colors.muted
                        }))
                        .child(t.due_label.clone()),
                )
            })
            .when(!archived, |d| {
                d.child(
                    div()
                        .id(format!("task-created-{id}"))
                        .w(px(156.))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(colors.muted))
                        .cursor_default()
                        .child(
                            div()
                                .w_full()
                                .whitespace_nowrap()
                                .text_xs()
                                .child(t.created_label.clone()),
                        ),
                )
            })
            .map(observed)
            .map(|element| self.task_context(element, id, cx))
            .into_any_element()
    }
    fn task_context(&self, element: AnyElement, id: u64, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity().downgrade();
        div()
            .id(format!("task-context-{id}"))
            .child(element)
            .context_menu(move |mut menu, _, cx| {
                let Some(app) = entity.upgrade() else {
                    return menu;
                };
                let (archived, automation_owned, is_goal, allowed_stages) =
                    app.read_with(cx, |this, _| {
                        let archived = this.store.task_is_archived(id);
                        let task = this.store.task(id);
                        let automation_owned =
                            task.is_some_and(|task| task.automation_id.is_some());
                        let is_goal = task.is_some_and(|task| {
                            task.research.as_ref().is_some_and(|research| {
                                research.kind == crate::research::ResearchKind::Goal
                            })
                        });
                        let allowed_stages = if archived {
                            Vec::new()
                        } else {
                            Stage::ALL
                                .into_iter()
                                .filter(|stage| {
                                    this.store
                                        .validate_manual_transition(
                                            id,
                                            *stage,
                                            this.todo_batch.as_ref(),
                                        )
                                        .is_ok()
                                })
                                .collect::<Vec<_>>()
                        };
                        (archived, automation_owned, is_goal, allowed_stages)
                    });
                let target = entity.clone();
                menu = menu.item(PopupMenuItem::new(crate::i18n::tr("Open task")).on_click(
                    move |_, w, cx| {
                        let _ = target.update(cx, |this, cx| this.request_task(id, false, w, cx));
                    },
                ));
                if !archived {
                    let target = entity.clone();
                    menu = menu.item(PopupMenuItem::new(crate::i18n::tr("Edit task")).on_click(
                        move |_, w, cx| {
                            let _ = target.update(cx, |this, cx| this.begin_draft(id, w, cx));
                        },
                    ));
                    menu = menu.separator();
                    for stage in allowed_stages.iter().copied() {
                        let target = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(crate::i18n::tr(format!(
                                "{}{}",
                                if stage == Stage::InProgress {
                                    "Submit to "
                                } else {
                                    "Move to "
                                },
                                crate::workflow::phase_label(stage)
                            )))
                            .on_click(move |_, _, cx| {
                                let _ =
                                    target.update(cx, |this, cx| this.change_stage(id, stage, cx));
                            }),
                        );
                    }
                    let target = entity.clone();
                    if !automation_owned {
                        menu = menu.separator().item(
                            PopupMenuItem::new(crate::i18n::tr(if is_goal {
                                "Archive goal"
                            } else {
                                "Archive task"
                            }))
                            .on_click(move |_, w, cx| {
                                let _ = target.update(cx, |this, cx| this.archive_task(id, w, cx));
                            }),
                        );
                    }
                }
                menu
            })
            .into_any_element()
    }
    pub(crate) fn detail(&self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(t) = self.store.task(id) else {
            return col().child(selectable("Task not found")).into_any_element();
        };
        let t = t.clone();
        let is_goal = t
            .research
            .as_ref()
            .is_some_and(|r| r.kind == crate::research::ResearchKind::Goal);
        let version_history_count = self.previous_version_entries(id).len();
        let show_version_history = version_history_count > 0
            && (version_history_count > 1 || !self.store.research_result_available_or_pending(id));
        let result_target = if self.store.task_is_archived(id) {
            crate::archive_presentation::result_target(&self.store, id, is_goal)
        } else if is_goal {
            self.store
                .research_children(id)
                .into_iter()
                .rev()
                .find(|child| self.store.research_result_available_or_pending(*child))
        } else {
            self.store
                .research_result_available_or_pending(id)
                .then_some(id)
        };
        let result_is_report = result_target
            .and_then(|target| self.store.task(target))
            .and_then(|task| task.research.as_ref())
            .is_some_and(|r| r.kind == crate::research::ResearchKind::Advise);
        let result_evidence_gap = result_target
            .and_then(|target| self.store.research_result(target))
            .is_some_and(|run| {
                crate::result_presentation::present_run(&self.store, run)
                    .notice
                    .is_some()
            });
        let kind_label = t
            .research
            .as_ref()
            .map(|r| match r.kind {
                crate::research::ResearchKind::Goal => "Research goal",
                crate::research::ResearchKind::Collect => "Evidence",
                crate::research::ResearchKind::Analyze => "Analysis",
                crate::research::ResearchKind::Advise => "Final report",
            })
            .unwrap_or("Task");
        let navigation = self.store.task_navigation(id);
        let previous_enabled = navigation.previous.resolved(&self.store).is_some();
        let next_enabled = navigation.next.resolved(&self.store).is_some();
        let previous = navigation.previous.clone();
        let next = navigation.next.clone();
        let overview = navigation.overview.clone();
        let task_menu_entity = cx.entity().downgrade();
        let editing_disabled = self.store.task_is_archived(id) || self.task_running(id);
        let archived = self.store.task_is_archived(id);
        // Automation-owned steps belong to their automation; they must not be
        // archived individually from the Research task surface.
        let automation_owned = t.automation_id.is_some();
        let header_status = self.display_task_status(id);
        let show_header_status = header_status.execution.shows_dot();
        let goal_topic = is_goal
            .then(|| self.store.task_topic(id).cloned())
            .flatten()
            .filter(|_| !automation_owned);
        let replan_source_link = goal_topic.as_ref().and_then(|topic| {
            topic.replanned_from.map(|source| {
                let text = self
                    .store
                    .topics()
                    .iter()
                    .find(|t| t.id == source)
                    .map(|t| format!("From {} · Open original topic", t.display_name()))
                    .unwrap_or_else(|| "Original topic unavailable".into());
                let target_goal = self
                    .store
                    .tasks()
                    .iter()
                    .find(|t| t.parent_id.is_none() && t.topic_id == Some(source))
                    .map(|t| t.id);
                (source, text, target_goal)
            })
        });
        let metadata = row()
            .gap_2()
            .items_center()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .when(show_header_status, |d| {
                let status = header_status.clone();
                let tooltip_text = format!("{} — {}", status.label(), status.reason);
                d.child(
                    div()
                        .id("task-execution-status")
                        .role(Role::Label)
                        .aria_label(crate::i18n::tr(status.label()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tooltip_text.clone())
                                .build(window, cx)
                        })
                        .child(
                            status
                                .execution
                                .icon_view(format!("task-status-icon-{id}"), cx),
                        )
                        .map(observed),
                )
            })
            .when(
                goal_topic
                    .as_ref()
                    .is_some_and(|topic| topic.replanned_from.is_some()),
                |d| d.child(crate::topic_views::topic_copy_tag("goal-copy-tag", cx)),
            )
            .child(
                row().gap_2().items_center().child(
                    div()
                        .id("task-kind-badge")
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded(px(4.))
                        .bg(rgb(colors.tag_surface))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.tag_text))
                        .child(selectable(kind_label))
                        .map(observed),
                ),
            )
            .when(result_evidence_gap, |d| {
                d.child(evidence_gap_tag(
                    "task-evidence-gap",
                    crate::i18n::tr_result_gap_summary(),
                    cx,
                ))
            });
        let mut head = row()
            .min_h(px(44.))
            .py_2()
            .px_6()
            .border_b_1()
            .border_color(rgb(colors.line))
            .items_center()
            .justify_between()
            .child(metadata);
        let in_modal = self.task_detail_modal == Some(id);
        let menu_topic = goal_topic.as_ref().map(|topic| (topic.id, topic.project_id));
        let can_replan = menu_topic
            .is_some_and(|(topic_id, _)| self.store.can_replan_topic(topic_id));
        let regenerate_request = menu_topic.and_then(|(topic_id, _)| {
            self.store
                .research_requests()
                .iter()
                .find(|r| r.topic_id == Some(topic_id) && self.store.can_regenerate_request_plan(r.id))
                .map(|r| r.id)
        });
        let plan_running = menu_topic.is_some_and(|(topic_id, _)| {
            self.store
                .research_requests()
                .iter()
                .filter(|r| r.topic_id == Some(topic_id))
                .any(|r| {
                    r.planning_run_id.is_some_and(|rid| {
                        self.store.runs().iter().any(|run| {
                            run.id == rid
                                && matches!(run.status.as_str(), "Queued" | "Running" | "Cancelling")
                        })
                    })
                })
        });
        if !in_modal {
            head = head.child(
                row()
                    .gap_2()
                    .items_center()
                    .flex_shrink_0()
                    .when(archived, |d| d.child(
                        button(format!("restore-archived-{id}"), "Restore")
                            .icon(assets::IconName::RotateCw)
                            .h(px(28.)).px_2().text_sm()
                            .tooltip(crate::i18n::tr("Restore this archived research and its retained results"))
                            .on_click(cx.listener(move |a, _, _, cx| a.restore_archived(id, cx))),
                    ))
                    .when_some(result_target, |d, target| {
                        d.child(
                            primary_button(
                                if is_goal {
                                    "research-task-result"
                                } else {
                                    "task-view-result"
                                },
                                if result_is_report {
                                    "View final report"
                                } else {
                                    "View latest result"
                                },
                            )
                            .h(px(28.)).px_2().text_sm()
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.task_detail_modal = None;
                                    this.record_origin();
                                    this.view_task_result(target, cx)
                                }),
                            ),
                        )
                    })
                    .when(result_target.is_some() || is_goal, |d| d.child(
                        div().w(px(1.)).h_4().mx_2().flex_shrink_0().bg(rgb(colors.border_strong)),
                    ))
                    .when_some(overview, |d, overview| {
                        d.child(
                            quiet_button("period-overview", "Overview")
                                .h(px(28.)).px_2().text_sm()
                                .tooltip(crate::i18n::tr(overview.tooltip.clone()))
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    a.open_task_neighbor(&overview, false, w, cx);
                                })),
                        )
                    })
                    .child(tool_icon("previous-task", assets::IconName::ArrowUp, "Previous task")
                        .h(px(28.)).w(px(28.))
                        .disabled(!previous_enabled)
                        .tooltip(crate::i18n::tr(previous.tooltip.clone()))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.open_task_neighbor(&previous, false, w, cx);
                        })))
                    .child(tool_icon("next-task", assets::IconName::ArrowDown, "Next task")
                        .h(px(28.)).w(px(28.))
                        .disabled(!next_enabled)
                        .tooltip(crate::i18n::tr(next.tooltip.clone()))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.open_task_neighbor(&next, false, w, cx);
                        })))
                    .child(div().w(px(1.)).h_4().mx_2().flex_shrink_0().bg(rgb(colors.border_strong)))
                    .child(
                        tool_icon(
                            "task-actions-menu",
                            assets::IconName::Ellipsis,
                            "More task actions",
                        )
                        .h(px(28.)).w(px(28.))
                        .dropdown_menu_with_anchor(
                            Anchor::TopRight,
                            move |mut menu, _, _| {
                                let edit = task_menu_entity.clone();
                                let archive = task_menu_entity.clone();
                                let versions = task_menu_entity.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(crate::i18n::tr("Edit task"))
                                        .icon(assets::IconName::Pencil)
                                        .disabled(editing_disabled)
                                        .on_click(move |_, w, cx| {
                                            let _ = edit.update(cx, |a, cx| {
                                                a.task_detail_modal = None;
                                                a.begin_draft(id, w, cx)
                                            });
                                        }),
                                );
                                if show_version_history {
                                    menu = menu.item(
                                        PopupMenuItem::new(crate::i18n::tr("Version history"))
                                            .icon(assets::IconName::Clock)
                                            .on_click(move |_, w, cx| {
                                                let _ = versions.update(cx, |a, cx| {
                                                    a.open_previous_versions(id, w, cx);
                                                });
                                            }),
                                    );
                                }
                                if let Some((topic_id, topic_project)) = menu_topic {
                                    let rename = task_menu_entity.clone();
                                    let moving = task_menu_entity.clone();
                                    let replan = task_menu_entity.clone();
                                    menu = menu.separator();
                                    if can_replan {
                                        menu = menu.item(
                                            PopupMenuItem::new(crate::i18n::tr("Replan"))
                                                .icon(assets::IconName::RefreshCw)
                                                .on_click(move |_, w, cx| {
                                                    let _ = replan.update(cx, |a, cx| {
                                                        a.open_topic_replan(topic_id, w, cx);
                                                    });
                                                }),
                                        );
                                    } else if let Some(req_id) = regenerate_request {
                                        let regen = task_menu_entity.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(crate::i18n::tr("Regenerate"))
                                                .icon(assets::IconName::RefreshCw)
                                                .disabled(plan_running)
                                                .on_click(move |_, _, cx| {
                                                    let _ = regen.update(cx, |a, cx| {
                                                        a.task_detail_modal = None;
                                                        a.retry_research_request(req_id, cx);
                                                    });
                                                }),
                                        );
                                    }
                                    menu = menu
                                        .item(
                                            PopupMenuItem::new(crate::i18n::tr("Rename topic"))
                                                .icon(assets::IconName::Pencil)
                                                .on_click(move |_, w, cx| {
                                                    let _ = rename.update(cx, |a, cx| {
                                                        a.open_topic_editor(
                                                            topic_project,
                                                            Some(topic_id),
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new(crate::i18n::tr("Move to project…"))
                                                .icon(assets::IconName::Folder)
                                                .disabled(editing_disabled)
                                                .on_click(move |_, w, cx| {
                                                    let _ = moving.update(cx, |a, cx| {
                                                        a.request_topic_move(topic_id, w, cx);
                                                    });
                                                }),
                                        );
                                }
                                if !automation_owned {
                                    menu = menu.separator().item(
                                        PopupMenuItem::new(crate::i18n::tr(match (archived, is_goal) {
                                            (true, true) => "Restore goal",
                                            (true, false) => "Restore task",
                                            (false, true) => "Archive goal",
                                            (false, false) => "Archive task",
                                        }))
                                        .icon(assets::IconName::Archive)
                                        .on_click(move |_, w, cx| {
                                            let _ = archive.update(cx, |a, cx| {
                                                if a.store.task_is_archived(id) {
                                                    a.restore_archived(id, cx);
                                                } else {
                                                    a.archive_task(id, w, cx);
                                                }
                                            });
                                        }),
                                    );
                                }
                                menu
                            },
                        ),
                    ),
            );
        }
        let mut children: Vec<_> = self
            .store
            .tasks()
            .iter()
            .filter(|c| c.parent_id == Some(id) && !c.archived)
            .cloned()
            .collect();
        children.sort_by(crate::display_order::siblings_in_display_order);
        let show_children = is_goal || t.research.is_none() || !children.is_empty();
        let mut body = col()
            .flex_shrink_0()
            .min_w_0()
            .w_full()
            .gap_3()
            .px_6()
            .py_4()
            .when_some(replan_source_link, |d, (source, text, target_goal)| {
                d.child(
                    row().child(
                        link_button("goal-replan-source", text)
                            .disabled(target_goal.is_none() && !self.store.topics().iter().any(|t| t.id == source))
                            .on_click(cx.listener(move |a, _, w, cx| {
                                if let Some(goal_id) = target_goal {
                                    a.request_task_result_first(goal_id, w, cx);
                                } else {
                                    a.navigate(Scope::Topic(source), w, cx);
                                }
                            })),
                    ),
                )
            })
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(relative(1.3))
                    .child(selectable(t.title.clone())),
            )
            .child(
                div()
                    .text_color(rgb(colors.secondary))
                    .line_height(relative(1.7))
                    .child(selectable(if t.description.is_empty() {
                        "Add a description to give this task more context.".into()
                    } else {
                        crate::time_display::original_request(
                            &t.description,
                            self.store
                                .research_requests()
                                .iter()
                                .find(|r| r.goal_ids.contains(&id)),
                        )
                    })),
            )
            .when(is_goal && t.parent_id.is_none(), |d| {
                let project_id = t.project_id;
                let project_name = self
                    .store
                    .projects()
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                d.child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(label("Topic project", cx))
                        .child(
                            quiet_button(format!("property-Topic project"), project_name.clone())
                                .px_2()
                                .h(px(28.))
                                .max_w(px(240.))
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.accent))
                                .tooltip(crate::i18n::tr(format!(
                                    "Change topic project: {project_name}"
                                )))
                                .dropdown_caret(true)
                                .disabled(self.store.task_is_archived(id) || self.task_running(id))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    if let Some(topic) =
                                        this.store.task_topic(id).map(|topic| topic.id)
                                    {
                                        this.request_topic_move(topic, w, cx);
                                    }
                                })),
                        ),
                )
            })
            .when(is_goal, |d| d.child(self.request_brief_view(id, cx)))
            .child(self.materials_panel(id, cx))
            .when(t.research.is_some(), |d| {
                d.child(self.research_task_panel(id, cx))
            })
            .when(show_children, |d| {
                d.child(
                    row()
                        .id("task-children-heading")
                        .mt_4()
                        .justify_between()
                        .child(muted(
                            if is_goal {
                                "Research steps"
                            } else {
                                "Subtasks"
                            },
                            cx,
                        ))
                        .map(observed),
                )
            });
        let mut subtask_list = col().gap_1();
        for child in children {
            let cid = child.id;
            let child_archived = self.store.task_is_archived(cid);
            let (needs_refresh, refresh_label) = if child_archived {
                (
                    crate::archive_presentation::retained_result(&self.store, cid).is_some()
                        && crate::archive_presentation::validated_history_result(&self.store, cid)
                            .is_none(),
                    "Retained attempt · not validated",
                )
            } else {
                (
                    child.research.is_some()
                        && self
                            .store
                            .runs()
                            .iter()
                            .any(|r| r.task_id == cid && r.status == "Succeeded")
                        && !self.store.research_result_available_or_pending(cid),
                    "Needs refresh",
                )
            };
            let title = format!("{} · {}", self.task_location_label(&child), child.title);
            let hint = self
                .store
                .step_block_reason(cid)
                .map(|reason| format!("{title}\n{reason}"))
                .unwrap_or_else(|| title.clone())
                .chars()
                .collect::<Vec<_>>()
                .chunks(36)
                .map(|chunk| chunk.iter().collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            subtask_list = subtask_list.child(
                row_button(format!("subtask-{cid}"), "")
                    .w_full()
                    .h_8()
                    .px_2()
                    .tooltip(crate::i18n::tr(hint))
                    .accessibility_label(crate::i18n::tr(title.clone()))
                    .on_click(cx.listener(move |this, _, w, cx| this.open_task(cid, w, cx)))
                    .child(
                        row()
                            .w_full()
                            .min_w_0()
                            .child(task_state_icon(
                                &self.store,
                                &child,
                                self.todo_batch.as_ref(),
                                cx,
                            ))
                            .child(single_line_text(format!("subtask-title-{cid}"), title))
                            .when(needs_refresh, |d| {
                                d.child(
                                    chip(refresh_label, colors.accent, cx)
                                        .id(format!("subtask-refresh-{cid}"))
                                        .aria_label(crate::i18n::tr(refresh_label))
                                        .map(observed),
                                )
                            })
                            .child(
                                div().flex_shrink_0().child(
                                    row().gap_1().child(label("Open", cx)).child(
                                        gpui_kit::component::Icon::new(
                                            assets::IconName::ChevronRight,
                                        )
                                        .size_4(),
                                    ),
                                ),
                            ),
                    ),
            );
        }
        body = body.when(show_children, |d| d.child(subtask_list));
        let mut properties = col()
            .id("detail-properties")
            .w_full()
            .min_w_0()
            .px_6()
            .pb_4()
            .gap_2();
        let archived = self.store.task_is_archived(id);
        let has_result = t
            .research
            .as_ref()
            .is_some_and(|r| r.kind != crate::research::ResearchKind::Goal)
            && if archived {
                crate::archive_presentation::validated_history_result(&self.store, id).is_some()
                    || crate::archive_presentation::pending_history_result(&self.store, id)
                        .is_some()
            } else {
                self.store.research_result_available_or_pending(id)
            };
        let retained_invalid = archived
            && !has_result
            && crate::archive_presentation::pending_history_result(&self.store, id).is_none()
            && crate::archive_presentation::retained_result(&self.store, id).is_some()
            && t.research
                .as_ref()
                .is_some_and(|r| r.kind != crate::research::ResearchKind::Goal);
        let previously_completed = t.stage == Stage::Done
            || self
                .store
                .runs()
                .iter()
                .any(|run| run.task_id == id && run.status == "Succeeded");
        let needs_refresh = !archived
            && previously_completed
            && !has_result
            && t.research
                .as_ref()
                .is_some_and(|r| r.kind != crate::research::ResearchKind::Goal);
        if needs_refresh && !self.task_running(id) {
            properties = properties.child(
                col().id("completed-update-needed").gap_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.accent)).child(selectable("Completed previously · update needed")))
                    .child(div().text_xs().text_color(rgb(colors.muted))
                        .child(selectable("No reusable result is available for the current inputs. Finish any prerequisite updates before running again.")))
                    .map(observed),
            );
        }
        if retained_invalid {
            properties = properties.child(
                col().id("archive-retained-attempt-notice").gap_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.muted)).child(selectable("Archived history · retained attempt not validated")))
                    .child(div().text_xs().text_color(rgb(colors.muted))
                        .child(selectable("This saved attempt remains readable but is not part of the validated completion. Restore the goal to review or run it again.")))
                    .map(observed),
            );
        }
        let missing_folder = self
            .store
            .projects()
            .iter()
            .find(|p| p.id == t.project_id)
            .is_none_or(|p| p.directory.is_empty());
        let missing_model = t
            .research
            .as_ref()
            .is_some_and(|r| !self.store.valid_research_model(r.kind));
        if missing_folder && t.research.is_some() {
            properties = properties
                .child(label(
                    "Choose where this project's work will be saved before starting.",
                    cx,
                ))
                .child(
                    button("task-setup-folder", "Choose working folder…").on_click(
                        cx.listener(move |this, _, w, cx| this.open_directory(t.project_id, w, cx)),
                    ),
                );
        }
        if missing_model {
            properties = properties
                .child(label("Choose a model in Settings before starting.", cx))
                .child(
                    button("task-setup-model", "Open settings")
                        .on_click(cx.listener(|this, _, w, cx| this.open_model_settings(w, cx))),
                );
        }
        col()
            .size_full()
            .child(head)
            .child(
                col()
                    .id("detail-scroll")
                    .track_scroll(&self.detail_scroll)
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .child(body)
                    .child(properties.map(observed))
                    .map(observed),
            )
            .into_any_element()
    }
    pub(super) fn directory_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let name = self
            .store
            .projects()
            .iter()
            .find(|p| Some(p.id) == self.directory_project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x000000a0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                col()
                    .w(px(620.))
                    .p_6()
                    .gap_4()
                    .map(|d| floating_surface(d, cx))
                    .child(
                        div()
                            .text_lg()
                            .child(selectable(format!("Working folder · {name}"))),
                    )
                    .child(muted(
                        "OpenCode will read and modify files in this folder when you run a task.",
                        cx,
                    ))
                    .child(Input::new(&self.directory_input).id("directory-path"))
                    .when(!self.error.is_empty(), |d| {
                        d.child(
                            div()
                                .text_color(rgb(colors.danger))
                                .child(self.error.clone()),
                        )
                    })
                    .child(
                        row()
                            .justify_end()
                            .child(button("cancel-directory", "Cancel").on_click(cx.listener(
                                |this, _, w, cx| {
                                    this.directory_project = None;
                                    this.error.clear();
                                    this.save_feedback = None;
                                    w.focus(&this.focus, cx);
                                    cx.notify();
                                },
                            )))
                            .child(
                                primary_button("save-directory", "Save folder").on_click(
                                    cx.listener(|this, _, _, cx| this.save_directory(cx)),
                                ),
                            ),
                    ),
            )
            .focus_trap("directory-focus", &self.modal_focus)
            .into_any_element()
    }
    pub(super) fn editor_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(d) = &self.draft else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x000000a0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                col()
                    .w(px(680.))
                    .max_h(relative(0.92))
                    .id("draft-scroll")
                    .overflow_y_scroll()
                    .p_6()
                    .gap_4()
                    .map(|d| floating_surface(d, cx))
                    .child(
                        row()
                            .justify_between()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(crate::i18n::tr("Edit task")),
                            )
                            .child(
                                tool_icon(
                                    "cancel-draft",
                                    assets::IconName::Close,
                                    "Close without saving",
                                )
                                .tooltip(crate::i18n::tr("Close without saving"))
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        this.request_cancel_task_edit(w, cx);
                                    },
                                )),
                            ),
                    )
                    .when_some(
                        crate::research_input_views::edit_impact_note(self, d.id, cx),
                        |v, note| v.child(note),
                    )
                    .child(label("TITLE", cx))
                    .child(Input::new(&d.title).id("draft-title"))
                    .child(label("DESCRIPTION", cx))
                    .child(
                        div()
                            .id("draft-description")
                            .child(Textarea::new(&d.description)),
                    )
                    .child(label("WORKFLOW STAGE", cx))
                    .child(
                        row()
                            .gap_3()
                            .flex_wrap()
                            .children(Stage::ALL.into_iter().map(|stage| {
                                select_button(
                                    format!("draft-stage-{}", stage.key()),
                                    crate::workflow::phase_label(stage),
                                    d.stage == stage,
                                    cx,
                                )
                                .disabled(
                                    self.store.task(d.id).is_none_or(|task| task.stage != stage)
                                        && (stage == Stage::InProgress
                                            || self
                                                .store
                                                .validate_manual_transition(
                                                    d.id,
                                                    stage,
                                                    self.todo_batch.as_ref(),
                                                )
                                                .is_err()),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(d) = &mut this.draft {
                                            d.stage = stage;
                                        }
                                        cx.notify();
                                    },
                                ))
                            })),
                    )
                    .child(
                        row()
                            .gap_3()
                            .flex_wrap()
                            .children(self.store.visible_projects().map(|p| {
                                let id = p.id;
                                select_button(
                                    format!("draft-project-{id}"),
                                    p.name.clone(),
                                    d.project == id,
                                    cx,
                                )
                                .disabled(
                                    self.store
                                        .task(d.id)
                                        .is_some_and(|task| task.parent_id.is_some()),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(d) = &mut this.draft {
                                            d.project = id;
                                        }
                                        cx.notify();
                                    },
                                ))
                            })),
                    )
                    .when(!self.error.is_empty(), |v| {
                        v.child(
                            div()
                                .text_color(rgb(colors.danger))
                                .child(self.error.clone()),
                        )
                    })
                    .child(
                        row()
                            .justify_end()
                            .gap_3()
                            .child(button("discard-draft", "Cancel").on_click(cx.listener(
                                |this, _, w, cx| {
                                    this.draft = None;
                                    let _ = this.close_task_editor_overlay();
                                    this.error.clear();
                                    this.save_feedback = None;
                                    w.focus(&this.focus, cx);
                                    cx.notify();
                                },
                            )))
                            .child(primary_button("save-task", "Save changes").on_click(
                                cx.listener(|this, _, w, cx| {
                                    let _ = this.request_save_draft(w, cx);
                                }),
                            )),
                    )
                    .map(observed),
            )
            .focus_trap("draft-focus", &self.modal_focus)
            .into_any_element()
    }
}
impl TaskApp {
    pub(super) fn dirty_exit_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = &self.navigation.pending_exit else {
            return div().into_any_element();
        };
        let saving = self.navigation.pending_saved_exit.is_some();
        let mut actions = row().flex_wrap().justify_end().gap_2();
        actions = actions
            .child(
                button("dirty-exit-stay", crate::draft_exit::stay_action_label())
                    .disabled(saving)
                    .on_click(cx.listener(|a, _, w, cx| {
                        a.decide_exit(crate::draft_exit::ExitDecision::Stay, w, cx)
                    })),
            )
            .child(
                button(
                    "dirty-exit-discard",
                    crate::draft_exit::discard_action_label(),
                )
                .disabled(saving)
                .on_click(cx.listener(|a, _, w, cx| {
                    a.decide_exit(crate::draft_exit::ExitDecision::Discard, w, cx)
                })),
            )
            .child(
                primary_button(
                    "dirty-exit-save",
                    crate::draft_exit::save_action_label(pending.surface),
                )
                .disabled(saving)
                .on_click(cx.listener(|a, _, w, cx| {
                    a.decide_exit(crate::draft_exit::ExitDecision::Save, w, cx)
                })),
            );
        let mut body = col()
            .w(px(500.))
            .max_w_full()
            .max_h(relative(0.9))
            .p_6()
            .gap_4()
            .map(|d| floating_surface(d, cx));
        body = body
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(selectable(crate::draft_exit::decision_title(
                        pending.surface,
                    ))),
            )
            .child(muted(
                crate::draft_exit::decision_explanation(pending.surface),
                cx,
            ));
        if pending.surface == crate::draft_exit::DecisionSurface::PlanningRequest {
            body = body.child(muted(
                "Saving stores the request only. Generating a plan and running research are separate actions.",
                cx,
            ));
        }
        if let Some(error) = &pending.error {
            body = body.child(crate::views::notice(
                crate::views::NoticeTone::Danger,
                error.clone(),
                cx,
            ));
        }
        if let Some(notice) = &pending.notice {
            body = body.child(crate::views::notice(
                crate::views::NoticeTone::Info,
                notice.clone(),
                cx,
            ));
        }
        if self.research_save_impact.is_some() {
            body = body.child(crate::views::notice(
                crate::views::NoticeTone::Info,
                "The save impact review is open. Review it first; leaving waits for your confirmation.",
                cx,
            ));
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(body.child(actions))
            .focus_trap("dirty-exit-focus", &self.modal_focus)
            .into_any_element()
    }
}

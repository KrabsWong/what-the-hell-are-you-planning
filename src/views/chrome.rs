use crate::execution_status::ExecutionStatusUi;
use super::*;

impl TaskApp {
    pub(super) fn task_location_label(&self, task: &Task) -> String {
        let id = compact_identifier(&self.store.identifier(task));
        match task.research.as_ref().map(|r| r.kind) {
            Some(crate::research::ResearchKind::Goal) => format!("Research goal · {id}"),
            Some(crate::research::ResearchKind::Collect) => format!("Evidence · {id}"),
            Some(crate::research::ResearchKind::Analyze) => format!("Analysis · {id}"),
            Some(crate::research::ResearchKind::Advise) => format!("Final report · {id}"),
            None => id,
        }
    }

    pub(super) fn save_feedback_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        if let Some(feedback) = &self.save_feedback {
            let (message, tone) = match feedback {
                Ok(message) => (message, NoticeTone::Success),
                Err(message) => (message, NoticeTone::Danger),
            };
            let color = tone.color(&colors);
            return row()
                .id("save-feedback")
                .mx_4()
                .my_2()
                .flex_shrink_0()
                .p_4()
                .gap_3()
                .items_start()
                .rounded(px(GROUP_RADIUS))
                .bg(rgb(tone.surface(&colors)))
                .border_1()
                .border_color(rgb(color))
                .child(
                    div().text_lg().text_color(rgb(color)).child(
                        gpui_kit::component::Icon::new(if tone == NoticeTone::Danger {
                            assets::IconName::CircleAlert
                        } else {
                            assets::IconName::Check
                        })
                        .size_4(),
                    ),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(crate::i18n::tr(if tone == NoticeTone::Danger {
                                    "Not saved"
                                } else {
                                    "Saved"
                                })),
                        )
                        .child(div().text_sm().child(selectable(message.clone()))),
                )
                .child(
                    tool_icon(
                        "dismiss-save-feedback",
                        assets::IconName::Close,
                        "Dismiss save feedback",
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_feedback = None;
                        cx.notify();
                    })),
                )
                .map(observed)
                .into_any_element();
        }
        div().into_any_element()
    }
    pub fn set_appearance(
        &mut self,
        mode: crate::appearance::Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.apply_scoped_settings(crate::scoped_settings::SettingsChange::Appearance(mode), cx)
        {
            crate::appearance::apply(mode, Some(window), cx);
            let _ = crate::workspace::save_appearance_hint(mode);
        }
        cx.notify();
    }
    pub(crate) fn liquid_glass_unavailable_reason(&self) -> Option<&'static str> {
        #[cfg(target_os = "macos")]
        {
            crate::native_glass::NativeGlass::unavailable_reason().or_else(|| {
                self.native_glass
                    .is_none()
                    .then_some("Liquid Glass is unavailable for this window.")
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Some("Liquid Glass requires macOS 26 or later.")
        }
    }

    pub(crate) fn set_liquid_glass(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.liquid_glass_unavailable_reason().is_some() {
            return;
        }
        if self.apply_scoped_settings(
            crate::scoped_settings::SettingsChange::LiquidGlass(enabled),
            cx,
        ) {
            self.refresh_liquid_glass(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn refresh_liquid_glass(&self, _window: &Window, _cx: &mut App) {
        #[cfg(target_os = "macos")]
        if let Some(glass) = &self.native_glass {
            glass.refresh(self.store.liquid_glass(), _window, _cx);
        }
    }

    pub(super) fn chrome_background(&self, cx: &App) -> Hsla {
        #[cfg(target_os = "macos")]
        if self
            .native_glass
            .as_ref()
            .is_some_and(|glass| glass.enabled())
        {
            return transparent_black();
        }
        rgb(palette(cx).side).into()
    }

    pub(super) fn workspace_background(&self, cx: &App) -> Hsla {
        #[cfg(target_os = "macos")]
        if self
            .native_glass
            .as_ref()
            .is_some_and(|glass| glass.enabled())
        {
            // A dense wash over the native material protects reading contrast.
            return if gpui_kit::component::Theme::global(cx).is_dark() {
                rgba(0x3436388c).into()
            } else {
                rgba(0xffffff8c).into()
            };
        }
        rgb(palette(cx).canvas).into()
    }

    pub(super) fn glass_underlay(&self) -> Option<AnyElement> {
        #[cfg(target_os = "macos")]
        if let Some(glass) = self
            .native_glass
            .as_ref()
            .filter(|glass| glass.enabled())
            .cloned()
        {
            return Some(
                canvas(move |bounds, _, _| glass.layout(bounds), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .into_any_element(),
            );
        }
        None
    }

    /// Sidebar identity row at the bottom dock. It names the workspace, is the
    /// only entry point for the local data folder and replaces the separate
    /// Settings nav item; the menu's Settings item opens that page. Clicking the
    /// row opens a menu instead of acting as a plain label.
    fn workspace_switcher(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let rotation = gpui_kit::base::motion::transition(
            "workspace-menu-chevron",
            if self.workspace_menu_open {
                std::f32::consts::PI
            } else {
                0.
            },
            gpui_kit::base::motion::Transition::new(std::time::Duration::from_millis(180)),
            window,
            cx,
        );
        let colors = palette(cx);
        let path = self
            .storage
            .as_ref()
            .map(|storage| storage.path().to_path_buf());
        let location = path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "storage unavailable".into());
        let entity = cx.entity().downgrade();
        let reveal = path.clone();
        let copy = location.clone();
        let unavailable = path.is_none();
        let active = self.sidebar_scope() == Scope::Settings;
        let trigger = button("workspace-menu", "")
            .ghost()
            .flex_1()
            .min_w_0()
            .h_8()
            .px_3()
            .custom(sidebar_variant(active, cx).hover(rgb(colors.hover).into()))
            .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
            .accessibility_label(crate::i18n::tr("Personal workspace menu"))
            .tooltip(crate::i18n::tr(format!(
                "Personal workspace · stored on this Mac at {location}"
            )))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        gpui_kit::component::Icon::new(assets::IconName::HardDrive)
                            .size(px(20.))
                            .flex_shrink_0()
                            .text_color(rgb(colors.muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .child(crate::i18n::tr("Personal workspace")),
                    )
                    .child(
                        gpui_kit::component::Icon::new(assets::IconName::ChevronDown)
                            .rotate(radians(rotation))
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(rgb(colors.muted)),
                    ),
            );
        trigger
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                let reveal = reveal.clone();
                let mut menu = menu
                    .item(
                        PopupMenuItem::new(crate::i18n::tr("Reveal data folder"))
                            .icon(assets::IconName::Folder)
                            .disabled(unavailable)
                            .on_click(move |_, _, cx| {
                                if let Some(path) = reveal.as_ref() {
                                    cx.reveal_path(path);
                                }
                            }),
                    )
                    .item(
                        PopupMenuItem::new(crate::i18n::tr("Copy data folder path"))
                            .icon(assets::IconName::Copy)
                            .disabled(unavailable)
                            .on_click({
                                let source = copy.clone();
                                let entity = entity.clone();
                                move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        source.clone(),
                                    ));
                                    let _ = entity.update(cx, |app, cx| {
                                        app.toast = "Data folder path copied".into();
                                        cx.notify();
                                    });
                                }
                            }),
                    );
                menu = menu.item(PopupMenuItem::separator()).item(
                    PopupMenuItem::new(crate::i18n::tr("Settings…"))
                        .icon(assets::IconName::Settings)
                        .on_click({
                            let entity = entity.clone();
                            move |_, w, cx| {
                                let _ = entity.update(cx, |app, cx| {
                                    app.record_origin();
                                    app.navigate(Scope::Settings, w, cx);
                                    // The popup item that triggered this action is
                                    // removed with the menu. Focus the page root so
                                    // Cmd+[ keeps reaching the app shortcut handler.
                                    w.focus(&app.focus, cx);
                                });
                            }
                        }),
                );
                menu = menu.item(PopupMenuItem::separator()).item(
                    PopupMenuItem::new(crate::i18n::tr(format!(
                        "Version {}",
                        env!("CARGO_PKG_VERSION")
                    )))
                    .disabled(true),
                );
                menu
            })
            .on_open_change(cx.listener(|app, open, _, cx| {
                app.workspace_menu_open = *open;
                cx.notify();
            }))
            .into_any_element()
    }
    /// The retained footer surface. Its definite height lets the cached view
    /// reuse layout and paint; each real parent notification re-evaluates the
    /// whole-Store saved comparison and every command state.
    pub(crate) fn footer_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        row()
            .w_full()
            .min_w_0()
            .h(px(30.))
            .px_4()
            .bg(self.chrome_background(cx))
            .justify_between()
            .gap_4()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.footer_activity(cx)),
            )
            .child(self.footer_commands(cx))
            .into_any_element()
    }
    /// Footer left: persistence and last-action feedback. Save failures use the
    /// danger tone and a retry action instead of borrowing the neutral message
    /// style, and the idle state is a real state rather than a fixed sentence.
    fn footer_activity(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let failed = !self.storage_error.is_empty();
        if self.dispatch_parked
            && let Some(message) = self.dispatch_admission_error.as_ref()
        {
            // A parked dispatch obligation is real work waiting for one explicit
            // retry. Keep it in the compact footer instead of a modal.
            return row()
                .gap_2()
                .child(
                    gpui_kit::component::Icon::new(assets::IconName::CircleAlert)
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(rgb(colors.danger)),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_color(rgb(colors.danger))
                        .child(selectable(format!("Dispatch needs attention · {message}"))),
                )
                .child(
                    button("retry-dispatch-admission", "Retry dispatch")
                        .small()
                        .h(px(24.))
                        .px_2()
                        .tooltip(crate::i18n::tr("Retry the pending dispatch operation"))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.retry_dispatch_admission(cx);
                        })),
                )
                .into_any_element();
        }
        if failed && self.storage.is_some() {
            return row()
                .gap_2()
                .child(
                    gpui_kit::component::Icon::new(assets::IconName::CircleAlert)
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(rgb(colors.danger)),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_color(rgb(colors.danger))
                        .child(selectable(format!("Not saved · {}", self.storage_error))),
                )
                .child(
                    button("retry-save", "Retry save")
                        .small()
                        .h(px(24.))
                        .px_2()
                        .tooltip(crate::i18n::tr(
                            "Write the workspace to local storage again",
                        ))
                        .on_click(cx.listener(|app, _, w, cx| app.retry_save(w, cx))),
                )
                .into_any_element();
        }
        if let Some(message) = &self.dispatch_waiting {
            return row()
                .gap_2()
                .child(
                    gpui_kit::component::Icon::new(assets::IconName::Check)
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(rgb(colors.success)),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_color(rgb(colors.success))
                        .child(selectable(crate::i18n::tr(message.clone()))),
                )
                .into_any_element();
        }
        if self.storage.is_none() {
            return row()
                .gap_2()
                .child(
                    gpui_kit::component::Icon::new(assets::IconName::CircleAlert)
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(rgb(colors.warning)),
                )
                .child(muted(
                    if self.storage_error.is_empty() {
                        "Storage unavailable · changes are only in memory".to_string()
                    } else {
                        format!("Not saved · {}", self.storage_error)
                    },
                    cx,
                ))
                .into_any_element();
        }
        if !self.error.is_empty()
            && !self
                .task_start_feedback
                .as_ref()
                .is_some_and(|(_, message)| message == &self.error)
        {
            return row()
                .gap_2()
                .child(
                    gpui_kit::component::Icon::new(assets::IconName::CircleAlert)
                        .size(px(14.))
                        .flex_shrink_0()
                        .text_color(rgb(colors.danger)),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_color(rgb(colors.danger))
                        .child(selectable(self.error.clone())),
                )
                .into_any_element();
        }
        let saving = self.has_unsaved_changes();
        let message = if saving {
            "Saving changes…".to_string()
        } else if self.toast.is_empty() {
            "All changes saved".to_string()
        } else {
            self.toast.replace('\n', " · ")
        };
        row()
            .gap_2()
            .child(
                gpui_kit::component::Icon::new(if saving {
                    assets::IconName::CircleDot
                } else {
                    assets::IconName::CircleCheck
                })
                .size(px(14.))
                .flex_shrink_0()
                .text_color(rgb(if saving {
                    colors.accent
                } else {
                    colors.muted
                })),
            )
            .child(muted(message, cx))
            .into_any_element()
    }
    /// Footer right: every item here is a real command. Shortcut hints live in
    /// tooltips so the row cannot look like clickable text that does nothing.
    fn footer_commands(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        // The footer keeps only navigation and build identity. Undo and New
        // research are reachable from their owning pages and keyboard shortcuts.
        let mut commands = row().flex_shrink_0().items_center().gap_1();
        commands = commands.child(
            div()
                .pr_2()
                .text_color(rgb(colors.muted))
                .child(selectable(format!("Version {}", env!("CARGO_PKG_VERSION")))),
        );
        commands = commands.child(
            button("footer-search", "Search")
                .icon(assets::IconName::Search)
                .small()
                .h(px(24.))
                .px_2()
                .tooltip(crate::i18n::tr("Search all research and automations · ⌘K"))
                .on_click(cx.listener(|app, _, w, cx| app.focus_search(w, cx))),
        );
        commands.into_any_element()
    }
    /// Shared by the ⌘K handler and the footer Search button so the shortcut and
    /// the visible command cannot drift apart. Opening the overlay never rewrites
    /// the route, selection, list filters, scroll position or an open draft.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_global_search(window, cx);
    }
    pub(crate) fn sidebar_surface(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(feature = "qa")]
        crate::brand::note_sidebar_render();
        let colors = palette(cx);
        let shell = col()
            .w_full()
            .flex_shrink_0()
            .h_full()
            .bg(self.chrome_background(cx))
            .p_3();
        let identity = row()
            .h(px(60.))
            .flex_shrink_0()
            .px_2()
            .gap_3()
            .child(observed(
                div().id("sidebar-brand-slot").size(px(32.)).flex_shrink_0(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(relative(1.3))
                    .child(selectable("What the hell are you planning?")),
            );
        let mut side = col()
            .id("sidebar-scroll")
            .track_scroll(&self.sidebar_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        // Automations lead the sidebar: it is the app's scheduled-work domain,
        // separate from the Research domain below it.
        let automation_count = self
            .store
            .automations()
            .iter()
            .filter(|automation| {
                !matches!(
                    automation.status,
                    crate::automation::DefinitionStatus::Archived
                )
            })
            .count();
        let automation_periods = self.store.all_occurrences().len();
        side = side
            .child(section("Automations", cx))
            .child(self.automation_child_nav(
                "all-automations",
                "All automations",
                Scope::Automations,
                automation_count,
                cx,
            ))
            .child(self.automation_child_nav(
                "automation-results",
                "Automation results",
                Scope::AutomationRuns,
                automation_periods,
                cx,
            ))
            .child(section("Research", cx));
        let mut count = 0usize;
        let mut project_counts: std::collections::HashMap<u64, usize> =
            std::collections::HashMap::new();
        for t in self.store.tasks() {
            if t.parent_id.is_none()
                && t.automation_id.is_none()
                && !self.store.task_is_archived(t.id)
            {
                count += 1;
                if !matches!(t.stage, Stage::Done | Stage::Cancelled) {
                    *project_counts.entry(t.project_id).or_insert(0) += 1;
                }
            }
        }
        side = side.child(self.nav("all", "All research", Scope::All, count, cx));
        // Separate navigation groups vertically without consuming title width.
        // Project rows sit one 12 px step right of the heading, and every
        // expanded level adds the same step, so the tree reads as one ladder.
        let mut projects_block = col().gap_0().mt_3();
        projects_block = projects_block.child(
            row()
                .justify_between()
                .pl_3()
                .pr_3()
                .pt_2()
                .child(
                    label("Projects", cx)
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text)),
                )
                .child(
                    tool_icon("new-project", assets::IconName::Plus, "Create project")
                        .tooltip(crate::i18n::tr("Create project"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.remember_dialog_opener(window, cx);
                            let input = cx.new(|cx| {
                                gpui_kit::component::input::InputState::new(window, cx)
                                    .placeholder(crate::i18n::tr("Project name"))
                            });
                            input.update(cx, |s, cx| s.focus(window, cx));
                            this.new_project = Some(input);
                            this.error.clear();
                            cx.notify();
                        })),
                ),
        );
        let mut projects: Vec<_> = self.store.visible_projects().collect();
        projects.sort_by_key(|project| crate::display_order::newest_id(project.id));
        for project in projects {
            let count = project_counts.get(&project.id).copied().unwrap_or(0);
            let pid = project.id;
            let expanded = self.expanded_sidebar_projects.contains(&pid);
            let active = self.sidebar_scope() == Scope::Project(pid);
            projects_block = projects_block.child(
                row()
                    .gap_0()
                    .rounded(px(CONTROL_RADIUS))
                    .hover(|d| d.bg(rgb(colors.hover)))
                    .child(
                        row_button(format!("project-{pid}"), "")
                            .custom(sidebar_variant(active, cx))
                            .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
                            .flex_1()
                            .min_w_0()
                            .h_8()
                            .px_4()
                            .tooltip(crate::i18n::tr(project.name.clone()))
                            .accessibility_label(crate::i18n::tr(project.name.clone()))
                            .child(
                                row()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .child(single_line_text(
                                        format!("sidebar-project-title-{pid}"),
                                        project.name.clone(),
                                    ))
                                    .child(label(
                                        if count > 0 {
                                            count.to_string()
                                        } else {
                                            String::new()
                                        },
                                        cx,
                                    )),
                            )
                            .on_click(cx.listener(move |a, _, w, cx| {
                                a.request_scope(Scope::Project(pid), w, cx)
                            })),
                    )
                    .child(
                        tool_icon(
                            format!("expand-project-{pid}"),
                            if expanded {
                                assets::IconName::ChevronDown
                            } else {
                                assets::IconName::ChevronRight
                            },
                            if expanded {
                                "Collapse project tasks"
                            } else {
                                "Expand project tasks"
                            },
                        )
                        .custom(sidebar_variant(active, cx))
                        .h_8()
                        .flex_shrink_0()
                        .on_click(cx.listener(move |a, _, _, cx| {
                            if a.expanded_sidebar_projects.contains(&pid) {
                                a.expanded_sidebar_projects.retain(|id| *id != pid);
                            } else {
                                a.expanded_sidebar_projects.push(pid);
                                a.remember_active_project(pid);
                            }
                            cx.notify();
                        })),
                    ),
            );
            if expanded {
                let mut project_tasks: Vec<_> = self
                    .store
                    .tasks()
                    .iter()
                    .filter(|t| t.project_id == pid && !self.store.task_is_archived(t.id))
                    .collect();
                project_tasks
                    .sort_by(|a, b| crate::display_order::tree_siblings_in_display_order(a, b));
                let mut list = col()
                    .gap_0()
                    .ml_4()
                    .border_l_1()
                    .border_color(rgb(colors.line));
                let mut groups: Vec<_> = self
                    .store
                    .topics()
                    .iter()
                    .filter(|t| t.project_id == pid && !t.archived && t.automation_id.is_none())
                    .map(|t| Some(t.id))
                    .collect();
                // Topic IDs increase monotonically at creation, including legacy topics.
                groups.sort_by_key(|id| id.map(crate::display_order::newest_id));
                groups.push(None);
                for topic_id in groups {
                    let tasks: Vec<_> = project_tasks
                        .iter()
                        .copied()
                        .filter(|t| self.store.task_topic(t.id).map(|topic| topic.id) == topic_id)
                        .collect();
                    if let Some(topic) =
                        topic_id.and_then(|id| self.store.topics().iter().find(|t| t.id == id))
                    {
                        list = list.child(self.topic_sidebar_row(topic, cx));
                        if self.collapsed_sidebar_topics.contains(&topic.id) {
                            continue;
                        }
                    }
                    if tasks.is_empty()
                        && topic_id.is_none()
                        && self.store.topics().iter().all(|t| t.project_id != pid)
                    {
                        list = list.child(div().px_2().py_2().child(label("No tasks yet", cx)));
                    }
                    // Collapse 1:1 Topics so the sidebar reads Project -> Research (Topic) -> Steps,
                    // skipping the redundant middle Goal row. Multi-root fallbacks still keep the tree.
                    let root_tasks: Vec<_> = tasks
                        .iter()
                        .copied()
                        .filter(|t| {
                            t.parent_id
                                .is_none_or(|id| !tasks.iter().any(|p| p.id == id))
                        })
                        .collect();
                    let collapsed_single_goal = topic_id.and_then(|_| {
                        if root_tasks.len() == 1
                            && root_tasks[0]
                                .research
                                .as_ref()
                                .is_some_and(|r| r.kind == crate::research::ResearchKind::Goal)
                        {
                            Some(root_tasks[0].id)
                        } else {
                            None
                        }
                    });
                    let mut pending: Vec<_> = if let Some(goal_id) = collapsed_single_goal {
                        tasks
                            .iter()
                            .rev()
                            .filter(|t| t.parent_id == Some(goal_id))
                            .map(|t| (*t, 1usize))
                            .collect()
                    } else {
                        root_tasks.into_iter().rev().map(|t| (t, 0usize)).collect()
                    };
                    let mut ordered = Vec::new();
                    let mut visited = std::collections::BTreeSet::new();
                    while let Some((task, depth)) = pending.pop() {
                        if !visited.insert(task.id) {
                            continue;
                        }
                        ordered.push((task, depth));
                        if !self.collapsed_sidebar_goals.contains(&task.id) {
                            pending.extend(
                                tasks
                                    .iter()
                                    .rev()
                                    .filter(|t| t.parent_id == Some(task.id))
                                    .map(|t| (*t, depth + 1)),
                            );
                        }
                    }
                    for (task, depth) in ordered {
                        let nested = depth > 0;
                        let tid = task.id;
                        let has_steps = tasks.iter().any(|t| t.parent_id == Some(tid));
                        let status = self.display_task_status(tid);
                        let execution = status.execution;
                        let hint_heading = format!(
                            "{} · {}",
                            compact_identifier(&self.store.identifier(task)),
                            crate::i18n::tr_string(status.label()),
                        );
                        let hint_title = task.title.clone();
                        let hint_reason = status.reason;
                        let active = self.selected().or(self.task_result_context()) == Some(tid);
                        let task_button =
                            row_button(format!("sidebar-task-{tid}"), "")
                                .custom(sidebar_variant(active, cx))
                                .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
                                .flex_1()
                                .min_w_0()
                                .h_7()
                                .px_1()
                                .map(|mut button| {
                                    button.interactivity().tooltip(move |window, cx| {
                                        let width =
                                            px(360.).min(window.viewport_size().width - px(64.));
                                        let heading = hint_heading.clone();
                                        let title = hint_title.clone();
                                        let reason = hint_reason.clone();
                                        component::tooltip::Tooltip::element(move |_, cx| {
                                            col()
                                                .w(width)
                                                .gap_2()
                                                .whitespace_normal()
                                                .child(label(heading.clone(), cx))
                                                .child(
                                                    div()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(selectable(title.clone())),
                                                )
                                                .child(muted(reason.clone(), cx).text_sm())
                                        })
                                        .p_3()
                                        .build(window, cx)
                                    });
                                    button
                                })
                                .accessibility_label(crate::i18n::tr(format!(
                                    "{} · {}",
                                    task.title,
                                    crate::i18n::tr_string(self.display_task_status(tid).label())
                                )))
                                .child(
                                    row()
                                        .w_full()
                                        .h_full()
                                        .min_w_0()
                                        .items_center()
                                        .gap_0()
                                        .child(
                                            div()
                                                .id(format!("task-indicator-slot-{tid}"))
                                                .w(px(16.))
                                                .h(px(16.))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(execution.shows_dot(), |d| {
                                                    d.child(execution.compact_icon_view(
                                                        format!("task-state-icon-{tid}"),
                                                        cx,
                                                    ))
                                                })
                                                .map(observed),
                                        )
                                        .child(single_line_text(
                                            format!("sidebar-task-title-{tid}"),
                                            format!(
                                                "{} · {}",
                                                {
                                                    let short_id = compact_identifier(
                                                        &self.store.identifier(task),
                                                    );
                                                    if nested {
                                                        short_id
                                                            .rsplit('-')
                                                            .next()
                                                            .unwrap_or(&short_id)
                                                            .to_string()
                                                    } else {
                                                        short_id
                                                    }
                                                },
                                                task.title
                                            ),
                                        )
                                        .map(observed)),
                                )
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    a.request_sidebar_task(pid, tid, w, cx);
                                }));
                        // One 12 px ladder for every tree level: topics sit one
                        // step in, a goal two, its research steps three. The
                        // leading status icon stays inside the row's own inset so
                        // the step columns line up regardless of nesting.
                        let level = depth + if topic_id.is_some() { 2 } else { 1 };
                        list = list.child(
                            row()
                                .gap_0()
                                .min_w_0()
                                .ml(px(12. * (level - 1) as f32))
                                .rounded(px(CONTROL_RADIUS))
                                .hover(|d| d.bg(rgb(colors.hover)))
                                .id(format!("sidebar-task-row-{tid}"))
                                .when(active, |d| d.track_scroll(&self.sidebar_selected_row))
                                .child(task_button)
                                .when(has_steps, |d| {
                                    d.child(
                                        tool_icon(
                                            format!("sidebar-goal-toggle-{tid}"),
                                            if self.collapsed_sidebar_goals.contains(&tid) {
                                                assets::IconName::ChevronRight
                                            } else {
                                                assets::IconName::ChevronDown
                                            },
                                            "Expand or collapse research steps",
                                        )
                                        .custom(sidebar_variant(active, cx))
                                        .h_7()
                                        .flex_shrink_0()
                                        .on_click(
                                            cx.listener(move |a, _, _, cx| {
                                                if a.collapsed_sidebar_goals.contains(&tid) {
                                                    a.collapsed_sidebar_goals
                                                        .retain(|id| *id != tid);
                                                } else {
                                                    a.collapsed_sidebar_goals.push(tid);
                                                }
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                }),
                        );
                    }
                }
                projects_block = projects_block.child(list);
            }
        }
        side = side.child(projects_block);
        // Archive only covers ordinary research tasks and goals. Keep it in
        // the Research group so a long sidebar never makes it look like a
        // child of the Automations section.
        side = side
            .child(
                col().w_full().mt_3().child(self.nav(
                    "archive",
                    "Archive",
                    Scope::Archive,
                    self.store
                        .tasks()
                        .iter()
                        .filter(|t| {
                            t.automation_id.is_none()
                                && t.parent_id.is_none()
                                && self.store.task_is_archived(t.id)
                        })
                        .count(),
                    cx,
                )),
            );
        let appearance = self.store.appearance();
        shell
            .when(cfg!(target_os = "macos"), |d| {
                // Reserve space for the native traffic lights outside the scroll area.
                d.child(
                    gpui_kit::component::TitleBar::new()
                        .h(px(32.))
                        .pl_0()
                        .border_b_0()
                        .bg(self.chrome_background(cx)),
                )
            })
            .child(identity)
            .child(side.map(observed))
            .child(
                row()
                    .flex_shrink_0()
                    .gap_0()
                    .mt_2()
                    .pt_2()
                    .child(self.workspace_switcher(window, cx))
                    .child(
                        tool_icon(
                            "toggle-appearance",
                            match appearance {
                                crate::appearance::Appearance::Light => assets::IconName::Sun,
                                crate::appearance::Appearance::Dark => assets::IconName::Moon,
                                crate::appearance::Appearance::System => assets::IconName::Monitor,
                            },
                            match appearance {
                                crate::appearance::Appearance::System => {
                                    "Following system · click for Light"
                                }
                                crate::appearance::Appearance::Light => "Light · click for Dark",
                                crate::appearance::Appearance::Dark => {
                                    "Dark · click to follow system"
                                }
                            },
                        )
                        .h_8()
                        .on_click(cx.listener(|a, _, w, cx| {
                            a.set_appearance(a.store.appearance().next(), w, cx);
                        })),
                    ),
            )
            .into_any_element()
    }
    fn nav(
        &self,
        id: impl Into<ElementId>,
        title: &str,
        scope: Scope,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let active = self.sidebar_scope() == scope;
        let icon = match &scope {
            Scope::All => assets::IconName::Layers,
            Scope::Project(_) | Scope::Topic(_) => assets::IconName::Folder,
            Scope::Archive => assets::IconName::Archive,
            Scope::Research => assets::IconName::Search,
            Scope::Automations => assets::IconName::Clock,
            Scope::AutomationRuns => assets::IconName::ChartNoAxesCombined,
            Scope::Settings => assets::IconName::Settings,
        };
        button(id, "")
            .ghost()
            .accessibility_label(crate::i18n::tr(title.to_string()))
            .tooltip(crate::i18n::tr(if scope == Scope::All {
                "Research tasks and goals across your projects. Automations are in their own section below.".to_string()
            } else if scope == Scope::Archive {
                "Archived research tasks and goals. Automation definitions are archived from their own page.".to_string()
            } else { title.to_string() }))
            .w_full()
            .h_8()
            .px_3()
            .custom(sidebar_variant(active, cx).hover(rgb(colors.hover).into()))
            .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .gap_2()
                    .child(
                        gpui_kit::component::Icon::new(icon)
                            .size(px(20.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .child(selectable(title.to_string())),
                    )
                    .child(label(
                        if count > 0 {
                            count.to_string()
                        } else {
                            String::new()
                        },
                        cx,
                    ).id(format!("nav-count-{title}")).aria_label(crate::i18n::tr(count.to_string())).map(observed))
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.request_scope(scope.clone(), window, cx)),
            )
            .into_any_element()
    }

    fn automation_child_nav(
        &self,
        id: &'static str,
        title: &str,
        scope: Scope,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let active = self.sidebar_scope() == scope;
        let icon = match scope {
            Scope::AutomationRuns => assets::IconName::ChartNoAxesCombined,
            _ => assets::IconName::Clock,
        };
        button(id, "")
            .ghost()
            .accessibility_label(crate::i18n::tr(title.to_string()))
            .tooltip(crate::i18n::tr(if scope == Scope::AutomationRuns {
                "All automation periods, newest execution first".to_string()
            } else {
                "Automation definitions and their schedules".to_string()
            }))
            .w_full()
            .h_8()
            .px_3()
            .custom(sidebar_variant(active, cx).hover(rgb(colors.hover).into()))
            .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .gap_2()
                    .child(
                        gpui_kit::component::Icon::new(icon)
                            .size(px(20.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .child(selectable(title.to_string())),
                    )
                    .child(label(
                        if count > 0 {
                            count.to_string()
                        } else {
                            String::new()
                        },
                        cx,
                    )),
            )
            .on_click(
                cx.listener(move |app, _, window, cx| app.request_scope(scope.clone(), window, cx)),
            )
            .into_any_element()
    }

    pub(crate) fn navigation_path(&self) -> (Vec<(String, String, CrumbTarget)>, String) {
        // The automation list is its own top-level section. It must not borrow
        // Research's "All research" crumb (and Back must not lead there).
        if self.scope() == Scope::Automations
            && !self.automation_ui.creating
            && self.automation_ui.selected.is_none()
            && self.selected().is_none()
            && self.task_result_context().is_none()
        {
            return (vec![], crate::i18n::tr_string("Automations"));
        }
        // A new automation is created from the Automations list; it is not a
        // child of Research's All either.
        if self.scope() == Scope::Automations
            && self.automation_ui.creating
            && self.automation_ui.editing.is_none()
        {
            return (
                vec![(
                    "location-automations".into(),
                    crate::i18n::tr_string("Automations"),
                    CrumbTarget::View(Scope::Automations),
                )],
                "New automation".into(),
            );
        }
        // Editing an existing automation belongs to its detail page, not to the
        // Automations list. Back and the breadcrumb return to that page.
        if self.scope() == Scope::Automations
            && self.automation_ui.creating
            && let Some(id) = self.automation_ui.editing
            && let Some(definition) = self.store.automation(id)
        {
            return (
                vec![
                    (
                        "location-automations".into(),
                        crate::i18n::tr_string("Automations"),
                        CrumbTarget::View(Scope::Automations),
                    ),
                    (
                        "location-automation".into(),
                        definition.name.clone(),
                        CrumbTarget::Automation(id),
                    ),
                ],
                "Edit automation".into(),
            );
        }
        // Settings is a workspace-level destination reached from the workspace
        // menu, not a child of Research. Back uses an explicit return frame when
        // one exists; the structural trail has no All-research parent.
        if self.settings_page() {
            return (vec![], crate::i18n::tr_string("Settings"));
        }
        // Automation results are a child of Automations, not of Research. A step
        // opened from a period keeps its own task path below.
        if self.scope() == Scope::AutomationRuns
            && self.selected().is_none()
            && self.task_result_context().is_none()
        {
            return (
                vec![(
                    "location-automations".into(),
                    crate::i18n::tr_string("Automations"),
                    CrumbTarget::View(Scope::Automations),
                )],
                crate::i18n::tr_string("Automation results"),
            );
        }
        // An automation detail sits under Automations, so the app-level Back
        // returns to the list instead of jumping straight to All.
        if self.scope() == Scope::Automations
            && !self.automation_ui.creating
            && self.selected().is_none()
            && self.task_result_context().is_none()
            && let Some(id) = self.automation_ui.selected
            && let Some(definition) = self.store.automation(id)
        {
            return (
                vec![(
                    "location-automations".into(),
                    crate::i18n::tr_string("Automations"),
                    CrumbTarget::View(Scope::Automations),
                )],
                definition.name.clone(),
            );
        }
        let mut links = vec![];
        let result = self.task_result_context().is_some();
        let run = result
            .then(|| self.displayed_run_id())
            .flatten()
            .and_then(|id| self.store.runs().iter().find(|r| r.id == id));
        let task = self
            .selected()
            .or(self.task_result_context())
            .or_else(|| run.map(|r| r.task_id))
            .and_then(|id| self.store.task(id));
        let mut current = self.title();
        if (self.scope() != Scope::All || task.is_some())
            && !task.is_some_and(|task| task.automation_id.is_some())
        {
            links.push((
                "location-all".into(),
                crate::i18n::tr_string("All research"),
                CrumbTarget::View(Scope::All),
            ));
        }
        if let Some(task) = task {
            if let Some(automation) = task.automation_id {
                links.push((
                    "location-automations".into(),
                    crate::i18n::tr_string("Automations"),
                    CrumbTarget::View(Scope::Automations),
                ));
                if let Some(definition) = self.store.automation(automation) {
                    links.push((
                        "location-automation".into(),
                        definition.name.clone(),
                        CrumbTarget::AutomationDetail(definition.id),
                    ));
                }
                let goal = task.research.as_ref().map(|research| research.goal_id);
                if let Some(occurrence) = self.store.all_occurrences().iter().find(|occurrence| {
                    goal.is_some_and(|goal| {
                        occurrence.research_goal_id == Some(goal)
                            || occurrence.research_goal_ids.contains(&goal)
                    })
                }) {
                    links.push((
                        format!("location-automation-period-{}", occurrence.id),
                        format!("Period {}", occurrence.id),
                        CrumbTarget::AutomationResult {
                            automation,
                            occurrence: occurrence.id,
                        },
                    ));
                }
                return (links, self.task_location_label(task));
            }
            if let Some(project) = self
                .store
                .projects()
                .iter()
                .find(|p| p.id == task.project_id)
            {
                links.push((
                    "location-project".into(),
                    project.name.clone(),
                    CrumbTarget::View(Scope::Project(project.id)),
                ));
            }
            let mut ancestors = vec![];
            let mut seen = vec![task.id];
            let mut parent = task.parent_id;
            while let Some(t) = parent.and_then(|id| self.store.task(id)) {
                if seen.contains(&t.id) {
                    break;
                }
                seen.push(t.id);
                ancestors.push(t);
                parent = t.parent_id;
            }
            for t in ancestors.iter().rev() {
                let key = if Some(t.id) == task.parent_id {
                    "location-parent".into()
                } else {
                    format!("location-ancestor-{}", t.id)
                };
                let crumb_label = if t.parent_id.is_none()
                    && t.research
                        .as_ref()
                        .is_some_and(|r| r.kind == crate::research::ResearchKind::Goal)
                {
                    self.store
                        .task_topic(t.id)
                        .map(|topic| topic.display_name())
                        .unwrap_or_else(|| self.task_location_label(t))
                } else {
                    self.task_location_label(t)
                };
                links.push((key, crumb_label, CrumbTarget::Task(t.id)));
            }
            current = if task.parent_id.is_none()
                && task
                    .research
                    .as_ref()
                    .is_some_and(|r| r.kind == crate::research::ResearchKind::Goal)
            {
                self.store
                    .task_topic(task.id)
                    .map(|topic| topic.display_name())
                    .unwrap_or_else(|| self.task_location_label(task))
            } else {
                self.task_location_label(task)
            };
            if result
                && run.is_some_and(|r| r.research_kind == Some(crate::research::ResearchKind::Goal))
            {
                current = "Planning result".into();
            }
        } else if let Some(project) = run
            .and_then(|r| r.project_plan)
            .and_then(|id| self.store.projects().iter().find(|p| p.id == id))
        {
            links.push((
                "location-project".into(),
                project.name.clone(),
                CrumbTarget::View(Scope::Project(project.id)),
            ));
            current = "Project planning".into();
        } else if let Scope::Topic(id) = self.scope() {
            if let Some(project) = self
                .store
                .topics()
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| self.store.projects().iter().find(|p| p.id == t.project_id))
            {
                links.push((
                    "location-project".into(),
                    project.name.clone(),
                    CrumbTarget::View(Scope::Project(project.id)),
                ));
            }
        }
        (links, current)
    }

    pub(super) fn navigation_header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (links, current) = self.navigation_path();
        let destination = links.last().map(|(_, title, _)| title.clone());
        let back_available = destination.is_some() || self.has_return_frames();
        let mut trail = row()
            .id("location-trail")
            .flex_1()
            .min_w_0()
            .max_w_full()
            .overflow_hidden()
            .gap_1();
        for (id, title, target) in links {
            trail = trail
                .child(
                    row_button(id, title.clone())
                        .h_7()
                        .px_1()
                        .min_w_0()
                        .flex_shrink_1()
                        .max_w(px(150.))
                        .text_color(rgb(colors.secondary))
                        .tooltip(crate::i18n::tr(format!("Open {title}")))
                        .on_click(cx.listener(move |a, _, w, cx| {
                            use crate::draft_exit::ExitTarget;
                            use crate::navigation_context::NavigationTarget as NT;
                            let target = match &target {
                                CrumbTarget::View(scope) => ExitTarget::Structural(NT::Research {
                                    scope: scope.clone(),
                                }),
                                CrumbTarget::Task(id) => {
                                    ExitTarget::Structural(NT::ResearchTaskResult(*id))
                                }
                                CrumbTarget::Automation(id) => {
                                    ExitTarget::Structural(NT::AutomationSettings(*id))
                                }
                                CrumbTarget::AutomationDetail(id) => {
                                    ExitTarget::Structural(NT::AutomationDetail(*id))
                                }
                                CrumbTarget::AutomationResult {
                                    automation,
                                    occurrence,
                                } => ExitTarget::Structural(NT::AutomationPeriod {
                                    automation: *automation,
                                    occurrence: *occurrence,
                                }),
                            };
                            a.request_exit(target, w, cx);
                        })),
                )
                .child(label("/", cx));
        }
        trail = trail.child(
            single_line_text("location-current", current)
                .min_w(px(64.))
                .flex_shrink_1()
                .font_weight(FontWeight::MEDIUM)
                .map(observed),
        );
        let sidebar_width = self
            .sidebar_split
            .read(cx)
            .sizes()
            .first()
            .copied()
            .unwrap_or(px(280.));
        let header_width = (window.viewport_size().width - sidebar_width - px(1.)).max(px(320.));
        let header = row()
            .id("navigation-header")
            .w(header_width)
            .min_w_0()
            .h(px(44.))
            .flex_shrink_0()
            .px_4()
            .gap_3()
            .when(back_available, |d| {
                d.child(
                    quiet_button("navigation-back", "Back")
                        .icon(assets::IconName::ArrowLeft)
                        .h_7()
                        .px_1()
                        .flex_shrink_0()
                        .disabled(!back_available)
                        .tooltip(crate::i18n::tr(
                            destination
                                .clone()
                                .map(|name| format!("Back to {name} · ⌘["))
                                .unwrap_or_else(|| "Back to previous page · ⌘[".into()),
                        ))
                        .on_click(cx.listener(|a, _, w, cx| a.request_back(w, cx))),
                )
            })
            .child(trail.map(observed))
            .when(self.server_research_mode(), |d| {
                d.child(self.server_connection_banner(cx))
            });
        if cfg!(target_os = "macos") {
            gpui_kit::component::TitleBar::new()
                .w_full()
                .h(px(44.))
                .pl_0()
                .border_b_0()
                .bg(self.chrome_background(cx))
                .child(
                    div()
                        .flex_1()
                        .w(px(0.))
                        .min_w_0()
                        .overflow_hidden()
                        .child(header.map(observed)),
                )
                .into_any_element()
        } else {
            header.map(observed).into_any_element()
        }
    }
    pub(super) fn toolbar(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let project = if let Scope::Project(id) = self.scope() {
            Some(id)
        } else {
            None
        };
        let summary = if let Some(id) = project {
            let pending = self
                .store
                .tasks()
                .iter()
                .filter(|t| {
                    t.project_id == id
                        && t.parent_id.is_none()
                        && !t.archived
                        && self.store.research_pending_approval(t.id)
                })
                .count();
            if pending > 0 {
                format!("{count} goals · grouped by topic · {pending} awaiting approval")
            } else {
                format!("{count} goals · grouped by topic")
            }
        } else {
            format!("{count} goals · grouped by project")
        };
        row()
            .h(px(60.))
            .px_6()
            .gap_4()
            .flex_shrink_0()
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        row().min_w_0().gap_2().child(
                            single_line_text("collection-title", self.title())
                                .h_6()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .map(observed),
                        ),
                    )
                    .child(
                        label(summary.clone(), cx)
                            .id("collection-summary")
                            .aria_label(crate::i18n::tr(summary))
                            .map(observed),
                    ),
            )
            .when_some(project, |d, id| {
                d.child(self.project_toolbar_actions(id, cx))
            })
            .into_any_element()
    }
    pub(super) fn all_status_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.all_status;
        let entity = cx.entity().downgrade();
        quiet_button("all-status-filter", crate::i18n::tr(selected.label()))
            .dropdown_caret(true)
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(palette(cx).accent))
            .bg(rgb(palette(cx).accent_surface))
            .tooltip(crate::i18n::tr("Filter tasks by status"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for filter in [AllStatus::All, AllStatus::Open]
                    .into_iter()
                    .chain(Stage::WORKFLOW_ORDER.map(AllStatus::Stage))
                {
                    let entity = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(crate::i18n::tr(filter.label()))
                            .checked(filter == selected)
                            .on_click(move |_, _, cx| {
                                let _ = entity.update(cx, |this, cx| {
                                    this.all_status = filter;
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}

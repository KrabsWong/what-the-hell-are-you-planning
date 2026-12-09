use super::*;

use crate::execution_status::ExecutionStatusUi;

impl TaskApp {
    pub(crate) fn automations(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.automation_ui.creating {
            return self.automation_wizard(cx);
        }
        match self.automation_ui.selected {
            Some(id) => self.automation_detail(id, cx),
            None => self.automation_list(cx),
        }
    }

    fn automation_feedback(&self, _cx: &mut Context<Self>) -> AnyElement {
        // Transient automation action feedback is surfaced by the bottom-right
        // floating toast overlay instead of pushing page content down.
        div().into_any_element()
    }

    /// Combine the durable planning state with the live in-memory token. The
    /// token may only add a "Planning…" hint while no durable state exists yet;
    /// it can never hide a terminal/needs-review state.
    pub(super) fn effective_planning_state(
        &self,
        id: u64,
    ) -> crate::automation_planning_state::AutomationPlanningState {
        let derived = crate::automation_planning_state::automation_planning_state(&self.store, id);
        if derived == crate::automation_planning_state::AutomationPlanningState::None
            && self.automation_ui.planning_automation == Some(id)
        {
            crate::automation_planning_state::AutomationPlanningState::Planning
        } else {
            derived
        }
    }

    fn automation_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let mut definitions: Vec<_> = self.store.automations().iter().collect();
        definitions.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let mut content = col()
            .id("automation-list-scroll")
            .track_scroll(&self.automation_ui.scroll)
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .p_6()
            .gap_4();
        content = content.child(
            row()
                .justify_between()
                .gap_4()
                .flex_shrink_0()
                .child(
                    col().flex_1().min_w_0().gap_1()
                        .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(selectable("Automations")))
                        .child(muted(
                            "Recurring information work. Runs happen only while the app is open and the computer is awake; missed periods follow the saved catch-up rule.",
                            cx,
                        )),
                )
                .child(
                    primary_button("new-automation", "New automation")
                        .flex_shrink_0()
                        .icon(assets::IconName::Plus)
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.start_automation_create(window, cx)
                        })),
                ),
        );
        if definitions.is_empty() {
            content = content.child(
                col()
                    .mt_6()
                    .p_6()
                    .gap_3()
                    .rounded(px(crate::appearance::GROUP_RADIUS))
                    .border_1()
                    .border_color(rgb(colors.line))
                    .bg(rgb(colors.panel))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("No automations yet")))
                    .child(muted(
                        "Quick tasks need one instruction and a schedule. Research automations plan once, then repeat the approved plan. Everything here lives under Automations, separate from your projects and topics.",
                        cx,
                    )),
            );
        }
        for definition in definitions {
            let id = definition.id;
            let latest = latest_occurrence(&self.store, id);
            let unread = self.store.automation_unread_count(id);
            let next = match definition.status {
                DefinitionStatus::Paused => crate::i18n::tr_string("Paused"),
                DefinitionStatus::Archived => crate::i18n::tr_string("Archived"),
                _ => definition
                    .cursor
                    .map(|value| format_in_zone(value, &definition.schedule.timezone))
                    .unwrap_or_else(|| crate::i18n::tr_string("No future trigger")),
            };
            let status = match definition.status {
                DefinitionStatus::Enabled => "Enabled",
                DefinitionStatus::Paused => "Paused",
                DefinitionStatus::Draft => "Draft",
                DefinitionStatus::NeedsAttention => "Needs attention",
                DefinitionStatus::Archived => "Archived",
            };
            let lifecycle_status = definition.status;
            let is_paused = lifecycle_status == DefinitionStatus::Paused;
            let run_enabled =
                definition.approval_current() && lifecycle_status != DefinitionStatus::Archived;
            let (latest_label, latest_gap, latest_activity) = latest
                .map(|occurrence| {
                    let activity = occurrence_activity(occurrence);
                    let presentation =
                        crate::result_presentation::present_occurrence(&self.store, occurrence);
                    (
                        crate::i18n::tr_string(occurrence.status.label()),
                        presentation.notice.is_some(),
                        format!(
                            "{} {}",
                            crate::i18n::tr_string(activity.kind.label()),
                            format_in_zone_precise(activity.utc, &occurrence.timezone)
                        ),
                    )
                })
                .unwrap_or_else(|| (crate::i18n::tr_string("Not run yet"), false, String::new()));
            let planning_state = self.effective_planning_state(id);
            let planning =
                planning_state != crate::automation_planning_state::AutomationPlanningState::None;
            let latest_label = if planning {
                crate::i18n::tr_string(planning_state.label())
            } else {
                latest_label
            };
            let latest_color = if planning {
                colors.accent
            } else {
                latest
                    .map(|occurrence| occurrence_status_color(occurrence.status, &colors))
                    .unwrap_or(colors.secondary)
            };
            content = content.child(
                col()
                    .id(format!("automation-row-{id}"))
                    .p_3()
                    .gap_1()
                    .flex_shrink_0()
                    .rounded(px(crate::appearance::GROUP_RADIUS))
                    .border_1()
                    .border_color(rgb(if is_paused {
                        colors.subtle_line
                    } else {
                        colors.line
                    }))
                    .bg(rgb(if is_paused {
                        colors.canvas
                    } else {
                        colors.panel
                    }))
                    .when(is_paused, |d| {
                        d.opacity(0.65)
                            .hover(|d| d.bg(rgb(colors.hover)).opacity(0.9))
                    })
                    .when(!is_paused, |d| d.hover(|d| d.bg(rgb(colors.hover))))
                    .on_click(
                        cx.listener(move |app, _, window, cx| {
                            // A definition with no periods has no history to
                            // show; opening its Settings is more useful than
                            // landing on an almost empty detail page. Drafts
                            // still open the detail for their planning review.
                            if lifecycle_status != DefinitionStatus::Draft
                                && app.store.automation_occurrences(id).is_empty()
                            {
                                app.automation_ui.settings_return_to_list = true;
                                app.automation_ui.selected = Some(id);
                                app.open_automation_settings(window, cx);
                            } else {
                                app.record_origin();
                                app.open_automation(id, window, cx)
                            }
                        }),
                    )
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(
                                row()
                                            .flex_1()
                                            .min_w_0()
                                            .flex_wrap()
                                            .gap_x_3()
                                            .gap_y_1()
                                            .items_center()
                                            .child(
                                                chip(
                                                    definition.shape.label(),
                                                    colors.tag_text,
                                                    cx,
                                                )
                                                .flex_shrink_0()
                                                .bg(rgb(colors.tag_surface))
                                                .border_1()
                                                .border_color(rgb(colors.subtle_line)),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .max_w_full()
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .child(definition.name.clone()),
                                            )
                                            .child(
                                                muted(schedule_summary(&definition.schedule), cx)
                                                    .id(format!("automation-schedule-{id}"))
                                                    .text_sm()
                                                    .min_w_0()
                                                    .max_w_full()
                                                    .map(observed),
                                            ),
                                    )
                                    .child(
                                        row()
                                            .flex_shrink_0()
                                            .gap_2()
                                            .items_center()
                                            .when(
                                                matches!(
                                                    lifecycle_status,
                                                    DefinitionStatus::NeedsAttention
                                                        | DefinitionStatus::Draft
                                                        | DefinitionStatus::Archived
                                                ),
                                                |d| {
                                                    d.child(chip(
                                                        status,
                                                        crate::views::stage_color_for_definition(
                                                            definition.status,
                                                            cx,
                                                        ),
                                                        cx,
                                                    ))
                                                },
                                            )
                                            .when(planning, |d| {
                                                d.child(
                                                    chip(planning_state.label(), colors.accent, cx)
                                                        .id(format!("automation-planning-{id}")),
                                                )
                                            })
                                            .when(unread > 0, |d| {
                                                d.child(chip(
                                                    format!("{unread} unread"),
                                                    colors.accent,
                                                    cx,
                                                ))
                                            })
                                            .when(lifecycle_status != DefinitionStatus::Archived, |d| {
                                                d.child(
                                                    tool_icon(
                                                        format!("run-automation-{id}"),
                                                        assets::IconName::Play,
                                                        "Run manually",
                                                    )
                                                    .disabled(!run_enabled)
                                                    .tooltip(crate::i18n::tr(if run_enabled {
                                                        "Queue one manual period. The schedule does not move."
                                                    } else {
                                                        "Review and enable this version before running it."
                                                    }))
                                                    .on_click(cx.listener(move |app, _, _, cx| {
                                                        app.run_automation_now(id, cx)
                                                    })),
                                                )
                                            })
                                            .when(
                                                matches!(
                                                    lifecycle_status,
                                                    DefinitionStatus::Enabled
                                                        | DefinitionStatus::Paused
                                                        | DefinitionStatus::NeedsAttention
                                                        | DefinitionStatus::Draft
                                                ),
                                                |d| {
                                                    let is_enabled =
                                                        lifecycle_status == DefinitionStatus::Enabled;
                                                    let is_draft =
                                                        lifecycle_status == DefinitionStatus::Draft;
                                                    let switch_tooltip = match lifecycle_status {
                                                        DefinitionStatus::Enabled => {
                                                            "Stop future triggers and cancel unstarted requests. A running period can finish."
                                                        }
                                                        DefinitionStatus::Paused
                                                        | DefinitionStatus::NeedsAttention => {
                                                            "Enable again from now; paused time is not backfilled."
                                                        }
                                                        DefinitionStatus::Draft => {
                                                            "Enable this automation before pausing it."
                                                        }
                                                        DefinitionStatus::Archived => "",
                                                    };
                                                    let switch_acc = match lifecycle_status {
                                                        DefinitionStatus::Enabled => "Pause",
                                                        DefinitionStatus::Paused
                                                        | DefinitionStatus::NeedsAttention => {
                                                            "Resume schedule"
                                                        }
                                                        DefinitionStatus::Draft => "Draft",
                                                        DefinitionStatus::Archived => "",
                                                    };
                                                    d.child(
                                                        div()
                                                            .id(format!(
                                                                "toggle-automation-wrap-{id}"
                                                            ))
                                                            .on_mouse_down(
                                                                gpui::MouseButton::Left,
                                                                |_, _, cx| cx.stop_propagation(),
                                                            )
                                                            .on_click(|_, _, cx| {
                                                                cx.stop_propagation();
                                                            })
                                                            .child(
                                                                Switch::new(format!(
                                                                    "toggle-automation-{id}"
                                                                ))
                                                                .checked(is_enabled)
                                                                .disabled(is_draft)
                                                                .accessibility_label(
                                                                    crate::i18n::tr(switch_acc),
                                                                )
                                                                .tooltip(crate::i18n::tr(
                                                                    switch_tooltip,
                                                                ))
                                                                .on_click(cx.listener(
                                                                    move |app, enabled, _, cx| {
                                                                        if *enabled {
                                                                            app.resume_automation_schedule(
                                                                                id, cx,
                                                                            );
                                                                        } else {
                                                                            app.pause_automation_ui(
                                                                                id, cx,
                                                                            );
                                                                        }
                                                                    },
                                                                )),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                    .child(
                        row()
                            .mt_2()
                            .pt_2()
                            .border_t_1()
                            .border_color(rgb(colors.subtle_line))
                            .items_start()
                            .flex_wrap()
                            .gap_x_8()
                            .gap_y_2()
                            .child(
                                col().min_w(px(144.)).gap_1()
                                    .child(label("Next run", cx))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(next)),
                            )
                            .child(
                                col().min_w_0().gap_1()
                                    .id(format!("automation-latest-{id}"))
                                    .child(label("Latest run", cx))
                                    .child(
                                        row().flex_wrap().gap_x_3().gap_y_1()
                                            .child(div().font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(latest_color)).child(latest_label))
                                            .when(!planning && latest_gap, |d| {
                                                d.child(crate::views::evidence_gap_tag(
                                                    format!("automation-latest-evidence-gap-{id}"),
                                                    crate::i18n::tr_result_gap_summary(),
                                                    cx,
                                                ))
                                            })
                                            .when(!planning && !latest_activity.is_empty(), |d| {
                                                d.child(muted(latest_activity.clone(), cx).text_sm())
                                            }),
                                    )
                                    .map(observed),
                            ),
                    ),
            );
        }
        let unassigned = self.store.unassigned_legacy_planning_runs();
        if !unassigned.is_empty() {
            let mut section = col().mt_4().gap_2().pt_3().border_t_1().border_color(rgb(colors.line))
                .child(overview_heading("Legacy automation planning history"))
                .child(overview_note(
                    "These saved planning attempts belong to an automation project, but their original automation could not be verified. They stay in automation history and are never assigned by guesswork.",
                    cx,
                ));
            for run in unassigned {
                let run_id = run.id;
                let status = run.status.clone();
                let opener_focus = self.automation_ui.planning_opener_focus(run_id, cx);
                section = section.child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().child(selectable(format!(
                            "Run {run_id} · {status} · owner unassigned"
                        ))))
                        .child(
                            quiet_button(format!("legacy-planning-attempt-{run_id}"), "Review")
                                .icon(assets::IconName::ArrowRight)
                                .tooltip(crate::i18n::tr(
                                    "Open this unassigned legacy planning attempt",
                                ))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.open_planning_attempt(run_id, window, cx)
                                }))
                                .track_focus(&opener_focus),
                        ),
                );
            }
            content = content.child(section);
        }
        col()
            .size_full()
            .flex_1()
            .min_h_0()
            .child(div().px_6().pt_3().child(self.automation_feedback(cx)))
            .child(content.into_any_element())
            .into_any_element()
    }

    /// All automation periods in one place, separate from project/topic results.
    pub(crate) fn automation_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = self
            .automation_ui
            .result_filter
            .filter(|id| self.store.automation(*id).is_some());
        let epoch = self.store.dirty_epoch();
        let plan = {
            let mut cache = self.automation_ui.result_order.borrow_mut();
            cache.refresh(epoch, filter, &self.store);
            let occurrences = self.store.all_occurrences();
            let rows = cache
                .indices
                .iter()
                .take(self.automation_ui.history_limit)
                .filter_map(|index| {
                    occurrences
                        .get(*index)
                        .map(|occurrence| (occurrence.id, *index))
                })
                .collect::<Vec<_>>();
            std::sync::Arc::new(AutomationResultsPlan::new(
                rows,
                cache.filtered_total,
                cache.all_total,
                cache.queued,
                cache.waiting,
                filter,
                self.automation_ui.history_limit,
            ))
        };

        // Reset only when the visible set/filter/limit changes. Unrelated saves
        // and read markers move dirty_epoch but must not discard list heights.
        // Full ordered visible identity: middle-row replacements or reorders must
        // invalidate measured heights, not only endpoint changes.
        let key = ResultListKey {
            filter,
            limit: plan.limit,
            ids: plan.rows.iter().map(|(id, _)| *id).collect(),
            items: plan.items.len(),
            structure: ResultListKey::structure_of(&plan.items),
        };
        let previous = self.automation_ui.result_list_key.borrow().clone();
        // Load more appends rows to the same filtered prefix. Splice instead of
        // reset so the visible row stays anchored and measured offsets survive.
        let append = previous.filter == filter
            && previous.limit < plan.limit
            && previous.items > 0
            && previous.ids.len() < plan.rows.len()
            && plan
                .rows
                .iter()
                .take(previous.ids.len())
                .map(|(id, _)| *id)
                .eq(previous.ids.iter().copied());
        let reset = key != previous && !append;
        if append {
            let prefix = 1 + previous.ids.len();
            self.automation_ui.result_list.splice(
                prefix..previous.items,
                plan.items.len().saturating_sub(prefix),
            );
        } else if reset {
            self.automation_ui
                .result_list
                .reset_with_uniform_height(plan.items.len(), px(RESULT_ROW_HEIGHT_HINT));
        }
        if append {
            // This API maps every item to Unmeasured while preserving measured
            // size hints; it does not reset the scroll anchor. The all-item
            // conversion is why it is limited to reset/append/width changes.
            let _ = self
                .automation_ui
                .result_list
                .clone()
                .with_uniform_item_height(px(RESULT_ROW_HEIGHT_HINT));
        }
        *self.automation_ui.result_list_key.borrow_mut() = key;
        let handle = self.automation_ui.scroll.offset().y.as_f32();
        let current = self
            .automation_ui
            .result_list
            .scroll_px_offset_for_scrollbar()
            .y
            .as_f32();
        let step = result_scroll_step(
            reset,
            handle,
            self.automation_ui.result_scroll_synced.get(),
            current,
            self.automation_ui.result_scroll_target.get(),
            self.automation_ui.result_scroll_attempts.get(),
        );
        match step {
            ResultScrollStep::Apply(offset) => {
                // `scroll_to(item_ix: 0, offset_in_item: large)` is clamped by
                // ListState to the first item's height. A relative pixel scroll
                // is the supported way to restore an arbitrary offset.
                self.automation_ui
                    .result_list
                    .scroll_by(px(current - offset));
                self.automation_ui.result_scroll_target.set(Some(offset));
                self.automation_ui.result_scroll_attempts.set(
                    self.automation_ui
                        .result_scroll_attempts
                        .get()
                        .saturating_add(1),
                );
            }
            ResultScrollStep::Settle { handle, synced } => {
                self.automation_ui
                    .scroll
                    .set_offset(point(px(0.), px(handle)));
                self.automation_ui.result_scroll_synced.set(synced);
                self.automation_ui.result_scroll_target.set(None);
                self.automation_ui.result_scroll_attempts.set(0);
            }
            ResultScrollStep::WriteBack { handle, synced } => {
                self.automation_ui
                    .scroll
                    .set_offset(point(px(0.), px(handle)));
                self.automation_ui.result_scroll_synced.set(synced);
            }
            ResultScrollStep::Idle => {}
        }

        let entity = cx.entity().downgrade();
        // A definite, full-height flex column is required: the inner ListState
        // resolves its viewport from this parent. A plain block div leaves the
        // list at zero height and paints no items.
        let hint_state = self.automation_ui.result_list.clone();
        let hint_width = self.automation_ui.result_list_width.clone();
        col()
            .on_children_prepainted(move |bounds, _, _| {
                // Width changes make ListState drop every cached height hint.
                // Restore them only on that transition (or the first paint),
                // not after every frame, so measured rows are not re-measured.
                let width = bounds.first().map(|bounds| bounds.size.width.as_f32());
                if width.is_some() && hint_width.get() != width {
                    hint_width.set(width);
                    let _ = hint_state
                        .clone()
                        .with_uniform_item_height(px(RESULT_ROW_HEIGHT_HINT));
                }
            })
            .id("automation-results-scroll")
            .w_full()
            .h_full()
            .flex_1()
            .min_h_0()
            .child(
                list(
                    self.automation_ui.result_list.clone(),
                    move |index, _, cx| {
                        let Some(entity) = entity.upgrade() else {
                            return div().into_any_element();
                        };
                        entity.update(cx, |app, cx| app.automation_results_item(&plan, index, cx))
                    },
                )
                .w_full()
                .flex_1()
                .min_h_0(),
            )
            .map(observed)
            .into_any_element()
    }

    fn automation_results_header(
        &self,
        plan: &AutomationResultsPlan,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let heading = match plan.filter {
            Some(_) => format!("{} / {}", plan.total, plan.all_total),
            None => plan.total.to_string(),
        };
        let mut panel = col().w_full().min_w_0().p_6().gap_4().child(
            row()
                .w_full()
                .min_w_0()
                .justify_between()
                .flex_wrap()
                .gap_3()
                .child(
                    row()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("automation-results-title")
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(selectable("Automation results"))
                                .map(observed),
                        )
                        .child(chip(heading, colors.muted, cx).id("automation-results-count")),
                )
                .child(self.automation_results_filter_control(cx)),
        );
        if plan.total > 0 {
            if plan.queued > 0 || plan.waiting > 0 {
                panel = panel.child(overview_note(
                    format!(
                        "Automation slots: {} of {} running · {} queued · {} waiting to retry. {}. Automation and research queues are independent.",
                        self.automation_slots_used(),
                        self.store.automation_concurrency_limit(),
                        plan.queued,
                        plan.waiting,
                        crate::execution_eligibility::automation_slot_occupant_summary(&self.store)
                    ),
                    cx,
                ));
            }
        }
        panel.into_any_element()
    }

    fn automation_results_item(
        &self,
        plan: &AutomationResultsPlan,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match plan.items[index] {
            AutomationResultsItem::Header => self.automation_results_header(plan, cx),
            AutomationResultsItem::Row(row) => {
                let (id, position) = plan.rows[row];
                let occurrence = self
                    .store
                    .all_occurrences()
                    .get(position)
                    .filter(|occurrence| occurrence.id == id)
                    .or_else(|| self.store.occurrence(id));
                let Some(occurrence) = occurrence else {
                    return div().into_any_element();
                };
                div()
                    .w_full()
                    .min_w_0()
                    .px_6()
                    .pb_2()
                    .child(self.automation_occurrence_row(occurrence, true, cx))
                    .into_any_element()
            }
            AutomationResultsItem::EmptyAll => div()
                .p_6()
                .child(overview_note(
                    "No automation runs yet. Create or enable an automation to collect periods here.",
                    cx,
                ))
                .into_any_element(),
            AutomationResultsItem::EmptyFiltered => div()
                .p_6()
                .child(overview_note(
                    "No periods for this automation yet. Pick another automation or clear the filter.",
                    cx,
                ))
                .into_any_element(),
            AutomationResultsItem::LoadMore => div()
                .px_6()
                .pb_6()
                .child(
                    quiet_button(
                        "load-more-automation-results",
                        format!(
                            "Load more · {} remaining",
                            plan.total.saturating_sub(plan.limit)
                        ),
                    )
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.automation_ui.history_limit += 20;
                        cx.notify();
                    })),
                )
                .into_any_element(),
        }
    }

    fn automation_results_filter_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.automation_ui.result_filter;
        let label = selected
            .and_then(|id| self.store.automation(id))
            .map(|definition| definition.name.clone())
            .unwrap_or_else(|| "All automations".into());
        let mut definitions: Vec<_> = self.store.automations().iter().collect();
        definitions.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let options: Vec<(Option<u64>, String)> =
            std::iter::once((None, "All automations".to_string()))
                .chain(
                    definitions
                        .into_iter()
                        .map(|definition| (Some(definition.id), definition.name.clone())),
                )
                .collect();
        let entity = cx.entity().downgrade();
        quiet_button("automation-results-filter", label)
            .dropdown_caret(true)
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(palette(cx).accent))
            .bg(rgb(palette(cx).accent_surface))
            .tooltip(crate::i18n::tr("Filter results by automation"))
            .accessibility_label(crate::i18n::tr("Filter results by automation"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for (id, name) in &options {
                    let value = *id;
                    let entity = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(crate::i18n::tr(name.clone()))
                            .checked(selected == value)
                            .on_click(move |_, _, cx| {
                                let _ = entity.update(cx, |app, cx| {
                                    app.automation_ui.result_filter = value;
                                    app.automation_ui.history_limit = 20;
                                    app.automation_ui.scroll.set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn automation_detail(&self, id: u64, cx: &mut Context<Self>) -> AnyElement {
        let Some(definition) = self.store.automation(id) else {
            return self.automation_list(cx);
        };
        let colors = palette(cx);
        let description = wrapped_tooltip(if definition.shape.is_quick() {
            "One informational answer per period, saved in Automations without creating a project, topic or planning chain."
        } else {
            "Each period repeats the approved research plan and saves its results in Automations."
        });
        let active = self.store.automation_active(id).map(|o| o.id);
        let mut actions = row()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .flex_shrink_0()
            .ml_auto();
        if definition.status == DefinitionStatus::Draft {
            actions = actions.child(
                primary_button("enable-draft-automation", "Review and enable")
                    .icon(assets::IconName::Check)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.record_origin();
                        app.edit_automation(id, window, cx)
                    })),
            );
        }
        if let Some(occurrence) = active {
            actions = actions.child(
                danger_button("stop-automation", "Stop this run")
                    .icon(assets::IconName::CircleX)
                    .tooltip(crate::i18n::tr("Cancel the active period and its scheduled retries; future triggers continue."))
                    .on_click(cx.listener(move |app, _, _, cx| app.stop_automation_now(id, cx))),
            );
            let _ = occurrence;
        }
        let lifecycle_status = definition.status;
        let run_enabled =
            definition.approval_current() && lifecycle_status != DefinitionStatus::Archived;
        if lifecycle_status != DefinitionStatus::Archived {
            actions = match lifecycle_status {
                DefinitionStatus::Enabled => actions.child(
                    button("detail-pause-automation", "Pause")
                        .icon(assets::IconName::Pause)
                        .tooltip(crate::i18n::tr("Stop future triggers and cancel unstarted requests. A running period can finish."))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.pause_automation_ui(id, cx)
                        })),
                ),
                DefinitionStatus::Paused | DefinitionStatus::NeedsAttention => actions.child(
                    button("detail-resume-automation", "Resume schedule")
                        .icon(assets::IconName::Power)
                        .tooltip(crate::i18n::tr("Enable again from now; paused time is not backfilled."))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.resume_automation_schedule(id, cx)
                        })),
                ),
                DefinitionStatus::Draft => actions.child(
                    button("detail-pause-automation", "Pause")
                        .icon(assets::IconName::Pause)
                        .disabled(true)
                        .tooltip(crate::i18n::tr("Enable this automation before pausing it.")),
                ),
                DefinitionStatus::Archived => actions,
            };
            actions = actions.child(
                button("detail-run-automation", "Run manually")
                    .icon(assets::IconName::Play)
                    .disabled(!run_enabled)
                    .tooltip(crate::i18n::tr(if run_enabled {
                        "Queue one manual period. The schedule does not move."
                    } else {
                        "Review and enable this version before running it."
                    }))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.run_automation_now(id, cx)
                    })),
            );
        }
        // Configuration lives behind one Settings dialog. Edit and Replan sit in
        // that dialog next to the settings they change, so the page keeps only
        // execution actions.
        actions = actions.child(
            button("automation-settings", "Settings")
                .icon(assets::IconName::Settings2)
                .tooltip(crate::i18n::tr(
                    "Review the task, schedule, run limits and approved execution snapshot.",
                ))
                .on_click(
                    cx.listener(move |app, _, window, cx| app.open_automation_settings(window, cx)),
                ),
        );
        // Copy and Archive are deliberately not surfaced yet. The handlers stay
        // for the list-level workflows that will own them.

        let mut panel = col()
            .size_full()
            .flex_1()
            .h_full()
            .w_full()
            .min_h_0()
            .min_w_0()
            .id("automation-detail-scroll")
            .track_scroll(&self.automation_ui.scroll)
            .overflow_y_scroll()
            .p_6()
            .gap_4()
            .items_stretch();
        panel = panel
            // Back is the app-level breadcrumb action; the page does not repeat it.
            .child(
                row()
                    .min_w_0()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_4()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(
                                row().flex_wrap().gap_3()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_lg()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .line_height(relative(1.3))
                                            .child(selectable(definition.name.clone())),
                                    )
                                    .child(
                                        chip(definition.shape.label(), colors.muted, cx)
                                            .bg(rgb(colors.tag_surface))
                                            .id("automation-detail-shape")
                                            .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(description.clone()).build(w, cx)),
                                    )
                                    .child(chip(
                                        definition.status.label(),
                                        crate::views::stage_color_for_definition(definition.status, cx),
                                        cx,
                                    ).bg(rgb(colors.tag_surface))),
                            )
                            .child(overview_meta_line(definition, cx)),
                    )
                    .child(actions),
            )
            // Planning is durable: a closed wizard, a list visit and a restart
            // keep the state and its review path visible.
            .when(
                self.effective_planning_state(id)
                    != crate::automation_planning_state::AutomationPlanningState::None,
                |d| {
                    let state = self.effective_planning_state(id);
                    let (tone, title, body, action) = match state {
                        crate::automation_planning_state::AutomationPlanningState::Planning => (
                            crate::views::NoticeTone::Info,
                            "Planning the research plan…",
                            "You can leave this page; planning continues in the background. When it finishes, review the generated goals and steps before enabling this draft.",
                            "Review planning",
                        ),
                        crate::automation_planning_state::AutomationPlanningState::Understanding => (
                            crate::views::NoticeTone::Info,
                            "Understanding your research…",
                            "You can leave this page. Review the short understanding when it is ready; goals and tasks are generated only after confirmation.",
                            "Review understanding",
                        ),
                        crate::automation_planning_state::AutomationPlanningState::UnderstandingReady => (
                            crate::views::NoticeTone::Info,
                            "Research understanding ready",
                            "Confirm the direction or refine it before generating goals and tasks.",
                            "Review understanding",
                        ),
                        crate::automation_planning_state::AutomationPlanningState::PlanReady => (
                            crate::views::NoticeTone::Info,
                            "Plan ready to review",
                            "The planner finished this request. Review the goals and steps before enabling the draft; nothing runs until you approve it.",
                            "Review plan",
                        ),
                        _ => (
                            crate::views::NoticeTone::Warning,
                            "Planning needs attention",
                            "This draft has a planning request that did not produce a reviewed plan. Review it and retry against the same request; the saved draft stays editable.",
                            "Review or retry",
                        ),
                    };
                    d.child(
                        col().gap_2().child(crate::views::notice_panel(tone, title, body, cx))
                            .child(
                                quiet_button("review-automation-planning", action)
                                    .icon(assets::IconName::ListOrdered)
                                    .tooltip(crate::i18n::tr("Return to the planning step and review or retry the saved request."))
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        app.review_automation_planning(id, window, cx)
                                    })),
                            ),
                    )
                },
            )
            // Feedback belongs at the top of the content, never between actions.
            .child(self.automation_feedback(cx))
            // Attention is about this automation's state, so it stays visible
            // even while the settings are folded away.
            .when_some(definition.attention_reason.clone(), |d, reason| {
                d.child(crate::views::notice(
                    crate::views::NoticeTone::Warning,
                    reason,
                    cx,
                ))
            });
        // The history heading carries its own compact separator.
        //
        // History is a compact, newest-first list. Each row opens its result in
        // a dialog; nothing expands inside the page.
        // In live mode the indexed reader owns the visible page order and
        // pagination. The in-memory store remains the row payload source, but
        // the page query is the actual history path (no full-history scan).
        let paged_ids: Option<Vec<u64>> = self
            .history_cache
            .get(&id)
            .filter(|cache| !cache.rows.is_empty())
            .map(|cache| cache.rows.iter().map(|row| row.id).collect());
        let paged_total = self
            .history_cache
            .get(&id)
            .map(|cache| cache.total)
            .unwrap_or(0);
        let mut occurrences: Vec<_> = match &paged_ids {
            Some(ids) => ids
                .iter()
                .filter_map(|id| self.store.occurrence(*id))
                .collect(),
            None => self
                .store
                .all_occurrences()
                .iter()
                .filter(|o| o.automation_id == id)
                .collect(),
        };
        if paged_ids.is_none() {
            occurrences.sort_by(|a, b| compare_newest_first(a, b));
        }
        let total = if paged_ids.is_some() {
            paged_total.max(occurrences.len())
        } else {
            occurrences.len()
        };
        // The detail page shows a short, newest-first preview. The complete
        // timeline lives in Automation results with this automation filtered.
        let shown: Vec<_> = occurrences
            .iter()
            .take(DETAIL_HISTORY_LIMIT)
            .copied()
            .collect();
        if occurrences.is_empty() {
            panel = panel.child(overview_note(
                "No runs yet. Enabling or Run manually will create the first period.",
                cx,
            ));
        } else {
            let shown_count = shown.len();
            panel = panel.child(
                row()
                    .w_full()
                    .justify_between()
                    .gap_3()
                    .items_center()
                    .border_t_1()
                    .border_color(rgb(colors.subtle_line))
                    .pt_2()
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(selectable(format!("History · {total}"))),
                            )
                            .when(total > shown_count, |d| {
                                d.child(
                                    muted(format!("Showing latest {shown_count}"), cx)
                                        .text_sm(),
                                )
                            }),
                    )
                    .when(total > shown_count, |d| {
                        d.child(
                            quiet_button("view-all-automation-history", "View all")
                                .icon(assets::IconName::ArrowRight)
                                .tooltip(crate::i18n::tr(
                                    "Open all runs for this automation in Automation results",
                                ))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.record_origin();
                                    app.automation_ui.result_filter = Some(id);
                                    app.automation_ui.history_limit = 20;
                                    app.automation_ui.scroll.set_offset(point(px(0.), px(0.)));
                                    app.navigate(Scope::AutomationRuns, window, cx);
                                })),
                        )
                    }),
            );
            let mut history = col().gap_2().w_full().min_w_0();
            for occurrence in shown {
                history = history.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .child(self.automation_occurrence_row(occurrence, false, cx)),
                );
            }
            panel = panel.child(history);
        }
        panel.map(observed).into_any_element()
    }

    /// Read-only settings in a modal. Edit and Replan live here because they act
    /// on exactly these settings, which keeps the page itself about runs.
    pub(crate) fn automation_settings_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.automation_ui.selected else {
            return div().into_any_element();
        };
        let Some(definition) = self.store.automation(id) else {
            return div().into_any_element();
        };
        let colors = palette(cx);
        let paused = definition.status == DefinitionStatus::Paused;
        let archived = definition.status == DefinitionStatus::Archived;
        let next = next_trigger_labels(definition, Self::automation_now());
        let mut attempts: Vec<(u32, u64, String)> = self
            .store
            .research_requests()
            .iter()
            .filter(|request| request.automation_id == Some(id))
            .flat_map(|request| {
                self.store
                    .request_attempts(request.id)
                    .into_iter()
                    .map(move |run| (request.revision, run.id, run.status.clone()))
            })
            .collect();
        let show_plan_history =
            definition.shape == AutomationShape::Research || !attempts.is_empty();
        attempts.sort_by_key(|(revision, run, _)| (*revision, *run));
        let mut plan_history = col()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(rgb(colors.subtle_line))
            .id("planning-attempt-history")
            .child(overview_heading("Plan versions"));
        if attempts.is_empty() {
            plan_history = plan_history.child(overview_note("No planning attempts yet.", cx));
        } else {
            plan_history = plan_history.child(overview_note(
                "Read-only planning history. Saved planner output is not a research report.",
                cx,
            ));
            for (revision, run_id, status) in attempts {
                let opener_focus = self.automation_ui.planning_opener_focus(run_id, cx);
                plan_history = plan_history.child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().child(selectable(format!(
                            "Revision {revision} · run {run_id} · {status}"
                        ))))
                        .child(
                            quiet_button(format!("planning-attempt-{run_id}"), "Review")
                                .icon(assets::IconName::ArrowRight)
                                .tooltip(crate::i18n::tr("Open this planning attempt"))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.open_planning_attempt(run_id, window, cx)
                                }))
                                .track_focus(&opener_focus),
                        ),
                );
            }
        }
        let mut body = col().id("automation-settings-body").flex_1().min_h_0().overflow_y_scroll().gap_3()
            .track_scroll(&self.automation_ui.settings_scroll)
            .child(col().gap_2()
                .child(overview_heading("What it does"))
                .child(overview_body(definition.objective.clone(), cx)
                    .id("automation-objective").map(observed)))
            .child(col().gap_2()
                .child(overview_heading("Expected result"))
                .child(overview_body(definition.expected_result.clone(), cx)))
            .when_some(
                definition
                    .template
                    .as_ref()
                    .filter(|_| definition.shape == AutomationShape::Research),
                |d, template| {
                    d.child(overview_heading("Approved research plan"))
                        .child(overview_body(
                            format!(
                                "{} goal(s) · runs unchanged each period; no replanning\n{}",
                                template.goals.len(),
                                template.summary()
                            ),
                            cx,
                        ))
                },
            )

            .child(
                row().items_center().gap_2()
                    .child(overview_heading("Next runs"))
                    .when(paused, |d| {
                        d.child(chip(
                            "Paused",
                            crate::views::stage_color_for_definition(definition.status, cx),
                            cx,
                        ))
                    }),
            )
            .child(
                if paused {
                    crate::views::observed(
                        overview_note(
                            "Nothing runs until you resume. Resuming schedules the next run from that moment, and time spent paused is not backfilled.",
                            cx,
                        )
                        .id("next-runs-paused"),
                    )
                } else if archived {
                    overview_note("Archived — this automation no longer runs.", cx)
                        .into_any_element()
                } else {
                    overview_body(
                        if next.is_empty() { "No future trigger".into() } else { next.join("\n") },
                        cx,
                    )
                    .into_any_element()
                },
            )
            .child(
                col().gap_2().pt_3().border_t_1().border_color(rgb(colors.subtle_line))
                    .child(row().items_center().gap_1()
                        .child(overview_heading("Run limits"))
                        .child(tool_icon("automation-policy-help", assets::IconName::CircleQuestionMark,
                            "About run limits").tooltip(crate::i18n::tr(wrapped_tooltip(&run_policy_summary(&definition.policy))))))
                    .child(row().flex_wrap().gap_2()
                        .child(chip(format!("Timeout: {}", human_duration(definition.policy.timeout_seconds)), colors.text, cx).bg(rgb(colors.tag_surface)))
                        .child(chip(format!("Pause after {} consecutive failures", definition.policy.max_consecutive_failures), colors.text, cx).bg(rgb(colors.tag_surface))))
                    .child(overview_note(match definition.policy.catch_up {
                        CatchUp::LatestOnly => format!("Catch up: latest missed run, within {}", human_duration(definition.policy.allowed_delay_seconds)),
                        CatchUp::SkipAll => "Catch up: skip all missed runs".into(),
                    }, cx)),
            )
            .child(
                col().gap_2().pt_3().border_t_1().border_color(rgb(colors.subtle_line))
                    .child(row().items_center().justify_between().gap_2()
                        .w_full().pr_2()
                        .child(overview_heading("Completion notification"))
                        .child(
                            Switch::new("automation-settings-notify-completion")
                                .checked(definition.policy.notify_on_completion)
                                .flex_shrink_0()
                                .accessibility_label(crate::i18n::tr("Notify when this automation finishes"))
                                .tooltip(crate::i18n::tr("Sends a short completion summary to the configured channel. Global completion notifications must also be enabled in Settings > Publishing."))
                                .on_click(cx.listener(move |app, enabled, _, cx| {
                                    app.set_automation_notification(id, *enabled, cx);
                                }))
                        )
                    )
                    .when(!self.store.notification_config().enabled, |d| {
                        d.child(overview_note("Global completion notifications are off in Settings > Publishing; no message is sent until they are enabled.", cx))
                    }),
            )
            .when(!definition.shape.is_quick(), |d| {
                d.child(
                    col().gap_2().pt_3().border_t_1().border_color(rgb(colors.subtle_line))
                        .child(row().items_center().justify_between().gap_2()
                            .w_full().pr_2()
                            .child(overview_heading("GitHub sync"))
                            .child(
                                Switch::new("automation-settings-sync-report")
                                    .checked(definition.policy.sync_final_report)
                                    .flex_shrink_0()
                                    .accessibility_label(crate::i18n::tr("Sync final report to GitHub"))
                                    .tooltip(crate::i18n::tr("Publishes this automation's final report to the configured repository. Automatic publishing and a repository must also be enabled in Settings > Publishing."))
                                    .on_click(cx.listener(move |app, enabled, _, cx| {
                                        app.set_automation_publish(id, *enabled, cx);
                                    }))
                            )
                        )
                        .when(!self.store.report_publishing().automatic || self.store.report_publishing().repository.is_empty(), |d| {
                            d.child(overview_note("Automatic publishing or the repository is not configured in Settings > Publishing; no report will be synced until both are set.", cx))
                        }),
                )
            })
            .child(
                col().gap_2().pt_3().border_t_1().border_color(rgb(colors.subtle_line))
                    .child(row().items_center().justify_between().gap_2()
                        .w_full().pr_2()
                        .child(overview_heading("Authorized external actions"))
                        .child(
                            Switch::new("automation-settings-external-actions")
                                .checked(definition.policy.allow_external_actions)
                                .flex_shrink_0()
                                .accessibility_label(crate::i18n::tr("Allow authorized external actions"))
                                .tooltip(crate::i18n::tr("Allows the agent to perform external modifications explicitly authorized in this automation's instructions instead of running read-only."))
                                .on_click(cx.listener(move |app, enabled, _, cx| {
                                    app.set_automation_external_actions(id, *enabled, cx);
                                }))
                        )
                    )
                    .child(overview_note(
                        if definition.policy.allow_external_actions {
                            "Enabled: the agent may perform external modifications explicitly authorized in the task instructions."
                        } else {
                            "Off by default (read-only): the agent will not modify external systems even if instructions mention changes."
                        },
                        cx,
                    )),
            )
            .child(
                col().gap_2().pt_3().border_t_1().border_color(rgb(colors.subtle_line))
                    .child(overview_heading("Log storage"))
                    .child(overview_note(
                        format!("Log retention: {} days", definition.policy.log_retention_days),
                        cx,
                    ))
                    .child(
                        row().gap_2()
                            .child(
                                quiet_button("automation-cleanup-preview", "Log cleanup preview")
                                    .icon(assets::IconName::ListOrdered)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.automation_cleanup_preview(id, cx)
                                    })),
                            )
                            .when(
                                self.automation_ui.cleanup_reviewed
                                    && self.automation_ui.cleanup_occurrences > 0,
                                |d| {
                                    d.child(
                                        primary_button("automation-cleanup-apply", "Clear old detailed logs")
                                            .icon(assets::IconName::Archive)
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                app.automation_cleanup_apply(id, cx)
                                            })),
                                    )
                                },
                            ),
                    )
                    .when(!self.automation_ui.cleanup_preview.is_empty(), |d| {
                        d.child(overview_note(self.automation_ui.cleanup_preview.clone(), cx))
                    }),
            );
        if let Some(approval) = &definition.approval {
            let required = definition
                .template
                .as_ref()
                .map(|template| template.kinds())
                .unwrap_or_else(|| vec![crate::research::ResearchKind::Advise]);
            let mut execution = col().pt_3().gap_2().border_t_1().border_color(rgb(colors.subtle_line))
                .child(row().items_center().gap_1()
                    .child(overview_heading("Execution"))
                    .child(tool_icon("automation-execution-help", assets::IconName::CircleQuestionMark,
                        "About approved execution settings")
                        .tooltip(crate::i18n::tr(wrapped_tooltip("Each period uses the approved agent and model shown here. Global model changes do not alter this automation. Editing the plan or agent creates a new version that requires approval.")))));
            for (index, stage) in ResearchKinds::labels().iter().enumerate() {
                if index == 0
                    || !crate::research::ResearchKind::ALL
                        .get(index)
                        .is_some_and(|kind| required.contains(kind))
                {
                    continue;
                }
                let agent = approval.agents[index]
                    .clone()
                    .unwrap_or_else(|| self.store.research_config().default_agent.clone());
                execution = execution.child(
                    row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(label(*stage, cx))
                        .child(metadata_tag(
                            format!("automation-execution-agent-{index}"),
                            "Agent",
                            agent.to_string(),
                            cx,
                        ))
                        .child(metadata_tag(
                            format!("automation-execution-model-{index}"),
                            "Model",
                            approval.models[index].clone(),
                            cx,
                        )),
                );
            }
            body = body.child(execution);
        }
        if show_plan_history {
            body = body.child(plan_history.map(observed));
        }

        let footer = row().justify_between().items_center().gap_2()
            .child(
                if definition.shape == AutomationShape::Research && !archived {
                    quiet_button("replan-automation", "Replan")
                        .icon(assets::IconName::RefreshCw)
                        .tooltip(crate::i18n::tr("Plan the research again once. The new plan starts a new version you must approve."))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.record_origin();
                            let _ = app.close_settings_overlay();
                            app.replan_automation(id, window, cx);
                        }))
                        .into_any_element()
                } else {
                    div().into_any_element()
                },
            )
            .child(
                row().gap_2()
                    .child(
                        button("close-automation-settings", "Close")
                            .on_click(cx.listener(|app, _, window, cx| app.close_automation_settings(window, cx))),
                    )
                    .when(!archived, |d| {
                        d.child(
                            primary_button("edit-automation", "Edit")
                                .icon(assets::IconName::Pencil)
                                .tooltip(crate::i18n::tr("Create a new version. You must review and enable it again."))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.record_origin();
                                    let _ = app.close_settings_overlay();
                                    app.edit_automation(id, window, cx);
                                })),
                        )
                    }),
            );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(
                col()
                    .w(px(680.))
                    .max_w_full()
                    .max_h(relative(0.9))
                    .p_6()
                    .gap_4()
                    .map(|d| crate::appearance::floating_surface(d, cx))
                    .child(
                        row()
                            .justify_between()
                            .items_start()
                            .gap_4()
                            .child(
                                row()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_x_3()
                                    .gap_y_1()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(selectable("Settings")),
                                    )
                                    .child(
                                        muted(schedule_summary(&definition.schedule), cx)
                                            .text_sm()
                                            .id("automation-settings-schedule")
                                            .map(observed),
                                    ),
                            )
                            .child(
                                tool_icon(
                                    "close-automation-settings-icon",
                                    assets::IconName::Close,
                                    "Close settings",
                                )
                                .on_click(cx.listener(
                                    |app, _, window, cx| app.close_automation_settings(window, cx),
                                )),
                            ),
                    )
                    .child(body.map(observed))
                    .child(footer),
            )
            .focus_trap("automation-settings-focus", &self.modal_focus)
            .into_any_element()
    }

    fn automation_occurrence_row(
        &self,
        occurrence: &AutomationOccurrence,
        show_automation: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let id = occurrence.id;
        let epoch = self.store.dirty_epoch();
        self.automation_ui
            .run_index
            .borrow_mut()
            .ensure(epoch, &self.store);
        let evidence_gap = {
            let index = self.automation_ui.run_index.borrow();
            crate::result_presentation::present_occurrence_indexed(
                &self.store,
                occurrence,
                index.index(),
            )
            .notice
            .is_some()
        };
        let status = crate::i18n::tr_string(occurrence.status.label());
        let color = occurrence_status_color(occurrence.status, &colors);
        // Latest activity is the shared presentation key: a retry request first,
        // then actual start, manual request, scheduled trigger or reference time.
        let activity = occurrence_activity(occurrence);
        let when = format_in_zone_precise(activity.utc, &occurrence.timezone);
        let activity_text = format!("{} {when}", crate::i18n::tr_string(activity.kind.label()));
        let definition = show_automation
            .then(|| self.store.automation(occurrence.automation_id))
            .flatten();
        let tint = definition.map(|_| {
            self.automation_ui.result_tints.tint(
                occurrence.automation_id,
                gpui_kit::component::Theme::global(cx).is_dark(),
            )
        });
        // The trigger and the skipped-period count are secondary facts: an icon
        // keeps them out of the row's reading order without hiding them.
        let (trigger_icon, trigger_name, trigger_label) = match occurrence.source {
            crate::automation::TriggerSource::Manual => {
                (assets::IconName::MousePointerClick, "Manual run", "Manual")
            }
            crate::automation::TriggerSource::Scheduled => (
                assets::IconName::CalendarClock,
                "Scheduled run",
                "Scheduled",
            ),
        };
        let definition_name = definition
            .map(|definition| definition.name.clone())
            .unwrap_or_else(|| "Automation period".into());
        let mut row_label =
            crate::i18n::tr_string(&format!("{activity_text} · {status} · {definition_name}"));
        if evidence_gap {
            row_label.push_str(&format!(" · {}", crate::i18n::tr_result_gap_summary()));
        }
        let trigger_hint = if occurrence.skipped_count > 0 {
            format!(
                "{trigger_name} · {} earlier periods were summarized",
                occurrence.skipped_count
            )
        } else {
            trigger_name.into()
        };
        // Keep the action outside the flexible text column. Metadata can wrap
        // independently instead of pushing the only explicit action offscreen.
        let mut body = col().flex_1().min_w_0().gap_1();
        if let (Some(definition), Some(tint)) = (definition, tint) {
            body = body.child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgb(colors.side))
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.secondary))
                            .child(selectable(definition.shape.label())),
                    )
                    .child(
                        div()
                            .id(format!("occurrence-name-{id}"))
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(tint.text))
                            .truncate()
                            .tooltip({
                                let name = definition.name.clone();
                                move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(name.clone())
                                        .build(window, cx)
                                }
                            })
                            .child(selectable(definition.name.clone()))
                            .map(observed),
                    ),
            );
        }
        body = body.child(
            row()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .id(format!("occurrence-activity-{id}"))
                        .min_w_0()
                        .text_sm()
                        .child(selectable(activity_text))
                        .map(observed),
                )
                .child(
                    div()
                        .id(format!("occurrence-trigger-{id}"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_color(rgb(colors.muted))
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(crate::i18n::tr(
                                trigger_hint.clone(),
                            ))
                            .build(window, cx)
                        })
                        .child(gpui_kit::component::Icon::new(trigger_icon).size(px(14.)))
                        .child(div().text_size(px(11.)).child(selectable(trigger_label)))
                        .map(observed),
                )
                .child(
                    div()
                        .id(format!("occurrence-status-{id}"))
                        .aria_label(crate::i18n::tr(status.clone()))
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(color))
                        .child(selectable(status))
                        .map(observed),
                )
                .when(evidence_gap, |d| {
                    d.child(crate::views::evidence_gap_tag(
                        format!("automation-occurrence-evidence-gap-{id}"),
                        crate::i18n::tr_result_gap_summary(),
                        cx,
                    ))
                }),
        );
        row()
            .id(format!("automation-occurrence-{id}"))
            .aria_label(crate::i18n::tr(row_label))
            .w_full()
            .min_w_0()
            .px_2()
            .py_2()
            .gap_2()
            .items_center()
            .rounded(px(crate::appearance::GROUP_RADIUS))
            .bg(rgb(colors.panel))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(colors.hover)))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(8.))
                    .h(px(8.))
                    .rounded_full()
                    .when(!occurrence.unread, |d| d.opacity(0.0))
                    .bg(rgb(colors.accent)),
            )
            .child(body)
            .child(
                div().flex_shrink_0().child(
                    tool_icon(
                        format!("open-occurrence-{id}"),
                        assets::IconName::ChevronRight,
                        "Open this period's result",
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_occurrence_result(id, window, cx)
                    })),
                ),
            )
            .on_click(
                cx.listener(move |app, _, window, cx| app.open_occurrence_result(id, window, cx)),
            )
            .map(observed)
            .into_any_element()
    }

    /// The result dialog has one scroll container. The selected document
    /// renders into that flow instead of creating a nested reader per report.
    fn automation_report_reader(&self, key: String, markdown: String) -> AnyElement {
        use gpui_kit::base::text::TextView;
        TextView::markdown(key, markdown)
            .markdown_extensions(crate::rich_markdown::extensions())
            .w_full()
            .on_link_click(|url, _, _, cx| {
                if url.starts_with("https://") || url.starts_with("http://") {
                    cx.open_url(url);
                }
            })
            .into_any_element()
    }

    fn automation_report_section(
        &self,
        key: String,
        markdown: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (body, appendix) = crate::result_presentation::split_report_appendix(&markdown);
        let appendix = appendix.map(str::to_string);
        let disclosure_id = format!("automation-appendix-{key}");
        let expanded = self
            .automation_ui
            .expanded_appendices
            .contains(&disclosure_id);
        let mut section = col()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(self.automation_report_reader(format!("{key}-body"), body.to_string()));
        if let Some(appendix) = appendix {
            let toggle_id = disclosure_id.clone();
            section = section.child(
                quiet_button(disclosure_id, "Appendix")
                    .self_start()
                    .px_0()
                    .icon(if expanded {
                        assets::IconName::ChevronDown
                    } else {
                        assets::IconName::ChevronRight
                    })
                    .tooltip(crate::i18n::tr(if expanded {
                        "Hide detailed verification notes"
                    } else {
                        "Show detailed verification notes"
                    }))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if !app.automation_ui.expanded_appendices.remove(&toggle_id) {
                            app.automation_ui
                                .expanded_appendices
                                .insert(toggle_id.clone());
                        }
                        cx.notify();
                    })),
            );
            if expanded {
                section = section
                    .child(self.automation_report_reader(format!("{key}-appendix"), appendix));
            }
        }
        section.into_any_element()
    }

    fn result_owner_title(&self, owner: &str) -> String {
        for task in self.store.tasks() {
            let prefix = format!("{} · ", self.store.identifier(task));
            if let Some(title) = owner.strip_prefix(&prefix) {
                return title.to_string();
            }
        }
        owner.to_string()
    }

    fn automation_selected_result_doc(
        &self,
        presentation: &crate::result_presentation::ResultPresentation,
    ) -> Option<AutomationResultDoc> {
        if let Some(key) = &self.automation_ui.selected_result_doc {
            if let Some(task_id) = key
                .strip_prefix("step-")
                .and_then(|value| value.parse::<u64>().ok())
                && self.store.task(task_id).is_some()
            {
                return Some(AutomationResultDoc::Step(task_id));
            }
        }
        default_automation_result_doc(presentation)
    }

    fn automation_step_run(
        &self,
        occurrence: &AutomationOccurrence,
        task_id: u64,
    ) -> Option<&crate::domain::AgentRun> {
        self.store
            .runs()
            .iter()
            .filter(|run| {
                run.automation_occurrence_id == Some(occurrence.id) && run.task_id == task_id
            })
            .filter(|run| {
                matches!(run.status.as_str(), "Succeeded" | "Blocked")
                    && (!run.output.trim().is_empty() || self.store.run_body_is_lazy(run.id))
            })
            .max_by_key(|run| run.id)
    }

    fn automation_occurrence_detail(
        &self,
        id: u64,
        presentation: &crate::result_presentation::ResultPresentation,
        _reader_height: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(occurrence) = self.store.occurrence(id) else {
            return div().into_any_element();
        };
        let colors = palette(cx);
        let mut panel = col()
            .id("automation-occurrence-detail")
            .p_4()
            .gap_3()
            .rounded(px(crate::appearance::GROUP_RADIUS))
            .bg(rgb(colors.side));
        let mut retry_button = self.automation_retry_button(occurrence, cx);
        if let Some(reason) = &occurrence.reason {
            if occurrence.status == OccurrenceStatus::WaitingRetry
                && reason.code == crate::automation::SkipCode::RetryScheduled
            {
                panel = panel.child(crate::views::notice_panel(
                    crate::views::NoticeTone::Info,
                    "Retrying automatically",
                    "The previous attempt did not finish. The retry will start automatically; no action is needed.",
                    cx,
                ));
            } else {
                let tone = crate::views::NoticeTone::Warning;
                let tone_color = tone.color(&colors);
                panel = panel.child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .p_3()
                        .rounded(px(crate::appearance::GROUP_RADIUS))
                        .border_1()
                        .border_color(rgb(tone_color))
                        .bg(rgb(tone.surface(&colors)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(rgb(tone_color))
                                .child(selectable(reason.detail.clone())),
                        )
                        .when_some(retry_button.take(), |d, button| {
                            d.child(div().flex_shrink_0().child(button))
                        }),
                );
            }
        }
        if let Some(button) = retry_button.take() {
            panel = panel.child(row().w_full().justify_end().child(button));
        }
        if let Some(definition) = self.store.automation(occurrence.automation_id)
            && definition.version != occurrence.definition_version
        {
            let explanation = wrapped_tooltip(&format!(
                "This result used version {}. The current automation is version {}. Retrying keeps the original plan. To use the current settings, close this result and choose Run manually.",
                occurrence.definition_version, definition.version,
            ));
            panel = panel.child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        chip(
                            format!("Saved version {}", occurrence.definition_version),
                            colors.muted,
                            cx,
                        )
                        .id("automation-saved-version")
                        .tooltip(move |w, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(explanation.clone())
                                .build(w, cx)
                        }),
                    )
                    .child(label(format!("Current version {}", definition.version), cx)),
            );
        }
        if occurrence.status == OccurrenceStatus::Queued {
            panel = panel.child(overview_note(
                format!(
                    "Waiting for an automation slot. {} of {} slots are in use; this starts automatically. {}.",
                    self.automation_slots_used(),
                    self.store.automation_concurrency_limit(),
                    crate::execution_eligibility::automation_slot_occupant_summary(&self.store)
                ),
                cx,
            ));
        }
        if presentation.freshness.regenerating {
            panel = panel.child(overview_note(
                "A new report is being generated from existing evidence. The previous report remains visible and is labelled Regenerating.",
                cx,
            ));
        }
        let final_run = occurrence
            .final_run_id
            .or_else(|| occurrence.run_ids.last().copied());
        let body_state = final_run.and_then(|run_id| self.run_body_state.get(&run_id));
        let final_report_body_available = final_run.is_some_and(|run_id| {
            presentation.reports.iter().any(|report| {
                report.presentation.run_id == Some(run_id) && report.presentation.has_reader_body()
            })
        }) || (presentation.reports.len() <= 1
            && presentation.has_reader_body());
        let active = occurrence.status.is_active();
        let lazy_final_run = final_run
            .filter(|run_id| self.store.run_body_is_lazy(*run_id))
            .filter(|_| {
                !matches!(
                    body_state,
                    Some(crate::history_reader::BodyLoad::Absent)
                        | Some(crate::history_reader::BodyLoad::Failed { .. })
                )
            });
        if lazy_final_run.is_some() && !final_report_body_available {
            let message = if occurrence.status == OccurrenceStatus::Succeeded {
                "Loading the saved report body… The period is complete; only its saved result text is being fetched."
            } else {
                "Loading a saved step result… This period is still in progress; completed steps keep their saved results."
            };
            panel = panel.child(
                crate::views::notice(crate::views::NoticeTone::Info, message, cx)
                    .id("automation-report-loading")
                    .aria_label(crate::i18n::tr("Loading saved report"))
                    .map(observed),
            );
        } else if matches!(
            body_state,
            Some(crate::history_reader::BodyLoad::Failed { .. })
        ) && !final_report_body_available
        {
            let occurrence_id = occurrence.id;
            panel = panel.child(
                col().gap_2()
                    .child(
                        crate::views::notice_panel(
                            crate::views::NoticeTone::Warning,
                            "Report could not be loaded",
                            "The run finished and its report is saved, but the app could not read it. Try loading it again.",
                            cx,
                        )
                        .id("automation-report-unavailable")
                        .aria_label(crate::i18n::tr("Saved report body unavailable"))
                        .map(observed),
                    )
                    .child(
                        quiet_button("automation-report-retry", "Try again")
                            .icon(assets::IconName::RefreshCw)
                            .tooltip(crate::i18n::tr("Read the saved report again. This does not rerun the automation."))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if app.retry_occurrence_body(occurrence_id) {
                                    cx.notify();
                                }
                            })),
                    ),
            );
        } else if matches!(body_state, Some(crate::history_reader::BodyLoad::Absent))
            && !final_report_body_available
            && !active
        {
            panel = panel.child(
                crate::views::notice_panel(
                    crate::views::NoticeTone::Warning,
                    "No report was saved",
                    "No report text was saved for this run. Review any completed steps below if you need the details.",
                    cx,
                )
                .id("automation-report-missing")
                .aria_label(crate::i18n::tr("Saved report body missing"))
                .map(observed),
            );
        }
        let selected_doc = self.automation_selected_result_doc(presentation);
        let single_final_report = !matches!(selected_doc, Some(AutomationResultDoc::Step(_)))
            && presentation.reports.len() == 1
            && presentation.has_final_report;
        let step_result_selected = matches!(selected_doc, Some(AutomationResultDoc::Step(_)));
        let show_state = !step_result_selected
            && !active
            && (!single_final_report
                || presentation.freshness.stale_input
                || presentation.freshness.regenerating
                || presentation.freshness.historical
                || presentation.freshness.legacy_contract);
        let state_label = presentation.state_label();
        let show_state = show_state && (presentation.has_final_report || presentation.has_reader_body());
        if show_state && !step_result_selected {
            panel = panel.child(
                div()
                    .id("automation-result-state")
                    .aria_label(crate::i18n::tr(state_label.clone()))
                    .text_xs()
                    .child(selectable(state_label))
                    .map(observed),
            );
        }
        match selected_doc {
            Some(AutomationResultDoc::Step(task_id)) => {
                if let Some(run) = self.automation_step_run(occurrence, task_id) {
                    let step = crate::result_presentation::present_run(&self.store, run);
                    let task = self.store.task(task_id);
                    let kind = task
                        .and_then(|task| task.research.as_ref())
                        .map(|research| match research.kind {
                            crate::research::ResearchKind::Collect => "Evidence",
                            crate::research::ResearchKind::Analyze => "Analysis",
                            crate::research::ResearchKind::Advise => "Final report",
                            crate::research::ResearchKind::Goal => "Step",
                        })
                        .unwrap_or("Step");
                    let identifier = task
                        .map(|task| self.store.identifier(task))
                        .unwrap_or_else(|| format!("Step {task_id}"));
                    let title = task
                        .map(|task| task.title.clone())
                        .unwrap_or_else(|| crate::i18n::tr_string(kind));
                    panel = panel.child(
                        row()
                            .id("automation-step-result-context")
                            .items_center()
                            .gap_2()
                            .child(
                                tool_icon(
                                    "automation-step-back-final",
                                    assets::IconName::ArrowLeft,
                                    "View final report",
                                )
                                .on_click(cx.listener(
                                    |app, _, _, cx| {
                                        app.automation_ui.selected_result_doc = None;
                                        app.automation_ui
                                            .dialog_scroll
                                            .set_offset(point(px(0.), px(0.)));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                chip(
                                    format!("{} · {}", crate::i18n::tr_string(kind), identifier),
                                    colors.text,
                                    cx,
                                )
                                .id("automation-step-result-kind"),
                            )
                            .when(step.notice.is_some(), |d| {
                                d.child(crate::views::evidence_gap_tag(
                                    format!("automation-step-evidence-gap-{task_id}"),
                                    crate::i18n::tr_result_gap_summary(),
                                    cx,
                                ))
                            })
                            .child(label(title, cx).min_w_0().max_w_full()),
                    );
                    if step.has_reader_body() {
                        panel = panel.child(
                            div()
                                .id(format!("automation-report-body-{id}-step-{task_id}"))
                                .aria_label(crate::i18n::tr("Retained report body"))
                                .p_3()
                                .rounded(px(crate::appearance::GROUP_RADIUS))
                                .bg(rgb(colors.panel))
                                .child(self.automation_report_section(
                                    format!("automation-result-{id}-step-{task_id}"),
                                    step.reader_markdown.clone(),
                                    cx,
                                ))
                                .map(observed),
                        );
                        if !step.sources.is_empty() {
                            panel = panel.child(self.automation_result_sources(
                                id,
                                &format!("step-{task_id}"),
                                &step.sources,
                                cx,
                            ));
                        }
                    } else {
                        panel = panel.child(muted(
                            crate::i18n::tr("No report text was saved for this step."),
                            cx,
                        ));
                    }
                }
            }
            Some(AutomationResultDoc::Fallback) => {
                panel = panel.child(
                    div()
                        .p_3()
                        .rounded(px(crate::appearance::GROUP_RADIUS))
                        .bg(rgb(colors.panel))
                        .child(self.automation_report_section(
                            format!("automation-result-{id}-fallback"),
                            presentation.reader_markdown.clone(),
                            cx,
                        )),
                );
                panel = panel.child(self.automation_result_sources(
                    id,
                    "fallback",
                    &presentation.sources,
                    cx,
                ));
            }
            Some(AutomationResultDoc::Report(index)) => {
                if let Some(report) = presentation.reports.get(index) {
                    let result = &report.presentation;
                    if result.kind == crate::result_presentation::ResultKind::None
                        && !result.has_reader_body()
                    {
                        // A failed period has no report to describe; the failure
                        // reason and retry action at the top already say so.
                    } else {
                        if !single_final_report {
                            let mut heading = format!(
                                "{} · {}",
                                self.result_owner_title(&report.owner_label),
                                crate::i18n::tr_string(result.kind.label())
                            );
                            if let Some(suffix) = result.status_suffix() {
                                heading.push_str(&format!(" · {suffix}"));
                            }
                            panel = panel.child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(selectable(heading)),
                            );
                        }
                        let freshness = crate::result_presentation::Freshness {
                            previous_version: false,
                            ..result.freshness
                        }
                        .labels();
                        let freshness: Vec<_> = freshness
                            .into_iter()
                            .filter(|label| {
                                !show_state || !presentation.freshness.labels().contains(label)
                            })
                            .collect();
                        if !freshness.is_empty() {
                            panel = panel.child(muted(freshness.join(" · "), cx));
                        }
                        if result.notice.is_some() && !single_final_report {
                            panel = panel.child(crate::views::evidence_gap_tag(
                                format!("automation-result-evidence-gap-{}-{}", id, result.run_id.unwrap_or(0)),
                                crate::i18n::tr_result_gap_summary(),
                                cx,
                            ));
                        }
                        if result.has_reader_body() {
                            let run_key = result.run_id.unwrap_or(0);
                            panel = panel.child(
                                div()
                                    .id(format!("automation-report-body-{id}-{run_key}"))
                                    .aria_label(crate::i18n::tr("Retained report body"))
                                    .p_3()
                                    .rounded(px(crate::appearance::GROUP_RADIUS))
                                    .bg(rgb(colors.panel))
                                    .child(self.automation_report_section(
                                        format!("automation-result-{id}-{run_key}"),
                                        result.reader_markdown.clone(),
                                        cx,
                                    ))
                                    .map(observed),
                            );
                            if !result.sources.is_empty() {
                                panel = panel.child(self.automation_result_sources(
                                    id,
                                    &format!("report-{run_key}"),
                                    &result.sources,
                                    cx,
                                ));
                            }
                        }
                    }
                }
            }
            Some(AutomationResultDoc::Progress(index)) => {
                if let Some(progress) = presentation.progress.get(index) {
                    panel = panel.child(
                        div()
                            .id("automation-live-progress")
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(selectable("Live progress · not a validated answer"))
                            .map(observed),
                    );
                    panel = panel.child(
                        col()
                            .p_3()
                            .gap_1()
                            .rounded(px(crate::appearance::GROUP_RADIUS))
                            .border_1()
                            .border_color(rgb(colors.line))
                            .child(label(
                                format!(
                                    "{} · {}",
                                    self.result_owner_title(&progress.owner_label),
                                    crate::i18n::tr_string(&progress.step_label)
                                ),
                                cx,
                            ))
                            .child(selectable(progress.text.clone())),
                    );
                }
            }
            None => {}
        }
        // Steps remain normal research entities but are reached only from here.
        // Their full titles are shown, not just identifiers, so a research
        // automation's split work is readable at a glance.
        panel = panel.child(self.automation_occurrence_steps(occurrence, cx));
        panel.map(observed).into_any_element()
    }

    fn automation_result_sources(
        &self,
        occurrence_id: u64,
        key: &str,
        sources: &[crate::research::Source],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if sources.is_empty() {
            return div().into_any_element();
        }
        let colors = palette(cx);
        let disclosure_id = format!("automation-sources-{occurrence_id}-{key}");
        let mut list = col().gap_2();
        for (index, source) in sources.iter().enumerate() {
            let url = source.url.clone();
            let source_id = format!("automation-source-{occurrence_id}-{key}-{index}");
            list = list.child(
                col()
                    .gap_1()
                    .child(
                        link_button(source_id, source.title.clone())
                            .icon(assets::IconName::ExternalLink)
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                    .child(muted(
                        format!(
                            "{} · published {}",
                            source.url,
                            crate::time_display::timestamp(&source.published_at)
                        ),
                        cx,
                    )),
            );
        }
        col()
            .mt_6()
            .pt_4()
            .border_t_1()
            .border_color(rgb(colors.line))
            .gap_3()
            .child(
                div()
                    .id(disclosure_id)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(colors.secondary))
                    .child(selectable(crate::i18n::tr(format!(
                        "Sources · {}",
                        sources.len()
                    )))),
            )
            .child(list)
            .into_any_element()
    }

    /// Retry/Continue control for an unfinished period. It lives beside the
    /// failure reason at the top of the result for every automation shape.
    fn automation_retry_button(
        &self,
        occurrence: &AutomationOccurrence,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let goals: Vec<u64> = if occurrence.research_goal_ids.is_empty() {
            occurrence.research_goal_id.into_iter().collect()
        } else {
            occurrence.research_goal_ids.clone()
        };
        let task_ids: Vec<u64> = goals
            .iter()
            .flat_map(|goal| self.store.research_children(*goal))
            .collect();
        if task_ids.is_empty() {
            return None;
        }
        let total = task_ids.len();
        let completed = task_ids
            .iter()
            .filter(|task| self.store.research_result_available_or_pending(**task))
            .count();
        let resumable = occurrence.status.is_active()
            || matches!(
                occurrence.status,
                OccurrenceStatus::Failed
                    | OccurrenceStatus::Cancelled
                    | OccurrenceStatus::Interrupted
            );
        if completed == total || !resumable {
            return None;
        }
        let busy = occurrence.status.is_active() || goals.iter().any(|goal| self.goal_busy(*goal));
        let retry_blocker = self
            .store
            .occurrence_retry_blocker(occurrence)
            .or_else(|| self.occurrence_recovery_blocker(occurrence));
        let runnable = retry_blocker.is_none();
        let occurrence_id = occurrence.id;
        // An ended period can still have a background session shutting down.
        // That is not "running"; say "Stopping…" so the control cannot be read
        // as live period work.
        let winding_down = occurrence.status.is_terminal() && busy;
        let retry_reason = retry_blocker.unwrap_or_default();
        Some(
            primary_button(
                "resume-automation-steps",
                if winding_down {
                    "Stopping…"
                } else if busy {
                    "Running…"
                } else if occurrence.status.is_active() {
                    "Continue period"
                } else {
                    "Retry period"
                },
            )
            .icon(assets::IconName::Play)
            .disabled(busy || !runnable)
            .tooltip(crate::i18n::tr(if !runnable {
                retry_reason
            } else if winding_down {
                "The last step's background session is still shutting down. Retry becomes available when it finishes; it cannot extend the period.".to_string()
            } else if busy {
                "Steps are already running or queued.".to_string()
            } else if occurrence.status.is_active() {
                "Continue this period's unfinished steps using its original approved version. The schedule and definition are unchanged.".to_string()
            } else {
                format!(
                    "Retry this period in place using approved version v{}. Finished steps keep their results; only unfinished work runs again.",
                    occurrence.definition_version
                )
            }))
            .on_click(cx.listener(move |app, _, _, cx| {
                app.retry_automation_occurrence(occurrence_id, cx)
            }))
            .into_any_element(),
        )
    }

    /// The period's split research work as a readable list: status, kind and
    /// identifier on the left, full step title, and one Open action. Resume
    /// sits above the list, mirroring the ordinary goal progress page.
    fn automation_occurrence_steps(
        &self,
        occurrence: &AutomationOccurrence,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let is_quick = occurrence.snapshot.approved_shape().is_quick();
        if is_quick {
            return div().into_any_element();
        }
        let goals: Vec<u64> = if occurrence.research_goal_ids.is_empty() {
            occurrence.research_goal_id.into_iter().collect()
        } else {
            occurrence.research_goal_ids.clone()
        };
        let mut task_ids: Vec<u64> = goals
            .iter()
            .flat_map(|goal| self.store.research_children(*goal))
            .collect();
        if task_ids.is_empty() {
            return div().into_any_element();
        }
        task_ids.sort_by(|a, b| match (self.store.task(*a), self.store.task(*b)) {
            (Some(a), Some(b)) => crate::display_order::siblings_in_display_order(a, b),
            _ => a.cmp(b),
        });
        let total = task_ids.len();
        let completed = task_ids
            .iter()
            .filter(|task| self.store.research_result_available_or_pending(**task))
            .count();
        if completed == total {
            return div().into_any_element();
        }
        let selected_task = self
            .automation_ui
            .selected_result_doc
            .as_deref()
            .and_then(|key| key.strip_prefix("step-"))
            .and_then(|value| value.parse::<u64>().ok());
        let heading = if completed == total {
            format!("Research complete · {completed}/{total} steps")
        } else {
            format!("Research steps · {completed}/{total}")
        };
        let expanded = completed < total || self.automation_ui.show_completed_steps;
        let mut list = col().gap_0p5().when(completed == total, |d| d.pl_6());
        for task_id in task_ids {
            let Some(task) = self.store.task(task_id) else {
                continue;
            };
            let has_result = self.automation_step_run(occurrence, task_id).is_some();
            let status = self.display_task_status(task_id);
            let execution = status.execution;
            let kind = match task.research.as_ref().map(|research| research.kind) {
                Some(crate::research::ResearchKind::Collect) => "Evidence",
                Some(crate::research::ResearchKind::Analyze) => "Analysis",
                Some(crate::research::ResearchKind::Advise) => "Final report",
                _ => "Step",
            };
            let identifier =
                crate::views::compact_identifier(&self.store.identifier(task));
            let title = task.title.clone();
            list = list.child(
                row()
                    .id(format!("automation-step-row-{task_id}"))
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(px(crate::appearance::GROUP_RADIUS))
                    .when(selected_task == Some(task_id), |view| {
                        view.bg(rgb(colors.accent_surface))
                    })
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(colors.hover)))
                    .tooltip({
                        let title = title.clone();
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(title.clone())
                                .build(window, cx)
                        }
                    })
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if has_result {
                            app.automation_ui.selected_result_doc = Some(format!("step-{task_id}"));
                            app.automation_ui
                                .dialog_scroll
                                .set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        } else {
                            app.request_task(task_id, false, window, cx)
                        }
                    }))
                    .child(execution.icon_view(format!("automation-step-icon-{task_id}"), cx))
                    .child(
                        div()
                            .id(format!("automation-step-status-{task_id}"))
                            .aria_label(crate::i18n::tr(status.label()))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(execution.color(cx)))
                            .child(selectable(status.label()))
                            .map(observed),
                    )
                    .child(
                        label(crate::i18n::tr(format!("{kind} · {identifier}")), cx)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .id(format!("automation-step-title-{task_id}"))
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .truncate()
                            .aria_label(crate::i18n::tr(title.clone()))
                            .tooltip({
                                let title = title.clone();
                                move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(title.clone())
                                        .build(window, cx)
                                }
                            })
                            .child(selectable(title.clone())),
                    )
                    .child(
                        quiet_button(
                            format!("automation-step-{task_id}"),
                            if has_result { "View result" } else { "Open" },
                        )
                        .icon(assets::IconName::ChevronRight)
                        .accessibility_label(crate::i18n::tr(format!(
                            "{} {identifier} · {title}",
                            if has_result {
                                "View result for"
                            } else {
                                "Open"
                            }
                        )))
                        .tooltip(crate::i18n::tr(format!(
                            "{} {identifier} · {title}",
                            if has_result {
                                "View result for"
                            } else {
                                "Open"
                            }
                        )))
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                cx.stop_propagation();
                                if has_result {
                                    app.automation_ui.selected_result_doc =
                                        Some(format!("step-{task_id}"));
                                    app.automation_ui
                                        .dialog_scroll
                                        .set_offset(point(px(0.), px(0.)));
                                    cx.notify();
                                } else {
                                    app.request_task(task_id, false, window, cx)
                                }
                            },
                        )),
                    ),
            );
        }
        col()
            .when(completed < total, |d| d.pl_6())
            .gap_2()
            .child(
                row()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(if completed == total {
                        quiet_button("automation-completed-steps", heading)
                            .px_0()
                            .icon(if expanded { assets::IconName::ChevronDown } else { assets::IconName::ChevronRight })
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.automation_ui.show_completed_steps = !app.automation_ui.show_completed_steps;
                                cx.notify();
                            })).into_any_element()
                    } else {
                        div().font_weight(FontWeight::SEMIBOLD)
                            .child(selectable(heading)).into_any_element()
                    })
            )
            .when(expanded, |d| d.child(list))
            .into_any_element()
    }

    /// A period's report and sources open in one modal so the history stays a
    /// compact list.
    pub(crate) fn automation_result_dialog(
        &self,
        presentation: &crate::result_presentation::ResultPresentation,
        reader_height: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(id) = self.period_overlay() else {
            return div().into_any_element();
        };
        let Some(occurrence) = self.store.occurrence(id) else {
            return div().into_any_element();
        };
        let title = self
            .store
            .automation(occurrence.automation_id)
            .map(|definition| definition.name.clone())
            .unwrap_or_else(|| "Automation result".into());
        let publish_topic = occurrence.research_topic_id;
        let publish_blocker = publish_topic.and_then(|topic| {
            let allow_automation = self
                .store
                .topic(topic)
                .is_some_and(|topic| topic.automation_id.is_some());
            self.store
                .topic_publication_blocker_with_mode(topic, allow_automation)
        });
        let publish_state = publish_topic.map(|topic| {
            let publication =
                crate::report_publish::current_publication_index(&self.store.publications(), topic)
                    .map(|index| self.store.publications()[index].clone());
            crate::report_publish::publication_action(publication.as_ref(), false)
        });
        let publish_label = publish_state
            .as_ref()
            .map(|action| action.label())
            .unwrap_or("Publish report");
        let activity = occurrence_activity(occurrence);
        let activity_text = format!(
            "{} {}",
            crate::i18n::tr_string(activity.kind.label()),
            format_in_zone_precise(activity.utc, &occurrence.timezone)
        );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(
                col()
                    .w(px(860.))
                    .max_w_full()
                    .h(relative(0.9))
                    .max_h_full()
                    .p_6()
                    .gap_4()
                    .map(|d| crate::appearance::floating_surface(d, cx))
                    .child(
                        row()
                            .justify_between()
                            .items_start()
                            .gap_4()
                            .child(
                                col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(selectable(title)),
                                    )
                                    .child(
                                        row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(muted(
                                                format!(
                                                    "#{} · {} · {}",
                                                    occurrence.id,
                                                    crate::i18n::tr_string(occurrence.status.label()),
                                                    activity_text
                                                ),
                                                cx,
                                            ))
                                            .when(presentation.notice.is_some(), |d| {
                                                d.child(crate::views::evidence_gap_tag(
                                                    "automation-evidence-gap",
                                                    crate::i18n::tr_result_gap_summary(),
                                                    cx,
                                                ))
                                            }),
                                    ),
                            )
                            .child(
                                row()
                                    .gap_2()
                                    .items_center()
                                    .when(occurrence.status.is_active(), |d| {
                                        d.child(
                                            danger_button(
                                                "cancel-automation-result",
                                                "Cancel period",
                                            )
                                            .icon(assets::IconName::CircleX)
                                            .tooltip(crate::i18n::tr(
                                                "Cancel this period and its scheduled retry",
                                            ))
                                            .on_click(
                                                cx.listener(move |app, _, _, cx| {
                                                    app.cancel_automation_occurrence_ui(id, cx)
                                                }),
                                            ),
                                        )
                                    })
                                    .when(publish_state.is_some(), |d| {
                                        let action = publish_state.expect("checked above");
                                        let help = action.help();
                                        let topic = publish_topic.expect("state implies a topic");
                                        d.child(
                                            button("publish-occurrence-report", publish_label)
                                                .icon(assets::IconName::ArrowUp)
                                                .h(px(24.))
                                                .px_2()
                                                .when(self.publishing_job.is_some(), |b| {
                                                    b.icon(assets::IconName::Loader).loading(true)
                                                })
                                                .disabled(publish_blocker.is_some())
                                                .tooltip(crate::i18n::tr(
                                                    publish_blocker
                                                        .clone()
                                                        .unwrap_or_else(|| help.to_string()),
                                                ))
                                                .on_click(cx.listener(
                                                    move |app, _, window, cx| {
                                                        app.perform_publication_action(
                                                            topic,
                                                            action.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                    })
                                    .child(
                                        tool_icon(
                                            "close-automation-result",
                                            assets::IconName::Close,
                                            "Close result",
                                        )
                                        .on_click(
                                            cx.listener(|app, _, window, cx| {
                                                app.close_occurrence_result(window, cx)
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("automation-result-body")
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scroll()
                            .overflow_x_scroll()
                            .track_scroll(&self.automation_ui.dialog_scroll)
                            // A native wheel can update the offset without waking
                            // a newly installed cached overlay. Request a paint,
                            // not a semantic app update: keep report/status caches.
                            .on_scroll(|_, window, _| window.refresh())
                            .child(self.automation_occurrence_detail(
                                id,
                                presentation,
                                reader_height,
                                cx,
                            ))
                            .map(observed),
                    )
                    .child(
                        row().justify_end().child(
                            button("close-automation-result-footer", "Close")
                                .track_focus(&self.dialog_first_focus)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.close_occurrence_result(window, cx)
                                })),
                        ),
                    ),
            )
            .track_focus(&self.modal_focus)
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    app.close_occurrence_result(window, cx);
                    cx.stop_propagation();
                }
            }))
            .focus_trap("automation-result-focus", &self.modal_focus)
            .into_any_element()
    }

    /// Read-only planning history. Raw planner output is labeled as a plan
    /// attempt, never as a validated research report.
    pub(crate) fn planning_attempt_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(run_id) = self.planning_attempt_overlay() else {
            return div().into_any_element();
        };
        let Some(run) = self.store.runs().iter().find(|run| run.id == run_id) else {
            return div()
                .id("planning-attempt-dialog")
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x00000080))
                .flex()
                .items_center()
                .justify_center()
                .child(muted("This planning attempt is no longer available.", cx))
                .map(observed);
        };
        let request = self.store.request_for_run(run_id);
        let owner = run.planning_owner.as_ref();
        let objective = request
            .map(|request| request.input.as_str())
            .unwrap_or("Planning request unavailable");
        let expected = request
            .and_then(|request| request.expected_result.as_deref())
            .unwrap_or("Not captured for this historical request");
        let revision = owner
            .map(|owner| owner.revision)
            .or_else(|| request.map(|request| request.revision));
        let output = if run.output.trim().is_empty() {
            "No planner output was saved for this attempt.".to_string()
        } else {
            let mut text: String = run.output.chars().take(20_000).collect();
            if run.output.chars().count() > 20_000 {
                text.push_str(&crate::i18n::tr_string(
                    "\n\n[Output truncated for display]",
                ));
            }
            text
        };
        let objective_id = format!("planning-attempt-objective-{run_id}");
        let expected_id = format!("planning-attempt-expected-{run_id}");
        let status_id = format!(
            "planning-attempt-status-{run_id}-{status}",
            status = run.status.replace(' ', "-")
        );
        let revision_id = format!(
            "planning-attempt-revision-{run_id}-{}",
            revision
                .map(|value| value.to_string())
                .unwrap_or_else(|| "legacy".into())
        );
        div().id("planning-attempt-dialog").absolute().inset_0().occlude().bg(rgba(0x00000080)).flex().items_center().justify_center().p_4()
            .child(
                col().w(px(860.)).max_w_full().max_h(relative(0.9)).p_6().gap_4().map(|d| crate::appearance::floating_surface(d, cx))
                    .child(
                        row().justify_between().items_start().gap_4()
                            .child(col().gap_1()
                                .child(div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .id(status_id)
                                    .aria_label(crate::i18n::tr(run.status.clone()))
                                    .child(selectable(format!(
                                        "Planning attempt {} · {}",
                                        run.id,
                                        crate::i18n::tr_string(&run.status)
                                    )))
                                    .map(observed))
                                .child(muted(format!(
                                    "Revision {} · {} · plan history, not a research report",
                                    revision.map(|value| value.to_string()).unwrap_or_else(|| crate::i18n::tr_string("legacy")),
                                    crate::time_display::timestamp(run.ended_at.as_deref().unwrap_or(&run.started_at))
                                ), cx)
                                    .id(revision_id)
                                    .aria_label(crate::i18n::tr(format!(
                                        "Revision {}",
                                        revision.map(|value| value.to_string()).unwrap_or_else(|| "legacy".into())
                                    )))
                                    .map(observed)))
                            .child(
                                tool_icon("close-planning-attempt", assets::IconName::Close, "Close planning attempt")
                                    .on_click(cx.listener(|app, _, window, cx| app.close_planning_attempt(window, cx))),
                            ),
                    )
                    .child(
                        div().id("planning-attempt-body").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap_3()
                            .child(overview_heading("Objective"))
                            .child(
                                div()
                                    .id(objective_id)
                                    .aria_label(crate::i18n::tr(objective.to_string()))
                                    .child(selectable(objective.to_string()))
                                    .map(observed),
                            )
                            .child(overview_heading("Expected result"))
                            .child(
                                div()
                                    .id(expected_id)
                                    .aria_label(crate::i18n::tr(expected.to_string()))
                                    .child(selectable(expected.to_string()))
                                    .map(observed),
                            )
                            .child(overview_heading("Saved planner output"))
                            .child(selectable(output)),
                    )
                    .child(
                        row().justify_end()
                            .child(
                                button("close-planning-attempt-footer", "Close")
                                    .on_click(cx.listener(|app, _, window, cx| app.close_planning_attempt(window, cx))),
                            ),
                    ),
            )
            .focus_trap("planning-attempt-focus", &self.modal_focus)
            .map(observed)
    }

    fn automation_wizard(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let step = self.automation_ui.step;
        let understanding_request = (!self.automation_ui.shape.is_quick())
            .then(|| self.automation_ui.editing.or(self.automation_ui.selected))
            .flatten()
            .and_then(|id| self.store.latest_planning_request(id))
            .filter(|request| {
                request.input.trim() == self.automation_ui.objective.read(cx).value().trim()
                    && request
                        .expected_result
                        .as_deref()
                        .unwrap_or_default()
                        .trim()
                        == self.automation_ui.expected.read(cx).value().trim()
                    && self.store.request_needs_understanding(request.id)
            })
            .map(|request| request.id);
        let mut content = col()
            .id("automation-wizard-scroll")
            .track_scroll(&self.automation_ui.scroll)
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .p_6()
            .gap_4();
        content =
            content.child(
                row()
                    .w_full()
                    .justify_between()
                    .child(
                        col()
                            .gap_1()
                            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(
                                selectable(if self.automation_ui.editing.is_some() {
                                    "Edit automation"
                                } else {
                                    "New automation"
                                }),
                            ))
                            .child(muted(
                                format!(
                                    "Step {step} of 3 · Creating or saving never starts research."
                                ),
                                cx,
                            )),
                    )
                    .child(quiet_button("cancel-automation-wizard", "Cancel").on_click(
                        cx.listener(|app, _, window, cx| {
                            app.request_cancel_wizard(window, cx);
                        }),
                    )),
            );
        content = content.child(self.automation_feedback(cx));

        if step == 1 {
            content = content.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(selectable("Automation type")),
            );
            content = content.child(
                row().flex_wrap().gap_2()
                    .child(select_button("automation-shape-quick", "Quick task", self.automation_ui.shape == AutomationShape::Quick, cx)
                        .tooltip(crate::i18n::tr("One instruction, one short answer each period. No project or planning needed."))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.select_automation_shape(AutomationShape::Quick, cx);
                        })))
                    .child(select_button("automation-shape-research", "Research automation", self.automation_ui.shape == AutomationShape::Research, cx)
                        .tooltip(crate::i18n::tr("Describe it once; confirm the research understanding, review the goals, then repeat the approved plan."))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.select_automation_shape(AutomationShape::Research, cx);
                        }))),
            );
            content = content.child(muted(if self.automation_ui.shape.is_quick() {
                "Quick tasks live under Automations and keep one short answer per period. They never create a project or topic."
            } else {
                "Confirm the research understanding before generating goals. Each period then runs the approved plan inside its own topic under Automations."
            }, cx));
            content = content.child(self.automation_field(
                "Name (optional)",
                "automation-name",
                &self.automation_ui.name,
                cx,
            ));
            content = content.child(self.automation_area(
                if self.automation_ui.shape.is_quick() {
                    "What should be checked each period?"
                } else {
                    "Describe the research once"
                },
                "automation-objective",
                &self.automation_ui.objective,
                Some(160.),
                cx,
            ));
            if self.automation_ui.shape.is_quick() {
                content = content.child(self.automation_area(
                    "Expected answer (optional)",
                    "automation-expected",
                    &self.automation_ui.expected,
                    None,
                    cx,
                ));
            } else {
                content = content.child(self.automation_area(
                    "Expected result (optional)",
                    "automation-expected",
                    &self.automation_ui.expected,
                    None,
                    cx,
                ));
                content = content.child(muted(
                    "Captured with the research description as one immutable planning revision. Changing either field requires Replan and a new review.",
                    cx,
                ));
            }
        } else if step == 2 {
            content = content.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(selectable("Schedule")),
            );
            let mut kinds = row().flex_wrap().gap_2();
            for kind in AutomationKind::ALL {
                kinds = kinds.child(
                    select_button(
                        format!("automation-kind-{:?}", kind),
                        kind.label(),
                        self.automation_ui.kind == kind,
                        cx,
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.automation_ui.kind = kind;
                        cx.notify();
                    })),
                );
            }
            content = content.child(kinds);
            if self.automation_ui.kind == AutomationKind::Interval {
                content = content
                    .child(
                        row()
                            .gap_2()
                            .child(
                                select_button(
                                    "automation-unit-minutes",
                                    "Minutes",
                                    !self.automation_ui.interval_in_hours,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |app, _, _, cx| {
                                        app.automation_ui.interval_in_hours = false;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                select_button(
                                    "automation-unit-hours",
                                    "Hours",
                                    self.automation_ui.interval_in_hours,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |app, _, _, cx| {
                                        app.automation_ui.interval_in_hours = true;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(self.automation_field(
                        if self.automation_ui.interval_in_hours {
                            "Hours between runs"
                        } else {
                            "Minutes between runs"
                        },
                        "automation-interval",
                        &self.automation_ui.interval,
                        cx,
                    ));
            } else {
                content = content.child(
                    row()
                        .gap_3()
                        .child(self.automation_field(
                            "Hour (00–23)",
                            "automation-hour",
                            &self.automation_ui.hour,
                            cx,
                        ))
                        .child(self.automation_field(
                            "Minute (00–59)",
                            "automation-minute",
                            &self.automation_ui.minute,
                            cx,
                        )),
                );
                if self.automation_ui.kind == AutomationKind::Weekly {
                    let mut days = row().flex_wrap().gap_2();
                    for (index, name) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                        .iter()
                        .enumerate()
                    {
                        let selected = self.automation_ui.weekdays[index];
                        days = days.child(
                            select_button(format!("automation-day-{index}"), *name, selected, cx)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.automation_ui.weekdays[index] =
                                        !app.automation_ui.weekdays[index];
                                    cx.notify();
                                })),
                        );
                    }
                    content = content.child(days);
                }
            }
            content = content
                .child(self.automation_field("IANA time zone", "automation-timezone", &self.automation_ui.timezone, cx))
                .child(muted("Use a city time zone such as Asia/Shanghai. Fixed UTC offsets are rejected so daylight-saving changes are handled correctly.", cx));
            let now = Self::automation_now();
            match self
                .automation_ui
                .schedule(cx)
                .and_then(|schedule| schedule.preview(now, now, 3))
            {
                Ok(preview) if !preview.is_empty() => {
                    let timezone = self
                        .automation_ui
                        .timezone
                        .read(cx)
                        .value()
                        .trim()
                        .to_string();
                    content = content.child(
                        col()
                            .p_3()
                            .gap_1()
                            .rounded(px(crate::appearance::GROUP_RADIUS))
                            .bg(rgb(colors.panel))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(selectable("Next three triggers")),
                            )
                            .child(label(
                                preview
                                    .iter()
                                    .map(|value| format_in_zone(*value, &timezone))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                cx,
                            )),
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    content = content.child(crate::views::notice(
                        crate::views::NoticeTone::Danger,
                        error,
                        cx,
                    ));
                }
            }
            content = content
                .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Missed periods")))
                .child(
                    row().flex_wrap().gap_2()
                        .child(select_button("automation-catchup-latest", "Only the latest missed period", self.automation_ui.catch_up == CatchUp::LatestOnly, cx)
                            .on_click(cx.listener(|app, _, _, cx| { app.automation_ui.catch_up = CatchUp::LatestOnly; cx.notify(); })))
                        .child(select_button("automation-catchup-skip", "Skip all missed periods", self.automation_ui.catch_up == CatchUp::SkipAll, cx)
                            .on_click(cx.listener(|app, _, _, cx| { app.automation_ui.catch_up = CatchUp::SkipAll; cx.notify(); }))),
                )
                .child(row().items_center().justify_between().gap_2()
                    .w_full().pr_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Completion notification")))
                    .child(
                        Switch::new("automation-notify-completion")
                            .checked(self.automation_ui.notify_on_completion)
                            .flex_shrink_0()
                            .accessibility_label(crate::i18n::tr("Notify when this automation finishes"))
                            .tooltip(crate::i18n::tr("Sends a short completion summary to the configured channel. Global completion notifications must also be enabled in Settings > Publishing."))
                            .on_click(cx.listener(|app, enabled, _, cx| {
                                app.automation_ui.notify_on_completion = *enabled;
                                cx.notify();
                            }))
                    )
                )
                .child(muted("Off by default. Enable only for automations whose results should be pushed to the configured channel.", cx))
                .when(!self.automation_ui.shape.is_quick(), |d| {
                    d.child(row().items_center().justify_between().gap_2()
                        .w_full().pr_2()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("GitHub sync")))
                        .child(
                            Switch::new("automation-sync-report")
                                .checked(self.automation_ui.sync_final_report)
                                .flex_shrink_0()
                                .accessibility_label(crate::i18n::tr("Sync final report to GitHub"))
                                .tooltip(crate::i18n::tr("Publishes this automation's final report to the configured repository. Automatic publishing and a repository must also be enabled in Settings > Publishing."))
                                .on_click(cx.listener(|app, enabled, _, cx| {
                                    app.automation_ui.sync_final_report = *enabled;
                                    cx.notify();
                                }))
                        )
                    )
                    .child(muted("Research automations only. Off by default; the shared repository is configured in Settings > Publishing.", cx))
                })
                .child(row().items_center().justify_between().gap_2()
                    .w_full().pr_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Authorized external actions")))
                    .child(
                        Switch::new("automation-external-actions")
                            .checked(self.automation_ui.allow_external_actions)
                            .flex_shrink_0()
                            .accessibility_label(crate::i18n::tr("Allow authorized external actions"))
                            .tooltip(crate::i18n::tr("Allows the agent to perform external modifications explicitly authorized in this automation's instructions instead of running read-only."))
                            .on_click(cx.listener(|app, enabled, _, cx| {
                                app.automation_ui.allow_external_actions = *enabled;
                                cx.notify();
                            }))
                    )
                )
                .child(muted("Off by default (read-only). Enable only when this automation is authorized to modify external systems as instructed.", cx))
                .child(
                    row().justify_between()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable("Advanced limits")))
                        .child(quiet_button("automation-toggle-advanced",
                            if self.automation_ui.show_advanced { "Hide" } else { "Show" })
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.automation_ui.show_advanced = !app.automation_ui.show_advanced;
                                cx.notify();
                            }))),
                )
                .when(self.automation_ui.show_advanced, |d| d.child(
                    row().flex_wrap().gap_3()
                        .child(self.automation_field("Allowed delay (minutes)", "automation-delay", &self.automation_ui.delay, cx))
                        .child(self.automation_field("Time limit (minutes)", "automation-timeout", &self.automation_ui.timeout, cx))
                        .child(self.automation_field("Pause after N failures", "automation-failures", &self.automation_ui.failures, cx))
                        .child(self.automation_field("Log retention (days)", "automation-retention", &self.automation_ui.retention, cx)),
                ))
                .child(crate::views::observed(
                    div()
                        .id("automation-schedule-note")
                        .aria_label(crate::i18n::tr("Times use the schedule and time zone above."))
                        .child(muted("Times use the schedule and time zone above.", cx)),
                ));
            if !self.automation_ui.preview_error.is_empty() {
                content = content.child(crate::views::notice(
                    crate::views::NoticeTone::Danger,
                    self.automation_ui.preview_error.clone(),
                    cx,
                ));
            }
        } else {
            let quick = self.automation_ui.shape.is_quick();
            let review_heading = if quick {
                "Review and authorization"
            } else if understanding_request.is_some() {
                "Review research understanding"
            } else {
                "Review generated plan"
            };
            if understanding_request.is_none() {
                content = content.child(crate::views::observed(
                    div()
                        .id("automation-review-heading")
                        .aria_label(crate::i18n::tr(review_heading))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(selectable(review_heading)),
                ));
            }
            if quick {
                let objective = self
                    .automation_ui
                    .objective
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                let expected = self
                    .automation_ui
                    .expected
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                content = content.child(crate::views::observed(
                    col()
                        .id("automation-quick-authorization")
                        .aria_label(crate::i18n::tr(format!("{objective}\n{expected}")))
                        .p_3()
                        .gap_2()
                        .rounded(px(crate::appearance::GROUP_RADIUS))
                        .border_1()
                        .border_color(rgb(colors.line))
                        .bg(rgb(colors.panel))
                        .child(overview_heading("Instruction"))
                        .child(selectable(objective))
                        .when(!expected.is_empty(), |view| {
                            view.child(overview_heading("Expected answer"))
                                .child(selectable(expected))
                        }),
                ));
                if self.automation_ui.plan.is_none() {
                    content = content.child(crate::views::notice(
                        crate::views::NoticeTone::Danger,
                        "Return to the schedule and continue to review this task.",
                        cx,
                    ));
                }
            } else if let Some(request) = understanding_request {
                content = content.child(self.research_understanding_view(request, cx));
            } else if let Some(template) = &self.automation_ui.plan {
                for (goal_index, goal) in template.goals.iter().enumerate() {
                    content = content.child(crate::views::observed(
                        col()
                            .id(format!("automation-plan-goal-{goal_index}"))
                            .p_3()
                            .gap_2()
                            .rounded(px(crate::appearance::GROUP_RADIUS))
                            .border_1()
                            .border_color(rgb(colors.line))
                            .bg(rgb(colors.panel))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(selectable(
                                format!(
                                    "Goal {}/{} · {}",
                                    goal_index + 1,
                                    template.goals.len(),
                                    goal.title
                                ),
                            )))
                            .child(muted(goal.brief.clone(), cx))
                            .children(goal.steps.iter().enumerate().map(|(index, step)| {
                                col()
                                    .gap_1()
                                    .child(div().child(selectable(format!(
                                        "{}. {} · {}",
                                        index + 1,
                                        step.title,
                                        match step.kind {
                                            crate::research::ResearchKind::Collect =>
                                                crate::i18n::tr_string("Evidence collection"),
                                            crate::research::ResearchKind::Analyze =>
                                                crate::i18n::tr_string("Analysis"),
                                            crate::research::ResearchKind::Advise =>
                                                crate::i18n::tr_string("Final report"),
                                            crate::research::ResearchKind::Goal =>
                                                crate::i18n::tr_string("Plan"),
                                        }
                                    ))))
                                    .child(muted(step.instructions.clone(), cx))
                                    .child(muted(
                                        format!(
                                            "Depends on: {}",
                                            if step.depends_on.is_empty() {
                                                crate::i18n::tr_string("none")
                                            } else {
                                                step.depends_on
                                                    .iter()
                                                    .map(|i| (i + 1).to_string())
                                                    .collect::<Vec<_>>()
                                                    .join(", ")
                                            }
                                        ),
                                        cx,
                                    ))
                                    .into_any_element()
                            })),
                    ));
                }
                content = content.child(muted(
                    "Each period repeats this plan unchanged after you enable it. Planning is never repeated unless you choose Replan.",
                    cx,
                ));
            } else if self.automation_ui.pending_planning.is_some() {
                content = content.child(crate::views::notice_panel(
                    crate::views::NoticeTone::Info,
                    "Saving the reviewed request…",
                    "The planner starts after this exact draft version is durable. No second click is needed.",
                    cx,
                ));
            } else if self.automation_ui.planning_automation.is_some() {
                content = content.child(crate::views::notice_panel(
                    crate::views::NoticeTone::Info,
                    "Preparing your research…",
                    "The request is being prepared. Goals and tasks are generated only after you confirm the research understanding. Nothing is enabled automatically.",
                    cx,
                ));
            } else {
                content = content.child(crate::views::notice_panel(
                    crate::views::NoticeTone::Danger,
                    "No plan generated yet",
                    "Retry planning to generate one.",
                    cx,
                ));
                content = content.child(row().child(
                    primary_button("automation-retry-planning", "Retry planning")
                        .icon(assets::IconName::RefreshCw)
                        .on_click(cx.listener(|app, _, _, cx| {
                            match app.start_automation_planning(cx) {
                                Ok(AutomationPlanningStart::Started(automation)) => {
                                    app.automation_ui.planning_automation = Some(automation);
                                    app.automation_ui.feedback =
                                        Some(Ok("Planning started…".into()));
                                }
                                Ok(AutomationPlanningStart::WaitingForDraft) => {
                                    app.automation_ui.feedback = Some(Ok(
                                        "Saving… research preparation starts after the draft is durable."
                                            .into(),
                                    ));
                                }
                                Err(error) => app.automation_ui.feedback = Some(Err(error)),
                            }
                            cx.notify();
                        })),
                ));
            }
            content = content
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(selectable("Schedule")),
                )
                .child(muted(
                    format!(
                        "{} · {}",
                        self.automation_ui.kind.label(),
                        self.automation_ui.timezone.read(cx).value().trim()
                    ),
                    cx,
                ))
                .child(label(
                    self.automation_ui
                        .preview
                        .iter()
                        .map(|value| {
                            self.automation_ui
                                .schedule(cx)
                                .map(|schedule| format_in_zone(*value, &schedule.timezone))
                                .unwrap_or_else(|_| value.to_string())
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    cx,
                ));
            content = content.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(selectable("Execution")),
            );
            content = content.child(muted(
                if quick {
                    "Enabling approves this instruction and its limits. Each period runs one step in its own folder under Automations."
                } else {
                    "Enabling approves this plan, its models and its limits. Each period reuses it in its own folder under Automations."
                },
                cx,
            ));
            content = content.child(muted(
                "Missed periods: newest only, within the allowed delay. Runs require the app open and the computer awake.",
                cx,
            ));
        }

        let mut footer = row().w_full().justify_between().gap_3();
        footer = footer.child(when(
            step > 1,
            quiet_button("automation-back-step", "Back")
                .icon(assets::IconName::ArrowLeft)
                .on_click(cx.listener(|app, _, _, cx| app.automation_wizard_back(cx))),
            div().into_any_element(),
        ));
        let plan_ready = self.automation_ui.plan.is_some() && understanding_request.is_none();
        let mut actions = row().gap_2();
        // Saving the reviewed plan as a draft stays available at every step, so a
        // plan can be kept without enabling it.
        actions = actions.child(
            button(
                "save-automation-draft",
                if step < 3 {
                    "Save draft"
                } else {
                    "Save draft & finish"
                },
            )
            .icon(assets::IconName::ClipboardCheck)
            .on_click(cx.listener(|app, _, _, cx| {
                app.save_automation_draft(cx);
            })),
        );
        if step < 3 {
            let quick = self.automation_ui.shape.is_quick();
            let planning_now = step == 2
                && self.automation_ui.shape == AutomationShape::Research
                && self.automation_ui.plan.is_none();
            actions = actions.child(
                primary_button(
                    "automation-next-step",
                    if planning_now { "Understand research" } else { "Continue" },
                )
                    .icon(assets::IconName::ArrowRight)
                    .tooltip(crate::i18n::tr(if planning_now {
                        "Saves a draft and prepares a short research understanding. Confirm it before generating goals and tasks."
                    } else if quick {
                        if step == 1 {
                            "Continue to the schedule"
                        } else {
                            "Continue to review and authorize this task"
                        }
                    } else if step == 1 {
                        "Continue to the schedule"
                    } else {
                        "Continue to review the generated plan"
                    }))
                    .on_click(cx.listener(|app, _, window, cx| app.automation_wizard_next(window, cx))),
            );
        } else {
            let quick = self.automation_ui.shape.is_quick();
            actions = actions.child(
                primary_button("enable-automation", "Enable automation")
                    .icon(assets::IconName::Play)
                    .disabled(!plan_ready)
                    .tooltip(crate::i18n::tr(if plan_ready {
                        if quick {
                            "Approve this instruction and start future periods"
                        } else {
                            "Approve this plan and start future periods"
                        }
                    } else if quick {
                        "Return to the schedule and continue to authorize this task"
                    } else {
                        "Review the generated plan before enabling"
                    }))
                    .on_click(cx.listener(|app, _, _, cx| app.enable_automation(cx))),
            );
        }
        footer = footer.child(actions);
        col()
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .min_w_0()
            .child(content.into_any_element())
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px_6()
                    .pb_6()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(colors.line))
                    .child(footer),
            )
            .into_any_element()
    }

    fn automation_field(
        &self,
        title: &str,
        id: &str,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        col()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(label(title.to_string(), cx))
            .child(Input::new(input).id(id.to_string()).w_full())
            .into_any_element()
    }

    fn automation_area(
        &self,
        title: &str,
        id: &str,
        input: &Entity<TextareaState>,
        height: Option<f32>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut textarea = Textarea::new(input).w_full();
        if let Some(height) = height {
            textarea = textarea.h(px(height));
        }
        col()
            .gap_1()
            .w_full()
            .min_w_0()
            .child(label(title.to_string(), cx))
            .child(
                div()
                    .id(id.to_string())
                    .w_full()
                    .min_w_0()
                    .child(textarea)
                    .map(observed),
            )
            .into_any_element()
    }
}

fn when(condition: bool, yes: impl IntoElement, no: impl IntoElement) -> AnyElement {
    if condition {
        yes.into_any_element()
    } else {
        no.into_any_element()
    }
}

struct ResearchKinds;
impl ResearchKinds {
    fn labels() -> [&'static str; 4] {
        ["Plan", "Collect", "Analyze", "Report"]
    }
}


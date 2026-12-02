//! Shared action affordances. Keep geometry here and state colors in appearance.rs.
use crate::appearance::palette;
use gpui_kit::{
    component::{
        Selectable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};

pub fn button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(crate::i18n::tr(text))
        .h(px(32.))
        .px_3()
        .rounded(px(crate::appearance::CONTROL_RADIUS))
}
/// Auxiliary actions use the main-branch ghost style without competing with
/// the primary action. Labels remain visible at rest.
pub fn quiet_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    button(id, text).ghost()
}
/// Documented compound exception: rows, tree items, segmented tabs and menu
/// entries already own their surface, so a second border would read as a nested
/// control. Keep this helper for compound targets; standalone auxiliary
/// actions use quiet_button even though both currently share ghost styling.
pub fn row_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    button(id, text).ghost()
}
pub fn tool_icon(
    id: impl Into<ElementId>,
    icon: assets::IconName,
    name: impl Into<SharedString>,
) -> Button {
    let name = crate::i18n::tr(name);
    Button::new(id)
        .ghost()
        .h(px(32.))
        .rounded(px(crate::appearance::CONTROL_RADIUS))
        .icon(icon)
        .w(px(32.))
        .px_0()
        .tooltip(crate::i18n::tr(name.clone()))
        .accessibility_label(crate::i18n::tr(name))
}
pub fn primary_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    button(id, text).primary().font_weight(FontWeight::MEDIUM)
}
/// Destructive secondary action: red outline and tint keep stopping a run or
/// removing work distinct from ordinary Close/Cancel (DESIGN: Danger).
pub fn danger_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    button(id, text).outline().danger()
}
pub fn link_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    button(id, text).link().px_0().self_start().max_w_full()
}
/// Readable link-style text for long titles. Unlike `link_button`, it wraps
/// instead of forcing a compact control surface around the label.
pub fn link_text(id: impl Into<ElementId>, text: impl Into<SharedString>, _cx: &App) -> Button {
    let text = crate::i18n::tr(text);
    let tooltip = crate::views::wrapped_tooltip(&text);
    button(id, text.clone())
        .link()
        .h_auto()
        .px_0()
        .py_0p5()
        .self_start()
        .max_w_full()
        .whitespace_normal()
        .tooltip(tooltip)
        .accessibility_label(text)
}
/// Selection control, not an advancing action: the selected state uses the
/// accent surface/text on a bordered control so it cannot be mistaken for the
/// one primary action in the group (DESIGN: Selection).
pub fn select_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> Button {
    let colors = palette(cx);
    let selected_style = ButtonCustomVariant::new(cx)
        .color(rgb(colors.accent).into())
        .foreground(rgb(colors.accent).into())
        .hover(rgb(colors.accent_surface).into())
        .active(rgb(colors.accent_surface).into());
    button(id, text)
        .when(selected, |b| b.outline().custom(selected_style))
        .selected(selected)
        .toggled(selected)
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct SingleLineShapeKey {
    title: SharedString,
    width_bits: u32,
    font_size_bits: u32,
    font_weight_bits: u32,
    color_bits: [u32; 4],
    font_family: SharedString,
}

thread_local! {
    static SINGLE_LINE_SHAPE_CACHE: std::cell::RefCell<
        std::collections::HashMap<SingleLineShapeKey, std::rc::Rc<ShapedLine>>,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

// Measure shaped glyphs, including CJK fallback fonts, before adding an ellipsis.
pub fn single_line_text(id: impl Into<ElementId>, title: impl Into<String>) -> Stateful<Div> {
    let title = title.into();
    div()
        .h_5()
        .flex_1()
        .min_w_0()
        .id(id)
        .role(Role::Label)
        .aria_label(crate::i18n::tr(title.clone()))
        .overflow_hidden()
        .child(
            canvas(
                {
                    let title: SharedString = title.replace(['\r', '\n'], " ").into();
                    move |bounds, window, _| {
                        let style = window.text_style();
                        let font_size = style.font_size.to_pixels(window.rem_size());
                        let key = SingleLineShapeKey {
                            title: title.clone(),
                            width_bits: f32::from(bounds.size.width).to_bits(),
                            font_size_bits: f32::from(font_size).to_bits(),
                            font_weight_bits: style.font_weight.0.to_bits(),
                            color_bits: [
                                style.color.h.to_bits(),
                                style.color.s.to_bits(),
                                style.color.l.to_bits(),
                                style.color.a.to_bits(),
                            ],
                            font_family: style.font_family.clone(),
                        };
                        if let Some(cached) = SINGLE_LINE_SHAPE_CACHE
                            .with(|cache| cache.borrow().get(&key).cloned())
                        {
                            return cached;
                        }
                        let shape = |text: SharedString| {
                            window.text_system().shape_line(
                                text.clone(),
                                font_size,
                                &[style.to_run(text.len())],
                                None,
                            )
                        };
                        let shaped = {
                            let full = shape(title.clone());
                            if full.width <= bounds.size.width {
                                full
                            } else {
                                // GPUI's per-character ellipsis estimate can undercount
                                // mixed CJK text. Fit the actual shaped glyphs instead.
                                let suffix = shape("…".into());
                                if suffix.width > bounds.size.width {
                                    shape("".into())
                                } else {
                                    let mut end = full
                                        .index_for_x(bounds.size.width - suffix.width)
                                        .unwrap_or(title.len());
                                    loop {
                                        let candidate =
                                            shape(format!("{}…", title[..end].trim_end()).into());
                                        if candidate.width <= bounds.size.width || end == 0 {
                                            break candidate;
                                        }
                                        end = full
                                            .runs
                                            .iter()
                                            .flat_map(|run| &run.glyphs)
                                            .map(|glyph| glyph.index)
                                            .filter(|&index| index < end)
                                            .max()
                                            .unwrap_or(0);
                                    }
                                }
                            }
                        };
                        let shaped = std::rc::Rc::new(shaped);
                        SINGLE_LINE_SHAPE_CACHE.with(|cache| {
                            let mut cache = cache.borrow_mut();
                            if cache.len() >= 1024 {
                                cache.clear();
                            }
                            cache.insert(key, shaped.clone());
                        });
                        shaped
                    }
                },
                |bounds, line, window, cx| {
                    if let Err(error) = line.paint(
                        bounds.origin,
                        bounds.size.height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    ) {
                        eprintln!("Could not paint task title: {error}");
                    }
                },
            )
            .w_full()
            .h_full(),
        )
}

/// Long menu labels wrap, including mixed CJK text.
/// The tooltip keeps the complete value predictable for unusually long names.
pub fn task_menu_item(title: String) -> gpui_kit::component::menu::PopupMenuItem {
    labeled_menu_item("menu-task-title", title)
}

/// A menu row with a stable id, wrapped long labels and the complete value in
/// its tooltip. Menu rows are a documented compound exception: no extra border
/// inside the popup.
pub fn labeled_menu_item(
    id: impl Into<ElementId>,
    title: String,
) -> gpui_kit::component::menu::PopupMenuItem {
    let id = id.into();
    gpui_kit::component::menu::PopupMenuItem::element(move |w, _| {
        row_button(id.clone(), "")
            .w((w.viewport_size().width - px(100.)).min(px(440.)))
            .h_auto()
            .min_h(px(20.))
            .p_0()
            .min_w_0()
            .tooltip(crate::i18n::tr(title.clone()))
            .accessibility_label(crate::i18n::tr(title.clone()))
            // Long English/CJK labels wrap instead of disappearing at a fixed
            // one-line width; the tooltip remains for unusually long values.
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .line_height(relative(1.35))
                    .child(title.clone()),
            )
    })
}

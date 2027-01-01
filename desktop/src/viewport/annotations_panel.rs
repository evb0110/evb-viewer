//! The Annotations sidebar panel (`PdfAnnotationsPanel.vue`): three stacked
//! parts — tools (with active-mode chips only when a mode is on), the
//! `Viewer::notes_element(column, cx)` list, and the inline style inspector below it.
//!
//! All style calculations, steppers, sliders, colour pickers, and numeric
//! editors are shared directly with `viewport/styles.rs` (single owner).
use super::{
    Viewer,
    editor::{SWATCHES, Tool, color_name},
    figures::Figure,
    styles::{
        Controls, DRAW_PRESETS, Property, Stepper, TURN_LEFT, TURN_RIGHT, Target, draw_preset,
    },
};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::ui::swatch;
use crate::{
    shell::{
        commands::{Action, Origin},
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{self, TooltipExt as _, tokens},
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, PathBuilder, Pixels, Role, SharedString, Window, canvas, div, point,
    prelude::*, px, rgba, svg,
};
use serde_json::json;

/// Stable's 12 tools in exact `PdfAnnotationToolbar.vue` order: Select plus
/// `ANNOTATION_MENU_TOOLS` (`app/utils/annotationMenuTools.ts`).
const PANEL_TOOLS: [(&str, Option<Tool>, &str, &str); 12] = [
    (
        "annotation-tool-select",
        None,
        "annotations.select",
        "ph:cursor",
    ),
    (
        "annotation-tool-draw",
        Some(Tool::Draw),
        "annotations.draw",
        "ph:pen-nib",
    ),
    (
        "annotation-tool-text",
        Some(Tool::Text),
        "annotations.text",
        "ph:text-t",
    ),
    (
        "annotation-tool-note",
        Some(Tool::Note),
        "annotations.createNotes",
        "ph:chat-circle-dots",
    ),
    (
        "annotation-tool-highlight",
        Some(Tool::Highlight),
        "annotations.highlight",
        "ph:highlighter",
    ),
    (
        "annotation-tool-underline",
        Some(Tool::Underline),
        "annotations.underline",
        "ph:text-underline",
    ),
    (
        "annotation-tool-strikethrough",
        Some(Tool::StrikeOut),
        "annotations.strikethrough",
        "ph:text-strikethrough",
    ),
    (
        "annotation-tool-squiggly",
        Some(Tool::Squiggly),
        "annotations.squiggly",
        "ph:wave-sine",
    ),
    (
        "annotation-tool-rectangle",
        Some(Tool::Shape(Figure::Rectangle)),
        "annotations.rectangle",
        "ph:rectangle",
    ),
    (
        "annotation-tool-circle",
        Some(Tool::Shape(Figure::Circle)),
        "annotations.circle",
        "ph:circle",
    ),
    (
        "annotation-tool-line",
        Some(Tool::Shape(Figure::Line)),
        "annotations.line",
        "ph:line-segment",
    ),
    (
        "annotation-tool-arrow",
        Some(Tool::Shape(Figure::Arrow)),
        "annotations.arrow",
        "ph:arrow-up-right",
    ),
];

fn format_stepper_value(
    stepper: Stepper,
    value: f64,
    mixed: bool,
    mixed_label: &str,
    strings: &crate::shell::catalog::Strings,
) -> String {
    if mixed {
        mixed_label.to_owned()
    } else if stepper.percent {
        strings.format_percent((value * 100.).round() as i64)
    } else {
        ui::format_localized_number(value, 1, strings.decimal_separator())
    }
}

/// Stable `PdfAnnotationFillControl.vue`: diagonal slash over muted background for
/// empty/no-fill, and 135-degree diagonal split for mixed fill values.
fn fill_well_state_canvas(
    mixed: bool,
    bg_muted: Hsla,
    bg_accented: Hsla,
    text_muted: Hsla,
    scale: f32,
) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            if bounds.size.width <= px(2.) || bounds.size.height <= px(2.) {
                return;
            }
            if mixed {
                let mut upper = PathBuilder::fill();
                upper.move_to(point(bounds.left(), bounds.top()));
                upper.line_to(point(bounds.right(), bounds.top()));
                upper.line_to(point(bounds.left(), bounds.bottom()));
                upper.close();
                if let Ok(path) = upper.build() {
                    window.paint_path(path, bg_accented);
                }
                let mut lower = PathBuilder::fill();
                lower.move_to(point(bounds.right(), bounds.top()));
                lower.line_to(point(bounds.right(), bounds.bottom()));
                lower.line_to(point(bounds.left(), bounds.bottom()));
                lower.close();
                if let Ok(path) = lower.build() {
                    window.paint_path(path, text_muted);
                }
            } else {
                let mut bg = PathBuilder::fill();
                bg.move_to(point(bounds.left(), bounds.top()));
                bg.line_to(point(bounds.right(), bounds.top()));
                bg.line_to(point(bounds.right(), bounds.bottom()));
                bg.line_to(point(bounds.left(), bounds.bottom()));
                bg.close();
                if let Ok(path) = bg.build() {
                    window.paint_path(path, bg_muted);
                }
                let mut slash = PathBuilder::stroke(px(1.5 * scale));
                slash.move_to(point(bounds.left(), bounds.top()));
                slash.line_to(point(bounds.right(), bounds.bottom()));
                if let Ok(path) = slash.build() {
                    window.paint_path(path, text_muted);
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}

/// The search header and the whole empty-list hint. In a short window the
/// inspector yields this much first and scrolls, whatever tool is chosen.
const LIST_FLOOR: f32 = 126.0;

/// Steady height of the Tool defaults / Style inspector across tools at 100%
/// scale so the divider never jumps when switching tools, tall enough to show
/// Draw's two-row 24 px colour swatches, sliders, and Pen/Pencil/Marker presets
/// without clipping at the default sidebar width.
const INSPECTOR_HEIGHT: f32 = 280.0;

impl Viewer {
    pub(super) fn annotations_panel(
        &mut self,
        sidebar_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.retain_tool_sliders();
        let scroll = self
            .tab
            .sidebar
            .as_ref()
            .map(|s| s.annotations_scroll.clone())
            .unwrap_or_default();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let palette = crate::ui::contrast::palette(active.dark);
        let scale = active.scale();
        let labels = active.strings.clone();

        let column = ui::panel::Column::new(sidebar_width, scale);
        let sidebar_width = column.inner;
        let tools = self.annotations_tools_section(sidebar_width, scale, theme, &labels, cx);
        let list = self.notes_element(column, cx);
        let inspector =
            self.annotations_inspector_section(column, scale, theme, palette, &labels, window, cx);

        crate::ui::focus_ring_scroll_y("annotations-panel", scale)
            .debug_selector(|| "annotations-panel".into())
            .flex_1()
            .track_scroll(&scroll)
            .gap(px(tokens::SIDEBAR_ROW_GAP * scale))
            .pt(px(tokens::SIDEBAR_CONTENT_PADDING * scale))
            .child(
                column
                    .element()
                    .debug_selector(|| "annotations-tools-slot".into())
                    .flex_none()
                    .child(tools),
            )
            .child(
                div()
                    .debug_selector(|| "annotations-list-slot".into())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(LIST_FLOOR * scale))
                    .overflow_hidden()
                    .child(list),
            )
            .child(inspector)
            .into_any_element()
    }

    fn annotations_tools_section(
        &self,
        sidebar_width: f32,
        scale: f32,
        theme: Theme,
        labels: &crate::shell::catalog::Strings,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let inner_width = sidebar_width;
        // Stable `@container (max-width: 12rem)` switches 6 columns -> 4 columns.
        let cols: usize = if inner_width <= 192.0 * scale { 4 } else { 6 };
        let visual_busy = self.visual_busy_shown(cx);
        let can_annotate = self.can_annotate() && !visual_busy;
        let current_tool = self.tool_in_hand(cx);
        // Measured from `PdfAnnotationToolbar.vue`: width 100% of column, height --app-control-height-md (36 px),
        // icon --app-space-14xl (17.6 px), gap --app-space-sm (4 px).
        let grid_gap = tokens::SPACE_SM * scale;
        let cell_width = ((inner_width - (cols.saturating_sub(1)) as f32 * grid_gap) / cols as f32)
            .max(tokens::CONTROL_HEIGHT_XS * scale);
        let button_height = px(tokens::CONTROL_HEIGHT_MD * scale);
        let icon_size = px(tokens::SPACE_14XL * scale);
        let button_radius = px(tokens::CONTROL_RADIUS * scale);

        let cell = |id, icon, label: String| {
            ui::IconButton::new(id, icon, label)
                .width(px(cell_width))
                .height(button_height)
                .icon_size(icon_size)
                .radius(button_radius)
        };
        let stop_tip =
            |label: &str| format!("{label}\n{}", labels.text("annotations.pressAgainToStop"));

        let mut rows = Vec::new();
        for chunk in PANEL_TOOLS.chunks(cols) {
            let mut row = div().flex().items_center().gap(px(grid_gap)).w_full();
            for &(id, tool, label_key, icon) in chunk {
                let is_active = if let Some(tool) = tool {
                    current_tool == Some(tool)
                } else {
                    current_tool.is_none() && !self.hand && self.area.is_none()
                };
                let disabled = tool.is_some() && !can_annotate;
                let label = labels.text(label_key).to_owned();
                let stop_tip = stop_tip(&label);
                let entity = cx.entity();
                let btn = cell(id, icon, label)
                    .pressed(is_active)
                    .disabled(disabled)
                    .when(tool.is_some() && is_active, |btn| {
                        btn.tooltip_text(stop_tip)
                    })
                    .on_click(move |_, window, cx| {
                        entity.update(cx, |viewer, cx| {
                            viewer.after_note(window, cx, move |viewer, window, cx| {
                                if let Some(t) = tool {
                                    if viewer.editor.busy()
                                        || viewer
                                            .shared()
                                            .is_some_and(|shared| shared.read(cx).saving)
                                    {
                                        return;
                                    }
                                    viewer.arm(t, cx);
                                } else {
                                    viewer.choose_pointer(false, cx);
                                    viewer.record(json!({"event": "tool", "tool": "None"}));
                                }
                                let target = viewer.focus_handle(cx);
                                window.focus(&target, cx);
                            });
                        });
                    });
                let btn_slot = div()
                    .when(id == "annotation-tool-select", |el| {
                        el.debug_selector(|| "annotation-tool-select-slot".into())
                    })
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_center()
                    .child(btn);
                row = row.child(btn_slot);
            }
            rows.push(row);
        }
        // Under the tools, so that none of them moves: select drawings, and delete what is selected.
        let selecting = self.area == Some(Action::SelectDrawings);
        let nothing = self.editor.selected.is_empty();
        let group = [
            ("annotation-select-drawings", Action::SelectDrawings, false),
            (
                "annotation-delete-selected",
                Action::DeleteAnnotation,
                nothing,
            ),
        ]
        .map(|(id, action, idle)| {
            let (_, label_key, icon) = action.descriptor();
            let label = labels.text(label_key).to_owned();
            let stop_tip = stop_tip(&label);
            cell(id, icon, label)
                .disabled(!can_annotate || idle)
                .when(action == Action::SelectDrawings, |btn| {
                    btn.pressed(selecting)
                        .when(selecting, |btn| btn.tooltip_text(stop_tip))
                })
                .on_click(cx.listener(move |viewer, _, window, cx| {
                    viewer.run_action(action, Origin::Toolbar, window, cx);
                    let target = viewer.focus_handle(cx);
                    window.focus(&target, cx);
                }))
        });
        rows.push(div().flex().gap(px(grid_gap)).children(group));

        let tool_grid = div()
            .id("annotation-tool-grid")
            .role(Role::Group)
            .aria_label(labels.text("annotations.annotations").to_owned())
            .flex()
            .flex_col()
            .gap(px(grid_gap))
            .children(rows);

        let show_keep_active =
            self.can_toggle_keep_tool_active(cx) && active.annotation_keep_active;
        let show_pen_tablet = active.pen_tablet_mode;
        let keep_chip_focus = self.tab.sidebar.as_ref().map(|s| s.keep_tool_chip.clone());
        let pen_chip_focus = self.tab.sidebar.as_ref().map(|s| s.pen_tablet_chip.clone());
        let active_modes = (show_keep_active || show_pen_tablet).then(|| {
            let mut chips = div()
                .debug_selector(|| "annotations-active-modes".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_XS * scale));
            if show_keep_active {
                let mode_label = labels.text("annotations.keepActive").to_owned();
                let turn_off = labels
                    .text("annotations.turnOffMode")
                    .replace("{mode}", &mode_label);
                chips = chips.child(self.active_mode_chip(
                    "annotation-active-keep-tool",
                    mode_label,
                    turn_off,
                    keep_chip_focus,
                    scale,
                    theme,
                    cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        let chip_had_focus = viewer
                            .tab
                            .sidebar
                            .as_ref()
                            .is_some_and(|s| s.keep_tool_chip.is_focused(window));
                        if viewer.set_keep_tool_active(false, cx)
                            && chip_had_focus
                            && let Some(more) = viewer
                                .tab
                                .sidebar
                                .as_ref()
                                .map(|s| s.annotations_more.clone())
                        {
                            window.focus(&more, cx);
                        }
                    }),
                ));
            }
            if show_pen_tablet {
                let mode_label = labels.text("annotations.penTabletMode").to_owned();
                let turn_off = labels
                    .text("annotations.turnOffMode")
                    .replace("{mode}", &mode_label);
                chips = chips.child(self.active_mode_chip(
                    "annotation-active-pen-tablet",
                    mode_label,
                    turn_off,
                    pen_chip_focus,
                    scale,
                    theme,
                    cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        let chip_had_focus = viewer
                            .tab
                            .sidebar
                            .as_ref()
                            .is_some_and(|s| s.pen_tablet_chip.is_focused(window));
                        if cx.global::<Settings>().active.pen_tablet_mode {
                            viewer.run_action(Action::PenTabletMode, Origin::Toolbar, window, cx);
                        }
                        if chip_had_focus
                            && !cx.global::<Settings>().active.pen_tablet_mode
                            && let Some(sidebar) = viewer.tab.sidebar.as_ref()
                        {
                            let next = if viewer.can_toggle_keep_tool_active(cx)
                                && cx.global::<Settings>().active.annotation_keep_active
                            {
                                sidebar.keep_tool_chip.clone()
                            } else {
                                sidebar.annotations_more.clone()
                            };
                            window.focus(&next, cx);
                        }
                    }),
                ));
            }
            chips
        });

        div()
            .debug_selector(|| "annotations-tools".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(tokens::SIDEBAR_ROW_GAP * scale))
            .pb(px(tokens::SPACE_SM * scale))
            .child(tool_grid)
            .children(active_modes)
            .into_any_element()
    }

    #[expect(clippy::too_many_arguments)]
    fn active_mode_chip(
        &self,
        id: &'static str,
        label: String,
        turn_off_label: String,
        focus: Option<gpui::FocusHandle>,
        scale: f32,
        theme: Theme,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .when_some(focus, |el, handle| el.track_focus(&handle))
            .role(Role::Button)
            .keyboard_control(theme)
            .aria_label(turn_off_label.clone())
            .app_tooltip(turn_off_label, "")
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_XS * scale))
            .max_w_full()
            .h(px(tokens::CONTROL_HEIGHT_XS * scale))
            .px(px(tokens::SPACE_SM * scale))
            .rounded(px(tokens::CONTROL_RADIUS * scale))
            .text_size(px(tokens::TEXT_SIZE_META * scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.bar.on_ink)
            .control_states(theme.bar, true)
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .on_click(on_click)
            .child(div().min_w_0().truncate().child(label))
            .child(
                svg()
                    .path("ph:x")
                    .flex_none()
                    .size(px(tokens::CONTROL_ICON_XS * scale))
                    .text_color(theme.bar.on_ink),
            )
            .into_any_element()
    }

    #[expect(clippy::too_many_arguments)]
    fn annotations_inspector_section(
        &mut self,
        column: ui::panel::Column,
        scale: f32,
        theme: Theme,
        palette: tokens::Palette,
        labels: &crate::shell::catalog::Strings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // When placing an image, the on-page image controls own rotation/apply/cancel.
        let controls = if self.editor.image.is_some() {
            None
        } else {
            self.style_controls(cx)
        };
        let heading_key = if matches!(
            controls,
            Some(Controls {
                target: Target::Selected,
                ..
            })
        ) {
            "annotations.selectedProperties"
        } else {
            "annotations.toolDefaults"
        };
        let heading = labels.text(heading_key).to_owned();

        let body = if let Some(controls) = controls {
            self.annotations_inspector_controls(
                controls,
                column.inner,
                scale,
                theme,
                palette,
                labels,
                window,
                cx,
            )
        } else {
            self.retain_style_numbers(&[]);
            let has_annotations = self
                .document
                .as_ref()
                .and_then(|doc| doc.edits.as_ref())
                .is_some_and(|edits| edits.live().next().is_some());
            let idle_key = if has_annotations {
                "annotations.styleDescription"
            } else {
                "annotations.styleDescriptionNoAnnotations"
            };
            div()
                .id("annotation-inspector-idle")
                .message(Voice::Quiet, labels.text(idle_key).to_owned())
                .flex()
                .items_start()
                .gap_2()
                .py_1()
                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                .text_color(theme.muted)
                .child(
                    svg()
                        .path("ph:sliders-horizontal")
                        .flex_none()
                        .size(px(14.0 * scale))
                        .mt(px(1.0))
                        .text_color(theme.muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(labels.text(idle_key).to_owned()),
                )
                .into_any_element()
        };

        column
            .band(&theme, ui::panel::Divider::Top, |inner| {
                inner
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SIDEBAR_ROW_GAP * scale))
                    .pt(px(tokens::SPACE_3XL * scale))
                    .pb(px(tokens::SPACE_SM * scale))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(heading.clone()),
                    )
                    .child(
                        crate::ui::focus_ring_scroll_y("annotation-inspector-body", scale)
                            .debug_selector(|| "annotation-inspector-body".into())
                            .flex_1()
                            .pt(crate::ui::focus_ring_bleed(scale))
                            .child(
                                div()
                                    .debug_selector(|| "annotation-inspector-content".into())
                                    .child(body),
                            ),
                    )
            })
            .id("annotation-inspector-region")
            .debug_selector(|| "annotation-inspector".into())
            .role(Role::Region)
            .aria_label(heading)
            .flex_basis(px(INSPECTOR_HEIGHT * scale))
            .flex_shrink_1()
            .min_h(px(68. * scale))
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|viewer, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && viewer.cancel_tool_sliders(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    #[expect(clippy::too_many_arguments)]
    fn annotations_inspector_controls(
        &mut self,
        controls: Controls,
        sidebar_width: f32,
        scale: f32,
        theme: Theme,
        palette: tokens::Palette,
        labels: &crate::shell::catalog::Strings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(notice_key) = controls.read_only {
            self.retain_style_numbers(&[]);
            return div()
                .debug_selector(|| "annotation-read-only-notice".into())
                .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                .text_color(theme.muted)
                .child(labels.text(notice_key).to_owned())
                .into_any_element();
        }
        let active_number_fields: Vec<&'static str> = controls
            .steppers
            .iter()
            .filter_map(|(stepper, _, setting)| setting.is_none().then_some(stepper.field))
            .collect();
        self.retain_style_numbers(&active_number_fields);
        let decimal_sep = labels.decimal_separator();

        let mut rows: Vec<AnyElement> = Vec::new();
        let step_bg: Hsla = gpui::rgba(palette.bg_muted).into();

        if controls.has_color {
            let current = self.current_color(cx).map(str::to_owned);
            let color_prefix = labels.text("annotationProperties.color").to_owned();
            // Swatches stay at least 24×24; narrow panels show two balanced rows of 5
            // sized against the actual interior width of the panel column.
            let inspector_inner = (sidebar_width - 1.0).max(0.0);
            let desired_size = tokens::ANNOTATION_COLOR_CONTROL_SIZE * scale;
            let single_row_gap = tokens::SPACE_XS * scale;
            let two_rows = inspector_inner < 10.0 * desired_size + 9.0 * single_row_gap;
            let swatch_gap = if two_rows {
                tokens::SPACE_SM * scale
            } else {
                single_row_gap
            };
            let swatch_size = if two_rows {
                let max_five = ((inspector_inner - 4.0 * swatch_gap) / 5.0).floor();
                desired_size
                    .min(max_five)
                    .max(tokens::ANNOTATION_COLOR_CONTROL_SIZE)
            } else {
                desired_size
            };
            let swatch_radius = tokens::CONTROL_RADIUS * scale;
            let mut swatch_cells: Vec<AnyElement> = Vec::with_capacity(SWATCHES.len() + 1);
            for (index, color) in SWATCHES.iter().copied().enumerate() {
                let rgb = u32::from_str_radix(&color[1..], 16).unwrap_or_default();
                let picked = current
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(color));
                let swatch_label = color_name(color)
                    .map_or(color, |key| labels.text(key))
                    .to_owned();
                let id = SharedString::from(format!("panel-swatch-{color}"));
                let fill = Some(gpui::rgb(rgb).into());
                let swatch_el = swatch::swatch(id, fill, picked, px(swatch_size), theme)
                    .when(index == 0, |el| {
                        el.debug_selector(|| "panel-swatch-first".into())
                    })
                    .when(index == 5, |el| {
                        el.debug_selector(|| "panel-swatch-sixth".into())
                    })
                    .role(Role::Button)
                    .focusable()
                    .tab_stop(true)
                    .aria_label(swatch_label.clone())
                    .aria_toggled(gpui::Toggled::from(picked))
                    .app_tooltip(swatch_label, "")
                    .rounded(px(swatch_radius))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        viewer.pick_color(color, cx);
                    }));
                swatch_cells.push(swatch_el.into_any_element());
            }
            // Reserved 10th cell: when the active colour is outside the 9 presets,
            // Stable shows it filled and selected at the end; clicking opens ColorPicker.
            let custom_active = current
                .as_deref()
                .filter(|c| !SWATCHES.iter().any(|s| s.eq_ignore_ascii_case(c)));
            let custom_rgb = custom_active.and_then(crate::shell::settings::parse_hex_rrggbb);
            let initial_custom = current.clone().unwrap_or_default();
            let custom_label = {
                let custom = labels.text("annotationProperties.customColor");
                custom_active
                    .map_or_else(|| format!("{custom}…"), |color| format!("{custom} {color}"))
            };
            let custom_el = match custom_rgb {
                Some(rgb) => {
                    let fill = Some(gpui::rgb(rgb).into());
                    swatch::swatch("style-color-custom", fill, true, px(swatch_size), theme)
                        .debug_selector(|| "panel-swatch-custom-active".into())
                }
                None => div()
                    .id("style-color-custom")
                    .debug_selector(|| "style-color-custom".into())
                    .flex_none()
                    .size(px(swatch_size))
                    .border_1()
                    .border_color(theme.border)
                    .bg(step_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                    .text_color(theme.muted)
                    .control_states(theme.bar, false)
                    .child("…"),
            };
            let color_trigger_focus = self.ensure_style_trigger_focus(Property::Color, cx);
            let custom_el = custom_el
                .role(Role::Button)
                .keyboard_swatch(&color_trigger_focus, theme)
                .aria_label(custom_label.clone())
                .aria_toggled(gpui::Toggled::from(custom_rgb.is_some()))
                .app_tooltip(custom_label, "")
                .rounded(px(swatch_radius))
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    let already_open = viewer
                        .editor
                        .color_popover
                        .as_ref()
                        .is_some_and(|p| p.read(cx).is_open());
                    if already_open {
                        if let Some(p) = viewer.editor.color_popover.clone() {
                            p.update(cx, |p, cx| p.close(true, window, cx));
                        }
                    } else {
                        viewer.open_style_color(Property::Color, &initial_custom, window, cx);
                    }
                }));
            let color_popover = self.ensure_style_popover(Property::Color, cx);
            let color_popover_content =
                self.style_color_popover_content(Property::Color, window, cx);
            let custom_trigger = ui::popover(
                &color_popover,
                "style-color-popover",
                color_prefix,
                custom_el,
                color_popover_content,
                cx,
            )
            .side(ui::PopoverSide::Bottom)
            .align(ui::PopoverAlign::End);
            swatch_cells.push(custom_trigger.into_any_element());
            let viewer_swatch = cx.entity();
            let swatch_grid = if two_rows {
                let second_cells = swatch_cells.split_off(5);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(swatch_gap))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(swatch_gap))
                            .children(swatch_cells),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(swatch_gap))
                            .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                                if let Some(&custom) = bounds.last() {
                                    viewer_swatch.update(cx, |v, _| {
                                        v.style_buttons.push(("style-color-custom", custom));
                                    });
                                }
                            })
                            .children(second_cells),
                    )
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap(px(swatch_gap))
                    .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                        if let Some(&custom) = bounds.last() {
                            viewer_swatch.update(cx, |v, _| {
                                v.style_buttons.push(("style-color-custom", custom));
                            });
                        }
                    })
                    .children(swatch_cells)
            };
            rows.push(swatch_grid.into_any_element());
        }

        let mixed_label = labels.text("annotations.mixedValues").to_owned();
        // Measured from `.style-step-button`: --app-annotation-action-size (28 px) filled square.
        let step_size = px(tokens::ANNOTATION_ACTION_SIZE * scale);
        let step_icon = px(tokens::ICON_SIZE_XS * scale);
        let step_radius = px(tokens::CONTROL_RADIUS * scale);
        let label_size = px(tokens::TEXT_SIZE_SECONDARY * scale);
        let meta_size = px(tokens::TEXT_SIZE_META * scale);

        for &(stepper, current, setting) in &controls.steppers {
            let name = labels
                .text(stepper.label)
                .trim_end_matches(", %")
                .to_owned();
            let entity = cx.entity();
            if let Some(set) = setting {
                // Tool default: label + value header over `-` [slider] `+` (`PdfAnnotationStyleEditor.vue`).
                let slider = self.tool_slider(stepper, current.value, set, window, cx);
                let live_value = {
                    let v = f64::from(slider.read(cx).value(cx));
                    if stepper.percent { v / 100. } else { v }
                };
                let shown = format_stepper_value(stepper, live_value, false, &mixed_label, labels);
                let less_id = stepper.less.0;
                let more_id = stepper.more.0;
                let less_entity = entity.clone();
                let more_entity = entity;
                let less_btn = ui::IconButton::new(
                    SharedString::from(format!("panel-{less_id}")),
                    "ph:minus",
                    labels.text(stepper.less.1).to_owned(),
                )
                .size(step_size)
                .icon_size(step_icon)
                .radius(step_radius)
                .disabled(live_value <= stepper.min + 1e-6)
                .on_click(move |_, _, cx| {
                    less_entity.update(cx, |viewer, cx| viewer.step_style(less_id, cx));
                });
                let more_btn = ui::IconButton::new(
                    SharedString::from(format!("panel-{more_id}")),
                    "ph:plus",
                    labels.text(stepper.more.1).to_owned(),
                )
                .size(step_size)
                .icon_size(step_icon)
                .radius(step_radius)
                .disabled(live_value >= stepper.max - 1e-6)
                .on_click(move |_, _, cx| {
                    more_entity.update(cx, |viewer, cx| viewer.step_style(more_id, cx));
                });
                let less_slot = div()
                    .when(less_id == "style-width-less", |el| {
                        el.debug_selector(|| "panel-style-step-btn".into())
                    })
                    .child(less_btn);
                let slider_id = if stepper.percent {
                    "style-opacity-slider"
                } else {
                    "style-width-slider"
                };
                let bounds_entity = cx.entity();
                rows.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(tokens::SPACE_SM * scale))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(tokens::SPACE_MD * scale))
                                .child(
                                    div()
                                        .text_size(label_size)
                                        .text_color(theme.muted)
                                        .child(name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(meta_size)
                                        .text_color(theme.text)
                                        .child(shown),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(tokens::SPACE_XL * scale))
                                .on_children_prepainted(
                                    move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                                        bounds_entity.update(cx, |v, _| {
                                            v.style_buttons.extend(
                                                [less_id, slider_id, more_id]
                                                    .into_iter()
                                                    .zip(bounds),
                                            );
                                        });
                                    },
                                )
                                .child(less_slot)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(ui::slider(&slider, name, cx)),
                                )
                                .child(more_btn),
                        )
                        .into_any_element(),
                );
            } else {
                // Selected annotation: inline label + Track H `ui::NumberField` right in its
                // own row (`.annotation-property-number` in `PdfAnnotationStyleEditor.vue`),
                // never replacing the rest of the inspector.
                let field_label = labels.text(stepper.label).to_owned();
                let number_entity = self.style_number_field(stepper, current, window, cx);
                let input_id = if stepper.percent {
                    "style-opacity-input"
                } else {
                    "style-width-input"
                };
                let debug_id = if stepper.percent {
                    "panel-selected-opacity-input"
                } else {
                    "panel-selected-width-input"
                };
                let mut num_el = ui::number_field(
                    &number_entity,
                    SharedString::from(format!("panel-{}", stepper.field)),
                    field_label.clone(),
                    labels.text(stepper.less.1).to_owned(),
                    labels.text(stepper.more.1).to_owned(),
                    cx,
                )
                .density(ui::NumberDensity::Compact)
                .steppers(false)
                .width(px(tokens::ANNOTATION_PROPERTY_INPUT_WIDTH * scale));
                if current.mixed {
                    num_el = num_el.placeholder(mixed_label.clone());
                }
                let commit_number = number_entity.clone();
                let cancel_number = number_entity.clone();
                let field_slot = div()
                    .debug_selector(move || debug_id.into())
                    .capture_action(cx.listener(
                        move |viewer, _: &crate::field::CommitSearch, window, cx| {
                            if commit_number.read(cx).field().read(cx).is_composing() {
                                return;
                            }
                            let target = viewer.focus_handle(cx);
                            cx.defer_in(window, move |_, window, cx| {
                                window.focus(&target, cx);
                            });
                        },
                    ))
                    .capture_action(cx.listener(
                        move |viewer, _: &crate::field::CancelSearch, window, cx| {
                            if cancel_number.read(cx).field().read(cx).is_composing() {
                                return;
                            }
                            let target = viewer.focus_handle(cx);
                            cx.defer_in(window, move |_, window, cx| {
                                window.focus(&target, cx);
                            });
                        },
                    ))
                    .child(num_el);
                let bounds_entity = cx.entity();
                let mut block = div().flex().flex_col().gap_1().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(label_size)
                                .text_color(theme.muted)
                                .child(field_label),
                        )
                        .child(
                            div()
                                .on_children_prepainted(
                                    move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                                        if let Some(&rect) = bounds.first() {
                                            bounds_entity.update(cx, |v, _| {
                                                v.style_buttons.push((input_id, rect));
                                            });
                                        }
                                    },
                                )
                                .child(field_slot),
                        ),
                );
                if let Some(hint_key) = stepper.hint {
                    block = block.child(
                        div()
                            .debug_selector(|| "annotation-text-resize-hint".into())
                            .text_size(ui::font_px(cx, tokens::FONT_SIZE_XS))
                            .text_color(theme.muted)
                            .child(labels.text(hint_key).to_owned()),
                    );
                }
                rows.push(block.into_any_element());
            }
        }

        if let Some(current) = &controls.fill {
            let none = !current.mixed && current.value.is_none();
            let selected = current.value.as_deref().filter(|_| !current.mixed);
            let fill_label = labels.text("annotations.fillColor").to_owned();
            let no_fill_label = labels.text("annotations.noFill").to_owned();
            let well_tip = if current.mixed {
                mixed_label.clone()
            } else if none {
                no_fill_label.clone()
            } else {
                selected.unwrap_or("").to_owned()
            };
            let initial_fill = selected.unwrap_or("").to_owned();
            let rgb = selected.and_then(crate::shell::settings::parse_hex_rrggbb);
            let bg_muted: Hsla = rgba(palette.bg_muted).into();
            let bg_accented: Hsla = rgba(palette.bg_accented).into();
            let fill_trigger_focus = self.ensure_style_trigger_focus(Property::Fill, cx);
            let fill_well = div()
                .id("annotation-fill-well")
                .debug_selector(|| "annotation-fill-well".into())
                .role(Role::Button)
                .keyboard_swatch(&fill_trigger_focus, theme)
                .aria_label(fill_label.clone())
                .app_tooltip(
                    if well_tip.is_empty() {
                        fill_label.clone()
                    } else {
                        format!("{fill_label}: {well_tip}")
                    },
                    "",
                )
                .size(step_size)
                .p(px(tokens::SPACE_3XS * scale))
                .rounded(step_radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.elevated)
                .flex()
                .items_center()
                .justify_center()
                .when_some(rgb, |el, rgb| {
                    el.child(
                        div()
                            .size_full()
                            .rounded(px(tokens::RADIUS_XS * scale))
                            .bg(gpui::rgb(rgb)),
                    )
                })
                .when(rgb.is_none(), |el| {
                    el.child(
                        div()
                            .size_full()
                            .rounded(px(tokens::RADIUS_XS * scale))
                            .overflow_hidden()
                            .child(fill_well_state_canvas(
                                current.mixed,
                                bg_muted,
                                bg_accented,
                                theme.muted,
                                scale,
                            )),
                    )
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    let already_open = viewer
                        .editor
                        .fill_popover
                        .as_ref()
                        .is_some_and(|p| p.read(cx).is_open());
                    if already_open {
                        if let Some(p) = viewer.editor.fill_popover.clone() {
                            p.update(cx, |p, cx| p.close(true, window, cx));
                        }
                    } else {
                        viewer.open_style_color(Property::Fill, &initial_fill, window, cx);
                    }
                }));
            let fill_popover = self.ensure_style_popover(Property::Fill, cx);
            let fill_popover_content = self.style_color_popover_content(Property::Fill, window, cx);
            let fill_trigger = ui::popover(
                &fill_popover,
                "style-fill-popover",
                fill_label.clone(),
                fill_well,
                fill_popover_content,
                cx,
            )
            .side(ui::PopoverSide::Bottom)
            .align(ui::PopoverAlign::End);
            let no_fill_btn = div()
                .id("panel-style-fill-none")
                .role(Role::Button)
                .keyboard_control(theme)
                .aria_label(no_fill_label.clone())
                .aria_toggled(gpui::Toggled::from(none))
                .h(step_size)
                .px(px(tokens::SPACE_3XL * scale))
                .rounded(step_radius)
                .border_1()
                .border_color(if none { theme.primary } else { theme.border })
                .bg(theme.elevated)
                .text_color(theme.text)
                .control_states(theme.raised, none)
                .flex()
                .items_center()
                .justify_center()
                .text_size(meta_size)
                .child(no_fill_label)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.pick_fill(None, cx);
                }));

            let fill_bounds_entity = cx.entity();
            let mut fill_controls = div()
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                    fill_bounds_entity.update(cx, |v, _| {
                        if let Some(&well) = bounds.first() {
                            v.style_buttons.push(("style-fill-custom", well));
                        }
                        if let Some(&none_rect) = bounds.last() {
                            v.style_buttons.push(("style-fill-none", none_rect));
                        }
                    });
                })
                .child(fill_trigger);
            if current.mixed {
                fill_controls = fill_controls.child(
                    div()
                        .text_size(meta_size)
                        .text_color(theme.muted)
                        .child(mixed_label.clone()),
                );
            }
            fill_controls = fill_controls.child(no_fill_btn);

            rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(label_size)
                            .text_color(theme.muted)
                            .child(fill_label),
                    )
                    .child(fill_controls)
                    .into_any_element(),
            );
        }

        if let Some(turn) = &controls.turn {
            let shown = turn
                .angle
                .map(|n| format!("{}°", ui::format_localized_number(n, 2, decimal_sep)))
                .unwrap_or_else(|| mixed_label.clone());
            let entity = cx.entity();
            let ccw_entity = entity.clone();
            let cw_entity = entity;
            let ccw_btn = ui::IconButton::new(
                "panel-style-turn-left",
                "ph:arrow-counter-clockwise",
                labels.text(TURN_LEFT.1).replace("{degrees}", "90"),
            )
            .size(step_size)
            .icon_size(step_icon)
            .radius(step_radius)
            .disabled(!turn.fits)
            .on_click(move |_, _, cx| {
                ccw_entity.update(cx, |viewer, cx| viewer.step_style(TURN_LEFT.0, cx));
            });
            let cw_btn = ui::IconButton::new(
                "panel-style-turn-right",
                "ph:arrow-clockwise",
                labels.text(TURN_RIGHT.1).replace("{degrees}", "90"),
            )
            .size(step_size)
            .icon_size(step_icon)
            .radius(step_radius)
            .disabled(!turn.fits)
            .on_click(move |_, _, cx| {
                cw_entity.update(cx, |viewer, cx| viewer.step_style(TURN_RIGHT.0, cx));
            });
            let turn_bounds_entity = cx.entity();
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(label_size)
                            .text_color(theme.muted)
                            .child(labels.text("annotations.rotation").to_owned()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(tokens::SPACE_SM * scale))
                            .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                                turn_bounds_entity.update(cx, |v, _| {
                                    v.style_buttons.extend(
                                        [TURN_LEFT.0, "", TURN_RIGHT.0].into_iter().zip(bounds),
                                    );
                                });
                            })
                            .child(ccw_btn)
                            .child(
                                div()
                                    .min_w(px(32.0 * scale))
                                    .flex()
                                    .justify_center()
                                    .text_size(label_size)
                                    .text_color(theme.text)
                                    .child(shown),
                            )
                            .child(cw_btn),
                    )
                    .into_any_element(),
            );
        }

        if matches!(controls.target, Target::Tool) && self.editor.tool == Some(Tool::Draw) {
            let styles = &cx.global::<Settings>().active.annotation_styles;
            let current_preset = draw_preset(styles.ink_thickness, styles.ink_opacity);
            let pen_label = labels.text("annotations.penType").to_owned();
            let options = DRAW_PRESETS
                .into_iter()
                .map(|(id, key, _, _)| ui::SegmentOption::new(id, labels.text(key).to_owned()))
                .collect();
            let entity = cx.entity();
            let segmented = ui::SegmentedControl::new(
                "annotation-draw-preset",
                pen_label.clone(),
                options,
                current_preset,
            )
            .equal_widths(true)
            .on_change(move |id, _, cx| {
                entity.update(cx, |viewer, cx| viewer.apply_draw_preset(id, cx));
            });
            let preset_bounds_entity = cx.entity();
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_SM * scale))
                    .child(
                        div()
                            .text_size(label_size)
                            .text_color(theme.muted)
                            .child(pen_label),
                    )
                    .child(
                        div()
                            .on_children_prepainted(move |bounds: Vec<Bounds<Pixels>>, _, cx| {
                                if let Some(&bar) = bounds.first() {
                                    let seg_w = bar.size.width / 3.0;
                                    preset_bounds_entity.update(cx, |v, _| {
                                        for (idx, (id, _, _, _)) in
                                            DRAW_PRESETS.into_iter().enumerate()
                                        {
                                            let origin = gpui::point(
                                                bar.origin.x + seg_w * idx as f32,
                                                bar.origin.y,
                                            );
                                            v.style_buttons.push((
                                                id,
                                                Bounds::new(
                                                    origin,
                                                    gpui::size(seg_w, bar.size.height),
                                                ),
                                            ));
                                        }
                                    });
                                }
                            })
                            .child(segmented),
                    )
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_XL * scale))
            .children(rows)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use crate::history::annotations::Kind;
    use crate::shell::{
        catalog::LANGUAGES,
        settings::{PreferenceEdit, SIDEBAR_WIDTH_DEFAULT, SIDEBAR_WIDTH_MIN, Settings},
    };
    use crate::viewport::{
        editor::Tool,
        figures::Figure,
        styles::{Property, Target},
        tab::{Panel, tests::editable_tab},
    };
    use gpui::{Focusable, px, size};
    use serde_json::json;
    use std::fs;

    #[gpui::test]
    fn annotations_tab_renders_tools_list_and_inspector_and_reaches_all_in_320px_window(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-panel-layout", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        // Tools, opaque list slot, and inline inspector appear in Stable order.
        let tools = cx
            .debug_bounds("annotations-tools")
            .expect("annotations tool grid must render above the list");
        let list = cx
            .debug_bounds("annotations-list-slot")
            .expect("annotations list slot must render between tools and inspector");
        let inspector = cx
            .debug_bounds("annotation-inspector")
            .expect("inline style inspector must render below the list");
        assert!(tools.bottom() <= list.top() + px(1.0));
        assert!(list.bottom() <= inspector.top() + px(1.0));
        assert!(list.size.height > px(40.0));

        // Narrowest (220 px) and default (272 px) sidebar widths in light and dark themes.
        for dark in [false, true] {
            for width in [SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_DEFAULT] {
                cx.update(|_, cx| {
                    Settings::set_preference(PreferenceEdit::Dark(dark), cx);
                    Settings::set_preference(PreferenceEdit::SidebarWidth(width), cx);
                });
                cx.run_until_parked();
                assert!(cx.debug_bounds("annotations-tools").is_some());
                assert!(cx.debug_bounds("annotations-list-slot").is_some());
                assert!(cx.debug_bounds("annotation-inspector").is_some());
            }
        }

        // In a 320 px high window, tools, list, and inspector all stay reachable by scrolling.
        cx.simulate_resize(size(px(900.0), px(320.0)));
        cx.run_until_parked();
        let list_short = cx
            .debug_bounds("annotations-list-slot")
            .expect("list slot present in 320 px window");
        assert!(
            list_short.size.height >= px(100.0),
            "list slot must keep a readable minimum height in a 320 px window, got {:?}",
            list_short.size.height
        );
        let max_scroll_y = cx.read(|cx| {
            view.read(cx)
                .tab
                .sidebar
                .as_ref()
                .map(|s| s.annotations_scroll.max_offset().y)
                .unwrap_or(px(0.0))
        });
        assert!(
            max_scroll_y > px(0.0),
            "320 px window must scroll the annotations panel so tools, list, and inspector remain reachable"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn sidebar_panels_never_overlap_fixed_lower_parts_at_700px_and_125_scale(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (dir, view, cx) = editable_tab("sidebar-no-overlap-700", cx);
        cx.update(|_, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        bookmarks: Some(vec![]),
                        ..Default::default()
                    },
                );
                cx.notify();
            });
        });
        for (scale_idx, label) in [(2usize, "100%"), (4usize, "125%")] {
            cx.update(|_, cx| {
                Settings::set_preference(PreferenceEdit::UiScale(scale_idx), cx);
            });
            cx.simulate_resize(size(px(1024.0), px(700.0)));
            cx.update(|window, cx| {
                window.activate_window();
                view.update(cx, |viewer, cx| {
                    if !viewer.tab.sidebar.as_ref().is_some_and(|s| s.open) {
                        viewer.toggle_sidebar(window, cx);
                    }
                    viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));

            let tools = cx.debug_bounds("annotations-tools-slot").unwrap();
            let list_slot = cx.debug_bounds("annotations-list-slot").unwrap();
            let empty_scroll = cx.debug_bounds("notes-empty-scroll").unwrap();
            let inspector = cx.debug_bounds("annotation-inspector").unwrap();
            assert!(
                tools.bottom() <= list_slot.top() + px(1.0),
                "Annotations tools must not overlap list at {label}: tools={tools:?} list={list_slot:?}"
            );
            assert!(
                list_slot.bottom() <= inspector.top() + px(1.0),
                "Annotations list slot must not overlap Tool defaults at {label}: list={list_slot:?} inspector={inspector:?}"
            );
            // The whole hint shows, and choosing a tool moves nothing.
            let empty = cx.debug_bounds("notes-empty").unwrap();
            assert!(
                empty.bottom() <= empty_scroll.bottom() + px(1.0),
                "Annotations hint must fit at {label}: empty={empty:?} area={empty_scroll:?}"
            );
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.arm(Tool::Draw, cx));
                window.draw(cx).clear(cx);
            });
            assert_eq!(cx.debug_bounds("annotation-inspector"), Some(inspector));
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.editor.disarm();
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            assert!(
                empty_scroll.bottom() <= inspector.top() + px(1.0),
                "Annotations empty caption container must stay above Tool defaults at {label}: empty={empty_scroll:?} inspector={inspector:?}"
            );

            // Pages panel with Page Numbering footer expanded must keep rail above footer.
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.show_sidebar_panel(Panel::Pages, window, cx);
                    if !viewer
                        .tab
                        .sidebar
                        .as_ref()
                        .is_some_and(|s| s.numbering_open)
                    {
                        viewer.toggle_sidebar_numbering(cx);
                    }
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let rail_slot = cx.debug_bounds("pages-rail-slot").unwrap();
            let footer = cx.debug_bounds("sidebar-number-pages").unwrap();
            assert!(
                rail_slot.bottom() <= footer.top() + px(1.0),
                "Pages rail slot must not overlap Number Pages footer at {label}: rail={rail_slot:?} footer={footer:?}"
            );

            // Bookmarks and Search empty states must stay inside the sidebar bounds.
            for panel in [Panel::Bookmarks, Panel::Search] {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.show_sidebar_panel(panel, window, cx);
                    });
                });
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let expected = if panel == Panel::Bookmarks {
                    "bookmarks-empty"
                } else {
                    "search-status"
                };
                let bounds = cx
                    .debug_bounds(expected)
                    .unwrap_or_else(|| panic!("{expected} must render at {label}"));
                assert!(
                    bounds.bottom() <= px(700.0),
                    "{expected} must stay inside 700 px window at {label}: {bounds:?}"
                );
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// The upper one of two panes in a window of normal height.
    struct ShortPane(gpui::Entity<crate::viewport::Viewer>);

    impl gpui::Render for ShortPane {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{ParentElement as _, Styled as _};
            let pane = size(px(455.0), px(150.0));
            self.0.update(cx, |viewer, _| viewer.set_pane(pane));
            gpui::div()
                .flex()
                .w(pane.width)
                .h(pane.height)
                .child(self.0.clone())
        }
    }

    /// A 1366x768 screen at 300 %.
    #[gpui::test]
    fn a_short_window_scrolls_each_sidebar_panel_to_its_end(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (dir, view, cx) = editable_tab("sidebar-short-window", cx);
        cx.simulate_resize(size(px(455.0), px(230.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| viewer.toggle_sidebar(window, cx));
        });
        for panel in [
            Panel::Annotations,
            Panel::Bookmarks,
            Panel::Search,
            Panel::Pages,
        ] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.show_sidebar_panel(panel, window, cx)
                });
            });
            cx.run_until_parked();
            let area = cx.debug_bounds("sidebar-scroll").unwrap();
            let whole = cx.debug_bounds("sidebar-panel").unwrap();
            assert!(whole.bottom() > area.bottom(), "{panel:?}: {whole:?}");
            cx.simulate_event(gpui::ScrollEvent {
                position: area.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-1000.0))),
                ..Default::default()
            });
            cx.run_until_parked();
            let whole = cx.debug_bounds("sidebar-panel").unwrap();
            assert!(
                whole.bottom() <= area.bottom() + px(1.0),
                "{panel:?} must scroll to its end: {whole:?} in {area:?}"
            );
        }
        let footer = cx.debug_bounds("sidebar-number-pages").unwrap();
        let area = cx.debug_bounds("sidebar-scroll").unwrap();
        assert!(footer.bottom() <= area.bottom() + px(1.0), "{footer:?}");

        // The open Number Pages form is whole, and scrolls with the panel.
        view.update(cx, |viewer, cx| {
            let labels = crate::history::metadata::normalize(&[], viewer.pages().len() as u32);
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits.import_metadata(crate::history::metadata::Metadata {
                labels: Some(labels),
                ..Default::default()
            });
            viewer.commit_edits(edits, cx);
            viewer.toggle_sidebar_numbering(cx);
        });
        cx.run_until_parked();
        let fields = cx.debug_bounds("sidebar-number-pages-body").unwrap();
        let form = cx.debug_bounds("sidebar-number-pages-form").unwrap();
        assert!(
            form.size.height > px(200.0) && form.bottom() <= fields.bottom() + px(1.0),
            "{form:?} in {fields:?}"
        );

        // A short pane counts, not the height of the window around it.
        cx.simulate_resize(size(px(455.0), px(480.0)));
        cx.update(|window, cx| {
            let viewer = view.clone();
            window.replace_root(cx, |_, _| ShortPane(viewer));
        });
        cx.run_until_parked();
        let fields = cx.debug_bounds("sidebar-number-pages-body").unwrap();
        let form = cx.debug_bounds("sidebar-number-pages-form").unwrap();
        assert!(
            form.bottom() <= fields.bottom() + px(1.0),
            "{form:?} in {fields:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn tool_defaults_keeps_its_height_and_divider_when_switching_tools(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-defaults-layout", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        let idle = cx.debug_bounds("annotation-inspector").unwrap();
        assert_eq!(idle.size.height, px(super::INSPECTOR_HEIGHT));
        for tool in [Tool::Draw, Tool::Note] {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.arm(tool, cx)));
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("annotation-inspector"), Some(idle));
            if tool == Tool::Draw {
                let body = cx.debug_bounds("annotation-inspector-body").unwrap();
                for (id, _, _, _) in super::DRAW_PRESETS {
                    let bounds = cx.read(|cx| {
                        view.read(cx)
                            .style_buttons
                            .iter()
                            .find(|(name, _)| *name == id)
                            .map(|(_, rect)| *rect)
                            .unwrap_or_else(|| panic!("missing {id}"))
                    });
                    assert!(
                        bounds.bottom() <= body.bottom() + px(1.0),
                        "{id} clipped below annotation-inspector-body: {bounds:?} vs {body:?}"
                    );
                }
            }
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotations_panel_keeps_page_and_sidebar_still_while_editing_text_and_images(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-panel-no-shift", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        let page_before = cx.read(|cx| view.read(cx).viewport);
        let sidebar_before = cx
            .debug_bounds("annotations-tools")
            .expect("panel rendered");

        // Arming Draw, Rectangle, Text, Highlight, Note must not shift the page or sidebar.
        for tool in [
            Tool::Draw,
            Tool::Shape(Figure::Rectangle),
            Tool::Text,
            Tool::Highlight,
            Tool::Note,
        ] {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| viewer.arm(tool, cx));
            });
            cx.run_until_parked();
            let page_after = cx.read(|cx| view.read(cx).viewport);
            let sidebar_after = cx
                .debug_bounds("annotations-tools")
                .expect("panel rendered");
            assert_eq!(
                page_after, page_before,
                "arming {tool:?} from Annotations tab must not move the page"
            );
            assert_eq!(
                sidebar_after.origin, sidebar_before.origin,
                "arming {tool:?} from Annotations tab must not move the sidebar"
            );
        }

        // The image actions and text field remain on the page with the panel open.
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            4,
            4,
            image::Rgba([255, 0, 0, 255]),
        ))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.place_image(png, cx));
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            for id in ["image-apply", "image-cancel", "image-rotate"] {
                assert!(
                    viewer.edit_buttons.iter().any(|(key, _)| *key == id),
                    "{id}"
                );
            }
            viewer.finish_image(false, cx);
        });

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.document.as_ref().unwrap().pages[0];
                let draft =
                    crate::pilot_edit::NoteDraft::new(0, page, [100., 620., 260., 665.], 14.)
                        .unwrap();
                viewer.edit_draft(draft, window, cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("label-editor").is_some());
        assert_eq!(cx.read(|cx| view.read(cx).viewport), page_before);
        assert_eq!(
            cx.debug_bounds("annotations-tools").unwrap(),
            sidebar_before
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).viewport), page_before);

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotations_panel_labels_localize_in_german_and_russian(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("annotations-panel-i18n", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Draw, cx);
            });
        });
        cx.run_until_parked();

        for code in ["de", "ru"] {
            let lang_idx = LANGUAGES
                .iter()
                .position(|(c, _)| *c == code)
                .expect("locale exists");
            cx.update(|_, cx| {
                Settings::set_preference(PreferenceEdit::Locale(lang_idx), cx);
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let strings = &cx.global::<Settings>().active.strings;
                assert_ne!(
                    strings.text("annotations.keepActive"),
                    "Keep active",
                    "{code} keepActive must be localized"
                );
                assert_ne!(
                    strings.text("annotations.toolDefaults"),
                    "Tool defaults",
                    "{code} toolDefaults must be localized"
                );
            });
            assert!(
                cx.debug_bounds("annotation-inspector").is_some(),
                "inspector renders cleanly in {code}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn colour_buttons_are_called_by_name_and_only_a_custom_colour_by_code(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-colour-names", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Draw, cx);
                viewer.pick_color("#ef4444", cx);
            });
        });
        cx.run_until_parked();
        let labels = |cx: &mut gpui::VisualTestContext| -> Vec<String> {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                crate::ui::a11y_nodes(window)
                    .values()
                    .filter_map(|node| node["aria"]["label"].as_str().map(str::to_owned))
                    .collect()
            })
        };
        let shown = labels(cx);
        for name in [
            "Black",
            "Red",
            "Orange",
            "Yellow",
            "Green",
            "Cyan",
            "Blue",
            "Purple",
            "Pink",
            "Custom color…",
        ] {
            assert!(shown.iter().any(|label| label == name), "{name}: {shown:?}");
        }
        assert!(!shown.iter().any(|label| label.contains('#')), "{shown:?}");

        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.pick_color("#09a570", cx)));
        cx.run_until_parked();
        let shown = labels(cx);
        assert!(
            shown.iter().any(|label| label == "Custom color #09a570"),
            "{shown:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn keep_active_persists_and_controls_tool_auto_reset(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("annotations-keep-active", cx);
        cx.update(|_, cx| {
            cx.set_global(Settings::load(Some(&dir)));
            let viewer = view.read(cx);
            assert!(!viewer.keep_tool_active(Tool::Draw, cx));
            assert!(!viewer.keep_tool_active(Tool::Shape(Figure::Rectangle), cx));
            assert!(!viewer.keep_tool_active(Tool::Text, cx));
            assert!(!viewer.keep_tool_active(Tool::Note, cx));

            Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
            let viewer = view.read(cx);
            assert!(viewer.keep_tool_active(Tool::Draw, cx));
            assert!(viewer.keep_tool_active(Tool::Shape(Figure::Rectangle), cx));
            assert!(viewer.keep_tool_active(Tool::Highlight, cx));
            assert!(viewer.keep_tool_active(Tool::Text, cx));
            // Stable: Keep active does not keep Note armed unless whiteboard or pen tablet mode.
            assert!(!viewer.keep_tool_active(Tool::Note, cx));

            Settings::set_preference(PreferenceEdit::PenTabletMode(true), cx);
            assert!(view.read(cx).keep_tool_active(Tool::Note, cx));
        });
        cx.run_until_parked();

        let reloaded = Settings::load(Some(&dir));
        assert!(reloaded.active.annotation_keep_active);
        let _ = fs::remove_dir_all(dir);
    }

    fn focus_style_number_input(selector: &'static str, cx: &mut gpui::VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let pt = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} must be visible in the inspector"))
            .center();
        cx.simulate_mouse_down(pt, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(pt, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn inspector_covers_selection_kinds_single_undo_and_escape_restore(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-inspector-kinds", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();

        // Tool::Note has color controls in the inspector.
        view.update(cx, |viewer, cx| {
            viewer.arm(Tool::Note, cx);
            let controls = viewer.style_controls(cx).expect("Note has tool defaults");
            assert_eq!(controls.target, Target::Tool);
            assert!(controls.has_color);
            assert!(controls.steppers.is_empty());
            viewer.editor.disarm();
        });

        // Create a rectangle, a text box, and a read-only annotation to test per-kind inspector controls.
        let (rect_id, text_id, ro_id) = view.update(cx, |viewer, cx| {
            let mut edits = viewer.edit_snapshot().unwrap().1;
            let rect_id = edits
                .create(
                    Kind::Shape,
                    0,
                    json!({
                        "tool": "rectangle",
                        "rect": { "left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2 },
                        "strokeColor": "#ef4444",
                        "strokeWidth": 2.0,
                        "opacity": 1.0,
                        "fill": null,
                    }),
                )
                .unwrap();
            let text_id = edits
                .create(
                    Kind::TextBox,
                    0,
                    json!({
                        "rect": { "left": 0.4, "top": 0.1, "width": 0.25, "height": 0.1 },
                        "text": "hello",
                        "color": "#111827",
                        "fontSize": 14.0,
                        "rotation": 0.0,
                    }),
                )
                .unwrap();
            let ro_id = edits
                .create(
                    Kind::TextBox,
                    0,
                    json!({
                        "rect": { "left": 0.4, "top": 0.3, "width": 0.25, "height": 0.1 },
                        "text": "locked",
                        "color": "#111827",
                        "fontSize": 14.0,
                        "readOnly": true,
                    }),
                )
                .unwrap();
            viewer.commit_edits(edits, cx);
            (rect_id, text_id, ro_id)
        });

        // Selected rectangle: color, stroke, opacity, fill.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(rect_id.clone()));
            let controls = viewer.style_controls(cx).expect("rectangle controls");
            assert_eq!(controls.target, Target::Selected);
            assert!(controls.read_only.is_none());
            assert!(controls.has_color);
            assert_eq!(controls.steppers.len(), 2);
            assert!(controls.fill.is_some());
        });

        // Custom color picker Escape restores old color; committing creates one undo step.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_style_color(Property::Color, "#ef4444", window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input("#123456");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view.read(cx).edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get(&rect_id).unwrap().fields["strokeColor"],
                "#ef4444",
                "Escape on ColorPicker must restore original colour"
            );
        });

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_style_color(Property::Color, "#ef4444", window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_input("#123456");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get(&rect_id).unwrap().fields["strokeColor"],
                "#123456"
            );
            // One undo step restores #ef4444 immediately.
            viewer.history(false, cx);
            let after_undo = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                after_undo.get(&rect_id).unwrap().fields["strokeColor"],
                "#ef4444",
                "committed colour edit must be exactly one undo step"
            );
        });

        // Selected TextBox shows text size + resize hint + rotation.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(text_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("annotation-text-resize-hint").is_some(),
            "selected TextBox must display annotations.textResizeHint"
        );

        // Selected readOnly entity shows readOnlyBorderStyle notice and no edit controls.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(ro_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("annotation-read-only-notice").is_some(),
            "read-only selection must show annotations.readOnlyBorderStyle notice"
        );

        // Numeric StyleEntry Escape restores original width; Enter commits as one undo step.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(rect_id.clone()));
            cx.notify();
        });
        focus_style_number_input("panel-selected-width-input", cx);
        cx.simulate_input("9");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view.read(cx).edit_snapshot().unwrap().1;
            assert_eq!(
                edits.get(&rect_id).unwrap().fields["strokeWidth"],
                2.0,
                "Escape on numeric style input must keep original strokeWidth"
            );
        });
        focus_style_number_input("panel-selected-width-input", cx);
        cx.simulate_input("7.5");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            let edits = viewer.edit_snapshot().unwrap().1;
            assert_eq!(edits.get(&rect_id).unwrap().fields["strokeWidth"], 7.5);
            viewer.history(false, cx);
            let after_undo = viewer.edit_snapshot().unwrap().1;
            assert_eq!(
                after_undo.get(&rect_id).unwrap().fields["strokeWidth"],
                2.0,
                "committed numeric style edit must be one undo step"
            );
        });

        // Tool slider Escape during live preview restores persisted Settings value.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.arm(Tool::Draw, cx);
                let controls = viewer.style_controls(cx).expect("draw controls");
                let (stepper, current, setting) = controls.steppers[0];
                let slider =
                    viewer.tool_slider(stepper, current.value, setting.unwrap(), window, cx);
                let saved = current.value as f32;
                // Simulate uncommitted drag preview: mark changing and move slider without releasing.
                slider.update(cx, |s, cx| s.set_value(12.0, window, cx));
                if let Some(entry) = viewer.editor.sliders.first_mut() {
                    entry.mark_changing_for_test();
                }
                assert!(viewer.cancel_tool_sliders(window, cx));
                assert_eq!(
                    slider.read(cx).value(cx),
                    saved,
                    "Escape during slider preview must restore saved default value"
                );
            });
        });

        // Editing width in place keeps swatches, opacity, and fill visible without replacing the inspector.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.editor.disarm();
                viewer.editor.select(Some(rect_id.clone()));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let swatches_before = cx
            .debug_bounds("panel-swatch-first")
            .expect("swatches visible");
        let opacity_before = cx
            .debug_bounds("panel-selected-opacity-input")
            .expect("opacity input visible");
        let fill_before = cx
            .debug_bounds("annotation-fill-well")
            .expect("fill well visible");

        focus_style_number_input("panel-selected-width-input", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.debug_bounds("panel-swatch-first"),
            Some(swatches_before),
            "inline numeric editing must not hide or shift swatches"
        );
        assert_eq!(
            cx.debug_bounds("panel-selected-opacity-input"),
            Some(opacity_before),
            "inline numeric editing must not hide or shift opacity row"
        );
        assert_eq!(
            cx.debug_bounds("annotation-fill-well"),
            Some(fill_before),
            "inline numeric editing must not hide or shift fill well"
        );

        // Opening custom color picker uses floating Popover and leaves the inspector visible.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_style_color(Property::Color, "#ef4444", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            cx.debug_bounds("style-color-popover-content").is_some(),
            "custom color picker must open inside ui::Popover"
        );
        assert_eq!(
            cx.debug_bounds("panel-swatch-first"),
            Some(swatches_before),
            "opening color popover must keep the inspector visible in place"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("style-color-popover-content").is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn whiteboard_flow_strip_is_in_both_panes_only_for_whiteboards(cx: &mut gpui::TestAppContext) {
        use crate::{pilot_edit::PilotEdit, viewport::tab::tests::linked};
        let (linked, cx) = linked(cx, "whiteboard-flow");
        let (a, b, ordinary, dir) = cx.read(|cx| {
            let linked = linked.read(cx);
            (
                linked.a.clone(),
                linked.b.clone(),
                linked.shared.clone(),
                linked.dir.clone(),
            )
        });
        let board = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
        cx.update(|_, cx| {
            let mut edits = PilotEdit::new(board.clone(), None);
            edits.import(Vec::new(), "rev-1").unwrap();
            let shared = crate::workspace::document::prepared(board, None, edits, cx);
            for (view, width) in [(a, 350.), (b, 800.)] {
                view.update(cx, |viewer, cx| {
                    viewer.continuous = true;
                    let area = gpui::Bounds::new(
                        gpui::point(px(0.), px(0.)),
                        gpui::size(px(width), px(500.)),
                    );
                    for scale in [0.3, 1.0, 4.0] {
                        viewer.zoom = super::super::Zoom::Manual(scale);
                        viewer.set_owner(ordinary.clone());
                        viewer.prepare(area, 1., false, cx);
                        let before = viewer.geometry.as_ref().unwrap().clone();
                        assert!(viewer.whiteboard_strip_bounds(area, cx).is_none());
                        viewer.set_owner(shared.clone());
                        viewer.prepare(area, 1., false, cx);
                        let geometry = viewer.geometry.as_ref().unwrap().clone();
                        assert_eq!(before.page_rects, geometry.page_rects);
                        assert!(geometry.physical_scroll_height > before.physical_scroll_height);
                        viewer.scroll.top =
                            (geometry.content_height - geometry.viewport_height).max(0.);
                        assert!(viewer.whiteboard_strip_bounds(area, cx).is_some());
                    }
                });
            }
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn add_whiteboard_page_routes_through_page_op_insert(cx: &mut gpui::TestAppContext) {
        use crate::{
            pilot_edit::PilotEdit,
            viewport::tab::tests::{linked, logged},
        };
        let (linked, cx) = linked(cx, "whiteboard-add-page");
        let (a, ordinary, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (
                linked.a.clone(),
                linked.shared.clone(),
                linked.log.clone(),
                linked.dir.clone(),
            )
        });
        let board = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
        a.update(cx, |viewer, cx| {
            let mut edits = PilotEdit::new(board.clone(), None);
            edits.import(Vec::new(), "rev-1").unwrap();
            let shared = crate::workspace::document::prepared(board.clone(), None, edits, cx);
            viewer.set_owner(shared);
            viewer.add_whiteboard_page(cx);
            viewer.add_whiteboard_page(cx); // immediate second press is a no-op
        });
        cx.run_until_parked();
        let ops = logged(&log, "tab-a", "page-operation");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["operation"], "insert");
        assert_eq!(ops[0]["after"], 4);
        assert_eq!(ops[0]["whiteboard"], true);
        a.update(cx, |viewer, cx| {
            viewer.document.as_mut().unwrap().grant =
                crate::application::grant::Grant::acquire(board).unwrap();
            viewer.set_owner(ordinary);
            assert!(!viewer.is_whiteboard(cx));
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotations_panel_visual_metrics_match_stable_css(cx: &mut gpui::TestAppContext) {
        use crate::ui::tokens;
        let (dir, view, cx) = editable_tab("annotations-panel-metrics", cx);
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Draw, cx);
            });
        });
        cx.run_until_parked();

        // Only one count: sidebar header must not render a duplicate count on Annotations tab.
        assert!(
            cx.debug_bounds("sidebar-header-summary").is_none(),
            "Annotations tab header must not render a second count summary"
        );

        // Tool button height matches Stable --app-control-height-md (36 px).
        let tool_slot = cx
            .debug_bounds("annotation-tool-select-slot")
            .expect("tool button slot bounds");
        assert!(
            (f32::from(tool_slot.size.height) - tokens::CONTROL_HEIGHT_MD).abs() <= 1.0,
            "tool button height must match Stable 36 px, got {:?}",
            tool_slot.size.height
        );

        // Colour swatches stay at least 24×24.
        let swatch = cx
            .debug_bounds("panel-swatch-first")
            .expect("first swatch bounds");
        assert!(
            f32::from(swatch.size.width) >= 24.0 && f32::from(swatch.size.height) >= 24.0,
            "colour swatch must be at least 24×24, got {:?}",
            swatch.size
        );

        // Slider +/- step buttons match Stable --app-annotation-action-size (28 px).
        let step = cx
            .debug_bounds("panel-style-step-btn")
            .expect("slider step button bounds");
        assert!(
            (f32::from(step.size.width) - tokens::ANNOTATION_ACTION_SIZE).abs() <= 1.0
                && (f32::from(step.size.height) - tokens::ANNOTATION_ACTION_SIZE).abs() <= 1.0,
            "slider step button must match Stable 28 px square, got {:?}",
            step.size
        );

        // Custom colour outside the 9 presets shows as a selected swatch at the end.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.pick_color("#09a570", cx));
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("panel-swatch-custom-active").is_some(),
            "active custom colour outside the presets must render as a selected end swatch"
        );

        // Opening Annotations tab must not steal keyboard focus into "Search annotations...",
        // so single-key shortcuts and Escape continue to work immediately.
        let search_focused = cx.update(|window, cx| {
            view.read(cx)
                .tab
                .sidebar
                .as_ref()
                .and_then(|s| s.notes_query.as_ref())
                .is_some_and(|q| q.read(cx).field().focus_handle(cx).is_focused(window))
        });
        assert!(
            !search_focused,
            "opening Annotations panel must not autofocus Search annotations field"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).editor.tool),
            None,
            "Escape after opening Annotations panel must disarm the active tool"
        );

        // Shared sidebar panel heading matches Stable --app-text-size-title-lg (21.6 px, line-height 1.25).
        let title_bounds = cx
            .debug_bounds("sidebar-header-title")
            .expect("sidebar header title bounds");
        assert!(
            f32::from(title_bounds.size.height) >= 24.0,
            "sidebar heading must use Stable title-lg (21.6 px), got height {:?}",
            title_bounds.size.height
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn selected_annotation_uses_plain_number_inputs_without_step_buttons(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("panel-plain-numbers", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let rect = crate::history::annotations::Entity {
                    identity: crate::history::annotations::Identity {
                        id: "rect-1".into(),
                        pdf_ref: None,
                    },
                    kind: crate::history::annotations::Kind::Shape,
                    page_index: 0,
                    revision: 0,
                    persisted_revision: -1,
                    deleted: false,
                    author: None,
                    materialized: false,
                    image_data: None,
                    fields: json!({
                        "tool": "rectangle",
                        "strokeColor": "#ef4444",
                        "fill": "#ef4444",
                        "strokeWidth": 0.0,
                        "opacity": 1.0,
                        "bounds": {"left": 0.2, "top": 0.2, "width": 0.2, "height": 0.1},
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                };
                edits.import(vec![rect], "rev-1").unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.editor.select(Some("rect-1".into()));
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let width_input = cx
            .debug_bounds("panel-selected-width-input")
            .expect("selected Stroke plain number input");
        let opacity_input = cx
            .debug_bounds("panel-selected-opacity-input")
            .expect("selected Opacity plain number input");
        assert!(
            (f32::from(width_input.size.width) - super::tokens::ANNOTATION_PROPERTY_INPUT_WIDTH)
                .abs()
                <= 1.5,
            "Stroke input width should match Stable 80 px, got {:?}",
            width_input.size.width
        );
        assert!(
            (f32::from(opacity_input.size.width) - super::tokens::ANNOTATION_PROPERTY_INPUT_WIDTH)
                .abs()
                <= 1.5,
            "Opacity input width should match Stable 80 px, got {:?}",
            opacity_input.size.width
        );
        let style_ids: Vec<&'static str> = cx.read(|cx| {
            view.read(cx)
                .style_buttons
                .iter()
                .map(|(id, _)| *id)
                .collect()
        });
        assert!(style_ids.contains(&"style-width-input"));
        assert!(style_ids.contains(&"style-opacity-input"));
        for removed in [
            "style-width-less",
            "style-width-more",
            "style-opacity-less",
            "style-opacity-more",
        ] {
            assert!(
                !style_ids.contains(&removed),
                "selected annotation must not render stepper button {removed}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn numeric_style_entry_commits_on_blur_to_pinned_targets_and_keeps_escape_cancelling(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, MouseButton};

        let (dir, view, cx) = editable_tab("style-entry-blur", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(760.)));
        let (rect_a, rect_b, label_id) = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let rect_a = edits
                    .create(
                        Kind::Shape,
                        0,
                        serde_json::json!({
                            "tool": "rectangle",
                            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.12},
                            "strokeColor": "#ef4444",
                            "strokeWidth": 2.0,
                            "fill": "#fde047",
                            "opacity": 1.0,
                        }),
                    )
                    .unwrap();
                let rect_b = edits
                    .create(
                        Kind::Shape,
                        0,
                        serde_json::json!({
                            "tool": "rectangle",
                            "rect": {"left": 0.45, "top": 0.1, "width": 0.2, "height": 0.12},
                            "strokeColor": "#2563eb",
                            "strokeWidth": 3.0,
                            "fill": "#93c5fd",
                            "opacity": 0.9,
                        }),
                    )
                    .unwrap();
                let label_id = edits
                    .create(
                        Kind::TextBox,
                        0,
                        serde_json::json!({
                            "text": "Heading",
                            "rect": {"left": 0.1, "top": 0.3, "width": 0.25, "height": 0.08},
                            "fontSize": 14.0,
                            "color": "#111827",
                        }),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.editor.select(Some(rect_a.clone()));
                cx.notify();
                (rect_a, rect_b, label_id)
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let page_pt = |u: f32, v: f32, cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let b = view
                    .read(cx)
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds;
                b.origin + gpui::point(b.size.width * u, b.size.height * v)
            })
        };
        let empty_paper = page_pt(0.85, 0.35, cx);
        let on_rect_b = page_pt(0.55, 0.16, cx);

        // 1. Type opacity 50 on rect_a, then click empty paper -> commits 0.5 and closes entry.
        focus_style_number_input("panel-selected-opacity-input", cx);
        cx.simulate_input("50");
        cx.simulate_mouse_down(empty_paper, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(empty_paper, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            assert!(v.editor.style_entry.is_none());
            let edits = v.edit_snapshot().unwrap().1;
            assert!(
                (edits.get(&rect_a).unwrap().fields["opacity"]
                    .as_f64()
                    .unwrap()
                    - 0.5)
                    .abs()
                    < 1e-6,
                "clicking empty paper must commit typed opacity"
            );
            assert!(
                (edits.get(&rect_b).unwrap().fields["opacity"]
                    .as_f64()
                    .unwrap()
                    - 0.9)
                    .abs()
                    < 1e-6
            );
        });

        // 2. Type strokeWidth 6.5 on rect_a, then click directly on rect_b -> commits ONLY to rect_a!
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(rect_a.clone()));
            cx.notify();
        });
        focus_style_number_input("panel-selected-width-input", cx);
        cx.simulate_input("6.5");
        cx.simulate_mouse_down(on_rect_b, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(on_rect_b, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            assert!(v.editor.style_entry.is_none());
            assert_eq!(v.editor.selected, vec![rect_b.clone()]);
            let edits = v.edit_snapshot().unwrap().1;
            assert_eq!(edits.get(&rect_a).unwrap().fields["strokeWidth"], 6.5);
            assert_eq!(
                edits.get(&rect_b).unwrap().fields["strokeWidth"],
                3.0,
                "clicking rect_b must not apply rect_a's typed width to rect_b"
            );
        });

        // 3. Type fontSize 22 on selected label, then switch directly to another entry or blur -> commits 22.
        //    Escape still cancels, and invalid text on blur closes without changing the value.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(label_id.clone()));
            cx.notify();
        });
        focus_style_number_input("panel-selected-width-input", cx);
        cx.simulate_input("22");
        cx.simulate_mouse_down(empty_paper, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(empty_paper, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view.read(cx).edit_snapshot().unwrap().1;
            assert_eq!(edits.get(&label_id).unwrap().fields["fontSize"], 22.0);
        });

        // Escape still cancels.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(label_id.clone()));
            cx.notify();
        });
        focus_style_number_input("panel-selected-width-input", cx);
        cx.simulate_input("40");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.read(|cx| {
            let edits = view.read(cx).edit_snapshot().unwrap().1;
            assert_eq!(edits.get(&label_id).unwrap().fields["fontSize"], 22.0);
        });

        // Invalid text on blur closes cleanly without corrupting the value.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(label_id.clone()));
            cx.notify();
        });
        focus_style_number_input("panel-selected-width-input", cx);
        cx.simulate_input("not-a-number");
        cx.simulate_mouse_down(empty_paper, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(empty_paper, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            let v = view.read(cx);
            assert!(v.editor.style_entry.is_none());
            let edits = v.edit_snapshot().unwrap().1;
            assert_eq!(edits.get(&label_id).unwrap().fields["fontSize"], 22.0);
        });

        let _ = fs::remove_dir_all(dir);
    }
    #[gpui::test]
    fn a_typed_style_value_lands_in_the_save_and_on_a_press_anywhere_else(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, MouseButton};

        let (dir, view, cx) = editable_tab("style-entry-save", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(760.)));
        let rect = cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.set_fake_publish_for_test();
                let rect = edits
                    .create(
                        Kind::Shape,
                        0,
                        serde_json::json!({
                            "tool": "rectangle",
                            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.12},
                            "strokeColor": "#ef4444",
                            "strokeWidth": 2.0,
                            "opacity": 1.0,
                        }),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.editor.select(Some(rect.clone()));
                cx.notify();
                rect
            })
        });
        cx.run_until_parked();
        let type_width = |text: &str, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |viewer, cx| {
                viewer.editor.select(Some(rect.clone()));
                cx.notify();
            });
            focus_style_number_input("panel-selected-width-input", cx);
            cx.simulate_input(text);
        };
        let type_color = |text: &str, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.editor.select(Some(rect.clone()));
                    viewer.open_style_color(Property::Color, "#ef4444", window, cx);
                });
            });
            cx.run_until_parked();
            cx.simulate_input(text);
        };
        let save = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.run_action(
                        crate::shell::commands::Action::Reader(
                            crate::shell::catalog::Command::Save,
                        ),
                        crate::shell::commands::Origin::Keyboard,
                        window,
                        cx,
                    );
                });
            });
            // The typed value is part of the edits this Save writes, not of a later change.
            cx.read(|cx| {
                let shared = view.read(cx).shared().unwrap().read(cx);
                assert!(shared.saving || !shared.dirty());
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let shared = view.read(cx).shared().unwrap().read(cx);
                assert!(!shared.save_failed(), "a typed value must not fail Save");
                assert!(!shared.dirty(), "Save must write the typed value");
            });
        };
        let field = |name: &str, cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .edit_snapshot()
                    .unwrap()
                    .1
                    .get(&rect)
                    .unwrap()
                    .fields[name]
                    .clone()
            })
        };
        let press = |at: gpui::Point<gpui::Pixels>, cx: &mut gpui::VisualTestContext| {
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };

        // Nothing at the end of the panel takes the focus.
        type_width("6.5", cx);
        press(gpui::point(px(40.), px(700.)), cx);
        assert_eq!(field("strokeWidth", cx), 6.5);
        type_color("#22c55e", cx);
        // Beside the open picker: a press on the picker itself chooses nothing yet.
        let picker = cx.debug_bounds("style-color-popover-content").unwrap();
        let beside = cx.debug_bounds("sidebar-header-title").unwrap().center();
        assert!(!picker.contains(&beside));
        press(beside, cx);
        assert_eq!(field("strokeColor", cx), "#22c55e");
        cx.read(|cx| assert!(view.read(cx).editor.style_entry.is_none()));

        // A press on the page also ends the selection the value belongs to.
        let page =
            cx.read(|cx| view.read(cx).page_area().bottom_right() - gpui::point(px(60.), px(60.)));
        for (text, name, value) in [
            ("7", "strokeWidth", serde_json::json!(7.0)),
            ("#ff3366", "strokeColor", serde_json::json!("#ff3366")),
        ] {
            if name == "strokeWidth" {
                type_width(text, cx);
            } else {
                type_color(text, cx);
            }
            press(page, cx);
            assert_eq!(field(name, cx), value);
            cx.read(|cx| {
                let editor = &view.read(cx).editor;
                assert!(editor.style_entry.is_none() && editor.selected.is_empty());
            });
        }

        type_width("7.5", cx);
        save(cx);
        assert_eq!(field("strokeWidth", cx), 7.5);
        type_color("#2563eb", cx);
        save(cx);
        assert_eq!(field("strokeColor", cx), "#2563eb");
        cx.read(|cx| assert!(view.read(cx).editor.style_entry.is_none()));

        // One click on Save is enough, though nothing but the typed value is unsaved.
        let click_save = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            press(cx.debug_bounds("save").unwrap().center(), cx);
            cx.read(|cx| {
                let shared = view.read(cx).shared().unwrap().read(cx);
                assert!(!shared.save_failed() && !shared.dirty(), "one click saves");
            });
        };
        type_width("8.5", cx);
        click_save(cx);
        assert_eq!(field("strokeWidth", cx), 8.5);
        type_color("#0f766e", cx);
        click_save(cx);
        assert_eq!(field("strokeColor", cx), "#0f766e");
        cx.read(|cx| assert!(!view.read(cx).unsaved(cx)));

        // The assistant's Save writes what the toolbar's would.
        type_width("9.5", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.agent_save(&Default::default(), window, cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(field("strokeWidth", cx), 9.5);
        cx.read(|cx| assert!(!view.read(cx).unsaved(cx)));

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotations_panel_hides_modes_when_off_shows_removable_chips_and_one_more_menu(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-three-parts", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1024.0), px(700.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // When both modes are off, neither checkboxes nor active-mode chips nor New Whiteboard
        // nor a separate export button appear in the panel.
        assert!(cx.debug_bounds("annotations-active-modes").is_none());
        assert!(cx.debug_bounds("annotation-active-keep-tool").is_none());
        assert!(cx.debug_bounds("annotation-active-pen-tablet").is_none());
        assert!(cx.debug_bounds("icon-button:notes-take-out").is_none());
        assert!(cx.debug_bounds("icon-button:annotations-more").is_some());
        cx.update(|window, _| {
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(!tree.contains("New Whiteboard"));
            assert!(!tree.contains("\"CheckBox\""));
        });

        // The single "…" menu validates cleanly, lists modes + copy/save annotations,
        // omits Add page on a regular PDF, holds open state, and toggles closed on second click.
        view.update(cx, |viewer, cx| {
            let entries = viewer.annotations_more_entries(cx);
            assert_eq!(crate::ui::menu::validate_section_icons(&entries), Ok(()));
            let labels: Vec<String> = entries
                .iter()
                .filter_map(|e| match e {
                    crate::ui::MenuEntry::Item(item) => Some(item.label.to_string()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                labels,
                vec![
                    "Keep tool on",
                    "Pen tablet mode",
                    "Copy all annotations",
                    "Save annotations as Text…",
                    "Save annotations as Word…",
                ]
            );
        });

        let click = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.refresh().unwrap();
            cx.run_until_parked();
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        };

        click("icon-button:annotations-more", cx);
        cx.read(|cx| assert!(view.read(cx).menu_opened_by("annotations-more", cx)));
        click("icon-button:annotations-more", cx);
        cx.read(|cx| assert!(!view.read(cx).menu_open(cx)));

        // Turning on Keep tool on from "…" shows the active-mode chip with "on" state fill;
        // clicking it once turns the mode off and hides the chip strip completely.
        click("icon-button:annotations-more", cx);
        click("menu-row-Keep tool on", cx);
        cx.read(|cx| assert!(cx.global::<Settings>().active.annotation_keep_active));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let chip = cx
            .debug_bounds("annotation-active-keep-tool")
            .expect("Keep tool on chip visible");
        let tools = cx
            .debug_bounds("annotations-tools")
            .expect("tools section visible");
        assert!(chip.bottom() <= tools.bottom() + px(1.0));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let center = chip.scale(window.scale_factor()).center();
            let theme = crate::shell::theme::Theme::new(cx.global::<Settings>().active.dark);
            let on_fill = window.painted_quads().iter().any(|quad| {
                quad.background == gpui::solid_background(theme.bar.on)
                    && quad.bounds.contains(&center)
            });
            assert!(on_fill, "active mode chip must paint with theme.bar.on");
        });
        click("annotation-active-keep-tool", cx);
        cx.read(|cx| assert!(!cx.global::<Settings>().active.annotation_keep_active));
        assert!(cx.debug_bounds("annotations-active-modes").is_none());

        // Turning on Pen tablet mode from "…" shows its chip; one click turns it off.
        click("icon-button:annotations-more", cx);
        click("menu-row-Pen tablet mode", cx);
        cx.read(|cx| assert!(cx.global::<Settings>().active.pen_tablet_mode));
        assert!(cx.debug_bounds("annotation-active-pen-tablet").is_some());
        click("annotation-active-pen-tablet", cx);
        cx.read(|cx| assert!(!cx.global::<Settings>().active.pen_tablet_mode));
        assert!(cx.debug_bounds("annotations-active-modes").is_none());

        // On a whiteboard, "…" adds "Add page" (still icon-uniform) and does not show a
        // non-removable Keep tool on chip.
        let board = crate::whiteboard::create_whiteboard_file(&dir).unwrap();
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
            let mut edits = crate::pilot_edit::PilotEdit::new(board.clone(), None);
            edits.import(Vec::new(), "rev-1").unwrap();
            let shared = crate::workspace::document::prepared(board, None, edits, cx);
            view.update(cx, |viewer, cx| {
                viewer.set_owner(shared);
                let entries = viewer.annotations_more_entries(cx);
                assert_eq!(crate::ui::menu::validate_section_icons(&entries), Ok(()));
                let has_add_page = entries.iter().any(|e| match e {
                    crate::ui::MenuEntry::Item(item) => item.label.as_ref() == "Add page",
                    _ => false,
                });
                assert!(has_add_page, "whiteboard more menu must offer Add page");
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("annotation-active-keep-tool").is_none(),
            "whiteboard must not show a non-removable Keep tool on chip"
        );
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::AnnotationKeepActive(false), cx);
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn color_swatches_stay_at_least_24px_and_wrap_into_two_rows_when_narrow(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-swatch-rows", cx);
        cx.simulate_resize(size(px(1200.0), px(760.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Highlight, cx);
            });
        });
        cx.run_until_parked();

        // Narrow and default sidebar widths keep swatches >= 24×24 in two balanced rows of 5.
        for width in [
            crate::shell::settings::SIDEBAR_WIDTH_MIN,
            crate::shell::settings::SIDEBAR_WIDTH_DEFAULT,
        ] {
            cx.update(|window, cx| {
                Settings::set_preference(PreferenceEdit::SidebarWidth(width), cx);
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));

            let first = cx.debug_bounds("panel-swatch-first").expect("first swatch");
            let sixth = cx.debug_bounds("panel-swatch-sixth").expect("sixth swatch");
            let custom = cx.read(|cx| {
                view.read(cx)
                    .style_buttons
                    .iter()
                    .find(|(id, _)| *id == "style-color-custom")
                    .map(|(_, b)| *b)
                    .expect("custom swatch bounds")
            });
            for (name, b) in [("first", first), ("sixth", sixth), ("custom", custom)] {
                assert!(
                    f32::from(b.size.width) >= 24.0 && f32::from(b.size.height) >= 24.0,
                    "{name} swatch at width {width} must be >= 24×24, got {:?}",
                    b.size
                );
            }
            assert!(
                sixth.top() >= first.bottom(),
                "width {width} must place 6th swatch on row 2: first={first:?} sixth={sixth:?}"
            );
            assert!(
                (f32::from(sixth.left()) - f32::from(first.left())).abs() <= 1.0,
                "row 2 must align with row 1: first={first:?} sixth={sixth:?}"
            );
            assert!(
                (f32::from(custom.top()) - f32::from(sixth.top())).abs() <= 1.0,
                "custom swatch must share row 2 with 6th swatch: sixth={sixth:?} custom={custom:?}"
            );
        }

        // Wide sidebar fits all 10 swatches in a single row while staying >= 24×24.
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::SidebarWidth(360.0), cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let first = cx.debug_bounds("panel-swatch-first").expect("first swatch");
        let sixth = cx.debug_bounds("panel-swatch-sixth").expect("sixth swatch");
        let custom = cx.read(|cx| {
            view.read(cx)
                .style_buttons
                .iter()
                .find(|(id, _)| *id == "style-color-custom")
                .map(|(_, b)| *b)
                .expect("custom swatch bounds")
        });
        assert!(f32::from(first.size.width) >= 24.0 && f32::from(first.size.height) >= 24.0);
        assert!(
            (f32::from(sixth.top()) - f32::from(first.top())).abs() <= 1.0
                && (f32::from(custom.top()) - f32::from(first.top())).abs() <= 1.0,
            "wide sidebar must keep all 10 swatches on one row"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn annotations_panel_new_strings_are_localized_across_all_nine_locales() {
        let english = crate::shell::catalog::Strings::default();
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = crate::shell::catalog::Strings::new(index);
            for key in [
                "annotations.keepActive",
                "annotations.moreOptions",
                "annotations.turnOffMode",
                "annotations.filteredCount",
                "annotations.copyAll",
                "annotations.saveAsText",
                "annotations.saveAsWord",
            ] {
                let value = strings.text(key);
                assert_ne!(value, key, "{code} missing {key}");
                if *code != "en" {
                    assert_ne!(value, english.text(key), "{code} {key} stayed English");
                }
            }
            let one = strings.count("annotations.copyShown", 1);
            let many = strings.count("annotations.copyShown", 3);
            assert!(one.contains('1'), "{code} copyShown(1): {one}");
            assert!(many.contains('3'), "{code} copyShown(3): {many}");
            if *code != "en" {
                assert_ne!(one, english.count("annotations.copyShown", 1), "{code}");
            }
            assert!(
                strings
                    .text("annotations.filteredCount")
                    .contains("{shown}")
                    && strings
                        .text("annotations.filteredCount")
                        .contains("{total}"),
                "{code} filteredCount must contain {{shown}} and {{total}}"
            );
            assert!(
                strings.text("annotations.turnOffMode").contains("{mode}"),
                "{code} turnOffMode must contain {{mode}}"
            );
        }
    }

    #[gpui::test]
    fn keep_tool_on_follows_one_rule_when_note_tool_is_selected(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("keep-tool-note-rule", cx);
        cx.simulate_resize(size(px(1200.0), px(760.0)));
        cx.update(|window, cx| {
            window.activate_window();
            Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Highlight, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let keep_menu_disabled = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer
                        .annotations_more_entries(cx)
                        .into_iter()
                        .find_map(|entry| match entry {
                            crate::ui::MenuEntry::Item(item)
                                if item.label.as_ref() == "Keep tool on" =>
                            {
                                Some(item.disabled)
                            }
                            _ => None,
                        })
                        .expect("Keep tool on menu item")
                })
            })
        };

        assert!(!keep_menu_disabled(cx), "Highlight allows Keep tool on");
        assert!(
            cx.debug_bounds("annotation-active-keep-tool").is_some(),
            "Keep tool on chip must appear for Highlight"
        );

        // Switching to Sticky Note disables Keep tool on in "…" and hides the chip too:
        // one rule everywhere instead of letting the chip bypass the Note guard.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.arm(Tool::Note, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(keep_menu_disabled(cx), "Note disables Keep tool on in menu");
        assert!(
            cx.debug_bounds("annotation-active-keep-tool").is_none(),
            "Keep tool on chip must not appear while Note tool is active"
        );
        cx.read(|cx| {
            assert!(
                cx.global::<Settings>().active.annotation_keep_active,
                "switching to Note must preserve the stored Keep tool on preference"
            );
        });

        // Switching back to Highlight brings the chip back; clicking it turns the mode off.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.arm(Tool::Highlight, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let chip = cx
            .debug_bounds("annotation-active-keep-tool")
            .expect("Keep tool on chip returns on Highlight");
        cx.simulate_click(chip.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.read(|cx| assert!(!cx.global::<Settings>().active.annotation_keep_active));
        assert!(cx.debug_bounds("annotation-active-keep-tool").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn keyboard_focus_is_kept_when_dismissing_mode_chips_and_using_more_menu(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-chip-focus", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1200.0), px(760.0)));
        cx.update(|window, cx| {
            window.activate_window();
            Settings::set_preference(PreferenceEdit::AnnotationKeepActive(true), cx);
            Settings::set_preference(PreferenceEdit::PenTabletMode(true), cx);
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Highlight, cx);
            });
        });
        cx.run_until_parked();

        let focused_label = |cx: &mut gpui::VisualTestContext| -> Option<String> {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let tree = window.debug_a11y_tree_json()?;
                let tree: serde_json::Value = serde_json::from_str(&tree).ok()?;
                let focus = tree["gpui_focus"].as_str()?;
                Some(tree["nodes"][focus]["aria"]["label"].as_str()?.to_owned())
            })
        };
        let tab_to = |label: &str, cx: &mut gpui::VisualTestContext| {
            let mut reached = std::collections::BTreeSet::new();
            for _ in 0..200 {
                cx.update(|window, cx| window.focus_next(cx));
                cx.run_until_parked();
                let current = focused_label(cx);
                if current.as_deref() == Some(label) {
                    return;
                }
                reached.extend(current);
            }
            panic!("Tab did not reach {label:?}; saw {reached:?}");
        };

        let press_enter = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            cx.run_until_parked();
        };

        // Dismiss Pen tablet mode via keyboard: Keep tool on chip appears and receives focus.
        tab_to("Turn off Pen tablet mode", cx);
        press_enter(cx);
        cx.read(|cx| assert!(!cx.global::<Settings>().active.pen_tablet_mode));
        assert_eq!(
            focused_label(cx).as_deref(),
            Some("Turn off Keep tool on"),
            "dismissing Pen tablet mode chip must move focus to the revealed Keep tool on chip"
        );

        // Dismiss Keep tool on via keyboard: no chip remains, so focus moves to "More options".
        press_enter(cx);
        cx.read(|cx| assert!(!cx.global::<Settings>().active.annotation_keep_active));
        assert_eq!(
            focused_label(cx).as_deref(),
            Some("More options"),
            "dismissing the last active-mode chip must move focus to More options"
        );

        // Open "…" from keyboard and close with Escape: focus returns to "More options".
        press_enter(cx);
        cx.read(|cx| assert!(view.read(cx).menu_opened_by("annotations-more", cx)));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.read(|cx| assert!(!view.read(cx).menu_open(cx)));
        assert_eq!(
            focused_label(cx).as_deref(),
            Some("More options"),
            "closing the More options menu with Escape must return focus to More options"
        );
        cx.update(|window, cx| {
            let more = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .annotations_more
                .clone();
            assert!(
                more.is_focused(window),
                "annotations-more must use its persisted FocusHandle"
            );
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn color_swatches_do_not_clip_at_150_percent_scale_in_narrow_overlay(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = editable_tab("annotations-swatch-narrow-150", cx);
        cx.simulate_resize(size(px(230.0), px(760.0)));
        cx.update(|window, cx| {
            window.activate_window();
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(Some(1.5));
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
                viewer.arm(Tool::Highlight, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let inspector = cx
            .debug_bounds("annotation-inspector")
            .expect("inspector bounds");
        let custom = cx.read(|cx| {
            view.read(cx)
                .style_buttons
                .iter()
                .find(|(id, _)| *id == "style-color-custom")
                .map(|(_, b)| *b)
                .expect("custom swatch bounds")
        });
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        assert!(
            f32::from(custom.size.width) >= 24.0 && f32::from(custom.size.height) >= 24.0,
            "swatch must stay >= 24x24, got {:?}",
            custom.size
        );
        assert!(
            custom.right() <= inspector.right() + px(1.0),
            "5th/custom swatch clipped past narrow overlay inspector: custom={custom:?}, inspector={inspector:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn wide_annotations_panel_separators_span_full_list_width(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = editable_tab("annotations-wide-separators", cx);
        cx.simulate_resize(size(px(1960.0), px(900.0)));
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.sidebar_width = 1000.0;
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar(window, cx);
                viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let list = cx
            .debug_bounds("annotations-list-slot")
            .expect("annotations-list-slot");
        let above = cx.debug_bounds("notes-toolbar").expect("notes-toolbar");
        let below = cx
            .debug_bounds("annotation-inspector")
            .expect("annotation-inspector");
        let filter = cx
            .debug_bounds("notes-filter-slot")
            .expect("notes-filter-slot");
        let body = cx
            .debug_bounds("annotation-inspector-body")
            .expect("annotation-inspector-body");

        assert!(list.size.width > px(800.0), "wide sidebar list: {list:?}");
        assert_eq!((above.left(), above.right()), (list.left(), list.right()));
        assert_eq!((below.left(), below.right()), (list.left(), list.right()));
        assert!(filter.right() <= list.left() + px(400.0));
        assert!(body.right() <= list.left() + px(400.0));
        let _ = fs::remove_dir_all(dir);
    }
}

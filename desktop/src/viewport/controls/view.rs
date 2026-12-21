//! The command snapshot is shared by buttons, the compact menu and the
//! keyboard. Labels and enabled states are projected on every render.
use super::{Action, Command, Origin, Panel, Settings, Status, Viewer, application};
use crate::application::update;
use crate::shell::{
    commands::Focus,
    icons, reveal, status,
    theme::{KeyboardControl, Theme},
};
use crate::ui::{ToastAction, ToastItem, ToastLifetime, ToastTone, tokens};
use crate::workspace::{recent::Entry, session};
use gpui::{
    AnyElement, App, ClickEvent, Context, Edges, Focusable, IntoElement, MouseButton,
    MouseDownEvent, Role, SharedString, Window, anchored, deferred, div, point, prelude::*, px,
    svg,
};

fn update_message(id: &'static str, theme: Theme, cx: &App) -> Option<gpui::Stateful<gpui::Div>> {
    let status = update::panel_status(cx)?;
    let row = match status.percent {
        Some(value) => status::progress(id, status.text.clone(), Some((value.into(), 100.))),
        None => status::outcome(id, status.text.clone(), status.error),
    };
    Some(
        row.text_color(if status.error {
            theme.warning
        } else {
            theme.text
        })
        .whitespace_normal()
        .child(status.text),
    )
}

fn diagnostic_id(action: Action) -> &'static str {
    match action {
        Action::Reader(Command::Zoom) => "zoom-in",
        Action::Reader(Command::FitHeight) => "fit-page",
        Action::Reader(Command::ContinuousScroll) => "mode",
        other => other.descriptor().0,
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn recent_name(entry: &Entry, cx: &App) -> String {
    if entry.unavailable {
        format!(
            "{}  ·  {}",
            entry.file_name,
            text(cx, "emptyState.fileUnavailable")
        )
    } else {
        entry.file_name.clone()
    }
}

/// Responsive toolbar cluster visibility matching Stable's `PdfToolbar.vue`
/// (`font-size: var(--app-toolbar-control-size)` = 36 px per `em`) and
/// `PdfPageDropdown.vue` (`max-width: 520px`) breakpoints so Page, Zoom and
/// More tools stay visible at minimum width while secondary clusters collapse
/// progressively into `More tools`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToolbarLayout {
    page_edges: bool,
    edges: bool,
    zoom_steps: bool,
    file: bool,
    history: bool,
    tasks: bool,
    interaction: bool,
    fit: bool,
    nav_history: bool,
}

impl ToolbarLayout {
    fn for_width(width: f32) -> Self {
        let em = tokens::TOOLBAR_CONTROL_SIZE;
        Self {
            // `PdfPageDropdown.vue`: `@container (max-width: 520px)` hides First/Last carets.
            page_edges: width > 520.0,
            // `PdfToolbar.vue` desktop `@container` breakpoints in `em` (= 36 px at 1x scale).
            edges: width >= 15.0 * em,
            zoom_steps: width >= 17.0 * em,
            file: width >= 20.0 * em,
            history: width >= 22.0 * em,
            tasks: width >= 28.5 * em,
            interaction: width >= 31.0 * em,
            fit: width >= 34.0 * em,
            nav_history: width >= 38.0 * em,
        }
    }
}

fn toolbar_separator(theme: Theme, scale: f32) -> gpui::Div {
    div()
        .flex_none()
        .w(px(1.0))
        .h(px(20.0 * scale))
        .bg(theme.border)
}

fn toolbar_icon_color(selected: bool, theme: Theme) -> gpui::Hsla {
    if selected {
        theme.primary
    } else {
        theme.text.opacity(0.86)
    }
}

fn track_button(el: impl IntoElement, id: &'static str, cx: &Context<Viewer>) -> AnyElement {
    let entity = cx.entity();
    div()
        .flex_none()
        .on_children_prepainted(move |bounds, _, cx| {
            if let Some(&rect) = bounds.first() {
                entity.update(cx, |viewer, _| viewer.set_button_bounds(id, rect));
            }
        })
        .child(el)
        .into_any_element()
}

struct TaskTrigger {
    id: &'static str,
    label_key: &'static str,
    icon: Option<&'static str>,
    actions: &'static [Action],
}

impl Viewer {
    fn icon_control(
        &self,
        action: Action,
        icon_override: Option<&'static str>,
        segmented: bool,
        focus: Focus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = action.state(focus);
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let (id, key, default_icon) = action.descriptor();
        let icon = icon_override.unwrap_or(default_icon);
        let label = text(cx, key);
        let shortcut = action.hint();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let control_w = if segmented {
            (control_h * 0.85).round()
        } else {
            control_h
        };
        let icon_size = tokens::TOOLBAR_ICON_SIZE * scale;
        let radius = if segmented {
            tokens::TOOLBAR_SEGMENTED_INNER_RADIUS
        } else {
            tokens::TOOLBAR_BUTTON_RADIUS
        };
        let ink = toolbar_icon_color(state.selected, theme);
        let mut button = div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_keyshortcuts(shortcut.clone())
            .aria_selected(state.selected)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius))
            .min_w(px(control_w))
            .h(px(control_h))
            .px(px(if segmented {
                3.0 * scale
            } else {
                tokens::TOOLBAR_BUTTON_PADDING * scale
            }))
            .text_color(ink)
            .when(state.selected, |item| item.bg(theme.selected))
            .when(!state.enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if let Some(data) = icons::svg(icon) {
            button = button.child(svg().data(data).size(px(icon_size)).text_color(ink));
        } else {
            button = button.child(label.clone());
        }
        if state.enabled {
            button = button
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(if state.selected {
                        theme.selected
                    } else {
                        theme.hover
                    })
                    .text_color(if state.selected {
                        theme.primary
                    } else {
                        theme.text
                    })
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.dispatch(action, Origin::Toolbar, state.target, window, cx);
                }));
        }
        let button = if action == Action::Reader(Command::QuickNote) {
            let hint = |armed| {
                if armed {
                    "annotations.placeHint"
                } else {
                    "annotations.stickyDescription"
                }
            };
            // The hover delay may have started before the click changed tools.
            let owner = cx.weak_entity();
            button
                .aria_description(text(cx, hint(state.selected)))
                .tooltip(move |window, cx| {
                    let armed = owner.upgrade().is_some_and(|v| {
                        v.read(cx).editor.tool == Some(super::super::editor::Tool::Note)
                    });
                    crate::ui::tooltip(text(cx, hint(armed)), shortcut.clone())(window, cx)
                })
        } else {
            button.tooltip(crate::ui::tooltip(label, shortcut))
        };
        track_button(button, diagnostic_id(action), cx)
    }

    fn control(&self, action: Action, focus: Focus, cx: &mut Context<Self>) -> AnyElement {
        self.icon_control(action, None, false, focus, cx)
    }

    fn save_split_control(&self, focus: Focus, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let save = Action::Reader(Command::Save);
        let save_as = Action::Reader(Command::SaveAs);
        let save_state = save.state(focus);
        let save_as_state = save_as.state(focus);
        let primary_enabled = save_state.enabled && !focus.saving;
        let trigger_enabled = primary_enabled || save_as_state.enabled;

        let save_label = if focus.save_failed {
            text(cx, "status.saveFailed")
        } else {
            text(cx, "toolbar.save")
        };
        let save_shortcut = save.hint();
        let save_tip = if save_shortcut.is_empty() {
            save_label.clone()
        } else {
            format!("{save_label}  {save_shortcut}")
        };
        let options_label = text(cx, "toolbar.saveOptions");
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let primary_w = (tokens::TOOLBAR_SAVE_PRIMARY_WIDTH * scale).round();
        let trigger_w = (tokens::TOOLBAR_SAVE_TRIGGER_WIDTH * scale).round();
        let icon_name = if focus.saving {
            "ph:circle-notch"
        } else {
            "ph:floppy-disk"
        };
        let primary_ink = if focus.save_failed {
            theme.error
        } else if focus.dirty {
            theme.primary
        } else {
            theme.text.opacity(0.86)
        };
        let mut primary = div()
            .id("save")
            .role(Role::Button)
            .aria_label(save_label)
            .aria_keyshortcuts(save_shortcut)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .w(px(primary_w))
            .h(px(control_h))
            .rounded_l(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .text_color(primary_ink)
            .when(!primary_enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if let Some(data) = icons::svg(icon_name) {
            primary = primary.child(
                svg()
                    .data(data)
                    .size(px(tokens::TOOLBAR_ICON_SIZE * scale))
                    .text_color(primary_ink),
            );
        }
        if primary_enabled {
            primary = primary
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.hover).text_color(theme.text))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.dispatch(save, Origin::Toolbar, save_state.target, window, cx);
                }));
        }
        let primary = track_button(
            primary.tooltip(crate::ui::tooltip(save_tip.clone(), "")),
            "save",
            cx,
        );

        let trigger_ink = theme.text.opacity(0.86);
        let mut trigger = div()
            .id("save-options")
            .role(Role::Button)
            .aria_label(options_label.clone())
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .w(px(trigger_w))
            .h(px(control_h))
            .rounded_r(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .when(!primary_enabled, |item| {
                item.rounded(px(tokens::TOOLBAR_BUTTON_RADIUS))
            })
            .text_color(trigger_ink)
            .when(!trigger_enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if let Some(data) = icons::svg("ph:caret-down") {
            trigger = trigger.child(
                svg()
                    .data(data)
                    .size(px(tokens::TOOLBAR_SAVE_CHEVRON_SIZE * scale))
                    .text_color(trigger_ink),
            );
        }
        if trigger_enabled {
            trigger = trigger
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.hover).text_color(theme.text))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                    viewer.open_command_menu(
                        &[
                            Action::Reader(Command::Save),
                            Action::Reader(Command::SaveAs),
                        ],
                        "save",
                        "toolbar.saveOptions",
                        window,
                        cx,
                    );
                }));
        }
        let trigger = trigger.tooltip(crate::ui::tooltip(options_label.clone(), ""));

        div()
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .child(primary)
            .child(trigger)
            .into_any_element()
    }

    fn edge_page_button(&self, last: bool, focus: Focus, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let count = self.pages().len();
        let enabled = focus.document.is_some()
            && !focus.composing
            && count > 0
            && if last {
                self.page < count
            } else {
                self.page > 1
            };
        let (id, key, icon) = if last {
            (
                "last-page",
                "pageDropdown.lastPage",
                "ph:caret-double-right",
            )
        } else {
            (
                "first-page",
                "pageDropdown.firstPage",
                "ph:caret-double-left",
            )
        };
        let label = text(cx, key);
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let ink = theme.text.opacity(0.86);
        let mut button = div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .min_w(px((control_h * 0.85).round()))
            .h(px(control_h))
            .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
            .text_color(ink)
            .when(!enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if let Some(data) = icons::svg(icon) {
            button = button.child(svg().data(data).size(px(15.0 * scale)).text_color(ink));
        }
        if enabled {
            button = button
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.hover).text_color(theme.text))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                    viewer.jump_edge(last, cx);
                }));
        }
        button
            .tooltip(crate::ui::tooltip(label.clone(), ""))
            .into_any_element()
    }

    fn page_control_group(
        &self,
        show_edges: bool,
        focus: Focus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();

        let page_action = Action::Reader(Command::PageNavigation);
        let page_state = page_action.state(focus);
        let count = self.pages().len();
        let page = if self.entry.is_empty() {
            self.page_text()
        } else {
            format!("{}▏", self.entry)
        };
        let ordinal = if self.entry.is_empty() && page != self.page.to_string() {
            format!(" ({})", self.page)
        } else {
            String::new()
        };
        let value = format!("{page}{ordinal} / {count}");
        let digits = count.to_string().len() as f32;
        let field_width = if !show_edges {
            (22.0 + 10.0 * digits).max(40.0)
        } else if self.document.as_ref().is_some_and(|d| d.labels.present()) {
            128.0
        } else {
            (38.0 + 18.0 * digits).max(66.0)
        };
        let total_w = (digits * 8.5 * scale).max(14.0 * scale);
        let label = text(cx, page_action.descriptor().1);
        let shortcut = page_action.hint();
        let tip = if shortcut.is_empty() {
            format!("{label}\n{value}")
        } else {
            format!("{label}  {shortcut}\n{value}")
        };
        let display = if let Some(field) = self.controls.page_editor_field().cloned() {
            let focus_field = field.clone();
            let editor = div()
                .id("page-navigation")
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(px(control_h))
                .w(px(field_width * scale))
                .px(px(6.0 * scale))
                .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
                .border_1()
                .border_color(theme.primary)
                .font_family(tokens::FONT_MONO[0])
                .text_color(theme.text)
                .cursor_text()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.focus(&focus_field.focus_handle(cx), cx);
                })
                .on_mouse_down_out(cx.listener(|viewer, _, window, cx| {
                    viewer.blur_page_editor(window, cx);
                }))
                .child(div().flex_1().min_w_0().flex().items_center().child(field))
                .when(show_edges && count > 0, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .px(px(3.0 * scale))
                            .text_color(theme.dimmed)
                            .child("/"),
                    )
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(total_w))
                            .text_color(theme.dimmed)
                            .child(count.to_string()),
                    )
                });
            track_button(editor, "page-navigation", cx)
        } else {
            let mut display = div()
                .id("page-navigation")
                .role(Role::Button)
                .aria_label(label)
                .aria_keyshortcuts(shortcut.clone())
                .aria_description(value.clone())
                .track_focus(&self.controls.page_button_focus)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(px(control_h))
                .w(px(field_width * scale))
                .px(px(6.0 * scale))
                .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
                .border_1()
                .border_color(gpui::transparent_black())
                .font_family(tokens::FONT_MONO[0])
                .text_color(theme.text)
                .when(!page_state.enabled, |item| {
                    item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .when(show_edges, |btn| {
                    btn.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .justify_end()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(div().text_color(theme.text).child(page.clone()))
                            .when(!ordinal.is_empty(), |row| {
                                row.child(div().text_color(theme.dimmed).child(ordinal.clone()))
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(3.0 * scale))
                            .text_color(theme.dimmed)
                            .child("/"),
                    )
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(total_w))
                            .text_color(theme.dimmed)
                            .child(count.to_string()),
                    )
                })
                .when(!show_edges, |btn| {
                    btn.child(
                        div()
                            .text_color(theme.text)
                            .whitespace_nowrap()
                            .child(self.page.to_string()),
                    )
                });
            if page_state.enabled {
                display = display
                    .keyboard_control(theme)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.hover))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.dispatch(
                            page_action,
                            Origin::Toolbar,
                            page_state.target,
                            window,
                            cx,
                        );
                    }));
            }
            track_button(
                display.tooltip(crate::ui::tooltip(tip.clone(), "")),
                "page-navigation",
                cx,
            )
        };

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
            .when(show_edges, |group| {
                group.child(self.edge_page_button(false, focus, cx))
            })
            .child(self.icon_control(Action::PreviousPage, Some("ph:caret-left"), true, focus, cx))
            .child(display)
            .child(self.icon_control(Action::NextPage, Some("ph:caret-right"), true, focus, cx))
            .when(show_edges, |group| {
                group.child(self.edge_page_button(true, focus, cx))
            })
            .into_any_element()
    }

    fn zoom_control_group(
        &self,
        show_steps: bool,
        focus: Focus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let enabled = focus.document.is_some();
        let label = text(cx, "zoom.actualSize");
        let tip = format!("{}  {}", text(cx, "zoom.zoomIn"), self.zoom_label());
        let ink = theme.text;
        // Stable's `PdfZoomDropdown.vue` displays a bare percentage (`113%`, `160%`)
        // with no chevron; clicking it still opens the zoom/view-mode popover.
        let mut display = div()
            .id("zoom-label")
            .role(Role::Button)
            .aria_label(label)
            .track_focus(&self.controls.zoom_button_focus)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(56.0 * scale))
            .h(px(control_h))
            .px(px(6.0 * scale))
            .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
            .font_family(tokens::FONT_MONO[0])
            .text_color(ink)
            .child(self.zoom_label())
            .when(!enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if enabled {
            display = display
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.hover))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                    viewer.toggle_zoom_popover(window, cx);
                }));
        }
        let display = track_button(
            display.tooltip(crate::ui::tooltip(tip.clone(), "")),
            "actual-size",
            cx,
        );

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
            .when(show_steps, |group| {
                group.child(self.icon_control(Action::ZoomOut, Some("ph:minus"), true, focus, cx))
            })
            .child(display)
            .when(show_steps, |group| {
                group.child(self.icon_control(
                    Action::Reader(Command::Zoom),
                    Some("ph:plus"),
                    true,
                    focus,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// Stable's `PdfZoomDropdown.vue` popover: 7 preset chips + inline custom
    /// zoom `%` input, fit modes, Zoom to Area, Equalize Page Widths, and view modes.
    pub(crate) fn zoom_popover_layer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let field = self.controls.zoom_popover_field()?.clone();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let effective = self.scale(self.viewport);
        let trigger_bounds = self
            .buttons
            .iter()
            .find(|(id, _)| *id == "actual-size")
            .map(|(_, bounds)| *bounds);
        let popover_w = (tokens::PDF_ZOOM_MENU_WIDTH * scale)
            .min((f32::from(window.viewport_size().width) - 16.0).max(240.0));
        let anchor_pos = match trigger_bounds {
            Some(bounds) => point(
                (bounds.center().x - px(popover_w / 2.0)).max(px(8.0)),
                bounds.bottom() + px(4.0),
            ),
            None => point(px(120.0), px(tokens::TOOLBAR_ROW_HEIGHT + 8.0)),
        };

        let chip_h = (tokens::ZOOM_CONTROL_MIN_HEIGHT * scale).round();
        let icon_sz = tokens::ZOOM_ICON_SIZE * scale;
        let text_sm = tokens::TEXT_SIZE_BODY_SM * scale;

        let make_preset = |preset: f64, label: &'static str, cx: &mut Context<Self>| {
            let is_active = (effective - preset).abs() < 0.01;
            div()
                .id(SharedString::from(format!("zoom-preset-{label}")))
                .role(Role::Button)
                .aria_label(label)
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .h(px(chip_h))
                .rounded(px(tokens::RADIUS_MD))
                .border_1()
                .border_color(if is_active {
                    theme.border
                } else {
                    gpui::transparent_black()
                })
                .bg(if is_active {
                    theme.hover
                } else {
                    gpui::transparent_black()
                })
                .text_size(px(text_sm))
                .text_color(if is_active { theme.text } else { theme.muted })
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(theme.hover)
                        .border_color(theme.border)
                        .text_color(theme.text)
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.apply_zoom_preset(preset, window, cx);
                }))
                .child(label)
        };

        let field_focused = field.focus_handle(cx).is_focused(window);
        let focus_field = field.clone();
        let custom_cell = div()
            .id("zoom-custom-chip")
            .flex_1()
            .min_w_0()
            .relative()
            .flex()
            .items_center()
            .h(px(chip_h))
            .pl(px(4.0 * scale))
            .pr(px(18.0 * scale))
            .rounded(px(tokens::RADIUS_MD))
            .border_1()
            .border_color(if field_focused {
                theme.primary
            } else {
                theme.border
            })
            .bg(theme.hover)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus_field.focus_handle(cx), cx);
            })
            .child(field)
            .child(
                div()
                    .absolute()
                    .right(px(6.0 * scale))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .text_size(px(tokens::TEXT_SIZE_MICRO * scale))
                    .text_color(theme.dimmed)
                    .child("%"),
            );

        let toggle_button = |id: &'static str,
                             icon_name: &'static str,
                             badge: Option<&'static str>,
                             label: String,
                             aria_name: String,
                             is_active: bool,
                             action: Action,
                             cx: &mut Context<Self>| {
            let icon_el = icons::svg(icon_name).map(|data| {
                let glyph = svg()
                    .data(data)
                    .size(px(icon_sz))
                    .flex_none()
                    .text_color(if is_active { theme.text } else { theme.muted });
                if let Some(badge) = badge {
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(icon_sz))
                        .flex_none()
                        .child(glyph)
                        .child(
                            div()
                                .absolute()
                                .top(px(-2.0))
                                .right(px(-5.0))
                                .px(px(2.0))
                                .rounded_full()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.elevated)
                                .text_size(px(9.0))
                                .line_height(px(10.0))
                                .text_color(if is_active { theme.text } else { theme.muted })
                                .child(badge),
                        )
                        .into_any_element()
                } else {
                    glyph.into_any_element()
                }
            });
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(aria_name)
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.0 * scale))
                .h(px(chip_h))
                .px(px(8.0 * scale))
                .rounded(px(tokens::RADIUS_MD))
                .border_1()
                .border_color(if is_active {
                    theme.border
                } else {
                    gpui::transparent_black()
                })
                .bg(if is_active {
                    theme.hover
                } else {
                    gpui::transparent_black()
                })
                .text_size(px(text_sm))
                .text_color(if is_active { theme.text } else { theme.muted })
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(theme.hover)
                        .border_color(theme.border)
                        .text_color(theme.text)
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.close_zoom_popover(false, window, cx);
                    viewer.run_action(action, Origin::Toolbar, window, cx);
                }))
                .children(icon_el)
                .child(div().whitespace_nowrap().child(label))
        };

        let fit_width = matches!(self.zoom, super::Zoom::FitWidth);
        let fit_height = matches!(self.zoom, super::Zoom::FitHeight);
        let single = self.view_mode == crate::layout::ViewMode::Single;
        let facing = self.view_mode == crate::layout::ViewMode::Facing;
        let facing_first = self.view_mode == crate::layout::ViewMode::FacingFirstSingle;

        let divider = || {
            div()
                .w_full()
                .h(px(tokens::ZOOM_MENU_SEPARATOR_HEIGHT))
                .bg(theme.border)
                .my(px(8.0 * scale))
        };

        let content = div()
            .id("zoom-popover")
            .role(Role::Dialog)
            .aria_label(text(cx, "zoom.actualSize"))
            .w(px(popover_w))
            .p(px(8.0 * scale))
            .rounded(px(tokens::RADIUS_LG))
            .border_1()
            .border_color(theme.border)
            .bg(theme.elevated)
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    if trigger_bounds.is_some_and(|b| b.contains(&event.position)) {
                        return;
                    }
                    viewer.close_zoom_popover(false, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0 * scale))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0 * scale))
                            .child(make_preset(0.5, "50%", cx))
                            .child(make_preset(0.75, "75%", cx))
                            .child(make_preset(1.0, "100%", cx))
                            .child(make_preset(1.25, "125%", cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0 * scale))
                            .child(make_preset(1.5, "150%", cx))
                            .child(make_preset(2.0, "200%", cx))
                            .child(make_preset(3.0, "300%", cx))
                            .child(custom_cell),
                    ),
            )
            .child(divider())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0 * scale))
                    .child(toggle_button(
                        "zoom-fit-width",
                        "ph:arrows-out-line-horizontal",
                        None,
                        text(cx, "zoom.fitWidth"),
                        text(cx, "zoom.fitWidth"),
                        fit_width,
                        Action::Reader(Command::FitWidth),
                        cx,
                    ))
                    .child(toggle_button(
                        "zoom-fit-height",
                        "ph:arrows-out-line-vertical",
                        None,
                        text(cx, "zoom.fitHeight"),
                        text(cx, "zoom.fitHeight"),
                        fit_height,
                        Action::Reader(Command::FitHeight),
                        cx,
                    )),
            )
            .child(div().mt(px(4.0 * scale)).flex().child(toggle_button(
                "zoom-to-area-item",
                "ph:selection-plus",
                None,
                text(cx, "zoom.zoomToArea"),
                text(cx, "zoom.zoomToArea"),
                self.area_armed,
                Action::ZoomToArea,
                cx,
            )))
            .child(div().mt(px(4.0 * scale)).flex().child(toggle_button(
                "zoom-equalize-widths",
                "ph:arrows-out-line-horizontal",
                None,
                text(cx, "zoom.equalizePageWidths"),
                text(cx, "zoom.equalizePageWidths"),
                self.equalize_widths,
                Action::EqualizePageWidths,
                cx,
            )))
            .child(divider())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0 * scale))
                    .child(toggle_button(
                        "zoom-view-single",
                        "ph:file",
                        None,
                        text(cx, "zoom.singleShort"),
                        text(cx, "zoom.singlePage"),
                        single,
                        Action::ViewModeSingle,
                        cx,
                    ))
                    .child(toggle_button(
                        "zoom-view-facing",
                        "ph:book-open",
                        None,
                        text(cx, "zoom.facingShort"),
                        text(cx, "zoom.facingPages"),
                        facing,
                        Action::ViewModeFacing,
                        cx,
                    ))
                    .child(toggle_button(
                        "zoom-view-facing-first",
                        "ph:book-open",
                        Some("1"),
                        text(cx, "zoom.facingFirstShort"),
                        text(cx, "zoom.facingWithFirstSingle"),
                        facing_first,
                        Action::ViewModeFacingFirstSingle,
                        cx,
                    )),
            );

        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .snap_to_window_with_margin(Edges::all(px(8.0)))
                    .child(content),
            )
            .with_priority(100)
            .into_any_element(),
        )
    }

    fn task_menu_trigger(
        &self,
        trigger: TaskTrigger,
        active_state: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let label = text(cx, trigger.label_key);
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let ink = toolbar_icon_color(active_state, theme);
        let mut btn = div()
            .id(trigger.id)
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_selected(active_state)
            .flex_none()
            .flex()
            .items_center()
            .gap(px(5.0 * scale))
            .h(px(control_h))
            .px(px(8.0 * scale))
            .rounded(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .text_color(ink)
            .when(active_state, |item| item.bg(theme.selected))
            .when(!enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if let Some(icon) = trigger.icon
            && let Some(data) = icons::svg(icon)
        {
            btn = btn.child(svg().data(data).size(px(16.0 * scale)).text_color(ink));
        }
        btn = btn.child(div().whitespace_nowrap().child(label.clone()));
        if let Some(data) = icons::svg("ph:caret-down") {
            btn = btn.child(
                svg()
                    .data(data)
                    .size(px(tokens::TOOLBAR_SAVE_CHEVRON_SIZE * scale))
                    .text_color(theme.muted),
            );
        }
        if enabled {
            let (actions, id, key) = (trigger.actions, trigger.id, trigger.label_key);
            btn = btn
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(if active_state {
                        theme.selected
                    } else {
                        theme.hover
                    })
                    .text_color(if active_state {
                        theme.primary
                    } else {
                        theme.text
                    })
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.open_command_menu(actions, id, key, window, cx);
                }));
        }
        track_button(
            btn.tooltip(crate::ui::tooltip(label.clone(), "")),
            trigger.id,
            cx,
        )
    }

    fn set_button_bounds(&mut self, id: &'static str, rect: gpui::Bounds<gpui::Pixels>) {
        if let Some((_, existing)) = self.buttons.iter_mut().find(|(k, _)| *k == id) {
            *existing = rect;
        } else {
            self.buttons.push((id, rect));
        }
    }

    pub(in crate::viewport) fn header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use Action::*;
        use Command::*;
        const SCAN_OCR_MENU: &[Action] = &[
            Reader(Ocr),
            Reader(ToggleTextReview),
            Reader(ScanCleanup),
            Reader(Crop),
            NumberPages,
            Reader(OptimizePdfForInteraction),
            RepairAndSave,
            Reader(ExportDocx),
            ExportImages,
            ExportTiff,
            ConvertDjvu,
        ];

        let focus = self.focus_state(window, cx);
        let pane_width = window.use_state(cx, |window, _| window.viewport_size().width);
        let active = &cx.global::<super::Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let width = f32::from(*pane_width.read(cx)) / scale;
        let layout = ToolbarLayout::for_width(width);
        let has_document = focus.document.is_some();

        let bar = div()
            .id("reader-toolbar")
            .debug_selector(|| "reader-toolbar".to_owned())
            .role(Role::Toolbar)
            .aria_label(text(cx, "toolbar.readerToolbar"))
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(tokens::TOOLBAR_SECTION_GAP * scale))
            .px(px(10.0 * scale))
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .h(px((crate::viewport::TOOLBAR * scale).round()))
            .text_size(px(13.0 * scale));

        let bar = if !has_document {
            // Stable (`PdfToolbar.vue` when `hasPdf == false`): serif `EVB Viewer`
            // title on the left, Settings + overflow menu (and Assistant if enabled)
            // on the right, with no Open Folder button.
            bar.child(
                div()
                    .id("title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(px(tokens::SPACE_SM * scale))
                    .font_family(crate::ui::display_font(cx))
                    .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                    .text_color(theme.text)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .child(text(cx, "app.title")),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                    .when(focus.assistant_enabled, |row| {
                        row.child(self.control(ToggleAssistant, focus, cx))
                    })
                    .child(self.control(Reader(Settings), focus, cx))
                    .child(self.icon_control(Menu, Some("ph:dots-three"), false, focus, cx)),
            )
        } else {
            let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
            let mut left = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            if layout.edges {
                left = left.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                        .child(self.control(Reader(ToggleSidebar), focus, cx))
                        .child(self.control(Find, focus, cx)),
                );
            }
            if layout.file {
                left = left.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                        .when(Reader(Save).state(focus).visible, |cluster| {
                            cluster.child(self.save_split_control(focus, cx))
                        })
                        .child(self.control(Reader(Print), focus, cx)),
                );
            }
            // Stable (`PdfToolbar.vue` `.is-history-empty`): hide Undo/Redo while
            // neither has history, preserving their layout width so the center
            // page/zoom controls stay stationary when the first edit happens.
            if layout.history && Reader(Undo).state(focus).visible {
                let has_edit_history =
                    Reader(Undo).state(focus).enabled || Reader(Redo).state(focus).enabled;
                if has_edit_history {
                    left = left.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .child(self.control(Reader(Undo), focus, cx))
                            .child(self.control(Reader(Redo), focus, cx)),
                    );
                } else {
                    left = left.child(
                        div()
                            .flex_none()
                            .w(px(control_h * 2.0 + tokens::TOOLBAR_GROUP_GAP * scale))
                            .h(px(control_h)),
                    );
                }
            }

            let mut center = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            if layout.nav_history {
                let has_nav_history = Reader(NavigateBack).state(focus).enabled
                    || Reader(NavigateForward).state(focus).enabled;
                if has_nav_history {
                    center = center.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .child(self.icon_control(Reader(NavigateBack), None, true, focus, cx))
                            .child(self.icon_control(
                                Reader(NavigateForward),
                                None,
                                true,
                                focus,
                                cx,
                            )),
                    );
                } else {
                    let seg_w = (control_h * 0.85).round();
                    center = center.child(
                        div()
                            .flex_none()
                            .w(px(seg_w * 2.0 + tokens::TOOLBAR_GROUP_GAP * scale))
                            .h(px(control_h)),
                    );
                }
            }

            center = center
                .child(self.page_control_group(layout.page_edges, focus, cx))
                .child(self.zoom_control_group(layout.zoom_steps, focus, cx));

            if layout.fit {
                center = center.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                        .child(self.control(Reader(FitWidth), focus, cx))
                        .child(self.control(Reader(FitHeight), focus, cx)),
                );
            }

            let mut right = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            if layout.interaction {
                right = right
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .child(self.control(Reader(DragMode), focus, cx))
                            .child(self.icon_control(
                                Reader(TextSelect),
                                Some("ph:cursor-text"),
                                false,
                                focus,
                                cx,
                            ))
                            .when(focus.pdf, |cluster| {
                                cluster.child(self.icon_control(
                                    Reader(QuickNote),
                                    Some("ph:note"),
                                    false,
                                    focus,
                                    cx,
                                ))
                            }),
                    )
                    .child(toolbar_separator(theme, scale));
            }

            if layout.tasks {
                right = right
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .when(focus.pdf, |cluster| {
                                cluster.child(self.task_menu_trigger(
                                    TaskTrigger {
                                        id: "toolbar-annotate",
                                        label_key: "mobile.annotate",
                                        icon: Some("ph:pen-nib"),
                                        actions: super::ANNOTATE_MENU,
                                    },
                                    focus.tool.is_some_and(|tool| {
                                        tool != Reader(QuickNote) || !layout.interaction
                                    }),
                                    focus.editable && !focus.composing,
                                    cx,
                                ))
                            })
                            .child(self.task_menu_trigger(
                                TaskTrigger {
                                    id: "toolbar-scan-ocr",
                                    label_key: "toolbar.scanAndOcr",
                                    icon: None,
                                    actions: SCAN_OCR_MENU,
                                },
                                focus.scan || focus.review,
                                !focus.composing,
                                cx,
                            )),
                    )
                    .child(toolbar_separator(theme, scale));
            }

            let fullscreen_icon = if focus.fullscreen {
                Some("ph:corners-in")
            } else {
                Some("ph:corners-out")
            };
            let mut edges = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::TOOLBAR_GROUP_GAP * scale));
            if layout.edges {
                edges = edges
                    .child(self.icon_control(Reader(Fullscreen), fullscreen_icon, false, focus, cx))
                    .when(focus.assistant_enabled, |cluster| {
                        cluster.child(self.control(ToggleAssistant, focus, cx))
                    })
                    .child(self.control(Reader(Settings), focus, cx));
            }
            edges = edges.child(self.icon_control(Menu, Some("ph:dots-three"), false, focus, cx));
            right = right.child(edges);

            bar.child(left).child(center).child(right)
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(bar) = bounds.first()
                    && bar.size.width != *pane_width.read(cx)
                {
                    pane_width.write(cx, bar.size.width);
                }
            })
            .child(bar)
            .children(self.edit_header(focus, cx))
            .into_any_element()
    }

    pub(in crate::viewport) fn edit_control(
        &self,
        action: Action,
        focus: Focus,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.control(action, focus, cx)
    }

    /// A queued path has no tab yet. Matches Stable's `DocumentOpeningOverlay.vue`:
    /// revealed only after `LOADING_REVEAL_DELAY` (300 ms), rendered as a plain
    /// spinner and muted label with no card or static progress bar, and never
    /// shown on the same frame the page paints.
    pub(in crate::viewport) fn opening_indicator(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = application::pending(cx);
        let active = &cx.global::<Settings>().active;
        let label = if pending > 1 {
            active.strings.count("emptyState.itemsCount", pending)
        } else {
            let file = if pending == 1 {
                application::pending_file(cx).map(|name| name.to_string_lossy())
            } else if matches!(self.status, Status::Opening) {
                self.options
                    .file
                    .as_deref()
                    .and_then(|p| p.file_name())
                    .map(|name| name.to_string_lossy())
            } else if matches!(self.status, Status::Presenting)
                && self.health.problem.is_none()
                && !self.opening_page_ready()
            {
                let document = self.document.as_ref()?;
                if document.source.unavailable(self.page) {
                    return None;
                }
                Some(self.title(cx).into())
            } else {
                return None;
            };
            let message = text(cx, "emptyState.openingDocument");
            match file {
                Some(name) => format!("{message}  \u{2068}{name}\u{2069}"),
                None => message,
            }
        };
        if !self.opening_delay.is_shown() {
            return None;
        }
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let spinner = icons::svg("ph:circle-notch").map(|data| {
            svg()
                .data(data)
                .size(px(16. * scale))
                .flex_none()
                .text_color(theme.muted)
        });
        let mut status = div()
            .id("opening-document")
            .role(Role::Status)
            .aria_label(label.clone())
            .max_w_full()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(theme.muted)
            .children(spinner)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .child(label),
            );
        if pending != 0 {
            let cancel = text(cx, "common.cancel");
            status = status.child(
                div()
                    .id("dismiss-open")
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(cancel.clone())
                    .flex_none()
                    .cursor_pointer()
                    .text_color(theme.primary)
                    .child(cancel)
                    .on_click(|_, _, cx| application::cancel(cx)),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .px_6()
                .child(status)
                .into_any_element(),
        )
    }

    #[cfg(test)]
    pub(in crate::viewport) fn notice(&self, cx: &mut Context<Self>) -> Option<ToastItem> {
        let entity = cx.entity();
        self.notice_toasts("test", &entity, cx).into_iter().next()
    }

    pub(in crate::viewport) fn notice_toasts(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &App,
    ) -> Vec<ToastItem> {
        let mut items = Vec::new();
        let weak = viewer.downgrade();

        if let Some((key, path)) = &self.controls.error {
            let retry = if !key.starts_with("errors.recent.") {
                path.clone().filter(|p| p.is_absolute())
            } else {
                None
            };
            let file = path
                .as_ref()
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            let message = text(cx, key);
            let title = if message.contains("{name}") {
                message.replace("{name}", &format!("\u{2068}{file}\u{2069}"))
            } else if file.is_empty() {
                message
            } else {
                format!("{message}  \u{2068}{file}\u{2069}")
            };
            let details = path.as_ref().map(|p| p.display().to_string());
            let copy = match &details {
                Some(path_text) => format!("{title}\n{path_text}"),
                None => title.clone(),
            };
            let mut item =
                ToastItem::new(format!("viewer-error-{tab_id}"), ToastTone::Error, title)
                    .lifetime(ToastLifetime::Failure)
                    .copy_text(copy);
            if let Some(details) = details {
                item = item.details(details);
            }
            if let Some(path) = retry {
                let retry_viewer = weak.clone();
                item = item.action(
                    ToastAction::new("retry-open", text(cx, "common.retry"), move |_, cx| {
                        let _ = retry_viewer.update(cx, |viewer, cx| {
                            viewer.controls.error = None;
                            if viewer.document.is_none() {
                                viewer.status = Status::Empty;
                            }
                            application::submit(vec![path.clone()], cx);
                        });
                    })
                    .primary(),
                );
            }
            let dismiss_viewer = weak.clone();
            item = item.on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
            });
            items.push(item);
        }

        if let Status::Failed(error) = &self.status {
            let title = text(cx, "errors.file.open");
            let reason = error.to_string();
            let details = match &self.options.file {
                Some(path) => format!("{}\n{reason}", path.display()),
                None => reason.clone(),
            };
            let copy = format!("{title}\n{details}");
            let keep_unsaved =
                self.controls.error.is_none() && self.retained_output() && self.unsaved(cx);
            let mut item = ToastItem::new(format!("viewer-open-{tab_id}"), ToastTone::Error, title)
                .description(reason)
                .details(details)
                .copy_text(copy)
                .lifetime(if keep_unsaved {
                    ToastLifetime::Persistent
                } else {
                    ToastLifetime::Failure
                });
            if keep_unsaved {
                let action = Action::Reader(Command::SaveAs);
                let label = text(cx, action.descriptor().1);
                let save_viewer = weak.clone();
                item = item.action(
                    ToastAction::new("save-output", label, move |window, cx| {
                        let _ = save_viewer.update(cx, |viewer, cx| {
                            viewer.dispatch(action, Origin::Toolbar, None, window, cx);
                        });
                    })
                    .primary(),
                );
            }
            if let Some(path) = self.options.file.clone() {
                let retry_viewer = weak.clone();
                let mut retry =
                    ToastAction::new("retry-open", text(cx, "common.retry"), move |_, cx| {
                        let _ = retry_viewer.update(cx, |viewer, cx| {
                            if viewer.controls.error.is_none() && viewer.retained_output() {
                                if viewer.accepts_input()
                                    && let Some(shared) = viewer.shared()
                                {
                                    let path = shared.read(cx).view_path();
                                    viewer.editor.reset_tools();
                                    viewer.start_open(path, cx);
                                }
                                return;
                            }
                            viewer.controls.error = None;
                            if viewer.document.is_none() {
                                viewer.status = Status::Empty;
                            }
                            application::submit(vec![path.clone()], cx);
                        });
                    });
                if !keep_unsaved {
                    retry = retry.primary();
                }
                item = item.action(retry);
            }
            let dismiss_viewer = weak.clone();
            item = item.on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
            });
            items.push(item);
        }

        if let Some(problem) = &self.health.problem {
            // G08: the page could not be displayed, with why and Retry.
            let title = format!(
                "{}  {}  ·  {}",
                text(cx, "annotations.page"),
                problem.page,
                text(cx, "common.pageRenderFailed"),
            );
            let detail = problem.detail.clone();
            let copy = format!("{title}\n{detail}");
            let retry_viewer = weak.clone();
            let dismiss_viewer = weak.clone();
            items.push(
                ToastItem::new(format!("viewer-render-{tab_id}"), ToastTone::Error, title)
                    .description(detail.clone())
                    .details(detail)
                    .copy_text(copy)
                    .lifetime(ToastLifetime::Failure)
                    .action(
                        ToastAction::new("retry-render", text(cx, "common.retry"), move |_, cx| {
                            let _ = retry_viewer.update(cx, |viewer, cx| viewer.retry_render(cx));
                        })
                        .primary(),
                    )
                    .on_dismiss(move |_, cx| {
                        let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                    }),
            );
        }

        if let Some(message) = self
            .shared()
            .and_then(|doc| doc.read(cx).recovery_failure())
        {
            // W08: recovery protection failures stay until explicitly dismissed.
            let title = text(cx, "errors.workspace.recoveryProtectionTitle");
            let description = text(cx, "errors.workspace.recoveryProtectionDescription")
                .replace("{fileName}", &self.title(cx))
                .replace("{message}", message);
            let detail = message.to_owned();
            let copy = format!("{title}\n{description}\n{detail}");
            items.push(
                ToastItem::new(format!("viewer-recovery-{tab_id}"), ToastTone::Error, title)
                    .description(description)
                    .details(detail)
                    .copy_text(copy)
                    .lifetime(ToastLifetime::Persistent),
            );
        }

        if self.health.problem.is_none()
            && let Some(document) = &self.document
            && document.source.unavailable(self.page)
        {
            let title = format!(
                "{}  {}  ·  {}",
                text(cx, "annotations.page"),
                self.page,
                text(cx, "common.pageRenderFailed")
            );
            items.push(
                ToastItem::new(
                    format!("viewer-unavailable-{tab_id}"),
                    ToastTone::Error,
                    title.clone(),
                )
                .copy_text(title)
                .lifetime(ToastLifetime::Failure),
            );
        }

        if self.controls.picker {
            items.push(
                ToastItem::new(
                    format!("viewer-picker-{tab_id}"),
                    ToastTone::Info,
                    text(cx, "emptyState.openingDocument"),
                )
                .lifetime(ToastLifetime::Persistent)
                .dismissible(false),
            );
        }

        if let Some(toast) = self.editor_toast(tab_id, &weak, cx) {
            items.push(toast);
        }

        items
    }

    fn editor_toast(
        &self,
        tab_id: &str,
        weak: &gpui::WeakEntity<Viewer>,
        cx: &App,
    ) -> Option<ToastItem> {
        let (notice_key, raw_message) = self.editor.feedback_state();
        if matches!(
            notice_key,
            Some("annotations.placeHint" | "noteWindow.writeNote" | "noteWindow.saving")
        ) || (notice_key.is_none() && (raw_message.is_empty() || self.editor.composing()))
        {
            return None;
        }
        let title = match notice_key {
            Some(key) => text(cx, key),
            None => raw_message.to_owned(),
        };
        if title.is_empty() {
            return None;
        }
        let id = format!("viewer-editor-{tab_id}");
        if notice_key == Some("pageOps.operationInProgress") {
            return Some(
                ToastItem::new(id, ToastTone::Info, title)
                    .lifetime(ToastLifetime::Persistent)
                    .dismissible(false),
            );
        }
        let kept_original = notice_key.is_none() && raw_message.contains("was kept");
        let (tone, lifetime) = if kept_original {
            (ToastTone::Warning, ToastLifetime::Persistent)
        } else {
            (ToastTone::Error, ToastLifetime::Failure)
        };
        let mut item = ToastItem::new(id, tone, title.clone())
            .lifetime(lifetime)
            .details(title.clone())
            .copy_text(title);
        if let Some(key) = notice_key
            && matches!(
                key,
                "errors.save.originalChanged"
                    | "errors.save.fileReadOnly"
                    | "errors.save.permissionDenied"
                    | "errors.save.fileBusy"
            )
            && !self.editor.busy()
            && self.shared().is_some()
        {
            let save_viewer = weak.clone();
            let target = self.document.as_ref().map(|doc| doc.id);
            item = item.action(
                ToastAction::new(
                    "save-refusal-as",
                    text(cx, "toolbar.saveAs"),
                    move |window, cx| {
                        let _ = save_viewer.update(cx, |viewer, cx| {
                            viewer.dispatch(
                                Action::Reader(Command::SaveAs),
                                Origin::Toolbar,
                                target,
                                window,
                                cx,
                            );
                        });
                    },
                )
                .primary(),
            );
        }
        let dismiss_viewer = weak.clone();
        let expire_viewer = weak.clone();
        Some(
            item.on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    viewer.editor.feedback_key("");
                    cx.notify();
                });
            })
            .on_expire(move |cx| {
                let _ = expire_viewer.update(cx, |viewer, cx| {
                    viewer.editor.feedback_key("");
                    cx.notify();
                });
            }),
        )
    }

    pub(crate) fn update_toast(dialog_open: bool, cx: &App) -> Option<ToastItem> {
        // Never sit an update toast above the Updates modal.
        if dialog_open {
            return None;
        }
        let toast = update::toast(cx)?;
        let seq = toast.seq;
        let id = format!("app-update-{seq}");
        let strings = &cx.global::<Settings>().active.strings;
        let mut item = match toast.kind {
            update::UpdateToastKind::OfferAvailable { version } => ToastItem::new(
                id,
                ToastTone::Info,
                strings.text("updates.availableTitle").to_owned(),
            )
            .description(
                strings
                    .text("updates.offerDescription")
                    .replace("{version}", &version),
            )
            .lifetime(ToastLifetime::Persistent)
            .action(
                ToastAction::new(
                    "download-update",
                    strings.text("updates.downloadAction").to_owned(),
                    |_, cx| update::perform(update::Command::Download, cx),
                )
                .primary(),
            ),
            update::UpdateToastKind::ReadyToInstall { version } => ToastItem::new(
                id,
                ToastTone::Info,
                strings.text("updates.readyTitle").to_owned(),
            )
            .description(
                strings
                    .text("updates.readyDescription")
                    .replace("{version}", &version),
            )
            .lifetime(ToastLifetime::Default)
            .action(
                ToastAction::new(
                    "install-update",
                    strings.text("updates.installAction").to_owned(),
                    |_, cx| update::perform(update::Command::Install, cx),
                )
                .primary(),
            ),
            update::UpdateToastKind::UpToDate { version } => ToastItem::new(
                id,
                ToastTone::Success,
                strings.text("updates.upToDateTitle").to_owned(),
            )
            .description(
                strings
                    .text("updates.upToDateDescription")
                    .replace("{version}", &version),
            )
            .lifetime(ToastLifetime::Default),
            update::UpdateToastKind::Applied { version } => ToastItem::new(
                id,
                ToastTone::Success,
                strings
                    .text("updates.appliedTitle")
                    .replace("{version}", &version),
            )
            .description(strings.text("updates.appliedDescription").to_owned())
            .lifetime(ToastLifetime::Default),
            update::UpdateToastKind::RestartHeld { .. } => ToastItem::new(
                id,
                ToastTone::Warning,
                strings.text("updates.restartHeldTitle").to_owned(),
            )
            .description(strings.text("updates.restartHeldDescription").to_owned())
            .lifetime(ToastLifetime::Persistent),
            update::UpdateToastKind::Error {
                key,
                version,
                retry_download,
            } => {
                let description = update::format_error_text(key, version.as_deref(), strings);
                let mut err = ToastItem::new(
                    id,
                    ToastTone::Error,
                    strings.text("updates.errorTitle").to_owned(),
                )
                .description(description.clone())
                .details(description.clone())
                .copy_text(description)
                .lifetime(ToastLifetime::Failure);
                if retry_download {
                    err = err.action(ToastAction::new(
                        "retry-update-download",
                        strings.text("common.retry").to_owned(),
                        |_, cx| update::perform(update::Command::Download, cx),
                    ));
                }
                err
            }
        };
        item = item
            .on_dismiss(move |_, cx| update::dismiss_toast(seq, cx))
            .on_expire(move |cx| update::expire_toast(seq, cx));
        Some(item)
    }

    fn start_recent(&mut self, theme: Theme, scale: f32, cx: &mut Context<Self>) -> AnyElement {
        let search_label = text(cx, "emptyState.searchRecentFiles");
        let clear_label = text(cx, "search.clearSearchLabel");
        let search = self
            .controls
            .recent_search
            .get_or_insert_with(|| {
                let entity = crate::ui::SearchField::new("", search_label.clone(), cx);
                let sub = cx.subscribe(&entity, |_, _, _: &crate::ui::SearchChanged, cx| {
                    cx.notify();
                });
                (entity, sub)
            })
            .0
            .clone();
        let query = search.read(cx).text(cx).to_owned();
        let entries = session::recent_entries(cx);
        let load_failed = session::recent_load_failed(cx);
        let filtered = crate::workspace::recent::filter_entries(entries, &query);
        let strings = &cx.global::<Settings>().active.strings;
        let now_ms = crate::workspace::recent::current_time_ms();

        let title = text(cx, "emptyState.recentFiles");
        let clear = text(cx, "emptyState.clearHistory");
        let header = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("recent-title")
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .font_family(crate::ui::display_font(cx))
                    .text_size(px(tokens::TEXT_SIZE_DISPLAY * scale))
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(theme.strong)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        crate::ui::search_field(
                            &search,
                            "recent-search",
                            search_label,
                            clear_label,
                            cx,
                        )
                        .width(px(220. * scale)),
                    )
                    .when(!entries.is_empty(), |row| {
                        row.child(
                            div()
                                .id("clear-history")
                                .role(Role::Button)
                                .keyboard_control(theme)
                                .aria_label(clear.clone())
                                .text_sm()
                                .text_color(theme.primary)
                                .cursor_pointer()
                                .child(clear)
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.dispatch(
                                        Action::ClearRecent,
                                        Origin::Toolbar,
                                        None,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    }),
            );

        let body: AnyElement = if load_failed && entries.is_empty() {
            let err_text = text(cx, "errors.recent.load");
            let retry_text = text(cx, "common.retry");
            div()
                .id("recent-load-error")
                .role(Role::Alert)
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .p_4()
                .text_sm()
                .text_color(theme.warning)
                .child(err_text)
                .child(
                    div()
                        .id("recent-retry")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(retry_text.clone())
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.selected))
                        .child(retry_text)
                        .on_click(|_: &ClickEvent, _, cx| session::retry_recent(cx)),
                )
                .into_any_element()
        } else if filtered.is_empty() {
            let empty_key = if entries.is_empty() {
                "emptyState.noRecentFiles"
            } else {
                "emptyState.noSearchResults"
            };
            div()
                .id("recent-empty")
                .role(Role::Status)
                .p_4()
                .text_sm()
                .text_color(theme.muted)
                .child(text(cx, empty_key))
                .into_any_element()
        } else {
            let col_head = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.muted)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(text(cx, "emptyState.columnName")),
                )
                .child(
                    div()
                        .w(px(150. * scale))
                        .child(text(cx, "emptyState.columnLocation")),
                )
                .child(
                    div()
                        .w(px(100. * scale))
                        .child(text(cx, "emptyState.columnOpened")),
                )
                .child(div().w(px(60. * scale)));

            let remove_label = text(cx, "emptyState.removeFromRecent");
            let reveal_label = text(cx, "status.showInFolder");
            let mut list = div()
                .id("recent-files")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(col_head);

            for (index, entry) in filtered.iter().enumerate() {
                let location = entry.location(entries);
                let name = recent_name(entry, cx);
                let opened = crate::workspace::recent::format_relative_time(
                    entry.timestamp(),
                    now_ms,
                    strings,
                );
                let tip = entry.original_path.clone();
                let open_path = std::path::PathBuf::from(&tip);
                let remove_path = open_path.clone();
                let reveal_target = recent_reveal_target(&tip, entry.unavailable);
                let reveal_tip = reveal_label.clone();
                let mut reveal_btn = div()
                    .id(("recent-reveal", index))
                    .role(Role::Button)
                    .aria_label(format!("{reveal_label}: {}", entry.file_name))
                    .tooltip(crate::ui::tooltip(reveal_tip.clone(), ""))
                    .w(px(28. * scale))
                    .h(px(24. * scale))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .child(
                        svg()
                            .path("ph:folder-open")
                            .size(px(14. * scale))
                            .text_color(if reveal_target.is_some() {
                                theme.muted
                            } else {
                                theme.muted.opacity(0.45)
                            }),
                    );
                if let Some(reveal_path) = reveal_target {
                    reveal_btn = reveal_btn
                        .keyboard_control(theme)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.chrome).text_color(theme.text))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(move |_: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            let _ = reveal::reveal_in_folder(&reveal_path, cx);
                        });
                } else {
                    reveal_btn = reveal_btn
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                }
                let row = div()
                    .id(("recent-file", index))
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(format!("{name}  ·  {location}  ·  {opened}"))
                    .aria_description(tip.clone())
                    .tooltip(crate::ui::tooltip(tip.clone(), ""))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .py_2()
                    .px_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_color(theme.text)
                            .child(format!("\u{2068}{}\u{2069}", entry.file_name)),
                    )
                    .when(entry.unavailable, |row| {
                        row.child(
                            div()
                                .text_sm()
                                .text_color(theme.warning)
                                .child(text(cx, "emptyState.fileUnavailable")),
                        )
                    })
                    .child(
                        div()
                            .text_sm()
                            .w(px(150. * scale))
                            .truncate()
                            .text_color(theme.muted)
                            .child(format!("\u{2068}{location}\u{2069}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .w(px(100. * scale))
                            .truncate()
                            .text_color(theme.muted)
                            .child(opened),
                    )
                    .child(reveal_btn)
                    .child(
                        div()
                            .id(("recent-remove", index))
                            .role(Role::Button)
                            .keyboard_control(theme)
                            .aria_label(format!("{remove_label}: {}", entry.file_name))
                            .w(px(28. * scale))
                            .h(px(24. * scale))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .text_xs()
                            .text_color(theme.muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.chrome).text_color(theme.text))
                            .child("×")
                            .on_click(move |_: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                session::remove_recent(remove_path.clone(), cx);
                            }),
                    )
                    .on_click(move |_, _, cx| session::open_recent(open_path.clone(), cx));
                list = list.child(row);
            }

            let count_label = strings.count("emptyState.itemsCount", filtered.len());
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(list)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .text_xs()
                        .text_color(theme.muted)
                        .child(count_label),
                )
                .into_any_element()
        };

        div()
            .id("start-recent-card")
            .flex()
            .flex_col()
            .flex_shrink(1.0)
            .w_full()
            .min_h_0()
            .rounded_lg()
            .overflow_hidden()
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border)
            .child(header)
            .child(body)
            .into_any_element()
    }

    pub(in crate::viewport) fn overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let scale = settings.active.scale();
        if let Some(page) = &self.controls.settings_page {
            // If an explicit dialog (e.g. Updates) is open on top of Settings, render the dialog.
            if self.controls.dialog.is_none() {
                return Some(self.settings_page_element(page, theme, scale, window, cx));
            }
        }
        if let Some(page) = &self.controls.combine_page
            && self.controls.dialog.is_none()
        {
            return Some(self.combine_page_element(page, theme, scale, window, cx));
        }
        let Some(dialog) = &self.controls.dialog else {
            if self.document.is_some()
                || !matches!(self.status, Status::Empty)
                || application::pending(cx) > 0
                || self.controls.picker
            {
                return None;
            }
            let action = Action::Reader(Command::OpenFile);
            let open_label = text(cx, "emptyState.openFileEllipsis");
            let open_aria = text(cx, action.descriptor().1);
            let subtitle = text(cx, "emptyState.openSubtitle");
            let whiteboard_label = text(cx, "menu.newWhiteboard");
            let recent = self.start_recent(theme, scale, cx);
            let open_panel = div()
                .id("start-open-panel")
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::START_PANEL_GAP * scale))
                .w_full()
                .pb(px(tokens::SPACE_15XL * scale))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("open-document")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(open_aria)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(tokens::SPACE_3XL * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .px(px(tokens::SPACE_12XL * scale))
                        .py(px(tokens::SPACE_3XL * scale))
                        .bg(theme.primary)
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.chrome)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .child(
                            svg()
                                .path("ph:folder-open")
                                .size(px(tokens::ICON_SIZE_LG * scale))
                                .text_color(theme.chrome),
                        )
                        .child(open_label)
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            viewer.dispatch(action, Origin::Toolbar, None, window, cx)
                        })),
                )
                .child(
                    div()
                        .id("start-whiteboard")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(whiteboard_label.clone())
                        .flex_none()
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .px(px(tokens::SPACE_9XL * scale))
                        .py(px(tokens::SPACE_3XL * scale))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.overlay)
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .text_color(theme.text)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.hover))
                        .child(whiteboard_label)
                        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                            viewer.dispatch(
                                Action::NewWhiteboard,
                                Origin::Toolbar,
                                None,
                                window,
                                cx,
                            )
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0 * scale))
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(subtitle),
                );
            let start_main = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(px(tokens::START_MAIN_GAP * scale))
                .child(open_panel)
                .child(recent)
                .into_any_element();
            return Some(self.start_shell(
                super::settings_page::StartRailSection::Recent,
                start_main,
                window,
                cx,
            ));
        };
        if matches!(dialog.panel, Panel::Ocr(_)) {
            return Some(self.ocr_overlay(dialog, window, cx));
        }
        if let Panel::Output(output) = &dialog.panel {
            return Some(self.output_overlay(dialog, output, window, cx));
        }
        if matches!(dialog.panel, Panel::Crop(_)) {
            return Some(self.crop_overlay(dialog, window, cx));
        }
        if matches!(dialog.panel, Panel::Numbering(_)) {
            return Some(self.numbering_overlay(dialog, window, cx));
        }
        if matches!(dialog.panel, Panel::Password(_) | Panel::Unprotected(_)) {
            return Some(self.protected_overlay(dialog, window, cx));
        }
        if let Panel::Optimize(optimize) = &dialog.panel {
            return Some(self.optimize_overlay(dialog, optimize, window, cx));
        }
        let (title, rows) = match &dialog.panel {
            Panel::Updates => {
                let mut rows = update::Command::ALL
                    .into_iter()
                    .map(|command| (text(cx, command.label(cx)), command.value(cx)))
                    .collect::<Vec<_>>();
                rows.push((text(cx, "common.close"), "Esc".to_owned()));
                ("settings.updates", rows)
            }
            Panel::ClearRecent => (
                "emptyState.clearHistoryConfirmTitle",
                vec![
                    (text(cx, "common.cancel"), "Esc".to_owned()),
                    (
                        text(cx, "emptyState.clearHistoryConfirmAction"),
                        String::new(),
                    ),
                ],
            ),
            Panel::PrintConfirm { queues, .. } => {
                let mut rows = vec![(text(cx, "common.cancel"), "Esc".to_owned())];
                if queues.is_empty() {
                    rows.push((text(cx, "print.action"), String::new()));
                } else {
                    rows.extend(queues.iter().map(|queue| (queue.clone(), String::new())));
                }
                ("print.title", rows)
            }
            Panel::ConfirmClose { .. } => (
                "tabs.confirmCloseWindowDirtyTitle",
                vec![
                    (text(cx, "common.cancel"), "Esc".to_owned()),
                    (text(cx, "status.saveChanges"), String::new()),
                    (text(cx, "tabs.discardChanges"), String::new()),
                ],
            ),
            Panel::Ocr(_)
            | Panel::Crop(_)
            | Panel::Numbering(_)
            | Panel::Output(_)
            | Panel::Password(_)
            | Panel::Unprotected(_)
            | Panel::Optimize(_) => {
                unreachable!("rendered above")
            }
        };
        let (title, description_override) = match &dialog.panel {
            Panel::ConfirmClose { scope, .. } => {
                let (t, d) = self.confirm_close_copy(*scope, cx);
                (t, Some(d))
            }
            _ => (text(cx, title), None),
        };
        let entity = cx.entity();
        let dismiss = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };
        let row = |index: usize| {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.activate_row(index, 1, window, cx))
            }
        };
        // The view's keys drive the selection (`shell_key`), so the Close question keeps E018's
        // deferred Undo and Redo.
        let mut modal = crate::ui::Dialog::new(&dialog.focus, title)
            .when(
                matches!(dialog.panel, Panel::PrintConfirm { .. }),
                |modal| modal.panel_layout(),
            )
            .keyboard(false)
            .on_dismiss(text(cx, "common.close"), dismiss)
            .on_bounds({
                let entity = entity.clone();
                // The diagnostic log names the open dialog's bounds (M24 fit checks).
                move |bounds, cx| {
                    entity.update(cx, |viewer, _| {
                        viewer.sidebar_bounds.insert("reader-dialog", bounds);
                    })
                }
            });
        match &dialog.panel {
            // A question: Stable's AppModal with its description and footer buttons.
            Panel::ConfirmClose { .. } | Panel::ClearRecent => {
                let clear = matches!(dialog.panel, Panel::ClearRecent);
                modal =
                    modal
                        .description(description_override.unwrap_or_else(|| {
                            text(cx, "emptyState.clearHistoryConfirmDescription")
                        }))
                        .selected(Some(dialog.selected));
                for (index, (label, _)) in rows.into_iter().enumerate() {
                    let button = match (clear, index) {
                        (_, 0) => crate::ui::DialogButton::secondary(label, row(index)),
                        (true, _) | (false, 2) => {
                            crate::ui::DialogButton::danger(label, row(index))
                        }
                        _ => crate::ui::DialogButton::primary(label, row(index)),
                    };
                    modal = modal.button(button);
                }
                return Some(modal.into_any_element());
            }
            _ => {}
        }
        if let Panel::PrintConfirm { prepared, .. } = &dialog.panel
            && (prepared.omitted > 0 || !prepared.warnings.is_empty())
        {
            let (title_text, warning) = super::super::export::print_warning_copy(prepared, cx);
            modal = modal.child(
                div()
                    .id("print-warning")
                    .role(Role::Alert)
                    .aria_label(SharedString::from(format!("{title_text}: {warning}")))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_color(theme.warning)
                    .whitespace_normal()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title_text),
                    )
                    .child(warning),
            );
        }
        if matches!(dialog.panel, Panel::Updates) {
            // Reserve two lines so a check result does not move its own button.
            let mut status_box = div()
                .flex()
                .flex_col()
                .gap_2()
                .min_h(px(48. * scale))
                .children(update_message("update-dialog-status", theme, cx));
            if let Some(percent) = update::progress(cx) {
                let fill = match percent {
                    Some(p) => gpui::relative((f32::from(p) / 100.0).clamp(0.0, 1.0)),
                    None => gpui::relative(0.35),
                };
                status_box = status_box.child(
                    div()
                        .id("update-dialog-progress")
                        .role(Role::Status)
                        .aria_label(text(cx, "settings.updates"))
                        .w_full()
                        .h(px(6. * scale))
                        .rounded_full()
                        .bg(theme.border)
                        .overflow_hidden()
                        .child(div().h_full().w(fill).bg(theme.primary)),
                );
            }
            modal = modal.child(status_box);
        }
        // A list of choices (Updates, the print queues): rows the keys walk, inside the dialog.
        let mut list = div()
            .id("commands")
            .role(Role::Group)
            .flex()
            .flex_col()
            .min_h_0()
            .track_scroll(&dialog.scroll);
        for (index, (label, value)) in rows.into_iter().enumerate() {
            let selected = index == dialog.selected;
            let disabled = matches!(dialog.panel, Panel::Updates)
                && update::Command::ALL
                    .get(index)
                    .is_some_and(|command| !command.enabled(cx));
            let row = div()
                .id(("choice", index))
                .role(Role::Button)
                .aria_label(SharedString::from(format!("{label} {value}")))
                .aria_selected(selected)
                .when(disabled, |s| {
                    s.opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        .aria_description(text(cx, "scanCleanup.settingsBadges.values.disabled"))
                })
                .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                .flex()
                .flex_none()
                .justify_between()
                .items_center()
                .rounded_md()
                .px_2()
                .py_2()
                .gap_3()
                .when(!disabled, |s| {
                    s.cursor_pointer().hover(move |s| s.bg(theme.selected))
                })
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .child(div().min_w_0().whitespace_normal().child(label))
                .child(
                    div()
                        .text_color(theme.primary)
                        .min_w_0()
                        .whitespace_normal()
                        .child(value),
                )
                .when(!disabled, |s| {
                    s.on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.activate_row(index, 1, window, cx)
                    }))
                })
                .when(!disabled && window.is_a11y_active(), |s| {
                    // GPUI's default Click hits the centre of the row,
                    // which may be outside this scrollable dialog.
                    let focus = dialog.focus.clone();
                    let activate = cx.listener(move |viewer, _: &(), window, cx| {
                        if focus.is_focused(window) {
                            viewer.activate_row(index, 1, window, cx);
                        }
                    });
                    s.on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
                        activate(&(), window, cx)
                    })
                });
            list = list.child(row);
        }
        Some(modal.child(list).into_any_element())
    }
    pub(super) fn confirm_close_copy(
        &self,
        scope: crate::workspace::close::Scope,
        cx: &App,
    ) -> (String, String) {
        let title_key = match scope {
            crate::workspace::close::Scope::Tab => "tabs.confirmCloseDirtyTitle",
            crate::workspace::close::Scope::Window
            | crate::workspace::close::Scope::Quit
            | crate::workspace::close::Scope::UpdateRestart => "tabs.confirmCloseWindowDirtyTitle",
        };
        let mut name = self.title(cx);
        if name.trim().is_empty() {
            name = text(cx, "tabs.newTab");
        }
        let description = text(cx, "tabs.confirmCloseDirtyDescription")
            .replace("{name}", &format!("\u{2068}{name}\u{2069}"));
        (text(cx, title_key), description)
    }
}

/// Returns the on-disk path a recent-file row can reveal in the host file manager.
fn recent_reveal_target(original_path: &str, unavailable: bool) -> Option<std::path::PathBuf> {
    if unavailable {
        return None;
    }
    let path = std::path::PathBuf::from(original_path);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_clusters_collapse_cleanly_from_1920_to_minimum_width() {
        let wide = ToolbarLayout::for_width(1920.0);
        assert!(wide.edges && wide.file && wide.history && wide.nav_history);
        assert!(wide.tasks && wide.interaction && wide.fit && wide.page_edges && wide.zoom_steps);

        // At 1280 px, Fit, Interaction, Tasks, History, File, Edges, Page edges and Zoom steps are inline,
        // while Back/Forward (38em = 1368 px) collapses first, matching Stable's PdfToolbar.vue.
        let standard = ToolbarLayout::for_width(1280.0);
        assert!(standard.edges && standard.file && standard.history && standard.tasks);
        assert!(standard.interaction && standard.fit && standard.page_edges && standard.zoom_steps);
        assert!(!standard.nav_history);

        // At 1024 px (C10 macOS parity reference), Stable keeps First/Last («/») inline (> 520 px)
        // and folds Annotate & Scan & OCR (28.5em = 1026 px) into More tools.
        let w1024 = ToolbarLayout::for_width(1024.0);
        assert!(w1024.page_edges && w1024.edges && w1024.zoom_steps && w1024.file && w1024.history);
        assert!(!w1024.tasks && !w1024.interaction && !w1024.fit && !w1024.nav_history);

        // At minimum width (~480 px), secondary clusters collapse while Page, Zoom display and More stay.
        let min = ToolbarLayout::for_width(480.0);
        assert!(!min.page_edges && !min.edges && !min.zoom_steps && !min.file);
        assert!(!min.history && !min.tasks && !min.interaction && !min.fit && !min.nav_history);

        // Stable collapse order: nav_history (1368) -> fit (1224) -> interaction (1116)
        // -> tasks (1026) -> history (792) -> file (720) -> zoom_steps (612) -> edges (540) -> page_edges (520).
        let w1180 = ToolbarLayout::for_width(1180.0);
        assert!(!w1180.fit && w1180.interaction && w1180.tasks);
        let w1060 = ToolbarLayout::for_width(1060.0);
        assert!(!w1060.interaction && w1060.tasks && w1060.history);
        let w840 = ToolbarLayout::for_width(840.0);
        assert!(!w840.tasks && w840.history && w840.file);

        // Ensure toolbar dropdown labels resolve in the English catalog (never literal keys).
        let strings = crate::shell::catalog::Strings::default();
        assert_eq!(strings.text("mobile.annotate"), "Annotate");
        assert_eq!(strings.text("toolbar.scanAndOcr"), "Scan & OCR");
    }

    #[test]
    fn recent_reveal_target_requires_available_absolute_path() {
        let abs = std::env::temp_dir().join("evb-recent-reveal-sample.pdf");
        let abs_str = abs.to_string_lossy().into_owned();
        assert_eq!(recent_reveal_target(&abs_str, false), Some(abs));
        assert_eq!(recent_reveal_target(&abs_str, true), None);
        assert_eq!(recent_reveal_target("relative/sample.pdf", false), None);
        assert_eq!(recent_reveal_target("", false), None);
    }

    #[test]
    fn start_page_insets_clear_toolbar_and_status_bar() {
        let (top, bottom) = super::super::status_bar::settings_page_vertical_insets(1.0);
        assert_eq!(top, tokens::TOOLBAR_ROW_HEIGHT.round());
        assert_eq!(bottom, tokens::STATUSBAR_HEIGHT.round());
        assert!(
            bottom >= 30.0,
            "Start page must leave bottom clearance for the status bar"
        );
    }

    #[gpui::test]
    fn inline_page_editor_commits_cancels_blurs_and_returns_focus(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-page-basic", cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let width_before = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "page-navigation")
                .map(|(_, b)| f32::from(b.size.width))
        });

        // Open via PageNavigation command: inline field opens with zero modal dialog.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.run_action(
                    Action::Reader(Command::PageNavigation),
                    Origin::Keyboard,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (field, width_editing) = cx.update(|window, cx| {
            let (field, width_editing) = {
                let viewer = view.read(cx);
                assert_eq!(
                    viewer.controls.dialog_kind(),
                    None,
                    "PageNavigation must not open a modal dialog"
                );
                let field = viewer
                    .controls
                    .page_editor_field()
                    .expect("inline page editor should be open")
                    .clone();
                assert_eq!(field.read(cx).text(), "1");
                let width_editing = viewer
                    .buttons
                    .iter()
                    .find(|(id, _)| *id == "page-navigation")
                    .map(|(_, b)| f32::from(b.size.width));
                (field, width_editing)
            };
            let selected = field.update(cx, |f, cx| f.selected_text_range(false, window, cx));
            assert_eq!(
                selected.map(|s| s.range),
                Some(0..1),
                "current page text must be selected on open"
            );
            (field, width_editing)
        });
        assert_eq!(
            width_before, width_editing,
            "inline page editor must not shift toolbar width"
        );

        // Enter commits valid page and returns keyboard focus to the page button.
        cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_text_in_range(None, "2", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitPage), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 2);
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(
                viewer.controls.page_button_focus.is_focused(window),
                "Enter commit must return keyboard focus to the page button"
            );
        });

        // Escape cancels without jumping and returns keyboard focus to the page button.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "1", window, cx));
            window.dispatch_action(Box::new(crate::field::CancelPage), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 2, "Escape must not change page");
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(
                viewer.controls.page_button_focus.is_focused(window),
                "Escape cancel must return keyboard focus to the page button"
            );
        });

        // Blur commits valid page without stealing focus back to the page button.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "1", window, cx));
            let reader_focus = view.read(cx).focus.clone();
            window.focus(&reader_focus, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 1, "blur must commit valid page");
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(
                viewer.focus.is_focused(window),
                "blur commit must keep focus on the newly focused target"
            );
        });

        // Invalid values (non-numeric and out-of-range) go nowhere and close cleanly.
        for invalid in ["abc", "999", ""] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let field = view.read(cx).controls.page_editor_field().unwrap().clone();
                field.update(cx, |f, cx| {
                    f.replace_text_in_range(None, invalid, window, cx)
                });
                window.dispatch_action(Box::new(crate::field::CommitPage), cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.page, 1, "invalid {invalid:?} must not change page");
                assert!(
                    viewer.controls.page_editor_field().is_none(),
                    "invalid {invalid:?} must still close the inline editor"
                );
                assert!(viewer.controls.page_button_focus.is_focused(window));
            });
        }
    }

    #[gpui::test]
    fn inline_page_editor_supports_printed_labels_first_last_resync_and_ime(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-page-labels", cx);
        cx.run_until_parked();

        // Install printed Roman labels ("i", "ii", ...) across all pages.
        let total_pages = cx.read(|cx| view.read(cx).pages().len());
        assert!(total_pages >= 2);
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                if let Some(doc) = &mut viewer.document {
                    doc.labels = crate::page_labels::PageLabels::from_report(
                        serde_json::json!([{"pageIndex": 0, "style": "r", "start": 1}]),
                        total_pages,
                    );
                }
            });
        });

        // Open on page 1 -> prefilled with "i"; typing "ii" + Enter jumps to page 2.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            assert_eq!(field.read(cx).text(), "i");
            field.update(cx, |f, cx| f.replace_text_in_range(None, "ii", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitPage), cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);

        // First / Last close the inline editor.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_page_editor(window, cx);
                assert!(viewer.controls.page_editor_field().is_some());
                viewer.jump_edge(false, cx);
                assert_eq!(viewer.page, 1);
                assert!(
                    viewer.controls.page_editor_field().is_none(),
                    "First must close the inline editor"
                );
                viewer.open_page_editor(window, cx);
                viewer.jump_edge(true, cx);
                assert_eq!(viewer.page, total_pages);
                assert!(
                    viewer.controls.page_editor_field().is_none(),
                    "Last must close the inline editor"
                );
            });
        });

        // External page change while editing resyncs the input text.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.jump(2);
                viewer.open_page_editor(window, cx);
                assert_eq!(
                    viewer.controls.page_editor_field().unwrap().read(cx).text(),
                    "ii"
                );
                viewer.run_action(Action::PreviousPage, Origin::Toolbar, window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| {
                view.read(cx)
                    .controls
                    .page_editor_field()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_owned()
            }),
            "i",
            "page change while editing must resync input value"
        );

        // Active IME composition is never broken by a blur commit.
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "あ", None, window, cx);
            });
            assert!(field.read(cx).is_composing());
            view.update(cx, |viewer, cx| viewer.blur_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let field = view
                .read(cx)
                .controls
                .page_editor_field()
                .expect("blur during IME composition must not close the editor");
            assert!(
                field.read(cx).is_composing(),
                "IME composition must survive blur without premature commit"
            );
        });
    }

    /// Fullscreen has no toolbar, so its page and zoom fields do not open there.
    #[gpui::test]
    fn fullscreen_opens_no_page_or_zoom_field(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("zen-fields", cx);
        cx.run_until_parked();
        for fullscreen in [true, false] {
            cx.update(|window, _| window.toggle_fullscreen());
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert_eq!(window.is_fullscreen(), fullscreen);
                view.update(cx, |viewer, cx| {
                    viewer.open_page_editor(window, cx);
                    assert_eq!(viewer.controls.page_editor_field().is_none(), fullscreen);
                    viewer.open_zoom_popover(window, cx);
                    assert_eq!(viewer.controls.zoom_popover_field().is_none(), fullscreen);
                });
            });
        }
    }

    #[gpui::test]
    fn zoom_popover_custom_input_applies_clamps_resets_and_escapes(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-popover-custom", cx);
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();

        // Opens with current zoom % selected.
        let field = cx.update(|window, cx| {
            let viewer = view.read(cx);
            let field = viewer
                .controls
                .zoom_popover_field()
                .expect("zoom popover should be open")
                .clone();
            let expected = viewer.zoom_percent_text();
            assert_eq!(field.read(cx).text(), expected);
            let selected = field.update(cx, |f, cx| f.selected_text_range(false, window, cx));
            assert_eq!(selected.map(|s| s.range), Some(0..expected.len()));
            field
        });

        // Valid custom percentage applies manual zoom and closes popover.
        cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_text_in_range(None, "175", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!((viewer.scale(viewer.viewport) - 1.75).abs() < 0.01);
            assert!(viewer.controls.zoom_button_focus.is_focused(window));
        });

        // Out-of-range percentage clamps cleanly to ZOOM.MAX (1000%).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "5000", window, cx)
            });
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        assert!((cx.read(|cx| view.read(cx).scale(view.read(cx).viewport)) - 10.0).abs() < 0.01);

        // Invalid custom zoom resets text to current effective zoom and stays open; Escape closes.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "abc", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            let field = viewer
                .controls
                .zoom_popover_field()
                .expect("invalid custom zoom keeps popover open with reset value");
            assert_eq!(field.read(cx).text(), "1000");
            window.dispatch_action(Box::new(crate::field::CancelZoom), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!(viewer.controls.zoom_button_focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn confirm_close_names_the_document_across_tab_window_and_quit_scopes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::close::Scope;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("confirm-close-name", cx);
        let expected_name = cx.read(|cx| view.read(cx).title(cx));
        assert!(!expected_name.is_empty());

        cx.read(|cx| {
            let viewer = view.read(cx);
            let (tab_title, tab_desc) = viewer.confirm_close_copy(Scope::Tab, cx);
            assert_eq!(
                tab_title,
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("tabs.confirmCloseDirtyTitle"),
                "single-tab close must ask about closing the tab, not the window"
            );
            assert!(
                tab_desc.contains(&expected_name),
                "tab close prompt must name {expected_name:?}: {tab_desc:?}"
            );

            for scope in [Scope::Window, Scope::Quit, Scope::UpdateRestart] {
                let (win_title, win_desc) = viewer.confirm_close_copy(scope, cx);
                assert_eq!(
                    win_title,
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("tabs.confirmCloseWindowDirtyTitle"),
                );
                assert!(
                    win_desc.contains(&expected_name),
                    "scope {scope:?} close prompt must name {expected_name:?} so multi-file quit prompts are distinguishable: {win_desc:?}"
                );
            }
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn update_toasts_match_stable_actions_tones_and_never_overlap_modal(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::update::{
            Command as UpdateCommand, Origin as UpdateOrigin, StateSummary, UpdateToastKind,
            test_support,
        };

        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            test_support::install_mock(StateSummary::Idle, cx);

            // 1. UpToDate: Success tone, Default lifetime, ZERO actions (never "show-updates").
            test_support::emit_toast(
                UpdateToastKind::UpToDate {
                    version: evb_updater::APP_VERSION.to_owned(),
                },
                cx,
            );
            let up_to_date = Viewer::update_toast(false, cx).expect("up-to-date toast");
            assert_eq!(up_to_date.tone, ToastTone::Success);
            assert_eq!(up_to_date.lifetime, ToastLifetime::Default);
            assert!(
                up_to_date.actions.is_empty(),
                "up-to-date toast must carry no action buttons"
            );
            assert!(
                Viewer::update_toast(true, cx).is_none(),
                "toast must never sit above an open Updates modal"
            );

            // 2. OfferAvailable: Persistent Info toast with primary Download action only.
            test_support::set_state(
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::OfferAvailable {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let offer = Viewer::update_toast(false, cx).expect("offer toast");
            assert_eq!(offer.tone, ToastTone::Info);
            assert_eq!(offer.lifetime, ToastLifetime::Persistent);
            assert_eq!(offer.actions.len(), 1);
            assert_eq!(offer.actions[0].id.as_ref(), "download-update");
            assert!(offer.actions[0].primary);
            assert!(Viewer::update_toast(true, cx).is_none());

            // Opening Panel::Updates retires the offer toast so closing it does not revive it.
            assert!(viewer.open_updates_dialog(window, cx));
            assert!(viewer.updates_dialog_open());
            assert_eq!(update::toast(cx), None);
            viewer.close_updates_dialog(window, cx);
            assert!(!viewer.updates_dialog_open());
            assert!(Viewer::update_toast(false, cx).is_none());

            // Clicking Download action triggers Command::Download.
            test_support::emit_toast(
                UpdateToastKind::OfferAvailable {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let offer = Viewer::update_toast(false, cx).expect("offer toast");
            (offer.actions[0].on_click)(window, cx);
            assert_eq!(test_support::performed(cx), vec![UpdateCommand::Download]);

            // 3. ReadyToInstall: Info toast with primary Install action only.
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::ReadyToInstall {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let ready = Viewer::update_toast(false, cx).expect("ready toast");
            assert_eq!(ready.tone, ToastTone::Info);
            assert_eq!(ready.lifetime, ToastLifetime::Default);
            assert_eq!(ready.actions.len(), 1);
            assert_eq!(ready.actions[0].id.as_ref(), "install-update");
            assert!(ready.actions[0].primary);
            (ready.actions[0].on_click)(window, cx);
            assert_eq!(
                test_support::performed(cx),
                vec![UpdateCommand::Download, UpdateCommand::Install]
            );

            // 4. Applied: Success toast, ZERO actions.
            test_support::emit_toast(
                UpdateToastKind::Applied {
                    version: evb_updater::APP_VERSION.to_owned(),
                },
                cx,
            );
            let applied = Viewer::update_toast(false, cx).expect("applied toast");
            assert_eq!(applied.tone, ToastTone::Success);
            assert!(applied.actions.is_empty());

            // 5. RestartHeld: Persistent Warning toast, ZERO actions; dismiss cancels hold.
            test_support::set_state(
                StateSummary::Held {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::RestartHeld {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let held_toast = Viewer::update_toast(false, cx).expect("held toast");
            assert_eq!(held_toast.tone, ToastTone::Warning);
            assert_eq!(held_toast.lifetime, ToastLifetime::Persistent);
            assert!(held_toast.actions.is_empty());
            (held_toast.on_dismiss.expect("on_dismiss"))(window, cx);
            assert!(!update::held(cx));
            assert_eq!(
                test_support::summary(cx),
                StateSummary::Ready {
                    version: "0.1.638".into(),
                }
            );

            // 6. Errors: Failure lifetime, details + copy, Retry ONLY when retry_download is true.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.checkFailed",
                    version: None,
                    retry_download: false,
                },
                cx,
            );
            let check_err = Viewer::update_toast(false, cx).expect("check error toast");
            assert_eq!(check_err.tone, ToastTone::Error);
            assert_eq!(check_err.lifetime, ToastLifetime::Failure);
            assert!(check_err.details.is_some());
            assert!(check_err.copy_text.is_some());
            assert!(check_err.actions.is_empty());

            test_support::set_state(
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::simulate_event(
                evb_desktop::updates::Event::Refused(evb_updater::Refusal::Unavailable(
                    "drop".into(),
                )),
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                UpdateOrigin::Manual,
                true,
                false,
                false,
                cx,
            );
            let dl_err = Viewer::update_toast(false, cx).expect("download error toast");
            assert_eq!(dl_err.tone, ToastTone::Error);
            assert_eq!(dl_err.actions.len(), 1);
            assert_eq!(dl_err.actions[0].id.as_ref(), "retry-update-download");
            assert!(!dl_err.actions[0].primary);

            // 7. Settings Updates section renders cleanly across states with inline controls.
            viewer.open_settings_page(window, cx);
            assert!(viewer.overlay(window, cx).is_some());
            test_support::set_state(StateSummary::Checking, cx);
            assert!(viewer.overlay(window, cx).is_some());
            test_support::set_state(
                StateSummary::Downloading {
                    version: "0.1.638".into(),
                    percent: 55,
                },
                cx,
            );
            assert!(viewer.overlay(window, cx).is_some());
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.1.638".into(),
                },
                cx,
            );
            assert!(viewer.overlay(window, cx).is_some());
        });
    }

    #[gpui::test]
    fn failed_open_toast_with_retained_unsaved_output_has_only_one_primary_button(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("one-primary", cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (doc, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .highlight(
                        0,
                        doc.pages[0],
                        &[[20., 180., 100., 180., 20., 166., 100., 166.]],
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.options.file = Some(dir.join("editable.pdf"));
                viewer.document = None;
                viewer.status = Status::Failed("failed to open".into());
                let toasts = viewer.notice_toasts("tab-1", &cx.entity(), cx);
                let toast = toasts
                    .iter()
                    .find(|t| t.id.as_ref() == "viewer-open-tab-1")
                    .expect("failed open toast present");
                let ids: Vec<&str> = toast.actions.iter().map(|a| a.id.as_ref()).collect();
                assert_eq!(ids, vec!["save-output", "retry-open"]);
                let primaries: Vec<&str> = toast
                    .actions
                    .iter()
                    .filter(|a| a.primary)
                    .map(|a| a.id.as_ref())
                    .collect();
                assert_eq!(
                    primaries,
                    vec!["save-output"],
                    "retained unsaved output toast must have only Save As as primary button"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

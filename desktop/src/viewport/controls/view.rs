//! The command snapshot is shared by buttons, the compact menu and the
//! keyboard. Labels and enabled states are projected on every render.
use super::{Action, Command, Origin, Panel, Settings, Status, Viewer, application};
use crate::application::update;
use crate::shell::{
    commands::Focus,
    icons, reveal, status,
    theme::{KeyboardControl, Theme},
};
use crate::ui::tokens;
use crate::workspace::{recent::Entry, session};
use gpui::{
    AnyElement, App, ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, Render, Role,
    SharedString, Window, div, prelude::*, px, svg,
};

struct Tip(String, Theme);

fn update_message(id: &'static str, theme: Theme, cx: &App) -> Option<gpui::Stateful<gpui::Div>> {
    let (message, error, percent) = update::notice(cx)?;
    let row = match percent {
        Some(value) => status::progress(id, message.clone(), Some((value.into(), 100.))),
        None => status::outcome(id, message.clone(), error),
    };
    Some(
        row.text_color(if error { theme.warning } else { theme.text })
            .whitespace_normal()
            .child(message),
    )
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(self.1.border)
            .bg(self.1.overlay)
            .text_color(self.1.text)
            .text_sm()
            .child(self.0.clone())
    }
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
/// breakpoints so Page, Zoom and More tools stay visible at minimum width
/// while secondary clusters collapse progressively into `More tools`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToolbarLayout {
    edges: bool,
    file: bool,
    history: bool,
    tasks: bool,
    nav_history: bool,
    interaction: bool,
    fit: bool,
    page_edges: bool,
}

impl ToolbarLayout {
    fn for_width(width: f32) -> Self {
        Self {
            edges: width >= 540.0,
            file: width >= 720.0,
            history: width >= 792.0,
            tasks: width >= 900.0,
            interaction: width >= 1040.0,
            nav_history: width >= 1140.0,
            fit: width >= 1220.0,
            page_edges: width >= 1360.0,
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

fn segmented_divider(theme: Theme, scale: f32) -> gpui::Div {
    div()
        .flex_none()
        .w(px(1.0))
        .h(px(20.0 * scale))
        .bg(theme.border.opacity(0.75))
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
        let tip = if shortcut.is_empty() {
            label.clone()
        } else {
            format!("{label}  {shortcut}")
        };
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
            .aria_keyshortcuts(shortcut)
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
            button = button.child(label);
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
        let diag = diagnostic_id(action);
        track_button(
            button.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), theme)).into()),
            diag,
            cx,
        )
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
            primary.tooltip(move |_, cx| cx.new(|_| Tip(save_tip.clone(), theme)).into()),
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
                        window,
                        cx,
                    );
                }));
        }
        let trigger =
            trigger.tooltip(move |_, cx| cx.new(|_| Tip(options_label.clone(), theme)).into());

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
            .tooltip(move |_, cx| cx.new(|_| Tip(label.clone(), theme)).into())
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
        let field_width = if self.document.as_ref().is_some_and(|d| d.labels.present()) {
            124.0
        } else {
            (34.0 + 14.0 * count.to_string().len() as f32).max(62.0)
        };
        let label = text(cx, page_action.descriptor().1);
        let shortcut = page_action.hint();
        let tip = if shortcut.is_empty() {
            format!("{label}\n{value}")
        } else {
            format!("{label}  {shortcut}\n{value}")
        };
        let mut display = div()
            .id("page-navigation")
            .role(Role::Button)
            .aria_label(label)
            .aria_keyshortcuts(shortcut)
            .aria_description(value.clone())
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .h(px(control_h))
            .w(px(field_width * scale))
            .px(px(6.0 * scale))
            .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
            .text_color(theme.text)
            .when(!page_state.enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .child(value),
            );
        if page_state.enabled {
            display = display
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.hover))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.dispatch(page_action, Origin::Toolbar, page_state.target, window, cx);
                }));
        }
        let display = track_button(
            display.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), theme)).into()),
            "page-navigation",
            cx,
        );

        div()
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(tokens::TOOLBAR_SEGMENTED_RADIUS))
            .border_1()
            .border_color(theme.border)
            .when(show_edges, |group| {
                group
                    .child(self.edge_page_button(false, focus, cx))
                    .child(segmented_divider(theme, scale))
            })
            .child(self.icon_control(Action::PreviousPage, Some("ph:caret-left"), true, focus, cx))
            .child(segmented_divider(theme, scale))
            .child(display)
            .child(segmented_divider(theme, scale))
            .child(self.icon_control(Action::NextPage, Some("ph:caret-right"), true, focus, cx))
            .when(show_edges, |group| {
                group
                    .child(segmented_divider(theme, scale))
                    .child(self.edge_page_button(true, focus, cx))
            })
            .into_any_element()
    }

    fn zoom_control_group(&self, focus: Focus, cx: &mut Context<Self>) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let enabled = focus.document.is_some();
        let label = text(cx, "zoom.actualSize");
        let tip = format!("{}  {}", text(cx, "zoom.zoomIn"), self.zoom_label());
        let ink = theme.text;
        let mut display = div()
            .id("zoom-label")
            .role(Role::Button)
            .aria_label(label)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(3.0 * scale))
            .min_w(px(60.0 * scale))
            .h(px(control_h))
            .px(px(6.0 * scale))
            .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
            .text_color(ink)
            .child(self.zoom_label())
            .when_some(icons::svg("ph:caret-down"), |el, data| {
                el.child(
                    svg()
                        .data(data)
                        .size(px(11.0 * scale))
                        .text_color(theme.muted),
                )
            })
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
                    viewer.open_command_menu(
                        &[
                            Action::Reader(Command::ActualSize),
                            Action::Reader(Command::FitWidth),
                            Action::Reader(Command::FitHeight),
                            Action::ZoomToArea,
                            Action::Reader(Command::ContinuousScroll),
                            Action::ViewModeSingle,
                            Action::ViewModeFacing,
                            Action::ViewModeFacingFirstSingle,
                            Action::RotateLeft,
                            Action::RotateRight,
                        ],
                        window,
                        cx,
                    );
                }));
        }
        let display = track_button(
            display.tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), theme)).into()),
            "actual-size",
            cx,
        );

        div()
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(tokens::TOOLBAR_SEGMENTED_RADIUS))
            .border_1()
            .border_color(theme.border)
            .child(self.icon_control(Action::ZoomOut, Some("ph:minus"), true, focus, cx))
            .child(segmented_divider(theme, scale))
            .child(display)
            .child(segmented_divider(theme, scale))
            .child(self.icon_control(
                Action::Reader(Command::Zoom),
                Some("ph:plus"),
                true,
                focus,
                cx,
            ))
            .into_any_element()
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
            let actions = trigger.actions;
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
                    viewer.open_command_menu(actions, window, cx);
                }));
        }
        track_button(
            btn.tooltip(move |_, cx| cx.new(|_| Tip(label.clone(), theme)).into()),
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
        const ANNOTATE_MENU: &[Action] = &[
            Edit,
            Reader(QuickNote),
            Highlight,
            Underline,
            StrikeOut,
            Squiggly,
            TextBox,
            Draw,
            Rectangle,
            Circle,
            Line,
            Arrow,
            Image,
            PasteImage,
            PenTabletMode,
        ];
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
            bar.child(
                div()
                    .id("title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(text(cx, "app.title")),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                    .child(self.control(Reader(OpenFile), focus, cx))
                    .when(focus.assistant_enabled, |row| {
                        row.child(self.control(ToggleAssistant, focus, cx))
                    })
                    .child(self.control(Reader(Settings), focus, cx))
                    .child(self.icon_control(Menu, Some("ph:dots-three"), false, focus, cx)),
            )
        } else {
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
            if layout.history && Reader(Undo).state(focus).visible {
                left = left.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                        .child(self.control(Reader(Undo), focus, cx))
                        .child(self.control(Reader(Redo), focus, cx)),
                );
            }

            let mut center = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            if layout.nav_history {
                center = center.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .rounded(px(tokens::TOOLBAR_SEGMENTED_RADIUS))
                        .border_1()
                        .border_color(theme.border)
                        .child(self.icon_control(Reader(NavigateBack), None, true, focus, cx))
                        .child(segmented_divider(theme, scale))
                        .child(self.icon_control(Reader(NavigateForward), None, true, focus, cx)),
                );
            }

            center = center
                .child(self.page_control_group(layout.page_edges, focus, cx))
                .child(self.zoom_control_group(focus, cx));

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
                                        actions: ANNOTATE_MENU,
                                    },
                                    focus.tool.is_some(),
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

    /// The current page's text status over the top of the pages, when no other notice shows.
    pub(in crate::viewport) fn text_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let document = self.document.as_ref()?;
        if self.controls.error.is_some()
            || matches!(self.status, Status::Failed(_) | Status::Opening)
            || self.health.problem.is_some()
            || application::pending(cx) != 0
            || self.controls.picker
            || document.source.unavailable(self.page)
        {
            return None;
        }
        let status = document.text.status(self.page);
        if status.is_empty() {
            return None;
        }
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        Some(
            div()
                .absolute()
                .top_2()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("document-status")
                        .role(Role::Status)
                        .aria_label(status)
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(theme.overlay)
                        .border_1()
                        .border_color(theme.border)
                        .text_sm()
                        .text_color(theme.muted)
                        .child(status),
                )
                .into_any_element(),
        )
    }

    /// A queued path has no tab yet. Keep the same marker over its page
    /// until the canvas has actually painted, without resizing the viewport.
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
            } else if matches!(self.status, Status::Presenting) && self.health.problem.is_none() {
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
        let theme = Theme::new(active.dark);
        let mut body = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .text_sm()
            .text_color(theme.text)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_ellipsis_middle()
                    .child(label.clone()),
            );
        if pending != 0 {
            let cancel = text(cx, "common.cancel");
            body = body.child(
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
                .px_3()
                .child(
                    div()
                        .id("opening-document")
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.overlay)
                        .child(body)
                        .child(
                            div()
                                .id("opening-progress")
                                .role(Role::ProgressIndicator)
                                .aria_label(label)
                                .h(px(3.))
                                .bg(theme.primary),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(in crate::viewport) fn notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let problem = self.health.problem.clone();
        let recovery = self
            .shared()
            .and_then(|doc| doc.read(cx).recovery_failure());
        let failure = self.controls.error.is_some()
            || matches!(self.status, Status::Failed(_))
            || problem.is_some()
            || recovery.is_some();
        let mut retry = None;
        let label = if let Some((key, path)) = &self.controls.error {
            if !key.starts_with("errors.recent.") {
                retry = path.clone().filter(|p| p.is_absolute());
            }
            let file = path
                .as_ref()
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            let message = text(cx, key);
            if message.contains("{name}") {
                message.replace("{name}", &format!("\u{2068}{file}\u{2069}"))
            } else if file.is_empty() {
                message
            } else {
                format!("{message}  \u{2068}{file}\u{2069}")
            }
        } else if let Status::Failed(error) = &self.status {
            retry = self.options.file.clone();
            format!("{}  {error}", text(cx, "errors.file.open"))
        } else if self.controls.picker {
            text(cx, "emptyState.openingDocument")
        } else if let Some(problem) = &problem {
            // G08: the page could not be displayed, with why.
            format!(
                "{}  {}  ·  {}  ({})",
                text(cx, "annotations.page"),
                problem.page,
                text(cx, "common.pageRenderFailed"),
                problem.detail
            )
        } else if let Some(message) = recovery {
            let title = text(cx, "errors.workspace.recoveryProtectionTitle");
            let detail = text(cx, "errors.workspace.recoveryProtectionDescription")
                .replace("{fileName}", &self.title(cx))
                .replace("{message}", message);
            format!("{title}. {detail}")
        } else if let Some(document) = &self.document {
            if document.source.unavailable(self.page) {
                format!(
                    "{}  {}  ·  {}",
                    text(cx, "annotations.page"),
                    self.page,
                    text(cx, "common.pageRenderFailed")
                )
            } else {
                // The page's text status floats over the pages (`text_status`): a line that comes and
                // goes with each page read must not move them.
                return None;
            }
        } else {
            return None;
        };
        let mut row = div()
            .flex()
            .flex_none()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .bg(theme.overlay)
            .text_sm()
            .text_color(if failure { theme.warning } else { theme.muted })
            .child(
                div()
                    .id("document-status")
                    .role(if failure { Role::Alert } else { Role::Status })
                    .aria_label(label.clone())
                    .flex_1()
                    .min_w_0()
                    .max_h(px(92.))
                    .overflow_y_scroll()
                    .whitespace_normal()
                    .child(label),
            );
        if problem.is_some() {
            row = row.child(
                div()
                    .id("retry-render")
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(text(cx, "common.retry"))
                    .cursor_pointer()
                    .text_color(theme.primary)
                    .child(text(cx, "common.retry"))
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| viewer.retry_render(cx))),
            );
        }
        if let Some(path) = retry {
            if self.controls.error.is_none() && self.retained_output() && self.unsaved(cx) {
                let action = Action::Reader(Command::SaveAs);
                let label = text(cx, action.descriptor().1);
                row = row.child(
                    div()
                        .id("save-output")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(label.clone())
                        .aria_keyshortcuts(action.hint())
                        .cursor_pointer()
                        .text_color(theme.primary)
                        .child(label)
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                            viewer.dispatch(action, Origin::Toolbar, None, window, cx);
                        })),
                );
            }
            row = row.child(
                div()
                    .id("retry-open")
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(text(cx, "common.retry"))
                    .cursor_pointer()
                    .text_color(theme.primary)
                    .child(text(cx, "common.retry"))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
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
                    })),
            );
        }
        if failure {
            let dismiss = text(cx, "common.dismiss");
            row = row.child(
                div()
                    .id("dismiss-open")
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(dismiss.clone())
                    .cursor_pointer()
                    .child(dismiss)
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        viewer.clear_error(cx);
                    })),
            );
        }
        Some(row.into_any_element())
    }

    pub(in crate::viewport) fn update_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        let message = update_message("update-status", theme, cx)?;
        let mut bar = div()
            .flex()
            .flex_none()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .bg(theme.overlay)
            .text_sm()
            .text_color(theme.primary)
            .child(message.flex_1().min_w_0());
        if update::supported(cx) {
            bar = bar.child(
                div()
                    .id("show-updates")
                    .role(Role::Button)
                    .aria_label(text(cx, "settings.updates"))
                    .keyboard_control(theme)
                    .cursor_pointer()
                    .child(text(cx, "settings.updates"))
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        if viewer.controls.dialog.is_none() {
                            viewer.show_panel(Panel::Updates, window, cx);
                        }
                    })),
            );
        }
        Some(
            bar.child(
                div()
                    .id("dismiss-update")
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .cursor_pointer()
                    .aria_label(text(cx, "common.dismiss"))
                    .child("×")
                    .on_click(|_, _, cx| update::dismiss(cx)),
            )
            .into_any_element(),
        )
    }

    fn start_recent(&mut self, theme: Theme, scale: f32, cx: &mut Context<Self>) -> AnyElement {
        let search = self
            .controls
            .recent_search
            .get_or_insert_with(|| cx.new(|cx| crate::field::Field::search("", cx)))
            .clone();
        let query = search.read(cx).text().to_owned();
        let entries = session::recent_entries(cx);
        let load_failed = session::recent_load_failed(cx);
        let filtered = crate::workspace::recent::filter_entries(entries, &query);
        let strings = &cx.global::<Settings>().active.strings;
        let now_ms = crate::workspace::recent::current_time_ms();

        let title = text(cx, "emptyState.recentFiles");
        let clear = text(cx, "emptyState.clearHistory");
        let search_label = text(cx, "emptyState.searchRecentFiles");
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
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("recent-search-wrap")
                            .aria_label(search_label)
                            .w(px(200. * scale))
                            .child(search),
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
                    .tooltip(move |_, cx| cx.new(|_| Tip(reveal_tip.clone(), theme)).into())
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
                    .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), theme)).into())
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
                .min_h_0()
                .child(list)
                .child(
                    div()
                        .flex()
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
            .flex()
            .flex_col()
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
                return Some(self.settings_page_element(page, theme, scale, cx));
            }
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
            let label = text(cx, action.descriptor().1);
            let settings_label = text(cx, "toolbar.settings");
            let combine_label = text(cx, "menu.combineFiles");
            let whiteboard_label = text(cx, "menu.newWhiteboard");
            let recent = self.start_recent(theme, scale, cx);
            return Some(
                div()
                    .absolute()
                    .inset_0()
                    .top(px(76.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .w_full()
                            .max_w(px(680. * scale))
                            .max_h_full()
                            .p_4()
                            .items_center()
                            .text_color(theme.muted)
                            .child(div().text_lg().child(text(cx, "status.noFileOpen")))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("open-document")
                                            .role(Role::Button)
                                            .keyboard_control(theme)
                                            .aria_label(label.clone())
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .rounded_lg()
                                            .px_4()
                                            .py_2()
                                            .bg(theme.primary)
                                            .text_color(theme.chrome)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.9))
                                            .child(label)
                                            .child(action.hint())
                                            .on_click(cx.listener(
                                                move |viewer, _: &ClickEvent, window, cx| {
                                                    viewer.dispatch(
                                                        action,
                                                        Origin::Toolbar,
                                                        None,
                                                        window,
                                                        cx,
                                                    )
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("start-combine")
                                            .role(Role::Button)
                                            .keyboard_control(theme)
                                            .aria_label(combine_label.clone())
                                            .rounded_lg()
                                            .px_3()
                                            .py_2()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.overlay)
                                            .text_color(theme.text)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(theme.selected))
                                            .child(combine_label)
                                            .on_click(cx.listener(
                                                |viewer, _: &ClickEvent, window, cx| {
                                                    viewer.dispatch(
                                                        Action::CombineFiles,
                                                        Origin::Toolbar,
                                                        None,
                                                        window,
                                                        cx,
                                                    )
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("start-whiteboard")
                                            .role(Role::Button)
                                            .keyboard_control(theme)
                                            .aria_label(whiteboard_label.clone())
                                            .rounded_lg()
                                            .px_3()
                                            .py_2()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.overlay)
                                            .text_color(theme.text)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(theme.selected))
                                            .child(whiteboard_label)
                                            .on_click(cx.listener(
                                                |viewer, _: &ClickEvent, window, cx| {
                                                    viewer.dispatch(
                                                        Action::NewWhiteboard,
                                                        Origin::Toolbar,
                                                        None,
                                                        window,
                                                        cx,
                                                    )
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("start-settings")
                                            .role(Role::Button)
                                            .keyboard_control(theme)
                                            .aria_label(settings_label.clone())
                                            .rounded_lg()
                                            .px_3()
                                            .py_2()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.overlay)
                                            .text_color(theme.text)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(theme.selected))
                                            .child(settings_label)
                                            .on_click(cx.listener(
                                                |viewer, _: &ClickEvent, window, cx| {
                                                    viewer.open_settings_page(window, cx);
                                                },
                                            )),
                                    ),
                            )
                            .child(recent),
                    )
                    .into_any_element(),
            );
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
        if let Panel::Combine(combine) = &dialog.panel {
            let sheet = self.combine_sheet(combine, cx);
            return Some(self.sheet_overlay(dialog, sheet, window, cx));
        }
        if let Panel::Optimize(optimize) = &dialog.panel {
            let sheet = self.optimize_sheet(optimize, cx);
            return Some(self.sheet_overlay(dialog, sheet, window, cx));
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
            Panel::Commands { actions, .. } => (
                "toolbar.appMenu",
                actions
                    .iter()
                    .map(|action| (text(cx, action.descriptor().1), action.hint()))
                    .collect(),
            ),
            Panel::Choices { rows, .. } => (
                "",
                rows.iter()
                    .map(|row| (row.clone(), String::new()))
                    .collect(),
            ),
            Panel::Recent(entries) => {
                let mut rows = entries
                    .iter()
                    .map(|entry| (recent_name(entry, cx), entry.location(entries)))
                    .collect::<Vec<_>>();
                rows.push((text(cx, "emptyState.clearHistory"), String::new()));
                ("menu.openRecent", rows)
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
                    rows.extend(
                        queues
                            .iter()
                            .map(|queue| (text(cx, "print.title"), queue.clone())),
                    );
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
            Panel::Page(_) => ("annotations.page", vec![]),
            Panel::Ocr(_)
            | Panel::Crop(_)
            | Panel::Numbering(_)
            | Panel::Output(_)
            | Panel::Password(_)
            | Panel::Unprotected(_)
            | Panel::Combine(_)
            | Panel::Optimize(_) => {
                unreachable!("rendered above")
            }
        };
        let title = match &dialog.panel {
            Panel::Choices { title, .. } => title.clone(),
            _ => text(cx, title),
        };
        let mut panel = div()
            .id(&dialog.focus)
            .role(Role::Dialog)
            .aria_label(title.clone())
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.overlay)
            .shadow_lg()
            .gap_2()
            .p_3()
            .text_size(px(14. * scale))
            .w(px(
                (440. * scale).min(f32::from(window.viewport_size().width) - 24.)
            ))
            .max_h(window.viewport_size().height - px(24.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                // A long title wraps inside the panel; the close control keeps its place (M24).
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .on_children_prepainted({
                        let entity = cx.entity();
                        move |bounds, _, cx| {
                            entity.update(cx, |viewer, _| {
                                for (name, bounds) in
                                    ["dialog-title", "dialog-close"].into_iter().zip(bounds)
                                {
                                    viewer.sidebar_bounds.insert(name, bounds);
                                }
                            });
                        }
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_lg()
                            .child(title),
                    )
                    .child(
                        div()
                            .id("dialog-close")
                            .role(Role::Button)
                            .aria_label(text(cx, "common.close"))
                            .flex_none()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.selected))
                            .child("×")
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.dismiss(window, cx)
                            })),
                    ),
            );
        if let Panel::PrintConfirm { prepared, .. } = &dialog.panel
            && prepared.omitted > 0
        {
            let warning = settings.active.strings.count(
                "print.omittedAnnotationsDescription",
                prepared.omitted as usize,
            );
            panel = panel.child(
                div()
                    .id("print-warning")
                    .role(Role::Alert)
                    .aria_label(SharedString::from(warning.clone()))
                    .text_color(theme.warning)
                    .whitespace_normal()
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
            panel = panel.child(status_box);
        }
        if matches!(
            dialog.panel,
            Panel::ConfirmClose { .. } | Panel::ClearRecent
        ) {
            let description = if matches!(dialog.panel, Panel::ClearRecent) {
                "emptyState.clearHistoryConfirmDescription"
            } else {
                "tabs.confirmCloseWindowDirtyDescription"
            };
            panel = panel.child(
                div()
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(text(cx, description)),
            );
        }
        match &dialog.panel {
            Panel::Page(field) => {
                let valid = self.entry_target(field.read(cx)).is_some();
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(field.clone())
                        .child(format!("/ {}", self.pages().len()))
                        .child(
                            div()
                                .id("jump")
                                .role(Role::Button)
                                .aria_label(text(cx, "annotations.page"))
                                .cursor_pointer()
                                .text_color(theme.primary)
                                .when(!valid, |s| s.opacity(0.45))
                                .child("→")
                                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                    viewer.commit_page(window, cx)
                                })),
                        ),
                );
            }
            _ => {
                let mut list = div()
                    .id("commands")
                    .role(Role::Group)
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&dialog.scroll)
                    .track_focus(&dialog.focus);
                for (index, (label, value)) in rows.into_iter().enumerate() {
                    let selected = index == dialog.selected;
                    let disabled = matches!(dialog.panel, Panel::Updates)
                        && update::Command::ALL
                            .get(index)
                            .is_some_and(|command| !command.enabled(cx));
                    let source = match &dialog.panel {
                        Panel::Recent(entries) => {
                            entries.get(index).map(|e| e.original_path.clone())
                        }
                        _ => None,
                    };
                    let row = div()
                        .id(("choice", index))
                        .when_some(source, |row, path| {
                            row.aria_description(path.clone())
                                .tooltip(move |_, cx| cx.new(|_| Tip(path.clone(), theme)).into())
                        })
                        .role(Role::Button)
                        .aria_label(SharedString::from(format!("{label} {value}")))
                        .aria_selected(selected)
                        .when(disabled, |s| {
                            s.opacity(0.45)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                                .aria_description(text(
                                    cx,
                                    "scanCleanup.settingsBadges.values.disabled",
                                ))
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
                panel = panel.child(list);
            }
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.scrim)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        viewer.dismiss(window, cx);
                    }),
                )
                .child(panel)
                // The diagnostic log names the open dialog's bounds (M24 fit checks).
                .on_children_prepainted({
                    let entity = cx.entity();
                    move |bounds, _, cx| {
                        if let Some(panel) = bounds.first().copied() {
                            entity.update(cx, |viewer, _| {
                                viewer.sidebar_bounds.insert("reader-dialog", panel);
                            });
                        }
                    }
                })
                .into_any_element(),
        )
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
        assert!(wide.edges);
        assert!(wide.file);
        assert!(wide.history);
        assert!(wide.nav_history);
        assert!(wide.tasks);
        assert!(wide.interaction);
        assert!(wide.fit);
        assert!(wide.page_edges);

        // At 1280 px, Undo/Redo, Back/Forward, tasks, interaction and fit are all inline,
        // while First/Last double-carets defer until >= 1360 px to keep zero overlap.
        let standard = ToolbarLayout::for_width(1280.0);
        assert!(standard.edges && standard.file && standard.history && standard.nav_history);
        assert!(standard.tasks && standard.interaction && standard.fit);
        assert!(!standard.page_edges);

        // At minimum width (~480 px), secondary clusters collapse while Page, Zoom and More stay.
        let min = ToolbarLayout::for_width(480.0);
        assert!(!min.edges);
        assert!(!min.file);
        assert!(!min.history);
        assert!(!min.nav_history);
        assert!(!min.tasks);
        assert!(!min.interaction);
        assert!(!min.fit);
        assert!(!min.page_edges);

        // Progressive collapse order: page_edges -> fit -> nav_history -> interaction -> tasks -> history -> file -> edges.
        let w1180 = ToolbarLayout::for_width(1180.0);
        assert!(!w1180.fit && w1180.nav_history && w1180.interaction);
        let w1060 = ToolbarLayout::for_width(1060.0);
        assert!(!w1060.nav_history && w1060.interaction && w1060.tasks);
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
}

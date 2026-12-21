//! The command snapshot is shared by buttons, the compact menu and the
//! keyboard. Labels and enabled states are projected on every render.
use super::{Action, Command, Origin, Panel, Settings, Status, Viewer, application};
use crate::application::update;
use crate::shell::{
    commands::Focus,
    icons, status,
    theme::{KeyboardControl, Theme},
};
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

impl Viewer {
    fn control(&self, action: Action, focus: Focus, cx: &mut Context<Self>) -> AnyElement {
        let state = action.state(focus);
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let (id, key, icon) = action.descriptor();
        let label = text(cx, key);
        let shortcut = action.hint();
        let mut tip = if shortcut.is_empty() {
            label.clone()
        } else {
            format!("{label}  {shortcut}")
        };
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
            .rounded_md()
            .min_w(px(30. * scale))
            .h(px(30. * scale))
            .px_1()
            .text_color(theme.primary)
            .when(state.selected, |item| item.bg(theme.selected))
            .when(!state.enabled, |item| {
                item.opacity(0.45)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if action == Action::Reader(Command::PageNavigation) {
            let count = self.pages().len();
            let page = if self.entry.is_empty() {
                self.page_text()
            } else {
                format!("{}▏", self.entry)
            };
            // A printed label also names the ordinal it stands for.
            let ordinal = if self.entry.is_empty() && page != self.page.to_string() {
                format!(" ({})", self.page)
            } else {
                String::new()
            };
            let value = format!("{page}{ordinal} / {count}");
            // Size the slot for the document. Roman numerals, offsets and
            // edits must not move the adjacent zoom controls between pages.
            let width = if self.document.as_ref().is_some_and(|d| d.labels.present()) {
                176.
            } else {
                26. + 18. * count.to_string().len() as f32
            };
            tip.push('\n');
            tip.push_str(&value);
            button = button
                .aria_description(value.clone())
                .w(px(width * scale))
                .flex_shrink(1.)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_ellipsis_middle()
                        .child(value),
                );
        } else if let Some(data) = icons::svg(icon) {
            // GPUI only paints inline SVGs with a color on the SVG itself.
            button = button.child(
                svg()
                    .data(data)
                    .size(px(19. * scale))
                    .text_color(theme.primary),
            );
        } else {
            button = button.child(label);
        }
        if state.enabled {
            button = button
                .keyboard_control(theme)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.dispatch(action, Origin::Toolbar, state.target, window, cx);
                }));
        }
        button
            .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone(), theme)).into())
            .into_any_element()
    }

    pub(in crate::viewport) fn header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use Action::{
            Edit, Menu, NextPage, PreviousPage, Reader, RotateLeft, RotateRight, ZoomOut,
        };
        use Command::*;
        let focus = self.focus_state(window, cx);
        // A split pane owns its toolbar. Its full width includes the sidebar,
        // so neither the window nor the page canvas gives the right measure.
        let pane_width = window.use_state(cx, |window, _| window.viewport_size().width);
        let active = &cx.global::<super::Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let width = f32::from(*pane_width.read(cx)) / scale;
        // Leave room for the full printed label before adding secondary controls.
        let available = if self.document.as_ref().is_some_and(|d| d.labels.present()) {
            width - 100.
        } else {
            width
        };
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .h(px((crate::viewport::TOOLBAR * scale).round()))
            .text_size(px(14. * scale));
        let mut ids = Vec::new();
        let actions = [
            (Reader(OpenFile), 0.),
            (Reader(Save), 550.),
            (PreviousPage, 340.),
            (Reader(PageNavigation), 0.),
            (NextPage, 340.),
            (ZoomOut, 460.),
            (Reader(ActualSize), 460.),
            (Reader(Zoom), 460.),
            (Reader(FitWidth), 630.),
            (Reader(FitHeight), 670.),
            (RotateLeft, 710.),
            (RotateRight, 750.),
            (Reader(ContinuousScroll), 790.),
            (Reader(ViewMode), 830.),
            (Reader(DragMode), 870.),
            (Edit, 520.),
            (Reader(Print), 960.),
            (Reader(CaptureRegion), 1000.),
        ];
        for (action, minimum) in actions {
            if available < minimum || !action.state(focus).visible {
                continue;
            }
            ids.push(diagnostic_id(action));
            if action == Reader(ActualSize) {
                let state = action.state(focus);
                let label = text(cx, action.descriptor().1);
                bar = bar.child(
                    div()
                        .id("zoom-label")
                        .role(Role::Button)
                        .aria_label(label)
                        .min_w(px(45. * scale))
                        .text_center()
                        .rounded_md()
                        .child(self.zoom_label())
                        .when(!state.enabled, |item| {
                            item.opacity(0.45)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        })
                        .when(state.enabled, |button| {
                            button
                                .keyboard_control(theme)
                                .cursor_pointer()
                                .hover(move |s| s.bg(theme.selected))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default()
                                })
                                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                                    viewer.dispatch(
                                        action,
                                        Origin::Toolbar,
                                        state.target,
                                        window,
                                        cx,
                                    )
                                }))
                        }),
                );
            } else {
                bar = bar.child(self.control(action, focus, cx));
            }
        }
        // The document's name, as its tab shows it: a working revision's file is the store's, not
        // the reader's (`r3.pdf` after a page operation or OCR).
        let title = self.title(cx);
        let title = format!("\u{2068}{title}\u{2069}");
        ids.push("");
        bar = bar.child(
            div()
                .id("title")
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme.muted)
                .child(title),
        );
        if focus.dirty || focus.composing {
            ids.push("");
            bar = bar.child(
                div()
                    .id("unsaved")
                    .role(Role::Status)
                    .text_color(theme.warning)
                    .aria_label(text(cx, "tabs.unsavedChanges"))
                    .child("●"),
            );
        }
        for action in [Reader(Fullscreen), Reader(Settings), Menu] {
            ids.push(diagnostic_id(action));
            bar = bar.child(self.control(action, focus, cx));
        }
        let entity = cx.entity();
        let bar = bar.on_children_prepainted(move |bounds, _, cx| {
            entity.update(cx, |viewer, _| {
                viewer.buttons = ids.iter().copied().zip(bounds).collect()
            });
        });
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
            .child(bar.id("reader-toolbar").role(Role::Toolbar))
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
                .child(div().w(px(28. * scale)));

            let remove_label = text(cx, "emptyState.removeFromRecent");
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
                        .role(Role::ProgressBar)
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

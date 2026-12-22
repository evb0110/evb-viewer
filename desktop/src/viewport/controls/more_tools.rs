//! Searchable "More tools" directory sheet (`CompactTaskMenu.vue`,
//! `ToolbarOverflowMenu.vue`), opened from the toolbar's `…` button.
//!
//! Reuses `ui::Dialog`, `ui::SearchField`, and `Viewer::app_menu_entries` so
//! every item has the exact same availability, checked state, shortcut, icon,
//! and execution path (`Viewer::chosen`) as the application menu — no second
//! command list.
use super::{Choice, Dialog, Panel, Viewer, status_bar::format_bytes};
use crate::{
    field::{CancelSearch, CommitSearch, Down, End},
    shell::{settings::Settings, theme::Theme},
    ui::{self, tokens},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, ScrollHandle, SharedString, Subscription, Window, div, prelude::*, px,
    svg,
};
use icu_normalizer::DecomposingNormalizerBorrowed;

/// Stable's floating `CompactTaskMenu` width (`29rem`).
const SHEET_WIDTH: f32 = 464.0;
/// Bounded scrolling body height matching Stable's floating sheet.
const LIST_MAX_HEIGHT: f32 = 440.0;

struct SectionFrame {
    submenu_index: usize,
    label: String,
    saved_selected: usize,
}

#[derive(Clone)]
enum RowTarget {
    Choice(Choice),
    Submenu(usize),
}

enum DisplayRow {
    Heading(String),
    Separator,
    Action {
        id: String,
        label: String,
        icon: Option<&'static str>,
        shortcut: String,
        checked: bool,
        danger: bool,
        disabled: bool,
        target: RowTarget,
    },
}

pub(in crate::viewport) struct MoreToolsDialog {
    entries: Vec<ui::MenuEntry<Choice>>,
    search: Entity<ui::SearchField>,
    _search_sub: Subscription,
    query: String,
    path: Vec<SectionFrame>,
    document_title: Option<String>,
    document_details: Option<String>,
    list_scroll: ScrollHandle,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// Case- and diacritic-insensitive fold matching Stable's `matchUiLabels`.
fn fold_label(input: &str) -> String {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let mut out = String::with_capacity(input.len());
    for ch in nfd.normalize_iter(input.chars()) {
        if !unicode_combining_mark(ch) {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

fn unicode_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

fn tokens_match(tokens: &[String], haystack: &str) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let folded = fold_label(haystack);
    tokens.iter().all(|tok| folded.contains(tok.as_str()))
}

fn collect_leaf_items<'a>(
    entries: &'a [ui::MenuEntry<Choice>],
    out: &mut Vec<&'a ui::MenuItem<Choice>>,
) {
    for entry in entries {
        match entry {
            ui::MenuEntry::Item(item) => out.push(item),
            ui::MenuEntry::Submenu { entries, .. } => collect_leaf_items(entries, out),
            ui::MenuEntry::Separator
            | ui::MenuEntry::Label(_)
            | ui::MenuEntry::LabelWithDot { .. }
            | ui::MenuEntry::ColorSwatches { .. }
            | ui::MenuEntry::BookmarkStyle { .. }
            | ui::MenuEntry::IconBar { .. } => {}
        }
    }
}

fn action_row(item: &ui::MenuItem<Choice>) -> DisplayRow {
    DisplayRow::Action {
        id: format!("cmd:{}", item.value.name()),
        label: item.label.to_string(),
        icon: item.icon,
        shortcut: item.shortcut.to_string(),
        checked: item.checked == Some(true),
        danger: item.danger,
        disabled: item.disabled,
        target: RowTarget::Choice(item.value.clone()),
    }
}

impl MoreToolsDialog {
    fn current_entries(&self) -> &[ui::MenuEntry<Choice>] {
        let mut slice = self.entries.as_slice();
        for frame in &self.path {
            if let Some(ui::MenuEntry::Submenu { entries, .. }) = slice.get(frame.submenu_index) {
                slice = entries.as_slice();
            } else {
                return &[];
            }
        }
        slice
    }

    fn filtering(&self) -> bool {
        self.path.is_empty() && !self.query.trim().is_empty()
    }

    fn title(&self, cx: &App) -> String {
        self.path
            .last()
            .map(|frame| frame.label.clone())
            .unwrap_or_else(|| text(cx, "toolbar.moreTools"))
    }

    fn rows(&self) -> Vec<DisplayRow> {
        if self.filtering() {
            let tokens: Vec<String> = fold_label(&self.query)
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            let mut out = Vec::new();
            let mut root_direct = Vec::new();
            for entry in &self.entries {
                match entry {
                    ui::MenuEntry::Item(item) => {
                        let text = format!("{} {}", item.label, item.shortcut);
                        if tokens_match(&tokens, &text) {
                            root_direct.push(item);
                        }
                    }
                    ui::MenuEntry::Submenu { label, entries, .. } => {
                        let mut leaves = Vec::new();
                        collect_leaf_items(entries, &mut leaves);
                        let mut direct = Vec::new();
                        let mut related = Vec::new();
                        for item in leaves {
                            let item_text = format!("{} {}", item.label, item.shortcut);
                            if tokens_match(&tokens, &item_text) {
                                direct.push(item);
                            } else {
                                let combined = format!("{label} {item_text}");
                                if tokens_match(&tokens, &combined) {
                                    related.push(item);
                                }
                            }
                        }
                        if !direct.is_empty() || !related.is_empty() {
                            if !out.is_empty() {
                                out.push(DisplayRow::Separator);
                            }
                            out.push(DisplayRow::Heading(label.to_string()));
                            for item in direct.into_iter().chain(related) {
                                out.push(action_row(item));
                            }
                        }
                    }
                    ui::MenuEntry::Separator
                    | ui::MenuEntry::Label(_)
                    | ui::MenuEntry::LabelWithDot { .. }
                    | ui::MenuEntry::ColorSwatches { .. }
                    | ui::MenuEntry::BookmarkStyle { .. }
                    | ui::MenuEntry::IconBar { .. } => {}
                }
            }
            if !root_direct.is_empty() {
                if !out.is_empty() {
                    out.push(DisplayRow::Separator);
                }
                for item in root_direct {
                    out.push(action_row(item));
                }
            }
            return out;
        }

        let mut out = Vec::new();
        for (index, entry) in self.current_entries().iter().enumerate() {
            match entry {
                ui::MenuEntry::Separator => {
                    if !out.is_empty() && !matches!(out.last(), Some(DisplayRow::Separator)) {
                        out.push(DisplayRow::Separator);
                    }
                }
                ui::MenuEntry::Label(label) | ui::MenuEntry::LabelWithDot { label, .. } => {
                    out.push(DisplayRow::Heading(label.to_string()));
                }
                ui::MenuEntry::Item(item) => {
                    out.push(action_row(item));
                }
                ui::MenuEntry::Submenu {
                    label,
                    icon,
                    disabled,
                    entries,
                } => {
                    if entries.is_empty() && !disabled {
                        continue;
                    }
                    out.push(DisplayRow::Action {
                        id: format!("section:{index}"),
                        label: label.to_string(),
                        icon: *icon,
                        shortcut: String::new(),
                        checked: false,
                        danger: false,
                        disabled: *disabled || entries.is_empty(),
                        target: RowTarget::Submenu(index),
                    });
                }
                ui::MenuEntry::IconBar { .. }
                | ui::MenuEntry::ColorSwatches { .. }
                | ui::MenuEntry::BookmarkStyle { .. } => {}
            }
        }
        if matches!(out.last(), Some(DisplayRow::Separator)) {
            out.pop();
        }
        out
    }

    fn enabled_indices(rows: &[DisplayRow]) -> Vec<usize> {
        rows.iter()
            .enumerate()
            .filter_map(|(i, row)| match row {
                DisplayRow::Action {
                    disabled: false, ..
                } => Some(i),
                _ => None,
            })
            .collect()
    }

    pub(super) fn row_ids(&self) -> Vec<String> {
        self.rows()
            .into_iter()
            .filter_map(|row| match row {
                DisplayRow::Action { id, .. } => Some(id),
                _ => None,
            })
            .collect()
    }
}

impl Viewer {
    pub(super) fn open_more_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_page_editor(super::FocusReturn::None, window, cx);
        self.close_zoom_popover(super::FocusReturn::None, window, cx);
        self.close_menu(window, cx);
        let entries = self.app_menu_entries(window, cx);
        if entries.is_empty() {
            return;
        }
        let search_label = text(cx, "mobile.searchTools");
        let search = ui::SearchField::new("", search_label, cx);
        let search_focus = search.read(cx).field().focus_handle(cx);
        let search_sub = cx.subscribe(&search, |viewer, _, event: &ui::SearchChanged, cx| {
            if let Some(dialog) = &mut viewer.controls.dialog
                && let Panel::MoreTools(sheet) = &mut dialog.panel
            {
                sheet.query = event.0.clone();
                let rows = sheet.rows();
                let enabled = MoreToolsDialog::enabled_indices(&rows);
                dialog.selected = enabled.first().copied().unwrap_or(0);
                sheet.list_scroll.scroll_to_item(0);
                cx.notify();
            }
        });
        let (document_title, document_details) = self.more_tools_document_summary(cx);
        let sheet = MoreToolsDialog {
            entries,
            search,
            _search_sub: search_sub,
            query: String::new(),
            path: Vec::new(),
            document_title,
            document_details,
            list_scroll: ScrollHandle::new(),
        };
        let initial_selected = MoreToolsDialog::enabled_indices(&sheet.rows())
            .first()
            .copied()
            .unwrap_or(0);
        self.show_panel(Panel::MoreTools(Box::new(sheet)), window, cx);
        if let Some(dialog) = &mut self.controls.dialog {
            dialog.selected = initial_selected;
        }
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn more_tools_document_summary(&self, cx: &App) -> (Option<String>, Option<String>) {
        if self.document.is_none() {
            return (None, None);
        }
        let title = self.title(cx);
        let strings = &cx.global::<Settings>().active.strings;
        let mut parts = Vec::new();
        let total = self.pages().len();
        if total > 0 {
            parts.push(
                strings
                    .text("mobile.pageProgress")
                    .replace("{current}", &self.page.max(1).to_string())
                    .replace("{total}", &total.to_string()),
            );
        }
        if let Some(bytes) = self.document_file_bytes(cx) {
            parts.push(format_bytes(bytes, strings));
        }
        let zoom_pct = (self.scale(self.viewport) * 100.0).round() as i32;
        if zoom_pct > 0 {
            parts.push(format!("{zoom_pct}%"));
        }
        let details = (!parts.is_empty()).then(|| parts.join(" · "));
        (Some(title), details)
    }

    /// Moves focus from the search input into the first or last enabled list
    /// row without executing any command (`CompactTaskMenu.vue::handleSearchKeydown`).
    fn more_tools_focus_list(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
        let dialog_focus = {
            let Some(dialog) = &mut self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &mut dialog.panel else {
                return;
            };
            let rows = sheet.rows();
            let enabled = MoreToolsDialog::enabled_indices(&rows);
            let Some(&target) = (if last {
                enabled.last()
            } else {
                enabled.first()
            }) else {
                return;
            };
            dialog.selected = target;
            sheet.list_scroll.scroll_to_item(target);
            dialog.focus.clone()
        };
        window.focus(&dialog_focus, cx);
        cx.notify();
    }

    /// Escape while inside the search input clears an active filter first, or
    /// closes the sheet if the filter is already empty.
    fn more_tools_cancel_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clear_target = {
            let Some(dialog) = &self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &dialog.panel else {
                return;
            };
            sheet.filtering().then(|| sheet.search.clone())
        };
        if let Some(search) = clear_target {
            search.update(cx, |s, cx| s.clear(window, cx));
        } else {
            self.dismiss(window, cx);
        }
    }

    pub(super) fn more_tools_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.controls.dialog else {
            return;
        };
        let Panel::MoreTools(sheet) = &mut dialog.panel else {
            return;
        };
        if let Some(frame) = sheet.path.pop() {
            dialog.selected = frame.saved_selected;
            sheet.list_scroll.scroll_to_item(dialog.selected);
            let focus = dialog.focus.clone();
            window.focus(&focus, cx);
            cx.notify();
        } else {
            self.dismiss(window, cx);
        }
    }

    pub(super) fn more_tools_activate_row(
        &mut self,
        row_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = {
            let Some(dialog) = &mut self.controls.dialog else {
                return;
            };
            let Panel::MoreTools(sheet) = &mut dialog.panel else {
                return;
            };
            let rows = sheet.rows();
            match rows.get(row_index) {
                Some(DisplayRow::Action {
                    label,
                    disabled: false,
                    target,
                    ..
                }) => Some((label.clone(), target.clone())),
                _ => None,
            }
        };
        let Some((label, target)) = action else {
            return;
        };
        match target {
            RowTarget::Submenu(submenu_index) => {
                let focus = {
                    let Some(dialog) = &mut self.controls.dialog else {
                        return;
                    };
                    let Panel::MoreTools(sheet) = &mut dialog.panel else {
                        return;
                    };
                    sheet.path.push(SectionFrame {
                        submenu_index,
                        label,
                        saved_selected: row_index,
                    });
                    let next_rows = sheet.rows();
                    dialog.selected = MoreToolsDialog::enabled_indices(&next_rows)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    sheet.list_scroll.scroll_to_item(0);
                    dialog.focus.clone()
                };
                window.focus(&focus, cx);
                cx.notify();
            }
            RowTarget::Choice(choice) => {
                // Close the sheet without restoring focus to the `…` trigger
                // button, so commands like Find or dialogs keep their focus.
                self.controls.dialog = None;
                window.focus(&self.focus, cx);
                self.chosen(choice, window, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn more_tools_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let plain = !m.control && !m.platform && !m.alt && !m.shift && !m.function;

        let (search_entity, search_focused, in_section, filtering) = {
            let Some(dialog) = &self.controls.dialog else {
                return false;
            };
            let Panel::MoreTools(sheet) = &dialog.panel else {
                return false;
            };
            let sf = sheet
                .search
                .read(cx)
                .field()
                .focus_handle(cx)
                .is_focused(window);
            (
                sheet.search.clone(),
                sf,
                !sheet.path.is_empty(),
                sheet.filtering(),
            )
        };

        if search_focused {
            if key == "escape" && plain {
                self.more_tools_cancel_search(window, cx);
                return true;
            }
            if matches!(key, "down" | "enter" | "end") && plain && !event.is_held {
                self.more_tools_focus_list(key == "end", window, cx);
                return true;
            }
            return false;
        }

        if key == "escape" && plain {
            if in_section {
                self.more_tools_back(window, cx);
            } else if filtering {
                search_entity.update(cx, |s, cx| s.clear(window, cx));
            } else {
                self.dismiss(window, cx);
            }
            return true;
        }
        if key == "left" && plain && in_section {
            self.more_tools_back(window, cx);
            return true;
        }
        if key == "/" && plain && !in_section {
            let focus = search_entity.read(cx).field().focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return true;
        }

        let Some(dialog) = &mut self.controls.dialog else {
            return true;
        };
        let Panel::MoreTools(sheet) = &dialog.panel else {
            return true;
        };
        let rows = sheet.rows();
        let enabled = MoreToolsDialog::enabled_indices(&rows);
        let selected = dialog.selected;

        match key {
            "right" if plain => {
                if matches!(
                    rows.get(selected),
                    Some(DisplayRow::Action {
                        disabled: false,
                        target: RowTarget::Submenu(_),
                        ..
                    })
                ) {
                    self.more_tools_activate_row(selected, window, cx);
                }
            }
            "enter" | "space" if plain && !event.is_held => {
                if enabled.contains(&selected) {
                    self.more_tools_activate_row(selected, window, cx);
                }
            }
            "home" if plain => {
                if let Some(&first) = enabled.first() {
                    dialog.selected = first;
                    sheet.list_scroll.scroll_to_item(first);
                    cx.notify();
                }
            }
            "end" if plain => {
                if let Some(&last) = enabled.last() {
                    dialog.selected = last;
                    sheet.list_scroll.scroll_to_item(last);
                    cx.notify();
                }
            }
            "up" | "down" | "tab" if !enabled.is_empty() => {
                let back = key == "up" || (key == "tab" && m.shift);
                let pos = enabled.iter().position(|&i| i == selected);
                if key == "up" && !in_section && pos == Some(0) {
                    let focus = search_entity.read(cx).field().focus_handle(cx);
                    window.focus(&focus, cx);
                    cx.notify();
                    return true;
                }
                let next_pos = match (pos, back) {
                    (None, false) => 0,
                    (None, true) => enabled.len() - 1,
                    (Some(i), false) => (i + 1) % enabled.len(),
                    (Some(i), true) => (i + enabled.len() - 1) % enabled.len(),
                };
                dialog.selected = enabled[next_pos];
                sheet.list_scroll.scroll_to_item(dialog.selected);
                cx.notify();
            }
            _ => {}
        }
        true
    }

    pub(super) fn more_tools_overlay(
        &self,
        dialog: &Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::MoreTools(sheet) = &dialog.panel else {
            unreachable!();
        };
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let strings = &active.strings;
        let in_section = !sheet.path.is_empty();
        let filtering = sheet.filtering();
        let rows = sheet.rows();
        let result_count = rows
            .iter()
            .filter(|row| matches!(row, DisplayRow::Action { .. }))
            .count();
        let title = sheet.title(cx);
        let dismiss_label = if in_section {
            text(cx, "common.back")
        } else {
            text(cx, "common.close")
        };

        let dismiss_viewer = cx.entity().downgrade();
        let mut modal = ui::Dialog::new(&dialog.focus, title)
            .width(SHEET_WIDTH)
            .keyboard(false)
            .close_ring(false)
            .close_icon(if in_section { "ph:arrow-left" } else { "ph:x" })
            .on_dismiss(dismiss_label, move |window, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    if in_section {
                        viewer.more_tools_back(window, cx);
                    } else {
                        viewer.dismiss(window, cx);
                    }
                });
            });

        if !in_section {
            let placeholder = strings.text("mobile.searchTools").to_owned();
            let clear_label = strings.text("search.clearSearchLabel").to_owned();
            let down_field = sheet.search.read(cx).field().clone();
            let end_field = down_field.clone();
            modal = modal.child(
                div()
                    .flex_none()
                    .w_full()
                    .capture_action(cx.listener(move |viewer, _: &Down, window, cx| {
                        if !down_field.read(cx).is_composing() {
                            cx.stop_propagation();
                            viewer.more_tools_focus_list(false, window, cx);
                        }
                    }))
                    .capture_action(cx.listener(move |viewer, _: &End, window, cx| {
                        if !end_field.read(cx).is_composing() {
                            cx.stop_propagation();
                            viewer.more_tools_focus_list(true, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|viewer, _: &CommitSearch, window, cx| {
                        cx.stop_propagation();
                        viewer.more_tools_focus_list(false, window, cx);
                    }))
                    .on_action(cx.listener(|viewer, _: &CancelSearch, window, cx| {
                        cx.stop_propagation();
                        viewer.more_tools_cancel_search(window, cx);
                    }))
                    .child(ui::search_field(
                        &sheet.search,
                        "more-tools-search",
                        placeholder,
                        clear_label,
                        cx,
                    )),
            );
        }

        if filtering && result_count == 0 {
            let empty_text = strings.text("searchResults.noResults").to_owned();
            modal = modal.child(
                div()
                    .id("more-tools-empty")
                    .role(Role::Status)
                    .py(px(tokens::SPACE_9XL * scale))
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .text_color(theme.muted)
                    .child(empty_text),
            );
            return modal.into_any_element();
        }

        if filtering {
            let status_text = strings
                .text("mobile.toolResults")
                .replace("{count}", &result_count.to_string());
            modal = modal.child(
                div()
                    .id("more-tools-status")
                    .role(Role::Status)
                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                    .text_color(theme.muted)
                    .child(status_text),
            );
        }

        if !in_section
            && !filtering
            && let Some(doc_title) = &sheet.document_title
        {
            modal = modal.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .justify_between()
                    .gap(px(tokens::SPACE_3XL * scale))
                    .pb(px(tokens::SPACE_3XL * scale))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .truncate()
                            .child(doc_title.clone()),
                    )
                    .when_some(sheet.document_details.clone(), |row, details| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(tokens::TEXT_SIZE_META * scale))
                                .text_color(theme.muted)
                                .child(details),
                        )
                    }),
            );
        }

        let max_list_height = (f32::from(window.viewport_size().height) - 220.0 * scale)
            .clamp(140.0, LIST_MAX_HEIGHT * scale);
        let has_icons = rows
            .iter()
            .any(|row| matches!(row, DisplayRow::Action { icon: Some(_), .. }));
        let list_focused = dialog.focus.is_focused(window);
        let mut list = div()
            .id("more-tools-list")
            .role(Role::Menu)
            .flex()
            .flex_col()
            .max_h(px(max_list_height))
            .overflow_y_scroll()
            .track_scroll(&sheet.list_scroll);

        for (index, row) in rows.into_iter().enumerate() {
            match row {
                DisplayRow::Separator => {
                    list = list.child(
                        div()
                            .my(px(tokens::SPACE_SM * scale))
                            .h(px(1.0))
                            .w_full()
                            .bg(theme.border),
                    );
                }
                DisplayRow::Heading(heading) => {
                    list = list.child(
                        div()
                            .px(px(tokens::SPACE_3XL * scale))
                            .pt(px(tokens::SPACE_3XL * scale))
                            .pb(px(tokens::SPACE_SM * scale))
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.primary)
                            .child(heading),
                    );
                }
                DisplayRow::Action {
                    id,
                    label,
                    icon,
                    shortcut,
                    checked,
                    danger,
                    disabled,
                    target,
                } => {
                    let is_submenu = matches!(target, RowTarget::Submenu(_));
                    let selected = list_focused && !disabled && dialog.selected == index;
                    let text_color = if selected {
                        theme.primary
                    } else if danger {
                        theme.error
                    } else {
                        theme.text
                    };
                    let icon_color = if selected {
                        theme.primary
                    } else if danger {
                        theme.error
                    } else {
                        theme.muted
                    };
                    let mut el = div()
                        .id(SharedString::from(format!("more-tools-{index}-{id}")))
                        .role(Role::MenuItem)
                        .aria_label(label.clone())
                        .aria_selected(selected)
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(tokens::SPACE_6XL * scale))
                        .min_h(px(tokens::CONTROL_HEIGHT_SM * scale))
                        .px(px(tokens::SPACE_3XL * scale))
                        .py(px(tokens::SPACE_SM * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .text_color(text_color)
                        .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                        .when(disabled, |s| {
                            s.opacity(tokens::OPACITY_DISABLED)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        })
                        .when(!disabled, |s| {
                            s.cursor_pointer()
                                .hover(move |s| s.bg(theme.selected).text_color(theme.primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    |_: &MouseDownEvent, window, _| {
                                        window.prevent_default();
                                    },
                                )
                                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                                    viewer.more_tools_activate_row(index, window, cx);
                                }))
                        });

                    if let Some(icon_name) = icon {
                        el = el.child(
                            svg()
                                .path(icon_name)
                                .size(px(tokens::TOOLBAR_ICON_SIZE * scale))
                                .flex_none()
                                .text_color(icon_color),
                        );
                    } else if has_icons {
                        el = el.child(
                            div()
                                .size(px(tokens::TOOLBAR_ICON_SIZE * scale))
                                .flex_none(),
                        );
                    }
                    el = el.child(div().flex_1().min_w_0().whitespace_normal().child(label));
                    if !shortcut.is_empty() {
                        el = el.child(
                            div()
                                .flex_none()
                                .text_size(px(tokens::TEXT_SIZE_META * scale))
                                .text_color(theme.muted)
                                .child(shortcut),
                        );
                    }
                    if checked {
                        el = el.child(
                            svg()
                                .path("ph:check")
                                .size(px(tokens::CONTROL_ICON_SM * scale))
                                .flex_none()
                                .text_color(theme.primary),
                        );
                    } else if is_submenu {
                        el = el.child(
                            svg()
                                .path("ph:caret-right")
                                .size(px(tokens::CONTROL_ICON_SM * scale))
                                .flex_none()
                                .text_color(theme.muted),
                        );
                    }
                    list = list.child(el);
                }
            }
        }

        modal.child(list).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::commands::{Action, Origin};

    #[test]
    fn fold_label_is_case_and_diacritic_insensitive() {
        assert_eq!(fold_label("Plus d’outils"), "plus d’outils");
        assert_eq!(fold_label("Más herramientas"), "mas herramientas");
        assert!(tokens_match(
            &["mas".into(), "herr".into()],
            "Más herramientas"
        ));
        assert!(!tokens_match(
            &["ocr".into(), "print".into()],
            "Recognize Text"
        ));
    }

    #[gpui::test]
    fn toolbar_more_tools_opens_searchable_dialog_reusing_app_menu_commands(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-open", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                // Clicking toolbar `…` (`Origin::Toolbar`) opens More tools dialog.
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                assert_eq!(viewer.controls.dialog_kind(), Some("more-tools"));
                assert!(!viewer.controls.menu_open(cx));

                // Top-level rows come directly from app_menu_entries (submenus) with matching count.
                let menu_submenus = viewer
                    .app_menu_entries(window, cx)
                    .into_iter()
                    .filter(|e| matches!(e, ui::MenuEntry::Submenu { .. }))
                    .count();
                let rows = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet.row_ids(),
                    _ => panic!("expected MoreTools"),
                };
                assert_eq!(
                    rows.iter().filter(|id| id.starts_with("section:")).count(),
                    menu_submenus,
                    "root sections must mirror app_menu_entries directly: {rows:?}"
                );
            });
        });
        cx.refresh().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn more_tools_search_ranks_direct_matches_and_runs_exact_menu_command(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-search", cx);
        let before_continuous = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                let before = viewer.continuous;
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
                before
            })
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Type directly into the auto-focused SearchField through real GPUI input.
        cx.simulate_input("Continuous");
        cx.run_until_parked();
        cx.refresh().unwrap();

        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(
                    sheet.filtering(),
                    "typing into SearchField must activate filtering"
                );
                let ids = sheet.row_ids();
                assert_eq!(
                    ids.first().map(String::as_str),
                    Some("cmd:continuous-scroll"),
                    "direct search match should surface Continuous Scroll first: {ids:?}"
                );
            });
        });

        // Pressing Enter in the search input dispatches CommitSearch, which moves
        // focus to the first list row without executing the command.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(
                    viewer.controls.dialog_kind(),
                    Some("more-tools"),
                    "Enter in search input must move to results, never run a command directly"
                );
                assert_eq!(viewer.continuous, before_continuous);
            });
        });

        // Second Enter (now focused on the list) runs Continuous Scroll and closes the sheet.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), None);
                assert_ne!(
                    viewer.continuous, before_continuous,
                    "activating the More tools row must execute the exact same command as the menu"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn more_tools_submenu_drilldown_back_and_escape_clear_filter(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-drill", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Filter then press Escape: first Escape clears the query and keeps the sheet open.
        cx.simulate_input("zoom");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(sheet.filtering(), "query must be active before Escape");
            });
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), Some("more-tools"));
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(
                    !sheet.filtering(),
                    "first Escape must clear the search query"
                );
            });
        });

        // Down moves focus from search input to the list; Up from row 0 returns to search;
        // Down again and Right drills into the first section.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.read_with(cx, |viewer, _| {
                let dialog = viewer.controls.dialog.as_ref().unwrap();
                assert!(
                    dialog.focus.is_focused(window),
                    "Down in search input must move focus to the list"
                );
            });
        });
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.read_with(cx, |viewer, cx| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(
                    sheet
                        .search
                        .read(cx)
                        .field()
                        .focus_handle(cx)
                        .is_focused(window),
                    "Up from row 0 at root must return focus to the search input"
                );
            });
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let in_section = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => !sheet.path.is_empty(),
                    _ => false,
                };
                assert!(
                    in_section,
                    "Right on a section row must drill into that section"
                );
            });
        });

        // Left returns to root and keeps the sheet open.
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let at_root = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet.path.is_empty(),
                    _ => false,
                };
                assert!(at_root, "Left inside a section must return to root");
            });
        });

        // Escape at root with empty query closes the sheet.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                assert_eq!(viewer.controls.dialog_kind(), None);
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn more_tools_search_ranks_direct_item_before_section_only_matches(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("more-tools-rank", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::Menu, Origin::Toolbar, target, window, cx);
            });
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // Searching "File" matches items with "File" in their label (Open File, Combine Files)
        // ahead of section-only matches in the File section (e.g. Save, Print).
        cx.simulate_input("File");
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.read_with(cx, |viewer, _| {
                let sheet = match &viewer.controls.dialog.as_ref().unwrap().panel {
                    Panel::MoreTools(sheet) => sheet,
                    _ => panic!("expected MoreTools"),
                };
                assert!(sheet.filtering(), "search query must be active");
                let labels: Vec<String> = sheet
                    .rows()
                    .into_iter()
                    .filter_map(|row| match row {
                        DisplayRow::Action { label, .. } => Some(label),
                        _ => None,
                    })
                    .collect();
                assert!(
                    !labels.is_empty(),
                    "searching File must return matching File section commands"
                );
                assert!(
                    fold_label(&labels[0]).contains("file"),
                    "first match must be a direct label match before section-only matches: {labels:?}"
                );
                // Section-only matches in File (like Save or Print) still follow direct matches.
                assert!(
                    labels.iter().any(|label| !fold_label(label).contains("file")),
                    "section-only matches should follow direct matches: {labels:?}"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }
}

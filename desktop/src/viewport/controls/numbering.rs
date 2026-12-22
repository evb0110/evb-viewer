//! Number Pages (M18, section 9.2 "Printed folios"), after `PdfSidebarPageNumbering.vue`: printed labels
//! for the selection, a typed range or every page, in one of the five styles or as a prefix alone, from
//! a start number. Apply is one undoable metadata edit of the shared document, the pages after the target
//! keep their numbering (`replacePageLabelRange`), and Clear returns every page to its ordinal.
//!
//! Lives inline inside the Pages sidebar's collapsible `# Number Pages` footer (matching Stable's
//! `PdfSidebarPageNumbering.vue`), never as a modal dialog.
use super::Viewer;
use crate::{
    field::{self, Field},
    history::metadata::{self, LabelRange},
    page_labels::PageLabels,
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{self, SegmentOption, Select, SelectChanged, SelectOption},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, MouseButton,
    MouseDownEvent, Role, SharedString, Subscription, Window, div, prelude::*, px,
};
use serde_json::json;
use std::collections::BTreeSet;

/// The styles in the predecessor's menu order; `None` is the prefix alone.
const STYLES: [(Option<&str>, &str); 6] = [
    (Some("D"), "pageNumbering.decimal"),
    (Some("r"), "pageNumbering.romanLower"),
    (Some("R"), "pageNumbering.romanUpper"),
    (Some("a"), "pageNumbering.lettersLower"),
    (Some("A"), "pageNumbering.lettersUpper"),
    (None, "pageNumbering.prefixOnly"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    All,
    Range,
    Selection,
}

/// What the user last set in the form, for the selection it left behind. Any other selection drops
/// it, and the selection decides the scope and the range again (`PdfSidebarPageNumbering.vue`).
struct Typed {
    selection: BTreeSet<usize>,
    scope: Scope,
    range: Option<String>,
}

/// Inline Number Pages state owned by the Pages sidebar (`Sidebar.numbering`).
pub(in crate::viewport) struct SidebarNumbering {
    typed: Option<Typed>,
    range: Entity<Field>,
    last_range_text: String,
    style: usize,
    style_select: Entity<Select<usize>>,
    style_locale_marker: String,
    prefix: Entity<Field>,
    start: u32,
    _subscriptions: Vec<Subscription>,
}

impl SidebarNumbering {
    fn typed_for(&self, selected: &BTreeSet<usize>) -> Option<&Typed> {
        self.typed
            .as_ref()
            .filter(|typed| typed.selection == *selected)
    }

    fn scope(&self, selected: &BTreeSet<usize>) -> Scope {
        match self.typed_for(selected) {
            Some(typed) => typed.scope,
            None if selected.is_empty() => Scope::All,
            None => Scope::Selection,
        }
    }

    /// What the range field shows: the typed text, else the selection when it is one run.
    fn range_text(&self, selected: &BTreeSet<usize>) -> String {
        self.typed_for(selected)
            .and_then(|typed| typed.range.clone())
            .unwrap_or_else(|| {
                contiguous_selection(selected)
                    .map(format_range)
                    .unwrap_or_default()
            })
    }

    fn new(selected: &BTreeSet<usize>, cx: &mut Context<Viewer>) -> Self {
        let initial_range = contiguous_selection(selected)
            .map(format_range)
            .unwrap_or_default();
        let range_label = text(cx, "pageNumbering.pageRange");
        let range = cx.new(|cx| Field::inline_search(&initial_range, range_label, cx));
        let prefix_label = text(cx, "pageNumbering.prefix");
        let prefix = cx.new(|cx| Field::prefix(prefix_label, cx).with_inline_style());
        let style_locale_marker = text(cx, STYLES[0].1);
        let style_select = Select::new(style_options(cx), Some(0), cx);

        let range_sub = cx.observe(&range, |viewer, field, cx| {
            let next = field.read(cx).text().to_owned();
            if let Some(state) = viewer
                .tab
                .sidebar
                .as_mut()
                .and_then(|s| s.numbering.as_mut())
                && state.last_range_text != next
            {
                state.last_range_text = next.clone();
                viewer.type_page_range(next);
            }
            cx.notify();
        });
        let prefix_sub = cx.observe(&prefix, |_, _, cx| cx.notify());
        let style_sub = cx.subscribe(
            &style_select,
            |viewer, _, event: &SelectChanged<usize>, cx| {
                if let Some(state) = viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .and_then(|s| s.numbering.as_mut())
                    && event.0 < STYLES.len()
                {
                    state.style = event.0;
                    cx.notify();
                }
            },
        );

        Self {
            typed: None,
            range,
            last_range_text: initial_range,
            style: 0,
            style_select,
            style_locale_marker,
            prefix,
            start: 1,
            _subscriptions: vec![range_sub, prefix_sub, style_sub],
        }
    }

    fn sync_locale(&mut self, cx: &mut App) {
        let marker = text(cx, STYLES[0].1);
        if self.style_locale_marker != marker {
            self.style_locale_marker = marker;
            let options = style_options(cx);
            self.style_select
                .update(cx, |select, cx| select.set_options(options, cx));
        }
    }
}

fn style_options(cx: &App) -> Vec<SelectOption<usize>> {
    STYLES
        .iter()
        .enumerate()
        .map(|(index, (_, key))| SelectOption::new(index, text(cx, key)))
        .collect()
}

fn contiguous_selection(selected: &BTreeSet<usize>) -> Option<(u32, u32)> {
    match (selected.first(), selected.last()) {
        (Some(&first), Some(&last)) if last + 1 - first == selected.len() => {
            Some((first as u32, last as u32))
        }
        _ => None,
    }
}

fn format_range((first, last): (u32, u32)) -> String {
    if first == last {
        first.to_string()
    } else {
        format!("{first}-{last}")
    }
}

struct Numbering {
    scope: Scope,
    /// The page list's selection as one run, when it is contiguous.
    selection: Option<(u32, u32)>,
    range: String,
    style: usize,
    start: String,
    total: u32,
    labels: Vec<LabelRange>,
}

/// `parsePageRangeInput`: one page (`7`) or an inclusive range (`7-14`) within the document.
pub(super) fn parse_range(text: &str, total: u32) -> Option<(u32, u32)> {
    let text = text.trim();
    let (first, last) = match text.split_once('-') {
        Some((first, last)) => (first.trim(), last.trim()),
        None => (text, text),
    };
    let (first, last) = (first.parse::<u32>().ok()?, last.parse::<u32>().ok()?);
    (first >= 1 && last >= first && last <= total).then_some((first, last))
}

impl Numbering {
    /// The pages Apply numbers, one-based and inclusive.
    fn target(&self) -> Option<(u32, u32)> {
        match self.scope {
            Scope::Selection => self.selection,
            Scope::Range => parse_range(&self.range, self.total),
            Scope::All => (self.total > 0).then_some((1, self.total)),
        }
    }

    fn replacement(&self, prefix: &str) -> LabelRange {
        let style = STYLES[self.style].0;
        LabelRange {
            start_page: 1,
            style: style.map(str::to_owned),
            prefix: prefix.to_owned(),
            start_number: metadata::admit_start_number(style, self.start.parse().unwrap_or(1)),
        }
    }

    /// The labels Apply would leave.
    fn applied(&self, prefix: &str) -> Option<Vec<LabelRange>> {
        let (first, last) = self.target()?;
        Some(metadata::replace(
            self.total,
            &self.labels,
            first,
            last,
            &self.replacement(prefix),
        ))
    }

    fn summary(&self, prefix: &str, selected_empty: bool, cx: &App) -> String {
        let strings = &cx.global::<Settings>().active.strings;
        let Some((first, last)) = self.target() else {
            return strings
                .text(match self.scope {
                    Scope::Selection if selected_empty => "pageNumbering.targetNone",
                    Scope::Selection => "pageNumbering.targetUnavailableNonContiguous",
                    Scope::Range => "pageNumbering.targetUnavailableRange",
                    Scope::All => "pageNumbering.targetNone",
                })
                .to_owned();
        };
        let range = format_range((first, last));
        let target = match self.scope {
            Scope::All => strings
                .text("pageNumbering.targetAllPages")
                .replace("{count}", &self.total.to_string()),
            Scope::Selection => strings
                .text("pageNumbering.targetSelectedPages")
                .replace("{range}", &range),
            Scope::Range => strings
                .text("pageNumbering.targetPages")
                .replace("{range}", &range),
        };
        let preview = self
            .applied(prefix)
            .and_then(|labels| {
                PageLabels::from_ranges(&labels, self.total as usize).label(first as usize)
            })
            .unwrap_or_else(|| first.to_string());
        format!("{target} {first} → {preview}")
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    fn ensure_sidebar_numbering(&mut self, cx: &mut Context<Self>) -> Option<FocusHandle> {
        let has_state = self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.numbering.is_some());
        if !has_state {
            let created = SidebarNumbering::new(&self.rail.selection.pages, cx);
            if let Some(sidebar) = self.tab.sidebar.as_mut() {
                sidebar.numbering = Some(created);
            }
        }
        let sidebar = self.tab.sidebar.as_mut()?;
        let state = sidebar.numbering.as_mut()?;
        state.sync_locale(cx);
        Some(state.range.focus_handle(cx))
    }

    /// Opens the Pages sidebar, expands the inline Number Pages panel, and
    /// focuses the range input (matching Stable `PdfSidebarPageNumbering.vue`).
    pub(in crate::viewport) fn open_number_pages(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab.sidebar.as_ref().is_some_and(|s| s.open) {
            self.toggle_sidebar(window, cx);
        }
        if self
            .tab
            .sidebar
            .as_ref()
            .is_some_and(|s| s.panel != crate::viewport::tab::Panel::Pages)
        {
            self.show_sidebar_panel(crate::viewport::tab::Panel::Pages, window, cx);
        }
        if let Some(sidebar) = self.tab.sidebar.as_mut() {
            sidebar.numbering_open = true;
        }
        if let Some(handle) = self.ensure_sidebar_numbering(cx) {
            window.focus(&handle, cx);
        }
        self.record(json!({
            "event": "sidebar-number-pages-toggle",
            "open": true
        }));
        cx.notify();
    }

    pub(in crate::viewport) fn toggle_sidebar_numbering(&mut self, cx: &mut Context<Self>) {
        let next_open = self
            .tab
            .sidebar
            .as_mut()
            .map(|sidebar| {
                sidebar.numbering_open = !sidebar.numbering_open;
                sidebar.numbering_open
            })
            .unwrap_or(false);
        if next_open {
            self.ensure_sidebar_numbering(cx);
        }
        self.record(json!({
            "event": "sidebar-number-pages-toggle",
            "open": next_open
        }));
        cx.notify();
    }

    fn numbering_snapshot(&self, state: &SidebarNumbering, cx: &App) -> Option<Numbering> {
        let doc = self.document.as_ref()?;
        let labels = doc.edits.as_ref()?.metadata().labels.clone()?;
        let total = doc.pages.len() as u32;
        let selected = &self.rail.selection.pages;
        Some(Numbering {
            scope: state.scope(selected),
            selection: contiguous_selection(selected),
            range: state.range.read(cx).text().to_owned(),
            style: state.style,
            start: state.start.to_string(),
            total,
            labels,
        })
    }

    fn apply_label_range(
        &mut self,
        total: u32,
        first: u32,
        last: u32,
        replacement: &LabelRange,
        cx: &mut Context<Self>,
    ) {
        let Some((_, edits)) = self.edit_snapshot() else {
            return;
        };
        let Some(current) = edits.metadata().labels.as_deref() else {
            return;
        };
        let labels = metadata::replace(total, current, first, last, replacement);
        self.set_labels("apply", labels, cx);
    }

    /// The labels as edited, as one undoable metadata change; `name` is the log's.
    fn set_labels(&mut self, name: &'static str, labels: Vec<LabelRange>, cx: &mut Context<Self>) {
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return;
        };
        let mut next = edits.metadata().clone();
        if next.labels.is_none() {
            return;
        }
        next.labels = Some(labels);
        match edits.set_metadata(next) {
            Ok(changed) => {
                if changed {
                    self.commit_edits(edits, cx);
                }
                self.record(
                    json!({"event": "page-labels-edited", "edit": name, "changed": changed}),
                );
            }
            Err(error) => self.editor.feedback(error.message),
        }
    }

    pub(in crate::viewport) fn apply_sidebar_numbering(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.tab.sidebar.as_ref().and_then(|s| s.numbering.as_ref()) else {
            return;
        };
        let Some(numbering) = self.numbering_snapshot(state, cx) else {
            return;
        };
        let Some((first, last)) = numbering.target() else {
            return;
        };
        let Some(replacement) = state
            .prefix
            .read(cx)
            .entry()
            .map(|prefix| numbering.replacement(prefix))
        else {
            return;
        };
        let scope = numbering.scope;
        self.apply_label_range(numbering.total, first, last, &replacement, cx);
        // The pages just numbered stay the selection; numbering every page leaves none.
        let range = (scope != Scope::All).then_some((first, last));
        self.keep_numbering_target(scope, range.map(format_range), range);
        cx.notify();
    }

    /// Selects `pages` and keeps `scope` and the typed `range` for as long as they stay selected.
    fn keep_numbering_target(
        &mut self,
        scope: Scope,
        range: Option<String>,
        pages: Option<(u32, u32)>,
    ) {
        self.rail.selection.set_range(pages);
        self.rested = false;
        let selection = self.rail.selection.pages.clone();
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            state.typed = Some(Typed {
                selection,
                scope,
                range,
            });
        }
    }

    /// The range field's input: every valid range is selected as it is typed.
    fn type_page_range(&mut self, text: String) {
        let total = self.pages().len() as u32;
        let selected = &self.rail.selection.pages;
        let Some(state) = self.tab.sidebar.as_ref().and_then(|s| s.numbering.as_ref()) else {
            return;
        };
        let (scope, pages) = if text.trim().is_empty() {
            let scope = match state.scope(selected) {
                Scope::Range if contiguous_selection(selected).is_none() => Scope::All,
                Scope::Range => Scope::Selection,
                scope => scope,
            };
            (scope, None)
        } else if let Some(range) = parse_range(&text, total) {
            (Scope::Range, Some(range))
        } else {
            let selection = selected.clone();
            if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
                state.typed = Some(Typed {
                    selection,
                    scope: Scope::Range,
                    range: Some(text),
                });
            }
            return;
        };
        self.keep_numbering_target(scope, Some(text), pages);
    }

    fn choose_numbering_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let selected = &self.rail.selection.pages;
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            let range = state
                .typed_for(selected)
                .and_then(|typed| typed.range.clone());
            state.typed = Some(Typed {
                selection: selected.clone(),
                scope,
                range,
            });
            cx.notify();
        }
    }

    /// Stable's Clear: it drops the page selection and the form's choices, and writes no labels.
    pub(in crate::viewport) fn clear_sidebar_numbering(&mut self, cx: &mut Context<Self>) {
        self.rail.selection.clear();
        self.rested = false;
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            state.typed = None;
        }
        cx.notify();
    }

    pub(in crate::viewport) fn sync_sidebar_numbering(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tab.sidebar.as_ref().is_some_and(|s| s.numbering_open) {
            return;
        }
        self.ensure_sidebar_numbering(cx);
        let selected = &self.rail.selection.pages;
        let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) else {
            return;
        };
        // Dropped for good: the same pages selected again later start fresh.
        if state.typed_for(selected).is_none() {
            state.typed = None;
        }
        let shown = state.range_text(selected);
        if state.last_range_text != shown {
            state.last_range_text = shown.clone();
            state
                .range
                .update(cx, |field, cx| field.set_text(&shown, window, cx));
        }
    }

    pub(in crate::viewport) fn render_sidebar_numbering(
        &self,
        can_number: bool,
        cx: &mut Context<Self>,
    ) -> Option<(AnyElement, AnyElement)> {
        if !can_number {
            return None;
        }
        let state = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.numbering.as_ref())?;
        let numbering = self.numbering_snapshot(state, cx)?;
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let primary_fg = gpui::rgba(if active.dark {
            ui::tokens::DARK.primary_fg
        } else {
            ui::tokens::LIGHT.primary_fg
        });
        let total = numbering.total;
        let selected_empty = self.rail.selection.pages.is_empty();
        let target_valid = numbering.target().is_some();
        let prefix_only = STYLES[state.style].0.is_none();
        let summary = numbering.summary(state.prefix.read(cx).text(), selected_empty, cx);

        let scope_label = text(cx, "pageNumbering.applyTo");
        let scope_options = vec![
            SegmentOption::new(
                Scope::All,
                text(cx, "pageNumbering.scopeAll").replace("{count}", &total.to_string()),
            ),
            SegmentOption::new(Scope::Range, text(cx, "pageNumbering.scopeRange")),
            SegmentOption::new(Scope::Selection, text(cx, "pageNumbering.scopeSelection")),
        ];
        let entity = cx.entity();
        let scope_control = ui::SegmentedControl::new(
            "sidebar-numbering-scope",
            scope_label.clone(),
            scope_options,
            numbering.scope,
        )
        .stacked()
        .on_change(move |scope, _, cx| {
            entity.update(cx, |viewer, cx| viewer.choose_numbering_scope(scope, cx));
        });

        let range_label = text(cx, "pageNumbering.pageRange");
        let range_placeholder = text(cx, "pageNumbering.rangePlaceholder");
        let range_field = ui::text_field(
            &state.range,
            "sidebar-numbering-range",
            range_placeholder,
            cx,
        )
        .compact();

        let style_label = text(cx, "pageNumbering.style");
        let style_field = ui::select(
            &state.style_select,
            "sidebar-numbering-style",
            style_label.clone(),
            cx,
        )
        .compact();

        let prefix_label = text(cx, "pageNumbering.prefix");
        let prefix_placeholder = text(cx, "pageNumbering.prefixPlaceholder");
        let prefix_field = ui::text_field(
            &state.prefix,
            "sidebar-numbering-prefix",
            prefix_placeholder,
            cx,
        )
        .compact();

        let start_label = text(cx, "pageNumbering.startAt");
        let start_value = state.start;
        let dec_disabled = prefix_only || start_value <= 1;
        let start_stepper = div()
            .id("sidebar-numbering-start")
            .flex()
            .items_center()
            .justify_between()
            .h(px(ui::tokens::CONTROL_HEIGHT_XS * scale))
            .rounded(px(ui::tokens::CONTROL_RADIUS))
            .border_1()
            .border_color(theme.border)
            .bg(theme.overlay)
            .when(prefix_only, |s| s.opacity(ui::tokens::OPACITY_DISABLED))
            .child(
                div()
                    .id("sidebar-numbering-start-dec")
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{start_label} -")))
                    .keyboard_control(theme)
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(28. * scale))
                    .h_full()
                    .text_xs()
                    .text_color(if dec_disabled {
                        theme.dimmed
                    } else {
                        theme.text
                    })
                    .when(!dec_disabled, |btn| {
                        btn.cursor_pointer()
                            .hover(move |s| s.bg(theme.hover))
                            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                if let Some(state) = viewer
                                    .tab
                                    .sidebar
                                    .as_mut()
                                    .and_then(|s| s.numbering.as_mut())
                                {
                                    state.start = state.start.saturating_sub(1).max(1);
                                    cx.notify();
                                }
                            }))
                    })
                    .child("−"),
            )
            .child(
                div()
                    .flex_1()
                    .text_center()
                    .text_xs()
                    .text_color(theme.text)
                    .child(start_value.to_string()),
            )
            .child(
                div()
                    .id("sidebar-numbering-start-inc")
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{start_label} +")))
                    .keyboard_control(theme)
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(28. * scale))
                    .h_full()
                    .text_xs()
                    .text_color(if prefix_only {
                        theme.dimmed
                    } else {
                        theme.text
                    })
                    .when(!prefix_only, |btn| {
                        btn.cursor_pointer()
                            .hover(move |s| s.bg(theme.hover))
                            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                if let Some(state) = viewer
                                    .tab
                                    .sidebar
                                    .as_mut()
                                    .and_then(|s| s.numbering.as_mut())
                                {
                                    state.start = state.start.saturating_add(1);
                                    cx.notify();
                                }
                            }))
                    })
                    .child("+"),
            );

        let field_group = |label: String, control: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(2. * scale))
                .child(div().text_xs().text_color(theme.muted).child(label))
                .child(control)
        };

        let clear_label = text(cx, "pageNumbering.clear");
        let apply_label = text(cx, "pageNumbering.applyNumbering");

        let apply = div()
            .id("sidebar-numbering-apply")
            .role(Role::Button)
            .aria_label(SharedString::from(apply_label.clone()))
            .keyboard_control(theme)
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .flex_none()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.primary)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(primary_fg)
            .when(!target_valid, |btn| {
                btn.opacity(ui::tokens::OPACITY_DISABLED)
            })
            .when(target_valid, |btn| {
                btn.cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        viewer.apply_sidebar_numbering(cx);
                    }))
            })
            .child(apply_label);

        // The target line stays with Apply: it names the pages Apply will number.
        let footer = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .id("numbering-summary")
                            .role(Role::Status)
                            .aria_label(SharedString::from(summary.clone()))
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .whitespace_normal()
                            .text_color(if target_valid {
                                theme.muted
                            } else {
                                theme.warning
                            })
                            .child(summary),
                    )
                    .child(
                        div()
                            .id("sidebar-numbering-clear")
                            .role(Role::Button)
                            .aria_label(SharedString::from(clear_label.clone()))
                            .keyboard_control(theme)
                            .flex_none()
                            .text_xs()
                            .text_color(theme.primary)
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                viewer.clear_sidebar_numbering(cx);
                            }))
                            .child(clear_label),
                    ),
            )
            .child(apply)
            .into_any_element();

        Some((
            div()
                .id("sidebar-numbering-form")
                .flex()
                .flex_col()
                .flex_none()
                .gap_1p5()
                .on_action(cx.listener(|viewer, _: &field::CommitSearch, _, cx| {
                    cx.stop_propagation();
                    viewer.apply_sidebar_numbering(cx);
                }))
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    cx.stop_propagation();
                    if let Some(sidebar) = viewer.tab.sidebar.as_mut() {
                        sidebar.numbering_open = false;
                    }
                    window.focus(&viewer.focus, cx);
                    cx.notify();
                }))
                .child(field_group(scope_label, scope_control.into_any_element()))
                .child(field_group(range_label, range_field.into_any_element()))
                .child(field_group(style_label, style_field.into_any_element()))
                .child(field_group(prefix_label, prefix_field.into_any_element()))
                .child(field_group(start_label, start_stepper.into_any_element()))
                .into_any_element(),
            footer,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_one_page_or_an_inclusive_run_within_the_document() {
        assert_eq!(parse_range("7", 10), Some((7, 7)));
        assert_eq!(parse_range(" 7 - 9 ", 10), Some((7, 9)));
        assert_eq!(parse_range("9-7", 10), None);
        assert_eq!(parse_range("11", 10), None);
    }

    /// The scope, the range field, the named target and what Apply writes, through the open form.
    #[gpui::test]
    fn the_named_pages_follow_the_selection_and_clear_writes_nothing(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::commands::{Action, Origin};
        use gpui::{EntityInputHandler, VisualTestContext};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("numbering-target", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.pages()[0];
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 8];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut meta = edits.metadata().clone();
                meta.labels = Some(metadata::normalize(&[], 8));
                edits.set_metadata(meta).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.rail.selection.toggle(2);
                viewer.rail.selection.toggle(4);
                viewer.run_action(Action::NumberPages, Origin::Toolbar, window, cx);
            });
        });
        let settle = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
            cx.run_until_parked();
        };
        // The pages Apply would number, and what the range field shows.
        let target = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let viewer = view.read(cx);
                let state = viewer.tab.sidebar.as_ref().unwrap().numbering.as_ref();
                let state = state.unwrap();
                let numbering = viewer.numbering_snapshot(state, cx).unwrap();
                (numbering.target(), state.range.read(cx).text().to_owned())
            })
        };
        let labels = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let doc = view.read(cx).document.as_ref().unwrap();
                (1..=8)
                    .map(|page| doc.labels.label(page))
                    .collect::<Vec<_>>()
            })
        };
        settle(cx);

        // A selection with a gap names no pages, so Apply does nothing.
        assert_eq!(target(cx), (None, String::new()));
        let before = labels(cx);
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx)));
        settle(cx);
        assert_eq!(labels(cx), before);

        // Typing a range selects it.
        cx.update(|window, cx| {
            let range = view.read(cx).tab.sidebar.as_ref().unwrap();
            let range = range.numbering.as_ref().unwrap().range.clone();
            range.update(cx, |field, cx| {
                field.replace_text_in_range(None, "2-3", window, cx);
            });
        });
        settle(cx);
        assert_eq!(target(cx), (Some((2, 3)), "2-3".to_owned()));
        let selected = cx.update(|_, cx| view.read(cx).rail.selection.pages.clone());
        assert_eq!(selected.into_iter().collect::<Vec<_>>(), [2, 3]);

        // Selecting another page drops the typed range.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.rail.selection.clear();
                viewer.rail.selection.toggle(6);
                cx.notify();
            });
        });
        settle(cx);
        assert_eq!(target(cx), (Some((6, 6)), "6".to_owned()));

        // Clear drops the selection, returns to every page and writes no labels.
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx)));
        settle(cx);
        let numbered = labels(cx);
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.clear_sidebar_numbering(cx)));
        settle(cx);
        assert_eq!(labels(cx), numbered);
        assert_eq!(target(cx), (Some((1, 8)), String::new()));
        assert!(cx.update(|_, cx| view.read(cx).rail.selection.pages.is_empty()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn number_pages_opens_inline_in_pages_sidebar_without_modal(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::{Action, Origin};
        use gpui::EntityInputHandler;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-numbering", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                // Enable page labels metadata just like an opened editable PDF.
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut meta = edits.metadata().clone();
                meta.labels = Some(metadata::normalize(&[], viewer.pages().len() as u32));
                edits.set_metadata(meta).unwrap();
                viewer.commit_edits(edits, cx);

                viewer.run_action(Action::NumberPages, Origin::Toolbar, window, cx);
                assert!(
                    viewer.controls.dialog_kind().is_none(),
                    "Number Pages must open inline in the Pages sidebar, not as a modal"
                );
                let sidebar = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .expect("Pages sidebar should open");
                assert!(sidebar.open);
                assert_eq!(sidebar.panel, crate::viewport::tab::Panel::Pages);
                assert!(
                    sidebar.numbering_open,
                    "Number Pages collapsible footer should expand inline"
                );

                // Typing into the persistent range field automatically switches scope to Range.
                let range = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .unwrap()
                    .numbering
                    .as_ref()
                    .unwrap()
                    .range
                    .clone();
                range.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "1-2", window, cx);
                });
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let state = viewer.tab.sidebar.as_ref().unwrap().numbering.as_ref();
                assert_eq!(
                    state.unwrap().scope(&viewer.rail.selection.pages),
                    Scope::Range,
                    "typing a range must switch numbering scope to Range"
                );
                assert!(
                    viewer.render_sidebar_numbering(true, cx).is_some(),
                    "inline numbering controls must render inside the Pages sidebar"
                );

                // Configure Roman lower starting at 2 with prefix "P-" and apply inline.
                viewer.choose_numbering_scope(Scope::All, cx);
                let state = viewer
                    .tab
                    .sidebar
                    .as_mut()
                    .unwrap()
                    .numbering
                    .as_mut()
                    .expect("inline numbering state initialized");
                state.style = 1; // Roman lower
                state.start = 2;
                let prefix = state.prefix.clone();
                prefix.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "P-", window, cx);
                });
                viewer.apply_sidebar_numbering(cx);
                assert_eq!(
                    viewer.document.as_ref().unwrap().labels.label(1).as_deref(),
                    Some("P-ii"),
                    "inline Apply must update printed page labels"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn concurrent_linked_number_pages_dialogs_preserve_disjoint_ranges(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::commands::{Action, Origin};
        let (linked, cx) = crate::viewport::tab::tests::linked(cx, "concurrent-numbering");
        let (shared, a, b, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            (
                linked.shared.clone(),
                linked.a.clone(),
                linked.b.clone(),
                linked.dir.clone(),
            )
        });
        // Initialize editable page labels on the shared 4-page PDF.
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                let edits = doc.edits.as_mut().unwrap();
                let mut meta = edits.metadata().clone();
                meta.labels = Some(metadata::normalize(&[], 4));
                edits.set_metadata(meta).unwrap();
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Open Number Pages inline in both linked views BEFORE either applies:
        // A targets page 1 with "INTRO-"; B targets page 3 with "APP-".
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(1);
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::NumberPages, Origin::Menu, target, window, cx);
                let prefix = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .and_then(|s| s.numbering.as_ref())
                    .expect("A inline numbering open")
                    .prefix
                    .clone();
                prefix.update(cx, |field, cx| field.set_text("INTRO-", window, cx));
            });
            b.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(3);
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::NumberPages, Origin::Menu, target, window, cx);
                let prefix = viewer
                    .tab
                    .sidebar
                    .as_ref()
                    .and_then(|s| s.numbering.as_ref())
                    .expect("B inline numbering open")
                    .prefix
                    .clone();
                prefix.update(cx, |field, cx| field.set_text("APP-", window, cx));
            });
        });

        // Apply A, then apply B.
        cx.update(|_, cx| {
            a.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx));
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            b.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx));
        });
        cx.run_until_parked();

        let ranges = cx.update(|_, cx| {
            shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .metadata()
                .labels
                .clone()
                .unwrap()
        });
        let labels = PageLabels::from_ranges(&ranges, 4);
        assert_eq!(
            labels.label(1).as_deref(),
            Some("INTRO-1"),
            "applying B on page 3 must preserve A's folio on page 1"
        );
        assert_eq!(labels.label(2).as_deref(), Some("2"));
        assert_eq!(labels.label(3).as_deref(), Some("APP-1"));
        assert_eq!(labels.label(4).as_deref(), Some("4"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

//! Number Pages (M18, section 9.2 "Printed folios"), after `PdfSidebarPageNumbering.vue`: printed labels
//! for the selection, a typed range or every page, in one of the five styles or as a prefix alone, from
//! a start number. Apply is one undoable metadata edit of the shared document, the pages after the target
//! keep their numbering (`replacePageLabelRange`), and Clear returns every page to its ordinal.
//!
//! Lives inline inside the Pages sidebar's collapsible `# Number Pages` footer (matching Stable's
//! `PdfSidebarPageNumbering.vue`), never as a modal dialog.
use super::Viewer;
use crate::shell::status::{Message as _, Voice};
use crate::ui::{Access, Button, Press};
use crate::{
    field::{self, Field},
    history::metadata::{self, LabelRange},
    page_labels::PageLabels,
    page_range,
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{
        self, NumberChanged, NumberCommitted, NumberField, NumberFieldConfig, SegmentOption,
        Select, SelectChanged, SelectOption,
    },
};
use evb_ui::Look;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, MouseButton,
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
    applied: bool,
}

fn default_scope(selected: &BTreeSet<usize>) -> Scope {
    if selected.is_empty() {
        Scope::All
    } else {
        Scope::Selection
    }
}

/// The number the user reads on one page. It holds for the whole numbering, so the start number
/// and what any other page is printed as follow from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PrintedAs {
    page: u32,
    number: u32,
}

impl PrintedAs {
    /// The number of `page`, below 1 when the numbering cannot reach back that far.
    fn on(self, page: u32) -> i64 {
        let number = i64::from(self.number) + i64::from(page) - i64::from(self.page);
        number.min(i64::from(u32::MAX))
    }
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
    last_prefix_text: String,
    start: Entity<NumberField>,
    /// The box for the number on the page on screen, and what was typed there.
    printed: Entity<NumberField>,
    printed_as: Option<PrintedAs>,
    /// The reader changed the style, the prefix or a number since the last Apply or Clear.
    edited: bool,
    /// The Opening Page box of the same section, and the page and page count it last showed.
    opening: Entity<NumberField>,
    opening_shown: (u32, u32),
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
            None => default_scope(selected),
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
        let range = cx.new(|cx| Field::inline_search(&initial_range, range_label, cx).compact());
        let prefix_label = text(cx, "pageNumbering.prefix");
        let prefix = cx.new(|cx| {
            Field::prefix(prefix_label, cx)
                .with_inline_style()
                .compact()
        });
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
        let prefix_sub = cx.observe(&prefix, |viewer, field, cx| {
            let sidebar = viewer.tab.sidebar.as_mut();
            if let Some(state) = sidebar.and_then(|s| s.numbering.as_mut())
                && state.last_prefix_text != field.read(cx).text()
            {
                state.last_prefix_text = field.read(cx).text().to_owned();
                state.edited = true;
            }
            cx.notify();
        });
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
                    state.edited |= state.style != event.0;
                    state.style = event.0;
                    cx.notify();
                }
            },
        );

        let pages = |total: u32| NumberFieldConfig::range(1., f64::from(total), 1.);
        let start_label = text(cx, "pageNumbering.startAt");
        let start = NumberField::new(pages(u32::MAX), Some(1.), start_label, cx);
        let opening_label = text(cx, "pageNumbering.openingPage");
        let opening = NumberField::new(pages(1), Some(1.), opening_label, cx);
        // Both boxes set the same number: typing in one lets go of the other.
        let start_sub = cx.subscribe(&start, |viewer, _, _: &NumberChanged, cx| {
            viewer.set_printed_as(None, cx);
        });
        let printed_label = text(cx, "pageNumbering.printedAs");
        let printed = NumberField::new(pages(u32::MAX).allow_empty(true), None, printed_label, cx);
        let printed_sub = cx.subscribe(&printed, |viewer, _, event: &NumberChanged, cx| {
            let page = viewer.page as u32;
            viewer.set_printed_as(
                event.0.map(|number| PrintedAs {
                    page,
                    number: number as u32,
                }),
                cx,
            );
        });
        // Typing commits on Enter or on leaving the box, a held button on release: one Undo step.
        let opening_sub = cx.subscribe(&opening, |viewer, _, event: &NumberCommitted, cx| {
            if let Some(page) = event.0 {
                // Stored from zero; page 1 is the default.
                viewer.set_opening_page(Some(page as u32 - 1), cx);
            }
        });

        Self {
            typed: None,
            range,
            last_range_text: initial_range,
            style: 0,
            style_select,
            style_locale_marker,
            prefix,
            last_prefix_text: String::new(),
            start,
            printed,
            printed_as: None,
            edited: false,
            opening,
            opening_shown: (1, 1),
            _subscriptions: vec![
                range_sub,
                prefix_sub,
                style_sub,
                start_sub,
                printed_sub,
                opening_sub,
            ],
        }
    }

    pub(in crate::viewport) fn opening_field(&self) -> &Entity<NumberField> {
        &self.opening
    }

    /// Commits both numbers and returns a new opening page, stored from zero, for the caller to
    /// apply at once.
    pub(in crate::viewport) fn commit_inline(&self, cx: &mut App) -> Option<u32> {
        let [_, opening] = [&self.start, &self.opening].map(|field| {
            if field.read(cx).field().read(cx).is_composing() {
                return None;
            }
            field.update(cx, |number, cx| number.commit_value(cx))
        });
        opening.flatten().map(|page| page as u32 - 1)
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

fn format_range(span: (u32, u32)) -> String {
    page_range::format_runs([span], "-", ", ", |n| n.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Numbering {
    scope: Scope,
    /// The page list's selection as one run, when it is contiguous.
    selection: Option<(u32, u32)>,
    range: String,
    style: usize,
    prefix: String,
    /// The first page's number. Outside the style's range when `printed_as` asks for what the
    /// numbering cannot give.
    start: i64,
    printed_as: Option<PrintedAs>,
    total: u32,
}

impl Numbering {
    /// The pages Apply numbers, one-based and inclusive.
    fn target(&self) -> Option<(u32, u32)> {
        match self.scope {
            Scope::Selection => self.selection,
            Scope::Range => page_range::span(&self.range, self.total),
            Scope::All => (self.total > 0).then_some((1, self.total)),
        }
    }

    /// The target when it can be numbered.
    fn ready(&self) -> Option<(u32, u32)> {
        self.target().filter(|_| !self.refused())
    }

    /// A start that follows from `printed_as` is exact: another one would print another number.
    fn refused(&self) -> bool {
        self.printed_as.is_some() && self.admitted_start() as i64 != self.start
    }

    fn admitted_start(&self) -> u64 {
        metadata::admit_start_number(STYLES[self.style].0, self.start.max(1) as u64)
    }

    fn numbers(&self, page: u32) -> bool {
        STYLES[self.style].0.is_some()
            && self
                .target()
                .is_some_and(|(first, last)| (first..=last).contains(&page))
    }

    fn replacement(&self, prefix: &str) -> LabelRange {
        let style = STYLES[self.style].0;
        LabelRange {
            start_page: 1,
            style: style.map(str::to_owned),
            prefix: prefix.to_owned(),
            start_number: self.admitted_start(),
        }
    }

    /// The label `first` will display once `replacement` is applied.
    ///
    /// Replacing `[first, last]` always gives page `first` the label produced by
    /// `replacement` itself, independent of the document's other label ranges.
    fn preview(&self, prefix: &str, first: u32) -> String {
        let replacement = LabelRange {
            start_page: first,
            ..self.replacement(prefix)
        };
        PageLabels::from_ranges(&[replacement], first as usize)
            .label(first as usize)
            .unwrap_or_else(|| first.to_string())
    }

    fn summary(&self, prefix: &str, selected_empty: bool, cx: &App) -> String {
        let strings = &cx.global::<Settings>().active.strings;
        let Some((first, last)) = self.target() else {
            return strings
                .text(match self.scope {
                    Scope::Selection if selected_empty => "pageNumbering.targetNone",
                    Scope::Selection => "pageNumbering.targetUnavailableNonContiguous",
                    Scope::Range => "pageNumbering.rangeError",
                    Scope::All => "pageNumbering.targetNone",
                })
                .to_owned();
        };
        if let Some(printed) = self.printed_as.filter(|_| self.refused()) {
            let message = if self.start < 1 {
                // Page 1 of the numbering is the earliest page the range can start at.
                let earliest = i64::from(first) + 1 - self.start;
                strings
                    .text("pageNumbering.startsTooEarly")
                    .replace("{first}", &earliest.to_string())
            } else {
                let max = metadata::max_start_number(STYLES[self.style].0);
                strings
                    .text("pageNumbering.startsTooHigh")
                    .replace("{start}", &self.start.to_string())
                    .replace("{max}", &max.to_string())
            };
            return message
                .replace("{page}", &printed.page.to_string())
                .replace("{number}", &printed.number.to_string());
        }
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
        let preview = self.preview(prefix, first);
        let summary = format!("{target} {first} → {preview}");
        let admitted = self.admitted_start();
        if STYLES[self.style].0.is_none() || admitted as i64 == self.start {
            return summary;
        }
        let adjusted = strings
            .text("pageNumbering.startAdjusted")
            .replace("{value}", &admitted.to_string());
        format!("{summary}. {adjusted}")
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
            let created = SidebarNumbering::new(&self.rail.selection, cx);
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
        self.open_panel(crate::viewport::tab::Panel::Pages, window, cx);
        self.sidebar_mut(cx).numbering_open = true;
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
        doc.edits.as_ref()?.metadata().labels.as_ref()?;
        let total = doc.pages.len() as u32;
        let selected = &self.rail.selection;
        let mut numbering = Numbering {
            scope: state.scope(selected),
            selection: contiguous_selection(selected),
            range: state.range.read(cx).text().to_owned(),
            style: state.style,
            prefix: state.prefix.read(cx).text().to_owned(),
            start: state.start.read(cx).value().unwrap_or(1.) as i64,
            printed_as: None,
            total,
        };
        // A number typed for a page outside the range waits until the range takes that page in.
        numbering.printed_as = state
            .printed_as
            .filter(|printed| numbering.numbers(printed.page));
        if let (Some(printed), Some((first, _))) = (numbering.printed_as, numbering.target()) {
            numbering.start = printed.on(first);
        }
        Some(numbering)
    }

    /// The unapplied choices in the form, open or not, if the reader has neither applied nor
    /// cleared them. What the document or the selection does afterwards makes no new ones, and a
    /// form that looks as it opens has nothing to lose.
    pub(crate) fn unapplied_numbering(&self, cx: &App) -> Option<Numbering> {
        let state = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.numbering.as_ref())?;
        let selected = &self.rail.selection;
        let pages = (state.typed_for(selected))
            .is_some_and(|typed| !typed.applied && typed.scope != default_scope(selected));
        let labels = state.edited
            && (state.style != 0
                || !state.prefix.read(cx).text().is_empty()
                || state.start.read(cx).value() != Some(1.)
                || state.printed_as.is_some());
        // Without the labels there is neither Apply nor Clear.
        (pages || labels)
            .then(|| self.numbering_snapshot(state, cx))
            .flatten()
    }

    #[cfg(test)]
    pub(crate) fn has_unapplied_numbering(&self, cx: &App) -> bool {
        self.unapplied_numbering(cx).is_some()
    }

    #[cfg(test)]
    pub(crate) fn seed_labels_for_test(&mut self, cx: &mut Context<Self>) {
        let pages = self.pages().len() as u32;
        if let Some(doc) = self.document.as_mut()
            && let Some(edits) = doc.edits.as_mut()
            && edits.metadata().labels.is_none()
        {
            let mut meta = edits.metadata().clone();
            meta.labels = Some(metadata::normalize(&[], pages));
            edits.import_metadata(meta.clone());
            if let Some(shared) = self.shared().cloned() {
                shared.update(cx, |shared, _| {
                    if let Some(edits) = shared.edits.as_mut() {
                        edits.import_metadata(meta);
                    }
                });
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn enter_unapplied_numbering_for_test(
        &mut self,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        self.seed_labels_for_test(cx);
        if self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.numbering.as_ref())
            .is_none()
        {
            self.open_number_pages(window, cx);
        }
        let field = self
            .tab
            .sidebar
            .as_ref()
            .and_then(|s| s.numbering.as_ref())
            .expect("numbering form")
            .prefix
            .clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, prefix, window, cx);
        });
    }

    fn apply_label_range(
        &mut self,
        total: u32,
        first: u32,
        last: u32,
        replacement: &LabelRange,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, edits)) = self.edit_snapshot() else {
            return false;
        };
        let Some(current) = edits.metadata().labels.as_deref() else {
            return false;
        };
        let labels = metadata::replace(total, current, first, last, replacement);
        self.set_labels("apply", labels, cx)
    }

    /// The labels as edited, as one undoable metadata change; `name` is the log's. Whether the
    /// document has them now.
    fn set_labels(
        &mut self,
        name: &'static str,
        labels: Vec<LabelRange>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, mut edits)) = self.edit_snapshot() else {
            return false;
        };
        let mut next = edits.metadata().clone();
        if next.labels.is_none() {
            return false;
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
                true
            }
            Err(error) => {
                self.editor
                    .feedback_error("errors.annotation.pageLabels", &error);
                false
            }
        }
    }

    pub(in crate::viewport) fn apply_sidebar_numbering(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.tab.sidebar.as_ref().and_then(|s| s.numbering.as_ref()) else {
            return;
        };
        let Some(numbering) = self.numbering_snapshot(state, cx) else {
            return;
        };
        let Some((first, last)) = numbering.ready() else {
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
        let applied = self.apply_label_range(numbering.total, first, last, &replacement, cx);
        // The pages just numbered stay the selection; numbering every page leaves none.
        let range = (scope != Scope::All).then_some((first, last));
        self.keep_numbering_target(scope, range.map(format_range), range, applied);
        if applied && let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut())
        {
            state.edited = false;
        }
        cx.notify();
    }

    /// Selects `pages` and keeps `scope` and the typed `range` for as long as they stay selected.
    fn keep_numbering_target(
        &mut self,
        scope: Scope,
        range: Option<String>,
        pages: Option<(u32, u32)>,
        applied: bool,
    ) {
        let pages = pages.into_iter().flat_map(|(a, b)| a as usize..=b as usize);
        crate::viewport::pages::select(&mut self.rail.selection, pages);
        self.rested = false;
        let selection = BTreeSet::clone(&self.rail.selection);
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            state.typed = Some(Typed {
                selection,
                scope,
                range,
                applied,
            });
        }
    }

    /// The range field's input: every valid range is selected as it is typed.
    fn type_page_range(&mut self, text: String) {
        let total = self.pages().len() as u32;
        let selected = &self.rail.selection;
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
        } else if let Some(range) = page_range::span(&text, total) {
            (Scope::Range, Some(range))
        } else {
            let selection = BTreeSet::clone(selected);
            if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
                state.typed = Some(Typed {
                    selection,
                    scope: Scope::Range,
                    range: Some(text),
                    applied: false,
                });
            }
            return;
        };
        self.keep_numbering_target(scope, Some(text), pages, false);
    }

    fn set_printed_as(&mut self, printed: Option<PrintedAs>, cx: &mut Context<Self>) {
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            state.printed_as = printed;
            state.edited = true;
            cx.notify();
        }
    }

    /// Shows the start number that follows from the number typed for a page, and what the page
    /// now on screen is printed as.
    fn sync_printed_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.tab.sidebar.as_ref().and_then(|s| s.numbering.as_ref()) else {
            return;
        };
        let Some(numbering) = self.numbering_snapshot(state, cx) else {
            return;
        };
        let page = self.page as u32;
        let printed = numbering
            .printed_as
            .filter(|_| numbering.numbers(page))
            .map(|printed| printed.on(page))
            .filter(|&number| number >= 1);
        let start = numbering
            .printed_as
            .map(|_| numbering.start)
            .filter(|&number| number >= 1);
        let mut show = |field: &Entity<NumberField>, value: Option<f64>| {
            if field.read(cx).value() != value {
                field.update(cx, |field, cx| {
                    field.set_value(value, Some(&mut *window), cx)
                });
            }
        };
        show(&state.printed, printed.map(|number| number as f64));
        if let Some(start) = start {
            show(&state.start, Some(start as f64));
        }
    }

    fn choose_numbering_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let selected = &self.rail.selection;
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            let range = state
                .typed_for(selected)
                .and_then(|typed| typed.range.clone());
            state.typed = Some(Typed {
                selection: BTreeSet::clone(selected),
                scope,
                range,
                applied: false,
            });
            cx.notify();
        }
    }

    /// Drops the page selection and everything entered in the form, so nothing unapplied is left
    /// for a restart to lose. Labels already applied and Opening Page stay. Up to 0.2.7 and in the
    /// web app the prefix, style and start number stayed in the form.
    pub(in crate::viewport) fn clear_sidebar_numbering(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rail.selection.clear();
        self.rested = false;
        if let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) {
            state.typed = None;
            state.printed_as = None;
            state.style = 0;
            (state.style_select).update(cx, |select, cx| select.set_selected(Some(0), cx));
            state.last_prefix_text.clear();
            (state.prefix).update(cx, |field, cx| field.set_text("", window, cx));
            (state.start).update(cx, |field, cx| field.set_value(Some(1.), Some(window), cx));
            state.edited = false;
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
        let selected = &self.rail.selection;
        let Some(state) = self.tab.sidebar.as_mut().and_then(|s| s.numbering.as_mut()) else {
            return;
        };
        // Dropped for good: the same pages selected again later start fresh.
        if state.typed_for(selected).is_none() {
            state.typed = None;
        }
        let shown = state.range_text(selected);
        // Only a change of the document's value replaces what is in the box.
        if let Some(document) = &self.document {
            let opening = document
                .edits
                .as_ref()
                .and_then(|edits| edits.metadata().opening.as_ref().and_then(|o| o.0))
                .map_or(1, |zero_based| zero_based + 1);
            let next = (opening, (document.pages.len() as u32).max(1));
            if state.opening_shown != next {
                // Other pages, other numbers.
                if state.opening_shown.1 != next.1 {
                    state.printed_as = None;
                }
                state.opening_shown = next;
                state.opening.update(cx, |field, cx| {
                    let pages = NumberFieldConfig::range(1., f64::from(next.1), 1.);
                    field.set_config(pages, Some(window), cx);
                    field.set_value(Some(f64::from(next.0)), Some(window), cx);
                });
            }
        }
        if state.last_range_text != shown {
            state.last_range_text = shown.clone();
            state
                .range
                .update(cx, |field, cx| field.set_text(&shown, window, cx));
        }
        self.sync_printed_as(window, cx);
    }

    pub(in crate::viewport) fn render_sidebar_numbering(
        &self,
        can_number: bool,
        window: &Window,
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
        let scale = Look::of(cx).scale(window);
        let total = numbering.total;
        let selected_empty = self.rail.selection.is_empty();
        let target_valid = numbering.ready().is_some();
        let prefix_only = STYLES[state.style].0.is_none();
        let summary = numbering.summary(state.prefix.read(cx).text(), selected_empty, cx);

        let scope_label = text(cx, "pageNumbering.applyTo");
        let scope_options = vec![
            SegmentOption::new(
                Scope::All,
                text(cx, "print.scopeAll").replace("{count}", &total.to_string()),
            ),
            SegmentOption::new(Scope::Range, text(cx, "print.scopeRange")),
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
        let style_control = div().flex().child(
            div()
                .id("sidebar-numbering-style-size")
                .debug_selector(|| "sidebar-numbering-style-size".into())
                .min_w_0()
                .max_w_full()
                .child(style_field),
        );

        let prefix_label = text(cx, "pageNumbering.prefix");
        let prefix_placeholder = text(cx, "pageNumbering.prefixPlaceholder");
        let prefix_field = ui::text_field(
            &state.prefix,
            "sidebar-numbering-prefix",
            prefix_placeholder,
            cx,
        )
        .compact();

        let printed_label = text(cx, "pageNumbering.printedAs");
        let printed_field = ui::number_field(
            &state.printed,
            "sidebar-numbering-printed",
            printed_label.clone(),
            text(cx, "common.decrement"),
            text(cx, "common.increment"),
            cx,
        )
        .compact()
        .invalid(numbering.refused())
        .access(Access::when(numbering.numbers(self.page as u32)));

        let start_label = text(cx, "pageNumbering.startAt");
        let start_field = ui::number_field(
            &state.start,
            "sidebar-numbering-start",
            start_label.clone(),
            text(cx, "common.decrement"),
            text(cx, "common.increment"),
            cx,
        )
        .compact()
        .access(Access::when(!prefix_only));

        let field_group = |label: String, control: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(2. * scale))
                .child(
                    div()
                        .text_size(ui::font_px(cx, ui::tokens::FONT_SIZE_XS))
                        .text_color(theme.muted)
                        .child(label),
                )
                .child(control)
        };

        let clear_label = text(cx, "pageNumbering.clear");
        let apply_label = text(cx, "pageNumbering.applyNumbering");

        let apply = Button::primary("sidebar-numbering-apply", apply_label, theme, scale)
            .wide()
            .press(Press::when(
                target_valid,
                cx.listener(|viewer, _: &ClickEvent, _, cx| {
                    viewer.apply_sidebar_numbering(cx);
                }),
            ));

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
                            .message(Voice::Status, summary.clone())
                            .flex_1()
                            .min_w_0()
                            .text_size(ui::font_px(cx, ui::tokens::FONT_SIZE_XS))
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
                            .aria_label(SharedString::from(clear_label.clone()))
                            .keyboard_control(Role::Button, theme)
                            .flex_none()
                            .text_size(ui::font_px(cx, ui::tokens::FONT_SIZE_XS))
                            .text_color(theme.primary)
                            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.clear_sidebar_numbering(window, cx);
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
                .child(field_group(style_label, style_control.into_any_element()))
                .child(field_group(prefix_label, prefix_field.into_any_element()))
                .child(field_group(printed_label, printed_field.into_any_element()))
                .child(field_group(start_label, start_field.into_any_element()))
                .into_any_element(),
            footer,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scope, the range field, the named target and what Apply writes, through the open form.
    #[gpui::test]
    fn the_named_pages_follow_the_selection_and_clear_writes_nothing(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::{
            catalog::Command,
            commands::{Action, Origin},
        };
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
        let unapplied = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| view.read(cx).has_unapplied_numbering(cx))
        };

        // A selection with a gap names no pages, so Apply does nothing.
        assert_eq!(target(cx), (None, String::new()));
        assert!(!unapplied(cx), "the form as it opens");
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
        let selected = cx.update(|_, cx| view.read(cx).rail.selection.clone());
        assert_eq!(selected.iter().copied().collect::<Vec<_>>(), [2, 3]);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let state = viewer.tab.sidebar.as_mut().unwrap().numbering.as_mut();
                let prefix = state.unwrap().prefix.clone();
                prefix.update(cx, |field, cx| {
                    field.replace_text_in_range(None, "A-", window, cx);
                });
                viewer.toggle_sidebar_numbering(cx);
            });
        });
        assert!(unapplied(cx), "a closed form keeps its choices");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_sidebar_numbering(cx);
                viewer.apply_sidebar_numbering(cx);
            })
        });
        settle(cx);
        assert_eq!(labels(cx)[1].as_deref(), Some("A-1"));
        assert!(!unapplied(cx), "the document has them now");
        // The prefix still stands in the form. Neither Undo nor other pages make it new work.
        let show = |action: Action, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.run_action(action, Origin::Toolbar, window, cx)
                })
            });
            settle(cx);
        };
        show(Action::Reader(Command::Undo), cx);
        assert_eq!(labels(cx), before);
        assert!(!unapplied(cx), "the reader took them back");
        show(Action::Reader(Command::Redo), cx);
        assert!(!unapplied(cx));
        view.update(cx, |viewer, cx| viewer.toggle_sidebar_numbering(cx));

        // Selecting another page drops the typed range.
        view.update(cx, |viewer, cx| {
            viewer.rail.selection.clear();
            viewer.rail.selection.toggle(6);
            cx.notify();
        });
        settle(cx);
        assert!(!unapplied(cx), "other pages in a closed form");
        view.update(cx, |viewer, cx| viewer.toggle_sidebar_numbering(cx));
        settle(cx);
        assert_eq!(target(cx), (Some((6, 6)), "6".to_owned()));
        assert!(!unapplied(cx), "other pages in an open form");

        // Clear empties the form, drops the selection, returns to every page and writes no labels.
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx)));
        settle(cx);
        let numbered = labels(cx);
        cx.update(|window, cx| {
            let (prefix, style, start) = view.update(cx, |viewer, _| {
                let sidebar = viewer.tab.sidebar.as_mut().unwrap();
                let state = sidebar.numbering.as_mut().unwrap();
                state.style = 2;
                (
                    state.prefix.clone(),
                    state.style_select.clone(),
                    state.start.clone(),
                )
            });
            style.update(cx, |select, cx| select.set_selected(Some(2), cx));
            start.update(cx, |field, cx| field.set_value(Some(5.), Some(window), cx));
            prefix.update(cx, |field, cx| {
                field.replace_text_in_range(None, "B-", window, cx)
            });
        });
        settle(cx);
        assert!(unapplied(cx));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.clear_sidebar_numbering(window, cx))
        });
        settle(cx);
        cx.update(|_, cx| {
            let sidebar = view.read(cx).tab.sidebar.as_ref().unwrap();
            let state = sidebar.numbering.as_ref().unwrap();
            assert_eq!(state.prefix.read(cx).text(), "");
            assert_eq!(state.style_select.read(cx).selected(), Some(&0));
            assert_eq!((state.style, state.start.read(cx).value()), (0, Some(1.)));
        });
        assert_eq!(labels(cx), numbered);
        assert!(!unapplied(cx), "the reader gave them up");
        assert_eq!(target(cx), (Some((1, 8)), String::new()));
        assert!(cx.update(|_, cx| view.read(cx).rail.selection.is_empty()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The reader sees 57 on page 5 and types that; the first page's number follows.
    #[gpui::test]
    fn the_number_seen_on_the_page_on_screen_sets_the_start_number(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::{Action, Origin};
        use gpui::{EntityInputHandler, VisualTestContext};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("printed-as", cx);
        let show_page = |number: usize, cx: &mut VisualTestContext| {
            view.update(cx, |viewer, cx| {
                viewer.position_page(number);
                cx.notify();
            });
        };
        let settle = |cx: &mut VisualTestContext| {
            for _ in 0..2 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.pages()[0];
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 12];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut meta = edits.metadata().clone();
                meta.labels = Some(metadata::normalize(&[], 12));
                edits.set_metadata(meta).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.run_action(Action::NumberPages, Origin::Toolbar, window, cx);
            });
        });
        settle(cx);
        show_page(5, cx);
        settle(cx);
        let state = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let sidebar = view.read(cx).tab.sidebar.as_ref().unwrap();
                let state = sidebar.numbering.as_ref().unwrap();
                (
                    state.range.clone(),
                    state.printed.clone(),
                    state.start.clone(),
                )
            })
        };
        let (range, printed, start) = state(cx);
        let type_number = |field: &Entity<NumberField>, value: &str, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let field = field.read(cx).field().clone();
                field.update(cx, |field, cx| {
                    field.select_all_text(window, cx);
                    field.replace_text_in_range(None, value, window, cx);
                });
            });
            settle(cx);
        };
        let shown = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| (printed.read(cx).value(), start.read(cx).value()))
        };
        let label = |page: usize, cx: &mut VisualTestContext| {
            cx.update(|_, cx| view.read(cx).document.as_ref().unwrap().labels.label(page))
        };
        let apply = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx)));
            settle(cx);
        };
        assert_eq!(cx.read(|cx| view.read(cx).page), 5);

        type_number(&printed, "57", cx);
        assert_eq!(shown(cx), (Some(57.), Some(53.)));
        // Another page on screen shows the number it gets.
        show_page(6, cx);
        settle(cx);
        assert_eq!(shown(cx), (Some(58.), Some(53.)));
        // The start number follows the range; page 5 stays 57.
        cx.update(|window, cx| {
            range.update(cx, |field, cx| {
                field.replace_text_in_range(None, "3-12", window, cx);
            });
        });
        settle(cx);
        assert_eq!(shown(cx).1, Some(55.));
        apply(cx);
        assert_eq!(label(5, cx).as_deref(), Some("57"));
        assert_eq!(label(3, cx).as_deref(), Some("55"));

        // Page 5 cannot be 2 when numbering starts at page 3, so nothing is written.
        show_page(5, cx);
        settle(cx);
        type_number(&printed, "2", cx);
        let summary = cx.update(|_, cx| {
            let viewer = view.read(cx);
            let state = viewer.tab.sidebar.as_ref().unwrap().numbering.as_ref();
            let numbering = viewer.numbering_snapshot(state.unwrap(), cx).unwrap();
            numbering.summary("", false, cx)
        });
        assert!(summary.contains("starts at page 4"), "{summary}");
        apply(cx);
        assert_eq!(label(5, cx).as_deref(), Some("57"));

        // Start At takes over.
        type_number(&start, "10", cx);
        assert_eq!(shown(cx), (None, Some(10.)));
        apply(cx);
        assert_eq!(label(3, cx).as_deref(), Some("10"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Letters start at 104 at most and Roman numbers at 3999. A number that needs a higher start
    /// is refused, never printed as another one.
    #[gpui::test]
    fn a_number_the_style_cannot_start_from_is_refused(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::{Action, Origin};
        use gpui::{EntityInputHandler, VisualTestContext};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("printed-limit", cx);
        let settle = |cx: &mut VisualTestContext| {
            for _ in 0..2 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
                cx.run_until_parked();
            }
        };
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.pages()[0];
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 12];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut meta = edits.metadata().clone();
                meta.labels = Some(metadata::normalize(&[], 12));
                edits.set_metadata(meta).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.run_action(Action::NumberPages, Origin::Toolbar, window, cx);
            });
        });
        settle(cx);
        view.update(cx, |viewer, cx| {
            viewer.position_page(5);
            cx.notify();
        });
        settle(cx);
        let (printed, start) = cx.update(|_, cx| {
            let sidebar = view.read(cx).tab.sidebar.as_ref().unwrap();
            let state = sidebar.numbering.as_ref().unwrap();
            (state.printed.clone(), state.start.clone())
        });
        // Types the number in the style and applies: what the form says, and pages 1 and 5 after.
        let number =
            |style: &str, field: &Entity<NumberField>, value: &str, cx: &mut VisualTestContext| {
                let style = STYLES
                    .iter()
                    .position(|(name, _)| *name == Some(style))
                    .unwrap();
                cx.update(|window, cx| {
                    view.update(cx, |viewer, _| {
                        let sidebar = viewer.tab.sidebar.as_mut().unwrap();
                        sidebar.numbering.as_mut().unwrap().style = style;
                    });
                    let field = field.read(cx).field().clone();
                    field.update(cx, |field, cx| {
                        field.select_all_text(window, cx);
                        field.replace_text_in_range(None, value, window, cx);
                    });
                });
                settle(cx);
                let said = cx.update(|_, cx| {
                    let viewer = view.read(cx);
                    let state = viewer.tab.sidebar.as_ref().unwrap().numbering.as_ref();
                    let numbering = viewer.numbering_snapshot(state.unwrap(), cx).unwrap();
                    numbering.summary("", true, cx)
                });
                cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx)));
                settle(cx);
                let labels = cx.update(|_, cx| {
                    let labels = &view.read(cx).document.as_ref().unwrap().labels;
                    [1, 5].map(|page| labels.label(page).unwrap_or_else(|| page.to_string()))
                });
                (said, labels)
            };

        let (said, labels) = number("a", &printed, "110", cx);
        assert_eq!(labels, ["1", "5"], "{said}");
        assert!(said.contains("cannot be printed as 110"), "{said}");
        assert!(said.contains("104"), "{said}");
        let (said, labels) = number("R", &printed, "4004", cx);
        assert_eq!(labels, ["1", "5"], "{said}");
        assert!(said.contains("3999"), "{said}");

        // The highest number that fits is printed as typed.
        let (said, labels) = number("a", &printed, "108", cx);
        assert_eq!(labels, ["zzzz", "ddddd"], "{said}");

        // A typed start is brought into the range as in Stable, and the form says so.
        let (said, labels) = number("a", &start, "106", cx);
        assert_eq!(labels, ["zzzz", "ddddd"], "{said}");
        assert!(said.contains("Start adjusted to 104"), "{said}");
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
                assert!(viewer.panel_open(crate::viewport::tab::Panel::Pages));
                let sidebar = viewer.tab.sidebar.as_ref().unwrap();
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
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let style = cx.debug_bounds("sidebar-numbering-style-size").unwrap();
        assert!((px(70.)..px(100.)).contains(&style.size.width), "{style:?}");
        let apply_bounds = cx
            .debug_bounds("sidebar-numbering-apply")
            .expect("sidebar-numbering-apply");
        let form_bounds = cx
            .debug_bounds("sidebar-number-pages-form")
            .expect("sidebar-number-pages-form");
        let opening_bounds = cx
            .debug_bounds("sidebar-opening-page-row")
            .expect("sidebar-opening-page-row");
        assert_eq!(apply_bounds.size.height, px(ui::tokens::CONTROL_HEIGHT_SM));
        assert!(
            apply_bounds.top() >= form_bounds.bottom(),
            "Apply numbering must stand below its fields: apply={apply_bounds:?} form={form_bounds:?}"
        );
        assert!(
            apply_bounds.top() >= opening_bounds.bottom(),
            "Apply numbering must stand below Opening Page: apply={apply_bounds:?} opening={opening_bounds:?}"
        );
        let toggle_tall = cx
            .debug_bounds("sidebar-number-pages-toggle")
            .expect("sidebar-number-pages-toggle");
        cx.simulate_resize(gpui::size(px(1000.), px(420.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let toggle_short = cx
            .debug_bounds("sidebar-number-pages-toggle")
            .expect("sidebar-number-pages-toggle in short window");
        assert!(
            (f32::from(toggle_short.size.height) - f32::from(toggle_tall.size.height)).abs() < 0.5,
            "Number Pages toggle header must not flex-shrink in a short window: tall={toggle_tall:?} short={toggle_short:?}"
        );
        cx.simulate_resize(gpui::size(px(1000.), px(900.)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let state = viewer.tab.sidebar.as_ref().unwrap().numbering.as_ref();
                assert_eq!(
                    state.unwrap().scope(&viewer.rail.selection),
                    Scope::Range,
                    "typing a range must switch numbering scope to Range"
                );
                assert!(
                    viewer.render_sidebar_numbering(true, window, cx).is_some(),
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
                state
                    .start
                    .update(cx, |field, cx| field.set_value(Some(2.), None, cx));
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
        let paging = |on, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let shared = view.read(cx).shared().unwrap().clone();
                shared.update(cx, |doc, cx| {
                    doc.edits.as_mut().unwrap().set_paging(on);
                    cx.notify();
                });
            });
            cx.run_until_parked();
        };
        let click_toggle = |cx: &mut gpui::VisualTestContext| {
            let toggle = cx.debug_bounds("sidebar-number-pages-toggle").unwrap();
            cx.simulate_click(toggle.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        paging(true, cx);
        assert!(cx.debug_bounds("sidebar-opening-page-row").is_some());
        click_toggle(cx);
        assert!(cx.debug_bounds("sidebar-opening-page-row").is_none());
        paging(false, cx);
        click_toggle(cx);
        assert!(cx.debug_bounds("sidebar-opening-page-row").is_some());
        view.update_in(cx, |viewer, _, cx| {
            viewer.become_djvu_for_test(cx);
            viewer.document.as_mut().unwrap().edits = None;
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("sidebar-opening-page-row").is_none());
        click_toggle(cx);
        assert!(cx.debug_bounds("sidebar-opening-page-row").is_none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("sidebar-opening-page-row").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_typed_opening_page_applies_on_enter_as_one_undo_step(cx: &mut gpui::TestAppContext) {
        use crate::{
            history::metadata::{Metadata, Opening},
            shell::commands::{Action, Origin},
        };
        use gpui::{Focusable, VisualTestContext};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("typed-opening", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.pages()[0];
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; 400];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                edits.import_metadata(Metadata {
                    labels: Some(metadata::normalize(&[], 400)),
                    opening: Some(Opening(None)),
                    ..Default::default()
                });
                viewer.commit_edits(edits, cx);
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
        let opening =
            |cx: &mut VisualTestContext| cx.update(|_, cx| view.read(cx).rail_opening_page());
        settle(cx);
        cx.update(|window, cx| {
            let sidebar = view.read(cx).tab.sidebar.as_ref().unwrap();
            let focus = sidebar.numbering.as_ref().unwrap().opening.focus_handle(cx);
            window.focus(&focus, cx);
        });
        settle(cx);
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        cx.simulate_input("300");
        settle(cx);
        assert_eq!(opening(cx), None, "typing alone writes nothing");
        cx.simulate_keystrokes("enter");
        settle(cx);
        assert_eq!(opening(cx), Some(300));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let undo = Action::Reader(crate::shell::catalog::Command::Undo);
                viewer.run_action(undo, Origin::Toolbar, window, cx);
            });
        });
        settle(cx);
        assert_eq!(opening(cx), None, "one Undo takes the whole number back");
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
        shared.update(cx, |doc, cx| {
            let edits = doc.edits.as_mut().unwrap();
            let mut meta = edits.metadata().clone();
            meta.labels = Some(metadata::normalize(&[], 4));
            edits.set_metadata(meta).unwrap();
            cx.notify();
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

    #[gpui::test]
    fn opening_page_number_field_commits_on_panel_switch_and_save(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::{Action, Origin};
        use gpui::EntityInputHandler as _;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("opening-commit", cx);
        cx.update(|window, cx| {
            window.activate_window();
            let shared = view.read(cx).shared().expect("shared").clone();
            shared.update(cx, |shared, cx| {
                shared.edits.as_mut().expect("edits").import_metadata(
                    crate::history::metadata::Metadata {
                        labels: Some(Vec::new()),
                        opening: Some(crate::history::metadata::Opening(None)),
                        ..Default::default()
                    },
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::NumberPages, Origin::Menu, target, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // Type page 2 into the Opening Page NumberField and switch sidebar panel (unmounting it).
        cx.update(|window, cx| {
            let opening_field = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .and_then(|s| s.numbering.as_ref())
                .expect("numbering state")
                .opening
                .read(cx)
                .field()
                .clone();
            let focus = opening_field.focus_handle(cx);
            window.focus(&focus, cx);
            opening_field.update(cx, |f, cx| {
                f.select_all_text(window, cx);
                f.replace_text_in_range(None, "2", window, cx);
            });
            view.update(cx, |viewer, cx| {
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx);
            });
        });
        cx.run_until_parked();

        let opening = cx.read(|cx| {
            view.read(cx)
                .edit_snapshot()
                .unwrap()
                .1
                .metadata()
                .opening
                .and_then(|opening| opening.0)
        });
        assert_eq!(
            opening,
            Some(1),
            "switching sidebar panel must commit typed opening page before unmounting"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_matches_full_replace_across_styles_and_prefixes() {
        let total = 24u32;
        let existing: Vec<LabelRange> = (1..=total)
            .map(|page| LabelRange {
                start_page: page,
                style: Some("D".to_owned()),
                prefix: format!("OLD-{page}-"),
                start_number: u64::from(page),
            })
            .collect();
        for style in 0..STYLES.len() {
            for prefix in ["", "   ", "Ch-", "  App-  ", "§"] {
                for (first, last) in [(1, 1), (1, total), (5, 10), (total, total)] {
                    for start in [1i64, 5, 42, 104, 3999] {
                        let numbering = Numbering {
                            scope: Scope::Range,
                            selection: None,
                            range: format!("{first}-{last}"),
                            style,
                            prefix: prefix.to_owned(),
                            start,
                            printed_as: None,
                            total,
                        };
                        let applied = metadata::replace(
                            total,
                            &existing,
                            first,
                            last,
                            &numbering.replacement(prefix),
                        );
                        let expected = PageLabels::from_ranges(&applied, total as usize)
                            .label(first as usize)
                            .unwrap_or_else(|| first.to_string());
                        assert_eq!(
                            numbering.preview(prefix, first),
                            expected,
                            "mismatch for style={style} prefix={prefix:?} range={first}-{last} start={start}"
                        );
                    }
                }
            }
        }
    }

    #[gpui::test]
    fn numbering_preview_and_apply_work_with_21600_labels(cx: &mut gpui::TestAppContext) {
        use crate::shell::commands::{Action, Origin};

        const PAGES: u32 = 21_600;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("numbering-21600", cx);
        let many_labels: Vec<LabelRange> = (1..=PAGES)
            .map(|page| LabelRange {
                start_page: page,
                style: Some("D".to_owned()),
                prefix: format!("P{page}-"),
                start_number: 1,
            })
            .collect();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.pages()[0];
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![page; PAGES as usize];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let mut meta = edits.metadata().clone();
                meta.labels = Some(many_labels);
                edits.set_metadata(meta).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.run_action(Action::NumberPages, Origin::Toolbar, window, cx);
            });
        });
        cx.run_until_parked();

        // Repeated snapshot + summary evaluations across prefix edits must match the expected
        // preview without cloning or re-normalizing the 21,600 existing label ranges.
        let summaries = cx.update(|_, cx| {
            let viewer = view.read(cx);
            let state = viewer
                .tab
                .sidebar
                .as_ref()
                .and_then(|s| s.numbering.as_ref())
                .expect("numbering state");
            ["C", "CH", "CH-", "CH-1"]
                .into_iter()
                .map(|prefix| {
                    let numbering = viewer.numbering_snapshot(state, cx).expect("snapshot");
                    numbering.summary(prefix, true, cx)
                })
                .collect::<Vec<_>>()
        });
        assert!(summaries[0].ends_with("1 → C1"), "{}", summaries[0]);
        assert!(summaries[1].ends_with("1 → CH1"), "{}", summaries[1]);
        assert!(summaries[2].ends_with("1 → CH-1"), "{}", summaries[2]);
        assert!(summaries[3].ends_with("1 → CH-11"), "{}", summaries[3]);

        // Applying still reads the live labels and updates only the targeted range.
        cx.update(|window, cx| {
            let range = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .numbering
                .as_ref()
                .unwrap()
                .range
                .clone();
            let prefix = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .numbering
                .as_ref()
                .unwrap()
                .prefix
                .clone();
            range.update(cx, |field, cx| field.set_text("1-3", window, cx));
            prefix.update(cx, |field, cx| field.set_text("PRE-", window, cx));
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| viewer.apply_sidebar_numbering(cx));
        });
        cx.run_until_parked();

        let (l1, l3, l4, l_last) = cx.update(|_, cx| {
            let labels = &view.read(cx).document.as_ref().unwrap().labels;
            (
                labels.label(1),
                labels.label(3),
                labels.label(4),
                labels.label(PAGES as usize),
            )
        });
        assert_eq!(l1.as_deref(), Some("PRE-1"));
        assert_eq!(l3.as_deref(), Some("PRE-3"));
        assert_eq!(l4.as_deref(), Some("P4-1"));
        assert_eq!(l_last.as_deref(), Some("P21600-1"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

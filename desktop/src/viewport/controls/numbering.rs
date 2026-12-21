//! Number Pages (M18, section 9.2 "Printed folios"), after `PdfSidebarPageNumbering.vue`: printed labels
//! for the selection, a typed range or every page, in one of the five styles or as a prefix alone, from
//! a start number. Apply is one undoable metadata edit of the shared document, the pages after the target
//! keep their numbering (`replacePageLabelRange`), and Clear returns every page to its ordinal.
//!
//! Every row takes the keyboard: Tab, Up and Down walk them, Left and Right step a choice, typing fills
//! the range, the prefix and the start, Enter or Space activates a row. The preview line shows the
//! target and the first page's label as it would be. The focused prefix field owns text input and undo.
use super::{Dialog, Panel, Viewer};
use crate::{
    field::{self, Field},
    history::metadata::{self, LabelRange},
    page_labels::PageLabels,
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, SharedString, Window, div, prelude::*,
};
use serde_json::json;

const SCOPE: usize = 0;
const RANGE: usize = 1;
const STYLE: usize = 2;
const PREFIX: usize = 3;
const START: usize = 4;
const APPLY: usize = 5;
const CLEAR: usize = 6;
const ROWS: usize = 7;

/// The styles in the predecessor's menu order; `None` is the prefix alone.
const STYLES: [(Option<&str>, &str); 6] = [
    (Some("D"), "pageNumbering.decimal"),
    (Some("r"), "pageNumbering.romanLower"),
    (Some("R"), "pageNumbering.romanUpper"),
    (Some("a"), "pageNumbering.lettersLower"),
    (Some("A"), "pageNumbering.lettersUpper"),
    (None, "pageNumbering.prefixOnly"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scope {
    Selection,
    Range,
    All,
}

pub(super) struct NumberingDialog {
    values: Numbering,
    prefix: Entity<Field>,
    /// The generation of the bytes its pages and labels were read from (T3).
    generation: u64,
    _changed: gpui::Subscription,
}

impl NumberingDialog {
    pub(super) fn new(
        selected: &[usize],
        current: usize,
        total: u32,
        labels: Vec<LabelRange>,
        generation: u64,
        cx: &mut Context<Viewer>,
    ) -> Self {
        let label = text(cx, "pageNumbering.prefix");
        let prefix = cx.new(|cx| Field::prefix(label, cx));
        let changed = cx.observe(&prefix, |_, _, cx| cx.notify());
        Self {
            values: Numbering::new(selected, current, total, labels),
            prefix,
            generation,
            _changed: changed,
        }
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
    /// `selected` are the page list's one-based pages; `labels` the document's ranges.
    fn new(selected: &[usize], current: usize, total: u32, labels: Vec<LabelRange>) -> Self {
        let selection = match (selected.first(), selected.last()) {
            (Some(&first), Some(&last)) if last + 1 - first == selected.len() => {
                Some((first as u32, last as u32))
            }
            _ => None,
        };
        let scope = if selected.is_empty() {
            Scope::All
        } else {
            Scope::Selection
        };
        let range = match selection {
            Some((first, last)) if first == last => first.to_string(),
            Some((first, last)) => format!("{first}-{last}"),
            None => current.to_string(),
        };
        Self {
            scope,
            selection,
            range,
            style: 0,
            start: "1".into(),
            total,
            labels,
        }
    }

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

    fn summary(&self, prefix: &str, cx: &App) -> String {
        let strings = &cx.global::<Settings>().active.strings;
        let Some((first, last)) = self.target() else {
            return strings
                .text(match self.scope {
                    Scope::Selection => "pageNumbering.targetUnavailableNonContiguous",
                    _ => "pageNumbering.targetUnavailableRange",
                })
                .to_owned();
        };
        let range = if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        };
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

    fn step(&mut self, row: usize, forward: bool) {
        let cycle = |value: usize, len: usize| {
            if forward {
                (value + 1) % len
            } else {
                (value + len - 1) % len
            }
        };
        match row {
            SCOPE => {
                let scopes: Vec<Scope> = [Scope::Selection, Scope::Range, Scope::All]
                    .into_iter()
                    .filter(|scope| *scope != Scope::Selection || self.selection.is_some())
                    .collect();
                let at = scopes.iter().position(|s| *s == self.scope).unwrap_or(0);
                self.scope = scopes[cycle(at, scopes.len())];
            }
            STYLE => self.style = cycle(self.style, STYLES.len()),
            START => {
                let start: u64 = self.start.parse().unwrap_or(1);
                self.start = if forward {
                    start.saturating_add(1)
                } else {
                    start.saturating_sub(1).max(1)
                }
                .to_string();
            }
            _ => {}
        }
    }

    fn type_into(&mut self, row: usize, typed: &str) {
        match row {
            RANGE if typed.chars().all(|c| c.is_ascii_digit() || c == '-') => {
                self.range.push_str(typed);
                self.scope = Scope::Range;
            }
            START if typed.chars().all(|c| c.is_ascii_digit()) && self.start.len() < 10 => {
                if self.start == "1" {
                    self.start.clear();
                }
                self.start.push_str(typed);
            }
            _ => {}
        }
    }

    fn erase(&mut self, row: usize) {
        match row {
            RANGE => {
                self.range.pop();
                self.scope = Scope::Range;
            }
            START => {
                self.start.pop();
            }
            _ => {}
        }
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

impl Viewer {
    fn focus_numbering(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Numbering(d),
            selected,
            focus,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        *selected = index;
        if index == PREFIX {
            window.focus(&d.prefix.focus_handle(cx), cx);
        } else {
            window.focus(focus, cx);
        }
        cx.notify();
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

    pub(super) fn numbering_row(
        &mut self,
        index: usize,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_numbering(index, window, cx);
        let Some(Dialog {
            panel: Panel::Numbering(d),
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        let generation = d.generation;
        let numbering = &mut d.values;
        match index {
            SCOPE | STYLE | START => numbering.step(index, delta >= 0),
            APPLY => {
                let Some((first, last)) = numbering.target() else {
                    return;
                };
                let Some(replacement) = d
                    .prefix
                    .read(cx)
                    .entry()
                    .map(|prefix| numbering.replacement(prefix))
                else {
                    return;
                };
                let total = numbering.total;
                self.dismiss(window, cx);
                if self.targets_current(generation, cx) {
                    self.apply_label_range(total, first, last, &replacement, cx);
                }
            }
            CLEAR => {
                let labels = metadata::normalize(&[], numbering.total);
                self.dismiss(window, cx);
                if self.targets_current(generation, cx) {
                    self.set_labels("clear", labels, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn numbering_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let Some(Dialog {
            panel: Panel::Numbering(d),
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        let selected = *selected;
        let numbering = &mut d.values;
        match key {
            "escape" => self.dismiss(window, cx),
            "tab" | "down" | "up" => {
                let back = key == "up" || (key == "tab" && m.shift);
                let next = (selected + if back { ROWS - 1 } else { 1 }) % ROWS;
                self.focus_numbering(next, window, cx);
            }
            _ if selected == PREFIX => return true,
            "left" | "right" if matches!(selected, SCOPE | STYLE | START) => {
                numbering.step(selected, key == "right")
            }
            "backspace" => numbering.erase(selected),
            "enter" if !event.is_held && matches!(selected, RANGE | START) => {
                self.focus_numbering(APPLY, window, cx)
            }
            "enter" | "space" if !event.is_held => self.numbering_row(selected, 1, window, cx),
            _ if !m.control && !m.platform && !m.alt => {
                if let Some(typed) = event.keystroke.key_char.as_deref() {
                    numbering.type_into(selected, typed);
                }
            }
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn numbering_overlay(
        &self,
        dialog: &Dialog,
        _: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Panel::Numbering(d) = &dialog.panel else {
            return div().into_any_element();
        };
        let numbering = &d.values;
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let title = text(cx, "pageNumbering.numberPages");
        let scope = match numbering.scope {
            Scope::Selection => text(cx, "pageNumbering.scopeSelection"),
            Scope::Range => text(cx, "pageNumbering.scopeRange"),
            Scope::All => {
                text(cx, "pageNumbering.scopeAll").replace("{count}", &numbering.total.to_string())
            }
        };
        let rows: [(String, String, bool); ROWS] = [
            (text(cx, "pageNumbering.applyTo"), scope, true),
            (
                text(cx, "pageNumbering.pageRange"),
                numbering.range.clone(),
                false,
            ),
            (
                text(cx, "pageNumbering.style"),
                text(cx, STYLES[numbering.style].1),
                true,
            ),
            (text(cx, "pageNumbering.prefix"), String::new(), false),
            (
                text(cx, "pageNumbering.startAt"),
                numbering.start.clone(),
                true,
            ),
            (
                text(cx, "pageNumbering.applyNumbering"),
                String::new(),
                false,
            ),
            (text(cx, "pageNumbering.clear"), String::new(), false),
        ];
        let mut list = div()
            .id("numbering-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .gap_1();
        for (index, (label, value, stepped)) in rows.into_iter().enumerate() {
            let selected = index == dialog.selected;
            if index == PREFIX {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded_md()
                        .px_2()
                        .gap_3()
                        .when(selected, |row| row.bg(theme.selected))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                                viewer.focus_numbering(PREFIX, window, cx);
                            }),
                        )
                        .capture_action(cx.listener(|viewer, _: &field::Up, window, cx| {
                            cx.stop_propagation();
                            viewer.focus_numbering(STYLE, window, cx)
                        }))
                        .capture_action(cx.listener(|viewer, _: &field::Down, window, cx| {
                            cx.stop_propagation();
                            viewer.focus_numbering(START, window, cx)
                        }))
                        .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                            viewer.focus_numbering(APPLY, window, cx)
                        }))
                        .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                            viewer.dismiss(window, cx)
                        }))
                        .child(div().min_w_0().whitespace_normal().child(label))
                        .child(d.prefix.clone()),
                );
                continue;
            }
            let disabled = index == APPLY && numbering.target().is_none();
            list = list.child(
                div()
                    .id(("numbering-row", index))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{label} {value}")))
                    .aria_selected(selected)
                    .when(selected, |s| s.bg(theme.selected).aria_active_descendant())
                    .when(disabled, |s| s.opacity(0.45))
                    .flex()
                    .justify_between()
                    .items_center()
                    .rounded_md()
                    .px_2()
                    .py_2()
                    .gap_3()
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .child(div().min_w_0().whitespace_normal().child(label))
                    .child(div().text_color(theme.primary).child(if stepped {
                        format!("‹ {value} ›")
                    } else {
                        value
                    }))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.numbering_row(index, 1, window, cx)
                    })),
            );
        }
        let summary = numbering.summary(d.prefix.read(cx).text(), cx);
        let entity = cx.entity();
        crate::ui::Dialog::new(&dialog.focus, title)
            .panel_layout()
            .keyboard(false)
            .on_dismiss(text(cx, "common.close"), move |window, cx| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            })
            .child(list)
            .child(
                div()
                    .id("numbering-summary")
                    .role(Role::Status)
                    .aria_label(SharedString::from(summary.clone()))
                    .text_sm()
                    .whitespace_normal()
                    .text_color(if numbering.target().is_some() {
                        theme.muted
                    } else {
                        theme.warning
                    })
                    .child(summary),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_follows_the_scope_and_apply_keeps_the_numbering_after_it() {
        let dialog = Numbering::new(&[2, 3, 4], 1, 10, metadata::normalize(&[], 10));
        assert_eq!(dialog.scope, Scope::Selection);
        assert_eq!(dialog.target(), Some((2, 4)));
        let applied = dialog.applied("A-").unwrap();
        let labels = PageLabels::from_ranges(&applied, 10);
        assert_eq!(labels.label(2).as_deref(), Some("A-1"));
        assert_eq!(labels.label(5).as_deref(), Some("5"));
        // A broken selection names no target; a typed range does.
        let mut broken = Numbering::new(&[2, 5], 1, 10, Vec::new());
        assert_eq!(broken.target(), None);
        broken.erase(RANGE);
        broken.type_into(RANGE, "7-9");
        assert_eq!(
            (broken.scope, broken.target()),
            (Scope::Range, Some((7, 9)))
        );
        assert_eq!(parse_range("9-7", 10), None);
        assert_eq!(parse_range("11", 10), None);
        // Roman from 2 on every page.
        let mut all = Numbering::new(&[], 1, 3, Vec::new());
        all.step(STYLE, true);
        all.start = "2".into();
        let labels = PageLabels::from_ranges(&all.applied("").unwrap(), 3);
        assert_eq!(labels.label(1).as_deref(), Some("ii"));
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

        // Open Number Pages in both linked views BEFORE either applies:
        // A targets page 1 with "INTRO-"; B targets page 3 with "APP-".
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(1);
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::NumberPages, Origin::Menu, target, window, cx);
                let Some(Dialog {
                    panel: Panel::Numbering(d),
                    ..
                }) = &viewer.controls.dialog
                else {
                    panic!("A numbering dialog open");
                };
                d.prefix
                    .update(cx, |field, cx| field.set_text("INTRO-", window, cx));
            });
            b.update(cx, |viewer, cx| {
                viewer.rail.selection.toggle(3);
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::NumberPages, Origin::Menu, target, window, cx);
                let Some(Dialog {
                    panel: Panel::Numbering(d),
                    ..
                }) = &viewer.controls.dialog
                else {
                    panic!("B numbering dialog open");
                };
                d.prefix
                    .update(cx, |field, cx| field.set_text("APP-", window, cx));
            });
        });

        // Apply A, then apply B.
        cx.update(|window, cx| {
            a.update(cx, |viewer, cx| viewer.numbering_row(APPLY, 1, window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            b.update(cx, |viewer, cx| viewer.numbering_row(APPLY, 1, window, cx));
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

//! One-based physical pages for offline output, printing, DjVu conversion, and DOCX export.
//! A printed page label is never a page index.
use super::{Action, Command, Dialog, Panel, Viewer};
use crate::{
    field::{self, Field},
    layout::ViewMode,
    ocr::chooser,
    output::{Conversion, Export, Format, Orientation, Print},
    shell::{catalog::Strings, settings::Settings, theme::Theme},
    ui::tokens::PRINT_DIALOG_MAX_WIDTH,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, SharedString, Window, div, prelude::*, px,
};
use std::collections::BTreeSet;

/// Materialization cap matching Stable `PRINT_PAGE_RANGE_MATERIALIZATION_LIMIT`.
const MAX_MATERIALIZED_PAGES: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    All,
    Current,
    Selected,
    Range,
    Format,
    Layout,
    Orientation,
    Conversion,
    AdvancedRaster,
    Bookmarks,
    Apply,
    Cancel,
}

impl Row {
    fn cycles(self) -> bool {
        matches!(
            self,
            Self::Format | Self::Conversion | Self::Layout | Self::Orientation
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Docx,
    File(Format),
    Print(Print),
}

pub(super) struct OutputDialog {
    target: Target,
    scope: Row,
    total: u32,
    current: u32,
    selection: Vec<u32>,
    /// The generation of the bytes the pages above were chosen on (T3).
    generation: u64,
    field: Entity<Field>,
    conversion: Conversion,
    advanced_open: bool,
    bookmarks: bool,
    has_bookmarks: bool,
    file_name: String,
    source_dpi: Option<u32>,
    error: bool,
    _range_change: gpui::Subscription,
}

/// Parses a typed physical page range matching Stable `parsePrintPageRangeInput`:
/// - accepts hyphen `-`, en dash `–`, em dash `—`, and `..` range separators
/// - accepts reversed ranges (`5-2` -> `2..=5`)
/// - deduplicates and sorts ascending within `1..=total`
/// - returns `None` for empty input, out-of-bounds, malformed syntax, or >100,000 pages
pub(crate) fn typed_pages(text: &str, total: u32) -> Option<Vec<u32>> {
    if total == 0 {
        return None;
    }
    let normalized = text.trim().replace(['–', '—'], "-").replace("..", "-");
    if normalized.is_empty() {
        return None;
    }
    let parts: Vec<&str> = normalized
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut pages = BTreeSet::new();
    for part in parts {
        let compact: String = part.chars().filter(|c| !c.is_whitespace()).collect();
        let (first, second) = match compact.split_once('-') {
            Some((a, b)) => {
                if a.is_empty()
                    || b.is_empty()
                    || b.contains('-')
                    || !a.bytes().all(|byte| byte.is_ascii_digit())
                    || !b.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return None;
                }
                (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)
            }
            None => {
                if !compact.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                let page = compact.parse::<u32>().ok()?;
                (page, page)
            }
        };
        if first < 1 || first > total || second < 1 || second > total {
            return None;
        }
        let start = first.min(second);
        let end = first.max(second);
        let span = (end - start) as usize + 1;
        if pages.len().saturating_add(span) > MAX_MATERIALIZED_PAGES {
            return None;
        }
        for page in start..=end {
            pages.insert(page);
        }
    }
    (!pages.is_empty()).then(|| pages.into_iter().collect())
}

fn layout_key(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Single => "print.layoutSingle",
        ViewMode::Facing => "print.layoutFacing",
        ViewMode::FacingFirstSingle => "print.layoutFacingFirstSingle",
    }
}

fn orientation_key(orientation: Orientation) -> &'static str {
    match orientation {
        Orientation::Auto => "print.orientationAuto",
        Orientation::Portrait => "print.orientationPortrait",
        Orientation::Landscape => "print.orientationLandscape",
    }
}

/// Formats Stable's `print.summary` for the selected page count, layout, and orientation (§7).
pub(crate) fn print_summary(s: &Strings, print: Print, selected_pages: usize) -> String {
    let layout = s.text(layout_key(print.layout));
    let orientation = s.text(orientation_key(print.orientation));
    s.count("print.summary", selected_pages)
        .replace("{layout}", layout)
        .replace("{orientation}", orientation)
}

impl OutputDialog {
    fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::All, Row::Current];
        if !self.selection.is_empty() {
            rows.push(Row::Selected);
        }
        rows.push(Row::Range);
        match self.target {
            Target::File(Format::Pdf) => {
                rows.extend([Row::Conversion, Row::AdvancedRaster, Row::Bookmarks]);
            }
            Target::Docx | Target::File(Format::MultipageTiff) => {}
            Target::Print(_) => rows.extend([Row::Layout, Row::Orientation]),
            Target::File(Format::Png | Format::Jpeg | Format::Tiff) => rows.push(Row::Format),
        }
        rows.extend([Row::Apply, Row::Cancel]);
        rows
    }

    pub(super) fn ids(&self) -> Vec<String> {
        self.rows().into_iter().map(|r| format!("{r:?}")).collect()
    }

    fn title(&self) -> &'static str {
        match self.target {
            Target::Docx => "toolbar.exportDocx",
            Target::File(Format::Pdf) => "djvu.convertDialog.title",
            Target::File(Format::MultipageTiff) => "menu.exportMultiPageTiff",
            Target::Print(_) => "print.title",
            Target::File(_) => "menu.exportImages",
        }
    }

    fn caption(&self, row: Row, s: &Strings) -> String {
        let print = matches!(self.target, Target::Print(_));
        match row {
            Row::All => s
                .text(if print {
                    "print.scopeAll"
                } else {
                    "export.scopeAll"
                })
                .replace("{count}", &self.total.to_string()),
            Row::Current => s
                .text(if print {
                    "print.scopeCurrent"
                } else {
                    "export.scopeCurrent"
                })
                .replace("{page}", &self.current.to_string()),
            Row::Selected => s
                .text(if print {
                    "print.scopeSelected"
                } else {
                    "export.scopeSelected"
                })
                .replace("{count}", &self.selection.len().to_string()),
            Row::Range => s
                .text(if print {
                    "print.scopeRange"
                } else {
                    "export.scopeRange"
                })
                .to_owned(),
            Row::Format => match self.target {
                Target::File(Format::Png) => "PNG",
                Target::File(Format::Jpeg) => "JPEG",
                _ => "TIFF",
            }
            .to_owned(),
            Row::Layout | Row::Orientation => {
                let Target::Print(options) = self.target else {
                    unreachable!()
                };
                let (label, choice) = if row == Row::Layout {
                    ("print.layoutLabel", layout_key(options.layout))
                } else {
                    (
                        "print.orientationLabel",
                        orientation_key(options.orientation),
                    )
                };
                format!("{} · {}", s.text(label), s.text(choice))
            }
            Row::Conversion => s.text(self.conversion.label()).to_owned(),
            Row::AdvancedRaster => s.text("djvu.convertDialog.advancedRaster").to_owned(),
            Row::Bookmarks => s.text("djvu.convertDialog.preserveBookmarks").to_owned(),
            Row::Apply => s
                .text(match self.target {
                    Target::Docx => "toolbar.exportDocx",
                    Target::File(Format::MultipageTiff) => "export.exportTiffAction",
                    Target::File(Format::Pdf) => "djvu.convertToPdf",
                    Target::Print(_) => "print.action",
                    Target::File(_) => "export.exportImagesAction",
                })
                .to_owned(),
            Row::Cancel => s.text("common.cancel").to_owned(),
        }
    }

    fn pages(&self, cx: &App) -> Option<Vec<u32>> {
        match self.scope {
            Row::Current => Some(vec![self.current]),
            Row::Selected => Some(self.selection.clone()),
            Row::All if self.total as usize <= MAX_MATERIALIZED_PAGES => {
                Some((1..=self.total).collect())
            }
            Row::Range => typed_pages(self.field.read(cx).text(), self.total),
            _ => None,
        }
    }

    fn range_is_empty(&self, cx: &App) -> bool {
        self.scope == Row::Range && self.field.read(cx).text().trim().is_empty()
    }

    fn range_has_syntax_error(&self, cx: &App) -> bool {
        self.scope == Row::Range && !self.range_is_empty(cx) && self.pages(cx).is_none()
    }

    fn export_summary(&self, s: &Strings, cx: &App) -> String {
        match self.scope {
            Row::All => s
                .text("export.summaryAll")
                .replace("{count}", &self.total.to_string()),
            Row::Current => s
                .text("export.summaryCurrent")
                .replace("{page}", &self.current.to_string()),
            Row::Selected => s
                .text("export.summarySelected")
                .replace("{count}", &self.selection.len().to_string()),
            Row::Range => match self.pages(cx) {
                Some(pages) => s
                    .text("export.summaryRange")
                    .replace("{count}", &pages.len().to_string()),
                None => s.text("export.summaryRangeHint").to_owned(),
            },
            _ => String::new(),
        }
    }
}

impl Viewer {
    pub(in crate::viewport) fn open_output(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match action {
            Action::Reader(Command::Print) => Target::Print(Print {
                layout: self.view_mode,
                orientation: Orientation::Auto,
            }),
            Action::Reader(Command::ExportDocx) => Target::Docx,
            Action::ExportTiff => Target::File(Format::MultipageTiff),
            Action::ExportImages => Target::File(Format::Png),
            Action::ConvertDjvu => Target::File(Format::Pdf),
            _ => return,
        };
        let total = self.pages().len() as u32;
        if total == 0 {
            return;
        }
        let selection: Vec<_> = self
            .rail
            .selection
            .pages
            .iter()
            .copied()
            .filter(|p| (1..=total as usize).contains(p))
            .map(|p| p as u32)
            .collect();
        let print = matches!(target, Target::Print(_));
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text(if print {
                "print.scopeRange"
            } else {
                "export.scopeRange"
            })
            .to_owned();
        let field = cx.new(|cx| Field::range(label, cx));
        let range_change = cx.observe(&field, |viewer, _, cx| {
            if let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &mut viewer.controls.dialog
            {
                if dialog.error && (dialog.pages(cx).is_some() || dialog.range_is_empty(cx)) {
                    dialog.error = false;
                }
                cx.notify();
            }
        });
        let scope = if matches!(target, Target::File(Format::Pdf)) || selection.is_empty() {
            Row::All
        } else {
            Row::Selected
        };
        let (source_dpi, has_bookmarks) = match self.document.as_ref().map(|doc| &doc.source) {
            Some(super::Source::Djvu(djvu)) => (djvu.source_dpi, !djvu.outline.is_empty()),
            _ => (None, false),
        };
        let file_name = self
            .shared()
            .map(|doc| doc.read(cx).name())
            .unwrap_or_else(|| {
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("djvu.documentFallback")
                    .to_owned()
            });
        let dialog = OutputDialog {
            target,
            scope,
            selection,
            generation: self.shown_generation(),
            field,
            total,
            current: self.page.clamp(1, total as usize) as u32,
            conversion: Conversion::default(),
            advanced_open: false,
            bookmarks: has_bookmarks,
            has_bookmarks,
            file_name,
            source_dpi,
            error: false,
            _range_change: range_change,
        };
        self.rested = false;
        self.show_panel(Panel::Output(Box::new(dialog)), window, cx);
    }

    fn set_print_layout(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if let Some(Dialog {
            panel: Panel::Output(dialog),
            ..
        }) = &mut self.controls.dialog
            && let Target::Print(options) = &mut dialog.target
        {
            options.layout = mode;
            cx.notify();
        }
    }

    fn set_print_orientation(&mut self, orientation: Orientation, cx: &mut Context<Self>) {
        if let Some(Dialog {
            panel: Panel::Output(dialog),
            ..
        }) = &mut self.controls.dialog
            && let Target::Print(options) = &mut dialog.target
        {
            options.orientation = orientation;
            cx.notify();
        }
    }

    fn set_conversion_preset(&mut self, preset: Conversion, cx: &mut Context<Self>) {
        if let Some(Dialog {
            panel: Panel::Output(dialog),
            ..
        }) = &mut self.controls.dialog
        {
            if !preset.is_compact() {
                dialog.advanced_open = true;
            }
            dialog.conversion = preset;
            cx.notify();
        }
    }

    fn choose_row(&mut self, row: Row, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog {
            panel: Panel::Output(d),
            focus,
            selected,
            ..
        }) = &mut self.controls.dialog
        else {
            return;
        };
        let rows = d.rows();
        let Some(index) = rows.iter().position(|r| *r == row) else {
            return;
        };
        *selected = index;
        d.error = false;
        window.focus(focus, cx);
        match row {
            Row::All | Row::Current | Row::Selected | Row::Range => {
                d.scope = row;
                if row == Row::Range {
                    window.focus(&d.field.focus_handle(cx), cx);
                }
            }
            Row::Format => {
                let Target::File(format) = &mut d.target else {
                    unreachable!()
                };
                *format = chooser::step(&[Format::Png, Format::Jpeg, Format::Tiff], *format, delta);
            }
            Row::Layout | Row::Orientation => {
                let Target::Print(options) = &mut d.target else {
                    unreachable!()
                };
                if row == Row::Layout {
                    options.layout = chooser::step(
                        &[
                            ViewMode::Single,
                            ViewMode::Facing,
                            ViewMode::FacingFirstSingle,
                        ],
                        options.layout,
                        delta,
                    );
                } else {
                    options.orientation = chooser::step(
                        &[
                            Orientation::Auto,
                            Orientation::Portrait,
                            Orientation::Landscape,
                        ],
                        options.orientation,
                        delta,
                    );
                }
            }
            Row::Conversion => {
                d.conversion = chooser::step(
                    &[
                        Conversion::CompactSmall,
                        Conversion::CompactBalanced,
                        Conversion::CompactArchival,
                        Conversion::Original,
                        Conversion::Half,
                        Conversion::Quarter,
                    ],
                    d.conversion,
                    delta,
                );
                if !d.conversion.is_compact() {
                    d.advanced_open = true;
                }
            }
            Row::AdvancedRaster => {
                d.advanced_open = !d.advanced_open;
            }
            Row::Bookmarks => {
                if d.has_bookmarks {
                    d.bookmarks = !d.bookmarks;
                }
            }
            Row::Cancel => self.dismiss(window, cx),
            Row::Apply => {
                let Some(pages) = d.pages(cx) else {
                    d.error = true;
                    if d.scope == Row::Range {
                        window.focus(&d.field.focus_handle(cx), cx);
                    }
                    cx.notify();
                    return;
                };
                let (target, conversion, bookmarks) =
                    (d.target, d.conversion, d.bookmarks && d.has_bookmarks);
                let generation = d.generation;
                self.dismiss(window, cx);
                match target {
                    Target::Docx => self.export_docx_pages(pages, generation, cx),
                    Target::File(format) => self.choose_output(
                        Export {
                            format,
                            pages,
                            conversion,
                            bookmarks,
                        },
                        generation,
                        window,
                        cx,
                    ),
                    Target::Print(print) => self.start_print(print, pages, generation, window, cx),
                }
            }
        }
        cx.notify();
    }

    pub(super) fn output_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Dialog {
            panel: Panel::Output(d),
            focus,
            selected,
            scroll,
            ..
        }) = &mut self.controls.dialog
        else {
            return false;
        };
        let rows = d.rows();
        let key = event.keystroke.key.as_str();
        let in_field = d.field.focus_handle(cx).is_focused(window);
        let row = rows[(*selected).min(rows.len().saturating_sub(1))];
        match key {
            "escape" => self.dismiss(window, cx),
            "tab" | "down" | "up" if !in_field || key == "tab" => {
                let back = key == "up" || (key == "tab" && event.keystroke.modifiers.shift);
                *selected = (*selected + if back { rows.len() - 1 } else { 1 }) % rows.len();
                scroll.scroll_to_item(*selected);
                window.focus(focus, cx);
            }
            "left" | "right" if !in_field && row.cycles() => {
                self.choose_row(row, if key == "left" { -1 } else { 1 }, window, cx)
            }
            "enter" | "space" if !in_field && !event.is_held => self.choose_row(row, 1, window, cx),
            _ => {}
        }
        cx.notify();
        true
    }

    pub(super) fn output_overlay(
        &self,
        dialog: &Dialog,
        d: &OutputDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let s = settings.active.strings.clone();
        let scale = settings.active.scale();
        let title = s.text(d.title()).to_owned();
        let print = matches!(d.target, Target::Print(_));
        let djvu = matches!(d.target, Target::File(Format::Pdf));
        let selected_pages = d.pages(cx);
        let can_apply = selected_pages.is_some();
        let show_range_error = d.error || d.range_has_syntax_error(cx);

        let max_body_height = (f32::from(window.viewport_size().height) - 160.0).max(160.0);
        let mut body = div()
            .id("output-rows")
            .role(Role::Group)
            .flex()
            .flex_col()
            .flex_1()
            .gap_2()
            .min_h_0()
            .max_h(px(max_body_height))
            .overflow_y_scroll()
            .track_scroll(&dialog.scroll)
            .track_focus(&dialog.focus);

        // DjVu conversion metadata header (file, page count, source resolution DPI).
        if djvu {
            let dpi_text = d
                .source_dpi
                .map(|dpi| format!("{dpi} {}", s.text("common.unitDpi")))
                .unwrap_or_else(|| "—".to_owned());
            let meta_row = |label_key: &'static str, value: String| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .text_color(theme.muted)
                            .child(s.text(label_key).to_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text)
                            .child(value),
                    )
            };
            body = body.child(
                div()
                    .id("djvu-convert-meta")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.chrome)
                    .px_3()
                    .py_2()
                    .child(meta_row("djvu.convertDialog.file", d.file_name.clone()))
                    .child(meta_row("djvu.convertDialog.pages", d.total.to_string()))
                    .child(meta_row("djvu.convertDialog.sourceResolution", dpi_text)),
            );
        }

        // Page scope radio group (All / Current / Selected / Range).
        let scope_label = s
            .text(if print {
                "print.scopeLabel"
            } else {
                "export.scopeLabel"
            })
            .to_owned();
        let mut scope_group = div()
            .id("output-scope-group")
            .role(Role::Group)
            .aria_label(SharedString::from(scope_label.clone()))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(scope_label),
            );
        let rows = d.rows();
        for row in [Row::All, Row::Current, Row::Selected, Row::Range] {
            let Some(i) = rows.iter().position(|r| *r == row) else {
                continue;
            };
            let checked = d.scope == row;
            let label = d.caption(row, &s);
            let button = div()
                .id(("output-row", i))
                .role(Role::Button)
                .aria_label(SharedString::from(label.clone()))
                .aria_selected(checked)
                .when(dialog.selected == i, |el| {
                    el.bg(theme.selected).aria_active_descendant()
                })
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .rounded_md()
                .px_3()
                .py_1p5()
                .gap_2()
                .cursor_pointer()
                .hover(move |el| el.bg(theme.selected))
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.choose_row(row, 1, window, cx)
                }))
                .child(div().min_w_0().whitespace_normal().child(label))
                .child(
                    div()
                        .text_color(theme.primary)
                        .child(if checked { "✓" } else { "" }),
                );
            scope_group = scope_group.child(button);
            if row == Row::Range && d.scope == Row::Range {
                scope_group = scope_group
                    .child(div().flex_none().pl_3().child(d.field.clone()))
                    .child(
                        div().pl_3().text_sm().text_color(theme.muted).child(
                            s.text(if print {
                                "print.rangePlaceholder"
                            } else {
                                "export.rangePlaceholder"
                            })
                            .to_owned(),
                        ),
                    );
                if show_range_error {
                    let error = s
                        .text(if print {
                            "print.invalidRange"
                        } else {
                            "export.invalidRange"
                        })
                        .to_owned();
                    scope_group = scope_group.child(
                        div()
                            .id("output-error")
                            .role(Role::Alert)
                            .aria_label(SharedString::from(error.clone()))
                            .pl_3()
                            .text_sm()
                            .text_color(theme.warning)
                            .whitespace_normal()
                            .child(error),
                    );
                }
            }
        }
        body = body.child(scope_group);

        // Print dialog: 2:1 Layout (2/3) vs Orientation (1/3) grid + live summary + system hint.
        if let Target::Print(options) = d.target {
            let mut layout_col = div()
                .id("print-layout-group")
                .role(Role::Group)
                .aria_label(SharedString::from(s.text("print.layoutLabel").to_owned()))
                .flex_basis(gpui::relative(2.0 / 3.0))
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child(s.text("print.layoutLabel").to_owned()),
                );
            for (idx, mode) in [
                ViewMode::Single,
                ViewMode::Facing,
                ViewMode::FacingFirstSingle,
            ]
            .into_iter()
            .enumerate()
            {
                let selected = options.layout == mode;
                let label = s.text(layout_key(mode)).to_owned();
                layout_col = layout_col.child(
                    div()
                        .id(("print-layout-option", idx))
                        .role(Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .aria_selected(selected)
                        .rounded_md()
                        .border_1()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .when(selected, |el| el.bg(theme.selected))
                        .px_2p5()
                        .py_1p5()
                        .cursor_pointer()
                        .hover(move |el| el.bg(theme.selected))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.set_print_layout(mode, cx);
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(if selected { theme.primary } else { theme.text })
                                .child(label),
                        ),
                );
            }

            let mut orient_col = div()
                .id("print-orientation-group")
                .role(Role::Group)
                .aria_label(SharedString::from(
                    s.text("print.orientationLabel").to_owned(),
                ))
                .flex_basis(gpui::relative(1.0 / 3.0))
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child(s.text("print.orientationLabel").to_owned()),
                );
            for (idx, orientation) in [
                Orientation::Auto,
                Orientation::Portrait,
                Orientation::Landscape,
            ]
            .into_iter()
            .enumerate()
            {
                let selected = options.orientation == orientation;
                let label = s.text(orientation_key(orientation)).to_owned();
                orient_col = orient_col.child(
                    div()
                        .id(("print-orientation-option", idx))
                        .role(Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .aria_selected(selected)
                        .rounded_md()
                        .border_1()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .when(selected, |el| el.bg(theme.selected))
                        .px_2p5()
                        .py_1p5()
                        .cursor_pointer()
                        .hover(move |el| el.bg(theme.selected))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.set_print_orientation(orientation, cx);
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .text_color(if selected { theme.primary } else { theme.text })
                                .child(label),
                        ),
                );
            }

            let count = selected_pages.as_ref().map_or(0, Vec::len);
            let summary = print_summary(&s, options, count);
            let hint = s.text("print.systemDialogHint").to_owned();

            body = body
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .py_2()
                        .border_t_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(layout_col)
                        .child(orient_col),
                )
                .child(
                    div()
                        .id("print-summary")
                        .role(Role::Status)
                        .aria_label(SharedString::from(summary.clone()))
                        .text_sm()
                        .text_color(theme.text)
                        .whitespace_normal()
                        .child(summary),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(hint),
                );
        }

        // DjVu Convert dialog: 3 compact presets + Recommended badge, collapsible Advanced raster,
        // and Preserve Bookmarks toggle.
        if djvu {
            let method_label = s.text("djvu.convertDialog.method").to_owned();
            let recommended_word = s.text("djvu.convertDialog.recommended").to_owned();
            let size_note = s
                .text("djvu.convertDialog.sourceDetailCompactSizeNote")
                .to_owned();
            let mut presets = div()
                .id("djvu-compact-presets")
                .role(Role::Group)
                .aria_label(SharedString::from(method_label.clone()))
                .flex()
                .flex_col()
                .gap_1()
                .pt_1()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child(method_label),
                );
            for (idx, preset) in Conversion::COMPACT_ALL.into_iter().enumerate() {
                let selected = d.conversion == preset;
                let label = s.text(preset.label()).to_owned();
                let desc = format!("{} · {size_note}", s.text(preset.description()));
                presets = presets.child(
                    div()
                        .id(("djvu-compact-preset", idx))
                        .role(Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .aria_selected(selected)
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .rounded_md()
                        .border_1()
                        .border_color(if selected {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .when(selected, |el| el.bg(theme.selected))
                        .px_3()
                        .py_1p5()
                        .cursor_pointer()
                        .hover(move |el| el.bg(theme.selected))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.set_conversion_preset(preset, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().font_weight(FontWeight::MEDIUM).child(label))
                                        .when(preset == Conversion::CompactBalanced, |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(theme.primary)
                                                    .text_color(theme.chrome)
                                                    .text_xs()
                                                    .child(recommended_word.clone()),
                                            )
                                        }),
                                )
                                .child(div().text_color(theme.primary).child(if selected {
                                    "✓"
                                } else {
                                    ""
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .child(desc),
                        ),
                );
            }

            let adv_label = s.text("djvu.convertDialog.advancedRaster").to_owned();
            let adv_toggle = div()
                .id("djvu-advanced-toggle")
                .role(Role::Button)
                .aria_label(SharedString::from(adv_label.clone()))
                .aria_selected(d.advanced_open)
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .px_2()
                .py_1()
                .cursor_pointer()
                .hover(move |el| el.bg(theme.selected))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                    viewer.choose_row(Row::AdvancedRaster, 1, window, cx);
                }))
                .child(if d.advanced_open { "▾" } else { "▸" })
                .child(div().text_sm().text_color(theme.muted).child(adv_label));
            presets = presets.child(adv_toggle);

            if d.advanced_open {
                let mut direct_group = div()
                    .id("djvu-direct-presets")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pl_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted)
                            .whitespace_normal()
                            .child(s.text("djvu.convertDialog.advancedRasterHint").to_owned()),
                    );
                for (idx, preset) in Conversion::DIRECT_ALL.into_iter().enumerate() {
                    let selected = d.conversion == preset;
                    let dpi_suffix = d.source_dpi.map(|dpi| {
                        let out_dpi = (dpi / preset.subsample()).max(1);
                        format!(" · {out_dpi} {}", s.text("common.unitDpi"))
                    });
                    let title_line = format!(
                        "{}{}",
                        s.text(preset.label()),
                        dpi_suffix.unwrap_or_default()
                    );
                    let desc = s.text(preset.description()).to_owned();
                    direct_group = direct_group.child(
                        div()
                            .id(("djvu-direct-preset", idx))
                            .role(Role::Button)
                            .aria_label(SharedString::from(title_line.clone()))
                            .aria_selected(selected)
                            .flex()
                            .items_center()
                            .justify_between()
                            .rounded_md()
                            .border_1()
                            .border_color(if selected {
                                theme.primary
                            } else {
                                theme.border
                            })
                            .when(selected, |el| el.bg(theme.selected))
                            .px_3()
                            .py_1p5()
                            .cursor_pointer()
                            .hover(move |el| el.bg(theme.selected))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                viewer.set_conversion_preset(preset, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_sm().child(title_line))
                                    .child(div().text_xs().text_color(theme.muted).child(desc)),
                            )
                            .child(div().text_color(theme.primary).child(if selected {
                                "✓"
                            } else {
                                ""
                            })),
                    );
                }
                presets = presets.child(direct_group);
            }

            let bm_label = s.text("djvu.convertDialog.preserveBookmarks").to_owned();
            let bm_checked = d.bookmarks && d.has_bookmarks;
            let bm_row = div()
                .id("djvu-preserve-bookmarks")
                .role(Role::CheckBox)
                .aria_label(SharedString::from(bm_label.clone()))
                .aria_selected(bm_checked)
                .flex()
                .items_center()
                .justify_between()
                .rounded_md()
                .px_3()
                .py_1p5()
                .when(!d.has_bookmarks, |el| el.opacity(0.5))
                .when(d.has_bookmarks, |el| {
                    el.cursor_pointer()
                        .hover(move |el| el.bg(theme.selected))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                            viewer.choose_row(Row::Bookmarks, 1, window, cx);
                        }))
                })
                .child(div().text_sm().child(bm_label))
                .child(
                    div()
                        .text_color(theme.primary)
                        .child(if bm_checked { "✓" } else { "" }),
                );
            body = body.child(presets).child(bm_row);
        }

        // Format picker for raster image export + live export summary for DOCX / Images / TIFF.
        if let Some(i) = rows.iter().position(|r| *r == Row::Format) {
            let label = d.caption(Row::Format, &s);
            body = body.child(
                div()
                    .id(("output-row", i))
                    .role(Role::Button)
                    .aria_label(SharedString::from(label.clone()))
                    .when(dialog.selected == i, |el| {
                        el.bg(theme.selected).aria_active_descendant()
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .px_3()
                    .py_1p5()
                    .cursor_pointer()
                    .hover(move |el| el.bg(theme.selected))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.choose_row(Row::Format, 1, window, cx);
                    }))
                    .child(label)
                    .child(div().text_color(theme.primary).child("›")),
            );
        }
        if !print && !djvu {
            let summary = d.export_summary(&s, cx);
            body = body.child(
                div()
                    .id("export-summary")
                    .role(Role::Status)
                    .aria_label(SharedString::from(summary.clone()))
                    .text_sm()
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(summary),
            );
        }

        // Footer buttons: Cancel + Apply (disabled when selected pages are invalid/empty).
        let cancel_label = d.caption(Row::Cancel, &s);
        let apply_label = d.caption(Row::Apply, &s);
        let footer = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("output-cancel")
                    .role(Role::Button)
                    .aria_label(SharedString::from(cancel_label.clone()))
                    .rounded_md()
                    .px_3()
                    .py_1p5()
                    .cursor_pointer()
                    .hover(move |el| el.bg(theme.selected))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.choose_row(Row::Cancel, 1, window, cx);
                    }))
                    .child(cancel_label),
            )
            .child(
                div()
                    .id("output-apply")
                    .role(Role::Button)
                    .aria_label(SharedString::from(apply_label.clone()))
                    .rounded_md()
                    .px_3()
                    .py_1p5()
                    .bg(theme.primary)
                    .text_color(theme.chrome)
                    .when(!can_apply, |el| el.opacity(0.45))
                    .when(can_apply, |el| {
                        el.cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.choose_row(Row::Apply, 1, window, cx);
                            }))
                    })
                    .child(apply_label),
            );

        let target_width = if print || djvu {
            PRINT_DIALOG_MAX_WIDTH
        } else {
            440.0
        };
        let panel =
            div()
                .id(&dialog.focus)
                .role(Role::Dialog)
                .aria_label(SharedString::from(title.clone()))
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
                    (target_width * scale).min(f32::from(window.viewport_size().width) - 24.)
                ))
                .max_h(px(f32::from(window.viewport_size().height) - 24.))
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_action(cx.listener(|viewer, _: &field::CommitSearch, window, cx| {
                    viewer.choose_row(Row::Apply, 1, window, cx)
                }))
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    viewer.dismiss(window, cx)
                }))
                .child(div().flex_none().text_lg().whitespace_normal().child(title))
                .child(body)
                .child(footer);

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
                    viewer.dismiss(window, cx)
                }),
            )
            .child(panel)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_selection_accepts_reversed_dotdot_en_em_dashes_and_rejects_out_of_bounds() {
        assert_eq!(
            typed_pages(" 7, 2–4, 5—3, 1..2, 2 ", 8),
            Some(vec![1, 2, 3, 4, 5, 7])
        );
        assert_eq!(typed_pages("5-2", 8), Some(vec![2, 3, 4, 5]));
        assert_eq!(typed_pages("2..5", 8), Some(vec![2, 3, 4, 5]));
        assert_eq!(typed_pages("2—4", 8), Some(vec![2, 3, 4]));
        assert_eq!(typed_pages("1,", 8), Some(vec![1]));
        for bad in ["", "   ", "0", "4, 9", "2--3", "1-999999999999999999999999"] {
            assert!(typed_pages(bad, 8).is_none(), "{bad}");
        }
        assert!(typed_pages("1-100001", 100_001).is_none());
    }

    #[test]
    fn print_summary_counts_selected_pages_and_matches_stable_locales() {
        let en = Strings::default();
        let single = Print {
            layout: ViewMode::Single,
            orientation: Orientation::Auto,
        };
        assert_eq!(
            print_summary(&en, single, 1),
            "Printing 1 page with Single pages and Auto orientation."
        );
        let facing = Print {
            layout: ViewMode::FacingFirstSingle,
            orientation: Orientation::Landscape,
        };
        assert_eq!(
            print_summary(&en, facing, 5),
            "Printing 5 pages with Facing with first page single and Landscape orientation."
        );
        assert_eq!(facing.sheets(5), 3);
    }

    #[gpui::test]
    fn print_dialog_starts_with_active_view_mode_and_docx_opens_scope_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.view_mode = ViewMode::FacingFirstSingle;
            viewer.open_output(Action::Reader(Command::Print), window, cx);
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &viewer.controls.dialog
            else {
                panic!("print dialog should be open");
            };
            assert!(matches!(
                dialog.target,
                Target::Print(Print {
                    layout: ViewMode::FacingFirstSingle,
                    orientation: Orientation::Auto,
                })
            ));
            viewer.dismiss(window, cx);

            // DOCX opens its page scope dialog (§7) instead of skipping directly to file picker.
            viewer.open_output(Action::Reader(Command::ExportDocx), window, cx);
            let Some(Dialog {
                panel: Panel::Output(dialog),
                ..
            }) = &viewer.controls.dialog
            else {
                panic!("docx scope dialog should be open");
            };
            assert!(matches!(dialog.target, Target::Docx));
            assert!(!viewer.controls.picking());
        });
    }

    /// The print, DOCX, and image export dialogs chose their pages by place. View B moves page 1
    /// to the end while they are open in view A, which reads the new bytes; Apply in A then refuses
    /// instead of printing or writing the pages that now sit at those places, and the dialog closes.
    #[gpui::test]
    fn print_and_export_refuse_pages_chosen_before_another_views_reorder(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{linked, logged};
        let (linked, cx) = linked(cx, "output-stale");
        let (shared, a, log, dir) = cx.update(|_, cx| {
            let linked = linked.read(cx);
            let (shared, a) = (linked.shared.clone(), linked.a.clone());
            (shared, a, linked.log.clone(), linked.dir.clone())
        });
        let mut moves = 0;
        for action in [
            Action::Reader(Command::Print),
            Action::ExportImages,
            Action::Reader(Command::ExportDocx),
        ] {
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    viewer.page = 2;
                    viewer.open_output(action, window, cx);
                    let Some(Dialog {
                        panel: Panel::Output(dialog),
                        ..
                    }) = &mut viewer.controls.dialog
                    else {
                        panic!("the dialog is open");
                    };
                    dialog.scope = Row::Current;
                })
            });
            let moved = crate::history::pages::PageMap::move_pages(4, &[0], 4).unwrap();
            cx.update(|_, cx| shared.update(cx, |shared, cx| shared.commit_moved(moved, cx)));
            cx.run_until_parked();
            moves += 1;
            assert_eq!(logged(&log, "tab-a", "reopened").len(), moves);
            cx.update(|window, cx| {
                a.update(cx, |viewer, cx| {
                    assert!(viewer.controls.dialog.is_some(), "the dialog stayed open");
                    viewer.choose_row(Row::Apply, 1, window, cx);
                    assert!(viewer.controls.dialog.is_none(), "Apply closes it");
                    assert!(!viewer.controls.picking(), "no file is asked for");
                    assert!(!viewer.exporting(), "nothing is printed");
                })
            });
            assert_eq!(logged(&log, "tab-a", "pages-changed-refused").len(), moves);
        }
        assert!(logged(&log, "tab-a", "print-started").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
